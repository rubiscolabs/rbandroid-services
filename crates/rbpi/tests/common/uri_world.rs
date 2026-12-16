//! A scriptable [`UriEnv`] for the grants core tests.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rbabi_intent::{PatternMatcher, Uri};
use rbpi::core::uri::*;

pub const OWNER: i32 = 10010; // com.owner: owns the providers
pub const SRC: i32 = 10020; // com.src: a normal app
pub const TGT: i32 = 10030; // com.tgt: another normal app
pub const OTHER: i32 = 10040;

pub struct UWorld {
    pub providers: RefCell<BTreeMap<String, ProviderInfo>>,
    pub packages: RefCell<BTreeMap<String, i32>>,
    /// (permission, uid)
    pub perms: RefCell<BTreeSet<(String, i32)>>,
    /// uids for which the force-provider says yes
    pub forced_ok: RefCell<BTreeSet<i32>>,
    pub hidden_packages: RefCell<BTreeSet<String>>,
}

pub fn pat(p: &str, t: i32) -> PatternMatcher {
    PatternMatcher::new(p, t).unwrap()
}

pub fn prov(authority: &str, exported: bool, grant: bool) -> ProviderInfo {
    ProviderInfo {
        authority: authority.into(),
        package: "com.owner".into(),
        name: "com.owner.Provider".into(),
        uid: OWNER,
        exported,
        grant_uri_permissions: grant,
        ..Default::default()
    }
}

impl UWorld {
    pub fn new() -> UWorld {
        let w = UWorld {
            providers: Default::default(),
            packages: Default::default(),
            perms: Default::default(),
            forced_ok: Default::default(),
            hidden_packages: Default::default(),
        };
        for (p, u) in [("com.owner", OWNER), ("com.src", SRC), ("com.tgt", TGT), ("com.other", OTHER)] {
            w.packages.borrow_mut().insert(p.into(), u);
        }
        w
    }
    pub fn add(&self, p: ProviderInfo) {
        for a in p.authority.split(';') {
            self.providers.borrow_mut().insert(a.to_string(), p.clone());
        }
    }
    pub fn grant(&self, perm: &str, uid: i32) {
        self.perms.borrow_mut().insert((perm.into(), uid));
    }
}

impl ProviderLookup for UWorld {
    fn resolve_content_provider(&self, authority: &str, _user_id: i32, _calling_uid: i32) -> Option<ProviderInfo> {
        self.providers.borrow().get(authority).cloned()
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.borrow().get(package).map(|u| u + user_id.max(0) * 100000)
    }
}

impl PermissionChecker for UWorld {
    fn check_uid_permission(&self, permission: &str, uid: i32) -> bool {
        uid == 0 || self.perms.borrow().contains(&(permission.to_string(), uid))
    }
    fn check_component_permission(&self, permission: &str, uid: i32, _owning: i32, _exported: bool) -> bool {
        uid == 0 || uid == 1000 || self.perms.borrow().contains(&(permission.to_string(), uid))
    }
    fn check_provider_uri_permission(&self, _uri: &Uri, _user: i32, uid: i32, _mode: i32) -> bool {
        self.forced_ok.borrow().contains(&uid)
    }
}

impl UriEnv for UWorld {
    fn filter_app_access_package(&self, package: &str, _calling_uid: i32, _user: i32) -> bool {
        self.hidden_packages.borrow().contains(package)
    }
}

pub fn u(s: &str) -> Uri {
    Uri::parse(s)
}
