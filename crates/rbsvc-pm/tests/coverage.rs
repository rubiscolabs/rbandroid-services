//! Every transaction code of `IPackageManager` (222), `IPackageInstaller` (34) and `IPackageInstallerSession` (34) gets an
//! answer: either a real one or `UnsupportedOperationException` (the "not supported" rows of docs/core/rbpm.md section 6).
//! `UNKNOWN_TRANSACTION` or a transport failure is a bug.

mod common;
use common::*;

use rbbinder::status::{BAD_TYPE, BAD_VALUE, EX_UNSUPPORTED_OPERATION, NOT_ENOUGH_DATA, UNEXPECTED_NULL, status_name};
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::content::pm as pm;

/// Calls `code` with an empty argument list and returns Ok(answered?) / Err on transport failure.
fn probe(b: &SpIBinder, descriptor: &str, code: u32, oneway: bool) -> Result<bool, String> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    // zero filled arguments: empty strings and arrays, `false`/0 numbers, null parcelables
    for _ in 0..64 {
        d.write_i32(0);
    }
    let flags = if oneway { rbbinder::FLAG_ONEWAY } else { 0 };
    let r = b.transact(code, &d, flags);
    let mut r = match r {
        Ok(r) => r,
        // the generated stub reports a request with missing arguments as NOT_ENOUGH_DATA: the method exists
        Err(e) if e == NOT_ENOUGH_DATA || e == BAD_VALUE || e == UNEXPECTED_NULL || e == BAD_TYPE => return Ok(true),
        Err(e) => return Err(format!("transport error {e} ({})", status_name(e))),
    };
    if oneway {
        return Ok(true);
    }
    match Status::read_header(&mut r) {
        Ok(()) => Ok(true),
        Err(Status::Exception { code, .. }) if code == EX_UNSUPPORTED_OPERATION => Ok(false),
        Err(Status::Transport(e)) => Err(format!("transport error {e}")),
        Err(_) => Ok(true), // an argument error: the handler ran
    }
}

fn run(b: &SpIBinder, descriptor: &str, methods: &[::rbaidl::rt::MethodInfo]) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut answered = vec![];
    let mut unsupported = vec![];
    for m in methods {
        match probe(b, descriptor, m.code, m.oneway) {
            Ok(true) => answered.push(m.name),
            Ok(false) => unsupported.push(m.name),
            Err(e) => panic!("{descriptor}.{} (code {}): {e}", m.name, m.code),
        }
    }
    (answered, unsupported)
}

#[test]
fn every_package_manager_method_is_answered_or_documented_unsupported() {
    let rig = Rig::new();
    assert_eq!(pm::i_package_manager::METHODS.len(), 222);
    let (answered, unsupported) = rig.as_shell(|| run(&rig.pm.binder, pm::i_package_manager::DESCRIPTOR, pm::i_package_manager::METHODS));
    eprintln!("IPackageManager: {} answered, {} unsupported: {unsupported:?}", answered.len(), unsupported.len());
    // docs/core/rbpm.md section 6 "not supported" rows, plus the host (storage / ART) ones
    let expected: &[&str] = &[
        "getAppMetadataFd",
        "getPreferredActivityBackup",
        "restorePreferredActivities",
        "getDefaultAppsBackup",
        "restoreDefaultApps",
        "getDomainVerificationBackup",
        "restoreDomainVerification",
        "freeStorageAndNotify",
        "freeStorage",
        "enterSafeMode",
        "getMoveStatus",
        "registerMoveCallback",
        "unregisterMoveCallback",
        "movePackage",
        "movePrimaryStorage",
        "verifyPendingInstall",
        "extendVerificationTimeout",
        "verifyIntentFilter",
        "getVerifierDeviceIdentity",
        "getKeySetByAlias",
        "getSigningKeySet",
        "isPackageSignedByKeySet",
        "isPackageSignedByKeySetExactly",
        "getInstantAppCookie",
        "setInstantAppCookie",
        "getInstantAppIcon",
        "setRequiredForSystemUser",
        "getInstantAppAndroidId",
        "getArtManager",
        "requestPackageChecksums",
        "setMimeGroup",
        "getHoldLockToken",
        "holdLock",
        "getPropertyAsUser",
        "queryProperty",
        "getArchivedPackage",
        "getArchivedAppIcon",
        "setPageSizeAppCompatFlagsSettingsOverride",
        // answered by the seams: unsupported only while the `BroadcastSink` / `PermissionHost` of the rig do not provide them
        "getLaunchIntentSenderForPackage",
        "removePermission",
    ];
    // every method answered "unsupported" is a documented one (a documented method with a parcelable argument answers
    // NullPointerException to the zero filled probe instead, which is also fine: the stub never reached the default)
    for u in &unsupported {
        assert!(expected.contains(u), "{u} answers UnsupportedOperationException but is not documented as unsupported");
    }
    assert_eq!(answered.len() + unsupported.len(), 222);
    assert!(unsupported.len() >= 14, "{}", unsupported.len());
}

#[test]
fn every_installer_and_session_method_is_answered_or_documented_unsupported() {
    let rig = Rig::new();
    let installer = rig.as_shell(|| rig.pm.installer().unwrap());
    assert_eq!(pm::i_package_installer::METHODS.len(), 34);
    let (a, u) = rig.as_shell(|| run(&installer.binder, pm::i_package_installer::DESCRIPTOR, pm::i_package_installer::METHODS));
    eprintln!("IPackageInstaller: {} answered, {} unsupported: {u:?}", a.len(), u.len());
    let e = vec![
        "setAllowUnlimitedSilentUpdates",
        "setSilentUpdatesThrottleTime",
        "checkInstallConstraints",
        "waitForInstallConstraints",
        "requestArchive",
        "requestUnarchive",
        "installPackageArchived",
        "reportUnarchivalStatus",
        "getDeveloperVerificationPolicy",
        "setDeveloperVerificationPolicy",
        "setDeveloperVerificationUserResponse",
        "getDeveloperVerificationUserConfirmationInfo",
        "addDeveloperVerificationExperiment",
        "clearDeveloperVerificationExperiment",
    ];
    for x in &u {
        assert!(e.contains(x), "{x} is not documented as unsupported");
    }
    assert_eq!(a.len() + u.len(), 34);

    // a session binder
    let store = rig.install(IME_PKG, IME);
    let sess = rig.as_app(store, || {
        let i = rig.pm.installer().unwrap();
        let id = i.create_session(&rbabi_pm::SessionParams::new(1), IME_PKG, 0).unwrap();
        i.open_session(id).unwrap()
    });
    assert_eq!(pm::i_package_installer_session::METHODS.len(), 34);
    let (a, u) = rig.as_app(store, || run(&sess.binder, pm::i_package_installer_session::DESCRIPTOR, pm::i_package_installer_session::METHODS));
    eprintln!("IPackageInstallerSession: {} answered, {} unsupported: {u:?}", a.len(), u.len());
    let e = vec![
        "stageViaHardLink",
        "setChecksums",
        "requestChecksums",
        "transfer",
        "getDataLoaderParams",
        "addFile",
        "removeFile",
        "addChildSessionId",
        "removeChildSessionId",
        "requestUserPreapproval",
        "getAppMetadataFd",
        "openWriteAppMetadata",
        "removeAppMetadata",
        "setPreVerifiedDomains",
    ];
    for x in &u {
        assert!(e.contains(x), "{x} is not documented as unsupported");
    }
}

#[test]
fn handled_codes_are_valid_transaction_codes() {
    let rig = Rig::new();
    let h = rbsvc_pm::pm_handlers::handled_codes(rig.svc.shared());
    assert!(h.len() > 60, "{}", h.len());
    assert!(h.iter().all(|c| (1..=222).contains(c)));
    let mut sorted = h.clone();
    sorted.dedup();
    assert_eq!(sorted.len(), h.len());
}

/// The generated stub refuses the methods with unmapped types; the interception must cover each of them that has a
/// documented answer (the 44 blocked `IPackageManager` methods minus the documented unsupported ones).
#[test]
fn every_method_the_stub_cannot_generate_is_intercepted_or_unsupported() {
    let rig = Rig::new();
    let handled = rbsvc_pm::pm_handlers::handled_codes(rig.svc.shared());
    let unsupported_names = [
        "getVerifierDeviceIdentity",
        "getKeySetByAlias",
        "getSigningKeySet",
        "isPackageSignedByKeySet",
        "isPackageSignedByKeySetExactly",
        "getInstantAppIcon",
        "requestPackageChecksums",
        "getPropertyAsUser",
        "queryProperty",
        "getArchivedPackage",
        "getArchivedAppIcon",
    ];
    for m in pm::i_package_manager::METHODS.iter().filter(|m| !m.supported) {
        assert!(handled.contains(&m.code) || unsupported_names.contains(&m.name), "{} ({}) is neither intercepted nor documented unsupported", m.name, m.code);
    }
}
