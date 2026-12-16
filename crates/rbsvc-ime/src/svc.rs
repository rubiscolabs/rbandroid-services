//! [`ImeSvc`]: the `rbime::ImeService` core behind a lock, with the outbox of effects drained and performed
//! *after* the lock is released (see `exec.rs` for what each effect does).
//!
//! ## Concurrency
//!
//! Every entry point goes through [`ImeSvc::with_core`]: lock the core, call it, move the effects it produced
//! to the outbox (still under the core lock, so the outbox order is the order of the core's state changes),
//! release the lock and drain. Exactly one thread drains at a time and performs the effects in order; a call
//! made by another thread waits until *its* effects were performed (so when a binder call returns, what it
//! caused has been sent). A call made re-entrantly from an effect (a local binder answering synchronously) only
//! enqueues: the draining loop performs its effects right after the current one. Lock order: core, then outbox
//! (never the reverse), then registry; no lock is held while an effect runs.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, Weak};
use std::thread::ThreadId;

use rbbinder::SpIBinder;
use rbime::*;

use crate::ids::{DefaultWindowTokens, IdTable};
use crate::traits::*;

/// Everything the service is wired to.
pub struct Hooks {
    pub scheduler: Arc<dyn Scheduler>,
    pub env: Arc<dyn WmEnv>,
    pub tokens: Arc<dyn WindowTokens>,
    pub perms: Arc<dyn PermissionChecker>,
    pub shell: Option<Arc<dyn ShellKeyboard>>,
    pub wm: Option<Arc<dyn WmBridge>>,
}

impl Hooks {
    /// Defaults: [`PermissiveEnv`], [`DefaultWindowTokens`], [`SystemOnly`] permissions, no shell, no window manager.
    pub fn new(scheduler: Arc<dyn Scheduler>) -> Hooks {
        Hooks {
            scheduler,
            env: Arc::new(PermissiveEnv),
            tokens: Arc::new(DefaultWindowTokens::new()),
            perms: Arc::new(SystemOnly),
            shell: None,
            wm: None,
        }
    }
}

/// `rbime::ImeEnv` over the hooks.
struct CoreEnv {
    env: Arc<dyn WmEnv>,
    sched: Arc<dyn Scheduler>,
}

impl ImeEnv for CoreEnv {
    fn now_ms(&self) -> u64 {
        self.sched.now_ms()
    }
    fn is_user_running(&self, user: UserId) -> bool {
        self.env.is_user_running(user)
    }
    fn user_exists(&self, user: UserId) -> bool {
        self.env.user_exists(user)
    }
    fn has_input_method_client_focus(&self, window: WindowToken, uid: i32, pid: i32, display: DisplayId) -> ImeClientFocus {
        self.env.has_input_method_client_focus(window, uid, pid, display)
    }
    fn should_restore_ime_visibility(&self, window: WindowToken) -> bool {
        self.env.should_restore_ime_visibility(window)
    }
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool {
        self.env.package_belongs_to_uid(package, uid)
    }
    fn display_ime_policy(&self, display: DisplayId) -> DisplayImePolicy {
        self.env.display_ime_policy(display)
    }
    fn top_focused_display(&self) -> DisplayId {
        self.env.top_focused_display()
    }
}

/// `ImeService` holds a `Box<dyn ImeEnv>` without a `Send` bound, which makes it `!Send`. Everything else in it is
/// plain data and the only `ImeEnv` ever put in it is [`CoreEnv`] (two `Arc<dyn ... + Send + Sync>`), which is `Send`.
/// (Change for rbime: `Box<dyn ImeEnv + Send>`; then this wrapper goes away.)
struct SendCore(ImeService);
// SAFETY: see above: the `!Send` part is the boxed env, and it is `CoreEnv`.
unsafe impl Send for SendCore {}

#[derive(Default)]
struct Outbox {
    queue: VecDeque<(u64, Effect)>,
    next_seq: u64,
    done_seq: u64,
    draining: Option<ThreadId>,
}

/// The binders the service holds on behalf of the core's ids.
pub(crate) struct Registry {
    pub clients: IdTable,
    pub client_death: HashMap<u64, u64>,
    /// The fallback `IRemoteInputConnection` of each client (client id -> connection id), released with the client.
    pub client_fallback: HashMap<u64, u64>,
    pub connections: IdTable,
    pub sessions: HashMap<SessionId, SpIBinder>,
    pub callbacks: HashMap<u64, SpIBinder>,
    pub next_callback: u64,
    pub back_callbacks: IdTable,
}

/// The input method manager service.
pub struct ImeSvc {
    core: Mutex<SendCore>,
    out: Mutex<Outbox>,
    cv: Condvar,
    pub(crate) reg: Mutex<Registry>,
    pub(crate) shell: RwLock<Option<Arc<dyn ShellKeyboard>>>,
    pub(crate) wm: RwLock<Option<Arc<dyn WmBridge>>>,
    pub(crate) scheduler: Arc<dyn Scheduler>,
    pub(crate) tokens: Arc<dyn WindowTokens>,
    pub(crate) perms: Arc<dyn PermissionChecker>,
    tick_armed: AtomicBool,
    /// A tick already fired and requests remain: poll at 100 ms instead of the full time-out.
    tick_fast: AtomicBool,
    ic_timeout_ms: u64,
    /// Tags of the trackers the core started (`ImeTracker.Token.tag`), by id.
    pub(crate) tracker_tags: Mutex<HashMap<TrackerToken, String>>,
    /// The `ImeTracker` events the core reported (bounded; diagnostics and tests).
    pub(crate) tracker_log: Mutex<VecDeque<(TrackerToken, TrackerEvent)>>,
    pub(crate) weak_self: Weak<ImeSvc>,
    pub(crate) tracker_service: Mutex<Option<SpIBinder>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ImeSvc {
    /// Builds the service around a fresh `ImeService`.
    pub fn new(cfg: ImeConfig, hooks: Hooks) -> Arc<ImeSvc> {
        let ic_timeout_ms = cfg.ic_request_timeout_ms;
        let env = CoreEnv { env: hooks.env.clone(), sched: hooks.scheduler.clone() };
        let core = ImeService::new(cfg, Box::new(env));
        Arc::new_cyclic(|w| ImeSvc {
            core: Mutex::new(SendCore(core)),
            out: Mutex::new(Outbox::default()),
            cv: Condvar::new(),
            reg: Mutex::new(Registry {
                clients: IdTable::new(),
                client_death: HashMap::new(),
                client_fallback: HashMap::new(),
                connections: IdTable::with_cap(256),
                sessions: HashMap::new(),
                callbacks: HashMap::new(),
                next_callback: 1,
                back_callbacks: IdTable::with_cap(64),
            }),
            shell: RwLock::new(hooks.shell),
            wm: RwLock::new(hooks.wm),
            scheduler: hooks.scheduler,
            tokens: hooks.tokens,
            perms: hooks.perms,
            tick_armed: AtomicBool::new(false),
            tick_fast: AtomicBool::new(false),
            ic_timeout_ms,
            tracker_tags: Mutex::new(HashMap::new()),
            tracker_log: Mutex::new(VecDeque::new()),
            weak_self: w.clone(),
            tracker_service: Mutex::new(None),
        })
    }

    /// Connects (or replaces) the shell keyboard.
    pub fn set_shell(&self, shell: Option<Arc<dyn ShellKeyboard>>) {
        *self.shell.write().unwrap_or_else(|e| e.into_inner()) = shell;
    }

    /// Connects (or replaces) the window manager bridge.
    pub fn set_wm_bridge(&self, wm: Option<Arc<dyn WmBridge>>) {
        *self.wm.write().unwrap_or_else(|e| e.into_inner()) = wm;
    }

    pub(crate) fn shell(&self) -> Option<Arc<dyn ShellKeyboard>> {
        self.shell.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn wm(&self) -> Option<Arc<dyn WmBridge>> {
        self.wm.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // ------------------------------------------------------------------ the call / drain machinery

    /// Calls the core, then performs the effects it produced (see the module comment).
    pub fn with_core<R>(&self, f: impl FnOnce(&mut ImeService) -> R) -> R {
        self.with_core_then(f, |_| {})
    }

    /// Like [`with_core`](Self::with_core); `then` also runs under the core lock, after `f` and before any effect
    /// is performed (it is how a result id is recorded before the answer to it can arrive).
    pub fn with_core_then<R>(&self, f: impl FnOnce(&mut ImeService) -> R, then: impl FnOnce(&R)) -> R {
        let (r, last_seq, pending) = {
            let mut g = lock(&self.core);
            let r = f(&mut g.0);
            then(&r);
            let effects = g.0.take_effects();
            let pending = g.0.pending_request_count();
            let mut ob = lock(&self.out);
            let mut last = 0;
            for e in effects {
                ob.next_seq += 1;
                last = ob.next_seq;
                ob.queue.push_back((last, e));
            }
            (r, last, pending)
        };
        if pending > 0 {
            let d = if self.tick_fast.load(Ordering::SeqCst) { 100 } else { self.ic_timeout_ms };
            self.arm_tick(d);
        }
        if last_seq != 0 {
            self.drain(last_seq);
        }
        r
    }

    /// Read-only look at the core (no effects).
    pub fn read_core<R>(&self, f: impl FnOnce(&ImeService) -> R) -> R {
        f(&lock(&self.core).0)
    }

    fn drain(&self, my_seq: u64) {
        let me = std::thread::current().id();
        let mut ob = lock(&self.out);
        loop {
            match ob.draining {
                None => {
                    ob.draining = Some(me);
                    break;
                }
                Some(t) if t == me => return, // re-entrant: the loop below will get to it
                Some(_) => {
                    if ob.done_seq >= my_seq {
                        return;
                    }
                    ob = self.cv.wait(ob).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
        while let Some((seq, eff)) = ob.queue.pop_front() {
            drop(ob);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.perform(eff)));
            if r.is_err() {
                eprintln!("rbsvc-ime: an effect panicked (dropped)");
            }
            ob = lock(&self.out);
            ob.done_seq = seq;
            self.cv.notify_all();
        }
        ob.draining = None;
        self.cv.notify_all();
    }

    fn arm_tick(&self, delay_ms: u64) {
        if self.tick_armed.swap(true, Ordering::SeqCst) {
            return;
        }
        let w = self.weak_self.clone();
        self.scheduler.schedule(
            delay_ms,
            Box::new(move || {
                if let Some(s) = w.upgrade() {
                    s.tick_armed.store(false, Ordering::SeqCst);
                    s.tick();
                }
            }),
        );
    }

    /// Fails the editor requests that waited more than 2 s (`rbime` `tick()`); the scheduler calls it, and it
    /// re-arms itself (every 100 ms) while requests remain. Returns how many timed out.
    pub fn tick(&self) -> usize {
        self.tick_fast.store(true, Ordering::SeqCst);
        let n = self.with_core(|c| c.tick());
        if self.read_core(|c| c.pending_request_count()) == 0 {
            self.tick_fast.store(false, Ordering::SeqCst);
        }
        n
    }

    // ------------------------------------------------------------------ from the window manager (rbwm)

    /// `ImeRequestedChangedListener`: the IME control target's requested visibility changed.
    pub fn ime_requested_changed(&self, window: Option<WindowToken>, visible: bool, tracker: Option<u64>) -> bool {
        self.with_core(|c| c.ime_requested_changed(window, visible, tracker.map(TrackerToken)))
    }

    /// The focused window left the IME client windows with nothing taking over.
    pub fn window_focus_lost(&self, window: WindowToken) {
        self.with_core(|c| c.window_focus_lost(window));
    }

    /// A window was destroyed.
    pub fn window_removed(&self, window: WindowToken) {
        self.with_core(|c| c.window_removed(window));
        self.tokens.forget(window);
    }

    pub fn on_ime_input_target_visibility_changed(&self, window: WindowToken, visible_and_not_removed: bool) {
        self.with_core(|c| c.on_ime_input_target_visibility_changed(window, visible_and_not_removed));
    }

    pub fn set_has_visible_ime_layering_overlay(&self, has_overlay: bool) {
        self.with_core(|c| c.set_has_visible_ime_layering_overlay(has_overlay));
    }

    /// `InputMethodManagerInternal.hideInputMethod`.
    pub fn hide_input_method(&self, reason: ShowHideReason, display: DisplayId) {
        self.with_core(|c| c.hide_input_method(reason, display));
    }

    /// Screen on / off.
    pub fn set_interactive(&self, interactive: bool) {
        self.with_core(|c| c.set_interactive(interactive));
    }

    pub fn switch_user(&self, user: UserId) {
        self.with_core(|c| c.switch_user(user));
    }

    pub fn set_a11y_soft_keyboard_hidden(&self, hidden: bool) {
        self.with_core(|c| c.set_a11y_soft_keyboard_hidden(hidden));
    }

    /// `InputMethodManagerInternal.switchToInputMethod`.
    pub fn switch_to_input_method(&self, ime_id: &str, subtype_index: i32, user: UserId) -> bool {
        self.with_core(|c| c.switch_to_input_method(ime_id, subtype_index, user))
    }

    pub fn set_input_method_enabled(&self, ime_id: &str, enabled: bool, user: UserId) -> bool {
        self.with_core(|c| c.set_input_method_enabled(ime_id, enabled, user))
    }

    /// Selects an IME (settings / shell).
    pub fn set_input_method(&self, user: UserId, id: &str, subtype: Option<&InputMethodSubtype>) -> Result<(), ImeError> {
        self.with_core(|c| c.set_input_method(user, id, subtype))
    }

    /// `systemReady`.
    pub fn system_ready(&self) {
        self.with_core(|c| c.system_ready());
    }

    // ------------------------------------------------------------------ from the shell keyboard (`ime_*`)

    /// The keyboard process connected for the binding `token` (answer to `ShellKeyboard::bind`).
    pub fn ime_connected(&self, token: ImeToken) -> bool {
        self.with_core(|c| c.ime_connected(token))
    }
    pub fn ime_disconnected(&self, token: ImeToken) -> bool {
        self.with_core(|c| c.ime_disconnected(token))
    }
    pub fn ime_binding_died(&self, token: ImeToken) -> bool {
        self.with_core(|c| c.ime_binding_died(token))
    }
    /// The keyboard window is on screen, `height_px` tall (drives the IME inset).
    pub fn ime_window_visible(&self, token: ImeToken, height_px: i32) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_window_visible(token, height_px))
    }
    pub fn ime_window_hidden(&self, token: ImeToken) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_window_hidden(token))
    }
    pub fn ime_set_window_status(&self, token: ImeToken, vis: i32, back_disposition: i32) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_set_window_status(token, vis, back_disposition))
    }
    pub fn ime_report_start_input(&self, token: ImeToken, input: InputToken) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_report_start_input(token, input))
    }
    pub fn ime_report_fullscreen_mode(&self, token: ImeToken, fullscreen: bool) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_report_fullscreen_mode(token, fullscreen))
    }
    pub fn ime_show_my_soft_input(&self, token: ImeToken) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_show_my_soft_input(token, None))
    }
    pub fn ime_hide_my_soft_input(&self, token: ImeToken) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_hide_my_soft_input(token, None))
    }
    pub fn ime_set_input_method(&self, token: ImeToken, id: &str, subtype: Option<&InputMethodSubtype>) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_set_input_method(token, id, subtype))
    }
    pub fn ime_switch_to_next_input_method(&self, token: ImeToken, only_current_ime: bool) -> Result<bool, ImeError> {
        self.with_core(|c| c.ime_switch_to_next_input_method(token, only_current_ime))
    }
    pub fn ime_switch_to_previous_input_method(&self, token: ImeToken) -> Result<bool, ImeError> {
        self.with_core(|c| c.ime_switch_to_previous_input_method(token))
    }
    pub fn ime_should_offer_switching_to_next_input_method(&self, token: ImeToken) -> Result<bool, ImeError> {
        self.with_core(|c| c.ime_should_offer_switching_to_next_input_method(token))
    }
    pub fn ime_switch_button_click(&self, token: ImeToken, display: DisplayId) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_switch_button_click(token, display))
    }
    pub fn ime_notify_user_action(&self, token: ImeToken) -> Result<(), ImeError> {
        self.with_core(|c| c.ime_notify_user_action(token))
    }

    /// One editor operation (`IRemoteInputConnection` call) of the input `input`; `Some(request)` for calls that
    /// answer (the answer comes through `ShellKeyboard::input_connection_result`).
    pub fn ime_call_input_connection(&self, input: InputToken, call: IcCall) -> Result<Option<RequestId>, ImeError> {
        self.with_core(|c| c.ime_call_input_connection(input, call))
    }

    /// As [`ime_call_input_connection`](Self::ime_call_input_connection), with `on_request` run under the core lock
    /// before the answer can possibly be delivered (record the request id there).
    pub fn ime_call_input_connection_with(
        &self,
        input: InputToken,
        call: IcCall,
        on_request: impl FnOnce(&Result<Option<RequestId>, ImeError>),
    ) -> Result<Option<RequestId>, ImeError> {
        self.with_core_then(|c| c.ime_call_input_connection(input, call), on_request)
    }

    // ------------------------------------------------------------------ misc

    /// Sends the app's `imeBackCallbackReceiver` (`ResultReceiver`) `send(code, null)`: what the IME does when
    /// back is pressed with the keyboard visible (`ImeBackAnimationController`'s result codes).
    pub fn send_ime_back_result(&self, ime_back_callback: u64, code: i32) -> bool {
        let b = lock(&self.reg).back_callbacks.get(ime_back_callback);
        match b {
            Some(b) => crate::future::send_result(&b, code, None).is_ok(),
            None => false,
        }
    }

    /// Registers a client `ImeTracker.Token` so its `tag` is echoed in `setImeVisibility`.
    pub fn register_tracker(&self, id: u64, tag: &str) -> TrackerToken {
        lock(&self.tracker_tags).insert(TrackerToken(id), tag.to_string());
        TrackerToken(id)
    }

    /// The `ImeTracker` events the core reported so far (oldest first, bounded to the last 256).
    pub fn tracker_events(&self) -> Vec<(TrackerToken, TrackerEvent)> {
        lock(&self.tracker_log).iter().cloned().collect()
    }

    pub(crate) fn registry(&self) -> MutexGuard<'_, Registry> {
        lock(&self.reg)
    }
}
