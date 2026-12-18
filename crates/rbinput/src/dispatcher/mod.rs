//! The input dispatcher core: routes raw key/motion events from the shell to the right window's
//! input channel and tracks the app's `Finished` replies (services/inputflinger/dispatcher/
//! InputDispatcher.cpp, Android 16 QPR2).
//!
//! Functional core: no threads, no clock of its own, no sleeping. Every public method takes the
//! current time (`now`, nanoseconds, `CLOCK_MONOTONIC` domain) or is followed by `tick(now)`.
//! The outside world is reached through
//!
//! * `Connection` (publishing to / receiving from one input channel; real socket or fake),
//! * `Policy` (the synchronous decisions the C++ `InputDispatcherPolicyInterface` returns),
//! * `Effect`s (everything the C++ policy is merely *told*): collected in a queue, drained with
//!   `take_effects()`.
//!
//! Typical host loop: feed `notify_*` / `set_input_windows` / `set_focused_window` /
//! `add_connection`, call `poll_connection(token)` when a channel fd is readable (or
//! `finished(..)` with your own parsing), call `tick(now)`, drain effects, sleep until
//! `next_wakeup()`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use crate::conn::Connection;
use crate::consts::*;
use crate::event::*;
use crate::window::*;

pub mod anr;
mod cycle;
pub mod entry;
pub mod focus;
mod inject;
pub mod input_state;
mod route;
pub mod touch;
pub mod windows;

pub use crate::transport::Token;
pub use entry::{
    DispatchMode, InjectionId, InterceptKeyResult, PointerCaptureMode, PointerCaptureRequest, PointerIds,
};
pub use focus::{FocusRequest, Focusability};
pub use inject::{InjectEvent, InjectionResult, InjectionSync};

use anr::AnrTracker;
use entry::*;
use focus::FocusResolver;
use input_state::*;
use touch::TouchState;
use windows::WindowStore;

/// `InputDispatcherConfiguration` (+ the monitor ANR timeout).
#[derive(Clone, Debug)]
pub struct Config {
    /// delay before the first synthesized key repeat (`keyRepeatTimeout`, 500 ms)
    pub key_repeat_timeout: Nsecs,
    /// delay between repeats (`keyRepeatDelay`, 50 ms)
    pub key_repeat_delay: Nsecs,
    pub key_repeat_enabled: bool,
    /// ANR timeout of focus monitors (`mMonitorDispatchingTimeout`)
    pub monitor_dispatching_timeout: Nsecs,
    /// minimum gap between `PokeUserActivity` effects of one type (`DEFAULT_USER_ACTIVITY_POKE_INTERVAL`)
    pub min_time_between_user_activity_pokes: Nsecs,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            key_repeat_timeout: DEFAULT_KEY_REPEAT_TIMEOUT_NS,
            key_repeat_delay: DEFAULT_KEY_REPEAT_DELAY_NS,
            key_repeat_enabled: true,
            monitor_dispatching_timeout: DEFAULT_INPUT_DISPATCHING_TIMEOUT_NS,
            min_time_between_user_activity_pokes: 100 * 1_000_000,
        }
    }
}

/// Decision of `Policy::intercept_key_before_dispatching`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterceptDecision {
    /// do not deliver to the app (the shell consumed the key)
    Skip,
    /// deliver
    Continue,
    /// ask again after this many nanoseconds
    TryAgainLater(Nsecs),
}

/// The synchronous parts of `InputDispatcherPolicyInterface`. Every method has the default the
/// stock policy gives when nothing special is configured.
pub trait Policy {
    /// `interceptKeyBeforeQueueing`: may edit the policy flags. The shell's global shortcuts and
    /// "wake on key" decisions live here. Default: pass to user.
    fn intercept_key_before_queueing(&mut self, _event: &KeyEvent, policy_flags: &mut u32) {
        *policy_flags |= POLICY_FLAG_PASS_TO_USER;
    }
    /// `interceptMotionBeforeQueueing`. Default: pass to user.
    fn intercept_motion_before_queueing(&mut self, _display: DisplayId, _source: u32, _action: i32, _when: Nsecs, policy_flags: &mut u32) {
        *policy_flags |= POLICY_FLAG_PASS_TO_USER;
    }
    /// `interceptKeyBeforeDispatching` (with the focused window's token, if any).
    fn intercept_key_before_dispatching(&mut self, _focused: Option<Token>, _event: &KeyEvent, _policy_flags: u32) -> InterceptDecision {
        InterceptDecision::Continue
    }
    /// `dispatchUnhandledKey`: the app did not handle `event`; return a fallback key to deliver
    /// instead (e.g. BACK -> nothing, media keys...). Default: none.
    fn dispatch_unhandled_key(&mut self, _token: Token, _event: &KeyEvent, _policy_flags: u32) -> Option<KeyEvent> {
        None
    }
    /// `isStaleEvent`: default 10 s.
    fn is_stale_event(&self, now: Nsecs, event_time: Nsecs) -> bool {
        now - event_time >= STALE_EVENT_TIMEOUT_NS
    }
    /// `getKeyWaitingForEventsTimeout`: default 500 ms.
    fn key_waiting_for_events_timeout(&self) -> Nsecs {
        KEY_WAITING_FOR_EVENTS_TIMEOUT_NS
    }
}

/// The stock policy.
#[derive(Default)]
pub struct DefaultPolicy;
impl Policy for DefaultPolicy {}

/// `PowerManager.USER_ACTIVITY_EVENT_*`
pub const USER_ACTIVITY_EVENT_OTHER: i32 = 0;
pub const USER_ACTIVITY_EVENT_BUTTON: i32 = 1;
pub const USER_ACTIVITY_EVENT_TOUCH: i32 = 2;

/// Everything the dispatcher tells the outside world (the "notify" half of
/// `InputDispatcherPolicyInterface`, plus injection completion).
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `notifyWindowUnresponsive`: **this is the ANR**. A window's connection did not answer
    /// within its timeout. `pid` is the window owner (or monitor) pid.
    WindowUnresponsive { token: Token, pid: Option<i32>, reason: String },
    /// `notifyWindowResponsive`: the earlier ANR is over (the app caught up).
    WindowResponsive { token: Token, pid: Option<i32> },
    /// `notifyNoFocusedWindowAnr`: a focused application never got a focused window while keys
    /// were waiting.
    NoFocusedWindowAnr { application: ApplicationInfo },
    /// `notifyInputChannelBroken`: the channel failed unrecoverably.
    InputChannelBroken { token: Token },
    /// `notifyFocusChanged` (only for the focused display)
    FocusChanged { old: Option<Token>, new: Option<Token> },
    /// `notifyFocusedDisplayChanged`
    FocusedDisplayChanged { display: DisplayId },
    /// `pokeUserActivity` (rate limited)
    PokeUserActivity { event_time: Nsecs, event_type: i32, display: DisplayId },
    /// `onPointerDownOutsideFocus`: a touch went down in a non-focused window (the WM moves focus)
    PointerDownOutsideFocus { token: Token },
    /// `setPointerCapture`: change the capture state at the input source; acknowledge with
    /// `notify_pointer_capture_changed`.
    SetPointerCapture { request: PointerCaptureRequest },
    /// `notifyDeviceInteraction`
    DeviceInteraction { device_id: DeviceId, timestamp: Nsecs, uids: BTreeSet<i32> },
    /// Result of an `inject` call that was not answered synchronously.
    InjectionResult { id: InjectionId, result: InjectionResult },
}

/// Why a call was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    /// `validateMotionEvent` / `validateKeyEvent` failure
    InvalidEvent(String),
    /// a window update that violates the `setInputWindowsLocked` preconditions
    InvalidWindow(String),
    /// no such connection / token
    BadValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionStatus {
    Normal,
    /// unrecoverable channel error (`BROKEN`)
    Broken,
    /// unregistered (`ZOMBIE`)
    Zombie,
}

pub(crate) struct Conn<C> {
    conn: C,
    status: ConnectionStatus,
    is_focus_monitor: bool,
    monitor_pid: Option<i32>,
    monitor_display: Option<DisplayId>,
    input_state: InputState,
    responsive: bool,
    outbound: VecDeque<DispatchEntry>,
    wait: VecDeque<DispatchEntry>,
}

#[derive(Default)]
pub(crate) struct KeyRepeatState {
    last_key: Option<KeyEntry>,
    next_repeat_time: Nsecs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropReason {
    NotDropped,
    Policy,
    Disabled,
    Stale,
    NoPointerCapture,
}

pub struct Dispatcher<C: Connection> {
    pub(crate) config: Config,
    pub(crate) policy: Box<dyn Policy>,
    pub(crate) now: Nsecs,
    pub(crate) ids: IdGen,
    pub(crate) next_seq: u32,
    pub(crate) connections: BTreeMap<Token, Conn<C>>,
    pub(crate) windows: WindowStore,
    pub(crate) focus: FocusResolver,
    pub(crate) focused_display: DisplayId,
    pub(crate) focused_apps: BTreeMap<DisplayId, ApplicationInfo>,
    pub(crate) inbound: VecDeque<EventEntry>,
    pub(crate) pending: Option<EventEntry>,
    pub(crate) touch_states: BTreeMap<DisplayId, TouchState>,
    pub(crate) anr: AnrTracker,
    pub(crate) no_focused_timeout: Option<Nsecs>,
    pub(crate) awaited_app: Option<ApplicationInfo>,
    pub(crate) awaited_display: DisplayId,
    pub(crate) key_waiting_timeout: Option<Nsecs>,
    pub(crate) key_repeat: KeyRepeatState,
    pub(crate) dispatch_enabled: bool,
    pub(crate) dispatch_frozen: bool,
    pub(crate) injections: BTreeMap<InjectionId, inject::InjectionState>,
    pub(crate) next_injection: InjectionId,
    pub(crate) pointer_capture_request: PointerCaptureRequest,
    pub(crate) window_with_pointer_capture: Option<Token>,
    pub(crate) pointer_capture_ineligible: Vec<DisplayId>,
    pub(crate) touch_mode_per_display: BTreeMap<DisplayId, bool>,
    pub(crate) interaction_tokens: BTreeMap<DisplayId, BTreeSet<Token>>,
    pub(crate) last_user_activity: BTreeMap<i32, Nsecs>,
    pub(crate) input_devices: Vec<crate::devices::DeviceInfo>,
    pub(crate) effects: Vec<Effect>,
}

impl<C: Connection> Dispatcher<C> {
    pub fn new(config: Config) -> Dispatcher<C> {
        Dispatcher::with_policy(config, Box::new(DefaultPolicy))
    }

    pub fn with_policy(config: Config, policy: Box<dyn Policy>) -> Dispatcher<C> {
        Dispatcher {
            config,
            policy,
            now: 0,
            ids: IdGen::new(),
            next_seq: 0,
            connections: BTreeMap::new(),
            windows: WindowStore::default(),
            focus: FocusResolver::default(),
            focused_display: DEFAULT_DISPLAY_ID,
            focused_apps: BTreeMap::new(),
            inbound: VecDeque::new(),
            pending: None,
            touch_states: BTreeMap::new(),
            anr: AnrTracker::default(),
            no_focused_timeout: None,
            awaited_app: None,
            awaited_display: INVALID_DISPLAY_ID,
            key_waiting_timeout: None,
            key_repeat: KeyRepeatState::default(),
            dispatch_enabled: true,
            dispatch_frozen: false,
            injections: BTreeMap::new(),
            next_injection: 1,
            pointer_capture_request: PointerCaptureRequest::none(),
            window_with_pointer_capture: None,
            pointer_capture_ineligible: Vec::new(),
            touch_mode_per_display: BTreeMap::new(),
            interaction_tokens: BTreeMap::new(),
            last_user_activity: BTreeMap::new(),
            input_devices: Vec::new(),
            effects: Vec::new(),
        }
    }

    // ------------------------------------------------------------------ effects / inspection

    /// Drain the queued effects, oldest first.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub(crate) fn push_effect(&mut self, e: Effect) {
        self.effects.push(e);
    }

    pub fn focused_window_token(&self, display: DisplayId) -> Option<Token> {
        self.focus.focused_window_token(display)
    }
    pub fn focused_display(&self) -> DisplayId {
        self.focused_display
    }
    pub fn connection_status(&self, token: Token) -> Option<ConnectionStatus> {
        self.connections.get(&token).map(|c| c.status)
    }
    pub fn is_responsive(&self, token: Token) -> Option<bool> {
        self.connections.get(&token).map(|c| c.responsive)
    }
    /// (outbound queue length, wait queue length) of a connection.
    pub fn queue_lengths(&self, token: Token) -> Option<(usize, usize)> {
        self.connections.get(&token).map(|c| (c.outbound.len(), c.wait.len()))
    }
    /// Number of open (published, not yet closed) motion streams on a connection.
    pub fn open_motion_streams(&self, token: Token) -> Option<usize> {
        self.connections.get(&token).map(|c| c.input_state.motion_stream_count())
    }
    pub fn open_keys(&self, token: Token) -> Option<usize> {
        self.connections.get(&token).map(|c| c.input_state.key_count())
    }
    pub fn inbound_len(&self) -> usize {
        self.inbound.len() + self.pending.is_some() as usize
    }
    pub fn is_idle(&self) -> bool {
        self.inbound.is_empty()
            && self.pending.is_none()
            && self.connections.values().all(|c| c.outbound.is_empty() && c.wait.is_empty())
    }
    /// Touched windows (by id) of a display, for diagnostics and tests.
    pub fn touched_window_ids(&self, display: DisplayId) -> Vec<i32> {
        self.touch_states.get(&display).map(|s| s.windows.iter().map(|w| w.window_id).collect()).unwrap_or_default()
    }
    pub fn window_infos(&self, display: DisplayId) -> Vec<Rc<WindowInfo>> {
        self.windows.windows_for_display(display).to_vec()
    }
    pub fn pointer_capture_request(&self) -> PointerCaptureRequest {
        self.pointer_capture_request
    }
    pub fn window_with_pointer_capture(&self) -> Option<Token> {
        self.window_with_pointer_capture
    }
    pub fn touch_mode(&self, display: DisplayId) -> Option<bool> {
        self.touch_mode_per_display.get(&display).copied()
    }

    pub(crate) fn next_seq(&mut self) -> u32 {
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        self.next_seq
    }

    // ------------------------------------------------------------------ connections

    /// Register the server end of an input channel (`createInputChannel`'s registration half).
    /// The window that uses it is described by `set_input_windows` (same token).
    pub fn add_connection(&mut self, token: Token, conn: C) {
        self.connections.insert(token, Conn::new(conn, false, None, None));
    }

    /// `createFocusInputMonitor`: a gesture/focus monitor on `display`; receives events of the
    /// focused window (keys and non-pointer motions) and ... see `docs/core/rbinput.md`.
    pub fn add_focus_monitor(&mut self, display: DisplayId, token: Token, conn: C, pid: i32) -> Result<(), InputError> {
        if display < DEFAULT_DISPLAY_ID {
            return Err(InputError::BadValue);
        }
        self.connections.insert(token, Conn::new(conn, true, Some(pid), Some(display)));
        Ok(())
    }

    /// `removeInputChannel` (explicit unregistration): drops queues, forgets the connection.
    pub fn remove_input_channel(&mut self, token: Token) -> Result<(), InputError> {
        if !self.connections.contains_key(&token) {
            return Err(InputError::BadValue);
        }
        self.remove_connection(token, false);
        Ok(())
    }

    /// A channel hung up / errored (`POLLHUP`/`POLLERR`): `handleReceiveCallback`'s else branch.
    pub fn connection_hangup(&mut self, now: Nsecs, token: Token) {
        self.now = now;
        let Some(c) = self.connections.get(&token) else { return };
        let still_has_window = self.windows.find_window_by_token(token, None).is_some();
        let notify = !c.is_focus_monitor && still_has_window;
        self.remove_connection(token, notify);
    }

    /// Read and process every pending consumer response of `token` (`handleReceiveCallback`).
    pub fn poll_connection(&mut self, now: Nsecs, token: Token) {
        self.now = now;
        let status = loop {
            let Some(c) = self.connections.get_mut(&token) else { return };
            match c.conn.receive() {
                Ok(msg) => {
                    use crate::transport::MessageBody;
                    if let MessageBody::Finished(f) = msg.body {
                        self.finish_dispatch_cycle(token, msg.seq, f.handled, f.consume_time);
                    }
                    // Timeline messages carry frame timing for latency statistics: ignored.
                }
                Err(e) => break e,
            }
        };
        if status == crate::transport::Status::WouldBlock {
            return; // drained
        }
        // The channel failed or the consumer closed it: remove it (monitors silently when closed).
        let Some(c) = self.connections.get(&token) else { return };
        let notify = status != crate::transport::Status::DeadObject || !c.is_focus_monitor;
        self.remove_connection(token, notify);
    }

    /// Deliver a `Finished` reply that the host parsed itself (`finishDispatchCycleLocked`).
    pub fn finished(&mut self, now: Nsecs, token: Token, seq: u32, handled: bool, consume_time: Nsecs) {
        self.now = now;
        self.finish_dispatch_cycle(token, seq, handled, consume_time);
    }

    // ------------------------------------------------------------------ configuration

    pub fn set_input_dispatch_mode(&mut self, now: Nsecs, enabled: bool, frozen: bool) {
        self.now = now;
        if self.dispatch_enabled != enabled || self.dispatch_frozen != frozen {
            if self.dispatch_frozen && !frozen {
                self.reset_no_focused_window_timeout();
            }
            if self.dispatch_enabled && !enabled {
                self.reset_and_drop_everything("dispatcher is being disabled");
            }
            self.dispatch_enabled = enabled;
            self.dispatch_frozen = frozen;
        }
    }

    pub fn set_key_repeat_configuration(&mut self, timeout: Nsecs, delay: Nsecs, enabled: bool) {
        self.config.key_repeat_timeout = timeout;
        self.config.key_repeat_delay = delay;
        self.config.key_repeat_enabled = enabled;
    }

    pub fn set_maximum_obscuring_opacity_for_touch(&mut self, opacity: f32) {
        assert!((0.0..=1.0).contains(&opacity), "opacity must be in [0, 1]");
        self.windows.max_obscuring_opacity_for_touch = opacity;
    }

    pub fn set_min_time_between_user_activity_pokes(&mut self, ns: Nsecs) {
        assert!(ns >= 0);
        self.config.min_time_between_user_activity_pokes = ns;
    }

    /// `notifyInputDevicesChanged`: resets key repeat (a keyboard may have gone away).
    pub fn notify_input_devices_changed(&mut self, devices: Vec<crate::devices::DeviceInfo>) {
        self.reset_key_repeat();
        self.input_devices = devices;
    }

    // ------------------------------------------------------------------ windows and focus

    /// `setInputWindows` for one display: replaces the display's window list (front to back).
    /// Windows without a registered connection that could receive input are ignored until the
    /// connection exists (the WM calls this again). Cancels gestures of windows that vanished,
    /// re-resolves focus.
    pub fn set_input_windows(&mut self, now: Nsecs, display: DisplayId, new_windows: Vec<WindowInfo>) -> Result<(), InputError> {
        self.now = now;
        self.set_input_windows_inner(display, new_windows)
    }

    /// `onWindowInfosChanged` shape: the whole world at once. Displays missing from `by_display`
    /// but known so far get an empty list.
    pub fn set_all_input_windows(
        &mut self,
        now: Nsecs,
        display_infos: Vec<DisplayInfo>,
        windows: Vec<WindowInfo>,
    ) -> Result<(), InputError> {
        self.now = now;
        let mut ids = BTreeSet::new();
        for w in &windows {
            if !ids.insert(w.id) {
                return Err(InputError::InvalidWindow(format!("duplicate entry for window id {}", w.id)));
            }
        }
        let mut per_display: BTreeMap<DisplayId, Vec<WindowInfo>> = BTreeMap::new();
        for w in windows {
            per_display.entry(w.display_id).or_default().push(w);
        }
        for d in self.windows.display_ids() {
            per_display.entry(d).or_default();
        }
        self.windows.set_display_infos(display_infos);
        for (d, ws) in per_display {
            self.set_input_windows_inner(d, ws)?;
        }
        Ok(())
    }

    pub fn set_display_info(&mut self, info: DisplayInfo) {
        self.windows.set_display_info(info);
    }

    /// `displayRemoved`
    pub fn display_removed(&mut self, now: Nsecs, display: DisplayId) {
        self.now = now;
        let _ = self.set_input_windows_inner(display, Vec::new());
        self.set_focused_application_inner(display, None);
        self.focus.display_removed(display);
        self.pointer_capture_ineligible.retain(|d| *d != display);
        self.touch_mode_per_display.remove(&display);
        self.interaction_tokens.remove(&display);
    }

    pub fn set_focused_application(&mut self, display: DisplayId, app: Option<ApplicationInfo>) {
        self.set_focused_application_inner(display, app);
    }

    pub(crate) fn set_focused_application_inner(&mut self, display: DisplayId, app: Option<ApplicationInfo>) {
        let old = self.focused_apps.get(&display);
        if old == app.as_ref() {
            return;
        }
        match app {
            Some(a) => {
                self.focused_apps.insert(display, a);
            }
            None => {
                self.focused_apps.remove(&display);
            }
        }
        // whatever the old focused app was, stop waiting on it
        self.reset_no_focused_window_timeout();
    }

    /// `setFocusedDisplay`
    pub fn set_focused_display(&mut self, now: Nsecs, display: DisplayId) {
        self.now = now;
        if self.focused_display == display {
            return;
        }
        let old_token = self.focus.focused_window_token(self.focused_display);
        if let Some(t) = old_token {
            if let Some(w) = self.windows.find_window_by_token(t, Some(self.focused_display)) {
                let mut o = CancelationOptions::new(
                    CancelMode::NonPointerEvents,
                    "The display which contains this window no longer has focus.",
                );
                o.window_id = Some(w.id);
                o.display_id = Some(INVALID_DISPLAY_ID);
                self.synthesize_cancelation_events_for_window(&o, None);
            }
        }
        self.focused_display = display;
        self.push_effect(Effect::FocusedDisplayChanged { display });
        self.disable_pointer_capture_forced();
        let new_token = self.focus.focused_window_token(display);
        self.push_effect(Effect::FocusChanged { old: old_token, new: new_token });
    }

    /// `setFocusedWindow` (the WM's focus request).
    pub fn set_focused_window(&mut self, now: Nsecs, request: FocusRequest) {
        self.now = now;
        let windows: Vec<Rc<WindowInfo>> = self.windows.windows_for_display(request.display_id).to_vec();
        if let Some(changes) = self.focus.set_focused_window(request, &windows) {
            self.on_focus_changed(changes, None);
        }
    }

    /// `setInTouchMode`: returns whether the mode changed. Without `has_permission` the caller must
    /// own the focused window or a recently interacted window.
    pub fn set_in_touch_mode(&mut self, now: Nsecs, in_touch_mode: bool, pid: i32, uid: i32, has_permission: bool, display: DisplayId) -> bool {
        self.now = now;
        if self.touch_mode_per_display.get(&display) == Some(&in_touch_mode) {
            return false;
        }
        if !has_permission && !self.focused_window_is_owned_by(pid, uid) && !self.recent_windows_are_owned_by(display, pid, uid) {
            return false;
        }
        self.touch_mode_per_display.insert(display, in_touch_mode);
        let id = self.ids.next_id();
        self.enqueue_inbound(EventEntry::TouchModeChanged(TouchModeEntry { id, event_time: now, in_touch_mode, display_id: display }));
        true
    }

    fn focused_window_is_owned_by(&self, pid: i32, uid: i32) -> bool {
        let Some(t) = self.focus.focused_window_token(self.focused_display) else { return false };
        self.windows.find_window_by_token(t, None).is_some_and(|w| w.owner_pid == pid && w.owner_uid == uid)
    }

    fn recent_windows_are_owned_by(&self, display: DisplayId, pid: i32, uid: i32) -> bool {
        let Some(tokens) = self.interaction_tokens.get(&display) else { return false };
        tokens
            .iter()
            .any(|t| self.windows.find_window_by_token(*t, None).is_some_and(|w| w.owner_pid == pid && w.owner_uid == uid))
    }

    /// `isPointerInWindow`
    pub fn is_pointer_in_window(&self, token: Token, display: DisplayId, device: DeviceId, pointer_id: i32) -> bool {
        self.touch_states.get(&display).is_some_and(|s| {
            s.windows.iter().any(|w| {
                w.token == Some(token) && (w.has_touching_pointer(device, pointer_id) || w.has_hovering_pointer(device, pointer_id))
            })
        })
    }

    // ------------------------------------------------------------------ pointer capture

    /// `requestPointerCapture`: ignored unless `token` is the focused window of the focused display.
    pub fn request_pointer_capture(&mut self, now: Nsecs, token: Token, mode: PointerCaptureMode) {
        self.now = now;
        if self.focus.focused_window_token(self.focused_display) != Some(token) {
            return; // window does not have focus
        }
        if mode == self.pointer_capture_request.mode {
            return; // already in that mode
        }
        if mode != PointerCaptureMode::Uncaptured && self.pointer_capture_ineligible.contains(&self.focused_display) {
            return; // display not eligible
        }
        self.set_pointer_capture(mode, if mode != PointerCaptureMode::Uncaptured { Some(token) } else { None });
    }

    /// The input source took the capture away from the window (`disablePointerCaptureForcedLocked` for a reason the dispatcher cannot see
    /// itself: the user's desktop moved the keyboard focus out of the window). Same as a focus change: the request is cancelled and the
    /// window is told (`onPointerCaptureChange(false)`).
    pub fn force_release_pointer_capture(&mut self, now: Nsecs) {
        self.now = now;
        self.disable_pointer_capture_forced();
    }

    pub fn set_display_eligibility_for_pointer_capture(&mut self, display: DisplayId, eligible: bool) {
        self.pointer_capture_ineligible.retain(|d| *d != display);
        if !eligible {
            self.pointer_capture_ineligible.push(display);
        }
    }

    pub(crate) fn set_pointer_capture(&mut self, mode: PointerCaptureMode, window: Option<Token>) {
        self.pointer_capture_request.mode = mode;
        self.pointer_capture_request.window = window;
        self.pointer_capture_request.seq += 1;
        let request = self.pointer_capture_request;
        self.push_effect(Effect::SetPointerCapture { request });
    }

    pub(crate) fn clear_pointer_capture(&mut self) {
        if self.pointer_capture_request.is_enable() {
            self.set_pointer_capture(PointerCaptureMode::Uncaptured, None);
        }
    }

    /// `disablePointerCaptureForcedLocked`
    pub(crate) fn disable_pointer_capture_forced(&mut self) {
        if !self.pointer_capture_request.is_enable() && self.window_with_pointer_capture.is_none() {
            return;
        }
        self.clear_pointer_capture();
        if self.window_with_pointer_capture.is_none() {
            return; // no window has capture, nothing to tell
        }
        if let Some(p) = self.pending.take() {
            self.inbound.push_front(p);
        }
        let id = self.ids.next_id();
        let request = self.pointer_capture_request;
        self.inbound.push_front(EventEntry::PointerCaptureChanged(PointerCaptureChangedEntry {
            id,
            event_time: self.now,
            request,
        }));
    }

    /// `notifyPointerCaptureChanged`: the input source acknowledged (or changed) the capture state.
    pub fn notify_pointer_capture_changed(&mut self, now: Nsecs, request: PointerCaptureRequest) {
        self.now = now;
        let id = self.ids.next_id();
        self.enqueue_inbound(EventEntry::PointerCaptureChanged(PointerCaptureChangedEntry { id, event_time: now, request }));
    }

    // ------------------------------------------------------------------ gestures

    /// `cancelCurrentTouch`: cancel every ongoing pointer gesture on every display.
    pub fn cancel_current_touch(&mut self, now: Nsecs) {
        self.now = now;
        let o = CancelationOptions::new(CancelMode::PointerEvents, "cancel current touch");
        self.synthesize_cancelation_events_for_all_connections(o);
        self.touch_states.clear();
    }

    /// `pilferPointers`: the window behind `token` claims the current gesture; other windows get
    /// CANCEL for those pointers.
    pub fn pilfer_pointers(&mut self, now: Nsecs, token: Token) -> Result<(), InputError> {
        self.now = now;
        if !self.connections.contains_key(&token) {
            return Err(InputError::BadValue);
        }
        self.pilfer_pointers_inner(token)
    }

    // ------------------------------------------------------------------ main loop

    /// Run the dispatcher: dispatch queued events, check timeouts (ANR, key repeat, injection).
    pub fn tick(&mut self, now: Nsecs) {
        self.now = now;
        loop {
            while self.dispatch_once_inner() {}
            if !self.process_anrs() {
                break;
            }
        }
        self.process_injection_timeouts();
    }

    /// The earliest time `tick` has something to do (None = nothing until a new input arrives).
    pub fn next_wakeup(&self) -> Option<Nsecs> {
        let mut t = Nsecs::MAX;
        if self.pending.is_none() && self.inbound.is_empty() {
            if self.key_repeat.last_key.is_some() && self.key_repeat.next_repeat_time != Nsecs::MAX {
                t = t.min(self.key_repeat.next_repeat_time);
            }
        }
        if let Some(EventEntry::Key(k)) = &self.pending {
            if k.intercept == InterceptKeyResult::TryAgainLater {
                t = t.min(k.intercept_wakeup_time);
            }
        }
        if let (Some(k), Some(EventEntry::Key(_))) = (self.key_waiting_timeout, &self.pending) {
            t = t.min(k);
        }
        if let (Some(n), Some(_)) = (self.no_focused_timeout, &self.awaited_app) {
            t = t.min(n);
        }
        t = t.min(self.anr.first_timeout());
        for i in self.injections.values() {
            if !i.reported {
                t = t.min(i.deadline);
            }
        }
        if t == Nsecs::MAX { None } else { Some(t) }
    }
}

impl<C: Connection> Conn<C> {
    fn new(conn: C, is_focus_monitor: bool, pid: Option<i32>, display: Option<DisplayId>) -> Conn<C> {
        Conn {
            conn,
            status: ConnectionStatus::Normal,
            is_focus_monitor,
            monitor_pid: pid,
            monitor_display: display,
            input_state: InputState::new(),
            responsive: true,
            outbound: VecDeque::new(),
            wait: VecDeque::new(),
        }
    }
}

impl Dispatcher<crate::conn::SocketConnection> {
    /// `createInputChannel`: make a channel pair, register the server end under a fresh token and
    /// return the client end (to be handed to the app) with that token.
    pub fn create_input_channel(&mut self, name: &str) -> Result<(Token, crate::transport::InputChannel), crate::transport::Status> {
        let (server, client) = crate::transport::InputChannel::open_pair(name)?;
        let token = server.token().expect("token");
        self.add_connection(token, crate::conn::SocketConnection::new(server));
        Ok((token, client))
    }

    /// `createFocusInputMonitor` with a real channel.
    pub fn create_focus_input_monitor(
        &mut self,
        display: DisplayId,
        name: &str,
        pid: i32,
    ) -> Result<(Token, crate::transport::InputChannel), crate::transport::Status> {
        if display < DEFAULT_DISPLAY_ID {
            return Err(crate::transport::Status::BadValue);
        }
        let (server, client) = crate::transport::InputChannel::open_pair(name)?;
        let token = server.token().expect("token");
        self.add_focus_monitor(display, token, crate::conn::SocketConnection::new(server), pid)
            .map_err(|_| crate::transport::Status::BadValue)?;
        Ok((token, client))
    }
}
