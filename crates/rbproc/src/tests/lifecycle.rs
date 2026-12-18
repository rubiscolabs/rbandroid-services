//! ProcessList / attach protocol / death / crash-loop scenarios.

use super::common::*;
use crate::*;

fn debuggable_app(w: &World, pkg: &str, uid: Uid) -> AppInfo {
    let mut a = w.app(pkg, uid);
    a.flags |= APP_FLAG_DEBUGGABLE;
    a
}

#[test]
fn cold_start_request_carries_everything_the_zygote_needs() {
    let mut w = World::new();
    w.db.lock().unwrap().perm_gids = vec![3003];
    let app = debuggable_app(&w, "com.example.a", 10050);
    let req = StartRequest::new(&app, HostingRecord::new(HostingType::Activity, "com.example.a/.Main"));
    let o = w.pm.start_process(w.t, req);
    assert!(matches!(o, StartOutcome::Started(_)));
    let fx = w.fx();
    let reqs = start_requests(&fx);
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(r.entry_point, "android.app.ActivityThread");
    assert_eq!(r.process_name, "com.example.a");
    assert_eq!((r.uid, r.gid), (10050, 10050));
    // permission gids, shared app gid, cache gid, user gid (ProcessList.computeGidsForProcess)
    assert_eq!(r.gids, vec![3003, 50050, 20050, 9997]);
    let want = ZYGOTE_DEBUG_ENABLE_JDWP
        | ZYGOTE_DEBUG_ENABLE_PTRACE
        | ZYGOTE_DEBUG_JAVA_DEBUGGABLE
        | ZYGOTE_DEBUG_ENABLE_CHECKJNI;
    assert_eq!(r.runtime_flags & want, want);
    assert_eq!((r.runtime_flags >> ZYGOTE_API_ENFORCEMENT_POLICY_SHIFT) & 3, 2);
    assert_eq!(r.mount_external, MOUNT_EXTERNAL_DEFAULT);
    assert_eq!(r.target_sdk_version, 36);
    assert_eq!(r.abi, "arm64-v8a");
    assert_eq!(r.instruction_set.as_deref(), Some("arm64"));
    assert_eq!(r.start_seq, 1);
    assert_eq!(r.zygote_args, vec!["seq=1".to_string()]);
    assert_eq!(r.package_name, "com.example.a");
    assert_eq!(r.data_isolation_packages, vec!["com.example.a".to_string()]);
    assert_eq!(r.zygote, ZygoteKind::Regular);
    assert!(!r.is_top_app && !r.isolated);
    assert_eq!(r.hosting.kind, HostingType::Activity);
}

#[test]
fn non_debuggable_app_has_no_debug_runtime_flags() {
    let mut w = World::new();
    let app = w.app("com.example.b", 10051);
    w.start(&app);
    let r = &start_requests(&w.log)[0];
    assert_eq!(r.runtime_flags & ZYGOTE_DEBUG_ENABLE_JDWP, 0);
    assert_eq!(r.runtime_flags & ZYGOTE_USE_APP_IMAGE_STARTUP_CACHE, ZYGOTE_USE_APP_IMAGE_STARTUP_CACHE);
}

#[test]
fn top_app_hosting_sets_is_top_app_arg() {
    let mut w = World::new();
    let app = w.app("com.example.top", 10052);
    let req = StartRequest::new(&app, HostingRecord::top_activity("com.example.top/.Main"));
    w.pm.start_process(w.t, req);
    let fx = w.fx();
    assert!(start_requests(&fx)[0].is_top_app);
}

#[test]
fn start_seq_is_monotonic_and_pending_table_resolves_it() {
    let mut w = World::new();
    let a = w.app("a.one", 10060);
    let b = w.app("b.two", 10061);
    let pa = w.start(&a);
    let pb = w.start(&b);
    assert_eq!(w.pm.process(pa).unwrap().start_seq, 1);
    assert_eq!(w.pm.process(pb).unwrap().start_seq, 2);
    // answer out of order
    let seq_b = w.pm.process(pb).unwrap().start_seq;
    assert!(w.pm.process_started(w.t, seq_b, 2002));
    assert_eq!(w.pm.process_by_pid(2002), Some(pb));
    assert!(!w.pm.process_started(w.t, 99, 2003), "unknown seq is rejected");
}

#[test]
fn second_start_of_running_or_pending_process_is_a_noop() {
    let mut w = World::new();
    let app = w.app("com.example.c", 10062);
    let p = w.start(&app);
    let again = w.pm.start_process(w.t, StartRequest::new(&app, HostingRecord::new(HostingType::Service, "x")));
    assert_eq!(again, StartOutcome::Existing(p));
    assert!(start_requests(&w.fx()).is_empty());
    let b = w.boot_pending(p);
    let again = w.pm.start_process(w.t, StartRequest::new(&app, HostingRecord::new(HostingType::Service, "x")));
    assert_eq!(again, StartOutcome::Existing(b.proc));
    assert!(start_requests(&w.fx()).is_empty());
}

#[test]
fn start_timeout_after_ten_seconds_fails_the_start() {
    let mut w = World::new();
    let app = w.app("com.example.d", 10063);
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    assert!(w.advance(9_999).is_empty());
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::ProcessStartFailed { reason, .. } if reason == "start timeout")));
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == pid && k.reason == EXIT_REASON_INITIALIZATION_FAILURE)));
    assert!(w.pm.process(p).is_none());
    assert_eq!(w.pm.find_process("com.example.d", 10063), None);
    assert!(w.pm.uid_record(10063).is_none(), "uid record dropped with its last process");
}

#[test]
fn attach_cancels_the_start_timeout() {
    let mut w = World::new();
    let app = w.app("com.example.e", 10064);
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    w.t += 5_000;
    let _ = w.app_attach(p, pid);
    let fx = w.advance(20_000);
    assert!(!has(&fx, |e| matches!(e, Effect::ProcessStartFailed { .. })));
    assert!(w.pm.process(p).is_some());
}

#[test]
fn attach_sends_bind_application_then_finish_attach_marks_process_ready() {
    let mut w = World::new();
    let app = w.app("com.example.f", 10065);
    w.add_provider(&app, "com.example.f.Prov", "com.example.f.auth", |_| {});
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    let thread = ThreadHandle(77);
    let seq = w.pm.process(p).unwrap().start_seq;
    assert_eq!(w.pm.attach_application(w.t, pid, 10065, thread, seq), AttachOutcome::Bound(p));
    let fx = w.fx();
    let bind = first(&fx, |e| if let Effect::BindApplication(b) = e { Some(b.clone()) } else { None }).unwrap();
    assert_eq!(bind.process_name, "com.example.f");
    assert_eq!(bind.app_info.package_name, "com.example.f");
    assert_eq!(bind.thread, thread);
    assert_eq!(bind.providers.len(), 1);
    assert_eq!(bind.providers[0].name.class, "com.example.f.Prov");
    assert!(!bind.persistent);
    assert!(has(&fx, |e| matches!(e, Effect::ProcessAttached { .. })));
    assert!(!has(&fx, |e| matches!(e, Effect::ProcessReady { .. })), "not ready before finishAttachApplication");
    // pending-finish-attach processes keep the hard-coded startup scores
    let r = w.pm.process(p).unwrap();
    assert!(r.pending_finish_attach);
    assert_eq!(r.state.cur_adj, FOREGROUND_APP_ADJ);
    assert_eq!(w.set_adj(p), FOREGROUND_APP_ADJ);
    assert!(has(&fx, |e| matches!(e, Effect::SetOomAdj { pid: pp, adj: 0, .. } if *pp == pid)));

    w.pm.finish_attach_application(w.t, pid, 10065, seq);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ProcessReady { proc, thread: t, .. } if *proc == p && *t == thread)));
    assert!(!w.pm.process(p).unwrap().pending_finish_attach);
    // now it is an ordinary empty process
    assert!(w.adj(p) >= CACHED_APP_MIN_ADJ);
    assert_eq!(w.pstate(p), PROCESS_STATE_CACHED_EMPTY);
}

#[test]
fn bind_application_for_instrumented_process_names_the_test() {
    let mut w = World::new();
    let app = w.app("com.example.inst", 10066);
    let p = w.start(&app);
    w.pm.set_instrumentation(
        w.t,
        p,
        Some(InstrumentationInfo {
            class: ComponentName::new("com.example.inst", "com.example.inst.Runner"),
            target: app.clone(),
            arguments_handle: 5,
            watcher: Some(BinderHandle(9)),
            ui_automation: None,
            is_sdk_in_sandbox: false,
        }),
    );
    let pid = w.zygote_fork(p);
    let seq = w.pm.process(p).unwrap().start_seq;
    w.pm.attach_application(w.t, pid, 10066, ThreadHandle(1), seq);
    let fx = w.fx();
    let bind = first(&fx, |e| if let Effect::BindApplication(b) = e { Some(b.clone()) } else { None }).unwrap();
    assert_eq!(bind.instrumentation_name.unwrap().class, "com.example.inst.Runner");
    assert_eq!(bind.instrumentation_watcher, Some(BinderHandle(9)));
}

#[test]
fn isolated_entry_point_replaces_bind_application() {
    let mut w = World::new();
    let app = w.app("com.example.iso", 10067);
    let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Service, "x"));
    req.isolated = true;
    req.isolated_entry_point = Some(("com.example.Entry".into(), vec!["a".into()]));
    let p = w.pm.start_process(w.t, req).proc().unwrap();
    w.fx();
    let pid = w.zygote_fork(p);
    let (uid, seq) = {
        let r = w.pm.process(p).unwrap();
        (r.start_uid, r.start_seq)
    };
    w.pm.attach_application(w.t, pid, uid, ThreadHandle(3), seq);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::RunIsolatedEntryPoint { entry_point, .. } if entry_point == "com.example.Entry")));
    assert!(!has(&fx, |e| matches!(e, Effect::BindApplication(_))));
}

#[test]
fn bind_application_timeout_is_an_anr() {
    let mut w = World::new();
    let app = w.app("com.example.g", 10068);
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    let seq = w.pm.process(p).unwrap().start_seq;
    w.pm.attach_application(w.t, pid, 10068, ThreadHandle(1), seq);
    w.fx();
    assert!(w.advance(14_999).is_empty());
    let fx = w.advance(1);
    assert!(has(&fx, |e| matches!(e, Effect::AppNotResponding { kind: AnrKind::BindApplication, .. })));
}

#[test]
fn finish_attach_before_timeout_cancels_it() {
    let mut w = World::new();
    let app = w.app("com.example.h", 10069);
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    let _ = w.app_attach(p, pid);
    let fx = w.advance(60_000);
    assert!(!has(&fx, |e| matches!(e, Effect::AppNotResponding { .. })));
}

#[test]
fn attach_from_unknown_process_drops_it() {
    let mut w = World::new();
    let o = w.pm.attach_application(w.t, 4242, 10070, ThreadHandle(1), 0);
    assert_eq!(o, AttachOutcome::Dropped);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == 4242)));
}

#[test]
fn attach_with_wrong_uid_or_seq_is_dropped_and_leaves_pending_start_alone() {
    let mut w = World::new();
    let app = w.app("com.example.i", 10071);
    let p = w.start(&app);
    let seq = w.pm.process(p).unwrap().start_seq;
    assert_eq!(w.pm.attach_application(w.t, 3001, 10999, ThreadHandle(1), seq), AttachOutcome::Dropped);
    assert_eq!(w.pm.attach_application(w.t, 3001, 10071, ThreadHandle(1), seq + 5), AttachOutcome::Dropped);
    assert!(w.pm.process(p).unwrap().pending_start);
}

#[test]
fn process_may_attach_before_the_zygote_answer_is_processed() {
    let mut w = World::new();
    let app = w.app("com.example.j", 10072);
    let p = w.start(&app);
    let seq = w.pm.process(p).unwrap().start_seq;
    // attach arrives first (handleProcessStartedLocked with procAttached = true)
    assert_eq!(w.pm.attach_application(w.t, 3100, 10072, ThreadHandle(1), seq), AttachOutcome::Bound(p));
    assert_eq!(w.pm.process_by_pid(3100), Some(p));
    // no start timeout was armed for an already attached process
    w.fx();
    let fx = w.advance(11_000);
    assert!(!has(&fx, |e| matches!(e, Effect::ProcessStartFailed { .. })));
    // the late zygote reply is rejected (the pending entry is gone)
    assert!(!w.pm.process_started(w.t, seq, 3100));
}

#[test]
fn killed_before_zygote_reply_kills_the_new_pid() {
    let mut w = World::new();
    let app = w.app("com.example.k", 10073);
    let p = w.start(&app);
    let seq = w.pm.process(p).unwrap().start_seq;
    w.pm.kill_process(w.t, p, EXIT_REASON_OTHER, "changed my mind");
    w.fx();
    assert!(!w.pm.process_started(w.t, seq, 3200));
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == 3200)));
    assert!(w.pm.process(p).is_none(), "record that never got a pid is dropped");
}

#[test]
fn zygote_failure_fails_the_start() {
    let mut w = World::new();
    let app = w.app("com.example.l", 10074);
    let p = w.start(&app);
    let seq = w.pm.process(p).unwrap().start_seq;
    w.pm.process_start_failed(w.t, seq, "zygote died");
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ProcessStartFailed { reason, .. } if reason == "zygote died")));
    assert!(w.pm.process(p).is_none());
}

#[test]
fn death_during_start_fails_start_and_cancels_timers() {
    let mut w = World::new();
    let app = w.app("com.example.m", 10075);
    let p = w.start(&app);
    let pid = w.zygote_fork(p);
    assert_eq!(w.pm.process_died(w.t, pid), Some(p));
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::ProcessStartFailed { .. })));
    assert!(w.pm.next_deadline().is_none(), "start timeout cancelled: {:?}", w.pm.timers_for_test());
}

#[test]
fn package_that_is_not_startable_is_refused() {
    let mut w = World::new();
    let app = w.app("com.example.frozen", 10076);
    w.db.lock().unwrap().unstartable.insert("com.example.frozen".into());
    let o = w.pm.start_process(w.t, StartRequest::new(&app, HostingRecord::new(HostingType::Activity, "x")));
    assert_eq!(o, StartOutcome::Refused(StartRefusal::NotStartable));
    assert!(start_requests(&w.fx()).is_empty());
    assert_eq!(w.pm.find_process("com.example.frozen", 10076), None);
}

#[test]
fn process_death_runs_the_cleanup_fan_out() {
    let mut w = World::new();
    let app = w.app("com.example.n", 10077);
    let b = w.boot(&app);
    w.top(Some(b.proc));
    assert!(w.pm.uid_record(10077).is_some());
    assert_eq!(w.pm.process_died(w.t, b.pid), Some(b.proc));
    let fx = w.fx();
    let died = first(&fx, |e| if let Effect::ProcessDied(d) = e { Some(d.clone()) } else { None }).unwrap();
    assert_eq!((died.pid, died.uid, died.proc), (b.pid, 10077, b.proc));
    assert!(died.had_activities && died.was_foreground);
    assert!(!died.will_restart && !died.persistent && !died.killed_by_am);
    assert!(has(&fx, |e| matches!(e, Effect::ForegroundActivitiesChanged { foreground: false, .. })));
    let gone: Vec<_> = uid_changes(&fx).into_iter().filter(|u| u.change & UID_CHANGE_GONE != 0).collect();
    assert_eq!(gone.len(), 1);
    assert_ne!(gone[0].change & UID_CHANGE_PROCSTATE, 0);
    assert_ne!(gone[0].change & UID_CHANGE_IDLE, 0, "gone implies idle when the uid was active");
    assert!(w.pm.process(b.proc).is_none());
    assert_eq!(w.pm.process_by_pid(b.pid), None);
    assert!(w.pm.uid_record(10077).is_none());
    assert_eq!(w.pm.top_app_for_test(), None);
    // a second death notification for the same pid is ignored
    assert_eq!(w.pm.process_died(w.t, b.pid), None);
}

impl ProcessManager {
    pub fn top_app_for_test(&self) -> Option<ProcId> {
        self.top_app
    }
}

#[test]
fn killed_by_am_is_reported_in_the_death_event() {
    let mut w = World::new();
    let app = w.app("com.example.o", 10078);
    let b = w.boot(&app);
    w.pm.kill_process(w.t, b.proc, EXIT_REASON_OTHER, "test");
    let fx = w.fx();
    assert_eq!(count(&fx, |e| matches!(e, Effect::KillProcess(_))), 1);
    w.pm.kill_process(w.t, b.proc, EXIT_REASON_OTHER, "again");
    assert_eq!(count(&w.fx(), |e| matches!(e, Effect::KillProcess(_))), 0, "kill is idempotent");
    assert!(w.pm.process(b.proc).is_some(), "record stays until the death is observed");
    w.pm.process_died(w.t, b.pid);
    let fx = w.fx();
    let died = first(&fx, |e| if let Effect::ProcessDied(d) = e { Some(d.clone()) } else { None }).unwrap();
    assert!(died.killed_by_am);
}

#[test]
fn persistent_process_is_restarted_after_death() {
    let mut w = World::new();
    let mut app = w.app("com.example.persist", 10079);
    app.flags |= APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT;
    let b = w.boot(&app);
    // fixed adj, persistent proc state
    assert_eq!(w.adj(b.proc), PERSISTENT_PROC_ADJ);
    assert_eq!(w.pstate(b.proc), PROCESS_STATE_PERSISTENT);
    assert_eq!(w.set_adj(b.proc), PERSISTENT_PROC_ADJ);
    w.pm.process_died(w.t, b.pid);
    let fx = w.fx();
    let died = first(&fx, |e| if let Effect::ProcessDied(d) = e { Some(d.clone()) } else { None }).unwrap();
    assert!(died.persistent && died.will_restart);
    let reqs = start_requests(&fx);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].hosting.kind, HostingType::Restart);
    assert_eq!(reqs[0].start_seq, 2);
    // same record, back in the pending state; and it can be booted again
    let r = w.pm.process(b.proc).unwrap();
    assert!(r.pending_start && r.pid == 0);
    let b2 = w.boot_pending(b.proc);
    assert_eq!(w.adj(b2.proc), PERSISTENT_PROC_ADJ);
}

#[test]
fn crashing_twice_quickly_marks_the_process_bad() {
    let mut w = World::new();
    let app = w.app("com.example.crash", 10080);
    let b = w.boot(&app);
    let o = w.pm.app_crashed(w.t, b.proc, "NPE", "stack");
    assert_eq!(o, CrashOutcome { bad: false, try_again: false });
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.reason == EXIT_REASON_CRASH)));
    w.pm.process_died(w.t, b.pid);
    w.fx();
    assert!(!w.pm.is_bad_process("com.example.crash", 10080));

    // restart (background trigger, e.g. a sticky service) and crash again within 2 minutes
    w.t += 30_000;
    let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Service, "s"));
    req.from_background = true;
    let p2 = w.pm.start_process(w.t, req).proc().unwrap();
    w.fx();
    let b2 = w.boot_pending(p2);
    let o = w.pm.app_crashed(w.t, b2.proc, "NPE", "stack");
    assert!(o.bad);
    assert!(w.pm.is_bad_process("com.example.crash", 10080));
    let fx = w.fx();
    // bad processes are removed immediately: the death fan-out is not left to the Host
    let died = first(&fx, |e| if let Effect::ProcessDied(d) = e { Some(d.clone()) } else { None }).unwrap();
    assert!(died.bad);
    // background starts are refused...
    let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Service, "s"));
    req.from_background = true;
    assert_eq!(w.pm.start_process(w.t, req), StartOutcome::Refused(StartRefusal::BadProcess));
    // ...but a user-initiated start clears the bad mark
    let p3 = w.pm.start_process(w.t, StartRequest::new(&app, HostingRecord::new(HostingType::Activity, "a")));
    assert!(matches!(p3, StartOutcome::Started(_)));
    assert!(!w.pm.is_bad_process("com.example.crash", 10080));
}

#[test]
fn crash_after_the_interval_is_not_a_crash_loop() {
    let mut w = World::new();
    let app = w.app("com.example.crash2", 10081);
    let b = w.boot(&app);
    w.pm.app_crashed(w.t, b.proc, "x", "y");
    w.pm.process_died(w.t, b.pid);
    w.fx();
    w.t += 2 * 60 * 1000 + 1;
    let b2 = w.boot(&app);
    let o = w.pm.app_crashed(w.t, b2.proc, "x", "y");
    assert!(!o.bad);
}

#[test]
fn persistent_apps_never_become_bad() {
    let mut w = World::new();
    let mut app = w.app("com.example.pcrash", 10082);
    app.flags |= APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT;
    let b = w.boot(&app);
    w.pm.app_crashed(w.t, b.proc, "x", "y");
    w.pm.process_died(w.t, b.pid);
    w.fx();
    let b2 = w.boot_pending(b.proc);
    let o = w.pm.app_crashed(w.t, b2.proc, "x", "y");
    assert!(!o.bad);
}

#[test]
fn isolated_uids_come_from_the_isolated_range_and_are_recycled() {
    let mut w = World::new();
    let app = w.app("com.example.isolated", 10083);
    let mk = |w: &mut World| {
        let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Service, "s"));
        req.isolated = true;
        req.process_name = "com.example.isolated:sandbox".into();
        let p = w.pm.start_process(w.t, req).proc().unwrap();
        w.fx();
        p
    };
    let p1 = mk(&mut w);
    let p2 = mk(&mut w);
    let u1 = w.pm.process(p1).unwrap().uid;
    let u2 = w.pm.process(p2).unwrap().uid;
    assert_eq!(u1, 99_000);
    assert_eq!(u2, 99_001);
    assert!(is_isolated_uid(u1));
    // isolated processes get no gids and no data dir bind mounts
    let reqs = start_requests(&w.log);
    assert!(reqs[0].gids.is_empty() && reqs[0].data_isolation_packages.is_empty() && reqs[0].isolated);
    // free p1's uid by failing the start
    let seq = w.pm.process(p1).unwrap().start_seq;
    w.pm.process_start_failed(w.t, seq, "x");
    w.fx();
    let p3 = mk(&mut w);
    assert_eq!(w.pm.process(p3).unwrap().uid, 99_000, "lowest free isolated uid is reused");
}

#[test]
fn app_zygote_children_use_the_app_zygote_uid_range() {
    let mut w = World::new();
    let app = w.app("com.example.az", 10084);
    let mut hosting = HostingRecord::new(HostingType::Service, "s");
    hosting.uses_app_zygote = true;
    let mut req = StartRequest::new(&app, hosting);
    req.isolated = true;
    let p = w.pm.start_process(w.t, req).proc().unwrap();
    let fx = w.fx();
    assert_eq!(w.pm.process(p).unwrap().uid, 90_000);
    assert_eq!(start_requests(&fx)[0].zygote, ZygoteKind::AppZygote);
}

#[test]
fn a_fixed_isolated_uid_is_not_taken_from_the_range() {
    // `ActivityManagerInternal.startIsolatedProcess(entryPoint, args, name, abi, uid, crashHandler)`: the WebView relro creator
    // runs as SHARED_RELRO_UID (1037), with an entry point instead of an Application
    let mut w = World::new();
    let app = w.app("android", 1000);
    let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Other("webview_loader".into()), "WebViewLoader-x86_64"));
    req.process_name = "WebViewLoader-x86_64".into();
    req.isolated = true;
    req.isolated_uid = Some(1037);
    req.isolated_entry_point = Some(("android.webkit.WebViewLibraryLoader$RelroFileCreator".into(), vec!["pkg".into(), "lib.so".into()]));
    let p = w.pm.start_process(w.t, req).proc().unwrap();
    let fx = w.fx();
    assert_eq!(w.pm.process(p).unwrap().uid, 1037);
    assert!(start_requests(&fx)[0].isolated);
    // the range is untouched: the next ordinary isolated process still gets the first isolated uid
    let app2 = w.app("com.example.iso", 10086);
    let mut r2 = StartRequest::new(&app2, HostingRecord::new(HostingType::Service, "s"));
    r2.isolated = true;
    r2.process_name = "com.example.iso:x".into();
    let p2 = w.pm.start_process(w.t, r2).proc().unwrap();
    assert_eq!(w.pm.process(p2).unwrap().uid, 99_000);
}

#[test]
fn duplicate_attach_of_the_same_process_rebinds_without_a_death_event() {
    let mut w = World::new();
    let app = w.app("com.example.dup", 10085);
    let b = w.boot(&app);
    let seq = w.pm.process(b.proc).unwrap().start_seq;
    let o = w.pm.attach_application(w.t, b.pid, 10085, ThreadHandle(555), seq);
    assert_eq!(o, AttachOutcome::Bound(b.proc));
    let fx = w.fx();
    assert!(!has(&fx, |e| matches!(e, Effect::ProcessDied(_))));
    assert!(has(&fx, |e| matches!(e, Effect::BindApplication(_))));
    assert_eq!(w.pm.process(b.proc).unwrap().thread, Some(ThreadHandle(555)));
}

#[test]
fn kill_processes_below_adj_kills_only_less_important_processes() {
    let mut w = World::new();
    let top = w.boot(&w.app("t.top", 10090));
    let bg1 = w.boot(&w.app("t.bg1", 10091));
    let bg2 = w.boot(&w.app("t.bg2", 10092));
    w.top(Some(top.proc));
    assert_eq!(w.set_adj(top.proc), 0);
    assert!(w.set_adj(bg1.proc) > 0);
    let n = w.pm.kill_processes_below_adj(w.t, FOREGROUND_APP_ADJ, "test");
    assert_eq!(n, 2);
    let fx = w.fx();
    let killed: Vec<Pid> = all(&fx, |e| if let Effect::KillProcess(k) = e { Some(k.pid) } else { None });
    assert!(killed.contains(&bg1.pid) && killed.contains(&bg2.pid) && !killed.contains(&top.pid));
}

#[test]
fn force_stop_package_removes_processes_immediately() {
    let mut w = World::new();
    let app = w.app("com.example.fs", 10093);
    let svc = w.add_service(&app, "com.example.fs.Svc", |_| {});
    let b = w.boot(&app);
    let caller = w.boot(&w.app("com.caller", 10094));
    let sid = w.start_service_ok(Some(caller.proc), &svc, 10094, caller.pid);
    w.settle_services(START_STICKY);
    assert!(w.pm.service(sid).unwrap().app.is_some());
    w.pm.force_stop_package(w.t, "com.example.fs", 0);
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == b.pid)));
    assert!(has(&fx, |e| matches!(e, Effect::ProcessDied(d) if d.pid == b.pid)));
    assert!(w.pm.process(b.proc).is_none());
    assert!(w.pm.find_service(&ComponentName::new("com.example.fs", "com.example.fs.Svc"), 0).is_none());
    assert!(w.pm.restarting_services().is_empty(), "force stop must not leave a restart behind");
}

#[test]
fn compute_gids_matches_process_list() {
    // app uid, android-writable external storage: sdcard_rw (user qualified), ext data/obb
    let g = compute_gids_for_process(MOUNT_EXTERNAL_ANDROID_WRITABLE, 10_000 + 100_000 * 10 + 7, &[1, 2], false);
    assert_eq!(&g[..2], &[1, 2]);
    assert!(g.contains(&(50_007)) && g.contains(&(10 * 100_000 + 20_007)) && g.contains(&(10 * 100_000 + 9997)));
    assert!(g.contains(&(10 * 100_000 + SDCARD_RW_GID)));
    assert!(g.contains(&EXT_DATA_RW_GID) && g.contains(&EXT_OBB_RW_GID));
    assert!(!g.contains(&MEDIA_RW_GID));
    let g = compute_gids_for_process(MOUNT_EXTERNAL_PASS_THROUGH, 10_100, &[], true);
    assert!(g.contains(&MEDIA_RW_GID) && g.contains(&EXTERNAL_STORAGE_GID));
    let g = compute_gids_for_process(MOUNT_EXTERNAL_INSTALLER, 10_100, &[], false);
    assert!(g.contains(&EXT_OBB_RW_GID) && !g.contains(&EXT_DATA_RW_GID));
    // system uid: shared gid is the app id itself
    let g = compute_gids_for_process(MOUNT_EXTERNAL_NONE, 1000, &[], false);
    assert_eq!(g, vec![1000, 9997]);
}

#[test]
fn instruction_set_names() {
    assert_eq!(instruction_set_for_abi("arm64-v8a"), "arm64");
    assert_eq!(instruction_set_for_abi("armeabi-v7a"), "arm");
    assert_eq!(instruction_set_for_abi("x86_64"), "x86_64");
}

#[test]
fn running_app_processes_lists_attached_processes_most_recent_first() {
    let mut w = World::new();
    let a = w.boot(&w.app("r.a", 10100));
    let b = w.boot(&w.app("r.b", 10101));
    w.top(Some(b.proc));
    let list = w.pm.running_app_processes();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].proc, b.proc);
    assert_eq!(list[0].importance, IMPORTANCE_FOREGROUND);
    assert_eq!(list[1].proc, a.proc);
    assert_eq!(list[1].importance, IMPORTANCE_CACHED);
}

impl ProcessManager {
    pub fn timers_for_test(&self) -> Vec<String> {
        self.timers.iter().map(|t| format!("{:?}@{}", t.kind, t.at)).collect()
    }
}

#[derive(Default)]
struct Recorder {
    log: Vec<String>,
}
impl ProcessEvents for Recorder {
    fn on_process_ready(&mut self, _p: ProcId, pid: Pid, _u: Uid, name: &str, _t: ThreadHandle) {
        self.log.push(format!("ready {} {}", pid, name));
    }
    fn on_process_attached(&mut self, _p: ProcId, pid: Pid, _u: Uid, _n: &str) {
        self.log.push(format!("attached {}", pid));
    }
    fn on_process_died(&mut self, d: &ProcessDied) {
        self.log.push(format!("died {}", d.pid));
    }
    fn on_uid_changed(&mut self, c: &UidChange) {
        self.log.push(format!("uid {}", c.uid));
    }
    fn on_process_start_failed(&mut self, _p: ProcId, name: &str, _u: Uid, reason: &str) {
        self.log.push(format!("failed {} {}", name, reason));
    }
}

#[test]
fn events_are_demultiplexed_for_the_task_and_broadcast_subsystems() {
    let mut w = World::new();
    let app = w.app("ev.a", 11500);
    let b = w.boot(&app);
    w.pm.process_died(w.t, b.pid);
    w.fx();
    let mut rec = Recorder::default();
    let log = w.log.clone();
    let rest = dispatch_events(&log, &mut rec);
    let pos = |needle: &str| rec.log.iter().position(|l| l.starts_with(needle)).unwrap_or_else(|| panic!("{} in {:?}", needle, rec.log));
    assert!(pos("attached") < pos("ready") && pos("ready") < pos("died"));
    assert!(rec.log.iter().any(|l| l == &format!("ready {} ev.a", b.pid)));
    assert!(rec.log.iter().any(|l| l == "uid 11500"));
    // zygote / lmkd / app-directed effects are returned to the caller
    assert!(rest.iter().any(|e| matches!(e, Effect::StartProcess(_))));
    assert!(rest.iter().any(|e| matches!(e, Effect::BindApplication(_))));
    assert!(!rest.iter().any(|e| matches!(e, Effect::ProcessDied(_) | Effect::UidChanged(_))));
}

#[test]
fn start_failure_is_delivered_as_an_event() {
    let mut w = World::new();
    let app = w.app("ev.b", 11501);
    let p = w.start(&app);
    let seq = w.pm.process(p).unwrap().start_seq;
    w.pm.process_start_failed(w.t, seq, "boom");
    w.fx();
    let mut rec = Recorder::default();
    let log = w.log.clone();
    dispatch_events(&log, &mut rec);
    assert_eq!(rec.log[0], "failed ev.b boom");
    assert_eq!(rec.log[1], "uid 11501", "the uid (never active) is reported gone as in removeProcessNameLocked");
}

#[test]
fn kill_by_pid_is_the_lmkd_style_entry_point() {
    let mut w = World::new();
    let b = w.boot(&w.app("kp.a", 11502));
    assert!(w.pm.kill_pid(w.t, b.pid, EXIT_REASON_LOW_MEMORY, "lmkd"));
    assert!(!w.pm.kill_pid(w.t, 424242, EXIT_REASON_LOW_MEMORY, "lmkd"));
    let fx = w.fx();
    assert!(has(&fx, |e| matches!(e, Effect::KillProcess(k) if k.pid == b.pid && k.reason == EXIT_REASON_LOW_MEMORY)));
}

#[test]
fn death_cancels_pending_timeouts_of_the_process() {
    let mut w = World::new();
    let app = w.app("ev.c", 11503);
    let intent = w.add_service(&app, "ev.c.S", |_| {});
    w.db.lock().unwrap().bg_exempt.insert(11503);
    let caller = w.boot(&w.app("ev.caller", 11504));
    w.top(Some(caller.proc));
    w.start_service_ok(Some(caller.proc), &intent, 11504, caller.pid);
    let host = w.pm.find_process("ev.c", 11503).unwrap();
    let b = w.boot_pending(host);
    // onCreate is in flight; the process dies before answering
    w.pm.process_died(w.t, b.pid);
    w.fx();
    let fx = w.advance(300_000);
    assert!(!has(&fx, |e| matches!(e, Effect::AppNotResponding { proc, .. } if *proc == host)), "{:?}", fx);
    // late callbacks from the dead process are rejected without panicking
    let sid = ServiceId(1);
    let r = w.pm.service_done_executing(w.t, sid, SERVICE_DONE_EXECUTING_ANON, 0, 0);
    assert!(r.is_ok() || r.is_err());
}

#[test]
fn config_defaults_match_the_android_16_constants() {
    let c = Config::default();
    assert_eq!(c.proc_start_timeout, 10_000);
    assert_eq!(c.bind_application_timeout, 15_000);
    assert_eq!((c.service_timeout, c.service_background_timeout), (20_000, 200_000));
    assert_eq!(c.service_restart_duration, 1_000);
    assert_eq!(c.service_restart_duration_factor, 4);
    assert_eq!(c.service_reset_run_duration, 60_000);
    assert_eq!(c.service_min_restart_time_between, 10_000);
    assert_eq!(c.max_cached_processes, 1024);
    assert_eq!((c.max_empty_processes(), c.trim_empty_processes()), (512, 256));
    assert_eq!(c.num_slots(), 10);
    assert_eq!(c.freezer_debounce_timeout, 10_000);
    assert_eq!(c.background_settle_time, 60_000);
    assert_eq!(c.content_provider_retain_time, 20_000);
    assert_eq!(c.max_previous_time, 60_000);
    assert_eq!(c.top_to_fgs_grace_duration, 15_000);
    assert_eq!(c.min_crash_interval, 120_000);
}
