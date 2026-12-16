//! `android.widget.RemoteViews` (core/java/android/widget/RemoteViews.java, Android 16 QPR2).
//!
//! Wire, from `writeToParcel` (:9135) and the `RemoteViews(Parcel, HierarchyRootData, ApplicationInfo, int)`
//! constructor (:6424):
//!
//! ```text
//!   int32 mode   0 NORMAL, 1 HAS_LANDSCAPE_AND_PORTRAIT, 2 HAS_SIZED_REMOTEVIEWS
//!   [root only]  bitmap cache      typedList<Bitmap>: int N (-1 null) + N x (int 1, Bitmap)          (:2542, :2586)
//!                collection cache  int N + N x (int id, String8 uri, RemoteCollectionItems(attached)) (:1549)
//!   NORMAL:      typedObject<ApplicationInfo> (int 0 | 1 + squash marker + body), int hasIdealSize [+ SizeF],
//!                int layoutId, int viewId, int lightBackgroundLayoutId, int actionCount + N x (int tag, action)
//!   SIZED:       int N + N x child RemoteViews        LANDSCAPE_PORTRAIT: landscape, portrait (children)
//!   int mApplyFlags, long mProviderInstanceId, boolean mHasDrawInstructions
//! ```
//!
//! A *root* is a `RemoteViews` read straight from a parcel (or the first view of an unattached
//! `RemoteCollectionItems`); children (landscape/portrait, sized, `ViewGroupActionAdd`, attached collection
//! items) carry neither cache.
//!
//! What is **decoded** (typed): modes and layout ids, the bitmap cache, the collection cache, and the actions
//! that matter to a renderer: `ReflectionAction` (text, visibility, image resource, tint...: every value type),
//! `BitmapReflectionAction`, `SetOnClickResponse` / `SetOnCheckedChangeResponse` (PendingIntent, fill-in intent,
//! interaction type), `ViewGroupActionAdd` (recursively), `SetPendingIntentTemplate`, `SetOnStylusHandwritingResponse`,
//! the resource / attribute / complex-unit reflection actions, and every fixed-size int action (padding, layout
//! params, text size, drawable tint, ...). The remaining action classes (`SetRemoteViewsAdapterIntent`,
//! `TextViewDrawableAction`, `SetRemoteInputsAction`, `SetRippleDrawableColor`, `NightModeReflectionAction`,
//! `SetRemoteCollectionItemListAdapterAction`, `SetDrawInstructionAction`) are parsed for their extent and carried
//! as [`ViewAction::Raw`] regions (bytes + binders/fds), written back unchanged. The `ApplicationInfo` is carried raw
//! (a squash back reference is a relative distance) with the package name decoded.
//!
//! Flags consulted (`tools/android/aconfig.py get android/rootfs ...`): `android.appwidget.flags.draw_data_parcel`
//! = **true** (action tag 35 reads/writes `DrawInstructions`).

use rbabi_app::ApplicationInfo;
use rbabi_base::SizeF;
use rbabi_intent::{Intent, PendingIntent, Uri};
use rbbinder::status::*;
use rbbinder::{Parcel, Parcelable};

use crate::bitmap::Bitmap;
use crate::extras::Extras;
use crate::icon::Icon;
use crate::media::ColorStateList;
use crate::region::{Region, capture_with};
use crate::text::CharSeq;
use crate::util::*;

pub const MODE_NORMAL: i32 = 0;
pub const MODE_HAS_LANDSCAPE_AND_PORTRAIT: i32 = 1;
pub const MODE_HAS_SIZED_REMOTEVIEWS: i32 = 2;

const MAX_NESTED_VIEWS: usize = 10;
const MAX_INIT_VIEW_COUNT: i32 = 16;

// action tags (RemoteViews.java:246-275)
pub const SET_ON_CLICK_RESPONSE_TAG: i32 = 1;
pub const REFLECTION_ACTION_TAG: i32 = 2;
pub const SET_DRAWABLE_TINT_TAG: i32 = 3;
pub const VIEW_GROUP_ACTION_ADD_TAG: i32 = 4;
pub const VIEW_CONTENT_NAVIGATION_TAG: i32 = 5;
pub const SET_EMPTY_VIEW_ACTION_TAG: i32 = 6;
pub const VIEW_GROUP_ACTION_REMOVE_TAG: i32 = 7;
pub const SET_PENDING_INTENT_TEMPLATE_TAG: i32 = 8;
pub const SET_REMOTE_VIEW_ADAPTER_INTENT_TAG: i32 = 10;
pub const TEXT_VIEW_DRAWABLE_ACTION_TAG: i32 = 11;
pub const BITMAP_REFLECTION_ACTION_TAG: i32 = 12;
pub const TEXT_VIEW_SIZE_ACTION_TAG: i32 = 13;
pub const VIEW_PADDING_ACTION_TAG: i32 = 14;
pub const SET_REMOTE_INPUTS_ACTION_TAG: i32 = 18;
pub const LAYOUT_PARAM_ACTION_TAG: i32 = 19;
pub const SET_RIPPLE_DRAWABLE_COLOR_TAG: i32 = 21;
pub const SET_INT_TAG_TAG: i32 = 22;
pub const REMOVE_FROM_PARENT_ACTION_TAG: i32 = 23;
pub const RESOURCE_REFLECTION_ACTION_TAG: i32 = 24;
pub const COMPLEX_UNIT_DIMENSION_REFLECTION_ACTION_TAG: i32 = 25;
pub const SET_COMPOUND_BUTTON_CHECKED_TAG: i32 = 26;
pub const SET_RADIO_GROUP_CHECKED_TAG: i32 = 27;
pub const SET_VIEW_OUTLINE_RADIUS_TAG: i32 = 28;
pub const SET_ON_CHECKED_CHANGE_RESPONSE_TAG: i32 = 29;
pub const NIGHT_MODE_REFLECTION_ACTION_TAG: i32 = 30;
pub const SET_REMOTE_COLLECTION_ITEMS_ADAPTER_TAG: i32 = 31;
pub const ATTRIBUTE_REFLECTION_ACTION_TAG: i32 = 32;
pub const SET_REMOTE_ADAPTER_TAG: i32 = 33;
pub const SET_ON_STYLUS_HANDWRITING_RESPONSE_TAG: i32 = 34;
pub const SET_DRAW_INSTRUCTION_TAG: i32 = 35;

// BaseReflectionAction value types (:2726)
pub const R_BOOLEAN: i32 = 1;
pub const R_BYTE: i32 = 2;
pub const R_SHORT: i32 = 3;
pub const R_INT: i32 = 4;
pub const R_LONG: i32 = 5;
pub const R_FLOAT: i32 = 6;
pub const R_DOUBLE: i32 = 7;
pub const R_CHAR: i32 = 8;
pub const R_STRING: i32 = 9;
pub const R_CHAR_SEQUENCE: i32 = 10;
pub const R_URI: i32 = 11;
pub const R_BITMAP: i32 = 12;
pub const R_BUNDLE: i32 = 13;
pub const R_INTENT: i32 = 14;
pub const R_COLOR_STATE_LIST: i32 = 15;
pub const R_ICON: i32 = 16;
pub const R_BLEND_MODE: i32 = 17;
pub const R_INSTANT: i32 = 18;
pub const R_DURATION: i32 = 19;

/// The int-only actions: tag -> number of words after the tag (view id included).
fn simple_words(tag: i32) -> Option<usize> {
    Some(match tag {
        SET_DRAWABLE_TINT_TAG => 4,
        VIEW_CONTENT_NAVIGATION_TAG => 2,
        SET_EMPTY_VIEW_ACTION_TAG => 2,
        VIEW_GROUP_ACTION_REMOVE_TAG => 2,
        TEXT_VIEW_SIZE_ACTION_TAG => 3,
        VIEW_PADDING_ACTION_TAG => 5,
        LAYOUT_PARAM_ACTION_TAG => 4,
        SET_INT_TAG_TAG => 3,
        REMOVE_FROM_PARENT_ACTION_TAG => 1,
        SET_COMPOUND_BUTTON_CHECKED_TAG => 2,
        SET_RADIO_GROUP_CHECKED_TAG => 2,
        SET_VIEW_OUTLINE_RADIUS_TAG => 3,
        _ => return None,
    })
}

/// `RemoteViews.RemoteResponse` (:9423; `writeToParcel` :9542, `readFromParcel` :9553).
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteResponse {
    pub pending_intent: Option<PendingIntent>,
    /// The fill-in `Intent` (carried; decode with `rbabi_intent::Intent`).
    pub fill_intent: Option<Region>,
    pub interaction_type: i32,
    pub view_ids: Option<Vec<i32>>,
    pub element_names: Option<Vec<String>>,
}

impl RemoteResponse {
    fn read(p: &mut Parcel) -> AbiResult<RemoteResponse> {
        let pending_intent = PendingIntent::read_nullable(p)?;
        let fill_intent = if read_bool(p)? { Some(read_typed_intent_region(p)?) } else { None };
        Ok(RemoteResponse {
            pending_intent,
            fill_intent,
            interaction_type: p.read_i32()?,
            view_ids: p.read_i32_array()?,
            element_names: read_string_list(p)?,
        })
    }
    fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        PendingIntent::write_nullable(p, self.pending_intent.as_ref());
        write_bool(p, self.fill_intent.is_some());
        if let Some(i) = &self.fill_intent {
            p.write_i32(1);
            i.write(p)?;
        }
        p.write_i32(self.interaction_type);
        p.write_i32_array(self.view_ids.as_deref());
        write_string_list(p, self.element_names.as_deref());
        Ok(())
    }
}

/// `readTypedObject(Intent.CREATOR)`: int 0 | 1 + Intent; returns the region of the Intent data (after the marker).
fn read_typed_intent_region(p: &mut Parcel) -> AbiResult<Region> {
    if p.read_i32()? == 0 {
        return Err(AbiError::bad("null Intent where a fill-in Intent is required"));
    }
    let (_, r) = capture_with(p, |p| {
        <Intent as Parcelable>::read_from_parcel(p).map(|_| ()).map_err(rbabi_intent::value::status_to_abi)
    })?;
    Ok(r)
}

/// One typed object of class `T`: `int 0 | 1 + T`.
fn read_typed<T>(p: &mut Parcel, f: impl FnOnce(&mut Parcel) -> AbiResult<T>) -> AbiResult<Option<T>> {
    if p.read_i32()? == 0 { Ok(None) } else { f(p).map(Some) }
}
fn write_typed<T>(p: &mut Parcel, v: Option<&T>, f: impl FnOnce(&T, &mut Parcel) -> AbiResult<()>) -> AbiResult<()> {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            f(v, p)?;
        }
    }
    Ok(())
}

/// The value of a `ReflectionAction` (:2897).
#[derive(Debug, Clone, PartialEq)]
pub enum ReflectionValue {
    Boolean(bool),
    /// The raw int of `writeByte` (a sign extended int on the wire).
    Byte(i32),
    Short(i32),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Char(i32),
    String(Option<String>),
    CharSequence(Option<CharSeq>),
    Uri(Option<Uri>),
    Bitmap(Option<Bitmap>),
    Bundle(Option<Extras>),
    Intent(Option<Region>),
    ColorStateList(Option<ColorStateList>),
    Icon(Option<Icon>),
    BlendMode(i32),
    Instant(Option<(i64, i32)>),
    Duration(Option<(i64, i32)>),
    /// A type id the reader's `switch` has no case for: no value on the wire.
    None,
}

impl ReflectionValue {
    fn read(p: &mut Parcel, ty: i32) -> AbiResult<ReflectionValue> {
        Ok(match ty {
            R_BOOLEAN => ReflectionValue::Boolean(read_bool(p)?),
            R_BYTE => ReflectionValue::Byte(p.read_i32()?),
            R_SHORT => ReflectionValue::Short(p.read_i32()?),
            R_INT => ReflectionValue::Int(p.read_i32()?),
            R_LONG => ReflectionValue::Long(p.read_i64()?),
            R_FLOAT => ReflectionValue::Float(p.read_f32()?),
            R_DOUBLE => ReflectionValue::Double(p.read_f64()?),
            R_CHAR => ReflectionValue::Char(p.read_i32()?),
            R_STRING => ReflectionValue::String(read_string8(p)?),
            R_CHAR_SEQUENCE => ReflectionValue::CharSequence(CharSeq::read(p)?),
            R_URI => ReflectionValue::Uri(read_typed(p, |p| {
                <Uri as Parcelable>::read_from_parcel(p).map_err(rbabi_intent::value::status_to_abi)
            })?),
            R_BITMAP => ReflectionValue::Bitmap(read_typed(p, Bitmap::read)?),
            R_BUNDLE => ReflectionValue::Bundle(Extras::read(p)?),
            R_INTENT => ReflectionValue::Intent(if p.read_i32()? != 0 {
                Some(capture_with(p, |p| {
                    <Intent as Parcelable>::read_from_parcel(p).map(|_| ()).map_err(rbabi_intent::value::status_to_abi)
                })?
                .1)
            } else {
                None
            }),
            R_COLOR_STATE_LIST => ReflectionValue::ColorStateList(read_typed(p, ColorStateList::read)?),
            R_ICON => ReflectionValue::Icon(read_typed(p, Icon::read)?),
            R_BLEND_MODE => ReflectionValue::BlendMode(p.read_i32()?),
            R_INSTANT | R_DURATION => {
                let v = if p.read_i32()? == 1 { Some((p.read_i64()?, p.read_i32()?)) } else { None };
                if ty == R_INSTANT { ReflectionValue::Instant(v) } else { ReflectionValue::Duration(v) }
            }
            _ => ReflectionValue::None,
        })
    }

    fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        match self {
            ReflectionValue::Boolean(b) => write_bool(p, *b),
            ReflectionValue::Byte(v) | ReflectionValue::Short(v) | ReflectionValue::Int(v) | ReflectionValue::Char(v) => {
                p.write_i32(*v)
            }
            ReflectionValue::Long(v) => p.write_i64(*v),
            ReflectionValue::Float(v) => p.write_f32(*v),
            ReflectionValue::Double(v) => p.write_f64(*v),
            ReflectionValue::String(s) => write_string8(p, s.as_deref()),
            ReflectionValue::CharSequence(c) => CharSeq::write(c.as_ref(), p),
            ReflectionValue::Uri(u) => write_typed(p, u.as_ref(), |u, p| {
                u.write_to_parcel(p);
                Ok(())
            })?,
            ReflectionValue::Bitmap(b) => write_typed(p, b.as_ref(), |b, p| b.write(p))?,
            ReflectionValue::Bundle(b) => Extras::write(b.as_ref(), p)?,
            ReflectionValue::Intent(i) => write_typed(p, i.as_ref(), |i, p| i.write(p))?,
            ReflectionValue::ColorStateList(c) => write_typed(p, c.as_ref(), |c, p| c.write(p))?,
            ReflectionValue::Icon(i) => write_typed(p, i.as_ref(), |i, p| i.write(p))?,
            ReflectionValue::BlendMode(v) => p.write_i32(*v),
            ReflectionValue::Instant(v) | ReflectionValue::Duration(v) => match v {
                Some((s, n)) => {
                    p.write_i32(1);
                    p.write_i64(*s);
                    p.write_i32(*n);
                }
                None => p.write_i32(0),
            },
            ReflectionValue::None => {}
        }
        Ok(())
    }
}

/// One `RemoteViews.ViewAction`.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewAction {
    /// An action made only of ints (`words[0]` is the view id, except where the layout says otherwise).
    Simple { tag: i32, words: Vec<i32> },
    /// `SetOnClickResponse` (tag 1) / `SetOnCheckedChangeResponse` (tag 29).
    OnClick { tag: i32, view_id: i32, response: RemoteResponse },
    /// `ReflectionAction` (tag 2): `view.<method_name>(value)`.
    Reflection { view_id: i32, method_name: Option<String>, ty: i32, value: ReflectionValue },
    /// `BitmapReflectionAction` (tag 12): the bitmap is `bitmap_cache[bitmap_id]` of the root.
    BitmapReflection { view_id: i32, method_name: Option<String>, bitmap_id: i32 },
    /// `ViewGroupActionAdd` (tag 4).
    ViewGroupAdd { view_id: i32, index: i32, stable_id: i32, nested: Box<RemoteViews> },
    /// `SetPendingIntentTemplate` (tag 8) / `SetOnStylusHandwritingResponse` (tag 34).
    PendingIntentAction { tag: i32, view_id: i32, intent: Option<PendingIntent> },
    /// `ResourceReflectionAction` (24), `ComplexUnitDimensionReflectionAction` (25), `AttributeReflectionAction`
    /// (32): the reflection header then two words.
    ReflectionLike { tag: i32, view_id: i32, method_name: Option<String>, ty: i32, tail: [i32; 2] },
    /// Parsed for its extent, carried as the bytes after the tag.
    Raw { tag: i32, region: Region },
}

impl ViewAction {
    pub fn tag(&self) -> i32 {
        match self {
            ViewAction::Simple { tag, .. }
            | ViewAction::OnClick { tag, .. }
            | ViewAction::PendingIntentAction { tag, .. }
            | ViewAction::ReflectionLike { tag, .. }
            | ViewAction::Raw { tag, .. } => *tag,
            ViewAction::Reflection { .. } => REFLECTION_ACTION_TAG,
            ViewAction::BitmapReflection { .. } => BITMAP_REFLECTION_ACTION_TAG,
            ViewAction::ViewGroupAdd { .. } => VIEW_GROUP_ACTION_ADD_TAG,
        }
    }
    /// The target view id, when the action starts with one (all but a few `Raw` ones: it is their first word).
    pub fn view_id(&self) -> Option<i32> {
        match self {
            ViewAction::Simple { words, .. } => words.first().copied(),
            ViewAction::OnClick { view_id, .. }
            | ViewAction::Reflection { view_id, .. }
            | ViewAction::BitmapReflection { view_id, .. }
            | ViewAction::ViewGroupAdd { view_id, .. }
            | ViewAction::PendingIntentAction { view_id, .. }
            | ViewAction::ReflectionLike { view_id, .. } => Some(*view_id),
            ViewAction::Raw { region, .. } => region.bytes().get(..4).map(|b| i32::from_le_bytes(b.try_into().unwrap())),
        }
    }
}

/// `RemoteViews.RemoteCollectionItems` (:9780).
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteCollectionItems {
    pub has_stable_ids: bool,
    pub view_type_count: i32,
    pub has_legacy_null_items: bool,
    pub ids: Vec<i64>,
    /// Written attached (children share the root's caches) or not (the first view is a root).
    pub attached: bool,
    pub views: Vec<RemoteViews>,
}

impl RemoteCollectionItems {
    fn read(p: &mut Parcel, depth: usize) -> AbiResult<RemoteCollectionItems> {
        let has_stable_ids = read_bool(p)?;
        let view_type_count = p.read_i32()?;
        let has_legacy_null_items = read_bool(p)?;
        let n = p.read_i32()?;
        // writeLongArray(mIds) = int N + longs
        let ids = p.read_i64_array()?.ok_or_else(|| AbiError::bad("RemoteCollectionItems: null id array"))?;
        let attached = read_bool(p)?;
        let count = check_count(p, n, 8)?;
        if ids.len() != count {
            return Err(AbiError::bad("RemoteCollectionItems: id array length mismatch"));
        }
        let mut views = Vec::with_capacity(count.min(64));
        for i in 0..count {
            let root = !attached && i == 0;
            views.push(if root { RemoteViews::read_inner(p, true, depth)? } else { RemoteViews::read_inner(p, false, 0)? });
        }
        Ok(RemoteCollectionItems { has_stable_ids, view_type_count, has_legacy_null_items, ids, attached, views })
    }

    fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_bool(p, self.has_stable_ids);
        p.write_i32(self.view_type_count);
        write_bool(p, self.has_legacy_null_items);
        p.write_i32(self.ids.len() as i32);
        p.write_i64_array(Some(&self.ids));
        write_bool(p, self.attached);
        for v in &self.views {
            v.write_inner(p)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionCacheEntry {
    pub id: i32,
    pub uri: Option<String>,
    pub items: RemoteCollectionItems,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Normal {
        /// `ApplicationInfo` typed object *after the marker*: squash marker word + body, carried raw.
        application: Option<Vec<u8>>,
        /// Package name of the (non back-referenced) application info.
        package: Option<String>,
        ideal_size: Option<SizeF>,
        layout_id: i32,
        view_id: i32,
        light_background_layout_id: i32,
        actions: Vec<ViewAction>,
    },
    Sized(Vec<RemoteViews>),
    LandscapePortrait { landscape: Box<RemoteViews>, portrait: Box<RemoteViews> },
}

/// `android.widget.RemoteViews`.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteViews {
    /// Roots carry the caches (`None` on a child).
    pub bitmap_cache: Option<Option<Vec<Option<Bitmap>>>>,
    pub collection_cache: Option<Vec<CollectionCacheEntry>>,
    pub body: Body,
    pub apply_flags: i32,
    pub provider_instance_id: i64,
    pub has_draw_instructions: bool,
}

impl RemoteViews {
    /// `RemoteViews.CREATOR.createFromParcel` (a root).
    pub fn read(p: &mut Parcel) -> AbiResult<RemoteViews> {
        Self::read_inner(p, true, 0)
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        self.write_inner(p)
    }

    fn read_inner(p: &mut Parcel, root: bool, depth: usize) -> AbiResult<RemoteViews> {
        if depth > MAX_NESTED_VIEWS {
            return Err(AbiError::bad("Too many nested views."));
        }
        let depth = depth + 1;
        let mode = p.read_i32()?;
        let (bitmap_cache, collection_cache) = if root {
            let bm = p.read_i32()?;
            let bitmaps = if bm < 0 {
                None
            } else {
                let n = check_count(p, bm, 4)?;
                let mut v = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    v.push(read_typed(p, Bitmap::read)?);
                }
                Some(v)
            };
            let cn = p.read_i32()?;
            let cn = check_count(p, cn, 8)?;
            let mut entries = Vec::with_capacity(cn.min(16));
            for _ in 0..cn {
                let id = p.read_i32()?;
                let uri = read_string8(p)?;
                let items = RemoteCollectionItems::read(p, depth)?;
                entries.push(CollectionCacheEntry { id, uri, items });
            }
            (Some(bitmaps), Some(entries))
        } else {
            (None, None)
        };
        let body = match mode {
            MODE_NORMAL => {
                let application = if p.read_i32()? != 0 {
                    let start = p.data_position();
                    let info = ApplicationInfo::read(p)?;
                    let bytes = p.data()[start..p.data_position()].to_vec();
                    let _ = &info;
                    Some((bytes, Some(info.item.package_name.clone()).flatten()))
                } else {
                    None
                };
                let ideal_size =
                    if p.read_i32()? != 0 { Some(<SizeF as Parcelable>::read_from_parcel(p)?) } else { None };
                let layout_id = p.read_i32()?;
                let view_id = p.read_i32()?;
                let light_background_layout_id = p.read_i32()?;
                let count = p.read_i32()?;
                let mut actions = Vec::new();
                if count > 0 {
                    let count = check_count(p, count, 4)?;
                    for _ in 0..count {
                        actions.push(read_action(p, depth)?);
                    }
                }
                let (application, package) = match application {
                    Some((b, pkg)) => (Some(b), pkg),
                    None => (None, None),
                };
                Body::Normal { application, package, ideal_size, layout_id, view_id, light_background_layout_id, actions }
            }
            MODE_HAS_SIZED_REMOTEVIEWS => {
                let n = p.read_i32()?;
                if n > MAX_INIT_VIEW_COUNT {
                    return Err(AbiError::bad("Too many views in mapping from size to RemoteViews."));
                }
                let n = check_count(p, n, 4)?;
                let mut v = Vec::new();
                for _ in 0..n {
                    v.push(Self::read_inner(p, false, depth)?);
                }
                Body::Sized(v)
            }
            MODE_HAS_LANDSCAPE_AND_PORTRAIT => {
                let landscape = Box::new(Self::read_inner(p, false, depth)?);
                let portrait = Box::new(Self::read_inner(p, false, depth)?);
                Body::LandscapePortrait { landscape, portrait }
            }
            other => return Err(AbiError::bad(format!("RemoteViews: unknown mode {other}"))),
        };
        Ok(RemoteViews {
            bitmap_cache,
            collection_cache,
            body,
            apply_flags: p.read_i32()?,
            provider_instance_id: p.read_i64()?,
            has_draw_instructions: read_bool(p)?,
        })
    }

    fn write_inner(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(match &self.body {
            Body::Normal { .. } => MODE_NORMAL,
            Body::Sized(_) => MODE_HAS_SIZED_REMOTEVIEWS,
            Body::LandscapePortrait { .. } => MODE_HAS_LANDSCAPE_AND_PORTRAIT,
        });
        if let (Some(bm), Some(cc)) = (&self.bitmap_cache, &self.collection_cache) {
            match bm {
                None => p.write_i32(-1),
                Some(v) => {
                    p.write_i32(v.len() as i32);
                    for b in v {
                        write_typed(p, b.as_ref(), |b, p| b.write(p))?;
                    }
                }
            }
            p.write_i32(cc.len() as i32);
            for e in cc {
                p.write_i32(e.id);
                write_string8(p, e.uri.as_deref());
                e.items.write(p)?;
            }
        }
        match &self.body {
            Body::Normal { application, ideal_size, layout_id, view_id, light_background_layout_id, actions, .. } => {
                match application {
                    None => p.write_i32(0),
                    Some(b) => {
                        p.write_i32(1);
                        p.write_bytes_padded(b);
                    }
                }
                match ideal_size {
                    None => p.write_i32(0),
                    Some(s) => {
                        p.write_i32(1);
                        s.write_to_parcel(p);
                    }
                }
                p.write_i32(*layout_id);
                p.write_i32(*view_id);
                p.write_i32(*light_background_layout_id);
                p.write_i32(actions.len() as i32);
                for a in actions {
                    p.write_i32(a.tag());
                    write_action(p, a)?;
                }
            }
            Body::Sized(v) => {
                p.write_i32(v.len() as i32);
                for c in v {
                    c.write_inner(p)?;
                }
            }
            Body::LandscapePortrait { landscape, portrait } => {
                landscape.write_inner(p)?;
                portrait.write_inner(p)?;
            }
        }
        p.write_i32(self.apply_flags);
        p.write_i64(self.provider_instance_id);
        write_bool(p, self.has_draw_instructions);
        Ok(())
    }

    // ---- accessors for a renderer --------------------------------------------------------------

    /// The `NORMAL` body, or the portrait one of a landscape/portrait pair, or the first sized view.
    fn normal(&self) -> Option<&RemoteViews> {
        match &self.body {
            Body::Normal { .. } => Some(self),
            Body::LandscapePortrait { portrait, .. } => portrait.normal(),
            Body::Sized(v) => v.first().and_then(|v| v.normal()),
        }
    }
    pub fn layout_id(&self) -> Option<i32> {
        match &self.normal()?.body {
            Body::Normal { layout_id, .. } => Some(*layout_id),
            _ => None,
        }
    }
    /// The package whose resources `layout_id` refers to.
    pub fn package(&self) -> Option<&str> {
        match &self.normal()?.body {
            Body::Normal { package, .. } => package.as_deref(),
            _ => None,
        }
    }
    pub fn actions(&self) -> &[ViewAction] {
        match self.normal().map(|v| &v.body) {
            Some(Body::Normal { actions, .. }) => actions,
            _ => &[],
        }
    }
    /// `setText(viewId, text)` calls: (view id, method, text).
    pub fn text_actions(&self) -> Vec<(i32, &str, &CharSeq)> {
        self.actions()
            .iter()
            .filter_map(|a| match a {
                ViewAction::Reflection { view_id, method_name: Some(m), value: ReflectionValue::CharSequence(Some(c)), .. } => {
                    Some((*view_id, m.as_str(), c))
                }
                _ => None,
            })
            .collect()
    }
    /// `setVisibility` calls: (view id, `View.VISIBLE|INVISIBLE|GONE`).
    pub fn visibility_actions(&self) -> Vec<(i32, i32)> {
        self.actions()
            .iter()
            .filter_map(|a| match a {
                ViewAction::Reflection { view_id, method_name: Some(m), value: ReflectionValue::Int(v), .. }
                    if m == "setVisibility" =>
                {
                    Some((*view_id, *v))
                }
                _ => None,
            })
            .collect()
    }
    /// `setImageResource` / `setImageIcon` / `setImageBitmap` style actions that target an image.
    pub fn image_actions(&self) -> Vec<&ViewAction> {
        self.actions()
            .iter()
            .filter(|a| match a {
                ViewAction::Reflection { method_name: Some(m), .. } => m.starts_with("setImage") || m == "setLargeIcon",
                ViewAction::BitmapReflection { .. } => true,
                _ => false,
            })
            .collect()
    }
    /// Click handlers: (view id, response).
    pub fn click_actions(&self) -> Vec<(i32, &RemoteResponse)> {
        self.actions()
            .iter()
            .filter_map(|a| match a {
                ViewAction::OnClick { tag: SET_ON_CLICK_RESPONSE_TAG, view_id, response } => Some((*view_id, response)),
                _ => None,
            })
            .collect()
    }
}
crate::impl_parcelable!(RemoteViews);

// ---- actions -------------------------------------------------------------------------------------

fn read_reflection_header(p: &mut Parcel) -> AbiResult<(i32, Option<String>, i32)> {
    Ok((p.read_i32()?, read_string8(p)?, p.read_i32()?))
}
fn write_reflection_header(p: &mut Parcel, view_id: i32, m: Option<&str>, ty: i32) {
    p.write_i32(view_id);
    write_string8(p, m);
    p.write_i32(ty);
}

fn read_action(p: &mut Parcel, depth: usize) -> AbiResult<ViewAction> {
    let tag = p.read_i32()?;
    if let Some(n) = simple_words(tag) {
        let mut words = Vec::with_capacity(n);
        for _ in 0..n {
            words.push(p.read_i32()?);
        }
        return Ok(ViewAction::Simple { tag, words });
    }
    Ok(match tag {
        SET_ON_CLICK_RESPONSE_TAG | SET_ON_CHECKED_CHANGE_RESPONSE_TAG => {
            ViewAction::OnClick { tag, view_id: p.read_i32()?, response: RemoteResponse::read(p)? }
        }
        REFLECTION_ACTION_TAG => {
            let (view_id, method_name, ty) = read_reflection_header(p)?;
            ViewAction::Reflection { view_id, method_name, ty, value: ReflectionValue::read(p, ty)? }
        }
        BITMAP_REFLECTION_ACTION_TAG => {
            ViewAction::BitmapReflection { view_id: p.read_i32()?, method_name: read_string8(p)?, bitmap_id: p.read_i32()? }
        }
        VIEW_GROUP_ACTION_ADD_TAG => {
            let view_id = p.read_i32()?;
            let index = p.read_i32()?;
            let stable_id = p.read_i32()?;
            ViewAction::ViewGroupAdd { view_id, index, stable_id, nested: Box::new(RemoteViews::read_inner(p, false, depth)?) }
        }
        SET_PENDING_INTENT_TEMPLATE_TAG | SET_ON_STYLUS_HANDWRITING_RESPONSE_TAG => {
            ViewAction::PendingIntentAction { tag, view_id: p.read_i32()?, intent: PendingIntent::read_nullable(p)? }
        }
        RESOURCE_REFLECTION_ACTION_TAG | COMPLEX_UNIT_DIMENSION_REFLECTION_ACTION_TAG | ATTRIBUTE_REFLECTION_ACTION_TAG => {
            let (view_id, method_name, ty) = read_reflection_header(p)?;
            ViewAction::ReflectionLike { tag, view_id, method_name, ty, tail: [p.read_i32()?, p.read_i32()?] }
        }
        SET_REMOTE_VIEW_ADAPTER_INTENT_TAG
        | TEXT_VIEW_DRAWABLE_ACTION_TAG
        | SET_REMOTE_INPUTS_ACTION_TAG
        | SET_RIPPLE_DRAWABLE_COLOR_TAG
        | NIGHT_MODE_REFLECTION_ACTION_TAG
        | SET_REMOTE_COLLECTION_ITEMS_ADAPTER_TAG
        | SET_DRAW_INSTRUCTION_TAG => {
            let (_, region) = capture_with(p, |p| skip_raw_action(p, tag, depth))?;
            ViewAction::Raw { tag, region }
        }
        SET_REMOTE_ADAPTER_TAG => {
            // tag 33 has no reader in getActionFromParcel (RemoteViews.java:6491-6563): refused like Java.
            return Err(AbiError::bad("RemoteViews: Tag 33 not found"));
        }
        other => return Err(AbiError::bad(format!("RemoteViews: Tag {other} not found"))),
    })
}

fn write_action(p: &mut Parcel, a: &ViewAction) -> AbiResult<()> {
    match a {
        ViewAction::Simple { words, .. } => {
            for w in words {
                p.write_i32(*w);
            }
        }
        ViewAction::OnClick { view_id, response, .. } => {
            p.write_i32(*view_id);
            response.write(p)?;
        }
        ViewAction::Reflection { view_id, method_name, ty, value } => {
            write_reflection_header(p, *view_id, method_name.as_deref(), *ty);
            value.write(p)?;
        }
        ViewAction::BitmapReflection { view_id, method_name, bitmap_id } => {
            p.write_i32(*view_id);
            write_string8(p, method_name.as_deref());
            p.write_i32(*bitmap_id);
        }
        ViewAction::ViewGroupAdd { view_id, index, stable_id, nested } => {
            p.write_i32(*view_id);
            p.write_i32(*index);
            p.write_i32(*stable_id);
            nested.write_inner(p)?;
        }
        ViewAction::PendingIntentAction { view_id, intent, .. } => {
            p.write_i32(*view_id);
            PendingIntent::write_nullable(p, intent.as_ref());
        }
        ViewAction::ReflectionLike { view_id, method_name, ty, tail, .. } => {
            write_reflection_header(p, *view_id, method_name.as_deref(), *ty);
            p.write_i32(tail[0]);
            p.write_i32(tail[1]);
        }
        ViewAction::Raw { region, .. } => region.write(p)?,
    }
    Ok(())
}

fn skip_typed_icon(p: &mut Parcel) -> AbiResult<()> {
    if p.read_i32()? != 0 {
        Icon::read(p)?;
    }
    Ok(())
}

/// Extent of the actions carried raw (after the tag).
fn skip_raw_action(p: &mut Parcel, tag: i32, depth: usize) -> AbiResult<()> {
    match tag {
        // SetRemoteViewsAdapterIntent: viewId, typed Intent
        SET_REMOTE_VIEW_ADAPTER_INTENT_TAG => {
            p.read_i32()?;
            if p.read_i32()? != 0 {
                <Intent as Parcelable>::read_from_parcel(p).map_err(rbabi_intent::value::status_to_abi)?;
            }
        }
        // TextViewDrawableAction: viewId, isRelative, useIcons, 4 x typed Icon | 4 x int
        TEXT_VIEW_DRAWABLE_ACTION_TAG => {
            p.read_i32()?;
            p.read_i32()?;
            if p.read_i32()? != 0 {
                for _ in 0..4 {
                    skip_typed_icon(p)?;
                }
            } else {
                for _ in 0..4 {
                    p.read_i32()?;
                }
            }
        }
        // SetRemoteInputsAction: viewId, typed array of RemoteInput
        SET_REMOTE_INPUTS_ACTION_TAG => {
            p.read_i32()?;
            let n = p.read_i32()?;
            if n >= 0 {
                let n = check_count(p, n, 4)?;
                for _ in 0..n {
                    if p.read_i32()? != 0 {
                        crate::notification::RemoteInput::read(p)?;
                    }
                }
            }
        }
        // SetRippleDrawableColor: viewId, writeParcelable(ColorStateList)
        SET_RIPPLE_DRAWABLE_COLOR_TAG => {
            p.read_i32()?;
            if p.read_string16()?.is_some() {
                ColorStateList::read(p)?;
            }
        }
        // NightModeReflectionAction: reflection header, then by type
        NIGHT_MODE_REFLECTION_ACTION_TAG => {
            let (_, _, ty) = read_reflection_header(p)?;
            match ty {
                R_ICON => {
                    skip_typed_icon(p)?;
                    skip_typed_icon(p)?;
                }
                R_COLOR_STATE_LIST => {
                    for _ in 0..2 {
                        if p.read_i32()? != 0 {
                            ColorStateList::read(p)?;
                        }
                    }
                }
                R_INT => {
                    p.read_i32()?;
                    p.read_i32()?;
                }
                other => return Err(AbiError::bad(format!("Unexpected night mode action type: {other}"))),
            }
        }
        // SetRemoteCollectionItemListAdapterAction: viewId, intentId, boolean, typed Intent, [items]
        SET_REMOTE_COLLECTION_ITEMS_ADAPTER_TAG => {
            p.read_i32()?;
            p.read_i32()?;
            p.read_i32()?;
            let has_intent = p.read_i32()? != 0;
            if has_intent {
                <Intent as Parcelable>::read_from_parcel(p).map_err(rbabi_intent::value::status_to_abi)?;
            } else {
                RemoteCollectionItems::read(p, depth)?;
            }
        }
        // SetDrawInstructionAction (draw_data_parcel = true): int N (-1 null), N x readBlob
        SET_DRAW_INSTRUCTION_TAG => {
            let n = p.read_i32()?;
            if n >= 0 {
                let n = check_count(p, n, 4)?;
                for _ in 0..n {
                    crate::icon::Blob::read(p)?;
                }
            }
        }
        _ => unreachable!("not a raw action tag"),
    }
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: StatusT) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn simple_view(layout: i32, actions: Vec<ViewAction>) -> RemoteViews {
        RemoteViews {
            bitmap_cache: Some(Some(vec![])),
            collection_cache: Some(vec![]),
            body: Body::Normal {
                application: None,
                package: None,
                ideal_size: None,
                layout_id: layout,
                view_id: -1,
                light_background_layout_id: 0,
                actions,
            },
            apply_flags: 0,
            provider_instance_id: -1,
            has_draw_instructions: false,
        }
    }

    fn text(view_id: i32, s: &str) -> ViewAction {
        ViewAction::Reflection {
            view_id,
            method_name: Some("setText".into()),
            ty: R_CHAR_SEQUENCE,
            value: ReflectionValue::CharSequence(Some(s.into())),
        }
    }

    #[test]
    fn golden_minimal_root() {
        // RemoteViews.writeToParcel (:9135): mode 0, bitmap cache N=0, collection cache N=0, application null (0),
        // ideal size 0, layout 0x7f0d0001, viewId -1, lightBackground 0, 0 actions, applyFlags 0, instance id -1 (long), false
        let v = simple_view(0x7f0d0001, vec![]);
        let mut p = Parcel::new();
        v.write(&mut p).unwrap();
        #[rustfmt::skip]
        let want = [
            0,0,0,0,  0,0,0,0,  0,0,0,0,
            0,0,0,0,  0,0,0,0,
            1,0,0x0d,0x7f,  255,255,255,255,  0,0,0,0,
            0,0,0,0,
            0,0,0,0,
            255,255,255,255,255,255,255,255,
            0,0,0,0,
        ];
        assert_eq!(p.data(), &want);
        p.rewind();
        assert_eq!(RemoteViews::read(&mut p).unwrap(), v);
    }

    #[test]
    fn actions_roundtrip_exact() {
        let resp = RemoteResponse {
            pending_intent: None,
            fill_intent: None,
            interaction_type: 0,
            view_ids: None,
            element_names: Some(vec!["a".into()]),
        };
        let nested = simple_view(7, vec![text(2, "inner")]);
        let mut nested_child = nested.clone();
        nested_child.bitmap_cache = None;
        nested_child.collection_cache = None;
        let v = simple_view(
            0x7f0d0002,
            vec![
                text(0x7f0a0001, "Title"),
                ViewAction::Reflection { view_id: 5, method_name: Some("setVisibility".into()), ty: R_INT, value: ReflectionValue::Int(8) },
                ViewAction::Reflection { view_id: 5, method_name: Some("setEnabled".into()), ty: R_BOOLEAN, value: ReflectionValue::Boolean(true) },
                ViewAction::Reflection { view_id: 6, method_name: Some("setImageIcon".into()), ty: R_ICON, value: ReflectionValue::Icon(Some(Icon::with_resource("p", 3))) },
                ViewAction::Reflection { view_id: 6, method_name: Some("setColorFilter".into()), ty: R_BLEND_MODE, value: ReflectionValue::BlendMode(5) },
                ViewAction::Reflection { view_id: 7, method_name: Some("setTime".into()), ty: R_INSTANT, value: ReflectionValue::Instant(Some((1, 2))) },
                ViewAction::BitmapReflection { view_id: 9, method_name: Some("setImageBitmap".into()), bitmap_id: 0 },
                ViewAction::OnClick { tag: SET_ON_CLICK_RESPONSE_TAG, view_id: 4, response: resp },
                ViewAction::Simple { tag: VIEW_PADDING_ACTION_TAG, words: vec![3, 1, 2, 3, 4] },
                ViewAction::Simple { tag: LAYOUT_PARAM_ACTION_TAG, words: vec![3, 8, 0, -2] },
                ViewAction::ReflectionLike { tag: RESOURCE_REFLECTION_ACTION_TAG, view_id: 1, method_name: Some("setTextColor".into()), ty: R_INT, tail: [2, 0x106000b] },
                ViewAction::ViewGroupAdd { view_id: 11, index: -1, stable_id: -1, nested: Box::new(nested_child) },
            ],
        );
        let mut p = Parcel::new();
        v.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = RemoteViews::read(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert_eq!(r, v);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
        assert_eq!(r.layout_id(), Some(0x7f0d0002));
        assert_eq!(r.text_actions()[0].2.as_str(), "Title");
        assert_eq!(r.visibility_actions(), vec![(5, 8)]);
        assert_eq!(r.click_actions().len(), 1);
        assert_eq!(r.image_actions().len(), 2);
    }

    #[test]
    fn reflection_text_golden() {
        // ReflectionAction (:2992): viewId, String8 method, int type, value (CharSequence = TextUtils.writeToParcel)
        let mut p = Parcel::new();
        write_action(&mut p, &text(1, "x")).unwrap();
        #[rustfmt::skip]
        let want = [
            1,0,0,0,
            7,0,0,0, b's',b'e',b't',b'T', b'e',b'x',b't',0,
            10,0,0,0,
            1,0,0,0, 1,0,0,0, b'x',0,0,0,
        ];
        assert_eq!(p.data(), &want);
    }

    #[test]
    fn landscape_portrait_and_sized_modes() {
        let child = |l: i32| {
            let mut c = simple_view(l, vec![]);
            c.bitmap_cache = None;
            c.collection_cache = None;
            c
        };
        let mut lp = simple_view(0, vec![]);
        lp.body = Body::LandscapePortrait { landscape: Box::new(child(1)), portrait: Box::new(child(2)) };
        let mut sz = simple_view(0, vec![]);
        sz.body = Body::Sized(vec![child(3), child(4)]);
        for v in [lp, sz] {
            let mut p = Parcel::new();
            v.write(&mut p).unwrap();
            let bytes = p.data().to_vec();
            p.rewind();
            let r = RemoteViews::read(&mut p).unwrap();
            assert_eq!(r, v);
            let mut q = Parcel::new();
            r.write(&mut q).unwrap();
            assert_eq!(q.data(), &bytes[..]);
        }
    }

    #[test]
    fn unknown_action_tag_is_the_java_error() {
        let v = simple_view(1, vec![ViewAction::Simple { tag: REMOVE_FROM_PARENT_ACTION_TAG, words: vec![1] }]);
        let mut p = Parcel::new();
        v.write(&mut p).unwrap();
        let mut bytes = p.data().to_vec();
        // the tag word sits before: viewId(4) applyFlags(4) providerId(8) hasDraw(4)
        let at = bytes.len() - 20 - 4;
        assert_eq!(&bytes[at..at + 4], &[23, 0, 0, 0]);
        bytes[at] = 99;
        let mut q = Parcel::from_bytes(bytes);
        assert!(RemoteViews::read(&mut q).unwrap_err().message.contains("Tag 99 not found"));
    }

    #[test]
    fn too_deeply_nested_views_are_refused() {
        // 12 nested ViewGroupAdd levels exceed MAX_NESTED_VIEWS (10)
        let mut v = simple_view(1, vec![]);
        v.bitmap_cache = None;
        v.collection_cache = None;
        for _ in 0..12 {
            let mut outer = simple_view(1, vec![ViewAction::ViewGroupAdd { view_id: 1, index: -1, stable_id: -1, nested: Box::new(v) }]);
            outer.bitmap_cache = None;
            outer.collection_cache = None;
            v = outer;
        }
        v.bitmap_cache = Some(Some(vec![]));
        v.collection_cache = Some(vec![]);
        let mut p = Parcel::new();
        v.write(&mut p).unwrap();
        p.rewind();
        assert!(RemoteViews::read(&mut p).unwrap_err().message.contains("Too many nested views"));
    }
}
