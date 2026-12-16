//! The Wayland side of the Host: a deterministic state machine that turns rbsf's [`HostEffect`]s into Wayland
//! requests and Wayland events into calls back into rbsf.
//!
//! Everything here runs on the dispatch thread ([`crate::runner`]); the struct is `!Sync` and owns the one
//! [`Connection`]. The thread model, the model/wire split and the buffer rules are in `docs/core/rbwayland.md`.
//!
//! **Model and wire.** `layers`/`z`/`bufs` are the *model*: the latest [`LayerSnapshot`] of every layer, the
//! drawn order and every buffer rbsf handed over. Wayland objects (`Window`, `Sub`) are the *wire* state with an
//! `Applied` record of what the compositor has been told, so a frame sends only the differences and a reconnect
//! rebuilds everything from the model.
//!
//! **Buffers.** rbsf gives every latched buffer an `ImportBuffer`; the contract is that each one is released
//! with `buffer_released` once it is not read any more. We release a buffer when it is *displaced* (a newer
//! buffer of the layer is current) and the compositor no longer uses it: at once if we never attached it, else on
//! `wl_buffer.release`. The *current* buffer is never released (rbsf would not expect it).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbsf::gbuf::{DmabufDesc, Fence, FenceStatus, GraphicBuffer};
use rbsf::host::{Commit, DisplayInfoSnapshot, HostEffect, ImportBuffer, LayerId, LayerKind, LayerSnapshot};
use rbsf::service::monotonic_ns;
use rbsf::wire::FloatRect;

use crate::api::*;
use crate::conn::{Connection, Error, Event, Global};
use crate::geom::{self, fourcc_is_opaque, rect_to_logical, to_pixels, IRect, Placement, Stack};
use crate::proto;
use crate::wire::{to_fixed, Value};

macro_rules! trace {
    ($($t:tt)*) => {
        if crate::debug_enabled() {
            eprintln!("rbwayland: {}", format!($($t)*));
        }
    };
}

/// `RB_WL_TRACE=1`: one line per pacing / commit / present event with a monotonic microsecond stamp (frame-time analysis, docs/NATIVE.md).
fn wtrace_on() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RB_WL_TRACE").is_some())
}

/// `RB_WLSTATS=1` (or `RB_WL_TRACE`): frame-gap percentiles every 2 s while frames flow.
fn wstats_on() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RB_WLSTATS").is_some() || std::env::var_os("RB_WL_TRACE").is_some())
}

macro_rules! wtrace {
    ($($t:tt)*) => {
        if wtrace_on() {
            eprintln!("rbwl {} {}", monotonic_ns() / 1000, format!($($t)*));
        }
    };
}

/// `DRM_FORMAT_MOD_INVALID`: "the compositor chooses" (implicit modifier).
pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub type BufKey = (LayerId, u64);

#[derive(Debug)]
enum SfCall {
    Vsync { now: i64, ts: i64, period: i64 },
    Presented { commit: u64, time: i64 },
    Release { layer: LayerId, buffer: u64 },
    ImportFailed { layer: LayerId, buffer: u64 },
}

struct Bound {
    compositor: u32,
    subcompositor: u32,
    shm: u32,
    wm_base: u32,
    viewporter: u32,
    dmabuf: Option<u32>,
    presentation: Option<u32>,
    fractional: Option<u32>,
    idle: Option<u32>,
    alpha: Option<u32>,
    output: Option<u32>,
    seat: Option<u32>,
    text_mgr: Option<u32>,
    deco_mgr: Option<u32>,
    shm_formats: HashSet<u32>,
    dmabuf_mods: HashSet<(u32, u64)>,
    clk_id: u32,
    out: OutputInfo,
    out_pending: OutputInfo,
}

impl Bound {
    fn empty() -> Bound {
        Bound {
            compositor: 0,
            subcompositor: 0,
            shm: 0,
            wm_base: 0,
            viewporter: 0,
            dmabuf: None,
            presentation: None,
            fractional: None,
            idle: None,
            alpha: None,
            output: None,
            seat: None,
            text_mgr: None,
            deco_mgr: None,
            shm_formats: HashSet::new(),
            dmabuf_mods: HashSet::new(),
            clk_id: 1,
            out: OutputInfo::default(),
            out_pending: OutputInfo::default(),
        }
    }
}

enum Role {
    WmBase,
    Shm,
    Dmabuf,
    Output,
    Presentation,
    XdgSurface(i32),
    Toplevel(i32),
    Fractional(i32),
    Buffer(BufKey),
    Solid,
    Frame,
    Feedback,
    Sync,
    Seat,
    Pointer,
    Keyboard,
    Touch,
    TextInput,
}

struct FrameCb {
    commit: Option<u64>,
    task: i32,
}

struct Track {
    outstanding: u32,
    time_ns: i64,
    done: bool,
}

struct Pacing {
    cb: u32,
    deadline: Instant,
}

struct LayerRec {
    snap: LayerSnapshot,
    task: Option<i32>,
}

struct BufRec {
    layer: LayerId,
    id: u64,
    gb: Arc<GraphicBuffer>,
    desc: Result<DmabufDesc, String>,
    fence: Fence,
    wl: Option<u32>,
    in_use: bool,
    /// rbsf waits for our release
    owed: bool,
    /// already told rbsf that it is released (until it is latched again)
    sf_released: bool,
    failed: bool,
    evicted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
struct Applied {
    pos: (i32, i32),
    dst: (i32, i32),
    src: Option<[i32; 4]>,
    transform: u32,
    opaque: Option<(i32, i32)>,
    alpha: u32,
    /// (wl_buffer id, frame number); `None` = nothing attached
    buffer: Option<(u32, u64)>,
}

struct Sub {
    surface: u32,
    subsurface: u32,
    viewport: u32,
    alpha: Option<u32>,
    ap: Applied,
}

struct Window {
    info: WindowInfo,
    // wire (0 = not created)
    surface: u32,
    xdg: u32,
    toplevel: u32,
    /// `zxdg_toplevel_decoration_v1` (server-side title bar), destroyed BEFORE the toplevel
    deco: u32,
    viewport: u32,
    fractional: Option<u32>,
    inhibitor: Option<u32>,
    subs: HashMap<LayerId, Sub>,
    stack: Stack<LayerId>,
    backdrop_size: Option<(i32, i32)>,
    // configure state
    configured: bool,
    scale120: u32,
    /// the last `wp_fractional_scale_v1.preferred_scale` / `wl_surface.preferred_buffer_scale` (0 = none yet)
    frac120: u32,
    int_scale: u32,
    logical: (i32, i32),
    pend_size: (i32, i32),
    pend_states: WindowStates,
    reported: Option<WindowSize>,
    inhibit: bool,
}

impl Window {
    fn wired(&self) -> bool {
        self.surface != 0
    }
}

enum Desired {
    Buffer(BufKey, u64),
    Solid(u32),
}

/// The seat's objects and what the input path remembers between events (see [`crate::input`]).
#[derive(Default)]
struct InputState {
    pointer: u32,
    keyboard: u32,
    touch: u32,
    text: u32,
    /// task under the pointer / with the keyboard focus / text input focus
    ptr_task: Option<i32>,
    kb_task: Option<i32>,
    text_task: Option<i32>,
    /// touch id -> task it went down in
    touch_tasks: HashMap<i32, i32>,
    axis: crate::input::AxisAcc,
    axis_task: Option<i32>,
    /// `zwp_text_input_v3`: the string of the pending `commit_string`, pending `delete_surrounding_text`, our `commit` count
    text_commit: Option<String>,
    text_delete: Option<(u32, u32)>,
    text_serial: u32,
}

pub(crate) struct Presenter {
    cfg: Config,
    deps: Deps,
    pub conn: Connection,
    up: bool,
    ever_up: bool,
    g: Bound,
    roles: HashMap<u32, Role>,
    layers: HashMap<LayerId, LayerRec>,
    z: Vec<LayerId>,
    windows: BTreeMap<i32, Window>,
    bufs: HashMap<BufKey, BufRec>,
    solids: HashMap<u32, u32>,
    backdrop: u32,
    tracks: BTreeMap<u64, Track>,
    frame_cbs: HashMap<u32, FrameCb>,
    feedbacks: HashMap<u32, (u64, i32)>,
    pacing: Option<Pacing>,
    vsync_wanted: bool,
    power_off: bool,
    period_ns: i64,
    last_tick_ns: Option<i64>,
    fallback_deadline: Option<Instant>,
    ticked: bool,
    calls: Vec<SfCall>,
    deferred: VecDeque<HostEffect>,
    deferred_since: Option<Instant>,
    syncs: HashMap<u32, Vec<BufKey>>,
    pub stats: Stats,
    ignored: HashSet<LayerId>,
    warned: HashSet<&'static str>,
    pub display: Option<DisplayInfoSnapshot>,
    inp: InputState,
    last_frame_commit_ns: Option<i64>,
    /// `RB_WLSTATS=1`: gaps between frame commits (us) since the last report
    gap_samples: Vec<u32>,
    last_report: Instant,
    /// monotonic time of the last frame callback of the pacing chain / the last presentation feedback (0 = never): the compositor is alive
    last_cb_ns: i64,
    last_present_ns: i64,
    /// a presentation timestamp (monotonic): vblanks are `anchor + k * period`
    anchor_ns: Option<i64>,
    probe_n: u32,
    /// the grid of the timer-driven ticks: the target of the tick that is pending / was last made
    grid_ns: i64,
    next_target_ns: i64,
}

fn memfd_with(bytes: &[u8]) -> std::io::Result<OwnedFd> {
    // SAFETY: memfd_create with a static NUL terminated name.
    let fd = unsafe { libc::memfd_create(c"rbwayland".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fresh descriptor we own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: write `bytes.len()` bytes from a valid slice to our own memfd.
    let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    if n != bytes.len() as isize {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

/// `readlink(/proc/self/fd/N)`: what kind of object is this fd?
fn fd_kind(fd: RawFd) -> String {
    std::fs::read_link(format!("/proc/self/fd/{fd}")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn fd_size(fd: RawFd) -> i64 {
    // SAFETY: fstat into a zeroed stat.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) == 0 {
            st.st_size
        } else {
            -1
        }
    }
}

fn wl_shm_format(fourcc: u32) -> u32 {
    // wayland.xml: argb8888 = 0 and xrgb8888 = 1 are special, every other format is its DRM fourcc
    if fourcc == u32::from_le_bytes(*b"AR24") {
        0
    } else if fourcc == u32::from_le_bytes(*b"XR24") {
        1
    } else {
        fourcc
    }
}

impl Presenter {
    /// Binds the globals on a fresh connection (a blocking roundtrip, called from the dispatch thread before
    /// its loop starts).
    fn bind_globals(conn: &mut Connection, cfg: &Config, want_input: bool) -> Result<Bound, Error> {
        conn.init_registry()?;
        conn.roundtrip(Duration::from_secs(5))?;
        let need = |conn: &Connection, name: &str| -> Result<Global, Error> { conn.find_global(name).cloned().ok_or_else(|| Error::Usage(format!("the compositor has no {name}"))) };
        let c = need(conn, "wl_compositor")?;
        let sc = need(conn, "wl_subcompositor")?;
        let sh = need(conn, "wl_shm")?;
        let wm = need(conn, "xdg_wm_base")?;
        let vp = need(conn, "wp_viewporter")?;
        let opt = |conn: &Connection, name: &str| conn.find_global(name).cloned();
        let (d, p, f, i, a, o) = (
            opt(conn, "zwp_linux_dmabuf_v1"),
            opt(conn, "wp_presentation"),
            opt(conn, "wp_fractional_scale_manager_v1"),
            opt(conn, "zwp_idle_inhibit_manager_v1"),
            opt(conn, "wp_alpha_modifier_v1"),
            opt(conn, "wl_output"),
        );
        let _ = cfg;
        let compositor = conn.bind(&c, &proto::wl_compositor::INTERFACE, 6)?;
        let subcompositor = conn.bind(&sc, &proto::wl_subcompositor::INTERFACE, 1)?;
        let shm = conn.bind(&sh, &proto::wl_shm::INTERFACE, 1)?;
        let wm_base = conn.bind(&wm, &proto::xdg_wm_base::INTERFACE, 6)?;
        let viewporter = conn.bind(&vp, &proto::wp_viewporter::INTERFACE, 1)?;
        // dmabuf v3: the `modifier` events (a v4 client only gets feedback, which we do not parse)
        let dmabuf = d.map(|g| conn.bind(&g, &proto::zwp_linux_dmabuf_v1::INTERFACE, 3)).transpose()?;
        let presentation = p.map(|g| conn.bind(&g, &proto::wp_presentation::INTERFACE, 1)).transpose()?;
        let fractional = f.map(|g| conn.bind(&g, &proto::wp_fractional_scale_manager_v1::INTERFACE, 1)).transpose()?;
        let idle = i.map(|g| conn.bind(&g, &proto::zwp_idle_inhibit_manager_v1::INTERFACE, 1)).transpose()?;
        let alpha = a.map(|g| conn.bind(&g, &proto::wp_alpha_modifier_v1::INTERFACE, 1)).transpose()?;
        let output = o.map(|g| conn.bind(&g, &proto::wl_output::INTERFACE, 4)).transpose()?;
        // the seat, text input and the server-side decoration manager only when somebody takes the input (`Deps::input`)
        let seat = if want_input { opt(conn, "wl_seat").map(|g| conn.bind(&g, &proto::wl_seat::INTERFACE, 7)).transpose()? } else { None };
        let text_mgr = if want_input && seat.is_some() && std::env::var_os("RBWAYLAND_NO_TEXT_INPUT").is_none() {
            opt(conn, "zwp_text_input_manager_v3").map(|g| conn.bind(&g, &proto::zwp_text_input_manager_v3::INTERFACE, 1)).transpose()?
        } else {
            None
        };
        let deco_mgr = if want_input { opt(conn, "zxdg_decoration_manager_v1").map(|g| conn.bind(&g, &proto::zxdg_decoration_manager_v1::INTERFACE, 1)).transpose()? } else { None };
        Ok(Bound {
            compositor,
            subcompositor,
            shm,
            wm_base,
            viewporter,
            dmabuf,
            presentation,
            fractional,
            idle,
            alpha,
            output,
            seat,
            text_mgr,
            deco_mgr,
            shm_formats: HashSet::new(),
            dmabuf_mods: HashSet::new(),
            clk_id: 1,
            out: OutputInfo::default(),
            out_pending: OutputInfo::default(),
        })
    }

    /// A presenter with no compositor yet: it keeps the model (layers, buffers) and answers rbsf, so nothing is lost
    /// while the compositor starts or after it went away. [`Presenter::attach`] connects it.
    pub fn down(cfg: Config, deps: Deps) -> Presenter {
        let nominal = cfg.nominal_period_ns;
        let (dead, _peer) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let conn = Connection::from_stream(dead).expect("dead connection");
        Presenter {
            cfg,
            deps,
            conn,
            up: false,
            ever_up: false,
            g: Bound::empty(),
            roles: HashMap::new(),
            layers: HashMap::new(),
            z: vec![],
            windows: BTreeMap::new(),
            bufs: HashMap::new(),
            solids: HashMap::new(),
            backdrop: 0,
            tracks: BTreeMap::new(),
            frame_cbs: HashMap::new(),
            feedbacks: HashMap::new(),
            pacing: None,
            vsync_wanted: false,
            power_off: false,
            period_ns: nominal,
            last_tick_ns: None,
            fallback_deadline: None,
            ticked: false,
            calls: vec![],
            deferred: VecDeque::new(),
            deferred_since: None,
            syncs: HashMap::new(),
            stats: Stats::default(),
            ignored: HashSet::new(),
            warned: HashSet::new(),
            display: None,
            inp: InputState::default(),
            last_frame_commit_ns: None,
            gap_samples: Vec::new(),
            last_report: Instant::now(),
            last_cb_ns: 0,
            last_present_ns: 0,
            anchor_ns: None,
            probe_n: 0,
            grid_ns: 0,
            next_target_ns: 0,
        }
    }

    /// Connects to a (new) compositor: binds the globals, then rebuilds every window from the model.
    pub fn attach(&mut self, mut conn: Connection) -> Result<(), Error> {
        let g = Presenter::bind_globals(&mut conn, &self.cfg, self.deps.input.is_some())?;
        self.roles.clear();
        self.roles.insert(g.wm_base, Role::WmBase);
        self.roles.insert(g.shm, Role::Shm);
        if let Some(d) = g.dmabuf {
            self.roles.insert(d, Role::Dmabuf);
        }
        if let Some(o) = g.output {
            self.roles.insert(o, Role::Output);
        }
        if let Some(p) = g.presentation {
            self.roles.insert(p, Role::Presentation);
        }
        if let Some(st) = g.seat {
            self.roles.insert(st, Role::Seat);
        }
        self.g = g;
        self.inp = InputState::default();
        self.conn = conn;
        self.solids.clear();
        // the globals' initial events (shm formats, dmabuf modifiers, output mode, clock id)
        self.conn.roundtrip(Duration::from_secs(5))?;
        while let Some(ev) = self.conn.next_event() {
            self.on_event(ev);
        }
        self.backdrop = self.make_solid_buffer(0)?;
        self.up = true;
        if self.ever_up {
            self.stats.reconnects += 1;
        }
        self.ever_up = true;
        self.last_tick_ns = None;
        let tasks: Vec<i32> = self.windows.keys().cloned().collect();
        let from_layers: BTreeSet<i32> = self.layers.values().filter_map(|l| l.task).collect();
        for t in from_layers.into_iter().chain(tasks) {
            self.sync_window(t, None)?;
        }
        self.arm_pacing()?;
        self.conn.flush()?;
        Ok(())
    }

    // ---- connection loss -----------------------------------------------------------------------------

    /// The compositor is gone: nothing it held is read any more. Called once, before the connection is dropped.
    pub fn on_disconnect(&mut self) {
        self.up = false;
        let now = monotonic_ns();
        let keys: Vec<BufKey> = self.bufs.keys().cloned().collect();
        for k in keys {
            let r = self.bufs.get_mut(&k).unwrap();
            r.wl = None;
            r.in_use = false;
            if r.owed {
                r.owed = false;
                r.sf_released = true;
                self.calls.push(SfCall::Release { layer: k.0, buffer: k.1 });
            }
        }
        let ids: Vec<u64> = self.tracks.keys().cloned().collect();
        for c in ids {
            self.tracks.get_mut(&c).unwrap().outstanding = 0;
            self.tracks.get_mut(&c).unwrap().time_ns = now;
            self.tracks.get_mut(&c).unwrap().done = true;
        }
        self.flush_tracks();
        for (_, ks) in std::mem::take(&mut self.syncs) {
            for k in ks {
                self.release_key(k);
            }
        }
        for w in self.windows.values_mut() {
            w.surface = 0;
            w.xdg = 0;
            w.toplevel = 0;
            w.deco = 0;
            w.viewport = 0;
            w.fractional = None;
            w.inhibitor = None;
            w.subs.clear();
            w.stack = Stack::new();
            w.backdrop_size = None;
            w.configured = false;
        }
        self.roles.clear();
        self.inp = InputState::default();
        self.solids.clear();
        self.frame_cbs.clear();
        self.feedbacks.clear();
        self.pacing = None;
        self.fallback_deadline = None;
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    /// Executes the queued calls into rbsf. Returns true if any was executed.
    pub fn flush_calls(&mut self) -> bool {
        let calls = std::mem::take(&mut self.calls);
        let any = !calls.is_empty();
        for c in calls {
            match c {
                SfCall::Vsync { now, ts, period } => {
                    wtrace!("vsync -> rbsf (period {period})");
                    self.deps.sf.vsync(now, ts, period)
                }
                SfCall::Presented { commit, time } => {
                    self.stats.presented += 1;
                    self.deps.sf.frame_presented(commit, time, Fence::NO_FENCE)
                }
                SfCall::Release { layer, buffer } => {
                    self.stats.releases += 1;
                    trace!("release layer {layer} buffer {buffer:#x}");
                    self.deps.sf.buffer_released(layer, buffer, Fence::NO_FENCE);
                }
                SfCall::ImportFailed { layer, buffer } => self.deps.sf.buffer_import_failed(layer, buffer),
            }
        }
        any
    }

    // ---- inputs from the host (rbsf) ---------------------------------------------------------------------

    /// One effect from rbsf, in order. A `Commit` waits (with everything behind it) for its acquire fences.
    pub fn submit(&mut self, e: HostEffect) {
        if !self.deferred.is_empty() {
            self.deferred.push_back(e);
            return;
        }
        if let HostEffect::Commit(c) = &e {
            if self.fence_blocking(c).is_some() {
                self.deferred_since = Some(Instant::now());
                self.deferred.push_back(e);
                return;
            }
        }
        self.apply(e);
    }

    fn fence_blocking(&self, c: &Commit) -> Option<RawFd> {
        for (layer, buffer, _) in &c.latched {
            if let Some(r) = self.bufs.get(&(*layer, *buffer)) {
                if r.fence.poll_status() == FenceStatus::Unsignaled {
                    return r.fence.raw_fd();
                }
            }
        }
        None
    }

    /// Fences the head of the queue waits for (for `poll`).
    pub fn wait_fds(&self) -> Vec<RawFd> {
        match self.deferred.front() {
            Some(HostEffect::Commit(c)) => c
                .latched
                .iter()
                .filter_map(|(l, b, _)| self.bufs.get(&(*l, *b)))
                .filter(|r| r.fence.poll_status() == FenceStatus::Unsignaled)
                .filter_map(|r| r.fence.raw_fd())
                .collect(),
            _ => vec![],
        }
    }

    /// Applies queued effects whose fences are signaled (or timed out).
    pub fn resume_deferred(&mut self) {
        while let Some(front) = self.deferred.front() {
            if let HostEffect::Commit(c) = front {
                let timed_out = self.deferred_since.is_some_and(|t| t.elapsed() >= self.cfg.fence_timeout);
                if self.fence_blocking(c).is_some() && !timed_out {
                    return;
                }
                if timed_out {
                    trace!("acquire fence timed out, showing the frame anyway");
                }
                self.deferred_since = None;
            }
            let e = self.deferred.pop_front().unwrap();
            self.apply(e);
            if matches!(self.deferred.front(), Some(HostEffect::Commit(_))) {
                self.deferred_since = Some(Instant::now());
            }
        }
        self.deferred_since = None;
    }

    fn apply(&mut self, e: HostEffect) {
        let r = match e {
            HostEffect::ImportBuffer(i) => {
                self.on_import(i);
                Ok(())
            }
            HostEffect::Commit(c) => self.on_commit(c),
            HostEffect::LayerRemoved { layer_id } => self.on_layer_removed(layer_id),
            HostEffect::BufferEvicted { buffer_id } => {
                self.on_evicted(buffer_id);
                Ok(())
            }
            HostEffect::DisplayChanged(d) => {
                self.display = Some(d);
                Ok(())
            }
            HostEffect::PowerMode { mode, .. } => {
                // 0 = OFF: no frames are wanted; rbsf completes pending presents itself
                self.power_off = mode == 0;
                if self.power_off {
                    self.pacing = None;
                    self.fallback_deadline = None;
                    Ok(())
                } else {
                    self.arm_pacing()
                }
            }
            HostEffect::SetVsyncEnabled(b) => self.on_vsync_enabled(b),
        };
        self.check(r);
    }

    /// Our own mistakes (`Usage`) are logged and skipped; connection errors surface through the next read/flush.
    fn check(&mut self, r: Result<(), Error>) {
        if let Err(e) = r {
            match e {
                Error::Usage(s) => eprintln!("rbwayland: BUG: {s}"),
                other => trace!("wayland error: {other}"),
            }
        }
    }

    fn on_import(&mut self, i: ImportBuffer) {
        let key = (i.layer_id, i.buffer_id);
        let desc = self.parse_handle(&i.buffer);
        match self.bufs.get_mut(&key) {
            Some(r) => {
                r.gb = i.buffer;
                r.desc = desc;
                r.fence = i.acquire_fence;
                r.sf_released = false;
            }
            None => {
                self.bufs.insert(
                    key,
                    BufRec { layer: i.layer_id, id: i.buffer_id, gb: i.buffer, desc, fence: i.acquire_fence, wl: None, in_use: false, owed: false, sf_released: false, failed: false, evicted: false },
                );
            }
        }
    }

    fn parse_handle(&self, gb: &GraphicBuffer) -> Result<DmabufDesc, String> {
        if gb.handle.is_none() {
            return Err("buffer without a native handle".into());
        }
        let mut last = String::new();
        for l in &self.cfg.layouts {
            match l.parse(gb) {
                Ok(d) => return Ok(d),
                Err(e) => last = format!("{}: {e}", l.name()),
            }
        }
        Err(last)
    }

    fn on_evicted(&mut self, buffer_id: u64) {
        let keys: Vec<BufKey> = self.bufs.keys().filter(|k| k.1 == buffer_id).cloned().collect();
        for k in keys {
            self.bufs.get_mut(&k).unwrap().evicted = true;
            self.maybe_drop(k);
        }
    }

    fn current_buffer(&self, layer: LayerId) -> Option<u64> {
        self.layers.get(&layer).and_then(|l| l.snap.buffer.as_ref().map(|b| b.buffer_id))
    }

    /// Destroys the record of a buffer that is not current, not in use and was evicted.
    fn maybe_drop(&mut self, k: BufKey) {
        let Some(r) = self.bufs.get(&k) else { return };
        if r.evicted && !r.in_use && self.current_buffer(r.layer) != Some(r.id) {
            self.drop_buf(k);
        }
    }

    fn drop_buf(&mut self, k: BufKey) {
        if let Some(r) = self.bufs.remove(&k) {
            if let Some(w) = r.wl {
                self.roles.remove(&w);
                if self.up {
                    let _ = self.conn.request(w, proto::wl_buffer::req::DESTROY, vec![]);
                }
            }
        }
    }

    /// Tells rbsf this buffer is free.
    fn release_key(&mut self, k: BufKey) {
        if let Some(r) = self.bufs.get_mut(&k) {
            r.in_use = false;
            if r.owed {
                r.owed = false;
                r.sf_released = true;
                self.calls.push(SfCall::Release { layer: k.0, buffer: k.1 });
            }
        }
        self.maybe_drop(k);
    }

    /// Buffers of `layer` other than `keep` are displaced.
    fn displace(&mut self, layer: LayerId, keep: Option<u64>) {
        let keys: Vec<BufKey> = self.bufs.keys().filter(|k| k.0 == layer && Some(k.1) != keep).cloned().collect();
        for k in keys {
            let r = self.bufs.get_mut(&k).unwrap();
            if r.sf_released {
                continue;
            }
            if r.in_use {
                r.owed = true;
            } else {
                r.sf_released = true;
                self.calls.push(SfCall::Release { layer: k.0, buffer: k.1 });
                self.maybe_drop(k);
            }
        }
    }

    // ---- commits ---------------------------------------------------------------------------------------------

    fn resolve_task(&self, layer: LayerId, dir: &dyn WindowDirectory) -> Option<i32> {
        let mut cur = Some(layer);
        for _ in 0..64 {
            let l = self.layers.get(&cur?)?;
            if let Some(t) = dir.task_of_layer(&l.snap) {
                return Some(t);
            }
            cur = l.snap.parent;
        }
        None
    }

    fn on_commit(&mut self, c: Commit) -> Result<(), Error> {
        wtrace!("sf-commit id {} latched {} changed {}", c.commit_id, c.latched.len(), c.changed.len());
        self.stats.commits += 1;
        for (l, b, _) in &c.latched {
            // the commit is being shown: the acquire fence has done its job
            if let Some(r) = self.bufs.get_mut(&(*l, *b)) {
                r.fence = Fence::NO_FENCE;
            }
        }
        let dir = self.deps.windows.clone();
        let mut dirty: BTreeSet<i32> = BTreeSet::new();
        let mut changed_ids = vec![];
        for s in c.changed {
            let id = s.layer_id;
            if wtrace_on() {
                wtrace!("  snapshot layer {id} '{}' kind {:?} parent {:?} task {} vis {} tx {} ty {} bounds {:?} crop {:?} clip {:?} dest {:?} buf {}", s.name, s.kind, s.parent, s.task_id, s.visible, s.transform.tx, s.transform.ty, s.bounds, s.crop, s.clip, s.destination_frame, s.buffer.is_some());
            }
            if let Some(t) = self.layers.get(&id).and_then(|l| l.task) {
                dirty.insert(t);
            }
            let keep = s.buffer.as_ref().map(|b| b.buffer_id);
            self.layers.insert(id, LayerRec { snap: s, task: None });
            self.displace(id, keep);
            changed_ids.push(id);
        }
        for id in &changed_ids {
            let t = self.resolve_task(*id, dir.as_ref());
            if let Some(l) = self.layers.get_mut(id) {
                l.task = t;
            }
            match t {
                Some(t) => {
                    dirty.insert(t);
                }
                None => {
                    if self.ignored.insert(*id) {
                        self.stats.ignored_layers += 1;
                    }
                }
            }
        }
        for id in c.removed {
            if let Some(t) = self.layers.get(&id).and_then(|l| l.task) {
                dirty.insert(t);
            }
            self.remove_layer(id)?;
        }
        if let Some(z) = c.z_order {
            self.z = z.into_iter().flat_map(|(_, v)| v).collect();
            dirty.extend(self.windows.keys().cloned());
        }
        self.tracks.insert(c.commit_id, Track { outstanding: 0, time_ns: 0, done: false });
        if self.up {
            for t in dirty {
                self.sync_window(t, Some(c.commit_id))?;
            }
        }
        // a commit that put nothing on the wire is "presented" right away
        let now = monotonic_ns();
        if let Some(t) = self.tracks.get_mut(&c.commit_id) {
            if t.outstanding == 0 {
                t.done = true;
                t.time_ns = now;
            }
        }
        self.flush_tracks();
        Ok(())
    }

    fn on_layer_removed(&mut self, id: LayerId) -> Result<(), Error> {
        let task = self.layers.get(&id).and_then(|l| l.task);
        self.remove_layer(id)?;
        if self.up {
            if let Some(t) = task {
                self.sync_window(t, None)?;
            }
        }
        Ok(())
    }

    /// Destroys the layer's subsurface and releases its buffers once the compositor has seen the destroy.
    fn remove_layer(&mut self, id: LayerId) -> Result<(), Error> {
        let task = self.layers.get(&id).and_then(|l| l.task);
        self.layers.remove(&id);
        self.z.retain(|l| *l != id);
        let keys: Vec<BufKey> = self.bufs.keys().filter(|k| k.0 == id).cloned().collect();
        for k in &keys {
            let r = self.bufs.get_mut(k).unwrap();
            if !r.sf_released {
                r.owed = true;
            }
            r.evicted = true;
        }
        let mut waiting = vec![];
        if self.up {
            let sub = task.and_then(|t| self.windows.get_mut(&t)).and_then(|w| {
                w.stack.remove(id);
                w.subs.remove(&id)
            });
            if let Some(s) = sub {
                self.destroy_sub(&s)?;
                waiting = keys.clone();
            }
        }
        // not on the wire: nothing reads them
        for k in keys {
            if waiting.contains(&k) {
                continue;
            }
            if let Some(r) = self.bufs.get_mut(&k) {
                r.in_use = false;
            }
            self.release_key(k);
        }
        if !waiting.is_empty() {
            let cb = self.conn.sync()?;
            self.roles.insert(cb, Role::Sync);
            self.syncs.insert(cb, waiting);
        }
        Ok(())
    }

    fn destroy_sub(&mut self, s: &Sub) -> Result<(), Error> {
        let c = &mut self.conn;
        c.request(s.viewport, proto::wp_viewport::req::DESTROY, vec![])?;
        if let Some(a) = s.alpha {
            c.request(a, proto::wp_alpha_modifier_surface_v1::req::DESTROY, vec![])?;
        }
        c.request(s.subsurface, proto::wl_subsurface::req::DESTROY, vec![])?;
        c.request(s.surface, proto::wl_surface::req::DESTROY, vec![])?;
        Ok(())
    }

    // ---- windows -----------------------------------------------------------------------------------------------

    /// Creates the toplevel of a task if the directory knows it and it has layers. `Ok(true)` = it exists.
    fn ensure_window(&mut self, task: i32) -> Result<bool, Error> {
        if !self.up {
            return Ok(false);
        }
        if let Some(w) = self.windows.get(&task) {
            if w.wired() {
                return Ok(true);
            }
        }
        let Some(info) = self.deps.windows.window_for_task(task) else { return Ok(false) };
        let scale = self.cfg.scale_override.unwrap_or(120);
        let (surface, xdg, toplevel, viewport) = {
            let g = &self.g;
            let c = &mut self.conn;
            let surface = c.create(g.compositor, proto::wl_compositor::req::CREATE_SURFACE, &proto::wl_surface::INTERFACE, |id| vec![Value::NewId(id)])?;
            let xdg = c.create(g.wm_base, proto::xdg_wm_base::req::GET_XDG_SURFACE, &proto::xdg_surface::INTERFACE, |id| vec![Value::NewId(id), Value::Object(surface)])?;
            let toplevel = c.create(xdg, proto::xdg_surface::req::GET_TOPLEVEL, &proto::xdg_toplevel::INTERFACE, |id| vec![Value::NewId(id)])?;
            c.request(toplevel, proto::xdg_toplevel::req::SET_TITLE, vec![Value::str(&info.title)])?;
            c.request(toplevel, proto::xdg_toplevel::req::SET_APP_ID, vec![Value::str(&info.app_id())])?;
            let viewport = c.create(g.viewporter, proto::wp_viewporter::req::GET_VIEWPORT, &proto::wp_viewport::INTERFACE, |id| vec![Value::NewId(id), Value::Object(surface)])?;
            (surface, xdg, toplevel, viewport)
        };
        let fractional = match self.g.fractional {
            Some(m) => Some(self.conn.create(m, proto::wp_fractional_scale_manager_v1::req::GET_FRACTIONAL_SCALE, &proto::wp_fractional_scale_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(surface)])?),
            None => None,
        };
        let mut deco = 0;
        if let Some(m) = self.g.deco_mgr {
            // a compositor that draws title bars (KDE, wlroots, Weston) gets to draw them; GNOME answers client-side: no bar
            let d = self.conn.create(m, proto::zxdg_decoration_manager_v1::req::GET_TOPLEVEL_DECORATION, &proto::zxdg_toplevel_decoration_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(toplevel)])?;
            self.conn.request(d, proto::zxdg_toplevel_decoration_v1::req::SET_MODE, vec![Value::Uint(proto::zxdg_toplevel_decoration_v1::mode::SERVER_SIDE)])?;
            deco = d;
        }
        self.roles.insert(xdg, Role::XdgSurface(task));
        self.roles.insert(toplevel, Role::Toplevel(task));
        if let Some(f) = fractional {
            self.roles.insert(f, Role::Fractional(task));
        }
        // the initial commit without a buffer: the compositor answers with the first configure
        self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
        self.stats.wayland_commits += 1;
        let (logical, inhibit) = match self.windows.get(&task) {
            Some(w) => (w.logical, w.inhibit),
            None => ((0, 0), false),
        };
        let mut w = Window {
            info,
            surface,
            xdg,
            toplevel,
            deco,
            viewport,
            fractional,
            inhibitor: None,
            subs: HashMap::new(),
            stack: Stack::new(),
            backdrop_size: None,
            configured: false,
            scale120: scale,
            frac120: 0,
            int_scale: 0,
            logical,
            pend_size: (0, 0),
            pend_states: WindowStates::default(),
            reported: self.windows.get(&task).and_then(|w| w.reported),
            inhibit,
        };
        if inhibit {
            w.inhibitor = self.make_inhibitor(surface)?;
        }
        if self.windows.insert(task, w).is_none() {
            self.stats.windows += 1;
        }
        trace!("window for task {task} created (surface {surface})");
        Ok(true)
    }

    fn make_inhibitor(&mut self, surface: u32) -> Result<Option<u32>, Error> {
        match self.g.idle {
            Some(m) => Ok(Some(self.conn.create(m, proto::zwp_idle_inhibit_manager_v1::req::CREATE_INHIBITOR, &proto::zwp_idle_inhibitor_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(surface)])?)),
            None => {
                self.warn_once("idle-inhibit", "the compositor has no zwp_idle_inhibit_manager_v1: keep-screen-on is ignored");
                Ok(None)
            }
        }
    }

    fn warn_once(&mut self, key: &'static str, msg: &str) {
        if self.warned.insert(key) {
            eprintln!("rbwayland: {msg}");
        }
    }

    /// A task's directory entry changed (title, app id, removal) or appeared.
    pub fn window_changed(&mut self, task: i32) {
        let r = self.window_changed_inner(task);
        self.check(r);
    }

    fn window_changed_inner(&mut self, task: i32) -> Result<(), Error> {
        let info = self.deps.windows.window_for_task(task);
        match (self.windows.contains_key(&task), info) {
            (true, None) => self.destroy_window(task),
            (true, Some(info)) => {
                let w = self.windows.get_mut(&task).unwrap();
                let (title_changed, app_changed) = (w.info.title != info.title, w.info.app_id() != info.app_id());
                w.info = info.clone();
                if self.up && w.wired() {
                    let top = w.toplevel;
                    if title_changed {
                        self.conn.request(top, proto::xdg_toplevel::req::SET_TITLE, vec![Value::str(&info.title)])?;
                    }
                    if app_changed {
                        self.conn.request(top, proto::xdg_toplevel::req::SET_APP_ID, vec![Value::str(&info.app_id())])?;
                    }
                    Ok(())
                } else {
                    Ok(())
                }
            }
            (false, Some(_)) => self.sync_window(task, None).map(|_| ()),
            (false, None) => Ok(()),
        }
    }

    fn destroy_window(&mut self, task: i32) -> Result<(), Error> {
        let Some(mut w) = self.windows.remove(&task) else { return Ok(()) };
        // input focus in a window that is going away
        for f in [&mut self.inp.ptr_task, &mut self.inp.kb_task, &mut self.inp.text_task, &mut self.inp.axis_task] {
            if *f == Some(task) {
                *f = None;
            }
        }
        self.inp.touch_tasks.retain(|_, t| *t != task);
        // presents that were waiting for this window will never come
        let now = monotonic_ns();
        let cbs: Vec<u32> = self.frame_cbs.iter().filter(|(_, f)| f.task == task).map(|(k, _)| *k).collect();
        for cb in cbs {
            if let Some(f) = self.frame_cbs.remove(&cb) {
                if let Some(c) = f.commit {
                    self.track_done(c, now);
                }
            }
            self.roles.remove(&cb);
            if self.pacing.as_ref().is_some_and(|p| p.cb == cb) {
                self.pacing = None;
            }
        }
        let fbs: Vec<u32> = self.feedbacks.iter().filter(|(_, (_, t))| *t == task).map(|(k, _)| *k).collect();
        for fb in fbs {
            if let Some((c, _)) = self.feedbacks.remove(&fb) {
                self.track_done(c, now);
            }
        }
        let mut waiting = vec![];
        if self.up && w.wired() {
            for (_, s) in std::mem::take(&mut w.subs) {
                self.destroy_sub(&s)?;
            }
            let c = &mut self.conn;
            if let Some(i) = w.inhibitor {
                c.request(i, proto::zwp_idle_inhibitor_v1::req::DESTROY, vec![])?;
            }
            if let Some(f) = w.fractional {
                c.request(f, proto::wp_fractional_scale_v1::req::DESTROY, vec![])?;
                self.roles.remove(&f);
            }
            c.request(w.viewport, proto::wp_viewport::req::DESTROY, vec![])?;
            if w.deco != 0 {
                c.request(w.deco, proto::zxdg_toplevel_decoration_v1::req::DESTROY, vec![])?;
            }
            c.request(w.toplevel, proto::xdg_toplevel::req::DESTROY, vec![])?;
            c.request(w.xdg, proto::xdg_surface::req::DESTROY, vec![])?;
            c.request(w.surface, proto::wl_surface::req::DESTROY, vec![])?;
            self.roles.remove(&w.xdg);
            self.roles.remove(&w.toplevel);
            waiting = self.bufs.iter().filter(|(_, r)| r.in_use && self.layers.get(&r.layer).is_some_and(|l| l.task == Some(task))).map(|(k, _)| *k).collect();
        }
        if !waiting.is_empty() {
            let cb = self.conn.sync()?;
            self.roles.insert(cb, Role::Sync);
            self.syncs.insert(cb, waiting);
        }
        trace!("window for task {task} destroyed");
        Ok(())
    }

    pub fn set_idle_inhibit(&mut self, task: i32, on: bool) {
        let r = (|| {
            let Some(w) = self.windows.get_mut(&task) else { return Ok(()) };
            w.inhibit = on;
            if !self.up || !w.wired() {
                return Ok(());
            }
            match (on, w.inhibitor) {
                (true, None) => {
                    let s = w.surface;
                    let i = self.make_inhibitor(s)?;
                    self.windows.get_mut(&task).unwrap().inhibitor = i;
                }
                (false, Some(i)) => {
                    w.inhibitor = None;
                    self.conn.request(i, proto::zwp_idle_inhibitor_v1::req::DESTROY, vec![])?;
                }
                _ => {}
            }
            Ok(())
        })();
        self.check(r);
    }

    fn window_origin(&self, task: i32) -> (i32, i32) {
        if let Some(o) = self.windows.get(&task).and_then(|w| w.info.origin) {
            return o;
        }
        // the root layer of the task: the one with the lowest id whose parent is not in the task
        let mut best: Option<(LayerId, (i32, i32))> = None;
        for (id, l) in &self.layers {
            if l.task != Some(task) {
                continue;
            }
            let parent_in_task = l.snap.parent.and_then(|p| self.layers.get(&p)).is_some_and(|p| p.task == Some(task));
            if !parent_in_task && best.is_none_or(|(b, _)| *id < b) {
                best = Some((*id, (l.snap.transform.tx.round() as i32, l.snap.transform.ty.round() as i32)));
            }
        }
        best.map(|b| b.1).unwrap_or((0, 0))
    }

    /// Brings the wire state of a window in line with the model and commits it (`commit` = the rbsf commit
    /// whose presentation to track).
    fn sync_window(&mut self, task: i32, commit: Option<u64>) -> Result<bool, Error> {
        if !self.up {
            return Ok(false);
        }
        let has_layers = self.layers.values().any(|l| l.task == Some(task));
        if !has_layers && !self.windows.contains_key(&task) {
            return Ok(false);
        }
        if !self.ensure_window(task)? {
            return Ok(false);
        }
        if !self.windows[&task].configured {
            return Ok(false);
        }
        let (scale, logical, surface) = {
            let w = &self.windows[&task];
            (w.scale120, w.logical, w.surface)
        };
        let (wpx, hpx) = (to_pixels(logical.0, scale), to_pixels(logical.1, scale));
        let origin = self.window_origin(task);
        let clip = FloatRect { left: origin.0 as f32, top: origin.1 as f32, right: (origin.0 + wpx) as f32, bottom: (origin.1 + hpx) as f32 };

        // desired layers, bottom to top
        let order: Vec<LayerId> = self.z.iter().filter(|l| self.layers.get(l).is_some_and(|r| r.task == Some(task))).copied().collect();
        let mut want: Vec<(LayerId, Placement, Desired)> = vec![];
        for id in order {
            let snap = self.layers[&id].snap.clone();
            if snap.kind == LayerKind::Mirror || snap.kind == LayerKind::Container {
                continue;
            }
            match snap.kind {
                LayerKind::Effect if snap.buffer.is_none() => {
                    let Some(p) = geom::place(&snap, false, Some(clip)) else { continue };
                    let Some(c) = p.color else { continue };
                    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
                    let argb = (q(c[3]) << 24) | (q(c[0]) << 16) | (q(c[1]) << 8) | q(c[2]);
                    want.push((id, p, Desired::Solid(argb)));
                }
                _ => {
                    let Some(b) = snap.buffer.as_ref() else { continue };
                    let key = (id, b.buffer_id);
                    let opaque = self.bufs.get(&key).and_then(|r| r.desc.as_ref().ok()).is_some_and(|d| fourcc_is_opaque(d.drm_fourcc));
                    let Some(p) = geom::place(&snap, opaque, Some(clip)) else { continue };
                    want.push((id, p, Desired::Buffer(key, b.frame_number)));
                }
            }
        }

        let mut changed = false;
        let mut used = vec![];
        for (id, p, d) in want {
            // the compositor must be able to read it: import now
            let wl = match &d {
                Desired::Buffer(k, _) => match self.ensure_wl_buffer(*k) {
                    Some(w) => w,
                    None => continue,
                },
                Desired::Solid(argb) => self.solid_buffer(*argb)?,
            };
            changed |= self.update_sub(task, id, &p, &d, wl, origin, scale)?;
            used.push(id);
        }
        // layers that are no longer drawn: unmap
        let others: Vec<LayerId> = self.windows[&task].subs.keys().filter(|k| !used.contains(k)).cloned().collect();
        for id in &others {
            changed |= self.unmap_sub(task, *id)?;
        }
        // stacking: unmapped ones at the bottom (invisible anyway), the drawn ones in z order
        let mut full = others.clone();
        full.sort();
        full.extend(used.iter().copied());
        let places = {
            let w = self.windows.get_mut(&task).unwrap();
            if w.stack.items.len() == full.len() { w.stack.reorder(&full) } else { vec![] }
        };
        for p in places {
            let (sub, sibling) = {
                let w = &self.windows[&task];
                (w.subs[&p.item].subsurface, p.above.map(|a| w.subs[&a].surface).unwrap_or(w.surface))
            };
            self.conn.request(sub, proto::wl_subsurface::req::PLACE_ABOVE, vec![Value::Object(sibling)])?;
            changed = true;
        }
        // the backdrop: the window's size
        let w = &self.windows[&task];
        if w.backdrop_size != Some(logical) && logical.0 > 0 && logical.1 > 0 {
            let (vp, xdg, top) = (w.viewport, w.xdg, w.surface);
            let had = w.backdrop_size.is_some();
            let bd = self.backdrop;
            let c = &mut self.conn;
            if !had {
                c.request(top, proto::wl_surface::req::ATTACH, vec![Value::Object(bd), Value::Int(0), Value::Int(0)])?;
                c.request(top, proto::wl_surface::req::DAMAGE_BUFFER, vec![Value::Int(0), Value::Int(0), Value::Int(1), Value::Int(1)])?;
            }
            c.request(vp, proto::wp_viewport::req::SET_DESTINATION, vec![Value::Int(logical.0), Value::Int(logical.1)])?;
            c.request(xdg, proto::xdg_surface::req::SET_WINDOW_GEOMETRY, vec![Value::Int(0), Value::Int(0), Value::Int(logical.0), Value::Int(logical.1)])?;
            self.windows.get_mut(&task).unwrap().backdrop_size = Some(logical);
            changed = true;
        }
        if changed {
            self.commit_window(task, surface, commit)?;
        }
        Ok(changed)
    }

    /// The frame callback / presentation feedback / commit of a window's own surface.
    fn commit_window(&mut self, task: i32, surface: u32, commit: Option<u64>) -> Result<(), Error> {
        // a compositor that does not answer (hidden window) must not make us pile callbacks up
        let pacing = self.vsync_wanted && self.pacing.is_none() && !self.power_off && self.frame_cbs.len() < 32;
        let track_by_frame = commit.is_some() && self.g.presentation.is_none();
        if pacing || track_by_frame {
            let cb = self.conn.create(surface, proto::wl_surface::req::FRAME, &proto::wl_callback::INTERFACE, |id| vec![Value::NewId(id)])?;
            self.roles.insert(cb, Role::Frame);
            self.frame_cbs.insert(cb, FrameCb { commit: if track_by_frame { commit } else { None }, task });
            if pacing {
                self.pacing = Some(Pacing { cb, deadline: Instant::now() + self.tick_delay() });
                self.fallback_deadline = None;
            }
            if track_by_frame {
                if let Some(t) = self.tracks.get_mut(&commit.unwrap()) {
                    t.outstanding += 1;
                }
            }
        }
        if let (Some(c), Some(p)) = (commit, self.g.presentation) {
            let fb = self.conn.create(p, proto::wp_presentation::req::FEEDBACK, &proto::wp_presentation_feedback::INTERFACE, |id| vec![Value::Object(surface), Value::NewId(id)])?;
            self.roles.insert(fb, Role::Feedback);
            self.feedbacks.insert(fb, (c, task));
            if let Some(t) = self.tracks.get_mut(&c) {
                t.outstanding += 1;
            }
        }
        wtrace!("wl-commit task {task} sf-commit {commit:?} pacing {pacing}");
        self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
        self.stats.wayland_commits += 1;
        if commit.is_some() {
            let now = monotonic_ns();
            if let Some(last) = self.last_frame_commit_ns {
                let gap = (now - last).max(0) as u64;
                if gap < 500_000_000 {
                    let bin = match gap {
                        0..=8_400_000 => 0,
                        8_400_001..=16_800_000 => 1,
                        16_800_001..=25_000_000 => 2,
                        25_000_001..=33_400_000 => 3,
                        _ => 4,
                    };
                    self.stats.gaps[bin] += 1;
                    self.stats.gap_max_ns = self.stats.gap_max_ns.max(gap);
                    if wstats_on() {
                        self.gap_samples.push((gap / 1000) as u32);
                    }
                }
            }
            self.last_frame_commit_ns = Some(now);
            self.report_gaps();
        }
        Ok(())
    }

    /// `RB_WLSTATS=1`: every 2 s, the percentiles of the spacing of the frame commits of that period (frame-time evidence).
    fn report_gaps(&mut self) {
        if !wstats_on() || self.last_report.elapsed() < Duration::from_secs(2) || self.gap_samples.len() < 4 {
            return;
        }
        let mut v = std::mem::take(&mut self.gap_samples);
        v.sort_unstable();
        let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0;
        let over = v.iter().filter(|g| **g > 20_000).count();
        eprintln!(
            "rbwayland: frames: {} commits in {:.1} s ({:.1}/s); gap ms p50 {:.1} p95 {:.1} p99 {:.1} max {:.1}; {} over 20 ms; vsync ticks {} (frame cb) {} (fallback), period {:.2} ms",
            v.len() + 1,
            self.last_report.elapsed().as_secs_f64(),
            (v.len() + 1) as f64 / self.last_report.elapsed().as_secs_f64(),
            q(0.5),
            q(0.95),
            q(0.99),
            *v.last().unwrap() as f64 / 1000.0,
            over,
            self.stats.vsyncs_frame,
            self.stats.vsyncs_fallback,
            self.period_ns as f64 / 1e6
        );
        self.last_report = Instant::now();
    }

    fn unmap_sub(&mut self, task: i32, id: LayerId) -> Result<bool, Error> {
        let w = self.windows.get_mut(&task).unwrap();
        let Some(s) = w.subs.get_mut(&id) else { return Ok(false) };
        if s.ap.buffer.is_none() {
            return Ok(false);
        }
        s.ap.buffer = None;
        let surface = s.surface;
        self.conn.request(surface, proto::wl_surface::req::ATTACH, vec![Value::Object(0), Value::Int(0), Value::Int(0)])?;
        self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
        Ok(true)
    }

    /// Creates the subsurface of a layer on first use.
    fn ensure_sub(&mut self, task: i32, id: LayerId) -> Result<(), Error> {
        if self.windows[&task].subs.contains_key(&id) {
            return Ok(());
        }
        let parent = self.windows[&task].surface;
        let g = &self.g;
        let c = &mut self.conn;
        let surface = c.create(g.compositor, proto::wl_compositor::req::CREATE_SURFACE, &proto::wl_surface::INTERFACE, |i| vec![Value::NewId(i)])?;
        let subsurface = c.create(g.subcompositor, proto::wl_subcompositor::req::GET_SUBSURFACE, &proto::wl_subsurface::INTERFACE, |i| vec![Value::NewId(i), Value::Object(surface), Value::Object(parent)])?;
        let viewport = c.create(g.viewporter, proto::wp_viewporter::req::GET_VIEWPORT, &proto::wp_viewport::INTERFACE, |i| vec![Value::NewId(i), Value::Object(surface)])?;
        if self.deps.input.is_some() {
            // the layers never take pointer / touch input themselves: it all goes to the toplevel surface, in window coordinates
            let region = c.create(g.compositor, proto::wl_compositor::req::CREATE_REGION, &proto::wl_region::INTERFACE, |i| vec![Value::NewId(i)])?;
            c.request(surface, proto::wl_surface::req::SET_INPUT_REGION, vec![Value::Object(region)])?;
            c.request(region, proto::wl_region::req::DESTROY, vec![])?;
        }
        let alpha = match g.alpha {
            Some(m) => Some(c.create(m, proto::wp_alpha_modifier_v1::req::GET_SURFACE, &proto::wp_alpha_modifier_surface_v1::INTERFACE, |i| vec![Value::NewId(i), Value::Object(surface)])?),
            None => None,
        };
        let w = self.windows.get_mut(&task).unwrap();
        w.subs.insert(id, Sub { surface, subsurface, viewport, alpha, ap: Applied { alpha: u32::MAX, ..Default::default() } });
        w.stack.push(id);
        Ok(())
    }

    /// Diffs one layer against what the compositor has. Returns true if anything was sent.
    #[allow(clippy::too_many_arguments)]
    fn update_sub(&mut self, task: i32, id: LayerId, p: &Placement, d: &Desired, wl: u32, origin: (i32, i32), scale: u32) -> Result<bool, Error> {
        self.ensure_sub(task, id)?;
        let local = IRect { x0: p.dst.x0 - origin.0, y0: p.dst.y0 - origin.1, x1: p.dst.x1 - origin.0, y1: p.dst.y1 - origin.1 };
        let (x, y, w, h) = rect_to_logical(local, scale);
        if wtrace_on() {
            let sn = &self.layers[&id].snap;
            wtrace!("sub task {task} layer {id:?} '{}' dst {:?} origin {origin:?} -> local {x},{y} {w}x{h}; transform tx {} ty {} bounds {:?} clip {:?} parent {:?}", sn.name, p.dst, sn.transform.tx, sn.transform.ty, sn.bounds, sn.clip, sn.parent);
        }
        let frame = match d {
            Desired::Buffer(_, f) => *f,
            Desired::Solid(_) => 0,
        };
        let want = Applied {
            pos: (x, y),
            dst: (w, h),
            src: p.src.map(|s| [to_fixed(s[0]), to_fixed(s[1]), to_fixed(s[2]), to_fixed(s[3])]),
            transform: p.buffer_transform,
            opaque: if p.opaque { Some((w, h)) } else { None },
            alpha: if self.g.alpha.is_some() && p.color.is_none() { (p.alpha.clamp(0.0, 1.0) as f64 * u32::MAX as f64).round() as u32 } else { u32::MAX },
            buffer: Some((wl, frame)),
        };
        if p.color.is_none() && p.alpha < 0.999 && self.g.alpha.is_none() {
            self.warn_once("alpha", "the compositor has no wp_alpha_modifier_v1: layer alpha below 1 is shown opaque");
        }
        let sub = self.windows[&task].subs.get(&id).map(|s| (s.surface, s.subsurface, s.viewport, s.alpha, s.ap.clone())).unwrap();
        let (surface, subsurface, viewport, alpha, ap) = sub;
        let c = &mut self.conn;
        let mut sent = false;
        if want.pos != ap.pos {
            c.request(subsurface, proto::wl_subsurface::req::SET_POSITION, vec![Value::Int(x), Value::Int(y)])?;
            sent = true;
        }
        if want.dst != ap.dst {
            c.request(viewport, proto::wp_viewport::req::SET_DESTINATION, vec![Value::Int(w), Value::Int(h)])?;
            sent = true;
        }
        if want.src != ap.src {
            let v = match want.src {
                Some(s) => s.iter().map(|f| Value::Fixed(*f)).collect(),
                None => (0..4).map(|_| Value::Fixed(-256)).collect(),
            };
            c.request(viewport, proto::wp_viewport::req::SET_SOURCE, v)?;
            sent = true;
        }
        if want.transform != ap.transform {
            c.request(surface, proto::wl_surface::req::SET_BUFFER_TRANSFORM, vec![Value::Int(want.transform as i32)])?;
            sent = true;
        }
        if want.opaque != ap.opaque {
            match want.opaque {
                Some((ow, oh)) => {
                    let region = c.create(self.g.compositor, proto::wl_compositor::req::CREATE_REGION, &proto::wl_region::INTERFACE, |i| vec![Value::NewId(i)])?;
                    c.request(region, proto::wl_region::req::ADD, vec![Value::Int(0), Value::Int(0), Value::Int(ow), Value::Int(oh)])?;
                    c.request(surface, proto::wl_surface::req::SET_OPAQUE_REGION, vec![Value::Object(region)])?;
                    c.request(region, proto::wl_region::req::DESTROY, vec![])?;
                }
                None => c.request(surface, proto::wl_surface::req::SET_OPAQUE_REGION, vec![Value::Object(0)])?,
            }
            sent = true;
        }
        if let Some(a) = alpha {
            if want.alpha != ap.alpha {
                c.request(a, proto::wp_alpha_modifier_surface_v1::req::SET_MULTIPLIER, vec![Value::Uint(want.alpha)])?;
                sent = true;
            }
        }
        if want.buffer != ap.buffer {
            c.request(surface, proto::wl_surface::req::ATTACH, vec![Value::Object(wl), Value::Int(0), Value::Int(0)])?;
            c.request(surface, proto::wl_surface::req::DAMAGE_BUFFER, vec![Value::Int(0), Value::Int(0), Value::Int(i32::MAX), Value::Int(i32::MAX)])?;
            if let Desired::Buffer(k, _) = d {
                if let Some(r) = self.bufs.get_mut(k) {
                    r.in_use = true;
                }
            }
            sent = true;
        }
        if sent {
            c.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
            self.windows.get_mut(&task).unwrap().subs.get_mut(&id).unwrap().ap = want;
        }
        Ok(sent)
    }

    // ---- buffers on the wire -----------------------------------------------------------------------------------

    fn ensure_wl_buffer(&mut self, key: BufKey) -> Option<u32> {
        let r = self.bufs.get(&key)?;
        if let Some(w) = r.wl {
            return Some(w);
        }
        if r.failed {
            return None;
        }
        let res = self.import(key);
        match res {
            Ok(w) => {
                let r = self.bufs.get_mut(&key).unwrap();
                r.wl = Some(w);
                self.roles.insert(w, Role::Buffer(key));
                Some(w)
            }
            Err(e) => {
                eprintln!("rbwayland: cannot import buffer {:#x} of layer {}: {e}", key.1, key.0);
                self.stats.import_failures += 1;
                let r = self.bufs.get_mut(&key).unwrap();
                r.failed = true;
                self.calls.push(SfCall::ImportFailed { layer: key.0, buffer: key.1 });
                None
            }
        }
    }

    fn import(&mut self, key: BufKey) -> Result<u32, String> {
        let (gb, desc) = {
            let r = &self.bufs[&key];
            (r.gb.clone(), r.desc.clone()?)
        };
        let h = gb.handle.as_ref().ok_or("no native handle")?;
        let fd0 = h.fds.get(desc.planes[0].fd_index).ok_or("plane without fd")?;
        let looks_like_memfd = fd_kind(fd0.as_raw_fd()).starts_with("/memfd:");
        let dmabuf_ok = self.g.dmabuf.is_some() && self.dmabuf_supports(desc.drm_fourcc, desc.modifier);
        let use_dmabuf = match self.cfg.import {
            ImportPolicy::DmabufOnly => true,
            ImportPolicy::ShmOnly => false,
            ImportPolicy::Auto => dmabuf_ok && !looks_like_memfd,
        };
        if use_dmabuf {
            if !dmabuf_ok {
                return Err(format!("the compositor does not advertise {} modifier {:#x}", fourcc_str(desc.drm_fourcc), desc.modifier));
            }
            let b = self.import_dmabuf(&gb, &desc).map_err(|e| e.to_string())?;
            self.stats.imports_dmabuf += 1;
            Ok(b)
        } else {
            let b = self.import_shm(&gb, &desc)?;
            self.stats.imports_shm += 1;
            Ok(b)
        }
    }

    fn dmabuf_supports(&self, fourcc: u32, modifier: u64) -> bool {
        self.g.dmabuf_mods.contains(&(fourcc, modifier)) || (self.g.dmabuf_mods.contains(&(fourcc, MOD_INVALID)) && modifier == MOD_INVALID)
    }

    fn import_dmabuf(&mut self, gb: &GraphicBuffer, desc: &DmabufDesc) -> Result<u32, Error> {
        let dmabuf = self.g.dmabuf.ok_or_else(|| Error::Usage("no dmabuf".into()))?;
        let h = gb.handle.as_ref().unwrap();
        let c = &mut self.conn;
        let params = c.create(dmabuf, proto::zwp_linux_dmabuf_v1::req::CREATE_PARAMS, &proto::zwp_linux_buffer_params_v1::INTERFACE, |id| vec![Value::NewId(id)])?;
        for (i, p) in desc.planes.iter().enumerate() {
            let fd = h.fds[p.fd_index].try_clone().map_err(Error::Io)?;
            c.request(
                params,
                proto::zwp_linux_buffer_params_v1::req::ADD,
                vec![Value::Fd(fd), Value::Uint(i as u32), Value::Uint(p.offset), Value::Uint(p.stride), Value::Uint((desc.modifier >> 32) as u32), Value::Uint(desc.modifier as u32)],
            )?;
        }
        let buf = c.create(params, proto::zwp_linux_buffer_params_v1::req::CREATE_IMMED, &proto::wl_buffer::INTERFACE, |id| {
            vec![Value::NewId(id), Value::Int(desc.width as i32), Value::Int(desc.height as i32), Value::Uint(desc.drm_fourcc), Value::Uint(0)]
        })?;
        c.request(params, proto::zwp_linux_buffer_params_v1::req::DESTROY, vec![])?;
        Ok(buf)
    }

    fn import_shm(&mut self, gb: &GraphicBuffer, desc: &DmabufDesc) -> Result<u32, String> {
        if desc.planes.len() != 1 {
            return Err("wl_shm cannot take a multi plane buffer".into());
        }
        let format = wl_shm_format(desc.drm_fourcc);
        if !self.g.shm_formats.contains(&format) {
            return Err(format!("wl_shm does not offer {}", fourcc_str(desc.drm_fourcc)));
        }
        let p = &desc.planes[0];
        let fd = gb.handle.as_ref().unwrap().fds[p.fd_index].try_clone().map_err(|e| e.to_string())?;
        let need = p.offset as i64 + p.stride as i64 * desc.height as i64;
        let have = fd_size(fd.as_raw_fd());
        if have < need {
            return Err(format!("the fd holds {have} bytes, the buffer needs {need}"));
        }
        let c = &mut self.conn;
        let shm = self.g.shm;
        let pool = c.create(shm, proto::wl_shm::req::CREATE_POOL, &proto::wl_shm_pool::INTERFACE, |id| vec![Value::NewId(id), Value::Fd(fd), Value::Int(have.min(i32::MAX as i64) as i32)]).map_err(|e| e.to_string())?;
        let buf = c
            .create(pool, proto::wl_shm_pool::req::CREATE_BUFFER, &proto::wl_buffer::INTERFACE, |id| {
                vec![Value::NewId(id), Value::Int(p.offset as i32), Value::Int(desc.width as i32), Value::Int(desc.height as i32), Value::Int(p.stride as i32), Value::Uint(format)]
            })
            .map_err(|e| e.to_string())?;
        c.request(pool, proto::wl_shm_pool::req::DESTROY, vec![]).map_err(|e| e.to_string())?;
        Ok(buf)
    }

    /// A 1x1 ARGB8888 (premultiplied) buffer of one color, shared between layers.
    fn make_solid_buffer(&mut self, argb: u32) -> Result<u32, Error> {
        let fd = memfd_with(&argb.to_le_bytes()).map_err(Error::Io)?;
        let shm = self.g.shm;
        let c = &mut self.conn;
        let pool = c.create(shm, proto::wl_shm::req::CREATE_POOL, &proto::wl_shm_pool::INTERFACE, |id| vec![Value::NewId(id), Value::Fd(fd), Value::Int(4)])?;
        let buf = c.create(pool, proto::wl_shm_pool::req::CREATE_BUFFER, &proto::wl_buffer::INTERFACE, |id| vec![Value::NewId(id), Value::Int(0), Value::Int(1), Value::Int(1), Value::Int(4), Value::Uint(0)])?;
        c.request(pool, proto::wl_shm_pool::req::DESTROY, vec![])?;
        self.roles.insert(buf, Role::Solid);
        Ok(buf)
    }

    fn solid_buffer(&mut self, argb: u32) -> Result<u32, Error> {
        if argb == 0 {
            return Ok(self.backdrop);
        }
        if let Some(b) = self.solids.get(&argb) {
            return Ok(*b);
        }
        if self.solids.len() >= 128 {
            for (_, b) in std::mem::take(&mut self.solids) {
                self.roles.remove(&b);
                let _ = self.conn.request(b, proto::wl_buffer::req::DESTROY, vec![]);
            }
        }
        let b = self.make_solid_buffer(argb)?;
        self.solids.insert(argb, b);
        Ok(b)
    }

    // ---- vsync -------------------------------------------------------------------------------------------------------

    fn on_vsync_enabled(&mut self, on: bool) -> Result<(), Error> {
        wtrace!("vsync-enabled {on}");
        self.vsync_wanted = on;
        if !on {
            self.pacing = None;
            self.fallback_deadline = None;
            return Ok(());
        }
        if self.up {
            self.arm_pacing()?;
        }
        Ok(())
    }

    /// Makes sure a tick is coming: a frame callback on a mapped window, else the fallback timer.
    fn arm_pacing(&mut self) -> Result<(), Error> {
        if !self.vsync_wanted || !self.up || self.pacing.is_some() || self.power_off {
            return Ok(());
        }
        let target = self.windows.iter().find(|(_, w)| w.wired() && w.configured && w.backdrop_size.is_some()).map(|(t, w)| (*t, w.surface));
        match target {
            Some((t, s)) => {
                // a compositor that never answers the frame callback of an empty commit (wlroots) is only probed now and then: the
                // timer paces, and an empty commit per frame is pure protocol traffic
                let now = monotonic_ns();
                let probe_only = self.last_cb_ns == 0 || now - self.last_cb_ns > 300_000_000;
                self.probe_n = self.probe_n.wrapping_add(1);
                if !probe_only || self.probe_n % 30 == 1 {
                    self.commit_window(t, s, None)?
                }
            }
            None => {}
        }
        if self.pacing.is_none() && self.fallback_deadline.is_none() {
            self.fallback_deadline = Some(Instant::now() + self.tick_delay());
        }
        Ok(())
    }

    /// How long until the next synthetic vsync if no frame callback comes first.
    ///
    /// A compositor may never answer the frame callback of an undamaged commit (wlroots/sway: neither frame callbacks nor presentation
    /// reach us), so the chain cannot depend on it, and a 50 ms fallback would cap the app at 20 fps:
    /// * frame callbacks of the chain arrive (a recent one): the compositor paces, the timer is only a safety net (1.5 periods);
    /// * every window is `suspended` (hidden / minimized / occluded: the compositor sends nothing): `Config::fallback_vsync`;
    /// * otherwise the timer IS the vsync, on a fixed grid of one period (no drift from processing time), locked to the compositor's
    ///   last presentation timestamp when there is one (`anchor + k * period`), so frames land just before a display refresh.
    fn tick_delay(&mut self) -> Duration {
        let now = monotonic_ns();
        let period = self.period_ns.clamp(2_000_000, 100_000_000);
        if self.last_cb_ns != 0 && now - self.last_cb_ns < 300_000_000 {
            self.next_target_ns = 0;
            return Duration::from_nanos((period * 3 / 2) as u64);
        }
        if !self.windows.is_empty() && self.windows.values().all(|w| w.pend_states.suspended) {
            self.next_target_ns = 0;
            return self.cfg.fallback_vsync;
        }
        let mut target = match self.anchor_ns {
            Some(a) if self.last_present_ns != 0 && now - self.last_present_ns < 300_000_000 => a + ((now - a).div_euclid(period) + 1) * period,
            _ if self.grid_ns != 0 && self.grid_ns + period > now => self.grid_ns + period,
            _ => now + period,
        };
        if target - now < 1_500_000 {
            target += period;
        }
        self.next_target_ns = target;
        Duration::from_nanos((target - now) as u64)
    }

    pub fn vsync_wanted(&self) -> bool {
        self.vsync_wanted && self.up && !self.power_off
    }

    /// When the loop must wake up even if nothing arrives.
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut d: Option<Instant> = None;
        let mut take = |t: Instant| d = Some(d.map_or(t, |c| c.min(t)));
        if self.vsync_wanted() {
            if let Some(p) = &self.pacing {
                take(p.deadline);
            } else if let Some(f) = self.fallback_deadline {
                take(f);
            }
        }
        if let Some(s) = self.deferred_since {
            take(s + self.cfg.fence_timeout);
        }
        d
    }

    pub fn on_timer(&mut self, now: Instant) {
        self.resume_deferred();
        if !self.vsync_wanted() {
            return;
        }
        let due = match (&self.pacing, self.fallback_deadline) {
            (Some(p), _) => p.deadline <= now,
            (None, Some(f)) => f <= now,
            (None, None) => false,
        };
        if due {
            self.stats.vsyncs_fallback += 1;
            self.tick();
        }
    }

    /// One rbsf vsync (queued; the runner executes it) and the next frame request.
    fn tick(&mut self) {
        let now = monotonic_ns();
        // the period comes only from the compositor (`wl_output` refresh, presentation feedback `refresh`): a measured tick spacing
        // includes stalls and would make the app run slow for good
        self.last_tick_ns = Some(now);
        // a timer tick keeps its grid slot; a compositor-paced one restarts the grid
        self.grid_ns = if self.next_target_ns != 0 && (now - self.next_target_ns).abs() < 4_000_000 { self.next_target_ns } else { 0 };
        self.ticked = true;
        self.pacing = None;
        self.fallback_deadline = None;
        self.calls.push(SfCall::Vsync { now, ts: now, period: self.period_ns });
        // the next one: after rbsf has had its say (the runner calls `after_tick`)
    }

    /// Called by the runner after the calls were executed and the effects they caused were applied.
    pub fn after_tick(&mut self) {
        if self.ticked || (self.vsync_wanted() && self.pacing.is_none() && self.fallback_deadline.is_none()) {
            self.ticked = false;
        } else {
            return;
        }
        if self.vsync_wanted() && self.pacing.is_none() {
            if let Err(e) = self.arm_pacing() {
                trace!("arm_pacing: {e}");
            }
            if self.pacing.is_none() && self.fallback_deadline.is_none() {
                self.fallback_deadline = Some(Instant::now() + self.tick_delay());
            }
        }
    }

    fn flush_tracks(&mut self) {
        while let Some((&c, t)) = self.tracks.iter().next() {
            if !t.done {
                break;
            }
            let time = t.time_ns;
            self.tracks.remove(&c);
            self.calls.push(SfCall::Presented { commit: c, time });
        }
    }

    fn track_done(&mut self, commit: u64, time_ns: i64) {
        if let Some(t) = self.tracks.get_mut(&commit) {
            t.outstanding = t.outstanding.saturating_sub(1);
            t.time_ns = t.time_ns.max(time_ns);
            if t.outstanding == 0 {
                t.done = true;
            }
        }
        self.flush_tracks();
    }

    // ---- events -----------------------------------------------------------------------------------------------------

    /// Reads the socket and handles every event. `Err` = the connection is dead.
    pub fn read_events(&mut self) -> Result<(), Error> {
        let r = self.conn.read();
        while let Some(ev) = self.conn.next_event() {
            self.on_event(ev);
        }
        r.map(|_| ())
    }

    fn on_event(&mut self, ev: Event) {
        let r = self.on_event_inner(ev);
        self.check(r);
    }

    fn on_event_inner(&mut self, ev: Event) -> Result<(), Error> {
        use proto::*;
        let role = self.roles.get(&ev.object);
        if wtrace_on() && !matches!(ev.iface.name, "wl_pointer" | "wl_touch" | "wl_keyboard") {
            wtrace!("event {}#{} op {}", ev.iface.name, ev.object, ev.opcode);
        }
        match (ev.iface.name, ev.opcode) {
            ("xdg_wm_base", xdg_wm_base::ev::PING) => {
                let wm = self.g.wm_base;
                self.conn.request(wm, xdg_wm_base::req::PONG, vec![Value::Uint(ev.u32(0))])?;
            }
            ("xdg_toplevel", xdg_toplevel::ev::CONFIGURE) => {
                if let Some(Role::Toplevel(t)) = role {
                    let t = *t;
                    let mut st = WindowStates::default();
                    if let Some(Value::Array(a)) = ev.args.get(2) {
                        for ch in a.chunks_exact(4) {
                            match u32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]) {
                                xdg_toplevel::state::MAXIMIZED => st.maximized = true,
                                xdg_toplevel::state::FULLSCREEN => st.fullscreen = true,
                                xdg_toplevel::state::RESIZING => st.resizing = true,
                                xdg_toplevel::state::ACTIVATED => st.activated = true,
                                xdg_toplevel::state::SUSPENDED => st.suspended = true,
                                _ => {}
                            }
                        }
                    }
                    if let Some(w) = self.windows.get_mut(&t) {
                        w.pend_size = (ev.i32(0).max(0), ev.i32(1).max(0));
                        w.pend_states = st;
                    }
                }
            }
            ("xdg_toplevel", xdg_toplevel::ev::CLOSE) => {
                if let Some(Role::Toplevel(t)) = role {
                    self.deps.closes.window_close(*t);
                }
            }
            ("xdg_surface", xdg_surface::ev::CONFIGURE) => {
                if let Some(Role::XdgSurface(t)) = role {
                    let t = *t;
                    self.conn.request(ev.object, xdg_surface::req::ACK_CONFIGURE, vec![Value::Uint(ev.u32(0))])?;
                    self.on_configure(t)?;
                }
            }
            ("wp_fractional_scale_v1", wp_fractional_scale_v1::ev::PREFERRED_SCALE) => {
                if let Some(Role::Fractional(t)) = role {
                    let t = *t;
                    if let Some(w) = self.windows.get_mut(&t) {
                        w.frac120 = ev.u32(0).max(1);
                    }
                    self.rescale(t)?;
                }
            }
            ("wl_surface", wl_surface::ev::PREFERRED_BUFFER_SCALE) => {
                // wlroots / sway announce a scale CHANGE only here (the fractional-scale object keeps the old value), the integer-only
                // compositors never send the other: see `rescale`
                // (any surface of the window: wlroots announces it for the ones that show content, the toplevel itself may be silent)
                let t = self.windows.iter().find(|(_, w)| (w.surface == ev.object) || w.subs.values().any(|s| s.surface == ev.object)).map(|(t, _)| *t);
                if let Some(t) = t {
                    if let Some(w) = self.windows.get_mut(&t) {
                        w.int_scale = ev.i32(0).max(1) as u32;
                    }
                    self.rescale(t)?;
                }
            }
            ("wl_buffer", wl_buffer::ev::RELEASE) => {
                if let Some(Role::Buffer(k)) = role {
                    let k = *k;
                    self.release_key(k);
                }
            }
            ("wl_callback", wl_callback::ev::DONE) => self.on_callback_done(ev.object)?,
            ("wp_presentation_feedback", wp_presentation_feedback::ev::PRESENTED) => {
                let secs = ((ev.u32(0) as u64) << 32) | ev.u32(1) as u64;
                let t = secs as i64 * 1_000_000_000 + ev.u32(2) as i64;
                let t = self.to_monotonic(t);
                let refresh = ev.u32(3);
                if refresh > 0 && (2_000_000..100_000_000).contains(&(refresh as i64)) {
                    self.period_ns = refresh as i64;
                }
                self.last_present_ns = monotonic_ns();
                if t > 0 {
                    self.anchor_ns = Some(t);
                }
                if let Some((c, _)) = self.feedbacks.remove(&ev.object) {
                    wtrace!("presented sf-commit {c} at {} us", t / 1000);
                    self.track_done(c, t);
                }
            }
            ("wp_presentation_feedback", wp_presentation_feedback::ev::DISCARDED) => {
                if let Some((c, _)) = self.feedbacks.remove(&ev.object) {
                    self.track_done(c, monotonic_ns());
                }
            }
            ("wp_presentation", wp_presentation::ev::CLOCK_ID) => self.g.clk_id = ev.u32(0),
            ("wl_shm", wl_shm::ev::FORMAT) => {
                self.g.shm_formats.insert(ev.u32(0));
            }
            ("zwp_linux_dmabuf_v1", zwp_linux_dmabuf_v1::ev::FORMAT) => {
                self.g.dmabuf_mods.insert((ev.u32(0), MOD_INVALID));
            }
            ("zwp_linux_dmabuf_v1", zwp_linux_dmabuf_v1::ev::MODIFIER) => {
                self.g.dmabuf_mods.insert((ev.u32(0), ((ev.u32(1) as u64) << 32) | ev.u32(2) as u64));
            }
            ("wl_output", wl_output::ev::MODE) => {
                self.g.out_pending.width = ev.i32(1);
                self.g.out_pending.height = ev.i32(2);
                self.g.out_pending.refresh_mhz = ev.i32(3);
            }
            ("wl_output", wl_output::ev::SCALE) => self.g.out_pending.scale = ev.i32(0),
            ("wl_output", wl_output::ev::NAME) => self.g.out_pending.name = ev.str(0).to_string(),
            ("wl_output", wl_output::ev::GEOMETRY) => self.g.out_pending.transform = ev.u32(7),
            ("wl_output", wl_output::ev::DONE) => {
                let o = self.g.out_pending.clone();
                if o != self.g.out {
                    if o.refresh_mhz > 10_000 && self.stats.vsyncs_frame == 0 {
                        self.period_ns = 1_000_000_000_000 / o.refresh_mhz as i64;
                    }
                    self.g.out = o.clone();
                    self.deps.outputs.output_changed(&o);
                }
            }
            _ => self.on_input_event(&ev)?,
        }
        Ok(())
    }

    // ---- input (wl_seat, zwp_text_input_v3) -------------------------------------------------------------------------

    fn task_of_surface(&self, surface: u32) -> Option<i32> {
        self.windows.iter().find(|(_, w)| w.surface == surface && surface != 0).map(|(t, _)| *t)
    }

    /// Window pixels of a surface-local fixed-point coordinate.
    fn window_px(&self, task: i32, fx: f64) -> f32 {
        let s = self.windows.get(&task).map_or(120, |w| w.scale120) as f64;
        (fx * s / 120.0) as f32
    }

    fn emit(&self, task: i32, time: u32, e: crate::input::InputEvent) {
        if let Some(i) = &self.deps.input {
            i.input(task, time, e);
        }
    }

    fn on_input_event(&mut self, ev: &Event) -> Result<(), Error> {
        use crate::input::InputEvent as I;
        use proto::*;
        let fx = |i: usize| ev.args.get(i).and_then(Value::as_f64).unwrap_or(0.0);
        match (ev.iface.name, ev.opcode) {
            ("wl_seat", wl_seat::ev::CAPABILITIES) => {
                let caps = ev.u32(0);
                let seat = ev.object;
                if caps & wl_seat::capability::POINTER != 0 && self.inp.pointer == 0 {
                    let p = self.conn.create(seat, wl_seat::req::GET_POINTER, &wl_pointer::INTERFACE, |id| vec![Value::NewId(id)])?;
                    self.roles.insert(p, Role::Pointer);
                    self.inp.pointer = p;
                } else if caps & wl_seat::capability::POINTER == 0 && self.inp.pointer != 0 {
                    self.roles.remove(&self.inp.pointer);
                    self.inp.pointer = 0;
                    if let Some(t) = self.inp.ptr_task.take() {
                        self.emit(t, 0, I::PointerLeave);
                    }
                }
                if caps & wl_seat::capability::KEYBOARD != 0 && self.inp.keyboard == 0 {
                    let k = self.conn.create(seat, wl_seat::req::GET_KEYBOARD, &wl_keyboard::INTERFACE, |id| vec![Value::NewId(id)])?;
                    self.roles.insert(k, Role::Keyboard);
                    self.inp.keyboard = k;
                    if let Some(m) = self.g.text_mgr {
                        let t = self.conn.create(m, zwp_text_input_manager_v3::req::GET_TEXT_INPUT, &zwp_text_input_v3::INTERFACE, |id| vec![Value::NewId(id), Value::Object(seat)])?;
                        self.roles.insert(t, Role::TextInput);
                        self.inp.text = t;
                    }
                } else if caps & wl_seat::capability::KEYBOARD == 0 && self.inp.keyboard != 0 {
                    self.roles.remove(&self.inp.keyboard);
                    self.inp.keyboard = 0;
                    if let Some(t) = self.inp.kb_task.take() {
                        self.emit(t, 0, I::KeyboardLeave);
                    }
                }
                if caps & wl_seat::capability::TOUCH != 0 && self.inp.touch == 0 {
                    let t = self.conn.create(seat, wl_seat::req::GET_TOUCH, &wl_touch::INTERFACE, |id| vec![Value::NewId(id)])?;
                    self.roles.insert(t, Role::Touch);
                    self.inp.touch = t;
                } else if caps & wl_seat::capability::TOUCH == 0 && self.inp.touch != 0 {
                    self.roles.remove(&self.inp.touch);
                    self.inp.touch = 0;
                    for (_, t) in std::mem::take(&mut self.inp.touch_tasks) {
                        self.emit(t, 0, I::TouchCancel);
                    }
                }
                trace!("seat capabilities {caps:#x}");
            }
            ("wl_pointer", wl_pointer::ev::ENTER) => {
                let Some(t) = self.task_of_surface(ev.u32(1)) else { return Ok(()) };
                self.inp.ptr_task = Some(t);
                let (x, y) = (self.window_px(t, fx(2)), self.window_px(t, fx(3)));
                self.emit(t, 0, I::PointerEnter { x, y });
            }
            ("wl_pointer", wl_pointer::ev::LEAVE) => {
                if let Some(t) = self.inp.ptr_task.take() {
                    self.emit(t, 0, I::PointerLeave);
                }
            }
            ("wl_pointer", wl_pointer::ev::MOTION) => {
                if let Some(t) = self.inp.ptr_task {
                    let (x, y) = (self.window_px(t, fx(1)), self.window_px(t, fx(2)));
                    self.emit(t, ev.u32(0), I::PointerMotion { x, y });
                }
            }
            ("wl_pointer", wl_pointer::ev::BUTTON) => {
                if let Some(t) = self.inp.ptr_task {
                    self.emit(t, ev.u32(1), I::PointerButton { button: ev.u32(2), pressed: ev.u32(3) == wl_pointer::button_state::PRESSED });
                }
            }
            ("wl_pointer", wl_pointer::ev::AXIS) => {
                let i = (ev.u32(1) == wl_pointer::axis::HORIZONTAL_SCROLL) as usize;
                self.inp.axis.cont[i] += fx(2);
                self.inp.axis.seen = true;
                self.inp.axis_task = self.inp.ptr_task;
            }
            ("wl_pointer", wl_pointer::ev::AXIS_VALUE120) => {
                let i = (ev.u32(0) == wl_pointer::axis::HORIZONTAL_SCROLL) as usize;
                self.inp.axis.v120[i] += ev.i32(1);
                self.inp.axis.seen = true;
            }
            ("wl_pointer", wl_pointer::ev::AXIS_DISCRETE) => {
                // pre-v8 compositors: a detent count (only used when no value120 arrives)
                let i = (ev.u32(0) == wl_pointer::axis::HORIZONTAL_SCROLL) as usize;
                if self.g_seat_version() < 8 {
                    self.inp.axis.v120[i] += ev.i32(1) * 120;
                }
                self.inp.axis.seen = true;
            }
            ("wl_pointer", wl_pointer::ev::AXIS_STOP) => self.inp.axis.seen = true,
            ("wl_pointer", wl_pointer::ev::FRAME) => {
                if let (Some((v, h)), Some(t)) = (self.inp.axis.take(), self.inp.axis_task.or(self.inp.ptr_task)) {
                    self.emit(t, 0, I::Scroll { v, h });
                }
            }
            ("wl_keyboard", wl_keyboard::ev::KEYMAP) => {} // the fd is dropped with the event; scancodes are all we need
            ("wl_keyboard", wl_keyboard::ev::ENTER) => {
                let Some(t) = self.task_of_surface(ev.u32(1)) else { return Ok(()) };
                self.inp.kb_task = Some(t);
                let held = match ev.args.get(2) {
                    Some(Value::Array(a)) => a.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect(),
                    _ => vec![],
                };
                self.emit(t, 0, I::KeyboardEnter { held });
            }
            ("wl_keyboard", wl_keyboard::ev::LEAVE) => {
                if let Some(t) = self.inp.kb_task.take() {
                    self.emit(t, 0, I::KeyboardLeave);
                }
            }
            ("wl_keyboard", wl_keyboard::ev::KEY) => {
                if let Some(t) = self.inp.kb_task {
                    // state 2 (repeated, v10) is the compositor repeating: Android's dispatcher repeats by itself
                    match ev.u32(3) {
                        wl_keyboard::key_state::PRESSED => self.emit(t, ev.u32(1), I::Key { scancode: ev.u32(2), pressed: true }),
                        wl_keyboard::key_state::RELEASED => self.emit(t, ev.u32(1), I::Key { scancode: ev.u32(2), pressed: false }),
                        _ => {}
                    }
                }
            }
            ("wl_touch", wl_touch::ev::DOWN) => {
                let Some(t) = self.task_of_surface(ev.u32(2)) else { return Ok(()) };
                let id = ev.i32(3);
                self.inp.touch_tasks.insert(id, t);
                let (x, y) = (self.window_px(t, fx(4)), self.window_px(t, fx(5)));
                self.emit(t, ev.u32(1), I::TouchDown { id, x, y });
            }
            ("wl_touch", wl_touch::ev::MOTION) => {
                let id = ev.i32(1);
                if let Some(t) = self.inp.touch_tasks.get(&id).copied() {
                    let (x, y) = (self.window_px(t, fx(2)), self.window_px(t, fx(3)));
                    self.emit(t, ev.u32(0), I::TouchMotion { id, x, y });
                }
            }
            ("wl_touch", wl_touch::ev::UP) => {
                let id = ev.i32(2);
                if let Some(t) = self.inp.touch_tasks.remove(&id) {
                    self.emit(t, ev.u32(1), I::TouchUp { id });
                }
            }
            ("wl_touch", wl_touch::ev::FRAME) => {
                let mut ts: Vec<i32> = self.inp.touch_tasks.values().copied().collect();
                ts.sort_unstable();
                ts.dedup();
                for t in ts {
                    self.emit(t, 0, I::TouchFrame);
                }
            }
            ("wl_touch", wl_touch::ev::CANCEL) => {
                let mut ts: Vec<i32> = std::mem::take(&mut self.inp.touch_tasks).into_values().collect();
                ts.sort_unstable();
                ts.dedup();
                for t in ts {
                    self.emit(t, 0, I::TouchCancel);
                }
            }
            ("zwp_text_input_v3", zwp_text_input_v3::ev::ENTER) => {
                if let Some(t) = self.task_of_surface(ev.u32(0)) {
                    self.inp.text_task = Some(t);
                    let ti = self.inp.text;
                    self.conn.request(ti, zwp_text_input_v3::req::ENABLE, vec![])?;
                    self.conn.request(ti, zwp_text_input_v3::req::SET_CONTENT_TYPE, vec![Value::Uint(0), Value::Uint(zwp_text_input_v3::content_purpose::NORMAL)])?;
                    self.conn.request(ti, zwp_text_input_v3::req::COMMIT, vec![])?;
                    self.inp.text_serial += 1;
                }
            }
            ("zwp_text_input_v3", zwp_text_input_v3::ev::LEAVE) => {
                self.inp.text_task = None;
                let ti = self.inp.text;
                self.conn.request(ti, zwp_text_input_v3::req::DISABLE, vec![])?;
                self.conn.request(ti, zwp_text_input_v3::req::COMMIT, vec![])?;
                self.inp.text_serial += 1;
            }
            ("zwp_text_input_v3", zwp_text_input_v3::ev::COMMIT_STRING) => {
                self.inp.text_commit = ev.args.first().and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty());
            }
            ("zwp_text_input_v3", zwp_text_input_v3::ev::DELETE_SURROUNDING_TEXT) => self.inp.text_delete = Some((ev.u32(0), ev.u32(1))),
            ("zwp_text_input_v3", zwp_text_input_v3::ev::DONE) => {
                if let Some(t) = self.inp.text_task {
                    if let Some((before, after)) = self.inp.text_delete.take() {
                        self.emit(t, 0, I::DeleteSurrounding { before, after });
                    }
                    if let Some(s) = self.inp.text_commit.take() {
                        self.emit(t, 0, I::Text(s));
                    }
                }
                self.inp.text_delete = None;
                self.inp.text_commit = None;
            }
            _ => {}
        }
        Ok(())
    }

    fn g_seat_version(&self) -> u32 {
        self.g.seat.and_then(|s| self.conn.version_of(s)).unwrap_or(0)
    }

    fn to_monotonic(&self, t: i64) -> i64 {
        if self.g.clk_id == libc::CLOCK_MONOTONIC as u32 {
            return t;
        }
        let read = |id: libc::clockid_t| {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: clock_gettime into a valid timespec.
            unsafe { libc::clock_gettime(id, &mut ts) };
            ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
        };
        t - (read(self.g.clk_id as libc::clockid_t) - read(libc::CLOCK_MONOTONIC))
    }

    fn on_callback_done(&mut self, cb: u32) -> Result<(), Error> {
        match self.roles.remove(&cb) {
            Some(Role::Sync) => {
                for k in self.syncs.remove(&cb).unwrap_or_default() {
                    self.release_key(k);
                }
            }
            Some(Role::Frame) => {
                let f = self.frame_cbs.remove(&cb);
                let now = monotonic_ns();
                if let Some(c) = f.as_ref().and_then(|f| f.commit) {
                    self.track_done(c, now);
                }
                let is_pacing = self.pacing.as_ref().is_some_and(|p| p.cb == cb);
                wtrace!("frame-cb pacing {is_pacing} commit {:?}", f.as_ref().and_then(|f| f.commit));
                if is_pacing {
                    // only the callbacks of OUR pacing commits count: a compositor may answer those of real commits and sit on the rest
                    self.last_cb_ns = now;
                    self.stats.vsyncs_frame += 1;
                    self.tick();
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The window's scale from what the compositor said: the fractional value when it agrees with the integer one (`ceil(frac) == int`,
    /// as mutter and KWin send them together), else the integer one (the fractional value is stale: sway after an output scale change).
    fn rescale(&mut self, t: i32) -> Result<(), Error> {
        if self.cfg.scale_override.is_some() {
            return Ok(());
        }
        let Some(w) = self.windows.get_mut(&t) else { return Ok(()) };
        let eff = effective_scale(w.frac120, w.int_scale, w.scale120);
        if eff != w.scale120 {
            w.scale120 = eff;
            if w.configured {
                self.report_size(t);
                self.sync_window(t, None)?;
            }
        }
        Ok(())
    }

    fn report_size(&mut self, task: i32) {
        let Some(w) = self.windows.get_mut(&task) else { return };
        let size = WindowSize { width_px: to_pixels(w.logical.0, w.scale120), height_px: to_pixels(w.logical.1, w.scale120), scale120: w.scale120, states: w.pend_states };
        if w.reported != Some(size) {
            w.reported = Some(size);
            self.deps.sizes.window_size(task, size);
        }
    }

    fn on_configure(&mut self, task: i32) -> Result<(), Error> {
        let default = self.cfg.default_window_size;
        let scale_override = self.cfg.scale_override;
        {
            let Some(w) = self.windows.get_mut(&task) else { return Ok(()) };
            let (pw, ph) = w.pend_size;
            w.logical = if pw > 0 && ph > 0 {
                (pw, ph)
            } else if w.logical.0 > 0 {
                w.logical
            } else {
                default
            };
            if let Some(s) = scale_override {
                w.scale120 = s;
            }
            w.configured = true;
        }
        self.report_size(task);
        let committed = self.sync_window(task, None)?;
        if !committed {
            // the ack must be followed by a commit even when nothing else changed (xdg_surface.ack_configure)
            let surface = self.windows[&task].surface;
            self.commit_window(task, surface, None)?;
        }
        self.arm_pacing()?;
        Ok(())
    }

    // ---- introspection ------------------------------------------------------------------------------------------------

    pub fn wants_write(&self) -> bool {
        self.conn.wants_write()
    }

    pub fn flush(&mut self) -> Result<bool, Error> {
        self.conn.flush()
    }
}

/// The window scale (x120) from the last fractional (`frac120`) and integer (`int_scale`) announcements (0 = none yet); `current` when there is
/// none. The fractional value wins while it agrees with the integer one (`ceil(frac) == int`, as mutter and KWin send them together); when
/// they disagree the fractional one is stale (wlroots / sway announce a scale change only through `preferred_buffer_scale`).
pub fn effective_scale(frac120: u32, int_scale: u32, current: u32) -> u32 {
    match (frac120, int_scale) {
        (0, 0) => current,
        (f, 0) => f,
        (0, i) => i * 120,
        (f, i) if f.div_ceil(120) == i => f,
        (_, i) => i * 120,
    }
}

pub fn fourcc_str(f: u32) -> String {
    let b = f.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic()) {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("{f:#x}")
    }
}

#[cfg(test)]
mod scale_tests {
    use super::effective_scale;

    #[test]
    fn fractional_scale_wins_while_it_agrees_with_the_integer_one() {
        // mutter at 125 %: fractional 150/120, integer 2
        assert_eq!(effective_scale(150, 2, 120), 150);
        // KWin / mutter at 200 %
        assert_eq!(effective_scale(240, 2, 120), 240);
        // 100 %
        assert_eq!(effective_scale(120, 1, 120), 120);
    }

    #[test]
    fn a_stale_fractional_value_gives_way_to_the_integer_scale_change() {
        // sway: the output went 1 -> 2, only preferred_buffer_scale says so
        assert_eq!(effective_scale(120, 2, 120), 240);
        // and back
        assert_eq!(effective_scale(240, 1, 240), 120);
    }

    #[test]
    fn one_kind_alone_is_used_and_nothing_keeps_the_current_scale() {
        assert_eq!(effective_scale(180, 0, 120), 180);
        assert_eq!(effective_scale(0, 3, 120), 360);
        assert_eq!(effective_scale(0, 0, 150), 150);
    }
}
