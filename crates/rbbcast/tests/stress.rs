//! Performance (no quadratic behaviour) and randomized invariant checks.
#![allow(unused_must_use)]
mod common;
use common::*;
use rbbcast::consts::*;
use rbbcast::*;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const INC: u32 = flags::FLAG_RECEIVER_INCLUDE_BACKGROUND;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

fn big_world(nproc: i32, per_proc: usize) -> World {
    let mut w = World::new();
    for p in 0..nproc {
        let pkg = format!("com.p{}", p);
        let uid = 10200 + p;
        w.env.pkg_uid.insert(pkg.clone(), uid);
        for k in 0..4 {
            w.env.receivers.push(
                ReceiverInfo::new(&pkg, &format!("{}.R{}", pkg, k), uid).filter(flt(&format!("A{}", k)).priority(k as i32)),
            );
        }
        let t = w.attach(2000 + p, uid, &pkg);
        for k in 0..per_proc {
            w.register(t, &pkg, flt(&format!("A{}", k % 10))).1.unwrap();
        }
    }
    w
}

fn run_load(n: usize) -> (std::time::Duration, usize) {
    let mut w = big_world(16, 8);
    let t0 = Instant::now();
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for i in 0..n {
        let act = format!("A{}", rng.below(10));
        let mut args = BroadcastArgs::new(Intent::new(&act).with_flags(INC), SYSTEM_UID, 0);
        if i % 5 == 0 {
            args = args.ordered();
        }
        w.send(args).unwrap();
        if i % 50 == 49 {
            w.advance(600);
            w.drive();
            w.log.clear();
            w.clear_log();
        }
    }
    // let everything settle
    for _ in 0..50 {
        w.advance(1_000);
        w.drive();
        w.clear_log();
    }
    assert!(w.b.is_idle(), "{}", w.b.dump());
    (t0.elapsed(), w.b.stats().deliveries_scheduled as usize)
}

#[test]
fn ten_thousand_broadcasts_are_processed_without_quadratic_slowdown() {
    let (t_small, d_small) = run_load(2_500);
    let (t_big, d_big) = run_load(10_000);
    assert!(d_big > 3 * d_small, "{} vs {}", d_big, d_small);
    let ratio = t_big.as_secs_f64() / t_small.as_secs_f64().max(1e-6);
    eprintln!("2.5k: {:?} ({} deliveries)  10k: {:?} ({} deliveries)  ratio {:.2}", t_small, d_small, t_big, d_big, ratio);
    // linear work would be ~4x; quadratic ~16x
    assert!(ratio < 9.0, "scaling ratio {ratio:.2} suggests super-linear behaviour");
    assert!(t_big.as_secs() < 60, "10k broadcasts took {:?}", t_big);
}

#[test]
fn ten_thousand_ordered_broadcasts_to_one_process_scale_linearly() {
    fn run(n: usize) -> std::time::Duration {
        let mut w = World::new();
        let t = w.attach(100, APP1, "com.a");
        for p in 0..5 {
            w.register(t, "com.a", flt("X").priority(p)).1.unwrap();
        }
        let t0 = Instant::now();
        for _ in 0..n {
            w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered()).unwrap();
            w.drive();
            w.clear_log();
        }
        assert!(w.b.is_idle());
        t0.elapsed()
    }
    let a = run(2_000);
    let b = run(8_000);
    let ratio = b.as_secs_f64() / a.as_secs_f64().max(1e-6);
    assert!(ratio < 9.0, "ratio {ratio:.2}");
}

#[test]
fn one_ordered_broadcast_with_many_receivers_is_not_quadratic() {
    fn run(n: usize) -> std::time::Duration {
        let mut w = World::new();
        let mut threads = Vec::new();
        for p in 0..n {
            threads.push(w.attach(1000 + p as i32, 10300 + p as i32, &format!("com.q{}", p)));
        }
        for (p, t) in threads.iter().enumerate() {
            w.register(*t, &format!("com.q{}", p), flt("X").priority((n - p) as i32)).1.unwrap();
        }
        let t0 = Instant::now();
        w.send(BroadcastArgs::new(Intent::new("X"), SYSTEM_UID, 0).ordered().result_to(1, None)).unwrap();
        w.drive();
        assert_eq!(w.finished_bcasts().len(), 1);
        assert!(w.b.is_idle());
        t0.elapsed()
    }
    let a = run(500);
    let b = run(2_000);
    let ratio = b.as_secs_f64() / a.as_secs_f64().max(1e-6);
    assert!(ratio < 12.0, "ratio {ratio:.2} (linear would be 4)");
}

#[test]
fn many_pending_replace_pending_broadcasts_do_not_pile_up() {
    let mut w = World::new();
    w.env.receivers.push(recv("com.a", "com.a.B", APP1, "B"));
    let a = w.attach(100, APP1, "com.a");
    w.register(a, "com.a", flt("R")).1.unwrap();
    w.send_system(Intent::new("B").with_flags(INC)); // keep it busy
    for i in 0..5_000 {
        w.send_system(Intent::new("R").with_flags(flags::FLAG_RECEIVER_REPLACE_PENDING).with_extra("i", Value::Int(i)));
    }
    assert_eq!(w.b.pending_receivers(), 2, "one active, one (latest) pending");
    w.finish(a);
    let last = w.registered().last().unwrap().intent.get_int_extra("i", -1);
    assert_eq!(last, 4_999);
}

// ------------------------------------------------------------------------------------------
// randomized invariants

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Reg(u64),
    Man(u8),
}

struct Sim {
    w: World,
    rng: Rng,
    cursor: usize,
    incarnation: i32,
    live: HashMap<usize, (i32, u64)>, // proc index -> (pid, thread)
    outstanding: HashMap<i32, (u64, bool)>,
    ordered_active: HashSet<u64>,
    last_prio: HashMap<u64, i32>,
    delivered: HashSet<(u64, Key)>,
    completed: HashMap<u64, u32>,
    seen_bcast: HashSet<u64>,
    prio_of_reg: HashMap<u64, i32>,
    regs: Vec<(usize, u64)>,
    pending_starts: Vec<String>,
}

const NP: usize = 6;

impl Sim {
    fn new(seed: u64) -> Sim {
        let mut w = World::new();
        for p in 0..NP {
            let pkg = format!("p{}", p);
            let uid = 10400 + p as i32;
            w.env.pkg_uid.insert(pkg.clone(), uid);
            if p % 2 == 0 {
                w.env.grant(uid, "P");
            }
            let mut r = ReceiverInfo::new(&pkg, &format!("{}.R", pkg), uid);
            for a in 0..6 {
                r = r.filter(flt(&format!("A{}", a)).priority((p % 3) as i32));
            }
            w.env.receivers.push(r);
        }
        Sim {
            w,
            rng: Rng(seed),
            cursor: 0,
            incarnation: 0,
            live: HashMap::new(),
            outstanding: HashMap::new(),
            ordered_active: HashSet::new(),
            last_prio: HashMap::new(),
            delivered: HashSet::new(),
            completed: HashMap::new(),
            seen_bcast: HashSet::new(),
            prio_of_reg: HashMap::new(),
            regs: Vec::new(),
            pending_starts: Vec::new(),
        }
    }

    fn attach(&mut self, p: usize) {
        if self.live.contains_key(&p) {
            return;
        }
        self.incarnation += 1;
        let pid = 3000 + self.incarnation;
        let thread = self.w.attach(pid, 10400 + p as i32, &format!("p{}", p));
        self.live.insert(p, (pid, thread));
        self.observe();
    }

    fn kill(&mut self, p: usize) {
        if let Some((pid, _)) = self.live.remove(&p) {
            if let Some((bid, ordered)) = self.outstanding.remove(&pid) {
                if ordered {
                    self.ordered_active.remove(&bid);
                }
            }
            self.regs.retain(|(pi, _)| *pi != p);
            self.w.die(pid);
            self.observe();
        }
    }

    fn observe(&mut self) {
        while self.cursor < self.w.log.len() {
            let e = self.w.log[self.cursor].clone();
            self.cursor += 1;
            match e {
                Effect::DeliverToRegistered(d) => {
                    self.seen_bcast.insert(d.broadcast);
                    let key = Key::Reg(d.receiver.0);
                    assert!(self.delivered.insert((d.broadcast, key)), "duplicate delivery {:?}", key);
                    if !d.assume_delivered {
                        let prio = self.prio_of_reg.get(&d.receiver.0).copied().unwrap_or(0);
                        self.blocking(d.pid, d.broadcast, d.ordered, prio);
                    } else if d.ordered {
                        panic!("ordered delivery cannot be assumed");
                    }
                }
                Effect::DeliverToManifest(d) => {
                    self.seen_bcast.insert(d.broadcast);
                    let idx = d.receiver.component.package[1..].parse::<u8>().unwrap();
                    assert!(self.delivered.insert((d.broadcast, Key::Man(idx))), "duplicate manifest delivery");
                    self.blocking(d.pid, d.broadcast, d.ordered, (idx % 3) as i32);
                }
                Effect::Skipped(s) => {
                    self.seen_bcast.insert(s.broadcast);
                }
                Effect::Anr(a) => {
                    if let Some((bid, ordered)) = self.outstanding.remove(&a.pid) {
                        if ordered {
                            self.ordered_active.remove(&bid);
                        }
                    }
                }
                Effect::StartProcess(sp) => {
                    self.seen_bcast.insert(sp.broadcast);
                    self.pending_starts.push(sp.process_name.clone());
                }
                Effect::BroadcastCompleted { broadcast, .. } => {
                    *self.completed.entry(broadcast).or_default() += 1;
                }
                _ => {}
            }
        }
    }

    fn blocking(&mut self, pid: i32, bid: u64, ordered: bool, prio: i32) {
        assert!(
            !self.outstanding.contains_key(&pid),
            "process {} got a second blocking delivery while one is outstanding",
            pid
        );
        if ordered {
            assert!(self.ordered_active.insert(bid), "two receivers of ordered broadcast {} at once", bid);
            let last = self.last_prio.entry(bid).or_insert(i32::MAX);
            assert!(prio <= *last, "ordered broadcast {} went up in priority ({} after {})", bid, prio, last);
            *last = prio;
        }
        self.outstanding.insert(pid, (bid, ordered));
    }

    fn step(&mut self) {
        let r = self.rng.below(100);
        match r {
            0..=29 => {
                let act = format!("A{}", self.rng.below(6));
                let mut i = Intent::new(&act);
                if self.rng.chance(50) {
                    i.flags |= INC;
                }
                if self.rng.chance(15) {
                    i.flags |= flags::FLAG_RECEIVER_FOREGROUND;
                }
                if self.rng.chance(15) {
                    i.flags |= flags::FLAG_RECEIVER_REPLACE_PENDING;
                }
                if self.rng.chance(10) {
                    i.flags |= flags::FLAG_RECEIVER_REGISTERED_ONLY;
                }
                let mut a = BroadcastArgs::new(i, SYSTEM_UID, 0);
                if self.rng.chance(35) {
                    a = a.ordered();
                }
                if self.rng.chance(20) {
                    a = a.require("P");
                }
                if self.rng.chance(20) {
                    a = a.result_to(55, None);
                    if !a.ordered && false {
                        unreachable!()
                    }
                }
                if self.rng.chance(10) {
                    a = a.exclude_package(&format!("p{}", self.rng.below(NP as u64)));
                }
                let _ = self.w.send(a);
            }
            30..=44 => {
                let p = self.rng.below(NP as u64) as usize;
                if let Some((_, thread)) = self.live.get(&p).copied() {
                    let prio = self.rng.below(4) as i32;
                    let act = format!("A{}", self.rng.below(6));
                    let (rid, r) = self.w.register(thread, &format!("p{}", p), flt(&act).priority(prio));
                    if r.is_ok() {
                        self.prio_of_reg.insert(rid, prio);
                        self.regs.push((p, rid));
                    }
                } else {
                    self.attach(p);
                }
            }
            45..=49 => {
                if !self.regs.is_empty() {
                    let i = self.rng.below(self.regs.len() as u64) as usize;
                    let (_, rid) = self.regs.swap_remove(i);
                    let e = self.w.b.unregister_receiver(&self.w.env, self.w.now, BinderId(rid));
                    self.w.push(e);
                }
            }
            50..=54 => {
                let p = self.rng.below(NP as u64) as usize;
                self.kill(p);
            }
            55..=57 => {
                let p = self.rng.below(NP as u64) as usize;
                if let Some((pid, _)) = self.live.get(&p).copied() {
                    let st = ProcessState { freezable: self.rng.chance(50), ..Default::default() };
                    let e = self.w.b.set_process_state(&self.w.env, self.w.now, pid, st);
                    self.w.push(e);
                }
            }
            58..=82 => {
                // finish a random outstanding delivery
                if !self.outstanding.is_empty() {
                    let mut pids: Vec<i32> = self.outstanding.keys().copied().collect();
                    pids.sort();
                    let pid = pids[self.rng.below(pids.len() as u64) as usize];
                    let (bid, ordered) = self.outstanding.remove(&pid).unwrap();
                    if ordered {
                        self.ordered_active.remove(&bid);
                    }
                    let abort = self.rng.chance(10);
                    self.w.finish_with(1000 + pid as u64, 1, Some("r"), abort);
                }
            }
            83..=92 => {
                let ms = self.rng.below(1_500);
                self.w.advance(ms);
            }
            _ => {
                // zygote answers a pending start
                if let Some(name) = self.pending_starts.pop() {
                    let p: usize = name[1..].parse().unwrap();
                    if self.rng.chance(85) {
                        self.attach(p);
                    } else {
                        let e = self.w.b.process_start_failed(&self.w.env, self.w.now, &name, 10400 + p as i32);
                        self.w.push(e);
                    }
                }
            }
        }
        self.observe();
    }

    fn quiesce(&mut self) {
        for round in 0..400 {
            self.observe();
            // attach every pending start, finish every outstanding delivery
            while let Some(name) = self.pending_starts.pop() {
                let p: usize = name[1..].parse().unwrap();
                self.attach(p);
            }
            let mut pids: Vec<i32> = self.outstanding.keys().copied().collect();
            pids.sort();
            for pid in pids {
                if let Some((bid, ordered)) = self.outstanding.remove(&pid) {
                    if ordered {
                        self.ordered_active.remove(&bid);
                    }
                    self.w.finish_with(1000 + pid as u64, 0, None, false);
                    self.observe();
                }
            }
            for p in 0..NP {
                if let Some((pid, _)) = self.live.get(&p).copied() {
                    let e = self.w.b.set_process_state(&self.w.env, self.w.now, pid, ProcessState::default());
                    self.w.push(e);
                }
            }
            self.w.advance(130_000);
            self.observe();
            if self.w.b.is_idle() && self.outstanding.is_empty() && self.pending_starts.is_empty() {
                return;
            }
            let _ = round;
        }
        panic!("did not quiesce:\n{}", self.w.b.dump());
    }
}

#[test]
fn random_operations_keep_the_delivery_invariants() {
    let seeds: u64 = std::env::var("RBBCAST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let (mut deliveries, mut skips, mut anrs) = (0usize, 0u64, 0u64);
    for seed in 1..=seeds {
        let mut s = Sim::new(seed.wrapping_mul(0x2545F4914F6CDD1D) | 1);
        for p in 0..NP {
            if p % 2 == 0 {
                s.attach(p);
            }
        }
        for _ in 0..1_500 {
            s.step();
        }
        s.quiesce();
        // every broadcast that had any receiver activity completed exactly once
        for b in &s.seen_bcast {
            let n = s.completed.get(b).copied().unwrap_or(0);
            assert_eq!(n, 1, "seed {}: broadcast {} completed {} times", seed, b, n);
        }
        assert_eq!(s.w.b.pending_receivers(), 0, "seed {}", seed);
        assert_eq!(s.w.b.running_queues(), 0, "seed {}", seed);
        deliveries += s.delivered.len();
        skips += s.w.b.stats().skipped + s.w.b.stats().failures;
        anrs += s.w.b.stats().timeouts;
    }
    eprintln!("random sim: {} deliveries, {} skipped/failed, {} timeouts", deliveries, skips, anrs);
    assert!(deliveries as u64 > seeds * 100, "the simulation must actually deliver things");
    assert!(skips > 0 && anrs > 0, "and exercise skips and ANRs");
}

#[test]
fn the_core_can_move_between_threads() {
    fn assert_send<T: Send>() {}
    assert_send::<Broadcaster>();
    assert_send::<Effect>();
    assert_send::<BroadcastArgs>();
}
