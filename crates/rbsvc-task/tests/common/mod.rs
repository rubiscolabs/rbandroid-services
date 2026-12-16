//! Test harness: a service wired to fakes, plus in-process fake apps (`IApplicationThread` Remotables that
//! decode `scheduleTransaction` with `rbabi-lifecycle`) and helpers to call the service as an app does.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use rbabi_app::ActivityInfo;
use rbabi_intent::{Bundle, ComponentName, Intent};
use rbabi_lifecycle::*;
use rbbinder::{with_calling_identity, Parcel, Remotable, SpIBinder, Status, StatusT, FLAG_ONEWAY};
use rbifaces::r#gen::android::app::i_activity_client_controller::{ActivityClientControllerProxy, IActivityClientController};
use rbsvc_task::fakes::*;
use rbsvc_task::*;

pub const ATM: &str = "android.app.IActivityTaskManager";
pub const ACC: &str = "android.app.IActivityClientController";

/// A fake app process: its `IApplicationThread` records every transaction it is sent.
pub struct FakeApp {
    pub pid: i32,
    pub uid: i32,
    pub process: String,
    pub thread: SpIBinder,
    pub log: Arc<Mutex<Vec<ClientTransaction>>>,
    /// The last launch item's token binder per component class.
    pub tokens: Mutex<Vec<(String, SpIBinder)>>,
    pub controller: Mutex<Option<SpIBinder>>,
    pub app_thread: Mutex<Option<rbtask::AppThread>>,
}

struct ThreadStub {
    log: Arc<Mutex<Vec<ClientTransaction>>>,
}

impl Remotable for ThreadStub {
    fn descriptor(&self) -> String {
        APPLICATION_THREAD_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if code == SCHEDULE_TRANSACTION {
            match read_schedule_transaction(data) {
                Ok(tx) => {
                    self.log.lock().unwrap().push(tx);
                    0
                }
                Err(e) => e,
            }
        } else {
            rbbinder::status::UNKNOWN_TRANSACTION
        }
    }
}

impl FakeApp {
    pub fn new(pid: i32, uid: i32, process: &str) -> Arc<FakeApp> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let thread = SpIBinder::Local(Arc::new(ThreadStub { log: log.clone() }) as Arc<dyn Remotable>);
        Arc::new(FakeApp {
            pid,
            uid,
            process: process.to_string(),
            thread,
            log,
            tokens: Mutex::new(Vec::new()),
            controller: Mutex::new(None),
            app_thread: Mutex::new(None),
        })
    }

    /// Takes the transactions received so far.
    pub fn take(&self) -> Vec<ClientTransaction> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    pub fn count(&self) -> usize {
        self.log.lock().unwrap().len()
    }
}

pub struct Env {
    pub svc: TaskService,
    pub clock: Arc<ManualClock>,
    pub resolver: FakePackageResolver,
    pub starter: RecordingProcessStarter,
    pub wm: RecordingWm,
    pub shell: RecordingShell,
    pub atm: SpIBinder,
    pub acc: SpIBinder,
}

pub fn info(pkg: &str, class: &str, uid: i32) -> ActivityInfo {
    ActivityInfoBuilder::new(pkg, class, uid).build()
}

pub fn explicit(pkg: &str, class: &str) -> Intent {
    let mut i = Intent::new();
    i.set_component(Some(ComponentName::new(pkg, class)));
    i
}

pub fn launcher(pkg: &str, class: &str) -> Intent {
    let mut i = explicit(pkg, class);
    i.set_action(Some("android.intent.action.MAIN"));
    i.add_category("android.intent.category.LAUNCHER");
    i
}

impl Env {
    pub fn new() -> Env {
        let clock = Arc::new(ManualClock::new());
        let resolver = FakePackageResolver::new();
        let starter = RecordingProcessStarter::new();
        let wm = RecordingWm::new();
        let shell = RecordingShell::new();
        let hosts = Hosts {
            resolver: Arc::new(resolver.clone()),
            starter: Arc::new(starter.clone()),
            wm: Arc::new(wm.clone()),
            shell: Arc::new(shell.clone()),
            clock: clock.clone(),
            permissions: Arc::new(AllowAllPermissions),
        };
        let svc = TaskService::new(TaskServiceConfig::default(), hosts);
        let atm = svc.atm_binder();
        let acc = svc.controller_binder().unwrap();
        Env { svc, clock, resolver, starter, wm, shell, atm, acc }
    }

    /// Registers an activity in the fake package manager.
    pub fn add(&self, pkg: &str, class: &str, uid: i32) {
        self.resolver.add_activity(info(pkg, class, uid));
    }

    /// Attaches a fake process (what the AM adapter does after `attachApplication`).
    pub fn attach(&self, app: &Arc<FakeApp>) {
        let a = self.svc.process_attached(app.pid, app.uid, &app.process, app.thread.clone());
        *app.app_thread.lock().unwrap() = Some(a);
    }

    // ---- calling the service as a Java client does -------------------------------------------

    /// A raw transaction with the interface token, as the Java proxy writes it.
    pub fn call(&self, binder: &SpIBinder, desc: &str, code: u32, pid: i32, uid: i32, oneway: bool, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(desc);
        build(&mut d);
        let flags = if oneway { FLAG_ONEWAY } else { 0 };
        let r = with_calling_identity(pid, uid as u32, || binder.transact(code, &d, flags));
        let mut r = r.map_err(Status::Transport)?;
        if oneway {
            return Ok(r);
        }
        Status::read_header(&mut r)?;
        Ok(r)
    }

    /// `IActivityTaskManager.startActivity` exactly as `Instrumentation.execStartActivity` sends it:
    /// `resultTo`, `profilerInfo` and `options` are null unless given.
    pub fn start_activity(&self, caller: Option<&FakeApp>, pkg: &str, intent: &Intent, result_to: Option<&SpIBinder>, who: Option<&str>, code: i32, flags: i32, options: Option<&Bundle>) -> Result<i32, Status> {
        let (pid, uid) = caller.map(|c| (c.pid, c.uid)).unwrap_or((900, 1000));
        let mut r = self.call(&self.atm, ATM, 1, pid, uid, false, |d| {
            d.write_strong_binder(caller.map(|c| &c.thread));
            d.write_string16(Some(pkg));
            d.write_string16(None);
            rbbinder::parcelable::write_typed_object(d, Some(intent));
            d.write_string16(None);
            d.write_strong_binder(result_to);
            d.write_string16(who);
            d.write_i32(code);
            d.write_i32(flags);
            d.write_i32(0); // profilerInfo null
            match options {
                Some(b) => {
                    d.write_i32(1);
                    rbbinder::Parcelable::write_to_parcel(b, d);
                }
                None => d.write_i32(0),
            }
        })?;
        Ok(r.read_i32().map_err(Status::Transport)?)
    }

    /// The activity-client controller as the app sees it (generated proxy), calls made as `app`.
    pub fn as_app<R>(&self, app: &FakeApp, f: impl FnOnce(&ActivityClientControllerProxy) -> R) -> R {
        let p = ActivityClientControllerProxy::new(self.acc.clone());
        with_calling_identity(app.pid, app.uid as u32, || f(&p))
    }

    /// Like `autorespond`, but returns the transactions themselves.
    pub fn drain(&self, app: &Arc<FakeApp>) -> Vec<ClientTransaction> {
        let mut all = Vec::new();
        loop {
            self.svc.quiesce();
            let txs = app.take();
            if txs.is_empty() {
                return all;
            }
            for tx in txs {
                for item in &tx.items {
                    self.respond(app, item);
                }
                all.push(tx);
            }
        }
    }

    pub fn token_binder_of(&self, c: &ComponentName) -> Option<SpIBinder> {
        self.svc.quiesce();
        let comp = rbtask::ComponentName::new(c.package_name(), c.class_name());
        self.svc.with_core(|core| {
            core.all_activities().into_iter().find(|a| core.activity_component(*a).as_ref() == Some(&comp))
        })
        .and_then(|a| self.svc.token_binder(a))
    }

    /// Plays the app side for everything `app` was sent since the last call, until quiet: resumes report
    /// `activityResumed` + `activityIdle`, pauses `activityPaused`, stops `activityStopped`, finishing destroys
    /// `activityDestroyed`, a lost top-resumed state `activityTopResumedStateLost`.
    pub fn autorespond(&self, app: &Arc<FakeApp>) -> Vec<String> {
        let mut all = Vec::new();
        loop {
            self.svc.quiesce();
            let txs = app.take();
            if txs.is_empty() {
                return all;
            }
            for tx in txs {
                all.push(self.describe(&tx));
                for item in &tx.items {
                    self.respond(app, item);
                }
            }
        }
    }

    pub fn respond_pub(&self, app: &Arc<FakeApp>, item: &ClientTransactionItem) {
        self.respond(app, item)
    }

    fn respond(&self, app: &Arc<FakeApp>, item: &ClientTransactionItem) {
        use ClientTransactionItem::*;
        match item {
            LaunchActivity(l) => {
                if let Some(c) = &l.activity_client_controller {
                    *app.controller.lock().unwrap() = Some(c.0.clone());
                }
            }
            ResumeActivity(r) => {
                let t = r.activity_token.0.clone();
                self.as_app(app, |p| {
                    let _ = p.activity_resumed(&t, false);
                });
                self.idle(app, &t);
            }
            PauseActivity(p) if !p.dont_report => {
                let t = p.activity_token.0.clone();
                self.as_app(app, |c| {
                    let _ = c.activity_paused(&t);
                });
            }
            StopActivity(s) => {
                let t = s.activity_token.0.clone();
                // activityStopped is oneway: raw call with a state bundle
                let mut st = Bundle::new();
                st.put_string("saved", "yes");
                let args = ActivityStoppedArgs { token: BinderRef(t), state: Some(st), persistent_state: None, handoff_activity_data: None, description: None };
                let _ = self.call(&self.acc, ACC, 6, app.pid, app.uid, true, |d| args.write(d));
            }
            DestroyActivity(d) if d.finished => {
                let t = d.activity_token.0.clone();
                self.as_app(app, |c| {
                    let _ = c.activity_destroyed(&t);
                });
            }
            TopResumedActivityChange(t) if !t.on_top => {
                let t = t.activity_token.0.clone();
                self.as_app(app, |c| {
                    let _ = c.activity_top_resumed_state_lost(&t);
                });
            }
            _ => {}
        }
    }

    /// `activityIdle` as `ActivityThread.Idler` sends it (a null config, `stopProfiling` false).
    pub fn idle(&self, app: &FakeApp, token: &SpIBinder) {
        let _ = self.call(&self.acc, ACC, 1, app.pid, app.uid, true, |d| {
            d.write_strong_binder(Some(token));
            d.write_i32(0); // Configuration null
            d.write_bool(false);
        });
    }

    /// A readable line per item of a transaction.
    pub fn describe(&self, tx: &ClientTransaction) -> String {
        let name = |b: &BinderRef| -> String {
            match self.svc.activity_for_binder(&b.0) {
                Some(a) => self
                    .svc
                    .with_core(|c| c.activity_component(a))
                    .map(|c| c.class.rsplit('.').next().unwrap_or("").to_string())
                    .unwrap_or_else(|| format!("#{}", a.0)),
                None => "?".into(),
            }
        };
        let parts: Vec<String> = tx
            .items
            .iter()
            .map(|i| {
                use ClientTransactionItem::*;
                match i {
                    LaunchActivity(l) => format!("Launch({})", name(&l.activity_token)),
                    ResumeActivity(r) => format!("Resume({})", name(&r.activity_token)),
                    PauseActivity(p) => format!("Pause({}{}{})", name(&p.activity_token), if p.finished { ",finishing" } else { "" }, if p.dont_report { ",dontReport" } else { "" }),
                    StopActivity(s) => format!("Stop({})", name(&s.activity_token)),
                    StartActivity(s) => format!("Start({})", name(&s.activity_token)),
                    DestroyActivity(d) => format!("Destroy({}{})", name(&d.activity_token), if d.finished { ",finished" } else { "" }),
                    NewIntent(n) => format!("NewIntent({}{})", name(&n.activity_token), if n.resume { ",resume" } else { "" }),
                    ActivityResult(r) => format!("Result({})", name(&r.activity_token)),
                    ActivityRelaunch(r) => format!("Relaunch({})", name(&r.activity_token)),
                    ActivityConfigurationChange(c) => format!("ConfigChange({})", name(&c.activity_token)),
                    TopResumedActivityChange(t) => format!("TopResumed({},{})", name(&t.activity_token), t.on_top),
                    other => other.class_name().rsplit('.').next().unwrap().to_string(),
                }
            })
            .collect();
        parts.join("+")
    }
}

/// Everything an app received, flattened.
pub fn flat(txs: &[ClientTransaction], env: &Env) -> Vec<String> {
    txs.iter().map(|t| env.describe(t)).collect()
}

pub fn launch_of(tx: &ClientTransaction) -> Option<&LaunchActivityItem> {
    tx.items.iter().find_map(|i| match i {
        ClientTransactionItem::LaunchActivity(l) => Some(&**l),
        _ => None,
    })
}

// ---- more helpers ---------------------------------------------------------------------------

/// A recording binder: remembers every transaction `(code, interface token present, bytes)`.
pub struct Recorder {
    pub desc: String,
    pub calls: Arc<Mutex<Vec<(u32, Vec<u8>)>>>,
}

impl Remotable for Recorder {
    fn descriptor(&self) -> String {
        self.desc.clone()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        self.calls.lock().unwrap().push((code, data.data().to_vec()));
        0
    }
}

pub fn recorder(desc: &str) -> (SpIBinder, Arc<Mutex<Vec<(u32, Vec<u8>)>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    (SpIBinder::Local(Arc::new(Recorder { desc: desc.to_string(), calls: calls.clone() }) as Arc<dyn Remotable>), calls)
}

impl Env {
    /// Starts activity `class` of `app`'s package from the shell, attaches and settles it. Returns its token binder.
    pub fn boot(&self, app: &Arc<FakeApp>, class: &str) -> SpIBinder {
        let pkg = "com.example";
        assert_eq!(self.start_activity(None, "android", &launcher(pkg, class), None, None, -1, 0, None).unwrap(), 0);
        if self.svc.directory().by_pid(app.pid).is_none() {
            self.attach(app);
        }
        self.autorespond(app);
        self.token_binder_of(&ComponentName::new(pkg, class)).expect("token")
    }

    /// A call to the controller made as `app`, with the Java wire form of `f`.
    pub fn acc_raw(&self, app: &FakeApp, code: u32, oneway: bool, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        self.call(&self.acc, ACC, code, app.pid, app.uid, oneway, build)
    }
}

/// States of the core as a compact string, `A:Resumed B:Stopped`.
pub fn states(env: &Env) -> String {
    env.svc.with_core(|c| {
        c.all_activities()
            .into_iter()
            .map(|a| format!("{}:{:?}", c.activity_component(a).unwrap().class.rsplit('.').next().unwrap(), c.activity_state(a).unwrap()))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// A binder that decodes each transaction with `f` (while the parcel still has its binder objects) and keeps the text.
pub struct Decoder {
    pub desc: String,
    pub out: Arc<Mutex<Vec<String>>>,
    pub f: Box<dyn Fn(u32, &mut Parcel) -> String + Send + Sync>,
}

impl Remotable for Decoder {
    fn descriptor(&self) -> String {
        self.desc.clone()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        let s = (self.f)(code, data);
        self.out.lock().unwrap().push(s);
        0
    }
}

pub fn decoder(desc: &str, f: impl Fn(u32, &mut Parcel) -> String + Send + Sync + 'static) -> (SpIBinder, Arc<Mutex<Vec<String>>>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    (SpIBinder::Local(Arc::new(Decoder { desc: desc.to_string(), out: out.clone(), f: Box::new(f) }) as Arc<dyn Remotable>), out)
}

/// An `ITaskStackListener` that describes what it receives.
pub fn task_listener() -> (SpIBinder, Arc<Mutex<Vec<String>>>) {
    decoder("android.app.ITaskStackListener", |code, d| {
        assert!(d.enforce_interface("android.app.ITaskStackListener"));
        match code {
            1 => "stackChanged".into(),
            9 => {
                let id = d.read_i32().unwrap();
                let c = rbbinder::parcelable::read_typed_object::<ComponentName>(d).unwrap().unwrap();
                format!("created({id},{})", c.flatten_to_short_string())
            }
            10 => format!("removed({})", d.read_i32().unwrap()),
            11 | 26 | 12 => {
                let t = rbbinder::parcelable::read_typed_object::<RunningTaskInfo>(d).expect("RunningTaskInfo decodes").unwrap();
                let n = match code {
                    11 => "movedToFront",
                    26 => "movedToBack",
                    _ => "descriptionChanged",
                };
                format!(
                    "{n}({},top={},label={})",
                    t.task.task_id,
                    t.task.top_activity.as_ref().map(|c| c.flatten_to_short_string()).unwrap_or_default(),
                    t.task.task_description.as_ref().and_then(|d| d.label.clone()).unwrap_or_default()
                )
            }
            13 => format!("orientation({},{})", d.read_i32().unwrap(), d.read_i32().unwrap()),
            20 => "recentsUpdated".into(),
            c => format!("code{c}"),
        }
    })
}
