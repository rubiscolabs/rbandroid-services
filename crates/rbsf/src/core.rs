//! The SurfaceFlinger state machine: clients, the layer tree, transaction queues and their
//! readiness rules, buffer latching and release, transaction callbacks, display state and the
//! vsync event distribution. Pure: no binder, no threads, no clock of its own (every method that
//! needs the time takes `now` in nanoseconds), no fds opened. Effects come out through
//! [`Core::take_host_effects`] / [`Core::take_client_effects`].
//!
//! References (Android 16 QPR2, `frameworks/native/services/surfaceflinger`):
//! `SurfaceFlinger.cpp` (`setTransactionState` 5359, `transactionReadyTimelineCheck` 5096,
//! `transactionReadyBufferCheck` 5139, `applyTransactionState` 5530, `updateLayerCallbacksAndStats`
//! 5681, `createLayer` 5909), `FrontEnd/TransactionHandler.cpp` (`flushTransactions`),
//! `FrontEnd/RequestedLayerState.cpp` (`merge`), `FrontEnd/LayerLifecycleManager.cpp`
//! (`onHandlesDestroyed`), `Layer.cpp` (`setBuffer`, `releasePreviousBuffer`,
//! `callReleaseBufferCallback`), `TransactionCallbackInvoker.cpp`, `Scheduler/EventThread.cpp`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::aidl::*;
use crate::callbacks::CompositorTiming;
use crate::events::*;
use crate::gbuf::{Fence, FenceStatus, GraphicBuffer};
use crate::host::*;
use crate::layer_state::*;
use crate::txn::FrameTimelineInfo;
use crate::txn::{E_ANIMATION, INVALID_VSYNC_ID};
use crate::wire::{FloatRect, Rect, Region};

// ---- permissions (layer_state_t::Permission) ------------------------------------------------

pub const PERM_ACCESS_SURFACE_FLINGER: u32 = 0x1;
pub const PERM_ROTATE_SURFACE_FLINGER: u32 = 0x2;
pub const PERM_INTERNAL_SYSTEM_WINDOW: u32 = 0x4;
pub const PERM_ALL: u32 = 0x7;

/// `ISurfaceComposerClient` creation flags (ISurfaceComposerClient.aidl).
pub mod create_flags {
    pub const E_HIDDEN: i32 = 0x4;
    pub const E_SKIP_SCREENSHOT: i32 = 0x40;
    pub const E_SECURE: i32 = 0x80;
    pub const E_NON_PREMULTIPLIED: i32 = 0x100;
    pub const E_OPAQUE: i32 = 0x400;
    pub const E_PROTECTED_BY_APP: i32 = 0x800;
    pub const E_PROTECTED_BY_DRM: i32 = 0x1000;
    pub const E_CURSOR_WINDOW: i32 = 0x2000;
    pub const E_NO_COLOR_FILL: i32 = 0x4000;
    pub const E_FX_SURFACE_BUFFER_QUEUE: i32 = 0x0;
    pub const E_FX_SURFACE_EFFECT: i32 = 0x20000;
    pub const E_FX_SURFACE_BUFFER_STATE: i32 = 0x40000;
    pub const E_FX_SURFACE_CONTAINER: i32 = 0x80000;
    pub const E_FX_SURFACE_MASK: i32 = 0xF0000;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NameNotFound,
    BadValue,
    NoMemory,
    PermissionDenied,
    InvalidOperation,
}

impl Error {
    /// The `status_t` SurfaceFlinger would return.
    pub fn status(self) -> i32 {
        use rbbinder::status::*;
        match self {
            Error::NameNotFound => NAME_NOT_FOUND,
            Error::BadValue => BAD_VALUE,
            Error::NoMemory => NO_MEMORY,
            Error::PermissionDenied => PERMISSION_DENIED,
            Error::InvalidOperation => INVALID_OPERATION,
        }
    }
}

// ---- configuration --------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ModeConfig {
    pub id: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: f32,
    pub group: i32,
}

#[derive(Clone, Debug)]
pub struct DisplayConfig {
    pub id: DisplayId,
    pub modes: Vec<ModeConfig>,
    pub active_mode: i32,
    /// dots per inch (`ro.sf.lcd_density` style); density in `StaticDisplayInfo` is dpi/160.
    pub density_dpi: f32,
    pub xdpi: f32,
    pub ydpi: f32,
    pub secure: bool,
    /// `ui::Rotation` of the panel relative to the natural orientation (0..3).
    pub install_orientation: i32,
    pub wide_color: bool,
}

impl DisplayConfig {
    /// A 1080x2340 60 Hz phone panel at 420 dpi (OnePlus 6T like).
    pub fn phone() -> DisplayConfig {
        DisplayConfig {
            id: 0x1_0000_0001,
            modes: vec![ModeConfig { id: 0, width: 1080, height: 2340, refresh_hz: 60.0, group: 0 }],
            active_mode: 0,
            density_dpi: 420.0,
            xdpi: 402.0,
            ydpi: 402.0,
            secure: true,
            install_orientation: 0,
            wide_color: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub display: DisplayConfig,
    /// What `createSurface` returns as `transformHint` (rotation flags of the display).
    pub transform_hint: u32,
    /// `getMaxAcquiredBufferCount`: what BLASTBufferQueue lets the app hold.
    pub max_acquired_buffer_count: u32,
    /// A commit whose present is not reported within this long is completed anyway.
    pub present_timeout_ns: i64,
    /// `TransactionHandler::mTransactionBarrierTtl` (5 s).
    pub barrier_ttl_ns: i64,
    /// A transaction waiting on an unsignaled acquire fence this long makes the buffer's listener
    /// get `onTransactionQueueStalled` (`transactionReadyBufferCheck`, 4 s).
    pub stall_report_ns: i64,
    /// `SurfaceFlinger::MAX_LAYERS`.
    pub max_layers: usize,
    /// `VsyncConfig::kEarlyLatchMaxThreshold`.
    pub early_latch_max_threshold_ns: i64,
    pub max_vsync_tokens: usize,
    /// A window's own BLAST layer (an app's `ViewRootImpl` buffers, not a `SurfaceView`'s) is NEVER scaled to its destination frame: SurfaceFlinger
    /// would stretch an old-size buffer over the new frame while a window is being resized; a desktop shows it 1:1 at the top left, cropped to the
    /// frame (the compositor fills what the buffer does not cover with the window's background).
    pub unscaled_window_layers: bool,
}

/// A window's own BLAST layer: `VRI[title]#n(BLAST Consumer)n`. `SurfaceView` (and other) BLAST layers are scaled by SurfaceFlinger as always
/// (a video is not the size of its view).
pub fn is_window_blast_layer(name: &str) -> bool {
    name.contains("(BLAST Consumer)") && !name.contains("SurfaceView") && !name.contains("Background for")
}

impl Default for Config {
    fn default() -> Self {
        Config {
            display: DisplayConfig::phone(),
            transform_hint: 0,
            max_acquired_buffer_count: 2,
            present_timeout_ns: 250_000_000,
            barrier_ttl_ns: 5_000_000_000,
            stall_report_ns: 4_000_000_000,
            max_layers: 4096,
            early_latch_max_threshold_ns: 100_000_000,
            max_vsync_tokens: 500,
            unscaled_window_layers: false,
        }
    }
}

// ---- inputs ---------------------------------------------------------------------------------

/// One `layer_state_t` of a transaction with its binders resolved by the adapter.
#[derive(Clone, Debug)]
pub struct ResolvedState {
    pub state: LayerState,
    /// The layer the `surface` handle names (None = unknown or already destroyed).
    pub layer_id: Option<LayerId>,
    /// Valid iff `what & E_REPARENT`: the new parent (None = detach).
    pub parent: Option<LayerId>,
    /// Valid iff `what & E_RELATIVE_LAYER_CHANGED`.
    pub relative_parent: Option<LayerId>,
    pub listeners: Vec<(ListenerKey, Vec<CallbackId>)>,
    /// `BufferData::releaseBufferListener`
    pub release_listener: Option<ListenerKey>,
    /// `BufferData::cachedBuffer.token`
    pub cache_token: Option<BinderKey>,
    /// Valid iff `what & E_BUFFER_RELEASE_CHANNEL_CHANGED`: the adapter's id for the socket.
    pub release_channel: Option<ChannelId>,
    /// Filled by the core from `state.buffer_data` and the client cache.
    pub buffer: Option<Arc<GraphicBuffer>>,
}

impl ResolvedState {
    pub fn new(state: LayerState, layer_id: Option<LayerId>) -> ResolvedState {
        ResolvedState {
            state,
            layer_id,
            parent: None,
            relative_parent: None,
            listeners: vec![],
            release_listener: None,
            cache_token: None,
            release_channel: None,
            buffer: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TxDisplay {
    pub token: BinderKey,
    pub state: TxDisplayState,
}

#[derive(Clone, Debug)]
pub struct Transaction {
    pub id: u64,
    pub flags: u32,
    pub desired_present_time: i64,
    pub is_auto_timestamp: bool,
    pub frame_timeline: FrameTimelineInfo,
    pub apply_token: BinderKey,
    pub pid: i32,
    pub uid: i32,
    pub permissions: u32,
    pub states: Vec<ResolvedState>,
    pub displays: Vec<TxDisplay>,
    /// `mUncacheBuffers`: (cache token, cache id)
    pub uncache: Vec<(BinderKey, u64)>,
    pub has_listener_callbacks: bool,
    pub listener_callbacks: Vec<(ListenerKey, Vec<CallbackId>)>,
    pub barriers: Vec<TransactionBarrier>,
}

impl Transaction {
    pub fn new(id: u64, apply_token: BinderKey) -> Transaction {
        Transaction {
            id,
            flags: 0,
            desired_present_time: 0,
            is_auto_timestamp: true,
            frame_timeline: FrameTimelineInfo::default(),
            apply_token,
            pid: 0,
            uid: 0,
            permissions: PERM_ALL,
            states: vec![],
            displays: vec![],
            uncache: vec![],
            has_listener_callbacks: false,
            listener_callbacks: vec![],
            barriers: vec![],
        }
    }
}

// ---- internal state -------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Slot {
    buffer: Arc<GraphicBuffer>,
    frame_number: u64,
    acquire: Fence,
    listener: Option<ListenerKey>,
}

/// A buffer that left the screen (or never reached it) and still must be released.
#[derive(Clone, Debug)]
struct Awaiting {
    layer_id: LayerId,
    buffer_id: u64,
    frame_number: u64,
    listener: Option<ListenerKey>,
    channel: Option<ChannelId>,
    /// the commit that displaced it (the stats of its transactions may carry the release)
    displaced_in: u64,
    /// set when the host released it before the stats were sent
    released: Option<Fence>,
}

#[derive(Debug)]
#[allow(dead_code)] // kept for dumps and the next steps of the port
struct Layer {
    id: LayerId,
    name: String,
    client: ClientId,
    owner_pid: i32,
    owner_uid: i32,
    kind: LayerKind,
    handle_alive: bool,
    can_be_root: bool,
    parent: Option<LayerId>,
    relative_parent: Option<LayerId>,
    mirror_of: Option<LayerId>,
    state: LayerState,
    protected: bool,
    pending: Option<Slot>,
    current: Option<Slot>,
    channel: Option<ChannelId>,
    previous_frame_number: u64,
    barrier_producer_id: u32,
    barrier_frame_number: u64,
    awaiting: Vec<Awaiting>,
    dirty: bool,
}

impl Layer {
    fn hidden(&self) -> bool {
        self.state.flags & layer_flags::E_LAYER_HIDDEN != 0
    }
    fn alpha(&self) -> f32 {
        self.state.color[3]
    }
    fn has_color_fill(&self) -> bool {
        self.state.color[0] >= 0.0 && self.state.color[1] >= 0.0 && self.state.color[2] >= 0.0
    }
    fn has_something_to_draw(&self) -> bool {
        match self.kind {
            LayerKind::Container | LayerKind::Mirror => false,
            _ => {
                self.current.is_some()
                    || (self.has_color_fill() && self.kind == LayerKind::Effect)
                    || self.state.bg_color[3] > 0.0
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Client {
    pid: i32,
    uid: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VsyncRequest {
    None,
    Single,
    SingleSuppress,
    /// every n-th vsync (1 = all)
    Periodic(u32),
}

#[derive(Debug)]
#[allow(dead_code)] // kept for dumps and the next steps of the port
struct Connection {
    uid: i32,
    registration: i32,
    request: VsyncRequest,
}

/// One `eVsyncSourceApp` / `eVsyncSourceSurfaceFlinger` etc. registration bits
/// (`ISurfaceComposer.EventRegistration`).
pub const REG_MODE_CHANGED: i32 = 1;
pub const REG_FRAME_RATE_OVERRIDE: i32 = 2;
pub const REG_MODE_REJECTED: i32 = 4;

struct Queued {
    tx: Transaction,
    post_time: i64,
    stalled_reported: bool,
}

#[derive(Clone, Debug)]
struct CallbackEntry {
    listener: ListenerKey,
    ids: Vec<CallbackId>,
    /// layers this callback is about, with the commit-time facts
    layers: Vec<LayerFact>,
}

#[derive(Clone, Debug)]
struct LayerFact {
    layer_id: LayerId,
    /// the buffer it latched in this commit (for the stats frame number)
    latched_frame: Option<u64>,
}

#[allow(dead_code)] // kept for dumps and the next steps of the port
struct PendingPresent {
    commit_id: u64,
    commit_time: i64,
    vsync_id: i64,
    entries: Vec<CallbackEntry>,
}

#[derive(Debug, Clone, Copy)]
struct Prediction {
    timestamp: i64,
    deadline: i64,
    present: i64,
}

#[derive(Debug)]
struct TokenManager {
    next: i64,
    map: BTreeMap<i64, Prediction>,
    max: usize,
}

impl TokenManager {
    fn generate(&mut self, p: Prediction) -> i64 {
        let t = self.next;
        self.next += 1;
        self.map.insert(t, p);
        while self.map.len() > self.max {
            let k = *self.map.keys().next().unwrap();
            self.map.remove(&k);
        }
        t
    }
}

#[derive(Debug)]
struct Display {
    cfg: DisplayConfig,
    token: BinderKey,
    layer_stack: u32,
    orientation: u32,
    layer_stack_space_rect: Rect,
    oriented_display_space_rect: Rect,
    active_mode: i32,
    active_color_mode: i32,
    power_mode: i32,
}

/// The SurfaceFlinger replacement core.
pub struct Core {
    cfg: Config,
    next_layer_id: LayerId,
    next_client: ClientId,
    next_conn: ConnId,
    layers: BTreeMap<LayerId, Layer>,
    clients: HashMap<ClientId, Client>,
    display: Display,
    connections: BTreeMap<ConnId, Connection>,
    queues: BTreeMap<BinderKey, VecDeque<Queued>>,
    signalled_barriers: HashMap<String, i64>,
    cache: HashMap<BinderKey, HashMap<u64, Arc<GraphicBuffer>>>,
    tokens: TokenManager,
    vsync_count: u32,
    last_vsync_ts: i64,
    period: i64,
    commit_seq: u64,
    pending_present: VecDeque<PendingPresent>,
    last_snapshots: BTreeMap<LayerId, LayerSnapshot>,
    last_z: Vec<(u32, Vec<LayerId>)>,
    /// layers that got a buffer in the latest commit (bench aid)
    last_latched: Vec<LayerId>,
    zombies: Vec<Awaiting>,
    destroyed: Vec<LayerId>,
    handles_destroyed: Vec<LayerId>,
    host_fx: Vec<HostEffect>,
    client_fx: Vec<ClientEffect>,
    vsync_enabled: bool,
    boot_finished: bool,
    /// listeners that got callbacks even though no layer was involved, waiting for the next flush
    empty_callbacks: Vec<CallbackEntry>,
    /// `RB_SF_TRACE_TREE`: the per-task coverage of the previous commit (to flag the commit that empties a task)
    traced_cover: BTreeMap<i32, usize>,
}

impl Core {
    pub fn new(cfg: Config, display_token: BinderKey) -> Core {
        let d = &cfg.display;
        let mode = d.modes.iter().find(|m| m.id == d.active_mode).cloned().unwrap_or_else(|| d.modes[0].clone());
        let period = (1e9 / mode.refresh_hz as f64) as i64;
        let display = Display {
            token: display_token,
            layer_stack: 0,
            orientation: 0,
            layer_stack_space_rect: Rect::INVALID,
            oriented_display_space_rect: Rect::INVALID,
            active_mode: mode.id,
            active_color_mode: 0,
            power_mode: 2, // HWC2 ON
            cfg: d.clone(),
        };
        Core {
            tokens: TokenManager { next: 0, map: BTreeMap::new(), max: cfg.max_vsync_tokens },
            cfg,
            next_layer_id: 1,
            next_client: 1,
            next_conn: 1,
            layers: BTreeMap::new(),
            clients: HashMap::new(),
            display,
            connections: BTreeMap::new(),
            queues: BTreeMap::new(),
            signalled_barriers: HashMap::new(),
            cache: HashMap::new(),
            vsync_count: 0,
            last_vsync_ts: 0,
            period,
            commit_seq: 0,
            pending_present: VecDeque::new(),
            last_snapshots: BTreeMap::new(),
            last_z: vec![],
            last_latched: vec![],
            zombies: vec![],
            destroyed: vec![],
            handles_destroyed: vec![],
            host_fx: vec![],
            client_fx: vec![],
            vsync_enabled: false,
            boot_finished: false,
            empty_callbacks: vec![],
            traced_cover: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn take_host_effects(&mut self) -> Vec<HostEffect> {
        std::mem::take(&mut self.host_fx)
    }
    pub fn take_client_effects(&mut self) -> Vec<ClientEffect> {
        std::mem::take(&mut self.client_fx)
    }

    pub fn boot_finished(&mut self) {
        self.boot_finished = true;
    }
    pub fn is_boot_finished(&self) -> bool {
        self.boot_finished
    }

    // ---- clients and layers ----------------------------------------------------------------

    /// `createConnection`.
    pub fn create_client(&mut self, pid: i32, uid: i32) -> ClientId {
        let id = self.next_client;
        self.next_client += 1;
        self.clients.insert(id, Client { pid, uid });
        id
    }

    pub fn remove_client(&mut self, client: ClientId) {
        self.clients.remove(&client);
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    /// Number of commits made so far (the id of the latest one). Bench aid (`RB_SF_STATS`).
    pub fn commit_seq(&self) -> u64 {
        self.commit_seq
    }

    /// Names of the layers that got a new buffer in the latest commit (bench aid, `RB_SF_STATS`: which app drew this frame).
    pub fn last_commit_latched_names(&self) -> Vec<String> {
        self.last_latched.iter().filter_map(|id| self.layers.get(id).map(|l| l.name.clone())).collect()
    }

    pub fn has_layer(&self, id: LayerId) -> bool {
        self.layers.contains_key(&id)
    }

    /// `Client::createSurface` + `SurfaceFlinger::createLayer`. `parent` is the resolved parent
    /// handle (None = no parent); `permissions` gates `addToRoot`
    /// (`callingThreadHasUnscopedSurfaceFlingerAccess`).
    pub fn create_layer(
        &mut self,
        client: ClientId,
        name: &str,
        flags: i32,
        parent: Option<LayerId>,
        parent_given: bool,
        metadata: LayerMetadata,
        permissions: u32,
    ) -> Result<CreatedLayer, Error> {
        use create_flags::*;
        let c = self.clients.get(&client).ok_or(Error::BadValue)?.clone();
        let kind = match flags & E_FX_SURFACE_MASK {
            E_FX_SURFACE_BUFFER_QUEUE | E_FX_SURFACE_BUFFER_STATE => LayerKind::BufferState,
            E_FX_SURFACE_CONTAINER => LayerKind::Container,
            E_FX_SURFACE_EFFECT => LayerKind::Effect,
            _ => return Err(Error::BadValue),
        };
        if self.layers.len() >= self.cfg.max_layers {
            return Err(Error::NoMemory);
        }
        // LayerCreationArgs: system and graphics may create on behalf of apps (metadata owner)
        let (mut owner_pid, mut owner_uid) = (c.pid, c.uid);
        if owner_uid == 1000 || owner_uid == 1003 {
            owner_pid = metadata.get_i32(METADATA_OWNER_PID).unwrap_or(owner_pid);
            owner_uid = metadata.get_i32(METADATA_OWNER_UID).unwrap_or(owner_uid);
        }
        let id = self.next_layer_id;
        self.next_layer_id += 1;
        let mut add_to_root = permissions & PERM_ACCESS_SURFACE_FLINGER != 0;
        let mut parent_id = None;
        if parent_given {
            add_to_root = false;
            match parent {
                Some(p) if self.layers.contains_key(&p) => parent_id = Some(p),
                _ => {} // invalid parent handle: the layer is created offscreen (createLayer logs)
            }
        }
        // RequestedLayerState::RequestedLayerState
        let mut state = LayerState::default();
        state.layer_id = id;
        state.flags = 0;
        if flags & E_HIDDEN != 0 {
            state.flags |= layer_flags::E_LAYER_HIDDEN;
        }
        if flags & E_OPAQUE != 0 {
            state.flags |= layer_flags::E_LAYER_OPAQUE;
        }
        if flags & E_SECURE != 0 {
            state.flags |= layer_flags::E_LAYER_SECURE;
        }
        if flags & E_SKIP_SCREENSHOT != 0 {
            state.flags |= layer_flags::E_LAYER_SKIP_SCREENSHOT;
        }
        // eNoColorFill is implied for everything but effect layers (createLayer)
        let no_color_fill = kind != LayerKind::Effect || flags & E_NO_COLOR_FILL != 0;
        state.color = if no_color_fill { [-1.0, -1.0, -1.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] };
        state.dataspace = DATASPACE_V0_SRGB as u32;
        state.metadata = metadata;
        state.crop = FloatRect::INVALID;
        state.buffer_crop = Rect::INVALID;
        state.destination_frame = Rect::INVALID;
        state.dimming_enabled = true;
        let mut debug_name = format!("{name}#{id}");
        if debug_name.len() > 77 {
            let head: String = debug_name.chars().take(36).collect();
            let tail: String = debug_name.chars().rev().take(36).collect::<Vec<_>>().into_iter().rev().collect();
            debug_name = format!("{head}[...]{tail}");
        }
        let layer = Layer {
            id,
            name: debug_name.clone(),
            client,
            owner_pid,
            owner_uid,
            kind,
            handle_alive: true,
            can_be_root: add_to_root && parent_id.is_none(),
            parent: parent_id,
            relative_parent: None,
            mirror_of: None,
            state,
            protected: flags & (E_PROTECTED_BY_APP | E_PROTECTED_BY_DRM) != 0,
            pending: None,
            current: None,
            channel: None,
            previous_frame_number: 0,
            barrier_producer_id: 0,
            barrier_frame_number: 0,
            awaiting: vec![],
            dirty: true,
        };
        self.layers.insert(id, layer);
        self.update_vsync_demand();
        Ok(CreatedLayer { layer_id: id, name: debug_name, transform_hint: self.cfg.transform_hint })
    }

    /// `Client::mirrorSurface`: a root that mirrors `from`. Accepted, not rendered.
    pub fn mirror_layer(&mut self, client: ClientId, from: LayerId, permissions: u32) -> Result<CreatedLayer, Error> {
        if !self.layers.contains_key(&from) {
            return Err(Error::NameNotFound);
        }
        let mut r = self.create_layer(
            client,
            "MirrorRoot",
            create_flags::E_FX_SURFACE_CONTAINER,
            None,
            false,
            LayerMetadata::default(),
            permissions,
        )?;
        let l = self.layers.get_mut(&r.layer_id).unwrap();
        l.kind = LayerKind::Mirror;
        l.mirror_of = Some(from);
        r.name = l.name.clone();
        Ok(r)
    }

    /// The last strong reference to a layer's handle binder went away
    /// (`LayerHandle::~LayerHandle` -> `onHandleDestroyed`). The layer goes at the next commit
    /// unless it still has a parent (`LayerLifecycleManager::onHandlesDestroyed`).
    pub fn layer_handle_destroyed(&mut self, id: LayerId) {
        if self.layers.contains_key(&id) {
            self.handles_destroyed.push(id);
        }
    }

    pub fn set_vsync_demand_hint(&mut self) {
        self.update_vsync_demand();
    }

    /// Processes `handles_destroyed`; cascades to children whose handles are dead.
    fn destroy_pending_layers(&mut self, ctx: &mut CommitCtx) {
        let hs = std::mem::take(&mut self.handles_destroyed);
        let mut doomed: Vec<LayerId> = vec![];
        for id in hs {
            if let Some(l) = self.layers.get_mut(&id) {
                l.handle_alive = false;
                if l.parent.is_none() {
                    doomed.push(id);
                }
            }
        }
        let mut i = 0;
        while i < doomed.len() {
            let id = doomed[i];
            i += 1;
            if !self.layers.contains_key(&id) {
                continue;
            }
            // unlink the children and relative children
            let kids: Vec<LayerId> = self.layers.values().filter(|c| c.parent == Some(id)).map(|c| c.id).collect();
            for k in kids {
                let c = self.layers.get_mut(&k).unwrap();
                c.parent = None;
                if !c.handle_alive {
                    doomed.push(k);
                }
            }
            for l in self.layers.values_mut() {
                if l.relative_parent == Some(id) {
                    l.relative_parent = None;
                    l.dirty = true;
                }
                if l.mirror_of == Some(id) {
                    l.mirror_of = None;
                }
            }
            let mut l = self.layers.remove(&id).unwrap();
            // its buffers wait for the host to release them
            let mut aw = std::mem::take(&mut l.awaiting);
            if let Some(cur) = l.current.take() {
                aw.push(Awaiting {
                    layer_id: id,
                    buffer_id: cur.buffer.id,
                    frame_number: cur.frame_number,
                    listener: cur.listener,
                    channel: l.channel,
                    displaced_in: self.commit_seq,
                    released: None,
                });
            }
            // buffers the host already released (parked for stats that will never be built) go out now
            let (done, waiting): (Vec<Awaiting>, Vec<Awaiting>) = aw.into_iter().partition(|a| a.released.is_some());
            for a in done {
                let fence = a.released.unwrap_or_default();
                self.release_now(id, a.buffer_id, a.frame_number, a.listener, a.channel, fence);
            }
            self.zombies.extend(waiting);
            if let Some(p) = l.pending.take() {
                self.release_now(id, p.buffer.id, p.frame_number, p.listener, l.channel, p.acquire.dup());
            }
            self.destroyed.push(id);
            ctx.removed.push(id);
            ctx.hierarchy_changed = true;
        }
    }

    // ---- release plumbing ------------------------------------------------------------------

    fn release_now(
        &mut self,
        layer_id: LayerId,
        buffer_id: u64,
        frame_number: u64,
        listener: Option<ListenerKey>,
        channel: Option<ChannelId>,
        fence: Fence,
    ) {
        if listener.is_none() && channel.is_none() {
            return;
        }
        self.client_fx.push(ClientEffect::ReleaseBuffer {
            listener,
            channel,
            layer_id,
            id: ReleaseCallbackId { buffer_id, frame_number },
            fence,
            current_max_acquired_buffer_count: self.cfg.max_acquired_buffer_count,
            remove_from_cache: false,
        });
    }

    /// The host no longer reads `buffer_id` of `layer_id`; `fence` signals when its reads are
    /// finished (`NO_FENCE` if they are). Delivers the release to the client.
    pub fn buffer_released(&mut self, layer_id: LayerId, buffer_id: u64, fence: Fence) -> bool {
        // still waiting for the stats of the commit that displaced it?
        let pending_commits: HashSet<u64> = self.pending_present.iter().map(|p| p.commit_id).collect();
        if let Some(l) = self.layers.get_mut(&layer_id) {
            if let Some(pos) = l.awaiting.iter().position(|a| a.buffer_id == buffer_id) {
                if pending_commits.contains(&l.awaiting[pos].displaced_in) {
                    l.awaiting[pos].released = Some(fence);
                    return true;
                }
                let a = l.awaiting.remove(pos);
                let (id, fnum, lis, ch) = (a.buffer_id, a.frame_number, a.listener, a.channel);
                self.release_now(layer_id, id, fnum, lis, ch, fence);
                return true;
            }
        }
        if let Some(pos) = self.zombies.iter().position(|a| a.layer_id == layer_id && a.buffer_id == buffer_id) {
            let a = self.zombies.remove(pos);
            self.release_now(layer_id, a.buffer_id, a.frame_number, a.listener, a.channel, fence);
            return true;
        }
        false
    }

    /// The host could not import the buffer: treat it as released at once.
    pub fn buffer_import_failed(&mut self, layer_id: LayerId, buffer_id: u64) {
        self.buffer_released(layer_id, buffer_id, Fence::NO_FENCE);
    }

    // ---- transactions: queueing ------------------------------------------------------------

    /// `SurfaceFlinger::setTransactionState`: sanitizes, resolves the buffer cache, queues by apply
    /// token. Nothing is applied before the next `vsync`.
    pub fn queue_transaction(&mut self, mut tx: Transaction, now: i64) {
        // uncache first (ClientCache::erase)
        for (token, id) in std::mem::take(&mut tx.uncache) {
            if let Some(m) = self.cache.get_mut(&token) {
                if let Some(b) = m.remove(&id) {
                    self.host_fx.push(HostEffect::BufferEvicted { buffer_id: b.id });
                }
            }
        }
        let perms = tx.permissions;
        for rs in &mut tx.states {
            sanitize_state(&mut rs.state, perms);
            // buffer resolution (getExternalTextureFromBufferData)
            if rs.state.what & what::E_BUFFER_CHANGED != 0 {
                if let Some(bd) = rs.state.buffer_data.clone() {
                    rs.buffer = self.resolve_buffer(&bd, rs.cache_token, rs.release_listener);
                    // a layer without buffer data clears the layer's buffer; a failed
                    // resolution is dropped (the state stays but has no buffer)
                    if rs.buffer.is_none() && (bd.buffer.is_some() || bd.flags & buffer_flags::CACHED_BUFFER_CHANGED != 0) {
                        rs.state.what &= !what::E_BUFFER_CHANGED;
                    }
                }
            }
        }
        for d in &mut tx.displays {
            sanitize_display(&mut d.state, perms);
        }
        if tx.permissions & PERM_ACCESS_SURFACE_FLINGER == 0 {
            // input commands are stripped by the adapter (they are not carried by Transaction)
        }
        let token = tx.apply_token;
        self.queues.entry(token).or_default().push_back(Queued { tx, post_time: now, stalled_reported: false });
        self.update_vsync_demand();
    }

    fn resolve_buffer(
        &mut self,
        bd: &BufferData,
        cache_token: Option<BinderKey>,
        release_listener: Option<ListenerKey>,
    ) -> Option<Arc<GraphicBuffer>> {
        const CACHE_MAX: usize = 4096;
        if let Some(b) = &bd.buffer {
            if b.layer_count != 1 {
                if let Some(l) = release_listener {
                    self.client_fx.push(ClientEffect::QueueStalled {
                        listener: l,
                        reason: format!("Attempted to create an ExternalTexture with layer count ({}) != 1", b.layer_count),
                    });
                }
                return None;
            }
        }
        let cached = bd.flags & buffer_flags::CACHED_BUFFER_CHANGED != 0;
        if cached {
            let token = cache_token?;
            if let Some(b) = &bd.buffer {
                let m = self.cache.entry(token).or_default();
                if m.len() > CACHE_MAX {
                    if let Some(l) = release_listener {
                        self.client_fx.push(ClientEffect::QueueStalled {
                            listener: l,
                            reason: "Buffer processing hung due to full buffer cache".into(),
                        });
                    }
                    return None;
                }
                let arc = Arc::new(b.clone());
                m.insert(bd.cached_buffer.id, arc.clone());
                return Some(arc);
            }
            return self.cache.get(&token).and_then(|m| m.get(&bd.cached_buffer.id)).cloned();
        }
        bd.buffer.as_ref().map(|b| Arc::new(b.clone()))
    }

    /// A client process died: forget its buffer cache (`ClientCache` death recipient).
    pub fn cache_token_died(&mut self, token: BinderKey) {
        if let Some(m) = self.cache.remove(&token) {
            for (_, b) in m {
                self.host_fx.push(HostEffect::BufferEvicted { buffer_id: b.id });
            }
        }
    }

    /// A listener binder died: drop what is waiting for it.
    pub fn listener_died(&mut self, listener: ListenerKey) {
        for p in &mut self.pending_present {
            p.entries.retain(|e| e.listener != listener);
        }
        self.empty_callbacks.retain(|e| e.listener != listener);
        self.client_fx.retain(|e| !matches!(e, ClientEffect::TransactionCompleted { listener: l, .. } if *l == listener));
    }

    pub fn pending_transaction_count(&self) -> usize {
        self.queues.values().map(|q| q.len()).sum()
    }

    // ---- transactions: flushing ------------------------------------------------------------

    fn timeline_ready(&self, tx: &Transaction, expected_present: i64, period: i64) -> bool {
        // transactionReadyTimelineCheck
        if !tx.is_auto_timestamp
            && tx.desired_present_time >= expected_present
            && tx.desired_present_time < expected_present + 1_000_000_000
        {
            return false;
        }
        if tx.is_auto_timestamp && self.frame_is_early(expected_present, tx.frame_timeline.vsync_id, period) {
            return false;
        }
        true
    }

    fn frame_is_early(&self, expected: i64, vsync_id: i64, period: i64) -> bool {
        let Some(pred) = self.tokens.map.get(&vsync_id) else { return false };
        if (pred.present - expected).abs() >= self.cfg.early_latch_max_threshold_ns {
            return false;
        }
        pred.present >= expected && pred.present - expected >= period / 2
    }

    /// The buffer readiness filter. Returns (ready, barrier_pending).
    fn buffer_ready(
        &mut self,
        q: &mut Queued,
        ready_layers: &HashMap<LayerId, u64>,
        now: i64,
        host: &dyn Host,
    ) -> Readiness {
        let mut result = Readiness::Ready;
        let mut drop_states: Vec<usize> = vec![];
        for (i, rs) in q.tx.states.iter().enumerate() {
            let s = &rs.state;
            if s.what & what::E_BUFFER_CHANGED == 0 || rs.buffer.is_none() {
                continue;
            }
            let Some(lid) = rs.layer_id else { continue };
            let Some(layer) = self.layers.get(&lid) else { continue };
            let bd = s.buffer_data.as_ref().unwrap();
            if bd.has_barrier {
                if layer.barrier_producer_id > bd.producer_id {
                    // an older producer than the layer's: stale, release and drop the state
                    drop_states.push(i);
                    continue;
                }
                if layer.barrier_frame_number < bd.barrier_frame_number {
                    let will_apply = ready_layers.get(&lid).map(|f| *f >= bd.barrier_frame_number).unwrap_or(false);
                    if !will_apply {
                        if now - q.post_time > 4_000_000_000 {
                            // IgnoreBarrierDueToTimeout
                        } else {
                            return Readiness::NotReadyBarrier;
                        }
                    }
                }
            }
            if layer.state.flags & layer_flags::E_ENABLE_BACKPRESSURE != 0
                && ready_layers.contains_key(&lid)
                && q.tx.is_auto_timestamp
            {
                result = Readiness::NotReady;
                break;
            }
            let acquire_available = bd.flags & buffer_flags::FENCE_CHANGED != 0 && bd.acquire_fence.is_some();
            if acquire_available && host.fence_status(bd.acquire_fence.as_ref().unwrap()) == FenceStatus::Unsignaled {
                result = Readiness::NotReady;
                if let Some(l) = rs.release_listener {
                    if !q.stalled_reported && now - q.post_time > self.cfg.stall_report_ns {
                        q.stalled_reported = true;
                        self.client_fx.push(ClientEffect::QueueStalled {
                            listener: l,
                            reason: format!("fence of layer {} unsignaled for too long", layer.name),
                        });
                    }
                }
                break;
            }
        }
        for &i in drop_states.iter().rev() {
            let rs = q.tx.states.remove(i);
            if let (Some(lid), Some(b)) = (rs.layer_id, rs.buffer) {
                let fr = rs.state.buffer_data.as_ref().map(|d| d.frame_number).unwrap_or(0);
                let fence = rs.state.buffer_data.as_ref().and_then(|d| d.acquire_fence.clone()).unwrap_or_default();
                let ch = self.layers.get(&lid).and_then(|l| l.channel);
                self.release_now(lid, b.id, fr, rs.release_listener, ch, fence);
            }
        }
        if result == Readiness::Ready && !q.tx.barriers.is_empty() {
            // isBarrierSignalledOrExpired
            let expired = now - q.post_time > self.cfg.barrier_ttl_ns;
            for b in &q.tx.barriers {
                if b.kind == BARRIER_KIND_WAIT {
                    if expired {
                        return Readiness::Ready;
                    }
                    if !self.signalled_barriers.contains_key(&b.token) {
                        return Readiness::NotReadyBarrier;
                    }
                }
            }
        }
        result
    }

    /// `TransactionHandler::flushTransactions`.
    fn flush_transactions(&mut self, now: i64, expected_present: i64, period: i64, host: &dyn Host) -> Vec<(Transaction, i64)> {
        // expire signalled barriers
        let ttl = self.cfg.barrier_ttl_ns;
        self.signalled_barriers.retain(|_, t| now - *t <= ttl);
        let mut out: Vec<(Transaction, i64)> = vec![];
        let mut ready_layers: HashMap<LayerId, u64> = HashMap::new();
        let mut last_pending_barrier = usize::MAX;
        loop {
            let mut pending_barrier = 0;
            let tokens: Vec<BinderKey> = self.queues.keys().copied().collect();
            for token in tokens {
                loop {
                    let Some(mut q) = self.queues.get_mut(&token).and_then(|qq| qq.pop_front()) else { break };
                    let timeline = self.timeline_ready(&q.tx, expected_present, period);
                    let readiness = if !timeline { Readiness::NotReady } else { self.buffer_ready(&mut q, &ready_layers, now, host) };
                    match readiness {
                        Readiness::Ready => {
                            // popTransactionFromPending
                            for rs in &q.tx.states {
                                if rs.state.what & what::E_BUFFER_CHANGED != 0 && rs.buffer.is_some() {
                                    if let Some(lid) = rs.layer_id {
                                        let bd = rs.state.buffer_data.as_ref().unwrap();
                                        let f = if bd.flags & buffer_flags::FRAME_NUMBER_CHANGED != 0 { bd.frame_number } else { u64::MAX };
                                        ready_layers.insert(lid, f);
                                    }
                                }
                            }
                            for b in &q.tx.barriers {
                                if b.kind == BARRIER_KIND_SIGNAL {
                                    self.signalled_barriers.insert(b.token.clone(), now);
                                }
                            }
                            out.push((q.tx, q.post_time));
                        }
                        Readiness::NotReadyBarrier => {
                            pending_barrier += 1;
                            self.queues.get_mut(&token).unwrap().push_front(q);
                            break;
                        }
                        Readiness::NotReady => {
                            self.queues.get_mut(&token).unwrap().push_front(q);
                            break;
                        }
                    }
                }
            }
            self.queues.retain(|_, q| !q.is_empty());
            if pending_barrier == last_pending_barrier || pending_barrier == 0 {
                break;
            }
            last_pending_barrier = pending_barrier;
        }
        out
    }

    // ---- transactions: applying --------------------------------------------------------------

    fn apply_transaction(&mut self, tx: Transaction, ctx: &mut CommitCtx, now: i64) {
        // listeners with no surface (`addEmptyTransaction`)
        for (listener, ids) in &tx.listener_callbacks {
            self.add_callback(ctx, *listener, ids.clone(), None);
        }
        let flags = tx.flags;
        for rs in tx.states {
            self.apply_state(rs, ctx, now);
        }
        for d in tx.displays {
            self.apply_display_state(d, ctx);
        }
        if flags & E_ANIMATION != 0 {
            ctx.animation = true;
        }
    }

    /// Registers callback ids of a listener for this commit, split by type like
    /// `updateLayerCallbacksAndStats`.
    fn add_callback(&mut self, ctx: &mut CommitCtx, listener: ListenerKey, ids: Vec<CallbackId>, layer: Option<LayerFact>) {
        let on_commit: Vec<CallbackId> = ids.iter().copied().filter(|c| c.kind == CALLBACK_ON_COMMIT).collect();
        let on_complete: Vec<CallbackId> = ids.iter().copied().filter(|c| c.kind == CALLBACK_ON_COMPLETE).collect();
        for (list, is_commit) in [(on_commit, true), (on_complete, false)] {
            if list.is_empty() {
                continue;
            }
            // SurfaceFlinger's `TransactionCallbackInvoker` keeps ONE `TransactionStats` per (listener, callback id set) and adds the surface stats of
            // every layer that carried those ids to it. One entry per layer made libgui get the same callback ids several times with one surface each:
            // the second delivery found no callback left and the app crashed (SIGSEGV in `TransactionCompletedListener::onTransactionCompleted`,
            // Flutter's SurfaceView: one transaction, one callback set on several layers)
            let target = if is_commit { &mut ctx.commit_callbacks } else { &mut ctx.complete_callbacks };
            let key = |ids: &[CallbackId]| {
                let mut v: Vec<(u64, i32)> = ids.iter().map(|c| (c.id as u64, c.kind as i32)).collect();
                v.sort_unstable();
                v
            };
            let want = key(&list);
            if let Some(e) = target.iter_mut().find(|e| e.listener == listener && key(&e.ids) == want) {
                if let Some(l) = &layer {
                    if !e.layers.iter().any(|x| x.layer_id == l.layer_id) {
                        e.layers.push(l.clone());
                    }
                }
                continue;
            }
            let entry = CallbackEntry { listener, ids: list, layers: layer.clone().into_iter().collect() };
            target.push(entry);
        }
    }

    fn apply_state(&mut self, rs: ResolvedState, ctx: &mut CommitCtx, now: i64) {
        let ResolvedState { state, layer_id, parent, relative_parent, listeners, release_listener, release_channel, buffer, .. } = rs;
        let Some(lid) = layer_id.filter(|id| self.layers.contains_key(id)) else {
            // the layer is gone: callbacks still fire, without surface stats; a buffer is released
            for (listener, ids) in listeners {
                self.add_callback(ctx, listener, ids, None);
            }
            if let (Some(b), Some(bd)) = (buffer, state.buffer_data.as_ref()) {
                self.release_now(
                    layer_id.unwrap_or(-1),
                    b.id,
                    bd.frame_number,
                    release_listener,
                    None,
                    bd.acquire_fence.clone().unwrap_or_default(),
                );
            }
            return;
        };
        // callbacks
        if state.what & what::E_HAS_LISTENER_CALLBACKS_CHANGED != 0 {
            for (listener, ids) in listeners {
                self.add_callback(ctx, listener, ids, Some(LayerFact { layer_id: lid, latched_frame: None }));
            }
        }
        let mut hierarchy = false;
        {
            let l = self.layers.get_mut(&lid).unwrap();
            let what_bits = state.what;
            // RequestedLayerState::merge -> layer_state_t::merge
            let old_flags = l.state.flags;
            merge_state(&mut l.state, &state);
            l.dirty = true;
            if what_bits & what::E_FLAGS_CHANGED != 0 && (old_flags ^ l.state.flags) != 0 {
                ctx.z_changed = true;
            }
            if what_bits & what::HIERARCHY_CHANGES != 0 {
                hierarchy = true;
            }
            if what_bits & what::E_REPARENT != 0 {
                l.parent = parent;
                l.can_be_root = false;
                if l.relative_parent.is_some() && parent.is_none() {
                    l.relative_parent = None;
                }
            }
            if what_bits & what::E_RELATIVE_LAYER_CHANGED != 0 {
                l.relative_parent = relative_parent;
            } else if what_bits & what::E_LAYER_CHANGED != 0 {
                l.relative_parent = None; // setLayer clears a relative z
            }
            if what_bits & what::E_BUFFER_RELEASE_CHANNEL_CHANGED != 0 {
                l.channel = release_channel;
            }
            if what_bits & what::E_ALPHA_CHANGED != 0 {
                // layer_state_t::merge copies only the alpha component
            }
        }
        if hierarchy {
            ctx.hierarchy_changed = true;
            self.fix_loops(lid);
        }
        if state.what & what::E_BUFFER_CHANGED != 0 {
            self.apply_buffer(lid, &state, buffer, release_listener, now, ctx);
        }
    }

    /// Breaks parent and relative-parent cycles a transaction might have created: the offending
    /// link is dropped (`fixRelativeZLoop`, and parent loops are impossible in SF because a
    /// reparent to a descendant detaches).
    fn fix_loops(&mut self, lid: LayerId) {
        // parent chain
        let mut seen = HashSet::new();
        let mut cur = Some(lid);
        while let Some(c) = cur {
            if !seen.insert(c) {
                if let Some(l) = self.layers.get_mut(&lid) {
                    l.parent = None;
                    l.can_be_root = false;
                }
                break;
            }
            cur = self.layers.get(&c).and_then(|l| l.parent);
        }
        // relative chain
        let mut seen = HashSet::new();
        let mut cur = Some(lid);
        while let Some(c) = cur {
            if !seen.insert(c) {
                if let Some(l) = self.layers.get_mut(&lid) {
                    l.relative_parent = None;
                }
                break;
            }
            cur = self.layers.get(&c).and_then(|l| l.relative_parent);
        }
    }

    fn apply_buffer(
        &mut self,
        lid: LayerId,
        state: &LayerState,
        buffer: Option<Arc<GraphicBuffer>>,
        release_listener: Option<ListenerKey>,
        now: i64,
        ctx: &mut CommitCtx,
    ) {
        let bd = state.buffer_data.clone().unwrap_or_default();
        let (old_pending, channel) = {
            let l = self.layers.get_mut(&lid).unwrap();
            (l.pending.take(), l.channel)
        };
        // `Layer::releasePreviousBuffer`: a buffer that never got latched is dropped and released
        if let Some(p) = old_pending {
            self.release_now(lid, p.buffer.id, p.frame_number, p.listener, channel, p.acquire.dup());
        }
        match buffer {
            None => {
                // `unsetBuffer`/null buffer: the layer shows nothing; the shown buffer is displaced
                let l = self.layers.get_mut(&lid).unwrap();
                if let Some(cur) = l.current.take() {
                    l.awaiting.push(Awaiting {
                        layer_id: lid,
                        buffer_id: cur.buffer.id,
                        frame_number: cur.frame_number,
                        listener: cur.listener,
                        channel: l.channel,
                        displaced_in: self.commit_seq + 1,
                        released: None,
                    });
                    ctx.buffer_dropped.push(lid);
                }
            }
            Some(b) => {
                let l = self.layers.get_mut(&lid).unwrap();
                let frame_number = if bd.flags & buffer_flags::FRAME_NUMBER_CHANGED != 0 {
                    bd.frame_number
                } else {
                    l.current.as_ref().map(|c| c.frame_number).unwrap_or(0) + 1
                };
                // frame barriers: RequestedLayerState::merge
                let newer = bd.producer_id > l.barrier_producer_id
                    || (bd.producer_id == l.barrier_producer_id && frame_number > l.barrier_frame_number);
                if !(l.barrier_producer_id > bd.producer_id
                    || (l.barrier_producer_id == bd.producer_id && l.barrier_frame_number > frame_number))
                    || newer
                {
                    l.barrier_producer_id = bd.producer_id;
                    l.barrier_frame_number = frame_number;
                }
                let acquire = if bd.flags & buffer_flags::FENCE_CHANGED != 0 {
                    bd.acquire_fence.clone().unwrap_or_default()
                } else {
                    Fence::NO_FENCE
                };
                l.pending = Some(Slot { buffer: b, frame_number, acquire, listener: release_listener });
                let _ = now;
            }
        }
        ctx.touched_buffer.insert(lid);
    }

    fn apply_display_state(&mut self, d: TxDisplay, ctx: &mut CommitCtx) {
        if d.token != self.display.token {
            return;
        }
        let s = &d.state;
        let disp = &mut self.display;
        let mut changed = false;
        if s.what & display_what::E_LAYER_STACK_CHANGED != 0 && disp.layer_stack != s.layer_stack {
            disp.layer_stack = s.layer_stack;
            changed = true;
            ctx.hierarchy_changed = true;
        }
        if s.what & display_what::E_DISPLAY_PROJECTION_CHANGED != 0 {
            disp.orientation = s.orientation & 3;
            disp.layer_stack_space_rect = s.layer_stack_space_rect;
            disp.oriented_display_space_rect = s.oriented_display_space_rect;
            changed = true;
        }
        if changed {
            ctx.display_changed = true;
        }
    }

    // ---- the commit --------------------------------------------------------------------------

    /// One display refresh (the host calls this at every vsync while `SetVsyncEnabled(true)`):
    /// dispatches vsync events, applies the transactions that are ready, latches buffers and
    /// emits the commit. `vsync_ts` is the time of this vsync, `period` the current refresh period.
    pub fn vsync(&mut self, now: i64, vsync_ts: i64, period: i64, host: &dyn Host) {
        self.period = period.max(1);
        self.last_vsync_ts = vsync_ts;
        self.vsync_count = self.vsync_count.wrapping_add(1);
        self.dispatch_vsync_events(now, vsync_ts, self.period);
        self.commit(now, vsync_ts, host);
        self.expire_presents(now);
        self.update_vsync_demand();
    }

    fn commit(&mut self, now: i64, vsync_ts: i64, host: &dyn Host) {
        let period = self.period;
        let expected_present = vsync_ts + period;
        let mut ctx = CommitCtx::default();
        let txs = self.flush_transactions(now, expected_present, period, host);
        let applied = !txs.is_empty();
        let mut vsync_id = INVALID_VSYNC_ID;
        for (tx, _post) in txs {
            if tx.frame_timeline.vsync_id != INVALID_VSYNC_ID {
                vsync_id = vsync_id.max(tx.frame_timeline.vsync_id);
            }
            self.apply_transaction(tx, &mut ctx, now);
        }
        self.destroy_pending_layers(&mut ctx);
        let any_dirty = self.layers.values().any(|l| l.dirty);
        if !applied && !any_dirty && ctx.removed.is_empty() && !self.has_pending_handles() {
            // nothing happened: still report callbacks of listeners that only wanted a callback
            self.flush_empty(now);
            return;
        }
        self.commit_seq += 1;
        let commit_id = self.commit_seq;

        // latch
        let mut latched: Vec<(LayerId, u64, u64)> = vec![];
        let mut imports: Vec<ImportBuffer> = vec![];
        let ids: Vec<LayerId> = self.layers.keys().copied().collect();
        for id in ids {
            let l = self.layers.get_mut(&id).unwrap();
            if let Some(p) = l.pending.take() {
                if let Some(prev) = l.current.take() {
                    l.previous_frame_number = prev.frame_number;
                    l.awaiting.push(Awaiting {
                        layer_id: id,
                        buffer_id: prev.buffer.id,
                        frame_number: prev.frame_number,
                        listener: prev.listener,
                        channel: l.channel,
                        displaced_in: commit_id,
                        released: None,
                    });
                }
                latched.push((id, p.buffer.id, p.frame_number));
                imports.push(ImportBuffer {
                    layer_id: id,
                    buffer_id: p.buffer.id,
                    frame_number: p.frame_number,
                    buffer: p.buffer.clone(),
                    acquire_fence: p.acquire.dup(),
                });
                l.current = Some(p);
            }
        }
        self.last_latched = latched.iter().map(|(l, _, _)| *l).collect();
        // awaiting entries created by a null buffer were stamped with the next commit id
        // snapshots
        let (snaps, z) = self.compute_snapshots();
        if trace_tree_on() {
            self.trace_tree(commit_id, now, &snaps, &latched);
        }
        let mut changed: Vec<LayerSnapshot> = vec![];
        for (id, s) in &snaps {
            let dirty = self.layers.get(id).map(|l| l.dirty).unwrap_or(false);
            let same = self.last_snapshots.get(id).map(|p| {
                let mut a = p.clone();
                a.z_index = s.z_index;
                a == *s
            });
            if same != Some(true) || (dirty && latched.iter().any(|(l, _, _)| l == id)) {
                changed.push(s.clone());
            }
        }
        let z_changed = z != self.last_z;
        let removed = std::mem::take(&mut ctx.removed);
        let display_changed = ctx.display_changed;
        for l in self.layers.values_mut() {
            l.dirty = false;
        }
        for r in &removed {
            self.host_fx.push(HostEffect::LayerRemoved { layer_id: *r });
        }
        let visual = !changed.is_empty() || z_changed || !removed.is_empty() || display_changed;
        self.last_snapshots = snaps;
        self.last_z = z.clone();
        if visual {
            for imp in imports {
                self.host_fx.push(HostEffect::ImportBuffer(imp));
            }
            let displays = vec![self.display_snapshot()];
            self.host_fx.push(HostEffect::Commit(Commit {
                commit_id,
                vsync_id,
                expected_present_time: expected_present,
                timestamp: now,
                displays,
                changed,
                z_order: if z_changed { Some(z) } else { None },
                removed,
                latched: latched.clone(),
            }));
        }
        if display_changed {
            let d = self.display_snapshot();
            self.host_fx.push(HostEffect::DisplayChanged(d));
        }

        // callbacks
        let mut on_complete = std::mem::take(&mut ctx.complete_callbacks);
        let mut on_commit = std::mem::take(&mut ctx.commit_callbacks);
        for e in on_commit.iter_mut().chain(on_complete.iter_mut()) {
            for lf in &mut e.layers {
                lf.latched_frame = latched.iter().find(|(l, _, _)| *l == lf.layer_id).map(|(_, _, f)| *f);
            }
        }
        for e in on_commit {
            let stats = self.build_stats(&e, now, None, commit_id, now, false);
            self.client_fx.push(ClientEffect::TransactionCompleted { listener: e.listener, stats: vec![stats] });
        }
        if visual {
            self.pending_present.push_back(PendingPresent { commit_id, commit_time: now, vsync_id, entries: on_complete });
        } else {
            for e in on_complete {
                let stats = self.build_stats(&e, now, None, commit_id, now, true);
                self.client_fx.push(ClientEffect::TransactionCompleted { listener: e.listener, stats: vec![stats] });
            }
        }
        self.flush_empty(now);
    }

    /// `RB_SF_TRACE_TREE=1`: the whole layer tree of a task as one line per commit (`SFTREE`), and `SFGAP` when the commit leaves a task that
    /// showed something with nothing to show (the window would be see-through on the desktop for that frame).
    fn trace_tree(&mut self, commit_id: u64, now: i64, snaps: &BTreeMap<LayerId, LayerSnapshot>, latched: &[(LayerId, u64, u64)]) {
        let cover = task_coverage(snaps.values());
        let mut tasks: BTreeSet<i32> = snaps.values().map(|s| s.task_id).filter(|t| *t >= 0).collect();
        tasks.extend(self.traced_cover.keys().copied());
        for t in tasks {
            let mut line = format!("SFTREE commit {commit_id} t={}us task {t}:", now / 1000);
            for s in snaps.values().filter(|s| s.task_id == t && s.kind != LayerKind::Container) {
                line.push_str(&format!(
                    " [{} '{}' p={} {}{} a={:.2}{}{}]",
                    s.layer_id,
                    s.name,
                    s.parent.unwrap_or(0),
                    if s.visible { "V" } else { "h" },
                    if s.buffer.is_some() { "B" } else { "-" },
                    s.alpha,
                    s.buffer.as_ref().map(|b| format!(" f{}", b.frame_number)).unwrap_or_default(),
                    if latched.iter().any(|(l, _, _)| *l == s.layer_id) { " latched" } else { "" },
                ));
            }
            let (before, after) = (self.traced_cover.get(&t).copied().unwrap_or(0), cover.get(&t).copied().unwrap_or(0));
            if before > 0 && after == 0 {
                line.push_str(" SFGAP: the task has no visible buffered layer");
            }
            eprintln!("{line}");
        }
        self.traced_cover = cover;
    }

    fn has_pending_handles(&self) -> bool {
        !self.handles_destroyed.is_empty()
    }

    fn flush_empty(&mut self, _now: i64) {
        for e in std::mem::take(&mut self.empty_callbacks) {
            let stats = CoreTransactionStats { callback_ids: e.ids, latch_time: -1, present_fence: None, surfaces: vec![] };
            self.client_fx.push(ClientEffect::TransactionCompleted { listener: e.listener, stats: vec![stats] });
        }
    }

    fn display_snapshot(&self) -> DisplayInfoSnapshot {
        let mode = self.active_mode();
        DisplayInfoSnapshot {
            display_id: self.display.cfg.id,
            layer_stack: self.display.layer_stack,
            width: mode.width,
            height: mode.height,
            orientation: self.display.orientation,
            layer_stack_space_rect: self.display.layer_stack_space_rect,
            oriented_display_space_rect: self.display.oriented_display_space_rect,
            power_mode: self.display.power_mode,
        }
    }

    fn active_mode(&self) -> ModeConfig {
        self.display
            .cfg
            .modes
            .iter()
            .find(|m| m.id == self.display.active_mode)
            .cloned()
            .unwrap_or_else(|| self.display.cfg.modes[0].clone())
    }

    /// Builds the stats of one callback entry. `present`: Some((present_time, fence)).
    fn build_stats(
        &mut self,
        e: &CallbackEntry,
        latch_time: i64,
        present_fence: Option<Fence>,
        commit_id: u64,
        now: i64,
        completes_now: bool,
    ) -> CoreTransactionStats {
        let mut surfaces = vec![];
        for lf in &e.layers {
            let Some(l) = self.layers.get_mut(&lf.layer_id) else { continue };
            // the release of the buffer this commit displaced, if the host already returned it
            let mut previous = None;
            if let Some(pos) = l.awaiting.iter().position(|a| a.displaced_in == commit_id && a.released.is_some()) {
                let a = l.awaiting.remove(pos);
                let fence = a.released.unwrap();
                let id = ReleaseCallbackId { buffer_id: a.buffer_id, frame_number: a.frame_number };
                if let Some(ch) = a.channel {
                    self.client_fx.push(ClientEffect::ReleaseBuffer {
                        listener: None,
                        channel: Some(ch),
                        layer_id: lf.layer_id,
                        id,
                        fence: fence.dup(),
                        current_max_acquired_buffer_count: self.cfg.max_acquired_buffer_count,
                        remove_from_cache: false,
                    });
                }
                previous = Some((id, fence));
            }
            let l = self.layers.get(&lf.layer_id).unwrap();
            let frame_number = lf.latched_frame.or(l.current.as_ref().map(|c| c.frame_number)).unwrap_or(0);
            surfaces.push(CoreSurfaceStats {
                layer_id: lf.layer_id,
                acquire_time: latch_time,
                previous_release: previous,
                transform_hint: self.cfg.transform_hint,
                corner_radii: Some(l.state.corner_radii),
                current_max_acquired_buffer_count: self.cfg.max_acquired_buffer_count,
                frame_number,
                previous_frame_number: l.previous_frame_number,
                refresh_start_time: latch_time,
                dequeue_ready_time: 0,
                compositor_timing: CompositorTiming {
                    deadline: self.last_vsync_ts + self.period,
                    interval: self.period,
                    present_latency: self.period * 2,
                },
            });
        }
        let latched = !e.layers.is_empty();
        let _ = (now, completes_now);
        CoreTransactionStats {
            callback_ids: e.ids.clone(),
            latch_time: if latched { latch_time } else { -1 },
            present_fence,
            surfaces,
        }
    }

    /// The host presented the frame of `commit_id` at `present_time`; `present_fence` signals when
    /// it is actually on screen (`NO_FENCE` if it already is).
    pub fn frame_presented(&mut self, commit_id: u64, present_time: i64, present_fence: Fence) {
        while let Some(p) = self.pending_present.front() {
            if p.commit_id > commit_id {
                break;
            }
            let p = self.pending_present.pop_front().unwrap();
            self.complete_present(p, present_time, Some(present_fence.dup()));
        }
        self.update_vsync_demand();
    }

    fn complete_present(&mut self, p: PendingPresent, _present_time: i64, fence: Option<Fence>) {
        // coalesce by listener, in order
        let mut by_listener: BTreeMap<ListenerKey, Vec<CoreTransactionStats>> = BTreeMap::new();
        let mut order: Vec<ListenerKey> = vec![];
        for e in &p.entries {
            let stats = self.build_stats(e, p.commit_time, fence.as_ref().map(|f| f.dup()), p.commit_id, p.commit_time, true);
            if !by_listener.contains_key(&e.listener) {
                order.push(e.listener);
            }
            by_listener.entry(e.listener).or_default().push(stats);
        }
        for l in order {
            self.client_fx.push(ClientEffect::TransactionCompleted { listener: l, stats: by_listener.remove(&l).unwrap() });
        }
        // Buffers the host released before this present was reported whose stats nobody consumed (the
        // displacing transaction had no ON_COMPLETE callback): deliver them now, the late way.
        let mut late: Vec<(LayerId, Awaiting)> = vec![];
        for l in self.layers.values_mut() {
            let mut i = 0;
            while i < l.awaiting.len() {
                if l.awaiting[i].displaced_in <= p.commit_id && l.awaiting[i].released.is_some() {
                    late.push((l.id, l.awaiting.remove(i)));
                } else {
                    i += 1;
                }
            }
        }
        for (layer_id, a) in late {
            let fence = a.released.unwrap_or_default();
            self.release_now(layer_id, a.buffer_id, a.frame_number, a.listener, a.channel, fence);
        }
    }

    fn expire_presents(&mut self, now: i64) {
        while let Some(p) = self.pending_present.front() {
            if now - p.commit_time <= self.cfg.present_timeout_ns {
                break;
            }
            let p = self.pending_present.pop_front().unwrap();
            self.complete_present(p, now, None);
        }
    }

    /// The display is off or the host dropped everything: complete all pending presents now.
    pub fn flush_pending_presents(&mut self, now: i64) {
        while let Some(p) = self.pending_present.pop_front() {
            self.complete_present(p, now, None);
        }
        self.update_vsync_demand();
    }

    // ---- display queries -----------------------------------------------------------------------

    pub fn physical_display_ids(&self) -> Vec<u64> {
        vec![self.display.cfg.id]
    }
    pub fn display_token(&self) -> BinderKey {
        self.display.token
    }
    pub fn is_display_token(&self, key: BinderKey) -> bool {
        self.display.token == key
    }

    pub fn display_state(&self) -> DisplayStateInfo {
        let m = self.active_mode();
        let rect = self.display.layer_stack_space_rect;
        DisplayStateInfo {
            layer_stack: self.display.layer_stack as i32,
            orientation: self.display.orientation as i32,
            layer_stack_space_rect: if rect.is_valid() {
                Size { width: rect.width(), height: rect.height() }
            } else {
                Size { width: m.width, height: m.height }
            },
        }
    }

    pub fn display_stats(&self) -> (i64, i64) {
        (self.last_vsync_ts, self.period)
    }

    pub fn static_display_info(&self) -> StaticDisplayInfo {
        StaticDisplayInfo {
            connection_type: 0,
            port: 0,
            density: self.display.cfg.density_dpi / 160.0,
            secure: self.display.cfg.secure,
            device_product_info: None,
            install_orientation: self.display.cfg.install_orientation,
            screen_part_status: 0,
        }
    }

    pub fn dynamic_display_info(&self) -> DynamicDisplayInfo {
        let c = &self.display.cfg;
        let modes: Vec<DisplayMode> = c
            .modes
            .iter()
            .map(|m| {
                let period = (1e9 / m.refresh_hz as f64) as i64;
                DisplayMode {
                    id: m.id,
                    resolution: Size { width: m.width, height: m.height },
                    x_dpi: c.xdpi,
                    y_dpi: c.ydpi,
                    supported_hdr_types: vec![],
                    peak_refresh_rate: m.refresh_hz,
                    vsync_rate: m.refresh_hz,
                    app_vsync_offset: 0,
                    sf_vsync_offset: 0,
                    presentation_deadline: period,
                    group: m.group,
                    output_type: 0,
                }
            })
            .collect();
        let active = self.active_mode();
        let mut rates: Vec<f32> = c.modes.iter().map(|m| m.refresh_hz).collect();
        rates.dedup();
        let mut color_modes = vec![0, 7];
        if c.wide_color {
            color_modes.push(9);
        }
        DynamicDisplayInfo {
            supported_display_modes: modes,
            active_display_mode_id: active.id,
            render_frame_rate: active.refresh_hz,
            supported_color_modes: color_modes,
            active_color_mode: self.display.active_color_mode,
            hdr_capabilities: HdrCapabilities::default(),
            auto_low_latency_mode_supported: false,
            game_content_type_supported: false,
            preferred_boot_display_mode: -1,
            has_arr_support: false,
            frame_rate_category_rate: (active.refresh_hz / 2.0, active.refresh_hz),
            supported_refresh_rates: rates,
        }
    }

    /// `setActiveColorMode`: NATIVE (0) and SRGB (7) always, DISPLAY_P3 (9) on wide gamut panels.
    pub fn set_active_color_mode(&mut self, mode: i32) -> Result<(), Error> {
        let ok = mode == 0 || mode == 7 || (mode == 9 && self.display.cfg.wide_color);
        if !ok {
            return Err(Error::BadValue);
        }
        self.display.active_color_mode = mode;
        Ok(())
    }

    pub fn display_power_mode(&self) -> i32 {
        self.display.power_mode
    }

    /// `setPowerMode` (HWC2 values: 0 off, 1 doze, 2 on, 3 doze suspend, 4 on suspend).
    pub fn set_power_mode(&mut self, mode: i32, now: i64) -> Result<(), Error> {
        if !(0..=4).contains(&mode) {
            return Err(Error::BadValue);
        }
        if self.display.power_mode != mode {
            self.display.power_mode = mode;
            self.host_fx.push(HostEffect::PowerMode { display_id: self.display.cfg.id, mode });
            if mode == 0 {
                self.flush_pending_presents(now);
            }
        }
        Ok(())
    }

    /// The host changed the active display mode (resolution/refresh) among the configured ones.
    pub fn set_display_mode(&mut self, mode_id: i32, now: i64) -> Result<(), Error> {
        if !self.display.cfg.modes.iter().any(|m| m.id == mode_id) {
            return Err(Error::NameNotFound);
        }
        self.display.active_mode = mode_id;
        self.display_mode_changed(now);
        Ok(())
    }

    /// The host tells the REAL display: modes (size, refresh), active mode, density, dpi, secure,
    /// wide colour, as learned at runtime (a Wayland host gets them from `wl_output` / `xdg_toplevel
    /// configure`). Replaces the `DisplayConfig` given at construction; the display id is kept
    /// (clients cache it). Emits `DisplayChanged` and, to connections registered for it, a
    /// `MODE_AND_FRAME_RATE_CHANGE` event; `getDynamicDisplayInfo*`, `getStaticDisplayInfo` and
    /// `getDisplayState` answer from the new values from now on. Apps keep their own cached
    /// `DisplayInfo` from DisplayManager: pushing the change to them is the window manager's job.
    pub fn set_display_config(&mut self, mut cfg: DisplayConfig, now: i64) -> Result<(), Error> {
        if cfg.modes.is_empty()
            || cfg.modes.iter().any(|m| m.width <= 0 || m.height <= 0 || !(m.refresh_hz > 0.0))
            || !cfg.modes.iter().any(|m| m.id == cfg.active_mode)
            || !(cfg.density_dpi > 0.0)
        {
            return Err(Error::BadValue);
        }
        cfg.id = self.display.cfg.id;
        let active = cfg.active_mode;
        self.display.cfg = cfg;
        self.display.active_mode = active;
        // an explicit projection rect that no longer fits the panel is dropped (back to "whole display")
        self.display.layer_stack_space_rect = Rect::INVALID;
        self.display.oriented_display_space_rect = Rect::INVALID;
        self.display_mode_changed(now);
        Ok(())
    }

    fn display_mode_changed(&mut self, now: i64) {
        let m = self.active_mode();
        self.period = (1e9 / m.refresh_hz as f64) as i64;
        let snap = self.display_snapshot();
        self.host_fx.push(HostEffect::DisplayChanged(snap));
        let targets: Vec<ConnId> =
            self.connections.iter().filter(|(_, c)| c.registration & REG_MODE_CHANGED != 0).map(|(i, _)| *i).collect();
        for conn in targets {
            self.client_fx.push(ClientEffect::DisplayEvent {
                conn,
                event: Event {
                    display_id: self.display.cfg.id,
                    timestamp: now,
                    body: EventBody::ModeChange {
                        mode_id: m.id,
                        vsync_period: self.period,
                        app_vsync_offset: 0,
                        presentation_deadline: self.period,
                    },
                },
            });
        }
    }

    /// `getMaxAcquiredBufferCount`.
    pub fn max_acquired_buffer_count(&self) -> i32 {
        self.cfg.max_acquired_buffer_count as i32
    }

    // ---- vsync connections (EventThread) ------------------------------------------------------

    /// `createDisplayEventConnection`.
    pub fn create_connection(&mut self, uid: i32, registration: i32) -> ConnId {
        let id = self.next_conn;
        self.next_conn += 1;
        self.connections.insert(id, Connection { uid, registration, request: VsyncRequest::None });
        id
    }

    pub fn remove_connection(&mut self, conn: ConnId) {
        self.connections.remove(&conn);
        self.update_vsync_demand();
    }

    /// `setVsyncRate(count)`: 0 stops, 1 every vsync, n every n-th.
    pub fn set_vsync_rate(&mut self, conn: ConnId, count: i32) {
        if count < 0 {
            return;
        }
        if let Some(c) = self.connections.get_mut(&conn) {
            c.request = match count {
                0 => VsyncRequest::None,
                n => VsyncRequest::Periodic(n as u32),
            };
        }
        self.update_vsync_demand();
    }

    /// `requestNextVsync` (`EventThread::requestNextVsync`).
    pub fn request_next_vsync(&mut self, conn: ConnId) {
        if let Some(c) = self.connections.get_mut(&conn) {
            match c.request {
                VsyncRequest::None => c.request = VsyncRequest::Single,
                VsyncRequest::SingleSuppress => c.request = VsyncRequest::Single,
                _ => {}
            }
        }
        self.update_vsync_demand();
    }

    /// `EventThread::generateFrameTimeline`.
    fn generate_frame_timeline(&mut self, frame_interval: i64, timestamp: i64, pref_ept: i64, pref_deadline: i64) -> VsyncEventData {
        let mut out = VsyncEventData { frame_interval, ..Default::default() };
        let cap = FRAME_TIMELINES_CAPACITY as i64;
        let mut idx: u32 = 0;
        let mut m = -cap + 1;
        while (idx as i64) < cap {
            let deadline = pref_deadline + m * frame_interval;
            if deadline <= timestamp {
                m += 1;
                continue;
            }
            let ept = pref_ept + m * frame_interval;
            if ept >= pref_ept + self.cfg.early_latch_max_threshold_ns {
                break;
            }
            if m == 0 {
                out.preferred_frame_timeline_index = idx;
            }
            let id = self.tokens.generate(Prediction { timestamp, deadline, present: ept });
            out.frame_timelines[idx as usize] = FrameTimeline { vsync_id: id, deadline_timestamp: deadline, expected_presentation_time: ept };
            idx += 1;
            m += 1;
        }
        if idx == 0 {
            let id = self.tokens.generate(Prediction { timestamp, deadline: pref_deadline, present: pref_ept });
            out.frame_timelines[0] =
                FrameTimeline { vsync_id: id, deadline_timestamp: pref_deadline, expected_presentation_time: pref_ept };
            idx = 1;
        }
        out.frame_timelines_length = idx;
        out
    }

    fn dispatch_vsync_events(&mut self, now: i64, vsync_ts: i64, period: i64) {
        let count = self.vsync_count;
        let conns: Vec<ConnId> = self.connections.keys().copied().collect();
        let display_id = self.display.cfg.id;
        // the frame produced after this vsync is committed at the next one and shown the one after
        let deadline = vsync_ts + period;
        let ept = vsync_ts + 2 * period;
        for id in conns {
            let consume = {
                let c = self.connections.get_mut(&id).unwrap();
                match c.request {
                    VsyncRequest::None => false,
                    VsyncRequest::SingleSuppress => {
                        c.request = VsyncRequest::None;
                        false
                    }
                    VsyncRequest::Single => {
                        c.request = VsyncRequest::SingleSuppress;
                        true
                    }
                    VsyncRequest::Periodic(1) => true,
                    VsyncRequest::Periodic(n) => count % n == 0,
                }
            };
            if !consume {
                continue;
            }
            let data = self.generate_frame_timeline(period, vsync_ts, ept, deadline);
            self.client_fx.push(ClientEffect::DisplayEvent {
                conn: id,
                event: Event { display_id, timestamp: now.max(vsync_ts), body: EventBody::VSync { count, data } },
            });
        }
    }

    /// `getLatestVsyncEventData`: timelines for a frame started at `now`.
    pub fn latest_vsync_event_data(&mut self, now: i64) -> VsyncEventData {
        let period = self.period;
        let next = if self.last_vsync_ts == 0 {
            now + period
        } else {
            let n = ((now - self.last_vsync_ts) / period + 1).max(1);
            self.last_vsync_ts + n * period
        };
        self.generate_frame_timeline(period, now, next + period, next)
    }

    /// Prediction of a token handed out before (what `frameIsEarly` consults).
    pub fn prediction(&self, vsync_id: i64) -> Option<(i64, i64, i64)> {
        self.tokens.map.get(&vsync_id).map(|p| (p.timestamp, p.deadline, p.present))
    }

    fn update_vsync_demand(&mut self) {
        let want = !self.queues.is_empty()
            || !self.pending_present.is_empty()
            || self.connections.values().any(|c| c.request != VsyncRequest::None)
            || self.layers.values().any(|l| l.dirty)
            || !self.handles_destroyed.is_empty();
        if want != self.vsync_enabled {
            self.vsync_enabled = want;
            self.host_fx.push(HostEffect::SetVsyncEnabled(want));
        }
    }

    pub fn vsync_enabled(&self) -> bool {
        self.vsync_enabled
    }

    // ---- snapshots ---------------------------------------------------------------------------

    fn local_transform(&self, l: &Layer) -> Transform2D {
        let s = &l.state;
        let dest = s.destination_frame;
        if s.flags & layer_flags::E_IGNORE_DESTINATION_FRAME == 0 && !dest.is_empty() {
            // RequestedLayerState::getTransform with a destination frame
            let (dl, dt) = (dest.left.max(0) as f32, dest.top.max(0) as f32);
            if let Some(cur) = &l.current {
                if self.cfg.unscaled_window_layers && is_window_blast_layer(&l.name) {
                    // 1:1 at the frame's top left (cropped to the frame in `visit`)
                    return Transform2D { tx: dl, ty: dt, ..Transform2D::IDENTITY };
                }
                let (mut bw, mut bh) = (cur.buffer.width as f32, cur.buffer.height as f32);
                if s.buffer_transform & 4 != 0 {
                    std::mem::swap(&mut bw, &mut bh);
                }
                let sx = dest.width() as f32 / bw.max(1.0);
                let sy = dest.height() as f32 / bh.max(1.0);
                return Transform2D { a: sx, b: 0.0, c: 0.0, d: sy, tx: dl, ty: dt };
            }
            return Transform2D { tx: dl, ty: dt, ..Transform2D::IDENTITY };
        }
        let m = s.matrix; // dsdx, dtdx, dtdy, dsdy
        Transform2D { a: m[0], b: m[2], c: m[1], d: m[3], tx: s.x, ty: s.y }
    }

    fn compute_snapshots(&self) -> (BTreeMap<LayerId, LayerSnapshot>, Vec<(u32, Vec<LayerId>)>) {
        // children lists: by z, direct (without a relative parent) and relative children
        let mut children: HashMap<LayerId, Vec<LayerId>> = HashMap::new();
        let mut roots: Vec<LayerId> = vec![];
        for l in self.layers.values() {
            if let Some(rp) = l.relative_parent.filter(|rp| self.layers.contains_key(rp)) {
                children.entry(rp).or_default().push(l.id);
            } else if let Some(p) = l.parent.filter(|p| self.layers.contains_key(p)) {
                if l.relative_parent.is_none() {
                    children.entry(p).or_default().push(l.id);
                }
            } else if l.can_be_root && l.parent.is_none() && l.relative_parent.is_none() {
                roots.push(l.id);
            }
        }
        let key = |id: &LayerId| (self.layers[id].state.z, *id);
        roots.sort_by_key(key);
        for v in children.values_mut() {
            v.sort_by_key(key);
        }
        let mut snaps = BTreeMap::new();
        let mut order: BTreeMap<u32, Vec<LayerId>> = BTreeMap::new();
        // traversal state
        struct Ctx {
            alpha: f32,
            transform: Transform2D,
            hidden: bool,
            clip: Option<FloatRect>,
            stack: u32,
        }
        fn visit(
            core: &Core,
            id: LayerId,
            ctx: &Ctx,
            parent_of: Option<LayerId>,
            children: &HashMap<LayerId, Vec<LayerId>>,
            snaps: &mut BTreeMap<LayerId, LayerSnapshot>,
            order: &mut BTreeMap<u32, Vec<LayerId>>,
            visiting: &mut HashSet<LayerId>,
        ) {
            if !visiting.insert(id) {
                return;
            }
            let l = &core.layers[&id];
            // a relative child inherits from its *real* parent; `ctx` carries the real parent's
            // for direct children, and the relative parent's for relative ones (see below)
            let stack = if parent_of.is_none() { l.state.layer_stack } else { ctx.stack };
            let hidden = ctx.hidden || l.hidden();
            let alpha = ctx.alpha * l.alpha().max(0.0);
            let world = ctx.transform.compose(&core.local_transform(l));
            let mut clip = ctx.clip;
            // an unscaled window layer shows only what is inside its destination frame
            let dest = l.state.destination_frame;
            if core.cfg.unscaled_window_layers && l.current.is_some() && !dest.is_empty() && l.state.flags & layer_flags::E_IGNORE_DESTINATION_FRAME == 0 && is_window_blast_layer(&l.name) {
                let c = ctx.transform.bounds_of(FloatRect { left: dest.left as f32, top: dest.top as f32, right: dest.right as f32, bottom: dest.bottom as f32 });
                clip = Some(match clip {
                    None => c,
                    Some(p) => FloatRect { left: p.left.max(c.left), top: p.top.max(c.top), right: p.right.min(c.right), bottom: p.bottom.min(c.bottom) },
                });
            }
            let crop = l.state.crop;
            if crop.is_valid() && !(crop.right == crop.left && crop.bottom == crop.top && crop.right == 0.0 && false) {
                let c = world.bounds_of(crop);
                clip = Some(match clip {
                    None => c,
                    Some(p) => FloatRect {
                        left: p.left.max(c.left),
                        top: p.top.max(c.top),
                        right: p.right.min(c.right),
                        bottom: p.bottom.min(c.bottom),
                    },
                });
            }
            // content bounds
            let bounds = match (&l.current, l.kind) {
                (Some(cur), _) => {
                    let (mut w, mut h) = (cur.buffer.width as f32, cur.buffer.height as f32);
                    if l.state.buffer_transform & 4 != 0 {
                        std::mem::swap(&mut w, &mut h);
                    }
                    Some(FloatRect { left: 0.0, top: 0.0, right: w, bottom: h })
                }
                (None, LayerKind::Effect) if crop.is_valid() => Some(crop),
                _ => None,
            };
            let drawable = l.has_something_to_draw();
            let visible = !hidden && alpha > 0.0 && drawable;
            let task_id = l.state.metadata.get_i32(METADATA_TASK_ID).unwrap_or(-1);
            let window_type = l.state.metadata.get_i32(METADATA_WINDOW_TYPE).unwrap_or(-1);
            let buffer = l.current.as_ref().map(|c| BufferRef {
                buffer_id: c.buffer.id,
                frame_number: c.frame_number,
                width: c.buffer.width,
                height: c.buffer.height,
                stride: c.buffer.stride,
                format: c.buffer.format,
                usage: c.buffer.usage,
                gralloc: GrallocRef(c.buffer.clone()),
            });
            let cr = l.state.corner_radii;
            let snap = LayerSnapshot {
                layer_id: id,
                name: l.name.clone(),
                parent: l.parent,
                kind: l.kind,
                owner_pid: l.owner_pid,
                owner_uid: l.owner_uid,
                task_id,
                window_type,
                layer_stack: stack,
                visible,
                alpha,
                transform: world,
                bounds,
                clip,
                crop,
                buffer,
                buffer_crop: l.state.buffer_crop,
                buffer_transform: l.state.buffer_transform,
                transform_to_display_inverse: l.state.transform_to_display_inverse,
                destination_frame: l.state.destination_frame,
                dataspace: l.state.dataspace,
                opaque: l.state.flags & layer_flags::E_LAYER_OPAQUE != 0,
                secure: l.state.flags & layer_flags::E_LAYER_SECURE != 0,
                skip_screenshot: l.state.flags & layer_flags::E_LAYER_SKIP_SCREENSHOT != 0,
                protected: l.protected,
                color: if l.has_color_fill() && l.current.is_none() && l.kind == LayerKind::Effect {
                    Some([l.state.color[0], l.state.color[1], l.state.color[2]])
                } else {
                    None
                },
                background_color: l.state.bg_color,
                corner_radius: cr.top_left.x,
                shadow_radius: l.state.shadow_radius,
                background_blur_radius: l.state.background_blur_radius,
                transparent_region: l.state.transparent_region.clone(),
                window_name: if l.state.window_info.name.is_empty() { None } else { Some(l.state.window_info.name.clone()) },
                trusted_overlay: l.state.trusted_overlay,
                z_index: usize::MAX,
                mirror_of: l.mirror_of,
            };
            let child_ctx = Ctx { alpha, transform: world, hidden, clip, stack };
            let kids = children.get(&id).cloned().unwrap_or_default();
            let (neg, pos): (Vec<LayerId>, Vec<LayerId>) = kids.into_iter().partition(|k| core.layers[k].state.z < 0);
            // relative children are laid out by this layer's z list, but inherit from their own
            // real parent; approximate with this layer's context unless they are direct children
            fn ctx_for(
                core: &Core,
                snaps: &BTreeMap<LayerId, LayerSnapshot>,
                k: LayerId,
                id: LayerId,
                stack: u32,
                child_ctx: &Ctx,
            ) -> Ctx {
                let kl = &core.layers[&k];
                if kl.relative_parent == Some(id) && kl.parent != Some(id) {
                    // real parent's world state, if the real parent was already visited
                    if let Some(rp) = kl.parent.and_then(|p| snaps.get(&p)) {
                        return Ctx {
                            alpha: rp.alpha,
                            transform: rp.transform,
                            hidden: core.parent_hidden(rp.layer_id),
                            clip: rp.clip,
                            stack,
                        };
                    }
                }
                Ctx { alpha: child_ctx.alpha, transform: child_ctx.transform, hidden: child_ctx.hidden, clip: child_ctx.clip, stack }
            }
            for k in neg {
                let c = ctx_for(core, snaps, k, id, stack, &child_ctx);
                visit(core, k, &c, Some(id), children, snaps, order, visiting);
            }
            let mut snap = snap;
            if snap.visible && l.kind != LayerKind::Mirror {
                let v = order.entry(stack).or_default();
                snap.z_index = v.len();
                v.push(id);
            }
            snaps.insert(id, snap);
            for k in pos {
                let c = ctx_for(core, snaps, k, id, stack, &child_ctx);
                visit(core, k, &c, Some(id), children, snaps, order, visiting);
            }
            visiting.remove(&id);
        }
        let root_ctx = Ctx { alpha: 1.0, transform: Transform2D::IDENTITY, hidden: false, clip: None, stack: 0 };
        let mut visiting = HashSet::new();
        for r in roots {
            visit(self, r, &root_ctx, None, &children, &mut snaps, &mut order, &mut visiting);
        }
        // z_index is the position in the stack's list; the list was built in traversal order
        (snaps, order.into_iter().collect())
    }

    fn parent_hidden(&self, id: LayerId) -> bool {
        let mut cur = Some(id);
        let mut n = 0;
        while let Some(c) = cur {
            let Some(l) = self.layers.get(&c) else { return false };
            if l.hidden() {
                return true;
            }
            cur = l.parent;
            n += 1;
            if n > 1000 {
                return false;
            }
        }
        false
    }

    /// Snapshot of the stack as of the last commit (for screenshots, tests, dumps).
    /// Per task id the number of layers that show a buffer as of the last commit ([`task_coverage`]); 0 = an empty window.
    pub fn task_coverage(&self) -> BTreeMap<i32, usize> {
        task_coverage(self.last_snapshots.values())
    }

    pub fn snapshot(&self, id: LayerId) -> Option<&LayerSnapshot> {
        self.last_snapshots.get(&id)
    }

    pub fn z_order(&self) -> &[(u32, Vec<LayerId>)] {
        &self.last_z
    }

    pub fn layer_parent(&self, id: LayerId) -> Option<LayerId> {
        self.layers.get(&id).and_then(|l| l.parent)
    }

    pub fn layer_name(&self, id: LayerId) -> Option<&str> {
        self.layers.get(&id).map(|l| l.name.as_str())
    }

    pub fn layer_state(&self, id: LayerId) -> Option<&LayerState> {
        self.layers.get(&id).map(|l| &l.state)
    }

    pub fn current_buffer(&self, id: LayerId) -> Option<(u64, u64)> {
        self.layers.get(&id).and_then(|l| l.current.as_ref().map(|c| (c.buffer.id, c.frame_number)))
    }

    pub fn awaiting_release_count(&self) -> usize {
        self.layers.values().map(|l| l.awaiting.len()).sum::<usize>() + self.zombies.len()
    }

    /// Buffer ids of `layer` the host has not released yet (displaced or dropped).
    pub fn awaiting_ids(&self, layer: LayerId) -> Vec<u64> {
        self.layers.get(&layer).map(|l| l.awaiting.iter().map(|a| a.buffer_id).collect()).unwrap_or_default()
    }

    /// Buffers of destroyed layers the host still has to release (`LayerRemoved` told it).
    pub fn zombie_buffers(&self) -> Vec<(LayerId, u64)> {
        self.zombies.iter().map(|a| (a.layer_id, a.buffer_id)).collect()
    }

    pub fn pending_present_count(&self) -> usize {
        self.pending_present.len()
    }

    /// Screen capture is not implemented: the listener gets this status.
    pub fn screen_capture_unsupported(&mut self, listener: ListenerKey) {
        self.client_fx.push(ClientEffect::ScreenCaptureFailed { listener, status: Error::InvalidOperation.status() });
    }
}

/// `RB_SF_TRACE_TREE=1` (or any value but 0): `SFTREE` / `SFGAP` lines per commit on stderr (docs/core/rbsf.md "Tracing a see-through window").
fn trace_tree_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RB_SF_TRACE_TREE").is_some_and(|v| v != "0"))
}

/// Per task id: how many layers show a buffer (visible, own buffer). A task with 0 is empty on the screen; the invariant of a window
/// manager that replaces an activity's window is that no commit takes a task from `> 0` to `0` (test: `no_empty_frame_on_activity_replacement`).
pub fn task_coverage<'a>(snaps: impl IntoIterator<Item = &'a LayerSnapshot>) -> BTreeMap<i32, usize> {
    let mut m = BTreeMap::new();
    for s in snaps {
        if s.task_id >= 0 && s.visible && s.buffer.is_some() && s.kind == LayerKind::BufferState {
            *m.entry(s.task_id).or_insert(0) += 1;
        }
    }
    m
}

#[derive(Clone, Debug)]
pub struct CreatedLayer {
    pub layer_id: LayerId,
    pub name: String,
    pub transform_hint: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Readiness {
    Ready,
    NotReady,
    NotReadyBarrier,
}

#[derive(Default)]
struct CommitCtx {
    hierarchy_changed: bool,
    z_changed: bool,
    display_changed: bool,
    animation: bool,
    removed: Vec<LayerId>,
    buffer_dropped: Vec<LayerId>,
    touched_buffer: BTreeSet<LayerId>,
    commit_callbacks: Vec<CallbackEntry>,
    complete_callbacks: Vec<CallbackEntry>,
}

// ---- state helpers -----------------------------------------------------------------------------

/// `layer_state_t::sanitize` (LayerState.cpp:520).
pub fn sanitize_state(s: &mut LayerState, permissions: u32) {
    if s.what & what::E_MATRIX_CHANGED != 0 && permissions & PERM_ROTATE_SURFACE_FLINGER == 0 {
        let m = s.matrix;
        let t = Transform2D { a: m[0], b: m[2], c: m[1], d: m[3], tx: 0.0, ty: 0.0 };
        if !t.preserves_rects() {
            s.what &= !what::E_MATRIX_CHANGED;
        }
    }
    if s.what & what::E_FLAGS_CHANGED != 0 {
        if s.flags & layer_flags::E_LAYER_IS_DISPLAY_DECORATION != 0 && permissions & PERM_INTERNAL_SYSTEM_WINDOW == 0 {
            s.flags &= !layer_flags::E_LAYER_IS_DISPLAY_DECORATION;
        }
        if s.mask & layer_flags::E_CAN_OCCLUDE_PRESENTATION != 0 && permissions & PERM_ACCESS_SURFACE_FLINGER == 0 {
            s.flags &= !layer_flags::E_CAN_OCCLUDE_PRESENTATION;
            s.mask &= !layer_flags::E_CAN_OCCLUDE_PRESENTATION;
        }
    }
    for bit in [
        what::E_INPUT_INFO_CHANGED,
        what::E_TRUSTED_OVERLAY_CHANGED,
        what::E_DROP_INPUT_MODE_CHANGED,
        what::E_FRAME_RATE_SELECTION_PRIORITY,
    ] {
        if s.what & bit != 0 && permissions & PERM_ACCESS_SURFACE_FLINGER == 0 {
            s.what &= !bit;
        }
    }
}

pub fn sanitize_display(d: &mut TxDisplayState, permissions: u32) {
    if permissions & PERM_ACCESS_SURFACE_FLINGER == 0 {
        d.what &= !(display_what::E_LAYER_STACK_CHANGED | display_what::E_DISPLAY_PROJECTION_CHANGED | display_what::E_SURFACE_CHANGED);
    }
}

/// `layer_state_t::merge` (LayerState.cpp:575): copies the groups `other.what` selects.
pub fn merge_state(me: &mut LayerState, o: &LayerState) {
    use what::*;
    let w = o.what;
    me.what |= w;
    if w & E_POSITION_CHANGED != 0 {
        me.x = o.x;
        me.y = o.y;
    }
    if w & E_LAYER_CHANGED != 0 {
        me.what &= !E_RELATIVE_LAYER_CHANGED;
        me.z = o.z;
    }
    if w & E_ALPHA_CHANGED != 0 {
        me.color[3] = o.color[3];
    }
    if w & E_MATRIX_CHANGED != 0 {
        me.matrix = o.matrix;
    }
    if w & E_TRANSPARENT_REGION_CHANGED != 0 {
        me.transparent_region = o.transparent_region.clone();
    }
    if w & E_FLAGS_CHANGED != 0 {
        me.flags &= !o.mask;
        me.flags |= o.flags & o.mask;
        me.mask |= o.mask;
    }
    if w & E_LAYER_STACK_CHANGED != 0 {
        me.layer_stack = o.layer_stack;
    }
    if w & E_CORNER_RADIUS_CHANGED != 0 {
        me.corner_radii = o.corner_radii;
    }
    if w & E_CLIENT_DRAWN_CORNER_RADIUS_CHANGED != 0 {
        me.client_drawn_corner_radii = o.client_drawn_corner_radii;
        me.client_drawn_corner_radius_crop = o.client_drawn_corner_radius_crop;
    }
    if w & E_BACKGROUND_BLUR_RADIUS_CHANGED != 0 {
        me.background_blur_radius = o.background_blur_radius;
    }
    if w & E_BACKGROUND_BLUR_SCALE_CHANGED != 0 {
        me.background_blur_scale = o.background_blur_scale;
    }
    if w & E_BLUR_REGIONS_CHANGED != 0 {
        me.blur_regions = o.blur_regions.clone();
    }
    if w & E_RELATIVE_LAYER_CHANGED != 0 {
        me.what &= !E_LAYER_CHANGED;
        me.z = o.z;
    }
    if w & E_BUFFER_TRANSFORM_CHANGED != 0 {
        me.buffer_transform = o.buffer_transform;
    }
    if w & E_TRANSFORM_TO_DISPLAY_INVERSE_CHANGED != 0 {
        me.transform_to_display_inverse = o.transform_to_display_inverse;
    }
    if w & E_CROP_CHANGED != 0 {
        me.crop = o.crop;
    }
    if w & E_TRUSTED_PRESENTATION_INFO_CHANGED != 0 {
        me.trusted_presentation_thresholds = o.trusted_presentation_thresholds;
        me.trusted_presentation_listener = o.trusted_presentation_listener.clone();
    }
    if w & E_DATASPACE_CHANGED != 0 {
        me.dataspace = o.dataspace;
    }
    if w & E_EXTENDED_RANGE_BRIGHTNESS_CHANGED != 0 {
        me.desired_hdr_sdr_ratio = o.desired_hdr_sdr_ratio;
        me.current_hdr_sdr_ratio = o.current_hdr_sdr_ratio;
    }
    if w & E_DESIRED_HDR_HEADROOM_CHANGED != 0 {
        me.desired_hdr_sdr_ratio = o.desired_hdr_sdr_ratio;
    }
    if w & E_CACHING_HINT_CHANGED != 0 {
        me.caching_hint = o.caching_hint;
    }
    if w & E_HDR_METADATA_CHANGED != 0 {
        me.hdr_metadata = o.hdr_metadata.clone();
    }
    if w & E_SURFACE_DAMAGE_REGION_CHANGED != 0 {
        me.surface_damage_region = o.surface_damage_region.clone();
    }
    if w & E_API_CHANGED != 0 {
        me.api = o.api;
    }
    if w & E_SIDEBAND_STREAM_CHANGED != 0 {
        me.sideband_stream = o.sideband_stream.clone();
    }
    if w & E_COLOR_TRANSFORM_CHANGED != 0 {
        me.color_transform = o.color_transform;
    }
    if w & E_INPUT_INFO_CHANGED != 0 {
        me.window_info = o.window_info.clone();
    }
    if w & E_BACKGROUND_COLOR_CHANGED != 0 {
        me.bg_color = o.bg_color;
        me.bg_color_dataspace = o.bg_color_dataspace;
    }
    if w & E_METADATA_CHANGED != 0 {
        me.metadata.merge(&o.metadata, true);
    }
    if w & E_SHADOW_RADIUS_CHANGED != 0 {
        me.shadow_radius = o.shadow_radius;
    }
    if w & E_BORDER_SETTINGS_CHANGED != 0 {
        me.border_settings = o.border_settings;
    }
    if w & E_BOX_SHADOW_SETTINGS_CHANGED != 0 {
        me.box_shadow_settings = o.box_shadow_settings.clone();
    }
    if w & E_DEFAULT_FRAME_RATE_COMPATIBILITY_CHANGED != 0 {
        me.default_frame_rate_compatibility = o.default_frame_rate_compatibility;
    }
    if w & E_FRAME_RATE_SELECTION_PRIORITY != 0 {
        me.frame_rate_selection_priority = o.frame_rate_selection_priority;
    }
    if w & E_FRAME_RATE_CHANGED != 0 {
        me.frame_rate = o.frame_rate;
        me.frame_rate_compatibility = o.frame_rate_compatibility;
        me.change_frame_rate_strategy = o.change_frame_rate_strategy;
    }
    if w & E_FRAME_RATE_CATEGORY_CHANGED != 0 {
        me.frame_rate_category = o.frame_rate_category;
        me.frame_rate_category_smooth_switch_only = o.frame_rate_category_smooth_switch_only;
    }
    if w & E_FRAME_RATE_SELECTION_STRATEGY_CHANGED != 0 {
        me.frame_rate_selection_strategy = o.frame_rate_selection_strategy;
    }
    if w & E_FIXED_TRANSFORM_HINT_CHANGED != 0 {
        me.fixed_transform_hint = o.fixed_transform_hint;
    }
    if w & E_AUTO_REFRESH_CHANGED != 0 {
        me.auto_refresh = o.auto_refresh;
    }
    if w & E_TRUSTED_OVERLAY_CHANGED != 0 {
        me.trusted_overlay = o.trusted_overlay;
    }
    if w & E_STRETCH_CHANGED != 0 {
        me.stretch_effect = o.stretch_effect;
    }
    if w & E_EDGE_EXTENSION_CHANGED != 0 {
        me.edge_extension = o.edge_extension;
    }
    if w & E_BUFFER_CROP_CHANGED != 0 {
        me.buffer_crop = o.buffer_crop;
    }
    if w & E_DESTINATION_FRAME_CHANGED != 0 {
        me.destination_frame = o.destination_frame;
    }
    if w & E_DROP_INPUT_MODE_CHANGED != 0 {
        me.drop_input_mode = o.drop_input_mode;
    }
    if w & E_COLOR_CHANGED != 0 {
        me.color[0] = o.color[0];
        me.color[1] = o.color[1];
        me.color[2] = o.color[2];
    }
    if w & E_COLOR_SPACE_AGNOSTIC_CHANGED != 0 {
        me.color_space_agnostic = o.color_space_agnostic;
    }
    if w & E_DIMMING_ENABLED_CHANGED != 0 {
        me.dimming_enabled = o.dimming_enabled;
    }
    if w & E_LUTS_CHANGED != 0 {
        me.luts = o.luts.clone();
    }
    if w & E_PICTURE_PROFILE_HANDLE_CHANGED != 0 {
        me.picture_profile_handle = o.picture_profile_handle;
    }
    if w & E_APP_CONTENT_PRIORITY_CHANGED != 0 {
        me.app_content_priority = o.app_content_priority;
    }
    if w & E_SYSTEM_CONTENT_PRIORITY_CHANGED != 0 {
        me.system_content_priority = o.system_content_priority;
    }
    // eBufferChanged / eReparent / eRelativeLayerChanged / eBufferReleaseChannelChanged are
    // handled by the layer itself (buffer pipeline, tree links).
    let _ = Region::default();
}
