//! Starting windows (splash screens) on the wire: the toplevel's first picture is opaque and there before any Android layer exists,
//! follows the window's size, and gives way to the app's own picture in the very commit that first shows it.

mod support;

use std::sync::Arc;

use rbsf::gbuf::Fence;
use rbwayland::*;
use support::harness::*;
use support::*;

const AB24: [u8; 4] = *b"AB24";

fn content(bg: u32) -> Arc<StartingContent> {
    Arc::new(StartingContent {
        background: bg,
        icon: Some(SplashImage { w: 4, h: 4, rgba: (0..16).flat_map(|_| [255, 255, 255, 255]).collect(), adaptive: true }),
        icon_background: None,
        branding: None,
        show_icon: true,
        dpi_per_logical: 160,
    })
}

fn announce(e: &Env, task: i32, bg: u32) {
    e.windows.set(task, WindowInfo::new("com.example.app", "Example"));
    assert!(e.windows.set_starting(task, Some(content(bg))));
    e.handle.window_changed(task);
}

/// An opaque pixmap of `size` x `size` pixels whose first pixel is `bg`.
fn top_buffer(v: &View) -> (&SurfView, &BufView) {
    let top = &v.surfaces[&v.top().surface];
    (top, &v.buffers[&top.buffer.expect("the toplevel has a buffer")])
}

#[test]
fn the_toplevel_shows_the_splash_at_once_with_no_android_layer_at_all() {
    let e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    let v = e.wait_mapped();
    let (top, buf) = top_buffer(&v);
    assert_eq!((buf.kind.as_str(), buf.width, buf.height), ("shm", 1080, 2340), "a CPU picture of the window's size, not the 1x1 transparent backdrop");
    assert_eq!(buf.pixel, Some(0xff336699));
    assert_eq!(top.dst, Some((1080, 2340)));
    assert_eq!(top.opaque, vec![(0, 0, 1080, 2340)], "the compositor is told it is opaque");
    assert!(v.subs_of(v.top().surface).is_empty());
    assert!(e.fake.errors().is_empty(), "{:?}", e.fake.errors());
}

#[test]
fn the_splash_is_drawn_again_for_a_resized_window_while_the_app_is_still_starting() {
    let e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    e.wait_mapped();
    e.fake.send(Cmd::Configure { top: 0, w: 600, h: 900, states: vec![] });
    let v = e.fake.wait_ok("the splash follows the size", |v| v.surfaces.get(&v.top().surface).and_then(|s| s.buffer).and_then(|b| v.buffers.get(&b)).is_some_and(|b| (b.width, b.height) == (600, 900)));
    let (top, buf) = top_buffer(&v);
    assert_eq!(buf.pixel, Some(0xff336699));
    assert_eq!(top.dst, Some((600, 900)));
    assert_eq!(top.opaque, vec![(0, 0, 600, 900)]);
    assert!(v.errors.is_empty());
}

#[test]
fn it_waits_for_the_apps_picture_then_goes_in_the_same_commit() {
    let mut e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    e.wait_mapped();
    // the window manager says the activity drew: nothing of it is on the wire yet, so the splash must stay
    assert!(e.windows.release_starting(5));
    e.handle.window_changed(5);
    e.settle();
    let v = e.fake.view();
    assert_eq!(top_buffer(&v).1.pixel, Some(0xff336699), "still the splash: the real picture has not arrived");

    // the app's first buffer arrives: it is attached to its subsurface and the toplevel goes back to the transparent backdrop
    let gb = gbuf(0x61, 1080, 2340, fourcc(&AB24), Backing::Dmabuf);
    e.apply(import(2, &gb, 1));
    let n0 = e.fake.view().log.len();
    e.commit(vec![container(1, 5, 0.0, 0.0), layer(2, 1, 5, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    let v = e.fake.wait_ok("the app's picture", |v| v.subs_of(v.top().surface).first().is_some_and(|s| s.buffer.is_some()));
    let v2 = e.fake.wait_ok("back to the backdrop", |v| v.surfaces.get(&v.top().surface).and_then(|s| s.buffer).and_then(|b| v.buffers.get(&b)).is_some_and(|b| (b.width, b.height) == (1, 1)));
    let (top, buf) = top_buffer(&v2);
    assert_eq!(buf.pixel, Some(0));
    assert!(top.opaque.is_empty());
    // order on the wire: the layer's buffer first, the toplevel's change last, and one commit of the toplevel carries the change
    // (the layers are synchronized subsurfaces: they only appear with it)
    let v = v2;
    let log = &v.log[n0..];
    let (top_id, sub_id) = (v.top().surface, v.subs_of(v.top().surface)[0].id);
    let sub = log.iter().position(|l| l.starts_with(&format!("wl_surface#{sub_id}.attach("))).expect("sub attach");
    let backdrop = log.iter().position(|l| l.starts_with(&format!("wl_surface#{top_id}.attach("))).expect("toplevel attach");
    let top_commit = log.iter().rposition(|l| l.starts_with(&format!("wl_surface#{top_id}.commit("))).expect("toplevel commit");
    assert!(sub < backdrop && backdrop < top_commit, "the layer's buffer, then the toplevel's change, then ONE commit that carries both: {log:#?}");
    assert_eq!(log.iter().filter(|l| l.starts_with(&format!("wl_surface#{top_id}.attach("))).count(), 1);
    assert!(e.fake.errors().is_empty(), "{:?}", e.fake.errors());
}

#[test]
fn when_the_activity_dies_undrawn_the_splash_goes_without_waiting() {
    let e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    e.wait_mapped();
    assert!(e.windows.set_starting(5, None));
    e.handle.window_changed(5);
    let v = e.fake.wait_ok("the backdrop is back", |v| v.surfaces.get(&v.top().surface).and_then(|s| s.buffer).and_then(|b| v.buffers.get(&b)).is_some_and(|b| (b.width, b.height) == (1, 1)));
    assert!(top_buffer(&v).0.opaque.is_empty());
}

#[test]
fn a_window_without_a_starting_window_is_unchanged() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x62, 1080, 2340, fourcc(&AB24), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let (top, buf) = top_buffer(&v);
    assert_eq!((buf.width, buf.height, buf.pixel), (1, 1, Some(0)));
    assert!(top.opaque.is_empty());
    let _ = Fence::NO_FENCE;
}

#[test]
fn a_new_scale_draws_the_splash_for_the_new_pixel_size() {
    let e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    e.wait_mapped();
    e.fake.send(Cmd::Scale(240));
    let v = e.fake.wait_ok("2x", |v| v.surfaces.get(&v.top().surface).and_then(|s| s.buffer).and_then(|b| v.buffers.get(&b)).is_some_and(|b| b.width == 2160));
    let (top, buf) = top_buffer(&v);
    assert_eq!((buf.width, buf.height), (2160, 4680));
    assert_eq!(top.dst, Some((1080, 2340)), "the same logical size, twice the pixels: sharp");
}

#[test]
fn a_released_splash_whose_app_buffers_never_come_goes_after_a_while() {
    let e = Env::new(Opts::default());
    announce(&e, 5, 0xff336699);
    e.wait_mapped();
    assert!(e.windows.release_starting(5));
    e.handle.window_changed(5);
    e.settle();
    assert_eq!(top_buffer(&e.fake.view()).1.pixel, Some(0xff336699));
    // nothing is drawn: the guard (3 s) takes it away so the toplevel is not stuck with a splash for good
    let v = e.fake.wait_ok("the guard released it", |v| v.surfaces.get(&v.top().surface).and_then(|s| s.buffer).and_then(|b| v.buffers.get(&b)).is_some_and(|b| (b.width, b.height) == (1, 1)));
    assert!(top_buffer(&v).0.opaque.is_empty());
}
