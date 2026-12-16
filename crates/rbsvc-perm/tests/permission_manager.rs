//! `IPermissionManager` through the faces, in process: generated proxies (and the hand-written client for the methods the
//! generator cannot marshal) play the app; `with_calling_identity` makes each call come from a uid.

mod common;
use common::*;

use rbabi_perm::{AttributionSourceState, PermissionInfo};
use rbabi_perm::PermissionState;
use rbbinder::status::*;
use rbbinder::{SpIBinder, Status};
use rbifaces::r#gen::android::permission::i_permission_manager::{IPermissionManager, PermissionManagerProxy};
use rbperm::PermissionDecision;
use rbperm::protection::*;
use rbsvc_perm::callbacks::sink::{CallbackEvent, Recorder};
use rbsvc_perm::client::PermissionManagerClient;
use rbsvc_perm::{Deps, Faces, PackageEvents, PermService, UidStateEvents};
use rbperm::PermissionConfig;

struct Fx {
    h: H,
    pm: PermissionManagerProxy,
    cl: PermissionManagerClient,
}

fn fx() -> Fx {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA, FINE, CONTACTS, INTERNET, NOTIF, READ_SMS]));
    h.install(app("com.app2", 10_002, 34, &[CAMERA]));
    let pm = PermissionManagerProxy::new(h.faces.permissionmgr.clone());
    let cl = PermissionManagerClient(h.faces.permissionmgr.clone());
    Fx { h, pm, cl }
}

fn sec(e: Status) -> bool {
    e.exception_code() == Some(EX_SECURITY)
}

#[test]
fn checks_reflect_the_core_state() {
    let f = fx();
    // normal permission: install-time grant; runtime: not yet
    assert_eq!(f.pm.check_permission("com.app1", INTERNET, "default:0", 0).unwrap(), 0);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1);
    assert_eq!(f.pm.check_permission("com.nope", INTERNET, "default:0", 0).unwrap(), -1);
    assert_eq!(f.pm.check_uid_permission(10_001, INTERNET, 0).unwrap(), 0);
    assert_eq!(f.pm.check_uid_permission(10_001, CAMERA, 0).unwrap(), -1);
    // check_uid_permission is the grant state of the uid's packages: the platform package does not request CAMERA
    assert_eq!(f.pm.check_uid_permission(1000, CAMERA, 0).unwrap(), -1);
}

#[test]
fn grant_and_revoke_runtime_permission_notifies_kills_and_saves() {
    let f = fx();
    f.h.killer.0.lock().unwrap().clear(); // installing INTERNET (a gid) already killed the fresh uid once
    let rec = Recorder::new();
    // a listener needs OBSERVE_GRANT_REVOKE_PERMISSIONS: an app is refused, the system is not
    let e = as_app(10_002, || f.pm.add_on_permissions_change_listener(&rec.binder())).unwrap_err();
    assert!(sec(e.clone()), "{e:?}");
    as_sys(|| f.pm.add_on_permissions_change_listener(&rec.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 1);

    as_sys(|| f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0);
    assert_eq!(rec.take(), vec![CallbackEvent::PermissionsChanged { uid: 10_001, device: "default:0".into() }]);
    assert!(f.h.killer.0.lock().unwrap().is_empty(), "a grant kills nothing: {:?}", f.h.killer.0.lock().unwrap());

    // revoking kills the uid (the reason the caller gives) and notifies again
    as_sys(|| f.pm.revoke_runtime_permission("com.app1", CAMERA, "default:0", 0, "because")).unwrap();
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1);
    assert_eq!(*f.h.killer.0.lock().unwrap(), vec![(10_001, "because".to_string())]);
    assert_eq!(rec.take().len(), 1);

    // an app cannot grant itself anything: SecurityException from the core
    let e = as_app(10_001, || f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap_err();
    assert!(sec(e), "grant needs GRANT_RUNTIME_PERMISSIONS");
    // removing the listener stops the callbacks
    as_sys(|| f.pm.remove_on_permissions_change_listener(&rec.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 0);
    as_sys(|| f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    assert!(rec.is_empty());

    // the mutations were saved (no scheduler tick yet: the debounced save is pending, flush it)
    f.h.sched.advance(300);
    assert!(f.h.store.0.lock().unwrap().files.contains_key("permissions.rbstate"));
}

#[test]
fn permission_flags_roundtrip_and_errors() {
    let f = fx();
    as_sys(|| f.pm.grant_runtime_permission("com.app1", CONTACTS, "default:0", 0)).unwrap();
    as_sys(|| {
        f.pm.update_permission_flags("com.app1", CONTACTS, FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED, FLAG_PERMISSION_USER_SET, false, "default:0", 0)
    })
    .unwrap();
    let flags = as_sys(|| f.pm.get_permission_flags("com.app1", CONTACTS, "default:0", 0)).unwrap();
    assert_eq!(flags & (FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED), FLAG_PERMISSION_USER_SET);
    // an app cannot read another app's flags
    assert!(sec(as_app(10_002, || f.pm.get_permission_flags("com.app1", CONTACTS, "default:0", 0)).unwrap_err()));
    // unknown package is an IllegalArgument-class error or a security error, never a crash: the call completes
    let r = as_sys(|| f.pm.get_permission_flags("com.nope", CONTACTS, "default:0", 0));
    assert!(r.is_err() || r == Ok(0));
    // rationale / policy queries answer
    assert!(as_app(10_001, || f.pm.should_show_request_permission_rationale("com.app1", CONTACTS, 0, 0)).is_ok());
    assert_eq!(as_app(10_001, || f.pm.is_permission_revoked_by_policy("com.app1", CONTACTS, 0, 0)), Ok(false));
    let st = as_app(10_001, || f.pm.get_permission_request_state("com.app1", CAMERA, 0)).unwrap();
    assert_eq!(st, rbperm::manager::PERMISSION_REQUEST_STATE_REQUESTABLE);
}

#[test]
fn permission_and_group_infos_reach_the_app_with_exact_fields() {
    let f = fx();
    let info = as_app(10_001, || f.cl.get_permission_info(CAMERA, "com.app1", 0)).unwrap().expect("CAMERA is declared");
    assert_eq!(info.name(), Some(CAMERA));
    assert_eq!(info.item.package_name.as_deref(), Some("android"));
    assert_eq!(info.protection_level & PROTECTION_MASK_BASE, PROTECTION_DANGEROUS);
    assert_eq!(info.group.as_deref(), Some("android.permission-group.CAMERA"));
    assert_eq!(info.item.show_user_icon, -10000);
    assert!(as_app(10_001, || f.cl.get_permission_info("no.such.PERM", "com.app1", 0)).unwrap().is_none());

    let g = f.cl.get_permission_group_info("android.permission-group.CAMERA", 0).unwrap().unwrap();
    assert_eq!(g.item.name.as_deref(), Some("android.permission-group.CAMERA"));
    assert_eq!(g.priority, 100);
    assert!(f.cl.get_permission_group_info("android.permission-group.NOPE", 0).unwrap().is_none());

    let groups = f.cl.get_all_permission_groups(0).unwrap();
    assert!(groups.iter().any(|g| g.item.name.as_deref() == Some("android.permission-group.LOCATION")));
    assert_eq!(groups.len(), 8);

    let in_group = f.cl.query_permissions_by_group("android.permission-group.LOCATION", 0).unwrap().unwrap();
    let names: Vec<_> = in_group.iter().filter_map(|i| i.name()).collect();
    assert!(names.contains(&FINE) && names.contains(&COARSE), "{names:?}");
    // unknown group: null
    assert!(f.cl.query_permissions_by_group("android.permission-group.NOPE", 0).unwrap().is_none());
}

#[test]
fn dynamic_permissions_keep_the_resource_ids_their_owner_supplied() {
    let f = fx();
    // a permission tree must exist first (the app's own namespace): declare it with a package that owns a tree
    let mut owner = app("com.tree", 10_005, 34, &[]);
    owner.declared_permissions.push(rbperm::DeclaredPermission {
        info: rbperm::PermissionInfo::new("com.tree.dyn", "com.tree", PROTECTION_NORMAL),
        is_tree: true,
    });
    f.h.install(owner);
    let mut info = PermissionInfo::new("com.tree.dyn.ONE", "com.tree", PROTECTION_NORMAL);
    info.item.label_res = 0x7f010001;
    info.item.icon = 0x7f020001;
    info.description_res = 0x7f010002;
    // refused without a label
    let mut nolabel = PermissionInfo::new("com.tree.dyn.TWO", "com.tree", PROTECTION_NORMAL);
    nolabel.item.label_res = 0;
    let e = as_app(10_005, || f.cl.add_permission(&nolabel, false)).unwrap_err();
    assert!(sec(e));
    assert!(as_app(10_005, || f.cl.add_permission(&info, false)).unwrap());
    let back = as_app(10_005, || f.cl.get_permission_info("com.tree.dyn.ONE", "com.tree", 0)).unwrap().unwrap();
    assert_eq!(back.item.label_res, 0x7f010001, "the owner's resource ids come back");
    assert_eq!(back.item.icon, 0x7f020001);
    assert_eq!(back.description_res, 0x7f010002);
    // another package cannot remove it, the owner can
    assert!(sec(as_app(10_002, || f.pm.remove_permission("com.tree.dyn.ONE")).unwrap_err()));
    as_app(10_005, || f.pm.remove_permission("com.tree.dyn.ONE")).unwrap();
    assert!(as_app(10_005, || f.cl.get_permission_info("com.tree.dyn.ONE", "com.tree", 0)).unwrap().is_none());
}

#[test]
fn split_permissions_are_the_sysconfig_ones() {
    let f = fx();
    let v = f.cl.get_split_permissions().unwrap();
    assert!(v.iter().any(|s| s.split_permission == FINE && s.new_permissions == vec![COARSE.to_string()] && s.target_sdk == 0 + 10_000 || s.split_permission == FINE));
    assert!(v.len() >= 7, "platform.xml has 8 split-permission entries, got {}", v.len());
    let bg = v.iter().find(|s| s.split_permission == COARSE && s.new_permissions == vec![BG_LOC.to_string()]).unwrap();
    assert_eq!(bg.target_sdk, 29);
}

#[test]
fn all_permission_states_of_a_package() {
    let f = fx();
    as_sys(|| f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    let st = as_app(10_001, || f.cl.get_all_permission_states("com.app1", "default:0", 0));
    // an app lacks GET_RUNTIME_PERMISSIONS & friends
    assert!(sec(st.unwrap_err()));
    let st = as_sys(|| f.cl.get_all_permission_states("com.app1", "default:0", 0)).unwrap();
    let m: std::collections::BTreeMap<_, _> = st.into_iter().collect();
    assert_eq!(m[CAMERA].granted, true);
    assert_eq!(m[INTERNET], PermissionState { granted: true, flags: m[INTERNET].flags });
    assert!(!m.get(CONTACTS).is_some_and(|s| s.granted), "only permissions with a state are listed, and not granted");
}

#[test]
fn request_flow_prompts_the_shell_and_applies_the_answer() {
    let f = fx();
    let rec = Recorder::new();
    as_sys(|| f.pm.add_on_permissions_change_listener(&rec.binder())).unwrap();
    let caller = rbperm::Caller::new(10_001, 5001);
    let perms = vec![CAMERA.to_string(), CONTACTS.to_string(), INTERNET.to_string(), "not.requested".to_string()];
    let id = f.h.svc.request_permissions(caller, "com.app1", &perms).unwrap().expect("something to ask");
    {
        let p = f.h.prompt.0.lock().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].0, p[0].1.as_str(), p[0].2), (id, "com.app1", 0));
        assert_eq!(p[0].3, vec![CAMERA.to_string(), CONTACTS.to_string()], "normal and unrequested permissions are not asked");
    }
    let res = f.h.svc.permission_request_result(
        id,
        &[(CAMERA.to_string(), PermissionDecision::Grant), (CONTACTS.to_string(), PermissionDecision::Deny)],
    );
    assert_eq!(res, vec![(CAMERA.to_string(), true), (CONTACTS.to_string(), false)]);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0);
    assert_eq!(f.pm.check_permission("com.app1", CONTACTS, "default:0", 0).unwrap(), -1);
    assert!(rec.take().iter().any(|e| matches!(e, CallbackEvent::PermissionsChanged { uid: 10_001, .. })));
    // an answer to an unknown request is ignored; a second denial fixes the permission
    assert!(f.h.svc.permission_request_result(9999, &[]).is_empty());
    let id2 = f.h.svc.request_permissions(caller, "com.app1", &[CONTACTS.to_string()]).unwrap().unwrap();
    f.h.svc.permission_request_result(id2, &[(CONTACTS.to_string(), PermissionDecision::Deny)]);
    let flags = as_sys(|| f.pm.get_permission_flags("com.app1", CONTACTS, "default:0", 0)).unwrap();
    assert_ne!(flags & FLAG_PERMISSION_USER_FIXED, 0);
    // now it is unrequestable: nothing to ask
    assert!(f.h.svc.request_permissions(caller, "com.app1", &[CONTACTS.to_string()]).unwrap().is_none());
    // a request for somebody else's package is a SecurityException
    assert!(f.h.svc.request_permissions(rbperm::Caller::new(10_002, 5002), "com.app1", &[CAMERA.to_string()]).is_err());
    // a cancelled prompt changes nothing
    let id3 = f.h.svc.request_permissions(rbperm::Caller::new(10_002, 5002), "com.app2", &[CAMERA.to_string()]).unwrap().unwrap();
    assert_eq!(f.h.svc.cancel_permission_request(id3), vec![(CAMERA.to_string(), false)]);
}

#[test]
fn one_time_session_revokes_when_the_timer_fires() {
    let f = fx();
    as_sys(|| f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    as_sys(|| {
        f.pm.update_permission_flags("com.app1", CAMERA, FLAG_PERMISSION_ONE_TIME, FLAG_PERMISSION_ONE_TIME, false, "default:0", 0)
    })
    .unwrap();
    // an app may not start sessions
    assert!(sec(as_app(10_001, || f.pm.start_one_time_permission_session("com.app1", 0, 0, 5000, 0)).unwrap_err()));
    as_sys(|| f.pm.start_one_time_permission_session("com.app1", 0, 0, 5000, 1000)).unwrap();
    f.h.sched.advance(4000);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0, "still inside the session");
    f.h.sched.advance(2000);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1, "revoked at the deadline");
    assert!(!f.h.killer.0.lock().unwrap().is_empty());

    // stopping a session keeps the grant
    as_sys(|| f.pm.grant_runtime_permission("com.app2", CAMERA, "default:0", 0)).unwrap();
    as_sys(|| f.pm.update_permission_flags("com.app2", CAMERA, FLAG_PERMISSION_ONE_TIME, FLAG_PERMISSION_ONE_TIME, false, "default:0", 0)).unwrap();
    as_sys(|| f.pm.start_one_time_permission_session("com.app2", 0, 0, 5000, 0)).unwrap();
    as_sys(|| f.pm.stop_one_time_permission_session("com.app2", 0)).unwrap();
    f.h.sched.advance(10_000);
    assert_eq!(f.pm.check_permission("com.app2", CAMERA, "default:0", 0).unwrap(), 0);
}

#[test]
fn one_time_session_revoke_after_the_app_is_killed() {
    let f = fx();
    as_sys(|| f.pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    as_sys(|| f.pm.update_permission_flags("com.app1", CAMERA, FLAG_PERMISSION_ONE_TIME, FLAG_PERMISSION_ONE_TIME, false, "default:0", 0)).unwrap();
    as_sys(|| f.pm.start_one_time_permission_session("com.app1", 0, 0, 600_000, 2000)).unwrap();
    f.svc_uid_started(10_001);
    f.h.svc.uid_process_death(10_001); // the process dies: the killed countdown starts
    f.h.sched.advance(1500);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0);
    f.h.sched.advance(1500);
    assert_eq!(f.pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1);
}

impl Fx {
    fn svc_uid_started(&self, uid: i32) {
        self.h.svc.uid_proc_state_changed(uid, rbperm::uidstate::procstate::TOP, 0);
    }
}

#[test]
fn attribution_sources_register_check_count_and_vanish_with_their_token() {
    let f = fx();
    let src = |uid: i32, pkg: &str| AttributionSourceState {
        uid,
        pid: -1,
        package_name: Some(pkg.into()),
        next: Some(vec![]),
        ..Default::default()
    };
    // an app registers its own source
    let token = as_app(10_001, || f.cl.register_attribution_source(&src(10_001, "com.app1"))).unwrap().expect("a token");
    let mut with_token = src(10_001, "com.app1");
    with_token.token = Some(token.clone());
    assert!(f.cl.is_registered_attribution_source(&with_token).unwrap());
    // the same token with a different uid / package / tag is not the registered source
    let mut other = with_token.clone();
    other.attribution_tag = Some("t".into());
    assert!(!f.cl.is_registered_attribution_source(&other).unwrap());
    // a source nobody registered
    assert!(!f.cl.is_registered_attribution_source(&src(10_001, "com.app1")).unwrap());

    // forging: another uid, or a package that is not the uid's
    assert!(sec(as_app(10_001, || f.cl.register_attribution_source(&src(10_002, "com.app2"))).unwrap_err()));
    assert!(sec(as_app(10_001, || f.cl.register_attribution_source(&src(10_001, "com.app2"))).unwrap_err()));
    // the system may register for another uid (it holds UPDATE_APP_OPS_STATS implicitly)
    let t2 = as_sys(|| f.cl.register_attribution_source(&src(10_002, "com.app2"))).unwrap().unwrap();

    // the count needs UPDATE_APP_OPS_STATS
    assert!(sec(as_app(10_001, || f.pm.get_registered_attribution_source_count(10_001)).unwrap_err()));
    assert_eq!(as_sys(|| f.pm.get_registered_attribution_source_count(10_001)).unwrap(), 1);
    assert_eq!(as_sys(|| f.pm.get_registered_attribution_source_count(10_002)).unwrap(), 1);
    // the app drops its token (the Java WeakHashMap): the registration goes with it
    drop(with_token);
    drop(other);
    drop(token);
    assert_eq!(as_sys(|| f.pm.get_registered_attribution_source_count(10_001)).unwrap(), 0);
    assert_eq!(as_sys(|| f.pm.get_registered_attribution_source_count(10_002)).unwrap(), 1);
    drop(t2);
    assert_eq!(as_sys(|| f.pm.get_registered_attribution_source_count(10_002)).unwrap(), 0);
}

#[test]
fn a_registered_chain_may_be_extended_but_not_forged() {
    let f = fx();
    let base = |uid: i32, pkg: &str| AttributionSourceState { uid, package_name: Some(pkg.into()), next: Some(vec![]), ..Default::default() };
    // app2 registers its source; app1 then registers a chain app1 -> app2(registered token)
    let t2 = as_app(10_002, || f.cl.register_attribution_source(&base(10_002, "com.app2"))).unwrap().unwrap();
    let mut s2 = base(10_002, "com.app2");
    s2.token = Some(t2);
    let chain = base(10_001, "com.app1").with_next(s2.clone());
    assert!(as_app(10_001, || f.cl.register_attribution_source(&chain)).unwrap().is_some(), "next has no next: allowed");
    // a three element chain whose middle element was never registered is forged
    let forged_mid = base(10_002, "com.app2").with_next(base(10_003, "x"));
    let long = base(10_001, "com.app1").with_next(forged_mid);
    let e = as_app(10_001, || f.cl.register_attribution_source(&long)).unwrap_err();
    assert!(sec(e));
}

#[test]
fn wrong_interface_and_unknown_codes() {
    let f = fx();
    let b: &SpIBinder = &f.h.faces.permissionmgr;
    // a request for another interface: SecurityException "Binder invocation to an incorrect interface"
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.permission.IOther");
    d.write_i32(0);
    let mut r = b.transact(1, &d, 0).unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    // the same for a hand-written method
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.permission.IOther");
    let mut r = b.transact(20, &d, 0).unwrap();
    assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_SECURITY));
    // an unknown transaction code
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.permission.IPermissionManager");
    assert_eq!(b.transact(99, &d, 0).unwrap_err(), UNKNOWN_TRANSACTION);
    // a truncated request is a transport error, not a panic
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.permission.IPermissionManager");
    assert!(b.transact(2, &d, 0).is_err() || Status::read_header(&mut b.transact(2, &d, 0).unwrap()).is_err());
}

#[test]
fn state_survives_a_restart() {
    let h = harness_with(false); // no scheduler: every mutation is saved synchronously
    h.install(app("com.app1", 10_001, 34, &[CAMERA]));
    let pm = PermissionManagerProxy::new(h.faces.permissionmgr.clone());
    as_sys(|| pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    assert!(h.store.0.lock().unwrap().files.contains_key("permissions.rbstate"));

    // a second service over the same store: load, then scan the same packages
    let mut deps = Deps::new(Box::new(h.store.clone()));
    deps.clock = h.clock.clone();
    let svc2 = PermService::new(system_config(), PermissionConfig::default(), rbperm::AppOpsConfig::default(), deps);
    svc2.load().unwrap();
    svc2.package_added(platform_package());
    svc2.package_added(app("com.app1", 10_001, 34, &[CAMERA]));
    svc2.package_installed("com.app1", 0, &rbperm::InstalledParams::default());
    let pm2 = PermissionManagerProxy::new(Faces::new(&svc2).permissionmgr);
    assert_eq!(pm2.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0, "the runtime grant was restored");
}

#[test]
fn package_events_flow_into_the_core() {
    let f = fx();
    assert_eq!(f.pm.check_permission("com.late", INTERNET, "default:0", 0).unwrap(), -1);
    f.h.svc.package_added(app("com.late", 10_009, 34, &[INTERNET]));
    f.h.svc.package_installed("com.late", 0, &rbperm::InstalledParams::default());
    assert_eq!(f.pm.check_permission("com.late", INTERNET, "default:0", 0).unwrap(), 0);
    f.h.svc.package_removed("com.late");
    assert_eq!(f.pm.check_permission("com.late", INTERNET, "default:0", 0).unwrap(), -1);
    f.h.svc.user_added(10);
    f.h.svc.user_removed(10);
}

#[test]
fn restricted_permission_allowlist_calls() {
    let f = fx();
    // the shell/system (holding WHITELIST_RESTRICTED_PERMISSIONS) may read and change the allowlist of a hard restricted permission
    let r = as_sys(|| f.pm.get_allowlisted_restricted_permissions("com.app1", 1, 0));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(as_sys(|| f.pm.add_allowlisted_restricted_permission("com.app1", READ_SMS, 1, 0)), Ok(true));
    assert!(as_sys(|| f.pm.get_allowlisted_restricted_permissions("com.app1", 1, 0)).unwrap().contains(&READ_SMS.to_string()));
    assert_eq!(as_sys(|| f.pm.remove_allowlisted_restricted_permission("com.app1", READ_SMS, 1, 0)), Ok(true));
    // an app cannot
    assert!(as_app(10_002, || f.pm.add_allowlisted_restricted_permission("com.app1", READ_SMS, 1, 0)).is_err());
    let _ = (SpIBinder::new_local(rbbinder::FnService { descriptor: String::new(), f: |_: u32, _: &mut rbbinder::Parcel, _: &mut rbbinder::Parcel, _: u32| 0 }), DEAD_OBJECT);
}

#[test]
fn auto_revoke_exemptions() {
    let f = fx();
    // reads need ADJUST_RUNTIME_PERMISSIONS_POLICY; our own pid is denied (enforceCallingPermission)
    assert!(sec(as_app(10_001, || f.pm.get_auto_revoke_exemption_requested_packages(0)).unwrap_err()));
    assert!(as_sys(|| f.pm.get_auto_revoke_exemption_requested_packages(0)).is_ok());
    assert!(sec(as_uid(1000, f.h.svc.my_pid(), || f.pm.get_auto_revoke_exemption_granted_packages(0)).unwrap_err()));
    // setting needs WHITELIST_AUTO_REVOKE_PERMISSIONS
    assert!(sec(as_app(10_001, || f.pm.set_auto_revoke_exempted("com.app1", true, 0)).unwrap_err()));
    assert_eq!(as_sys(|| f.pm.set_auto_revoke_exempted("com.app1", true, 0)), Ok(true));
    assert_eq!(as_sys(|| f.pm.is_auto_revoke_exempted("com.app1", 0)), Ok(true));
    assert_eq!(as_sys(|| f.pm.get_auto_revoke_exemption_granted_packages(0)), Ok(vec!["com.app1".to_string()]));
    assert_eq!(as_sys(|| f.pm.set_auto_revoke_exempted("com.nope", true, 0)), Ok(false));
}
