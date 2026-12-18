//! The platform side of what microG needs (docs/GOOGLE.md section 4): the account manager's view of the package manager, the activity
//! manager (binding an authenticator's service, the change broadcasts) and the permission service, and the location manager's
//! permission checks. `wire` is called once, when the activity manager exists.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbabi_intent::{ComponentName, Intent};
use rbbinder::parcelable::Parcelable;
use rbbinder::{Parcel, SpIBinder};
use rbbcast::{BroadcastArgs, Intent as BcIntent};
use rbsvc_pm::service::Shared;
use rbsvc_pm::traits::PermissionHost;

use crate::accountface::{authenticator_candidates, read_authenticators, AccountEnv, AuthType, AUTHENTICATOR_ACTION};
use crate::locationface::LocationEnv;
use crate::permglue::PermGlue;

pub struct SysEnv {
    pm: Arc<Shared>,
    am: Arc<rbsvc_am::Core>,
    perm: Arc<PermGlue>,
    cache: Mutex<(u64, Vec<AuthType>)>,
    conns: Mutex<HashMap<(String, String), SpIBinder>>,
}

pub fn wire(pm: &Arc<Shared>, am: &Arc<rbsvc_am::Core>, perm: &Arc<PermGlue>) {
    let env = Arc::new(SysEnv { pm: pm.clone(), am: am.clone(), perm: perm.clone(), cache: Mutex::new((u64::MAX, vec![])), conns: Mutex::new(HashMap::new()) });
    crate::accountface::global().set_env(env.clone());
    crate::locationface::global().set_env(env);
}

impl LocationEnv for SysEnv {
    fn has_permission(&self, uid: i32, permission: &str) -> bool {
        self.perm.check_uid_permission(uid, permission)
    }
}

impl AccountEnv for SysEnv {
    fn authenticators(&self, _user: i32) -> Vec<AuthType> {
        let (generation, candidates) = self.pm.with_pm(|pm| (pm.generation(), authenticator_candidates(pm)));
        {
            let c = self.cache.lock().unwrap();
            if c.0 == generation {
                return c.1.clone();
            }
        }
        // the APKs are opened with the package manager's lock released
        let list = read_authenticators(candidates);
        *self.cache.lock().unwrap() = (generation, list.clone());
        list
    }

    fn has_permission(&self, uid: i32, permission: &str) -> bool {
        self.perm.check_uid_permission(uid, permission)
    }

    fn is_privileged(&self, uid: i32) -> bool {
        self.pm.with_pm(|pm| pm.get_packages_for_uid(rbpm::Caller::system(), uid).unwrap_or_default().iter().any(|n| pm.package_setting(n).is_some_and(|ps| ps.is_privileged())))
    }

    fn bind(&self, a: &AuthType, user: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        // `IServiceConnection.connected(in ComponentName name, IBinder service, boolean dead)` (oneway, code 1)
        let slot: Arc<Mutex<Option<Box<dyn FnOnce(Option<SpIBinder>) + Send>>>> = Arc::new(Mutex::new(Some(done)));
        let s2 = slot.clone();
        let conn = SpIBinder::new_local(rbbinder::binder::FnService {
            descriptor: "android.app.IServiceConnection".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                if code == 1 && d.enforce_interface("android.app.IServiceConnection") {
                    let _ = d.read_i32();
                    let _ = ComponentName::read_from_parcel(d);
                    let b = d.read_strong_binder().ok().flatten();
                    if let Some(cb) = s2.lock().unwrap().take() {
                        cb(b);
                    }
                }
                0
            },
        });
        self.conns.lock().unwrap().insert((a.package.clone(), a.class.clone()), conn.clone());
        let am = self.am.clone();
        let (package, class) = (a.package.clone(), a.class.clone());
        std::thread::spawn(move || {
            for _ in 0..70 {
                let mut intent = Intent::with_action(AUTHENTICATOR_ACTION);
                intent.set_component(Some(ComponentName::new(&package, &class)));
                match am.bind_service_as_system(intent, None, &conn, 1 /* BIND_AUTO_CREATE */, "android", user) {
                    Ok(1) => return,
                    Ok(rbsvc_am::ops::BIND_SYSTEM_RETRY) => std::thread::sleep(std::time::Duration::from_millis(250)),
                    other => {
                        eprintln!("rbserver: accounts: binding {package}/{class} failed: {other:?}");
                        break;
                    }
                }
            }
            if let Some(cb) = slot.lock().unwrap().take() {
                cb(None);
            }
        });
    }

    fn unbind(&self, a: &AuthType, _user: i32) {
        if let Some(c) = self.conns.lock().unwrap().remove(&(a.package.clone(), a.class.clone())) {
            self.am.unbind_service(&c);
        }
    }

    fn broadcast(&self, action: &str, user: i32) {
        let am = self.am.clone();
        let action = action.to_string();
        std::thread::spawn(move || {
            let mut i = BcIntent::new(&action);
            i.flags |= rbbcast::consts::flags::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
            let mut a = BroadcastArgs::new(i, 1000, 0);
            a.user_id = user.max(0);
            a.caller_package = Some("android".into());
            if let Err(e) = am.broadcast_from_system(a) {
                eprintln!("rbserver: accounts: broadcast {action} failed: {e:?}");
            }
        });
    }
}
