//! Test harness: a recording fake host plus a `World` that plays the part of apps and zygote.
#![allow(dead_code, unused_imports)]

pub use rbbcast::consts::user::{ROOT_UID, SHELL_UID, SYSTEM_UID, USER_ALL, USER_CURRENT, USER_SYSTEM};
use rbbcast::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct FakeEnv {
    pub perms: HashMap<i32, HashSet<String>>,
    pub pkg_uid: HashMap<String, i32>,
    pub protected: HashSet<String>,
    pub pkg_state: HashMap<String, PackageState>,
    pub users: HashMap<i32, UserState>,
    pub started: Vec<i32>,
    pub receivers: Vec<ReceiverInfo>,
    pub perm_ops: HashMap<String, i32>,
    pub denied_ops: HashSet<(i32, i32)>,
    pub bg_mode: HashMap<i32, OpMode>,
    pub signature_perms: HashSet<String>,
    pub exempt_uids: HashSet<i32>,
    pub missing_packages: HashSet<String>,
    pub noted: std::cell::RefCell<Vec<(i32, i32)>>,
    /// `PackageInfoSource::manifest_generation`: bump it when `receivers` changes (what rbpm's `generation()` does for the real roster)
    pub generation: std::cell::Cell<u64>,
}

impl FakeEnv {
    pub fn grant(&mut self, uid: i32, perm: &str) {
        self.perms.entry(uid).or_default().insert(perm.to_string());
    }
}

impl Host for FakeEnv {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        self.perms.get(&uid).map_or(false, |s| s.contains(permission))
    }
    fn is_protected_broadcast(&self, action: &str) -> bool {
        self.protected.contains(action)
    }
    fn package_has_permission(&self, permission: &str, package: &str, _user: i32) -> bool {
        self.pkg_uid
            .get(package)
            .map_or(false, |uid| self.perms.get(uid).map_or(false, |s| s.contains(permission)))
    }
    fn permission_to_op(&self, permission: &str) -> Option<i32> {
        self.perm_ops.get(permission).copied()
    }
    fn check_op(&self, op: i32, uid: i32, _package: &str, _f: Option<&str>) -> OpMode {
        if self.denied_ops.contains(&(op, uid)) { OpMode::Ignored } else { OpMode::Allowed }
    }
    fn note_op(&self, op: i32, uid: i32, _package: &str, _f: Option<&str>, _m: &str) -> OpMode {
        self.noted.borrow_mut().push((op, uid));
        if self.denied_ops.contains(&(op, uid)) { OpMode::Ignored } else { OpMode::Allowed }
    }
    fn is_signature_permission(&self, p: &str) -> bool {
        self.signature_perms.contains(p)
    }
    fn package_state(&self, package: &str, _user: i32) -> Option<PackageState> {
        if self.missing_packages.contains(package) {
            return None;
        }
        Some(self.pkg_state.get(package).cloned().unwrap_or_default())
    }
    fn user_state(&self, user: i32) -> UserState {
        self.users.get(&user).copied().unwrap_or(UserState { running: user == 0, unlocked: user == 0 })
    }
    fn started_users(&self) -> Vec<i32> {
        if self.started.is_empty() { vec![0] } else { self.started.clone() }
    }
    fn run_in_background_mode(&self, uid: i32, _package: &str) -> OpMode {
        self.bg_mode.get(&uid).copied().unwrap_or(OpMode::Allowed)
    }
    fn is_uid_exempt_from_background_check(&self, uid: i32) -> bool {
        self.exempt_uids.contains(&uid)
    }
    fn package_exists(&self, package: &str, _user: i32) -> bool {
        !self.missing_packages.contains(package)
    }
}

impl PackageInfoSource for FakeEnv {
    fn manifest_receivers(&self, _user: i32) -> Vec<ReceiverInfo> {
        self.receivers.clone()
    }
    fn manifest_generation(&self) -> u64 {
        self.generation.get()
    }
}

impl FakeEnv {
    /// A package change: replaces the receivers of `package` and tells the engine's index (what the package manager's generation does).
    pub fn reinstall(&mut self, package: &str, receivers: Vec<ReceiverInfo>) {
        self.receivers.retain(|r| r.component.package != package);
        self.receivers.extend(receivers);
        self.generation.set(self.generation.get() + 1);
    }
}

pub struct Spawn {
    pub pid: i32,
    pub uid: i32,
    pub thread: u64,
}

pub struct World {
    pub b: Broadcaster,
    pub env: FakeEnv,
    pub now: u64,
    pub log: Vec<Effect>,
    cursor: usize,
    finished: HashSet<usize>,
    /// process_name -> spawn info, used by `drive` to answer StartProcess like zygote would
    pub zygote: HashMap<String, Spawn>,
    next_receiver_id: u64,
}

pub const APP1: i32 = 10001;
pub const APP2: i32 = 10002;
pub const APP3: i32 = 10003;

impl World {
    pub fn new() -> World {
        let mut env = FakeEnv::default();
        env.pkg_uid.insert("com.a".into(), APP1);
        env.pkg_uid.insert("com.b".into(), APP2);
        env.pkg_uid.insert("com.c".into(), APP3);
        World {
            b: Broadcaster::new(Config::default()),
            env,
            now: 1_000_000,
            log: Vec::new(),
            cursor: 0,
            finished: HashSet::new(),
            zygote: HashMap::new(),
            next_receiver_id: 5000,
        }
    }

    pub fn push(&mut self, mut e: Vec<Effect>) {
        self.log.append(&mut e);
    }

    pub fn attach(&mut self, pid: i32, uid: i32, name: &str) -> u64 {
        let thread = 1000 + pid as u64;
        let mut info = ProcessInfo::new(pid, uid, name, thread);
        info.packages = vec![name.to_string()];
        let e = self.b.process_attached(&self.env, self.now, info);
        self.push(e);
        thread
    }

    pub fn attach_info(&mut self, info: ProcessInfo) {
        let e = self.b.process_attached(&self.env, self.now, info);
        self.push(e);
    }

    pub fn die(&mut self, pid: i32) {
        let e = self.b.process_died(&self.env, self.now, pid);
        self.push(e);
    }

    pub fn register(&mut self, thread: u64, pkg: &str, filter: Filter) -> (u64, Result<Option<Intent>, BcastError>) {
        self.register_with(thread, pkg, filter, |a| a)
    }

    pub fn register_with(
        &mut self,
        thread: u64,
        pkg: &str,
        filter: Filter,
        f: impl FnOnce(RegisterArgs) -> RegisterArgs,
    ) -> (u64, Result<Option<Intent>, BcastError>) {
        self.next_receiver_id += 1;
        let rid = self.next_receiver_id;
        let args = f(RegisterArgs::new(thread, pkg, rid, filter));
        let r = self.b.register_receiver(&self.env, self.now, args);
        match r {
            Ok(o) => {
                self.push(o.effects);
                (rid, Ok(o.value))
            }
            Err(e) => (rid, Err(e)),
        }
    }

    pub fn send(&mut self, args: BroadcastArgs) -> Result<i32, BcastError> {
        match self.b.broadcast_intent(&self.env, self.now, args) {
            Ok(o) => {
                self.push(o.effects);
                Ok(o.value)
            }
            Err(e) => Err(e),
        }
    }

    pub fn send_system(&mut self, intent: Intent) -> i32 {
        self.send(BroadcastArgs::new(intent, SYSTEM_UID, 0)).unwrap()
    }

    pub fn finish_with(&mut self, thread: u64, code: i32, data: Option<&str>, abort: bool) {
        let e = self.b.finish_receiver(&self.env, self.now, BinderId(thread), code, data.map(|s| s.to_string()), None, abort, 0);
        self.push(e);
    }

    pub fn finish(&mut self, thread: u64) {
        self.finish_with(thread, 0, None, false)
    }

    pub fn advance(&mut self, ms: u64) {
        self.now += ms;
        let e = self.b.tick(&self.env, self.now);
        self.push(e);
    }

    /// Tells the fake zygote which pid/uid/thread to give a process when asked to start `name`.
    pub fn spawnable(&mut self, name: &str, pid: i32, uid: i32) -> u64 {
        let thread = 1000 + pid as u64;
        self.zygote.insert(name.to_string(), Spawn { pid, uid, thread });
        thread
    }

    /// Plays zygote + well-behaved apps until quiet: answers every StartProcess by attaching the
    /// configured process and finishes every blocking delivery (result code 0, no abort) in order.
    pub fn drive(&mut self) {
        let mut guard = 0;
        loop {
            guard += 1;
            assert!(guard < 100_000, "drive did not converge");
            if self.cursor >= self.log.len() {
                break;
            }
            let i = self.cursor;
            self.cursor += 1;
            let eff = self.log[i].clone();
            match eff {
                Effect::StartProcess(sp) => {
                    if let Some(s) = self.zygote.get(&sp.process_name) {
                        let mut info = ProcessInfo::new(s.pid, s.uid, &sp.process_name, s.thread);
                        info.packages = vec![sp.component.package.clone()];
                        self.attach_info(info);
                    }
                }
                Effect::DeliverToManifest(d) => {
                    self.finish(d.app_thread.0);
                }
                Effect::DeliverToRegistered(d) if !d.assume_delivered => {
                    self.finish(d.app_thread.0);
                }
                _ => {}
            }
        }
    }

    /// Finishes the one outstanding blocking delivery of `thread` with a result.
    pub fn answer(&mut self, thread: u64, code: i32, data: Option<&str>, abort: bool) {
        self.finish_with(thread, code, data, abort);
    }

    pub fn registered(&self) -> Vec<RegisteredDelivery> {
        self.log.iter().filter_map(|e| if let Effect::DeliverToRegistered(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn manifest(&self) -> Vec<ManifestDelivery> {
        self.log.iter().filter_map(|e| if let Effect::DeliverToManifest(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn skipped(&self) -> Vec<Skipped> {
        self.log.iter().filter_map(|e| if let Effect::Skipped(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn finished_bcasts(&self) -> Vec<FinishedBroadcast> {
        self.log.iter().filter_map(|e| if let Effect::FinishedBroadcast(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn starts(&self) -> Vec<StartProcess> {
        self.log.iter().filter_map(|e| if let Effect::StartProcess(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn anrs(&self) -> Vec<Anr> {
        self.log.iter().filter_map(|e| if let Effect::Anr(d) = e { Some(d.clone()) } else { None }).collect()
    }
    pub fn clear_log(&mut self) {
        self.log.clear();
        self.cursor = 0;
    }
    /// receiver ids (the `IIntentReceiver` ids) in delivery order
    pub fn registered_order(&self) -> Vec<u64> {
        self.registered().iter().map(|d| d.receiver.0).collect()
    }
    pub fn manifest_order(&self) -> Vec<String> {
        self.manifest().iter().map(|d| d.receiver.component.flatten_short()).collect()
    }
    pub fn reasons(&self) -> Vec<String> {
        self.skipped().into_iter().map(|s| s.reason).collect()
    }
}

pub fn flt(action: &str) -> Filter {
    Filter::for_action(action)
}

pub fn recv(pkg: &str, class: &str, uid: i32, action: &str) -> ReceiverInfo {
    ReceiverInfo::new(pkg, class, uid).filter(Filter::for_action(action))
}
