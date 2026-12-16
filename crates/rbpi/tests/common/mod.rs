//! Shared fakes of the core tests.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

pub mod uri_world;

use rbpi::core::pi::*;

/// A scriptable [`PiWorld`].
pub struct World {
    /// package -> uid
    pub packages: RefCell<BTreeMap<String, i32>>,
    pub perms: RefCell<BTreeSet<(String, i32)>>,
    pub foreground: RefCell<BTreeSet<i32>>,
    pub activities: RefCell<BTreeMap<u64, ActivityState>>,
    pub target_sdk: RefCell<BTreeMap<String, i32>>,
    pub uid_sdk: RefCell<BTreeMap<i32, i32>>,
    pub no_process: RefCell<BTreeSet<i32>>,
    pub allowlist_managers: RefCell<BTreeSet<i32>>,
    pub current_user: i32,
}

impl World {
    pub fn new() -> World {
        let w = World {
            packages: Default::default(),
            perms: Default::default(),
            foreground: Default::default(),
            activities: Default::default(),
            target_sdk: Default::default(),
            uid_sdk: Default::default(),
            no_process: Default::default(),
            allowlist_managers: Default::default(),
            current_user: 0,
        };
        w.packages.borrow_mut().insert("com.a".into(), 10001);
        w.packages.borrow_mut().insert("com.b".into(), 10002);
        w.packages.borrow_mut().insert("android".into(), 1000);
        w
    }
    pub fn grant(&self, perm: &str, uid: i32) {
        self.perms.borrow_mut().insert((perm.to_string(), uid));
    }
}

impl PiWorld for World {
    fn is_same_app(&self, package: &str, uid: i32) -> bool {
        self.packages.borrow().get(package).is_some_and(|u| rbpi::core::is_same_app(*u, uid))
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.borrow().get(package).map(|u| u + user_id * 100000)
    }
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        uid == 0 || uid == 1000 || self.perms.borrow().contains(&(permission.to_string(), uid))
    }
    fn current_user(&self) -> i32 {
        self.current_user
    }
    fn activity_state(&self, activity: ActivityToken) -> ActivityState {
        self.activities.borrow().get(&activity).copied().unwrap_or(ActivityState::Missing)
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.foreground.borrow().contains(&uid)
    }
    fn target_sdk_of_package(&self, package: &str, _user: i32) -> i32 {
        self.target_sdk.borrow().get(package).copied().unwrap_or(36)
    }
    fn target_sdk_of_uid(&self, uid: i32) -> i32 {
        self.uid_sdk.borrow().get(&uid).copied().unwrap_or(36)
    }
    fn has_process(&self, pid: i32) -> bool {
        !self.no_process.borrow().contains(&pid)
    }
    fn is_allowlist_manager(&self, pid: i32) -> bool {
        self.allowlist_managers.borrow().contains(&pid)
    }
}
