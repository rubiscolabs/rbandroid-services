//! Display model and the core of `DisplayManagerService` (what `DisplayManagerGlobal` /
//! `IDisplayManager` need): logical displays, `DisplayInfo` snapshots, events with the flag
//! masks `DisplayManagerGlobal` expects, virtual displays (model only), brightness stubs.
//!
//! Rotation: the Rubisco shell rotates the picture, so the SurfaceFlinger display never
//! rotates. The *logical* display apps see does follow the shell (`set_rotation`): like
//! `DisplayContent.updateDisplayAndOrientation`, `logicalWidth/Height`, `appWidth/Height`,
//! cutout and rounded corners are the natural ones rotated, and `rotation` is reported.

use std::collections::BTreeMap;

use crate::consts::devent::*;
use crate::consts::*;
use crate::error::WmError;
use crate::geom::Point;
use crate::ids::{CallbackId, DisplayId};
use crate::insets::{DisplayCutout, RoundedCorners, ShapeInfo};

/// `Display.Mode`.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMode {
    pub mode_id: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_rate: f32,
    pub alternative_refresh_rates: Vec<f32>,
    pub supported_hdr_types: Vec<i32>,
    pub flags: i32,
}

/// `Display.HdrCapabilities`.
#[derive(Clone, Debug, PartialEq)]
pub struct HdrCapabilities {
    pub supported_hdr_types: Vec<i32>,
    pub max_luminance: f32,
    pub max_average_luminance: f32,
    pub min_luminance: f32,
}

/// `android.view.DisplayInfo` (same field names, Rust types). `thermalRefreshRateThrottling`, `frameRateCategoryRate`, `layoutLimitedRefreshRate` are not
/// modelled: the adapter writes their "absent" parcel form.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub layer_stack: i32,
    pub flags: i32,
    pub type_: i32,
    pub display_id: i32,
    pub display_group_id: i32,
    /// Physical display address (port id); `None` for virtual displays.
    pub address: Option<u64>,
    pub name: String,
    pub unique_id: String,
    pub app_width: i32,
    pub app_height: i32,
    pub smallest_nominal_app_width: i32,
    pub smallest_nominal_app_height: i32,
    pub largest_nominal_app_width: i32,
    pub largest_nominal_app_height: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    /// `None` is a null cutout in the parcel.
    pub display_cutout: Option<DisplayCutout>,
    pub rotation: i32,
    pub mode_id: i32,
    pub render_frame_rate: f32,
    pub has_arr_support: bool,
    pub supported_refresh_rates: Vec<f32>,
    pub default_mode_id: i32,
    pub user_preferred_mode_id: i32,
    pub supported_modes: Vec<DisplayMode>,
    pub apps_supported_modes: Vec<DisplayMode>,
    pub color_mode: i32,
    pub supported_color_modes: Vec<i32>,
    pub hdr_capabilities: Option<HdrCapabilities>,
    pub is_force_sdr: bool,
    pub minimal_post_processing_supported: bool,
    pub logical_density_dpi: i32,
    pub physical_xdpi: f32,
    pub physical_ydpi: f32,
    pub app_vsync_offset_nanos: i64,
    pub presentation_deadline_nanos: i64,
    pub state: i32,
    pub committed_state: i32,
    pub owner_uid: i32,
    pub owner_package_name: Option<String>,
    pub remove_mode: i32,
    pub refresh_rate_override: f32,
    pub brightness_minimum: f32,
    pub brightness_maximum: f32,
    pub brightness_default: f32,
    pub brightness_dim: f32,
    pub rounded_corners: RoundedCorners,
    /// `DisplayInfo.displayShape` (`DisplayContent.calculateDisplayShapeForRotation`): the natural-orientation shape,
    /// `rotation` set to the display's.
    pub display_shape: ShapeInfo,
    pub user_disabled_hdr_types: Vec<i32>,
    pub install_orientation: i32,
    pub hdr_sdr_ratio: f32,
    pub thermal_brightness_throttling_data_id: Option<String>,
    pub can_host_tasks: bool,
}

impl DisplayInfo {
    /// `DisplayInfo.hasAccess(uid)` -> `Display.hasAccess`.
    pub fn has_access(&self, uid: i32) -> bool {
        (self.flags & disp::FLAG_PRIVATE) == 0 || uid == self.owner_uid || uid == 1000 || uid == 0
    }

    /// Fields compared by `LogicalDisplayMapper` for `EVENT_DISPLAY_BASIC_CHANGED`
    /// (`DisplayInfo.equals(other, compareOnlyBasicChanges)`): everything except refresh-rate
    /// and power-state related fields.
    pub fn basic_equals(&self, o: &DisplayInfo) -> bool {
        let mut a = self.clone();
        let mut b = o.clone();
        for x in [&mut a, &mut b] {
            x.render_frame_rate = 0.0;
            x.refresh_rate_override = 0.0;
            x.supported_refresh_rates.clear();
            x.app_vsync_offset_nanos = 0;
            x.presentation_deadline_nanos = 0;
            x.state = 0;
            x.committed_state = 0;
            x.hdr_sdr_ratio = 0.0; // NaN != NaN
            for m in x.supported_modes.iter_mut().chain(x.apps_supported_modes.iter_mut()) {
                m.refresh_rate = 0.0;
            }
        }
        a == b
    }

    fn refresh_rate_changed(&self, o: &DisplayInfo) -> bool {
        self.render_frame_rate != o.render_frame_rate
            || self.refresh_rate_override != o.refresh_rate_override
            || self.app_vsync_offset_nanos != o.app_vsync_offset_nanos
            || self.presentation_deadline_nanos != o.presentation_deadline_nanos
            || self.supported_refresh_rates != o.supported_refresh_rates
    }
}

/// Static description of one display (what a `DisplayDevice` reports).
#[derive(Clone, Debug, PartialEq)]
pub struct DisplaySpec {
    pub name: String,
    pub unique_id: String,
    pub type_: i32,
    pub flags: i32,
    /// Natural (rotation 0) size in pixels.
    pub width: i32,
    pub height: i32,
    pub density_dpi: i32,
    pub xdpi: f32,
    pub ydpi: f32,
    pub refresh_rate: f32,
    pub cutout: DisplayCutout,
    /// Corner radii TL, TR, BR, BL for the natural orientation.
    pub corner_radii: [i32; 4],
    /// `config_mainDisplayShape` (an SVG path in natural display pixels); `None` = the default rectangle
    /// (`DisplayShape.createDefaultDisplayShape`).
    pub shape_spec: Option<String>,
    pub owner_uid: i32,
    pub owner_package: Option<String>,
    pub layer_stack: i32,
}

impl DisplaySpec {
    /// A plausible built-in phone panel.
    pub fn builtin(width: i32, height: i32, density_dpi: i32) -> DisplaySpec {
        DisplaySpec {
            name: "Built-in Screen".into(),
            unique_id: "local:4630946213340553089".into(),
            type_: disp::TYPE_INTERNAL,
            flags: disp::FLAG_SUPPORTS_PROTECTED_BUFFERS | disp::FLAG_SECURE | disp::FLAG_TRUSTED,
            width,
            height,
            density_dpi,
            xdpi: density_dpi as f32,
            ydpi: density_dpi as f32,
            refresh_rate: 60.0,
            cutout: DisplayCutout::NO_CUTOUT,
            corner_radii: [0; 4],
            shape_spec: None,
            owner_uid: 0,
            owner_package: None,
            layer_stack: 0,
        }
    }
}

/// `VirtualDisplayConfig` fields we keep.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualDisplayConfig {
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub density_dpi: i32,
    pub flags: i32,
    pub owner_uid: i32,
    pub owner_package: String,
}

/// `Display`/`DisplayManager.VIRTUAL_DISPLAY_FLAG_*` subset.
pub mod vflag {
    pub const PUBLIC: i32 = 1 << 0;
    pub const PRESENTATION: i32 = 1 << 1;
    pub const SECURE: i32 = 1 << 2;
    pub const OWN_CONTENT_ONLY: i32 = 1 << 3;
    pub const OWN_DISPLAY_GROUP: i32 = 1 << 8;
    pub const TRUSTED: i32 = 1 << 10;
}

/// `BrightnessInfo` (stub values; the Rubisco shell owns the backlight).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrightnessInfo {
    pub brightness: f32,
    pub adjusted_brightness: f32,
    pub brightness_minimum: f32,
    pub brightness_maximum: f32,
    pub hbm_mode: i32,
    pub hbm_transition_point: f32,
    pub brightness_max_reason: i32,
}

/// `WifiDisplayStatus` stub: feature unavailable, not scanning, nothing connected.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct WifiDisplayStatus {
    /// `FEATURE_STATE_UNAVAILABLE` = 0.
    pub feature_state: i32,
    /// `SCAN_STATE_NOT_SCANNING` = 0.
    pub scan_state: i32,
    /// `DISPLAY_STATE_NOT_CONNECTED` = 0.
    pub active_display_state: i32,
}

/// One delivery of `IDisplayManagerCallback.onDisplayEvent(displayId, event)`.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayEventDelivery {
    pub callback: CallbackId,
    pub display_id: DisplayId,
    /// `DisplayManagerGlobal.EVENT_DISPLAY_*`.
    pub event: i32,
}

#[derive(Clone, Debug)]
struct CallbackRecord {
    uid: i32,
    mask: i64,
    pid: i32,
}

/// One logical display.
#[derive(Clone, Debug)]
pub struct LogicalDisplay {
    pub id: DisplayId,
    pub spec: DisplaySpec,
    pub rotation: i32,
    pub enabled: bool,
    pub state: i32,
    pub brightness: f32,
    pub info: DisplayInfo,
}

fn build_info(id: DisplayId, spec: &DisplaySpec, rotation: i32, state: i32) -> DisplayInfo {
    let rotated = rotation == ROTATION_90 || rotation == ROTATION_270;
    let (dw, dh) = if rotated { (spec.height, spec.width) } else { (spec.width, spec.height) };
    let cutout = spec.cutout.rotated(spec.width, spec.height, rotation);
    let corners = RoundedCorners::from_radii(spec.width, spec.height, spec.corner_radii).rotate(rotation, spec.width, spec.height);
    let (nat_w, nat_h) = (spec.width, spec.height);
    // DisplayContent.computeSizeRanges: ROTATION_0 and ROTATION_90 sizes of the natural display.
    let smallest_w = nat_w.min(nat_h);
    let largest_w = nat_w.max(nat_h);
    let mode = DisplayMode { mode_id: 1, width: spec.width, height: spec.height, refresh_rate: spec.refresh_rate, alternative_refresh_rates: vec![], supported_hdr_types: vec![], flags: 0 };
    DisplayInfo {
        layer_stack: spec.layer_stack,
        flags: spec.flags,
        type_: spec.type_,
        display_id: id,
        display_group_id: 0,
        address: if spec.type_ == disp::TYPE_INTERNAL { Some(0) } else { None },
        name: spec.name.clone(),
        unique_id: spec.unique_id.clone(),
        app_width: dw,
        app_height: dh,
        smallest_nominal_app_width: smallest_w,
        smallest_nominal_app_height: smallest_w,
        largest_nominal_app_width: largest_w,
        largest_nominal_app_height: largest_w,
        logical_width: dw,
        logical_height: dh,
        display_cutout: if cutout.is_empty() { None } else { Some(cutout) },
        rotation,
        mode_id: 1,
        render_frame_rate: spec.refresh_rate,
        has_arr_support: false,
        supported_refresh_rates: vec![spec.refresh_rate],
        default_mode_id: 1,
        user_preferred_mode_id: disp::INVALID_MODE_ID,
        supported_modes: vec![mode.clone()],
        apps_supported_modes: vec![mode],
        color_mode: 0,
        supported_color_modes: vec![0],
        hdr_capabilities: None,
        is_force_sdr: false,
        minimal_post_processing_supported: false,
        logical_density_dpi: spec.density_dpi,
        physical_xdpi: spec.xdpi,
        physical_ydpi: spec.ydpi,
        app_vsync_offset_nanos: 1_000_000,
        presentation_deadline_nanos: ((1_000_000_000.0 / spec.refresh_rate) as i64) - 1_000_000,
        state,
        committed_state: state,
        owner_uid: spec.owner_uid,
        owner_package_name: spec.owner_package.clone(),
        remove_mode: disp::REMOVE_MODE_MOVE_CONTENT_TO_PRIMARY,
        refresh_rate_override: 0.0,
        brightness_minimum: 0.0,
        brightness_maximum: 1.0,
        brightness_default: 0.5,
        brightness_dim: 0.05,
        rounded_corners: corners,
        display_shape: ShapeInfo::for_display(spec.shape_spec.as_deref(), spec.width, spec.height, rotation),
        user_disabled_hdr_types: vec![],
        install_orientation: ROTATION_0,
        hdr_sdr_ratio: f32::NAN,
        thermal_brightness_throttling_data_id: None,
        can_host_tasks: spec.type_ == disp::TYPE_INTERNAL || (spec.flags & disp::FLAG_TRUSTED) != 0,
    }
}

/// The display manager core.
#[derive(Debug)]
pub struct DisplayManager {
    displays: BTreeMap<DisplayId, LogicalDisplay>,
    next_virtual_id: DisplayId,
    callbacks: BTreeMap<CallbackId, CallbackRecord>,
    pending: Vec<DisplayEventDelivery>,
}

impl DisplayManager {
    /// Creates the manager with the default display (id 0) already present. No event is sent
    /// for it (nobody can have registered yet).
    pub fn new(default: DisplaySpec) -> DisplayManager {
        let mut displays = BTreeMap::new();
        let info = build_info(disp::DEFAULT_DISPLAY, &default, ROTATION_0, disp::STATE_ON);
        displays.insert(
            disp::DEFAULT_DISPLAY,
            LogicalDisplay { id: disp::DEFAULT_DISPLAY, spec: default, rotation: ROTATION_0, enabled: true, state: disp::STATE_ON, brightness: 0.5, info },
        );
        DisplayManager { displays, next_virtual_id: 1, callbacks: BTreeMap::new(), pending: vec![] }
    }

    // ----- IDisplayManager queries -----

    /// `getDisplayIds(includeDisabled)`: sorted, enabled displays only unless asked.
    pub fn get_display_ids(&self, caller_uid: i32, include_disabled: bool) -> Vec<DisplayId> {
        self.displays.values().filter(|d| (include_disabled || d.enabled) && d.info.has_access(caller_uid)).map(|d| d.id).collect()
    }

    /// `getDisplayInfo(displayId)`: `None` when unknown, disabled, or not accessible to `uid`.
    pub fn get_display_info(&self, caller_uid: i32, id: DisplayId) -> Option<DisplayInfo> {
        let d = self.displays.get(&id)?;
        if !d.enabled {
            return None;
        }
        d.info.has_access(caller_uid).then(|| d.info.clone())
    }

    /// Internal snapshot used by the window manager (no access check).
    pub fn display_info(&self, id: DisplayId) -> Option<&DisplayInfo> {
        self.displays.get(&id).filter(|d| d.enabled).map(|d| &d.info)
    }

    pub fn display(&self, id: DisplayId) -> Option<&LogicalDisplay> {
        self.displays.get(&id)
    }

    /// `isUidPresentOnDisplay`: only the owner of a private display (and system) is present.
    pub fn is_uid_present_on_display(&self, uid: i32, id: DisplayId) -> bool {
        self.displays.get(&id).is_some_and(|d| d.info.has_access(uid))
    }

    /// `getStableDisplaySize`: natural size of the default display.
    pub fn get_stable_display_size(&self) -> Point {
        let d = &self.displays[&disp::DEFAULT_DISPLAY].spec;
        Point { x: d.width, y: d.height }
    }

    /// `getWifiDisplayStatus` stub.
    pub fn get_wifi_display_status(&self) -> WifiDisplayStatus {
        WifiDisplayStatus::default()
    }

    // ----- brightness stubs -----

    pub fn get_brightness(&self, id: DisplayId) -> f32 {
        self.displays.get(&id).map(|d| d.brightness).unwrap_or(f32::NAN)
    }

    /// `setBrightness`: stores the value (clamped to [0,1]); the shell owns the backlight and
    /// the adapter may forward it. Emits `EVENT_DISPLAY_BRIGHTNESS_CHANGED` on change.
    pub fn set_brightness(&mut self, id: DisplayId, b: f32) -> Result<(), WmError> {
        let b = b.clamp(0.0, 1.0);
        let changed = {
            let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
            let c = d.brightness != b;
            d.brightness = b;
            c
        };
        if changed {
            self.dispatch(id, EVENT_DISPLAY_BRIGHTNESS_CHANGED);
        }
        Ok(())
    }

    pub fn get_brightness_info(&self, id: DisplayId) -> Option<BrightnessInfo> {
        self.displays.get(&id).map(|d| BrightnessInfo {
            brightness: d.brightness,
            adjusted_brightness: d.brightness,
            brightness_minimum: 0.0,
            brightness_maximum: 1.0,
            hbm_mode: 0,
            hbm_transition_point: f32::INFINITY,
            brightness_max_reason: 0,
        })
    }

    // ----- callbacks -----

    /// `registerCallback` (legacy mask).
    pub fn register_callback(&mut self, cb: CallbackId, pid: i32, uid: i32) {
        self.register_callback_with_event_mask(cb, pid, uid, LEGACY_REGISTER_MASK, false);
    }

    /// `registerCallbackWithEventMask`. Connection events need `MANAGE_DISPLAYS`
    /// (`has_manage_displays`), else `SecurityException`. Re-registering the same pid just
    /// updates the mask (the real service keys records by pid).
    pub fn register_callback_with_event_mask(&mut self, cb: CallbackId, pid: i32, uid: i32, mask: i64, has_manage_displays: bool) {
        self.try_register(cb, pid, uid, mask, has_manage_displays).expect("permission");
    }

    pub fn try_register(&mut self, cb: CallbackId, pid: i32, uid: i32, mask: i64, has_manage_displays: bool) -> Result<(), WmError> {
        if mask & FLAG_DISPLAY_CONNECTION_CHANGED != 0 && !has_manage_displays {
            return Err(WmError::Security("Permission required to get signals about connection events.".into()));
        }
        if let Some((_, rec)) = self.callbacks.iter_mut().find(|(_, r)| r.pid == pid) {
            rec.mask = mask;
            return Ok(());
        }
        self.callbacks.insert(cb, CallbackRecord { uid, mask, pid });
        Ok(())
    }

    /// Callback binder died / process gone.
    pub fn unregister_callback(&mut self, cb: CallbackId) {
        self.callbacks.remove(&cb);
    }

    pub fn callback_count(&self) -> usize {
        self.callbacks.len()
    }

    /// `CallbackRecord.shouldSendDisplayEvent`.
    fn wants(mask: i64, event: i32) -> bool {
        let need = match event {
            EVENT_DISPLAY_ADDED => FLAG_DISPLAY_ADDED,
            EVENT_DISPLAY_BASIC_CHANGED => FLAG_DISPLAY_BASIC_CHANGED,
            EVENT_DISPLAY_BRIGHTNESS_CHANGED => FLAG_DISPLAY_BRIGHTNESS_CHANGED,
            EVENT_DISPLAY_REMOVED => FLAG_DISPLAY_REMOVED,
            EVENT_DISPLAY_HDR_SDR_RATIO_CHANGED => FLAG_DISPLAY_HDR_SDR_RATIO_CHANGED,
            EVENT_DISPLAY_CONNECTED | EVENT_DISPLAY_DISCONNECTED => FLAG_DISPLAY_CONNECTION_CHANGED,
            EVENT_DISPLAY_REFRESH_RATE_CHANGED => FLAG_DISPLAY_REFRESH_RATE,
            EVENT_DISPLAY_STATE_CHANGED => FLAG_DISPLAY_STATE,
            EVENT_DISPLAY_COMMITTED_STATE_CHANGED => FLAG_DISPLAY_COMMITTED_STATE_CHANGED,
            _ => return true,
        };
        mask & need != 0
    }

    fn dispatch(&mut self, id: DisplayId, event: i32) {
        // A client may not see events for a display it cannot access.
        let info = self.displays.get(&id).map(|d| d.info.clone());
        for (cb, rec) in &self.callbacks {
            if !Self::wants(rec.mask, event) {
                continue;
            }
            if event != EVENT_DISPLAY_REMOVED {
                if let Some(i) = &info {
                    if !i.has_access(rec.uid) {
                        continue;
                    }
                }
            }
            self.pending.push(DisplayEventDelivery { callback: *cb, display_id: id, event });
        }
    }

    /// Takes the deliveries queued since the last call, in order.
    pub fn drain_events(&mut self) -> Vec<DisplayEventDelivery> {
        std::mem::take(&mut self.pending)
    }

    // ----- mutation (called by the host/shell side and the window manager) -----

    fn refresh(&mut self, id: DisplayId) {
        let (old, new) = {
            let d = self.displays.get_mut(&id).unwrap();
            let new = build_info(id, &d.spec, d.rotation, d.state);
            let old = std::mem::replace(&mut d.info, new.clone());
            (old, new)
        };
        if !old.basic_equals(&new) {
            self.dispatch(id, EVENT_DISPLAY_BASIC_CHANGED);
        }
        if old.refresh_rate_changed(&new) {
            self.dispatch(id, EVENT_DISPLAY_REFRESH_RATE_CHANGED);
        }
        if old.state != new.state {
            self.dispatch(id, EVENT_DISPLAY_STATE_CHANGED);
        }
        if old.committed_state != new.committed_state {
            self.dispatch(id, EVENT_DISPLAY_COMMITTED_STATE_CHANGED);
        }
    }

    /// The shell rotated the picture; apps see the new `Display.getRotation()`.
    /// Returns true when the rotation changed.
    pub fn set_rotation(&mut self, id: DisplayId, rotation: i32) -> Result<bool, WmError> {
        let rotation = rotation.rem_euclid(4);
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        if d.rotation == rotation {
            return Ok(false);
        }
        d.rotation = rotation;
        self.refresh(id);
        Ok(true)
    }

    pub fn rotation(&self, id: DisplayId) -> i32 {
        self.displays.get(&id).map(|d| d.rotation).unwrap_or(ROTATION_0)
    }

    /// Change the natural size / density / refresh rate of a display.
    pub fn set_natural_size(&mut self, id: DisplayId, w: i32, h: i32, density_dpi: i32) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        d.spec.width = w;
        d.spec.height = h;
        d.spec.density_dpi = density_dpi;
        self.refresh(id);
        Ok(())
    }

    pub fn set_refresh_rate(&mut self, id: DisplayId, hz: f32) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        d.spec.refresh_rate = hz;
        self.refresh(id);
        Ok(())
    }

    pub fn set_cutout(&mut self, id: DisplayId, cutout: DisplayCutout) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        d.spec.cutout = cutout;
        self.refresh(id);
        Ok(())
    }

    /// Cutout, corner radii and shape of the panel (natural orientation) in ONE refresh (what a
    /// `ShellInsetsSpec` resolves to for the display's size).
    pub fn set_panel_geometry(&mut self, id: DisplayId, cutout: DisplayCutout, radii: [i32; 4], shape: Option<String>) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        if d.spec.cutout == cutout && d.spec.corner_radii == radii && d.spec.shape_spec == shape {
            return Ok(());
        }
        d.spec.cutout = cutout;
        d.spec.corner_radii = radii;
        d.spec.shape_spec = shape;
        self.refresh(id);
        Ok(())
    }

    pub fn set_corner_radii(&mut self, id: DisplayId, radii: [i32; 4]) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        d.spec.corner_radii = radii;
        self.refresh(id);
        Ok(())
    }

    /// Display power state (`Display.STATE_*`), e.g. screen off.
    pub fn set_state(&mut self, id: DisplayId, state: i32) -> Result<(), WmError> {
        let d = self.displays.get_mut(&id).ok_or_else(|| WmError::IllegalArgument(format!("unknown display {id}")))?;
        d.state = state;
        self.refresh(id);
        Ok(())
    }

    /// Adds a display (used for virtual displays). Sends `EVENT_DISPLAY_ADDED`.
    pub fn add_display(&mut self, spec: DisplaySpec) -> DisplayId {
        let id = self.next_virtual_id;
        self.next_virtual_id += 1;
        let info = build_info(id, &spec, ROTATION_0, disp::STATE_ON);
        self.displays.insert(id, LogicalDisplay { id, spec, rotation: ROTATION_0, enabled: true, state: disp::STATE_ON, brightness: 0.5, info });
        self.dispatch(id, EVENT_DISPLAY_ADDED);
        id
    }

    /// `createVirtualDisplay`: model only (nothing renders into it yet). Returns the display id.
    pub fn create_virtual_display(&mut self, c: &VirtualDisplayConfig) -> Result<DisplayId, WmError> {
        if c.width <= 0 || c.height <= 0 || c.density_dpi <= 0 {
            return Err(WmError::IllegalArgument("width, height, and densityDpi must be greater than 0".into()));
        }
        let mut flags = 0;
        if c.flags & vflag::PUBLIC == 0 {
            flags |= disp::FLAG_PRIVATE;
        }
        if c.flags & vflag::PRESENTATION != 0 {
            flags |= disp::FLAG_PRESENTATION;
        }
        if c.flags & vflag::SECURE != 0 {
            flags |= disp::FLAG_SECURE | disp::FLAG_SUPPORTS_PROTECTED_BUFFERS;
        }
        if c.flags & vflag::OWN_DISPLAY_GROUP != 0 {
            flags |= disp::FLAG_OWN_DISPLAY_GROUP;
        }
        if c.flags & vflag::TRUSTED != 0 {
            flags |= disp::FLAG_TRUSTED;
        }
        let spec = DisplaySpec {
            name: c.name.clone(),
            unique_id: format!("virtual:{}:{}", c.owner_package, c.name),
            type_: disp::TYPE_VIRTUAL,
            flags,
            width: c.width,
            height: c.height,
            density_dpi: c.density_dpi,
            xdpi: c.density_dpi as f32,
            ydpi: c.density_dpi as f32,
            refresh_rate: 60.0,
            cutout: DisplayCutout::NO_CUTOUT,
            corner_radii: [0; 4],
            shape_spec: None,
            owner_uid: c.owner_uid,
            owner_package: Some(c.owner_package.clone()),
            layer_stack: 0,
        };
        let id = self.add_display(spec);
        if let Some(d) = self.displays.get_mut(&id) {
            d.spec.layer_stack = id;
            d.info.layer_stack = id;
        }
        Ok(id)
    }

    pub fn resize_virtual_display(&mut self, id: DisplayId, w: i32, h: i32, dpi: i32) -> Result<(), WmError> {
        match self.displays.get(&id) {
            Some(d) if d.spec.type_ == disp::TYPE_VIRTUAL => {}
            _ => return Err(WmError::IllegalArgument(format!("display {id} is not virtual"))),
        }
        if w <= 0 || h <= 0 || dpi <= 0 {
            return Err(WmError::IllegalArgument("width, height, and densityDpi must be greater than 0".into()));
        }
        self.set_natural_size(id, w, h, dpi)
    }

    /// `releaseVirtualDisplay` / display removal. Sends `EVENT_DISPLAY_REMOVED` (to everyone who
    /// asked, regardless of access) and forgets the display.
    pub fn remove_display(&mut self, id: DisplayId) -> Result<(), WmError> {
        if id == disp::DEFAULT_DISPLAY {
            return Err(WmError::IllegalArgument("cannot remove the default display".into()));
        }
        if !self.displays.contains_key(&id) {
            return Err(WmError::IllegalArgument(format!("unknown display {id}")));
        }
        self.dispatch(id, EVENT_DISPLAY_REMOVED);
        self.displays.remove(&id);
        Ok(())
    }
}
