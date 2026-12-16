//! ContentProviderHelper scenarios.

use super::common::*;
use super::oom::{acquire_provider, publish_all};
use crate::*;

fn get_req(client: &Booted, authority: &str, stable: bool) -> GetProviderRequest {
    GetProviderRequest {
        caller: Some(client.proc),
        name: authority.into(),
        calling_uid: client.uid,
        calling_package: "client".into(),
        user: 0,
        stable,
        external_token: None,
    }
}

fn holder(o: GetProviderOutcome) -> ProviderHolder {
    match o {
        GetProviderOutcome::Ready(h) => h,
        other => panic!("{:?}", other),
    }
}

fn setup(w: &mut World, pkg: &str, uid: Uid, authority: &str) -> AppInfo {
    let app = w.app(pkg, uid);
    w.add_provider(&app, &format!("{}.Prov", pkg), authority, |_| {});
    app
}

#[test]
fn cold_get_launches_the_process_and_notifies_the_client_when_published() {
    let mut w = World::new();
    setup(&mut w, "pv.a", 11100, "pv.a.auth");
    let client = w.boot(&w.app("pv.client", 11101));
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.a.auth", true)).unwrap());
    let fx = w.fx();
    assert!(h.provider.is_none() && !h.local && !h.no_release_needed);
    let conn = h.connection.expect("a connection is created even while waiting");
    assert!(w.pm.provider_connection(conn).unwrap().waiting);
    let sreq = start_requests(&fx);
    assert_eq!(sreq.len(), 1);
    assert_eq!(sreq[0].hosting.kind, HostingType::ContentProvider);
    let host = sreq[0].proc;

    let b = publish_all(&mut w, host);
    let fx = w.fx();
    let n = first(&fx, |e| match e {
        Effect::NotifyContentProviderPublishStatus { thread, holder, authorities, user, published } => {
            Some((*thread, holder.clone(), authorities.clone(), *user, *published))
        }
        _ => None,
    })
    .unwrap();
    assert_eq!(n.0, client.thread);
    assert!(n.4 && n.3 == 0 && n.2 == "pv.a.auth");
    let ph = n.1.unwrap();
    assert!(ph.provider.is_some() && ph.connection == Some(conn));
    assert!(!w.pm.provider_connection(conn).unwrap().waiting);
    let cpr = w.pm.provider(ph.provider_id).unwrap();
    assert_eq!(cpr.proc, Some(b.proc));
    assert!(w.pm.next_deadline().map(|d| d > w.t + 1).unwrap_or(true));
    assert!(!w.pm.timers_for_test().iter().any(|t| t.contains("ProviderPublish") || t.contains("ProviderWait")), "{:?}", w.pm.timers_for_test());
}

#[test]
fn bind_application_lists_the_providers_of_the_process_and_arms_the_publish_timeout() {
    let mut w = World::new();
    setup(&mut w, "pv.b", 11102, "pv.b.auth");
    let client = w.boot(&w.app("pv.client2", 11103));
    w.pm.get_content_provider(w.t, get_req(&client, "pv.b.auth", true)).unwrap();
    let host = start_requests(&w.fx())[0].proc;
    let pid = w.zygote_fork(host);
    let seq = w.pm.process(host).unwrap().start_seq;
    w.pm.attach_application(w.t, pid, 11102, ThreadHandle(1), seq);
    let fx = w.fx();
    let bind = first(&fx, |e| if let Effect::BindApplication(b) = e { Some(b.clone()) } else { None }).unwrap();
    assert_eq!(bind.providers.len(), 1);
    // the app never publishes: 10 s after bindApplication the process is not responding
    w.pm.finish_attach_application(w.t, pid, 11102, seq);
    w.fx();
    assert!(w.advance(9_999).iter().all(|e| !matches!(e, Effect::AppNotResponding { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::AppNotResponding { kind: AnrKind::ProviderPublish, .. })));
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(_))));
    assert!(has(&fx, |e| matches!(e, Effect::NotifyContentProviderPublishStatus { published: false, holder: None, .. })));
}

#[test]
fn second_client_gets_the_published_provider_immediately() {
    let mut w = World::new();
    setup(&mut w, "pv.c", 11104, "pv.c.auth");
    let c1 = w.boot(&w.app("pv.client3", 11105));
    let c2 = w.boot(&w.app("pv.client4", 11106));
    let host = acquire_provider(&mut w, &c1, "pv.c.auth", true);
    let before = count(&w.log, |e| matches!(e, Effect::StartProcess(_)));
    let h = holder(w.pm.get_content_provider(w.t, get_req(&c2, "pv.c.auth", false)).unwrap());
    assert!(h.provider.is_some());
    assert_eq!(count(&w.fx(), |e| matches!(e, Effect::StartProcess(_))) + before, before);
    let conn = h.connection.unwrap();
    let pc = w.pm.provider_connection(conn).unwrap();
    assert_eq!((pc.stable_count, pc.unstable_count, pc.client), (0, 1, c2.proc));
    assert_eq!(w.pm.provider(h.provider_id).unwrap().connections.len(), 2);
    assert_eq!(w.pm.provider(h.provider_id).unwrap().proc, Some(host));
}

#[test]
fn provider_in_the_callers_own_process_is_local() {
    let mut w = World::new();
    let app = setup(&mut w, "pv.d", 11107, "pv.d.auth");
    let own = w.boot(&app);
    let h = holder(w.pm.get_content_provider(w.t, get_req(&own, "pv.d.auth", true)).unwrap());
    assert!(h.local && h.provider.is_none() && h.connection.is_none() && h.no_release_needed);
    assert!(start_requests(&w.fx()).is_empty());
}

#[test]
fn multiprocess_providers_run_in_the_callers_process_of_the_same_uid() {
    let mut w = World::new();
    let app = w.app("pv.e", 11108);
    w.add_provider(&app, "pv.e.Prov", "pv.e.auth", |p| {
        p.multiprocess = true;
        p.process_name = "pv.e:other".into();
    });
    let caller = w.boot(&app); // process "pv.e", same uid
    let h = holder(w.pm.get_content_provider(w.t, get_req(&caller, "pv.e.auth", true)).unwrap());
    assert!(h.local);
    // a different uid still needs the real provider process
    let other = w.boot(&w.app("pv.other", 11109));
    let h = holder(w.pm.get_content_provider(w.t, get_req(&other, "pv.e.auth", true)).unwrap());
    assert!(!h.local);
}

#[test]
fn provider_in_an_already_running_process_is_installed_there() {
    let mut w = World::new();
    let app = w.app("pv.f", 11110);
    w.add_provider(&app, "pv.f.P1", "pv.f.auth1", |p| p.process_name = "pv.f".into());
    let host = w.boot(&app);
    let client = w.boot(&w.app("pv.client5", 11111));
    // the process was bound before the provider appeared (e.g. package update): no record installed yet
    w.pm.procs_mut_for_test(host.proc).providers.pub_providers.clear();
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.f.auth1", true)).unwrap());
    let fx = w.fx();
    assert!(start_requests(&fx).is_empty());
    assert!(has(&fx, |e| matches!(e, Effect::ScheduleInstallProvider { thread, provider } if *thread == host.thread && provider.name.class == "pv.f.P1")));
    assert!(h.provider.is_none());
    w.pm.publish_content_providers(w.t, host.proc, vec![PublishedProvider { class_name: "pv.f.P1".into(), provider: BinderHandle(9) }]).unwrap();
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::NotifyContentProviderPublishStatus { published: true, .. })));
}

#[test]
fn unknown_unexported_and_stopped_user_providers_fail() {
    let mut w = World::new();
    let client = w.boot(&w.app("pv.client6", 11112));
    assert_eq!(w.pm.get_content_provider(w.t, get_req(&client, "no.such", true)).unwrap(), GetProviderOutcome::NotFound);
    let app = w.app("pv.g", 11113);
    w.add_provider(&app, "pv.g.P", "pv.g.auth", |p| p.exported = false);
    let r = w.pm.get_content_provider(w.t, get_req(&client, "pv.g.auth", true));
    assert!(matches!(r, Err(ProcError::Security(m)) if m.contains("not exported")));
    // the owner may
    let own = w.boot(&app);
    assert!(w.pm.get_content_provider(w.t, get_req(&own, "pv.g.auth", true)).is_ok());
    // unknown caller
    let mut bad = get_req(&client, "pv.g.auth", true);
    bad.caller = Some(ProcId(9999));
    assert!(matches!(w.pm.get_content_provider(w.t, bad), Err(ProcError::Security(_))));
}

#[test]
fn stable_and_unstable_references_share_one_connection() {
    let mut w = World::new();
    setup(&mut w, "pv.h", 11114, "pv.h.auth");
    let client = w.boot(&w.app("pv.client7", 11115));
    let host = acquire_provider(&mut w, &client, "pv.h.auth", true);
    let h2 = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.h.auth", false)).unwrap());
    let conn = h2.connection.unwrap();
    assert_eq!(w.pm.process(client.proc).unwrap().providers.con_providers.len(), 1);
    let pc = w.pm.provider_connection(conn).unwrap();
    assert_eq!((pc.stable_count, pc.unstable_count), (1, 1));
    // refContentProvider adjusts the counts
    assert_eq!(w.pm.ref_content_provider(w.t, conn, 1, 0), Ok(true));
    let pc = w.pm.provider_connection(conn).unwrap();
    assert_eq!((pc.stable_count, pc.unstable_count), (2, 1));
    assert!(matches!(w.pm.ref_content_provider(w.t, conn, -3, 0), Err(ProcError::IllegalState(m)) if m.contains("stableCount < 0")));
    assert!(matches!(w.pm.ref_content_provider(w.t, conn, 0, -2), Err(ProcError::IllegalState(m)) if m.contains("unstableCount < 0")));
    assert!(matches!(w.pm.ref_content_provider(w.t, conn, -2, -1), Err(ProcError::IllegalState(m)) if m.contains("can't go to zero")));
    assert!(matches!(w.pm.ref_content_provider(w.t, ProviderConnId(999), 1, 0), Err(ProcError::NullPointer(_))));
    let _ = host;
}

#[test]
fn releasing_the_last_reference_is_delayed_by_five_seconds() {
    let mut w = World::new();
    setup(&mut w, "pv.i", 11116, "pv.i.auth");
    let client = w.boot(&w.app("pv.client8", 11117));
    w.top(Some(client.proc));
    let host = acquire_provider(&mut w, &client, "pv.i.auth", true);
    let h2 = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.i.auth", true)).unwrap());
    let conn = h2.connection.unwrap();
    assert_eq!(w.pm.provider_connection(conn).unwrap().stable_count, 2);
    // first release: counts only
    w.pm.remove_content_provider(w.t, conn, true).unwrap();
    assert_eq!(w.pm.provider_connection(conn).unwrap().stable_count, 1);
    // last release: scheduled
    w.pm.remove_content_provider(w.t, conn, true).unwrap();
    assert!(w.pm.provider_connection(conn).is_some());
    w.advance(4_999);
    assert!(w.pm.provider_connection(conn).is_some());
    w.advance(1);
    assert!(w.pm.provider_connection(conn).is_none());
    assert!(w.pm.process(client.proc).unwrap().providers.con_providers.is_empty());
    assert!(w.pm.provider(h2.provider_id).unwrap().connections.is_empty());
    assert_eq!(w.pm.process(host).unwrap().providers.last_provider_time, Some(w.t));
}

#[test]
fn provider_death_kills_stable_clients_and_notifies_unstable_ones() {
    let mut w = World::new();
    setup(&mut w, "pv.j", 11118, "pv.j.auth");
    let stable = w.boot(&w.app("pv.stable", 11119));
    let unstable = w.boot(&w.app("pv.unstable", 11120));
    let host = acquire_provider(&mut w, &stable, "pv.j.auth", true);
    let hu = holder(w.pm.get_content_provider(w.t, get_req(&unstable, "pv.j.auth", false)).unwrap());
    let ubinder = hu.provider.unwrap();
    let hpid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, hpid);
    let fx = w.fx();
    // the stable client depends on the provider: it is killed
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == stable.pid && k.reason == EXIT_REASON_DEPENDENCY_DIED && k.description.contains("depends on provider"))));
    // the unstable client is told its provider binder died and loses the connection
    assert!(has(&fx, |e| matches!(e, Effect::UnstableProviderDied { thread, provider } if *thread == unstable.thread && *provider == ubinder)));
    assert!(w.pm.process(unstable.proc).unwrap().providers.con_providers.is_empty());
    // the provider is unregistered: the next get launches a new process
    let h = holder(w.pm.get_content_provider(w.t, get_req(&unstable, "pv.j.auth", true)).unwrap());
    assert!(h.provider.is_none());
    assert_eq!(start_requests(&w.fx()).len(), 1);
}

#[test]
fn stable_connection_is_marked_dead_after_provider_death() {
    let mut w = World::new();
    setup(&mut w, "pv.k", 11121, "pv.k.auth");
    let client = w.boot(&w.app("pv.client9", 11122));
    let host = acquire_provider(&mut w, &client, "pv.k.auth", true);
    let conn = *w.pm.process(client.proc).unwrap().providers.con_providers.iter().next().unwrap();
    let hpid = w.pm.process(host).unwrap().pid;
    w.pm.process_died(w.t, hpid);
    w.fx();
    // killed client's cleanup removes the connection; before that it was marked dead
    assert!(w.pm.provider_connection(conn).map(|c| c.dead).unwrap_or(true));
}

#[test]
fn launching_provider_process_that_dies_is_restarted_up_to_three_times() {
    let mut w = World::new();
    setup(&mut w, "pv.l", 11123, "pv.l.auth");
    let client = w.boot(&w.app("pv.client10", 11124));
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.l.auth", true)).unwrap());
    let cpr = h.provider_id;
    let mut host = start_requests(&w.fx())[0].proc;
    let mut restarts = 0;
    loop {
        let pid = w.zygote_fork(host);
        let b = w.app_attach(host, pid);
        w.pm.process_died(w.t, b.pid);
        let fx = w.fx();
        let reqs = start_requests(&fx);
        if reqs.is_empty() {
            assert!(has(&fx, |e| matches!(e, Effect::NotifyContentProviderPublishStatus { published: false, holder: None, .. })));
            break;
        }
        restarts += 1;
        host = reqs[0].proc;
        assert!(restarts < 10);
    }
    // MAX_RETRY_COUNT = 3: the first death plus up to three restarts
    assert!((2..=4).contains(&restarts), "restarts = {}", restarts);
    assert!(w.pm.provider(cpr).map(|p| p.launching_app.is_none()).unwrap_or(true));
}

#[test]
fn clients_waiting_for_a_slow_zygote_give_up_after_the_ready_timeout() {
    let mut w = World::new();
    setup(&mut w, "pv.m", 11125, "pv.m.auth");
    let client = w.boot(&w.app("pv.client11", 11126));
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.m.auth", true)).unwrap());
    let conn = h.connection.unwrap();
    w.fx();
    assert!(w.advance(19_999).iter().all(|e| !matches!(e, Effect::NotifyContentProviderPublishStatus { .. })));
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::NotifyContentProviderPublishStatus { published: false, holder: None, thread, .. } if *thread == client.thread)));
    assert!(!w.pm.provider_connection(conn).unwrap().waiting);
}

#[test]
fn every_waiting_client_is_notified_on_publish() {
    let mut w = World::new();
    setup(&mut w, "pv.n", 11127, "pv.n.auth");
    let c1 = w.boot(&w.app("pv.w1", 11128));
    let c2 = w.boot(&w.app("pv.w2", 11129));
    holder(w.pm.get_content_provider(w.t, get_req(&c1, "pv.n.auth", true)).unwrap());
    let host = start_requests(&w.fx())[0].proc;
    holder(w.pm.get_content_provider(w.t, get_req(&c2, "pv.n.auth", false)).unwrap());
    assert!(start_requests(&w.fx()).is_empty(), "the second client reuses the launch");
    publish_all(&mut w, host);
    let fx = w.fx();
    let threads: Vec<ThreadHandle> = all(&fx, |e| match e {
        Effect::NotifyContentProviderPublishStatus { thread, published: true, .. } => Some(*thread),
        _ => None,
    });
    assert_eq!(threads.len(), 2);
    assert!(threads.contains(&c1.thread) && threads.contains(&c2.thread));
}

#[test]
fn killed_provider_process_is_replaced_for_the_next_client() {
    let mut w = World::new();
    setup(&mut w, "pv.o", 11130, "pv.o.auth");
    let c1 = w.boot(&w.app("pv.x1", 11131));
    let c2 = w.boot(&w.app("pv.x2", 11132));
    let host = acquire_provider(&mut w, &c1, "pv.o.auth", false);
    w.pm.kill_process(w.t, host, EXIT_REASON_OTHER, "test");
    w.fx();
    // the dying provider is not reused
    let h = holder(w.pm.get_content_provider(w.t, get_req(&c2, "pv.o.auth", false)).unwrap());
    let fx = w.fx();
    assert!(h.provider.is_none());
    assert_eq!(start_requests(&fx).len(), 1);
}

#[test]
fn unstable_provider_died_report_kills_the_host_only_when_it_is_really_gone() {
    let mut w = World::new();
    setup(&mut w, "pv.p", 11133, "pv.p.auth");
    let client = w.boot(&w.app("pv.client12", 11134));
    let host = acquire_provider(&mut w, &client, "pv.p.auth", false);
    let conn = *w.pm.process(client.proc).unwrap().providers.con_providers.iter().next().unwrap();
    w.pm.unstable_provider_died(w.t, conn, true); // the binder answers a ping: ignore
    assert!(!has(&w.fx(), |e| matches!(e, Effect::KillProcess(_))));
    w.pm.unstable_provider_died(w.t, conn, false);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.proc == host)));
    assert!(has(&fx, |e| matches!(e, Effect::ProcessDied(d) if d.proc == host)));
}

#[test]
fn external_clients_are_counted_by_token() {
    let mut w = World::new();
    setup(&mut w, "pv.q", 11135, "pv.q.auth");
    let host_client = w.boot(&w.app("pv.client13", 11136));
    let host = acquire_provider(&mut w, &host_client, "pv.q.auth", true);
    let h = holder(w.pm.get_content_provider_external(w.t, "pv.q.auth", ExternalToken(5), 0, 2000).unwrap());
    assert!(h.provider.is_some() && h.connection.is_none());
    let cpr = h.provider_id;
    assert_eq!(w.pm.provider(cpr).unwrap().external_handles.get(&ExternalToken(5)), Some(&1));
    w.pm.get_content_provider_external(w.t, "pv.q.auth", ExternalToken(5), 0, 2000).unwrap();
    assert_eq!(w.pm.provider(cpr).unwrap().external_handles.get(&ExternalToken(5)), Some(&2));
    w.pm.remove_content_provider_external(w.t, "pv.q.auth", ExternalToken(5), 0);
    w.pm.remove_content_provider_external(w.t, "pv.q.auth", ExternalToken(5), 0);
    w.pm.remove_content_provider_external(w.t, "pv.q.auth", ExternalToken(5), 0); // extra: ignored
    assert!(w.pm.provider(cpr).unwrap().external_handles.is_empty());
    let _ = host;
}

#[test]
fn provider_hosting_process_shuts_down_cleanly_when_clients_leave() {
    let mut w = World::new();
    setup(&mut w, "pv.r", 11137, "pv.r.auth");
    let client = w.boot(&w.app("pv.client14", 11138));
    let host = acquire_provider(&mut w, &client, "pv.r.auth", true);
    // client dies: its connection is dropped
    w.pm.process_died(w.t, client.pid);
    w.fx();
    let cpr = *w.pm.process(host).unwrap().providers.pub_providers.values().next().unwrap();
    assert!(w.pm.provider(cpr).unwrap().connections.is_empty());
}

#[test]
fn provider_names_resolve_every_authority_after_publish() {
    let mut w = World::new();
    let app = w.app("pv.s", 11139);
    w.add_provider(&app, "pv.s.P", "pv.s.one;pv.s.two", |_| {});
    let client = w.boot(&w.app("pv.client15", 11140));
    let host = acquire_provider(&mut w, &client, "pv.s.one", true);
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.s.two", true)).unwrap());
    assert_eq!(w.pm.provider(h.provider_id).unwrap().proc, Some(host));
    assert!(h.provider.is_some());
}

#[test]
fn skip_ref_content_provider_ignores_stable_only_adjustments() {
    let mut w = World::new();
    setup(&mut w, "pv.skip", 11150, "pv.skip.auth");
    let client = w.boot(&w.app("pv.skipc", 11151));
    acquire_provider(&mut w, &client, "pv.skip.auth", true);
    let conn = *w.pm.process(client.proc).unwrap().providers.con_providers.iter().next().unwrap();
    // android.app.skip_ref_content_provider is on: a stable-only delta on a connection without
    // unstable references returns false and changes nothing
    assert_eq!(w.pm.ref_content_provider(w.t, conn, 1, 0), Ok(false));
    assert_eq!(w.pm.provider_connection(conn).unwrap().stable_count, 1);
    // adding an unstable reference is applied
    assert_eq!(w.pm.ref_content_provider(w.t, conn, 0, 1), Ok(true));
    assert_eq!(w.pm.provider_connection(conn).unwrap().unstable_count, 1);
}

#[test]
fn persistent_hosts_need_no_release_for_unstable_references() {
    let mut w = World::new();
    let mut app = w.app("pv.pers", 11152);
    app.flags |= APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT;
    w.add_provider(&app, "pv.pers.P", "pv.pers.auth", |_| {});
    let client = w.boot(&w.app("pv.persc", 11153));
    acquire_provider(&mut w, &client, "pv.pers.auth", false);
    let h = holder(w.pm.get_content_provider(w.t, get_req(&client, "pv.pers.auth", false)).unwrap());
    assert!(h.no_release_needed_if_unstable && !h.no_release_needed);
}

/// docs/SYSTEM.md F50: the `system` process is a normal app process here; an early acquire of its own (not yet published) provider
/// must not be answered "run it here" (a second SettingsProvider instance + a second `settings` service).
#[test]
fn early_acquire_of_the_own_unpublished_provider_in_a_system_standin_is_not_run_here() {
    let mut cfg = Config::default();
    cfg.system_standin_processes = vec!["pv.sys".into()];
    let mut w = World::with_config(cfg);
    setup(&mut w, "pv.sys", 11200, "pv.sys.auth");
    let client = w.boot(&w.app("pv.sysclient", 11202));
    w.pm.get_content_provider(w.t, get_req(&client, "pv.sys.auth", true)).unwrap();
    let hostp = start_requests(&w.fx())[0].proc;
    let pid = w.zygote_fork(hostp);
    let host = w.app_attach(hostp, pid); // bindApplication sent, provider not published yet
    let out = w.pm.get_content_provider(w.t, get_req(&host, "pv.sys.auth", true)).unwrap();
    assert!(matches!(out, GetProviderOutcome::NotFound), "{out:?}");
    // the same situation in an ordinary app keeps the real AMS answer: a holder without a provider, "instantiate it yourself"
    setup(&mut w, "pv.plain", 11201, "pv.plain.auth");
    w.pm.get_content_provider(w.t, get_req(&client, "pv.plain.auth", true)).unwrap();
    let hostp2 = start_requests(&w.fx())[0].proc;
    let pid2 = w.zygote_fork(hostp2);
    let host2 = w.app_attach(hostp2, pid2);
    let h = holder(w.pm.get_content_provider(w.t, get_req(&host2, "pv.plain.auth", true)).unwrap());
    assert!(h.provider.is_none() && h.local && h.no_release_needed);
    // once the stand-in published it, its own later acquires are the ordinary local ones
    let bind = w.log.iter().find_map(|e| match e {
        Effect::BindApplication(b) if b.proc == host.proc => Some(b.clone()),
        _ => None,
    })
    .unwrap();
    let pubs = bind.providers.iter().map(|p| PublishedProvider { class_name: p.name.class.clone(), provider: BinderHandle(0x500) }).collect();
    w.pm.publish_content_providers(w.t, host.proc, pubs).unwrap();
    let h = holder(w.pm.get_content_provider(w.t, get_req(&host, "pv.sys.auth", true)).unwrap());
    assert!(h.local);
}
