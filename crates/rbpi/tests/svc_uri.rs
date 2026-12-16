//! The UriGrantsManager binder face in process: `IUriGrantsManager` (service `uri_grants`) and the URI methods of
//! `IActivityManager`, with requests written by hand and the caller identity set per call.

use std::sync::{Arc, Mutex};

use rbabi_intent::consts::*;
use rbabi_intent::{Intent, Uri};
use rbbinder::parcelable::{write_typed_list, write_typed_object};
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT, with_calling_identity};
use rbpi::core::uri::*;
use rbpi::core::*;
use rbpi::svc::fakes::FakeUriEnv;
use rbpi::svc::urisvc::*;
use rbsvc_am::fakes::Fakes;
use rbsvc_am::{ActivityManager, AmOptions};

const OWNER: i32 = 10010;
const SRC: i32 = 10020;
const TGT: i32 = 10030;
const R: i32 = FLAG_GRANT_READ_URI_PERMISSION;
const W: i32 = FLAG_GRANT_WRITE_URI_PERMISSION;
const P: i32 = FLAG_GRANT_PERSISTABLE_URI_PERMISSION;
const UG: &str = "android.app.IUriGrantsManager";
const AM: &str = "android.app.IActivityManager";

struct Fx {
    env: Arc<FakeUriEnv>,
    svc: UriGrantsService,
    ug: SpIBinder,
    am: SpIBinder,
    store: Arc<MemoryStore>,
    _fakes: Fakes,
    _amm: ActivityManager,
}

fn u(s: &str) -> Uri {
    Uri::parse(s)
}

struct DummyThread;
impl Remotable for DummyThread {
    fn descriptor(&self) -> String {
        "android.app.IApplicationThread".into()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        0
    }
}

impl Fx {
    fn new() -> Fx {
        let env = Arc::new(FakeUriEnv::new());
        for (p, uid) in [("com.owner", OWNER), ("com.src", SRC), ("com.tgt", TGT)] {
            env.add_package(p, uid);
        }
        let mut p = ProviderInfo { authority: "docs".into(), package: "com.owner".into(), name: "com.owner.Docs".into(), uid: OWNER, exported: true, grant_uri_permissions: true, ..Default::default() };
        p.read_permission = Some("com.owner.READ".into());
        env.add_provider(p);
        let store = Arc::new(MemoryStore::default());
        let svc = UriGrantsService::new(env.clone(), Some(store.clone()));
        let fakes = Fakes::new();
        let amm = ActivityManager::new(fakes.host(), AmOptions::default());
        amm.add_handler(svc.am_handler());
        let am = amm.binder();
        Fx { ug: svc.binder(), svc, env, am, store, _fakes: fakes, _amm: amm }
    }

    fn ug_call(&self, uid: i32, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(UG);
        build(&mut d);
        let b = self.ug.clone();
        let mut r = with_calling_identity(500 + uid % 100, uid as u32, || b.transact(code, &d, 0)).map_err(Status::Transport)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    fn am_call(&self, uid: i32, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(AM);
        build(&mut d);
        let b = self.am.clone();
        let mut r = with_calling_identity(500 + uid % 100, uid as u32, || b.transact(code, &d, 0)).map_err(Status::Transport)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    /// `ActivityManager.grantUriPermission(thread, target, uri, mode, user)` as the app `uid` (its thread registered).
    fn am_grant(&self, uid: i32, target: &str, uri: &str, mode: i32) -> Result<Parcel, Status> {
        let t = SpIBinder::new_local(DummyThread);
        self.env.add_thread(&t, uid);
        self.am_call(uid, 63, |d| {
            d.write_strong_binder(Some(&t));
            d.write_string16(Some(target));
            write_typed_object(d, Some(&u(uri)));
            d.write_i32(mode);
            d.write_i32(0);
        })
    }

    fn am_check(&self, caller: i32, uri: &str, uid: i32, mode: i32) -> i32 {
        let mut r = self
            .am_call(caller, 60, |d| {
                write_typed_object(d, Some(&u(uri)));
                d.write_i32(4242); // pid
                d.write_i32(uid);
                d.write_i32(mode);
                d.write_i32(0);
                d.write_strong_binder(None); // callerToken
            })
            .unwrap();
        r.read_i32().unwrap()
    }

    fn take(&self, uid: i32, uri: &str, mode: i32, to: Option<&str>) -> Result<Parcel, Status> {
        self.ug_call(uid, 1, |d| {
            write_typed_object(d, Some(&u(uri)));
            d.write_i32(mode);
            d.write_string16(to);
            d.write_i32(0);
        })
    }
}

fn exc(e: Status) -> (i32, String) {
    match e {
        Status::Exception { code, message } => (code, message),
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------

#[test]
fn grant_uri_permission_through_the_activity_manager_then_check_it() {
    let fx = Fx::new();
    // before: nothing
    assert_eq!(fx.am_check(TGT, "content://docs/a/1", TGT, R), -1);
    fx.am_grant(OWNER, "com.tgt", "content://docs/a/1", R).unwrap();
    assert_eq!(fx.am_check(TGT, "content://docs/a/1", TGT, R), 0);
    assert_eq!(fx.am_check(TGT, "content://docs/a/1", TGT, W), -1);
    assert_eq!(fx.am_check(TGT, "content://docs/a/2", TGT, R), -1);
    assert_eq!(fx.am_check(SRC, "content://docs/a/1", SRC, R), -1);
    // the grant also made the target's view of the provider's package visible
    assert!(fx.env.effects.lock().unwrap().iter().any(|e| matches!(e, UriEffect::GrantImplicitAccess { target_app_id: TGT, provider_uid: OWNER, .. })));
}

#[test]
fn a_caller_without_the_access_gets_a_security_exception() {
    let fx = Fx::new();
    let (code, msg) = exc(fx.am_grant(SRC, "com.tgt", "content://docs/a/1", R).unwrap_err());
    assert_eq!(code, rbbinder::status::EX_SECURITY);
    assert_eq!(msg, "UID 10020 does not have permission to content://docs/a/1 [user 0]");
}

#[test]
fn an_unknown_caller_thread_is_refused() {
    let fx = Fx::new();
    let t = SpIBinder::new_local(DummyThread); // never registered
    let (code, msg) = exc(
        fx.am_call(OWNER, 63, |d| {
            d.write_strong_binder(Some(&t));
            d.write_string16(Some("com.tgt"));
            write_typed_object(d, Some(&u("content://docs/a")));
            d.write_i32(R);
            d.write_i32(0);
        })
        .unwrap_err(),
    );
    assert_eq!(code, rbbinder::status::EX_SECURITY);
    assert!(msg.starts_with("Unable to find app for caller ") && msg.ends_with(" when granting permission to uri content://docs/a [user 0]"), "{msg}");
    // revoke too
    let (_, msg) = exc(
        fx.am_call(OWNER, 64, |d| {
            d.write_strong_binder(Some(&t));
            d.write_string16(None);
            write_typed_object(d, Some(&u("content://docs/a")));
            d.write_i32(R);
            d.write_i32(0);
        })
        .unwrap_err(),
    );
    assert!(msg.contains("when revoking permission to uri content://docs/a"), "{msg}");
}

#[test]
fn revoke_uri_permission_through_the_activity_manager() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/a/1", R).unwrap();
    let t = SpIBinder::new_local(DummyThread);
    fx.env.add_thread(&t, OWNER);
    fx.am_call(OWNER, 64, |d| {
        d.write_strong_binder(Some(&t));
        d.write_string16(None);
        write_typed_object(d, Some(&u("content://docs/a")));
        d.write_i32(R);
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(fx.am_check(TGT, "content://docs/a/1", TGT, R), -1);
}

#[test]
fn check_content_uri_permission_full_and_the_batch_form() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/a/1", R).unwrap();
    // checkContentUriPermissionFull(uri, pid, uid, mode, userId)
    let full = |uid: i32, uri: &str, mode: i32| -> Result<i32, Status> {
        let mut r = fx.am_call(SRC, 61, |d| {
            write_typed_object(d, Some(&u(uri)));
            d.write_i32(1);
            d.write_i32(uid);
            d.write_i32(mode);
            d.write_i32(0);
        })?;
        Ok(r.read_i32().unwrap())
    };
    assert_eq!(full(TGT, "content://docs/a/1", R).unwrap(), 0);
    assert_eq!(full(OWNER, "content://docs/zzz", W).unwrap(), 0, "the provider's own app");
    assert_eq!(full(SRC, "content://docs/a/1", R).unwrap(), -1);
    assert_eq!(exc(full(TGT, "file:///x", R).unwrap_err()).0, rbbinder::status::EX_ILLEGAL_ARGUMENT);
    // checkUriPermissions(uris, pid, uid, mode, userId, callerToken) -> int[]
    let mut r = fx
        .am_call(SRC, 62, |d| {
            write_typed_list(d, Some(&[u("content://docs/a/1"), u("content://docs/a/2")]));
            d.write_i32(1);
            d.write_i32(TGT);
            d.write_i32(R);
            d.write_i32(0);
            d.write_strong_binder(None);
        })
        .unwrap();
    assert_eq!(r.read_i32_array().unwrap().unwrap(), vec![0, -1]);
}

#[test]
fn our_own_process_always_passes_check_uri_permission() {
    let fx = Fx::new();
    *fx.env.system_pid.lock().unwrap() = 4242;
    assert_eq!(fx.am_check(SRC, "content://docs/anything", SRC, W), 0, "pid == MY_PID");
}

#[test]
fn isolated_processes_cannot_use_the_uri_methods() {
    let fx = Fx::new();
    let e = fx
        .am_call(99001, 60, |d| {
            write_typed_object(d, Some(&u("content://docs/a")));
            d.write_i32(1);
            d.write_i32(2);
            d.write_i32(R);
            d.write_i32(0);
            d.write_strong_binder(None);
        })
        .unwrap_err();
    assert_eq!(exc(e), (rbbinder::status::EX_SECURITY, "Isolated process not allowed to call checkUriPermission".to_string()));
}

#[test]
fn persistable_grants_through_iurigrantsmanager() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R | P).unwrap();
    // toPackage null (the app asks for itself): the generated stub would have read it as ""; here it stays null
    fx.take(TGT, "content://docs/f", R, None).unwrap();
    // getUriPermissions(package, incoming, persistedOnly)
    let mut r = fx
        .ug_call(TGT, 6, |d| {
            d.write_string16(Some("com.tgt"));
            d.write_bool(true);
            d.write_bool(true);
        })
        .unwrap();
    let list = read_uri_permission_slice(&mut r).unwrap();
    assert_eq!(list, vec![UriPermissionInfo { uri: u("content://docs/f"), mode_flags: R, persisted_time: 1_000 }]);
    // someone else's package
    let e = fx
        .ug_call(SRC, 6, |d| {
            d.write_string16(Some("com.tgt"));
            d.write_bool(true);
            d.write_bool(false);
        })
        .unwrap_err();
    assert_eq!(exc(e), (rbbinder::status::EX_SECURITY, "Package com.tgt does not belong to calling UID 10020".to_string()));
    // release
    fx.ug_call(TGT, 2, |d| {
        write_typed_object(d, Some(&u("content://docs/f")));
        d.write_i32(R);
        d.write_string16(None);
        d.write_i32(0);
    })
    .unwrap();
    let mut r = fx.ug_call(TGT, 6, |d| {
        d.write_string16(Some("com.tgt"));
        d.write_bool(true);
        d.write_bool(true);
    })
    .unwrap();
    assert!(read_uri_permission_slice(&mut r).unwrap().is_empty());
}

#[test]
fn taking_a_persistable_permission_that_was_never_offered_fails() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R).unwrap();
    let (code, msg) = exc(fx.take(TGT, "content://docs/f", R, None).unwrap_err());
    assert_eq!(code, rbbinder::status::EX_SECURITY);
    assert_eq!(msg, "No persistable permission grants found for UID 10030 and Uri content://docs/f");
}

#[test]
fn acting_for_another_package_needs_force_persistable_uri_permissions() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R | P).unwrap();
    let (code, msg) = exc(fx.take(SRC, "content://docs/f", R, Some("com.tgt")).unwrap_err());
    assert_eq!(code, rbbinder::status::EX_SECURITY);
    assert!(msg.contains("android.permission.FORCE_PERSISTABLE_URI_PERMISSIONS"), "{msg}");
    fx.env.grant(PERM_FORCE_PERSISTABLE_URI_PERMISSIONS, SRC);
    fx.take(SRC, "content://docs/f", R, Some("com.tgt")).unwrap();
    assert_eq!(fx.svc.with_grants(|g| g.get_granted_uri_permissions(Some("com.tgt"), 0).len()), 1);
}

#[test]
fn granted_permissions_listing_and_clearing_are_privileged() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R | P).unwrap();
    fx.take(TGT, "content://docs/f", R, None).unwrap();
    let e = fx.ug_call(SRC, 4, |d| {
        d.write_string16(Some("com.tgt"));
        d.write_i32(0);
    })
    .unwrap_err();
    assert!(exc(e).1.contains("GET_APP_GRANTED_URI_PERMISSIONS"));
    fx.env.grant(PERM_GET_APP_GRANTED_URI_PERMISSIONS, SRC);
    let mut r = fx.ug_call(SRC, 4, |d| {
        d.write_string16(Some("com.tgt"));
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(read_granted_slice(&mut r).unwrap(), vec![GrantedUriPermission { uri: u("content://docs/f"), package_name: Some("com.tgt".into()) }]);
    // clear
    let e = fx.ug_call(SRC, 5, |d| {
        d.write_string16(Some("com.tgt"));
        d.write_i32(0);
    })
    .unwrap_err();
    assert!(exc(e).1.contains("CLEAR_APP_GRANTED_URI_PERMISSIONS"));
    fx.env.grant(PERM_CLEAR_APP_GRANTED_URI_PERMISSIONS, SRC);
    fx.ug_call(SRC, 5, |d| {
        d.write_string16(Some("com.tgt"));
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(fx.am_check(TGT, "content://docs/f", TGT, R), -1);
}

#[test]
fn owner_tokens_grant_and_their_death_revokes() {
    let fx = Fx::new();
    let token = fx.svc.new_owner_token("activity");
    // IUriGrantsManager.grantUriPermissionFromOwner(owner, fromUid, targetPkg, uri, mode, sourceUserId, targetUserId)
    fx.ug_call(OWNER, 3, |d| {
        d.write_strong_binder(Some(&token));
        d.write_i32(OWNER);
        d.write_string16(Some("com.tgt"));
        write_typed_object(d, Some(&u("content://docs/o")));
        d.write_i32(R);
        d.write_i32(0);
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(fx.am_check(TGT, "content://docs/o", TGT, R), 0);
    // not on behalf of somebody else
    let (_, msg) = exc(
        fx.ug_call(SRC, 3, |d| {
            d.write_strong_binder(Some(&token));
            d.write_i32(OWNER);
            d.write_string16(Some("com.tgt"));
            write_typed_object(d, Some(&u("content://docs/o")));
            d.write_i32(R);
            d.write_i32(0);
            d.write_i32(0);
        })
        .unwrap_err(),
    );
    assert_eq!(msg, "nice try");
    // an unknown owner
    let (_, msg) = exc(
        fx.ug_call(OWNER, 3, |d| {
            d.write_strong_binder(Some(&SpIBinder::new_local(DummyThread)));
            d.write_i32(OWNER);
            d.write_string16(Some("com.tgt"));
            write_typed_object(d, Some(&u("content://docs/o")));
            d.write_i32(R);
            d.write_i32(0);
            d.write_i32(0);
        })
        .unwrap_err(),
    );
    assert!(msg.starts_with("Unknown owner: "));
    // the owner token is dropped (the activity is gone): its grants go
    drop(token);
    assert_eq!(fx.am_check(TGT, "content://docs/o", TGT, R), -1);
}

#[test]
fn revoking_from_an_owner_by_uri() {
    let fx = Fx::new();
    let token = fx.svc.new_owner_token("drag");
    fx.svc.grant_unchecked_from_intent(
        Some(&{
            let mut n = NeededUriGrants::new("com.tgt", TGT, R | W);
            n.uris.insert(GrantUri::new(0, u("content://docs/d1"), 0));
            n.uris.insert(GrantUri::new(0, u("content://docs/d2"), 0));
            n
        }),
        Some(&token),
    );
    assert_eq!(fx.am_check(TGT, "content://docs/d1", TGT, R | W), 0);
    fx.svc.revoke_from_owner(&token, Some(&u("content://docs/d1")), R | W, 0, None, USER_ALL).unwrap();
    assert_eq!(fx.am_check(TGT, "content://docs/d1", TGT, R), -1);
    assert_eq!(fx.am_check(TGT, "content://docs/d2", TGT, R), 0);
    fx.svc.remove_owner_permissions(&token);
    assert_eq!(fx.am_check(TGT, "content://docs/d2", TGT, R), -1);
}

#[test]
fn check_grant_uri_permission_ignore_non_system_over_the_wire() {
    let fx = Fx::new();
    let call = |uid: i32| -> i32 {
        let mut r = fx
            .ug_call(uid, 7, |d| {
                d.write_i32(OWNER);
                d.write_string16(Some("com.tgt"));
                write_typed_object(d, Some(&u("content://docs/a")));
                d.write_i32(R);
                d.write_i32(0);
            })
            .unwrap();
        r.read_i32().unwrap()
    };
    assert_eq!(call(SRC), -1, "INVALID_UID for an ordinary app");
    assert_eq!(call(SYSTEM_UID), TGT);
}

#[test]
fn persisted_grants_survive_a_restart_through_the_store() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R | P).unwrap();
    fx.take(TGT, "content://docs/f", R, None).unwrap();
    assert_eq!(fx.svc.persist_now().unwrap(), 1);
    assert!(fx.store.text.lock().unwrap().as_ref().unwrap().starts_with("rbpi-uri-grants 1\n"));
    // "reboot": a new service over the same store and the same world
    let again = UriGrantsService::new(fx.env.clone(), Some(fx.store.clone()));
    assert_eq!(again.restore().unwrap(), 1);
    assert!(again.check_uri_permission(&GrantUri::new(0, u("content://docs/f"), 0), TGT, R, false).unwrap());
    assert!(!again.check_uri_permission(&GrantUri::new(0, u("content://docs/other"), 0), TGT, R, false).unwrap());
}

#[test]
fn a_force_stop_removes_transient_grants_but_keeps_persisted_ones() {
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/transient", R).unwrap();
    fx.am_grant(OWNER, "com.tgt", "content://docs/persisted", R | P).unwrap();
    fx.take(TGT, "content://docs/persisted", R, None).unwrap();
    // AMS finishForceStopPackageLocked -> removeUriPermissionsForPackage(package, user, persistable = false, targetOnly = false)
    let handler = fx.svc.am_handler();
    rbsvc_am::CodeHandler::package_force_stopped(&*handler, "com.tgt", 0);
    assert_eq!(fx.am_check(TGT, "content://docs/transient", TGT, R), -1);
    assert_eq!(fx.am_check(TGT, "content://docs/persisted", TGT, R), 0);
}

#[test]
fn intents_to_launch_collect_and_grant_what_they_carry() {
    let fx = Fx::new();
    let mut i = Intent::with_action_and_data("VIEW", u("content://docs/shared"));
    i.set_flags(R);
    // the task manager's flow: check as the sender, grant to the target with an owner (the activity)
    let needed = fx.svc.check_grant_from_intent(Some(&i), OWNER, "com.tgt", 0, None, None).unwrap().expect("something to grant");
    let owner = fx.svc.new_owner_token("ActivityRecord");
    fx.svc.grant_unchecked_from_intent(Some(&needed), Some(&owner));
    assert_eq!(fx.am_check(TGT, "content://docs/shared", TGT, R), 0);
    drop(owner);
    assert_eq!(fx.am_check(TGT, "content://docs/shared", TGT, R), -1, "the grant lived as long as the activity");
}

#[test]
fn the_service_name_and_descriptor() {
    assert_eq!(URI_GRANTS_SERVICE_NAME, "uri_grants");
    let fx = Fx::new();
    assert_eq!(fx.ug.interface_descriptor().unwrap(), "android.app.IUriGrantsManager");
    // an unknown transaction code / wrong interface
    let mut d = Parcel::new();
    d.write_interface_token("wrong");
    let r = with_calling_identity(1, 10000, || fx.ug.transact(1, &d, 0)).unwrap();
    let mut r = r;
    assert!(Status::read_header(&mut r).is_err());
    let _ = Mutex::new(0);
}

#[test]
fn a_full_uninstall_removes_grants_from_and_to_the_package_even_persisted_ones() {
    use rbsvc_am::ProcessEventsSink;
    let fx = Fx::new();
    fx.am_grant(OWNER, "com.tgt", "content://docs/f", R | P).unwrap();
    fx.take(TGT, "content://docs/f", R, None).unwrap();
    let pi = rbpi::svc::PendingIntentService::new(Arc::new(rbpi::svc::fakes::FakeEnv::new()));
    let ev = rbpi::svc::events::PackageEvents { pi, uri: fx.svc.clone() };
    // an update is not an uninstall
    ev.broadcast_side_effect(&rbbcast::SideEffect::PackageRemoved { package: "com.tgt".into(), uid: TGT, user: 0, replacing: true, kill_process: false, full_uninstall: false });
    assert_eq!(fx.am_check(TGT, "content://docs/f", TGT, R), 0);
    ev.broadcast_side_effect(&rbbcast::SideEffect::PackageRemoved { package: "com.tgt".into(), uid: TGT, user: 0, replacing: false, kill_process: true, full_uninstall: true });
    assert_eq!(fx.am_check(TGT, "content://docs/f", TGT, R), -1);
    assert!(fx.svc.with_grants(|g| g.is_empty()));
}
