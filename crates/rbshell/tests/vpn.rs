//! `com.rubisco.Android.Vpn` against a FAKE shell on a PRIVATE bus (run on the host:
//! `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell --test vpn`), and the whole chain with the real `rbnet`
//! VPN core and `rbvpn`: an app's `VpnService` session, the scope request, the shell's prompt, the answer, the host routes.

#[macro_use]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbshell::dbus::{Bus, BusConfig, MatchRule, Value};
use rbshell::vpn::{info_from_value, infos_from_value, weakens, VpnClient};
use rbshell::{ShellBridge, ShellConfig};
use rbshell_api::vpn::*;

const PATH: &str = "/com/rubisco/Android/Vpn";
const IFACE: &str = "com.rubisco.Android.Vpn";

fn vpn(id: &str, scope: VpnScope, phase: VpnPhase) -> VpnInfo {
    VpnInfo {
        id: id.into(),
        user_id: 0,
        package: "com.wireguard.android".into(),
        label: "WireGuard".into(),
        icon: "/icons/wg.png".into(),
        session: "home".into(),
        interface: "tun0".into(),
        addresses: vec!["10.99.0.2/32".into()],
        routes: vec!["0.0.0.0/0".into()],
        dns: vec!["10.99.0.1".parse().unwrap()],
        search_domains: vec!["corp.example".into()],
        mtu: 1280,
        always_on: true,
        lockdown: false,
        scope,
        phase,
        problem: String::new(),
        scope_pending: false,
        kill_switch: false,
        started_ms: 1234,
    }
}

#[derive(Default)]
struct FakeControl {
    vpns: Mutex<Vec<VpnInfo>>,
    log: Mutex<Vec<String>>,
    options: Mutex<VpnOptions>,
    result: Mutex<Option<ScopeResult>>,
}

impl VpnControl for FakeControl {
    fn list(&self) -> Vec<VpnInfo> {
        self.vpns.lock().unwrap().clone()
    }
    fn set_scope(&self, id: &str, scope: VpnScope, caller: Caller, remember: bool) -> ScopeResult {
        self.log.lock().unwrap().push(format!("set_scope {id} {} {caller:?} remember={remember}", scope.as_str()));
        self.result.lock().unwrap().clone().unwrap_or(ScopeResult::Applied)
    }
    fn disconnect(&self, id: &str) -> bool {
        self.log.lock().unwrap().push(format!("disconnect {id}"));
        self.vpns.lock().unwrap().iter().any(|v| v.id == id)
    }
    fn options(&self) -> VpnOptions {
        self.options.lock().unwrap().clone()
    }
    fn set_options(&self, o: VpnOptions) -> Result<(), String> {
        self.log.lock().unwrap().push(format!("set_options {o:?}"));
        if o.exclude.iter().any(|e| e == "bad") {
            return Err("not a prefix: bad".into());
        }
        *self.options.lock().unwrap() = o;
        Ok(())
    }
}

struct Rig {
    _bus: PrivateBus,
    address: String,
    bridge: Arc<ShellBridge>,
    shell: FakeShell,
    /// some other program on the session bus
    other: Bus,
}

fn rig() -> Option<Rig> {
    let bus = PrivateBus::try_start()?;
    let dir = bus.dir.join("home");
    let cfg = ShellConfig {
        bus_address: Some(bus.address.clone()),
        applications_dir: dir.join("applications"),
        icons_dir: dir.join("icons"),
        locale: Some("en".into()),
        call_timeout: Duration::from_secs(3),
        ..ShellConfig::default()
    };
    let shell = FakeShell::start(&bus.address);
    let bridge = ShellBridge::connect(cfg);
    assert!(bridge.wait_connected(Duration::from_secs(5)));
    wait_for("the shell's owner", || bridge.bus().owner_of("com.rubisco.Shell"));
    let other = Bus::connect(BusConfig { label: "cli".into(), ..BusConfig::with_address(&bus.address) });
    assert!(other.wait_connected(Duration::from_secs(5)));
    let address = bus.address.clone();
    Some(Rig { _bus: bus, address, bridge, shell, other })
}

fn call_as(bus: &Bus, member: &str, body: Vec<Value>) -> Result<rbshell::dbus::Message, rbshell::dbus::DbusError> {
    bus.call(rbshell::dbus::Message::method_call("com.rubisco.Android", PATH, IFACE, member).with_body(body), Some(Duration::from_secs(5)))
}
fn props_as(bus: &Bus, member: &str, body: Vec<Value>) -> Result<rbshell::dbus::Message, rbshell::dbus::DbusError> {
    bus.call(rbshell::dbus::Message::method_call("com.rubisco.Android", PATH, "org.freedesktop.DBus.Properties", member).with_body(body), Some(Duration::from_secs(5)))
}

#[test]
fn the_object_lists_vpns_with_every_field_and_the_properties_agree() {
    let Some(r) = rig() else { return };
    let ctl = Arc::new(FakeControl::default());
    ctl.vpns.lock().unwrap().push(vpn("0:com.wireguard.android", VpnScope::System, VpnPhase::Active));
    let _events = r.bridge.attach_vpn(ctl.clone());
    let list = call_as(&r.shell.bus, "List", vec![]).unwrap();
    assert_eq!(list.signature(), "aa{sv}");
    let got = infos_from_value(&list.body[0]);
    assert_eq!(got, vec![vpn("0:com.wireguard.android", VpnScope::System, VpnPhase::Active)], "every field survives the wire");
    let one = call_as(&r.shell.bus, "Get", vec![Value::s("0:com.wireguard.android")]).unwrap();
    assert_eq!(info_from_value(&one.body[0]).unwrap().label, "WireGuard");
    let e = call_as(&r.shell.bus, "Get", vec![Value::s("0:nope")]).unwrap_err();
    assert_eq!(e.remote_name(), Some("com.rubisco.Android.Vpn.UnknownVpn"));
    // properties
    let all = props_as(&r.shell.bus, "GetAll", vec![Value::s(IFACE)]).unwrap();
    let d = all.body[0].as_dict().unwrap();
    let p = |k: &str| d.iter().find(|(n, _)| n == k).unwrap_or_else(|| panic!("no property {k}")).1.clone();
    assert_eq!(p("Count").as_u32(), Some(1));
    assert_eq!(p("Connected").as_bool(), Some(true));
    assert_eq!(p("SystemScope").as_bool(), Some(true));
    assert_eq!(p("ActiveId").as_str(), Some("0:com.wireguard.android"));
    assert_eq!(p("KillSwitch").as_bool(), Some(false));
    assert_eq!(p("BlockIpv6").as_bool(), Some(true));
    assert_eq!(infos_from_value(&p("Vpns")).len(), 1);
    let g = props_as(&r.shell.bus, "Get", vec![Value::s(IFACE), Value::s("Count")]).unwrap();
    assert_eq!(g.body, vec![Value::variant(Value::u(1))]);
    assert!(props_as(&r.shell.bus, "Get", vec![Value::s(IFACE), Value::s("Nope")]).is_err());
    assert!(props_as(&r.shell.bus, "GetAll", vec![Value::s("com.other")]).is_err());
    // introspection names the interface, its properties and the signal
    let xml = r.shell.bus.call(rbshell::dbus::Message::method_call("com.rubisco.Android", PATH, "org.freedesktop.DBus.Introspectable", "Introspect"), Some(Duration::from_secs(5))).unwrap();
    let xml = xml.body[0].as_str().unwrap().to_string();
    for needle in ["com.rubisco.Android.Vpn", "SetScope", "Disconnect", "\"SystemScope\"", "\"KillSwitch\"", "name=\"Changed\""] {
        assert!(xml.contains(needle), "{needle} in {xml}");
    }
}

#[test]
fn changes_reach_the_shell_as_signals_and_property_changes() {
    let Some(r) = rig() else { return };
    let ctl = Arc::new(FakeControl::default());
    let events = r.bridge.attach_vpn(ctl.clone());
    let seen: Arc<Mutex<Vec<(String, String, Vec<Value>)>>> = Arc::default();
    let s2 = seen.clone();
    r.shell.bus.subscribe(MatchRule::signal(IFACE, "Changed").path(PATH), {
        let s = s2.clone();
        move |m| s.lock().unwrap().push(("Changed".into(), m.interface.clone().unwrap_or_default(), m.body.clone()))
    });
    r.shell.bus.subscribe(MatchRule::signal("org.freedesktop.DBus.Properties", "PropertiesChanged").path(PATH), {
        let s = s2.clone();
        move |m| s.lock().unwrap().push(("PropertiesChanged".into(), m.interface.clone().unwrap_or_default(), m.body.clone()))
    });
    std::thread::sleep(Duration::from_millis(100));
    let v = vpn("0:com.wireguard.android", VpnScope::AndroidOnly, VpnPhase::AndroidOnly);
    ctl.vpns.lock().unwrap().push(v.clone());
    events.changed(&[v]);
    let n = wait_for("both signals", || {
        let g = seen.lock().unwrap();
        (g.len() >= 2).then(|| g.clone())
    });
    // the status bar's key icon follows the list (SystemUI's slot name "vpn")
    let icon = &r.shell.wait_call("SetIconVisibility", 1)[0];
    assert_eq!((icon.s(0).as_str(), icon.body[1].as_bool()), ("vpn", Some(true)));
    let changed = n.iter().find(|x| x.0 == "Changed").unwrap();
    assert_eq!(infos_from_value(&changed.2[0])[0].id, "0:com.wireguard.android");
    let pc = n.iter().find(|x| x.0 == "PropertiesChanged").unwrap();
    assert_eq!(pc.2[0].as_str(), Some(IFACE));
    let dict = pc.2[1].as_dict().unwrap();
    assert!(dict.iter().any(|(k, v)| k == "Count" && v.as_u32() == Some(1)));
    assert!(dict.iter().any(|(k, v)| k == "Connected" && v.as_bool() == Some(true)));
    assert!(dict.iter().any(|(k, _)| k == "Vpns"));
    // the shell restarts: the new one reads the current list (and gets the next change as a signal)
    r.shell.bus.close();
    drop(r.shell);
    let shell2 = FakeShell::start(&r.address);
    let got = call_as(&shell2.bus, "List", vec![]).unwrap();
    assert_eq!(infos_from_value(&got.body[0]).len(), 1);
    let s3 = seen.clone();
    seen.lock().unwrap().clear();
    shell2.bus.subscribe(MatchRule::signal(IFACE, "Changed").path(PATH), move |m| s3.lock().unwrap().push(("Changed".into(), String::new(), m.body.clone())));
    std::thread::sleep(Duration::from_millis(100));
    events.changed(&[]);
    wait_for("the change after a shell restart", || seen.lock().unwrap().iter().any(|x| x.0 == "Changed").then_some(()));
}

#[test]
fn only_the_shell_counts_as_the_user_and_may_remember() {
    let Some(r) = rig() else { return };
    let ctl = Arc::new(FakeControl::default());
    ctl.vpns.lock().unwrap().push(vpn("0:com.wireguard.android", VpnScope::AndroidOnly, VpnPhase::AndroidOnly));
    let _e = r.bridge.attach_vpn(ctl.clone());
    let opts = |remember: bool| Value::dict_sv([("remember", Value::b(remember))]);
    let a = call_as(&r.shell.bus, "SetScope", vec![Value::s("0:com.wireguard.android"), Value::s("system"), opts(true)]).unwrap();
    assert_eq!(a.body, vec![Value::s("applied"), Value::s("")]);
    *ctl.result.lock().unwrap() = Some(ScopeResult::ConsentRequested);
    let b = call_as(&r.other, "SetScope", vec![Value::s("0:com.wireguard.android"), Value::s("system"), opts(true)]).unwrap();
    assert_eq!(b.body[0], Value::s("consent-requested"));
    *ctl.result.lock().unwrap() = Some(ScopeResult::UnknownVpn);
    assert_eq!(call_as(&r.other, "SetScope", vec![Value::s("x"), Value::s("android-only"), opts(false)]).unwrap().body[0], Value::s("unknown-vpn"));
    *ctl.result.lock().unwrap() = Some(ScopeResult::Refused("no root".into()));
    assert_eq!(call_as(&r.other, "SetScope", vec![Value::s("x"), Value::s("system"), opts(false)]).unwrap().body, vec![Value::s("refused"), Value::s("no root")]);
    let log = ctl.log.lock().unwrap().clone();
    assert_eq!(log[0], "set_scope 0:com.wireguard.android system Shell remember=true");
    assert_eq!(log[1], "set_scope 0:com.wireguard.android system Other remember=true", "the bridge passes `remember` on; the manager ignores it for Other");
    // bad arguments
    assert!(call_as(&r.other, "SetScope", vec![Value::s("0:x"), Value::s("everything"), opts(false)]).is_err());
    assert!(call_as(&r.other, "SetScope", vec![Value::s("0:x")]).is_err());
    assert!(call_as(&r.other, "Nope", vec![]).is_err());
    // disconnect is open to everybody
    assert_eq!(call_as(&r.other, "Disconnect", vec![Value::s("0:com.wireguard.android")]).unwrap().body, vec![Value::b(true)]);
    assert_eq!(call_as(&r.other, "Disconnect", vec![Value::s("0:other")]).unwrap().body, vec![Value::b(false)]);
}

#[test]
fn weakening_the_protection_is_for_the_shell_only() {
    let o = VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec!["10.0.0.0/8".into()] };
    assert!(weakens(&o, &VpnOptions { kill_switch: false, ..o.clone() }));
    assert!(weakens(&o, &VpnOptions { block_ipv6: false, ..o.clone() }));
    assert!(weakens(&o, &VpnOptions { exclude: vec!["10.0.0.0/8".into(), "1.0.0.0/8".into()], ..o.clone() }));
    assert!(!weakens(&o, &VpnOptions { exclude: vec![], ..o.clone() }), "fewer exclusions is stronger");
    assert!(!weakens(&VpnOptions::default(), &VpnOptions { kill_switch: true, ..VpnOptions::default() }));

    let Some(r) = rig() else { return };
    let ctl = Arc::new(FakeControl::default());
    *ctl.options.lock().unwrap() = o.clone();
    let _e = r.bridge.attach_vpn(ctl.clone());
    let set = |bus: &Bus, name: &str, v: Value| props_as(bus, "Set", vec![Value::s(IFACE), Value::s(name), Value::variant(v)]);
    // another program turning the kill switch OFF is refused; ON is fine
    let e = set(&r.other, "KillSwitch", Value::b(false)).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    assert!(ctl.options.lock().unwrap().kill_switch);
    set(&r.other, "Exclude", Value::strings(Vec::<String>::new())).unwrap();
    assert!(ctl.options.lock().unwrap().exclude.is_empty());
    assert!(set(&r.other, "Exclude", Value::strings(["1.2.3.0/24"])).is_err());
    // the shell may
    set(&r.shell.bus, "KillSwitch", Value::b(false)).unwrap();
    assert!(!ctl.options.lock().unwrap().kill_switch);
    set(&r.shell.bus, "BlockIpv6", Value::b(false)).unwrap();
    assert!(!ctl.options.lock().unwrap().block_ipv6);
    // a failing change is an error, read-only and unknown properties too
    assert!(set(&r.shell.bus, "Exclude", Value::strings(["bad"])).is_err());
    assert_eq!(set(&r.shell.bus, "Count", Value::u(3)).unwrap_err().remote_name(), Some("org.freedesktop.DBus.Error.PropertyReadOnly"));
    assert!(set(&r.shell.bus, "Nope", Value::b(true)).is_err());
    assert!(set(&r.shell.bus, "KillSwitch", Value::s("yes")).is_err());
}

#[test]
fn without_a_control_the_object_says_so() {
    let Some(r) = rig() else { return };
    let e = call_as(&r.other, "List", vec![]).unwrap_err();
    assert!(e.to_string().contains("not running"), "{e}");
}

#[test]
fn the_cli_reads_and_drives_the_object() {
    let Some(r) = rig() else { return };
    let ctl = Arc::new(FakeControl::default());
    ctl.vpns.lock().unwrap().push(vpn("0:com.wireguard.android", VpnScope::AndroidOnly, VpnPhase::AndroidOnly));
    let _e = r.bridge.attach_vpn(ctl.clone());
    let a = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let addr = Some(r.address.as_str());
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["status"])), 0);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["status", "--json"])), 0);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["use-for-system"])), 0, "one VPN: no id needed");
    assert_eq!(ctl.log.lock().unwrap().last().unwrap(), "set_scope 0:com.wireguard.android system Other remember=false", "the CLI is not the shell");
    *ctl.result.lock().unwrap() = Some(ScopeResult::ConsentRequested);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["use-for-system", "0:com.wireguard.android"])), 3, "waiting for the user");
    *ctl.result.lock().unwrap() = None;
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["android-only"])), 0);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["disconnect"])), 0);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["kill-switch", "on"])), 0);
    assert!(ctl.options.lock().unwrap().kill_switch);
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["kill-switch", "off"])), 1, "the CLI may not weaken it");
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["exclude", "10.1.0.0/16,10.2.0.0/16"])), 1, "nor add exclusions");
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["bogus"])), 2);
    ctl.vpns.lock().unwrap().push(vpn("0:other", VpnScope::AndroidOnly, VpnPhase::AndroidOnly));
    assert_eq!(rbshell::vpn::run_cli(addr, &a(&["use-for-system"])), 1, "two VPNs: an id is needed");
    // the client library
    let c = VpnClient::new(r.other.clone());
    assert_eq!(c.list().unwrap().len(), 2);
    assert_eq!(c.options().unwrap().kill_switch, true);
    // the text
    let txt = rbshell::vpn::format_status(&c.list().unwrap(), &c.options().unwrap());
    assert!(txt.contains("WireGuard (com.wireguard.android)") && txt.contains("scope     android-only") && txt.contains("kill switch on"), "{txt}");
    assert_eq!(rbshell::vpn::format_status(&[], &VpnOptions::default()), "no Android VPN is running\n");
}

#[test]
fn no_android_on_the_bus_is_an_error_not_a_hang() {
    let Some(bus) = PrivateBus::try_start() else { return };
    let t = std::time::Instant::now();
    assert_eq!(rbshell::vpn::run_cli(Some(&bus.address), &["status".to_string()]), 1);
    assert!(t.elapsed() < Duration::from_secs(10));
}

// ---------------------------------------------------------------------------------------------
// The whole chain: the real VPN core of rbnet, the manager of rbvpn, the shell's prompt
// ---------------------------------------------------------------------------------------------

mod chain {
    use super::*;
    use rbnet::host::Caller as NetCaller;
    use rbnet::model::RouteInfo;
    use rbnet::model::IpPrefix;
    use rbnet::tun::SharedFakeTun;
    use rbnet::vpn::VpnConfig;
    use rbshell::core::CoreAnswers;
    use rbsvc_net::{NetOptions, NetSystem, OpenEnv, RecordingSink};
    use rbvpn::controller::{Controller, Settings};
    use rbvpn::hostnet::RecordingHostNet;
    use rbvpn::manager::*;
    use rbvpn::prober::FlagProber;

    pub fn run() {
        let Some(r) = rig() else { return };
        // the Android side: a WireGuard app that owns uid 10060 and a service declared with BIND_VPN_SERVICE
        let env = Arc::new(OpenEnv::default());
        env.add_package("org.wireguard.android", 10_060);
        env.add_vpn_service("org.wireguard.android", "org.wireguard.android.Vpn");
        let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), None, NetOptions::default());
        sys.set_tun_device(Box::new(SharedFakeTun::default()));
        sys.set_vpn_consent_prompt(r.bridge.clone());
        r.bridge.attach_answers(rbshell::bridge::answers(CoreAnswers { vpn: Some(sys.clone()), ..CoreAnswers::default() }));
        // the Linux side: a manager over that system with a recording host
        let host = RecordingHostNet::with_lan(&[("192.168.1.0/24", 2)]);
        let probe = FlagProber::new(true);
        let ctl = Controller::new(Box::new(host.clone()), Box::new(probe), Settings { probe_ms: 0, verify_probe_ms: 0, ..Settings::default() });
        struct B(Arc<NetSystem>);
        impl VpnBackend for B {
            fn statuses(&self) -> Vec<rbnet::vpn::VpnStatus> {
                self.0.vpn_statuses()
            }
            fn set_scope(&self, u: i32, s: rbnet::vpn::VpnScope, a: rbnet::vpn::ScopeAuthority, rem: bool) -> Result<rbnet::vpn::ScopeOutcome, String> {
                self.0.set_vpn_scope(u, s, a, rem).map_err(|e| format!("{e:?}"))
            }
            fn disconnect(&self, u: i32) -> bool {
                self.0.disconnect_vpn(u)
            }
            fn ifindex(&self, _: &str) -> Option<u32> {
                Some(7)
            }
        }
        let mgr = VpnManager::new(Arc::new(B(sys.clone())), Arc::new(NoAppInfo), HostSide::Routes(ctl));
        mgr.set_events(r.bridge.attach_vpn(mgr.clone()));
        {
            let m = mgr.clone();
            sys.watch_vpns(move |_| m.refresh());
        }
        // the app: consent through the shell, prepare, establish
        let app = NetCaller::new(10_060, 100, "org.wireguard.android");
        let system = NetCaller::new(1000, 1, "android");
        sys.with_core(|c, h| c.cs.set_vpn_package_authorization(h, &system, "org.wireguard.android", 0, rbnet::caps::TYPE_VPN_SERVICE).unwrap());
        assert!(sys.with_core(|c, h| c.cs.prepare_vpn(h, &app, Some("org.wireguard.android"), None, 0).unwrap()));
        let mut cfg = VpnConfig::new("org.wireguard.android.Vpn");
        cfg.session = Some("home".into());
        cfg.mtu = 1280;
        cfg.addresses.push("10.99.0.2/32".parse().unwrap());
        cfg.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
        cfg.dns_servers = Some(vec!["10.99.0.1".into()]);
        let _tun = sys.with_core(|c, h| c.cs.establish_vpn(h, &app, cfg)).unwrap().expect("tun");
        // the shell sees it
        let client = VpnClient::new(r.other.clone());
        let l = wait_for("the VPN in the list", || Some(client.list().unwrap()).filter(|l| !l.is_empty()));
        assert_eq!((l[0].id.as_str(), l[0].scope, l[0].phase), ("0:org.wireguard.android", VpnScope::AndroidOnly, VpnPhase::AndroidOnly));
        // the CLI asks for the whole system: a prompt reaches the shell, nothing is routed yet
        assert_eq!(client.set_scope("0:org.wireguard.android", VpnScope::System).unwrap().0, "consent-requested");
        let req = &r.shell.wait_call("RequestVpnScope", 1)[0];
        assert_eq!((req.s(1).as_str(), req.body[3].as_dict().unwrap().iter().any(|(k, v)| k == "scope" && v.as_str() == Some("system"))), ("org.wireguard.android", true));
        assert_eq!(client.list().unwrap()[0].scope, VpnScope::AndroidOnly);
        assert!(client.list().unwrap()[0].scope_pending);
        assert!(host.commands().is_empty(), "nothing is routed before the user answers");
        // the user says no, then asks again and says yes
        let id = req.body[0].as_u64().unwrap();
        let answer = |id: u64, yes: bool| r.shell.call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "AnswerConfirmation", vec![Value::t(id), Value::b(yes)]).unwrap();
        assert_eq!(answer(id, false).body, vec![Value::b(true)]);
        assert_eq!(client.list().unwrap()[0].scope, VpnScope::AndroidOnly);
        assert!(!client.list().unwrap()[0].scope_pending);
        assert_eq!(client.set_scope("0:org.wireguard.android", VpnScope::System).unwrap().0, "consent-requested");
        let req2 = &r.shell.wait_call("RequestVpnScope", 2)[1];
        assert_eq!(answer(req2.body[0].as_u64().unwrap(), true).body, vec![Value::b(true)]);
        let l = wait_for("the host to be routed", || Some(client.list().unwrap()).filter(|l| l[0].phase == VpnPhase::Active));
        assert_eq!(l[0].scope, VpnScope::System);
        assert!(host.commands().iter().any(|c| c == "ip -4+-6 rule add priority 7100 fwmark 0x0/0x20000 lookup 5100"), "{:?}", host.commands());
        // back to Android only: open to everybody, the routes go
        assert_eq!(client.set_scope("0:org.wireguard.android", VpnScope::AndroidOnly).unwrap().0, "applied");
        assert!(host.0.lock().unwrap().rules.is_empty());
        // the user (the shell) disconnects: the app's service is told
        assert!(r.shell.call_android(PATH, IFACE, "Disconnect", vec![Value::s("0:org.wireguard.android")]).unwrap().body[0].as_bool().unwrap());
        assert!(client.list().unwrap().is_empty());
        let fx = sys.with_core(|c, _| c.cs.take_effects());
        let _ = fx;
    }
}

#[test]
fn the_whole_chain_from_a_vpnservice_session_to_host_routes_through_the_shells_prompt() {
    chain::run();
}

// ---------------------------------------------------------------------------------------------
// systemd-resolved (a fake `org.freedesktop.resolve1` on a private bus, never the real system bus)
// ---------------------------------------------------------------------------------------------

#[test]
fn the_tunnels_dns_reaches_resolved_with_the_right_arguments() {
    use rbshell::dbus::{MethodResult, ObjectHandler};
    use rbshell::device::{DeviceConfig, SystemDevice};
    let Some(bus) = PrivateBus::try_start() else { return };
    struct R(Arc<Mutex<Vec<(String, Vec<Value>)>>>);
    impl ObjectHandler for R {
        fn call(&self, c: &rbshell::dbus::Message) -> MethodResult {
            self.0.lock().unwrap().push((c.member.clone().unwrap_or_default(), c.body.clone()));
            Ok(vec![])
        }
    }
    let calls = Arc::new(Mutex::new(vec![]));
    let fake = Bus::connect(BusConfig { label: "resolve1".into(), ..BusConfig::with_address(&bus.address) });
    assert!(fake.wait_connected(Duration::from_secs(5)));
    fake.export("/org/freedesktop/resolve1", Arc::new(R(calls.clone())));
    assert!(matches!(fake.request_name("org.freedesktop.resolve1", rbshell::dbus::NAME_FLAG_DO_NOT_QUEUE), Some(1) | Some(4)));
    let dev = SystemDevice::new(DeviceConfig::with_address(&bus.address));
    let dns = dev.resolved();
    dns.set_link_dns(7, &["10.99.0.1".parse().unwrap(), "fd00::1".parse().unwrap()], &["~.".into(), "corp.example".into()], true).unwrap();
    dns.revert_link(7).unwrap();
    let c = calls.lock().unwrap().clone();
    assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["SetLinkDNS", "SetLinkDomains", "SetLinkDefaultRoute", "RevertLink"]);
    // SetLinkDNS(i ifindex, a(iay)): AF_INET = 2 with 4 bytes, AF_INET6 = 10 with 16 bytes
    assert_eq!(c[0].1[0], Value::i(7));
    let a = c[0].1[1].as_array().unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].as_struct().unwrap()[0], Value::i(2));
    assert_eq!(a[0].as_struct().unwrap()[1].as_bytes().unwrap(), vec![10, 99, 0, 1]);
    assert_eq!(a[1].as_struct().unwrap()[0], Value::i(10));
    assert_eq!(a[1].as_struct().unwrap()[1].as_bytes().unwrap().len(), 16);
    // SetLinkDomains(i, a(sb)): "~." is the routing-only root domain
    let d = c[1].1[1].as_array().unwrap();
    assert_eq!((d[0].as_struct().unwrap()[0].as_str(), d[0].as_struct().unwrap()[1].as_bool()), (Some("."), Some(true)));
    assert_eq!((d[1].as_struct().unwrap()[0].as_str(), d[1].as_struct().unwrap()[1].as_bool()), (Some("corp.example"), Some(false)));
    assert_eq!(c[2].1, vec![Value::i(7), Value::b(true)]);
    assert_eq!(c[3].1, vec![Value::i(7)]);
    // no resolved on the bus: an error, not a hang
    let dead = SystemDevice::new(DeviceConfig { connect_timeout: Duration::from_millis(300), ..DeviceConfig::with_address("unix:path=/nonexistent/bus") });
    assert!(dead.resolved().set_link_dns(7, &[], &[], false).is_err());
}
