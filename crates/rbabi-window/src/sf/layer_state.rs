//! `layer_state_t` / `ComposerState` / `DisplayState`: what a SurfaceFlinger `Transaction`
//! carries per layer and per display. Source: frameworks/native/libs/gui/LayerState.cpp
//! `layer_state_t::write` (line 106) / `read` (265), `DisplayState::write` (395);
//! frameworks/native/libs/gui/include/gui/LayerState.h for the `what` bits and flags.
//!
//! `write` always emits **every** field regardless of `what`; `what` only tells SurfaceFlinger which
//! of them to apply. A WM therefore builds a [`LayerState`] with `LayerState::new(handle)`, sets the
//! fields it wants and ORs the matching `what::*` bit (the setters below do both).
//!
//! The one build-time gate on the layout is `COM_ANDROID_GRAPHICS_LIBGUI_FLAGS_APPLY_PICTURE_PROFILES`
//! (libs/gui/libgui_flags.aconfig:5, `is_fixed_read_only`): two extra fields before `luts`.
//! ENABLED in the 36.1 image (`com.android.graphics.libgui.flags.apply_picture_profiles`,
//! READ_ONLY, decoded from /system/etc/aconfig_flags.pb); see [`LayerStateFlags`].

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, SpIBinder};

use super::types::*;
use super::window_info::WindowInfo;
use crate::geometry::Rect;
use crate::surface::NativeSurfaceControl;

/// Build-time aconfig values that change the `layer_state_t` parcel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerStateFlags {
    /// `com.android.graphics.libgui.flags.apply_picture_profiles`: adds `int64 pictureProfileId`
    /// and `int32 appContentPriority` before `luts`. ENABLED in the 36.1 image (aconfig_flags.pb).
    pub apply_picture_profiles: bool,
}

impl LayerStateFlags {
    pub const RELEASE: LayerStateFlags = LayerStateFlags { apply_picture_profiles: true };
}

/// `layer_state_t::what` change bits (LayerState.h:147).
pub mod what {
    pub const POSITION: u64 = 0x1;
    pub const LAYER: u64 = 0x2;
    pub const TRUSTED_PRESENTATION_INFO: u64 = 0x4;
    pub const ALPHA: u64 = 0x8;
    pub const MATRIX: u64 = 0x10;
    pub const TRANSPARENT_REGION: u64 = 0x20;
    pub const FLAGS: u64 = 0x40;
    pub const LAYER_STACK: u64 = 0x80;
    pub const FLUSH_JANK_DATA: u64 = 0x100;
    pub const CACHING_HINT: u64 = 0x200;
    pub const DIMMING_ENABLED: u64 = 0x400;
    pub const SHADOW_RADIUS: u64 = 0x800;
    pub const LUTS: u64 = 0x1000;
    pub const BUFFER_CROP: u64 = 0x2000;
    pub const RELATIVE_LAYER: u64 = 0x4000;
    pub const REPARENT: u64 = 0x8000;
    pub const COLOR: u64 = 0x10000;
    pub const FRAME_RATE_CATEGORY: u64 = 0x20000;
    pub const BUFFER_TRANSFORM: u64 = 0x40000;
    pub const TRANSFORM_TO_DISPLAY_INVERSE: u64 = 0x80000;
    pub const CROP: u64 = 0x10_0000;
    pub const BUFFER: u64 = 0x20_0000;
    pub const DEFAULT_FRAME_RATE_COMPATIBILITY: u64 = 0x40_0000;
    pub const DATASPACE: u64 = 0x80_0000;
    pub const HDR_METADATA: u64 = 0x100_0000;
    pub const SURFACE_DAMAGE_REGION: u64 = 0x200_0000;
    pub const API: u64 = 0x400_0000;
    pub const SIDEBAND_STREAM: u64 = 0x800_0000;
    pub const COLOR_TRANSFORM: u64 = 0x1000_0000;
    pub const HAS_LISTENER_CALLBACKS: u64 = 0x2000_0000;
    pub const INPUT_INFO: u64 = 0x4000_0000;
    pub const CORNER_RADIUS: u64 = 0x8000_0000;
    pub const DESTINATION_FRAME: u64 = 0x1_0000_0000;
    pub const FRAME_RATE_SELECTION_STRATEGY: u64 = 0x2_0000_0000;
    pub const BACKGROUND_COLOR: u64 = 0x4_0000_0000;
    pub const METADATA: u64 = 0x8_0000_0000;
    pub const COLOR_SPACE_AGNOSTIC: u64 = 0x10_0000_0000;
    pub const FRAME_RATE_SELECTION_PRIORITY: u64 = 0x20_0000_0000;
    pub const FRAME_RATE: u64 = 0x40_0000_0000;
    pub const BACKGROUND_BLUR_RADIUS: u64 = 0x80_0000_0000;
    pub const PRODUCER_DISCONNECT: u64 = 0x100_0000_0000;
    pub const FIXED_TRANSFORM_HINT: u64 = 0x200_0000_0000;
    pub const DESIRED_HDR_HEADROOM: u64 = 0x400_0000_0000;
    pub const BLUR_REGIONS: u64 = 0x800_0000_0000;
    pub const AUTO_REFRESH: u64 = 0x1000_0000_0000;
    pub const STRETCH: u64 = 0x2000_0000_0000;
    pub const TRUSTED_OVERLAY: u64 = 0x4000_0000_0000;
    pub const DROP_INPUT_MODE: u64 = 0x8000_0000_0000;
    pub const EXTENDED_RANGE_BRIGHTNESS: u64 = 0x1_0000_0000_0000;
    pub const EDGE_EXTENSION: u64 = 0x2_0000_0000_0000;
    pub const BUFFER_RELEASE_CHANNEL: u64 = 0x4_0000_0000_0000;
    pub const PICTURE_PROFILE_HANDLE: u64 = 0x8_0000_0000_0000;
    pub const APP_CONTENT_PRIORITY: u64 = 0x10_0000_0000_0000;
    pub const CLIENT_DRAWN_CORNER_RADIUS: u64 = 0x20_0000_0000_0000;
    pub const BORDER_SETTINGS: u64 = 0x40_0000_0000_0000;
    pub const BOX_SHADOW_SETTINGS: u64 = 0x80_0000_0000_0000;
    pub const STOP_LAYER: u64 = 0x100_0000_0000_0000;
    pub const BACKGROUND_BLUR_SCALE: u64 = 0x200_0000_0000_0000;
    pub const SYSTEM_CONTENT_PRIORITY: u64 = 0x400_0000_0000_0000;
}

/// `layer_state_t::flags` / `mask` bits (LayerState.h:105; same values as `SurfaceControl.java`'s
/// `SURFACE_HIDDEN` ...).
pub mod layer_flags {
    pub const HIDDEN: u32 = 0x01;
    pub const OPAQUE: u32 = 0x02;
    pub const SKIP_SCREENSHOT: u32 = 0x40;
    pub const SECURE: u32 = 0x80;
    pub const ENABLE_BACKPRESSURE: u32 = 0x100;
    pub const IS_DISPLAY_DECORATION: u32 = 0x200;
    pub const IGNORE_DESTINATION_FRAME: u32 = 0x400;
    pub const IS_REFRESH_RATE_INDICATOR: u32 = 0x800;
    pub const CAN_OCCLUDE_PRESENTATION: u32 = 0x1000;
    pub const RECOVERABLE_FROM_BUFFER_STUFFING: u32 = 0x2000;
}

/// `ISurfaceComposerClient.eFXSurface*` / creation flags (ISurfaceComposerClient.aidl).
pub mod create_flags {
    pub const HIDDEN: i32 = 0x4;
    pub const SKIP_SCREENSHOT: i32 = 0x40;
    pub const SECURE: i32 = 0x80;
    pub const NON_PREMULTIPLIED: i32 = 0x100;
    pub const OPAQUE: i32 = 0x400;
    pub const PROTECTED_BY_APP: i32 = 0x800;
    pub const PROTECTED_BY_DRM: i32 = 0x1000;
    pub const CURSOR_WINDOW: i32 = 0x2000;
    pub const NO_COLOR_FILL: i32 = 0x4000;
    pub const FX_SURFACE_BUFFER_QUEUE: i32 = 0;
    pub const FX_SURFACE_EFFECT: i32 = 0x20000;
    pub const FX_SURFACE_BUFFER_STATE: i32 = 0x40000;
    pub const FX_SURFACE_CONTAINER: i32 = 0x80000;
    pub const FX_SURFACE_MASK: i32 = 0xF0000;
}

#[derive(Debug, Clone, Copy, PartialEq)]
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

/// `layer_state_t`. Field names follow the C++ ones; order below is not the wire order (see
/// `write`).
#[derive(Debug)]
pub struct LayerState {
    /// The layer's handle binder (`SurfaceControl::getHandle()`), the key of the state.
    pub surface: Option<SpIBinder>,
    pub layer_id: i32,
    pub what: u64,
    pub x: f32,
    pub y: f32,
    pub z: i32,
    pub layer_stack: u32,
    pub flags: u32,
    pub mask: u32,
    /// `matrix22_t`: `dsdx, dtdx, dtdy, dsdy`.
    pub matrix: [f32; 4],
    pub crop: FloatRect,
    pub relative_layer: Option<NativeSurfaceControl>,
    pub parent_for_child: Option<NativeSurfaceControl>,
    /// `half4 color` r,g,b,a (written as floats). `color.a` is the layer alpha (`setAlpha`).
    pub color: [f32; 4],
    pub window_info: WindowInfo,
    pub transparent_region: SfRegion,
    pub buffer_transform: u32,
    pub transform_to_display_inverse: bool,
    pub dataspace: u32,
    pub hdr_metadata: HdrMetadata,
    pub surface_damage_region: SfRegion,
    pub api: i32,
    /// `sidebandStream` (a `native_handle`) is not modelled: always written as "absent".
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
    pub edge_extension_parameters: EdgeExtensionParameters,
    pub buffer_crop: Rect,
    pub destination_frame: Rect,
    /// `TrustedOverlay`: `UNSET = 0, DISABLED = 1, ENABLED = 2`.
    pub trusted_overlay: i32,
    /// `DropInputMode`: `NONE = 0, ALL = 1, OBSCURED = 2`.
    pub drop_input_mode: u32,
    pub buffer_data: Option<BufferData>,
    pub trusted_presentation_thresholds: TrustedPresentationThresholds,
    /// `TrustedPresentationListener`: callback binder + id.
    pub trusted_presentation_listener: (Option<SpIBinder>, i32),
    pub current_hdr_sdr_ratio: f32,
    pub desired_hdr_sdr_ratio: f32,
    /// `CachingHint`: `Disabled = 0, Enabled = 1`.
    pub caching_hint: i32,
    pub buffer_release_channel: Option<ProducerEndpoint>,
    /// Only on the wire when `LayerStateFlags::apply_picture_profiles`.
    pub picture_profile_id: i64,
    pub app_content_priority: i32,
    pub luts: Option<DisplayLuts>,
    /// `ISystemContentPriorityConstants::Unset` = `INT_MAX`.
    pub system_content_priority: i32,
}

impl LayerState {
    pub const ROT_INVALID: u32 = 0x80;
    pub const SYSTEM_CONTENT_PRIORITY_UNSET: i32 = 0x7FFF_FFFF;

    /// `layer_state_t::layer_state_t()` (LayerState.cpp:61) for the layer `surface`.
    pub fn new(surface: SpIBinder, layer_id: i32) -> Self {
        let mut s = Self::empty();
        s.surface = Some(surface);
        s.layer_id = layer_id;
        s
    }

    /// The default-constructed state (no surface).
    pub fn empty() -> Self {
        let mut ct = [0f32; 16];
        for i in 0..4 {
            ct[i * 5] = 1.0;
        }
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
            crop: FloatRect::new(0.0, 0.0, -1.0, -1.0),
            relative_layer: None,
            parent_for_child: None,
            color: [0.0; 4],
            window_info: WindowInfo::default(),
            transparent_region: SfRegion::empty(),
            buffer_transform: 0,
            transform_to_display_inverse: false,
            dataspace: 0,
            hdr_metadata: HdrMetadata::default(),
            surface_damage_region: SfRegion::empty(),
            api: -1,
            color_transform: ct,
            corner_radii: CornerRadii::default(),
            client_drawn_corner_radii: CornerRadii::default(),
            client_drawn_corner_radius_crop: FloatRect::new(0.0, 0.0, 0.0, 0.0),
            background_blur_radius: 0,
            background_blur_scale: 1.0,
            metadata: LayerMetadata::default(),
            bg_color: [0.0; 4],
            bg_color_dataspace: 0,
            color_space_agnostic: false,
            listeners: vec![],
            shadow_radius: 0.0,
            border_settings: BorderSettings::default(),
            box_shadow_settings: BoxShadowSettings::default(),
            frame_rate_selection_priority: -1,
            frame_rate: 0.0,
            frame_rate_compatibility: 0,
            change_frame_rate_strategy: 0,
            default_frame_rate_compatibility: 0,
            frame_rate_category: 0,
            frame_rate_category_smooth_switch_only: false,
            frame_rate_selection_strategy: 0,
            fixed_transform_hint: Self::ROT_INVALID,
            auto_refresh: false,
            // not initialised by the C++ constructor; SurfaceFlinger's Layer defaults to true
            dimming_enabled: true,
            blur_regions: vec![],
            stretch_effect: StretchEffect::default(),
            edge_extension_parameters: EdgeExtensionParameters::default(),
            buffer_crop: Rect::new(-1, -1, -1, -1),
            destination_frame: Rect::new(-1, -1, -1, -1),
            trusted_overlay: 0,
            drop_input_mode: 0,
            buffer_data: None,
            trusted_presentation_thresholds: TrustedPresentationThresholds::default(),
            trusted_presentation_listener: (None, -1),
            current_hdr_sdr_ratio: 1.0,
            desired_hdr_sdr_ratio: 1.0,
            caching_hint: 1,
            buffer_release_channel: None,
            picture_profile_id: 0,
            app_content_priority: 0,
            luts: None,
            system_content_priority: Self::SYSTEM_CONTENT_PRIORITY_UNSET,
        }
    }

    // --- setters mirroring `SurfaceComposerClient::Transaction` (SurfaceComposerClient.cpp) -----

    /// `Transaction::setPosition` -> `ePositionChanged`.
    pub fn set_position(&mut self, x: f32, y: f32) -> &mut Self {
        self.what |= what::POSITION;
        self.x = x;
        self.y = y;
        self
    }
    /// `Transaction::setLayer` -> `eLayerChanged` (and clears a relative-layer parent).
    pub fn set_layer(&mut self, z: i32) -> &mut Self {
        self.what = (self.what | what::LAYER) & !what::RELATIVE_LAYER;
        self.z = z;
        self
    }
    /// `Transaction::setRelativeLayer`.
    pub fn set_relative_layer(&mut self, to: NativeSurfaceControl, z: i32) -> &mut Self {
        self.what = (self.what | what::RELATIVE_LAYER) & !what::LAYER;
        self.relative_layer = Some(to);
        self.z = z;
        self
    }
    /// `Transaction::setFlags(flags, mask)` -> `eFlagsChanged`.
    pub fn set_flags(&mut self, flags: u32, mask: u32) -> &mut Self {
        self.what |= what::FLAGS;
        self.flags = (self.flags & !mask) | (flags & mask);
        self.mask |= mask;
        self
    }
    /// `Transaction::hide` / `show`.
    pub fn set_hidden(&mut self, hidden: bool) -> &mut Self {
        self.set_flags(if hidden { layer_flags::HIDDEN } else { 0 }, layer_flags::HIDDEN)
    }
    /// `Transaction::setAlpha` -> `eAlphaChanged` (alpha lives in `color.a`).
    pub fn set_alpha(&mut self, alpha: f32) -> &mut Self {
        self.what |= what::ALPHA;
        self.color[3] = alpha;
        self
    }
    /// `Transaction::setMatrix` -> `eMatrixChanged`.
    pub fn set_matrix(&mut self, dsdx: f32, dtdx: f32, dtdy: f32, dsdy: f32) -> &mut Self {
        self.what |= what::MATRIX;
        self.matrix = [dsdx, dtdx, dtdy, dsdy];
        self
    }
    /// `Transaction::setCrop` -> `eCropChanged`.
    pub fn set_crop(&mut self, r: FloatRect) -> &mut Self {
        self.what |= what::CROP;
        self.crop = r;
        self
    }
    /// `Transaction::setLayerStack` -> `eLayerStackChanged`.
    pub fn set_layer_stack(&mut self, id: u32) -> &mut Self {
        self.what |= what::LAYER_STACK;
        self.layer_stack = id;
        self
    }
    /// `Transaction::reparent` -> `eReparent` (`None` = no parent: detach).
    pub fn reparent(&mut self, parent: Option<NativeSurfaceControl>) -> &mut Self {
        self.what |= what::REPARENT;
        self.parent_for_child = parent;
        self
    }
    /// `Transaction::setInputWindowInfo` -> `eInputInfoChanged`.
    pub fn set_input_window_info(&mut self, info: WindowInfo) -> &mut Self {
        self.what |= what::INPUT_INFO;
        self.window_info = info;
        self
    }

    // --- wire --------------------------------------------------------------------------------------

    fn write_native_sc(p: &mut Parcel, sc: &Option<NativeSurfaceControl>) {
        // SurfaceControl::writeNullableToParcel: bool + C++ SurfaceControl::writeToParcel
        match sc {
            None => p.write_bool(false),
            Some(n) => {
                p.write_bool(true);
                p.write_strong_binder(n.client.as_ref());
                p.write_strong_binder(n.handle.as_ref());
                p.write_i32(n.layer_id);
                p.write_str16(&n.name);
                p.write_u32(n.transform_hint);
                p.write_u32(n.width);
                p.write_u32(n.height);
                p.write_u32(n.format);
            }
        }
    }
    fn read_native_sc(p: &mut Parcel) -> PResult<Option<NativeSurfaceControl>> {
        if !p.read_bool()? {
            return Ok(None);
        }
        Ok(Some(NativeSurfaceControl {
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

    /// `layer_state_t::write`.
    pub fn write(&self, p: &mut Parcel, f: &LayerStateFlags) {
        p.write_strong_binder(self.surface.as_ref());
        p.write_i32(self.layer_id);
        p.write_u64(self.what);
        p.write_f32(self.x);
        p.write_f32(self.y);
        p.write_i32(self.z);
        p.write_u32(self.layer_stack);
        p.write_u32(self.flags);
        p.write_u32(self.mask);
        for m in self.matrix {
            p.write_f32(m);
        }
        self.crop.write_tlbr(p);
        Self::write_native_sc(p, &self.relative_layer);
        Self::write_native_sc(p, &self.parent_for_child);
        for c in self.color {
            p.write_f32(c);
        }
        self.window_info.write(p);
        self.transparent_region.write(p);
        p.write_u32(self.buffer_transform);
        p.write_bool(self.transform_to_display_inverse);
        p.write_u32(self.dataspace);
        self.hdr_metadata.write(p);
        self.surface_damage_region.write(p);
        p.write_i32(self.api);
        p.write_bool(false); // sidebandStream
        for c in self.color_transform {
            p.write_f32(c);
        }
        self.corner_radii.write(p);
        self.client_drawn_corner_radii.write(p);
        self.client_drawn_corner_radius_crop.write_tlbr(p);
        p.write_u32(self.background_blur_radius);
        p.write_f32(self.background_blur_scale);
        p.write_i32(1); // writeParcelable(metadata)
        self.metadata.write(p);
        for c in self.bg_color {
            p.write_f32(c);
        }
        p.write_u32(self.bg_color_dataspace);
        p.write_bool(self.color_space_agnostic);
        p.write_i32(self.listeners.len() as i32);
        for l in &self.listeners {
            p.write_strong_binder(l.listener.as_ref());
            write_callback_ids(p, &l.callback_ids);
        }
        p.write_f32(self.shadow_radius);
        p.write_i32(1);
        self.border_settings.write(p);
        p.write_i32(1);
        self.box_shadow_settings.write(p);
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
        self.stretch_effect.write(p);
        p.write_i32(1);
        self.edge_extension_parameters.write(p);
        write_ui_rect(p, &self.buffer_crop);
        write_ui_rect(p, &self.destination_frame);
        p.write_i32(self.trusted_overlay);
        p.write_u32(self.drop_input_mode);
        match &self.buffer_data {
            None => p.write_bool(false),
            Some(b) => {
                p.write_bool(true);
                p.write_i32(1);
                b.write(p);
            }
        }
        p.write_i32(1);
        self.trusted_presentation_thresholds.write(p);
        p.write_i32(1);
        p.write_strong_binder(self.trusted_presentation_listener.0.as_ref());
        p.write_i32(self.trusted_presentation_listener.1);
        p.write_f32(self.current_hdr_sdr_ratio);
        p.write_f32(self.desired_hdr_sdr_ratio);
        p.write_i32(self.caching_hint);
        match &self.buffer_release_channel {
            None => p.write_bool(false),
            Some(e) => {
                p.write_bool(true);
                p.write_i32(1);
                e.write(p);
            }
        }
        if f.apply_picture_profiles {
            p.write_i64(self.picture_profile_id);
            p.write_i32(self.app_content_priority);
        }
        match &self.luts {
            None => p.write_bool(false),
            Some(l) => {
                p.write_bool(true);
                p.write_i32(1);
                l.write(p);
            }
        }
        p.write_i32(self.system_content_priority);
    }

    /// `layer_state_t::read`.
    pub fn read(p: &mut Parcel, f: &LayerStateFlags) -> PResult<Self> {
        let mut s = LayerState::empty();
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
        s.relative_layer = Self::read_native_sc(p)?;
        s.parent_for_child = Self::read_native_sc(p)?;
        for c in &mut s.color {
            *c = p.read_f32()?;
        }
        s.window_info = WindowInfo::read(p)?;
        s.transparent_region = SfRegion::read(p)?;
        s.buffer_transform = p.read_u32()?;
        s.transform_to_display_inverse = p.read_bool()?;
        s.dataspace = p.read_u32()?;
        s.hdr_metadata = HdrMetadata::read(p)?;
        s.surface_damage_region = SfRegion::read(p)?;
        s.api = p.read_i32()?;
        if p.read_bool()? {
            // a sideband `native_handle` (Parcel::readNativeHandle): not modelled
            return Err(rbbinder::status::INVALID_OPERATION);
        }
        for c in &mut s.color_transform {
            *c = p.read_f32()?;
        }
        s.corner_radii = CornerRadii::read(p)?;
        s.client_drawn_corner_radii = CornerRadii::read(p)?;
        s.client_drawn_corner_radius_crop = FloatRect::read_tlbr(p)?;
        s.background_blur_radius = p.read_u32()?;
        s.background_blur_scale = p.read_f32()?;
        expect_marker(p)?;
        s.metadata = LayerMetadata::read(p)?;
        for c in &mut s.bg_color {
            *c = p.read_f32()?;
        }
        s.bg_color_dataspace = p.read_u32()?;
        s.color_space_agnostic = p.read_bool()?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 8 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            let listener = p.read_strong_binder()?;
            s.listeners.push(ListenerCallbacks { listener, callback_ids: read_callback_ids(p)? });
        }
        s.shadow_radius = p.read_f32()?;
        expect_marker(p)?;
        s.border_settings = BorderSettings::read(p)?;
        expect_marker(p)?;
        s.box_shadow_settings = BoxShadowSettings::read(p)?;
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
        let n = read_count(p, 40)?;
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
        s.stretch_effect = StretchEffect::read(p)?;
        expect_marker(p)?;
        s.edge_extension_parameters = EdgeExtensionParameters::read(p)?;
        s.buffer_crop = read_ui_rect(p)?;
        s.destination_frame = read_ui_rect(p)?;
        s.trusted_overlay = p.read_i32()?;
        s.drop_input_mode = p.read_u32()?;
        if p.read_bool()? {
            expect_marker(p)?;
            s.buffer_data = Some(BufferData::read(p)?);
        }
        expect_marker(p)?;
        s.trusted_presentation_thresholds = TrustedPresentationThresholds::read(p)?;
        expect_marker(p)?;
        s.trusted_presentation_listener = (p.read_strong_binder()?, p.read_i32()?);
        s.current_hdr_sdr_ratio = p.read_f32()?;
        s.desired_hdr_sdr_ratio = p.read_f32()?;
        s.caching_hint = p.read_i32()?;
        if p.read_bool()? {
            expect_marker(p)?;
            s.buffer_release_channel = Some(ProducerEndpoint::read(p)?);
        }
        if f.apply_picture_profiles {
            s.picture_profile_id = p.read_i64()?;
            s.app_content_priority = p.read_i32()?;
        }
        if p.read_bool()? {
            expect_marker(p)?;
            s.luts = Some(DisplayLuts::read(p)?);
        }
        s.system_content_priority = p.read_i32()?;
        Ok(s)
    }
}

fn expect_marker(p: &mut Parcel) -> PResult<()> {
    if p.read_i32()? == 1 { Ok(()) } else { Err(rbbinder::status::UNEXPECTED_NULL) }
}

/// `DisplayState` (the legacy hand-written struct of LayerState.h:540, *not* `android.gui.DisplayState`).
#[derive(Debug)]
pub struct DisplayStateChange {
    pub what: u32,
    pub flags: u32,
    /// The display token (`getPhysicalDisplayToken`/`createVirtualDisplay`).
    pub token: Option<SpIBinder>,
    pub layer_stack: u32,
    /// `ui::Rotation`: `ROTATION_0 = 0, 90 = 1, 180 = 2, 270 = 3`.
    pub orientation: u32,
    pub layer_stack_space_rect: Rect,
    pub oriented_display_space_rect: Rect,
    pub width: u32,
    pub height: u32,
    /// `IGraphicBufferProducer` binder (virtual displays), nullable.
    pub surface: Option<SpIBinder>,
}

impl DisplayStateChange {
    pub const SURFACE_CHANGED: u32 = 0x01;
    pub const LAYER_STACK_CHANGED: u32 = 0x02;
    pub const DISPLAY_PROJECTION_CHANGED: u32 = 0x04;
    pub const DISPLAY_SIZE_CHANGED: u32 = 0x08;
    pub const FLAGS_CHANGED: u32 = 0x10;

    /// `DisplayState(token, layerStack)`: `what = eAllChanged`, invalid rects (-1).
    pub fn new(token: SpIBinder, layer_stack: u32) -> Self {
        DisplayStateChange {
            what: u32::MAX,
            flags: 0,
            token: Some(token),
            layer_stack,
            orientation: 0,
            layer_stack_space_rect: Rect::new(-1, -1, -1, -1),
            oriented_display_space_rect: Rect::new(-1, -1, -1, -1),
            width: 0,
            height: 0,
            surface: None,
        }
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_strong_binder(self.token.as_ref());
        p.write_strong_binder(self.surface.as_ref());
        p.write_u32(self.what);
        p.write_u32(self.flags);
        p.write_u32(self.layer_stack);
        p.write_u32(self.orientation);
        write_ui_rect(p, &self.layer_stack_space_rect);
        write_ui_rect(p, &self.oriented_display_space_rect);
        p.write_u32(self.width);
        p.write_u32(self.height);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let token = p.read_strong_binder()?;
        let surface = p.read_strong_binder()?;
        Ok(DisplayStateChange {
            what: p.read_u32()?,
            flags: p.read_u32()?,
            token,
            layer_stack: p.read_u32()?,
            orientation: p.read_u32()?,
            layer_stack_space_rect: read_ui_rect(p)?,
            oriented_display_space_rect: read_ui_rect(p)?,
            width: p.read_u32()?,
            height: p.read_u32()?,
            surface,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::*;

    #[test]
    fn default_layer_state_has_a_fixed_size_and_roundtrips() {
        let ls = LayerState::new(test_binder("handle"), 5);
        let mut p = Parcel::new();
        ls.write(&mut p, &LayerStateFlags::RELEASE);
        let n = p.data_size();
        p.rewind();
        let b = LayerState::read(&mut p, &LayerStateFlags::RELEASE).unwrap();
        assert_eq!(p.data_position(), n, "reader consumed every byte");
        assert_eq!(b.layer_id, 5);
        assert_eq!(b.crop, FloatRect::new(0.0, 0.0, -1.0, -1.0));
        assert_eq!(b.system_content_priority, i32::MAX);
        assert!(b.window_info.name.is_empty());
        assert_eq!(b.buffer_crop, Rect::new(-1, -1, -1, -1));
        assert_eq!(b.color_transform[0], 1.0);
        // the picture-profile gate (ENABLED in the image) accounts for exactly 12 bytes
        let mut p2 = Parcel::new();
        ls.write(&mut p2, &LayerStateFlags { apply_picture_profiles: false });
        assert_eq!(p2.data_size(), n - 12);
    }

    #[test]
    fn head_of_the_wire_matches_write() {
        let mut ls = LayerState::new(test_binder("h"), 9);
        ls.set_position(10.0, 20.0).set_layer(3).set_hidden(true).set_alpha(0.5).set_layer_stack(2);
        assert_eq!(ls.what, what::POSITION | what::LAYER | what::FLAGS | what::ALPHA | what::LAYER_STACK);
        assert_eq!((ls.flags, ls.mask), (1, 1));
        let mut p = Parcel::new();
        ls.write(&mut p, &LayerStateFlags::RELEASE);
        let w = words(&p);
        let bw = binder_words();
        let f = |x: f32| x.to_bits() as i32;
        // LayerState.cpp:106: surface binder, layerId, what(u64), x, y, z, layerStack, flags, mask,
        // matrix(4), crop top,left,bottom,right, relative(bool 0), parent(bool 0), color rgba
        let head = &w[bw..];
        assert_eq!(head[0], 9);
        assert_eq!(&head[1..3], &[0x80 | 0x40 | 0x8 | 0x2 | 0x1, 0]);
        assert_eq!(&head[3..9], &[f(10.0), f(20.0), 3, 2, 1, 1]);
        assert_eq!(&head[9..13], &[f(1.0), 0, 0, f(1.0)]);
        assert_eq!(&head[13..17], &[f(0.0), f(0.0), f(-1.0), f(-1.0)]); // top, left, bottom, right
        assert_eq!(&head[17..19], &[0, 0]);
        assert_eq!(&head[19..23], &[f(0.0), f(0.0), f(0.0), f(0.5)]);
        assert_eq!(head[23], 0); // windowInfo: lone 0 (empty name)
        assert_eq!(&head[24..30], &[20, 1, 0, 0, 0, 0]); // transparentRegion: size 20, one empty rect
    }

    #[test]
    fn relayered_state_with_window_info_roundtrips() {
        let mut ls = LayerState::new(test_binder("h"), 1);
        let parent = NativeSurfaceControl {
            client: Some(test_binder("client")),
            handle: Some(test_binder("ph")),
            layer_id: 4,
            name: "parent".into(),
            transform_hint: 0,
            width: 0,
            height: 0,
            format: 0,
        };
        ls.reparent(Some(parent.clone()));
        ls.set_relative_layer(parent, -1);
        let mut wi = WindowInfo::default();
        wi.name = "w".into();
        wi.token = Some(test_binder("tok"));
        ls.set_input_window_info(wi);
        ls.listeners.push(ListenerCallbacks { listener: Some(test_binder("l")), callback_ids: vec![CallbackId { id: 3, type_: 0 }] });
        ls.metadata.set_i32(LayerMetadata::WINDOW_TYPE, 2);
        ls.blur_regions.push(BlurRegion { blur_radius: 10, corner_radius_tl: 1.0, corner_radius_tr: 1.0, corner_radius_bl: 1.0, corner_radius_br: 1.0, alpha: 1.0, left: 0, top: 0, right: 5, bottom: 5 });
        ls.buffer_data = Some(BufferData { frame_number: 7, ..Default::default() });
        let mut p = Parcel::new();
        ls.write(&mut p, &LayerStateFlags::RELEASE);
        let n = p.data_size();
        p.rewind();
        let b = LayerState::read(&mut p, &LayerStateFlags::RELEASE).unwrap();
        assert_eq!(p.data_position(), n);
        assert_eq!(b.parent_for_child.as_ref().unwrap().name, "parent");
        assert_eq!(b.relative_layer.as_ref().unwrap().layer_id, 4);
        assert_eq!(b.window_info.name, "w");
        assert_eq!(b.listeners[0].callback_ids, vec![CallbackId { id: 3, type_: 0 }]);
        assert_eq!(b.metadata.entries, vec![(2, 2i32.to_le_bytes().to_vec())]);
        assert_eq!(b.blur_regions.len(), 1);
        assert_eq!(b.buffer_data.unwrap().frame_number, 7);
        assert_ne!(b.what & what::RELATIVE_LAYER, 0);
        assert_eq!(b.what & what::LAYER, 0);
    }

    #[test]
    fn display_state_wire() {
        let mut d = DisplayStateChange::new(test_binder("display"), 0);
        d.what = DisplayStateChange::LAYER_STACK_CHANGED | DisplayStateChange::DISPLAY_PROJECTION_CHANGED;
        d.layer_stack = 3;
        d.layer_stack_space_rect = Rect::new(0, 0, 1080, 2340);
        d.oriented_display_space_rect = Rect::new(0, 0, 1080, 2340);
        let mut p = Parcel::new();
        d.write(&mut p);
        let w = words(&p);
        let bw = binder_words();
        let rest = &w[2 * bw..]; // token, surface(null)
        assert_eq!(rest, &[6, 0, 3, 0, 0, 0, 1080, 2340, 0, 0, 1080, 2340, 0, 0]);
        p.rewind();
        let b = DisplayStateChange::read(&mut p).unwrap();
        assert_eq!((b.what, b.layer_stack, b.width), (6, 3, 0));
        assert!(b.token.is_some() && b.surface.is_none());
    }
}
