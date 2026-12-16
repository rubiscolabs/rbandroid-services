//! The shell's keyboard, as far as the bring-up needs it: a [`ShellKeyboard`] that logs every effect the IME service sends
//! its keyboard and plays the keyboard's side of the lifecycle (connect on `bind`, report the window visible on `show`),
//! so that `startInput` reaches the point where a real keyboard would draw.

use std::sync::{Arc, OnceLock, Weak};

use rbime::*;
use rbsvc_ime::{ImeSvc, ShellKeyboard, StartInput};

pub struct LogKeyboard {
    pub svc: OnceLock<Weak<ImeSvc>>,
    pub log: bool,
}

impl LogKeyboard {
    pub fn new(log: bool) -> Arc<LogKeyboard> {
        Arc::new(LogKeyboard { svc: OnceLock::new(), log })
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
    }
    fn hide(&self, reason: ShowHideReason, _t: Option<TrackerToken>) {
        self.say(format!("hide keyboard ({reason:?})"));
    }
    fn invalidate_input(&self, _e: &EditorInfo, c: ConnectionId, session_id: i32) {
        self.say(format!("invalidate_input conn={c:?} session={session_id}"));
    }
    fn ime_window_status(&self, display: DisplayId, vis: i32, back: i32, switcher: bool) {
        self.say(format!("ime_window_status display={display} vis={vis} back={back} switcher={switcher}"));
    }
}
