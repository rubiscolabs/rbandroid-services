//! Test support: a fake app (an `IApplicationThread` that decodes and records everything the service sends it), fake
//! `IServiceConnection` / `IIntentReceiver` / `IUidObserver` binders, and request writers for the transactions the
//! generated proxies cannot send (null binders, unsupported methods).
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use rbabi_am as am;
use rbabi_app::{BindApplicationArgs, CompatibilityInfo, ProviderInfo, ServiceInfo};
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter, ParceledListSlice};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::*;
use rbbinder::{with_calling_identity, FnService, Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};
use rbifaces::r#gen::android::app::i_activity_manager::ActivityManagerProxy;
use rbifaces::r#gen::android::app::i_application_thread::{ApplicationThreadStub, IApplicationThread};
use rbsvc_am::fakes::Fakes;
use rbsvc_am::*;
use std::result::Result;

pub const AM_DESC: &str = "android.app.IActivityManager";

#[derive(Debug, Clone)]
pub enum Ev {
    Bind(Box<BindApplicationArgs>),
    CreateService { info: ServiceInfo, process_state: i32 },
    StopService,
    BindService { intent: Intent, rebind: bool },
    UnbindService { intent: Intent },
    ServiceArgs(Vec<am::ServiceStartArgs>),
    InstallProvider(ProviderInfo),
    PublishStatus { holder: Option<am::ContentProviderHolder>, authorities: String, user: i32, published: bool },
    Exit,
    Crash { message: String, type_id: i32, extras: Bundle },
    Registered { call: ReceiverEv },
    Manifest { call: ReceiverEv, class: String },
    Other(u32),
}

#[derive(Debug, Clone)]
pub struct ReceiverEv {
    pub intent: Intent,
    pub result_code: i32,
    pub data: Option<String>,
    pub extras_present: bool,
    pub ordered: bool,
    pub sticky: bool,
    pub assume_delivered: bool,
    pub sending_user: i32,
    pub process_state: i32,
    pub sent_from_uid: i32,
}

type Log = Arc<Mutex<Vec<Ev>>>;

struct Recorder {
    log: Log,
    tokens: Arc<Mutex<Vec<(String, SpIBinder)>>>,
}

impl IApplicationThread for Recorder {
    fn schedule_create_service(&self, token: &SpIBinder, info: &ServiceInfo, _c: &CompatibilityInfo, process_state: i32) -> rbbinder::Result<()> {
        self.tokens.lock().unwrap().push(("service".into(), token.clone()));
        self.log.lock().unwrap().push(Ev::CreateService { info: info.clone(), process_state });
        Ok(())
    }
    fn schedule_stop_service(&self, token: &SpIBinder) -> rbbinder::Result<()> {
        self.tokens.lock().unwrap().push(("stop".into(), token.clone()));
        self.log.lock().unwrap().push(Ev::StopService);
        Ok(())
    }
    fn schedule_bind_service(&self, token: &SpIBinder, bind_token: &SpIBinder, intent: &Intent, rebind: bool, _ps: i32, _seq: i64) -> rbbinder::Result<()> {
        self.tokens.lock().unwrap().push(("service".into(), token.clone()));
        self.tokens.lock().unwrap().push(("binding".into(), bind_token.clone()));
        self.log.lock().unwrap().push(Ev::BindService { intent: intent.clone(), rebind });
        Ok(())
    }
    fn schedule_unbind_service(&self, _t: &SpIBinder, _b: &SpIBinder, intent: &Intent) -> rbbinder::Result<()> {
        self.log.lock().unwrap().push(Ev::UnbindService { intent: intent.clone() });
        Ok(())
    }
    fn schedule_install_provider(&self, p: &ProviderInfo) -> rbbinder::Result<()> {
        self.log.lock().unwrap().push(Ev::InstallProvider(p.clone()));
        Ok(())
    }
    fn schedule_exit(&self) -> rbbinder::Result<()> {
        self.log.lock().unwrap().push(Ev::Exit);
        Ok(())
    }
    fn schedule_crash(&self, msg: &str, type_id: i32, extras: &Bundle) -> rbbinder::Result<()> {
        self.log.lock().unwrap().push(Ev::Crash { message: msg.into(), type_id, extras: extras.clone() });
        Ok(())
    }
}

/// An app process as seen from the service: records every call decoded with independent readers.
pub struct FakeApp {
    pub pid: i32,
    pub uid: i32,
    pub log: Log,
    pub tokens: Arc<Mutex<Vec<(String, SpIBinder)>>>,
    stub: ApplicationThreadStub<Recorder>,
}

impl FakeApp {
    pub fn new(pid: i32, uid: i32) -> Arc<FakeApp> {
        let log: Log = Arc::default();
        let tokens: Arc<Mutex<Vec<(String, SpIBinder)>>> = Arc::default();
        Arc::new(FakeApp { pid, uid, log: log.clone(), tokens: tokens.clone(), stub: ApplicationThreadStub::new(Recorder { log, tokens }) })
    }
    pub fn binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::Local(self.clone())
    }
    pub fn events(&self) -> Vec<Ev> {
        self.log.lock().unwrap().clone()
    }
    pub fn take(&self) -> Vec<Ev> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
    pub fn token(&self, kind: &str) -> SpIBinder {
        self.tokens.lock().unwrap().iter().rev().find(|(k, _)| k == kind).map(|(_, b)| b.clone()).expect("token")
    }
}

fn read_receiver(p: &mut Parcel, with_receiver: bool, sticky_field: bool) -> Option<(Option<SpIBinder>, ReceiverEv)> {
    let recv = if with_receiver { p.read_strong_binder().ok()? } else { None };
    let intent: Intent = read_typed_object(p).ok()??;
    let result_code = p.read_i32().ok()?;
    let data = p.read_string16().ok()?;
    let extras_present = p.read_i32().ok()? != 0;
    if extras_present {
        Bundle::read_from_parcel_for_test(p)?;
    }
    let ordered = p.read_bool().ok()?;
    let sticky = if sticky_field { p.read_bool().ok()? } else { false };
    let assume_delivered = p.read_bool().ok()?;
    let sending_user = p.read_i32().ok()?;
    let process_state = p.read_i32().ok()?;
    let sent_from_uid = p.read_i32().ok()?;
    Some((recv, ReceiverEv { intent, result_code, data, extras_present, ordered, sticky, assume_delivered, sending_user, process_state, sent_from_uid }))
}

trait BundleTest {
    fn read_from_parcel_for_test(p: &mut Parcel) -> Option<Bundle>;
}
impl BundleTest for Bundle {
    fn read_from_parcel_for_test(p: &mut Parcel) -> Option<Bundle> {
        use rbbinder::Parcelable;
        Bundle::read_from_parcel(p).ok()
    }
}

impl Remotable for FakeApp {
    fn descriptor(&self) -> String {
        "android.app.IApplicationThread".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        assert!(flags & FLAG_ONEWAY != 0, "every call on IApplicationThread is oneway (code {code})");
        let peek = &mut *data;
        let ev = match code {
            5 => {
                assert!(peek.enforce_interface("android.app.IApplicationThread"));
                Some(Ev::Bind(Box::new(BindApplicationArgs::read_args(peek).expect("bindApplication decodes"))))
            }
            8 => {
                assert!(peek.enforce_interface("android.app.IApplicationThread"));
                let tok = peek.read_strong_binder().unwrap().unwrap();
                self.tokens.lock().unwrap().push(("service".into(), tok));
                assert_eq!(peek.read_i32().unwrap(), 1);
                let s = ParceledListSlice::<am::ServiceStartArgs>::read_checked(peek).expect("slice decodes");
                Some(Ev::ServiceArgs(s.items))
            }
            59 => {
                assert!(peek.enforce_interface("android.app.IApplicationThread"));
                let holder: Option<am::ContentProviderHolder> = read_typed_object(peek).unwrap();
                let authorities = peek.read_str16().unwrap();
                let user = peek.read_i32().unwrap();
                let published = peek.read_bool().unwrap();
                Some(Ev::PublishStatus { holder, authorities, user, published })
            }
            14 => {
                assert!(peek.enforce_interface("android.app.IApplicationThread"));
                let (_r, call) = read_receiver(peek, true, true).expect("scheduleRegisteredReceiver decodes");
                Some(Ev::Registered { call })
            }
            1 => {
                assert!(peek.enforce_interface("android.app.IApplicationThread"));
                // Intent, ActivityInfo, CompatibilityInfo, then the common tail
                let intent: Intent = read_typed_object(peek).unwrap().unwrap();
                let info: rbabi_app::ActivityInfo = read_typed_object(peek).unwrap().unwrap();
                let _compat: CompatibilityInfo = read_typed_object(peek).unwrap().unwrap();
                let result_code = peek.read_i32().unwrap();
                let d = peek.read_string16().unwrap();
                let extras_present = peek.read_i32().unwrap() != 0;
                assert!(!extras_present);
                let ordered = peek.read_bool().unwrap();
                let assume_delivered = peek.read_bool().unwrap();
                let sending_user = peek.read_i32().unwrap();
                let process_state = peek.read_i32().unwrap();
                let sent_from_uid = peek.read_i32().unwrap();
                Some(Ev::Manifest {
                    class: info.component.item.name.clone().unwrap_or_default(),
                    call: ReceiverEv { intent, result_code, data: d, extras_present, ordered, sticky: false, assume_delivered, sending_user, process_state, sent_from_uid },
                })
            }
            _ => None,
        };
        if let Some(e) = ev {
            self.log.lock().unwrap().push(e);
            return OK;
        }
        let before = self.log.lock().unwrap().len();
        let r = self.stub.on_transact(code, data, reply, flags);
        if self.log.lock().unwrap().len() == before {
            self.log.lock().unwrap().push(Ev::Other(code));
        }
        r
    }
}

// ---- other recorders -----------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ConnEv {
    pub name: Option<ComponentName>,
    pub has_binder: bool,
    pub dead: bool,
}

pub struct FakeConnection(pub Arc<Mutex<Vec<ConnEv>>>);

impl Remotable for FakeConnection {
    fn descriptor(&self) -> String {
        "android.app.IServiceConnection".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        assert_eq!(code, 1);
        assert!(data.enforce_interface("android.app.IServiceConnection"));
        let name: Option<ComponentName> = read_typed_object(data).unwrap();
        let b = data.read_strong_binder().unwrap();
        let dead = data.read_bool().unwrap();
        self.0.lock().unwrap().push(ConnEv { name, has_binder: b.is_some(), dead });
        OK
    }
}

pub fn fake_connection() -> (SpIBinder, Arc<Mutex<Vec<ConnEv>>>) {
    let log: Arc<Mutex<Vec<ConnEv>>> = Arc::default();
    (SpIBinder::new_local(FakeConnection(log.clone())), log)
}

pub struct FakeReceiver(pub Arc<Mutex<Vec<ReceiverEv>>>);

impl Remotable for FakeReceiver {
    fn descriptor(&self) -> String {
        "android.content.IIntentReceiver".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        assert_eq!(code, 1);
        assert!(data.enforce_interface("android.content.IIntentReceiver"));
        let intent: Intent = read_typed_object(data).unwrap().unwrap();
        let result_code = data.read_i32().unwrap();
        let d = data.read_string16().unwrap();
        let extras_present = data.read_i32().unwrap() != 0;
        let ordered = data.read_bool().unwrap();
        let sticky = data.read_bool().unwrap();
        let sending_user = data.read_i32().unwrap();
        self.0.lock().unwrap().push(ReceiverEv { intent, result_code, data: d, extras_present, ordered, sticky, assume_delivered: false, sending_user, process_state: 0, sent_from_uid: 0 });
        OK
    }
}

pub fn fake_receiver() -> (SpIBinder, Arc<Mutex<Vec<ReceiverEv>>>) {
    let log: Arc<Mutex<Vec<ReceiverEv>>> = Arc::default();
    (SpIBinder::new_local(FakeReceiver(log.clone())), log)
}

fn noop(_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
    OK
}

/// Any binder object (a registered `IIntentReceiver` the test never calls, a token...).
pub fn dummy() -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: "dummy".into(), f: noop })
}

// ---- the harness -----------------------------------------------------------------------------------------------------

pub struct Harness {
    pub fakes: Fakes,
    pub am: ActivityManager,
    pub binder: SpIBinder,
    pub events: Arc<EventLog>,
}

#[derive(Default)]
pub struct EventLog {
    pub v: Mutex<Vec<String>>,
}

impl ProcessEventsSink for EventLog {
    fn process_attached(&self, p: ProcessInfoRef<'_>) {
        self.v.lock().unwrap().push(format!("attached {} pid={}", p.process_name, p.pid));
    }
    fn process_ready(&self, p: ProcessInfoRef<'_>) {
        self.v.lock().unwrap().push(format!("ready {} pid={}", p.process_name, p.pid));
    }
    fn process_start_failed(&self, n: &str, _u: i32, why: &str) {
        self.v.lock().unwrap().push(format!("start-failed {n}: {why}"));
    }
    fn process_died(&self, d: &rbproc::ProcessDied) {
        self.v.lock().unwrap().push(format!("died {} pid={}", d.process_name, d.pid));
    }
    fn uid_changed(&self, c: &rbproc::UidChange) {
        self.v.lock().unwrap().push(format!("uid {} change={:#x} state={}", c.uid, c.change, c.proc_state));
    }
    fn foreground_notification(&self, post: bool, package: &str, _uid: i32, _user: i32, id: i32, blob: Option<&NotificationBlob>) {
        self.v.lock().unwrap().push(format!("fgs-notif post={post} {package} id={id} blob={}", blob.map(|b| b.0.len()).unwrap_or(0)));
    }
}

impl Harness {
    pub fn new() -> Harness {
        Harness::with(Fakes::new())
    }

    pub fn with(fakes: Fakes) -> Harness {
        let am = ActivityManager::new(fakes.host(), AmOptions::default());
        let events = Arc::new(EventLog::default());
        am.add_sink(events.clone());
        let binder = am.binder();
        Harness { fakes, am, binder, events }
    }

    pub fn proxy(&self) -> ActivityManagerProxy {
        ActivityManagerProxy::new(self.binder.clone())
    }

    /// Runs `f` as a binder call from `pid`/`uid`.
    pub fn as_caller<R>(&self, pid: i32, uid: i32, f: impl FnOnce() -> R) -> R {
        with_calling_identity(pid, uid as u32, f)
    }

    /// Sends a raw request (token + `build`) and returns the reply parcel positioned after the exception header, or the exception.
    pub fn raw(&self, pid: i32, uid: i32, code: u32, oneway: bool, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(AM_DESC);
        build(&mut d);
        let b = self.binder.clone();
        let mut r = self.as_caller(pid, uid, || b.transact(code, &d, if oneway { FLAG_ONEWAY } else { 0 })).map_err(Status::Transport)?;
        if oneway {
            return Ok(r);
        }
        Status::read_header(&mut r)?;
        Ok(r)
    }

    /// Starts `package`'s process through the directory and attaches `app` to it (everything up to `bindApplication`).
    pub fn launch(&self, package: &str, app: &Arc<FakeApp>) -> u64 {
        use rbproc::*;
        let info = self.fakes.packages.application_info(package, 0).expect("app installed");
        let core_app = self.am.core.stores().put_app(&info);
        let req = StartRequest::new(&core_app, HostingRecord::new(HostingType::Activity, package));
        let dir = self.am.process_directory();
        dir.start_process(req);
        let seq = self.fakes.starter.started.lock().unwrap().last().expect("process start requested").start_seq;
        self.attach(app, seq);
        seq
    }

    pub fn attach(&self, app: &Arc<FakeApp>, seq: u64) {
        let r = self.as_caller(app.pid, app.uid, || self.proxy().attach_application(&app.binder(), seq as i64));
        r.expect("attachApplication");
    }

    pub fn finish_attach(&self, app: &Arc<FakeApp>, seq: u64) {
        self.as_caller(app.pid, app.uid, || self.proxy().finish_attach_application(seq as i64, 0)).expect("finishAttachApplication");
    }

    /// Install an app and return its info.
    pub fn install_app(&self, package: &str, uid: i32) -> rbabi_app::ApplicationInfo {
        self.fakes.packages.add_app(package, uid)
    }
}

use rbifaces::r#gen::android::app::i_activity_manager::IActivityManager;
use rbsvc_am::traits::PackageQuery;

pub fn intent_for(package: &str, class: &str) -> Intent {
    let mut i = Intent::new();
    i.set_component(Some(ComponentName::new(package, class)));
    i
}

// ---- raw request writers (what a real Context sends) ---------------------------------------------------------------------

/// `sendBroadcast(intent)`: resultTo, resultData, map, options all null.
pub fn write_plain_broadcast(d: &mut Parcel, caller: &SpIBinder, intent: &Intent) {
    d.write_strong_binder(Some(caller));
    d.write_string16(Some("feat"));
    write_typed_object(d, Some(intent));
    d.write_string16(None);
    d.write_strong_binder(None);
    d.write_i32(-1);
    d.write_string16(None);
    d.write_i32(0);
    d.write_string_array(None);
    d.write_string_array(None);
    d.write_string_array(None);
    d.write_i32(-1);
    d.write_i32(0);
    d.write_bool(false);
    d.write_bool(false);
    d.write_i32(0);
}

pub fn write_register(d: &mut Parcel, caller: &SpIBinder, package: &str, receiver: Option<&SpIBinder>, filter: &IntentFilter, flags: i32) {
    d.write_strong_binder(Some(caller));
    d.write_str16(package);
    d.write_string16(None);
    d.write_string16(Some("rid"));
    d.write_strong_binder(receiver);
    write_typed_object(d, Some(filter));
    d.write_string16(None);
    d.write_i32(0);
    d.write_i32(flags);
}
