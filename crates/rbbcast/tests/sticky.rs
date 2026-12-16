//! Sticky broadcasts: storage, replay to new registrants, removal, permissions.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;

fn sticky_sender(w: &mut World, uid: i32, pid: i32, thread: u64, pkg: &str, i: Intent) -> Result<i32, BcastError> {
    w.send(BroadcastArgs::new(i, uid, pid).from_app(thread, pkg).sticky())
}

#[test]
fn sending_sticky_requires_broadcast_sticky() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let e = sticky_sender(&mut w, APP1, 100, a, "com.a", Intent::new("S")).unwrap_err();
    assert!(e.is_security());
    w.env.grant(APP1, perm::BROADCAST_STICKY);
    assert_eq!(sticky_sender(&mut w, APP1, 100, a, "com.a", Intent::new("S")).unwrap(), 0);
    assert_eq!(w.b.sticky_broadcasts("S", 0).len(), 1);
}

#[test]
fn new_registrants_get_the_sticky_replayed_and_returned() {
    let mut w = World::new();
    w.send(BroadcastArgs::new(Intent::new("S").with_extra("v", Value::Int(7)), SYSTEM_UID, 0).sticky()).unwrap();
    let a = w.attach(100, APP1, "com.a");
    let (ra, r) = w.register(a, "com.a", flt("S"));
    let ret = r.unwrap().expect("registerReceiver returns the sticky intent");
    assert_eq!(ret.get_int_extra("v", 0), 7);
    w.advance(500);
    let d = w.registered();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].receiver.0, ra);
    assert!(d[0].sticky, "initial sticky replay is flagged to the app");
    assert_eq!(d[0].intent.get_int_extra("v", 0), 7);
}

#[test]
fn live_receivers_get_a_sticky_broadcast_like_any_other() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("S"));
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky()).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
    assert!(!w.registered()[0].sticky);
}

#[test]
fn registering_without_a_receiver_only_reads_the_sticky() {
    let mut w = World::new();
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky()).unwrap();
    let a = w.attach(100, APP1, "com.a");
    let mut args = RegisterArgs::new(a, "com.a", 1, flt("S"));
    args.receiver = None;
    args.flags = 0;
    let o = w.b.register_receiver(&w.env, w.now, args).unwrap();
    assert!(o.value.is_some());
    assert_eq!(w.b.registered_receiver_count(), 0);
    w.advance(500);
    assert!(w.registered().is_empty());
}

#[test]
fn only_filter_matching_stickies_are_replayed() {
    let mut w = World::new();
    w.send(BroadcastArgs::new(Intent::new("S").with_data("http://a/x"), SYSTEM_UID, 0).sticky()).unwrap();
    w.send(BroadcastArgs::new(Intent::new("S").with_data("ftp://a/x"), SYSTEM_UID, 0).sticky()).unwrap();
    let a = w.attach(100, APP1, "com.a");
    let (_, r) = w.register(a, "com.a", flt("S").scheme("ftp"));
    let got = r.unwrap().unwrap();
    assert_eq!(got.data.unwrap().scheme.as_deref(), Some("ftp"));
    w.advance(500);
    assert_eq!(w.registered().len(), 1);
    // a filter for another action gets nothing
    let (_, r) = w.register(a, "com.a", flt("T"));
    assert_eq!(r.unwrap(), None);
}

#[test]
fn a_new_sticky_replaces_the_old_one_with_the_same_filter_identity() {
    let mut w = World::new();
    for v in 1..=3 {
        w.send(BroadcastArgs::new(Intent::new("S").with_extra("v", Value::Int(v)), SYSTEM_UID, 0).sticky()).unwrap();
    }
    assert_eq!(w.b.sticky_broadcasts("S", 0).len(), 1);
    assert_eq!(w.b.sticky_broadcasts("S", 0)[0].get_int_extra("v", 0), 3);
    // a different data URI is a different sticky
    w.send(BroadcastArgs::new(Intent::new("S").with_data("x:y"), SYSTEM_UID, 0).sticky()).unwrap();
    assert_eq!(w.b.sticky_broadcasts("S", 0).len(), 2);
}

#[test]
fn remove_sticky_needs_the_permission_and_forgets_it() {
    let mut w = World::new();
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky()).unwrap();
    let e = w.b.unbroadcast_intent(&w.env, 100, APP1, &Intent::new("S"), None, 0).unwrap_err();
    assert!(e.is_security());
    w.env.grant(APP1, perm::BROADCAST_STICKY);
    w.b.unbroadcast_intent(&w.env, 100, APP1, &Intent::new("S"), None, 0).unwrap();
    assert!(w.b.sticky_broadcasts("S", 0).is_empty());
    let a = w.attach(100, APP1, "com.a");
    let (_, r) = w.register(a, "com.a", flt("S"));
    assert_eq!(r.unwrap(), None);
}

#[test]
fn sticky_cannot_carry_a_required_permission_or_a_component() {
    let mut w = World::new();
    let r = w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky().require("P").ordered().result_to(2, None)).unwrap();
    assert_eq!(r, ret::BROADCAST_STICKY_CANT_HAVE_PERMISSION);
    assert!(w.b.sticky_broadcasts("S", 0).is_empty());
    assert!(w.finished_bcasts()[0].canceled);
    let e = w.send(BroadcastArgs::new(Intent::new("S").with_component("com.a", "com.a.R"), SYSTEM_UID, 0).sticky()).unwrap_err();
    assert!(e.is_security());
}

#[test]
fn sticky_for_one_user_cannot_conflict_with_a_global_one() {
    let mut w = World::new();
    w.env.users.insert(10, UserState { running: true, unlocked: true });
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky().user(USER_ALL)).unwrap();
    let e = w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky().user(10)).unwrap_err();
    assert!(matches!(e, BcastError::IllegalArgument(_)));
    // user-all stickies are replayed to registrants of any user
    let a = w.attach(100, APP1, "com.a");
    assert!(w.register(a, "com.a", flt("S")).1.unwrap().is_some());
}

#[test]
fn removing_a_user_drops_its_stickies() {
    let mut w = World::new();
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky()).unwrap();
    w.b.remove_sticky_broadcasts_for_user(0);
    assert!(w.b.sticky_broadcasts("S", 0).is_empty());
}

#[test]
fn sticky_replay_to_a_not_exported_registrant_only_for_the_original_sender_or_system() {
    let mut w = World::new();
    w.env.grant(APP2, perm::BROADCAST_STICKY);
    let b = w.attach(200, APP2, "com.b");
    sticky_sender(&mut w, APP2, 200, b, "com.b", Intent::new("S")).unwrap();
    // com.a registers NOT_EXPORTED: it is not the sender: nothing returned or delivered
    let a = w.attach(100, APP1, "com.a");
    let (_, r) = w.register_with(a, "com.a", flt("S"), |r| r.flags(receiver_flags::RECEIVER_NOT_EXPORTED));
    assert_eq!(r.unwrap(), None);
    w.advance(500);
    assert!(w.registered().is_empty());
    // com.b registers NOT_EXPORTED itself: it was the sender, so it gets it
    let (_, r) = w.register_with(b, "com.b", flt("S"), |r| r.flags(receiver_flags::RECEIVER_NOT_EXPORTED));
    assert!(r.unwrap().is_some());
    w.advance(500);
    assert_eq!(w.registered().len(), 1);
}

#[test]
fn sticky_send_does_not_reach_not_exported_receivers() {
    // BroadcastRecord for a sticky send has originalStickyCallingUid=-1: unexported never matches
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register_with(a, "com.a", flt("S"), |r| r.flags(receiver_flags::RECEIVER_NOT_EXPORTED)).1.unwrap();
    w.send(BroadcastArgs::new(Intent::new("S"), SYSTEM_UID, 0).sticky()).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("Exported Denial")));
}
