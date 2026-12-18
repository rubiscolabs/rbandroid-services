//! The wire format between the `com.rubisco.files` provider (Java) and the daemon. Binary, big endian (what `DataInputStream` reads).
//!
//! ```text
//! frame      = u32 length, payload
//! string     = u16 length, UTF-8 bytes
//! request    = u8 op, fields...
//! response   = u8 status, fields...                       (status != 0: string message)
//! OPEN       = the response frame carries the descriptor in SCM_RIGHTS (on its first byte)
//! ```
//! Operations are listed in [`op`]; statuses in [`status`]. `stat` = `string name, u8 kind (0 file, 1 dir), i64 size, i64 mtime_ms,
//! string mime, u8 writable`.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use crate::fs::{FsError, Kind, Stat};

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 16 << 20;

pub mod op {
    pub const HELLO: u8 = 1;
    pub const ROOTS: u8 = 2;
    pub const STAT: u8 = 3;
    pub const LIST: u8 = 4;
    pub const OPEN: u8 = 5;
    pub const CREATE: u8 = 6;
    pub const DELETE: u8 = 7;
    pub const RENAME: u8 = 8;
    pub const COPY: u8 = 9;
    pub const MOVE: u8 = 10;
    pub const IS_CHILD: u8 = 11;
    pub const SEARCH: u8 = 12;
}

pub mod status {
    pub const OK: u8 = 0;
    pub const NOT_FOUND: u8 = 1;
    pub const DENIED: u8 = 2;
    pub const INVALID: u8 = 3;
    pub const EXISTS: u8 = 4;
    pub const IO: u8 = 5;
    pub const UNKNOWN_OP: u8 = 6;
}

pub fn status_of(e: &FsError) -> u8 {
    match e {
        FsError::NotFound => status::NOT_FOUND,
        FsError::Denied(_) => status::DENIED,
        FsError::Invalid(_) => status::INVALID,
        FsError::Exists => status::EXISTS,
        FsError::Io(_) => status::IO,
    }
}

#[derive(Default)]
pub struct W(pub Vec<u8>);

impl W {
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn str(&mut self, s: &str) -> &mut Self {
        let b = s.as_bytes();
        let n = b.len().min(u16::MAX as usize);
        self.u16(n as u16);
        self.0.extend_from_slice(&b[..n]);
        self
    }
    pub fn stat(&mut self, s: &Stat, writable: bool) -> &mut Self {
        self.str(&s.name).u8((s.kind == Kind::Dir) as u8).i64(s.size as i64).i64(s.mtime_ms).str(&s.mime).u8(writable as u8)
    }
}

pub struct Rd<'a> {
    pub b: &'a [u8],
    pub i: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, i: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn i64(&mut self) -> Option<i64> {
        self.take(8).map(|b| i64::from_be_bytes(b.try_into().unwrap()))
    }
    pub fn str(&mut self) -> Option<String> {
        let n = self.u16()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

pub fn read_frame(s: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h)?;
    let n = u32::from_be_bytes(h) as usize;
    if n > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut v = vec![0u8; n];
    s.read_exact(&mut v)?;
    Ok(v)
}

pub fn write_frame(s: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let mut v = Vec::with_capacity(payload.len() + 4);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    s.write_all(&v)
}

/// Writes a frame with `fd` attached to its first byte (`SCM_RIGHTS`).
pub fn write_frame_with_fd(s: &UnixStream, payload: &[u8], fd: RawFd) -> io::Result<()> {
    let mut v = Vec::with_capacity(payload.len() + 4);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    let mut off = 0usize;
    let mut fd_pending = true;
    while off < v.len() {
        let mut iov = libc::iovec { iov_base: v[off..].as_ptr() as *mut _, iov_len: v.len() - off };
        // SAFETY: zeroed msghdr is a valid starting point; the pointers below stay valid across the call.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cbuf = vec![0u8; space];
        if fd_pending {
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            // SAFETY: the control buffer has room for one cmsghdr + one fd.
            unsafe {
                let c = libc::CMSG_FIRSTHDR(&msg);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::copy_nonoverlapping(&fd as *const RawFd as *const u8, libc::CMSG_DATA(c), std::mem::size_of::<RawFd>());
            }
        }
        // SAFETY: sendmsg on a connected socket with a valid msghdr.
        let n = unsafe { libc::sendmsg(s.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        fd_pending = false;
        off += n as usize;
    }
    Ok(())
}

/// Reads a frame; a descriptor that rides on it is returned too (the client side of OPEN).
pub fn read_frame_with_fd(s: &UnixStream) -> io::Result<(Vec<u8>, Option<OwnedFd>)> {
    let mut got_fd: Option<OwnedFd> = None;
    let mut buf: Vec<u8> = vec![];
    let mut want: Option<usize> = None;
    while want.is_none_or(|w| buf.len() < w + 4) {
        let mut tmp = vec![0u8; want.map_or(4, |w| w + 4 - buf.len())];
        let mut iov = libc::iovec { iov_base: tmp.as_mut_ptr().cast(), iov_len: tmp.len() };
        // SAFETY: as above.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let space = unsafe { libc::CMSG_SPACE((4 * std::mem::size_of::<RawFd>()) as u32) } as usize;
        let mut cbuf = vec![0u8; space];
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        // SAFETY: recvmsg into valid buffers.
        let n = unsafe { libc::recvmsg(s.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
        }
        // SAFETY: walking the control messages the kernel filled in.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let len = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                    for k in 0..len {
                        let fd = *(libc::CMSG_DATA(c) as *const RawFd).add(k);
                        if got_fd.is_none() {
                            got_fd = Some(OwnedFd::from_raw_fd(fd));
                        } else {
                            drop(OwnedFd::from_raw_fd(fd));
                        }
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        buf.extend_from_slice(&tmp[..n as usize]);
        if want.is_none() && buf.len() >= 4 {
            let w = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if w > MAX_FRAME {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
            }
            want = Some(w);
        }
    }
    Ok((buf[4..].to_vec(), got_fd))
}

/// A synchronous client (tests, the CLI, and the reference for the Java client).
pub struct Client {
    s: UnixStream,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemoteError {
    pub status: u8,
    pub message: String,
}

impl Client {
    pub fn connect(path: &std::path::Path) -> io::Result<Client> {
        Ok(Client { s: UnixStream::connect(path)? })
    }

    pub fn call(&mut self, req: &W) -> io::Result<(Result<Vec<u8>, RemoteError>, Option<OwnedFd>)> {
        write_frame(&mut self.s, &req.0)?;
        let (p, fd) = read_frame_with_fd(&self.s)?;
        let mut r = Rd::new(&p);
        let st = r.u8().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty reply"))?;
        if st == status::OK {
            Ok((Ok(p[1..].to_vec()), fd))
        } else {
            Ok((Err(RemoteError { status: st, message: r.str().unwrap_or_default() }), fd))
        }
    }

    pub fn request(&mut self, opcode: u8, f: impl FnOnce(&mut W)) -> io::Result<Result<Vec<u8>, RemoteError>> {
        let mut w = W::default();
        w.u8(opcode);
        f(&mut w);
        Ok(self.call(&w)?.0)
    }

    pub fn open(&mut self, doc: &str, mode: &str) -> io::Result<Result<OwnedFd, RemoteError>> {
        let mut w = W::default();
        w.u8(op::OPEN).str(doc).str(mode);
        match self.call(&w)? {
            (Ok(_), Some(fd)) => Ok(Ok(fd)),
            (Ok(_), None) => Err(io::Error::new(io::ErrorKind::InvalidData, "OPEN without a descriptor")),
            (Err(e), _) => Ok(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_and_reader_agree() {
        let mut w = W::default();
        w.u8(7).u16(513).u32(70000).i64(-5).str("héllo");
        let mut r = Rd::new(&w.0);
        assert_eq!((r.u8(), r.u16(), r.u32(), r.i64(), r.str().as_deref()), (Some(7), Some(513), Some(70000), Some(-5), Some("héllo")));
        assert_eq!(r.u8(), None, "reading past the end is None, never a panic");
        assert_eq!(Rd::new(&[0, 9, b'a']).str(), None);
        assert_eq!(Rd::new(&[0, 1, 0xff]).str(), None, "not UTF-8");
    }

    #[test]
    fn frames_round_trip_with_a_descriptor() {
        let (a, b) = UnixStream::pair().unwrap();
        let f = std::fs::File::open("/dev/null").unwrap();
        write_frame_with_fd(&a, b"hello frame", f.as_raw_fd()).unwrap();
        let (p, fd) = read_frame_with_fd(&b).unwrap();
        assert_eq!(p, b"hello frame");
        assert!(fd.is_some());
        let mut a2 = a;
        write_frame(&mut a2, b"plain").unwrap();
        let (p, fd) = read_frame_with_fd(&b).unwrap();
        assert_eq!((p.as_slice(), fd.is_none()), (&b"plain"[..], true));
        // an oversized length is refused
        a2.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(read_frame_with_fd(&b).is_err());
    }
}
