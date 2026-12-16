//! Transaction counting for the bring-up of real apps (stage 7): every service registered through the wrapped service-manager
//! handle is wrapped in [`Counted`], which counts (service, code, caller uid) before delegating. `com.rubisco.Debug` code 1 prints
//! the table sorted by frequency to rbserver's stderr (`COUNT ...` lines) and resets it. Names of the methods come from the
//! `FACE ...`/`UNIMPLEMENTED ...` lines the faces and the stub log once per (service, code): the stage driver joins them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder};

#[derive(Default)]
pub struct Counts {
    map: Mutex<HashMap<(String, u32, u32), u64>>,
}

impl Counts {
    pub fn new() -> Arc<Counts> {
        Arc::new(Counts::default())
    }
    fn hit(&self, service: &str, code: u32, uid: u32) {
        *self.map.lock().unwrap().entry((service.to_string(), code, uid)).or_default() += 1;
    }
    /// Prints (and clears) the counts of `uid` (`-1` = all uids), most frequent first.
    pub fn dump(&self, uid: i64) -> usize {
        let mut m = self.map.lock().unwrap();
        let mut v: Vec<((String, u32, u32), u64)> = m.iter().filter(|((_, _, u), _)| uid < 0 || *u as i64 == uid).map(|(k, n)| (k.clone(), *n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for ((s, c, u), n) in &v {
            eprintln!("rbserver: COUNT uid={u} {s} code={c} n={n}");
        }
        m.retain(|(_, _, u), _| !(uid < 0 || *u as i64 == uid));
        v.len()
    }
}

pub struct Counted {
    name: String,
    inner: Arc<dyn Remotable>,
    counts: Arc<Counts>,
}

impl Remotable for Counted {
    fn descriptor(&self) -> String {
        self.inner.descriptor()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        self.counts.hit(&self.name, code, rbbinder::calling_uid());
        // IWindowManager.getWindowInsets(displayId, token): the Java stub accepts a null `token` (an application context has no
        // window-context token: Launcher3 does this) but the generated Rust stub rejects it with an NPE. A throw-away token binder
        // stands in (the window service then answers for the display).
        if self.name == "window" && code == GET_WINDOW_INSETS {
            let pos = data.data_position();
            if data.enforce_interface(WM) {
                if let (Ok(display), Ok(None)) = (data.read_i32(), data.read_strong_binder()) {
                    let mut d = Parcel::new();
                    d.write_interface_token(WM);
                    d.write_i32(display);
                    d.write_strong_binder(Some(&SpIBinder::new_local(NullToken)));
                    let mut d = d;
                    let _ = d.set_data_position(0);
                    return self.inner.on_transact(code, &mut d, reply, flags);
                }
            }
            let _ = data.set_data_position(pos);
        }
        self.inner.on_transact(code, data, reply, flags)
    }
    fn stability(&self) -> i32 {
        self.inner.stability()
    }
}

const GET_WINDOW_INSETS: u32 = 118;
const WM: &str = "android.view.IWindowManager";

/// The binder that stands in for a null window-context token.
struct NullToken;

impl Remotable for NullToken {
    fn descriptor(&self) -> String {
        String::new()
    }
    fn on_transact(&self, _code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        OK
    }
}

/// The service manager as the adapters see it: `addService` of a local binder registers a [`Counted`] wrapper instead.
pub struct CountingCm {
    real: SpIBinder,
    counts: Arc<Counts>,
}

const ADD_SERVICE: u32 = 5;
const SM: &str = "android.os.IServiceManager";

impl CountingCm {
    pub fn wrap(real: SpIBinder, counts: Arc<Counts>) -> SpIBinder {
        SpIBinder::new_local(CountingCm { real, counts })
    }
}

impl Remotable for CountingCm {
    fn descriptor(&self) -> String {
        SM.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let mut rebuilt: Option<Parcel> = None;
        if code == ADD_SERVICE && data.enforce_interface(SM) {
            let (Ok(name), Ok(Some(b)), Ok(iso), Ok(prio)) = (data.read_str16(), data.read_strong_binder(), data.read_bool(), data.read_i32()) else { return BAD_VALUE };
            let b = match b {
                SpIBinder::Local(l) if !name.starts_with("com.rubisco.") => SpIBinder::Local(Arc::new(Counted { name: name.clone(), inner: l, counts: self.counts.clone() })),
                other => other,
            };
            let mut d = Parcel::new();
            d.write_interface_token(SM);
            d.write_str16(&name);
            d.write_strong_binder(Some(&b));
            d.write_bool(iso);
            d.write_i32(prio);
            rebuilt = Some(d);
        }
        let out: &Parcel = rebuilt.as_ref().unwrap_or(data);
        match self.real.transact(code, out, flags) {
            Ok(r) => {
                *reply = r;
                OK
            }
            Err(e) => e,
        }
    }
}

/// `com.rubisco.IDebug`: code 1 `counts(int uid)`.
pub struct DebugService {
    pub counts: Arc<Counts>,
}

pub const DEBUG_SERVICE: &str = "com.rubisco.Debug";

impl Remotable for DebugService {
    fn descriptor(&self) -> String {
        "com.rubisco.IDebug".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != 1 || !data.enforce_interface("com.rubisco.IDebug") {
            return UNKNOWN_TRANSACTION;
        }
        let uid = data.read_i32().unwrap_or(-1) as i64;
        let n = self.counts.dump(uid);
        reply.write_no_exception();
        reply.write_i32(n as i32);
        OK
    }
}
