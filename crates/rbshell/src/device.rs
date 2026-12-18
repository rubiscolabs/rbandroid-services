//! The host's own services for the device: power off / reboot through `org.freedesktop.login1` and the clock / time zone
//! through `org.freedesktop.timedate1`, both on the **system** bus. This is what the shell does itself for its power menu
//! (`rbmobile/lib/src/power/power_actions.dart`: `Manager.PowerOff(false)` / `Reboot(false)`) and for Settings' time zone
//! (`rbapps/rbsettings/lib/src/system/datetime.dart`: `timedatectl`, i.e. timedated), with the same polkit story: the image's
//! rule `50-rubisco-admin.rules` lets an active local session of a `wheel` user do `login1.power-off*`, `login1.reboot*` and
//! `timedate1.*` without a password, and `interactive` is always `false` because nothing here can answer a polkit agent.
//!
//! The system bus is connected on first use (most boots never power off, and a VM has no system bus at all) with the same
//! hand-written client as the session bus ([`crate::dbus`]); an unreachable bus is an `Err`, never a hang beyond
//! [`DeviceConfig::connect_timeout`]. Nothing here is called by the tests against a real logind or timedated: they serve fake objects
//! of the same names on a private bus (`tests/device.rs`).
//!
//! Not done here, on purpose:
//! * the CPU wake lock (`Inhibit` returns a file descriptor and the client has no fd passing; the phone's suspend policy is the
//!   image's, not Android's),
//! * rebooting into recovery / bootloader / safe mode (no equivalent: refused, see [`reboot_reason_supported`]).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::dbus::{Bus, BusConfig, DbusError, Message, Value};
use crate::proto::*;
use crate::statusbar::PowerActions;

#[derive(Debug, Clone)]
pub struct DeviceConfig {
    /// The system bus address; `None`: `DBUS_SYSTEM_BUS_ADDRESS`, else `unix:path=/run/dbus/system_bus_socket`.
    pub bus_address: Option<String>,
    /// How long a request waits for the (first) connection.
    pub connect_timeout: Duration,
    /// Timeout of one call.
    pub call_timeout: Duration,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        DeviceConfig { bus_address: None, connect_timeout: Duration::from_secs(2), call_timeout: Duration::from_secs(5) }
    }
}

impl DeviceConfig {
    pub fn with_address(address: &str) -> DeviceConfig {
        DeviceConfig { bus_address: Some(address.into()), ..Default::default() }
    }

    pub fn address(&self) -> String {
        self.bus_address
            .clone()
            .or_else(|| std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "unix:path=/run/dbus/system_bus_socket".into())
    }
}

/// A lazily connected D-Bus connection (the system bus).
pub struct SystemBus {
    cfg: DeviceConfig,
    bus: OnceLock<Bus>,
}

impl SystemBus {
    pub fn new(cfg: DeviceConfig) -> SystemBus {
        SystemBus { cfg, bus: OnceLock::new() }
    }

    fn connected(&self) -> Result<&Bus, String> {
        let bus = self.bus.get_or_init(|| Bus::connect(BusConfig { call_timeout: self.cfg.call_timeout, label: "rbdevice".into(), ..BusConfig::with_address(&self.cfg.address()) }));
        if bus.wait_connected(self.cfg.connect_timeout) {
            Ok(bus)
        } else {
            Err(format!("the system bus ({}) is not reachable", self.cfg.address()))
        }
    }

    /// A method call on the system bus; the error is the remote's message when there is one.
    pub fn call(&self, name: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Result<Message, String> {
        let bus = self.connected()?;
        bus.call(Message::method_call(name, path, iface, member).with_body(body), Some(self.cfg.call_timeout)).map_err(|e| describe(&e))
    }
}

fn describe(e: &DbusError) -> String {
    match e {
        DbusError::Remote { name, message } if message.is_empty() => name.clone(),
        DbusError::Remote { name, message } => format!("{message} ({name})"),
        other => other.to_string(),
    }
}

/// Which `PowerManager.reboot(reason)` values a plain logind reboot honours: no reason, and the ones that mean "just restart".
/// Recovery, bootloader, fastboot, sideload, quiescent, safe mode, userspace reboot and the rest have no logind equivalent;
/// substituting a normal reboot would silently do something else (an OTA, a flash), so they are refused.
pub fn reboot_reason_supported(reason: Option<&str>) -> Result<(), String> {
    match reason.map(str::trim) {
        None | Some("") | Some("userrequested") | Some("restart") | Some("reboot") => Ok(()),
        Some(other) => Err(format!("reboot reason {other:?} has no equivalent on this host")),
    }
}

/// An IANA zone name as `timedatectl` takes it: letters, digits and `_ + - /`, no leading `/`, no `..`, at most 255 bytes.
pub fn valid_time_zone(tz: &str) -> bool {
    !tz.is_empty() && tz.len() <= 255 && !tz.starts_with('/') && !tz.contains("..") && tz.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'/'))
}

/// `org.freedesktop.login1.Manager`.
pub struct Logind {
    sys: Arc<SystemBus>,
}

impl Logind {
    pub fn new(sys: Arc<SystemBus>) -> Logind {
        Logind { sys }
    }

    /// `PowerOff(interactive = false)`; the reply comes once logind accepted the request.
    pub fn try_power_off(&self) -> Result<(), String> {
        self.sys.call(LOGIND_NAME, LOGIND_PATH, LOGIND_MANAGER_IFACE, "PowerOff", vec![Value::b(false)]).map(|_| ())
    }

    /// `Reboot(interactive = false)`.
    pub fn try_reboot(&self) -> Result<(), String> {
        self.sys.call(LOGIND_NAME, LOGIND_PATH, LOGIND_MANAGER_IFACE, "Reboot", vec![Value::b(false)]).map(|_| ())
    }

    fn in_background(what: &'static str, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let spawned = std::thread::Builder::new().name(format!("rbdevice-{what}")).spawn(move || match f() {
            Ok(()) => eprintln!("rbserver: device: {what} requested from logind"),
            Err(e) => eprintln!("rbserver: device: {what} refused or failed: {e}"),
        });
        if let Err(e) = spawned {
            eprintln!("rbserver: device: {what}: no thread: {e}");
        }
    }
}

impl PowerActions for Logind {
    fn power_off(&self) {
        let l = Logind::new(self.sys.clone());
        Logind::in_background("power off", move || l.try_power_off());
    }
    fn reboot(&self) {
        let l = Logind::new(self.sys.clone());
        Logind::in_background("reboot", move || l.try_reboot());
    }
}

/// `org.freedesktop.timedate1`.
pub struct Timedate {
    sys: Arc<SystemBus>,
    /// serialises the two setters (timedated does so too; this keeps the log in order)
    gate: Mutex<()>,
}

impl Timedate {
    pub fn new(sys: Arc<SystemBus>) -> Timedate {
        Timedate { sys, gate: Mutex::new(()) }
    }

    /// `SetTime(x usec_utc, b relative = false, b interactive = false)`. timedated refuses while NTP is on ("Automatic time
    /// synchronization is enabled"): that message is the error, and no `TIME_SET` is then sent.
    pub fn set_time(&self, millis: i64) -> Result<(), String> {
        let usec = millis.checked_mul(1000).ok_or_else(|| format!("time {millis} ms is out of range"))?;
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.sys.call(TIMEDATE_NAME, TIMEDATE_PATH, TIMEDATE_IFACE, "SetTime", vec![Value::x(usec), Value::b(false), Value::b(false)]).map(|_| ())
    }

    /// `SetTimezone(s timezone, b interactive = false)`.
    pub fn set_time_zone(&self, tz: &str) -> Result<(), String> {
        if !valid_time_zone(tz) {
            return Err(format!("{tz:?} is not a time zone name"));
        }
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.sys.call(TIMEDATE_NAME, TIMEDATE_PATH, TIMEDATE_IFACE, "SetTimezone", vec![Value::s(tz), Value::b(false)]).map(|_| ())
    }
}

/// Logind and timedated on one system bus connection: what `rbserver`'s `DeviceHost` for the phone is made of.
pub struct SystemDevice {
    pub logind: Arc<Logind>,
    pub timedate: Arc<Timedate>,
    sys: Arc<SystemBus>,
}

impl SystemDevice {
    pub fn new(cfg: DeviceConfig) -> SystemDevice {
        let sys = Arc::new(SystemBus::new(cfg));
        SystemDevice { logind: Arc::new(Logind::new(sys.clone())), timedate: Arc::new(Timedate::new(sys.clone())), sys }
    }

    /// `PowerManager.reboot(reason)` / `rebootSafeMode` as a logind reboot, in the background; the answer is logged.
    /// Returns the refusal at once when the request has no equivalent.
    pub fn reboot(&self, reason: Option<&str>, safe_mode: bool) -> Result<(), String> {
        if safe_mode {
            return Err("reboot into safe mode has no equivalent on this host".into());
        }
        reboot_reason_supported(reason)?;
        PowerActions::reboot(&*self.logind);
        Ok(())
    }

    pub fn shutdown(&self) {
        PowerActions::power_off(&*self.logind);
    }
}

/// `org.freedesktop.resolve1.Manager`: the per-link DNS of the host, for a VPN whose scope is the whole system
/// (`rbvpn::plan::dns`). `SetLinkDNS` + `SetLinkDomains` + `SetLinkDefaultRoute` make the tunnel's link the resolver of every name;
/// `RevertLink` takes it all back. Polkit: the image's rule lets an active local session of a `wheel` user do
/// `org.freedesktop.resolve1.set-dns-servers` / `set-domains` / `revert` without a password; `interactive` is never offered.
pub struct Resolved {
    sys: Arc<SystemBus>,
}

impl Resolved {
    pub fn new(sys: Arc<SystemBus>) -> Resolved {
        Resolved { sys }
    }

    fn addr_value(a: &std::net::IpAddr) -> Value {
        // (i family, ay address)
        match a {
            std::net::IpAddr::V4(v) => Value::Struct(vec![Value::i(2), Value::bytes(&v.octets())]),
            std::net::IpAddr::V6(v) => Value::Struct(vec![Value::i(10), Value::bytes(&v.octets())]),
        }
    }

    /// The three calls, in the order that never leaves the link half configured: DNS servers, domains, default route.
    pub fn calls(ifindex: i32, servers: &[std::net::IpAddr], domains: &[String], default_route: bool) -> Vec<(&'static str, Vec<Value>)> {
        use crate::dbus::Type;
        let addrs = Value::Array(Type::Struct(vec![Type::I32, Type::Array(Box::new(Type::Byte))]), servers.iter().map(Self::addr_value).collect());
        // (s domain, b routing_only): a leading `~` means routing-only (`~.` = everything)
        let doms = Value::Array(
            Type::Struct(vec![Type::Str, Type::Bool]),
            domains.iter().map(|d| match d.strip_prefix('~') {
                Some(rest) => Value::Struct(vec![Value::s(if rest.is_empty() { "." } else { rest }), Value::b(true)]),
                None => Value::Struct(vec![Value::s(d.clone()), Value::b(false)]),
            }).collect(),
        );
        vec![
            ("SetLinkDNS", vec![Value::i(ifindex), addrs]),
            ("SetLinkDomains", vec![Value::i(ifindex), doms]),
            ("SetLinkDefaultRoute", vec![Value::i(ifindex), Value::b(default_route)]),
        ]
    }
}

impl rbshell_api::vpn::HostDns for Resolved {
    fn set_link_dns(&self, ifindex: i32, servers: &[std::net::IpAddr], domains: &[String], default_route: bool) -> Result<(), String> {
        for (member, body) in Self::calls(ifindex, servers, domains, default_route) {
            self.sys.call(RESOLVE1_NAME, RESOLVE1_PATH, RESOLVE1_IFACE, member, body)?;
        }
        Ok(())
    }
    fn revert_link(&self, ifindex: i32) -> Result<(), String> {
        self.sys.call(RESOLVE1_NAME, RESOLVE1_PATH, RESOLVE1_IFACE, "RevertLink", vec![Value::i(ifindex)]).map(|_| ())
    }
}

impl SystemDevice {
    /// The host's resolver, on the same system bus connection.
    pub fn resolved(&self) -> Arc<Resolved> {
        Arc::new(Resolved::new(self.sys.clone()))
    }
}
