//! Permissions both ways, exported rules, targeting, implicit-broadcast limits, stopped packages,
//! user filtering, boot-time behaviour, protected broadcasts.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;

const INC: u32 = flags::FLAG_RECEIVER_INCLUDE_BACKGROUND;

fn app_send(w: &mut World, uid: i32, pid: i32, thread: u64, pkg: &str, intent: Intent) -> Result<i32, BcastError> {
    w.send(BroadcastArgs::new(intent, uid, pid).from_app(thread, pkg))
}

// ---------------------------------------------------------------- permissions

#[test]
fn sender_required_permission_filters_receivers_that_lack_it() {
    let mut w = World::new();
    w.env.grant(APP1, "P");
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    let (_rb, _) = w.register(b, "com.b", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).require("P")).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
    assert!(w.reasons().iter().any(|r| r.contains("requires P")), "{:?}", w.reasons());
}

#[test]
fn receiver_required_permission_filters_senders_that_lack_it() {
    let mut w = World::new();
    w.env.grant(APP3, "S");
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let c = w.attach(300, APP3, "com.c");
    let (ra, _) = w.register_with(a, "com.a", flt("X"), |r| r.permission("S"));
    // com.b (no S) sends: denied; com.c (has S) sends: delivered
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X")).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("Permission Denial") && r.contains("requires S")));
    app_send(&mut w, APP3, 300, c, "com.c", Intent::new("X")).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn manifest_receiver_permission_attribute_is_checked_against_the_sender() {
    let mut w = World::new();
    w.env.grant(APP3, "S");
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X").permission("S"));
    w.spawnable("com.a", 100, APP1);
    let b = w.attach(200, APP2, "com.b");
    let c = w.attach(300, APP3, "com.c");
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X").with_flags(INC)).unwrap();
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("requires S")));
    app_send(&mut w, APP3, 300, c, "com.c", Intent::new("X").with_flags(INC)).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R"]);
}

#[test]
fn appop_attached_to_the_receiver_permission_can_deny_the_sender() {
    let mut w = World::new();
    w.env.grant(APP3, "S");
    w.env.perm_ops.insert("S".into(), 77);
    w.env.denied_ops.insert((77, APP3));
    let a = w.attach(100, APP1, "com.a");
    let c = w.attach(300, APP3, "com.c");
    w.register_with(a, "com.a", flt("X"), |r| r.permission("S"));
    app_send(&mut w, APP3, 300, c, "com.c", Intent::new("X")).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("Appop Denial")), "{:?}", w.reasons());
}

#[test]
fn required_appop_on_the_broadcast_is_checked_for_the_receiver_and_noted_at_delivery() {
    let mut w = World::new();
    w.env.denied_ops.insert((12, APP2));
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    w.register(b, "com.b", flt("X"));
    let mut args = BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0);
    args.app_op = 12;
    w.send(args).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
    assert!(w.env.noted.borrow().iter().any(|(op, uid)| *op == 12 && *uid == APP1), "delivery notes the op");
}

#[test]
fn excluded_permission_skips_holders() {
    let mut w = World::new();
    w.env.grant(APP2, "BAD");
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    w.register(b, "com.b", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).exclude_permission("BAD")).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn excluded_package_is_skipped_for_registered_and_manifest_receivers() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    w.env.receivers.push(recv("com.b", "com.b.R", APP2, "X"));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    let c = w.attach(300, APP3, "com.c");
    let (rc, _) = w.register(c, "com.c", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X").with_flags(INC), SYSTEM_UID, 0).exclude_package("com.a").exclude_package("com.c")).unwrap();
    w.drive();
    w.advance(500);
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.b/.R"]);
    assert!(w.registered().is_empty(), "com.c excluded too (receiver {})", rc);
}

// ---------------------------------------------------------------- exported

#[test]
fn not_exported_registered_receiver_only_hears_its_own_app_and_the_system() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (ra, r) = w.register_with(a, "com.a", flt("X"), |r| r.flags(receiver_flags::RECEIVER_NOT_EXPORTED));
    r.unwrap();
    // another app, implicit: filtered out of the receiver list (IMPLICIT_INTENTS_ONLY_MATCH_EXPORTED_COMPONENTS)
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X")).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    // the app itself, implicit: SaferIntentUtils.filterNonExportedComponents has no same-app
    // exemption, so it is dropped too (apps use setPackage(own package) for this)
    app_send(&mut w, APP1, 100, a, "com.a", Intent::new("X")).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    app_send(&mut w, APP1, 100, a, "com.a", Intent::new("X").with_package("com.a")).unwrap();
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
    // the system
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra, ra]);
}

#[test]
fn explicitly_targeting_a_not_exported_receiver_is_an_exported_denial() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    w.register_with(a, "com.a", flt("X"), |r| r.flags(receiver_flags::RECEIVER_NOT_EXPORTED)).1.unwrap();
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X").with_package("com.a")).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("Exported Denial")), "{:?}", w.reasons());
}

#[test]
fn not_exported_manifest_receiver_refuses_other_apps_but_not_the_owner() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X").exported(false));
    w.spawnable("com.a", 100, APP1);
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    // explicit component from another app
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X").with_component("com.a", "com.a.R")).unwrap();
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("not exported")));
    // implicit from another app: removed from the list
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X").with_flags(INC)).unwrap();
    w.drive();
    assert!(w.manifest().is_empty());
    // the owner
    app_send(&mut w, APP1, 100, a, "com.a", Intent::new("X").with_component("com.a", "com.a.R")).unwrap();
    w.drive();
    assert_eq!(w.manifest().len(), 1);
}

#[test]
fn android14_apps_must_state_exported_or_not_for_unprotected_actions() {
    let mut w = World::new();
    let mut info = ProcessInfo::new(100, APP1, "com.a", 1100);
    info.target_sdk = 34;
    w.attach_info(info);
    let (_, r) = w.register_with(1100, "com.a", flt("X"), |r| r.flags(0));
    let err = r.unwrap_err();
    assert!(err.is_security(), "{err}");
    assert!(err.message().contains("RECEIVER_EXPORTED or RECEIVER_NOT_EXPORTED"));
    // exclusively protected (system) broadcasts need no flag
    w.env.protected.insert("SYS".into());
    assert!(w.register_with(1100, "com.a", flt("SYS"), |r| r.flags(0)).1.is_ok());
    // with a flag it is fine
    assert!(w.register_with(1100, "com.a", flt("X"), |r| r.flags(receiver_flags::RECEIVER_EXPORTED)).1.is_ok());
}

#[test]
fn older_apps_default_to_exported_and_both_flags_is_illegal() {
    let mut w = World::new();
    let mut info = ProcessInfo::new(100, APP1, "com.a", 1100);
    info.target_sdk = 33;
    w.attach_info(info);
    let (_, r) = w.register_with(1100, "com.a", flt("X"), |r| r.flags(0));
    assert!(r.is_ok());
    let (_, r) = w.register_with(1100, "com.a", flt("Y"), |r| {
        r.flags(receiver_flags::RECEIVER_EXPORTED | receiver_flags::RECEIVER_NOT_EXPORTED)
    });
    assert!(matches!(r, Err(BcastError::IllegalArgument(_))));
    // a pre-U app that registers without flags is exported: other apps reach it
    let b = w.attach(200, APP2, "com.b");
    app_send(&mut w, APP2, 200, b, "com.b", Intent::new("X")).unwrap();
    w.advance(500);
    assert_eq!(w.registered().len(), 1);
}

#[test]
fn registering_with_a_package_the_process_does_not_run_is_a_security_error() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let (_, r) = w.register(a, "com.other", flt("X"));
    assert!(matches!(r, Err(BcastError::Security(_))));
}

#[test]
fn register_from_a_process_that_is_gone_returns_nothing() {
    let mut w = World::new();
    let (_, r) = w.register(4242, "com.a", flt("X"));
    assert_eq!(r.unwrap(), None);
    assert_eq!(w.b.registered_receiver_count(), 0);
}

#[test]
fn receiver_cannot_be_registered_for_two_uids_and_apps_are_capped() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (rid, r) = w.register(a, "com.a", flt("X"));
    r.unwrap();
    let args = RegisterArgs { receiver: Some(BinderId(rid)), ..RegisterArgs::new(b, "com.b", rid, flt("Y")) };
    let e = w.b.register_receiver(&w.env, w.now, args).unwrap_err();
    assert!(matches!(e, BcastError::IllegalArgument(_)));
    w.b.config_mut().max_receivers_per_app = 2;
    w.register(a, "com.a", flt("Y")).1.unwrap();
    let (_, r) = w.register(a, "com.a", flt("Z"));
    assert!(matches!(r, Err(BcastError::IllegalState(_))));
}

#[test]
fn identical_filter_is_registered_once_and_filters_are_listed() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let args = |f: Filter| RegisterArgs::new(a, "com.a", 77, f);
    w.b.register_receiver(&w.env, w.now, args(flt("X"))).unwrap();
    w.b.register_receiver(&w.env, w.now, args(flt("X"))).unwrap();
    w.b.register_receiver(&w.env, w.now, args(flt("Y"))).unwrap();
    let fs = w.b.registered_intent_filters(BinderId(77)).unwrap();
    assert_eq!(fs.len(), 2);
    assert_eq!(w.b.registered_intent_filters(BinderId(78)), None);
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert_eq!(w.registered().len(), 1, "one receiver, one delivery");
}

#[test]
fn isolated_callers_may_not_broadcast_or_register() {
    let mut w = World::new();
    let e = w.send(BroadcastArgs::new(Intent::new("X"), 99001, 5)).unwrap_err();
    assert!(e.is_security());
    let mut info = ProcessInfo::new(50, 99002, "iso", 1050);
    info.packages = vec!["iso".into()];
    w.attach_info(info);
    let (_, r) = w.register(1050, "iso", flt("X"));
    assert!(r.unwrap_err().is_security());
}

// ---------------------------------------------------------------- protected, system-only

#[test]
fn protected_broadcasts_can_only_be_sent_by_system_callers() {
    let mut w = World::new();
    w.env.protected.insert("PROT".into());
    let a = w.attach(100, APP1, "com.a");
    let e = app_send(&mut w, APP1, 100, a, "com.a", Intent::new("PROT")).unwrap_err();
    assert!(e.is_security());
    assert!(w.send(BroadcastArgs::new(Intent::new("PROT"), SYSTEM_UID, 0)).is_ok());
    // a persistent app counts as system
    let mut info = ProcessInfo::new(101, APP2, "com.b", 1101);
    info.persistent = true;
    w.attach_info(info);
    assert!(app_send(&mut w, APP2, 101, 1101, "com.b", Intent::new("PROT")).is_ok());
}

#[test]
fn unordered_resultto_is_for_core_callers_only() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let r = w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").result_to(5, Some(100)));
    assert!(r.unwrap_err().is_security());
    let r = w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").ordered().result_to(5, None));
    assert!(r.is_ok());
    // result goes back to the sending app
    assert_eq!(w.finished_bcasts()[0].pid, Some(100));
    assert_eq!(w.finished_bcasts()[0].app_thread, Some(BinderId(a)));
}

#[test]
fn alarm_and_interactive_options_are_privileged() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let mut o = BroadcastOptions::default();
    o.alarm = true;
    let e = w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").options(o)).unwrap_err();
    assert!(e.is_security());
    let mut o = BroadcastOptions::default();
    o.interactive = true;
    let e = w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").options(o.clone())).unwrap_err();
    assert!(e.is_security());
    w.env.grant(APP1, perm::BROADCAST_OPTION_INTERACTIVE);
    assert!(w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").options(o)).is_ok());
}

#[test]
fn temporary_allowlist_needs_a_permission_and_is_reported_when_dispatched() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.b", "com.b.R", APP2, "X"));
    w.spawnable("com.b", 200, APP2);
    let a = w.attach(100, APP1, "com.a");
    let mut o = BroadcastOptions::default();
    o.temporary_app_allowlist_duration_ms = 5_000;
    let args = || BroadcastArgs::new(Intent::new("X").with_flags(INC), APP1, 100).from_app(a, "com.a").options(o.clone());
    assert!(w.send(args()).unwrap_err().is_security());
    w.env.grant(APP1, perm::START_ACTIVITIES_FROM_BACKGROUND);
    w.send(args()).unwrap();
    w.drive();
    assert!(w.log.iter().any(|e| matches!(e, Effect::TempAllowlist { uid, duration_ms: 5000, .. } if *uid == APP2)));
}

// ---------------------------------------------------------------- targeting

#[test]
fn explicit_component_reaches_only_that_manifest_receiver_even_if_filters_do_not_match() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R1", APP1, "X"));
    w.env.receivers.push(recv("com.a", "com.a.R2", APP1, "X"));
    w.env.receivers.push(recv("com.b", "com.b.R3", APP2, "X"));
    w.spawnable("com.a", 100, APP1);
    let b = w.attach(200, APP2, "com.b");
    w.register(b, "com.b", flt("X"));
    w.send_system(Intent::new("X").with_component("com.a", "com.a.R2"));
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R2"]);
    assert!(w.registered().is_empty(), "registered receivers cannot be targeted by component");
    // explicit component with an action the receiver does not filter on still delivers
    w.send_system(Intent::new("Unrelated").with_component("com.a", "com.a.R1"));
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R2", "com.a/.R1"]);
}

#[test]
fn set_package_limits_both_kinds_of_receiver_to_one_package() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    w.env.receivers.push(recv("com.b", "com.b.R", APP2, "X"));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    let a = w.attach(101, APP1, "com.a.svc");
    w.b.process_died(&w.env, w.now, 101);
    let c = w.attach(300, APP3, "com.c");
    let b2 = w.attach(201, APP2, "com.b.x");
    let _ = (a, b2);
    let mut ia = ProcessInfo::new(110, APP1, "com.a:ui", 1110);
    ia.packages = vec!["com.a".into()];
    w.attach_info(ia);
    let (ra, _) = w.register(1110, "com.a", flt("X"));
    let (_rc, _) = w.register(c, "com.c", flt("X"));
    w.send_system(Intent::new("X").with_package("com.a"));
    w.drive();
    w.advance(500);
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R"], "explicit-by-package broadcasts bypass the implicit limit");
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn manifest_receivers_of_other_users_follow_user_all() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    w.env.started = vec![0, 10];
    w.env.users.insert(10, UserState { running: true, unlocked: true });
    w.spawnable("com.a", 100, APP1);
    w.send(BroadcastArgs::new(Intent::new("X").with_flags(INC), SYSTEM_UID, 0).user(USER_ALL)).unwrap();
    w.drive();
    // the fake roster returns the same receiver for each user: it is queued once per user
    assert_eq!(w.manifest().len(), 2);
}

// ---------------------------------------------------------------- implicit broadcast limits

fn manifest_world(target_sdk: i32) -> World {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X").target_sdk(target_sdk));
    w.spawnable("com.a", 100, APP1);
    w
}

#[test]
fn o_plus_apps_get_no_implicit_broadcasts_in_manifest_receivers() {
    let mut w = manifest_world(36);
    w.send_system(Intent::new("X"));
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.starts().is_empty(), "and no process is started for it");
    assert!(w.reasons().iter().any(|r| r.contains("Background execution not allowed")), "{:?}", w.reasons());
}

#[test]
fn exempt_actions_include_background_and_reach_o_plus_manifest_receivers() {
    let action = "android.provider.Telephony.SMS_RECEIVED";
    assert!(Config::default().allow_implicit_broadcasts.contains(action));
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, action));
    w.spawnable("com.a", 100, APP1);
    w.send_system(Intent::new(action));
    w.drive();
    assert_eq!(w.manifest().len(), 1);
}

#[test]
fn implicit_limit_is_lifted_by_flag_package_component_or_signature_permission() {
    for variant in 0..4 {
        let mut w = manifest_world(36);
        let mut args = BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0);
        match variant {
            0 => args.intent.flags |= INC,
            1 => args.intent.package = Some("com.a".into()),
            2 => args.intent.component = Some(ComponentName::new("com.a", "com.a.R")),
            _ => {
                w.env.signature_perms.insert("SIG".into());
                w.env.grant(APP1, "SIG");
                args = args.require("SIG");
            }
        }
        w.send(args).unwrap();
        w.drive();
        assert_eq!(w.manifest().len(), 1, "variant {variant}");
    }
}

#[test]
fn exclude_background_flag_blocks_even_explicit_deliveries_to_o_plus_apps() {
    let mut w = manifest_world(36);
    let i = Intent::new("X").with_package("com.a").with_flags(flags::FLAG_RECEIVER_EXCLUDE_BACKGROUND);
    w.send_system(i);
    w.drive();
    assert!(w.manifest().is_empty());
}

#[test]
fn pre_o_apps_still_get_implicit_broadcasts_unless_run_in_background_is_denied() {
    let mut w = manifest_world(25);
    w.send_system(Intent::new("X"));
    w.drive();
    assert_eq!(w.manifest().len(), 1);
    // RUN_IN_BACKGROUND ignored: restricted like an O app
    let mut w = manifest_world(25);
    w.env.bg_mode.insert(APP1, OpMode::Ignored);
    w.send_system(Intent::new("X"));
    w.drive();
    assert!(w.manifest().is_empty());
}

#[test]
fn instant_apps_never_start_in_the_background() {
    let mut w = manifest_world(36);
    w.env.receivers[0].instant_app = true;
    w.send_system(Intent::new("X").with_flags(INC));
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("Instant App Denial") || r.contains("Background execution disabled")));
}

#[test]
fn registered_receivers_are_not_subject_to_the_implicit_limit() {
    let mut w = World::new();
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn registered_only_flag_skips_manifest_receivers() {
    let mut w = manifest_world(36);
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    w.send_system(Intent::new("X").with_flags(INC | flags::FLAG_RECEIVER_REGISTERED_ONLY));
    w.advance(500);
    assert!(w.manifest().is_empty());
    assert_eq!(w.registered_order(), vec![ra]);
}

// ---------------------------------------------------------------- stopped packages

#[test]
fn stopped_packages_do_not_receive_implicit_manifest_broadcasts() {
    let mut w = manifest_world(36);
    w.env.pkg_state.insert("com.a".into(), PackageState { stopped: true, ..Default::default() });
    w.send_system(Intent::new("X").with_flags(INC));
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.starts().is_empty());
    // setPackage does not override FLAG_EXCLUDE_STOPPED_PACKAGES
    w.send_system(Intent::new("X").with_package("com.a"));
    w.drive();
    assert!(w.manifest().is_empty());
}

#[test]
fn include_stopped_flag_and_explicit_component_reach_stopped_packages() {
    let mut w = manifest_world(36);
    w.env.pkg_state.insert("com.a".into(), PackageState { stopped: true, ..Default::default() });
    w.send_system(Intent::new("X").with_flags(INC | flags::FLAG_INCLUDE_STOPPED_PACKAGES));
    w.drive();
    assert_eq!(w.manifest().len(), 1);
    w.send_system(Intent::new("X").with_component("com.a", "com.a.R"));
    w.drive();
    assert_eq!(w.manifest().len(), 2);
}

#[test]
fn registered_receivers_are_never_filtered_by_stopped_state() {
    let mut w = World::new();
    w.env.pkg_state.insert("com.a".into(), PackageState { stopped: true, ..Default::default() });
    let a = w.attach(100, APP1, "com.a");
    let (ra, _) = w.register(a, "com.a", flt("X"));
    w.send_system(Intent::new("X"));
    w.advance(500);
    assert_eq!(w.registered_order(), vec![ra]);
}

#[test]
fn unavailable_packages_and_disabled_receivers_are_skipped() {
    let mut w = manifest_world(36);
    w.env.pkg_state.insert("com.a".into(), PackageState { available: false, ..Default::default() });
    w.send_system(Intent::new("X").with_flags(INC));
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.reasons().iter().any(|r| r.contains("no longer available")));
    let mut w = manifest_world(36);
    w.env.receivers[0].enabled = false;
    w.send_system(Intent::new("X").with_flags(INC));
    w.drive();
    assert!(w.manifest().is_empty());
    assert!(w.starts().is_empty());
}

// ---------------------------------------------------------------- users

#[test]
fn broadcast_to_one_user_does_not_reach_receivers_of_another() {
    let mut w = World::new();
    w.env.users.insert(10, UserState { running: true, unlocked: true });
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).user(10)).unwrap();
    w.advance(500);
    assert!(w.registered().is_empty());
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).user(USER_ALL)).unwrap();
    w.advance(500);
    assert_eq!(w.registered().len(), 1, "USER_ALL reaches user 0 receivers too");
}

#[test]
fn receiver_registered_for_user_all_hears_every_user() {
    let mut w = World::new();
    w.env.users.insert(10, UserState { running: true, unlocked: true });
    let s = w.attach(50, SYSTEM_UID, "system");
    w.register_with(s, "system", flt("X"), |r| r.user(USER_ALL)).1.unwrap();
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).user(10)).unwrap();
    w.advance(500);
    w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).user(0)).unwrap();
    w.advance(500);
    assert_eq!(w.registered().len(), 2);
}

#[test]
fn cross_user_broadcasts_need_interact_across_users() {
    let mut w = World::new();
    w.env.users.insert(10, UserState { running: true, unlocked: true });
    let a = w.attach(100, APP1, "com.a");
    let e = w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").user(10)).unwrap_err();
    assert!(e.is_security());
    w.env.grant(APP1, perm::INTERACT_ACROSS_USERS);
    assert!(w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").user(10)).is_ok());
    // USER_CURRENT resolves to the current user (0 here): same user as the caller
    assert!(w.send(BroadcastArgs::new(Intent::new("X"), APP1, 100).from_app(a, "com.a").user(USER_CURRENT)).is_ok());
}

#[test]
fn broadcasting_to_a_stopped_user_fails_and_cancels_the_result() {
    let mut w = World::new();
    w.env.users.insert(10, UserState { running: false, unlocked: false });
    let r = w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).user(10).ordered().result_to(8, None)).unwrap();
    assert_eq!(r, ret::BROADCAST_FAILED_USER_STOPPED);
    let f = w.finished_bcasts();
    assert_eq!(f.len(), 1);
    assert!(f[0].canceled);
    assert_eq!(f[0].result_code, 0, "RESULT_CANCELED");
    // shutdown is exempt
    let r = w.send(BroadcastArgs::new(Intent::new(actions::SHUTDOWN), SYSTEM_UID, 0).user(10)).unwrap();
    assert_eq!(r, ret::BROADCAST_SUCCESS);
}

// ---------------------------------------------------------------- boot

#[test]
fn before_boot_only_registered_only_broadcasts_are_accepted() {
    let mut w = World::new();
    w.b.set_processes_ready(false);
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, "X"));
    let e = w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0)).unwrap_err();
    assert!(matches!(e, BcastError::IllegalState(_)));
    let b = w.attach(200, APP2, "com.b");
    let (rb, _) = w.register(b, "com.b", flt("X"));
    w.send(BroadcastArgs::new(Intent::new("X").with_flags(flags::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT), SYSTEM_UID, 0)).unwrap();
    w.advance(500);
    assert!(w.manifest().is_empty() && w.starts().is_empty(), "no processes are started before boot");
    assert_eq!(w.registered_order(), vec![rb]);
    // FLAG_RECEIVER_BOOT_UPGRADE cannot be used by callers
    w.b.set_processes_ready(true);
    let e = w.send(BroadcastArgs::new(Intent::new("X").with_flags(flags::FLAG_RECEIVER_BOOT_UPGRADE), SYSTEM_UID, 0)).unwrap_err();
    assert!(matches!(e, BcastError::IllegalArgument(_)));
}

#[test]
fn no_anr_timers_run_before_the_system_is_ready() {
    let mut w = World::new();
    w.b.set_processes_ready(false);
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("X").priority(1));
    w.send(BroadcastArgs::new(Intent::new("X").with_flags(flags::FLAG_RECEIVER_REGISTERED_ONLY), SYSTEM_UID, 0).ordered()).unwrap();
    w.advance(120_000);
    assert!(w.anrs().is_empty());
}

#[test]
fn locked_boot_completed_only_reaches_direct_boot_aware_receivers_until_unlock() {
    let mut w = World::new();
    w.env.users.insert(0, UserState { running: true, unlocked: false });
    w.env.grant(APP1, perm::RECEIVE_BOOT_COMPLETED);
    w.env.grant(APP2, perm::RECEIVE_BOOT_COMPLETED);
    w.env.receivers.push(
        ReceiverInfo::new("com.a", "com.a.Boot", APP1)
            .filter(flt(actions::LOCKED_BOOT_COMPLETED))
            .filter(flt(actions::BOOT_COMPLETED))
            .direct_boot_aware(true),
    );
    w.env.receivers.push(
        ReceiverInfo::new("com.b", "com.b.Boot", APP2)
            .filter(flt(actions::LOCKED_BOOT_COMPLETED))
            .filter(flt(actions::BOOT_COMPLETED)),
    );
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    w.send(helpers::locked_boot_completed(0, None)).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.Boot"]);
    // the user unlocks: BOOT_COMPLETED reaches everyone
    w.env.users.insert(0, UserState { running: true, unlocked: true });
    w.b.package_changed(None);
    w.send(helpers::boot_completed(0, None)).unwrap();
    w.drive();
    let mut o = w.manifest_order();
    o.sort();
    assert_eq!(o[1..], ["com.a/.Boot".to_string(), "com.b/.Boot".to_string()]);
}

#[test]
fn boot_completed_requires_the_receive_boot_completed_permission() {
    let mut w = World::new();
    w.env.grant(APP1, perm::RECEIVE_BOOT_COMPLETED);
    w.env.receivers.push(ReceiverInfo::new("com.a", "com.a.Boot", APP1).filter(flt(actions::BOOT_COMPLETED)));
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.Boot", APP2).filter(flt(actions::BOOT_COMPLETED)));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    w.send(helpers::boot_completed(0, Some(31))).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.Boot"]);
    assert!(w.reasons().iter().any(|r| r.contains("requires android.permission.RECEIVE_BOOT_COMPLETED")));
    // the system's resultTo is told when everything is done, in-process
    let f = w.finished_bcasts();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].pid, None);
    assert_eq!(f[0].result_to.0, 31);
    let d = &w.manifest()[0];
    assert_eq!(d.intent.get_int_extra("android.intent.extra.user_handle", -9), 0);
}

// ---------------------------------------------------------------- package helpers

fn pkg_world() -> World {
    let mut w = World::new();
    w.env.protected.insert(actions::PACKAGE_ADDED.into());
    w.env.protected.insert(actions::PACKAGE_REMOVED.into());
    w.env.protected.insert(actions::PACKAGE_REPLACED.into());
    w.env.protected.insert(actions::PACKAGE_CHANGED.into());
    w.env.protected.insert(actions::MY_PACKAGE_REPLACED.into());
    w
}

#[test]
fn package_added_skips_the_package_being_added_but_reaches_others() {
    let mut w = pkg_world();
    w.env.receivers.push(
        ReceiverInfo::new("com.new", "com.new.R", APP1).filter(flt(actions::PACKAGE_ADDED).scheme("package")),
    );
    w.env.receivers.push(
        ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt(actions::PACKAGE_ADDED).scheme("package")),
    );
    w.spawnable("com.new", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    let c = w.attach(300, APP3, "com.c");
    let (rc, _) = w.register(c, "com.c", flt(actions::PACKAGE_ADDED).scheme("package"));
    // PACKAGE_ADDED flags: no INCLUDE_BACKGROUND in the real thing; widen to see the skip rule
    let mut args = helpers::package_added("com.new", 10001, false, 0);
    args.intent.flags |= INC;
    w.send(args).unwrap();
    w.drive();
    w.advance(500);
    assert_eq!(w.manifest_order(), vec!["com.b/.R"], "the new package does not see its own PACKAGE_ADDED");
    assert_eq!(w.registered_order(), vec![rc]);
    let d = &w.registered()[0];
    assert_eq!(d.intent.data.as_ref().unwrap().ssp.as_deref(), Some("com.new"));
    assert_eq!(d.intent.get_int_extra("android.intent.extra.UID", -1), 10001);
    assert!(!d.intent.get_bool_extra("android.intent.extra.REPLACING", false));
    assert!(w.log.iter().any(|e| matches!(e, Effect::SideEffect(SideEffect::PackageAdded { package, .. }) if package == "com.new")));
}

#[test]
fn package_added_is_implicit_so_manifest_receivers_do_not_get_it_by_default() {
    let mut w = pkg_world();
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt(actions::PACKAGE_ADDED).scheme("package")));
    w.spawnable("com.b", 200, APP2);
    w.send(helpers::package_added("com.new", 10001, false, 0)).unwrap();
    w.drive();
    assert!(w.manifest().is_empty());
}

#[test]
fn my_package_replaced_is_explicit_and_reaches_only_the_updated_package() {
    let mut w = pkg_world();
    w.env.receivers.push(ReceiverInfo::new("com.a", "com.a.R", APP1).filter(flt(actions::MY_PACKAGE_REPLACED)));
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt(actions::MY_PACKAGE_REPLACED)));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    w.send(helpers::my_package_replaced("com.a", 0)).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R"]);
}

#[test]
fn package_changed_for_a_component_only_goes_to_registered_receivers() {
    let mut w = pkg_world();
    w.env.receivers.push(ReceiverInfo::new("com.b", "com.b.R", APP2).filter(flt(actions::PACKAGE_CHANGED).scheme("package")));
    w.spawnable("com.b", 200, APP2);
    let c = w.attach(300, APP3, "com.c");
    let (rc, _) = w.register(c, "com.c", flt(actions::PACKAGE_CHANGED).scheme("package"));
    w.send(helpers::package_changed("com.x", 10009, &["com.x.Comp"], false, 0)).unwrap();
    w.drive();
    w.advance(500);
    // PACKAGE_CHANGED is also in the exempt list, but REGISTERED_ONLY wins
    assert!(w.manifest().is_empty());
    assert_eq!(w.registered_order(), vec![rc]);
    // whole-package change reaches manifest receivers (exempt action)
    w.send(helpers::package_changed("com.x", 10009, &["com.x"], false, 0)).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.b/.R"]);
}

#[test]
fn package_removed_needs_broadcast_package_removed_and_emits_cleanup_side_effects() {
    let mut w = pkg_world();
    let a = w.attach(100, APP1, "com.a");
    // an app cannot send it (protected)
    assert!(app_send(&mut w, APP1, 100, a, "com.a", Intent::new(actions::PACKAGE_REMOVED)).unwrap_err().is_security());
    // a core uid without the permission is refused by the dedicated check
    let e = w.send(BroadcastArgs::new(Intent::new(actions::PACKAGE_REMOVED).with_data("package:com.x"), 1001, 7)).unwrap_err();
    assert!(e.is_security());
    w.send(helpers::package_removed("com.x", 10009, true, false, false, true, 0)).unwrap();
    let se: Vec<_> = w
        .log
        .iter()
        .filter_map(|e| if let Effect::SideEffect(s) = e { Some(s.clone()) } else { None })
        .collect();
    assert_eq!(
        se,
        vec![SideEffect::PackageRemoved {
            package: "com.x".into(),
            uid: 10009,
            user: 0,
            replacing: false,
            kill_process: true,
            full_uninstall: true
        }]
    );
}

#[test]
fn package_replaced_for_a_missing_package_is_dropped_with_a_cancelled_result() {
    let mut w = pkg_world();
    w.env.missing_packages.insert("com.gone".into());
    let mut args = helpers::package_replaced("com.gone", 10009, 0);
    args = args.ordered().result_to(3, None);
    w.send(args).unwrap();
    assert!(w.finished_bcasts()[0].canceled);
}

#[test]
fn legacy_install_shortcut_broadcast_is_dropped() {
    let mut w = World::new();
    let r = w.send(BroadcastArgs::new(Intent::new(actions::INSTALL_SHORTCUT), SYSTEM_UID, 0).ordered().result_to(3, None)).unwrap();
    assert_eq!(r, ret::BROADCAST_SUCCESS);
    assert!(w.finished_bcasts()[0].canceled);
}

#[test]
fn widget_actions_from_apps_are_limited_to_their_own_package() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.R", APP1, actions::APPWIDGET_UPDATE));
    w.env.receivers.push(recv("com.b", "com.b.R", APP2, actions::APPWIDGET_UPDATE));
    w.spawnable("com.a", 100, APP1);
    w.spawnable("com.b", 200, APP2);
    let a = w.attach(101, APP1, "com.a:w");
    w.b.process_died(&w.env, w.now, 101);
    let a2 = {
        let mut info = ProcessInfo::new(105, APP1, "com.a:x", 1105);
        info.packages = vec!["com.a".into()];
        w.attach_info(info);
        1105
    };
    let _ = a;
    app_send(&mut w, APP1, 105, a2, "com.a", Intent::new(actions::APPWIDGET_UPDATE)).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.a/.R"]);
    let e = app_send(&mut w, APP1, 105, a2, "com.a", Intent::new(actions::APPWIDGET_UPDATE).with_component("com.b", "com.b.R")).unwrap_err();
    assert!(e.is_security());
}

// ---------------------------------------------------------------- helpers and system priorities

#[test]
fn system_receivers_of_user_and_package_broadcasts_hear_them_before_apps() {
    let mut w = World::new();
    w.env.protected.insert(actions::USER_STARTED.into());
    let s = w.attach(10, SYSTEM_UID, "system");
    let a = w.attach(100, APP1, "com.a");
    // system registers with the default priority 0: bumped to SYSTEM_HIGH_PRIORITY
    let (rs, _) = w.register(s, "system", flt(actions::USER_STARTED));
    let (ra, _) = w.register(a, "com.a", flt(actions::USER_STARTED).priority(500));
    w.send(helpers::user_started(0).ordered()).unwrap();
    w.finish(s);
    w.finish(a);
    assert_eq!(w.registered_order(), vec![rs, ra]);
    assert_eq!(w.b.registered_intent_filters(BinderId(rs)).unwrap()[0].priority, 1000);
}

#[test]
fn user_broadcast_helpers_have_the_android_16_flags_and_permissions() {
    let a = helpers::user_started(10);
    assert_eq!(a.intent.get_int_extra("android.intent.extra.user_handle", -1), 10);
    assert!(a.intent.has_flag(flags::FLAG_RECEIVER_REGISTERED_ONLY | flags::FLAG_RECEIVER_FOREGROUND));
    let s = helpers::user_switched(10);
    assert_eq!(s.required_permissions, vec![perm::MANAGE_USERS.to_string()]);
    let b = helpers::boot_completed(0, None);
    assert!(b.intent.has_flag(flags::FLAG_RECEIVER_NO_ABORT));
    assert!(b.intent.has_flag(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND));
    assert!(b.intent.has_flag(flags::FLAG_RECEIVER_OFFLOAD));
    assert_eq!(b.required_permissions, vec![perm::RECEIVE_BOOT_COMPLETED.to_string()]);
    let st = helpers::user_starting(10, 5);
    assert!(st.ordered && st.result_to.is_some());
    let c = helpers::package_changed("p", 10001, &["p"], true, 0);
    assert!(!c.intent.has_flag(flags::FLAG_RECEIVER_REGISTERED_ONLY));
    assert!(c.intent.get_bool_extra("android.intent.extra.DONT_KILL_APP", false));
    let r = helpers::package_removed("p", 10001, true, true, false, false, 0);
    assert!(r.intent.get_bool_extra("android.intent.extra.REPLACING", false));
    assert!(r.intent.get_bool_extra("android.intent.extra.DATA_REMOVED", false));
}

#[test]
fn user_switched_is_delivered_to_registered_receivers_holding_manage_users_only() {
    let mut w = World::new();
    w.env.protected.insert(actions::USER_SWITCHED.into());
    w.env.grant(APP1, perm::MANAGE_USERS);
    let a = w.attach(100, APP1, "com.a");
    let b = w.attach(200, APP2, "com.b");
    let (ra, _) = w.register(a, "com.a", flt(actions::USER_SWITCHED));
    w.register(b, "com.b", flt(actions::USER_SWITCHED));
    w.send(helpers::user_switched(0)).unwrap();
    assert_eq!(w.registered_order(), vec![ra], "foreground broadcasts are not delayed");
}
