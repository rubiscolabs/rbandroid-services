//! Install-time grant decisions (`AppIdPermissionPolicy.evaluatePermissionState` and friends): one scenario per
//! protection level / flag, taken from the Android 16 source.

mod common;
use common::*;
use rbperm::protection::*;
use rbperm::*;

const SIGONLY: &str = "android.permission.SIGNATURE_ONLY";
const INSTALL_PKGS: &str = "android.permission.INSTALL_PACKAGES";

// ---------------------------------------------------------------- normal permissions

#[test]
fn normal_permission_is_granted_at_install() {
    let mut w = world();
    w.install(app(
        "com.a",
        APP1,
        34,
        &[INTERNET, "android.permission.VIBRATE"],
    ));
    assert!(w.granted("com.a", INTERNET));
    assert!(w.granted("com.a", "android.permission.VIBRATE"));
    assert_eq!(w.flags(APP1, INTERNET), pf::INSTALL_GRANTED);
}

#[test]
fn unrequested_permission_is_not_granted() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[INTERNET]));
    assert!(!w.granted("com.a", "android.permission.VIBRATE"));
    assert!(!w.granted_uid(APP1, "android.permission.VIBRATE"));
}

#[test]
fn unknown_permission_is_install_revoked_and_stays_revoked_when_defined_later() {
    let mut w = world();
    // app A requests a normal permission defined by app B, which is installed later
    w.install(app("com.a", APP1, 34, &["com.b.NORMAL"]));
    assert_eq!(w.flags(APP1, "com.b.NORMAL"), pf::INSTALL_REVOKED);
    let b = PackageState::new("com.b", APP2, 34)
        .signed("sig:b")
        .declaring(vec![PermissionInfo::new(
            "com.b.NORMAL",
            "com.b",
            PROTECTION_NORMAL,
        )]);
    w.install(b);
    // the permission now exists, but app A was installed before it did: Android does not grant it retroactively
    assert!(!w.granted("com.a", "com.b.NORMAL"));
    // installing a *new* app that requests it is granted
    w.install(app("com.c", APP3, 34, &["com.b.NORMAL"]));
    assert!(w.granted("com.c", "com.b.NORMAL"));
    // ... and so is an update of A that is now an "installed package" requesting it
    w.install(app("com.a", APP1, 34, &["com.b.NORMAL"]));
    assert!(w.granted("com.a", "com.b.NORMAL"));
}

#[test]
fn system_app_gets_a_normal_permission_defined_later() {
    let mut w = world();
    w.install(app("com.sys", APP1, 34, &["com.b.NORMAL"]).system());
    assert_eq!(w.flags(APP1, "com.b.NORMAL"), pf::INSTALL_REVOKED);
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.NORMAL",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    assert!(
        w.granted("com.sys", "com.b.NORMAL"),
        "isRequestedBySystemPackage"
    );
}

#[test]
fn install_granted_normal_permission_survives_package_removal_of_definer_then_becomes_unknown() {
    let mut w = world();
    let b = PackageState::new("com.b", APP2, 34)
        .signed("sig:b")
        .declaring(vec![PermissionInfo::new(
            "com.b.NORMAL",
            "com.b",
            PROTECTION_NORMAL,
        )]);
    w.install(b);
    w.install(app("com.a", APP1, 34, &["com.b.NORMAL"]));
    assert!(w.granted("com.a", "com.b.NORMAL"));
    w.rb.remove_package("com.b");
    assert!(w.rb.perms.get_permission("com.b.NORMAL").is_none());
    assert!(
        !w.granted("com.a", "com.b.NORMAL"),
        "permission trimmed -> INSTALL_REVOKED"
    );
    assert_eq!(w.flags(APP1, "com.b.NORMAL"), pf::INSTALL_REVOKED);
}

#[test]
fn compat_permissions_are_granted_to_old_targets() {
    let mut w = world();
    // WRITE_EXTERNAL_STORAGE / READ_PHONE_STATE are added to apps targeting < DONUT; POST_NOTIFICATIONS to < TIRAMISU
    w.install(app("com.old", APP1, 32, &[]));
    assert!(
        w.rb.perms
            .implicit_permissions("com.old")
            .contains(&NOTIF.to_string())
    );
    assert!(
        w.rb.perms
            .requested_permissions("com.old")
            .contains(&NOTIF.to_string())
    );
    let w2 = {
        let mut w2 = world();
        w2.install(app("com.new", APP1, 34, &[]));
        w2
    };
    assert!(w2.rb.perms.implicit_permissions("com.new").is_empty());
}

// ---------------------------------------------------------------- signature permissions

#[test]
fn signature_permission_same_signer_as_definer() {
    let mut w = world();
    let b = PackageState::new("com.b", APP2, 34)
        .signed("sig:b")
        .declaring(vec![PermissionInfo::new(
            "com.b.SIG",
            "com.b",
            PROTECTION_SIGNATURE,
        )]);
    w.install(b);
    w.install(
        PackageState::new("com.same", APP1, 34)
            .requesting(&["com.b.SIG"])
            .signed("sig:b"),
    );
    w.install(
        PackageState::new("com.diff", APP3, 34)
            .requesting(&["com.b.SIG"])
            .signed(OTHER_SIG),
    );
    assert!(w.granted("com.same", "com.b.SIG"));
    assert!(!w.granted("com.diff", "com.b.SIG"));
    assert_eq!(w.flags(APP1, "com.b.SIG"), pf::PROTECTION_GRANTED);
    assert_eq!(w.flags(APP3, "com.b.SIG"), 0);
}

#[test]
fn signature_permission_of_the_platform_goes_to_platform_signed_apps() {
    let mut w = world();
    // a platform-signed (not system) app: granted by signature, the allowlist only matters for "android" permissions
    // requested by apps outside the system image (see below), so use a system app
    w.install(
        app("com.plat", APP1, 34, &[SIGONLY])
            .system()
            .signed(PLATFORM_SIG),
    );
    w.install(app("com.rand", APP2, 34, &[SIGONLY]).signed(OTHER_SIG));
    assert!(w.granted("com.plat", SIGONLY));
    assert!(!w.granted("com.rand", SIGONLY));
}

#[test]
fn signature_permission_allowlist_for_platform_permissions() {
    // signature_permission_allowlist_enabled: a platform-signed app *outside* the system image needs an allowlist
    // entry for platform signature permissions. Debuggable builds only log.
    let mut strict = world_with(PermissionConfig {
        debuggable: false,
        ..Default::default()
    });
    strict.install(app("com.plat", APP1, 34, &[SIGONLY]).signed(PLATFORM_SIG));
    assert!(
        !strict.granted("com.plat", SIGONLY),
        "platform-signed non-system app, no allowlist, user build"
    );
    let mut dbg = world();
    dbg.install(app("com.plat", APP1, 34, &[SIGONLY]).signed(PLATFORM_SIG));
    assert!(
        dbg.granted("com.plat", SIGONLY),
        "debuggable: logged, still granted"
    );
    let mut forced = world_with(PermissionConfig {
        signature_allowlist_force_enforced: true,
        ..Default::default()
    });
    forced.install(app("com.plat", APP1, 34, &[SIGONLY]).signed(PLATFORM_SIG));
    assert!(!forced.granted("com.plat", SIGONLY));
    // a system app is a "factory app" and needs no entry
    let mut sysapp = world_with(PermissionConfig {
        debuggable: false,
        ..Default::default()
    });
    sysapp.install(
        app("com.plat", APP1, 34, &[SIGONLY])
            .system()
            .signed(PLATFORM_SIG),
    );
    assert!(sysapp.granted("com.plat", SIGONLY));
    // an updated system app counts as factory only if the disabled system package requested it
    let mut upd = world_with(PermissionConfig {
        debuggable: false,
        ..Default::default()
    });
    let mut u = app("com.plat", APP1, 34, &[SIGONLY])
        .system()
        .signed(PLATFORM_SIG);
    u.is_updated_system_app = true;
    upd.rb
        .perms
        .set_disabled_system_package(app("com.plat", APP1, 34, &[]).system().signed(PLATFORM_SIG));
    upd.install(u.clone());
    assert!(!upd.granted("com.plat", SIGONLY));
    upd.rb.perms.set_disabled_system_package(
        app("com.plat", APP1, 34, &[SIGONLY])
            .system()
            .signed(PLATFORM_SIG),
    );
    upd.install(u);
    assert!(upd.granted("com.plat", SIGONLY));
}

#[test]
fn signature_allowlist_entry_grants_non_system_platform_signed_app() {
    let mut w = world_with(PermissionConfig {
        debuggable: false,
        ..Default::default()
    });
    // platform-signed but not on the system image; listed in `<signature-permissions>` of the (system) allowlist
    w.install(app("com.vendor.sigapp", APP1, 34, &[SIGONLY]).signed(PLATFORM_SIG));
    w.install(app("com.vendor.unlisted", APP2, 34, &[SIGONLY]).signed(PLATFORM_SIG));
    assert!(w.granted("com.vendor.sigapp", SIGONLY));
    assert!(!w.granted("com.vendor.unlisted", SIGONLY));
}

#[test]
fn signature_permission_follows_signing_change_on_update() {
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.SIG",
                "com.b",
                PROTECTION_SIGNATURE,
            )]),
    );
    w.install(
        PackageState::new("com.c", APP1, 34)
            .requesting(&["com.b.SIG"])
            .signed("sig:b"),
    );
    assert!(w.granted("com.c", "com.b.SIG"));
    // the definer is re-signed (key rotation without lineage): the grant of the *other* app must be re-evaluated
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b2")
            .declaring(vec![PermissionInfo::new(
                "com.b.SIG",
                "com.b",
                PROTECTION_SIGNATURE,
            )]),
    );
    assert!(!w.granted("com.c", "com.b.SIG"));
}

#[test]
fn signature_permission_via_rotation_lineage() {
    use rbperm::signing::cap;
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:new")
            .declaring(vec![PermissionInfo::new(
                "com.b.SIG",
                "com.b",
                PROTECTION_SIGNATURE,
            )]),
    );
    // com.b was re-signed from sig:old with the PERMISSION capability
    let mut b = PackageState::new("com.b", APP2, 34).declaring(vec![PermissionInfo::new(
        "com.b.SIG",
        "com.b",
        PROTECTION_SIGNATURE,
    )]);
    b.signing = SigningInfo::with_lineage(&[("sig:old", cap::PERMISSION), ("sig:new", 0)]);
    w.install(b);
    w.install(
        PackageState::new("com.old", APP1, 34)
            .requesting(&["com.b.SIG"])
            .signed("sig:old"),
    );
    assert!(
        w.granted("com.old", "com.b.SIG"),
        "ancestor with PERMISSION capability"
    );
    let mut b2 = PackageState::new("com.b", APP2, 34).declaring(vec![PermissionInfo::new(
        "com.b.SIG",
        "com.b",
        PROTECTION_SIGNATURE,
    )]);
    b2.signing = SigningInfo::with_lineage(&[("sig:old", 0), ("sig:new", 0)]);
    w.install(b2);
    assert!(
        !w.granted("com.old", "com.b.SIG"),
        "capability revoked by the lineage"
    );
}

// ---------------------------------------------------------------- privileged

#[test]
fn privileged_permission_needs_privileged_system_app_and_allowlist() {
    let mut w = world();
    // system + privileged + allowlisted (privapp-permissions in platform.xml fixture)
    w.install(app("com.sys.priv", APP1, 34, &[INSTALL_PKGS]).privileged());
    assert!(w.granted("com.sys.priv", INSTALL_PKGS));
    // system but not privileged
    w.install(app("com.sys.plain", APP2, 34, &[INSTALL_PKGS]).system());
    assert!(!w.granted("com.sys.plain", INSTALL_PKGS));
    // third-party app
    w.install(app("com.user", APP3, 34, &[INSTALL_PKGS]));
    assert!(!w.granted("com.user", INSTALL_PKGS));
}

#[test]
fn privapp_deny_permission_blocks_even_a_privileged_app() {
    let mut w = world();
    w.install(app("com.sys.priv", APP1, 34, &["android.permission.NET_ADMIN"]).privileged());
    assert!(!w.granted("com.sys.priv", "android.permission.NET_ADMIN"));
}

#[test]
fn privileged_app_missing_from_allowlist_enforce_log_disable() {
    // enforce (user build): not granted and the violation fails on_system_ready
    let mut w = world();
    w.install(app("com.sys.unlisted", APP1, 34, &[INSTALL_PKGS]).privileged());
    assert!(!w.granted("com.sys.unlisted", INSTALL_PKGS));
    assert!(
        w.rb.perms
            .privapp_violations()
            .iter()
            .any(|v| v.contains("com.sys.unlisted") && v.contains(INSTALL_PKGS))
    );
    assert!(matches!(
        w.rb.perms.on_system_ready(),
        Err(PermError::IllegalState(_))
    ));
    // log: granted
    let mut l = world_with(PermissionConfig {
        privapp_enforcement: PrivappEnforcement::Log,
        ..Default::default()
    });
    l.install(app("com.sys.unlisted", APP1, 34, &[INSTALL_PKGS]).privileged());
    assert!(l.granted("com.sys.unlisted", INSTALL_PKGS));
    assert!(l.rb.perms.on_system_ready().is_ok());
    // disable: granted
    let mut d = world_with(PermissionConfig {
        privapp_enforcement: PrivappEnforcement::Disable,
        ..Default::default()
    });
    d.install(app("com.sys.unlisted", APP1, 34, &[INSTALL_PKGS]).privileged());
    assert!(d.granted("com.sys.unlisted", INSTALL_PKGS));
}

#[test]
fn updated_privileged_system_app_uses_the_disabled_package() {
    let mut w = world();
    // the system image version requested INSTALL_PACKAGES (and is not in the allowlist: updated system apps are
    // exempt from the allowlist check); the update still requests it
    w.rb.perms.set_disabled_system_package(
        app("com.sys.unlisted", APP1, 34, &[INSTALL_PKGS]).privileged(),
    );
    let mut upd = app("com.sys.unlisted", APP1, 34, &[INSTALL_PKGS]).privileged();
    upd.is_updated_system_app = true;
    w.install(upd);
    assert!(w.granted("com.sys.unlisted", INSTALL_PKGS));
    // the update asks for something the system image version did not: no grant
    let mut upd2 = app("com.sys.priv", APP2, 34, &[INSTALL_PKGS]).privileged();
    upd2.is_updated_system_app = true;
    w.rb.perms
        .set_disabled_system_package(app("com.sys.priv", APP2, 34, &[]).privileged());
    w.install(upd2);
    assert!(!w.granted("com.sys.priv", INSTALL_PKGS));
}

#[test]
fn legacy_signature_or_system_is_signature_plus_privileged() {
    let mut w = world();
    let info =
        w.rb.perms
            .get_permission("android.permission.LEGACY_SIG_OR_SYSTEM")
            .unwrap()
            .info
            .clone();
    assert_eq!(info.protection(), PROTECTION_SIGNATURE);
    assert!(info.protection_flags() & PROTECTION_FLAG_PRIVILEGED != 0);
    // a privileged system app is not enough while the platform allowlist is enforced for "android" permissions...
    w.install(
        app(
            "com.sys.priv",
            APP1,
            34,
            &["android.permission.LEGACY_SIG_OR_SYSTEM"],
        )
        .privileged(),
    );
    assert!(
        !w.granted("com.sys.priv", "android.permission.LEGACY_SIG_OR_SYSTEM"),
        "not in the privapp allowlist"
    );
}

#[test]
fn vendor_privileged_needs_the_vendor_privileged_flag() {
    let mut w = world();
    let mut vendor = app(
        "com.sys.vendorpriv",
        APP1,
        34,
        &["android.permission.VPRIV", INSTALL_PKGS],
    )
    .privileged();
    vendor.is_vendor = true;
    // allowlisted in the *system* allowlist, but vendor apps use the vendor allowlist -> not listed there
    w.install(vendor);
    assert!(!w.granted("com.sys.vendorpriv", "android.permission.VPRIV"));
    // with a vendor allowlist entry, only the vendorPrivileged permission is granted
    let mut sys = system_config();
    sys.read_file(
        "/vendor/etc/permissions/p.xml",
        r#"<permissions><privapp-permissions package="com.v"><permission name="android.permission.VPRIV"/><permission name="android.permission.INSTALL_PACKAGES"/></privapp-permissions></permissions>"#,
        &sysconfig::Partition::Vendor,
        &sysconfig::ParseOptions::default(),
    )
    .unwrap();
    let host = FakeHost::new();
    let mut rb = Rbperm::new(
        sys,
        PermissionConfig::default(),
        AppOpsConfig::default(),
        host.arc(),
    );
    rb.add_package(platform_package());
    let mut v = app(
        "com.v",
        APP2,
        34,
        &["android.permission.VPRIV", INSTALL_PKGS],
    )
    .privileged();
    v.is_vendor = true;
    rb.add_package(v);
    assert_eq!(
        rb.perms
            .check_permission("com.v", "android.permission.VPRIV", 0),
        0
    );
    assert_ne!(
        rb.perms.check_permission("com.v", INSTALL_PKGS, 0),
        0,
        "vendor apps can only get vendorPrivileged permissions"
    );
}

#[test]
fn oem_permission_needs_explicit_oem_allowlist() {
    let mut w = world();
    let mut oem = app("com.oem.app", APP1, 34, &["android.permission.OEMP"]).system();
    oem.is_oem = true;
    w.install(oem);
    assert!(w.granted("com.oem.app", "android.permission.OEMP"));
    let mut oem2 = app("com.oem.other", APP2, 34, &["android.permission.OEMP"]).system();
    oem2.is_oem = true;
    w.install(oem2);
    assert!(
        !w.granted("com.oem.other", "android.permission.OEMP"),
        "an oem app without allowlist entry"
    );
    w.install(app("com.nonoem", APP3, 34, &["android.permission.OEMP"]).system());
    assert!(!w.granted("com.nonoem", "android.permission.OEMP"));
}

// ---------------------------------------------------------------- protection flags

#[test]
fn manage_documents_goes_to_the_file_picker_whatever_its_signature() {
    // MANAGE_DOCUMENTS is `signature|role`: the image's file picker (DocumentsUIGoogle) is signed with its own key, not the platform's
    let mut w = world();
    w.rb.perms.set_known_packages(KnownPackage::Documenter, &["com.google.android.documentsui"]);
    for (n, id) in [("com.google.android.documentsui", 1), ("com.other", 2)] {
        w.install(app(n, 10_100 + id, 34, &["android.permission.MANAGE_DOCUMENTS"]).signed(&format!("sig:{n}")));
    }
    assert!(w.granted("com.google.android.documentsui", "android.permission.MANAGE_DOCUMENTS"));
    assert!(!w.granted("com.other", "android.permission.MANAGE_DOCUMENTS"), "only the picker");
}

#[test]
fn pre23_permission_for_legacy_apps_only() {
    let mut w = world();
    w.install(app("com.legacy", APP1, 22, &["android.permission.PRE23"]));
    w.install(app("com.modern", APP2, 23, &["android.permission.PRE23"]));
    assert!(w.granted("com.legacy", "android.permission.PRE23"));
    assert!(!w.granted("com.modern", "android.permission.PRE23"));
}

#[test]
fn installer_verifier_setup_known_packages() {
    let mut w = world();
    w.rb.perms
        .set_known_packages(KnownPackage::Installer, &["com.installer"]);
    w.rb.perms
        .set_known_packages(KnownPackage::PermissionController, &["com.permctl"]);
    w.rb.perms
        .set_known_packages(KnownPackage::Verifier, &["com.verifier"]);
    w.rb.perms
        .set_known_packages(KnownPackage::SetupWizard, &["com.setup"]);
    w.rb.perms
        .set_known_packages(KnownPackage::Companion, &["com.companion"]);
    for (n, id) in [
        ("com.installer", 1),
        ("com.permctl", 2),
        ("com.verifier", 3),
        ("com.setup", 4),
        ("com.companion", 5),
        ("com.nobody", 6),
    ] {
        w.install(
            app(
                n,
                10_100 + id,
                34,
                &[
                    "android.permission.INSTALLER_ONLY",
                    "android.permission.VERIFIER_ONLY",
                    "android.permission.SETUP_ONLY",
                    "android.permission.COMPANION_ONLY",
                ],
            )
            .signed(&format!("sig:{n}")),
        );
    }
    let g = |p: &str, perm: &str| w.granted(p, perm);
    assert!(g("com.installer", "android.permission.INSTALLER_ONLY"));
    assert!(
        g("com.permctl", "android.permission.INSTALLER_ONLY"),
        "the permission controller counts as installer"
    );
    assert!(!g("com.verifier", "android.permission.INSTALLER_ONLY"));
    assert!(g("com.verifier", "android.permission.VERIFIER_ONLY"));
    assert!(g("com.setup", "android.permission.SETUP_ONLY"));
    assert!(!g("com.setup", "android.permission.VERIFIER_ONLY"));
    assert!(g("com.companion", "android.permission.COMPANION_ONLY"));
    assert!(!g("com.nobody", "android.permission.INSTALLER_ONLY"));
}

#[test]
fn preinstalled_flag_requires_a_system_app() {
    let mut w = world();
    w.install(
        app(
            "com.sys",
            APP1,
            34,
            &["android.permission.PREINSTALLED_ONLY"],
        )
        .system(),
    );
    w.install(app(
        "com.user",
        APP2,
        34,
        &["android.permission.PREINSTALLED_ONLY"],
    ));
    assert!(w.granted("com.sys", "android.permission.PREINSTALLED_ONLY"));
    assert!(!w.granted("com.user", "android.permission.PREINSTALLED_ONLY"));
}

#[test]
fn module_flag_requires_an_apex_package() {
    let mut w = world();
    let mut m = app(
        "com.apex.app",
        APP1,
        34,
        &["android.permission.MODULE_ONLY"],
    );
    m.apex_module_name = Some("com.android.foo".into());
    w.install(m);
    w.install(app(
        "com.user",
        APP2,
        34,
        &["android.permission.MODULE_ONLY"],
    ));
    assert!(w.granted("com.apex.app", "android.permission.MODULE_ONLY"));
    assert!(!w.granted("com.user", "android.permission.MODULE_ONLY"));
}

#[test]
fn a_module_signed_apex_permission_controller_holds_the_runtime_permission_manager_permissions_only_by_role() {
    // Stage 8: the image's permission controller (`/apex/com.android.permission/priv-app`) is signed with its module key, not the platform
    // key, and GRANT_/REVOKE_RUNTIME_PERMISSIONS are `signature|installer|verifier`: it holds them through the permission-controller
    // role (`KnownPackages.PACKAGE_PERMISSION_CONTROLLER`, counted as an installer by AppIdPermissionPolicy). Without the role wired
    // (rbserver never called `set_known_packages`) its first `getPermissionFlags` died with a SecurityException.
    let mut ctl = app("com.permctl", APP2, 36, &[GRANT_RT, REVOKE_RT]).signed("sig:module-key").privileged();
    ctl.apex_module_name = Some("com.android.permission".into());
    let mut w = world();
    w.install(ctl.clone());
    assert!(!w.granted_uid(APP2, GRANT_RT), "no role, no signature match: not granted");
    assert!(!w.granted_uid(APP2, REVOKE_RT));

    let mut w = world();
    w.rb.perms.set_known_packages(KnownPackage::PermissionController, &["com.permctl"]);
    w.install(ctl);
    assert!(w.granted_uid(APP2, GRANT_RT), "the permission controller role grants GRANT_RUNTIME_PERMISSIONS");
    assert!(w.granted_uid(APP2, REVOKE_RT));
    // another module-signed package without the role stays without
    let mut other = app("com.other.apex", APP3, 36, &[GRANT_RT]).signed("sig:module-key").privileged();
    other.apex_module_name = Some("com.android.permission".into());
    w.install(other);
    assert!(!w.granted_uid(APP3, GRANT_RT));
}

#[test]
fn known_signer_permission() {
    let mut w = world();
    let mut info = PermissionInfo::new(
        "com.b.KS",
        "com.b",
        PROTECTION_SIGNATURE | PROTECTION_FLAG_KNOWN_SIGNER,
    );
    info.known_certs = ["sig:trusted".to_string()].into();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![info.clone()]),
    );
    w.install(
        PackageState::new("com.t", APP1, 34)
            .requesting(&["com.b.KS"])
            .signed("sig:trusted"),
    );
    w.install(
        PackageState::new("com.u", APP3, 34)
            .requesting(&["com.b.KS"])
            .signed("sig:untrusted"),
    );
    assert!(w.granted("com.t", "com.b.KS"));
    assert!(!w.granted("com.u", "com.b.KS"));
    // changing the known certs re-evaluates the grants
    info.known_certs = ["sig:untrusted".to_string()].into();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![info]),
    );
    assert!(!w.granted("com.t", "com.b.KS"));
    assert!(w.granted("com.u", "com.b.KS"));
}

#[test]
fn development_permission_is_granted_by_runtime_grant_not_install() {
    let mut w = world();
    w.install(app("com.dbg", APP1, 34, &["android.permission.DEV_PERM"]));
    assert!(!w.granted("com.dbg", "android.permission.DEV_PERM"));
    w.grant("com.dbg", "android.permission.DEV_PERM");
    assert!(w.granted("com.dbg", "android.permission.DEV_PERM"));
    // and the grant survives an update (RUNTIME_GRANTED is retained for development permissions)
    w.install(app("com.dbg", APP1, 34, &["android.permission.DEV_PERM"]));
    assert!(w.granted("com.dbg", "android.permission.DEV_PERM"));
    w.rb.revoke_runtime_permission(sys(), "com.dbg", "android.permission.DEV_PERM", 0, None)
        .unwrap();
    assert!(!w.granted("com.dbg", "android.permission.DEV_PERM"));
}

#[test]
fn role_permission_only_manageable_by_system_or_permission_controller() {
    let mut w = world();
    w.rb.perms
        .set_known_packages(KnownPackage::PermissionController, &["com.permctl"]);
    w.install(
        app("com.permctl", APP2, 34, &[GRANT_RT, REVOKE_RT])
            .signed(PLATFORM_SIG)
            .system(),
    );
    w.install(app(
        "com.holder",
        APP1,
        34,
        &["android.permission.ROLE_PERM"],
    ));
    let installer = app("com.inst", APP3, 34, &[GRANT_RT, REVOKE_RT])
        .signed(PLATFORM_SIG)
        .system();
    w.install(installer);
    // a caller with GRANT_RUNTIME_PERMISSIONS that is neither system nor the permission controller
    let e =
        w.rb.grant_runtime_permission(
            caller_of(APP3),
            "com.holder",
            "android.permission.ROLE_PERM",
            0,
        )
        .unwrap_err();
    assert!(matches!(e, PermError::Security(m) if m.contains("managed by role")));
    w.rb.grant_runtime_permission(
        caller_of(APP2),
        "com.holder",
        "android.permission.ROLE_PERM",
        0,
    )
    .unwrap();
    assert!(w.granted("com.holder", "android.permission.ROLE_PERM"));
    assert!(w.flags(APP1, "android.permission.ROLE_PERM") & pf::RUNTIME_GRANTED != 0);
}

#[test]
fn appop_permissions_keep_role_and_user_set_across_evaluation() {
    let mut w = world();
    let sa = "android.permission.SYSTEM_ALERT_WINDOW";
    w.install(app("com.overlay", APP1, 34, &[sa]));
    assert!(
        !w.granted("com.overlay", sa),
        "signature|appop is not granted to a third party"
    );
    // the user toggles the app op in Settings: the permission flag records it, evaluation keeps it
    w.rb.update_permission_flags(
        sys(),
        "com.overlay",
        sa,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_GRANTED_BY_ROLE,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_GRANTED_BY_ROLE,
        false,
        0,
    )
    .unwrap();
    w.install(app("com.overlay", APP1, 34, &[sa]));
    let f = w.flags(APP1, sa);
    assert!(
        f & pf::USER_SET != 0 && f & pf::ROLE != 0,
        "kept: {}",
        pf::to_string(f)
    );
    // pre23: a legacy overlay app is granted
    w.install(app("com.oldoverlay", APP2, 22, &[sa]));
    assert!(w.granted("com.oldoverlay", sa));
}

#[test]
fn internal_permission_follows_protection_flags_only() {
    let mut w = world();
    w.install(
        app(
            "com.sys.priv",
            APP1,
            34,
            &["android.permission.INTERNAL_ONLY"],
        )
        .privileged(),
    );
    // internal|privileged: needs the allowlist entry as well; com.sys.priv has none for it
    assert!(!w.granted("com.sys.priv", "android.permission.INTERNAL_ONLY"));
    // same signature as the platform does NOT grant internal permissions
    let mut w2 = world_with(PermissionConfig {
        privapp_enforcement: PrivappEnforcement::Disable,
        ..Default::default()
    });
    w2.install(
        app("com.sig", APP1, 34, &["android.permission.INTERNAL_ONLY"]).signed(PLATFORM_SIG),
    );
    assert!(!w2.granted("com.sig", "android.permission.INTERNAL_ONLY"));
    w2.install(
        app(
            "com.sys.priv",
            APP2,
            34,
            &["android.permission.INTERNAL_ONLY"],
        )
        .privileged(),
    );
    assert!(w2.granted("com.sys.priv", "android.permission.INTERNAL_ONLY"));
}

// ---------------------------------------------------------------- registry rules

#[test]
fn permission_redefinition_by_another_package_is_ignored() {
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.P",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    w.install(
        PackageState::new("com.evil", APP3, 34)
            .signed("sig:evil")
            .declaring(vec![PermissionInfo::new(
                "com.b.P",
                "com.evil",
                PROTECTION_DANGEROUS,
            )]),
    );
    let p = w.rb.perms.get_permission("com.b.P").unwrap();
    assert_eq!(p.package_name(), "com.b");
    assert_eq!(p.protection(), PROTECTION_NORMAL);
}

#[test]
fn system_package_overrides_a_non_system_definition() {
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.shared.P",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    w.install(app("com.client", APP1, 34, &["com.shared.P"]));
    assert!(w.granted("com.client", "com.shared.P"));
    let sysdef = PackageState::new("com.sysdef", APP3, 34)
        .system()
        .signed("sig:s")
        .declaring(vec![PermissionInfo::new(
            "com.shared.P",
            "com.sysdef",
            PROTECTION_SIGNATURE,
        )]);
    w.install(sysdef);
    let p = w.rb.perms.get_permission("com.shared.P").unwrap();
    assert_eq!(p.package_name(), "com.sysdef");
    assert!(
        !w.granted("com.client", "com.shared.P"),
        "everyone's flags were reset and re-evaluated against the new definition"
    );
}

#[test]
fn system_definition_wins_over_a_later_non_system_one() {
    let mut w = world();
    w.install(
        PackageState::new("com.sysdef", APP3, 34)
            .system()
            .signed("sig:s")
            .declaring(vec![PermissionInfo::new(
                "com.shared.P",
                "com.sysdef",
                PROTECTION_SIGNATURE,
            )]),
    );
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.shared.P",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    assert_eq!(
        w.rb.perms
            .get_permission("com.shared.P")
            .unwrap()
            .package_name(),
        "com.sysdef"
    );
}

#[test]
fn permission_tree_ownership_blocks_other_packages() {
    let mut w = world();
    let mut b = PackageState::new("com.b", APP2, 34).signed("sig:b");
    b.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new("com.b.tree", "com.b", 0),
        is_tree: true,
    });
    w.install(b);
    // another package declaring inside the tree is ignored
    w.install(
        PackageState::new("com.evil", APP3, 34)
            .signed("sig:evil")
            .declaring(vec![PermissionInfo::new(
                "com.b.tree.X",
                "com.evil",
                PROTECTION_NORMAL,
            )]),
    );
    assert!(w.rb.perms.get_permission("com.b.tree.X").is_none());
    // but the owner may
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.tree.Y",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    assert!(w.rb.perms.get_permission("com.b.tree.Y").is_some());
}

#[test]
fn removed_permission_flags_are_trimmed_and_regranting_works() {
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![
                PermissionInfo::new("com.b.P", "com.b", PROTECTION_NORMAL),
                PermissionInfo::new("com.b.Q", "com.b", PROTECTION_NORMAL),
            ]),
    );
    w.install(app("com.a", APP1, 34, &["com.b.P", "com.b.Q"]));
    assert!(w.granted("com.a", "com.b.Q"));
    // update of com.b drops Q
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.P",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    assert!(w.rb.perms.get_permission("com.b.Q").is_none());
    assert!(!w.granted("com.a", "com.b.Q"));
    assert!(w.granted("com.a", "com.b.P"));
}

#[test]
fn protection_change_to_runtime_resets_grants() {
    let mut w = world();
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.P",
                "com.b",
                PROTECTION_NORMAL,
            )]),
    );
    w.install(app("com.a", APP1, 34, &["com.b.P"]));
    assert!(w.granted("com.a", "com.b.P"));
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![PermissionInfo::new(
                "com.b.P",
                "com.b",
                PROTECTION_DANGEROUS,
            )]),
    );
    assert!(
        !w.granted("com.a", "com.b.P"),
        "now a runtime permission the user has to grant"
    );
    assert_eq!(w.flags(APP1, "com.b.P") & pf::RUNTIME_GRANTED, 0);
}

#[test]
fn permission_group_change_revokes_runtime_grants() {
    let mut w = world();
    let mut p = PermissionInfo::new("com.b.R", "com.b", PROTECTION_DANGEROUS);
    p.group = Some("com.b.G1".into());
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![p.clone()]),
    );
    w.install(app("com.a", APP1, 34, &["com.b.R"]));
    w.grant("com.a", "com.b.R");
    assert!(w.granted("com.a", "com.b.R"));
    p.group = Some("com.b.G2".into());
    w.install(
        PackageState::new("com.b", APP2, 34)
            .signed("sig:b")
            .declaring(vec![p]),
    );
    assert!(!w.granted("com.a", "com.b.R"));
}

#[test]
fn adopt_permissions_from_a_gone_system_package() {
    let mut w = world();
    // the old system package declared the permission; it is now only a disabled system package
    let old = PackageState::new("com.old", APP2, 34)
        .system()
        .signed("sig:s")
        .declaring(vec![PermissionInfo::new(
            "com.old.P",
            "com.old",
            PROTECTION_NORMAL,
        )]);
    w.install(old.clone());
    w.rb.remove_package("com.old");
    w.rb.perms.set_disabled_system_package(old);
    // permission was trimmed with the package... unless the replacement adopts it first: re-add and adopt
    let mut w2 = world();
    let old = PackageState::new("com.old", APP2, 34)
        .system()
        .signed("sig:s")
        .declaring(vec![PermissionInfo::new(
            "com.old.P",
            "com.old",
            PROTECTION_NORMAL,
        )]);
    w2.install(old.clone());
    w2.rb.perms.set_disabled_system_package(old);
    // `com.old` is gone from the package list but kept as disabled system package -> its permission still maps
    let mut new = PackageState::new("com.new", APP3, 34)
        .system()
        .signed("sig:s")
        .declaring(vec![PermissionInfo::new(
            "com.old.P",
            "com.new",
            PROTECTION_NORMAL,
        )]);
    new.adopt_permissions = vec!["com.old".into()];
    // while com.old is still installed adoption is refused ("original package still exists")
    w2.install(new.clone());
    assert_eq!(
        w2.rb
            .perms
            .get_permission("com.old.P")
            .unwrap()
            .package_name(),
        "com.old"
    );
    w2.rb.remove_package("com.old");
    w2.install(new);
    assert_eq!(
        w2.rb
            .perms
            .get_permission("com.old.P")
            .unwrap()
            .package_name(),
        "com.new"
    );
}

#[test]
fn queries_groups_and_protection() {
    let w = world();
    let groups = w.rb.perms.get_all_permission_groups();
    assert!(
        groups
            .iter()
            .any(|g| g.name == "android.permission-group.CONTACTS")
    );
    assert!(
        w.rb.perms
            .get_permission_group_info("android.permission-group.NOPE")
            .is_none()
    );
    let q =
        w.rb.perms
            .query_permissions_by_group(Some("android.permission-group.CONTACTS"))
            .unwrap();
    let names: Vec<_> = q.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&CONTACTS) && names.contains(&WRITE_CONTACTS));
    assert!(
        w.rb.perms
            .query_permissions_by_group(Some("nope"))
            .is_none()
    );
    let none = w.rb.perms.query_permissions_by_group(None).unwrap();
    assert!(
        none.iter().any(|p| p.name == INTERNET),
        "ungrouped permissions"
    );
    assert!(
        w.rb.perms
            .get_all_permissions_with_protection(PROTECTION_DANGEROUS)
            .iter()
            .all(|p| p.is_runtime())
    );
    let appops =
        w.rb.perms
            .get_all_permissions_with_protection_flags(PROTECTION_FLAG_APPOP);
    assert!(
        appops
            .iter()
            .any(|p| p.name == "android.permission.SYSTEM_ALERT_WINDOW")
    );
    // old callers see only the base protection (pre-O)
    let c = caller_of(APP1);
    let mut w2 = world();
    w2.install(app("com.old", APP1, 21, &[]));
    let info = w2
        .rb
        .perms
        .get_permission_info("android.permission.INSTALL_PACKAGES", c, Some("com.old"))
        .unwrap();
    assert_eq!(
        info.protection_level,
        PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        "signature keeps its flags"
    );
    let info = w2
        .rb
        .perms
        .get_permission_info("android.permission.INTERNAL_ONLY", c, Some("com.old"))
        .unwrap();
    assert_eq!(
        info.protection_level, PROTECTION_INTERNAL,
        "other types are reduced to their base for pre-O callers"
    );
    let modern = w2
        .rb
        .perms
        .get_permission_info("android.permission.INTERNAL_ONLY", caller_of(APP2), None)
        .unwrap();
    assert_eq!(
        modern.protection_level,
        PROTECTION_INTERNAL | PROTECTION_FLAG_PRIVILEGED
    );
    let info = w2
        .rb
        .perms
        .get_permission_info(CAMERA, c, Some("com.old"))
        .unwrap();
    assert!(info.flags & FLAG_INSTALLED != 0);
    assert_eq!(
        w.rb.perms.get_installed_permissions("android").len() > 40,
        true
    );
}

#[test]
fn shared_uid_packages_share_one_permission_state() {
    let mut w = world();
    w.install(app("com.s1", APP1, 34, &[CONTACTS]));
    w.install(app("com.s2", APP1, 34, &[CAMERA]));
    // the uid holds the union of requested permissions
    w.grant("com.s1", CONTACTS);
    assert!(
        w.granted("com.s2", CONTACTS),
        "requested by s1 only, but the uid holds it"
    );
    assert!(!w.granted("com.s1", CAMERA));
    // removing s1 trims permissions only s1 requested
    w.rb.remove_package("com.s1");
    assert_eq!(w.flags(APP1, CONTACTS), 0);
    assert!(w.rb.perms.packages_for_app_id(APP1) == vec!["com.s2".to_string()]);
}

#[test]
fn shared_uid_uses_the_lowest_target_sdk() {
    let mut w = world();
    w.install(app("com.s1", APP1, 34, &[CONTACTS]));
    w.install(app("com.s2", APP1, 21, &[CONTACTS]));
    assert!(
        w.granted("com.s1", CONTACTS),
        "legacy sibling: LEGACY_GRANTED for the whole uid"
    );
    assert!(w.flags(APP1, CONTACTS) & pf::LEGACY_GRANTED != 0);
}

#[test]
fn removing_the_last_package_drops_the_uid_state() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, INTERNET]));
    w.grant("com.a", CONTACTS);
    w.rb.remove_package("com.a");
    assert!(w.rb.perms.dump_app(APP1, 0).is_empty());
    assert!(!w.granted_uid(APP1, INTERNET));
}

#[test]
fn multi_user_flags_are_independent_and_new_users_are_evaluated() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, INTERNET]));
    w.rb.add_user(10);
    assert!(
        w.rb.perms.check_permission("com.a", INTERNET, 10) == 0,
        "normal permissions apply to the new user"
    );
    assert!(w.rb.perms.check_permission("com.a", CONTACTS, 10) != 0);
    // a user-0 app holding GRANT_RUNTIME_PERMISSIONS but not INTERACT_ACROSS_USERS_FULL cannot reach user 10
    let installer = app("com.inst", APP2, 34, &[GRANT_RT])
        .signed(PLATFORM_SIG)
        .system();
    w.install(installer);
    let e =
        w.rb.grant_runtime_permission(caller_of(APP2), "com.a", CONTACTS, 10)
            .unwrap_err();
    assert!(matches!(e, PermError::Security(m) if m.contains("INTERACT_ACROSS_USERS_FULL")));
    // system uid (not our own pid) passes: root/system are granted everything
    let sys_other_pid = Caller::new(SYSTEM_UID, 77);
    w.rb.grant_runtime_permission(sys_other_pid, "com.a", CONTACTS, 10)
        .unwrap();
    assert!(w.rb.perms.check_permission("com.a", CONTACTS, 10) == 0);
    assert!(
        w.rb.perms.check_permission("com.a", CONTACTS, 0) != 0,
        "user 0 untouched"
    );
    // removing the user drops its state
    w.rb.remove_user(10);
    assert!(w.rb.perms.check_permission("com.a", INTERNET, 10) != 0);
}
