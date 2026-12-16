//! The input transport: how the compositor's touch / key events reach rbserver's input dispatcher.
//!
//! Today `rbserver` has a binder service (`com.rubisco.InputShell`: `injectTouch` / `injectKey` / `injectText`) that
//! the shell side is supposed to call; a compositor in Zig cannot speak binder. This is its replacement: one **unix
//! stream socket** (default `$XDG_RUNTIME_DIR/rubisco/android-input.sock`, mode 0600, same-uid peers only) carrying
//! length-prefixed frames of `rbinput`'s ingress structs (`NotifyMotionArgs` / `NotifyKeyArgs`, i.e. what
//! `InputReader` hands the dispatcher), so the compositor's side is a small writer and the server side hands decoded
//! events straight to an [`InputSink`] (in `rbserver`: `InputGlue`, see the diffs in the docs). The wire format is
//! specified in `docs/core/rbshell.md` ("Input transport"); [`InputClient`] is the reference sender (tests, `rbam`).
//!
//! ```text
//! frame   = u32 len (LE, bytes after this field, 1..=65536) | u8 type | payload
//! HELLO 1 = u32 version (1) | u8 name_len | name            client -> server first; the server answers HELLO_OK
//! HELLO_OK 2 = u32 version
//! MOTION 3 = i64 event_time_ns | i32 device_id | u32 source | i32 display_id | u32 policy_flags | i32 action
//!            | i32 action_button | i32 flags | i32 meta_state | i32 button_state | u8 classification
//!            | f32 x_precision | f32 y_precision | f32 x_cursor | f32 y_cursor | i64 down_time_ns
//!            | u8 n_pointers | n x ( i32 id | i32 tool_type | u8 n_axes | n_axes x ( u8 axis | f32 value ) )
//! KEY 4    = i64 event_time_ns | i32 device_id | u32 source | i32 display_id | u32 policy_flags | i32 action
//!            | i32 flags | i32 key_code | i32 scan_code | i32 meta_state | i64 down_time_ns
//! ROTATION 5 = i32 degrees (0 / 90 / 180 / 270: which way the phone is held; Android's cutout and insets follow)
//! DISPLAY 6  = i32 display_id | i32 width | i32 height | i32 rotation
//! PING 7 / PONG 8 = u32 token
//! ```

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rbinput::consts::MAX_POINTERS;
use rbinput::event::{NotifyKeyArgs, NotifyMotionArgs, PointerCoords, PointerProperties};

pub const PROTOCOL_VERSION: u32 = 1;
const MAX_FRAME: usize = 65536;

const T_HELLO: u8 = 1;
const T_HELLO_OK: u8 = 2;
const T_MOTION: u8 = 3;
const T_KEY: u8 = 4;
const T_ROTATION: u8 = 5;
const T_DISPLAY: u8 = 6;
const T_PING: u8 = 7;
const T_PONG: u8 = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Hello { version: u32, name: String },
    HelloOk { version: u32 },
    Motion(NotifyMotionArgs),
    Key(NotifyKeyArgs),
    Rotation(i32),
    Display { display_id: i32, width: i32, height: i32, rotation: i32 },
    Ping(u32),
    Pong(u32),
}

/// What happens to a decoded event. `rbserver`'s `InputGlue` implements it.
pub trait InputSink: Send + Sync {
    fn motion(&self, a: NotifyMotionArgs);
    fn key(&self, a: NotifyKeyArgs);
    /// The phone was turned (`rbandroid rotation DEGREES` of the old shell).
    fn rotation(&self, _degrees: i32) {}
    fn display(&self, _display_id: i32, _width: i32, _height: i32, _rotation: i32) {}
    fn client_connected(&self, _name: &str) {}
    fn client_gone(&self) {}
}

// ---- encoding ---------------------------------------------------------------------------------------

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }
}

struct R<'a>(&'a [u8]);
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("frame too short".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn done(&self) -> Result<(), String> {
        if self.0.is_empty() { Ok(()) } else { Err("trailing bytes in frame".into()) }
    }
}

impl Frame {
    /// The bytes on the wire, length prefix included.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(vec![0, 0, 0, 0]);
        match self {
            Frame::Hello { version, name } => {
                w.u8(T_HELLO);
                w.u32(*version);
                let n = &name.as_bytes()[..name.len().min(64)];
                w.u8(n.len() as u8);
                w.0.extend_from_slice(n);
            }
            Frame::HelloOk { version } => {
                w.u8(T_HELLO_OK);
                w.u32(*version);
            }
            Frame::Motion(m) => {
                w.u8(T_MOTION);
                w.i64(m.event_time);
                w.i32(m.device_id);
                w.u32(m.source);
                w.i32(m.display_id);
                w.u32(m.policy_flags);
                w.i32(m.action);
                w.i32(m.action_button);
                w.i32(m.flags);
                w.i32(m.meta_state);
                w.i32(m.button_state);
                w.u8(m.classification);
                w.f32(m.x_precision);
                w.f32(m.y_precision);
                w.f32(m.x_cursor_position);
                w.f32(m.y_cursor_position);
                w.i64(m.down_time);
                w.u8(m.pointers.len() as u8);
                for (p, c) in m.pointers.iter().zip(&m.coords) {
                    w.i32(p.id);
                    w.i32(p.tool_type);
                    let axes: Vec<i32> = (0..64).filter(|a| c.has_axis(*a)).collect();
                    w.u8(axes.len() as u8);
                    for a in axes {
                        w.u8(a as u8);
                        w.f32(c.get_axis_value(a));
                    }
                }
            }
            Frame::Key(k) => {
                w.u8(T_KEY);
                w.i64(k.event_time);
                w.i32(k.device_id);
                w.u32(k.source);
                w.i32(k.display_id);
                w.u32(k.policy_flags);
                w.i32(k.action);
                w.i32(k.flags);
                w.i32(k.key_code);
                w.i32(k.scan_code);
                w.i32(k.meta_state);
                w.i64(k.down_time);
            }
            Frame::Rotation(d) => {
                w.u8(T_ROTATION);
                w.i32(*d);
            }
            Frame::Display { display_id, width, height, rotation } => {
                w.u8(T_DISPLAY);
                w.i32(*display_id);
                w.i32(*width);
                w.i32(*height);
                w.i32(*rotation);
            }
            Frame::Ping(t) => {
                w.u8(T_PING);
                w.u32(*t);
            }
            Frame::Pong(t) => {
                w.u8(T_PONG);
                w.u32(*t);
            }
        }
        let len = (w.0.len() - 4) as u32;
        w.0[..4].copy_from_slice(&len.to_le_bytes());
        w.0
    }

    /// Decodes the body of a frame (type byte first). Validates what the dispatcher would choke on.
    pub fn decode(body: &[u8]) -> Result<Frame, String> {
        let mut r = R(body);
        let t = r.u8()?;
        let f = match t {
            T_HELLO => {
                let version = r.u32()?;
                let n = r.u8()? as usize;
                let name = String::from_utf8_lossy(r.take(n)?).into_owned();
                Frame::Hello { version, name }
            }
            T_HELLO_OK => Frame::HelloOk { version: r.u32()? },
            T_MOTION => {
                let event_time = r.i64()?;
                let device_id = r.i32()?;
                let source = r.u32()?;
                let display_id = r.i32()?;
                let policy_flags = r.u32()?;
                let action = r.i32()?;
                let action_button = r.i32()?;
                let flags = r.i32()?;
                let meta_state = r.i32()?;
                let button_state = r.i32()?;
                let classification = r.u8()?;
                let (x_precision, y_precision, x_cursor_position, y_cursor_position) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?);
                let down_time = r.i64()?;
                let n = r.u8()? as usize;
                if n == 0 || n > MAX_POINTERS {
                    return Err(format!("{n} pointers"));
                }
                let mut pointers = Vec::with_capacity(n);
                let mut coords = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.i32()?;
                    let tool_type = r.i32()?;
                    if !(0..=rbinput::consts::MAX_POINTER_ID).contains(&id) {
                        return Err(format!("pointer id {id}"));
                    }
                    pointers.push(PointerProperties { id, tool_type });
                    let na = r.u8()? as usize;
                    let mut c = PointerCoords::new();
                    for _ in 0..na {
                        let axis = r.u8()? as i32;
                        let v = r.f32()?;
                        if !v.is_finite() {
                            return Err("non-finite axis value".into());
                        }
                        c.set_axis_value(axis, v).map_err(|e| format!("axis {axis}: {e:?}"))?;
                    }
                    coords.push(c);
                }
                Frame::Motion(NotifyMotionArgs {
                    id: 0,
                    event_time,
                    device_id,
                    source,
                    display_id,
                    policy_flags,
                    action,
                    action_button,
                    flags,
                    meta_state,
                    button_state,
                    classification,
                    pointers,
                    coords,
                    x_precision,
                    y_precision,
                    x_cursor_position,
                    y_cursor_position,
                    down_time,
                })
            }
            T_KEY => Frame::Key(NotifyKeyArgs {
                id: 0,
                event_time: r.i64()?,
                device_id: r.i32()?,
                source: r.u32()?,
                display_id: r.i32()?,
                policy_flags: r.u32()?,
                action: r.i32()?,
                flags: r.i32()?,
                key_code: r.i32()?,
                scan_code: r.i32()?,
                meta_state: r.i32()?,
                down_time: r.i64()?,
            }),
            T_ROTATION => {
                let d = r.i32()?;
                if ![0, 90, 180, 270].contains(&d) {
                    return Err(format!("rotation {d}"));
                }
                Frame::Rotation(d)
            }
            T_DISPLAY => Frame::Display { display_id: r.i32()?, width: r.i32()?, height: r.i32()?, rotation: r.i32()? },
            T_PING => Frame::Ping(r.u32()?),
            T_PONG => Frame::Pong(r.u32()?),
            other => return Err(format!("unknown frame type {other}")),
        };
        r.done()?;
        Ok(f)
    }
}

/// Reads one frame (blocking). `Ok(None)` at a clean end of stream.
pub fn read_frame(s: &mut impl Read) -> std::io::Result<Option<Frame>> {
    let mut len = [0u8; 4];
    match s.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(std::io::Error::new(ErrorKind::InvalidData, format!("frame length {n}")));
    }
    let mut body = vec![0u8; n];
    s.read_exact(&mut body)?;
    Frame::decode(&body).map(Some).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
}

// ---- the server ----------------------------------------------------------------------------------------

struct Shared {
    stop: AtomicBool,
    /// (connection id, a clone of the stream) so `stop` can hang up on everybody
    clients: Mutex<Vec<(usize, UnixStream)>>,
    next_conn: AtomicUsize,
    events: AtomicUsize,
}

pub struct InputServer {
    path: PathBuf,
    shared: Arc<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for the call; SO_PEERCRED fills a `ucred`.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0).then_some(cred.uid)
}

impl InputServer {
    /// Listens on `path` (replacing a stale socket file; refusing to replace a live one) and serves every client in a
    /// thread of its own. Peers must have our uid (or `allowed_uid`, also root).
    pub fn start(path: &Path, sink: Arc<dyn InputSink>, allowed_uid: Option<u32>) -> std::io::Result<InputServer> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if path.exists() {
            if UnixStream::connect(path).is_ok() {
                return Err(std::io::Error::new(ErrorKind::AddrInUse, format!("{} is served by another process", path.display())));
            }
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        // SAFETY: getuid has no preconditions.
        let me = unsafe { libc::getuid() };
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), clients: Mutex::new(vec![]), next_conn: AtomicUsize::new(0), events: AtomicUsize::new(0) });
        {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("rbshell-input-accept".into())
                .spawn(move || {
                    while !shared.stop.load(Ordering::SeqCst) {
                        // sleep in poll(2) (250 ms at most, to notice `stop`), not in a busy loop
                        let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                        // SAFETY: one valid pollfd for the duration of the call.
                        unsafe { libc::poll(&mut pfd, 1, 250) };
                        match listener.accept() {
                            Ok((s, _)) => {
                                let uid = peer_uid(&s);
                                if uid != Some(me) && uid != Some(0) && uid != allowed_uid {
                                    eprintln!("rbshell: input: refused a peer with uid {uid:?}");
                                    continue;
                                }
                                s.set_nonblocking(false).ok();
                                let conn = shared.next_conn.fetch_add(1, Ordering::SeqCst);
                                if let Ok(c) = s.try_clone() {
                                    lock(&shared.clients).push((conn, c));
                                }
                                let (shared, sink) = (shared.clone(), sink.clone());
                                std::thread::Builder::new().name("rbshell-input".into()).spawn(move || serve_client(conn, s, shared, sink)).ok();
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                            Err(_) => std::thread::sleep(Duration::from_millis(100)),
                        }
                    }
                })?;
        }
        Ok(InputServer { path: path.to_path_buf(), shared })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Events delivered to the sink so far.
    pub fn events(&self) -> usize {
        self.shared.events.load(Ordering::SeqCst)
    }

    pub fn clients(&self) -> usize {
        lock(&self.shared.clients).len()
    }

    pub fn stop(&self) {
        if !self.shared.stop.swap(true, Ordering::SeqCst) {
            for (_, c) in lock(&self.shared.clients).drain(..) {
                let _ = c.shutdown(std::net::Shutdown::Both);
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for InputServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_client(conn: usize, mut s: UnixStream, shared: Arc<Shared>, sink: Arc<dyn InputSink>) {
    let mut greeted = false;
    loop {
        match read_frame(&mut s) {
            Ok(Some(f)) => {
                if !greeted {
                    match f {
                        Frame::Hello { version, name } if version == PROTOCOL_VERSION => {
                            if s.write_all(&Frame::HelloOk { version: PROTOCOL_VERSION }.encode()).is_err() {
                                break;
                            }
                            greeted = true;
                            sink.client_connected(&name);
                            continue;
                        }
                        _ => break, // the first frame must be a HELLO of a version we speak
                    }
                }
                match f {
                    Frame::Motion(m) => {
                        shared.events.fetch_add(1, Ordering::SeqCst);
                        sink.motion(m);
                    }
                    Frame::Key(k) => {
                        shared.events.fetch_add(1, Ordering::SeqCst);
                        sink.key(k);
                    }
                    Frame::Rotation(d) => sink.rotation(d),
                    Frame::Display { display_id, width, height, rotation } => sink.display(display_id, width, height, rotation),
                    Frame::Ping(t) => {
                        if s.write_all(&Frame::Pong(t).encode()).is_err() {
                            break;
                        }
                    }
                    Frame::Hello { .. } | Frame::HelloOk { .. } | Frame::Pong(_) => break,
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    // hang up for real: the stream clone kept for `stop` would otherwise hold the connection open
    let _ = s.shutdown(std::net::Shutdown::Both);
    lock(&shared.clients).retain(|(c, _)| *c != conn);
    if greeted {
        sink.client_gone();
    }
}

// ---- the reference sender --------------------------------------------------------------------------------

pub struct InputClient {
    s: UnixStream,
}

impl InputClient {
    pub fn connect(path: &Path, name: &str) -> std::io::Result<InputClient> {
        let mut s = UnixStream::connect(path)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.write_all(&Frame::Hello { version: PROTOCOL_VERSION, name: name.into() }.encode())?;
        match read_frame(&mut s)? {
            Some(Frame::HelloOk { version }) if version == PROTOCOL_VERSION => Ok(InputClient { s }),
            other => Err(std::io::Error::new(ErrorKind::InvalidData, format!("bad HELLO answer: {other:?}"))),
        }
    }
    pub fn send(&mut self, f: &Frame) -> std::io::Result<()> {
        self.s.write_all(&f.encode())
    }
    pub fn motion(&mut self, m: &NotifyMotionArgs) -> std::io::Result<()> {
        self.send(&Frame::Motion(m.clone()))
    }
    pub fn key(&mut self, k: &NotifyKeyArgs) -> std::io::Result<()> {
        self.send(&Frame::Key(k.clone()))
    }
    pub fn rotation(&mut self, degrees: i32) -> std::io::Result<()> {
        self.send(&Frame::Rotation(degrees))
    }
    /// Round trip: everything sent before has been read by the server when this returns.
    pub fn ping(&mut self) -> std::io::Result<()> {
        self.send(&Frame::Ping(7))?;
        match read_frame(&mut self.s)? {
            Some(Frame::Pong(7)) => Ok(()),
            other => Err(std::io::Error::new(ErrorKind::InvalidData, format!("bad PONG: {other:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbinput::consts::*;

    fn sample_motion() -> NotifyMotionArgs {
        let mut m = NotifyMotionArgs::touch(123_456_789, 4, 0, AMOTION_EVENT_ACTION_POINTER_DOWN | (1 << 8), 100, &[(0, 10.5, 20.25), (1, 300.0, 400.0)]);
        m.meta_state = 2;
        m.button_state = 1;
        m
    }

    #[test]
    fn frames_round_trip() {
        let k = NotifyKeyArgs::key(5, 2, AKEY_EVENT_ACTION_DOWN, 66, 1);
        let frames = vec![
            Frame::Hello { version: 1, name: "rbcomposite".into() },
            Frame::HelloOk { version: 1 },
            Frame::Motion(sample_motion()),
            Frame::Key(k),
            Frame::Rotation(270),
            Frame::Display { display_id: 0, width: 1080, height: 2340, rotation: 90 },
            Frame::Ping(9),
            Frame::Pong(9),
        ];
        for f in frames {
            let b = f.encode();
            assert_eq!(u32::from_le_bytes(b[..4].try_into().unwrap()) as usize, b.len() - 4);
            let d = Frame::decode(&b[4..]).unwrap();
            // NaN != NaN: the cursor position of a touch is NaN, compare the rest field by field
            match (&f, &d) {
                (Frame::Motion(a), Frame::Motion(b)) => {
                    assert!(a.x_cursor_position.is_nan() && b.x_cursor_position.is_nan());
                    let (mut a, mut b) = (a.clone(), b.clone());
                    (a.x_cursor_position, a.y_cursor_position, b.x_cursor_position, b.y_cursor_position) = (0.0, 0.0, 0.0, 0.0);
                    assert_eq!(a, b);
                }
                _ => assert_eq!(f, d),
            }
        }
    }

    // A golden frame, byte by byte (the spec in the module docs).
    #[test]
    fn key_frame_golden() {
        let k = NotifyKeyArgs { id: 0, event_time: 1, device_id: 2, source: 0x101, display_id: 0, policy_flags: 0x4000_0000, action: 1, flags: 0, key_code: 66, scan_code: 28, meta_state: 0, down_time: 1 };
        let b = Frame::Key(k).encode();
        let mut want = vec![];
        let mut body = vec![4u8];
        body.extend_from_slice(&1i64.to_le_bytes());
        body.extend_from_slice(&2i32.to_le_bytes());
        body.extend_from_slice(&0x101u32.to_le_bytes());
        body.extend_from_slice(&0i32.to_le_bytes());
        body.extend_from_slice(&0x4000_0000u32.to_le_bytes());
        body.extend_from_slice(&1i32.to_le_bytes());
        body.extend_from_slice(&0i32.to_le_bytes());
        body.extend_from_slice(&66i32.to_le_bytes());
        body.extend_from_slice(&28i32.to_le_bytes());
        body.extend_from_slice(&0i32.to_le_bytes());
        body.extend_from_slice(&1i64.to_le_bytes());
        want.extend_from_slice(&(body.len() as u32).to_le_bytes());
        want.extend_from_slice(&body);
        assert_eq!(b, want);
    }

    #[test]
    fn hostile_frames_are_refused() {
        // too many pointers
        let mut m = sample_motion();
        m.pointers = (0..17).map(PointerProperties::finger).collect();
        m.coords = (0..17).map(|_| PointerCoords::xy(1.0, 1.0)).collect();
        assert!(Frame::decode(&Frame::Motion(m).encode()[4..]).is_err());
        // no pointers
        let mut m = sample_motion();
        m.pointers.clear();
        m.coords.clear();
        assert!(Frame::decode(&Frame::Motion(m).encode()[4..]).is_err());
        // NaN coordinate
        let mut m = sample_motion();
        m.coords[0].values[0] = f32::NAN;
        assert!(Frame::decode(&Frame::Motion(m).encode()[4..]).is_err());
        // bad rotation, unknown type, trailing bytes, truncation
        assert!(Frame::decode(&Frame::Rotation(45).encode()[4..]).is_err());
        assert!(Frame::decode(&[99]).is_err());
        let mut k = Frame::Key(NotifyKeyArgs::key(1, 1, 0, 1, 0)).encode();
        k.push(0);
        assert!(Frame::decode(&k[4..]).is_err());
        assert!(Frame::decode(&k[4..10]).is_err());
        // random bytes never panic
        let mut x = 0x1234_5678_9abc_def1u64;
        for _ in 0..5000 {
            let mut b = vec![0u8; 1 + (x % 200) as usize];
            for v in &mut b {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *v = x as u8;
            }
            b[0] = [T_MOTION, T_KEY, T_HELLO, T_DISPLAY, T_ROTATION][(x % 5) as usize];
            let _ = Frame::decode(&b);
        }
    }
}
