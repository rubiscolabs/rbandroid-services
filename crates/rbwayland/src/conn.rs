//! A Wayland client connection: object table, id allocation, request validation, event decoding.
//!
//! Every request goes through [`Connection::request`], which checks it against the generated tables the way a
//! compositor would (object alive, interface of object arguments, `since` version, signature), so a bug of ours
//! is an `Err(Error::Usage)` in the caller and not a fatal protocol error that kills the connection.
//!
//! Object ids: clients allocate from 2 upwards (1 is `wl_display`); an id is reused only after the server's
//! `wl_display.delete_id` (an object destroyed by a destructor request, or finished by an event such as
//! `wl_callback.done`, becomes a *zombie*: its late events are decoded (to consume fds) and dropped).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::proto::{self, Arg, Interface};
use crate::wire::{self, Transport, Value, WireError};

pub const DISPLAY: u32 = 1;
/// Ids at or above this are allocated by the server.
pub const SERVER_ID_BASE: u32 = 0xff00_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub object: u32,
    pub code: u32,
    pub message: String,
}

#[derive(Debug)]
pub enum Error {
    Wire(WireError),
    Io(io::Error),
    /// `wl_display.error`: fatal, the connection is dead.
    Protocol(ProtocolError),
    /// A request that would be a protocol error (our bug); nothing was sent.
    Usage(String),
    Disconnected,
    Timeout,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Wire(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "socket: {e}"),
            Error::Protocol(p) => write!(f, "protocol error {} on object {}: {}", p.code, p.object, p.message),
            Error::Usage(s) => write!(f, "bad request: {s}"),
            Error::Disconnected => write!(f, "compositor disconnected"),
            Error::Timeout => write!(f, "timed out"),
        }
    }
}

impl std::error::Error for Error {}

impl From<WireError> for Error {
    fn from(e: WireError) -> Self {
        match e {
            WireError::Eof => Error::Disconnected,
            e => Error::Wire(e),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

#[derive(Debug)]
pub struct Event {
    pub object: u32,
    pub iface: &'static Interface,
    pub opcode: u16,
    pub args: Vec<Value>,
}

impl Event {
    pub fn name(&self) -> &'static str {
        self.iface.events[self.opcode as usize].name
    }
    pub fn is(&self, iface: &str, opcode: u16) -> bool {
        self.iface.name == iface && self.opcode == opcode
    }
    pub fn u32(&self, i: usize) -> u32 {
        self.args.get(i).and_then(Value::as_u32).unwrap_or(0)
    }
    pub fn i32(&self, i: usize) -> i32 {
        self.args.get(i).and_then(Value::as_i32).unwrap_or(0)
    }
    pub fn str(&self, i: usize) -> &str {
        self.args.get(i).and_then(Value::as_str).unwrap_or("")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Global {
    pub name: u32,
    pub interface: String,
    pub version: u32,
}

struct Obj {
    iface: &'static Interface,
    version: u32,
    zombie: bool,
}

pub struct Connection {
    t: Transport,
    objects: HashMap<u32, Obj>,
    next_id: u32,
    free_ids: Vec<u32>,
    events: VecDeque<Event>,
    error: Option<ProtocolError>,
    /// Filled by [`Connection::init_registry`] and kept current by `wl_registry.global[_remove]`.
    pub globals: Vec<Global>,
    registry: u32,
    /// Events dropped because their object was already destroyed (a normal race), for tests.
    pub late_events: u64,
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
}

impl Connection {
    /// `WAYLAND_SOCKET` (an inherited fd) or `WAYLAND_DISPLAY` (absolute, or relative to `XDG_RUNTIME_DIR`;
    /// default `wayland-0`). Used by the probe and the system process; **tests use [`Connection::connect_path`]**.
    pub fn connect_env() -> Result<Connection, Error> {
        if let Some(fd) = std::env::var("WAYLAND_SOCKET").ok().and_then(|s| s.parse::<RawFd>().ok()) {
            // the fd can be taken over ONCE (libwayland unsets the variable for the same reason): a second take after the first
            // connection was dropped would own an fd that is already closed (an IO-safety abort). A lost inherited connection cannot be redone.
            static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if TAKEN.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(Error::Usage("the inherited WAYLAND_SOCKET connection is gone".into()));
            }
            // SAFETY: libwayland's contract: WAYLAND_SOCKET names an fd the launcher passed to us.
            let s = unsafe { UnixStream::from_raw_fd(fd) };
            // not for children of ours
            // SAFETY: fcntl on that fd.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            return Connection::from_stream(s);
        }
        let name = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
        let p = Path::new(&name);
        let path = if p.is_absolute() {
            p.to_path_buf()
        } else {
            runtime_dir().ok_or_else(|| Error::Usage("XDG_RUNTIME_DIR is not set".into()))?.join(p)
        };
        Connection::connect_path(&path)
    }

    pub fn connect_path(path: &Path) -> Result<Connection, Error> {
        Connection::from_stream(UnixStream::connect(path)?)
    }

    pub fn from_stream(s: UnixStream) -> Result<Connection, Error> {
        let mut objects = HashMap::new();
        objects.insert(DISPLAY, Obj { iface: &proto::wl_display::INTERFACE, version: 1, zombie: false });
        Ok(Connection {
            t: Transport::new(s)?,
            objects,
            next_id: 2,
            free_ids: vec![],
            events: VecDeque::new(),
            error: None,
            globals: vec![],
            registry: 0,
            late_events: 0,
        })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.t.raw_fd()
    }

    pub fn wants_write(&self) -> bool {
        self.t.pending_out() > 0
    }

    pub fn protocol_error(&self) -> Option<&ProtocolError> {
        self.error.as_ref()
    }

    /// Allocates an id and registers the object (version = the creating object's, as the protocol says).
    pub fn new_object(&mut self, iface: &'static Interface, version: u32) -> u32 {
        let id = self.free_ids.pop().unwrap_or_else(|| {
            let i = self.next_id;
            self.next_id += 1;
            i
        });
        self.objects.insert(id, Obj { iface, version: version.min(iface.version), zombie: false });
        id
    }

    pub fn version_of(&self, id: u32) -> Option<u32> {
        self.objects.get(&id).filter(|o| !o.zombie).map(|o| o.version)
    }

    pub fn iface_of(&self, id: u32) -> Option<&'static Interface> {
        self.objects.get(&id).filter(|o| !o.zombie).map(|o| o.iface)
    }

    pub fn is_alive(&self, id: u32) -> bool {
        self.objects.get(&id).is_some_and(|o| !o.zombie)
    }

    /// Number of objects (including zombies waiting for `delete_id`), for leak checks.
    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    /// Sends a request after checking it. A destructor turns the object into a zombie.
    pub fn request(&mut self, object: u32, opcode: u16, args: Vec<Value>) -> Result<(), Error> {
        if self.error.is_some() {
            return Err(Error::Disconnected);
        }
        let (iface, version) = match self.objects.get(&object) {
            Some(o) if !o.zombie => (o.iface, o.version),
            Some(o) => return Err(Error::Usage(format!("{}#{object} was destroyed", o.iface.name))),
            None => return Err(Error::Usage(format!("object {object} does not exist"))),
        };
        let desc = iface.requests.get(opcode as usize).ok_or_else(|| Error::Usage(format!("{} has no request {opcode}", iface.name)))?;
        if desc.since > version {
            return Err(Error::Usage(format!("{}.{} needs version {}, the object is {}", iface.name, desc.name, desc.since, version)));
        }
        wire::check_args(desc, &args).map_err(|e| Error::Usage(format!("{}.{}", iface.name, e)))?;
        for (a, v) in desc.args.iter().zip(&args) {
            match (a, v) {
                (Arg::Object(want) | Arg::ObjectNull(want), Value::Object(id)) if *id != 0 => {
                    let o = self.objects.get(id).filter(|o| !o.zombie).ok_or_else(|| Error::Usage(format!("{}.{}: object {id} is not alive", iface.name, desc.name)))?;
                    if let Some(w) = want {
                        if o.iface.name != *w {
                            return Err(Error::Usage(format!("{}.{}: object {id} is a {}, expected {w}", iface.name, desc.name, o.iface.name)));
                        }
                    }
                }
                (Arg::NewId(Some(w)), Value::NewId(id)) => {
                    let o = self.objects.get(id).ok_or_else(|| Error::Usage(format!("{}.{}: new id {id} was not allocated", iface.name, desc.name)))?;
                    if o.iface.name != *w {
                        return Err(Error::Usage(format!("{}.{}: new id {id} is a {}, expected {w}", iface.name, desc.name, o.iface.name)));
                    }
                }
                _ => {}
            }
        }
        let msg = wire::encode(object, opcode, args)?;
        self.t.queue(msg);
        if desc.destructor {
            if let Some(o) = self.objects.get_mut(&object) {
                o.zombie = true;
            }
        }
        Ok(())
    }

    /// Creates an object of `iface` with `parent`'s version and sends `request(parent, opcode, [.. NewId(id) ..])`:
    /// `args` is a closure given the new id, so the id sits where the signature wants it.
    pub fn create(&mut self, parent: u32, opcode: u16, iface: &'static Interface, args: impl FnOnce(u32) -> Vec<Value>) -> Result<u32, Error> {
        let version = self.version_of(parent).ok_or_else(|| Error::Usage(format!("parent {parent} is not alive")))?;
        let id = self.new_object(iface, version);
        match self.request(parent, opcode, args(id)) {
            Ok(()) => Ok(id),
            Err(e) => {
                self.objects.remove(&id);
                self.free_ids.push(id);
                Err(e)
            }
        }
    }

    pub fn flush(&mut self) -> Result<bool, Error> {
        match self.t.flush() {
            Ok(b) => Ok(b),
            Err(e) if matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) => Err(Error::Disconnected),
            Err(e) => Err(e.into()),
        }
    }

    /// Reads and decodes whatever the socket has. Events go to the queue ([`Connection::next_event`]).
    /// `Err` when the compositor sent `wl_display.error` or went away (events before that are still queued).
    pub fn read(&mut self) -> Result<usize, Error> {
        let n = match self.t.fill() {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset) => 0,
            Err(e) => return Err(e.into()),
        };
        let mut count = 0;
        while let Some(raw) = self.t.next_raw()? {
            count += 1;
            self.handle_raw(raw)?;
        }
        if let Some(e) = &self.error {
            return Err(Error::Protocol(e.clone()));
        }
        if self.t.is_eof() {
            return Err(Error::Disconnected);
        }
        let _ = n;
        Ok(count)
    }

    fn handle_raw(&mut self, raw: wire::Raw) -> Result<(), Error> {
        let Some(o) = self.objects.get(&raw.object) else {
            self.late_events += 1;
            return Ok(());
        };
        let (iface, zombie) = (o.iface, o.zombie);
        let desc = iface.events.get(raw.opcode as usize).ok_or_else(|| Error::Wire(WireError::BadMessage(format!("{} has no event {}", iface.name, raw.opcode))))?;
        let args = wire::decode(desc, &raw.body, &mut self.t.in_fds)?;
        if zombie {
            self.late_events += 1;
            return Ok(());
        }
        if iface.name == "wl_display" {
            if raw.opcode == proto::wl_display::ev::ERROR {
                self.error = Some(ProtocolError { object: args[0].as_u32().unwrap_or(0), code: args[1].as_u32().unwrap_or(0), message: args[2].as_str().unwrap_or("").to_string() });
            } else if raw.opcode == proto::wl_display::ev::DELETE_ID {
                let id = args[0].as_u32().unwrap_or(0);
                if self.objects.remove(&id).is_some() && id < SERVER_ID_BASE {
                    self.free_ids.push(id);
                }
            }
            return Ok(());
        }
        // a new_id in an event (server created object): register it
        for (a, v) in desc.args.iter().zip(&args) {
            if let (Arg::NewId(Some(name)), Value::NewId(id)) = (a, v) {
                if let Some(i) = proto::interface_by_name(name) {
                    self.objects.insert(*id, Obj { iface: i, version: self.objects[&raw.object].version, zombie: false });
                }
            }
        }
        let ev = Event { object: raw.object, iface, opcode: raw.opcode, args };
        if event_ends_object(&ev) {
            if let Some(o) = self.objects.get_mut(&raw.object) {
                o.zombie = true;
            }
        }
        if iface.name == "wl_registry" {
            self.track_registry(&ev);
        }
        self.events.push_back(ev);
        Ok(())
    }

    fn track_registry(&mut self, ev: &Event) {
        if ev.opcode == proto::wl_registry::ev::GLOBAL {
            self.globals.push(Global { name: ev.u32(0), interface: ev.str(1).to_string(), version: ev.u32(2) });
        } else if ev.opcode == proto::wl_registry::ev::GLOBAL_REMOVE {
            let n = ev.u32(0);
            self.globals.retain(|g| g.name != n);
        }
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn pending_events(&self) -> usize {
        self.events.len()
    }

    /// `wl_display.get_registry`; globals appear in `self.globals` as events are read.
    pub fn init_registry(&mut self) -> Result<u32, Error> {
        let id = self.create(DISPLAY, proto::wl_display::req::GET_REGISTRY, &proto::wl_registry::INTERFACE, |id| vec![Value::NewId(id)])?;
        self.registry = id;
        Ok(id)
    }

    pub fn registry(&self) -> u32 {
        self.registry
    }

    pub fn find_global(&self, interface: &str) -> Option<&Global> {
        self.globals.iter().find(|g| g.interface == interface)
    }

    /// `wl_registry.bind` at `min(offered, wanted)`.
    pub fn bind(&mut self, global: &Global, iface: &'static Interface, wanted: u32) -> Result<u32, Error> {
        let version = global.version.min(wanted).min(iface.version);
        let id = self.new_object(iface, version);
        self.request(self.registry, proto::wl_registry::req::BIND, vec![Value::Uint(global.name), Value::NewIdDyn { interface: iface.name.to_string(), version, id }])?;
        Ok(id)
    }

    /// `wl_display.sync`: the callback id. Its `done` event arrives after everything sent before.
    pub fn sync(&mut self) -> Result<u32, Error> {
        self.create(DISPLAY, proto::wl_display::req::SYNC, &proto::wl_callback::INTERFACE, |id| vec![Value::NewId(id)])
    }

    /// Blocking `sync` (init and tests): flushes, reads until the callback fires; every other event is
    /// left in the queue in order.
    pub fn roundtrip(&mut self, timeout: Duration) -> Result<(), Error> {
        let cb = self.sync()?;
        let deadline = Instant::now() + timeout;
        let mut kept = VecDeque::new();
        let r = loop {
            if let Err(e) = self.flush() {
                break Err(e);
            }
            let mut done = false;
            let r = self.read();
            while let Some(ev) = self.events.pop_front() {
                if ev.object == cb && ev.iface.name == "wl_callback" {
                    done = true;
                } else {
                    kept.push_back(ev);
                }
            }
            if let Err(e) = r {
                break Err(e);
            }
            if done {
                break Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(Error::Timeout);
            }
            if !poll_in(self.raw_fd(), left) {
                break Err(Error::Timeout);
            }
        };
        // events that came before the done event keep their place, ahead of later ones
        kept.append(&mut self.events);
        self.events = kept;
        r
    }
}

/// Events after which the server destroys the object (no `destroy` request exists or is needed).
fn event_ends_object(ev: &Event) -> bool {
    matches!(
        (ev.iface.name, ev.name()),
        ("wl_callback", "done") | ("wp_presentation_feedback", "presented") | ("wp_presentation_feedback", "discarded") | ("zwp_linux_buffer_params_v1", "created") | ("zwp_linux_buffer_params_v1", "failed")
    )
}

/// poll(2) one fd for input.
pub fn poll_in(fd: RawFd, timeout: Duration) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    let r = unsafe { libc::poll(&mut p, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
    r > 0
}

/// Owns an fd received in an event, for callers that need to keep it.
pub fn take_fd(v: Value) -> Option<OwnedFd> {
    match v {
        Value::Fd(f) => Some(f),
        _ => None,
    }
}
