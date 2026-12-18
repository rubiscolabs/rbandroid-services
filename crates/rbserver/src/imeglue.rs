//! The shell's keyboard, as far as the bring-up needs it: a [`ShellKeyboard`] that logs every effect the IME service sends
//! its keyboard and plays the keyboard's side of the lifecycle (connect on `bind`, report the window visible on `show`),
//! so that `startInput` reaches the point where a real keyboard would draw.

use std::sync::{Arc, OnceLock, Weak};

use rbime::*;
use rbsvc_ime::{ImeSvc, ShellKeyboard, StartInput};

pub struct LogKeyboard {
    pub svc: OnceLock<Weak<ImeSvc>>,
    pub log: bool,
    /// What the test keyboard reports as its height once shown (`--insets-ctl` `keyboard PX`); 0 = it reports nothing (the bring-up default).
    height: std::sync::atomic::AtomicI32,
    token: std::sync::Mutex<Option<ImeToken>>,
    shown: std::sync::atomic::AtomicBool,
}

impl LogKeyboard {
    pub fn new(log: bool) -> Arc<LogKeyboard> {
        Arc::new(LogKeyboard { svc: OnceLock::new(), log, height: Default::default(), token: Default::default(), shown: Default::default() })
    }

    /// Plays the shell's keyboard of `px` pixels: it reports itself visible with that height whenever the IME is shown (and now, when it
    /// already is), hidden at `px` 0. The IME inset apps see follows (`Keyboard.Inset` of the real shell does the same).
    pub fn set_height(&self, px: i32) {
        use std::sync::atomic::Ordering::SeqCst;
        self.height.store(px, SeqCst);
        self.say(format!("test keyboard height {px} (shown {})", self.shown.load(SeqCst)));
        self.report();
    }

    fn report(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let (Some(svc), Some(token)) = (self.svc(), *self.token.lock().unwrap_or_else(|e| e.into_inner())) else { return };
        let h = self.height.load(SeqCst);
        if self.shown.load(SeqCst) && h > 0 {
            let _ = svc.ime_window_visible(token, h);
        } else if h == 0 {
            let _ = svc.ime_window_hidden(token);
        }
    }
    fn say(&self, m: String) {
        if self.log {
            eprintln!("rbserver: ime: {m}");
        }
    }
    fn svc(&self) -> Option<Arc<ImeSvc>> {
        self.svc.get().and_then(|w| w.upgrade())
    }
}

impl ShellKeyboard for LogKeyboard {
    fn bind(&self, token: ImeToken, method_id: &str, display: DisplayId) {
        self.say(format!("bind token={token:?} method={method_id} display={display}"));
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
        if let Some(s) = self.svc() {
            s.ime_connected(token);
        }
    }
    fn initialize(&self, token: ImeToken, display: DisplayId, nav: i32) {
        self.say(format!("initialize token={token:?} display={display} nav={nav}"));
    }
    fn bind_input(&self, uid: i32, pid: i32, _fallback: ConnectionId) {
        self.say(format!("bind_input client uid={uid} pid={pid}"));
    }
    fn start_input(&self, i: &StartInput) {
        self.say(format!(
            "START_INPUT input={:?} restarting={} client uid={} pid={} editor package={:?} inputType={:#x} imeOptions={:#x}",
            i.input_token, i.restarting, i.client_uid, i.client_pid, i.editor_info.package_name, i.editor_info.input_type, i.editor_info.ime_options
        ));
    }
    fn finish_input(&self, t: Option<InputToken>) {
        self.say(format!("finish_input {t:?}"));
    }
    fn show(&self, reason: ShowHideReason, _t: Option<TrackerToken>) {
        self.say(format!("SHOW keyboard ({reason:?})"));
        self.shown.store(true, std::sync::atomic::Ordering::SeqCst);
        self.report();
    }
    fn hide(&self, reason: ShowHideReason, _t: Option<TrackerToken>) {
        self.say(format!("hide keyboard ({reason:?})"));
        self.shown.store(false, std::sync::atomic::Ordering::SeqCst);
        let (svc, token) = (self.svc(), *self.token.lock().unwrap_or_else(|e| e.into_inner()));
        if let (Some(svc), Some(token)) = (svc, token) {
            if self.height.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                let _ = svc.ime_window_hidden(token);
            }
        }
    }
    fn invalidate_input(&self, _e: &EditorInfo, c: ConnectionId, session_id: i32) {
        self.say(format!("invalidate_input conn={c:?} session={session_id}"));
    }
    fn ime_window_status(&self, display: DisplayId, vis: i32, back: i32, switcher: bool) {
        self.say(format!("ime_window_status display={display} vis={vis} back={back} switcher={switcher}"));
    }
}
