mod common;
use common::*;

use std::sync::Arc;

use rbabi_intent::{ComponentName, Intent, ParceledListSlice};
use rbabi_lifecycle::*;
use rbbinder::{Parcelable, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_activity_task_manager::{ActivityTaskManagerProxy, IActivityTaskManager};
use rbsvc_task::fakes::*;
use rbsvc_task::*;

fn env_with_two_tasks() -> (Env, Arc<FakeApp>, Arc<FakeApp>) {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.other", "com.other.O", 10200);
    let a = FakeApp::new(500, 10100, "com.example");
    let o = FakeApp::new(600, 10200, "com.other");
    env.boot(&a, "com.example.A");
    assert_eq!(env.start_activity(None, "android", &launcher("com.other", "com.other.O"), None, None, -1, 0, None).unwrap(), 0);
    env.attach(&o);
    env.autorespond(&o);
    (env, a, o)
}

fn get_tasks(env: &Env, pid: i32, uid: i32) -> Vec<RunningTaskInfo> {
    let mut r = env
        .call(&env.atm, ATM, 25, pid, uid, false, |d| {
            d.write_i32(50);
            d.write_bool(false);
            d.write_bool(false);
            d.write_i32(0);
        })
        .unwrap();
    rbbinder::parcelable::read_typed_list::<RunningTaskInfo>(&mut r).unwrap().unwrap()
}

fn get_recents(env: &Env, pid: i32, uid: i32) -> Vec<RecentTaskInfo> {
    let mut r = env
        .call(&env.atm, ATM, 27, pid, uid, false, |d| {
            d.write_i32(50);
            d.write_i32(0);
            d.write_i32(0);
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "a parcelable return is marked");
    ParceledListSlice::<RecentTaskInfo>::read_checked(&mut r).unwrap().items
}

#[test]
fn get_tasks_returns_running_task_infos_top_first_filtered_by_caller_permission() {
    let (env, _a, _o) = env_with_two_tasks();
    // system sees everything
    let all = get_tasks(&env, 1, 1000);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].task.top_activity.as_ref().unwrap().class_name(), "com.other.O", "top of the z-order first");
    let t = &all[1].task;
    assert_eq!(t.task_id, 1);
    assert!(t.is_running && t.is_visible);
    assert_eq!(t.base_intent.as_ref().unwrap().component.as_ref().unwrap().class_name(), "com.example.A");
    assert_eq!(t.effective_uid, 10100);
    assert_eq!(t.num_activities, 1);
    assert_eq!(t.configuration.window_configuration.windowing_mode, 5);
    assert_eq!(t.top_activity_type, 1);
    assert_eq!(t.parent_task_id, -1);
    assert_eq!(t.display_id, 0);
    // an app with GET_TASKS-less permission (deny the real one) sees only its own task
    // (AllowAll grants REAL_GET_TASKS, so use a denying checker below); here: uid 10100 is granted -> sees both
    assert_eq!(get_tasks(&env, 500, 10100).len(), 2);
}

#[test]
fn an_app_without_real_get_tasks_sees_only_its_own_tasks() {
    struct Deny;
    impl PermissionChecker for Deny {
        fn check_permission(&self, p: &str, _: i32, _: i32) -> bool {
            !p.contains("GET_TASKS")
        }
    }
    let clock = Arc::new(ManualClock::new());
    let resolver = FakePackageResolver::new();
    resolver.add_activity(info("com.example", "com.example.A", 10100));
    resolver.add_activity(info("com.other", "com.other.O", 10200));
    let hosts = Hosts {
        resolver: Arc::new(resolver),
        starter: Arc::new(RecordingProcessStarter::new()),
        wm: Arc::new(NoopWm),
        shell: Arc::new(NoopShell),
        clock,
        permissions: Arc::new(Deny),
    };
    let svc = TaskService::new(TaskServiceConfig::default(), hosts);
    let mut i = Intent::new();
    i.set_component(Some(ComponentName::new("com.example", "com.example.A")));
    svc.start_activity_as_shell(&i, 0).unwrap();
    let mut j = Intent::new();
    j.set_component(Some(ComponentName::new("com.other", "com.other.O")));
    svc.start_activity_as_shell(&j, 0).unwrap();
    assert_eq!(svc.running_tasks(50, 1000).len(), 2);
    let mine = svc.running_tasks(50, 10100);
    // the tasks have no running process here, but the filter is by the task's owner uid
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].task.effective_uid, 10100);
}

#[test]
fn get_recent_tasks_returns_a_parceled_list_and_a_removed_task_stays_with_id_minus_one() {
    let (env, _a, _o) = env_with_two_tasks();
    let r = get_recents(&env, 1, 1000);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].task.task_id, 2, "most recent first");
    assert_eq!((r[0].id, r[0].persistent_id), (2, 2));
    assert_eq!(r[0].task.real_activity.as_ref().unwrap().package_name(), "com.other");
    // remove task 2 through the generated proxy
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    assert!(rbbinder::with_calling_identity(1, 1000, || atm.remove_task(2)).unwrap());
    env.autorespond(&_o);
    let r = get_recents(&env, 1, 1000);
    // the task was removed from recents too (removeTask drops it)
    assert!(r.iter().all(|t| t.task.task_id != 2), "{:?}", r.iter().map(|t| t.task.task_id).collect::<Vec<_>>());
}

#[test]
fn remove_task_destroys_the_activities_and_closes_the_window() {
    let (env, a, _o) = env_with_two_tasks();
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    assert!(rbbinder::with_calling_identity(1, 1000, || atm.remove_task(1)).unwrap());
    let seq = env.autorespond(&a);
    assert!(seq.iter().any(|s| s.contains("Destroy(A,finished)")), "{seq:?}");
    assert!(env.shell.events().iter().any(|e| matches!(e, ShellEvent::Removed(1))));
    assert!(!rbbinder::with_calling_identity(1, 1000, || atm.remove_task(77)).unwrap(), "unknown task");
}

#[test]
fn task_stack_listeners_hear_created_front_description_and_removal() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.other", "com.other.O", 10200);
    let (l, seen) = task_listener();
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    rbbinder::with_calling_identity(1, 1000, || atm.register_task_stack_listener(&l)).unwrap();
    assert_eq!(env.svc.listener_count(), 1);
    let a = FakeApp::new(500, 10100, "com.example");
    env.boot(&a, "com.example.A");
    let s = seen.lock().unwrap().clone();
    assert!(s.contains(&"created(1,com.example/.A)".to_string()), "{s:?}");
    assert!(s.contains(&"stackChanged".to_string()) || s.contains(&"recentsUpdated".to_string()), "{s:?}");
    // a second task comes to the front: onTaskMovedToFront(RunningTaskInfo) is a hand-built transaction
    let o = FakeApp::new(600, 10200, "com.other");
    env.start_activity(None, "android", &launcher("com.other", "com.other.O"), None, None, -1, 0, None).unwrap();
    env.attach(&o);
    env.autorespond(&o);
    let s = seen.lock().unwrap().clone();
    assert!(s.iter().any(|x| x.starts_with("created(2,")), "{s:?}");
    // set a task description: the label is in the next RunningTaskInfo
    let tok = env.token_binder_of(&ComponentName::new("com.other", "com.other.O")).unwrap();
    let td = TaskDescription { label: Some("Other label".into()), color_primary: 0xff112233u32 as i32, ..Default::default() };
    env.call(&env.acc, ACC, 49, 600, 10200, false, |d| {
        d.write_strong_binder(Some(&tok));
        rbbinder::parcelable::write_typed_object(d, Some(&td));
    })
    .unwrap();
    let s = seen.lock().unwrap().clone();
    assert!(s.iter().any(|x| x == "descriptionChanged(2,top=com.other/.O,label=Other label)"), "{s:?}");
    let r = get_recents(&env, 1, 1000);
    assert_eq!(r[0].task.task_description.as_ref().unwrap().label.as_deref(), Some("Other label"));
    assert_eq!(r[0].task.task_description.as_ref().unwrap().color_primary, 0xff112233u32 as i32);
    // removal
    rbbinder::with_calling_identity(1, 1000, || atm.remove_task(2)).unwrap();
    env.autorespond(&o);
    assert!(seen.lock().unwrap().iter().any(|x| x == "removed(2)"), "{:?}", seen.lock().unwrap());
    // unregister
    rbbinder::with_calling_identity(1, 1000, || atm.unregister_task_stack_listener(&l)).unwrap();
    assert_eq!(env.svc.listener_count(), 0);
}

#[test]
fn moved_to_front_and_back_carry_a_decodable_running_task_info() {
    let (env, _a, _o) = env_with_two_tasks();
    let (l, seen) = task_listener();
    env.svc.register_task_stack_listener(l);
    // bring task 1 to front through the binder (moveTaskToFront with null options, as Java sends it)
    env.call(&env.atm, ATM, 26, 500, 10100, false, |d| {
        d.write_strong_binder(None);
        d.write_string16(Some("com.example"));
        d.write_i32(1);
        d.write_i32(0);
        d.write_i32(0); // options null
    })
    .unwrap();
    let s = seen.lock().unwrap().clone();
    assert!(s.iter().any(|x| x == "movedToFront(1,top=com.example/.A,label=)"), "{s:?}");
    // the shell minimises it
    env.svc.move_task_to_back(1);
    let s = seen.lock().unwrap().clone();
    assert!(s.iter().any(|x| x.starts_with("movedToBack(1,")), "{s:?}");
}

#[test]
fn move_task_to_front_requires_reorder_tasks() {
    struct Deny;
    impl PermissionChecker for Deny {
        fn check_permission(&self, p: &str, _: i32, _: i32) -> bool {
            p != "android.permission.REORDER_TASKS"
        }
    }
    let env = Env::new();
    // a service with a denying checker
    let hosts = Hosts {
        resolver: Arc::new(env.resolver.clone()),
        starter: Arc::new(env.starter.clone()),
        wm: Arc::new(NoopWm),
        shell: Arc::new(NoopShell),
        clock: env.clock.clone(),
        permissions: Arc::new(Deny),
    };
    let svc = TaskService::new(TaskServiceConfig::default(), hosts);
    let atm = svc.atm_binder();
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token(ATM);
    d.write_strong_binder(None);
    d.write_string16(Some("com.example"));
    d.write_i32(1);
    d.write_i32(0);
    d.write_i32(0);
    let mut r = rbbinder::with_calling_identity(500, 10100, || atm.transact(26, &d, 0)).unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    assert!(format!("{e}").contains("REORDER_TASKS"), "{e}");
}

#[test]
fn nullable_returns_are_null_not_empty() {
    let (env, app) = {
        let env = Env::new();
        env.add("com.example", "com.example.A", 10100);
        env.add("com.example", "com.example.B", 10100);
        let app = FakeApp::new(500, 10100, "com.example");
        (env, app)
    };
    let a = env.boot(&app, "com.example.A");
    // A was launched by the shell (uid 1000, package "android"); getCallingPackage is the *caller of
    // startActivityForResult* and is null without a result target
    let mut r = env.acc_raw(&app, 26, false, |d| d.write_strong_binder(Some(&a))).unwrap();
    assert_eq!(r.read_string16().unwrap(), None, "getCallingPackage: null without a result caller");
    let mut r = env.acc_raw(&app, 25, false, |d| d.write_strong_binder(Some(&a))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0, "getCallingActivity: null object");
    let mut r = env.acc_raw(&app, 29, false, |d| d.write_strong_binder(Some(&a))).unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("android"), "getLaunchedFromPackage");
    let mut r = env.acc_raw(&app, 24, false, |d| d.write_strong_binder(Some(&a))).unwrap();
    assert!(r.read_strong_binder().unwrap().is_none(), "no activity below the root");
    // B for result from A: now the calling package/activity are A's
    env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a), None, 9, 0, None).unwrap();
    env.autorespond(&app);
    let b = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    let mut r = env.acc_raw(&app, 26, false, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("com.example"));
    let mut r = env.acc_raw(&app, 25, false, |d| d.write_strong_binder(Some(&b))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(ComponentName::read_from_parcel(&mut r).unwrap().class_name(), "com.example.A");
    let mut r = env.acc_raw(&app, 24, false, |d| d.write_strong_binder(Some(&b))).unwrap();
    let below = r.read_strong_binder().unwrap().expect("A is below B");
    assert!(below.ptr_eq(&a));
}

#[test]
fn unknown_tokens_and_wrong_interfaces_are_harmless() {
    let (env, app, _o) = env_with_two_tasks();
    let bogus = rbsvc_task::binders::PlainBinder::new_binder("x");
    // every query answers a default; nothing panics
    let mut r = env.acc_raw(&app, 22, false, |d| {
        d.write_strong_binder(Some(&bogus));
        d.write_bool(false);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), -1, "getTaskForActivity of a stranger");
    env.acc_raw(&app, 1, true, |d| {
        d.write_strong_binder(Some(&bogus));
        d.write_i32(0);
        d.write_bool(false);
    })
    .unwrap();
    let mut r = env.acc_raw(&app, 15, false, |d| {
        d.write_strong_binder(Some(&bogus));
        d.write_i32(0);
        d.write_i32(0);
        d.write_i32(0);
    })
    .unwrap();
    assert!(!r.read_bool().unwrap());
    // a request for another interface is a SecurityException
    let e = env.call(&env.atm, "android.app.IActivityManager", 25, 1, 1000, false, |_| {}).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    // an unknown code is UNKNOWN_TRANSACTION
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token(ATM);
    assert_eq!(env.atm.transact(9999, &d, 0).unwrap_err(), rbbinder::status::UNKNOWN_TRANSACTION);
}

#[test]
fn finish_with_null_result_data_and_navigate_up_with_null_result_data() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.example", "com.example.B", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    let a = env.boot(&app, "com.example.A");
    env.start_activity(Some(&app), "com.example", &explicit("com.example", "com.example.B"), Some(&a), None, -1, 0, None).unwrap();
    env.autorespond(&app);
    let b = env.token_binder_of(&ComponentName::new("com.example", "com.example.B")).unwrap();
    // Activity.finish(): finishActivity(token, RESULT_CANCELED, null, DONT_FINISH_TASK_WITH_ACTIVITY)
    let mut r = env
        .acc_raw(&app, 15, false, |d| {
            d.write_strong_binder(Some(&b));
            d.write_i32(0);
            d.write_i32(0);
            d.write_i32(0);
        })
        .unwrap();
    assert!(r.read_bool().unwrap());
    env.autorespond(&app);
    assert!(!states(&env).contains("B:"), "B is gone: {}", states(&env));
    // navigateUpTo(A -> A) with null result data (nothing to do but must not be rejected)
    let mut r = env
        .acc_raw(&app, 13, false, |d| {
            d.write_strong_binder(Some(&a));
            rbbinder::parcelable::write_typed_object(d, Some(&explicit("com.example", "com.example.A")));
            d.write_string16(None);
            d.write_i32(0);
            d.write_i32(0); // resultData null
        })
        .unwrap();
    let _ = r.read_bool().unwrap();
}

#[test]
fn start_activities_starts_each_intent() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.example", "com.example.B", 10100);
    let i1 = explicit("com.example", "com.example.A");
    let i2 = explicit("com.example", "com.example.B");
    let mut r = env
        .call(&env.atm, ATM, 2, 900, 1000, false, |d| {
            d.write_strong_binder(None);
            d.write_string16(Some("android"));
            d.write_string16(None);
            d.write_i32(2);
            for i in [&i1, &i2] {
                rbbinder::parcelable::write_typed_object(d, Some(i));
            }
            d.write_string_array(Some(&[None, None]));
            d.write_strong_binder(None);
            d.write_i32(0); // options null
            d.write_i32(0); // userId
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    assert_eq!(env.svc.with_core(|c| c.all_activities().len()), 2);
}

#[test]
fn start_activity_and_wait_returns_a_wait_result() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    let i = explicit("com.example", "com.example.A");
    let mut r = env
        .call(&env.atm, ATM, 6, 900, 1000, false, |d| {
            d.write_strong_binder(None);
            d.write_string16(Some("android"));
            d.write_string16(None);
            rbbinder::parcelable::write_typed_object(d, Some(&i));
            d.write_string16(None);
            d.write_strong_binder(None);
            d.write_string16(None);
            d.write_i32(-1);
            d.write_i32(0);
            d.write_i32(0);
            d.write_i32(0);
            d.write_i32(0);
        })
        .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    let w = WaitResult::read_from_parcel(&mut r).unwrap();
    assert_eq!(w.result, 0);
    assert_eq!(w.who.unwrap().class_name(), "com.example.A");
}

#[test]
fn the_non_first_activity_of_a_process_has_no_controller_and_a_second_process_gets_its_own() {
    let (env, a, o) = env_with_two_tasks();
    // both processes got the controller in their first launch (checked via the autorespond hook)
    assert!(a.controller.lock().unwrap().is_some());
    assert!(o.controller.lock().unwrap().is_some());
    // another activity in A's process: no controller
    env.add("com.example", "com.example.C", 10100);
    let a_tok = env.token_binder_of(&ComponentName::new("com.example", "com.example.A")).unwrap();
    env.start_activity(Some(&a), "com.example", &explicit("com.example", "com.example.C"), Some(&a_tok), None, -1, 0, None).unwrap();
    let txs = env.drain(&a);
    let launch = txs.iter().find_map(launch_of).expect("C is launched after A pauses");
    assert!(launch.activity_client_controller.is_none());
}

#[test]
fn a_send_that_fails_with_dead_object_is_a_process_death() {
    use rbbinder::{Parcel, Remotable, StatusT};
    struct Dead;
    impl Remotable for Dead {
        fn descriptor(&self) -> String {
            "android.app.IApplicationThread".into()
        }
        fn on_transact(&self, _: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> StatusT {
            rbbinder::status::DEAD_OBJECT
        }
    }
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    env.start_activity(None, "android", &launcher("com.example", "com.example.A"), None, None, -1, 0, None).unwrap();
    let thread = SpIBinder::Local(Arc::new(Dead));
    env.svc.process_attached(500, 10100, "com.example", thread);
    let (sent, failed) = env.svc.transaction_counts();
    assert!(sent >= 1 && failed >= 1);
    assert!(env.svc.directory().by_pid(500).is_none(), "the dead process was dropped");
    // the activity (never reported resumed, no state) is gone with it; a new process was requested for the restart? no: removed
    assert_eq!(env.svc.with_core(|c| c.check_invariants()), Ok(()));
}

#[test]
fn resizing_a_task_changes_the_configuration_by_relaunch_or_callback() {
    let env = Env::new();
    // A handles screen size changes itself; B does not
    let size = (rbtask::config_bits::SCREEN_SIZE | rbtask::config_bits::SMALLEST_SCREEN_SIZE | rbtask::config_bits::ORIENTATION | rbtask::config_bits::SCREEN_LAYOUT) as i32;
    env.resolver.add_activity(ActivityInfoBuilder::new("com.example", "com.example.A", 10100).config_changes(size).build());
    env.add("com.example", "com.example.B", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    env.boot(&app, "com.example.A");
    let b_task_intent = {
        let mut i = launcher("com.example", "com.example.B");
        i.add_flags(rbtask::flags::NEW_TASK as i32 | rbtask::flags::MULTIPLE_TASK as i32);
        i
    };
    env.start_activity(None, "android", &b_task_intent, None, None, -1, 0, None).unwrap();
    env.autorespond(&app);
    let new = rbtask::Configuration { bounds: [0, 0, 540, 1170], screen_width_dp: 205, screen_height_dp: 445, ..rbtask::Configuration::default() };
    env.svc.set_task_configuration(1, new.clone());
    env.svc.set_task_configuration(2, new);
    let seq = env.autorespond(&app);
    assert!(seq.iter().any(|s| s == "ConfigChange(A)"), "A handles it: {seq:?}");
    assert!(seq.iter().any(|s| s.starts_with("Relaunch(B)")), "B is relaunched: {seq:?}");
}

#[test]
fn a_display_density_and_size_change_is_one_consistent_configuration_change_per_task() {
    let env = Env::new();
    // A handles screen size and density itself
    let bits = (rbtask::config_bits::SCREEN_SIZE | rbtask::config_bits::SMALLEST_SCREEN_SIZE | rbtask::config_bits::ORIENTATION | rbtask::config_bits::SCREEN_LAYOUT | rbtask::config_bits::DENSITY) as i32;
    env.resolver.add_activity(ActivityInfoBuilder::new("com.example", "com.example.A", 10100).config_changes(bits).build());
    let app = FakeApp::new(500, 10100, "com.example");
    env.svc.set_display_layout(420, 760, 160, &[]);
    env.boot(&app, "com.example.A");
    env.autorespond(&app);
    // the output went from scale 1 to 2: the window is 840 x 1520 pixels at 320 dpi, the same 420 x 760 dp
    env.svc.set_display_layout(840, 1520, 320, &[(1, [0, 0, 840, 1520])]);
    let seq = env.autorespond(&app);
    let changes = seq.iter().filter(|s| s.starts_with("ConfigChange(A)") || s.starts_with("Relaunch(A)")).count();
    assert_eq!(changes, 1, "one change, not a density change followed by a resize: {seq:?}");
    let cfg = env.svc.task_config(Some(1));
    assert_eq!((cfg.density_dpi, cfg.screen_width_dp, cfg.screen_height_dp), (320, 420, 760));
    assert_eq!((cfg.window_configuration.bounds.right, cfg.window_configuration.bounds.bottom), (840, 1520));
    // a new window size at the same density: dp follow the pixels
    env.svc.set_display_layout(1120, 760, 320, &[(1, [0, 0, 1120, 760])]);
    env.autorespond(&app);
    let cfg = env.svc.task_config(Some(1));
    assert_eq!((cfg.density_dpi, cfg.screen_width_dp, cfg.screen_height_dp), (320, 560, 380));
}

#[test]
fn a_phone_turning_is_one_configuration_change_for_the_fullscreen_tasks() {
    // the shell rotates the picture: the display is 2340 x 1080 now, the fullscreen task follows (`set_display_follow`), once; a no-op repeats nothing
    let env = Env::new();
    let bits = (rbtask::config_bits::SCREEN_SIZE | rbtask::config_bits::SMALLEST_SCREEN_SIZE | rbtask::config_bits::ORIENTATION | rbtask::config_bits::SCREEN_LAYOUT) as i32;
    env.resolver.add_activity(ActivityInfoBuilder::new("com.example", "com.example.A", 10100).config_changes(bits).build());
    let app = FakeApp::new(500, 10100, "com.example");
    env.svc.set_display_layout(1080, 2340, 420, &[]);
    env.boot(&app, "com.example.A");
    env.autorespond(&app);
    let cfg = env.svc.task_config(Some(1));
    assert_eq!((cfg.screen_width_dp, cfg.screen_height_dp, cfg.orientation), (411, 891, rbabi_app::ORIENTATION_PORTRAIT));
    env.svc.set_display_follow(2340, 1080, 420);
    let seq = env.autorespond(&app);
    assert_eq!(seq.iter().filter(|s| s.starts_with("ConfigChange(A)") || s.starts_with("Relaunch(A)")).count(), 1, "{seq:?}");
    let cfg = env.svc.task_config(Some(1));
    assert_eq!((cfg.screen_width_dp, cfg.screen_height_dp, cfg.orientation), (891, 411, rbabi_app::ORIENTATION_LANDSCAPE));
    assert_eq!((cfg.window_configuration.bounds.right, cfg.window_configuration.bounds.bottom), (2340, 1080));
    env.svc.set_display_follow(2340, 1080, 420);
    assert!(env.autorespond(&app).iter().all(|s| !s.starts_with("ConfigChange") && !s.starts_with("Relaunch")));
    // and back
    env.svc.set_display_follow(1080, 2340, 420);
    env.autorespond(&app);
    assert_eq!(env.svc.task_config(Some(1)).orientation, rbabi_app::ORIENTATION_PORTRAIT);
}

#[test]
fn update_configuration_applies_locale_and_night_mode_to_every_task() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    env.boot(&app, "com.example.A");
    let mut w = rbabi_app::Configuration::default();
    w.locale_list = rbabi_app::LocaleList::from_tags("fr-FR");
    w.ui_mode = rbabi_app::UI_MODE_TYPE_NORMAL | rbabi_app::UI_MODE_NIGHT_YES;
    w.font_scale = 1.3;
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    assert!(rbbinder::with_calling_identity(1, 1000, || atm.update_configuration(&w)).unwrap());
    let seq = env.autorespond(&app);
    assert!(seq.iter().any(|s| s.starts_with("Relaunch(A)")), "{seq:?}");
    let cfg = env.svc.task_config(Some(1));
    assert_eq!(cfg.locale_list.0, "fr-FR");
    assert_eq!(cfg.ui_mode & rbabi_app::UI_MODE_NIGHT_MASK, rbabi_app::UI_MODE_NIGHT_YES);
    assert!((cfg.font_scale - 1.3).abs() < 0.01);
}

#[test]
fn app_tasks_are_the_callers_tasks_and_can_finish_themselves() {
    let (env, a, _o) = env_with_two_tasks();
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    let tasks = rbbinder::with_calling_identity(a.pid, a.uid as u32, || atm.get_app_tasks("com.example")).unwrap();
    assert_eq!(tasks.len(), 1, "only the caller's own tasks");
    use rbifaces::r#gen::android::app::i_app_task::{AppTaskProxy, IAppTask};
    let at = AppTaskProxy::new(tasks[0].clone());
    at.finish_and_remove_task().unwrap();
    let seq = env.autorespond(&a);
    assert!(seq.iter().any(|s| s.contains("Destroy(A,finished)")), "{seq:?}");
}

fn app_task_of(env: &Env, a: &FakeApp) -> rbifaces::r#gen::android::app::i_app_task::AppTaskProxy {
    let atm = ActivityTaskManagerProxy::new(env.atm.clone());
    let tasks = rbbinder::with_calling_identity(a.pid, a.uid as u32, || atm.get_app_tasks("com.example")).unwrap();
    assert_eq!(tasks.len(), 1);
    rbifaces::r#gen::android::app::i_app_task::AppTaskProxy::new(tasks[0].clone())
}

#[test]
fn app_task_get_task_info_describes_the_task_and_only_its_owner_may_ask() {
    use rbifaces::r#gen::android::app::i_app_task::IAppTask;
    let (env, a, _o) = env_with_two_tasks();
    let at = app_task_of(&env, &a);
    // the owner (uid 10100): the RecentTaskInfo of task 1, running, with its base intent and root activity
    let ti = rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.get_task_info()).unwrap();
    assert_eq!((ti.id, ti.persistent_id, ti.task.task_id), (1, 1, 1));
    assert!(ti.task.is_running);
    assert_eq!(ti.task.real_activity.as_ref().unwrap().class_name(), "com.example.A");
    assert_eq!(ti.task.num_activities, 1);
    assert_eq!(ti.task.effective_uid, 10100);
    // the wire form is what `ActivityManager.AppTask.getTaskInfo()` reads
    let mut p = rbbinder::Parcel::new();
    rbbinder::parcelable::write_typed_object(&mut p, Some(&ti));
    p.set_data_position(0).unwrap();
    let back = rbbinder::parcelable::read_typed_object::<RecentTaskInfo>(&mut p).unwrap().unwrap();
    assert_eq!(back.persistent_id, 1);
    // another app (the other task's uid) gets a SecurityException: "does not match caller of getAppTasks()"
    let e = rbbinder::with_calling_identity(600, 10200, || at.get_task_info()).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY), "{e:?}");
    let e = rbbinder::with_calling_identity(600, 10200, || at.set_exclude_from_recents(true)).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_SECURITY));
    // system and root may
    assert!(rbbinder::with_calling_identity(1, 1000, || at.get_task_info()).is_ok());
}

#[test]
fn app_task_set_exclude_from_recents_flips_the_base_intent_flag() {
    use rbifaces::r#gen::android::app::i_app_task::IAppTask;
    let (env, a, _o) = env_with_two_tasks();
    let at = app_task_of(&env, &a);
    let recents = |env: &Env| get_recents(env, 1, 1000).iter().map(|t| t.task.task_id).collect::<Vec<_>>();
    assert!(recents(&env).contains(&1));
    rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.set_exclude_from_recents(true)).unwrap();
    let ti = rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.get_task_info()).unwrap();
    assert_ne!(ti.task.base_intent.as_ref().unwrap().flags & 0x0080_0000, 0, "FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS");
    // (whether `getRecentTasks(0)` lists it depends on its visibility: rbtask's `is_in_visible_range`, covered in rbtask's tests)
    rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.set_exclude_from_recents(false)).unwrap();
    let ti = rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.get_task_info()).unwrap();
    assert_eq!(ti.task.base_intent.as_ref().unwrap().flags & 0x0080_0000, 0, "the flag is cleared again");
    assert!(recents(&env).contains(&1));
}

#[test]
fn app_task_of_a_removed_task_says_unable_to_find_task_id() {
    use rbifaces::r#gen::android::app::i_app_task::IAppTask;
    let (env, a, _o) = env_with_two_tasks();
    let at = app_task_of(&env, &a);
    rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.finish_and_remove_task()).unwrap();
    env.autorespond(&a);
    let e = rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.get_task_info()).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT), "{e:?}");
    assert!(format!("{e:?}").contains("Unable to find task ID 1"), "{e:?}");
    let e = rbbinder::with_calling_identity(a.pid, a.uid as u32, || at.set_exclude_from_recents(true)).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT));
}

#[test]
fn start_next_matching_activity_forwards_to_the_next_handler() {
    use rbabi_intent::IntentFilter;
    let env = Env::new();
    let mut f = IntentFilter::new();
    f.add_action("com.example.SEND");
    f.add_category("android.intent.category.DEFAULT");
    let mut f_hi = f.clone();
    f_hi.set_priority(10);
    env.resolver.add_activity_with_filters(info("com.first", "com.first.S", 10100), vec![f_hi]);
    env.resolver.add_activity_with_filters(info("com.second", "com.second.S", 10200), vec![f]);
    let first = FakeApp::new(500, 10100, "com.first");
    env.resolver.set_uid_packages(10100, &["com.first"]);
    let mut i = Intent::with_action("com.example.SEND");
    i.add_category("android.intent.category.DEFAULT");
    assert_eq!(env.start_activity(None, "android", &i, None, None, -1, 0, None).unwrap(), 0);
    env.attach(&first);
    env.autorespond(&first);
    let tok = env.token_binder_of(&ComponentName::new("com.first", "com.first.S")).unwrap();
    let mut r = env
        .call(&env.atm, ATM, 4, first.pid, first.uid, false, |d| {
            d.write_strong_binder(Some(&tok));
            rbbinder::parcelable::write_typed_object(d, Some(&i));
            d.write_i32(0); // options null
        })
        .unwrap();
    assert!(r.read_bool().unwrap());
    let reqs = env.starter.requests();
    assert_eq!(reqs.last().unwrap().package, "com.second");
}

#[test]
fn the_hand_coded_tables_cover_every_method_the_generated_stubs_cannot_carry() {
    use rbifaces::r#gen::android::app::{i_activity_client_controller as acc, i_activity_task_manager as atm};
    for (name, methods, hand) in [
        ("IActivityTaskManager", atm::METHODS, rbsvc_task::atm::HAND_CODED),
        ("IActivityClientController", acc::METHODS, rbsvc_task::acc::HAND_CODED),
    ] {
        for m in methods.iter().filter(|m| !m.supported) {
            assert!(hand.iter().any(|(c, _)| *c == m.code), "{name}.{} (code {}) is unsupported by the generated stub and not hand coded", m.name, m.code);
        }
        for (c, why) in hand {
            assert!(methods.iter().any(|m| m.code == *c), "{name}: hand coded code {c} ({why}) is not a method");
        }
    }
}

#[test]
fn concurrent_clients_do_not_break_the_core() {
    let env = Env::new();
    for i in 0..8 {
        env.add(&format!("com.p{i}"), &format!("com.p{i}.A"), 10100 + i);
        env.add(&format!("com.p{i}"), &format!("com.p{i}.B"), 10100 + i);
    }
    let env = Arc::new(env);
    let apps: Vec<Arc<FakeApp>> = (0..8).map(|i| FakeApp::new(500 + i, 10100 + i, &format!("com.p{i}"))).collect();
    let mut handles = Vec::new();
    for (i, app) in apps.iter().enumerate() {
        let (env, app) = (env.clone(), app.clone());
        handles.push(std::thread::spawn(move || {
            let pkg = format!("com.p{i}");
            let a = format!("{pkg}.A");
            let intent = launcher(&pkg, &a);
            assert_eq!(env.start_activity(None, "android", &intent, None, None, -1, 0, None).unwrap(), 0);
            env.attach(&app);
            env.autorespond(&app);
            let tok = env.token_binder_of(&ComponentName::new(&pkg, &a)).unwrap();
            for _ in 0..5 {
                env.start_activity(Some(&app), &pkg, &explicit(&pkg, &format!("{pkg}.B")), Some(&tok), None, -1, 0, None).unwrap();
                env.autorespond(&app);
            }
            env.autorespond(&app);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    // settle everything: each app answers whatever is still pending
    for app in &apps {
        env.autorespond(app);
    }
    assert_eq!(env.svc.with_core(|c| c.check_invariants()), Ok(()));
    assert_eq!(env.svc.with_core(|c| c.task_z_order().len()), 8);
}

#[test]
fn the_timer_thread_fires_timeouts_by_itself() {
    use std::sync::atomic::{AtomicU64, Ordering};
    // a clock that follows real time: the pause timeout (500 ms) must fire without any input
    let env = Env::new();
    let hosts = Hosts {
        resolver: Arc::new(env.resolver.clone()),
        starter: Arc::new(env.starter.clone()),
        wm: Arc::new(NoopWm),
        shell: Arc::new(NoopShell),
        clock: Arc::new(SystemClock::new()),
        permissions: Arc::new(AllowAllPermissions),
    };
    let svc = TaskService::new(TaskServiceConfig::default(), hosts);
    let timer = svc.spawn_timer();
    env.add("com.example", "com.example.A", 10100);
    env.add("com.example", "com.example.B", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    let _ = AtomicU64::new(0).load(Ordering::Relaxed);
    let mut i = launcher("com.example", "com.example.A");
    i.add_flags(0);
    svc.start_activity_as_shell(&i, 0).unwrap();
    svc.process_attached(app.pid, app.uid, "com.example", app.thread.clone());
    // A is launching + resumed? the fake answers nothing: just wait for the launch timeout machinery to be idle
    let t0 = std::time::Instant::now();
    // the activity never reports resumed; start B on top so that A must pause, unanswered
    let mut j = explicit("com.example", "com.example.B");
    j.add_flags(0);
    svc.start_activity_as_shell(&j, 0).unwrap();
    while svc.with_core(|c| c.all_activities().iter().any(|a| c.activity_state(*a) == Some(rbtask::ActivityState::Pausing))) && t0.elapsed().as_secs() < 5 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(t0.elapsed().as_millis() < 4000, "the pause timeout never fired");
    svc.shutdown();
    timer.join().unwrap();
}

#[test]
fn the_intent_side_table_is_swept_and_live_intents_keep_their_extras() {
    let env = Env::new();
    let hosts = Hosts {
        resolver: Arc::new(env.resolver.clone()),
        starter: Arc::new(env.starter.clone()),
        wm: Arc::new(NoopWm),
        shell: Arc::new(NoopShell),
        clock: env.clock.clone(),
        permissions: Arc::new(AllowAllPermissions),
    };
    let mut cfg = TaskServiceConfig::default();
    cfg.intent_gc_threshold = 6;
    let svc = TaskService::new(cfg, hosts);
    env.resolver.add_activity(ActivityInfoBuilder::new("com.example", "com.example.T", 10100).launch_mode(1).build());
    let app = FakeApp::new(500, 10100, "com.example");
    let mut first = launcher("com.example", "com.example.T");
    first.extras_mut().put_int("n", 0);
    svc.start_activity_as_shell(&first, 0).unwrap();
    svc.process_attached(app.pid, app.uid, "com.example", app.thread.clone());
    for n in 1..=40 {
        let mut i = explicit("com.example", "com.example.T");
        i.add_flags(rbtask::flags::SINGLE_TOP as i32);
        i.extras_mut().put_int("n", n);
        svc.start_activity_as_shell(&i, 0).unwrap();
    }
    svc.quiesce();
    let (intents, infos, _) = svc.side_table_sizes();
    assert!(intents <= 8, "the table is swept: {intents}");
    assert_eq!(infos, 1);
    // the last NewIntent still carries its extras
    let txs = app.take();
    let last = txs
        .iter()
        .flat_map(|t| t.items.iter())
        .filter_map(|i| match i {
            ClientTransactionItem::NewIntent(n) => n.intents.clone(),
            _ => None,
        })
        .last()
        .expect("new intents were delivered");
    assert_eq!(last.last().unwrap().intent.extras.as_ref().unwrap().get_int("n"), 40);
}
