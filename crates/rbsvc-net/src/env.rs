//! What the network services need to know about the rest of the system (permissions, packages): the
//! [`rbnet::Host`] seam made `Send + Sync`, plus a default for tests / the bring-up.

use rbnet::consts::*;

/// `rbnet::Host` + who owns a uid. The integrator implements it over the permission and package services
/// (`rbserver::netface::set_env`).
pub trait NetEnv: rbnet::Host + Send + Sync {
    /// A package of the uid (`getPackagesForUid(uid)[0]`), used as the caller's package when the call carries none.
    fn package_of_uid(&self, _uid: i32) -> Option<String> {
        None
    }
}

/// uid 0 / system / shell hold every permission; apps hold the normal permissions of the network family; every
/// package "belongs" to every uid; package uids are looked up in `packages`.
#[derive(Default)]
pub struct OpenEnv {
    pub packages: std::sync::Mutex<std::collections::BTreeMap<String, i32>>,
    /// Services declared with `BIND_VPN_SERVICE` (package/class), everything else is "not found".
    pub vpn_services: std::sync::Mutex<std::collections::BTreeSet<(String, String)>>,
}

impl OpenEnv {
    pub fn add_package(&self, package: &str, uid: i32) {
        self.packages.lock().unwrap().insert(package.into(), uid);
    }
    pub fn add_vpn_service(&self, package: &str, class: &str) {
        self.vpn_services.lock().unwrap().insert((package.into(), class.into()));
    }
}

/// Permissions an ordinary installed app holds without asking (normal permissions of the network family).
const APP_PERMISSIONS: &[&str] = &[
    PERM_ACCESS_NETWORK_STATE,
    PERM_CHANGE_NETWORK_STATE,
    "android.permission.ACCESS_WIFI_STATE",
    "android.permission.CHANGE_WIFI_STATE",
    "android.permission.CHANGE_WIFI_MULTICAST_STATE",
    "android.permission.INTERNET",
];

impl rbnet::Host for OpenEnv {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        matches!(uid, 0 | 1000 | 2000) || APP_PERMISSIONS.contains(&permission)
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.lock().unwrap().get(package).copied().map(|u| user_id * PER_USER_RANGE + u % PER_USER_RANGE)
    }
    fn uid_has_package(&self, uid: i32, package: &str) -> bool {
        let p = self.packages.lock().unwrap();
        p.is_empty() || p.get(package).is_some_and(|u| *u == uid)
    }
    fn vpn_service_permission(&self, package: &str, class: &str, _user_id: i32) -> Option<String> {
        self.vpn_services.lock().unwrap().contains(&(package.into(), class.into())).then(|| "android.permission.BIND_VPN_SERVICE".to_string())
    }
    fn targets_at_least_q(&self, _package: &str) -> bool {
        true
    }
}

impl NetEnv for OpenEnv {
    fn package_of_uid(&self, uid: i32) -> Option<String> {
        self.packages.lock().unwrap().iter().find(|(_, u)| **u == uid).map(|(p, _)| p.clone())
    }
}
