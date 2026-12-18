//! Test harness: a recording host, a shadow client that checks every client-bound effect is legal
//! for the app-side lifecycle, and an auto-responder that plays the app and the zygote.
#![allow(dead_code)]

use rbtask::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cs {
    Resumed,
    Paused,
    Started,
    Stopped,
}

#[derive(Default)]
struct Shadow {
    state: BTreeMap<ActivityToken, Cs>,
    task: BTreeMap<ActivityToken, TaskId>,
    app: BTreeMap<ActivityToken, AppThread>,
    top_true: BTreeSet<ActivityToken>,
    dead: BTreeSet<AppThread>,
}

fn effect_app(e: &Effect) -> Option<AppThread> {
    Some(match e {
        Effect::Launch(l) => l.app,
        Effect::Resume { app, .. }
        | Effect::Pause { app, .. }
        | Effect::Stop { app, .. }
        | Effect::Start { app, .. }
        | Effect::Destroy { app, .. }
        | Effect::NewIntent { app, .. }
        | Effect::ActivityResult { app, .. }
        | Effect::ConfigChange { app, .. }
        | Effect::Relaunch { app, .. }
        | Effect::EnterPipRequested { app, .. }
        | Effect::PipUiState { app, .. }
        | Effect::TopResumedChange { app, .. } => *app,
        _ => return None,
    })
}

impl Shadow {
    fn no_other_resumed(&self, t: ActivityToken, why: &str, ctx: &[String]) {
        let Some(tid) = self.task.get(&t) else { return };
        for (o, st) in &self.state {
            if *o != t && *st == Cs::Resumed && self.task.get(o) == Some(tid) {
                panic!("{why}: {t:?} resumed while {o:?} is still resumed in task {tid}\nrecent: {ctx:#?}");
            }
        }
    }

    fn check(&mut self, e: &Effect, ctx: &[String]) {
        if let Some(a) = effect_app(e) {
            if self.dead.contains(&a) {
                return; // sent to a process that is gone
            }
        }
        let need = |s: &Shadow, t: ActivityToken, what: &str| -> Cs {
            *s.state.get(&t).unwrap_or_else(|| panic!("{what} for unknown client activity {t:?}\nrecent: {ctx:#?}"))
        };
        match e {
            Effect::ActivityAdded { token, task, .. } => {
                self.task.insert(*token, *task);
            }
            Effect::ActivityMoved { token, to, .. } => {
                self.task.insert(*token, *to);
            }
            Effect::Launch(l) => {
                assert!(!self.state.contains_key(&l.token), "relaunch of live activity {:?}\n{ctx:#?}", l.token);
                self.task.insert(l.token, l.task);
                self.app.insert(l.token, l.app);
                let st = match l.then {
                    FinalState::Resume { .. } => Cs::Resumed,
                    FinalState::Pause => Cs::Paused,
                    FinalState::Stop => Cs::Stopped,
                };
                self.state.insert(l.token, st);
                if st == Cs::Resumed {
                    self.no_other_resumed(l.token, "launch-resume", ctx);
                }
            }
            Effect::Resume { token, .. } => {
                let st = need(self, *token, "Resume");
                assert!(matches!(st, Cs::Paused | Cs::Started | Cs::Stopped), "Resume from {st:?} {token:?}\n{ctx:#?}");
                self.state.insert(*token, Cs::Resumed);
                self.no_other_resumed(*token, "resume", ctx);
            }
            Effect::Pause { token, .. } => {
                let st = need(self, *token, "Pause");
                assert_eq!(st, Cs::Resumed, "Pause of non-resumed {token:?}\n{ctx:#?}");
                self.state.insert(*token, Cs::Paused);
            }
            Effect::Stop { token, .. } => {
                let st = need(self, *token, "Stop");
                assert!(matches!(st, Cs::Paused | Cs::Started), "Stop from {st:?} {token:?}\n{ctx:#?}");
                self.state.insert(*token, Cs::Stopped);
            }
            Effect::Start { token, .. } => {
                let st = need(self, *token, "Start");
                assert_eq!(st, Cs::Stopped, "Start from {st:?} {token:?}\n{ctx:#?}");
                self.state.insert(*token, Cs::Started);
            }
            Effect::Destroy { token, .. } => {
                let st = need(self, *token, "Destroy");
                assert_ne!(st, Cs::Resumed, "Destroy of resumed {token:?}\n{ctx:#?}");
                self.state.remove(token);
                self.top_true.remove(token);
            }
            Effect::NewIntent { token, .. }
            | Effect::ActivityResult { token, .. }
            | Effect::ConfigChange { token, .. }
            | Effect::EnterPipRequested { token, .. }
            | Effect::PipUiState { token, .. } => {
                need(self, *token, "item");
            }
            Effect::Relaunch { token, then, .. } => {
                need(self, *token, "Relaunch");
                let st = match then {
                    FinalState::Resume { .. } => Cs::Resumed,
                    FinalState::Pause => Cs::Paused,
                    FinalState::Stop => Cs::Stopped,
                };
                self.state.insert(*token, st);
                if st == Cs::Resumed {
                    self.no_other_resumed(*token, "relaunch-resume", ctx);
                }
            }
            Effect::TopResumedChange { token, on_top, .. } => {
                need(self, *token, "TopResumedChange");
                if *on_top {
                    self.top_true.insert(*token);
                } else {
                    self.top_true.remove(token);
                }
                assert!(self.top_true.len() <= 1, "two top resumed: {:?}\n{ctx:#?}", self.top_true);
            }
            _ => {}
        }
    }

    fn kill_app(&mut self, app: AppThread) {
        self.dead.insert(app);
        let dead: Vec<_> = self.app.iter().filter(|(_, a)| **a == app).map(|(t, _)| *t).collect();
        for t in dead {
            self.state.remove(&t);
            self.top_true.remove(&t);
            self.app.remove(&t);
        }
    }
}

/// Compact name of an effect (`kind#token`), `None` for pure bookkeeping effects.
pub fn name(e: &Effect) -> Option<String> {
    Some(match e {
        Effect::StartProcess { package, .. } => format!("proc:{package}"),
        Effect::Launch(l) => format!(
            "launch#{}({})",
            l.token.0,
            match l.then {
                FinalState::Resume { .. } => "resume",
                FinalState::Pause => "pause",
                FinalState::Stop => "stop",
            }
        ),
        Effect::Resume { token, .. } => format!("resume#{}", token.0),
        Effect::Pause { token, finishing, .. } => {
            if *finishing { format!("pause#{}(fin)", token.0) } else { format!("pause#{}", token.0) }
        }
        Effect::Stop { token, .. } => format!("stop#{}", token.0),
        Effect::Start { token, .. } => format!("start#{}", token.0),
        Effect::Destroy { token, finishing, .. } => {
            if *finishing { format!("destroy#{}(fin)", token.0) } else { format!("destroy#{}", token.0) }
        }
        Effect::NewIntent { token, .. } => format!("intent#{}", token.0),
        Effect::ActivityResult { token, .. } => format!("result#{}", token.0),
        Effect::ConfigChange { token, .. } => format!("config#{}", token.0),
        Effect::Relaunch { token, .. } => format!("relaunch#{}", token.0),
        Effect::TopResumedChange { token, on_top, .. } => format!("top#{}{}", token.0, if *on_top { "+" } else { "-" }),
        Effect::RequestFinish { token } => format!("reqfinish#{}", token.0),
        Effect::EnterPipRequested { token, .. } => format!("pipreq#{}", token.0),
        Effect::PipUiState { token, .. } => format!("pipui#{}", token.0),
        Effect::PipModeChanged { task, pinned } => format!("pip{}{task}", if *pinned { "+" } else { "-" }),
        Effect::TaskCreated { task, .. } => format!("task+{task}"),
        Effect::TaskRemoved { task } => format!("task-{task}"),
        Effect::TaskToFront { task } => format!("front:{task}"),
        Effect::TaskToBack { task } => format!("back:{task}"),
        _ => return None,
    })
}

pub struct H {
    pub tm: TaskManager,
    pub log: Vec<Effect>,
    pub now: u64,
    shadow: Shadow,
    pids: BTreeMap<(String, i32), i32>,
    next_pid: i32,
    /// Answer `StartProcess` automatically.
    pub auto_process: bool,
    /// Answer lifecycle transactions as an app would.
    pub auto_ack: bool,
    /// Tokens of records created, in order.
    pub created: Vec<ActivityToken>,
    recent: Vec<String>,
}

pub fn info(pkg: &str, cls: &str) -> ActivityInfo {
    let uid = 10_000 + (pkg.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 5000) as i32;
    ActivityInfo::new(pkg, cls, uid)
}

pub fn comp(pkg: &str, cls: &str) -> ComponentName {
    ComponentName::new(pkg, cls)
}

impl H {
    pub fn new() -> Self {
        Self::with_config(TaskManagerConfig::default())
    }

    pub fn with_config(cfg: TaskManagerConfig) -> Self {
        Self::with_manager(TaskManager::new(cfg))
    }

    pub fn with_policy(cfg: TaskManagerConfig, policy: Box<dyn Policy>) -> Self {
        Self::with_manager(TaskManager::with_policy(cfg, policy))
    }

    fn with_manager(tm: TaskManager) -> Self {
        Self {
            tm,
            log: vec![],
            now: 0,
            shadow: Shadow::default(),
            pids: BTreeMap::new(),
            next_pid: 100,
            auto_process: true,
            auto_ack: true,
            created: vec![],
            recent: vec![],
        }
    }

    pub fn manual(mut self) -> Self {
        self.auto_process = false;
        self.auto_ack = false;
        self
    }

    pub fn at(&mut self, t: u64) {
        self.now = t;
        self.tm.tick(t);
        self.pump();
    }

    pub fn advance(&mut self, dt: u64) {
        self.at(self.now + dt);
    }

    /// Drain effects, check them against the shadow client, record them, and (if enabled) answer.
    pub fn pump(&mut self) {
        for _ in 0..2000 {
            let effs = self.tm.drain_effects();
            if effs.is_empty() {
                break;
            }
            for e in effs {
                if let Effect::ActivityAdded { token, .. } = &e {
                    self.created.push(*token);
                }
                if let Some(n) = name(&e) {
                    self.recent.push(n);
                    if self.recent.len() > 25 {
                        self.recent.remove(0);
                    }
                }
                let ctx = self.recent.clone();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.shadow.check(&e, &ctx)));
                if let Err(p) = r {
                    eprintln!("STATE DUMP:\n{}", self.tm.dump());
                    std::panic::resume_unwind(p);
                }
                self.log.push(e.clone());
                self.respond(&e);
            }
            self.tm.check_invariants().unwrap_or_else(|m| panic!("invariant: {m}\nrecent: {:#?}", self.recent));
        }
        self.tm.check_invariants().unwrap_or_else(|m| panic!("invariant: {m}\nrecent: {:#?}", self.recent));
    }

    fn respond(&mut self, e: &Effect) {
        match e {
            Effect::StartProcess { process_name, uid, .. } if self.auto_process => {
                self.attach(process_name, *uid);
            }
            _ if !self.auto_ack => {}
            Effect::Launch(l) => match l.then {
                FinalState::Resume { .. } => {
                    self.tm.activity_resumed(l.token);
                    self.tm.activity_idle(l.token);
                }
                FinalState::Stop => self.tm.activity_stopped(l.token, Some(StateHandle(l.token.0))),
                FinalState::Pause => {}
            },
            Effect::Resume { token, .. } => {
                self.tm.activity_resumed(*token);
                self.tm.activity_idle(*token);
            }
            Effect::Relaunch { token, then: FinalState::Resume { .. }, .. } => {
                self.tm.activity_resumed(*token);
                self.tm.activity_idle(*token);
            }
            Effect::Pause { token, .. } => self.tm.activity_paused(*token),
            Effect::Stop { token, .. } => self.tm.activity_stopped(*token, Some(StateHandle(token.0))),
            // The client only reports destroyed when it was finished.
            Effect::Destroy { token, finishing: true, .. } => {
                let _ = self.tm.activity_destroyed(*token);
            }
            Effect::TopResumedChange { token, on_top: false, .. } => self.tm.activity_top_resumed_state_lost(*token),
            Effect::RequestFinish { token } => {
                self.tm.finish_activity(*token, RESULT_CANCELED, None, 0);
            }
            _ => {}
        }
    }

    /// Attach (start) the process `name`/`uid`; returns its pid.
    pub fn attach(&mut self, name: &str, uid: Uid) -> Pid {
        let key = (name.to_string(), uid);
        let pid = *self.pids.entry(key).or_insert_with(|| {
            self.next_pid += 1;
            self.next_pid
        });
        self.tm.process_attached(pid, name, uid, AppThread(pid as u64));
        pid
    }

    /// Kill the process (`process_died`) and forget its shadow client activities.
    pub fn kill(&mut self, pid: Pid) {
        self.shadow.kill_app(AppThread(pid as u64));
        let keys: Vec<_> = self.pids.iter().filter(|(_, p)| **p == pid).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.pids.remove(&k);
        }
        self.tm.process_died(pid);
        self.pump();
    }

    /// `app_crashed(pid)`: finish the top activities, then the process is gone.
    pub fn crash(&mut self, pid: Pid) {
        self.shadow.kill_app(AppThread(pid as u64));
        let keys: Vec<_> = self.pids.iter().filter(|(_, p)| **p == pid).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.pids.remove(&k);
        }
        self.tm.app_crashed(pid);
        self.pump();
    }

    pub fn pid_of(&self, name: &str, uid: Uid) -> Option<Pid> {
        self.pids.get(&(name.to_string(), uid)).copied()
    }

    // ---------------------------------------------------------------- starting

    pub fn try_start(&mut self, req: StartRequest) -> Result<i32, TaskError> {
        let r = self.tm.start_activity(req);
        self.pump();
        r
    }

    pub fn start(&mut self, req: StartRequest) -> i32 {
        self.try_start(req).expect("start_activity")
    }

    /// The shell launches `info` with `MAIN/LAUNCHER`.
    pub fn shell_launch(&mut self, info: &ActivityInfo) -> i32 {
        let intent = Intent::main_launcher(info.component.clone());
        self.start(StartRequest::new(Caller::system(), intent, info.clone()))
    }

    /// An app activity starts `info` (no result), with extra intent flags.
    pub fn launch_from(&mut self, src: ActivityToken, info: &ActivityInfo, fl: u32) -> i32 {
        let intent = Intent::for_component(info.component.clone()).with_flags(fl);
        let req = StartRequest::new(self.caller_of(src), intent, info.clone()).from_activity(src);
        self.start(req)
    }

    pub fn launch_for_result(&mut self, src: ActivityToken, info: &ActivityInfo, fl: u32, who: Option<&str>, code: i32) -> i32 {
        let intent = Intent::for_component(info.component.clone()).with_flags(fl);
        let req = StartRequest::new(self.caller_of(src), intent, info.clone()).for_result(src, who, code);
        self.start(req)
    }

    /// Start from a non-activity context (service/receiver): no source record.
    pub fn launch_ctx(&mut self, uid: Uid, pkg: &str, info: &ActivityInfo, fl: u32) -> i32 {
        let intent = Intent::for_component(info.component.clone()).with_flags(fl);
        self.start(StartRequest::new(Caller::new(555, uid, pkg), intent, info.clone()))
    }

    pub fn caller_of(&self, a: ActivityToken) -> Caller {
        let c = self.tm.activity_component(a).unwrap();
        let uid = info(&c.package, &c.class).uid;
        Caller::new(777, uid, &c.package)
    }

    /// Token of the most recently created record.
    pub fn newest(&self) -> ActivityToken {
        *self.created.last().expect("no record created")
    }

    pub fn top_of(&self, task: TaskId) -> ActivityToken {
        self.tm.top_activity(task).expect("top activity")
    }

    pub fn task_of(&self, a: ActivityToken) -> TaskId {
        self.tm.task_of_activity(a).expect("task")
    }

    pub fn st(&self, a: ActivityToken) -> ActivityState {
        self.tm.activity_state(a).unwrap_or(ActivityState::Destroyed)
    }

    pub fn exists(&self, a: ActivityToken) -> bool {
        self.tm.activity_exists(a)
    }

    /// Activities of a task bottom to top (existing, non finishing).
    pub fn stack(&self, task: TaskId) -> Vec<ActivityToken> {
        self.tm.task_activities(task).into_iter().filter(|a| !self.tm.activity_finishing(*a)).collect()
    }

    pub fn classes(&self, task: TaskId) -> Vec<String> {
        self.stack(task).iter().map(|a| self.tm.activity_component(*a).unwrap().class).collect()
    }

    // ---------------------------------------------------------------- manual client replies

    pub fn paused(&mut self, a: ActivityToken) {
        self.tm.activity_paused(a);
        self.pump();
    }
    pub fn stopped(&mut self, a: ActivityToken) {
        self.tm.activity_stopped(a, Some(StateHandle(a.0)));
        self.pump();
    }
    pub fn idle(&mut self, a: ActivityToken) {
        self.tm.activity_idle(a);
        self.pump();
    }
    pub fn resumed(&mut self, a: ActivityToken) {
        self.tm.activity_resumed(a);
    }
    pub fn destroyed(&mut self, a: ActivityToken) {
        self.tm.activity_destroyed(a).unwrap();
        self.pump();
    }
    pub fn top_lost(&mut self, a: ActivityToken) {
        self.tm.activity_top_resumed_state_lost(a);
        self.pump();
    }
    pub fn finish(&mut self, a: ActivityToken) -> bool {
        let r = self.tm.finish_activity(a, RESULT_CANCELED, None, 0);
        self.pump();
        r
    }
    pub fn finish_with(&mut self, a: ActivityToken, code: i32, data: Option<Intent>) -> bool {
        let r = self.tm.finish_activity(a, code, data, 0);
        self.pump();
        r
    }
    pub fn back(&mut self, a: ActivityToken) {
        self.tm.on_back_pressed(a);
        self.pump();
    }
    pub fn visible(&mut self, t: TaskId, v: bool) {
        self.tm.set_task_visible(t, v);
        self.pump();
    }
    pub fn focus(&mut self, t: TaskId) {
        self.tm.set_focused_task(t);
        self.pump();
    }

    // ---------------------------------------------------------------- log

    /// The interesting effects since the last `clear`, as compact names.
    pub fn seq(&self) -> Vec<String> {
        self.log.iter().filter_map(name).collect()
    }
    pub fn clear(&mut self) {
        self.log.clear();
    }
    /// `seq()` then `clear()`.
    pub fn take(&mut self) -> Vec<String> {
        let s = self.seq();
        self.clear();
        s
    }
    pub fn has(&self, n: &str) -> bool {
        self.seq().iter().any(|s| s == n)
    }
    pub fn count(&self, prefix: &str) -> usize {
        self.seq().iter().filter(|s| s.starts_with(prefix)).count()
    }
    pub fn results_sent(&self, a: ActivityToken) -> Vec<Vec<ResultInfo>> {
        self.log
            .iter()
            .filter_map(|e| match e {
                Effect::ActivityResult { token, results, .. } if *token == a => Some(results.clone()),
                _ => None,
            })
            .collect()
    }
    pub fn intents_sent(&self, a: ActivityToken) -> Vec<Vec<ReferrerIntent>> {
        self.log
            .iter()
            .filter_map(|e| match e {
                Effect::NewIntent { token, intents, .. } if *token == a => Some(intents.clone()),
                _ => None,
            })
            .collect()
    }
}

pub fn n(kind: &str, a: ActivityToken) -> String {
    format!("{kind}#{}", a.0)
}

/// Info helpers for launch modes.
pub fn with_mode(mut i: ActivityInfo, m: LaunchMode) -> ActivityInfo {
    i.launch_mode = m;
    i
}
pub fn with_affinity(mut i: ActivityInfo, a: &str) -> ActivityInfo {
    i.task_affinity = a.to_string();
    i
}
pub fn with_flags(mut i: ActivityInfo, f: u32) -> ActivityInfo {
    i.flags |= f;
    i
}

/// xorshift for the fuzz tests (no `rand` dependency).
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}
