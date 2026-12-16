//! The PendingIntent service: the controller behind a lock, one `IIntentSender` binder object per record, the execution of
//! a send's plan, and the operations the `IActivityManager` methods, the notification service, the package installer and the
//! shell need.
//!
//! **Identity.** Android compares two `PendingIntent`s by the binder identity of their `IIntentSender` (`PendingIntent.equals`
//! is `mTarget.asBinder().equals(...)`). Here every record has exactly one [`RecordBinder`] object, created when the record is
//! created and kept alive by whoever holds a reference to it (the binder driver for remote holders, an `Arc` for local ones);
//! two processes holding the same PendingIntent hold the same node. The controller maps keys to records, the service maps
//! records to their (weakly held) binder objects and binder identities back to records.
//!
//! **Lifetime.** When the last reference to a record's binder is dropped, `RecordBinder::drop` queues the record for
//! release; the next operation applies it (`PendingIntentController::release`), as Java's `finalize`/`completeFinalize` does.
//! Nothing is tied to the creator's process.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rbabi_am::{perform_receive, ReceiverCall};
use rbabi_intent::{BinderRef, Bundle, Intent};
use rbbinder::parcelable::read_typed_object;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, SpIBinder, StatusT};
use rbsvc_am::binder_key;

use crate::core::creator::{apply_to_clip_data, plan_creator_tokens, CreatorTokens, TokenId};
use crate::core::pi::*;
use crate::core::*;
use super::env::{PiEnv, WorldAdapter};

/// `IIntentSender`'s descriptor and its one transaction.
pub const INTENT_SENDER_DESCRIPTOR: &str = "android.content.IIntentSender";
pub const INTENT_SENDER_SEND: u32 = rbbinder::FIRST_CALL_TRANSACTION;
/// `com.android.internal.os.IResultReceiver` (cancel listeners): `oneway void send(int resultCode, in Bundle resultData)`.
pub const RESULT_RECEIVER_DESCRIPTOR: &str = "com.android.internal.os.IResultReceiver";
pub const RESULT_RECEIVER_SEND: u32 = rbbinder::FIRST_CALL_TRANSACTION;
/// `Activity.RESULT_CANCELED`.
pub const RESULT_CANCELED: i32 = 0;

/// Who is calling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerId {
    pub pid: i32,
    pub uid: i32,
}

impl CallerId {
    /// The binder caller of this thread.
    pub fn binder() -> CallerId {
        CallerId { pid: rbbinder::calling_pid(), uid: rbbinder::calling_uid() as i32 }
    }
}

/// `getIntentSenderWithFeature` arguments (after decoding).
#[derive(Clone, Debug, Default)]
pub struct GetArgs {
    pub kind: i32,
    pub package: String,
    pub feature: Option<String>,
    /// The activity token binder (ACTIVITY_RESULT) or null.
    pub token: Option<SpIBinder>,
    pub result_who: Option<String>,
    pub request_code: i32,
    pub intents: Option<Vec<Intent>>,
    pub resolved_types: Option<Vec<Option<String>>>,
    pub flags: i32,
    pub options: Option<Bundle>,
    pub user_id: i32,
    pub intents_have_fds: bool,
    pub options_have_fds: bool,
}

/// `sendIntentSender` / `IIntentSender.send` arguments (after decoding).
#[derive(Clone, Default)]
pub struct SendArgs {
    pub caller_thread: Option<SpIBinder>,
    pub code: i32,
    pub intent: Option<Intent>,
    pub resolved_type: Option<String>,
    pub allowlist_token: Option<SpIBinder>,
    pub finished_receiver: Option<SpIBinder>,
    pub required_permission: Option<String>,
    pub options: Option<Bundle>,
    /// Deprecated `sendInner`: result target of an activity start.
    pub result_to: Option<SpIBinder>,
    pub result_who: Option<String>,
    pub activity_request_code: i32,
    pub flags_mask: i32,
    pub flags_values: i32,
}

/// What `getInfoForIntentSender` answers.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingIntentInfo {
    pub creator_package: Option<String>,
    pub creator_uid: i32,
    pub immutable: bool,
    pub kind: i32,
}

/// The `IIntentSender` object of one record.
pub struct RecordBinder {
    id: PiId,
    inner: Weak<Inner>,
}

impl RecordBinder {
    pub fn id(&self) -> PiId {
        self.id
    }
}

impl Drop for RecordBinder {
    fn drop(&mut self) {
        if let Some(i) = self.inner.upgrade() {
            // never takes the controller lock: applied by the next operation
            if let Ok(mut g) = i.graveyard.lock() {
                g.push(self.id);
            }
        }
    }
}

impl Remotable for RecordBinder {
    fn descriptor(&self) -> String {
        INTENT_SENDER_DESCRIPTOR.to_string()
    }

    /// `IIntentSender.send(code, intent, resolvedType, whitelistToken, finishedReceiver, requiredPermission, options)`,
    /// `oneway`: every argument but `code` may be null (a `PendingIntent.send()` with no intent sends null).
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if code != INTENT_SENDER_SEND {
            return rbbinder::status::UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(INTENT_SENDER_DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let args = (|| -> rbbinder::PResult<SendArgs> {
            let code = data.read_i32()?;
            let intent = read_typed_object::<Intent>(data)?;
            let resolved_type = data.read_string16()?;
            let allowlist_token = data.read_strong_binder()?;
            let finished_receiver = data.read_strong_binder()?;
            let required_permission = data.read_string16()?;
            let options = read_typed_object::<Bundle>(data)?;
            Ok(SendArgs { code, intent, resolved_type, allowlist_token, finished_receiver, required_permission, options, ..Default::default() })
        })();
        let args = match args {
            Ok(a) => a,
            Err(s) => return s,
        };
        if let Some(i) = self.inner.upgrade() {
            let who = CallerId::binder();
            // oneway: the result and any exception are the sender's loss, as in Java where the stub swallows them
            let _ = PendingIntentService { inner: i }.send(self.id, who, args);
        }
        if !oneway {
            reply.write_no_exception();
        }
        rbbinder::status::OK
    }
}

/// What the live binder objects need to be found again.
#[derive(Default)]
struct Live {
    by_id: HashMap<PiId, Weak<RecordBinder>>,
    by_key: HashMap<u64, PiId>,
    /// The `IResultReceiver`s registered as cancel listeners, by binder identity.
    listeners: HashMap<u64, SpIBinder>,
    /// The activity token binder of each ACTIVITY_RESULT record (`Key.activity`).
    activities: HashMap<PiId, SpIBinder>,
}

#[derive(Default)]
struct CreatorState {
    tokens: CreatorTokens,
    binders: HashMap<TokenId, SpIBinder>,
    by_key: HashMap<u64, TokenId>,
}

pub(crate) struct Inner {
    ctl: Mutex<PendingIntentController>,
    live: Mutex<Live>,
    graveyard: Mutex<Vec<PiId>>,
    env: Arc<dyn PiEnv>,
    creator: Mutex<CreatorState>,
    unattached: AtomicU64,
    me: Weak<Inner>,
}

/// The PendingIntent service. Cheap to clone.
#[derive(Clone)]
pub struct PendingIntentService {
    pub(crate) inner: Arc<Inner>,
}

impl PendingIntentService {
    pub fn new(env: Arc<dyn PiEnv>) -> PendingIntentService {
        PendingIntentService::with_config(env, Config::default())
    }

    pub fn with_config(env: Arc<dyn PiEnv>, cfg: Config) -> PendingIntentService {
        let inner = Arc::new_cyclic(|me| Inner {
            ctl: Mutex::new(PendingIntentController::new(cfg)),
            live: Mutex::new(Live::default()),
            graveyard: Mutex::new(Vec::new()),
            env,
            creator: Mutex::new(CreatorState::default()),
            unattached: AtomicU64::new(0),
            me: me.clone(),
        });
        PendingIntentService { inner }
    }

    pub fn env(&self) -> &Arc<dyn PiEnv> {
        &self.inner.env
    }

    /// The controller, with pending releases applied. Do not call out while holding it.
    fn ctl(&self) -> MutexGuard<'_, PendingIntentController> {
        let mut c = self.inner.ctl.lock().unwrap();
        let dead: Vec<PiId> = std::mem::take(&mut *self.inner.graveyard.lock().unwrap());
        if !dead.is_empty() {
            let mut live = self.inner.live.lock().unwrap();
            for id in dead {
                // a fresh binder object may have been made for the id since: only forget what is really gone
                if live.by_id.get(&id).is_some_and(|w| w.strong_count() == 0) {
                    live.by_id.remove(&id);
                    live.by_key.retain(|_, v| *v != id);
                    live.activities.remove(&id);
                    c.release(id);
                }
            }
        }
        c
    }

    fn world<'a>(&'a self, activity: Option<(ActivityToken, ActivityState)>) -> WorldAdapter<'a> {
        WorldAdapter { env: self.inner.env.as_ref(), activity }
    }

    // ---- identity ----

    /// The record a binder is the `IIntentSender` of (one of ours), if any.
    pub fn record_of(&self, target: &SpIBinder) -> Option<PiId> {
        self.inner.live.lock().unwrap().by_key.get(&binder_key(target)).copied()
    }

    /// The binder of a record (creating the object when it was dropped but the record is still known).
    fn binder_of(&self, id: PiId) -> SpIBinder {
        let mut live = self.inner.live.lock().unwrap();
        if let Some(b) = live.by_id.get(&id).and_then(|w| w.upgrade()) {
            return SpIBinder::Local(b);
        }
        let arc = Arc::new(RecordBinder { id, inner: self.inner.me.clone() });
        let sp = SpIBinder::Local(arc.clone());
        live.by_key.insert(binder_key(&sp), id);
        live.by_id.insert(id, Arc::downgrade(&arc));
        sp
    }

    /// The `IIntentSender` binder of a record (an existing object, or a new one if it was dropped meanwhile).
    pub fn binder(&self, id: PiId) -> SpIBinder {
        self.binder_of(id)
    }

    // ---- creation ----

    /// `IActivityManager.getIntentSender(WithFeature)` as the binder caller. `Ok(None)` = null (`FLAG_NO_CREATE` with no
    /// match, or a result for an activity that is gone).
    pub fn get_intent_sender(&self, who: CallerId, a: GetArgs) -> Result<Option<SpIBinder>, PiError> {
        if is_isolated(who.uid) {
            return Err(PiError::Security("Isolated process not allowed to call getIntentSender".into()));
        }
        self.get_intent_sender_as_app(who, a, who.uid)
    }

    /// `getIntentSenderWithFeatureAsApp`: the PendingIntent is created as `owning_uid` (the system synthesizes PendingIntents
    /// on an app's behalf this way).
    pub fn get_intent_sender_as_app(&self, who: CallerId, a: GetArgs, owning_uid: i32) -> Result<Option<SpIBinder>, PiError> {
        let orig_user = a.user_id;
        let mut user = self.inner.env.handle_incoming_user(who.pid, owning_uid, a.user_id, a.kind == INTENT_SENDER_BROADCAST, "getIntentSender")?;
        if orig_user == USER_CURRENT {
            // We don't want to evaluate this until the pending intent is actually executed.
            user = USER_CURRENT;
        }
        let activity = a.token.as_ref().map(|t| (binder_key(t), self.inner.env.activity_state(t)));
        let req = GetRequest {
            kind: a.kind,
            package: a.package,
            feature: a.feature,
            owner_uid: owning_uid,
            calling_pid: who.pid,
            user_id: user,
            activity: if a.kind == INTENT_SENDER_ACTIVITY_RESULT { activity.map(|(k, _)| k) } else { None },
            who: a.result_who,
            request_code: a.request_code,
            intents: a.intents,
            resolved_types: a.resolved_types,
            flags: a.flags,
            options: a.options,
            intents_have_fds: a.intents_have_fds,
            options_have_fds: a.options_have_fds,
        };
        let (res, effects) = {
            let mut c = self.ctl();
            let w = self.world(activity);
            let r = c.get_intent_sender(&w, req)?;
            (r.id.map(|id| (id, r.created)), r.effects)
        };
        self.run_effects(effects);
        let Some((id, created)) = res else { return Ok(None) };
        if created && a.kind == INTENT_SENDER_ACTIVITY_RESULT {
            if let Some(t) = a.token {
                self.inner.live.lock().unwrap().activities.insert(id, t);
            }
        }
        Ok(Some(self.binder_of(id)))
    }

    // ---- cancel / listeners ----

    /// `IActivityManager.cancelIntentSender`.
    pub fn cancel_intent_sender(&self, who: CallerId, target: &SpIBinder) -> Result<(), PiError> {
        let Some(id) = self.record_of(target) else { return Ok(()) };
        let effects = {
            let mut c = self.ctl();
            c.cancel_intent_sender(&self.world(None), id, who.pid, who.uid)?
        };
        self.run_effects(effects);
        Ok(())
    }

    /// `registerIntentSenderCancelListenerEx`: `false` when the PendingIntent is already canceled.
    pub fn register_cancel_listener(&self, target: &SpIBinder, receiver: &SpIBinder) -> bool {
        let Some(id) = self.record_of(target) else { return true };
        let key = binder_key(receiver);
        let ok = self.ctl().register_cancel_listener(id, key);
        if ok {
            self.inner.live.lock().unwrap().listeners.insert(key, receiver.clone());
        }
        ok
    }

    pub fn unregister_cancel_listener(&self, target: &SpIBinder, receiver: &SpIBinder) {
        let Some(id) = self.record_of(target) else { return };
        let key = binder_key(receiver);
        self.ctl().unregister_cancel_listener(id, key);
    }

    // ---- the small queries ----

    pub fn info_for(&self, target: &SpIBinder) -> PendingIntentInfo {
        let c = self.ctl();
        match self.record_of(target).and_then(|id| c.info(id)) {
            Some(i) => PendingIntentInfo { creator_package: Some(i.package), creator_uid: i.uid, immutable: i.flags & FLAG_IMMUTABLE != 0, kind: i.kind },
            None => PendingIntentInfo { creator_package: None, creator_uid: INVALID_UID, immutable: false, kind: INTENT_SENDER_UNKNOWN },
        }
    }

    pub fn is_targeted_to_package(&self, target: &SpIBinder) -> bool {
        self.record_of(target).is_some_and(|id| self.ctl().is_targeted_to_package(id))
    }

    pub fn is_activity(&self, target: &SpIBinder) -> bool {
        self.record_of(target).is_some_and(|id| self.ctl().is_activity(id))
    }

    /// `getIntentForIntentSender` (the caller must hold `GET_INTENT_SENDER_INTENT`: checked by the wire layer).
    pub fn intent_for(&self, target: &SpIBinder) -> Option<Intent> {
        self.record_of(target).and_then(|id| self.ctl().intent_for(id))
    }

    pub fn tag_for(&self, target: &SpIBinder, prefix: Option<&str>) -> Option<String> {
        self.record_of(target).and_then(|id| self.ctl().tag_for(id, prefix))
    }

    /// `ActivityManagerInternal.getPendingIntentFlags`.
    pub fn flags_of(&self, target: &SpIBinder) -> i32 {
        self.record_of(target).and_then(|id| self.ctl().flags(id)).unwrap_or(0)
    }

    /// `setPendingIntentAllowlistDuration`.
    pub fn set_allowlist_duration(&self, target: &SpIBinder, token: Option<&SpIBinder>, duration: i64, kind: i32, reason_code: i32, reason: Option<&str>) {
        if let Some(id) = self.record_of(target) {
            self.ctl().set_allowlist_duration(id, token.map(binder_key), duration, kind, reason_code, reason.map(String::from));
        }
    }

    /// `setPendingIntentAllowBgActivityStarts`.
    pub fn set_allow_bg_activity_starts(&self, target: &SpIBinder, token: &SpIBinder, flags: i32) {
        if let Some(id) = self.record_of(target) {
            self.ctl().set_allow_bg_activity_starts(id, binder_key(token), flags);
        }
    }

    pub fn clear_allow_bg_activity_starts(&self, target: &SpIBinder, token: &SpIBinder) {
        if let Some(id) = self.record_of(target) {
            self.ctl().clear_allow_bg_activity_starts(id, binder_key(token));
        }
    }

    /// Per-uid count of live PendingIntents (`mIntentsPerUid`).
    pub fn count_for_uid(&self, uid: i32) -> usize {
        self.ctl().count_for_uid(uid)
    }

    /// Runs `f` on the controller (tests, dump).
    pub fn with_controller<R>(&self, f: impl FnOnce(&mut PendingIntentController) -> R) -> R {
        f(&mut self.ctl())
    }

    // ---- package / user / activity lifecycle ----

    /// `forceStopPackage` finished: the package's PendingIntents are canceled (`stay_stopped` is ON in the image).
    pub fn package_force_stopped(&self, package: &str, user_id: i32) {
        let Some(uid) = self.inner.env.package_uid(package, user_id.max(0)) else { return };
        let (_, e) = self.ctl().remove_for_package(Some(package), user_id, app_id(uid), true, CANCEL_REASON_OWNER_FORCE_STOPPED);
        self.run_effects(e);
    }

    /// The package was uninstalled.
    pub fn package_uninstalled(&self, package: &str, uid: i32, user_id: i32) {
        let (_, e) = self.ctl().remove_for_package(Some(package), user_id, app_id(uid), true, CANCEL_REASON_OWNER_UNINSTALLED);
        self.run_effects(e);
    }

    /// `forceStopPackage(null, userId)` of a stopping user.
    pub fn user_stopped(&self, user_id: i32) {
        let (_, e) = self.ctl().remove_for_package(None, user_id, 0, true, CANCEL_REASON_USER_STOPPED);
        self.run_effects(e);
    }

    /// The hosting activity of `createPendingResult` is finishing.
    pub fn activity_finished(&self, token: &SpIBinder) {
        let e = self.ctl().activity_finished(binder_key(token));
        self.run_effects(e);
    }

    // ---- send ----

    /// The first half of `sendInner`: the controller's plan for this send (one-shot cancel, option checks, merged intent),
    /// with its bookkeeping effects already run. The primary action is not executed.
    pub fn plan_send(&self, id: PiId, who: CallerId, a: &SendArgs) -> Result<SendPlan, PiError> {
        let req = SendRequest {
            id: Some(id),
            calling_uid: who.uid,
            calling_pid: who.pid,
            caller_thread: a.caller_thread.as_ref().map(binder_key),
            code: a.code,
            intent: a.intent.clone(),
            resolved_type: a.resolved_type.clone(),
            allowlist_token: a.allowlist_token.as_ref().map(binder_key),
            finished_receiver: a.finished_receiver.as_ref().map(binder_key),
            required_permission: a.required_permission.clone(),
            options: a.options.clone(),
            result_to: a.result_to.as_ref().map(binder_key),
            result_who: a.result_who.clone(),
            activity_request_code: a.activity_request_code,
            flags_mask: a.flags_mask,
            flags_values: a.flags_values,
        };
        let plan = {
            let mut c = self.ctl();
            c.send(&self.world(None), req)?
        };
        self.run_effects(plan.effects.clone());
        Ok(plan)
    }

    /// `PendingIntentRecord.sendInner` + the execution of its plan. Returns what `sendIntentSender` returns.
    pub fn send(&self, id: PiId, who: CallerId, a: SendArgs) -> Result<i32, PiError> {
        let plan = self.plan_send(id, who, &a)?;
        if plan.canceled {
            return Ok(START_CANCELED);
        }
        // `Binder.clearCallingIdentity()`: from here on we act as the system
        let _ci = rbbinder::clear_calling_identity();
        if let Some(t) = &plan.temp_allowlist {
            self.inner.env.temp_allowlist(t);
        }
        let primary = match &plan.action {
            None => Primary::Activity(Ok(START_SUCCESS)),
            Some(Action::StartActivity(s)) => Primary::Activity(self.inner.env.start_activity(s, a.result_to.as_ref())),
            Some(Action::SendActivityResult { activity: _, who: w, request_code, code, intent }) => {
                let token = self.inner.live.lock().unwrap().activities.get(&id).cloned();
                if let Some(t) = token {
                    self.inner.env.send_activity_result(&t, w.as_deref(), *request_code, *code, intent);
                }
                Primary::ActivityResult
            }
            Some(Action::Broadcast(b)) => Primary::Broadcast(self.inner.env.broadcast(b, a.caller_thread.as_ref(), a.finished_receiver.as_ref())),
            Some(Action::StartService(s)) => Primary::Service(self.inner.env.start_service(s)),
        };
        rbbinder::restore_calling_identity(_ci);
        let done = plan.complete(primary);
        if let (Some(cb), Some(rcv)) = (done.finished, a.finished_receiver.as_ref()) {
            self.call_finished_receiver(rcv, &cb);
        }
        Ok(done.result)
    }

    /// `finishedReceiver.performReceive(new Intent(finalIntent), 0, null, null, false, false, key.userId)`.
    fn call_finished_receiver(&self, receiver: &SpIBinder, cb: &FinishedCallback) {
        let call = ReceiverCall {
            intent: cb.intent.clone(),
            result_code: 0,
            data: None,
            extras: None,
            ordered: false,
            sticky: false,
            assume_delivered: false,
            sending_user: cb.user_id,
            process_state: 0,
            sent_from_uid: -1,
            sent_from_package: None,
        };
        let _ = receiver.transact(rbabi_am::PERFORM_RECEIVE, &perform_receive(&call), FLAG_ONEWAY);
    }

    /// `ActivityManagerService.sendIntentSender(caller, target, ...)`: a PendingIntent of ours is sent with creator tokens
    /// added to the fill-in intent; any other `IIntentSender` just gets `send` and the completion callback.
    pub fn send_intent_sender(&self, who: CallerId, target: &SpIBinder, mut a: SendArgs) -> Result<i32, PiError> {
        if let Some(id) = self.record_of(target) {
            let package = self.ctl().info(id).map(|i| i.package);
            if let (Some(intent), Some(pkg)) = (a.intent.as_mut(), package) {
                self.add_creator_token(intent, &pkg, who.uid);
            }
            return self.send(id, who, a);
        }
        // someone else's IIntentSender (a custom one, or the activity manager's of another instance)
        let mut intent = a.intent.take().unwrap_or_else(|| Intent::with_action("android.intent.action.MAIN"));
        let pkg = self.inner.env.name_for_uid(who.uid).unwrap_or_default();
        self.add_creator_token(&mut intent, &pkg, who.uid);
        let mut d = Parcel::new();
        d.write_interface_token(INTENT_SENDER_DESCRIPTOR);
        d.write_i32(a.code);
        rbbinder::parcelable::write_typed_object(&mut d, Some(&intent));
        d.write_string16(a.resolved_type.as_deref());
        d.write_strong_binder(None);
        d.write_strong_binder(None);
        d.write_string16(a.required_permission.as_deref());
        rbbinder::parcelable::write_typed_object(&mut d, a.options.as_ref());
        let _ = target.transact(INTENT_SENDER_SEND, &d, FLAG_ONEWAY);
        // Platform code can rely on getting a result back when the send is done, but if this intent sender is from outside of
        // the system we can't rely on it doing that: report the finish immediately.
        if let Some(rcv) = a.finished_receiver.as_ref() {
            let cb = FinishedCallback { receiver: binder_key(rcv), intent, user_id: user_id_of(who.uid) };
            self.call_finished_receiver(rcv, &cb);
        }
        Ok(0)
    }

    // ---- creator tokens ----

    /// `ActivityManagerService.addCreatorToken(intent, creatorPackage)` for a call by `calling_uid`. Tokens can only be
    /// attached to intents inside ClipData (see `core::creator`); the others are counted by [`Self::unattached_tokens`].
    pub fn add_creator_token(&self, intent: &mut Intent, creator_package: &str, calling_uid: i32) {
        if intent.creator_token_info.is_none() && intent.clip_data.is_none() {
            return;
        }
        let mut st = self.inner.creator.lock().unwrap();
        let st = &mut *st;
        let by_key = st.by_key.clone();
        let existing = move |ni: &Intent| -> Option<TokenId> {
            let b = ni.creator_token_info.as_ref()?.creator_token.as_ref()?;
            by_key.get(&binder_key(&b.0)).copied()
        };
        let plan = plan_creator_tokens(&mut st.tokens, intent, Some(creator_package), calling_uid, &existing);
        let unattached = plan.attachments.iter().filter(|a| a.in_extras).count();
        self.inner.unattached.fetch_add(unattached as u64, Ordering::Relaxed);
        if let Some(clip) = intent.clip_data.as_mut() {
            let CreatorState { binders, by_key, .. } = st;
            apply_to_clip_data(clip, &plan, |a, nested| {
                let b = binders.entry(a.token).or_insert_with(|| rbsvc_am::Token::new("com.android.server.am.ActivityManagerService$IntentCreatorToken"));
                by_key.insert(binder_key(b), a.token);
                nested.creator_token_info.get_or_insert_with(Default::default).creator_token = Some(BinderRef(b.clone()));
            });
        }
    }

    /// Creator tokens that were planned for intents inside extras and could not be attached.
    pub fn unattached_tokens(&self) -> u64 {
        self.inner.unattached.load(Ordering::Relaxed)
    }

    /// `refreshIntentCreatorToken(intent)`: a token for the intent as it is now, with the same creator; null if the intent
    /// carries no token of ours.
    pub fn refresh_creator_token(&self, intent: &Intent) -> Option<SpIBinder> {
        let b = intent.creator_token_info.as_ref()?.creator_token.as_ref()?;
        let mut st = self.inner.creator.lock().unwrap();
        let id = *st.by_key.get(&binder_key(&b.0))?;
        let new = st.tokens.refresh(id, intent)?;
        let binder = st.binders.entry(new).or_insert_with(|| rbsvc_am::Token::new("com.android.server.am.ActivityManagerService$IntentCreatorToken")).clone();
        st.by_key.insert(binder_key(&binder), new);
        Some(binder)
    }

    /// The creator `(uid, package)` a token binder stands for.
    pub fn creator_of_token(&self, token: &SpIBinder) -> Option<(i32, Option<String>)> {
        let st = self.inner.creator.lock().unwrap();
        st.tokens.creator_of(*st.by_key.get(&binder_key(token))?)
    }

    // ---- effects ----

    fn run_effects(&self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::NotifyCancelled { id: _, listeners } => {
                    let targets: Vec<SpIBinder> = {
                        let live = self.inner.live.lock().unwrap();
                        listeners.iter().filter_map(|k| live.listeners.get(k).cloned()).collect()
                    };
                    for l in targets {
                        // IResultReceiver.send(RESULT_CANCELED, null) (oneway); "process is no longer running... whatever"
                        let mut d = Parcel::new();
                        d.write_interface_token(RESULT_RECEIVER_DESCRIPTOR);
                        d.write_i32(RESULT_CANCELED);
                        d.write_i32(0);
                        let _ = l.transact(RESULT_RECEIVER_SEND, &d, FLAG_ONEWAY);
                    }
                    let mut live = self.inner.live.lock().unwrap();
                    for k in listeners {
                        live.listeners.remove(&k);
                    }
                }
                Effect::AlarmsRemove { id } => {
                    let reason = self.inner.ctl.lock().ok().and_then(|c| c.info(id)).map_or(CANCEL_REASON_NULL, |i| i.cancel_reason);
                    self.inner.env.pending_intent_canceled(id, reason);
                }
                Effect::ClearPendingResult { activity: _, id } => {
                    self.inner.live.lock().unwrap().activities.remove(&id);
                }
                Effect::TooManyPendingIntents { uid, recent } => self.inner.env.too_many_pending_intents(uid, &recent),
            }
        }
    }
}
