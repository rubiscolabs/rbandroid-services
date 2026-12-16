//! Binder objects: local services (`Remotable`), remote proxies, `SpIBinder`.

use std::sync::{Arc, Mutex, Weak};

use crate::parcel::Parcel;
use crate::proc::ProcessState;
use crate::status::*;

/// `IBinder::FIRST_CALL_TRANSACTION`.
pub const FIRST_CALL_TRANSACTION: u32 = 1;
pub const LAST_CALL_TRANSACTION: u32 = 0x00ff_ffff;

const fn tag(a: u8, b: u8, c: u8, d: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | d as u32
}
pub const PING_TRANSACTION: u32 = tag(b'_', b'P', b'N', b'G');
pub const DUMP_TRANSACTION: u32 = tag(b'_', b'D', b'M', b'P');
pub const SHELL_COMMAND_TRANSACTION: u32 = tag(b'_', b'C', b'M', b'D');
pub const INTERFACE_TRANSACTION: u32 = tag(b'_', b'N', b'T', b'F');
pub const SYSPROPS_TRANSACTION: u32 = tag(b'_', b'S', b'P', b'R');
pub const EXTENSION_TRANSACTION: u32 = tag(b'_', b'E', b'X', b'T');
pub const DEBUG_PID_TRANSACTION: u32 = tag(b'_', b'P', b'I', b'D');

/// `FLAG_ONEWAY`
pub const FLAG_ONEWAY: u32 = 1;

/// `android::internal::Stability::Level` values carried on the wire after every binder object.
pub const STABILITY_UNDECLARED: i32 = 0;
pub const STABILITY_VENDOR: i32 = 0b000011;
pub const STABILITY_SYSTEM: i32 = 0b001100;
pub const STABILITY_VINTF: i32 = 0b111111;

/// A service living in this process. `on_transact` runs on a binder looper
/// thread; it returns `OK` and fills `reply` (for AIDL: the exception header,
/// then the result), or a transport status (`UNKNOWN_TRANSACTION`, ...).
pub trait Remotable: Send + Sync + 'static {
    fn descriptor(&self) -> String;
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32)
        -> StatusT;

    /// The stability level this object is declared with (libbinder `Stability`): SYSTEM unless a
    /// service says otherwise (a vendor HAL implementation would answer VENDOR).
    fn stability(&self) -> i32 {
        STABILITY_SYSTEM
    }
}

/// Told when the process behind a proxy dies.
pub trait DeathRecipient: Send + Sync + 'static {
    fn binder_died(&self, who: &SpIBinder);
}

/// The stable id a local object goes by on the wire (the `binder` and
/// `cookie` of its flat object): the address of its allocation.
pub fn local_id(l: &Arc<dyn Remotable>) -> u64 {
    Arc::as_ptr(l) as *const () as usize as u64
}

/// A remote object, by handle in one process's driver connection.
pub struct Proxy {
    handle: u32,
    ps: Arc<ProcessState>,
    deaths: Mutex<Vec<u64>>,
    stability: std::sync::atomic::AtomicI32,
}

impl Proxy {
    pub(crate) fn new(handle: u32, ps: Arc<ProcessState>) -> Arc<Proxy> {
        Arc::new(Proxy {
            handle,
            ps,
            deaths: Mutex::new(Vec::new()),
            stability: std::sync::atomic::AtomicI32::new(STABILITY_UNDECLARED),
        })
    }
    pub fn handle(&self) -> u32 {
        self.handle
    }
    pub fn process(&self) -> &Arc<ProcessState> {
        &self.ps
    }
    /// The stability level learned from the wire (0 = not declared yet).
    pub fn stability(&self) -> i32 {
        self.stability.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Records the level read from a parcel (only while undeclared, as `Stability::setRepr`).
    pub(crate) fn set_stability(&self, s: i32) {
        if s != STABILITY_UNDECLARED {
            let _ = self.stability.compare_exchange(
                STABILITY_UNDECLARED,
                s,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }
    /// What to write for this proxy: its level, first marking it with the local level (SYSTEM)
    /// if undeclared (`Stability::tryMarkCompilationUnit`).
    pub(crate) fn mark_stability(&self) -> i32 {
        let _ = self.stability.compare_exchange(
            STABILITY_UNDECLARED,
            STABILITY_SYSTEM,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.stability()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.ps.proxy_dropped(self.handle);
    }
}

/// A strong reference to a binder: a local service or a proxy to a remote one.
#[derive(Clone)]
pub enum SpIBinder {
    Local(Arc<dyn Remotable>),
    Remote(Arc<Proxy>),
}

impl std::fmt::Debug for SpIBinder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpIBinder::Local(l) => write!(f, "Local({})", l.descriptor()),
            SpIBinder::Remote(p) => write!(f, "Remote(handle {})", p.handle),
        }
    }
}

impl SpIBinder {
    pub fn new_local<T: Remotable>(t: T) -> SpIBinder {
        SpIBinder::Local(Arc::new(t))
    }

    pub fn ptr_eq(&self, other: &SpIBinder) -> bool {
        match (self, other) {
            (SpIBinder::Local(a), SpIBinder::Local(b)) => Arc::ptr_eq(a, b),
            (SpIBinder::Remote(a), SpIBinder::Remote(b)) => {
                a.handle == b.handle && Arc::ptr_eq(&a.ps, &b.ps)
            }
            _ => false,
        }
    }

    /// Calls the object. A local one is called directly, in this thread.
    pub fn transact(&self, code: u32, data: &Parcel, flags: u32) -> std::result::Result<Parcel, StatusT> {
        match self {
            SpIBinder::Remote(p) => p.ps.transact(p.handle, code, data, flags),
            SpIBinder::Local(l) => {
                let mut d = clone_for_local(data);
                let mut reply = Parcel::new();
                let st = crate::proc::dispatch_local(l, code, &mut d, &mut reply, flags);
                if st != OK {
                    return Err(st);
                }
                reply.rewind();
                Ok(reply)
            }
        }
    }

    pub fn ping(&self) -> bool {
        self.transact(PING_TRANSACTION, &Parcel::new(), 0).is_ok()
    }

    pub fn interface_descriptor(&self) -> std::result::Result<String, StatusT> {
        match self {
            SpIBinder::Local(l) => Ok(l.descriptor()),
            SpIBinder::Remote(_) => {
                let mut r = self.transact(INTERFACE_TRANSACTION, &Parcel::new(), 0)?;
                r.read_str16()
            }
        }
    }

    /// Asks to be told when a remote object's process dies. Returns a token
    /// for `unlink_to_death`. Local objects cannot die this way.
    pub fn link_to_death(&self, r: Arc<dyn DeathRecipient>) -> std::result::Result<u64, StatusT> {
        match self {
            SpIBinder::Local(_) => Err(INVALID_OPERATION),
            SpIBinder::Remote(p) => {
                let cookie = p.ps.link_to_death(p, r)?;
                p.deaths.lock().unwrap().push(cookie);
                Ok(cookie)
            }
        }
    }

    pub fn unlink_to_death(&self, cookie: u64) -> std::result::Result<(), StatusT> {
        match self {
            SpIBinder::Local(_) => Err(INVALID_OPERATION),
            SpIBinder::Remote(p) => {
                p.deaths.lock().unwrap().retain(|c| *c != cookie);
                p.ps.unlink_to_death(p.handle, cookie)
            }
        }
    }

    pub fn downgrade(&self) -> WpIBinder {
        match self {
            SpIBinder::Local(l) => WpIBinder::Local(Arc::downgrade(l)),
            SpIBinder::Remote(p) => WpIBinder::Remote(Arc::downgrade(p)),
        }
    }
}

#[derive(Clone)]
pub enum WpIBinder {
    Local(Weak<dyn Remotable>),
    Remote(Weak<Proxy>),
}

impl WpIBinder {
    pub fn upgrade(&self) -> Option<SpIBinder> {
        match self {
            WpIBinder::Local(w) => w.upgrade().map(SpIBinder::Local),
            WpIBinder::Remote(w) => w.upgrade().map(SpIBinder::Remote),
        }
    }
}

/// A copy of a parcel's data for a call that stays inside the process.
fn clone_for_local(p: &Parcel) -> Parcel {
    p.clone_for_local()
}

/// A `Remotable` made of a closure, for tests and small services.
pub struct FnService<F> {
    pub descriptor: String,
    pub f: F,
}

impl<F> Remotable for FnService<F>
where
    F: Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static,
{
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        (self.f)(code, data, reply, flags)
    }
}
