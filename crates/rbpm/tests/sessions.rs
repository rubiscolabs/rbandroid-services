//! `PackageInstaller` sessions end to end: create, write, commit, status codes, user confirmation.

use rbpm::consts::*;
use rbpm::host::*;
use rbpm::installer::*;
use rbpm::testing::*;
use rbpm::{Caller, PmError};

fn p(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

/// An env with an installer app that holds INSTALL_PACKAGES (a "store"), and one that does not.
fn env() -> (TestEnv, Caller, Caller) {
    let mut e = TestEnv::new();
    e.boot();
    let store = e.must_install(&p("com.store").build());
    let plain = e.must_install(&p("com.plain").build());
    e.host.grant_uid_permission(store.uid, "android.permission.INSTALL_PACKAGES");
    (e, Caller::new(store.uid), Caller::new(plain.uid))
}

fn status_of(e: &TestEnv, sender: IntentSenderId) -> Vec<StatusIntent> {
    e.host.statuses().into_iter().filter(|(s, _)| *s == sender).map(|(_, i)| i).collect()
}

#[test]
fn privileged_installer_installs_silently() {
    let (mut e, store, _) = env();
    e.host.clear();
    let pkg = p("com.example.app").version(3).build();
    let (id, sender) = e.session_install(store.uid, "com.store", &pkg, &[], SessionParams::full()).unwrap();
    let st = status_of(&e, sender);
    assert_eq!(st.len(), 1, "{:?}", e.host.effects());
    assert_eq!(st[0].status, STATUS_SUCCESS);
    assert_eq!(st[0].message.as_deref(), Some("INSTALL_SUCCEEDED"));
    assert_eq!(st[0].package_name.as_deref(), Some("com.example.app"));
    assert_eq!(st[0].session_id, id);
    assert_eq!(st[0].legacy_status, INSTALL_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.app", 0, 0).is_some());
    // the installer of record is the store
    let src = e.pm.get_install_source_info(Caller::system(), "com.example.app", 0).unwrap();
    assert_eq!(src.installing_package_name.as_deref(), Some("com.store"));
    assert_eq!(src.initiating_package_name.as_deref(), Some("com.store"));
    // session callbacks: created, active, progress, finished(success); and the session is gone
    let ev: Vec<SessionEvent> = e.host.effects().into_iter().filter_map(|f| if let Effect::Session(s) = f { Some(s) } else { None }).collect();
    assert_eq!(ev.first(), Some(&SessionEvent::Created(id)));
    assert_eq!(ev.last(), Some(&SessionEvent::Finished(id, true)));
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::ProgressChanged(i, p) if *i == id && (*p - 1.0).abs() < 1e-6)));
    assert!(e.pm.get_session_info(store, id).is_none());
    assert!(!e.fs.exists(&format!("/data/app/vmdl{id}.tmp")), "staging consumed");
}

#[test]
fn unprivileged_installer_needs_user_confirmation() {
    let (mut e, _, plain) = env();
    e.host.clear();
    let pkg = p("com.example.app").build();
    let (id, sender) = e.session_install(plain.uid, "com.plain", &pkg, &[], SessionParams::full()).unwrap();
    // STATUS_PENDING_USER_ACTION with the confirm-install intent, nothing installed yet
    let st = status_of(&e, sender);
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].status, STATUS_PENDING_USER_ACTION);
    let intent = st[0].confirm_intent.as_ref().unwrap();
    assert_eq!(intent.action.as_deref(), Some(ACTION_CONFIRM_INSTALL));
    assert_eq!(st[0].session_id, id);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.app", 0, 0).is_none());
    let req = e.host.effects().into_iter().find_map(|f| if let Effect::RequestUserConfirmation(r) = f { Some(r) } else { None }).unwrap();
    assert_eq!(req.session_id, id);
    match req.kind {
        ConfirmationKind::Install { package_name, is_update, requester_package, requester_uid, .. } => {
            assert_eq!(package_name.as_deref(), Some("com.example.app"));
            assert!(!is_update);
            assert_eq!((requester_package.as_str(), requester_uid), ("com.plain", plain.uid));
        }
        k => panic!("{k:?}"),
    }
    // the session is still listed, sealed and committed
    let info = e.pm.get_session_info(plain, id).unwrap();
    assert!(info.sealed && info.is_committed);
    // the user accepts (the shell answers as system)
    e.pm.set_permissions_result(Caller::system(), id, true).unwrap();
    let st = status_of(&e, sender);
    assert_eq!(st.last().unwrap().status, STATUS_SUCCESS);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.app", 0, 0).is_some());
    assert!(e.pm.get_session_info(plain, id).is_none());
}

#[test]
fn rejected_confirmation_aborts_the_session() {
    let (mut e, _, plain) = env();
    let pkg = p("com.example.app").build();
    let (id, sender) = e.session_install(plain.uid, "com.plain", &pkg, &[], SessionParams::full()).unwrap();
    e.pm.set_permissions_result(Caller::system(), id, false).unwrap();
    let st = status_of(&e, sender);
    let last = st.last().unwrap();
    assert_eq!(last.status, STATUS_FAILURE_ABORTED);
    assert_eq!(last.message.as_deref(), Some("INSTALL_FAILED_ABORTED: User rejected permissions"));
    assert_eq!(last.legacy_status, INSTALL_FAILED_ABORTED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.app", MATCH_ALL_FOR_TEST, 0).is_none());
    assert!(!e.fs.exists(&format!("/data/app/vmdl{id}.tmp")));
    // only privileged callers answer confirmations; unknown/finished sessions are rejected
    assert!(e.pm.set_permissions_result(Caller::new(10555), id, true).is_err());
    assert!(e.pm.set_permissions_result(Caller::system(), id, true).is_err());
}

#[test]
fn a_stopped_installer_loses_its_sessions_and_so_its_confirmation_dialog() {
    let (mut e, _, plain) = env();
    e.host.clear();
    let (id, _) = e.session_install(plain.uid, "com.plain", &p("com.example.app").build(), &[], SessionParams::full()).unwrap();
    let req = e.host.effects().into_iter().find_map(|f| if let Effect::RequestUserConfirmation(r) = f { Some(r) } else { None }).unwrap();
    // the dialog is told which APK it is about (the shell reads the label and icon from it)
    assert!(matches!(&req.kind, ConfirmationKind::Install { apk_path: Some(a), .. } if a.ends_with("base.apk")), "{req:?}");
    // another installer's sessions are not touched
    assert_eq!(e.pm.abandon_sessions_of_installer("com.store", false), 0);
    e.host.clear();
    // an open session being written survives the installer's death (only_awaiting_user), a force-stop abandons it too
    let open = e.pm.create_session(plain, SessionParams::full(), Some("com.plain"), 0).unwrap();
    assert_eq!(e.pm.abandon_sessions_of_installer("com.plain", true), 1);
    assert!(e.host.effects().contains(&Effect::Session(SessionEvent::Finished(id, false))));
    assert!(e.pm.get_session_info(plain, id).is_none());
    assert!(e.pm.get_session_info(plain, open).is_some());
    assert_eq!(e.pm.abandon_sessions_of_installer("com.plain", false), 1);
    assert!(e.pm.get_session_info(plain, open).is_none());
}

#[test]
fn require_user_action_forces_the_prompt_even_for_installers_with_permission() {
    let (mut e, store, _) = env();
    let mut params = SessionParams::full();
    params.require_user_action = USER_ACTION_REQUIRED;
    let (_, sender) = e.session_install(store.uid, "com.store", &p("com.example.app").build(), &[], params).unwrap();
    assert_eq!(status_of(&e, sender)[0].status, STATUS_PENDING_USER_ACTION);
    let mut params = SessionParams::full();
    params.install_flags |= INSTALL_FORCE_PERMISSION_PROMPT;
    let (_, sender) = e.session_install(store.uid, "com.store", &p("com.example.app2").build(), &[], params).unwrap();
    assert_eq!(status_of(&e, sender)[0].status, STATUS_PENDING_USER_ACTION);
}

#[test]
fn shell_and_system_installs_are_silent_and_marked() {
    let (mut e, _, _) = env();
    let (_, sender) = e.session_install(SHELL_UID, "com.android.shell", &p("com.example.adb").build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, sender)[0].status, STATUS_SUCCESS);
    let src = e.pm.get_install_source_info(Caller::system(), "com.example.adb", 0).unwrap();
    assert_eq!(src.installing_package_name, None, "com.android.shell is not an installed package here");
    let (_, sender) = e.session_install(SYSTEM_UID, "android", &p("com.example.sys").build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, sender)[0].status, STATUS_SUCCESS);
}

#[test]
fn installer_package_must_belong_to_the_caller() {
    let (mut e, store, plain) = env();
    assert!(matches!(e.pm.create_session(plain, SessionParams::full(), Some("com.store"), 0), Err(PmError::Security(_))));
    assert!(matches!(e.pm.create_session(plain, SessionParams::full(), None, 0), Err(PmError::Security(_))));
    assert!(e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).is_ok());
    // naming another installer needs INSTALL_PACKAGES
    let mut params = SessionParams::full();
    params.installer_package_name = Some("com.store".into());
    assert!(matches!(e.pm.create_session(plain, params.clone(), Some("com.plain"), 0), Err(PmError::Security(_))));
    let id = e.pm.create_session(store, params, Some("com.store"), 0).unwrap();
    assert_eq!(e.pm.get_session_info(store, id).unwrap().installer_package_name.as_deref(), Some("com.store"));
}

#[test]
fn create_session_masks_flags_like_android() {
    let (mut e, store, plain) = env();
    let mut params = SessionParams::full();
    params.install_flags = INSTALL_ALL_USERS | INSTALL_FROM_ADB | INSTALL_ALLOW_TEST | INSTALL_ALLOW_DOWNGRADE | INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
    let id = e.pm.create_session(store, params, Some("com.store"), 0).unwrap();
    let f = e.pm.get_session_info(store, id).unwrap().install_flags;
    assert_eq!(f & (INSTALL_ALL_USERS | INSTALL_FROM_ADB | INSTALL_ALLOW_TEST | INSTALL_ALLOW_DOWNGRADE | INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK), 0);
    assert_ne!(f & INSTALL_REPLACE_EXISTING, 0, "sessions always replace");
    assert_ne!(f & INSTALL_INTERNAL, 0);
    // the system keeps ALLOW_DOWNGRADE
    let id = e.pm.create_session(Caller::system(), SessionParams::full(), Some("android"), 0).unwrap();
    assert_ne!(e.pm.get_session_info(Caller::system(), id).unwrap().install_flags & INSTALL_ALLOW_DOWNGRADE, 0);
    // adb marks installs
    let id = e.pm.create_session(Caller::shell(), SessionParams::full(), None, 0).unwrap();
    let i = e.pm.get_session_info(Caller::shell(), id).unwrap();
    assert_ne!(i.install_flags & INSTALL_FROM_ADB, 0);
    assert_eq!(i.installer_package_name.as_deref(), Some("com.android.shell"));
    // unprivileged callers cannot grant all runtime permissions
    let mut params = SessionParams::full();
    params.install_flags |= INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS;
    assert!(matches!(e.pm.create_session(plain, params, Some("com.plain"), 0), Err(PmError::Security(_))));
}

#[test]
fn invalid_session_params_are_rejected() {
    let (mut e, store, _) = env();
    assert!(matches!(e.pm.create_session(store, SessionParams::new(MODE_INVALID), Some("com.store"), 0), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.create_session(store, SessionParams::new(MODE_INHERIT_EXISTING), Some("com.store"), 0), Err(PmError::IllegalArgument(_))));
    let mut m = SessionParams::full();
    m.is_multi_package = true;
    assert!(matches!(e.pm.create_session(store, m, Some("com.store"), 0), Err(PmError::IllegalArgument(_))));
    let mut apex = SessionParams::full();
    apex.install_flags |= INSTALL_APEX;
    assert!(matches!(e.pm.create_session(store, apex, Some("com.store"), 0), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.create_session(store, SessionParams::full(), Some("com.store"), 5), Err(PmError::IllegalArgument(_))), "unknown user");
    // an invalid appPackageName is dropped silently
    let mut bad = SessionParams::full();
    bad.app_package_name = Some("not a package".into());
    let id = e.pm.create_session(store, bad, Some("com.store"), 0).unwrap();
    assert_eq!(e.pm.get_session_info(store, id).unwrap().app_package_name, None);
}

#[test]
fn session_ownership_is_enforced() {
    let (mut e, store, plain) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    assert!(matches!(e.pm.open_write(plain, id, "base.apk", 0, -1), Err(PmError::Security(_))));
    assert!(matches!(e.pm.abandon_session(plain, id), Err(PmError::Security(_))));
    assert!(matches!(e.pm.commit_session(plain, id, Some(IntentSenderId(1))), Err(PmError::Security(_))));
    assert!(matches!(e.pm.abandon_session(store, 12345), Err(PmError::Security(_))));
    // system can act on any session
    assert!(e.pm.abandon_session(Caller::system(), id).is_ok());
}

#[test]
fn writing_rules_names_and_progress() {
    let (mut e, store, _) = env();
    e.host.clear();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    for bad in ["", "..", "a/b", "x\0y"] {
        assert!(matches!(e.pm.open_write(store, id, bad, 0, -1), Err(PmError::IllegalArgument(_))), "{bad:?}");
    }
    let f = e.pm.open_write(store, id, "base.apk", 0, 1000).unwrap();
    assert_eq!(f.path, format!("/data/app/vmdl{id}.tmp/base.apk"));
    assert_eq!((f.offset_bytes, f.length_bytes), (0, 1000));
    e.pm.open_write(store, id, "split_a.apk", 0, -1).unwrap();
    e.pm.open_write(store, id, "base.apk", 0, -1).unwrap();
    assert_eq!(e.pm.get_session_names(store, id).unwrap(), vec!["base.apk", "split_a.apk"]);
    assert_eq!(e.pm.open_read(store, id, "base.apk").unwrap().path, f.path);
    assert!(matches!(e.pm.open_read(store, id, "nope.apk"), Err(PmError::IllegalState(_))));
    // progress: 80% client + 20% internal, published in >= 1% steps
    e.pm.set_client_progress(store, id, 0.5).unwrap();
    assert!((e.pm.get_session_info(store, id).unwrap().progress - 0.4).abs() < 1e-6);
    e.pm.set_client_progress(store, id, 0.5).unwrap();
    e.pm.add_client_progress(store, id, 0.0001).unwrap();
    e.pm.add_client_progress(store, id, 0.25).unwrap();
    let ps: Vec<f32> = e.host.effects().into_iter().filter_map(|f| if let Effect::Session(SessionEvent::ProgressChanged(_, p)) = f { Some(p) } else { None }).collect();
    assert_eq!(ps.len(), 2, "{ps:?}");
    assert!((ps[0] - 0.4).abs() < 1e-6 && (ps[1] - 0.6).abs() < 1e-3);
    // sealing forbids writes
    e.pm.seal(store, id).unwrap();
    assert!(matches!(e.pm.open_write(store, id, "x.apk", 0, -1), Err(PmError::Security(_))));
    assert!(matches!(e.pm.remove_split(store, id, "a"), Err(PmError::Security(_))));
}

#[test]
fn open_and_close_toggle_the_active_state() {
    let (mut e, store, _) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    e.host.clear();
    e.pm.open_session(store, id).unwrap();
    e.pm.open_session(store, id).unwrap();
    assert!(e.pm.get_session_info(store, id).unwrap().active);
    e.pm.close_session(store, id).unwrap();
    assert!(e.pm.get_session_info(store, id).unwrap().active);
    e.pm.close_session(store, id).unwrap();
    assert!(!e.pm.get_session_info(store, id).unwrap().active);
    let ev: Vec<SessionEvent> = e.host.effects().into_iter().filter_map(|f| if let Effect::Session(s) = f { Some(s) } else { None }).collect();
    assert_eq!(ev, vec![SessionEvent::ActiveChanged(id, true), SessionEvent::ActiveChanged(id, false)]);
}

#[test]
fn failure_statuses_map_to_public_status_codes() {
    let (mut e, store, _) = env();
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.old.sdk").min_sdk(99).build(), &[], SessionParams::full()).unwrap();
    let st = status_of(&e, s);
    assert_eq!(st[0].status, STATUS_FAILURE_INCOMPATIBLE);
    assert_eq!(st[0].legacy_status, INSTALL_FAILED_OLDER_SDK);
    assert!(st[0].message.as_ref().unwrap().starts_with("INSTALL_FAILED_OLDER_SDK: Requires newer sdk version #99"));
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.example.x").signed_by(b"A").build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.example.x").version(2).signed_by(b"B").build(), &[], SessionParams::full()).unwrap();
    let st = status_of(&e, s);
    assert_eq!(st[0].status, STATUS_FAILURE_CONFLICT);
    assert_eq!(st[0].legacy_status, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.example.x").version(1).signed_by(b"A").build(), &[], SessionParams::full()).unwrap();
    // equal version is fine; a lower one is a downgrade -> STATUS_FAILURE_INVALID
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.example.y").version(5).build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let (_, s) = e.session_install(store.uid, "com.store", &p("com.example.y").version(4).build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_FAILURE_INVALID);
    // storage failure
    e.host.fail_next("rename", INSTALL_FAILED_INSUFFICIENT_STORAGE, "full");
    let (id, s) = e.session_install(store.uid, "com.store", &p("com.example.z").build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_FAILURE_STORAGE);
    assert!(!e.fs.exists(&format!("/data/app/vmdl{id}.tmp")), "failed sessions clean their staging dir");
}

#[test]
fn commit_validation_errors() {
    let (mut e, store, _) = env();
    // nothing staged
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    e.pm.commit_session(store, id, Some(IntentSenderId(77))).unwrap();
    let st = status_of(&e, IntentSenderId(77));
    assert_eq!(st[0].status, STATUS_FAILURE_INVALID);
    assert!(st[0].message.as_ref().unwrap().contains(&format!("Session: {id}. No packages staged in")));
    // only a split, no base, in a full install
    let base = p("com.example.a").build();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    let f = e.pm.open_write(store, id, "split_a.apk", 0, -1).unwrap();
    e.fs.put_split(&f.path, &SplitBuilder::config(&base, "config.a", None).build(), 1);
    e.pm.commit_session(store, id, Some(IntentSenderId(78))).unwrap();
    assert!(status_of(&e, IntentSenderId(78))[0].message.as_ref().unwrap().contains("Full install must include a base package"));
    // two different packages in one session
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    let f1 = e.pm.open_write(store, id, "base.apk", 0, -1).unwrap();
    e.fs.put_apk(&f1.path, &base, 1);
    let f2 = e.pm.open_write(store, id, "split_b.apk", 0, -1).unwrap();
    e.fs.put_split(&f2.path, &SplitBuilder::config(&base, "config.b", None).package("com.example.other").build(), 1);
    e.pm.commit_session(store, id, Some(IntentSenderId(79))).unwrap();
    assert!(status_of(&e, IntentSenderId(79))[0].message.as_ref().unwrap().contains("inconsistent with com.example.a"));
    // the session's declared package must match
    let mut params = SessionParams::full();
    params.app_package_name = Some("com.expected.name".into());
    let (_, s) = e.session_install(store.uid, "com.store", &base, &[], params).unwrap();
    assert!(status_of(&e, s)[0].message.as_ref().unwrap().contains("specified package com.expected.name inconsistent with com.example.a"));
    // committing twice
    let (id, _) = e.session_install(store.uid, "com.store", &p("com.example.b").build(), &[], SessionParams::full()).unwrap();
    assert!(e.pm.commit_session(store, id, Some(IntentSenderId(80))).is_err());
}

#[test]
fn commit_without_a_receiver_is_rejected() {
    let (mut e, store, _) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    assert!(matches!(e.pm.commit_session(store, id, None), Err(PmError::IllegalArgument(_))));
}

#[test]
fn abandon_cleans_up_and_notifies() {
    let (mut e, store, _) = env();
    e.host.clear();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    let f = e.pm.open_write(store, id, "base.apk", 0, -1).unwrap();
    e.fs.put_file(&f.path, 10, 1);
    e.pm.abandon_session(store, id).unwrap();
    assert!(!e.fs.exists(&f.path));
    assert!(e.pm.get_session_info(store, id).is_none());
    assert!(e.host.effects().contains(&Effect::Session(SessionEvent::Finished(id, false))));
    assert!(e.pm.abandon_session(store, id).is_err(), "gone");
}

#[test]
fn inherit_existing_adds_and_removes_splits() {
    let (mut e, store, _) = env();
    let base = p("com.example.app").version(4).build();
    let s1 = SplitBuilder::config(&base, "config.en", None).build();
    let (_, s) = e.session_install(store.uid, "com.store", &base, &[s1], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let old = e.pm.get_application_info(Caller::system(), "com.example.app", 0, 0).unwrap();
    assert_eq!(old.split_names, vec!["config.en"]);
    // add a feature split via MODE_INHERIT_EXISTING: base + config.en are inherited
    let caller = store;
    let id = e.pm.create_session(caller, SessionParams::inherit_existing("com.example.app"), Some("com.store"), 0).unwrap();
    let f = e.pm.open_write(caller, id, "split_feature1.apk", 0, -1).unwrap();
    e.fs.put_split(&f.path, &SplitBuilder::feature(&base, "feature1", None).build(), 1);
    e.host.clear();
    e.pm.commit_session(caller, id, Some(IntentSenderId(90))).unwrap();
    assert_eq!(status_of(&e, IntentSenderId(90))[0].status, STATUS_SUCCESS, "{:?}", status_of(&e, IntentSenderId(90)));
    let copies = e.host.effects().iter().filter(|f| matches!(f, Effect::CopyFile { .. })).count();
    assert_eq!(copies, 2, "base.apk and split_config.en.apk were inherited");
    let ai = e.pm.get_application_info(Caller::system(), "com.example.app", 0, 0).unwrap();
    assert_eq!(ai.split_names, vec!["config.en", "feature1"]);
    // remove a split
    let id = e.pm.create_session(caller, SessionParams::inherit_existing("com.example.app"), Some("com.store"), 0).unwrap();
    e.pm.remove_split(caller, id, "config.en").unwrap();
    e.pm.commit_session(caller, id, Some(IntentSenderId(91))).unwrap();
    assert_eq!(status_of(&e, IntentSenderId(91))[0].status, STATUS_SUCCESS, "{:?}", status_of(&e, IntentSenderId(91)));
    assert_eq!(e.pm.get_application_info(Caller::system(), "com.example.app", 0, 0).unwrap().split_names, vec!["feature1"]);
    // removing an unknown split fails the commit
    let id = e.pm.create_session(caller, SessionParams::inherit_existing("com.example.app"), Some("com.store"), 0).unwrap();
    e.pm.remove_split(caller, id, "nonexistent").unwrap();
    e.pm.commit_session(caller, id, Some(IntentSenderId(92))).unwrap();
    assert!(status_of(&e, IntentSenderId(92))[0].message.as_ref().unwrap().contains("Split not found: nonexistent"));
    // inherit for a package that is not installed
    let id = e.pm.create_session(caller, SessionParams::inherit_existing("com.not.installed"), Some("com.store"), 0).unwrap();
    let f = e.pm.open_write(caller, id, "split_x.apk", 0, -1).unwrap();
    let nb = p("com.not.installed").build();
    e.fs.put_split(&f.path, &SplitBuilder::config(&nb, "config.x", None).build(), 1);
    e.pm.commit_session(caller, id, Some(IntentSenderId(93))).unwrap();
    assert!(status_of(&e, IntentSenderId(93))[0].message.as_ref().unwrap().contains("Missing existing base package"));
    // inherit with a different signer than the installed app
    let id = e.pm.create_session(caller, SessionParams::inherit_existing("com.example.app"), Some("com.store"), 0).unwrap();
    let f = e.pm.open_write(caller, id, "split_evil.apk", 0, -1).unwrap();
    e.fs.put_split(&f.path, &SplitBuilder::config(&base, "config.evil", None).signed_by(b"EVIL").build(), 1);
    e.pm.commit_session(caller, id, Some(IntentSenderId(94))).unwrap();
    assert!(status_of(&e, IntentSenderId(94))[0].message.as_ref().unwrap().contains("Existing signatures are inconsistent"));
}

#[test]
fn removing_splits_is_only_for_inherit_sessions() {
    let (mut e, store, _) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    assert!(matches!(e.pm.remove_split(store, id, "x"), Err(PmError::IllegalArgument(_))));
}

#[test]
fn silent_update_rules_for_unprivileged_installers() {
    let (mut e, _, plain) = env();
    // the plain installer installs (confirmed by the user), becoming installer of record
    let pkg = p("com.example.app").version(1).target_sdk(35).build();
    let mut params = SessionParams::full();
    params.require_user_action = USER_ACTION_NOT_REQUIRED;
    let (id, _) = e.session_install(plain.uid, "com.plain", &pkg, &[], params.clone()).unwrap();
    e.pm.set_permissions_result(Caller::system(), id, true).unwrap();
    // an update without UPDATE_PACKAGES_WITHOUT_USER_ACTION still prompts
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.app").version(2).target_sdk(35).build(), &[], params.clone()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_PENDING_USER_ACTION);
    // with the permission, as installer of record and USER_ACTION_NOT_REQUIRED: silent (once per 30 s)
    e.host.grant_uid_permission(plain.uid, "android.permission.UPDATE_PACKAGES_WITHOUT_USER_ACTION");
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.app").version(3).target_sdk(35).build(), &[], params.clone()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.app").version(4).target_sdk(35).build(), &[], params.clone()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_PENDING_USER_ACTION, "throttled");
    e.host.advance(31_000);
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.app").version(5).target_sdk(35).build(), &[], params.clone()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    // a new install (not an update) always prompts
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.other").build(), &[], params).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_PENDING_USER_ACTION);
}

#[test]
fn installers_with_update_permission_update_silently_but_not_install() {
    let (mut e, _, plain) = env();
    e.must_install(&p("com.example.app").build());
    e.host.grant_uid_permission(plain.uid, "android.permission.INSTALL_PACKAGE_UPDATES");
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.app").version(2).build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.example.fresh").build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_PENDING_USER_ACTION);
}

#[test]
fn self_update_permission() {
    let (mut e, _, plain) = env();
    e.host.grant_uid_permission(plain.uid, "android.permission.INSTALL_SELF_UPDATES");
    let (_, s) = e.session_install(plain.uid, "com.plain", &p("com.plain").version(2).build(), &[], SessionParams::full()).unwrap();
    assert_eq!(status_of(&e, s)[0].status, STATUS_SUCCESS);
    assert_eq!(e.pm.get_package_info(Caller::system(), "com.plain", 0, 0).unwrap().version_code, 2);
}

#[test]
fn session_listing_and_visibility() {
    let (mut e, store, plain) = env();
    let a = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    let b = e.pm.create_session(plain, SessionParams::full(), Some("com.plain"), 0).unwrap();
    let mine: Vec<i32> = e.pm.get_my_sessions(store, "com.store", 0).unwrap().iter().map(|s| s.session_id).collect();
    assert_eq!(mine, vec![a]);
    assert!(e.pm.get_my_sessions(store, "com.plain", 0).is_err(), "package must belong to the caller");
    let mut all: Vec<i32> = e.pm.get_all_sessions(Caller::system(), 0).iter().map(|s| s.session_id).collect();
    all.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(all, want);
    // an app that cannot see the other installer's package does not see its sessions
    let seen: Vec<i32> = e.pm.get_all_sessions(plain, 0).iter().map(|s| s.session_id).collect();
    assert_eq!(seen, vec![b]);
    assert!(e.pm.get_session_info(store, b).is_none(), "another app's session is not visible without visibility");
    assert!(e.pm.get_session_info(Caller::system(), b).is_some());
    let info = e.pm.get_session_info(store, a).unwrap();
    assert_eq!((info.mode, info.user_id, info.installer_uid), (MODE_FULL_INSTALL, 0, store.uid));
    assert!(!info.sealed && !info.is_committed && info.progress == 0.0);
}

#[test]
fn too_many_active_sessions() {
    let (mut e, _, plain) = env();
    for _ in 0..MAX_ACTIVE_SESSIONS_NO_PERMISSION {
        e.pm.create_session(plain, SessionParams::full(), Some("com.plain"), 0).unwrap();
    }
    assert!(matches!(e.pm.create_session(plain, SessionParams::full(), Some("com.plain"), 0), Err(PmError::IllegalState(_))));
}

#[test]
fn session_expiry() {
    let (mut e, store, _) = env();
    let a = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    e.host.advance(MAX_AGE_MILLIS - 1);
    let b = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    assert!(e.pm.expire_sessions().is_empty());
    e.host.advance(1);
    assert_eq!(e.pm.expire_sessions(), vec![a]);
    assert!(e.pm.get_session_info(store, b).is_some());
}

#[test]
fn uninstall_through_the_installer() {
    let (mut e, store, plain) = env();
    e.must_install(&p("com.example.a").build());
    e.must_install(&p("com.example.b").build());
    // callers with DELETE_PACKAGES delete directly
    e.host.grant_uid_permission(store.uid, "android.permission.DELETE_PACKAGES");
    e.host.clear();
    e.pm.uninstall(store, "com.example.a", -1, "com.store", 0, Some(IntentSenderId(5)), 0).unwrap();
    let st = status_of(&e, IntentSenderId(5));
    assert_eq!(st[0].status, STATUS_SUCCESS);
    assert_eq!(st[0].message.as_deref(), Some("DELETE_SUCCEEDED"));
    assert_eq!(st[0].package_name.as_deref(), Some("com.example.a"));
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
    // failure: unknown package
    e.pm.uninstall(store, "com.nope", -1, "com.store", 0, Some(IntentSenderId(6)), 0).unwrap();
    let st = status_of(&e, IntentSenderId(6));
    assert_eq!(st[0].status, STATUS_FAILURE);
    assert_eq!(st[0].legacy_status, DELETE_FAILED_INTERNAL_ERROR);
    assert!(st[0].message.as_ref().unwrap().starts_with("DELETE_FAILED_INTERNAL_ERROR: "));
    // without DELETE_PACKAGES: REQUEST_DELETE_PACKAGES (targetSdk >= P) and a user confirmation
    assert!(matches!(e.pm.uninstall(plain, "com.example.b", -1, "com.plain", 0, Some(IntentSenderId(7)), 0), Err(PmError::Security(_))));
    e.host.grant_uid_permission(plain.uid, "android.permission.REQUEST_DELETE_PACKAGES");
    e.host.clear();
    e.pm.uninstall(plain, "com.example.b", -1, "com.plain", 0, Some(IntentSenderId(8)), 0).unwrap();
    let st = status_of(&e, IntentSenderId(8));
    assert_eq!(st[0].status, STATUS_PENDING_USER_ACTION);
    assert_eq!(st[0].confirm_intent.as_ref().unwrap().action.as_deref(), Some("android.intent.action.UNINSTALL_PACKAGE"));
    assert_eq!(st[0].confirm_intent.as_ref().unwrap().data.as_ref().unwrap().raw, "package:com.example.b");
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", 0, 0).is_some());
    let token = e.pm.pending_uninstalls().keys().next().copied().unwrap();
    let req = e.host.effects().into_iter().find_map(|f| if let Effect::RequestUserConfirmation(r) = f { Some(r) } else { None }).unwrap();
    assert_eq!(req.session_id, token);
    assert!(matches!(req.kind, ConfirmationKind::Uninstall { ref package_name, .. } if package_name == "com.example.b"));
    // the user declines
    e.pm.confirm_uninstall(Caller::system(), token, false).unwrap();
    assert_eq!(status_of(&e, IntentSenderId(8)).last().unwrap().status, STATUS_FAILURE_ABORTED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", 0, 0).is_some());
    // again, accepted
    e.pm.uninstall(plain, "com.example.b", -1, "com.plain", 0, Some(IntentSenderId(9)), 0).unwrap();
    let token = e.pm.pending_uninstalls().keys().next().copied().unwrap();
    e.pm.confirm_uninstall(Caller::system(), token, true).unwrap();
    assert_eq!(status_of(&e, IntentSenderId(9)).last().unwrap().status, STATUS_SUCCESS);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", MATCH_ALL_FOR_TEST, 0).is_none());
    assert!(e.pm.confirm_uninstall(Caller::new(10555), token, true).is_err());
}

#[test]
fn uninstall_requires_the_callers_own_package_name() {
    let (mut e, store, _) = env();
    assert!(matches!(e.pm.uninstall(store, "com.plain", -1, "com.plain", 0, None, 0), Err(PmError::Security(_))));
}

#[test]
fn install_existing_and_uninstall_existing_through_the_installer() {
    let mut cfg = rbpm::Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e.install_with(&p("com.example.a").build(), &[], |p| p.user_id = 0);
    e.pm.installer_install_existing_package(Caller::system(), "com.example.a", 0, INSTALL_REASON_USER, Some(IntentSenderId(1)), 10);
    let st = status_of(&e, IntentSenderId(1));
    assert_eq!(st[0].status, STATUS_SUCCESS);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 10).is_some());
    e.pm.uninstall_existing_package(Caller::system(), "com.example.a", Some(IntentSenderId(2)), 10).unwrap();
    assert_eq!(status_of(&e, IntentSenderId(2))[0].legacy_status, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 10).is_none());
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).is_some());
    e.pm.installer_install_existing_package(Caller::system(), "com.nope", 0, 0, Some(IntentSenderId(3)), 10);
    assert_eq!(status_of(&e, IntentSenderId(3))[0].status, STATUS_FAILURE_INVALID);
}

#[test]
fn app_label_updates_notify_callbacks() {
    let (mut e, store, _) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    e.host.clear();
    e.pm.update_session_app_label(store, id, "My App").unwrap();
    e.pm.update_session_app_icon(store, id).unwrap();
    assert_eq!(e.pm.get_session_info(store, id).unwrap().app_label.as_deref(), Some("My App"));
    assert_eq!(e.host.effects().iter().filter(|f| matches!(f, Effect::Session(SessionEvent::BadgingChanged(_)))).count(), 2);
}

#[test]
fn sessions_survive_a_reboot_until_committed() {
    let (mut e, store, _) = env();
    let id = e.pm.create_session(store, SessionParams::full(), Some("com.store"), 0).unwrap();
    e.pm.open_write(store, id, "base.apk", 0, 10).unwrap();
    e.pm.set_client_progress(store, id, 0.25).unwrap();
    e.reboot();
    e.boot();
    let info = e.pm.get_session_info(store, id).unwrap();
    assert_eq!(info.installer_package_name.as_deref(), Some("com.store"));
    assert!((info.progress - 0.2).abs() < 1e-3);
    assert_eq!(e.pm.get_session_names(store, id).unwrap(), vec!["base.apk"]);
}

use rbpm::consts::SHELL_UID as _SHELL_UID_CHECK;
const SHELL_UID: i32 = _SHELL_UID_CHECK;
const SYSTEM_UID: i32 = rbpm::consts::SYSTEM_UID;

// ---- pre-approval (`Session.requestUserPreapproval`) ---------------------------------------------------------------------------

/// create + open the file the way F-Droid does (a name without ".apk"), without committing.
fn open_session(e: &mut TestEnv, who: Caller, pkg_name: &str, file: &str) -> (i32, ParsedPackageForTest) {
    let mut params = SessionParams::full();
    params.app_package_name = Some(pkg_name.into());
    params.app_label = Some("Label".into());
    let id = e.pm.create_session(who, params, Some(if who.uid == e.pm.get_package_uid(Caller::system(), "com.store", 0, 0) { "com.store" } else { "com.plain" }), 0).unwrap();
    let pkg = p(pkg_name).build();
    let f = e.pm.open_write(who, id, file, 0, -1).unwrap();
    e.fs.put_apk(&f.path, &pkg, 5_000);
    (id, pkg)
}
type ParsedPackageForTest = rbpm::model::ParsedPackage;

#[test]
fn preapproval_asks_first_then_the_commit_installs_without_a_second_prompt() {
    let (mut e, _, plain) = env();
    e.host.clear();
    let (id, _) = open_session(&mut e, plain, "com.example.pre", "PackageInstaller");
    let pre = e.next_sender();
    e.pm.request_user_preapproval(plain, id, Some("com.example.pre".into()), Some("Label".into()), pre).unwrap();
    let st = status_of(&e, pre);
    assert_eq!(st.len(), 1, "{st:?}");
    assert_eq!(st[0].status, STATUS_PENDING_USER_ACTION);
    assert!(st[0].pre_approval);
    assert_eq!(st[0].confirm_intent.as_ref().unwrap().action.as_deref(), Some(ACTION_CONFIRM_PRE_APPROVAL));
    let req = e.host.effects().into_iter().find_map(|f| if let Effect::RequestUserConfirmation(r) = f { Some(r) } else { None }).unwrap();
    assert!(matches!(req.kind, ConfirmationKind::Install { pre_approval: true, .. }), "{req:?}");
    assert!(e.pm.get_session_info(plain, id).unwrap().is_preapproval_requested);
    // asking twice is refused
    assert!(matches!(e.pm.request_user_preapproval(plain, id, None, None, pre), Err(PmError::IllegalState(_))));
    // the user approves: STATUS_SUCCESS with EXTRA_PRE_APPROVAL to the pre-approval receiver, the session stays open for writing
    e.pm.set_permissions_result(Caller::system(), id, true).unwrap();
    let st = status_of(&e, pre);
    assert_eq!((st.last().unwrap().status, st.last().unwrap().pre_approval), (STATUS_SUCCESS, true));
    assert!(e.pm.get_package_info(Caller::system(), "com.example.pre", 0, 0).is_none());
    // commit: installs at once (the user already said yes), the commit receiver sees only the final success
    let commit = e.next_sender();
    e.pm.commit_session(plain, id, Some(commit)).unwrap();
    let st = status_of(&e, commit);
    assert_eq!(st.len(), 1, "{st:?}");
    assert_eq!((st[0].status, st[0].pre_approval), (STATUS_SUCCESS, false));
    assert!(e.pm.get_package_info(Caller::system(), "com.example.pre", 0, 0).is_some(), "a file called PackageInstaller is the base APK");
}

#[test]
fn refused_preapproval_aborts_the_session_and_answers_the_preapproval_receiver() {
    let (mut e, _, plain) = env();
    let (id, _) = open_session(&mut e, plain, "com.example.pre2", "base.apk");
    let pre = e.next_sender();
    e.pm.request_user_preapproval(plain, id, Some("com.example.pre2".into()), None, pre).unwrap();
    e.pm.set_permissions_result(Caller::system(), id, false).unwrap();
    let last = status_of(&e, pre).pop().unwrap();
    assert_eq!((last.status, last.pre_approval, last.legacy_status), (STATUS_FAILURE_ABORTED, true, INSTALL_FAILED_ABORTED));
    assert!(e.pm.get_session_info(plain, id).is_none());
}

#[test]
fn preapproval_of_a_privileged_installer_succeeds_at_once() {
    let (mut e, store, _) = env();
    let (id, _) = open_session(&mut e, store, "com.example.pre3", "base.apk");
    let pre = e.next_sender();
    e.pm.request_user_preapproval(store, id, Some("com.example.pre3".into()), None, pre).unwrap();
    let st = status_of(&e, pre);
    assert_eq!(st.len(), 1);
    assert_eq!((st[0].status, st[0].pre_approval), (STATUS_SUCCESS, true));
}

#[test]
fn the_approved_package_must_be_the_one_committed() {
    let (mut e, _, plain) = env();
    let (id, _) = open_session(&mut e, plain, "com.example.real", "base.apk");
    let pre = e.next_sender();
    e.pm.request_user_preapproval(plain, id, Some("com.example.other".into()), None, pre).unwrap();
    e.pm.set_permissions_result(Caller::system(), id, true).unwrap();
    let commit = e.next_sender();
    e.pm.commit_session(plain, id, Some(commit)).unwrap();
    let last = status_of(&e, commit).pop().unwrap();
    assert_eq!(last.status, STATUS_FAILURE);
}

#[test]
fn auto_confirm_takes_every_confirmation_as_given() {
    let mut e = TestEnv::with_config(Config { auto_confirm_user_actions: true, ..Config::default() });
    e.boot();
    let plain = e.must_install(&p("com.plain").build());
    let plain = Caller::new(plain.uid);
    let (id, sender) = e.session_install(plain.uid, "com.plain", &p("com.example.auto").build(), &[], SessionParams::full()).unwrap();
    let st = status_of(&e, sender);
    assert_eq!(st.len(), 1, "{st:?}");
    assert_eq!(st[0].status, STATUS_SUCCESS);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.auto", 0, 0).is_some());
    assert!(e.pm.get_session_info(plain, id).is_none());
    // pre-approval is granted at once as well
    let (id2, _) = open_session(&mut e, plain, "com.example.auto2", "x");
    let pre = e.next_sender();
    e.pm.request_user_preapproval(plain, id2, Some("com.example.auto2".into()), None, pre).unwrap();
    assert_eq!((status_of(&e, pre)[0].status, status_of(&e, pre)[0].pre_approval), (STATUS_SUCCESS, true));
}
