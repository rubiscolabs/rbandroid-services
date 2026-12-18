//! A fake Wayland compositor for the tests: a server that speaks the wire protocol of the interfaces rbwayland uses,
//! **validates** every request the way a real compositor would (object lifetimes, roles, configure/ack order,
//! viewport bounds, subsurface sync semantics, dmabuf and shm parameters) and answers with the events a
//! compositor sends (configure, frame done, presented, release...). Protocol violations are sent to the client as
//! `wl_display.error` (fatal, as in life) and recorded in `View::errors`.
//!
//! Tests drive it through [`Fake::send`] and look at it through [`Fake::view`] (a snapshot of the committed
//! state) and [`Fake::wait`].
#![allow(dead_code)]

pub mod harness;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rbwayland::proto::{self, Arg, Interface, MsgDesc};
use rbwayland::wire::{self, Transport, Value};

pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Clone)]
pub struct Opts {
    pub dmabuf: bool,
    pub presentation: bool,
    /// advertise wp_fractional_scale_manager_v1 and send this `preferred_scale`
    pub fractional: Option<u32>,
    pub idle_inhibit: bool,
    pub alpha_modifier: bool,
    /// (width, height, refresh mHz)
    pub output: Option<(i32, i32, i32)>,
    /// the size of the first configure of every toplevel (0, 0: the client chooses); `None`: wait for `Cmd::Configure`
    pub auto_configure: Option<(i32, i32)>,
    /// fire frame callbacks and presentation feedback every N ms
    pub auto_frame: Option<Duration>,
    /// release a replaced buffer at once
    pub auto_release: bool,
    pub dmabuf_formats: Vec<(u32, u64)>,
    pub wm_base_version: u32,
    /// globals left out of the registry (by interface name)
    pub omit: Vec<&'static str>,
    /// advertise `zwlr_layer_shell_v1` (sway, KWin, Hyprland: the picture-in-picture overlay)
    pub layer_shell: bool,
    /// advertise a `wl_seat` with a touchscreen (`Cmd::Touch` sends the `wl_touch` events)
    pub touch: bool,
}

pub fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            dmabuf: true,
            presentation: true,
            fractional: Some(120),
            idle_inhibit: true,
            alpha_modifier: true,
            output: Some((1080, 2340, 60_000)),
            auto_configure: Some((1080, 2340)),
            auto_frame: None,
            auto_release: false,
            dmabuf_formats: vec![(fourcc(b"AB24"), 0), (fourcc(b"AB24"), MOD_INVALID), (fourcc(b"XB24"), 0), (fourcc(b"AR24"), 0)],
            wm_base_version: 6,
            omit: vec![],
            layer_shell: false,
            touch: false,
        }
    }
}

impl Opts {
    /// What the Rubisco compositor offers today (rbcomposite on wlroots): no presentation, no idle inhibit, no alpha
    /// modifier.
    pub fn rubisco_today() -> Opts {
        Opts { presentation: false, idle_inhibit: false, alpha_modifier: false, ..Opts::default() }
    }
}

#[derive(Debug)]
pub enum Cmd {
    /// a new configure for toplevel number `top` (creation order)
    Configure { top: usize, w: i32, h: i32, states: Vec<u32> },
    Close { top: usize },
    /// fire the frame callbacks of every surface
    FrameDone,
    /// fire presentation feedback (`presented`) of every surface; `discard` = `discarded` instead
    Present { discard: bool },
    /// `zwlr_layer_surface_v1.closed` for layer surface number `layer` (creation order)
    LayerClosed { layer: usize },
    Release(u32),
    ReleaseAll,
    Scale(u32),
    Ping,
    /// close the client's socket (a compositor crash); the listener stays
    DropClient,
    OutputMode(i32, i32, i32),
    /// accept connections and close them at once while true (a compositor that is starting or crashing)
    Refuse(bool),
    /// a fatal protocol error towards the client, then close
    Fail,
    Stop,
    /// a `wl_touch` event on the surface of toplevel number `top` (creation order); needs `Opts::touch`
    Touch { top: usize, ev: TouchEv },
}

/// What a touchscreen says (`wl_touch`): positions in surface-local logical pixels.
#[derive(Clone, Copy, Debug)]
pub enum TouchEv {
    Down { id: i32, x: f64, y: f64 },
    Motion { id: i32, x: f64, y: f64 },
    Up { id: i32 },
    Frame,
    Cancel,
}

#[derive(Clone, Debug, Default)]
pub struct TopView {
    pub xdg: u32,
    pub surface: u32,
    pub title: String,
    pub app_id: String,
    pub alive: bool,
    pub configured: bool,
    pub acked: u32,
    pub sent_serial: u32,
    pub geometry: Option<(i32, i32, i32, i32)>,
    pub mapped: bool,
    pub min_size: Option<(i32, i32)>,
    pub max_size: Option<(i32, i32)>,
}

/// A `zwlr_layer_surface_v1` as the fake saw it.
#[derive(Clone, Debug, Default)]
pub struct LayerView {
    pub surface: u32,
    pub namespace: String,
    pub layer: u32,
    pub anchor: u32,
    pub size: (u32, u32),
    pub margin: (i32, i32, i32, i32),
    pub keyboard: u32,
    pub configured: bool,
    pub alive: bool,
    pub sent_serial: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SurfView {
    pub id: u32,
    pub role: String,
    pub parent: Option<u32>,
    /// stacking list of the surface's subsurfaces, bottom to top (the surface itself is not in it)
    pub children: Vec<u32>,
    pub position: (i32, i32),
    pub buffer: Option<u32>,
    pub dst: Option<(i32, i32)>,
    pub src: Option<(f64, f64, f64, f64)>,
    pub transform: i32,
    pub opaque: Vec<(i32, i32, i32, i32)>,
    pub alpha: Option<u32>,
    pub commits: u64,
    pub inhibited: bool,
    pub pending_frames: usize,
    pub pending_feedbacks: usize,
}

#[derive(Clone, Debug, Default)]
pub struct PlaneView {
    pub dev: u64,
    pub ino: u64,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
    pub size: i64,
}

#[derive(Clone, Debug, Default)]
pub struct BufView {
    pub id: u32,
    pub kind: String,
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub planes: Vec<PlaneView>,
    /// first four bytes of a shm buffer at its offset
    pub pixel: Option<u32>,
    pub alive: bool,
    /// replaced/unmapped and waiting for `Cmd::Release`
    pub releasable: bool,
    pub releases_sent: u32,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub connections: u32,
    pub connected: bool,
    pub log: Vec<String>,
    pub errors: Vec<String>,
    pub globals: Vec<String>,
    pub toplevels: Vec<TopView>,
    pub layers: Vec<LayerView>,
    pub surfaces: BTreeMap<u32, SurfView>,
    pub buffers: BTreeMap<u32, BufView>,
    pub pongs: u32,
    pub objects: usize,
    pub frames_fired: u64,
    pub presented_sent: u64,
}

impl View {
    /// Request names in order, `iface.name`.
    pub fn requests(&self) -> Vec<String> {
        self.log
            .iter()
            .map(|l| {
                let (head, rest) = l.split_once('.').unwrap();
                format!("{}.{}", head.split('#').next().unwrap(), rest.split('(').next().unwrap())
            })
            .collect()
    }
    pub fn count(&self, what: &str) -> usize {
        self.requests().iter().filter(|r| *r == what).count()
    }
    pub fn top(&self) -> &TopView {
        self.toplevels.iter().rev().find(|t| t.alive).expect("a live toplevel")
    }
    /// The live subsurfaces of the surface `parent`, bottom to top, as views.
    pub fn subs_of(&self, parent: u32) -> Vec<&SurfView> {
        self.surfaces[&parent].children.iter().filter_map(|c| self.surfaces.get(c)).collect()
    }
}

struct Shared {
    view: Mutex<View>,
    cv: Condvar,
}

pub struct Fake {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    wake: OwnedFd,
    join: Option<JoinHandle<()>>,
    pub dir: PathBuf,
    pub socket: PathBuf,
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A private runtime directory: tests never look at `$XDG_RUNTIME_DIR` / `$WAYLAND_DISPLAY`.
pub fn private_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("rbwl-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&d).unwrap();
    d
}

impl Fake {
    pub fn start(opts: Opts) -> Fake {
        Fake::start_in(opts, private_dir())
    }

    pub fn start_in(opts: Opts, dir: PathBuf) -> Fake {
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("wayland-test");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let shared = Arc::new(Shared { view: Mutex::new(View::default()), cv: Condvar::new() });
        let (tx, rx) = channel();
        let mut p = [0i32; 2];
        // SAFETY: pipe2 fills two fresh descriptors.
        unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
        // SAFETY: fresh descriptors we own.
        let (wr, ww) = unsafe { (std::os::fd::FromRawFd::from_raw_fd(p[0]), std::os::fd::FromRawFd::from_raw_fd(p[1])) };
        let s2 = shared.clone();
        let join = std::thread::Builder::new().name("fake-compositor".into()).spawn(move || Server::new(opts, listener, s2, rx, wr).run()).unwrap();
        Fake { shared, tx, wake: ww, join: Some(join), dir, socket }
    }

    pub fn send(&self, c: Cmd) {
        self.tx.send(c).unwrap();
        let one = [1u8];
        // SAFETY: one byte into our pipe.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), 1) };
    }

    pub fn view(&self) -> View {
        self.shared.view.lock().unwrap().clone()
    }

    /// Waits until `f(view)` holds (or the timeout). Returns whether it held.
    pub fn wait(&self, timeout: Duration, f: impl Fn(&View) -> bool) -> bool {
        let end = Instant::now() + timeout;
        let mut g = self.shared.view.lock().unwrap();
        loop {
            if f(&g) {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self.shared.cv.wait_timeout(g, left).unwrap().0;
        }
    }

    pub fn wait_ok(&self, what: &str, f: impl Fn(&View) -> bool) -> View {
        if !self.wait(Duration::from_secs(5), &f) {
            let v = self.view();
            panic!("timed out waiting for {what}\nerrors: {:?}\nlog tail: {:#?}", v.errors, &v.log[v.log.len().saturating_sub(40)..]);
        }
        self.view()
    }

    pub fn errors(&self) -> Vec<String> {
        self.view().errors
    }

    pub fn stop(&mut self) {
        self.send(Cmd::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ---- the server ---------------------------------------------------------------------------------------------

struct Server {
    opts: Opts,
    listener: UnixListener,
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    wake: OwnedFd,
    client: Option<Client>,
    connections: u32,
    last_view_connections: u32,
    log: Vec<String>,
    errors: Vec<String>,
    scale: Option<u32>,
    refuse: bool,
}

fn name_of(iface: &Interface, op: u16, ev: bool) -> &'static str {
    (if ev { iface.events } else { iface.requests })[op as usize].name
}

impl Server {
    fn new(opts: Opts, listener: UnixListener, shared: Arc<Shared>, rx: Receiver<Cmd>, wake: OwnedFd) -> Server {
        let scale = opts.fractional;
        Server { opts, listener, shared, rx, wake, client: None, connections: 0, last_view_connections: 0, log: vec![], errors: vec![], scale, refuse: false }
    }

    fn run(mut self) {
        let mut next_frame = Instant::now();
        loop {
            // accept
            if self.client.is_none() {
                if let Ok((s, _)) = self.listener.accept() {
                    if self.refuse {
                        drop(s);
                    } else {
                        self.connections += 1;
                        self.client = Some(Client::new(s, &self.opts, self.scale));
                    }
                }
            }
            let mut fds = vec![
                libc::pollfd { fd: self.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            if let Some(c) = &self.client {
                let mut ev = libc::POLLIN;
                if c.t.pending_out() > 0 {
                    ev |= libc::POLLOUT;
                }
                fds.push(libc::pollfd { fd: c.t.raw_fd(), events: ev, revents: 0 });
            }
            let timeout = match self.opts.auto_frame {
                Some(d) if self.client.is_some() => next_frame.saturating_duration_since(Instant::now()).min(d).as_millis() as i32 + 1,
                _ => 200,
            };
            // SAFETY: valid pollfd array.
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if fds[0].revents != 0 {
                let mut b = [0u8; 64];
                // SAFETY: drain a pipe.
                unsafe { libc::read(self.wake.as_raw_fd(), b.as_mut_ptr().cast(), 64) };
            }
            while let Ok(cmd) = self.rx.try_recv() {
                if matches!(cmd, Cmd::Stop) {
                    self.publish();
                    return;
                }
                self.command(cmd);
            }
            if let Some(c) = &mut self.client {
                c.flush();
                let mut alive = true;
                if fds.len() > 2 && fds[2].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    alive = c.readable();
                }
                self.log.append(&mut c.log);
                self.errors.append(&mut c.errors);
                if !alive || c.dead && c.t.pending_out() == 0 {
                    self.client = None;
                }
            }
            if let Some(d) = self.opts.auto_frame {
                if Instant::now() >= next_frame {
                    next_frame = Instant::now() + d;
                    if let Some(c) = &mut self.client {
                        c.frame_done();
                        c.present(false);
                        c.flush();
                    }
                }
            }
            self.publish();
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::DropClient => {
                self.client = None;
                return;
            }
            Cmd::Scale(s) => self.scale = Some(s),
            Cmd::Refuse(b) => {
                self.refuse = b;
                return;
            }
            Cmd::Fail => {
                if let Some(c) = &mut self.client {
                    c.fail(1, 3, "injected failure");
                    c.flush();
                }
                self.client = None;
                return;
            }
            _ => {}
        }
        if let Some(c) = &mut self.client {
            c.command(cmd);
            c.flush();
        }
    }

    fn publish(&mut self) {
        let mut v = View::default();
        v.log = self.log.clone();
        v.errors = self.errors.clone();
        v.connections = self.connections;
        v.connected = self.client.is_some();
        if let Some(c) = &self.client {
            c.fill_view(&mut v);
        }
        *self.shared.view.lock().unwrap() = v;
        self.last_view_connections = self.connections;
        self.shared.cv.notify_all();
    }
}

// ---- one client -----------------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct SState {
    /// `None`: no attach since the last commit; `Some(None)`: attach null
    attach: Option<Option<u32>>,
    transform: i32,
    vp_src: Option<(i32, i32, i32, i32)>,
    vp_dst: Option<(i32, i32)>,
    opaque: Vec<(i32, i32, i32, i32)>,
    alpha: Option<u32>,
    frames: Vec<u32>,
    feedbacks: Vec<u32>,
}

impl SState {
    fn merge(&mut self, later: SState) {
        let attach = later.attach.or(self.attach);
        let mut frames = std::mem::take(&mut self.frames);
        frames.extend(later.frames.iter());
        let mut fbs = std::mem::take(&mut self.feedbacks);
        fbs.extend(later.feedbacks.iter());
        *self = later;
        self.attach = attach;
        self.frames = frames;
        self.feedbacks = fbs;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    None,
    Sub,
    Toplevel,
    Layer,
}

struct Surf {
    role: Role,
    version: u32,
    parent: Option<u32>,
    sync: bool,
    pending: SState,
    cached: Option<SState>,
    cur: SState,
    cur_buffer: Option<u32>,
    /// stacking list incl. 0 for the surface itself
    pend_children: Vec<u32>,
    cur_children: Vec<u32>,
    pend_pos: (i32, i32),
    cur_pos: (i32, i32),
    frame_waiting: Vec<u32>,
    fb_waiting: Vec<u32>,
    xdg: Option<u32>,
    viewport: Option<u32>,
    fractional: Option<u32>,
    alpha_obj: Option<u32>,
    inhibitors: Vec<u32>,
    ever_attached: bool,
    commits: u64,
    subsurface: Option<u32>,
}

enum Kind {
    Display,
    Registry,
    Callback,
    Compositor,
    Subcompositor,
    Shm,
    ShmPool { fd: OwnedFd, size: i32 },
    Buffer(u32),
    Surface,
    Region(Vec<(i32, i32, i32, i32)>),
    Subsurface { surface: u32 },
    WmBase,
    XdgSurface { surface: u32, top: Option<u32>, configured: bool, serials: Vec<u32>, acked: Option<u32> },
    Toplevel { xdg: u32, index: usize },
    Viewporter,
    Viewport { surface: u32 },
    Presentation,
    Feedback { surface: u32 },
    Dmabuf,
    Params { planes: BTreeMap<u32, (OwnedFd, u32, u32, u64)>, used: bool },
    Fractional,
    FractionalScale { surface: u32 },
    IdleManager,
    Inhibitor { surface: u32 },
    AlphaManager,
    AlphaSurface { surface: u32 },
    Output,
    LayerShell,
    LayerSurface { surface: u32, index: usize },
    Seat,
    Touch,
}

struct SObj {
    iface: &'static Interface,
    version: u32,
    kind: Kind,
}

struct BufInfo {
    view: BufView,
    #[allow(dead_code)]
    keep: Vec<OwnedFd>,
}

struct Client {
    t: Transport,
    opts: Opts,
    objs: HashMap<u32, SObj>,
    surfaces: BTreeMap<u32, Surf>,
    bufs: BTreeMap<u32, BufInfo>,
    tops: Vec<TopView>,
    layers: Vec<LayerView>,
    top_ids: Vec<u32>,
    serial: u32,
    dead: bool,
    log: Vec<String>,
    errors: Vec<String>,
    globals: Vec<(u32, &'static str, u32)>,
    next_server_id: u32,
    scale: Option<u32>,
    pongs: u32,
    frames_fired: u64,
    presented_sent: u64,
    shm_formats: Vec<u32>,
    mods: HashSet<(u32, u64)>,
}

fn fmt_val(v: &Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::Uint(u) => u.to_string(),
        Value::Fixed(f) => format!("{}", wire::from_fixed(*f)),
        Value::Str(Some(s)) => format!("{s:?}"),
        Value::Str(None) => "null".into(),
        Value::Array(a) => format!("array[{}]", a.len()),
        Value::Fd(_) => "fd".into(),
        Value::Object(o) => format!("#{o}"),
        Value::NewId(o) => format!("new#{o}"),
        Value::NewIdDyn { interface, version, id } => format!("{interface}@{version}=#{id}"),
    }
}

impl Client {
    fn new(s: UnixStream, opts: &Opts, scale: Option<u32>) -> Client {
        let mut globals: Vec<(u32, &'static str, u32)> = vec![];
        let omit = opts.omit.clone();
        let mut add = |n: &'static str, v: u32| {
            if !omit.contains(&n) {
                globals.push((globals.len() as u32 + 1, n, v))
            }
        };
        add("wl_compositor", 6);
        add("wl_subcompositor", 1);
        add("wl_shm", 1);
        add("xdg_wm_base", opts.wm_base_version);
        add("wp_viewporter", 1);
        if opts.dmabuf {
            add("zwp_linux_dmabuf_v1", 4);
        }
        if opts.presentation {
            add("wp_presentation", 1);
        }
        if opts.fractional.is_some() {
            add("wp_fractional_scale_manager_v1", 1);
        }
        if opts.idle_inhibit {
            add("zwp_idle_inhibit_manager_v1", 1);
        }
        if opts.alpha_modifier {
            add("wp_alpha_modifier_v1", 1);
        }
        if opts.output.is_some() {
            add("wl_output", 4);
        }
        if opts.layer_shell {
            add("zwlr_layer_shell_v1", 4);
        }
        if opts.touch {
            add("wl_seat", 7);
        }
        let mut objs = HashMap::new();
        objs.insert(1, SObj { iface: &proto::wl_display::INTERFACE, version: 1, kind: Kind::Display });
        let mods: HashSet<(u32, u64)> = opts.dmabuf_formats.iter().cloned().collect();
        Client {
            t: Transport::new(s).unwrap(),
            opts: opts.clone(),
            objs,
            surfaces: BTreeMap::new(),
            bufs: BTreeMap::new(),
            tops: vec![],
            layers: vec![],
            top_ids: vec![],
            serial: 100,
            dead: false,
            log: vec![],
            errors: vec![],
            globals,
            next_server_id: wire_server_base(),
            scale,
            pongs: 0,
            frames_fired: 0,
            presented_sent: 0,
            shm_formats: vec![0, 1, fourcc(b"AB24")],
            mods,
        }
    }

    fn flush(&mut self) {
        let _ = self.t.flush();
    }

    fn send_event(&mut self, obj: u32, op: u16, args: Vec<Value>) {
        if let Ok(m) = wire::encode(obj, op, args) {
            self.t.queue(m);
        }
    }

    fn fail(&mut self, obj: u32, code: u32, msg: &str) {
        if self.dead {
            return;
        }
        self.errors.push(format!("object {obj}: error {code}: {msg}"));
        self.send_event(1, proto::wl_display::ev::ERROR, vec![Value::Object(obj), Value::Uint(code), Value::str(msg)]);
        self.dead = true;
    }

    fn delete_id(&mut self, id: u32) {
        self.objs.remove(&id);
        if id < wire_server_base() {
            self.send_event(1, proto::wl_display::ev::DELETE_ID, vec![Value::Uint(id)]);
        }
    }

    /// Reads and handles requests. false: the peer is gone.
    fn readable(&mut self) -> bool {
        let n = self.t.fill().unwrap_or(0);
        loop {
            if self.dead {
                break;
            }
            match self.t.next_raw() {
                Ok(Some(raw)) => self.handle(raw),
                Ok(None) => break,
                Err(e) => {
                    self.fail(1, 1, &format!("bad framing: {e}"));
                    break;
                }
            }
        }
        let _ = n;
        !self.t.is_eof()
    }

    fn handle(&mut self, raw: wire::Raw) {
        let Some(o) = self.objs.get(&raw.object) else {
            self.fail(1, proto::wl_display::error::INVALID_OBJECT, &format!("invalid object {}", raw.object));
            return;
        };
        let iface = o.iface;
        let version = o.version;
        let Some(desc) = iface.requests.get(raw.opcode as usize) else {
            self.fail(raw.object, proto::wl_display::error::INVALID_METHOD, &format!("{} has no request {}", iface.name, raw.opcode));
            return;
        };
        if desc.since > version {
            self.fail(raw.object, proto::wl_display::error::INVALID_METHOD, &format!("{}.{} needs version {}", iface.name, desc.name, desc.since));
            return;
        }
        let args = match wire::decode(desc, &raw.body, &mut self.t.in_fds) {
            Ok(a) => a,
            Err(e) => {
                self.fail(raw.object, proto::wl_display::error::INVALID_METHOD, &format!("{}.{}: {e}", iface.name, desc.name));
                return;
            }
        };
        // every object argument must exist (and be of the right interface); new ids must be free
        for (a, v) in desc.args.iter().zip(&args) {
            match (a, v) {
                (Arg::Object(want) | Arg::ObjectNull(want), Value::Object(id)) if *id != 0 => match self.objs.get(id) {
                    None => return self.fail(raw.object, proto::wl_display::error::INVALID_OBJECT, &format!("{}.{}: object {id} does not exist", iface.name, desc.name)),
                    Some(t) => {
                        if want.is_some_and(|w| w != t.iface.name) {
                            return self.fail(raw.object, proto::wl_display::error::INVALID_OBJECT, &format!("{}.{}: object {id} is a {}", iface.name, desc.name, t.iface.name));
                        }
                    }
                },
                (Arg::NewId(_), Value::NewId(id)) | (Arg::NewId(_), Value::NewIdDyn { id, .. }) => {
                    if self.objs.contains_key(id) || *id == 0 || *id >= wire_server_base() {
                        return self.fail(raw.object, proto::wl_display::error::INVALID_OBJECT, &format!("{}.{}: new id {id} is in use", iface.name, desc.name));
                    }
                }
                _ => {}
            }
        }
        self.log.push(format!("{}#{}.{}({})", iface.name, raw.object, desc.name, args.iter().map(fmt_val).collect::<Vec<_>>().join(", ")));
        self.dispatch(raw.object, iface, desc, args);
        if desc.destructor && !self.dead {
            // the object's own state was handled in dispatch; free the id for the client
            self.delete_id(raw.object);
        }
    }

    fn new_obj(&mut self, id: u32, iface: &'static Interface, version: u32, kind: Kind) {
        self.objs.insert(id, SObj { iface, version, kind });
    }

    fn dispatch(&mut self, obj: u32, iface: &'static Interface, desc: &'static MsgDesc, mut args: Vec<Value>) {
        use proto::*;
        let name = desc.name;
        let ver = self.objs[&obj].version;
        let u = |a: &Vec<Value>, i: usize| a[i].as_u32().unwrap_or(0);
        let i = |a: &Vec<Value>, i: usize| a[i].as_i32().unwrap_or(0);
        match (iface.name, name) {
            ("wl_display", "sync") => {
                let cb = u(&args, 0);
                self.send_event(cb, wl_callback::ev::DONE, vec![Value::Uint(self.serial)]);
                // the callback is born and dies here: no object kept; the id is released
                self.send_event(1, wl_display::ev::DELETE_ID, vec![Value::Uint(cb)]);
            }
            ("wl_display", "get_registry") => {
                let id = u(&args, 0);
                self.new_obj(id, &wl_registry::INTERFACE, 1, Kind::Registry);
                for (n, name, v) in self.globals.clone() {
                    self.send_event(id, wl_registry::ev::GLOBAL, vec![Value::Uint(n), Value::str(name), Value::Uint(v)]);
                }
            }
            ("wl_registry", "bind") => {
                let Value::NewIdDyn { interface, version, id } = args.remove(1) else { return };
                let n = u(&args, 0);
                let Some((_, gname, gver)) = self.globals.iter().find(|g| g.0 == n).cloned() else {
                    return self.fail(obj, wl_display::error::INVALID_OBJECT, "bind of an unknown global");
                };
                if gname != interface || version > gver || version == 0 {
                    return self.fail(obj, wl_display::error::INVALID_OBJECT, &format!("bad bind {interface}@{version}, global is {gname}@{gver}"));
                }
                self.bind(id, gname, version);
            }
            ("wl_callback", _) => {}
            ("wl_compositor", "create_surface") => {
                let id = u(&args, 0);
                self.new_obj(id, &wl_surface::INTERFACE, ver, Kind::Surface);
                self.surfaces.insert(
                    id,
                    Surf {
                        role: Role::None,
                        version: ver,
                        parent: None,
                        sync: true,
                        pending: SState::default(),
                        cached: None,
                        cur: SState::default(),
                        cur_buffer: None,
                        pend_children: vec![0],
                        cur_children: vec![0],
                        pend_pos: (0, 0),
                        cur_pos: (0, 0),
                        frame_waiting: vec![],
                        fb_waiting: vec![],
                        xdg: None,
                        viewport: None,
                        fractional: None,
                        alpha_obj: None,
                        inhibitors: vec![],
                        ever_attached: false,
                        commits: 0,
                        subsurface: None,
                    },
                );
            }
            ("wl_compositor", "create_region") => self.new_obj(u(&args, 0), &wl_region::INTERFACE, 1, Kind::Region(vec![])),
            ("wl_region", "add") => {
                let r = (i(&args, 0), i(&args, 1), i(&args, 2), i(&args, 3));
                if let Some(SObj { kind: Kind::Region(v), .. }) = self.objs.get_mut(&obj) {
                    v.push(r);
                }
            }
            ("wl_region", "subtract") | ("wl_region", "destroy") => {}
            ("wl_subcompositor", "get_subsurface") => {
                let (id, s, p) = (u(&args, 0), u(&args, 1), u(&args, 2));
                if s == p {
                    return self.fail(obj, wl_subcompositor::error::BAD_SURFACE, "a surface cannot be its own parent");
                }
                if self.surfaces[&s].role != Role::None {
                    return self.fail(obj, wl_subcompositor::error::BAD_SURFACE, "the surface already has a role");
                }
                // no cycles: p must not be a descendant of s
                let mut cur = Some(p);
                while let Some(c) = cur {
                    if c == s {
                        return self.fail(obj, wl_subcompositor::error::BAD_PARENT, "parent is a descendant of the surface");
                    }
                    cur = self.surfaces.get(&c).and_then(|x| x.parent);
                }
                self.new_obj(id, &wl_subsurface::INTERFACE, ver, Kind::Subsurface { surface: s });
                let sf = self.surfaces.get_mut(&s).unwrap();
                sf.role = Role::Sub;
                sf.parent = Some(p);
                sf.subsurface = Some(id);
                let par = self.surfaces.get_mut(&p).unwrap();
                par.pend_children.push(s);
            }
            ("wl_subsurface", "destroy") => {
                let Kind::Subsurface { surface } = self.objs[&obj].kind else { return };
                self.detach_sub(surface);
            }
            ("wl_subsurface", "set_position") => {
                let Kind::Subsurface { surface } = self.objs[&obj].kind else { return };
                self.surfaces.get_mut(&surface).unwrap().pend_pos = (i(&args, 0), i(&args, 1));
            }
            ("wl_subsurface", "place_above") | ("wl_subsurface", "place_below") => {
                let Kind::Subsurface { surface } = self.objs[&obj].kind else { return };
                let sib = u(&args, 0);
                let parent = self.surfaces[&surface].parent.unwrap();
                let list = &self.surfaces[&parent].pend_children;
                let valid = sib == parent && list.contains(&0) || list.contains(&sib) && sib != surface;
                if !valid {
                    return self.fail(obj, wl_subsurface::error::BAD_SURFACE, "the sibling is not a sibling or the parent");
                }
                let par = self.surfaces.get_mut(&parent).unwrap();
                par.pend_children.retain(|x| *x != surface);
                let target = if sib == parent { 0 } else { sib };
                let at = par.pend_children.iter().position(|x| *x == target).unwrap();
                par.pend_children.insert(if name == "place_above" { at + 1 } else { at }, surface);
            }
            ("wl_subsurface", "set_sync") => {
                let Kind::Subsurface { surface } = self.objs[&obj].kind else { return };
                self.surfaces.get_mut(&surface).unwrap().sync = true;
            }
            ("wl_subsurface", "set_desync") => {
                let Kind::Subsurface { surface } = self.objs[&obj].kind else { return };
                self.surfaces.get_mut(&surface).unwrap().sync = false;
            }
            ("wl_shm", "create_pool") => {
                let (id, size) = (u(&args, 0), i(&args, 2));
                let Value::Fd(fd) = args.remove(1) else { return };
                if size <= 0 {
                    return self.fail(obj, wl_shm::error::INVALID_STRIDE, "pool size must be positive");
                }
                self.new_obj(id, &wl_shm_pool::INTERFACE, ver, Kind::ShmPool { fd, size });
            }
            ("wl_shm_pool", "create_buffer") => {
                let (id, off, w, h, stride, fmt) = (u(&args, 0), i(&args, 1), i(&args, 2), i(&args, 3), i(&args, 4), u(&args, 5));
                let SObj { kind: Kind::ShmPool { fd, size }, .. } = &self.objs[&obj] else { return };
                let (size, dup) = (*size, fd.try_clone().unwrap());
                if !self.shm_formats.contains(&fmt) {
                    return self.fail(obj, wl_shm::error::INVALID_FORMAT, &format!("format {fmt:#x} not offered"));
                }
                if off < 0 || w <= 0 || h <= 0 || stride < w * 4 || (off as i64 + stride as i64 * h as i64) > size as i64 {
                    return self.fail(obj, wl_shm::error::INVALID_STRIDE, "invalid buffer geometry for the pool");
                }
                let mut px = [0u8; 4];
                // SAFETY: pread of 4 bytes into a local buffer from our dup'd fd.
                let n = unsafe { libc::pread(dup.as_raw_fd(), px.as_mut_ptr().cast(), 4, off as i64) };
                let pixel = (n == 4).then(|| u32::from_le_bytes(px));
                self.new_obj(id, &wl_buffer::INTERFACE, 1, Kind::Buffer(id));
                let view = BufView { id, kind: "shm".into(), width: w, height: h, format: fmt, planes: vec![], pixel, alive: true, ..Default::default() };
                self.bufs.insert(id, BufInfo { view, keep: vec![dup] });
            }
            ("wl_shm_pool", "destroy") => {}
            ("wl_buffer", "destroy") => {
                if let Some(b) = self.bufs.get_mut(&obj) {
                    b.view.alive = false;
                }
            }
            ("wl_surface", _) => self.surface_request(obj, name, args),
            ("xdg_wm_base", "get_xdg_surface") => {
                let (id, s) = (u(&args, 0), u(&args, 1));
                let sf = &self.surfaces[&s];
                if sf.role != Role::None || sf.xdg.is_some() {
                    return self.fail(obj, xdg_wm_base::error::ROLE, "the surface already has a role");
                }
                if sf.ever_attached || sf.pending.attach.is_some() {
                    return self.fail(obj, xdg_wm_base::error::INVALID_SURFACE_STATE, "the surface has a buffer");
                }
                self.new_obj(id, &xdg_surface::INTERFACE, ver, Kind::XdgSurface { surface: s, top: None, configured: false, serials: vec![], acked: None });
                self.surfaces.get_mut(&s).unwrap().xdg = Some(id);
            }
            ("xdg_wm_base", "pong") => self.pongs += 1,
            ("xdg_wm_base", "destroy") => {
                if self.objs.values().any(|o| matches!(o.kind, Kind::XdgSurface { .. })) {
                    self.fail(obj, xdg_wm_base::error::DEFUNCT_SURFACES, "xdg_wm_base destroyed with live xdg_surfaces");
                }
            }
            ("xdg_surface", "get_toplevel") => {
                let id = u(&args, 0);
                let SObj { kind: Kind::XdgSurface { surface, top, .. }, .. } = &self.objs[&obj] else { return };
                if top.is_some() {
                    return self.fail(obj, xdg_surface::error::ALREADY_CONSTRUCTED, "already has a toplevel");
                }
                let s = *surface;
                let index = self.tops.len();
                self.tops.push(TopView { xdg: obj, surface: s, alive: true, ..Default::default() });
                self.top_ids.push(id);
                self.new_obj(id, &xdg_toplevel::INTERFACE, ver, Kind::Toplevel { xdg: obj, index });
                if let Some(SObj { kind: Kind::XdgSurface { top, .. }, .. }) = self.objs.get_mut(&obj) {
                    *top = Some(id);
                }
                self.surfaces.get_mut(&s).unwrap().role = Role::Toplevel;
            }
            ("xdg_surface", "ack_configure") => {
                let serial = u(&args, 0);
                let Some(SObj { kind: Kind::XdgSurface { serials, acked, configured, top, .. }, .. }) = self.objs.get_mut(&obj) else { return };
                if let Some(pos) = serials.iter().position(|s| *s == serial) {
                    serials.drain(..=pos);
                    *acked = Some(serial);
                    *configured = true;
                    let top = *top;
                    if let Some(t) = top.and_then(|t| self.tops.iter_mut().find(|v| v.xdg == obj && v.alive).map(|v| (t, v))) {
                        t.1.acked = serial;
                        t.1.configured = true;
                    }
                } else {
                    self.fail(obj, xdg_surface::error::INVALID_SERIAL, &format!("serial {serial} was never sent (or already acked)"));
                }
            }
            ("xdg_surface", "set_window_geometry") => {
                let (x, y, w, h) = (i(&args, 0), i(&args, 1), i(&args, 2), i(&args, 3));
                if w <= 0 || h <= 0 {
                    return self.fail(obj, xdg_surface::error::INVALID_SIZE, "window geometry must be positive");
                }
                if let Some(t) = self.tops.iter_mut().find(|v| v.xdg == obj && v.alive) {
                    t.geometry = Some((x, y, w, h));
                }
            }
            ("xdg_surface", "destroy") => {
                let SObj { kind: Kind::XdgSurface { surface, top, .. }, .. } = &self.objs[&obj] else { return };
                let (s, top) = (*surface, *top);
                if top.is_some_and(|t| self.objs.contains_key(&t)) {
                    return self.fail(obj, xdg_surface::error::DEFUNCT_ROLE_OBJECT, "xdg_surface destroyed before its role object");
                }
                if let Some(sf) = self.surfaces.get_mut(&s) {
                    sf.xdg = None;
                }
            }
            ("xdg_toplevel", "set_title") => {
                let Kind::Toplevel { index, .. } = self.objs[&obj].kind else { return };
                self.tops[index].title = args[0].as_str().unwrap().to_string();
            }
            ("xdg_toplevel", "set_app_id") => {
                let Kind::Toplevel { index, .. } = self.objs[&obj].kind else { return };
                self.tops[index].app_id = args[0].as_str().unwrap().to_string();
            }
            ("xdg_toplevel", "destroy") => {
                let Kind::Toplevel { index, xdg } = self.objs[&obj].kind else { return };
                self.tops[index].alive = false;
                self.tops[index].mapped = false;
                if let Some(SObj { kind: Kind::XdgSurface { top, .. }, .. }) = self.objs.get_mut(&xdg) {
                    *top = None;
                }
                let s = self.tops[index].surface;
                if let Some(sf) = self.surfaces.get_mut(&s) {
                    // the surface is unmapped
                    sf.cur_buffer = None;
                }
            }
            ("xdg_toplevel", "set_min_size") => {
                let Kind::Toplevel { index, .. } = self.objs[&obj].kind else { return };
                self.tops[index].min_size = Some((i(&args, 0), i(&args, 1)));
            }
            ("xdg_toplevel", "set_max_size") => {
                let Kind::Toplevel { index, .. } = self.objs[&obj].kind else { return };
                self.tops[index].max_size = Some((i(&args, 0), i(&args, 1)));
            }
            ("xdg_toplevel", _) => {}
            ("zwlr_layer_shell_v1", "get_layer_surface") => {
                let (id, s, layer) = (u(&args, 0), u(&args, 1), u(&args, 3));
                let ns = args[4].as_str().unwrap_or("").to_string();
                let sf = &self.surfaces[&s];
                if sf.role != Role::None || sf.xdg.is_some() {
                    return self.fail(obj, zwlr_layer_shell_v1::error::ROLE, "the surface already has a role");
                }
                if sf.ever_attached || sf.pending.attach.is_some() {
                    return self.fail(obj, zwlr_layer_shell_v1::error::ALREADY_CONSTRUCTED, "the surface has a buffer");
                }
                if layer > 3 {
                    return self.fail(obj, zwlr_layer_shell_v1::error::INVALID_LAYER, "invalid layer");
                }
                let index = self.layers.len();
                self.layers.push(LayerView { surface: s, namespace: ns, layer, alive: true, ..Default::default() });
                self.new_obj(id, &zwlr_layer_surface_v1::INTERFACE, ver, Kind::LayerSurface { surface: s, index });
                self.surfaces.get_mut(&s).unwrap().role = Role::Layer;
            }
            ("zwlr_layer_shell_v1", _) => {}
            ("zwlr_layer_surface_v1", "set_size") => {
                let Kind::LayerSurface { index, .. } = self.objs[&obj].kind else { return };
                self.layers[index].size = (u(&args, 0), u(&args, 1));
            }
            ("zwlr_layer_surface_v1", "set_anchor") => {
                let Kind::LayerSurface { index, .. } = self.objs[&obj].kind else { return };
                self.layers[index].anchor = u(&args, 0);
            }
            ("zwlr_layer_surface_v1", "set_margin") => {
                let Kind::LayerSurface { index, .. } = self.objs[&obj].kind else { return };
                self.layers[index].margin = (i(&args, 0), i(&args, 1), i(&args, 2), i(&args, 3));
            }
            ("zwlr_layer_surface_v1", "set_keyboard_interactivity") => {
                let Kind::LayerSurface { index, .. } = self.objs[&obj].kind else { return };
                self.layers[index].keyboard = u(&args, 0);
            }
            ("zwlr_layer_surface_v1", "ack_configure") => {
                let Kind::LayerSurface { index, .. } = self.objs[&obj].kind else { return };
                if u(&args, 0) == self.layers[index].sent_serial {
                    self.layers[index].configured = true;
                } else {
                    self.fail(obj, zwlr_layer_surface_v1::error::INVALID_SURFACE_STATE, "unknown configure serial");
                }
            }
            ("zwlr_layer_surface_v1", "destroy") => {
                let Kind::LayerSurface { index, surface } = self.objs[&obj].kind else { return };
                self.layers[index].alive = false;
                if let Some(sf) = self.surfaces.get_mut(&surface) {
                    sf.cur_buffer = None;
                }
            }
            ("zwlr_layer_surface_v1", _) => {}
            ("wp_viewporter", "get_viewport") => {
                let (id, s) = (u(&args, 0), u(&args, 1));
                if self.surfaces[&s].viewport.is_some() {
                    return self.fail(obj, wp_viewporter::error::VIEWPORT_EXISTS, "the surface already has a viewport");
                }
                self.new_obj(id, &wp_viewport::INTERFACE, 1, Kind::Viewport { surface: s });
                self.surfaces.get_mut(&s).unwrap().viewport = Some(id);
            }
            ("wp_viewporter", "destroy") => {}
            ("wp_viewport", "set_source") => {
                let Kind::Viewport { surface } = self.objs[&obj].kind else { return };
                let (x, y, w, h) = (i(&args, 0), i(&args, 1), i(&args, 2), i(&args, 3));
                let sf = self.surfaces.get_mut(&surface).unwrap();
                if (x, y, w, h) == (-256, -256, -256, -256) {
                    sf.pending.vp_src = None;
                } else if w <= 0 || h <= 0 || x < 0 || y < 0 {
                    return self.fail(obj, wp_viewport::error::BAD_VALUE, "bad viewport source rectangle");
                } else {
                    sf.pending.vp_src = Some((x, y, w, h));
                }
            }
            ("wp_viewport", "set_destination") => {
                let Kind::Viewport { surface } = self.objs[&obj].kind else { return };
                let (w, h) = (i(&args, 0), i(&args, 1));
                let sf = self.surfaces.get_mut(&surface).unwrap();
                if (w, h) == (-1, -1) {
                    sf.pending.vp_dst = None;
                } else if w <= 0 || h <= 0 {
                    return self.fail(obj, wp_viewport::error::BAD_VALUE, "bad viewport destination");
                } else {
                    sf.pending.vp_dst = Some((w, h));
                }
            }
            ("wp_viewport", "destroy") => {
                let Kind::Viewport { surface } = self.objs[&obj].kind else { return };
                if let Some(sf) = self.surfaces.get_mut(&surface) {
                    sf.viewport = None;
                    sf.pending.vp_src = None;
                    sf.pending.vp_dst = None;
                }
            }
            ("wp_presentation", "feedback") => {
                let (s, id) = (u(&args, 0), u(&args, 1));
                self.new_obj(id, &wp_presentation_feedback::INTERFACE, 1, Kind::Feedback { surface: s });
                self.surfaces.get_mut(&s).unwrap().pending.feedbacks.push(id);
            }
            ("wp_presentation", "destroy") => {}
            ("zwp_linux_dmabuf_v1", "create_params") => self.new_obj(u(&args, 0), &zwp_linux_buffer_params_v1::INTERFACE, ver, Kind::Params { planes: BTreeMap::new(), used: false }),
            ("zwp_linux_dmabuf_v1", "destroy") => {}
            ("zwp_linux_buffer_params_v1", "add") => {
                let (idx, off, stride, hi, lo) = (u(&args, 1), u(&args, 2), u(&args, 3), u(&args, 4), u(&args, 5));
                let Value::Fd(fd) = args.remove(0) else { return };
                let Some(SObj { kind: Kind::Params { planes, used }, .. }) = self.objs.get_mut(&obj) else { return };
                if *used {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::ALREADY_USED, "params already used");
                }
                if idx >= 4 {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::PLANE_IDX, "plane index out of range");
                }
                if planes.contains_key(&idx) {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::PLANE_SET, "plane already set");
                }
                planes.insert(idx, (fd, off, stride, ((hi as u64) << 32) | lo as u64));
            }
            ("zwp_linux_buffer_params_v1", "create_immed") => {
                let (id, w, h, fmt, flags) = (u(&args, 0), i(&args, 1), i(&args, 2), u(&args, 3), u(&args, 4));
                let _ = flags;
                let Some(SObj { kind: Kind::Params { planes, used }, .. }) = self.objs.get_mut(&obj) else { return };
                if *used {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::ALREADY_USED, "params already used");
                }
                *used = true;
                let planes = std::mem::take(planes);
                if planes.is_empty() || planes.keys().enumerate().any(|(n, k)| n as u32 != *k) {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::INCOMPLETE, "planes are missing or not contiguous from 0");
                }
                if w <= 0 || h <= 0 {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::INVALID_DIMENSIONS, "bad dimensions");
                }
                let m0 = planes[&0].3;
                if !self.mods.contains(&(fmt, m0)) {
                    return self.fail(obj, zwp_linux_buffer_params_v1::error::INVALID_FORMAT, &format!("format {fmt:#x} modifier {m0:#x} was not advertised"));
                }
                let mut pv = vec![];
                let mut keep = vec![];
                for (_, (fd, off, stride, m)) in planes {
                    // SAFETY: fstat on a descriptor we own.
                    let st = unsafe {
                        let mut st: libc::stat = std::mem::zeroed();
                        libc::fstat(fd.as_raw_fd(), &mut st);
                        st
                    };
                    pv.push(PlaneView { dev: st.st_dev, ino: st.st_ino, offset: off, stride, modifier: m, size: st.st_size });
                    keep.push(fd);
                }
                self.new_obj(id, &wl_buffer::INTERFACE, 1, Kind::Buffer(id));
                let view = BufView { id, kind: "dmabuf".into(), width: w, height: h, format: fmt, planes: pv, alive: true, ..Default::default() };
                self.bufs.insert(id, BufInfo { view, keep });
            }
            ("zwp_linux_buffer_params_v1", "create") => self.fail(obj, zwp_linux_buffer_params_v1::error::INVALID_FORMAT, "async create is not implemented by the fake"),
            ("zwp_linux_buffer_params_v1", "destroy") => {}
            ("wp_fractional_scale_manager_v1", "get_fractional_scale") => {
                let (id, s) = (u(&args, 0), u(&args, 1));
                if self.surfaces[&s].fractional.is_some() {
                    return self.fail(obj, wp_fractional_scale_manager_v1::error::FRACTIONAL_SCALE_EXISTS, "already has a fractional scale object");
                }
                self.new_obj(id, &wp_fractional_scale_v1::INTERFACE, 1, Kind::FractionalScale { surface: s });
                self.surfaces.get_mut(&s).unwrap().fractional = Some(id);
                if let Some(sc) = self.scale {
                    self.send_event(id, wp_fractional_scale_v1::ev::PREFERRED_SCALE, vec![Value::Uint(sc)]);
                }
            }
            ("wp_fractional_scale_manager_v1", "destroy") => {}
            ("wp_fractional_scale_v1", "destroy") => {
                let Kind::FractionalScale { surface } = self.objs[&obj].kind else { return };
                if let Some(s) = self.surfaces.get_mut(&surface) {
                    s.fractional = None;
                }
            }
            ("zwp_idle_inhibit_manager_v1", "create_inhibitor") => {
                let (id, s) = (u(&args, 0), u(&args, 1));
                self.new_obj(id, &zwp_idle_inhibitor_v1::INTERFACE, 1, Kind::Inhibitor { surface: s });
                self.surfaces.get_mut(&s).unwrap().inhibitors.push(id);
            }
            ("zwp_idle_inhibit_manager_v1", "destroy") => {}
            ("zwp_idle_inhibitor_v1", "destroy") => {
                let Kind::Inhibitor { surface } = self.objs[&obj].kind else { return };
                if let Some(s) = self.surfaces.get_mut(&surface) {
                    s.inhibitors.retain(|x| *x != obj);
                }
            }
            ("wp_alpha_modifier_v1", "get_surface") => {
                let (id, s) = (u(&args, 0), u(&args, 1));
                if self.surfaces[&s].alpha_obj.is_some() {
                    return self.fail(obj, wp_alpha_modifier_v1::error::ALREADY_CONSTRUCTED, "already constructed");
                }
                self.new_obj(id, &wp_alpha_modifier_surface_v1::INTERFACE, 1, Kind::AlphaSurface { surface: s });
                self.surfaces.get_mut(&s).unwrap().alpha_obj = Some(id);
            }
            ("wp_alpha_modifier_v1", "destroy") => {}
            ("wp_alpha_modifier_surface_v1", "set_multiplier") => {
                let Kind::AlphaSurface { surface } = self.objs[&obj].kind else { return };
                self.surfaces.get_mut(&surface).unwrap().pending.alpha = Some(u(&args, 0));
            }
            ("wp_alpha_modifier_surface_v1", "destroy") => {
                let Kind::AlphaSurface { surface } = self.objs[&obj].kind else { return };
                if let Some(s) = self.surfaces.get_mut(&surface) {
                    s.alpha_obj = None;
                    s.pending.alpha = None;
                }
            }
            ("wl_output", "release") => {}
            ("wl_seat", "get_touch") => self.new_obj(u(&args, 0), &wl_touch::INTERFACE, ver, Kind::Touch),
            ("wl_touch", "release") => self.delete_id(obj),
            (i, n) => self.fail(obj, wl_display::error::IMPLEMENTATION, &format!("the fake does not implement {i}.{n}")),
        }
    }

    fn bind(&mut self, id: u32, name: &str, version: u32) {
        use proto::*;
        match name {
            "wl_compositor" => self.new_obj(id, &wl_compositor::INTERFACE, version, Kind::Compositor),
            "wl_subcompositor" => self.new_obj(id, &wl_subcompositor::INTERFACE, version, Kind::Subcompositor),
            "wl_shm" => {
                self.new_obj(id, &wl_shm::INTERFACE, version, Kind::Shm);
                for f in self.shm_formats.clone() {
                    self.send_event(id, wl_shm::ev::FORMAT, vec![Value::Uint(f)]);
                }
            }
            "xdg_wm_base" => self.new_obj(id, &xdg_wm_base::INTERFACE, version, Kind::WmBase),
            "wp_viewporter" => self.new_obj(id, &wp_viewporter::INTERFACE, version, Kind::Viewporter),
            "zwp_linux_dmabuf_v1" => {
                self.new_obj(id, &zwp_linux_dmabuf_v1::INTERFACE, version, Kind::Dmabuf);
                // a v3 client gets format + modifier events; a v4 client would only get feedback (not implemented)
                let mut seen = vec![];
                for (f, m) in self.opts.dmabuf_formats.clone() {
                    if !seen.contains(&f) {
                        seen.push(f);
                        self.send_event(id, zwp_linux_dmabuf_v1::ev::FORMAT, vec![Value::Uint(f)]);
                    }
                    self.send_event(id, zwp_linux_dmabuf_v1::ev::MODIFIER, vec![Value::Uint(f), Value::Uint((m >> 32) as u32), Value::Uint(m as u32)]);
                }
            }
            "wp_presentation" => {
                self.new_obj(id, &wp_presentation::INTERFACE, version, Kind::Presentation);
                self.send_event(id, wp_presentation::ev::CLOCK_ID, vec![Value::Uint(libc::CLOCK_MONOTONIC as u32)]);
            }
            "wp_fractional_scale_manager_v1" => self.new_obj(id, &wp_fractional_scale_manager_v1::INTERFACE, version, Kind::Fractional),
            "zwp_idle_inhibit_manager_v1" => self.new_obj(id, &zwp_idle_inhibit_manager_v1::INTERFACE, version, Kind::IdleManager),
            "wp_alpha_modifier_v1" => self.new_obj(id, &wp_alpha_modifier_v1::INTERFACE, version, Kind::AlphaManager),
            "zwlr_layer_shell_v1" => self.new_obj(id, &zwlr_layer_shell_v1::INTERFACE, version, Kind::LayerShell),
            "wl_seat" => {
                self.new_obj(id, &wl_seat::INTERFACE, version, Kind::Seat);
                self.send_event(id, wl_seat::ev::CAPABILITIES, vec![Value::Uint(wl_seat::capability::TOUCH)]);
            }
            "wl_output" => {
                self.new_obj(id, &wl_output::INTERFACE, version, Kind::Output);
                let (w, h, r) = self.opts.output.unwrap();
                self.output_events(id, w, h, r);
            }
            _ => {}
        }
    }

    fn output_events(&mut self, id: u32, w: i32, h: i32, r: i32) {
        use proto::*;
        self.send_event(id, wl_output::ev::GEOMETRY, vec![Value::Int(0), Value::Int(0), Value::Int(60), Value::Int(120), Value::Int(0), Value::str("rb"), Value::str("fake"), Value::Int(0)]);
        self.send_event(id, wl_output::ev::MODE, vec![Value::Uint(3), Value::Int(w), Value::Int(h), Value::Int(r)]);
        self.send_event(id, wl_output::ev::SCALE, vec![Value::Int(1)]);
        self.send_event(id, wl_output::ev::NAME, vec![Value::str("FAKE-1")]);
        self.send_event(id, wl_output::ev::DESCRIPTION, vec![Value::str("fake output")]);
        self.send_event(id, wl_output::ev::DONE, vec![]);
    }

    fn detach_sub(&mut self, surface: u32) {
        let Some(sf) = self.surfaces.get_mut(&surface) else { return };
        let parent = sf.parent.take();
        sf.role = Role::None;
        sf.subsurface = None;
        sf.cur_buffer = None;
        if let Some(p) = parent.and_then(|p| self.surfaces.get_mut(&p)) {
            p.pend_children.retain(|x| *x != surface);
            p.cur_children.retain(|x| *x != surface);
        }
    }

    fn effective_sync(&self, s: u32) -> bool {
        let sf = &self.surfaces[&s];
        sf.role == Role::Sub && (sf.sync || sf.parent.is_some_and(|p| self.effective_sync(p)))
    }

    fn surface_request(&mut self, obj: u32, name: &str, args: Vec<Value>) {
        use proto::*;
        let u = |i: usize| args[i].as_u32().unwrap_or(0);
        let i = |n: usize| args[n].as_i32().unwrap_or(0);
        match name {
            "attach" => {
                let (b, x, y) = (u(0), i(1), i(2));
                if (x, y) != (0, 0) && self.surfaces[&obj].version >= 5 {
                    return self.fail(obj, wl_surface::error::INVALID_OFFSET, "attach offset must be zero for v5+");
                }
                let s = self.surfaces.get_mut(&obj).unwrap();
                s.pending.attach = Some(if b == 0 { None } else { Some(b) });
            }
            "damage" | "damage_buffer" | "offset" | "set_input_region" => {}
            "frame" => {
                let cb = u(0);
                self.new_obj(cb, &wl_callback::INTERFACE, 1, Kind::Callback);
                self.surfaces.get_mut(&obj).unwrap().pending.frames.push(cb);
            }
            "set_opaque_region" => {
                let r = u(0);
                let rects = if r == 0 {
                    vec![]
                } else if let Some(SObj { kind: Kind::Region(v), .. }) = self.objs.get(&r) {
                    v.clone()
                } else {
                    vec![]
                };
                self.surfaces.get_mut(&obj).unwrap().pending.opaque = rects;
            }
            "set_buffer_transform" => {
                let t = i(0);
                if !(0..=7).contains(&t) {
                    return self.fail(obj, wl_surface::error::INVALID_TRANSFORM, "bad transform");
                }
                self.surfaces.get_mut(&obj).unwrap().pending.transform = t;
            }
            "set_buffer_scale" => {}
            "commit" => self.commit(obj),
            "destroy" => {
                let sf = self.surfaces.remove(&obj);
                if let Some(sf) = sf {
                    if let Some(p) = sf.parent.and_then(|p| self.surfaces.get_mut(&p)) {
                        p.pend_children.retain(|x| *x != obj);
                        p.cur_children.retain(|x| *x != obj);
                    }
                    for cb in sf.pending.frames.iter().chain(sf.frame_waiting.iter()) {
                        self.delete_id(*cb);
                    }
                    for fb in sf.pending.feedbacks.iter().chain(sf.fb_waiting.iter()) {
                        self.send_event(*fb, wp_presentation_feedback::ev::DISCARDED, vec![]);
                        self.delete_id(*fb);
                    }
                    // a buffer attached to a destroyed surface becomes releasable
                    if let Some(b) = sf.cur_buffer {
                        self.release_or_mark(b);
                    }
                    if let Some(t) = self.tops.iter_mut().find(|t| t.surface == obj && t.alive) {
                        t.mapped = false;
                    }
                }
            }
            _ => {}
        }
    }

    fn release_or_mark(&mut self, b: u32) {
        if let Some(info) = self.bufs.get_mut(&b) {
            if self.opts.auto_release {
                if info.view.alive {
                    info.view.releases_sent += 1;
                    self.send_event(b, proto::wl_buffer::ev::RELEASE, vec![]);
                }
            } else {
                info.view.releasable = true;
            }
        }
    }

    fn commit(&mut self, s: u32) {
        let st = {
            let sf = self.surfaces.get_mut(&s).unwrap();
            sf.commits += 1;
            let mut st = sf.pending.clone();
            // frames/feedbacks and the attach are one-shot
            sf.pending.attach = None;
            sf.pending.frames.clear();
            sf.pending.feedbacks.clear();
            st.frames = st.frames.clone();
            st
        };
        // xdg: the first commit asks for the configure; a buffer needs an acked configure
        let (role, xdg) = {
            let sf = &self.surfaces[&s];
            (sf.role, sf.xdg)
        };
        if let Some(x) = xdg {
            let SObj { kind: Kind::XdgSurface { configured, top, serials, .. }, .. } = &self.objs[&x] else { unreachable!() };
            let (configured, has_top, none_sent) = (*configured, top.is_some(), serials.is_empty());
            if matches!(st.attach, Some(Some(_))) && !configured {
                return self.fail(x, proto::xdg_surface::error::UNCONFIGURED_BUFFER, "a buffer was committed before the first configure was acked");
            }
            if has_top && !configured && none_sent && self.tops.iter().any(|t| t.xdg == x && t.sent_serial == 0) {
                if let Some((w, h)) = self.opts.auto_configure {
                    self.configure(x, w, h, vec![]);
                }
            }
        }
        if role == Role::Layer {
            let idx = self.layers.iter().position(|l| l.surface == s && l.alive);
            if let Some(idx) = idx {
                if matches!(st.attach, Some(Some(_))) && !self.layers[idx].configured {
                    let id = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::LayerSurface { surface, .. } if surface == s)).map(|(k, _)| *k).unwrap_or(0);
                    return self.fail(id, proto::zwlr_layer_surface_v1::error::INVALID_SURFACE_STATE, "a buffer was committed before the first configure was acked");
                }
                if self.layers[idx].sent_serial == 0 {
                    // the first commit asks for the configure: the size the client asked for, or the automatic one when it left it to us
                    let (w, h) = self.layers[idx].size;
                    let (w, h) = if w == 0 || h == 0 { self.opts.auto_configure.map(|(a, b)| (a as u32, b as u32)).unwrap_or((w, h)) } else { (w, h) };
                    self.serial += 1;
                    let serial = self.serial;
                    self.layers[idx].sent_serial = serial;
                    if let Some(id) = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::LayerSurface { index, .. } if index == idx)).map(|(k, _)| *k) {
                        self.send_event(id, proto::zwlr_layer_surface_v1::ev::CONFIGURE, vec![Value::Uint(serial), Value::Uint(w), Value::Uint(h)]);
                    }
                }
            }
        }
        if self.effective_sync(s) {
            let sf = self.surfaces.get_mut(&s).unwrap();
            match &mut sf.cached {
                Some(c) => c.merge(st),
                None => sf.cached = Some(st),
            }
            return;
        }
        self.apply(s, st);
        let _ = role;
    }

    fn apply(&mut self, s: u32, st: SState) {
        if self.dead {
            return;
        }
        // frames and feedback of the previous state that never fired: feedback is discarded
        let old_fbs = std::mem::take(&mut self.surfaces.get_mut(&s).unwrap().fb_waiting);
        for fb in old_fbs {
            self.send_event(fb, proto::wp_presentation_feedback::ev::DISCARDED, vec![]);
            self.delete_id(fb);
        }
        let (old_buf, new_buf) = {
            let sf = self.surfaces.get_mut(&s).unwrap();
            let old = sf.cur_buffer;
            if let Some(a) = st.attach {
                sf.cur_buffer = a;
                if a.is_some() {
                    sf.ever_attached = true;
                }
            }
            sf.cur = st.clone();
            sf.frame_waiting.extend(st.frames.iter());
            sf.fb_waiting = st.feedbacks.clone();
            (old, sf.cur_buffer)
        };
        if let Some(o) = old_buf {
            if Some(o) != new_buf {
                self.release_or_mark(o);
            }
        }
        // viewport vs buffer (applied state)
        if let Some(b) = new_buf {
            let (bw, bh) = self.bufs.get(&b).map(|x| (x.view.width, x.view.height)).unwrap_or((0, 0));
            let (bw, bh) = if st.transform & 1 != 0 { (bh, bw) } else { (bw, bh) };
            let vp = self.surfaces[&s].viewport;
            if let (Some(src), Some(vp)) = (st.vp_src, vp) {
                let (x, y, w, h) = src;
                if (x as i64 + w as i64) > bw as i64 * 256 || (y as i64 + h as i64) > bh as i64 * 256 {
                    return self.fail(vp, proto::wp_viewport::error::OUT_OF_BUFFER, &format!("source rect {src:?} outside the {bw}x{bh} buffer"));
                }
                if st.vp_dst.is_none() && (w % 256 != 0 || h % 256 != 0) {
                    return self.fail(vp, proto::wp_viewport::error::BAD_SIZE, "fractional source size without a destination");
                }
            }
        }
        // a toplevel with a buffer is mapped
        let mapped = new_buf.is_some();
        if let Some(t) = self.tops.iter_mut().find(|t| t.surface == s && t.alive) {
            t.mapped = mapped;
        }
        self.apply_children(s);
    }

    fn apply_children(&mut self, s: u32) {
        let kids: Vec<u32> = {
            let sf = self.surfaces.get_mut(&s).unwrap();
            sf.cur_children = sf.pend_children.clone();
            sf.pend_children.iter().cloned().filter(|k| *k != 0).collect()
        };
        for k in kids {
            if !self.surfaces.contains_key(&k) {
                continue;
            }
            {
                let c = self.surfaces.get_mut(&k).unwrap();
                c.cur_pos = c.pend_pos;
            }
            let cached = self.surfaces.get_mut(&k).unwrap().cached.take();
            if let Some(st) = cached {
                self.apply(k, st);
            }
            self.apply_children(k);
        }
    }

    // ---- compositor-initiated events ------------------------------------------------------------------------------

    fn configure(&mut self, xdg: u32, w: i32, h: i32, states: Vec<u32>) {
        use proto::*;
        let Some(SObj { kind: Kind::XdgSurface { top: Some(top), .. }, .. }) = self.objs.get(&xdg) else { return };
        let top = *top;
        self.serial += 1;
        let serial = self.serial;
        if let Some(SObj { kind: Kind::XdgSurface { serials, .. }, .. }) = self.objs.get_mut(&xdg) {
            serials.push(serial);
        }
        if let Some(t) = self.tops.iter_mut().find(|t| t.xdg == xdg && t.alive) {
            t.sent_serial = serial;
        }
        let arr: Vec<u8> = states.iter().flat_map(|s| s.to_ne_bytes()).collect();
        self.send_event(top, xdg_toplevel::ev::CONFIGURE, vec![Value::Int(w), Value::Int(h), Value::Array(arr)]);
        self.send_event(xdg, xdg_surface::ev::CONFIGURE, vec![Value::Uint(serial)]);
    }

    fn command(&mut self, cmd: Cmd) {
        use proto::*;
        match cmd {
            Cmd::LayerClosed { layer } => {
                let id = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::LayerSurface { index, .. } if index == layer)).map(|(k, _)| *k);
                if let Some(id) = id {
                    self.send_event(id, zwlr_layer_surface_v1::ev::CLOSED, vec![]);
                }
            }
            Cmd::Configure { top, w, h, states } => {
                if let Some(t) = self.tops.get(top).filter(|t| t.alive).map(|t| t.xdg) {
                    self.configure(t, w, h, states);
                }
            }
            Cmd::Close { top } => {
                if let Some(id) = self.top_ids.get(top).copied() {
                    if self.objs.contains_key(&id) {
                        self.send_event(id, xdg_toplevel::ev::CLOSE, vec![]);
                    }
                }
            }
            Cmd::FrameDone => self.frame_done(),
            Cmd::Present { discard } => self.present(discard),
            Cmd::Release(b) => {
                if let Some(info) = self.bufs.get_mut(&b) {
                    if info.view.alive {
                        info.view.releasable = false;
                        info.view.releases_sent += 1;
                        self.send_event(b, wl_buffer::ev::RELEASE, vec![]);
                    }
                }
            }
            Cmd::ReleaseAll => {
                let ids: Vec<u32> = self.bufs.iter().filter(|(_, b)| b.view.releasable && b.view.alive).map(|(k, _)| *k).collect();
                for b in ids {
                    self.command(Cmd::Release(b));
                }
            }
            Cmd::Scale(s) => {
                self.scale = Some(s);
                let ids: Vec<u32> = self.surfaces.values().filter_map(|x| x.fractional).collect();
                for id in ids {
                    self.send_event(id, wp_fractional_scale_v1::ev::PREFERRED_SCALE, vec![Value::Uint(s)]);
                }
            }
            Cmd::Ping => {
                let wm = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::WmBase)).map(|(k, _)| *k);
                if let Some(wm) = wm {
                    self.send_event(wm, xdg_wm_base::ev::PING, vec![Value::Uint(777)]);
                }
            }
            Cmd::OutputMode(w, h, r) => {
                let out = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::Output)).map(|(k, _)| *k);
                if let Some(o) = out {
                    self.output_events(o, w, h, r);
                }
            }
            Cmd::Touch { top, ev } => {
                let touch = self.objs.iter().find(|(_, o)| matches!(o.kind, Kind::Touch)).map(|(k, _)| *k);
                let surface = self.tops.get(top).filter(|t| t.alive).map(|t| t.surface);
                let (Some(touch), Some(surface)) = (touch, surface) else { return };
                let t = (monotonic_ms() & 0xffff_ffff) as u32;
                self.serial += 1;
                let serial = self.serial;
                match ev {
                    TouchEv::Down { id, x, y } => self.send_event(touch, wl_touch::ev::DOWN, vec![Value::Uint(serial), Value::Uint(t), Value::Object(surface), Value::Int(id), Value::Fixed(wire::to_fixed(x)), Value::Fixed(wire::to_fixed(y))]),
                    TouchEv::Motion { id, x, y } => self.send_event(touch, wl_touch::ev::MOTION, vec![Value::Uint(t), Value::Int(id), Value::Fixed(wire::to_fixed(x)), Value::Fixed(wire::to_fixed(y))]),
                    TouchEv::Up { id } => self.send_event(touch, wl_touch::ev::UP, vec![Value::Uint(serial), Value::Uint(t), Value::Int(id)]),
                    TouchEv::Frame => self.send_event(touch, wl_touch::ev::FRAME, vec![]),
                    TouchEv::Cancel => self.send_event(touch, wl_touch::ev::CANCEL, vec![]),
                }
            }
            Cmd::DropClient | Cmd::Stop | Cmd::Refuse(_) | Cmd::Fail => {}
        }
    }

    fn frame_done(&mut self) {
        let t = (monotonic_ms() & 0xffff_ffff) as u32;
        let ids: Vec<u32> = self.surfaces.keys().cloned().collect();
        for s in ids {
            let cbs = std::mem::take(&mut self.surfaces.get_mut(&s).unwrap().frame_waiting);
            for cb in cbs {
                self.frames_fired += 1;
                self.send_event(cb, proto::wl_callback::ev::DONE, vec![Value::Uint(t)]);
                self.delete_id(cb);
            }
        }
    }

    fn present(&mut self, discard: bool) {
        let now = monotonic_ns();
        let ids: Vec<u32> = self.surfaces.keys().cloned().collect();
        for s in ids {
            let fbs = std::mem::take(&mut self.surfaces.get_mut(&s).unwrap().fb_waiting);
            for fb in fbs {
                if discard {
                    self.send_event(fb, proto::wp_presentation_feedback::ev::DISCARDED, vec![]);
                } else {
                    self.presented_sent += 1;
                    let secs = (now / 1_000_000_000) as u64;
                    let refresh = self.opts.output.map(|o| (1_000_000_000_000i64 / o.2.max(1) as i64) as u32).unwrap_or(16_666_667);
                    self.send_event(
                        fb,
                        proto::wp_presentation_feedback::ev::PRESENTED,
                        vec![Value::Uint((secs >> 32) as u32), Value::Uint(secs as u32), Value::Uint((now % 1_000_000_000) as u32), Value::Uint(refresh), Value::Uint(0), Value::Uint(1), Value::Uint(0)],
                    );
                }
                self.delete_id(fb);
            }
        }
    }

    fn fill_view(&self, v: &mut View) {
        v.pongs = self.pongs;
        v.objects = self.objs.len();
        v.frames_fired = self.frames_fired;
        v.presented_sent = self.presented_sent;
        v.toplevels = self.tops.clone();
        v.layers = self.layers.clone();
        v.globals = self.globals.iter().map(|g| g.1.to_string()).collect();
        for (id, s) in &self.surfaces {
            let dst = s.cur.vp_dst;
            let src = s.cur.vp_src.map(|(x, y, w, h)| (wire::from_fixed(x), wire::from_fixed(y), wire::from_fixed(w), wire::from_fixed(h)));
            v.surfaces.insert(
                *id,
                SurfView {
                    id: *id,
                    role: format!("{:?}", s.role),
                    parent: s.parent,
                    children: s.cur_children.iter().cloned().filter(|c| *c != 0).collect(),
                    position: s.cur_pos,
                    buffer: s.cur_buffer,
                    dst,
                    src,
                    transform: s.cur.transform,
                    opaque: s.cur.opaque.clone(),
                    alpha: s.cur.alpha,
                    commits: s.commits,
                    inhibited: !s.inhibitors.is_empty(),
                    pending_frames: s.frame_waiting.len(),
                    pending_feedbacks: s.fb_waiting.len(),
                },
            );
        }
        for (id, b) in &self.bufs {
            v.buffers.insert(*id, b.view.clone());
        }
    }

}

fn wire_server_base() -> u32 {
    0xff00_0000
}

fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime into a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

fn monotonic_ms() -> i64 {
    monotonic_ns() / 1_000_000
}

// ---- helpers for tests -----------------------------------------------------------------------------------------

/// A memfd of `size` bytes: stands in for a dmabuf (the fake only fstat's it) or a shm pool.
pub fn memfd(size: usize, fill: &[u8]) -> OwnedFd {
    use std::os::fd::FromRawFd;
    // SAFETY: memfd_create + ftruncate + write on a descriptor we own.
    unsafe {
        let fd = libc::memfd_create(c"rbwl-test".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        assert_eq!(libc::ftruncate(fd, size as i64), 0);
        if !fill.is_empty() {
            assert_eq!(libc::pwrite(fd, fill.as_ptr().cast(), fill.len(), 0), fill.len() as isize);
        }
        OwnedFd::from_raw_fd(fd)
    }
}

/// An fd that is not a memfd and not a regular file (a pipe end), the "dmabuf" of tests: `readlink` says `pipe:[..]`.
pub fn pipe_fd() -> OwnedFd {
    use std::os::fd::FromRawFd;
    let mut p = [0i32; 2];
    // SAFETY: pipe(2).
    unsafe {
        libc::pipe(p.as_mut_ptr());
        libc::close(p[1]);
        OwnedFd::from_raw_fd(p[0])
    }
}

pub fn ino_of(fd: RawFd) -> u64 {
    // SAFETY: fstat on a valid fd.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut st);
        st.st_ino
    }
}
