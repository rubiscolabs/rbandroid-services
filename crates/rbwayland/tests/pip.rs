//! The picture-in-picture window: a layer-shell overlay in the bottom right corner where the compositor has the layer shell, else a floating
//! (fixed-size) toplevel; its own app id (`.pip`), the size Android gave it, no title bar, and back to a normal window when it ends.

mod support;

use std::sync::Arc;
use std::time::Duration;

use rbsf::host::Host;
use rbwayland::*;
use support::harness::*;
use support::*;

fn ab24() -> u32 {
    fourcc(b"AB24")
}

fn pip_info(w: i32, h: i32) -> Arc<PipInfo> {
    Arc::new(PipInfo {
        size_px: (w, h),
        aspect_milli: (w as f32 / h as f32 * 1000.0) as i32,
        title: Some("Title".into()),
        subtitle: None,
        actions: vec![PipControl { index: 0, label: "Pause".into(), description: "Pause".into(), enabled: true, show_icon: true, icon: None }],
        custom_close: false,
        stashed: false,
    })
}

/// Opens the window of task 7 as a normal one, then turns it into the picture-in-picture window.
fn open_pip(e: &mut Env, w: i32, h: i32) {
    let gb = gbuf(0x71, w, h, ab24(), Backing::Dmabuf);
    e.windows.set(7, WindowInfo::new("com.example.app", "Player"));
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.wait_mapped();
    assert!(e.windows.set_pip(7, Some(pip_info(w, h))));
    e.handle.window_changed(7);
}

#[test]
fn with_the_layer_shell_the_pip_window_is_an_overlay_in_the_bottom_right_corner() {
    let mut e = Env::with(Opts { layer_shell: true, auto_configure: Some((0, 0)), ..Opts::default() }, |c| c.pip_role = PipRole::Auto);
    open_pip(&mut e, 640, 360);
    let v = e.fake.wait_ok("a layer surface", |v| v.layers.iter().any(|l| l.alive && l.configured));
    let l = v.layers.iter().find(|l| l.alive).unwrap();
    assert_eq!(l.layer, 3, "overlay");
    assert_eq!(l.namespace, "rbandroid-pip");
    assert_eq!(l.anchor, 2 | 8, "bottom | right");
    assert_eq!(l.size, (640, 360), "the size Android gave it (scale 1)");
    assert_eq!(l.margin, (0, 16, 16, 0), "16 px from the right and the bottom edges");
    assert_eq!(l.keyboard, 0, "never takes the keyboard focus");
    // the first toplevel (the normal window) is gone: the task's window is the overlay now
    assert!(v.toplevels.iter().all(|t| !t.alive), "{:?}", v.toplevels);
    // the picture is on it: backdrop + the Android layer, sized to the window
    let surf = &v.surfaces[&l.surface];
    assert_eq!(surf.dst, Some((640, 360)));
    let android = v.subs_of(l.surface);
    assert_eq!(android.len(), 1);
    assert_eq!(android[0].dst, Some((640, 360)));
    // Android was told the size of the window
    let s = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((s.width_px, s.height_px), (640, 360));
    assert!(v.errors.is_empty(), "{:?}", v.errors);
}

#[test]
fn without_the_layer_shell_it_is_a_floating_toplevel_of_fixed_size_with_its_own_app_id() {
    let mut e = Env::with(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, |c| c.pip_role = PipRole::Auto);
    open_pip(&mut e, 480, 270);
    let v = e.fake.wait_ok("the pip toplevel", |v| v.toplevels.iter().filter(|t| t.alive && t.configured).count() == 1 && v.toplevels.len() == 2);
    let t = v.top();
    assert_eq!(t.app_id, "android.com.example.app.pip");
    // fixed size (what makes sway / KWin / Hyprland float it, and mutter keep its size)
    assert_eq!(t.min_size, Some((480, 270)));
    assert_eq!(t.max_size, Some((480, 270)));
    assert_eq!(t.geometry, Some((0, 0, 480, 270)));
    assert!(v.layers.is_empty());
    assert!(v.errors.is_empty(), "{:?}", v.errors);
}

#[test]
fn a_new_aspect_ratio_resizes_the_window_and_leaving_pip_brings_the_normal_window_back() {
    let mut e = Env::with(Opts { layer_shell: true, auto_configure: Some((0, 0)), ..Opts::default() }, |_| {});
    open_pip(&mut e, 640, 360);
    e.fake.wait_ok("configured", |v| v.layers.iter().any(|l| l.alive && l.configured));
    // the app asked for 9:16: Android resizes the pinned task
    e.windows.set_pip(7, Some(pip_info(270, 480)));
    e.handle.window_changed(7);
    let v = e.fake.wait_ok("the new size", |v| v.layers.iter().any(|l| l.alive && l.size == (270, 480)));
    assert!(v.errors.is_empty(), "{:?}", v.errors);
    // PiP ends (expand): the overlay goes, the task's window is a toplevel again
    assert!(e.windows.set_pip(7, None));
    e.handle.window_changed(7);
    let v = e.fake.wait_ok("a normal toplevel", |v| v.toplevels.iter().any(|t| t.alive && t.app_id == "android.com.example.app"));
    assert!(v.layers.iter().all(|l| !l.alive), "{:?}", v.layers);
    assert!(v.errors.is_empty(), "{:?}", v.errors);
}

#[test]
fn a_compositor_without_the_layer_shell_shows_nothing_when_a_layer_is_demanded() {
    let mut e = Env::with(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, |c| c.pip_role = PipRole::Layer);
    open_pip(&mut e, 640, 360);
    e.settle();
    std::thread::sleep(Duration::from_millis(50));
    let v = e.fake.view();
    assert!(v.layers.is_empty());
    assert!(v.toplevels.iter().all(|t| !t.alive), "no stray window");
    assert!(v.errors.is_empty());
}

#[test]
fn the_compositor_closing_the_overlay_closes_the_task() {
    let mut e = Env::with(Opts { layer_shell: true, auto_configure: Some((0, 0)), ..Opts::default() }, |_| {});
    open_pip(&mut e, 640, 360);
    e.fake.wait_ok("configured", |v| v.layers.iter().any(|l| l.alive && l.configured));
    e.fake.send(Cmd::LayerClosed { layer: 0 });
    wait_until("the close reaches the sink", || e.rec.closes.lock().unwrap().contains(&7));
}
