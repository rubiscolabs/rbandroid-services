//! The AIDL structured parcelables of `android.gui` that the display queries return
//! (`libs/gui/aidl/android/gui/*.aidl`), written as the generated C++/Java code does:
//! a structured parcelable is `int32 size` + fields; a *returned* (or nested, non nullable)
//! parcelable is preceded by the non-null marker `int32 1`.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::wire::*;

/// `android.gui.Size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

impl Size {
    pub fn write_nested(&self, p: &mut Parcel) {
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_i32(self.width);
            p.write_i32(self.height);
        });
    }
    pub fn read_nested(p: &mut Parcel) -> PResult<Size> {
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        p.read_structured(|p| Ok(Size { width: p.read_i32()?, height: p.read_i32()? }))
    }
}

/// `android.gui.DisplayState` (the query result, not the transaction one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayStateInfo {
    pub layer_stack: i32,
    /// `Rotation`: 0, 1 (90), 2 (180), 3 (270).
    pub orientation: i32,
    pub layer_stack_space_rect: Size,
}

impl DisplayStateInfo {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_i32(self.layer_stack);
            p.write_i32(self.orientation);
            self.layer_stack_space_rect.write_nested(p);
        });
    }
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<DisplayStateInfo> {
        p.read_structured(|p| {
            Ok(DisplayStateInfo {
                layer_stack: p.read_i32()?,
                orientation: p.read_i32()?,
                layer_stack_space_rect: Size::read_nested(p)?,
            })
        })
    }
}

/// `android.gui.StaticDisplayInfo`.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticDisplayInfo {
    /// 0 internal, 1 external
    pub connection_type: i32,
    pub port: i32,
    /// dp scale (dpi / 160)
    pub density: f32,
    pub secure: bool,
    pub device_product_info: Option<DeviceProductInfo>,
    pub install_orientation: i32,
    pub screen_part_status: i32,
}

/// `android.gui.DeviceProductInfo`.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceProductInfo {
    pub name: String,
    pub manufacturer_pnp_id: Vec<u8>,
    pub product_id: String,
    /// `ManufactureOrModelDate` union tag (0 modelYear, 1 manufactureYear, 2 weekAndYear), year, week
    pub date_tag: i32,
    pub year: i32,
    pub week: i32,
    pub edid_version: i32,
    pub edid_revision: i32,
    /// `InputType` (byte): 0 analog, 1 digital
    pub input_type: i8,
    pub relative_address: Vec<u8>,
}

impl DeviceProductInfo {
    fn write(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_str16(&self.name);
            p.write_byte_array(Some(&self.manufacturer_pnp_id));
            p.write_str16(&self.product_id);
            // union ManufactureOrModelDate: int32 tag + the member as a *non nested* parcelable
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_i32(self.date_tag);
                match self.date_tag {
                    0 => {
                        p.write_marker(true);
                        p.write_structured(|p| p.write_i32(self.year));
                    }
                    1 => {
                        p.write_marker(true);
                        p.write_structured(|p| {
                            p.write_marker(true);
                            p.write_structured(|p| p.write_i32(self.year));
                        });
                    }
                    _ => {
                        p.write_marker(true);
                        p.write_structured(|p| {
                            p.write_marker(true);
                            p.write_structured(|p| {
                                p.write_marker(true);
                                p.write_structured(|p| p.write_i32(self.year));
                            });
                            p.write_i32(self.week);
                        });
                    }
                }
            });
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_i32(self.edid_version);
                p.write_i32(self.edid_revision);
            });
            p.write_i8(self.input_type);
            p.write_byte_array(Some(&self.relative_address));
        });
    }
}

impl StaticDisplayInfo {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_i32(self.connection_type);
            p.write_i32(self.port);
            p.write_f32(self.density);
            p.write_bool(self.secure);
            match &self.device_product_info {
                None => p.write_marker(false),
                Some(d) => {
                    p.write_marker(true);
                    d.write(p);
                }
            }
            p.write_i32(self.install_orientation);
            p.write_i32(self.screen_part_status);
        });
    }
    /// Reads what `write_to_parcel` writes (device product info is skipped, not decoded).
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<StaticDisplayInfo> {
        p.read_structured(|p| {
            let connection_type = p.read_i32()?;
            let port = p.read_i32()?;
            let density = p.read_f32()?;
            let secure = p.read_bool()?;
            if p.read_marker()? {
                return Err(BAD_TYPE); // not produced by this crate
            }
            Ok(StaticDisplayInfo {
                connection_type,
                port,
                density,
                secure,
                device_product_info: None,
                install_orientation: p.read_i32()?,
                screen_part_status: p.read_i32()?,
            })
        })
    }
}

/// `android.gui.DisplayMode`.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMode {
    pub id: i32,
    pub resolution: Size,
    pub x_dpi: f32,
    pub y_dpi: f32,
    pub supported_hdr_types: Vec<i32>,
    pub peak_refresh_rate: f32,
    pub vsync_rate: f32,
    pub app_vsync_offset: i64,
    pub sf_vsync_offset: i64,
    pub presentation_deadline: i64,
    pub group: i32,
    pub output_type: i32,
}

impl DisplayMode {
    fn write(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_i32(self.id);
            self.resolution.write_nested(p);
            p.write_f32(self.x_dpi);
            p.write_f32(self.y_dpi);
            p.write_i32_array(Some(&self.supported_hdr_types));
            p.write_f32(self.peak_refresh_rate);
            p.write_f32(self.vsync_rate);
            p.write_i64(self.app_vsync_offset);
            p.write_i64(self.sf_vsync_offset);
            p.write_i64(self.presentation_deadline);
            p.write_i32(self.group);
            p.write_i32(self.output_type);
        });
    }
    fn read(p: &mut Parcel) -> PResult<DisplayMode> {
        p.read_structured(|p| {
            Ok(DisplayMode {
                id: p.read_i32()?,
                resolution: Size::read_nested(p)?,
                x_dpi: p.read_f32()?,
                y_dpi: p.read_f32()?,
                supported_hdr_types: p.read_i32_array()?.unwrap_or_default(),
                peak_refresh_rate: p.read_f32()?,
                vsync_rate: p.read_f32()?,
                app_vsync_offset: p.read_i64()?,
                sf_vsync_offset: p.read_i64()?,
                presentation_deadline: p.read_i64()?,
                group: p.read_i32()?,
                output_type: p.read_i32()?,
            })
        })
    }
}

/// `android.gui.HdrCapabilities`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HdrCapabilities {
    pub supported_hdr_types: Vec<i32>,
    pub max_luminance: f32,
    pub max_average_luminance: f32,
    pub min_luminance: f32,
}

/// `android.gui.DynamicDisplayInfo`.
#[derive(Clone, Debug, PartialEq)]
pub struct DynamicDisplayInfo {
    pub supported_display_modes: Vec<DisplayMode>,
    pub active_display_mode_id: i32,
    pub render_frame_rate: f32,
    /// `ui::ColorMode` values (0 NATIVE, 7 SRGB, 9 DISPLAY_P3 ...)
    pub supported_color_modes: Vec<i32>,
    pub active_color_mode: i32,
    pub hdr_capabilities: HdrCapabilities,
    pub auto_low_latency_mode_supported: bool,
    pub game_content_type_supported: bool,
    pub preferred_boot_display_mode: i32,
    pub has_arr_support: bool,
    pub frame_rate_category_rate: (f32, f32),
    pub supported_refresh_rates: Vec<f32>,
}

fn write_f32_array(p: &mut Parcel, v: &[f32]) {
    p.write_i32(v.len() as i32);
    for x in v {
        p.write_f32(*x);
    }
}
fn read_f32_array(p: &mut Parcel) -> PResult<Vec<f32>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(vec![]);
    }
    if n as usize * 4 > p.data_avail() {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| p.read_f32()).collect()
}

impl DynamicDisplayInfo {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            // List<DisplayMode>: parcelable vector
            p.write_i32(self.supported_display_modes.len() as i32);
            for m in &self.supported_display_modes {
                p.write_marker(true);
                m.write(p);
            }
            p.write_i32(self.active_display_mode_id);
            p.write_f32(self.render_frame_rate);
            p.write_i32_array(Some(&self.supported_color_modes));
            p.write_i32(self.active_color_mode);
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_i32_array(Some(&self.hdr_capabilities.supported_hdr_types));
                p.write_f32(self.hdr_capabilities.max_luminance);
                p.write_f32(self.hdr_capabilities.max_average_luminance);
                p.write_f32(self.hdr_capabilities.min_luminance);
            });
            p.write_bool(self.auto_low_latency_mode_supported);
            p.write_bool(self.game_content_type_supported);
            p.write_i32(self.preferred_boot_display_mode);
            p.write_bool(self.has_arr_support);
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_f32(self.frame_rate_category_rate.0);
                p.write_f32(self.frame_rate_category_rate.1);
            });
            write_f32_array(p, &self.supported_refresh_rates);
        });
    }

    pub fn read_from_parcel(p: &mut Parcel) -> PResult<DynamicDisplayInfo> {
        p.read_structured(|p| {
            let n = p.read_count(4)?;
            let mut modes = Vec::new();
            for _ in 0..n {
                if !p.read_marker()? {
                    return Err(UNEXPECTED_NULL);
                }
                modes.push(DisplayMode::read(p)?);
            }
            let active_display_mode_id = p.read_i32()?;
            let render_frame_rate = p.read_f32()?;
            let supported_color_modes = p.read_i32_array()?.unwrap_or_default();
            let active_color_mode = p.read_i32()?;
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            let hdr = p.read_structured(|p| {
                Ok(HdrCapabilities {
                    supported_hdr_types: p.read_i32_array()?.unwrap_or_default(),
                    max_luminance: p.read_f32()?,
                    max_average_luminance: p.read_f32()?,
                    min_luminance: p.read_f32()?,
                })
            })?;
            let auto_low_latency_mode_supported = p.read_bool()?;
            let game_content_type_supported = p.read_bool()?;
            let preferred_boot_display_mode = p.read_i32()?;
            let has_arr_support = p.read_bool()?;
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            let rates = p.read_structured(|p| Ok((p.read_f32()?, p.read_f32()?)))?;
            let supported_refresh_rates = read_f32_array(p)?;
            Ok(DynamicDisplayInfo {
                supported_display_modes: modes,
                active_display_mode_id,
                render_frame_rate,
                supported_color_modes,
                active_color_mode,
                hdr_capabilities: hdr,
                auto_low_latency_mode_supported,
                game_content_type_supported,
                preferred_boot_display_mode,
                has_arr_support,
                frame_rate_category_rate: rates,
                supported_refresh_rates,
            })
        })
    }
}

/// `android.gui.DisplayStatInfo`.
pub fn write_display_stat_info(p: &mut Parcel, vsync_time: i64, vsync_period: i64) {
    p.write_structured(|p| {
        p.write_i64(vsync_time);
        p.write_i64(vsync_period);
    });
}

/// `android.gui.DisplayPrimaries`: four `CieXyz` (red, green, blue, white).
pub fn write_display_primaries(p: &mut Parcel, xyz: &[[f32; 3]; 4]) {
    p.write_structured(|p| {
        for c in xyz {
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_f32(c[0]);
                p.write_f32(c[1]);
                p.write_f32(c[2]);
            });
        }
    });
}

/// sRGB / Rec.709 primaries as CIE XYZ (columns of the RGB->XYZ matrix, D65 white).
pub const SRGB_PRIMARIES_XYZ: [[f32; 3]; 4] = [
    [0.4124, 0.2126, 0.0193],
    [0.3576, 0.7152, 0.1192],
    [0.1805, 0.0722, 0.9505],
    [0.9505, 1.0, 1.0890],
];

/// `android.gui.CompositionPreference`.
pub fn write_composition_preference(p: &mut Parcel, v: [i32; 4]) {
    p.write_structured(|p| {
        for x in v {
            p.write_i32(x);
        }
    });
}

/// `ui::Dataspace::V0_SRGB` (STANDARD_BT709 | TRANSFER_SRGB | RANGE_FULL) and `PIXEL_FORMAT_RGBA_8888`.
pub const DATASPACE_V0_SRGB: i32 = 0x0201_0000;
pub const DATASPACE_DISPLAY_P3: i32 = 0x0900_0000 | 0x0020_0000 | 0x0000_0000;
pub const PIXEL_FORMAT_RGBA_8888: i32 = 1;

/// `android.gui.CreateSurfaceResult` (`handle`, `layerId`, `layerName` (String16), `transformHint`).
#[derive(Clone, Debug)]
pub struct CreateSurfaceResult {
    pub handle: Option<SpIBinder>,
    pub layer_id: i32,
    pub layer_name: String,
    pub transform_hint: i32,
}

impl CreateSurfaceResult {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_strong_binder(self.handle.as_ref());
            p.write_i32(self.layer_id);
            p.write_str16(&self.layer_name);
            p.write_i32(self.transform_hint);
        });
    }
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<CreateSurfaceResult> {
        p.read_structured(|p| {
            Ok(CreateSurfaceResult {
                handle: p.read_strong_binder()?,
                layer_id: p.read_i32()?,
                layer_name: p.read_str16()?,
                transform_hint: p.read_i32()?,
            })
        })
    }
}

/// `android.gui.SchedulingPolicy`.
pub fn write_scheduling_policy(p: &mut Parcel, policy: i32, priority: i32) {
    p.write_structured(|p| {
        p.write_i32(policy);
        p.write_i32(priority);
    });
}

/// `android.gui.FrameStats` (empty lists).
pub fn write_frame_stats(p: &mut Parcel, refresh_period_nano: i64) {
    p.write_structured(|p| {
        p.write_i64(refresh_period_nano);
        for _ in 0..3 {
            p.write_i32(0); // empty long[]
        }
    });
}

/// `gui::ScreenCaptureResults` (ScreenCaptureResults.cpp:24) carrying only an error status: no
/// buffer, no fence, `fenceStatus = status`.
pub fn write_screen_capture_error(p: &mut Parcel, status: StatusT) {
    p.write_bool(false); // no buffer
    p.write_bool(false); // no fence
    p.write_i32(status);
    p.write_bool(false); // capturedSecureLayers
    p.write_bool(false); // capturedHdrLayers
    p.write_u32(0x0201_0000); // capturedDataspace V0_SRGB
    p.write_bool(false); // no gainmap
    p.write_f32(1.0); // hdrSdrRatio
}

/// `android.gui.OverlayProperties` with no combinations (`SupportedBufferCombinations[]`
/// as an empty parcelable array, `supportMixedColorSpaces=false`, `lutProperties=null`).
pub fn write_overlay_properties_empty(p: &mut Parcel) {
    p.write_structured(|p| {
        p.write_i32(0);
        p.write_bool(false);
        p.write_i32(-1);
    });
}

/// `android.gui.DisplayModeSpecs` with one range for everything.
pub fn write_display_mode_specs(p: &mut Parcel, default_mode: i32, min: f32, max: f32) {
    let range = |p: &mut Parcel| {
        p.write_marker(true);
        p.write_structured(|p| {
            p.write_f32(min);
            p.write_f32(max);
        });
    };
    let ranges = |p: &mut Parcel| {
        p.write_marker(true);
        p.write_structured(|p| {
            range(p);
            range(p);
        });
    };
    p.write_structured(|p| {
        p.write_i32(default_mode);
        p.write_bool(false);
        ranges(p);
        ranges(p);
        p.write_marker(false); // idleScreenRefreshRateConfig: null
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_surface_result_roundtrip_and_layout() {
        let r = CreateSurfaceResult { handle: None, layer_id: 7, layer_name: "a#7".into(), transform_hint: 1 };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        // size, null binder (24 + 4 stability word), layerId, String16 "a#7" (4 + 8), transformHint
        assert_eq!(p.data_size(), 4 + 28 + 4 + 12 + 4);
        assert_eq!(&p.data()[..4], &(p.data_size() as i32).to_le_bytes());
        p.rewind();
        let q = CreateSurfaceResult::read_from_parcel(&mut p).unwrap();
        assert_eq!((q.layer_id, q.layer_name.as_str(), q.transform_hint), (7, "a#7", 1));
    }

    #[test]
    fn display_state_roundtrip() {
        let d = DisplayStateInfo { layer_stack: 0, orientation: 1, layer_stack_space_rect: Size { width: 1080, height: 2340 } };
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(DisplayStateInfo::read_from_parcel(&mut p).unwrap(), d);
    }

    #[test]
    fn dynamic_display_info_roundtrip() {
        let d = sample_dynamic();
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        let size = p.data_size();
        p.rewind();
        let r = DynamicDisplayInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_position(), size);
        assert_eq!(r, d);
    }

    pub fn sample_dynamic() -> DynamicDisplayInfo {
        DynamicDisplayInfo {
            supported_display_modes: vec![DisplayMode {
                id: 0,
                resolution: Size { width: 1080, height: 2340 },
                x_dpi: 402.0,
                y_dpi: 402.0,
                supported_hdr_types: vec![],
                peak_refresh_rate: 60.0,
                vsync_rate: 60.0,
                app_vsync_offset: 1_000_000,
                sf_vsync_offset: 1_000_000,
                presentation_deadline: 15_000_000,
                group: 0,
                output_type: 0,
            }],
            active_display_mode_id: 0,
            render_frame_rate: 60.0,
            supported_color_modes: vec![0, 7],
            active_color_mode: 0,
            hdr_capabilities: HdrCapabilities::default(),
            auto_low_latency_mode_supported: false,
            game_content_type_supported: false,
            preferred_boot_display_mode: -1,
            has_arr_support: false,
            frame_rate_category_rate: (30.0, 60.0),
            supported_refresh_rates: vec![60.0],
        }
    }

    #[test]
    fn static_display_info_roundtrip() {
        let s = StaticDisplayInfo {
            connection_type: 0,
            port: -1,
            density: 2.5,
            secure: true,
            device_product_info: None,
            install_orientation: 0,
            screen_part_status: 0,
        };
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(StaticDisplayInfo::read_from_parcel(&mut p).unwrap(), s);
    }

    #[test]
    fn device_product_info_is_well_formed() {
        let s = StaticDisplayInfo {
            connection_type: 1,
            port: 3,
            density: 1.0,
            secure: false,
            device_product_info: Some(DeviceProductInfo {
                name: "Rubisco".into(),
                manufacturer_pnp_id: vec![b'R', b'B', b'X'],
                product_id: "1".into(),
                date_tag: 2,
                year: 2026,
                week: 5,
                edid_version: 1,
                edid_revision: 4,
                input_type: 1,
                relative_address: vec![],
            }),
            install_orientation: 0,
            screen_part_status: 0,
        };
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        // The size prefix equals the total length (the reader would skip exactly this much).
        assert_eq!(i32::from_le_bytes(p.data()[..4].try_into().unwrap()) as usize, p.data_size());
    }

    #[test]
    fn screen_capture_error_layout() {
        let mut p = Parcel::new();
        write_screen_capture_error(&mut p, -22);
        // bool, bool, int32 status, bool, bool, u32, bool, float
        assert_eq!(p.data_size(), 8 * 4);
        assert_eq!(&p.data()[8..12], &(-22i32).to_le_bytes());
    }
}
