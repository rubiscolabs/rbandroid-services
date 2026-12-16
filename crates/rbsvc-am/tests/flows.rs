//! In-process flows: the `activity` binder object driven through `SpIBinder::transact` (as an app would, with the caller's
//! identity set), with fake apps (`IApplicationThread`) recording what the service sends them.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use rbabi_am as am;
use rbabi_intent::{ComponentName, Intent, IntentFilter};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status};
use rbsvc_am::fakes::*;
use rbsvc_am::*;
use rbifaces::r#gen::android::app::i_activity_manager::IActivityManager;
use std::result::Result;

const SHELL: (i32, i32) = (100, 2000);

fn start_service_req(h: &Harness, caller: Option<&SpIBinder>, class: (&str, &str), fg: bool, who: (i32, i32)) -> Result<Parcel, Status> {
    h.raw(who.0, who.1, am::calls::code::START_SERVICE, false, |d| {
        d.write_strong_binder(caller);
        write_typed_object(d, Some(&intent_for(class.0, class.1)));
        d.write_string16(None);
        d.write_bool(fg);
        d.write_str16("com.shell");
        d.write_string16(None);
        d.write_i32(0);
    })
}

fn component(mut r: Parcel) -> Option<ComponentName> {
    read_typed_object::<ComponentName>(&mut r).unwrap()
}

fn setup_app(h: &Harness, package: &str, uid: i32, pid: i32) -> (rbabi_app::ApplicationInfo, Arc<FakeApp>) {
    let a = h.install_app(package, uid);
    h.fakes.packages.add_service(&a, &format!("{package}.Svc"));
    h.fakes.perms.background_exempt.lock().unwrap().push(uid);
    (a, FakeApp::new(pid, uid))
}

#[test]
fn attach_application_sends_bind_application_and_finish_attach_readies_the_process() {
    let h = Harness::new();
    h.install_app("com.a", 10001);
    let app = FakeApp::new(4000, 10001);
    let seq = h.launch("com.a", &app);

    let req = h.fakes.starter.started.lock().unwrap()[0].clone();
    assert_eq!((req.uid, req.process_name.as_str(), req.entry_point.as_str()), (10001, "com.a", "android.app.ActivityThread"));
    assert_eq!(req.zygote_args, vec![format!("seq={seq}")]);

    let ev = app.take();
    assert_eq!(ev.len(), 1, "{ev:?}");
    let Ev::Bind(b) = &ev[0] else { panic!("{ev:?}") };
    assert_eq!(b.package_name.as_deref(), Some("com.a"), "bindApplication's packageName is the process name");
    assert_eq!(b.info.as_ref().unwrap().uid, 10001);
    assert_eq!(b.config.as_ref().unwrap(), &rbabi_app::Configuration::phone());
    assert!(b.application_shared_memory_fd.is_some());
    assert_eq!(b.build_serial.as_deref(), Some("unknown"));
    assert!(b.provider_list.as_ref().unwrap().0.is_empty());
    assert!(!b.persistent && b.debug_mode == 0);
    assert!(b.services.is_some());
    assert!(h.events.v.lock().unwrap().iter().any(|e| e == "attached com.a pid=4000"));
    assert!(!h.events.v.lock().unwrap().iter().any(|e| e.starts_with("ready")));

    h.finish_attach(&app, seq);
    assert!(h.events.v.lock().unwrap().iter().any(|e| e == "ready com.a pid=4000"));
    let dir = h.am.process_directory();
    let snap = dir.process_by_pid(4000).unwrap();
    assert!(snap.ready && snap.uid == 10001 && snap.packages == vec!["com.a".to_string()]);
}

#[test]
fn attach_from_an_unknown_process_is_dropped_with_schedule_exit() {
    let h = Harness::new();
    let app = FakeApp::new(5555, 10009);
    h.attach(&app, 99);
    // no pending start with that seq: the process is killed (`KillProcess`), nothing is sent to it
    assert!(app.events().is_empty(), "{:?}", app.events());
    assert_eq!(*h.fakes.kernel.killed.lock().unwrap(), vec![5555]);
    assert!(h.am.process_directory().process_by_pid(5555).is_none());
}

#[test]
fn start_service_cold_then_warm_then_stop() {
    let h = Harness::new();
    let (_a, app) = setup_app(&h, "com.a", 10001, 4000);

    let r = start_service_req(&h, None, ("com.a", "com.a.Svc"), false, SHELL).expect("startService");
    let c = component(r).unwrap();
    assert_eq!((c.package_name(), c.class_name()), ("com.a", "com.a.Svc"));
    // the process is being started for the service
    let req = h.fakes.starter.started.lock().unwrap()[0].clone();
    assert_eq!(req.hosting.kind, rbproc::HostingType::Service);
    h.attach(&app, req.start_seq);
    assert!(matches!(app.events()[..], [Ev::Bind(_)]));
    app.take();
    h.finish_attach(&app, req.start_seq);

    let ev = app.take();
    assert_eq!(ev.len(), 2, "{ev:?}");
    let Ev::CreateService { info, .. } = &ev[0] else { panic!("{ev:?}") };
    assert_eq!(info.component.item.name.as_deref(), Some("com.a.Svc"));
    let Ev::ServiceArgs(args) = &ev[1] else { panic!("{ev:?}") };
    assert_eq!(args.len(), 1);
    assert_eq!((args[0].start_id, args[0].task_removed), (1, false));
    assert_eq!(args[0].args.as_ref().unwrap().component.as_ref().unwrap().class_name(), "com.a.Svc");

    // the app finishes onCreate / onStartCommand (serviceDoneExecuting is oneway)
    let tok = app.token("service");
    h.as_caller(4000, 10001, || {
        h.proxy().service_done_executing(&tok, 1, 1, 1) // SERVICE_DONE_EXECUTING_START... start id 1, START_STICKY
    })
    .unwrap();

    // warm start: no new process, a second start id
    start_service_req(&h, None, ("com.a", "com.a.Svc"), false, SHELL).unwrap();
    assert_eq!(h.fakes.starter.started.lock().unwrap().len(), 1);
    let ev = app.take();
    let Some(Ev::ServiceArgs(args)) = ev.last() else { panic!("{ev:?}") };
    assert_eq!(args[0].start_id, 2);

    // stopService
    let mut r = h
        .raw(SHELL.0, SHELL.1, 41, false, |d| {
            d.write_strong_binder(None);
            write_typed_object(d, Some(&intent_for("com.a", "com.a.Svc")));
            d.write_string16(None);
            d.write_i32(0);
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert!(app.take().iter().any(|e| matches!(e, Ev::StopService)));
}

#[test]
fn start_service_return_conventions() {
    let h = Harness::new();
    let a = h.install_app("com.a", 10001);
    h.fakes.packages.add_service(&a, "com.a.Svc");
    // no such service: null
    let r = start_service_req(&h, None, ("com.a", "com.a.Nope"), false, SHELL).unwrap();
    assert!(component(r).is_none());
    // background uid, caller is not exempt: ("?", "...background")
    let r = start_service_req(&h, None, ("com.a", "com.a.Svc"), false, SHELL).unwrap();
    let c = component(r).unwrap();
    assert_eq!(c.package_name(), "?", "{c:?}");
    assert!(c.class_name().contains("background"), "{c:?}");
    assert!(h.fakes.starter.started.lock().unwrap().is_empty());
    // a caller thread that never attached is refused
    let unknown = dummy();
    let e = start_service_req(&h, Some(&unknown), ("com.a", "com.a.Svc"), false, (4242, 10050)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
}

#[test]
fn start_foreground_service_from_background_throws_a_parcelable_exception() {
    // no blanket permission grant: START_FOREGROUND_SERVICES_FROM_BACKGROUND must really be missing
    let h = Harness::with(Fakes { perms: Arc::new(FakePerms::default()), ..Fakes::new() });
    let (_a, _app) = setup_app(&h, "com.a", 10001, 4000);
    // the caller is an unprivileged background uid with an attached process of its own
    let b = h.install_app("com.b", 10002);
    let caller = FakeApp::new(4000, 10002);
    let cseq = h.launch("com.b", &caller);
    h.finish_attach(&caller, cseq); // until finishAttachApplication a new process keeps the startup (top) scores
    h.fakes.perms.background_exempt.lock().unwrap().clear();
    let r = start_service_req(&h, Some(&caller.binder()), ("com.a", "com.a.Svc"), true, (4000, 10002));
    let _ = b;
    let e = match r {
        Err(e) => e,
        Ok(r) => panic!("expected an exception, got {:?}", component(r)),
    };
    assert_eq!(e.exception_code(), Some(EX_PARCELABLE), "{e}");
}

#[test]
fn bind_service_with_a_null_token_publish_and_unbind() {
    let h = Harness::new();
    let (_a, svc_app) = setup_app(&h, "com.a", 10001, 4000);
    let b = h.install_app("com.b", 10002);
    let _ = b;
    let client = FakeApp::new(4001, 10002);
    // client process first (4000 is the service's process, started later by bindService)
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    h.launch("com.b", &client);
    h.finish_attach(&client, h.fakes.starter.started.lock().unwrap()[0].start_seq);
    client.take();
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);

    let (conn, conn_log) = fake_connection();
    let bind = |flags: i64| {
        h.raw(4001, 10002, am::calls::code::BIND_SERVICE, false, |d| {
            d.write_strong_binder(Some(&client.binder()));
            d.write_strong_binder(None); // token: a Service context
            write_typed_object(d, Some(&intent_for("com.a", "com.a.Svc")));
            d.write_string16(None);
            d.write_strong_binder(Some(&conn));
            d.write_i64(flags);
            d.write_str16("com.b");
            d.write_i32(0);
        })
    };
    let mut r = bind(1).expect("bindService (BIND_AUTO_CREATE)");
    assert_eq!(r.read_i32().unwrap(), 1);
    let req = h.fakes.starter.started.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.process_name, "com.a");
    h.attach(&svc_app, req.start_seq);
    h.finish_attach(&svc_app, req.start_seq);

    let ev = svc_app.take();
    assert!(matches!(ev[0], Ev::Bind(_)));
    assert!(matches!(ev[1], Ev::CreateService { .. }), "{ev:?}");
    let Ev::BindService { intent, rebind } = &ev[2] else { panic!("{ev:?}") };
    assert!(!rebind);
    assert_eq!(intent.component.as_ref().unwrap().class_name(), "com.a.Svc");

    // onBind returned a binder: publishService (null-capable decoder) -> IServiceConnection.connected
    let (tok, btok) = (svc_app.token("service"), svc_app.token("binding"));
    let published = dummy();
    h.raw(4000, 10001, am::calls::code::PUBLISH_SERVICE, false, |d| {
        d.write_strong_binder(Some(&tok));
        d.write_strong_binder(Some(&btok));
        d.write_strong_binder(Some(&published));
    })
    .expect("publishService");
    let c = conn_log.lock().unwrap().clone();
    assert_eq!(c.len(), 1, "{c:?}");
    assert!(c[0].has_binder && !c[0].dead);
    assert_eq!(c[0].name.as_ref().unwrap().class_name(), "com.a.Svc");

    // unbindService: scheduleUnbindService + destroy
    let mut r = h.as_caller(4001, 10002, || h.proxy().unbind_service(&conn)).map(|b| b).unwrap();
    assert!(r);
    r = true;
    let _ = r;
    let ev = svc_app.take();
    assert!(ev.iter().any(|e| matches!(e, Ev::UnbindService { .. })), "{ev:?}");
}

#[test]
fn publish_service_of_null_is_accepted() {
    let h = Harness::new();
    let (_a, svc_app) = setup_app(&h, "com.a", 10001, 4000);
    let (_, client) = (h.install_app("com.b", 10002), FakeApp::new(4001, 10002));
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    h.launch("com.b", &client);
    h.finish_attach(&client, h.fakes.starter.started.lock().unwrap()[0].start_seq);
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);
    let (conn, conn_log) = fake_connection();
    h.raw(4001, 10002, am::calls::code::BIND_SERVICE, false, |d| {
        d.write_strong_binder(Some(&client.binder()));
        d.write_strong_binder(None);
        write_typed_object(d, Some(&intent_for("com.a", "com.a.Svc")));
        d.write_string16(None);
        d.write_strong_binder(Some(&conn));
        d.write_i64(1);
        d.write_str16("com.b");
        d.write_i32(0);
    })
    .unwrap();
    let seq = h.fakes.starter.started.lock().unwrap().last().unwrap().start_seq;
    h.attach(&svc_app, seq);
    h.finish_attach(&svc_app, seq);
    let (tok, btok) = (svc_app.token("service"), svc_app.token("binding"));
    h.raw(4000, 10001, am::calls::code::PUBLISH_SERVICE, false, |d| {
        d.write_strong_binder(Some(&tok));
        d.write_strong_binder(Some(&btok));
        d.write_strong_binder(None);
    })
    .expect("a null service binder must not be an NPE");
    let c = conn_log.lock().unwrap().clone();
    assert_eq!(c.len(), 1);
    assert!(!c[0].has_binder);
}

#[test]
fn content_provider_cold_start_publish_and_refcounts() {
    let h = Harness::new();
    let a = h.install_app("com.p", 10003);
    h.fakes.packages.add_provider(&a, "com.p.Provider", "com.p.auth");
    h.install_app("com.c", 10004);
    let client = FakeApp::new(4001, 10004);
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    let cseq = h.launch("com.c", &client);
    h.finish_attach(&client, cseq);
    client.take();
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);

    let mut r = h
        .raw(4001, 10004, am::calls::code::GET_CONTENT_PROVIDER, false, |d| {
            d.write_strong_binder(Some(&client.binder()));
            d.write_str16("com.c");
            d.write_str16("com.p.auth");
            d.write_i32(0);
            d.write_bool(true);
        })
        .expect("getContentProvider");
    let holder: am::ContentProviderHolder = read_typed_object(&mut r).unwrap().expect("a holder is returned immediately");
    assert!(holder.provider.is_none() && !holder.local, "the provider process is launching: the client waits for the publish status");
    assert!(holder.connection.is_some());
    assert_eq!(holder.info.authority.as_deref(), Some("com.p.auth"));

    // the provider's process starts, attaches, installs and publishes
    let provider_app = FakeApp::new(4000, 10003);
    let pseq = h.fakes.starter.started.lock().unwrap().last().unwrap().start_seq;
    h.attach(&provider_app, pseq);
    let Ev::Bind(b) = provider_app.take().remove(0) else { panic!() };
    assert_eq!(b.provider_list.unwrap().0.len(), 1, "bindApplication carries the providers to install");
    let provider_binder = dummy();
    let published = am::ContentProviderHolder { provider: Some(provider_binder.clone()), ..holder.clone() };
    h.raw(4000, 10003, am::calls::code::PUBLISH_CONTENT_PROVIDERS, false, |d| {
        d.write_strong_binder(Some(&provider_app.binder()));
        rbbinder::parcelable::write_typed_list(d, Some(&[published]));
    })
    .expect("publishContentProviders");
    h.finish_attach(&provider_app, pseq);

    let ev = client.take();
    let Some(Ev::PublishStatus { holder: Some(hh), authorities, published, .. }) = ev.last() else { panic!("{ev:?}") };
    assert!(*published && authorities == "com.p.auth");
    assert!(hh.provider.is_some(), "the holder now carries the provider binder");

    // refContentProvider validates the connection token; removeContentProvider releases
    let conn = holder.connection.clone().unwrap();
    let ok = h.as_caller(4001, 10004, || h.proxy().ref_content_provider(&conn, 0, 1));
    // android.app.skip_ref_content_provider is ON: no unstable refs yet, so unstableDelta 1 is applied -> true
    assert_eq!(ok.unwrap(), true);
    let bad = dummy();
    let e = h.as_caller(4001, 10004, || h.proxy().ref_content_provider(&bad, 0, 1)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    h.as_caller(4001, 10004, || h.proxy().remove_content_provider(&conn, true)).unwrap();

    // a second client gets the published provider at once
    let again = h
        .raw(4001, 10004, am::calls::code::GET_CONTENT_PROVIDER, false, |d| {
            d.write_strong_binder(Some(&client.binder()));
            d.write_str16("com.c");
            d.write_str16("com.p.auth");
            d.write_i32(0);
            d.write_bool(false);
        })
        .map(|mut r| read_typed_object::<am::ContentProviderHolder>(&mut r).unwrap())
        .unwrap()
        .unwrap();
    assert!(again.provider.is_some());
}

#[test]
fn unknown_content_provider_returns_a_null_holder() {
    let h = Harness::new();
    h.install_app("com.c", 10004);
    let client = FakeApp::new(4000, 10004);
    let seq = h.launch("com.c", &client);
    h.finish_attach(&client, seq);
    let mut r = h
        .raw(4000, 10004, am::calls::code::GET_CONTENT_PROVIDER, false, |d| {
            d.write_strong_binder(Some(&client.binder()));
            d.write_str16("com.c");
            d.write_str16("no.such.authority");
            d.write_i32(0);
            d.write_bool(true);
        })
        .unwrap();
    assert!(read_typed_object::<am::ContentProviderHolder>(&mut r).unwrap().is_none());
}

fn two_apps_with_receiver() -> (Harness, Arc<FakeApp>, Arc<FakeApp>, SpIBinder) {
    let h = Harness::new();
    h.install_app("com.s", 10005);
    h.install_app("com.r", 10006);
    let sender = FakeApp::new(4000, 10005);
    let receiver = FakeApp::new(4001, 10006);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    let r = h.launch("com.r", &receiver);
    h.finish_attach(&receiver, r);
    sender.take();
    receiver.take();
    let (rcv, _) = fake_receiver();
    (h, sender, receiver, rcv)
}

#[test]
fn registered_receiver_gets_a_plain_broadcast_with_null_options() {
    let (h, sender, receiver, rcv) = two_apps_with_receiver();
    let mut f = IntentFilter::with_action("com.test.PING");
    f.add_category("android.intent.category.DEFAULT");
    let mut r = h
        .raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| {
            write_register(d, &receiver.binder(), "com.r", Some(&rcv), &f, 2 /* RECEIVER_EXPORTED */)
        })
        .expect("registerReceiverWithFeature");
    assert!(read_typed_object::<Intent>(&mut r).unwrap().is_none(), "no sticky");

    let mut i = Intent::with_action("com.test.PING");
    i.add_category("android.intent.category.DEFAULT");
    let mut r = h.raw(4000, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &i)).expect("sendBroadcast with null resultTo/map/options must work");
    assert_eq!(r.read_i32().unwrap(), 0, "BROADCAST_SUCCESS");
    // the modern queue only runs a normal broadcast for a cached app once it becomes active: it was queued
    let ev = receiver.take();
    assert!(ev.is_empty(), "a cached receiver process is deferred: {ev:?}");
    // the receiver comes to the foreground: its queue runs at once
    let dir = h.am.process_directory();
    dir.set_top_app(Some(dir.process_by_pid(4001).unwrap().proc));
    h.fakes.clock.advance(10);
    h.am.tick();
    let ev = receiver.take();
    assert_eq!(ev.len(), 1, "{ev:?}");
    let Ev::Registered { call } = &ev[0] else { panic!("{ev:?}") };
    assert_eq!(call.intent.action.as_deref(), Some("com.test.PING"));
    assert_eq!(call.data, None, "a null result data stays null");
    assert!(!call.ordered && call.assume_delivered && !call.sticky);
    // the filter is still registered
    let f2 = h.as_caller(4001, 10006, || h.proxy().get_registered_intent_filters(&rcv)).unwrap();
    assert_eq!(f2.len(), 1);
    assert!(f2[0].has_action("com.test.PING"));
    // unregister: nothing more is delivered
    h.as_caller(4001, 10006, || h.proxy().unregister_receiver(&rcv)).unwrap();
    h.raw(4000, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &i)).unwrap();
    h.fakes.clock.advance(10);
    h.am.tick();
    assert!(receiver.take().is_empty());
}

#[test]
fn ordered_broadcast_with_result_to_runs_finish_receiver_and_delivers_the_result() {
    let (h, sender, receiver, rcv) = two_apps_with_receiver();
    let f = IntentFilter::with_action("com.test.ORDERED");
    h.raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| write_register(d, &receiver.binder(), "com.r", Some(&rcv), &f, 2)).unwrap();
    let (result_to, result_log) = fake_receiver();
    let i = Intent::with_action("com.test.ORDERED");
    h.raw(4000, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| {
        d.write_strong_binder(Some(&sender.binder()));
        d.write_string16(None);
        write_typed_object(d, Some(&i));
        d.write_string16(None);
        d.write_strong_binder(Some(&result_to));
        d.write_i32(7); // initial result code
        d.write_string16(Some("init"));
        d.write_i32(0);
        d.write_string_array(None);
        d.write_string_array(None);
        d.write_string_array(None);
        d.write_i32(-1);
        d.write_i32(0);
        d.write_bool(true); // serialized
        d.write_bool(false);
        d.write_i32(0);
    })
    .unwrap();
    let ev = receiver.take();
    let Some(Ev::Registered { call }) = ev.first() else { panic!("{ev:?}") };
    assert!(call.ordered && !call.assume_delivered);
    assert_eq!((call.result_code, call.data.as_deref()), (7, Some("init")));
    // the receiver finishes: finishReceiver(who = its IApplicationThread, code 9, data "done", map null)
    h.raw(4001, 10006, am::calls::code::FINISH_RECEIVER, true, |d| {
        d.write_strong_binder(Some(&receiver.binder()));
        d.write_i32(9);
        d.write_string16(Some("done"));
        d.write_i32(0);
        d.write_bool(false);
        d.write_i32(0);
    })
    .unwrap();
    // the sender's resultTo gets the final result via scheduleRegisteredReceiver on the sender's thread
    let ev = sender.take();
    let Some(Ev::Registered { call }) = ev.last() else { panic!("{ev:?} / {:?}", result_log.lock().unwrap()) };
    assert_eq!((call.result_code, call.data.as_deref()), (9, Some("done")));
    assert!(call.assume_delivered && !call.ordered);
}

#[test]
fn manifest_receiver_cold_starts_the_process_and_delivers_after_finish_attach() {
    let h = Harness::new();
    let a = h.install_app("com.m", 10007);
    h.fakes.packages.add_receiver(&a, "com.m.Rcv", vec![IntentFilter::with_action("com.test.MANIFEST")]);
    h.install_app("com.s", 10005);
    let sender = FakeApp::new(4001, 10005);
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);
    let mut i = Intent::with_action("com.test.MANIFEST");
    i.set_package(Some("com.m")); // implicit broadcasts do not reach manifest receivers of O+ apps
    h.raw(4001, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &i)).unwrap();
    // a cold start was requested for the receiver's process (after the 500 ms normal delay of the modern queue)
    h.fakes.clock.advance(1000);
    h.am.tick();
    let started = h.fakes.starter.started.lock().unwrap().clone();
    let req = started.iter().find(|r| r.process_name == "com.m").expect("receiver process started");
    assert_eq!(req.hosting.kind, rbproc::HostingType::BroadcastReceiver);
    let rcv_app = FakeApp::new(4000, 10007);
    h.attach(&rcv_app, req.start_seq);
    assert!(matches!(rcv_app.take()[..], [Ev::Bind(_)]));
    h.finish_attach(&rcv_app, req.start_seq);
    let ev = rcv_app.take();
    let Some(Ev::Manifest { call, class }) = ev.first() else { panic!("{ev:?}") };
    assert_eq!(class, "com.m.Rcv");
    assert_eq!(call.intent.component.as_ref().unwrap().class_name(), "com.m.Rcv");
    assert!(!call.assume_delivered, "manifest receivers must finishReceiver");
}

/// docs/SYSTEM.md F70 (stage 5): the engine built its index of manifest receivers at the first broadcast; a package installed AFTER that
/// (the test app of stage 5 is installed once the boot's broadcasts went out) must still get an explicit-component broadcast.
#[test]
fn a_package_installed_after_the_first_broadcast_gets_its_explicit_broadcast() {
    let h = Harness::new();
    h.install_app("com.s", 10005);
    let sender = FakeApp::new(4001, 10005);
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    // any broadcast: the index is built now, without com.m
    let mut first = Intent::with_action("com.test.FIRST");
    first.set_package(Some("com.nobody"));
    h.raw(4001, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &first)).unwrap();
    // the install, then `am broadcast com.m/.Rcv com.test.PING`
    let a = h.install_app("com.m", 10007);
    h.fakes.packages.add_receiver(&a, "com.m.Rcv", vec![IntentFilter::with_action("com.test.PING")]);
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);
    let mut ping = Intent::with_action("com.test.PING");
    ping.set_component(Some(ComponentName::new("com.m", "com.m.Rcv")));
    h.raw(4001, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &ping)).unwrap();
    h.fakes.clock.advance(1000);
    h.am.tick();
    let started = h.fakes.starter.started.lock().unwrap().clone();
    let req = started.iter().find(|r| r.process_name == "com.m").expect("the receiver's process is started: the new package is in the roster");
    let rcv_app = FakeApp::new(4000, 10007);
    h.attach(&rcv_app, req.start_seq);
    h.finish_attach(&rcv_app, req.start_seq);
    let ev = rcv_app.take();
    assert!(ev.iter().any(|e| matches!(e, Ev::Manifest { class, .. } if class == "com.m.Rcv")), "{ev:?}");
}

/// A broadcast that arrives while the receiver's process is attached (bindApplication sent) but not ready yet must not make the process
/// manager kill it ("An application record is attached to a previous process"): the engine only knows ready processes, so it asks for a
/// cold start of a live process.
#[test]
fn a_broadcast_while_the_receiver_process_is_attaching_does_not_kill_it() {
    let h = Harness::new();
    let a = h.install_app("com.m", 10007);
    h.fakes.packages.add_receiver(&a, "com.m.Rcv", vec![IntentFilter::with_action("com.test.PING")]);
    h.install_app("com.s", 10005);
    let sender = FakeApp::new(4001, 10005);
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    // com.m is started by something else (a service, an activity) and is attached, `finishAttachApplication` is still to come
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);
    let rcv_app = FakeApp::new(4000, 10007);
    let seq = h.launch("com.m", &rcv_app);
    let starts_before = h.fakes.starter.started.lock().unwrap().len();
    let mut ping = Intent::with_action("com.test.PING");
    ping.set_component(Some(ComponentName::new("com.m", "com.m.Rcv")));
    h.raw(4001, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &ping)).unwrap();
    h.fakes.clock.advance(1000);
    h.am.tick();
    assert_eq!(h.fakes.starter.started.lock().unwrap().len(), starts_before, "no second process start for a live process");
    assert!(h.fakes.kernel.killed.lock().unwrap().is_empty(), "the attaching process was not killed: {:?}", h.fakes.kernel.killed.lock().unwrap());
    // ready: the broadcast is delivered to the process that is running
    h.finish_attach(&rcv_app, seq);
    let ev = rcv_app.take();
    assert!(ev.iter().any(|e| matches!(e, Ev::Manifest { class, .. } if class == "com.m.Rcv")), "{ev:?}");
}

#[test]
fn process_death_cleans_receivers_and_services() {
    let (h, sender, receiver, rcv) = two_apps_with_receiver();
    let f = IntentFilter::with_action("com.test.DIES");
    h.raw(4001, 10006, am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, false, |d| write_register(d, &receiver.binder(), "com.r", Some(&rcv), &f, 2)).unwrap();
    assert_eq!(h.as_caller(4001, 10006, || h.proxy().get_registered_intent_filters(&rcv)).unwrap().len(), 1);
    let _ = sender;
    // the receiver's process dies (binder death of its IApplicationThread)
    h.am.core.thread_died_for_test(4001);
    assert!(h.events.v.lock().unwrap().iter().any(|e| e == "died com.r pid=4001"));
    assert!(h.am.process_directory().process_by_pid(4001).is_none());
    assert!(h.as_caller(4000, 10005, || h.proxy().get_registered_intent_filters(&rcv)).unwrap().is_empty());
    // a second death notification is harmless
    h.am.core.thread_died_for_test(4001);
}

#[test]
fn uid_observer_hears_about_a_started_app() {
    let h = Harness::new();
    h.install_app("com.a", 10001);
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    struct Obs(Arc<Mutex<Vec<String>>>);
    impl rbifaces::r#gen::android::app::i_uid_observer::IUidObserver for Obs {
        fn on_uid_active(&self, uid: i32) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("active {uid}"));
            Ok(())
        }
        fn on_uid_idle(&self, uid: i32, _d: bool) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("idle {uid}"));
            Ok(())
        }
        fn on_uid_gone(&self, uid: i32, _d: bool) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("gone {uid}"));
            Ok(())
        }
        fn on_uid_state_changed(&self, uid: i32, state: i32, _seq: i64, _cap: i32) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("state {uid} {state}"));
            Ok(())
        }
    }
    let obs = rbifaces::r#gen::android::app::i_uid_observer::UidObserverStub::new(Obs(log.clone())).into_binder();
    // UID_OBSERVER_ACTIVE | GONE | IDLE | PROCSTATE
    h.as_caller(1234, 1000, || h.proxy().register_uid_observer(&obs, 0b1111, -1, "android")).unwrap();
    let app = FakeApp::new(4000, 10001);
    let seq = h.launch("com.a", &app);
    h.finish_attach(&app, seq);
    let l = log.lock().unwrap().clone();
    assert!(l.iter().any(|e| e.starts_with("state 10001")), "{l:?}");
    h.am.core.thread_died_for_test(4000);
    let l = log.lock().unwrap().clone();
    assert!(l.iter().any(|e| e == "gone 10001"), "{l:?}");
}

#[test]
fn running_app_processes_my_memory_state_and_uid_queries() {
    let h = Harness::new();
    h.install_app("com.a", 10001);
    h.install_app("com.b", 10002);
    let (a, b) = (FakeApp::new(4000, 10001), FakeApp::new(4001, 10002));
    let sa = h.launch("com.a", &a);
    h.finish_attach(&a, sa);
    let sb = h.launch("com.b", &b);
    h.finish_attach(&b, sb);

    let mut r = h.raw(4000, 10001, am::calls::code::GET_RUNNING_APP_PROCESSES, false, |_| {}).unwrap();
    let list = rbbinder::parcelable::read_typed_list::<am::RunningAppProcessInfo>(&mut r).unwrap().unwrap();
    assert_eq!(list.len(), 2, "FakePerms::allow_all grants REAL_GET_TASKS");
    let me = list.iter().find(|p| p.pid == 4000).unwrap();
    assert_eq!((me.process_name.as_str(), me.uid), ("com.a", 10001));
    assert_eq!(me.pkg_list.as_deref(), Some(&["com.a".to_string()][..]));

    let mut r = h.raw(4001, 10002, am::calls::code::GET_MY_MEMORY_STATE, false, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    let st = am::RunningAppProcessInfo::read_from_parcel_test(&mut r);
    assert_eq!(st.pid, 4001);
    assert!(h.as_caller(1, 1000, || h.proxy().is_uid_active(10001, "x")).unwrap());
    assert!(h.as_caller(1, 1000, || h.proxy().get_uid_process_state(10001, "x")).unwrap() < rbproc::PROCESS_STATE_NONEXISTENT);
    assert_eq!(h.as_caller(1, 1000, || h.proxy().get_uid_process_state(19999, "x")).unwrap(), rbproc::PROCESS_STATE_NONEXISTENT);
    assert!(!h.as_caller(1, 1000, || h.proxy().is_uid_active(19999, "x")).unwrap());
}

trait ReadTest {
    fn read_from_parcel_test(p: &mut Parcel) -> Self;
}
impl ReadTest for am::RunningAppProcessInfo {
    fn read_from_parcel_test(p: &mut Parcel) -> Self {
        use rbbinder::Parcelable;
        am::RunningAppProcessInfo::read_from_parcel(p).unwrap()
    }
}

#[test]
fn neutral_unsupported_and_permission_answers() {
    let h = Harness::new();
    // unhandledBack (19) has no implementation here: the generated default answers UnsupportedOperationException
    let e = h.raw(1, 1000, 19, false, |_| {});
    assert_eq!(e.err().and_then(|e| e.exception_code()), Some(EX_UNSUPPORTED_OPERATION));
    // getRecentTasks (68): an empty ParceledListSlice
    let mut r = h.raw(1, 1000, am::calls::code::GET_RECENT_TASKS, false, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i32().unwrap(), 0);
    // getTasks (32): empty list
    let mut r = h.raw(1, 1000, am::calls::code::GET_TASKS, false, |d| d.write_i32(5)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    // getMemoryInfo (85): out parcelable
    let mut r = h.raw(1, 1000, am::calls::code::GET_MEMORY_INFO, false, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    use rbbinder::Parcelable;
    let m = am::MemoryInfo::read_from_parcel(&mut r).unwrap();
    assert!(m.total_mem > 0 && m.avail_mem > 0, "{m:?}");
    // wrong interface token
    let mut d = Parcel::new();
    d.write_interface_token("not.the.Interface");
    let mut reply = h.as_caller(1, 1000, || h.binder.transact(am::calls::code::GET_RUNNING_APP_PROCESSES, &d, 0)).unwrap();
    assert_eq!(Status::read_header(&mut reply).unwrap_err().exception_code(), Some(EX_SECURITY));
    // handleApplicationWtf is not fatal
    let mut r = h
        .raw(1, 1000, am::calls::code::HANDLE_APPLICATION_WTF, false, |d| {
            d.write_strong_binder(None);
            d.write_str16("tag");
            d.write_bool(false);
            write_typed_object(d, Some(&am::CrashInfo::default()));
            d.write_i32(1);
        })
        .unwrap();
    assert!(!r.read_bool().unwrap());
    // forceStopPackage needs FORCE_STOP_PACKAGES
    let mut f = Harness::new();
    f.fakes = Fakes { perms: Arc::new(FakePerms::default()), ..Fakes::new() };
    let am2 = ActivityManager::new(f.fakes.host(), AmOptions::default());
    f.binder = am2.binder();
    f.am = am2;
    let e = f.as_caller(5, 10010, || f.proxy().force_stop_package("com.a", 0)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
}

#[test]
fn a_process_executing_a_manifest_receiver_is_in_the_receiver_state_until_finish_receiver() {
    let h = Harness::new();
    let a = h.install_app("com.m", 10007);
    h.fakes.packages.add_receiver(&a, "com.m.Rcv", vec![IntentFilter::with_action("com.test.STATE")]);
    h.install_app("com.s", 10005);
    let sender = FakeApp::new(4001, 10005);
    h.fakes.starter.next_pid.store(4001, std::sync::atomic::Ordering::SeqCst);
    let s = h.launch("com.s", &sender);
    h.finish_attach(&sender, s);
    h.fakes.starter.next_pid.store(4000, std::sync::atomic::Ordering::SeqCst);
    let mut i = Intent::with_action("com.test.STATE");
    i.set_package(Some("com.m"));
    h.raw(4001, 10005, am::calls::code::BROADCAST_INTENT_WITH_FEATURE, false, |d| write_plain_broadcast(d, &sender.binder(), &i)).unwrap();
    h.fakes.clock.advance(1000);
    h.am.tick();
    let seq = h.fakes.starter.started.lock().unwrap().iter().find(|r| r.process_name == "com.m").unwrap().start_seq;
    let rcv = FakeApp::new(4000, 10007);
    h.attach(&rcv, seq);
    h.finish_attach(&rcv, seq);
    assert!(rcv.events().iter().any(|e| matches!(e, Ev::Manifest { .. })));
    // while the receiver runs the uid is in PROCESS_STATE_RECEIVER (11)
    assert_eq!(h.as_caller(1, 1000, || h.proxy().get_uid_process_state(10007, "x")).unwrap(), rbproc::PROCESS_STATE_RECEIVER);
    h.raw(4000, 10007, am::calls::code::FINISH_RECEIVER, true, |d| {
        d.write_strong_binder(Some(&rcv.binder()));
        d.write_i32(-1);
        d.write_string16(None);
        d.write_i32(0);
        d.write_bool(false);
        d.write_i32(0);
    })
    .unwrap();
    assert!(h.as_caller(1, 1000, || h.proxy().get_uid_process_state(10007, "x")).unwrap() > rbproc::PROCESS_STATE_RECEIVER);
}
