//! Window origin, clipping to the window, several windows in one commit.

mod support;

use rbsf::host::{Host, LayerKind};
use rbsf::wire::FloatRect;
use rbwayland::*;
use support::harness::*;
use support::*;

fn ab24() -> u32 {
    fourcc(b"AB24")
}

#[test]
fn layers_are_positioned_relative_to_the_task_container() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let gb = gbuf(0x1, 200, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    // the task sits at (100, 300) of the layer stack; the layer is at (10, 20) inside it: world (110, 320)
    e.commit(vec![container(1, 7, 100.0, 300.0), layer(2, 1, 7, &gb, 1, 110.0, 320.0)], Some(vec![2]), vec![]);
    let v = e.wait_mapped();
    let s = e.fake.wait_ok("sub", |v| !v.subs_of(v.top().surface).is_empty());
    let sub = s.subs_of(v.top().surface)[0];
    assert_eq!(sub.position, (10, 20));
    assert_eq!(sub.dst, Some((200, 100)));
}

#[test]
fn the_window_origin_can_come_from_the_directory() {
    let mut e = Env::new(Opts::default());
    let mut info = WindowInfo::new("p", "t");
    info.origin = Some((50, 60));
    e.windows.set(7, info);
    let gb = gbuf(0x2, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, 80.0, 90.0)], Some(vec![2]), vec![]);
    e.wait_mapped();
    let v = e.fake.wait_ok("sub", |v| !v.subs_of(v.top().surface).is_empty());
    assert_eq!(v.subs_of(v.top().surface)[0].position, (30, 30));
}

#[test]
fn the_freeform_shadow_margin_is_cut_off() {
    // PLAN.md: a freeform window's layer is 1130x2245 with a 25 px margin all round, cropped to the display
    let mut e = Env::new(Opts { auto_configure: Some((1080, 2195)), ..Opts::default() });
    e.windows.set(7, WindowInfo::new("p", "t"));
    let gb = gbuf(0x3, 1130, 2245, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, -25.0, -25.0)], Some(vec![2]), vec![]);
    e.wait_mapped();
    let v = e.fake.wait_ok("sub", |v| !v.subs_of(v.top().surface).is_empty());
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.position, (0, 0));
    assert_eq!(s.dst, Some((1080, 2195)));
    assert_eq!(s.src, Some((25.0, 25.0, 1080.0, 2195.0)));
    assert!(v.errors.is_empty());
}

#[test]
fn a_layer_entirely_outside_the_window_is_not_mapped() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let gb = gbuf(0x4, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, 5000.0, 0.0)], Some(vec![2]), vec![]);
    e.wait_mapped();
    e.settle();
    let v = e.fake.view();
    assert!(v.subs_of(v.top().surface).is_empty());
    // nothing was attached anywhere but the backdrop, so the buffer is not in use: displacing it frees it at once
    let gb2 = gbuf(0x5, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb2, 2));
    e.commit(vec![layer(2, 1, 7, &gb2, 2, 5000.0, 0.0)], None, vec![]);
    wait_until("released", || e.sf.released() == vec![(2, 0x4)]);
}

#[test]
fn two_windows_do_not_mix_and_one_commit_waits_for_both_presents() {
    let mut e = Env::new(Opts::default());
    e.windows.set(1, WindowInfo::new("app.one", "One"));
    e.windows.set(2, WindowInfo::new("app.two", "Two"));
    let (ga, gb) = (gbuf(0x10, 100, 100, ab24(), Backing::Dmabuf), gbuf(0x11, 50, 50, ab24(), Backing::Dmabuf));
    e.host.apply(import(11, &ga, 1));
    e.host.apply(import(21, &gb, 1));
    let c0 = e.commit(
        vec![container(10, 1, 0.0, 0.0), layer(11, 10, 1, &ga, 1, 0.0, 0.0), container(20, 2, 0.0, 0.0), layer(21, 20, 2, &gb, 1, 0.0, 0.0)],
        Some(vec![11, 21]),
        vec![],
    );
    let v = e.fake.wait_ok("two windows", |v| v.toplevels.iter().filter(|t| t.mapped).count() == 2);
    assert_eq!(v.toplevels.iter().map(|t| t.app_id.as_str()).collect::<Vec<_>>().len(), 2);
    for t in &v.toplevels {
        let subs = v.subs_of(t.surface);
        assert_eq!(subs.len(), 1, "each window has its own layer");
        let want = if t.title == "One" { (100, 100) } else { (50, 50) };
        assert_eq!(subs[0].dst, Some(want));
    }
    e.settle();
    // one commit that changes both windows: two feedbacks outstanding, reported once both are in
    let (ga2, gb2) = (gbuf(0x12, 100, 100, ab24(), Backing::Dmabuf), gbuf(0x13, 50, 50, ab24(), Backing::Dmabuf));
    e.host.apply(import(11, &ga2, 2));
    e.host.apply(import(21, &gb2, 2));
    let c1 = e.commit(vec![layer(11, 10, 1, &ga2, 2, 0.0, 0.0), layer(21, 20, 2, &gb2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("two feedbacks", |v| v.surfaces.values().map(|s| s.pending_feedbacks).sum::<usize>() == 2);
    assert_eq!(e.sf.presented(), vec![c0]);
    e.fake.send(support::Cmd::Present { discard: false });
    wait_until("both in", || e.sf.presented() == vec![c0, c1]);
    // removing one task leaves the other alone
    e.windows.remove(1);
    e.handle.window_removed(1);
    let v = e.fake.wait_ok("one left", |v| v.toplevels.iter().filter(|t| t.alive).count() == 1);
    assert!(v.errors.is_empty());
    assert_eq!(v.top().title, "Two");
}

#[test]
fn an_effect_layer_with_a_partial_clip_keeps_the_color() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let mut fx = snap(2, 7, "Dim");
    fx.parent = Some(1);
    fx.kind = LayerKind::Effect;
    fx.visible = true;
    fx.color = Some([0.0, 0.0, 0.0]);
    fx.alpha = 0.5;
    fx.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: 5000.0, bottom: 5000.0 });
    e.commit(vec![container(1, 7, 0.0, 0.0), fx], Some(vec![2]), vec![]);
    e.wait_mapped();
    let v = e.fake.wait_ok("sub", |v| !v.subs_of(v.top().surface).is_empty());
    let s = v.subs_of(v.top().surface)[0];
    // clipped to the window (1080x2340), premultiplied 50% black = alpha 0x80
    assert_eq!(s.dst, Some((1080, 2340)));
    assert_eq!(v.buffers[&s.buffer.unwrap()].pixel, Some(0x8000_0000));
}
