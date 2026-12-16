//! A minimal `android.os.IServiceManager` registry, enough to sit under a [`crate::tap::TapServiceManager`]
//! in `rbtap-sm` and in tests (the real one is `rbsm`; this crate depends on `rbbinder` only).
//! Codes after `IServiceManager.aidl` (Android 16): getService=1, getService2=2, checkService=3,
//! checkService2=4, addService=5, listServices=6, registerForNotifications=7,
//! unregisterForNotifications=8, isDeclared=9, getDeclaredInstances=10, updatableViaApex=11,
//! getUpdatableNames=12, getConnectionInfo=13, registerClientCallback=14, tryUnregisterService=15,
//! getServiceDebugInfo=16, checkServiceAccess=17 (the same table rbsm uses).

use std::collections::HashMap;
use std::sync::Mutex;

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, FIRST_CALL_TRANSACTION, FLAG_ONEWAY};

pub const DESCRIPTOR: &str = "android.os.IServiceManager";
const CALLBACK: &str = "android.os.IServiceCallback";

#[derive(Default)]
pub struct MiniSm {
    services: Mutex<HashMap<String, SpIBinder>>,
    callbacks: Mutex<HashMap<String, Vec<SpIBinder>>>,
}

impl MiniSm {
    pub fn new() -> MiniSm {
        MiniSm::default()
    }
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<_> = self.services.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }
}

fn notify(cb: &SpIBinder, name: &str, b: &SpIBinder) {
    let mut d = Parcel::new();
    d.write_interface_token(CALLBACK);
    d.write_str16(name);
    d.write_strong_binder(Some(b));
    let _ = cb.transact(FIRST_CALL_TRANSACTION, &d, FLAG_ONEWAY);
}

impl Remotable for MiniSm {
    fn descriptor(&self) -> String {
        DESCRIPTOR.into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        macro_rules! rd {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(s) => return s,
                }
            };
        }
        match code {
            1..=4 => {
                let name = rd!(data.read_str16());
                let b = self.services.lock().unwrap().get(&name).cloned();
                reply.write_no_exception();
                if code <= 3 && code != 2 {
                    reply.write_strong_binder(b.as_ref());
                } else {
                    // `Service` union: tag 0 (serviceWithMetadata), non-null marker, structured parcelable
                    reply.write_i32(0);
                    reply.write_i32(1);
                    let s = reply.begin_parcelable();
                    reply.write_strong_binder(b.as_ref());
                    reply.write_bool(false);
                    reply.end_parcelable(s);
                }
                OK
            }
            5 => {
                let name = rd!(data.read_str16());
                let b = rd!(data.read_strong_binder());
                let _allow_isolated = rd!(data.read_bool());
                let _prio = rd!(data.read_i32());
                let Some(b) = b else {
                    Status::illegal_argument("Null service.").write_header(reply);
                    return OK;
                };
                self.services.lock().unwrap().insert(name.clone(), b.clone());
                let cbs = self.callbacks.lock().unwrap().get(&name).cloned().unwrap_or_default();
                for cb in cbs {
                    notify(&cb, &name, &b);
                }
                reply.write_no_exception();
                OK
            }
            6 => {
                let _prio = rd!(data.read_i32());
                let names: Vec<Option<String>> = self.names().into_iter().map(Some).collect();
                reply.write_no_exception();
                reply.write_string_array(Some(&names));
                OK
            }
            7 => {
                let name = rd!(data.read_str16());
                let cb = rd!(data.read_strong_binder());
                let Some(cb) = cb else {
                    Status::null_pointer("Null callback.").write_header(reply);
                    return OK;
                };
                self.callbacks.lock().unwrap().entry(name.clone()).or_default().push(cb.clone());
                let existing = self.services.lock().unwrap().get(&name).cloned();
                if let Some(b) = existing {
                    notify(&cb, &name, &b);
                }
                reply.write_no_exception();
                OK
            }
            8 => {
                let name = rd!(data.read_str16());
                let cb = rd!(data.read_strong_binder());
                let removed = match (cb, self.callbacks.lock().unwrap().get_mut(&name)) {
                    (Some(cb), Some(v)) => {
                        let n = v.len();
                        v.retain(|c| !c.ptr_eq(&cb));
                        v.len() != n
                    }
                    _ => false,
                };
                if removed {
                    reply.write_no_exception();
                } else {
                    Status::illegal_state("Nothing registered for this name.").write_header(reply);
                }
                OK
            }
            9 => {
                reply.write_no_exception();
                reply.write_bool(false);
                OK
            }
            10 | 12 => {
                reply.write_no_exception();
                reply.write_string_array(Some(&[]));
                OK
            }
            11 => {
                reply.write_no_exception();
                reply.write_string16(None);
                OK
            }
            13 => {
                reply.write_no_exception();
                reply.write_i32(0);
                OK
            }
            14 | 15 => {
                reply.write_no_exception();
                OK
            }
            16 => {
                reply.write_no_exception();
                reply.write_i32(0);
                OK
            }
            17 => {
                reply.write_no_exception();
                reply.write_bool(true);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}
