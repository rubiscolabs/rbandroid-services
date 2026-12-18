//! The binder face: `Remotable`s over [`rbbinder`] for
//!
//! * `"SurfaceFlinger"` = `android.ui.ISurfaceComposer` (only `setTransactionState` = 8 and
//!   `getSchedulingPolicy` = 72 exist on it, `ComposerService::connectLocked`),
//! * `"SurfaceFlingerAIDL"` = `android.gui.ISurfaceComposer` (80 methods),
//! * `android.gui.ISurfaceComposerClient`, `android.gui.IDisplayEventConnection`,
//!   the layer handle and display token objects, and a stub `IWindowInfosPublisher`.
//!
//! All state lives in [`rbsf::core::Core`](crate::core::Core) behind one mutex. Effects for the
//! compositor go to the [`Host`]; callbacks to clients are sent after the lock is released.
//! Layer handles are binder objects whose `Drop` (the driver dropped the last reference) queues
//! `layer_handle_destroyed`.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, Weak};

use rbbinder::binder::local_id;
use rbbinder::status::*;
use rbbinder::{calling_pid, calling_uid, Parcel, Remotable, SpIBinder, FLAG_ONEWAY};

use crate::aidl::*;
use crate::callbacks::*;
use crate::codes;
use crate::core::*;
use crate::events::*;
use crate::gbuf::Fence;
use crate::host::*;
use crate::layer_state::*;
use crate::txn::*;
use crate::wire::ParcelExt;

pub const SERVICE_NAME_LEGACY: &str = "SurfaceFlinger";
pub const SERVICE_NAME_AIDL: &str = "SurfaceFlingerAIDL";
pub const DESC_SF_AIDL: &str = "android.gui.ISurfaceComposer";
pub const DESC_CLIENT: &str = "android.gui.ISurfaceComposerClient";
pub const DESC_CONN: &str = "android.gui.IDisplayEventConnection";
pub const DESC_PUBLISHER: &str = "android.gui.IWindowInfosPublisher";

/// The `BinderKey` of a binder: the address of a local object, `1<<63 | handle` for a proxy.
pub fn binder_key(b: &SpIBinder) -> BinderKey {
    match b {
        SpIBinder::Local(l) => local_id(l),
        SpIBinder::Remote(p) => (1u64 << 63) | p.handle() as u64,
    }
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub core: Config,
    pub wire: WireConfig,
    /// uids that hold `ACCESS_SURFACE_FLINGER` (root, system, graphics, shell by default; the
    /// permission check of `LayerStatePermissions` is replaced by this list).
    pub access_uids: Vec<u32>,
    /// uids that may rotate (`ROTATE_SURFACE_FLINGER`).
    pub rotate_uids: Vec<u32>,
    /// uids allowed `INTERNAL_SYSTEM_WINDOW`.
    pub internal_window_uids: Vec<u32>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            core: Config::default(),
            wire: WireConfig::default(),
            access_uids: vec![0, 1000, 1003, 2000],
            rotate_uids: vec![0, 1000, 1003, 2000],
            internal_window_uids: vec![0, 1000, 1003],
        }
    }
}

impl ServerConfig {
    fn permissions(&self, uid: u32) -> u32 {
        let mut p = 0;
        if self.access_uids.contains(&uid) {
            p |= PERM_ACCESS_SURFACE_FLINGER;
        }
        if self.rotate_uids.contains(&uid) {
            p |= PERM_ROTATE_SURFACE_FLINGER;
        }
        if self.internal_window_uids.contains(&uid) {
            p |= PERM_INTERNAL_SYSTEM_WINDOW;
        }
        p
    }
}

// ---- objects handed to clients -------------------------------------------------------------------

/// A layer's handle (`LayerHandle`, a plain `BBinder`). When the driver drops its last reference
/// the layer's handle is dead.
struct LayerHandle {
    layer_id: LayerId,
    dead: Weak<Mutex<Vec<LayerId>>>,
}

impl Remotable for LayerHandle {
    fn descriptor(&self) -> String {
        String::new()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

impl Drop for LayerHandle {
    fn drop(&mut self) {
        if let Some(d) = self.dead.upgrade() {
            d.lock().unwrap().push(self.layer_id);
        }
    }
}

/// The display token (`getPhysicalDisplayToken`): an anonymous binder.
struct DisplayToken;
impl Remotable for DisplayToken {
    fn descriptor(&self) -> String {
        String::new()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

/// `IWindowInfosPublisher` (one way `ackWindowInfosReceived`): accepted, ignored.
struct WindowInfosPublisher;
impl Remotable for WindowInfosPublisher {
    fn descriptor(&self) -> String {
        DESC_PUBLISHER.into()
    }
    fn on_transact(&self, code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        if code != 1 {
            return UNKNOWN_TRANSACTION;
        }
        if !d.enforce_interface(DESC_PUBLISHER) {
            return BAD_TYPE;
        }
        OK
    }
}

struct ConnData {
    send: OwnedFd,
    recv: Option<OwnedFd>,
}

// ---- shared state -----------------------------------------------------------------------------------

struct Inner {
    core: Core,
    host: Box<dyn Host + Send>,
    wire: WireConfig,
    cfg: ServerConfig,
    /// listeners, capture listeners, cache tokens: kept to call them back
    binders: HashMap<BinderKey, SpIBinder>,
    handles: HashMap<BinderKey, LayerId>,
    handle_objs: HashMap<LayerId, Weak<LayerHandle>>,
    channels: HashMap<ChannelId, Arc<OwnedFd>>,
    next_channel: ChannelId,
    conns: HashMap<ConnId, ConnData>,
    display_token: Arc<dyn Remotable>,
    publisher: Arc<dyn Remotable>,
    /// `now` of the last host call, for the binder entry points that need a time
    last_now: i64,
    next_window_listener: i64,
}

/// What to do after the lock is released.
enum Delivery {
    Transact { to: SpIBinder, code: u32, data: Parcel, flags: u32 },
}

struct Shared {
    inner: Mutex<Inner>,
    dead: Arc<Mutex<Vec<LayerId>>>,
}

/// `RB_SF_STATS=1`: one `SFSTAT commit|present` line per commit / present on stderr (tools/bench, docs/BENCH.md). Off by default.
fn stats_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RB_SF_STATS").is_some_and(|v| v != "0"))
}

pub fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

impl Inner {
    fn reap(&mut self, dead: &Mutex<Vec<LayerId>>) {
        let ids: Vec<LayerId> = std::mem::take(&mut *dead.lock().unwrap());
        for id in ids {
            self.handle_objs.remove(&id);
            self.handles.retain(|_, l| *l != id);
            self.core.layer_handle_destroyed(id);
        }
    }

    fn handle_for(&mut self, layer: LayerId, dead: &Arc<Mutex<Vec<LayerId>>>) -> SpIBinder {
        let obj = Arc::new(LayerHandle { layer_id: layer, dead: Arc::downgrade(dead) });
        self.handle_objs.insert(layer, Arc::downgrade(&obj));
        let r: Arc<dyn Remotable> = obj;
        self.handles.insert(local_id(&r), layer);
        SpIBinder::Local(r)
    }

    fn layer_of(&self, b: &Option<SpIBinder>) -> Option<LayerId> {
        b.as_ref().and_then(|b| match b {
            SpIBinder::Local(l) => self.handles.get(&local_id(l)).copied(),
            _ => None,
        })
    }

    fn remember(&mut self, b: &Option<SpIBinder>) -> Option<BinderKey> {
        b.as_ref().map(|b| {
            let k = binder_key(b);
            self.binders.entry(k).or_insert_with(|| b.clone());
            k
        })
    }

    /// Applies the core's host effects and turns client effects into deliveries.
    fn pump(&mut self, out: &mut Vec<Delivery>) {
        for e in self.core.take_host_effects() {
            self.host.apply(e);
        }
        for e in self.core.take_client_effects() {
            self.deliver(e, out);
        }
    }

    fn deliver(&mut self, e: ClientEffect, out: &mut Vec<Delivery>) {
        let cfg = self.wire;
        match e {
            ClientEffect::TransactionCompleted { listener, stats } => {
                let Some(to) = self.binders.get(&listener).cloned() else { return };
                let mut ls = ListenerStats::default();
                for s in stats {
                    let surfaces = s
                        .surfaces
                        .iter()
                        .filter_map(|c| {
                            // a stat without the layer's handle would reach libgui as a null `surfaceControl`; its callback lookup then
                            // dereferences a null `sp<SurfaceControl>` in the APP (SIGSEGV in `TransactionCompletedListener`: Flutter's
                            // SurfaceView layers): skip layers whose handle is already gone, the app has nothing to match them with
                            let Some(handle) = self.handle_objs.get(&c.layer_id).and_then(|w| w.upgrade()) else {
                                if std::env::var_os("RBSF_DEBUG").is_some() {
                                    eprintln!("rbsf: callback stats of layer {:?} skipped: its handle is gone", c.layer_id);
                                }
                                return None;
                            };
                            Some((c, SpIBinder::Local(handle as Arc<dyn Remotable>)))
                        })
                        .map(|(c, handle)| SurfaceStats {
                            surface_control: Some(handle),
                            acquire: AcquireTimeOrFence::Time(c.acquire_time),
                            previous_release_fence: c.previous_release.as_ref().map(|p| p.1.dup()),
                            transform_hint: Some(c.transform_hint),
                            current_max_acquired_buffer_count: c.current_max_acquired_buffer_count,
                            corner_radii: c.corner_radii,
                            event_stats: FrameEventHistoryStats {
                                frame_number: c.frame_number,
                                previous_frame_number: c.previous_frame_number,
                                gpu_composition_done_fence: None,
                                compositor_timing: c.compositor_timing,
                                refresh_start_time: c.refresh_start_time,
                                dequeue_ready_time: c.dequeue_ready_time,
                            },
                            previous_release_callback_id: c
                                .previous_release
                                .as_ref()
                                .map(|p| p.0)
                                .unwrap_or(ReleaseCallbackId::INVALID),
                        })
                        .collect();
                    ls.transaction_stats.push(TransactionStats {
                        callback_ids: s.callback_ids,
                        latch_time: s.latch_time,
                        present_fence: s.present_fence,
                        surface_stats: surfaces,
                    });
                }
                if std::env::var_os("RBSF_DEBUG").is_some() {
                    for t in &ls.transaction_stats {
                        eprintln!(
                            "rbsf: onTransactionCompleted to {listener:?}: ids {:?} latch {} present_fence {} surfaces {}",
                            t.callback_ids,
                            t.latch_time,
                            t.present_fence.as_ref().map_or("none", |f| if f.is_valid() { "valid" } else { "no-fence" }),
                            t.surface_stats.iter().map(|x| format!("(frame {} prev {} rel_fence {})", x.event_stats.frame_number, x.event_stats.previous_frame_number, x.previous_release_fence.is_some())).collect::<Vec<_>>().join(",")
                        );
                    }
                }
                let mut p = Parcel::new();
                if write_on_transaction_completed(&mut p, &ls, &cfg).is_ok() {
                    out.push(Delivery::Transact { to, code: ON_TRANSACTION_COMPLETED, data: p, flags: FLAG_ONEWAY });
                }
            }
            ClientEffect::ReleaseBuffer { listener, channel, id, fence, current_max_acquired_buffer_count, remove_from_cache, .. } => {
                if let Some(to) = listener.and_then(|l| self.binders.get(&l).cloned()) {
                    let mut p = Parcel::new();
                    if write_on_release_buffer(&mut p, id, &fence, current_max_acquired_buffer_count, remove_from_cache).is_ok() {
                        out.push(Delivery::Transact { to, code: ON_RELEASE_BUFFER, data: p, flags: FLAG_ONEWAY });
                    }
                }
                if let Some(sock) = channel.and_then(|c| self.channels.get(&c).cloned()) {
                    // errors (peer gone) are expected during teardown
                    let _ = write_release_fence(&sock, id, &fence, current_max_acquired_buffer_count);
                }
            }
            ClientEffect::QueueStalled { listener, reason } => {
                if let Some(to) = self.binders.get(&listener).cloned() {
                    let mut p = Parcel::new();
                    write_on_transaction_queue_stalled(&mut p, &reason);
                    out.push(Delivery::Transact { to, code: ON_TRANSACTION_QUEUE_STALLED, data: p, flags: FLAG_ONEWAY });
                }
            }
            ClientEffect::DisplayEvent { conn, event } => {
                if let Some(c) = self.conns.get(&conn) {
                    // a full socket drops the event (EventThread::dispatchEvent logs EAGAIN)
                    let _ = send_event(&c.send, &event);
                }
            }
            ClientEffect::ScreenCaptureFailed { listener, status } => {
                if let Some(to) = self.binders.get(&listener).cloned() {
                    let mut p = Parcel::new();
                    write_on_screen_capture_error(&mut p, status);
                    out.push(Delivery::Transact { to, code: ON_SCREEN_CAPTURE_COMPLETED, data: p, flags: FLAG_ONEWAY });
                }
            }
        }
    }
}

impl Shared {
    fn run<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut out = vec![];
        let r = {
            let mut g = self.inner.lock().unwrap();
            g.reap(&self.dead);
            let r = f(&mut g);
            g.pump(&mut out);
            r
        };
        for d in out {
            match d {
                Delivery::Transact { to, code, data, flags } => {
                    // one way calls to a dead listener fail quietly; its callbacks are dropped
                    if to.transact(code, &data, flags).is_err() {
                        let k = binder_key(&to);
                        let mut g = self.inner.lock().unwrap();
                        g.binders.remove(&k);
                        g.core.listener_died(k);
                    }
                }
            }
        }
        r
    }
}

// ---- the public handle -------------------------------------------------------------------------------

/// The SurfaceFlinger replacement. Create it, register the two services with the service
/// manager, and drive it with `vsync` from the compositor.
#[derive(Clone)]
pub struct SurfaceFlinger {
    shared: Arc<Shared>,
}

impl SurfaceFlinger {
    pub fn new(cfg: ServerConfig, host: Box<dyn Host + Send>) -> SurfaceFlinger {
        let display_token: Arc<dyn Remotable> = Arc::new(DisplayToken);
        let key = local_id(&display_token);
        let core = Core::new(cfg.core.clone(), key);
        let inner = Inner {
            core,
            host,
            wire: cfg.wire,
            cfg,
            binders: HashMap::new(),
            handles: HashMap::new(),
            handle_objs: HashMap::new(),
            channels: HashMap::new(),
            next_channel: 1,
            conns: HashMap::new(),
            display_token,
            publisher: Arc::new(WindowInfosPublisher),
            last_now: 0,
            next_window_listener: 1,
        };
        SurfaceFlinger { shared: Arc::new(Shared { inner: Mutex::new(inner), dead: Arc::new(Mutex::new(vec![])) }) }
    }

    /// The binder to register as `"SurfaceFlinger"` (`android.ui.ISurfaceComposer`).
    pub fn legacy_service(&self) -> SpIBinder {
        SpIBinder::new_local(LegacyService { shared: self.shared.clone() })
    }

    /// The binder to register as `"SurfaceFlingerAIDL"` (`android.gui.ISurfaceComposer`).
    pub fn aidl_service(&self) -> SpIBinder {
        SpIBinder::new_local(AidlService { shared: self.shared.clone() })
    }

    /// The compositor reports a display refresh. `now` and `vsync_ts` are `CLOCK_MONOTONIC` ns.
    pub fn vsync(&self, now: i64, vsync_ts: i64, period: i64) {
        self.shared.run(|i| {
            i.last_now = now;
            let Inner { core, host, .. } = i;
            if !stats_enabled() {
                core.vsync(now, vsync_ts, period, host.as_ref());
                return;
            }
            let before = core.commit_seq();
            core.vsync(now, vsync_ts, period, host.as_ref());
            let after = core.commit_seq();
            if after != before {
                // bench aid: one line per commit, `t` = when the compositor core committed, `dur` = what the vsync call took
                let layers = core.last_commit_latched_names().join(",");
                eprintln!("rbsf: SFSTAT commit id={after} t={now} vsync={vsync_ts} dur={} layers={layers}", monotonic_ns() - now);
            }
        });
    }

    pub fn frame_presented(&self, commit_id: u64, present_time: i64, fence: Fence) {
        if stats_enabled() {
            eprintln!("rbsf: SFSTAT present id={commit_id} t={present_time} now={}", monotonic_ns());
        }
        self.shared.run(|i| i.core.frame_presented(commit_id, present_time, fence));
    }

    pub fn buffer_released(&self, layer_id: LayerId, buffer_id: u64, fence: Fence) -> bool {
        self.shared.run(|i| i.core.buffer_released(layer_id, buffer_id, fence))
    }

    pub fn buffer_import_failed(&self, layer_id: LayerId, buffer_id: u64) {
        self.shared.run(|i| i.core.buffer_import_failed(layer_id, buffer_id))
    }

    pub fn set_display_mode(&self, mode_id: i32) -> std::result::Result<(), Error> {
        self.shared.run(|i| {
            let now = i.last_now;
            i.core.set_display_mode(mode_id, now)
        })
    }

    /// The compositor learned the real display (size, refresh rates, density...): see
    /// [`Core::set_display_config`].
    pub fn set_display_config(&self, cfg: DisplayConfig) -> std::result::Result<(), Error> {
        self.shared.run(|i| {
            let now = i.last_now;
            i.core.set_display_config(cfg, now)
        })
    }

    /// Runs `f` on the core under the lock (tests, dumps).
    pub fn with_core<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        self.shared.run(|i| f(&mut i.core))
    }
}

// ---- helpers ----------------------------------------------------------------------------------------

fn status_of(e: Error) -> Status {
    match e {
        Error::PermissionDenied => Status::security(""),
        Error::BadValue => Status::illegal_argument(""),
        Error::InvalidOperation => Status::illegal_state(""),
        other => Status::service_specific(other.status(), ""),
    }
}

fn ok_reply(reply: &mut Parcel) {
    reply.write_no_exception();
}

fn fail(reply: &mut Parcel, e: Error) -> StatusT {
    status_of(e).write_header(reply);
    OK
}

/// Skips an `in` parcelable argument we do not need: `[1][size][...]` (or `[0]` for null).
fn skip_parcelable(p: &mut Parcel) -> PResult2<()> {
    if !p.read_marker()? {
        return Ok(());
    }
    let start = p.data_position();
    let size = p.read_i32()?;
    if size < 4 {
        return Err(BAD_VALUE);
    }
    p.set_data_position(start + size as usize)
}
type PResult2<T> = std::result::Result<T, StatusT>;

fn nonnull(b: Option<SpIBinder>) -> PResult2<SpIBinder> {
    b.ok_or(UNEXPECTED_NULL)
}

// ---- android.ui.ISurfaceComposer ("SurfaceFlinger") -----------------------------------------------------

struct LegacyService {
    shared: Arc<Shared>,
}

impl Remotable for LegacyService {
    fn descriptor(&self) -> String {
        DESCRIPTOR_UI_SURFACE_COMPOSER.into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        match code {
            SET_TRANSACTION_STATE => {
                if !data.enforce_interface(DESCRIPTOR_UI_SURFACE_COMPOSER) {
                    return PERMISSION_DENIED;
                }
                let wire = self.shared.inner.lock().unwrap().wire;
                let (state, token) = match read_set_transaction_state(data, &wire) {
                    Ok(x) => x,
                    Err(e) => {
                        if std::env::var_os("RBSF_DEBUG").is_some() {
                            eprintln!("rbsf: setTransactionState from pid {} does not decode: status {e}", calling_pid());
                        }
                        return e;
                    }
                };
                if std::env::var_os("RBSF_DEBUG").is_some() {
                    eprintln!(
                        "rbsf: setTransactionState id {:#x} flags {:#x} states {} displays {} callbacks {}",
                        state.id, state.flags, state.composer_states.len(), state.display_states.len(), state.listener_callbacks.len()
                    );
                }
                let (pid, uid) = (calling_pid(), calling_uid());
                self.shared.run(|i| queue_transaction(i, state, token, pid, uid, &self.shared.dead));
                OK
            }
            GET_SCHEDULING_POLICY_LEGACY => {
                // BnSurfaceComposer::onTransact: raw policy and priority, no exception header
                let (policy, prio) = scheduling_policy();
                reply.write_i32(policy);
                reply.write_i32(prio);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

fn scheduling_policy() -> (i32, i32) {
    // SAFETY: querying our own policy.
    let policy = unsafe { libc::sched_getscheduler(0) };
    // zeroed, not a struct literal: musl's `sched_param` has extra SCHED_SPORADIC fields (aarch64-unknown-linux-musl build)
    // SAFETY: `sched_param` is plain data; all-zero is valid.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    // SAFETY: valid out pointer.
    unsafe { libc::sched_getparam(0, &mut param) };
    (policy.max(0), param.sched_priority)
}

/// `SurfaceFlinger::setTransactionState`: turns the wire transaction into the core's.
fn queue_transaction(
    i: &mut Inner,
    state: TransactionState,
    apply_token: Option<SpIBinder>,
    pid: i32,
    uid: u32,
    _dead: &Arc<Mutex<Vec<LayerId>>>,
) {
    let permissions = i.cfg.permissions(uid);
    let apply = apply_token.as_ref().map(binder_key).unwrap_or(0);
    let mut t = Transaction::new(state.id, apply);
    t.flags = state.flags;
    t.desired_present_time = state.desired_present_time;
    t.is_auto_timestamp = state.is_auto_timestamp;
    t.frame_timeline = state.frame_timeline_info;
    t.pid = pid;
    t.uid = uid as i32;
    t.permissions = permissions;
    t.has_listener_callbacks = state.has_listener_callbacks;
    t.barriers = state.barriers;
    for u in &state.uncache_buffers {
        if let Some(k) = i.remember(&u.token) {
            t.uncache.push((k, u.id));
        }
    }
    for l in &state.listener_callbacks {
        if let Some(k) = i.remember(&l.listener) {
            t.listener_callbacks.push((k, l.callback_ids.clone()));
        }
    }
    for ls in state.composer_states {
        let layer_id = i.layer_of(&ls.surface);
        let mut r = ResolvedState::new(ls, layer_id);
        let w = r.state.what;
        if w & what::E_REPARENT != 0 {
            r.parent = r.state.parent.as_ref().and_then(|sc| i.layer_of(&sc.handle));
        }
        if w & what::E_RELATIVE_LAYER_CHANGED != 0 {
            r.relative_parent = r.state.relative_layer.as_ref().and_then(|sc| i.layer_of(&sc.handle));
        }
        for l in r.state.listeners.clone() {
            if let Some(k) = i.remember(&l.listener) {
                r.listeners.push((k, l.callback_ids));
            }
        }
        if let Some(bd) = r.state.buffer_data.clone() {
            r.release_listener = i.remember(&bd.release_buffer_listener);
            r.cache_token = i.remember(&bd.cached_buffer.token);
        }
        if w & what::E_BUFFER_RELEASE_CHANNEL_CHANGED != 0 {
            if let Some(c) = &r.state.buffer_release_channel {
                let id = i.next_channel;
                i.next_channel += 1;
                i.channels.insert(id, c.fd.clone());
                r.release_channel = Some(id);
            }
        }
        t.states.push(r);
    }
    for d in state.display_states {
        let token = d.token.as_ref().map(binder_key).unwrap_or(0);
        t.displays.push(TxDisplay { token, state: d });
    }
    // input window commands need ACCESS_SURFACE_FLINGER and are handled by Rubisco's input stack
    // (they carry no state this crate keeps); focus requests and reported listeners are dropped.
    let now = monotonic_ns();
    i.core.queue_transaction(t, now);
}

// ---- android.gui.ISurfaceComposer ("SurfaceFlingerAIDL") ------------------------------------------------

struct AidlService {
    shared: Arc<Shared>,
}

impl Remotable for AidlService {
    fn descriptor(&self) -> String {
        DESC_SF_AIDL.into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(1..=80).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(DESC_SF_AIDL) {
            return BAD_TYPE;
        }
        match self.dispatch(code, data, reply) {
            Ok(()) => OK,
            Err(e) => e,
        }
    }
}

impl AidlService {
    fn dispatch(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult2<()> {
        use codes::sf::*;
        let sh = &self.shared;
        let (uid, pid) = (calling_uid(), calling_pid());
        match code {
            BOOT_FINISHED => {
                sh.run(|i| i.core.boot_finished());
                ok_reply(reply);
            }
            CREATE_DISPLAY_EVENT_CONNECTION => {
                let _source = d.read_i32()?;
                let registration = d.read_i32()?;
                let _layer = d.read_strong_binder()?;
                let conn = sh.run(|i| -> PResult2<SpIBinder> {
                    let id = i.core.create_connection(uid as i32, registration);
                    let tube = BitTube::new().map_err(|_| NO_MEMORY)?;
                    i.conns.insert(id, ConnData { send: tube.send, recv: Some(tube.recv) });
                    Ok(SpIBinder::new_local(EventConnection { shared: sh.clone(), id }))
                })?;
                ok_reply(reply);
                reply.write_strong_binder(Some(&conn));
            }
            CREATE_CONNECTION => {
                let client = sh.run(|i| i.core.create_client(pid, uid as i32));
                ok_reply(reply);
                reply.write_strong_binder(Some(&SpIBinder::new_local(ClientService { shared: sh.clone(), client })));
            }
            CREATE_VIRTUAL_DISPLAY => {
                // unsupported: null token (SurfaceFlinger returns null when it cannot)
                let _ = (d.read_str16()?, d.read_bool()?, d.read_i32()?, d.read_str16()?, d.read_f32()?);
                ok_reply(reply);
                reply.write_strong_binder(None);
            }
            DESTROY_VIRTUAL_DISPLAY => {
                let _ = d.read_strong_binder()?;
                { fail(reply, Error::BadValue); return Ok(()); }
            }
            GET_PHYSICAL_DISPLAY_IDS => {
                let ids = sh.run(|i| i.core.physical_display_ids());
                ok_reply(reply);
                reply.write_i32(ids.len() as i32);
                for id in ids {
                    reply.write_u64(id);
                }
            }
            GET_PHYSICAL_DISPLAY_TOKEN => {
                let id = d.read_i64()? as u64;
                let tok = sh.run(|i| {
                    if i.core.physical_display_ids().contains(&id) {
                        Some(SpIBinder::Local(i.display_token.clone()))
                    } else {
                        None
                    }
                });
                ok_reply(reply);
                reply.write_strong_binder(tok.as_ref());
            }
            GET_SUPPORTED_FRAME_TIMESTAMPS => {
                // SurfaceFlinger.cpp:1165: without DISPLAY_PRESENT unless reliable present fences
                ok_reply(reply);
                // REQUESTED_PRESENT, ACQUIRE, LATCH, FIRST_REFRESH_START, LAST_REFRESH_START,
                // GPU_COMPOSITION_DONE, DEQUEUE_READY, RELEASE, DISPLAY_PRESENT
                let v = [1, 3, 2, 4, 5, 6, 8, 9, 7];
                reply.write_i32(v.len() as i32);
                for x in v {
                    reply.write_i32(x);
                }
            }
            SET_POWER_MODE => {
                let tok = d.read_strong_binder()?;
                let mode = d.read_i32()?;
                if uid_lacks_access(sh, uid) {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                let r = sh.run(|i| {
                    if tok.as_ref().map(binder_key) != Some(i.core.display_token()) {
                        return Err(Error::BadValue);
                    }
                    let now = i.last_now;
                    i.core.set_power_mode(mode, now)
                });
                return self.finish(reply, r);
            }
            GET_DISPLAY_STATS => {
                let _tok = d.read_strong_binder()?;
                let (t, p) = sh.run(|i| i.core.display_stats());
                ok_reply(reply);
                reply.write_marker(true);
                write_display_stat_info(reply, t, p);
            }
            GET_DISPLAY_STATE => {
                let tok = nonnull(d.read_strong_binder()?)?;
                let r = sh.run(|i| {
                    if i.core.is_display_token(binder_key(&tok)) {
                        Some(i.core.display_state())
                    } else {
                        None
                    }
                });
                match r {
                    Some(s) => {
                        ok_reply(reply);
                        reply.write_marker(true);
                        s.write_to_parcel(reply);
                    }
                    None => {
                        fail(reply, Error::NameNotFound);
                        return Ok(());
                    }
                }
            }
            GET_STATIC_DISPLAY_INFO => {
                let id = d.read_i64()? as u64;
                let r = sh.run(|i| i.core.physical_display_ids().contains(&id).then(|| i.core.static_display_info()));
                match r {
                    Some(s) => {
                        ok_reply(reply);
                        reply.write_marker(true);
                        s.write_to_parcel(reply);
                    }
                    None => {
                        fail(reply, Error::NameNotFound);
                        return Ok(());
                    }
                }
            }
            GET_DYNAMIC_DISPLAY_INFO_FROM_ID => {
                let id = d.read_i64()? as u64;
                let r = sh.run(|i| i.core.physical_display_ids().contains(&id).then(|| i.core.dynamic_display_info()));
                match r {
                    Some(s) => {
                        ok_reply(reply);
                        reply.write_marker(true);
                        s.write_to_parcel(reply);
                    }
                    None => {
                        fail(reply, Error::NameNotFound);
                        return Ok(());
                    }
                }
            }
            GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN => {
                let tok = nonnull(d.read_strong_binder()?)?;
                let r = sh.run(|i| i.core.is_display_token(binder_key(&tok)).then(|| i.core.dynamic_display_info()));
                match r {
                    Some(s) => {
                        ok_reply(reply);
                        reply.write_marker(true);
                        s.write_to_parcel(reply);
                    }
                    None => {
                        fail(reply, Error::NameNotFound);
                        return Ok(());
                    }
                }
            }
            GET_DISPLAY_NATIVE_PRIMARIES => {
                let tok = nonnull(d.read_strong_binder()?)?;
                if !sh.run(|i| i.core.is_display_token(binder_key(&tok))) {
                    { fail(reply, Error::NameNotFound); return Ok(()); }
                }
                ok_reply(reply);
                reply.write_marker(true);
                write_display_primaries(reply, &SRGB_PRIMARIES_XYZ);
            }
            SET_ACTIVE_COLOR_MODE => {
                let _tok = d.read_strong_binder()?;
                let mode = d.read_i32()?;
                if uid_lacks_access(sh, uid) {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                let r = sh.run(|i| i.core.set_active_color_mode(mode));
                return self.finish(reply, r);
            }
            SET_BOOT_DISPLAY_MODE | CLEAR_BOOT_DISPLAY_MODE => {
                // no boot display config on this display: SurfaceFlinger returns INVALID_OPERATION
                { fail(reply, Error::InvalidOperation); return Ok(()); }
            }
            GET_BOOT_DISPLAY_MODE_SUPPORT | GET_HDR_OUTPUT_CONVERSION_SUPPORT | GET_DISPLAY_BRIGHTNESS_SUPPORT
            | GET_PROTECTED_CONTENT_SUPPORT | IS_WIDE_COLOR_DISPLAY => {
                // all false: no boot mode, no HDR conversion, no brightness control, no protected
                // content, sRGB panel (`wide_color` is reported by the dynamic info only)
                ok_reply(reply);
                reply.write_bool(false);
            }
            GET_HDR_CONVERSION_CAPABILITIES => {
                ok_reply(reply);
                reply.write_i32(0);
            }
            SET_HDR_CONVERSION_STRATEGY => {
                { fail(reply, Error::InvalidOperation); return Ok(()); }
            }
            SET_AUTO_LOW_LATENCY_MODE | SET_GAME_CONTENT_TYPE => {
                let _ = (d.read_strong_binder()?, d.read_bool()?);
                ok_reply(reply);
            }
            GET_MAX_LAYER_PICTURE_PROFILES => {
                ok_reply(reply);
                reply.write_i32(0);
            }
            CAPTURE_DISPLAY => {
                skip_parcelable(d)?;
                let l = d.read_strong_binder()?;
                self.capture_fail(l);
            }
            CAPTURE_DISPLAY_BY_ID => {
                let _id = d.read_i64()?;
                skip_parcelable(d)?;
                let l = d.read_strong_binder()?;
                self.capture_fail(l);
            }
            CAPTURE_LAYERS_SYNC => {
                skip_parcelable(d)?;
                ok_reply(reply);
                reply.write_marker(true);
                write_screen_capture_error(reply, Error::InvalidOperation.status());
            }
            CAPTURE_LAYERS => {
                skip_parcelable(d)?;
                let l = d.read_strong_binder()?;
                self.capture_fail(l);
            }
            CLEAR_ANIMATION_FRAME_STATS => ok_reply(reply),
            GET_ANIMATION_FRAME_STATS => {
                let p = sh.run(|i| i.core.display_stats().1);
                ok_reply(reply);
                reply.write_marker(true);
                write_frame_stats(reply, p);
            }
            OVERRIDE_HDR_TYPES => {
                let _ = d.read_strong_binder()?;
                if uid_lacks_access(sh, uid) {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                ok_reply(reply);
            }
            ON_PULL_ATOM => {
                let _atom = d.read_i32()?;
                if uid != 1000 {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                ok_reply(reply);
                reply.write_marker(true);
                reply.write_structured(|p| {
                    p.write_i32(0); // empty byte[]
                    p.write_bool(false); // success = false
                });
            }
            GET_COMPOSITION_PREFERENCE => {
                ok_reply(reply);
                reply.write_marker(true);
                write_composition_preference(reply, [DATASPACE_V0_SRGB, PIXEL_FORMAT_RGBA_8888, DATASPACE_V0_SRGB, PIXEL_FORMAT_RGBA_8888]);
            }
            GET_DISPLAYED_CONTENT_SAMPLING_ATTRIBUTES | SET_DISPLAY_CONTENT_SAMPLING_ENABLED | GET_DISPLAYED_CONTENT_SAMPLE => {
                { fail(reply, Error::InvalidOperation); return Ok(()); }
            }
            ADD_REGION_SAMPLING_LISTENER | ADD_REGION_SAMPLING_LISTENER_WITH_STOP_LAYER_ID | REMOVE_REGION_SAMPLING_LISTENER
            | ADD_FPS_LISTENER | REMOVE_FPS_LISTENER | ADD_TUNNEL_MODE_ENABLED_LISTENER | REMOVE_TUNNEL_MODE_ENABLED_LISTENER
            | ADD_HDR_LAYER_INFO_LISTENER | REMOVE_HDR_LAYER_INFO_LISTENER | ADD_JANK_LISTENER | SET_DESIRED_DISPLAY_MODE_SPECS
            | SET_GLOBAL_SHADOW_SETTINGS | SET_GAME_MODE_FRAME_RATE_OVERRIDE | SET_GAME_DEFAULT_FRAME_RATE_OVERRIDE
            | ENABLE_REFRESH_RATE_OVERLAY | SET_DEBUG_FLASH | SCHEDULE_COMPOSITE | SCHEDULE_COMMIT | FORCE_CLIENT_COMPOSITION
            | REMOVE_WINDOW_INFOS_LISTENER | FORCE_PACESETTER | RESET_FORCED_PACESETTER => {
                // accepted and recorded nowhere: listeners that never fire, hints we ignore
                ok_reply(reply);
            }
            GET_REGION_SAMPLING_LISTENERS => {
                ok_reply(reply);
                reply.write_i32(0);
            }
            GET_DESIRED_DISPLAY_MODE_SPECS => {
                let (def, hz) = sh.run(|i| {
                    let m = i.core.dynamic_display_info();
                    (m.active_display_mode_id, m.render_frame_rate)
                });
                ok_reply(reply);
                reply.write_marker(true);
                write_display_mode_specs(reply, def, hz, hz);
            }
            SET_DISPLAY_BRIGHTNESS => {
                { fail(reply, Error::InvalidOperation); return Ok(()); }
            }
            NOTIFY_POWER_BOOST | UPDATE_SMALL_AREA_DETECTION | SET_SMALL_AREA_DETECTION_THRESHOLD | NOTIFY_SHUTDOWN
            | FLUSH_JANK_DATA | REMOVE_JANK_LISTENER | ADD_ACTIVE_PICTURE_LISTENER | REMOVE_ACTIVE_PICTURE_LISTENER => {
                // one way
            }
            GET_DISPLAY_DECORATION_SUPPORT => {
                ok_reply(reply);
                reply.write_marker(false);
            }
            GET_GPU_CONTEXT_PRIORITY => {
                ok_reply(reply);
                reply.write_i32(0x3102); // EGL_CONTEXT_PRIORITY_MEDIUM_IMG
            }
            GET_MAX_ACQUIRED_BUFFER_COUNT => {
                let n = sh.run(|i| i.core.max_acquired_buffer_count());
                ok_reply(reply);
                reply.write_i32(n);
            }
            ADD_WINDOW_INFOS_LISTENER => {
                let _l = d.read_strong_binder()?;
                if uid_lacks_access(sh, uid) {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                let (publisher, id) = sh.run(|i| {
                    let id = i.next_window_listener;
                    i.next_window_listener += 1;
                    (SpIBinder::Local(i.publisher.clone()), id)
                });
                ok_reply(reply);
                reply.write_marker(true);
                reply.write_structured(|p| {
                    p.write_i64(id);
                    p.write_strong_binder(Some(&publisher));
                });
            }
            GET_OVERLAY_SUPPORT => {
                ok_reply(reply);
                reply.write_marker(true);
                write_overlay_properties_empty(reply);
            }
            GET_STALLED_TRANSACTION_INFO => {
                let _pid = d.read_i32()?;
                if uid_lacks_access(sh, uid) {
                    { fail(reply, Error::PermissionDenied); return Ok(()); }
                }
                ok_reply(reply);
                reply.write_marker(false);
            }
            GET_SCHEDULING_POLICY => {
                let (p, prio) = scheduling_policy();
                ok_reply(reply);
                reply.write_marker(true);
                write_scheduling_policy(reply, p, prio);
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }

    fn finish(&self, reply: &mut Parcel, r: std::result::Result<(), Error>) -> PResult2<()> {
        match r {
            Ok(()) => ok_reply(reply),
            Err(e) => {
                status_of(e).write_header(reply);
            }
        }
        Ok(())
    }

    fn capture_fail(&self, listener: Option<SpIBinder>) {
        self.shared.run(|i| {
            if let Some(k) = i.remember(&listener) {
                i.core.screen_capture_unsupported(k);
            }
        });
    }
}

fn uid_lacks_access(sh: &Shared, uid: u32) -> bool {
    !sh.inner.lock().unwrap().cfg.access_uids.contains(&uid)
}

// ---- android.gui.ISurfaceComposerClient ----------------------------------------------------------------

struct ClientService {
    shared: Arc<Shared>,
    client: ClientId,
}

impl Drop for ClientService {
    fn drop(&mut self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.core.remove_client(self.client);
        }
    }
}

impl Remotable for ClientService {
    fn descriptor(&self) -> String {
        DESC_CLIENT.into()
    }

    fn on_transact(&self, code: u32, d: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(1..=6).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !d.enforce_interface(DESC_CLIENT) {
            return BAD_TYPE;
        }
        let uid = calling_uid();
        let sh = &self.shared;
        let r: PResult2<()> = (|| {
            match code {
                codes::client::CREATE_SURFACE => {
                    let name = d.read_str16()?;
                    let flags = d.read_i32()?;
                    let parent = d.read_strong_binder()?;
                    if !d.read_marker()? {
                        return Err(UNEXPECTED_NULL);
                    }
                    let metadata = LayerMetadata::read(d)?;
                    let res = sh.run(|i| {
                        let perms = i.cfg.permissions(uid);
                        let given = parent.is_some();
                        let pid = i.layer_of(&parent);
                        let c = i.core.create_layer(self.client, &name, flags, pid, given, metadata, perms)?;
                        let h = i.handle_for(c.layer_id, &sh.dead);
                        Ok::<_, Error>((c, h))
                    });
                    match res {
                        Ok((c, h)) => {
                            ok_reply(reply);
                            reply.write_marker(true);
                            CreateSurfaceResult {
                                handle: Some(h),
                                layer_id: c.layer_id,
                                layer_name: c.name,
                                transform_hint: c.transform_hint as i32,
                            }
                            .write_to_parcel(reply);
                        }
                        Err(e) => status_of(e).write_header(reply),
                    }
                }
                codes::client::CLEAR_LAYER_FRAME_STATS => {
                    let h = d.read_strong_binder()?;
                    let found = sh.run(|i| i.layer_of(&h).map(|l| i.core.has_layer(l)).unwrap_or(false));
                    if found {
                        ok_reply(reply)
                    } else {
                        status_of(Error::NameNotFound).write_header(reply)
                    }
                }
                codes::client::GET_LAYER_FRAME_STATS => {
                    let h = d.read_strong_binder()?;
                    let r = sh.run(|i| i.layer_of(&h).filter(|l| i.core.has_layer(*l)).map(|_| i.core.display_stats().1));
                    match r {
                        Some(p) => {
                            ok_reply(reply);
                            reply.write_marker(true);
                            write_frame_stats(reply, p);
                        }
                        None => status_of(Error::NameNotFound).write_header(reply),
                    }
                }
                codes::client::MIRROR_SURFACE => {
                    let from = d.read_strong_binder()?;
                    let _stop = d.read_strong_binder()?;
                    let res = sh.run(|i| {
                        let perms = i.cfg.permissions(uid);
                        let l = i.layer_of(&from).ok_or(Error::NameNotFound)?;
                        let c = i.core.mirror_layer(self.client, l, perms)?;
                        let h = i.handle_for(c.layer_id, &sh.dead);
                        Ok::<_, Error>((c, h))
                    });
                    match res {
                        Ok((c, h)) => {
                            ok_reply(reply);
                            reply.write_marker(true);
                            CreateSurfaceResult { handle: Some(h), layer_id: c.layer_id, layer_name: c.name, transform_hint: 0 }
                                .write_to_parcel(reply);
                        }
                        Err(e) => status_of(e).write_header(reply),
                    }
                }
                codes::client::MIRROR_DISPLAY => {
                    let id = d.read_i64()? as u64;
                    let res = sh.run(|i| {
                        if !i.core.physical_display_ids().contains(&id) {
                            return Err(Error::NameNotFound);
                        }
                        let perms = i.cfg.permissions(uid);
                        let c = i.core.create_layer(
                            self.client,
                            &format!("MirrorRoot-{id}"),
                            create_flags::E_FX_SURFACE_CONTAINER,
                            None,
                            false,
                            LayerMetadata::default(),
                            perms,
                        )?;
                        let h = i.handle_for(c.layer_id, &sh.dead);
                        Ok((c, h))
                    });
                    match res {
                        Ok((c, h)) => {
                            ok_reply(reply);
                            reply.write_marker(true);
                            CreateSurfaceResult { handle: Some(h), layer_id: c.layer_id, layer_name: c.name, transform_hint: 0 }
                                .write_to_parcel(reply);
                        }
                        Err(e) => status_of(e).write_header(reply),
                    }
                }
                codes::client::GET_SCHEDULING_POLICY => {
                    let (p, prio) = scheduling_policy();
                    ok_reply(reply);
                    reply.write_marker(true);
                    write_scheduling_policy(reply, p, prio);
                }
                _ => return Err(UNKNOWN_TRANSACTION),
            }
            Ok(())
        })();
        match r {
            Ok(()) => OK,
            Err(e) => e,
        }
    }
}

// ---- android.gui.IDisplayEventConnection -----------------------------------------------------------------

struct EventConnection {
    shared: Arc<Shared>,
    id: ConnId,
}

impl Drop for EventConnection {
    fn drop(&mut self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.core.remove_connection(self.id);
            g.conns.remove(&self.id);
        }
    }
}

impl Remotable for EventConnection {
    fn descriptor(&self) -> String {
        DESC_CONN.into()
    }

    fn on_transact(&self, code: u32, d: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(1..=5).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !d.enforce_interface(DESC_CONN) {
            return BAD_TYPE;
        }
        let sh = &self.shared;
        let r: PResult2<()> = (|| {
            match code {
                codes::conn::STEAL_RECEIVE_CHANNEL => {
                    let fds = sh.run(|i| {
                        let c = i.conns.get_mut(&self.id)?;
                        let recv = c.recv.take()?;
                        let send = c.send.try_clone().ok()?;
                        Some((recv, send))
                    });
                    match fds {
                        Some((recv, send)) => {
                            ok_reply(reply);
                            reply.write_marker(true);
                            reply.write_file_descriptor(recv.as_fd())?;
                            reply.write_file_descriptor(send.as_fd())?;
                        }
                        None => status_of(Error::InvalidOperation).write_header(reply),
                    }
                }
                codes::conn::SET_VSYNC_RATE => {
                    let n = d.read_i32()?;
                    sh.run(|i| i.core.set_vsync_rate(self.id, n));
                    ok_reply(reply);
                }
                codes::conn::REQUEST_NEXT_VSYNC => {
                    sh.run(|i| i.core.request_next_vsync(self.id));
                }
                codes::conn::GET_LATEST_VSYNC_EVENT_DATA => {
                    let data = sh.run(|i| {
                        let now = monotonic_ns();
                        i.core.latest_vsync_event_data(now)
                    });
                    ok_reply(reply);
                    reply.write_marker(true);
                    data.write_parcelable(reply);
                }
                codes::conn::GET_SCHEDULING_POLICY => {
                    let (p, prio) = scheduling_policy();
                    ok_reply(reply);
                    reply.write_marker(true);
                    write_scheduling_policy(reply, p, prio);
                }
                _ => return Err(UNKNOWN_TRANSACTION),
            }
            Ok(())
        })();
        match r {
            Ok(()) => OK,
            Err(e) => e,
        }
    }
}
