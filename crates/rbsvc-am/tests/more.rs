//! More in-process flows: foreground services, sticky broadcasts, observers, crashes, external providers.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use rbabi_am as am;
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter, Value};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::*;
use rbbinder::{Parcel, Status};
use rbifaces::r#gen::android::app::i_activity_manager::IActivityManager;
use rbsvc_am::fakes::*;
use rbsvc_am::*;
use std::result::Result;

fn started_service(h: &Harness, package: &str, uid: i32, pid: i32, fgs_type: i32) -> Arc<FakeApp> {
    let a = h.install_app(package, uid);
    let mut svc = h.fakes.packages.add_service(&a, &format!("{package}.Svc"));
    svc.foreground_service_type = fgs_type;
    h.fakes.packages.services.lock().unwrap().clear();
    h.fakes.packages.services.lock().unwrap().push(svc);
    h.fakes.perms.background_exempt.lock().unwrap().push(uid);
    let app = FakeApp::new(pid, uid);
    h.raw(100, 2000, am::calls::code::START_SERVICE, false, |d| {
        d.write_strong_binder(None);
        write_typed_object(d, Some(&intent_for(package, &format!("{package}.Svc"))));
        d.write_string16(None);
        d.write_bool(true); // startForegroundService
        d.write_str16("com.shell");
        d.write_string16(None);
        d.write_i32(0);
    })
    .expect("startForegroundService");
    let seq = h.fakes.starter.started.lock().unwrap().last().unwrap().start_seq;
    h.attach(&app, seq);
    h.finish_attach(&app, seq);
    app
}

#[test]
fn set_service_foreground_posts_the_notification_blob_and_stop_foreground_cancels_it() {
    let h = Harness::new();
    // FOREGROUND_SERVICE_TYPE_SPECIAL_USE (1 << 30) declared in the manifest
    let app = started_service(&h, "com.f", 10010, 4000, 1 << 30);
    let tok = app.token("service");
    h.as_caller(4000, 10010, || h.proxy().service_done_executing(&tok, 1, 1, 1)).unwrap();
    let blob = [0xAAu8; 16];
    let set = |id: i32, with_notification: bool, flags: i32, ty: i32| {
        h.raw(4000, 10010, am::calls::code::SET_SERVICE_FOREGROUND, false, |d| {
            write_typed_object(d, Some(&ComponentName::new("com.f", "com.f.Svc")));
            d.write_strong_binder(Some(&tok));
            d.write_i32(id);
            if with_notification {
                d.write_i32(1);
                for chunk in blob.chunks(4) {
                    d.write_i32(i32::from_le_bytes(chunk.try_into().unwrap()));
                }
            } else {
                d.write_i32(0);
            }
            d.write_i32(flags);
            d.write_i32(ty);
        })
    };
    set(7, true, 0, 1 << 30).expect("startForeground");
    let ev = h.events.v.lock().unwrap().clone();
    assert!(ev.iter().any(|e| e == "fgs-notif post=true com.f id=7 blob=16"), "{ev:?}");
    // stopForeground(STOP_FOREGROUND_REMOVE = 1)
    set(0, false, 1, 0).expect("stopForeground");
    let ev = h.events.v.lock().unwrap().clone();
    assert!(ev.iter().any(|e| e.starts_with("fgs-notif post=false com.f id=7")), "{ev:?}");
}

#[test]
fn start_foreground_without_a_type_is_a_missing_type_exception() {
    let h = Harness::new();
    let app = started_service(&h, "com.f", 10010, 4000, 0);
    let tok = app.token("service");
    h.as_caller(4000, 10010, || h.proxy().service_done_executing(&tok, 1, 1, 1)).unwrap();
    let r = h.raw(4000, 10010, am::calls::code::SET_SERVICE_FOREGROUND, false, |d| {
        write_typed_object(d, Some(&ComponentName::new("com.f", "com.f.Svc")));
        d.write_strong_binder(Some(&tok));
        d.write_i32(7);
        d.write_i32(1);
        d.write_i32(0);
        d.write_i32(0);
        d.write_i32(0);
        d.write_i32(0);
    });
    let e = r.err().expect("exception");
    assert_eq!(e.exception_code(), Some(EX_PARCELABLE), "{e}");
}

#[test]
fn parcelable_exception_payload_names_the_class() {
    // run the denied FGS start again and read the payload back like Parcel.readException does
    let h = Harness::with(Fakes { perms: Arc::new(FakePerms::default()), ..Fakes::new() });
    let a = h.install_app("com.a", 10001);
    h.fakes.packages.add_service(&a, "com.a.Svc");
    h.install_app("com.b", 10002);
    let caller = FakeApp::new(4000, 10002);
    let seq = h.launch("com.b", &caller);
    h.finish_attach(&caller, seq);
    let mut d = Parcel::new();
    d.write_interface_token(am::ACTIVITY_MANAGER_DESCRIPTOR);
    d.write_strong_binder(Some(&caller.binder()));
    write_typed_object(&mut d, Some(&intent_for("com.a", "com.a.Svc")));
    d.write_string16(None);
    d.write_bool(true);
    d.write_str16("com.b");
    d.write_string16(None);
    d.write_i32(0);
    let b = h.binder.clone();
    let mut r = h.as_caller(4000, 10002, || b.transact(am::calls::code::START_SERVICE, &d, 0)).unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_PARCELABLE));
    let (class, msg) = am::read_parcelable_exception_payload(&mut r).unwrap();
    assert_eq!(class, am::FGS_START_NOT_ALLOWED);
    assert!(!msg.is_empty());
}

#[test]
fn sticky_broadcast_is_returned_to_a_later_registrant_and_removed_by_unbroadcast() {
    let h = Harness::new();
    h.install_app("com.s", 10005);
    h.install_app("com.r", 10006);
    let sender = FakeApp::new(4000, 10005);
    let receiver = FakeApp::new(4001, 10006);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    let r = h.launch("com.r", &receiver);
    h.finish_attach(&receiver, r);
    // sendStickyBroadcast needs BROADCAST_STICKY (allow_all)
    let mut i = Intent::with_action("com.test.STICKY");
    i.extras_mut().put("level", Value::Int(42));
    h.raw(4000, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| {
        d.write_strong_binder(Some(&sender.binder()));
        d.write_string16(None);
        write_typed_object(d, Some(&i));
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
        d.write_bool(true); // sticky
        d.write_i32(0);
    })
    .expect("sendStickyBroadcast");
    let f = IntentFilter::with_action("com.test.STICKY");
    let (rcv, _) = fake_receiver();
    let mut reply = h
        .raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| write_register(d, &receiver.binder(), "com.r", Some(&rcv), &f, 2))
        .unwrap();
    let sticky: Intent = read_typed_object(&mut reply).unwrap().expect("the sticky intent comes back from registerReceiver");
    assert_eq!(sticky.action.as_deref(), Some("com.test.STICKY"));
    assert_eq!(sticky.extras.as_ref().unwrap().get_int("level"), 42, "extras survive via the intent store");
    // receiver == null is the BroadcastStickyCache read: nothing is registered, the sticky is returned
    let mut reply = h
        .raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| write_register(d, &receiver.binder(), "com.r", None, &f, 2))
        .unwrap();
    assert!(read_typed_object::<Intent>(&mut reply).unwrap().is_some());
    // removeStickyBroadcast
    h.as_caller(4000, 10005, || h.proxy().unbroadcast_intent(&sender.binder(), &Intent::with_action("com.test.STICKY"), 0)).unwrap();
    let mut reply = h
        .raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| write_register(d, &receiver.binder(), "com.r", None, &f, 2))
        .unwrap();
    assert!(read_typed_object::<Intent>(&mut reply).unwrap().is_none());
}

#[test]
fn broadcast_options_temporary_allowlist_reaches_the_core() {
    let h = Harness::new();
    h.install_app("com.s", 10005);
    let sender = FakeApp::new(4000, 10005);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    // a manifest receiver in an app that is not running, delivered with BroadcastOptions.setTemporaryAppAllowlist
    let m = h.install_app("com.m", 10007);
    h.fakes.packages.add_receiver(&m, "com.m.Rcv", vec![IntentFilter::with_action("com.test.ALLOW")]);
    let opts = am::BroadcastOptionsBundle {
        temporary_allowlist: Some(am::bcastopts::TemporaryAllowlist { duration_ms: 10_000, ty: 0, reason_code: 0, reason: Some("test".into()) }),
        ..Default::default()
    }
    .to_bundle();
    let mut i = Intent::with_action("com.test.ALLOW");
    i.set_package(Some("com.m"));
    h.raw(4000, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| {
        d.write_strong_binder(Some(&sender.binder()));
        d.write_string16(None);
        write_typed_object(d, Some(&i));
        d.write_string16(None);
        d.write_strong_binder(None);
        d.write_i32(-1);
        d.write_string16(None);
        d.write_i32(0);
        d.write_string_array(None);
        d.write_string_array(None);
        d.write_string_array(None);
        d.write_i32(-1);
        write_typed_object(d, Some(&opts));
        d.write_bool(false);
        d.write_bool(false);
        d.write_i32(0);
    })
    .unwrap();
    h.fakes.clock.advance(1000);
    h.am.tick();
    assert!(h.fakes.starter.started.lock().unwrap().iter().any(|r| r.process_name == "com.m"), "receiver process started");
    // the allowlist is armed: a timer is pending (expiry after 10 s)
    assert!(h.fakes.scheduler.armed.lock().unwrap().is_some());
}

#[test]
fn process_observer_hears_start_and_death_and_crash_kills_the_process() {
    use rbifaces::r#gen::android::app::i_process_observer::{IProcessObserver, ProcessObserverStub};
    struct Obs(Arc<Mutex<Vec<String>>>);
    impl IProcessObserver for Obs {
        fn on_process_started(&self, pid: i32, uid: i32, _pu: i32, pkg: &str, name: &str) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("started {pid} {uid} {pkg} {name}"));
            Ok(())
        }
        fn on_process_died(&self, pid: i32, uid: i32) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("died {pid} {uid}"));
            Ok(())
        }
    }
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let h = Harness::new();
    h.install_app("com.a", 10001);
    let obs = ProcessObserverStub::new(Obs(log.clone())).into_binder();
    h.as_caller(1, 1000, || h.proxy().register_process_observer(&obs)).unwrap();
    let app = FakeApp::new(4000, 10001);
    let seq = h.launch("com.a", &app);
    h.finish_attach(&app, seq);
    assert_eq!(log.lock().unwrap()[0], "started 4000 10001 com.a com.a");

    // handleApplicationCrash(app, ParcelableCrashInfo): the crash is accounted and the process is killed
    let crash = am::CrashInfo {
        exception_class_name: Some("java.lang.IllegalStateException".into()),
        exception_message: Some("boom".into()),
        stack_trace: Some("at x".into()),
        ..Default::default()
    };
    h.raw(4000, 10001, am::calls::code::HANDLE_APPLICATION_CRASH, false, |d| {
        d.write_strong_binder(Some(&app.binder()));
        write_typed_object(d, Some(&crash));
    })
    .expect("handleApplicationCrash");
    assert!(h.fakes.kernel.killed.lock().unwrap().contains(&4000));
    assert!(log.lock().unwrap().iter().any(|e| e == "died 4000 10001"), "{:?}", log.lock().unwrap());
}

#[test]
fn ref_content_provider_follows_the_skip_ref_flag_and_external_clients_need_the_permission() {
    let h = Harness::new();
    let p = h.install_app("com.p", 10003);
    h.fakes.packages.add_provider(&p, "com.p.Provider", "com.p.auth");
    h.install_app("com.c", 10004);
    let client = FakeApp::new(4000, 10004);
    let provider_app = FakeApp::new(4001, 10003);
    let cseq = h.launch("com.c", &client);
    h.finish_attach(&client, cseq);
    // start the provider process through an external request (the shell reading `content://com.p.auth`)
    let token = dummy();
    let mut r = h
        .raw(100, 2000, am::calls::code::GET_CONTENT_PROVIDER_EXTERNAL, false, |d| {
            d.write_str16("com.p.auth");
            d.write_i32(0);
            d.write_strong_binder(Some(&token));
            d.write_string16(Some("tag"));
        })
        .expect("getContentProviderExternal");
    let holder: am::ContentProviderHolder = read_typed_object(&mut r).unwrap().expect("holder");
    assert!(holder.connection.is_none(), "external clients have no ref-count connection");
    let seq = h.fakes.starter.started.lock().unwrap().last().unwrap().start_seq;
    h.attach(&provider_app, seq);
    h.finish_attach(&provider_app, seq);
    // a normal client's stable ref: the connection token is a ContentProviderConnection
    let mut r = h
        .raw(4001, 10004, am::calls::code::GET_CONTENT_PROVIDER, false, |d| {
            d.write_strong_binder(Some(&client.binder()));
            d.write_str16("com.c");
            d.write_str16("com.p.auth");
            d.write_i32(0);
            d.write_bool(true);
        })
        .unwrap();
    let hold: am::ContentProviderHolder = read_typed_object(&mut r).unwrap().unwrap();
    let conn = hold.connection.clone().unwrap();
    // android.app.skip_ref_content_provider is ON: refContentProvider(0 stable, 0 unstable) with no unstable refs is false
    assert!(!h.as_caller(4000, 10004, || h.proxy().ref_content_provider(&conn, 1, 0)).unwrap());
    // ... and the first unstable ref is counted
    assert!(h.as_caller(4000, 10004, || h.proxy().ref_content_provider(&conn, 0, 1)).unwrap());
    // removeContentProviderExternal
    h.as_caller(100, 2000, || h.proxy().remove_content_provider_external_as_user("com.p.auth", &token, 0)).unwrap();

    // without ACCESS_CONTENT_PROVIDERS_EXTERNALLY the external call is refused
    let h2 = Harness::with(Fakes { perms: Arc::new(FakePerms::default()), ..Fakes::new() });
    let e = h2
        .raw(5, 10020, am::calls::code::GET_CONTENT_PROVIDER_EXTERNAL, false, |d| {
            d.write_str16("x");
            d.write_i32(0);
            d.write_strong_binder(Some(&token));
            d.write_string16(None);
        })
        .unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
}

#[test]
fn running_services_and_user_queries() {
    let h = Harness::new();
    let app = started_service(&h, "com.f", 10010, 4000, 0);
    let _ = app;
    let mut r = h.raw(4000, 10010, am::calls::code::GET_SERVICES, false, |d| {
        d.write_i32(10);
        d.write_i32(0);
    })
    .unwrap();
    let list = rbbinder::parcelable::read_typed_list::<am::RunningServiceInfo>(&mut r).unwrap().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].service.as_ref().unwrap().class_name(), "com.f.Svc");
    assert!(list[0].started && list[0].pid == 4000);
    // getCurrentUser: user 0
    let mut r = h.raw(1, 1000, am::calls::code::GET_CURRENT_USER, false, |_| {}).unwrap();
    let u: am::UserInfo = read_typed_object(&mut r).unwrap().unwrap();
    assert_eq!(u.id, 0);
    assert_eq!(h.as_caller(1, 1000, || h.proxy().get_current_user_id()).unwrap(), 0);
    assert_eq!(h.as_caller(1, 1000, || h.proxy().get_running_user_ids()).unwrap(), vec![0]);
    let _ = Bundle::new();
}

/// docs/SYSTEM.md F53: at most `max` processes are starting; an attach (bindApplication) frees the slot of the next waiting request, and a
/// failed fork too; broadcast-receiver starts keep one slot free for user-visible ones.
#[test]
fn bounded_start_queue_forks_a_few_at_a_time() {
    use rbproc::*;
    let fakes = Fakes::new();
    let opts = AmOptions { starts: rbsvc_am::startq::StartQueueConfig { max: 2, lazy_max: 1, queue_timeout_ms: 120_000, slot_timeout_ms: 30_000 }, ..AmOptions::default() };
    let am = ActivityManager::new(fakes.host(), opts);
    let events = Arc::new(EventLog::default());
    am.add_sink(events.clone());
    let binder = am.binder();
    let h = Harness { fakes, am, binder, events };
    let dir = h.am.process_directory();
    for i in 0..5 {
        let pkg = format!("com.q{i}");
        let ai = h.install_app(&pkg, 10100 + i);
        let core_app = h.am.core.stores().put_app(&ai);
        let kind = if i == 4 { HostingType::Activity } else { HostingType::BroadcastReceiver };
        dir.start_process(StartRequest::new(&core_app, HostingRecord::new(kind, &pkg)));
    }
    let names = |h: &Harness| -> Vec<String> { h.fakes.starter.started.lock().unwrap().iter().map(|r| r.process_name.clone()).collect() };
    // requests: broadcast q0 q1 q2 q3, then the activity q4; 2 slots, at most 1 for broadcasts: q0 and (queue jumper) q4
    assert_eq!(names(&h), vec!["com.q0".to_string(), "com.q4".to_string()]);
    // q0 attaches: its slot goes to the next broadcast
    let seq0 = h.fakes.starter.started.lock().unwrap()[0].start_seq;
    h.attach(&FakeApp::new(4000, 10100), seq0);
    assert_eq!(names(&h), vec!["com.q0", "com.q4", "com.q1"]);
    // a failed fork frees its slot as well: q1 attaches, q2 and q3 fork into a failing zygote one after the other (the failure of q2 gave the
    // slot to q3), nothing is recorded and both are reported as failed starts
    *h.fakes.starter.fail.lock().unwrap() = Some("zygote says no".into());
    let seq1 = h.fakes.starter.started.lock().unwrap()[2].start_seq;
    h.attach(&FakeApp::new(4002, 10101), seq1);
    assert_eq!(names(&h).len(), 3);
    let ev = h.events.v.lock().unwrap().clone();
    assert!(ev.iter().any(|e| e.starts_with("start-failed com.q2")), "{ev:?}");
    assert!(ev.iter().any(|e| e.starts_with("start-failed com.q3")), "{ev:?}");
}

#[test]
fn start_instrumentation_binds_the_app_with_the_test_name_arguments_and_watcher_and_finish_notifies_the_watcher() {
    let h = Harness::new();
    h.install_app("com.t", 10020);
    h.fakes.packages.instrumentations.lock().unwrap().push(InstrumentationRec {
        package: "com.t".into(),
        class: "androidx.test.runner.AndroidJUnitRunner".into(),
        target_package: "com.t".into(),
        target_processes: None,
        handle_profiling: false,
        functional_test: false,
    });
    let events: Arc<Mutex<Vec<(u32, i32, Option<String>)>>> = Arc::default();
    let ev = events.clone();
    let watcher = rbbinder::SpIBinder::new_local(rbbinder::FnService { descriptor: "android.app.IInstrumentationWatcher".into(), f: move |code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32| {
        assert!(data.enforce_interface("android.app.IInstrumentationWatcher"));
        let name: ComponentName = read_typed_object(data).unwrap().unwrap();
        let rc = data.read_i32().unwrap();
        ev.lock().unwrap().push((code, rc, Some(name.class_name().to_string())));
        0
    } });
    let class = ComponentName::new("com.t", "androidx.test.runner.AndroidJUnitRunner");
    let mut args = Bundle::new();
    args.put_string("class", "com.t.FooTest");
    let r = h
        .raw(100, 2000, 51, false, |d| {
            write_typed_object(d, Some(&class));
            d.write_str16("");
            d.write_i32(1);
            write_typed_object(d, Some(&args));
            d.write_strong_binder(Some(&watcher));
            d.write_strong_binder(None);
            d.write_i32(0);
            d.write_str16("");
        })
        .expect("startInstrumentation");
    let mut r = r;
    assert!(r.read_bool().unwrap(), "startInstrumentation returns true");
    let seq = h.fakes.starter.started.lock().unwrap().last().expect("the target process is started").start_seq;
    let app = FakeApp::new(4000, 10020);
    h.attach(&app, seq);
    let bind = app.events().into_iter().find_map(|e| if let Ev::Bind(b) = e { Some(b) } else { None }).expect("bindApplication");
    assert_eq!(bind.test_name.as_ref().map(|c| c.class.as_str()), Some("androidx.test.runner.AndroidJUnitRunner"));
    assert!(bind.test_watcher.is_some(), "the watcher travels in bindApplication");
    assert!(bind.test_arguments.is_some(), "the instrumentation arguments travel in bindApplication");
    let req = h.fakes.starter.started.lock().unwrap().last().unwrap().clone();
    assert_eq!((req.runtime_flags >> 12) & 3, 0, "INSTR_FLAG_DISABLE_HIDDEN_API_CHECKS: the zygote fork carries API_ENFORCEMENT_POLICY_DISABLED ({:#x})", req.runtime_flags);
    // the app finishes the instrumentation: the shell's watcher hears instrumentationFinished(name, code, results)
    let mut res = Bundle::new();
    res.put_string("stream", "done");
    h.as_caller(4000, 10020, || h.proxy().finish_instrumentation(&app.binder(), -1, &res)).expect("finishInstrumentation");
    let got = events.lock().unwrap().clone();
    assert_eq!(got, vec![(2, -1, Some("androidx.test.runner.AndroidJUnitRunner".to_string()))]);
}

#[test]
fn start_instrumentation_of_an_unknown_component_is_an_illegal_argument() {
    let h = Harness::new();
    let class = ComponentName::new("com.no", "x.Runner");
    let r = h.raw(100, 2000, 51, false, |d| {
        write_typed_object(d, Some(&class));
        d.write_str16("");
        d.write_i32(0);
        write_typed_object::<Bundle>(d, None);
        d.write_strong_binder(None);
        d.write_strong_binder(None);
        d.write_i32(0);
        d.write_str16("");
    });
    assert!(r.is_err(), "unknown instrumentation: {r:?}");
    // an app uid may not instrument
    let r = h.raw(101, 10077, 51, false, |d| {
        write_typed_object(d, Some(&class));
        d.write_str16("");
        d.write_i32(0);
        write_typed_object::<Bundle>(d, None);
        d.write_strong_binder(None);
        d.write_strong_binder(None);
        d.write_i32(0);
        d.write_str16("");
    });
    assert!(matches!(r, Err(Status::Exception { code: EX_SECURITY, .. })), "{r:?}");
}

#[test]
fn a_broadcast_whose_extras_carry_a_binder_is_accepted() {
    // androidx.test's InstrumentationConnection.init: `sendBroadcast(intent)` with a Messenger binder in the extras (oracle workflow 4: every CTS class died here)
    let h = Harness::new();
    h.install_app("com.t", 10020);
    let app = FakeApp::new(4000, 10020);
    let _ = h.launch("com.t", &app);
    let mut i = Intent::with_action("androidx.test.runner.ACTION_X");
    let mut ex = Bundle::new();
    ex.put_binder("binder", Some(dummy()));
    ex.put_string("s", "v");
    i.extras = Some(ex);
    let r = h.raw(4000, 10020, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &app.binder(), &i));
    assert!(r.is_ok(), "broadcast with a binder in the extras: {r:?}");
}
