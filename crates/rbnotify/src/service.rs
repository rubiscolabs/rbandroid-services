//! `NotificationService`: the state and the public API (one method per binder method).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::group::GroupHelper;
use crate::host::{Caller, Effect, Host, Store};
use crate::listeners::ListenerInfo;
use crate::prefs::Preferences;
use crate::ranking::RankingMode;
use crate::record::Record;
use crate::snooze::SnoozeHelper;
use crate::textfmt::Line;
use crate::toast::{ToastInfo, ToastQueue};
use crate::types::ShellNotification;
use crate::usage::{PackageCounters, UsageStats};
use crate::zen::ZenState;

/// Tunables (`Settings.Global`, `config_*` resources).
#[derive(Debug, Clone)]
pub struct Config {
    /// Ungrouped notifications of one app at which the autogroup summary appears
    /// (`config_autoGroupAtCount`; classic value 4).
    pub autogroup_at_count: usize,
    /// `Settings.Global.MAX_NOTIFICATION_ENQUEUE_RATE` (per second).
    pub max_package_enqueue_rate: f32,
    /// `MAX_PACKAGE_NOTIFICATIONS`.
    pub max_package_notifications: usize,
    pub ranking_mode: RankingMode,
    /// `config_notificationServiceArchiveSize`.
    pub archive_size: usize,
    /// Emit the "Failed to post notification on channel" developer warning toast regardless of the
    /// `show_notification_channel_warnings` setting.
    pub always_warn_missing_channel: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            autogroup_at_count: DEFAULT_AUTOGROUP_AT_COUNT,
            max_package_enqueue_rate: DEFAULT_MAX_NOTIFICATION_ENQUEUE_RATE,
            max_package_notifications: MAX_PACKAGE_NOTIFICATIONS,
            ranking_mode: RankingMode::default(),
            archive_size: ARCHIVE_SIZE,
            always_warn_missing_channel: false,
        }
    }
}

/// Why a well-formed enqueue request did *not* result in a posted notification. Android drops these
/// silently (log only); the binder call still succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The channel does not exist (or is a reserved bundle channel): developer warning toast.
    NoChannel,
    /// App notifications, the channel group or the channel are blocked (`IMPORTANCE_NONE`).
    Blocked,
    /// Too many updates per second (`mMaxPackageEnqueueRate`).
    RateLimited,
    /// `MAX_PACKAGE_NOTIFICATIONS` outstanding.
    OverCountQuota,
    /// The notification is snoozed: the snoozed copy was updated instead.
    Snoozed,
    /// `when` older than 14 days.
    TooOld,
    /// Foreground-service `UPDATE_ONLY` policy and it is not showing.
    UpdateOnlyNotShown,
    /// `fixNotification` failed for a non foreground-service notification.
    FixFailed,
    /// The app re-posted a group summary that was removed because its children were force-grouped.
    CanceledSummary,
}

/// Result of an enqueue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// Posted (new or updated). `visible` is false when there is no small icon (kept, not shown).
    Posted { key: String, updated: bool, visible: bool },
    Dropped(DropReason),
}

/// One removal, for audit/invariants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub key: String,
    pub reason: i32,
}

/// Archive entry (`NotificationManagerService.Archive`).
#[derive(Debug, Clone)]
pub(crate) struct ArchiveEntry {
    pub notification: Arc<ShellNotification>,
    pub reason: i32,
}

/// The core of `NotificationManagerService`.
pub struct NotificationService {
    pub(crate) cfg: Config,
    pub(crate) prefs: Preferences,
    /// `mNotificationList`: posted notifications in ranking order.
    pub(crate) posted: Vec<Record>,
    /// `mSummaryByGroupKey`: group key -> key of its app provided summary.
    pub(crate) summary_by_group: HashMap<String, String>,
    /// `mAutobundledSummaries`: (user, aggregate group key) -> key of the aggregate summary.
    pub(crate) autobundled: HashMap<(i32, String), String>,
    pub(crate) group_helper: GroupHelper,
    pub(crate) snoozes: SnoozeHelper,
    pub(crate) zen: ZenState,
    pub(crate) listeners: Vec<ListenerInfo>,
    pub(crate) toasts: ToastQueue,
    pub(crate) usage: UsageStats,
    pub(crate) archive: VecDeque<ArchiveEntry>,
    pub(crate) listener_hints: i32,
    pub(crate) dirty: bool,
    pub(crate) sound_key: Option<String>,
    pub(crate) vibrate_key: Option<String>,
    pub(crate) lights: Vec<String>,
    /// Audit: `key -> number of lives started` (a life = from entering the posted list to leaving it).
    pub(crate) lives_started: HashMap<String, u32>,
    pub(crate) removals: Vec<Removal>,
    /// Group decisions queued during a call, executed at its end (Android posts them to the handler).
    pub(crate) deferred_group: Vec<crate::group::GroupAction>,
    /// Delayed group evaluations (`DELAY_FORCE_REGROUP_TIME`), by elapsed deadline.
    pub(crate) pending_group_ops: Vec<(i64, crate::group::PendingGroupOp)>,
    /// Cancels scheduled after a delay (lifetime-extended notifications after an action click).
    pub(crate) pending_cancels: Vec<PendingCancel>,
    pub(crate) polite: crate::polite::Polite,
    /// While set, `notify_posted` only reaches privileged (system UI) listeners.
    pub(crate) notify_privileged_only: bool,
    /// Counter behind generated conversation channel ids (Android uses random UUIDs).
    pub(crate) conversation_seq: u64,
}

/// `scheduleCancelNotification(.., delay)`.
#[derive(Debug, Clone)]
pub(crate) struct PendingCancel {
    pub due_elapsed_ms: i64,
    pub key: String,
    pub must_have: i32,
    pub must_not_have: i32,
    pub reason: i32,
}

impl NotificationService {
    pub fn new(cfg: Config) -> Self {
        let n = cfg.autogroup_at_count;
        NotificationService {
            cfg,
            prefs: Preferences::new(),
            posted: Vec::new(),
            summary_by_group: HashMap::new(),
            autobundled: HashMap::new(),
            group_helper: GroupHelper::new(n),
            snoozes: SnoozeHelper::default(),
            zen: ZenState::default(),
            listeners: Vec::new(),
            toasts: ToastQueue::default(),
            usage: UsageStats::default(),
            archive: VecDeque::new(),
            listener_hints: 0,
            dirty: false,
            sound_key: None,
            vibrate_key: None,
            lights: Vec::new(),
            lives_started: HashMap::new(),
            removals: Vec::new(),
            deferred_group: Vec::new(),
            pending_group_ops: Vec::new(),
            pending_cancels: Vec::new(),
            polite: crate::polite::Polite::new(),
            notify_privileged_only: false,
            conversation_seq: 0,
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    // ---- caller classification (NotificationManagerService.isCaller* / checkCaller*) -----------------

    /// `isCallerSystemOrSystemUi`: system, or holder of `STATUS_BAR_SERVICE` (the Rubisco shell).
    pub(crate) fn is_caller_system_or_system_ui(&self, host: &dyn Host, c: Caller) -> bool {
        c.is_system_or_phone() || host.has_permission(PERM_STATUS_BAR_SERVICE, c.uid)
    }

    /// `checkCallerIsSystem`.
    pub(crate) fn check_caller_is_system(&self, c: Caller) -> NResult<()> {
        if c.is_system_or_phone() {
            Ok(())
        } else {
            Err(NotifyError::security(format!("Disallowed call for uid {}", c.uid)))
        }
    }

    /// `enforceCallingPermission(STATUS_BAR_SERVICE, message)` after `isCallerSystemOrPhone`.
    pub(crate) fn enforce_system_or_system_ui(&self, host: &dyn Host, c: Caller, message: &str) -> NResult<()> {
        if c.is_system_or_phone() || host.has_permission(PERM_STATUS_BAR_SERVICE, c.uid) {
            return Ok(());
        }
        Err(NotifyError::security(format!(
            "{message}: uid {} does not have {PERM_STATUS_BAR_SERVICE}.",
            c.uid
        )))
    }

    /// `checkCallerIsSameApp(pkg, uid, userId)`, as a predicate.
    pub(crate) fn is_caller_same_app(&self, host: &dyn Host, pkg: &str, uid: i32) -> bool {
        if uid == ROOT_UID && pkg == ROOT_PKG {
            return true;
        }
        host.package_for_uid(uid, pkg)
    }

    /// `checkCallerIsSameApp(pkg)`.
    pub(crate) fn check_caller_is_same_app(&self, host: &dyn Host, c: Caller, pkg: &str) -> NResult<()> {
        if self.is_caller_same_app(host, pkg, c.uid) {
            Ok(())
        } else {
            Err(NotifyError::security(format!("Package {pkg} is not owned by uid {}", c.uid)))
        }
    }

    /// `checkCallerIsSystemOrSameApp`.
    pub(crate) fn check_caller_is_system_or_same_app(&self, host: &dyn Host, c: Caller, pkg: &str) -> NResult<()> {
        if c.is_system_or_phone() {
            return Ok(());
        }
        self.check_caller_is_same_app(host, c, pkg)
    }

    /// `ActivityManager.handleIncomingUser(.., allowAll=true, requireFull=false, ..)`: map
    /// `USER_CURRENT` to the caller's user, let `USER_ALL` through, and require
    /// `INTERACT_ACROSS_USERS(_FULL)` for another user.
    pub(crate) fn handle_incoming_user(
        &self,
        host: &dyn Host,
        c: Caller,
        incoming: i32,
        name: &str,
        pkg: &str,
    ) -> NResult<i32> {
        let caller_user = c.user_id();
        if incoming == USER_CURRENT {
            return Ok(caller_user);
        }
        if incoming == caller_user || incoming == USER_ALL {
            return Ok(incoming);
        }
        if c.is_system_or_phone()
            || host.has_permission(PERM_INTERACT_ACROSS_USERS_FULL, c.uid)
            || host.has_permission(PERM_INTERACT_ACROSS_USERS, c.uid)
        {
            return Ok(incoming);
        }
        let _ = pkg;
        Err(NotifyError::security(format!(
            "Permission Denial: {name} from pid={}, uid={} requires {PERM_INTERACT_ACROSS_USERS_FULL} or {PERM_INTERACT_ACROSS_USERS}",
            c.pid, c.uid
        )))
    }

    // ---- small shared helpers ------------------------------------------------------------------------

    pub(crate) fn mark_dirty(&mut self, host: &mut dyn Host) {
        if !self.dirty {
            self.dirty = true;
            host.emit(Effect::PolicyDirty);
        }
    }

    /// Target SDK of an installed package (0 if unknown).
    pub(crate) fn target_sdk_of(&self, host: &dyn Host, pkg: &str, uid: i32) -> i32 {
        host.package_info(pkg, user_id_of_uid(uid).max(0)).map_or(0, |p| p.target_sdk)
    }

    /// `PermissionHelper.hasPermission(uid)` with the platform's implicit grant for pre-33 apps:
    /// notifications are enabled when `POST_NOTIFICATIONS` is granted, or not decided by the user for
    /// an app that predates the permission.
    pub(crate) fn notifications_enabled_for(&self, host: &dyn Host, pkg: &str, uid: i32) -> bool {
        use crate::host::PermissionState::*;
        match host.post_notifications_permission(pkg, uid) {
            Granted => true,
            DeniedByUser => false,
            DeniedDefault => self.target_sdk_of(host, pkg, uid) < TARGET_SDK_TIRAMISU && self.target_sdk_of(host, pkg, uid) > 0,
        }
    }

    pub(crate) fn find_index(&self, key: &str) -> Option<usize> {
        self.posted.iter().position(|r| r.key == key)
    }

    pub(crate) fn find_record(&self, key: &str) -> Option<&Record> {
        self.posted.iter().find(|r| r.key == key)
    }

    /// `findNotificationLocked(pkg, tag, id, userId)`.
    pub(crate) fn find_by_identity(&self, pkg: &str, tag: Option<&str>, id: i32, user_id: i32) -> Option<usize> {
        const BASE_FLAGS: i32 = FLAG_AUTOGROUP_SUMMARY | FLAG_GROUP_SUMMARY | FLAG_LOCAL_ONLY;
        self.posted.iter().position(|r| {
            Self::matches_user(r, user_id, r.data.flags & BASE_FLAGS != 0)
                && r.id == id
                && r.tag.as_deref() == tag
                && r.pkg == pkg
        })
    }

    /// `notificationMatchesUserId`.
    pub(crate) fn matches_user(r: &Record, user_id: i32, is_autogroup_summary: bool) -> bool {
        if is_autogroup_summary {
            r.user_id == user_id
        } else {
            user_id == USER_ALL || r.user_id == USER_ALL || r.user_id == user_id
        }
    }

    // ---- public read access (shell, tests) -----------------------------------------------------------------

    /// All posted notifications in ranking order, as the shell draws them.
    pub fn active_notifications(&self) -> Vec<Arc<ShellNotification>> {
        self.posted.iter().filter(|r| r.visible_to_listeners()).map(|r| r.to_shell()).collect()
    }

    /// Keys of the posted notifications in ranking order (including invisible ones).
    pub fn posted_keys(&self) -> Vec<String> {
        self.posted.iter().map(|r| r.key.clone()).collect()
    }

    pub fn get_notification(&self, key: &str) -> Option<Arc<ShellNotification>> {
        self.find_record(key).map(|r| r.to_shell())
    }

    /// The snooze criterion id a snoozed notification waits for (context snooze), if any.
    pub fn snoozed_context(&self, key: &str) -> Option<String> {
        self.snoozes.snoozed.iter().find(|s| s.record.key == key).and_then(|s| s.context_id.clone())
    }

    /// Keys of snoozed notifications.
    pub fn snoozed_keys(&self) -> Vec<String> {
        self.snoozes.snoozed.iter().map(|s| s.record.key.clone()).collect()
    }

    /// Counters registered for a package.
    pub fn package_counters(&self, pkg: &str) -> PackageCounters {
        self.usage.counters(pkg)
    }

    /// Current toast queue (head first).
    pub fn toast_queue(&self) -> Vec<ToastInfo> {
        self.toasts.snapshot()
    }

    /// Every removal so far, in order (audit).
    pub fn removals(&self) -> &[Removal] {
        &self.removals
    }

    /// Audit: how many lives each key started (entered the posted list as a new notification).
    pub fn lives_started(&self, key: &str) -> u32 {
        self.lives_started.get(key).copied().unwrap_or(0)
    }

    /// Audit: every key that ever started a life.
    pub fn all_keys_ever(&self) -> Vec<String> {
        self.lives_started.keys().cloned().collect()
    }

    /// Number of removals recorded for `key`.
    pub fn removal_count(&self, key: &str) -> usize {
        self.removals.iter().filter(|r| r.key == key).count()
    }

    /// Structural self-check used by the tests: unique keys, group/summary consistency, sort order.
    /// Returns a description of the first violation.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for r in &self.posted {
            if !seen.insert(r.key.clone()) {
                return Err(format!("duplicate key {}", r.key));
            }
            if r.is_canceled {
                return Err(format!("canceled record still posted {}", r.key));
            }
        }
        for (g, k) in &self.summary_by_group {
            match self.find_record(k) {
                None => return Err(format!("summary {k} of group {g} not posted")),
                Some(s) => {
                    if &s.group_key() != g || !s.data.is_group_summary() {
                        return Err(format!("summary {k} no longer a summary of {g}"));
                    }
                }
            }
        }
        for ((u, g), k) in &self.autobundled {
            match self.find_record(k) {
                None => return Err(format!("aggregate summary {k} of {u}|{g} not posted")),
                Some(s) => {
                    if !s.is_autogroup_summary() {
                        return Err(format!("{k} is registered as autogroup summary but is not one"));
                    }
                }
            }
        }
        for s in &self.snoozes.snoozed {
            if seen.contains(&s.record.key) {
                return Err(format!("{} both posted and snoozed", s.record.key));
            }
        }
        for w in self.posted.windows(2) {
            if w[0].global_sort_key > w[1].global_sort_key {
                return Err(format!("sort order violated between {} and {}", w[0].key, w[1].key));
            }
        }
        // autogroup bookkeeping: overridden children belong to an existing summary
        for r in &self.posted {
            if let Some(o) = &r.override_group_key {
                if !r.is_autogroup_summary() && !self.autobundled.contains_key(&(r.user_id, o.clone())) {
                    return Err(format!("{} is in aggregate group {o} which has no summary", r.key));
                }
            }
        }
        Ok(())
    }

    // ---- persistence ---------------------------------------------------------------------------------------

    /// Serialise the persistent state (`handleSavePolicyFile`).
    pub fn to_text(&self) -> String {
        let mut out = String::from("rbnotify-policy 1\n");
        self.prefs.write_text(&mut out);
        self.zen.write_text(&mut out);
        out
    }

    /// Replace the persistent state from text. Unknown lines are ignored (forward compatibility).
    pub fn restore_from_text(&mut self, text: &str) -> Result<(), String> {
        let mut lines = text.lines();
        match lines.next() {
            Some(h) if h.starts_with("rbnotify-policy ") => {}
            _ => return Err("not an rbnotify policy file".into()),
        }
        let mut prefs = Preferences::new();
        let mut zen = ZenState::default();
        for raw in lines {
            if raw.trim().is_empty() {
                continue;
            }
            let Some(line) = Line::parse(raw) else { continue };
            if !prefs.read_line(&line) {
                zen.read_line(&line);
            }
        }
        self.prefs = prefs;
        self.zen = zen;
        self.dirty = false;
        Ok(())
    }

    /// Load from the store (call once at startup, before any listener connects).
    pub fn load(&mut self, store: &mut dyn Store) -> Result<(), String> {
        match store.load() {
            Some(t) => self.restore_from_text(&t),
            None => Ok(()),
        }
    }

    /// Write the state if it changed (the adapter calls this after `Effect::PolicyDirty`, debounced).
    pub fn save(&mut self, store: &mut dyn Store) -> Result<bool, String> {
        if !self.dirty {
            return Ok(false);
        }
        store.store(&self.to_text())?;
        self.dirty = false;
        Ok(true)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}
