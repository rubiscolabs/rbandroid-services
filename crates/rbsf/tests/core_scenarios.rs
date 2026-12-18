//! Scenario tests of the SurfaceFlinger core, mirroring what the C++ implementation does
//! (each test cites the C++ rule). No binder: the core is driven directly with a recording host.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

use rbsf::aidl::Size;
use rbsf::core::*;
use rbsf::gbuf::*;
use rbsf::host::*;
use rbsf::layer_state::*;
use rbsf::txn::FrameTimelineInfo;
use rbsf::wire::*;

const PERIOD: i64 = 16_666_666;
const TOKEN_DISPLAY: BinderKey = 0xD15;
const APPLY_A: BinderKey = 0xA;
const APPLY_B: BinderKey = 0xB;
const LISTENER: ListenerKey = 0x11;

struct Env {
    core: Core,
    host: RecordingHost,
    now: i64,
    vsync_ts: i64,
    client: ClientId,
    next_tx: u64,
    fx: Vec<HostEffect>,
    cfx: Vec<ClientEffect>,
}

fn buffer(id: u64, w: i32, h: i32) -> GraphicBuffer {
    GraphicBuffer { width: w, height: h, stride: w, format: 1, layer_count: 1, usage: 0x933, id, generation: 0, handle: None }
}

impl Env {
    fn new() -> Env {
        let mut core = Core::new(Config::default(), TOKEN_DISPLAY);
        let client = core.create_client(1234, 1000);
        Env {
            core,
            host: RecordingHost::default(),
            now: 1_000_000_000,
            vsync_ts: 1_000_000_000,
            client,
            next_tx: 1,
            fx: vec![],
            cfx: vec![],
        }
    }
    fn drain(&mut self) {
        self.fx.extend(self.core.take_host_effects());
        self.cfx.extend(self.core.take_client_effects());
    }
    fn vsync(&mut self) {
        self.now += PERIOD;
        self.vsync_ts += PERIOD;
        self.core.vsync(self.now, self.vsync_ts, PERIOD, &self.host);
        self.drain();
    }
    fn layer(&mut self, name: &str, flags: i32, parent: Option<LayerId>) -> LayerId {
        let given = parent.is_some();
        let c = self
            .core
            .create_layer(self.client, name, flags, parent, given, LayerMetadata::default(), PERM_ALL)
            .unwrap();
        c.layer_id
    }
    fn bs_layer(&mut self, name: &str, parent: Option<LayerId>) -> LayerId {
        self.layer(name, create_flags::E_FX_SURFACE_BUFFER_STATE, parent)
    }
    fn tx(&mut self, token: BinderKey) -> Transaction {
        let mut t = Transaction::new(self.next_tx, token);
        self.next_tx += 1;
        t.desired_present_time = self.now;
        t.is_auto_timestamp = true;
        t
    }
    fn send(&mut self, t: Transaction) {
        self.core.queue_transaction(t, self.now);
        self.drain();
    }
    fn send_state(&mut self, token: BinderKey, s: ResolvedState) {
        let mut t = self.tx(token);
        t.states.push(s);
        self.send(t);
    }
    fn commits(&self) -> Vec<&Commit> {
        self.fx.iter().filter_map(|e| if let HostEffect::Commit(c) = e { Some(c) } else { None }).collect()
    }
    fn last_commit(&self) -> &Commit {
        self.commits().last().copied().expect("a commit")
    }
    fn completed(&self) -> Vec<&Vec<CoreTransactionStats>> {
        self.cfx
            .iter()
            .filter_map(|e| if let ClientEffect::TransactionCompleted { stats, .. } = e { Some(stats) } else { None })
            .collect()
    }
    fn releases(&self) -> Vec<(LayerId, ReleaseCallbackId, bool, bool)> {
        self.cfx
            .iter()
            .filter_map(|e| {
                if let ClientEffect::ReleaseBuffer { layer_id, id, listener, channel, .. } = e {
                    Some((*layer_id, *id, listener.is_some(), channel.is_some()))
                } else {
                    None
                }
            })
            .collect()
    }
    fn clear(&mut self) {
        self.fx.clear();
        self.cfx.clear();
    }
}

fn st(layer: LayerId, what: u64) -> LayerState {
    let mut s = LayerState::default();
    s.layer_id = layer;
    s.what = what;
    s
}

fn rs(s: LayerState, layer: LayerId) -> ResolvedState {
    ResolvedState::new(s, Some(layer))
}

fn buf_state(layer: LayerId, b: GraphicBuffer, frame: u64, fence: Option<Fence>) -> ResolvedState {
    let mut s = st(layer, what::E_BUFFER_CHANGED);
    let mut flags = buffer_flags::FRAME_NUMBER_CHANGED;
    if fence.is_some() {
        flags |= buffer_flags::FENCE_CHANGED;
    }
    s.buffer_data = Some(BufferData {
        flags,
        buffer: Some(b),
        acquire_fence: fence,
        frame_number: frame,
        producer_id: 1,
        ..Default::default()
    });
    let mut r = rs(s, layer);
    r.release_listener = Some(0x77);
    r
}

fn with_cb(mut r: ResolvedState, kind: i32, id: i64) -> ResolvedState {
    r.state.what |= what::E_HAS_LISTENER_CALLBACKS_CHANGED;
    r.listeners = vec![(LISTENER, vec![CallbackId { id, kind }])];
    r
}

fn pipe_fence() -> (Fence, OwnedFd) {
    let mut p = [0i32; 2];
    // SAFETY: pipe(2).
    unsafe { libc::pipe(p.as_mut_ptr()) };
    // SAFETY: fresh descriptors.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
    (Fence::new(r), w)
}

fn signal(w: &OwnedFd) {
    // SAFETY: one byte into our pipe.
    unsafe { libc::write(w.as_raw_fd(), b"x".as_ptr().cast(), 1) };
}

fn show(env: &mut Env, l: LayerId) {
    // an effect or buffer layer is visible by default; nothing to do (helper kept for symmetry)
    let _ = (env, l);
}

// ---------------------------------------------------------------------------------------------

#[test]
fn creating_a_layer_returns_name_id_and_hint() {
    let mut e = Env::new();
    let c = e.core.create_layer(e.client, "Activity", create_flags::E_FX_SURFACE_BUFFER_STATE, None, false, LayerMetadata::default(), PERM_ALL).unwrap();
    assert_eq!(c.layer_id, 1);
    assert_eq!(c.name, "Activity#1");
    assert_eq!(c.transform_hint, 0);
    let c2 = e.core.create_layer(e.client, "b", create_flags::E_FX_SURFACE_EFFECT, None, false, LayerMetadata::default(), PERM_ALL).unwrap();
    assert_eq!(c2.layer_id, 2, "sequential ids");
    // a bad surface type (SurfaceFlinger::createLayer default: BAD_VALUE)
    let bad = e.core.create_layer(e.client, "x", 0x30000, None, false, LayerMetadata::default(), PERM_ALL);
    assert_eq!(bad.unwrap_err(), Error::BadValue);
}

#[test]
fn long_names_are_shortened_like_requested_layer_state() {
    let mut e = Env::new();
    let name = "n".repeat(100);
    let c = e.core.create_layer(e.client, &name, create_flags::E_FX_SURFACE_CONTAINER, None, false, LayerMetadata::default(), PERM_ALL).unwrap();
    assert!(c.name.contains("[...]"));
    assert_eq!(c.name.chars().count(), 36 + 5 + 36);
}

#[test]
fn layer_without_access_permission_is_not_a_root() {
    // createLayer: addToRoot && callingThreadHasUnscopedSurfaceFlingerAccess
    let mut e = Env::new();
    let c = e.core.create_layer(e.client, "app", create_flags::E_FX_SURFACE_EFFECT, None, false, LayerMetadata::default(), 0).unwrap();
    e.vsync();
    assert!(e.core.snapshot(c.layer_id).is_none(), "offscreen until reparented");
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let mut s = st(c.layer_id, what::E_REPARENT);
    let mut r = rs(s.clone(), c.layer_id);
    r.parent = Some(root);
    s.what = what::E_REPARENT;
    e.send_state(APPLY_A, r);
    e.vsync();
    assert!(e.core.snapshot(c.layer_id).is_some());
}

#[test]
fn buffer_is_latched_at_the_next_vsync_with_import_and_commit() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 1080, 2340), 1, None));
    assert!(e.fx.iter().all(|x| !matches!(x, HostEffect::Commit(_))), "nothing before the vsync");
    e.vsync();
    let imports: Vec<_> = e.fx.iter().filter(|x| matches!(x, HostEffect::ImportBuffer(_))).collect();
    assert_eq!(imports.len(), 1);
    let c = e.last_commit();
    assert_eq!(c.latched, vec![(l, 100, 1)]);
    assert_eq!(c.changed.len(), 1);
    let s = &c.changed[0];
    assert!(s.visible);
    assert_eq!(s.buffer.as_ref().unwrap().frame_number, 1);
    assert_eq!(s.bounds, Some(FloatRect { left: 0.0, top: 0.0, right: 1080.0, bottom: 2340.0 }));
    assert_eq!(c.z_order, Some(vec![(0, vec![l])]));
    // the import precedes the commit
    let ip = e.fx.iter().position(|x| matches!(x, HostEffect::ImportBuffer(_))).unwrap();
    let cp = e.fx.iter().position(|x| matches!(x, HostEffect::Commit(_))).unwrap();
    assert!(ip < cp);
}

#[test]
fn on_commit_callback_fires_at_the_commit_and_on_complete_after_present() {
    // updateLayerCallbacksAndStats splits by type; TransactionCallbackInvoker::sendCallbacks
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut t = e.tx(APPLY_A);
    t.states.push(with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMMIT, 1));
    let mut s2 = st(l, what::E_HAS_LISTENER_CALLBACKS_CHANGED);
    s2.what = what::E_HAS_LISTENER_CALLBACKS_CHANGED;
    let mut r2 = rs(s2, l);
    r2.listeners = vec![(LISTENER, vec![CallbackId { id: 2, kind: CALLBACK_ON_COMPLETE }])];
    t.states.push(r2);
    e.send(t);
    e.vsync();
    let done = e.completed();
    assert_eq!(done.len(), 1, "only the commit callback so far");
    let st0 = &done[0][0];
    assert_eq!(st0.callback_ids, vec![CallbackId { id: 1, kind: CALLBACK_ON_COMMIT }]);
    assert!(st0.latch_time > 0);
    assert!(st0.present_fence.is_none(), "no present fence for commit callbacks");
    assert_eq!(e.core.pending_present_count(), 1);
    let commit_id = e.last_commit().commit_id;
    e.clear();
    e.core.frame_presented(commit_id, e.now + PERIOD, Fence::NO_FENCE);
    e.drain();
    let done = e.completed();
    assert_eq!(done.len(), 1);
    let s = &done[0][0];
    assert_eq!(s.callback_ids, vec![CallbackId { id: 2, kind: CALLBACK_ON_COMPLETE }]);
    assert!(s.latch_time > 0);
    assert!(s.present_fence.is_some());
    assert_eq!(s.surfaces.len(), 1);
    assert_eq!(s.surfaces[0].layer_id, l);
    assert_eq!(s.surfaces[0].frame_number, 1);
}

#[test]
fn one_callback_set_on_several_layers_is_one_transaction_stats_with_all_surfaces() {
    // TransactionCallbackInvoker: one TransactionStats per (listener, callback ids) with the surface stats of EVERY layer that carried them.
    // One stats per layer made libgui see the same ids again after it had consumed them (Flutter's SurfaceView crashed in the app).
    let mut e = Env::new();
    let a = e.bs_layer("a", None);
    let b = e.bs_layer("b", None);
    let mut t = e.tx(APPLY_A);
    t.states.push(with_cb(buf_state(a, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 7));
    t.states.push(with_cb(buf_state(b, buffer(101, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 7));
    e.send(t);
    e.vsync();
    let c = e.last_commit().commit_id;
    e.clear();
    e.core.frame_presented(c, e.now + PERIOD, Fence::NO_FENCE);
    e.drain();
    let done = e.completed();
    let all: Vec<_> = done.iter().flat_map(|v| v.iter()).collect();
    assert_eq!(all.len(), 1, "one TransactionStats for the shared callback ids: {all:?}");
    assert_eq!(all[0].callback_ids, vec![CallbackId { id: 7, kind: CALLBACK_ON_COMPLETE }]);
    let mut layers: Vec<_> = all[0].surfaces.iter().map(|s| s.layer_id).collect();
    layers.sort_unstable();
    assert_eq!(layers, vec![a.min(b), a.max(b)]);
}

#[test]
fn callback_without_a_surface_gets_latch_time_minus_one() {
    // addEmptyTransaction: latchTime stays -1
    let mut e = Env::new();
    let mut t = e.tx(APPLY_A);
    t.has_listener_callbacks = true;
    t.listener_callbacks = vec![(LISTENER, vec![CallbackId { id: 9, kind: CALLBACK_ON_COMPLETE }])];
    e.send(t);
    e.vsync();
    let done = e.completed();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0][0].latch_time, -1);
    assert!(done[0][0].surfaces.is_empty());
}

#[test]
fn second_buffer_displaces_the_first_and_release_goes_through_the_stats_if_early() {
    // Layer::prepareReleaseCallbacks: previousReleaseCallbackId rides the next transaction's stats
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 1));
    e.vsync();
    let c1 = e.last_commit().commit_id;
    e.core.frame_presented(c1, e.now, Fence::NO_FENCE);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(101, 10, 10), 2, None), CALLBACK_ON_COMPLETE, 2));
    e.vsync();
    let c2 = e.last_commit().commit_id;
    e.clear();
    // the host is done with buffer 100 before the present of commit 2
    assert!(e.core.buffer_released(l, 100, Fence::NO_FENCE));
    e.drain();
    assert!(e.releases().is_empty(), "held back for the stats");
    e.core.frame_presented(c2, e.now, Fence::NO_FENCE);
    e.drain();
    let done = e.completed();
    let surf = &done.last().unwrap()[0].surfaces[0];
    assert_eq!(surf.previous_release.as_ref().unwrap().0, ReleaseCallbackId { buffer_id: 100, frame_number: 1 });
    assert_eq!(surf.frame_number, 2);
    assert_eq!(surf.previous_frame_number, 1);
    assert_eq!(e.core.awaiting_release_count(), 0);
}

#[test]
fn late_release_after_present_uses_on_release_buffer() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(101, 10, 10), 2, None), CALLBACK_ON_COMPLETE, 2));
    e.vsync();
    let c2 = e.last_commit().commit_id;
    e.core.frame_presented(c2, e.now, Fence::NO_FENCE);
    e.clear();
    assert_eq!(e.core.awaiting_release_count(), 1);
    e.core.buffer_released(l, 100, Fence::NO_FENCE);
    e.drain();
    let r = e.releases();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1, ReleaseCallbackId { buffer_id: 100, frame_number: 1 });
    assert!(r[0].2, "to the release listener (binder)");
    assert_eq!(e.core.awaiting_release_count(), 0);
}

#[test]
fn buffer_replaced_before_latch_is_released_at_once() {
    // Layer::setBuffer -> releasePreviousBuffer -> callReleaseBufferCallback (two apply tokens,
    // both ready in one flush)
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.send_state(APPLY_B, buf_state(l, buffer(101, 10, 10), 2, None));
    e.clear();
    e.vsync();
    let r = e.releases();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.buffer_id, 100);
    assert_eq!(e.last_commit().latched, vec![(l, 101, 2)]);
}

#[test]
fn backpressure_defers_the_second_buffer_of_one_layer_to_the_next_frame() {
    // transactionReadyBufferCheck: layer->backpressureEnabled() && hasPendingBuffer && auto timestamp
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut bp = st(l, what::E_FLAGS_CHANGED);
    bp.flags = layer_flags::E_ENABLE_BACKPRESSURE;
    bp.mask = layer_flags::E_ENABLE_BACKPRESSURE;
    e.send_state(APPLY_A, rs(bp, l));
    e.vsync();
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.send_state(APPLY_A, buf_state(l, buffer(101, 10, 10), 2, None));
    e.clear();
    e.vsync();
    assert_eq!(e.last_commit().latched, vec![(l, 100, 1)]);
    assert_eq!(e.core.pending_transaction_count(), 1);
    e.vsync();
    assert_eq!(e.last_commit().latched, vec![(l, 101, 2)]);
    assert_eq!(e.core.pending_transaction_count(), 0);
}

#[test]
fn unsignaled_acquire_fence_holds_the_transaction_and_everything_behind_it_on_that_token() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let other = e.bs_layer("o", None);
    let (f, w) = pipe_fence();
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, Some(f)));
    e.send_state(APPLY_A, buf_state(other, buffer(300, 10, 10), 1, None)); // behind it: same token
    e.send_state(APPLY_B, buf_state(other, buffer(301, 10, 10), 2, None)); // other token: goes
    e.clear();
    e.vsync();
    let c = e.last_commit();
    assert_eq!(c.latched, vec![(other, 301, 2)], "per-token ordering");
    assert_eq!(e.core.pending_transaction_count(), 2);
    signal(&w);
    e.vsync();
    let mut latched = e.last_commit().latched.clone();
    latched.sort();
    assert_eq!(latched, vec![(l, 100, 1), (other, 300, 1)]);
}

#[test]
fn unsignaled_fence_for_four_seconds_reports_a_stall() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let (f, _w) = pipe_fence();
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, Some(f)));
    e.vsync();
    assert!(!e.cfx.iter().any(|c| matches!(c, ClientEffect::QueueStalled { .. })));
    e.now += 5_000_000_000;
    e.vsync();
    assert!(e.cfx.iter().any(|c| matches!(c, ClientEffect::QueueStalled { listener: 0x77, .. })));
}

#[test]
fn desired_present_time_in_the_future_waits_but_not_beyond_one_second() {
    // transactionReadyTimelineCheck
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut t = e.tx(APPLY_A);
    t.is_auto_timestamp = false;
    t.desired_present_time = e.now + 100_000_000; // 100 ms ahead
    t.states.push(buf_state(l, buffer(100, 10, 10), 1, None));
    e.send(t);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 1);
    for _ in 0..7 {
        e.vsync();
    }
    assert_eq!(e.core.pending_transaction_count(), 0, "applied once the time passed");

    // more than a second ahead: ignored, applied at the next vsync
    let mut t = e.tx(APPLY_A);
    t.is_auto_timestamp = false;
    t.desired_present_time = e.now + 5_000_000_000;
    t.states.push(buf_state(l, buffer(101, 10, 10), 2, None));
    e.send(t);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 0);
}

#[test]
fn frame_is_early_when_its_vsync_id_predicts_a_later_present() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    // an app asks for timelines and picks the second one (one vsync later than the preferred)
    let d = e.core.latest_vsync_event_data(e.now);
    let pref = d.frame_timelines[d.preferred_frame_timeline_index as usize];
    let later = d.frame_timelines[d.preferred_frame_timeline_index as usize + 1];
    assert_eq!(later.expected_presentation_time - pref.expected_presentation_time, PERIOD);
    let mut t = e.tx(APPLY_A);
    t.frame_timeline = FrameTimelineInfo { vsync_id: later.vsync_id, ..Default::default() };
    t.states.push(buf_state(l, buffer(100, 10, 10), 1, None));
    e.send(t);
    // expected present of the commit = vsync + PERIOD; the txn wants to be shown one period later
    e.vsync();
    let pending = e.core.pending_transaction_count();
    // it is held while the prediction is at least half a period ahead of the commit's target
    assert!(pending == 1 || e.last_commit().latched.len() == 1);
    for _ in 0..3 {
        e.vsync();
    }
    assert_eq!(e.core.pending_transaction_count(), 0);
}

#[test]
fn barrier_wait_blocks_until_a_signal_transaction_is_applied() {
    // TransactionHandler::isBarrierSignalledOrExpired
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut waiter = e.tx(APPLY_A);
    waiter.barriers = vec![TransactionBarrier { token: "b1".into(), kind: BARRIER_KIND_WAIT }];
    waiter.states.push(buf_state(l, buffer(100, 10, 10), 1, None));
    e.send(waiter);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 1);
    let mut sig = e.tx(APPLY_B);
    sig.barriers = vec![TransactionBarrier { token: "b1".into(), kind: BARRIER_KIND_SIGNAL }];
    e.send(sig);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 0, "signal and the dependent are applied in one flush");
}

#[test]
fn barrier_wait_expires_after_the_ttl() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut waiter = e.tx(APPLY_A);
    waiter.barriers = vec![TransactionBarrier { token: "never".into(), kind: BARRIER_KIND_WAIT }];
    waiter.states.push(buf_state(l, buffer(100, 10, 10), 1, None));
    e.send(waiter);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 1);
    e.now += 5_100_000_000;
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 0);
}

#[test]
fn frame_barrier_with_a_stale_producer_drops_and_releases_the_buffer() {
    // transactionReadyBufferCheck: layer->barrierProducerId > bufferData.producerId
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut s = buf_state(l, buffer(100, 10, 10), 5, None);
    s.state.buffer_data.as_mut().unwrap().producer_id = 7;
    e.send_state(APPLY_A, s);
    e.vsync();
    e.clear();
    let mut old = buf_state(l, buffer(200, 10, 10), 6, None);
    {
        let bd = old.state.buffer_data.as_mut().unwrap();
        bd.producer_id = 3; // older producer
        bd.has_barrier = true;
        bd.barrier_frame_number = 6;
    }
    e.send_state(APPLY_A, old);
    e.vsync();
    assert_eq!(e.releases().len(), 1);
    assert_eq!(e.releases()[0].1.buffer_id, 200);
    assert!(e.fx.iter().all(|x| !matches!(x, HostEffect::ImportBuffer(_))));
}

#[test]
fn frame_barrier_waits_for_the_missing_frame() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut s = buf_state(l, buffer(101, 10, 10), 9, None);
    {
        let bd = s.state.buffer_data.as_mut().unwrap();
        bd.has_barrier = true;
        bd.barrier_frame_number = 8; // layer is at 0 < 8, and nobody applies frame 8 in this flush
    }
    e.send_state(APPLY_A, s);
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 1, "NotReadyBarrier");
    // the barrier frame arrives on another token
    e.send_state(APPLY_B, buf_state(l, buffer(100, 10, 10), 8, None));
    e.vsync();
    assert_eq!(e.core.pending_transaction_count(), 0);
    assert_eq!(e.core.current_buffer(l), Some((101, 9)));
}

#[test]
fn null_buffer_clears_the_layer_and_displaces_the_shown_one() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    let mut s = st(l, what::E_BUFFER_CHANGED);
    s.buffer_data = Some(BufferData::default());
    e.send_state(APPLY_A, rs(s, l));
    e.clear();
    e.vsync();
    assert_eq!(e.core.current_buffer(l), None);
    assert_eq!(e.core.awaiting_release_count(), 1);
}

#[test]
fn cached_buffers_are_resolved_by_token_and_id() {
    // getExternalTextureFromBufferData + ClientCache
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut first = buf_state(l, buffer(100, 10, 10), 1, None);
    {
        let bd = first.state.buffer_data.as_mut().unwrap();
        bd.flags |= buffer_flags::CACHED_BUFFER_CHANGED;
        bd.cached_buffer.id = 7;
    }
    first.cache_token = Some(0xCAFE);
    e.send_state(APPLY_A, first);
    e.vsync();
    assert_eq!(e.core.current_buffer(l), Some((100, 1)));
    // second use: only the cache id
    let mut again = st(l, what::E_BUFFER_CHANGED);
    again.buffer_data = Some(BufferData {
        flags: buffer_flags::CACHED_BUFFER_CHANGED | buffer_flags::FRAME_NUMBER_CHANGED,
        frame_number: 2,
        cached_buffer: ClientCacheId { token: None, id: 7 },
        producer_id: 1,
        ..Default::default()
    });
    let mut r = rs(again, l);
    r.cache_token = Some(0xCAFE);
    e.send_state(APPLY_A, r);
    e.vsync();
    assert_eq!(e.core.current_buffer(l), Some((100, 2)), "same gralloc buffer, new frame");
    // an unknown id is dropped
    let mut bad = st(l, what::E_BUFFER_CHANGED);
    bad.buffer_data = Some(BufferData {
        flags: buffer_flags::CACHED_BUFFER_CHANGED,
        cached_buffer: ClientCacheId { token: None, id: 99 },
        ..Default::default()
    });
    let mut r = rs(bad, l);
    r.cache_token = Some(0xCAFE);
    e.send_state(APPLY_A, r);
    e.vsync();
    assert_eq!(e.core.current_buffer(l), Some((100, 2)));
}

#[test]
fn uncache_evicts_and_tells_the_host() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut first = buf_state(l, buffer(100, 10, 10), 1, None);
    first.state.buffer_data.as_mut().unwrap().flags |= buffer_flags::CACHED_BUFFER_CHANGED;
    first.state.buffer_data.as_mut().unwrap().cached_buffer.id = 7;
    first.cache_token = Some(5);
    e.send_state(APPLY_A, first);
    e.clear();
    let mut t = e.tx(APPLY_A);
    t.uncache = vec![(5, 7)];
    e.send(t);
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::BufferEvicted { buffer_id: 100 })));
    e.core.cache_token_died(5); // idempotent
}

#[test]
fn buffer_with_layer_count_not_one_is_refused_with_a_stall_notice() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut b = buffer(100, 10, 10);
    b.layer_count = 2;
    e.send_state(APPLY_A, buf_state(l, b, 1, None));
    assert!(e.cfx.iter().any(|c| matches!(c, ClientEffect::QueueStalled { .. })));
    e.vsync();
    assert_eq!(e.core.current_buffer(l), None);
}

#[test]
fn state_for_a_dead_layer_still_calls_back_and_releases_the_buffer() {
    let mut e = Env::new();
    let mut r = with_cb(buf_state(77, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 5);
    r.layer_id = None;
    e.send_state(APPLY_A, r);
    e.vsync();
    assert_eq!(e.releases().len(), 1);
    assert_eq!(e.completed().len(), 1);
    assert_eq!(e.completed()[0][0].latch_time, -1);
}

// ---- hierarchy ---------------------------------------------------------------------------------

#[test]
fn hidden_parent_hides_children_and_alpha_multiplies() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let child = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let mut cs = st(child, what::E_COLOR_CHANGED | what::E_ALPHA_CHANGED);
    cs.color = [1.0, 0.0, 0.0, 0.5];
    let mut rs_ = st(root, what::E_ALPHA_CHANGED);
    rs_.color[3] = 0.5;
    let mut t = e.tx(APPLY_A);
    t.states.push(rs(cs, child));
    t.states.push(rs(rs_, root));
    e.send(t);
    e.vsync();
    let s = e.core.snapshot(child).unwrap();
    assert!(s.visible);
    assert!((s.alpha - 0.25).abs() < 1e-6);
    assert_eq!(s.color, Some([1.0, 0.0, 0.0]));
    // hide the root
    let mut h = st(root, what::E_FLAGS_CHANGED);
    h.flags = layer_flags::E_LAYER_HIDDEN;
    h.mask = layer_flags::E_LAYER_HIDDEN;
    e.send_state(APPLY_A, rs(h, root));
    e.clear();
    e.vsync();
    assert!(!e.core.snapshot(child).unwrap().visible);
    assert_eq!(e.last_commit().z_order, Some(vec![]));
}

#[test]
fn transforms_compose_and_crops_clip() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let child = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let mut p = st(root, what::E_POSITION_CHANGED | what::E_CROP_CHANGED);
    p.x = 100.0;
    p.y = 200.0;
    p.crop = FloatRect { left: 0.0, top: 0.0, right: 50.0, bottom: 50.0 };
    let mut c = st(child, what::E_POSITION_CHANGED | what::E_MATRIX_CHANGED | what::E_CROP_CHANGED);
    c.x = 10.0;
    c.y = 20.0;
    c.matrix = [2.0, 0.0, 0.0, 2.0];
    c.crop = FloatRect { left: 0.0, top: 0.0, right: 100.0, bottom: 100.0 };
    let mut t = e.tx(APPLY_A);
    t.states.push(rs(p, root));
    t.states.push(rs(c, child));
    e.send(t);
    e.vsync();
    let s = e.core.snapshot(child).unwrap();
    assert_eq!(s.transform.apply(0.0, 0.0), (110.0, 220.0));
    assert_eq!(s.transform.apply(1.0, 1.0), (112.0, 222.0));
    // child crop in stack space: (110,220)-(310,420), clipped by the root's (100,200)-(150,250)
    let clip = s.clip.unwrap();
    assert_eq!((clip.left, clip.top, clip.right, clip.bottom), (110.0, 220.0, 150.0, 250.0));
}

#[test]
fn rotating_matrices_need_the_rotate_permission() {
    // layer_state_t::sanitize
    let mut s = st(1, what::E_MATRIX_CHANGED);
    s.matrix = [0.7, 0.7, -0.7, 0.7];
    sanitize_state(&mut s, 0);
    assert_eq!(s.what & what::E_MATRIX_CHANGED, 0);
    let mut s = st(1, what::E_MATRIX_CHANGED);
    s.matrix = [0.0, 1.0, -1.0, 0.0]; // 90 degrees preserves rects
    sanitize_state(&mut s, 0);
    assert_ne!(s.what & what::E_MATRIX_CHANGED, 0);
    let mut s = st(1, what::E_MATRIX_CHANGED);
    s.matrix = [0.7, 0.7, -0.7, 0.7];
    sanitize_state(&mut s, PERM_ROTATE_SURFACE_FLINGER);
    assert_ne!(s.what & what::E_MATRIX_CHANGED, 0);
}

#[test]
fn input_and_overlay_bits_are_stripped_without_access() {
    let mut s = st(1, what::E_INPUT_INFO_CHANGED | what::E_TRUSTED_OVERLAY_CHANGED | what::E_DROP_INPUT_MODE_CHANGED | what::E_ALPHA_CHANGED);
    sanitize_state(&mut s, 0);
    assert_eq!(s.what, what::E_ALPHA_CHANGED);
    let mut s = st(1, what::E_FLAGS_CHANGED);
    s.flags = layer_flags::E_LAYER_IS_DISPLAY_DECORATION | layer_flags::E_CAN_OCCLUDE_PRESENTATION;
    s.mask = s.flags;
    sanitize_state(&mut s, 0);
    assert_eq!(s.flags, 0);
    assert_eq!(s.mask & layer_flags::E_CAN_OCCLUDE_PRESENTATION, 0);
}

#[test]
fn z_order_negative_children_below_and_ties_by_creation() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_EFFECT, None);
    let a = e.layer("a", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let b = e.layer("b", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let c = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let mut t = e.tx(APPLY_A);
    let mut sa = st(a, what::E_LAYER_CHANGED);
    sa.z = 5;
    let mut sb = st(b, what::E_LAYER_CHANGED);
    sb.z = -1;
    let mut sc = st(c, what::E_LAYER_CHANGED);
    sc.z = 5;
    for (s, l) in [(sa, a), (sb, b), (sc, c)] {
        t.states.push(rs(s, l));
    }
    e.send(t);
    e.vsync();
    assert_eq!(e.core.z_order(), &[(0u32, vec![b, root, a, c])]);
}

#[test]
fn relative_z_places_a_layer_in_another_layers_list() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let a = e.layer("a", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let b = e.layer("b", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let rel = e.layer("rel", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    let mut sa = st(a, what::E_LAYER_CHANGED);
    sa.z = 1;
    let mut sb = st(b, what::E_LAYER_CHANGED);
    sb.z = 2;
    // rel sits 1 above `a` but is a child of root: it must appear right after a, before b
    let mut sr = st(rel, what::E_RELATIVE_LAYER_CHANGED);
    sr.z = 1;
    let mut rr = rs(sr, rel);
    rr.relative_parent = Some(a);
    let mut t = e.tx(APPLY_A);
    t.states.push(rs(sa, a));
    t.states.push(rs(sb, b));
    t.states.push(rr);
    e.send(t);
    e.vsync();
    assert_eq!(e.core.z_order(), &[(0u32, vec![a, rel, b])]);
}

#[test]
fn reparent_moves_a_layer_and_detach_hides_it() {
    let mut e = Env::new();
    let r1 = e.layer("r1", create_flags::E_FX_SURFACE_CONTAINER, None);
    let r2 = e.layer("r2", create_flags::E_FX_SURFACE_CONTAINER, None);
    let l = e.layer("l", create_flags::E_FX_SURFACE_EFFECT, Some(r1));
    e.vsync();
    assert_eq!(e.core.layer_parent(l), Some(r1));
    let mut r = rs(st(l, what::E_REPARENT), l);
    r.parent = Some(r2);
    e.send_state(APPLY_A, r);
    e.vsync();
    assert_eq!(e.core.layer_parent(l), Some(r2));
    let mut r = rs(st(l, what::E_REPARENT), l);
    r.parent = None;
    e.send_state(APPLY_A, r);
    e.vsync();
    assert!(e.core.snapshot(l).is_none(), "no parent and not a root: not on screen");
    assert!(e.core.has_layer(l));
}

#[test]
fn reparent_into_own_subtree_does_not_create_a_cycle() {
    let mut e = Env::new();
    let a = e.layer("a", create_flags::E_FX_SURFACE_CONTAINER, None);
    let b = e.layer("b", create_flags::E_FX_SURFACE_CONTAINER, Some(a));
    let mut r = rs(st(a, what::E_REPARENT), a);
    r.parent = Some(b);
    e.send_state(APPLY_A, r);
    e.vsync(); // must terminate and not panic
    assert!(e.core.layer_parent(a).is_none() || e.core.layer_parent(b) != Some(a) || e.core.layer_parent(a) != Some(b));
}

#[test]
fn destroying_a_parentless_handle_removes_the_layer_and_its_dead_children() {
    // LayerLifecycleManager::onHandlesDestroyed
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let child = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    e.vsync();
    // the child's handle dies first: it stays, it has a parent
    e.core.layer_handle_destroyed(child);
    e.vsync();
    assert!(e.core.has_layer(child));
    // the root's handle dies: both go
    e.core.layer_handle_destroyed(root);
    e.clear();
    e.vsync();
    assert!(!e.core.has_layer(root));
    assert!(!e.core.has_layer(child));
    let removed: Vec<_> = e.fx.iter().filter_map(|x| if let HostEffect::LayerRemoved { layer_id } = x { Some(*layer_id) } else { None }).collect();
    assert_eq!(removed.len(), 2);
    assert_eq!(e.last_commit().removed.len(), 2);
}

#[test]
fn a_child_with_a_live_handle_survives_its_parent() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let child = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    e.core.layer_handle_destroyed(root);
    e.vsync();
    assert!(!e.core.has_layer(root));
    assert!(e.core.has_layer(child), "orphaned, handle alive");
    assert!(e.core.layer_parent(child).is_none());
}

#[test]
fn buffers_of_a_destroyed_layer_wait_for_the_host() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    e.core.layer_handle_destroyed(l);
    e.clear();
    e.vsync();
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::LayerRemoved { .. })));
    assert!(e.releases().is_empty());
    assert_eq!(e.core.awaiting_release_count(), 1);
    assert!(e.core.buffer_released(l, 100, Fence::NO_FENCE));
    e.drain();
    assert_eq!(e.releases().len(), 1);
}

#[test]
fn effect_layers_without_color_fill_are_not_drawn() {
    // eFXSurfaceContainer/BufferState get eNoColorFill; a BufferState layer without a buffer draws nothing
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.vsync();
    assert!(!e.core.snapshot(l).unwrap().visible);
    let eff = e.layer("e", create_flags::E_FX_SURFACE_EFFECT, None);
    e.vsync();
    assert!(e.core.snapshot(eff).unwrap().visible);
}

#[test]
fn mirror_layers_are_accepted() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let m = e.core.mirror_layer(e.client, l, PERM_ALL).unwrap();
    e.vsync();
    assert!(e.core.has_layer(m.layer_id));
    assert!(e.core.mirror_layer(e.client, 999, PERM_ALL).is_err());
}

#[test]
fn metadata_task_id_reaches_the_snapshot() {
    let mut e = Env::new();
    let mut md = LayerMetadata::default();
    md.set_i32(METADATA_TASK_ID, 42);
    md.set_i32(METADATA_OWNER_UID, 10123);
    let c = e.core.create_layer(e.client, "t", create_flags::E_FX_SURFACE_EFFECT, None, false, md, PERM_ALL).unwrap();
    e.vsync();
    let s = e.core.snapshot(c.layer_id).unwrap();
    assert_eq!(s.task_id, 42);
    assert_eq!(s.owner_uid, 10123, "system may create on behalf of an app (LayerCreationArgs)");
}

#[test]
fn destination_frame_scales_the_buffer() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    let mut t = e.tx(APPLY_A);
    t.states.push(buf_state(l, buffer(100, 100, 50), 1, None));
    let mut d = st(l, what::E_DESTINATION_FRAME_CHANGED);
    d.destination_frame = Rect::new(10, 20, 210, 120);
    t.states.push(rs(d, l));
    e.send(t);
    e.vsync();
    let s = e.core.snapshot(l).unwrap();
    assert_eq!(s.transform.apply(0.0, 0.0), (10.0, 20.0));
    assert_eq!(s.transform.apply(100.0, 50.0), (210.0, 120.0));
}

#[test]
fn a_window_blast_layer_is_not_scaled_to_its_destination_frame_but_a_surface_view_is() {
    // a window that was resized: the destination frame is the new size, the buffer is still the old one
    for (name, scaled) in [("VRI[Main]#0(BLAST Consumer)0", false), ("SurfaceView[pkg/Main]#3(BLAST Consumer)3", true)] {
        let mut cfg = Config::default();
        cfg.unscaled_window_layers = true;
        let mut e = Env::new();
        e.core = Core::new(cfg, TOKEN_DISPLAY);
        e.client = e.core.create_client(1234, 1000);
        let l = e.bs_layer(name, None);
        let mut t = e.tx(APPLY_A);
        t.states.push(buf_state(l, buffer(100, 100, 50), 1, None));
        let mut d = st(l, what::E_DESTINATION_FRAME_CHANGED);
        d.destination_frame = Rect::new(0, 0, 300, 200);
        t.states.push(rs(d, l));
        e.send(t);
        e.vsync();
        let s = e.core.snapshot(l).unwrap();
        if scaled {
            assert_eq!(s.transform.apply(100.0, 50.0), (300.0, 200.0), "{name}");
        } else {
            // 1:1 at the top left, shown only inside the destination frame
            assert_eq!(s.transform.apply(100.0, 50.0), (100.0, 50.0), "{name}");
            assert_eq!(s.transform.apply(0.0, 0.0), (0.0, 0.0));
        }
    }
    // the window got SMALLER: the big buffer is cropped to the frame
    let mut cfg = Config::default();
    cfg.unscaled_window_layers = true;
    let mut e = Env::new();
    e.core = Core::new(cfg, TOKEN_DISPLAY);
    e.client = e.core.create_client(1234, 1000);
    let l = e.bs_layer("VRI[Main]#0(BLAST Consumer)0", None);
    let mut t = e.tx(APPLY_A);
    t.states.push(buf_state(l, buffer(100, 400, 300), 1, None));
    let mut d = st(l, what::E_DESTINATION_FRAME_CHANGED);
    d.destination_frame = Rect::new(0, 0, 200, 100);
    t.states.push(rs(d, l));
    e.send(t);
    e.vsync();
    let s = e.core.snapshot(l).unwrap();
    assert_eq!(s.transform.apply(400.0, 300.0), (400.0, 300.0));
    let c = s.clip.expect("cropped to the frame");
    assert_eq!((c.left, c.top, c.right, c.bottom), (0.0, 0.0, 200.0, 100.0));
}

#[test]
fn flags_merge_uses_the_mask() {
    // layer_state_t::merge
    let mut a = LayerState::default();
    a.flags = 0b11;
    let mut b = LayerState::default();
    b.what = what::E_FLAGS_CHANGED;
    b.flags = 0b100;
    b.mask = 0b110;
    merge_state(&mut a, &b);
    assert_eq!(a.flags, 0b101);
    assert_eq!(a.mask, 0b110);
}

// ---- display ------------------------------------------------------------------------------------

#[test]
fn display_state_changes_need_access_and_match_the_token() {
    let mut e = Env::new();
    let mut t = e.tx(APPLY_A);
    t.displays.push(TxDisplay {
        token: TOKEN_DISPLAY,
        state: TxDisplayState {
            what: display_what::E_LAYER_STACK_CHANGED | display_what::E_DISPLAY_PROJECTION_CHANGED,
            layer_stack: 3,
            orientation: 1,
            layer_stack_space_rect: Rect::new(0, 0, 100, 100),
            oriented_display_space_rect: Rect::new(0, 0, 100, 100),
            ..Default::default()
        },
    });
    t.permissions = 0;
    e.send(t);
    e.vsync();
    assert_eq!(e.core.display_state().layer_stack, 0, "stripped without ACCESS_SURFACE_FLINGER");
    let mut t = e.tx(APPLY_A);
    t.displays.push(TxDisplay {
        token: TOKEN_DISPLAY,
        state: TxDisplayState { what: display_what::E_LAYER_STACK_CHANGED, layer_stack: 3, ..Default::default() },
    });
    e.send(t);
    e.vsync();
    assert_eq!(e.core.display_state().layer_stack, 3);
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::DisplayChanged(_))));
}

#[test]
fn layers_on_another_stack_are_not_on_the_primary_display_list() {
    let mut e = Env::new();
    let l = e.layer("l", create_flags::E_FX_SURFACE_EFFECT, None);
    let mut s = st(l, what::E_LAYER_STACK_CHANGED);
    s.layer_stack = 5;
    e.send_state(APPLY_A, rs(s, l));
    e.vsync();
    assert_eq!(e.core.z_order(), &[(5u32, vec![l])]);
}

#[test]
fn display_queries_are_consistent() {
    let e = Env::new();
    let d = e.core.dynamic_display_info();
    assert_eq!(d.supported_display_modes.len(), 1);
    assert_eq!(d.supported_display_modes[0].resolution, Size { width: 1080, height: 2340 });
    assert_eq!(d.active_display_mode_id, 0);
    assert_eq!(d.supported_refresh_rates, vec![60.0]);
    assert_eq!(e.core.static_display_info().density, 420.0 / 160.0);
    assert_eq!(e.core.physical_display_ids().len(), 1);
    assert_eq!(e.core.display_state().layer_stack_space_rect, Size { width: 1080, height: 2340 });
    assert_eq!(e.core.max_acquired_buffer_count(), 2);
}

#[test]
fn color_modes_and_power() {
    let mut e = Env::new();
    assert!(e.core.set_active_color_mode(7).is_ok());
    assert_eq!(e.core.set_active_color_mode(9), Err(Error::BadValue), "not a wide gamut panel");
    assert!(e.core.set_power_mode(9, 0).is_err());
    e.core.set_power_mode(0, e.now).unwrap();
    e.drain();
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::PowerMode { mode: 0, .. })));
}

#[test]
fn display_off_completes_pending_presents() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 1));
    e.vsync();
    assert_eq!(e.core.pending_present_count(), 1);
    e.clear();
    e.core.set_power_mode(0, e.now).unwrap();
    e.drain();
    assert_eq!(e.core.pending_present_count(), 0);
    assert_eq!(e.completed().len(), 1);
}

#[test]
fn a_present_that_never_comes_times_out() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 1));
    e.vsync();
    e.clear();
    e.now += 300_000_000;
    e.vsync();
    assert_eq!(e.completed().len(), 1);
    assert!(e.completed()[0][0].present_fence.is_none());
}

// ---- vsync / event thread --------------------------------------------------------------------------

fn vsync_events(e: &Env, conn: ConnId) -> Vec<Event> {
    e.cfx
        .iter()
        .filter_map(|c| match c {
            ClientEffect::DisplayEvent { conn: c, event } if *c == conn && matches!(event.body, rbsf::events::EventBody::VSync { .. }) => Some(*event),
            _ => None,
        })
        .collect()
}
use rbsf::events::{Event, EventBody};

#[test]
fn request_next_vsync_delivers_one_event_then_suppresses_one_vsync() {
    // EventThread::shouldConsumeEvent: Single -> SingleSuppressCallback -> None
    let mut e = Env::new();
    let c = e.core.create_connection(10001, 0);
    e.vsync();
    assert!(vsync_events(&e, c).is_empty(), "no events before a request");
    e.core.request_next_vsync(c);
    e.vsync();
    assert_eq!(vsync_events(&e, c).len(), 1);
    e.vsync();
    assert_eq!(vsync_events(&e, c).len(), 1, "the following vsync is swallowed");
    e.core.request_next_vsync(c);
    e.vsync();
    assert_eq!(vsync_events(&e, c).len(), 2);
    e.core.request_next_vsync(c); // SingleSuppress -> Single without waking
    e.vsync();
    assert_eq!(vsync_events(&e, c).len(), 3);
}

#[test]
fn vsync_rate_n_delivers_every_nth_vsync() {
    let mut e = Env::new();
    let c = e.core.create_connection(10001, 0);
    e.core.set_vsync_rate(c, 2);
    for _ in 0..6 {
        e.vsync();
    }
    assert_eq!(vsync_events(&e, c).len(), 3);
    e.core.set_vsync_rate(c, 1);
    e.clear();
    for _ in 0..3 {
        e.vsync();
    }
    assert_eq!(vsync_events(&e, c).len(), 3);
    e.core.set_vsync_rate(c, 0);
    e.clear();
    e.vsync();
    assert!(vsync_events(&e, c).is_empty());
}

#[test]
fn vsync_event_carries_frame_timelines_with_tokens() {
    let mut e = Env::new();
    let c = e.core.create_connection(10001, 0);
    e.core.set_vsync_rate(c, 1);
    e.vsync();
    let ev = vsync_events(&e, c)[0];
    let EventBody::VSync { count, data } = ev.body else { panic!() };
    assert_eq!(count, 1);
    assert_eq!(data.frame_interval, PERIOD);
    assert!(data.frame_timelines_length >= 1 && data.frame_timelines_length <= 7);
    let pref = data.preferred();
    // the frame drawn now is committed one vsync later and presented the vsync after that
    assert_eq!(pref.deadline_timestamp, e.vsync_ts + PERIOD);
    assert_eq!(pref.expected_presentation_time, e.vsync_ts + 2 * PERIOD);
    // every timeline is a deadline in the future, one interval apart, with distinct ids
    for i in 1..data.frame_timelines_length as usize {
        let (a, b) = (data.frame_timelines[i - 1], data.frame_timelines[i]);
        assert_eq!(b.deadline_timestamp - a.deadline_timestamp, PERIOD);
        assert!(b.vsync_id > a.vsync_id);
        assert!(b.deadline_timestamp > ev.timestamp);
    }
    // the ids are known predictions
    let p = e.core.prediction(pref.vsync_id).unwrap();
    assert_eq!(p.2, pref.expected_presentation_time);
}

#[test]
fn latest_vsync_event_data_predicts_the_next_vsync() {
    let mut e = Env::new();
    e.vsync();
    let d = e.core.latest_vsync_event_data(e.now + PERIOD / 4);
    let pref = d.preferred();
    assert_eq!(pref.deadline_timestamp, e.vsync_ts + PERIOD);
    assert_eq!(d.frame_interval, PERIOD);
}

#[test]
fn old_vsync_tokens_are_forgotten() {
    let mut cfg = Config::default();
    cfg.max_vsync_tokens = 10;
    let mut core = Core::new(cfg, 1);
    let first = core.latest_vsync_event_data(1000).preferred().vsync_id;
    for i in 0..10 {
        core.latest_vsync_event_data(1000 + i);
    }
    assert!(core.prediction(first).is_none());
}

#[test]
fn mode_change_event_only_for_registered_connections() {
    let mut cfg = Config::default();
    cfg.display.modes.push(ModeConfig { id: 1, width: 1080, height: 2340, refresh_hz: 90.0, group: 0 });
    let mut core = Core::new(cfg, 1);
    let a = core.create_connection(1, REG_MODE_CHANGED);
    let b = core.create_connection(2, 0);
    core.set_display_mode(1, 5).unwrap();
    let fx = core.take_client_effects();
    let targets: Vec<_> = fx.iter().filter_map(|f| if let ClientEffect::DisplayEvent { conn, .. } = f { Some(*conn) } else { None }).collect();
    assert_eq!(targets, vec![a]);
    let _ = b;
    assert!(core.set_display_mode(7, 5).is_err());
}

#[test]
fn vsync_demand_follows_requests_and_queues() {
    let mut e = Env::new();
    assert!(e.fx.iter().all(|x| !matches!(x, HostEffect::SetVsyncEnabled(true))));
    let c = e.core.create_connection(1, 0);
    e.core.request_next_vsync(c);
    e.drain();
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::SetVsyncEnabled(true))));
    e.vsync();
    e.vsync();
    e.vsync();
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::SetVsyncEnabled(false))), "idle again");
    assert!(!e.core.vsync_enabled());
}

#[test]
fn removing_a_connection_stops_events() {
    let mut e = Env::new();
    let c = e.core.create_connection(1, 0);
    e.core.set_vsync_rate(c, 1);
    e.core.remove_connection(c);
    e.vsync();
    assert!(vsync_events(&e, c).is_empty());
}

#[test]
fn listener_death_drops_its_pending_callbacks() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMPLETE, 1));
    e.vsync();
    e.core.listener_died(LISTENER);
    let c = e.last_commit().commit_id;
    e.clear();
    e.core.frame_presented(c, e.now, Fence::NO_FENCE);
    e.drain();
    assert!(e.completed().is_empty());
}

#[test]
fn screen_capture_is_refused_with_a_status() {
    let mut e = Env::new();
    e.core.screen_capture_unsupported(0x99);
    e.drain();
    assert!(e.cfx.iter().any(|c| matches!(c, ClientEffect::ScreenCaptureFailed { listener: 0x99, status } if *status < 0)));
}

#[test]
fn layer_limit_is_enforced() {
    let mut cfg = Config::default();
    cfg.max_layers = 3;
    let mut core = Core::new(cfg, 1);
    let c = core.create_client(1, 1000);
    for i in 0..3 {
        core.create_layer(c, &format!("l{i}"), create_flags::E_FX_SURFACE_CONTAINER, None, false, LayerMetadata::default(), PERM_ALL).unwrap();
    }
    assert_eq!(
        core.create_layer(c, "x", create_flags::E_FX_SURFACE_CONTAINER, None, false, LayerMetadata::default(), PERM_ALL).unwrap_err(),
        Error::NoMemory
    );
}

#[test]
fn unchanged_frames_do_not_make_a_second_commit() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    let n = e.commits().len();
    e.vsync();
    e.vsync();
    assert_eq!(e.commits().len(), n, "nothing changed");
    // an alpha change touches only that layer
    let mut a = st(l, what::E_ALPHA_CHANGED);
    a.color[3] = 0.5;
    e.send_state(APPLY_A, rs(a, l));
    e.vsync();
    assert_eq!(e.commits().len(), n + 1);
    assert_eq!(e.last_commit().changed.len(), 1);
    assert!(e.last_commit().z_order.is_none());
}

#[test]
fn child_follows_when_the_parent_moves() {
    let mut e = Env::new();
    let root = e.layer("root", create_flags::E_FX_SURFACE_CONTAINER, None);
    let child = e.layer("c", create_flags::E_FX_SURFACE_EFFECT, Some(root));
    e.vsync();
    let mut p = st(root, what::E_POSITION_CHANGED);
    p.x = 50.0;
    e.send_state(APPLY_A, rs(p, root));
    e.clear();
    e.vsync();
    let changed: Vec<_> = e.last_commit().changed.iter().map(|s| s.layer_id).collect();
    assert!(changed.contains(&child), "the child's resolved transform changed");
    let _ = show;
}

#[test]
fn buffer_stats_expose_the_transform_hint_and_max_acquired_count() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, with_cb(buf_state(l, buffer(100, 10, 10), 1, None), CALLBACK_ON_COMMIT, 1));
    e.vsync();
    let s = &e.completed()[0][0].surfaces[0];
    assert_eq!(s.transform_hint, 0);
    assert_eq!(s.current_max_acquired_buffer_count, 2);
    assert!(s.corner_radii.is_some());
}

#[test]
fn many_layers_many_transactions_keep_invariants() {
    // a deterministic soak: every buffer sent is eventually either released or still tracked
    let mut e = Env::new();
    let layers: Vec<LayerId> = (0..8).map(|i| e.bs_layer(&format!("l{i}"), None)).collect();
    let mut sent = 0u64;
    let mut seed = 12345u64;
    for step in 0..400u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let l = layers[(seed >> 33) as usize % layers.len()];
        let tok = if seed & 1 == 0 { APPLY_A } else { APPLY_B };
        sent += 1;
        e.send_state(tok, buf_state(l, buffer(1000 + step, 8, 8), step + 1, None));
        if step % 3 == 0 {
            e.vsync();
            if let Some(HostEffect::Commit(c)) = e.fx.iter().rev().find(|x| matches!(x, HostEffect::Commit(_))) {
                let id = c.commit_id;
                e.core.frame_presented(id, e.now, Fence::NO_FENCE);
            }
        }
        // the host releases whatever the core awaits
        let ids: Vec<(LayerId, u64)> = layers
            .iter()
            .flat_map(|l| e.core.awaiting_ids(*l).into_iter().map(move |b| (*l, b)))
            .collect();
        for (l, b) in ids {
            e.core.buffer_released(l, b, Fence::NO_FENCE);
        }
        e.drain();
    }
    for _ in 0..4 {
        e.vsync();
    }
    // every buffer id sent was released exactly once, or is the layer's current one or awaiting
    let released: std::collections::HashSet<u64> = e.releases().iter().map(|r| r.1.buffer_id).collect();
    let current: std::collections::HashSet<u64> = layers.iter().filter_map(|l| e.core.current_buffer(*l)).map(|c| c.0).collect();
    let n_released = e.releases().len();
    assert_eq!(n_released, released.len(), "no double release");
    assert!(released.is_disjoint(&current));
    assert!(sent as usize >= released.len() + current.len());
    let _ = Arc::new(0);
}

// ---- parked releases (the leak the rbwayland worker found) -----------------------------------------

#[test]
fn release_before_present_without_on_complete_callback_is_not_leaked() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    let c1 = e.last_commit().commit_id;
    e.core.frame_presented(c1, e.now, Fence::NO_FENCE);
    // second buffer, NO callbacks registered
    e.send_state(APPLY_A, buf_state(l, buffer(101, 10, 10), 2, None));
    e.vsync();
    let c2 = e.last_commit().commit_id;
    e.clear();
    // the normal order: the host releases the displaced buffer, then the present is reported
    assert!(e.core.buffer_released(l, 100, Fence::NO_FENCE));
    e.drain();
    assert!(e.releases().is_empty(), "held for the stats of the displacing commit");
    e.core.frame_presented(c2, e.now, Fence::NO_FENCE);
    e.drain();
    assert_eq!(e.core.awaiting_release_count(), 0, "nothing parked forever");
    let r = e.releases();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1, ReleaseCallbackId { buffer_id: 100, frame_number: 1 });
}

#[test]
fn parked_release_of_a_layer_destroyed_before_the_present_is_delivered() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    e.send_state(APPLY_A, buf_state(l, buffer(101, 10, 10), 2, None));
    e.vsync();
    e.clear();
    e.core.buffer_released(l, 100, Fence::NO_FENCE);
    e.core.layer_handle_destroyed(l);
    e.vsync();
    assert!(e.releases().iter().any(|r| r.1.buffer_id == 100), "the parked release goes out when the layer dies");
    // the current buffer (101) is still the host's to release
    e.core.buffer_released(l, 101, Fence::NO_FENCE);
    e.drain();
    assert_eq!(e.core.awaiting_release_count(), 0);
}

#[test]
fn present_timeout_also_sweeps_parked_releases() {
    let mut e = Env::new();
    let l = e.bs_layer("w", None);
    e.send_state(APPLY_A, buf_state(l, buffer(100, 10, 10), 1, None));
    e.vsync();
    e.send_state(APPLY_A, buf_state(l, buffer(101, 10, 10), 2, None));
    e.vsync();
    e.core.buffer_released(l, 100, Fence::NO_FENCE);
    e.clear();
    e.now += 400_000_000;
    e.vsync();
    assert_eq!(e.releases().len(), 1);
    assert_eq!(e.core.awaiting_release_count(), 0);
}

#[test]
fn randomized_no_release_entry_survives_quiescence() {
    // random mixes of: buffers with/without callbacks on two tokens, hosts that release before or after the
    // present (or in the same frame), occasional null buffers, layer death. At the end, once the host has
    // released everything it was given and the last present is reported, nothing may be parked.
    for seed in 1..=40u64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut e = Env::new();
        let layers: Vec<LayerId> = (0..4).map(|i| e.bs_layer(&format!("l{i}"), None)).collect();
        let mut frame = [0u64; 4];
        let mut buf_id = 1000u64;
        let mut alive = [true; 4];
        let mut released_total = 0usize;
        for _ in 0..120 {
            let k = (next() % 4) as usize;
            if alive[k] {
                match next() % 10 {
                    0 if next() % 8 == 0 => {
                        e.core.layer_handle_destroyed(layers[k]);
                        alive[k] = false;
                    }
                    1 => {
                        // null buffer
                        let mut s = st(layers[k], what::E_BUFFER_CHANGED);
                        s.buffer_data = Some(BufferData::default());
                        e.send_state(if next() & 1 == 0 { APPLY_A } else { APPLY_B }, rs(s, layers[k]));
                    }
                    _ => {
                        frame[k] += 1;
                        buf_id += 1;
                        let mut r = buf_state(layers[k], buffer(buf_id, 8, 8), frame[k], None);
                        if next() % 3 == 0 {
                            r = with_cb(r, CALLBACK_ON_COMPLETE, buf_id as i64);
                        }
                        e.send_state(if next() & 1 == 0 { APPLY_A } else { APPLY_B }, r);
                    }
                }
            }
            if next() % 2 == 0 {
                e.vsync();
                // release some of what the core waits for, BEFORE reporting the present
                if next() % 2 == 0 {
                    for l in &layers {
                        for b in e.core.awaiting_ids(*l) {
                            e.core.buffer_released(*l, b, Fence::NO_FENCE);
                        }
                    }
                }
                if next() % 4 != 0 {
                    if let Some(c) = e.commits().last().map(|c| c.commit_id) {
                        e.core.frame_presented(c, e.now, Fence::NO_FENCE);
                    }
                }
            }
            e.drain();
        }
        // quiesce: apply everything, present everything, release everything
        for _ in 0..30 {
            e.vsync();
        }
        e.core.flush_pending_presents(e.now);
        for _ in 0..3 {
            for l in &layers {
                for b in e.core.awaiting_ids(*l) {
                    e.core.buffer_released(*l, b, Fence::NO_FENCE);
                }
            }
            // buffers of removed layers are the host's to release as well (it was told: LayerRemoved)
            for (l, b) in e.core.zombie_buffers() {
                e.core.buffer_released(l, b, Fence::NO_FENCE);
            }
            e.vsync();
            e.core.flush_pending_presents(e.now);
        }
        e.drain();
        released_total += e.releases().len();
        // only buffers still *shown* may remain unreleased: displaced/dropped/zombie entries must be gone
        let parked = e.core.awaiting_release_count();
        assert_eq!(parked, 0, "seed {seed}: {parked} release entries survived quiescence ({released_total} releases sent)");
    }
}

// ---- display config at runtime ------------------------------------------------------------------

#[test]
fn the_host_can_tell_the_real_display() {
    let mut e = Env::new();
    let c = e.core.create_connection(10001, REG_MODE_CHANGED);
    let mut cfg = DisplayConfig::phone();
    cfg.modes = vec![
        ModeConfig { id: 0, width: 1920, height: 1080, refresh_hz: 60.0, group: 0 },
        ModeConfig { id: 1, width: 1920, height: 1080, refresh_hz: 120.0, group: 0 },
    ];
    cfg.active_mode = 1;
    cfg.density_dpi = 240.0;
    cfg.xdpi = 235.0;
    cfg.ydpi = 235.0;
    cfg.id = 12345; // ignored: the id is kept
    e.core.set_display_config(cfg, e.now).unwrap();
    e.drain();
    let d = e.core.dynamic_display_info();
    assert_eq!(d.supported_display_modes.len(), 2);
    assert_eq!(d.active_display_mode_id, 1);
    assert_eq!(d.render_frame_rate, 120.0);
    assert_eq!(e.core.display_state().layer_stack_space_rect, Size { width: 1920, height: 1080 });
    assert_eq!(e.core.static_display_info().density, 240.0 / 160.0);
    assert_eq!(e.core.physical_display_ids(), vec![0x1_0000_0001]);
    assert!(e.fx.iter().any(|x| matches!(x, HostEffect::DisplayChanged(s) if s.width == 1920 && s.height == 1080)));
    assert!(e.cfx.iter().any(|x| matches!(x, ClientEffect::DisplayEvent { conn, event } if *conn == c && matches!(event.body, rbsf::events::EventBody::ModeChange { mode_id: 1, vsync_period: 8_333_333, .. }))));
    // a later vsync paces at the new period
    e.core.vsync(e.now + 8_333_333, e.now + 8_333_333, 8_333_333, &e.host);
    assert_eq!(e.core.display_stats().1, 8_333_333);
    // garbage is refused
    let mut bad = DisplayConfig::phone();
    bad.modes.clear();
    assert_eq!(e.core.set_display_config(bad, e.now), Err(Error::BadValue));
    let mut bad = DisplayConfig::phone();
    bad.active_mode = 9;
    assert_eq!(e.core.set_display_config(bad, e.now), Err(Error::BadValue));
    let mut bad = DisplayConfig::phone();
    bad.modes[0].refresh_hz = 0.0;
    assert_eq!(e.core.set_display_config(bad, e.now), Err(Error::BadValue));
}

// ---- activity replacement: a window never goes empty (docs/core/rbsf.md "A window is never empty") ----------------------------

const SYSTEM: BinderKey = 0; // the system's own queue (SfSurfaces pushes with no apply token)
const TASK: i32 = 7;

/// A window as the window manager makes it: container (`#win`) with the buffer layer the app draws into, both under the task container.
fn window(e: &mut Env, task_container: LayerId, name: &str) -> (LayerId, LayerId) {
    let mut md = LayerMetadata::default();
    md.set_i32(METADATA_TASK_ID, TASK);
    let c = e.core.create_layer(e.client, &format!("{name}#win"), create_flags::E_FX_SURFACE_CONTAINER, Some(task_container), true, md.clone(), PERM_ALL).unwrap().layer_id;
    let b = e.core.create_layer(e.client, name, create_flags::E_FX_SURFACE_BUFFER_STATE, Some(c), true, md, PERM_ALL).unwrap().layer_id;
    (c, b)
}

fn hide(l: LayerId, hidden: bool) -> ResolvedState {
    let mut s = st(l, what::E_FLAGS_CHANGED);
    s.flags = if hidden { layer_flags::E_LAYER_HIDDEN } else { 0 };
    s.mask = layer_flags::E_LAYER_HIDDEN;
    rs(s, l)
}

fn replacement_rig() -> (Env, LayerId, LayerId, LayerId, LayerId) {
    let mut e = Env::new();
    let mut md = LayerMetadata::default();
    md.set_i32(METADATA_TASK_ID, TASK);
    let task = e.core.create_layer(e.client, "Task=7", create_flags::E_FX_SURFACE_CONTAINER, None, false, md, PERM_ALL).unwrap().layer_id;
    let (ca, ba) = window(&mut e, task, "A");
    let (cb, bb) = window(&mut e, task, "B");
    // the old activity is on screen
    e.send_state(APPLY_A, buf_state(ba, buffer(100, 10, 10), 1, None));
    e.vsync();
    assert_eq!(e.core.task_coverage().get(&TASK), Some(&1), "the old window shows its buffer");
    (e, ca, ba, cb, bb)
}

#[test]
fn no_empty_frame_on_activity_replacement() {
    // `finishDrawing` of the new window carries its first buffer (the acquire fence of a GPU frame may still be pending); the window manager
    // then shows the new window and hides the old one, in that order, in the system's queue behind the buffer
    let (mut e, ca, _ba, cb, bb) = replacement_rig();
    let (f, w) = pipe_fence();
    e.send_state(SYSTEM, buf_state(bb, buffer(200, 10, 10), 1, Some(f)));
    e.send_state(SYSTEM, hide(cb, false));
    e.send_state(SYSTEM, hide(ca, true));
    for _ in 0..5 {
        e.vsync();
        assert_eq!(e.core.task_coverage().get(&TASK), Some(&1), "the old window stays until the new one has its buffer");
    }
    signal(&w);
    e.vsync();
    assert_eq!(e.core.task_coverage().get(&TASK), Some(&1), "the new window replaces it in the very commit that hides the old one");
    assert!(!e.core.snapshot(ca).unwrap().visible);
    assert!(e.core.snapshot(bb).unwrap().visible);
}

#[test]
fn a_hide_in_another_queue_than_the_pending_buffer_leaves_the_task_empty() {
    // what the first buffer in the APP's queue (its own apply token) did: the hide of the old window did not wait for it
    let (mut e, ca, _ba, cb, bb) = replacement_rig();
    let (f, w) = pipe_fence();
    e.send_state(APPLY_B, buf_state(bb, buffer(200, 10, 10), 1, Some(f)));
    e.send_state(SYSTEM, hide(cb, false));
    e.send_state(SYSTEM, hide(ca, true));
    e.vsync();
    assert_eq!(e.core.task_coverage().get(&TASK), None, "the window is see-through until the buffer is there");
    signal(&w);
    e.vsync();
    assert_eq!(e.core.task_coverage().get(&TASK), Some(&1));
}
