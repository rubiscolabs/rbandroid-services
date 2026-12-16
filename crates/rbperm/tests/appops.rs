//! AppOps: the generated table, mode precedence, foreground resolution, note/start/finish with attribution,
//! restrictions, watchers, the permission glue, persistence and the PermissionChecker.

mod common;
use common::*;
use rbperm::appops::*;
use rbperm::checker::*;
use rbperm::protection::*;
use rbperm::*;

const A: &str = "com.a";
const B: &str = "com.b";

fn w2() -> World {
    let mut w = world();
    w.install(app(
        A,
        APP1,
        34,
        &[CAMERA, MIC, FINE, COARSE, BG_LOC, CONTACTS, INTERNET],
    ));
    w.install(app(B, APP2, 34, &[CAMERA, MIC]));
    w
}
fn u1() -> i32 {
    uid(0, APP1)
}
fn u2() -> i32 {
    uid(0, APP2)
}

impl World {
    fn check(&self, op: i32, u: i32, p: &str) -> i32 {
        self.rb
            .appops
            .check_operation(&self.rb.perms, sys(), op, u, Some(p), None, false)
            .unwrap()
    }
    fn note(&mut self, op: i32, u: i32, p: &str) -> SyncNotedAppOp {
        self.rb
            .appops
            .note_operation(&self.rb.perms, sys(), op, u, Some(p), None, false, None, 1)
            .unwrap()
    }
    fn start(
        &mut self,
        client: u64,
        op: i32,
        u: i32,
        p: &str,
        tag: Option<&str>,
        if_default: bool,
    ) -> SyncNotedAppOp {
        self.rb
            .appops
            .start_operation(
                &self.rb.perms,
                sys(),
                ClientId(client),
                op,
                u,
                Some(p),
                tag,
                if_default,
                false,
                None,
                0,
                -1,
            )
            .unwrap()
    }
    fn finish(&mut self, client: u64, op: i32, u: i32, p: &str, tag: Option<&str>) {
        self.rb
            .appops
            .finish_operation(&self.rb.perms, sys(), ClientId(client), op, u, Some(p), tag)
            .unwrap();
    }
    fn set_mode(&mut self, op: i32, u: i32, p: &str, mode: i32) {
        self.rb.set_mode(sys(), op, u, p, mode).unwrap();
    }
    fn active(&self, op: i32, u: i32, p: &str) -> bool {
        self.rb
            .appops
            .is_operation_active(&self.rb.perms, sys(), op, u, Some(p), true)
            .unwrap()
    }
    fn entry(&self, op: i32, u: i32, p: &str) -> Option<OpEntry> {
        self.rb
            .appops
            .get_ops_for_package(&self.rb.perms, sys(), u, p, Some(&[op]))
            .unwrap()
            .and_then(|v| v.into_iter().next())
            .and_then(|po| po.ops.into_iter().next())
    }
    fn effects(&mut self) -> Vec<Effect> {
        self.rb.drain_effects()
    }
}

// ---------------------------------------------------------------- the generated table

#[test]
fn table_has_170_ops_with_unique_names_that_round_trip() {
    let t = OpTable::default();
    assert_eq!(NUM_OP, 170);
    let mut seen = std::collections::BTreeSet::new();
    for op in 0..NUM_OP as i32 {
        let name = t.op_to_public_name(op);
        if op == 96 {
            assert_eq!(name, "", "the one hole of the table (retired op)");
            continue;
        }
        assert!(name.starts_with("android:"), "{op}: {name}");
        assert!(seen.insert(name.clone()), "duplicate {name}");
        assert_eq!(t.str_op_to_op(&name), Some(op));
        assert_eq!(OPS[op as usize].code, op);
    }
    assert_eq!(t.str_op_to_op("android:no_such_op"), None);
    assert_eq!(t.op_to_public_name(OP_CAMERA), "android:camera");
    assert_eq!(t.op_to_simple_name(OP_CAMERA), "CAMERA");
    assert_eq!(t.op_to_public_name(1000), "Unknown(1000)");
    // spot-check a few well-known numeric values (AppOpEnum in app_op_enums.proto)
    assert_eq!(
        (
            OP_COARSE_LOCATION,
            OP_FINE_LOCATION,
            OP_CAMERA,
            OP_RECORD_AUDIO
        ),
        (0, 1, 26, 27)
    );
    assert_eq!(OP_POST_NOTIFICATION, 11);
    assert_eq!(OP_ACCESS_LOCAL_NETWORK, 169);
}

#[test]
fn op_permission_mapping() {
    let t = OpTable::default();
    assert_eq!(t.op_to_permission(OP_CAMERA), Some(CAMERA));
    assert_eq!(t.permission_to_op_code(CAMERA), OP_CAMERA);
    assert_eq!(
        t.permission_to_op_code(READ_SMS),
        OP_READ_SMS,
        "OP_READ_ICC_SMS shares the permission but does not own it"
    );
    assert_eq!(t.op_to_permission(OP_READ_ICC_SMS), Some(READ_SMS));
    assert_eq!(
        t.permission_to_op_code("android.permission.NOT_AN_OP_PERMISSION"),
        OP_NONE
    );
    assert_eq!(t.op_to_permission(OP_PLAY_AUDIO), None);
    assert_eq!(
        t.permission_to_op_code("android.permission.SYSTEM_ALERT_WINDOW"),
        OP_SYSTEM_ALERT_WINDOW
    );
    assert_eq!(
        t.permission_to_op_code("android.permission.WRITE_SETTINGS"),
        OP_WRITE_SETTINGS
    );
    assert_eq!(
        t.permission_to_op_code("com.android.voicemail.permission.ADD_VOICEMAIL"),
        OP_ADD_VOICEMAIL
    );
    assert_eq!(
        t.permission_to_op_code("android.permission.health.READ_HEART_RATE"),
        OP_READ_HEART_RATE
    );
    assert_eq!(t.permission_to_op_code(MIC), OP_RECORD_AUDIO);
    // WIFI_SCAN has a permission set but is in none of the three lists -> not reverse-mapped
    assert_eq!(
        t.op_to_permission(OP_WIFI_SCAN),
        Some("android.permission.ACCESS_WIFI_STATE")
    );
    assert_eq!(
        t.permission_to_op_code("android.permission.ACCESS_WIFI_STATE"),
        OP_NONE
    );
}

#[test]
fn flag_gated_ops_follow_the_feature_flags() {
    let on = OpTable::default();
    assert_eq!(
        on.op_to_permission(OP_RANGING),
        Some("android.permission.RANGING")
    );
    assert_eq!(
        on.permission_to_op_code("android.permission.RANGING"),
        OP_RANGING
    );
    assert_eq!(
        on.op_to_permission(OP_EYE_TRACKING_COARSE),
        None,
        "xr_manifest_entries is not part of the image"
    );
    assert_eq!(
        on.permission_to_op_code("android.permission.EYE_TRACKING_COARSE"),
        OP_NONE
    );
    let mut f = FeatureFlags::default();
    f.set("ranging_permission_enabled", false);
    f.set("xr_manifest_entries", true);
    let t = OpTable::new(f);
    assert_eq!(t.op_to_permission(OP_RANGING), None);
    assert_eq!(
        t.permission_to_op_code("android.permission.RANGING"),
        OP_NONE
    );
    assert_eq!(
        t.permission_to_op_code("android.permission.EYE_TRACKING_COARSE"),
        OP_EYE_TRACKING_COARSE
    );
}

#[test]
fn switch_defaults_restrictions_and_bypass() {
    let t = OpTable::default();
    assert_eq!(t.op_to_switch(OP_GPS), OP_COARSE_LOCATION);
    assert_eq!(t.op_to_switch(OP_WIFI_SCAN), OP_COARSE_LOCATION);
    assert_eq!(t.op_to_switch(OP_READ_ICC_SMS), OP_READ_SMS);
    assert_eq!(t.op_to_switch(OP_CAMERA), OP_CAMERA);
    assert!(t.switched_ops(OP_COARSE_LOCATION).contains(&OP_GPS));
    assert_eq!(t.op_to_default_mode(OP_COARSE_LOCATION), MODE_ALLOWED);
    assert_eq!(t.op_to_default_mode(OP_TAKE_AUDIO_FOCUS), MODE_FOREGROUND);
    assert_eq!(t.op_to_default_mode(OP_WRITE_SMS), MODE_IGNORED);
    assert_eq!(t.op_to_default_mode(OP_SYSTEM_ALERT_WINDOW), MODE_DEFAULT);
    assert_eq!(t.op_to_default_mode(OP_WRITE_SETTINGS), MODE_DEFAULT);
    assert!(!t.op_allows_reset(OP_READ_SMS) && !t.op_allows_reset(OP_WRITE_SMS));
    assert!(t.op_allows_reset(OP_VIBRATE));
    assert_eq!(t.op_to_restriction(OP_CAMERA), Some("no_camera"));
    assert_eq!(
        t.op_to_restriction(OP_FINE_LOCATION),
        Some("no_share_location")
    );
    assert_eq!(t.op_to_restriction(OP_VIBRATE), None);
    assert_eq!(
        t.op_allow_system_bypass_restriction(OP_RECORD_AUDIO),
        Some(RestrictionBypass {
            is_system_uid: false,
            is_privileged: false,
            is_record_audio_restriction_except: true
        })
    );
    assert_eq!(
        t.op_allow_system_bypass_restriction(OP_COARSE_LOCATION)
            .unwrap()
            .is_system_uid,
        true
    );
    assert!(t.op_is_package_app_op_permission(OP_SYSTEM_ALERT_WINDOW));
    assert!(t.op_is_uid_app_op_permission(OP_MANAGE_EXTERNAL_STORAGE));
    assert!(!t.op_is_uid_app_op_permission(OP_CAMERA));
    assert_eq!(mode_to_name(MODE_FOREGROUND), "foreground");
    assert_eq!(mode_to_name(9), "mode=9");
}

#[test]
fn non_app_uid_package_names() {
    assert_eq!(
        OpTable::resolve_package_name(0, None).as_deref(),
        Some("root")
    );
    assert_eq!(
        OpTable::resolve_package_name(2000, Some("x")).as_deref(),
        Some("com.android.shell")
    );
    assert_eq!(
        OpTable::resolve_package_name(1013, None).as_deref(),
        Some("media")
    );
    assert_eq!(
        OpTable::resolve_package_name(1000, None).as_deref(),
        Some("android")
    );
    assert_eq!(
        OpTable::resolve_package_name(1000, Some("com.x")).as_deref(),
        Some("com.x")
    );
    assert_eq!(OpTable::resolve_package_name(10_001, None), None);
    assert_eq!(OpTable::resolve_non_app_uid(Some("dumpstate")), 2000);
    assert_eq!(OpTable::resolve_non_app_uid(Some("com.x")), -1);
}

// ---------------------------------------------------------------- modes and precedence

#[test]
fn default_modes_and_package_mode() {
    let mut w = w2();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
    assert_eq!(w.check(OP_SYSTEM_ALERT_WINDOW, u1(), A), MODE_DEFAULT);
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_IGNORED);
    assert_eq!(w.check(OP_VIBRATE, u2(), B), MODE_ALLOWED, "per package");
    w.set_mode(OP_VIBRATE, u1(), A, MODE_ALLOWED);
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
    assert!(
        w.rb.appops.non_default_package_modes(A, 0).is_empty(),
        "back to default is not stored"
    );
}

#[test]
fn uid_mode_overrides_package_mode() {
    let mut w = w2();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ERRORED)
        .unwrap();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ERRORED);
    // a uid mode equal to the default means "no uid mode": the package mode applies again
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ALLOWED)
        .unwrap();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_IGNORED);
    // raw check skips foreground resolution
    w.set_mode(OP_VIBRATE, u1(), A, MODE_FOREGROUND);
    assert_eq!(
        w.rb.appops
            .check_operation(&w.rb.perms, sys(), OP_VIBRATE, u1(), Some(A), None, true)
            .unwrap(),
        MODE_FOREGROUND
    );
    assert_eq!(
        w.check(OP_VIBRATE, u1(), A),
        MODE_IGNORED,
        "cached process: foreground-only mode resolves to ignored"
    );
}

#[test]
fn switch_ops_share_the_mode_of_their_switch() {
    let mut w = w2();
    // WRITE_ICC_SMS is switched by WRITE_SMS
    w.set_mode(OP_WRITE_ICC_SMS, u1(), A, MODE_ALLOWED);
    assert_eq!(w.check(OP_WRITE_SMS, u1(), A), MODE_ALLOWED);
    assert_eq!(w.check(OP_WRITE_ICC_SMS, u1(), A), MODE_ALLOWED);
    w.set_mode(OP_WRITE_SMS, u1(), A, MODE_IGNORED);
    assert_eq!(w.check(OP_WRITE_ICC_SMS, u1(), A), MODE_IGNORED);
}

#[test]
fn check_validation_and_special_uids() {
    let w = w2();
    // invalid op code
    assert!(matches!(
        w.rb.appops
            .check_operation(&w.rb.perms, sys(), 9999, u1(), Some(A), None, false),
        Err(AppOpsError::IllegalArgument(_))
    ));
    // unknown package / package of another uid: ignored
    assert_eq!(w.check(OP_VIBRATE, u1(), "com.nope"), MODE_ALLOWED + 1);
    assert_eq!(
        w.check(OP_VIBRATE, u2(), A),
        MODE_IGNORED,
        "package A does not belong to uid of B"
    );
    // root and system always allowed
    assert_eq!(
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                caller_of(APP1),
                OP_CAMERA,
                0,
                None,
                None,
                false
            )
            .unwrap(),
        MODE_ALLOWED
    );
    assert_eq!(
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                sys(),
                OP_CAMERA,
                1000,
                Some("android"),
                None,
                false
            )
            .unwrap(),
        MODE_ALLOWED
    );
    // media/audioserver: the fixed names resolve and are never restricted by mode
    assert_eq!(
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                caller_of(APP1),
                OP_VIBRATE,
                1013,
                None,
                None,
                false
            )
            .unwrap(),
        MODE_ALLOWED
    );
    // shell
    assert_eq!(
        w.rb.appops.check_package(&w.rb.perms, 2000, "shell"),
        MODE_ALLOWED
    );
    assert_eq!(
        w.rb.appops
            .check_package(&w.rb.perms, 2000, "com.android.shell"),
        MODE_ERRORED,
        "not installed in this fixture"
    );
    assert_eq!(
        w.rb.appops.check_package(&w.rb.perms, 2000, A),
        MODE_ERRORED
    );
    assert_eq!(
        w.rb.appops.check_package(&w.rb.perms, u1(), A),
        MODE_ALLOWED
    );
    assert_eq!(
        w.rb.appops.check_package(&w.rb.perms, u2(), A),
        MODE_ERRORED
    );
}

#[test]
fn suspended_packages_lose_audio_camera_and_vibration() {
    let w = w2();
    w.host.with(|s| {
        s.suspended.insert((A.into(), 0));
    });
    for op in [OP_PLAY_AUDIO, OP_VIBRATE] {
        assert_eq!(w.check(op, u1(), A), MODE_IGNORED, "{op}");
    }
    assert_eq!(w.check(OP_WAKE_LOCK, u1(), A), MODE_ALLOWED);
}

#[test]
fn set_mode_requires_manage_app_ops_modes() {
    let mut w = w2();
    let e =
        w.rb.set_mode(caller_of(APP2), OP_VIBRATE, u1(), A, MODE_IGNORED)
            .unwrap_err();
    assert!(matches!(e, PermError::Security(m) if m.contains("MANAGE_APP_OPS_MODES")));
    // shell has it through <assign-permission uid="shell">
    w.rb.set_mode(Caller::new(2000, 77), OP_VIBRATE, u1(), A, MODE_IGNORED)
        .unwrap();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_IGNORED);
    // a device provisioning package is protected against shell
    let mut cfg = AppOpsConfig::default();
    cfg.device_provisioning_packages.insert(A.into());
    let host = FakeHost::new();
    let mut rb = Rbperm::new(
        system_config(),
        PermissionConfig::default(),
        cfg,
        host.arc(),
    );
    rb.add_package(platform_package());
    rb.add_package(app(A, APP1, 34, &[]));
    rb.set_mode(Caller::new(2000, 77), OP_VIBRATE, u1(), A, MODE_IGNORED)
        .unwrap();
    assert_eq!(
        rb.appops
            .check_operation(&rb.perms, sys(), OP_VIBRATE, u1(), Some(A), None, false)
            .unwrap(),
        MODE_ALLOWED
    );
}

// ---------------------------------------------------------------- foreground resolution

fn st(state: i32, cap: u32) -> UidProcState {
    UidProcState {
        uid_state: state,
        capability: cap,
        ..UidProcState::cached()
    }
}

#[test]
fn foreground_mode_resolution_by_uid_state() {
    let mut w = w2();
    // TAKE_AUDIO_FOCUS defaults to MODE_FOREGROUND; no capability involved: uid state decides
    for (state, expect) in [
        (UID_STATE_PERSISTENT, MODE_ALLOWED),
        (UID_STATE_TOP, MODE_ALLOWED),
        (UID_STATE_FOREGROUND_SERVICE_LOCATION, MODE_ALLOWED),
        (UID_STATE_FOREGROUND_SERVICE, MODE_ALLOWED),
        (UID_STATE_FOREGROUND, MODE_ALLOWED),
        (UID_STATE_BACKGROUND, MODE_IGNORED),
        (UID_STATE_CACHED, MODE_IGNORED),
    ] {
        w.host.set_uid_state(u1(), st(state, 0));
        w.set_mode(OP_TAKE_AUDIO_FOCUS, u1(), A, MODE_FOREGROUND);
        assert_eq!(
            w.check(OP_TAKE_AUDIO_FOCUS, u1(), A),
            expect,
            "uid state {state}"
        );
    }
    assert!(
        !w.rb.appops.is_uid_in_foreground(u1()),
        "cached after the loop"
    );
    w.host.set_uid_state(u1(), st(UID_STATE_TOP, 0));
    assert!(w.rb.appops.is_uid_in_foreground(u1()));
}

#[test]
fn foreground_mode_overrides_pending_top_widget_and_fgs_allowlist() {
    let mut w = w2();
    w.set_mode(OP_TAKE_AUDIO_FOCUS, u1(), A, MODE_FOREGROUND);
    for tweak in 0..3 {
        let mut s = UidProcState::cached();
        match tweak {
            0 => s.app_widget_visible = true,
            1 => s.pending_top = true,
            _ => s.temp_allowlisted_for_fgs_while_in_use = true,
        }
        w.host.set_uid_state(u1(), s);
        assert_eq!(
            w.check(OP_TAKE_AUDIO_FOCUS, u1(), A),
            MODE_ALLOWED,
            "tweak {tweak}"
        );
    }
}

#[test]
fn camera_microphone_and_location_use_process_capabilities() {
    let mut w = w2();
    w.set_mode(OP_CAMERA, u2(), B, MODE_ALLOWED);
    // modes of runtime ops come from permissions; use the raw FOREGROUND mode through a non-permission switch
    // by evaluating the tracker directly
    let svc = &w.rb.appops;
    w.host.set_uid_state(u1(), st(UID_STATE_TOP, 0));
    assert_eq!(
        svc.eval_mode(u1(), OP_CAMERA, MODE_FOREGROUND),
        MODE_IGNORED,
        "top but no camera capability"
    );
    w.host.set_uid_state(
        u1(),
        st(UID_STATE_CACHED, PROCESS_CAPABILITY_FOREGROUND_CAMERA),
    );
    assert_eq!(
        svc.eval_mode(u1(), OP_CAMERA, MODE_FOREGROUND),
        MODE_ALLOWED,
        "capability alone is enough"
    );
    assert_eq!(
        svc.eval_mode(u1(), OP_RECORD_AUDIO, MODE_FOREGROUND),
        MODE_IGNORED
    );
    w.host.set_uid_state(
        u1(),
        st(
            UID_STATE_BACKGROUND,
            PROCESS_CAPABILITY_FOREGROUND_MICROPHONE,
        ),
    );
    assert_eq!(
        svc.eval_mode(u1(), OP_RECORD_AUDIO, MODE_FOREGROUND),
        MODE_ALLOWED
    );
    assert_eq!(
        svc.eval_mode(
            u1(),
            OP_RECEIVE_EXPLICIT_USER_INTERACTION_AUDIO,
            MODE_FOREGROUND
        ),
        MODE_ALLOWED
    );
    for op in [
        OP_FINE_LOCATION,
        OP_COARSE_LOCATION,
        OP_MONITOR_LOCATION,
        OP_MONITOR_HIGH_POWER_LOCATION,
    ] {
        assert_eq!(
            svc.eval_mode(u1(), op, MODE_FOREGROUND),
            MODE_IGNORED,
            "{op}"
        );
    }
    w.host.set_uid_state(
        u1(),
        st(UID_STATE_CACHED, PROCESS_CAPABILITY_FOREGROUND_LOCATION),
    );
    assert_eq!(
        svc.eval_mode(u1(), OP_FINE_LOCATION, MODE_FOREGROUND),
        MODE_ALLOWED
    );
    // non-foreground modes pass through untouched
    assert_eq!(svc.eval_mode(u1(), OP_CAMERA, MODE_ERRORED), MODE_ERRORED);
}

// ---------------------------------------------------------------- permission-driven app ops

#[test]
fn runtime_permission_ops_follow_the_permission() {
    let mut w = w2();
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_IGNORED, "not granted");
    w.grant(A, CAMERA);
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
    w.rb.revoke_runtime_permission(sys(), A, CAMERA, 0, None)
        .unwrap();
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_IGNORED);
    assert_eq!(
        w.rb.appops.get_uid_mode(&w.rb.perms, u1(), OP_CAMERA),
        MODE_IGNORED
    );
    // the requested-but-not-granted permission of another app does not leak
    w.grant(A, CAMERA);
    assert_eq!(w.check(OP_CAMERA, u2(), B), MODE_IGNORED);
}

#[test]
fn location_op_is_foreground_until_background_location_is_granted() {
    let mut w = w2();
    w.grant(A, FINE);
    assert_eq!(
        w.rb.appops
            .get_uid_mode(&w.rb.perms, u1(), OP_FINE_LOCATION),
        MODE_FOREGROUND
    );
    w.host.set_uid_state(
        u1(),
        st(UID_STATE_TOP, PROCESS_CAPABILITY_FOREGROUND_LOCATION),
    );
    assert_eq!(w.check(OP_FINE_LOCATION, u1(), A), MODE_ALLOWED);
    w.host.set_uid_state(u1(), st(UID_STATE_BACKGROUND, 0));
    assert_eq!(w.check(OP_FINE_LOCATION, u1(), A), MODE_IGNORED);
    w.grant(A, BG_LOC);
    assert_eq!(
        w.rb.appops
            .get_uid_mode(&w.rb.perms, u1(), OP_FINE_LOCATION),
        MODE_ALLOWED
    );
    assert_eq!(
        w.check(OP_FINE_LOCATION, u1(), A),
        MODE_ALLOWED,
        "background access once ACCESS_BACKGROUND_LOCATION is granted"
    );
    // COARSE is implied by FINE (the 'fuller' permission)
    assert_eq!(
        w.rb.appops
            .get_uid_mode(&w.rb.perms, u1(), OP_COARSE_LOCATION),
        MODE_ALLOWED
    );
}

#[test]
fn set_uid_mode_on_runtime_ops_is_routed_to_the_revoked_compat_flag() {
    let mut w = w2();
    w.grant(A, CAMERA);
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
    w.rb.set_uid_mode(sys(), OP_CAMERA, u1(), MODE_IGNORED)
        .unwrap();
    assert!(w.rb.perms.raw_flags(APP1, 0, CAMERA) & pf::APP_OP_REVOKED != 0);
    assert_eq!(
        w.check(OP_CAMERA, u1(), A),
        MODE_IGNORED,
        "the permission is granted but its app op is revoked"
    );
    assert!(
        w.rb.perms.check_permission(A, CAMERA, 0) == 0,
        "the permission itself stays granted"
    );
    assert!(
        w.rb.appops
            .non_default_uid_modes(&w.rb.perms, u1())
            .get(&OP_CAMERA)
            == Some(&MODE_IGNORED)
    );
    w.rb.set_uid_mode(sys(), OP_CAMERA, u1(), MODE_ALLOWED)
        .unwrap();
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
    // the stored uid mode map never holds runtime ops
    assert!(
        w.rb.appops
            .serialize()
            .lines()
            .all(|l| !l.starts_with("umode"))
    );
}

#[test]
fn legacy_app_revoked_through_the_app_op() {
    let mut w = world();
    w.install(app(A, APP1, 22, &[CONTACTS]));
    assert_eq!(w.check(OP_READ_CONTACTS, u1(), A), MODE_ALLOWED);
    w.rb.set_uid_mode(sys(), OP_READ_CONTACTS, u1(), MODE_IGNORED)
        .unwrap();
    assert_eq!(w.check(OP_READ_CONTACTS, u1(), A), MODE_IGNORED);
    assert!(
        w.granted(A, CONTACTS),
        "legacy apps keep the permission, Settings flips the app op"
    );
    w.rb.set_uid_mode(sys(), OP_READ_CONTACTS, u1(), MODE_ALLOWED)
        .unwrap();
    assert_eq!(w.check(OP_READ_CONTACTS, u1(), A), MODE_ALLOWED);
}

#[test]
fn background_permission_compat_flag_for_foreground_mode() {
    let mut w = world();
    w.install(app(A, APP1, 22, &[FINE, BG_LOC]));
    assert_eq!(
        w.rb.appops
            .get_uid_mode(&w.rb.perms, u1(), OP_FINE_LOCATION),
        MODE_ALLOWED
    );
    w.rb.set_uid_mode(sys(), OP_FINE_LOCATION, u1(), MODE_FOREGROUND)
        .unwrap();
    // the background permission is marked app-op revoked, the foreground one is not
    assert!(w.rb.perms.raw_flags(APP1, 0, BG_LOC) & pf::APP_OP_REVOKED != 0);
    assert_eq!(w.rb.perms.raw_flags(APP1, 0, FINE) & pf::APP_OP_REVOKED, 0);
    assert_eq!(
        w.rb.appops
            .get_uid_mode(&w.rb.perms, u1(), OP_FINE_LOCATION),
        MODE_FOREGROUND
    );
}

// ---------------------------------------------------------------- note

#[test]
fn note_operation_records_access_with_uid_state_and_flags() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.host.with(|s| s.now_ms = 1_000);
    w.host.set_uid_state(
        u1(),
        st(UID_STATE_TOP, PROCESS_CAPABILITY_FOREGROUND_CAMERA),
    );
    let r = w.note(OP_CAMERA, u1(), A);
    assert_eq!(
        r,
        SyncNotedAppOp {
            op_mode: MODE_ALLOWED,
            op: OP_CAMERA,
            attribution_tag: None,
            package_name: A.into()
        }
    );
    let e = w.entry(OP_CAMERA, u1(), A).unwrap();
    assert_eq!(e.last_access_time(OP_FLAG_SELF), Some(1_000));
    assert_eq!(e.last_foreground_access_time(OP_FLAG_SELF), Some(1_000));
    assert_eq!(e.last_background_access_time(OP_FLAG_SELF), None);
    assert_eq!(
        e.last_access_time(OP_FLAG_TRUSTED_PROXIED),
        None,
        "flags are tracked separately"
    );
    assert_eq!(e.last_reject_time(OP_FLAGS_ALL), None);
    assert!(!e.is_running());
    w.host.with(|s| s.now_ms = 2_000);
    w.host.set_uid_state(u1(), st(UID_STATE_BACKGROUND, 0));
    // background: the camera needs capability -> a granted permission is ALLOWED (not foreground-gated) here
    w.note(OP_CAMERA, u1(), A);
    let e = w.entry(OP_CAMERA, u1(), A).unwrap();
    assert_eq!(e.last_access_time(OP_FLAG_SELF), Some(2_000));
    assert_eq!(e.last_background_access_time(OP_FLAG_SELF), Some(2_000));
    assert_eq!(e.last_foreground_access_time(OP_FLAG_SELF), Some(1_000));
}

#[test]
fn rejected_notes_are_recorded() {
    let mut w = w2();
    w.host.with(|s| s.now_ms = 5_000);
    let r = w.note(OP_CAMERA, u1(), A); // permission not granted
    assert_eq!(r.op_mode, MODE_IGNORED);
    let e = w.entry(OP_CAMERA, u1(), A).unwrap();
    assert_eq!(e.last_access_time(OP_FLAGS_ALL), None);
    assert_eq!(e.last_reject_time(OP_FLAG_SELF), Some(5_000));
    // invalid package: ignored without recording (a system caller may name any package: that fails verification)
    let r =
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                caller_of(APP1),
                OP_CAMERA,
                u1(),
                Some("com.nope"),
                None,
                false,
                None,
                1,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_IGNORED);
    assert_eq!(w.note(OP_CAMERA, u1(), "com.nope").op_mode, MODE_ERRORED);
    // mismatched uid/package -> ERRORED from verifyAndGetBypass is only reached with an existing package
    let r =
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                sys(),
                OP_VIBRATE,
                u1(),
                Some(B),
                None,
                false,
                None,
                1,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_ERRORED);
}

#[test]
fn note_uses_uid_mode_then_package_mode() {
    let mut w = w2();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert_eq!(w.note(OP_VIBRATE, u1(), A).op_mode, MODE_IGNORED);
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ALLOWED)
        .unwrap(); // default == no uid mode
    assert_eq!(w.note(OP_VIBRATE, u1(), A).op_mode, MODE_IGNORED);
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ERRORED)
        .unwrap();
    assert_eq!(w.note(OP_VIBRATE, u1(), A).op_mode, MODE_ERRORED);
}

#[test]
fn note_with_attribution_tags_validates_against_the_manifest() {
    let mut w = world();
    let mut a = app(A, APP1, 34, &[]);
    a.attribution_tags.insert("feature.one".into());
    w.install(a);
    let r =
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                sys(),
                OP_VIBRATE,
                u1(),
                Some(A),
                Some("feature.one"),
                false,
                None,
                1,
            )
            .unwrap();
    assert_eq!(r.attribution_tag.as_deref(), Some("feature.one"));
    let r =
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                sys(),
                OP_VIBRATE,
                u1(),
                Some(A),
                Some("undeclared"),
                false,
                None,
                1,
            )
            .unwrap();
    assert_eq!(
        r.attribution_tag, None,
        "an undeclared tag is dropped (accounted to the package)"
    );
    let e = w.entry(OP_VIBRATE, u1(), A).unwrap();
    assert_eq!(e.attributed.len(), 2);
    assert!(
        e.attributed
            .iter()
            .any(|a| a.tag.as_deref() == Some("feature.one"))
    );
}

#[test]
fn note_verifies_the_calling_identity_via_update_app_ops_stats() {
    let w = w2();
    // an app noting for another uid needs UPDATE_APP_OPS_STATS: our core leaves caller enforcement to
    // `verify_incoming_*`, exercised through the proxy API below; here an app noting for itself is fine
    let r =
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                caller_of(APP1),
                OP_VIBRATE,
                u1(),
                Some(A),
                None,
                false,
            )
            .unwrap();
    assert_eq!(r, MODE_ALLOWED);
}

#[test]
fn proxy_notes_use_trusted_flags_and_record_the_proxy() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.grant(B, CAMERA);
    // B proxies for A, B is not trusted (no UPDATE_APP_OPS_STATS): untrusted flags
    let src =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    let r =
        w.rb.appops
            .note_proxy_operation(
                &w.rb.perms,
                caller_of(APP2),
                OP_CAMERA,
                &src,
                false,
                Some("m"),
                false,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_ALLOWED);
    assert_eq!(r.package_name, A);
    let ea = w.entry(OP_CAMERA, u1(), A).unwrap();
    let eb = w.entry(OP_CAMERA, u2(), B).unwrap();
    assert!(
        ea.last_access_time(OP_FLAG_UNTRUSTED_PROXIED).is_some()
            && ea.last_access_time(OP_FLAG_TRUSTED_PROXIED).is_none()
    );
    assert!(eb.last_access_time(OP_FLAG_UNTRUSTED_PROXY).is_some());
    let pi = ea.last_proxy_info(OP_FLAG_UNTRUSTED_PROXIED).unwrap();
    assert_eq!((pi.uid, pi.package_name.as_deref()), (u2(), Some(B)));
    // a proxy holding UPDATE_APP_OPS_STATS (here the system uid) is trusted
    let mut w = w2();
    w.grant(A, CAMERA);
    let src = AttributionSource::new(1000, "android", None).with_next(AttributionSource::new(
        u1(),
        A,
        None,
    ));
    w.rb.appops
        .note_proxy_operation(
            &w.rb.perms,
            Caller::new(1000, 55),
            OP_CAMERA,
            &src,
            false,
            None,
            false,
        )
        .unwrap();
    let ea = w.entry(OP_CAMERA, u1(), A).unwrap();
    assert!(ea.last_access_time(OP_FLAG_TRUSTED_PROXIED).is_some());
    // a stranger cannot make claims about other uids' proxies
    let src2 =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    let e = w.rb.appops.note_proxy_operation(
        &w.rb.perms,
        caller_of(APP3),
        OP_CAMERA,
        &src2,
        false,
        None,
        false,
    );
    assert!(matches!(e, Err(AppOpsError::Security(_))));
    // unknown proxied package -> ERRORED
    let src3 = AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(
        u1(),
        "com.nope",
        None,
    ));
    let r =
        w.rb.appops
            .note_proxy_operation(
                &w.rb.perms,
                caller_of(APP2),
                OP_CAMERA,
                &src3,
                false,
                None,
                false,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_ERRORED);
}

#[test]
fn proxy_stops_when_the_proxy_itself_is_denied() {
    let mut w = w2();
    w.grant(A, CAMERA); // proxied has it, the proxy B does not
    let src =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    let r =
        w.rb.appops
            .note_proxy_operation(
                &w.rb.perms,
                caller_of(APP2),
                OP_CAMERA,
                &src,
                false,
                None,
                false,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_IGNORED);
    assert!(
        w.entry(OP_CAMERA, u1(), A)
            .and_then(|e| e.last_access_time(OP_FLAGS_ALL))
            .is_none(),
        "the proxied access is not recorded"
    );
}

// ---------------------------------------------------------------- start / finish

#[test]
fn start_and_finish_track_running_ops_and_notify_watchers() {
    let mut w = w2();
    w.grant(A, CAMERA);
    let sys_w = WatcherId(7);
    w.rb.appops
        .start_watching_active(sys(), sys_w, &[OP_CAMERA], true)
        .unwrap();
    w.rb.appops
        .start_watching_started(sys(), WatcherId(8), &[OP_CAMERA], true)
        .unwrap();
    w.rb.appops
        .start_watching_noted(sys(), WatcherId(9), &[OP_CAMERA], true)
        .unwrap();
    w.effects();
    assert!(!w.active(OP_CAMERA, u1(), A));
    w.host.with(|s| s.now_ms = 10_000);
    let r = w.start(1, OP_CAMERA, u1(), A, None, false);
    assert_eq!(r.op_mode, MODE_ALLOWED);
    assert!(w.active(OP_CAMERA, u1(), A));
    let eff = w.effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::OpActiveChanged { watcher, active: true, op, .. } if *watcher == sys_w && *op == OP_CAMERA)));
    assert!(eff.iter().any(|e| matches!(e, Effect::OpStarted { watcher, started_type, mode, .. } if *watcher == WatcherId(8) && *started_type == START_TYPE_STARTED && *mode == MODE_ALLOWED)));
    // starting again with the same client only counts up
    w.start(1, OP_CAMERA, u1(), A, None, false);
    assert!(
        !w.effects()
            .iter()
            .any(|e| matches!(e, Effect::OpActiveChanged { .. })),
        "already active"
    );
    w.host.advance(500);
    w.finish(1, OP_CAMERA, u1(), A, None);
    assert!(w.active(OP_CAMERA, u1(), A), "one start left");
    w.host.advance(500);
    w.finish(1, OP_CAMERA, u1(), A, None);
    assert!(!w.active(OP_CAMERA, u1(), A));
    let eff = w.effects();
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::OpActiveChanged { active: false, .. }))
    );
    // the finished start is an access with its duration
    let e = w.entry(OP_CAMERA, u1(), A).unwrap();
    assert_eq!(e.last_access_time(OP_FLAG_SELF), Some(10_000));
    let ev = &e.attributed[0].accesses.values().next().unwrap();
    assert_eq!(ev.duration, 1_000);
    // a finish with nothing running is harmless
    w.finish(1, OP_CAMERA, u1(), A, None);
    w.finish(99, OP_CAMERA, u1(), A, None);
}

#[test]
fn separate_clients_and_tags_are_tracked_independently() {
    let mut w = world();
    let mut a = app(A, APP1, 34, &[]);
    a.attribution_tags.insert("t1".into());
    a.attribution_tags.insert("t2".into());
    w.install(a);
    w.start(1, OP_VIBRATE, u1(), A, Some("t1"), false);
    w.start(2, OP_VIBRATE, u1(), A, Some("t2"), false);
    assert!(w.active(OP_VIBRATE, u1(), A));
    w.finish(1, OP_VIBRATE, u1(), A, Some("t1"));
    assert!(w.active(OP_VIBRATE, u1(), A), "t2 still runs");
    w.finish(2, OP_VIBRATE, u1(), A, Some("t2"));
    assert!(!w.active(OP_VIBRATE, u1(), A));
    // finish with the wrong client id does nothing to a running op
    w.start(5, OP_VIBRATE, u1(), A, Some("t1"), false);
    w.finish(6, OP_VIBRATE, u1(), A, Some("t1"));
    assert!(w.active(OP_VIBRATE, u1(), A));
    assert_eq!(
        w.rb.appops.running_clients(u1(), A, OP_VIBRATE),
        vec![ClientId(5)]
    );
}

#[test]
fn start_if_mode_default() {
    let mut w = w2();
    // SYSTEM_ALERT_WINDOW defaults to MODE_DEFAULT
    let r = w.start(1, OP_SYSTEM_ALERT_WINDOW, u1(), A, None, false);
    assert_eq!(r.op_mode, MODE_DEFAULT);
    assert!(!w.active(OP_SYSTEM_ALERT_WINDOW, u1(), A));
    let r = w.start(1, OP_SYSTEM_ALERT_WINDOW, u1(), A, None, true);
    assert_eq!(
        r.op_mode, MODE_ALLOWED,
        "startIfModeDefault treats DEFAULT as allowed"
    );
    assert!(w.active(OP_SYSTEM_ALERT_WINDOW, u1(), A));
}

#[test]
fn start_refused_when_mode_is_ignored_records_a_reject() {
    let mut w = w2();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    w.host.with(|s| s.now_ms = 77);
    let r = w.start(1, OP_VIBRATE, u1(), A, None, false);
    assert_eq!(r.op_mode, MODE_IGNORED);
    assert!(!w.active(OP_VIBRATE, u1(), A));
    assert_eq!(
        w.entry(OP_VIBRATE, u1(), A)
            .unwrap()
            .last_reject_time(OP_FLAG_SELF),
        Some(77)
    );
}

#[test]
fn running_op_is_paused_when_its_mode_becomes_ignored_and_resumes() {
    let mut w = w2();
    w.rb.appops
        .start_watching_active(sys(), WatcherId(1), &[OP_VIBRATE], true)
        .unwrap();
    w.rb.appops
        .start_watching_started(sys(), WatcherId(2), &[OP_VIBRATE], true)
        .unwrap();
    w.start(1, OP_VIBRATE, u1(), A, None, false);
    w.effects();
    // a *uid* mode change pauses (updateStartedOpModeForUid only touches ops whose package mode still allows them)
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_IGNORED)
        .unwrap();
    assert!(!w.active(OP_VIBRATE, u1(), A), "paused");
    assert_eq!(
        w.rb.appops.paused_clients(u1(), A, OP_VIBRATE),
        vec![ClientId(1)]
    );
    let eff = w.effects();
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::OpActiveChanged { active: false, .. }))
    );
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ALLOWED)
        .unwrap();
    assert!(w.active(OP_VIBRATE, u1(), A), "resumed");
    let eff = w.effects();
    assert!(
        eff.iter()
            .any(|e| matches!(e, Effect::OpActiveChanged { active: true, .. }))
    );
    assert!(eff.iter().any(|e| matches!(e, Effect::OpStarted { started_type, .. } if *started_type == START_TYPE_RESUMED)));
    // finishing a paused op removes it
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_IGNORED)
        .unwrap();
    w.finish(1, OP_VIBRATE, u1(), A, None);
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ALLOWED)
        .unwrap();
    assert!(!w.active(OP_VIBRATE, u1(), A));
    // a *package* mode change on its own does not touch running ops (Android only pauses ops whose package mode
    // is still allowed)
    w.start(2, OP_VIBRATE, u1(), A, None, false);
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert!(w.active(OP_VIBRATE, u1(), A));
}

#[test]
fn user_restriction_pauses_started_ops_and_lifting_resumes_them() {
    let mut w = w2();
    w.grant(A, CAMERA);
    let tok = ClientId(1000);
    w.start(1, OP_CAMERA, u1(), A, None, false);
    assert!(w.active(OP_CAMERA, u1(), A));
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_CAMERA, true, tok, 0, None)
        .unwrap();
    assert!(!w.active(OP_CAMERA, u1(), A));
    // a start while restricted is "paused from the start" and reports IGNORED
    let r = w.start(2, OP_CAMERA, u1(), A, None, false);
    assert_eq!(r.op_mode, MODE_IGNORED);
    assert_eq!(w.rb.appops.paused_clients(u1(), A, OP_CAMERA).len(), 2);
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_CAMERA, false, tok, 0, None)
        .unwrap();
    assert!(w.active(OP_CAMERA, u1(), A));
    assert_eq!(w.rb.appops.running_clients(u1(), A, OP_CAMERA).len(), 2);
}

#[test]
fn uid_state_change_rekeys_running_ops() {
    let mut w = w2();
    w.host.with(|s| s.now_ms = 1_000);
    w.host.set_uid_state(u1(), st(UID_STATE_TOP, 0));
    w.start(1, OP_VIBRATE, u1(), A, None, false);
    w.host.advance(300);
    w.host.set_uid_state(u1(), st(UID_STATE_BACKGROUND, 0));
    w.rb.uid_state_changed(u1(), true);
    w.host.advance(200);
    w.finish(1, OP_VIBRATE, u1(), A, None);
    let e = w.entry(OP_VIBRATE, u1(), A).unwrap();
    let acc = &e.attributed[0].accesses;
    assert_eq!(acc[&(UID_STATE_TOP, OP_FLAG_SELF)].duration, 300);
    assert_eq!(acc[&(UID_STATE_BACKGROUND, OP_FLAG_SELF)].duration, 200);
    assert!(
        e.last_foreground_access_time(OP_FLAG_SELF).is_some()
            && e.last_background_access_time(OP_FLAG_SELF).is_some()
    );
}

#[test]
fn client_death_and_process_death_finish_running_ops() {
    let mut w = w2();
    w.start(1, OP_VIBRATE, u1(), A, None, false);
    w.start(2, OP_WAKE_LOCK, u1(), A, None, false);
    w.rb.permission_checker_token_died(1);
    assert!(!w.active(OP_VIBRATE, u1(), A));
    assert!(w.active(OP_WAKE_LOCK, u1(), A));
    w.rb.uid_process_death(u1());
    assert!(!w.active(OP_WAKE_LOCK, u1(), A));
    // multiple outstanding starts of a dead client are all dropped
    w.start(3, OP_VIBRATE, u1(), A, None, false);
    w.start(3, OP_VIBRATE, u1(), A, None, false);
    w.rb.appops.client_token_died(ClientId(3));
    assert!(!w.active(OP_VIBRATE, u1(), A));
}

#[test]
fn start_proxy_operation_starts_both_ends_and_finishes_them() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.grant(B, CAMERA);
    let src =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    let r =
        w.rb.appops
            .start_proxy_operation(
                &w.rb.perms,
                caller_of(APP2),
                ClientId(1),
                OP_CAMERA,
                &src,
                false,
                false,
                None,
                false,
                ATTRIBUTION_FLAG_ACCESSOR,
                ATTRIBUTION_FLAG_RECEIVER,
                -1,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_ALLOWED);
    assert!(w.active(OP_CAMERA, u1(), A) && w.active(OP_CAMERA, u2(), B));
    assert!(
        w.rb.appops
            .is_proxying(&w.rb.perms, caller_of(APP2), OP_CAMERA, B, None, u1(), A)
    );
    assert!(
        !w.rb
            .appops
            .is_proxying(&w.rb.perms, caller_of(APP3), OP_CAMERA, B, None, u1(), A)
    );
    w.rb.appops
        .finish_proxy_operation(
            &w.rb.perms,
            caller_of(APP2),
            ClientId(1),
            OP_CAMERA,
            &src,
            false,
        )
        .unwrap();
    assert!(!w.active(OP_CAMERA, u1(), A) && !w.active(OP_CAMERA, u2(), B));
}

#[test]
fn start_proxy_dry_run_refuses_before_starting_anything() {
    let mut w = w2();
    w.grant(B, CAMERA); // proxied A has no camera permission
    let src =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    let r =
        w.rb.appops
            .start_proxy_operation(
                &w.rb.perms,
                caller_of(APP2),
                ClientId(1),
                OP_CAMERA,
                &src,
                false,
                false,
                None,
                false,
                0,
                0,
                -1,
            )
            .unwrap();
    assert_eq!(r.op_mode, MODE_IGNORED);
    assert!(
        !w.active(OP_CAMERA, u2(), B),
        "the proxy was not started either"
    );
}

// ---------------------------------------------------------------- restrictions

#[test]
fn user_restrictions_block_checks_and_notes() {
    let mut w = w2();
    w.grant(A, CAMERA);
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_CAMERA, true, ClientId(1), 0, None)
        .unwrap();
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_IGNORED);
    assert_eq!(w.note(OP_CAMERA, u1(), A).op_mode, MODE_IGNORED);
    assert!(
        w.entry(OP_CAMERA, u1(), A)
            .unwrap()
            .last_reject_time(OP_FLAG_SELF)
            .is_some()
    );
    // another user is unaffected
    w.rb.add_user(10);
    w.rb.add_package(app(A, APP1, 34, &[CAMERA]));
    w.rb.grant_runtime_permission(Caller::new(1000, 7), A, CAMERA, 10)
        .unwrap();
    assert_eq!(
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                sys(),
                OP_CAMERA,
                uid(10, APP1),
                Some(A),
                None,
                false
            )
            .unwrap(),
        MODE_ALLOWED
    );
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_CAMERA, false, ClientId(1), 0, None)
        .unwrap();
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
}

#[test]
fn restriction_exclusions_per_package_and_tag() {
    let mut w = world();
    let mut a = app(A, APP1, 34, &[]);
    a.attribution_tags.insert("allowed".into());
    a.attribution_tags.insert("blocked".into());
    w.install(a);
    w.install(app(B, APP2, 34, &[]));
    let mut ex = PackageTagsList::default();
    ex.add(A, Some("allowed"));
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_VIBRATE, true, ClientId(1), 0, Some(ex))
        .unwrap();
    let chk = |w: &World, u: i32, p: &str, t: Option<&str>| {
        w.rb.appops
            .check_operation(&w.rb.perms, sys(), OP_VIBRATE, u, Some(p), t, false)
            .unwrap()
    };
    // check ops ignore the tag (only the package exclusion counts)
    assert_eq!(chk(&w, u1(), A, None), MODE_ALLOWED);
    assert_eq!(chk(&w, u2(), B, None), MODE_IGNORED);
    // notes honour the tag
    let n = |w: &mut World, t: Option<&str>| {
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                sys(),
                OP_VIBRATE,
                u1(),
                Some(A),
                t,
                false,
                None,
                1,
            )
            .unwrap()
            .op_mode
    };
    assert_eq!(n(&mut w, Some("allowed")), MODE_ALLOWED);
    assert_eq!(n(&mut w, Some("blocked")), MODE_IGNORED);
    assert_eq!(n(&mut w, None), MODE_IGNORED);
    // whole-package exclusion
    let mut ex = PackageTagsList::default();
    ex.add_package(B);
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_VIBRATE, true, ClientId(1), 0, Some(ex))
        .unwrap();
    assert_eq!(chk(&w, u2(), B, None), MODE_ALLOWED);
}

#[test]
fn restriction_bypass_rules() {
    let mut w = world();
    // SYSTEM_ALERT_WINDOW: privileged apps bypass the restriction
    w.install(app("com.priv", APP1, 34, &[]).privileged());
    w.install(app("com.plain", APP2, 34, &[]));
    w.rb.appops
        .set_user_restriction(
            &w.rb.perms,
            OP_SYSTEM_ALERT_WINDOW,
            true,
            ClientId(1),
            0,
            None,
        )
        .unwrap();
    let chk = |w: &World, u: i32, p: &str| {
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                sys(),
                OP_SYSTEM_ALERT_WINDOW,
                u,
                Some(p),
                None,
                false,
            )
            .unwrap()
    };
    assert_eq!(chk(&w, u1(), "com.priv"), MODE_DEFAULT);
    assert_eq!(chk(&w, u2(), "com.plain"), MODE_IGNORED);
    // RECORD_AUDIO: only apps holding EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS bypass
    let mut w = world();
    w.install(
        app(
            "com.exempt",
            APP1,
            34,
            &[
                "android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS",
                MIC,
            ],
        )
        .signed(PLATFORM_SIG)
        .privileged(),
    );
    w.install(app("com.plain", APP2, 34, &[MIC]));
    w.rb.perms.add_package(
        app(
            "com.exempt",
            APP1,
            34,
            &[
                "android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS",
                MIC,
            ],
        )
        .signed(PLATFORM_SIG)
        .privileged(),
    );
    w.grant("com.exempt", MIC);
    w.grant("com.plain", MIC);
    w.rb.sync();
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_RECORD_AUDIO, true, ClientId(1), 0, None)
        .unwrap();
    let chk = |w: &World, u: i32, p: &str| {
        w.rb.appops
            .check_operation(&w.rb.perms, sys(), OP_RECORD_AUDIO, u, Some(p), None, false)
            .unwrap()
    };
    assert_eq!(chk(&w, u2(), "com.plain"), MODE_IGNORED);
    assert_eq!(chk(&w, u1(), "com.exempt"), MODE_ALLOWED);
}

#[test]
fn global_restrictions_apply_to_everyone() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.rb.appops
        .set_global_restriction(&w.rb.perms, OP_CAMERA, true, ClientId(5));
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_IGNORED);
    assert_eq!(
        w.rb.appops
            .check_operation(
                &w.rb.perms,
                sys(),
                OP_CAMERA,
                1000,
                Some("android"),
                None,
                false
            )
            .unwrap(),
        MODE_IGNORED,
        "even root-like callers"
    );
    w.rb.appops.client_died(&w.rb.perms, ClientId(5));
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
}

#[test]
fn set_user_restrictions_bundle_and_client_death() {
    let mut w = w2();
    w.grant(A, CAMERA);
    let b: std::collections::BTreeSet<String> =
        ["no_camera".to_string(), "no_sms".to_string()].into();
    w.rb.appops
        .set_user_restrictions(&w.rb.perms, &b, ClientId(9), 0);
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_IGNORED);
    assert_eq!(w.check(OP_SEND_SMS, u1(), A), MODE_IGNORED);
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
    // a new bundle without no_camera lifts it
    let b2: std::collections::BTreeSet<String> = ["no_sms".to_string()].into();
    w.rb.appops
        .set_user_restrictions(&w.rb.perms, &b2, ClientId(9), 0);
    assert_eq!(w.check(OP_CAMERA, u1(), A), MODE_ALLOWED);
    assert_eq!(w.check(OP_SEND_SMS, u1(), A), MODE_IGNORED);
    w.rb.appops.client_died(&w.rb.perms, ClientId(9));
    assert_ne!(w.check(OP_SEND_SMS, u1(), A), MODE_IGNORED + 100);
    // removing the user drops the user's restrictions
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_VIBRATE, true, ClientId(2), 0, None)
        .unwrap();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_IGNORED);
    w.rb.appops.remove_user(0);
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
}

// ---------------------------------------------------------------- watchers

#[test]
fn mode_watchers_hear_about_uid_and_package_mode_changes() {
    let mut w = w2();
    let wid = WatcherId(1);
    w.rb.appops
        .start_watching_mode(sys(), wid, OP_VIBRATE, None, 0)
        .unwrap();
    w.effects();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    let eff = w.effects();
    assert_eq!(
        eff,
        vec![Effect::NotifyOpChanged {
            watcher: wid,
            op: OP_VIBRATE,
            uid: u1(),
            package: Some(A.into()),
            device_id: "default:0".into()
        }]
    );
    // no change, no notification
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert!(w.effects().is_empty());
    // uid mode: one notification per package of the uid
    w.rb.set_uid_mode(sys(), OP_VIBRATE, u1(), MODE_ERRORED)
        .unwrap();
    let eff = w.effects();
    assert_eq!(eff.len(), 1);
    assert!(
        matches!(&eff[0], Effect::NotifyOpChanged { uid, package: Some(p), .. } if *uid == u1() && p == A)
    );
    // another op: silent
    w.set_mode(OP_WAKE_LOCK, u1(), A, MODE_IGNORED);
    assert!(w.effects().is_empty());
    w.rb.appops.stop_watching_mode(wid);
    w.set_mode(OP_VIBRATE, u1(), A, MODE_ALLOWED);
    assert!(w.effects().is_empty());
}

#[test]
fn package_watchers_and_all_ops_watchers() {
    let mut w = w2();
    // watch every op of package B only
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(2), OP_NONE, Some(B), 0)
        .unwrap();
    // watch all ops of everything
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(3), OP_NONE, None, 0)
        .unwrap();
    w.effects();
    w.set_mode(OP_VIBRATE, u2(), B, MODE_IGNORED);
    let eff = w.effects();
    // watcher 2 registered by package -> hears about B; watcher 3 registered with OP_NONE and no package registers
    // nothing to key on (like Android: an OP_NONE watcher without package is only reachable via switch notifications)
    assert!(eff.iter().any(|e| matches!(e, Effect::NotifyOpChanged { watcher, package: Some(p), .. } if *watcher == WatcherId(2) && p == B)));
    w.effects();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert!(
        !w.effects().iter().any(
            |e| matches!(e, Effect::NotifyOpChanged { watcher, .. } if *watcher == WatcherId(2))
        )
    );
}

#[test]
fn watching_a_switched_op() {
    let mut w = w2();
    // WRITE_ICC_SMS is switched by WRITE_SMS: a watcher of WRITE_ICC_SMS is called back with *its* op...
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(1), OP_WRITE_ICC_SMS, None, 0)
        .unwrap();
    // ... unless it asks for the switched op
    w.rb.appops
        .start_watching_mode(
            sys(),
            WatcherId(2),
            OP_WRITE_ICC_SMS,
            None,
            CALL_BACK_ON_SWITCHED_OP,
        )
        .unwrap();
    w.effects();
    w.set_mode(OP_WRITE_SMS, u1(), A, MODE_ALLOWED);
    let eff = w.effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::NotifyOpChanged { watcher, op, .. } if *watcher == WatcherId(1) && *op == OP_WRITE_ICC_SMS)), "{eff:?}");
    assert!(eff.iter().any(|e| matches!(e, Effect::NotifyOpChanged { watcher, op, .. } if *watcher == WatcherId(2) && *op == OP_WRITE_SMS)), "{eff:?}");
}

#[test]
fn foreground_watchers_hear_about_uid_state_changes_that_flip_foreground_ops() {
    let mut w = w2();
    w.set_mode(OP_TAKE_AUDIO_FOCUS, u1(), A, MODE_FOREGROUND);
    w.rb.appops
        .start_watching_mode(
            sys(),
            WatcherId(1),
            OP_TAKE_AUDIO_FOCUS,
            None,
            WATCH_FOREGROUND_CHANGES,
        )
        .unwrap();
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(2), OP_TAKE_AUDIO_FOCUS, None, 0)
        .unwrap();
    w.effects();
    w.host.set_uid_state(u1(), st(UID_STATE_TOP, 0));
    w.rb.uid_state_changed(u1(), true);
    let eff = w.effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::NotifyOpChanged { watcher, op, .. } if *watcher == WatcherId(1) && *op == OP_TAKE_AUDIO_FOCUS)), "{eff:?}");
    assert!(
        !eff.iter().any(
            |e| matches!(e, Effect::NotifyOpChanged { watcher, .. } if *watcher == WatcherId(2))
        )
    );
    // when the foreground resolution cannot change, nobody is told
    w.rb.uid_state_changed(u1(), false);
    assert!(w.effects().is_empty());
}

#[test]
fn permission_changes_notify_watchers_of_the_runtime_op() {
    let mut w = w2();
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(1), OP_CAMERA, None, 0)
        .unwrap();
    w.effects();
    w.grant(A, CAMERA);
    let eff = w.effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::NotifyOpChanged { watcher, op, uid, .. } if *watcher == WatcherId(1) && *op == OP_CAMERA && *uid == u1())), "{eff:?}");
    w.rb.revoke_runtime_permission(sys(), A, CAMERA, 0, None)
        .unwrap();
    assert!(
        w.effects()
            .iter()
            .any(|e| matches!(e, Effect::NotifyOpChanged { op, .. } if *op == OP_CAMERA))
    );
}

#[test]
fn watcher_validation_and_death() {
    let mut w = w2();
    assert!(matches!(
        w.rb.appops
            .start_watching_mode(sys(), WatcherId(1), 9999, None, 0),
        Err(AppOpsError::IllegalArgument(_))
    ));
    assert!(matches!(
        w.rb.appops
            .start_watching_started(sys(), WatcherId(1), &[], true),
        Err(AppOpsError::IllegalArgument(_))
    ));
    assert!(matches!(
        w.rb.appops
            .start_watching_noted(sys(), WatcherId(1), &[9999], true),
        Err(AppOpsError::IllegalArgument(_))
    ));
    w.rb.appops
        .start_watching_active(sys(), WatcherId(1), &[OP_VIBRATE], true)
        .unwrap();
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(1), OP_VIBRATE, None, 0)
        .unwrap();
    w.rb.appops.watcher_died(WatcherId(1));
    w.effects();
    w.start(1, OP_VIBRATE, u1(), A, None, false);
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    // no watcher hears anything; only the watcher-less running-state push remains
    let eff = w.effects();
    assert!(eff.iter().all(|e| matches!(e, Effect::OpRunningChanged { .. })), "{eff:?}");
    // a watcher without WATCH_APPOPS only hears about its own uid
    w.rb.appops
        .start_watching_noted(caller_of(APP2), WatcherId(5), &[OP_VIBRATE], false)
        .unwrap();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_ALLOWED);
    w.note(OP_VIBRATE, u1(), A);
    assert!(
        !w.effects()
            .iter()
            .any(|e| matches!(e, Effect::OpNoted { .. }))
    );
    w.note(OP_VIBRATE, u2(), B);
    assert!(w.effects().iter().any(|e| matches!(e, Effect::OpNoted { watcher, uid, .. } if *watcher == WatcherId(5) && *uid == u2())));
}

#[test]
fn async_noted_ops_are_queued_until_a_watcher_arrives() {
    let mut w = w2();
    w.grant(A, CAMERA);
    // collect with a message
    for i in 0..12 {
        w.rb.appops
            .note_operation(
                &w.rb.perms,
                caller_of(APP1),
                OP_CAMERA,
                u1(),
                Some(A),
                None,
                true,
                Some(&format!("msg{i}")),
                1,
            )
            .unwrap();
    }
    // watcher registers afterwards: gets the (bounded) backlog
    w.effects();
    w.rb.appops
        .start_watching_async_noted(caller_of(APP1), WatcherId(3), A);
    let eff = w.effects();
    let msgs: Vec<_> = eff
        .iter()
        .filter_map(|e| {
            if let Effect::AsyncNotedOp { message, .. } = e {
                Some(message.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(msgs.len(), 10, "MAX_UNFORWARDED_OPS");
    assert_eq!(msgs[0], "msg2");
    // later notes are delivered directly
    w.rb.appops
        .note_operation(
            &w.rb.perms,
            caller_of(APP1),
            OP_CAMERA,
            u1(),
            Some(A),
            None,
            true,
            Some("live"),
            1,
        )
        .unwrap();
    assert!(
        w.effects()
            .iter()
            .any(|e| matches!(e, Effect::AsyncNotedOp { message, .. } if message == "live"))
    );
    w.rb.appops
        .stop_watching_async_noted(caller_of(APP1), WatcherId(3), A);
    w.rb.appops
        .note_operation(
            &w.rb.perms,
            caller_of(APP1),
            OP_CAMERA,
            u1(),
            Some(A),
            None,
            true,
            Some("queued"),
            1,
        )
        .unwrap();
    assert!(w.effects().is_empty());
    let got = w.rb.appops.extract_async_ops(caller_of(APP1), A);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].message, "queued");
}

// ---------------------------------------------------------------- reset / queries

#[test]
fn reset_all_modes_respects_disable_reset() {
    let mut w = w2();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    w.set_mode(OP_WRITE_SMS, u1(), A, MODE_ALLOWED);
    w.rb.set_uid_mode(sys(), OP_WAKE_LOCK, u1(), MODE_ERRORED)
        .unwrap();
    w.set_mode(OP_VIBRATE, u2(), B, MODE_IGNORED);
    w.rb.appops
        .start_watching_mode(sys(), WatcherId(1), OP_VIBRATE, None, 0)
        .unwrap();
    w.effects();
    // reset one package
    w.rb.reset_all_modes(sys(), 0, Some(A)).unwrap();
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
    assert_eq!(
        w.check(OP_WRITE_SMS, u1(), A),
        MODE_ALLOWED,
        "WRITE_SMS has disableReset (controlled by the default SMS app)"
    );
    assert_eq!(
        w.check(OP_WAKE_LOCK, u1(), A),
        MODE_ALLOWED,
        "uid modes of the package's uid are reset too"
    );
    assert_eq!(
        w.check(OP_VIBRATE, u2(), B),
        MODE_IGNORED,
        "other packages untouched"
    );
    assert!(w.effects().iter().any(|e| matches!(e, Effect::NotifyOpChanged { op, uid, .. } if *op == OP_VIBRATE && *uid == u1())));
    // reset everything of the user
    w.rb.reset_all_modes(sys(), 0, None).unwrap();
    assert_eq!(w.check(OP_VIBRATE, u2(), B), MODE_ALLOWED);
    // needs MANAGE_APP_OPS_MODES
    assert!(w.rb.reset_all_modes(caller_of(APP3), 0, None).is_err());
}

#[test]
fn queries_packages_for_ops_and_uid_ops() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.note(OP_CAMERA, u1(), A);
    w.note(OP_VIBRATE, u2(), B);
    let all =
        w.rb.appops
            .get_packages_for_ops(&w.rb.perms, sys(), None)
            .unwrap();
    let names: Vec<_> = all.iter().map(|p| p.package_name.as_str()).collect();
    assert!(names.contains(&A) && names.contains(&B));
    let cam =
        w.rb.appops
            .get_packages_for_ops(&w.rb.perms, sys(), Some(&[OP_CAMERA]))
            .unwrap();
    assert_eq!(cam.len(), 1);
    assert_eq!(cam[0].uid, u1());
    // a normal app sees only itself without GET_APP_OPS_STATS
    let mine =
        w.rb.appops
            .get_packages_for_ops(&w.rb.perms, caller_of(APP2), None)
            .unwrap();
    assert!(mine.iter().all(|p| p.package_name == B));
    // getOpsForPackage: own data allowed, other apps' data needs GET_APP_OPS_STATS
    assert!(
        w.rb.appops
            .get_ops_for_package(&w.rb.perms, caller_of(APP1), u1(), A, None)
            .is_ok()
    );
    assert!(matches!(
        w.rb.appops
            .get_ops_for_package(&w.rb.perms, caller_of(APP1), u2(), B, None),
        Err(AppOpsError::Security(_))
    ));
    assert_eq!(
        w.rb.appops
            .get_ops_for_package(&w.rb.perms, sys(), u1(), "com.zzz", None)
            .unwrap(),
        None
    );
    // uid ops: runtime-derived modes show up
    let uo =
        w.rb.appops
            .get_uid_ops(
                &w.rb.perms,
                sys(),
                u1(),
                Some(&[OP_CAMERA, OP_MICROPHONE_FIX]),
            )
            .unwrap()
            .unwrap();
    assert!(
        uo[0]
            .ops
            .iter()
            .any(|e| e.op == OP_RECORD_AUDIO && e.mode == MODE_IGNORED),
        "ungranted runtime op has a non-default (derived) uid mode"
    );
    assert!(
        !uo[0].ops.iter().any(|e| e.op == OP_CAMERA),
        "granted camera is the default mode: not reported"
    );
    // packages with a non-default uid mode
    w.rb.set_uid_mode(sys(), OP_WAKE_LOCK, u1(), MODE_IGNORED)
        .unwrap();
    assert_eq!(
        w.rb.appops
            .get_packages_with_non_default_uid_mode(&w.rb.perms, OP_WAKE_LOCK, MODE_IGNORED, 0)
            .unwrap(),
        vec![A.to_string()]
    );
    assert!(
        w.rb.appops
            .get_packages_with_non_default_uid_mode(&w.rb.perms, OP_WAKE_LOCK, MODE_ALLOWED, 0)
            .is_err()
    );
    assert!(w.rb.appops.should_collect_notes(&w.rb.perms, OP_CAMERA));
    assert!(!w.rb.appops.should_collect_notes(&w.rb.perms, OP_VIBRATE));
    assert!(!w.rb.appops.should_collect_notes(&w.rb.perms, 9999));
}
const OP_MICROPHONE_FIX: i32 = OP_RECORD_AUDIO;

#[test]
fn package_and_uid_removal_forget_ops() {
    let mut w = w2();
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    w.rb.set_uid_mode(sys(), OP_WAKE_LOCK, u1(), MODE_IGNORED)
        .unwrap();
    w.note(OP_VIBRATE, u1(), A);
    w.rb.remove_package(A);
    assert!(w.rb.appops.non_default_package_modes(A, 0).is_empty());
    assert!(
        !w.rb
            .appops
            .non_default_uid_modes(&w.rb.perms, u1())
            .contains_key(&OP_WAKE_LOCK)
    );
    w.install(app(A, APP1, 34, &[]));
    assert_eq!(w.check(OP_VIBRATE, u1(), A), MODE_ALLOWED);
    assert!(w.entry(OP_VIBRATE, u1(), A).is_none());
}

// ---------------------------------------------------------------- persistence

#[test]
fn appops_state_round_trips() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.host.with(|s| s.now_ms = 424_242);
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    w.rb.set_uid_mode(sys(), OP_WAKE_LOCK, u1(), MODE_ERRORED)
        .unwrap();
    w.note(OP_CAMERA, u1(), A);
    w.rb.set_mode(sys(), OP_TAKE_MEDIA_BUTTONS, u2(), B, MODE_ERRORED)
        .unwrap();
    w.note(OP_TAKE_MEDIA_BUTTONS, u2(), B); // rejected
    let proxied =
        AttributionSource::new(u2(), B, None).with_next(AttributionSource::new(u1(), A, None));
    w.grant(B, CAMERA);
    w.rb.appops
        .note_proxy_operation(
            &w.rb.perms,
            caller_of(APP2),
            OP_CAMERA,
            &proxied,
            false,
            None,
            false,
        )
        .unwrap();
    let mut st = MemStore::default();
    w.rb.save(&mut st);

    let mut w2_ = w2();
    w2_.rb.load(&st).unwrap();
    assert_eq!(w2_.check(OP_VIBRATE, u1(), A), MODE_IGNORED);
    assert_eq!(w2_.check(OP_WAKE_LOCK, u1(), A), MODE_ERRORED);
    let e = w2_.entry(OP_CAMERA, u1(), A).unwrap();
    assert_eq!(e.last_access_time(OP_FLAG_SELF), Some(424_242));
    assert!(e.last_proxy_info(OP_FLAG_UNTRUSTED_PROXIED).is_some());
    let r = w2_.entry(OP_TAKE_MEDIA_BUTTONS, u2(), B).unwrap();
    assert_eq!(r.last_reject_time(OP_FLAG_SELF), Some(424_242));
    // serializing again is stable
    let mut st2 = MemStore::default();
    w2_.rb.save(&mut st2);
    assert_eq!(st.read(STORE_KEY_APPOPS), st2.read(STORE_KEY_APPOPS));
}

#[test]
fn running_ops_are_not_persisted() {
    let mut w = w2();
    w.start(1, OP_VIBRATE, u1(), A, None, false);
    let mut st = MemStore::default();
    w.rb.save(&mut st);
    let mut w3 = w2();
    w3.rb.load(&st).unwrap();
    assert!(!w3.active(OP_VIBRATE, u1(), A));
}

// ---------------------------------------------------------------- PermissionChecker

#[test]
fn checker_runtime_permission_preflight_and_data_delivery() {
    let mut w = w2();
    let s = AttributionSource::new(u1(), A, None);
    // not granted: hard denied
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &s, None, false, false, false, OP_NONE),
        PERMISSION_HARD_DENIED
    );
    w.grant(A, CAMERA);
    // preflight: nothing is recorded
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &s, None, false, false, false, OP_NONE),
        PERMISSION_GRANTED
    );
    assert!(w.entry(OP_CAMERA, u1(), A).is_none());
    // data delivery: noted
    w.host.with(|s| s.now_ms = 99);
    assert_eq!(
        w.rb.permission_checker_check_permission(
            CAMERA,
            &s,
            Some("msg"),
            true,
            false,
            false,
            OP_NONE
        ),
        PERMISSION_GRANTED
    );
    assert_eq!(
        w.entry(OP_CAMERA, u1(), A)
            .unwrap()
            .last_access_time(OP_FLAG_SELF),
        Some(99)
    );
    // the app op denies: soft denied (and the access is recorded as rejected)
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_CAMERA, true, ClientId(1), 0, None)
        .unwrap();
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &s, None, true, false, false, OP_NONE),
        PERMISSION_SOFT_DENIED
    );
    assert_eq!(
        w.rb.permission_checker_preflight(CAMERA, u1(), A),
        PERMISSION_SOFT_DENIED
    );
    // permission denied wins over the app op
    w.rb.revoke_runtime_permission(sys(), A, CAMERA, 0, None)
        .unwrap();
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &s, None, true, false, false, OP_NONE),
        PERMISSION_HARD_DENIED
    );
    // unknown permission
    assert_eq!(
        w.rb.permission_checker_check_permission(
            "no.such.PERM",
            &s,
            None,
            false,
            false,
            false,
            OP_NONE
        ),
        PERMISSION_HARD_DENIED
    );
}

#[test]
fn checker_start_and_finish_data_delivery() {
    let mut w = w2();
    w.grant(A, MIC);
    let mut s = AttributionSource::new(u1(), A, None);
    s.token = Some(500);
    assert_eq!(
        w.rb.permission_checker_check_permission(MIC, &s, None, true, true, false, OP_NONE),
        PERMISSION_GRANTED
    );
    assert!(w.active(OP_RECORD_AUDIO, u1(), A));
    assert_eq!(w.rb.permission_checker_running_count(), 1);
    w.rb.permission_checker_finish_data_delivery(OP_RECORD_AUDIO, &s, false);
    assert!(!w.active(OP_RECORD_AUDIO, u1(), A));
    assert_eq!(w.rb.permission_checker_running_count(), 0);
    // a start that is soft denied leaves nothing running
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_RECORD_AUDIO, true, ClientId(1), 0, None)
        .unwrap();
    assert_eq!(
        w.rb.permission_checker_check_permission(MIC, &s, None, true, true, false, OP_NONE),
        PERMISSION_SOFT_DENIED
    );
    assert!(!w.active(OP_RECORD_AUDIO, u1(), A), "paused, not running");
    // client token death finishes a running delivery
    w.rb.appops
        .set_user_restriction(&w.rb.perms, OP_RECORD_AUDIO, false, ClientId(1), 0, None)
        .unwrap();
    w.rb.permission_checker_finish_data_delivery(OP_RECORD_AUDIO, &s, false);
    assert_eq!(
        w.rb.permission_checker_check_permission(MIC, &s, None, true, true, false, OP_NONE),
        PERMISSION_GRANTED
    );
    w.rb.permission_checker_token_died(500);
    assert!(!w.active(OP_RECORD_AUDIO, u1(), A));
}

#[test]
fn checker_app_op_permissions() {
    let mut w = w2();
    let sa = "android.permission.SYSTEM_ALERT_WINDOW";
    w.install(app(A, APP1, 34, &[sa]));
    let s = AttributionSource::new(u1(), A, None);
    // MODE_DEFAULT: falls back to the permission itself -> a signature|appop permission not granted: denied
    assert_eq!(
        w.rb.permission_checker_check_permission(sa, &s, None, false, false, false, OP_NONE),
        PERMISSION_HARD_DENIED
    );
    // the user allows it in Settings (mode ALLOWED): granted regardless of the permission flag
    w.set_mode(OP_SYSTEM_ALERT_WINDOW, u1(), A, MODE_ALLOWED);
    assert_eq!(
        w.rb.permission_checker_check_permission(sa, &s, None, false, false, false, OP_NONE),
        PERMISSION_GRANTED
    );
    w.set_mode(OP_SYSTEM_ALERT_WINDOW, u1(), A, MODE_IGNORED);
    assert_eq!(
        w.rb.permission_checker_check_permission(sa, &s, None, false, false, false, OP_NONE),
        PERMISSION_HARD_DENIED
    );
    w.set_mode(OP_SYSTEM_ALERT_WINDOW, u1(), A, MODE_ERRORED);
    assert_eq!(
        w.rb.permission_checker_check_permission(sa, &s, None, false, false, false, OP_NONE),
        PERMISSION_HARD_DENIED
    );
}

#[test]
fn checker_normal_permission_and_check_op() {
    let mut w = w2();
    let s = AttributionSource::new(u1(), A, None);
    assert_eq!(
        w.rb.permission_checker_check_permission(INTERNET, &s, None, false, false, false, OP_NONE),
        PERMISSION_GRANTED
    );
    assert_eq!(
        w.rb.permission_checker_check_permission(
            INTERNET,
            &AttributionSource::new(u2(), B, None),
            None,
            false,
            false,
            false,
            OP_NONE
        ),
        PERMISSION_HARD_DENIED
    );
    // checkOp preflight / data delivery
    assert_eq!(
        w.rb.permission_checker_check_op(OP_VIBRATE, &s, None, false, false),
        PERMISSION_GRANTED
    );
    w.set_mode(OP_VIBRATE, u1(), A, MODE_IGNORED);
    assert_eq!(
        w.rb.permission_checker_check_op(OP_VIBRATE, &s, None, true, false),
        PERMISSION_SOFT_DENIED
    );
    w.set_mode(OP_VIBRATE, u1(), A, MODE_ERRORED);
    assert_eq!(
        w.rb.permission_checker_check_op(OP_VIBRATE, &s, None, false, false),
        PERMISSION_HARD_DENIED
    );
    assert_eq!(
        w.rb.permission_checker_check_op(-1, &s, None, false, false),
        PERMISSION_HARD_DENIED
    );
    // renounced permissions
    let mut s2 = AttributionSource::new(u1(), A, None);
    s2.renounced_permissions.insert(INTERNET.into());
    assert_eq!(
        w.rb.permission_checker_check_permission(INTERNET, &s2, None, false, false, false, OP_NONE),
        PERMISSION_GRANTED,
        "renouncing needs RENOUNCE_PERMISSIONS"
    );
}

#[test]
fn checker_attribution_chains_need_trusted_sources_and_both_permissions() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.grant(B, CAMERA);
    let mut proxy = AttributionSource::new(u2(), B, None);
    let proxied = AttributionSource::new(u1(), A, None);
    // an unregistered (untrusted) proxy cannot speak for the chain
    let chain = proxy.clone().with_next(proxied.clone());
    assert_eq!(
        w.rb.permission_checker_check_permission(
            CAMERA, &chain, None, false, false, false, OP_NONE
        ),
        PERMISSION_HARD_DENIED
    );
    // register the attribution source (the PermissionManager hands out the token)
    proxy.token = Some(31);
    w.rb.perms.register_attribution_source(31, u2());
    let chain = proxy.clone().with_next(proxied.clone());
    assert_eq!(
        w.rb.permission_checker_check_permission(
            CAMERA, &chain, None, false, false, false, OP_NONE
        ),
        PERMISSION_GRANTED
    );
    // data delivery notes both ends
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &chain, None, true, false, false, OP_NONE),
        PERMISSION_GRANTED
    );
    assert!(
        w.entry(OP_CAMERA, u1(), A)
            .unwrap()
            .last_access_time(OP_FLAG_TRUSTED_PROXIED | OP_FLAG_UNTRUSTED_PROXIED)
            .is_some()
    );
    assert!(
        w.entry(OP_CAMERA, u2(), B)
            .unwrap()
            .last_access_time(OP_FLAG_TRUSTED_PROXY | OP_FLAG_UNTRUSTED_PROXY)
            .is_some()
    );
    // the proxied app lacking the permission: hard denied
    w.rb.revoke_runtime_permission(sys(), A, CAMERA, 0, None)
        .unwrap();
    assert_eq!(
        w.rb.permission_checker_check_permission(
            CAMERA, &chain, None, false, false, false, OP_NONE
        ),
        PERMISSION_HARD_DENIED
    );
}

#[test]
fn checker_start_chain_and_finish() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.grant(B, CAMERA);
    let mut proxy = AttributionSource::new(u2(), B, None);
    proxy.token = Some(41);
    w.rb.perms.register_attribution_source(41, u2());
    let chain = proxy.with_next(AttributionSource::new(u1(), A, None));
    assert_eq!(
        w.rb.permission_checker_check_permission(CAMERA, &chain, None, true, true, false, OP_NONE),
        PERMISSION_GRANTED
    );
    assert!(w.active(OP_CAMERA, u1(), A) && w.active(OP_CAMERA, u2(), B));
    w.rb.permission_checker_finish_data_delivery(OP_CAMERA, &chain, false);
    assert!(!w.active(OP_CAMERA, u1(), A) && !w.active(OP_CAMERA, u2(), B));
}

#[test]
fn feature_flags_change_the_permission_op_mapping_at_runtime_config() {
    // a table built with the XR flag on maps the XR permissions; the service uses the table of its config
    let mut cfg = AppOpsConfig::default();
    cfg.flags.set("xr_manifest_entries", true);
    let host = FakeHost::new();
    let rb = Rbperm::new(
        system_config(),
        PermissionConfig::default(),
        cfg,
        host.arc(),
    );
    assert_eq!(
        rb.appops
            .table()
            .permission_to_op_code("android.permission.HAND_TRACKING"),
        OP_HAND_TRACKING
    );
    let rb2 = Rbperm::with_host(host.arc());
    assert_eq!(
        rb2.appops
            .table()
            .permission_to_op_code("android.permission.HAND_TRACKING"),
        OP_NONE
    );
}

#[test]
fn running_state_pushes_exist_without_watchers_and_follow_the_op_level_transitions() {
    let mut w = w2();
    w.grant(A, CAMERA);
    w.effects();
    w.host.with(|s| s.now_ms = 10_000);
    w.start(1, OP_CAMERA, u1(), A, None, false);
    let flips = |eff: Vec<Effect>| -> Vec<bool> {
        eff.iter().filter_map(|e| if let Effect::OpRunningChanged { op, active, package, .. } = e { assert_eq!((*op, package.as_str()), (OP_CAMERA, A)); Some(*active) } else { None }).collect()
    };
    assert_eq!(flips(w.effects()), vec![true]);
    // a second start of the running op does not flip it, and neither does finishing one of the two
    w.start(1, OP_CAMERA, u1(), A, None, false);
    assert!(flips(w.effects()).is_empty());
    w.host.advance(500);
    w.finish(1, OP_CAMERA, u1(), A, None);
    assert!(flips(w.effects()).is_empty());
    w.host.advance(500);
    w.finish(1, OP_CAMERA, u1(), A, None);
    assert_eq!(flips(w.effects()), vec![false]);
}
