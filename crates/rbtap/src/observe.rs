//! Decoding of `BINDER_WRITE_READ` traffic into recording events, independent of ptrace.
//!
//! The tracer ([`crate::ptrace`]) tells an [`Observer`] "thread T of process P entered/left
//! `ioctl(BINDER_WRITE_READ)` with this `binder_write_read` struct" and lets it read the tracee's
//! memory through [`Mem`]. The observer parses the `BC_*` commands of the write buffer (at
//! entry: the data is what is being sent) and the `BR_*` returns of the read buffer (at exit),
//! reads the payloads they point to, keeps a per-thread stack of open calls to tie replies to
//! requests, and appends [`Event`]s.
//!
//! Design notes (see docs/core/rbtap.md):
//! * `BC_TRANSACTION`/`BC_REPLY` events are emitted at ioctl *entry*, not exit: a receiving
//!   thread can wake up and be observed before the sender's ioctl has returned, and the
//!   recording must keep cause before effect. A command the driver did not consume (seen at
//!   exit) is retracted with a `drop` event.
//! * `BR_*` events are emitted at exit, when the driver has filled the read buffer and the
//!   transaction buffers (in the tracee's binder mmap) are valid until `BC_FREE_BUFFER`.

use std::collections::{HashMap, VecDeque};
use std::io;

use rbbinder::sys::*;

use crate::rec::{Blob, Event, Kind};

/// `BC_TRANSACTION_SG` / `BC_REPLY_SG` (`struct binder_transaction_data_sg` = 72 bytes).
pub const BC_TRANSACTION_SG: u32 = 0x4000_0000 | (72 << 16) | ((b'c' as u32) << 8) | 17;
pub const BC_REPLY_SG: u32 = 0x4000_0000 | (72 << 16) | ((b'c' as u32) << 8) | 18;

/// Sanity cap on one payload read from a tracee.
const MAX_PAYLOAD: u64 = 64 << 20;

/// Reading the memory and the descriptor table of a (traced) process.
pub trait Mem {
    fn read(&self, tgid: i32, addr: u64, len: usize) -> io::Result<Vec<u8>>;
    /// What `/proc/TGID/fd/FD` points to.
    fn fd_link(&self, _tgid: i32, _fd: i32) -> Option<String> {
        None
    }
}

pub fn bwr_from_bytes(b: &[u8]) -> Option<BinderWriteRead> {
    if b.len() < 48 {
        return None;
    }
    let u = |i: usize| u64::from_ne_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    Some(BinderWriteRead {
        write_size: u(0),
        write_consumed: u(1),
        write_buffer: u(2),
        read_size: u(3),
        read_consumed: u(4),
        read_buffer: u(5),
    })
}

pub fn tr_from_bytes(b: &[u8]) -> Option<BinderTransactionData> {
    if b.len() < 64 {
        return None;
    }
    let u64at = |o: usize| u64::from_ne_bytes(b[o..o + 8].try_into().unwrap());
    let u32at = |o: usize| u32::from_ne_bytes(b[o..o + 4].try_into().unwrap());
    Some(BinderTransactionData {
        target: u64at(0),
        cookie: u64at(8),
        code: u32at(16),
        flags: u32at(20),
        sender_pid: u32at(24) as i32,
        sender_euid: u32at(28),
        data_size: u64at(32),
        offsets_size: u64at(40),
        buffer: u64at(48),
        offsets: u64at(56),
    })
}

/// One decoded command of a write buffer.
#[derive(Clone, Debug)]
pub enum Bc {
    Transaction { tr: BinderTransactionData, sg: Option<u64> },
    Reply { tr: BinderTransactionData, sg: Option<u64> },
    RequestDeath { handle: u32, cookie: u64 },
    ClearDeath { handle: u32, cookie: u64 },
    DeadBinderDone { cookie: u64 },
    Other(u32),
}

/// One decoded return of a read buffer.
#[derive(Clone, Debug)]
pub enum Br {
    Transaction { tr: BinderTransactionData, secctx: Option<u64> },
    Reply { tr: BinderTransactionData },
    DeadReply,
    FailedReply,
    FrozenReply,
    DeadBinder { cookie: u64 },
    ClearDeathDone { cookie: u64 },
    Other(u32),
}

fn cmd_size(cmd: u32) -> usize {
    ((cmd >> 16) & 0x3fff) as usize
}

/// Parses a write buffer into `(command, end offset)`; stops at a truncated command.
pub fn parse_bc(buf: &[u8]) -> Vec<(Bc, usize)> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 4 <= buf.len() {
        let cmd = u32::from_ne_bytes(buf[p..p + 4].try_into().unwrap());
        let n = cmd_size(cmd);
        if p + 4 + n > buf.len() {
            break;
        }
        let pl = &buf[p + 4..p + 4 + n];
        let item = match cmd {
            BC_TRANSACTION | BC_TRANSACTION_SG | BC_REPLY | BC_REPLY_SG => match tr_from_bytes(pl) {
                Some(tr) => {
                    let sg = (n >= 72).then(|| u64::from_ne_bytes(pl[64..72].try_into().unwrap()));
                    if cmd == BC_TRANSACTION || cmd == BC_TRANSACTION_SG {
                        Bc::Transaction { tr, sg }
                    } else {
                        Bc::Reply { tr, sg }
                    }
                }
                None => Bc::Other(cmd),
            },
            BC_REQUEST_DEATH_NOTIFICATION | BC_CLEAR_DEATH_NOTIFICATION if n >= 12 => {
                let handle = u32::from_ne_bytes(pl[0..4].try_into().unwrap());
                let cookie = u64::from_ne_bytes(pl[4..12].try_into().unwrap());
                if cmd == BC_REQUEST_DEATH_NOTIFICATION {
                    Bc::RequestDeath { handle, cookie }
                } else {
                    Bc::ClearDeath { handle, cookie }
                }
            }
            BC_DEAD_BINDER_DONE if n >= 8 => {
                Bc::DeadBinderDone { cookie: u64::from_ne_bytes(pl[0..8].try_into().unwrap()) }
            }
            other => Bc::Other(other),
        };
        p += 4 + n;
        out.push((item, p));
    }
    out
}

/// Parses a read buffer.
pub fn parse_br(buf: &[u8]) -> Vec<Br> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 4 <= buf.len() {
        let cmd = u32::from_ne_bytes(buf[p..p + 4].try_into().unwrap());
        let n = cmd_size(cmd);
        if p + 4 + n > buf.len() {
            break;
        }
        let pl = &buf[p + 4..p + 4 + n];
        let item = match cmd {
            BR_TRANSACTION => tr_from_bytes(pl).map(|tr| Br::Transaction { tr, secctx: None }),
            BR_TRANSACTION_SEC_CTX if n >= 72 => tr_from_bytes(pl).map(|tr| Br::Transaction {
                tr,
                secctx: Some(u64::from_ne_bytes(pl[64..72].try_into().unwrap())),
            }),
            BR_REPLY => tr_from_bytes(pl).map(|tr| Br::Reply { tr }),
            BR_DEAD_REPLY => Some(Br::DeadReply),
            BR_FAILED_REPLY => Some(Br::FailedReply),
            BR_FROZEN_REPLY => Some(Br::FrozenReply),
            BR_DEAD_BINDER if n >= 8 => {
                Some(Br::DeadBinder { cookie: u64::from_ne_bytes(pl[0..8].try_into().unwrap()) })
            }
            BR_CLEAR_DEATH_NOTIFICATION_DONE if n >= 8 => {
                Some(Br::ClearDeathDone { cookie: u64::from_ne_bytes(pl[0..8].try_into().unwrap()) })
            }
            _ => None,
        };
        out.push(item.unwrap_or(Br::Other(cmd)));
        p += 4 + n;
    }
    out
}

#[derive(Clone, Copy, Debug)]
enum Frame {
    /// This thread called out and waits for the reply to this id.
    Out(u64),
    /// This thread serves this incoming transaction and must reply to it.
    In(u64),
}

/// The part of a request that survives translation by the driver (object records change,
/// everything else is copied): used to tie a `TxIn` to the `TxOut` that caused it.
#[derive(Clone, Debug)]
struct OutSig {
    id: u64,
    pid: i32,
    code: u32,
    oneway: bool,
    size: usize,
    n_objs: usize,
    hash: u64,
}

fn sig_hash(data: &[u8], offsets: &[usize]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    let mut oi = 0;
    while i < data.len() {
        if oi < offsets.len() && i == offsets[oi] {
            i += 24;
            oi += 1;
            continue;
        }
        h ^= data[i] as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    h
}

/// What `on_enter` remembers until the matching `on_exit` of the same thread.
#[derive(Debug)]
pub struct EntryState {
    bwr: BinderWriteRead,
    /// `(end offset in the entry's write buffer, tx id if it was a BC_TRANSACTION)`.
    items: Vec<(usize, Option<u64>)>,
}

#[derive(Default)]
pub struct Observer {
    events: Vec<Event>,
    next_id: u64,
    stacks: HashMap<i32, Vec<Frame>>,
    pending_out: VecDeque<OutSig>,
}

impl Observer {
    pub fn new() -> Observer {
        Observer { next_id: 1, ..Default::default() }
    }

    /// Takes the events produced so far.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Adds an event produced by the caller (process events), keeping the order.
    pub fn push(&mut self, e: Event) {
        self.events.push(e);
    }

    /// A thread is gone: forget its open calls.
    pub fn thread_exit(&mut self, tid: i32) {
        self.stacks.remove(&tid);
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn pop(&mut self, tid: i32, out: bool) -> u64 {
        let Some(st) = self.stacks.get_mut(&tid) else { return 0 };
        for i in (0..st.len()).rev() {
            match (st[i], out) {
                (Frame::Out(id), true) | (Frame::In(id), false) => {
                    st.remove(i);
                    return id;
                }
                _ => {}
            }
        }
        0
    }

    fn capture(mem: &dyn Mem, tgid: i32, tr: &BinderTransactionData) -> (Blob, Option<String>) {
        let mut blob = Blob::default();
        let mut err = None;
        if tr.data_size > 0 && tr.data_size <= MAX_PAYLOAD {
            match mem.read(tgid, tr.buffer, tr.data_size as usize) {
                Ok(d) => blob.data = d,
                Err(e) => err = Some(format!("cannot read data: {e}")),
            }
        }
        if tr.offsets_size > 0 && tr.offsets_size <= MAX_PAYLOAD && !blob.data.is_empty() {
            match mem.read(tgid, tr.offsets, tr.offsets_size as usize) {
                Ok(o) => {
                    blob.offsets = o
                        .chunks_exact(8)
                        .map(|c| u64::from_ne_bytes(c.try_into().unwrap()) as usize)
                        .collect();
                }
                Err(e) => err = Some(format!("cannot read offsets: {e}")),
            }
        }
        for &off in &blob.offsets {
            if let Some(w) = blob.data.get(off..off + 16) {
                if u32::from_ne_bytes(w[0..4].try_into().unwrap()) == BINDER_TYPE_FD {
                    let fd = u32::from_ne_bytes(w[8..12].try_into().unwrap()) as i32;
                    blob.fds.push(mem.fd_link(tgid, fd).unwrap_or_else(|| format!("fd {fd}")));
                }
            }
        }
        (blob, err)
    }

    fn status_of(tr: &BinderTransactionData, blob: &Blob) -> Option<i32> {
        (tr.flags & TF_STATUS_CODE != 0 && blob.data.len() >= 4)
            .then(|| i32::from_ne_bytes(blob.data[0..4].try_into().unwrap()))
    }

    /// `ioctl(fd, BINDER_WRITE_READ, bwr)` is about to run.
    pub fn on_enter(
        &mut self,
        t: u64,
        tgid: i32,
        tid: i32,
        bwr: &BinderWriteRead,
        mem: &dyn Mem,
    ) -> EntryState {
        let mut st = EntryState { bwr: *bwr, items: Vec::new() };
        let remaining = bwr.write_size.saturating_sub(bwr.write_consumed);
        if remaining == 0 || remaining > MAX_PAYLOAD {
            return st;
        }
        let Ok(buf) = mem.read(tgid, bwr.write_buffer + bwr.write_consumed, remaining as usize) else {
            return st;
        };
        for (cmd, end) in parse_bc(&buf) {
            let mut tx_id = None;
            match cmd {
                Bc::Transaction { tr, sg } => {
                    let id = self.new_id();
                    tx_id = Some(id);
                    let (blob, err) = Self::capture(mem, tgid, &tr);
                    let mut e = Event::new(Kind::TxOut, t);
                    e.id = id;
                    e.pid = tgid;
                    e.tid = tid;
                    e.target = tr.target as u32 as u64;
                    e.code = tr.code;
                    e.flags = tr.flags;
                    e.cookie = sg.unwrap_or(0);
                    e.text = err;
                    if tr.flags & TF_ONE_WAY == 0 {
                        self.stacks.entry(tid).or_default().push(Frame::Out(id));
                    }
                    self.pending_out.push_back(OutSig {
                        id,
                        pid: tgid,
                        code: tr.code,
                        oneway: tr.flags & TF_ONE_WAY != 0,
                        size: blob.data.len(),
                        n_objs: blob.offsets.len(),
                        hash: sig_hash(&blob.data, &blob.offsets),
                    });
                    while self.pending_out.len() > 4096 {
                        self.pending_out.pop_front();
                    }
                    e.blob = blob;
                    self.events.push(e);
                }
                Bc::Reply { tr, .. } => {
                    let re = self.pop(tid, false);
                    let (blob, err) = Self::capture(mem, tgid, &tr);
                    let mut e = Event::new(Kind::RepOut, t);
                    e.re = re;
                    e.pid = tgid;
                    e.tid = tid;
                    e.flags = tr.flags;
                    e.status = Self::status_of(&tr, &blob);
                    e.text = err;
                    e.blob = blob;
                    self.events.push(e);
                }
                Bc::RequestDeath { handle, cookie } | Bc::ClearDeath { handle, cookie } => {
                    let mut e = Event::new(Kind::Death, t);
                    e.pid = tgid;
                    e.tid = tid;
                    e.target = handle as u64;
                    e.cookie = cookie;
                    e.text = Some(if matches!(cmd, Bc::RequestDeath { .. }) { "request" } else { "clear" }.into());
                    self.events.push(e);
                }
                Bc::DeadBinderDone { cookie } => {
                    let mut e = Event::new(Kind::Death, t);
                    e.pid = tgid;
                    e.tid = tid;
                    e.cookie = cookie;
                    e.text = Some("done".into());
                    self.events.push(e);
                }
                Bc::Other(_) => {}
            }
            st.items.push((end, tx_id));
        }
        st
    }

    /// The ioctl returned. `after` is the `binder_write_read` struct as the driver left it
    /// (`None` if it could not be read); `mem` is read again for the payloads of `BR_*`.
    pub fn on_exit(
        &mut self,
        t: u64,
        tgid: i32,
        tid: i32,
        st: EntryState,
        after: Option<BinderWriteRead>,
        mem: &dyn Mem,
    ) {
        let Some(after) = after else { return };
        let consumed = after.write_consumed.saturating_sub(st.bwr.write_consumed);
        for (end, id) in &st.items {
            if (*end as u64) > consumed {
                if let Some(id) = id {
                    let mut e = Event::new(Kind::Drop, t);
                    e.re = *id;
                    e.pid = tgid;
                    e.tid = tid;
                    self.events.push(e);
                    self.pending_out.retain(|s| s.id != *id);
                    if let Some(s) = self.stacks.get_mut(&tid) {
                        s.retain(|f| !matches!(f, Frame::Out(i) if i == id));
                    }
                }
            }
        }
        if after.read_consumed <= st.bwr.read_consumed || after.read_consumed - st.bwr.read_consumed > MAX_PAYLOAD {
            return;
        }
        let n = (after.read_consumed - st.bwr.read_consumed) as usize;
        let Ok(buf) = mem.read(tgid, st.bwr.read_buffer + st.bwr.read_consumed, n) else { return };
        for br in parse_br(&buf) {
            match br {
                Br::Transaction { tr, secctx } => {
                    let id = self.new_id();
                    let (blob, err) = Self::capture(mem, tgid, &tr);
                    let mut e = Event::new(Kind::TxIn, t);
                    e.id = id;
                    e.pid = tgid;
                    e.tid = tid;
                    e.target = tr.target;
                    e.cookie = tr.cookie;
                    e.code = tr.code;
                    e.flags = tr.flags;
                    e.from_pid = Some(tr.sender_pid);
                    e.from_uid = Some(tr.sender_euid);
                    e.text = err;
                    if let Some(p) = secctx {
                        if let Ok(s) = mem.read(tgid, p, 256) {
                            let end = s.iter().position(|b| *b == 0).unwrap_or(s.len());
                            e.text = Some(String::from_utf8_lossy(&s[..end]).into_owned());
                        }
                    }
                    // tie it to the sender's TxOut when both ends are traced
                    let h = sig_hash(&blob.data, &blob.offsets);
                    let oneway = tr.flags & TF_ONE_WAY != 0;
                    if let Some(pos) = self.pending_out.iter().position(|s| {
                        // the driver reports sender_pid 0 for one-way transactions
                        (s.pid == tr.sender_pid || (oneway && tr.sender_pid == 0))
                            && s.code == tr.code
                            && s.oneway == oneway
                            && s.size == blob.data.len()
                            && s.n_objs == blob.offsets.len()
                            && s.hash == h
                    }) {
                        e.link = Some(self.pending_out.remove(pos).unwrap().id);
                    }
                    if !oneway {
                        self.stacks.entry(tid).or_default().push(Frame::In(id));
                    }
                    e.blob = blob;
                    self.events.push(e);
                }
                Br::Reply { tr } => {
                    let re = self.pop(tid, true);
                    let (blob, err) = Self::capture(mem, tgid, &tr);
                    let mut e = Event::new(Kind::RepIn, t);
                    e.re = re;
                    e.pid = tgid;
                    e.tid = tid;
                    e.from_pid = Some(tr.sender_pid);
                    e.flags = tr.flags;
                    e.status = Self::status_of(&tr, &blob);
                    e.text = err;
                    e.blob = blob;
                    self.events.push(e);
                }
                Br::DeadReply | Br::FailedReply | Br::FrozenReply => {
                    let re = self.pop(tid, true);
                    let mut e = Event::new(Kind::Fail, t);
                    e.re = re;
                    e.pid = tgid;
                    e.tid = tid;
                    e.text = Some(
                        match br {
                            Br::DeadReply => "dead_reply",
                            Br::FailedReply => "failed_reply",
                            _ => "frozen_reply",
                        }
                        .into(),
                    );
                    self.events.push(e);
                }
                Br::DeadBinder { cookie } => {
                    let mut e = Event::new(Kind::Death, t);
                    e.pid = tgid;
                    e.tid = tid;
                    e.cookie = cookie;
                    e.text = Some("notify".into());
                    self.events.push(e);
                }
                Br::ClearDeathDone { .. } | Br::Other(_) => {}
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A fake address space: regions at addresses.
    #[derive(Default)]
    pub struct FakeMem {
        pub regions: RefCell<Vec<(u64, Vec<u8>)>>,
    }
    impl FakeMem {
        pub fn put(&self, addr: u64, bytes: Vec<u8>) {
            self.regions.borrow_mut().push((addr, bytes));
        }
    }
    impl Mem for FakeMem {
        fn read(&self, _tgid: i32, addr: u64, len: usize) -> io::Result<Vec<u8>> {
            for (a, b) in self.regions.borrow().iter() {
                if addr >= *a && addr + len as u64 <= *a + b.len() as u64 {
                    let o = (addr - a) as usize;
                    return Ok(b[o..o + len].to_vec());
                }
            }
            Err(io::Error::from_raw_os_error(libc::EFAULT))
        }
        fn fd_link(&self, _tgid: i32, fd: i32) -> Option<String> {
            Some(format!("/fake/fd{fd}"))
        }
    }

    pub fn tr_bytes(tr: &BinderTransactionData) -> Vec<u8> {
        let mut v = Vec::new();
        for x in [tr.target, tr.cookie] {
            v.extend_from_slice(&x.to_ne_bytes());
        }
        v.extend_from_slice(&tr.code.to_ne_bytes());
        v.extend_from_slice(&tr.flags.to_ne_bytes());
        v.extend_from_slice(&tr.sender_pid.to_ne_bytes());
        v.extend_from_slice(&tr.sender_euid.to_ne_bytes());
        for x in [tr.data_size, tr.offsets_size, tr.buffer, tr.offsets] {
            v.extend_from_slice(&x.to_ne_bytes());
        }
        v
    }

    fn cmd_buf(items: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut v = Vec::new();
        for (c, p) in items {
            v.extend_from_slice(&c.to_ne_bytes());
            v.extend_from_slice(p);
        }
        v
    }

    fn flat_fd(fd: u32) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&BINDER_TYPE_FD.to_ne_bytes());
        o.extend_from_slice(&0x7fu32.to_ne_bytes());
        o.extend_from_slice(&(fd as u64).to_ne_bytes());
        o.extend_from_slice(&0u64.to_ne_bytes());
        o
    }

    fn bwr(ws: u64, wc: u64, wb: u64, rs: u64, rc: u64, rb: u64) -> BinderWriteRead {
        BinderWriteRead { write_size: ws, write_consumed: wc, write_buffer: wb, read_size: rs, read_consumed: rc, read_buffer: rb }
    }

    #[test]
    fn stream_parsers_handle_sizes_and_truncation() {
        let tr = BinderTransactionData { code: 5, ..Default::default() };
        let mut b = cmd_buf(&[(BC_ENTER_LOOPER, vec![]), (BC_TRANSACTION, tr_bytes(&tr)), (BC_FREE_BUFFER, vec![0; 8])]);
        let items = parse_bc(&b);
        assert_eq!(items.len(), 3);
        assert!(matches!(items[1].0, Bc::Transaction { tr, .. } if tr.code == 5));
        assert_eq!(items[2].1, b.len());
        b.truncate(b.len() - 3);
        assert_eq!(parse_bc(&b).len(), 2, "a truncated command is dropped");
        let r = cmd_buf(&[(BR_NOOP, vec![]), (BR_TRANSACTION_COMPLETE, vec![]), (BR_DEAD_REPLY, vec![])]);
        let v = parse_br(&r);
        assert!(matches!(v[2], Br::DeadReply));
        assert_eq!(BC_TRANSACTION_SG, 0x4048_6311);
        assert_eq!(BC_REPLY_SG, 0x4048_6312);
    }

    /// client thread 10 (pid 1) calls handle 3; server thread 21 (pid 2) receives it, calls back
    /// (nested) and replies; the client gets the reply.
    #[test]
    fn calls_nested_calls_and_links() {
        let mem = FakeMem::default();
        let mut o = Observer::new();
        let mut data = vec![1u8, 2, 3, 4];
        data.extend(flat_fd(9));
        let offs = 4u64.to_ne_bytes().to_vec();
        mem.put(0x1000, data.clone());
        mem.put(0x2000, offs.clone());
        let tr = BinderTransactionData {
            target: 3,
            code: 7,
            flags: TF_ACCEPT_FDS,
            data_size: data.len() as u64,
            offsets_size: 8,
            buffer: 0x1000,
            offsets: 0x2000,
            ..Default::default()
        };
        let w = cmd_buf(&[(BC_TRANSACTION, tr_bytes(&tr))]);
        mem.put(0x3000, w.clone());
        let b0 = bwr(w.len() as u64, 0, 0x3000, 256, 0, 0x4000);
        let st = o.on_enter(100, 1, 10, &b0, &mem);
        let ev = o.take_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, Kind::TxOut);
        assert_eq!((ev[0].id, ev[0].target, ev[0].code, ev[0].pid, ev[0].tid), (1, 3, 7, 1, 10));
        assert_eq!(ev[0].blob.data, data);
        assert_eq!(ev[0].blob.offsets, vec![4]);
        assert_eq!(ev[0].blob.fds, vec!["/fake/fd9".to_string()]);
        // exit: consumed everything, read a TRANSACTION_COMPLETE
        let rb = cmd_buf(&[(BR_NOOP, vec![]), (BR_TRANSACTION_COMPLETE, vec![])]);
        mem.put(0x4000, rb.clone());
        o.on_exit(101, 1, 10, st, Some(bwr(w.len() as u64, w.len() as u64, 0x3000, 256, rb.len() as u64, 0x4000)), &mem);
        assert!(o.take_events().is_empty());

        // server thread 21 of pid 2 receives it (same bytes outside the object)
        let mut srv_data = data.clone();
        srv_data[4 + 8] = 33; // the fd number differs on the receiving side
        mem.put(0x5000, srv_data.clone());
        mem.put(0x6000, offs.clone());
        let tin = BinderTransactionData {
            target: 0xaa00,
            cookie: 0xaa00,
            code: 7,
            flags: TF_ACCEPT_FDS,
            sender_pid: 1,
            sender_euid: 1000,
            data_size: srv_data.len() as u64,
            offsets_size: 8,
            buffer: 0x5000,
            offsets: 0x6000,
        };
        let rb = cmd_buf(&[(BR_NOOP, vec![]), (BR_TRANSACTION, tr_bytes(&tin))]);
        mem.put(0x7000, rb.clone());
        let st = o.on_enter(102, 2, 21, &bwr(0, 0, 0, 256, 0, 0x7000), &mem);
        o.on_exit(103, 2, 21, st, Some(bwr(0, 0, 0, 256, rb.len() as u64, 0x7000)), &mem);
        let ev = o.take_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, Kind::TxIn);
        assert_eq!((ev[0].from_pid, ev[0].from_uid, ev[0].link), (Some(1), Some(1000), Some(1)));
        assert_eq!(ev[0].blob.fds, vec!["/fake/fd33".to_string()]);
        let in_id = ev[0].id;

        // the server calls back into pid 1 (nested), thread 21 again
        let tr2 = BinderTransactionData { target: 4, code: 8, data_size: 4, buffer: 0x8000, ..Default::default() };
        mem.put(0x8000, vec![9, 9, 9, 9]);
        let w2 = cmd_buf(&[(BC_TRANSACTION, tr_bytes(&tr2))]);
        mem.put(0x9000, w2.clone());
        let st = o.on_enter(104, 2, 21, &bwr(w2.len() as u64, 0, 0x9000, 256, 0, 0xb000), &mem);
        let nested = o.take_events();
        assert_eq!(nested[0].kind, Kind::TxOut);
        // the reply to the nested call arrives (BR_REPLY), then the server replies to the outer one
        let rep = BinderTransactionData { data_size: 4, buffer: 0xa000, sender_pid: 1, ..Default::default() };
        mem.put(0xa000, vec![5, 5, 5, 5]);
        let rb = cmd_buf(&[(BR_REPLY, tr_bytes(&rep))]);
        mem.put(0xb000, rb.clone());
        o.on_exit(105, 2, 21, st, Some(bwr(w2.len() as u64, w2.len() as u64, 0x9000, 256, rb.len() as u64, 0xb000)), &mem);
        let ev = o.take_events();
        assert_eq!(ev[0].kind, Kind::RepIn);
        assert_eq!(ev[0].re, nested[0].id);
        assert_eq!(ev[0].blob.data, vec![5, 5, 5, 5]);

        let r_out = BinderTransactionData { data_size: 4, buffer: 0xc000, ..Default::default() };
        mem.put(0xc000, vec![6, 6, 6, 6]);
        let w3 = cmd_buf(&[(BC_FREE_BUFFER, vec![0; 8]), (BC_REPLY, tr_bytes(&r_out))]);
        mem.put(0xd000, w3.clone());
        let st = o.on_enter(106, 2, 21, &bwr(w3.len() as u64, 0, 0xd000, 0, 0, 0), &mem);
        let ev = o.take_events();
        assert_eq!(ev[0].kind, Kind::RepOut);
        assert_eq!(ev[0].re, in_id, "the reply answers the incoming call, not the nested one");
        o.on_exit(107, 2, 21, st, Some(bwr(w3.len() as u64, w3.len() as u64, 0xd000, 0, 0, 0)), &mem);

        // back in the client: the reply to the first call
        let rep = BinderTransactionData { data_size: 4, buffer: 0xe000, sender_pid: 2, ..Default::default() };
        mem.put(0xe000, vec![6, 6, 6, 6]);
        let rb = cmd_buf(&[(BR_REPLY, tr_bytes(&rep))]);
        mem.put(0xf000, rb.clone());
        let st = o.on_enter(108, 1, 10, &bwr(0, 0, 0, 256, 0, 0xf000), &mem);
        o.on_exit(109, 1, 10, st, Some(bwr(0, 0, 0, 256, rb.len() as u64, 0xf000)), &mem);
        let ev = o.take_events();
        assert_eq!((ev[0].kind, ev[0].re, ev[0].from_pid), (Kind::RepIn, 1, Some(2)));
    }

    #[test]
    fn oneway_status_replies_failures_and_drops() {
        let mem = FakeMem::default();
        let mut o = Observer::new();
        mem.put(0x1000, vec![1, 1, 1, 1]);
        let ow = BinderTransactionData { flags: TF_ONE_WAY, data_size: 4, buffer: 0x1000, ..Default::default() };
        let sync = BinderTransactionData { code: 2, data_size: 4, buffer: 0x1000, ..Default::default() };
        let w = cmd_buf(&[(BC_TRANSACTION, tr_bytes(&ow)), (BC_TRANSACTION, tr_bytes(&sync)), (BC_TRANSACTION, tr_bytes(&sync))]);
        mem.put(0x3000, w.clone());
        let st = o.on_enter(1, 5, 50, &bwr(w.len() as u64, 0, 0x3000, 128, 0, 0x4000), &mem);
        assert_eq!(o.take_events().len(), 3);
        // the driver consumed only the first two (error on the third), then answered DEAD_REPLY
        let one = 4 + 64;
        let rb = cmd_buf(&[(BR_DEAD_REPLY, vec![])]);
        mem.put(0x4000, rb.clone());
        o.on_exit(2, 5, 50, st, Some(bwr(w.len() as u64, 2 * one as u64, 0x3000, 128, rb.len() as u64, 0x4000)), &mem);
        let ev = o.take_events();
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].kind, Kind::Drop);
        assert_eq!(ev[0].re, 3);
        assert_eq!(ev[1].kind, Kind::Fail);
        assert_eq!(ev[1].re, 2, "the failure belongs to the (only) sync call still open; oneway was never pushed");
        assert_eq!(ev[1].text.as_deref(), Some("dead_reply"));

        // a status reply (TF_STATUS_CODE): the payload is the status
        let st_tr = BinderTransactionData { flags: TF_STATUS_CODE, data_size: 4, buffer: 0x5000, ..Default::default() };
        mem.put(0x5000, (-32i32).to_ne_bytes().to_vec());
        let w = cmd_buf(&[(BC_REPLY, tr_bytes(&st_tr))]);
        mem.put(0x6000, w.clone());
        let _ = o.on_enter(3, 5, 51, &bwr(w.len() as u64, 0, 0x6000, 0, 0, 0), &mem);
        let ev = o.take_events();
        assert_eq!((ev[0].kind, ev[0].re, ev[0].status), (Kind::RepOut, 0, Some(-32)), "no open request: re = 0");
    }
}
