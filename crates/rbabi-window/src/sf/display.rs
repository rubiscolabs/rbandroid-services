//! Display-related replies of `android.gui.ISurfaceComposer` (the AIDL half of SurfaceFlinger):
//! `getPhysicalDisplayIds`, `getPhysicalDisplayToken`, `getStaticDisplayInfo`,
//! `getDynamicDisplayInfoFromId/FromToken`, `getDisplayState`.
//!
//! Source: frameworks/native/libs/gui/aidl/android/gui/{StaticDisplayInfo,DynamicDisplayInfo,
//! DisplayMode,DisplayState,HdrCapabilities,Size,Rotation,FrameRateCategoryRate,
//! DeviceProductInfo}.aidl. All are AIDL structured parcelables: `int32 size` + fields; nested
//! non-null parcelables carry the `1` marker (see `types.rs`); `List<DisplayMode>` is a vector of
//! parcelables (`int32 n` + (marker + struct) each).
//!
//! AIDL return conventions (C++ backend, `BnSurfaceComposer`): the reply is the `binder::Status`
//! header (`int32 0` = ok) followed by the return value; a parcelable return is `writeParcelable`
//! (marker `1` + struct), a `@nullable IBinder` is a plain strong binder (null allowed), a `long[]` is
//! `int32 n` + n int64.

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::util::*;

/// `android.gui.Size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SfSize {
    pub width: i32,
    pub height: i32,
}

impl Default for SfSize {
    fn default() -> Self {
        SfSize { width: -1, height: -1 }
    }
}

impl SfSize {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.width);
            p.write_i32(self.height);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut s = SfSize::default();
            if has_more(p, end) {
                s.width = p.read_i32()?;
            }
            if has_more(p, end) {
                s.height = p.read_i32()?;
            }
            Ok(s)
        })
    }
}

fn write_marked<T>(p: &mut Parcel, v: &T, w: impl FnOnce(&T, &mut Parcel)) {
    p.write_i32(1);
    w(v, p);
}
fn read_marked<T>(p: &mut Parcel, r: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<T> {
    if p.read_i32()? != 1 {
        return Err(rbbinder::status::UNEXPECTED_NULL);
    }
    r(p)
}

/// `android.gui.DisplayState { int layerStack; Rotation orientation; Size layerStackSpaceRect; }`.
#[derive(Debug, Clone, PartialEq)]
pub struct SfDisplayState {
    pub layer_stack: i32,
    /// `Rotation`: `Rotation0 = 0, 90 = 1, 180 = 2, 270 = 3`.
    pub orientation: i32,
    pub layer_stack_space_rect: SfSize,
}

impl SfDisplayState {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.layer_stack);
            p.write_i32(self.orientation);
            write_marked(p, &self.layer_stack_space_rect, |s, p| s.write(p));
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut d = SfDisplayState { layer_stack: 0, orientation: 0, layer_stack_space_rect: SfSize::default() };
            if has_more(p, end) {
                d.layer_stack = p.read_i32()?;
            }
            if has_more(p, end) {
                d.orientation = p.read_i32()?;
            }
            if has_more(p, end) {
                d.layer_stack_space_rect = read_marked(p, SfSize::read)?;
            }
            Ok(d)
        })
    }
}

/// `android.gui.HdrCapabilities { int[] supportedHdrTypes; float maxLuminance; float maxAverageLuminance;
/// float minLuminance; }`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SfHdrCapabilities {
    pub supported_hdr_types: Vec<i32>,
    pub max_luminance: f32,
    pub max_average_luminance: f32,
    pub min_luminance: f32,
}

impl SfHdrCapabilities {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32_array(Some(&self.supported_hdr_types));
            p.write_f32(self.max_luminance);
            p.write_f32(self.max_average_luminance);
            p.write_f32(self.min_luminance);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut h = SfHdrCapabilities::default();
            if has_more(p, end) {
                h.supported_hdr_types = p.read_i32_array()?.unwrap_or_default();
            }
            if has_more(p, end) {
                h.max_luminance = p.read_f32()?;
            }
            if has_more(p, end) {
                h.max_average_luminance = p.read_f32()?;
            }
            if has_more(p, end) {
                h.min_luminance = p.read_f32()?;
            }
            Ok(h)
        })
    }
}

/// `android.gui.DisplayMode`.
#[derive(Debug, Clone, PartialEq)]
pub struct SfDisplayMode {
    pub id: i32,
    pub resolution: SfSize,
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

impl Default for SfDisplayMode {
    fn default() -> Self {
        SfDisplayMode {
            id: 0,
            resolution: SfSize::default(),
            x_dpi: 0.0,
            y_dpi: 0.0,
            supported_hdr_types: vec![],
            peak_refresh_rate: 0.0,
            vsync_rate: 0.0,
            app_vsync_offset: 0,
            sf_vsync_offset: 0,
            presentation_deadline: 0,
            group: -1,
            output_type: 0,
        }
    }
}

impl SfDisplayMode {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.id);
            write_marked(p, &self.resolution, |s, p| s.write(p));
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
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut m = SfDisplayMode::default();
            if has_more(p, end) {
                m.id = p.read_i32()?;
            }
            if has_more(p, end) {
                m.resolution = read_marked(p, SfSize::read)?;
            }
            if has_more(p, end) {
                m.x_dpi = p.read_f32()?;
            }
            if has_more(p, end) {
                m.y_dpi = p.read_f32()?;
            }
            if has_more(p, end) {
                m.supported_hdr_types = p.read_i32_array()?.unwrap_or_default();
            }
            if has_more(p, end) {
                m.peak_refresh_rate = p.read_f32()?;
            }
            if has_more(p, end) {
                m.vsync_rate = p.read_f32()?;
            }
            if has_more(p, end) {
                m.app_vsync_offset = p.read_i64()?;
            }
            if has_more(p, end) {
                m.sf_vsync_offset = p.read_i64()?;
            }
            if has_more(p, end) {
                m.presentation_deadline = p.read_i64()?;
            }
            if has_more(p, end) {
                m.group = p.read_i32()?;
            }
            if has_more(p, end) {
                m.output_type = p.read_i32()?;
            }
            Ok(m)
        })
    }
}

/// `android.gui.DynamicDisplayInfo`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DynamicDisplayInfo {
    pub supported_display_modes: Vec<SfDisplayMode>,
    pub active_display_mode_id: i32,
    pub render_frame_rate: f32,
    pub supported_color_modes: Vec<i32>,
    pub active_color_mode: i32,
    pub hdr_capabilities: SfHdrCapabilities,
    pub auto_low_latency_mode_supported: bool,
    pub game_content_type_supported: bool,
    pub preferred_boot_display_mode: i32,
    pub has_arr_support: bool,
    /// `FrameRateCategoryRate { float normal; float high; }`.
    pub frame_rate_category_rate: (f32, f32),
    pub supported_refresh_rates: Vec<f32>,
}

impl DynamicDisplayInfo {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.supported_display_modes.len() as i32);
            for m in &self.supported_display_modes {
                write_marked(p, m, |m, p| m.write(p));
            }
            p.write_i32(self.active_display_mode_id);
            p.write_f32(self.render_frame_rate);
            p.write_i32_array(Some(&self.supported_color_modes));
            p.write_i32(self.active_color_mode);
            write_marked(p, &self.hdr_capabilities, |h, p| h.write(p));
            p.write_bool(self.auto_low_latency_mode_supported);
            p.write_bool(self.game_content_type_supported);
            p.write_i32(self.preferred_boot_display_mode);
            p.write_bool(self.has_arr_support);
            write_marked(p, &self.frame_rate_category_rate, |r, p| {
                write_aidl_struct(p, |p| {
                    p.write_f32(r.0);
                    p.write_f32(r.1);
                })
            });
            write_f32_array(p, Some(&self.supported_refresh_rates));
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut d = DynamicDisplayInfo::default();
            if has_more(p, end) {
                let n = p.read_i32()?;
                if n < 0 || (n as usize) > p.data_avail() / 4 {
                    return Err(BAD_VALUE);
                }
                for _ in 0..n {
                    d.supported_display_modes.push(read_marked(p, SfDisplayMode::read)?);
                }
            }
            if has_more(p, end) {
                d.active_display_mode_id = p.read_i32()?;
            }
            if has_more(p, end) {
                d.render_frame_rate = p.read_f32()?;
            }
            if has_more(p, end) {
                d.supported_color_modes = p.read_i32_array()?.unwrap_or_default();
            }
            if has_more(p, end) {
                d.active_color_mode = p.read_i32()?;
            }
            if has_more(p, end) {
                d.hdr_capabilities = read_marked(p, SfHdrCapabilities::read)?;
            }
            if has_more(p, end) {
                d.auto_low_latency_mode_supported = p.read_bool()?;
            }
            if has_more(p, end) {
                d.game_content_type_supported = p.read_bool()?;
            }
            if has_more(p, end) {
                d.preferred_boot_display_mode = p.read_i32()?;
            }
            if has_more(p, end) {
                d.has_arr_support = p.read_bool()?;
            }
            if has_more(p, end) {
                d.frame_rate_category_rate = read_marked(p, |p| {
                    read_aidl_struct(p, |p, _| Ok((p.read_f32()?, p.read_f32()?)))
                })?;
            }
            if has_more(p, end) {
                d.supported_refresh_rates = read_f32_array(p)?.unwrap_or_default();
            }
            Ok(d)
        })
    }
}

/// `android.gui.StaticDisplayInfo { DisplayConnectionType connectionType; int port; float density;
/// boolean secure; @nullable DeviceProductInfo deviceProductInfo; Rotation installOrientation;
/// int screenPartStatus; }`. `deviceProductInfo` (a union-bearing parcelable) is kept as the raw
/// bytes after its size word, not interpreted.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticDisplayInfo {
    /// `DisplayConnectionType`: `Internal = 0, External = 1`.
    pub connection_type: i32,
    pub port: i32,
    pub density: f32,
    pub secure: bool,
    pub device_product_info_raw: Option<Vec<u8>>,
    pub install_orientation: i32,
    pub screen_part_status: i32,
}

impl Default for StaticDisplayInfo {
    fn default() -> Self {
        StaticDisplayInfo {
            connection_type: 0,
            port: -1,
            density: 0.0,
            secure: false,
            device_product_info_raw: None,
            install_orientation: 0,
            screen_part_status: 0,
        }
    }
}

impl StaticDisplayInfo {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.connection_type);
            p.write_i32(self.port);
            p.write_f32(self.density);
            p.write_bool(self.secure);
            match &self.device_product_info_raw {
                None => p.write_i32(0),
                Some(raw) => {
                    p.write_i32(1);
                    p.write_i32(4 + raw.len() as i32);
                    p.write_bytes_padded(raw);
                }
            }
            p.write_i32(self.install_orientation);
            p.write_i32(self.screen_part_status);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut s = StaticDisplayInfo::default();
            if has_more(p, end) {
                s.connection_type = p.read_i32()?;
            }
            if has_more(p, end) {
                s.port = p.read_i32()?;
            }
            if has_more(p, end) {
                s.density = p.read_f32()?;
            }
            if has_more(p, end) {
                s.secure = p.read_bool()?;
            }
            if has_more(p, end) {
                if p.read_i32()? != 0 {
                    let pos = p.data_position();
                    let dend = p.read_parcelable_end()?.ok_or(BAD_VALUE)?;
                    s.device_product_info_raw = Some(p.data()[pos + 4..dend].to_vec());
                    p.skip_to(dend)?;
                }
            }
            if has_more(p, end) {
                s.install_orientation = p.read_i32()?;
            }
            if has_more(p, end) {
                s.screen_part_status = p.read_i32()?;
            }
            Ok(s)
        })
    }
}

/// Reply body of `getStaticDisplayInfo`/`getDynamicDisplayInfo*`/`getDisplayState` (after the
/// `int32 0` status header): `1` + the struct.
pub fn write_parcelable_return<T>(p: &mut Parcel, v: &T, w: impl FnOnce(&T, &mut Parcel)) {
    p.write_i32(0); // binder::Status::ok()
    p.write_i32(1);
    w(v, p);
}

/// `getPhysicalDisplayIds` reply: status ok, `int32 n`, n x int64 (`PhysicalDisplayId` values).
pub fn write_physical_display_ids(p: &mut Parcel, ids: &[u64]) {
    p.write_i32(0);
    p.write_i64_array(Some(&ids.iter().map(|x| *x as i64).collect::<Vec<_>>()));
}
pub fn read_physical_display_ids(p: &mut Parcel) -> PResult<Vec<u64>> {
    rbbinder::Status::read_header(p).map_err(|_| BAD_VALUE)?;
    Ok(p.read_i64_array()?.unwrap_or_default().into_iter().map(|x| x as u64).collect())
}

/// `getPhysicalDisplayToken(long)` reply: status ok + nullable strong binder.
pub fn write_nullable_binder_reply(p: &mut Parcel, b: Option<&SpIBinder>) {
    p.write_i32(0);
    p.write_strong_binder(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_display_info_roundtrip() {
        let d = DynamicDisplayInfo {
            supported_display_modes: vec![SfDisplayMode { id: 1, resolution: SfSize { width: 1080, height: 2340 }, x_dpi: 420.0, y_dpi: 420.0, peak_refresh_rate: 60.0, vsync_rate: 60.0, app_vsync_offset: 1, sf_vsync_offset: 2, presentation_deadline: 3, group: 0, ..Default::default() }],
            active_display_mode_id: 1,
            render_frame_rate: 60.0,
            supported_color_modes: vec![0],
            active_color_mode: 0,
            hdr_capabilities: SfHdrCapabilities::default(),
            auto_low_latency_mode_supported: false,
            game_content_type_supported: false,
            preferred_boot_display_mode: -1,
            has_arr_support: false,
            frame_rate_category_rate: (60.0, 120.0),
            supported_refresh_rates: vec![60.0],
        };
        let mut p = Parcel::new();
        d.write(&mut p);
        let n = p.data_size();
        p.rewind();
        let b = DynamicDisplayInfo::read(&mut p).unwrap();
        assert_eq!(p.data_position(), n);
        assert_eq!(b, d);
    }

    #[test]
    fn size_and_state_golden() {
        let mut p = Parcel::new();
        SfDisplayState { layer_stack: 0, orientation: 1, layer_stack_space_rect: SfSize { width: 1080, height: 2340 } }.write(&mut p);
        // [size 28][layerStack][orientation][1][size 12][w][h]
        assert_eq!(words(&p), vec![28, 0, 1, 1, 12, 1080, 2340]);
        p.rewind();
        assert_eq!(SfDisplayState::read(&mut p).unwrap().layer_stack_space_rect.height, 2340);
    }

    #[test]
    fn static_info_with_opaque_product_info() {
        let s = StaticDisplayInfo { connection_type: 0, port: 0, density: 2.625, secure: true, device_product_info_raw: Some(vec![1, 2, 3, 4]), install_orientation: 0, screen_part_status: 0 };
        let mut p = Parcel::new();
        s.write(&mut p);
        p.rewind();
        let b = StaticDisplayInfo::read(&mut p).unwrap();
        assert_eq!(b, s);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn display_ids_reply() {
        let mut p = Parcel::new();
        write_physical_display_ids(&mut p, &[0x1234_5678_9abc]);
        assert_eq!(words(&p), vec![0, 1, 0x5678_9abcu32 as i32, 0x1234]);
        p.rewind();
        assert_eq!(read_physical_display_ids(&mut p).unwrap(), vec![0x1234_5678_9abc]);
    }
}
