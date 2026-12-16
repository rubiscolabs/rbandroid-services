//! Recording fakes of the integration traits ([`crate::deps`]), for this crate's tests and for
//! the shell/input/surface workers' own tests of code that talks to [`crate::WindowService`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use rbabi_window::sf::JavaTransaction;
use rbabi_window::surface::{NativeSurfaceControl, SurfaceControl};
use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder, StatusT};
use rbwm::insets::LeashId;
use rbwm::{CallerInfo, DisplayId, Effect, ImeBridge, LayerId, LayerParent, Point, Rect, TaskId, WindowId};

use crate::core::lock;
use crate::deps::*;

fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> StatusT {
    0
}

/// A throw-away local binder (a layer handle, a token...).
pub fn dummy_binder(descriptor: &str) -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: descriptor.to_string(), f: noop as fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT })
}

// ---- callers -------------------------------------------------------------------------------

/// uid 0/1000 are system; the others are plain apps unless granted.
#[derive(Default)]
pub struct StaticCallers {
    packages: Mutex<HashMap<u32, String>>,
    privileged: Mutex<HashSet<u32>>,
    denied: Mutex<HashSet<String>>,
}

impl StaticCallers {
    pub fn new() -> Arc<StaticCallers> {
        Arc::new(StaticCallers::default())
    }
    pub fn package(&self, uid: u32, pkg: &str) {
        lock(&self.packages).insert(uid, pkg.to_string());
    }
    /// The uid holds every signature permission (an IME, SystemUI...).
    pub fn privilege(&self, uid: u32) {
        lock(&self.privileged).insert(uid);
    }
    /// A permission nobody holds, not even system.
    pub fn deny_permission(&self, perm: &str) {
        lock(&self.denied).insert(perm.to_string());
    }
}

impl CallerInfoSource for StaticCallers {
    fn caller_info(&self, uid: u32, pid: i32) -> CallerInfo {
        let pkg = lock(&self.packages).get(&uid).cloned().unwrap_or_else(|| if uid == 1000 { "android".into() } else { format!("com.example.u{uid}") });
        if uid == 0 || uid == 1000 || lock(&self.privileged).contains(&uid) {
            CallerInfo::privileged(uid as i32, pid, &pkg)
        } else {
            CallerInfo::app(uid as i32, pid, &pkg)
        }
    }
    fn has_permission(&self, permission: &str, uid: u32, pid: i32) -> bool {
        if lock(&self.denied).contains(permission) {
            return false;
        }
        let c = self.caller_info(uid, pid);
        c.is_system || c.can_manage_app_tokens
    }
}

// ---- surfaces ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum SurfaceCall {
    Create { layer: LayerId, window: WindowId, name: String, parent: LayerParent, window_type: i32, owner_uid: i32 },
    Destroy { layer: LayerId, window: WindowId },
    Geometry { layer: LayerId, position: Point, size: (i32, i32), frame: Rect },
    Visible { layer: LayerId, visible: bool },
    Alpha { layer: LayerId, alpha: f32 },
    Order { parent: LayerParent, order: Vec<(WindowId, LayerId)> },
    ImeAnchor { display: DisplayId, layer: Option<LayerId>, above_task: Option<TaskId> },
    PostDraw { layer: LayerId, window: WindowId, seq_id: i32, had_transaction: bool },
    Leash { leash: LeashId, source_id: i32, window: Option<WindowId> },
    DestroyLeash { leash: LeashId },
}

/// A SurfaceFlinger stand-in: creates `SurfaceControl`s with dummy handle binders (all from one
/// "connection" binder) and records every call.
pub struct FakeSurfaceProvider {
    calls: Mutex<Vec<SurfaceCall>>,
    next: AtomicI32,
    client: SpIBinder,
    handles: Mutex<HashMap<LayerId, SpIBinder>>,
    pub fail_create: Mutex<bool>,
}

impl FakeSurfaceProvider {
    pub fn new() -> Arc<FakeSurfaceProvider> {
        Arc::new(FakeSurfaceProvider {
            calls: Mutex::new(Vec::new()),
            next: AtomicI32::new(100),
            client: dummy_binder("android.gui.ISurfaceComposerClient"),
            handles: Mutex::new(HashMap::new()),
            fail_create: Mutex::new(false),
        })
    }
    pub fn calls(&self) -> Vec<SurfaceCall> {
        lock(&self.calls).clone()
    }
    pub fn take_calls(&self) -> Vec<SurfaceCall> {
        std::mem::take(&mut *lock(&self.calls))
    }
    pub fn client_binder(&self) -> SpIBinder {
        self.client.clone()
    }
    /// The handle binder of a live layer.
    pub fn handle_of(&self, layer: LayerId) -> Option<SpIBinder> {
        lock(&self.handles).get(&layer).cloned()
    }
    fn record(&self, c: SurfaceCall) {
        lock(&self.calls).push(c);
    }
    fn make(&self, name: &str) -> (SurfaceControl, SpIBinder) {
        let handle = dummy_binder("android.gui.LayerHandle");
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let sc = SurfaceControl {
            width: 0,
            height: 0,
            native: Some(NativeSurfaceControl { client: Some(self.client.clone()), handle: Some(handle.clone()), layer_id: id, name: name.to_string(), transform_hint: 0, width: 0, height: 0, format: 0 }),
        };
        (sc, handle)
    }
}

impl SurfaceProvider for FakeSurfaceProvider {
    fn create_layer(&self, spec: &LayerSpec) -> Result<SurfaceControl, StatusT> {
        if *lock(&self.fail_create) {
            return Err(rbbinder::status::NO_INIT);
        }
        self.record(SurfaceCall::Create { layer: spec.layer, window: spec.window, name: spec.name.clone(), parent: spec.parent, window_type: spec.window_type, owner_uid: spec.owner_uid });
        let (sc, h) = self.make(&spec.name);
        lock(&self.handles).insert(spec.layer, h);
        Ok(sc)
    }
    fn destroy_layer(&self, layer: LayerId, window: WindowId) {
        lock(&self.handles).remove(&layer);
        self.record(SurfaceCall::Destroy { layer, window });
    }
    fn set_layer_geometry(&self, layer: LayerId, position: Point, size: (i32, i32), frame: Rect) {
        self.record(SurfaceCall::Geometry { layer, position, size, frame });
    }
    fn set_layer_visible(&self, layer: LayerId, visible: bool) {
        self.record(SurfaceCall::Visible { layer, visible });
    }
    fn set_layer_alpha(&self, layer: LayerId, alpha: f32) {
        self.record(SurfaceCall::Alpha { layer, alpha });
    }
    fn set_layer_order(&self, parent: LayerParent, order: &[(WindowId, LayerId)]) {
        self.record(SurfaceCall::Order { parent, order: order.to_vec() });
    }
    fn set_ime_layer_anchor(&self, display: DisplayId, layer: Option<LayerId>, above_task: Option<TaskId>) {
        self.record(SurfaceCall::ImeAnchor { display, layer, above_task });
    }
    fn apply_post_draw_transaction(&self, layer: LayerId, window: WindowId, seq_id: i32, tx: Option<JavaTransaction>) {
        self.record(SurfaceCall::PostDraw { layer, window, seq_id, had_transaction: tx.is_some() });
    }
    fn create_insets_leash(&self, spec: &LeashSpec) -> Result<SurfaceControl, StatusT> {
        self.record(SurfaceCall::Leash { leash: spec.leash, source_id: spec.source_id, window: spec.window });
        Ok(self.make(&format!("leash-{}", spec.source_id)).0)
    }
    fn destroy_insets_leash(&self, leash: LeashId) {
        self.record(SurfaceCall::DestroyLeash { leash });
    }
}

// ---- shell ---------------------------------------------------------------------------------

/// Records every shell effect and implements a trivial rotation lock.
#[derive(Default)]
pub struct RecordingShell {
    effects: Mutex<Vec<Effect>>,
    frozen: Mutex<HashMap<DisplayId, i32>>,
}

impl RecordingShell {
    pub fn new() -> Arc<RecordingShell> {
        Arc::new(RecordingShell::default())
    }
    pub fn effects(&self) -> Vec<Effect> {
        lock(&self.effects).clone()
    }
    pub fn take(&self) -> Vec<Effect> {
        std::mem::take(&mut *lock(&self.effects))
    }
}

impl ShellHost for RecordingShell {
    fn on_effect(&self, effect: &Effect) {
        lock(&self.effects).push(effect.clone());
    }
    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        lock(&self.frozen).insert(display, rotation);
    }
    fn thaw_rotation(&self, display: DisplayId) {
        lock(&self.frozen).remove(&display);
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        lock(&self.frozen).contains_key(&display)
    }
}

// ---- input ---------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum InputCall {
    Registered(InputChannelKey),
    Unregistered(InputChannelKey),
    Focus(DisplayId, Option<WindowId>),
    Embedded(EmbeddedInputEvent),
    TouchMode(DisplayId, bool),
}

/// Keeps the server ends of the registered channels so a test can publish to them.
#[derive(Default)]
pub struct RecordingInput {
    calls: Mutex<Vec<InputCall>>,
    channels: Mutex<HashMap<InputChannelKey, InputChannelRegistration>>,
}

impl RecordingInput {
    pub fn new() -> Arc<RecordingInput> {
        Arc::new(RecordingInput::default())
    }
    pub fn calls(&self) -> Vec<InputCall> {
        lock(&self.calls).clone()
    }
    pub fn registered(&self, key: InputChannelKey) -> bool {
        lock(&self.channels).contains_key(&key)
    }
    pub fn registered_count(&self) -> usize {
        lock(&self.channels).len()
    }
    /// Runs `f` on the registration (server end, token, name...) of a live channel.
    pub fn with_channel<R>(&self, key: InputChannelKey, f: impl FnOnce(&InputChannelRegistration) -> R) -> Option<R> {
        lock(&self.channels).get(&key).map(f)
    }
}

impl InputHost for RecordingInput {
    fn register_input_channel(&self, reg: InputChannelRegistration) {
        lock(&self.calls).push(InputCall::Registered(reg.key));
        lock(&self.channels).insert(reg.key, reg);
    }
    fn unregister_input_channel(&self, key: InputChannelKey) {
        lock(&self.calls).push(InputCall::Unregistered(key));
        lock(&self.channels).remove(&key);
    }
    fn set_input_focus(&self, display: DisplayId, window: Option<WindowId>) {
        lock(&self.calls).push(InputCall::Focus(display, window));
    }
    fn embedded_input(&self, ev: EmbeddedInputEvent) {
        lock(&self.calls).push(InputCall::Embedded(ev));
    }
    fn set_in_touch_mode(&self, display: DisplayId, in_touch: bool) {
        lock(&self.calls).push(InputCall::TouchMode(display, in_touch));
    }
}

// ---- ime -----------------------------------------------------------------------------------

/// Records what the window manager tells the IME service.
#[derive(Default)]
pub struct FakeIme {
    pub calls: Vec<rbwm::ImeCall>,
}

impl ImeBridge for FakeIme {
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool {
        self.calls.push(rbwm::ImeCall::RequestedChanged { window, visible, tracker });
        true
    }
    fn window_focus_lost(&mut self, window: WindowId) {
        self.calls.push(rbwm::ImeCall::WindowFocusLost(window));
    }
    fn window_removed(&mut self, window: WindowId) {
        self.calls.push(rbwm::ImeCall::WindowRemoved(window));
    }
}
