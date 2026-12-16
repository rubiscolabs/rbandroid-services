//! Scenario tests of the PendingIntentController core: the key/flag matrix of `getIntentSender`, cancel and one-shot
//! semantics, mutability rules, `fillIn`, the plans of every send type, listeners, allowlists, background-start privileges.
//! Expectations derive from `PendingIntentController.java`, `PendingIntentRecord.java` and `ActivityManagerService.java`
//! (see the comments of `rbpi::core::pi`).

mod common;

use common::World;
use rbabi_intent::consts::*;
use rbabi_intent::{Bundle, ComponentName, Intent, Uri};
use rbpi::core::pi::*;
use rbpi::core::*;

const A: i32 = 10001;
const B: i32 = 10002;
const FIMM: i32 = FLAG_IMMUTABLE;

fn comp(pkg: &str, cls: &str) -> ComponentName {
    ComponentName::new(pkg, cls)
}

fn explicit(action: &str) -> Intent {
    let mut i = Intent::with_action(action);
    i.set_component(Some(comp("com.a", "com.a.Target")));
    i
}

fn get(c: &mut PendingIntentController, w: &World, kind: i32, i: Intent, code: i32, flags: i32) -> GetResult {
    let mut r = GetRequest::new(kind, "com.a", A, i, flags);
    r.request_code = code;
    c.get_intent_sender(w, r).expect("getIntentSender")
}

fn id(r: &GetResult) -> PiId {
    r.id.expect("a record")
}

fn send_req(i: PiId, uid: i32) -> SendRequest {
    SendRequest { id: Some(i), calling_uid: uid, calling_pid: 4242, ..Default::default() }
}

fn bundle_int(key: &str, v: i32) -> Bundle {
    let mut b = Bundle::new();
    b.put_int(key, v);
    b
}

// ---------------------------------------------------------------------------------------------------------------
// the key
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn same_request_gives_the_same_record() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let a = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    let b = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    assert!(a.created && !b.created);
    assert_eq!(a.id, b.id);
    assert_eq!(c.count_for_uid(A), 1);
}

#[test]
fn request_code_is_part_of_the_key() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let a = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    let b = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 1, FIMM);
    assert_ne!(a.id, b.id);
    assert_eq!(c.count_for_uid(A), 2);
}

#[test]
fn extras_are_not_part_of_the_key_but_filter_fields_are() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let base = get(&mut c, &w, INTENT_SENDER_SERVICE, explicit("X"), 0, FIMM);
    let mut with_extras = explicit("X");
    with_extras.extras_mut().put_int("k", 1);
    assert_eq!(get(&mut c, &w, INTENT_SENDER_SERVICE, with_extras, 0, FIMM).id, base.id, "extras do not matter");
    let variants: Vec<Box<dyn Fn(&mut Intent)>> = vec![
        Box::new(|i| {
            i.set_action(Some("Y"));
        }),
        Box::new(|i| {
            i.set_component(Some(comp("com.a", "com.a.Other")));
        }),
        Box::new(|i| {
            i.set_package(Some("com.a"));
        }),
        Box::new(|i| {
            i.add_category("c");
        }),
        Box::new(|i| {
            i.set_data(Some(Uri::parse("content://a/b")));
        }),
        Box::new(|i| {
            i.set_type(Some("text/plain"));
        }),
        Box::new(|i| {
            i.identifier = Some("id".into());
        }),
    ];
    let mut seen = vec![base.id];
    for v in variants {
        let mut i = explicit("X");
        v(&mut i);
        let r = get(&mut c, &w, INTENT_SENDER_SERVICE, i, 0, FIMM);
        assert!(r.created, "a differing filter field makes a new record");
        assert!(!seen.contains(&r.id));
        seen.push(r.id);
    }
}

#[test]
fn flags_type_package_feature_user_who_activity_resolved_type_are_part_of_the_key() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mk = |f: &dyn Fn(&mut GetRequest)| {
        let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
        f(&mut r);
        r
    };
    let base = c.get_intent_sender(&w, mk(&|_| {})).unwrap().id.unwrap();
    let diffs: Vec<Box<dyn Fn(&mut GetRequest)>> = vec![
        Box::new(|r| r.flags = FLAG_MUTABLE),
        Box::new(|r| r.flags = FIMM | FLAG_ONE_SHOT),
        Box::new(|r| r.kind = INTENT_SENDER_SERVICE),
        Box::new(|r| r.feature = Some("feat".into())),
        Box::new(|r| r.user_id = 10),
        Box::new(|r| r.resolved_types = Some(vec![Some("text/plain".into())])),
        Box::new(|r| r.who = Some("w".into())),
    ];
    let mut ids = vec![base];
    for d in &diffs {
        let r = c.get_intent_sender(&w, mk(d.as_ref())).unwrap();
        assert!(r.created);
        ids.push(r.id.unwrap());
    }
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n, "every variant is a distinct record");
    // the other app with the same request is a different record (the package is in the key)
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.b", B, explicit("X"), FIMM);
    r.request_code = 0;
    let other = c.get_intent_sender(&w, r).unwrap();
    assert!(other.created);
}

#[test]
fn only_the_last_intent_of_an_array_is_the_key() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mk = |first: &str| {
        let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY, "com.a", A, explicit("LAST"), FIMM);
        r.intents = Some(vec![explicit(first), explicit("LAST")]);
        r
    };
    let a = c.get_intent_sender(&w, mk("one")).unwrap();
    let b = c.get_intent_sender(&w, mk("two")).unwrap();
    assert_eq!(a.id, b.id, "the first intents do not take part in the key");
}

#[test]
fn control_flags_are_stripped_from_the_key_flags() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let a = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_UPDATE_CURRENT);
    assert_eq!(c.flags(id(&a)), Some(FIMM));
    let b = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    assert_eq!(a.id, b.id, "UPDATE_CURRENT does not change identity");
}

// ---------------------------------------------------------------------------------------------------------------
// NO_CREATE / CANCEL_CURRENT / UPDATE_CURRENT / ONE_SHOT
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn no_create_without_a_match_returns_nothing_and_with_a_match_the_record() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let none = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_NO_CREATE);
    assert!(none.id.is_none());
    assert_eq!(c.count_for_uid(A), 0);
    let made = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    let found = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_NO_CREATE);
    assert_eq!(found.id, made.id);
}

#[test]
fn cancel_current_cancels_the_old_record_and_notifies_its_listeners() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let old = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    assert!(c.register_cancel_listener(old, 77));
    let new = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_CANCEL_CURRENT);
    assert!(new.created);
    assert_ne!(new.id, Some(old));
    assert!(new.effects.contains(&Effect::NotifyCancelled { id: old, listeners: vec![77] }));
    assert!(new.effects.contains(&Effect::AlarmsRemove { id: old }));
    let info = c.info(old).unwrap();
    assert!(info.canceled);
    assert_eq!(info.cancel_reason, CANCEL_REASON_SUPERSEDED);
    assert_eq!(c.count_for_uid(A), 1, "the superseded one stops counting, the new one counts");
    // the new one is what a plain request now finds
    assert_eq!(get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM).id, new.id);
}

#[test]
fn cancel_current_with_no_create_returns_the_canceled_record_or_nothing() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let none = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_CANCEL_CURRENT | FLAG_NO_CREATE);
    assert!(none.id.is_none());
    let old = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let r = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_CANCEL_CURRENT | FLAG_NO_CREATE);
    assert_eq!(r.id, Some(old));
    assert!(c.info(old).unwrap().canceled);
    assert!(get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_NO_CREATE).id.is_none(), "and it left the map");
}

#[test]
fn update_current_replaces_the_extras_and_keeps_the_record() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut first = explicit("X");
    first.extras_mut().put_int("a", 1);
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, first, 0, FLAG_MUTABLE));
    let mut second = explicit("X");
    second.extras_mut().put_int("b", 2);
    let r2 = get(&mut c, &w, INTENT_SENDER_BROADCAST, second, 0, FLAG_MUTABLE | FLAG_UPDATE_CURRENT);
    assert_eq!(r2.id, Some(rec));
    assert!(!r2.created);
    let stored = c.intent_for(rec).unwrap();
    let e = stored.extras.unwrap();
    assert!(!e.contains_key("a"), "the old extras are gone");
    assert_eq!(e.get_int("b"), 2);
}

#[test]
fn update_current_works_on_immutable_records_too() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let mut upd = explicit("X");
    upd.extras_mut().put_int("n", 9);
    get(&mut c, &w, INTENT_SENDER_BROADCAST, upd, 0, FIMM | FLAG_UPDATE_CURRENT);
    assert_eq!(c.intent_for(rec).unwrap().extras.unwrap().get_int("n"), 9);
}

#[test]
fn update_current_with_several_intents_replaces_all_of_them() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mk = |tag: i32, flags: i32| {
        let mut last = explicit("LAST");
        last.extras_mut().put_int("t", tag);
        let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY, "com.a", A, last.clone(), flags);
        r.intents = Some(vec![explicit(&format!("first{tag}")), last]);
        r
    };
    let rec = c.get_intent_sender(&w, mk(1, FIMM)).unwrap().id.unwrap();
    c.get_intent_sender(&w, mk(2, FIMM | FLAG_UPDATE_CURRENT)).unwrap();
    assert_eq!(c.intent_for(rec).unwrap().extras.unwrap().get_int("t"), 2);
    // sending starts both intents: the first is the updated one
    let plan = c.send(&w, send_req(rec, B)).unwrap();
    let Some(Action::StartActivity(s)) = plan.action else { panic!("{plan:?}") };
    let all = s.all_intents.unwrap();
    assert_eq!(all[0].action.as_deref(), Some("first2"));
    assert_eq!(all.len(), 2);
}

#[test]
fn one_shot_cancels_after_the_first_send_and_the_next_send_fails() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_ONE_SHOT));
    let p1 = c.send(&w, send_req(rec, B)).unwrap();
    assert!(!p1.canceled && p1.action.is_some());
    let info = c.info(rec).unwrap();
    assert!(info.canceled && info.sent);
    assert_eq!(info.cancel_reason, CANCEL_REASON_ONE_SHOT_SENT);
    let p2 = c.send(&w, send_req(rec, B)).unwrap();
    assert!(p2.canceled);
    assert_eq!(p2.complete(Primary::Broadcast(Ok(0))), Completion { result: START_CANCELED, finished: None });
    // a new request for the same thing is a fresh record
    let again = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM | FLAG_ONE_SHOT);
    assert!(again.created);
    assert_ne!(again.id, Some(rec));
}

#[test]
fn one_shot_cancel_notifies_listeners_with_the_send() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, explicit("X"), 0, FIMM | FLAG_ONE_SHOT));
    c.register_cancel_listener(rec, 5);
    let plan = c.send(&w, send_req(rec, B)).unwrap();
    assert!(plan.effects.contains(&Effect::NotifyCancelled { id: rec, listeners: vec![5] }));
}

// ---------------------------------------------------------------------------------------------------------------
// argument validation of getIntentSender
// ---------------------------------------------------------------------------------------------------------------

fn expect_iae(c: &mut PendingIntentController, w: &World, r: GetRequest, needle: &str) {
    match c.get_intent_sender(w, r) {
        Err(PiError::IllegalArgument(m)) => assert!(m.contains(needle), "{m}"),
        other => panic!("expected IllegalArgumentException containing {needle:?}, got {other:?}"),
    }
}

#[test]
fn both_mutability_flags_are_refused() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FLAG_MUTABLE | FIMM);
    expect_iae(&mut c, &w, r, "Cannot set both FLAG_IMMUTABLE and FLAG_MUTABLE for PendingIntent");
}

#[test]
fn targeting_s_requires_an_explicit_mutability_flag() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), 0);
    match c.get_intent_sender(&w, r.clone()) {
        Err(PiError::IllegalArgument(m)) => {
            assert!(m.starts_with("com.a: Targeting S+ (version 31 and above) requires that one of FLAG_IMMUTABLE or FLAG_MUTABLE be specified when creating a PendingIntent.\nStrongly consider using FLAG_IMMUTABLE"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    // an R app may leave it out
    w.target_sdk.borrow_mut().insert("com.a".into(), 30);
    assert!(c.get_intent_sender(&w, r).unwrap().created);
}

#[test]
fn mutable_implicit_is_refused_for_u_and_allowed_with_the_escape_hatches() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let implicit = Intent::with_action("IMPLICIT");
    let mk = |flags: i32| GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, implicit.clone(), flags);
    match c.get_intent_sender(&w, mk(FLAG_MUTABLE)) {
        Err(PiError::IllegalArgument(m)) => {
            assert!(m.starts_with("com.a: Targeting U+ (version 34 and above) disallows creating or retrieving a PendingIntent with FLAG_MUTABLE, an implicit Intent within and without FLAG_NO_CREATE and FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT for security reasons."), "{m}");
            assert!(m.ends_with("to create a new PendingIntent with an implicit Intent use FLAG_IMMUTABLE."));
        }
        other => panic!("{other:?}"),
    }
    assert!(c.get_intent_sender(&w, mk(FLAG_MUTABLE | FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT)).unwrap().created);
    assert!(c.get_intent_sender(&w, mk(FLAG_MUTABLE | FLAG_NO_CREATE)).unwrap().id.is_none(), "NO_CREATE escapes the rule, and finds nothing");
    assert!(c.get_intent_sender(&w, mk(FIMM)).unwrap().created, "immutable implicit is fine");
    // explicit by component or by package
    assert!(c.get_intent_sender(&w, GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("E"), FLAG_MUTABLE)).unwrap().created);
    let mut pkg = Intent::with_action("P");
    pkg.set_package(Some("com.b"));
    assert!(c.get_intent_sender(&w, GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, pkg, FLAG_MUTABLE)).unwrap().created);
    // an app that targets T gets only the warning
    w.target_sdk.borrow_mut().insert("com.a".into(), 33);
    let mut r = mk(FLAG_MUTABLE);
    r.request_code = 77;
    assert!(c.get_intent_sender(&w, r).unwrap().created);
}

#[test]
fn activity_result_type_is_exempt_from_the_implicit_rule() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.activities.borrow_mut().insert(900, ActivityState::Alive);
    let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FLAG_MUTABLE);
    r.activity = Some(900);
    r.who = Some("w".into());
    assert!(c.get_intent_sender(&w, r).unwrap().created);
}

#[test]
fn create_pending_result_needs_no_mutability_flag_and_system_builds_its_own() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.activities.borrow_mut().insert(900, ActivityState::Alive);
    // Activity.createPendingResult(requestCode, data, flags) passes the app's flags as they are
    let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FLAG_ONE_SHOT | FLAG_UPDATE_CURRENT);
    r.activity = Some(900);
    assert!(c.get_intent_sender(&w, r).unwrap().created);
    // a PendingIntent the system made for an app is not held to the client-side flag rules
    let sys = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", SYSTEM_UID, explicit("S"), 0);
    assert!(c.get_intent_sender(&w, sys).unwrap().created);
    // and turning the check off turns it off for apps too
    let mut off = PendingIntentController::new(Config { enforce_client_flag_rules: false, ..Config::default() });
    assert!(off.get_intent_sender(&w, GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), 0)).unwrap().created);
}

#[test]
fn argument_errors_and_their_texts() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    r.intents = Some(vec![]);
    expect_iae(&mut c, &w, r, "Intents array length must be >= 1");
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    r.resolved_types = Some(vec![None, None]);
    expect_iae(&mut c, &w, r, "Intent array length does not match resolvedTypes length");
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    r.intents_have_fds = true;
    expect_iae(&mut c, &w, r, "File descriptors passed in Intent");
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    r.options_have_fds = true;
    expect_iae(&mut c, &w, r, "File descriptors passed in options");
    let mut boot = explicit("X");
    boot.add_flags(FLAG_RECEIVER_BOOT_UPGRADE);
    expect_iae(&mut c, &w, GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, boot.clone(), FIMM), "Can't use FLAG_RECEIVER_BOOT_UPGRADE here");
    // only for a broadcast
    assert!(c.get_intent_sender(&w, GetRequest::new(INTENT_SENDER_SERVICE, "com.a", A, boot, FIMM)).unwrap().created);
}

#[test]
fn a_package_that_is_not_the_callers_is_a_security_exception_except_for_system() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut r = GetRequest::new(INTENT_SENDER_BROADCAST, "com.b", A, explicit("X"), FIMM);
    r.calling_pid = 321;
    match c.get_intent_sender(&w, r) {
        Err(PiError::Security(m)) => assert_eq!(m, "Permission Denial: getIntentSender() from pid=321, uid=10001 is not allowed to send as package com.b"),
        other => panic!("{other:?}"),
    }
    // system (and root) may synthesize PendingIntents for any package
    let sys = GetRequest::new(INTENT_SENDER_BROADCAST, "com.b", SYSTEM_UID, explicit("X"), FIMM);
    assert!(c.get_intent_sender(&w, sys).unwrap().created);
    let root = GetRequest::new(INTENT_SENDER_BROADCAST, "com.b", 0, explicit("X2"), FIMM);
    assert!(c.get_intent_sender(&w, root).unwrap().created);
}

#[test]
fn filter_mismatch_extended_flag_is_dropped() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut i = explicit("X");
    i.extended_flags = EXTENDED_FLAG_FILTER_MISMATCH | EXTENDED_FLAG_NESTED_INTENT_KEYS_COLLECTED;
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, i, 0, FIMM));
    let stored = c.intent_for(rec).unwrap();
    assert_eq!(stored.extended_flags, EXTENDED_FLAG_NESTED_INTENT_KEYS_COLLECTED);
}

#[test]
fn creator_background_mode_option_is_refused_for_new_targets_and_reset_for_old_ones() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mk = || {
        let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY, "com.a", A, explicit("X"), FIMM);
        r.options = Some(bundle_int(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_ALLOWED));
        r
    };
    // targets > U: IllegalArgumentException
    expect_iae(&mut c, &w, mk(), "pendingIntentBackgroundActivityStartMode must not be set when creating a PendingIntent");
    // a U app only gets it reset
    w.uid_sdk.borrow_mut().insert(A, 34);
    let rec = id(&c.get_intent_sender(&w, mk()).unwrap());
    let plan = c.send(&w, send_req(rec, A)).unwrap();
    let Some(Action::StartActivity(s)) = plan.action else { panic!() };
    assert!(!s.creator_options.unwrap().contains_key(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED));
}

// ---------------------------------------------------------------------------------------------------------------
// ACTIVITY_RESULT
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn activity_result_needs_a_live_activity() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mk = |token: u64| {
        let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FIMM);
        r.intents = None;
        r.activity = Some(token);
        r.who = Some("who".into());
        r.request_code = 7;
        r
    };
    assert!(c.get_intent_sender(&w, mk(900)).unwrap().id.is_none(), "unknown activity: null");
    w.activities.borrow_mut().insert(900, ActivityState::Finishing);
    assert!(c.get_intent_sender(&w, mk(900)).unwrap().id.is_none(), "finishing: null");
    w.activities.borrow_mut().insert(900, ActivityState::Alive);
    let r = c.get_intent_sender(&w, mk(900)).unwrap();
    assert!(r.created);
    // the same activity/who/requestCode is the same record, another activity is not
    assert_eq!(c.get_intent_sender(&w, mk(900)).unwrap().id, r.id);
    w.activities.borrow_mut().insert(901, ActivityState::Alive);
    assert_ne!(c.get_intent_sender(&w, mk(901)).unwrap().id, r.id);
}

#[test]
fn activity_result_send_delivers_the_code_and_the_filled_intent() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.activities.borrow_mut().insert(900, ActivityState::Alive);
    let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FLAG_MUTABLE);
    r.intents = None;
    r.activity = Some(900);
    r.who = Some("w".into());
    r.request_code = 7;
    let rec = id(&c.get_intent_sender(&w, r).unwrap());
    let mut fill = Intent::new();
    fill.extras_mut().put_int("result", 5);
    let mut s = send_req(rec, B);
    s.code = -1;
    s.intent = Some(fill);
    let plan = c.send(&w, s).unwrap();
    let Some(Action::SendActivityResult { activity, who, request_code, code, intent }) = plan.action.clone() else { panic!("{plan:?}") };
    assert_eq!((activity, who.as_deref(), request_code, code), (900, Some("w"), 7, -1));
    assert_eq!(intent.extras.unwrap().get_int("result"), 5);
}

#[test]
fn finishing_the_activity_cancels_its_pending_results_without_clearing_them() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.activities.borrow_mut().insert(900, ActivityState::Alive);
    let mut r = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FIMM);
    r.intents = None;
    r.activity = Some(900);
    let rec = id(&c.get_intent_sender(&w, r).unwrap());
    c.register_cancel_listener(rec, 3);
    let e = c.activity_finished(900);
    assert!(e.contains(&Effect::NotifyCancelled { id: rec, listeners: vec![3] }));
    assert!(!e.iter().any(|x| matches!(x, Effect::ClearPendingResult { .. })));
    assert_eq!(c.info(rec).unwrap().cancel_reason, CANCEL_REASON_HOSTING_ACTIVITY_DESTROYED);
    // the owner cancelling one cleans the activity's reference
    let mut r2 = GetRequest::new(INTENT_SENDER_ACTIVITY_RESULT, "com.a", A, Intent::new(), FIMM);
    r2.intents = None;
    r2.activity = Some(900);
    r2.request_code = 2;
    let rec2 = id(&c.get_intent_sender(&w, r2).unwrap());
    let e = c.cancel_intent_sender(&w, rec2, 1, A).unwrap();
    assert!(e.contains(&Effect::ClearPendingResult { activity: 900, id: rec2 }));
}

// ---------------------------------------------------------------------------------------------------------------
// cancel
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn only_the_owning_app_can_cancel() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    match c.cancel_intent_sender(&w, rec, 55, B) {
        Err(PiError::Security(m)) => assert_eq!(m, "Permission Denial: cancelIntentSender() from pid=55, uid=10002 is not allowed to cancel package com.a"),
        other => panic!("{other:?}"),
    }
    assert!(!c.info(rec).unwrap().canceled);
    // another process of the same app (same app id) may
    let e = c.cancel_intent_sender(&w, rec, 56, A).unwrap();
    assert!(e.contains(&Effect::AlarmsRemove { id: rec }));
    let i = c.info(rec).unwrap();
    assert!(i.canceled);
    assert_eq!(i.cancel_reason, CANCEL_REASON_OWNER_CANCELED);
    assert_eq!(c.count_for_uid(A), 0);
    // cancelling an unknown record is nothing
    assert!(c.cancel_intent_sender(&w, PiId(999), 1, A).unwrap().is_empty());
}

#[test]
fn cancel_listeners_register_notify_once_and_unregister() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    assert!(c.register_cancel_listener(rec, 1));
    assert!(c.register_cancel_listener(rec, 1), "a listener binder registers once");
    assert!(c.register_cancel_listener(rec, 2));
    c.unregister_cancel_listener(rec, 2);
    assert_eq!(c.listeners(rec), vec![1]);
    let e = c.cancel_intent_sender(&w, rec, 1, A).unwrap();
    assert_eq!(e.iter().filter(|x| matches!(x, Effect::NotifyCancelled { .. })).count(), 1);
    assert!(e.contains(&Effect::NotifyCancelled { id: rec, listeners: vec![1] }));
    // a second cancel notifies nobody
    let e2 = c.cancel_intent_sender(&w, rec, 1, A).unwrap();
    assert!(!e2.iter().any(|x| matches!(x, Effect::NotifyCancelled { .. })));
    // registering on a canceled record says so
    assert!(!c.register_cancel_listener(rec, 9));
    // an unknown record: "not success but we don't know if it's canceled" = true
    assert!(c.register_cancel_listener(PiId(404), 9));
}

#[test]
fn remove_for_package_matches_package_user_and_app_id() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let a1 = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let a2 = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, explicit("Y"), 0, FIMM));
    let mut rb = GetRequest::new(INTENT_SENDER_BROADCAST, "com.b", B, explicit("X"), FIMM);
    rb.request_code = 3;
    let b1 = c.get_intent_sender(&w, rb).unwrap().id.unwrap();
    // doIt = false only probes
    let (hit, e) = c.remove_for_package(Some("com.a"), 0, 10001, false, CANCEL_REASON_OWNER_FORCE_STOPPED);
    assert!(hit && e.is_empty());
    assert!(!c.info(a1).unwrap().canceled);
    // a different app id or package does not match
    assert!(!c.remove_for_package(Some("com.a"), 0, 10009, true, CANCEL_REASON_OWNER_FORCE_STOPPED).0);
    assert!(!c.remove_for_package(Some("com.zzz"), 0, 10001, true, CANCEL_REASON_OWNER_FORCE_STOPPED).0);
    let (hit, e) = c.remove_for_package(Some("com.a"), USER_ALL, 10001, true, CANCEL_REASON_OWNER_FORCE_STOPPED);
    assert!(hit);
    assert!(c.info(a1).unwrap().canceled && c.info(a2).unwrap().canceled);
    assert_eq!(c.info(a1).unwrap().cancel_reason, CANCEL_REASON_OWNER_FORCE_STOPPED);
    assert!(!c.info(b1).unwrap().canceled);
    assert_eq!(e.iter().filter(|x| matches!(x, Effect::AlarmsRemove { .. })).count(), 2);
    assert_eq!(c.count_for_uid(A), 0);
    assert_eq!(c.count_for_uid(B), 1);
}

#[test]
fn stopping_a_user_removes_that_users_records_only() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut r0 = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    r0.user_id = 0;
    let u0 = c.get_intent_sender(&w, r0).unwrap().id.unwrap();
    let mut r10 = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A + 10 * 100000, explicit("X"), FIMM);
    r10.user_id = 10;
    // the same app in user 10
    w.packages.borrow_mut().insert("com.a".into(), A);
    let u10 = c.get_intent_sender(&w, r10).unwrap().id.unwrap();
    let (hit, _) = c.remove_for_package(None, 10, 0, true, CANCEL_REASON_USER_STOPPED);
    assert!(hit);
    assert!(c.info(u10).unwrap().canceled);
    assert_eq!(c.info(u10).unwrap().cancel_reason, CANCEL_REASON_USER_STOPPED);
    assert!(!c.info(u0).unwrap().canceled);
}

#[test]
fn releasing_a_record_unmaps_it_like_finalization() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    assert_eq!(c.mapped_len(), 1);
    c.release(rec);
    assert!(!c.contains(rec));
    assert_eq!(c.mapped_len(), 0);
    assert_eq!(c.count_for_uid(A), 0);
    let again = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM);
    assert!(again.created);
    assert_ne!(again.id, Some(rec));
    // releasing twice, or an unknown id, is harmless
    c.release(rec);
    c.release(PiId(12345));
}

#[test]
fn a_canceled_record_stays_answerable_until_released() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    c.cancel_intent_sender(&w, rec, 1, A).unwrap();
    assert!(c.contains(rec));
    assert_eq!(c.mapped_len(), 0);
    assert!(c.send(&w, send_req(rec, B)).unwrap().canceled);
    c.release(rec);
    assert!(c.send(&w, send_req(rec, B)).unwrap().canceled, "an unknown record is canceled too");
}

#[test]
fn per_uid_count_and_the_too_many_warning() {
    let mut c = PendingIntentController::new(Config { warning_threshold: 12, enforce_client_flag_rules: true });
    let w = World::new();
    let mut warned = None;
    for n in 1..=12 {
        let r = get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), n, FIMM);
        for e in r.effects {
            if let Effect::TooManyPendingIntents { uid, recent } = e {
                warned = Some((n, uid, recent));
            }
        }
    }
    let (n, uid, recent) = warned.expect("the warning fires when the count reaches the threshold");
    assert_eq!((n, uid), (12, A));
    assert_eq!(recent.len(), 10, "the last RECENT_N keys");
    assert!(recent[0].contains("requestCode=3"), "{recent:?}");
    assert!(recent[9].contains("requestCode=12"));
    assert_eq!(c.count_for_uid(A), 12);
    let s = c.stats();
    assert_eq!(s, vec![(A, 12, 0)]);
}

// ---------------------------------------------------------------------------------------------------------------
// send: plans per type
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn broadcast_plan_runs_as_the_creator() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut req = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("com.a.PING"), FIMM);
    req.feature = Some("feat".into());
    let rec = id(&c.get_intent_sender(&w, req).map(|r| r).unwrap());
    let mut s = send_req(rec, B);
    s.required_permission = Some("com.perm".into());
    s.code = 12;
    let plan = c.send(&w, s).unwrap();
    assert!(!plan.canceled && plan.finish.is_none() && plan.temp_allowlist.is_none());
    let Some(Action::Broadcast(b)) = plan.action.clone() else { panic!("{plan:?}") };
    assert_eq!((b.package.as_str(), b.feature.as_deref(), b.creator_uid, b.calling_uid, b.calling_pid), ("com.a", Some("feat"), A, B, 4242));
    assert_eq!(b.intent.action.as_deref(), Some("com.a.PING"));
    assert_eq!(b.required_permission.as_deref(), Some("com.perm"));
    assert!(!b.ordered);
    assert_eq!(b.result_code, 12);
    assert_eq!(b.user_id, 0);
    assert_eq!(plan.complete(Primary::Broadcast(Ok(BROADCAST_SUCCESS))), Completion { result: 0, finished: None });
}

#[test]
fn broadcast_with_a_finished_receiver_is_ordered_and_the_callback_depends_on_the_result() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let mut s = send_req(rec, B);
    s.caller_thread = Some(11);
    s.finished_receiver = Some(22);
    let plan = c.send(&w, s).unwrap();
    let Some(Action::Broadcast(b)) = plan.action.clone() else { panic!() };
    assert!(b.ordered);
    assert_eq!((b.finished_receiver, b.finished_thread), (Some(22), Some(11)));
    // delivered by the broadcast machinery: no callback from us
    assert_eq!(plan.complete(Primary::Broadcast(Ok(BROADCAST_SUCCESS))).finished, None);
    // refused (stopped user): the callback fires, with the final intent and the key's user
    let done = plan.complete(Primary::Broadcast(Ok(-2)));
    assert_eq!(done.result, START_SUCCESS);
    let f = done.finished.unwrap();
    assert_eq!((f.receiver, f.user_id), (22, 0));
    assert_eq!(f.intent.component, Some(comp("com.a", "com.a.Target")));
    // an exception while broadcasting also leaves the callback
    assert!(plan.complete(Primary::Broadcast(Err(()))).finished.is_some());
}

#[test]
fn service_plans_distinguish_background_and_foreground_services() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let svc = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, explicit("X"), 0, FIMM));
    let fgs = id(&get(&mut c, &w, INTENT_SENDER_FOREGROUND_SERVICE, explicit("X"), 0, FIMM));
    let p = c.send(&w, send_req(svc, B)).unwrap();
    let Some(Action::StartService(s)) = p.action.clone() else { panic!() };
    assert!(!s.foreground);
    assert_eq!((s.creator_uid, s.package.as_str()), (A, "com.a"));
    let p = c.send(&w, send_req(fgs, B)).unwrap();
    let Some(Action::StartService(s)) = p.action.clone() else { panic!() };
    assert!(s.foreground);
    // TransactionTooLargeException: START_CANCELED and no callback
    let mut r = send_req(svc, B);
    r.finished_receiver = Some(5);
    let p = c.send(&w, r).unwrap();
    assert_eq!(p.complete(Primary::Service(Err(true))), Completion { result: START_CANCELED, finished: None });
    // a started service completes with the callback
    let done = p.complete(Primary::Service(Ok(())));
    assert_eq!(done.result, START_SUCCESS);
    assert!(done.finished.is_some());
    // other exceptions are logged
    assert!(p.complete(Primary::Service(Err(false))).finished.is_some());
}

#[test]
fn activity_plan_and_its_result_codes() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, explicit("X"), 0, FIMM));
    let mut s = send_req(rec, B);
    s.finished_receiver = Some(9);
    let plan = c.send(&w, s).unwrap();
    let Some(Action::StartActivity(a)) = plan.action.clone() else { panic!() };
    assert_eq!((a.creator_uid, a.calling_uid, a.package.as_str()), (A, B, "com.a"));
    assert!(a.all_intents.is_none());
    assert_eq!(plan.complete(Primary::Activity(Ok(START_SUCCESS))).finished.map(|f| f.receiver), Some(9));
    assert_eq!(plan.complete(Primary::Activity(Ok(2))).result, 2, "START_TASK_TO_FRONT passes through");
    assert!(plan.complete(Primary::Activity(Ok(START_CANCELED))).finished.is_none());
    assert_eq!(plan.complete(Primary::Activity(Err(()))).result, START_SUCCESS, "a RuntimeException is logged");
}

#[test]
fn immutable_ignores_the_fill_in_intent_and_the_sender_flags() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut base = explicit("BASE");
    base.set_flags(FLAG_ACTIVITY_NEW_TASK);
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, base, 0, FIMM));
    let mut fill = Intent::with_action("EVIL");
    fill.set_component(Some(comp("victim", "victim.V")));
    fill.add_flags(FLAG_GRANT_READ_URI_PERMISSION);
    let mut s = send_req(rec, B);
    s.intent = Some(fill);
    s.resolved_type = Some("text/evil".into());
    s.flags_mask = FLAG_ACTIVITY_NEW_TASK;
    s.flags_values = 0;
    let plan = c.send(&w, s).unwrap();
    let Some(Action::StartActivity(a)) = plan.action else { panic!() };
    assert_eq!(a.intent.action.as_deref(), Some("BASE"));
    assert_eq!(a.intent.component, Some(comp("com.a", "com.a.Target")));
    assert_eq!(a.intent.flags, FLAG_ACTIVITY_NEW_TASK, "neither the fill-in flags nor the mask apply");
    assert_eq!(a.resolved_type, None);
}

#[test]
fn mutable_fill_in_fills_only_what_is_missing_and_never_the_component_by_default() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut base = Intent::new();
    base.set_package(Some("com.a"));
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, base, 0, FLAG_MUTABLE));
    let mut fill = Intent::with_action("FILLED");
    fill.set_component(Some(comp("victim", "victim.V")));
    fill.set_package(Some("other"));
    fill.extras_mut().put_int("x", 1);
    let mut s = send_req(rec, B);
    s.intent = Some(fill);
    let plan = c.send(&w, s).unwrap();
    let Some(Action::Broadcast(b)) = plan.action else { panic!() };
    assert_eq!(b.intent.action.as_deref(), Some("FILLED"), "the missing action is filled");
    assert!(b.intent.component.is_none(), "the component only with FILL_IN_COMPONENT");
    assert_eq!(b.intent.package.as_deref(), Some("com.a"), "the creator's package stands");
    assert_eq!(b.intent.extras.unwrap().get_int("x"), 1);
}

#[test]
fn the_fill_in_flags_of_the_key_unlock_the_component() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, Intent::with_action("X"), 0, FLAG_MUTABLE | FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT | FILL_IN_COMPONENT | FILL_IN_ACTION));
    let mut fill = Intent::with_action("OVERRIDDEN");
    fill.set_component(Some(comp("p", "p.C")));
    let mut s = send_req(rec, B);
    s.intent = Some(fill);
    let Some(Action::Broadcast(b)) = c.send(&w, s).unwrap().action else { panic!() };
    assert_eq!(b.intent.action.as_deref(), Some("OVERRIDDEN"));
    assert_eq!(b.intent.component, Some(comp("p", "p.C")));
}

#[test]
fn mutable_flags_mask_applies_but_never_to_the_grant_flags() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut base = explicit("X");
    base.set_flags(FLAG_ACTIVITY_NEW_TASK | FLAG_GRANT_READ_URI_PERMISSION);
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, base, 0, FLAG_MUTABLE));
    let mut s = send_req(rec, B);
    s.flags_mask = FLAG_ACTIVITY_NEW_TASK | FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_WRITE_URI_PERMISSION;
    s.flags_values = FLAG_GRANT_WRITE_URI_PERMISSION | FLAG_ACTIVITY_SINGLE_TOP;
    let Some(Action::StartActivity(a)) = c.send(&w, s).unwrap().action else { panic!() };
    // NEW_TASK cleared by the mask; SINGLE_TOP is outside the mask so not set; the grant flags are immutable
    assert_eq!(a.intent.flags, FLAG_GRANT_READ_URI_PERMISSION);
}

#[test]
fn resolved_type_follows_the_data_that_was_filled() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut req = GetRequest::new(INTENT_SENDER_ACTIVITY, "com.a", A, explicit("X"), FLAG_MUTABLE);
    req.resolved_types = Some(vec![Some("key/type".into())]);
    let rec = id(&c.get_intent_sender(&w, req).unwrap());
    // no fill-in: the key's type
    let mut s = send_req(rec, B);
    s.resolved_type = Some("sender/type".into());
    let Some(Action::StartActivity(a)) = c.send(&w, s).unwrap().action else { panic!() };
    assert_eq!(a.resolved_type.as_deref(), Some("key/type"));
    // data filled in? the record already has no data, so a fill-in with data wins and its type is used
    let mut fill = Intent::new();
    fill.set_data(Some(Uri::parse("content://x/1")));
    let mut s = send_req(rec, B);
    s.intent = Some(fill.clone());
    s.resolved_type = Some("sender/type".into());
    let Some(Action::StartActivity(a)) = c.send(&w, s).unwrap().action else { panic!() };
    assert_eq!(a.resolved_type.as_deref(), Some("sender/type"));
    assert_eq!(a.intent.data, fill.data);
}

#[test]
fn pending_intent_launch_flags_of_the_options_are_added_but_only_the_three_allowed() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, explicit("X"), 0, FIMM));
    let mut s = send_req(rec, B);
    s.options = Some(bundle_int(KEY_PENDING_INTENT_LAUNCH_FLAGS, FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_MULTIPLE_TASK | FLAG_ACTIVITY_CLEAR_TOP | FLAG_ACTIVITY_NO_HISTORY));
    let Some(Action::StartActivity(a)) = c.send(&w, s).unwrap().action else { panic!() };
    assert_eq!(a.intent.flags, FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_MULTIPLE_TASK);
    assert!(a.sender_options.is_some());
}

#[test]
fn creator_mode_in_the_senders_options_is_refused_for_new_targets_and_reset_for_old() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, explicit("X"), 0, FIMM));
    let mk = || {
        let mut s = send_req(rec, B);
        s.options = Some(bundle_int(KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE, MODE_BACKGROUND_ACTIVITY_START_ALLOWED));
        s
    };
    match c.send(&w, mk()) {
        Err(PiError::IllegalArgument(m)) => assert_eq!(m, "pendingIntentCreatorBackgroundActivityStartMode must not be set when sending a PendingIntent"),
        other => panic!("{other:?}"),
    }
    w.uid_sdk.borrow_mut().insert(B, 33);
    let Some(Action::StartActivity(a)) = c.send(&w, mk()).unwrap().action else { panic!() };
    assert!(!a.sender_options.unwrap().contains_key(KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE));
}

#[test]
fn user_current_is_resolved_when_the_pending_intent_is_sent() {
    let (mut c, mut w) = (PendingIntentController::default(), World::new());
    let mut req = GetRequest::new(INTENT_SENDER_BROADCAST, "com.a", A, explicit("X"), FIMM);
    req.user_id = USER_CURRENT;
    let rec = id(&c.get_intent_sender(&w, req).unwrap());
    w.current_user = 10;
    let Some(Action::Broadcast(b)) = c.send(&w, send_req(rec, B)).unwrap().action else { panic!() };
    assert_eq!(b.user_id, 10);
    assert_eq!(c.info(rec).unwrap().user_id, USER_CURRENT, "the record keeps CURRENT");
}

#[test]
fn broadcast_options_are_policed_for_non_system_senders() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let alarm = bundle_int(rbabi_am::bcastopts::KEY_FLAGS, rbabi_am::bcastopts::FLAG_IS_ALARM_BROADCAST);
    let mut s = send_req(rec, B);
    s.options = Some(alarm.clone());
    match c.send(&w, s) {
        Err(PiError::Security(m)) => assert_eq!(m, "Non-system callers may not flag broadcasts as alarm"),
        other => panic!("{other:?}"),
    }
    let rec2 = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("Y"), 0, FIMM));
    let mut s = send_req(rec2, SYSTEM_UID);
    s.options = Some(alarm);
    assert!(c.send(&w, s).is_ok(), "system may");
    // interactive needs BROADCAST_OPTION_INTERACTIVE
    let inter = bundle_int(rbabi_am::bcastopts::KEY_FLAGS, rbabi_am::bcastopts::FLAG_INTERACTIVE);
    let rec3 = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("Z"), 0, FIMM));
    let mut s = send_req(rec3, B);
    s.options = Some(inter.clone());
    assert!(matches!(c.send(&w, s.clone()), Err(PiError::Security(_))));
    w.grant(PERM_BROADCAST_OPTION_INTERACTIVE, B);
    let rec4 = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("Z2"), 0, FIMM));
    s.id = Some(rec4);
    assert!(c.send(&w, s).is_ok());
}

#[test]
fn broadcast_result_extras_carry_only_the_launch_display() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let mut o = bundle_int(KEY_LAUNCH_DISPLAY_ID, 3);
    o.put_int("android.activity.something", 1);
    let mut s = send_req(rec, B);
    s.options = Some(o);
    let Some(Action::Broadcast(b)) = c.send(&w, s).unwrap().action else { panic!() };
    let e = b.result_extras.unwrap();
    assert_eq!(e.len(), 1);
    assert_eq!(e.get_int(KEY_LAUNCH_DISPLAY_ID), 3);
    // no options: no extras
    let Some(Action::Broadcast(b)) = c.send(&w, send_req(rec, B)).unwrap().action else { panic!() };
    assert!(b.result_extras.is_none());
}

// ---------------------------------------------------------------------------------------------------------------
// allowlist + background start privileges
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn allowlist_duration_for_a_token_becomes_a_temp_allowlist_with_a_tag() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("com.a.ACT"), 0, FIMM));
    c.set_allowlist_duration(rec, Some(99), 10_000, 0, 5, Some("because".into()));
    assert_eq!(c.allowlist_duration(rec, Some(99)).unwrap().duration, 10_000);
    // the sender must be a process we know and hold a permission
    let mut s = send_req(rec, B);
    s.allowlist_token = Some(99);
    assert!(c.send(&w, s.clone()).unwrap().temp_allowlist.is_none(), "no permission: nothing");
    w.grant(PERM_START_ACTIVITIES_FROM_BACKGROUND, B);
    let t = c.send(&w, s.clone()).unwrap().temp_allowlist.unwrap();
    assert_eq!((t.target_uid, t.calling_uid, t.calling_pid, t.duration, t.kind, t.reason_code), (A, B, 4242, 10_000, 0, 5));
    assert_eq!(t.reason, "setPendingIntentAllowlistDuration,reason:because,pendingintent:u0a2:com.a.ACT");
    // another token gets nothing; so does an unknown process
    let mut other = s.clone();
    other.allowlist_token = Some(100);
    assert!(c.send(&w, other).unwrap().temp_allowlist.is_none());
    w.no_process.borrow_mut().insert(4242);
    assert!(c.send(&w, s.clone()).unwrap().temp_allowlist.is_none());
    w.no_process.borrow_mut().clear();
    // an allowlist manager needs no permission
    let w2 = World::new();
    w2.allowlist_managers.borrow_mut().insert(4242);
    let rec2 = id(&get(&mut c, &w2, INTENT_SENDER_BROADCAST, explicit("com.a.ACT2"), 0, FIMM));
    c.set_allowlist_duration(rec2, Some(99), 5, 0, 0, None);
    let mut s2 = send_req(rec2, B);
    s2.allowlist_token = Some(99);
    assert!(c.send(&w2, s2).unwrap().temp_allowlist.is_some());
    // duration 0 removes the entry
    c.set_allowlist_duration(rec, Some(99), 0, 0, 0, None);
    assert!(c.allowlist_duration(rec, Some(99)).is_none());
}

#[test]
fn allowlist_tag_falls_back_to_component_then_safe_data() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.grant(PERM_CHANGE_DEVICE_IDLE_TEMP_WHITELIST, B);
    let rec = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, {
        let mut i = Intent::new();
        i.set_component(Some(comp("com.a", "com.a.Svc")));
        i
    }, 0, FIMM));
    c.set_allowlist_duration(rec, None, 1000, 0, 0, None);
    let t = c.send(&w, send_req(rec, B)).unwrap().temp_allowlist.unwrap();
    assert!(t.reason.ends_with("pendingintent:u0a2:com.a/.Svc"), "{}", t.reason);
    let rec2 = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, {
        let mut i = Intent::new();
        i.set_package(Some("com.a"));
        i.set_data(Some(Uri::parse("https://user:pw@example.com/secret/path?q=1")));
        i
    }, 0, FIMM));
    c.set_allowlist_duration(rec2, None, 1000, 0, 0, None);
    let t = c.send(&w, send_req(rec2, B)).unwrap().temp_allowlist.unwrap();
    assert!(t.reason.ends_with("pendingintent:u0a2:https://example.com/..."), "{}", t.reason);
}

#[test]
fn foreground_service_pending_intents_use_the_broadcast_options_allowlist() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    w.grant(PERM_START_FOREGROUND_SERVICES_FROM_BACKGROUND, B);
    let rec = id(&get(&mut c, &w, INTENT_SENDER_FOREGROUND_SERVICE, explicit("X"), 0, FIMM));
    let mut o = Bundle::new();
    o.put_long(rbabi_am::bcastopts::KEY_TEMPORARY_APP_ALLOWLIST_DURATION, 7000);
    o.put_int(rbabi_am::bcastopts::KEY_TEMPORARY_APP_ALLOWLIST_TYPE, 0);
    o.put_int(rbabi_am::bcastopts::KEY_TEMPORARY_APP_ALLOWLIST_REASON_CODE, 3);
    o.put_string(rbabi_am::bcastopts::KEY_TEMPORARY_APP_ALLOWLIST_REASON, "r");
    let mut s = send_req(rec, B);
    s.options = Some(o);
    let t = c.send(&w, s).unwrap().temp_allowlist.unwrap();
    assert_eq!((t.duration, t.reason_code, t.reason.as_str(), t.target_uid), (7000, 3, "r", A));
}

#[test]
fn clearing_bg_privileges_downgrades_an_fgs_allowlist() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    c.set_allowlist_duration(rec, Some(1), 100, TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_ALLOWED, 0, None);
    c.set_allow_bg_activity_starts(rec, 1, FLAG_ACTIVITY_SENDER | FLAG_BROADCAST_SENDER);
    c.clear_allow_bg_activity_starts(rec, 1);
    assert_eq!(c.allowlist_duration(rec, Some(1)).unwrap().kind, TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_NOT_ALLOWED);
    let mut s = send_req(rec, B);
    s.allowlist_token = Some(1);
    let Some(Action::Broadcast(b)) = c.send(&w, s).unwrap().action else { panic!() };
    assert_eq!(b.bal, Bal::None);
}

#[test]
fn bal_for_broadcasts_and_services_follows_token_foreground_and_sdk() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    let bal = |c: &mut PendingIntentController, w: &World, s: SendRequest| -> Bal {
        let Some(Action::Broadcast(b)) = c.send(w, s).unwrap().action else { panic!() };
        b.bal
    };
    // a background sender: nothing
    assert_eq!(bal(&mut c, &w, send_req(rec, B)), Bal::None);
    // a token the creator allowed
    c.set_allow_bg_activity_starts(rec, 5, FLAG_BROADCAST_SENDER);
    let mut s = send_req(rec, B);
    s.allowlist_token = Some(5);
    assert_eq!(bal(&mut c, &w, s), Bal::AllowBal);
    // the sender is in the foreground: the default depends on its target sdk (>T rescinds the activity start)
    w.foreground.borrow_mut().insert(B);
    assert_eq!(bal(&mut c, &w, send_req(rec, B)), Bal::AllowFgs);
    w.uid_sdk.borrow_mut().insert(B, 33);
    assert_eq!(bal(&mut c, &w, send_req(rec, B)), Bal::AllowBal);
    // an explicit denial from the sender
    let mut s = send_req(rec, B);
    s.options = Some(bundle_int(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_DENIED));
    assert_eq!(bal(&mut c, &w, s), Bal::None);
    // an explicit allow
    let mut s = send_req(rec, B);
    s.options = Some(bundle_int(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_ALLOWED));
    w.uid_sdk.borrow_mut().insert(B, 36);
    assert_eq!(bal(&mut c, &w, s), Bal::AllowBal);
    // root/system get ALLOW_FGS by default
    assert_eq!(default_bal(SYSTEM_UID, 36), Bal::AllowFgs);
    assert_eq!(default_bal(ROOT_UID, 20), Bal::AllowFgs);
}

#[test]
fn activity_bal_inputs_and_the_simplified_verdict() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, explicit("X"), 0, FIMM));
    let verdict = |c: &mut PendingIntentController, w: &World, s: SendRequest| -> ActivityBal {
        let Some(Action::StartActivity(a)) = c.send(w, s).unwrap().action else { panic!() };
        a.bal
    };
    let bg = verdict(&mut c, &w, send_req(rec, B));
    assert!(!bg.verdict && !bg.sender_foreground && !bg.creator_foreground);
    // the sender is visible
    w.foreground.borrow_mut().insert(B);
    assert!(verdict(&mut c, &w, send_req(rec, B)).verdict);
    w.foreground.borrow_mut().clear();
    // the creator is visible
    w.foreground.borrow_mut().insert(A);
    assert!(verdict(&mut c, &w, send_req(rec, B)).verdict);
    // ... unless the sender denied it
    let mut s = send_req(rec, B);
    s.options = Some(bundle_int(KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, MODE_BACKGROUND_ACTIVITY_START_DENIED));
    assert!(!verdict(&mut c, &w, s).verdict);
    w.foreground.borrow_mut().clear();
    // the shell and the system are always allowed; so is a creator-granted token
    assert!(verdict(&mut c, &w, send_req(rec, SHELL_UID)).verdict);
    c.set_allow_bg_activity_starts(rec, 8, FLAG_ACTIVITY_SENDER);
    let mut s = send_req(rec, B);
    s.allowlist_token = Some(8);
    let b = verdict(&mut c, &w, s);
    assert!(b.allowed_by_token && b.verdict);
    // a PendingIntent created by the system for an app
    let sysrec = id(&c.get_intent_sender(&w, GetRequest::new(INTENT_SENDER_ACTIVITY, "com.a", SYSTEM_UID, explicit("S"), FIMM)).unwrap());
    assert!(verdict(&mut c, &w, send_req(sysrec, B)).verdict);
}

// ---------------------------------------------------------------------------------------------------------------
// queries
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn info_and_type_queries() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let act = id(&get(&mut c, &w, INTENT_SENDER_ACTIVITY, explicit("A"), 0, FIMM));
    let bc = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("B"), 0, FLAG_MUTABLE));
    let svc = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, explicit("S"), 0, FIMM));
    let fgs = id(&get(&mut c, &w, INTENT_SENDER_FOREGROUND_SERVICE, explicit("F"), 0, FIMM));
    assert!(c.is_activity(act) && !c.is_activity(bc));
    assert!(c.is_broadcast(bc) && c.is_service(svc) && c.is_foreground_service(fgs));
    let i = c.info(bc).unwrap();
    assert_eq!((i.package.as_str(), i.uid, i.kind, i.flags & FLAG_IMMUTABLE), ("com.a", A, INTENT_SENDER_BROADCAST, 0));
    assert_eq!(c.info(act).unwrap().flags & FLAG_IMMUTABLE, FLAG_IMMUTABLE);
    assert!(c.info(PiId(999)).is_none());
}

#[test]
fn targeted_to_package_follows_the_java_rule() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    // component only: true; package only: true; both: false
    let comp_only = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    assert!(c.is_targeted_to_package(comp_only));
    let mut p = Intent::with_action("P");
    p.set_package(Some("com.a"));
    let pkg_only = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, p, 0, FIMM));
    assert!(c.is_targeted_to_package(pkg_only));
    let mut both = explicit("Both");
    both.set_package(Some("com.a"));
    let both = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, both, 0, FIMM));
    assert!(!c.is_targeted_to_package(both));
    assert!(!c.is_targeted_to_package(PiId(1234)));
}

#[test]
fn tag_and_intent_queries() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let with_action = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("com.a.ACT"), 0, FIMM));
    assert_eq!(c.tag_for(with_action, Some("pfx:")).as_deref(), Some("pfx:com.a.ACT"));
    assert_eq!(c.tag_for(with_action, None).as_deref(), Some("com.a.ACT"));
    let comp_only = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, {
        let mut i = Intent::new();
        i.set_component(Some(comp("com.a", "com.a.Foo")));
        i
    }, 0, FIMM));
    assert_eq!(c.tag_for(comp_only, None).as_deref(), Some("com.a/.Foo"));
    let nothing = id(&get(&mut c, &w, INTENT_SENDER_SERVICE, {
        let mut i = Intent::new();
        i.set_package(Some("com.a"));
        i
    }, 0, FIMM));
    assert_eq!(c.tag_for(nothing, Some("t=")).as_deref(), Some("t=?"));
    // getIntentForIntentSender returns a copy
    let mut copy = c.intent_for(with_action).unwrap();
    copy.set_action(Some("changed"));
    assert_eq!(c.intent_for(with_action).unwrap().action.as_deref(), Some("com.a.ACT"));
    // query view for queryIntentComponentsForIntentSender
    let (kind, intent, rt, user, uid) = c.query_view(with_action).unwrap();
    assert_eq!((kind, intent.action.as_deref(), rt, user, uid), (INTENT_SENDER_BROADCAST, Some("com.a.ACT"), None, 0, A));
}

#[test]
fn a_unsent_plan_for_an_unknown_kind_has_no_action() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let mut r = GetRequest::new(99, "com.a", A, explicit("X"), FIMM);
    r.request_code = 1;
    let rec = id(&c.get_intent_sender(&w, r).unwrap());
    let plan = c.send(&w, send_req(rec, B)).unwrap();
    assert!(plan.action.is_none() && !plan.canceled);
}

#[test]
fn sending_without_a_target_is_a_null_pointer() {
    let (mut c, w) = (PendingIntentController::default(), World::new());
    assert!(matches!(c.send(&w, SendRequest::default()), Err(PiError::NullPointer(_))));
}

#[test]
fn creator_survives_nothing_but_the_record_does_not_depend_on_the_creator_process() {
    // The core knows no process of the creator at all: a record is usable by anyone who holds it, whatever happened to the
    // process that created it (Android semantics).
    let (mut c, w) = (PendingIntentController::default(), World::new());
    let rec = id(&get(&mut c, &w, INTENT_SENDER_BROADCAST, explicit("X"), 0, FIMM));
    w.no_process.borrow_mut().insert(1); // "the creator died"
    assert!(c.send(&w, send_req(rec, B)).unwrap().action.is_some());
    assert!(c.send(&w, send_req(rec, B)).unwrap().action.is_some(), "and it can be sent again");
}
