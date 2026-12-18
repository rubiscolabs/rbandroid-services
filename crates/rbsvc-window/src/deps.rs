//! The integration contract: small traits the other cores / the shell implement, and the
//! [`Deps`] bundle handed to [`crate::install`].
//!
//! Rules for implementors (all of them are called from binder looper threads, **outside** the
//! window-manager lock, in the order rbwm produced the effects):
//!
//! * they must not block on anything that needs a binder call into this service to complete;
//! * calling back into [`crate::WindowService`] from them is fine (the nested flush is deferred
//!   to the running executor, never recursive).

use std::sync::{Arc, Mutex};

use rbabi_window::input_message::InputSocket;
use rbabi_window::sf::JavaTransaction;
use rbabi_window::surface::SurfaceControl;
use rbbinder::{SpIBinder, StatusT};
use rbwm::insets::LeashId;
use rbwm::{CallerInfo, DisplayId, DisplaySpec, ImeBridge, LayerId, LayerParent, Point, Rect, TaskId, WindowId};

/// Who is calling: package, privileges and target SDK of a uid/pid, from the package and
/// permission services (the real implementation sits on rbpm/rbperm).
pub trait CallerInfoSource: Send + Sync {
    /// `CallerInfo` for a binder caller (`Session` creation, `addWindowToken`...).
    fn caller_info(&self, uid: u32, pid: i32) -> CallerInfo;

    /// Whether the caller holds the named permission (`MANAGE_DISPLAYS`, `SET_ANIMATION_SCALE`,
    /// ...). The default grants system/privileged callers only.
    fn has_permission(&self, permission: &str, uid: u32, pid: i32) -> bool {
        let _ = permission;
        let c = self.caller_info(uid, pid);
        c.is_system || c.can_manage_app_tokens
    }
}

/// What the layer creation of one window asks of SurfaceFlinger.
#[derive(Debug, Clone)]
pub struct LayerSpec {
    pub layer: LayerId,
    pub window: WindowId,
    pub name: String,
    pub parent: LayerParent,
    pub window_type: i32,
    /// uid of the window's session (`LayerMetadata::OWNER_UID`).
    pub owner_uid: i32,
}

/// What the creation of an insets leash asks for.
#[derive(Debug, Clone)]
pub struct LeashSpec {
    pub leash: LeashId,
    pub source_id: i32,
    pub display: DisplayId,
    pub window: Option<WindowId>,
    pub layer: Option<LayerId>,
}

/// The SurfaceFlinger side (the real one is the Rust SurfaceFlinger client). Every method is
/// called in effect order. The `SurfaceControl`s returned are the **wire values** handed to
/// apps in `relayout` replies and insets controls: their client binder must be the connection
/// that created the layer (docs/abi/android16/surfaceflinger-client.md section 2).
pub trait SurfaceProvider: Send + Sync {
    /// `CreateLayer`: create a hidden container layer under `spec.parent`.
    fn create_layer(&self, spec: &LayerSpec) -> Result<SurfaceControl, StatusT>;
    fn destroy_layer(&self, layer: LayerId, window: WindowId);
    /// `SetLayerGeometry`: `position` relative to the parent, `size` = buffer size, `frame` in display coordinates.
    fn set_layer_geometry(&self, layer: LayerId, position: Point, size: (i32, i32), frame: Rect) {
        let _ = (layer, position, size, frame);
    }
    fn set_layer_visible(&self, layer: LayerId, visible: bool) {
        let _ = (layer, visible);
    }
    fn set_layer_alpha(&self, layer: LayerId, alpha: f32) {
        let _ = (layer, alpha);
    }
    /// The window's layer moves under another parent (its activity was reparented to another task: picture-in-picture).
    fn reparent_layer(&self, layer: LayerId, parent: LayerParent) {
        let _ = (layer, parent);
    }
    /// Stacking order under one parent, bottom to top.
    fn set_layer_order(&self, parent: LayerParent, order: &[(WindowId, LayerId)]) {
        let _ = (parent, order);
    }
    fn set_ime_layer_anchor(&self, display: DisplayId, layer: Option<LayerId>, above_task: Option<TaskId>) {
        let _ = (display, layer, above_task);
    }
    /// The client's `finishDrawing` transaction (buffers) must be applied now, atomically with
    /// whatever the provider does for the layer (`None`: the client attached nothing parsable).
    fn apply_post_draw_transaction(&self, layer: LayerId, window: WindowId, seq_id: i32, tx: Option<JavaTransaction>) {
        let _ = (layer, window, seq_id, tx);
    }
    fn create_insets_leash(&self, spec: &LeashSpec) -> Result<SurfaceControl, StatusT>;
    fn destroy_insets_leash(&self, leash: LeashId);
}

/// How the input dispatcher identifies one registered channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputChannelKey {
    /// A normal window (`addToDisplay*`).
    Window(WindowId),
    /// An embedded `SurfaceControlViewHost` window (`grantInputChannel`), by its client token id.
    Embedded(u64),
}

/// A freshly created input channel: the server end goes to the dispatcher.
pub struct InputChannelRegistration {
    pub key: InputChannelKey,
    pub display: DisplayId,
    pub name: String,
    /// The connection token shared with the client end (`InputChannel.getToken()`).
    pub token: SpIBinder,
    pub server_end: InputSocket,
    pub owner_uid: i32,
    pub owner_pid: i32,
}

/// The embedded-window input grant (`Effect::EmbeddedInput` as is).
#[derive(Debug, Clone, PartialEq)]
pub struct EmbeddedInputEvent {
    pub client_token: u64,
    pub display: DisplayId,
    pub host_window: Option<WindowId>,
    pub window_type: i32,
    pub flags: i32,
    pub input_features: i32,
    pub revoked: bool,
}

/// The input dispatcher (`rbinput` implements it later).
pub trait InputHost: Send + Sync {
    /// A window (or embedded window) got its input channel. The dispatcher owns the server end:
    /// dropping it closes the socket and the client sees the hang-up.
    fn register_input_channel(&self, reg: InputChannelRegistration);
    /// The window/embedded window is gone: stop publishing to it.
    fn unregister_input_channel(&self, key: InputChannelKey);
    /// `Effect::SetInputFocus` (`InputMonitor.setInputFocusLw`).
    fn set_input_focus(&self, display: DisplayId, window: Option<WindowId>);
    /// A window's frame (or its place on the screen) changed: `InputMonitor.updateInputWindowsLw` runs on every layout pass in
    /// the real system server, so the touchable regions follow the windows. Default: ignored.
    fn windows_changed(&self) {}
    fn embedded_input(&self, ev: EmbeddedInputEvent) {
        let _ = ev;
    }
    /// `IWindowManager.setInTouchMode` by a privileged caller.
    fn set_in_touch_mode(&self, display: DisplayId, in_touch: bool) {
        let _ = (display, in_touch);
    }
}

/// What the window manager tells the activity-task service about activities (the part of `ActivityRecord` that lives in WM events).
pub trait ActivityHost: Send + Sync {
    /// The first window of the activity's token finished drawing (`ActivityRecord.onWindowsDrawn`): with no app transition to wait
    /// for, its enter animation is over.
    fn activity_drawn(&self, token: rbwm::TokenId) {
        let _ = token;
    }
}

/// No activity-task service attached.
pub struct NoActivityHost;
impl ActivityHost for NoActivityHost {}

pub use rbshell_api::ShellHost;

/// `rbime`'s side of the window manager seam, shared with the service. rbwm's trait takes
/// `&mut self`, hence the mutex.
pub type SharedImeBridge = Arc<Mutex<dyn ImeBridge + Send>>;

/// Everything [`crate::install`] needs.
pub struct Deps {
    pub callers: Arc<dyn CallerInfoSource>,
    pub shell: Arc<dyn ShellHost>,
    pub input: Arc<dyn InputHost>,
    pub surfaces: Arc<dyn SurfaceProvider>,
    /// The activity-task service's side of WM events (default: nobody).
    pub activities: Arc<dyn ActivityHost>,
    /// `rbime` (None: IME calls are dropped).
    pub ime: Option<SharedImeBridge>,
    /// The default display (`WindowManager::new`).
    pub default_display: DisplaySpec,
    /// Hide toasts by themselves after `ScheduleToastTimeout` (a short-lived thread per toast);
    /// turn off when the shell owns the clock and calls [`crate::WindowService::toast_timeout`].
    pub auto_toast_timeout: bool,
}

impl Deps {
    pub fn new(
        callers: Arc<dyn CallerInfoSource>,
        shell: Arc<dyn ShellHost>,
        input: Arc<dyn InputHost>,
        surfaces: Arc<dyn SurfaceProvider>,
        default_display: DisplaySpec,
    ) -> Deps {
        Deps { callers, shell, input, surfaces, activities: Arc::new(NoActivityHost), ime: None, default_display, auto_toast_timeout: true }
    }
}
