//! `com.rubisco.Android.Vpn`: the Android VPNs for the shell and the CLI (docs/core/rbshell.md section 3.8).
//!
//! ```text
//!  object /com/rubisco/Android/Vpn   (bus name com.rubisco.Android, the session bus)
//!   methods   List() -> aa{sv}                         every running VPN (keys below)
//!             Get(s id) -> a{sv}                       one VPN, error `com.rubisco.Android.Vpn.UnknownVpn`
//!             SetScope(s id, s scope, a{sv} options) -> (s result, s message)
//!                       scope "android-only" | "system"; options: `remember` b (the shell only: save the consent for this app)
//!                       result "applied" | "consent-requested" | "unknown-vpn" | "refused"
//!             Disconnect(s id) -> b                    the app's VpnService.onRevoke() is called; also releases a held kill switch
//!   properties (org.freedesktop.DBus.Properties)
//!             Vpns aa{sv} (ro), Count u (ro), Connected b (ro), SystemScope b (ro: some VPN's phase is active),
//!             ActiveId s (ro: the first VPN's id or ""), KillSwitch b (rw), BlockIpv6 b (rw), Exclude as (rw)
//!   signals   Changed(aa{sv} vpns) and org.freedesktop.DBus.Properties.PropertiesChanged(...)
//!  a VPN, a{sv}: id s, user i, package s, label s, icon s, session s, interface s, addresses as, routes as, dns as,
//!  search_domains as, mtu i, always_on b, lockdown b, scope s, phase s, problem s, scope_pending b, kill_switch b, started_ms x
//! ```
//!
//! Trust (docs/svc/net.md "Security"): `SetScope(.., "system")` from the shell (the sender owns `com.rubisco.Shell`) is the user's
//! decision and applies at once; from any other client it raises the shell's prompt "`<app>` wants to route your whole device" and
//! changes nothing until the user accepts. Anything that only removes privilege (`android-only`, `Disconnect`, turning the kill
//! switch / IPv6 block ON, adding exclusions the other way is the opposite: see `weakens`) is open to every client of the session bus.

use std::sync::{Arc, Mutex, MutexGuard};

use rbshell_api::vpn::*;

use crate::config::ShellConfig;
use crate::dbus::{Bus, Message, MethodError, MethodResult, ObjectHandler, Type, Value, WeakBus};
use crate::proto::*;

const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `a{sv}` of one VPN.
pub fn info_to_value(v: &VpnInfo) -> Value {
    Value::dict_sv([
        ("id", Value::s(&v.id)),
        ("user", Value::i(v.user_id)),
        ("package", Value::s(&v.package)),
        ("label", Value::s(&v.label)),
        ("icon", Value::s(&v.icon)),
        ("session", Value::s(&v.session)),
        ("interface", Value::s(&v.interface)),
        ("addresses", Value::strings(v.addresses.clone())),
        ("routes", Value::strings(v.routes.clone())),
        ("dns", Value::strings(v.dns.iter().map(|d| d.to_string()))),
        ("search_domains", Value::strings(v.search_domains.clone())),
        ("mtu", Value::i(v.mtu)),
        ("always_on", Value::b(v.always_on)),
        ("lockdown", Value::b(v.lockdown)),
        ("scope", Value::s(v.scope.as_str())),
        ("phase", Value::s(v.phase.as_str())),
        ("problem", Value::s(&v.problem)),
        ("scope_pending", Value::b(v.scope_pending)),
        ("kill_switch", Value::b(v.kill_switch)),
        ("started_ms", Value::x(v.started_ms)),
    ])
}

/// `aa{sv}`.
pub fn infos_to_value(l: &[VpnInfo]) -> Value {
    Value::Array(Type::Array(Box::new(Type::DictEntry(Box::new(Type::Str), Box::new(Type::Variant)))), l.iter().map(info_to_value).collect())
}

fn phase_of(s: &str) -> VpnPhase {
    match s {
        "android-only" => VpnPhase::AndroidOnly,
        "verifying" => VpnPhase::Verifying,
        "active" => VpnPhase::Active,
        "bypassed" => VpnPhase::Bypassed,
        "blocked" => VpnPhase::Blocked,
        "failsafe" => VpnPhase::Failsafe,
        _ => VpnPhase::Off,
    }
}

/// The inverse of [`info_to_value`] (the CLI and the tests read replies with it); unknown keys are ignored, missing ones default.
pub fn info_from_value(v: &Value) -> Option<VpnInfo> {
    let d = v.as_dict()?;
    let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
    let s = |k: &str| get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let strs = |k: &str| get(k).and_then(Value::as_string_array).unwrap_or_default();
    Some(VpnInfo {
        id: s("id"),
        user_id: get("user").and_then(Value::as_i32).unwrap_or(0),
        package: s("package"),
        label: s("label"),
        icon: s("icon"),
        session: s("session"),
        interface: s("interface"),
        addresses: strs("addresses"),
        routes: strs("routes"),
        dns: strs("dns").iter().filter_map(|x| x.parse().ok()).collect(),
        search_domains: strs("search_domains"),
        mtu: get("mtu").and_then(Value::as_i32).unwrap_or(0),
        always_on: get("always_on").and_then(Value::as_bool).unwrap_or(false),
        lockdown: get("lockdown").and_then(Value::as_bool).unwrap_or(false),
        scope: VpnScope::parse(&s("scope")).unwrap_or_default(),
        phase: phase_of(&s("phase")),
        problem: s("problem"),
        scope_pending: get("scope_pending").and_then(Value::as_bool).unwrap_or(false),
        kill_switch: get("kill_switch").and_then(Value::as_bool).unwrap_or(false),
        started_ms: get("started_ms").and_then(Value::as_i64).unwrap_or(0),
    })
}

pub fn infos_from_value(v: &Value) -> Vec<VpnInfo> {
    v.as_array().map(|a| a.iter().filter_map(info_from_value).collect()).unwrap_or_default()
}

/// Does `new` give a VPN less protection than `old`? Only the shell may do that.
pub fn weakens(old: &VpnOptions, new: &VpnOptions) -> bool {
    (old.kill_switch && !new.kill_switch) || (old.block_ipv6 && !new.block_ipv6) || new.exclude.iter().any(|e| !old.exclude.contains(e))
}

pub struct VpnBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    control: Mutex<Option<Arc<dyn VpnControl>>>,
    last: Mutex<Vec<VpnInfo>>,
    /// The status bar: the key icon (`SetIconVisibility("vpn", connected)`, SystemUI's slot name) follows the list.
    statusbar: Mutex<Option<Arc<dyn rbshell_api::StatusBarHost>>>,
}

impl VpnBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus) -> Arc<VpnBridge> {
        let me = Arc::new(VpnBridge { cfg, bus: bus.downgrade(), control: Mutex::new(None), last: Mutex::new(Vec::new()), statusbar: Mutex::new(None) });
        bus.export(OWN_VPN_PATH, Arc::new(VpnObject(Arc::downgrade(&me))));
        // the shell (re)appeared: it has seen no `Changed` of ours; tell it the current list
        let w = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if let (Some(m), Some(_)) = (w.upgrade(), owner) {
                m.emit_current();
            }
        });
        me
    }

    pub fn attach(&self, control: Arc<dyn VpnControl>) {
        *lock(&self.control) = Some(control);
    }

    pub fn set_statusbar(&self, sb: Arc<dyn rbshell_api::StatusBarHost>) {
        *lock(&self.statusbar) = Some(sb);
    }

    fn control(&self) -> Option<Arc<dyn VpnControl>> {
        lock(&self.control).clone()
    }

    fn emit_current(&self) {
        let list = lock(&self.last).clone();
        self.emit(&list);
    }

    fn props(&self, list: &[VpnInfo], o: &VpnOptions) -> Vec<(String, Value)> {
        vec![
            ("Vpns".into(), infos_to_value(list)),
            ("Count".into(), Value::u(list.len() as u32)),
            ("Connected".into(), Value::b(!list.is_empty())),
            ("SystemScope".into(), Value::b(list.iter().any(|v| v.scope == VpnScope::System && v.phase == VpnPhase::Active))),
            ("ActiveId".into(), Value::s(list.first().map(|v| v.id.as_str()).unwrap_or(""))),
            ("KillSwitch".into(), Value::b(o.kill_switch)),
            ("BlockIpv6".into(), Value::b(o.block_ipv6)),
            ("Exclude".into(), Value::strings(o.exclude.clone())),
        ]
    }

    fn emit(&self, list: &[VpnInfo]) {
        let Some(bus) = self.bus.upgrade() else { return };
        let opts = self.control().map(|c| c.options()).unwrap_or_default();
        let _ = bus.emit(OWN_VPN_PATH, OWN_VPN_IFACE, "Changed", vec![infos_to_value(list)]);
        let changed = Value::dict_sv(self.props(list, &opts));
        let _ = bus.emit(OWN_VPN_PATH, PROPS_IFACE, "PropertiesChanged", vec![Value::s(OWN_VPN_IFACE), changed, Value::strings(Vec::<String>::new())]);
    }

    fn is_shell(&self, c: &Message) -> bool {
        let Some(sender) = c.sender.as_deref() else { return false };
        self.bus.upgrade().and_then(|b| b.owner_of(&self.cfg.shell_name)).as_deref() == Some(sender)
    }
}

impl VpnEvents for VpnBridge {
    fn changed(&self, vpns: &[VpnInfo]) {
        *lock(&self.last) = vpns.to_vec();
        if let Some(sb) = lock(&self.statusbar).clone() {
            sb.set_icon("vpn", !vpns.is_empty());
        }
        self.emit(vpns);
    }
}

struct VpnObject(std::sync::Weak<VpnBridge>);

const VPN_XML: &str = r#"<interface name="com.rubisco.Android.Vpn">
  <method name="List"><arg type="aa{sv}" direction="out"/></method>
  <method name="Get"><arg type="s" name="id" direction="in"/><arg type="a{sv}" direction="out"/></method>
  <method name="SetScope"><arg type="s" name="id" direction="in"/><arg type="s" name="scope" direction="in"/><arg type="a{sv}" name="options" direction="in"/><arg type="s" name="result" direction="out"/><arg type="s" name="message" direction="out"/></method>
  <method name="Disconnect"><arg type="s" name="id" direction="in"/><arg type="b" direction="out"/></method>
  <property name="Vpns" type="aa{sv}" access="read"/>
  <property name="Count" type="u" access="read"/>
  <property name="Connected" type="b" access="read"/>
  <property name="SystemScope" type="b" access="read"/>
  <property name="ActiveId" type="s" access="read"/>
  <property name="KillSwitch" type="b" access="readwrite"/>
  <property name="BlockIpv6" type="b" access="readwrite"/>
  <property name="Exclude" type="as" access="readwrite"/>
  <signal name="Changed"><arg type="aa{sv}" name="vpns"/></signal>
</interface>
<interface name="org.freedesktop.DBus.Properties">
  <method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
  <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
  <method name="Set"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/></method>
  <signal name="PropertiesChanged"><arg type="s"/><arg type="a{sv}"/><arg type="as"/></signal>
</interface>
"#;

fn bad(what: &str) -> MethodError {
    MethodError::invalid_args(what.to_string())
}

impl ObjectHandler for VpnObject {
    fn introspect(&self) -> String {
        VPN_XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        let p = self.0.upgrade().ok_or_else(|| MethodError::failed("shutting down"))?;
        let control = p.control().ok_or_else(|| MethodError::failed("the VPN bridge is not running"))?;
        let member = c.member.as_deref().unwrap_or("");
        match c.interface.as_deref() {
            Some(PROPS_IFACE) => return properties(&p, &*control, c, member),
            Some(i) if i != OWN_VPN_IFACE => return Err(MethodError::unknown_method(member)),
            _ => {}
        }
        match member {
            "List" => Ok(vec![infos_to_value(&control.list())]),
            "Get" => {
                let id = c.body.first().and_then(Value::as_str).ok_or_else(|| bad("id (s)"))?;
                match control.get(id) {
                    Some(v) => Ok(vec![info_to_value(&v)]),
                    None => Err(MethodError::new("com.rubisco.Android.Vpn.UnknownVpn", format!("no VPN {id}"))),
                }
            }
            "SetScope" => {
                let id = c.body.first().and_then(Value::as_str).ok_or_else(|| bad("id (s)"))?;
                let scope = c.body.get(1).and_then(Value::as_str).and_then(VpnScope::parse).ok_or_else(|| bad("scope must be android-only or system"))?;
                let remember = c.body.get(2).and_then(Value::as_dict).and_then(|d| d.into_iter().find(|(k, _)| k == "remember").and_then(|(_, v)| v.as_bool())).unwrap_or(false);
                let caller = if p.is_shell(c) { Caller::Shell } else { Caller::Other };
                let (r, m) = match control.set_scope(id, scope, caller, remember) {
                    ScopeResult::Applied => ("applied", String::new()),
                    ScopeResult::ConsentRequested => ("consent-requested", "the shell asks the user: this app wants to route the whole device".to_string()),
                    ScopeResult::UnknownVpn => ("unknown-vpn", format!("no VPN {id}")),
                    ScopeResult::Refused(why) => ("refused", why),
                };
                Ok(vec![Value::s(r), Value::s(m)])
            }
            "Disconnect" => {
                let id = c.body.first().and_then(Value::as_str).ok_or_else(|| bad("id (s)"))?;
                Ok(vec![Value::b(control.disconnect(id))])
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

fn properties(p: &VpnBridge, control: &dyn VpnControl, c: &Message, member: &str) -> MethodResult {
    let iface = c.body.first().and_then(Value::as_str).ok_or_else(|| bad("interface (s)"))?;
    if iface != OWN_VPN_IFACE {
        return Err(MethodError::new("org.freedesktop.DBus.Error.UnknownInterface", format!("no interface {iface}")));
    }
    let list = control.list();
    let opts = control.options();
    let all = p.props(&list, &opts);
    match member {
        "GetAll" => Ok(vec![Value::dict_sv(all)]),
        "Get" => {
            let name = c.body.get(1).and_then(Value::as_str).ok_or_else(|| bad("name (s)"))?;
            match all.into_iter().find(|(n, _)| n == name) {
                Some((_, v)) => Ok(vec![Value::variant(v)]),
                None => Err(MethodError::new("org.freedesktop.DBus.Error.UnknownProperty", format!("no property {name}"))),
            }
        }
        "Set" => {
            let name = c.body.get(1).and_then(Value::as_str).ok_or_else(|| bad("name (s)"))?;
            let v = match c.body.get(2) {
                Some(Value::Variant(v)) => &**v,
                _ => return Err(bad("value (v)")),
            };
            let mut n = opts.clone();
            match name {
                "KillSwitch" => n.kill_switch = v.as_bool().ok_or_else(|| bad("KillSwitch is a b"))?,
                "BlockIpv6" => n.block_ipv6 = v.as_bool().ok_or_else(|| bad("BlockIpv6 is an as"))?,
                "Exclude" => n.exclude = v.as_string_array().ok_or_else(|| bad("Exclude is an as"))?,
                "Vpns" | "Count" | "Connected" | "SystemScope" | "ActiveId" => return Err(MethodError::new("org.freedesktop.DBus.Error.PropertyReadOnly", format!("{name} is read-only"))),
                _ => return Err(MethodError::new("org.freedesktop.DBus.Error.UnknownProperty", format!("no property {name}"))),
            }
            if weakens(&opts, &n) && !p.is_shell(c) {
                return Err(MethodError::access_denied("only the shell may weaken the VPN protection (kill switch, IPv6 block, exclusions)"));
            }
            control.set_options(n).map_err(MethodError::failed)?;
            Ok(vec![])
        }
        other => Err(MethodError::unknown_method(other)),
    }
}

// =============================================================================================
// The client (what `rbandroid vpn` uses; also what the tests use to look at the object like the shell does)
// =============================================================================================

pub struct VpnClient {
    bus: Bus,
    name: String,
}

impl VpnClient {
    pub fn new(bus: Bus) -> VpnClient {
        VpnClient { bus, name: OWN_NAME.into() }
    }
    pub fn with_name(bus: Bus, name: &str) -> VpnClient {
        VpnClient { bus, name: name.into() }
    }
    fn call(&self, iface: &str, member: &str, body: Vec<Value>) -> Result<Message, String> {
        self.bus.call(Message::method_call(&self.name, OWN_VPN_PATH, iface, member).with_body(body), Some(std::time::Duration::from_secs(30))).map_err(|e| e.to_string())
    }
    pub fn list(&self) -> Result<Vec<VpnInfo>, String> {
        let r = self.call(OWN_VPN_IFACE, "List", vec![])?;
        Ok(r.body.first().map(infos_from_value).unwrap_or_default())
    }
    /// `(result, message)` of `SetScope`.
    pub fn set_scope(&self, id: &str, scope: VpnScope) -> Result<(String, String), String> {
        let r = self.call(OWN_VPN_IFACE, "SetScope", vec![Value::s(id), Value::s(scope.as_str()), Value::empty_dict_sv()])?;
        let s = |i: usize| r.body.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        Ok((s(0), s(1)))
    }
    pub fn disconnect(&self, id: &str) -> Result<bool, String> {
        let r = self.call(OWN_VPN_IFACE, "Disconnect", vec![Value::s(id)])?;
        Ok(r.body.first().and_then(Value::as_bool).unwrap_or(false))
    }
    pub fn options(&self) -> Result<VpnOptions, String> {
        let r = self.call(PROPS_IFACE, "GetAll", vec![Value::s(OWN_VPN_IFACE)])?;
        let d = r.body.first().and_then(Value::as_dict).ok_or("bad reply")?;
        let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
        Ok(VpnOptions {
            kill_switch: get("KillSwitch").and_then(Value::as_bool).unwrap_or(false),
            block_ipv6: get("BlockIpv6").and_then(Value::as_bool).unwrap_or(true),
            exclude: get("Exclude").and_then(Value::as_string_array).unwrap_or_default(),
        })
    }
    fn set_prop(&self, name: &str, v: Value) -> Result<(), String> {
        self.call(PROPS_IFACE, "Set", vec![Value::s(OWN_VPN_IFACE), Value::s(name), Value::variant(v)]).map(|_| ())
    }
    pub fn set_kill_switch(&self, on: bool) -> Result<(), String> {
        self.set_prop("KillSwitch", Value::b(on))
    }
    pub fn set_block_ipv6(&self, on: bool) -> Result<(), String> {
        self.set_prop("BlockIpv6", Value::b(on))
    }
    pub fn set_exclude(&self, prefixes: Vec<String>) -> Result<(), String> {
        self.set_prop("Exclude", Value::strings(prefixes))
    }
}

// =============================================================================================
// `rbandroid vpn ...`
// =============================================================================================

pub const VPN_USAGE: &str = "usage: rbandroid vpn status [--json] | use-for-system [ID] | android-only [ID] | disconnect [ID] | kill-switch on|off | block-ipv6 on|off | exclude PREFIX[,PREFIX...]|none";

/// The text `status` prints for the list.
pub fn format_status(list: &[VpnInfo], o: &VpnOptions) -> String {
    if list.is_empty() {
        return "no Android VPN is running\n".to_string();
    }
    let mut s = String::new();
    for v in list {
        s.push_str(&format!("{} ({})  {}\n", v.label, v.package, v.id));
        s.push_str(&format!("  session   {}\n", if v.session.is_empty() { "-" } else { &v.session }));
        s.push_str(&format!("  scope     {}   host side: {}{}\n", v.scope.as_str(), v.phase.as_str(), if v.scope_pending { "   (waiting for your answer in the shell)" } else { "" }));
        if !v.interface.is_empty() {
            s.push_str(&format!("  tunnel    {}  {}  mtu {}\n", v.interface, v.addresses.join(", "), v.mtu));
            s.push_str(&format!("  routes    {}\n", v.routes.join(", ")));
            s.push_str(&format!("  dns       {}\n", v.dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ")));
        }
        if !v.problem.is_empty() {
            s.push_str(&format!("  problem   {}\n", v.problem));
        }
        if v.always_on {
            s.push_str(&format!("  always-on{}\n", if v.lockdown { " with lockdown" } else { "" }));
        }
    }
    s.push_str(&format!("kill switch {}, IPv6 block {}, exclusions {}\n", if o.kill_switch { "on" } else { "off" }, if o.block_ipv6 { "on" } else { "off" }, if o.exclude.is_empty() { "none".to_string() } else { o.exclude.join(",") }));
    s
}

fn onoff(a: &str) -> Result<bool, String> {
    match a {
        "on" | "true" | "yes" => Ok(true),
        "off" | "false" | "no" => Ok(false),
        _ => Err(format!("{a:?} is not on or off")),
    }
}

/// The command line of `rbandroid vpn`; `bus` is the session bus address (`None`: the environment's).
pub fn run_cli(bus: Option<&str>, args: &[String]) -> i32 {
    use std::time::Duration;
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let b = Bus::connect(crate::dbus::BusConfig { address: bus.map(str::to_string), label: "rbandroid-vpn".into(), ..Default::default() });
    if !b.wait_connected(Duration::from_secs(3)) {
        eprintln!("rbandroid vpn: no session bus");
        return 1;
    }
    if !matches!(b.get_name_owner(OWN_NAME), Ok(Some(_))) {
        eprintln!("rbandroid vpn: {OWN_NAME} is not on the session bus (is Android running?)");
        return 1;
    }
    let c = VpnClient::new(b);
    let pick = |c: &VpnClient, id: Option<&&str>| -> Result<String, String> {
        if let Some(i) = id {
            return Ok((*i).to_string());
        }
        let l = c.list()?;
        match l.as_slice() {
            [one] => Ok(one.id.clone()),
            [] => Err("no Android VPN is running".into()),
            _ => Err(format!("several VPNs are running, name one: {}", l.iter().map(|v| v.id.as_str()).collect::<Vec<_>>().join(" "))),
        }
    };
    let r: Result<i32, String> = (|| match a.as_slice() {
        ["status"] | [] => {
            print!("{}", format_status(&c.list()?, &c.options()?));
            Ok(0)
        }
        ["status", "--json"] => {
            let l = c.list()?;
            let o = c.options()?;
            let one = |v: &VpnInfo| {
                format!(
                    "{{\"id\":{:?},\"package\":{:?},\"label\":{:?},\"session\":{:?},\"scope\":{:?},\"phase\":{:?},\"interface\":{:?},\"problem\":{:?}}}",
                    v.id, v.package, v.label, v.session, v.scope.as_str(), v.phase.as_str(), v.interface, v.problem
                )
            };
            println!("{{\"vpns\":[{}],\"kill_switch\":{},\"block_ipv6\":{},\"exclude\":{:?}}}", l.iter().map(one).collect::<Vec<_>>().join(","), o.kill_switch, o.block_ipv6, o.exclude);
            Ok(0)
        }
        ["use-for-system", rest @ ..] | ["android-only", rest @ ..] if rest.len() <= 1 => {
            let id = pick(&c, rest.first())?;
            let scope = if a[0] == "android-only" { VpnScope::AndroidOnly } else { VpnScope::System };
            let (res, msg) = c.set_scope(&id, scope)?;
            match res.as_str() {
                "applied" => {
                    println!("{id}: {}", scope.as_str());
                    Ok(0)
                }
                "consent-requested" => {
                    println!("{id}: waiting for you to accept \"route your whole device\" in the shell (nothing changed yet)");
                    Ok(3)
                }
                _ => {
                    eprintln!("rbandroid vpn: {res}: {msg}");
                    Ok(1)
                }
            }
        }
        ["disconnect", rest @ ..] if rest.len() <= 1 => {
            let id = pick(&c, rest.first())?;
            if c.disconnect(&id)? {
                println!("{id}: disconnected");
                Ok(0)
            } else {
                eprintln!("rbandroid vpn: {id}: nothing to disconnect");
                Ok(1)
            }
        }
        ["kill-switch", v] => c.set_kill_switch(onoff(v)?).map(|_| 0),
        ["block-ipv6", v] => c.set_block_ipv6(onoff(v)?).map(|_| 0),
        ["exclude", v] => c.set_exclude(if *v == "none" { vec![] } else { v.split(',').map(str::to_string).collect() }).map(|_| 0),
        _ => {
            eprintln!("{VPN_USAGE}");
            Ok(2)
        }
    })();
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("rbandroid vpn: {e}");
            1
        }
    }
}
