//! rbwayland on the REAL rbsf core: layers and transactions are created the way libgui's calls end up in `Core`
//! (the same API the rbsf scenario tests use); rbsf's host is our `WaylandHost`, its vsync comes from the fake
//! compositor's frame callbacks, and the buffers and presents travel the whole way back.

mod support;

use std::sync::Arc;
use std::time::Duration;

use rbsf::core::*;
use rbsf::gbuf::GraphicBuffer;
use rbsf::host::*;
use rbsf::layer_state::*;
use rbsf::service::{monotonic_ns, ServerConfig, SurfaceFlinger};
use rbwayland::{Config as WlConfig, Deps, Handle, Status, WindowInfo as WlWindowInfo, WindowRegistry};
use support::harness::*;
use support::*;

const TOKEN: BinderKey = 0xA;

struct World {
    sf: SurfaceFlinger,
    fake: Fake,
    handle: Handle,
    windows: Arc<WindowRegistry>,
    rec: Arc<Rec>,
    client: ClientId,
    next_tx: u64,
    frame: u64,
}

impl World {
    fn new(opts: Opts) -> World {
        let fake = Fake::start(opts);
        let mut cfg = WlConfig::default().with_socket(fake.socket.clone());
        cfg.fallback_vsync = Duration::from_millis(20);
        let (host, link) = rbwayland::channel().unwrap();
        let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(host));
        let windows = WindowRegistry::new();
        let rec = Arc::new(Rec::default());
        let deps = Deps { sf: Arc::new(sf.clone()), windows: windows.clone(), sizes: rec.clone(), closes: rec.clone(), outputs: rec.clone(), input: None, data: None };
        let handle = link.spawn(cfg, deps).unwrap();
        assert!(handle.wait_status(Status::Up, Duration::from_secs(5)));
        let client = sf.with_core(|c| c.create_client(1234, 10000));
        World { sf, fake, handle, windows, rec, client, next_tx: 1, frame: 0 }
    }

    fn layer(&self, name: &str, flags: i32, parent: Option<LayerId>, task: i32) -> LayerId {
        let mut md = LayerMetadata::default();
        md.set_i32(METADATA_TASK_ID, task);
        self.sf.with_core(|c| c.create_layer(self.client, name, flags, parent, parent.is_some(), md, PERM_ALL).unwrap().layer_id)
    }

    fn send(&mut self, states: Vec<ResolvedState>) {
        let mut t = Transaction::new(self.next_tx, TOKEN);
        self.next_tx += 1;
        t.desired_present_time = monotonic_ns();
        t.is_auto_timestamp = true;
        t.states = states;
        self.sf.with_core(|c| c.queue_transaction(t, monotonic_ns()));
    }

    fn buffer(&mut self, layer: LayerId, gb: &GraphicBuffer) -> ResolvedState {
        self.frame += 1;
        let mut s = LayerState::default();
        s.layer_id = layer;
        s.what = what::E_BUFFER_CHANGED;
        s.buffer_data = Some(BufferData { flags: buffer_flags::FRAME_NUMBER_CHANGED, buffer: Some(gb.clone()), frame_number: self.frame, producer_id: 1, ..Default::default() });
        let mut r = ResolvedState::new(s, Some(layer));
        r.release_listener = Some(0x77);
        // BLASTBufferQueue always registers an ON_COMPLETE callback with a frame: the release of the displaced buffer
        // rides its stats when the compositor releases before it presents
        r.state.what |= what::E_HAS_LISTENER_CALLBACKS_CHANGED;
        r.listeners = vec![(0x11, vec![CallbackId { id: self.frame as i64, kind: 0 }])];
        r
    }

    fn position(&self, layer: LayerId, x: f32, y: f32) -> ResolvedState {
        let mut s = LayerState::default();
        s.layer_id = layer;
        s.what = what::E_POSITION_CHANGED;
        s.x = x;
        s.y = y;
        ResolvedState::new(s, Some(layer))
    }

    fn hidden(&self, layer: LayerId, hide: bool) -> ResolvedState {
        let mut s = LayerState::default();
        s.layer_id = layer;
        s.what = what::E_FLAGS_CHANGED;
        s.flags = if hide { layer_flags::E_LAYER_HIDDEN } else { 0 };
        s.mask = layer_flags::E_LAYER_HIDDEN;
        ResolvedState::new(s, Some(layer))
    }
}

fn gb(id: u64, w: i32, h: i32) -> GraphicBuffer {
    (*gbuf(id, w, h, fourcc(b"AB24"), Backing::Dmabuf)).clone()
}

#[test]
fn a_window_from_the_first_buffer_to_the_release_of_the_last() {
    let mut w = World::new(Opts { auto_frame: Some(Duration::from_millis(4)), auto_release: true, ..Opts::default() });
    w.windows.set(7, WlWindowInfo::new("com.example.app", "Example"));
    let task = w.layer("Task=7", create_flags::E_FX_SURFACE_CONTAINER, None, 7);
    let win = w.layer("Window", create_flags::E_FX_SURFACE_BUFFER_STATE, Some(task), 7);
    let b1 = gb(0x301, 1080, 2340);
    let (p, b) = (w.position(win, 0.0, 0.0), w.buffer(win, &b1));
    w.send(vec![p, b]);
    // nothing calls vsync but the compositor's frame callbacks (and the fallback timer until the window exists)
    let v = w.fake.wait_ok("the window is mapped with its buffer", |v| v.toplevels.iter().any(|t| t.alive && t.mapped) && v.toplevels.iter().all(|t| !t.alive || !v.subs_of(t.surface).is_empty()));
    let top = v.top();
    assert_eq!(top.app_id, "android.com.example.app");
    let sub = v.subs_of(top.surface)[0];
    assert_eq!(v.buffers[&sub.buffer.unwrap()].kind, "dmabuf");
    assert_eq!(sub.dst, Some((1080, 2340)));
    // the frame is presented and the transaction queue empty
    wait_until("present reported", || w.sf.with_core(|c| c.pending_present_count()) == 0);
    // frame 2: b1 is displaced and the (auto releasing) compositor gives it back through rbwayland to the core
    let b2 = gb(0x302, 1080, 2340);
    let b = w.buffer(win, &b2);
    w.send(vec![b]);
    wait_until("b1 handed back to rbsf", || w.sf.with_core(|c| c.awaiting_ids(win)).is_empty() && w.sf.with_core(|c| c.snapshot(win).and_then(|s| s.buffer.as_ref().map(|b| b.buffer_id))) == Some(0x302));
    // frames keep flowing
    for i in 0..30u64 {
        let g = gb(0x400 + i, 1080, 2340);
        let b = w.buffer(win, &g);
        w.send(vec![b]);
        wait_until("a frame at a time", || w.sf.with_core(|c| c.snapshot(win).and_then(|s| s.buffer.as_ref().map(|b| b.buffer_id))) == Some(0x400 + i));
    }
    wait_until("everything displaced came back", || w.sf.with_core(|c| c.awaiting_ids(win)).is_empty());
    assert!(w.fake.errors().is_empty(), "{:?}", w.fake.errors());
    // the vsync that applied all this was the compositor's
    assert!(w.handle.stats().vsyncs_frame > 10, "{:?}", w.handle.stats());
}

#[test]
fn an_android_pixel_size_from_the_shell_is_what_the_task_gets() {
    let mut w = World::new(Opts { auto_frame: Some(Duration::from_millis(4)), auto_release: true, fractional: Some(300), auto_configure: Some((432, 936)), ..Opts::default() });
    w.windows.set(3, WlWindowInfo::new("a.b", "T"));
    let task = w.layer("Task=3", create_flags::E_FX_SURFACE_CONTAINER, None, 3);
    let win = w.layer("Window", create_flags::E_FX_SURFACE_BUFFER_STATE, Some(task), 3);
    let g = gb(0x501, 1080, 2340);
    let b = w.buffer(win, &g);
    w.send(vec![b]);
    wait_until("size reported", || !w.rec.sizes.lock().unwrap().is_empty());
    let (t, s) = w.rec.sizes.lock().unwrap()[0];
    assert_eq!((t, s.width_px, s.height_px), (3, 1080, 2340));
    w.fake.wait_ok("mapped", |v| v.toplevels.iter().any(|t| t.mapped));
    // the task moves: the layer position changes, the window origin follows the task container
    let (p, c) = (w.position(task, 100.0, 200.0), w.position(win, 0.0, 0.0));
    w.send(vec![p, c]);
    let v = w.fake.view();
    // origin = container position: the layer stays at (0, 0) of the window
    let sub = v.subs_of(v.top().surface)[0];
    assert_eq!(sub.position, (0, 0));
}

#[test]
fn hiding_and_showing_a_layer_unmaps_and_remaps_it() {
    let mut w = World::new(Opts { auto_frame: Some(Duration::from_millis(4)), auto_release: true, ..Opts::default() });
    w.windows.set(7, WlWindowInfo::new("p", "t"));
    let task = w.layer("Task=7", create_flags::E_FX_SURFACE_CONTAINER, None, 7);
    let win = w.layer("Window", create_flags::E_FX_SURFACE_BUFFER_STATE, Some(task), 7);
    let g = gb(0x601, 200, 200);
    let b = w.buffer(win, &g);
    w.send(vec![b]);
    w.fake.wait_ok("mapped", |v| v.toplevels.iter().any(|t| t.mapped) && v.surfaces.values().any(|s| s.role == "Sub" && s.buffer.is_some()));
    let h = w.hidden(win, true);
    w.send(vec![h]);
    w.fake.wait_ok("unmapped", |v| v.surfaces.values().filter(|s| s.role == "Sub").all(|s| s.buffer.is_none()));
    let h = w.hidden(win, false);
    w.send(vec![h]);
    w.fake.wait_ok("mapped again", |v| v.surfaces.values().any(|s| s.role == "Sub" && s.buffer.is_some()));
    assert!(w.fake.errors().is_empty());
}
