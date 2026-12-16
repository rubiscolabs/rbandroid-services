//! `rbsmtrace`: `rbsm::ServiceManager` behind a logging wrapper. Used by the boot stages because we must know every
//! ServiceManager lookup the Android runtime performs (docs/BOOT.md), which rbsm itself does not log, and because
//! it works around a wire bug of rbsm found against the REAL libbinder:
//!
//! `getService2/checkService2` return the parcelable union `android.os.Service`. A parcelable *return value* is
//! written with a leading non-null marker (Java `writeTypedObject`, C++ `writeParcelable`), so the reply is
//! `[exception 0][1][tag 0][1][size][ServiceWithMetadata]`. rbsm omits the first `1`, real clients read the union's
//! tag `0` as "null result" and every lookup fails silently. We answer these two codes ourselves (via the old
//! `getService/checkService` codes of the wrapped manager).

use std::sync::Arc;

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, Status};
use rbsm::{ServiceManager, tx};

pub struct TracingServiceManager {
    inner: ServiceManager,
    log: Box<dyn Fn(String) + Send + Sync>,
}

impl TracingServiceManager {
    pub fn new(inner: ServiceManager, log: impl Fn(String) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(TracingServiceManager { inner, log: Box::new(log) })
    }
}

pub fn code_name(code: u32) -> &'static str {
    match code {
        tx::GET_SERVICE => "getService",
        tx::GET_SERVICE2 => "getService2",
        tx::CHECK_SERVICE => "checkService",
        tx::CHECK_SERVICE2 => "checkService2",
        tx::ADD_SERVICE => "addService",
        tx::LIST_SERVICES => "listServices",
        tx::REGISTER_FOR_NOTIFICATIONS => "registerForNotifications",
        tx::UNREGISTER_FOR_NOTIFICATIONS => "unregisterForNotifications",
        tx::IS_DECLARED => "isDeclared",
        tx::GET_DECLARED_INSTANCES => "getDeclaredInstances",
        tx::UPDATABLE_VIA_APEX => "updatableViaApex",
        tx::GET_UPDATABLE_NAMES => "getUpdatableNames",
        tx::GET_CONNECTION_INFO => "getConnectionInfo",
        tx::REGISTER_CLIENT_CALLBACK => "registerClientCallback",
        tx::TRY_UNREGISTER_SERVICE => "tryUnregisterService",
        tx::GET_SERVICE_DEBUG_INFO => "getServiceDebugInfo",
        tx::CHECK_SERVICE_ACCESS => "checkServiceAccess",
        _ => "?",
    }
}

impl Remotable for TracingServiceManager {
    fn descriptor(&self) -> String {
        self.inner.descriptor()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let (pid, uid) = (rbbinder::calling_pid(), rbbinder::calling_uid());
        // peek the name argument for the log (every call with a name has it first after the interface token)
        let start = data.data_position();
        let mut name = String::new();
        if data.enforce_interface(rbsm::DESCRIPTOR) && code != tx::LIST_SERVICES {
            name = data.read_str16().unwrap_or_default();
        }
        let _ = data.set_data_position(start);
        if code == tx::GET_SERVICE2 || code == tx::CHECK_SERVICE2 {
            let old = if code == tx::GET_SERVICE2 { tx::GET_SERVICE } else { tx::CHECK_SERVICE };
            let mut r = Parcel::new();
            let st = self.inner.on_transact(old, data, &mut r, flags);
            if st != OK {
                return st;
            }
            let _ = r.set_data_position(0);
            let found = match Status::read_header(&mut r) {
                Ok(()) => r.read_strong_binder().ok().flatten(),
                Err(_) => None,
            };
            (self.log)(format!("sm {} \"{name}\" uid={uid} pid={pid} -> {}", code_name(code), if found.is_some() { "found" } else { "NOT FOUND" }));
            reply.write_no_exception();
            reply.write_i32(1); // non-null marker of the parcelable return value
            reply.write_i32(0); // union tag: serviceWithMetadata
            reply.write_i32(1); // non-null marker of the member
            let s = reply.begin_parcelable();
            reply.write_strong_binder(found.as_ref());
            reply.write_bool(false); // isLazyService
            reply.end_parcelable(s);
            return OK;
        }
        let st = self.inner.on_transact(code, data, reply, flags);
        (self.log)(format!("sm {} \"{name}\" uid={uid} pid={pid} -> status {st}", code_name(code)));
        st
    }
}
