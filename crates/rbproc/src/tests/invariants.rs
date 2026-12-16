//! Random-operation invariants: drive the manager with pseudo-random calls (including nonsense
//! ones) and check that its tables stay consistent after every step.

use std::collections::BTreeMap;

use super::common::*;
use crate::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> Option<T> {
        if v.is_empty() { None } else { Some(v[self.below(v.len())]) }
    }
}

pub fn check(pm: &ProcessManager) {
    // processes
    for (&(ref name, uid), &id) in pm.by_name.iter() {
        let p = pm.procs.get(&id).unwrap_or_else(|| panic!("by_name -> missing proc {:?}", id));
        assert_eq!((&p.process_name, p.uid), (name, uid));
    }
    for (&pid, &id) in pm.by_pid.iter() {
        let p = pm.procs.get(&id).unwrap_or_else(|| panic!("by_pid -> missing proc {:?}", id));
        assert_eq!(p.pid, pid, "by_pid key matches the record's pid");
    }
    for p in pm.procs.values() {
        if p.pid > 0 {
            assert_eq!(pm.by_pid.get(&p.pid), Some(&p.id), "process with a pid is in by_pid: {:?}", p.id);
        }
        if p.thread.is_some() {
            assert!(p.pid > 0, "an attached process has a pid");
        }
        if !p.persistent {
            // every non-persistent record is reachable by name (or is being dropped)
            assert_eq!(
                pm.by_name.get(&(p.process_name.clone(), p.uid)),
                Some(&p.id),
                "record {:?} {} not in by_name",
                p.id,
                p.process_name
            );
        }
        for s in &p.services.running_services {
            let sr = pm.services.get(s).unwrap_or_else(|| panic!("running service {:?} missing", s));
            if !p.persistent {
                assert_eq!(sr.app, Some(p.id), "running service points back to its process: {:?} proc {:?} iso {} killed {} pid {} thread {:?} destroying {} nesting {} start_req {}", s, p.id, p.isolated, p.killed, p.pid, p.thread, sr.destroying, sr.execute_nesting, sr.start_requested);
            }
        }
        for c in &p.services.connections {
            let cr = pm.conns.get(c).unwrap_or_else(|| panic!("client connection {:?} missing", c));
            assert_eq!(cr.client, p.id);
        }
        for s in &p.services.executing_services {
            assert!(pm.services.contains_key(s));
        }
        for c in &p.providers.con_providers {
            let pc = pm.pconns.get(c).unwrap_or_else(|| panic!("provider connection {:?} missing", c));
            assert_eq!(pc.client, p.id);
            assert!(pm.providers.get(&pc.provider).unwrap().connections.contains(c));
        }
        for c in p.providers.pub_providers.values() {
            assert!(pm.providers.contains_key(c));
        }
        if p.freezer.frozen && !p.killed_by_am {
            assert_eq!(
                p.state.cur_capability & ALL_CPU_TIME_CAPABILITIES,
                0,
                "a frozen process must not hold CPU-time capabilities: {:?} adj {}",
                p.id,
                p.state.cur_adj
            );
        }
        if p.is_running() && !p.pending_finish_attach && !p.killed_by_am && !p.removed {
            assert_eq!(p.state.set_adj, p.state.cur_adj, "applied adj is current for {:?}", p.id);
            assert!((-1000..=CACHED_APP_MAX_ADJ).contains(&p.state.cur_adj), "adj {} out of range", p.state.cur_adj);
            assert_ne!(p.state.cur_proc_state, PROCESS_STATE_NONEXISTENT);
            if p.state.cur_adj >= CACHED_APP_MIN_ADJ {
                assert!(p.state.cur_proc_state >= PROCESS_STATE_SERVICE || p.state.cur_adj > 0, "cached adj with a foreground state");
            }
        }
    }
    // uid records
    let mut per_uid: BTreeMap<Uid, u32> = BTreeMap::new();
    for id in pm.by_name.values() {
        *per_uid.entry(pm.procs[id].uid).or_default() += 1;
    }
    for (uid, u) in pm.uids.iter() {
        assert_eq!(per_uid.get(uid).copied().unwrap_or(0), u.num_procs, "uid {} num_procs", uid);
        assert!(u.num_procs > 0);
    }
    for uid in per_uid.keys() {
        assert!(pm.uids.contains_key(uid), "uid record for {}", uid);
    }
    // services
    for s in pm.services.values() {
        if let Some(a) = s.app {
            let p = pm.procs.get(&a).unwrap_or_else(|| panic!("service {:?} app {:?} missing", s.id, a));
            assert!(p.thread.is_some(), "a service's app is attached");
            assert!(
                p.services.running_services.contains(&s.id) || s.destroying || p.persistent,
                "service {:?} not in its app's running set",
                s.id
            );
        }
        for list in s.connections.values() {
            for c in list {
                let cr = pm.conns.get(c).unwrap_or_else(|| panic!("service connection {:?} missing", c));
                assert_eq!(cr.service, s.id);
            }
        }
        for b in s.bindings.values() {
            assert_eq!(pm.bindings.get(b).unwrap().service, s.id);
        }
        assert!(s.execute_nesting >= 0);
    }
    for (key, id) in pm.services_by_name.iter() {
        let s = pm.services.get(id).unwrap();
        assert_eq!((s.user_id, &s.name), (key.0, &key.1));
    }
    for c in pm.conns.values() {
        assert!(pm.services.contains_key(&c.service), "connection to missing service");
        assert!(pm.procs.contains_key(&c.client), "connection from missing client");
        assert!(pm.procs[&c.client].services.connections.contains(&c.id));
        let b = pm.bindings.get(&c.binding).unwrap();
        assert!(b.apps.get(&c.client).unwrap().connections.contains(&c.id));
        assert!(pm.conns_by_handle.get(&c.conn).unwrap().contains(&c.id));
    }
    for b in pm.bindings.values() {
        for (cl, ab) in &b.apps {
            assert_eq!(*cl, ab.client);
            assert!(!ab.connections.is_empty(), "empty app binding is removed");
        }
    }
    for list in [&pm.pending_services, &pm.restarting_services, &pm.destroying_services] {
        for s in list.iter() {
            assert!(pm.services.contains_key(s), "list entry {:?} missing", s);
        }
    }
    // providers
    for c in pm.pconns.values() {
        assert!(pm.procs.contains_key(&c.client));
        assert!(pm.providers.contains_key(&c.provider));
        assert!(c.total_ref_count() > 0 || pm.timers.iter().any(|t| matches!(t.probe_kind(), TimerKindProbe::Removal(x) if x == c.id)));
    }
    for p in pm.providers.values() {
        for c in &p.connections {
            assert!(pm.pconns.contains_key(c), "provider connection {:?} missing", c);
        }
        if let Some(pr) = p.proc {
            assert!(pm.procs.contains_key(&pr));
        }
    }
    for c in pm.launching_providers.iter() {
        assert!(pm.providers.contains_key(c));
    }
    for id in pm.provider_by_name.values().chain(pm.provider_by_class.values()) {
        assert!(pm.providers.contains_key(id), "provider map entry dangling");
    }
    // timers refer to live things
    for t in pm.timers.iter() {
        match &t.probe_kind() {
            TimerKindProbe::Proc(p) => assert!(pm.procs.contains_key(p), "timer for dead proc {:?}", t.kind),
            TimerKindProbe::Service(s) => assert!(pm.services.contains_key(s), "timer for dead service {:?}", t.kind),
            TimerKindProbe::Provider(p) => assert!(pm.providers.contains_key(p)),
            TimerKindProbe::Other => {}
            TimerKindProbe::Removal(_) => {}
        }
    }
    if let Some(t) = pm.top_app_for_test() {
        assert!(pm.procs.contains_key(&t));
    }
}

/// Test-side view of `TimerKind` (the real enum is crate-private to `manager`).
pub enum TimerKindProbe {
    Proc(ProcId),
    Service(ServiceId),
    Provider(ProviderId),
    Removal(ProviderConnId),
    Other,
}

impl crate::manager::Timer {
    pub fn probe_kind(&self) -> TimerKindProbe {
        use crate::manager::TimerKind::*;
        match &self.kind {
            ProcStart(p, _) | BindApp(p, _) | ServiceExec(p) | ServiceFgAnr(p, _) | ProviderPublish(p) | Freeze(p) => {
                TimerKindProbe::Proc(*p)
            }
            ServiceFg(s) | ServiceRestart(s) => TimerKindProbe::Service(*s),
            ProviderWait(p) => TimerKindProbe::Provider(*p),
            ProviderRemoval(c, _) => TimerKindProbe::Removal(*c),
            IdleUids | OomFollowUp => TimerKindProbe::Other,
        }
    }
}

struct Sim {
    w: World,
    rng: Rng,
    apps: Vec<AppInfo>,
    intents: Vec<IntentRef>,
    authorities: Vec<String>,
    next_conn: u64,
    last_adj: BTreeMap<Pid, i32>,
    known_pids: std::collections::BTreeSet<Pid>,
}

impl Sim {
    fn new(seed: u64) -> Self {
        let w = World::new();
        let mut apps = Vec::new();
        let mut intents = Vec::new();
        let mut authorities = Vec::new();
        for i in 0..5 {
            let mut app = w.app(&format!("r.app{}", i), 12000 + i);
            if i == 4 {
                app.target_sdk_version = 24;
            }
            w.db.lock().unwrap().bg_exempt.insert(app.uid);
            let svc = w.add_service(&app, &format!("r.app{}.Svc", i), |s| {
                s.foreground_service_type = FOREGROUND_SERVICE_TYPE_DATA_SYNC | FOREGROUND_SERVICE_TYPE_SHORT_SERVICE;
            });
            intents.push(svc);
            let auth = format!("r.auth{}", i);
            w.add_provider(&app, &format!("r.app{}.Prov", i), &auth, |_| {});
            authorities.push(auth);
            apps.push(app);
        }
        // one app with an isolated service
        let iso_app = w.app("r.iso", 12010);
        w.db.lock().unwrap().bg_exempt.insert(12010);
        intents.push(w.add_service(&iso_app, "r.iso.Svc", |s| s.flags |= SERVICE_FLAG_ISOLATED_PROCESS));
        apps.push(iso_app);
        Sim { w, rng: Rng(seed | 1), apps, intents, authorities, next_conn: 1, last_adj: BTreeMap::new(), known_pids: Default::default() }
    }

    fn live(&self) -> Vec<ProcId> {
        self.w.pm.procs.values().filter(|p| p.thread.is_some()).map(|p| p.id).collect()
    }

    fn step(&mut self) {
        let t = self.w.t;
        let op = self.rng.below(24);
        match op {
            0 | 1 => {
                let app = self.apps[self.rng.below(self.apps.len())].clone();
                let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Activity, "x"));
                req.from_background = self.rng.below(3) == 0;
                self.w.pm.start_process(t, req);
            }
            2 => {
                // zygote answers for a pending start
                let pend: Vec<ProcId> = self.w.pm.procs.values().filter(|p| p.pending_start).map(|p| p.id).collect();
                if let Some(p) = self.rng.pick(&pend) {
                    self.w.next_pid_for_sim();
                    let pid = self.w.sim_pid;
                    let seq = self.w.pm.process(p).unwrap().start_seq;
                    if self.w.pm.process_started(t, seq, pid) {
                        self.known_pids.insert(pid);
                    }
                }
            }
            3 => {
                let cand: Vec<ProcId> = self.w.pm.procs.values().filter(|p| p.pid > 0 && p.thread.is_none()).map(|p| p.id).collect();
                if let Some(p) = self.rng.pick(&cand) {
                    let (pid, uid, seq) = {
                        let r = self.w.pm.process(p).unwrap();
                        (r.pid, r.start_uid, r.start_seq)
                    };
                    self.w.pm.attach_application(t, pid, uid, ThreadHandle(pid as u64), seq);
                }
            }
            4 => {
                let cand: Vec<ProcId> = self.w.pm.procs.values().filter(|p| p.pending_finish_attach).map(|p| p.id).collect();
                if let Some(p) = self.rng.pick(&cand) {
                    let (pid, uid, seq) = {
                        let r = self.w.pm.process(p).unwrap();
                        (r.pid, r.start_uid, r.start_seq)
                    };
                    self.w.pm.finish_attach_application(t, pid, uid, seq);
                }
            }
            5 => {
                let pids: Vec<Pid> = self.w.pm.by_pid.keys().copied().collect();
                if let Some(pid) = self.rng.pick(&pids) {
                    self.w.pm.process_died(t, pid);
                }
            }
            6 | 7 => {
                let live = self.live();
                let caller = self.rng.pick(&live);
                let intent = self.intents[self.rng.below(self.intents.len())].clone();
                let (uid, pid) = caller.map(|c| (self.w.pm.process(c).unwrap().uid, self.w.pm.process(c).unwrap().pid)).unwrap_or((SYSTEM_UID, 1));
                let mut req = StartServiceRequest::new(caller, intent, uid, pid, "r");
                req.require_foreground = self.rng.below(4) == 0;
                let _ = self.w.pm.start_service(t, req);
            }
            8 => {
                let live = self.live();
                let caller = self.rng.pick(&live);
                let intent = self.intents[self.rng.below(self.intents.len())].clone();
                let _ = self.w.pm.stop_service(t, caller, intent, 0, 12000, 1);
            }
            9 | 10 => {
                let live = self.live();
                if let Some(c) = self.rng.pick(&live) {
                    let intent = self.intents[self.rng.below(self.intents.len())].clone();
                    self.next_conn += 1;
                    let flags = [BIND_AUTO_CREATE, BIND_AUTO_CREATE | BIND_IMPORTANT, 0, BIND_AUTO_CREATE | BIND_WAIVE_PRIORITY, BIND_AUTO_CREATE | BIND_ABOVE_CLIENT, BIND_AUTO_CREATE | BIND_NOT_FOREGROUND][self.rng.below(6)];
                    let r = self.w.pm.process(c).unwrap();
                    let req = BindServiceRequest {
                        caller: c,
                        intent,
                        connection: ConnHandle(self.next_conn),
                        flags,
                        instance_name: None,
                        calling_package: "r".into(),
                        calling_pid: r.pid,
                        calling_uid: r.uid,
                        user: 0,
                        activity_visible: false,
                        from_background: false,
                    };
                    let _ = self.w.pm.bind_service(t, req);
                }
            }
            11 => {
                let handles: Vec<ConnHandle> = self.w.pm.conns_by_handle.keys().copied().collect();
                if let Some(h) = self.rng.pick(&handles) {
                    self.w.pm.unbind_service(t, h);
                }
            }
            12 | 13 => self.run_app_callbacks(),
            14 | 15 => {
                let ms = [0, 1, 500, 1000, 5000, 10_000, 20_000, 40_000, 61_000][self.rng.below(9)];
                self.w.t += ms;
                self.w.pm.tick(self.w.t);
            }
            16 => {
                let live = self.live();
                if let Some(c) = self.rng.pick(&live) {
                    let r = self.w.pm.process(c).unwrap();
                    let auth = self.authorities[self.rng.below(self.authorities.len())].clone();
                    let req = GetProviderRequest {
                        caller: Some(c),
                        name: auth,
                        calling_uid: r.uid,
                        calling_package: "r".into(),
                        user: 0,
                        stable: self.rng.below(2) == 0,
                        external_token: None,
                    };
                    let _ = self.w.pm.get_content_provider(t, req);
                }
            }
            17 => {
                // publish what a running process was asked to host
                let cand: Vec<ProcId> = self.w.pm.procs.values().filter(|p| p.thread.is_some() && !p.providers.pub_providers.is_empty()).map(|p| p.id).collect();
                if let Some(p) = self.rng.pick(&cand) {
                    let classes: Vec<String> = self.w.pm.process(p).unwrap().providers.pub_providers.keys().cloned().collect();
                    let pubs = classes.into_iter().map(|c| PublishedProvider { class_name: c, provider: BinderHandle(0x900 + p.0 as u64) }).collect();
                    let _ = self.w.pm.publish_content_providers(t, p, pubs);
                }
            }
            18 => {
                let conns: Vec<ProviderConnId> = self.w.pm.pconns.keys().copied().collect();
                if let Some(c) = self.rng.pick(&conns) {
                    let stable = self.w.pm.pconns[&c].stable_count > 0;
                    let _ = self.w.pm.remove_content_provider(t, c, stable);
                }
            }
            19 => {
                let live: Vec<ProcId> = self.w.pm.procs.keys().copied().collect();
                if let Some(c) = self.rng.pick(&live) {
                    match self.rng.below(4) {
                        0 => self.w.pm.kill_process(t, c, EXIT_REASON_OTHER, "sim"),
                        1 => {
                            let _ = self.w.pm.app_crashed(t, c, "s", "l");
                        }
                        2 => self.w.pm.remove_process(t, c, true, "sim"),
                        _ => self.w.pm.unfreeze_temporarily(t, c, UnfreezeReason::BinderTxns),
                    }
                }
            }
            20 => {
                let live = self.live();
                let top = self.rng.pick(&live);
                if let Some(c) = top {
                    let mut a = self.w.pm.process(c).unwrap().activities.clone();
                    a.has_activities = true;
                    a.visible = self.rng.below(2) == 0;
                    a.is_home = self.rng.below(5) == 0;
                    a.is_previous = self.rng.below(5) == 0;
                    self.w.pm.set_activity_state(t, c, a);
                }
                self.w.pm.set_top_app(t, if self.rng.below(5) == 0 { None } else { top });
            }
            21 => {
                let sids: Vec<ServiceId> = self.w.pm.services.keys().copied().collect();
                if let Some(s) = self.rng.pick(&sids) {
                    let id = (self.rng.below(3)) as i32;
                    let ty = [FOREGROUND_SERVICE_TYPE_DATA_SYNC, FOREGROUND_SERVICE_TYPE_SHORT_SERVICE, FOREGROUND_SERVICE_TYPE_MANIFEST][self.rng.below(3)];
                    let _ = self.w.pm.set_service_foreground(t, s, id, Some(NotificationRef(1)), 0, ty);
                }
            }
            22 => {
                self.w.pm.set_awake(t, self.rng.below(2) == 0);
            }
            _ => {
                if self.rng.below(6) == 0 {
                    let app = self.apps[self.rng.below(self.apps.len())].clone();
                    self.w.pm.force_stop_package(t, &app.package_name, 0);
                } else {
                    self.w.pm.set_receiving_broadcast(
                        t,
                        self.live().first().copied().unwrap_or(ProcId(0)),
                        [None, Some(SCHED_GROUP_DEFAULT)][self.rng.below(2)],
                    );
                }
            }
        }
        // drain effects and check the contract on them
        let fx = self.w.fx();
        for e in &fx {
            match e {
                Effect::SetOomAdj { pid, adj, .. } => {
                    assert!((-1000..=1000).contains(adj));
                    let prev = self.last_adj.insert(*pid, *adj);
                    assert_ne!(prev, Some(*adj), "SetOomAdj must only be emitted on change (pid {})", pid);
                }
                Effect::ProcessDied(d) => {
                    self.last_adj.remove(&d.pid);
                }
                Effect::UidChanged(u) => assert_ne!(u.change, 0),
                _ => {}
            }
        }
    }

    fn run_app_callbacks(&mut self) {
        let t = self.w.t;
        let batch = std::mem::take(&mut self.w.unhandled);
        for e in batch {
            match e {
                Effect::ScheduleCreateService { service, .. } => {
                    let _ = self.w.pm.service_done_executing(t, service, SERVICE_DONE_EXECUTING_ANON, 0, 0);
                }
                Effect::ScheduleBindService { service, binding, .. } => {
                    let _ = self.w.pm.publish_service(t, service, binding, Some(BinderHandle(0x100 + binding.0 as u64)));
                }
                Effect::ScheduleServiceArgs { service, args, .. } => {
                    for a in args {
                        let res = [START_STICKY, START_NOT_STICKY, START_REDELIVER_INTENT][self.rng.below(3)];
                        let _ = self.w.pm.service_done_executing(t, service, SERVICE_DONE_EXECUTING_START, a.start_id, res);
                    }
                }
                Effect::ScheduleUnbindService { service, binding, .. } => {
                    if self.rng.below(3) == 0 {
                        let _ = self.w.pm.unbind_finished(t, service, binding);
                    } else {
                        let _ = self.w.pm.service_done_executing(t, service, SERVICE_DONE_EXECUTING_ANON, 0, 0);
                    }
                }
                Effect::ScheduleStopService { service, .. } => {
                    let _ = self.w.pm.service_done_executing(t, service, SERVICE_DONE_EXECUTING_STOP, 0, 0);
                }
                Effect::KillProcess(k) => {
                    // the kernel kills it; the death arrives a bit later
                    if self.rng.below(2) == 0 {
                        self.w.pm.process_died(t, k.pid);
                    }
                }
                _ => {}
            }
        }
    }
}

impl World {
    pub fn next_pid_for_sim(&mut self) {
        self.sim_pid += 1;
    }
}

pub fn run(seed: u64, steps: usize) {
    let mut s = Sim::new(seed);
    for i in 0..steps {
        s.step();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&s.w.pm)));
        if let Err(e) = r {
            eprintln!("invariant violated at step {} (seed {})", i, seed);
            std::panic::resume_unwind(e);
        }
    }
}

#[test]
fn random_operations_keep_the_tables_consistent_seed_1() {
    run(0x1234_5678_9abc_def1, 1500);
}
#[test]
fn random_operations_keep_the_tables_consistent_seed_2() {
    run(0xdead_beef_cafe_f00d, 1500);
}
#[test]
fn random_operations_keep_the_tables_consistent_seed_3() {
    run(42, 1500);
}
#[test]
fn random_operations_keep_the_tables_consistent_many_short_runs() {
    for seed in 1..300u64 {
        run(seed.wrapping_mul(0x9E3779B97F4A7C15), 400);
    }
}

/// `cargo test -p rbproc --release soak -- --ignored` (about 1M steps).
#[test]
#[ignore]
fn soak() {
    for seed in 1..200u64 {
        run(seed.wrapping_mul(0xD1B54A32D192ED03), 5000);
    }
}
