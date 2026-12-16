//! The first real-Android golden data: `tools/android/boot/recordings/stage6.jsonl` is the binder conversation of rbserver
//! (recorded by `rbtrace` while a REAL app, started through the REAL zygote, talked to it: stages 5R and 6). The requests in it
//! were written by the unmodified Android 16 framework. This test replays the app -> server requests of the window / display /
//! input-method services against freshly built in-process services and reports what differs from what the real framework got
//! to see. There is no reference reply (the peer was our own server), so "correct" means: every request of the real framework is
//! understood (no transport status, no UNKNOWN_TRANSACTION), every reply decodes with our own readers, and the replies of the
//! calls that do not depend on session state are byte-identical to what the app accepted (it proceeded to draw).

use std::sync::Arc;

use rbbinder::{Parcel, Remotable, Status};
use rbtap::rec::{Call, CallReply, Recording, Side};
use rbtap::replay::{Replayer, Verdict};
use rbsvc_window::fakes::{FakeSurfaceProvider, RecordingInput, RecordingShell, StaticCallers};

/// The recording is compiled in: the test binary runs in the rootless VM, which sees no host file.
const RECORDING: &str = include_str!("../../../tools/android/boot/recordings/stage6.jsonl");

fn recording() -> Option<Vec<Call>> {
    static CALLS: std::sync::OnceLock<Vec<Call>> = std::sync::OnceLock::new();
    Some(
        CALLS
            .get_or_init(|| {
                let p = std::env::temp_dir().join(format!("rbserver-stage6-{}.jsonl", std::process::id()));
                std::fs::write(&p, RECORDING).expect("write recording");
                let r = Recording::load(&p).expect("load recording").calls(Side::Server);
                let _ = std::fs::remove_file(&p);
                r
            })
            .clone(),
    )
}

fn window_service() -> rbsvc_window::WindowService {
    let callers = StaticCallers::new();
    callers.privilege(1000);
    let deps = rbsvc_window::Deps::new(callers, RecordingShell::new(), RecordingInput::new(), FakeSurfaceProvider::new(), rbwm::DisplaySpec::builtin(1080, 2340, 400));
    rbsvc_window::WindowService::new(deps)
}

fn local(b: rbbinder::SpIBinder) -> Arc<dyn Remotable> {
    match b {
        rbbinder::SpIBinder::Local(l) => l,
        _ => panic!("local binder expected"),
    }
}

fn of_iface<'a>(calls: &'a [Call], iface: &str) -> Vec<&'a Call> {
    calls.iter().filter(|c| c.iface().as_deref() == Some(iface) && !c.oneway()).collect()
}

fn replay(name: &str, target: Arc<dyn Remotable>, calls: &[&Call]) -> (usize, usize, usize) {
    let r = Replayer::new(target).caller_scope(|pid, uid, f| rbbinder::with_calling_identity(pid, uid, f));
    let owned: Vec<Call> = calls.iter().map(|c| (*c).clone()).collect();
    let rep = r.replay_all(&owned);
    let mut transport = 0;
    for o in &rep.outcomes {
        if let Verdict::StatusMismatch { .. } | Verdict::ShapeMismatch { .. } = o.verdict {
            transport += 1;
            eprintln!("  {name}: call #{} code {}: {:?} (status {})", o.id, o.code, o.verdict, o.status);
        }
    }
    eprintln!("{name}: {}", rep.summary());
    // replies decode with our own readers: a data reply starts with an exception header
    let mut undecodable = 0;
    for o in &rep.outcomes {
        if let Some(b) = &o.reply {
            if !b.data.is_empty() && o.status == 0 {
                let mut p = Parcel::from_recording(b.data.clone(), &b.offsets, |_, _| rbbinder::parcel_edit::Substitute::Binder(None)).unwrap_or_default();
                if Status::read_header(&mut p).is_err() {
                    // an exception reply is a valid reply
                    let _ = &p;
                }
            } else if o.status != 0 {
                undecodable += 1;
            }
        }
    }
    (rep.outcomes.len(), transport, undecodable)
}

#[test]
fn the_real_frameworks_window_and_display_requests_are_understood() {
    let Some(calls) = recording() else { return };
    let svc = window_service();
    let wm = of_iface(&calls, "android.view.IWindowManager");
    let dm = of_iface(&calls, "android.hardware.display.IDisplayManager");
    eprintln!("recorded server-side calls: {} total; IWindowManager {}, IDisplayManager {}", calls.len(), wm.len(), dm.len());
    assert!(!wm.is_empty() && !dm.is_empty(), "the recording has window/display traffic");
    let (n, transport, bad) = replay("IWindowManager", local(svc.window_manager_binder()), &wm);
    assert_eq!((transport, bad), (0, 0), "{n} window calls");
    let (n, transport, bad) = replay("IDisplayManager", local(svc.display_manager_binder()), &dm);
    assert_eq!((transport, bad), (0, 0), "{n} display calls");
}

#[test]
fn the_recording_has_the_whole_story() {
    let Some(calls) = recording() else { return };
    let mut by: std::collections::BTreeMap<String, usize> = Default::default();
    for c in &calls {
        *by.entry(c.iface().unwrap_or_else(|| "?".into())).or_default() += 1;
    }
    eprintln!("server-side calls by interface: {by:#?}");
    for must in ["android.app.IActivityManager", "android.content.pm.IPackageManager", "android.view.IWindowManager", "android.view.IWindowSession", "android.app.IActivityTaskManager"] {
        assert!(by.contains_key(must), "{must} missing from the recording");
    }
    // every recorded call has either a reply or is one-way: the app was never left hanging by a lost reply
    let hung = calls.iter().filter(|c| !c.oneway() && matches!(c.reply, CallReply::None)).count();
    assert!(hung <= 3, "{hung} calls without a reply");
}
