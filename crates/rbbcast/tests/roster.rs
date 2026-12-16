//! The manifest receiver roster changes under the engine's feet: a package is installed, reinstalled with another uid, removed.
//!
//! Found by stage 5 of the Android boot rig (docs/SYSTEM.md F70): the shell's explicit `PING` to the test app's `HelloReceiver` was
//! "accepted" and then never delivered, right after the app's `PACKAGE_FIRST_LAUNCH`. The engine had built its per-user receiver index at
//! the FIRST broadcast of the boot and nobody told it that the package was installed (or reinstalled, with another uid) since, so the
//! broadcast either resolved nothing (0 receivers: "0 effects") or a receiver with the previous install's uid, whose queue waited
//! for a process (name, old uid) that never came and held the single cold-start slot until it was abandoned.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;

const PKG: &str = "com.hello";
const CLS: &str = "com.hello.HelloReceiver";
const PING: &str = "com.hello.PING";

fn hello(uid: i32) -> ReceiverInfo {
    ReceiverInfo::new(PKG, CLS, uid).filter(flt(PING))
}

/// `am broadcast com.hello/.HelloReceiver com.hello.PING` from the shell (FLAG_INCLUDE_STOPPED_PACKAGES: rbtest sets it).
fn ping() -> BroadcastArgs {
    BroadcastArgs::new(Intent::new(PING).with_component(PKG, CLS).with_flags(flags::FLAG_INCLUDE_STOPPED_PACKAGES), SHELL_UID, 0)
}

/// Any broadcast: it makes the engine build its index (stage 5: the boot's BATTERY_LEVEL_CHANGED).
fn first_broadcast_of_the_boot(w: &mut World) {
    w.send_system(Intent::new("android.intent.action.BATTERY_LEVEL_CHANGED"));
    w.drive();
    w.clear_log();
}

#[test]
fn a_package_installed_after_the_first_broadcast_receives_its_explicit_broadcast() {
    let mut w = World::new();
    w.env.pkg_uid.insert(PKG.into(), 10098);
    first_broadcast_of_the_boot(&mut w);

    // the install
    w.env.reinstall(PKG, vec![hello(10098)]);
    w.spawnable(PKG, 150, 10098);
    w.send(ping()).unwrap();
    w.drive();
    assert_eq!(w.manifest_order(), vec!["com.hello/.HelloReceiver"], "an installed receiver is found: {:?}", w.log);
    assert_eq!(w.starts().len(), 1, "cold: the process is started once");
}

#[test]
fn a_reinstall_with_another_uid_is_delivered_to_the_new_uid_without_a_stale_cold_start() {
    // stage 5 on a phone that already had the test app: `uninstall` + `install` gave uid 10103 where the index still had 10098
    let mut w = World::new();
    w.env.pkg_uid.insert(PKG.into(), 10098);
    w.env.receivers.push(hello(10098));
    first_broadcast_of_the_boot(&mut w);

    w.env.reinstall(PKG, vec![hello(10103)]);
    w.env.pkg_uid.insert(PKG.into(), 10103);
    // the app runs (started by `am startservice`) and is attached when the PING arrives
    let thread = w.attach(161, 10103, PKG);
    w.clear_log();
    w.send(ping()).unwrap();
    assert!(w.starts().is_empty(), "no process start for a process that is running: {:?}", w.log);
    let m = w.manifest();
    assert_eq!(m.len(), 1, "delivered at once, no waiting: {:?}", w.log);
    assert_eq!((m[0].pid, m[0].receiver.uid, m[0].app_thread.0), (161, 10103, thread));
    w.finish(thread);
    assert!(w.b.is_idle());

    // and the engine is not left waiting for the process of the previous uid: another app's cold start goes ahead right away
    w.env.reinstall("com.other", vec![ReceiverInfo::new("com.other", "com.other.R", 10104).filter(flt("X"))]);
    w.spawnable("com.other", 170, 10104);
    w.clear_log();
    w.send_system(Intent::new("X").with_flags(flags::FLAG_RECEIVER_INCLUDE_BACKGROUND));
    assert_eq!(w.starts().len(), 1, "the one cold-start slot is free: {:?}", w.log);
}

#[test]
fn a_removed_package_receives_nothing_and_blocks_nothing() {
    let mut w = World::new();
    w.env.pkg_uid.insert(PKG.into(), 10098);
    w.env.receivers.push(hello(10098));
    first_broadcast_of_the_boot(&mut w);
    w.env.reinstall(PKG, vec![]);
    w.send(ping()).unwrap();
    assert!(w.manifest().is_empty() && w.starts().is_empty(), "{:?}", w.log);
    assert!(w.b.is_idle());
}

#[test]
fn a_component_disabled_since_the_index_was_built_is_skipped() {
    let mut w = World::new();
    w.env.pkg_uid.insert(PKG.into(), 10098);
    w.env.receivers.push(hello(10098));
    w.attach(150, 10098, PKG);
    first_broadcast_of_the_boot(&mut w);
    w.env.reinstall(PKG, vec![hello(10098).enabled(false)]);
    w.send(ping()).unwrap();
    assert!(w.manifest().is_empty(), "disabled receivers get nothing: {:?}", w.log);
}

/// The sequence of the stage 5 flake, many orders: random installs / reinstalls with a new uid / removals / explicit broadcasts / app starts.
/// After every roster change the next explicit broadcast must reach exactly the receiver the roster says (or nobody), through a running
/// process of the CURRENT uid, with no process start for a running process and nothing left pending.
#[test]
fn explicit_broadcasts_always_follow_the_current_roster() {
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }
    for seed in 1..=300u64 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0xD6E8_FEB8_6659_FD93));
        let mut w = World::new();
        let mut uid_now: Option<i32> = None; // the roster: None = not installed
        let mut next_uid = 10100;
        let mut pid = 200;
        let mut running: Option<(i32, i32, u64)> = None; // (pid, uid, thread)
        first_broadcast_of_the_boot(&mut w);
        for step in 0..40 {
            match rng.below(4) {
                0 => {
                    // install / reinstall: a reinstall after an uninstall gets a new uid; a replace keeps it
                    let keep = uid_now.is_some() && rng.below(2) == 0;
                    let uid = if keep { uid_now.unwrap() } else { next_uid += 1; next_uid };
                    if !keep {
                        // the old process of the old uid died with the uninstall
                        if let Some((p, _, _)) = running.take() {
                            w.die(p);
                        }
                    }
                    w.env.reinstall(PKG, vec![hello(uid)]);
                    w.env.pkg_uid.insert(PKG.into(), uid);
                    uid_now = Some(uid);
                }
                1 => {
                    // uninstall
                    if let Some((p, _, _)) = running.take() {
                        w.die(p);
                    }
                    w.env.reinstall(PKG, vec![]);
                    uid_now = None;
                }
                2 => {
                    // `am startservice`: the process of the current uid runs
                    if let (Some(uid), None) = (uid_now, running) {
                        pid += 1;
                        let t = w.attach(pid, uid, PKG);
                        running = Some((pid, uid, t));
                    }
                }
                _ => {
                    w.clear_log();
                    w.send(ping()).unwrap();
                    match (uid_now, running) {
                        (None, _) => assert!(w.manifest().is_empty() && w.starts().is_empty(), "seed {seed} step {step}: {:?}", w.log),
                        (Some(uid), Some((p, _, t))) => {
                            let m = w.manifest();
                            assert_eq!(m.len(), 1, "seed {seed} step {step}: {:?}", w.log);
                            assert_eq!((m[0].pid, m[0].receiver.uid), (p, uid), "seed {seed} step {step}");
                            assert!(w.starts().is_empty(), "seed {seed} step {step}: {:?}", w.log);
                            w.finish(t);
                        }
                        (Some(uid), None) => {
                            // cold: exactly one start, for the current uid; the zygote answers
                            assert!(w.manifest().is_empty(), "seed {seed} step {step}");
                            let s = w.starts();
                            assert_eq!(s.len(), 1, "seed {seed} step {step}: {:?}", w.log);
                            assert_eq!(s[0].uid, uid, "seed {seed} step {step}: a start for a stale uid");
                            pid += 1;
                            w.spawnable(PKG, pid, uid);
                            w.drive();
                            assert_eq!(w.manifest().len(), 1, "seed {seed} step {step}: {:?}", w.log);
                            running = Some((pid, uid, 1000 + pid as u64));
                        }
                    }
                    assert!(w.b.is_idle(), "seed {seed} step {step}: left pending: {}", w.b.dump());
                }
            }
        }
    }
}
