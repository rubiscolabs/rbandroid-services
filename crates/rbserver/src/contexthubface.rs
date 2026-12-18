//! `contexthub` (`android.hardware.location.IContextHubService`): `ContextHubService` of a device WITHOUT a context-hub HAL (no CHRE, no
//! sensor hub: this rig and the phone's mainline kernel). The service still exists on such a device (`ContextHubService(context, null)`:
//! `initContextHubServiceState` returns false, every map is empty, `mContextHubWrapper`, `mClientManager` and `mHubInfoRegistry` are null),
//! so `getSystemService(CONTEXTHUB_SERVICE)` works and `ContextHubManager`'s constructor `registerCallback` succeeds; what a real call
//! answers there is wire-exact to android16-qpr2 `ContextHubService.java`
//! (`android/src/frameworks_base/services/core/java/com/android/server/location/contexthub/`):
//!
//! | method | answer on a hub-less device |
//! |---|---|
//! | `registerCallback` | 0 |
//! | `getContextHubHandles` / `getContextHubs` / `findNanoAppOnHub` | empty |
//! | `getContextHubInfo` / `getNanoAppInstanceInfo` | null |
//! | `loadNanoApp` / `unloadNanoApp` / `sendMessage` | -1 |
//! | `createClient` / `createPendingIntentClient` | `IllegalArgumentException("Invalid context hub ID N")` |
//! | `loadNanoAppOnHub` ... `queryNanoApps` | the callback's `onTransactionComplete(RESULT_FAILED_HAL_UNAVAILABLE)` |
//! | `getHubs` | `UnsupportedOperationException("Hub discovery is not supported")` |
//! | endpoint discovery / `registerEndpoint` | `UnsupportedOperationException("Endpoint ... is not supported")` |
//! | `getPreloadedNanoAppIds` / `setTestMode` | `NullPointerException` (no wrapper) |
//!
//! Every method first enforces `ACCESS_CONTEXT_HUB` (`@EnforcePermission`: `SecurityException("Access denied, requires: ...")`).
//! This was the crash of Google Play services' persistent process (`ContextHubManager.<init>` -> `registerCallback` -> "transaction 1 is not
//! implemented", 527 times in one desktop session): when that process dies the activity manager kills every client that holds a stable
//! provider connection to it ("depends on provider ... in dying proc"), which is what closed VLC / Albi / Radio Scout right after they started.

use std::sync::Arc;

use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};

use crate::contexthubface_data::CONTEXTHUB;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "contexthub";
pub const DESCRIPTOR: &str = "android.hardware.location.IContextHubService";
const CALLBACK_DESCRIPTOR: &str = "android.hardware.location.IContextHubTransactionCallback";
const ACCESS_CONTEXT_HUB: &str = "android.permission.ACCESS_CONTEXT_HUB";

/// `ContextHubTransaction.RESULT_FAILED_HAL_UNAVAILABLE`.
const RESULT_FAILED_HAL_UNAVAILABLE: i32 = 8;

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

/// `PermissionEnforcer.enforcePermission(ACCESS_CONTEXT_HUB, pid, uid)`.
fn enforce() -> Result<(), Status> {
    let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
    if matches!(uid, 0 | 1000) || crate::miscface::env().has_permission(uid, pid, ACCESS_CONTEXT_HUB) {
        Ok(())
    } else {
        Err(Status::security(format!("Access denied, requires: {ACCESS_CONTEXT_HUB}")))
    }
}

/// Skips what a handler does not need to read (the parcelable arguments after the ones it looked at).
fn skip_rest(d: &mut Parcel) {
    let _ = d.set_data_position(d.data_size());
}

/// A method that checks the permission, ignores its arguments and answers `body`.
fn answer(body: impl Fn(&mut Parcel) + Send + Sync + 'static) -> Handler {
    Box::new(move |d, r| {
        enforce()?;
        skip_rest(d);
        r.write_no_exception();
        body(r);
        Ok(())
    })
}

/// `IContextHubTransactionCallback.onTransactionComplete(result)` (oneway, code 2).
fn complete(cb: &SpIBinder, result: i32) {
    let mut p = Parcel::new();
    p.write_interface_token(CALLBACK_DESCRIPTOR);
    p.write_i32(result);
    let _ = cb.transact(2, &p, FLAG_ONEWAY);
}

/// `loadNanoAppOnHub` & co: `checkHalProxyAndContextHubId` with no HAL.
fn hal_unavailable() -> Handler {
    Box::new(|d, r| {
        enforce()?;
        let _hub = d.read_i32().map_err(pe)?;
        let cb = d.read_strong_binder().map_err(pe)?;
        skip_rest(d);
        if let Some(cb) = cb {
            complete(&cb, RESULT_FAILED_HAL_UNAVAILABLE);
        } else {
            return Err(Status::null_pointer("Attempt to invoke virtual method 'void android.hardware.location.IContextHubTransactionCallback.onTransactionComplete(int)' on a null object reference"));
        }
        r.write_no_exception();
        Ok(())
    })
}

fn unsupported(msg: &'static str) -> Handler {
    Box::new(move |d, _r| {
        enforce()?;
        skip_rest(d);
        Err(Status::unsupported(msg))
    })
}

fn bad_hub_id() -> Handler {
    Box::new(|d, _r| {
        enforce()?;
        let id = d.read_i32().map_err(pe)?;
        skip_rest(d);
        Err(Status::illegal_argument(format!("Invalid context hub ID {id}")))
    })
}

/// The `contexthub` service of a device with no context hub.
pub fn build(log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in CONTEXTHUB.iter().enumerate() {
        f = f.method(i as u32 + 1, name, ret, *oneway, None);
    }
    f.handle("registerCallback", answer(|r| r.write_i32(0)))
        .handle("getContextHubHandles", answer(|r| r.write_i32(0)))
        .handle("getContextHubInfo", answer(|r| r.write_i32(0)))
        .handle("loadNanoApp", answer(|r| r.write_i32(-1)))
        .handle("unloadNanoApp", answer(|r| r.write_i32(-1)))
        .handle("getNanoAppInstanceInfo", answer(|r| r.write_i32(0)))
        .handle("findNanoAppOnHub", answer(|r| r.write_i32(0)))
        .handle("sendMessage", answer(|r| r.write_i32(-1)))
        .handle("createClient", bad_hub_id())
        .handle("createPendingIntentClient", bad_hub_id())
        .handle("getContextHubs", answer(|r| r.write_i32(0)))
        .handle("getHubs", unsupported("Hub discovery is not supported"))
        .handle("loadNanoAppOnHub", hal_unavailable())
        .handle("unloadNanoAppFromHub", hal_unavailable())
        .handle("enableNanoApp", hal_unavailable())
        .handle("disableNanoApp", hal_unavailable())
        .handle("queryNanoApps", hal_unavailable())
        .handle("getPreloadedNanoAppIds", Box::new(|d, _r| {
            enforce()?;
            // `Objects.requireNonNull(hubInfo, "hubInfo cannot be null")`, then `mContextHubWrapper.getPreloadedNanoappIds` on null
            let marker = d.read_i32().map_err(pe)?;
            skip_rest(d);
            if marker == 0 {
                Err(Status::null_pointer("hubInfo cannot be null"))
            } else {
                Err(Status::null_pointer("Attempt to invoke virtual method on a null object reference (mContextHubWrapper)"))
            }
        }))
        .handle("setTestMode", Box::new(|d, _r| {
            enforce()?;
            skip_rest(d);
            Err(Status::null_pointer("Attempt to invoke virtual method on a null object reference (mContextHubWrapper)"))
        }))
        .handle("findEndpoints", unsupported("Endpoint discovery is not supported"))
        .handle("findEndpointsWithService", unsupported("Endpoint discovery is not supported"))
        .handle("registerEndpoint", unsupported("Endpoint registration is not supported"))
        .handle("registerEndpointDiscoveryCallbackId", unsupported("Endpoint discovery is not supported"))
        .handle("registerEndpointDiscoveryCallbackDescriptor", unsupported("Endpoint discovery is not supported"))
        .handle("unregisterEndpointDiscoveryCallback", unsupported("Endpoint discovery is not supported"))
        // oneway: `mHubInfoRegistry.onDiscoveryCallbackFinished()` on null throws, which a oneway call never reports
        .handle("onDiscoveryCallbackFinished", Box::new(|_d, _r| Ok(())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;
    use std::sync::Mutex;

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn code(name: &str) -> u32 {
        CONTEXTHUB.iter().position(|m| m.0 == name).unwrap() as u32 + 1
    }

    fn call(f: &TableFace, uid: u32, name: &str, write: impl FnOnce(&mut Parcel)) -> (i32, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        rbbinder::with_calling_identity(77, uid, || f.on_transact(code(name), &mut d, &mut r, 0));
        r.set_data_position(0).unwrap();
        let ex = r.read_i32().unwrap();
        (ex, r)
    }

    struct Completions(Arc<Mutex<Vec<(u32, i32)>>>);
    impl Remotable for Completions {
        fn descriptor(&self) -> String {
            CALLBACK_DESCRIPTOR.to_string()
        }
        fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> rbbinder::StatusT {
            assert!(data.enforce_interface(CALLBACK_DESCRIPTOR));
            self.0.lock().unwrap().push((code, data.read_i32().unwrap()));
            rbbinder::status::OK
        }
    }

    #[test]
    fn the_table_is_the_images_and_transaction_1_is_register_callback() {
        // the crash that killed Play services' persistent process: `ContextHubManager.<init>` -> transaction 1
        assert_eq!(CONTEXTHUB.len(), 26);
        assert_eq!(code("registerCallback"), 1);
        assert_eq!(CONTEXTHUB[25], ("onDiscoveryCallbackFinished", "void", true));
    }

    #[test]
    fn an_app_without_the_permission_is_refused_and_one_with_it_gets_a_hubless_device() {
        let f = build(&quiet());
        // the default environment gives an ordinary app no ACCESS_CONTEXT_HUB
        let (ex, mut r) = call(&f, 10072, "registerCallback", |d| d.write_strong_binder(None));
        assert_eq!(ex, -1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "Access denied, requires: android.permission.ACCESS_CONTEXT_HUB");
        // system: registerCallback -> 0, no hubs
        let (ex, mut r) = call(&f, 1000, "registerCallback", |d| d.write_strong_binder(None));
        assert_eq!((ex, r.read_i32().unwrap()), (0, 0));
        let (_, mut r) = call(&f, 1000, "getContextHubHandles", |_| {});
        assert_eq!(r.read_i32().unwrap(), 0);
        let (_, mut r) = call(&f, 1000, "getContextHubs", |_| {});
        assert_eq!(r.read_i32().unwrap(), 0);
        let (_, mut r) = call(&f, 1000, "getContextHubInfo", |d| d.write_i32(0));
        assert_eq!(r.read_i32().unwrap(), 0); // null ContextHubInfo
        let (_, mut r) = call(&f, 1000, "loadNanoApp", |d| d.write_i32(0));
        assert_eq!(r.read_i32().unwrap(), -1);
    }

    #[test]
    fn errors_match_context_hub_service_without_a_hal() {
        let f = build(&quiet());
        let (ex, mut r) = call(&f, 1000, "createClient", |d| d.write_i32(3));
        assert_eq!(ex, -3); // IllegalArgumentException
        assert_eq!(r.read_string16().unwrap().unwrap(), "Invalid context hub ID 3");
        let (ex, mut r) = call(&f, 1000, "getHubs", |_| {});
        assert_eq!(ex, -7); // UnsupportedOperationException
        assert_eq!(r.read_string16().unwrap().unwrap(), "Hub discovery is not supported");
        let (ex, _) = call(&f, 1000, "findEndpoints", |d| d.write_i64(1));
        assert_eq!(ex, -7);
        let (ex, _) = call(&f, 1000, "getPreloadedNanoAppIds", |d| d.write_i32(0));
        assert_eq!(ex, -4); // NullPointerException
    }

    #[test]
    fn transactions_complete_on_the_callback_with_hal_unavailable() {
        let f = build(&quiet());
        let seen = Arc::new(Mutex::new(vec![]));
        let cb = SpIBinder::new_local(Completions(seen.clone()));
        let (ex, _) = call(&f, 1000, "queryNanoApps", |d| {
            d.write_i32(0);
            d.write_strong_binder(Some(&cb));
        });
        assert_eq!(ex, 0);
        assert_eq!(*seen.lock().unwrap(), vec![(2, RESULT_FAILED_HAL_UNAVAILABLE)]);
    }
}
