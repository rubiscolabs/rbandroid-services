//! Random operation sequences: structural invariants after every step, every effect legal for the
//! app-side state machine (shadow client in `common`), liveness after the timeouts ran, and
//! determinism (same seed, same effects).
mod common;
use common::*;
use rbtask::flags::*;
use rbtask::*;

fn universe() -> Vec<ActivityInfo> {
    let mut v = vec![];
    for p in 0..4 {
        let pkg = format!("com.p{p}");
        let mk = |cls: &str| info(&pkg, cls);
        v.push(mk("Main"));
        v.push(mk("Std"));
        v.push(with_mode(mk("Top"), LaunchMode::SingleTop));
        v.push(with_mode(mk("Task"), LaunchMode::SingleTask));
        v.push(with_mode(mk("Inst"), LaunchMode::SingleInstance));
        v.push(with_mode(mk("PerTask"), LaunchMode::SingleInstancePerTask));
        let mut t = mk("Trans");
        t.translucent = true;
        v.push(t);
        v.push(with_flags(mk("NoHist"), info_flags::NO_HISTORY));
        v.push(with_affinity(with_flags(mk("Reparent"), info_flags::ALLOW_TASK_REPARENTING), "shared"));
        v.push(with_affinity(with_flags(mk("FinishOnLaunch"), info_flags::FINISH_ON_TASK_LAUNCH), "shared"));
        v.push(with_flags(mk("ClearOnLaunch"), info_flags::CLEAR_TASK_ON_LAUNCH));
        let mut d = mk("Doc");
        d.document_launch_mode = DocumentLaunchMode::IntoExisting;
        v.push(d);
        let mut c = mk("Cfg");
        c.config_changes = config_bits::SCREEN_SIZE | config_bits::ORIENTATION | config_bits::SMALLEST_SCREEN_SIZE;
        v.push(c);
        v.push(with_flags(mk("Excluded"), info_flags::EXCLUDE_FROM_RECENTS));
        v.push(with_flags(mk("Rwp"), info_flags::RESUME_WHILE_PAUSING));
        // picture-in-picture capable: one that handles the size changes itself, one that is relaunched by them
        let mut pip = mk("Pip");
        pip.flags |= info_flags::SUPPORTS_PICTURE_IN_PICTURE;
        pip.config_changes = config_bits::SCREEN_SIZE | config_bits::SMALLEST_SCREEN_SIZE | config_bits::ORIENTATION | config_bits::SCREEN_LAYOUT;
        v.push(pip);
        v.push(with_flags(mk("PipRelaunch"), info_flags::SUPPORTS_PICTURE_IN_PICTURE));
    }
    v
}

const FLAGS: &[u32] = &[
    0,
    0,
    0,
    NEW_TASK,
    NEW_TASK | MULTIPLE_TASK,
    SINGLE_TOP,
    CLEAR_TOP,
    CLEAR_TOP | SINGLE_TOP,
    REORDER_TO_FRONT,
    NEW_TASK | CLEAR_TASK,
    NO_HISTORY,
    FORWARD_RESULT,
    NO_USER_ACTION,
    NEW_TASK | RESET_TASK_IF_NEEDED,
    PREVIOUS_IS_TOP,
    NEW_DOCUMENT,
    EXCLUDE_FROM_RECENTS,
];

struct Fuzz {
    h: H,
    rng: Rng,
    uni: Vec<ActivityInfo>,
    manual: bool,
    pending: Vec<Ack>,
    stats: std::collections::BTreeMap<String, usize>,
}

#[derive(Clone, Debug)]
enum Ack {
    Resumed(ActivityToken),
    Idle(ActivityToken),
    Paused(ActivityToken),
    Stopped(ActivityToken),
    Destroyed(ActivityToken),
    TopLost(ActivityToken),
    Finish(ActivityToken),
}

impl Fuzz {
    fn new(seed: u64, manual: bool) -> Self {
        let mut h = H::new();
        if manual {
            h.auto_ack = false;
        }
        Self { h, rng: Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1), uni: universe(), manual, pending: vec![], stats: Default::default() }
    }

    fn live(&self) -> Vec<ActivityToken> {
        self.h.tm.all_activities()
    }

    fn pick_act(&mut self) -> Option<ActivityToken> {
        let l = self.live();
        if l.is_empty() { None } else { Some(l[self.rng.below(l.len())]) }
    }

    fn pick_task(&mut self) -> Option<TaskId> {
        let mut all: Vec<TaskId> = self.h.tm.task_z_order();
        for t in self.h.tm.recents_order() {
            if !all.contains(&t) {
                all.push(t);
            }
        }
        if all.is_empty() { None } else { Some(all[self.rng.below(all.len())]) }
    }

    fn pick_info(&mut self) -> ActivityInfo {
        self.uni[self.rng.below(self.uni.len())].clone()
    }

    /// Collect the acks an app would send for the effects logged so far (manual mode).
    fn harvest(&mut self) {
        for e in &self.h.log {
            if let Some(n) = name(e) {
                let k: String = n.chars().filter(|c| !c.is_ascii_digit()).collect();
                *self.stats.entry(k).or_default() += 1;
            }
        }
        if !self.manual {
            self.h.clear();
            return;
        }
        for e in std::mem::take(&mut self.h.log) {
            match e {
                Effect::Launch(l) => match l.then {
                    FinalState::Resume { .. } => {
                        self.pending.push(Ack::Resumed(l.token));
                        self.pending.push(Ack::Idle(l.token));
                    }
                    FinalState::Stop => self.pending.push(Ack::Stopped(l.token)),
                    FinalState::Pause => {}
                },
                Effect::Resume { token, .. } => {
                    self.pending.push(Ack::Resumed(token));
                    self.pending.push(Ack::Idle(token));
                }
                Effect::Pause { token, .. } => self.pending.push(Ack::Paused(token)),
                Effect::Stop { token, .. } => self.pending.push(Ack::Stopped(token)),
                Effect::Destroy { token, finishing: true, .. } => self.pending.push(Ack::Destroyed(token)),
                Effect::TopResumedChange { token, on_top: false, .. } => self.pending.push(Ack::TopLost(token)),
                Effect::RequestFinish { token } => self.pending.push(Ack::Finish(token)),
                _ => {}
            }
        }
        // Deliver a random subset in random order; drop some (timeouts must cover them).
        let n = self.pending.len();
        for _ in 0..n {
            if self.pending.is_empty() || self.rng.chance(35) {
                break;
            }
            let i = self.rng.below(self.pending.len());
            let a = self.pending.remove(i);
            if self.rng.chance(8) {
                continue;
            }
            self.deliver(a);
        }
        if self.pending.len() > 40 {
            self.pending.drain(..20);
        }
    }

    fn deliver(&mut self, a: Ack) {
        let tm = &mut self.h.tm;
        match a {
            Ack::Resumed(t) => tm.activity_resumed(t),
            Ack::Idle(t) => tm.activity_idle(t),
            Ack::Paused(t) => tm.activity_paused(t),
            Ack::Stopped(t) => tm.activity_stopped(t, Some(StateHandle(t.0))),
            Ack::Destroyed(t) => {
                let _ = tm.activity_destroyed(t);
            }
            Ack::TopLost(t) => tm.activity_top_resumed_state_lost(t),
            Ack::Finish(t) => {
                tm.finish_activity(t, RESULT_CANCELED, None, 0);
            }
        }
        self.h.pump();
    }

    fn step(&mut self) {
        let op = self.rng.below(31);
        match op {
            24 | 25 => {
                // enter PiP from an activity (any: most are refused), sometimes with auto-enter on
                if let Some(a) = self.pick_act() {
                    let mut p = PictureInPictureParams::default();
                    if self.rng.chance(40) {
                        p.auto_enter_enabled = Some(true);
                    }
                    if self.rng.chance(50) {
                        p.aspect_ratio = Some(Rational::new(1 + self.rng.below(5) as i32, 1 + self.rng.below(5) as i32));
                    }
                    let _ = self.h.tm.enter_picture_in_picture_mode(a, p);
                    self.h.pump();
                }
            }
            26 => {
                if let Some(a) = self.pick_act() {
                    let mut p = PictureInPictureParams::default();
                    p.auto_enter_enabled = Some(self.rng.chance(50));
                    p.title = Some("t".into());
                    if self.rng.chance(30) {
                        p.aspect_ratio = Some(Rational::new(1 + self.rng.below(4) as i32, 1 + self.rng.below(4) as i32));
                    }
                    let _ = self.h.tm.set_picture_in_picture_params(a, p);
                    self.h.pump();
                }
            }
            27 => {
                if let Some(t) = self.h.tm.pinned_task() {
                    if self.rng.chance(50) {
                        self.h.tm.pip_expand(t);
                    } else {
                        self.h.tm.pip_close(t);
                    }
                    self.h.pump();
                }
            }
            28 => {
                if let Some(t) = self.h.tm.pinned_task() {
                    match self.rng.below(3) {
                        0 => {
                            self.h.tm.pip_set_stashed(t, self.rng.chance(50));
                        }
                        1 => {
                            let x = self.rng.below(500) as i32;
                            self.h.tm.pip_set_bounds(t, [x, x, x + 200 + self.rng.below(300) as i32, x + 150 + self.rng.below(300) as i32]);
                        }
                        _ => self.h.tm.on_pip_ui_state_changed(self.rng.chance(50), self.rng.chance(50)),
                    }
                    self.h.pump();
                }
            }
            29 => {
                if let Some(a) = self.pick_act() {
                    self.h.tm.request_picture_in_picture_mode(a);
                    self.h.pump();
                }
            }
            30 => {
                // launch into PiP from an activity
                if let Some(src) = self.pick_act() {
                    let i = self.pick_info();
                    let mut req = StartRequest::new(self.h.caller_of(src), Intent::for_component(i.component.clone()), i).from_activity(src);
                    req.options.launch_into_pip = Some(PictureInPictureParams { is_launch_into_pip: Some(true), ..Default::default() });
                    self.h.start(req);
                }
            }
            0 | 1 => {
                let i = self.pick_info();
                self.h.shell_launch(&i);
            }
            2..=7 => {
                if let Some(src) = self.pick_act() {
                    let i = self.pick_info();
                    let f = FLAGS[self.rng.below(FLAGS.len())];
                    if self.rng.chance(25) {
                        self.h.launch_for_result(src, &i, f, Some("w"), self.rng.below(5) as i32);
                    } else {
                        self.h.launch_from(src, &i, f);
                    }
                }
            }
            8 | 9 => {
                if let Some(a) = self.pick_act() {
                    let (rc, data) = if self.rng.chance(50) { (RESULT_OK, Some(Intent::default())) } else { (RESULT_CANCELED, None) };
                    self.h.finish_with(a, rc, data);
                }
            }
            10 => {
                if let Some(a) = self.pick_act() {
                    self.h.back(a);
                }
            }
            11 | 12 => {
                if let Some(t) = self.pick_task() {
                    let v = self.rng.chance(50);
                    self.h.visible(t, v);
                }
            }
            13 => {
                if let Some(t) = self.pick_task() {
                    self.h.focus(t);
                }
            }
            14 => {
                if let Some(t) = self.pick_task() {
                    if self.rng.chance(50) {
                        self.h.tm.move_task_to_front(t, 0);
                    } else {
                        self.h.tm.move_task_to_back(t);
                    }
                    self.h.pump();
                }
            }
            15 => {
                if self.rng.chance(40) {
                    if let Some(t) = self.pick_task() {
                        self.h.tm.remove_task(t);
                        self.h.pump();
                    }
                }
            }
            16 => {
                if self.rng.chance(60) {
                    let pids: Vec<i32> = (101..140).filter(|p| (101..140).contains(p)).collect();
                    let p = pids[self.rng.below(pids.len())];
                    if self.rng.chance(50) {
                        self.h.kill(p);
                    } else {
                        self.h.crash(p);
                    }
                }
            }
            17 => {
                if let Some(a) = self.pick_act() {
                    match self.rng.below(4) {
                        0 => {
                            self.h.tm.finish_activity_affinity(a);
                        }
                        1 => self.h.tm.finish_sub_activity(a, Some("w"), self.rng.below(5) as i32),
                        2 => {
                            let _ = self.h.tm.release_activity_instance(a);
                        }
                        _ => {
                            let i = self.pick_info();
                            let _ = self.h.tm.navigate_up_to(a, Intent::for_component(i.component.clone()), Some(i), RESULT_OK, None);
                        }
                    }
                    self.h.pump();
                }
            }
            18..=20 => {
                let dt = [1u64, 10, 100, 499, 500, 501, 1000, 5000, 11_000][self.rng.below(9)];
                self.h.advance(dt);
            }
            21 => {
                if let Some(t) = self.pick_task() {
                    let mut c = Configuration::default();
                    c.screen_width_dp = 300 + self.rng.below(700) as i32;
                    c.screen_height_dp = 300 + self.rng.below(700) as i32;
                    self.h.tm.set_task_configuration(t, c);
                    self.h.pump();
                }
            }
            22 => {
                if let Some(t) = self.pick_task() {
                    let _ = self.h.tm.start_activity_from_recents(t);
                    self.h.pump();
                }
            }
            _ => {
                if self.manual {
                    self.harvest();
                }
            }
        }
        self.harvest();
    }

    /// Run all timeouts and check the quiescent state.
    fn finish_and_check(&mut self) {
        // Everything pending gets answered (or times out).
        for _ in 0..6 {
            let pend: Vec<Ack> = std::mem::take(&mut self.pending);
            for a in pend {
                self.deliver(a);
            }
            self.h.advance(15_000);
            if self.manual {
                // Collect the acks the last timeouts' effects asked for.
                for e in std::mem::take(&mut self.h.log) {
                    if let Effect::Destroy { token, finishing: true, .. } = e {
                        self.deliver(Ack::Destroyed(token));
                    }
                }
            } else {
                self.h.clear();
            }
        }
        self.h.advance(15_000);
        let tm = &self.h.tm;
        tm.check_invariants().expect("invariants");
        let mut visible_tops = 0;
        for tid in tm.task_z_order() {
            let acts = tm.task_activities(tid);
            let visible = tm.task_is_visible(tid);
            let top = tm.top_activity(tid);
            if tm.task_in_pip(tid) {
                // the pinned task: visible, its top paused (never resumed, never stopped while visible)
                if let Some(top) = top {
                    let st = tm.activity_state(top).unwrap();
                    assert_ne!(st, ActivityState::Resumed, "pinned top {top:?} resumed");
                    if visible {
                        assert!(tm.activity_visible_requested(top), "pinned top {top:?} not visible");
                    }
                }
                continue;
            }
            for a in &acts {
                let st = tm.activity_state(*a).unwrap();
                assert!(!matches!(st, ActivityState::Pausing | ActivityState::Destroying), "stuck {st:?} {a:?}");
                assert!(!tm.activity_finishing(*a), "finishing record left behind {a:?} in {st:?}");
                if Some(*a) != top {
                    assert_ne!(st, ActivityState::Resumed, "non-top resumed {a:?}");
                }
            }
            if let Some(top) = top {
                let st = tm.activity_state(top).unwrap();
                if visible {
                    visible_tops += 1;
                    assert_eq!(st, ActivityState::Resumed, "visible task {tid} top {top:?} not resumed");
                } else {
                    assert_ne!(st, ActivityState::Resumed, "hidden task {tid} top resumed");
                    assert!(!tm.activity_visible_requested(top));
                }
            }
        }
        if visible_tops > 0 {
            let f = tm.focused_task().expect("a visible task has focus");
            assert_eq!(tm.top_resumed_activity(), tm.top_activity(f), "top resumed is the focused task's top");
        } else {
            assert_eq!(tm.top_resumed_activity(), None);
        }
    }
}

fn run(seed: u64, manual: bool, steps: usize) -> Vec<String> {
    let mut f = Fuzz::new(seed, manual);
    let mut trace = vec![];
    eprintln!("== seed {seed} manual {manual}");
    for _ in 0..steps {
        f.step();
    }
    f.finish_and_check();
    for e in &f.h.log {
        if let Some(n) = name(e) {
            trace.push(n);
        }
    }
    trace.push(format!("tasks={:?} recents={:?}", f.h.tm.task_z_order(), f.h.tm.recents_order()));
    trace
}

#[test]
fn fuzz_auto_ack_never_breaks_invariants_and_always_converges() {
    for seed in 1..=300u64 {
        run(seed, false, 90);
    }
}

#[test]
fn fuzz_with_lost_and_reordered_acks_converges_through_timeouts() {
    for seed in 1..=300u64 {
        run(seed, true, 90);
    }
}

#[test]
fn fuzz_long_sequences() {
    for seed in 1000..1030u64 {
        run(seed, false, 600);
        run(seed, true, 600);
    }
}

#[test]
fn same_seed_same_effects() {
    for seed in [3u64, 77, 4242] {
        for manual in [false, true] {
            assert_eq!(run(seed, manual, 120), run(seed, manual, 120));
        }
    }
}


#[test]
fn fuzz_exercises_the_interesting_paths() {
    let mut total: std::collections::BTreeMap<String, usize> = Default::default();
    for seed in 1..=150u64 {
        for manual in [false, true] {
            let mut f = Fuzz::new(seed, manual);
            for _ in 0..90 {
                f.step();
            }
            for (k, v) in f.stats {
                *total.entry(k).or_default() += v;
            }
        }
    }
    for k in [
        "launch#(resume)", "launch#(pause)", "resume#", "pause#", "pause#(fin)", "stop#", "start#", "destroy#(fin)",
        "destroy#", "intent#", "result#", "config#", "relaunch#", "top#+", "top#-", "proc:com.p", "task+", "task-",
        "front:", "back:", "reqfinish#", "pip+", "pip-", "pipreq#", "pipui#",
    ] {
        assert!(total.get(k).copied().unwrap_or(0) > 0, "the fuzzer never produced {k}: {total:?}");
    }
}

/// Slow soak (`cargo test -p rbtask --test fuzz -- --ignored`).
#[test]
#[ignore]
fn fuzz_soak() {
    for seed in 5000..8000u64 {
        run(seed, false, 150);
        run(seed, true, 150);
    }
}
