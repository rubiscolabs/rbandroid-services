//! Test doubles shared by the unit and integration tests: a [`FakeHost`] with a package table and
//! a permission model, and helpers to drive [`crate::ConnectivityService`].

use std::collections::{BTreeMap, BTreeSet};

use crate::consts::*;
use crate::host::*;

/// A configurable [`Host`].
#[derive(Debug, Clone, Default)]
pub struct FakeHost {
    /// package -> (uid, service classes -> required permission, targets >= Q)
    pub packages: BTreeMap<String, PkgInfo>,
    /// (uid, permission) pairs granted; uid 0 and 1000 are granted everything.
    pub grants: BTreeSet<(i32, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct PkgInfo {
    pub uid: i32,
    pub services: BTreeMap<String, String>,
    pub targets_q: bool,
}

impl FakeHost {
    pub fn new() -> FakeHost {
        FakeHost::default()
    }
    pub fn add_package(&mut self, package: &str, uid: i32) -> &mut PkgInfo {
        self.packages.insert(package.into(), PkgInfo { uid, services: BTreeMap::new(), targets_q: true });
        self.packages.get_mut(package).unwrap()
    }
    pub fn grant(&mut self, uid: i32, perm: &str) {
        self.grants.insert((uid, perm.to_string()));
    }
    /// An ordinary app: ACCESS_NETWORK_STATE, CHANGE_NETWORK_STATE and INTERNET (all normal permissions).
    pub fn add_app(&mut self, package: &str, uid: i32) {
        self.add_package(package, uid);
        for p in [PERM_ACCESS_NETWORK_STATE, PERM_CHANGE_NETWORK_STATE, PERM_INTERNET] {
            self.grant(uid, p);
        }
    }
    /// An app with a `VpnService` named `<package>.Vpn` protected by BIND_VPN_SERVICE.
    pub fn add_vpn_app(&mut self, package: &str, uid: i32) {
        self.add_app(package, uid);
        self.packages.get_mut(package).unwrap().services.insert(format!("{package}.Vpn"), PERM_BIND_VPN_SERVICE.into());
    }
}

impl Host for FakeHost {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        uid == ROOT_UID || uid == SYSTEM_UID || self.grants.contains(&(uid, permission.to_string()))
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.get(package).map(|p| p.uid % PER_USER_RANGE + user_id * PER_USER_RANGE)
    }
    fn uid_has_package(&self, uid: i32, package: &str) -> bool {
        uid == SYSTEM_UID || uid == ROOT_UID || self.packages.get(package).map_or(false, |p| p.uid == uid)
    }
    fn vpn_service_permission(&self, package: &str, class: &str, _user_id: i32) -> Option<String> {
        self.packages.get(package).and_then(|p| p.services.get(class).cloned())
    }
    fn targets_at_least_q(&self, package: &str) -> bool {
        self.packages.get(package).map_or(false, |p| p.targets_q)
    }
}

/// Collect the callbacks (callback id, event) of an effect list.
pub fn callbacks(effects: &[Effect]) -> Vec<(CallbackId, CallbackEvent)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Callback { callback, event, .. } => Some((*callback, event.clone())),
            _ => None,
        })
        .collect()
}

/// Compact names of the callbacks for one callback id: `["Available(100)", "Lost(100)"]`.
pub fn cb_names(effects: &[Effect], id: CallbackId) -> Vec<String> {
    callbacks(effects)
        .into_iter()
        .filter(|(c, _)| *c == id)
        .map(|(_, e)| {
            let n = match &e {
                CallbackEvent::Available { .. } => "Available",
                CallbackEvent::Losing { .. } => "Losing",
                CallbackEvent::Lost { .. } => "Lost",
                CallbackEvent::Unavailable => "Unavailable",
                CallbackEvent::CapabilitiesChanged { .. } => "CapsChanged",
                CallbackEvent::LinkPropertiesChanged { .. } => "LpChanged",
                CallbackEvent::Suspended { .. } => "Suspended",
                CallbackEvent::Resumed { .. } => "Resumed",
                CallbackEvent::BlockedStatusChanged { .. } => "Blocked",
            };
            match e.network() {
                Some(net) => format!("{n}({})", net.net_id),
                None => n.to_string(),
            }
        })
        .collect()
}
