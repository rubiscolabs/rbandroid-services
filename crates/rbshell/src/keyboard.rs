//! The keyboard: `ShellKeyboard` over the shell's `com.rubisco.Shell.Keyboard`, and the text path back.
//!
//! This replaces `rbandroid-imed` + the Java `BridgeIme` + the compositor's key-press fallback:
//!
//! | core (`ShellKeyboard`) | D-Bus (shell side exists today unless marked NEW) |
//! |---|---|
//! | `bind(token)` | none: the keyboard is the shell, always there; answered at once with `ime_connected(token)` |
//! | `start_input(editor)` | remembered (package, field type); if the keyboard is UP (or was asked for a moment ago) for another layout, `ShowForApp` again; never otherwise (a `startInput` is not a request to show) |
//! | `show` | `ShowForApp(app_id, purpose)`; `purpose` from `EditorInfo.inputType` (`BridgeIme.purposeOf`) |
//! | `hide` | `HideForApp(app_id)`, then `ime_window_hidden` |
//! | signal `Inset(app_id, px)` | `px > 0`: `ime_window_visible(token, px)` (drives the IME inset the app lays out above); `0`: `ime_window_hidden` |
//! | signal `Hidden(app_id)` | the user put it away: `ime_hide_my_soft_input` |
//! | shell leaves the bus | as `Inset 0`; when it returns the keyboard is asked for again if it should be up |
//! | **NEW** shell calls `com.rubisco.Android.Ime.CommitText(app_id, text, cursor)` etc. | `ime_call_input_connection(input, CommitText)`: real Unicode, no key presses |
//!
//! The text path is a method call **to us** on the name `com.rubisco.Android`, which this crate owns. The shell decides
//! per keystroke: if that name has an owner it calls us, else it falls back to the compositor's virtual key presses
//! (so the old bridge and an absent bridge both still work). The full contract is in `docs/core/rbshell.md`.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rbime::{IcCall, IcResult, ImeToken, InputToken, KeyEvent, RequestId, ShowHideReason, SurroundingText};
use rbsvc_ime::{ShellKeyboard, StartInput};

use crate::config::ShellConfig;
use crate::core::ImeCore;
use crate::dbus::{Bus, Message, MethodError, MethodResult, ObjectHandler, Value, WeakBus};
use crate::proto::*;

/// `BridgeIme.purposeOf` (rbandroid/ime): the shell's `TextInputPurpose` name of an `EditorInfo.inputType`.
pub fn purpose_of(input_type: i32) -> &'static str {
    let class = input_type & 0xf;
    let variation = input_type & 0xff0;
    match class {
        2 => {
            if variation == 0x10 { "password" } else { "number" } // TYPE_NUMBER_VARIATION_PASSWORD
        }
        4 => "number", // TYPE_CLASS_DATETIME
        3 => "phone",
        1 => match variation {
            0x10 => "url",
            0x20 | 0xd0 => "email",
            0x80 | 0x90 | 0xe0 => "password",
            _ => "normal",
        },
        _ => "normal",
    }
}

#[derive(Clone)]
struct InputInfo {
    token: InputToken,
    package: String,
    input_type: i32,
    ime_options: i32,
}

#[derive(Default)]
struct State {
    ime_token: Option<ImeToken>,
    input: Option<InputInfo>,
    /// The keyboard should be up for this app id / purpose (what we last asked the shell for).
    shown: Option<(String, &'static str)>,
    /// When `shown` was last asked of the shell (the shell's `Inset` for it is on its way until `visible_px` says it is up).
    shown_at: Option<Instant>,
    /// Counts the asks: a retry loop belongs to one ask and ends when a newer one (or a hide) comes.
    show_gen: u64,
    /// The height the shell reported while it is up.
    visible_px: Option<u32>,
    waiters: HashMap<u64, Sender<IcResult>>,
}

pub struct KeyboardBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    core: Mutex<Option<Arc<dyn ImeCore>>>,
    st: Mutex<State>,
    me: std::sync::Weak<KeyboardBridge>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn uptime_ms() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000
}

impl KeyboardBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus) -> Arc<KeyboardBridge> {
        let me = Arc::new_cyclic(|w| KeyboardBridge { cfg, bus: bus.downgrade(), core: Mutex::new(None), st: Mutex::new(State::default()), me: w.clone() });
        let sig = |member: &str| crate::dbus::MatchRule::signal(KEYBOARD_IFACE, member).path(KEYBOARD_PATH);
        let m = Arc::downgrade(&me);
        bus.subscribe(sig(KB_SIG_INSET), move |msg| {
            if let Some(m) = m.upgrade() {
                m.on_inset(msg);
            }
        });
        let m = Arc::downgrade(&me);
        bus.subscribe(sig(KB_SIG_HIDDEN), move |msg| {
            if let Some(m) = m.upgrade() {
                m.on_hidden(msg);
            }
        });
        let m = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if let Some(m) = m.upgrade() {
                m.on_shell_owner(owner.is_some());
            }
        });
        bus.export(OWN_IME_PATH, Arc::new(ImeObject(Arc::downgrade(&me))));
        me
    }

    pub fn set_core(&self, c: Arc<dyn ImeCore>) {
        let token = {
            *lock(&self.core) = Some(c.clone());
            lock(&self.st).ime_token
        };
        if let Some(t) = token {
            c.connected(t);
        }
    }

    fn core(&self) -> Option<Arc<dyn ImeCore>> {
        lock(&self.core).clone()
    }

    fn trusted(&self, m: &Message) -> bool {
        if !self.cfg.verify_sender {
            return true;
        }
        match (&m.sender, self.bus.upgrade().and_then(|b| b.owner_of(&self.cfg.shell_name))) {
            (Some(s), Some(o)) => *s == o,
            _ => false,
        }
    }

    fn is_ours(&self, app_id: &str) -> bool {
        app_id.starts_with(self.cfg.app_id_prefix.as_str())
    }

    // ---- to the shell ---------------------------------------------------------------------------------

    fn send_show(&self, app_id: &str, purpose: &str) {
        if let Some(bus) = self.bus.upgrade() {
            // `ShowForApp(app_id_prefix, purpose)`: the full app id is also a valid prefix of itself, and names the view
            let _ = bus.send_noreply(
                Message::method_call(&self.cfg.shell_name, KEYBOARD_PATH, KEYBOARD_IFACE, KB_SHOW).with_body(vec![Value::s(app_id), Value::s(purpose)]),
            );
        }
    }

    /// The shell may not have the app's window focused yet when `ShowForApp` arrives (it answers "none is focused; ignored"): ask again, at
    /// `keyboard_show_retry`, until the shell says the keyboard is up (`Inset`), the core hides it, a newer ask replaces this one, or
    /// `keyboard_show_pending` ran out. The shell takes a repeated ask for a keyboard that is up as no news.
    fn retry_show_until_up(&self) {
        let (me, my_gen, every, until) = (self.me.clone(), lock(&self.st).show_gen, self.cfg.keyboard_show_retry, self.cfg.keyboard_show_pending);
        if every.is_zero() {
            return;
        }
        let spawned = std::thread::Builder::new().name("kb-show-retry".into()).spawn(move || {
            let start = Instant::now();
            loop {
                std::thread::sleep(every);
                let Some(kb) = me.upgrade() else { return };
                if start.elapsed() >= until {
                    return;
                }
                let ask = {
                    let st = lock(&kb.st);
                    if st.show_gen != my_gen || st.visible_px.is_some() {
                        return;
                    }
                    st.shown.clone()
                };
                let Some((app, purpose)) = ask else { return };
                kb.send_show(&app, purpose);
            }
        });
        let _ = spawned;
    }

    fn send_hide(&self, app_id: &str) {
        if let Some(bus) = self.bus.upgrade() {
            let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, KEYBOARD_PATH, KEYBOARD_IFACE, KB_HIDE).with_body(vec![Value::s(app_id)]));
        }
    }

    fn current_app(&self, st: &State) -> (String, &'static str) {
        match &st.input {
            Some(i) if !i.package.is_empty() => (self.cfg.app_id_of(&i.package), purpose_of(i.input_type)),
            _ => (self.cfg.app_id_prefix.clone(), "normal"),
        }
    }

    // ---- from the shell ---------------------------------------------------------------------------------

    fn on_inset(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let (Some(app), Some(px)) = (m.body.first().and_then(Value::as_str), m.body.get(1).and_then(Value::as_u32)) else { return };
        if !app.is_empty() && !self.is_ours(app) {
            return;
        }
        let (token, report) = {
            let mut st = lock(&self.st);
            let Some(t) = st.ime_token else { return };
            if px > 0 {
                // an inset for a keyboard we did not ask for (the user opened it in the shell): not the app's
                if st.shown.is_none() {
                    return;
                }
                let changed = st.visible_px != Some(px);
                st.visible_px = Some(px);
                (t, if changed { Some(px as i32) } else { None })
            } else {
                let was = st.visible_px.take().is_some();
                (t, if was { Some(0) } else { None })
            }
        };
        if let (Some(core), Some(h)) = (self.core(), report) {
            if h > 0 {
                core.window_visible(token, h);
            } else {
                core.window_hidden(token);
            }
        }
    }

    fn on_hidden(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let Some(app) = m.body.first().and_then(Value::as_str) else { return };
        if !app.is_empty() && !self.is_ours(app) {
            return;
        }
        let token = lock(&self.st).ime_token;
        if let (Some(core), Some(t)) = (self.core(), token) {
            core.hide_my_soft_input(t);
        }
    }

    fn on_shell_owner(&self, present: bool) {
        if present {
            // a new shell: ask for the keyboard again if it should be up
            let want = {
                let mut st = lock(&self.st);
                let want = st.shown.clone();
                if want.is_some() {
                    st.shown_at = Some(Instant::now());
                }
                want
            };
            if let Some((app, purpose)) = want {
                self.send_show(&app, purpose);
            }
        } else {
            // the shell's keyboard went with it: the inset is gone
            let (token, was) = {
                let mut st = lock(&self.st);
                (st.ime_token, st.visible_px.take().is_some())
            };
            if let (Some(core), Some(t), true) = (self.core(), token, was) {
                core.window_hidden(t);
            }
        }
    }

    /// The bus (re)connected: re-announce.
    pub fn resync(&self) {
        self.on_shell_owner(true);
    }

    // ---- text from the shell: the exported object ------------------------------------------------------------

    /// The current input if `app_id` names its app.
    fn input_for(&self, app_id: &str) -> Result<InputInfo, MethodError> {
        let st = lock(&self.st);
        let i = st.input.clone().ok_or_else(|| MethodError::failed("no field has the keyboard"))?;
        if !app_id.is_empty() && self.cfg.package_of_app_id(app_id) != Some(i.package.as_str()) {
            return Err(MethodError::failed(format!("{app_id} is not the app being typed into ({})", i.package)));
        }
        Ok(i)
    }

    /// Run `f` on the current input of `app_id`, waiting up to `ShellConfig::keyboard_input_wait` while there is none yet (the field's
    /// `startInput` is on its way: the shell's keyboard is up before the editor is connected) or its connection is not there yet
    /// (`NoActiveInput`) or it was replaced under us (`StaleInput`). Any other failure is final.
    fn with_input<T>(&self, app_id: &str, mut f: impl FnMut(&InputInfo) -> Result<T, String>) -> Result<T, MethodError> {
        let deadline = Instant::now() + self.cfg.keyboard_input_wait;
        loop {
            let err = match self.input_for(app_id) {
                Ok(i) => match f(&i) {
                    Ok(v) => return Ok(v),
                    Err(e) if e.contains("NoActiveInput") || e.contains("StaleInput") => MethodError::failed(e),
                    Err(e) => return Err(MethodError::failed(e)),
                },
                Err(e) => e,
            };
            if Instant::now() >= deadline {
                return Err(err);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn ic(&self, app_id: &str, call: IcCall) -> MethodResult {
        let core = self.core().ok_or_else(|| MethodError::failed("input method service not attached"))?;
        self.with_input(app_id, |i| core.input_call(i.token, call.clone()))?;
        Ok(vec![Value::b(true)])
    }

    fn surrounding(&self, app_id: &str, before: i32, after: i32) -> MethodResult {
        let core = self.core().ok_or_else(|| MethodError::failed("input method service not attached"))?;
        let (tx, rx) = channel();
        let me_st = &self.st;
        let mut registered = false;
        self.with_input(app_id, |i| {
            core.input_request(i.token, IcCall::GetSurroundingText { before_length: before.clamp(0, 1000), after_length: after.clamp(0, 1000), flags: 0 }, &mut |id| {
                if let Some(id) = id {
                    lock(me_st).waiters.insert(id.0, tx.clone());
                    registered = true;
                }
            })
        })?;
        if !registered {
            return Err(MethodError::failed("the request was not accepted"));
        }
        let r = rx.recv_timeout(Duration::from_millis(2500));
        match r {
            Ok(Ok(rbime::IcReply::SurroundingText(Some(SurroundingText { text, selection_start, selection_end, offset })))) => {
                Ok(vec![Value::b(true), Value::s(text), Value::i(selection_start), Value::i(selection_end), Value::i(offset)])
            }
            Ok(Ok(_)) => Ok(vec![Value::b(false), Value::s(""), Value::i(0), Value::i(0), Value::i(0)]),
            Ok(Err(f)) => Err(MethodError::failed(format!("{f:?}"))),
            Err(_) => Err(MethodError::new("org.freedesktop.DBus.Error.Timeout", "the app did not answer")),
        }
    }

    /// The Enter key of an input method: `performEditorAction` with the field's action (`imeOptions`), or a plain
    /// Enter key press for a field with no action (multi-line text).
    fn enter(&self, app_id: &str) -> MethodResult {
        let i = self.with_input(app_id, |i| Ok(i.clone()))?;
        let action = i.ime_options & 0xff; // EditorInfo.IME_MASK_ACTION
        if action == 0 || action == 1 {
            // IME_ACTION_UNSPECIFIED / IME_ACTION_NONE
            let t = uptime_ms();
            self.ic(app_id, IcCall::SendKeyEvent { event: KeyEvent::soft(KeyEvent::ACTION_DOWN, KeyEvent::KEYCODE_ENTER, t) })?;
            self.ic(app_id, IcCall::SendKeyEvent { event: KeyEvent::soft(KeyEvent::ACTION_UP, KeyEvent::KEYCODE_ENTER, t) })
        } else {
            self.ic(app_id, IcCall::PerformEditorAction { action_code: action })
        }
    }
}

impl ShellKeyboard for KeyboardBridge {
    fn bind(&self, token: ImeToken, _method_id: &str, _display: i32) {
        lock(&self.st).ime_token = Some(token);
        // the shell's keyboard needs no process to start: it is connected as soon as it is bound
        if let Some(c) = self.core() {
            c.connected(token);
        }
    }

    fn unbind(&self, token: ImeToken) {
        let mut st = lock(&self.st);
        if st.ime_token == Some(token) {
            st.ime_token = None;
        }
    }

    fn start_input(&self, i: &StartInput) {
        let reshow = {
            let mut st = lock(&self.st);
            st.input = Some(InputInfo { token: i.input_token, package: i.editor_info.package_name.clone(), input_type: i.editor_info.input_type, ime_options: i.editor_info.ime_options });
            // a keyboard that is up follows the new field (a password field after a user name, another app's field). It must really be
            // up (the shell said so: `visible_px`) or just asked for: a `startInput` alone never raises a keyboard, and `shown` can be
            // stale (the shell took it down with an `Inset 0` and no `Hidden`, the user opened and closed it in the shell)
            let up = st.visible_px.is_some() || st.shown_at.is_some_and(|t| t.elapsed() < self.cfg.keyboard_show_pending);
            match st.shown.clone() {
                Some((old_app, old_purpose)) if up => {
                    let (app, purpose) = self.current_app(&st);
                    if app != old_app || purpose != old_purpose {
                        st.shown = Some((app.clone(), purpose));
                        st.shown_at = Some(Instant::now());
                        Some((app, purpose))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some((app, purpose)) = reshow {
            self.send_show(&app, purpose);
        }
    }

    fn unbind_input(&self) {
        lock(&self.st).input = None;
    }

    fn finish_input(&self, t: Option<InputToken>) {
        let mut st = lock(&self.st);
        if t.is_none() || st.input.as_ref().map(|i| Some(i.token)) == Some(t) {
            st.input = None;
        }
    }

    fn show(&self, _reason: ShowHideReason, _tracker: Option<rbime::TrackerToken>) {
        let (app, purpose) = {
            let mut st = lock(&self.st);
            let (app, purpose) = self.current_app(&st);
            st.shown = Some((app.clone(), purpose));
            st.shown_at = Some(Instant::now());
            st.show_gen += 1;
            (app, purpose)
        };
        self.send_show(&app, purpose);
        self.retry_show_until_up();
    }

    fn hide(&self, _reason: ShowHideReason, _tracker: Option<rbime::TrackerToken>) {
        let (app, token) = {
            let mut st = lock(&self.st);
            let app = st.shown.take().map(|s| s.0).unwrap_or_else(|| self.cfg.app_id_prefix.clone());
            st.shown_at = None;
            st.show_gen += 1;
            st.visible_px = None;
            (app, st.ime_token)
        };
        self.send_hide(&app);
        // the shell answers with `Inset(0)`, but a keyboard that never came up would never say so: the core is told now
        if let (Some(core), Some(t)) = (self.core(), token) {
            core.window_hidden(t);
        }
    }

    fn input_connection_result(&self, request: RequestId, result: &IcResult) {
        if let Some(tx) = lock(&self.st).waiters.remove(&request.0) {
            let _ = tx.send(result.clone());
        }
    }
}

// =============================================================================================
// com.rubisco.Android.Ime
// =============================================================================================

struct ImeObject(std::sync::Weak<KeyboardBridge>);

const IME_XML: &str = r#"<interface name="com.rubisco.Android.Ime">
  <method name="CommitText"><arg type="s" name="app_id" direction="in"/><arg type="s" name="text" direction="in"/><arg type="i" name="new_cursor_position" direction="in"/><arg type="b" direction="out"/></method>
  <method name="SetComposingText"><arg type="s" name="app_id" direction="in"/><arg type="s" name="text" direction="in"/><arg type="i" name="new_cursor_position" direction="in"/><arg type="b" direction="out"/></method>
  <method name="FinishComposingText"><arg type="s" name="app_id" direction="in"/><arg type="b" direction="out"/></method>
  <method name="DeleteSurroundingText"><arg type="s" name="app_id" direction="in"/><arg type="i" name="before" direction="in"/><arg type="i" name="after" direction="in"/><arg type="b" direction="out"/></method>
  <method name="SendKeyEvent"><arg type="s" name="app_id" direction="in"/><arg type="u" name="action" direction="in"/><arg type="u" name="key_code" direction="in"/><arg type="u" name="meta_state" direction="in"/><arg type="b" direction="out"/></method>
  <method name="PerformEditorAction"><arg type="s" name="app_id" direction="in"/><arg type="i" name="action_code" direction="in"/><arg type="b" direction="out"/></method>
  <method name="Enter"><arg type="s" name="app_id" direction="in"/><arg type="b" direction="out"/></method>
  <method name="SetSelection"><arg type="s" name="app_id" direction="in"/><arg type="i" name="start" direction="in"/><arg type="i" name="end" direction="in"/><arg type="b" direction="out"/></method>
  <method name="GetSurroundingText"><arg type="s" name="app_id" direction="in"/><arg type="i" name="before" direction="in"/><arg type="i" name="after" direction="in"/><arg type="b" name="ok" direction="out"/><arg type="s" name="text" direction="out"/><arg type="i" name="selection_start" direction="out"/><arg type="i" name="selection_end" direction="out"/><arg type="i" name="offset" direction="out"/></method>
</interface>
"#;

impl ObjectHandler for ImeObject {
    fn introspect(&self) -> String {
        IME_XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        let kb = self.0.upgrade().ok_or_else(|| MethodError::failed("shutting down"))?;
        if c.interface.as_deref().is_some_and(|i| i != OWN_IME_IFACE) {
            return Err(MethodError::unknown_method(c.member.as_deref().unwrap_or("")));
        }
        if kb.cfg.verify_sender {
            let owner = kb.bus.upgrade().and_then(|b| b.owner_of(&kb.cfg.shell_name));
            if c.sender.is_none() || c.sender != owner {
                return Err(MethodError::access_denied("only the shell may type"));
            }
        }
        let b = &c.body;
        let s = |i: usize| b.get(i).and_then(Value::as_str).map(str::to_string);
        let n = |i: usize| b.get(i).and_then(Value::as_i32);
        let u = |i: usize| b.get(i).and_then(Value::as_u32);
        let bad = || MethodError::invalid_args(format!("bad arguments for {}", c.member.as_deref().unwrap_or("")));
        match c.member.as_deref().unwrap_or("") {
            "CommitText" => kb.ic(&s(0).ok_or_else(bad)?, IcCall::CommitText { text: s(1).ok_or_else(bad)?, new_cursor_position: n(2).ok_or_else(bad)?, attribute: None }),
            "SetComposingText" => kb.ic(&s(0).ok_or_else(bad)?, IcCall::SetComposingText { text: s(1).ok_or_else(bad)?, new_cursor_position: n(2).ok_or_else(bad)?, attribute: None }),
            "FinishComposingText" => kb.ic(&s(0).ok_or_else(bad)?, IcCall::FinishComposingText),
            "DeleteSurroundingText" => {
                kb.ic(&s(0).ok_or_else(bad)?, IcCall::DeleteSurroundingTextInCodePoints { before_length: n(1).ok_or_else(bad)?.clamp(0, 1000), after_length: n(2).ok_or_else(bad)?.clamp(0, 1000) })
            }
            "SendKeyEvent" => {
                let mut ev = KeyEvent::soft(u(1).ok_or_else(bad)? as i32, u(2).ok_or_else(bad)? as i32, uptime_ms());
                ev.meta_state = u(3).ok_or_else(bad)? as i32;
                kb.ic(&s(0).ok_or_else(bad)?, IcCall::SendKeyEvent { event: ev })
            }
            "PerformEditorAction" => kb.ic(&s(0).ok_or_else(bad)?, IcCall::PerformEditorAction { action_code: n(1).ok_or_else(bad)? }),
            "Enter" => kb.enter(&s(0).ok_or_else(bad)?),
            "SetSelection" => kb.ic(&s(0).ok_or_else(bad)?, IcCall::SetSelection { start: n(1).ok_or_else(bad)?, end: n(2).ok_or_else(bad)? }),
            "GetSurroundingText" => kb.surrounding(&s(0).ok_or_else(bad)?, n(1).ok_or_else(bad)?, n(2).ok_or_else(bad)?),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purposes_match_bridge_ime() {
        assert_eq!(purpose_of(0x1), "normal"); // TYPE_CLASS_TEXT
        assert_eq!(purpose_of(0x1 | 0x20), "email");
        assert_eq!(purpose_of(0x1 | 0xd0), "email");
        assert_eq!(purpose_of(0x1 | 0x10), "url");
        assert_eq!(purpose_of(0x1 | 0x80), "password");
        assert_eq!(purpose_of(0x1 | 0x90), "password");
        assert_eq!(purpose_of(0x1 | 0xe0), "password");
        assert_eq!(purpose_of(0x2), "number");
        assert_eq!(purpose_of(0x2 | 0x10), "password");
        assert_eq!(purpose_of(0x3), "phone");
        assert_eq!(purpose_of(0x4), "number");
        assert_eq!(purpose_of(0), "normal");
    }
}
