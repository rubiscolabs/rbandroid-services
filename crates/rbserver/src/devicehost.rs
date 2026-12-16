//! The phone's [`DeviceHost`]: what Android's power service, battery service and alarm manager ask of the machine, done with the
//! host's own services (`RB_DEVICE_HOST=logind`). The default (`log`) is [`LogDeviceHost`]: nothing is performed, so a VM, the
//! stage scripts and every test stay harmless.
//!
//! | `DeviceHost` call | with `RB_DEVICE_HOST=logind` |
//! |---|---|
//! | `reboot(reason, safe_mode, confirm)` | `org.freedesktop.login1.Manager.Reboot(false)` on the system bus, for no reason / `userrequested` / `restart`; recovery, bootloader, fastboot, sideload, userspace, safe mode: refused (logged) |
//! | `shutdown`, `request_shutdown` (critical battery) | `PowerOff(false)` |
//! | `set_time(ms)` | `org.freedesktop.timedate1.SetTime(ms * 1000, false, false)`; refused while NTP is on (timedated says so: no `TIME_SET` is then broadcast) |
//! | `set_time_zone(tz)` | `SetTimezone(tz, false)` |
//! | `set_screen_state(state)` | a **request** to the shell, `com.rubisco.Shell.Screen.RequestState("on"|"dim"|"off")` (session bus; needs `--shell-bus`), subject to `RB_DEVICE_SCREEN` below |
//! | `set_interactive`, `cpu_wake_lock` | logged only (the shell owns the lock screen; `Inhibit` needs fd passing and the image owns the suspend policy) |
//!
//! `RB_DEVICE_SCREEN` (how far Android's screen policy is believed): `wake` (default) forwards only `On`, `full` forwards `On`, `Dim`
//! and `Off`, `none` forwards nothing. Why `wake` is the default: Android's power core puts the screen to sleep when *it* has seen no user
//! activity for its timeout, and while the user works in a native Rubisco app it sees none; honouring that `Off` would blank the phone
//! under the user's fingers. Waking for an alarm or an incoming call is what Android is right about.
//!
//! `RB_DEVICE_BUS` overrides the system bus address (`DBUS_SYSTEM_BUS_ADDRESS`, else `unix:path=/run/dbus/system_bus_socket`): inside
//! the Android root the socket has to be bind-mounted, and polkit has to let rbserver's user do `login1.power-off` / `reboot` and
//! `timedate1.*` (the image's `50-rubisco-admin.rules` covers an active local `wheel` session only).

use std::sync::{Arc, OnceLock};

use rbmisc::power::ScreenState;
use rbshell::device::{DeviceConfig, SystemDevice};
use rbshell::statusbar::ScreenRequest;

use crate::effectglue::{DeviceHost, LogDeviceHost};

fn log(m: impl AsRef<str>) {
    eprintln!("rbserver: device: {}", m.as_ref());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Log,
    Logind,
}

/// `RB_DEVICE_HOST`: `logind` or `log` (default). An unknown value is `log`.
pub fn parse_kind(v: Option<&str>) -> HostKind {
    match v.map(str::trim) {
        Some("logind") => HostKind::Logind,
        None | Some("") | Some("log") => HostKind::Log,
        Some(other) => {
            log(format!("RB_DEVICE_HOST={other:?} is not log|logind: using log"));
            HostKind::Log
        }
    }
}

pub fn kind_from_env() -> HostKind {
    parse_kind(std::env::var("RB_DEVICE_HOST").ok().as_deref())
}

/// How far Android's `set_screen_state` is believed (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenPolicy {
    /// Only `On`.
    Wake,
    /// `On`, `Dim`, `Off`.
    Full,
    /// Nothing.
    None,
}

pub fn parse_screen_policy(v: Option<&str>) -> ScreenPolicy {
    match v.map(str::trim) {
        Some("full") => ScreenPolicy::Full,
        Some("none") => ScreenPolicy::None,
        None | Some("") | Some("wake") => ScreenPolicy::Wake,
        Some(other) => {
            log(format!("RB_DEVICE_SCREEN={other:?} is not wake|full|none: using wake"));
            ScreenPolicy::Wake
        }
    }
}

/// Whoever can put the shell's screen in a state (the shell bridge).
pub trait ScreenControl: Send + Sync {
    fn request(&self, state: ScreenRequest);
}

impl ScreenControl for rbshell::ShellBridge {
    fn request(&self, state: ScreenRequest) {
        self.request_screen(state)
    }
}

/// The machine's own services (logind, timedated): [`SystemDevice`], or a recording fake in the tests.
pub trait SystemOps: Send + Sync {
    fn reboot(&self, reason: Option<&str>, safe_mode: bool) -> Result<(), String>;
    fn shutdown(&self);
    fn set_time(&self, millis: i64) -> Result<(), String>;
    fn set_time_zone(&self, tz: &str) -> Result<(), String>;
}

impl SystemOps for SystemDevice {
    fn reboot(&self, reason: Option<&str>, safe_mode: bool) -> Result<(), String> {
        SystemDevice::reboot(self, reason, safe_mode)
    }
    fn shutdown(&self) {
        SystemDevice::shutdown(self)
    }
    fn set_time(&self, millis: i64) -> Result<(), String> {
        self.timedate.set_time(millis)
    }
    fn set_time_zone(&self, tz: &str) -> Result<(), String> {
        self.timedate.set_time_zone(tz)
    }
}

/// The phone's host: logind and timedated for the machine, the shell for the screen.
pub struct SystemDeviceHost {
    pub ops: Arc<dyn SystemOps>,
    pub screen: Option<Arc<dyn ScreenControl>>,
    pub policy: ScreenPolicy,
}

impl DeviceHost for SystemDeviceHost {
    fn set_screen_state(&self, state: ScreenState) {
        let req = match state {
            ScreenState::On => ScreenRequest::On,
            ScreenState::Dim => ScreenRequest::Dim,
            ScreenState::Off => ScreenRequest::Off,
        };
        let forward = match self.policy {
            ScreenPolicy::Full => true,
            ScreenPolicy::Wake => req == ScreenRequest::On,
            ScreenPolicy::None => false,
        };
        match (&self.screen, forward) {
            (Some(s), true) => {
                log(format!("screen {} requested from the shell", req.as_str()));
                s.request(req);
            }
            (None, true) => log(format!("screen {} (no shell to ask)", req.as_str())),
            (_, false) => log(format!("screen {} (not forwarded: RB_DEVICE_SCREEN={:?})", req.as_str(), self.policy)),
        }
    }
    fn set_interactive(&self, interactive: bool) {
        log(format!("interactive={interactive}"));
    }
    fn reboot(&self, reason: Option<&str>, safe_mode: bool, confirm: bool) {
        log(format!("reboot reason={reason:?} safe_mode={safe_mode} confirm={confirm}"));
        if let Err(e) = self.ops.reboot(reason, safe_mode) {
            log(format!("reboot not performed: {e}"));
        }
    }
    fn shutdown(&self, reason: Option<&str>, confirm: bool) {
        log(format!("shutdown reason={reason:?} confirm={confirm}"));
        self.ops.shutdown();
    }
    fn request_shutdown(&self, reason: i32) {
        log(format!("shutdown requested by the battery service, reason {reason}"));
        self.ops.shutdown();
    }
    fn set_time(&self, millis: i64) -> Result<(), String> {
        self.ops.set_time(millis).inspect_err(|e| log(format!("set time {millis}: {e}")))
    }
    fn set_time_zone(&self, tz: &str) -> Result<(), String> {
        self.ops.set_time_zone(tz).inspect_err(|e| log(format!("set time zone {tz}: {e}")))
    }
}

// ---- process-wide composition ---------------------------------------------------------------------------------

static DEVICE: OnceLock<Arc<SystemDevice>> = OnceLock::new();
static SCREEN: OnceLock<Arc<dyn ScreenControl>> = OnceLock::new();

/// The system bus clients (one connection for logind and timedated), connected on first use.
pub fn system_device() -> Arc<SystemDevice> {
    DEVICE
        .get_or_init(|| {
            let mut cfg = DeviceConfig::default();
            cfg.bus_address = std::env::var("RB_DEVICE_BUS").ok().filter(|v| !v.is_empty());
            Arc::new(SystemDevice::new(cfg))
        })
        .clone()
}

/// Plugs the screen's owner (before [`host`] is called by `effectglue::wire`; `shellglue::wire_hosts` does it).
pub fn set_screen(s: Arc<dyn ScreenControl>) {
    let _ = SCREEN.set(s);
}

/// The host `effectglue::wire` installs: `RB_DEVICE_HOST`.
pub fn host() -> Arc<dyn DeviceHost> {
    match kind_from_env() {
        HostKind::Log => Arc::new(LogDeviceHost),
        HostKind::Logind => {
            let policy = parse_screen_policy(std::env::var("RB_DEVICE_SCREEN").ok().as_deref());
            log(format!("host: logind / timedated on the system bus, screen {:?}{}", policy, if SCREEN.get().is_some() { " (through the shell)" } else { " (no shell: not forwarded)" }));
            Arc::new(SystemDeviceHost { ops: system_device(), screen: SCREEN.get().cloned(), policy })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl Rec {
        fn push(&self, s: String) {
            self.0.lock().unwrap().push(s);
        }
        fn all(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    impl SystemOps for Rec {
        fn reboot(&self, reason: Option<&str>, safe_mode: bool) -> Result<(), String> {
            self.push(format!("reboot {reason:?} {safe_mode}"));
            if safe_mode { Err("no safe mode".into()) } else { Ok(()) }
        }
        fn shutdown(&self) {
            self.push("shutdown".into());
        }
        fn set_time(&self, millis: i64) -> Result<(), String> {
            self.push(format!("set_time {millis}"));
            if millis < 0 { Err("ntp".into()) } else { Ok(()) }
        }
        fn set_time_zone(&self, tz: &str) -> Result<(), String> {
            self.push(format!("set_time_zone {tz}"));
            Ok(())
        }
    }
    impl ScreenControl for Rec {
        fn request(&self, s: ScreenRequest) {
            self.push(format!("screen {}", s.as_str()));
        }
    }

    fn host_with(policy: ScreenPolicy, shell: bool) -> (SystemDeviceHost, Arc<Rec>, Arc<Rec>) {
        let (ops, screen) = (Arc::new(Rec::default()), Arc::new(Rec::default()));
        let h = SystemDeviceHost { ops: ops.clone(), screen: shell.then(|| screen.clone() as Arc<dyn ScreenControl>), policy };
        (h, ops, screen)
    }

    #[test]
    fn the_environment_names_the_host_and_the_screen_policy() {
        assert_eq!(parse_kind(None), HostKind::Log);
        assert_eq!(parse_kind(Some("")), HostKind::Log);
        assert_eq!(parse_kind(Some("log")), HostKind::Log);
        assert_eq!(parse_kind(Some("logind")), HostKind::Logind);
        assert_eq!(parse_kind(Some("systemd")), HostKind::Log);
        assert_eq!(parse_screen_policy(None), ScreenPolicy::Wake);
        assert_eq!(parse_screen_policy(Some("full")), ScreenPolicy::Full);
        assert_eq!(parse_screen_policy(Some("none")), ScreenPolicy::None);
        assert_eq!(parse_screen_policy(Some("x")), ScreenPolicy::Wake);
    }

    #[test]
    fn the_default_screen_policy_forwards_only_wake_ups() {
        let (h, _, screen) = host_with(ScreenPolicy::Wake, true);
        h.set_screen_state(ScreenState::Off);
        h.set_screen_state(ScreenState::Dim);
        h.set_screen_state(ScreenState::On);
        assert_eq!(screen.all(), ["screen on"]);
    }

    #[test]
    fn the_full_policy_forwards_everything_and_none_nothing() {
        let (h, _, screen) = host_with(ScreenPolicy::Full, true);
        for s in [ScreenState::Dim, ScreenState::Off, ScreenState::On] {
            h.set_screen_state(s);
        }
        assert_eq!(screen.all(), ["screen dim", "screen off", "screen on"]);
        let (h, _, screen) = host_with(ScreenPolicy::None, true);
        h.set_screen_state(ScreenState::On);
        assert!(screen.all().is_empty());
        // no shell at all: no panic
        let (h2, _, _) = host_with(ScreenPolicy::Full, false);
        h2.set_screen_state(ScreenState::Off);
        let _ = h;
    }

    #[test]
    fn power_and_clock_go_to_the_machine() {
        let (h, ops, _) = host_with(ScreenPolicy::Wake, false);
        h.reboot(None, false, false);
        h.reboot(Some("recovery"), false, true);
        h.reboot(None, true, false);
        h.shutdown(Some("userrequested"), false);
        h.request_shutdown(4);
        assert_eq!(h.set_time(5), Ok(()));
        assert_eq!(h.set_time(-1), Err("ntp".into()));
        assert_eq!(h.set_time_zone("Asia/Tokyo"), Ok(()));
        // (the refusal of recovery / safe mode is `SystemDevice`'s: here the fake just records every call)
        assert_eq!(ops.all(), ["reboot None false", "reboot Some(\"recovery\") false", "reboot None true", "shutdown", "shutdown", "set_time 5", "set_time -1", "set_time_zone Asia/Tokyo"]);
    }

    #[test]
    fn set_interactive_and_wake_locks_perform_nothing() {
        let (h, ops, screen) = host_with(ScreenPolicy::Full, true);
        h.set_interactive(true);
        h.cpu_wake_lock(true);
        assert!(ops.all().is_empty() && screen.all().is_empty());
    }
}
