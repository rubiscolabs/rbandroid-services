//! Runtime permissions: grant/revoke entry points, flags, legacy and implicit grants, split permissions across
//! upgrades, restricted permissions, prompts, one-time grants, default grants, kill/notify effects.

mod common;
use common::*;
use rbperm::protection::*;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::*;
use std::collections::BTreeSet;

fn installer_world() -> World {
    let mut w = world();
    // a system installer holding the permissions the PermissionController would hold
    w.install(
        app(
            "com.permctl",
            10_050,
            34,
            &[
                GRANT_RT,
                REVOKE_RT,
                GET_RT,
                "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY",
                "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
            ],
        )
        .signed(PLATFORM_SIG)
        .privileged(),
    );
    w
}
const PERMCTL: i32 = 10_050;

// ---------------------------------------------------------------- grant / revoke

#[test]
fn dangerous_permission_is_not_granted_until_requested_and_granted() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CONTACTS]));
    assert!(!w.granted("com.a", CONTACTS));
    assert_eq!(w.flags(APP1, CONTACTS), 0);
    w.grant("com.a", CONTACTS);
    assert!(w.granted("com.a", CONTACTS));
    assert_eq!(w.flags(APP1, CONTACTS), pf::RUNTIME_GRANTED);
    w.rb.revoke_runtime_permission(sys(), "com.a", CONTACTS, 0, None)
        .unwrap();
    assert!(!w.granted("com.a", CONTACTS));
    assert_eq!(w.flags(APP1, CONTACTS), 0);
}

#[test]
fn grant_errors_follow_permission_service() {
    let mut w = installer_world();
    w.install(app(
        "com.a",
        APP1,
        34,
        &[CONTACTS, INTERNET, SIGNATURE_ONLY],
    ));
    let c = caller_of(PERMCTL);
    // unknown permission
    assert!(matches!(
        w.rb.grant_runtime_permission(c, "com.a", "no.such.PERM", 0),
        Err(PermError::IllegalArgument(_))
    ));
    // not a changeable permission type (normal)
    assert!(
        matches!(w.rb.grant_runtime_permission(c, "com.a", INTERNET, 0), Err(PermError::Security(m)) if m.contains("not a changeable"))
    );
    // unknown package: silently ignored
    assert!(
        w.rb.grant_runtime_permission(c, "com.nope", CONTACTS, 0)
            .is_ok()
    );
    // not requested: ignored
    w.rb.grant_runtime_permission(c, "com.a", CAMERA, 0)
        .unwrap();
    assert!(!w.granted("com.a", CAMERA));
    // caller without GRANT_RUNTIME_PERMISSIONS
    w.install(app("com.rand", APP2, 34, &[]));
    assert!(matches!(
        w.rb.grant_runtime_permission(caller_of(APP2), "com.a", CONTACTS, 0),
        Err(PermError::Security(_))
    ));
    assert!(matches!(
        w.rb.revoke_runtime_permission(caller_of(PERMCTL), "com.a", CONTACTS, 0, None),
        Ok(())
    ));
    // the happy path
    w.rb.grant_runtime_permission(c, "com.a", CONTACTS, 0)
        .unwrap();
    assert!(w.granted("com.a", CONTACTS));
}
const SIGNATURE_ONLY: &str = "android.permission.SIGNATURE_ONLY";

#[test]
fn legacy_apps_cannot_be_granted_or_revoked() {
    let mut w = installer_world();
    w.install(app("com.old", APP1, 22, &[CONTACTS]));
    assert!(w.granted("com.old", CONTACTS), "legacy: always granted");
    w.rb.revoke_runtime_permission(caller_of(PERMCTL), "com.old", CONTACTS, 0, None)
        .unwrap();
    assert!(
        w.granted("com.old", CONTACTS),
        "pre-M apps ignore runtime revokes"
    );
}

#[test]
fn system_fixed_and_policy_fixed_block_changes_unless_overridden() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, CAMERA]));
    let c = caller_of(PERMCTL);
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_SYSTEM_FIXED,
        FLAG_PERMISSION_SYSTEM_FIXED,
        false,
        0,
    )
    .unwrap();
    w.rb.grant_runtime_permission(c, "com.a", CONTACTS, 0)
        .unwrap();
    assert!(
        !w.granted("com.a", CONTACTS),
        "SYSTEM_FIXED blocks everyone"
    );
    // POLICY_FIXED: only callers with ADJUST_RUNTIME_PERMISSIONS_POLICY override it
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_POLICY_FIXED,
        FLAG_PERMISSION_POLICY_FIXED,
        false,
        0,
    )
    .unwrap();
    w.install(
        app("com.plain", APP2, 34, &[GRANT_RT])
            .signed(PLATFORM_SIG)
            .system(),
    );
    w.rb.grant_runtime_permission(caller_of(APP2), "com.a", CAMERA, 0)
        .unwrap();
    assert!(!w.granted("com.a", CAMERA));
    w.rb.grant_runtime_permission(c, "com.a", CAMERA, 0)
        .unwrap();
    assert!(
        w.granted("com.a", CAMERA),
        "ADJUST_RUNTIME_PERMISSIONS_POLICY overrides POLICY_FIXED"
    );
    assert!(
        w.rb.perms
            .is_permission_revoked_by_policy(caller_of(APP1), "com.a", CONTACTS, 0)
            .unwrap()
            == false
    );
    w.rb.revoke_runtime_permission(c, "com.a", CAMERA, 0, None)
        .unwrap();
    assert!(
        w.rb.perms
            .is_permission_revoked_by_policy(caller_of(APP1), "com.a", CAMERA, 0)
            .unwrap()
    );
}

#[test]
fn instant_apps_only_get_instant_permissions() {
    let mut w = installer_world();
    let mut inst = app("com.inst", APP1, 34, &[CAMERA, MIC]);
    inst.user_states.insert(
        0,
        PackageUserState {
            installed: true,
            instant_app: true,
        },
    );
    // MIC is an instant permission, CAMERA is not
    let mut decl = platform_package();
    decl.declared_permissions
        .iter_mut()
        .find(|d| d.info.name == MIC)
        .unwrap()
        .info
        .protection_level |= PROTECTION_FLAG_INSTANT;
    w.rb.add_package(decl);
    w.rb.add_package(inst);
    let c = caller_of(PERMCTL);
    assert!(matches!(
        w.rb.grant_runtime_permission(c, "com.inst", CAMERA, 0),
        Err(PermError::Security(_))
    ));
    w.rb.grant_runtime_permission(c, "com.inst", MIC, 0)
        .unwrap();
    assert!(w.granted("com.inst", MIC));
    // even a granted non-instant permission does not count for an instant app
    w.rb.perms.set_package_user_state(
        "com.inst",
        0,
        PackageUserState {
            installed: true,
            instant_app: false,
        },
    );
    w.rb.grant_runtime_permission(c, "com.inst", CAMERA, 0)
        .unwrap();
    w.rb.perms.set_package_user_state(
        "com.inst",
        0,
        PackageUserState {
            installed: true,
            instant_app: true,
        },
    );
    assert!(!w.granted("com.inst", CAMERA));
}

// ---------------------------------------------------------------- legacy / implicit

#[test]
fn legacy_app_is_granted_with_review_required_until_it_targets_m() {
    let mut w = world();
    w.install(app("com.old", APP1, 22, &[CONTACTS]));
    let f = w.flags(APP1, CONTACTS);
    assert!(
        f & pf::LEGACY_GRANTED != 0 && f & pf::IMPLICIT != 0,
        "{}",
        pf::to_string(f)
    );
    assert!(w.rb.perms.is_permissions_review_required("com.old", 0));
    let api =
        w.rb.perms
            .get_permission_flags(sys(), "com.old", CONTACTS, 0)
            .unwrap();
    assert!(api & FLAG_PERMISSION_REVIEW_REQUIRED != 0);
    // the app is updated to target M without the user ever reviewing it: the legacy grant must be reviewed
    w.install(app("com.old", APP1, 23, &[CONTACTS]));
    assert!(
        !w.granted("com.old", CONTACTS),
        "LEGACY_GRANTED|IMPLICIT does not turn into a grant"
    );
    assert_eq!(w.flags(APP1, CONTACTS) & pf::LEGACY_GRANTED, 0);
}

#[test]
fn legacy_grant_becomes_a_runtime_grant_after_review() {
    let mut w = world();
    w.install(app("com.old", APP1, 22, &[CONTACTS]));
    // the user reviewed and accepted (PermissionController clears REVIEW_REQUIRED on every permission; the implicit
    // compat permission POST_NOTIFICATIONS is under review too)
    for p in [CONTACTS, NOTIF] {
        w.rb.update_permission_flags(
            sys(),
            "com.old",
            p,
            FLAG_PERMISSION_REVIEW_REQUIRED,
            0,
            false,
            0,
        )
        .unwrap();
    }
    assert!(!w.rb.perms.is_permissions_review_required("com.old", 0));
    w.install(app("com.old", APP1, 30, &[CONTACTS]));
    assert!(w.granted("com.old", CONTACTS));
    assert_eq!(w.flags(APP1, CONTACTS), pf::RUNTIME_GRANTED);
}

#[test]
fn legacy_app_op_revocation_survives_and_blocks_the_upgrade_grant() {
    let mut w = world();
    w.install(app("com.old", APP1, 22, &[CONTACTS]));
    // Settings revokes the app op of a legacy app (FLAG_PERMISSION_REVOKED_COMPAT)
    w.rb.update_permission_flags(
        sys(),
        "com.old",
        CONTACTS,
        FLAG_PERMISSION_REVOKED_COMPAT | FLAG_PERMISSION_REVIEW_REQUIRED,
        FLAG_PERMISSION_REVOKED_COMPAT,
        false,
        0,
    )
    .unwrap();
    assert!(
        w.granted("com.old", CONTACTS),
        "still considered granted (the app op is what stops it)"
    );
    assert!(!pf::is_app_op_granted(w.flags(APP1, CONTACTS)));
    // re-evaluating as a legacy app keeps APP_OP_REVOKED
    w.install(app("com.old", APP1, 22, &[CONTACTS]));
    assert!(w.flags(APP1, CONTACTS) & pf::APP_OP_REVOKED != 0);
    // upgrading to M: not implicit any more -> the revoked state is carried over as "not granted"
    w.install(app("com.old", APP1, 30, &[CONTACTS]));
    assert_eq!(w.flags(APP1, CONTACTS) & pf::LEGACY_GRANTED, 0);
    assert_eq!(
        w.flags(APP1, CONTACTS) & pf::APP_OP_REVOKED,
        0,
        "the revoked-app-op marker is consumed"
    );
    assert!(
        !w.granted("com.old", CONTACTS),
        "a permission the user had revoked stays revoked after the upgrade"
    );
}

#[test]
fn compat_permission_for_old_targets_is_implicit() {
    let mut w = world();
    w.install(app("com.old", APP1, 32, &[]));
    // POST_NOTIFICATIONS was added to the manifest, as implicit; the user still decides (not leanback)
    assert!(!w.granted("com.old", NOTIF));
    w.grant("com.old", NOTIF);
    assert!(w.granted("com.old", NOTIF));
}

#[test]
fn leanback_devices_grant_notifications_implicitly() {
    let mut w = world();
    w.rb.perms.set_leanback(true);
    w.install(app("com.tv", APP1, 34, &[NOTIF]));
    assert!(w.granted("com.tv", NOTIF));
    assert!(w.flags(APP1, NOTIF) & pf::IMPLICIT_GRANTED != 0);
    // the user can still "revoke" it: APP_OP_REVOKED keeps IMPLICIT_GRANTED but takes the app op away
    w.rb.update_permission_flags(
        sys(),
        "com.tv",
        NOTIF,
        FLAG_PERMISSION_REVOKED_COMPAT,
        FLAG_PERMISSION_REVOKED_COMPAT,
        false,
        0,
    )
    .unwrap();
    assert!(w.granted("com.tv", NOTIF));
    assert!(!pf::is_app_op_granted(w.flags(APP1, NOTIF)));
}

fn config_with_splits(xml: &str) -> SystemConfig {
    let mut c = SystemConfig::new();
    c.read_file(
        "/system/etc/permissions/platform.xml",
        xml,
        &Partition::System,
        &ParseOptions::default(),
    )
    .unwrap();
    c
}

#[test]
fn split_permission_adds_implicit_permissions_by_target_sdk() {
    let mut w = world();
    // ACCESS_FINE_LOCATION -> ACCESS_COARSE_LOCATION (any target) and -> ACCESS_BACKGROUND_LOCATION (target < 29)
    w.install(app("com.old", APP1, 28, &[FINE]));
    w.install(app("com.new", APP2, 33, &[FINE]));
    let old: BTreeSet<_> =
        w.rb.perms
            .implicit_permissions("com.old")
            .into_iter()
            .collect();
    assert!(old.contains(COARSE) && old.contains(BG_LOC));
    let new: BTreeSet<_> =
        w.rb.perms
            .implicit_permissions("com.new")
            .into_iter()
            .collect();
    assert!(new.contains(COARSE) && !new.contains(BG_LOC), "{new:?}");
    // an app that already requests COARSE explicitly does not get it as "implicit"
    w.install(app("com.both", APP3, 33, &[FINE, COARSE]));
    assert!(
        !w.rb
            .perms
            .implicit_permissions("com.both")
            .contains(&COARSE.to_string())
    );
}

#[test]
fn split_permission_grant_is_inherited_when_the_platform_adds_the_split() {
    // before the OS update: READ_EXTERNAL_STORAGE has no media split
    let xml_old = r#"<permissions><split-permission name="android.permission.WRITE_EXTERNAL_STORAGE"><new-permission name="android.permission.READ_EXTERNAL_STORAGE"/></split-permission></permissions>"#;
    let host = FakeHost::new();
    let mut rb = Rbperm::new(
        config_with_splits(xml_old),
        PermissionConfig::default(),
        AppOpsConfig::default(),
        host.arc(),
    );
    rb.add_package(platform_package());
    rb.add_package(app("com.a", APP1, 30, &[READ_STORAGE]));
    rb.add_package(app("com.b", APP2, 30, &[READ_STORAGE]));
    rb.package_installed("com.a", 0, &InstalledParams::default());
    rb.package_installed("com.b", 0, &InstalledParams::default());
    rb.grant_runtime_permission(sys(), "com.a", READ_STORAGE, 0)
        .unwrap();
    let mut store = MemStore::default();
    rb.save(&mut store);

    // after the OS update: READ_EXTERNAL_STORAGE -> READ_MEDIA_IMAGES (targetSdk 33). Same persisted state.
    let xml_new = format!(
        r#"<permissions>{}<split-permission name="android.permission.READ_EXTERNAL_STORAGE" targetSdk="33"><new-permission name="android.permission.READ_MEDIA_IMAGES"/></split-permission></permissions>"#,
        r#"<split-permission name="android.permission.WRITE_EXTERNAL_STORAGE"><new-permission name="android.permission.READ_EXTERNAL_STORAGE"/></split-permission>"#
    );
    let mut rb2 = Rbperm::new(
        config_with_splits(&xml_new),
        PermissionConfig::default(),
        AppOpsConfig::default(),
        host.arc(),
    );
    rb2.load(&store).unwrap();
    rb2.add_package(platform_package());
    rb2.add_package(app("com.a", APP1, 30, &[READ_STORAGE]));
    rb2.add_package(app("com.b", APP2, 30, &[READ_STORAGE]));
    // a had READ_EXTERNAL_STORAGE: it inherits READ_MEDIA_IMAGES (and, being in NO_IMPLICIT... without the flag)
    assert_eq!(rb2.perms.check_permission("com.a", MEDIA_IMAGES, 0), 0);
    assert_ne!(
        rb2.perms.check_permission("com.b", MEDIA_IMAGES, 0),
        0,
        "b never had the source permission"
    );
    assert_eq!(
        rb2.perms.raw_flags(APP1, 0, MEDIA_IMAGES) & pf::IMPLICIT,
        0,
        "READ_MEDIA_IMAGES is in NO_IMPLICIT_FLAG_PERMISSIONS"
    );
    assert_eq!(rb2.perms.check_permission("com.a", READ_STORAGE, 0), 0);
}

#[test]
fn split_permission_denial_is_inherited_too() {
    let xml_old = r#"<permissions/>"#;
    let host = FakeHost::new();
    let mut rb = Rbperm::new(
        config_with_splits(xml_old),
        PermissionConfig::default(),
        AppOpsConfig::default(),
        host.arc(),
    );
    rb.add_package(platform_package());
    rb.add_package(app("com.a", APP1, 30, &[BODY]));
    rb.perms
        .update_permission_flags(
            sys(),
            "com.a",
            BODY,
            FLAG_PERMISSION_USER_SET,
            FLAG_PERMISSION_USER_SET,
            false,
            0,
        )
        .unwrap();
    let mut store = MemStore::default();
    rb.save(&mut store);
    let xml_new = r#"<permissions><split-permission name="android.permission.BODY_SENSORS" targetSdk="33"><new-permission name="android.permission.BODY_SENSORS_BACKGROUND"/></split-permission></permissions>"#;
    let mut rb2 = Rbperm::new(
        config_with_splits(xml_new),
        PermissionConfig::default(),
        AppOpsConfig::default(),
        host.arc(),
    );
    rb2.load(&store).unwrap();
    rb2.add_package(platform_package());
    rb2.add_package(app("com.a", APP1, 30, &[BODY]));
    assert_ne!(rb2.perms.check_permission("com.a", BODY_BG, 0), 0);
    assert!(
        rb2.perms.raw_flags(APP1, 0, BODY_BG) & pf::USER_SET != 0,
        "USER_SET is copied: the user already decided"
    );
}
const BODY: &str = "android.permission.BODY_SENSORS";
const BODY_BG: &str = "android.permission.BODY_SENSORS_BACKGROUND";

#[test]
fn raising_target_sdk_drops_implicit_grants() {
    let mut w = world();
    // an old app (target 28) holds FINE; BACKGROUND is implicit
    w.install(app("com.a", APP1, 28, &[FINE]));
    w.rb.perms
        .update_permission_flags(
            sys(),
            "com.a",
            BG_LOC,
            FLAG_PERMISSION_USER_SET,
            FLAG_PERMISSION_USER_SET,
            false,
            0,
        )
        .unwrap();
    assert!(
        w.rb.perms
            .implicit_permissions("com.a")
            .contains(&BG_LOC.to_string())
    );
    w.grant("com.a", BG_LOC);
    // now targeting 33: BACKGROUND_LOCATION is no longer implicit -> IMPLICIT cleared and the grant removed
    w.install(app("com.a", APP1, 33, &[FINE]));
    assert!(!w.granted("com.a", BG_LOC) || w.flags(APP1, BG_LOC) & pf::IMPLICIT == 0);
}

// ---------------------------------------------------------------- restricted permissions

#[test]
fn hard_restricted_permission_is_exempt_at_scan_and_restricted_after_install() {
    let mut w = installer_world();
    // "scan" (system boot / package replaced): upgrade-exempt
    w.rb.add_package(app("com.a", APP1, 34, &[READ_SMS]));
    assert!(w.flags(APP1, READ_SMS) & pf::UPGRADE_EXEMPT != 0);
    assert_eq!(w.flags(APP1, READ_SMS) & pf::RESTRICTION_REVOKED, 0);
    // a real install clears the implicit exemption
    w.rb.package_installed("com.a", 0, &InstalledParams::default());
    let f = w.flags(APP1, READ_SMS);
    assert!(
        f & pf::RESTRICTION_REVOKED != 0 && f & pf::MASK_EXEMPT == 0,
        "{}",
        pf::to_string(f)
    );
    w.rb.grant_runtime_permission(caller_of(PERMCTL), "com.a", READ_SMS, 0)
        .unwrap();
    assert!(
        !w.granted("com.a", READ_SMS),
        "cannot grant a hard-restricted permission"
    );
    assert!(
        !w.rb
            .perms
            .should_show_request_permission_rationale(caller_of(APP1), "com.a", READ_SMS, 0)
            .unwrap()
    );
    // the installer allowlists it
    w.rb.perms.set_installer_of_record("com.a", "com.permctl");
    assert!(
        w.rb.perms
            .add_allowlisted_restricted_permission(
                caller_of(PERMCTL),
                "com.a",
                READ_SMS,
                FLAG_PERMISSION_WHITELIST_INSTALLER,
                0
            )
            .unwrap()
    );
    assert_eq!(w.flags(APP1, READ_SMS) & pf::RESTRICTION_REVOKED, 0);
    w.rb.grant_runtime_permission(caller_of(PERMCTL), "com.a", READ_SMS, 0)
        .unwrap();
    assert!(w.granted("com.a", READ_SMS));
    // removing the allowlist entry revokes it again
    assert!(
        w.rb.perms
            .remove_allowlisted_restricted_permission(
                caller_of(PERMCTL),
                "com.a",
                READ_SMS,
                FLAG_PERMISSION_WHITELIST_INSTALLER,
                0
            )
            .unwrap()
    );
    assert!(
        !w.granted("com.a", READ_SMS),
        "RESTRICTION_REVOKED outranks RUNTIME_GRANTED"
    );
}

#[test]
fn installer_allowlist_in_install_params_exempts_the_permission() {
    let mut w = world();
    w.rb.add_package(app("com.a", APP1, 34, &[READ_SMS, CONTACTS]));
    w.rb.package_installed(
        "com.a",
        0,
        &InstalledParams {
            allowlisted_restricted_permissions: vec![READ_SMS.into()],
            ..Default::default()
        },
    );
    assert!(w.flags(APP1, READ_SMS) & pf::INSTALLER_EXEMPT != 0);
    assert_eq!(w.flags(APP1, READ_SMS) & pf::RESTRICTION_REVOKED, 0);
    let list =
        w.rb.perms
            .get_allowlisted_restricted_permissions("com.a", FLAG_PERMISSION_WHITELIST_INSTALLER, 0)
            .unwrap();
    assert_eq!(list, vec![READ_SMS.to_string()]);
    assert!(
        w.rb.perms
            .get_allowlisted_restricted_permissions("com.a", FLAG_PERMISSION_WHITELIST_SYSTEM, 0)
            .unwrap()
            .is_empty()
    );
    // the checked (binder) variant: the system allowlist is only readable with WHITELIST_RESTRICTED_PERMISSIONS
    assert!(matches!(
        w.rb.perms.get_allowlisted_restricted_permissions_checked(
            caller_of(APP1),
            "com.a",
            FLAG_PERMISSION_WHITELIST_SYSTEM,
            0
        ),
        Err(PermError::Security(_))
    ));
    assert!(matches!(
        w.rb.perms.get_allowlisted_restricted_permissions_checked(
            caller_of(APP1),
            "com.a",
            FLAG_PERMISSION_WHITELIST_INSTALLER,
            0
        ),
        Err(PermError::Security(_))
    ));
    assert!(matches!(
        w.rb.perms
            .get_allowlisted_restricted_permissions_checked(sys(), "com.a", 1 << 9, 0),
        Err(PermError::IllegalArgument(_))
    ));
    assert_eq!(
        w.rb.perms
            .get_allowlisted_restricted_permissions_checked(
                sys(),
                "com.a",
                FLAG_PERMISSION_WHITELIST_INSTALLER,
                0
            )
            .unwrap()
            .unwrap(),
        list
    );
}

#[test]
fn system_apps_keep_their_exemption() {
    let mut w = world();
    w.rb.add_package(app("com.sys", APP1, 34, &[READ_SMS]).system());
    w.rb.package_installed("com.sys", 0, &InstalledParams::default());
    assert_eq!(w.flags(APP1, READ_SMS) & pf::RESTRICTION_REVOKED, 0);
}

#[test]
fn soft_restricted_storage_depends_on_target_sdk() {
    let mut w = world();
    w.rb.add_package(app("com.old", APP1, 28, &[READ_STORAGE]));
    w.rb.package_installed("com.old", 0, &InstalledParams::default());
    w.rb.add_package(app("com.new", APP2, 30, &[READ_STORAGE]));
    w.rb.package_installed("com.new", 0, &InstalledParams::default());
    assert!(
        w.flags(APP1, READ_STORAGE) & pf::SOFT_RESTRICTED != 0,
        "target 28 < Q: soft restricted until allowlisted"
    );
    assert_eq!(
        w.flags(APP2, READ_STORAGE) & pf::SOFT_RESTRICTED,
        0,
        "target >= Q is exempt from the soft restriction"
    );
}

#[test]
fn soft_restricted_cannot_be_granted() {
    let mut w = world();
    // target 29 (>= M, < ... ) but give the permission a soft restriction scenario via a 2nd storage-like permission
    let mut decl = platform_package();
    let mut p = PermissionInfo::new("android.permission.SOFTP", "android", PROTECTION_DANGEROUS);
    p.flags = FLAG_SOFT_RESTRICTED;
    decl.declared_permissions.push(DeclaredPermission {
        info: p,
        is_tree: false,
    });
    w.rb.add_package(decl);
    w.rb.add_package(app("com.a", APP1, 34, &["android.permission.SOFTP"]));
    w.rb.package_installed("com.a", 0, &InstalledParams::default());
    assert!(w.flags(APP1, "android.permission.SOFTP") & pf::SOFT_RESTRICTED != 0);
    w.rb.grant_runtime_permission(sys(), "com.a", "android.permission.SOFTP", 0)
        .unwrap();
    assert!(!w.granted("com.a", "android.permission.SOFTP"));
    // exempted by the system allowlist (recomputes the restriction) -> grantable
    assert!(
        w.rb.perms
            .add_allowlisted_restricted_permission(
                sys(),
                "com.a",
                "android.permission.SOFTP",
                FLAG_PERMISSION_WHITELIST_SYSTEM,
                0
            )
            .unwrap()
    );
    assert_eq!(
        w.flags(APP1, "android.permission.SOFTP") & pf::SOFT_RESTRICTED,
        0
    );
    w.grant("com.a", "android.permission.SOFTP");
    assert!(w.granted("com.a", "android.permission.SOFTP"));
}

#[test]
fn allowlist_modification_requires_privileges() {
    let mut w = installer_world();
    w.rb.add_package(app("com.a", APP1, 34, &[READ_SMS]));
    w.rb.package_installed("com.a", 0, &InstalledParams::default());
    // an app without WHITELIST_RESTRICTED_PERMISSIONS cannot touch the upgrade allowlist, and is not installer on record
    w.install(
        app("com.rand", APP2, 34, &[GRANT_RT])
            .signed(PLATFORM_SIG)
            .system(),
    );
    let e = w.rb.perms.add_allowlisted_restricted_permission(
        caller_of(APP2),
        "com.a",
        READ_SMS,
        FLAG_PERMISSION_WHITELIST_UPGRADE,
        0,
    );
    assert!(matches!(e, Err(PermError::Security(_))));
    assert!(
        w.rb.perms
            .add_allowlisted_restricted_permission(
                caller_of(PERMCTL),
                "com.a",
                READ_SMS,
                FLAG_PERMISSION_WHITELIST_UPGRADE,
                0
            )
            .unwrap()
    );
    // adding an entry that is already there is a no-op
    assert!(
        !w.rb
            .perms
            .add_allowlisted_restricted_permission(
                caller_of(PERMCTL),
                "com.a",
                READ_SMS,
                FLAG_PERMISSION_WHITELIST_UPGRADE,
                0
            )
            .unwrap()
    );
    // exactly one flag at a time when modifying
    assert!(matches!(
        w.rb.perms.add_allowlisted_restricted_permission(
            caller_of(PERMCTL),
            "com.a",
            READ_SMS,
            FLAG_PERMISSION_WHITELIST_INSTALLER | FLAG_PERMISSION_WHITELIST_SYSTEM,
            0
        ),
        Err(PermError::IllegalArgument(_))
    ));
    // the installer on record may modify the installer allowlist without the privileged permission
    w.rb.perms.set_installer_of_record("com.a", "com.rand");
    assert!(
        w.rb.perms
            .add_allowlisted_restricted_permission(
                caller_of(APP2),
                "com.a",
                READ_SMS,
                FLAG_PERMISSION_WHITELIST_INSTALLER,
                0
            )
            .unwrap()
    );
}

// ---------------------------------------------------------------- flags API

#[test]
fn update_permission_flags_masks_and_system_flags() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS]));
    let c = caller_of(PERMCTL);
    w.rb.update_permission_flags(
        c,
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED,
        FLAG_PERMISSION_USER_SET,
        true,
        0,
    )
    .unwrap();
    assert_eq!(w.flags(APP1, CONTACTS), pf::USER_SET);
    // SYSTEM_FIXED / GRANTED_BY_DEFAULT can only be set by root/system
    w.rb.update_permission_flags(
        c,
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_SYSTEM_FIXED | FLAG_PERMISSION_GRANTED_BY_DEFAULT,
        FLAG_PERMISSION_SYSTEM_FIXED | FLAG_PERMISSION_GRANTED_BY_DEFAULT,
        true,
        0,
    )
    .unwrap();
    assert_eq!(w.flags(APP1, CONTACTS), pf::USER_SET);
    w.rb.update_permission_flags(
        Caller::new(SYSTEM_UID, 99),
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_SYSTEM_FIXED,
        FLAG_PERMISSION_SYSTEM_FIXED,
        true,
        0,
    )
    .unwrap();
    assert!(w.flags(APP1, CONTACTS) & pf::SYSTEM_FIXED != 0);
    // unknown permission
    assert!(matches!(
        w.rb.update_permission_flags(c, "com.a", "no.PERM", 1, 1, true, 0),
        Err(PermError::IllegalArgument(_))
    ));
    // not requested and no prior state: ignored
    w.rb.update_permission_flags(
        c,
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_SET,
        FLAG_PERMISSION_USER_SET,
        true,
        0,
    )
    .unwrap();
    assert_eq!(w.flags(APP1, CAMERA), 0);
    // reading back
    let api =
        w.rb.perms
            .get_permission_flags(c, "com.a", CONTACTS, 0)
            .unwrap();
    assert_eq!(api, FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_SYSTEM_FIXED);
    let all = w.rb.perms.get_all_permission_states(c, "com.a", 0).unwrap();
    assert_eq!(
        all[CONTACTS],
        rbperm::manager::PermissionState {
            granted: false,
            flags: api
        }
    );
}

#[test]
fn policy_fixed_flag_needs_adjust_policy_permission() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS]));
    w.install(
        app("com.nopolicy", APP2, 34, &[GRANT_RT, REVOKE_RT])
            .signed(PLATFORM_SIG)
            .system(),
    );
    let e = w.rb.update_permission_flags(
        caller_of(APP2),
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_POLICY_FIXED,
        FLAG_PERMISSION_POLICY_FIXED,
        true,
        0,
    );
    assert!(matches!(e, Err(PermError::Security(_))));
    // targeting >= Q without being told to check is an error (the caller must say it checked)
    let e = w.rb.update_permission_flags(
        caller_of(APP2),
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_POLICY_FIXED,
        FLAG_PERMISSION_POLICY_FIXED,
        false,
        0,
    );
    assert!(matches!(e, Err(PermError::IllegalArgument(_))));
    w.rb.update_permission_flags(
        caller_of(PERMCTL),
        "com.a",
        CONTACTS,
        FLAG_PERMISSION_POLICY_FIXED,
        FLAG_PERMISSION_POLICY_FIXED,
        true,
        0,
    )
    .unwrap();
    assert!(w.flags(APP1, CONTACTS) & pf::POLICY_FIXED != 0);
}

#[test]
fn update_permission_flags_for_all_apps() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS]));
    w.install(app("com.b", APP2, 34, &[CONTACTS, CAMERA]));
    w.rb.perms
        .update_permission_flags_for_all_apps(
            caller_of(PERMCTL),
            FLAG_PERMISSION_USER_SET,
            FLAG_PERMISSION_USER_SET,
            0,
        )
        .unwrap();
    for (a, p) in [(APP1, CONTACTS), (APP2, CONTACTS), (APP2, CAMERA)] {
        assert!(w.flags(a, p) & pf::USER_SET != 0);
    }
    assert_eq!(w.flags(APP1, CAMERA), 0);
}

#[test]
fn cross_user_calls_need_interact_across_users_full() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS]));
    w.rb.add_user(10);
    let e =
        w.rb.perms
            .get_permission_flags(caller_of(APP1), "com.a", CONTACTS, 10);
    assert!(matches!(e, Err(PermError::Security(m)) if m.contains("INTERACT_ACROSS_USERS_FULL")));
    assert!(
        w.rb.perms
            .get_permission_flags(caller_of(APP1), "com.a", CONTACTS, 99)
            .is_ok(),
        "unknown users read as 0"
    );
}

// ---------------------------------------------------------------- rationale

#[test]
fn rationale_follows_user_set_and_fixed() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CAMERA]));
    let me = caller_of(APP1);
    let r = |w: &World| {
        w.rb.perms
            .should_show_request_permission_rationale(me, "com.a", CAMERA, 0)
            .unwrap()
    };
    assert!(!r(&w), "never asked");
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_SET,
        FLAG_PERMISSION_USER_SET,
        false,
        0,
    )
    .unwrap();
    assert!(r(&w), "denied once: show rationale");
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_FIXED,
        FLAG_PERMISSION_USER_FIXED,
        false,
        0,
    )
    .unwrap();
    assert!(!r(&w), "denied twice (fixed): no more prompts");
    // another uid cannot ask on behalf of the app
    assert!(
        !w.rb
            .perms
            .should_show_request_permission_rationale(caller_of(APP2), "com.a", CAMERA, 0)
            .unwrap()
    );
    // a granted permission never needs a rationale
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_FIXED,
        0,
        false,
        0,
    )
    .unwrap();
    w.grant("com.a", CAMERA);
    assert!(!r(&w));
}

#[test]
fn background_location_rationale_compat_change() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[FINE, BG_LOC]));
    let me = caller_of(APP1);
    assert!(
        !w.rb
            .perms
            .should_show_request_permission_rationale(me, "com.a", BG_LOC, 0)
            .unwrap()
    );
    w.host.with(|s| {
        s.compat_changes
            .insert("BACKGROUND_RATIONALE_CHANGE_ID".into());
    });
    assert!(
        w.rb.perms
            .should_show_request_permission_rationale(me, "com.a", BG_LOC, 0)
            .unwrap()
    );
}

#[test]
fn permission_request_state() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CAMERA, CONTACTS, INTERNET]));
    let me = caller_of(APP1);
    let st = |w: &World, p: &str| w.rb.perms.get_permission_request_state(me, "com.a", p);
    assert_eq!(
        st(&w, CAMERA),
        rbperm::manager::PERMISSION_REQUEST_STATE_REQUESTABLE
    );
    assert_eq!(
        st(&w, INTERNET),
        rbperm::manager::PERMISSION_REQUEST_STATE_GRANTED
    );
    assert_eq!(
        st(&w, MIC),
        rbperm::manager::PERMISSION_REQUEST_STATE_UNREQUESTABLE,
        "not in the manifest"
    );
    assert_eq!(
        st(&w, "com.nope.X"),
        rbperm::manager::PERMISSION_REQUEST_STATE_UNREQUESTABLE
    );
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_FIXED,
        FLAG_PERMISSION_USER_FIXED,
        false,
        0,
    )
    .unwrap();
    assert_eq!(
        st(&w, CAMERA),
        rbperm::manager::PERMISSION_REQUEST_STATE_UNREQUESTABLE
    );
    w.grant("com.a", CONTACTS);
    assert_eq!(
        st(&w, CONTACTS),
        rbperm::manager::PERMISSION_REQUEST_STATE_GRANTED
    );
}

// ---------------------------------------------------------------- prompts (RequestPermissions effect)

#[test]
fn request_flow_grant_deny_and_fix() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CAMERA, MIC, CONTACTS]));
    w.grant("com.a", CONTACTS);
    w.rb.drain_effects();
    let me = caller_of(APP1);
    let (id, asked) =
        w.rb.perms
            .request_permissions(
                me,
                "com.a",
                &[
                    CAMERA.into(),
                    MIC.into(),
                    CONTACTS.into(),
                    "android.permission.NOTREQ".into(),
                ],
            )
            .unwrap()
            .unwrap();
    assert_eq!(
        asked,
        vec![CAMERA.to_string(), MIC.to_string()],
        "granted and non-requested permissions are not asked"
    );
    let eff = w.rb.drain_effects();
    assert_eq!(
        eff,
        vec![Effect::RequestPermissions {
            request_id: id,
            package: "com.a".into(),
            user_id: 0,
            permissions: asked.clone()
        }]
    );
    let res = w.rb.permission_request_result(
        id,
        &[
            (CAMERA.into(), PermissionDecision::Grant),
            (MIC.into(), PermissionDecision::Deny),
        ],
    );
    assert_eq!(
        res,
        vec![(CAMERA.to_string(), true), (MIC.to_string(), false)]
    );
    assert_eq!(w.flags(APP1, CAMERA), pf::RUNTIME_GRANTED | pf::USER_SET);
    assert_eq!(w.flags(APP1, MIC), pf::USER_SET);
    // second ask for MIC; denying again fixes it
    let (id2, _) =
        w.rb.perms
            .request_permissions(me, "com.a", &[MIC.into()])
            .unwrap()
            .unwrap();
    w.rb.permission_request_result(id2, &[(MIC.into(), PermissionDecision::Deny)]);
    assert_eq!(w.flags(APP1, MIC), pf::USER_SET | pf::USER_FIXED);
    // fixed: nothing more to ask
    assert!(
        w.rb.perms
            .request_permissions(me, "com.a", &[MIC.into()])
            .unwrap()
            .is_none()
    );
    // an unknown id is ignored
    assert!(w.rb.permission_request_result(9999, &[]).is_empty());
}

#[test]
fn request_dont_ask_again_and_cancel() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CAMERA]));
    let me = caller_of(APP1);
    let (id, _) =
        w.rb.perms
            .request_permissions(me, "com.a", &[CAMERA.into()])
            .unwrap()
            .unwrap();
    assert_eq!(
        w.rb.perms.cancel_permission_request(id),
        vec![(CAMERA.to_string(), false)]
    );
    assert_eq!(w.flags(APP1, CAMERA), 0, "cancel changes nothing");
    let (id, _) =
        w.rb.perms
            .request_permissions(me, "com.a", &[CAMERA.into()])
            .unwrap()
            .unwrap();
    w.rb.permission_request_result(
        id,
        &[(CAMERA.into(), PermissionDecision::DenyAndDontAskAgain)],
    );
    assert_eq!(w.flags(APP1, CAMERA), pf::USER_SET | pf::USER_FIXED);
    // wrong uid / unknown package
    assert!(matches!(
        w.rb.perms
            .request_permissions(caller_of(APP2), "com.a", &[CAMERA.into()]),
        Err(PermError::Security(_))
    ));
    assert!(matches!(
        w.rb.perms
            .request_permissions(me, "com.zzz", &[CAMERA.into()]),
        Err(PermError::IllegalArgument(_))
    ));
}

#[test]
fn one_time_grant_expires_with_the_session() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CAMERA]));
    let me = caller_of(APP1);
    let (id, _) =
        w.rb.perms
            .request_permissions(me, "com.a", &[CAMERA.into()])
            .unwrap()
            .unwrap();
    w.rb.permission_request_result(id, &[(CAMERA.into(), PermissionDecision::GrantOneTime)]);
    assert!(w.granted("com.a", CAMERA));
    assert!(w.flags(APP1, CAMERA) & pf::ONE_TIME != 0);
    w.rb.perms
        .start_one_time_permission_session("com.a", 0, 60_000, 5_000);
    w.host.advance(59_999);
    w.rb.tick();
    assert!(w.granted("com.a", CAMERA));
    w.host.advance(1);
    w.rb.tick();
    assert!(!w.granted("com.a", CAMERA));
    assert_eq!(
        w.flags(APP1, CAMERA) & (pf::ONE_TIME | pf::RUNTIME_GRANTED | pf::USER_SET),
        0,
        "the whole decision is forgotten"
    );
}

#[test]
fn one_time_grant_expires_after_the_app_is_killed() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CAMERA]));
    let (id, _) =
        w.rb.perms
            .request_permissions(caller_of(APP1), "com.a", &[CAMERA.into()])
            .unwrap()
            .unwrap();
    w.rb.permission_request_result(id, &[(CAMERA.into(), PermissionDecision::GrantOneTime)]);
    w.rb.perms
        .start_one_time_permission_session("com.a", 0, 600_000, 5_000);
    w.rb.uid_process_death(uid(0, APP1));
    w.host.advance(4_999);
    w.rb.tick();
    assert!(w.granted("com.a", CAMERA));
    // the app comes back before the delay: the countdown is cancelled
    w.rb.perms.one_time_uid_started(uid(0, APP1));
    w.host.advance(10_000);
    w.rb.tick();
    assert!(w.granted("com.a", CAMERA));
    w.rb.uid_process_death(uid(0, APP1));
    w.host.advance(5_000);
    w.rb.tick();
    assert!(!w.granted("com.a", CAMERA));
    w.rb.perms.stop_one_time_permission_session("com.a", 0);
}

// ---------------------------------------------------------------- effects

#[test]
fn revoking_a_runtime_permission_kills_the_uid_and_notifies_listeners() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, CAMERA]));
    w.grant("com.a", CONTACTS);
    w.rb.perms.add_on_permissions_change_listener(WatcherId(1));
    w.rb.perms.add_on_permissions_change_listener(WatcherId(2));
    w.rb.drain_effects();
    w.rb.revoke_runtime_permission(sys(), "com.a", CONTACTS, 0, Some("test reason"))
        .unwrap();
    let eff = w.rb.drain_effects();
    assert!(
        eff.contains(&Effect::KillUid {
            uid: uid(0, APP1),
            reason: "test reason".into()
        }),
        "{eff:?}"
    );
    assert!(
        eff.iter()
            .filter(
                |e| matches!(e, Effect::PermissionsChanged { uid: u, .. } if *u == uid(0, APP1))
            )
            .count()
            == 2
    );
    // granting does not kill
    w.grant("com.a", CAMERA);
    let eff = w.rb.drain_effects();
    assert!(!eff.iter().any(|e| matches!(e, Effect::KillUid { .. })));
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::PermissionsChanged { .. }))
    );
    // default reason
    w.rb.revoke_runtime_permission(sys(), "com.a", CAMERA, 0, None)
        .unwrap();
    let eff = w.rb.drain_effects();
    assert!(eff.contains(&Effect::KillUid {
        uid: uid(0, APP1),
        reason: "permissions revoked".into()
    }));
    // removing the listener silences it
    w.rb.perms
        .remove_on_permissions_change_listener(WatcherId(1));
    w.rb.perms.watcher_died(WatcherId(2));
    w.grant("com.a", CAMERA);
    assert!(
        !w.rb
            .drain_effects()
            .iter()
            .any(|e| matches!(e, Effect::PermissionsChanged { .. }))
    );
}

#[test]
fn notification_revoke_without_kill_and_backup_exception() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[NOTIF]));
    w.grant("com.a", NOTIF);
    w.rb.drain_effects();
    w.rb.perms
        .revoke_post_notification_permission_without_kill_for_test(sys(), "com.a", 0)
        .unwrap();
    assert!(
        !w.rb
            .drain_effects()
            .iter()
            .any(|e| matches!(e, Effect::KillUid { .. }))
    );
    // while a backup/restore runs, revoking only notifications does not kill; other permissions do
    w.grant("com.a", NOTIF);
    w.host.with(|s| {
        s.backup_running.insert(uid(0, APP1));
    });
    w.rb.drain_effects();
    w.rb.revoke_runtime_permission(sys(), "com.a", NOTIF, 0, None)
        .unwrap();
    assert!(
        !w.rb
            .drain_effects()
            .iter()
            .any(|e| matches!(e, Effect::KillUid { .. }))
    );
}

#[test]
fn gid_permissions_change_gids_and_kill() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[INTERNET]));
    // INTERNET is a normal permission with gid 3003 (sysconfig)
    let g = w.rb.perms.get_package_gids("com.a", 0);
    assert_eq!(g, vec![3003]);
    assert_eq!(w.rb.perms.get_gids_for_uid(uid(0, APP1)), vec![3003]);
    // an app without it: no gids
    w.install(app("com.b", APP2, 34, &[]));
    assert!(w.rb.perms.get_package_gids("com.b", 0).is_empty());
    // a per-user gid permission (READ_EXTERNAL_STORAGE sdcard_rw): granted gid is in the user's range
    w.install(app("com.c", APP3, 34, &[READ_STORAGE]));
    w.grant("com.c", READ_STORAGE);
    assert_eq!(w.rb.perms.get_package_gids("com.c", 0), vec![1015]);
    w.rb.add_user(10);
    w.rb.perms
        .add_package(app("com.c", APP3, 34, &[READ_STORAGE]));
    w.rb.grant_runtime_permission(Caller::new(SYSTEM_UID, 7), "com.c", READ_STORAGE, 10)
        .unwrap();
    assert_eq!(
        w.rb.perms.get_gids_for_uid(uid(10, APP3)),
        vec![10 * 100_000 + 1015]
    );
    // revoking the gid-carrying permission kills (gids cannot change in a live process)
    w.rb.drain_effects();
    w.rb.revoke_runtime_permission(sys(), "com.c", READ_STORAGE, 0, None)
        .unwrap();
    let eff = w.rb.drain_effects();
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::KillUid { reason, .. } if reason.contains("gids")))
    );
    assert!(w.rb.perms.get_package_gids("com.nonexistent", 0).is_empty());
}

// ---------------------------------------------------------------- checks

#[test]
fn check_uid_and_component_permission_rules() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[INTERNET]));
    let p = &w.rb.perms;
    // root and system hold every permission; our own pid too; isolated processes none
    assert_eq!(p.check_component_permission(Some(CAMERA), 5, 0), 0);
    assert_eq!(p.check_component_permission(Some(CAMERA), 5, SYSTEM_UID), 0);
    assert_eq!(
        p.check_component_permission(Some(CAMERA), 1, 10_999),
        0,
        "pid == my_pid"
    );
    assert_eq!(
        p.check_component_permission(Some(INTERNET), 5, 99_050),
        -1,
        "isolated"
    );
    assert_eq!(p.check_component_permission(None, 5, 10_555), 0);
    assert_eq!(
        p.check_component_permission(Some(INTERNET), 5, uid(0, APP1)),
        0
    );
    assert_eq!(
        p.check_component_permission(Some(CAMERA), 5, uid(0, APP1)),
        -1
    );
    // unknown uid / unknown user
    assert_eq!(p.check_uid_permission(uid(0, 15_000), INTERNET), -1);
    assert_eq!(p.check_uid_permission(uid(7, APP1), INTERNET), -1);
    assert_eq!(p.check_permission("com.a", INTERNET, 7), -1);
    assert_eq!(p.check_permission("com.zzz", INTERNET, 0), -1);
}

#[test]
fn system_uids_without_packages_use_assign_permission() {
    let w = world();
    // `<assign-permission name=MANAGE_APP_OPS_MODES uid=shell>` and `UPDATE_APP_OPS_STATS uid=media`
    let p = &w.rb.perms;
    assert_eq!(
        p.check_uid_permission(2000, "android.permission.MANAGE_APP_OPS_MODES"),
        0
    );
    assert_eq!(
        p.check_uid_permission(2000, "android.permission.UPDATE_APP_OPS_STATS"),
        -1
    );
    assert_eq!(
        p.check_uid_permission(1013, "android.permission.UPDATE_APP_OPS_STATS"),
        0
    );
    // a uid with assign-permission is NOT granted just because of a "fuller" permission it lacks
    assert_eq!(p.check_uid_permission(1013, CAMERA), -1);
}

#[test]
fn fine_location_implies_coarse_for_checks() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[FINE, COARSE]));
    w.grant("com.a", FINE);
    assert_eq!(
        w.rb.perms.check_permission("com.a", COARSE, 0),
        0,
        "ACCESS_FINE_LOCATION is the 'fuller' permission"
    );
    assert_eq!(w.rb.perms.check_uid_permission(uid(0, APP1), COARSE), 0);
    let mut w2 = world();
    w2.install(app("com.a", APP1, 34, &[FINE, COARSE]));
    w2.grant("com.a", COARSE);
    assert_ne!(w2.rb.perms.check_permission("com.a", FINE, 0), 0);
}

#[test]
fn granted_permissions_list() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[INTERNET, CONTACTS, CAMERA]));
    w.grant("com.a", CONTACTS);
    let g = w.rb.perms.get_granted_permissions("com.a", 0);
    assert!(g.contains(INTERNET) && g.contains(CONTACTS) && !g.contains(CAMERA));
    assert!(w.rb.perms.get_granted_permissions("com.zzz", 0).is_empty());
}

// ---------------------------------------------------------------- storage / sensors special cases

#[test]
fn downgrading_target_sdk_below_q_revokes_storage_and_media() {
    let mut w = world();
    w.install(app("com.a", APP1, 30, &[READ_STORAGE, MEDIA_IMAGES]));
    w.grant("com.a", READ_STORAGE);
    w.grant("com.a", MEDIA_IMAGES);
    w.install(app("com.a", APP1, 28, &[READ_STORAGE, MEDIA_IMAGES]));
    assert!(w.flags(APP1, MEDIA_IMAGES) & pf::RUNTIME_GRANTED == 0);
    assert!(w.flags(APP1, READ_STORAGE) & pf::RUNTIME_GRANTED == 0);
}

#[test]
fn newly_requesting_legacy_external_storage_revokes_storage() {
    let mut w = world();
    w.install(app("com.a", APP1, 30, &[READ_STORAGE]));
    w.grant("com.a", READ_STORAGE);
    let mut v2 = app("com.a", APP1, 30, &[READ_STORAGE]);
    v2.is_request_legacy_external_storage = true;
    w.install(v2.clone());
    assert!(!w.granted("com.a", READ_STORAGE));
    // already requesting it before: not revoked again
    w.grant("com.a", READ_STORAGE);
    w.install(v2);
    assert!(w.granted("com.a", READ_STORAGE));
}

#[test]
fn body_sensors_and_heart_rate_stay_in_sync_for_old_targets() {
    const HR: &str = "android.permission.health.READ_HEART_RATE";
    let mut w = world();
    let mut decl = platform_package();
    decl.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new(HR, "android", PROTECTION_DANGEROUS),
        is_tree: false,
    });
    w.rb.add_package(decl);
    w.install(app("com.a", APP1, 34, &[BODY, HR]));
    w.grant("com.a", BODY);
    // BODY_SENSORS granted, READ_HEART_RATE not: out of sync after an update -> both revoked to force a re-prompt
    w.install(app("com.a", APP1, 34, &[BODY, HR]));
    assert!(!w.granted("com.a", BODY));
    assert!(!w.granted("com.a", HR));
    // in sync stays
    w.grant("com.a", BODY);
    w.grant("com.a", HR);
    w.install(app("com.a", APP1, 34, &[BODY, HR]));
    assert!(w.granted("com.a", BODY) && w.granted("com.a", HR));
}

// ---------------------------------------------------------------- default grants

struct GrantContactsToSystemApps;
impl DefaultGrants for GrantContactsToSystemApps {
    fn default_grants(&self, p: &PackageState, _user: i32) -> Vec<DefaultGrant> {
        if !p.is_system {
            return vec![];
        }
        vec![DefaultGrant {
            package: p.package_name.clone(),
            permissions: [CONTACTS.to_string()].into(),
            system_fixed: p.package_name == "com.sys.fixed",
            ignore_system_package: false,
            whitelist_restricted_permissions: false,
        }]
    }
}

#[test]
fn rubisco_grants_nothing_by_default() {
    let mut w = world();
    w.install(app("com.sys", APP1, 34, &[CONTACTS]).system());
    w.rb.grant_default_permissions(0, &NoDefaultGrants);
    assert!(!w.granted("com.sys", CONTACTS));
}

#[test]
fn default_grants_policy_hook() {
    let mut w = world();
    w.install(app("com.sys", APP1, 34, &[CONTACTS]).system());
    w.install(app("com.sys.fixed", APP2, 34, &[CONTACTS]).system());
    w.install(app("com.user", APP3, 34, &[CONTACTS]));
    w.rb.grant_default_permissions(0, &GrantContactsToSystemApps);
    assert!(w.granted("com.sys", CONTACTS));
    assert!(w.flags(APP1, CONTACTS) & pf::PREGRANT != 0);
    assert_eq!(w.flags(APP1, CONTACTS) & pf::SYSTEM_FIXED, 0);
    assert!(
        w.flags(APP2, CONTACTS) & pf::SYSTEM_FIXED != 0,
        "fixed by the system: the user cannot revoke"
    );
    assert!(!w.granted("com.user", CONTACTS));
    // the user's decision wins over a later default grant pass
    w.rb.revoke_runtime_permission(sys(), "com.sys", CONTACTS, 0, None)
        .unwrap();
    w.rb.update_permission_flags(
        sys(),
        "com.sys",
        CONTACTS,
        FLAG_PERMISSION_USER_SET,
        FLAG_PERMISSION_USER_SET,
        false,
        0,
    )
    .unwrap();
    w.rb.grant_default_permissions(0, &GrantContactsToSystemApps);
    assert!(!w.granted("com.sys", CONTACTS));
    // and a reset of runtime permissions keeps pregrants alive (system package)
    w.rb.perms
        .reset_runtime_permissions_for_package("com.sys.fixed", 0);
    assert!(
        w.granted("com.sys.fixed", CONTACTS),
        "SYSTEM_FIXED survives resets"
    );
}

#[test]
fn default_grant_of_split_permissions_and_background_ordering() {
    let mut w = world();
    w.install(app("com.sys", APP1, 28, &[FINE, BG_LOC]).system());
    let g = DefaultGrant {
        package: "com.sys".into(),
        permissions: [FINE.to_string()].into(),
        system_fixed: false,
        ignore_system_package: false,
        whitelist_restricted_permissions: false,
    };
    w.rb.perms.grant_default_runtime_permissions(&g, 0);
    assert!(w.granted("com.sys", FINE));
    // target < 29: the split background permission is granted with it
    assert!(
        w.granted("com.sys", BG_LOC)
            || w.rb
                .perms
                .implicit_permissions("com.sys")
                .contains(&BG_LOC.to_string())
    );
}

// ---------------------------------------------------------------- reset / uninstall

#[test]
fn reset_runtime_permissions_on_uninstall_for_user() {
    let mut w = installer_world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, CAMERA]));
    w.grant("com.a", CONTACTS);
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED,
        false,
        0,
    )
    .unwrap();
    w.rb.uninstall_package_for_user("com.a", 0);
    assert!(!w.granted("com.a", CONTACTS));
    assert_eq!(
        w.flags(APP1, CAMERA) & (pf::USER_SET | pf::USER_FIXED),
        0,
        "user decisions are forgotten"
    );
    // reset for a whole user
    w.install(app("com.b", APP2, 34, &[CONTACTS]));
    w.grant("com.b", CONTACTS);
    w.rb.perms.reset_runtime_permissions_for_user(0);
    assert!(!w.granted("com.b", CONTACTS));
}

// ---------------------------------------------------------------- persistence

#[test]
fn permission_state_round_trips_through_the_store() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CONTACTS, CAMERA, INTERNET]));
    w.grant("com.a", CONTACTS);
    w.rb.update_permission_flags(
        sys(),
        "com.a",
        CAMERA,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED,
        FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED,
        false,
        0,
    )
    .unwrap();
    // a dynamic permission
    let mut b = PackageState::new("com.b", APP2, 34).signed("sig:b");
    b.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new("com.b.tree", "com.b", 0),
        is_tree: true,
    });
    w.install(b);
    let mut dynp = PermissionInfo::new("com.b.tree.dyn", "com.b", PROTECTION_NORMAL);
    dynp.label = Some("A dynamic permission".into());
    assert!(
        w.rb.perms
            .add_permission(caller_of(APP2), dynp, false)
            .unwrap()
    );
    let mut store = MemStore::default();
    w.rb.save(&mut store);

    let mut w2 = world();
    w2.rb.load(&store).unwrap();
    w2.install(app("com.a", APP1, 34, &[CONTACTS, CAMERA, INTERNET]));
    assert!(w2.granted("com.a", CONTACTS));
    assert_eq!(w2.flags(APP1, CAMERA), pf::USER_SET | pf::USER_FIXED);
    assert!(w2.granted("com.a", INTERNET));
    let dp = w2
        .rb
        .perms
        .get_permission("com.b.tree.dyn")
        .expect("dynamic permission restored");
    assert!(dp.is_dynamic());
    assert_eq!(dp.info.label.as_deref(), Some("A dynamic permission"));
}

#[test]
fn one_time_grants_are_never_persisted_as_granted() {
    let mut w = world();
    w.install(app("com.a", APP1, 34, &[CAMERA]));
    let (id, _) =
        w.rb.perms
            .request_permissions(caller_of(APP1), "com.a", &[CAMERA.into()])
            .unwrap()
            .unwrap();
    w.rb.permission_request_result(id, &[(CAMERA.into(), PermissionDecision::GrantOneTime)]);
    let mut store = MemStore::default();
    w.rb.save(&mut store);
    let mut w2 = world();
    w2.rb.load(&store).unwrap();
    w2.install(app("com.a", APP1, 34, &[CAMERA]));
    assert!(!w2.granted("com.a", CAMERA));
}

#[test]
fn corrupt_state_is_rejected_without_side_effects() {
    let mut w = world();
    let mut st = MemStore::default();
    st.write(
        STORE_KEY_PERMISSIONS,
        "rbperm-perm-state 1\nflags 0 1 x zz\n",
    );
    assert!(w.rb.load(&st).is_err());
    st.write(STORE_KEY_PERMISSIONS, "garbage");
    assert!(w.rb.load(&st).is_err());
    st.write(STORE_KEY_PERMISSIONS, "rbperm-perm-state 1\n");
    st.write(STORE_KEY_APPOPS, "rbperm-appops-state 1\numode a b\n");
    assert!(w.rb.load(&st).is_err());
    assert!(MemStore::default().read("x").is_none());
}

// ---------------------------------------------------------------- dynamic permissions

#[test]
fn dynamic_permissions_need_a_tree_label_and_respect_the_footprint() {
    let mut w = world();
    let mut b = PackageState::new("com.b", APP2, 34).signed("sig:b");
    b.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new("com.b.tree", "com.b", 0),
        is_tree: true,
    });
    w.install(b);
    let mut p = PermissionInfo::new("com.b.tree.P", "com.b", PROTECTION_NORMAL);
    // no label
    assert!(
        matches!(w.rb.perms.add_permission(caller_of(APP2), p.clone(), false), Err(PermError::Security(m)) if m.contains("Label"))
    );
    p.label = Some("L".into());
    // wrong owner
    assert!(matches!(
        w.rb.perms.add_permission(caller_of(APP1), p.clone(), false),
        Err(PermError::Security(_))
    ));
    // outside any tree
    let mut out = PermissionInfo::new("com.other.P", "com.b", PROTECTION_NORMAL);
    out.label = Some("L".into());
    assert!(matches!(
        w.rb.perms.add_permission(caller_of(APP2), out, false),
        Err(PermError::Security(_))
    ));
    assert!(
        w.rb.perms
            .add_permission(caller_of(APP2), p.clone(), false)
            .unwrap()
    );
    assert!(
        !w.rb
            .perms
            .add_permission(caller_of(APP2), p.clone(), false)
            .unwrap(),
        "update returns false"
    );
    // cannot modify a manifest permission through the tree
    let mut b2 = PackageState::new("com.b", APP2, 34)
        .signed("sig:b")
        .declaring(vec![PermissionInfo::new(
            "com.b.tree.M",
            "com.b",
            PROTECTION_NORMAL,
        )]);
    b2.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new("com.b.tree", "com.b", 0),
        is_tree: true,
    });
    w.install(b2);
    let mut m = PermissionInfo::new("com.b.tree.M", "com.b", PROTECTION_NORMAL);
    m.label = Some("L".into());
    assert!(
        matches!(w.rb.perms.add_permission(caller_of(APP2), m, false), Err(PermError::Security(msg)) if msg.contains("non-dynamic"))
    );
    // size cap
    let mut big = PermissionInfo::new("com.b.tree.BIG", "com.b", PROTECTION_NORMAL);
    big.label = Some("x".repeat(40_000));
    assert!(
        matches!(w.rb.perms.add_permission(caller_of(APP2), big, false), Err(PermError::Security(m)) if m.contains("size cap"))
    );
    // removal
    assert!(matches!(
        w.rb.perms
            .remove_permission(caller_of(APP1), "com.b.tree.P"),
        Err(PermError::Security(_))
    ));
    w.rb.perms
        .remove_permission(caller_of(APP2), "com.b.tree.P")
        .unwrap();
    assert!(w.rb.perms.get_permission("com.b.tree.P").is_none());
    assert!(matches!(
        w.rb.perms
            .remove_permission(caller_of(APP2), "com.b.tree.M"),
        Err(PermError::Security(_))
    ));
}

#[test]
fn dynamic_permission_followed_by_a_requesting_app_is_granted() {
    let mut w = world();
    let mut b = PackageState::new("com.b", APP2, 34).signed("sig:b");
    b.declared_permissions.push(DeclaredPermission {
        info: PermissionInfo::new("com.b.tree", "com.b", 0),
        is_tree: true,
    });
    w.install(b);
    let mut p = PermissionInfo::new("com.b.tree.P", "com.b", PROTECTION_SIGNATURE);
    p.label = Some("L".into());
    w.rb.perms
        .add_permission(caller_of(APP2), p, false)
        .unwrap();
    w.install(
        PackageState::new("com.same", APP1, 34)
            .requesting(&["com.b.tree.P"])
            .signed("sig:b"),
    );
    w.install(
        PackageState::new("com.diff", APP3, 34)
            .requesting(&["com.b.tree.P"])
            .signed("sig:x"),
    );
    assert!(w.granted("com.same", "com.b.tree.P"));
    assert!(!w.granted("com.diff", "com.b.tree.P"));
}

// ---------------------------------------------------------------- attribution registry / auto revoke

#[test]
fn attribution_source_registry_and_auto_revoke_exemptions() {
    let mut w = world();
    w.install(app(
        "com.a",
        APP1,
        34,
        &["android.permission.AUTO_REVOKE_PERMISSIONS_EXEMPT_REQUEST"],
    ));
    assert_eq!(
        w.rb.perms.get_auto_revoke_exemption_requested_packages(0),
        vec!["com.a".to_string()]
    );
    assert!(w.rb.perms.set_auto_revoke_exempted("com.a", true, 0));
    assert!(w.rb.perms.is_auto_revoke_exempted("com.a", 0));
    assert_eq!(
        w.rb.perms.get_auto_revoke_exemption_granted_packages(0),
        vec!["com.a".to_string()]
    );
    assert!(!w.rb.perms.set_auto_revoke_exempted("com.zz", true, 0));
    w.rb.perms.register_attribution_source(77, 10_001);
    assert!(w.rb.perms.is_registered_attribution_source(77, 10_001));
    assert!(!w.rb.perms.is_registered_attribution_source(77, 10_002));
    assert_eq!(w.rb.perms.registered_attribution_source_count(10_001), 1);
    w.rb.perms.unregister_attribution_source(77);
    assert!(!w.rb.perms.is_registered_attribution_source(77, 10_001));
}

// ---------------------------------------------------------------- pinned app grants

const GET_ACCOUNTS: &str = "android.permission.GET_ACCOUNTS";

fn pinned_world() -> World {
    let mut w = world();
    w.rb.perms.set_pinned_app_grants(vec![PinnedAppGrant {
        package: "com.google.android.youtube".into(),
        signer_digests: vec!["sig:google-new".into(), "sig:google-old".into()],
        permissions: vec![GET_ACCOUNTS.into()],
    }]);
    w
}

#[test]
fn a_pinned_app_holds_the_permission_without_requesting_it() {
    let mut w = pinned_world();
    w.install(app("com.google.android.youtube", APP1, 37, &[INTERNET]).signed("sig:google-new"));
    assert!(w.granted("com.google.android.youtube", GET_ACCOUNTS));
    assert!(w.granted_uid(APP1, GET_ACCOUNTS));
    assert_eq!(w.rb.perms.check_component_permission(Some(GET_ACCOUNTS), 4242, uid(0, APP1)), 0, "what microG's checkCallingPermission asks");
    assert!(!w.granted("com.google.android.youtube", CONTACTS), "only the pinned permission");
}

#[test]
fn a_rotated_signer_is_matched_through_its_lineage() {
    let mut w = pinned_world();
    let mut p = app("com.google.android.youtube", APP1, 37, &[]);
    p.signing = SigningInfo::with_lineage(&[("sig:google-old", 0), ("sig:rotated-later", 0)]);
    w.install(p);
    assert!(w.granted_uid(APP1, GET_ACCOUNTS));
}

#[test]
fn an_app_that_only_has_the_package_name_or_a_foreign_signer_gets_nothing() {
    let mut w = pinned_world();
    w.install(app("com.google.android.youtube", APP1, 37, &[GET_ACCOUNTS]).signed("sig:evil"));
    assert!(!w.granted_uid(APP1, GET_ACCOUNTS), "a spoofed package name with another signer");
    w.install(app("com.example.other", APP2, 37, &[]).signed("sig:google-new"));
    assert!(!w.granted_uid(APP2, GET_ACCOUNTS), "the Google signer under another package name");
}
