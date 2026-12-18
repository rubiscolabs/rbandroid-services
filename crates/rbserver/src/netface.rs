//! The networking services (`connectivity`, `network_management`, `netpolicy`, `netstats`, `wifi`, `ethernet`,
//! `tethering`, `vpn_management`) as [`TableFace`]s over the method tables of `rbsvc_net::tables`, with the real
//! answers of `rbsvc-net` (ConnectivityService + VPN + policy + wifi over `rbnet`) plugged in by method name.
//!
//! What is real: everything listed in docs/svc/net.md (the methods of docs/core/rbnet.md section 9). Every other
//! method still gets the neutral value of its return type and is logged once as `FACE ... NEUTRAL`
//! (`network_management`, `netstats` sessions/`NetworkStats`, the wifi management methods, Ethernet listeners).
//!
//! Environment knobs (read once, in [`build`]):
//! * `RB_NET_HOST=0` disables the default host (the container's `eth0`, name from `RB_NET_IFACE`, DNS from
//!   `RB_NET_RESOLV` = `/etc/resolv.conf`): then networks only come from `net_system().host_network_changed(..)`.
//! * `RB_NET_KERNEL=1`: apply netd operations to the kernel (rtnetlink) and create real tun devices for `establishVpn`
//!   (needs CAP_NET_ADMIN: rbserver in the guest). Off by default so that a run outside the guest never changes a network.
//! * `RB_NET_SOCKETS=DIR`: serve `fwmarkd` and `dnsproxyd` in DIR (`/dev/socket` in the guest). Off by default: the
//!   marking needs CAP_NET_ADMIN and an answering server that cannot mark would fail apps' `connect()`.
//! * `RB_NET_PROBE=off|default|URL` (default off: the Host's network is declared validated): validate the network with the
//!   `NetworkMonitor` HTTP probe (`rbnet::probe`: 204 = validated, 200..399 = captive portal, else failed + retry);
//!   `RB_NET_CAPTIVE_PORTAL_MODE=0|1|2` (`Settings.Global.captive_portal_mode`, 0 = no probe, validated).
//! * `RB_NET_VPN_STATUS=FILE`: JSON written whenever the VPN changes (for `rbandroid-vpnd`).
//! * `RB_NET_STATE=DIR`: where the VPN settings persist (consent, always-on, system-scope consent, app exclusions); in memory without it.

use std::sync::{Arc, OnceLock};

use rbabi_intent::{ComponentName, Intent};
use rbnet::Host;
use rbnet::consts::PER_USER_RANGE;
use rbsvc_net::{Eth0Host, LogSink, NetEnv, NetOptions, NetSystem, OpenEnv};

use crate::facade::TableFace;
use crate::netface_data::*;
use crate::stub::TraceLog;
use rbmisc::binder::Reply;

fn face(service: &str, descriptor: &str, rows: &[MethodRow], log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(service, descriptor, log.clone());
    for (i, (name, ret, oneway)) in rows.iter().enumerate() {
        let reply = if *oneway { Some(Reply::Void) } else if *ret == "void" { Some(Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    f
}

static ENV: OnceLock<Arc<dyn NetEnv>> = OnceLock::new();
static SYSTEM: OnceLock<Arc<NetSystem>> = OnceLock::new();

/// Plugs the permission and package services (call before [`build`]; without it a permissive default is used:
/// every package is "installed", VPN services are not found, apps hold the normal network permissions).
pub fn set_env(env: Arc<dyn NetEnv>) {
    let _ = ENV.set(env);
}

/// The network system built by [`build`] (the container manager's push API and `vpn_status`).
pub fn net_system() -> Option<Arc<NetSystem>> {
    SYSTEM.get().cloned()
}

/// `NetEnv` over the activity manager's seams (`rbsvc_am::PackageQuery` / `PermissionQuery`), i.e. the package and
/// permission services.
pub struct PkgPermEnv {
    pub pkgs: Arc<dyn rbsvc_am::PackageQuery>,
    pub perms: Arc<dyn rbsvc_am::PermissionQuery>,
}

impl Host for PkgPermEnv {
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        matches!(uid, 0 | 1000) || self.perms.check_permission(permission, pid, uid)
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.pkgs.application_info(package, user_id).map(|a| a.uid)
    }
    fn uid_has_package(&self, uid: i32, package: &str) -> bool {
        uid == 0 || self.pkgs.packages_for_uid(uid).iter().any(|p| p == package)
    }
    fn vpn_service_permission(&self, package: &str, class: &str, user_id: i32) -> Option<String> {
        let mut i = Intent::with_action("android.net.VpnService");
        i.set_component(Some(ComponentName::new(package, class)));
        self.pkgs.resolve_service(&i, None, user_id).map(|s| s.permission.unwrap_or_default())
    }
    fn targets_at_least_q(&self, package: &str) -> bool {
        self.pkgs.application_info(package, 0).is_some_and(|a| a.target_sdk_version >= 29)
    }
}

impl NetEnv for PkgPermEnv {
    fn package_of_uid(&self, uid: i32) -> Option<String> {
        let _ = PER_USER_RANGE;
        self.pkgs.packages_for_uid(uid).into_iter().next()
    }
}

fn env_flag(name: &str) -> Option<bool> {
    std::env::var(name).ok().map(|v| v != "0" && !v.is_empty())
}

pub fn options_from_env() -> NetOptions {
    let kernel = env_flag("RB_NET_KERNEL").unwrap_or(false);
    NetOptions {
        socket_dir: std::env::var("RB_NET_SOCKETS").ok().filter(|s| !s.is_empty()).map(Into::into),
        apply_netd: kernel,
        kernel_tun: kernel,
        vpn_status_file: std::env::var("RB_NET_VPN_STATUS").ok().filter(|s| !s.is_empty()).map(Into::into),
        state_dir: std::env::var("RB_NET_STATE").ok().filter(|s| !s.is_empty()).map(Into::into),
    }
}

/// The mapping of rbnet's default network onto the job scheduler's connectivity constraint (JobScheduler's
/// `ConnectivityController`: INTERNET + VALIDATED, then NOT_METERED / NOT_ROAMING / TRANSPORT_CELLULAR per job).
pub fn job_network(d: &rbsvc_net::DefaultNetwork) -> rbmisc::job::JobNetwork {
    rbmisc::job::JobNetwork { connected: d.present && d.internet, validated: d.validated, metered: d.metered, roaming: d.roaming, cellular: d.cellular }
}

/// Make the job scheduler follow the default network (call once both the net system and the misc system exist).
pub fn wire_job_network() {
    if let (Some(net), Some(misc)) = (net_system(), crate::miscface::misc_system()) {
        net.watch_default_network(move |d| misc.job_set_network_caps(job_network(d)));
    }
}

pub fn build(log: &Arc<TraceLog>) -> Vec<TableFace> {
    let env: Arc<dyn NetEnv> = ENV.get().cloned().unwrap_or_else(|| Arc::new(OpenEnv::default()));
    let host: Option<Box<dyn rbsvc_net::NetworkHost>> = if env_flag("RB_NET_HOST").unwrap_or(true) {
        let iface = std::env::var("RB_NET_IFACE").unwrap_or_else(|_| "eth0".into());
        let resolv = std::env::var("RB_NET_RESOLV").unwrap_or_else(|_| "/etc/resolv.conf".into());
        Some(Box::new(Eth0Host::new(&iface, resolv).with_probe(rbsvc_net::ProbeSettings::from_env())))
    } else {
        None
    };
    let sys = NetSystem::new(env, Arc::new(LogSink), host, options_from_env());
    sys.start();
    let _ = SYSTEM.set(sys.clone());

    let mut handlers: std::collections::HashMap<&str, rbsvc_net::handlers::Table> = rbsvc_net::handlers::all(&sys).into_iter().collect();
    rbsvc_net::SERVICES
        .iter()
        .map(|(name, desc, rows)| {
            let mut f = face(name, desc, rows, log);
            for (method, h) in handlers.remove(name).unwrap_or_default() {
                f = f.handle(method, h);
            }
            f
        })
        .collect()
}

#[cfg(test)]
mod job_net_tests {
    use super::*;
    use rbmisc::job::*;

    #[test]
    fn default_network_maps_to_job_constraints() {
        let d = rbsvc_net::DefaultNetwork { present: true, internet: true, validated: true, ethernet: true, ..Default::default() };
        let n = job_network(&d);
        assert!(n.satisfies(NETWORK_TYPE_ANY) && n.satisfies(NETWORK_TYPE_UNMETERED) && n.satisfies(NETWORK_TYPE_NOT_ROAMING) && !n.satisfies(NETWORK_TYPE_CELLULAR));
        assert!(!job_network(&rbsvc_net::DefaultNetwork::default()).satisfies(NETWORK_TYPE_ANY));
        assert!(!job_network(&rbsvc_net::DefaultNetwork { validated: false, ..d }).satisfies(NETWORK_TYPE_ANY));
        assert!(!job_network(&rbsvc_net::DefaultNetwork { metered: true, ..d }).satisfies(NETWORK_TYPE_UNMETERED));
        assert!(job_network(&rbsvc_net::DefaultNetwork { metered: true, cellular: true, ..d }).satisfies(NETWORK_TYPE_CELLULAR));
    }
}
