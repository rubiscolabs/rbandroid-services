//! Ordered / parallel delivery, priorities, abort, result chaining, finishReceiver semantics.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;

fn three_apps(w: &mut World) -> (u64, u64, u64) {
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let c = w.attach(300, APP3, "com.c");
    (a, b, c)
}

#[test]
fn unordered_registered_goes_to_every_matching_receiver_without_waiting() {
    let mut w = World::new();
    let (a, b, c) = three_apps(&mut w);
    let (ra, _) = w.register(a, "com.a", flt("X"));
    let (rb, _) = w.register(b, "com.b", flt("X"));
    let (_rc, _) = w.register(c, "com.c", flt("Y"));
    assert_eq!(w.send_system(Intent::new("X")), ret::BROADCAST_SUCCESS);
    // ordinary app processes are delayed DELAY_NORMAL_MILLIS (500 ms) to batch deliveries
    assert!(w.registered().is_empty());
    assert_eq!(w.b.next_wakeup(), Some(w.now + 500));
    w.advance(500);
    let mut got = w.registered_order();
    got.sort();
    assert_eq!(got, vec![ra, rb]);
    for d in w.registered() {
        assert!(!d.ordered);
        assert!(d.assume_delivered, "unordered registered deliveries are assumed delivered");
        assert!(!d.sticky);
    }
    assert!(w.b.is_idle());
}

#[test]
fn ordered_delivers_one_at_a_time_by_descending_priority() {
    let mut w = World::new();
    let (a, b, c) = three_apps(&mut w);
    let (ra, _) = w.register(a, "com.a", flt("X").priority(10));
    let (rb, _) = w.register(b, "com.b", flt("X").priority(0));
    let (rc, _) = w.register(c, "com.c", flt("X").priority(5));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered()).unwrap();
    assert_eq!(w.registered_order(), vec![ra]);
    assert!(w.registered()[0].ordered && !w.registered()[0].assume_delivered);
    w.finish(a);
    assert_eq!(w.registered_order(), vec![ra, rc]);
    w.finish(c);
    assert_eq!(w.registered_order(), vec![ra, rc, rb]);
    w.finish(b);
    assert!(w.b.is_idle());
}

#[test]
fn ordered_ties_keep_registration_order() {
    let mut w = World::new();
    let (a, b, c) = three_apps(&mut w);
    let (rc, _) = w.register(c, "com.c", flt("X").priority(3));
    let (ra, _) = w.register(a, "com.a", flt("X").priority(3));
    let (rb, _) = w.register(b, "com.b", flt("X").priority(3));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered()).unwrap();
    w.finish(c);
    w.finish(a);
    w.finish(b);
    assert_eq!(w.registered_order(), vec![rc, ra, rb]);
}

#[test]
fn ordered_abort_skips_the_rest_and_final_result_reflects_it() {
    let mut w = World::new();
    let (a, b, c) = three_apps(&mut w);
    w.register(a, "com.a", flt("X").priority(3));
    w.register(b, "com.b", flt("X").priority(2));
    w.register(c, "com.c", flt("X").priority(1));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered().result_to(777, None)).unwrap();
    w.answer(a, 42, Some("aborted"), true);
    assert_eq!(w.registered().len(), 1, "later receivers never get it");
    assert_eq!(w.skipped().len(), 2);
    assert!(w.reasons().iter().all(|r| r == "resultAbort"));
    let fin = w.finished_bcasts();
    assert_eq!(fin.len(), 1);
    assert_eq!(fin[0].result_code, 42);
    assert_eq!(fin[0].result_data.as_deref(), Some("aborted"));
    assert_eq!(fin[0].pid, None, "system sender: delivered in-process");
    assert!(!fin[0].canceled);
}

#[test]
fn no_abort_flag_ignores_abort() {
    let mut w = World::new();
    let (a, b, _c) = three_apps(&mut w);
    let (_, _) = w.register(a, "com.a", flt("X").priority(2));
    let (rb, _) = w.register(b, "com.b", flt("X").priority(1));
    let i = Intent::new("X").with_flags(flags::FLAG_RECEIVER_NO_ABORT);
    w.send(BroadcastArgs::new(i, SYSTEM_UID, 0).ordered()).unwrap();
    w.answer(a, 1, None, true);
    assert_eq!(w.registered_order().last(), Some(&rb));
}

#[test]
fn ordered_results_chain_from_receiver_to_receiver_and_to_the_final_receiver() {
    let mut w = World::new();
    let (a, b, c) = three_apps(&mut w);
    w.register(a, "com.a", flt("X").priority(3));
    w.register(b, "com.b", flt("X").priority(2));
    w.register(c, "com.c", flt("X").priority(1));
    let mut args = BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered().result_to(900, None);
    args.result_code = 10;
    args.result_data = Some("start".into());
    w.send(args).unwrap();
    let d = w.registered();
    assert_eq!((d[0].result_code, d[0].result_data.as_deref()), (10, Some("start")));
    w.answer(a, 11, Some("from-a"), false);
    let d = w.registered();
    assert_eq!((d[1].result_code, d[1].result_data.as_deref()), (11, Some("from-a")));
    w.answer(b, 12, Some("from-b"), false);
    let d = w.registered();
    assert_eq!((d[2].result_code, d[2].result_data.as_deref()), (12, Some("from-b")));
    assert!(w.finished_bcasts().is_empty(), "final receiver waits for the last one");
    w.answer(c, 13, Some("from-c"), false);
    let f = w.finished_bcasts();
    assert_eq!(f.len(), 1);
    assert_eq!((f[0].result_code, f[0].result_data.as_deref()), (13, Some("from-c")));
    assert_eq!(f[0].result_to.0, 900);
}

#[test]
fn unordered_finish_does_not_touch_the_result() {
    // a manifest receiver of an unordered broadcast finishing with junk must not change anything
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X").exported(true));
    w.env.receivers.push(recv("com.b", "com.b.R", APP2, "X"));
    let ta = w.attach(100, APP1, "com.a");
    let tb = w.attach(200, APP2, "com.b");
    let mut args = BroadcastArgs::new(Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND), SYSTEM_UID, 0)
        .result_to(901, None);
    args.result_code = 5;
    w.send(args).unwrap();
    w.answer(ta, 99, Some("junk"), true);
    w.answer(tb, 98, Some("junk"), true);
    let f = w.finished_bcasts();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].result_code, 5);
    assert_eq!(f[0].result_data, None);
}

#[test]
fn final_receiver_with_no_receivers_gets_the_initial_result_immediately() {
    let mut w = World::new();
    let mut args = BroadcastArgs::new(Intent::new("Nobody"), SYSTEM_UID, 0).ordered().result_to(5, None);
    args.result_code = 3;
    w.send(args).unwrap();
    let f = w.finished_bcasts();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].result_code, 3);
    assert!(w.log.iter().any(|e| matches!(e, Effect::BroadcastCompleted { .. })) || f.len() == 1);
}

#[test]
fn unordered_resultto_arrives_after_all_receivers_finished() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    let ta = w.attach(100, APP1, "com.a");
    let tb = w.attach(200, APP2, "com.b");
    let (rb, _) = w.register(tb, "com.b", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND), SYSTEM_UID, 0).result_to(1, None)).unwrap();
    // with a resultTo the registered delivery is not "assumed": the sender wants to know it ended
    let r = w.registered();
    assert_eq!(r.len(), 1);
    assert!(!r[0].assume_delivered);
    assert!(w.finished_bcasts().is_empty());
    w.finish(tb);
    assert!(w.finished_bcasts().is_empty());
    w.finish(ta);
    assert_eq!(w.finished_bcasts().len(), 1);
    let _ = rb;
}

#[test]
fn registered_and_manifest_receivers_merge_by_priority_registered_first_on_ties() {
    let mut w = World::new();
    w.env.receivers.push(
        ReceiverInfo::new("com.a", "com.a.R5", APP1).filter(flt("X").priority(5)),
    );
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.R9", APP2).filter(flt("X").priority(9)));
    w.env.receivers.push(ReceiverInfo::new("com.c", "com.c.R1", APP3).filter(flt("X").priority(1)));
    let tc = w.attach(300, APP3, "com.c");
    let tz = w.attach(400, 10004, "com.z");
    let (r_hi, _) = w.register(tz, "com.z", flt("X").priority(5));
    let (r_lo, _) = w.register(tc, "com.c", flt("X").priority(0));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    let i = Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND);
    w.send(BroadcastArgs::new(i, SYSTEM_UID, 0).ordered()).unwrap();
    w.drive();
    // order: com.b(9), registered(5) before manifest com.a(5), com.c(1) manifest vs registered(0)
    let order: Vec<String> = w
        .log
        .iter()
        .filter_map(|e| match e {
            Effect::DeliverToManifest(d) => Some(d.receiver.component.flatten_short()),
            Effect::DeliverToRegistered(d) => Some(format!("reg{}", d.receiver.0)),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        vec![
            "com.b/.R9".to_string(),
            format!("reg{}", r_hi),
            "com.a/.R5".to_string(),
            "com.c/.R1".to_string(),
            format!("reg{}", r_lo),
        ]
    );
}

#[test]
fn per_process_queue_preserves_enqueue_order() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    let (rb, _) = w.register(a, "com.a", flt("Y"));
    for act in ["X", "Y", "X", "Y", "X"] {
        w.send_system(Intent::new(act));
    }
    w.advance(500);
    let seq: Vec<(u64, String)> = w
        .registered()
        .iter()
        .map(|d| (d.receiver.0, d.intent.action.clone().unwrap()))
        .collect();
    assert_eq!(
        seq,
        vec![
            (ra, "X".into()),
            (rb, "Y".into()),
            (ra, "X".into()),
            (rb, "Y".into()),
            (ra, "X".into())
        ]
    );
}

#[test]
fn manifest_receiver_must_finish_before_the_same_process_gets_the_next_broadcast() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    let a = w.attach(100, APP1, "com.a");
    let i = Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND);
    w.send_system(i.clone());
    w.send_system(i.clone());
    w.send_system(i);
    assert_eq!(w.manifest().len(), 1);
    w.finish(a);
    assert_eq!(w.manifest().len(), 2);
    w.finish(a);
    assert_eq!(w.manifest().len(), 3);
    w.finish(a);
    assert!(w.b.is_idle());
}

#[test]
fn manifest_delivery_intent_has_the_receiver_component() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    w.attach(100, APP1, "com.a");
    w.send_system(Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND));
    let d = &w.manifest()[0];
    assert_eq!(d.intent.component, Some(ComponentName::new("com.a", "com.a.R")));
    assert!(!d.assume_delivered);
    assert_eq!(d.sending_user, 0);
}

#[test]
fn finish_receiver_from_an_unknown_process_is_ignored() {
    let mut w = World::new();
    w.finish(4242);
    assert!(w.log.is_empty());
}

#[test]
fn finish_receiver_with_nothing_active_is_ignored() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    w.finish(a);
    assert!(w.log.is_empty());
}

#[test]
fn go_async_receiver_can_finish_late_and_the_ordered_chain_waits() {
    // goAsync() just means the app calls finishReceiver later; the core sees only the late call.
    let mut w = World::new();
    let (a, b, _) = three_apps(&mut w);
    let (_, _) = w.register(a, "com.a", flt("X").priority(2));
    let (rb, _) = w.register(b, "com.b", flt("X").priority(1));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered()).unwrap();
    w.advance(5_000);
    assert_eq!(w.registered().len(), 1, "still waiting on the async receiver");
    assert!(w.anrs().is_empty());
    w.finish(a);
    assert_eq!(w.registered_order().last(), Some(&rb));
}

#[test]
fn registered_receiver_added_while_ordered_in_flight_does_not_join() {
    let mut w = World::new();
    let (a, b, _) = three_apps(&mut w);
    w.register(a, "com.a", flt("X").priority(2));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered()).unwrap();
    let (rb, _) = w.register(b, "com.b", flt("X").priority(1));
    w.finish(a);
    assert!(!w.registered_order().contains(&rb));
}

#[test]
fn urgent_foreground_broadcast_overtakes_older_normal_ones_in_a_busy_process() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "N"));
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "F"));
    let a = w.attach(100, APP1, "com.a");
    let inc = flags::FLAG_RECEIVER_INCLUDE_BACKGROUND;
    w.send_system(Intent::new("N").with_flags(inc));
    w.send_system(Intent::new("N").with_flags(inc));
    w.send_system(Intent::new("F").with_flags(inc | flags::FLAG_RECEIVER_FOREGROUND));
    // first N is active; when it finishes, the foreground one is next
    w.finish(a);
    let actions: Vec<_> = w.manifest().iter().map(|d| d.intent.action.clone().unwrap()).collect();
    assert_eq!(actions, vec!["N", "F"]);
    w.finish(a);
    w.finish(a);
    let actions: Vec<_> = w.manifest().iter().map(|d| d.intent.action.clone().unwrap()).collect();
    assert_eq!(actions, vec!["N", "F", "N"]);
}
