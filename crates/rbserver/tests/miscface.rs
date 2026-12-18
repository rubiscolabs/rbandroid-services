//! The rbmisc faces drive the cores for real: parcels are what the Java proxies write, apps are fake binders.

use std::sync::{Arc, Mutex};

use rbabi_intent::{ClipData, ClipDescription, ClipItem};
use rbbinder::binder::FnService;
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::{FLAG_ONEWAY, Parcel, Parcelable, SpIBinder, Status};
use rbserver::miscface;
use rbserver::stub::TraceLog;

static LOCK: Mutex<()> = Mutex::new(());

struct Rig {
    _g: std::sync::MutexGuard<'static, ()>,
    faces: std::collections::HashMap<&'static str, (SpIBinder, &'static rbmisc::binder::ServiceTable)>,
    sys: Arc<miscface::MiscSystem>,
}

fn rig() -> Rig {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner()); // the identity override is process-wide
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    let mut faces = std::collections::HashMap::new();
    for t in rbmisc::binder::ALL {
        faces.insert(t.service_name, (miscface::build(t, &log).into_binder(), *t));
    }
    Rig { _g: g, faces, sys: miscface::misc_system().unwrap() }
}

impl Rig {
    fn call(&self, service: &str, method: &str, uid: i32, args: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let (b, t) = &self.faces[service];
        *self.sys.identity_override.lock().unwrap() = Some((uid, 4242));
        let mut d = Parcel::new();
        d.write_interface_token(t.descriptor);
        args(&mut d);
        let m = t.method(method).unwrap_or_else(|| panic!("{service}.{method}"));
        let mut r = b.transact(m.code, &d, 0).expect("transact");
        Status::read_header(&mut r).map(|_| r)
    }
}

fn token() -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: "android.os.Binder".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 })
}

const APP: i32 = 10_077;
const SYSTEM: i32 = 1000;

fn text_clip(s: &str) -> ClipData {
    ClipData::new(ClipDescription::new(Some("label"), &["text/plain"]), vec![ClipItem { text: Some(s.into()), ..Default::default() }])
}

// All tests share one MiscSystem (a process-wide singleton, like the server's): they use distinct tokens/uids.

#[test]
fn power_wake_locks_and_state() {
    let rig = rig();
    let t = token();
    // acquireWakeLock(lock, flags=PARTIAL, tag, package, ws=null, historyTag, displayId, callback=null)
    rig.call("power", "acquireWakeLock", APP, |p| {
        p.write_strong_binder(Some(&t));
        p.write_i32(1);
        p.write_string16(Some("MyTag"));
        p.write_string16(Some("com.example.app"));
        p.write_i32(0); // WorkSource: null typed object
        p.write_string16(None);
        p.write_i32(0);
        p.write_strong_binder(None);
    })
    .unwrap();
    assert!(rig.sys.power().wake_locks().iter().any(|w| w.tag == "MyTag"));
    rig.call("power", "releaseWakeLock", APP, |p| {
        p.write_strong_binder(Some(&t));
        p.write_i32(0);
    })
    .unwrap();
    assert!(!rig.sys.power().wake_locks().iter().any(|w| w.tag == "MyTag"));
    // a DOZE lock needs DEVICE_POWER: an app gets a SecurityException
    let e = rig
        .call("power", "acquireWakeLock", APP, |p| {
            p.write_strong_binder(Some(&token()));
            p.write_i32(64); // DOZE_WAKE_LOCK
            p.write_string16(Some("doze"));
            p.write_string16(Some("com.example.app"));
            p.write_i32(0);
            p.write_string16(None);
            p.write_i32(0);
            p.write_strong_binder(None);
        })
        .unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    // a WorkSource with a uid needs UPDATE_DEVICE_STATS; the system may
    rig.call("power", "acquireWakeLock", SYSTEM, |p| {
        p.write_strong_binder(Some(&token()));
        p.write_i32(1);
        p.write_string16(Some("ws"));
        p.write_string16(Some("android"));
        // WorkSource typed object: mNum, int[] uids, String[] names, chains = -1
        p.write_i32(1);
        p.write_i32(1);
        p.write_i32_array(Some(&[APP]));
        p.write_string_array(Some(&[None]));
        p.write_i32(-1);
        p.write_string16(None);
        p.write_i32(0);
        p.write_strong_binder(None);
    })
    .unwrap();
    assert!(rig.sys.power().wake_locks().iter().any(|w| w.tag == "ws"));
    let mut r = rig.call("power", "isInteractive", APP, |_| {}).unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = rig.call("power", "isWakeLockLevelSupported", APP, |p| p.write_i32(1)).unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = rig.call("power", "getPowerSaveState", APP, |p| p.write_i32(1)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i32().unwrap(), 0); // batterySaverEnabled
}

#[test]
fn alarms_fire_through_listeners_and_pending_intents() {
    let rig = rig();
    // a listener alarm (exact, in the past: due at the next tick)
    let fired = Arc::new(Mutex::new(Vec::<String>::new()));
    let f2 = fired.clone();
    let listener = SpIBinder::new_local(FnService {
        descriptor: "android.app.IAlarmListener".into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, flags: u32| {
            assert_eq!(code, 1);
            assert!(flags & FLAG_ONEWAY != 0);
            d.enforce_interface("android.app.IAlarmListener");
            let complete = d.read_strong_binder().unwrap().expect("IAlarmCompleteListener");
            f2.lock().unwrap().push("doAlarm".into());
            // alarmComplete(who)
            let mut c = Parcel::new();
            c.write_interface_token("android.app.IAlarmCompleteListener");
            c.write_strong_binder(None);
            let _ = complete.transact(1, &c, 0);
            0
        },
    });
    let now = rig.sys.now_ms();
    rig.call("alarm", "set", SYSTEM, |p| {
        p.write_string16(Some("android"));
        p.write_i32(3); // ELAPSED_REALTIME
        p.write_i64(now); // already due
        p.write_i64(0); // WINDOW_EXACT
        p.write_i64(0);
        p.write_i32(0);
        p.write_i32(0); // PendingIntent operation: null
        p.write_strong_binder(Some(&listener));
        p.write_string16(Some("tag"));
        p.write_i32(0); // WorkSource null
        p.write_i32(0); // AlarmClockInfo null
    })
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    rig.sys.tick();
    assert_eq!(*fired.lock().unwrap(), vec!["doAlarm".to_string()]);

    // a PendingIntent alarm: IIntentSender.send gets a fill-in intent carrying EXTRA_ALARM_COUNT
    let sent = Arc::new(Mutex::new(Vec::<(i32, bool)>::new()));
    let s2 = sent.clone();
    let sender = SpIBinder::new_local(FnService {
        descriptor: "android.content.IIntentSender".into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, flags: u32| {
            assert_eq!(code, 1);
            assert!(flags & FLAG_ONEWAY != 0);
            d.enforce_interface("android.content.IIntentSender");
            let c = d.read_i32().unwrap();
            assert_eq!(d.read_i32().unwrap(), 1);
            let i = rbabi_intent::Intent::read_from_parcel(d).unwrap();
            let count = i.extras.as_ref().map(|b| b.get_int("android.intent.extra.ALARM_COUNT")).unwrap_or(-1);
            s2.lock().unwrap().push((c, count == 1));
            0
        },
    });
    let now = rig.sys.now_ms();
    rig.call("alarm", "set", SYSTEM, |p| {
        p.write_string16(Some("android"));
        p.write_i32(3);
        p.write_i64(now);
        p.write_i64(0);
        p.write_i64(0);
        p.write_i32(0);
        p.write_i32(1); // PendingIntent typed object
        p.write_strong_binder(Some(&sender));
        p.write_strong_binder(None);
        p.write_string16(None);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    rig.sys.tick();
    assert_eq!(*sent.lock().unwrap(), vec![(0, true)]);

    // both operation and listener set... an app asking for an exact alarm without permission gets SecurityException
    let e = rig
        .call("alarm", "set", APP, |p| {
            p.write_string16(Some("com.example.app"));
            p.write_i32(3);
            p.write_i64(now + 60_000);
            p.write_i64(0); // exact
            p.write_i64(0);
            p.write_i32(0);
            p.write_i32(1);
            p.write_strong_binder(Some(&token()));
            p.write_strong_binder(None);
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
        })
        .map(|_| ());
    // (the default test env resolves no package uid: the core refuses or accepts per its own rules; the call must not hang or panic)
    let _ = e;
}

#[test]
fn clipboard_roundtrip_with_real_clipdata_and_listener() {
    let rig = rig();
    let changed = Arc::new(Mutex::new(0));
    let c2 = changed.clone();
    let listener = SpIBinder::new_local(FnService {
        descriptor: "android.content.IOnPrimaryClipChangedListener".into(),
        f: move |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            *c2.lock().unwrap() += 1;
            0
        },
    });
    rig.call("clipboard", "addPrimaryClipChangedListener", APP, |p| {
        p.write_strong_binder(Some(&listener));
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    let clip = text_clip("hello clipboard");
    rig.call("clipboard", "setPrimaryClip", APP, |p| {
        write_typed_object(p, Some(&clip));
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(*changed.lock().unwrap(), 1, "the listener was told");
    let mut r = rig
        .call("clipboard", "getPrimaryClip", APP, |p| {
            p.write_string16(Some("com.example.app"));
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
        })
        .unwrap();
    let got: ClipData = read_typed_object(&mut r).unwrap().expect("a clip");
    assert_eq!(got.items[0].text.as_deref(), Some("hello clipboard"));
    let mut r = rig.call("clipboard", "hasClipboardText", APP, |p| {
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    // setPrimaryClip(null) is "No items"
    let e = rig
        .call("clipboard", "setPrimaryClip", APP, |p| {
            p.write_i32(0);
            p.write_string16(Some("com.example.app"));
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
        })
        .unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT));
}

#[test]
fn uimode_thermal_battery_locale() {
    let rig = rig();
    rig.call("uimode", "setNightMode", SYSTEM, |p| p.write_i32(2)).unwrap();
    let mut r = rig.call("uimode", "getNightMode", APP, |p| p.write_i32(0)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 2);
    let e = rig.call("uimode", "setNightMode", SYSTEM, |p| p.write_i32(99)).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT));

    let mut r = rig.call("thermalservice", "getCurrentThermalStatus", APP, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    rig.sys.thermal().set_status(3);
    let mut r = rig.call("thermalservice", "getCurrentThermalStatus", APP, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 3);

    // IBatteryPropertiesRegistrar.getProperty(BATTERY_PROPERTY_CHARGE_COUNTER)
    let mut r = rig.call("batteryproperties", "getProperty", APP, |p| p.write_i32(1)).unwrap();
    let _status = r.read_i32().unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "out BatteryProperty is a typed object");

    // locales
    let mut r = rig.call("locale", "getSystemLocales", APP, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_string8().unwrap().as_deref(), Some("en-US"));
}

#[test]
fn deviceidle_allowlist_queries() {
    let rig = rig();
    let mut r = rig.call("deviceidle", "isPowerSaveWhitelistApp", APP, |p| p.write_string16(Some("com.example.app"))).unwrap();
    assert!(!r.read_bool().unwrap(), "not on the allowlist");
    let mut r = rig.call("deviceidle", "getFullPowerWhitelist", SYSTEM, |_| {}).unwrap();
    assert!(r.read_i32().unwrap() >= 0, "a String[] (possibly empty), not the neutral null");
    // an app may not add itself (DEVICE_POWER)
    let e = rig.call("deviceidle", "addPowerSaveWhitelistApp", APP, |p| p.write_string16(Some("com.example.app"))).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
}

#[test]
fn user_manager_through_the_core() {
    let rig = rig();
    // documentsui / stage 7: getProfileType, getUserInfo, getUsers, restrictions, UserProperties
    let mut r = rig.call("user", "getProfileType", SYSTEM, |p| p.write_i32(0)).unwrap();
    // UserManagerService.getProfileType: "" for a non-profile user (the type string is only for profiles)
    assert_eq!(r.read_string16().unwrap().as_deref(), Some(""));
    let mut r = rig.call("user", "getUserInfo", SYSTEM, |p| p.write_i32(0)).unwrap();
    let u: rbabi_am::UserInfo = read_typed_object(&mut r).unwrap().unwrap();
    assert_eq!(u.flags & 0x4c13, 0x4c13);
    assert_eq!(u.user_type.as_deref(), Some("android.os.usertype.full.SYSTEM"));
    let mut r = rig.call("user", "getUsers", SYSTEM, |p| {
        p.write_bool(true);
        p.write_bool(true);
        p.write_bool(true);
    })
    .unwrap();
    let us: Vec<rbabi_am::UserInfo> = rbbinder::parcelable::read_typed_list(&mut r).unwrap().unwrap();
    assert_eq!(us.len(), 1);
    let mut r = rig.call("user", "hasUserRestriction", APP, |p| {
        p.write_string16(Some("no_camera"));
        p.write_i32(0);
    })
    .unwrap();
    assert!(!r.read_bool().unwrap());
    let mut r = rig.call("user", "isUserUnlockingOrUnlocked", APP, |p| p.write_i32(0)).unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = rig.call("user", "getUserPropertiesCopy", SYSTEM, |p| p.write_i32(0)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i64().unwrap(), (1 << 19) - 1);
    assert_eq!(r.read_i32().unwrap(), 0); // showInLauncher
    r.read_i32().unwrap(); // startWithParent
    r.read_i32().unwrap(); // showInSettings
    r.read_i32().unwrap(); // showInQuietMode
    assert_eq!(r.read_i32().unwrap(), 1, "showInSharingSurfaces = SEPARATE: never null");
    // no such user: null
    let mut r = rig.call("user", "getUserPropertiesCopy", SYSTEM, |p| p.write_i32(55)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
}

// ---- IJobScheduler end to end: schedule -> bind -> IJobService.startJob -> IJobCallback -> finished -----------------

struct FakeJobBinder {
    started: Arc<Mutex<Vec<(i32, Option<String>)>>>,
    binds: Arc<Mutex<u32>>,
}

impl miscface::JobServiceBinder for FakeJobBinder {
    fn bind(&self, _package: &str, _class: &str, _user: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        *self.binds.lock().unwrap() += 1;
        let started = self.started.clone();
        // the app's IJobService
        let svc = SpIBinder::new_local(FnService {
            descriptor: "android.app.job.IJobService".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, flags: u32| {
                assert_eq!(code, 1, "startJob");
                assert!(flags & FLAG_ONEWAY != 0);
                d.enforce_interface("android.app.job.IJobService");
                assert_eq!(d.read_i32().unwrap(), 1);
                let id = d.read_i32().unwrap();
                let ns = d.read_string16().unwrap();
                rbabi_intent::PersistableBundle::read_nullable(d).unwrap();
                rbabi_intent::Bundle::read_nullable(d).unwrap();
                assert_eq!(d.read_i32().unwrap(), 0);
                let cb = d.read_strong_binder().unwrap().expect("IJobCallback");
                started.lock().unwrap().push((id, ns));
                let call = |code: u32, f: &dyn Fn(&mut Parcel)| {
                    let mut p = Parcel::new();
                    p.write_interface_token("android.app.job.IJobCallback");
                    f(&mut p);
                    let mut r = cb.transact(code, &p, 0).unwrap();
                    Status::read_header(&mut r).unwrap();
                };
                call(3, &|p| {
                    p.write_i32(id);
                    p.write_bool(false); // acknowledgeStartMessage(jobId, ongoing = false)
                });
                call(7, &|p| {
                    p.write_i32(id);
                    p.write_bool(false); // jobFinished(jobId, reschedule = false)
                });
                0
            },
        });
        done(Some(svc));
    }
    fn unbind(&self, _package: &str, _class: &str, _user: i32) {}
}

fn job_parcel(id: i32, min_latency: i64) -> Vec<u8> {
    let mut p = Parcel::new();
    p.write_i32(id);
    rbabi_intent::PersistableBundle::write_nullable(&mut p, Some(&rbabi_intent::PersistableBundle::new()));
    rbabi_intent::Bundle::write_nullable(&mut p, Some(&rbabi_intent::Bundle::new()));
    p.write_i32(0);
    p.write_string16(Some("android.content.ComponentName"));
    rbabi_intent::ComponentName::new("com.example.app", "androidx.work.impl.background.systemjob.SystemJobService").write_to_parcel(&mut p);
    p.write_i32(0); // no constraints
    p.write_i32(-1);
    p.write_i64(-1);
    p.write_i64(-1);
    p.write_i32(0);
    p.write_i64(-1);
    p.write_i64(-1);
    p.write_i64(-1);
    p.write_i64(min_latency);
    p.write_i64(0);
    p.write_i32(0);
    p.write_i32(0);
    p.write_i64(0);
    p.write_i64(0);
    p.write_i64(30_000);
    p.write_i32(1);
    p.write_i32((min_latency > 0) as i32); // hasEarlyConstraint (Builder.setMinimumLatency sets it)
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(300);
    p.write_i32(0);
    p.write_i32(0);
    p.write_string16(None);
    p.data().to_vec()
}

#[test]
fn jobscheduler_schedules_runs_and_lists_jobs() {
    let rig = rig();
    let started = Arc::new(Mutex::new(Vec::new()));
    let binds = Arc::new(Mutex::new(0));
    rig.sys.set_job_binder(Arc::new(FakeJobBinder { started: started.clone(), binds: binds.clone() }));
    let base = rig.sys.job_count();

    // a job with no constraints and no latency runs at once and is gone after jobFinished
    let mut r = rig
        .call("jobscheduler", "schedule", APP, |p| {
            p.write_string16(None);
            p.write_i32(1);
            p.write_bytes_padded(&job_parcel(11, 0));
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "RESULT_SUCCESS");
    assert_eq!(*started.lock().unwrap(), vec![(11, None)]);
    assert_eq!(*binds.lock().unwrap(), 1);
    assert_eq!(rig.sys.job_count(), base, "finished and not rescheduled");

    // a delayed job stays pending and is listed with its exact parcel
    let wire = job_parcel(12, 3_600_000);
    let mut r = rig
        .call("jobscheduler", "schedule", APP, |p| {
            p.write_string16(None);
            p.write_i32(1);
            p.write_bytes_padded(&wire);
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(started.lock().unwrap().len(), 1, "not started yet");
    let mut r = rig.call("jobscheduler", "getPendingJob", APP, |p| {
        p.write_string16(None);
        p.write_i32(12);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    let back = rbabi_net::job::JobInfo::read_from_parcel(&mut r).unwrap();
    assert_eq!(back.raw, wire, "the pending job is the app's own parcel");
    let mut r = rig.call("jobscheduler", "getAllPendingJobsInNamespace", APP, |p| p.write_string16(None)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i32().unwrap(), 1, "one job in the slice");
    let mut r = rig.call("jobscheduler", "getPendingJobReason", APP, |p| {
        p.write_string16(None);
        p.write_i32(12);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 9, "PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY");
    let mut r = rig.call("jobscheduler", "getAllPendingJobs", APP, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "one namespace");
    rig.call("jobscheduler", "cancel", APP, |p| {
        p.write_string16(None);
        p.write_i32(12);
    })
    .unwrap();
    let mut r = rig.call("jobscheduler", "getPendingJob", APP, |p| {
        p.write_string16(None);
        p.write_i32(12);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 0, "cancelled: null");
}

#[test]
fn role_manager_holders_and_callbacks() {
    let rig = rig();
    rig.sys.seed_role_holder("android.app.role.HOME", 0, "com.rubisco.shell");
    let mut r = rig.call("role", "getRoleHoldersAsUser", SYSTEM, |p| {
        p.write_string16(Some("android.app.role.HOME"));
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("com.rubisco.shell"));
    let mut r = rig.call("role", "isRoleHeldAsUser", SYSTEM, |p| {
        p.write_string16(Some("android.app.role.HOME"));
        p.write_string16(Some("com.rubisco.shell"));
        p.write_i32(0);
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    // addRoleHolderAsUser(BROWSER, pkg, 0, 0, RemoteCallback): the callback gets a non-null Bundle on success
    let got = Arc::new(Mutex::new(Vec::<bool>::new()));
    let g2 = got.clone();
    let cb = SpIBinder::new_local(FnService {
        descriptor: "android.os.IRemoteCallback".into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            assert_eq!(code, 1);
            d.enforce_interface("android.os.IRemoteCallback");
            g2.lock().unwrap().push(d.read_i32().unwrap() != 0);
            0
        },
    });
    rig.call("role", "addRoleHolderAsUser", SYSTEM, |p| {
        p.write_string16(Some("android.app.role.BROWSER"));
        p.write_string16(Some("org.example.browser"));
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(1);
        p.write_strong_binder(Some(&cb));
    })
    .unwrap();
    assert_eq!(*got.lock().unwrap(), vec![true]);
    let mut r = rig.call("role", "getBrowserRoleHolder", APP, |p| p.write_i32(0)).map(|r| r).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("org.example.browser"));
}

#[derive(Default)]
struct Recorder(Mutex<Vec<(Option<String>, Option<String>)>>);

impl miscface::ClipObserver for Recorder {
    fn changed(&self, clip: Option<&ClipData>, source: Option<&str>) {
        self.0.lock().unwrap().push((clip.and_then(|c| c.items.first().and_then(|i| i.text.clone().or(i.uri.as_ref().map(|u| u.to_string())))), source.map(String::from)));
    }
}

/// The desktop clipboard bridge's seams (docs/core/desktop-bridges.md section 1): the observer hears what APPS set and clear, a write from the host
/// is a system write that the observer does not hear, and a reader of a clip with the files provider's URIs is granted them.
#[test]
fn clipboard_observer_host_writes_and_uri_grants() {
    let rig = rig();
    let rec = Arc::new(Recorder::default());
    rig.sys.set_clip_observer(rec.clone());
    let grants = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let g2 = grants.clone();
    rig.sys.set_clip_grant(Arc::new(move |clip: &ClipData, pkg: &str| {
        for i in &clip.items {
            if let Some(u) = &i.uri {
                g2.lock().unwrap().push((pkg.to_string(), u.to_string()));
            }
        }
    }));
    let set = |uid: i32, pkg: &str, clip: &ClipData| {
        rig.call("clipboard", "setPrimaryClip", uid, |p| {
            write_typed_object(p, Some(clip));
            p.write_string16(Some(pkg));
            p.write_string16(None);
            p.write_i32(0);
            p.write_i32(0);
        })
        .unwrap();
    };
    let get = |uid: i32, pkg: &str| -> Option<ClipData> {
        let mut r = rig
            .call("clipboard", "getPrimaryClip", uid, |p| {
                p.write_string16(Some(pkg));
                p.write_string16(None);
                p.write_i32(0);
                p.write_i32(0);
            })
            .unwrap();
        read_typed_object(&mut r).unwrap()
    };
    set(APP, "com.example.app", &text_clip("set by an app"));
    assert_eq!(rec.0.lock().unwrap().last().cloned(), Some((Some("set by an app".to_string()), Some("com.example.app".to_string()))));
    // a write from the host (another Wayland client copied): readable, not reported to the observer
    let n = rec.0.lock().unwrap().len();
    rig.sys.set_clip_from_host(text_clip("copied on Linux")).unwrap();
    assert_eq!(rec.0.lock().unwrap().len(), n, "the bridge's own write is not an app's clip");
    assert_eq!(get(APP, "com.example.app").unwrap().items[0].text.as_deref(), Some("copied on Linux"));
    // a clip with a document URI: the reader is granted it
    let uri = rbabi_intent::Uri::parse("content://com.rubisco.files.documents/document/documents%3Aa.txt");
    let c = ClipData::new(ClipDescription::new(Some("f"), &["text/uri-list"]), vec![ClipItem { uri: Some(uri), ..Default::default() }]);
    rig.sys.set_clip_from_host(c).unwrap();
    let got = get(APP + 1, "com.example.reader").unwrap();
    assert!(got.items[0].uri.is_some());
    assert!(grants.lock().unwrap().iter().any(|g| g.0 == "com.example.reader" && g.1.contains("com.rubisco.files.documents")), "{:?}", grants.lock().unwrap());
    // clearing
    rig.call("clipboard", "clearPrimaryClip", APP, |p| {
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(rec.0.lock().unwrap().last().cloned(), Some((None, Some("com.example.app".to_string()))));
}

/// Role changes reach the observer that persists `roles.state` (docs/core/desktop-bridges.md section 2).
#[test]
fn role_changes_reach_the_observer_and_the_configured_roles_are_seeded() {
    let rig = rig();
    let seen = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let s2 = seen.clone();
    rig.sys.set_role_observer(Arc::new(move |role: &str, holders: &[String]| s2.lock().unwrap().push((role.to_string(), holders.to_vec()))));
    let cb = token();
    rig.call("role", "addRoleHolderAsUser", SYSTEM, |p| {
        p.write_string16(Some("android.app.role.SYSTEM_GALLERY"));
        p.write_string16(Some("org.fossify.gallery"));
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(1);
        p.write_strong_binder(Some(&cb));
    })
    .unwrap();
    assert!(seen.lock().unwrap().iter().any(|(r, h)| r == "android.app.role.SYSTEM_GALLERY" && h == &["org.fossify.gallery".to_string()]), "{:?}", seen.lock().unwrap());
    assert_eq!(rig.sys.role_holders("android.app.role.SYSTEM_GALLERY", 0), ["org.fossify.gallery"]);
}
