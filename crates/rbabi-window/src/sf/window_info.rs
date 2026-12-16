//! `android::gui::WindowInfo` as `layer_state_t` carries it (`setInputWindowInfo`):
//! frameworks/native/libs/gui/WindowInfo.cpp `writeToParcel` / `readFromParcel`.
//!
//! A Rust server that dispatches input itself (no InputFlinger) never sets this: the field then
//! takes a single `int32 0` (`name.empty()` -> `writeInt32(0)`; WindowInfo.cpp:109).

use rbbinder::{PResult, Parcel, SpIBinder};

use super::types::*;
use crate::geometry::Rect;

/// `InputConfig` bits (frameworks/native/libs/input/android/os/InputConfig.aidl).
pub mod input_config {
    pub const DEFAULT: i32 = 0;
    pub const NO_INPUT_CHANNEL: i32 = 1 << 0;
    pub const NOT_VISIBLE: i32 = 1 << 1;
    pub const NOT_FOCUSABLE: i32 = 1 << 2;
    pub const NOT_TOUCHABLE: i32 = 1 << 3;
    pub const DUPLICATE_TOUCH_TO_WALLPAPER: i32 = 1 << 5;
    pub const IS_WALLPAPER: i32 = 1 << 6;
    pub const PAUSE_DISPATCHING: i32 = 1 << 7;
    pub const TRUSTED_OVERLAY: i32 = 1 << 8;
    pub const WATCH_OUTSIDE_TOUCH: i32 = 1 << 9;
    pub const SLIPPERY: i32 = 1 << 10;
    pub const DISABLE_USER_ACTIVITY: i32 = 1 << 11;
    pub const DROP_INPUT: i32 = 1 << 12;
    pub const DROP_INPUT_IF_OBSCURED: i32 = 1 << 13;
    pub const SPY: i32 = 1 << 14;
    pub const INTERCEPTS_STYLUS: i32 = 1 << 15;
    pub const CLONE: i32 = 1 << 16;
    pub const GLOBAL_STYLUS_BLOCKS_TOUCH: i32 = 1 << 17;
    pub const SENSITIVE_FOR_PRIVACY: i32 = 1 << 18;
    pub const DISPLAY_TOPOLOGY_AWARE: i32 = 1 << 19;
    pub const DO_NOT_PILFER: i32 = 1 << 20;
}

/// A 2x3 `ui::Transform` as WindowInfo writes it: `dsdx, dtdx, tx, dtdy, dsdy, ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    pub dsdx: f32,
    pub dtdx: f32,
    pub tx: f32,
    pub dtdy: f32,
    pub dsdy: f32,
    pub ty: f32,
}

impl Transform2D {
    pub const IDENTITY: Transform2D = Transform2D { dsdx: 1.0, dtdx: 0.0, tx: 0.0, dtdy: 0.0, dsdy: 1.0, ty: 0.0 };
    fn write(&self, p: &mut Parcel) {
        for f in [self.dsdx, self.dtdx, self.tx, self.dtdy, self.dsdy, self.ty] {
            p.write_f32(f);
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(Transform2D {
            dsdx: p.read_f32()?,
            dtdx: p.read_f32()?,
            tx: p.read_f32()?,
            dtdy: p.read_f32()?,
            dsdy: p.read_f32()?,
            ty: p.read_f32()?,
        })
    }
}

/// `gui::WindowInfo`. `name.is_empty()` means "no info" (serialised as a lone 0).
#[derive(Debug, Clone)]
pub struct WindowInfo {
    /// The window's input channel token (`InputChannel::getConnectionToken()`).
    pub token: Option<SpIBinder>,
    pub dispatching_timeout_ns: i64,
    pub id: i32,
    pub name: String,
    /// `layoutParamsFlags` (`WindowManager.LayoutParams.flags`).
    pub layout_params_flags: i32,
    /// `layoutParamsType`.
    pub layout_params_type: i32,
    pub frame: Rect,
    pub content_size: (i32, i32),
    pub surface_inset: i32,
    pub global_scale_factor: f32,
    pub alpha: f32,
    pub transform: Transform2D,
    /// `TouchOcclusionMode`: `BLOCK_UNTRUSTED = 0, USE_OPACITY = 1, ALLOW = 2`.
    pub touch_occlusion_mode: i32,
    pub owner_pid: i32,
    pub owner_uid: i32,
    pub package_name: String,
    pub input_config: i32,
    pub display_id: i32,
    pub application_info: InputApplicationInfo,
    pub touchable_region: SfRegion,
    pub replace_touchable_region_with_crop: bool,
    pub touchable_region_crop_handle: Option<SpIBinder>,
    pub window_token: Option<SpIBinder>,
    pub focus_transfer_target: Option<SpIBinder>,
    pub can_occlude_presentation: bool,
    pub clone_layer_stack_transform: Option<Transform2D>,
}

impl Default for WindowInfo {
    /// The default-constructed `WindowInfo`: empty name, 5 s timeout, identity transform,
    /// `globalScaleFactor = 1`, `alpha = 1`.
    fn default() -> Self {
        WindowInfo {
            token: None,
            dispatching_timeout_ns: 5_000_000_000,
            id: -1,
            name: String::new(),
            layout_params_flags: 0,
            layout_params_type: 0,
            frame: Rect::new(0, 0, 0, 0),
            content_size: (-1, -1),
            surface_inset: 0,
            global_scale_factor: 1.0,
            alpha: 1.0,
            transform: Transform2D::IDENTITY,
            touch_occlusion_mode: 0,
            owner_pid: -1,
            owner_uid: -1,
            package_name: String::new(),
            input_config: 0,
            display_id: -1, // ui::LogicalDisplayId::INVALID
            application_info: InputApplicationInfo::default(),
            touchable_region: SfRegion::empty(),
            replace_touchable_region_with_crop: false,
            touchable_region_crop_handle: None,
            window_token: None,
            focus_transfer_target: None,
            can_occlude_presentation: false,
            clone_layer_stack_transform: None,
        }
    }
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
        write_ui_rect(p, &self.frame);
        p.write_i32(self.content_size.0);
        p.write_i32(self.content_size.1);
        p.write_i32(self.surface_inset);
        p.write_f32(self.global_scale_factor);
        p.write_f32(self.alpha);
        self.transform.write(p);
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
            t.write(p);
        }
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let mut w = WindowInfo::default();
        if p.read_i32()? == 0 {
            return Ok(w);
        }
        w.token = p.read_strong_binder()?;
        w.dispatching_timeout_ns = p.read_i64()?;
        w.id = p.read_i32()?;
        w.name = p.read_str16()?;
        w.layout_params_flags = p.read_i32()?;
        w.layout_params_type = p.read_i32()?;
        w.frame = read_ui_rect(p)?;
        w.content_size = (p.read_i32()?, p.read_i32()?);
        w.surface_inset = p.read_i32()?;
        w.global_scale_factor = p.read_f32()?;
        w.alpha = p.read_f32()?;
        w.transform = Transform2D::read(p)?;
        w.touch_occlusion_mode = p.read_i32()?;
        w.owner_pid = p.read_i32()?;
        w.owner_uid = p.read_i32()?;
        w.package_name = p.read_str16()?;
        w.input_config = p.read_i32()?;
        w.display_id = p.read_i32()?;
        w.application_info = InputApplicationInfo::read(p)?;
        w.touchable_region = SfRegion::read(p)?;
        w.replace_touchable_region_with_crop = p.read_bool()?;
        w.touchable_region_crop_handle = p.read_strong_binder()?;
        w.window_token = p.read_strong_binder()?;
        w.focus_transfer_target = p.read_strong_binder()?;
        w.can_occlude_presentation = p.read_bool()?;
        if p.read_bool()? {
            w.clone_layer_stack_transform = Some(Transform2D::read(p)?);
        }
        Ok(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::*;

    #[test]
    fn empty_window_info_is_a_single_zero() {
        let mut p = Parcel::new();
        WindowInfo::default().write(&mut p);
        assert_eq!(words(&p), vec![0]);
        p.rewind();
        assert!(WindowInfo::read(&mut p).unwrap().name.is_empty());
    }

    #[test]
    fn full_window_info_roundtrip_and_prefix() {
        let tok = test_binder("InputToken");
        let mut w = WindowInfo::default();
        w.token = Some(tok.clone());
        w.name = "Main".into();
        w.id = 42;
        w.layout_params_type = 2;
        w.frame = Rect::new(0, 63, 1080, 2340);
        w.package_name = "com.example".into();
        w.owner_pid = 100;
        w.owner_uid = 10123;
        w.display_id = 0;
        w.touchable_region = SfRegion::from_rect(Rect::new(0, 63, 1080, 2340));
        w.input_config = input_config::SPY;
        w.clone_layer_stack_transform = Some(Transform2D { dsdx: 2.0, ..Transform2D::IDENTITY });
        let mut p = Parcel::new();
        w.write(&mut p);
        let ws = words(&p);
        let bw = binder_words();
        assert_eq!(ws[0], 1);
        // after the token: timeout (long), id, name String16
        assert_eq!(&ws[1 + bw..1 + bw + 2], &[0x2A05_F200u32 as i32, 1]); // 5e9 ns = 0x1_2A05_F200
        assert_eq!(ws[1 + bw + 2], 42);
        p.rewind();
        let b = WindowInfo::read(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert!(b.token.unwrap().ptr_eq(&tok));
        assert_eq!((b.name.as_str(), b.owner_uid, b.input_config), ("Main", 10123, input_config::SPY));
        assert_eq!(b.clone_layer_stack_transform.unwrap().dsdx, 2.0);
        assert_eq!(b.touchable_region, SfRegion::from_rect(Rect::new(0, 63, 1080, 2340)));
    }
}
