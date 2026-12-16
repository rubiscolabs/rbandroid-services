//! `android.view.DisplayInfo` and everything inside it (Android 16 QPR2): `Display.Mode`,
//! `Display.HdrCapabilities`, `DisplayAddress`, `DeviceProductInfo`, `FrameRateCategoryRate`,
//! `SurfaceControl.RefreshRateRange`, plus `OverlayProperties` (needed by
//! `IDisplayManager.getOverlaySupport`, which `DisplayManagerGlobal`'s constructor calls).
//!
//! Source of truth: frameworks/base/core/java/android/view/DisplayInfo.java `writeToParcel`
//! (line 636) / `readFromParcel` (553). Every field is unconditional in this version (no aconfig
//! gate on the wire). `Parcel.writeParcelable` writes the Java class name as a String16 before
//! the data (`Parcel.java:2875`), a SparseArray of parcelables goes through
//! `writeValue(VAL_PARCELABLE)` (type int 4, length prefix, class name, data).

use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::{BAD_TYPE, BAD_VALUE};
use rbbinder::{PResult, Parcel, Parcelable};

use crate::insets::{CutoutParcel, DisplayShape, RoundedCorners};
use crate::util::*;

pub const CLASS_DISPLAY_ADDRESS_PHYSICAL: &str = "android.view.DisplayAddress$Physical";
pub const CLASS_DISPLAY_ADDRESS_NETWORK: &str = "android.view.DisplayAddress$Network";
pub const CLASS_DEVICE_PRODUCT_INFO: &str = "android.hardware.display.DeviceProductInfo";
pub const CLASS_MANUFACTURE_DATE: &str = "android.hardware.display.DeviceProductInfo$ManufactureDate";
pub const CLASS_FRAME_RATE_CATEGORY_RATE: &str = "android.view.FrameRateCategoryRate";
pub const CLASS_HDR_CAPABILITIES: &str = "android.view.Display$HdrCapabilities";
pub const CLASS_REFRESH_RATE_RANGE: &str = "android.view.SurfaceControl$RefreshRateRange";

/// `android.view.DisplayAddress` (DisplayAddress.java): `Physical` writes one long
/// (`physicalDisplayId`, whose low 8 bits are the port), `Network` writes a String16 (MAC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayAddress {
    Physical(i64),
    Network(String),
}

impl DisplayAddress {
    pub fn class_name(&self) -> &'static str {
        match self {
            DisplayAddress::Physical(_) => CLASS_DISPLAY_ADDRESS_PHYSICAL,
            DisplayAddress::Network(_) => CLASS_DISPLAY_ADDRESS_NETWORK,
        }
    }
    fn write_body(&self, p: &mut Parcel) {
        match self {
            DisplayAddress::Physical(id) => p.write_i64(*id),
            DisplayAddress::Network(mac) => p.write_str16(mac),
        }
    }
    /// `writeParcelable(address)`.
    pub fn write_parcelable(v: Option<&DisplayAddress>, p: &mut Parcel) {
        write_parcelable_named(p, v.map(|a| a.class_name()), |p| v.unwrap().write_body(p));
    }
    /// `readParcelable(null, DisplayAddress.class)`.
    pub fn read_parcelable(p: &mut Parcel) -> PResult<Option<DisplayAddress>> {
        match read_parcelable_class(p)? {
            None => Ok(None),
            Some(c) if c == CLASS_DISPLAY_ADDRESS_PHYSICAL => Ok(Some(DisplayAddress::Physical(p.read_i64()?))),
            Some(c) if c == CLASS_DISPLAY_ADDRESS_NETWORK => Ok(Some(DisplayAddress::Network(p.read_str16()?))),
            Some(_) => Err(BAD_TYPE),
        }
    }
}

/// `DeviceProductInfo.ManufactureDate` (nullable week/year Integers via `writeValue`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManufactureDate {
    pub week: Option<i32>,
    pub year: Option<i32>,
}

fn write_value_int(p: &mut Parcel, v: Option<i32>) {
    match v {
        None => p.write_i32(VAL_NULL),
        Some(x) => {
            p.write_i32(VAL_INTEGER);
            p.write_i32(x);
        }
    }
}
fn read_value_int(p: &mut Parcel) -> PResult<Option<i32>> {
    match p.read_i32()? {
        VAL_NULL => Ok(None),
        VAL_INTEGER => Ok(Some(p.read_i32()?)),
        _ => Err(BAD_TYPE),
    }
}

/// `android.hardware.display.DeviceProductInfo` (DeviceProductInfo.java:480).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceProductInfo {
    pub name: Option<String>,
    pub manufacturer_pnp_id: Option<String>,
    /// `writeValue(String)`: `VAL_STRING (0)` + String16, or `VAL_NULL (-1)`.
    pub product_id: Option<String>,
    pub model_year: Option<i32>,
    pub manufacture_date: Option<ManufactureDate>,
    pub connection_to_sink_type: i32,
    /// `EdidStructureMetadata`: (version, revision).
    pub edid_structure_metadata: Option<(i32, i32)>,
    pub video_input_type: i32,
}

impl DeviceProductInfo {
    fn write_body(&self, p: &mut Parcel) {
        p.write_string16(self.name.as_deref());
        p.write_string16(self.manufacturer_pnp_id.as_deref());
        match &self.product_id {
            None => p.write_i32(VAL_NULL),
            Some(s) => {
                p.write_i32(0); // VAL_STRING
                p.write_str16(s);
            }
        }
        write_value_int(p, self.model_year);
        match &self.manufacture_date {
            None => p.write_i32(VAL_NULL),
            Some(d) => {
                p.write_i32(VAL_PARCELABLE);
                write_length_prefixed(p, |p| {
                    p.write_str16(CLASS_MANUFACTURE_DATE);
                    write_value_int(p, d.week);
                    write_value_int(p, d.year);
                });
            }
        }
        p.write_i32(self.connection_to_sink_type);
        match self.edid_structure_metadata {
            None => p.write_i32(0),
            Some((v, r)) => {
                p.write_i32(1);
                p.write_i32(v);
                p.write_i32(r);
            }
        }
        p.write_i32(self.video_input_type);
    }
    fn read_body(p: &mut Parcel) -> PResult<Self> {
        let name = p.read_string16()?;
        let manufacturer_pnp_id = p.read_string16()?;
        let product_id = match p.read_i32()? {
            VAL_NULL => None,
            0 => p.read_string16()?,
            _ => return Err(BAD_TYPE),
        };
        let model_year = read_value_int(p)?;
        let manufacture_date = match p.read_i32()? {
            VAL_NULL => None,
            VAL_PARCELABLE => {
                let end = read_length_prefix(p)?;
                if p.read_string16()?.as_deref() != Some(CLASS_MANUFACTURE_DATE) {
                    return Err(BAD_TYPE);
                }
                let d = ManufactureDate { week: read_value_int(p)?, year: read_value_int(p)? };
                p.skip_to(end)?;
                Some(d)
            }
            _ => return Err(BAD_TYPE),
        };
        let connection_to_sink_type = p.read_i32()?;
        let edid_structure_metadata =
            if p.read_i32()? != 0 { Some((p.read_i32()?, p.read_i32()?)) } else { None };
        let video_input_type = p.read_i32()?;
        Ok(DeviceProductInfo { name, manufacturer_pnp_id, product_id, model_year, manufacture_date, connection_to_sink_type, edid_structure_metadata, video_input_type })
    }
    pub fn write_parcelable(v: Option<&DeviceProductInfo>, p: &mut Parcel) {
        write_parcelable_named(p, v.map(|_| CLASS_DEVICE_PRODUCT_INFO), |p| v.unwrap().write_body(p));
    }
    pub fn read_parcelable(p: &mut Parcel) -> PResult<Option<DeviceProductInfo>> {
        match read_parcelable_class(p)? {
            None => Ok(None),
            Some(c) if c == CLASS_DEVICE_PRODUCT_INFO => Self::read_body(p).map(Some),
            Some(_) => Err(BAD_TYPE),
        }
    }
}

/// `android.view.FrameRateCategoryRate` (FrameRateCategoryRate.java): `normal`, `high` floats.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameRateCategoryRate {
    pub normal: f32,
    pub high: f32,
}

/// `Display.HdrCapabilities` (Display.java:3053): `int count`, the types, then
/// `maxLuminance, maxAverageLuminance, minLuminance` (floats, `-1` = invalid).
#[derive(Debug, Clone, PartialEq)]
pub struct HdrCapabilities {
    pub supported_hdr_types: Vec<i32>,
    pub max_luminance: f32,
    pub max_average_luminance: f32,
    pub min_luminance: f32,
}

impl Default for HdrCapabilities {
    fn default() -> Self {
        HdrCapabilities { supported_hdr_types: vec![], max_luminance: -1.0, max_average_luminance: -1.0, min_luminance: -1.0 }
    }
}

impl Parcelable for HdrCapabilities {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.supported_hdr_types.len() as i32);
        for t in &self.supported_hdr_types {
            p.write_i32(*t);
        }
        p.write_f32(self.max_luminance);
        p.write_f32(self.max_average_luminance);
        p.write_f32(self.min_luminance);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let types = (0..n).map(|_| p.read_i32()).collect::<PResult<Vec<_>>>()?;
        Ok(HdrCapabilities {
            supported_hdr_types: types,
            max_luminance: p.read_f32()?,
            max_average_luminance: p.read_f32()?,
            min_luminance: p.read_f32()?,
        })
    }
}

/// `Display.Mode` (Display.java:2796): `modeId, parentModeId, flags, width, height,
/// peakRefreshRate, vsyncRate, alternativeRefreshRates (float[]), supportedHdrTypes (int[])`.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMode {
    pub mode_id: i32,
    pub parent_mode_id: i32,
    pub flags: i32,
    pub width: i32,
    pub height: i32,
    pub peak_refresh_rate: f32,
    pub vsync_rate: f32,
    pub alternative_refresh_rates: Vec<f32>,
    pub supported_hdr_types: Vec<i32>,
}

impl Parcelable for DisplayMode {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.mode_id);
        p.write_i32(self.parent_mode_id);
        p.write_i32(self.flags);
        p.write_i32(self.width);
        p.write_i32(self.height);
        p.write_f32(self.peak_refresh_rate);
        p.write_f32(self.vsync_rate);
        write_f32_array(p, Some(&self.alternative_refresh_rates));
        p.write_i32_array(Some(&self.supported_hdr_types));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(DisplayMode {
            mode_id: p.read_i32()?,
            parent_mode_id: p.read_i32()?,
            flags: p.read_i32()?,
            width: p.read_i32()?,
            height: p.read_i32()?,
            peak_refresh_rate: p.read_f32()?,
            vsync_rate: p.read_f32()?,
            alternative_refresh_rates: read_f32_array(p)?.unwrap_or_default(),
            supported_hdr_types: p.read_i32_array()?.unwrap_or_default(),
        })
    }
}

/// `SurfaceControl.RefreshRateRange` (SurfaceControl.java:2278): `min`, `max` floats.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RefreshRateRange {
    pub min: f32,
    pub max: f32,
}

impl Parcelable for RefreshRateRange {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_f32(self.min);
        p.write_f32(self.max);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RefreshRateRange { min: p.read_f32()?, max: p.read_f32()? })
    }
}

/// `android.view.DisplayInfo`. Field order below is the *wire* order of `writeToParcel`.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub layer_stack: i32,
    pub flags: i32,
    pub type_: i32,
    pub display_id: i32,
    pub display_group_id: i32,
    pub address: Option<DisplayAddress>,
    pub device_product_info: Option<DeviceProductInfo>,
    /// `writeString8`.
    pub name: Option<String>,
    pub app_width: i32,
    pub app_height: i32,
    pub smallest_nominal_app_width: i32,
    pub smallest_nominal_app_height: i32,
    pub largest_nominal_app_width: i32,
    pub largest_nominal_app_height: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    pub display_cutout: CutoutParcel,
    pub rotation: i32,
    pub mode_id: i32,
    pub render_frame_rate: f32,
    pub has_arr_support: bool,
    pub frame_rate_category_rate: Option<FrameRateCategoryRate>,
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
    pub physical_x_dpi: f32,
    pub physical_y_dpi: f32,
    pub app_vsync_offset_nanos: i64,
    pub presentation_deadline_nanos: i64,
    pub state: i32,
    pub committed_state: i32,
    pub owner_uid: i32,
    pub owner_package_name: Option<String>,
    pub unique_id: Option<String>,
    pub remove_mode: i32,
    pub refresh_rate_override: f32,
    pub brightness_minimum: f32,
    pub brightness_maximum: f32,
    pub brightness_default: f32,
    pub brightness_dim: f32,
    pub rounded_corners: Option<RoundedCorners>,
    pub user_disabled_hdr_types: Vec<i32>,
    pub install_orientation: i32,
    pub display_shape: Option<DisplayShape>,
    pub layout_limited_refresh_rate: Option<RefreshRateRange>,
    pub hdr_sdr_ratio: f32,
    /// `SparseArray<RefreshRateRange>`, ascending keys.
    pub thermal_refresh_rate_throttling: Vec<(i32, RefreshRateRange)>,
    pub thermal_brightness_throttling_data_id: Option<String>,
    pub can_host_tasks: bool,
}

impl DisplayInfo {
    /// A plain, valid ON display of `w` x `h` pixels at `density_dpi` / `refresh` Hz with one
    /// mode: what the Rust DisplayManager answers for the built-in panel.
    pub fn simple(display_id: i32, w: i32, h: i32, density_dpi: i32, refresh: f32) -> Self {
        let mode = DisplayMode {
            mode_id: 1,
            parent_mode_id: -1,
            flags: 0,
            width: w,
            height: h,
            peak_refresh_rate: refresh,
            vsync_rate: refresh,
            alternative_refresh_rates: vec![],
            supported_hdr_types: vec![],
        };
        DisplayInfo {
            layer_stack: display_id,
            flags: 0,
            type_: 1, // Display.TYPE_INTERNAL
            display_id,
            display_group_id: 0,
            address: None,
            device_product_info: None,
            name: Some("Built-in Screen".into()),
            app_width: w,
            app_height: h,
            smallest_nominal_app_width: w.min(h),
            smallest_nominal_app_height: w.min(h),
            largest_nominal_app_width: w.max(h),
            largest_nominal_app_height: w.max(h),
            logical_width: w,
            logical_height: h,
            display_cutout: CutoutParcel::NoCutout,
            rotation: 0,
            mode_id: 1,
            render_frame_rate: refresh,
            has_arr_support: false,
            frame_rate_category_rate: None,
            supported_refresh_rates: vec![refresh],
            default_mode_id: 1,
            user_preferred_mode_id: -1, // Mode.INVALID_MODE_ID
            supported_modes: vec![mode.clone()],
            apps_supported_modes: vec![mode],
            color_mode: 0,
            supported_color_modes: vec![0],
            hdr_capabilities: None,
            is_force_sdr: false,
            minimal_post_processing_supported: false,
            logical_density_dpi: density_dpi,
            physical_x_dpi: density_dpi as f32,
            physical_y_dpi: density_dpi as f32,
            app_vsync_offset_nanos: 0,
            presentation_deadline_nanos: 0,
            state: 2, // Display.STATE_ON
            committed_state: 2,
            owner_uid: 0,
            owner_package_name: None,
            unique_id: Some(format!("local:{display_id}")),
            remove_mode: 0,
            refresh_rate_override: 0.0,
            brightness_minimum: 0.0,
            brightness_maximum: 1.0,
            brightness_default: 0.5,
            brightness_dim: 0.0,
            rounded_corners: None,
            user_disabled_hdr_types: vec![],
            install_orientation: 0,
            display_shape: None,
            layout_limited_refresh_rate: None,
            hdr_sdr_ratio: f32::NAN,
            thermal_refresh_rate_throttling: vec![],
            thermal_brightness_throttling_data_id: None,
            can_host_tasks: true,
        }
    }
}

impl Parcelable for DisplayInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.layer_stack);
        p.write_i32(self.flags);
        p.write_i32(self.type_);
        p.write_i32(self.display_id);
        p.write_i32(self.display_group_id);
        DisplayAddress::write_parcelable(self.address.as_ref(), p);
        DeviceProductInfo::write_parcelable(self.device_product_info.as_ref(), p);
        write_string8(p, self.name.as_deref());
        p.write_i32(self.app_width);
        p.write_i32(self.app_height);
        p.write_i32(self.smallest_nominal_app_width);
        p.write_i32(self.smallest_nominal_app_height);
        p.write_i32(self.largest_nominal_app_width);
        p.write_i32(self.largest_nominal_app_height);
        p.write_i32(self.logical_width);
        p.write_i32(self.logical_height);
        self.display_cutout.write_to_parcel(p);
        p.write_i32(self.rotation);
        p.write_i32(self.mode_id);
        p.write_f32(self.render_frame_rate);
        p.write_bool(self.has_arr_support);
        write_parcelable_named(p, self.frame_rate_category_rate.map(|_| CLASS_FRAME_RATE_CATEGORY_RATE), |p| {
            let r = self.frame_rate_category_rate.unwrap();
            p.write_f32(r.normal);
            p.write_f32(r.high);
        });
        p.write_i32(self.supported_refresh_rates.len() as i32);
        for r in &self.supported_refresh_rates {
            p.write_f32(*r);
        }
        p.write_i32(self.default_mode_id);
        p.write_i32(self.user_preferred_mode_id);
        p.write_i32(self.supported_modes.len() as i32);
        for m in &self.supported_modes {
            m.write_to_parcel(p);
        }
        p.write_i32(self.apps_supported_modes.len() as i32);
        for m in &self.apps_supported_modes {
            m.write_to_parcel(p);
        }
        p.write_i32(self.color_mode);
        p.write_i32(self.supported_color_modes.len() as i32);
        for c in &self.supported_color_modes {
            p.write_i32(*c);
        }
        write_parcelable_named(p, self.hdr_capabilities.as_ref().map(|_| CLASS_HDR_CAPABILITIES), |p| {
            self.hdr_capabilities.as_ref().unwrap().write_to_parcel(p)
        });
        p.write_bool(self.is_force_sdr);
        p.write_bool(self.minimal_post_processing_supported);
        p.write_i32(self.logical_density_dpi);
        p.write_f32(self.physical_x_dpi);
        p.write_f32(self.physical_y_dpi);
        p.write_i64(self.app_vsync_offset_nanos);
        p.write_i64(self.presentation_deadline_nanos);
        p.write_i32(self.state);
        p.write_i32(self.committed_state);
        p.write_i32(self.owner_uid);
        write_string8(p, self.owner_package_name.as_deref());
        write_string8(p, self.unique_id.as_deref());
        p.write_i32(self.remove_mode);
        p.write_f32(self.refresh_rate_override);
        p.write_f32(self.brightness_minimum);
        p.write_f32(self.brightness_maximum);
        p.write_f32(self.brightness_default);
        p.write_f32(self.brightness_dim);
        write_typed_object(p, self.rounded_corners.as_ref());
        p.write_i32(self.user_disabled_hdr_types.len() as i32);
        for t in &self.user_disabled_hdr_types {
            p.write_i32(*t);
        }
        p.write_i32(self.install_orientation);
        write_typed_object(p, self.display_shape.as_ref());
        write_typed_object(p, self.layout_limited_refresh_rate.as_ref());
        p.write_f32(self.hdr_sdr_ratio);
        // writeSparseArray(thermalRefreshRateThrottling): count, then (key, writeValue(parcelable))
        p.write_i32(self.thermal_refresh_rate_throttling.len() as i32);
        for (k, v) in &self.thermal_refresh_rate_throttling {
            p.write_i32(*k);
            p.write_i32(VAL_PARCELABLE);
            write_length_prefixed(p, |p| {
                p.write_str16(CLASS_REFRESH_RATE_RANGE);
                v.write_to_parcel(p);
            });
        }
        write_string8(p, self.thermal_brightness_throttling_data_id.as_deref());
        p.write_bool(self.can_host_tasks);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let layer_stack = p.read_i32()?;
        let flags = p.read_i32()?;
        let type_ = p.read_i32()?;
        let display_id = p.read_i32()?;
        let display_group_id = p.read_i32()?;
        let address = DisplayAddress::read_parcelable(p)?;
        let device_product_info = DeviceProductInfo::read_parcelable(p)?;
        let name = read_string8(p)?;
        let app_width = p.read_i32()?;
        let app_height = p.read_i32()?;
        let smallest_nominal_app_width = p.read_i32()?;
        let smallest_nominal_app_height = p.read_i32()?;
        let largest_nominal_app_width = p.read_i32()?;
        let largest_nominal_app_height = p.read_i32()?;
        let logical_width = p.read_i32()?;
        let logical_height = p.read_i32()?;
        let display_cutout = CutoutParcel::read_from_parcel(p)?;
        let rotation = p.read_i32()?;
        let mode_id = p.read_i32()?;
        let render_frame_rate = p.read_f32()?;
        let has_arr_support = p.read_bool()?;
        let frame_rate_category_rate = match read_parcelable_class(p)? {
            None => None,
            Some(c) if c == CLASS_FRAME_RATE_CATEGORY_RATE => {
                Some(FrameRateCategoryRate { normal: p.read_f32()?, high: p.read_f32()? })
            }
            Some(_) => return Err(BAD_TYPE),
        };
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let supported_refresh_rates = (0..n).map(|_| p.read_f32()).collect::<PResult<Vec<_>>>()?;
        let default_mode_id = p.read_i32()?;
        let user_preferred_mode_id = p.read_i32()?;
        let read_modes = |p: &mut Parcel| -> PResult<Vec<DisplayMode>> {
            let n = p.read_i32()?;
            if n < 0 || (n as usize) > p.data_avail() / 4 {
                return Err(BAD_VALUE);
            }
            (0..n).map(|_| DisplayMode::read_from_parcel(p)).collect()
        };
        let supported_modes = read_modes(p)?;
        let apps_supported_modes = read_modes(p)?;
        let color_mode = p.read_i32()?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let supported_color_modes = (0..n).map(|_| p.read_i32()).collect::<PResult<Vec<_>>>()?;
        let hdr_capabilities = match read_parcelable_class(p)? {
            None => None,
            Some(c) if c == CLASS_HDR_CAPABILITIES => Some(HdrCapabilities::read_from_parcel(p)?),
            Some(_) => return Err(BAD_TYPE),
        };
        let is_force_sdr = p.read_bool()?;
        let minimal_post_processing_supported = p.read_bool()?;
        let logical_density_dpi = p.read_i32()?;
        let physical_x_dpi = p.read_f32()?;
        let physical_y_dpi = p.read_f32()?;
        let app_vsync_offset_nanos = p.read_i64()?;
        let presentation_deadline_nanos = p.read_i64()?;
        let state = p.read_i32()?;
        let committed_state = p.read_i32()?;
        let owner_uid = p.read_i32()?;
        let owner_package_name = read_string8(p)?;
        let unique_id = read_string8(p)?;
        let remove_mode = p.read_i32()?;
        let refresh_rate_override = p.read_f32()?;
        let brightness_minimum = p.read_f32()?;
        let brightness_maximum = p.read_f32()?;
        let brightness_default = p.read_f32()?;
        let brightness_dim = p.read_f32()?;
        let rounded_corners = read_typed_object::<RoundedCorners>(p)?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let user_disabled_hdr_types = (0..n).map(|_| p.read_i32()).collect::<PResult<Vec<_>>>()?;
        let install_orientation = p.read_i32()?;
        let display_shape = read_typed_object::<DisplayShape>(p)?;
        let layout_limited_refresh_rate = read_typed_object::<RefreshRateRange>(p)?;
        let hdr_sdr_ratio = p.read_f32()?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let mut thermal = Vec::new();
        for _ in 0..n {
            let k = p.read_i32()?;
            if p.read_i32()? != VAL_PARCELABLE {
                return Err(BAD_TYPE);
            }
            let end = read_length_prefix(p)?;
            if p.read_string16()?.as_deref() != Some(CLASS_REFRESH_RATE_RANGE) {
                return Err(BAD_TYPE);
            }
            thermal.push((k, RefreshRateRange::read_from_parcel(p)?));
            p.skip_to(end)?;
        }
        let thermal_brightness_throttling_data_id = read_string8(p)?;
        let can_host_tasks = p.read_bool()?;
        Ok(DisplayInfo {
            layer_stack,
            flags,
            type_,
            display_id,
            display_group_id,
            address,
            device_product_info,
            name,
            app_width,
            app_height,
            smallest_nominal_app_width,
            smallest_nominal_app_height,
            largest_nominal_app_width,
            largest_nominal_app_height,
            logical_width,
            logical_height,
            display_cutout,
            rotation,
            mode_id,
            render_frame_rate,
            has_arr_support,
            frame_rate_category_rate,
            supported_refresh_rates,
            default_mode_id,
            user_preferred_mode_id,
            supported_modes,
            apps_supported_modes,
            color_mode,
            supported_color_modes,
            hdr_capabilities,
            is_force_sdr,
            minimal_post_processing_supported,
            logical_density_dpi,
            physical_x_dpi,
            physical_y_dpi,
            app_vsync_offset_nanos,
            presentation_deadline_nanos,
            state,
            committed_state,
            owner_uid,
            owner_package_name,
            unique_id,
            remove_mode,
            refresh_rate_override,
            brightness_minimum,
            brightness_maximum,
            brightness_default,
            brightness_dim,
            rounded_corners,
            user_disabled_hdr_types,
            install_orientation,
            display_shape,
            layout_limited_refresh_rate,
            hdr_sdr_ratio,
            thermal_refresh_rate_throttling: thermal,
            thermal_brightness_throttling_data_id,
            can_host_tasks,
        })
    }
}

/// Reply of `IDisplayManager.getDisplayInfo(int)`: AIDL returns a parcelable as
/// `writeNoException(); writeTypedObject(result)`: an int 1 + the DisplayInfo, or 0 for a
/// display that does not exist (which `DisplayManagerGlobal` turns into `null`).
pub fn write_display_info_reply_body(p: &mut Parcel, info: Option<&DisplayInfo>) {
    write_typed_object(p, info);
}

/// `android.hardware.OverlayProperties` as `getOverlaySupport()` returns it
/// (frameworks/base/core/java/android/hardware/OverlayProperties.java:90): `int 1` +
/// `gui::OverlayProperties::writeToParcel` (AIDL structured parcelable, libs/gui/aidl/android/gui/
/// OverlayProperties.aidl: `SupportedBufferCombinations[] combinations; boolean supportMixedColorSpaces;
/// @nullable LutProperties[] lutProperties`). A Java `OverlayProperties(null)` writes just int 0.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverlayProperties {
    pub combinations: Vec<SupportedBufferCombinations>,
    pub support_mixed_color_spaces: bool,
    /// `lutProperties` (null array allowed, here kept as raw `(dimension, size, samplingKeys)`).
    pub lut_properties: Option<Vec<(i32, i32, Vec<i32>)>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SupportedBufferCombinations {
    pub pixel_formats: Vec<i32>,
    pub standards: Vec<i32>,
    pub transfers: Vec<i32>,
    pub ranges: Vec<i32>,
}

impl OverlayProperties {
    /// `android_hardware_OverlayProperties_createDefault` (core/jni/android_hardware_OverlayProperties.cpp):
    /// RGBA_8888 (1) / BT709 (`HAL_DATASPACE_STANDARD_BT709` = 1<<16) / sRGB transfer (`2<<22`) /
    /// full range (`1<<27`), mixed colour spaces supported.
    pub fn default_device() -> Self {
        OverlayProperties {
            combinations: vec![SupportedBufferCombinations {
                pixel_formats: vec![1],
                standards: vec![1 << 16],
                transfers: vec![2 << 22],
                ranges: vec![1 << 27],
            }],
            support_mixed_color_spaces: true,
            lut_properties: None,
        }
    }
}

impl Parcelable for OverlayProperties {
    /// Java wrapper (`1`) + the AIDL structured parcelable.
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(1);
        write_aidl_struct(p, |p| {
            p.write_i32(self.combinations.len() as i32);
            for c in &self.combinations {
                p.write_i32(1); // non-null parcelable element
                write_aidl_struct(p, |p| {
                    p.write_i32_array(Some(&c.pixel_formats));
                    p.write_i32_array(Some(&c.standards));
                    p.write_i32_array(Some(&c.transfers));
                    p.write_i32_array(Some(&c.ranges));
                });
            }
            p.write_bool(self.support_mixed_color_spaces);
            match &self.lut_properties {
                None => p.write_i32(-1),
                Some(l) => {
                    p.write_i32(l.len() as i32);
                    for (dim, size, keys) in l {
                        p.write_i32(1); // nullable element present
                        write_aidl_struct(p, |p| {
                            p.write_i32(*dim);
                            p.write_i32(*size);
                            p.write_i32_array(Some(keys));
                        });
                    }
                }
            }
        });
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? == 0 {
            return Ok(OverlayProperties::default());
        }
        read_aidl_struct(p, |p, end| {
            let mut o = OverlayProperties::default();
            if has_more(p, end) {
                let n = p.read_i32()?;
                if n < 0 || (n as usize) > p.data_avail() / 4 {
                    return Err(BAD_VALUE);
                }
                for _ in 0..n {
                    if p.read_i32()? == 0 {
                        return Err(BAD_VALUE);
                    }
                    o.combinations.push(read_aidl_struct(p, |p, end| {
                        let mut c = SupportedBufferCombinations::default();
                        if has_more(p, end) {
                            c.pixel_formats = p.read_i32_array()?.unwrap_or_default();
                        }
                        if has_more(p, end) {
                            c.standards = p.read_i32_array()?.unwrap_or_default();
                        }
                        if has_more(p, end) {
                            c.transfers = p.read_i32_array()?.unwrap_or_default();
                        }
                        if has_more(p, end) {
                            c.ranges = p.read_i32_array()?.unwrap_or_default();
                        }
                        Ok(c)
                    })?);
                }
            }
            if has_more(p, end) {
                o.support_mixed_color_spaces = p.read_bool()?;
            }
            if has_more(p, end) {
                let n = p.read_i32()?;
                if n >= 0 {
                    let mut v = Vec::new();
                    for _ in 0..n {
                        if p.read_i32()? == 0 {
                            continue;
                        }
                        v.push(read_aidl_struct(p, |p, _| {
                            Ok((p.read_i32()?, p.read_i32()?, p.read_i32_array()?.unwrap_or_default()))
                        })?);
                    }
                    o.lut_properties = Some(v);
                }
            }
            Ok(o)
        })
    }
}

/// `DisplayManagerGlobal`'s event codes carried by `IDisplayManagerCallback.onDisplayEvent`
/// (frameworks/base/core/java/android/hardware/display/DisplayManagerGlobal.java `EVENT_*`).
pub mod display_event {
    pub const ADDED: i32 = 1;
    pub const CHANGED: i32 = 2;
    pub const REMOVED: i32 = 3;
    pub const BRIGHTNESS_CHANGED: i32 = 4;
    pub const REFRESH_RATE_CHANGED: i32 = 5;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_info_roundtrip_and_prefix_golden() {
        let mut d = DisplayInfo::simple(0, 1080, 2340, 420, 60.0);
        d.address = Some(DisplayAddress::Physical(0x1234_0000_0001));
        d.hdr_capabilities = Some(HdrCapabilities { supported_hdr_types: vec![2, 3], max_luminance: 500.0, max_average_luminance: 400.0, min_luminance: 0.1 });
        d.frame_rate_category_rate = Some(FrameRateCategoryRate { normal: 60.0, high: 90.0 });
        d.thermal_refresh_rate_throttling = vec![(1, RefreshRateRange { min: 30.0, max: 60.0 })];
        d.device_product_info = Some(DeviceProductInfo {
            name: Some("Panel".into()),
            manufacturer_pnp_id: Some("ABC".into()),
            product_id: Some("0001".into()),
            model_year: Some(2020),
            manufacture_date: Some(ManufactureDate { week: Some(3), year: None }),
            connection_to_sink_type: 1,
            edid_structure_metadata: Some((1, 4)),
            video_input_type: 1,
        });
        d.rounded_corners = Some(RoundedCorners::NONE);
        d.display_shape = Some(DisplayShape::none());
        d.layout_limited_refresh_rate = Some(RefreshRateRange { min: 0.0, max: 60.0 });
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        p.rewind();
        let b = DisplayInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        // NaN != NaN, compare field by field for hdr_sdr_ratio
        assert!(b.hdr_sdr_ratio.is_nan());
        let mut b2 = b.clone();
        b2.hdr_sdr_ratio = d.hdr_sdr_ratio;
        let mut d2 = d.clone();
        d2.hdr_sdr_ratio = 0.0;
        b2.hdr_sdr_ratio = 0.0;
        assert_eq!(b2, d2);

        // golden prefix: layerStack flags type displayId displayGroupId, then the address
        // `writeParcelable`: class name String16 + long
        let mut e = vec![0, 0, 1, 0, 0];
        e.extend(s16(CLASS_DISPLAY_ADDRESS_PHYSICAL));
        e.extend([0x0000_0001, 0x1234]);
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        assert_eq!(&words(&p)[..e.len()], &e[..]);
    }

    #[test]
    fn null_parcelables_and_defaults_golden() {
        let mut d = DisplayInfo::simple(2, 100, 200, 160, 30.0);
        d.name = None;
        d.unique_id = None;
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        let w = words(&p);
        // 5 ints, then address null (String16 -1), deviceProductInfo null (-1), name null String8 (-1)
        assert_eq!(&w[..8], &[2, 0, 1, 2, 0, -1, -1, -1]);
        // app sizes ...
        assert_eq!(&w[8..16], &[100, 200, 100, 100, 200, 200, 100, 200]);
        // displayCutout NO_CUTOUT 0, rotation, modeId
        assert_eq!(&w[16..19], &[0, 0, 1]);
        p.rewind();
        assert!(DisplayInfo::read_from_parcel(&mut p).is_ok());
    }

    #[test]
    fn mode_and_hdr_golden() {
        let m = DisplayMode { mode_id: 3, parent_mode_id: -1, flags: 0, width: 1080, height: 1920, peak_refresh_rate: 60.0, vsync_rate: 60.0, alternative_refresh_rates: vec![30.0], supported_hdr_types: vec![] };
        let mut p = Parcel::new();
        m.write_to_parcel(&mut p);
        let f = |x: f32| x.to_bits() as i32;
        assert_eq!(words(&p), vec![3, -1, 0, 1080, 1920, f(60.0), f(60.0), 1, f(30.0), 0]);
        let h = HdrCapabilities::default();
        let mut p = Parcel::new();
        h.write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![0, f(-1.0), f(-1.0), f(-1.0)]);
    }

    #[test]
    fn device_product_info_value_encoding() {
        let i = DeviceProductInfo {
            name: None,
            manufacturer_pnp_id: Some("X".into()),
            product_id: None,
            model_year: Some(1999),
            manufacture_date: Some(ManufactureDate { week: Some(1), year: Some(2)}),
            connection_to_sink_type: 0,
            edid_structure_metadata: None,
            video_input_type: -1,
        };
        let mut p = Parcel::new();
        DeviceProductInfo::write_parcelable(Some(&i), &mut p);
        p.rewind();
        assert_eq!(DeviceProductInfo::read_parcelable(&mut p).unwrap(), Some(i));
        // null case writes just a null String16
        let mut p = Parcel::new();
        DeviceProductInfo::write_parcelable(None, &mut p);
        assert_eq!(words(&p), vec![-1]);
    }

    #[test]
    fn overlay_properties_default_golden() {
        let mut p = Parcel::new();
        OverlayProperties::default_device().write_to_parcel(&mut p);
        let w = words(&p);
        // [1][size][1 combination][1 non-null][size][4 int arrays of 1 element][mixed=1][-1 null luts]
        let inner = 1 + 4 * 2; // size word + four (len, value) pairs
        assert_eq!(w[0], 1);
        assert_eq!(w[1], ((1 + 1 + 1 + inner + 1 + 1) * 4) as i32);
        assert_eq!(&w[2..5], &[1, 1, (inner * 4) as i32]);
        assert_eq!(&w[5..13], &[1, 1, 1, 1 << 16, 1, 2 << 22, 1, 1 << 27]);
        assert_eq!(&w[13..], &[1, -1]);
        p.rewind();
        assert_eq!(OverlayProperties::read_from_parcel(&mut p).unwrap(), OverlayProperties::default_device());
    }
}
