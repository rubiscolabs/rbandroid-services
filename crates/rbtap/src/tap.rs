//! The tap: a binder man-in-the-middle.
//!
//! A [`TapNode`] is a local binder object that stands in for a real one. Everything sent to it is
//! logged, forwarded to the real object with the same code and flags, and the reply is logged and
//! passed back. Every binder object found in a parcel, in either direction, is itself replaced by a
//! tap ([`Parcel::map_binders`]), so a whole conversation graph (a callback given to a service,
//! an object a service returns) is observed. A [`TapFactory`] makes the nodes, keeps one node per
//! real object (binder identity must survive: listeners are compared and keyed by binder) and turns
//! a tap that comes back into the real object it hides.
//!
//! What it cannot do (the caller's pid, death notifications, ...) is in docs/core/rbtap.md.
//!
//! Using it in a service manager: [`TapServiceManager`] wraps any `IServiceManager` implementation
//! (rbsm's `ServiceManager`, or [`crate::minism::MiniSm`]); every `getService` answer becomes a tap
//! named after the service.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rbbinder::binder::{local_id, DEBUG_PID_TRANSACTION};
use rbbinder::parcel_edit::ObjectKind;
use rbbinder::status::*;
use rbbinder::{calling_pid, calling_uid, Parcel, Remotable, SpIBinder};

use crate::ptrace::now_ns;
use crate::rec::{interface_token, Blob, Event, Kind};

/// Where tap events go.
pub trait TapSink: Send + Sync + 'static {
    fn event(&self, e: Event);
}

/// Keeps events in memory (tests).
#[derive(Default)]
pub struct MemorySink(pub Mutex<Vec<Event>>);

impl TapSink for MemorySink {
    fn event(&self, e: Event) {
        self.0.lock().unwrap().push(e);
    }
}

impl MemorySink {
    pub fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// Writes one JSON line per event (flushing each, so a killed process loses nothing).
pub struct JsonlSink(Mutex<Box<dyn Write + Send>>);

impl JsonlSink {
    pub fn new(w: impl Write + Send + 'static) -> JsonlSink {
        JsonlSink(Mutex::new(Box::new(w)))
    }
    pub fn create(path: impl AsRef<std::path::Path>) -> std::io::Result<JsonlSink> {
        Ok(JsonlSink::new(std::fs::File::create(path)?))
    }
}

impl TapSink for JsonlSink {
    fn event(&self, e: Event) {
        let mut w = self.0.lock().unwrap();
        let _ = writeln!(w, "{}", e.to_line());
        let _ = w.flush();
    }
}

#[derive(Clone, Debug, Default)]
pub struct TapOptions {
    /// Forward each call with the caller's uid as the sender's euid (a raw per-thread
    /// `setresuid`, needs `CAP_SETUID`, i.e. a root tap). The pid cannot be spoofed.
    pub spoof_uid: bool,
    /// Ask the real object for its pid (`_PID` transaction, once) to put it in the names of the
    /// taps its replies create. An extra call the real conversation does not have: off by default.
    pub query_pid: bool,
}

struct FactoryInner {
    sink: Arc<dyn TapSink>,
    opts: TapOptions,
    next_serial: AtomicU64,
    next_call: AtomicU64,
    /// real object -> its tap: `(process connection, handle)` for proxies, `(0, id)` for local objects.
    by_target: Mutex<HashMap<(usize, u64), Weak<TapNode>>>,
    /// tap's own wire id -> tap
    by_local: Mutex<HashMap<u64, Weak<TapNode>>>,
}

/// Makes taps. Cheap to clone.
#[derive(Clone)]
pub struct TapFactory(Arc<FactoryInner>);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Policy {
    Plain,
    /// A service manager: requests are not wrapped (a service being added must reach the registry
    /// as it is), replies are wrapped and named after the requested service.
    ServiceManager,
}

pub struct TapNode {
    f: Arc<FactoryInner>,
    target: SpIBinder,
    serial: u64,
    /// The path of the object that produced this one, empty for a root tap.
    parent: String,
    /// For a root tap its full name; else filled in from the descriptor once known.
    root_name: Option<String>,
    owner_pid: Option<i32>,
    policy: Policy,
    descriptor: OnceLock<String>,
    target_pid: OnceLock<Option<i32>>,
}

const SERVICE_CALLBACK: &str = "android.os.IServiceCallback";

fn short(desc: &str) -> &str {
    desc.rsplit('.').next().unwrap_or(desc)
}

fn tid() -> i32 {
    // SAFETY: gettid has no arguments.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

impl TapFactory {
    pub fn new(sink: Arc<dyn TapSink>, opts: TapOptions) -> TapFactory {
        TapFactory(Arc::new(FactoryInner {
            sink,
            opts,
            next_serial: AtomicU64::new(1),
            next_call: AtomicU64::new(1),
            by_target: Mutex::new(HashMap::new()),
            by_local: Mutex::new(HashMap::new()),
        }))
    }

    /// How many live taps exist.
    pub fn live_taps(&self) -> usize {
        self.0.by_local.lock().unwrap().values().filter(|w| w.strong_count() > 0).count()
    }

    fn key_of(b: &SpIBinder) -> (usize, u64) {
        match b {
            SpIBinder::Remote(p) => (Arc::as_ptr(p.process()) as usize, p.handle() as u64),
            SpIBinder::Local(l) => (0, local_id(l)),
        }
    }

    /// The real object behind `b` if `b` is one of our taps.
    pub fn real_of(&self, b: &SpIBinder) -> Option<SpIBinder> {
        let SpIBinder::Local(l) = b else { return None };
        let node = self.0.by_local.lock().unwrap().get(&local_id(l))?.upgrade()?;
        Some(node.target.clone())
    }

    /// A tap for `real` named `name` (the same tap if it exists; `real` itself if it already is one
    /// of ours' targets' tap).
    pub fn wrap(&self, real: SpIBinder, name: &str) -> SpIBinder {
        self.wrap_impl(real, Some(name.to_string()), String::new(), None, Policy::Plain)
    }

    fn wrap_impl(&self, real: SpIBinder, root_name: Option<String>, parent: String, owner_pid: Option<i32>, policy: Policy) -> SpIBinder {
        if self.real_of(&real).is_some() {
            return real; // already a tap
        }
        let key = Self::key_of(&real);
        let mut by_target = self.0.by_target.lock().unwrap();
        if let Some(n) = by_target.get(&key).and_then(Weak::upgrade) {
            return SpIBinder::Local(n);
        }
        let node = Arc::new(TapNode {
            f: self.0.clone(),
            target: real,
            serial: self.0.next_serial.fetch_add(1, Ordering::Relaxed),
            parent,
            root_name,
            owner_pid,
            policy,
            descriptor: OnceLock::new(),
            target_pid: OnceLock::new(),
        });
        by_target.insert(key, Arc::downgrade(&node));
        let dynnode: Arc<dyn Remotable> = node.clone();
        self.0.by_local.lock().unwrap().insert(local_id(&dynnode), Arc::downgrade(&node));
        SpIBinder::Local(dynnode)
    }

    /// A tap that is a service manager (see [`TapServiceManager`]).
    fn wrap_sm(&self, sm: Arc<dyn Remotable>) -> SpIBinder {
        self.wrap_impl(SpIBinder::Local(sm), Some("servicemanager".into()), String::new(), None, Policy::ServiceManager)
    }
}

impl TapNode {
    /// `activity`, or `activity#IApplicationThread@pid1234`.
    pub fn name(&self) -> String {
        if let Some(n) = &self.root_name {
            return n.clone();
        }
        let d = match self.descriptor.get() {
            Some(d) if !d.is_empty() => short(d).to_string(),
            _ => format!("obj{}", self.serial),
        };
        match self.owner_pid {
            Some(p) => format!("{}#{d}@pid{p}", self.parent),
            None => format!("{}#{d}", self.parent),
        }
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    fn target_pid(&self) -> Option<i32> {
        *self.target_pid.get_or_init(|| {
            let mut r = self.target.transact(DEBUG_PID_TRANSACTION, &Parcel::new(), 0).ok()?;
            r.read_i32().ok()
        })
    }

    fn fd_descriptions(p: &Parcel) -> Vec<String> {
        p.object_records()
            .iter()
            .filter(|r| r.kind == ObjectKind::Fd)
            .map(|r| {
                std::fs::read_link(format!("/proc/self/fd/{}", r.binder))
                    .map(|l| l.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| format!("fd {}", r.binder))
            })
            .collect()
    }

    fn blob(p: &Parcel) -> Blob {
        Blob { data: p.data().to_vec(), offsets: p.binder_object_offsets(), fds: Self::fd_descriptions(p) }
    }

    /// Turns a binder found in a parcel into the one to forward: a tap becomes the real object
    /// it hides, anything else becomes a tap.
    fn tapify(&self, b: SpIBinder, root_name: Option<String>, owner_pid: Option<i32>) -> SpIBinder {
        let fac = TapFactory(self.f.clone());
        if let Some(real) = fac.real_of(&b) {
            return real;
        }
        fac.wrap_impl(b, root_name, self.name(), owner_pid, Policy::Plain)
    }

    /// The name of the service a service-manager request asks for / a callback announces.
    fn requested_name(code: u32, data: &Parcel, iface: Option<&str>) -> Option<String> {
        let relevant = match iface {
            Some("android.os.IServiceManager") => (1..=4).contains(&code) || code == 5,
            Some(SERVICE_CALLBACK) => true,
            _ => false,
        };
        if !relevant {
            return None;
        }
        let mut p = Parcel::from_bytes(data.data().to_vec());
        p.read_interface_token().ok()?;
        p.read_string16().ok()?
    }
}

/// Switches this thread's effective uid for the duration of a call (raw syscall: only the calling
/// thread changes, glibc's `seteuid` would broadcast to all threads).
struct UidGuard(Option<(u32, u32)>);

impl UidGuard {
    fn set(uid: u32) -> UidGuard {
        // SAFETY: plain syscalls on the current thread. The driver reports the thread's real uid
        // (measured: changing only the effective uid is not seen), so both are switched; the
        // saved uid stays as it was, which is what allows switching back.
        unsafe {
            let (mut r, mut e, mut s) = (0u32, 0u32, 0u32);
            libc::syscall(libc::SYS_getresuid, &mut r, &mut e, &mut s);
            if r == uid && e == uid {
                return UidGuard(None);
            }
            if libc::syscall(libc::SYS_setresuid, uid, uid, -1i32) != 0 {
                return UidGuard(None);
            }
            UidGuard(Some((r, e)))
        }
    }
}

impl Drop for UidGuard {
    fn drop(&mut self) {
        if let Some((r, e)) = self.0 {
            // SAFETY: as above; the saved uid is still ours, so this is allowed.
            unsafe { libc::syscall(libc::SYS_setresuid, r, e, -1i32) };
        }
    }
}

impl Remotable for TapNode {
    fn descriptor(&self) -> String {
        if let Some(d) = self.descriptor.get() {
            return d.clone();
        }
        // asked by INTERFACE_TRANSACTION (answered locally): ask the real object, once
        let d = self.target.interface_descriptor().unwrap_or_default();
        let _ = self.descriptor.set(d.clone());
        d
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let iface = interface_token(data.data());
        if let Some(i) = &iface {
            let _ = self.descriptor.set(i.clone());
        }
        let from_pid = calling_pid();
        let from_uid = calling_uid();
        let call_id = self.f.next_call.fetch_add(1, Ordering::Relaxed);
        let name_now = self.name();

        let mut e = Event::new(Kind::TxIn, now_ns());
        e.id = call_id;
        e.pid = std::process::id() as i32;
        e.tid = tid();
        e.target = self.serial;
        e.code = code;
        e.flags = flags;
        e.from_pid = Some(from_pid);
        e.from_uid = Some(from_uid);
        e.name = Some(name_now);
        e.blob = Self::blob(data);
        self.f.sink.event(e);

        // binders in the request: the caller's callbacks etc. become taps (their owner is the caller)
        let hint = Self::requested_name(code, data, iface.as_deref());
        let wrap_requests = match self.policy {
            Policy::Plain => true,
            Policy::ServiceManager => code == 7 || code == 8,
        };
        let sm = self.policy == Policy::ServiceManager;
        let req = data.map_binders(|b| {
            let b = b?;
            if wrap_requests {
                let nm = if iface.as_deref() == Some(SERVICE_CALLBACK) { hint.clone() } else { None };
                Some(self.tapify(b, nm.or_else(|| sm.then(|| "servicecallback".to_string())), Some(from_pid)))
            } else {
                // a tap coming back unwraps; a real object goes through untouched
                Some(TapFactory(self.f.clone()).real_of(&b).unwrap_or(b))
            }
        });
        let req = match req {
            Ok(r) => r,
            Err(st) => {
                self.log_status(call_id, st);
                return st;
            }
        };

        let guard = self.f.opts.spoof_uid.then(|| UidGuard::set(from_uid));
        let result = self.target.transact(code, &req, flags);
        drop(guard);

        if flags & 1 != 0 {
            return OK; // one-way: nothing comes back
        }
        match result {
            Err(st) => {
                self.log_status(call_id, st);
                st
            }
            Ok(rep) => {
                let mut e = Event::new(Kind::RepOut, now_ns());
                e.re = call_id;
                e.pid = std::process::id() as i32;
                e.tid = tid();
                e.blob = Self::blob(&rep);
                self.f.sink.event(e);
                let owner = if self.f.opts.query_pid { self.target_pid() } else { None };
                let mapped = rep.map_binders(|b| {
                    let b = b?;
                    let nm = if sm { hint.clone() } else { None };
                    Some(self.tapify(b, nm, owner))
                });
                match mapped {
                    Ok(m) => {
                        *reply = m;
                        OK
                    }
                    Err(st) => st,
                }
            }
        }
    }
}

impl TapNode {
    fn log_status(&self, call_id: u64, st: StatusT) {
        let mut e = Event::new(Kind::RepOut, now_ns());
        e.re = call_id;
        e.pid = std::process::id() as i32;
        e.tid = tid();
        e.flags = 8; // TF_STATUS_CODE
        e.status = Some(st);
        e.blob.data = st.to_le_bytes().to_vec();
        self.f.sink.event(e);
    }
}

/// A service manager that hands out taps: wrap the real registry (anything implementing
/// `android.os.IServiceManager` as a [`Remotable`]) and make the result the context manager.
pub struct TapServiceManager {
    node: SpIBinder,
    factory: TapFactory,
}

impl TapServiceManager {
    pub fn new(inner: Arc<dyn Remotable>, factory: TapFactory) -> TapServiceManager {
        let node = factory.wrap_sm(inner);
        TapServiceManager { node, factory }
    }

    pub fn factory(&self) -> &TapFactory {
        &self.factory
    }
}

impl Remotable for TapServiceManager {
    fn descriptor(&self) -> String {
        "android.os.IServiceManager".into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let SpIBinder::Local(n) = &self.node else { return UNKNOWN_ERROR };
        n.on_transact(code, data, reply, flags)
    }
}
