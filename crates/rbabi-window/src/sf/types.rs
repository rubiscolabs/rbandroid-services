//! Building blocks of the SurfaceFlinger client protocol (frameworks/native/libs/gui,
//! libs/ui, libs/input): small AIDL parcelables, `LightFlattenable`s and `Parcelable`s.
//!
//! ## Conventions used throughout (libbinder, frameworks/native/libs/binder)
//!
//! * `Parcel::writeParcelable(const Parcelable&)` = `int32 1` + `writeToParcel`
//!   (Parcel.h `kNonNullParcelableFlag`, `writeData(const Parcelable&)`).
//! * `Parcel::writeParcelableVector` / `writeData(vector<Parcelable>)` = `int32 n` + each element
//!   as `writeParcelable` (marker + data).
//! * An AIDL structured parcelable's `writeToParcel` = `int32 size` (from the size word itself) + fields;
//!   a *nested non-null* AIDL parcelable member is written with `writeParcelable` (marker 1 first).
//!   UNVERIFIED for the C++ AIDL generator (its output is not in the checkout) but it is the same
//!   as the Java backend's `writeTypedObject` and libbinder's `writeData`, and the only layout that
//!   interoperates with the Java/Rust backends.
//! * `LightFlattenable<T>`: `int32 flattenedSize` if `!isFixedSize()` (Region, HdrMetadata),
//!   else nothing (Rect, StretchEffect); then the payload padded to 4 (`Parcel::write(LightFlattenable)`,
//!   Parcel.h:1597).
//! * `Flattenable<T>` (GraphicBuffer, Fence): `int32 size, int32 fdCount`, the payload, then each fd as
//!   a `writeDupFileDescriptor` (Parcel.cpp:1887).
//! * `writeByte(int8)`, `writeBool` = a whole `int32`.
//! * `writeUtf8AsUtf16(std::string)` = a String16 (`int32` UTF-16 length, units, NUL).

use std::os::fd::{AsFd, OwnedFd};

use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::geometry::Rect;
use crate::util::*;

/// `int32 n + n * int64`/`uint64` (`Parcel::writeUint64Vector` / `writeInt64Vector`).
pub fn write_u64_vec(p: &mut Parcel, v: &[u64]) {
    p.write_i32(v.len() as i32);
    for x in v {
        p.write_u64(*x);
    }
}
pub fn read_u64_vec(p: &mut Parcel) -> PResult<Vec<u64>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(vec![]);
    }
    if (n as usize) > p.data_avail() / 8 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| p.read_u64()).collect()
}

/// A `size_t`-ish count read as `uint32` with a sanity bound (`SAFE_PARCEL_READ_SIZE`).
pub fn read_count(p: &mut Parcel, min_elem_bytes: usize) -> PResult<usize> {
    let n = p.read_u32()? as usize;
    if n > p.data_avail() / min_elem_bytes.max(1) + 1 {
        return Err(BAD_VALUE);
    }
    Ok(n)
}

// ---- Rect (libui, LightFlattenablePod: 16 fixed bytes) and FloatRect ---------------------------

pub fn write_ui_rect(p: &mut Parcel, r: &Rect) {
    p.write_i32(r.left);
    p.write_i32(r.top);
    p.write_i32(r.right);
    p.write_i32(r.bottom);
}
pub fn read_ui_rect(p: &mut Parcel) -> PResult<Rect> {
    Ok(Rect::new(p.read_i32()?, p.read_i32()?, p.read_i32()?, p.read_i32()?))
}

/// `FloatRect` in `layer_state_t` fields (`crop`, `clientDrawnCornerRadiusCrop`) is written as four
/// floats in the order **top, left, bottom, right** (LayerState.cpp:106).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl FloatRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        FloatRect { left, top, right, bottom }
    }
    pub fn write_tlbr(&self, p: &mut Parcel) {
        p.write_f32(self.top);
        p.write_f32(self.left);
        p.write_f32(self.bottom);
        p.write_f32(self.right);
    }
    pub fn read_tlbr(p: &mut Parcel) -> PResult<Self> {
        let top = p.read_f32()?;
        let left = p.read_f32()?;
        let bottom = p.read_f32()?;
        let right = p.read_f32()?;
        Ok(FloatRect { left, top, right, bottom })
    }
}

// ---- libui Region -------------------------------------------------------------------------------

/// `android::Region` (frameworks/native/libs/ui/Region.cpp:823), a `LightFlattenable` of variable
/// size: `int32 byteSize`, then `uint32 count` and `count` Rects (16 bytes each).
///
/// `mStorage` keeps the rectangles of the region **followed by the bounds rectangle** when the
/// region is not a single rectangle: an empty region is `[ (0,0,0,0) ]`, a one-rectangle region is
/// `[ r ]`, a region of n >= 2 rectangles is `[ r1 .. rn, bounds ]` (so a count of 2 is never valid).
/// The rectangles must be sorted in y-bands (`Region::validate`), which `from_rects` checks.
#[derive(Debug, Clone, PartialEq)]
pub struct SfRegion {
    pub storage: Vec<Rect>,
}

impl Default for SfRegion {
    fn default() -> Self {
        SfRegion { storage: vec![Rect::new(0, 0, 0, 0)] }
    }
}

impl SfRegion {
    pub fn empty() -> Self {
        Self::default()
    }
    pub fn from_rect(r: Rect) -> Self {
        SfRegion { storage: vec![r] }
    }
    /// Builds a region from rectangles already in canonical band order (sorted by top, then left,
    /// rectangles of one band share top and bottom and do not overlap). `None` if not canonical.
    pub fn from_rects(rects: &[Rect]) -> Option<Self> {
        match rects.len() {
            0 => return Some(Self::empty()),
            1 => return Some(Self::from_rect(rects[0])),
            _ => {}
        }
        let mut b = rects[0];
        for w in rects.windows(2) {
            let (prev, cur) = (w[0], w[1]);
            // `Rect::operator<`: by top, then left
            if (prev.top, prev.left) >= (cur.top, cur.left) {
                return None;
            }
            if cur.top == prev.top {
                if cur.bottom != prev.bottom || cur.left < prev.right {
                    return None;
                }
            } else if cur.top < prev.bottom {
                return None;
            }
            b.left = b.left.min(cur.left);
            b.top = b.top.min(cur.top);
            b.right = b.right.max(cur.right);
            b.bottom = b.bottom.max(cur.bottom);
        }
        let mut storage = rects.to_vec();
        storage.push(b);
        Some(SfRegion { storage })
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32((4 + 16 * self.storage.len()) as i32);
        p.write_u32(self.storage.len() as u32);
        for r in &self.storage {
            write_ui_rect(p, r);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let size = p.read_i32()?;
        if size < 4 {
            return Err(BAD_VALUE);
        }
        let n = p.read_u32()? as usize;
        if size as usize != 4 + 16 * n || n == 0 || n == 2 || (n as usize) > p.data_avail() / 16 {
            return Err(BAD_VALUE);
        }
        let storage = (0..n).map(|_| read_ui_rect(p)).collect::<PResult<Vec<_>>>()?;
        Ok(SfRegion { storage })
    }
}

// ---- HdrMetadata (LightFlattenable, variable) ------------------------------------------------------

/// `android::HdrMetadata` (frameworks/native/libs/gui/HdrMetadata.cpp): `uint32 validTypes`
/// (SMPTE2086 = 1, CTA861_3 = 2, HDR10PLUS = 4), then for each present type its data:
/// `smpte2086` = 10 floats (red xy, green xy, blue xy, white xy, maxLuminance, minLuminance),
/// `cta8613` = 2 floats (maxContentLightLevel, maxFrameAverageLightLevel), `hdr10plus` =
/// `uint32 n` + n bytes. Written in `layer_state_t` through `Parcel::write(LightFlattenable)`,
/// i.e. with an `int32` byte size in front.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HdrMetadata {
    pub valid_types: u32,
    pub smpte2086: [f32; 10],
    pub cta8613: [f32; 2],
    pub hdr10plus: Vec<u8>,
}

impl HdrMetadata {
    fn flat_size(&self) -> usize {
        let mut s = 4;
        if self.valid_types & 1 != 0 {
            s += 40;
        }
        if self.valid_types & 2 != 0 {
            s += 8;
        }
        if self.valid_types & 4 != 0 {
            s += 4 + self.hdr10plus.len();
        }
        s
    }
    pub fn write(&self, p: &mut Parcel) {
        let size = self.flat_size();
        p.write_i32(size as i32);
        let mut b = Vec::with_capacity(size);
        b.extend_from_slice(&self.valid_types.to_le_bytes());
        if self.valid_types & 1 != 0 {
            for f in self.smpte2086 {
                b.extend_from_slice(&f.to_le_bytes());
            }
        }
        if self.valid_types & 2 != 0 {
            for f in self.cta8613 {
                b.extend_from_slice(&f.to_le_bytes());
            }
        }
        if self.valid_types & 4 != 0 {
            b.extend_from_slice(&(self.hdr10plus.len() as u32).to_le_bytes());
            b.extend_from_slice(&self.hdr10plus);
        }
        p.write_bytes_padded(&b);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let size = p.read_i32()?;
        if size < 4 {
            return Err(BAD_VALUE);
        }
        let raw = take_raw(p, size as usize)?;
        let mut h = HdrMetadata::default();
        h.valid_types = u32::from_le_bytes(raw[0..4].try_into().unwrap());
        let mut o = 4;
        let f = |o: usize| -> PResult<f32> {
            raw.get(o..o + 4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).ok_or(BAD_VALUE)
        };
        if h.valid_types & 1 != 0 {
            for i in 0..10 {
                h.smpte2086[i] = f(o)?;
                o += 4;
            }
        }
        if h.valid_types & 2 != 0 {
            for i in 0..2 {
                h.cta8613[i] = f(o)?;
                o += 4;
            }
        }
        if h.valid_types & 4 != 0 {
            let n = raw.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or(BAD_VALUE)? as usize;
            o += 4;
            h.hdr10plus = raw.get(o..o + n).ok_or(BAD_VALUE)?.to_vec();
        }
        Ok(h)
    }
}

// ---- StretchEffect (LightFlattenablePod, 40 bytes, no size prefix) -------------------------------

/// `android::StretchEffect` (frameworks/native/libs/ui/include/ui/StretchEffect.h): `width, height,
/// vectorX, vectorY, maxAmountX, maxAmountY`, `mappedChildBounds` as a `FloatRect`
/// (left, top, right, bottom), all floats, written raw.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StretchEffect {
    pub width: f32,
    pub height: f32,
    pub vector_x: f32,
    pub vector_y: f32,
    pub max_amount_x: f32,
    pub max_amount_y: f32,
    pub mapped_child_bounds: [f32; 4],
}

impl StretchEffect {
    pub fn write(&self, p: &mut Parcel) {
        for f in [self.width, self.height, self.vector_x, self.vector_y, self.max_amount_x, self.max_amount_y] {
            p.write_f32(f);
        }
        for f in self.mapped_child_bounds {
            p.write_f32(f);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let mut s = StretchEffect::default();
        s.width = p.read_f32()?;
        s.height = p.read_f32()?;
        s.vector_x = p.read_f32()?;
        s.vector_y = p.read_f32()?;
        s.max_amount_x = p.read_f32()?;
        s.max_amount_y = p.read_f32()?;
        for i in 0..4 {
            s.mapped_child_bounds[i] = p.read_f32()?;
        }
        Ok(s)
    }
}

// ---- small AIDL parcelables --------------------------------------------------------------------------

/// `android.gui.Vec2`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_f32(self.x);
            p.write_f32(self.y);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut v = Vec2::default();
            if has_more(p, end) {
                v.x = p.read_f32()?;
            }
            if has_more(p, end) {
                v.y = p.read_f32()?;
            }
            Ok(v)
        })
    }
}

/// `android.gui.CornerRadiiData` / `gui::CornerRadii`: four `Vec2` (topLeft, topRight, bottomLeft,
/// bottomRight), each a non-null nested parcelable (marker 1 + sized struct).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CornerRadii {
    pub top_left: Vec2,
    pub top_right: Vec2,
    pub bottom_left: Vec2,
    pub bottom_right: Vec2,
}

impl CornerRadii {
    pub fn uniform(r: f32) -> Self {
        let v = Vec2 { x: r, y: r };
        CornerRadii { top_left: v, top_right: v, bottom_left: v, bottom_right: v }
    }
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            for v in [&self.top_left, &self.top_right, &self.bottom_left, &self.bottom_right] {
                p.write_i32(1);
                v.write(p);
            }
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut c = CornerRadii::default();
            for v in [&mut c.top_left, &mut c.top_right, &mut c.bottom_left, &mut c.bottom_right] {
                if has_more(p, end) {
                    if p.read_i32()? == 0 {
                        return Err(UNEXPECTED_NULL);
                    }
                    *v = Vec2::read(p)?;
                }
            }
            Ok(c)
        })
    }
}

/// `android.gui.BorderSettings { float strokeWidth; int color; }`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderSettings {
    pub stroke_width: f32,
    pub color: i32,
}

impl BorderSettings {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_f32(self.stroke_width);
            p.write_i32(self.color);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut b = BorderSettings::default();
            if has_more(p, end) {
                b.stroke_width = p.read_f32()?;
            }
            if has_more(p, end) {
                b.color = p.read_i32()?;
            }
            Ok(b)
        })
    }
}

/// `android.gui.BoxShadowSettings.BoxShadowParams { float blurRadius, spreadRadius; int color;
/// float offsetX, offsetY; }`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoxShadowParams {
    pub blur_radius: f32,
    pub spread_radius: f32,
    pub color: i32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// `android.gui.BoxShadowSettings { BoxShadowParams[] boxShadows = {}; }`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BoxShadowSettings {
    pub box_shadows: Vec<BoxShadowParams>,
}

impl BoxShadowSettings {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i32(self.box_shadows.len() as i32);
            for s in &self.box_shadows {
                p.write_i32(1);
                write_aidl_struct(p, |p| {
                    p.write_f32(s.blur_radius);
                    p.write_f32(s.spread_radius);
                    p.write_i32(s.color);
                    p.write_f32(s.offset_x);
                    p.write_f32(s.offset_y);
                });
            }
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut b = BoxShadowSettings::default();
            if has_more(p, end) {
                let n = p.read_i32()?;
                if n < 0 || (n as usize) > p.data_avail() / 4 {
                    return Err(BAD_VALUE);
                }
                for _ in 0..n {
                    if p.read_i32()? == 0 {
                        return Err(UNEXPECTED_NULL);
                    }
                    b.box_shadows.push(read_aidl_struct(p, |p, _| {
                        Ok(BoxShadowParams {
                            blur_radius: p.read_f32()?,
                            spread_radius: p.read_f32()?,
                            color: p.read_i32()?,
                            offset_x: p.read_f32()?,
                            offset_y: p.read_f32()?,
                        })
                    })?);
                }
            }
            Ok(b)
        })
    }
}

/// `android.gui.EdgeExtensionParameters { boolean extendRight, extendLeft, extendTop, extendBottom; }`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeExtensionParameters {
    pub extend_right: bool,
    pub extend_left: bool,
    pub extend_top: bool,
    pub extend_bottom: bool,
}

impl EdgeExtensionParameters {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_bool(self.extend_right);
            p.write_bool(self.extend_left);
            p.write_bool(self.extend_top);
            p.write_bool(self.extend_bottom);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut e = EdgeExtensionParameters::default();
            for f in [&mut e.extend_right, &mut e.extend_left, &mut e.extend_top, &mut e.extend_bottom] {
                if has_more(p, end) {
                    *f = p.read_bool()?;
                }
            }
            Ok(e)
        })
    }
}

/// `android.gui.TrustedPresentationThresholds { float minAlpha = -1; float minFractionRendered = -1;
/// int stabilityRequirementMs = 0; }`.
#[derive(Debug, Clone, Copy, PartialEq)]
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

impl TrustedPresentationThresholds {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_f32(self.min_alpha);
            p.write_f32(self.min_fraction_rendered);
            p.write_i32(self.stability_requirement_ms);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut t = Self::default();
            if has_more(p, end) {
                t.min_alpha = p.read_f32()?;
            }
            if has_more(p, end) {
                t.min_fraction_rendered = p.read_f32()?;
            }
            if has_more(p, end) {
                t.stability_requirement_ms = p.read_i32()?;
            }
            Ok(t)
        })
    }
}

/// `gui::LayerMetadata` (frameworks/native/libs/gui/LayerMetadata.cpp:56, hand-written in C++, the
/// AIDL declaration only points at it): `int32 n`, then per entry `uint32 key` and a
/// `std::vector<uint8_t>` (`int32 len` + bytes padded).
///
/// Keys (LayerMetadata.h / SurfaceControl.java): `METADATA_OWNER_UID = 1`, `METADATA_WINDOW_TYPE = 2`,
/// `METADATA_TASK_ID = 3`, `METADATA_MOUSE_CURSOR = 4`, `METADATA_ACCESSIBILITY_ID = 5`,
/// `METADATA_OWNER_PID = 6`, `METADATA_DEQUEUE_TIME = 7`, `METADATA_GAME_MODE = 8`; int values are
/// the raw 4 little-endian bytes (`LayerMetadata::setInt32`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LayerMetadata {
    pub entries: Vec<(u32, Vec<u8>)>,
}

impl LayerMetadata {
    pub const OWNER_UID: u32 = 1;
    pub const WINDOW_TYPE: u32 = 2;
    pub const TASK_ID: u32 = 3;
    pub fn set_i32(&mut self, key: u32, v: i32) {
        let bytes = v.to_le_bytes().to_vec();
        match self.entries.iter_mut().find(|e| e.0 == key) {
            Some(e) => e.1 = bytes,
            None => self.entries.push((key, bytes)),
        }
        self.entries.sort_by_key(|e| e.0); // std::unordered_map is unordered; any order is accepted
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.entries.len() as i32);
        for (k, v) in &self.entries {
            p.write_u32(*k);
            p.write_byte_array(Some(v));
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 8 {
            return Err(BAD_VALUE);
        }
        let mut m = LayerMetadata::default();
        for _ in 0..n {
            let k = p.read_u32()?;
            let v = p.read_byte_array()?.unwrap_or_default();
            m.entries.push((k, v));
        }
        Ok(m)
    }
}

/// `android.gui.FrameTimelineInfo` (AIDL): `long vsyncId = -1; int inputEventId = 0;
/// long startTimeNanos = 0; boolean useForRefreshRateSelection = false;
/// long skippedFrameVsyncId = -1; long skippedFrameStartTimeNanos = 0;`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTimelineInfo {
    pub vsync_id: i64,
    pub input_event_id: i32,
    pub start_time_nanos: i64,
    pub use_for_refresh_rate_selection: bool,
    pub skipped_frame_vsync_id: i64,
    pub skipped_frame_start_time_nanos: i64,
}

impl Default for FrameTimelineInfo {
    fn default() -> Self {
        FrameTimelineInfo {
            vsync_id: -1,
            input_event_id: 0,
            start_time_nanos: 0,
            use_for_refresh_rate_selection: false,
            skipped_frame_vsync_id: -1,
            skipped_frame_start_time_nanos: 0,
        }
    }
}

impl FrameTimelineInfo {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_i64(self.vsync_id);
            p.write_i32(self.input_event_id);
            p.write_i64(self.start_time_nanos);
            p.write_bool(self.use_for_refresh_rate_selection);
            p.write_i64(self.skipped_frame_vsync_id);
            p.write_i64(self.skipped_frame_start_time_nanos);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut f = Self::default();
            if has_more(p, end) {
                f.vsync_id = p.read_i64()?;
            }
            if has_more(p, end) {
                f.input_event_id = p.read_i32()?;
            }
            if has_more(p, end) {
                f.start_time_nanos = p.read_i64()?;
            }
            if has_more(p, end) {
                f.use_for_refresh_rate_selection = p.read_bool()?;
            }
            if has_more(p, end) {
                f.skipped_frame_vsync_id = p.read_i64()?;
            }
            if has_more(p, end) {
                f.skipped_frame_start_time_nanos = p.read_i64()?;
            }
            Ok(f)
        })
    }
}

/// `android::CallbackId` (ITransactionCompletedListener.cpp, hand-written Parcelable):
/// `int64 id`, `int32 type` (`ON_COMPLETE = 0`, `ON_COMMIT = 1`). Not sized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallbackId {
    pub id: i64,
    pub type_: i32,
}

impl CallbackId {
    pub const ON_COMPLETE: i32 = 0;
    pub const ON_COMMIT: i32 = 1;
    pub fn write(&self, p: &mut Parcel) {
        p.write_i64(self.id);
        p.write_i32(self.type_);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(CallbackId { id: p.read_i64()?, type_: p.read_i32()? })
    }
}

/// `writeParcelableVector<CallbackId>`: `int32 n` + (`int32 1` + CallbackId) each.
pub fn write_callback_ids(p: &mut Parcel, v: &[CallbackId]) {
    p.write_i32(v.len() as i32);
    for c in v {
        p.write_i32(1);
        c.write(p);
    }
}
pub fn read_callback_ids(p: &mut Parcel) -> PResult<Vec<CallbackId>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(vec![]);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::new();
    for _ in 0..n {
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        v.push(CallbackId::read(p)?);
    }
    Ok(v)
}

/// `android::ListenerCallbacks` as `layer_state_t::listeners` stores them (and
/// `TransactionListenerCallbacks` as `mFlattenedListenerCallbacks`): the listener binder
/// (`ITransactionCompletedListener`) and the callback ids to call it back with.
#[derive(Debug, Clone)]
pub struct ListenerCallbacks {
    pub listener: Option<SpIBinder>,
    pub callback_ids: Vec<CallbackId>,
}

/// `android.gui.FocusRequest`: `@nullable IBinder token; @utf8InCpp String windowName; long timestamp;
/// int displayId;` (frameworks/native/libs/gui/android/gui/FocusRequest.aidl).
#[derive(Debug, Clone)]
pub struct FocusRequest {
    pub token: Option<SpIBinder>,
    pub window_name: String,
    pub timestamp: i64,
    pub display_id: i32,
}

impl FocusRequest {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_strong_binder(self.token.as_ref());
            p.write_str16(&self.window_name);
            p.write_i64(self.timestamp);
            p.write_i32(self.display_id);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut f = FocusRequest { token: None, window_name: String::new(), timestamp: 0, display_id: 0 };
            if has_more(p, end) {
                f.token = p.read_strong_binder()?;
            }
            if has_more(p, end) {
                f.window_name = p.read_str16()?;
            }
            if has_more(p, end) {
                f.timestamp = p.read_i64()?;
            }
            if has_more(p, end) {
                f.display_id = p.read_i32()?;
            }
            Ok(f)
        })
    }
}

/// `android.gui.EarlyWakeupInfo { @nullable IBinder token; @utf8InCpp String trace; boolean isStartRequest; }`.
#[derive(Debug, Clone)]
pub struct EarlyWakeupInfo {
    pub token: Option<SpIBinder>,
    pub trace: String,
    pub is_start_request: bool,
}

impl EarlyWakeupInfo {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_strong_binder(self.token.as_ref());
            p.write_str16(&self.trace);
            p.write_bool(self.is_start_request);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut e = EarlyWakeupInfo { token: None, trace: String::new(), is_start_request: false };
            if has_more(p, end) {
                e.token = p.read_strong_binder()?;
            }
            if has_more(p, end) {
                e.trace = p.read_str16()?;
            }
            if has_more(p, end) {
                e.is_start_request = p.read_bool()?;
            }
            Ok(e)
        })
    }
}

/// `android.gui.TransactionBarrier { String barrierToken; BarrierKind kind; }` with
/// `KIND_INVALID = 0, KIND_SIGNAL = 1, KIND_WAIT = 2` (the enum is `@Backing(type="int")` by default).
/// UNVERIFIED: the enum's backing type is not spelled out in the file (AIDL default is `byte`),
/// checked below by the golden test only against that reading: a `byte` enum is one int32 on the wire either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionBarrier {
    pub barrier_token: String,
    pub kind: i32,
}

impl TransactionBarrier {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_str16(&self.barrier_token);
            p.write_i32(self.kind);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut b = TransactionBarrier { barrier_token: String::new(), kind: 0 };
            if has_more(p, end) {
                b.barrier_token = p.read_str16()?;
            }
            if has_more(p, end) {
                b.kind = p.read_i32()?;
            }
            Ok(b)
        })
    }
}

/// `android.gui.InputApplicationInfo { @nullable IBinder token; @utf8InCpp String name;
/// long dispatchingTimeoutMillis; }`.
#[derive(Debug, Clone)]
pub struct InputApplicationInfo {
    pub token: Option<SpIBinder>,
    pub name: String,
    pub dispatching_timeout_millis: i64,
}

impl Default for InputApplicationInfo {
    fn default() -> Self {
        InputApplicationInfo { token: None, name: String::new(), dispatching_timeout_millis: 0 }
    }
}

impl InputApplicationInfo {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_strong_binder(self.token.as_ref());
            p.write_str16(&self.name);
            p.write_i64(self.dispatching_timeout_millis);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut i = InputApplicationInfo::default();
            if has_more(p, end) {
                i.token = p.read_strong_binder()?;
            }
            if has_more(p, end) {
                i.name = p.read_str16()?;
            }
            if has_more(p, end) {
                i.dispatching_timeout_millis = p.read_i64()?;
            }
            Ok(i)
        })
    }
}

// ---- CreateSurfaceResult ----------------------------------------------------------------------------------

/// `android.gui.CreateSurfaceResult { IBinder handle; int layerId; String layerName; int transformHint; }`
/// (the reply of `ISurfaceComposerClient.createSurface/mirrorSurface/mirrorDisplay`).
#[derive(Debug, Clone)]
pub struct CreateSurfaceResult {
    pub handle: Option<SpIBinder>,
    pub layer_id: i32,
    pub layer_name: String,
    pub transform_hint: i32,
}

impl CreateSurfaceResult {
    pub fn write(&self, p: &mut Parcel) {
        write_aidl_struct(p, |p| {
            p.write_strong_binder(self.handle.as_ref());
            p.write_i32(self.layer_id);
            p.write_str16(&self.layer_name);
            p.write_i32(self.transform_hint);
        });
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        read_aidl_struct(p, |p, end| {
            let mut r = CreateSurfaceResult { handle: None, layer_id: 0, layer_name: String::new(), transform_hint: 0 };
            if has_more(p, end) {
                r.handle = p.read_strong_binder()?;
            }
            if has_more(p, end) {
                r.layer_id = p.read_i32()?;
            }
            if has_more(p, end) {
                r.layer_name = p.read_str16()?;
            }
            if has_more(p, end) {
                r.transform_hint = p.read_i32()?;
            }
            Ok(r)
        })
    }
}

// ---- GraphicBuffer / Fence (Flattenable with fds) and BufferData -------------------------------------------

/// A flattened `android::GraphicBuffer` (frameworks/native/libs/ui/GraphicBuffer.cpp:464): the 13
/// header words `'GB01', width, height, stride, format, layerCount, usage low, id high, id low,
/// generationNumber, numFds, numInts, usage high`, then `numInts` ints of the native handle; the
/// `numFds` descriptors travel as parcel file descriptors after the payload.
#[derive(Debug)]
pub struct GraphicBufferFlat {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: i32,
    pub layer_count: i32,
    pub usage: u64,
    pub id: u64,
    pub generation_number: i32,
    pub handle_ints: Vec<i32>,
    pub fds: Vec<OwnedFd>,
}

impl GraphicBufferFlat {
    /// `Parcel::write(const FlattenableHelperInterface&)`: `int32 len, int32 fdCount, payload, fds`.
    pub fn write(&self, p: &mut Parcel) {
        let len = (13 + self.handle_ints.len()) * 4;
        p.write_i32(len as i32);
        p.write_i32(self.fds.len() as i32);
        let mut w: Vec<i32> = vec![
            0x4742_3031, // 'GB01'
            self.width,
            self.height,
            self.stride,
            self.format,
            self.layer_count,
            self.usage as u32 as i32,
            (self.id >> 32) as i32,
            (self.id & 0xffff_ffff) as u32 as i32,
            self.generation_number,
            self.fds.len() as i32,
            self.handle_ints.len() as i32,
            (self.usage >> 32) as i32,
        ];
        w.extend(&self.handle_ints);
        for x in w {
            p.write_i32(x);
        }
        for fd in &self.fds {
            p.write_file_descriptor(fd.as_fd()).expect("dup");
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let len = p.read_i32()?;
        let nfd = p.read_i32()?;
        if len < 13 * 4 || len % 4 != 0 || nfd < 0 || (nfd as usize) > 1024 || (len as usize) > p.data_avail() {
            return Err(BAD_VALUE);
        }
        let n = (len / 4) as usize;
        let w = (0..n).map(|_| p.read_i32()).collect::<PResult<Vec<_>>>()?;
        if w[0] != 0x4742_3031 {
            return Err(rbbinder::status::BAD_TYPE);
        }
        let mut fds = Vec::new();
        for _ in 0..nfd {
            fds.push(p.read_file_descriptor()?);
        }
        Ok(GraphicBufferFlat {
            width: w[1],
            height: w[2],
            stride: w[3],
            format: w[4],
            layer_count: w[5],
            usage: (w[6] as u32 as u64) | ((w[12] as u32 as u64) << 32),
            id: ((w[7] as u32 as u64) << 32) | w[8] as u32 as u64,
            generation_number: w[9],
            handle_ints: w[13..].to_vec(),
            fds,
        })
    }
}

/// A flattened `android::Fence` (Fence.cpp:164): payload `uint32 fdCount (0 or 1)` and the fd.
#[derive(Debug)]
pub struct FenceFlat {
    pub fd: Option<OwnedFd>,
}

impl FenceFlat {
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(4);
        p.write_i32(self.fd.is_some() as i32);
        p.write_u32(self.fd.is_some() as u32);
        if let Some(fd) = &self.fd {
            p.write_file_descriptor(fd.as_fd()).expect("dup");
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? != 4 {
            return Err(BAD_VALUE);
        }
        let nfd = p.read_i32()?;
        let n = p.read_u32()?;
        if nfd != n as i32 || n > 1 {
            return Err(BAD_VALUE);
        }
        Ok(FenceFlat { fd: if n == 1 { Some(p.read_file_descriptor()?) } else { None } })
    }
}

/// `android::BufferData` (frameworks/native/libs/gui/LayerState.cpp:1058):
/// `int32 flags` (`BufferDataChange`: fenceChanged 1, frameNumberChanged 2, cachedBufferChanged 4),
/// `bool hasBuffer` + GraphicBuffer, `bool hasFence` + Fence, `uint64 frameNumber`,
/// `releaseBufferListener` binder, `releaseBufferEndpoint` binder, `cachedBuffer.token` binder,
/// `uint64 cachedBuffer.id`, `bool hasBarrier`, `uint64 barrierFrameNumber`, `uint32 producerId`,
/// `int64 dequeueTime`.
#[derive(Debug, Default)]
pub struct BufferData {
    pub flags: i32,
    pub buffer: Option<GraphicBufferFlat>,
    pub acquire_fence: Option<FenceFlat>,
    pub frame_number: u64,
    pub release_buffer_listener: Option<SpIBinder>,
    pub release_buffer_endpoint: Option<SpIBinder>,
    pub cached_buffer_token: Option<SpIBinder>,
    pub cached_buffer_id: u64,
    pub has_barrier: bool,
    pub barrier_frame_number: u64,
    pub producer_id: u32,
    pub dequeue_time: i64,
}

impl BufferData {
    /// `BufferData::writeToParcel` (without the `writeParcelable` marker).
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.flags);
        match &self.buffer {
            Some(b) => {
                p.write_bool(true);
                b.write(p);
            }
            None => p.write_bool(false),
        }
        match &self.acquire_fence {
            Some(f) => {
                p.write_bool(true);
                f.write(p);
            }
            None => p.write_bool(false),
        }
        p.write_u64(self.frame_number);
        p.write_strong_binder(self.release_buffer_listener.as_ref());
        p.write_strong_binder(self.release_buffer_endpoint.as_ref());
        p.write_strong_binder(self.cached_buffer_token.as_ref());
        p.write_u64(self.cached_buffer_id);
        p.write_bool(self.has_barrier);
        p.write_u64(self.barrier_frame_number);
        p.write_u32(self.producer_id);
        p.write_i64(self.dequeue_time);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let mut b = BufferData::default();
        b.flags = p.read_i32()?;
        if p.read_bool()? {
            b.buffer = Some(GraphicBufferFlat::read(p)?);
        }
        if p.read_bool()? {
            b.acquire_fence = Some(FenceFlat::read(p)?);
        }
        b.frame_number = p.read_u64()?;
        b.release_buffer_listener = p.read_strong_binder()?;
        b.release_buffer_endpoint = p.read_strong_binder()?;
        b.cached_buffer_token = p.read_strong_binder()?;
        b.cached_buffer_id = p.read_u64()?;
        b.has_barrier = p.read_bool()?;
        b.barrier_frame_number = p.read_u64()?;
        b.producer_id = p.read_u32()?;
        b.dequeue_time = p.read_i64()?;
        Ok(b)
    }
}

/// `gui::BufferReleaseChannel::ProducerEndpoint` (BufferReleaseChannel.cpp:260): String16 name,
/// then the socket fd (`writeUniqueFileDescriptor` = a plain parcel fd object).
#[derive(Debug)]
pub struct ProducerEndpoint {
    pub name: String,
    pub fd: OwnedFd,
}

impl ProducerEndpoint {
    pub fn write(&self, p: &mut Parcel) {
        p.write_str16(&self.name);
        p.write_file_descriptor(self.fd.as_fd()).expect("dup");
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(ProducerEndpoint { name: p.read_str16()?, fd: p.read_file_descriptor()? })
    }
}

/// `gui::DisplayLuts` (frameworks/native/libs/gui/DisplayLuts.cpp:67): the shared-memory fd, the
/// `offsets` (int32 vector), then `int32 n` entries of three int32 (`dimension, size, samplingKey`).
#[derive(Debug)]
pub struct DisplayLuts {
    pub fd: OwnedFd,
    pub offsets: Vec<i32>,
    pub lut_properties: Vec<(i32, i32, i32)>,
}

impl DisplayLuts {
    pub fn write(&self, p: &mut Parcel) {
        p.write_file_descriptor(self.fd.as_fd()).expect("dup");
        p.write_i32_array(Some(&self.offsets));
        p.write_i32(self.lut_properties.len() as i32);
        for (d, s, k) in &self.lut_properties {
            p.write_i32(*d);
            p.write_i32(*s);
            p.write_i32(*k);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let fd = p.read_file_descriptor()?;
        let offsets = p.read_i32_array()?.unwrap_or_default();
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 12 {
            return Err(BAD_VALUE);
        }
        let mut v = Vec::new();
        for _ in 0..n {
            v.push((p.read_i32()?, p.read_i32()?, p.read_i32()?));
        }
        Ok(DisplayLuts { fd, offsets, lut_properties: v })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_flatten_matches_libui() {
        // an empty Region: mStorage = [ (0,0,0,0) ] -> size 20, count 1, one rect
        let mut p = Parcel::new();
        SfRegion::empty().write(&mut p);
        assert_eq!(words(&p), vec![20, 1, 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(SfRegion::read(&mut p).unwrap(), SfRegion::empty());
        // one rect
        let mut p = Parcel::new();
        SfRegion::from_rect(Rect::new(0, 0, 100, 50)).write(&mut p);
        assert_eq!(words(&p), vec![20, 1, 0, 0, 100, 50]);
        // two rects + bounds (storage size 3)
        let r = SfRegion::from_rects(&[Rect::new(0, 0, 10, 10), Rect::new(0, 10, 5, 20)]).unwrap();
        assert_eq!(r.storage.len(), 3);
        assert_eq!(r.storage[2], Rect::new(0, 0, 10, 20));
        let mut p = Parcel::new();
        r.write(&mut p);
        assert_eq!(words(&p)[..2], [4 + 16 * 3, 3]);
        p.rewind();
        assert_eq!(SfRegion::read(&mut p).unwrap(), r);
        // overlapping bands are refused
        assert!(SfRegion::from_rects(&[Rect::new(0, 0, 10, 10), Rect::new(0, 5, 5, 20)]).is_none());
        // a stored count of 2 is never valid
        let mut p = parcel_of(&[36, 2, 0, 0, 1, 1, 0, 0, 1, 1]);
        assert!(SfRegion::read(&mut p).is_err());
    }

    #[test]
    fn hdr_metadata_and_stretch() {
        let mut p = Parcel::new();
        HdrMetadata::default().write(&mut p);
        assert_eq!(words(&p), vec![4, 0]); // size 4, validTypes 0
        let h = HdrMetadata { valid_types: 2 | 4, smpte2086: [0.0; 10], cta8613: [1000.0, 400.0], hdr10plus: vec![1, 2, 3] };
        let mut p = Parcel::new();
        h.write(&mut p);
        // size = 4 + 8 + 4 + 3 = 19, padded to 20 bytes
        assert_eq!(words(&p)[0], 19);
        assert_eq!(p.data_size(), 4 + 20);
        p.rewind();
        assert_eq!(HdrMetadata::read(&mut p).unwrap(), h);
        let mut p = Parcel::new();
        StretchEffect::default().write(&mut p);
        assert_eq!(p.data_size(), 40);
        p.rewind();
        assert_eq!(StretchEffect::read(&mut p).unwrap(), StretchEffect::default());
    }

    #[test]
    fn aidl_small_structs_golden() {
        let mut p = Parcel::new();
        CornerRadii::uniform(8.0).write(&mut p);
        let f = |x: f32| x.to_bits() as i32;
        // [size][ (1,[3 words: size,x,y])*4 ] = 1 + 4*(1 + 3) words
        let mut e = vec![68];
        for _ in 0..4 {
            e.extend([1, 12, f(8.0), f(8.0)]);
        }
        assert_eq!(words(&p), e);
        p.rewind();
        assert_eq!(CornerRadii::read(&mut p).unwrap(), CornerRadii::uniform(8.0));

        let mut p = Parcel::new();
        TrustedPresentationThresholds::default().write(&mut p);
        assert_eq!(words(&p), vec![16, f(-1.0), f(-1.0), 0]);
        let mut p = Parcel::new();
        BorderSettings { stroke_width: 1.0, color: -1 }.write(&mut p);
        assert_eq!(words(&p), vec![12, f(1.0), -1]);
        let mut p = Parcel::new();
        BoxShadowSettings::default().write(&mut p);
        assert_eq!(words(&p), vec![8, 0]);
        let mut p = Parcel::new();
        EdgeExtensionParameters { extend_right: true, ..Default::default() }.write(&mut p);
        assert_eq!(words(&p), vec![20, 1, 0, 0, 0]);
        let mut p = Parcel::new();
        FrameTimelineInfo::default().write(&mut p);
        // size, vsyncId(-1 as long), inputEventId, startTimeNanos long, useForRefreshRateSelection,
        // skippedFrameVsyncId long (-1), skippedFrameStartTimeNanos long
        assert_eq!(words(&p), vec![4 + 8 + 4 + 8 + 4 + 8 + 8, -1, -1, 0, 0, 0, 0, -1, -1, 0, 0]);
        p.rewind();
        assert_eq!(FrameTimelineInfo::read(&mut p).unwrap(), FrameTimelineInfo::default());
    }

    #[test]
    fn layer_metadata_and_callback_ids() {
        let mut m = LayerMetadata::default();
        m.set_i32(LayerMetadata::WINDOW_TYPE, 2);
        m.set_i32(LayerMetadata::OWNER_UID, 10123);
        let mut p = Parcel::new();
        m.write(&mut p);
        // n=2, (key=1, len 4, 10123), (key=2, len 4, 2)
        assert_eq!(words(&p), vec![2, 1, 4, 10123, 2, 4, 2]);
        p.rewind();
        assert_eq!(LayerMetadata::read(&mut p).unwrap(), m);
        let ids = vec![CallbackId { id: 7, type_: CallbackId::ON_COMMIT }, CallbackId { id: 8, type_: 0 }];
        let mut p = Parcel::new();
        write_callback_ids(&mut p, &ids);
        assert_eq!(words(&p), vec![2, 1, 7, 0, 1, 1, 8, 0, 0]);
        p.rewind();
        assert_eq!(read_callback_ids(&mut p).unwrap(), ids);
    }

    #[test]
    fn create_surface_result_golden() {
        let h = test_binder("Handle");
        let r = CreateSurfaceResult { handle: Some(h.clone()), layer_id: 12, layer_name: "L".into(), transform_hint: 0 };
        let mut p = Parcel::new();
        r.write(&mut p);
        let w = words(&p);
        let bw = binder_words();
        assert_eq!(w[0], ((1 + bw + 1 + s16("L").len() + 1) * 4) as i32);
        assert_eq!(w[1 + bw], 12);
        p.rewind();
        let b = CreateSurfaceResult::read(&mut p).unwrap();
        assert!(b.handle.unwrap().ptr_eq(&h));
        assert_eq!((b.layer_id, b.layer_name.as_str()), (12, "L"));
    }

    #[test]
    fn graphic_buffer_and_fence_flatten() {
        let g = GraphicBufferFlat { width: 1080, height: 2340, stride: 1088, format: 1, layer_count: 1, usage: 0x1_0000_0933, id: 0x0000_0007_0000_0002, generation_number: 0, handle_ints: vec![5, 6], fds: vec![] };
        let mut p = Parcel::new();
        g.write(&mut p);
        let w = words(&p);
        assert_eq!(&w[..4], &[15 * 4, 0, 0x4742_3031, 1080]);
        assert_eq!(w[8], 0x933); // usage low
        assert_eq!(w[9], 7); // id high
        assert_eq!(w[10], 2); // id low
        assert_eq!(w[13], 2); // numInts
        assert_eq!(w[14], 1); // usage high
        p.rewind();
        let b = GraphicBufferFlat::read(&mut p).unwrap();
        assert_eq!((b.usage, b.id, b.handle_ints.clone()), (0x1_0000_0933, 0x0000_0007_0000_0002, vec![5, 6]));
        let mut p = Parcel::new();
        FenceFlat { fd: None }.write(&mut p);
        assert_eq!(words(&p), vec![4, 0, 0]);
    }
}
