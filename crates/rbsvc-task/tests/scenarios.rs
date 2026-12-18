mod common;
use common::*;

use rbabi_intent::ComponentName;
use rbabi_lifecycle::*;
use rbifaces::r#gen::android::app::i_activity_client_controller::IActivityClientController;
use rbsvc_task::fakes::*;

fn two_activity_env() -> (Env, std::sync::Arc<FakeApp>) {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.example", "com.example.B", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    (env, app)
}

#[test]
fn start_requests_a_process_then_attach_launches_and_resumes() {
    let (env, app) = two_activity_env();
    let r = env.start_activity(None, "android", &launcher("com.example", "com.example.A"), None, None, -1, 0, None).unwrap();
    assert_eq!(r, 0, "START_SUCCESS");
    // the process is requested, nothing is sent yet
    let reqs = env.starter.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!((reqs[0].process_name.as_str(), reqs[0].uid, reqs[0].is_top), ("com.example", 10100, true));
    assert_eq!(reqs[0].application_info.as_ref().unwrap().uid, 10100);
    assert_eq!(app.count(), 0);
    // window manager and shell heard about the new activity/task
    assert!(matches!(env.wm.events()[0], WmEvent::Added { task: 1, .. }));
    assert!(matches!(&env.shell.events()[0], ShellEvent::Created { task: 1, .. }));

    env.attach(&app);
    let txs = app.take();
    assert_eq!(flat(&txs, &env), vec!["Launch(A)+Resume(A)", "TopResumed(A,true)"]);
    let launch = launch_of(&txs[0]).unwrap();
    // the first activity of a process carries the controller binder
    assert!(launch.activity_client_controller.is_some());
    assert!(launch.activity_client_controller.as_ref().unwrap().0.ptr_eq(&env.acc));
    assert_eq!(launch.intent.component.as_ref().unwrap().class_name(), "com.example.A");
    assert_eq!(launch.info.component.item.name.as_deref(), Some("com.example.A"));
    assert_eq!(launch.info.component.application_info.uid, 10100);
    assert!(launch.is_forward);
    assert_eq!(launch.display_id, 0);
    assert_eq!(launch.cur_config.density_dpi, 420);
    assert_eq!(launch.override_config.window_configuration.windowing_mode, 5);
    // the token the app got is the token the WM got
    assert_eq!(env.svc.activity_for_binder(&launch.activity_token.0), Some(rbtask::ActivityToken(1)));
    // the tail item is the lifecycle request
    assert!(matches!(txs[0].lifecycle_state_request(), Some(ClientTransactionItem::ResumeActivity(_))));
}

#[test]
fn the_app_reports_back_and_a_second_activity_pauses_then_launches() {
    let (env, app) = two_activity_env();
    env.start_activity(None, "android", &launcher("com.example", "com.example.A"), None, None, -1, 0, None).unwrap();
    env.attach(&app);
    let first = env.autorespond(&app);
    assert_eq!(first, vec!["Launch(A)+Resume(A)", "TopResumed(A,true)"]);
    assert_eq!(env.svc.with_core(|c| c.activity_state(rbtask::ActivityToken(1))), Some(rbtask::ActivityState::Resumed));

    // A starts B (Context.startActivity from an activity: resultTo = A's token, no result requested)
    let a_tok = env.token_binder_of(&ComponentName::new("com.example", "com.example.A")).unwrap();
    let r = env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a_tok), None, -1, 0, None).unwrap();
    assert_eq!(r, 0);
    let seq = env.autorespond(&app);
    // A is paused first (and the app answers), then B is launched and resumed; A then stops
    assert_eq!(seq[0], "TopResumed(A,false)+Pause(A)", "{seq:?}");
    assert!(seq.iter().any(|s| s == "Launch(B)+Resume(B)"), "{seq:?}");
    assert!(seq.iter().any(|s| s.starts_with("Stop(A)")), "{seq:?}");
    let states = env.svc.with_core(|c| (c.activity_state(rbtask::ActivityToken(1)), c.activity_state(rbtask::ActivityToken(2))));
    assert_eq!(states.1, Some(rbtask::ActivityState::Resumed));
    // only one process was ever started
    assert_eq!(env.starter.requests().len(), 1);

    // back: B finishes, A comes back, B is destroyed
    let b_tok = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    let finished = env.as_app(&app, |p| p.finish_activity(&b_tok, 0, &rbabi_intent::Intent::new(), 0).unwrap());
    // ^ generated proxy path (non-null data); the Java null path is tested separately
    assert!(finished);
    let seq = env.autorespond(&app);
    assert!(seq.iter().any(|s| s.contains("Pause(B,finishing")), "{seq:?}");
    assert!(seq.iter().any(|s| s.contains("Resume(A)")), "{seq:?}");
    assert!(seq.iter().any(|s| s.starts_with("Destroy(B,finished")), "{seq:?}");
    assert_eq!(env.svc.with_core(|c| c.activity_exists(rbtask::ActivityToken(2))), false, "B is gone after activityDestroyed");
    assert!(env.wm.events().iter().any(|e| matches!(e, WmEvent::Removed { id, .. } if id.0 == 2)));
    assert_eq!(env.svc.with_core(|c| c.check_invariants()), Ok(()));
}

// ======================================================================================================
// results, new intents, errors
// ======================================================================================================

use rbabi_intent::Intent;

fn started_ab() -> (Env, std::sync::Arc<FakeApp>, rbbinder::SpIBinder) {
    let (env, app) = two_activity_env();
    let a = env.boot(&app, "com.example.A");
    (env, app, a)
}

/// Records the grants the task service asks for.
#[derive(Default)]
struct Grants(std::sync::Mutex<Vec<(i32, i32, String, i32)>>);

impl rbsvc_task::service::UriGrantHook for Grants {
    fn grant(&self, intent: &Intent, from_uid: i32, to_package: &str, user: i32) {
        self.0.lock().unwrap().push((intent.flags, from_uid, to_package.to_string(), user));
    }
}

#[test]
fn uri_grants_follow_starts_and_results_that_ask_for_them() {
    use rbabi_intent::Uri;
    let (env, app, a) = started_ab();
    let grants = std::sync::Arc::new(Grants::default());
    env.svc.set_uri_grant_hook(grants.clone());
    let uri = Uri::parse("content://com.example.docs/document/1");
    // startActivity(B) with FLAG_GRANT_READ_URI_PERMISSION: the caller's uid hands the URI to B's package
    let mut i = explicit("com.example", "com.example.B");
    i.data = Some(uri.clone());
    i.flags = 1;
    assert_eq!(env.start_activity(Some(&app), "com.example", &i, Some(&a), None, 7, 0, None).unwrap(), 0);
    env.autorespond(&app);
    // a start without the flag grants nothing
    assert_eq!(grants.0.lock().unwrap().clone(), vec![(1, 10100, "com.example".to_string(), 0)]);
    // B finishes with a result that carries the flag: the activity that asked (A, package com.example) is the target, the grantor is B's uid
    let b = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    let mut data = Intent::with_action("result.ACTION");
    data.data = Some(uri);
    data.flags = 1;
    let ok = env.acc_raw(&app, 15, false, |d| {
        d.write_strong_binder(Some(&b));
        d.write_i32(-1);
        rbbinder::parcelable::write_typed_object(d, Some(&data));
        d.write_i32(0);
    });
    assert!(ok.unwrap().read_bool().unwrap());
    let g = grants.0.lock().unwrap().clone();
    assert_eq!(g.len(), 2, "{g:?}");
    assert_eq!((g[1].0, g[1].1, g[1].2.as_str()), (1, 10100, "com.example"));
}

#[test]
fn start_for_result_delivers_the_result_to_the_caller_before_it_resumes() {
    let (env, app, a) = started_ab();
    // startActivityForResult(B, requestCode 7), who = null
    assert_eq!(env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a), None, 7, 0, None).unwrap(), 0);
    env.autorespond(&app);
    let b = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    // B: setResult(RESULT_OK, data) then finish. Java passes the result Intent, finishTask = DONT_FINISH
    let mut data = Intent::with_action("result.ACTION");
    data.extras_mut().put_int("answer", 42);
    let ok = env.acc_raw(&app, 15, false, |d| {
        d.write_strong_binder(Some(&b));
        d.write_i32(-1);
        rbbinder::parcelable::write_typed_object(d, Some(&data));
        d.write_i32(0);
    });
    assert!(ok.unwrap().read_bool().unwrap());
    let mut seen = Vec::new();
    loop {
        let txs = app.take();
        if txs.is_empty() {
            break;
        }
        for tx in &txs {
            seen.push(env.describe(tx));
            for item in &tx.items {
                if let ClientTransactionItem::ActivityResult(r) = item {
                    let res = r.results.as_ref().unwrap();
                    assert_eq!(res.len(), 1);
                    assert_eq!((res[0].request_code, res[0].result_code), (7, -1));
                    assert_eq!(res[0].data.as_ref().unwrap().action.as_deref(), Some("result.ACTION"));
                    assert_eq!(res[0].data.as_ref().unwrap().extras.as_ref().unwrap().get_int("answer"), 42, "extras survive");
                }
                // play the client for each item
            }
            for item in &tx.items {
                env.respond_pub(&app, item);
            }
        }
    }
    let joined = seen.join(" | ");
    let ri = joined.find("Result(A)").expect(&joined);
    let re = joined.find("Resume(A)").expect(&joined);
    assert!(ri < re, "ActivityResult before Resume: {joined}");
}

#[test]
fn single_top_restart_delivers_new_intent_instead_of_a_new_instance() {
    let env = Env::new();
    let mut i = ActivityInfoBuilder::new("com.example", "com.example.Top", 10100).launch_mode(1).build();
    i.component.exported = true;
    env.resolver.add_activity(i);
    let app = FakeApp::new(500, 10100, "com.example");
    let t = env.boot(&app, "com.example.Top");
    let mut again = explicit("com.example", "com.example.Top");
    again.extras_mut().put_string("k", "second");
    again.add_flags(rbtask::flags::SINGLE_TOP as i32);
    let r = env.start_activity(Some(&app), "com.example", &again, Some(&t), None, -1, 0, None).unwrap();
    assert_eq!(r, rbtask::start::START_DELIVERED_TO_TOP);
    let txs = app.take();
    let ni = txs.iter().flat_map(|t| t.items.iter()).find_map(|i| match i {
        ClientTransactionItem::NewIntent(n) => Some(n.clone()),
        _ => None,
    }).expect("NewIntent");
    assert!(ni.resume, "the activity is resumed: it must stay resumed");
    let intents = ni.intents.unwrap();
    assert_eq!(intents[0].intent.extras.as_ref().unwrap().get_string("k"), Some("second"));
    assert_eq!(env.svc.with_core(|c| c.all_activities().len()), 1);
}

#[test]
fn unresolved_and_missing_components_return_the_start_error_codes() {
    let (env, _app, _a) = started_ab();
    // implicit, nothing handles it
    let mut i = Intent::with_action("no.such.ACTION");
    assert_eq!(env.start_activity(None, "android", &i, None, None, -1, 0, None).unwrap(), rbtask::start::START_INTENT_NOT_RESOLVED);
    // explicit component the package manager does not know
    i = explicit("com.example", "com.example.Gone");
    assert_eq!(env.start_activity(None, "android", &i, None, None, -1, 0, None).unwrap(), rbtask::start::START_CLASS_NOT_FOUND);
}

#[test]
fn implicit_intents_resolve_through_the_filters_by_priority() {
    use rbabi_intent::IntentFilter;
    let env = Env::new();
    let mut f1 = IntentFilter::new();
    f1.add_action("com.example.VIEW");
    f1.add_category("android.intent.category.DEFAULT");
    let mut f2 = f1.clone();
    f2.set_priority(5);
    env.resolver.add_activity_with_filters(info("a.low", "a.low.V", 10200), vec![f1]);
    env.resolver.add_activity_with_filters(info("b.high", "b.high.V", 10201), vec![f2]);
    let mut i = Intent::with_action("com.example.VIEW");
    i.add_category("android.intent.category.DEFAULT");
    assert_eq!(env.start_activity(None, "android", &i, None, None, -1, 0, None).unwrap(), 0);
    let reqs = env.starter.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].package, "b.high", "the higher priority filter wins");
}

#[test]
fn security_unexported_activity_calling_package_and_unknown_thread() {
    let env = Env::new();
    env.resolver.add_activity(ActivityInfoBuilder::new("com.secret", "com.secret.S", 10300).exported(false).build());
    env.add("com.example", "com.example.A", 10100);
    env.resolver.set_uid_packages(10100, &["com.example"]);
    let app = FakeApp::new(500, 10100, "com.example");
    env.attach(&app);
    // not exported from another uid: SecurityException
    let e = env.start_activity(Some(&app), "com.example", &explicit("com.secret", "com.secret.S"), None, None, -1, 0, None).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    assert!(format!("{e}").contains("not exported"), "{e}");
    // the callingPackage must belong to the calling uid
    let e = env.start_activity(Some(&app), "com.evil", &explicit("com.example", "com.example.A"), None, None, -1, 0, None).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    assert!(format!("{e}").contains("does not belong"), "{e}");
    // a caller thread the service does not know: START_PERMISSION_DENIED
    let stranger = FakeApp::new(501, 10100, "com.example");
    let r = env.start_activity(Some(&stranger), "com.example", &explicit("com.example", "com.example.A"), None, None, -1, 0, None).unwrap();
    assert_eq!(r, rbtask::start::START_PERMISSION_DENIED);
}

#[test]
fn null_arguments_the_generated_stub_would_reject_are_accepted() {
    // The same start with every nullable argument null, through the *generated proxy* (which cannot write
    // nulls) is impossible; through Java's wire form (what ActivityThread/Instrumentation send) it must work.
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    let r = env.start_activity(None, "android", &explicit("com.example", "com.example.A"), None, None, -1, 0, None);
    assert_eq!(r.unwrap(), 0);
}

#[test]
fn an_options_bundle_with_avoid_move_to_front_starts_in_the_background() {
    let (env, app, _a) = started_ab();
    let mut o = rbabi_lifecycle::ActivityOptions::default();
    o.avoid_move_to_front = true;
    let ob = o.to_bundle();
    // from the shell, a new task in the background
    let mut i = explicit("com.example", "com.example.B");
    i.add_flags(rbtask::flags::NEW_TASK as i32 | rbtask::flags::MULTIPLE_TASK as i32);
    assert_eq!(env.start_activity(None, "android", &i, None, None, -1, 0, Some(&ob)).unwrap(), 0);
    env.autorespond(&app);
    // A keeps the focus: it never got a TopResumed(false)
    let a_state = env.svc.with_core(|c| c.activity_state(rbtask::ActivityToken(1)));
    assert_eq!(a_state, Some(rbtask::ActivityState::Resumed));
}

#[test]
fn process_death_removes_unsaved_activities_and_a_new_start_relaunches() {
    let (env, app, _a) = started_ab();
    env.svc.process_died(app.pid);
    assert_eq!(env.svc.directory().len(), 0);
    // no saved state (it never stopped): the record is gone
    assert_eq!(env.svc.with_core(|c| c.all_activities().len()), 0, "{}", states(&env));
    // starting again asks for a new process
    let before = env.starter.requests().len();
    assert_eq!(env.start_activity(None, "android", &launcher("com.example", "com.example.A"), None, None, -1, 0, None).unwrap(), 0);
    assert_eq!(env.starter.requests().len(), before + 1);
    let app2 = FakeApp::new(501, 10100, "com.example");
    env.attach(&app2);
    assert_eq!(env.autorespond(&app2)[0], "Launch(A)+Resume(A)");
}

#[test]
fn a_stopped_activity_with_saved_state_is_relaunched_with_its_bundle_after_the_process_dies() {
    let (env, app, _a) = started_ab();
    // A starts B: A pauses and stops, the (fake) app reports its state in activityStopped
    let a_tok = env.token_binder_of(&ComponentName::new("com.example", "com.example.A")).unwrap();
    env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a_tok), None, -1, 0, None).unwrap();
    env.autorespond(&app);
    assert!(states(&env).contains("A:Stopped"), "{}", states(&env));
    let reqs = env.starter.requests().len();
    env.svc.process_died(app.pid);
    // A (with state) survives the death; B (resumed, no state) does not; the task is visible, so A is
    // restarted at once: it needs a process
    assert_eq!(env.svc.with_core(|c| c.all_activities().len()), 1, "{}", states(&env));
    assert!(env.starter.requests().len() > reqs, "a restart needs a process");
    let app2 = FakeApp::new(502, 10100, "com.example");
    env.attach(&app2);
    let txs = app2.take();
    let launch = txs.iter().find_map(launch_of).expect("relaunch");
    let st = launch.state.as_ref().expect("saved instance state");
    assert_eq!(st.get_string("saved"), Some("yes"));
}

#[test]
fn a_failed_fork_cancels_the_waiting_activity() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    *env.starter.fail.lock().unwrap() = true;
    assert_eq!(env.start_activity(None, "android", &launcher("com.example", "com.example.A"), None, None, -1, 0, None).unwrap(), 0);
    assert_eq!(env.svc.with_core(|c| c.all_activities().len()), 0, "the record is finished when the process cannot start");
}

#[test]
fn an_app_that_never_answers_pause_is_timed_out_after_500ms() {
    let (env, app, a) = started_ab();
    env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a), None, -1, 0, None).unwrap();
    // the app got the pause but does not answer
    let txs = app.take();
    assert!(flat(&txs, &env).iter().any(|s| s.contains("Pause(A)")), "{:?}", flat(&txs, &env));
    assert!(states(&env).contains("A:Pausing"));
    env.clock.advance(499);
    env.svc.tick();
    assert!(states(&env).contains("A:Pausing"));
    env.clock.advance(2);
    env.svc.tick();
    // the launch of B follows without the answer
    assert!(!states(&env).contains("A:Pausing"), "{}", states(&env));
    assert!(flat(&app.take(), &env).iter().any(|s| s.contains("Launch(B)")));
}

#[test]
fn back_presses_ask_the_app_to_finish_through_the_callback() {
    let (env, app, a) = started_ab();
    env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a), None, -1, 0, None).unwrap();
    env.autorespond(&app);
    let b = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    let (cb, calls) = recorder("android.app.IRequestFinishCallback");
    env.as_app(&app, |p| {
        p.on_back_pressed(&b, &cb).unwrap();
    });
    let c = calls.lock().unwrap();
    assert_eq!(c.len(), 1, "requestFinish() is sent to the callback");
    assert_eq!(c[0].0, 1);
}

#[test]
fn back_on_the_root_activity_of_a_shell_launched_task_moves_the_task_to_the_back() {
    let (env, app, a) = started_ab();
    let (cb, calls) = recorder("android.app.IRequestFinishCallback");
    env.as_app(&app, |p| {
        p.on_back_pressed(&a, &cb).unwrap();
    });
    assert!(calls.lock().unwrap().is_empty(), "no requestFinish: the launcher-started root goes to the back");
    assert!(env.shell.events().iter().any(|e| matches!(e, ShellEvent::ToBack(1))), "{:?}", env.shell.events());
}
