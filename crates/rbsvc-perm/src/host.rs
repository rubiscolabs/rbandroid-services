//! `ServiceHost`: the `rbperm::Host` of the service. Answers the core's queries from the clock and from the state the
//! rest of the system pushes in (process states, suspended packages, user restrictions...).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rbperm::uidstate::UidStateChange;
use rbperm::uidstate::UidStateTracker;
use rbperm::{AppOpsConfig, Host, UidProcState};

use crate::traits::Clock;

#[derive(Default)]
struct Misc {
    suspended: BTreeSet<(String, i32)>,
    user_restrictions: BTreeSet<(String, i32)>,
    compat_changes: BTreeSet<String>,
    backup_running: BTreeSet<i32>,
    pending_top: BTreeSet<i32>,
    temp_allowlisted: BTreeSet<i32>,
}

/// The host. Cheap to share (`Arc`); every setter is thread-safe.
pub struct ServiceHost {
    clock: Arc<dyn Clock>,
    uid: Mutex<UidStateTracker>,
    misc: Mutex<Misc>,
}

impl ServiceHost {
    pub fn new(clock: Arc<dyn Clock>, acfg: &AppOpsConfig) -> Arc<ServiceHost> {
        Arc::new(ServiceHost {
            clock,
            uid: Mutex::new(UidStateTracker::new(acfg)),
            misc: Mutex::new(Misc::default()),
        })
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    // ---- uid state (called by PermService) ---------------------------------------------------------------

    pub(crate) fn update_uid_proc_state(&self, uid: i32, proc_state: i32, capability: u32) -> Vec<UidStateChange> {
        let now = self.clock.elapsed_ms();
        self.uid.lock().unwrap().update_uid_proc_state(uid, proc_state, capability, now)
    }

    pub(crate) fn poll_uid_states(&self) -> Vec<UidStateChange> {
        let now = self.clock.elapsed_ms();
        self.uid.lock().unwrap().poll(now)
    }

    /// Milliseconds until the next pending uid-state commit, if any.
    pub(crate) fn next_uid_deadline_in(&self) -> Option<u64> {
        let now = self.clock.elapsed_ms();
        self.uid.lock().unwrap().next_deadline().map(|d| d.saturating_sub(now))
    }

    pub(crate) fn update_app_widget_visibility(&self, uid: i32, visible: bool) -> Vec<UidStateChange> {
        self.uid.lock().unwrap().update_app_widget_visibility(uid, visible)
    }

    // ---- misc state ----------------------------------------------------------------------------------------

    pub(crate) fn set_pending_top(&self, uid: i32, v: bool) {
        let mut m = self.misc.lock().unwrap();
        if v {
            m.pending_top.insert(uid);
        } else {
            m.pending_top.remove(&uid);
        }
    }
    pub(crate) fn set_temp_allowlisted(&self, uid: i32, v: bool) {
        let mut m = self.misc.lock().unwrap();
        if v {
            m.temp_allowlisted.insert(uid);
        } else {
            m.temp_allowlisted.remove(&uid);
        }
    }

    /// `PackageManagerInternal.isPackageSuspended`.
    pub fn set_package_suspended(&self, package: &str, user_id: i32, suspended: bool) {
        let mut m = self.misc.lock().unwrap();
        let k = (package.to_string(), user_id);
        if suspended {
            m.suspended.insert(k);
        } else {
            m.suspended.remove(&k);
        }
    }
    /// `UserManagerInternal.hasUserRestriction` (only `no_debugging_features` is asked).
    pub fn set_user_restriction(&self, restriction: &str, user_id: i32, on: bool) {
        let mut m = self.misc.lock().unwrap();
        let k = (restriction.to_string(), user_id);
        if on {
            m.user_restrictions.insert(k);
        } else {
            m.user_restrictions.remove(&k);
        }
    }
    /// Compat changes that are enabled (`BACKGROUND_RATIONALE_CHANGE_ID`).
    pub fn set_compat_change_enabled(&self, change: &str, on: bool) {
        let mut m = self.misc.lock().unwrap();
        if on {
            m.compat_changes.insert(change.to_string());
        } else {
            m.compat_changes.remove(change);
        }
    }
    pub fn set_app_backup_running(&self, uid: i32, on: bool) {
        let mut m = self.misc.lock().unwrap();
        if on {
            m.backup_running.insert(uid);
        } else {
            m.backup_running.remove(&uid);
        }
    }

    /// Snapshot of the process state table, for dumps and tests.
    pub fn uid_states(&self, uids: &[i32]) -> BTreeMap<i32, UidProcState> {
        uids.iter().map(|u| (*u, self.uid_state(*u))).collect()
    }
}

impl Host for ServiceHost {
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }
    fn elapsed_ms(&self) -> u64 {
        self.clock.elapsed_ms()
    }
    fn uid_state(&self, uid: i32) -> UidProcState {
        let mut s = self.uid.lock().unwrap().uid_proc_state(uid);
        let m = self.misc.lock().unwrap();
        s.pending_top = m.pending_top.contains(&uid);
        s.temp_allowlisted_for_fgs_while_in_use = m.temp_allowlisted.contains(&uid);
        s
    }
    fn is_package_suspended(&self, package: &str, user_id: i32) -> bool {
        self.misc.lock().unwrap().suspended.contains(&(package.to_string(), user_id))
    }
    fn has_user_restriction(&self, restriction: &str, user_id: i32) -> bool {
        self.misc.lock().unwrap().user_restrictions.contains(&(restriction.to_string(), user_id))
    }
    fn is_compat_change_enabled(&self, change: &str, _package: &str, _user_id: i32) -> bool {
        self.misc.lock().unwrap().compat_changes.contains(change)
    }
    fn is_app_backup_running(&self, uid: i32) -> bool {
        self.misc.lock().unwrap().backup_running.contains(&uid)
    }
}
