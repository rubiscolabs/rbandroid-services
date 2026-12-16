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
            let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(host));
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
    window_by_id: HashMap<WindowId, LayerId>,
    leashes: HashMap<LeashId, SpIBinder>,
}

pub struct SfSurfaces {
    sf: SurfaceFlinger,
    layers: Mutex<Layers>,
    log: bool,
    next_tx: std::sync::atomic::AtomicU64,
}

impl SfSurfaces {
    pub fn new(sf: SurfaceFlinger, log: bool) -> Arc<SfSurfaces> {
        Arc::new(SfSurfaces { sf, layers: Mutex::new(Layers { conn: None, tasks: HashMap::new(), windows: HashMap::new(), window_by_id: HashMap::new(), leashes: HashMap::new() }), log, next_tx: std::sync::atomic::AtomicU64::new(1) })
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
        l.window_by_id.insert(spec.window, spec.layer);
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
        // `Transaction.show/hide`: eLayerHidden of the layer's flags
        self.push(layer, |ls| {
            ls.what |= lw::FLAGS;
            ls.flags = if visible { 0 } else { LAYER_HIDDEN };
            ls.mask = LAYER_HIDDEN;
        });
    }

    fn set_layer_alpha(&self, layer: LayerId, alpha: f32) {
        self.push(layer, |ls| {
            ls.what |= lw::ALPHA;
            ls.color[3] = alpha;
        });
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
        d.write_strong_binder(tx.apply_token.as_ref());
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
