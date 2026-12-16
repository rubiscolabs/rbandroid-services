//! The PendingIntentController: records, keys, flags, send plans.
//!
//! Reference (Android 16 QPR2, `services/core/java/com/android/server/am/`):
//! `PendingIntentController` (getIntentSender, cancel, listeners, per-uid counts, removePendingIntentsForPackage),
//! `PendingIntentRecord` (Key, sendInner, allowlist, BackgroundStartPrivileges), `ActivityManagerService`
//! `getIntentSenderWithFeatureAsApp` (argument validation), `getInfoForIntentSender`, `isIntentSender*`,
//! `getIntentForIntentSender`, `getTagForIntentSender`, `tempAllowlistForPendingIntentLocked`; `wm/ActivityTaskManagerService`
//! `getIntentSenderLocked` (ACTIVITY_RESULT). Client-side rules: `android/app/PendingIntent.java` `checkPendingIntent`.
//!
//! ## Shape
//!
//! `PendingIntentController` holds the records (`PiId` = identity of the `PendingIntentRecord` binder) and the key map
//! (`mIntentSenderRecords`). Every mutator returns effects (cancel listeners to call, alarms to drop...) or, for
//! [`PendingIntentController::send`], a [`SendPlan`]: what to start/broadcast as the creator. Executing the primary action
//! is the adapter's; [`SendPlan::complete`] turns its result into the return value and the `finishedReceiver` callback, as the
//! tail of `sendInner` does.
//!
//! **Weak references.** Java keeps `WeakReference<PendingIntentRecord>` in the map and drops the record when no binder
//! reference is left (`finalize` -> `completeFinalize`). Here the adapter calls [`PendingIntentController::release`] when
//! the last reference to the record's binder object goes away; a released record is no longer found by `get_intent_sender`
//! (a later identical request makes a new one), exactly as after the Java record is collected. The creator process dying
//! changes nothing: records are not tied to it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rbabi_am::bcastopts::{BroadcastOptionsBundle, FLAG_INTERACTIVE, FLAG_IS_ALARM_BROADCAST};
use rbabi_intent::consts::*;
use rbabi_intent::{Bundle, Intent};

use super::consts::*;
use super::fillin;

// ---- identities ---------------------------------------------------------------------------------------------------

/// A `PendingIntentRecord` (the identity of its `IIntentSender` binder).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PiId(pub u64);

/// The binder identity of an activity token (`Key.activity`, ACTIVITY_RESULT only).
pub type ActivityToken = u64;
/// The binder identity of an `IApplicationThread`.
pub type ThreadKey = u64;
/// The binder identity of an `IIntentReceiver`.
pub type ReceiverKey = u64;
/// The binder identity of an `IResultReceiver` (cancel listener) or of a `whitelistToken`.
pub type BinderKey = u64;

// ---- errors -------------------------------------------------------------------------------------------------------

/// The exceptions the Java code throws.
#[derive(Debug, Clone, PartialEq)]
pub enum PiError {
    Security(String),
    IllegalArgument(String),
    IllegalState(String),
    NullPointer(String),
}

impl PiError {
    pub fn message(&self) -> &str {
        match self {
            PiError::Security(m) | PiError::IllegalArgument(m) | PiError::IllegalState(m) | PiError::NullPointer(m) => m,
        }
    }
    pub fn exception(&self) -> &'static str {
        match self {
            PiError::Security(_) => "java.lang.SecurityException",
            PiError::IllegalArgument(_) => "java.lang.IllegalArgumentException",
            PiError::IllegalState(_) => "java.lang.IllegalStateException",
            PiError::NullPointer(_) => "java.lang.NullPointerException",
        }
    }
}

fn iae(m: impl Into<String>) -> PiError {
    PiError::IllegalArgument(m.into())
}

// ---- the world the core asks about --------------------------------------------------------------------------------

/// State of the hosting activity of an `INTENT_SENDER_ACTIVITY_RESULT` request (`ActivityRecord.isInRootTaskLocked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityState {
    Alive,
    Finishing,
    Missing,
}

/// Read-only queries. Implementations must not call back into the controller.
pub trait PiWorld {
    /// `PackageManagerInternal.isSameApp(packageName, MATCH_DEBUG_TRIAGED_MISSING, uid, userOf(uid))`.
    fn is_same_app(&self, package: &str, uid: i32) -> bool;
    /// `getPackageUid(package, MATCH_DEBUG_TRIAGED_MISSING, user)` (`cancelIntentSender`).
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32>;
    /// `ActivityManager.checkPermission(permission, pid, uid)`; root and system must answer true.
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool;
    /// `UserController.getCurrentOrTargetUserId()`.
    fn current_user(&self) -> i32 {
        0
    }
    /// `ActivityRecord.isInRootTaskLocked(token)` + `finishing`.
    fn activity_state(&self, _activity: ActivityToken) -> ActivityState {
        ActivityState::Alive
    }
    /// `ActivityTaskManagerInternal.isUidForeground(uid)`.
    fn is_uid_foreground(&self, _uid: i32) -> bool {
        false
    }
    /// `targetSdkVersion` of a package, for the compat changes (`CompatChanges.isChangeEnabled(.., package, user)`).
    fn target_sdk_of_package(&self, _package: &str, _user_id: i32) -> i32 {
        10_000
    }
    /// `targetSdkVersion` of a uid (`CompatChanges.isChangeEnabled(.., uid)`).
    fn target_sdk_of_uid(&self, _uid: i32) -> i32 {
        10_000
    }
    /// `mPidsSelfLocked.get(pid) != null` (`tempAllowlistForPendingIntentLocked`).
    fn has_process(&self, _pid: i32) -> bool {
        true
    }
    /// `ProcessServiceRecord.mAllowlistManager` of that process.
    fn is_allowlist_manager(&self, _pid: i32) -> bool {
        false
    }
}

// ---- configuration ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Config {
    /// `ActivityManagerConstants.PENDINGINTENT_WARNING_THRESHOLD` (default 2000).
    pub warning_threshold: usize,
    /// Re-check the client-side flag rules (`PendingIntent.checkPendingIntent`) on the server too. A framework client has
    /// already thrown before it gets here; this protects against other clients and system callers.
    pub enforce_client_flag_rules: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { warning_threshold: 2000, enforce_client_flag_rules: true }
    }
}

/// `PendingIntentController.RECENT_N`.
const RECENT_N: usize = 10;

// ---- requests -----------------------------------------------------------------------------------------------------

/// `IActivityManager.getIntentSenderWithFeature(...)` after `handleIncomingUser` (the adapter resolves the user, keeping
/// `USER_CURRENT` as AMS does) and with the calling identity.
#[derive(Clone, Debug)]
pub struct GetRequest {
    pub kind: i32,
    pub package: String,
    pub feature: Option<String>,
    /// `owningUid`: the creator (the caller's uid, or the app's for system-synthesized PendingIntents).
    pub owner_uid: i32,
    pub calling_pid: i32,
    pub user_id: i32,
    /// The hosting activity (ACTIVITY_RESULT only).
    pub activity: Option<ActivityToken>,
    pub who: Option<String>,
    pub request_code: i32,
    pub intents: Option<Vec<Intent>>,
    pub resolved_types: Option<Vec<Option<String>>>,
    pub flags: i32,
    pub options: Option<Bundle>,
    /// The request carried file descriptors in the intents / in the options (the wire adapter knows).
    pub intents_have_fds: bool,
    pub options_have_fds: bool,
}

impl GetRequest {
    pub fn new(kind: i32, package: &str, owner_uid: i32, intent: Intent, flags: i32) -> GetRequest {
        GetRequest {
            kind,
            package: package.to_string(),
            feature: None,
            owner_uid,
            calling_pid: INVALID_PID,
            user_id: user_id_of(owner_uid),
            activity: None,
            who: None,
            request_code: 0,
            intents: Some(vec![intent]),
            resolved_types: None,
            flags,
            options: None,
            intents_have_fds: false,
            options_have_fds: false,
        }
    }
}

/// What `getIntentSender` returns.
#[derive(Debug, Default)]
pub struct GetResult {
    /// `None`: `FLAG_NO_CREATE` and no match, or an ACTIVITY_RESULT for an activity that is gone/finishing (null).
    pub id: Option<PiId>,
    /// A new record was made (not an existing one returned).
    pub created: bool,
    pub effects: Vec<Effect>,
}

/// `IIntentSender.send` / `IActivityManager.sendIntentSender` / `PendingIntentRecord.sendInner`.
#[derive(Clone, Debug, Default)]
pub struct SendRequest {
    pub id: Option<PiId>,
    pub calling_uid: i32,
    pub calling_pid: i32,
    /// The sender's `IApplicationThread` (`caller`), for the `finishedReceiver`.
    pub caller_thread: Option<ThreadKey>,
    pub code: i32,
    /// The fill-in intent (`intent`), may be null.
    pub intent: Option<Intent>,
    pub resolved_type: Option<String>,
    pub allowlist_token: Option<BinderKey>,
    /// `finishedReceiver` (`IIntentReceiver`).
    pub finished_receiver: Option<ReceiverKey>,
    pub required_permission: Option<String>,
    pub options: Option<Bundle>,
    /// Deprecated `sendInner` extras (`ActivityTaskManagerService.startActivityIntentSender`).
    pub result_to: Option<ActivityToken>,
    pub result_who: Option<String>,
    pub activity_request_code: i32,
    pub flags_mask: i32,
    pub flags_values: i32,
}

// ---- keys and records ---------------------------------------------------------------------------------------------

/// `PendingIntentRecord.Key`.
#[derive(Clone, Debug)]
pub struct Key {
    pub kind: i32,
    pub package: String,
    pub feature: Option<String>,
    pub activity: Option<ActivityToken>,
    pub who: Option<String>,
    pub request_code: i32,
    pub request_intent: Option<Intent>,
    pub request_resolved_type: Option<String>,
    pub options: Option<Bundle>,
    pub all_intents: Option<Vec<Intent>>,
    pub all_resolved_types: Option<Vec<Option<String>>>,
    pub flags: i32,
    pub user_id: i32,
}

impl Key {
    /// `Key.equals`: the options and the extras are not part of the identity.
    pub fn matches(&self, o: &Key) -> bool {
        if self.kind != o.kind
            || self.user_id != o.user_id
            || self.package != o.package
            || self.feature != o.feature
            || self.activity != o.activity
            || self.who != o.who
            || self.request_code != o.request_code
            || self.request_resolved_type != o.request_resolved_type
            || self.flags != o.flags
        {
            return false;
        }
        match (&self.request_intent, &o.request_intent) {
            (None, None) => true,
            (Some(a), Some(b)) => a.filter_equals(b),
            _ => false,
        }
    }

    fn bucket(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.kind.hash(&mut h);
        self.package.hash(&mut h);
        self.feature.hash(&mut h);
        self.activity.hash(&mut h);
        self.who.hash(&mut h);
        self.request_code.hash(&mut h);
        self.request_resolved_type.hash(&mut h);
        self.flags.hash(&mut h);
        self.user_id.hash(&mut h);
        if let Some(i) = &self.request_intent {
            fillin::filter_hash(i).hash(&mut h);
        }
        h.finish()
    }

    /// `Key.typeName()`.
    pub fn type_name(&self) -> String {
        match self.kind {
            INTENT_SENDER_ACTIVITY => "startActivity".into(),
            INTENT_SENDER_BROADCAST => "broadcastIntent".into(),
            INTENT_SENDER_SERVICE => "startService".into(),
            INTENT_SENDER_FOREGROUND_SERVICE => "startForegroundService".into(),
            INTENT_SENDER_ACTIVITY_RESULT => "activityResult".into(),
            n => n.to_string(),
        }
    }

    /// `Key.toString()` (the intent in short form).
    pub fn describe(&self) -> String {
        format!(
            "Key{{{} pkg={}{} intent={} flags=0x{:x} u={}}} requestCode={}",
            self.type_name(),
            self.package,
            self.feature.as_ref().map(|f| format!("/{f}")).unwrap_or_default(),
            self.request_intent.as_ref().map(short_intent).unwrap_or_else(|| "<null>".into()),
            self.flags,
            self.user_id,
            self.request_code
        )
    }
}

fn short_intent(i: &Intent) -> String {
    let mut s = String::new();
    if let Some(a) = &i.action {
        s.push_str(&format!("act={a} "));
    }
    if let Some(c) = &i.component {
        s.push_str(&format!("cmp={} ", c.flatten_to_short_string()));
    }
    if let Some(p) = &i.package {
        s.push_str(&format!("pkg={p} "));
    }
    if let Some(d) = &i.data {
        s.push_str(&format!("dat={d} "));
    }
    s.trim_end().to_string()
}

/// `PendingIntentRecord.TempAllowListDuration`.
#[derive(Clone, Debug, PartialEq)]
pub struct TempAllowListDuration {
    pub duration: i64,
    pub kind: i32,
    pub reason_code: i32,
    pub reason: Option<String>,
}

/// `PendingIntent.send(..., FLAG_*_SENDER)` flags of `setPendingIntentAllowBgActivityStarts`.
pub const FLAG_ACTIVITY_SENDER: i32 = 1 << 0;
pub const FLAG_BROADCAST_SENDER: i32 = 1 << 1;
pub const FLAG_SERVICE_SENDER: i32 = 1 << 2;

#[derive(Clone, Debug)]
struct Record {
    key: Key,
    uid: i32,
    sent: bool,
    canceled: bool,
    cancel_reason: i32,
    /// Insertion-ordered `ArrayMap<IBinder, TempAllowListDuration>`.
    allowlist: Vec<(Option<BinderKey>, TempAllowListDuration)>,
    /// `RemoteCallbackList<IResultReceiver>`: a listener binder is registered once.
    cancel_listeners: Vec<BinderKey>,
    allow_bg_activity: BTreeSet<BinderKey>,
    allow_bg_broadcast: BTreeSet<BinderKey>,
    allow_bg_service: BTreeSet<BinderKey>,
    /// `mIntentSenderRecords` currently maps this record's key to it.
    in_map: bool,
}

/// A read-only view of a record for the adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordInfo {
    pub package: String,
    pub feature: Option<String>,
    pub uid: i32,
    pub kind: i32,
    pub flags: i32,
    pub user_id: i32,
    pub canceled: bool,
    pub cancel_reason: i32,
    pub sent: bool,
}

// ---- effects ------------------------------------------------------------------------------------------------------

/// Side effects of controller operations, to execute in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `handlePendingIntentCancelled`: `IResultReceiver.send(RESULT_CANCELED = 0, null)` on each listener (async).
    NotifyCancelled { id: PiId, listeners: Vec<BinderKey> },
    /// `AlarmManagerInternal.remove(new PendingIntent(rec))`: alarms and jobs holding this PendingIntent are dropped.
    AlarmsRemove { id: PiId },
    /// `ActivityTaskManagerInternal.clearPendingResultForActivity(activity, rec.ref)`.
    ClearPendingResult { activity: ActivityToken, id: PiId },
    /// `Slog.wtf("Too many PendingIntent created for uid ...")`.
    TooManyPendingIntents { uid: i32, recent: Vec<String> },
}

/// `BackgroundStartPrivileges`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bal {
    /// `NONE`.
    None,
    /// `ALLOW_FGS`: may start foreground services from the background, not activities.
    AllowFgs,
    /// `ALLOW_BAL`: both.
    AllowBal,
}

impl Bal {
    pub fn allows_background_activity_starts(self) -> bool {
        self == Bal::AllowBal
    }
    pub fn allows_background_fgs_starts(self) -> bool {
        self != Bal::None
    }
}

/// Everything needed to start the activity/activities as the creator
/// (`ActivityTaskManagerInternal.startActivityInPackage` / `startActivitiesInPackage`).
#[derive(Clone, Debug, PartialEq)]
pub struct StartActivity {
    pub creator_uid: i32,
    pub calling_pid: i32,
    pub calling_uid: i32,
    pub package: String,
    pub feature: Option<String>,
    /// The final intent (for several intents: the last one, `intents[len-1]`).
    pub intent: Intent,
    pub resolved_type: Option<String>,
    /// All intents when the PendingIntent was made with several (`startActivities`), the last one being `intent`.
    pub all_intents: Option<Vec<Intent>>,
    pub all_resolved_types: Option<Vec<Option<String>>>,
    pub result_to: Option<ActivityToken>,
    pub result_who: Option<String>,
    pub request_code: i32,
    pub user_id: i32,
    /// The creator's options (`key.options`) and the sender's (`options`); `merged_options` has the sender's over the
    /// creator's.
    pub creator_options: Option<Bundle>,
    pub sender_options: Option<Bundle>,
    pub allow_background_activity_start: bool,
    pub bal: ActivityBal,
    pub id: PiId,
}

/// The inputs of the background-activity-start decision and the simplified verdict (see the module docs of
/// `docs/core/rbpi.md`: Rubisco has no BAL gate yet; this is what a gate needs and a conservative default for it).
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityBal {
    pub allowed_by_token: bool,
    pub sender_foreground: bool,
    pub creator_foreground: bool,
    pub creator_mode: i32,
    pub sender_mode: i32,
    /// token || creator or sender is root/system/shell || sender top/visible || (creator visible and neither side denies).
    pub verdict: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartBroadcast {
    pub package: String,
    pub feature: Option<String>,
    pub creator_uid: i32,
    pub calling_uid: i32,
    pub calling_pid: i32,
    pub intent: Intent,
    pub resolved_type: Option<String>,
    /// `finishedReceiver` + the sender's thread: `resultTo` of an ordered broadcast.
    pub finished_receiver: Option<ReceiverKey>,
    pub finished_thread: Option<ThreadKey>,
    pub result_code: i32,
    /// `createSafeActivityOptionsBundle(options)`: only `launchDisplayId`, passed as the result extras.
    pub result_extras: Option<Bundle>,
    pub required_permission: Option<String>,
    pub options: Option<Bundle>,
    /// `finishedReceiver != null`.
    pub ordered: bool,
    pub user_id: i32,
    pub bal: Bal,
    pub id: PiId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartService {
    pub creator_uid: i32,
    pub intent: Intent,
    pub resolved_type: Option<String>,
    pub foreground: bool,
    pub package: String,
    pub feature: Option<String>,
    pub user_id: i32,
    pub bal: Bal,
    pub id: PiId,
}

/// What to do for a send.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    StartActivity(Box<StartActivity>),
    /// `ActivityTaskManagerInternal.sendActivityResult(-1, activity, who, requestCode, code, intent)`.
    SendActivityResult { activity: ActivityToken, who: Option<String>, request_code: i32, code: i32, intent: Intent },
    Broadcast(Box<StartBroadcast>),
    StartService(Box<StartService>),
}

/// `AMS.tempAllowlistForPendingIntent(callingPid, callingUid, targetUid, duration, type, reasonCode, reason)`.
#[derive(Clone, Debug, PartialEq)]
pub struct TempAllowlist {
    pub calling_pid: i32,
    pub calling_uid: i32,
    pub target_uid: i32,
    pub duration: i64,
    pub kind: i32,
    pub reason_code: i32,
    pub reason: String,
}

/// The `finishedReceiver.performReceive(new Intent(finalIntent), 0, null, null, false, false, key.userId)` call.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedCallback {
    pub receiver: ReceiverKey,
    pub intent: Intent,
    pub user_id: i32,
}

/// The outcome of a send, before the adapter executes the primary action.
#[derive(Clone, Debug, PartialEq)]
pub struct SendPlan {
    pub id: PiId,
    /// The record was already canceled: nothing happens, [`START_CANCELED`] comes back.
    pub canceled: bool,
    /// Effects of the bookkeeping (a ONE_SHOT cancel), to run first.
    pub effects: Vec<Effect>,
    pub temp_allowlist: Option<TempAllowlist>,
    pub action: Option<Action>,
    /// `sendFinish`: the sender asked for a completion callback.
    pub finish: Option<FinishedCallback>,
}

/// The result of the primary action.
#[derive(Clone, Debug, PartialEq)]
pub enum Primary {
    /// `startActivityInPackage` result; `Err` = it threw a `RuntimeException` (logged, `res` stays `START_SUCCESS`).
    Activity(Result<i32, ()>),
    ActivityResult,
    /// `broadcastIntentInPackage` result.
    Broadcast(Result<i32, ()>),
    /// `startServiceInPackage`: `Err(true)` = `TransactionTooLargeException` (`START_CANCELED`), `Err(false)` = other.
    Service(Result<(), bool>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    /// What `IActivityManager.sendIntentSender` returns.
    pub result: i32,
    pub finished: Option<FinishedCallback>,
}

impl SendPlan {
    /// The tail of `sendInner`: `sendFinish` is cleared by a successful broadcast; the callback only fires when the
    /// result is not `START_CANCELED`.
    pub fn complete(&self, primary: Primary) -> Completion {
        if self.canceled {
            return Completion { result: START_CANCELED, finished: None };
        }
        let mut res = START_SUCCESS;
        let mut send_finish = self.finish.is_some();
        match primary {
            Primary::Activity(Ok(r)) => res = r,
            Primary::Activity(Err(())) | Primary::ActivityResult => {}
            Primary::Broadcast(Ok(r)) => {
                if r == BROADCAST_SUCCESS {
                    send_finish = false;
                }
            }
            Primary::Broadcast(Err(())) => {}
            Primary::Service(Ok(())) | Primary::Service(Err(false)) => {}
            Primary::Service(Err(true)) => res = START_CANCELED,
        }
        let finished = if send_finish && res != START_CANCELED { self.finish.clone() } else { None };
        Completion { result: res, finished }
    }
}

// ---- the controller -----------------------------------------------------------------------------------------------

pub struct PendingIntentController {
    cfg: Config,
    next_id: u64,
    records: BTreeMap<PiId, Record>,
    /// `mIntentSenderRecords`: key bucket -> records whose key is in the map.
    map: HashMap<u64, Vec<PiId>>,
    /// `mIntentsPerUid`.
    per_uid: BTreeMap<i32, usize>,
    /// `mRecentIntentsPerUid`.
    recent: BTreeMap<i32, Vec<String>>,
}

impl Default for PendingIntentController {
    fn default() -> Self {
        PendingIntentController::new(Config::default())
    }
}

impl PendingIntentController {
    pub fn new(cfg: Config) -> Self {
        PendingIntentController { cfg, next_id: 1, records: BTreeMap::new(), map: HashMap::new(), per_uid: BTreeMap::new(), recent: BTreeMap::new() }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    // ---- creation ----

    /// `ActivityManagerService.getIntentSenderWithFeatureAsApp` + `ActivityTaskManagerService.getIntentSenderLocked` +
    /// `PendingIntentController.getIntentSender`.
    pub fn get_intent_sender(&mut self, world: &dyn PiWorld, req: GetRequest) -> Result<GetResult, PiError> {
        let mut req = req;
        // ---- AMS.getIntentSenderWithFeatureAsApp: refuse leaked fds, bad flags, implicit mutable ----
        if let Some(intents) = req.intents.as_mut() {
            if intents.is_empty() {
                return Err(iae("Intents array length must be >= 1"));
            }
            if req.intents_have_fds {
                return Err(iae("File descriptors passed in Intent"));
            }
            for (i, intent) in intents.iter_mut().enumerate() {
                if req.kind == INTENT_SENDER_BROADCAST && intent.flags & FLAG_RECEIVER_BOOT_UPGRADE != 0 {
                    return Err(iae("Can't use FLAG_RECEIVER_BOOT_UPGRADE here"));
                }
                let is_activity_result = req.kind == INTENT_SENDER_ACTIVITY_RESULT;
                // `Activity.createPendingResult` does not go through `PendingIntent.checkPendingIntent`, and the system builds
                // its own PendingIntents with explicit flags: the client rules apply to app-created, non-result types only
                if self.cfg.enforce_client_flag_rules && !is_activity_result && req.owner_uid >= FIRST_APPLICATION_UID {
                    check_client_flag_rules(req.flags, intent, world.target_sdk_of_package(&req.package, user_for_sdk(req.user_id)), &req.package, is_activity_result)?;
                }
                if is_new_mutable_disallowed_implicit(req.flags, intent, is_activity_result) {
                    let enabled = world.target_sdk_of_package(&req.package, user_for_sdk(req.user_id)) >= SDK_UPSIDE_DOWN_CAKE;
                    if enabled {
                        return Err(iae(format!(
                            "{}: Targeting U+ (version {} and above) disallows creating or retrieving a PendingIntent with FLAG_MUTABLE, an implicit Intent within and without FLAG_NO_CREATE and FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT for security reasons. To retrieve an already existing PendingIntent, use FLAG_NO_CREATE, however, to create a new PendingIntent with an implicit Intent use FLAG_IMMUTABLE.",
                            req.package, SDK_UPSIDE_DOWN_CAKE
                        )));
                    }
                }
                let _ = i;
                // intents[i] = new Intent(intent); removeExtendedFlags(EXTENDED_FLAG_FILTER_MISMATCH)
                intent.extended_flags &= !EXTENDED_FLAG_FILTER_MISMATCH;
            }
            if let Some(rt) = &req.resolved_types {
                if rt.len() != intents.len() {
                    return Err(iae("Intent array length does not match resolvedTypes length"));
                }
            }
        }
        if req.options_have_fds {
            return Err(iae("File descriptors passed in options"));
        }
        if req.owner_uid != 0 && req.owner_uid != SYSTEM_UID && !world.is_same_app(&req.package, req.owner_uid) {
            return Err(PiError::Security(format!(
                "Permission Denial: getIntentSender() from pid={}, uid={} is not allowed to send as package {}",
                req.calling_pid, req.owner_uid, req.package
            )));
        }
        // ---- ATM.getIntentSenderLocked (ACTIVITY_RESULT) ----
        if req.kind == INTENT_SENDER_ACTIVITY_RESULT {
            match req.activity.map(|a| world.activity_state(a)) {
                Some(ActivityState::Alive) => {}
                _ => return Ok(GetResult::default()),
            }
        }
        self.controller_get(world, req)
    }

    fn controller_get(&mut self, world: &dyn PiWorld, req: GetRequest) -> Result<GetResult, PiError> {
        let mut options = req.options.clone();
        // ActivityOptions.getPendingIntentBackgroundActivityStartMode() != SYSTEM_DEFINED on creation
        if let Some(b) = options.as_mut() {
            let mode = b.get_int_or(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED);
            if mode != MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED {
                // PENDING_INTENT_OPTIONS_CHECK: @EnabledAfter(targetSdkVersion = UPSIDE_DOWN_CAKE)
                if world.target_sdk_of_uid(req.owner_uid) > SDK_UPSIDE_DOWN_CAKE {
                    return Err(iae("pendingIntentBackgroundActivityStartMode must not be set when creating a PendingIntent"));
                }
                b.remove(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED);
            }
        }
        let mut flags = req.flags;
        let no_create = flags & FLAG_NO_CREATE != 0;
        let cancel_current = flags & FLAG_CANCEL_CURRENT != 0;
        let update_current = flags & FLAG_UPDATE_CURRENT != 0;
        flags &= !(FLAG_NO_CREATE | FLAG_CANCEL_CURRENT | FLAG_UPDATE_CURRENT);

        let intents = req.intents;
        let resolved_types = req.resolved_types;
        let key = Key {
            kind: req.kind,
            package: req.package.clone(),
            feature: req.feature.clone(),
            activity: req.activity,
            who: req.who.clone(),
            request_code: req.request_code,
            request_intent: intents.as_ref().and_then(|v| v.last().cloned()),
            request_resolved_type: resolved_types.as_ref().and_then(|v| v.last().cloned().flatten()),
            options,
            all_intents: intents.clone(),
            all_resolved_types: resolved_types.clone(),
            flags,
            user_id: req.user_id,
        };
        let mut effects = Vec::new();
        let existing = self.find_in_map(&key);
        if let Some(id) = existing {
            if !cancel_current {
                if update_current {
                    let rec = self.records.get_mut(&id).unwrap();
                    // rec.key.requestIntent.replaceExtras(intents[last]); intents[last] = rec.key.requestIntent;
                    // rec.key.allIntents = intents; allResolvedTypes = resolvedTypes
                    if let Some(ri) = rec.key.request_intent.as_mut() {
                        match intents.as_ref().and_then(|v| v.last()) {
                            Some(last) => fillin::replace_extras(ri, last),
                            None => ri.extras = None,
                        }
                    }
                    match intents {
                        Some(mut v) => {
                            if let (Some(last), Some(ri)) = (v.last_mut(), rec.key.request_intent.as_ref()) {
                                *last = ri.clone();
                            }
                            rec.key.all_intents = Some(v);
                            rec.key.all_resolved_types = resolved_types;
                        }
                        None => {
                            rec.key.all_intents = None;
                            rec.key.all_resolved_types = None;
                        }
                    }
                }
                return Ok(GetResult { id: Some(id), created: false, effects });
            }
            // makeIntentSenderCanceled(rec, SUPERSEDED); mIntentSenderRecords.remove(key); decrementUidStat
            effects.extend(self.make_canceled(id, CANCEL_REASON_SUPERSEDED));
            self.remove_from_map(id);
            self.decrement_uid_stat(id);
        }
        if no_create {
            // `return rec;` after the supersede branch only happens when cancelCurrent && noCreate: rec was canceled,
            // Java returns that (now canceled) record
            return Ok(GetResult { id: existing, created: false, effects });
        }
        let id = PiId(self.next_id);
        self.next_id += 1;
        let rec = Record {
            key,
            uid: req.owner_uid,
            sent: false,
            canceled: false,
            cancel_reason: CANCEL_REASON_NULL,
            allowlist: Vec::new(),
            cancel_listeners: Vec::new(),
            allow_bg_activity: BTreeSet::new(),
            allow_bg_broadcast: BTreeSet::new(),
            allow_bg_service: BTreeSet::new(),
            in_map: false,
        };
        self.insert_in_map(id, rec);
        effects.extend(self.increment_uid_stat(id));
        Ok(GetResult { id: Some(id), created: true, effects })
    }

    fn find_in_map(&self, key: &Key) -> Option<PiId> {
        let b = key.bucket();
        self.map.get(&b)?.iter().copied().find(|id| self.records.get(id).is_some_and(|r| r.key.matches(key)))
    }

    fn insert_in_map(&mut self, id: PiId, mut rec: Record) {
        rec.in_map = true;
        self.map.entry(rec.key.bucket()).or_default().push(id);
        self.records.insert(id, rec);
    }

    fn remove_from_map(&mut self, id: PiId) {
        let Some(rec) = self.records.get_mut(&id) else { return };
        if !rec.in_map {
            return;
        }
        rec.in_map = false;
        let b = rec.key.bucket();
        if let Some(v) = self.map.get_mut(&b) {
            v.retain(|x| *x != id);
            if v.is_empty() {
                self.map.remove(&b);
            }
        }
    }

    // ---- cancel ----

    /// `makeIntentSenderCanceled`: marks canceled and hands the listeners out.
    fn make_canceled(&mut self, id: PiId, reason: i32) -> Vec<Effect> {
        let Some(rec) = self.records.get_mut(&id) else { return Vec::new() };
        rec.canceled = true;
        rec.cancel_reason = reason;
        let listeners = std::mem::take(&mut rec.cancel_listeners);
        let mut e = Vec::new();
        if !listeners.is_empty() {
            e.push(Effect::NotifyCancelled { id, listeners });
        }
        e.push(Effect::AlarmsRemove { id });
        e
    }

    /// `PendingIntentController.cancelIntentSender(IIntentSender)` from the binder: only the owning app may cancel.
    pub fn cancel_intent_sender(&mut self, world: &dyn PiWorld, id: PiId, calling_pid: i32, calling_uid: i32) -> Result<Vec<Effect>, PiError> {
        let Some(rec) = self.records.get(&id) else { return Ok(Vec::new()) };
        let package = rec.key.package.clone();
        let uid = world.package_uid(&package, user_id_of(calling_uid));
        match uid {
            Some(u) if is_same_app(u, calling_uid) => {}
            _ => {
                return Err(PiError::Security(format!(
                    "Permission Denial: cancelIntentSender() from pid={calling_pid}, uid={calling_uid} is not allowed to cancel package {package}"
                )));
            }
        }
        Ok(self.cancel_record(id, true, CANCEL_REASON_OWNER_CANCELED))
    }

    /// `cancelIntentSender(PendingIntentRecord, cleanActivity, reason)`: cancel, `mIntentSenderRecords.remove(rec.key)`
    /// (whichever record the key maps to, as Java: after a CANCEL_CURRENT that made a newer record with an equal key, this
    /// unmaps the newer one), `decrementUidStatLocked(rec)`.
    pub fn cancel_record(&mut self, id: PiId, clean_activity: bool, reason: i32) -> Vec<Effect> {
        let Some(key) = self.records.get(&id).map(|r| r.key.clone()) else { return Vec::new() };
        let mut e = self.make_canceled(id, reason);
        if let Some(mapped) = self.find_in_map(&key) {
            self.remove_from_map(mapped);
        }
        self.decrement_uid_stat(id);
        if clean_activity {
            if let Some(a) = key.activity {
                e.push(Effect::ClearPendingResult { activity: a, id });
            }
        }
        e
    }

    /// `ActivityRecord.cleanUp` of a finishing activity: its ACTIVITY_RESULT records are canceled
    /// (`CANCEL_REASON_HOSTING_ACTIVITY_DESTROYED`, without `clearPendingResult`).
    pub fn activity_finished(&mut self, activity: ActivityToken) -> Vec<Effect> {
        let ids: Vec<PiId> = self
            .records
            .iter()
            .filter(|(_, r)| r.key.kind == INTENT_SENDER_ACTIVITY_RESULT && r.key.activity == Some(activity) && !r.canceled)
            .map(|(i, _)| *i)
            .collect();
        let mut e = Vec::new();
        for id in ids {
            e.extend(self.cancel_record(id, false, CANCEL_REASON_HOSTING_ACTIVITY_DESTROYED));
        }
        e
    }

    /// `removePendingIntentsForPackage(packageName, userId, appId, doIt, cancelReason)`. `package == None` stops a user.
    /// Returns whether something matched (with `do_it == false`: whether anything would be removed).
    pub fn remove_for_package(&mut self, package: Option<&str>, user_id: i32, app_id: i32, do_it: bool, reason: i32) -> (bool, Vec<Effect>) {
        let mut hit = Vec::new();
        for (id, r) in self.records.iter() {
            if !r.in_map {
                continue;
            }
            match package {
                None => {
                    if r.key.user_id != user_id {
                        continue;
                    }
                }
                Some(p) => {
                    if super::consts::app_id(r.uid) != app_id {
                        continue;
                    }
                    if user_id != USER_ALL && r.key.user_id != user_id {
                        continue;
                    }
                    if r.key.package != p {
                        continue;
                    }
                }
            }
            if !do_it {
                return (true, Vec::new());
            }
            hit.push(*id);
        }
        let mut effects = Vec::new();
        let did = !hit.is_empty();
        for id in hit {
            // it.remove(); makeIntentSenderCanceled; decrementUidStat; clearPendingResultForActivity
            effects.extend(self.make_canceled(id, reason));
            self.remove_from_map(id);
            self.decrement_uid_stat(id);
            if let Some(a) = self.records.get(&id).and_then(|r| r.key.activity) {
                effects.push(Effect::ClearPendingResult { activity: a, id });
            }
        }
        (did, effects)
    }

    /// The last reference to the record's binder is gone (`finalize` -> `completeFinalize`).
    pub fn release(&mut self, id: PiId) {
        let Some(rec) = self.records.get(&id) else { return };
        let in_map = rec.in_map;
        if !rec.canceled && in_map {
            self.remove_from_map(id);
            self.decrement_uid_stat(id);
        }
        self.records.remove(&id);
    }

    // ---- listeners ----

    /// `registerIntentSenderCancelListener`: `false` when the record is already canceled (the caller is told, nothing is
    /// registered), `true` otherwise (also for a record we do not know: "not success, but we don't know if it's canceled").
    pub fn register_cancel_listener(&mut self, id: PiId, listener: BinderKey) -> bool {
        match self.records.get_mut(&id) {
            None => true,
            Some(r) if r.canceled => false,
            Some(r) => {
                if !r.cancel_listeners.contains(&listener) {
                    r.cancel_listeners.push(listener);
                }
                true
            }
        }
    }

    pub fn unregister_cancel_listener(&mut self, id: PiId, listener: BinderKey) {
        if let Some(r) = self.records.get_mut(&id) {
            r.cancel_listeners.retain(|l| *l != listener);
        }
    }

    // ---- allowlist ----

    /// `setPendingIntentAllowlistDuration`.
    pub fn set_allowlist_duration(&mut self, id: PiId, token: Option<BinderKey>, duration: i64, kind: i32, reason_code: i32, reason: Option<String>) {
        let Some(r) = self.records.get_mut(&id) else { return };
        if duration > 0 {
            let v = TempAllowListDuration { duration, kind, reason_code, reason };
            match r.allowlist.iter_mut().find(|(t, _)| *t == token) {
                Some(e) => e.1 = v,
                None => r.allowlist.push((token, v)),
            }
        } else {
            r.allowlist.retain(|(t, _)| *t != token);
        }
    }

    pub fn allowlist_duration(&self, id: PiId, token: Option<BinderKey>) -> Option<TempAllowListDuration> {
        self.records.get(&id)?.allowlist.iter().find(|(t, _)| *t == token).map(|(_, d)| d.clone())
    }

    /// `PendingIntentRecord.setAllowBgActivityStarts(token, flags)`.
    pub fn set_allow_bg_activity_starts(&mut self, id: PiId, token: BinderKey, flags: i32) {
        let Some(r) = self.records.get_mut(&id) else { return };
        if flags & FLAG_ACTIVITY_SENDER != 0 {
            r.allow_bg_activity.insert(token);
        }
        if flags & FLAG_BROADCAST_SENDER != 0 {
            r.allow_bg_broadcast.insert(token);
        }
        if flags & FLAG_SERVICE_SENDER != 0 {
            r.allow_bg_service.insert(token);
        }
    }

    /// `PendingIntentRecord.clearAllowBgActivityStarts(token)`: also turns an FGS-allowed temp allowlist into not-allowed.
    pub fn clear_allow_bg_activity_starts(&mut self, id: PiId, token: BinderKey) {
        let Some(r) = self.records.get_mut(&id) else { return };
        r.allow_bg_activity.remove(&token);
        r.allow_bg_broadcast.remove(&token);
        r.allow_bg_service.remove(&token);
        if let Some((_, d)) = r.allowlist.iter_mut().find(|(t, _)| *t == Some(token)) {
            if d.kind == TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_ALLOWED {
                d.kind = TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_NOT_ALLOWED;
            }
        }
    }

    // ---- per uid counts ----

    fn increment_uid_stat(&mut self, id: PiId) -> Vec<Effect> {
        let Some(rec) = self.records.get(&id) else { return Vec::new() };
        let uid = rec.uid;
        let descr = rec.key.describe();
        let n = {
            let c = self.per_uid.entry(uid).or_insert(0);
            *c += 1;
            *c
        };
        let thr = self.cfg.warning_threshold;
        let low = (thr + 1).saturating_sub(RECENT_N);
        let mut out = Vec::new();
        if n == low {
            self.recent.insert(uid, Vec::new());
        }
        if n >= low && n <= thr {
            if let Some(h) = self.recent.get_mut(&uid) {
                h.push(descr);
                if h.len() > RECENT_N {
                    h.remove(0);
                }
                if n == thr {
                    out.push(Effect::TooManyPendingIntents { uid, recent: h.clone() });
                    self.recent.remove(&uid);
                }
            }
        }
        out
    }

    fn decrement_uid_stat(&mut self, id: PiId) {
        let Some(rec) = self.records.get(&id) else { return };
        let uid = rec.uid;
        if let Some(c) = self.per_uid.get_mut(&uid) {
            let n = c.saturating_sub(1);
            if n == self.cfg.warning_threshold.saturating_sub(RECENT_N) {
                self.recent.remove(&uid);
            }
            if n == 0 {
                self.per_uid.remove(&uid);
            } else {
                *c = n;
            }
        }
    }

    // ---- send ----

    /// `PendingIntentRecord.sendInner` up to (not including) the calls into the activity/broadcast/service managers.
    pub fn send(&mut self, world: &dyn PiWorld, req: SendRequest) -> Result<SendPlan, PiError> {
        let Some(id) = req.id else { return Err(PiError::NullPointer("target".into())) };
        let Some(rec) = self.records.get_mut(&id) else {
            return Ok(SendPlan { id, canceled: true, effects: Vec::new(), temp_allowlist: None, action: None, finish: None });
        };
        if rec.canceled {
            return Ok(SendPlan { id, canceled: true, effects: Vec::new(), temp_allowlist: None, action: None, finish: None });
        }
        rec.sent = true;
        let key = rec.key.clone();
        let creator_uid = rec.uid;
        let allow_bg_act = rec.allow_bg_activity.clone();
        let allow_bg_bc = rec.allow_bg_broadcast.clone();
        let allow_bg_svc = rec.allow_bg_service.clone();
        let duration = rec.allowlist.iter().find(|(t, _)| *t == req.allowlist_token).map(|(_, d)| d.clone());
        let mut effects = Vec::new();
        if key.flags & FLAG_ONE_SHOT != 0 {
            effects.extend(self.cancel_record(id, true, CANCEL_REASON_ONE_SHOT_SENT));
        }
        let mut final_intent = key.request_intent.clone().unwrap_or_default();
        let mut resolved_type = req.resolved_type.clone();
        let mut flags_mask = req.flags_mask;
        let mut flags_values = req.flags_values;
        let immutable = key.flags & FLAG_IMMUTABLE != 0;
        if !immutable {
            match &req.intent {
                Some(intent) => {
                    let changes = fillin::fill_in(&mut final_intent, intent, key.flags);
                    if changes & FILL_IN_DATA == 0 {
                        resolved_type = key.request_resolved_type.clone();
                    }
                }
                None => resolved_type = key.request_resolved_type.clone(),
            }
            flags_mask &= !IMMUTABLE_FLAGS;
            flags_values &= flags_mask;
            final_intent.flags = (final_intent.flags & !flags_mask) | flags_values;
        } else {
            resolved_type = key.request_resolved_type.clone();
        }

        // Apply any launch flags from the ActivityOptions (consistent launch mode even if the PendingIntent is immutable)
        let mut sender_options = req.options.clone();
        if let Some(b) = sender_options.as_mut() {
            let creator_mode = b.get_int_or(KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE, MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED);
            if creator_mode != MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED {
                if world.target_sdk_of_uid(req.calling_uid) > SDK_UPSIDE_DOWN_CAKE {
                    return Err(iae("pendingIntentCreatorBackgroundActivityStartMode must not be set when sending a PendingIntent"));
                }
                b.remove(KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE);
            }
            // ActivityOptions.getPendingIntentLaunchFlags(): only NEW_TASK, MULTIPLE_TASK, RECEIVER_FOREGROUND
            let lf = b.get_int_or(KEY_PENDING_INTENT_LAUNCH_FLAGS, 0) & (FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_MULTIPLE_TASK | FLAG_RECEIVER_FOREGROUND);
            final_intent.flags |= lf;
        }

        // all intents for a multi-intent ACTIVITY
        let (all_intents, all_resolved) = if key.kind == INTENT_SENDER_ACTIVITY && key.all_intents.as_ref().is_some_and(|v| v.len() > 1) {
            let mut ai = key.all_intents.clone().unwrap();
            let mut rt: Vec<Option<String>> = match &key.all_resolved_types {
                Some(v) => v.clone(),
                None => vec![None; ai.len()],
            };
            rt.resize(ai.len(), None);
            *ai.last_mut().unwrap() = final_intent.clone();
            *rt.last_mut().unwrap() = resolved_type.clone();
            (Some(ai), Some(rt))
        } else {
            (None, None)
        };

        // BroadcastController.enforceBroadcastOptionPermissionsInternal
        if key.kind == INTENT_SENDER_BROADCAST {
            if let Some(b) = &sender_options {
                if req.calling_uid != SYSTEM_UID {
                    let o = BroadcastOptionsBundle::from_bundle(b);
                    if o.flags & FLAG_IS_ALARM_BROADCAST != 0 {
                        return Err(PiError::Security("Non-system callers may not flag broadcasts as alarm".into()));
                    }
                    if o.flags & FLAG_INTERACTIVE != 0 && !world.check_permission(PERM_BROADCAST_OPTION_INTERACTIVE, req.calling_pid, req.calling_uid) {
                        return Err(PiError::Security(format!(
                            "Permission Denial: setInteractive from pid={}, uid={} requires {}",
                            req.calling_pid, req.calling_uid, PERM_BROADCAST_OPTION_INTERACTIVE
                        )));
                    }
                }
            }
        }

        // temp allowlist
        let temp_allowlist = if let Some(d) = duration {
            let mut tag = String::from("setPendingIntentAllowlistDuration,reason:");
            tag.push_str(d.reason.as_deref().unwrap_or(""));
            tag.push_str(",pendingintent:");
            tag.push_str(&format_uid(req.calling_uid));
            tag.push(':');
            if let Some(a) = &final_intent.action {
                tag.push_str(a);
            } else if let Some(c) = &final_intent.component {
                tag.push_str(&c.flatten_to_short_string());
            } else if let Some(data) = &final_intent.data {
                tag.push_str(&safe_uri_string(&data.to_string()));
            }
            self.temp_allowlist_for_pending_intent(world, req.calling_pid, req.calling_uid, creator_uid, d.duration, d.kind, d.reason_code, tag)
        } else if key.kind == INTENT_SENDER_FOREGROUND_SERVICE {
            // a getForegroundService() PendingIntent uses the BroadcastOptions temp allowlist of the sender's options
            req.options.as_ref().and_then(|b| {
                let o = BroadcastOptionsBundle::from_bundle(b);
                o.temporary_allowlist.as_ref().filter(|t| t.duration_ms > 0).and_then(|t| {
                    self.temp_allowlist_for_pending_intent(world, req.calling_pid, req.calling_uid, creator_uid, t.duration_ms, t.ty, t.reason_code, t.reason.clone().unwrap_or_default())
                })
            })
        } else {
            None
        };

        let mut user_id = key.user_id;
        if user_id == USER_CURRENT {
            user_id = world.current_user();
        }

        let creator_options = key.options.clone();
        let sender_fg = world.is_uid_foreground(req.calling_uid);
        let action = match key.kind {
            INTENT_SENDER_ACTIVITY => {
                let sender_mode = sender_options.as_ref().map_or(MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED, |b| {
                    b.get_int_or(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED)
                });
                let creator_mode = creator_options.as_ref().map_or(MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED, |b| {
                    b.get_int_or(KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE, MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED)
                });
                let by_token = req.allowlist_token.is_some_and(|t| allow_bg_act.contains(&t));
                let creator_fg = world.is_uid_foreground(creator_uid);
                let privileged = |u: i32| matches!(u, ROOT_UID | SYSTEM_UID | SHELL_UID);
                let verdict = by_token
                    || privileged(creator_uid)
                    || privileged(req.calling_uid)
                    || sender_fg
                    || (creator_fg && creator_mode != MODE_BACKGROUND_ACTIVITY_START_DENIED && sender_mode != MODE_BACKGROUND_ACTIVITY_START_DENIED);
                Action::StartActivity(Box::new(StartActivity {
                    creator_uid,
                    calling_pid: req.calling_pid,
                    calling_uid: req.calling_uid,
                    package: key.package.clone(),
                    feature: key.feature.clone(),
                    intent: final_intent.clone(),
                    resolved_type: resolved_type.clone(),
                    all_intents,
                    all_resolved_types: all_resolved,
                    result_to: req.result_to,
                    result_who: req.result_who.clone(),
                    request_code: req.activity_request_code,
                    user_id,
                    creator_options: creator_options.clone(),
                    sender_options: sender_options.clone(),
                    allow_background_activity_start: by_token,
                    bal: ActivityBal { allowed_by_token: by_token, sender_foreground: sender_fg, creator_foreground: creator_fg, creator_mode, sender_mode, verdict },
                    id,
                }))
            }
            INTENT_SENDER_ACTIVITY_RESULT => Action::SendActivityResult {
                activity: key.activity.unwrap_or(0),
                who: key.who.clone(),
                request_code: key.request_code,
                code: req.code,
                intent: final_intent.clone(),
            },
            INTENT_SENDER_BROADCAST => {
                let bal = sender_bal(&allow_bg_bc, req.allowlist_token, sender_options.as_ref(), req.calling_uid, creator_uid, world);
                Action::Broadcast(Box::new(StartBroadcast {
                    package: key.package.clone(),
                    feature: key.feature.clone(),
                    creator_uid,
                    calling_uid: req.calling_uid,
                    calling_pid: req.calling_pid,
                    intent: final_intent.clone(),
                    resolved_type: resolved_type.clone(),
                    finished_receiver: req.finished_receiver,
                    finished_thread: req.caller_thread,
                    result_code: req.code,
                    result_extras: safe_activity_options_bundle(sender_options.as_ref()),
                    required_permission: req.required_permission.clone(),
                    options: sender_options.clone(),
                    ordered: req.finished_receiver.is_some(),
                    user_id,
                    bal,
                    id,
                }))
            }
            INTENT_SENDER_SERVICE | INTENT_SENDER_FOREGROUND_SERVICE => {
                let bal = sender_bal(&allow_bg_svc, req.allowlist_token, sender_options.as_ref(), req.calling_uid, creator_uid, world);
                Action::StartService(Box::new(StartService {
                    creator_uid,
                    intent: final_intent.clone(),
                    resolved_type: resolved_type.clone(),
                    foreground: key.kind == INTENT_SENDER_FOREGROUND_SERVICE,
                    package: key.package.clone(),
                    feature: key.feature.clone(),
                    user_id,
                    bal,
                    id,
                }))
            }
            _ => return Ok(SendPlan { id, canceled: false, effects, temp_allowlist, action: None, finish: None }),
        };
        let finish = req.finished_receiver.map(|r| FinishedCallback { receiver: r, intent: final_intent.clone(), user_id: key.user_id });
        Ok(SendPlan { id, canceled: false, effects, temp_allowlist, action: Some(action), finish })
    }

    /// `AMS.tempAllowlistForPendingIntentLocked`: the caller must be a process we know and either an allowlist manager or
    /// hold one of the three permissions; otherwise nothing is allowlisted.
    #[allow(clippy::too_many_arguments)]
    fn temp_allowlist_for_pending_intent(
        &self,
        world: &dyn PiWorld,
        caller_pid: i32,
        caller_uid: i32,
        target_uid: i32,
        duration: i64,
        kind: i32,
        reason_code: i32,
        reason: String,
    ) -> Option<TempAllowlist> {
        if !world.has_process(caller_pid) {
            return None;
        }
        if !world.is_allowlist_manager(caller_pid)
            && !world.check_permission(PERM_CHANGE_DEVICE_IDLE_TEMP_WHITELIST, caller_pid, caller_uid)
            && !world.check_permission(PERM_START_ACTIVITIES_FROM_BACKGROUND, caller_pid, caller_uid)
            && !world.check_permission(PERM_START_FOREGROUND_SERVICES_FROM_BACKGROUND, caller_pid, caller_uid)
        {
            return None;
        }
        Some(TempAllowlist { calling_pid: caller_pid, calling_uid: caller_uid, target_uid, duration, kind, reason_code, reason })
    }

    // ---- queries (the small IActivityManager methods) ----

    pub fn contains(&self, id: PiId) -> bool {
        self.records.contains_key(&id)
    }

    pub fn info(&self, id: PiId) -> Option<RecordInfo> {
        self.records.get(&id).map(|r| RecordInfo {
            package: r.key.package.clone(),
            feature: r.key.feature.clone(),
            uid: r.uid,
            kind: r.key.kind,
            flags: r.key.flags,
            user_id: r.key.user_id,
            canceled: r.canceled,
            cancel_reason: r.cancel_reason,
            sent: r.sent,
        })
    }

    /// `getPendingIntentFlags` (`key.flags`: without NO_CREATE/CANCEL_CURRENT/UPDATE_CURRENT).
    pub fn flags(&self, id: PiId) -> Option<i32> {
        self.records.get(&id).map(|r| r.key.flags)
    }

    /// `isIntentSenderTargetedToPackage`: every intent names a package or a component, not both unset... exactly the Java
    /// rule: false when `allIntents == null` or any intent has both a package and a component.
    pub fn is_targeted_to_package(&self, id: PiId) -> bool {
        let Some(r) = self.records.get(&id) else { return false };
        let Some(all) = &r.key.all_intents else { return false };
        for i in all {
            if i.package.is_some() && i.component.is_some() {
                return false;
            }
        }
        true
    }

    pub fn is_activity(&self, id: PiId) -> bool {
        self.records.get(&id).is_some_and(|r| r.key.kind == INTENT_SENDER_ACTIVITY)
    }
    pub fn is_broadcast(&self, id: PiId) -> bool {
        self.records.get(&id).is_some_and(|r| r.key.kind == INTENT_SENDER_BROADCAST)
    }
    pub fn is_foreground_service(&self, id: PiId) -> bool {
        self.records.get(&id).is_some_and(|r| r.key.kind == INTENT_SENDER_FOREGROUND_SERVICE)
    }
    pub fn is_service(&self, id: PiId) -> bool {
        self.records.get(&id).is_some_and(|r| r.key.kind == INTENT_SENDER_SERVICE)
    }

    /// `getIntentForIntentSender`: a copy of the request intent (the caller must hold `GET_INTENT_SENDER_INTENT`).
    pub fn intent_for(&self, id: PiId) -> Option<Intent> {
        self.records.get(&id)?.key.request_intent.clone()
    }

    /// `getTagForIntentSender`.
    pub fn tag_for(&self, id: PiId, prefix: Option<&str>) -> Option<String> {
        let r = self.records.get(&id)?;
        let i = r.key.request_intent.as_ref()?;
        let mut s = String::new();
        if let Some(p) = prefix {
            s.push_str(p);
        }
        if let Some(a) = &i.action {
            s.push_str(a);
        } else if let Some(c) = &i.component {
            s.push_str(&c.flatten_to_short_string());
        } else {
            s.push('?');
        }
        Some(s)
    }

    /// What `queryIntentComponentsForIntentSender` resolves: `(kind, intent, resolved type, user, uid)`.
    pub fn query_view(&self, id: PiId) -> Option<(i32, Intent, Option<String>, i32, i32)> {
        let r = self.records.get(&id)?;
        let i = r.key.request_intent.clone()?;
        Some((r.key.kind, i, r.key.request_resolved_type.clone(), r.key.user_id, r.uid))
    }

    /// `mIntentsPerUid`.
    pub fn count_for_uid(&self, uid: i32) -> usize {
        self.per_uid.get(&uid).copied().unwrap_or(0)
    }

    /// Records that `getIntentSender` can still find (`mIntentSenderRecords.size()`).
    pub fn mapped_len(&self) -> usize {
        self.records.values().filter(|r| r.in_map).count()
    }

    /// Records that exist (including canceled ones whose binder is still alive).
    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// `dumpPendingIntentStatsForStatsd`: `(uid, count, extras KB)`.
    pub fn stats(&self) -> Vec<(i32, usize, i32)> {
        let mut m: BTreeMap<i32, (usize, usize)> = BTreeMap::new();
        for r in self.records.values().filter(|r| r.in_map) {
            let e = m.entry(r.uid).or_insert((0, 0));
            e.0 += 1;
            e.1 += r.key.request_intent.as_ref().and_then(|i| i.extras.as_ref()).and_then(|b| b.to_wire().ok()).map_or(0, |w| w.len());
        }
        m.into_iter().map(|(uid, (n, bytes))| (uid, n, (bytes / 1024) as i32)).collect()
    }

    /// The listeners currently registered on a record (tests, dump).
    pub fn listeners(&self, id: PiId) -> Vec<BinderKey> {
        self.records.get(&id).map(|r| r.cancel_listeners.clone()).unwrap_or_default()
    }
}

fn user_for_sdk(user_id: i32) -> i32 {
    if user_id < 0 { 0 } else { user_id }
}

/// `PendingIntentRecord.getBackgroundStartPrivilegesForActivitySender(set, token, options, callingUid)`.
fn sender_bal(set: &BTreeSet<BinderKey>, token: Option<BinderKey>, options: Option<&Bundle>, calling_uid: i32, creator_uid: i32, world: &dyn PiWorld) -> Bal {
    if token.is_some_and(|t| set.contains(&t)) {
        return Bal::AllowBal;
    }
    // temporarily allow receivers and services to open activities from background if the PendingIntent.send() caller was
    // foreground at the time of sendInner(): (uid != callingUid || balCheckBroadcastWhenDispatched()) && isUidForeground
    if (creator_uid != calling_uid || FLAG_BAL_CHECK_BROADCAST_WHEN_DISPATCHED) && world.is_uid_foreground(calling_uid) {
        return bal_allowed_by_caller(options, calling_uid, world.target_sdk_of_uid(calling_uid));
    }
    Bal::None
}

/// `PendingIntentRecord.getBackgroundStartPrivilegesAllowedByCaller(options, callingUid, null)`.
pub fn bal_allowed_by_caller(options: Option<&Bundle>, calling_uid: i32, target_sdk: i32) -> Bal {
    let mode = options.map_or(MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED, |b| {
        b.get_int_or(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED)
    });
    match mode {
        MODE_BACKGROUND_ACTIVITY_START_DENIED => Bal::None,
        MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED => default_bal(calling_uid, target_sdk),
        _ => Bal::AllowBal,
    }
}

/// `PendingIntentRecord.getDefaultBackgroundStartPrivileges`: root/system must opt in explicitly (ALLOW_FGS); apps targeting
/// after TIRAMISU have `DEFAULT_RESCIND_BAL_PRIVILEGES_FROM_PENDING_INTENT_SENDER` enabled (ALLOW_FGS), older ones keep ALLOW_BAL.
pub fn default_bal(calling_uid: i32, target_sdk: i32) -> Bal {
    if calling_uid == ROOT_UID || calling_uid == SYSTEM_UID {
        return Bal::AllowFgs;
    }
    if target_sdk > SDK_TIRAMISU { Bal::AllowFgs } else { Bal::AllowBal }
}

/// `createSafeActivityOptionsBundle`: `ActivityOptions.makeBasic().setLaunchDisplayId(opts.getLaunchDisplayId()).toBundle()`.
fn safe_activity_options_bundle(options: Option<&Bundle>) -> Option<Bundle> {
    let o = options?;
    let mut b = Bundle::new();
    let d = o.get_int_or(KEY_LAUNCH_DISPLAY_ID, INVALID_DISPLAY);
    if d != INVALID_DISPLAY {
        b.put_int(KEY_LAUNCH_DISPLAY_ID, d);
    }
    Some(b)
}

/// `Uri.toSafeString()` for the allowlist tag: the host of http(s)/ftp URIs, nothing of private schemes.
fn safe_uri_string(uri: &str) -> String {
    let Some((scheme, rest)) = uri.split_once(':') else { return uri.to_string() };
    let l = scheme.to_ascii_lowercase();
    if matches!(l.as_str(), "tel" | "sip" | "sms" | "smsto" | "mailto" | "nfc") {
        return format!("{scheme}:xxx");
    }
    if matches!(l.as_str(), "http" | "https" | "ftp" | "ftps" | "content" | "file") {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or(authority);
        return format!("{scheme}://{host}/...");
    }
    uri.to_string()
}

// ---- the client-side and the implicit-mutable rules -----------------------------------------------------------------

/// `PendingIntent.isNewMutableDisallowedImplicitPendingIntent`.
pub fn is_new_mutable_disallowed_implicit(flags: i32, intent: &Intent, is_activity_result_type: bool) -> bool {
    if is_activity_result_type {
        // intrinsically tied to a target, so already explicit
        return false;
    }
    let no_create = flags & FLAG_NO_CREATE != 0;
    let mutable = flags & FLAG_MUTABLE != 0;
    let implicit = intent.component.is_none() && intent.package.is_none();
    let allow_unsafe = flags & FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT != 0;
    !no_create && mutable && implicit && !allow_unsafe
}

/// `PendingIntent.checkPendingIntent` (the rules the framework enforces in the app before calling the system):
/// both mutability flags is refused, and an app targeting S+ must choose one.
pub fn check_client_flag_rules(flags: i32, _intent: &Intent, target_sdk: i32, package: &str, _is_activity_result_type: bool) -> Result<(), PiError> {
    let immutable = flags & FLAG_IMMUTABLE != 0;
    let mutable = flags & FLAG_MUTABLE != 0;
    if immutable && mutable {
        return Err(iae("Cannot set both FLAG_IMMUTABLE and FLAG_MUTABLE for PendingIntent"));
    }
    // PENDING_INTENT_EXPLICIT_MUTABILITY_REQUIRED: @EnabledAfter(targetSdkVersion = R)
    if target_sdk > SDK_R && !immutable && !mutable {
        return Err(iae(format!(
            "{package}: Targeting S+ (version {SDK_S} and above) requires that one of FLAG_IMMUTABLE or FLAG_MUTABLE be specified when creating a PendingIntent.\nStrongly consider using FLAG_IMMUTABLE, only use FLAG_MUTABLE if some functionality depends on the PendingIntent being mutable, e.g. if it needs to be used with inline replies or bubbles."
        )));
    }
    Ok(())
}
