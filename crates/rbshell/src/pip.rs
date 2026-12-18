//! `com.rubisco.Android.Pip`: the controls of the picture-in-picture window, served for the shell
//! (docs/core/rbshell.md "Picture-in-picture"). The shell draws the small always-on-top window from the hints
//! `Display.SetWindowHints(<app id>.pip, {pip: true, ...})` (see `WindowBridge::pip_hints`) and calls back here when the user
//! presses *expand*, *close* or one of the app's actions, or moves / resizes the window.
//!
//! Every call is accepted only from the shell (the owner of `com.rubisco.Shell`, `ShellConfig::verify_sender`): another process of
//! the user must not be able to fire an app's `PendingIntent`s or close its window.

use std::sync::Arc;

use rbsvc_task::TaskService;

use crate::config::ShellConfig;
use crate::dbus::{Message, MethodError, MethodResult, ObjectHandler, Value, WeakBus};
use crate::windows::WindowBridge;

pub const PIP_PATH: &str = "/com/rubisco/Android/Pip";
pub const PIP_IFACE: &str = "com.rubisco.Android.Pip";
/// `InvokeAction`'s index for the app's own `closeAction`.
pub const CLOSE_ACTION: u32 = u32::MAX;

pub struct PipObject {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    windows: Arc<WindowBridge>,
    task: TaskService,
}

impl PipObject {
    pub fn new(cfg: Arc<ShellConfig>, bus: WeakBus, windows: Arc<WindowBridge>, task: TaskService) -> PipObject {
        PipObject { cfg, bus, windows, task }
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
}

const PIP_XML: &str = r#"<interface name="com.rubisco.Android.Pip">
  <method name="Expand"><arg type="s" name="app_id" direction="in"/><arg type="b" name="done" direction="out"/></method>
  <method name="Close"><arg type="s" name="app_id" direction="in"/><arg type="b" name="done" direction="out"/></method>
  <method name="InvokeAction"><arg type="s" name="app_id" direction="in"/><arg type="u" name="index" direction="in"/><arg type="b" name="done" direction="out"/></method>
  <method name="SetBounds"><arg type="s" name="app_id" direction="in"/><arg type="i" name="x" direction="in"/><arg type="i" name="y" direction="in"/><arg type="i" name="w" direction="in"/><arg type="i" name="h" direction="in"/><arg type="b" name="done" direction="out"/></method>
  <method name="SetStashed"><arg type="s" name="app_id" direction="in"/><arg type="b" name="stashed" direction="in"/><arg type="b" name="done" direction="out"/></method>
</interface>
"#;

impl ObjectHandler for PipObject {
    fn introspect(&self) -> String {
        PIP_XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        if !self.trusted(c) {
            return Err(MethodError::failed("only the shell may control the picture-in-picture window"));
        }
        let app_id = c.body.first().and_then(Value::as_str).ok_or_else(|| MethodError::invalid_args("app_id (s)"))?;
        let Some(task) = self.windows.pip_task_of(app_id) else {
            // not (or no longer) a picture-in-picture window: nothing was done
            return Ok(vec![Value::b(false)]);
        };
        let int = |i: usize| c.body.get(i).and_then(Value::as_i32).ok_or_else(|| MethodError::invalid_args("integer argument expected"));
        let done = match c.member.as_deref().unwrap_or("") {
            "Expand" => self.task.pip_expand(task),
            "Close" => self.task.pip_close(task),
            "InvokeAction" => {
                let idx = c.body.get(1).and_then(Value::as_u32).ok_or_else(|| MethodError::invalid_args("index (u)"))?;
                self.task.pip_invoke_action(task, idx)
            }
            "SetBounds" => {
                let (x, y, w, h) = (int(1)?, int(2)?, int(3)?, int(4)?);
                if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
                    return Err(MethodError::invalid_args("size out of range"));
                }
                self.task.pip_set_bounds(task, [x, y, x + w, y + h])
            }
            "SetStashed" => {
                let s = c.body.get(1).and_then(|v| match v {
                    Value::Bool(b) => Some(*b),
                    Value::Variant(x) => match **x {
                        Value::Bool(b) => Some(b),
                        _ => None,
                    },
                    _ => None,
                });
                self.task.pip_set_stashed(task, s.ok_or_else(|| MethodError::invalid_args("stashed (b)"))?)
            }
            other => return Err(MethodError::unknown_method(other)),
        };
        Ok(vec![Value::b(done)])
    }
}
