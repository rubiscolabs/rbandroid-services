//! `AppOpsUidStateTracker`: process state -> app-ops uid state, with the settle delay.
//!
//! Reference: `services/core/java/com/android/server/appop/{AppOpsUidStateTracker,AppOpsUidStateTrackerImpl}.java`.
//! The integrator (rbproc / the activity manager core) feeds [`UidStateTracker::update_uid_proc_state`] with every
//! process-state change and implements `Host::uid_state` from [`UidStateTracker::uid_proc_state`].
//! Time is an explicit argument (ms); call [`UidStateTracker::poll`] when `next_deadline` passes.

use crate::appops::*;
use crate::host::UidProcState;
use std::collections::BTreeMap;

/// `ActivityManager.PROCESS_STATE_*` (the ordering is what matters).
pub mod procstate {
    pub const UNKNOWN: i32 = -1;
    pub const PERSISTENT: i32 = 0;
    pub const PERSISTENT_UI: i32 = 1;
    pub const TOP: i32 = 2;
    pub const BOUND_TOP: i32 = 3;
    pub const FOREGROUND_SERVICE: i32 = 4;
    pub const BOUND_FOREGROUND_SERVICE: i32 = 5;
    pub const IMPORTANT_FOREGROUND: i32 = 6;
    pub const IMPORTANT_BACKGROUND: i32 = 7;
    pub const TRANSIENT_BACKGROUND: i32 = 8;
    pub const BACKUP: i32 = 9;
    pub const SERVICE: i32 = 10;
    pub const RECEIVER: i32 = 11;
    pub const TOP_SLEEPING: i32 = 12;
    pub const HEAVY_WEIGHT: i32 = 13;
    pub const HOME: i32 = 14;
    pub const LAST_ACTIVITY: i32 = 15;
    pub const CACHED_ACTIVITY: i32 = 16;
    pub const CACHED_ACTIVITY_CLIENT: i32 = 17;
    pub const CACHED_RECENT: i32 = 18;
    pub const CACHED_EMPTY: i32 = 19;
    pub const NONEXISTENT: i32 = 20;
}

/// `AppOpsUidStateTracker.processStateToUidState`.
pub fn process_state_to_uid_state(
    proc_state: i32,
    finish_running_ops_for_killed_packages: bool,
) -> i32 {
    use procstate::*;
    if proc_state == UNKNOWN {
        return UID_STATE_CACHED;
    }
    if proc_state <= PERSISTENT_UI {
        return UID_STATE_PERSISTENT;
    }
    if proc_state <= TOP {
        return UID_STATE_TOP;
    }
    if proc_state <= BOUND_TOP {
        return UID_STATE_FOREGROUND;
    }
    if proc_state <= FOREGROUND_SERVICE {
        return UID_STATE_FOREGROUND_SERVICE;
    }
    if proc_state <= BOUND_FOREGROUND_SERVICE {
        return UID_STATE_FOREGROUND;
    }
    if proc_state <= RECEIVER {
        return UID_STATE_BACKGROUND;
    }
    if finish_running_ops_for_killed_packages {
        if proc_state < NONEXISTENT {
            return UID_STATE_CACHED;
        }
        return UID_STATE_NONEXISTENT;
    }
    UID_STATE_CACHED
}

/// What changed when a pending state was committed (the `UidStateChangedCallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UidStateChange {
    pub uid: i32,
    /// `min(state, UID_STATE_CACHED)`.
    pub uid_state: i32,
    /// Whether `MODE_FOREGROUND` resolution may differ now.
    pub foreground_changed: bool,
    /// The uid has no process any more (`onUidProcessDeath`).
    pub process_death: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UidStateTracker {
    states: BTreeMap<i32, i32>,
    pending: BTreeMap<i32, i32>,
    capability: BTreeMap<i32, u32>,
    pending_capability: BTreeMap<i32, u32>,
    widget: BTreeMap<i32, bool>,
    pending_widget: BTreeMap<i32, bool>,
    commit_time: BTreeMap<i32, u64>,
    top_settle: u64,
    fg_service_settle: u64,
    bg_settle: u64,
    finish_running_ops: bool,
}

impl UidStateTracker {
    pub fn new(cfg: &AppOpsConfig) -> Self {
        UidStateTracker {
            top_settle: cfg.top_state_settle_time_ms,
            fg_service_settle: cfg.fg_service_state_settle_time_ms,
            bg_settle: cfg.bg_state_settle_time_ms,
            finish_running_ops: cfg.finish_running_ops_for_killed_packages,
            ..Default::default()
        }
    }

    /// `updateUidProcState(uid, procState, capability)`. Returns the changes committed right now (a lowering of
    /// importance is delayed by the settle time and committed by [`poll`](Self::poll)).
    pub fn update_uid_proc_state(
        &mut self,
        uid: i32,
        proc_state: i32,
        capability: u32,
        now_ms: u64,
    ) -> Vec<UidStateChange> {
        let mut out = self.commit_if_due(uid, now_ms);
        let uid_state = process_state_to_uid_state(proc_state, self.finish_running_ops);
        let prev = self
            .states
            .get(&uid)
            .copied()
            .unwrap_or(UID_STATE_NONEXISTENT);
        let prev_cap = self.capability.get(&uid).copied().unwrap_or(0);
        let pending = self
            .pending
            .get(&uid)
            .copied()
            .unwrap_or(UID_STATE_NONEXISTENT);
        let pending_cap = self.pending_capability.get(&uid).copied().unwrap_or(0);
        let pending_time = self.commit_time.get(&uid).copied().unwrap_or(0);
        if (pending_time == 0 && (uid_state != prev || capability != prev_cap))
            || (pending_time != 0 && (uid_state != pending || capability != pending_cap))
        {
            self.pending.insert(uid, uid_state);
            self.pending_capability.insert(uid, capability);
            let has_lost_capability = prev_cap & !capability != 0;
            if uid_state == UID_STATE_NONEXISTENT || uid_state < prev {
                out.extend(self.commit(uid));
            } else if (uid_state == prev || uid_state <= UID_STATE_MAX_LAST_NON_RESTRICTED)
                && !has_lost_capability
            {
                out.extend(self.commit(uid));
            } else if pending_time == 0 {
                let settle = if prev <= UID_STATE_TOP {
                    self.top_settle
                } else if prev <= UID_STATE_FOREGROUND_SERVICE {
                    self.fg_service_settle
                } else {
                    self.bg_settle
                };
                self.commit_time.insert(uid, now_ms + settle);
            }
        }
        out
    }

    /// `updateAppWidgetVisibility`.
    pub fn update_app_widget_visibility(&mut self, uid: i32, visible: bool) -> Vec<UidStateChange> {
        self.pending_widget.insert(uid, visible);
        self.commit(uid).into_iter().collect()
    }

    fn commit_if_due(&mut self, uid: i32, now: u64) -> Vec<UidStateChange> {
        match self.commit_time.get(&uid) {
            Some(t) if *t != 0 && now >= *t => self.commit(uid).into_iter().collect(),
            _ => vec![],
        }
    }

    /// Commit every pending state whose settle time has passed.
    pub fn poll(&mut self, now_ms: u64) -> Vec<UidStateChange> {
        let due: Vec<i32> = self
            .commit_time
            .iter()
            .filter(|(_, t)| **t != 0 && now_ms >= **t)
            .map(|(u, _)| *u)
            .collect();
        due.into_iter().filter_map(|u| self.commit(u)).collect()
    }

    /// The earliest time a pending commit is due.
    pub fn next_deadline(&self) -> Option<u64> {
        self.commit_time.values().copied().filter(|t| *t != 0).min()
    }

    fn commit(&mut self, uid: i32) -> Option<UidStateChange> {
        let state = self
            .states
            .get(&uid)
            .copied()
            .unwrap_or(UID_STATE_NONEXISTENT);
        let cap = self.capability.get(&uid).copied().unwrap_or(0);
        let widget = self.widget.get(&uid).copied().unwrap_or(false);
        let p_state = self.pending.get(&uid).copied().unwrap_or(state);
        let p_cap = self.pending_capability.get(&uid).copied().unwrap_or(cap);
        let p_widget = self.pending_widget.get(&uid).copied().unwrap_or(widget);
        let ext = state.min(UID_STATE_CACHED);
        let p_ext = p_state.min(UID_STATE_CACHED);
        let fg_change = (ext <= UID_STATE_MAX_LAST_NON_RESTRICTED)
            != (p_ext <= UID_STATE_MAX_LAST_NON_RESTRICTED)
            || cap != p_cap
            || widget != p_widget;
        let changed = ext != p_ext || cap != p_cap || widget != p_widget;
        let mut death = false;
        if p_state == UID_STATE_NONEXISTENT && state != p_state {
            self.states.remove(&uid);
            self.capability.remove(&uid);
            self.widget.remove(&uid);
            death = self.finish_running_ops;
        } else {
            self.states.insert(uid, p_state);
            self.capability.insert(uid, p_cap);
            self.widget.insert(uid, p_widget);
        }
        self.pending.remove(&uid);
        self.pending_capability.remove(&uid);
        self.pending_widget.remove(&uid);
        self.commit_time.remove(&uid);
        if changed || death {
            Some(UidStateChange {
                uid,
                uid_state: p_ext,
                foreground_changed: fg_change,
                process_death: death,
            })
        } else {
            None
        }
    }

    /// The effective state of a uid (committing a due pending state first is the caller's `poll`).
    pub fn uid_proc_state(&self, uid: i32) -> UidProcState {
        UidProcState {
            uid_state: self
                .states
                .get(&uid)
                .copied()
                .unwrap_or(MIN_PRIORITY_UID_STATE),
            capability: self.capability.get(&uid).copied().unwrap_or(0),
            app_widget_visible: self.widget.get(&uid).copied().unwrap_or(false),
            pending_top: false,
            temp_allowlisted_for_fgs_while_in_use: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::procstate::*;
    use super::*;

    #[test]
    fn mapping_table() {
        let m = |p| process_state_to_uid_state(p, true);
        assert_eq!(m(UNKNOWN), UID_STATE_CACHED);
        assert_eq!(m(PERSISTENT), UID_STATE_PERSISTENT);
        assert_eq!(m(PERSISTENT_UI), UID_STATE_PERSISTENT);
        assert_eq!(m(TOP), UID_STATE_TOP);
        assert_eq!(m(BOUND_TOP), UID_STATE_FOREGROUND);
        assert_eq!(m(FOREGROUND_SERVICE), UID_STATE_FOREGROUND_SERVICE);
        assert_eq!(m(BOUND_FOREGROUND_SERVICE), UID_STATE_FOREGROUND);
        assert_eq!(m(IMPORTANT_FOREGROUND), UID_STATE_BACKGROUND);
        assert_eq!(m(RECEIVER), UID_STATE_BACKGROUND);
        assert_eq!(m(TOP_SLEEPING), UID_STATE_CACHED);
        assert_eq!(m(CACHED_EMPTY), UID_STATE_CACHED);
        assert_eq!(m(NONEXISTENT), UID_STATE_NONEXISTENT);
        assert_eq!(
            process_state_to_uid_state(NONEXISTENT, false),
            UID_STATE_CACHED
        );
    }

    #[test]
    fn promotion_is_immediate_demotion_settles() {
        let mut t = UidStateTracker::new(&AppOpsConfig::default());
        let ch = t.update_uid_proc_state(10_001, TOP, 0, 0);
        assert_eq!(ch.len(), 1);
        assert!(ch[0].foreground_changed);
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_TOP);
        // back to cached: the top state is held for the settle time (5s)
        assert!(
            t.update_uid_proc_state(10_001, CACHED_ACTIVITY, 0, 100)
                .is_empty()
        );
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_TOP);
        assert_eq!(t.next_deadline(), Some(5_100));
        assert!(t.poll(5_099).is_empty());
        let c = t.poll(5_100);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].uid_state, UID_STATE_CACHED);
        assert!(c[0].foreground_changed);
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_CACHED);
        assert_eq!(t.next_deadline(), None);
    }

    #[test]
    fn promotion_during_settle_cancels_demotion() {
        let mut t = UidStateTracker::new(&AppOpsConfig::default());
        t.update_uid_proc_state(10_001, TOP, 0, 0);
        t.update_uid_proc_state(10_001, SERVICE, 0, 10);
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_TOP);
        // a higher priority than the pending one commits right away
        let ch = t.update_uid_proc_state(10_001, TOP, 0, 20);
        assert!(ch.is_empty() || !ch[0].foreground_changed);
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_TOP);
    }

    #[test]
    fn capability_loss_delays_and_process_death() {
        let mut t = UidStateTracker::new(&AppOpsConfig::default());
        t.update_uid_proc_state(10_001, TOP, PROCESS_CAPABILITY_FOREGROUND_CAMERA, 0);
        // same state but camera capability lost: delayed (hasLostCapability)
        assert!(t.update_uid_proc_state(10_001, TOP, 0, 100).is_empty());
        assert_eq!(
            t.uid_proc_state(10_001).capability,
            PROCESS_CAPABILITY_FOREGROUND_CAMERA
        );
        t.poll(5_100);
        assert_eq!(t.uid_proc_state(10_001).capability, 0);
        // the process goes away
        let d = t.update_uid_proc_state(10_001, NONEXISTENT, 0, 6_000);
        assert!(d.iter().any(|c| c.process_death));
        assert_eq!(t.uid_proc_state(10_001).uid_state, UID_STATE_CACHED);
    }

    #[test]
    fn widget_visibility_commits_immediately() {
        let mut t = UidStateTracker::new(&AppOpsConfig::default());
        let c = t.update_app_widget_visibility(10_001, true);
        assert_eq!(c.len(), 1);
        assert!(c[0].foreground_changed);
        assert!(t.uid_proc_state(10_001).app_widget_visible);
    }
}
