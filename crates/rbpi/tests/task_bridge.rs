//! `TaskBridge`: PendingIntent activity sends start the activity as the creator through `rbsvc-task`'s `TaskService`, and
//! `startActivityIntentSender` resolves a record through the PendingIntent service.

use std::sync::Arc;

use rbabi_intent::consts::*;
use rbabi_intent::{ComponentName, Intent};
use rbbinder::SpIBinder;
use rbpi::core::pi::Action;
use rbpi::core::*;
use rbpi::svc::fakes::FakeEnv;
use rbpi::svc::pending::*;
use rbpi::svc::{ActivityLauncher, TaskBridge};
use rbsvc_task::fakes::*;
use rbsvc_task::*;

const CREATOR: i32 = 10001;
const SENDER: i32 = 10002;

struct Fx {
    task: TaskService,
    starter: RecordingProcessStarter,
    pi: PendingIntentService,
    bridge: Arc<TaskBridge>,
    env: Arc<FakeEnv>,
}

fn fx() -> Fx {
    let resolver = FakePackageResolver::new();
    resolver.add_activity(ActivityInfoBuilder::new("com.creator", "com.creator.Main", CREATOR).exported(true).build());
    resolver.set_uid_packages(CREATOR, &["com.creator"]);
    resolver.set_uid_packages(SENDER, &["com.sender"]);
    let starter = RecordingProcessStarter::new();
    let hosts = Hosts {
        resolver: Arc::new(resolver),
        starter: Arc::new(starter.clone()),
        wm: Arc::new(RecordingWm::new()),
        shell: Arc::new(RecordingShell::new()),
        clock: Arc::new(ManualClock::new()),
        permissions: Arc::new(AllowAllPermissions),
    };
    let task = TaskService::new(TaskServiceConfig::default(), hosts);
    let env = Arc::new(FakeEnv::new());
    env.add_package("com.creator", CREATOR);
    env.add_package("com.sender", SENDER);
    let pi = PendingIntentService::new(env.clone());
    let bridge = TaskBridge::install(task.clone(), pi.clone());
    Fx { task, starter, pi, bridge, env }
}

fn main_intent() -> Intent {
    let mut i = Intent::with_action("com.creator.OPEN");
    i.set_component(Some(ComponentName::new("com.creator", "com.creator.Main")));
    i.set_flags(FLAG_ACTIVITY_NEW_TASK);
    i
}

fn activity_pi(fx: &Fx, flags: i32) -> SpIBinder {
    fx.pi
        .get_intent_sender(
            CallerId { pid: 11, uid: CREATOR },
            GetArgs { kind: INTENT_SENDER_ACTIVITY, package: "com.creator".into(), intents: Some(vec![main_intent()]), flags, ..Default::default() },
        )
        .unwrap()
        .unwrap()
}

#[test]
fn a_planned_activity_send_starts_the_creators_activity_through_the_task_service() {
    let fx = fx();
    let b = activity_pi(&fx, FLAG_IMMUTABLE);
    let id = fx.pi.record_of(&b).unwrap();
    let plan = fx.pi.plan_send(id, CallerId { pid: 12, uid: SENDER }, &SendArgs::default()).unwrap();
    let Some(Action::StartActivity(a)) = plan.action else { panic!() };
    let r = fx.bridge.start_activity(&a, None).expect("the task service started it");
    assert_eq!(r, 0);
    // the activity's process was requested: for the CREATOR's uid, not the sender's
    let reqs = fx.starter.requests();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    assert_eq!(reqs[0].uid, CREATOR);
    assert_eq!(reqs[0].package.as_str(), "com.creator");
}

#[test]
fn start_activity_intent_sender_resolves_the_record_and_runs_as_the_creator() {
    let fx = fx();
    let b = activity_pi(&fx, FLAG_IMMUTABLE | FLAG_ONE_SHOT);
    // IActivityTaskManager.startActivityIntentSender(target, fillIn, ...): the resolver answers with the creator's intent
    let mut evil = Intent::with_action("EVIL");
    evil.set_component(Some(ComponentName::new("victim", "victim.V")));
    let r = rbbinder::with_calling_identity(12, SENDER as u32, || fx.task.start_activity_intent_sender(None, Some(&b), Some(&evil), None, None, None, -1, 0, 0, None)).unwrap();
    assert_eq!(r, 0);
    assert_eq!(fx.starter.requests().iter().filter(|q| q.uid == CREATOR).count(), 1);
    // ONE_SHOT: a second use is START_CANCELED
    let again = rbbinder::with_calling_identity(12, SENDER as u32, || fx.task.start_activity_intent_sender(None, Some(&b), None, None, None, None, -1, 0, 0, None)).unwrap();
    assert_eq!(again, -96 /* START_CANCELED */);
}

#[test]
fn the_launcher_reports_whether_an_activity_token_is_alive() {
    let fx = fx();
    let stranger = rbsvc_am::Token::new("not.an.activity");
    assert_eq!(fx.bridge.activity_state(&stranger), rbpi::core::pi::ActivityState::Missing);
    let _ = (&fx.env, &fx.task);
}

#[test]
fn merged_options_put_the_senders_over_the_creators() {
    let mut c = rbabi_intent::Bundle::new();
    c.put_int("a", 1).put_int("b", 1);
    let mut s = rbabi_intent::Bundle::new();
    s.put_int("b", 2);
    let m = rbpi::svc::adapters::merge_options(Some(&c), Some(&s)).unwrap();
    assert_eq!((m.get_int("a"), m.get_int("b")), (1, 2));
    assert!(rbpi::svc::adapters::merge_options(None, None).is_none());
}
