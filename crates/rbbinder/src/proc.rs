//! A connection to a binder driver: the per-process state (`ProcessState`) and
//! the per-thread command loops (`IPCThreadState`), after libbinder.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::binder::*;
use crate::parcel::Parcel;
use crate::status::*;
use crate::sys::*;

static NEXT_PS_ID: AtomicU64 = AtomicU64::new(1);
const IN_BUF_SIZE: usize = 4096;

struct NodeEntry {
    obj: Arc<dyn Remotable>,
    /// References the driver holds on the node (BR_INCREFS minus BR_DECREFS).
    weak: i64,
}

struct DeathEntry {
    proxy: Weak<Proxy>,
    recipient: Arc<dyn DeathRecipient>,
}

pub struct ProcessState {
    id: u64,
    fd: OwnedFd,
    map_base: *mut libc::c_void,
    map_size: usize,
    nodes: Mutex<HashMap<u64, NodeEntry>>,
    proxies: Mutex<HashMap<u32, Weak<Proxy>>>,
    deaths: Mutex<HashMap<u64, DeathEntry>>,
    next_cookie: AtomicU64,
    spawned: AtomicU32,
    max_threads: u32,
    self_weak: Weak<ProcessState>,
}

// SAFETY: `map_base` is a read-only mapping only read through the driver's
// buffer pointers; everything else is Sync.
unsafe impl Send for ProcessState {}
unsafe impl Sync for ProcessState {}

impl Drop for ProcessState {
    fn drop(&mut self) {
        // SAFETY: unmapping what `open` mapped.
        unsafe { libc::munmap(self.map_base, self.map_size) };
    }
}

// ---- calling identity ---------------------------------------------------------

thread_local! {
    static CALLING: Cell<Option<(i32, u32)>> = const { Cell::new(None) };
    static THREADS: RefCell<HashMap<u64, Rc<ThreadState>>> = RefCell::new(HashMap::new());
}

/// The pid of the process whose transaction this thread is serving (else our own).
pub fn calling_pid() -> i32 {
    CALLING.with(|c| c.get().map(|x| x.0)).unwrap_or_else(|| std::process::id() as i32)
}
/// The uid of the process whose transaction this thread is serving (else our own).
pub fn calling_uid() -> u32 {
    CALLING.with(|c| c.get().map(|x| x.1)).unwrap_or_else(|| unsafe { libc::getuid() })
}
/// `Binder.clearCallingIdentity()`: act as ourselves until `restore_calling_identity`.
pub fn clear_calling_identity() -> CallingIdentity {
    CallingIdentity(CALLING.with(|c| c.replace(None)))
}
pub fn restore_calling_identity(t: CallingIdentity) {
    CALLING.with(|c| c.set(t.0));
}
#[derive(Clone, Copy)]
pub struct CallingIdentity(Option<(i32, u32)>);

/// Runs `f` as if serving a transaction from `pid`/`uid` on this thread (what a looper thread
/// does for each call); the previous identity is restored afterwards. For replaying recordings
/// and for tests of services that check the caller.
pub fn with_calling_identity<R>(pid: i32, uid: u32, f: impl FnOnce() -> R) -> R {
    let saved = CALLING.with(|c| c.replace(Some((pid, uid))));
    struct Restore(Option<(i32, u32)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CALLING.with(|c| c.set(self.0));
        }
    }
    let _r = Restore(saved);
    f()
}

// ---- thread state -------------------------------------------------------------

struct InBuf {
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

struct ThreadState {
    ps: Weak<ProcessState>,
    out: RefCell<Vec<u8>>,
    inb: RefCell<InBuf>,
}

impl Drop for ThreadState {
    fn drop(&mut self) {
        if let Some(ps) = self.ps.upgrade() {
            let mut zero: i32 = 0;
            // SAFETY: BINDER_THREAD_EXIT takes a pointer to an int.
            unsafe { libc::ioctl(ps.fd.as_raw_fd(), BINDER_THREAD_EXIT as _, &mut zero) };
        }
    }
}

fn push_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_ne_bytes());
}
fn push_struct<T: Copy>(v: &mut Vec<u8>, t: &T) {
    // SAFETY: plain-old-data repr(C) structs.
    let b = unsafe { std::slice::from_raw_parts(t as *const T as *const u8, std::mem::size_of::<T>()) };
    v.extend_from_slice(b);
}

impl ThreadState {
    fn queue_cmd(&self, cmd: u32) {
        push_u32(&mut self.out.borrow_mut(), cmd);
    }
    fn queue_cmd_u64(&self, cmd: u32, v: u64) {
        let mut o = self.out.borrow_mut();
        push_u32(&mut o, cmd);
        o.extend_from_slice(&v.to_ne_bytes());
    }
    fn queue_cmd_struct<T: Copy>(&self, cmd: u32, t: &T) {
        let mut o = self.out.borrow_mut();
        push_u32(&mut o, cmd);
        push_struct(&mut o, t);
    }

    fn avail(&self) -> usize {
        let i = self.inb.borrow();
        i.len - i.pos
    }
    fn read_u32(&self) -> Option<u32> {
        let mut i = self.inb.borrow_mut();
        if i.len - i.pos < 4 {
            return None;
        }
        let v = u32::from_ne_bytes(i.buf[i.pos..i.pos + 4].try_into().unwrap());
        i.pos += 4;
        Some(v)
    }
    fn read_struct<T: Copy + Default>(&self) -> Option<T> {
        let mut i = self.inb.borrow_mut();
        let n = std::mem::size_of::<T>();
        if i.len - i.pos < n {
            return None;
        }
        let mut t = T::default();
        // SAFETY: copying n bytes into a repr(C) POD value.
        unsafe {
            std::ptr::copy_nonoverlapping(i.buf.as_ptr().add(i.pos), &mut t as *mut T as *mut u8, n);
        }
        i.pos += n;
        Some(t)
    }
}

// ---- ProcessState -------------------------------------------------------------

impl ProcessState {
    /// Opens a binder device (`/dev/binder`, or one inside a binderfs mount).
    pub fn open(path: impl AsRef<Path>, max_threads: u32) -> io::Result<Arc<ProcessState>> {
        let c = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: plain syscalls with valid arguments.
        let raw = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just opened.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        let mut v = BinderVersion::default();
        // SAFETY: BINDER_VERSION fills a binder_version.
        if unsafe { libc::ioctl(raw, BINDER_VERSION as _, &mut v) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if v.protocol_version != BINDER_CURRENT_PROTOCOL_VERSION {
            return Err(io::Error::other(format!(
                "binder protocol version {} (expected {})",
                v.protocol_version, BINDER_CURRENT_PROTOCOL_VERSION
            )));
        }
        let mt = max_threads;
        // SAFETY: takes a pointer to u32.
        if unsafe { libc::ioctl(raw, BINDER_SET_MAX_THREADS as _, &mt) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let one: u32 = 1;
        // Best effort (older drivers lack it).
        unsafe { libc::ioctl(raw, BINDER_ENABLE_ONEWAY_SPAM_DETECTION as _, &one) };

        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let map_size = 1024 * 1024 - page * 2;
        // SAFETY: mapping the driver's receive buffer read-only.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_size,
                libc::PROT_READ,
                libc::MAP_PRIVATE | libc::MAP_NORESERVE,
                raw,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Arc::new_cyclic(|w| ProcessState {
            id: NEXT_PS_ID.fetch_add(1, Ordering::Relaxed),
            fd,
            map_base: base,
            map_size,
            nodes: Mutex::new(HashMap::new()),
            proxies: Mutex::new(HashMap::new()),
            deaths: Mutex::new(HashMap::new()),
            next_cookie: AtomicU64::new(1),
            spawned: AtomicU32::new(0),
            max_threads,
            self_weak: w.clone(),
        }))
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn me(&self) -> Arc<ProcessState> {
        self.self_weak.upgrade().expect("ProcessState is alive")
    }

    fn thread_state(&self) -> Rc<ThreadState> {
        THREADS.with(|t| {
            t.borrow_mut()
                .entry(self.id)
                .or_insert_with(|| {
                    Rc::new(ThreadState {
                        ps: self.self_weak.clone(),
                        out: RefCell::new(Vec::with_capacity(256)),
                        inb: RefCell::new(InBuf { buf: vec![0; IN_BUF_SIZE], pos: 0, len: 0 }),
                    })
                })
                .clone()
        })
    }

    // -- objects

    /// The proxy for a handle (the one already alive, or a new one that takes references).
    pub fn proxy_for_handle(&self, handle: u32) -> Arc<Proxy> {
        let mut map = self.proxies.lock().unwrap();
        if let Some(p) = map.get(&handle).and_then(|w| w.upgrade()) {
            return p;
        }
        let p = Proxy::new(handle, self.me());
        map.insert(handle, Arc::downgrade(&p));
        drop(map);
        let mut cmds = Vec::new();
        push_u32(&mut cmds, BC_INCREFS);
        push_u32(&mut cmds, handle);
        push_u32(&mut cmds, BC_ACQUIRE);
        push_u32(&mut cmds, handle);
        self.write_now(&cmds);
        p
    }

    /// Proxy to the context manager (handle 0), normally `servicemanager`.
    pub fn context_manager(&self) -> SpIBinder {
        SpIBinder::Remote(self.proxy_for_handle(0))
    }

    pub(crate) fn proxy_dropped(&self, handle: u32) {
        {
            let mut map = self.proxies.lock().unwrap();
            if map.get(&handle).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&handle);
            }
        }
        let mut cmds = Vec::new();
        push_u32(&mut cmds, BC_RELEASE);
        push_u32(&mut cmds, handle);
        push_u32(&mut cmds, BC_DECREFS);
        push_u32(&mut cmds, handle);
        self.write_now(&cmds);
    }

    pub fn local_by_id(&self, id: u64) -> Option<Arc<dyn Remotable>> {
        self.nodes.lock().unwrap().get(&id).map(|n| n.obj.clone())
    }

    fn register_locals(&self, p: &Parcel) {
        if p.keep.is_empty() {
            return;
        }
        let mut nodes = self.nodes.lock().unwrap();
        for b in &p.keep {
            if let SpIBinder::Local(l) = b {
                nodes
                    .entry(local_id(l))
                    .or_insert_with(|| NodeEntry { obj: l.clone(), weak: 0 });
            }
        }
    }

    /// Becomes the context manager of this binder device (what `servicemanager` is).
    pub fn become_context_manager(&self, obj: Arc<dyn Remotable>) -> io::Result<()> {
        let id = local_id(&obj);
        self.nodes.lock().unwrap().insert(id, NodeEntry { obj, weak: 0 });
        let fbo = FlatBinderObject {
            type_: BINDER_TYPE_BINDER,
            flags: FLAT_BINDER_FLAG_ACCEPTS_FDS,
            binder: id,
            cookie: id,
        };
        // SAFETY: BINDER_SET_CONTEXT_MGR_EXT takes a flat_binder_object.
        let r = unsafe { libc::ioctl(self.raw_fd(), BINDER_SET_CONTEXT_MGR_EXT as _, &fbo) };
        if r < 0 {
            let e = io::Error::last_os_error();
            let zero: i32 = 0;
            // SAFETY: legacy variant takes an int.
            if unsafe { libc::ioctl(self.raw_fd(), BINDER_SET_CONTEXT_MGR as _, &zero) } < 0 {
                return Err(e);
            }
        }
        Ok(())
    }

    // -- writing to the driver outside any command loop

    /// Sends commands right now with a write-only ioctl (used for reference counting).
    fn write_now(&self, cmds: &[u8]) -> StatusT {
        let mut bwr = BinderWriteRead {
            write_size: cmds.len() as u64,
            write_buffer: cmds.as_ptr() as u64,
            ..Default::default()
        };
        loop {
            // SAFETY: bwr points at live buffers for the duration of the call.
            let r = unsafe { libc::ioctl(self.raw_fd(), BINDER_WRITE_READ as _, &mut bwr) };
            if r >= 0 {
                return OK;
            }
            let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if e == libc::EINTR {
                continue;
            }
            return -e;
        }
    }

    // -- the driver conversation

    fn talk_with_driver(&self, ts: &ThreadState, do_receive: bool) -> StatusT {
        let mut out = ts.out.borrow_mut();
        let mut inb = ts.inb.borrow_mut();
        let need_read = do_receive && inb.pos >= inb.len;
        if !need_read && out.is_empty() {
            return OK;
        }
        let mut bwr = BinderWriteRead {
            write_size: out.len() as u64,
            write_consumed: 0,
            write_buffer: out.as_ptr() as u64,
            read_size: if need_read { inb.buf.len() as u64 } else { 0 },
            read_consumed: 0,
            read_buffer: inb.buf.as_mut_ptr() as u64,
        };
        let err = loop {
            // SAFETY: bwr points at live buffers for the duration of the call.
            let r = unsafe { libc::ioctl(self.raw_fd(), BINDER_WRITE_READ as _, &mut bwr) };
            if r >= 0 {
                break OK;
            }
            let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if e == libc::EINTR {
                continue;
            }
            break -e;
        };
        let consumed = (bwr.write_consumed as usize).min(out.len());
        out.drain(..consumed);
        if bwr.read_consumed > 0 {
            inb.pos = 0;
            inb.len = bwr.read_consumed as usize;
        }
        err
    }

    /// Copies a received transaction's data out of the driver's buffer and frees it.
    fn take_buffer(&self, ts: &ThreadState, tr: &BinderTransactionData) -> Parcel {
        let n = tr.data_size as usize;
        let mut data = vec![0u8; n];
        if n > 0 {
            // SAFETY: the driver says [buffer, buffer+data_size) is valid in our mapping.
            unsafe { std::ptr::copy_nonoverlapping(tr.buffer as *const u8, data.as_mut_ptr(), n) };
        }
        let cnt = tr.offsets_size as usize / 8;
        let mut objects = Vec::with_capacity(cnt);
        for i in 0..cnt {
            // SAFETY: offsets array of `cnt` u64 inside the mapping.
            let off = unsafe { std::ptr::read_unaligned((tr.offsets as *const u64).add(i)) };
            objects.push(off as usize);
        }
        ts.queue_cmd_u64(BC_FREE_BUFFER, tr.buffer);
        let mut p = Parcel::from_transaction(data, objects, self.me());
        // The transaction buffer holds references on every handle in it until it is freed, and we
        // free it right away (the data was copied). Take our own references now, held by the
        // parcel, so the objects stay valid for as long as the parcel does (libbinder keeps the
        // buffer itself for that long).
        let handles: Vec<u32> = p
            .objects()
            .iter()
            .filter_map(|&off| crate::parcel::read_flat(p.data(), off))
            .filter(|o| matches!(o.type_, BINDER_TYPE_HANDLE | BINDER_TYPE_WEAK_HANDLE))
            .map(|o| o.binder as u32)
            .collect();
        for h in handles {
            let proxy = self.proxy_for_handle(h);
            p.keep.push(SpIBinder::Remote(proxy));
        }
        p
    }

    fn write_transaction(
        &self,
        ts: &ThreadState,
        cmd: u32,
        flags: u32,
        handle: u32,
        code: u32,
        data: &[u8],
        offsets: &[u64],
    ) {
        let tr = BinderTransactionData {
            target: handle as u64,
            cookie: 0,
            code,
            flags,
            sender_pid: 0,
            sender_euid: 0,
            data_size: data.len() as u64,
            offsets_size: (offsets.len() * 8) as u64,
            buffer: data.as_ptr() as u64,
            offsets: offsets.as_ptr() as u64,
        };
        ts.queue_cmd_struct(cmd, &tr);
    }

    /// Runs one call and returns its reply.
    pub fn transact(
        &self,
        handle: u32,
        code: u32,
        data: &Parcel,
        flags: u32,
    ) -> std::result::Result<Parcel, StatusT> {
        self.register_locals(data);
        let ts = self.thread_state();
        let oneway = flags & TF_ONE_WAY != 0;
        let offsets: Vec<u64> = data.objects().iter().map(|o| *o as u64).collect();
        self.write_transaction(
            &ts,
            BC_TRANSACTION,
            (flags & TF_ONE_WAY) | TF_ACCEPT_FDS,
            handle,
            code,
            data.data(),
            &offsets,
        );
        let mut reply = Parcel::new();
        let st = if oneway {
            self.wait_for_response(&ts, None)
        } else {
            self.wait_for_response(&ts, Some(&mut reply))
        };
        // The reply's buffer was queued for BC_FREE_BUFFER by `take_buffer`. Send it now: the
        // driver releases the references the buffer holds on the binder objects in it only when it
        // is freed, so a caller that drops its last proxy right after the call (and never calls
        // again) would otherwise leave the owner's node alive forever. libbinder does the same
        // (`IPCThreadState::freeBuffer` + `flushCommands` for threads that are not loopers).
        let _ = self.talk_with_driver(&ts, false);
        if st != OK {
            return Err(st);
        }
        reply.rewind();
        Ok(reply)
    }

    fn wait_for_response(&self, ts: &ThreadState, mut reply: Option<&mut Parcel>) -> StatusT {
        loop {
            let st = self.talk_with_driver(ts, true);
            if st != OK {
                return st;
            }
            while ts.avail() >= 4 {
                let cmd = ts.read_u32().unwrap();
                match cmd {
                    BR_TRANSACTION_COMPLETE => {
                        if reply.is_none() {
                            return OK;
                        }
                    }
                    BR_DEAD_REPLY => return DEAD_OBJECT,
                    BR_FAILED_REPLY => return FAILED_TRANSACTION,
                    BR_FROZEN_REPLY => return FAILED_TRANSACTION,
                    BR_ACQUIRE_RESULT => {
                        let _ = ts.read_struct::<i32>();
                    }
                    BR_REPLY => {
                        let Some(tr) = ts.read_struct::<BinderTransactionData>() else {
                            return BAD_VALUE;
                        };
                        let mut p = self.take_buffer(ts, &tr);
                        let Some(out) = reply.as_deref_mut() else {
                            return OK;
                        };
                        if tr.flags & TF_STATUS_CODE != 0 {
                            return p.read_i32().unwrap_or(UNKNOWN_ERROR);
                        }
                        *out = p;
                        return OK;
                    }
                    other => {
                        let st = self.execute_command(ts, other);
                        if st != OK {
                            return st;
                        }
                    }
                }
            }
        }
    }

    fn send_reply(&self, ts: &ThreadState, status: StatusT, mut reply: Parcel) {
        if status == OK {
            self.register_locals(&reply);
            let offsets: Vec<u64> = reply.objects().iter().map(|o| *o as u64).collect();
            self.write_transaction(ts, BC_REPLY, 0, 0, 0, reply.data(), &offsets);
            let _ = self.wait_for_response(ts, None);
            reply.rewind();
        } else {
            let bytes = status.to_ne_bytes();
            self.write_transaction(ts, BC_REPLY, TF_STATUS_CODE, 0, 0, &bytes, &[]);
            let _ = self.wait_for_response(ts, None);
        }
    }

    fn handle_transaction(&self, ts: &ThreadState, tr: BinderTransactionData) {
        let mut data = self.take_buffer(ts, &tr);
        let saved = CALLING.with(|c| c.replace(Some((tr.sender_pid, tr.sender_euid))));
        let mut reply = Parcel::new();
        reply.ps = Some(self.me());
        let target = self.local_by_id(tr.cookie);
        let t0 = std::time::Instant::now();
        let mut what = String::new();
        let status = match target {
            Some(obj) => {
                let st = dispatch_local(&obj, tr.code, &mut data, &mut reply, tr.flags);
                if t0.elapsed().as_millis() >= slow_ms() {
                    what = obj.descriptor();
                }
                st
            }
            None => BAD_TYPE,
        };
        if !what.is_empty() {
            // a handler that holds a caller (an app's main thread waits for the reply of a synchronous call) for tens of ms is a stall the user sees
            eprintln!("rbbinder: SLOW transaction {what} code {} from pid {} took {} ms{}", tr.code, tr.sender_pid, t0.elapsed().as_millis(), if tr.flags & TF_ONE_WAY != 0 { " (one way)" } else { "" });
        }
        CALLING.with(|c| c.set(saved));
        drop(data);
        if tr.flags & TF_ONE_WAY == 0 {
            self.send_reply(ts, status, reply);
        }
    }

    fn execute_command(&self, ts: &ThreadState, cmd: u32) -> StatusT {
        match cmd {
            BR_ERROR => {
                let e = ts.read_struct::<i32>().unwrap_or(UNKNOWN_ERROR);
                return e;
            }
            BR_OK | BR_NOOP | BR_TRANSACTION_COMPLETE => {}
            BR_ACQUIRE_RESULT => {
                let _ = ts.read_struct::<i32>();
            }
            BR_INCREFS | BR_ACQUIRE | BR_RELEASE | BR_DECREFS => {
                let Some(pc) = ts.read_struct::<BinderPtrCookie>() else {
                    return BAD_VALUE;
                };
                match cmd {
                    BR_INCREFS => {
                        if let Some(n) = self.nodes.lock().unwrap().get_mut(&pc.cookie) {
                            n.weak += 1;
                        }
                        ts.queue_cmd_struct(BC_INCREFS_DONE, &pc);
                    }
                    BR_ACQUIRE => ts.queue_cmd_struct(BC_ACQUIRE_DONE, &pc),
                    BR_DECREFS => {
                        let mut nodes = self.nodes.lock().unwrap();
                        if let Some(n) = nodes.get_mut(&pc.cookie) {
                            n.weak -= 1;
                            if n.weak <= 0 {
                                nodes.remove(&pc.cookie);
                            }
                        }
                    }
                    _ => {}
                }
            }
            BR_ATTEMPT_ACQUIRE => {
                let _ = ts.read_struct::<[u64; 3]>();
                ts.queue_cmd_u64(BC_ACQUIRE_RESULT, 1);
            }
            BR_TRANSACTION_SEC_CTX => {
                let Some(s) = ts.read_struct::<BinderTransactionDataSecctx>() else {
                    return BAD_VALUE;
                };
                self.handle_transaction(ts, s.tr);
            }
            BR_TRANSACTION => {
                let Some(tr) = ts.read_struct::<BinderTransactionData>() else {
                    return BAD_VALUE;
                };
                self.handle_transaction(ts, tr);
            }
            BR_DEAD_BINDER => {
                let Some(cookie) = ts.read_struct::<u64>() else {
                    return BAD_VALUE;
                };
                let entry = self.deaths.lock().unwrap().remove(&cookie);
                if let Some(e) = entry {
                    if let Some(p) = e.proxy.upgrade() {
                        e.recipient.binder_died(&SpIBinder::Remote(p));
                    }
                }
                ts.queue_cmd_u64(BC_DEAD_BINDER_DONE, cookie);
            }
            BR_CLEAR_DEATH_NOTIFICATION_DONE => {
                let _ = ts.read_struct::<u64>();
            }
            BR_FINISHED => return TIMED_OUT,
            BR_SPAWN_LOOPER => self.spawn_looper(),
            BR_ONEWAY_SPAM_SUSPECT | BR_TRANSACTION_PENDING_FROZEN => {}
            BR_DEAD_REPLY | BR_FAILED_REPLY | BR_FROZEN_REPLY | BR_REPLY => {
                // A stray one with no one waiting for it.
            }
            _ => return UNKNOWN_ERROR,
        }
        OK
    }

    // -- death notifications

    pub(crate) fn link_to_death(
        &self,
        p: &Arc<Proxy>,
        r: Arc<dyn DeathRecipient>,
    ) -> std::result::Result<u64, StatusT> {
        let cookie = self.next_cookie.fetch_add(1, Ordering::Relaxed);
        self.deaths
            .lock()
            .unwrap()
            .insert(cookie, DeathEntry { proxy: Arc::downgrade(p), recipient: r });
        let hc = BinderHandleCookie { handle: p.handle(), cookie };
        let mut cmds = Vec::new();
        push_u32(&mut cmds, BC_REQUEST_DEATH_NOTIFICATION);
        push_struct(&mut cmds, &hc);
        let st = self.write_now(&cmds);
        if st != OK {
            self.deaths.lock().unwrap().remove(&cookie);
            return Err(st);
        }
        Ok(cookie)
    }

    pub(crate) fn unlink_to_death(&self, handle: u32, cookie: u64) -> std::result::Result<(), StatusT> {
        self.deaths.lock().unwrap().remove(&cookie);
        let hc = BinderHandleCookie { handle, cookie };
        let mut cmds = Vec::new();
        push_u32(&mut cmds, BC_CLEAR_DEATH_NOTIFICATION);
        push_struct(&mut cmds, &hc);
        match self.write_now(&cmds) {
            OK => Ok(()),
            e => Err(e),
        }
    }

    // -- threads

    fn spawn_looper(&self) {
        let ps = self.me();
        let n = self.spawned.fetch_add(1, Ordering::Relaxed) + 1;
        let name = format!("Binder:{}_{:X}", std::process::id(), n);
        let _ = std::thread::Builder::new().name(name).spawn(move || ps.join_thread_pool_inner(false));
    }

    /// Starts the main looper thread (the driver asks for more as needed, up to `max_threads`).
    pub fn start_thread_pool(&self) {
        let ps = self.me();
        let _ = std::thread::Builder::new()
            .name(format!("Binder:{}_1", std::process::id()))
            .spawn(move || ps.join_thread_pool_inner(true));
    }

    /// Turns the calling thread into a looper; does not return until the driver closes.
    pub fn join_thread_pool(&self) {
        self.join_thread_pool_inner(true);
    }

    fn join_thread_pool_inner(&self, is_main: bool) {
        let ts = self.thread_state();
        ts.queue_cmd(if is_main { BC_ENTER_LOOPER } else { BC_REGISTER_LOOPER });
        loop {
            let st = self.talk_with_driver(&ts, true);
            if st != OK {
                break;
            }
            let mut stop = false;
            while ts.avail() >= 4 {
                let cmd = ts.read_u32().unwrap();
                let st = self.execute_command(&ts, cmd);
                if st == TIMED_OUT {
                    stop = true;
                    break;
                }
            }
            if stop {
                break;
            }
        }
        ts.queue_cmd(BC_EXIT_LOOPER);
        let _ = self.talk_with_driver(&ts, false);
    }

    pub fn max_threads(&self) -> u32 {
        self.max_threads
    }
}

/// Runs a call against a local object: the transactions every binder answers
/// itself, the rest by the object.
/// `RB_BINDER_SLOW_MS` (default 30): handlers slower than this are logged.
fn slow_ms() -> u128 {
    use std::sync::OnceLock;
    static MS: OnceLock<u128> = OnceLock::new();
    *MS.get_or_init(|| std::env::var("RB_BINDER_SLOW_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(30))
}

pub(crate) fn dispatch_local(
    obj: &Arc<dyn Remotable>,
    code: u32,
    data: &mut Parcel,
    reply: &mut Parcel,
    flags: u32,
) -> StatusT {
    match code {
        PING_TRANSACTION => OK,
        INTERFACE_TRANSACTION => {
            reply.write_str16(&obj.descriptor());
            OK
        }
        DEBUG_PID_TRANSACTION => {
            reply.write_i32(std::process::id() as i32);
            OK
        }
        SHELL_COMMAND_TRANSACTION => match crate::shellcmd::dispatch(&obj.descriptor(), data) {
            Some(st) => st,
            None => obj.on_transact(code, data, reply, flags),
        },
        _ => obj.on_transact(code, data, reply, flags),
    }
}
