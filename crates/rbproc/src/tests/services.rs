//! ActiveServices scenarios.

use super::common::*;
use crate::*;

struct Env {
    app: AppInfo,
    intent: IntentRef,
}

fn env(w: &mut World, pkg: &str, uid: Uid) -> Env {
    let app = w.app(pkg, uid);
    // The background-start check is about the target app being idle; most tests are not about it.
    w.db.lock().unwrap().bg_exempt.insert(uid);
    let intent = w.add_service(&app, &format!("{}.Svc", pkg), |_| {});
    Env { app, intent }
}

fn top_caller(w: &mut World, pkg: &str, uid: Uid) -> Booted {
    let c = w.boot(&w.app(pkg, uid));
    w.top(Some(c.proc));
    c
}

/// Start the service from `caller`, boot its host process if needed and run the app callbacks.
fn start_and_run(w: &mut World, e: &Env, caller: &Booted, result: i32) -> (ServiceId, ProcId) {
    let sid = w.start_service_ok(Some(caller.proc), &e.intent, caller.uid, caller.pid);
    let host = w.pm.find_process(&e.app.process_name, e.app.uid).unwrap();
    if w.pm.process(host).unwrap().thread.is_none() {
        w.boot_pending(host);
    }
    w.settle_services(result);
    (sid, host)
}

fn bind_req(client: &Booted, e: &Env, conn: ConnHandle, flags: u64) -> BindServiceRequest {
    BindServiceRequest {
        caller: client.proc,
        intent: e.intent.clone(),
        connection: conn,
        flags,
        instance_name: None,
        calling_package: "c.pkg".into(),
        calling_pid: client.pid,
        calling_uid: client.uid,
        user: 0,
        activity_visible: false,
        from_background: false,
    }
}

fn pos(fx: &[Effect], f: impl Fn(&Effect) -> bool) -> usize {
    fx.iter().position(|e| f(e)).expect("effect not found")
}

#[test]
fn start_service_cold_waits_for_the_process_then_creates_and_delivers_start() {
    let mut w = World::new();
    let e = env(&mut w, "s.a", 10500);
    let caller = top_caller(&mut w, "s.caller", 10501);
    let req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), 10501, caller.pid, "s.caller");
    let o = w.pm.start_service(w.t, req).unwrap();
    assert_eq!(o, StartServiceOutcome::Started(ComponentName::new("s.a", "s.a.Svc")));
    let fx = w.fx();
    let sreq = start_requests(&fx);
    assert_eq!(sreq.len(), 1);
    assert_eq!(sreq[0].hosting.kind, HostingType::Service);
    assert_eq!(sreq[0].hosting.name, "s.a/.Svc");
    let sid = w.find_service(&e.intent);
    assert_eq!(w.pm.pending_services(), &[sid]);
    assert!(w.pm.service(sid).unwrap().start_requested);
    assert!(!has(&fx, |e| matches!(e, Effect::ScheduleCreateService { .. })));

    let host = sreq[0].proc;
    let pid = w.zygote_fork(host);
    let _ = w.app_attach(host, pid);
    let fx: Vec<Effect> = w.log.clone();
    let create = pos(&fx, |e| matches!(e, Effect::ScheduleCreateService { .. }));
    let args = pos(&fx, |e| matches!(e, Effect::ScheduleServiceArgs { .. }));
    let ready = pos(&fx, |e| matches!(e, Effect::ProcessReady { .. }));
    assert!(ready < create && create < args, "ready -> create -> start args");
    let a = first(&fx, |e| if let Effect::ScheduleServiceArgs { args, .. } = e { Some(args.clone()) } else { None }).unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].start_id, a[0].flags), (1, 0));
    assert_eq!(a[0].intent.as_ref().unwrap().key, e.intent.key);
    assert!(w.pm.pending_services().is_empty());
    assert_eq!(w.pm.service(sid).unwrap().app, Some(host));
}

#[test]
fn start_service_in_running_process_creates_immediately() {
    let mut w = World::new();
    let e = env(&mut w, "s.b", 10502);
    let host = w.boot(&e.app);
    let caller = top_caller(&mut w, "s.caller2", 10503);
    w.fx();
    let sid = w.start_service_ok(Some(caller.proc), &e.intent, 10503, caller.pid);
    let fx = w.log.clone();
    assert!(!has(&fx[fx.len().saturating_sub(10)..], |e| matches!(e, Effect::StartProcess(_)) && false));
    assert_eq!(count(&w.log, |e| matches!(e, Effect::StartProcess(_))), 2, "only the two boots");
    assert!(has(&w.log, |e| matches!(e, Effect::ScheduleCreateService { thread, .. } if *thread == host.thread)));
    assert_eq!(w.pm.service(sid).unwrap().app, Some(host.proc));
    assert!(w.pm.process(host.proc).unwrap().services.running_services.contains(&sid));
}

#[test]
fn second_start_only_delivers_new_args() {
    let mut w = World::new();
    let e = env(&mut w, "s.c", 10504);
    let caller = top_caller(&mut w, "s.caller3", 10505);
    let (sid, _host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let n_create = count(&w.log, |e| matches!(e, Effect::ScheduleCreateService { .. }));
    w.start_service_ok(Some(caller.proc), &e.intent, 10505, caller.pid);
    let fx = w.fx();
    assert_eq!(count(&w.log, |e| matches!(e, Effect::ScheduleCreateService { .. })), n_create);
    let args = first(&w.log, |e| if let Effect::ScheduleServiceArgs { args, .. } = e { Some(args.clone()) } else { None });
    assert!(args.is_some());
    let _ = fx;
    assert_eq!(w.pm.service(sid).unwrap().last_start_id, 2);
}

#[test]
fn stop_service_destroys_it() {
    let mut w = World::new();
    let e = env(&mut w, "s.d", 10506);
    let caller = top_caller(&mut w, "s.caller4", 10507);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let r = w.pm.stop_service(w.t, Some(caller.proc), e.intent.clone(), 0, 10507, caller.pid).unwrap();
    assert_eq!(r, 1);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleStopService { service, .. } if *service == sid)));
    // until onDestroy returns the process is "executing a service" (foreground adj)
    assert_eq!(w.adj(host), FOREGROUND_APP_ADJ);
    w.app_run_service_callbacks(&fx, START_STICKY);
    w.fx();
    assert!(w.pm.service(sid).is_none(), "record is gone after onDestroy");
    assert!(w.pm.process(host).unwrap().services.running_services.is_empty());
    assert!(w.adj(host) >= CACHED_APP_MIN_ADJ);
    // stopping an unknown service
    let r = w.pm.stop_service(w.t, Some(caller.proc), e.intent.clone(), 0, 10507, caller.pid).unwrap();
    assert_eq!(r, 0);
}

#[test]
fn stop_self_only_stops_when_the_start_id_is_the_latest() {
    let mut w = World::new();
    let e = env(&mut w, "s.e", 10508);
    let caller = top_caller(&mut w, "s.caller5", 10509);
    let (sid, _host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    w.start_service_ok(Some(caller.proc), &e.intent, 10509, caller.pid); // start id 2
    w.settle_services(START_STICKY);
    assert!(!w.pm.stop_service_token(w.t, sid, 1), "stopSelf(1) with a newer start pending");
    assert!(w.pm.service(sid).unwrap().start_requested);
    assert!(w.pm.stop_service_token(w.t, sid, 2));
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleStopService { .. })));
}

#[test]
fn bind_auto_create_creates_binds_and_publishes() {
    let mut w = World::new();
    let e = env(&mut w, "s.f", 10510);
    let client = top_caller(&mut w, "s.client", 10511);
    let conn = ConnHandle(100);
    assert_eq!(w.pm.bind_service(w.t, bind_req(&client, &e, conn, BIND_AUTO_CREATE)).unwrap(), BindOutcome::Bound);
    let host = w.pm.find_process("s.f", 10510).unwrap();
    w.fx();
    w.boot_pending(host);
    let fx = w.log.clone();
    let create = pos(&fx, |e| matches!(e, Effect::ScheduleCreateService { .. }));
    let bind = pos(&fx, |e| matches!(e, Effect::ScheduleBindService { .. }));
    assert!(create < bind);
    assert!(!has(&fx, |e| matches!(e, Effect::ScheduleServiceArgs { .. })), "bound-only services get no onStartCommand");
    w.settle_services(START_STICKY);
    let connected = all(&w.log, |e| match e {
        Effect::ServiceConnected { conn, binder, dead, .. } => Some((*conn, *binder, *dead)),
        _ => None,
    });
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].0, conn);
    assert!(connected[0].1.is_some() && !connected[0].2);
    let sid = w.find_service(&e.intent);
    let s = w.pm.service(sid).unwrap();
    assert!(!s.start_requested);
    assert_eq!(s.connections.len(), 1);
    assert!(w.pm.process(client.proc).unwrap().services.connections.len() == 1);
}

#[test]
fn second_client_gets_the_published_binder_without_a_new_bind() {
    let mut w = World::new();
    let e = env(&mut w, "s.g", 10512);
    let c1 = top_caller(&mut w, "s.c1", 10513);
    let c2 = w.boot(&w.app("s.c2", 10514));
    w.pm.bind_service(w.t, bind_req(&c1, &e, ConnHandle(1), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("s.g", 10512).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let binds_before = count(&w.log, |e| matches!(e, Effect::ScheduleBindService { .. }));
    w.pm.bind_service(w.t, bind_req(&c2, &e, ConnHandle(2), BIND_AUTO_CREATE)).unwrap();
    let fx = w.fx();
    assert_eq!(count(&w.log, |e| matches!(e, Effect::ScheduleBindService { .. })), binds_before);
    assert!(has(&fx, |e| matches!(e, Effect::ServiceConnected { conn, dead: false, binder: Some(_), .. } if *conn == ConnHandle(2))));
}

#[test]
fn unbinding_the_last_auto_create_connection_unbinds_and_destroys() {
    let mut w = World::new();
    let e = env(&mut w, "s.h", 10515);
    let client = top_caller(&mut w, "s.client2", 10516);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(7), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("s.h", 10515).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&e.intent);
    assert!(w.pm.unbind_service(w.t, ConnHandle(7)));
    let fx = w.fx();
    let unbind = pos(&fx, |e| matches!(e, Effect::ScheduleUnbindService { .. }));
    let stop = pos(&fx, |e| matches!(e, Effect::ScheduleStopService { .. }));
    assert!(unbind < stop);
    w.app_run_service_callbacks(&fx, START_STICKY);
    w.fx();
    assert!(w.pm.service(sid).is_none());
    assert!(w.pm.process(client.proc).unwrap().services.connections.is_empty());
    assert!(!w.pm.unbind_service(w.t, ConnHandle(7)), "second unbind of the same connection reports false");
}

#[test]
fn unbinding_a_plain_connection_keeps_a_started_service_alive() {
    let mut w = World::new();
    let e = env(&mut w, "s.i", 10517);
    let client = top_caller(&mut w, "s.client3", 10518);
    let (sid, _host) = start_and_run(&mut w, &e, &client, START_STICKY);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(8), 0)).unwrap();
    w.settle_services(START_STICKY);
    assert!(w.pm.unbind_service(w.t, ConnHandle(8)));
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleUnbindService { .. })));
    assert!(!has(&fx, |e| matches!(e, Effect::ScheduleStopService { .. })));
    assert!(w.pm.service(sid).is_some());
}

#[test]
fn onunbind_true_makes_the_next_bind_a_rebind() {
    let mut w = World::new();
    let e = env(&mut w, "s.j", 10519);
    let client = top_caller(&mut w, "s.client4", 10520);
    let (sid, _host) = start_and_run(&mut w, &e, &client, START_STICKY);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(9), 0)).unwrap();
    w.settle_services(START_STICKY);
    assert!(w.pm.unbind_service(w.t, ConnHandle(9)));
    let fx = w.fx();
    let (binding, _) = first(&fx, |e| if let Effect::ScheduleUnbindService { binding, service, .. } = e { Some((*binding, *service)) } else { None }).unwrap();
    // onUnbind returned true: the app calls unbindFinished
    w.pm.unbind_finished(w.t, sid, binding).unwrap();
    w.fx();
    assert!(w.pm.binding(binding).unwrap().do_rebind);
    // a new client binds: connected immediately + rebind
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(10), 0)).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ServiceConnected { conn, .. } if *conn == ConnHandle(10))));
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleBindService { rebind: true, .. })));
}

#[test]
fn stopping_a_service_with_plain_connections_notifies_them_dead() {
    let mut w = World::new();
    let e = env(&mut w, "s.k", 10521);
    let client = top_caller(&mut w, "s.client5", 10522);
    let (sid, _host) = start_and_run(&mut w, &e, &client, START_STICKY);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(11), 0)).unwrap();
    w.settle_services(START_STICKY);
    w.pm.stop_service(w.t, Some(client.proc), e.intent.clone(), 0, 10522, client.pid).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ServiceConnected { conn, dead: true, binder: None, .. } if *conn == ConnHandle(11))));
    w.app_run_service_callbacks(&fx, START_STICKY);
    w.fx();
    // the dead connection record outlives the service until the client unbinds
    assert!(w.pm.service(sid).is_some());
    assert!(w.pm.unbind_service(w.t, ConnHandle(11)));
    w.fx();
    assert!(w.pm.service(sid).is_none());
}

#[test]
fn sticky_service_is_restarted_after_one_second_with_a_null_intent() {
    let mut w = World::new();
    let e = env(&mut w, "s.l", 10523);
    let caller = top_caller(&mut w, "s.caller6", 10524);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let s = w.pm.service(sid).unwrap();
    assert!(s.start_requested && s.app.is_none());
    assert_eq!((s.restart_delay, s.next_restart_time), (1000, w.t + 1000));
    assert_eq!(w.pm.restarting_services(), &[sid]);
    assert!(w.advance(999).iter().all(|e| !matches!(e, Effect::StartProcess(_))));
    let fx = w.advance(1);
    assert_eq!(start_requests(&fx).len(), 1, "restart brings the process up again");
    assert_eq!(start_requests(&fx)[0].process_name, "s.l");
    assert_ne!(start_requests(&fx)[0].proc, host, "the dead record is gone; the restart creates a new one");
}

#[test]
fn restart_creates_the_service_again_and_redelivers_a_null_intent() {
    let mut w = World::new();
    let e = env(&mut w, "s.m", 10525);
    let caller = top_caller(&mut w, "s.caller7", 10526);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let fx = w.advance(1000);
    let host2 = start_requests(&fx)[0].proc;
    w.boot_pending(host2);
    let fx = w.settle_services(START_STICKY);
    let args = all(&fx, |e| if let Effect::ScheduleServiceArgs { args, .. } = e { Some(args.clone()) } else { None });
    assert_eq!(args.len(), 1);
    assert!(args[0][0].intent.is_none(), "sticky restart: onStartCommand(null)");
    assert!(w.pm.restarting_services().is_empty());
    assert!(w.pm.service(sid).unwrap().app.is_some());
}

#[test]
fn restart_backoff_grows_by_four_and_resets_after_a_long_run() {
    let mut w = World::new();
    let e = env(&mut w, "s.n", 10527);
    let caller = top_caller(&mut w, "s.caller8", 10528);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let mut host = host;
    let mut delays = Vec::new();
    for _ in 0..3 {
        let pid = w.pm.process(host).unwrap().pid;
        w.pm.process_died(w.t, pid);
        w.fx();
        let d = w.pm.service(sid).unwrap().restart_delay;
        delays.push(d);
        let fx = w.advance(d);
        host = start_requests(&fx)[0].proc;
        w.boot_pending(host);
        w.settle_services(START_STICKY);
    }
    assert_eq!(delays, vec![1000, 4000, 16000]);
    // the service then runs longer than SERVICE_RESET_RUN_DURATION: next failure starts over
    w.advance(61_000);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    assert_eq!(w.pm.service(sid).unwrap().restart_delay, 1000);
}

#[test]
fn not_sticky_service_is_not_restarted() {
    let mut w = World::new();
    let e = env(&mut w, "s.o", 10529);
    let caller = top_caller(&mut w, "s.caller9", 10530);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_NOT_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    assert!(w.pm.service(sid).is_none());
    assert!(w.pm.restarting_services().is_empty());
    assert!(w.advance(60_000).iter().all(|e| !matches!(e, Effect::StartProcess(_))));
}

#[test]
fn redeliver_intent_service_gets_its_intent_back_with_the_redelivery_flag() {
    let mut w = World::new();
    let e = env(&mut w, "s.p", 10531);
    let caller = top_caller(&mut w, "s.caller10", 10532);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_REDELIVER_INTENT);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let s = w.pm.service(sid).unwrap();
    assert_eq!(s.pending_starts.len(), 1);
    assert_eq!(s.pending_starts[0].intent.as_ref().unwrap().key, e.intent.key);
    let d = s.restart_delay;
    let fx = w.advance(d);
    let host2 = start_requests(&fx)[0].proc;
    w.boot_pending(host2);
    let fx = w.settle_services(START_REDELIVER_INTENT);
    let args = first(&fx, |e| if let Effect::ScheduleServiceArgs { args, .. } = e { Some(args.clone()) } else { None }).unwrap();
    assert_eq!(args[0].flags & START_FLAG_REDELIVERY, START_FLAG_REDELIVERY);
    assert_eq!(args[0].intent.as_ref().unwrap().key, e.intent.key);
}

#[test]
fn start_sticky_compatibility_does_not_redeliver_a_null_intent() {
    let mut w = World::new();
    let e = env(&mut w, "s.q", 10533);
    let caller = top_caller(&mut w, "s.caller11", 10534);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY_COMPATIBILITY);
    assert!(!w.pm.service(sid).unwrap().call_start);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let fx = w.advance(1000);
    let host2 = start_requests(&fx)[0].proc;
    w.boot_pending(host2);
    let fx = w.settle_services(START_STICKY_COMPATIBILITY);
    assert!(!has(&fx, |e| matches!(e, Effect::ScheduleServiceArgs { .. })));
}

#[test]
fn auto_create_bound_service_is_restarted_and_rebound_when_its_process_dies() {
    let mut w = World::new();
    let e = env(&mut w, "s.r", 10535);
    let client = top_caller(&mut w, "s.client6", 10536);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(20), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("s.r", 10535).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&e.intent);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    let fx = w.fx();
    assert!(!has(&fx, |e| matches!(e, Effect::ServiceConnected { dead: true, .. })), "the client keeps its connection");
    assert_eq!(w.pm.restarting_services(), &[sid]);
    let fx = w.advance(1000);
    let host2 = start_requests(&fx)[0].proc;
    w.boot_pending(host2);
    w.settle_services(START_STICKY);
    // published again -> connected again
    let connected = count(&w.log, |e| matches!(e, Effect::ServiceConnected { conn, dead: false, .. } if *conn == ConnHandle(20)));
    assert_eq!(connected, 2);
}

#[test]
fn client_death_unbinds_and_destroys_auto_create_services() {
    let mut w = World::new();
    let e = env(&mut w, "s.s", 10537);
    let client = top_caller(&mut w, "s.client7", 10538);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(21), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("s.s", 10537).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&e.intent);
    w.pm.process_died(w.t, client.pid);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleUnbindService { .. })));
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleStopService { service, .. } if *service == sid)));
    assert!(w.pm.service(sid).unwrap().connections.is_empty());
}

#[test]
fn service_callback_timeout_is_an_anr_after_twenty_seconds_for_foreground_callers() {
    let mut w = World::new();
    let e = env(&mut w, "s.t", 10539);
    let caller = top_caller(&mut w, "s.caller12", 10540);
    let sid = w.start_service_ok(Some(caller.proc), &e.intent, 10540, caller.pid);
    let host = w.pm.find_process("s.t", 10539).unwrap();
    w.boot_pending(host);
    // the app never answers onCreate
    assert!(w.advance(19_999).iter().all(|e| !matches!(e, Effect::AppNotResponding { .. })));
    let fx = w.advance(1);
    let anr = first(&fx, |e| if let Effect::AppNotResponding { kind, proc, .. } = e { Some((kind.clone(), *proc)) } else { None }).unwrap();
    assert_eq!(anr.1, host);
    assert!(matches!(anr.0, AnrKind::ServiceExec { ref service, .. } if service.class == "s.t.Svc"));
    let _ = sid;
}

#[test]
fn background_callers_get_two_hundred_seconds() {
    let mut w = World::new();
    let e = env(&mut w, "s.u", 10541);
    let caller = w.boot(&w.app("s.caller13", 10542)); // cached: SCHED_GROUP_BACKGROUND
    w.start_service_ok(Some(caller.proc), &e.intent, 10542, caller.pid);
    let host = w.pm.find_process("s.u", 10541).unwrap();
    w.boot_pending(host);
    assert!(w.advance_stepped(199_999, 10_000).iter().all(|e| !matches!(e, Effect::AppNotResponding { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::AppNotResponding { kind: AnrKind::ServiceExec { .. }, .. })));
}

#[test]
fn answering_in_time_disarms_the_service_timeout() {
    let mut w = World::new();
    let e = env(&mut w, "s.v", 10543);
    let caller = top_caller(&mut w, "s.caller14", 10544);
    start_and_run(&mut w, &e, &caller, START_STICKY);
    let fx = w.advance(300_000);
    assert!(!has(&fx, |e| matches!(e, Effect::AppNotResponding { .. })));
}

// ---------------- foreground services ----------------

fn fg_env(w: &mut World, pkg: &str, uid: Uid, manifest_type: i32, target: i32) -> Env {
    let mut app = w.app(pkg, uid);
    app.target_sdk_version = target;
    w.db.lock().unwrap().bg_exempt.insert(uid);
    let intent = w.add_service(&app, &format!("{}.Fgs", pkg), |s| s.foreground_service_type = manifest_type);
    Env { app, intent }
}

fn start_fgs(w: &mut World, e: &Env, caller: &Booted) -> (ServiceId, ProcId) {
    let mut req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), caller.uid, caller.pid, "c");
    req.require_foreground = true;
    let o = w.pm.start_service(w.t, req).unwrap();
    assert!(matches!(o, StartServiceOutcome::Started(_)), "{:?}", o);
    w.fx();
    let host = w.pm.find_process(&e.app.process_name, e.app.uid).unwrap();
    if w.pm.process(host).unwrap().thread.is_none() {
        w.boot_pending(host);
    }
    w.settle_services(START_STICKY);
    (w.find_service(&e.intent), host)
}

#[test]
fn start_foreground_service_then_start_foreground_posts_the_notification() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.a", 10600, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller", 10601);
    let (sid, host) = start_fgs(&mut w, &e, &caller);
    assert!(w.pm.service(sid).unwrap().fg_required);
    w.advance(5_000);
    w.pm.set_service_foreground(w.t, sid, 42, Some(NotificationRef(9)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::PostForegroundNotification { id: 42, notification: NotificationRef(9), fgs_type, .. } if *fgs_type == FOREGROUND_SERVICE_TYPE_DATA_SYNC)));
    let s = w.pm.service(sid).unwrap();
    assert!(s.is_foreground && !s.fg_required && !s.fg_waiting);
    assert_eq!(w.pm.foreground_service_type(sid), FOREGROUND_SERVICE_TYPE_DATA_SYNC);
    // no crash / stop at the old deadline
    let fx = w.advance(60_000);
    assert!(!has(&fx, |e| matches!(e, Effect::ScheduleCrash { .. } | Effect::ScheduleStopService { .. })));
    assert_eq!(w.pm.process(host).unwrap().services.reported_fgs_types, Some(FOREGROUND_SERVICE_TYPE_DATA_SYNC));
}

#[test]
fn missing_start_foreground_stops_the_service_and_crashes_the_app() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.b", 10602, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller2", 10603);
    let (sid, host) = start_fgs(&mut w, &e, &caller);
    let thread = w.pm.process(host).unwrap().thread.unwrap();
    assert!(w.advance(29_999).is_empty());
    let fx = w.advance(1);
    let crash = first(&fx, |e| if let Effect::ScheduleCrash { thread, type_id, message, .. } = e { Some((*thread, *type_id, message.clone())) } else { None }).unwrap();
    assert_eq!(crash.0, thread);
    assert_eq!(crash.1, CRASH_TYPE_FOREGROUND_SERVICE_DID_NOT_START_IN_TIME);
    assert!(crash.2.contains("did not then call Service.startForeground()"));
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleStopService { service, .. } if *service == sid)));
    // 10 s later the (still alive) process is reported not responding
    assert!(w.advance(9_999).iter().all(|e| !matches!(e, Effect::AppNotResponding { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::AppNotResponding { kind: AnrKind::ServiceStartForeground { .. }, .. })));
}

#[test]
fn start_foreground_service_from_the_background_is_refused_for_s_plus_apps() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.c", 10604, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = w.boot(&w.app("g.bgcaller", 10605)); // cached, no BFSL
    let mut req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), 10605, caller.pid, "g.bgcaller");
    req.require_foreground = true;
    match w.pm.start_service(w.t, req.clone()) {
        Err(ProcError::ForegroundServiceStartNotAllowed(m)) => assert!(m.contains("mAllowStartForeground false")),
        other => panic!("{:?}", other),
    }
    assert!(w.pm.find_service(&ComponentName::new("g.c", "g.c.Fgs"), 0).is_none(), "no service record left behind");
    // an allowlisted uid may
    w.db.lock().unwrap().fgs_allowlist.insert(10605);
    assert!(matches!(w.pm.start_service(w.t, req.clone()), Ok(StartServiceOutcome::Started(_))));
}

#[test]
fn permission_for_background_fgs_start_and_system_callers_are_allowed() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.d", 10606, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = w.boot(&w.app("g.bgcaller2", 10607));
    w.grant("android.permission.START_FOREGROUND_SERVICES_FROM_BACKGROUND", 10607);
    let mut req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), 10607, caller.pid, "g");
    req.require_foreground = true;
    assert!(matches!(w.pm.start_service(w.t, req), Ok(StartServiceOutcome::Started(_))));
    let mut w = World::new();
    let e = fg_env(&mut w, "g.d2", 10606, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let mut req = StartServiceRequest::new(None, e.intent.clone(), SYSTEM_UID, 1, "android");
    req.require_foreground = true;
    assert!(matches!(w.pm.start_service(w.t, req), Ok(StartServiceOutcome::Started(_))));
}

#[test]
fn pre_s_callers_are_not_subject_to_the_background_fgs_restriction() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.e", 10608, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let mut app = w.app("g.old", 10609);
    app.target_sdk_version = 30;
    let caller = w.boot(&app);
    let mut req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), 10609, caller.pid, "g.old");
    req.require_foreground = true;
    assert!(matches!(w.pm.start_service(w.t, req), Ok(StartServiceOutcome::Started(_))));
}

#[test]
fn start_foreground_type_must_be_a_subset_of_the_manifest_type() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.f", 10610, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller3", 10611);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    let r = w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_LOCATION);
    match r {
        Err(ProcError::IllegalArgument(m)) => assert!(m.contains("is not a subset of foregroundServiceType attribute")),
        other => panic!("{:?}", other),
    }
    // MANIFEST (-1) means "use the manifest's type"
    w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_MANIFEST).unwrap();
    assert_eq!(w.pm.foreground_service_type(sid), FOREGROUND_SERVICE_TYPE_DATA_SYNC);
}

#[test]
fn start_foreground_without_a_type_is_rejected_for_u_plus_apps() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.g", 10612, FOREGROUND_SERVICE_TYPE_NONE, 36);
    let caller = top_caller(&mut w, "g.caller4", 10613);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    let r = w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_MANIFEST);
    assert!(matches!(r, Err(ProcError::MissingForegroundServiceType(_))), "{:?}", r);
    // pre-U apps may omit it
    let mut w = World::new();
    let e = fg_env(&mut w, "g.g2", 10612, FOREGROUND_SERVICE_TYPE_NONE, 33);
    let caller = top_caller(&mut w, "g.caller4b", 10613);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    assert!(w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_MANIFEST).is_ok());
}

#[test]
fn start_foreground_type_permission_is_enforced_for_u_plus_apps() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.h", 10614, FOREGROUND_SERVICE_TYPE_CAMERA, 36);
    let caller = top_caller(&mut w, "g.caller5", 10615);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    w.revoke_all("android.permission.FOREGROUND_SERVICE_CAMERA");
    let r = w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_CAMERA);
    match r {
        Err(ProcError::Security(m)) => assert!(m.contains("FOREGROUND_SERVICE_CAMERA") && m.contains("camera"), "{}", m),
        other => panic!("{:?}", other),
    }
}

#[test]
fn start_foreground_needs_the_foreground_service_permission_and_a_notification() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.i", 10616, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller6", 10617);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    assert!(matches!(w.pm.set_service_foreground(w.t, sid, 1, None, 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC), Err(ProcError::IllegalArgument(_))));
    w.revoke_all("android.permission.FOREGROUND_SERVICE");
    assert!(matches!(
        w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC),
        Err(ProcError::Security(_))
    ));
}

#[test]
fn stop_foreground_can_remove_or_detach_the_notification() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.j", 10618, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller7", 10619);
    let (sid, host) = start_fgs(&mut w, &e, &caller);
    w.pm.set_service_foreground(w.t, sid, 5, Some(NotificationRef(5)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    w.pm.set_service_foreground(w.t, sid, 0, None, STOP_FOREGROUND_REMOVE, 0).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::CancelForegroundNotification { id: 5, .. })));
    assert!(has(&fx, |e| matches!(e, Effect::ForegroundServicesChanged { .. })));
    assert!(!w.pm.service(sid).unwrap().is_foreground);
    assert_eq!(w.pm.process(host).unwrap().services.reported_fgs_types, None);
    // startForeground again, then stopForeground(DETACH): the notification stays, the service is no longer fg
    w.pm.set_service_foreground(w.t, sid, 6, Some(NotificationRef(6)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    w.pm.set_service_foreground(w.t, sid, 0, None, STOP_FOREGROUND_DETACH, 0).unwrap();
    let fx = w.fx();
    assert!(!has(&fx, |e| matches!(e, Effect::CancelForegroundNotification { .. })));
    assert_eq!(w.pm.service(sid).unwrap().foreground_id, 0);
}

#[test]
fn stopping_a_foreground_service_cancels_its_notification() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.k", 10620, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller8", 10621);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    w.pm.set_service_foreground(w.t, sid, 8, Some(NotificationRef(8)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    w.pm.stop_service(w.t, Some(caller.proc), e.intent.clone(), 0, 10621, caller.pid).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::CancelForegroundNotification { id: 8, .. })));
}

#[test]
fn short_service_requires_the_service_to_be_started() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.l", 10622, FOREGROUND_SERVICE_TYPE_SHORT_SERVICE, 36);
    let client = top_caller(&mut w, "g.client", 10623);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(1), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("g.l", 10622).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&e.intent);
    let r = w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_SHORT_SERVICE);
    assert!(matches!(r, Err(ProcError::StartForegroundCalledOnStoppedService(_))), "{:?}", r);
}

#[test]
fn ignored_start_foreground_app_op_silently_does_not_start_foreground() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.m", 10624, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller9", 10625);
    let (sid, _) = start_fgs(&mut w, &e, &caller);
    w.db.lock().unwrap().start_fg_op_mode = 1;
    w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    assert!(!w.pm.service(sid).unwrap().is_foreground);
    // an app-op error is a SecurityException
    w.db.lock().unwrap().start_fg_op_mode = 2;
    assert!(matches!(
        w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC),
        Err(ProcError::Security(_))
    ));
}

#[test]
fn start_foreground_service_with_ignored_op_degrades_to_a_plain_start() {
    let mut w = World::new();
    let e = fg_env(&mut w, "g.n", 10626, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "g.caller10", 10627);
    w.db.lock().unwrap().start_fg_op_mode = 1;
    let mut req = StartServiceRequest::new(Some(caller.proc), e.intent.clone(), 10627, caller.pid, "c");
    req.require_foreground = true;
    // the uid is not active: the (now plain) start is checked against the background rules and
    // silently dropped (forceSilentAbort)
    w.db.lock().unwrap().bg_exempt.clear();
    assert_eq!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Null);
}

// ---------------- background check ----------------

#[test]
fn background_start_of_an_idle_app_is_refused() {
    let mut w = World::new();
    let app = w.app("b.a", 10700);
    let intent = w.add_service(&app, "b.a.Svc", |_| {});
    let caller = top_caller(&mut w, "b.caller", 10701);
    let req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10701, caller.pid, "b.caller");
    let o = w.pm.start_service(w.t, req).unwrap();
    assert_eq!(o, StartServiceOutcome::IllegalState("app is in background uid 10700".into()));
    assert!(w.pm.find_service(&ComponentName::new("b.a", "b.a.Svc"), 0).is_none());
    assert!(start_requests(&w.fx()).is_empty());
}

#[test]
fn a_system_bind_start_skips_the_background_check() {
    // the job scheduler's stand-in start (bindServiceAsUser of an app in the background): not refused with "app is in background"
    let mut w = World::new();
    let app = w.app("b.sys", 10730);
    let intent = w.add_service(&app, "b.sys.Svc", |_| {});
    let caller = top_caller(&mut w, "b.caller3", 10731);
    let mut req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10731, caller.pid, "b.caller3");
    req.system_bind = true;
    let o = w.pm.start_service(w.t, req).unwrap();
    assert!(matches!(o, StartServiceOutcome::Started(_)), "{:?}", o);
}

#[test]
fn exemptions_let_background_starts_through() {
    for how in 0..4 {
        let mut w = World::new();
        let app = w.app("b.b", 10702);
        let intent = w.add_service(&app, "b.b.Svc", |_| {});
        let caller = top_caller(&mut w, "b.caller2", 10703);
        match how {
            0 => {
                w.db.lock().unwrap().bg_exempt.insert(10702);
            }
            1 => {
                w.db.lock().unwrap().persistent_pkgs.insert("b.b".into());
            }
            2 => w.pm.set_pending_top_uid(w.t, 10702, true),
            _ => {
                // the target app is already active (a foreground process)
                let b = w.boot(&app);
                w.top(Some(b.proc));
            }
        }
        let req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10703, caller.pid, "b.caller2");
        let o = w.pm.start_service(w.t, req).unwrap();
        assert!(matches!(o, StartServiceOutcome::Started(_)), "case {}: {:?}", how, o);
    }
}

#[test]
fn legacy_apps_follow_the_run_in_background_app_op() {
    // target < O: appop RUN_IN_BACKGROUND ignored -> DELAYED: allowed only for foreground callers
    let mut w = World::new();
    let mut app = w.app("b.legacy", 10704);
    app.target_sdk_version = 23;
    let intent = w.add_service(&app, "b.legacy.Svc", |_| {});
    w.db.lock().unwrap().run_in_background_mode = 1;
    let fg = top_caller(&mut w, "b.fgcaller", 10705);
    let bg = w.boot(&w.app("b.bgcaller", 10706));
    let req = StartServiceRequest::new(Some(bg.proc), intent.clone(), 10706, bg.pid, "b.bgcaller");
    assert_eq!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Null);
    let req = StartServiceRequest::new(Some(fg.proc), intent.clone(), 10705, fg.pid, "b.fgcaller");
    assert!(matches!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Started(_)));
    // appop allowed -> normal
    let mut w = World::new();
    let mut app = w.app("b.legacy2", 10707);
    app.target_sdk_version = 23;
    let intent = w.add_service(&app, "b.legacy2.Svc", |_| {});
    let bg = w.boot(&w.app("b.bgcaller2", 10708));
    let req = StartServiceRequest::new(Some(bg.proc), intent.clone(), 10708, bg.pid, "b.bgcaller2");
    assert!(matches!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Started(_)));
}

#[test]
fn idle_uid_stops_its_started_services_after_the_settle_time() {
    let mut w = World::new();
    let e = env(&mut w, "b.idle", 10709);
    let caller = top_caller(&mut w, "b.caller3", 10710);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    // the caller goes away; the service's uid is background
    w.db.lock().unwrap().bg_exempt.remove(&10709);
    assert!(w.advance(59_999).iter().all(|e| !matches!(e, Effect::ScheduleStopService { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleStopService { service, .. } if *service == sid)), "{:?}", fx);
    assert!(has(&fx, |e| matches!(e, Effect::UidChanged(u) if u.uid == 10709 && u.change & UID_CHANGE_IDLE != 0)));
    assert!(w.pm.uid_record(10709).unwrap().idle);
    let _ = host;
}

// ---------------- permissions & flags ----------------

#[test]
fn unexported_services_are_private_to_their_uid() {
    let mut w = World::new();
    let app = w.app("p.a", 10800);
    let intent = w.add_service(&app, "p.a.Priv", |s| s.exported = false);
    w.db.lock().unwrap().bg_exempt.insert(10800);
    let other = top_caller(&mut w, "p.other", 10801);
    let req = StartServiceRequest::new(Some(other.proc), intent.clone(), 10801, other.pid, "p.other");
    assert_eq!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::SecurityException("private to package".into()));
    assert_eq!(w.pm.bind_service(w.t, bind_req_for(&other, &intent, 1, 0)).unwrap(), BindOutcome::PermissionDenied);
    // same uid is fine
    let own = w.boot(&app);
    let req = StartServiceRequest::new(Some(own.proc), intent.clone(), 10800, own.pid, "p.a");
    assert!(matches!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Started(_)));
}

fn bind_req_for(client: &Booted, intent: &IntentRef, conn: u64, flags: u64) -> BindServiceRequest {
    BindServiceRequest {
        caller: client.proc,
        intent: intent.clone(),
        connection: ConnHandle(conn),
        flags,
        instance_name: None,
        calling_package: "x".into(),
        calling_pid: client.pid,
        calling_uid: client.uid,
        user: 0,
        activity_visible: false,
        from_background: false,
    }
}

#[test]
fn service_permission_is_checked_against_the_caller() {
    let mut w = World::new();
    let app = w.app("p.b", 10802);
    let intent = w.add_service(&app, "p.b.Guarded", |s| s.permission = Some("p.b.permission.USE".into()));
    w.db.lock().unwrap().bg_exempt.insert(10802);
    let caller = top_caller(&mut w, "p.caller", 10803);
    let req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10803, caller.pid, "p.caller");
    assert_eq!(w.pm.start_service(w.t, req.clone()).unwrap(), StartServiceOutcome::SecurityException("p.b.permission.USE".into()));
    w.grant("p.b.permission.USE", 10803);
    assert!(matches!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Started(_)));
}

#[test]
fn unknown_services_resolve_to_null_and_zero() {
    let mut w = World::new();
    let caller = top_caller(&mut w, "p.caller2", 10804);
    let intent = IntentRef::new("svc:does/not/exist", 0);
    let req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10804, caller.pid, "p.caller2");
    assert_eq!(w.pm.start_service(w.t, req).unwrap(), StartServiceOutcome::Null);
    assert_eq!(w.pm.bind_service(w.t, bind_req_for(&caller, &intent, 1, BIND_AUTO_CREATE)).unwrap(), BindOutcome::NotFound);
    assert_eq!(w.pm.stop_service(w.t, Some(caller.proc), intent, 0, 10804, caller.pid).unwrap(), 0);
}

#[test]
fn privileged_bind_flags_require_a_system_caller_or_permission() {
    let mut w = World::new();
    let e = env(&mut w, "p.c", 10805);
    let client = top_caller(&mut w, "p.client", 10806);
    for flag in [BIND_SCHEDULE_LIKE_TOP_APP, BIND_ALLOW_WHITELIST_MANAGEMENT, BIND_ALMOST_PERCEPTIBLE, BIND_ALLOW_FREEZE] {
        let r = w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(1), BIND_AUTO_CREATE | flag));
        assert!(matches!(r, Err(ProcError::Security(_))), "flag {:#x}: {:?}", flag, r);
    }
    let r = w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(1), BIND_TREAT_LIKE_ACTIVITY));
    assert!(matches!(r, Err(ProcError::Security(_))));
    w.grant("android.permission.MANAGE_ACTIVITY_TASKS", 10806);
    assert_eq!(w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(2), BIND_TREAT_LIKE_ACTIVITY)).unwrap(), BindOutcome::Bound);
    // a system client may use the privileged flags
    let sys = w.boot(&w.app("android", SYSTEM_UID));
    assert_eq!(
        w.pm.bind_service(w.t, bind_req(&sys, &e, ConnHandle(3), BIND_AUTO_CREATE | BIND_SCHEDULE_LIKE_TOP_APP)).unwrap(),
        BindOutcome::Bound
    );
}

#[test]
fn connections_per_process_are_limited() {
    let mut cfg = Config::default();
    cfg.max_service_connections_per_process = 2;
    let mut w = World::with_config(cfg);
    let e = env(&mut w, "p.d", 10807);
    let client = top_caller(&mut w, "p.client2", 10808);
    assert_eq!(w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(1), 0)).unwrap(), BindOutcome::Bound);
    assert_eq!(w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(2), 0)).unwrap(), BindOutcome::Bound);
    assert_eq!(w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(3), 0)).unwrap(), BindOutcome::NotFound);
}

#[test]
fn invalid_tokens_and_start_results_are_rejected() {
    let mut w = World::new();
    assert!(matches!(w.pm.publish_service(w.t, ServiceId(99), BindingId(1), None), Err(ProcError::IllegalArgument(_))));
    assert!(matches!(w.pm.service_done_executing(w.t, ServiceId(99), 0, 0, 0), Err(ProcError::IllegalArgument(_))));
    let e = env(&mut w, "p.e", 10809);
    let caller = top_caller(&mut w, "p.caller3", 10810);
    let (sid, _) = start_and_run(&mut w, &e, &caller, START_STICKY);
    w.start_service_ok(Some(caller.proc), &e.intent, 10810, caller.pid);
    let r = w.pm.service_done_executing(w.t, sid, SERVICE_DONE_EXECUTING_START, 2, 77);
    assert!(matches!(r, Err(ProcError::IllegalArgument(m)) if m.contains("Unknown service start result")));
}

// ---------------- processes and services ----------------

#[test]
fn isolated_services_run_in_their_own_isolated_process() {
    let mut w = World::new();
    let app = w.app("i.a", 10900);
    let intent = w.add_service(&app, "i.a.Iso", |s| s.flags |= SERVICE_FLAG_ISOLATED_PROCESS);
    w.db.lock().unwrap().bg_exempt.insert(10900);
    let caller = top_caller(&mut w, "i.caller", 10901);
    w.start_service_ok(Some(caller.proc), &intent, 10901, caller.pid);
    let fx = w.log.clone();
    let sreq = start_requests(&fx).pop().unwrap();
    assert!(sreq.isolated && sreq.uid == 99_000);
    let sid = w.find_service(&intent);
    assert_eq!(w.pm.service(sid).unwrap().isolation_host_proc, Some(sreq.proc));
    w.boot_pending(sreq.proc);
    w.settle_services(START_STICKY);
    assert_eq!(w.pm.service(sid).unwrap().app, Some(sreq.proc));
    // stopping the only service of an isolated process frees it for good
    w.pm.stop_service(w.t, Some(caller.proc), intent.clone(), 0, 10901, caller.pid).unwrap();
    w.settle_services(START_STICKY);
    w.advance(1);
    assert!(has(&w.log, |e| matches!(e, Effect::KillProcess(k) if k.description == "isolated not needed")));
}

#[test]
fn isolated_services_of_the_webview_package_come_from_the_webview_zygote() {
    // `ActiveServices.bringUpServiceLocked`: `WebViewZygote.isMultiprocessEnabled() && serviceInfo.packageName == WebViewZygote.getPackageName()`
    let mut w = World::new();
    let app = w.app("wv.pkg", 10910);
    let i0 = w.add_service(&app, "wv.pkg.Sandboxed0", |s| s.flags |= SERVICE_FLAG_ISOLATED_PROCESS);
    let i1 = w.add_service(&app, "wv.pkg.Sandboxed1", |s| s.flags |= SERVICE_FLAG_ISOLATED_PROCESS);
    w.db.lock().unwrap().bg_exempt.insert(10910);
    let caller = top_caller(&mut w, "wv.client", 10911);
    w.start_service_ok(Some(caller.proc), &i0, 10911, caller.pid);
    let first = start_requests(&w.log).pop().unwrap();
    assert_eq!(first.zygote, ZygoteKind::Regular, "no WebView zygote yet: the regular zygote forks it");
    w.pm.set_webview_zygote_package(Some("wv.pkg".into()));
    w.start_service_ok(Some(caller.proc), &i1, 10911, caller.pid);
    let req = start_requests(&w.log).pop().unwrap();
    assert_eq!(req.zygote, ZygoteKind::Webview);
    assert!(req.isolated && req.uid >= 99_000 && req.proc != first.proc);
}

#[test]
fn failed_process_start_brings_the_waiting_service_down() {
    let mut w = World::new();
    let e = env(&mut w, "x.a", 11000);
    let client = top_caller(&mut w, "x.client", 11001);
    w.pm.bind_service(w.t, bind_req(&client, &e, ConnHandle(1), BIND_AUTO_CREATE)).unwrap();
    let host = w.pm.find_process("x.a", 11000).unwrap();
    let seq = w.pm.process(host).unwrap().start_seq;
    w.fx();
    w.pm.process_start_failed(w.t, seq, "no zygote");
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ServiceConnected { conn, dead: true, .. } if *conn == ConnHandle(1))));
    assert!(w.pm.pending_services().is_empty());
}

#[test]
fn start_timeout_of_the_host_process_brings_the_service_down() {
    let mut w = World::new();
    let e = env(&mut w, "x.b", 11002);
    let caller = top_caller(&mut w, "x.caller", 11003);
    let sid = w.start_service_ok(Some(caller.proc), &e.intent, 11003, caller.pid);
    let host = w.pm.find_process("x.b", 11002).unwrap();
    w.zygote_fork(host);
    w.advance(10_000);
    assert!(w.pm.service(sid).is_none());
    assert!(w.pm.pending_services().is_empty());
    assert!(w.pm.restarting_services().is_empty());
}

#[test]
fn a_restart_waiting_for_its_delay_runs_as_soon_as_the_process_comes_up() {
    let mut w = World::new();
    let e = env(&mut w, "x.c", 11004);
    let other = w.add_service(&e.app, "x.c.Other", |_| {});
    let caller = top_caller(&mut w, "x.caller2", 11005);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    assert_eq!(w.pm.restarting_services(), &[sid]);
    // another component of the same process brings the process up before the delay is over
    w.start_service_ok(Some(caller.proc), &other, 11005, caller.pid);
    let host2 = w.pm.find_process("x.c", 11004).unwrap();
    w.boot_pending(host2);
    let fx = w.settle_services(START_STICKY);
    assert!(w.pm.restarting_services().is_empty());
    assert_eq!(w.pm.service(sid).unwrap().app, Some(host2));
    assert!(count(&fx, |e| matches!(e, Effect::ScheduleCreateService { .. })) >= 2);
}

#[test]
fn explicit_start_during_a_pending_restart_cancels_the_backoff() {
    let mut w = World::new();
    let e = env(&mut w, "x.d", 11006);
    let caller = top_caller(&mut w, "x.caller3", 11007);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    assert_eq!(w.pm.restarting_services(), &[sid]);
    // someone else starts it explicitly: no waiting for the delay, counters reset
    w.start_service_ok(Some(caller.proc), &e.intent, 11007, caller.pid);
    assert!(w.pm.restarting_services().is_empty());
    assert_eq!(w.pm.service(sid).unwrap().restart_delay, 0);
    assert!(w.pm.pending_services().contains(&sid));
}

#[test]
fn simultaneous_restarts_are_spaced_apart() {
    let mut w = World::new();
    let e = env(&mut w, "x.e", 11008);
    let second = w.add_service(&e.app, "x.e.Second", |_| {});
    let caller = top_caller(&mut w, "x.caller4", 11009);
    let (s1, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    let s2 = w.start_service_ok(Some(caller.proc), &second, 11009, caller.pid);
    w.settle_services(START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let t1 = w.pm.service(s1).unwrap().next_restart_time;
    let t2 = w.pm.service(s2).unwrap().next_restart_time;
    let (lo, hi) = if t1 < t2 { (t1, t2) } else { (t2, t1) };
    assert_eq!(lo, w.t + 1000);
    assert_eq!(hi - lo, 10_000, "SERVICE_MIN_RESTART_TIME_BETWEEN");
    assert_eq!(w.pm.restarting_services().len(), 2);
}

#[test]
fn services_of_persistent_apps_restart_without_backoff() {
    let mut w = World::new();
    let mut app = w.app("x.f", 11010);
    app.flags |= APP_FLAG_PERSISTENT;
    let intent = w.add_service(&app, "x.f.Svc", |_| {});
    w.db.lock().unwrap().bg_exempt.insert(11010);
    let caller = top_caller(&mut w, "x.caller5", 11011);
    let sid = w.start_service_ok(Some(caller.proc), &intent, 11011, caller.pid);
    let host = w.pm.find_process("x.f", 11010).unwrap();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    let s = w.pm.service(sid).unwrap();
    assert_eq!((s.restart_delay, s.next_restart_time), (0, w.t));
}

#[test]
fn crash_loop_of_a_bound_service_stops_the_restarts() {
    let mut w = World::new();
    let e = env(&mut w, "x.g", 11012);
    let caller = top_caller(&mut w, "x.caller6", 11013);
    let (sid, host) = start_and_run(&mut w, &e, &caller, START_STICKY);
    w.pm.services_mut_for_test(sid).crash_count = 16; // BOUND_SERVICE_MAX_CRASH_RETRY
    let pid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, pid);
    w.fx();
    assert!(w.pm.service(sid).is_none(), "stopped, not restarted");
    assert!(w.pm.restarting_services().is_empty());
}

impl ProcessManager {
    pub fn services_mut_for_test(&mut self, id: ServiceId) -> &mut ServiceRecord {
        self.services.get_mut(&id).unwrap()
    }
}

#[test]
fn crash_of_a_process_with_a_running_foreground_service_allows_a_restart() {
    let mut w = World::new();
    let e = fg_env(&mut w, "x.h", 11014, FOREGROUND_SERVICE_TYPE_DATA_SYNC, 36);
    let caller = top_caller(&mut w, "x.caller7", 11015);
    let (sid, host) = start_fgs(&mut w, &e, &caller);
    w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    let o = w.pm.app_crashed(w.t, host, "boom", "stack");
    assert_eq!(o, CrashOutcome { bad: false, try_again: true });
    assert_eq!(w.pm.service(sid).unwrap().crash_count, 1);
}

#[test]
fn killed_process_with_pending_service_start_then_attach_still_creates_it() {
    // the service was requested while the process was starting; finishAttach handles it
    let mut w = World::new();
    let e = env(&mut w, "x.i", 11016);
    let caller = top_caller(&mut w, "x.caller8", 11017);
    let host = w.start(&e.app);
    let pid = w.zygote_fork(host);
    w.start_service_ok(Some(caller.proc), &e.intent, 11017, caller.pid);
    assert!(!has(&w.log, |e| matches!(e, Effect::ScheduleCreateService { .. })));
    let seq = w.pm.process(host).unwrap().start_seq;
    w.pm.attach_application(w.t, pid, 11016, ThreadHandle(5), seq);
    w.fx();
    assert!(!has(&w.log, |e| matches!(e, Effect::ScheduleCreateService { .. })), "not before finishAttachApplication");
    w.pm.finish_attach_application(w.t, pid, 11016, seq);
    w.fx();
    assert!(has(&w.log, |e| matches!(e, Effect::ScheduleCreateService { .. })));
}

#[test]
fn service_instances_with_different_names_are_distinct_records() {
    let mut w = World::new();
    let e = env(&mut w, "x.j", 11018);
    let caller = top_caller(&mut w, "x.caller9", 11019);
    let mut r1 = bind_req(&caller, &e, ConnHandle(1), BIND_AUTO_CREATE);
    r1.instance_name = Some("one".into());
    let mut r2 = bind_req(&caller, &e, ConnHandle(2), BIND_AUTO_CREATE);
    r2.instance_name = Some("two".into());
    w.pm.bind_service(w.t, r1).unwrap();
    w.pm.bind_service(w.t, r2).unwrap();
    let names: Vec<String> = w.pm.all_services().map(|s| s.name.class.clone()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"x.j.Svc#one".to_string()) && names.contains(&"x.j.Svc#two".to_string()));
}
