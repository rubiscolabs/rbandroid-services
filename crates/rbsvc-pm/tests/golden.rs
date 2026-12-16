//! Byte-level replies of the service: what a Java client's `Parcel.readException` / `readTypedObject` /
//! `createStringArray` ... will read. Each expected vector is derived from the AIDL Java backend rules (docs/AIDL.md) and the
//! `PackageManagerService` result for the case (null for "not found").

mod common;
use common::*;

use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::content::pm::i_package_installer::transactions as it;
use rbifaces::r#gen::android::content::pm::i_package_manager::{DESCRIPTOR, transactions as t};

fn words(p: &Parcel) -> Vec<i32> {
    p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn raw(b: &SpIBinder, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    build(&mut d);
    b.transact(code, &d, 0).expect("transport")
}

#[test]
fn null_results_are_a_zero_header_and_a_null_marker() {
    let rig = Rig::new();
    let pm = rig.pm.binder.clone();
    rig.as_shell(|| {
        // ApplicationInfo getApplicationInfo(...) -> null parcelable: writeTypedObject(null) = 0
        let r = raw(&pm, DESCRIPTOR, t::GET_APPLICATION_INFO, |d| {
            d.write_str16("no.such");
            d.write_i64(0);
            d.write_i32(0);
        });
        assert_eq!(words(&r), vec![0, 0]);
        // PackageInfo / ActivityInfo / ResolveInfo likewise
        let r = raw(&pm, DESCRIPTOR, t::GET_PACKAGE_INFO, |d| {
            d.write_str16("no.such");
            d.write_i64(0);
            d.write_i32(0);
        });
        assert_eq!(words(&r), vec![0, 0]);
        // String[] getPackagesForUid(uid) -> null array: -1
        let r = raw(&pm, DESCRIPTOR, t::GET_PACKAGES_FOR_UID, |d| d.write_i32(19999));
        assert_eq!(words(&r), vec![0, -1]);
        // String getNameForUid(uid) -> null String16: -1
        let r = raw(&pm, DESCRIPTOR, t::GET_NAME_FOR_UID, |d| d.write_i32(19999));
        assert_eq!(words(&r), vec![0, -1]);
        // ParceledListSlice queryIntentActivities(...) -> typed object 1, N = 0
        let r = raw(&pm, DESCRIPTOR, t::QUERY_INTENT_ACTIVITIES, |d| {
            d.write_i32(1);
            rbbinder::Parcelable::write_to_parcel(&rbabi_intent::Intent::with_action("no.such.ACTION"), d);
            d.write_string16(None);
            d.write_i64(0);
            d.write_i32(0);
        });
        assert_eq!(words(&r), vec![0, 1, 0]);
        // ComponentName getInstantAppResolverComponent() -> null typed object
        let r = raw(&pm, DESCRIPTOR, t::GET_INSTANT_APP_RESOLVER_COMPONENT, |_| {});
        assert_eq!(words(&r), vec![0, 0]);
        // List<ModuleInfo> getInstalledModules(flags) -> empty typed list: N = 0
        let r = raw(&pm, DESCRIPTOR, t::GET_INSTALLED_MODULES, |d| d.write_i32(0));
        assert_eq!(words(&r), vec![0, 0]);
        // ComponentName getHomeActivities(out List<ResolveInfo>) -> null component, empty out list
        let r = raw(&pm, DESCRIPTOR, t::GET_HOME_ACTIVITIES, |_| {});
        assert_eq!(words(&r), vec![0, 0, 0]);
        // ParceledListSlice getSystemAvailableFeatures(): non-empty, class name FeatureInfo
        let r = raw(&pm, DESCRIPTOR, t::GET_SYSTEM_AVAILABLE_FEATURES, |_| {});
        let w = words(&r);
        assert_eq!((w[0], w[1]), (0, 1));
        assert!(w[2] > 5);
        assert_eq!(rbabi_pm::slice::peek_class_name(&Parcel::from_bytes(r.data()[4..].to_vec())).as_deref(), Some("android.content.pm.FeatureInfo"));
    });
}

#[test]
fn primitive_results_through_the_generated_stub() {
    let rig = Rig::new();
    let pm = rig.pm.binder.clone();
    rig.as_shell(|| {
        let r = raw(&pm, DESCRIPTOR, t::HAS_SYSTEM_FEATURE, |d| {
            d.write_str16("android.hardware.touchscreen");
            d.write_i32(0);
        });
        assert_eq!(words(&r), vec![0, 1]);
        let r = raw(&pm, DESCRIPTOR, t::IS_SAFE_MODE, |_| {});
        assert_eq!(words(&r), vec![0, 0]);
        let r = raw(&pm, DESCRIPTOR, t::GET_PACKAGE_UID, |d| {
            d.write_str16("no.such");
            d.write_i64(0);
            d.write_i32(0);
        });
        assert_eq!(words(&r), vec![0, -1]);
        let r = raw(&pm, DESCRIPTOR, t::IS_FIRST_BOOT, |_| {});
        assert_eq!(words(&r), vec![0, 1]);
    });
}

#[test]
fn exceptions_have_the_java_header_layout() {
    let rig = Rig::new();
    let pm = rig.pm.binder.clone();
    // getInstallerPackageName of an unknown package: IllegalArgumentException("Unknown package: ...")
    let mut r = rig.as_shell(|| raw(&pm, DESCRIPTOR, t::GET_INSTALLER_PACKAGE_NAME, |d| d.write_str16("no.such")));
    assert_eq!(r.read_i32().unwrap(), EX_ILLEGAL_ARGUMENT);
    let msg = r.read_string16().unwrap().unwrap();
    assert!(msg.contains("no.such"), "{msg}");
    assert_eq!(r.read_i32().unwrap(), 0, "no remote stack trace");
    assert_eq!(r.data_avail(), 0);
    // a request for another interface: SecurityException("Binder invocation to an incorrect interface")
    let mut r = raw(&pm, "android.content.pm.IBogus", t::GET_PACKAGE_INFO, |_| {});
    assert_eq!(r.read_i32().unwrap(), EX_SECURITY);
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("Binder invocation to an incorrect interface"));
    // a call from an app to a method it may not call: set_permissions_result needs INSTALL_PACKAGES
    let app = rig.install(IME_PKG, IME);
    let installer = rig.as_app(app, || rig.pm.installer().unwrap());
    let e = rig.as_app(app, || installer.set_permissions_result(1, true)).unwrap_err();
    assert!(matches!(e, Status::Exception { code: EX_SECURITY, .. }), "{e}");
}

#[test]
fn installer_replies() {
    let rig = Rig::new();
    let installer = rig.as_shell(|| rig.pm.installer().unwrap());
    let d = "android.content.pm.IPackageInstaller";
    rig.as_shell(|| {
        // SessionInfo getSessionInfo(unknown) -> null
        let r = raw(&installer.binder, d, it::GET_SESSION_INFO, |p| p.write_i32(12345));
        assert_eq!(words(&r), vec![0, 0]);
        // getStagedSessions() -> empty slice
        let r = raw(&installer.binder, d, it::GET_STAGED_SESSIONS, |_| {});
        assert_eq!(words(&r), vec![0, 1, 0]);
        // getAllSessions(0) with no session
        let r = raw(&installer.binder, d, it::GET_ALL_SESSIONS, |p| p.write_i32(0));
        assert_eq!(words(&r), vec![0, 1, 0]);
        // ComponentName getDeveloperVerificationServiceProvider() -> null
        let r = raw(&installer.binder, d, it::GET_DEVELOPER_VERIFICATION_SERVICE_PROVIDER, |_| {});
        assert_eq!(words(&r), vec![0, 0]);
    });
}
