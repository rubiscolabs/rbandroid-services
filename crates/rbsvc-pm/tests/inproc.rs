//! In-process tests: a fake app built from the generated proxies, `rbsvc_pm::client` and `rbabi-pm` calls the real
//! `Remotable`s through `SpIBinder::Local`.

mod common;
use common::*;

use std::time::Duration;

use rbabi_intent::{ComponentName, Intent};
use rbabi_pm::SessionParams;
use rbabi_pm::installer::MODE_FULL_INSTALL;
use rbbinder::status::*;
use rbpm::consts::*;
use rbsvc_pm::client::*;
use rbsvc_pm::fakes::InstalldCall;

fn launcher_intent() -> Intent {
    let mut i = Intent::with_action("android.intent.action.MAIN");
    i.add_category("android.intent.category.LAUNCHER");
    i
}

#[test]
fn install_then_query_package_info_application_info_and_activities() {
    let rig = Rig::new();
    let uid = rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    assert!(uid >= 10000, "{uid}");
    let me = rig.install(IME_PKG, IME);
    let flags = (GET_ACTIVITIES | GET_PERMISSIONS | GET_META_DATA | GET_SIGNING_CERTIFICATES | GET_SERVICES) as i64;
    let pi = rig.as_app(me, || rig.pm.get_package_info(NOTIFYTEST_PKG, flags, 0)).unwrap();
    // a package without <queries> cannot see another app (AppsFilter): both are targetSdk 33
    assert!(pi.is_none(), "an app without <queries> must not see notifytest");
    let pi = rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, flags, 0)).unwrap().expect("the shell sees every package");
    assert_eq!(pi.package_name.as_deref(), Some(NOTIFYTEST_PKG));
    assert_eq!(pi.version_name.as_deref(), Some("1.0"));
    assert_eq!(pi.long_version_code(), 1);
    let app = pi.application_info.as_ref().unwrap();
    assert_eq!(app.uid, uid);
    assert!(app.source_dir.as_deref().unwrap().ends_with("/base.apk") && std::path::Path::new(app.source_dir.as_deref().unwrap()).exists(), "{:?}", app.source_dir);
    assert!(app.source_dir.as_deref().unwrap().starts_with(&rig.dir.to_string_lossy().to_string()));
    assert_eq!(app.target_sdk_version, 33);
    assert_eq!(app.data_dir.as_deref().map(|d| d.ends_with(NOTIFYTEST_PKG)), Some(true));
    let acts = pi.activities.as_ref().unwrap();
    assert!(acts.iter().any(|a| a.component.item.name.as_deref() == Some("com.rubisco.notifytest.Pip")));
    assert!(pi.requested_permissions.as_ref().unwrap().contains(&"android.permission.POST_NOTIFICATIONS".to_string()));
    let signing = pi.signing_info.as_ref().unwrap();
    assert!(!signing.0.unknown && !signing.0.signatures.as_ref().unwrap().is_empty());
    // the effects of the install reached the seams
    let calls = rig.installd.calls();
    assert!(calls.iter().any(|c| matches!(c, InstalldCall::CreateAppData(r) if r.package == NOTIFYTEST_PKG && r.app_id == uid)));
    assert!(calls.iter().any(|c| matches!(c, InstalldCall::Dexopt(r) if r.package == NOTIFYTEST_PKG && r.code_paths[0].ends_with("/base.apk"))));
    let actions = rig.bcast.actions();
    assert!(actions.contains(&"android.intent.action.PACKAGE_ADDED".to_string()), "{actions:?}");
    assert_eq!(rig.perms.grants.lock().unwrap().iter().filter(|g| g.package == NOTIFYTEST_PKG).count(), 1);
}

#[test]
fn nullable_results_are_null_not_exceptions() {
    let rig = Rig::new();
    rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    rig.as_shell(|| {
        assert!(rig.pm.get_application_info("no.such.pkg", 0, 0).unwrap().is_none());
        assert!(rig.pm.get_package_info("no.such.pkg", 0, 0).unwrap().is_none());
        assert!(rig.pm.get_activity_info(&ComponentName::new("no.such.pkg", "no.such.pkg.A"), 0, 0).unwrap().is_none());
        assert_eq!(rig.pm.get_packages_for_uid(19999).unwrap(), None);
        assert_eq!(rig.pm.get_name_for_uid(19999).unwrap(), None);
        assert!(rig.pm.get_install_source_info("no.such.pkg", 0).unwrap().is_none());
        assert!(rig.pm.resolve_intent(&Intent::with_action("no.such.ACTION"), None, 0, 0).unwrap().is_none());
        assert!(rig.pm.query_intent_activities(&Intent::with_action("no.such.ACTION"), None, 0, 0).unwrap().is_empty());
    });
}

#[test]
fn resolve_and_query_intents_return_wire_resolve_infos() {
    let rig = Rig::new();
    let uid = rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    rig.install(IME_PKG, IME);
    rig.as_shell(|| {
        let list = rig.pm.query_intent_activities(&launcher_intent(), None, MATCH_DEFAULT_ONLY as i64 | 0, 0).unwrap();
        let _ = list;
        let list = rig.pm.query_intent_activities(&launcher_intent(), None, 0, 0).unwrap();
        let mine: Vec<_> = list
            .iter()
            .filter_map(|r| match &r.component {
                rbabi_pm::ComponentRef::Activity(a) => Some(a),
                _ => None,
            })
            .filter(|a| a.component.item.package_name.as_deref() == Some(NOTIFYTEST_PKG))
            .collect();
        assert!(!mine.is_empty(), "the launcher activity resolves: {list:?}");
        assert_eq!(mine[0].component.application_info.uid, uid);
        let r = rig.pm.resolve_intent(&launcher_intent(), None, 0, 0).unwrap();
        assert!(r.is_some());
        // explicit component
        let mut explicit = Intent::new();
        explicit.set_component(Some(ComponentName::new(NOTIFYTEST_PKG, "com.rubisco.notifytest.Pip")));
        let r = rig.pm.resolve_intent(&explicit, None, 0, 0).unwrap().unwrap();
        match r.component {
            rbabi_pm::ComponentRef::Activity(a) => assert_eq!(a.component.item.name.as_deref(), Some("com.rubisco.notifytest.Pip")),
            c => panic!("{c:?}"),
        }
        // the IME service
        let svc = rig.pm.query_intent_services(&Intent::with_action("android.view.InputMethod"), None, 0, 0).unwrap();
        assert_eq!(svc.len(), 1, "{svc:?}");
        assert!(matches!(svc[0].component, rbabi_pm::ComponentRef::Service(_)));
    });
}

#[test]
fn installed_packages_lists_and_application_infos() {
    let rig = Rig::new();
    rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    rig.install(IME_PKG, IME);
    rig.as_shell(|| {
        let l = rig.pm.get_installed_packages(0, 0).unwrap();
        let names: Vec<_> = l.iter().filter_map(|p| p.package_name.clone()).collect();
        assert!(names.contains(&NOTIFYTEST_PKG.to_string()) && names.contains(&IME_PKG.to_string()), "{names:?}");
        let apps = rig.pm.get_installed_applications(0, 0).unwrap();
        assert_eq!(apps.len(), l.len());
        assert!(rig.pm.has_system_feature("android.hardware.touchscreen", 0).unwrap());
        assert!(!rig.pm.has_system_feature("android.hardware.nfc", 0).unwrap());
    });
}

#[test]
fn package_for_uid_and_name_for_uid() {
    let rig = Rig::new();
    let uid = rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    rig.as_shell(|| {
        assert_eq!(rig.pm.get_packages_for_uid(uid).unwrap(), Some(vec![NOTIFYTEST_PKG.to_string()]));
        assert_eq!(rig.pm.get_name_for_uid(uid).unwrap(), Some(NOTIFYTEST_PKG.to_string()));
    });
}

#[test]
fn a_session_install_by_a_privileged_installer_is_silent_and_reports_through_the_intent_sender() {
    let rig = Rig::new();
    let store = rig.install(IME_PKG, IME); // stands in for F-Droid
    rig.perms.allow(store, "android.permission.INSTALL_PACKAGES");
    let events = Events::default();
    let status = StatusReceiver::new();
    let id = rig.as_app(store, || {
        let installer = rig.pm.installer().unwrap();
        installer.register_callback(&callback_binder(events.clone()), 0).unwrap();
        let id = installer.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap();
        let info = installer.get_session_info(id).unwrap().unwrap();
        assert_eq!((info.session_id, info.installer_package_name.as_deref(), info.mode), (id, Some(IME_PKG), MODE_FULL_INSTALL));
        let s = installer.open_session(id).unwrap();
        s.write_file("base.apk", NOTIFYTEST).unwrap();
        assert_eq!(s.names().unwrap(), vec!["base.apk".to_string()]);
        s.commit(&status.sender()).unwrap();
        s.close().unwrap();
        id
    });
    let got = status.wait_for(1, Duration::from_secs(5));
    assert_eq!(got.len(), 1, "{got:?}");
    let (st, msg, legacy, pkg, sid) = status_of(&got[0]);
    assert_eq!((st, legacy, sid), (0, INSTALL_SUCCEEDED, id), "{msg:?}");
    assert_eq!(pkg.as_deref(), Some(NOTIFYTEST_PKG));
    assert_eq!(msg.as_deref(), Some("INSTALL_SUCCEEDED"));
    // the query shows it
    let uid = rig.uid_of(NOTIFYTEST_PKG);
    assert!(uid >= 10000);
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_some());
    let src = rig.as_shell(|| rig.pm.get_install_source_info(NOTIFYTEST_PKG, 0)).unwrap().unwrap();
    assert_eq!(src.installing_package_name.as_deref(), Some(IME_PKG));
    // callbacks: created, active, progress..., finished(success)
    let ev = events.all();
    assert_eq!(ev.first().map(|s| s.as_str()), Some(format!("created {id}").as_str()), "{ev:?}");
    assert_eq!(ev.last().map(|s| s.as_str()), Some(format!("finished {id} true").as_str()), "{ev:?}");
    // the staging directory is gone and the session does not exist anymore
    assert!(rig.as_app(store, || rig.pm.installer().unwrap().get_session_info(id)).unwrap().is_none());
}

#[test]
fn an_unprivileged_installer_gets_pending_user_action_then_the_shell_answers() {
    let rig = Rig::new();
    let plain = rig.install(IME_PKG, IME);
    let status = StatusReceiver::new();
    let id = rig.as_app(plain, || {
        let installer = rig.pm.installer().unwrap();
        let id = installer.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap();
        let s = installer.open_session(id).unwrap();
        s.write_file("base.apk", NOTIFYTEST).unwrap();
        s.commit(&status.sender()).unwrap();
        id
    });
    let got = status.wait_for(1, Duration::from_secs(5));
    let (st, _, _, _, sid) = status_of(&got[0]);
    assert_eq!((st, sid), (-1, id));
    let confirm: Intent = got[0].extras.as_ref().unwrap().get_parcelable_as(rbsvc_pm::sender::EXTRA_INTENT).expect("EXTRA_INTENT");
    assert_eq!(confirm.action.as_deref(), Some("android.content.pm.action.CONFIRM_INSTALL"));
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none(), "not installed before the user accepts");
    let reqs = rig.prompt.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].session_id, id);
    rig.svc.set_permissions_result(id, true).unwrap();
    let got = status.wait_for(2, Duration::from_secs(5));
    assert_eq!(status_of(&got[1]).0, 0);
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_some());
}

#[test]
fn an_abandoned_session_cancels_its_open_confirmation() {
    let rig = Rig::new();
    let plain = rig.install(IME_PKG, IME);
    let status = StatusReceiver::new();
    let id = rig.as_app(plain, || {
        let installer = rig.pm.installer().unwrap();
        let id = installer.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap();
        let s = installer.open_session(id).unwrap();
        s.write_file("base.apk", NOTIFYTEST).unwrap();
        s.commit(&status.sender()).unwrap();
        id
    });
    assert_eq!(rig.prompt.requests.lock().unwrap().len(), 1);
    assert!(rig.prompt.cancelled.lock().unwrap().is_empty(), "nothing ended yet");
    assert!(rig.svc.expire_sessions().is_empty(), "the 3-day timer leaves a young session alone");
    assert!(rig.prompt.cancelled.lock().unwrap().is_empty());
    // the installer app gives up while the dialog is open
    rig.as_app(plain, || rig.pm.installer().unwrap().abandon_session(id)).unwrap();
    assert_eq!(*rig.prompt.cancelled.lock().unwrap(), vec![id]);
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none());
}

#[test]
fn an_answered_confirmation_also_reports_the_session_finished() {
    // the shell implementation must (and PromptBridge does) ignore a cancel for a dialog the user already answered
    let rig = Rig::new();
    let plain = rig.install(IME_PKG, IME);
    let status = StatusReceiver::new();
    let id = rig.as_app(plain, || {
        let installer = rig.pm.installer().unwrap();
        let id = installer.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap();
        let s = installer.open_session(id).unwrap();
        s.write_file("base.apk", NOTIFYTEST).unwrap();
        s.commit(&status.sender()).unwrap();
        id
    });
    rig.svc.set_permissions_result(id, false).unwrap();
    assert_eq!(*rig.prompt.cancelled.lock().unwrap(), vec![id]);
}

#[test]
fn a_rejected_confirmation_aborts() {
    let rig = Rig::new();
    let plain = rig.install(IME_PKG, IME);
    let status = StatusReceiver::new();
    let id = rig.as_app(plain, || {
        let installer = rig.pm.installer().unwrap();
        let id = installer.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap();
        let s = installer.open_session(id).unwrap();
        s.write_file("base.apk", NOTIFYTEST).unwrap();
        s.commit(&status.sender()).unwrap();
        id
    });
    rig.svc.set_permissions_result(id, false).unwrap();
    let got = status.wait_for(2, Duration::from_secs(5));
    let (st, msg, legacy, _, _) = status_of(&got[1]);
    assert_eq!((st, legacy), (3, INSTALL_FAILED_ABORTED), "{msg:?}");
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none());
}

#[test]
fn uninstall_through_the_installer_reports_and_cleans_up() {
    let rig = Rig::new();
    rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    let status = StatusReceiver::new();
    rig.as_shell(|| {
        let installer = rig.pm.installer().unwrap();
        installer.uninstall(NOTIFYTEST_PKG, "com.android.shell", 0, &status.sender(), 0).unwrap();
    });
    let got = status.wait_for(1, Duration::from_secs(5));
    let (st, msg, legacy, pkg, _) = status_of(&got[0]);
    assert_eq!((st, legacy), (0, DELETE_SUCCEEDED), "{msg:?}");
    assert_eq!(pkg.as_deref(), Some(NOTIFYTEST_PKG));
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none());
    let acts = rig.bcast.actions();
    assert!(acts.contains(&"android.intent.action.PACKAGE_REMOVED".to_string()), "{acts:?}");
    assert!(rig.installd.calls().iter().any(|c| matches!(c, InstalldCall::DestroyAppData { package, .. } if package == NOTIFYTEST_PKG)));
}

#[test]
fn a_dexopt_failure_fails_the_install_and_leaves_nothing() {
    let rig = Rig::new();
    *rig.installd.fail_dexopt.lock().unwrap() = Some(INSTALL_FAILED_DEXOPT);
    let path = rig.file("n.apk", NOTIFYTEST);
    let r = rig.svc.install_path(&path, None, 0);
    assert_eq!(r.return_code, INSTALL_FAILED_DEXOPT);
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none());
}

#[test]
fn session_errors_are_exceptions() {
    let rig = Rig::new();
    let a = rig.install(IME_PKG, IME);
    let b = rig.install(BARS_PKG, BARS);
    let id = rig.as_app(a, || {
        let i = rig.pm.installer().unwrap();
        i.create_session(&SessionParams::new(MODE_FULL_INSTALL), IME_PKG, 0).unwrap()
    });
    // another app may not open someone else's session
    let e = rig.as_app(b, || rig.pm.installer().unwrap().open_session(id)).err().unwrap();
    assert_eq!(e.exception_code(), Some(EX_SECURITY), "{e}");
    // an invalid session id
    let e = rig.as_app(a, || rig.pm.installer().unwrap().open_session(9999)).err().unwrap();
    assert!(matches!(e.exception_code(), Some(EX_SECURITY) | Some(EX_ILLEGAL_ARGUMENT)), "{e}");
    // abandoning removes it
    rig.as_app(a, || rig.pm.installer().unwrap().abandon_session(id)).unwrap();
    assert!(rig.as_app(a, || rig.pm.installer().unwrap().get_session_info(id)).unwrap().is_none());
    // another user needs INTERACT_ACROSS_USERS_FULL
    let e = rig.as_app(a, || rig.pm.get_package_info(IME_PKG, 0, 10)).err().unwrap();
    assert_eq!(e.exception_code(), Some(EX_SECURITY), "{e}");
    // an unknown interface token
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.content.pm.IWrong");
    let mut r = rig.pm.binder.transact(3, &d, 0).unwrap();
    assert_eq!(rbbinder::Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_SECURITY));
}

#[test]
fn deleting_with_an_observer_calls_it_back() {
    use rbifaces::r#gen::android::content::pm::i_package_delete_observer2::{IPackageDeleteObserver2, PackageDeleteObserver2Stub};
    use std::sync::{Arc, Mutex};
    struct Obs(Arc<Mutex<Vec<(String, i32)>>>);
    impl IPackageDeleteObserver2 for Obs {
        fn on_user_action_required(&self, _i: &Intent) -> rbbinder::Result<()> {
            Ok(())
        }
        fn on_package_deleted(&self, p: &str, code: i32, _m: &str) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push((p.to_string(), code));
            Ok(())
        }
    }
    let rig = Rig::new();
    rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    let got = Arc::new(Mutex::new(vec![]));
    let obs = PackageDeleteObserver2Stub::new(Obs(got.clone())).into_binder();
    rig.as_shell(|| {
        use rbbinder::Parcelable;
        let mut d = rbbinder::Parcel::new();
        d.write_interface_token("android.content.pm.IPackageManager");
        d.write_i32(1);
        rbabi_app::VersionedPackage { package_name: Some(NOTIFYTEST_PKG.into()), version_code: -1 }.write_to_parcel(&mut d);
        d.write_strong_binder(Some(&obs));
        d.write_i32(0);
        d.write_i32(0);
        let mut r = rig.pm.binder.transact(rifaces_code("DELETE_PACKAGE_VERSIONED"), &d, 0).unwrap();
        rbbinder::Status::read_header(&mut r).unwrap();
    });
    assert_eq!(*got.lock().unwrap(), vec![(NOTIFYTEST_PKG.to_string(), DELETE_SUCCEEDED)]);
}

fn rifaces_code(name: &str) -> u32 {
    use rbifaces::r#gen::android::content::pm::i_package_manager::transactions as t;
    match name {
        "DELETE_PACKAGE_VERSIONED" => t::DELETE_PACKAGE_VERSIONED,
        _ => panic!(),
    }
}

#[test]
fn install_source_and_status_helpers_agree_with_the_core() {
    let rig = Rig::new();
    rig.install(IME_PKG, IME);
    let r = rig.svc.install_path(&rig.file("n.apk", NOTIFYTEST), Some(IME_PKG), 0);
    assert!(r.ok(), "{r:?}");
    let s = rig.as_shell(|| rig.pm.get_install_source_info(NOTIFYTEST_PKG, 0)).unwrap().unwrap();
    assert_eq!(s.installing_package_name.as_deref(), Some(IME_PKG));
    assert_eq!(s.initiating_package_name.as_deref(), Some(IME_PKG));
}

/// Play services' persistent process died of `UnsupportedOperationException: IPackageManager.requestPackageChecksums` (stage-8 logs, 12 times in
/// one run), which in turn killed every app that held a provider of it. The real transaction, answered on the listener from a worker thread.
#[test]
fn request_package_checksums_answers_the_listener_with_the_digests_of_the_apk() {
    use rbbinder::{Parcel, Remotable, SpIBinder};
    use std::sync::mpsc;
    let rig = Rig::new();
    let uid = rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    let apk = rig.svc.with_pm(|pm| pm.get_application_info(rbpm::Caller::system(), NOTIFYTEST_PKG, 0, 0)).unwrap().source_dir;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    struct Listener(std::sync::Mutex<mpsc::Sender<Vec<u8>>>);
    impl Remotable for Listener {
        fn descriptor(&self) -> String {
            "android.content.pm.IOnChecksumsReadyListener".into()
        }
        fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> i32 {
            assert_eq!(code, 1);
            assert!(data.enforce_interface("android.content.pm.IOnChecksumsReadyListener"));
            let _ = self.0.lock().unwrap().send(data.data()[data.data_position()..].to_vec());
            OK
        }
    }
    let listener = SpIBinder::new_local(Listener(std::sync::Mutex::new(tx)));
    let mut d = Parcel::new();
    d.write_interface_token("android.content.pm.IPackageManager");
    d.write_string16(Some(NOTIFYTEST_PKG));
    d.write_bool(false);
    d.write_i32(0); // optional
    d.write_i32(2 | 8 | 1); // required: MD5, SHA256, the fs-verity root
    d.write_i32(-1); // trustedInstallers: null
    d.write_strong_binder(Some(&listener));
    d.write_i32(0);
    d.set_data_position(0).unwrap();
    let mut r = Parcel::new();
    let code = rbifaces::r#gen::android::content::pm::i_package_manager::transactions::REQUEST_PACKAGE_CHECKSUMS;
    let st = rbbinder::with_calling_identity(uid + 1, uid as u32, || rig.svc.package_binder().transact(code, &d, 0));
    let _ = r;
    assert!(st.is_ok(), "{st:?}");
    let bytes = rx.recv_timeout(Duration::from_secs(20)).expect("the listener was called");
    let mut p = Parcel::from_bytes(bytes);
    assert_eq!(p.read_i32().unwrap(), 3); // three checksums
    let mut seen = vec![];
    for _ in 0..3 {
        assert_eq!(p.read_i32().unwrap(), 1); // element marker
        assert_eq!(p.read_i32().unwrap(), 0); // base APK: no split name
        assert_eq!(p.read_i32().unwrap(), 1);
        let ty = p.read_i32().unwrap();
        seen.push((ty, p.read_byte_array().unwrap().unwrap()));
    }
    assert_eq!(seen.iter().map(|s| s.0).collect::<Vec<_>>(), vec![1, 2, 8]);
    let file = std::fs::read(&apk).unwrap();
    use sha2::Digest;
    assert_eq!(seen[2].1, sha2::Sha256::digest(&file).to_vec());
    assert_eq!(seen[1].1, md5::Md5::digest(&file).to_vec());
    assert_eq!(seen[0].1.len(), 32);
}

/// The permission controller died of `UnsupportedOperationException: IPackageManager.getAppMetadataFd` 801 times in one desktop session: the
/// call is permission gated and answers null for a package whose installer supplied no app metadata.
#[test]
fn get_app_metadata_fd_is_null_for_the_system_and_denied_to_apps() {
    use rbbinder::Parcel;
    let rig = Rig::new();
    let uid = rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
    let code = rbifaces::r#gen::android::content::pm::i_package_manager::transactions::GET_APP_METADATA_FD;
    // a plain app has no GET_APP_METADATA
    let _ = uid;
    let mut r = {
        let mut d = Parcel::new();
        d.write_interface_token("android.content.pm.IPackageManager");
        d.write_string16(Some(NOTIFYTEST_PKG));
        d.write_i32(0);
        d.set_data_position(0).unwrap();
        rbbinder::with_calling_identity(uid + 1, uid as u32, || rig.svc.package_binder().transact(code, &d, 0)).unwrap()
    };
    r.set_data_position(0).unwrap();
    assert_eq!(r.read_i32().unwrap(), EX_SECURITY);
    // the system: no exception, a null ParcelFileDescriptor
    let mut d = Parcel::new();
    d.write_interface_token("android.content.pm.IPackageManager");
    d.write_string16(Some(NOTIFYTEST_PKG));
    d.write_i32(0);
    d.set_data_position(0).unwrap();
    let mut r = rbbinder::with_calling_identity(1, 1000, || rig.svc.package_binder().transact(code, &d, 0)).unwrap();
    r.set_data_position(0).unwrap();
    assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
}
