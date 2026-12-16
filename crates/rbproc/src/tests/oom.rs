//! OomAdjuster scenarios: expected values are derived by hand from `OomAdjusterImpl.java`
//! (the comments name the rule); cached slots from `OomAdjuster.applyLruAdjust`.

use super::common::*;
use crate::oom::apply_bind_above_client_to_adj;
use crate::*;

fn bind(w: &mut World, client: &Booted, intent: &IntentRef, flags: u64) -> (ConnHandle, ProcId) {
    let conn = ConnHandle(w.handle());
    let req = BindServiceRequest {
        caller: client.proc,
        intent: intent.clone(),
        connection: conn,
        flags,
        instance_name: None,
        calling_package: "c.pkg".into(),
        calling_pid: client.pid,
        calling_uid: client.uid,
        user: 0,
        activity_visible: false,
        from_background: false,
    };
    let o = w.pm.bind_service(w.t, req).unwrap();
    assert_eq!(o, BindOutcome::Bound);
    let info = w.db.lock().unwrap().services.get(&intent.key).cloned().unwrap();
    let host = w.pm.find_process(&info.process_name, info.app.uid).expect("host process record");
    if w.pm.process(host).unwrap().thread.is_none() {
        w.fx();
        w.boot_pending(host);
    }
    w.settle_services(START_STICKY);
    (conn, host)
}

fn svc_app(w: &World, pkg: &str, uid: Uid) -> (AppInfo, IntentRef) {
    let app = w.app(pkg, uid);
    // The background check applies to the *target* app being idle; these tests are not about it.
    w.db.lock().unwrap().bg_exempt.insert(uid);
    let intent = w.add_service(&app, &format!("{}.Svc", pkg), |_| {});
    (app, intent)
}

#[test]
fn top_app_is_foreground_top_with_top_sched_group() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.top", 10200));
    w.top(Some(a.proc));
    assert_eq!(w.adj(a.proc), FOREGROUND_APP_ADJ);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_TOP);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_TOP_APP);
    let r = w.pm.process(a.proc).unwrap();
    assert_eq!(r.state.cur_capability & PROCESS_CAPABILITY_BFSL, PROCESS_CAPABILITY_BFSL);
    assert_eq!(r.state.adj_type, "top-activity");
    let fx = &w.log;
    assert!(has(fx, |e| matches!(e, Effect::SetOomAdj { pid, adj: 0, .. } if *pid == a.pid)));
    assert!(has(fx, |e| matches!(e, Effect::SetSchedGroup { pid, group: SCHED_GROUP_TOP_APP, .. } if *pid == a.pid)));
    assert!(has(fx, |e| matches!(e, Effect::ForegroundActivitiesChanged { foreground: true, .. })));
}

#[test]
fn top_app_with_screen_off_is_top_sleeping_background_group() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.sleep", 10201));
    w.top(Some(a.proc));
    w.pm.set_awake(w.t, false);
    w.fx();
    assert_eq!(w.adj(a.proc), FOREGROUND_APP_ADJ);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_TOP_SLEEPING);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_BACKGROUND);
}

#[test]
fn visible_non_top_activity_gets_visible_adj_by_task_layer() {
    let mut w = World::new();
    let top = w.boot(&w.app("o.top2", 10202));
    let vis = w.boot(&w.app("o.vis", 10203));
    w.top(Some(top.proc));
    w.activity_state(vis.proc, |a| {
        a.has_activities = true;
        a.visible = true;
        a.min_task_layer = 3;
    });
    // onVisibleActivity: adj VISIBLE_APP_ADJ + layer, procstate = cur top, sched at least DEFAULT
    assert_eq!(w.adj(vis.proc), VISIBLE_APP_ADJ + 3);
    assert_eq!(w.pstate(vis.proc), PROCESS_STATE_TOP);
    assert_eq!(w.sched(vis.proc), SCHED_GROUP_DEFAULT);
    assert!(w.pm.process(vis.proc).unwrap().state.has_foreground_activities);
}

#[test]
fn visible_layer_is_capped() {
    let mut w = World::new();
    let vis = w.boot(&w.app("o.vis2", 10204));
    w.activity_state(vis.proc, |a| {
        a.has_activities = true;
        a.visible = true;
        a.min_task_layer = 5000;
    });
    assert_eq!(w.adj(vis.proc), VISIBLE_APP_ADJ + VISIBLE_APP_LAYER_MAX);
}

#[test]
fn paused_activity_is_perceptible() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.paused", 10205));
    w.activity_state(a.proc, |s| {
        s.has_activities = true;
        s.paused = true;
    });
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_APP_ADJ);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_TOP);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_DEFAULT);
}

#[test]
fn stopping_activity_is_perceptible_but_counts_as_cached_last_activity() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.stopping", 10206));
    w.activity_state(a.proc, |s| {
        s.has_activities = true;
        s.stopping = true;
    });
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_APP_ADJ);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_LAST_ACTIVITY);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_BACKGROUND);
}

#[test]
fn activities_without_visibility_are_cached_activity() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.cached", 10207));
    w.activity_state(a.proc, |s| s.has_activities = true);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_CACHED_ACTIVITY);
    assert_eq!(w.adj(a.proc), CACHED_APP_MIN_ADJ);
    w.activity_state(a.proc, |s| {
        s.has_activities = false;
        s.has_recent_tasks = true;
    });
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_CACHED_RECENT);
}

#[test]
fn home_and_heavy_weight_processes_get_their_own_levels() {
    let mut w = World::new();
    let home = w.boot(&w.app("o.home", 10208));
    let heavy = w.boot(&w.app("o.heavy", 10209));
    w.activity_state(home.proc, |s| {
        s.has_activities = true;
        s.is_home = true;
    });
    w.activity_state(heavy.proc, |s| {
        s.has_activities = true;
        s.is_heavy_weight = true;
    });
    assert_eq!((w.adj(home.proc), w.pstate(home.proc)), (HOME_APP_ADJ, PROCESS_STATE_HOME));
    assert_eq!((w.adj(heavy.proc), w.pstate(heavy.proc)), (HEAVY_WEIGHT_APP_ADJ, PROCESS_STATE_HEAVY_WEIGHT));
    assert_eq!(w.sched(home.proc), SCHED_GROUP_BACKGROUND);
}

#[test]
fn previous_process_is_demoted_after_max_previous_time() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.prev", 10210));
    w.activity_state(a.proc, |s| {
        s.has_activities = true;
        s.is_previous = true;
    });
    assert_eq!((w.adj(a.proc), w.pstate(a.proc)), (PREVIOUS_APP_ADJ, PROCESS_STATE_LAST_ACTIVITY));
    w.advance(59_999);
    assert_eq!(w.adj(a.proc), PREVIOUS_APP_ADJ);
    w.advance(1);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_LAST_ACTIVITY);
    assert!(w.adj(a.proc) >= CACHED_APP_MIN_ADJ, "expired previous process becomes a cached process: {}", w.adj(a.proc));
}

#[test]
fn started_service_process_is_service_adj_until_inactive() {
    let mut w = World::new();
    let (app, intent) = svc_app(&w, "o.svc", 10211);
    let caller = w.boot(&w.app("o.caller", 10212));
    w.top(Some(caller.proc));
    let sid = w.start_service_ok(Some(caller.proc), &intent, 10212, caller.pid);
    let host = w.pm.find_process(&app.process_name, app.uid).unwrap();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let _ = sid;
    assert_eq!(w.adj(host), SERVICE_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_SERVICE);
    assert_eq!(w.sched(host), SCHED_GROUP_BACKGROUND);
    // MAX_SERVICE_INACTIVITY (30 min) later it is just a cached "empty" process
    w.advance(30 * 60 * 1000 - 1);
    assert_eq!(w.adj(host), SERVICE_ADJ);
    w.advance(1);
    assert_eq!(w.pstate(host), PROCESS_STATE_SERVICE);
    assert_eq!(w.adj(host), CACHED_APP_MIN_ADJ + CACHED_APP_IMPORTANCE_LEVELS, "first empty slot");
}

#[test]
fn six_started_service_processes_split_into_a_and_b_lists() {
    let mut w = World::new();
    let caller = w.boot(&w.app("o.callerb", 10213));
    w.top(Some(caller.proc));
    let mut hosts = Vec::new();
    for i in 0..6 {
        let (app, intent) = svc_app(&w, &format!("o.b{}", i), 10220 + i);
        w.start_service_ok(Some(caller.proc), &intent, 10213, caller.pid);
        let host = w.pm.find_process(&app.process_name, app.uid).unwrap();
        w.boot_pending(host);
        w.settle_services(START_STICKY);
        hosts.push(host);
    }
    let a = hosts.iter().filter(|&&h| w.adj(h) == SERVICE_ADJ).count();
    let b = hosts.iter().filter(|&&h| w.adj(h) == SERVICE_B_ADJ).count();
    assert_eq!((a, b), (3, 3));
    // the newest services stay in the A list
    assert_eq!(w.adj(hosts[5]), SERVICE_ADJ);
    assert_eq!(w.adj(hosts[0]), SERVICE_B_ADJ);
}

#[test]
fn foreground_service_process_is_perceptible_with_bfsl_capability() {
    let mut w = World::new();
    let (app, _unused) = svc_app(&w, "o.fgs", 10230);
    let intent = w.add_service(&app, "o.fgs.Fgs", |s| s.foreground_service_type = FOREGROUND_SERVICE_TYPE_LOCATION);
    let caller = w.boot(&w.app("o.callerf", 10231));
    w.top(Some(caller.proc));
    let mut req = StartServiceRequest::new(Some(caller.proc), intent.clone(), 10231, caller.pid, "o.callerf");
    req.require_foreground = true;
    w.pm.start_service(w.t, req).unwrap();
    let host = w.pm.find_process(&app.process_name, app.uid).unwrap();
    w.fx();
    w.boot_pending(host);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&intent);
    // between startForegroundService() and startForeground() the process already counts as FGS
    assert_eq!((w.adj(host), w.pstate(host)), (PERCEPTIBLE_APP_ADJ, PROCESS_STATE_FOREGROUND_SERVICE));
    w.pm.set_service_foreground(w.t, sid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_LOCATION).unwrap();
    w.fx();
    assert_eq!((w.adj(host), w.pstate(host)), (PERCEPTIBLE_APP_ADJ, PROCESS_STATE_FOREGROUND_SERVICE));
    assert_eq!(w.sched(host), SCHED_GROUP_DEFAULT);
    let cap = w.pm.process(host).unwrap().state.cur_capability;
    assert_ne!(cap & PROCESS_CAPABILITY_BFSL, 0);
    assert_ne!(cap & PROCESS_CAPABILITY_FOREGROUND_LOCATION, 0);
    assert_eq!(cap & PROCESS_CAPABILITY_FOREGROUND_CAMERA, 0);
}

#[test]
fn recently_top_app_with_foreground_service_keeps_a_better_adj_for_15_seconds() {
    let mut w = World::new();
    let app = w.app("o.fgs2", 10232);
    let intent = w.add_service(&app, "o.fgs2.Fgs", |s| s.foreground_service_type = FOREGROUND_SERVICE_TYPE_DATA_SYNC);
    let a = w.boot(&app);
    w.top(Some(a.proc));
    w.start_service_ok(Some(a.proc), &intent, 10232, a.pid);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&intent);
    w.pm.set_service_foreground(w.t, sid, 2, Some(NotificationRef(2)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    // leave the foreground
    w.activity_state(a.proc, |s| {
        s.visible = false;
        s.has_activities = true;
    });
    w.pm.set_top_app(w.t, None);
    w.fx();
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ);
    w.advance(14_999);
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ);
    w.advance(1);
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_APP_ADJ);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_FOREGROUND_SERVICE);
}

#[test]
fn short_foreground_service_has_a_lower_priority_and_times_out() {
    let mut w = World::new();
    let app = w.app("o.short", 10233);
    let intent = w.add_service(&app, "o.short.S", |s| s.foreground_service_type = FOREGROUND_SERVICE_TYPE_SHORT_SERVICE);
    let a = w.boot(&app);
    w.start_service_ok(None, &intent, 1000, 1);
    w.settle_services(START_STICKY);
    let sid = w.find_service(&intent);
    w.pm
        .set_service_foreground(w.t, sid, 3, Some(NotificationRef(3)), 0, FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)
        .unwrap();
    w.fx();
    assert_eq!((w.adj(a.proc), w.pstate(a.proc)), (PERCEPTIBLE_MEDIUM_APP_ADJ + 1, PROCESS_STATE_FOREGROUND_SERVICE));
    assert_eq!(w.pm.process(a.proc).unwrap().state.cur_capability & PROCESS_CAPABILITY_BFSL, 0);
    // after short timeout + procstate grace the service no longer counts as FGS
    w.advance(3 * 60_000 + 5_000);
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_SERVICE);
    assert_eq!(w.adj(a.proc), SERVICE_ADJ);
}

#[test]
fn service_bound_by_top_app_is_visible_and_bound_top() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc", 10240);
    let client = w.boot(&w.app("o.client", 10241));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE);
    // computeServiceHostOomAdjLSP: adj = max(clientAdj, VISIBLE) = 100; TOP client -> BOUND_TOP;
    // sched: client's group is higher but BIND_IMPORTANT is not set -> DEFAULT
    assert_eq!(w.adj(host), VISIBLE_APP_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_BOUND_TOP);
    assert_eq!(w.sched(host), SCHED_GROUP_DEFAULT);
    assert_ne!(w.pm.process(host).unwrap().state.cur_capability & PROCESS_CAPABILITY_BFSL, 0);
}

#[test]
fn bind_important_takes_the_clients_adj_and_sched_group() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc2", 10242);
    let client = w.boot(&w.app("o.client2", 10243));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_IMPORTANT);
    assert_eq!(w.adj(host), FOREGROUND_APP_ADJ);
    assert_eq!(w.sched(host), SCHED_GROUP_TOP_APP);
    assert_eq!(w.pstate(host), PROCESS_STATE_BOUND_TOP);
}

#[test]
fn bind_not_foreground_keeps_the_service_in_the_background_group() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc3", 10244);
    let client = w.boot(&w.app("o.client3", 10245));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_NOT_FOREGROUND);
    assert_eq!(w.adj(host), VISIBLE_APP_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_TRANSIENT_BACKGROUND);
    assert_eq!(w.sched(host), SCHED_GROUP_BACKGROUND);
}

#[test]
fn bind_above_client_drops_the_client_below_the_service() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc4", 10246);
    let client = w.boot(&w.app("o.client4", 10247));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_ABOVE_CLIENT);
    assert_eq!(w.adj(host), FOREGROUND_APP_ADJ);
    // applyBindAboveClientToAdj: 0 -> VISIBLE_APP_ADJ
    assert_eq!(w.adj(client.proc), VISIBLE_APP_ADJ);
    assert_eq!(w.pm.process(client.proc).unwrap().state.cur_raw_adj, FOREGROUND_APP_ADJ);
}

#[test]
fn above_client_table() {
    assert_eq!(apply_bind_above_client_to_adj(false, 0), 0);
    assert_eq!(apply_bind_above_client_to_adj(true, -800), -800);
    assert_eq!(apply_bind_above_client_to_adj(true, 0), VISIBLE_APP_ADJ);
    assert_eq!(apply_bind_above_client_to_adj(true, 150), PERCEPTIBLE_APP_ADJ);
    assert_eq!(apply_bind_above_client_to_adj(true, 225), PERCEPTIBLE_LOW_APP_ADJ);
    assert_eq!(apply_bind_above_client_to_adj(true, 300), SERVICE_ADJ);
    assert_eq!(apply_bind_above_client_to_adj(true, 500), CACHED_APP_MIN_ADJ);
    assert_eq!(apply_bind_above_client_to_adj(true, 905), 906);
    assert_eq!(apply_bind_above_client_to_adj(true, CACHED_APP_MAX_ADJ), CACHED_APP_MAX_ADJ);
}

#[test]
fn bind_waive_priority_does_not_promote_but_blocks_freezing() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc5", 10248);
    let client = w.boot(&w.app("o.client5", 10249));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_WAIVE_PRIORITY);
    assert!(w.adj(host) >= CACHED_APP_MIN_ADJ);
    // the client has activities, so the cached host is a "cached activity client" (hasClientActivities)
    assert_eq!(w.pstate(host), PROCESS_STATE_CACHED_ACTIVITY_CLIENT);
    assert!(w.pm.process(host).unwrap().state.should_not_freeze);
    // ... so it is never frozen even though it is cached
    let fx = w.advance(60_000);
    assert!(!has(&fx, |e| matches!(e, Effect::FreezeProcess { proc, .. } if *proc == host)));
}

#[test]
fn bind_not_perceptible_caps_at_perceptible_low() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc6", 10250);
    let client = w.boot(&w.app("o.client6", 10251));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_NOT_PERCEPTIBLE);
    assert_eq!(w.adj(host), PERCEPTIBLE_LOW_APP_ADJ);
}

#[test]
fn service_bound_by_perceptible_client_takes_its_adj_and_state() {
    let mut w = World::new();
    let capp = w.app("o.client7", 10253);
    let fgs = w.add_service(&capp, "o.client7.Fgs", |s| s.foreground_service_type = FOREGROUND_SERVICE_TYPE_DATA_SYNC);
    let (_app, intent) = svc_app(&w, "o.bsvc7", 10252);
    let client = w.boot(&capp);
    w.start_service_ok(None, &fgs, 1000, 1);
    w.settle_services(START_STICKY);
    let fsid = w.find_service(&fgs);
    w.pm.set_service_foreground(w.t, fsid, 1, Some(NotificationRef(1)), 0, FOREGROUND_SERVICE_TYPE_DATA_SYNC).unwrap();
    w.fx();
    assert_eq!(w.adj(client.proc), PERCEPTIBLE_APP_ADJ);
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE);
    // client adj >= PERCEPTIBLE_APP_ADJ -> newAdj = clientAdj; its FGS procstate is inherited
    assert_eq!(w.adj(host), PERCEPTIBLE_APP_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_FOREGROUND_SERVICE);
}

#[test]
fn service_bound_by_a_cached_client_stays_cached() {
    let mut w = World::new();
    let (_app, intent) = svc_app(&w, "o.bsvc8", 10254);
    let client = w.boot(&w.app("o.client8", 10255));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE);
    assert!(w.adj(client.proc) >= CACHED_APP_MIN_ADJ);
    assert!(w.adj(host) >= CACHED_APP_MIN_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_CACHED_EMPTY);
}

#[test]
fn importance_propagates_through_a_chain_of_bindings_and_survives_cycles() {
    let mut w = World::new();
    let (_b_app, b_intent) = svc_app(&w, "o.chain.b", 10260);
    let (_c_app, c_intent) = svc_app(&w, "o.chain.c", 10261);
    let a = w.boot(&w.app("o.chain.a", 10262));
    w.top(Some(a.proc));
    let (_cb, b) = bind(&mut w, &a, &b_intent, BIND_AUTO_CREATE);
    let b_booted = Booted { proc: b, pid: w.pm.process(b).unwrap().pid, uid: 10260, thread: w.pm.process(b).unwrap().thread.unwrap() };
    let (_cc, c) = bind(&mut w, &b_booted, &c_intent, BIND_AUTO_CREATE);
    assert_eq!(w.adj(b), VISIBLE_APP_ADJ);
    assert_eq!(w.adj(c), VISIBLE_APP_ADJ);
    assert_eq!(w.pstate(c), PROCESS_STATE_BOUND_TOP);
    // close the cycle: c binds back to a's service
    let a_app = w.app("o.chain.a", 10262);
    let a_intent = w.add_service(&a_app, "o.chain.a.Svc", |_| {});
    let c_booted = Booted { proc: c, pid: w.pm.process(c).unwrap().pid, uid: 10261, thread: w.pm.process(c).unwrap().thread.unwrap() };
    bind(&mut w, &c_booted, &a_intent, BIND_AUTO_CREATE);
    assert_eq!(w.adj(a.proc), FOREGROUND_APP_ADJ);
    assert_eq!(w.adj(c), VISIBLE_APP_ADJ);
    // losing the top app drops the whole chain to cached
    w.pm.set_top_app(w.t, None);
    w.activity_state(a.proc, |s| {
        s.visible = false;
        s.has_activities = false;
    });
    assert!(w.adj(b) >= CACHED_APP_MIN_ADJ && w.adj(c) >= CACHED_APP_MIN_ADJ);
}

#[test]
fn provider_in_use_by_top_app_is_foreground_bound_top() {
    let mut w = World::new();
    let papp = w.app("o.prov", 10270);
    w.add_provider(&papp, "o.prov.P", "o.prov.auth", |_| {});
    let client = w.boot(&w.app("o.pclient", 10271));
    w.top(Some(client.proc));
    let host = acquire_provider(&mut w, &client, "o.prov.auth", true);
    // computeProviderHostOomAdjLSP: adj = max(clientAdj, FOREGROUND_APP_ADJ)
    assert_eq!(w.adj(host), FOREGROUND_APP_ADJ);
    assert_eq!(w.pstate(host), PROCESS_STATE_BOUND_TOP);
    assert_eq!(w.sched(host), SCHED_GROUP_DEFAULT);
}

pub fn acquire_provider(w: &mut World, client: &Booted, authority: &str, stable: bool) -> ProcId {
    let req = GetProviderRequest {
        caller: Some(client.proc),
        name: authority.into(),
        calling_uid: client.uid,
        calling_package: "client.pkg".into(),
        user: 0,
        stable,
        external_token: None,
    };
    let o = w.pm.get_content_provider(w.t, req).unwrap();
    let fx = w.fx();
    let GetProviderOutcome::Ready(h) = o else { panic!("provider not found") };
    if h.provider.is_some() {
        return w.pm.provider(h.provider_id).unwrap().proc.unwrap();
    }
    assert!(!h.local, "a local holder has no host process");
    // the provider's process was started: zygote + attach + publish
    let host = start_requests(&fx).pop().expect("StartProcess for the provider").proc;
    publish_all(w, host);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::NotifyContentProviderPublishStatus { published: true, holder: Some(_), .. })));
    host
}

/// Boot a provider process (pending) and publish every provider it was asked to install.
pub fn publish_all(w: &mut World, host: ProcId) -> Booted {
    let pid = w.zygote_fork(host);
    let b = w.app_attach(host, pid);
    let bind = w.log.iter().rev().find_map(|e| if let Effect::BindApplication(b) = e { Some(b.clone()) } else { None }).unwrap();
    let pubs = bind
        .providers
        .iter()
        .map(|p| PublishedProvider { class_name: p.name.class.clone(), provider: BinderHandle(0x500 + b.pid as u64) })
        .collect();
    w.pm.publish_content_providers(w.t, host, pubs).unwrap();
    b
}

#[test]
fn external_provider_client_makes_the_provider_important_foreground() {
    let mut w = World::new();
    let papp = w.app("o.prov2", 10272);
    w.add_provider(&papp, "o.prov2.P", "o.prov2.auth", |_| {});
    // start the provider process via an external acquire (no waiting for the publish)
    let o = w.pm.get_content_provider_external(w.t, "o.prov2.auth", ExternalToken(1), 0, 2000).unwrap();
    let fx = w.fx();
    assert!(matches!(&o, GetProviderOutcome::Ready(h) if h.provider.is_none() && h.connection.is_none()));
    let host = start_requests(&fx).pop().expect("provider process started").proc;
    let b = publish_all(&mut w, host);
    w.fx();
    assert_eq!(w.adj(b.proc), FOREGROUND_APP_ADJ);
    assert_eq!(w.pstate(b.proc), PROCESS_STATE_IMPORTANT_FOREGROUND);
    assert_eq!(w.sched(b.proc), SCHED_GROUP_DEFAULT);
    w.pm.remove_content_provider_external(w.t, "o.prov2.auth", ExternalToken(1), 0);
    w.fx();
    assert!(w.adj(b.proc) >= CACHED_APP_MIN_ADJ);
}

#[test]
fn released_provider_keeps_recent_provider_adj_for_twenty_seconds() {
    let mut w = World::new();
    let papp = w.app("o.prov3", 10274);
    w.add_provider(&papp, "o.prov3.P", "o.prov3.auth", |_| {});
    let client = w.boot(&w.app("o.pclient3", 10275));
    w.top(Some(client.proc));
    let host = acquire_provider(&mut w, &client, "o.prov3.auth", true);
    let conn = *w.pm.process(client.proc).unwrap().providers.con_providers.iter().next().unwrap();
    w.pm.remove_content_provider(w.t, conn, true).unwrap();
    w.fx();
    // the release is delayed by 5 s
    assert_eq!(w.adj(host), FOREGROUND_APP_ADJ);
    w.advance(5_000);
    // recent-provider: PREVIOUS_APP_ADJ / LAST_ACTIVITY for CONTENT_PROVIDER_RETAIN_TIME
    assert_eq!((w.adj(host), w.pstate(host)), (PREVIOUS_APP_ADJ, PROCESS_STATE_LAST_ACTIVITY));
    w.advance(19_999);
    assert_eq!(w.adj(host), PREVIOUS_APP_ADJ);
    w.advance(1);
    assert!(w.adj(host) >= CACHED_APP_MIN_ADJ);
}

#[test]
fn broadcast_receiver_process_is_foreground_receiver() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.rcv", 10276));
    w.pm.set_receiving_broadcast(w.t, a.proc, Some(SCHED_GROUP_BACKGROUND));
    w.fx();
    assert_eq!((w.adj(a.proc), w.pstate(a.proc), w.sched(a.proc)), (0, PROCESS_STATE_RECEIVER, SCHED_GROUP_BACKGROUND));
    w.pm.set_receiving_broadcast(w.t, a.proc, Some(SCHED_GROUP_DEFAULT));
    w.fx();
    assert_eq!(w.sched(a.proc), SCHED_GROUP_DEFAULT);
    w.pm.set_receiving_broadcast(w.t, a.proc, None);
    w.fx();
    assert!(w.adj(a.proc) >= CACHED_APP_MIN_ADJ);
}

#[test]
fn instrumentation_is_foreground_service_state_with_bfsl() {
    let mut w = World::new();
    let app = w.app("o.instr", 10277);
    let a = w.boot(&app);
    w.pm.set_instrumentation(
        w.t,
        a.proc,
        Some(InstrumentationInfo {
            class: ComponentName::new("o.instr", "o.instr.R"),
            target: app.clone(),
            arguments_handle: 0,
            watcher: None,
            ui_automation: None,
            is_sdk_in_sandbox: false,
        }),
    );
    w.fx();
    assert_eq!((w.adj(a.proc), w.pstate(a.proc), w.sched(a.proc)), (0, PROCESS_STATE_FOREGROUND_SERVICE, SCHED_GROUP_DEFAULT));
    assert_ne!(w.pm.process(a.proc).unwrap().state.cur_capability & PROCESS_CAPABILITY_BFSL, 0);
}

#[test]
fn overlay_ui_toast_and_backup_levels() {
    let mut w = World::new();
    let o = w.boot(&w.app("o.overlay", 10278));
    let t = w.boot(&w.app("o.toast", 10279));
    let b = w.boot(&w.app("o.backup", 10280));
    w.activity_state(o.proc, |s| s.has_overlay_ui = true);
    w.activity_state(t.proc, |s| s.forcing_to_important = true);
    w.activity_state(b.proc, |s| s.is_backup_target = true);
    assert_eq!((w.adj(o.proc), w.pstate(o.proc)), (PERCEPTIBLE_APP_ADJ, PROCESS_STATE_IMPORTANT_FOREGROUND));
    assert_eq!((w.adj(t.proc), w.pstate(t.proc)), (PERCEPTIBLE_APP_ADJ, PROCESS_STATE_TRANSIENT_BACKGROUND));
    assert_eq!((w.adj(b.proc), w.pstate(b.proc)), (BACKUP_APP_ADJ, PROCESS_STATE_TRANSIENT_BACKGROUND));
}

#[test]
fn cached_processes_get_lru_ordered_slots() {
    let mut w = World::new();
    let mut procs = Vec::new();
    for i in 0..3 {
        let a = w.boot(&w.app(&format!("o.lru{}", i), 10300 + i));
        w.activity_state(a.proc, |s| s.has_activities = true);
        procs.push(a);
    }
    // the newest cached process gets the lowest (best) cached adj; slots advance by 10
    let adjs: Vec<i32> = procs.iter().map(|p| w.adj(p.proc)).collect();
    assert_eq!(adjs, vec![920, 910, 900]);
    // touching the oldest makes it the newest
    w.pm.touch(w.t, procs[0].proc);
    w.fx();
    assert_eq!(w.adj(procs[0].proc), 900);
    assert_eq!(w.adj(procs[2].proc), 910);
    assert_eq!(w.adj(procs[1].proc), 920);
}

#[test]
fn empty_processes_use_the_empty_slots_between_cached_slots() {
    let mut w = World::new();
    let mut procs = Vec::new();
    for i in 0..3 {
        procs.push(w.boot(&w.app(&format!("o.empty{}", i), 10310 + i)));
    }
    let adjs: Vec<i32> = procs.iter().map(|p| w.adj(p.proc)).collect();
    assert_eq!(adjs, vec![925, 915, 905]);
    // cached-with-activities processes rank above empty ones in the same group
    let c = w.boot(&w.app("o.cachedact", 10320));
    w.activity_state(c.proc, |s| s.has_activities = true);
    assert_eq!(w.adj(c.proc), 900);
}

#[test]
fn excess_cached_processes_are_killed_oldest_first() {
    let mut cfg = Config::default();
    cfg.max_cached_processes = 6; // empty limit 3, cached-activity limit 3
    let mut w = World::with_config(cfg);
    let mut procs = Vec::new();
    for i in 0..5 {
        let a = w.boot(&w.app(&format!("o.ex{}", i), 10330 + i));
        w.activity_state(a.proc, |s| s.has_activities = true);
        procs.push(a);
    }
    let killed: Vec<Pid> = all(&w.log, |e| if let Effect::KillProcess(k) = e { Some(k.pid) } else { None });
    assert_eq!(killed.len(), 2, "5 cached processes with a limit of 3");
    assert!(killed.contains(&procs[0].pid) && killed.contains(&procs[1].pid));
    assert!(w.log.iter().any(|e| matches!(e, Effect::KillProcess(k) if k.description == "too many cached")));
}

#[test]
fn excess_empty_processes_are_killed() {
    let mut cfg = Config::default();
    cfg.max_cached_processes = 6; // empty limit 3
    let mut w = World::with_config(cfg);
    for i in 0..5 {
        w.boot(&w.app(&format!("o.em{}", i), 10340 + i));
    }
    let killed = count(&w.log, |e| matches!(e, Effect::KillProcess(k) if k.description == "too many empty"));
    assert_eq!(killed, 2);
}

#[test]
fn persistent_process_levels() {
    let mut w = World::new();
    let mut app = w.app("o.pers", 10350);
    app.flags |= APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT;
    let p = w.boot(&app);
    assert_eq!((w.adj(p.proc), w.pstate(p.proc)), (PERSISTENT_PROC_ADJ, PROCESS_STATE_PERSISTENT));
    assert_eq!(w.pm.process(p.proc).unwrap().state.cur_capability, PROCESS_CAPABILITY_ALL);
    // showing UI promotes it to PERSISTENT_UI
    w.activity_state(p.proc, |s| s.visible = true);
    assert_eq!(w.pstate(p.proc), PROCESS_STATE_PERSISTENT_UI);
    assert_eq!(w.adj(p.proc), PERSISTENT_PROC_ADJ);
    // screen off: restricted bound-fg state
    w.pm.set_awake(w.t, false);
    w.fx();
    assert_eq!((w.pstate(p.proc), w.sched(p.proc)), (PROCESS_STATE_BOUND_FOREGROUND_SERVICE, SCHED_GROUP_RESTRICTED));
}

#[test]
fn oom_adj_is_applied_as_deltas_only() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.delta", 10360));
    w.top(Some(a.proc));
    w.fx();
    // a no-op update emits nothing
    w.pm.touch(w.t, a.proc);
    let fx = w.fx();
    assert!(!has(&fx, |e| matches!(e, Effect::SetOomAdj { .. } | Effect::SetSchedGroup { .. } | Effect::UidChanged(_))), "{:?}", fx);
    // each SetOomAdj changes the value
    let mut last = std::collections::BTreeMap::new();
    for e in &w.log {
        if let Effect::SetOomAdj { pid, adj, .. } = e {
            assert_ne!(last.insert(*pid, *adj), Some(*adj));
        }
    }
}

#[test]
fn sched_group_follows_top_app_changes() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.sg1", 10361));
    let b = w.boot(&w.app("o.sg2", 10362));
    w.top(Some(a.proc));
    w.top(Some(b.proc));
    w.activity_state(a.proc, |s| {
        s.visible = false;
        s.has_activities = true;
    });
    assert_eq!(w.sched(b.proc), SCHED_GROUP_TOP_APP);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_BACKGROUND);
    let groups = all(&w.log, |e| if let Effect::SetSchedGroup { pid, group, .. } = e { Some((*pid, *group)) } else { None });
    assert!(groups.contains(&(a.pid, SCHED_GROUP_TOP_APP)) && groups.contains(&(a.pid, SCHED_GROUP_BACKGROUND)));
}

#[test]
fn max_adj_clamps_the_computed_adj() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.clamp", 10363));
    // only the record's max_adj matters; a process cannot be less important than it
    w.pm.procs_mut_for_test(a.proc).state.max_adj = PERCEPTIBLE_APP_ADJ;
    w.pm.touch(w.t, a.proc);
    w.fx();
    assert_eq!(w.adj(a.proc), PERCEPTIBLE_APP_ADJ);
    assert_eq!(w.sched(a.proc), SCHED_GROUP_DEFAULT, "clamped to <= PERCEPTIBLE_LOW gets DEFAULT");
}

impl ProcessManager {
    pub fn procs_mut_for_test(&mut self, id: ProcId) -> &mut ProcessRecord {
        self.procs.get_mut(&id).unwrap()
    }
}

#[test]
fn waiting_to_kill_process_is_killed_once_it_is_background() {
    let mut w = World::new();
    let a = w.boot(&w.app("o.wtk", 10364));
    w.top(Some(a.proc));
    w.pm.set_waiting_to_kill(w.t, a.proc, Some("remove task".into()));
    w.fx();
    assert!(!has(&w.log, |e| matches!(e, Effect::KillProcess(_))));
    w.pm.set_top_app(w.t, None);
    w.activity_state(a.proc, |s| {
        s.visible = false;
        s.has_activities = false;
    });
    assert!(has(&w.log, |e| matches!(e, Effect::KillProcess(k) if k.pid == a.pid && k.reason == EXIT_REASON_USER_REQUESTED)));
}

// ======================================================================================
// freezer
// ======================================================================================

#[test]
fn cached_process_is_frozen_after_the_debounce_and_unfrozen_when_important() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.a", 10400));
    assert!(w.adj(a.proc) >= CACHED_APP_MIN_ADJ);
    assert!(w.advance(9_999).iter().all(|e| !matches!(e, Effect::FreezeProcess { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::FreezeProcess { pid, .. } if *pid == a.pid)));
    assert!(w.pm.process(a.proc).unwrap().freezer.frozen);
    // becomes the top app: unfrozen right away
    w.top(Some(a.proc));
    assert!(has(&w.log, |e| matches!(e, Effect::UnfreezeProcess { pid, reason: UnfreezeReason::OomAdj, .. } if *pid == a.pid)));
    assert!(!w.pm.process(a.proc).unwrap().freezer.frozen);
}

#[test]
fn becoming_important_before_the_debounce_cancels_the_freeze() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.b", 10401));
    w.advance(5_000);
    w.top(Some(a.proc));
    let fx = w.advance(60_000);
    assert!(!has(&fx, |e| matches!(e, Effect::FreezeProcess { .. })));
    assert!(!has(&w.log, |e| matches!(e, Effect::UnfreezeProcess { .. })), "never frozen, nothing to unfreeze");
}

#[test]
fn unfreeze_temporarily_restarts_the_debounce() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.c", 10402));
    w.advance(10_000);
    assert!(w.pm.process(a.proc).unwrap().freezer.frozen);
    w.pm.unfreeze_temporarily(w.t, a.proc, UnfreezeReason::BinderTxns);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::UnfreezeProcess { reason: UnfreezeReason::BinderTxns, .. })));
    assert!(w.advance(9_999).iter().all(|e| !matches!(e, Effect::FreezeProcess { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::FreezeProcess { .. })));
}

#[test]
fn freeze_failure_is_retried_after_the_debounce() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.d", 10403));
    w.advance(10_000);
    w.pm.freeze_failed(w.t, a.proc);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::UnfreezeProcess { .. })));
    let fx = w.advance(10_000);
    assert!(has(&fx, |e| matches!(e, Effect::FreezeProcess { .. })));
}

#[test]
fn freezer_can_be_disabled_and_persistent_and_instrumented_are_exempt() {
    let mut cfg = Config::default();
    cfg.use_freezer = false;
    let mut w = World::with_config(cfg);
    w.boot(&w.app("f.e", 10404));
    assert!(!has(&w.advance(60_000), |e| matches!(e, Effect::FreezeProcess { .. })));

    let mut w = World::new();
    let mut app = w.app("f.pers", 10405);
    app.flags |= APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT;
    w.boot(&app);
    let inst = w.app("f.inst", 10406);
    let b = w.boot(&inst);
    w.pm.set_instrumentation(
        w.t,
        b.proc,
        Some(InstrumentationInfo {
            class: ComponentName::new("f.inst", "R"),
            target: inst.clone(),
            arguments_handle: 0,
            watcher: None,
            ui_automation: None,
            is_sdk_in_sandbox: false,
        }),
    );
    w.fx();
    assert!(!has(&w.advance(60_000), |e| matches!(e, Effect::FreezeProcess { .. })));
}

#[test]
fn allowlisted_uid_is_never_frozen() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.f", 10407));
    w.pm.set_uid_allowlisted(w.t, 10407, true);
    w.fx();
    assert!(w.pm.process(a.proc).unwrap().state.should_not_freeze);
    assert!(!has(&w.advance(60_000), |e| matches!(e, Effect::FreezeProcess { .. })));
}

#[test]
fn dead_process_cancels_its_freeze_timer() {
    let mut w = World::new();
    let a = w.boot(&w.app("f.g", 10408));
    w.pm.process_died(w.t, a.pid);
    w.fx();
    let fx = w.advance(60_000);
    assert!(!has(&fx, |e| matches!(e, Effect::FreezeProcess { .. })));
}

// ======================================================================================
// aconfig-dependent behaviour (values of the shipped image, docs/ACONFIG.md)
// ======================================================================================

#[test]
fn cpu_time_capabilities_follow_the_freeze_policy_flag_that_is_on() {
    let mut w = World::new();
    let a = w.boot(&w.app("c.a", 10450));
    let cap = |w: &World, p: ProcId| w.pm.process(p).unwrap().state.cur_capability;
    // cached empty: neither CPU_TIME nor IMPLICIT_CPU_TIME -> freezable
    assert_eq!(cap(&w, a.proc) & ALL_CPU_TIME_CAPABILITIES, 0);
    // perceptible (adj < freezer cutoff) -> implicit only
    w.activity_state(a.proc, |s| {
        s.has_activities = true;
        s.paused = true;
    });
    assert_eq!(cap(&w, a.proc) & ALL_CPU_TIME_CAPABILITIES, PROCESS_CAPABILITY_CPU_TIME | PROCESS_CAPABILITY_IMPLICIT_CPU_TIME);
    // receiver executing -> CPU_TIME (reason OTHER) and adj 0 -> implicit
    let b = w.boot(&w.app("c.b", 10451));
    w.pm.set_receiving_broadcast(w.t, b.proc, Some(SCHED_GROUP_DEFAULT));
    w.fx();
    assert_eq!(cap(&w, b.proc) & ALL_CPU_TIME_CAPABILITIES, ALL_CPU_TIME_CAPABILITIES);
    assert_eq!(w.pm.process(b.proc).unwrap().state.cur_cpu_reasons, CPU_TIME_REASON_OTHER);
    // PROCESS_CAPABILITY_ALL includes both (persistent/top)
    assert_eq!(PROCESS_CAPABILITY_ALL & ALL_CPU_TIME_CAPABILITIES, ALL_CPU_TIME_CAPABILITIES);
}

#[test]
fn bindings_transmit_cpu_time_so_hosts_of_active_clients_are_not_frozen() {
    let mut w = World::new();
    let (_a, intent) = svc_app(&w, "c.svc", 10452);
    let client = w.boot(&w.app("c.client", 10453));
    w.top(Some(client.proc));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE | BIND_WAIVE_PRIORITY);
    // the host is cached by adj but inherits the client's CPU capabilities over the binding
    assert!(w.adj(host) >= CACHED_APP_MIN_ADJ);
    assert_ne!(w.pm.process(host).unwrap().state.cur_capability & ALL_CPU_TIME_CAPABILITIES, 0);
    assert_eq!(w.pm.process(host).unwrap().state.cur_cpu_reasons & CPU_TIME_REASON_TRANSMITTED, CPU_TIME_REASON_TRANSMITTED);
    assert!(!has(&w.advance(60_000), |e| matches!(e, Effect::FreezeProcess { proc, .. } if *proc == host)));
}

#[test]
fn bind_allow_freeze_does_not_transmit_cpu_time() {
    let mut w = World::new();
    let (_a, intent) = svc_app(&w, "c.svc2", 10454);
    let sys = w.boot(&w.app("android", SYSTEM_UID));
    w.top(Some(sys.proc));
    let (_c, host) = bind(&mut w, &sys, &intent, BIND_AUTO_CREATE | BIND_WAIVE_PRIORITY | BIND_ALLOW_FREEZE);
    assert_eq!(w.pm.process(host).unwrap().state.cur_capability & ALL_CPU_TIME_CAPABILITIES, 0);
    assert!(has(&w.advance(10_000), |e| matches!(e, Effect::FreezeProcess { proc, .. } if *proc == host)));
}

#[test]
fn cached_clients_do_not_keep_their_hosts_unfrozen() {
    let mut w = World::new();
    let (_a, intent) = svc_app(&w, "c.svc3", 10455);
    let client = w.boot(&w.app("c.client3", 10456));
    let (_c, host) = bind(&mut w, &client, &intent, BIND_AUTO_CREATE);
    let fx = w.advance(10_000);
    assert!(has(&fx, |e| matches!(e, Effect::FreezeProcess { proc, .. } if *proc == host)));
    assert!(has(&fx, |e| matches!(e, Effect::FreezeProcess { proc, .. } if *proc == client.proc)));
}

#[test]
fn default_network_capabilities_follow_the_proc_state() {
    let mut w = World::new();
    let a = w.boot(&w.app("c.net", 10457));
    let net = PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK | PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK;
    assert_eq!(w.pm.process(a.proc).unwrap().state.cur_capability & net, 0);
    w.top(Some(a.proc));
    assert_eq!(w.pm.process(a.proc).unwrap().state.cur_capability & net, net);
}

#[test]
fn perceptible_tasks_flag_is_off_so_stopped_tasks_get_no_special_adj() {
    let mut w = World::new();
    let a = w.boot(&w.app("c.pt", 10458));
    let now = w.t;
    w.activity_state(a.proc, |s| {
        s.has_activities = true;
        s.perceptible_task_stopped_time = Some(now);
    });
    assert_eq!(w.pstate(a.proc), PROCESS_STATE_CACHED_ACTIVITY);
    assert_eq!(w.adj(a.proc), CACHED_APP_MIN_ADJ);
}

#[test]
fn oom_adj_is_applied_newest_process_first() {
    let mut w = World::new();
    let a = w.boot(&w.app("c.o1", 10459));
    let b = w.boot(&w.app("c.o2", 10460));
    w.activity_state(a.proc, |s| s.has_activities = true);
    w.activity_state(b.proc, |s| s.has_activities = true);
    w.log.clear();
    // both become cached-activity processes with new slots in one update
    w.pm.touch(w.t, a.proc); // a is newest now: slot 900, b 910
    w.fx();
    let order: Vec<Pid> = all(&w.log, |e| if let Effect::SetOomAdj { pid, .. } = e { Some(*pid) } else { None });
    assert_eq!(order, vec![a.pid, b.pid], "newest first (fix_apply_oomadj_order is off)");
}
