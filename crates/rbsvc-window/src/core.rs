//! The shared state of the window services and the effect executor.
//!
//! One [`Core`] owns the `Mutex<WindowManager>` (the "WM lock"), the binder registry (the
//! `IBinder`s rbwm only knows as integers) and the ordered effect queue.
//!
//! **Threading.** Every service call has the shape
//!
//! ```text
//! let (result, _) = core.mutate(|wm| wm.something(...));   // WM lock held; effects are queued here
//! core.flush();                                             // WM lock released; effects run here
//! // build the reply from `result` (and from what the effects created, e.g. the SurfaceControl)
//! ```
//!
//! * `mutate` takes the effects (and the queued IME calls) out of rbwm *while still holding the
//!   WM lock* and appends them to the queue, so the queue order is the mutation order.
//! * `flush` takes the executor lock (blocking) and runs the queued batches in order until the
//!   queue is empty. When it returns, every effect queued before the call has run (by this
//!   thread or by whoever held the executor), so a handler can read the `SurfaceControl` that a
//!   `CreateLayer` effect produced.
//! * A `flush` made from inside the executor (a `ShellHost` callback calling back into the
//!   service, a death cleanup) returns at once: the running executor drains what it queued.
//! * The registry lock is only ever held for short map operations, never across a binder call, a
//!   `SurfaceProvider`/`ShellHost`/`InputHost` call or the WM lock.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rbabi_app::Configuration;
use rbabi_window::relayout::{ClientWindowFrames as WFrames, WindowRelayoutResult};
use rbabi_window::sf::JavaTransaction;
use rbabi_window::surface::SurfaceControl;
use rbbinder::status::DEAD_OBJECT;
use rbbinder::{DeathRecipient, SpIBinder, Status};
use rbifaces::r#gen::android::hardware::display::i_display_manager_callback::{DisplayManagerCallbackProxy, IDisplayManagerCallback};
use rbifaces::r#gen::android::view::i_display_window_listener::{DisplayWindowListenerProxy, IDisplayWindowListener};
use rbifaces::r#gen::android::view::i_rotation_watcher::{IRotationWatcher, RotationWatcherProxy};
use rbifaces::r#gen::android::view::i_window::{IWindow, WindowProxy};
use rbifaces::r#gen::android::view::i_window_session_callback::{IWindowSessionCallback, WindowSessionCallbackProxy};
use rbwm::insets::LeashId;
use rbwm::{
    CallbackId, DisplayId, Effect, ImeCall, LayerId, SessionId, WindowId, WindowManager,
};

use crate::convert;
use crate::deps::{Deps, EmbeddedInputEvent, InputChannelKey, LayerSpec, LeashSpec};

thread_local! {
    static IN_EXEC: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the predictive-back callback of a window looks like (`OnBackInvokedCallbackInfo`).
#[derive(Clone, Debug)]
pub struct BackCallbackInfo {
    pub callback: SpIBinder,
    pub priority: i32,
    pub is_animation_callback: bool,
    pub override_behavior: i32,
}

#[allow(dead_code)] // uid/pid/binder are kept for dumps and for the death-link lifetime
pub(crate) struct SessionRec {
    pub callback: SpIBinder,
    pub cookie: Option<u64>,
    /// The session's own binder object, kept alive for as long as the session is.
    pub binder: SpIBinder,
    pub uid: i32,
    pub pid: i32,
}

#[allow(dead_code)] // pid is kept for dumps
pub(crate) struct WindowRec {
    pub binder: SpIBinder,
    pub session: SessionId,
    pub uid: i32,
    pub pid: i32,
    pub cookie: Option<u64>,
    pub back: Option<BackCallbackInfo>,
    pub window_id_binder: Option<SpIBinder>,
}

#[allow(dead_code)] // the token keeps the client's binder identity valid
pub(crate) struct EmbeddedRec {
    pub session: SessionId,
    pub token: SpIBinder,
}

#[allow(dead_code)] // the cookie is only needed to unlink the death recipient
pub(crate) struct DisplayCbRec {
    pub binder: SpIBinder,
    pub pid: i32,
    pub cookie: Option<u64>,
}

/// The `IBinder`s behind rbwm's integer identities, plus what the executor produced for them.
pub(crate) struct Registry {
    pub sessions: HashMap<SessionId, SessionRec>,
    pub windows: HashMap<WindowId, WindowRec>,
    pub layers: HashMap<LayerId, SurfaceControl>,
    pub leashes: HashMap<LeashId, SurfaceControl>,
    pub pending_tx: HashMap<(WindowId, i32), JavaTransaction>,
    pub display_cbs: HashMap<CallbackId, DisplayCbRec>,
    pub cb_by_pid: HashMap<i32, CallbackId>,
    pub rotation_watchers: HashMap<u64, (SpIBinder, Option<u64>)>,
    pub display_window_listeners: Vec<SpIBinder>,
    /// Tokens added with `addWindowToken`: kept so their binder identity stays valid.
    pub tokens: HashMap<u64, SpIBinder>,
    /// Input-channel connection token id -> owner.
    pub input_tokens: HashMap<u64, InputChannelKey>,
    pub embedded: HashMap<u64, EmbeddedRec>,
    pub controls_seq: HashMap<WindowId, i32>,
    pub animation_scales: [f32; 3],
}

impl Registry {
    fn new() -> Registry {
        Registry {
            sessions: HashMap::new(),
            windows: HashMap::new(),
            layers: HashMap::new(),
            leashes: HashMap::new(),
            pending_tx: HashMap::new(),
            display_cbs: HashMap::new(),
            cb_by_pid: HashMap::new(),
            rotation_watchers: HashMap::new(),
            display_window_listeners: Vec::new(),
            tokens: HashMap::new(),
            input_tokens: HashMap::new(),
            embedded: HashMap::new(),
            controls_seq: HashMap::new(),
            animation_scales: [1.0; 3],
        }
    }

    /// The next `InsetsSourceControl.Array.seq` of a window (strictly increasing).
    pub fn next_controls_seq(&mut self, w: WindowId) -> i32 {
        let s = self.controls_seq.entry(w).or_insert(rbwm::seq::INIT_SEQ);
        *s = rbwm::seq::next_seq(*s);
        *s
    }
}

struct Batch {
    effects: Vec<Effect>,
    ime: Vec<ImeCall>,
}

#[derive(Default)]
struct Queue {
    next: u64,
    pending: BTreeMap<u64, Batch>,
}

/// Dead binders found while running effects, cleaned up once the batch is done.
#[derive(Default)]
struct Dead {
    windows: Vec<WindowId>,
    display_cbs: Vec<CallbackId>,
}

pub struct Core {
    pub(crate) wm: Mutex<WindowManager>,
    pub(crate) deps: Deps,
    pub(crate) reg: Mutex<Registry>,
    queue: Mutex<Queue>,
    exec: Mutex<()>,
    next_session: AtomicU64,
    pub(crate) me: Weak<Core>,
}

// ---- death recipients ----------------------------------------------------------------------

struct SessionDeath {
    core: Weak<Core>,
    session: SessionId,
}

impl DeathRecipient for SessionDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(c) = self.core.upgrade() {
            c.session_died(self.session);
        }
    }
}

struct WindowDeath {
    core: Weak<Core>,
    window: WindowId,
}

impl DeathRecipient for WindowDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(c) = self.core.upgrade() {
            c.window_binder_died(self.window);
            c.flush();
        }
    }
}

struct DisplayCbDeath {
    core: Weak<Core>,
    cb: CallbackId,
}

impl DeathRecipient for DisplayCbDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(c) = self.core.upgrade() {
            c.display_callback_died(self.cb);
        }
    }
}

struct WatcherDeath {
    core: Weak<Core>,
    watcher: u64,
}

impl DeathRecipient for WatcherDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(c) = self.core.upgrade() {
            lock(&c.reg).rotation_watchers.remove(&self.watcher);
            c.mutate(|wm| wm.remove_rotation_watcher(self.watcher));
        }
    }
}

impl Core {
    pub(crate) fn new(deps: Deps) -> Arc<Core> {
        let wm = WindowManager::new(deps.default_display.clone());
        Arc::new_cyclic(|me| Core {
            wm: Mutex::new(wm),
            deps,
            reg: Mutex::new(Registry::new()),
            queue: Mutex::new(Queue::default()),
            exec: Mutex::new(()),
            next_session: AtomicU64::new(0),
            me: me.clone(),
        })
    }

    // ---- WM access ---------------------------------------------------------------------

    /// Runs `f` under the WM lock and queues the effects it produced (in mutation order).
    pub(crate) fn mutate<R>(&self, f: impl FnOnce(&mut WindowManager) -> R) -> R {
        let mut wm = lock(&self.wm);
        let r = f(&mut wm);
        let batch = Batch { effects: wm.take_effects(), ime: wm.take_ime_calls() };
        if !batch.effects.is_empty() || !batch.ime.is_empty() {
            let mut q = lock(&self.queue);
            let t = q.next;
            q.next += 1;
            q.pending.insert(t, batch);
        }
        drop(wm);
        r
    }

    /// Reads rbwm state (WM lock held, nothing queued).
    pub(crate) fn read<R>(&self, f: impl FnOnce(&WindowManager) -> R) -> R {
        let wm = lock(&self.wm);
        f(&wm)
    }

    /// Runs every queued effect (see the module doc).
    pub(crate) fn flush(&self) {
        if IN_EXEC.with(|c| c.get()) {
            return;
        }
        let _g = lock(&self.exec);
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                IN_EXEC.with(|c| c.set(false));
            }
        }
        IN_EXEC.with(|c| c.set(true));
        let _r = Reset;
        loop {
            let b = lock(&self.queue).pending.pop_first();
            let Some((_, b)) = b else { break };
            self.run_batch(b);
        }
    }

    // ---- sessions and windows --------------------------------------------------------------

    pub(crate) fn alloc_session(&self) -> SessionId {
        SessionId(self.next_session.fetch_add(1, Ordering::Relaxed) + 1)
    }

    pub(crate) fn session_died(&self, session: SessionId) {
        let rec = lock(&self.reg).sessions.remove(&session);
        if let Some(rec) = rec {
            if let Some(c) = rec.cookie {
                let _ = rec.callback.unlink_to_death(c);
            }
        }
        self.mutate(|wm| wm.session_died(session));
        self.flush();
    }

    pub(crate) fn link_session_death(&self, session: SessionId, callback: &SpIBinder) -> Option<u64> {
        callback.link_to_death(Arc::new(SessionDeath { core: self.me.clone(), session })).ok()
    }

    pub(crate) fn link_window_death(&self, window: WindowId, binder: &SpIBinder) -> Option<u64> {
        binder.link_to_death(Arc::new(WindowDeath { core: self.me.clone(), window })).ok()
    }

    pub(crate) fn link_display_cb_death(&self, cb: CallbackId, binder: &SpIBinder) -> Option<u64> {
        binder.link_to_death(Arc::new(DisplayCbDeath { core: self.me.clone(), cb })).ok()
    }

    pub(crate) fn link_watcher_death(&self, watcher: u64, binder: &SpIBinder) -> Option<u64> {
        binder.link_to_death(Arc::new(WatcherDeath { core: self.me.clone(), watcher })).ok()
    }

    /// The `IWindow` of a window died (`WindowState.DeathRecipient`): remove the window.
    /// Queues the effects; the caller flushes (the executor drains them itself).
    pub(crate) fn window_binder_died(&self, window: WindowId) {
        let session = lock(&self.reg).windows.get(&window).map(|w| w.session);
        if let Some(s) = session {
            self.mutate(|wm| wm.remove_dead_window(s, window));
        }
    }

    pub(crate) fn display_callback_died(&self, cb: CallbackId) {
        let rec = lock(&self.reg).display_cbs.remove(&cb);
        if let Some(rec) = rec {
            lock(&self.reg).cb_by_pid.remove(&rec.pid);
        }
        self.mutate(|wm| wm.unregister_display_callback(cb));
    }

    // ---- the executor ------------------------------------------------------------------------

    fn iwindow(&self, w: WindowId) -> Option<SpIBinder> {
        lock(&self.reg).windows.get(&w).map(|r| r.binder.clone())
    }

    fn leash_surface(&self, l: LeashId) -> Option<SurfaceControl> {
        lock(&self.reg).leashes.get(&l).cloned()
    }

    fn check(&self, w: WindowId, r: rbbinder::Result<()>, dead: &mut Dead) {
        if let Err(Status::Transport(DEAD_OBJECT)) = r {
            dead.windows.push(w);
        }
    }

    fn run_batch(&self, b: Batch) {
        let mut dead = Dead::default();
        for e in b.effects {
            self.exec_effect(e, &mut dead);
        }
        if let Some(ime) = &self.deps.ime {
            for c in b.ime {
                let mut g = ime.lock().unwrap_or_else(|e| e.into_inner());
                match c {
                    ImeCall::RequestedChanged { window, visible, tracker } => {
                        g.ime_requested_changed(window, visible, tracker);
                    }
                    ImeCall::WindowFocusLost(w) => g.window_focus_lost(w),
                    ImeCall::WindowRemoved(w) => g.window_removed(w),
                }
            }
        }
        // A window whose `IWindow` answers DEAD_OBJECT lives in a dead process: its whole session
        // goes (the session callback's death notification would follow; both are idempotent).
        let mut sessions: Vec<SessionId> = Vec::new();
        for w in dead.windows {
            let s = lock(&self.reg).windows.get(&w).map(|r| r.session);
            if let Some(s) = s {
                if !sessions.contains(&s) {
                    sessions.push(s);
                }
            }
        }
        for s in sessions {
            self.session_died(s);
        }
        for cb in dead.display_cbs {
            self.display_callback_died(cb);
        }
    }

    fn exec_effect(&self, e: Effect, dead: &mut Dead) {
        let surfaces = &self.deps.surfaces;
        match e {
            // ----- surfaces -----
            Effect::CreateLayer { layer, window, name, parent, window_type } => {
                let owner_uid = lock(&self.reg).windows.get(&window).map(|w| w.uid).unwrap_or(0);
                match surfaces.create_layer(&LayerSpec { layer, window, name, parent, window_type, owner_uid }) {
                    Ok(sc) => {
                        lock(&self.reg).layers.insert(layer, sc);
                    }
                    Err(s) => eprintln!("rbsvc-window: create_layer({layer:?}) failed: {s}"),
                }
            }
            Effect::DestroyLayer { layer, window } => {
                lock(&self.reg).layers.remove(&layer);
                surfaces.destroy_layer(layer, window);
            }
            Effect::SetLayerGeometry { layer, position, size, frame, .. } => {
                surfaces.set_layer_geometry(layer, position, size, frame);
                self.deps.input.windows_changed();
            }
            Effect::SetLayerVisible { layer, visible, .. } => surfaces.set_layer_visible(layer, visible),
            Effect::SetLayerAlpha { layer, alpha, .. } => surfaces.set_layer_alpha(layer, alpha),
            Effect::ReparentLayer { layer, parent, .. } => surfaces.reparent_layer(layer, parent),
            Effect::SetLayerOrder { parent, order } => surfaces.set_layer_order(parent, &order),
            Effect::ImeLayerAnchor { display, layer, above_task } => {
                surfaces.set_ime_layer_anchor(display, layer, above_task);
                // the shell parents the keyboard it draws next to the same anchor
                self.deps.shell.on_effect(&e);
            }
            Effect::ApplyPostDrawTransaction { window, layer, seq_id } => {
                let tx = lock(&self.reg).pending_tx.remove(&(window, seq_id));
                surfaces.apply_post_draw_transaction(layer, window, seq_id, tx);
            }
            Effect::CreateInsetsLeash { leash, source_id, display, window, layer } => {
                match surfaces.create_insets_leash(&LeashSpec { leash, source_id, display, window, layer }) {
                    Ok(sc) => {
                        lock(&self.reg).leashes.insert(leash, sc);
                    }
                    Err(s) => eprintln!("rbsvc-window: create_insets_leash({leash:?}) failed: {s}"),
                }
            }
            Effect::DestroyInsetsLeash { leash } => {
                lock(&self.reg).leashes.remove(&leash);
                surfaces.destroy_insets_leash(leash);
            }

            // ----- shell and input -----
            Effect::WindowRemoved { window, .. } => {
                self.forget_window(window);
                self.deps.shell.on_effect(&e);
            }
            Effect::ActivityDrawn { token, .. } => {
                self.deps.activities.activity_drawn(token);
                self.deps.shell.on_effect(&e);
            }
            Effect::SetInputFocus { display, window } => self.deps.input.set_input_focus(display, window),
            Effect::EmbeddedInput { client_token, display, host_window, window_type, flags, input_features, revoked } => {
                if revoked {
                    self.forget_embedded(client_token);
                }
                self.deps.input.embedded_input(EmbeddedInputEvent { client_token, display, host_window, window_type, flags, input_features, revoked });
            }
            Effect::ScheduleToastTimeout { window, delay_ms } => {
                self.deps.shell.on_effect(&e);
                if self.deps.auto_toast_timeout {
                    let me = self.me.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64));
                        if let Some(c) = me.upgrade() {
                            c.mutate(|wm| wm.toast_timeout(window));
                            c.flush();
                        }
                    });
                }
            }
            Effect::ScheduleClosingTimeout { token, delay_ms } => {
                if self.deps.auto_toast_timeout {
                    let me = self.me.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64));
                        if let Some(c) = me.upgrade() {
                            c.mutate(|wm| wm.closing_timeout(token));
                            c.flush();
                        }
                    });
                }
            }
            Effect::ScheduleStartingTimeout { token, delay_ms } => {
                if self.deps.auto_toast_timeout {
                    let me = self.me.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64));
                        if let Some(c) = me.upgrade() {
                            c.mutate(|wm| wm.starting_window_timeout(token));
                            c.flush();
                        }
                    });
                }
            }
            Effect::RotationChanged { watcher, rotation, .. } => {
                let b = lock(&self.reg).rotation_watchers.get(&watcher).map(|(b, _)| b.clone());
                if let Some(b) = b {
                    let _ = RotationWatcherProxy::new(b).on_rotation_changed(rotation);
                }
                self.deps.shell.on_effect(&e);
            }
            Effect::DisplayConfigChanged { display, ref config } => {
                let w = convert::configuration_full(config);
                let ls: Vec<SpIBinder> = lock(&self.reg).display_window_listeners.clone();
                for l in ls {
                    let _ = DisplayWindowListenerProxy::new(l).on_display_configuration_changed(display, &w);
                }
                self.deps.shell.on_effect(&e);
            }
            Effect::WindowAdded { .. }
            | Effect::WindowTitled { .. }
            | Effect::FocusChanged { .. }
            | Effect::RequestOrientation { .. }
            | Effect::SystemBarsRequest { .. }
            | Effect::ShowTransient { .. }
            | Effect::AbortTransient { .. }
            | Effect::ImeTargetChanged { .. }
            | Effect::SyncFinished { .. }
            | Effect::StartMovingTask { .. }
            | Effect::FinishMovingTask { .. }
            | Effect::StartingWindowAdded { .. }
            | Effect::StartingWindowTransferred { .. }
            | Effect::StartingWindowRemoved { .. } => self.deps.shell.on_effect(&e),

            // ----- IWindow callbacks (all oneway) -----
            Effect::ResizedCallback { window, frames, config, insets, report_draw, force_layout, display_id, sync_with_buffers, drag_resizing, sync_seq_id } => {
                let Some(b) = self.iwindow(window) else { return };
                let layout = WindowRelayoutResult {
                    frames: convert::frames(&frames),
                    merged_configuration: convert::merged_config(&config),
                    insets_state: convert::insets_state(&insets),
                    active_controls: Some(Default::default()),
                    sync_seq_id,
                    activity_window_info: None,
                };
                let r = WindowProxy::new(b).resized(&layout, report_draw, force_layout, display_id, sync_with_buffers, drag_resizing);
                self.check(window, r, dead);
            }
            Effect::InsetsControlChanged { window, insets, controls } => {
                let Some(b) = self.iwindow(window) else { return };
                let seq = lock(&self.reg).next_controls_seq(window);
                let arr = convert::controls_array(&controls, seq, &|l| self.leash_surface(l));
                let r = WindowProxy::new(b).insets_control_changed(&convert::insets_state(&insets), &arr);
                self.check(window, r, dead);
            }
            Effect::ShowInsets { window, types } => {
                let Some(b) = self.iwindow(window) else { return };
                let r = WindowProxy::new(b).show_insets(types as i32, None);
                self.check(window, r, dead);
            }
            Effect::HideInsets { window, types } => {
                let Some(b) = self.iwindow(window) else { return };
                let r = WindowProxy::new(b).hide_insets(types as i32, None);
                self.check(window, r, dead);
            }
            Effect::DispatchAppVisibility { window, visible, seq_id } => {
                let Some(b) = self.iwindow(window) else { return };
                let r = WindowProxy::new(b).dispatch_app_visibility(visible, seq_id);
                self.check(window, r, dead);
            }
            Effect::WindowMoved { window, x, y } => {
                let Some(b) = self.iwindow(window) else { return };
                let r = WindowProxy::new(b).moved(x, y);
                self.check(window, r, dead);
            }

            // ----- display manager -----
            Effect::DisplayEvent(d) => {
                let b = lock(&self.reg).display_cbs.get(&d.callback).map(|r| r.binder.clone());
                if let Some(b) = b {
                    if let Err(Status::Transport(DEAD_OBJECT)) = DisplayManagerCallbackProxy::new(b).on_display_event(d.display_id, d.event) {
                        dead.display_cbs.push(d.callback);
                    }
                }
            }
        }
    }

    /// A window is gone: drop its registry entries, input channel and death link.
    fn forget_window(&self, window: WindowId) {
        let (rec, tok) = {
            let mut r = lock(&self.reg);
            r.controls_seq.remove(&window);
            r.pending_tx.retain(|(w, _), _| *w != window);
            let tok: Vec<u64> = r.input_tokens.iter().filter(|(_, k)| **k == InputChannelKey::Window(window)).map(|(t, _)| *t).collect();
            for t in &tok {
                r.input_tokens.remove(t);
            }
            (r.windows.remove(&window), tok)
        };
        let had_input = !tok.is_empty();
        if let Some(rec) = rec {
            if let Some(c) = rec.cookie {
                let _ = rec.binder.unlink_to_death(c);
            }
        }
        if had_input {
            self.deps.input.unregister_input_channel(InputChannelKey::Window(window));
        }
    }

    pub(crate) fn forget_embedded(&self, client_token: u64) {
        let had = {
            let mut r = lock(&self.reg);
            r.input_tokens.retain(|_, k| *k != InputChannelKey::Embedded(client_token));
            r.embedded.remove(&client_token).is_some()
        };
        if had {
            self.deps.input.unregister_input_channel(InputChannelKey::Embedded(client_token));
        }
    }

    // ---- misc helpers used by the services --------------------------------------------------

    /// The `SurfaceControl` the executor created for a layer.
    pub(crate) fn layer_surface(&self, layer: LayerId) -> Option<SurfaceControl> {
        lock(&self.reg).layers.get(&layer).cloned()
    }

    pub(crate) fn controls_wire(&self, window: WindowId, controls: &[rbwm::InsetsControl]) -> rbabi_window::insets::InsetsSourceControlArray {
        if controls.is_empty() {
            return rbabi_window::insets::InsetsSourceControlArray::default();
        }
        let seq = lock(&self.reg).next_controls_seq(window);
        convert::controls_array(controls, seq, &|l| self.leash_surface(l))
    }

    /// Tells every session callback the animator duration scale changed.
    pub(crate) fn notify_animator_scale(&self, scale: f32) {
        let cbs: Vec<SpIBinder> = lock(&self.reg).sessions.values().map(|s| s.callback.clone()).collect();
        for c in cbs {
            let _ = WindowSessionCallbackProxy::new(c).on_animator_scale_changed(scale);
        }
    }

    /// `IWindow.closeSystemDialogs(reason)` to every window.
    pub(crate) fn close_system_dialogs(&self, reason: &str) {
        let ws: Vec<SpIBinder> = lock(&self.reg).windows.values().map(|w| w.binder.clone()).collect();
        for b in ws {
            let _ = WindowProxy::new(b).close_system_dialogs(reason);
        }
    }

    /// Sets one of the three animation scales (0 window, 1 transition, 2 animator duration);
    /// apps are told of an animator change through their session callbacks.
    pub(crate) fn set_animation_scale(&self, which: i32, scale: f32) {
        {
            let mut r = lock(&self.reg);
            match r.animation_scales.get_mut(which as usize) {
                Some(s) => *s = scale,
                None => return,
            }
        }
        if which == 2 {
            self.notify_animator_scale(scale);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn display_configuration_wire(&self, display: DisplayId) -> Option<Configuration> {
        self.read(|wm| wm.display_info(display).map(|_| convert::configuration_full(&wm.display_configuration(display))))
    }
}

/// Default `WindowRelayoutResult` of an error reply.
pub(crate) fn default_result() -> WindowRelayoutResult<rbabi_app::Configuration> {
    let mut r = WindowRelayoutResult::<rbabi_app::Configuration>::default();
    r.frames = WFrames::default();
    r.merged_configuration = convert::merged_config_default();
    r
}
