//! Test support: a PRIVATE session bus (its own `dbus-daemon` in a temp directory, never the user's), polling
//! helpers, and a recording fake of the Rubisco shell's D-Bus side.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub struct PrivateBus {
    pub dir: PathBuf,
    pub address: String,
    child: Option<Child>,
    conf: PathBuf,
}

/// `let p = private_bus!();` : a private bus, or skip the test (inside the rootless VM runner there is no `dbus-daemon`;
/// run these tests on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell`).
#[macro_export]
macro_rules! private_bus {
    () => {
        match $crate::common::PrivateBus::try_start() {
            Some(b) => b,
            None => return,
        }
    };
}

impl PrivateBus {
    pub fn try_start() -> Option<PrivateBus> {
        if std::env::var_os("RBVM").is_some() && std::env::var_os("RB_SHELL_BUS_IN_VM").is_none() {
            eprintln!("SKIPPED: no dbus-daemon inside the VM runner; run with CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env (or RBVM_ADD=/usr/bin/dbus-daemon RB_SHELL_BUS_IN_VM=1)");
            return None;
        }
        Some(PrivateBus::start())
    }

    pub fn start() -> PrivateBus {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        // a SHORT path: dbus-daemon refuses socket names over ~100 bytes (the project path is long)
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/d");
        std::fs::create_dir_all(&base).unwrap();
        let dir = base.canonicalize().unwrap().join(format!("{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("bus");
        let conf = dir.join("bus.conf");
        std::fs::write(
            &conf,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                sock.display()
            ),
        )
        .unwrap();
        let mut b = PrivateBus { dir, address: format!("unix:path={}", sock.display()), child: None, conf };
        b.spawn();
        b
    }

    fn spawn(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("bus"));
        let mut child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", self.conf.display()))
            .arg("--nofork")
            .arg("--print-address=1")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon must be installed to run these tests");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("unix:"), "dbus-daemon printed {line:?}");
        self.child = Some(child);
    }

    /// Kills the daemon (every client sees the connection drop) and starts a new one on the same socket.
    pub fn restart(&mut self) {
        self.kill();
        std::thread::sleep(Duration::from_millis(150));
        self.spawn();
    }

    pub fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Polls `f` every 5 ms until it returns `Some` (or 10 s pass: panic).
pub fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn which(tool: &str) -> bool {
    Command::new("sh").arg("-c").arg(format!("command -v {tool}")).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

// =============================================================================================
// A fake of the Rubisco shell's D-Bus side
// =============================================================================================

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbshell::dbus::*;

#[derive(Debug, Clone)]
pub struct Call {
    pub path: String,
    pub iface: String,
    pub member: String,
    pub body: Vec<Value>,
    pub sender: Option<String>,
}

impl Call {
    pub fn s(&self, i: usize) -> String {
        self.body[i].as_str().unwrap().to_string()
    }
}

#[derive(Default)]
struct Inner {
    calls: Mutex<Vec<Call>>,
    next_id: AtomicU32,
    /// notification id -> the last Notify body
    notifs: Mutex<HashMap<u32, Vec<Value>>>,
    /// make `Notify` fail (to see the bridge cope)
    fail_notify: std::sync::atomic::AtomicBool,
}

pub struct FakeShell {
    pub bus: Bus,
    inner: Arc<Inner>,
}

struct Obj(Arc<Inner>);

impl ObjectHandler for Obj {
    fn call(&self, c: &Message) -> MethodResult {
        let call = Call {
            path: c.path.clone().unwrap_or_default(),
            iface: c.interface.clone().unwrap_or_default(),
            member: c.member.clone().unwrap_or_default(),
            body: c.body.clone(),
            sender: c.sender.clone(),
        };
        let member = call.member.clone();
        self.0.calls.lock().unwrap().push(call);
        match member.as_str() {
            "Notify" => {
                if self.0.fail_notify.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(MethodError::failed("notify refused"));
                }
                let replaces = c.body[1].as_u32().unwrap();
                let id = if replaces != 0 { replaces } else { self.0.next_id.fetch_add(1, Ordering::SeqCst) + 1 };
                self.0.notifs.lock().unwrap().insert(id, c.body.clone());
                Ok(vec![Value::u(id)])
            }
            "CloseNotification" => {
                self.0.notifs.lock().unwrap().remove(&c.body[0].as_u32().unwrap());
                Ok(vec![])
            }
            "GetCapabilities" => Ok(vec![Value::strings(["body", "actions"])]),
            _ => Ok(vec![]),
        }
    }
}

impl FakeShell {
    /// Owns `com.rubisco.Shell` and `org.freedesktop.Notifications` and serves the shell's objects.
    pub fn start(address: &str) -> FakeShell {
        let bus = Bus::connect(BusConfig { label: "fakeshell".into(), ..BusConfig::with_address(address) });
        assert!(bus.wait_connected(Duration::from_secs(5)));
        let inner = Arc::new(Inner::default());
        for p in [
            "/com/rubisco/Shell/Keyboard",
            "/com/rubisco/Shell/Privacy",
            "/com/rubisco/Shell/Display",
            "/com/rubisco/Shell/Prompt",
            "/com/rubisco/Shell/StatusBar",
            "/com/rubisco/Shell/Screen",
            "/org/freedesktop/Notifications",
        ] {
            bus.export(p, Arc::new(Obj(inner.clone())));
        }
        // (the connection setup on the dispatch thread may have requested the name a moment earlier: 4 = already owner)
        for n in ["com.rubisco.Shell", "org.freedesktop.Notifications"] {
            let r = bus.request_name(n, NAME_FLAG_DO_NOT_QUEUE);
            assert!(matches!(r, Some(1) | Some(4)), "requesting {n}: {r:?}");
        }
        FakeShell { bus, inner }
    }

    pub fn calls(&self, member: &str) -> Vec<Call> {
        self.inner.calls.lock().unwrap().iter().filter(|c| c.member == member).cloned().collect()
    }

    pub fn all_calls(&self) -> Vec<Call> {
        self.inner.calls.lock().unwrap().clone()
    }

    pub fn wait_call(&self, member: &str, n: usize) -> Vec<Call> {
        wait_for(&format!("{n} call(s) of {member}"), || {
            let c = self.calls(member);
            (c.len() >= n).then_some(c)
        })
    }

    pub fn clear(&self) {
        self.inner.calls.lock().unwrap().clear();
    }

    pub fn fail_notify(&self, on: bool) {
        self.inner.fail_notify.store(on, Ordering::SeqCst);
    }

    /// The body of the notification the shell holds under `id`.
    pub fn notification(&self, id: u32) -> Option<Vec<Value>> {
        self.inner.notifs.lock().unwrap().get(&id).cloned()
    }

    pub fn notification_count(&self) -> usize {
        self.inner.notifs.lock().unwrap().len()
    }

    // ---- signals the shell sends ----
    pub fn emit_inset(&self, app_id: &str, px: u32) {
        self.bus.emit("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "Inset", vec![Value::s(app_id), Value::u(px)]).unwrap();
    }
    pub fn emit_hidden(&self, app_id: &str) {
        self.bus.emit("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "Hidden", vec![Value::s(app_id)]).unwrap();
    }
    pub fn emit_action(&self, id: u32, action: &str) {
        self.bus.emit("/org/freedesktop/Notifications", "org.freedesktop.Notifications", "ActionInvoked", vec![Value::u(id), Value::s(action)]).unwrap();
    }
    pub fn emit_closed(&self, id: u32, reason: u32) {
        self.bus.emit("/org/freedesktop/Notifications", "org.freedesktop.Notifications", "NotificationClosed", vec![Value::u(id), Value::u(reason)]).unwrap();
    }
    pub fn emit_replied(&self, id: u32, action: &str, text: &str) {
        self.bus.emit("/org/freedesktop/Notifications", "com.rubisco.Shell.Notifications", "Replied", vec![Value::u(id), Value::s(action), Value::s(text)]).unwrap();
    }

    // ---- calls the shell makes to the bridge ----
    pub fn call_android(&self, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Result<Message, DbusError> {
        self.bus.call(Message::method_call("com.rubisco.Android", path, iface, member).with_body(body), Some(Duration::from_secs(5)))
    }
}


// =============================================================================================
// A fake of logind and timedated (the SYSTEM bus's services; here on a private bus, never the real one)
// =============================================================================================

/// Owns `org.freedesktop.login1` and `org.freedesktop.timedate1`, records every call, and can make `SetTime` fail the way
/// timedated does while NTP is on.
pub struct FakeSystem {
    pub bus: Bus,
    calls: Arc<Mutex<Vec<Call>>>,
    ntp_on: Arc<std::sync::atomic::AtomicBool>,
}

struct SysObj {
    calls: Arc<Mutex<Vec<Call>>>,
    ntp_on: Arc<std::sync::atomic::AtomicBool>,
}

impl ObjectHandler for SysObj {
    fn call(&self, c: &Message) -> MethodResult {
        let member = c.member.clone().unwrap_or_default();
        self.calls.lock().unwrap().push(Call {
            path: c.path.clone().unwrap_or_default(),
            iface: c.interface.clone().unwrap_or_default(),
            member: member.clone(),
            body: c.body.clone(),
            sender: c.sender.clone(),
        });
        match member.as_str() {
            "SetTime" if self.ntp_on.load(Ordering::SeqCst) => Err(MethodError::failed("Automatic time synchronization is enabled")),
            "SetTime" | "SetTimezone" | "PowerOff" | "Reboot" => Ok(vec![]),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl FakeSystem {
    pub fn start(address: &str) -> FakeSystem {
        let bus = Bus::connect(BusConfig { label: "fakesystem".into(), ..BusConfig::with_address(address) });
        assert!(bus.wait_connected(Duration::from_secs(5)));
        let calls = Arc::new(Mutex::new(vec![]));
        let ntp_on = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for p in ["/org/freedesktop/login1", "/org/freedesktop/timedate1"] {
            bus.export(p, Arc::new(SysObj { calls: calls.clone(), ntp_on: ntp_on.clone() }));
        }
        for n in ["org.freedesktop.login1", "org.freedesktop.timedate1"] {
            let r = bus.request_name(n, NAME_FLAG_DO_NOT_QUEUE);
            assert!(matches!(r, Some(1) | Some(4)), "requesting {n}: {r:?}");
        }
        FakeSystem { bus, calls, ntp_on }
    }

    pub fn set_ntp(&self, on: bool) {
        self.ntp_on.store(on, Ordering::SeqCst);
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    pub fn wait_call(&self, member: &str, n: usize) -> Vec<Call> {
        wait_for(&format!("{n} call(s) of {member}"), || {
            let c: Vec<Call> = self.calls().into_iter().filter(|c| c.member == member).collect();
            (c.len() >= n).then_some(c)
        })
    }
}
