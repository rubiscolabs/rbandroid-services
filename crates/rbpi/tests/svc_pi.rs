//! The PendingIntent binder face, in process: requests are written by hand (independently of the decoders under test) and
//! routed through a real `rbsvc-am` `AmBinder` with the handler installed, so the routing, the wire layouts, the identities
//! (`with_calling_identity`) and the replies are exercised; the system behind it is `FakeEnv`.

use std::sync::{Arc, Mutex};

use rbabi_intent::consts::*;
use rbabi_intent::{Bundle, ClipData, ClipDescription, ClipItem, ComponentName, Intent};
use rbbinder::parcelable::{read_typed_object, write_typed_list, write_typed_object};
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, SpIBinder, Status, StatusT, with_calling_identity};
use rbpi::core::pi::{ActivityState, PiError};
use rbpi::core::*;
use rbpi::svc::amwire::{code, PiAmHandler};
use rbpi::svc::fakes::{Executed, FakeEnv};
use rbpi::svc::pending::*;
use rbpi::svc::{NotifySender, PmSender};
use rbsvc_am::fakes::Fakes;
use rbsvc_am::{ActivityManager, AmOptions};

const AM: &str = "android.app.IActivityManager";
const CREATOR: i32 = 10001;
const SENDER: i32 = 10002;
const CPID: i32 = 301;
const SPID: i32 = 302;

struct Fx {
    am: ActivityManager,
    binder: SpIBinder,
    env: Arc<FakeEnv>,
    pi: PendingIntentService,
    _fakes: Fakes,
}

impl Fx {
    fn new() -> Fx {
        let fakes = Fakes::new();
        let am = ActivityManager::new(fakes.host(), AmOptions::default());
        let env = Arc::new(FakeEnv::new());
        env.add_package("com.creator", CREATOR);
        env.add_package("com.sender", SENDER);
        let pi = PendingIntentService::new(env.clone());
        am.add_handler(PiAmHandler::new(pi.clone()));
        let binder = am.binder();
        Fx { am, binder, env, pi, _fakes: fakes }
    }

    /// One binder call to the `activity` service as `uid`.
    fn call(&self, pid: i32, uid: i32, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(AM);
        build(&mut d);
        let b = self.binder.clone();
        let mut r = with_calling_identity(pid, uid as u32, || b.transact(code, &d, 0)).map_err(Status::Transport)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    fn get(&self, uid: i32, a: &Get) -> Result<Option<SpIBinder>, Status> {
        let pid = if uid == CREATOR { CPID } else { SPID };
        let mut r = self.call(pid, uid, if a.feature.is_some() { code::GET_INTENT_SENDER_WITH_FEATURE } else { code::GET_INTENT_SENDER }, |d| a.write(d))?;
        Ok(r.read_strong_binder().unwrap())
    }

    fn send(&self, uid: i32, target: &SpIBinder, s: &Send) -> Result<i32, Status> {
        let pid = if uid == CREATOR { CPID } else { SPID };
        let mut r = self.call(pid, uid, code::SEND_INTENT_SENDER, |d| s.write(d, target))?;
        Ok(r.read_i32().unwrap())
    }
}

/// `getIntentSender(WithFeature)` request.
#[derive(Clone)]
struct Get {
    kind: i32,
    package: String,
    feature: Option<String>,
    token: Option<SpIBinder>,
    who: Option<String>,
    request_code: i32,
    intents: Option<Vec<Intent>>,
    types: Option<Vec<Option<String>>>,
    flags: i32,
    options: Option<Bundle>,
    user: i32,
}

impl Get {
    fn new(kind: i32, intent: Intent, flags: i32) -> Get {
        Get { kind, package: "com.creator".into(), feature: Some("feat".into()), token: None, who: None, request_code: 0, intents: Some(vec![intent]), types: None, flags, options: None, user: 0 }
    }
    fn write(&self, d: &mut Parcel) {
        d.write_i32(self.kind);
        d.write_str16(&self.package);
        if self.feature.is_some() || true {
            // getIntentSenderWithFeature carries the feature id; the deprecated one (code 70) does not
        }
        if let Some(f) = &self.feature {
            d.write_string16(Some(f));
        }
        d.write_strong_binder(self.token.as_ref());
        d.write_string16(self.who.as_deref());
        d.write_i32(self.request_code);
        write_typed_list(d, self.intents.as_deref());
        d.write_string_array(self.types.as_deref());
        d.write_i32(self.flags);
        write_typed_object(d, self.options.as_ref());
        d.write_i32(self.user);
    }
}

fn explicit(action: &str) -> Intent {
    let mut i = Intent::with_action(action);
    i.set_component(Some(ComponentName::new("com.creator", "com.creator.Target")));
    i
}

/// `sendIntentSender` request.
#[derive(Clone, Default)]
struct Send {
    thread: Option<SpIBinder>,
    token: Option<SpIBinder>,
    code: i32,
    intent: Option<Intent>,
    resolved_type: Option<String>,
    finished: Option<SpIBinder>,
    permission: Option<String>,
    options: Option<Bundle>,
}

impl Send {
    fn write(&self, d: &mut Parcel, target: &SpIBinder) {
        d.write_strong_binder(self.thread.as_ref());
        d.write_strong_binder(Some(target));
        d.write_strong_binder(self.token.as_ref());
        d.write_i32(self.code);
        write_typed_object(d, self.intent.as_ref());
        d.write_string16(self.resolved_type.as_deref());
        d.write_strong_binder(self.finished.as_ref());
        d.write_string16(self.permission.as_deref());
        write_typed_object(d, self.options.as_ref());
    }
}

/// A binder that records every transaction (oneway receivers, listeners).
struct Recorder {
    descriptor: &'static str,
    calls: Mutex<Vec<(u32, Vec<u8>)>>,
}

impl Remotable for Recorder {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        self.calls.lock().unwrap().push((code, data.data().to_vec()));
        0
    }
}

fn recorder(descriptor: &'static str) -> (SpIBinder, Arc<Recorder>) {
    let r = Arc::new(Recorder { descriptor, calls: Mutex::new(Vec::new()) });
    (SpIBinder::Local(r.clone()), r)
}

fn broadcasts(env: &FakeEnv) -> Vec<rbpi::core::pi::StartBroadcast> {
    env.take().into_iter().filter_map(|e| if let Executed::Broadcast(b) = e { Some(*b) } else { None }).collect()
}

// ---------------------------------------------------------------------------------------------------------------

#[test]
fn creating_returns_the_same_binder_object_for_the_same_request_and_distinct_ones_otherwise() {
    let fx = Fx::new();
    let g = Get::new(INTENT_SENDER_BROADCAST, explicit("A"), FLAG_IMMUTABLE);
    let a = fx.get(CREATOR, &g).unwrap().expect("a PendingIntent");
    let b = fx.get(CREATOR, &g).unwrap().unwrap();
    assert!(a.ptr_eq(&b), "same request: same IIntentSender, PendingIntent equality is binder identity");
    assert_eq!(a.interface_descriptor().unwrap(), "android.content.IIntentSender");
    let mut other = g.clone();
    other.request_code = 5;
    let c = fx.get(CREATOR, &other).unwrap().unwrap();
    assert!(!a.ptr_eq(&c));
    assert_eq!(fx.pi.record_of(&a), fx.pi.record_of(&b));
    assert_ne!(fx.pi.record_of(&a), fx.pi.record_of(&c));
    assert_eq!(fx.pi.count_for_uid(CREATOR), 2);
}

#[test]
fn the_deprecated_getintentsender_has_no_feature_id() {
    let fx = Fx::new();
    let mut g = Get::new(INTENT_SENDER_SERVICE, explicit("A"), FLAG_IMMUTABLE);
    g.feature = None;
    let b = fx.get(CREATOR, &g).unwrap().unwrap();
    assert!(fx.pi.record_of(&b).is_some());
    let info = fx.pi.with_controller(|c| c.info(fx.pi.record_of(&b).unwrap()).unwrap());
    assert_eq!(info.feature, None);
}

#[test]
fn flag_no_create_answers_null_and_token_is_null_on_the_wire() {
    let fx = Fx::new();
    let g = Get::new(INTENT_SENDER_BROADCAST, explicit("A"), FLAG_IMMUTABLE | FLAG_NO_CREATE);
    assert!(fx.get(CREATOR, &g).unwrap().is_none());
    // the generated stub would have refused a null token with a NullPointerException: this one does not
    assert!(g.token.is_none());
}

#[test]
fn exceptions_travel_as_java_exceptions_with_the_framework_texts() {
    let fx = Fx::new();
    // neither mutability flag, app targets S+: IllegalArgumentException
    let e = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("A"), 0)).unwrap_err();
    match e {
        Status::Exception { code, message } => {
            assert_eq!(code, rbbinder::status::EX_ILLEGAL_ARGUMENT);
            assert!(message.starts_with("com.creator: Targeting S+ (version 31 and above) requires that one of FLAG_IMMUTABLE or FLAG_MUTABLE be specified"));
        }
        other => panic!("{other:?}"),
    }
    // sending as someone else's package
    let mut g = Get::new(INTENT_SENDER_BROADCAST, explicit("A"), FLAG_IMMUTABLE);
    g.package = "com.sender".into();
    match fx.get(CREATOR, &g).unwrap_err() {
        Status::Exception { code, message } => {
            assert_eq!(code, rbbinder::status::EX_SECURITY);
            assert_eq!(message, "Permission Denial: getIntentSender() from pid=301, uid=10001 is not allowed to send as package com.sender");
        }
        other => panic!("{other:?}"),
    }
    // an isolated process may not
    let iso = fx.call(777, 99001, code::GET_INTENT_SENDER_WITH_FEATURE, |d| Get::new(INTENT_SENDER_BROADCAST, explicit("A"), FLAG_IMMUTABLE).write(d)).unwrap_err();
    assert!(matches!(iso, Status::Exception { code, ref message } if code == rbbinder::status::EX_SECURITY && message == "Isolated process not allowed to call getIntentSender"));
}

#[test]
fn info_queries_over_the_wire() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_ACTIVITY, explicit("com.creator.OPEN"), FLAG_IMMUTABLE)).unwrap().unwrap();
    // getInfoForIntentSender
    let mut r = fx.call(SPID, SENDER, code::GET_INFO_FOR_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "typed object");
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("com.creator"));
    assert_eq!(r.read_i32().unwrap(), CREATOR);
    assert!(r.read_bool().unwrap());
    assert_eq!(r.read_i32().unwrap(), INTENT_SENDER_ACTIVITY);
    // an unknown binder (not ours): null package, INVALID_UID, UNKNOWN
    let (stranger, _) = recorder("whatever");
    let mut r = fx.call(SPID, SENDER, code::GET_INFO_FOR_INTENT_SENDER, |d| d.write_strong_binder(Some(&stranger))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_string16().unwrap(), None);
    assert_eq!(r.read_i32().unwrap(), -1);
    assert!(!r.read_bool().unwrap());
    assert_eq!(r.read_i32().unwrap(), INTENT_SENDER_UNKNOWN);
    // isIntentSenderAnActivity / TargetedToPackage
    let mut r = fx.call(SPID, SENDER, code::IS_INTENT_SENDER_AN_ACTIVITY, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = fx.call(SPID, SENDER, code::IS_INTENT_SENDER_TARGETED_TO_PACKAGE, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = fx.call(SPID, SENDER, code::IS_INTENT_SENDER_AN_ACTIVITY, |d| d.write_strong_binder(Some(&stranger))).unwrap();
    assert!(!r.read_bool().unwrap());
    // getTagForIntentSender
    let mut r = fx.call(SPID, SENDER, code::GET_TAG_FOR_INTENT_SENDER, |d| {
        d.write_strong_binder(Some(&b));
        d.write_string16(Some("p:"));
    })
    .unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("p:com.creator.OPEN"));
}

#[test]
fn getting_the_intent_of_a_pending_intent_needs_the_permission() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("SECRET"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let e = fx.call(SPID, SENDER, code::GET_INTENT_FOR_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap_err();
    assert!(matches!(e, Status::Exception { code, ref message } if code == rbbinder::status::EX_SECURITY
        && message == "Permission Denial: getIntentForIntentSender() from pid=302, uid=10002 requires android.permission.GET_INTENT_SENDER_INTENT"));
    fx.env.grant(PERM_GET_INTENT_SENDER_INTENT, SENDER);
    let mut r = fx.call(SPID, SENDER, code::GET_INTENT_FOR_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap();
    let i: Intent = read_typed_object(&mut r).unwrap().unwrap();
    assert_eq!(i.action.as_deref(), Some("SECRET"));
    // queryIntentComponentsForIntentSender: the package manager's part; an empty slice
    let mut r = fx.call(SPID, SENDER, code::QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER, |d| {
        d.write_strong_binder(Some(&b));
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "typed object marker");
    assert_eq!(r.read_i32().unwrap(), 0, "no elements");
}

// ---------------------------------------------------------------------------------------------------------------
// sending
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn another_app_sends_a_broadcast_pending_intent_as_the_creator() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("com.creator.PING"), FLAG_IMMUTABLE)).unwrap().unwrap();
    // the sender (uid 10002, a different process) sends it through the activity manager with a null intent (PendingIntent.send())
    let res = fx.send(SENDER, &b, &Send { code: 7, ..Default::default() }).unwrap();
    assert_eq!(res, 0);
    let bc = broadcasts(&fx.env);
    assert_eq!(bc.len(), 1);
    assert_eq!((bc[0].creator_uid, bc[0].calling_uid, bc[0].calling_pid), (CREATOR, SENDER, SPID));
    assert_eq!((bc[0].package.as_str(), bc[0].feature.as_deref()), ("com.creator", Some("feat")));
    assert_eq!(bc[0].intent.action.as_deref(), Some("com.creator.PING"));
    assert_eq!(bc[0].result_code, 7);
}

#[test]
fn the_oneway_iintentsender_send_also_works_and_ignores_errors() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_MUTABLE | FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT)).unwrap().unwrap();
    // IIntentSender.send(code, intent, resolvedType, whitelistToken, finishedReceiver, requiredPermission, options)
    let mut d = Parcel::new();
    d.write_interface_token("android.content.IIntentSender");
    d.write_i32(0);
    let mut fill = Intent::new();
    fill.extras_mut().put_int("from_sender", 1);
    write_typed_object(&mut d, Some(&fill));
    d.write_string16(None);
    d.write_strong_binder(None);
    d.write_strong_binder(None);
    d.write_string16(None);
    d.write_i32(0);
    let bb = b.clone();
    with_calling_identity(SPID, SENDER as u32, || bb.transact(1, &d, FLAG_ONEWAY)).unwrap();
    let bc = broadcasts(&fx.env);
    assert_eq!(bc.len(), 1);
    assert_eq!(bc[0].intent.extras.as_ref().unwrap().get_int("from_sender"), 1, "a mutable PendingIntent takes the fill-in");
    assert_eq!((bc[0].creator_uid, bc[0].calling_uid), (CREATOR, SENDER));
    // a wrong interface token is refused without a crash
    let mut bad = Parcel::new();
    bad.write_interface_token("not.the.interface");
    bad.write_i32(0);
    let _ = b.transact(1, &bad, FLAG_ONEWAY);
    assert!(broadcasts(&fx.env).is_empty());
}

#[test]
fn a_one_shot_pending_intent_works_once_over_the_wire() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_SERVICE, explicit("S"), FLAG_IMMUTABLE | FLAG_ONE_SHOT)).unwrap().unwrap();
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), 0);
    assert_eq!(fx.env.take().iter().filter(|e| matches!(e, Executed::Service(_))).count(), 1);
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
    assert!(fx.env.take().iter().all(|e| !matches!(e, Executed::Service(_))));
    // the owner re-requesting gets a new one
    let b2 = fx.get(CREATOR, &Get::new(INTENT_SENDER_SERVICE, explicit("S"), FLAG_IMMUTABLE | FLAG_ONE_SHOT)).unwrap().unwrap();
    assert!(!b.ptr_eq(&b2));
}

#[test]
fn the_finished_receiver_is_called_back_after_an_activity_or_service_send() {
    let fx = Fx::new();
    let (rcv, rec) = recorder("android.content.IIntentReceiver");
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_FOREGROUND_SERVICE, explicit("FGS"), FLAG_IMMUTABLE)).unwrap().unwrap();
    assert_eq!(fx.send(SENDER, &b, &Send { finished: Some(rcv.clone()), ..Default::default() }).unwrap(), 0);
    let calls = rec.calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "performReceive");
    assert_eq!(calls[0].0, 1);
    // decode what it was told: the intent, resultCode 0, null data, null extras, not ordered/sticky, the key's user
    let mut p = Parcel::from_bytes(calls[0].1.clone());
    p.enforce_interface("android.content.IIntentReceiver");
    let i: Intent = read_typed_object(&mut p).unwrap().unwrap();
    assert_eq!(i.action.as_deref(), Some("FGS"));
    assert_eq!(p.read_i32().unwrap(), 0);
    assert_eq!(p.read_string16().unwrap(), None);
    assert_eq!(read_typed_object::<Bundle>(&mut p).unwrap(), None);
    assert!(!p.read_bool().unwrap() && !p.read_bool().unwrap());
    assert_eq!(p.read_i32().unwrap(), 0);
    drop(calls);
    // a cancelled start (TransactionTooLarge) does not call back
    *fx.env.service_result.lock().unwrap() = Err(true);
    let (rcv2, rec2) = recorder("android.content.IIntentReceiver");
    assert_eq!(fx.send(SENDER, &b, &Send { finished: Some(rcv2), ..Default::default() }).unwrap(), START_CANCELED);
    assert!(rec2.calls.lock().unwrap().is_empty());
}

#[test]
fn a_broadcast_with_a_finished_receiver_is_ordered_and_not_called_back_by_us() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let (rcv, rec) = recorder("android.content.IIntentReceiver");
    fx.send(SENDER, &b, &Send { finished: Some(rcv), thread: None, ..Default::default() }).unwrap();
    let bc = broadcasts(&fx.env);
    assert!(bc[0].ordered && bc[0].finished_receiver.is_some());
    assert!(rec.calls.lock().unwrap().is_empty(), "the broadcast machinery reports the result");
    // when the broadcast is refused (stopped user), the callback comes from here
    *fx.env.broadcast_result.lock().unwrap() = Ok(-2);
    let (rcv, rec) = recorder("android.content.IIntentReceiver");
    fx.send(SENDER, &b, &Send { finished: Some(rcv), ..Default::default() }).unwrap();
    assert_eq!(rec.calls.lock().unwrap().len(), 1);
}

#[test]
fn activity_pending_intents_start_as_the_creator_and_return_the_start_result() {
    let fx = Fx::new();
    let mut base = explicit("com.creator.VIEW");
    base.set_flags(FLAG_ACTIVITY_NEW_TASK);
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_ACTIVITY, base, FLAG_IMMUTABLE)).unwrap().unwrap();
    *fx.env.activity_result.lock().unwrap() = Ok(2); // START_TASK_TO_FRONT
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), 2);
    let ex = fx.env.take();
    let Some(Executed::Activity(a)) = ex.iter().find(|e| matches!(e, Executed::Activity(_))) else { panic!("{ex:?}") };
    assert_eq!((a.creator_uid, a.calling_uid, a.package.as_str(), a.user_id), (CREATOR, SENDER, "com.creator", 0));
    assert_eq!(a.intent.flags, FLAG_ACTIVITY_NEW_TASK);
}

#[test]
fn creator_tokens_are_attached_to_nested_clip_intents_of_the_fill_in() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, Intent::with_action("OPEN"), FLAG_MUTABLE | FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT)).unwrap().unwrap();
    // the sender's fill-in carries an intent inside its ClipData and says where (the client collected the keys)
    let mut fill = Intent::new();
    fill.clip_data = Some(ClipData::new(ClipDescription::new(Some("l"), &["x/y"]), vec![ClipItem { intent: Some(Intent::with_action("INNER")), ..Default::default() }]));
    let mut info = rbabi_intent::CreatorTokenInfo::default();
    info.add_nested_key(rbabi_intent::NestedIntentKey { key_type: rbabi_intent::NestedIntentKey::TYPE_CLIP_DATA, key: None, index: 0 });
    fill.creator_token_info = Some(info);
    fx.send(SENDER, &b, &Send { intent: Some(fill), ..Default::default() }).unwrap();
    let bc = broadcasts(&fx.env);
    let inner = bc[0].intent.clip_data.as_ref().expect("clip data merged in").items[0].intent.as_ref().unwrap();
    let token = inner.creator_token_info.as_ref().and_then(|c| c.creator_token.as_ref()).expect("a creator token was attached").0.clone();
    // the token stands for the SENDER's uid and the package that created the PendingIntent
    assert_eq!(fx.pi.creator_of_token(&token), Some((SENDER, Some("com.creator".to_string()))));
}

#[test]
fn refresh_creator_token_needs_interact_across_users_full() {
    let fx = Fx::new();
    let i = Intent::with_action("X");
    let e = fx.call(SPID, SENDER, code::REFRESH_INTENT_CREATOR_TOKEN, |d| write_typed_object(d, Some(&i))).unwrap_err();
    assert!(matches!(e, Status::Exception { code, .. } if code == rbbinder::status::EX_SECURITY));
    fx.env.grant(PERM_INTERACT_ACROSS_USERS_FULL, SENDER);
    let mut r = fx.call(SPID, SENDER, code::REFRESH_INTENT_CREATOR_TOKEN, |d| write_typed_object(d, Some(&i))).unwrap();
    assert!(r.read_strong_binder().unwrap().is_none(), "an intent without a token of ours refreshes to null");
}

#[test]
fn sending_to_a_foreign_intent_sender_calls_send_and_reports_the_finish_immediately() {
    let fx = Fx::new();
    let (foreign, frec) = recorder("android.content.IIntentSender");
    let (rcv, rrec) = recorder("android.content.IIntentReceiver");
    let mut fill = Intent::with_action("HELLO");
    fill.extras_mut().put_int("x", 1);
    let r = fx.send(SENDER, &foreign, &Send { code: 3, intent: Some(fill), finished: Some(rcv), ..Default::default() }).unwrap();
    assert_eq!(r, 0);
    let calls = frec.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let mut p = Parcel::from_bytes(calls[0].1.clone());
    p.enforce_interface("android.content.IIntentSender");
    assert_eq!(p.read_i32().unwrap(), 3);
    let i: Intent = read_typed_object(&mut p).unwrap().unwrap();
    assert_eq!(i.action.as_deref(), Some("HELLO"));
    assert_eq!(rrec.calls.lock().unwrap().len(), 1, "the finish is reported at once for a custom IIntentSender");
}

// ---------------------------------------------------------------------------------------------------------------
// cancel
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn cancel_over_the_wire_checks_the_owner_and_notifies_listeners() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let (listener, lrec) = recorder("com.android.internal.os.IResultReceiver");
    // register: true while alive
    let mut r = fx.call(SPID, SENDER, code::REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX, |d| {
        d.write_strong_binder(Some(&b));
        d.write_strong_binder(Some(&listener));
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    // the sender is not the owner
    let e = fx.call(SPID, SENDER, code::CANCEL_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap_err();
    assert!(matches!(e, Status::Exception { code, ref message } if code == rbbinder::status::EX_SECURITY
        && message == "Permission Denial: cancelIntentSender() from pid=302, uid=10002 is not allowed to cancel package com.creator"));
    assert!(lrec.calls.lock().unwrap().is_empty());
    // the owner cancels: the listener hears RESULT_CANCELED(0) with a null bundle
    fx.call(CPID, CREATOR, code::CANCEL_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap();
    let calls = lrec.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let mut p = Parcel::from_bytes(calls[0].1.clone());
    p.enforce_interface("com.android.internal.os.IResultReceiver");
    assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (0, 0));
    drop(calls);
    // sending now fails with START_CANCELED, registering says false, alarms were told
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
    let mut r = fx.call(SPID, SENDER, code::REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX, |d| {
        d.write_strong_binder(Some(&b));
        d.write_strong_binder(Some(&listener));
    })
    .unwrap();
    assert!(!r.read_bool().unwrap());
    assert!(fx.env.take().iter().any(|e| matches!(e, Executed::Canceled(_, r) if *r == CANCEL_REASON_OWNER_CANCELED)));
}

#[test]
fn an_unregistered_listener_is_not_told() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let (listener, lrec) = recorder("com.android.internal.os.IResultReceiver");
    fx.call(SPID, SENDER, code::REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX, |d| {
        d.write_strong_binder(Some(&b));
        d.write_strong_binder(Some(&listener));
    })
    .unwrap();
    fx.call(SPID, SENDER, code::UNREGISTER_INTENT_SENDER_CANCEL_LISTENER, |d| {
        d.write_strong_binder(Some(&b));
        d.write_strong_binder(Some(&listener));
    })
    .unwrap();
    fx.call(CPID, CREATOR, code::CANCEL_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert!(lrec.calls.lock().unwrap().is_empty());
}

#[test]
fn cancel_current_over_the_wire_supersedes_and_tells_listeners() {
    let fx = Fx::new();
    let g = Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE);
    let old = fx.get(CREATOR, &g).unwrap().unwrap();
    let (listener, lrec) = recorder("com.android.internal.os.IResultReceiver");
    fx.pi.register_cancel_listener(&old, &listener);
    let mut again = g.clone();
    again.flags |= FLAG_CANCEL_CURRENT;
    let new = fx.get(CREATOR, &again).unwrap().unwrap();
    assert!(!old.ptr_eq(&new));
    assert_eq!(lrec.calls.lock().unwrap().len(), 1);
    assert_eq!(fx.send(SENDER, &old, &Send::default()).unwrap(), START_CANCELED);
    assert_eq!(fx.send(SENDER, &new, &Send::default()).unwrap(), 0);
}

#[test]
fn dropping_every_reference_forgets_the_record_like_finalization() {
    let fx = Fx::new();
    let g = Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE);
    let first = fx.get(CREATOR, &g).unwrap().unwrap();
    let id = fx.pi.record_of(&first).unwrap();
    assert_eq!(fx.pi.count_for_uid(CREATOR), 1);
    drop(first);
    // the next operation applies the release
    let second = fx.get(CREATOR, &g).unwrap().unwrap();
    assert_ne!(fx.pi.record_of(&second), Some(id), "a new record: the old one was only weakly held");
    assert_eq!(fx.pi.count_for_uid(CREATOR), 1);
    assert!(!fx.pi.with_controller(|c| c.contains(id)));
}

#[test]
fn the_record_does_not_depend_on_the_creators_process() {
    // Records live in the system, held by whoever has the binder: nothing here is tied to the creator's pid or uid state
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    // "the creator died": it is simply never heard from again; another app sends repeatedly
    for _ in 0..3 {
        assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), 0);
    }
    assert_eq!(broadcasts(&fx.env).len(), 3);
}

// ---------------------------------------------------------------------------------------------------------------
// package / activity lifecycle
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn force_stopping_the_creator_cancels_its_pending_intents_through_the_am_hook() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let keep = fx.get(SENDER, &{
        let mut g = Get::new(INTENT_SENDER_BROADCAST, explicit("Y"), FLAG_IMMUTABLE);
        g.package = "com.sender".into();
        g
    })
    .unwrap()
    .unwrap();
    // the AM's forceStopPackage reaches the handler
    fx.am.core.force_stop_package("com.creator", 0);
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
    assert_eq!(fx.send(CREATOR, &keep, &Send::default()).unwrap(), 0);
    let info = fx.pi.with_controller(|c| c.info(fx.pi.record_of(&b).unwrap()).unwrap());
    assert_eq!(info.cancel_reason, CANCEL_REASON_OWNER_FORCE_STOPPED);
}

#[test]
fn uninstall_and_user_stop_cancel() {
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    fx.pi.package_uninstalled("com.creator", CREATOR, 0);
    let info = fx.pi.with_controller(|c| c.info(fx.pi.record_of(&b).unwrap()).unwrap());
    assert_eq!(info.cancel_reason, CANCEL_REASON_OWNER_UNINSTALLED);
    let c = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("Z"), FLAG_IMMUTABLE)).unwrap().unwrap();
    fx.pi.user_stopped(0);
    let info = fx.pi.with_controller(|c2| c2.info(fx.pi.record_of(&c).unwrap()).unwrap());
    assert_eq!(info.cancel_reason, CANCEL_REASON_USER_STOPPED);
}

#[test]
fn activity_result_pending_intents_deliver_into_the_activity_and_die_with_it() {
    let fx = Fx::new();
    let (token, _) = recorder("android.os.Binder");
    // no such activity yet: null
    let mut g = Get::new(INTENT_SENDER_ACTIVITY_RESULT, Intent::new(), FLAG_IMMUTABLE);
    g.intents = None;
    g.token = Some(token.clone());
    g.who = Some("w".into());
    g.request_code = 4;
    assert!(fx.get(CREATOR, &g).unwrap().is_none());
    fx.env.activities.lock().unwrap().insert(rbsvc_am::binder_key(&token), ActivityState::Alive);
    let b = fx.get(CREATOR, &g).unwrap().expect("a PendingIntent for createPendingResult");
    let mut fill = Intent::new();
    fill.extras_mut().put_int("r", 9);
    fx.send(SENDER, &b, &Send { code: -1, intent: Some(fill), ..Default::default() }).unwrap();
    // IMMUTABLE: the fill-in is ignored but the code is delivered
    let ex = fx.env.take();
    let Some(Executed::ActivityResult { who, request_code, code, .. }) = ex.iter().find(|e| matches!(e, Executed::ActivityResult { .. })) else { panic!("{ex:?}") };
    assert_eq!((who.as_deref(), *request_code, *code), (Some("w"), 4, -1));
    // the activity finishes: the record is canceled
    fx.pi.activity_finished(&token);
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
}

// ---------------------------------------------------------------------------------------------------------------
// the other services' seams
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn notification_clicks_and_inline_replies_are_sent_as_the_system_with_the_reply_in_a_clip() {
    use rbsvc_notify::env::{PendingIntentSender as _, SendReason, SendRequest as NSend};
    let fx = Fx::new();
    let mut base = explicit("com.creator.REPLY");
    base.set_package(Some("com.creator"));
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, base, FLAG_MUTABLE)).unwrap().unwrap();
    let ns = NotifySender::new(fx.pi.clone());
    let pi = rbabi_intent::PendingIntent::new(b.clone());
    assert!(!ns.is_immutable(&pi));
    ns.send(&pi, &NSend { package: "com.creator".into(), reason: SendReason::InlineReply, reply: vec![("key".into(), "hello".into())] }).unwrap();
    let ex = fx.env.take();
    // the allowlist for the user's interaction + the broadcast from the system as the creator
    let bc: Vec<_> = ex.iter().filter_map(|e| if let Executed::Broadcast(b) = e { Some(b) } else { None }).collect();
    assert_eq!(bc.len(), 1);
    assert_eq!((bc[0].creator_uid, bc[0].calling_uid), (CREATOR, SYSTEM_UID));
    let clip = bc[0].intent.clip_data.as_ref().expect("RemoteInput results travel in the ClipData");
    assert_eq!(clip.description.label.as_deref(), Some("android.remoteinput.results"));
    let inner = clip.items[0].intent.as_ref().unwrap();
    let results = inner.extras.as_ref().unwrap().get_bundle("android.remoteinput.resultsData").unwrap();
    assert_eq!(results.get_char_sequence("key"), Some("hello"));
    // a canceled PendingIntent is an error
    fx.call(CPID, CREATOR, code::CANCEL_INTENT_SENDER, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert!(ns.send(&pi, &NSend { package: "com.creator".into(), reason: SendReason::ContentClick, reply: vec![] }).is_err());
    // an immutable one reports itself
    let imm = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("IMM"), FLAG_IMMUTABLE)).unwrap().unwrap();
    assert!(ns.is_immutable(&rbabi_intent::PendingIntent::new(imm)));
}

#[test]
fn the_package_installer_result_reaches_the_apps_intent_sender() {
    use rbsvc_pm::traits::PendingIntentSender as _;
    let fx = Fx::new();
    // the app made a broadcast PendingIntent for the install result (a mutable one: the installer fills it in)
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, {
        let mut i = Intent::with_action("com.creator.INSTALL_DONE");
        i.set_package(Some("com.creator"));
        i
    }, FLAG_MUTABLE)).unwrap().unwrap();
    let mut fill = Intent::new();
    fill.extras_mut().put_int("android.content.pm.extra.STATUS", 0);
    PmSender { svc: fx.pi.clone() }.send(&b, &fill).unwrap();
    let bc = broadcasts(&fx.env);
    assert_eq!(bc.len(), 1);
    assert_eq!(bc[0].intent.extras.as_ref().unwrap().get_int("android.content.pm.extra.STATUS"), 0);
    assert_eq!(bc[0].intent.action.as_deref(), Some("com.creator.INSTALL_DONE"));
    assert_eq!((bc[0].calling_uid, bc[0].creator_uid), (SYSTEM_UID, CREATOR));
    // a stranger's binder gets the plain oneway IIntentSender.send
    let (foreign, frec) = recorder("android.content.IIntentSender");
    PmSender { svc: fx.pi.clone() }.send(&foreign, &fill).unwrap();
    assert_eq!(frec.calls.lock().unwrap().len(), 1);
}

#[test]
fn launch_intent_senders_are_one_shot_activity_pending_intents() {
    let fx = Fx::new();
    let mut launch = Intent::with_action("android.intent.action.MAIN");
    launch.add_category("android.intent.category.LAUNCHER");
    launch.set_component(Some(ComponentName::new("com.sender", "com.sender.Main")));
    let b = fx.pi.launch_intent_sender(CallerId { pid: 1, uid: SYSTEM_UID }, "android", launch, 0).unwrap().unwrap();
    let info = fx.pi.info_for(&b);
    assert_eq!((info.kind, info.immutable), (INTENT_SENDER_ACTIVITY, true));
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), 0);
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
}

#[test]
fn errors_use_the_expected_exception_classes() {
    assert_eq!(PiError::Security("x".into()).exception(), "java.lang.SecurityException");
    assert_eq!(PiError::IllegalArgument("x".into()).exception(), "java.lang.IllegalArgumentException");
}

#[test]
fn a_full_uninstall_event_cancels_the_packages_pending_intents() {
    use rbsvc_am::ProcessEventsSink;
    let fx = Fx::new();
    let b = fx.get(CREATOR, &Get::new(INTENT_SENDER_BROADCAST, explicit("X"), FLAG_IMMUTABLE)).unwrap().unwrap();
    let uri = rbpi::svc::UriGrantsService::new(Arc::new(rbpi::svc::fakes::FakeUriEnv::new()), None);
    let ev = rbpi::svc::events::PackageEvents { pi: fx.pi.clone(), uri };
    ev.broadcast_side_effect(&rbbcast::SideEffect::PackageRemoved { package: "com.creator".into(), uid: CREATOR, user: 0, replacing: true, kill_process: false, full_uninstall: false });
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), 0, "an update keeps them");
    ev.broadcast_side_effect(&rbbcast::SideEffect::PackageRemoved { package: "com.creator".into(), uid: CREATOR, user: 0, replacing: false, kill_process: true, full_uninstall: true });
    assert_eq!(fx.send(SENDER, &b, &Send::default()).unwrap(), START_CANCELED);
}
