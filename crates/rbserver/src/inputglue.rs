//! Input: `rbinput`'s dispatcher behind the window manager's [`InputHost`] seam, plus the shell-side ingress.
//!
//! The dispatcher is single-threaded (`Rc` inside): one thread owns it and everything reaches it as a [`Cmd`]. That thread
//! also `tick`s it, polls every channel for the app's `finished` replies and logs the dispatcher's effects.
//!
//! * `register_input_channel` (window added): the server end of the channel pair becomes a `SocketConnection` keyed by the
//!   connection token (the binder of the `InputChannel` the app got).
//! * After every change of the window set / focus the window list of the display is rebuilt from `rbwm` (top-most first,
//!   frame, visibility) and handed to the dispatcher; focus follows `set_input_focus` (`FocusChanged` of the window manager).
//! * **Pointer capture** (`View.requestPointerCapture`, SDL's relative mouse mode): `IInputManager.requestPointerCapture(token, mode)`
//!   ([`InputGlue::request_pointer_capture`], called by the `input` face) reaches the dispatcher's capture state machine; its
//!   `SetPointerCapture` effect is what `InputReader::setPointerCapture` is in AOSP: this glue is the "input source", it applies the
//!   request and acknowledges it at once (`notify_pointer_capture_changed`, which makes the dispatcher send the window its `Capture`
//!   input message = `onPointerCaptureChange`). What the source does is told to the observers ([`CaptureChange`]): the desktop link locks the
//!   compositor's pointer and turns the mouse into a relative device, the device list flips the mouse to `SOURCE_MOUSE_RELATIVE`.
//!   A focus change (dispatcher) or [`InputGlue::release_pointer_capture`] (the user's desktop took the focus away) ends it.
//! * [`InputShell`] is the Rubisco shell's ingress as a binder service `com.rubisco.InputShell` (`com.rubisco.IInputShell`):
//!   `injectTouch(action, x, y, timeNs)` (code 1), `injectKey(action, keyCode)` (2), `injectText(str)` (3, key events of the
//!   characters). In production Wayland/libinput events enter the same way (`TouchAssembler`).

use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::{Parcel, Remotable, SpIBinder, StatusT};
use rbinput::consts::*;
use rbinput::dispatcher::{Dispatcher, Effect, FocusRequest, PointerCaptureMode, PointerCaptureRequest};
use rbinput::event::{NotifyKeyArgs, NotifyMotionArgs};
use rbinput::transport::{InputChannel, Token};
use rbinput::geom::Rect as IRect;
use rbinput::window::{DisplayInfo, WindowInfo};
use rbsvc_window::deps::{InputChannelKey, InputChannelRegistration, InputHost};
use rbsvc_window::WindowService;
use rbwm::{DisplayId, WindowId};

/// The dispatcher's `WindowInfo` of a window with the given frame (display coordinates). Its `transform` takes display coordinates to
/// the window's own space, `(x - frame.left, y - frame.top)`: that is what `InputMonitor` / SurfaceFlinger give the real
/// `InputDispatcher` (surface insets included) and what the app's views expect. Without it a touch reaches a window that does not sit at
/// the display origin (a dialog) in display coordinates, i.e. beside the view it hit: the permission dialog's buttons never got a click.
fn window_info(id: i32, name: &str, token: Token, frame: IRect) -> WindowInfo {
    WindowInfo::new(id, name, Some(token), 0, frame).with_transform(rbinput::geom::Transform::for_window(frame.left as f32, frame.top as f32, 1.0))
}

fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

enum Cmd {
    /// `requestPointerCapture(token, mode)` of an app
    Capture { token: Token, mode: PointerCaptureMode },
    /// the input source takes the capture away (the window lost the keyboard focus of the desktop)
    ReleaseCapture,
    Add { token: Token, name: String, fd: std::os::fd::OwnedFd },
    Remove(Token),
    Windows { display: DisplayId, windows: Vec<WindowInfo>, focus: Option<(Token, String)> },
    Touch(NotifyMotionArgs),
    Key(NotifyKeyArgs),
}

/// What the input source did about the pointer capture: `task` has it now (`None` = nobody).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureChange {
    pub task: Option<i32>,
    pub mode: PointerCaptureMode,
}

pub type CaptureObserver = Arc<dyn Fn(CaptureChange) + Send + Sync>;

/// State shared with the dispatcher thread.
struct Shared {
    /// input channel token -> task of its window (rebuilt by [`InputGlue::refresh`])
    tasks: Mutex<HashMap<u64, i32>>,
    observers: Mutex<Vec<CaptureObserver>>,
    /// the task that has the pointer capture (-1 = none)
    captured: std::sync::atomic::AtomicI32,
}

/// The input source's side of `setPointerCapture`: what an `Effect::SetPointerCapture` changes. `task_of` maps the window's token to
/// its task. Returns the change to announce (`None` when nothing changed for the observers).
pub fn capture_effect(current: &mut Option<(Token, i32)>, request: PointerCaptureRequest, task_of: impl Fn(Token) -> Option<i32>) -> Option<CaptureChange> {
    let new = match request.window.filter(|_| request.is_enable()) {
        Some(w) => Some((w, task_of(w).unwrap_or(-1))),
        None => None,
    };
    if *current == new {
        return None;
    }
    *current = new;
    Some(CaptureChange { task: new.map(|n| n.1).filter(|t| *t >= 0), mode: if new.is_some() { request.mode } else { PointerCaptureMode::Uncaptured } })
}

pub struct InputGlue {
    tx: Mutex<Sender<Cmd>>,
    shared: Arc<Shared>,
    /// eventfd that wakes the dispatcher thread (it sleeps in `ppoll` on it, its channels and the dispatcher's next timer)
    wake: std::os::fd::OwnedFd,
    window: OnceLock<WindowService>,
    chans: Mutex<HashMap<InputChannelKey, Chan>>,
    focus: Mutex<Option<WindowId>>,
    display: (i32, i32),
    log: bool,
    /// the device's safe area and the display's rotation (`--insets-profile`): the compositor's `ROTATION` frames end here
    pub insets: OnceLock<Arc<crate::insetsglue::InsetsGlue>>,
}

#[derive(Clone)]
struct Chan {
    token: Token,
    name: String,
    uid: i32,
    pid: i32,
}

impl InputGlue {
    pub fn start(display: (i32, i32), log: bool) -> Arc<InputGlue> {
        let (tx, rx) = channel();
        // SAFETY: eventfd(2) returns a fresh descriptor we own.
        let efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(efd >= 0, "eventfd");
        // SAFETY: just created, owned by nobody else.
        let wake = unsafe { std::os::fd::OwnedFd::from_raw_fd(efd) };
        let thread_wake = wake.try_clone().expect("dup eventfd");
        let shared = Arc::new(Shared { tasks: Mutex::new(HashMap::new()), observers: Mutex::new(Vec::new()), captured: std::sync::atomic::AtomicI32::new(-1) });
        let thread_shared = shared.clone();
        std::thread::Builder::new().name("rbinput".into()).spawn(move || input_thread(rx, thread_wake, display, log, thread_shared)).expect("input thread");
        Arc::new(InputGlue { tx: Mutex::new(tx), shared, wake, window: OnceLock::new(), chans: Mutex::new(HashMap::new()), focus: Mutex::new(None), display, log, insets: OnceLock::new() })
    }

    pub fn set_window_service(&self, w: WindowService) {
        let _ = self.window.set(w);
    }

    /// `IInputManager.requestPointerCapture(inputChannelToken, mode)`: `token` is the app's input channel token as `register_input_channel`
    /// saw it. Ignored unless the window has the input focus (the dispatcher's rule).
    pub fn request_pointer_capture(&self, token: &SpIBinder, mode: i32) {
        let Some(mode) = PointerCaptureMode::from_i32(mode) else { return };
        self.send(Cmd::Capture { token: Token(rbsvc_window::binder_id::binder_id(token)), mode });
    }

    /// The desktop took the keyboard focus away from the window that has the capture: cancel it and tell the window.
    pub fn release_pointer_capture(&self) {
        self.send(Cmd::ReleaseCapture);
    }

    /// The task that has the pointer capture now (the dispatcher accepted the request and the input source applied it).
    pub fn captured_task(&self) -> Option<i32> {
        Some(self.shared.captured.load(std::sync::atomic::Ordering::SeqCst)).filter(|t| *t >= 0)
    }

    /// Called on the dispatcher's thread for every change of the capture: return quickly, never call back into [`InputGlue`] synchronously.
    pub fn observe_pointer_capture(&self, f: CaptureObserver) {
        self.shared.observers.lock().unwrap().push(f);
    }

    fn send(&self, c: Cmd) {
        let _ = self.tx.lock().unwrap().send(c);
        let one = 1u64.to_ne_bytes();
        // SAFETY: writing 8 bytes to an eventfd we own.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), 8) };
    }

    /// Rebuilds the dispatcher's window list and focus of the default display from the window manager.
    pub fn refresh(&self) {
        let Some(w) = self.window.get() else { return };
        let chans = self.chans.lock().unwrap().clone();
        let focus = *self.focus.lock().unwrap();
        let mut tasks = HashMap::new();
        let (list, focus_tok) = w.read_wm(|wm| {
            let mut list = vec![];
            let mut focus_tok = None;
            for id in wm.windows_top_to_bottom(0) {
                let Some(info) = wm.window_info(id) else { continue };
                let Some(ch) = chans.get(&InputChannelKey::Window(id)) else { continue };
                if info.layer.is_none() || info.view_visibility != 0 || !info.policy_visible {
                    continue;
                }
                let f = info.frame;
                let mut wi = window_info((id.0 & 0x7fff_ffff) as i32, &ch.name, ch.token, IRect { left: f.left, top: f.top, right: f.right, bottom: f.bottom });
                wi.owner_uid = ch.uid;
                wi.owner_pid = ch.pid;
                wi.layout_params_type = info.window_type;
                if let Some(t) = info.task {
                    tasks.insert(ch.token.0, t.0);
                }
                if Some(id) == focus {
                    focus_tok = Some((ch.token, ch.name.clone()));
                }
                list.push(wi);
            }
            (list, focus_tok)
        });
        *self.shared.tasks.lock().unwrap() = tasks;
        if self.log {
            eprintln!("rbserver: input: window list {:?} focus {:?}", list.iter().map(|w| (&w.name[..w.name.len().min(40)], w.frame)).collect::<Vec<_>>(), focus_tok.as_ref().map(|f| f.0));
        }
        self.send(Cmd::Windows { display: 0, windows: list, focus: focus_tok });
    }

    /// The ingress of the shell's input stream (`rbshell::input`, the compositor's socket): a motion event as the
    /// dispatcher takes it. Not tied to a window: the dispatcher picks the target from the window list.
    pub fn notify_motion(&self, a: NotifyMotionArgs) {
        self.send(Cmd::Touch(a));
    }

    /// A key event of the shell's input stream (see [`InputGlue::notify_motion`]).
    pub fn notify_key(&self, a: NotifyKeyArgs) {
        self.send(Cmd::Key(a));
    }

    pub fn touch(&self, action: i32, x: f32, y: f32, down_time: i64) {
        let now = now_ns();
        let a = NotifyMotionArgs::touch(now, 1, 0, action, if down_time == 0 { now } else { down_time }, &[(0, x, y)]);
        self.send(Cmd::Touch(a));
    }

    pub fn key(&self, action: i32, key_code: i32) {
        self.key_meta(action, key_code, 0);
    }

    /// A key with a modifier state (`AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON` = 0x41 for a capital letter).
    pub fn key_meta(&self, action: i32, key_code: i32, meta_state: i32) {
        let now = now_ns();
        self.send(Cmd::Key(NotifyKeyArgs { id: 0, event_time: now, device_id: 2, source: AINPUT_SOURCE_KEYBOARD, display_id: 0, policy_flags: POLICY_FLAG_PASS_TO_USER, action, flags: 0, key_code, scan_code: 0, meta_state, down_time: now }));
    }
}

/// The compositor's input stream (`ShellBridge::serve_input`) feeds the same dispatcher thread as the binder ingress.
impl rbshell::input::InputSink for InputGlue {
    fn motion(&self, a: NotifyMotionArgs) {
        self.notify_motion(a)
    }
    fn key(&self, a: NotifyKeyArgs) {
        self.notify_key(a)
    }
    fn rotation(&self, degrees: i32) {
        if let Some(i) = self.insets.get() {
            i.set_rotation(degrees.rem_euclid(360) / 90);
        }
    }
}

impl InputHost for InputGlue {
    fn register_input_channel(&self, reg: InputChannelRegistration) {
        let token = Token(rbsvc_window::binder_id::binder_id(&reg.token));
        let fd = reg.server_end.fd;
        let fdn = fd.as_raw_fd();
        if self.log {
            eprintln!("rbserver: input: channel '{}' registered (key {:?}, uid {} pid {}, token {:#x}, server fd {fdn})", reg.name, reg.key, reg.owner_uid, reg.owner_pid, token.0);
        }
        self.chans.lock().unwrap().insert(reg.key, Chan { token, name: reg.name.clone(), uid: reg.owner_uid, pid: reg.owner_pid });
        self.send(Cmd::Add { token, name: reg.name, fd });
        self.refresh();
    }

    fn unregister_input_channel(&self, key: InputChannelKey) {
        if let Some(c) = self.chans.lock().unwrap().remove(&key) {
            if self.log {
                eprintln!("rbserver: input: channel '{}' unregistered", c.name);
            }
            self.send(Cmd::Remove(c.token));
        }
        self.refresh();
    }

    fn windows_changed(&self) {
        // a window got its real frame after its first layout (a dialog is added with an empty frame): the dispatcher must see it,
        // else a tap on the dialog hits nothing (stage 8: the permission dialog's buttons)
        self.refresh();
    }

    fn set_input_focus(&self, _display: DisplayId, window: Option<WindowId>) {
        *self.focus.lock().unwrap() = window;
        self.refresh();
    }

    fn set_in_touch_mode(&self, _display: DisplayId, in_touch: bool) {
        if self.log {
            eprintln!("rbserver: input: touch mode {in_touch}");
        }
    }
}

fn input_thread(rx: Receiver<Cmd>, wake: std::os::fd::OwnedFd, display: (i32, i32), log: bool, shared: Arc<Shared>) {
    // the window that has the pointer capture (token, task)
    let mut capture: Option<(Token, i32)> = None;
    let mut d: Dispatcher<rbinput::conn::SocketConnection> = Dispatcher::new(Default::default());
    d.set_display_info(DisplayInfo::new(0, display.0, display.1));
    // (token, the server end's descriptor to poll for the app's `finished` replies)
    let mut tokens: Vec<(Token, i32)> = vec![];
    loop {
        loop {
            let c = match rx.try_recv() {
                Ok(c) => c,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            };
            let now = now_ns();
            match c {
                Cmd::Add { token, name, fd } => {
                    let raw = fd.as_raw_fd();
                    match InputChannel::from_fd(&name, fd, Some(token)) {
                        Ok(ch) => {
                            d.add_connection(token, rbinput::conn::SocketConnection::new(ch));
                            tokens.push((token, raw));
                        }
                        Err(e) => eprintln!("rbserver: input: cannot use channel '{name}': {e:?}"),
                    }
                }
                Cmd::Capture { token, mode } => {
                    if log {
                        eprintln!("rbserver: input: requestPointerCapture token {:#x} mode {mode:?} (focused window has capture: {:?})", token.0, d.window_with_pointer_capture());
                    }
                    d.request_pointer_capture(now, token, mode);
                }
                Cmd::ReleaseCapture => d.force_release_pointer_capture(now),
                Cmd::Remove(t) => {
                    let _ = d.remove_input_channel(t);
                    tokens.retain(|x| x.0 != t);
                    if capture.is_some_and(|c| c.0 == t) {
                        d.force_release_pointer_capture(now);
                    }
                }
                Cmd::Windows { display, windows, focus } => {
                    if let Err(e) = d.set_input_windows(now, display, windows) {
                        eprintln!("rbserver: input: set_input_windows: {e:?}");
                    }
                    if let Some((token, name)) = focus {
                        d.set_focused_window(now, FocusRequest { token, window_name: name, display_id: display });
                    }
                }
                Cmd::Touch(a) => {
                    if log {
                        eprintln!("rbserver: input: notify_motion action={} at {:?}", a.action, a.coords.first().map(|c| (c.values[0], c.values[1])));
                    }
                    let _ = d.notify_motion(now, &a);
                }
                Cmd::Key(a) => {
                    if log {
                        eprintln!("rbserver: input: notify_key action={} code={}", a.action, a.key_code);
                    }
                    let _ = d.notify_key(now, &a);
                }
            }
        }
        let now = now_ns();
        for (t, _) in tokens.clone() {
            d.poll_connection(now, t);
        }
        d.tick(now);
        // an acknowledged pointer capture queues the window's `Capture` message: dispatch it now, not at the next wake-up
        loop {
            let effects = d.take_effects();
            if effects.is_empty() {
                break;
            }
            let mut acked = false;
            for e in effects {
                if log {
                    let s = format!("{e:?}");
                    eprintln!("rbserver: input: effect {}", &s[..s.len().min(220)]);
                }
                // a touch / key reached the window: Android's PowerManager hears about it (rate limited by the dispatcher to one per 100 ms and type)
                if let Effect::PokeUserActivity { event_type, .. } = &e {
                    if let Some(m) = crate::miscface::misc_system() {
                        m.user_activity_from_input(*event_type);
                    }
                }
                if let Effect::SetPointerCapture { request } = e {
                    // the input source applies the request (observers), then acknowledges it: the dispatcher tells the window
                    let change = capture_effect(&mut capture, request, |t| shared.tasks.lock().unwrap().get(&t.0).copied());
                    if let Some(c) = change {
                        shared.captured.store(c.task.unwrap_or(-1), std::sync::atomic::Ordering::SeqCst);
                        let obs: Vec<CaptureObserver> = shared.observers.lock().unwrap().clone();
                        for o in obs {
                            o(c);
                        }
                    }
                    d.notify_pointer_capture_changed(now_ns(), request);
                    acked = true;
                }
            }
            if !acked {
                break;
            }
            d.tick(now_ns());
        }
        // sleep until a command arrives, an app answers on its channel, or the dispatcher's next timer (ANR, key repeat) is due: no polling
        // (the 2 ms `recv_timeout` loop woke up 480 times a second while nothing happened)
        let mut fds = vec![libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        fds.extend(tokens.iter().map(|(_, fd)| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }));
        let ts = d.next_wakeup().map(|t| {
            let ns = (t - now_ns()).clamp(0, 1_000_000_000);
            libc::timespec { tv_sec: (ns / 1_000_000_000) as libc::time_t, tv_nsec: (ns % 1_000_000_000) as libc::c_long }
        });
        let tsp = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
        // SAFETY: valid pollfd slice and timespec (or null = wait for ever), no signal mask.
        unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, tsp, std::ptr::null()) };
        if fds[0].revents != 0 {
            let mut b = [0u8; 8];
            // SAFETY: draining our eventfd into an 8 byte buffer.
            unsafe { libc::read(wake.as_raw_fd(), b.as_mut_ptr().cast(), 8) };
        }
    }
}

/// `com.rubisco.IInputShell`: the shell's way to feed input (see the module docs).
pub struct InputShell {
    pub input: Arc<InputGlue>,
}

pub const INPUT_SHELL_SERVICE: &str = "com.rubisco.InputShell";
pub const INPUT_SHELL_DESCRIPTOR: &str = "com.rubisco.IInputShell";

impl Remotable for InputShell {
    fn descriptor(&self) -> String {
        INPUT_SHELL_DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(INPUT_SHELL_DESCRIPTOR) {
            return rbbinder::status::BAD_TYPE;
        }
        let uid = rbbinder::calling_uid();
        if uid != 0 && uid != 1000 && uid != 2000 {
            rbbinder::Status::security("InputShell is for the system and the shell").write_header(reply);
            return rbbinder::status::OK;
        }
        match code {
            1 => {
                let (Ok(a), Ok(x), Ok(y), Ok(t)) = (data.read_i32(), data.read_f32(), data.read_f32(), data.read_i64()) else { return rbbinder::status::BAD_VALUE };
                self.input.touch(a, x, y, t);
            }
            2 => {
                let (Ok(a), Ok(k)) = (data.read_i32(), data.read_i32()) else { return rbbinder::status::BAD_VALUE };
                self.input.key(a, k);
            }
            3 => {
                let Ok(s) = data.read_str16() else { return rbbinder::status::BAD_VALUE };
                for ch in s.chars() {
                    if let Some(k) = keycode_of(ch) {
                        // `input text "Ab"`: capitals carry SHIFT (before this, everything arrived lower-case)
                        let meta = if ch.is_ascii_uppercase() { 0x41 } else { 0 };
                        self.input.key_meta(AKEY_EVENT_ACTION_DOWN, k, meta);
                        self.input.key_meta(AKEY_EVENT_ACTION_UP, k, meta);
                    }
                }
            }
            _ => return rbbinder::status::UNKNOWN_TRANSACTION,
        }
        reply.write_no_exception();
        reply.write_i32(0);
        rbbinder::status::OK
    }
}

/// `KeyEvent.KEYCODE_*` of an ASCII letter / digit / space (`input text`'s US keymap).
fn keycode_of(c: char) -> Option<i32> {
    match c.to_ascii_lowercase() {
        l @ 'a'..='z' => Some(29 + (l as i32 - 'a' as i32)),
        d @ '0'..='9' => Some(7 + (d as i32 - '0' as i32)),
        ' ' => Some(62),
        _ => None,
    }
}

pub fn input_shell_binder(input: Arc<InputGlue>) -> SpIBinder {
    SpIBinder::new_local(InputShell { input })
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use rbinput::dispatcher::PointerCaptureRequest as R;

    fn req(window: Option<u64>, mode: PointerCaptureMode, seq: u32) -> R {
        R { window: window.map(Token), mode, seq }
    }
    fn task_of(t: Token) -> Option<i32> {
        match t.0 {
            10 => Some(5),
            11 => Some(6),
            _ => None,
        }
    }

    #[test]
    fn a_request_becomes_a_change_for_the_windows_task_and_release_ends_it() {
        let mut cur = None;
        let c = capture_effect(&mut cur, req(Some(10), PointerCaptureMode::Relative, 1), task_of).unwrap();
        assert_eq!((c.task, c.mode), (Some(5), PointerCaptureMode::Relative));
        // the same request again changes nothing for the observers
        assert_eq!(capture_effect(&mut cur, req(Some(10), PointerCaptureMode::Relative, 2), task_of), None);
        // another window takes it (focus moved and the app asked): the new task
        let c = capture_effect(&mut cur, req(Some(11), PointerCaptureMode::Absolute, 3), task_of).unwrap();
        assert_eq!((c.task, c.mode), (Some(6), PointerCaptureMode::Absolute));
        let c = capture_effect(&mut cur, req(None, PointerCaptureMode::Uncaptured, 4), task_of).unwrap();
        assert_eq!((c.task, c.mode), (None, PointerCaptureMode::Uncaptured));
        assert_eq!(capture_effect(&mut cur, req(None, PointerCaptureMode::Uncaptured, 5), task_of), None, "release of nothing");
    }

    #[test]
    fn a_window_that_is_no_task_still_has_the_capture_without_a_desktop_lock() {
        let mut cur = None;
        let c = capture_effect(&mut cur, req(Some(99), PointerCaptureMode::Relative, 1), task_of).unwrap();
        assert_eq!(c.task, None, "no task: no desktop window to lock");
        assert!(cur.is_some(), "but the app holds the capture");
        assert!(capture_effect(&mut cur, req(None, PointerCaptureMode::Uncaptured, 2), task_of).is_some());
    }
}

#[cfg(test)]
mod window_info_tests {
    use super::*;

    #[test]
    fn a_window_away_from_the_origin_gets_window_space_coordinates() {
        // the permission dialog's frame in stage 8: a tap on its "Allow" button at display (540, 1383) is (512, 761) in the window
        let w = window_info(7, "dialog", Token(1), IRect { left: 28, top: 622, right: 1052, bottom: 1717 });
        assert_eq!(w.transform.apply(540.0, 1383.0), (512.0, 761.0));
        // a full-screen window is unchanged
        let f = window_info(8, "full", Token(2), IRect { left: 0, top: 0, right: 1080, bottom: 2340 });
        assert_eq!(f.transform.apply(540.0, 1383.0), (540.0, 1383.0));
    }
}
