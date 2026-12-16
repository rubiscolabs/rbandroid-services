//! PendingIntents and URI grants over a REAL binder device (run in the VM rig, `tools/vm/run.sh` is the cargo runner).
//!
//! The server (this process, uid 0) hosts a servicemanager, the real `activity` service of `rbsvc-am` with the PendingIntent
//! and URI handlers installed (`AmEnv`: broadcasts and services run through the real cores), the `uri_grants` service, and a
//! broker. Two REAL child processes (this test binary re-executed after `setuid`) play two apps:
//!
//! * the **creator** (uid 10001) calls `getIntentSenderWithFeature` three times (activity, broadcast, service),
//!   hands the three `IIntentSender` binders to the broker, grants a persistable URI to the sender, and EXITS;
//! * the **sender** (uid 10002) takes the binders from the broker, sends them (`sendIntentSender`, `IIntentSender.send`),
//!   listens for cancellation, checks the URI grant and persists it.
//!
//! The server checks that every effect fired with the creator's identity (kernel-reported uids), that the records outlived the
//! creator's process, that the process start for the creator's service/receiver was requested, and the cancellation.

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbabi_intent::consts::*;
use rbabi_intent::{ComponentName, Intent, IntentFilter, Uri};
use rbbinder::parcelable::{write_typed_list, write_typed_object};
use rbbinder::{binderfs, FLAG_ONEWAY, Parcel, ProcessState, Remotable, SpIBinder, Status, StatusT};
use rbpi::core::pi::ActivityState;
use rbpi::core::uri::{PermissionChecker, ProviderInfo, ProviderLookup, UriEnv};
use rbpi::core::*;
use rbpi::svc::env::ActivityLauncher;
use rbpi::svc::fakes::FakeUriEnv;
use rbpi::svc::install::{add_service, install};
use rbpi::svc::pending::CallerId;
use rbpi::svc::urisvc::UriSvcEnv;
use rbsm::ServiceManager;
use rbsvc_am::fakes::*;
use rbsvc_am::*;
use std::result::Result;

const TEST: &str = "pending_intents_and_uri_grants_over_a_real_binder_device";
const CREATOR: i32 = 10001;
const SENDER: i32 = 10002;
const RECEIVER_APP: i32 = 10003;
const AM: &str = "android.app.IActivityManager";

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    let p = binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap();
    let _ = std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o666));
    p
}

fn wait_for<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t0.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn get_service(cm: &SpIBinder, name: &str) -> SpIBinder {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap().unwrap_or_else(|| panic!("service {name} registered"))
}

// ---- the broker: hands binders from one process to another --------------------------------------------------------------

#[derive(Default)]
struct Broker {
    slots: Mutex<Vec<SpIBinder>>,
}

impl Remotable for Broker {
    fn descriptor(&self) -> String {
        "rbpi.e2e.Broker".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        data.enforce_interface("rbpi.e2e.Broker");
        match code {
            1 => {
                if let Ok(Some(b)) = data.read_strong_binder() {
                    self.slots.lock().unwrap().push(b);
                }
                reply.write_no_exception();
            }
            2 => {
                let n = self.slots.lock().unwrap().len() as i32;
                reply.write_no_exception();
                reply.write_i32(n);
                for b in self.slots.lock().unwrap().iter() {
                    reply.write_strong_binder(Some(b));
                }
            }
            _ => return rbbinder::status::UNKNOWN_TRANSACTION,
        }
        0
    }
}

// ---- a binder that tells its process what it heard -----------------------------------------------------------------------

struct Listener {
    name: &'static str,
    calls: Arc<Mutex<Vec<(u32, Vec<u8>)>>>,
}

impl Remotable for Listener {
    fn descriptor(&self) -> String {
        self.name.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        self.calls.lock().unwrap().push((code, data.data().to_vec()));
        0
    }
}

fn listener(name: &'static str) -> (SpIBinder, Arc<Mutex<Vec<(u32, Vec<u8>)>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    (SpIBinder::new_local(Listener { name, calls: calls.clone() }), calls)
}

// ---- the child processes ------------------------------------------------------------------------------------------------

fn say(s: &str) {
    println!("APP:{s}");
}

fn call(am: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(AM);
    build(&mut d);
    let mut r = am.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

/// `getIntentSenderWithFeature(type, "com.creator", "feat", null, null, requestCode, [intent], null, flags, null, 0)`.
fn get_sender(am: &SpIBinder, kind: i32, intent: &Intent, flags: i32) -> SpIBinder {
    let mut r = call(am, 71, |d| {
        d.write_i32(kind);
        d.write_str16("com.creator");
        d.write_string16(Some("feat"));
        d.write_strong_binder(None);
        d.write_string16(None);
        d.write_i32(kind); // request code
        write_typed_list(d, Some(std::slice::from_ref(intent)));
        d.write_string_array(None);
        d.write_i32(flags);
        d.write_i32(0); // null options
        d.write_i32(0);
    })
    .expect("getIntentSenderWithFeature");
    r.read_strong_binder().unwrap().expect("a PendingIntent")
}

fn creator_main(dev: &str) {
    let ps = ProcessState::open(dev, 4).expect("open binder as the creator");
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let am = get_service(&cm, "activity");
    let broker = get_service(&cm, "rbpi_broker");

    let mut activity = Intent::with_action("com.creator.OPEN");
    activity.set_component(Some(ComponentName::new("com.creator", "com.creator.Main")));
    activity.set_flags(FLAG_ACTIVITY_NEW_TASK);
    let mut broadcast = Intent::with_action("com.creator.PING");
    broadcast.set_component(Some(ComponentName::new("com.receiver", "com.receiver.Recv")));
    let mut service = Intent::with_action("com.creator.START");
    service.set_component(Some(ComponentName::new("com.creator", "com.creator.Svc")));
    let pis = [
        get_sender(&am, INTENT_SENDER_ACTIVITY, &activity, FLAG_IMMUTABLE),
        get_sender(&am, INTENT_SENDER_BROADCAST, &broadcast, FLAG_MUTABLE),
        get_sender(&am, INTENT_SENDER_SERVICE, &service, FLAG_IMMUTABLE),
    ];
    for b in &pis {
        let mut d = Parcel::new();
        d.write_interface_token("rbpi.e2e.Broker");
        d.write_strong_binder(Some(b));
        let mut r = broker.transact(1, &d, 0).expect("broker.put");
        Status::read_header(&mut r).unwrap();
    }
    // the same request is the same PendingIntent: the same node
    let again = get_sender(&am, INTENT_SENDER_SERVICE, &service, FLAG_IMMUTABLE);
    assert!(again.ptr_eq(&pis[2]), "equal requests give the same IIntentSender");
    // a persistable URI grant for the sender: grantUriPermission(thread, target, uri, mode, user)
    let thread = listener("android.app.IApplicationThread").0;
    call(&am, 63, |d| {
        d.write_strong_binder(Some(&thread));
        d.write_string16(Some("com.sender"));
        write_typed_object(d, Some(&Uri::parse("content://com.creator.docs/doc/1")));
        d.write_i32(FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        d.write_i32(0);
    })
    .expect("grantUriPermission");
    say("CREATED");
    // exit: the PendingIntents must keep working without us
    std::process::exit(0);
}

fn sender_main(dev: &str) {
    let ps = ProcessState::open(dev, 4).expect("open binder as the sender");
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let am = get_service(&cm, "activity");
    let broker = get_service(&cm, "rbpi_broker");
    let ug = get_service(&cm, "uri_grants");

    let mut d = Parcel::new();
    d.write_interface_token("rbpi.e2e.Broker");
    let mut r = broker.transact(2, &d, 0).expect("broker.get");
    Status::read_header(&mut r).unwrap();
    let n = r.read_i32().unwrap();
    assert_eq!(n, 3);
    let pis: Vec<SpIBinder> = (0..n).map(|_| r.read_strong_binder().unwrap().unwrap()).collect();
    let (activity, broadcast, service) = (&pis[0], &pis[1], &pis[2]);

    // getInfoForIntentSender: who created it
    let mut r = call(&am, 73, |d| d.write_strong_binder(Some(activity))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("com.creator"));
    assert_eq!(r.read_i32().unwrap(), CREATOR);
    say("INFO");

    let thread = listener("android.app.IApplicationThread").0;
    let send = |target: &SpIBinder, intent: Option<&Intent>, finished: Option<&SpIBinder>| -> i32 {
        let mut r = call(&am, 213, |d| {
            d.write_strong_binder(Some(&thread));
            d.write_strong_binder(Some(target));
            d.write_strong_binder(None);
            d.write_i32(0);
            write_typed_object(d, intent);
            d.write_string16(None);
            d.write_strong_binder(finished);
            d.write_string16(None);
            d.write_i32(0);
        })
        .expect("sendIntentSender");
        r.read_i32().unwrap()
    };

    // 1. the activity PendingIntent (immutable: the fill-in is ignored)
    let mut evil = Intent::with_action("EVIL");
    evil.set_component(Some(ComponentName::new("victim", "victim.V")));
    assert_eq!(send(activity, Some(&evil), None), 0);
    say("ACTIVITY_SENT");
    // ... and straight through the PendingIntent's own binder, oneway
    let mut d = Parcel::new();
    d.write_interface_token("android.content.IIntentSender");
    d.write_i32(0);
    d.write_i32(0);
    d.write_string16(None);
    d.write_strong_binder(None);
    d.write_strong_binder(None);
    d.write_string16(None);
    d.write_i32(0);
    activity.transact(1, &d, FLAG_ONEWAY).expect("IIntentSender.send");
    say("ACTIVITY_SENT_ONEWAY");

    // 2. the service PendingIntent with a completion callback
    let (rcv, calls) = listener("android.content.IIntentReceiver");
    assert_eq!(send(service, None, Some(&rcv)), 0);
    wait_for("performReceive", Duration::from_secs(10), || (!calls.lock().unwrap().is_empty()).then_some(()));
    say("FINISHED");

    // 3. the broadcast PendingIntent (mutable: the fill-in adds an extra)
    let mut fill = Intent::new();
    fill.extras_mut().put_int("from_sender", 1);
    assert_eq!(send(broadcast, Some(&fill), None), 0);
    say("BROADCAST_SENT");

    // 4. only the owner may cancel
    let denied = call(&am, 72, |d| d.write_strong_binder(Some(broadcast)));
    assert!(matches!(denied, Err(Status::Exception { code, .. }) if code == rbbinder::status::EX_SECURITY), "{denied:?}");
    say("DENIED");

    // 5. a cancel listener: the server cancels as the creator
    let (cancel_l, cancel_calls) = listener("com.android.internal.os.IResultReceiver");
    let mut r = call(&am, 74, |d| {
        d.write_strong_binder(Some(broadcast));
        d.write_strong_binder(Some(&cancel_l));
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    say("LISTENING");
    wait_for("RESULT_CANCELED", Duration::from_secs(10), || (!cancel_calls.lock().unwrap().is_empty()).then_some(()));
    let (code, bytes) = cancel_calls.lock().unwrap()[0].clone();
    let mut p = Parcel::from_bytes(bytes);
    p.enforce_interface("com.android.internal.os.IResultReceiver");
    assert_eq!((code, p.read_i32().unwrap()), (1, 0));
    // sending a canceled PendingIntent: START_CANCELED
    assert_eq!(send(broadcast, None, None), START_CANCELED);
    say("CANCELLED");

    // 6. the URI the creator granted: readable by me, and nothing else; then persist it
    let check = |uri: &str| -> i32 {
        let mut r = call(&am, 60, |d| {
            write_typed_object(d, Some(&Uri::parse(uri)));
            d.write_i32(std::process::id() as i32);
            d.write_i32(unsafe { libc::getuid() } as i32);
            d.write_i32(FLAG_GRANT_READ_URI_PERMISSION);
            d.write_i32(0);
            d.write_strong_binder(None);
        })
        .unwrap();
        r.read_i32().unwrap()
    };
    assert_eq!(check("content://com.creator.docs/doc/1"), 0);
    assert_eq!(check("content://com.creator.docs/doc/2"), -1);
    let mut d = Parcel::new();
    d.write_interface_token("android.app.IUriGrantsManager");
    write_typed_object(&mut d, Some(&Uri::parse("content://com.creator.docs/doc/1")));
    d.write_i32(FLAG_GRANT_READ_URI_PERMISSION);
    d.write_string16(None); // toPackage: the caller itself
    d.write_i32(0);
    let mut r = ug.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).expect("takePersistableUriPermission");
    let mut d = Parcel::new();
    d.write_interface_token("android.app.IUriGrantsManager");
    d.write_string16(Some("com.sender"));
    d.write_bool(true);
    d.write_bool(true);
    let mut r = ug.transact(6, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    let list = rbpi::svc::urisvc::read_uri_permission_slice(&mut r).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].mode_flags, FLAG_GRANT_READ_URI_PERMISSION);
    say("URI_OK");
    std::process::exit(0);
}

// ---- the server -----------------------------------------------------------------------------------------------------------

struct RecLauncher {
    started: Mutex<Vec<(i32, i32, String, Intent)>>,
}

impl ActivityLauncher for RecLauncher {
    fn start_activity(&self, a: &rbpi::core::pi::StartActivity, _result_to: Option<&SpIBinder>) -> Result<i32, ()> {
        self.started.lock().unwrap().push((a.creator_uid, a.calling_uid, a.package.clone(), a.intent.clone()));
        Ok(0)
    }
    fn activity_state(&self, _t: &SpIBinder) -> ActivityState {
        ActivityState::Alive
    }
}

/// The URI environment: the provider is the creator's, threads resolve to the calling uid.
struct E2eUri(FakeUriEnv);

impl ProviderLookup for E2eUri {
    fn resolve_content_provider(&self, a: &str, u: i32, c: i32) -> Option<ProviderInfo> {
        self.0.resolve_content_provider(a, u, c)
    }
    fn package_uid(&self, p: &str, u: i32) -> Option<i32> {
        ProviderLookup::package_uid(&self.0, p, u)
    }
}
impl PermissionChecker for E2eUri {
    fn check_uid_permission(&self, p: &str, uid: i32) -> bool {
        self.0.check_uid_permission(p, uid)
    }
    fn check_component_permission(&self, p: &str, uid: i32, o: i32, e: bool) -> bool {
        self.0.check_component_permission(p, uid, o, e)
    }
    fn check_provider_uri_permission(&self, uri: &Uri, u: i32, uid: i32, m: i32) -> bool {
        self.0.check_provider_uri_permission(uri, u, uid, m)
    }
}
impl UriEnv for E2eUri {}
impl UriSvcEnv for E2eUri {
    fn check_permission(&self, p: &str, pid: i32, uid: i32) -> bool {
        UriSvcEnv::check_permission(&self.0, p, pid, uid)
    }
    fn handle_incoming_user(&self, pid: i32, uid: i32, user: i32, name: &str) -> Result<i32, rbpi::core::pi::PiError> {
        self.0.handle_incoming_user(pid, uid, user, name)
    }
    fn uid_of_thread(&self, _thread: &SpIBinder) -> Option<i32> {
        Some(rbbinder::calling_uid() as i32) // the app calls for itself
    }
    fn now_ms(&self) -> i64 {
        1234
    }
}

fn spawn_child(dev: &std::path::Path, role: &str, uid: u32) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env("RB_PI_E2E_ROLE", role)
        .env("RB_PI_E2E_DEVICE", dev)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // SAFETY: setgid/setuid between fork and exec, async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgid(uid) != 0 || libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn child");
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(i) = l.find("APP:") {
                let _ = tx.send(l[i + 4..].to_string());
            }
        }
    });
    (child, rx)
}

fn want(rx: &std::sync::mpsc::Receiver<String>, tag: &str, seen: &mut Vec<String>) {
    let t0 = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(l) => {
                seen.push(l.clone());
                if l == tag {
                    return;
                }
            }
            Err(_) => assert!(t0.elapsed() < Duration::from_secs(40), "waiting for {tag}, saw {seen:?}"),
        }
    }
}

#[test]
fn pending_intents_and_uri_grants_over_a_real_binder_device() {
    match std::env::var("RB_PI_E2E_ROLE").as_deref() {
        Ok("creator") => creator_main(&std::env::var("RB_PI_E2E_DEVICE").unwrap()),
        Ok("sender") => sender_main(&std::env::var("RB_PI_E2E_DEVICE").unwrap()),
        _ => {}
    }
    if binderfs::sandbox_mount().is_none() {
        eprintln!("skipped: no binderfs (run through tools/vm/run.sh, the cargo runner)");
        return;
    }
    let dev = device("pi-e2e");

    // servicemanager and the server's binder connection
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let cm = srv_ps.context_manager();

    // the activity manager with real cores, the real clock and timer thread; the package roster
    let mut fakes = Fakes::new();
    let clock = Arc::new(SystemClock);
    fakes.perms = Arc::new(FakePerms::allow_all());
    let mut host = fakes.host();
    host.clock = clock.clone();
    host.scheduler = rbsvc_am::timer::ThreadScheduler::new(clock);
    let am_ = ActivityManager::new(host, AmOptions::default());
    let creator_app = fakes.packages.add_app("com.creator", CREATOR);
    fakes.packages.add_app("com.sender", SENDER);
    let receiver_app = fakes.packages.add_app("com.receiver", RECEIVER_APP);
    fakes.packages.add_service(&creator_app, "com.creator.Svc");
    fakes.packages.add_receiver(&receiver_app, "com.receiver.Recv", vec![IntentFilter::with_action("com.creator.PING")]);
    fakes.perms.background_exempt.lock().unwrap().push(CREATOR);
    am_.install(&cm).expect("install activity");

    // the PendingIntent and URI services
    let launcher = Arc::new(RecLauncher { started: Mutex::new(Vec::new()) });
    let uenv = FakeUriEnv::new();
    for (p, uid) in [("com.creator", CREATOR), ("com.sender", SENDER), ("com.receiver", RECEIVER_APP)] {
        uenv.add_package(p, uid);
    }
    uenv.add_provider(ProviderInfo {
        authority: "com.creator.docs".into(),
        package: "com.creator".into(),
        name: "com.creator.Docs".into(),
        uid: CREATOR,
        exported: true,
        grant_uri_permissions: true,
        read_permission: Some("com.creator.READ".into()),
        ..Default::default()
    });
    let store = Arc::new(rbpi::core::uri::MemoryStore::default());
    let installed = install(&am_, &cm, launcher.clone(), Arc::new(E2eUri(uenv)), Some(store.clone())).expect("install rbpi");
    let broker = SpIBinder::new_local(Broker::default());
    add_service(&cm, "rbpi_broker", &broker, true).unwrap();

    // ---- the creator makes three PendingIntents and dies ----
    let (mut creator, crx) = spawn_child(&dev, "creator", CREATOR as u32);
    let mut seen = Vec::new();
    want(&crx, "CREATED", &mut seen);
    let st = creator.wait().unwrap();
    assert!(st.success(), "creator failed: {st:?}");
    assert_eq!(installed.pending_intents.count_for_uid(CREATOR), 3, "three records, owned by the creator's uid");

    // ---- the sender (another uid, another process) uses them ----
    let (mut sender, srx) = spawn_child(&dev, "sender", SENDER as u32);
    let mut sseen = Vec::new();
    want(&srx, "INFO", &mut sseen);
    want(&srx, "ACTIVITY_SENT", &mut sseen);
    want(&srx, "ACTIVITY_SENT_ONEWAY", &mut sseen);
    // the activity started as the creator, twice, with the creator's intent whatever the sender filled in
    let started = wait_for("activity starts", Duration::from_secs(10), || {
        let s = launcher.started.lock().unwrap().clone();
        (s.len() >= 2).then_some(s)
    });
    for (creator_uid, calling_uid, package, intent) in &started {
        assert_eq!((*creator_uid, *calling_uid, package.as_str()), (CREATOR, SENDER, "com.creator"), "kernel-reported identities");
        assert_eq!(intent.action.as_deref(), Some("com.creator.OPEN"));
        assert_eq!(intent.component, Some(ComponentName::new("com.creator", "com.creator.Main")));
    }
    // the service started in the creator's app: its (dead) process is started again for it, with the creator's uid
    want(&srx, "FINISHED", &mut sseen);
    let svc_start = wait_for("creator process start", Duration::from_secs(10), || fakes.starter.started.lock().unwrap().iter().find(|r| r.uid == CREATOR).cloned());
    assert_eq!(svc_start.uid, CREATOR);
    // the broadcast goes to the receiver's manifest receiver: its process is started (after the queue's delay)
    want(&srx, "BROADCAST_SENT", &mut sseen);
    let rcv_start = wait_for("receiver process start", Duration::from_secs(20), || fakes.starter.started.lock().unwrap().iter().find(|r| r.uid == RECEIVER_APP).cloned());
    assert_eq!(rcv_start.uid, RECEIVER_APP);

    want(&srx, "DENIED", &mut sseen);
    want(&srx, "LISTENING", &mut sseen);
    // the server cancels the broadcast PendingIntent as its creator
    let broadcast_binder = broker.clone();
    let _ = broadcast_binder;
    let pi_binder = {
        // the second record of the creator is the broadcast one
        let mut d = Parcel::new();
        d.write_interface_token("rbpi.e2e.Broker");
        let mut r = get_service(&cm, "rbpi_broker").transact(2, &d, 0).unwrap();
        Status::read_header(&mut r).unwrap();
        let n = r.read_i32().unwrap();
        let v: Vec<SpIBinder> = (0..n).map(|_| r.read_strong_binder().unwrap().unwrap()).collect();
        v[1].clone()
    };
    installed.pending_intents.cancel_intent_sender(CallerId { pid: 1, uid: CREATOR }, &pi_binder).expect("owner cancels");
    want(&srx, "CANCELLED", &mut sseen);
    want(&srx, "URI_OK", &mut sseen);
    let st = sender.wait().unwrap();
    assert!(st.success(), "sender failed: {st:?}");

    // the persisted grant is in the store after the debounce (here: explicitly)
    assert_eq!(installed.uri_grants.persist_now().unwrap(), 1);
    assert!(store.text.lock().unwrap().as_ref().unwrap().contains("content://com.creator.docs/doc/1"));
    eprintln!("e2e: creator saw {seen:?}; sender saw {sseen:?}; activity starts {}", started.len());
}
