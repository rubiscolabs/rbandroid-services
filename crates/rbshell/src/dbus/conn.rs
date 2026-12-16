//! A small D-Bus client: one I/O thread (poll-driven, non-blocking socket) plus one dispatch thread (user
//! callbacks), both fed through channels, with automatic reconnection.
//!
//! * **I/O thread** (`io_main`): connects (`unix:path=` / `unix:abstract=` / `unix:runtime=yes` addresses),
//!   authenticates with `EXTERNAL`, says `Hello`, then multiplexes the socket and a wake pipe: writes queued
//!   messages, reads frames, completes pending method calls (replies are delivered straight to the waiting
//!   caller, so a handler that blocks in [`Bus::call`] never starves its own reply) and hands signals and
//!   incoming method calls to the dispatch thread. On any error it fails every pending call
//!   ([`DbusError::NotConnected`]) and reconnects with a growing back-off.
//! * **dispatch thread** (`dispatch_main`): runs signal handlers, exported objects, name watchers and the
//!   (re)connect hooks, in arrival order. Handlers may call [`Bus::call`] freely.
//!
//! State that must survive a reconnection is kept in [`Inner`]: match rules, exported objects, requested names,
//! name watchers. After every (re)connect the dispatch thread re-installs it (`AddMatch`, `RequestName`,
//! `GetNameOwner`) and then runs the `on_connect` hooks, which is where the layers above re-announce their own
//! state (notifications, privacy, ...).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::marshal::Value;
use super::message::*;

pub const BUS_NAME: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";
pub const BUS_IFACE: &str = "org.freedesktop.DBus";

pub const NAME_FLAG_ALLOW_REPLACEMENT: u32 = 1;
pub const NAME_FLAG_REPLACE_EXISTING: u32 = 2;
pub const NAME_FLAG_DO_NOT_QUEUE: u32 = 4;
pub const REQUEST_NAME_PRIMARY_OWNER: u32 = 1;
pub const REQUEST_NAME_ALREADY_OWNER: u32 = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum DbusError {
    /// No connection right now (the bus is down or not up yet).
    NotConnected,
    /// The call got no reply in time.
    Timeout,
    /// The [`Bus`] was closed.
    Closed,
    /// The peer answered with an error.
    Remote { name: String, message: String },
    Marshal(String),
    Io(String),
}

impl std::fmt::Display for DbusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbusError::NotConnected => write!(f, "not connected to the bus"),
            DbusError::Timeout => write!(f, "method call timed out"),
            DbusError::Closed => write!(f, "bus closed"),
            DbusError::Remote { name, message } => write!(f, "{name}: {message}"),
            DbusError::Marshal(m) => write!(f, "{m}"),
            DbusError::Io(m) => write!(f, "i/o: {m}"),
        }
    }
}
impl std::error::Error for DbusError {}

impl From<super::marshal::MarshalError> for DbusError {
    fn from(e: super::marshal::MarshalError) -> Self {
        DbusError::Marshal(e.0)
    }
}

impl DbusError {
    /// `org.freedesktop.DBus.Error.*` name of a remote error.
    pub fn remote_name(&self) -> Option<&str> {
        if let DbusError::Remote { name, .. } = self { Some(name) } else { None }
    }
    pub fn is_unknown_method(&self) -> bool {
        matches!(self.remote_name(), Some("org.freedesktop.DBus.Error.UnknownMethod" | "org.freedesktop.DBus.Error.UnknownObject" | "org.freedesktop.DBus.Error.UnknownInterface" | "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner"))
    }
}

/// What an exported object answers with: out values, or an error.
pub type MethodResult = Result<Vec<Value>, MethodError>;

#[derive(Debug, Clone, PartialEq)]
pub struct MethodError {
    pub name: String,
    pub message: String,
}

impl MethodError {
    pub fn new(name: &str, message: impl Into<String>) -> MethodError {
        MethodError { name: name.into(), message: message.into() }
    }
    pub fn unknown_method(member: &str) -> MethodError {
        MethodError::new("org.freedesktop.DBus.Error.UnknownMethod", format!("no method {member}"))
    }
    pub fn invalid_args(message: impl Into<String>) -> MethodError {
        MethodError::new("org.freedesktop.DBus.Error.InvalidArgs", message)
    }
    pub fn failed(message: impl Into<String>) -> MethodError {
        MethodError::new("org.freedesktop.DBus.Error.Failed", message)
    }
    pub fn access_denied(message: impl Into<String>) -> MethodError {
        MethodError::new("org.freedesktop.DBus.Error.AccessDenied", message)
    }
}

/// An object exported on the bus ([`Bus::export`]).
pub trait ObjectHandler: Send + Sync {
    /// `<interface>...</interface>` XML (without the `<node>` wrapper) for `Introspect`.
    fn introspect(&self) -> String {
        String::new()
    }
    /// A method call on this object (`call.interface` may be `None`). Called on the dispatch thread.
    fn call(&self, call: &Message) -> MethodResult;
}

/// Which signals a subscription wants (`None` = any).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchRule {
    pub sender: Option<String>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    /// `arg0='...'`: the first body argument (a string).
    pub arg0: Option<String>,
}

impl MatchRule {
    pub fn signal(interface: &str, member: &str) -> MatchRule {
        MatchRule { interface: Some(interface.into()), member: Some(member.into()), ..Default::default() }
    }
    pub fn sender(mut self, s: &str) -> MatchRule {
        self.sender = Some(s.into());
        self
    }
    pub fn path(mut self, p: &str) -> MatchRule {
        self.path = Some(p.into());
        self
    }
    pub fn arg0(mut self, a: &str) -> MatchRule {
        self.arg0 = Some(a.into());
        self
    }

    /// The `AddMatch` string.
    pub fn to_match_string(&self) -> String {
        let mut parts = vec!["type='signal'".to_string()];
        let q = |v: &str| v.replace('\'', "'\\''");
        if let Some(s) = &self.sender {
            parts.push(format!("sender='{}'", q(s)));
        }
        if let Some(s) = &self.interface {
            parts.push(format!("interface='{}'", q(s)));
        }
        if let Some(s) = &self.member {
            parts.push(format!("member='{}'", q(s)));
        }
        if let Some(s) = &self.path {
            parts.push(format!("path='{}'", q(s)));
        }
        if let Some(s) = &self.arg0 {
            parts.push(format!("arg0='{}'", q(s)));
        }
        parts.join(",")
    }

    fn matches(&self, m: &Message, owners: &HashMap<String, String>) -> bool {
        if m.kind != SIGNAL {
            return false;
        }
        if let Some(p) = &self.path {
            if m.path.as_ref() != Some(p) {
                return false;
            }
        }
        if let Some(i) = &self.interface {
            if m.interface.as_ref() != Some(i) {
                return false;
            }
        }
        if let Some(i) = &self.member {
            if m.member.as_ref() != Some(i) {
                return false;
            }
        }
        if let Some(s) = &self.sender {
            let ok = m.sender.as_ref() == Some(s) || (!s.starts_with(':') && owners.get(s).is_some() && owners.get(s) == m.sender.as_ref());
            if !ok {
                return false;
            }
        }
        if let Some(a) = &self.arg0 {
            if m.body.first().and_then(Value::as_str) != Some(a.as_str()) {
                return false;
            }
        }
        true
    }
}

pub struct BusConfig {
    /// A D-Bus address (`unix:path=...`); `None` reads `DBUS_SESSION_BUS_ADDRESS`.
    pub address: Option<String>,
    pub call_timeout: Duration,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    /// Used to name the threads.
    pub label: String,
}

impl Default for BusConfig {
    fn default() -> Self {
        BusConfig {
            address: None,
            call_timeout: Duration::from_secs(25),
            reconnect_min: Duration::from_millis(100),
            reconnect_max: Duration::from_secs(5),
            label: "dbus".into(),
        }
    }
}

impl BusConfig {
    pub fn with_address(address: &str) -> BusConfig {
        BusConfig { address: Some(address.into()), ..Default::default() }
    }
}

// =============================================================================================
// Addresses
// =============================================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Path(String),
    Abstract(String),
}

fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(x) = hex {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The transports a D-Bus address string lists (`;` separated, `unix:key=value,...`). Others are skipped.
pub fn parse_address(address: &str) -> Vec<Transport> {
    let mut out = vec![];
    for entry in address.split(';') {
        let Some(rest) = entry.trim().strip_prefix("unix:") else { continue };
        let mut path = None;
        let mut abs = None;
        let mut runtime = false;
        for kv in rest.split(',') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            match k {
                "path" => path = Some(unescape(v)),
                "abstract" => abs = Some(unescape(v)),
                "runtime" => runtime = v == "yes",
                _ => {}
            }
        }
        if let Some(p) = path {
            out.push(Transport::Path(p));
        } else if let Some(a) = abs {
            out.push(Transport::Abstract(a));
        } else if runtime {
            if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
                out.push(Transport::Path(format!("{d}/bus")));
            }
        }
    }
    out
}

fn connect_transport(t: &Transport) -> std::io::Result<UnixStream> {
    match t {
        Transport::Path(p) => {
            // sun_path is ~108 bytes: reach longer paths through a directory fd
            if p.len() < 100 {
                UnixStream::connect(p)
            } else {
                let path = std::path::Path::new(p);
                let dir = std::fs::File::open(path.parent().unwrap_or(std::path::Path::new("/")))?;
                let via = format!("/proc/self/fd/{}/{}", dir.as_raw_fd(), path.file_name().and_then(|s| s.to_str()).unwrap_or(""));
                UnixStream::connect(via)
            }
        }
        Transport::Abstract(a) => {
            let addr = SocketAddr::from_abstract_name(a.as_bytes())?;
            UnixStream::connect_addr(&addr)
        }
    }
}

// =============================================================================================
// The bus
// =============================================================================================

type SignalHandler = Arc<dyn Fn(&Message) + Send + Sync>;
type OwnerHandler = Arc<dyn Fn(Option<String>) + Send + Sync>;
type Hook = Arc<dyn Fn() + Send + Sync>;

struct Sub {
    id: u64,
    rule: MatchRule,
    handler: SignalHandler,
}

struct NameWatch {
    name: String,
    handler: OwnerHandler,
    /// The last owner reported: `None` = nothing reported yet, `Some(None)` = reported "no owner".
    last: Option<Option<String>>,
}

enum Incoming {
    Msg(Message),
    Connected,
    Disconnected,
    /// A watcher was added while connected: ask for its owner now.
    WatchInit(String),
    /// A hook registered while connected.
    RunHook(Hook),
}

struct PendingCall {
    serial: u32,
    tx: Sender<Result<Message, DbusError>>,
    deadline: Instant,
}

enum Cmd {
    Send { bytes: Vec<u8>, pending: Option<PendingCall> },
    Close,
}

#[derive(Default)]
struct State {
    connected: bool,
    unique_name: Option<String>,
    generation: u64,
}

struct Inner {
    cfg: BusConfig,
    serial: AtomicU32,
    cmd_tx: Mutex<Sender<Cmd>>,
    wake: Mutex<UnixStream>,
    state: Mutex<State>,
    cv: Condvar,
    subs: Mutex<Vec<Sub>>,
    next_sub: AtomicU64,
    objects: Mutex<HashMap<String, Arc<dyn ObjectHandler>>>,
    names: Mutex<Vec<(String, u32)>>,
    watchers: Mutex<Vec<NameWatch>>,
    owners: Mutex<HashMap<String, String>>,
    on_connect: Mutex<Vec<Hook>>,
    on_disconnect: Mutex<Vec<Hook>>,
    dispatch_tx: Mutex<Sender<Incoming>>,
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn next_serial(&self) -> u32 {
        loop {
            let s = self.serial.fetch_add(1, Ordering::Relaxed);
            if s != 0 {
                return s;
            }
        }
    }
    fn wake(&self) {
        // best effort: a full pipe already means "wake up"
        let _ = lock(&self.wake).write(&[1]);
    }
    fn send_cmd(&self, c: Cmd) -> Result<(), DbusError> {
        lock(&self.cmd_tx).send(c).map_err(|_| DbusError::Closed)?;
        self.wake();
        Ok(())
    }
    fn dispatch(&self, i: Incoming) {
        let _ = lock(&self.dispatch_tx).send(i);
    }
}

/// Closes the bus when the last [`Bus`] handle is dropped.
struct Guard(Arc<Inner>);
impl Drop for Guard {
    fn drop(&mut self) {
        close_inner(&self.0);
    }
}

fn close_inner(i: &Arc<Inner>) {
    if !i.closed.swap(true, Ordering::SeqCst) {
        let _ = i.send_cmd(Cmd::Close);
        // stop the dispatch thread too
        let (tx, _rx) = channel();
        let old = std::mem::replace(&mut *lock(&i.dispatch_tx), tx);
        drop(old);
        i.cv.notify_all();
    }
}

/// A persistent connection to a message bus. Cloning shares it; the connection closes with the last clone
/// (or on [`Bus::close`]).
#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
    /// `None` for the handle the dispatch thread uses internally (it must not keep the bus alive).
    _guard: Option<Arc<Guard>>,
}

/// A non-owning handle for use inside handlers stored in the bus itself (avoids a reference cycle).
#[derive(Clone)]
pub struct WeakBus {
    inner: Weak<Inner>,
    guard: Weak<Guard>,
}

impl WeakBus {
    pub fn upgrade(&self) -> Option<Bus> {
        Some(Bus { inner: self.inner.upgrade()?, _guard: Some(self.guard.upgrade()?) })
    }
}

impl Bus {
    /// Starts the threads and returns at once; the connection comes up in the background
    /// ([`Bus::wait_connected`]). Never fails: an unreachable bus is just "not connected yet".
    pub fn connect(cfg: BusConfig) -> Bus {
        let (cmd_tx, cmd_rx) = channel();
        let (disp_tx, disp_rx) = channel();
        let (wake_tx, wake_rx) = UnixStream::pair().expect("socketpair");
        wake_tx.set_nonblocking(true).ok();
        wake_rx.set_nonblocking(true).ok();
        let label = cfg.label.clone();
        let inner = Arc::new(Inner {
            cfg,
            serial: AtomicU32::new(1),
            cmd_tx: Mutex::new(cmd_tx),
            wake: Mutex::new(wake_tx),
            state: Mutex::new(State::default()),
            cv: Condvar::new(),
            subs: Mutex::new(vec![]),
            next_sub: AtomicU64::new(1),
            objects: Mutex::new(HashMap::new()),
            names: Mutex::new(vec![]),
            watchers: Mutex::new(vec![]),
            owners: Mutex::new(HashMap::new()),
            on_connect: Mutex::new(vec![]),
            on_disconnect: Mutex::new(vec![]),
            dispatch_tx: Mutex::new(disp_tx),
            closed: AtomicBool::new(false),
        });
        {
            let i = inner.clone();
            std::thread::Builder::new().name(format!("{label}-io")).spawn(move || io_main(i, cmd_rx, wake_rx)).expect("io thread");
        }
        {
            let i = inner.clone();
            std::thread::Builder::new().name(format!("{label}-dispatch")).spawn(move || dispatch_main(i, disp_rx)).expect("dispatch thread");
        }
        Bus { _guard: Some(Arc::new(Guard(inner.clone()))), inner }
    }

    pub fn downgrade(&self) -> WeakBus {
        WeakBus { inner: Arc::downgrade(&self.inner), guard: self._guard.as_ref().map(Arc::downgrade).unwrap_or_default() }
    }

    pub fn close(&self) {
        close_inner(&self.inner);
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.inner.state).connected
    }

    pub fn unique_name(&self) -> Option<String> {
        lock(&self.inner.state).unique_name.clone()
    }

    /// How many times the connection was (re)established.
    pub fn generation(&self) -> u64 {
        lock(&self.inner.state).generation
    }

    /// Waits until connected (and `Hello` is done) or the timeout passes.
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = lock(&self.inner.state);
        while !st.connected {
            let now = Instant::now();
            if now >= deadline || self.inner.closed.load(Ordering::SeqCst) {
                return false;
            }
            st = self.inner.cv.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    /// Runs `f` on the dispatch thread after every (re)connection, once names, match rules and watchers are
    /// back. Also run now, if the bus is already connected.
    pub fn on_connect(&self, f: impl Fn() + Send + Sync + 'static) {
        let h: Hook = Arc::new(f);
        lock(&self.inner.on_connect).push(h.clone());
        if self.is_connected() {
            // run it from the dispatch thread so it never races the setup
            self.inner.dispatch(Incoming::RunHook(h));
        }
    }

    /// Runs `f` on the dispatch thread whenever the connection is lost.
    pub fn on_disconnect(&self, f: impl Fn() + Send + Sync + 'static) {
        lock(&self.inner.on_disconnect).push(Arc::new(f));
    }

    // ---- calls and signals ----------------------------------------------------------------

    fn start(&self, mut msg: Message, timeout: Option<Duration>) -> Result<std::sync::mpsc::Receiver<Result<Message, DbusError>>, DbusError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(DbusError::Closed);
        }
        if !self.is_connected() {
            return Err(DbusError::NotConnected);
        }
        let serial = self.inner.next_serial();
        msg.serial = serial;
        let bytes = msg.encode(serial)?;
        let (tx, rx) = channel();
        let deadline = Instant::now() + timeout.unwrap_or(self.inner.cfg.call_timeout);
        self.inner.send_cmd(Cmd::Send { bytes, pending: Some(PendingCall { serial, tx, deadline }) })?;
        Ok(rx)
    }

    /// A method call; blocks for the reply (or `timeout`, default [`BusConfig::call_timeout`]). An error reply
    /// is [`DbusError::Remote`].
    pub fn call(&self, msg: Message, timeout: Option<Duration>) -> Result<Message, DbusError> {
        let rx = self.start(msg, timeout)?;
        // the I/O thread enforces the deadline; this bound only guards against it dying
        let guard = timeout.unwrap_or(self.inner.cfg.call_timeout) + Duration::from_secs(5);
        match rx.recv_timeout(guard) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err(DbusError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(DbusError::Closed),
        }
    }

    /// Starts a call without waiting; [`PendingReply::wait`] collects it.
    pub fn call_async(&self, msg: Message, timeout: Option<Duration>) -> Result<PendingReply, DbusError> {
        Ok(PendingReply { rx: self.start(msg, timeout)? })
    }

    /// A call whose reply nobody wants (`NO_REPLY_EXPECTED`).
    pub fn send_noreply(&self, msg: Message) -> Result<(), DbusError> {
        self.send_plain(msg.no_reply())
    }

    pub fn emit(&self, path: &str, interface: &str, member: &str, args: Vec<Value>) -> Result<(), DbusError> {
        self.send_plain(Message::signal(path, interface, member).with_body(args))
    }

    /// Sends a reply / error / signal.
    pub fn send_plain(&self, mut msg: Message) -> Result<(), DbusError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(DbusError::Closed);
        }
        if !self.is_connected() {
            return Err(DbusError::NotConnected);
        }
        let serial = self.inner.next_serial();
        msg.serial = serial;
        let bytes = msg.encode(serial)?;
        self.inner.send_cmd(Cmd::Send { bytes, pending: None })
    }

    // ---- subscriptions, objects, names -----------------------------------------------------

    /// Delivers matching signals to `handler` (on the dispatch thread); returns an id for [`Bus::unsubscribe`].
    pub fn subscribe(&self, rule: MatchRule, handler: impl Fn(&Message) + Send + Sync + 'static) -> u64 {
        let id = self.inner.next_sub.fetch_add(1, Ordering::Relaxed);
        let ms = rule.to_match_string();
        lock(&self.inner.subs).push(Sub { id, rule, handler: Arc::new(handler) });
        if self.is_connected() {
            let _ = self.add_match(&ms);
        }
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        let removed = {
            let mut s = lock(&self.inner.subs);
            let pos = s.iter().position(|x| x.id == id);
            pos.map(|p| s.remove(p))
        };
        if let Some(sub) = removed {
            // keep the daemon-side rule if another subscription uses the same one
            let ms = sub.rule.to_match_string();
            let still = lock(&self.inner.subs).iter().any(|x| x.rule.to_match_string() == ms);
            if !still && self.is_connected() {
                let _ = self.call(
                    Message::method_call(BUS_NAME, BUS_PATH, BUS_IFACE, "RemoveMatch").with_body(vec![Value::s(ms)]),
                    Some(Duration::from_secs(2)),
                );
            }
        }
    }

    fn add_match(&self, rule: &str) -> Result<(), DbusError> {
        self.call(Message::method_call(BUS_NAME, BUS_PATH, BUS_IFACE, "AddMatch").with_body(vec![Value::s(rule)]), Some(Duration::from_secs(5))).map(|_| ())
    }

    /// Serves `path` with `handler` (kept across reconnections).
    pub fn export(&self, path: &str, handler: Arc<dyn ObjectHandler>) {
        lock(&self.inner.objects).insert(path.to_string(), handler);
    }

    pub fn unexport(&self, path: &str) {
        lock(&self.inner.objects).remove(path);
    }

    /// Owns `name` (re-requested after every reconnection). Returns the daemon's reply code now if connected
    /// (`1` primary owner, `2` queued, `3` exists, `4` already owner), `None` if the request is only recorded.
    pub fn request_name(&self, name: &str, flags: u32) -> Option<u32> {
        {
            let mut n = lock(&self.inner.names);
            if !n.iter().any(|(x, _)| x == name) {
                n.push((name.to_string(), flags));
            }
        }
        if self.is_connected() {
            self.do_request_name(name, flags).ok()
        } else {
            None
        }
    }

    fn do_request_name(&self, name: &str, flags: u32) -> Result<u32, DbusError> {
        let r = self.call(
            Message::method_call(BUS_NAME, BUS_PATH, BUS_IFACE, "RequestName").with_body(vec![Value::s(name), Value::u(flags)]),
            Some(Duration::from_secs(5)),
        )?;
        r.body.first().and_then(Value::as_u32).ok_or_else(|| DbusError::Marshal("RequestName reply".into()))
    }

    /// Calls `handler(owner)` now (once known) and whenever the owner of `name` changes; `None` = nobody owns it
    /// (or this connection is down).
    pub fn watch_name(&self, name: &str, handler: impl Fn(Option<String>) + Send + Sync + 'static) {
        lock(&self.inner.watchers).push(NameWatch { name: name.to_string(), handler: Arc::new(handler), last: None });
        if self.is_connected() {
            let _ = self.add_match(&MatchRule::signal(BUS_IFACE, "NameOwnerChanged").sender(BUS_NAME).arg0(name).to_match_string());
            self.inner.dispatch(Incoming::WatchInit(name.to_string()));
        }
    }

    /// The unique name that owned `name` the last time a watcher heard.
    pub fn owner_of(&self, name: &str) -> Option<String> {
        lock(&self.inner.owners).get(name).cloned()
    }

    /// `GetNameOwner` now.
    pub fn get_name_owner(&self, name: &str) -> Result<Option<String>, DbusError> {
        match self.call(Message::method_call(BUS_NAME, BUS_PATH, BUS_IFACE, "GetNameOwner").with_body(vec![Value::s(name)]), Some(Duration::from_secs(5))) {
            Ok(m) => Ok(m.body.first().and_then(Value::as_str).map(str::to_string)),
            Err(DbusError::Remote { name: n, .. }) if n == "org.freedesktop.DBus.Error.NameHasNoOwner" => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub struct PendingReply {
    rx: std::sync::mpsc::Receiver<Result<Message, DbusError>>,
}

impl PendingReply {
    pub fn wait(self) -> Result<Message, DbusError> {
        self.rx.recv().unwrap_or(Err(DbusError::Closed))
    }
}

// =============================================================================================
// I/O thread
// =============================================================================================

fn auth_and_hello(inner: &Inner, mut s: UnixStream) -> Result<(UnixStream, String), String> {
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    s.set_write_timeout(Some(Duration::from_secs(5))).ok();
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let hex: String = uid.to_string().bytes().map(|b| format!("{b:02x}")).collect();
    s.write_all(b"\0").map_err(|e| e.to_string())?;
    s.write_all(format!("AUTH EXTERNAL {hex}\r\n").as_bytes()).map_err(|e| e.to_string())?;
    // read a line
    let mut line = Vec::new();
    let mut one = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        match s.read(&mut one) {
            Ok(0) => return Err("bus closed during authentication".into()),
            Ok(_) => line.push(one[0]),
            Err(e) => return Err(format!("authentication read: {e}")),
        }
        if line.len() > 512 {
            return Err("authentication line too long".into());
        }
    }
    let l = String::from_utf8_lossy(&line);
    if !l.starts_with("OK ") {
        return Err(format!("authentication refused: {}", l.trim()));
    }
    s.write_all(b"BEGIN\r\n").map_err(|e| e.to_string())?;

    // Hello
    let serial = inner.next_serial();
    let hello = Message::method_call(BUS_NAME, BUS_PATH, BUS_IFACE, "Hello");
    s.write_all(&hello.encode(serial).map_err(|e| e.0)?).map_err(|e| e.to_string())?;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let mut chunk = [0u8; 4096];
        let n = s.read(&mut chunk).map_err(|e| format!("Hello read: {e}"))?;
        if n == 0 {
            return Err("bus closed during Hello".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() >= 16 {
            let want = frame_len(&buf).map_err(|e| e.0)?;
            if buf.len() >= want {
                let m = Message::decode(&buf[..want]).map_err(|e| e.0)?;
                if m.kind == ERROR {
                    return Err(format!("Hello failed: {:?}", m.error_name));
                }
                if m.kind == METHOD_RETURN && m.reply_serial == Some(serial) {
                    let name = m.body.first().and_then(Value::as_str).unwrap_or("").to_string();
                    if buf.len() > want {
                        // the daemon never sends more before we do anything; if it did, we lose it
                    }
                    s.set_read_timeout(None).ok();
                    s.set_write_timeout(None).ok();
                    return Ok((s, name));
                }
                return Err("unexpected message before the Hello reply".into());
            }
        }
    }
}

fn fail_cmd(c: Cmd, why: DbusError) -> bool {
    match c {
        Cmd::Send { pending, .. } => {
            if let Some(p) = pending {
                let _ = p.tx.send(Err(why));
            }
            false
        }
        Cmd::Close => true,
    }
}

fn io_main(inner: Arc<Inner>, rx: Receiver<Cmd>, mut wake_rx: UnixStream) {
    let mut backoff = inner.cfg.reconnect_min;
    // log a failure once per outage, and the recovery: a missing shell is normal, a silent one is a mystery
    let mut reported = false;
    loop {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        let addr = inner.cfg.address.clone().or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok());
        let attempt: Result<(UnixStream, String), String> = match addr {
            None => Err("no bus address (DBUS_SESSION_BUS_ADDRESS is not set)".into()),
            Some(a) => {
                let ts = parse_address(&a);
                if ts.is_empty() {
                    Err(format!("no usable transport in {a:?}"))
                } else {
                    let mut last = String::new();
                    let mut got = None;
                    for t in ts {
                        match connect_transport(&t) {
                            Ok(s) => match auth_and_hello(&inner, s) {
                                Ok(x) => {
                                    got = Some(x);
                                    break;
                                }
                                Err(e) => last = e,
                            },
                            Err(e) => last = format!("{t:?}: {e}"),
                        }
                    }
                    got.ok_or(last)
                }
            }
        };
        match attempt {
            Ok((sock, name)) => {
                if reported {
                    eprintln!("rbshell: D-Bus connected as {name}");
                    reported = false;
                }
                backoff = inner.cfg.reconnect_min;
                {
                    let mut st = lock(&inner.state);
                    st.connected = true;
                    st.unique_name = Some(name);
                    st.generation += 1;
                }
                inner.cv.notify_all();
                inner.dispatch(Incoming::Connected);
                let closed = serve(&inner, sock, &rx, &mut wake_rx);
                {
                    let mut st = lock(&inner.state);
                    st.connected = false;
                    st.unique_name = None;
                }
                inner.cv.notify_all();
                inner.dispatch(Incoming::Disconnected);
                if closed {
                    break;
                }
            }
            Err(e) => {
                if !reported {
                    eprintln!("rbshell: D-Bus unavailable ({e}); retrying");
                    reported = true;
                }
                // wait for the back-off, failing whatever is queued meanwhile
                let until = Instant::now() + backoff;
                loop {
                    while let Ok(c) = rx.try_recv() {
                        if fail_cmd(c, DbusError::NotConnected) {
                            return;
                        }
                    }
                    let now = Instant::now();
                    if now >= until || inner.closed.load(Ordering::SeqCst) {
                        break;
                    }
                    poll_fds(&[(wake_rx.as_raw_fd(), libc::POLLIN)], (until - now).as_millis().min(1000) as i32);
                    drain(&mut wake_rx);
                }
                backoff = (backoff * 2).min(inner.cfg.reconnect_max);
            }
        }
    }
    // closing: fail what is left
    while let Ok(c) = rx.try_recv() {
        fail_cmd(c, DbusError::Closed);
    }
}

fn drain(s: &mut UnixStream) {
    let mut b = [0u8; 256];
    while let Ok(n) = s.read(&mut b) {
        if n == 0 {
            break;
        }
    }
}

/// `poll(2)` over raw descriptors; returns the revents of each.
fn poll_fds(fds: &[(i32, i16)], timeout_ms: i32) -> Vec<i16> {
    let mut v: Vec<libc::pollfd> = fds.iter().map(|(fd, ev)| libc::pollfd { fd: *fd, events: *ev, revents: 0 }).collect();
    // SAFETY: `v` is a valid array of `v.len()` pollfd structs for the duration of the call.
    unsafe { libc::poll(v.as_mut_ptr(), v.len() as libc::nfds_t, timeout_ms) };
    v.iter().map(|p| p.revents).collect()
}

/// Runs one connection until it fails or the bus is closed. `true` = closed.
fn serve(inner: &Arc<Inner>, mut sock: UnixStream, rx: &Receiver<Cmd>, wake_rx: &mut UnixStream) -> bool {
    sock.set_nonblocking(true).ok();
    let mut pending: HashMap<u32, PendingCall> = HashMap::new();
    let mut rbuf: Vec<u8> = Vec::new();
    let mut wbuf: Vec<u8> = Vec::new();
    let mut wpos = 0usize;
    let mut closed = false;
    let fail_all = |pending: &mut HashMap<u32, PendingCall>, e: DbusError| {
        for (_, p) in pending.drain() {
            let _ = p.tx.send(Err(e.clone()));
        }
    };
    'outer: loop {
        // queued commands (the wake pipe tells us; also drain at the top so nothing waits)
        drain(wake_rx);
        loop {
            match rx.try_recv() {
                Ok(Cmd::Send { bytes, pending: p }) => {
                    wbuf.extend_from_slice(&bytes);
                    if let Some(p) = p {
                        pending.insert(p.serial, p);
                    }
                }
                Ok(Cmd::Close) => {
                    closed = true;
                    break 'outer;
                }
                Err(_) => break,
            }
        }
        if inner.closed.load(Ordering::SeqCst) {
            closed = true;
            break;
        }
        // flush
        while wpos < wbuf.len() {
            match sock.write(&wbuf[wpos..]) {
                Ok(0) => break 'outer,
                Ok(n) => wpos += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break 'outer,
            }
        }
        if wpos == wbuf.len() {
            wbuf.clear();
            wpos = 0;
        } else if wpos > 1 << 20 {
            wbuf.drain(..wpos);
            wpos = 0;
        }
        // timeouts
        let now = Instant::now();
        let expired: Vec<u32> = pending.iter().filter(|(_, p)| p.deadline <= now).map(|(k, _)| *k).collect();
        for k in expired {
            if let Some(p) = pending.remove(&k) {
                let _ = p.tx.send(Err(DbusError::Timeout));
            }
        }
        let wait_ms = pending.values().map(|p| p.deadline).min().map(|d| d.saturating_duration_since(Instant::now()).as_millis().min(1000) as i32 + 1).unwrap_or(1000);
        let mut events = libc::POLLIN;
        if wpos < wbuf.len() {
            events |= libc::POLLOUT;
        }
        let rev = poll_fds(&[(sock.as_raw_fd(), events), (wake_rx.as_raw_fd(), libc::POLLIN)], wait_ms);
        if rev[0] & (libc::POLLERR | libc::POLLNVAL) != 0 {
            break;
        }
        if rev[0] & (libc::POLLIN | libc::POLLHUP) != 0 {
            let mut chunk = [0u8; 16384];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break 'outer,
                    Ok(n) => rbuf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break 'outer,
                }
            }
            // frames
            let mut off = 0;
            loop {
                if rbuf.len() - off < 16 {
                    break;
                }
                let want = match frame_len(&rbuf[off..]) {
                    Ok(w) => w,
                    Err(_) => break 'outer,
                };
                if rbuf.len() - off < want {
                    break;
                }
                let m = match Message::decode(&rbuf[off..off + want]) {
                    Ok(m) => m,
                    Err(_) => break 'outer,
                };
                off += want;
                match m.kind {
                    METHOD_RETURN | ERROR => {
                        if let Some(p) = m.reply_serial.and_then(|s| pending.remove(&s)) {
                            let r = if m.kind == ERROR {
                                Err(DbusError::Remote { name: m.error_name.clone().unwrap_or_default(), message: m.body.first().and_then(Value::as_str).unwrap_or("").to_string() })
                            } else {
                                Ok(m)
                            };
                            let _ = p.tx.send(r);
                        }
                    }
                    _ => inner.dispatch(Incoming::Msg(m)),
                }
            }
            if off > 0 {
                rbuf.drain(..off);
            }
        }
    }
    fail_all(&mut pending, if closed { DbusError::Closed } else { DbusError::NotConnected });
    // anything still queued fails too
    while let Ok(c) = rx.try_recv() {
        if matches!(c, Cmd::Close) {
            closed = true;
        }
        fail_cmd(c, if closed { DbusError::Closed } else { DbusError::NotConnected });
    }
    closed
}

// =============================================================================================
// Dispatch thread
// =============================================================================================

fn guarded(f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        eprintln!("rbshell: a D-Bus handler panicked (ignored)");
    }
}

fn dispatch_main(inner: Arc<Inner>, rx: Receiver<Incoming>) {
    let bus = |inner: &Arc<Inner>| -> Bus { Bus { inner: inner.clone(), _guard: None } };
    while let Ok(item) = rx.recv() {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        match item {
            Incoming::Connected => {
                let b = bus(&inner);
                setup_connection(&b);
                let hooks: Vec<Hook> = lock(&inner.on_connect).clone();
                for h in hooks {
                    guarded(|| h());
                }
            }
            Incoming::Disconnected => {
                lock(&inner.owners).clear();
                let mut notify: Vec<(OwnerHandler, Option<String>)> = vec![];
                {
                    let mut ws = lock(&inner.watchers);
                    for w in ws.iter_mut() {
                        if w.last != Some(None) {
                            w.last = Some(None);
                            notify.push((w.handler.clone(), None));
                        }
                    }
                }
                for (h, o) in notify {
                    guarded(|| h(o));
                }
                let hooks: Vec<Hook> = lock(&inner.on_disconnect).clone();
                for h in hooks {
                    guarded(|| h());
                }
            }
            Incoming::RunHook(h) => guarded(|| h()),
            Incoming::WatchInit(name) => {
                let b = bus(&inner);
                init_watch(&b, &name);
            }
            Incoming::Msg(m) => match m.kind {
                SIGNAL => handle_signal(&inner, &m),
                METHOD_CALL => handle_call(&bus(&inner), &m),
                _ => {}
            },
        }
    }
}

fn setup_connection(b: &Bus) {
    let inner = &b.inner;
    // match rules: the user's, and NameOwnerChanged for each watched name
    let rules: Vec<String> = lock(&inner.subs).iter().map(|s| s.rule.to_match_string()).collect();
    let mut done = std::collections::HashSet::new();
    for r in rules {
        if done.insert(r.clone()) {
            let _ = b.add_match(&r);
        }
    }
    let watched: Vec<String> = lock(&inner.watchers).iter().map(|w| w.name.clone()).collect();
    for n in &watched {
        let _ = b.add_match(&MatchRule::signal(BUS_IFACE, "NameOwnerChanged").sender(BUS_NAME).arg0(n).to_match_string());
    }
    let names: Vec<(String, u32)> = lock(&inner.names).clone();
    for (n, f) in names {
        let _ = b.do_request_name(&n, f);
    }
    for n in watched {
        init_watch(b, &n);
    }
}

fn init_watch(b: &Bus, name: &str) {
    let owner = match b.get_name_owner(name) {
        Ok(o) => o,
        Err(_) => return,
    };
    deliver_owner(&b.inner, name, owner);
}

fn deliver_owner(inner: &Arc<Inner>, name: &str, owner: Option<String>) {
    {
        let mut o = lock(&inner.owners);
        match &owner {
            Some(u) => {
                o.insert(name.to_string(), u.clone());
            }
            None => {
                o.remove(name);
            }
        }
    }
    let mut notify: Vec<OwnerHandler> = vec![];
    {
        let mut ws = lock(&inner.watchers);
        for w in ws.iter_mut().filter(|w| w.name == name) {
            if w.last.as_ref() != Some(&owner) {
                w.last = Some(owner.clone());
                notify.push(w.handler.clone());
            }
        }
    }
    for h in notify {
        let o = owner.clone();
        guarded(|| h(o));
    }
}

fn handle_signal(inner: &Arc<Inner>, m: &Message) {
    if m.interface.as_deref() == Some(BUS_IFACE) && m.member.as_deref() == Some("NameOwnerChanged") && m.sender.as_deref() == Some(BUS_NAME) {
        if let (Some(name), Some(new)) = (m.body.first().and_then(Value::as_str), m.body.get(2).and_then(Value::as_str)) {
            let owner = if new.is_empty() { None } else { Some(new.to_string()) };
            if lock(&inner.watchers).iter().any(|w| w.name == name) {
                deliver_owner(inner, name, owner);
            }
        }
    }
    let owners = lock(&inner.owners).clone();
    let hs: Vec<SignalHandler> = lock(&inner.subs).iter().filter(|s| s.rule.matches(m, &owners)).map(|s| s.handler.clone()).collect();
    for h in hs {
        guarded(|| h(m));
    }
}

const INTROSPECT_HEADER: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n";
const INTROSPECT_STD: &str = "<interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/><method name=\"GetMachineId\"><arg type=\"s\" direction=\"out\"/></method></interface>\n<interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface>\n";

fn handle_call(b: &Bus, m: &Message) {
    let inner = &b.inner;
    let path = m.path.clone().unwrap_or_default();
    let iface = m.interface.as_deref();
    let member = m.member.as_deref().unwrap_or("");
    let handler = lock(&inner.objects).get(&path).cloned();
    let result: MethodResult = if iface == Some("org.freedesktop.DBus.Peer") {
        match member {
            "Ping" => Ok(vec![]),
            "GetMachineId" => Ok(vec![Value::s("0".repeat(32))]),
            _ => Err(MethodError::unknown_method(member)),
        }
    } else if iface == Some("org.freedesktop.DBus.Introspectable") && member == "Introspect" {
        // children: objects below this path
        let prefix = if path == "/" { String::new() } else { path.clone() };
        let mut kids: Vec<String> = lock(&inner.objects)
            .keys()
            .filter_map(|k| k.strip_prefix(&format!("{prefix}/")).map(|r| r.split('/').next().unwrap_or("").to_string()))
            .collect();
        kids.sort();
        kids.dedup();
        match (&handler, kids.is_empty()) {
            (None, true) => Err(MethodError::new("org.freedesktop.DBus.Error.UnknownObject", format!("no object at {path}"))),
            _ => {
                let mut xml = String::from(INTROSPECT_HEADER);
                xml.push_str("<node>\n");
                xml.push_str(INTROSPECT_STD);
                if let Some(h) = &handler {
                    xml.push_str(&h.introspect());
                }
                for k in kids {
                    xml.push_str(&format!("<node name=\"{k}\"/>\n"));
                }
                xml.push_str("</node>\n");
                Ok(vec![Value::s(xml)])
            }
        }
    } else {
        match handler {
            None => Err(MethodError::new("org.freedesktop.DBus.Error.UnknownObject", format!("no object at {path}"))),
            Some(h) => match catch_unwind(AssertUnwindSafe(|| h.call(m))) {
                Ok(r) => r,
                Err(_) => Err(MethodError::failed("handler panicked")),
            },
        }
    };
    if m.flags & FLAG_NO_REPLY_EXPECTED != 0 {
        return;
    }
    let reply = match result {
        Ok(body) => Message::method_return(m).with_body(body),
        Err(e) => Message::error(m, &e.name, &e.message),
    };
    if let Err(e) = b.send_plain(reply) {
        eprintln!("rbshell: reply to {member} not sent: {e}");
    }
}
