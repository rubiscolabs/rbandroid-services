//! The extension hooks added for `rbpi`: `CodeHandler` routing, the force-stop notification, `broadcast_intent_in_package`,
//! `temp_allowlist_uid`.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use rbabi_am as am;
use rbabi_intent::{ComponentName, Intent, IntentFilter};
use rbbinder::{Parcel, Status, StatusT};
use rbsvc_am::ops::PackageBroadcast;
use rbsvc_am::CodeHandler;

#[derive(Default)]
struct Echo {
    calls: Mutex<Vec<u32>>,
    stopped: Mutex<Vec<(String, i32)>>,
}

impl CodeHandler for Echo {
    fn codes(&self) -> &[u32] {
        &[73, 247]
    }
    fn transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        self.calls.lock().unwrap().push(code);
        // the interface token is already consumed: the first argument is next
        let v = data.read_i32().unwrap_or(-1);
        reply.write_no_exception();
        reply.write_i32(v + 1000);
        0
    }
    fn package_force_stopped(&self, package: &str, user_id: i32) {
        self.stopped.lock().unwrap().push((package.to_string(), user_id));
    }
}

#[test]
fn a_handler_answers_its_codes_before_the_neutral_answers_and_the_rest_is_untouched() {
    let h = Harness::new();
    let echo = Arc::new(Echo::default());
    h.am.add_handler(echo.clone());
    // 73 is getInfoForIntentSender: neutral (null) without a handler
    let mut r = h.raw(1, 0, 73, false, |d| d.write_i32(5)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1005);
    let mut r = h.raw(1, 0, 247, false, |d| d.write_i32(1)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1001);
    assert_eq!(*echo.calls.lock().unwrap(), vec![73, 247]);
    // another code is still rbsvc-am's own
    let mut r = h.raw(1, 0, am::calls::code::GET_CURRENT_USER, false, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "a UserInfo typed object");
    assert_eq!(echo.calls.lock().unwrap().len(), 2);
}

#[test]
fn the_interface_token_is_checked_before_the_handler_runs() {
    let h = Harness::new();
    let echo = Arc::new(Echo::default());
    h.am.add_handler(echo.clone());
    let mut d = Parcel::new();
    d.write_interface_token("not.the.activity.manager");
    d.write_i32(1);
    let mut r = h.binder.transact(73, &d, 0).unwrap();
    assert!(matches!(Status::read_header(&mut r), Err(Status::Exception { code, .. }) if code == rbbinder::status::EX_SECURITY));
    assert!(echo.calls.lock().unwrap().is_empty());
}

#[test]
fn without_a_handler_the_neutral_answers_stay() {
    let h = Harness::new();
    let mut r = h.raw(1, 0, 73, false, |d| d.write_strong_binder(None)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0, "null PendingIntentInfo");
}

#[test]
fn handlers_hear_about_force_stops() {
    let h = Harness::new();
    let echo = Arc::new(Echo::default());
    h.am.add_handler(echo.clone());
    h.am.core.force_stop_package("com.victim", 0);
    assert_eq!(*echo.stopped.lock().unwrap(), vec![("com.victim".to_string(), 0)]);
}

#[test]
fn a_broadcast_in_a_package_runs_as_the_creator() {
    let h = Harness::new();
    let rcv = h.install_app("com.rcv", 10007);
    h.fakes.packages.add_receiver(&rcv, "com.rcv.R", vec![IntentFilter::with_action("com.test.PI")]);
    h.install_app("com.creator", 10005);
    let mut i = Intent::with_action("com.test.PI");
    i.set_component(Some(ComponentName::new("com.rcv", "com.rcv.R")));
    let r = h.am.core.broadcast_intent_in_package(PackageBroadcast {
        package: "com.creator".into(),
        feature: Some("f".into()),
        uid: 10005,
        real_calling_uid: 10099,
        real_calling_pid: 777,
        intent: i,
        resolved_type: None,
        result_to_thread: None,
        result_to: None,
        result_code: -1,
        result_extras: None,
        required_permission: None,
        options: None,
        ordered: false,
        sticky: false,
        user_id: 0,
    });
    assert_eq!(r.unwrap(), 0);
    h.fakes.clock.advance(1000);
    h.am.tick();
    let started = h.fakes.starter.started.lock().unwrap().clone();
    assert!(started.iter().any(|s| s.process_name == "com.rcv"), "the receiver's process is started: {started:?}");
}

#[test]
fn temp_allowlist_uid_is_lifted_by_the_timer() {
    let h = Harness::new();
    h.install_app("com.a", 10009);
    let app = FakeApp::new(4000, 10009);
    h.launch("com.a", &app);
    let allowlisted = |h: &Harness| h.am.core.with_pm(|pm, _| pm.uid_record(10009).is_some_and(|u| u.cur_allow_listed));
    assert!(!allowlisted(&h));
    h.am.core.temp_allowlist_uid(10009, 5000);
    assert!(allowlisted(&h));
    h.fakes.clock.advance(6000);
    h.am.tick();
    assert!(!allowlisted(&h));
}
