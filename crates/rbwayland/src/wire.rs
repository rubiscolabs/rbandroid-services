//! The Wayland wire format (wayland.xml, "Wire Format"; libwayland `connection.c`), hand written.
//!
//! * A message is `object id (u32) | size << 16 | opcode (u32) | body`, all words in **native byte order**
//!   (this crate targets little endian Linux only; the golden tests pin the bytes).
//! * `int`/`uint` one word; `fixed` is signed 24.8; `string` is `u32 len (with the NUL)` + bytes + NUL + padding to
//!   4, a null string is length 0 and nothing else; `array` is `u32 len` + bytes + padding; `object`/`new_id` one
//!   word (0 = null); `fd` takes **no space in the stream** (it travels in `SCM_RIGHTS` ancillary data, one fd per
//!   `fd` argument, in order); `new_id` without an interface (`wl_registry.bind`) is `string interface, u32 version,
//!   u32 id`.
//! * Ancillary fds belong to the `sendmsg` that carries the first byte of their message ([`Transport`]).
//!
//! [`encode`]/[`decode`] work on the signature tables of [`crate::proto`], so the client and the test compositor
//! share nothing but the tables.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use crate::proto::{Arg, MsgDesc};

pub const HEADER: usize = 8;
/// Largest message we send (libwayland's default connection buffer).
pub const MAX_SEND: usize = 4096;
/// Largest message we accept.
pub const MAX_RECV: usize = 1 << 16;
/// `MAX_FDS_OUT` of libwayland: fds that can ride one `sendmsg`.
pub const MAX_FDS_PER_MSG: usize = 28;

#[derive(Debug)]
pub enum Value {
    Int(i32),
    Uint(u32),
    /// 24.8 fixed point, raw.
    Fixed(i32),
    Str(Option<String>),
    Array(Vec<u8>),
    Fd(OwnedFd),
    /// 0 is null.
    Object(u32),
    NewId(u32),
    /// `wl_registry.bind`: interface name, version, new id.
    NewIdDyn { interface: String, version: u32, id: u32 },
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(Some(s.to_string()))
    }
    pub fn fixed(f: f64) -> Value {
        Value::Fixed(to_fixed(f))
    }
    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Value::Uint(v) | Value::Object(v) | Value::NewId(v) => Some(*v),
            Value::Int(v) | Value::Fixed(v) => Some(*v as u32),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::Int(v) | Value::Fixed(v) => Some(*v),
            Value::Uint(v) | Value::Object(v) | Value::NewId(v) => Some(*v as i32),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(Some(s)) => Some(s),
            _ => None,
        }
    }
    /// A fixed value as f64.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Fixed(v) => Some(from_fixed(*v)),
            _ => None,
        }
    }
}

/// `wl_fixed_from_double`: round to nearest 1/256.
pub fn to_fixed(f: f64) -> i32 {
    (f * 256.0).round() as i32
}

pub fn from_fixed(v: i32) -> f64 {
    v as f64 / 256.0
}

#[derive(Debug)]
pub enum WireError {
    TooLong(usize),
    Short,
    BadMessage(String),
    TooManyFds,
    Io(io::Error),
    Eof,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::TooLong(n) => write!(f, "message of {n} bytes is longer than {MAX_SEND}"),
            WireError::Short => write!(f, "message shorter than its signature"),
            WireError::BadMessage(s) => write!(f, "malformed message: {s}"),
            WireError::TooManyFds => write!(f, "more than {MAX_FDS_PER_MSG} fds in one message"),
            WireError::Io(e) => write!(f, "socket: {e}"),
            WireError::Eof => write!(f, "connection closed"),
        }
    }
}

impl std::error::Error for WireError {}

impl From<io::Error> for WireError {
    fn from(e: io::Error) -> Self {
        WireError::Io(e)
    }
}

/// One encoded message and the fds that go with it.
#[derive(Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// Encodes one message. The values must match the message's signature (use [`check_args`] first when they come
/// from untrusted code).
pub fn encode(object: u32, opcode: u16, args: Vec<Value>) -> Result<Encoded, WireError> {
    let mut b = vec![0u8; HEADER];
    let mut fds = vec![];
    for a in args {
        match a {
            Value::Int(v) => b.extend_from_slice(&v.to_ne_bytes()),
            Value::Uint(v) | Value::Object(v) | Value::NewId(v) => b.extend_from_slice(&v.to_ne_bytes()),
            Value::Fixed(v) => b.extend_from_slice(&v.to_ne_bytes()),
            Value::Str(None) => b.extend_from_slice(&0u32.to_ne_bytes()),
            Value::Str(Some(s)) => put_str(&mut b, &s),
            Value::Array(a) => {
                b.extend_from_slice(&(a.len() as u32).to_ne_bytes());
                b.extend_from_slice(&a);
                b.resize(pad4(b.len()), 0);
            }
            Value::Fd(fd) => fds.push(fd),
            Value::NewIdDyn { interface, version, id } => {
                put_str(&mut b, &interface);
                b.extend_from_slice(&version.to_ne_bytes());
                b.extend_from_slice(&id.to_ne_bytes());
            }
        }
    }
    if b.len() > MAX_SEND {
        return Err(WireError::TooLong(b.len()));
    }
    if fds.len() > MAX_FDS_PER_MSG {
        return Err(WireError::TooManyFds);
    }
    b[0..4].copy_from_slice(&object.to_ne_bytes());
    let w = ((b.len() as u32) << 16) | opcode as u32;
    b[4..8].copy_from_slice(&w.to_ne_bytes());
    Ok(Encoded { bytes: b, fds })
}

fn put_str(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(&((s.len() + 1) as u32).to_ne_bytes());
    b.extend_from_slice(s.as_bytes());
    b.push(0);
    b.resize(pad4(b.len()), 0);
}

/// Does `args` have the shape `desc` says (kinds only; interfaces of objects are the caller's business)?
pub fn check_args(desc: &MsgDesc, args: &[Value]) -> Result<(), String> {
    if desc.args.len() != args.len() {
        return Err(format!("{} takes {} arguments, got {}", desc.name, desc.args.len(), args.len()));
    }
    for (i, (a, v)) in desc.args.iter().zip(args).enumerate() {
        let ok = match (a, v) {
            (Arg::Int, Value::Int(_)) | (Arg::Uint, Value::Uint(_)) | (Arg::Fixed, Value::Fixed(_)) => true,
            (Arg::Str, Value::Str(Some(_))) | (Arg::StrNull, Value::Str(_)) => true,
            (Arg::Array, Value::Array(_)) | (Arg::Fd, Value::Fd(_)) => true,
            (Arg::Object(_), Value::Object(id)) => *id != 0,
            (Arg::ObjectNull(_), Value::Object(_)) => true,
            (Arg::NewId(Some(_)), Value::NewId(id)) => *id != 0,
            (Arg::NewId(None), Value::NewIdDyn { .. }) => true,
            _ => false,
        };
        if !ok {
            return Err(format!("{}: argument {i} is {v:?}, signature says {a:?}", desc.name));
        }
    }
    Ok(())
}

fn word(body: &[u8], pos: &mut usize) -> Result<u32, WireError> {
    let end = *pos + 4;
    let s = body.get(*pos..end).ok_or(WireError::Short)?;
    *pos = end;
    Ok(u32::from_ne_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_str(body: &[u8], pos: &mut usize) -> Result<Option<String>, WireError> {
    let len = word(body, pos)? as usize;
    if len == 0 {
        return Ok(None);
    }
    let end = *pos + len;
    let s = body.get(*pos..end).ok_or(WireError::Short)?;
    if s[len - 1] != 0 {
        return Err(WireError::BadMessage("string without NUL".into()));
    }
    let text = std::str::from_utf8(&s[..len - 1]).map_err(|_| WireError::BadMessage("string is not UTF-8".into()))?;
    *pos = pad4(end);
    if *pos > body.len() {
        return Err(WireError::Short);
    }
    Ok(Some(text.to_string()))
}

/// Decodes a message body with its signature. `fds` is the connection's queue of received descriptors: one is
/// taken for every `fd` argument.
pub fn decode(desc: &MsgDesc, body: &[u8], fds: &mut VecDeque<OwnedFd>) -> Result<Vec<Value>, WireError> {
    let mut pos = 0;
    let mut out = Vec::with_capacity(desc.args.len());
    for a in desc.args {
        out.push(match a {
            Arg::Int => Value::Int(word(body, &mut pos)? as i32),
            Arg::Uint => Value::Uint(word(body, &mut pos)?),
            Arg::Fixed => Value::Fixed(word(body, &mut pos)? as i32),
            Arg::Str => match read_str(body, &mut pos)? {
                Some(s) => Value::Str(Some(s)),
                None => return Err(WireError::BadMessage("null string for a non-nullable argument".into())),
            },
            Arg::StrNull => Value::Str(read_str(body, &mut pos)?),
            Arg::Array => {
                let len = word(body, &mut pos)? as usize;
                let end = pos + len;
                let s = body.get(pos..end).ok_or(WireError::Short)?;
                let v = s.to_vec();
                pos = pad4(end);
                if pos > body.len() {
                    return Err(WireError::Short);
                }
                Value::Array(v)
            }
            Arg::Fd => Value::Fd(fds.pop_front().ok_or_else(|| WireError::BadMessage("fd argument without a descriptor".into()))?),
            Arg::Object(_) | Arg::ObjectNull(_) => Value::Object(word(body, &mut pos)?),
            Arg::NewId(Some(_)) => Value::NewId(word(body, &mut pos)?),
            Arg::NewId(None) => {
                let interface = read_str(body, &mut pos)?.ok_or_else(|| WireError::BadMessage("bind without interface".into()))?;
                let version = word(body, &mut pos)?;
                let id = word(body, &mut pos)?;
                Value::NewIdDyn { interface, version, id }
            }
        });
    }
    if pos != body.len() {
        return Err(WireError::BadMessage(format!("{} trailing bytes", body.len() - pos)));
    }
    Ok(out)
}

/// A message cut out of the stream, not decoded yet.
#[derive(Debug)]
pub struct Raw {
    pub object: u32,
    pub opcode: u16,
    pub body: Vec<u8>,
}

/// A nonblocking Unix stream with the Wayland framing and fd passing.
pub struct Transport {
    sock: UnixStream,
    out: Vec<u8>,
    /// (offset in `out`, fds that ride the sendmsg starting at that offset)
    out_fds: VecDeque<(usize, Vec<OwnedFd>)>,
    inbuf: Vec<u8>,
    pub in_fds: VecDeque<OwnedFd>,
    eof: bool,
}

impl Transport {
    pub fn new(sock: UnixStream) -> io::Result<Transport> {
        sock.set_nonblocking(true)?;
        Ok(Transport { sock, out: vec![], out_fds: VecDeque::new(), inbuf: vec![], in_fds: VecDeque::new(), eof: false })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    pub fn queue(&mut self, m: Encoded) {
        if !m.fds.is_empty() {
            self.out_fds.push_back((self.out.len(), m.fds));
        }
        self.out.extend_from_slice(&m.bytes);
    }

    /// Bytes waiting to be written (poll for `POLLOUT` while true).
    pub fn pending_out(&self) -> usize {
        self.out.len()
    }

    pub fn is_eof(&self) -> bool {
        self.eof
    }

    /// Writes what the socket takes. `Ok(true)` = everything went out.
    pub fn flush(&mut self) -> io::Result<bool> {
        while !self.out.is_empty() {
            let (end, with_fds) = match self.out_fds.front() {
                Some((0, _)) => (self.out_fds.get(1).map(|g| g.0).unwrap_or(self.out.len()), true),
                Some((off, _)) => (*off, false),
                None => (self.out.len(), false),
            };
            let n = {
                let fds: &[OwnedFd] = if with_fds { &self.out_fds[0].1 } else { &[] };
                match send_with_fds(self.sock.as_raw_fd(), &self.out[..end], fds) {
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            if with_fds && n > 0 {
                self.out_fds.pop_front();
            }
            self.out.drain(..n);
            for g in self.out_fds.iter_mut() {
                g.0 -= n;
            }
        }
        Ok(true)
    }

    /// Reads everything available (until `EAGAIN`). Returns the byte count; `eof` is set when the peer closed.
    pub fn fill(&mut self) -> io::Result<usize> {
        let mut total = 0;
        let mut buf = vec![0u8; 1 << 16];
        loop {
            match recv_with_fds(self.sock.as_raw_fd(), &mut buf, &mut self.in_fds) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => {
                    self.inbuf.extend_from_slice(&buf[..n]);
                    total += n;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(total)
    }

    /// The next complete message, if any.
    pub fn next_raw(&mut self) -> Result<Option<Raw>, WireError> {
        if self.inbuf.len() < HEADER {
            return Ok(None);
        }
        let object = u32::from_ne_bytes(self.inbuf[0..4].try_into().unwrap());
        let w = u32::from_ne_bytes(self.inbuf[4..8].try_into().unwrap());
        let size = (w >> 16) as usize;
        let opcode = (w & 0xffff) as u16;
        if size < HEADER || size % 4 != 0 || size > MAX_RECV {
            return Err(WireError::BadMessage(format!("message size {size}")));
        }
        if self.inbuf.len() < size {
            return Ok(None);
        }
        let body = self.inbuf[HEADER..size].to_vec();
        self.inbuf.drain(..size);
        Ok(Some(Raw { object, opcode, body }))
    }
}

fn cmsg_space(n: usize) -> usize {
    // SAFETY: CMSG_SPACE is pure arithmetic.
    unsafe { libc::CMSG_SPACE((n * mem::size_of::<RawFd>()) as u32) as usize }
}

fn send_with_fds(sock: RawFd, data: &[u8], fds: &[OwnedFd]) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut libc::c_void, iov_len: data.len() };
    // SAFETY: zeroed msghdr is valid (all pointers null, lengths 0); the fields we need are set below.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let mut ctl = vec![0u64; cmsg_space(fds.len().max(1)).div_ceil(8)];
    if !fds.is_empty() {
        msg.msg_control = ctl.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space(fds.len()) as _;
        // SAFETY: msg_control points at a zeroed, 8-aligned buffer of CMSG_SPACE(n fds) bytes, so the first header
        // and its data area are inside it; we write exactly n RawFds.
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN((fds.len() * mem::size_of::<RawFd>()) as u32) as _;
            let p = libc::CMSG_DATA(c) as *mut RawFd;
            for (i, fd) in fds.iter().enumerate() {
                p.add(i).write_unaligned(fd.as_raw_fd());
            }
        }
    }
    // SAFETY: msg describes buffers that outlive the call.
    let n = unsafe { libc::sendmsg(sock, &msg, libc::MSG_NOSIGNAL) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn recv_with_fds(sock: RawFd, buf: &mut [u8], fds: &mut VecDeque<OwnedFd>) -> io::Result<usize> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    // SAFETY: as in send_with_fds.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let mut ctl = vec![0u64; cmsg_space(64).div_ceil(8)];
    msg.msg_control = ctl.as_mut_ptr().cast();
    msg.msg_controllen = (ctl.len() * 8) as _;
    // SAFETY: valid msghdr over live buffers.
    let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel filled msg_control/msg_controllen; we walk the headers it wrote, and each SCM_RIGHTS payload
    // is an array of fds the kernel installed in our table, which we now own.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let len = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let p = libc::CMSG_DATA(c) as *const RawFd;
                for i in 0..len / mem::size_of::<RawFd>() {
                    fds.push_back(OwnedFd::from_raw_fd(p.add(i).read_unaligned()));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ancillary data truncated"));
    }
    Ok(n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::*;

    fn bytes(object: u32, opcode: u16, args: Vec<Value>) -> Vec<u8> {
        encode(object, opcode, args).unwrap().bytes
    }

    #[test]
    fn header_and_ints_golden() {
        // wl_display.sync(new_id 3): object 1, opcode 0, size 12 (wayland.xml; "Wire Format")
        let b = bytes(1, wl_display::req::SYNC, vec![Value::NewId(3)]);
        let mut want = vec![];
        want.extend_from_slice(&1u32.to_ne_bytes());
        want.extend_from_slice(&((12u32 << 16) | 0).to_ne_bytes());
        want.extend_from_slice(&3u32.to_ne_bytes());
        assert_eq!(b, want);
    }

    #[test]
    fn strings_are_nul_terminated_and_padded() {
        // "abc" -> len 4 (with NUL) + "abc\0" exactly; "abcd" -> len 5 + "abcd\0" + 3 pad
        let b = bytes(7, 0, vec![Value::str("abc")]);
        assert_eq!(b.len(), 8 + 4 + 4);
        assert_eq!(&b[8..12], &4u32.to_ne_bytes());
        assert_eq!(&b[12..16], b"abc\0");
        let b = bytes(7, 0, vec![Value::str("abcd")]);
        assert_eq!(b.len(), 8 + 4 + 8);
        assert_eq!(&b[8..12], &5u32.to_ne_bytes());
        assert_eq!(&b[12..20], b"abcd\0\0\0\0");
        // a null string is just a zero length
        let b = bytes(7, 0, vec![Value::Str(None)]);
        assert_eq!(&b[8..], &0u32.to_ne_bytes());
        assert_eq!(((u32::from_ne_bytes(b[4..8].try_into().unwrap())) >> 16) as usize, b.len());
    }

    #[test]
    fn registry_bind_is_string_version_id() {
        let b = bytes(2, wl_registry::req::BIND, vec![Value::Uint(4), Value::NewIdDyn { interface: "wl_shm".into(), version: 1, id: 5 }]);
        // header, name, len=7, "wl_shm\0"+pad, version, id
        assert_eq!(b.len(), 8 + 4 + 4 + 8 + 4 + 4);
        let mut fds = VecDeque::new();
        let v = decode(&wl_registry::REQUESTS[0], &b[8..], &mut fds).unwrap();
        assert_eq!(v[0].as_u32(), Some(4));
        match &v[1] {
            Value::NewIdDyn { interface, version, id } => assert_eq!((interface.as_str(), *version, *id), ("wl_shm", 1, 5)),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn fixed_point_is_24_8() {
        assert_eq!(to_fixed(1.0), 256);
        assert_eq!(to_fixed(-0.5), -128);
        assert_eq!(to_fixed(100.25), 25664);
        assert_eq!(from_fixed(25664), 100.25);
        // wl_fixed rounds to the nearest 1/256
        assert_eq!(to_fixed(1.0 / 512.0 + 1.0), 257);
    }

    #[test]
    fn decode_rejects_hostile_input() {
        let mut fds = VecDeque::new();
        // string longer than the body
        let mut body = 100u32.to_ne_bytes().to_vec();
        body.extend_from_slice(b"abc\0");
        assert!(decode(&wl_registry::EVENTS[0], &body, &mut fds).is_err());
        // string without its NUL
        let mut body = 0u32.to_ne_bytes().to_vec();
        body.extend_from_slice(&4u32.to_ne_bytes());
        body.extend_from_slice(b"abcd");
        body.extend_from_slice(&1u32.to_ne_bytes());
        assert!(decode(&wl_registry::EVENTS[0], &body, &mut fds).is_err());
        // trailing garbage
        let mut ok = bytes(1, wl_callback::ev::DONE, vec![Value::Uint(5)]);
        ok.extend_from_slice(&[0; 4]);
        assert!(decode(&wl_callback::EVENTS[0], &ok[8..], &mut fds).is_err());
        // an fd argument without a descriptor
        assert!(decode(&wl_shm::REQUESTS[0], &[0; 8], &mut fds).is_err());
    }

    #[test]
    fn oversized_messages_are_refused() {
        let e = encode(1, 0, vec![Value::Array(vec![0; MAX_SEND])]);
        assert!(matches!(e, Err(WireError::TooLong(_))));
    }

    #[test]
    fn fds_cross_a_socketpair_with_their_message() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut ta = Transport::new(a).unwrap();
        let mut tb = Transport::new(b).unwrap();
        // two messages: the second carries an fd; a third has none
        let (r, w) = {
            let mut p = [0i32; 2];
            // SAFETY: pipe(2) fills two fresh descriptors.
            unsafe {
                libc::pipe(p.as_mut_ptr());
                (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1]))
            }
        };
        ta.queue(encode(1, 0, vec![Value::Uint(1)]).unwrap());
        ta.queue(encode(2, 0, vec![Value::Fd(w), Value::Int(9)]).unwrap());
        ta.queue(encode(3, 0, vec![Value::Uint(3)]).unwrap());
        assert!(ta.flush().unwrap());
        tb.fill().unwrap();
        let m1 = tb.next_raw().unwrap().unwrap();
        let m2 = tb.next_raw().unwrap().unwrap();
        let m3 = tb.next_raw().unwrap().unwrap();
        assert_eq!((m1.object, m2.object, m3.object), (1, 2, 3));
        assert_eq!(tb.in_fds.len(), 1);
        let desc = MsgDesc { name: "t", args: &[Arg::Fd, Arg::Int], destructor: false, since: 1 };
        let v = decode(&desc, &m2.body, &mut tb.in_fds).unwrap();
        let Value::Fd(got) = &v[0] else { panic!() };
        // the received fd is the write end of our pipe: a byte written to it reaches `r`
        // SAFETY: one byte to a pipe fd, then one byte read back.
        unsafe {
            assert_eq!(libc::write(got.as_raw_fd(), b"z".as_ptr().cast(), 1), 1);
            let mut c = 0u8;
            assert_eq!(libc::read(r.as_raw_fd(), (&mut c as *mut u8).cast(), 1), 1);
            assert_eq!(c, b'z');
        }
    }

    #[test]
    fn partial_writes_keep_fds_with_their_message() {
        // fill the socket buffer so flush returns false, then drain the peer and flush again
        let (a, b) = UnixStream::pair().unwrap();
        let mut ta = Transport::new(a).unwrap();
        let mut tb = Transport::new(b).unwrap();
        let mut n = 0;
        while ta.pending_out() < 1 << 22 {
            ta.queue(encode(1, 0, vec![Value::Array(vec![7; 4000])]).unwrap());
            n += 1;
        }
        let fd = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
        ta.queue(encode(9, 0, vec![Value::Fd(fd)]).unwrap());
        let mut got = 0;
        let mut fd_seen = false;
        for _ in 0..10_000 {
            let done = ta.flush().unwrap();
            tb.fill().unwrap();
            while let Some(m) = tb.next_raw().unwrap() {
                if m.object == 9 {
                    assert_eq!(tb.in_fds.len(), 1, "the fd arrives with its message");
                    fd_seen = true;
                } else {
                    got += 1;
                }
            }
            if done && fd_seen {
                break;
            }
        }
        assert_eq!(got, n);
        assert!(fd_seen);
    }
}
