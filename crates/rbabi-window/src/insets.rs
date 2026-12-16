//! Insets-related Parcelables (Android 16 QPR2):
//! `InsetsState`, `InsetsSource`, `InsetsSourceControl` (+ `.Array`), `InsetsFrameProvider`
//! (+ `InsetsSizeOverride`), `ImeTracker.Token`, `DisplayCutout` (+ `ParcelableWrapper`),
//! `RoundedCorners`/`RoundedCorner`, `DisplayShape`, `PrivacyIndicatorBounds`.
//!
//! All layouts are read from frameworks/base/core/java/android/view/*.java; each `impl` names the
//! `writeToParcel` line it follows. Java `writeTypedObject(x)` = int32 0 (null) or int32 1 + data;
//! `writeTypedArray` = int32 length (-1 null) + one typed object per element
//! (see `crate::util`).

use rbabi_base::Point;
use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, Parcelable};
use rbbinder::parcelable::{read_typed_object, write_typed_object};

use crate::geometry::{Insets, Rect};
use crate::surface::SurfaceControl;
use crate::util::*;

// ---- WindowInsets.Type ---------------------------------------------------------------------

/// `WindowInsets.Type` bits (frameworks/base/core/java/android/view/WindowInsets.java:1893).
pub mod insets_type {
    pub const STATUS_BARS: i32 = 1 << 0;
    pub const NAVIGATION_BARS: i32 = 1 << 1;
    pub const CAPTION_BAR: i32 = 1 << 2;
    pub const IME: i32 = 1 << 3;
    pub const SYSTEM_GESTURES: i32 = 1 << 4;
    pub const MANDATORY_SYSTEM_GESTURES: i32 = 1 << 5;
    pub const TAPPABLE_ELEMENT: i32 = 1 << 6;
    pub const DISPLAY_CUTOUT: i32 = 1 << 7;
    pub const SYSTEM_OVERLAYS: i32 = 1 << 8;
    pub const ALL: i32 = (1 << 9) - 1;
    /// `Type.defaultVisible()` = `ALL & ~IME` (WindowInsets.java:1928).
    pub const DEFAULT_VISIBLE: i32 = ALL & !IME;
    /// `Type.systemBars()` (WindowInsets.java:2137): STATUS_BARS | NAVIGATION_BARS | CAPTION_BAR | SYSTEM_OVERLAYS.
    pub const SYSTEM_BARS: i32 = STATUS_BARS | NAVIGATION_BARS | CAPTION_BAR | SYSTEM_OVERLAYS;
}

/// `InsetsSource.createId` / `getType` / `getIndex` (InsetsSource.java:657): the id packs
/// `owner hash (16 bits) | index (11 bits) << 5 | log2(type) (5 bits)`.
pub fn insets_source_id(owner_hash: i32, index: i32, type_: i32) -> i32 {
    ((owner_hash % (1 << 16)) << 16) + (index << 5) + type_.trailing_zeros() as i32
}
pub fn insets_source_type(id: i32) -> i32 {
    1 << (id & 31)
}
pub fn insets_source_index(id: i32) -> i32 {
    (id & 65535) >> 5
}
/// `InsetsSource.ID_IME` is `createId(null, 0, ime())` with `System.identityHashCode(null) == 0`.
pub const ID_IME: i32 = insets_type::IME.trailing_zeros() as i32; // 3

// ---- InsetsSource --------------------------------------------------------------------------

/// `InsetsSource.FLAG_*` (InsetsSource.java:87).
pub mod insets_source_flags {
    pub const SUPPRESS_SCRIM: i32 = 1;
    pub const INSETS_ROUNDED_CORNER: i32 = 1 << 1;
    pub const FORCE_CONSUMING: i32 = 1 << 2;
    pub const ANIMATE_RESIZING: i32 = 1 << 3;
    pub const FORCE_CONSUMING_OPAQUE_CAPTION_BAR: i32 = 1 << 4;
    pub const INVALID: i32 = 1 << 5;
}

#[derive(Debug, Clone, PartialEq)]
pub struct InsetsSource {
    pub id: i32,
    pub type_: i32,
    pub frame: Rect,
    pub visible_frame: Option<Rect>,
    pub visible: bool,
    pub flags: i32,
    /// `InternalInsetsSide` hint (0 = none).
    pub side_hint: i32,
    /// `mBoundingRects` (`Rect[]`, null allowed).
    pub bounding_rects: Option<Vec<Option<Rect>>>,
    pub attached_insets: Option<Insets>,
}

impl InsetsSource {
    /// `new InsetsSource(id, type)`: empty frame, `visible = defaultVisible() & type != 0`.
    pub fn new(id: i32, type_: i32) -> Self {
        InsetsSource {
            id,
            type_,
            frame: Rect::default(),
            visible_frame: None,
            visible: insets_type::DEFAULT_VISIBLE & type_ != 0,
            flags: 0,
            side_hint: 0,
            bounding_rects: None,
            attached_insets: None,
        }
    }
}

impl Parcelable for InsetsSource {
    /// InsetsSource.java:806 `writeToParcel`.
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        p.write_i32(self.type_);
        self.frame.write_to_parcel(p);
        match &self.visible_frame {
            Some(r) => {
                p.write_i32(1);
                r.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        p.write_bool(self.visible);
        p.write_i32(self.flags);
        p.write_i32(self.side_hint);
        write_typed_array(p, self.bounding_rects.as_deref());
        match &self.attached_insets {
            Some(i) => {
                p.write_i32(1);
                i.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
    }
    /// InsetsSource.java:794 `InsetsSource(Parcel)`.
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let id = p.read_i32()?;
        let type_ = p.read_i32()?;
        let frame = Rect::read_from_parcel(p)?;
        let visible_frame = if p.read_i32()? != 0 { Some(Rect::read_from_parcel(p)?) } else { None };
        let visible = p.read_bool()?;
        let flags = p.read_i32()?;
        let side_hint = p.read_i32()?;
        let bounding_rects = read_typed_array::<Rect>(p)?;
        let attached_insets = if p.read_i32()? != 0 { Some(Insets::read_from_parcel(p)?) } else { None };
        Ok(InsetsSource { id, type_, frame, visible_frame, visible, flags, side_hint, bounding_rects, attached_insets })
    }
}

// ---- DisplayCutout, RoundedCorners, DisplayShape, PrivacyIndicatorBounds -------------------

/// `DisplayCutout.CutoutPathParserInfo` fields as written by `writeCutoutToParcel`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CutoutPathParserInfo {
    pub display_width: i32,
    pub display_height: i32,
    pub physical_display_width: i32,
    pub physical_display_height: i32,
    pub density: f32,
    pub cutout_spec: Option<String>,
    pub rotation: i32,
    pub scale: f32,
    pub physical_pixel_display_size_ratio: f32,
}

/// A real `DisplayCutout` (not `NO_CUTOUT`).
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayCutout {
    pub safe_insets: Rect,
    /// `Bounds.getRects()`: always 4 (left, top, right, bottom).
    pub bounds: [Rect; 4],
    pub waterfall_insets: Insets,
    pub path_info: CutoutPathParserInfo,
    pub side_overrides: Option<Vec<i32>>,
}

/// What `DisplayCutout.ParcelableWrapper` carries (DisplayCutout.java:1454
/// `writeCutoutToParcel`): `-1` null, `0` the `NO_CUTOUT` singleton (reference compare in Java,
/// so only the singleton gets the short form), `1` + payload otherwise.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum CutoutParcel {
    Null,
    #[default]
    NoCutout,
    Cutout(DisplayCutout),
}

impl Parcelable for CutoutParcel {
    fn write_to_parcel(&self, p: &mut Parcel) {
        match self {
            CutoutParcel::Null => p.write_i32(-1),
            CutoutParcel::NoCutout => p.write_i32(0),
            CutoutParcel::Cutout(c) => {
                p.write_i32(1);
                write_typed_object(p, Some(&c.safe_insets));
                write_typed_array_nn(p, Some(&c.bounds[..]));
                write_typed_object(p, Some(&c.waterfall_insets));
                let i = &c.path_info;
                p.write_i32(i.display_width);
                p.write_i32(i.display_height);
                p.write_i32(i.physical_display_width);
                p.write_i32(i.physical_display_height);
                p.write_f32(i.density);
                p.write_string16(i.cutout_spec.as_deref());
                p.write_i32(i.rotation);
                p.write_f32(i.scale);
                p.write_f32(i.physical_pixel_display_size_ratio);
                p.write_i32_array(c.side_overrides.as_deref());
            }
        }
    }
    /// DisplayCutout.java:1504 `readCutoutFromParcel`.
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        match p.read_i32()? {
            -1 => return Ok(CutoutParcel::Null),
            0 => return Ok(CutoutParcel::NoCutout),
            _ => {}
        }
        let safe_insets = read_typed_object::<Rect>(p)?.ok_or(BAD_VALUE)?;
        // `in.readTypedArray(bounds, Rect.CREATOR)` requires length == 4
        let n = p.read_i32()?;
        if n != 4 {
            return Err(BAD_VALUE);
        }
        let mut bounds = [Rect::default(); 4];
        for b in &mut bounds {
            *b = read_typed_object::<Rect>(p)?.ok_or(BAD_VALUE)?;
        }
        let waterfall_insets = read_typed_object::<Insets>(p)?.unwrap_or(Insets::NONE);
        let path_info = CutoutPathParserInfo {
            display_width: p.read_i32()?,
            display_height: p.read_i32()?,
            physical_display_width: p.read_i32()?,
            physical_display_height: p.read_i32()?,
            density: p.read_f32()?,
            cutout_spec: p.read_string16()?,
            rotation: p.read_i32()?,
            scale: p.read_f32()?,
            physical_pixel_display_size_ratio: p.read_f32()?,
        };
        let side_overrides = p.read_i32_array()?;
        Ok(CutoutParcel::Cutout(DisplayCutout { safe_insets, bounds, waterfall_insets, path_info, side_overrides }))
    }
}

/// `android.view.RoundedCorner` (RoundedCorner.java:215): `position, radius, center.x, center.y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedCorner {
    pub position: i32,
    pub radius: i32,
    pub center: Point,
}

impl RoundedCorner {
    /// `new RoundedCorner(position)`: radius 0 at (0,0) (RoundedCorner.java:82).
    pub fn none(position: i32) -> Self {
        RoundedCorner { position, radius: 0, center: Point { x: 0, y: 0 } }
    }
}

impl Parcelable for RoundedCorner {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.position);
        p.write_i32(self.radius);
        p.write_i32(self.center.x);
        p.write_i32(self.center.y);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RoundedCorner {
            position: p.read_i32()?,
            radius: p.read_i32()?,
            center: Point { x: p.read_i32()?, y: p.read_i32()? },
        })
    }
}

/// `android.view.RoundedCorners` (RoundedCorners.java:587): `0` when equal to
/// `NO_ROUNDED_CORNERS` (four radius-0 corners at positions 0..3), else `1` + a typed array of
/// the four corners (TL, TR, BR, BL).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedCorners {
    pub corners: [RoundedCorner; 4],
}

impl RoundedCorners {
    pub const NONE: RoundedCorners = RoundedCorners {
        corners: [
            RoundedCorner { position: 0, radius: 0, center: Point { x: 0, y: 0 } },
            RoundedCorner { position: 1, radius: 0, center: Point { x: 0, y: 0 } },
            RoundedCorner { position: 2, radius: 0, center: Point { x: 0, y: 0 } },
            RoundedCorner { position: 3, radius: 0, center: Point { x: 0, y: 0 } },
        ],
    };
}

impl Default for RoundedCorners {
    fn default() -> Self {
        Self::NONE
    }
}

impl Parcelable for RoundedCorners {
    fn write_to_parcel(&self, p: &mut Parcel) {
        if *self == Self::NONE {
            p.write_i32(0);
        } else {
            p.write_i32(1);
            write_typed_array_nn(p, Some(&self.corners[..]));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? == 0 {
            return Ok(Self::NONE);
        }
        // readTypedArray(new RoundedCorner[4]) fails unless the length is 4
        if p.read_i32()? != 4 {
            return Err(BAD_VALUE);
        }
        let mut corners = Self::NONE.corners;
        for c in &mut corners {
            *c = read_typed_object::<RoundedCorner>(p)?.ok_or(BAD_VALUE)?;
        }
        Ok(RoundedCorners { corners })
    }
}

/// `android.view.DisplayShape` (DisplayShape.java:247). `NONE` is spec `""`, all zeros except
/// scale 1.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayShape {
    pub spec: String,
    pub display_width: i32,
    pub display_height: i32,
    pub physical_pixel_display_size_ratio: f32,
    pub rotation: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub scale: f32,
}

impl DisplayShape {
    pub fn none() -> Self {
        DisplayShape {
            spec: String::new(),
            display_width: 0,
            display_height: 0,
            physical_pixel_display_size_ratio: 0.0,
            rotation: 0,
            offset_x: 0,
            offset_y: 0,
            scale: 1.0,
        }
    }
}

impl Parcelable for DisplayShape {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_string8(p, Some(&self.spec));
        p.write_i32(self.display_width);
        p.write_i32(self.display_height);
        p.write_f32(self.physical_pixel_display_size_ratio);
        p.write_i32(self.rotation);
        p.write_i32(self.offset_x);
        p.write_i32(self.offset_y);
        p.write_f32(self.scale);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(DisplayShape {
            spec: read_string8(p)?.unwrap_or_default(),
            display_width: p.read_i32()?,
            display_height: p.read_i32()?,
            physical_pixel_display_size_ratio: p.read_f32()?,
            rotation: p.read_i32()?,
            offset_x: p.read_i32()?,
            offset_y: p.read_i32()?,
            scale: p.read_f32()?,
        })
    }
}

/// `android.view.PrivacyIndicatorBounds` (PrivacyIndicatorBounds.java:195):
/// `writeTypedArray(mStaticBounds)` (4 entries, elements may be null) then `writeInt(mRotation)`.
#[derive(Debug, Clone, PartialEq)]
pub struct PrivacyIndicatorBounds {
    pub static_bounds: Vec<Option<Rect>>,
    pub rotation: i32,
}

impl Default for PrivacyIndicatorBounds {
    /// `new PrivacyIndicatorBounds()`: `new Rect[4]` (all null), rotation 0.
    fn default() -> Self {
        PrivacyIndicatorBounds { static_bounds: vec![None; 4], rotation: 0 }
    }
}

impl Parcelable for PrivacyIndicatorBounds {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_typed_array(p, Some(&self.static_bounds[..]));
        p.write_i32(self.rotation);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PrivacyIndicatorBounds {
            static_bounds: read_typed_array::<Rect>(p)?.ok_or(BAD_VALUE)?,
            rotation: p.read_i32()?,
        })
    }
}

// ---- InsetsState ---------------------------------------------------------------------------

/// `SequenceUtils.getInitSeq()` (android/util/SequenceUtils.java:58) = `Integer.MIN_VALUE`.
pub const INIT_SEQ: i32 = i32::MIN;

/// `android.view.InsetsState` (InsetsState.java:859). `sources` must be ordered by ascending
/// `id` (a `SparseArray`): `valueAt(i)` order is what is written.
#[derive(Debug, Clone, PartialEq)]
pub struct InsetsState {
    pub display_frame: Rect,
    pub display_cutout: CutoutParcel,
    pub rounded_corners: Option<RoundedCorners>,
    pub rounded_corner_frame: Rect,
    pub privacy_indicator_bounds: Option<PrivacyIndicatorBounds>,
    pub display_shape: Option<DisplayShape>,
    pub seq: i32,
    pub sources: Vec<InsetsSource>,
}

impl Default for InsetsState {
    /// `new InsetsState()` (InsetsState.java:78..): empty frame, `NO_CUTOUT`,
    /// `NO_ROUNDED_CORNERS`, default privacy bounds, `DisplayShape.NONE`, seq `INIT_SEQ`.
    fn default() -> Self {
        InsetsState {
            display_frame: Rect::default(),
            display_cutout: CutoutParcel::NoCutout,
            rounded_corners: Some(RoundedCorners::NONE),
            rounded_corner_frame: Rect::default(),
            privacy_indicator_bounds: Some(PrivacyIndicatorBounds::default()),
            display_shape: Some(DisplayShape::none()),
            seq: INIT_SEQ,
            sources: Vec::new(),
        }
    }
}

impl InsetsState {
    /// Adds/replaces a source keeping the `SparseArray` ordering.
    pub fn put_source(&mut self, s: InsetsSource) {
        match self.sources.binary_search_by_key(&s.id, |x| x.id) {
            Ok(i) => self.sources[i] = s,
            Err(i) => self.sources.insert(i, s),
        }
    }
}

impl Parcelable for InsetsState {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.display_frame.write_to_parcel(p);
        self.display_cutout.write_to_parcel(p);
        write_typed_object(p, self.rounded_corners.as_ref());
        self.rounded_corner_frame.write_to_parcel(p);
        write_typed_object(p, self.privacy_indicator_bounds.as_ref());
        write_typed_object(p, self.display_shape.as_ref());
        p.write_i32(self.seq);
        p.write_i32(self.sources.len() as i32);
        for s in &self.sources {
            write_typed_object(p, Some(s));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let display_frame = Rect::read_from_parcel(p)?;
        let display_cutout = CutoutParcel::read_from_parcel(p)?;
        let rounded_corners = read_typed_object::<RoundedCorners>(p)?;
        let rounded_corner_frame = Rect::read_from_parcel(p)?;
        let privacy_indicator_bounds = read_typed_object::<PrivacyIndicatorBounds>(p)?;
        let display_shape = read_typed_object::<DisplayShape>(p)?;
        let seq = p.read_i32()?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let mut sources = Vec::new();
        for _ in 0..n {
            // `in.readTypedObject(InsetsSource.CREATOR)` then `source.getId()`: a null NPEs in Java.
            sources.push(read_typed_object::<InsetsSource>(p)?.ok_or(BAD_VALUE)?);
        }
        Ok(InsetsState { display_frame, display_cutout, rounded_corners, rounded_corner_frame, privacy_indicator_bounds, display_shape, seq, sources })
    }
}

// ---- ImeTracker.Token ----------------------------------------------------------------------

/// `ImeTracker.Token` (frameworks/base/core/java/android/view/inputmethod/ImeTracker.java:743):
/// `writeLong(mId)`, `writeString8(mTag)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeTrackerToken {
    pub id: i64,
    pub tag: String,
}

impl Parcelable for ImeTrackerToken {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.id);
        write_string8(p, Some(&self.tag));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ImeTrackerToken { id: p.read_i64()?, tag: read_string8(p)?.unwrap_or_default() })
    }
}

// ---- InsetsSourceControl -------------------------------------------------------------------

/// `android.view.InsetsSourceControl` (InsetsSourceControl.java:196 `writeToParcel`).
///
/// Note the parcel carries no `mParcelableFlags` field; that Java field only decides whether the
/// leash is released locally after writing (`PARCELABLE_WRITE_RETURN_VALUE`).
#[derive(Debug, Clone)]
pub struct InsetsSourceControl {
    pub id: i32,
    pub type_: i32,
    pub leash: Option<SurfaceControl>,
    pub initially_visible: bool,
    pub surface_position: Point,
    pub insets_hint: Insets,
    pub skip_animation_once: bool,
    pub ime_stats_token: Option<ImeTrackerToken>,
}

impl Parcelable for InsetsSourceControl {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        p.write_i32(self.type_);
        write_typed_object(p, self.leash.as_ref());
        p.write_bool(self.initially_visible);
        write_typed_object(p, Some(&self.surface_position));
        write_typed_object(p, Some(&self.insets_hint));
        p.write_bool(self.skip_animation_once);
        write_typed_object(p, self.ime_stats_token.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InsetsSourceControl {
            id: p.read_i32()?,
            type_: p.read_i32()?,
            leash: read_typed_object::<SurfaceControl>(p)?,
            initially_visible: p.read_bool()?,
            surface_position: read_typed_object::<Point>(p)?.ok_or(BAD_VALUE)?,
            insets_hint: read_typed_object::<Insets>(p)?.ok_or(BAD_VALUE)?,
            skip_animation_once: p.read_bool()?,
            ime_stats_token: read_typed_object::<ImeTrackerToken>(p)?,
        })
    }
}

/// `InsetsSourceControl.Array` (InsetsSourceControl.java:391): `writeTypedArray(mControls)`
/// (null array allowed, null elements allowed), then `writeInt(mSeq)`.
#[derive(Debug, Clone)]
pub struct InsetsSourceControlArray {
    pub controls: Option<Vec<Option<InsetsSourceControl>>>,
    pub seq: i32,
}

impl Default for InsetsSourceControlArray {
    /// `new InsetsSourceControl.Array()`: null controls, `getInitSeq()`.
    fn default() -> Self {
        InsetsSourceControlArray { controls: None, seq: INIT_SEQ }
    }
}

impl Parcelable for InsetsSourceControlArray {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_typed_array(p, self.controls.as_deref());
        p.write_i32(self.seq);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InsetsSourceControlArray { controls: read_typed_array::<InsetsSourceControl>(p)?, seq: p.read_i32()? })
    }
}

// ---- InsetsFrameProvider -------------------------------------------------------------------

/// `InsetsFrameProvider.InsetsSizeOverride` (InsetsFrameProvider.java:`writeToParcel` at the end of file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsetsSizeOverride {
    pub window_type: i32,
    pub insets_size: Option<Insets>,
}

impl Parcelable for InsetsSizeOverride {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.window_type);
        write_typed_object(p, self.insets_size.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InsetsSizeOverride { window_type: p.read_i32()?, insets_size: read_typed_object::<Insets>(p)? })
    }
}

/// `android.view.InsetsFrameProvider` (InsetsFrameProvider.java `writeToParcel`):
/// `id, source, flags, insetsSize (typed), insetsSizeOverrides (typed array),
/// arbitraryRectangle (typed), minimalInsetsSizeInDisplayCutoutSafe (typed), boundingRects
/// (typed array)`.
#[derive(Debug, Clone, PartialEq)]
pub struct InsetsFrameProvider {
    pub id: i32,
    /// `SOURCE_DISPLAY = 0 .. SOURCE_ATTACHED_CONTAINER_BOUNDS = 4`; default `SOURCE_FRAME = 2`.
    pub source: i32,
    pub flags: i32,
    pub insets_size: Option<Insets>,
    pub insets_size_overrides: Option<Vec<Option<InsetsSizeOverride>>>,
    pub arbitrary_rectangle: Option<Rect>,
    pub minimal_insets_size_in_display_cutout_safe: Option<Insets>,
    pub bounding_rects: Option<Vec<Option<Rect>>>,
}

impl InsetsFrameProvider {
    pub const SOURCE_FRAME: i32 = 2;
    pub fn new(id: i32) -> Self {
        InsetsFrameProvider {
            id,
            source: Self::SOURCE_FRAME,
            flags: 0,
            insets_size: None,
            insets_size_overrides: None,
            arbitrary_rectangle: None,
            minimal_insets_size_in_display_cutout_safe: None,
            bounding_rects: None,
        }
    }
}

impl Parcelable for InsetsFrameProvider {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        p.write_i32(self.source);
        p.write_i32(self.flags);
        write_typed_object(p, self.insets_size.as_ref());
        write_typed_array(p, self.insets_size_overrides.as_deref());
        write_typed_object(p, self.arbitrary_rectangle.as_ref());
        write_typed_object(p, self.minimal_insets_size_in_display_cutout_safe.as_ref());
        write_typed_array(p, self.bounding_rects.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InsetsFrameProvider {
            id: p.read_i32()?,
            source: p.read_i32()?,
            flags: p.read_i32()?,
            insets_size: read_typed_object::<Insets>(p)?,
            insets_size_overrides: read_typed_array::<InsetsSizeOverride>(p)?,
            arbitrary_rectangle: read_typed_object::<Rect>(p)?,
            minimal_insets_size_in_display_cutout_safe: read_typed_object::<Insets>(p)?,
            bounding_rects: read_typed_array::<Rect>(p)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt<T: Parcelable + PartialEq + std::fmt::Debug>(v: &T) -> Vec<i32> {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        let w = words(&p);
        p.rewind();
        let back = T::read_from_parcel(&mut p).unwrap();
        assert_eq!(&back, v);
        assert_eq!(p.data_avail(), 0, "reader consumed everything");
        w
    }

    #[test]
    fn insets_source_layout() {
        let mut s = InsetsSource::new(0x10000, insets_type::STATUS_BARS);
        s.frame = Rect::new(0, 0, 1080, 63);
        s.visible_frame = Some(Rect::new(1, 2, 3, 4));
        s.flags = insets_source_flags::FORCE_CONSUMING;
        s.bounding_rects = Some(vec![Some(Rect::new(5, 6, 7, 8)), None]);
        s.attached_insets = Some(Insets::new(9, 10, 11, 12));
        assert!(s.visible, "status bars are default-visible");
        // InsetsSource.java:806: id, type, frame(4), 1+visibleFrame(4), visible, flags, sideHint,
        // typedArray(len 2: [1,rect(4)], [0]), 1 + insets(4)
        let expect = vec![
            0x10000, 1, 0, 0, 1080, 63, 1, 1, 2, 3, 4, 1, 4, 0, 2, 1, 5, 6, 7, 8, 0, 1, 9, 10, 11, 12,
        ];
        assert_eq!(rt(&s), expect);
        // a bare source
        let b = InsetsSource::new(3, insets_type::IME);
        assert!(!b.visible, "IME is not default-visible");
        // id, type, frame0000, 0 (no visible frame), visible=0, flags, sideHint, -1 (null array), 0
        assert_eq!(rt(&b), vec![3, 8, 0, 0, 0, 0, 0, 0, 0, 0, -1, 0]);
    }

    #[test]
    fn insets_ids() {
        assert_eq!(insets_source_id(0, 0, insets_type::IME), ID_IME);
        let id = insets_source_id(0x1234, 5, insets_type::NAVIGATION_BARS);
        assert_eq!(id, (0x1234 << 16) + (5 << 5) + 1);
        assert_eq!(insets_source_type(id), insets_type::NAVIGATION_BARS);
        assert_eq!(insets_source_index(id), 5);
        assert_eq!(insets_type::SYSTEM_BARS, 263);
        assert_eq!(insets_type::DEFAULT_VISIBLE, 0x1f7);
    }

    #[test]
    fn default_insets_state_is_the_java_default() {
        // InsetsState.java:859: frame(4), cutout 0 (NO_CUTOUT), 0 (NO_ROUNDED_CORNERS as typed obj:
        // 1 then the RoundedCorners parcel which is a single 0), cornerFrame(4), 1 + privacy
        // (typed array len 4 of nulls, rotation 0), 1 + DisplayShape.NONE, seq MIN_VALUE, 0 sources.
        let st = InsetsState::default();
        let mut expect = vec![0, 0, 0, 0, 0];
        expect.extend([1, 0]); // typed object marker, RoundedCorners variant 0
        expect.extend([0, 0, 0, 0]);
        expect.extend([1, 4, 0, 0, 0, 0, 0]); // marker, array len 4, four nulls, rotation
        expect.push(1); // DisplayShape marker
        expect.extend(s8(""));
        expect.extend([0, 0]);
        expect.push(0f32.to_bits() as i32);
        expect.extend([0, 0, 0]);
        expect.push(1.0f32.to_bits() as i32);
        expect.push(i32::MIN);
        expect.push(0);
        assert_eq!(rt(&st), expect);
    }

    #[test]
    fn insets_state_with_sources_and_cutout() {
        let mut st = InsetsState::default();
        st.display_frame = Rect::new(0, 0, 1080, 2340);
        st.put_source(InsetsSource::new(5, insets_type::NAVIGATION_BARS));
        st.put_source(InsetsSource::new(2, insets_type::STATUS_BARS));
        assert_eq!(st.sources.iter().map(|s| s.id).collect::<Vec<_>>(), vec![2, 5], "SparseArray order");
        st.display_cutout = CutoutParcel::Cutout(DisplayCutout {
            safe_insets: Rect::new(0, 80, 0, 0),
            bounds: [Rect::new(0, 0, 0, 0), Rect::new(400, 0, 680, 80), Rect::new(0, 0, 0, 0), Rect::new(0, 0, 0, 0)],
            waterfall_insets: Insets::NONE,
            path_info: CutoutPathParserInfo {
                display_width: 1080,
                display_height: 2340,
                physical_display_width: 1080,
                physical_display_height: 2340,
                density: 2.625,
                cutout_spec: Some("M 0,0 z".into()),
                rotation: 1,
                scale: 1.0,
                physical_pixel_display_size_ratio: 1.0,
            },
            side_overrides: None,
        });
        rt(&st);
    }

    #[test]
    fn cutout_variants_and_layout() {
        // -1 null, 0 NO_CUTOUT
        assert_eq!(rt(&CutoutParcel::Null), vec![-1]);
        assert_eq!(rt(&CutoutParcel::NoCutout), vec![0]);
        let c = DisplayCutout {
            safe_insets: Rect::new(1, 2, 3, 4),
            bounds: [Rect::new(10, 11, 12, 13), Rect::new(0, 0, 0, 0), Rect::new(0, 0, 0, 0), Rect::new(0, 0, 0, 0)],
            waterfall_insets: Insets::new(1, 1, 1, 1),
            path_info: CutoutPathParserInfo { display_width: 100, display_height: 200, physical_display_width: 100, physical_display_height: 200, density: 1.0, cutout_spec: None, rotation: 0, scale: 1.0, physical_pixel_display_size_ratio: 1.0 },
            side_overrides: Some(vec![1, 2]),
        };
        let w = rt(&CutoutParcel::Cutout(c));
        // DisplayCutout.java:1460..1473
        let mut e = vec![1];
        e.extend([1, 1, 2, 3, 4]); // typed safeInsets
        e.extend([4]); // typed array length
        e.extend([1, 10, 11, 12, 13]);
        for _ in 0..3 {
            e.extend([1, 0, 0, 0, 0]);
        }
        e.extend([1, 1, 1, 1, 1]); // waterfall typed insets
        e.extend([100, 200, 100, 200]);
        e.push(1.0f32.to_bits() as i32);
        e.push(-1); // null String16 spec
        e.push(0);
        e.push(1.0f32.to_bits() as i32);
        e.push(1.0f32.to_bits() as i32);
        e.extend([2, 1, 2]); // intArray
        assert_eq!(w, e);
    }

    #[test]
    fn rounded_corners() {
        assert_eq!(rt(&RoundedCorners::NONE), vec![0]);
        let rc = RoundedCorners {
            corners: [
                RoundedCorner { position: 0, radius: 40, center: Point { x: 40, y: 40 } },
                RoundedCorner { position: 1, radius: 40, center: Point { x: 1040, y: 40 } },
                RoundedCorner { position: 2, radius: 40, center: Point { x: 1040, y: 2300 } },
                RoundedCorner { position: 3, radius: 40, center: Point { x: 40, y: 2300 } },
            ],
        };
        let w = rt(&rc);
        assert_eq!(&w[..8], &[1, 4, 1, 0, 40, 40, 40, 1]); // variant, len, [marker, corner...]
    }

    #[test]
    fn display_shape_and_privacy() {
        let ds = DisplayShape { spec: "M0,0".into(), display_width: 1, display_height: 2, physical_pixel_display_size_ratio: 1.5, rotation: 3, offset_x: 4, offset_y: 5, scale: 2.0 };
        let w = rt(&ds);
        let mut e = s8("M0,0");
        e.extend([1, 2, 1.5f32.to_bits() as i32, 3, 4, 5, 2.0f32.to_bits() as i32]);
        assert_eq!(w, e);
        let pb = PrivacyIndicatorBounds { static_bounds: vec![Some(Rect::new(1, 2, 3, 4)), None, None, None], rotation: 1 };
        assert_eq!(rt(&pb), vec![4, 1, 1, 2, 3, 4, 0, 0, 0, 1]);
    }

    #[test]
    fn ime_token() {
        let t = ImeTrackerToken { id: 0x1_0000_0002, tag: "CLIENT:ab12".into() };
        let w = rt(&t);
        let mut e = vec![2, 1];
        e.extend(s8("CLIENT:ab12"));
        assert_eq!(w, e);
    }

    #[test]
    fn source_control_and_array() {
        let c = InsetsSourceControl {
            id: 1,
            type_: 1,
            leash: None,
            initially_visible: true,
            surface_position: Point { x: 0, y: 63 },
            insets_hint: Insets::new(0, 63, 0, 0),
            skip_animation_once: false,
            ime_stats_token: None,
        };
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        // id, type, 0 (no leash), visible, 1+point, 1+insets, skip, 0 (no token)
        assert_eq!(words(&p), vec![1, 1, 0, 1, 1, 0, 63, 1, 0, 63, 0, 0, 0, 0]);
        let arr = InsetsSourceControlArray { controls: Some(vec![Some(c.clone())]), seq: 5 };
        let mut p = Parcel::new();
        arr.write_to_parcel(&mut p);
        let w = words(&p);
        assert_eq!(&w[..2], &[1, 1]);
        assert_eq!(*w.last().unwrap(), 5);
        p.rewind();
        let b = InsetsSourceControlArray::read_from_parcel(&mut p).unwrap();
        assert_eq!(b.seq, 5);
        assert_eq!(b.controls.unwrap()[0].as_ref().unwrap().surface_position, Point { x: 0, y: 63 });
        // default: null array + MIN_VALUE seq
        let mut p = Parcel::new();
        InsetsSourceControlArray::default().write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![-1, i32::MIN]);
    }

    #[test]
    fn frame_provider() {
        let mut f = InsetsFrameProvider::new(0x100);
        f.insets_size = Some(Insets::new(0, 10, 0, 0));
        f.insets_size_overrides = Some(vec![Some(InsetsSizeOverride { window_type: 2, insets_size: None })]);
        f.arbitrary_rectangle = Some(Rect::new(1, 2, 3, 4));
        let w = rt(&f);
        // id, source=2, flags, 1+insets, array(1: [1, type, 0]), 1+rect, 0 minimal, -1 bounding
        assert_eq!(w, vec![0x100, 2, 0, 1, 0, 10, 0, 0, 1, 1, 2, 0, 1, 1, 2, 3, 4, 0, -1]);
    }
}
