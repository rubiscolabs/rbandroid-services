//! Android VPNs for the rest of the system (docs/svc/net.md "Android VPNs for the whole system", docs/core/rbshell.md 3.8):
//! builds the `rbvpn` manager over the network system and hands it to the shell bridge (`com.rubisco.Android.Vpn`).
//!
//! Environment (read once, at wiring):
//! * `RB_VPN_HOST=routes|gateway|none` (default `none`: a `system` request is refused, nothing on the host can change):
//!   `routes` = policy routes + resolved DNS + kill switch on THIS host (needs CAP_NET_ADMIN in the host's network namespace and
//!   the system bus: the rootful phone / OS); `gateway` = the rootless SOCKS5 + DNS gateway (`RB_VPN_SOCKS=unix:PATH|tcp:127.0.0.1:PORT`,
//!   default `unix:$XDG_RUNTIME_DIR/rubisco-vpn-socks.sock`; `RB_VPN_DNS=127.0.0.1:PORT`).
//! * `RB_VPN_OPTIONS=FILE`: where the kill switch / IPv6 / exclusion settings persist (default: `rbvpn-options` in `RB_NET_STATE`).

use std::sync::Arc;
use std::time::Duration;

use rbshell::labels::EntryLabels;
use rbshell::ShellBridge;
use rbsvc_net::NetSystem;
use rbvpn::controller::{Controller, Settings};
use rbvpn::hostnet::{KernelHostNet, ProcessRunner};
use rbvpn::manager::{AppInfo, HostSide, NetBackend, NoAppInfo, VpnManager};
use rbvpn::prober::SystemProber;
use rbvpn::socks::{GatewayConfig, Listen};

struct Entries(EntryLabels);

impl AppInfo for Entries {
    fn label(&self, package: &str) -> Option<String> {
        rbshell::labels::AppLabels::label(&self.0, package)
    }
    fn icon(&self, package: &str) -> Option<String> {
        self.0.icon(package)
    }
}

fn log(m: impl AsRef<str>) {
    eprintln!("rbserver: vpn: {}", m.as_ref());
}

/// `unix:PATH` or `tcp:ADDR` (a loopback address) -> where the SOCKS5 gateway listens.
pub fn parse_listen(s: &str) -> Option<Listen> {
    if let Some(p) = s.strip_prefix("unix:") {
        return Some(Listen::Unix(p.into()));
    }
    s.strip_prefix("tcp:").and_then(|a| a.parse().ok()).map(Listen::Loopback)
}

/// The host side chosen by `RB_VPN_HOST`.
pub fn host_side_from_env() -> HostSide {
    match std::env::var("RB_VPN_HOST").unwrap_or_default().as_str() {
        "routes" => {
            let dns: Arc<dyn rbshell_api::vpn::HostDns> = rbshell::device::SystemDevice::new(Default::default()).resolved();
            match KernelHostNet::open(Box::new(ProcessRunner), Some(dns)) {
                Ok(h) => HostSide::Routes(Controller::new(Box::new(h), Box::new(SystemProber::default()), Settings::default())),
                Err(e) => {
                    log(format!("RB_VPN_HOST=routes: cannot open rtnetlink ({e}): system scope is refused"));
                    HostSide::None
                }
            }
        }
        "gateway" => {
            let socks = std::env::var("RB_VPN_SOCKS").ok().and_then(|s| parse_listen(&s)).unwrap_or_else(|| {
                let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| ".".into());
                Listen::Unix(format!("{dir}/rubisco-vpn-socks.sock").into())
            });
            let dns = std::env::var("RB_VPN_DNS").ok().and_then(|s| s.parse().ok());
            HostSide::Gateway(GatewayConfig { socks, dns, allowed_uid: None, dns_port: 53 })
        }
        _ => HostSide::None,
    }
}

/// Builds the manager, follows the network system, serves the D-Bus object. Returns the manager (tests, diagnostics).
pub fn wire(bridge: &Arc<ShellBridge>, net: &Arc<NetSystem>) -> Arc<VpnManager> {
    let apps: Arc<dyn AppInfo> = if std::env::var_os("RB_VPN_NO_LABELS").is_some() { Arc::new(NoAppInfo) } else { Arc::new(Entries(EntryLabels::new(bridge.config()))) };
    let side = host_side_from_env();
    let kind = match &side {
        HostSide::Routes(_) => "routes",
        HostSide::Gateway(_) => "gateway",
        HostSide::None => "none",
    };
    let mgr = VpnManager::new(Arc::new(NetBackend(net.clone())), apps, side);
    let opts = std::env::var("RB_VPN_OPTIONS").ok().filter(|s| !s.is_empty()).or_else(|| std::env::var("RB_NET_STATE").ok().filter(|s| !s.is_empty()).map(|d| format!("{d}/rbvpn-options")));
    if let Some(f) = opts {
        mgr.persist_options(f);
    }
    mgr.set_events(bridge.attach_vpn(mgr.clone()));
    let m = mgr.clone();
    net.watch_vpns(move |_| m.refresh());
    mgr.spawn_timer(Duration::from_millis(500));
    log(format!("host side: {kind}; com.rubisco.Android.Vpn served"));
    mgr
}

/// Without the shell bridge (the VM rig, a headless Android): the same manager, no D-Bus object.
///
/// TEST hooks (only the rig sets them; every use is logged):
/// * `RB_VPN_TEST_SCOPE_FILE=PATH`: the rig stands in for the shell. Whenever the file's text (`system` / `android-only` / `disconnect`) changes, the
///   manager gets `set_scope(first VPN, that scope)` / `disconnect(first VPN)` as the shell would after the user accepted.
pub fn wire_headless(net: &Arc<NetSystem>) -> Option<Arc<VpnManager>> {
    if std::env::var("RB_VPN_HOST").unwrap_or_default().is_empty() || crate::shellglue::enabled_by_env() {
        return None;
    }
    let mgr = VpnManager::new(Arc::new(NetBackend(net.clone())), Arc::new(NoAppInfo), host_side_from_env());
    let m = mgr.clone();
    let file = std::env::var("RB_VPN_TEST_SCOPE_FILE").ok().filter(|s| !s.is_empty());
    let last_cmd = std::sync::Mutex::new(String::new());
    let last_line = std::sync::Mutex::new(String::new());
    let tick = move |m: &Arc<VpnManager>| {
        use rbshell_api::vpn::{Caller, VpnControl, VpnScope};
        m.refresh();
        let list = VpnControl::list(&**m);
        if let (Some(f), Some(v)) = (&file, list.first()) {
            let want = std::fs::read_to_string(f).unwrap_or_default().trim().to_string();
            let mut last = last_cmd.lock().unwrap();
            if !want.is_empty() && *last != want {
                if let Some(scope) = VpnScope::parse(&want) {
                    let r = VpnControl::set_scope(&**m, &v.id, scope, Caller::Shell, false);
                    log(format!("TEST hook {f}: set_scope({}, {}) as the shell -> {r:?}", v.id, scope.as_str()));
                } else if want == "disconnect" {
                    let r = VpnControl::disconnect(&**m, &v.id);
                    log(format!("TEST hook {f}: disconnect({}) as the shell -> {r}", v.id));
                }
                *last = want;
            }
        }
        let line = list.iter().map(|i| format!("vpn {}: scope {} phase {} {}", i.id, i.scope.as_str(), i.phase.as_str(), i.problem)).collect::<Vec<_>>().join("; ");
        let mut l = last_line.lock().unwrap();
        if *l != line {
            log(&line);
            *l = line;
        }
    };
    let m2 = mgr.clone();
    let tick = Arc::new(tick);
    let t1 = tick.clone();
    net.watch_vpns(move |_| t1(&m2));
    let m3 = mgr.clone();
    std::thread::Builder::new()
        .name("rbvpn-headless".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            tick(&m3);
        })
        .ok();
    log("headless: the VPN manager runs without the shell bridge");
    Some(mgr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_listens_where_the_environment_says() {
        assert_eq!(parse_listen("unix:/run/user/1000/vpn.sock"), Some(Listen::Unix("/run/user/1000/vpn.sock".into())));
        assert_eq!(parse_listen("tcp:127.0.0.1:1080"), Some(Listen::Loopback("127.0.0.1:1080".parse().unwrap())));
        assert_eq!(parse_listen("tcp:nonsense"), None);
        assert_eq!(parse_listen("/just/a/path"), None);
    }
}

// =============================================================================================
// Binding the VPN app's service: `Vpn.bindVpnService` / `unbindVpnService` (what makes `VpnService.onRevoke()` reach the app)
// =============================================================================================

/// The `EffectSink` of the network system over the activity manager: `BindVpnService` binds the app's `VpnService` as the system (action
/// `android.net.VpnService`, `BIND_AUTO_CREATE`); the service answers with its `Callback` binder; `RevokeAndUnbindVpnService` sends it
/// `LAST_CALL_TRANSACTION` (= `VpnService.onRevoke()`) and unbinds. Everything else is logged like the default sink.
pub struct AmVpnBinder {
    am: Arc<rbsvc_am::Core>,
    /// (user, package) -> (our `IServiceConnection`, the service's callback binder once `connected` arrived)
    conns: std::sync::Mutex<std::collections::HashMap<(i32, String), (rbbinder::SpIBinder, Arc<std::sync::Mutex<Option<rbbinder::SpIBinder>>>)>>,
}

impl AmVpnBinder {
    pub fn new(am: Arc<rbsvc_am::Core>) -> Arc<AmVpnBinder> {
        Arc::new(AmVpnBinder { am, conns: Default::default() })
    }

    fn bind(&self, package: &str, class: &str, user_id: i32) {
        let slot: Arc<std::sync::Mutex<Option<rbbinder::SpIBinder>>> = Arc::default();
        let s2 = slot.clone();
        // `IServiceConnection.connected(in ComponentName name, IBinder service, boolean dead)` (oneway, code 1)
        let conn = rbbinder::SpIBinder::new_local(rbbinder::binder::FnService {
            descriptor: "android.app.IServiceConnection".into(),
            f: move |code: u32, d: &mut rbbinder::Parcel, _r: &mut rbbinder::Parcel, _f: u32| {
                if code == 1 && d.enforce_interface("android.app.IServiceConnection") {
                    let _ = d.read_i32();
                    let _ = <rbabi_intent::ComponentName as rbbinder::parcelable::Parcelable>::read_from_parcel(d);
                    *s2.lock().unwrap() = d.read_strong_binder().ok().flatten();
                }
                0
            },
        });
        if let Some((old, _)) = self.conns.lock().unwrap().insert((user_id, package.to_string()), (conn.clone(), slot)) {
            self.am.unbind_service(&old);
        }
        let am = self.am.clone();
        let (package, class) = (package.to_string(), class.to_string());
        std::thread::spawn(move || {
            for _ in 0..40 {
                let mut intent = rbabi_intent::Intent::with_action("android.net.VpnService");
                intent.set_component(Some(rbabi_intent::ComponentName::new(&package, &class)));
                match am.bind_service_as_system(intent, None, &conn, 1 /* BIND_AUTO_CREATE */, "android", user_id) {
                    Ok(1) => {
                        log(format!("bound {package}/{class} as the system (VpnService.onBind)"));
                        return;
                    }
                    Ok(rbsvc_am::ops::BIND_SYSTEM_RETRY) => std::thread::sleep(Duration::from_millis(250)),
                    other => {
                        log(format!("cannot bind {package}/{class}: {other:?}"));
                        return;
                    }
                }
            }
        });
    }

    fn revoke(&self, package: &str, user_id: i32) {
        let Some((conn, slot)) = self.conns.lock().unwrap().remove(&(user_id, package.to_string())) else {
            log(format!("revoke {package}: it was never bound"));
            return;
        };
        let service = slot.lock().unwrap().clone();
        match service {
            Some(b) => {
                // `VpnService.Callback.onTransact(LAST_CALL_TRANSACTION)` = `onRevoke()`
                let d = rbbinder::Parcel::new();
                let r = b.transact(rbbinder::binder::LAST_CALL_TRANSACTION, &d, 0);
                log(format!("revoked {package}: onRevoke transaction -> {r:?}"));
            }
            None => log(format!("revoke {package}: its service never answered the bind")),
        }
        self.am.unbind_service(&conn);
    }
}

impl rbsvc_net::EffectSink for AmVpnBinder {
    fn handle(&self, e: &rbnet::Effect) {
        match e {
            rbnet::Effect::BindVpnService { package, class, user_id } => self.bind(package, class, *user_id),
            rbnet::Effect::RevokeAndUnbindVpnService { package, user_id } => self.revoke(package, *user_id),
            other => eprintln!("rbsvc-net: effect {other:?}"),
        }
    }
}

/// Installs [`AmVpnBinder`] as the network system's effect sink (the activity manager exists by now).
pub fn bind_sink(net: &Arc<NetSystem>, am: Arc<rbsvc_am::Core>) {
    net.set_effect_sink(AmVpnBinder::new(am));
}
