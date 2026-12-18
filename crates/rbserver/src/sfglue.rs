//! SurfaceFlinger inside rbserver (`rbsf`) and the window manager's [`SurfaceProvider`] over it.
//!
//! * [`Sf::start`] builds the `rbsf::SurfaceFlinger` server with a logging compositor [`SfHost`] (no gralloc / GPU in the
//!   VM: buffers are counted, "presented" and released at once), registers `SurfaceFlinger` and `SurfaceFlingerAIDL`, and
//!   drives vsync from a thread at 60 Hz (what a display would do).
//! * [`SfSurfaces`] creates the window layers the way a window manager does through libgui: `createConnection` on
//!   `android.gui.ISurfaceComposer`, then `ISurfaceComposerClient.createSurface(name, flags, parent, metadata)`. The
//!   `SurfaceControl` handed to the app in `relayout` carries that client binder and the layer's handle binder, so the app's own
//!   libgui (`SurfaceControl.Transaction`, `BLASTBufferQueue`) talks to the same server.
//! * Layer *geometry* (position, size, alpha, z-order) is not pushed into rbsf yet: it would be a `setTransactionState` from
//!   the system (docs/SYSTEM.md "Where stage 6 stops"); the compositor reads it from rbwm's effects instead.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbabi_window::sf::{what as lw, FloatRect, JavaTransaction, LayerState, LayerStateFlags, TransactionState};
use rbabi_window::surface::{NativeSurfaceControl, SurfaceControl};
use rbbinder::{Parcel, SpIBinder, Status, StatusT};
use rbsf::aidl::CreateSurfaceResult;
use rbsf::gbuf::Fence;
use rbsf::host::{Host, HostEffect};
use rbsf::layer_state::{LayerMetadata, METADATA_OWNER_PID, METADATA_OWNER_UID, METADATA_TASK_ID, METADATA_WINDOW_TYPE};
use rbsf::service::{monotonic_ns, ServerConfig, SurfaceFlinger, DESC_SF_AIDL, SERVICE_NAME_AIDL, SERVICE_NAME_LEGACY};
use rbsvc_window::deps::{LayerSpec, LeashSpec, SurfaceProvider};
use rbwm::insets::LeashId;
use rbwm::{LayerId, LayerParent, Point, Rect, TaskId, WindowId};

const E_FX_SURFACE_EFFECT: i32 = 0x20000;
const E_FX_SURFACE_BUFFER_STATE: i32 = 0x40000;
const E_FX_SURFACE_CONTAINER: i32 = 0x80000;
/// `layer_state_t::eLayerHidden`
const LAYER_HIDDEN: u32 = 0x01;

/// Counters the evidence printout reads.
#[derive(Default)]
pub struct SfStats {
    pub imports: std::sync::atomic::AtomicU64,
    pub commits: std::sync::atomic::AtomicU64,
    pub removed: std::sync::atomic::AtomicU64,
}

enum Job {
    Present(u64),
}

struct SfHost {
    tx: Mutex<Sender<Job>>,
    stats: Arc<SfStats>,
    log: bool,
    /// `RB_SF_DUMP=DIR`: keep the layers' buffers and write PNGs on request (`crate::framedump`).
    dump: Option<Arc<crate::framedump::FrameDump>>,
}

impl Host for SfHost {
    fn apply(&mut self, e: HostEffect) {
        if self.log && std::env::var_os("RBSF_DEBUG").is_some() {
            eprintln!("rbserver: sf: host effect {}", match &e {
                HostEffect::ImportBuffer(_) => "ImportBuffer",
                HostEffect::Commit(_) => "Commit",
                HostEffect::LayerRemoved { .. } => "LayerRemoved",
                HostEffect::BufferEvicted { .. } => "BufferEvicted",
                HostEffect::DisplayChanged(_) => "DisplayChanged",
                HostEffect::PowerMode { .. } => "PowerMode",
                HostEffect::SetVsyncEnabled(_) => "SetVsyncEnabled",
            });
        }
        match e {
            HostEffect::ImportBuffer(i) => {
                if let Some(d) = &self.dump {
                    d.import(i.buffer_id, i.buffer.clone());
                }
                self.stats.imports.fetch_add(1, Ordering::Relaxed);
                if self.log {
                    eprintln!("rbserver: sf: import buffer {:#x} {}x{} for layer {} frame {}", i.buffer_id, i.buffer.width, i.buffer.height, i.layer_id, i.frame_number);
                }
            }
            HostEffect::Commit(c) => {
                if let Some(d) = &self.dump {
                    d.commit(&c);
                }
                self.stats.commits.fetch_add(1, Ordering::Relaxed);
                if self.log {
                    for s in &c.changed {
                        eprintln!("rbserver: sf: commit {} layer {} '{}' visible={} task={} buffer={} pos=({},{}) clip={:?}", c.commit_id, s.layer_id, s.name, s.visible, s.task_id, s.buffer.is_some(), s.transform.tx, s.transform.ty, s.clip.map(|r| (r.left, r.top, r.right, r.bottom)));
                    }
                }
                let _ = self.tx.lock().unwrap().send(Job::Present(c.commit_id));
            }
            HostEffect::LayerRemoved { layer_id } => {
                if let Some(d) = &self.dump {
                    d.layer_removed(layer_id);
                }
                self.stats.removed.fetch_add(1, Ordering::Relaxed);
                if self.log {
                    eprintln!("rbserver: sf: layer {layer_id} removed");
                }
            }
            HostEffect::BufferEvicted { .. } | HostEffect::DisplayChanged(_) | HostEffect::PowerMode { .. } | HostEffect::SetVsyncEnabled(_) => {}
        }
    }
}

pub struct Sf {
    pub sf: SurfaceFlinger,
    pub stats: Arc<SfStats>,
    stop: Arc<AtomicBool>,
    /// the Wayland host runs (`--wayland`; its handle lives in the `WaylandLink`); false = the headless VM path
    pub wayland: bool,
}

impl Sf {
    /// `wl`: the Rubisco compositor path (rbwayland as the Host, rbwayland's own vsync from frame callbacks, no 60 Hz thread).
    pub fn start(cm: &SpIBinder, log: bool, wl: Option<(&Arc<crate::waylandglue::WaylandLink>, rbwayland::Config)>) -> Result<Sf, String> {
        if let Some((link, config)) = wl {
            let (host, wlink) = rbwayland::channel().map_err(|e| e.to_string())?;
            // desktop windows (no shell bridge = no app id prefix yet): an app's own window layer is shown 1:1 while it catches up with a new frame, never stretched
            let mut server_config = ServerConfig::default();
            server_config.core.unscaled_window_layers = link.app_id_prefix.get().is_none();
            let sf = SurfaceFlinger::new(server_config, Box::new(host));
            for (name, b) in [(SERVICE_NAME_LEGACY, sf.legacy_service()), (SERVICE_NAME_AIDL, sf.aidl_service())] {
                crate::sm::add_service(cm, name, &b, true, crate::DUMP_PRIORITY_DEFAULT).map_err(|e| format!("addService({name}): {e}"))?;
            }
            let deps = rbwayland::Deps {
                sf: Arc::new(sf.clone()),
                windows: link.registry.clone(),
                sizes: link.clone(),
                closes: link.clone(),
                outputs: link.clone(),
                input: Some(link.clone()),
                data: Some(link.data.clone()), // clipboard and drops of other clients (crate::bridgeglue)
            };
            let handle = wlink.spawn(config, deps).map_err(|e| e.to_string())?;
            let _ = link.handle.set(handle);
            if log {
                // frame statistics of the desktop windows, every 2 s while frames flow (docs/NATIVE.md "Numbers (GPU)")
                let link = link.clone();
                let _ = std::thread::Builder::new().name("rbwl-stats".into()).spawn(move || {
                    let mut last = rbwayland::Stats::default();
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        let Some(h) = link.handle.get() else { continue };
                        let s = h.stats();
                        let n = s.gaps.iter().sum::<u64>() - last.gaps.iter().sum::<u64>();
                        if n > 0 {
                            let d = |i: usize| s.gaps[i] - last.gaps[i];
                            eprintln!(
                                "rbserver: wlstats: {n} frame commits in 2 s ({:.1}/s); gaps <=8.4ms {} <=16.8ms {} <=25ms {} <=33.4ms {} longer {}; max gap {:.1} ms; {} wayland commits, {} imports ({} dmabuf, {} shm)",
                                n as f64 / 2.0, d(0), d(1), d(2), d(3), d(4), s.gap_max_ns as f64 / 1e6, s.wayland_commits - last.wayland_commits, s.imports_dmabuf + s.imports_shm - last.imports_dmabuf - last.imports_shm, s.imports_dmabuf - last.imports_dmabuf, s.imports_shm - last.imports_shm
                            );
                        }
                        last = s;
                    }
                });
            }
            return Ok(Sf { sf, stats: Arc::new(SfStats::default()), stop: Arc::new(AtomicBool::new(false)), wayland: true });
        }
        let (tx, rx) = channel();
        let stats = Arc::new(SfStats::default());
        let dump = std::env::var("RB_SF_DUMP").ok().filter(|d| !d.is_empty()).map(|d| crate::framedump::FrameDump::new(d, (1080, 2340)));
        let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(SfHost { tx: Mutex::new(tx), stats: stats.clone(), log, dump: dump.clone() }));
        for (name, b) in [(SERVICE_NAME_LEGACY, sf.legacy_service()), (SERVICE_NAME_AIDL, sf.aidl_service())] {
            crate::sm::add_service(cm, name, &b, true, crate::DUMP_PRIORITY_DEFAULT).map_err(|e| format!("addService({name}): {e}"))?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (sf, stop) = (sf.clone(), stop.clone());
            std::thread::Builder::new()
                .name("rbsf-vsync".into())
                .spawn(move || {
                    let period = 1_000_000_000i64 / 60;
                    let mut tick = 0u64;
                    while !stop.load(Ordering::SeqCst) {
                        tick += 1;
                        if log && tick % 120 == 0 {
                            let (l, p) = sf.with_core(|c| (c.layer_count(), c.pending_transaction_count()));
                            if l > 0 || p > 0 {
                                eprintln!("rbserver: sf: tick {tick}: {l} layer(s), {p} pending transaction(s)");
                            }
                        }
                        let t = monotonic_ns();
                        sf.vsync(t, t, period);
                        // the compositor "reads" every buffer instantly: release whatever the core waits for BEFORE the present is
                        // reported. SurfaceFlinger does the same in effect: the buffer a commit displaced is released (with its
                        // fence) by the time the present of that commit completes, so `previousReleaseCallbackId` rides the stats
                        // of the transaction that replaced it and BLASTBufferQueue frees it before it looks at the completed
                        // transaction. Released after the present, the release callback trailed the stats by a message and
                        // BBQ "faked" it for every frame ("Faking releaseBufferCallback from transactionCompleteCallback").
                        let waiting: Vec<(i32, u64)> = sf.with_core(|c| (1..256).flat_map(|l| c.awaiting_ids(l).into_iter().map(move |b| (l, b))).collect());
                        for (l, b) in waiting {
                            sf.buffer_released(l, b, Fence::NO_FENCE);
                        }
                        while let Ok(Job::Present(c)) = rx.try_recv() {
                            sf.frame_presented(c, monotonic_ns(), Fence::NO_FENCE);
                        }
                        if tick % 6 == 0 {
                            if let Some(d) = &dump {
                                d.poll();
                            }
                        }
                        std::thread::sleep(Duration::from_nanos(period as u64));
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        Ok(Sf { sf, stats, stop, wayland: false })
    }
}

impl Drop for Sf {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The window manager creates layers while serving an app's transaction: rbsf must see the system server (uid 1000: may add root layers,
/// own layers on behalf of the app), not the app.
struct AsSystem(rbbinder::CallingIdentity);

impl AsSystem {
    fn new() -> AsSystem {
        AsSystem(rbbinder::clear_calling_identity())
    }
}

impl Drop for AsSystem {
    fn drop(&mut self) {
        rbbinder::restore_calling_identity(self.0);
    }
}

struct Conn {
    client: SpIBinder,
}

struct Layers {
    conn: Option<Conn>,
    /// per-task container layers (`Task#N`): the parent of the task's windows
    tasks: HashMap<i32, SpIBinder>,
    /// window layer -> (handle, rbsf layer id)
    windows: HashMap<LayerId, (SpIBinder, i32)>,
    /// window layer -> the buffer layer the app draws into (the child of the window container above)
    buffers: HashMap<LayerId, (SpIBinder, i32)>,
    window_by_id: HashMap<WindowId, LayerId>,
    /// window layer -> the task it is in
    wtask: HashMap<LayerId, i32>,
    /// window layers the window manager showed (and did not hide since)
    shown: std::collections::HashSet<LayerId>,
    /// window layers whose hide waits for the buffer of the window that replaces them ([`SfSurfaces::set_layer_visible`])
    deferred: std::collections::HashSet<LayerId>,
    leashes: HashMap<LeashId, SpIBinder>,
    /// `--insets-debug`: per task, a pool of [`OVERLAY_POOL`] effect layers (child of the task's container) that tint the insets regions
    overlay: HashMap<i32, Vec<(SpIBinder, i32)>>,
}

/// How many tinted regions an insets debug overlay can show (status bar, navigation bar, cutout rects, gesture edges, keyboard).
const OVERLAY_POOL: usize = 8;

/// A tinted region of the insets debug overlay: display pixels and straight RGBA.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayRegion {
    pub rect: Rect,
    pub rgba: [f32; 4],
}

pub struct SfSurfaces {
    sf: SurfaceFlinger,
    layers: Mutex<Layers>,
    log: bool,
    next_tx: std::sync::atomic::AtomicU64,
    /// what the insets debug overlay shows now (`None`: the overlay is off)
    overlay: Mutex<Option<HashMap<i32, Vec<OverlayRegion>>>>,
    me: std::sync::Weak<SfSurfaces>,
}

/// How long the hide of a replaced window waits for its replacement's first buffer (`BLASTSyncEngine` gives up after 5 s as well;
/// a window that never draws must not keep the old one on screen for ever).
const HIDE_WAIT: Duration = Duration::from_millis(1000);

impl SfSurfaces {
    pub fn new(sf: SurfaceFlinger, log: bool) -> Arc<SfSurfaces> {
        Arc::new_cyclic(|me| SfSurfaces {
            sf,
            layers: Mutex::new(Layers { conn: None, tasks: HashMap::new(), windows: HashMap::new(), buffers: HashMap::new(), window_by_id: HashMap::new(), wtask: HashMap::new(), shown: Default::default(), deferred: Default::default(), leashes: HashMap::new(), overlay: HashMap::new() }),
            log,
            next_tx: std::sync::atomic::AtomicU64::new(1),
            overlay: Mutex::new(None),
            me: me.clone(),
        })
    }

    /// A window of `layer`'s task that the window manager showed and whose buffer layer has no buffer in rbsf yet: showing it is
    /// pending, and the window that is on screen now must stay until it is there.
    fn replacement_pending(&self, l: &Layers, layer: LayerId) -> bool {
        let Some(task) = l.wtask.get(&layer) else { return false };
        l.shown.iter().filter(|w| **w != layer && l.wtask.get(*w) == Some(task)).any(|w| l.buffers.get(w).is_some_and(|(_, id)| self.sf.with_core(|c| c.current_buffer(*id).is_none())))
    }

    /// `--insets-debug`: tints `regions` (bars, cutout, gesture edges, in display pixels) on top of every task's window. `None` turns it off.
    /// Effect layers under the task containers: they travel through rbsf like any layer and show up on the compositor
    /// (a solid colour of the right size and alpha), so a screenshot of the window shows where the insets are.
    pub fn set_debug_overlay(&self, regions: Option<HashMap<i32, Vec<OverlayRegion>>>) {
        {
            let mut cur = self.overlay.lock().unwrap();
            if *cur == regions {
                return;
            }
            *cur = regions;
        }
        let tasks: Vec<i32> = self.layers.lock().unwrap().tasks.keys().copied().collect();
        for t in tasks {
            let _ = self.update_overlay(t);
        }
    }

    /// The pool of overlay layers of one task (made when the task's container is), updated to the current regions.
    fn update_overlay(&self, task: i32) -> Result<(), StatusT> {
        let regions = self.overlay.lock().unwrap().clone();
        let regions = regions.map(|m| m.get(&task).cloned().unwrap_or_default());
        let Some(regions) = regions else {
            // off: hide what exists
            let pool = self.layers.lock().unwrap().overlay.get(&task).cloned().unwrap_or_default();
            for (h, id) in pool {
                self.push_handle(h, id, |ls| {
                    ls.what |= lw::FLAGS;
                    ls.flags = LAYER_HIDDEN;
                    ls.mask = LAYER_HIDDEN;
                });
            }
            return Ok(());
        };
        let _sys = AsSystem::new();
        let (pool, parent) = {
            let mut l = self.layers.lock().unwrap();
            let Some(parent) = l.tasks.get(&task).cloned() else { return Ok(()) };
            if !l.overlay.contains_key(&task) {
                let client = self.connection(&mut l)?;
                let mut md = LayerMetadata::default();
                md.set_i32(METADATA_TASK_ID, task);
                let mut pool = vec![];
                for k in 0..OVERLAY_POOL {
                    let c = self.create_surface(&client, &format!("InsetsDebug{k}#Task={task}"), E_FX_SURFACE_EFFECT, Some(&parent), &md)?;
                    pool.push((c.handle.ok_or(rbbinder::status::UNEXPECTED_NULL)?, c.layer_id));
                }
                l.overlay.insert(task, pool);
            }
            (l.overlay[&task].clone(), parent)
        };
        let _ = parent;
        for (k, (h, id)) in pool.into_iter().enumerate() {
            let region = regions.get(k).filter(|r| !r.rect.is_empty());
            self.push_handle(h, id, |ls| {
                ls.what |= lw::FLAGS;
                ls.mask = LAYER_HIDDEN;
                ls.flags = if region.is_some() { 0 } else { LAYER_HIDDEN };
                if let Some(r) = region {
                    ls.what |= lw::POSITION | lw::CROP | lw::COLOR | lw::ALPHA | lw::LAYER;
                    ls.x = r.rect.left as f32;
                    ls.y = r.rect.top as f32;
                    ls.crop = FloatRect { left: 0.0, top: 0.0, right: r.rect.width() as f32, bottom: r.rect.height() as f32 };
                    ls.color = [r.rgba[0], r.rgba[1], r.rgba[2], r.rgba[3]];
                    // above every window of the task (windows count up from 0)
                    ls.z = 100_000 + k as i32;
                }
            });
        }
        Ok(())
    }

    /// One `setTransactionState` from the system with one layer state for a layer given by handle.
    fn push_handle(&self, handle: SpIBinder, lid: i32, fill: impl FnOnce(&mut LayerState)) {
        let _sys = AsSystem::new();
        let mut ls = LayerState::new(handle, lid);
        fill(&mut ls);
        let mut st = TransactionState::new(0x5359_0000_0000_0000 | self.next_tx.fetch_add(1, Ordering::Relaxed));
        st.composer_states.push(ls);
        let mut d = Parcel::new();
        d.write_interface_token(rbsf::txn::DESCRIPTOR_UI_SURFACE_COMPOSER);
        st.write(&mut d, &LayerStateFlags::RELEASE);
        d.write_strong_binder(None);
        if let Err(e) = self.sf.legacy_service().transact(rbsf::txn::SET_TRANSACTION_STATE, &d, 0) {
            eprintln!("rbserver: sf: setTransactionState for an overlay layer failed: {e}");
        }
    }

    fn connection(&self, l: &mut Layers) -> Result<SpIBinder, StatusT> {
        if let Some(c) = &l.conn {
            return Ok(c.client.clone());
        }
        let mut d = Parcel::new();
        d.write_interface_token(DESC_SF_AIDL);
        let mut r = self.sf.aidl_service().transact(rbsf::codes::sf::CREATE_CONNECTION, &d, 0)?;
        Status::read_header(&mut r).map_err(|_| rbbinder::status::FAILED_TRANSACTION)?;
        let client = r.read_strong_binder()?.ok_or(rbbinder::status::UNEXPECTED_NULL)?;
        l.conn = Some(Conn { client: client.clone() });
        Ok(client)
    }

    fn create_surface(&self, client: &SpIBinder, name: &str, flags: i32, parent: Option<&SpIBinder>, md: &LayerMetadata) -> Result<CreateSurfaceResult, StatusT> {
        let mut d = Parcel::new();
        d.write_interface_token(rbsf::service::DESC_CLIENT);
        d.write_str16(name);
        d.write_i32(flags);
        d.write_strong_binder(parent);
        d.write_i32(1); // writeParcelable marker
        md.write(&mut d);
        let mut r = client.transact(rbsf::codes::client::CREATE_SURFACE, &d, 0)?;
        Status::read_header(&mut r).map_err(|e| {
            eprintln!("rbserver: sf: createSurface({name}) refused: {e}");
            rbbinder::status::FAILED_TRANSACTION
        })?;
        if r.read_i32()? != 1 {
            return Err(rbbinder::status::UNEXPECTED_NULL);
        }
        CreateSurfaceResult::read_from_parcel(&mut r)
    }
}

impl SfSurfaces {
    /// One `setTransactionState` from the system with one layer state for `layer` (a window layer created by [`create_layer`]).
    fn push(&self, layer: LayerId, fill: impl FnOnce(&mut LayerState)) {
        let (handle, lid) = match self.layers.lock().unwrap().windows.get(&layer) {
            Some((h, id)) => (h.clone(), *id),
            None => return,
        };
        self.push_to(handle, lid, layer, fill)
    }

    /// `Transaction.show/hide`: eLayerHidden of the layer's flags
    fn push_hidden(&self, layer: LayerId, hidden: bool) {
        self.push(layer, |ls| {
            ls.what |= lw::FLAGS;
            ls.flags = if hidden { LAYER_HIDDEN } else { 0 };
            ls.mask = LAYER_HIDDEN;
        });
    }

    fn push_to(&self, handle: SpIBinder, lid: i32, layer: LayerId, fill: impl FnOnce(&mut LayerState)) {
        let _sys = AsSystem::new();
        let mut ls = LayerState::new(handle, lid);
        fill(&mut ls);
        let mut st = TransactionState::new(0x5359_0000_0000_0000 | self.next_tx.fetch_add(1, Ordering::Relaxed));
        st.composer_states.push(ls);
        let mut d = Parcel::new();
        d.write_interface_token(rbsf::txn::DESCRIPTOR_UI_SURFACE_COMPOSER);
        st.write(&mut d, &LayerStateFlags::RELEASE);
        d.write_strong_binder(None);
        if let Err(e) = self.sf.legacy_service().transact(rbsf::txn::SET_TRANSACTION_STATE, &d, 0) {
            eprintln!("rbserver: sf: setTransactionState for layer {layer:?} failed: {e}");
        }
    }
}

impl SurfaceProvider for SfSurfaces {
    fn create_layer(&self, spec: &LayerSpec) -> Result<SurfaceControl, StatusT> {
        let _sys = AsSystem::new();
        let mut l = self.layers.lock().unwrap();
        let mut new_task = None;
        let client = self.connection(&mut l)?;
        let mut md = LayerMetadata::default();
        md.set_i32(METADATA_OWNER_UID, spec.owner_uid);
        md.set_i32(METADATA_WINDOW_TYPE, spec.window_type);
        let parent = match spec.parent {
            LayerParent::Task(TaskId(t)) => {
                md.set_i32(METADATA_TASK_ID, t);
                if !l.tasks.contains_key(&t) {
                    let mut tmd = LayerMetadata::default();
                    tmd.set_i32(METADATA_TASK_ID, t);
                    let c = self.create_surface(&client, &format!("Task={t}"), E_FX_SURFACE_CONTAINER, None, &tmd)?;
                    l.tasks.insert(t, c.handle.ok_or(rbbinder::status::UNEXPECTED_NULL)?);
                    new_task = Some(t);
                }
                l.tasks.get(&t).cloned()
            }
            LayerParent::Window(w) => l.window_by_id.get(&w).and_then(|lid| l.windows.get(lid)).map(|(h, _)| h.clone()),
            LayerParent::Display(_) => None,
        };
        md.set_i32(METADATA_OWNER_PID, 0);
        // `WindowState` is a container layer that owns the window's position, crop, z and visibility; the buffer layer the app gets
        // (`ViewRootImpl.mSurfaceControl`, `WindowStateAnimator.createSurfaceLocked`: `setParent(win.getSurfaceControl())`) is its child.
        // The app's BLASTBufferQueue sets a destination frame (0, 0, w, h) on its layer and SurfaceFlinger then ignores `setPosition`
        // of that very layer (`RequestedLayerState::getTransform`): with one layer per window a popup or a dialog at a non-zero position
        // was drawn at the origin (and its input was where the window manager had put it: "clicks at the wrong spot").
        let container = self.create_surface(&client, &format!("{}#win", spec.name), E_FX_SURFACE_CONTAINER, parent.as_ref(), &md)?;
        let chandle = container.handle.clone().ok_or(rbbinder::status::UNEXPECTED_NULL)?;
        let c = self.create_surface(&client, &spec.name, E_FX_SURFACE_BUFFER_STATE, Some(&chandle), &md)?;
        let handle = c.handle.ok_or(rbbinder::status::UNEXPECTED_NULL)?;
        l.windows.insert(spec.layer, (chandle, container.layer_id));
        l.buffers.insert(spec.layer, (handle.clone(), c.layer_id));
        l.window_by_id.insert(spec.window, spec.layer);
        if let LayerParent::Task(TaskId(t)) = spec.parent {
            l.wtask.insert(spec.layer, t);
        }
        drop(l);
        // the insets debug overlay of a task that did not exist before
        if let Some(t) = new_task.filter(|_| self.overlay.lock().unwrap().is_some()) {
            let _ = self.update_overlay(t);
        }
        if self.log {
            eprintln!("rbserver: sf: createSurface '{}' -> layer {} under container layer {} (rbwm {:?}, parent {:?})", c.layer_name, c.layer_id, container.layer_id, spec.layer, spec.parent);
        }
        Ok(SurfaceControl {
            width: 0,
            height: 0,
            native: Some(NativeSurfaceControl { client: Some(client), handle: Some(handle), layer_id: c.layer_id, name: c.layer_name, transform_hint: c.transform_hint as u32, width: 0, height: 0, format: 0 }),
        })
    }

    fn set_layer_geometry(&self, layer: LayerId, position: Point, size: (i32, i32), frame: Rect) {
        if self.log {
            eprintln!("rbserver: sf: layer {layer:?} geometry: position ({}, {}) size {}x{} frame {frame:?}", position.x, position.y, size.0, size.1);
        }
        // `Transaction.setPosition` + `setWindowCrop`: the position under the parent, the crop to the window's size (frame bounds)
        self.push(layer, |ls| {
            ls.what |= lw::POSITION;
            ls.x = position.x as f32;
            ls.y = position.y as f32;
            if size.0 > 0 && size.1 > 0 {
                ls.what |= lw::CROP;
                ls.crop = FloatRect { left: 0.0, top: 0.0, right: size.0 as f32, bottom: size.1 as f32 };
            }
        });
    }

    fn set_layer_visible(&self, layer: LayerId, visible: bool) {
        if self.log {
            eprintln!("rbserver: sf: layer {layer:?} visible={visible}");
        }
        {
            let mut l = self.layers.lock().unwrap();
            if visible {
                l.shown.insert(layer);
                l.deferred.remove(&layer);
            } else {
                l.shown.remove(&layer);
                // the window that replaces this one drew (the window manager says so), but its buffer may still be on its way (an acquire
                // fence not signaled yet, the app's transaction in another queue): hide only once it is there, so that the
                // commit that takes this window away has the new one's picture in it. Never wait for ever.
                if self.replacement_pending(&l, layer) && l.deferred.insert(layer) {
                    drop(l);
                    if let Some(me) = self.me.upgrade() {
                        let _ = std::thread::Builder::new().name("rbsf-hide".into()).spawn(move || {
                            let t0 = std::time::Instant::now();
                            loop {
                                std::thread::sleep(Duration::from_millis(2));
                                let l = me.layers.lock().unwrap();
                                if !l.deferred.contains(&layer) || !l.windows.contains_key(&layer) {
                                    return; // shown again, or gone
                                }
                                if !me.replacement_pending(&l, layer) || t0.elapsed() > HIDE_WAIT {
                                    drop(l);
                                    me.layers.lock().unwrap().deferred.remove(&layer);
                                    me.push_hidden(layer, true);
                                    return;
                                }
                            }
                        });
                    }
                    return;
                }
            }
        }
        self.push_hidden(layer, !visible);
    }

    fn set_layer_alpha(&self, layer: LayerId, alpha: f32) {
        self.push(layer, |ls| {
            ls.what |= lw::ALPHA;
            ls.color[3] = alpha;
        });
    }

    /// `ActivityRecord.reparent`: the window's container moves under the new task's container, and the task id the layers carry
    /// (what the compositor window of rbwayland is chosen by) follows. Without this the activity that went to the picture-in-picture
    /// task would keep being drawn in its old task's window.
    fn reparent_layer(&self, layer: LayerId, parent: LayerParent) {
        let LayerParent::Task(TaskId(t)) = parent else { return };
        let (task_handle, container, buffer, client) = {
            let _sys = AsSystem::new();
            let mut l = self.layers.lock().unwrap();
            let Ok(client) = self.connection(&mut l) else { return };
            if !l.tasks.contains_key(&t) {
                let mut tmd = LayerMetadata::default();
                tmd.set_i32(METADATA_TASK_ID, t);
                match self.create_surface(&client, &format!("Task={t}"), E_FX_SURFACE_CONTAINER, None, &tmd) {
                    Ok(c) => {
                        let Some(h) = c.handle else { return };
                        l.tasks.insert(t, h);
                    }
                    Err(_) => return,
                }
            }
            l.wtask.insert(layer, t);
            (l.tasks.get(&t).cloned(), l.windows.get(&layer).cloned(), l.buffers.get(&layer).cloned(), client)
        };
        let (Some(task_handle), Some((ch, cid))) = (task_handle, container) else { return };
        if self.log {
            eprintln!("rbserver: sf: layer {layer:?} reparented under task {t}");
        }
        self.push_to(ch, cid, layer, |ls| {
            ls.what |= lw::METADATA;
            ls.reparent(Some(NativeSurfaceControl { client: Some(client), handle: Some(task_handle), layer_id: 0, name: String::new(), transform_hint: 0, width: 0, height: 0, format: 0 }));
            ls.metadata.set_i32(METADATA_TASK_ID, t);
        });
        if let Some((bh, bid)) = buffer {
            self.push_to(bh, bid, layer, |ls| {
                ls.what |= lw::METADATA;
                ls.metadata.set_i32(METADATA_TASK_ID, t);
            });
        }
    }

    fn set_layer_order(&self, _parent: LayerParent, order: &[(WindowId, LayerId)]) {
        // bottom to top = increasing z under the same parent (`Transaction.setLayer`)
        for (z, (_, layer)) in order.iter().enumerate() {
            self.push(*layer, |ls| {
                ls.what |= lw::LAYER;
                ls.z = z as i32;
            });
        }
    }

    /// The synchronous BLAST transaction `IWindowSession.finishDrawing` carries (the first frame's buffer): applied to rbsf as the
    /// `setTransactionState` the client's libgui would have sent (same wire layout: `JavaTransaction.state` is a `TransactionState`).
    fn apply_post_draw_transaction(&self, layer: LayerId, window: WindowId, seq_id: i32, tx: Option<JavaTransaction>) {
        let Some(tx) = tx else { return };
        let _sys = AsSystem::new();
        let mut d = Parcel::new();
        d.write_interface_token(rbsf::txn::DESCRIPTOR_UI_SURFACE_COMPOSER);
        tx.state.write(&mut d, &LayerStateFlags::RELEASE);
        // the system's own queue (no apply token), the one the window manager's show / hide / geometry transactions are in: the first
        // buffer (held back while its acquire fence is unsignaled) and the show of its window, and the hide of the window it replaces,
        // are applied in this order or not at all, never the hide without the buffer (a window with nothing to show)
        d.write_strong_binder(None);
        let n = tx.state.composer_states.len();
        let r = self.sf.legacy_service().transact(rbsf::txn::SET_TRANSACTION_STATE, &d, 0);
        if self.log {
            eprintln!("rbserver: sf: finishDrawing transaction {:#x} of window {window:?} layer {layer:?} seq {seq_id} ({n} layer state(s), {} callback(s), {} merged) -> setTransactionState {}", tx.state.id, tx.state.callbacks.flattened.len(), tx.state.merged_transaction_ids.len(), match &r {
                Ok(_) => "ok".to_string(),
                Err(e) => format!("failed: {e}"),
            });
        }
    }

    fn destroy_layer(&self, layer: LayerId, window: WindowId) {
        let mut l = self.layers.lock().unwrap();
        l.windows.remove(&layer);
        l.buffers.remove(&layer);
        l.wtask.remove(&layer);
        l.shown.remove(&layer);
        l.deferred.remove(&layer);
        l.window_by_id.remove(&window);
    }

    fn create_insets_leash(&self, spec: &LeashSpec) -> Result<SurfaceControl, StatusT> {
        let _sys = AsSystem::new();
        let mut l = self.layers.lock().unwrap();
        let client = self.connection(&mut l)?;
        let c = self.create_surface(&client, &format!("InsetsLeash#{}", spec.source_id), E_FX_SURFACE_CONTAINER, None, &LayerMetadata::default())?;
        let handle = c.handle.ok_or(rbbinder::status::UNEXPECTED_NULL)?;
        l.leashes.insert(spec.leash, handle.clone());
        Ok(SurfaceControl {
            width: 0,
            height: 0,
            native: Some(NativeSurfaceControl { client: Some(client), handle: Some(handle), layer_id: c.layer_id, name: c.layer_name, transform_hint: 0, width: 0, height: 0, format: 0 }),
        })
    }

    fn destroy_insets_leash(&self, leash: LeashId) {
        self.layers.lock().unwrap().leashes.remove(&leash);
    }
}
