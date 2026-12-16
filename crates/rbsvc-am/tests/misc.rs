//! Zygote start, transaction-code tables, registration with a service manager, and the real-seam units.

mod common;

use std::sync::Arc;

use common::*;
use rbabi_am as am;
use rbabi_app::zygote::{FakeZygote, ZygoteClient};
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_activity_manager::transactions as t;
use rbifaces::r#gen::android::app::i_application_thread::transactions as at;
use rbsvc_am::fakes::*;
use rbsvc_am::zygote::ZygoteProcessStarter;
use rbsvc_am::*;

#[test]
fn hand_written_transaction_codes_agree_with_the_generated_tables() {
    use am::calls::code::*;
    assert_eq!(REGISTER_RECEIVER, t::REGISTER_RECEIVER);
    assert_eq!(REGISTER_RECEIVER_WITH_FEATURE, t::REGISTER_RECEIVER_WITH_FEATURE);
    assert_eq!(BROADCAST_INTENT, t::BROADCAST_INTENT);
    assert_eq!(BROADCAST_INTENT_WITH_FEATURE, t::BROADCAST_INTENT_WITH_FEATURE);
    assert_eq!(FINISH_RECEIVER, t::FINISH_RECEIVER);
    assert_eq!(GET_RUNNING_APP_PROCESSES, t::GET_RUNNING_APP_PROCESSES);
    assert_eq!(HANDLE_APPLICATION_CRASH, t::HANDLE_APPLICATION_CRASH);
    assert_eq!(GET_TASKS, t::GET_TASKS);
    assert_eq!(GET_CONTENT_PROVIDER, t::GET_CONTENT_PROVIDER);
    assert_eq!(PUBLISH_CONTENT_PROVIDERS, t::PUBLISH_CONTENT_PROVIDERS);
    assert_eq!(GET_RUNNING_SERVICE_CONNECTIONS, t::GET_RUNNING_SERVICE_CONNECTIONS);
    assert_eq!(START_SERVICE, t::START_SERVICE);
    assert_eq!(STOP_SERVICE, t::STOP_SERVICE);
    assert_eq!(BIND_SERVICE, t::BIND_SERVICE);
    assert_eq!(BIND_SERVICE_INSTANCE, t::BIND_SERVICE_INSTANCE);
    assert_eq!(PUBLISH_SERVICE, t::PUBLISH_SERVICE);
    assert_eq!(GET_RECENT_TASKS, t::GET_RECENT_TASKS);
    assert_eq!(GET_INFO_FOR_INTENT_SENDER, t::GET_INFO_FOR_INTENT_SENDER);
    assert_eq!(NOTE_WAKEUP_ALARM, t::NOTE_WAKEUP_ALARM);
    assert_eq!(SET_SERVICE_FOREGROUND, t::SET_SERVICE_FOREGROUND);
    assert_eq!(GET_MEMORY_INFO, t::GET_MEMORY_INFO);
    assert_eq!(GET_PROCESSES_IN_ERROR_STATE, t::GET_PROCESSES_IN_ERROR_STATE);
    assert_eq!(GET_SERVICES, t::GET_SERVICES);
    assert_eq!(GET_PROCESS_MEMORY_INFO, t::GET_PROCESS_MEMORY_INFO);
    assert_eq!(HANDLE_APPLICATION_WTF, t::HANDLE_APPLICATION_WTF);
    assert_eq!(HANDLE_APPLICATION_STRICT_MODE_VIOLATION, t::HANDLE_APPLICATION_STRICT_MODE_VIOLATION);
    assert_eq!(GET_CONTENT_PROVIDER_EXTERNAL, t::GET_CONTENT_PROVIDER_EXTERNAL);
    assert_eq!(GET_MY_MEMORY_STATE, t::GET_MY_MEMORY_STATE);
    assert_eq!(GET_CURRENT_USER, t::GET_CURRENT_USER);
    assert_eq!(GET_ALL_ROOT_TASK_INFOS, t::GET_ALL_ROOT_TASK_INFOS);
    assert_eq!(GET_FOCUSED_ROOT_TASK_INFO, t::GET_FOCUSED_ROOT_TASK_INFO);
    assert_eq!(NOTE_ALARM_START, t::NOTE_ALARM_START);
    assert_eq!(NOTE_ALARM_FINISH, t::NOTE_ALARM_FINISH);
    assert_eq!(GET_HISTORICAL_PROCESS_START_REASONS, t::GET_HISTORICAL_PROCESS_START_REASONS);
    assert_eq!(GET_HISTORICAL_PROCESS_EXIT_REASONS, t::GET_HISTORICAL_PROCESS_EXIT_REASONS);
    assert_eq!(SET_ACTIVITY_LOCUS_CONTEXT, t::SET_ACTIVITY_LOCUS_CONTEXT);
    assert_eq!(QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER, t::QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER);
    // system -> app calls
    assert_eq!(am::SCHEDULE_RECEIVER, at::SCHEDULE_RECEIVER);
    assert_eq!(am::BIND_APPLICATION, at::BIND_APPLICATION);
    assert_eq!(am::SCHEDULE_SERVICE_ARGS, at::SCHEDULE_SERVICE_ARGS);
    assert_eq!(am::SCHEDULE_REGISTERED_RECEIVER, at::SCHEDULE_REGISTERED_RECEIVER);
    assert_eq!(am::NOTIFY_CONTENT_PROVIDER_PUBLISH_STATUS, at::NOTIFY_CONTENT_PROVIDER_PUBLISH_STATUS);
    assert_eq!(rbabi_app::TRANSACTION_BIND_APPLICATION, at::BIND_APPLICATION);
}

#[test]
fn the_27_methods_the_generator_cannot_marshal_are_all_answered_by_hand() {
    // every method the generated table marks unsupported must be in the hand-written set
    use rbifaces::r#gen::android::app::i_activity_manager::METHODS;
    let h = Harness::new();
    let mut unsupported = 0;
    for m in METHODS.iter().filter(|m| !m.supported) {
        unsupported += 1;
        // an empty request: a by-hand method answers (an exception or a reply), never UnsupportedOperationException
        // *because the generator gave up*; handlers that need arguments fail with a transport error instead.
        let mut d = Parcel::new();
        d.write_interface_token(am::ACTIVITY_MANAGER_DESCRIPTOR);
        let r = h.as_caller(1, 1000, || h.binder.transact(m.code, &d, 0));
        match r {
            Ok(mut reply) => {
                let e = Status::read_header(&mut reply).err();
                if let Some(e) = e {
                    let msg = e.to_string();
                    assert!(!msg.contains(&format!("IActivityManager.{}", m.name)), "{} is still unsupported: {msg}", m.name);
                }
            }
            Err(_) => {} // a hand decoder rejected the (empty) arguments: it exists
        }
    }
    // 27 with the first rbifaces generation; fewer as the generator maps more types (every one is still answered)
    assert!(unsupported <= 27, "the generator marks more methods unsupported than the 27 known: {unsupported}");
}

#[test]
fn zygote_process_starter_speaks_the_real_protocol_to_the_fake_zygote() {
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let (reqs, join) = {
        let (tx, rx) = std::sync::mpsc::channel();
        let j = std::thread::spawn(move || {
            let mut z = FakeZygote::new("arm64-v8a,armeabi-v7a");
            let _ = z.serve(b, |s| {
                tx.send(s.clone()).unwrap();
                31337
            });
        });
        (rx, j)
    };
    let client = ZygoteClient::from_stream(a).unwrap();
    assert!(client.supports_abi("arm64-v8a"));
    let starter = ZygoteProcessStarter::with_client(client);

    let fakes = Fakes::new();
    let am_ = ActivityManager::new(fakes.host(), AmOptions::default());
    let app = fakes.packages.add_app("com.z", 10042);
    // drive a real StartProcess effect through rbproc to get the request exactly as the core builds it
    let core_app = am_.core.stores().put_app(&app);
    let dir = am_.process_directory();
    dir.start_process(rbproc::StartRequest::new(&core_app, rbproc::HostingRecord::top_activity("com.z/.Main")));
    let req = fakes.starter.started.lock().unwrap()[0].clone();

    let pid = rbsvc_am::traits::ProcessStarter::start(&starter, &req).expect("spawn");
    assert_eq!(pid, 31337);
    let seen = reqs.recv().unwrap();
    assert_eq!(seen.uid, Some(10042));
    assert_eq!(seen.start_seq(), Some(req.start_seq as i64));
    assert_eq!(seen.start_class(), Some("android.app.ActivityThread"));
    drop(starter);
    join.join().unwrap();
}

#[test]
fn zygote_spawn_arguments_follow_start_via_zygote() {
    let fakes = Fakes::new();
    let am_ = ActivityManager::new(fakes.host(), AmOptions::default());
    let app = fakes.packages.add_app("com.z", 10042);
    let core_app = am_.core.stores().put_app(&app);
    am_.process_directory().start_process(rbproc::StartRequest::new(&core_app, rbproc::HostingRecord::new(rbproc::HostingType::Service, "x")));
    let req = fakes.starter.started.lock().unwrap()[0].clone();
    let args = ZygoteProcessStarter::new("/nonexistent").spawn_for(&req).to_args();
    assert_eq!(args[0], "--runtime-args");
    assert_eq!(args[1], "--setuid=10042");
    assert_eq!(args[2], "--setgid=10042");
    assert!(args.iter().any(|a| a == "--nice-name=com.z"));
    assert!(args.iter().any(|a| a.starts_with("--seinfo=default:")));
    assert!(args.iter().any(|a| a == "--package-name=com.z"));
    let n = args.len();
    assert_eq!(args[n - 2], "android.app.ActivityThread");
    assert_eq!(args[n - 1], format!("seq={}", req.start_seq));
}

#[test]
fn a_failing_zygote_fails_the_process_start() {
    let h = Harness::new();
    h.install_app("com.f", 10050);
    *h.fakes.starter.fail.lock().unwrap() = Some("zygote down".into());
    let info = h.fakes.packages.application_info("com.f", 0).unwrap();
    let core_app = h.am.core.stores().put_app(&info);
    h.am.process_directory().start_process(rbproc::StartRequest::new(&core_app, rbproc::HostingRecord::top_activity("com.f/.Main")));
    assert!(h.events.v.lock().unwrap().iter().any(|e| e.starts_with("start-failed com.f")), "{:?}", h.events.v.lock().unwrap());
}

#[test]
fn install_registers_activity_and_its_companions_with_a_service_manager() {
    let sm = rbsm::ServiceManager::new();
    let cm = SpIBinder::Local(Arc::new(sm.clone()));
    let h = Harness::new();
    let done = h.am.install(&cm).unwrap();
    for n in ["activity", "permission", "processinfo", "meminfo", "gfxinfo", "dbinfo", "cpuinfo", "cacheinfo"] {
        assert!(done.names.iter().any(|x| x == n), "{n}");
        assert!(sm.get(n).is_some(), "{n} is registered");
    }
    let activity = sm.get("activity").unwrap();
    assert_eq!(activity.interface_descriptor().unwrap(), "android.app.IActivityManager");
    // IProcessInfoService.getProcessStatesFromPids for a pid nobody runs: PROCESS_STATE_NONEXISTENT
    let pi = sm.get("processinfo").unwrap();
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IProcessInfoService");
    d.write_i32_array(Some(&[777]));
    d.write_i32(1);
    let mut r = pi.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32_array().unwrap().unwrap(), vec![rbproc::PROCESS_STATE_NONEXISTENT]);
    // IPermissionController.checkPermission
    let pc = sm.get("permission").unwrap();
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IPermissionController");
    d.write_str16("android.permission.X");
    d.write_i32(1);
    d.write_i32(10001);
    let mut r = pc.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(r.read_bool().unwrap(), "FakePerms::allow_all");
}

#[test]
fn the_thread_scheduler_ticks_when_the_deadline_comes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Count(AtomicUsize);
    impl Ticker for Count {
        fn tick(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let clock = Arc::new(SystemClock);
    let s = rbsvc_am::timer::ThreadScheduler::new(clock.clone());
    let c = Arc::new(Count(AtomicUsize::new(0)));
    let t: Arc<dyn Ticker> = c.clone();
    s.set_ticker(Arc::downgrade(&t));
    s.arm(Some(clock.uptime_ms() + 30));
    for _ in 0..100 {
        if c.0.load(Ordering::SeqCst) > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(c.0.load(Ordering::SeqCst), 1);
    // cancelling and re-arming replaces the request
    s.arm(Some(clock.uptime_ms() + 10_000));
    s.arm(None);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(c.0.load(Ordering::SeqCst), 1);
}

#[test]
fn boot_info_shared_memory_region_is_a_sealed_memfd_of_the_right_size() {
    use std::os::fd::AsRawFd;
    let fd = rbsvc_am::boot::shared_memory_fd(&[i32::MIN, 3]).unwrap();
    // SAFETY: fstat on a descriptor we own.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::fstat(fd.0.as_raw_fd(), &mut st) }, 0);
    assert_eq!(st.st_size as usize, rbabi_app::APPLICATION_SHARED_MEMORY_SIZE);
    // F_GET_SEALS = 1034
    let seals = unsafe { libc::fcntl(fd.0.as_raw_fd(), 1034) };
    assert_eq!(seals & 8, 8, "F_SEAL_WRITE");
}

#[test]
fn kernel_ops_write_oom_score_adj_and_signal_a_child() {
    use rbsvc_am::traits::KernelOps;
    let k = rbsvc_am::kernel::LinuxKernelOps::new();
    let mut child = std::process::Command::new("sleep").arg("30").spawn();
    let Ok(child) = child.as_mut() else { return };
    let pid = child.id() as i32;
    // writing our own child's oom_score_adj to a higher value is always allowed
    k.set_oom_adj(pid, 0, 500);
    if let Ok(v) = std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj")) {
        assert_eq!(v.trim(), "500");
    }
    k.kill(pid, 0, "test");
    let status = child.wait().unwrap();
    assert!(!status.success());
    // the freezer on a path that does not exist reports failure (-> freeze_failed)
    let k2 = rbsvc_am::kernel::LinuxKernelOps { cgroup_root: Some("/nonexistent".into()) };
    assert!(k2.freeze(1, 2, true).is_err());
}
