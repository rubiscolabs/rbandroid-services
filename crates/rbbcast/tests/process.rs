//! Process start/death, timeouts and ANRs, parallelism limits, scheduling delays, deferral,
//! replace-pending and delivery groups.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;

const INC: u32 = flags::FLAG_RECEIVER_INCLUDE_BACKGROUND;

fn manifest_world(n: usize) -> World {
    let mut w = World::new();
    for i in 0..n {
        let pkg = format!("com.m{}", i);
        w.env.pkg_uid.insert(pkg.clone(), 10100 + i as i32);
        w.env.receivers.push(recv(&pkg, &format!("{}.R", pkg), 10100 + i as i32, "N"));
        w.env.receivers.push(recv(&pkg, &format!("{}.R", pkg), 10100 + i as i32, "F"));
        w.env.receivers.push(recv(&pkg, &format!("{}.R", pkg), 10100 + i as i32, "M"));
        w.spawnable(&pkg, 600 + i as i32, 10100 + i as i32);
    }
    w
}

#[test]
fn manifest_receiver_in_a_dead_process_starts_it_then_delivers() {
    let mut w = manifest_world(1);
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.starts().len(), 1);
    let s = &w.starts()[0];
    assert_eq!((s.process_name.as_str(), s.uid), ("com.m0", 10100));
    assert_eq!(s.component, ComponentName::new("com.m0", "com.m0.R"));
    assert!(s.intent_flags & flags::FLAG_FROM_BACKGROUND != 0);
    assert_eq!(s.intent_action.as_deref(), Some("N"));
    assert!(w.manifest().is_empty(), "nothing is delivered until the process has attached");
    let t = w.attach(600, 10100, "com.m0");
    assert_eq!(w.manifest().len(), 1);
    assert_eq!(w.manifest()[0].pid, 600);
    w.finish(t);
    assert!(w.b.is_idle());
}

#[test]
fn only_one_process_is_cold_started_at_a_time() {
    let mut w = manifest_world(3);
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.starts().len(), 1, "single cold start slot");
    let first = w.starts()[0].process_name.clone();
    // the first one attaches and finishes: the next cold start is requested
    let idx: usize = first[5..].parse().unwrap();
    let t = w.attach(600 + idx as i32, 10100 + idx as i32, &first);
    assert_eq!(w.starts().len(), 2, "slot is free as soon as the first process attached");
    w.finish(t);
    w.drive();
    assert_eq!(w.starts().len(), 3);
    assert_eq!(w.manifest().len(), 3);
}

#[test]
fn registered_receivers_of_a_cold_process_are_skipped() {
    // a pending delivery to a registered receiver whose process died must not start the process
    let mut w = manifest_world(1);
    let t = w.attach(600, 10100, "com.m0");
    let (_, _) = w.register(t, "com.m0", flt("Y"));
    w.send_system(Intent::new("N").with_flags(INC)); // keeps the queue busy
    w.send_system(Intent::new("Y"));
    w.die(600);
    w.advance(500);
    assert!(w.starts().is_empty() || w.starts().iter().all(|s| s.intent_action.as_deref() != Some("Y")));
    assert!(w.registered().is_empty());
    assert!(w.skipped().iter().any(|s| matches!(s.receiver, ReceiverDesc::Registered { .. })));
}

#[test]
fn failed_process_start_retries_once_then_fails_the_receiver() {
    let mut w = manifest_world(1);
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.starts().len(), 1);
    let e = w.b.process_start_failed(&w.env, w.now, "com.m0", 10100);
    w.push(e);
    assert_eq!(w.starts().len(), 2, "re-enqueued once and retried");
    let e = w.b.process_start_failed(&w.env, w.now, "com.m0", 10100);
    w.push(e);
    assert_eq!(w.starts().len(), 2, "second failure is final");
    assert!(w.skipped().iter().any(|s| s.reason.contains("failure")));
    assert!(w.b.is_idle());
}

#[test]
fn abandoned_cold_start_is_dropped_after_five_minutes() {
    let mut w = manifest_world(1);
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.starts().len(), 1);
    w.advance(299_000);
    assert!(w.log.iter().all(|e| !matches!(e, Effect::ColdStartAbandoned { .. })));
    assert!(w.b.next_wakeup().is_some());
    w.advance(2_000);
    assert!(w.log.iter().any(|e| matches!(e, Effect::ColdStartAbandoned { .. })));
    assert_eq!(w.starts().len(), 2, "the broadcast is retried");
}

#[test]
fn death_of_the_receiving_process_fails_that_receiver_and_the_ordered_chain_continues() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    w.register(a, "com.a", flt("X").priority(2));
    let (rb, _) = w.register(b, "com.b", flt("X").priority(1));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered().result_to(4, None)).unwrap();
    assert_eq!(w.registered().len(), 1);
    w.die(100);
    assert_eq!(w.registered_order().last(), Some(&rb), "next receiver is reached");
    assert!(w.skipped().iter().any(|s| s.reason.starts_with("failure")));
    w.finish(b);
    assert_eq!(w.finished_bcasts().len(), 1);
}

#[test]
fn dying_process_loses_its_registered_receivers() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X"));
    assert_eq!(w.b.registered_receiver_count(), 1);
    w.die(100);
    assert_eq!(w.b.registered_receiver_count(), 0);
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert!(w.registered().is_empty());
    assert!(w.b.is_idle());
}

#[test]
fn pending_manifest_deliveries_survive_the_death_of_the_process_that_was_busy() {
    let mut w = manifest_world(1);
    let t = w.attach(600, 10100, "com.m0");
    w.send_system(Intent::new("N").with_flags(INC));
    w.send_system(Intent::new("M").with_flags(INC));
    assert_eq!(w.manifest().len(), 1);
    let _ = t;
    w.die(600);
    // "N" failed; "M" is still queued and cold-starts a new process
    assert_eq!(w.starts().len(), 1);
    assert_eq!(w.starts()[0].intent_action.as_deref(), Some("M"));
    let t2 = w.attach(601, 10100, "com.m0");
    assert_eq!(w.manifest().len(), 2);
    w.finish(t2);
    assert!(w.b.is_idle());
}

#[test]
fn pid_reuse_cannot_receive_deliveries_meant_for_a_previous_incarnation() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X"));
    w.die(100);
    let a2 = w.attach(101, APP1, "com.a");
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert!(w.registered().is_empty(), "the new process never registered");
    let (r2, _) = w.register(a2, "com.a", flt("X"));
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert_eq!(w.registered_order(), vec![r2]);
}

// ---------------------------------------------------------------- timeouts

fn ordered_one(w: &mut World, fg: bool) -> (u64, u64) {
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    w.register(a, "com.a", flt("X").priority(2));
    w.register(b, "com.b", flt("X").priority(1));
    let mut i = Intent::new("X");
    if fg {
        i.flags |= flags::FLAG_RECEIVER_FOREGROUND;
    }
    w.send(BroadcastArgs::new(i, SYSTEM_UID, 0).ordered()).unwrap();
    (a, b)
}

#[test]
fn foreground_receivers_time_out_after_10_seconds() {
    let mut w = World::new();
    let (_a, _b) = ordered_one(&mut w, true);
    w.advance(9_999);
    assert!(w.anrs().is_empty());
    w.advance(1);
    let anrs = w.anrs();
    assert_eq!(anrs.len(), 1);
    assert_eq!((anrs[0].pid, anrs[0].timeout_ms, anrs[0].foreground), (100, 10_000, true));
    assert_eq!(anrs[0].package, "com.a");
    assert_eq!(anrs[0].intent_action.as_deref(), Some("X"));
    // the ordered broadcast moves on to the next receiver
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn background_receivers_time_out_after_60_seconds() {
    let mut w = World::new();
    ordered_one(&mut w, false);
    w.advance(59_999);
    assert!(w.anrs().is_empty());
    w.advance(1);
    assert_eq!(w.anrs()[0].timeout_ms, 60_000);
    assert!(!w.anrs()[0].foreground);
    assert_eq!(w.b.stats().timeouts, 1);
}

#[test]
fn manifest_receiver_timeout_names_the_component_class() {
    let mut w = manifest_world(1);
    let _t = w.attach(600, 10100, "com.m0");
    w.send_system(Intent::new("N").with_flags(INC));
    w.advance(60_000);
    let a = &w.anrs()[0];
    assert_eq!(a.class_name.as_deref(), Some("com.m0.R"));
    assert_eq!(a.uid, 10100);
}

#[test]
fn finishing_in_time_cancels_the_timer() {
    let mut w = World::new();
    let (a, b) = ordered_one(&mut w, true);
    w.advance(5_000);
    w.finish(a);
    w.advance(9_000);
    assert!(w.anrs().is_empty(), "second receiver started at 5s: its own 10s are not up yet");
    w.finish(b);
    w.advance(120_000);
    assert!(w.anrs().is_empty());
}

#[test]
fn debugging_processes_never_get_an_anr_but_the_receiver_still_times_out() {
    let mut w = World::new();
    ordered_one(&mut w, true);
    let st = ProcessState { debugging: true, ..Default::default() };
    let e = w.b.set_process_state(&w.env, w.now, 100, st);
    w.push(e);
    w.advance(10_000);
    assert!(w.anrs().is_empty());
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn unordered_assumed_delivery_has_no_timer() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X"));
    w.send_system(Intent::new("X"));
    w.advance(600_000);
    assert!(w.anrs().is_empty());
}

#[test]
fn pre_boot_completed_is_exempt_from_timeouts() {
    let mut w = World::new();
    let a = w.attach(100, SYSTEM_UID, "system");
    w.register_with(a, "system", flt(actions::PRE_BOOT_COMPLETED).priority(1), |r| r).1.unwrap();
    w.send(BroadcastArgs::new(Intent::new(actions::PRE_BOOT_COMPLETED).with_flags(flags::FLAG_RECEIVER_FOREGROUND), SYSTEM_UID, 0).ordered()).unwrap();
    w.advance(600_000);
    assert!(w.anrs().is_empty());
}

// ---------------------------------------------------------------- parallelism

#[test]
fn at_most_four_process_queues_run_at_once_plus_one_extra_for_urgent_work() {
    let mut w = manifest_world(6);
    for i in 0..6 {
        w.attach(600 + i, 10100 + i, &format!("com.m{}", i));
    }
    // N goes to every process: four run, two wait
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.manifest().len(), 4);
    assert_eq!(w.b.running_queues(), 4);
    // an urgent (foreground) broadcast gets the extra slot even though 4 are running
    w.send_system(Intent::new("F").with_flags(INC | flags::FLAG_RECEIVER_FOREGROUND));
    assert!(w.manifest().iter().any(|d| d.intent.action.as_deref() == Some("F")), "urgent uses the 5th slot");
    // finishing one of the first four lets a waiting process in
    let first = w.manifest()[0].app_thread.0;
    w.finish(first);
    assert!(w.manifest().len() >= 6);
}

#[test]
fn queues_of_one_process_never_run_two_receivers_at_once() {
    let mut w = manifest_world(1);
    let t = w.attach(600, 10100, "com.m0");
    for _ in 0..5 {
        w.send_system(Intent::new("N").with_flags(INC));
    }
    for k in 1..=5 {
        assert_eq!(w.manifest().len(), k);
        w.finish(t);
    }
    assert_eq!(w.manifest().len(), 5);
}

#[test]
fn a_running_process_is_retired_after_16_deliveries_to_let_others_in() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X"));
    for _ in 0..40 {
        w.send_system(Intent::new("X"));
    }
    w.advance(500);
    assert_eq!(w.registered().len(), 40, "retired queues are promoted again until drained");
}

// ---------------------------------------------------------------- scheduling delays

#[test]
fn core_uids_are_not_delayed_normal_apps_wait_500ms_and_foreground_apps_do_not() {
    let mut w = World::new();
    let s = w.attach(10, SYSTEM_UID, "system");
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    w.register(s, "system", flt("X")).1.unwrap();
    w.register(a, "com.a", flt("X")).1.unwrap();
    w.register(b, "com.b", flt("X")).1.unwrap();
    let e = w.b.set_process_state(&w.env, w.now, 200, ProcessState { uid_foreground: true, ..Default::default() });
    w.push(e);
    w.send_system(Intent::new("X"));
    let now: Vec<i32> = w.registered().iter().map(|d| d.pid).collect();
    assert!(now.contains(&10) && now.contains(&200) && !now.contains(&100), "{:?}", now);
    w.advance(499);
    assert_eq!(w.registered().len(), 2);
    w.advance(1);
    assert_eq!(w.registered().len(), 3);
}

#[test]
fn foreground_flag_removes_the_delay() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X")).1.unwrap();
    w.send_system(Intent::new("X").with_flags(flags::FLAG_RECEIVER_FOREGROUND));
    assert_eq!(w.registered().len(), 1);
}

#[test]
fn cached_processes_wait_two_minutes_unless_the_broadcast_is_deferrable_or_urgent() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X")).1.unwrap();
    let e = w.b.set_process_state(&w.env, w.now, 100, ProcessState { freezable: true, ..Default::default() });
    w.push(e);
    w.send(BroadcastArgs::new(Intent::new("X"), APP2, 5)).unwrap();
    w.advance(119_999);
    assert!(w.registered().is_empty());
    w.advance(1);
    assert_eq!(w.registered().len(), 1);
    // an urgent broadcast is not held back
    w.send_system(Intent::new("X").with_flags(flags::FLAG_RECEIVER_FOREGROUND));
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn deferred_until_active_broadcasts_wait_for_the_process_and_do_not_block_the_final_receiver() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    let e = w.b.set_process_state(&w.env, w.now, 100, ProcessState { freezable: true, ..Default::default() });
    w.push(e);
    // unordered with resultTo from the system: deferrable
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).result_to(9, None)).unwrap();
    w.advance(1_000_000);
    assert!(w.registered().is_empty(), "nothing is delivered to a cached process");
    assert_eq!(w.finished_bcasts().len(), 1, "deferred receivers count as beyond: resultTo is not held up");
    // the app becomes active: the deferred delivery is made
    let e = w.b.set_process_state(&w.env, w.now, 100, ProcessState::default());
    w.push(e);
    w.advance(1);
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn persistent_and_instrumented_processes_bypass_delays() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    w.register(a, "com.a", flt("X")).1.unwrap();
    w.register(b, "com.b", flt("X")).1.unwrap();
    for (pid, st) in [
        (100, ProcessState { persistent: true, ..Default::default() }),
        (200, ProcessState { instrumented: true, ..Default::default() }),
    ] {
        let e = w.b.set_process_state(&w.env, w.now, pid, st);
        w.push(e);
    }
    w.send_system(Intent::new("X"));
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn too_many_pending_broadcasts_bypass_the_delay() {
    let mut w = World::new();
    w.b.config_mut().max_pending_broadcasts = 3;
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "B"));
    w.spawnable("com.a", 100, APP1);
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X")).1.unwrap();
    // keep the process busy with a manifest broadcast so X piles up
    w.send_system(Intent::new("B").with_flags(INC));
    for _ in 0..2 {
        w.send_system(Intent::new("X"));
    }
    assert_eq!(w.registered().len(), 0);
    w.send_system(Intent::new("X"));
    w.finish(a);
    assert_eq!(w.registered().len(), 3);
}

// ---------------------------------------------------------------- replace pending / groups

fn busy_app(w: &mut World) -> (u64, u64) {
    w.env.receivers.push(recv("com.a", "com.a.B", APP1, "B"));
    let a = w.attach(100, APP1, "com.a");
    let (r, _) = w.register(a, "com.a", flt("R"));
    w.send_system(Intent::new("B").with_flags(INC));
    assert_eq!(w.manifest().len(), 1, "the process is now busy");
    (a, r)
}

#[test]
fn replace_pending_collapses_queued_copies_into_the_newest() {
    let mut w = World::new();
    let (a, r) = busy_app(&mut w);
    for seq in 1..=3 {
        w.send_system(Intent::new("R").with_flags(flags::FLAG_RECEIVER_REPLACE_PENDING).with_extra("seq", Value::Int(seq)));
    }
    w.finish(a);
    let got: Vec<i32> = w.registered().iter().map(|d| d.intent.get_int_extra("seq", 0)).collect();
    assert_eq!(got, vec![3]);
    assert_eq!(w.registered_order(), vec![r]);
    assert_eq!(w.skipped().iter().filter(|s| s.reason.contains("SkipAndCanceled")).count(), 2);
}

#[test]
fn without_the_flag_every_copy_is_delivered_in_order() {
    let mut w = World::new();
    let (a, _) = busy_app(&mut w);
    for seq in 1..=3 {
        w.send_system(Intent::new("R").with_extra("seq", Value::Int(seq)));
    }
    w.finish(a);
    let got: Vec<i32> = w.registered().iter().map(|d| d.intent.get_int_extra("seq", 0)).collect();
    assert_eq!(got, vec![1, 2, 3]);
}

#[test]
fn replace_pending_only_replaces_broadcasts_from_the_same_sender_and_user() {
    let mut w = World::new();
    let (a, _) = busy_app(&mut w);
    let flag = flags::FLAG_RECEIVER_REPLACE_PENDING;
    w.send(BroadcastArgs::new(Intent::new("R").with_flags(flag).with_extra("seq", Value::Int(1)), SYSTEM_UID, 0)).unwrap();
    w.send(BroadcastArgs::new(Intent::new("R").with_flags(flag).with_extra("seq", Value::Int(2)), 1001, 0)).unwrap();
    w.finish(a);
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn most_recent_delivery_group_policy_drops_older_pending_broadcasts_with_the_same_key() {
    let mut w = World::new();
    let (a, _) = busy_app(&mut w);
    let mut o = BroadcastOptions::default();
    o.delivery_group_policy = options::DELIVERY_GROUP_POLICY_MOST_RECENT;
    o.delivery_group_namespace = Some("ns".into());
    o.delivery_group_key = Some("k".into());
    for seq in 1..=3 {
        w.send(
            BroadcastArgs::new(Intent::new("R").with_extra("seq", Value::Int(seq)), SYSTEM_UID, 0).options(o.clone()),
        )
        .unwrap();
    }
    w.finish(a);
    let got: Vec<i32> = w.registered().iter().map(|d| d.intent.get_int_extra("seq", 0)).collect();
    assert_eq!(got, vec![3]);
}

#[test]
fn unregistering_does_not_recall_queued_deliveries_but_stops_new_ones() {
    let mut w = World::new();
    let (a, r) = busy_app(&mut w);
    w.send_system(Intent::new("R"));
    let e = w.b.unregister_receiver(&w.env, w.now, BinderId(r));
    w.push(e);
    w.finish(a);
    assert_eq!(w.registered().len(), 1, "already queued: the app sees a forgotten receiver and ignores it");
    w.send_system(Intent::new("R"));
    w.advance(500);
    assert_eq!(w.registered().len(), 1);
}

#[test]
fn cleanup_of_a_disabled_package_skips_its_pending_manifest_deliveries() {
    let mut w = manifest_world(1);
    let _t = w.attach(600, 10100, "com.m0");
    w.send_system(Intent::new("N").with_flags(INC));
    w.send_system(Intent::new("M").with_flags(INC));
    w.send_system(Intent::new("M").with_flags(INC));
    assert_eq!(w.manifest().len(), 1);
    let e = w.b.cleanup_disabled_package_receivers(&w.env, w.now, Some("com.m0"), None, 0);
    w.push(e);
    assert_eq!(w.skipped().len(), 2);
    assert_eq!(w.b.pending_receivers(), 1, "only the active one remains");
}

#[test]
fn package_change_invalidates_the_manifest_index() {
    let mut w = manifest_world(1);
    w.attach(600, 10100, "com.m0");
    w.send_system(Intent::new("N").with_flags(INC));
    assert_eq!(w.manifest().len(), 1);
    // the app is disabled/removed from the roster
    w.env.receivers.clear();
    w.send_system(Intent::new("M").with_flags(INC));
    assert_eq!(w.b.pending_receivers(), 2, "stale index still lists it: queued behind the active N");
    w.b.package_changed(None);
    w.send_system(Intent::new("M").with_flags(INC));
    assert_eq!(w.b.pending_receivers(), 2, "refreshed index has no receiver for it: nothing more queued");
}

#[test]
fn next_wakeup_tracks_delays_and_timeouts() {
    let mut w = World::new();
    assert_eq!(w.b.next_wakeup(), None);
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X")).1.unwrap();
    w.send_system(Intent::new("X"));
    assert_eq!(w.b.next_wakeup(), Some(w.now + 500));
    w.advance(500);
    assert_eq!(w.b.next_wakeup(), None);
    w.register(a, "com.a", flt("Y").priority(1)).1.unwrap();
    w.send(BroadcastArgs::new(Intent::new("Y").with_flags(flags::FLAG_RECEIVER_FOREGROUND), SYSTEM_UID, 0).ordered()).unwrap();
    assert_eq!(w.b.next_wakeup(), Some(w.now + 10_000));
}

#[test]
fn receivers_that_opted_out_of_scoped_priorities_wait_for_higher_priority_tranches() {
    // LIMIT_PRIORITY_SCOPE disabled for an app: its priority still orders it after higher ones,
    // even in an unordered broadcast (BroadcastRecord.calculateBlockedUntilBeyondCount).
    let mut w = World::new();
    w.env.receivers.push(ReceiverInfo::new("com.a", "com.a.R", APP1).filter(flt("X").priority(10)));
    let mut legacy = ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt("X").priority(5));
    legacy.limit_priority_scope = false;
    w.env.receivers.push(legacy);
    let ta = w.attach(100, APP1, "com.a");
    let tb = w.attach(200, APP2, "com.b");
    w.send_system(Intent::new("X").with_flags(INC));
    assert_eq!(w.manifest_order(), vec!["com.a/.R"]);
    w.finish(ta);
    assert_eq!(w.manifest_order(), vec!["com.a/.R", "com.b/.R"]);
    w.finish(tb);
    assert!(w.b.is_idle());
}

#[test]
fn unordered_broadcasts_with_scoped_priorities_deliver_in_parallel() {
    let mut w = World::new();
    w.env.receivers.push(ReceiverInfo::new("com.a", "com.a.R", APP1).filter(flt("X").priority(10)));
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt("X").priority(5)));
    w.attach(100, APP1, "com.a");
    w.attach(200, APP2, "com.b");
    w.send_system(Intent::new("X").with_flags(INC));
    assert_eq!(w.manifest().len(), 2, "priority only orders receivers inside one process by default");
}
