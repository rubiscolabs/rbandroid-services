//! The binder context manager, after AOSP's `cmds/servicemanager/ServiceManager.cpp`
//! (Android 16 QPR2): a registry from name to binder that apps and daemons use to
//! find each other. Same wire interface (`android.os.IServiceManager`) so the real
//! Java `ServiceManager` and libbinder talk to it unchanged.
//!
//! Differences from AOSP on purpose: no SELinux (`checkServiceAccess` always allows),
//! no VINTF manifest yet (`isDeclared` is answered by an optional [`Declared`] provider),
//! lazy-service callbacks are accepted and ignored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use rbbinder::status::*;
use rbbinder::{
    DeathRecipient, Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY, FIRST_CALL_TRANSACTION,
};

pub mod vintf;
pub use vintf::VintfDeclared;

pub const DESCRIPTOR: &str = "android.os.IServiceManager";
pub const CALLBACK_DESCRIPTOR: &str = "android.os.IServiceCallback";

/// Transaction codes: declaration order in IServiceManager.aidl, starting at 1.
pub mod tx {
    use super::FIRST_CALL_TRANSACTION as F;
    pub const GET_SERVICE: u32 = F;
    pub const GET_SERVICE2: u32 = F + 1;
    pub const CHECK_SERVICE: u32 = F + 2;
    pub const CHECK_SERVICE2: u32 = F + 3;
    pub const ADD_SERVICE: u32 = F + 4;
    pub const LIST_SERVICES: u32 = F + 5;
    pub const REGISTER_FOR_NOTIFICATIONS: u32 = F + 6;
    pub const UNREGISTER_FOR_NOTIFICATIONS: u32 = F + 7;
    pub const IS_DECLARED: u32 = F + 8;
    pub const GET_DECLARED_INSTANCES: u32 = F + 9;
    pub const UPDATABLE_VIA_APEX: u32 = F + 10;
    pub const GET_UPDATABLE_NAMES: u32 = F + 11;
    pub const GET_CONNECTION_INFO: u32 = F + 12;
    pub const REGISTER_CLIENT_CALLBACK: u32 = F + 13;
    pub const TRY_UNREGISTER_SERVICE: u32 = F + 14;
    pub const GET_SERVICE_DEBUG_INFO: u32 = F + 15;
    pub const CHECK_SERVICE_ACCESS: u32 = F + 16;
}

pub const AID_APP: u32 = 10000;
pub const AID_ISOLATED_START: u32 = 90000;
pub const AID_ISOLATED_END: u32 = 99999;
pub const AID_USER_OFFSET: u32 = 100000;

pub const DUMP_FLAG_PRIORITY_ALL: i32 = 0b1111;

/// Answers `isDeclared` and friends (a VINTF manifest, later).
pub trait Declared: Send + Sync + 'static {
    fn is_declared(&self, name: &str) -> bool;
    fn declared_instances(&self, iface: &str) -> Vec<String>;
}

fn app_id(uid: u32) -> u32 {
    uid % AID_USER_OFFSET
}
fn is_isolated(uid: u32) -> bool {
    (AID_ISOLATED_START..=AID_ISOLATED_END).contains(&app_id(uid))
}

pub fn is_valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 127
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/'))
}

struct Entry {
    binder: SpIBinder,
    allow_isolated: bool,
    dump_priority: i32,
    death: Option<u64>,
}

#[derive(Default)]
struct State {
    services: HashMap<String, Entry>,
    callbacks: HashMap<String, Vec<SpIBinder>>,
}

struct Inner {
    state: Mutex<State>,
    declared: Option<Box<dyn Declared>>,
}

/// The service manager object. Wrap in `Arc` and make it the context manager.
#[derive(Clone)]
pub struct ServiceManager(Arc<Inner>);

impl Default for ServiceManager {
    fn default() -> Self {
        Self::new()
    }
}

struct Reaper {
    inner: Weak<Inner>,
    name: String,
}

impl DeathRecipient for Reaper {
    fn binder_died(&self, who: &SpIBinder) {
        if let Some(inner) = self.inner.upgrade() {
            let mut st = inner.state.lock().unwrap();
            if st.services.get(&self.name).is_some_and(|e| e.binder.ptr_eq(who)) {
                st.services.remove(&self.name);
            }
        }
    }
}

/// Drops a notification callback whose process died.
struct CallbackReaper {
    inner: Weak<Inner>,
}

impl DeathRecipient for CallbackReaper {
    fn binder_died(&self, who: &SpIBinder) {
        if let Some(inner) = self.inner.upgrade() {
            let mut st = inner.state.lock().unwrap();
            for v in st.callbacks.values_mut() {
                v.retain(|c| !c.ptr_eq(who));
            }
        }
    }
}

impl ServiceManager {
    pub fn new() -> Self {
        ServiceManager(Arc::new(Inner { state: Mutex::new(State::default()), declared: None }))
    }

    pub fn with_declared(d: impl Declared) -> Self {
        ServiceManager(Arc::new(Inner {
            state: Mutex::new(State::default()),
            declared: Some(Box::new(d)),
        }))
    }

    pub fn service_names(&self) -> Vec<String> {
        let mut v: Vec<_> = self.0.state.lock().unwrap().services.keys().cloned().collect();
        v.sort();
        v
    }

    pub fn get(&self, name: &str) -> Option<SpIBinder> {
        self.0.state.lock().unwrap().services.get(name).map(|e| e.binder.clone())
    }

    /// Adds a service from inside this process (what a transaction does, minus the checks).
    pub fn add(&self, name: &str, binder: SpIBinder, allow_isolated: bool, dump_priority: i32) {
        let death = if let SpIBinder::Remote(_) = &binder {
            let r: Arc<dyn DeathRecipient> =
                Arc::new(Reaper { inner: Arc::downgrade(&self.0), name: name.to_string() });
            binder.link_to_death(r).ok()
        } else {
            None
        };
        let callbacks = {
            let mut st = self.0.state.lock().unwrap();
            if let Some(old) = st.services.remove(name) {
                if let (Some(c), SpIBinder::Remote(_)) = (old.death, &old.binder) {
                    let _ = old.binder.unlink_to_death(c);
                }
            }
            st.services.insert(
                name.to_string(),
                Entry { binder: binder.clone(), allow_isolated, dump_priority, death },
            );
            st.callbacks.get(name).cloned().unwrap_or_default()
        };
        for cb in callbacks {
            notify(&cb, name, &binder);
        }
    }

    fn lookup(&self, name: &str, uid: u32) -> Option<SpIBinder> {
        let st = self.0.state.lock().unwrap();
        let e = st.services.get(name)?;
        if !e.allow_isolated && is_isolated(uid) {
            return None;
        }
        Some(e.binder.clone())
    }
}

fn notify(cb: &SpIBinder, name: &str, binder: &SpIBinder) {
    let mut d = Parcel::new();
    d.write_interface_token(CALLBACK_DESCRIPTOR);
    d.write_str16(name);
    d.write_strong_binder(Some(binder));
    let _ = cb.transact(FIRST_CALL_TRANSACTION, &d, FLAG_ONEWAY);
}

fn exception(reply: &mut Parcel, s: Status) -> StatusT {
    s.write_header(reply);
    OK
}

impl Remotable for ServiceManager {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        let uid = rbbinder::calling_uid();
        macro_rules! try_read {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(s) => return s,
                }
            };
        }
        match code {
            tx::GET_SERVICE | tx::CHECK_SERVICE => {
                let name = try_read!(data.read_str16());
                let b = self.lookup(&name, uid);
                reply.write_no_exception();
                reply.write_strong_binder(b.as_ref());
                OK
            }
            tx::GET_SERVICE2 | tx::CHECK_SERVICE2 => {
                // `Service` is a union { ServiceWithMetadata serviceWithMetadata; @nullable IBinder accessor; }
                // Java backend: int32 tag (0), then writeTypedObject of the structured parcelable
                // (marker 1, size word, fields: nullable binder, boolean).
                let name = try_read!(data.read_str16());
                let b = self.lookup(&name, uid);
                reply.write_no_exception();
                // The return value is a parcelable (a union): the C++ backend writes it with
                // writeParcelable (non-null marker 1), the Java one with writeTypedObject: same bytes.
                reply.write_i32(1);
                reply.write_i32(0);
                reply.write_i32(1);
                let start = reply.begin_parcelable();
                reply.write_strong_binder(b.as_ref());
                reply.write_bool(false);
                reply.end_parcelable(start);
                OK
            }
            tx::ADD_SERVICE => {
                let name = try_read!(data.read_str16());
                let binder = try_read!(data.read_strong_binder());
                let allow_isolated = try_read!(data.read_bool());
                let dump_priority = try_read!(data.read_i32());
                if app_id(uid) >= AID_APP {
                    return exception(reply, Status::security("App UIDs cannot add services."));
                }
                let Some(binder) = binder else {
                    return exception(reply, Status::illegal_argument("Null service."));
                };
                if !is_valid_service_name(&name) {
                    return exception(reply, Status::illegal_argument("Invalid service name."));
                }
                if dump_priority & DUMP_FLAG_PRIORITY_ALL == 0 {
                    // AOSP only warns.
                }
                self.add(&name, binder, allow_isolated, dump_priority);
                reply.write_no_exception();
                OK
            }
            tx::LIST_SERVICES => {
                let prio = try_read!(data.read_i32());
                let st = self.0.state.lock().unwrap();
                let mut names: Vec<Option<String>> = st
                    .services
                    .iter()
                    .filter(|(_, e)| e.dump_priority & prio != 0)
                    .map(|(n, _)| Some(n.clone()))
                    .collect();
                drop(st);
                names.sort();
                reply.write_no_exception();
                reply.write_string_array(Some(&names));
                OK
            }
            tx::REGISTER_FOR_NOTIFICATIONS => {
                let name = try_read!(data.read_str16());
                let cb = try_read!(data.read_strong_binder());
                // the real servicemanager lets apps register (libaudioclient's ServiceSingleton does, from every AudioTrack process; refusing it stalls
                // the app's audio thread for 50+ s); only isolated apps are refused
                if is_isolated(uid) {
                    return exception(reply, Status::security("Isolated apps cannot register for notifications."));
                }
                if !is_valid_service_name(&name) {
                    return exception(reply, Status::illegal_argument("Invalid service name."));
                }
                let Some(cb) = cb else {
                    return exception(reply, Status::null_pointer("Null callback."));
                };
                if let SpIBinder::Remote(_) = &cb {
                    let r: Arc<dyn DeathRecipient> = Arc::new(CallbackReaper { inner: Arc::downgrade(&self.0) });
                    if cb.link_to_death(r).is_err() {
                        return exception(reply, Status::illegal_state("Couldn't linkToDeath."));
                    }
                }
                let existing = {
                    let mut st = self.0.state.lock().unwrap();
                    st.callbacks.entry(name.clone()).or_default().push(cb.clone());
                    st.services.get(&name).map(|e| e.binder.clone())
                };
                if let Some(b) = existing {
                    notify(&cb, &name, &b);
                }
                reply.write_no_exception();
                OK
            }
            tx::UNREGISTER_FOR_NOTIFICATIONS => {
                let name = try_read!(data.read_str16());
                let cb = try_read!(data.read_strong_binder());
                let Some(cb) = cb else {
                    return exception(reply, Status::null_pointer("Null callback."));
                };
                let mut st = self.0.state.lock().unwrap();
                let removed = match st.callbacks.get_mut(&name) {
                    Some(v) => {
                        let n = v.len();
                        v.retain(|c| !c.ptr_eq(&cb));
                        v.len() != n
                    }
                    None => false,
                };
                drop(st);
                if !removed {
                    return exception(reply, Status::illegal_state("Nothing registered for this name."));
                }
                reply.write_no_exception();
                OK
            }
            tx::IS_DECLARED => {
                let name = try_read!(data.read_str16());
                let d = self.0.declared.as_ref().is_some_and(|d| d.is_declared(&name));
                reply.write_no_exception();
                reply.write_bool(d);
                OK
            }
            tx::GET_DECLARED_INSTANCES => {
                let iface = try_read!(data.read_str16());
                let v = self.0.declared.as_ref().map(|d| d.declared_instances(&iface)).unwrap_or_default();
                let v: Vec<Option<String>> = v.into_iter().map(Some).collect();
                reply.write_no_exception();
                reply.write_string_array(Some(&v));
                OK
            }
            tx::UPDATABLE_VIA_APEX => {
                let _ = try_read!(data.read_str16());
                reply.write_no_exception();
                reply.write_string16(None);
                OK
            }
            tx::GET_UPDATABLE_NAMES => {
                let _ = try_read!(data.read_str16());
                reply.write_no_exception();
                reply.write_string_array(Some(&[]));
                OK
            }
            tx::GET_CONNECTION_INFO => {
                let _ = try_read!(data.read_str16());
                reply.write_no_exception();
                reply.write_i32(0); // null ConnectionInfo
                OK
            }
            tx::REGISTER_CLIENT_CALLBACK | tx::TRY_UNREGISTER_SERVICE => {
                // Lazy services: accepted, never called back.
                reply.write_no_exception();
                OK
            }
            tx::GET_SERVICE_DEBUG_INFO => {
                // ServiceDebugInfo[]: typed array of structured parcelables {name, debugPid}.
                let st = self.0.state.lock().unwrap();
                let mut names: Vec<String> = st.services.keys().cloned().collect();
                drop(st);
                names.sort();
                reply.write_no_exception();
                reply.write_i32(names.len() as i32);
                for n in names {
                    reply.write_i32(1);
                    let s = reply.begin_parcelable();
                    reply.write_str16(&n);
                    reply.write_i32(0);
                    reply.end_parcelable(s);
                }
                OK
            }
            tx::CHECK_SERVICE_ACCESS => {
                reply.write_no_exception();
                reply.write_bool(true);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{FnService, Parcelable};

    fn sm() -> (ServiceManager, SpIBinder) {
        let sm = ServiceManager::new();
        let b = SpIBinder::Local(Arc::new(sm.clone()));
        (sm, b)
    }

    fn call(b: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        build(&mut d);
        let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    fn dummy(name: &str) -> SpIBinder {
        SpIBinder::Local(Arc::new(FnService {
            descriptor: name.to_string(),
            f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| OK,
        }))
    }

    #[test]
    fn names() {
        assert!(is_valid_service_name("activity"));
        assert!(is_valid_service_name("android.hardware.foo.IFoo/default"));
        assert!(!is_valid_service_name(""));
        assert!(!is_valid_service_name("has space"));
        assert!(!is_valid_service_name(&"x".repeat(128)));
        assert!(is_valid_service_name(&"x".repeat(127)));
    }

    #[test]
    fn add_get_list() {
        let (_sm, b) = sm();
        let svc = dummy("test.IFoo");
        call(&b, tx::ADD_SERVICE, |d| {
            d.write_str16("foo");
            d.write_strong_binder(Some(&svc));
            d.write_bool(false);
            d.write_i32(8);
        })
        .unwrap();
        for code in [tx::GET_SERVICE, tx::CHECK_SERVICE] {
            let mut r = call(&b, code, |d| d.write_str16("foo")).unwrap();
            let got = r.read_strong_binder().unwrap().unwrap();
            assert!(got.ptr_eq(&svc));
        }
        let mut r = call(&b, tx::GET_SERVICE, |d| d.write_str16("nope")).unwrap();
        assert!(r.read_strong_binder().unwrap().is_none());

        let mut r = call(&b, tx::LIST_SERVICES, |d| d.write_i32(DUMP_FLAG_PRIORITY_ALL)).unwrap();
        assert_eq!(r.read_string_array().unwrap(), Some(vec![Some("foo".to_string())]));
        let mut r = call(&b, tx::LIST_SERVICES, |d| d.write_i32(1)).unwrap();
        assert_eq!(r.read_string_array().unwrap(), Some(vec![]), "priority filter");
    }

    #[test]
    fn get_service2_union_layout() {
        let (sm, b) = sm();
        sm.add("foo", dummy("test.IFoo"), true, 8);
        let mut r = call(&b, tx::GET_SERVICE2, |d| d.write_str16("foo")).unwrap();
        assert_eq!(r.read_i32().unwrap(), 1, "the returned Service parcelable is non-null");
        assert_eq!(r.read_i32().unwrap(), 0, "union tag: serviceWithMetadata");
        assert_eq!(r.read_i32().unwrap(), 1, "non-null");
        let end = r.read_parcelable_end().unwrap().unwrap();
        assert!(r.read_strong_binder().unwrap().is_some());
        assert!(!r.read_bool().unwrap());
        assert_eq!(r.data_position(), end);
    }

    #[test]
    fn rejects_bad_adds() {
        let (_sm, b) = sm();
        let svc = dummy("test.IFoo");
        let e = call(&b, tx::ADD_SERVICE, |d| {
            d.write_str16("bad name");
            d.write_strong_binder(Some(&svc));
            d.write_bool(false);
            d.write_i32(8);
        })
        .unwrap_err();
        assert_eq!(e, Status::illegal_argument("Invalid service name."));
        let e = call(&b, tx::ADD_SERVICE, |d| {
            d.write_str16("ok");
            d.write_strong_binder(None);
            d.write_bool(false);
            d.write_i32(8);
        })
        .unwrap_err();
        assert_eq!(e, Status::illegal_argument("Null service."));
    }

    #[test]
    fn notifications_fire_on_registration_and_when_already_there() {
        let (sm, b) = sm();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        let cb = SpIBinder::Local(Arc::new(FnService {
            descriptor: CALLBACK_DESCRIPTOR.to_string(),
            f: move |_c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                assert!(d.enforce_interface(CALLBACK_DESCRIPTOR));
                let n = d.read_str16().unwrap();
                assert!(d.read_strong_binder().unwrap().is_some());
                s2.lock().unwrap().push(n);
                OK
            },
        }));
        call(&b, tx::REGISTER_FOR_NOTIFICATIONS, |d| {
            d.write_str16("later");
            d.write_strong_binder(Some(&cb));
        })
        .unwrap();
        assert!(seen.lock().unwrap().is_empty());
        sm.add("later", dummy("x"), false, 8);
        assert_eq!(*seen.lock().unwrap(), vec!["later".to_string()]);
        // registering for one that exists calls back at once
        call(&b, tx::REGISTER_FOR_NOTIFICATIONS, |d| {
            d.write_str16("later");
            d.write_strong_binder(Some(&cb));
        })
        .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        call(&b, tx::UNREGISTER_FOR_NOTIFICATIONS, |d| {
            d.write_str16("later");
            d.write_strong_binder(Some(&cb));
        })
        .unwrap();
        assert!(call(&b, tx::UNREGISTER_FOR_NOTIFICATIONS, |d| {
            d.write_str16("later");
            d.write_strong_binder(Some(&cb));
        })
        .is_err());
    }

    #[test]
    fn isolated_apps_only_get_allowed_services() {
        let (sm, _b) = sm();
        sm.add("open", dummy("x"), true, 8);
        sm.add("closed", dummy("y"), false, 8);
        assert!(sm.lookup("open", 90001).is_some());
        assert!(sm.lookup("closed", 90001).is_none());
        assert!(sm.lookup("closed", 10123).is_some());
        assert!(sm.lookup("closed", 1000 + 100000 * 10).is_some());
    }

    #[test]
    fn wrong_interface_and_unknown_code() {
        let (_sm, b) = sm();
        let mut d = Parcel::new();
        d.write_interface_token("android.os.INope");
        assert_eq!(b.transact(tx::GET_SERVICE, &d, 0).unwrap_err(), BAD_TYPE);
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        assert_eq!(b.transact(99, &d, 0).unwrap_err(), UNKNOWN_TRANSACTION);
        let _ = <i32 as Parcelable>::write_to_parcel;
    }

    #[test]
    fn debug_info_layout() {
        let (sm, b) = sm();
        sm.add("a", dummy("x"), false, 8);
        let mut r = call(&b, tx::GET_SERVICE_DEBUG_INFO, |_| {}).unwrap();
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_i32().unwrap(), 1);
        let end = r.read_parcelable_end().unwrap().unwrap();
        assert_eq!(r.read_str16().unwrap(), "a");
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.data_position(), end);
    }
}
