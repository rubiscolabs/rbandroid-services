//! The PendingIntent service as the implementation of the other services' seams:
//!
//! * `rbsvc-notify`'s [`PendingIntentSender`](rbsvc_notify::env::PendingIntentSender): the shell sends a notification's
//!   `contentIntent`/`deleteIntent`/actions/inline replies as the system;
//! * `rbsvc-pm`'s [`PendingIntentSender`](rbsvc_pm::traits::PendingIntentSender): the install/uninstall result goes to the
//!   `IntentSender` the app gave;
//! * `rbsvc-task`'s [`IntentSenderResolver`] (`startActivityIntentSender`) and an [`ActivityLauncher`] over `TaskService`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rbabi_intent::{Bundle, ClipData, ClipDescription, ClipItem, Intent, PendingIntent as WirePendingIntent};
use rbbinder::{FLAG_ONEWAY, Parcel, SpIBinder, Status};
use rbsvc_am::binder_key;
use rbsvc_notify::env::{SendReason, SendRequest as NotifySend};
use rbsvc_task::{IntentSenderResolver, TaskService};

use super::env::ActivityLauncher;
use super::pending::*;
use crate::core::pi::*;
use crate::core::*;

/// The `RemoteInput` extras of an inline reply: `RemoteInput.addResultsToIntent` (RemoteInput.java:446).
pub const RESULTS_CLIP_LABEL: &str = "android.remoteinput.results";
pub const EXTRA_RESULTS_DATA: &str = "android.remoteinput.resultsData";

/// The system as a sender (uid 1000, this process).
pub fn system_caller() -> CallerId {
    CallerId { pid: std::process::id() as i32, uid: SYSTEM_UID }
}

/// The fill-in intent of a notification inline reply: the results in a bundle inside the intent of a clip item.
pub fn reply_fill_in(results: &[(String, String)]) -> Intent {
    let mut inner = Intent::new();
    let mut b = Bundle::new();
    for (k, v) in results {
        b.put_char_sequence(k.clone(), v.clone());
    }
    inner.extras_mut().put_bundle(EXTRA_RESULTS_DATA, b);
    let mut fill = Intent::new();
    fill.clip_data = Some(ClipData::new(ClipDescription::new(Some(RESULTS_CLIP_LABEL), &["text/vnd.android.intent"]), vec![ClipItem { intent: Some(inner), ..Default::default() }]));
    fill
}

impl PendingIntentService {
    /// Sends a PendingIntent binder as `who` with a fill-in intent; a binder that is not one of ours gets `IIntentSender.send`.
    /// `Err` = canceled / refused (the `CanceledException` text).
    pub fn send_binder(&self, who: CallerId, target: &SpIBinder, fill_in: Option<Intent>, token: Option<&SpIBinder>) -> Result<(), String> {
        match self.record_of(target) {
            Some(id) => {
                let r = self.send(id, who, SendArgs { intent: fill_in, allowlist_token: token.cloned(), ..Default::default() }).map_err(|e| e.message().to_string())?;
                if r == START_CANCELED { Err("PendingIntent is canceled".to_string()) } else { Ok(()) }
            }
            None => {
                let mut d = Parcel::new();
                d.write_interface_token(INTENT_SENDER_DESCRIPTOR);
                d.write_i32(0);
                rbbinder::parcelable::write_typed_object(&mut d, fill_in.as_ref());
                d.write_string16(None);
                d.write_strong_binder(token);
                d.write_strong_binder(None);
                d.write_string16(None);
                d.write_i32(0);
                target.transact(INTENT_SENDER_SEND, &d, FLAG_ONEWAY).map(|_| ()).map_err(|s| format!("IIntentSender.send failed: {s}"))
            }
        }
    }

    /// `PackageManager.getLaunchIntentSenderForPackage`'s PendingIntent: starts `launch_intent` as `calling_package`
    /// (`INTENT_SENDER_ACTIVITY`, one shot, immutable).
    pub fn launch_intent_sender(&self, who: CallerId, calling_package: &str, launch_intent: Intent, user_id: i32) -> Result<Option<SpIBinder>, PiError> {
        self.get_intent_sender(
            who,
            GetArgs {
                kind: INTENT_SENDER_ACTIVITY,
                package: calling_package.to_string(),
                intents: Some(vec![launch_intent]),
                flags: FLAG_ONE_SHOT | FLAG_IMMUTABLE,
                user_id,
                ..Default::default()
            },
        )
    }
}

// ---- rbsvc-notify ---------------------------------------------------------------------------------------------------------

/// `rbsvc-notify`'s seam over the service. Every send is made by the system with a per-service allowlist token, which for
/// anything the user did (a click, an action, a reply, a full-screen launch) gets a short allowlist and background-start
/// privileges (`NotificationManagerService` allowlists the notification's PendingIntents for the user's interaction).
pub struct NotifySender {
    pub svc: PendingIntentService,
    token: SpIBinder,
}

/// `NotificationManagerService.NOTIFICATION_ALLOWLIST_DURATION`-like: how long the creator is allowlisted for a user action.
pub const NOTIFICATION_ALLOWLIST_MS: i64 = 10_000;

impl NotifySender {
    pub fn new(svc: PendingIntentService) -> NotifySender {
        NotifySender { svc, token: rbsvc_am::Token::new("android.app.Notification$AllowlistToken") }
    }
}

impl rbsvc_notify::env::PendingIntentSender for NotifySender {
    fn send(&self, pi: &WirePendingIntent, req: &NotifySend) -> Result<(), String> {
        let Some(target) = pi.binder.as_ref() else { return Err("null PendingIntent".into()) };
        let fill = if req.reply.is_empty() { None } else { Some(reply_fill_in(&req.reply)) };
        if let Some(id) = self.svc.record_of(target) {
            if req.reason != SendReason::Delete {
                self.svc.set_allowlist_duration(target, Some(&self.token), NOTIFICATION_ALLOWLIST_MS, TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_ALLOWED, 0, Some("NotificationManagerService"));
                self.svc.set_allow_bg_activity_starts(target, &self.token, FLAG_ACTIVITY_SENDER | FLAG_BROADCAST_SENDER | FLAG_SERVICE_SENDER);
            }
            let _ = id;
        }
        self.svc.send_binder(system_caller(), target, fill, Some(&self.token))
    }

    fn is_immutable(&self, pi: &WirePendingIntent) -> bool {
        pi.binder.as_ref().is_some_and(|b| self.svc.flags_of(b) & FLAG_IMMUTABLE != 0)
    }
}

// ---- rbsvc-pm -------------------------------------------------------------------------------------------------------------

/// `rbsvc-pm`'s seam: the status of an install/uninstall to the app's `IntentSender`, in process.
pub struct PmSender {
    pub svc: PendingIntentService,
}

impl rbsvc_pm::traits::PendingIntentSender for PmSender {
    fn send(&self, target: &SpIBinder, fill_in: &Intent) -> Result<(), Status> {
        self.svc.send_binder(system_caller(), target, Some(fill_in.clone()), None).map_err(Status::illegal_state)
    }
}

// ---- rbsvc-task -----------------------------------------------------------------------------------------------------------

/// Bridges `TaskService` and the PendingIntent service: `startActivityIntentSender` resolves the sender's record here, and
/// the service starts the activities of a PendingIntent through `TaskService` as the creator.
///
/// `TaskService` has no public "start as this uid" entry. Its `startActivityIntentSender` does exactly that for a resolved
/// `(intent, uid, package)`, so a start is made by registering the plan under a private token binder and calling
/// `start_activity_intent_sender(.., token, ..)`; the resolver answers the token with the registered plan. (A public
/// `TaskService::start_activity_as(caller, StartArgs)` would remove the detour: see `docs/svc/pi.md`.)
pub struct TaskBridge {
    pub task: TaskService,
    pi: OnceLock<PendingIntentService>,
    pending: Mutex<HashMap<u64, (Intent, i32, String)>>,
}

impl TaskBridge {
    /// The bridge, not yet connected to the PendingIntent service: pass it as the [`ActivityLauncher`] of
    /// `install`, then call [`TaskBridge::attach`] with the service `install` returned (the service needs the launcher, the
    /// resolver needs the service).
    pub fn new(task: TaskService) -> Arc<TaskBridge> {
        Arc::new(TaskBridge { task, pi: OnceLock::new(), pending: Mutex::new(HashMap::new()) })
    }

    /// Connects the PendingIntent service and installs the bridge as the task service's `IntentSenderResolver`.
    pub fn attach(self: &Arc<Self>, pi: PendingIntentService) {
        let _ = self.pi.set(pi);
        self.task.set_intent_sender_resolver(self.clone());
    }

    /// `new` + `attach`.
    pub fn install(task: TaskService, pi: PendingIntentService) -> Arc<TaskBridge> {
        let b = TaskBridge::new(task);
        b.attach(pi);
        b
    }

    fn start_one(&self, intent: &Intent, uid: i32, package: &str, resolved_type: Option<&str>, result_to: Option<&SpIBinder>, who: Option<&str>, request_code: i32, options: Option<&Bundle>) -> Result<i32, ()> {
        let token = rbsvc_am::Token::new("rbpi.PendingActivityStart");
        let key = binder_key(&token);
        self.pending.lock().unwrap().insert(key, (intent.clone(), uid, package.to_string()));
        let r = self.task.start_activity_intent_sender(None, Some(&token), None, resolved_type, result_to, who, request_code, 0, 0, options);
        self.pending.lock().unwrap().remove(&key);
        r.map_err(|_| ())
    }
}

impl ActivityLauncher for TaskBridge {
    fn start_activity(&self, a: &StartActivity, result_to: Option<&SpIBinder>) -> Result<i32, ()> {
        // the sender's options over the creator's (`SafeActivityOptions.setCallerOptions`)
        let merged = merge_options(a.creator_options.as_ref(), a.sender_options.as_ref());
        match &a.all_intents {
            Some(all) => {
                // `startActivitiesInPackage`: one after the other, the first in a new task (the flags are the creator's)
                let types = a.all_resolved_types.clone().unwrap_or_default();
                let mut last = Ok(0);
                for (i, intent) in all.iter().enumerate() {
                    let last_one = i + 1 == all.len();
                    let rt = types.get(i).cloned().flatten();
                    last = self.start_one(intent, a.creator_uid, &a.package, rt.as_deref(), if i == 0 { result_to } else { None }, None, -1, if last_one { merged.as_ref() } else { None });
                    if last.is_err() {
                        break;
                    }
                }
                last
            }
            None => self.start_one(&a.intent, a.creator_uid, &a.package, a.resolved_type.as_deref(), result_to, a.result_who.as_deref(), a.request_code, merged.as_ref()),
        }
    }

    fn activity_state(&self, token: &SpIBinder) -> ActivityState {
        if self.task.activity_for_binder(token).is_some() { ActivityState::Alive } else { ActivityState::Missing }
    }
}

/// The sender's options over the creator's.
pub fn merge_options(creator: Option<&Bundle>, sender: Option<&Bundle>) -> Option<Bundle> {
    match (creator, sender) {
        (None, None) => None,
        (Some(c), None) => Some(c.clone()),
        (None, Some(s)) => Some(s.clone()),
        (Some(c), Some(s)) => {
            let mut m = c.clone();
            m.put_all(s);
            Some(m)
        }
    }
}

impl IntentSenderResolver for TaskBridge {
    fn resolve(&self, target: &SpIBinder, fill_in: Option<&Intent>, resolved_type: Option<&str>, flags_mask: i32, flags_values: i32) -> Option<(Intent, i32, String)> {
        // a plan registered by `start_one`
        if let Some(p) = self.pending.lock().unwrap().get(&binder_key(target)).cloned() {
            return Some(p);
        }
        // a real PendingIntent of an app: `PendingIntentRecord.sendInner(0, fillIn, resolvedType, ...)`
        let pi = self.pi.get()?;
        let id = pi.record_of(target)?;
        let a = SendArgs { intent: fill_in.cloned(), resolved_type: resolved_type.map(String::from), flags_mask, flags_values, ..Default::default() };
        let plan = pi.plan_send(id, CallerId::binder(), &a).ok()?;
        match plan.action {
            Some(Action::StartActivity(s)) if !plan.canceled => Some((s.intent.clone(), s.creator_uid, s.package.clone())),
            _ => None,
        }
    }
}
