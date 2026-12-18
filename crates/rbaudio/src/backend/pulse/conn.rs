//! A blocking client connection to a PulseAudio native-protocol server (unix socket): authentication, requests and
//! replies, and the asynchronous notifications of the streams (`REQUEST`, `UNDERFLOW`, `*_KILLED`, record data).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::proto::*;

/// What the server told us about one of our streams.
#[derive(Debug, Default)]
pub struct ChanState {
    pub playback: bool,
    /// Bytes the server asked for and we did not write yet (`REQUEST` adds, writing subtracts).
    pub requested: i64,
    pub killed: bool,
    pub suspended: bool,
    pub underruns: u32,
    pub overflows: u32,
    pub started: bool,
    /// Record streams: captured audio not read yet.
    pub record: VecDeque<u8>,
}

pub struct PaConnection {
    sock: UnixStream,
    rbuf: Vec<u8>,
    pub version: u32,
    next_tag: u32,
    replies: HashMap<u32, (u32, Vec<u8>)>,
    ignore_tags: HashSet<u32>,
    pub chans: HashMap<u32, ChanState>,
    pub client_index: Option<u32>,
    /// `SUBSCRIBE_EVENT`s received: (event = facility | type, index)
    pub events: VecDeque<(u32, u32)>,
}

/// The cookie file search of `pa_client_conf_load_cookie`: `$PULSE_COOKIE`, `$XDG_CONFIG_HOME/pulse/cookie`,
/// `~/.config/pulse/cookie`, `~/.pulse-cookie`. A missing cookie is all zeros.
pub fn load_cookie(explicit: Option<&Path>) -> [u8; COOKIE_LENGTH] {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Some(p) = explicit {
        candidates.push(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os("PULSE_COOKIE") {
        candidates.push(p.into());
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        candidates.push(PathBuf::from(x).join("pulse/cookie"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(&h).join(".config/pulse/cookie"));
        candidates.push(PathBuf::from(&h).join(".pulse-cookie"));
    }
    let mut cookie = [0u8; COOKIE_LENGTH];
    for c in candidates {
        if let Ok(mut f) = std::fs::File::open(&c) {
            let mut n = 0;
            while n < COOKIE_LENGTH {
                match f.read(&mut cookie[n..]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
            }
            if n > 0 {
                return cookie;
            }
        }
    }
    cookie
}

/// Where the server's native socket is: `$PULSE_SERVER` (`unix:PATH` or a path), else `$PULSE_RUNTIME_PATH/native`,
/// else `$XDG_RUNTIME_DIR/pulse/native`.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Ok(s) = std::env::var("PULSE_SERVER") {
        for part in s.split_whitespace() {
            let p = part.strip_prefix("unix:").or_else(|| part.starts_with('/').then_some(part));
            if let Some(p) = p {
                return Some(PathBuf::from(p));
            }
        }
    }
    if let Some(r) = std::env::var_os("PULSE_RUNTIME_PATH") {
        return Some(PathBuf::from(r).join("native"));
    }
    std::env::var_os("XDG_RUNTIME_DIR").map(|r| PathBuf::from(r).join("pulse/native"))
}

fn send_with_creds(sock: &UnixStream, data: &[u8]) -> io::Result<()> {
    // SCM_CREDENTIALS with our own identity, like pa_pstream_send_tagstruct_with_creds
    let cred = libc::ucred {
        // SAFETY: plain getters.
        pid: unsafe { libc::getpid() },
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
    };
    let mut cmsg_buf = [0u8; 64];
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut libc::c_void, iov_len: data.len() };
    // SAFETY: a msghdr over buffers that live for the call; CMSG_* compute the layout.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<libc::ucred>() as u32) as _;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_CREDENTIALS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as u32) as _;
        std::ptr::copy_nonoverlapping(&cred as *const libc::ucred as *const u8, libc::CMSG_DATA(cmsg), std::mem::size_of::<libc::ucred>());
        let n = libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if (n as usize) < data.len() {
            // a partial send of the first packet: send the rest plainly
            return write_all(sock, &data[n as usize..]);
        }
    }
    Ok(())
}

fn write_all(sock: &UnixStream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        // SAFETY: send on a valid fd with a valid buffer.
        let n = unsafe { libc::send(sock.as_raw_fd(), data.as_ptr() as *const libc::c_void, data.len(), libc::MSG_NOSIGNAL) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        data = &data[n as usize..];
    }
    Ok(())
}

impl PaConnection {
    /// Connects, authenticates and names the client.
    pub fn connect(path: &Path, cookie_path: Option<&Path>, client_props: &[(&str, &str)], timeout: Duration) -> Result<PaConnection, ProtoError> {
        let sock = UnixStream::connect(path)?;
        let mut c = PaConnection {
            sock,
            rbuf: Vec::new(),
            version: 0,
            next_tag: 0,
            replies: HashMap::new(),
            ignore_tags: HashSet::new(),
            chans: HashMap::new(),
            client_index: None,
            events: VecDeque::new(),
        };
        let cookie = load_cookie(cookie_path);
        let tag = c.new_tag();
        send_with_creds(&c.sock, &auth_request(tag, &cookie))?;
        let reply = c.wait_reply(tag, timeout)?;
        let mut r = TagReader::new(&reply);
        let v = r.u32()?;
        let version = v & PROTOCOL_VERSION_MASK;
        if version < 13 {
            return Err(ProtoError::Server(error::NOTSUPPORTED));
        }
        c.version = version;
        let tag = c.new_tag();
        c.send(&set_client_name_request(tag, client_props))?;
        let reply = c.wait_reply(tag, timeout)?;
        c.client_index = TagReader::new(&reply).u32().ok();
        Ok(c)
    }

    pub fn new_tag(&mut self) -> u32 {
        let t = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        t
    }

    pub fn send(&mut self, bytes: &[u8]) -> Result<(), ProtoError> {
        write_all(&self.sock, bytes).map_err(|e| {
            if e.kind() == io::ErrorKind::BrokenPipe || e.kind() == io::ErrorKind::ConnectionReset { ProtoError::Closed } else { e.into() }
        })
    }

    /// Reads what is there (waiting at most `timeout`; `None` waits forever) and processes the complete frames.
    /// Returns whether bytes were read.
    pub fn pump(&mut self, timeout: Option<Duration>) -> Result<bool, ProtoError> {
        let mut pfd = libc::pollfd { fd: self.sock.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = timeout.map(|t| t.as_millis().min(i32::MAX as u128) as i32).unwrap_or(-1);
        // SAFETY: poll on one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(e.into());
        }
        if r == 0 {
            return Ok(false);
        }
        let mut buf = [0u8; 65536];
        // SAFETY: recv into a local buffer.
        let n = unsafe { libc::recv(self.sock.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted || e.kind() == io::ErrorKind::WouldBlock {
                return Ok(false);
            }
            return Err(e.into());
        }
        if n == 0 {
            return Err(ProtoError::Closed);
        }
        self.rbuf.extend_from_slice(&buf[..n as usize]);
        self.process()?;
        Ok(true)
    }

    fn process(&mut self) -> Result<(), ProtoError> {
        while let Some(frame) = decode_frame(&mut self.rbuf)? {
            if frame.is_control() {
                self.on_control(frame.payload)?;
            } else if let Some(ch) = self.chans.get_mut(&frame.channel) {
                // memblock data of a record stream
                ch.record.extend(frame.payload);
            }
        }
        Ok(())
    }

    fn on_control(&mut self, payload: Vec<u8>) -> Result<(), ProtoError> {
        let mut r = TagReader::new(&payload);
        let command = r.u32()?;
        let tag = r.u32()?;
        match command {
            COMMAND_REPLY | COMMAND_ERROR => {
                if self.ignore_tags.remove(&tag) {
                    return Ok(());
                }
                self.replies.insert(tag, (command, r.remaining().to_vec()));
            }
            COMMAND_REQUEST => {
                let ch = r.u32()?;
                let n = r.u32()?;
                if let Some(c) = self.chans.get_mut(&ch) {
                    c.requested += n as i64;
                }
            }
            COMMAND_UNDERFLOW => {
                if let Some(c) = self.chans.get_mut(&r.u32()?) {
                    c.underruns += 1;
                }
            }
            COMMAND_OVERFLOW => {
                if let Some(c) = self.chans.get_mut(&r.u32()?) {
                    c.overflows += 1;
                }
            }
            COMMAND_STARTED => {
                if let Some(c) = self.chans.get_mut(&r.u32()?) {
                    c.started = true;
                }
            }
            COMMAND_PLAYBACK_STREAM_KILLED | COMMAND_RECORD_STREAM_KILLED => {
                if let Some(c) = self.chans.get_mut(&r.u32()?) {
                    c.killed = true;
                }
            }
            COMMAND_PLAYBACK_STREAM_SUSPENDED | COMMAND_RECORD_STREAM_SUSPENDED => {
                let ch = r.u32()?;
                let s = r.boolean()?;
                if let Some(c) = self.chans.get_mut(&ch) {
                    c.suspended = s;
                }
            }
            COMMAND_SUBSCRIBE_EVENT => {
                let ev = r.u32()?;
                let idx = r.u32()?;
                self.events.push_back((ev, idx));
            }
            // moved, buffer attribute changes, stream events...: nothing to do for us
            _ => {}
        }
        Ok(())
    }

    /// Waits for the reply to `tag`: its payload (after the command and tag), or the server's error.
    pub fn wait_reply(&mut self, tag: u32, timeout: Duration) -> Result<Vec<u8>, ProtoError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some((cmd, payload)) = self.replies.remove(&tag) {
                if cmd == COMMAND_ERROR {
                    let code = TagReader::new(&payload).u32().unwrap_or(error::INTERNAL);
                    return Err(ProtoError::Server(code));
                }
                return Ok(payload);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(ProtoError::Timeout);
            }
            self.pump(Some(deadline - now))?;
        }
    }

    /// Sends a request (already framed with `tag`) and waits for the reply.
    pub fn request(&mut self, tag: u32, bytes: &[u8], timeout: Duration) -> Result<Vec<u8>, ProtoError> {
        self.send(bytes)?;
        self.wait_reply(tag, timeout)
    }

    /// Sends a request whose reply we do not care about.
    pub fn send_no_reply(&mut self, tag: u32, bytes: &[u8]) -> Result<(), ProtoError> {
        self.ignore_tags.insert(tag);
        self.send(bytes)
    }

    /// Sends audio data on a playback stream channel.
    pub fn send_memblock(&mut self, channel: u32, data: &[u8]) -> Result<(), ProtoError> {
        self.send(&encode_memblock(channel, data))
    }
}
