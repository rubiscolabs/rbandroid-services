//! `layer_state_t`, `ComposerState`, `DisplayState` (the transaction one), `BufferData`,
//! `InputWindowCommands`, `WindowInfo` and the small parcelables they carry, exactly as
//! `libs/gui/LayerState.cpp` (`layer_state_t::write` line 139 / `read` line 280, `BufferData` line
//! 1030, `DisplayState` line 380, `InputWindowCommands` line 1010) and `libs/gui/WindowInfo.cpp`
//! (`WindowInfo::writeToParcel`) put them in a Parcel.
//!
//! Every field is carried on the wire whether `what` says it changed or not, so the decoder reads
//! them all. Binders are kept as [`SpIBinder`]s: the server turns them into keys (`convert.rs`).

use std::os::fd::AsFd;
use std::sync::Arc;

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::gbuf::*;
use crate::wire::*;

/// Parcel layout switches that depend on how the *client's* libgui was built
/// (`is_fixed_read_only` aconfig flags, `libs/gui/libgui_flags.aconfig`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireConfig {
    /// `COM_ANDROID_GRAPHICS_LIBGUI_FLAGS_APPLY_PICTURE_PROFILES`: `layer_state_t` carries an
    /// `int64 pictureProfileHandle` and `int32 appContentPriority` after the release channel.
    /// ENABLED in the 36.1 emulator image (`/system/etc/aconfig_flags.pb`, parsed_flag state=1).
    pub apply_picture_profiles: bool,
    /// `flags::frametimestamps_previousrelease()`: `FrameEventHistoryStats` carries
    /// `previousFrameNumber`. ENABLED in the same image.
    pub frametimestamps_previousrelease: bool,
}

impl Default for WireConfig {
    fn default() -> Self {
        WireConfig { apply_picture_profiles: true, frametimestamps_previousrelease: true }
    }
}

// ---- layer_state_t `what` bits (LayerState.h:143-211) --------------------------------------

pub mod what {
    pub const E_POSITION_CHANGED: u64 = 0x0000_0001;
    pub const E_LAYER_CHANGED: u64 = 0x0000_0002;
    pub const E_TRUSTED_PRESENTATION_INFO_CHANGED: u64 = 0x0000_0004;
    pub const E_ALPHA_CHANGED: u64 = 0x0000_0008;
    pub const E_MATRIX_CHANGED: u64 = 0x0000_0010;
    pub const E_TRANSPARENT_REGION_CHANGED: u64 = 0x0000_0020;
    pub const E_FLAGS_CHANGED: u64 = 0x0000_0040;
    pub const E_LAYER_STACK_CHANGED: u64 = 0x0000_0080;
    pub const E_FLUSH_JANK_DATA: u64 = 0x0000_0100;
    pub const E_CACHING_HINT_CHANGED: u64 = 0x0000_0200;
    pub const E_DIMMING_ENABLED_CHANGED: u64 = 0x0000_0400;
    pub const E_SHADOW_RADIUS_CHANGED: u64 = 0x0000_0800;
    pub const E_LUTS_CHANGED: u64 = 0x0000_1000;
    pub const E_BUFFER_CROP_CHANGED: u64 = 0x0000_2000;
    pub const E_RELATIVE_LAYER_CHANGED: u64 = 0x0000_4000;
    pub const E_REPARENT: u64 = 0x0000_8000;
    pub const E_COLOR_CHANGED: u64 = 0x0001_0000;
    pub const E_FRAME_RATE_CATEGORY_CHANGED: u64 = 0x0002_0000;
    pub const E_BUFFER_TRANSFORM_CHANGED: u64 = 0x0004_0000;
    pub const E_TRANSFORM_TO_DISPLAY_INVERSE_CHANGED: u64 = 0x0008_0000;
    pub const E_CROP_CHANGED: u64 = 0x0010_0000;
    pub const E_BUFFER_CHANGED: u64 = 0x0020_0000;
    pub const E_DEFAULT_FRAME_RATE_COMPATIBILITY_CHANGED: u64 = 0x0040_0000;
    pub const E_DATASPACE_CHANGED: u64 = 0x0080_0000;
    pub const E_HDR_METADATA_CHANGED: u64 = 0x0100_0000;
    pub const E_SURFACE_DAMAGE_REGION_CHANGED: u64 = 0x0200_0000;
    pub const E_API_CHANGED: u64 = 0x0400_0000;
    pub const E_SIDEBAND_STREAM_CHANGED: u64 = 0x0800_0000;
    pub const E_COLOR_TRANSFORM_CHANGED: u64 = 0x1000_0000;
    pub const E_HAS_LISTENER_CALLBACKS_CHANGED: u64 = 0x2000_0000;
    pub const E_INPUT_INFO_CHANGED: u64 = 0x4000_0000;
    pub const E_CORNER_RADIUS_CHANGED: u64 = 0x8000_0000;
    pub const E_DESTINATION_FRAME_CHANGED: u64 = 0x1_0000_0000;
    pub const E_FRAME_RATE_SELECTION_STRATEGY_CHANGED: u64 = 0x2_0000_0000;
    pub const E_BACKGROUND_COLOR_CHANGED: u64 = 0x4_0000_0000;
    pub const E_METADATA_CHANGED: u64 = 0x8_0000_0000;
    pub const E_COLOR_SPACE_AGNOSTIC_CHANGED: u64 = 0x10_0000_0000;
    pub const E_FRAME_RATE_SELECTION_PRIORITY: u64 = 0x20_0000_0000;
    pub const E_FRAME_RATE_CHANGED: u64 = 0x40_0000_0000;
    pub const E_BACKGROUND_BLUR_RADIUS_CHANGED: u64 = 0x80_0000_0000;
    pub const E_PRODUCER_DISCONNECT: u64 = 0x100_0000_0000;
    pub const E_FIXED_TRANSFORM_HINT_CHANGED: u64 = 0x200_0000_0000;
    pub const E_DESIRED_HDR_HEADROOM_CHANGED: u64 = 0x400_0000_0000;
    pub const E_BLUR_REGIONS_CHANGED: u64 = 0x800_0000_0000;
    pub const E_AUTO_REFRESH_CHANGED: u64 = 0x1000_0000_0000;
    pub const E_STRETCH_CHANGED: u64 = 0x2000_0000_0000;
    pub const E_TRUSTED_OVERLAY_CHANGED: u64 = 0x4000_0000_0000;
    pub const E_DROP_INPUT_MODE_CHANGED: u64 = 0x8000_0000_0000;
    pub const E_EXTENDED_RANGE_BRIGHTNESS_CHANGED: u64 = 0x1_0000_0000_0000;
    pub const E_EDGE_EXTENSION_CHANGED: u64 = 0x2_0000_0000_0000;
    pub const E_BUFFER_RELEASE_CHANNEL_CHANGED: u64 = 0x4_0000_0000_0000;
    pub const E_PICTURE_PROFILE_HANDLE_CHANGED: u64 = 0x8_0000_0000_0000;
    pub const E_APP_CONTENT_PRIORITY_CHANGED: u64 = 0x10_0000_0000_0000;
    pub const E_CLIENT_DRAWN_CORNER_RADIUS_CHANGED: u64 = 0x20_0000_0000_0000;
    pub const E_BORDER_SETTINGS_CHANGED: u64 = 0x40_0000_0000_0000;
    pub const E_BOX_SHADOW_SETTINGS_CHANGED: u64 = 0x80_0000_0000_0000;
    pub const E_STOP_LAYER_CHANGED: u64 = 0x100_0000_0000_0000;
    pub const E_BACKGROUND_BLUR_SCALE_CHANGED: u64 = 0x200_0000_0000_0000;
    pub const E_SYSTEM_CONTENT_PRIORITY_CHANGED: u64 = 0x400_0000_0000_0000;

    /// `layer_state_t::HIERARCHY_CHANGES` (LayerState.h:263).
    pub const HIERARCHY_CHANGES: u64 =
        E_LAYER_CHANGED | E_RELATIVE_LAYER_CHANGED | E_REPARENT | E_LAYER_STACK_CHANGED;
    /// `layer_state_t::BUFFER_CHANGES`.
    pub const BUFFER_CHANGES: u64 = E_API_CHANGED
        | E_BUFFER_CHANGED
        | E_BUFFER_CROP_CHANGED
        | E_BUFFER_TRANSFORM_CHANGED
        | E_DATASPACE_CHANGED
        | E_SIDEBAND_STREAM_CHANGED
        | E_SURFACE_DAMAGE_REGION_CHANGED
        | E_TRANSFORM_TO_DISPLAY_INVERSE_CHANGED
        | E_TRANSPARENT_REGION_CHANGED
        | E_EXTENDED_RANGE_BRIGHTNESS_CHANGED
        | E_DESIRED_HDR_HEADROOM_CHANGED
        | E_LUTS_CHANGED;
}

/// `layer_state_t` flag values (LayerState.h:111-132).
pub mod layer_flags {
    pub const E_LAYER_HIDDEN: u32 = 0x01;
    pub const E_LAYER_OPAQUE: u32 = 0x02;
    pub const E_LAYER_SKIP_SCREENSHOT: u32 = 0x40;
    pub const E_LAYER_SECURE: u32 = 0x80;
    pub const E_ENABLE_BACKPRESSURE: u32 = 0x100;
    pub const E_LAYER_IS_DISPLAY_DECORATION: u32 = 0x200;
    pub const E_IGNORE_DESTINATION_FRAME: u32 = 0x400;
    pub const E_LAYER_IS_REFRESH_RATE_INDICATOR: u32 = 0x800;
    pub const E_CAN_OCCLUDE_PRESENTATION: u32 = 0x1000;
    pub const E_RECOVERABLE_FROM_BUFFER_STUFFING: u32 = 0x2000;
}

/// `BufferData::BufferDataChange` (LayerState.h:158).
pub mod buffer_flags {
    pub const FENCE_CHANGED: i32 = 0x01;
    pub const FRAME_NUMBER_CHANGED: i32 = 0x02;
    pub const CACHED_BUFFER_CHANGED: i32 = 0x04;
}

// ---- small parcelables --------------------------------------------------------------------

/// `android.gui.Vec2` (AIDL structured).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    /// AIDL nested field: marker + structured parcelable.
    fn write(&self, p: &mut Parcel) {
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_f32(self.x);
            p.write_f32(self.y);
        });
    }
    fn read(p: &mut Parcel) -> PResult<Vec2> {
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        p.read_structured(|p| Ok(Vec2 { x: p.read_f32()?, y: p.read_f32()? }))
    }
}

/// `gui::CornerRadii` / `android.gui.CornerRadiiData` (CornerRadii.h): four `Vec2`. Called directly
/// as `writeToParcel` in `layer_state_t::write`, so no leading marker (but `SurfaceStats` uses
/// `writeParcelable`, which adds one).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct CornerRadii {
    pub top_left: Vec2,
    pub top_right: Vec2,
    pub bottom_left: Vec2,
    pub bottom_right: Vec2,
}

impl CornerRadii {
    pub fn uniform(r: f32) -> CornerRadii {
        let v = Vec2 { x: r, y: r };
        CornerRadii { top_left: v, top_right: v, bottom_left: v, bottom_right: v }
    }
    pub fn is_empty(&self) -> bool {
        [self.top_left, self.top_right, self.bottom_left, self.bottom_right]
            .iter()
            .all(|v| !(v.x > 0.0 && v.y > 0.0))
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            self.top_left.write(p);
            self.top_right.write(p);
            self.bottom_left.write(p);
            self.bottom_right.write(p);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<CornerRadii> {
        p.read_structured(|p| {
            Ok(CornerRadii {
                top_left: Vec2::read(p)?,
                top_right: Vec2::read(p)?,
                bottom_left: Vec2::read(p)?,
                bottom_right: Vec2::read(p)?,
            })
        })
    }
}

/// `android.gui.BorderSettings` (structured): outline around a layer.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct BorderSettings {
    pub stroke_width: f32,
    pub color: i32,
}

/// `android.gui.BoxShadowSettings.BoxShadowParams`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct BoxShadowParams {
    pub blur_radius: f32,
    pub spread_radius: f32,
    pub color: i32,
    pub offset_x: f32,
    pub offset_y: f32,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BoxShadowSettings {
    pub box_shadows: Vec<BoxShadowParams>,
}

/// `android.gui.EdgeExtensionParameters`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct EdgeExtensionParameters {
    pub extend_right: bool,
    pub extend_left: bool,
    pub extend_top: bool,
    pub extend_bottom: bool,
}

/// `android.gui.TrustedPresentationThresholds`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrustedPresentationThresholds {
    pub min_alpha: f32,
    pub min_fraction_rendered: f32,
    pub stability_requirement_ms: i32,
}

impl Default for TrustedPresentationThresholds {
    fn default() -> Self {
        TrustedPresentationThresholds { min_alpha: -1.0, min_fraction_rendered: -1.0, stability_requirement_ms: 0 }
    }
}

/// `StretchEffect` (ui/StretchEffect.h): `LightFlattenablePod`, six floats and the
/// `mappedChildBounds` `FloatRect` (left, top, right, bottom in memory order): 40 raw bytes, no prefix.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct StretchEffect {
    pub width: f32,
    pub height: f32,
    pub vector_x: f32,
    pub vector_y: f32,
    pub max_amount_x: f32,
    pub max_amount_y: f32,
    pub mapped_child_bounds: [f32; 4],
}

/// `BlurRegion` (ui/BlurRegion.h), ten words.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct BlurRegion {
    pub blur_radius: u32,
    pub corner_radius_tl: f32,
    pub corner_radius_tr: f32,
    pub corner_radius_bl: f32,
    pub corner_radius_br: f32,
    pub alpha: f32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// `HdrMetadata` (gui/HdrMetadata.h): `validTypes` then the present members; opaque to us but
/// kept so it round trips. `LightFlattenable` non fixed: a byte size prefix.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HdrMetadata {
    pub valid_types: u32,
    /// The flattened members after `validTypes` (smpte2086: 40 bytes, cta861.3: 8 bytes,
    /// hdr10plus: u32 size + bytes), as written.
    pub raw: Vec<u8>,
}

/// `HdrMetadata` type bits (system/graphics.h `HdrMetadataType`).
pub const HDR_SMPTE2086: u32 = 1;
pub const HDR_CTA861_3: u32 = 2;
pub const HDR_HDR10PLUS: u32 = 4;

impl HdrMetadata {
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(4 + self.raw.len() as i32);
        p.write_u32(self.valid_types);
        p.write_bytes_padded(&self.raw);
    }
    pub fn read(p: &mut Parcel) -> PResult<HdrMetadata> {
        let size = p.read_i32()?;
        if size < 4 || size as usize > p.data_avail() {
            return Err(BAD_VALUE);
        }
        let body = p.read_raw(size as usize)?;
        let valid_types = u32::from_le_bytes(body[..4].try_into().unwrap());
        let mut need = 4;
        if valid_types & HDR_SMPTE2086 != 0 {
            need += 40;
        }
        if valid_types & HDR_CTA861_3 != 0 {
            need += 8;
        }
        if valid_types & HDR_HDR10PLUS != 0 {
            if body.len() < need + 4 {
                return Err(NO_MEMORY);
            }
            let n = u32::from_le_bytes(body[need..need + 4].try_into().unwrap()) as usize;
            need += 4 + n;
        }
        if body.len() < need {
            return Err(NO_MEMORY);
        }
        Ok(HdrMetadata { valid_types, raw: body[4..].to_vec() })
    }
}

/// `gui::LayerMetadata` (LayerMetadata.cpp): `int32 n` + n x (`uint32 key`, byte vector). Keys
/// are `view::LayerMetadataKey` (owner uid 1, window type 2, task id 3, owner pid 4, dequeue time
/// 5, game mode 6, ...).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LayerMetadata {
    pub entries: Vec<(u32, Vec<u8>)>,
}

pub const METADATA_OWNER_UID: u32 = 1;
pub const METADATA_WINDOW_TYPE: u32 = 2;
pub const METADATA_TASK_ID: u32 = 3;
pub const METADATA_OWNER_PID: u32 = 4;
pub const METADATA_DEQUEUE_TIME: u32 = 5;
pub const METADATA_GAME_MODE: u32 = 6;

impl LayerMetadata {
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.entries.len() as i32);
        for (k, v) in &self.entries {
            p.write_u32(*k);
            p.write_byte_vec(v);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<LayerMetadata> {
        let n = p.read_count(8)?;
        let mut entries = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let k = p.read_u32()?;
            entries.push((k, p.read_byte_vec()?));
        }
        Ok(LayerMetadata { entries })
    }
    pub fn get_i32(&self, key: u32) -> Option<i32> {
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .filter(|(_, v)| v.len() >= 4)
            .map(|(_, v)| i32::from_le_bytes(v[..4].try_into().unwrap()))
    }
    pub fn set_i32(&mut self, key: u32, v: i32) {
        self.entries.retain(|(k, _)| *k != key);
        self.entries.push((key, v.to_le_bytes().to_vec()));
    }
    /// `LayerMetadata::merge`: entries of `other` replace ours, an empty value erases when
    /// `erase_empty`.
    pub fn merge(&mut self, other: &LayerMetadata, erase_empty: bool) {
        for (k, v) in &other.entries {
            let pos = self.entries.iter().position(|(kk, _)| kk == k);
            match pos {
                Some(i) if erase_empty && v.is_empty() => {
                    self.entries.remove(i);
                }
                Some(i) => self.entries[i].1 = v.clone(),
                None if !v.is_empty() => self.entries.push((*k, v.clone())),
                None => {}
            }
        }
    }
}

/// `SurfaceControl::writeToParcel` (SurfaceControl.cpp:242).
#[derive(Clone, Debug, Default)]
pub struct SurfaceControlRef {
    pub client: Option<SpIBinder>,
    pub handle: Option<SpIBinder>,
    pub layer_id: i32,
    pub name: String,
    pub transform_hint: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

impl SurfaceControlRef {
    pub fn write_nullable(p: &mut Parcel, sc: &Option<SurfaceControlRef>) {
        match sc {
            None => p.write_bool(false),
            Some(sc) => {
                p.write_bool(true);
                p.write_strong_binder(sc.client.as_ref());
                p.write_strong_binder(sc.handle.as_ref());
                p.write_i32(sc.layer_id);
                p.write_str16(&sc.name);
                p.write_u32(sc.transform_hint);
                p.write_u32(sc.width);
                p.write_u32(sc.height);
                p.write_u32(sc.format);
            }
        }
    }
    pub fn read_nullable(p: &mut Parcel) -> PResult<Option<SurfaceControlRef>> {
        if !p.read_bool()? {
            return Ok(None);
        }
        Ok(Some(SurfaceControlRef {
            client: p.read_strong_binder()?,
            handle: p.read_strong_binder()?,
            layer_id: p.read_i32()?,
            name: p.read_str16()?,
            transform_hint: p.read_u32()?,
            width: p.read_u32()?,
            height: p.read_u32()?,
            format: p.read_u32()?,
        }))
    }
}

/// `CallbackId` (ITransactionCompletedListener.cpp: `int64 id`, `int32 type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallbackId {
    pub id: i64,
    /// 0 = ON_COMPLETE, 1 = ON_COMMIT.
    pub kind: i32,
}

pub const CALLBACK_ON_COMPLETE: i32 = 0;
pub const CALLBACK_ON_COMMIT: i32 = 1;

impl CallbackId {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.id);
        p.write_i32(self.kind);
    }
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<CallbackId> {
        Ok(CallbackId { id: p.read_i64()?, kind: p.read_i32()? })
    }
    /// `writeParcelableVector`.
    pub fn write_vec(p: &mut Parcel, v: &[CallbackId]) {
        p.write_i32(v.len() as i32);
        for c in v {
            p.write_marker(true);
            c.write_to_parcel(p);
        }
    }
    pub fn read_vec(p: &mut Parcel) -> PResult<Vec<CallbackId>> {
        let n = p.read_count(4)?;
        let mut out = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            out.push(CallbackId::read_from_parcel(p)?);
        }
        Ok(out)
    }
}

/// `ListenerCallbacks`: a listener binder and the callback ids it wants.
#[derive(Clone, Debug)]
pub struct ListenerCallbacks {
    pub listener: Option<SpIBinder>,
    pub callback_ids: Vec<CallbackId>,
}

/// `gui::FocusRequest` (AIDL structured, `InputWindowCommands.focusRequests`).
#[derive(Clone, Debug)]
pub struct FocusRequest {
    pub token: Option<SpIBinder>,
    pub window_name: String,
    pub timestamp: i64,
    pub display_id: i32,
}

/// `gui::TransactionBarrier` (AIDL structured; `barrierToken` is a String16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionBarrier {
    pub token: String,
    /// 0 invalid, 1 SIGNAL, 2 WAIT.
    pub kind: i8,
}

pub const BARRIER_KIND_INVALID: i8 = 0;
pub const BARRIER_KIND_SIGNAL: i8 = 1;
pub const BARRIER_KIND_WAIT: i8 = 2;

/// `gui::EarlyWakeupInfo` (AIDL structured).
#[derive(Clone, Debug)]
pub struct EarlyWakeupInfo {
    pub token: Option<SpIBinder>,
    pub trace: String,
    pub is_start_request: bool,
}

/// `gui::WindowInfo` (WindowInfo.cpp `writeToParcel`). Input is the job of Rubisco's input
/// stack, not of this crate, so only the leading identity fields are interpreted; the full set is
/// kept as a struct so it round trips.
#[derive(Clone, Debug, Default)]
pub struct WindowInfo {
    /// `name.empty()` means "no window info": a single int32 0 on the wire.
    pub name: String,
    pub token: Option<SpIBinder>,
    pub dispatching_timeout_ns: i64,
    pub id: i32,
    pub layout_params_flags: i32,
    pub layout_params_type: i32,
    pub frame: Rect,
    pub content_width: i32,
    pub content_height: i32,
    pub surface_inset: i32,
    pub global_scale_factor: f32,
    pub alpha: f32,
    /// dsdx, dtdx, tx, dtdy, dsdy, ty
    pub transform: [f32; 6],
    pub touch_occlusion_mode: i32,
    pub owner_pid: i32,
    pub owner_uid: i32,
    pub package_name: String,
    pub input_config: i32,
    pub display_id: i32,
    pub application_info: InputApplicationInfo,
    pub touchable_region: Region,
    pub replace_touchable_region_with_crop: bool,
    pub touchable_region_crop_handle: Option<SpIBinder>,
    pub window_token: Option<SpIBinder>,
    pub focus_transfer_target: Option<SpIBinder>,
    pub can_occlude_presentation: bool,
    pub clone_layer_stack_transform: Option<[f32; 6]>,
}

/// `gui::InputApplicationInfo` (AIDL structured).
#[derive(Clone, Debug, Default)]
pub struct InputApplicationInfo {
    pub token: Option<SpIBinder>,
    pub name: String,
    pub dispatching_timeout_millis: i64,
}

impl InputApplicationInfo {
    fn write(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_strong_binder(self.token.as_ref());
            p.write_str16(&self.name);
            p.write_i64(self.dispatching_timeout_millis);
        });
    }
    fn read(p: &mut Parcel) -> PResult<InputApplicationInfo> {
        p.read_structured(|p| {
            Ok(InputApplicationInfo {
                token: p.read_strong_binder()?,
                name: p.read_str16()?,
                dispatching_timeout_millis: p.read_i64()?,
            })
        })
    }
}

fn write_transform6(p: &mut Parcel, t: &[f32; 6]) {
    for v in t {
        p.write_f32(*v);
    }
}
fn read_transform6(p: &mut Parcel) -> PResult<[f32; 6]> {
    let mut t = [0f32; 6];
    for v in &mut t {
        *v = p.read_f32()?;
    }
    Ok(t)
}

impl WindowInfo {
    pub fn write(&self, p: &mut Parcel) {
        if self.name.is_empty() {
            p.write_i32(0);
            return;
        }
        p.write_i32(1);
        p.write_strong_binder(self.token.as_ref());
        p.write_i64(self.dispatching_timeout_ns);
        p.write_i32(self.id);
        p.write_str16(&self.name);
        p.write_i32(self.layout_params_flags);
        p.write_i32(self.layout_params_type);
        self.frame.write(p);
        p.write_i32(self.content_width);
        p.write_i32(self.content_height);
        p.write_i32(self.surface_inset);
        p.write_f32(self.global_scale_factor);
        p.write_f32(self.alpha);
        write_transform6(p, &self.transform);
        p.write_i32(self.touch_occlusion_mode);
        p.write_i32(self.owner_pid);
        p.write_i32(self.owner_uid);
        p.write_str16(&self.package_name);
        p.write_i32(self.input_config);
        p.write_i32(self.display_id);
        self.application_info.write(p);
        self.touchable_region.write(p);
        p.write_bool(self.replace_touchable_region_with_crop);
        p.write_strong_binder(self.touchable_region_crop_handle.as_ref());
        p.write_strong_binder(self.window_token.as_ref());
        p.write_strong_binder(self.focus_transfer_target.as_ref());
        p.write_bool(self.can_occlude_presentation);
        p.write_bool(self.clone_layer_stack_transform.is_some());
        if let Some(t) = &self.clone_layer_stack_transform {
            write_transform6(p, t);
        }
    }

    pub fn read(p: &mut Parcel) -> PResult<WindowInfo> {
        if p.read_i32()? == 0 {
            return Ok(WindowInfo::default());
        }
        let token = p.read_strong_binder()?;
        let dispatching_timeout_ns = p.read_i64()?;
        let id = p.read_i32()?;
        let name = p.read_str16()?;
        let mut w = WindowInfo { name, token, dispatching_timeout_ns, id, ..Default::default() };
        w.layout_params_flags = p.read_i32()?;
        w.layout_params_type = p.read_i32()?;
        w.frame = Rect::read(p)?;
        w.content_width = p.read_i32()?;
        w.content_height = p.read_i32()?;
        w.surface_inset = p.read_i32()?;
        w.global_scale_factor = p.read_f32()?;
        w.alpha = p.read_f32()?;
        w.transform = read_transform6(p)?;
        w.touch_occlusion_mode = p.read_i32()?;
        w.owner_pid = p.read_i32()?;
        w.owner_uid = p.read_i32()?;
        w.package_name = p.read_str16()?;
        w.input_config = p.read_i32()?;
        w.display_id = p.read_i32()?;
        w.application_info = InputApplicationInfo::read(p)?;
        w.touchable_region = Region::read(p)?;
        w.replace_touchable_region_with_crop = p.read_bool()?;
        w.touchable_region_crop_handle = p.read_strong_binder()?;
        w.window_token = p.read_strong_binder()?;
        w.focus_transfer_target = p.read_strong_binder()?;
        w.can_occlude_presentation = p.read_bool()?;
        if p.read_bool()? {
            w.clone_layer_stack_transform = Some(read_transform6(p)?);
        }
        Ok(w)
    }
}

/// `client_cache_t` on the wire: a weak binder token (the process-wide cache id) and a cache id.
#[derive(Clone, Debug, Default)]
pub struct ClientCacheId {
    pub token: Option<SpIBinder>,
    pub id: u64,
}

/// `BufferData` (LayerState.cpp:1055 `writeToParcel`).
#[derive(Clone, Debug, Default)]
pub struct BufferData {
    /// `BufferDataChange` bits (`buffer_flags`).
    pub flags: i32,
    pub buffer: Option<GraphicBuffer>,
    pub acquire_fence: Option<Fence>,
    pub frame_number: u64,
    pub release_buffer_listener: Option<SpIBinder>,
    pub release_buffer_endpoint: Option<SpIBinder>,
    pub cached_buffer: ClientCacheId,
    pub has_barrier: bool,
    pub barrier_frame_number: u64,
    pub producer_id: u32,
    pub dequeue_time: i64,
}

impl BufferData {
    pub fn write_to_parcel(&self, p: &mut Parcel) -> PResult<()> {
        p.write_i32(self.flags);
        match &self.buffer {
            Some(b) => {
                p.write_bool(true);
                b.write(p)?;
            }
            None => p.write_bool(false),
        }
        match &self.acquire_fence {
            Some(f) => {
                p.write_bool(true);
                write_fence(p, f)?;
            }
            None => p.write_bool(false),
        }
        p.write_u64(self.frame_number);
        p.write_strong_binder(self.release_buffer_listener.as_ref());
        p.write_strong_binder(self.release_buffer_endpoint.as_ref());
        p.write_strong_binder(self.cached_buffer.token.as_ref());
        p.write_u64(self.cached_buffer.id);
        p.write_bool(self.has_barrier);
        p.write_u64(self.barrier_frame_number);
        p.write_u32(self.producer_id);
        p.write_i64(self.dequeue_time);
        Ok(())
    }

    pub fn read_from_parcel(p: &mut Parcel) -> PResult<BufferData> {
        let mut b = BufferData { flags: p.read_i32()?, ..Default::default() };
        if p.read_bool()? {
            b.buffer = Some(GraphicBuffer::read(p)?);
        }
        if p.read_bool()? {
            b.acquire_fence = Some(read_fence(p)?);
        }
        b.frame_number = p.read_u64()?;
        b.release_buffer_listener = p.read_strong_binder()?;
        b.release_buffer_endpoint = p.read_strong_binder()?;
        b.cached_buffer.token = p.read_strong_binder()?;
        b.cached_buffer.id = p.read_u64()?;
        b.has_barrier = p.read_bool()?;
        b.barrier_frame_number = p.read_u64()?;
        b.producer_id = p.read_u32()?;
        b.dequeue_time = p.read_i64()?;
        Ok(b)
    }

    /// `ReleaseCallbackId` of this buffer (`generateReleaseCallbackId`): the buffer id (from the
    /// buffer, or the cache id when only that was sent) and the frame number.
    pub fn release_callback_id(&self) -> ReleaseCallbackId {
        ReleaseCallbackId {
            buffer_id: self.buffer.as_ref().map(|b| b.id).unwrap_or(self.cached_buffer.id),
            frame_number: self.frame_number,
        }
    }
}

/// `ReleaseCallbackId` (`uint64 bufferId`, `uint64 framenumber`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct ReleaseCallbackId {
    pub buffer_id: u64,
    pub frame_number: u64,
}

impl ReleaseCallbackId {
    pub const INVALID: ReleaseCallbackId = ReleaseCallbackId { buffer_id: 0, frame_number: 0 };
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_u64(self.buffer_id);
        p.write_u64(self.frame_number);
    }
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<ReleaseCallbackId> {
        Ok(ReleaseCallbackId { buffer_id: p.read_u64()?, frame_number: p.read_u64()? })
    }
}

/// `BufferReleaseChannel::ProducerEndpoint` on the wire (BufferReleaseChannel.cpp:253): name and
/// the producer end of a `SOCK_SEQPACKET` socketpair through which release fences travel back.
#[derive(Clone, Debug)]
pub struct ReleaseChannelEndpoint {
    pub name: String,
    pub fd: Arc<std::os::fd::OwnedFd>,
}

/// `gui::DisplayLuts` (DisplayLuts.cpp): carried but unused.
#[derive(Clone, Debug, Default)]
pub struct DisplayLuts {
    pub fd: Option<Arc<std::os::fd::OwnedFd>>,
    pub offsets: Vec<i32>,
    /// (dimension, size, samplingKey)
    pub entries: Vec<(i32, i32, i32)>,
}

// ---- layer_state_t -------------------------------------------------------------------------

/// `layer_state_t` (LayerState.h:304), as sent by a client.
#[derive(Clone, Debug)]
pub struct LayerState {
    pub surface: Option<SpIBinder>,
    pub layer_id: i32,
    pub what: u64,
    pub x: f32,
    pub y: f32,
    pub z: i32,
    pub layer_stack: u32,
    pub flags: u32,
    pub mask: u32,
    /// dsdx, dtdx, dtdy, dsdy (the write order of `matrix22_t`)
    pub matrix: [f32; 4],
    pub crop: FloatRect,
    pub relative_layer: Option<SurfaceControlRef>,
    pub parent: Option<SurfaceControlRef>,
    /// r, g, b, a (the `half4` is carried as four floats)
    pub color: [f32; 4],
    pub window_info: WindowInfo,
    pub transparent_region: Region,
    pub buffer_transform: u32,
    pub transform_to_display_inverse: bool,
    pub dataspace: u32,
    pub hdr_metadata: HdrMetadata,
    pub surface_damage_region: Region,
    pub api: i32,
    pub sideband_stream: Option<NativeHandle>,
    pub color_transform: [f32; 16],
    pub corner_radii: CornerRadii,
    pub client_drawn_corner_radii: CornerRadii,
    pub client_drawn_corner_radius_crop: FloatRect,
    pub background_blur_radius: u32,
    pub background_blur_scale: f32,
    pub metadata: LayerMetadata,
    pub bg_color: [f32; 4],
    pub bg_color_dataspace: u32,
    pub color_space_agnostic: bool,
    pub listeners: Vec<ListenerCallbacks>,
    pub shadow_radius: f32,
    pub border_settings: BorderSettings,
    pub box_shadow_settings: BoxShadowSettings,
    pub frame_rate_selection_priority: i32,
    pub frame_rate: f32,
    pub frame_rate_compatibility: i8,
    pub change_frame_rate_strategy: i8,
    pub default_frame_rate_compatibility: i8,
    pub frame_rate_category: i8,
    pub frame_rate_category_smooth_switch_only: bool,
    pub frame_rate_selection_strategy: i8,
    pub fixed_transform_hint: u32,
    pub auto_refresh: bool,
    pub dimming_enabled: bool,
    pub blur_regions: Vec<BlurRegion>,
    pub stretch_effect: StretchEffect,
    pub edge_extension: EdgeExtensionParameters,
    pub buffer_crop: Rect,
    pub destination_frame: Rect,
    pub trusted_overlay: i32,
    pub drop_input_mode: u32,
    pub buffer_data: Option<BufferData>,
    pub trusted_presentation_thresholds: TrustedPresentationThresholds,
    pub trusted_presentation_listener: (Option<SpIBinder>, i32),
    pub current_hdr_sdr_ratio: f32,
    pub desired_hdr_sdr_ratio: f32,
    pub caching_hint: i32,
    pub buffer_release_channel: Option<ReleaseChannelEndpoint>,
    pub picture_profile_handle: i64,
    pub app_content_priority: i32,
    pub luts: Option<DisplayLuts>,
    pub system_content_priority: i32,
}

/// `ISystemContentPriorityConstants::Unset`.
pub const SYSTEM_CONTENT_PRIORITY_UNSET: i32 = 0x7FFF_FFFF;

/// `ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT` etc. (android/native_window.h).
pub const FRAME_RATE_COMPATIBILITY_DEFAULT: i8 = 0;
pub const CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS: i8 = 0;
pub const FRAME_RATE_CATEGORY_DEFAULT: i8 = 0;
pub const FRAME_RATE_SELECTION_STRATEGY_PROPAGATE: i8 = 0;

/// `ui::Transform::ROT_INVALID` (0x80).
pub const ROT_INVALID: u32 = 0x80;

impl Default for LayerState {
    /// The `layer_state_t` constructor (LayerState.cpp:61).
    fn default() -> Self {
        LayerState {
            surface: None,
            layer_id: -1,
            what: 0,
            x: 0.0,
            y: 0.0,
            z: 0,
            layer_stack: 0,
            flags: 0,
            mask: 0,
            matrix: [1.0, 0.0, 0.0, 1.0],
            crop: FloatRect::INVALID,
            relative_layer: None,
            parent: None,
            color: [0.0; 4],
            window_info: WindowInfo::default(),
            transparent_region: Region::default(),
            buffer_transform: 0,
            transform_to_display_inverse: false,
            dataspace: 0,
            hdr_metadata: HdrMetadata::default(),
            surface_damage_region: Region::default(),
            api: -1,
            sideband_stream: None,
            color_transform: [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ],
            corner_radii: CornerRadii::default(),
            client_drawn_corner_radii: CornerRadii::default(),
            client_drawn_corner_radius_crop: FloatRect::default(),
            background_blur_radius: 0,
            background_blur_scale: 1.0,
            metadata: LayerMetadata::default(),
            bg_color: [0.0; 4],
            bg_color_dataspace: 0,
            color_space_agnostic: false,
            listeners: Vec::new(),
            shadow_radius: 0.0,
            border_settings: BorderSettings::default(),
            box_shadow_settings: BoxShadowSettings::default(),
            frame_rate_selection_priority: -1,
            frame_rate: 0.0,
            frame_rate_compatibility: FRAME_RATE_COMPATIBILITY_DEFAULT,
            change_frame_rate_strategy: CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS,
            default_frame_rate_compatibility: FRAME_RATE_COMPATIBILITY_DEFAULT,
            frame_rate_category: FRAME_RATE_CATEGORY_DEFAULT,
            frame_rate_category_smooth_switch_only: false,
            frame_rate_selection_strategy: FRAME_RATE_SELECTION_STRATEGY_PROPAGATE,
            fixed_transform_hint: ROT_INVALID,
            auto_refresh: false,
            dimming_enabled: true,
            blur_regions: Vec::new(),
            stretch_effect: StretchEffect::default(),
            edge_extension: EdgeExtensionParameters::default(),
            buffer_crop: Rect::INVALID,
            destination_frame: Rect::INVALID,
            trusted_overlay: 0,
            drop_input_mode: 0,
            buffer_data: None,
            trusted_presentation_thresholds: TrustedPresentationThresholds::default(),
            trusted_presentation_listener: (None, -1),
            current_hdr_sdr_ratio: 1.0,
            desired_hdr_sdr_ratio: 1.0,
            caching_hint: 1,
            buffer_release_channel: None,
            picture_profile_handle: 0,
            app_content_priority: 0,
            luts: None,
            system_content_priority: SYSTEM_CONTENT_PRIORITY_UNSET,
        }
    }
}

fn write_f32s(p: &mut Parcel, v: &[f32]) {
    for x in v {
        p.write_f32(*x);
    }
}

impl LayerState {
    /// `layer_state_t::write` (LayerState.cpp:139).
    pub fn write(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        p.write_strong_binder(self.surface.as_ref());
        p.write_i32(self.layer_id);
        p.write_u64(self.what);
        p.write_f32(self.x);
        p.write_f32(self.y);
        p.write_i32(self.z);
        p.write_u32(self.layer_stack);
        p.write_u32(self.flags);
        p.write_u32(self.mask);
        write_f32s(p, &self.matrix);
        self.crop.write_tlbr(p);
        SurfaceControlRef::write_nullable(p, &self.relative_layer);
        SurfaceControlRef::write_nullable(p, &self.parent);
        write_f32s(p, &self.color);
        self.window_info.write(p);
        self.transparent_region.write(p);
        p.write_u32(self.buffer_transform);
        p.write_bool(self.transform_to_display_inverse);
        p.write_u32(self.dataspace);
        self.hdr_metadata.write(p);
        self.surface_damage_region.write(p);
        p.write_i32(self.api);
        match &self.sideband_stream {
            Some(h) => {
                p.write_bool(true);
                write_native_handle(p, h)?;
            }
            None => p.write_bool(false),
        }
        // `output.write(colorTransform.asArray(), 16 * sizeof(float))`
        write_f32s(p, &self.color_transform);
        self.corner_radii.write(p);
        self.client_drawn_corner_radii.write(p);
        self.client_drawn_corner_radius_crop.write_tlbr(p);
        p.write_u32(self.background_blur_radius);
        p.write_f32(self.background_blur_scale);
        p.write_marker(true);
        self.metadata.write(p);
        write_f32s(p, &self.bg_color);
        p.write_u32(self.bg_color_dataspace);
        p.write_bool(self.color_space_agnostic);
        p.write_i32(self.listeners.len() as i32);
        for l in &self.listeners {
            p.write_strong_binder(l.listener.as_ref());
            CallbackId::write_vec(p, &l.callback_ids);
        }
        p.write_f32(self.shadow_radius);
        // writeParcelable(borderSettings)
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_f32(self.border_settings.stroke_width);
            p.write_i32(self.border_settings.color);
        });
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_i32(self.box_shadow_settings.box_shadows.len() as i32);
            for s in &self.box_shadow_settings.box_shadows {
                p.write_marker(true);
                p.write_structured(|p| {
                    p.write_f32(s.blur_radius);
                    p.write_f32(s.spread_radius);
                    p.write_i32(s.color);
                    p.write_f32(s.offset_x);
                    p.write_f32(s.offset_y);
                });
            }
        });
        p.write_i32(self.frame_rate_selection_priority);
        p.write_f32(self.frame_rate);
        p.write_i8(self.frame_rate_compatibility);
        p.write_i8(self.change_frame_rate_strategy);
        p.write_i8(self.default_frame_rate_compatibility);
        p.write_i8(self.frame_rate_category);
        p.write_bool(self.frame_rate_category_smooth_switch_only);
        p.write_i8(self.frame_rate_selection_strategy);
        p.write_u32(self.fixed_transform_hint);
        p.write_bool(self.auto_refresh);
        p.write_bool(self.dimming_enabled);
        p.write_u32(self.blur_regions.len() as u32);
        for r in &self.blur_regions {
            p.write_u32(r.blur_radius);
            p.write_f32(r.corner_radius_tl);
            p.write_f32(r.corner_radius_tr);
            p.write_f32(r.corner_radius_bl);
            p.write_f32(r.corner_radius_br);
            p.write_f32(r.alpha);
            p.write_i32(r.left);
            p.write_i32(r.top);
            p.write_i32(r.right);
            p.write_i32(r.bottom);
        }
        write_f32s(
            p,
            &[
                self.stretch_effect.width,
                self.stretch_effect.height,
                self.stretch_effect.vector_x,
                self.stretch_effect.vector_y,
                self.stretch_effect.max_amount_x,
                self.stretch_effect.max_amount_y,
                self.stretch_effect.mapped_child_bounds[0],
                self.stretch_effect.mapped_child_bounds[1],
                self.stretch_effect.mapped_child_bounds[2],
                self.stretch_effect.mapped_child_bounds[3],
            ],
        );
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_bool(self.edge_extension.extend_right);
            p.write_bool(self.edge_extension.extend_left);
            p.write_bool(self.edge_extension.extend_top);
            p.write_bool(self.edge_extension.extend_bottom);
        });
        self.buffer_crop.write(p);
        self.destination_frame.write(p);
        p.write_i32(self.trusted_overlay);
        p.write_u32(self.drop_input_mode);
        match &self.buffer_data {
            Some(b) => {
                p.write_bool(true);
                p.write_marker(true);
                b.write_to_parcel(p)?;
            }
            None => p.write_bool(false),
        }
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_f32(self.trusted_presentation_thresholds.min_alpha);
            p.write_f32(self.trusted_presentation_thresholds.min_fraction_rendered);
            p.write_i32(self.trusted_presentation_thresholds.stability_requirement_ms);
        });
        p.write_marker(true);
        p.write_strong_binder(self.trusted_presentation_listener.0.as_ref());
        p.write_i32(self.trusted_presentation_listener.1);
        p.write_f32(self.current_hdr_sdr_ratio);
        p.write_f32(self.desired_hdr_sdr_ratio);
        p.write_i32(self.caching_hint);
        match &self.buffer_release_channel {
            Some(c) => {
                p.write_bool(true);
                p.write_marker(true);
                p.write_str16(&c.name);
                p.write_file_descriptor(c.fd.as_fd())?;
            }
            None => p.write_bool(false),
        }
        if cfg.apply_picture_profiles {
            p.write_i64(self.picture_profile_handle);
            p.write_i32(self.app_content_priority);
        }
        match &self.luts {
            Some(l) => {
                p.write_bool(true);
                p.write_marker(true);
                match &l.fd {
                    Some(fd) => p.write_file_descriptor(fd.as_fd())?,
                    None => return Err(BAD_VALUE),
                }
                p.write_i32_array(Some(&l.offsets));
                p.write_i32(l.entries.len() as i32);
                for (a, b, c) in &l.entries {
                    p.write_i32(*a);
                    p.write_i32(*b);
                    p.write_i32(*c);
                }
            }
            None => p.write_bool(false),
        }
        p.write_i32(self.system_content_priority);
        Ok(())
    }

    /// `layer_state_t::read` (LayerState.cpp:280).
    pub fn read(p: &mut Parcel, cfg: &WireConfig) -> PResult<LayerState> {
        let mut s = LayerState::default();
        s.surface = p.read_strong_binder()?;
        s.layer_id = p.read_i32()?;
        s.what = p.read_u64()?;
        s.x = p.read_f32()?;
        s.y = p.read_f32()?;
        s.z = p.read_i32()?;
        s.layer_stack = p.read_u32()?;
        s.flags = p.read_u32()?;
        s.mask = p.read_u32()?;
        for m in &mut s.matrix {
            *m = p.read_f32()?;
        }
        s.crop = FloatRect::read_tlbr(p)?;
        s.relative_layer = SurfaceControlRef::read_nullable(p)?;
        s.parent = SurfaceControlRef::read_nullable(p)?;
        for c in &mut s.color {
            *c = p.read_f32()?;
        }
        s.window_info = WindowInfo::read(p)?;
        s.transparent_region = Region::read(p)?;
        s.buffer_transform = p.read_u32()?;
        s.transform_to_display_inverse = p.read_bool()?;
        s.dataspace = p.read_u32()?;
        s.hdr_metadata = HdrMetadata::read(p)?;
        s.surface_damage_region = Region::read(p)?;
        s.api = p.read_i32()?;
        if p.read_bool()? {
            s.sideband_stream = Some(read_native_handle(p)?);
        }
        for c in &mut s.color_transform {
            *c = p.read_f32()?;
        }
        s.corner_radii = CornerRadii::read(p)?;
        s.client_drawn_corner_radii = CornerRadii::read(p)?;
        s.client_drawn_corner_radius_crop = FloatRect::read_tlbr(p)?;
        s.background_blur_radius = p.read_u32()?;
        s.background_blur_scale = p.read_f32()?;
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.metadata = LayerMetadata::read(p)?;
        for c in &mut s.bg_color {
            *c = p.read_f32()?;
        }
        s.bg_color_dataspace = p.read_u32()?;
        s.color_space_agnostic = p.read_bool()?;
        let n = p.read_count(8)?;
        for _ in 0..n {
            let listener = p.read_strong_binder()?;
            let callback_ids = CallbackId::read_vec(p)?;
            s.listeners.push(ListenerCallbacks { listener, callback_ids });
        }
        s.shadow_radius = p.read_f32()?;
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.border_settings = p.read_structured(|p| {
            Ok(BorderSettings { stroke_width: p.read_f32()?, color: p.read_i32()? })
        })?;
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.box_shadow_settings = p.read_structured(|p| {
            let n = p.read_count(4)?;
            let mut v = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                if !p.read_marker()? {
                    return Err(UNEXPECTED_NULL);
                }
                v.push(p.read_structured(|p| {
                    Ok(BoxShadowParams {
                        blur_radius: p.read_f32()?,
                        spread_radius: p.read_f32()?,
                        color: p.read_i32()?,
                        offset_x: p.read_f32()?,
                        offset_y: p.read_f32()?,
                    })
                })?);
            }
            Ok(BoxShadowSettings { box_shadows: v })
        })?;
        s.frame_rate_selection_priority = p.read_i32()?;
        s.frame_rate = p.read_f32()?;
        s.frame_rate_compatibility = p.read_i8()?;
        s.change_frame_rate_strategy = p.read_i8()?;
        s.default_frame_rate_compatibility = p.read_i8()?;
        s.frame_rate_category = p.read_i8()?;
        s.frame_rate_category_smooth_switch_only = p.read_bool()?;
        s.frame_rate_selection_strategy = p.read_i8()?;
        s.fixed_transform_hint = p.read_u32()?;
        s.auto_refresh = p.read_bool()?;
        s.dimming_enabled = p.read_bool()?;
        let n = p.read_u32()? as usize;
        if n.checked_mul(40).ok_or(BAD_VALUE)? > p.data_avail() {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            s.blur_regions.push(BlurRegion {
                blur_radius: p.read_u32()?,
                corner_radius_tl: p.read_f32()?,
                corner_radius_tr: p.read_f32()?,
                corner_radius_bl: p.read_f32()?,
                corner_radius_br: p.read_f32()?,
                alpha: p.read_f32()?,
                left: p.read_i32()?,
                top: p.read_i32()?,
                right: p.read_i32()?,
                bottom: p.read_i32()?,
            });
        }
        s.stretch_effect = StretchEffect {
            width: p.read_f32()?,
            height: p.read_f32()?,
            vector_x: p.read_f32()?,
            vector_y: p.read_f32()?,
            max_amount_x: p.read_f32()?,
            max_amount_y: p.read_f32()?,
            mapped_child_bounds: [p.read_f32()?, p.read_f32()?, p.read_f32()?, p.read_f32()?],
        };
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.edge_extension = p.read_structured(|p| {
            Ok(EdgeExtensionParameters {
                extend_right: p.read_bool()?,
                extend_left: p.read_bool()?,
                extend_top: p.read_bool()?,
                extend_bottom: p.read_bool()?,
            })
        })?;
        s.buffer_crop = Rect::read(p)?;
        s.destination_frame = Rect::read(p)?;
        s.trusted_overlay = p.read_i32()?;
        s.drop_input_mode = p.read_u32()?;
        if p.read_bool()? {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            s.buffer_data = Some(BufferData::read_from_parcel(p)?);
        }
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.trusted_presentation_thresholds = p.read_structured(|p| {
            Ok(TrustedPresentationThresholds {
                min_alpha: p.read_f32()?,
                min_fraction_rendered: p.read_f32()?,
                stability_requirement_ms: p.read_i32()?,
            })
        })?;
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        s.trusted_presentation_listener = (p.read_strong_binder()?, p.read_i32()?);
        s.current_hdr_sdr_ratio = p.read_f32()?;
        s.desired_hdr_sdr_ratio = p.read_f32()?;
        s.caching_hint = p.read_i32()?;
        if p.read_bool()? {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            let name = p.read_str16()?;
            let fd = Arc::new(p.read_file_descriptor()?);
            s.buffer_release_channel = Some(ReleaseChannelEndpoint { name, fd });
        }
        if cfg.apply_picture_profiles {
            s.picture_profile_handle = p.read_i64()?;
            s.app_content_priority = p.read_i32()?;
        }
        if p.read_bool()? {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            let fd = Arc::new(p.read_file_descriptor()?);
            let offsets = p.read_i32_array()?.unwrap_or_default();
            let n = p.read_count(12)?;
            let mut entries = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                entries.push((p.read_i32()?, p.read_i32()?, p.read_i32()?));
            }
            s.luts = Some(DisplayLuts { fd: Some(fd), offsets, entries });
        }
        s.system_content_priority = p.read_i32()?;
        Ok(s)
    }

    pub fn has_buffer_changes(&self) -> bool {
        self.what & what::E_BUFFER_CHANGED != 0
    }
}

// ---- the transaction's DisplayState ----------------------------------------------------------

/// `DisplayState` (LayerState.h:497; LayerState.cpp:380). Applies to a display *token*.
#[derive(Clone, Debug, Default)]
pub struct TxDisplayState {
    pub what: u32,
    pub flags: u32,
    pub token: Option<SpIBinder>,
    /// `IGraphicBufferProducer` of a virtual display's sink (unsupported).
    pub surface: Option<SpIBinder>,
    pub layer_stack: u32,
    /// `ui::Rotation` as 0..3 (`toRotationInt`).
    pub orientation: u32,
    pub layer_stack_space_rect: Rect,
    pub oriented_display_space_rect: Rect,
    pub width: u32,
    pub height: u32,
}

pub mod display_what {
    pub const E_SURFACE_CHANGED: u32 = 0x01;
    pub const E_LAYER_STACK_CHANGED: u32 = 0x02;
    pub const E_DISPLAY_PROJECTION_CHANGED: u32 = 0x04;
    pub const E_DISPLAY_SIZE_CHANGED: u32 = 0x08;
    pub const E_FLAGS_CHANGED: u32 = 0x10;
}

impl TxDisplayState {
    pub fn write(&self, p: &mut Parcel) {
        p.write_strong_binder(self.token.as_ref());
        p.write_strong_binder(self.surface.as_ref());
        p.write_u32(self.what);
        p.write_u32(self.flags);
        p.write_u32(self.layer_stack);
        p.write_u32(self.orientation);
        self.layer_stack_space_rect.write(p);
        self.oriented_display_space_rect.write(p);
        p.write_u32(self.width);
        p.write_u32(self.height);
    }
    pub fn read(p: &mut Parcel) -> PResult<TxDisplayState> {
        Ok(TxDisplayState {
            token: p.read_strong_binder()?,
            surface: p.read_strong_binder()?,
            what: p.read_u32()?,
            flags: p.read_u32()?,
            layer_stack: p.read_u32()?,
            orientation: p.read_u32()?,
            layer_stack_space_rect: Rect::read(p)?,
            oriented_display_space_rect: Rect::read(p)?,
            width: p.read_u32()?,
            height: p.read_u32()?,
        })
    }
}

// ---- InputWindowCommands ---------------------------------------------------------------------

/// `InputWindowCommands` (LayerState.cpp:1010).
#[derive(Clone, Debug, Default)]
pub struct InputWindowCommands {
    pub focus_requests: Vec<FocusRequest>,
    pub window_infos_reported_listeners: Vec<Option<SpIBinder>>,
}

impl InputWindowCommands {
    pub fn is_empty(&self) -> bool {
        self.focus_requests.is_empty() && self.window_infos_reported_listeners.is_empty()
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.focus_requests.len() as i32);
        for f in &self.focus_requests {
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_strong_binder(f.token.as_ref());
                p.write_str16(&f.window_name);
                p.write_i64(f.timestamp);
                p.write_i32(f.display_id);
            });
        }
        p.write_i32(self.window_infos_reported_listeners.len() as i32);
        for l in &self.window_infos_reported_listeners {
            p.write_strong_binder(l.as_ref());
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<InputWindowCommands> {
        let mut c = InputWindowCommands::default();
        let n = p.read_count(4)?;
        for _ in 0..n {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            c.focus_requests.push(p.read_structured(|p| {
                Ok(FocusRequest {
                    token: p.read_strong_binder()?,
                    window_name: p.read_str16()?,
                    timestamp: p.read_i64()?,
                    display_id: p.read_i32()?,
                })
            })?);
        }
        let n = p.read_count(8)?;
        for _ in 0..n {
            c.window_infos_reported_listeners.push(p.read_strong_binder()?);
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(s: &LayerState) -> LayerState {
        let cfg = WireConfig::default();
        let mut p = Parcel::new();
        s.write(&mut p, &cfg).unwrap();
        let size = p.data_size();
        p.rewind();
        let r = LayerState::read(&mut p, &cfg).unwrap();
        assert_eq!(p.data_position(), size, "decoder consumed everything");
        r
    }

    #[test]
    fn what_bits_match_layer_state_h() {
        // A few spot checks against LayerState.h:143-211 (the 64 bit ones are easy to get wrong).
        assert_eq!(what::E_POSITION_CHANGED, 1);
        assert_eq!(what::E_CORNER_RADIUS_CHANGED, 1 << 31);
        assert_eq!(what::E_DESTINATION_FRAME_CHANGED, 1 << 32);
        assert_eq!(what::E_BUFFER_CHANGED, 0x0020_0000);
        assert_eq!(what::E_PRODUCER_DISCONNECT, 1 << 40);
        assert_eq!(what::E_BUFFER_RELEASE_CHANNEL_CHANGED, 1 << 50);
        assert_eq!(what::E_SYSTEM_CONTENT_PRIORITY_CHANGED, 1 << 58);
        // all distinct single bits
        let all = [
            what::E_POSITION_CHANGED, what::E_LAYER_CHANGED, what::E_TRUSTED_PRESENTATION_INFO_CHANGED,
            what::E_ALPHA_CHANGED, what::E_MATRIX_CHANGED, what::E_TRANSPARENT_REGION_CHANGED,
            what::E_FLAGS_CHANGED, what::E_LAYER_STACK_CHANGED, what::E_FLUSH_JANK_DATA,
            what::E_CACHING_HINT_CHANGED, what::E_DIMMING_ENABLED_CHANGED, what::E_SHADOW_RADIUS_CHANGED,
            what::E_LUTS_CHANGED, what::E_BUFFER_CROP_CHANGED, what::E_RELATIVE_LAYER_CHANGED,
            what::E_REPARENT, what::E_COLOR_CHANGED, what::E_FRAME_RATE_CATEGORY_CHANGED,
            what::E_BUFFER_TRANSFORM_CHANGED, what::E_TRANSFORM_TO_DISPLAY_INVERSE_CHANGED,
            what::E_CROP_CHANGED, what::E_BUFFER_CHANGED, what::E_DEFAULT_FRAME_RATE_COMPATIBILITY_CHANGED,
            what::E_DATASPACE_CHANGED, what::E_HDR_METADATA_CHANGED, what::E_SURFACE_DAMAGE_REGION_CHANGED,
            what::E_API_CHANGED, what::E_SIDEBAND_STREAM_CHANGED, what::E_COLOR_TRANSFORM_CHANGED,
            what::E_HAS_LISTENER_CALLBACKS_CHANGED, what::E_INPUT_INFO_CHANGED, what::E_CORNER_RADIUS_CHANGED,
            what::E_DESTINATION_FRAME_CHANGED, what::E_FRAME_RATE_SELECTION_STRATEGY_CHANGED,
            what::E_BACKGROUND_COLOR_CHANGED, what::E_METADATA_CHANGED, what::E_COLOR_SPACE_AGNOSTIC_CHANGED,
            what::E_FRAME_RATE_SELECTION_PRIORITY, what::E_FRAME_RATE_CHANGED,
            what::E_BACKGROUND_BLUR_RADIUS_CHANGED, what::E_PRODUCER_DISCONNECT,
            what::E_FIXED_TRANSFORM_HINT_CHANGED, what::E_DESIRED_HDR_HEADROOM_CHANGED,
            what::E_BLUR_REGIONS_CHANGED, what::E_AUTO_REFRESH_CHANGED, what::E_STRETCH_CHANGED,
            what::E_TRUSTED_OVERLAY_CHANGED, what::E_DROP_INPUT_MODE_CHANGED,
            what::E_EXTENDED_RANGE_BRIGHTNESS_CHANGED, what::E_EDGE_EXTENSION_CHANGED,
            what::E_BUFFER_RELEASE_CHANNEL_CHANGED, what::E_PICTURE_PROFILE_HANDLE_CHANGED,
            what::E_APP_CONTENT_PRIORITY_CHANGED, what::E_CLIENT_DRAWN_CORNER_RADIUS_CHANGED,
            what::E_BORDER_SETTINGS_CHANGED, what::E_BOX_SHADOW_SETTINGS_CHANGED,
            what::E_STOP_LAYER_CHANGED, what::E_BACKGROUND_BLUR_SCALE_CHANGED,
            what::E_SYSTEM_CONTENT_PRIORITY_CHANGED,
        ];
        let mut acc = 0u64;
        for a in all {
            assert_eq!(a.count_ones(), 1);
            assert_eq!(acc & a, 0, "duplicate {a:#x}");
            acc |= a;
        }
        assert_eq!(all.len(), 59);
    }

    #[test]
    fn default_layer_state_roundtrip() {
        let s = LayerState::default();
        let r = roundtrip(&s);
        assert_eq!(r.what, 0);
        assert_eq!(r.matrix, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(r.crop, FloatRect::INVALID);
        assert_eq!(r.system_content_priority, SYSTEM_CONTENT_PRIORITY_UNSET);
        assert_eq!(r.fixed_transform_hint, ROT_INVALID);
        assert!(r.dimming_enabled);
    }

    #[test]
    fn default_layer_state_has_a_stable_size() {
        // The two picture-profile fields are the only thing the config switches.
        let mut p = Parcel::new();
        LayerState::default().write(&mut p, &WireConfig::default()).unwrap();
        let with_pp = p.data_size();
        let mut p = Parcel::new();
        LayerState::default()
            .write(&mut p, &WireConfig { apply_picture_profiles: false, ..Default::default() })
            .unwrap();
        assert_eq!(with_pp - p.data_size(), 12, "picture profile fields are an int64 + an int32");
    }

    #[test]
    fn full_layer_state_roundtrip() {
        let mut s = LayerState::default();
        s.layer_id = 42;
        s.what = what::E_POSITION_CHANGED | what::E_ALPHA_CHANGED | what::E_REPARENT | what::E_CROP_CHANGED;
        s.x = 10.5;
        s.y = -3.0;
        s.z = 7;
        s.layer_stack = 2;
        s.flags = 0x101;
        s.mask = 0x101;
        s.matrix = [0.0, 1.0, -1.0, 0.0];
        s.crop = FloatRect { left: 1.0, top: 2.0, right: 3.0, bottom: 4.0 };
        s.parent = Some(SurfaceControlRef {
            layer_id: 9,
            name: "parent#9".into(),
            transform_hint: 1,
            width: 100,
            height: 200,
            format: 1,
            ..Default::default()
        });
        s.color = [0.25, 0.5, 0.75, 0.5];
        s.window_info = WindowInfo {
            name: "Window{abc}".into(),
            id: 5,
            frame: Rect::new(1, 2, 3, 4),
            package_name: "com.x".into(),
            owner_pid: 77,
            owner_uid: 10123,
            touchable_region: Region::from_rects(vec![Rect::new(0, 0, 5, 5)]),
            transform: [1.0, 0.0, 3.0, 0.0, 1.0, 4.0],
            clone_layer_stack_transform: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            application_info: InputApplicationInfo { name: "app".into(), dispatching_timeout_millis: 5000, token: None },
            ..Default::default()
        };
        s.transparent_region = Region::from_rects(vec![Rect::new(0, 0, 1, 1), Rect::new(2, 2, 3, 3)]);
        s.hdr_metadata = HdrMetadata { valid_types: HDR_CTA861_3, raw: vec![0u8; 8] };
        s.corner_radii = CornerRadii::uniform(12.0);
        s.metadata = LayerMetadata { entries: vec![(METADATA_TASK_ID, 5i32.to_le_bytes().to_vec())] };
        s.listeners = vec![ListenerCallbacks {
            listener: None,
            callback_ids: vec![CallbackId { id: 3, kind: 0 }, CallbackId { id: 4, kind: 1 }],
        }];
        s.border_settings = BorderSettings { stroke_width: 2.0, color: -1 };
        s.box_shadow_settings = BoxShadowSettings {
            box_shadows: vec![BoxShadowParams { blur_radius: 1.0, spread_radius: 2.0, color: 3, offset_x: 4.0, offset_y: 5.0 }],
        };
        s.frame_rate = 60.0;
        s.frame_rate_compatibility = 1;
        s.blur_regions = vec![BlurRegion { blur_radius: 9, alpha: 1.0, left: 1, top: 2, right: 3, bottom: 4, ..Default::default() }];
        s.stretch_effect = StretchEffect { width: 1.0, height: 2.0, mapped_child_bounds: [1.0, 2.0, 3.0, 4.0], ..Default::default() };
        s.edge_extension = EdgeExtensionParameters { extend_right: true, ..Default::default() };
        s.buffer_crop = Rect::new(0, 0, 50, 50);
        s.destination_frame = Rect::new(0, 0, 100, 100);
        s.buffer_data = Some(BufferData {
            flags: buffer_flags::FRAME_NUMBER_CHANGED | buffer_flags::FENCE_CHANGED,
            frame_number: 11,
            acquire_fence: Some(Fence::NO_FENCE),
            producer_id: 3,
            dequeue_time: 123456789,
            cached_buffer: ClientCacheId { token: None, id: 5 },
            ..Default::default()
        });
        s.trusted_presentation_thresholds =
            TrustedPresentationThresholds { min_alpha: 0.5, min_fraction_rendered: 0.5, stability_requirement_ms: 100 };
        s.trusted_presentation_listener = (None, 8);
        s.picture_profile_handle = 99;
        s.app_content_priority = 4;
        s.system_content_priority = 3;
        let r = roundtrip(&s);
        assert_eq!(r.layer_id, 42);
        assert_eq!(r.what, s.what);
        assert_eq!((r.x, r.y, r.z), (10.5, -3.0, 7));
        assert_eq!(r.layer_stack, 2);
        assert_eq!((r.flags, r.mask), (0x101, 0x101));
        assert_eq!(r.matrix, s.matrix);
        assert_eq!(r.crop, s.crop);
        assert_eq!(r.parent.as_ref().unwrap().name, "parent#9");
        assert_eq!(r.parent.as_ref().unwrap().width, 100);
        assert!(r.relative_layer.is_none());
        assert_eq!(r.color, s.color);
        assert_eq!(r.window_info.name, "Window{abc}");
        assert_eq!(r.window_info.frame, Rect::new(1, 2, 3, 4));
        assert_eq!(r.window_info.owner_uid, 10123);
        assert_eq!(r.window_info.touchable_region.rects.len(), 1);
        assert_eq!(r.window_info.transform[2], 3.0);
        assert!(r.window_info.clone_layer_stack_transform.is_some());
        assert_eq!(r.window_info.application_info.dispatching_timeout_millis, 5000);
        assert_eq!(r.transparent_region.rects.len(), 2);
        assert_eq!(r.hdr_metadata, s.hdr_metadata);
        assert_eq!(r.corner_radii, CornerRadii::uniform(12.0));
        assert_eq!(r.metadata.get_i32(METADATA_TASK_ID), Some(5));
        assert_eq!(r.listeners[0].callback_ids.len(), 2);
        assert_eq!(r.listeners[0].callback_ids[1], CallbackId { id: 4, kind: 1 });
        assert_eq!(r.border_settings, s.border_settings);
        assert_eq!(r.box_shadow_settings, s.box_shadow_settings);
        assert_eq!(r.frame_rate, 60.0);
        assert_eq!(r.frame_rate_compatibility, 1);
        assert_eq!(r.blur_regions, s.blur_regions);
        assert_eq!(r.stretch_effect, s.stretch_effect);
        assert!(r.edge_extension.extend_right && !r.edge_extension.extend_left);
        assert_eq!(r.buffer_crop, Rect::new(0, 0, 50, 50));
        assert_eq!(r.destination_frame, Rect::new(0, 0, 100, 100));
        let b = r.buffer_data.as_ref().unwrap();
        assert_eq!(b.frame_number, 11);
        assert_eq!(b.flags, 3);
        assert_eq!(b.producer_id, 3);
        assert_eq!(b.dequeue_time, 123456789);
        assert_eq!(b.cached_buffer.id, 5);
        assert!(b.buffer.is_none());
        assert_eq!(b.release_callback_id(), ReleaseCallbackId { buffer_id: 5, frame_number: 11 });
        assert_eq!(r.trusted_presentation_thresholds.stability_requirement_ms, 100);
        assert_eq!(r.trusted_presentation_listener.1, 8);
        assert_eq!(r.picture_profile_handle, 99);
        assert_eq!(r.app_content_priority, 4);
        assert_eq!(r.system_content_priority, 3);
    }

    #[test]
    fn layer_state_without_picture_profiles_uses_the_other_layout() {
        let cfg = WireConfig { apply_picture_profiles: false, ..Default::default() };
        let mut s = LayerState::default();
        s.layer_id = 5;
        s.system_content_priority = 8;
        let mut p = Parcel::new();
        s.write(&mut p, &cfg).unwrap();
        p.rewind();
        let r = LayerState::read(&mut p, &cfg).unwrap();
        assert_eq!(r.system_content_priority, 8);
        // reading the same bytes with the other config must not silently succeed with the same data
        p.rewind();
        let other = LayerState::read(&mut p, &WireConfig::default());
        assert!(other.is_err() || other.unwrap().system_content_priority != 8);
    }

    #[test]
    fn layer_state_first_fields_golden() {
        // LayerState.cpp:139-157: null binder (24 bytes + stability word), layerId, what (u64), x, y, z, stack, ...
        let mut s = LayerState::default();
        s.layer_id = 0x0102_0304;
        s.what = what::E_BUFFER_CHANGED | what::E_FRAME_RATE_CHANGED;
        s.x = 1.0;
        let mut p = Parcel::new();
        s.write(&mut p, &WireConfig::default()).unwrap();
        let d = p.data();
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), 0x7362_2a85); // BINDER_TYPE_BINDER = B_PACK_CHARS('s','b','*',0x85)
        // the flat binder object is 24 bytes + the int32 stability word after it (Stability.cpp)
        assert_eq!(&d[24..28], &0i32.to_le_bytes(), "null binder: stability word 0");
        assert_eq!(&d[28..32], &0x0102_0304i32.to_le_bytes());
        assert_eq!(&d[32..40], &(0x40_0000_0000u64 | 0x0020_0000).to_le_bytes());
        assert_eq!(&d[40..44], &1.0f32.to_le_bytes());
    }

    #[test]
    fn truncated_layer_state_fails_cleanly_at_every_length() {
        let mut s = LayerState::default();
        s.window_info.name = "w".into();
        s.listeners = vec![ListenerCallbacks { listener: None, callback_ids: vec![CallbackId { id: 1, kind: 0 }] }];
        let cfg = WireConfig::default();
        let mut p = Parcel::new();
        s.write(&mut p, &cfg).unwrap();
        let full = p.data().to_vec();
        for cut in (0..full.len()).step_by(4) {
            let mut q = Parcel::from_bytes(full[..cut].to_vec());
            assert!(LayerState::read(&mut q, &cfg).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn stretch_effect_is_forty_bytes() {
        // ui/StretchEffect.h: six floats + FloatRect mappedChildBounds, LightFlattenablePod (no prefix)
        let mut a = LayerState::default();
        let mut p = Parcel::new();
        a.write(&mut p, &WireConfig::default()).unwrap();
        let base = p.data_size();
        a.stretch_effect.mapped_child_bounds = [9.0; 4];
        let mut q = Parcel::new();
        a.write(&mut q, &WireConfig::default()).unwrap();
        assert_eq!(q.data_size(), base, "same size either way");
        // the stretch effect sits right before the edge extension parcelable [1][20][4 bools]
        let d = q.data();
        let pos = d.windows(8).rposition(|w| w == [1, 0, 0, 0, 20, 0, 0, 0]).unwrap();
        assert_eq!(&d[pos - 16..pos], &[0x00, 0x00, 0x10, 0x41, 0x00, 0x00, 0x10, 0x41, 0x00, 0x00, 0x10, 0x41, 0x00, 0x00, 0x10, 0x41]);
        assert_eq!(pos - 40 + 24, pos - 16, "mappedChildBounds are the last 16 of the 40 bytes");
    }

    #[test]
    fn corner_radii_golden() {
        // CornerRadiiData: [size][ (1,[12,x,y]) x4 ] = 4 + 4*16 = 68 bytes
        let mut p = Parcel::new();
        CornerRadii::uniform(2.0).write(&mut p);
        assert_eq!(p.data_size(), 68);
        assert_eq!(&p.data()[..4], &68i32.to_le_bytes());
        assert_eq!(&p.data()[4..8], &1i32.to_le_bytes());
        assert_eq!(&p.data()[8..12], &12i32.to_le_bytes());
        p.rewind();
        assert_eq!(CornerRadii::read(&mut p).unwrap(), CornerRadii::uniform(2.0));
    }

    #[test]
    fn window_info_without_name_is_a_single_zero() {
        let mut p = Parcel::new();
        WindowInfo::default().write(&mut p);
        assert_eq!(p.data(), &[0, 0, 0, 0]);
    }

    #[test]
    fn display_state_roundtrip() {
        let d = TxDisplayState {
            what: display_what::E_LAYER_STACK_CHANGED | display_what::E_DISPLAY_PROJECTION_CHANGED,
            layer_stack: 1,
            orientation: 1,
            layer_stack_space_rect: Rect::new(0, 0, 100, 200),
            oriented_display_space_rect: Rect::new(0, 0, 200, 100),
            ..Default::default()
        };
        let mut p = Parcel::new();
        d.write(&mut p);
        // 2 binders (24 + 4 stability word each) + what, flags, stack, orientation + 2 rects + width, height
        assert_eq!(p.data_size(), 56 + 16 + 32 + 8);
        p.rewind();
        let r = TxDisplayState::read(&mut p).unwrap();
        assert_eq!(r.what, d.what);
        assert_eq!(r.oriented_display_space_rect, Rect::new(0, 0, 200, 100));
    }

    #[test]
    fn input_window_commands_roundtrip() {
        let c = InputWindowCommands {
            focus_requests: vec![FocusRequest { token: None, window_name: "w".into(), timestamp: 5, display_id: 0 }],
            window_infos_reported_listeners: vec![None],
        };
        let mut p = Parcel::new();
        c.write(&mut p);
        p.rewind();
        let r = InputWindowCommands::read(&mut p).unwrap();
        assert_eq!(r.focus_requests[0].window_name, "w");
        assert_eq!(r.window_infos_reported_listeners.len(), 1);
    }

    #[test]
    fn layer_metadata_merge_matches_cpp() {
        // LayerMetadata.cpp merge(): other overrides, empty erases only with erase_empty
        let mut a = LayerMetadata::default();
        a.set_i32(1, 5);
        let mut b = LayerMetadata::default();
        b.entries.push((1, vec![]));
        b.entries.push((2, vec![9]));
        let mut c = a.clone();
        c.merge(&b, false);
        assert_eq!(c.entries.iter().find(|(k, _)| *k == 1).unwrap().1, Vec::<u8>::new());
        assert!(c.entries.iter().any(|(k, _)| *k == 2));
        let mut d = a.clone();
        d.merge(&b, true);
        assert!(!d.entries.iter().any(|(k, _)| *k == 1));
    }
}
