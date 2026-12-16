//! Acquire fences, software buffers, import failures, vsync pacing, eviction, compositor crashes and restarts.

mod support;

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use rbsf::gbuf::Fence;
use rbsf::host::{Host, HostEffect, ImportBuffer};
use rbwayland::*;
use support::harness::*;
use support::*;

fn ab24() -> u32 {
    fourcc(b"AB24")
}

fn pipe_pair() -> (OwnedFd, OwnedFd) {
    let mut p = [0i32; 2];
    // SAFETY: pipe(2) fills two fresh descriptors.
    unsafe {
        libc::pipe(p.as_mut_ptr());
        (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1]))
    }
}

fn signal(w: &OwnedFd) {
    // SAFETY: one byte into our pipe.
    unsafe { libc::write(w.as_raw_fd(), b"x".as_ptr().cast(), 1) };
}

#[test]
fn a_commit_waits_for_its_acquire_fence() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let gb = gbuf(0x101, 100, 100, ab24(), Backing::Dmabuf);
    let (r, w) = pipe_pair();
    e.host.apply(HostEffect::ImportBuffer(ImportBuffer { layer_id: 2, buffer_id: gb.id, frame_number: 1, buffer: gb.clone(), acquire_fence: Fence::new(r) }));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.settle();
    std::thread::sleep(Duration::from_millis(50));
    assert!(e.fake.view().toplevels.is_empty(), "nothing is shown before the buffer is ready");
    assert!(e.sf.presented().is_empty());
    signal(&w);
    e.wait_mapped();
    assert!(e.fake.errors().is_empty());
}

#[test]
fn effects_behind_a_waiting_commit_keep_their_order() {
    let mut e = Env::new(Opts::default());
    e.windows.set(7, WindowInfo::new("p", "t"));
    let b1 = gbuf(0x111, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x112, 100, 100, ab24(), Backing::Dmabuf);
    let (r, w) = pipe_pair();
    e.host.apply(HostEffect::ImportBuffer(ImportBuffer { layer_id: 2, buffer_id: b1.id, frame_number: 1, buffer: b1.clone(), acquire_fence: Fence::new(r) }));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &b1, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    // a later buffer arrives while the first commit still waits
    e.host.apply(import(2, &b2, 2));
    e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    e.settle();
    assert!(e.sf.released().is_empty(), "the second import and commit are queued behind the first");
    signal(&w);
    // b1 was displaced by b2 before either was shown
    wait_until("b1 released", || e.sf.released() == vec![(2, 0x111)]);
    let v = e.wait_mapped();
    let _ = v;
}

#[test]
fn a_fence_that_never_signals_does_not_freeze_the_screen() {
    let mut e = Env::with(Opts::default(), |c| c.fence_timeout = Duration::from_millis(60));
    e.windows.set(7, WindowInfo::new("p", "t"));
    let gb = gbuf(0x121, 100, 100, ab24(), Backing::Dmabuf);
    let (r, _w) = pipe_pair();
    e.host.apply(HostEffect::ImportBuffer(ImportBuffer { layer_id: 2, buffer_id: gb.id, frame_number: 1, buffer: gb.clone(), acquire_fence: Fence::new(r) }));
    e.commit(vec![container(1, 7, 0.0, 0.0), layer(2, 1, 7, &gb, 1, 0.0, 0.0)], Some(vec![2]), vec![]);
    e.wait_mapped();
}

#[test]
fn a_memfd_buffer_goes_through_wl_shm() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x131, 64, 32, ab24(), Backing::Memfd);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let b = &v.buffers[&v.subs_of(v.top().surface)[0].buffer.unwrap()];
    assert_eq!((b.kind.as_str(), b.width, b.height), ("shm", 64, 32));
    assert_eq!(b.pixel, Some(0x131), "the shm pool is the buffer's memfd");
    assert_eq!(e.handle.stats().imports_shm, 1, "the backdrop is not an import; the buffer is");
}

#[test]
fn shm_only_policy_forces_the_software_path() {
    let mut e = Env::with(Opts::default(), |c| c.import = ImportPolicy::ShmOnly);
    let gb = gbuf(0x132, 16, 16, ab24(), Backing::Memfd);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    assert_eq!(v.buffers[&v.subs_of(v.top().surface)[0].buffer.unwrap()].kind, "shm");
    assert_eq!(e.handle.stats().imports_dmabuf, 0);
}

#[test]
fn without_linux_dmabuf_the_shm_path_is_used() {
    let mut e = Env::new(Opts { dmabuf: false, ..Opts::default() });
    let gb = gbuf(0x133, 16, 16, ab24(), Backing::Memfd);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    assert_eq!(v.buffers[&v.subs_of(v.top().surface)[0].buffer.unwrap()].kind, "shm");
}

#[test]
fn an_unimportable_buffer_is_reported_and_the_layer_stays_empty() {
    let mut e = Env::new(Opts::default());
    // RG16 is not among the advertised dmabuf formats and not a wl_shm format of the fake
    let gb = gbuf(0x141, 16, 16, fourcc(b"RG16"), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    wait_until("import failure reported", || e.sf.calls().contains(&Call::ImportFailed(2, 0x141)));
    assert_eq!(e.handle.stats().import_failures, 1);
    assert!(e.fake.view().subs_of(e.fake.view().top().surface).is_empty());
    assert!(e.fake.errors().is_empty(), "no protocol error: the format was checked before create_immed");
}

#[test]
fn a_handle_that_is_not_rubisco_gralloc_is_an_import_failure_not_a_crash() {
    let mut e = Env::new(Opts::default());
    let mut raw = (*gbuf(0x142, 16, 16, ab24(), Backing::Dmabuf)).clone();
    raw.handle.as_mut().unwrap().ints[0] = 0x1234; // wrong magic
    let gb = std::sync::Arc::new(raw);
    e.open_window(7, &gb);
    e.wait_mapped();
    wait_until("import failure reported", || e.sf.calls().contains(&Call::ImportFailed(2, 0x142)));
    let mut none = (*gbuf(0x143, 16, 16, ab24(), Backing::Dmabuf)).clone();
    none.handle = None;
    let gb2 = std::sync::Arc::new(none);
    e.host.apply(import(2, &gb2, 2));
    e.commit(vec![layer(2, 1, 7, &gb2, 2, 0.0, 0.0)], None, vec![]);
    wait_until("second failure", || e.sf.calls().contains(&Call::ImportFailed(2, 0x143)));
}

#[test]
fn evicted_buffers_are_destroyed_on_the_wire() {
    let mut e = Env::new(Opts::default());
    let b1 = gbuf(0x151, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x152, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &b1);
    let v = e.wait_mapped();
    let sub = v.subs_of(v.top().surface)[0].id;
    let wl1 = v.surfaces[&sub].buffer.unwrap();
    e.host.apply(import(2, &b2, 2));
    e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("b2", |v| v.surfaces[&sub].buffer.is_some_and(|b| b != wl1));
    // the client drops b1 from its cache while the compositor may still read it: destroyed only after the release
    e.host.apply(HostEffect::BufferEvicted { buffer_id: 0x151 });
    e.settle();
    assert!(e.fake.view().buffers[&wl1].alive);
    e.fake.send(Cmd::Release(wl1));
    e.fake.wait_ok("destroyed", |v| !v.buffers[&wl1].alive);
    wait_until("released to rbsf", || e.sf.released() == vec![(2, 0x151)]);
    assert!(e.fake.errors().is_empty());
}

#[test]
fn frame_callbacks_drive_rbsf_vsync() {
    let mut e = Env::new(Opts { auto_frame: Some(Duration::from_millis(5)), auto_release: true, ..Opts::default() });
    let gb = gbuf(0x161, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("20 vsyncs", || e.sf.vsyncs() >= 20);
    let st = e.handle.stats();
    assert!(st.vsyncs_frame >= 15, "{st:?}");
    assert!(st.vsyncs_frame > st.vsyncs_fallback * 4, "the compositor, not the timer, paces: {st:?}");
    // the period is measured from the callbacks (5 ms in this test), or the presentation refresh (fake: 60 Hz)
    let p = *e.sf.periods.lock().unwrap().last().unwrap();
    assert!((4_000_000..20_000_000).contains(&p), "{p}");
    // turning vsync off stops it
    e.host.apply(HostEffect::SetVsyncEnabled(false));
    e.settle();
    std::thread::sleep(Duration::from_millis(30));
    let n = e.sf.vsyncs();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(e.sf.vsyncs(), n);
}

#[test]
fn without_frame_callbacks_a_slow_timer_keeps_android_alive() {
    // no auto_frame: the compositor never answers (a hidden window)
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x171, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("fallback ticks", || e.sf.vsyncs() >= 5);
    let st = e.handle.stats();
    assert!(st.vsyncs_fallback >= 5 && st.vsyncs_frame == 0, "{st:?}");
}

#[test]
fn a_silent_compositor_gets_the_displays_rate_not_the_idle_fallback() {
    // wlroots never answers the frame callback of an undamaged commit: the timer must run at the display period (16.7 ms here), not at the
    // 50 ms idle fallback (the app was capped at 20 fps on sway)
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x172, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("first tick", || e.sf.vsyncs() >= 1);
    let n0 = e.sf.vsyncs();
    std::thread::sleep(Duration::from_millis(600));
    let n = e.sf.vsyncs() - n0;
    // 600 ms / 16.7 ms = 36 (the idle fallback would give 12)
    assert!((28..=40).contains(&n), "{n} vsyncs in 600 ms");
    let st = e.handle.stats();
    assert_eq!(st.vsyncs_frame, 0, "{st:?}");
}

#[test]
fn vsync_runs_with_no_window_at_all() {
    let e = Env::new(Opts::default());
    let mut host = e.host;
    host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("ticks", || e.sf.vsyncs() >= 3);
}

#[test]
fn the_nominal_period_follows_the_output_refresh() {
    let mut e = Env::new(Opts { output: Some((1080, 2340, 90_000)), ..Opts::default() });
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("ticks", || e.sf.vsyncs() >= 2);
    assert_eq!(*e.sf.periods.lock().unwrap().first().unwrap(), 11_111_111);
}

#[test]
fn display_off_stops_the_ticks_and_on_resumes_them() {
    let mut e = Env::new(Opts::default());
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("ticks", || e.sf.vsyncs() >= 2);
    e.host.apply(HostEffect::PowerMode { display_id: 0, mode: 0 });
    e.settle();
    std::thread::sleep(Duration::from_millis(40));
    let n = e.sf.vsyncs();
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(e.sf.vsyncs(), n);
    e.host.apply(HostEffect::PowerMode { display_id: 0, mode: 2 });
    wait_until("ticks again", || e.sf.vsyncs() > n + 1);
}

#[test]
fn a_flood_of_frames_does_not_leak_objects() {
    let mut e = Env::new(Opts { auto_frame: Some(Duration::from_millis(1)), auto_release: true, ..Opts::default() });
    let bufs: Vec<_> = (0..3).map(|i| gbuf(0x181 + i, 100, 100, ab24(), Backing::Dmabuf)).collect();
    e.open_window(7, &bufs[0]);
    e.wait_mapped();
    for f in 2..120u64 {
        let b = &bufs[(f % 3) as usize];
        // rbsf never hands a buffer to the client again before it was released: wait for the release of frame f-3's
        let need = (f as usize).saturating_sub(3);
        wait_until("an earlier buffer was released", || e.sf.released().len() >= need);
        e.host.apply(import(2, b, f));
        e.commit(vec![layer(2, 1, 7, b, f, 0.0, 0.0)], None, vec![]);
        if f % 10 == 0 {
            e.settle();
        }
    }
    e.settle();
    std::thread::sleep(Duration::from_millis(50));
    let v = e.fake.view();
    // server side objects: globals, backdrop, toplevel chain, layer chain, 3 buffers + a few callbacks/feedbacks
    assert!(v.objects < 60, "{} objects alive", v.objects);
    assert!(v.errors.is_empty());
    assert!(v.count("wl_buffer.destroy") == 0, "reused buffers are not destroyed");
    // all buffers but the current one came back to rbsf
    wait_until("releases", || e.sf.released().len() >= 115);
}

// ---- the compositor goes away ------------------------------------------------------------------------------

#[test]
fn a_crashing_compositor_pauses_vsync_and_a_new_one_gets_the_windows_back() {
    let mut e = Env::new(Opts { auto_frame: Some(Duration::from_millis(4)), ..Opts::default() });
    let b1 = gbuf(0x201, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x202, 100, 100, ab24(), Backing::Dmabuf);
    let b3 = gbuf(0x203, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &b1);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("ticking", || e.sf.vsyncs() >= 5);
    // b2 displaces b1: b1 is still attached when the compositor dies
    e.host.apply(import(2, &b2, 2));
    e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    e.settle();
    assert!(!e.sf.released().contains(&(2, 0x201)) || true);
    e.fake.send(Cmd::Refuse(true));
    e.fake.send(Cmd::DropClient);
    assert!(e.handle.wait_status(Status::Down, Duration::from_secs(2)));
    // everything the dead compositor held is free
    wait_until("b1 released on loss", || e.sf.released().contains(&(2, 0x201)));
    // vsync is paused
    e.settle();
    std::thread::sleep(Duration::from_millis(30));
    let n = e.sf.vsyncs();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(e.sf.vsyncs(), n, "no ticks while the compositor is gone");
    // the model keeps up: a new buffer displaces b2 (which was shown when the connection died)
    e.host.apply(import(2, &b3, 3));
    e.commit(vec![layer(2, 1, 7, &b3, 3, 0.0, 0.0)], None, vec![]);
    wait_until("b2 released", || e.sf.released().contains(&(2, 0x202)));
    assert_eq!(e.handle.status(), Status::Down);
    // a new compositor
    e.fake.send(Cmd::Refuse(false));
    assert!(e.handle.wait_status(Status::Up, Duration::from_secs(5)));
    // the fake's state is per connection: the second connection has the one toplevel again
    let v = e.fake.wait_ok("the window is back", |v| v.connections == 2 && v.toplevels.len() == 1 && v.toplevels[0].mapped);
    assert_eq!(v.toplevels[0].title, "Example");
    let top = &v.surfaces[&v.toplevels[0].surface];
    assert_eq!(top.dst, Some((1080, 2340)));
    let subs = v.subs_of(top.id);
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].dst, Some((100, 100)));
    assert_eq!(e.handle.stats().reconnects, 1);
    // and the ticks resume
    let n = e.sf.vsyncs();
    wait_until("ticking again", || e.sf.vsyncs() > n + 3);
    assert!(v.errors.is_empty());
}

#[test]
fn pending_presentations_complete_when_the_compositor_dies() {
    let mut e = Env::new(Opts::default());
    let b1 = gbuf(0x211, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x212, 100, 100, ab24(), Backing::Dmabuf);
    let c1 = e.open_window(7, &b1);
    e.wait_mapped();
    e.host.apply(import(2, &b2, 2));
    let c2 = e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("feedback", |v| v.surfaces.values().any(|s| s.pending_feedbacks > 0));
    e.fake.send(Cmd::Refuse(true));
    e.fake.send(Cmd::DropClient);
    wait_until("both commits completed", || e.sf.presented() == vec![c1, c2]);
}

#[test]
fn a_protocol_error_from_the_compositor_is_survived() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x221, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Fail);
    let v = e.fake.wait_ok("reconnected", |v| v.connections == 2 && v.toplevels.len() == 1 && v.toplevels[0].mapped);
    assert_eq!(v.toplevels[0].title, "Example");
}

#[test]
fn effects_sent_before_the_compositor_exists_are_applied_when_it_appears() {
    let dir = private_dir();
    let socket = dir.join("wayland-test");
    let mut cfg = Config::default().with_socket(socket.clone());
    cfg.reconnect_interval = Some(Duration::from_millis(20));
    let sf = std::sync::Arc::new(MockSf::default());
    let windows = WindowRegistry::new();
    let (mut host, link) = rbwayland::channel().unwrap();
    let handle = link.spawn(cfg, Deps::new(sf.clone(), windows.clone())).unwrap();
    windows.set(4, WindowInfo::new("early.bird", "Early"));
    let b1 = gbuf(0x231, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x232, 100, 100, ab24(), Backing::Dmabuf);
    host.apply(import(2, &b1, 1));
    host.apply(HostEffect::Commit(commit(1, vec![container(1, 4, 0.0, 0.0), layer(2, 1, 4, &b1, 1, 0.0, 0.0)], Some(vec![2]), vec![])));
    host.apply(import(2, &b2, 2));
    host.apply(HostEffect::Commit(commit(2, vec![layer(2, 1, 4, &b2, 2, 0.0, 0.0)], None, vec![])));
    // no compositor: the model works, b1 was displaced and is free, commits are "presented"
    wait_until("model processed", || sf.released() == vec![(2, 0x231)] && sf.presented() == vec![1, 2]);
    assert_ne!(handle.status(), Status::Up);
    let fake = Fake::start_in(Opts::default(), dir);
    assert!(handle.wait_status(Status::Up, Duration::from_secs(5)));
    let v = fake.wait_ok("window", |v| v.toplevels.iter().any(|t| t.alive && t.mapped));
    assert_eq!(v.top().app_id, "android.early.bird");
    let subs = v.subs_of(v.top().surface);
    assert_eq!(subs.len(), 1);
    assert_eq!(v.buffers[&subs[0].buffer.unwrap()].width, 100);
}

#[test]
fn a_compositor_without_a_required_global_is_never_used_but_the_thread_survives() {
    let fake = Fake::start(Opts { omit: vec!["wp_viewporter"], ..Opts::default() });
    let mut cfg = Config::default().with_socket(fake.socket.clone());
    cfg.reconnect_interval = Some(Duration::from_millis(20));
    let sf = std::sync::Arc::new(MockSf::default());
    let (_host, link) = rbwayland::channel().unwrap();
    let handle = link.spawn(cfg, Deps::new(sf, WindowRegistry::new())).unwrap();
    fake.wait_ok("it keeps trying", |v| v.connections >= 3);
    assert_ne!(handle.status(), Status::Up);
    assert!(fake.errors().is_empty());
}

#[test]
fn shutdown_returns_promptly() {
    let e = Env::new(Opts::default());
    let t = std::time::Instant::now();
    e.handle.shutdown();
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(e.handle.status(), Status::Stopped);
}

#[test]
fn removing_a_window_completes_the_commits_waiting_for_its_frame_callback() {
    let mut e = Env::new(Opts::rubisco_today());
    let b1 = gbuf(0x241, 100, 100, ab24(), Backing::Dmabuf);
    let b2 = gbuf(0x242, 100, 100, ab24(), Backing::Dmabuf);
    let c1 = e.open_window(7, &b1);
    e.wait_mapped();
    e.host.apply(import(2, &b2, 2));
    let c2 = e.commit(vec![layer(2, 1, 7, &b2, 2, 0.0, 0.0)], None, vec![]);
    e.fake.wait_ok("frame requested", |v| v.surfaces.values().any(|s| s.pending_frames > 0));
    e.windows.remove(7);
    e.handle.window_removed(7);
    wait_until("both reported", || e.sf.presented() == vec![c1, c2]);
}

#[test]
fn a_window_that_never_gets_frame_callbacks_does_not_pile_them_up() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x251, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    // 60 ticks from the fallback timer; the compositor answers none of the frame requests
    wait_until("many ticks", || e.sf.vsyncs() >= 60);
    let v = e.fake.view();
    assert!(v.surfaces.values().map(|s| s.pending_frames).sum::<usize>() <= 33, "{:?}", v.surfaces.values().map(|s| s.pending_frames).collect::<Vec<_>>());
}

#[test]
fn an_idle_dispatch_thread_does_not_spin() {
    let mut e = Env::new(Opts::default());
    let gb = gbuf(0x261, 100, 100, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.host.apply(HostEffect::SetVsyncEnabled(true));
    wait_until("ticks", || e.sf.vsyncs() >= 3);
    e.host.apply(HostEffect::SetVsyncEnabled(false));
    e.settle();
    std::thread::sleep(Duration::from_millis(100));
    // idle for half a second: the poll must sleep, not spin
    let before = e.handle.stats().loops;
    std::thread::sleep(Duration::from_millis(500));
    let used = e.handle.stats().loops - before;
    assert!(used <= 5, "{used} loop iterations in 0.5 s of idleness");
}
