//! The full path from synthetic rbsf effects through the real dispatch thread to the fake compositor and back:
//! window creation, buffer import, buffer lifecycle, presentation, resize, close, removal, scale, z order.

mod support;

use std::time::Duration;

use rbsf::gbuf::Fence;
use rbsf::host::{HostEffect, Host, LayerKind};
use rbwayland::*;
use support::harness::*;
use support::*;

const AB24: [u8; 4] = *b"AB24";

fn ab24() -> u32 {
    fourcc(&AB24)
}

#[test]
fn a_task_becomes_a_toplevel_with_title_app_id_and_a_backdrop() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x11, 1080, 2340, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let t = v.top();
    assert_eq!(t.title, "Example");
    assert_eq!(t.app_id, "android.com.example.app");
    assert!(t.configured);
    assert_eq!(t.geometry, Some((0, 0, 1080, 2340)), "the window geometry is the Android display, margins cut off");
    // the toplevel's own surface: the 1x1 transparent backdrop stretched to the window
    let top = &v.surfaces[&t.surface];
    assert_eq!(top.dst, Some((1080, 2340)));
    let b = &v.buffers[&top.buffer.unwrap()];
    assert_eq!((b.kind.as_str(), b.width, b.height, b.pixel), ("shm", 1, 1, Some(0)));
    // one subsurface for the layer with the dmabuf, full size
    let subs = v.subs_of(t.surface);
    assert_eq!(subs.len(), 1);
    let s = subs[0];
    assert_eq!(s.position, (0, 0));
    assert_eq!(s.dst, Some((1080, 2340)));
    assert_eq!(s.src, Some((0.0, 0.0, 1080.0, 2340.0)));
    assert_eq!(s.transform, 0);
    let buf = &v.buffers[&s.buffer.unwrap()];
    assert_eq!(buf.kind, "dmabuf");
    assert_eq!((buf.width, buf.height, buf.format), (1080, 2340, ab24()));
    assert_eq!((buf.planes[0].stride, buf.planes[0].offset, buf.planes[0].modifier), (4320, 0, 0));
    // the android window size reached the sink
    let sizes = e.rec.sizes.lock().unwrap().clone();
    assert_eq!(sizes[0].0, 7);
    assert_eq!((sizes[0].1.width_px, sizes[0].1.height_px, sizes[0].1.scale120), (1080, 2340, 120));
    assert!(e.fake.errors().is_empty(), "{:?}", e.fake.errors());
}

#[test]
fn the_dmabuf_fd_is_the_one_the_gralloc_gave() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x12, 64, 64, ab24(), Backing::Dmabuf);
    let ino = ino_of(std::os::fd::AsRawFd::as_raw_fd(&*gb.handle.as_ref().unwrap().fds[0]));
    e.open_window(1, &gb);
    let v = e.wait_mapped();
    let buf = v.buffers.values().find(|b| b.kind == "dmabuf").unwrap();
    assert_eq!(buf.planes[0].ino, ino, "the compositor received a dup of our dmabuf");
}

#[test]
fn nothing_is_shown_until_the_window_manager_announces_the_task() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x13, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![container(1, 5, 0.0, 0.0), layer(2, 1, 5, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.settle();
    assert!(e.fake.view().toplevels.is_empty());
    // announce it: the layers wait in the model and appear
    e.windows.set(5, WindowInfo::new("a.b", "T"));
    e.handle.window_changed(5);
    e.wait_mapped();
}

#[test]
fn layers_without_a_task_are_ignored() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x14, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &gb, 1));
    e.commit(vec![layer(2, 99, -1, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.settle();
    assert!(e.fake.view().toplevels.is_empty());
    assert_eq!(e.handle.stats().ignored_layers, 1);
    // the commit is still reported as presented
    wait_until("presented", || e.sf.presented() == vec![1]);
}

#[test]
fn a_child_layer_belongs_to_the_task_of_its_parent() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x15, 100, 100, ab24(), Backing::Dmabuf);
    e.windows.set(3, WindowInfo::new("p", "T"));
    e.host.apply(import(3, &gb, 1));
    // the BBQ child has no task metadata of its own
    let mut child = layer(3, 2, -1, &gb, 1, 0.0, 0.0);
    child.task_id = -1;
    let mut win = snap(2, -1, "Window");
    win.parent = Some(1);
    e.commit(vec![container(1, 3, 0.0, 0.0), win, child], Some(vec![3]), vec![]);
    e.wait_mapped();
    assert_eq!(e.fake.view().subs_of(e.fake.view().top().surface).len(), 1);
}

#[test]
fn buffers_are_released_when_displaced_and_the_compositor_lets_go() {
    let mut e = Env::new(Opts::default());
    let b1 = gbuf(0x21, 1080, 2340, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x22, 1080, 2340, ab24(), Backing::Dmabuf);
    e.open_window(7, &b1);
    let v = e.wait_mapped();
    let sub = v.subs_of(v.top().surface)[0].id;
    let wl1 = v.surfaces[&sub].buffer.unwrap();
    // the current buffer is never released
    e.settle();
    assert!(e.sf.released().is_empty());
    // the next frame
    e.host.apply(import(2, &b2, 2));
    e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    let v = e.fake.wait_ok("b2 attached", |v| v.surfaces[&sub].buffer.is_some_and(|b| b != wl1));
    let wl2 = v.surfaces[&sub].buffer.unwrap();
    assert!(v.buffers[&wl1].releasable, "the compositor replaced it and may release it");
    // rbsf waits for the compositor: nothing is told yet
    e.settle();
    assert!(e.sf.released().is_empty(), "b1 is displaced but the compositor still reads it");
    e.fake.send(Cmd::Release(wl1));
    wait_until("b1 released to rbsf", || e.sf.released() == vec![(2, 0x21)]);
    // b2 is current: still not released
    e.settle();
    assert_eq!(e.sf.released(), vec![(2, 0x21)]);
    // b1 comes back (BBQ reuses its buffers): the same wl_buffer is attached again, not a new import
    e.host.apply(import(2, &b1, 3));
    e.commit(vec![layer(2, 1, 7, &b1, 3, 0.0, 0.0)], None, vec![]);
    let v = e.fake.wait_ok("b1 again", |v| v.surfaces[&sub].buffer == Some(wl1));
    assert_eq!(v.buffers.len(), 3, "backdrop + two imports, no third");
    e.fake.send(Cmd::Release(wl2));
    wait_until("b2 released", || e.sf.released() == vec![(2, 0x21), (2, 0x22)]);
    assert!(e.fake.errors().is_empty());
}

#[test]
fn a_buffer_displaced_before_it_was_ever_shown_is_released_at_once() {
    let mut e = Env::new(Opts::default());
    // layer imports and commits before its window exists (the task is unknown): B1 never reaches the wire
    let b1 = gbuf(0x31, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x32, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &b1, 1));
    e.commit(vec![container(1, 9, 0.0, 0.0), layer(2, 1, 9, &b1, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.host.apply(import(2, &b2, 2));
    e.commit(vec![layer(2, 1, 9, &b2, 2, 0.0, 0.0)], None, vec![]);
    wait_until("b1 released", || e.sf.released() == vec![(2, 0x31)]);
    assert!(e.fake.view().toplevels.is_empty());
}

#[test]
fn presentation_feedback_completes_the_commit_with_the_real_time() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x41, 100, 100, ab24(), Backing::Dmabuf);
    let c0 = e.open_window(7, &gb);
    e.wait_mapped();
    // the commit that created the window was complete before anything was shown: reported at once
    wait_until("first commit", || e.sf.presented() == vec![c0]);
    let g2 = gbuf(0x4a, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &g2, 2));
    let c = e.commit(vec![layer(2, 1, 7, &g2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("feedback requested", |v| v.surfaces.values().any(|s| s.pending_feedbacks > 0));
    assert_eq!(e.sf.presented(), vec![c0], "not presented before the compositor says so");
    e.fake.send(Cmd::Present { discard: false });
    wait_until("presented", || e.sf.presented() == vec![c0, c]);
    let t = e.sf.calls().into_iter().find_map(|c| if let Call::Presented(_, t) = c { Some(t) } else { None }).unwrap();
    assert!(t > 0 && t < rbsf::service::monotonic_ns() + 1, "a CLOCK_MONOTONIC timestamp");
}

#[test]
fn a_discarded_feedback_still_completes_the_commit() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x42, 100, 100, ab24(), Backing::Dmabuf);
    let c0 = e.open_window(7, &gb);
    e.wait_mapped();
    let g2 = gbuf(0x4b, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &g2, 2));
    let c = e.commit(vec![layer(2, 1, 7, &g2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("feedback requested", |v| v.surfaces.values().any(|s| s.pending_feedbacks > 0));
    e.fake.send(Cmd::Present { discard: true });
    wait_until("presented", || e.sf.presented() == vec![c0, c]);
}

#[test]
fn without_wp_presentation_the_frame_callback_stands_in() {
    let mut e = Env::new(Opts::rubisco_today());
    let gb = gbuf(0x43, 100, 100, ab24(), Backing::Dmabuf);
    let c0 = e.open_window(7, &gb);
    e.wait_mapped();
    wait_until("first commit", || e.sf.presented() == vec![c0]);
    let g2 = gbuf(0x4c, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &g2, 2));
    let c = e.commit(vec![layer(2, 1, 7, &g2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("frame requested", |v| v.surfaces.values().any(|s| s.pending_frames > 0));
    e.settle();
    assert_eq!(e.sf.presented(), vec![c0]);
    e.fake.send(Cmd::FrameDone);
    wait_until("presented", || e.sf.presented() == vec![c0, c]);
}

#[test]
fn commits_are_reported_in_order() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x44, 100, 100, ab24(), Backing::Dmabuf);
    let c1 = e.open_window(7, &gb);
    e.wait_mapped();
    let g2 = gbuf(0x45, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &g2, 2));
    let c2 = e.commit(vec![layer(2, 1, 7, &g2, 2, 0.0, 0.0)], None, vec![]);
    let g3 = gbuf(0x46, 100, 100, ab24(), Backing::Dmabuf);
    e.host.apply(import(2, &g3, 3));
    let c3 = e.commit(vec![layer(2, 1, 7, &g3, 3, 0.0, 0.0)], None, vec![]);
    e.settle();
    // two commits before the compositor presents: the first one's feedback is discarded (replaced), the second
    // presented; rbsf hears about both, in order
    for _ in 0..400 {
        e.fake.send(Cmd::Present { discard: false });
        if e.sf.presented() == vec![c1, c2, c3] {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.sf.presented(), vec![c1, c2, c3]);
}

#[test]
fn a_configure_resizes_the_window_and_the_android_display() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x51, 1080, 2340, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Configure { top: 0, w: 540, h: 1170, states: vec![1, 4] });
    let v = e.fake.wait_ok("resized", |v| v.top().geometry == Some((0, 0, 540, 1170)));
    assert!(v.errors.is_empty());
    let sizes = e.rec.sizes.lock().unwrap().clone();
    let last = sizes.last().unwrap();
    assert_eq!((last.1.width_px, last.1.height_px), (540, 1170));
    assert!(last.1.states.maximized && last.1.states.activated && !last.1.states.fullscreen);
    // the backdrop follows and the 1080x2340 layer is cut to the window (clip of the window rectangle)
    let top = &v.surfaces[&v.top().surface];
    assert_eq!(top.dst, Some((540, 1170)));
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.dst, Some((540, 1170)));
    assert_eq!(s.src, Some((0.0, 0.0, 540.0, 1170.0)));
    // every configure is acked and committed
    assert_eq!(v.top().acked, v.top().sent_serial);
}

#[test]
fn a_resized_window_never_stretches_the_old_picture() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x53, 1080, 2340, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Configure { top: 0, w: 540, h: 1170, states: vec![] });
    let v = e.fake.wait_ok("resized", |v| v.top().geometry == Some((0, 0, 540, 1170)));
    // Android's 1080x2340 picture is cropped to the new window at 1:1 (source and destination agree), never scaled to it
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.dst, Some((540, 1170)));
    assert_eq!(s.src, Some((0.0, 0.0, 540.0, 1170.0)));
    // a window that GROWS beyond the buffer: the buffer keeps its own size, the rest is the window's background
    e.fake.send(Cmd::Configure { top: 0, w: 1400, h: 2600, states: vec![] });
    let v = e.fake.wait_ok("grown", |v| v.top().geometry == Some((0, 0, 1400, 2600)));
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.dst, Some((1080, 2340)));
    assert_eq!(s.src, Some((0.0, 0.0, 1080.0, 2340.0)));
    // the app drew the new size
    let gb2 = gbuf(0x54, 1400, 2600, ab24(), Backing::Dmabuf);
    e.apply(import(2, &gb2, 2));
    e.commit(vec![layer(2, 1, 7, &gb2, 2, 0.0, 0.0)], None, vec![]);
    let v = e.fake.wait_ok("1:1", |v| v.subs_of(v.top().surface).first().is_some_and(|s| s.src == Some((0.0, 0.0, 1400.0, 2600.0))));
    assert_eq!(v.subs_of(v.top().surface)[0].dst, Some((1400, 2600)));
}

#[test]
fn a_zero_sized_configure_keeps_the_size() {
    let mut e = Env::new(Opts { auto_configure: Some((0, 0)), ..Opts::default() });
    let gb = gbuf(0x52, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    // nothing configured yet: the default window size is used
    let v = e.wait_mapped();
    let (w, h) = Config::default().default_window_size;
    assert_eq!(v.top().geometry, Some((0, 0, w, h)));
    e.fake.send(Cmd::Configure { top: 0, w: 300, h: 600, states: vec![] });
    e.fake.wait_ok("300x600", |v| v.top().geometry == Some((0, 0, 300, 600)));
    e.fake.send(Cmd::Configure { top: 0, w: 0, h: 0, states: vec![] });
    e.fake.wait_ok("acked", |v| v.top().acked == v.top().sent_serial);
    assert_eq!(e.fake.view().top().geometry, Some((0, 0, 300, 600)));
}

#[test]
fn the_close_request_reaches_the_sink_and_the_window_stays() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x53, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Close { top: 0 });
    wait_until("close", || *e.rec.closes.lock().unwrap() == vec![7]);
    assert!(e.fake.view().top().alive);
}

#[test]
fn removing_the_task_destroys_the_toplevel_in_protocol_order() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x54, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.windows.remove(7);
    e.handle.window_removed(7);
    let v = e.fake.wait_ok("gone", |v| v.toplevels.iter().all(|t| !t.alive));
    assert!(v.errors.is_empty(), "{:?}", v.errors);
    assert_eq!(v.count("xdg_toplevel.destroy"), 1);
    assert_eq!(v.count("xdg_surface.destroy"), 1);
    assert!(v.surfaces.is_empty(), "every wl_surface was destroyed: {:?}", v.surfaces.keys());
    // the displayed buffer is released once the compositor has seen the destroy... it is the current buffer of a
    // live layer, so rbsf is not told; its surface is gone, the wl_buffer can go
    e.settle();
    assert!(e.sf.released().is_empty());
}

#[test]
fn removing_the_layer_releases_its_buffers_after_the_compositor_saw_the_destroy() {
    let mut e = Env::new(Opts::default());
    let b1 = gbuf(0x61, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &b1);
    e.wait_mapped();
    e.commit(vec![], None, vec![2]);
    wait_until("released after the sync", || e.sf.released() == vec![(2, 0x61)]);
    let v = e.fake.view();
    assert_eq!(v.surfaces.len(), 1, "only the toplevel's surface is left");
    assert!(v.errors.is_empty());
}

#[test]
fn layer_removed_effect_is_idempotent_with_the_commit_list() {
    let mut e = Env::new(Opts::default());
    let b1 = gbuf(0x62, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &b1);
    e.wait_mapped();
    e.host.apply(HostEffect::LayerRemoved { layer_id: 2 });
    e.commit(vec![], None, vec![2]);
    wait_until("released once", || e.sf.released() == vec![(2, 0x62)]);
    e.settle();
    assert_eq!(e.sf.released().len(), 1);
    assert!(e.fake.errors().is_empty());
}

#[test]
fn fractional_scale_turns_android_pixels_into_logical_units() {
    // a 2.5 display: the Android display is 1080x2340 pixels, the window 432x936 logical units
    let mut e = Env::new(Opts { fractional: Some(300), auto_configure: Some((432, 936)), ..Opts::default() });
    let gb = gbuf(0x71, 1080, 2340, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    assert_eq!(v.top().geometry, Some((0, 0, 432, 936)));
    let size = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((size.width_px, size.height_px, size.scale120), (1080, 2340, 300));
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.dst, Some((432, 936)));
    assert_eq!(s.src, Some((0.0, 0.0, 1080.0, 2340.0)), "the source stays in buffer pixels");
    // a second layer at pixel (250, 500), 500x500: logical (100, 200), 200x200
    let b2 = gbuf(0x72, 500, 500, ab24(), Backing::Dmabuf);
    e.host.apply(import(3, &b2, 1));
    e.commit(vec![layer(3, 1, 7, &b2, 1, 250.0, 500.0)], Some(vec![2, 3]), vec![]);
    let v = e.fake.wait_ok("second layer", |v| v.subs_of(v.top().surface).len() == 2);
    let s2 = v.subs_of(v.top().surface)[1];
    assert_eq!((s2.position, s2.dst), ((100, 200), Some((200, 200))));
    // the compositor changes its mind: 2.0
    e.fake.send(Cmd::Scale(240));
    e.fake.wait_ok("rescaled", |v| v.subs_of(v.top().surface)[1].dst == Some((250, 250)));
    let size = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!(size.scale120, 240);
    assert_eq!((size.width_px, size.height_px), (864, 1872));
}

#[test]
fn z_order_is_the_subsurface_stacking_order() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let g: Vec<_> = (0..4).map(|i| gbuf(0x80 + i, 50, 50, ab24(), Backing::Dmabuf)).collect();
    let mut changed = vec![container(1, 7, 0.0, 0.0)];
    for (i, gb) in g.iter().enumerate() {
        e.host.apply(import(10 + i as i32, gb, 1));
        changed.push(layer(10 + i as i32, 1, 7, gb, 1, 10.0 * i as f32, 0.0));
    }
    e.commit(changed, Some(vec![10, 11, 12, 13]), vec![]);
    let v = e.wait_mapped();
    let order = |v: &View| -> Vec<i32> { v.subs_of(v.top().surface).iter().map(|s| s.position.0 / 10).collect() };
    e.fake.wait_ok("four subs", |v| v.subs_of(v.top().surface).len() == 4);
    assert_eq!(order(&e.fake.view()), vec![0, 1, 2, 3]);
    let _ = v;
    // raise layer 10 to the top: the committed order follows (positions identify the layers)
    e.commit(vec![], Some(vec![11, 12, 13, 10]), vec![]);
    e.fake.wait_ok("raised", |v| v.subs_of(v.top().surface).iter().map(|s| s.position.0 / 10).collect::<Vec<_>>() == vec![1, 2, 3, 0]);
    // reverse
    e.commit(vec![], Some(vec![13, 12, 11, 10]), vec![]);
    e.fake.wait_ok("reversed", |v| v.subs_of(v.top().surface).iter().map(|s| s.position.0 / 10).collect::<Vec<_>>() == vec![3, 2, 1, 0]);
    assert!(e.fake.errors().is_empty());
}

#[test]
fn an_unchanged_commit_sends_nothing() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x91, 100, 100, ab24(), Backing::Dmabuf);
    let c = e.open_window(7, &gb);
    e.wait_mapped();
    e.settle();
    let before = e.fake.view().log.len();
    // the same state again (a different commit id)
    e.commit(vec![layer(2, 1, 7, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    wait_until("presented immediately", || e.sf.presented().len() == 2);
    assert_eq!(e.sf.presented()[0], c);
    assert_eq!(e.fake.view().log.len(), before, "no request for an unchanged layer");
}

#[test]
fn a_hidden_layer_is_unmapped_and_its_buffer_is_let_go() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xa1, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let sub = v.subs_of(v.top().surface)[0].id;
    let wl = v.surfaces[&sub].buffer.unwrap();
    let mut hidden = layer(2, 1, 7, &gb, 1, 0.0, 0.0);
    hidden.visible = false;
    e.commit(vec![hidden], Some(vec![]), vec![]);
    let v = e.fake.wait_ok("unmapped", |v| v.surfaces[&sub].buffer.is_none());
    assert!(v.buffers[&wl].releasable);
    e.fake.send(Cmd::Release(wl));
    e.settle();
    assert!(e.sf.released().is_empty(), "the buffer is still the layer's current one");
    // shown again: the same buffer is attached again
    e.commit(vec![layer(2, 1, 7, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.fake.wait_ok("mapped again", |v| v.surfaces[&sub].buffer == Some(wl));
}

#[test]
fn a_solid_effect_layer_is_a_stretched_one_pixel_buffer() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let mut fx = snap(2, 7, "Background");
    fx.parent = Some(1);
    fx.kind = LayerKind::Effect;
    fx.visible = true;
    fx.color = Some([1.0, 0.0, 0.0]);
    fx.alpha = 1.0;
    fx.bounds = Some(rbsf::wire::FloatRect { left: 0.0, top: 0.0, right: 300.0, bottom: 400.0 });
    e.commit(vec![container(1, 7, 0.0, 0.0), fx], Some(vec![2]), vec![]);
    let v = e.wait_mapped();
    let s = e.fake.wait_ok("solid", |v| !v.subs_of(v.top().surface).is_empty());
    let s = s.subs_of(v.top().surface)[0].clone();
    assert_eq!(s.dst, Some((300, 400)));
    let b = &e.fake.view().buffers[&s.buffer.unwrap()];
    // ARGB8888 little endian bytes B G R A of premultiplied opaque red
    assert_eq!(b.pixel, Some(0xFFFF_0000));
    assert!(e.fake.errors().is_empty());
}

#[test]
fn alpha_uses_the_alpha_modifier_when_the_compositor_has_it() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xb1, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    let mut l = layer(2, 1, 7, &gb, 1, 0.0, 0.0);
    l.alpha = 0.5;
    e.commit(vec![l], None, vec![]);
    let v = e.fake.wait_ok("alpha", |v| v.subs_of(v.top().surface)[0].alpha.is_some());
    let a = v.subs_of(v.top().surface)[0].alpha.unwrap();
    assert!((a as i64 - 0x8000_0000i64).abs() < 0x100, "{a:#x}");
}

#[test]
fn without_the_alpha_modifier_alpha_is_ignored_not_fatal() {
    let mut e = Env::new(Opts::rubisco_today());
    let gb = gbuf(0xb2, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    let mut l = layer(2, 1, 7, &gb, 1, 0.0, 0.0);
    l.alpha = 0.5;
    e.commit(vec![l], None, vec![]);
    e.settle();
    assert!(e.fake.view().subs_of(e.fake.view().top().surface)[0].alpha.is_none());
    assert!(e.fake.errors().is_empty());
}

#[test]
fn opaque_formats_set_the_opaque_region() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xb3, 100, 50, fourcc(b"XB24"), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.opaque, vec![(0, 0, 100, 50)]);
    let gb2 = gbuf(0xb4, 100, 50, ab24(), Backing::Dmabuf);
    e.host.apply(import(3, &gb2, 1));
    e.commit(vec![layer(3, 1, 7, &gb2, 1, 0.0, 0.0)], Some(vec![2, 3]), vec![]);
    let v = e.fake.wait_ok("2 subs", |v| v.subs_of(v.top().surface).len() == 2);
    assert!(v.subs_of(v.top().surface)[1].opaque.is_empty(), "ARGB has alpha: no opaque region");
}

#[test]
fn rotation_flags_become_the_wayland_buffer_transform() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xb5, 100, 200, ab24(), Backing::Dmabuf);
    e.windows.set(7, WindowInfo::new("p", "t"));
    e.host.apply(import(2, &gb, 1));
    let mut l = layer(2, 1, 7, &gb, 1, 0.0, 0.0);
    l.buffer_transform = 4; // ROT_90: layer space is 200x100
    l.bounds = Some(rbsf::wire::FloatRect { left: 0.0, top: 0.0, right: 200.0, bottom: 100.0 });
    e.commit(vec![container(1, 7, 0.0, 0.0), l], Some(vec![2]), vec![]);
    e.wait_mapped();
    let v = e.fake.wait_ok("subsurface", |v| v.toplevels.iter().any(|t| t.alive) && !v.subs_of(v.top().surface).is_empty());
    let s = v.subs_of(v.top().surface)[0];
    assert_eq!(s.transform, 1, "ROT_90 clockwise is wl_output.transform 90");
    assert_eq!(s.dst, Some((200, 100)));
    assert_eq!(s.src, Some((0.0, 0.0, 200.0, 100.0)), "the source is in transformed buffer coordinates");
    assert!(v.errors.is_empty());
}

#[test]
fn the_title_can_change_while_the_window_is_open() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xc1, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.windows.set_title(7, "Renamed");
    e.handle.window_changed(7);
    e.fake.wait_ok("title", |v| v.top().title == "Renamed");
}

#[test]
fn keep_screen_on_creates_and_destroys_an_idle_inhibitor() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xc2, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let top = v.top().surface;
    e.handle.set_idle_inhibit(7, true);
    e.fake.wait_ok("inhibited", |v| v.surfaces[&top].inhibited);
    e.handle.set_idle_inhibit(7, false);
    e.fake.wait_ok("released", |v| !v.surfaces[&top].inhibited);
}

#[test]
fn keep_screen_on_without_the_protocol_is_harmless() {
    let mut e = Env::new(Opts::rubisco_today());
    let gb = gbuf(0xc3, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.handle.set_idle_inhibit(7, true);
    e.settle();
    assert!(e.fake.errors().is_empty());
}

#[test]
fn xdg_pings_are_answered() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0xc4, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Ping);
    e.fake.wait_ok("pong", |v| v.pongs == 1);
}

#[test]
fn the_output_reaches_the_output_sink() {
    let e = Env::new(Opts::default());
    wait_until("output", || !e.rec.outputs.lock().unwrap().is_empty());
    let o = e.rec.outputs.lock().unwrap()[0].clone();
    assert_eq!((o.width, o.height, o.refresh_mhz, o.name.as_str()), (1080, 2340, 60_000, "FAKE-1"));
    e.fake.send(Cmd::OutputMode(1920, 1080, 90_000));
    wait_until("mode change", || e.rec.outputs.lock().unwrap().len() == 2);
    assert_eq!(e.rec.outputs.lock().unwrap()[1].refresh_mhz, 90_000);
    let _ = Fence::NO_FENCE;
    let _ = Duration::from_secs(1);
}
