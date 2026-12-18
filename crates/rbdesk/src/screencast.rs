//! Screen capture: Android's `MediaProjection` (the `media_projection` service) <-> the `org.freedesktop.portal.ScreenCast` portal.
//!
//! **Contract only** (docs/core/desktop-bridges.md section 5): an app that asks for a projection (`MediaProjectionManager
//! .createScreenCaptureIntent()`) is answered by the shell's consent dialog on Android; on a desktop the equivalent is the portal's
//! `CreateSession` -> `SelectSources` -> `Start` (a PipeWire stream node, handed over with `OpenPipeWireRemote`, a file descriptor).
//! The hand-written D-Bus client has no descriptor passing yet, so the stream itself is not wired: [`ScreenCastBridge::request`] walks the
//! portal dialogs (so the user's decision is real) and then answers [`Outcome::NoStream`]; with no portal (a bare Rubisco session, a
//! sandbox without the bus) it answers [`Outcome::Unavailable`] at once. Both are clean denials: the service answers the app with
//! `RESULT_CANCELED`-style "not granted" and never hangs.
//!
//! The screenshot key belongs to the shell: it grabs the output (wlroots `ext-image-copy-capture`) itself and needs nothing from here.

use std::time::Duration;

use rbshell::dbus::{Bus, DbusError, Message, Value};

pub const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// no portal on the bus (or no bus): nothing to ask
    Unavailable,
    /// the user (or the portal's policy) said no
    Denied,
    /// the user said yes, but the PipeWire stream cannot be handed to Android (no descriptor passing)
    NoStream,
}

pub trait ScreenCastBridge: Send + Sync {
    fn request(&self, package: &str) -> Outcome;
}

/// Always `Unavailable` (the default of a session without the portal).
pub struct NoScreenCast;

impl ScreenCastBridge for NoScreenCast {
    fn request(&self, _package: &str) -> Outcome {
        Outcome::Unavailable
    }
}

/// Talks to the portal on the session bus. `Start` is answered through a `Request` object's `Response` signal; this walks it with
/// the `handle_token` convention and a deadline.
pub struct PortalScreenCast {
    pub bus: Bus,
    pub timeout: Duration,
}

impl PortalScreenCast {
    pub fn new(bus: Bus) -> PortalScreenCast {
        PortalScreenCast { bus, timeout: Duration::from_secs(120) }
    }

    fn portal_present(&self) -> bool {
        self.bus.get_name_owner(PORTAL_NAME).ok().flatten().is_some()
    }

    /// Calls a portal method that answers with a `Request` and returns the `(response code, results)` of its `Response`.
    fn request_call(&self, member: &str, mut body: Vec<Value>, token: &str) -> Result<u32, DbusError> {
        let sender = self.bus.unique_name().unwrap_or_default().trim_start_matches(':').replace('.', "_");
        let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let sub = self.bus.subscribe(rbshell::dbus::MatchRule::signal("org.freedesktop.portal.Request", "Response").path(&req_path), move |m| {
            if let Some(Value::U32(c)) = m.body.first() {
                let _ = tx.send(*c);
            }
        });
        let mut m = Message::method_call(PORTAL_NAME, PORTAL_PATH, SCREENCAST_IFACE, member);
        m.body = std::mem::take(&mut body);
        let r = self.bus.call(m, Some(Duration::from_secs(10)));
        let out = match r {
            Ok(_) => rx.recv_timeout(self.timeout).map_err(|_| DbusError::Timeout),
            Err(e) => Err(e),
        };
        self.bus.unsubscribe(sub);
        out
    }
}

impl ScreenCastBridge for PortalScreenCast {
    fn request(&self, package: &str) -> Outcome {
        if !self.bus.is_connected() || !self.portal_present() {
            return Outcome::Unavailable;
        }
        let tok = |s: &str| format!("rb_{}_{}", package.replace('.', "_"), s);
        // CreateSession(a{sv}): the session handle comes back in the Response's results; the Request's response code is what we need here
        let opts = |kv: Vec<(&str, Value)>| Value::dict_sv(kv);
        let create = self.request_call("CreateSession", vec![opts(vec![("handle_token", Value::s(tok("c"))), ("session_handle_token", Value::s(tok("s")))])], &tok("c"));
        match create {
            Ok(0) => {}
            Ok(_) => return Outcome::Denied,
            Err(DbusError::NotConnected) => return Outcome::Unavailable,
            Err(_) => return Outcome::Unavailable,
        }
        let sender = self.bus.unique_name().unwrap_or_default().trim_start_matches(':').replace('.', "_");
        let session = format!("/org/freedesktop/portal/desktop/session/{sender}/{}", tok("s"));
        let select = self.request_call("SelectSources", vec![Value::ObjectPath(session.clone()), opts(vec![("handle_token", Value::s(tok("sel"))), ("types", Value::u(1 | 2))])], &tok("sel"));
        if !matches!(select, Ok(0)) {
            return Outcome::Denied;
        }
        match self.request_call("Start", vec![Value::ObjectPath(session), Value::s(""), opts(vec![("handle_token", Value::s(tok("st")))])], &tok("st")) {
            Ok(0) => Outcome::NoStream,
            _ => Outcome::Denied,
        }
    }
}
