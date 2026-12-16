//! `android.view.WindowManager.LayoutParams` (Android 16 QPR2).
//!
//! Source: frameworks/base/core/java/android/view/WindowManager.java
//! `LayoutParams.writeToParcel` (line 5255) and `LayoutParams(Parcel)` (line 5332). The change-bit
//! machinery (`copyFrom` / `CHANGE_MASK`) is not on the wire.
//!
//! The one version gate is `sToolkitSetFrameRateReadOnlyFlagValue` (WindowManager.java:4693,
//! `android.view.flags.Flags.toolkitSetFrameRateReadOnly()`, `is_fixed_read_only: true` in
//! core/java/android/view/flags/refresh_rate_flags.aconfig:20): when true, two extra booleans
//! (`mFrameRateBoostOnTouch`, `mIsFrameRatePowerSavingsBalanced`) end the parcel. It is ENABLED
//! in the release build: `android.view.flags.toolkit_set_frame_rate_read_only` = ENABLED,
//! READ_ONLY in the 36.1 image's /system/etc/aconfig_flags.pb (decoded with tools/android/aconfig.py),
//! so the default [`LayoutParamsFlags::RELEASE`] is `true`.

use rbbinder::status::{BAD_TYPE, BAD_VALUE};
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::insets::{insets_type, InsetsFrameProvider};
use crate::util::*;

/// Build-time aconfig values that change this parcel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutParamsFlags {
    /// `android.view.flags.toolkit_set_frame_rate_read_only`.
    pub toolkit_set_frame_rate_read_only: bool,
}

impl LayoutParamsFlags {
    pub const RELEASE: LayoutParamsFlags = LayoutParamsFlags { toolkit_set_frame_rate_read_only: true };
}

/// A `CharSequence` as `TextUtils.writeToParcel` (core/java/android/text/TextUtils.java:804)
/// writes it: `int kind`, then `writeString8(text)`; kind 1 is a plain string, kind 0 a `Spanned` text: the string followed by
/// one record per `ParcelableSpan` (`int spanTypeId`, the span's own payload, `start`, `end`, `flags`) and a closing `0`.
///
/// Spanned texts DO reach the window manager: the permission controller's dialog sets its accessibility title from a styled string
/// resource ("Allow <b>App</b> to access ..."). Only the characters are kept; the spans are read to get past them
/// ([`skip_span`]: every span type of `TextUtils` whose payload is plain data; `TextAppearanceSpan`, `TypefaceSpan`, `TtsSpan`,
/// `EasyEditSpan`, `LineBreakConfigSpan` and `SuggestionSpan` carry objects (typefaces, bundles, pending intents) this code does not
/// model: reading one fails with `BAD_TYPE`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CharSequence(pub Option<String>);

impl CharSequence {
    pub fn text(s: &str) -> Self {
        CharSequence(Some(s.to_string()))
    }
}

/// The payload of one span of type `kind` (`TextUtils.*_SPAN`), as its `writeToParcelInternal` writes it.
fn skip_span(p: &mut Parcel, kind: i32) -> PResult<()> {
    match kind {
        1 | 11 | 18 | 26 => {
            // ALIGNMENT (String16 alignment name), URL (String16), ANNOTATION (key, value), ACCESSIBILITY_URL (URL + clickable id)
            p.read_string16()?;
            if kind == 18 {
                p.read_string16()?;
            }
            if kind == 26 {
                p.read_i32()?;
            }
        }
        2 | 12 | 20 | 21 | 25 | 27 | 28 => {
            p.read_i32()?; // colors, spell-check flag, suggestion-range colour, clickable span id, line background, line height
        }
        3 | 4 => {
            p.read_f32()?;
        }
        5 | 6 | 14 | 15 | 31 => {} // strikethrough, underline, superscript, subscript, no-writing-tools
        7 | 10 | 16 => {
            p.read_i32()?;
            p.read_i32()?;
        }
        8 => {
            for _ in 0..4 {
                p.read_i32()?; // gap width, want colour, colour, radius
            }
        }
        9 => {
            for _ in 0..3 {
                p.read_i32()?;
            }
        }
        23 => {
            p.read_string8()?; // LocaleSpan: the LocaleList's language tags
        }
        29 => {
            CharSequence::read_from_parcel(p)?; // AccessibilityReplacementSpan: the content description
        }
        _ => return Err(BAD_TYPE),
    }
    Ok(())
}

impl Parcelable for CharSequence {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(1);
        write_string8(p, self.0.as_deref());
    }
    /// `TextUtils.CHAR_SEQUENCE_CREATOR.createFromParcel` (TextUtils.java:864).
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let kind = p.read_i32()?;
        let s = read_string8(p)?;
        if s.is_none() {
            return Ok(CharSequence(None));
        }
        if kind == 1 {
            return Ok(CharSequence(s));
        }
        loop {
            let span = p.read_i32()?;
            if span == 0 {
                break;
            }
            skip_span(p, span).map_err(|e| {
                eprintln!("rbabi-window: BUG: a Spanned CharSequence has a span of type {span} that is not modelled: {:?}", s.as_deref().map(|t| t.chars().take(60).collect::<String>()));
                e
            })?;
            for _ in 0..3 {
                p.read_i32()?; // start, end, flags
            }
        }
        Ok(CharSequence(s))
    }
}

/// `WindowManager.LayoutParams`.
#[derive(Debug, Clone)]
pub struct LayoutParams {
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub type_: i32,
    pub flags: i32,
    pub private_flags: i32,
    pub soft_input_mode: i32,
    pub layout_in_display_cutout_mode: i32,
    pub gravity: i32,
    pub horizontal_margin: f32,
    pub vertical_margin: f32,
    pub format: i32,
    pub window_animations: i32,
    pub alpha: f32,
    pub dim_amount: f32,
    pub screen_brightness: f32,
    pub button_brightness: f32,
    pub rotation_animation: i32,
    /// `token` (the activity / parent window / window-context token).
    pub token: Option<SpIBinder>,
    /// `mWindowContextToken`.
    pub window_context_token: Option<SpIBinder>,
    pub package_name: Option<String>,
    pub title: CharSequence,
    pub screen_orientation: i32,
    pub preferred_refresh_rate: f32,
    pub preferred_display_mode_id: i32,
    pub preferred_min_display_refresh_rate: f32,
    pub preferred_max_display_refresh_rate: f32,
    pub system_ui_visibility: i32,
    pub subtree_system_ui_visibility: i32,
    pub has_system_ui_listeners: bool,
    pub input_features: i32,
    pub user_activity_timeout: i64,
    /// `surfaceInsets` left, top, right, bottom.
    pub surface_insets: [i32; 4],
    pub has_manual_surface_insets: bool,
    pub receive_insets_ignoring_z_order: bool,
    pub preserve_previous_surface_insets: bool,
    pub accessibility_id_of_anchor: i64,
    pub accessibility_title: CharSequence,
    pub color_mode: i32,
    pub hide_timeout_milliseconds: i64,
    /// `insetsFlags.appearance`.
    pub insets_appearance: i32,
    /// `insetsFlags.behavior`.
    pub insets_behavior: i32,
    pub fit_insets_types: i32,
    pub fit_insets_sides: i32,
    pub fit_insets_ignoring_visibility: bool,
    pub prefer_minimal_post_processing: bool,
    pub blur_behind_radius: i32,
    pub wallpaper_touch_events_enabled: bool,
    pub provided_insets: Option<Vec<Option<InsetsFrameProvider>>>,
    pub forcibly_shown_types: i32,
    pub params_for_rotation: Option<Vec<Option<LayoutParams>>>,
    pub display_flags: i32,
    pub desired_hdr_headroom: f32,
    pub frame_rate_boost_on_touch: bool,
    pub is_frame_rate_power_savings_balanced: bool,
}

impl LayoutParams {
    pub const MATCH_PARENT: i32 = -1;
    pub const TYPE_APPLICATION: i32 = 2;
    pub const PIXEL_FORMAT_OPAQUE: i32 = -1;
    pub const SCREEN_ORIENTATION_UNSPECIFIED: i32 = -1;
    pub const BRIGHTNESS_OVERRIDE_NONE: f32 = -1.0;
    /// `AccessibilityNodeInfo.UNDEFINED_NODE_ID` = `makeNodeId(MAX_VALUE, MAX_VALUE)`.
    pub const UNDEFINED_NODE_ID: i64 = 0x7fff_ffff_7fff_ffff;

    /// `new WindowManager.LayoutParams()` (WindowManager.java:4945 and the field initialisers).
    pub fn new() -> Self {
        LayoutParams {
            width: Self::MATCH_PARENT,
            height: Self::MATCH_PARENT,
            x: 0,
            y: 0,
            type_: Self::TYPE_APPLICATION,
            flags: 0,
            private_flags: 0,
            soft_input_mode: 0,
            layout_in_display_cutout_mode: 0,
            gravity: 0,
            horizontal_margin: 0.0,
            vertical_margin: 0.0,
            format: Self::PIXEL_FORMAT_OPAQUE,
            window_animations: 0,
            alpha: 1.0,
            dim_amount: 1.0,
            screen_brightness: Self::BRIGHTNESS_OVERRIDE_NONE,
            button_brightness: Self::BRIGHTNESS_OVERRIDE_NONE,
            rotation_animation: 0,
            token: None,
            window_context_token: None,
            package_name: None,
            title: CharSequence(None),
            screen_orientation: Self::SCREEN_ORIENTATION_UNSPECIFIED,
            preferred_refresh_rate: 0.0,
            preferred_display_mode_id: 0,
            preferred_min_display_refresh_rate: 0.0,
            preferred_max_display_refresh_rate: 0.0,
            system_ui_visibility: 0,
            subtree_system_ui_visibility: 0,
            has_system_ui_listeners: false,
            input_features: 0,
            user_activity_timeout: -1,
            surface_insets: [0; 4],
            has_manual_surface_insets: false,
            receive_insets_ignoring_z_order: false,
            preserve_previous_surface_insets: true,
            accessibility_id_of_anchor: Self::UNDEFINED_NODE_ID,
            accessibility_title: CharSequence(None),
            color_mode: 0,
            hide_timeout_milliseconds: -1,
            insets_appearance: 0,
            insets_behavior: 0,
            fit_insets_types: insets_type::SYSTEM_BARS,
            fit_insets_sides: 15, // Side.all()
            fit_insets_ignoring_visibility: false,
            prefer_minimal_post_processing: false,
            blur_behind_radius: 0,
            wallpaper_touch_events_enabled: true,
            provided_insets: None,
            forcibly_shown_types: 0,
            params_for_rotation: None,
            display_flags: 0,
            desired_hdr_headroom: 0.0,
            frame_rate_boost_on_touch: true,
            is_frame_rate_power_savings_balanced: true,
        }
    }

    /// `writeToParcel` with explicit build flags.
    pub fn write_with(&self, p: &mut Parcel, f: &LayoutParamsFlags) {
        p.write_i32(self.width);
        p.write_i32(self.height);
        p.write_i32(self.x);
        p.write_i32(self.y);
        p.write_i32(self.type_);
        p.write_i32(self.flags);
        p.write_i32(self.private_flags);
        p.write_i32(self.soft_input_mode);
        p.write_i32(self.layout_in_display_cutout_mode);
        p.write_i32(self.gravity);
        p.write_f32(self.horizontal_margin);
        p.write_f32(self.vertical_margin);
        p.write_i32(self.format);
        p.write_i32(self.window_animations);
        p.write_f32(self.alpha);
        p.write_f32(self.dim_amount);
        p.write_f32(self.screen_brightness);
        p.write_f32(self.button_brightness);
        p.write_i32(self.rotation_animation);
        p.write_strong_binder(self.token.as_ref());
        p.write_strong_binder(self.window_context_token.as_ref());
        p.write_string16(self.package_name.as_deref());
        self.title.write_to_parcel(p);
        p.write_i32(self.screen_orientation);
        p.write_f32(self.preferred_refresh_rate);
        p.write_i32(self.preferred_display_mode_id);
        p.write_f32(self.preferred_min_display_refresh_rate);
        p.write_f32(self.preferred_max_display_refresh_rate);
        p.write_i32(self.system_ui_visibility);
        p.write_i32(self.subtree_system_ui_visibility);
        p.write_bool(self.has_system_ui_listeners);
        p.write_i32(self.input_features);
        p.write_i64(self.user_activity_timeout);
        for v in self.surface_insets {
            p.write_i32(v);
        }
        p.write_bool(self.has_manual_surface_insets);
        p.write_bool(self.receive_insets_ignoring_z_order);
        p.write_bool(self.preserve_previous_surface_insets);
        p.write_i64(self.accessibility_id_of_anchor);
        self.accessibility_title.write_to_parcel(p);
        p.write_i32(self.color_mode);
        p.write_i64(self.hide_timeout_milliseconds);
        p.write_i32(self.insets_appearance);
        p.write_i32(self.insets_behavior);
        p.write_i32(self.fit_insets_types);
        p.write_i32(self.fit_insets_sides);
        p.write_bool(self.fit_insets_ignoring_visibility);
        p.write_bool(self.prefer_minimal_post_processing);
        p.write_i32(self.blur_behind_radius);
        p.write_bool(self.wallpaper_touch_events_enabled);
        write_typed_array(p, self.provided_insets.as_deref());
        p.write_i32(self.forcibly_shown_types);
        // `checkNonRecursiveParams()`: a `paramsForRotation[i]` may not itself carry
        // paramsForRotation (WindowManager.java: IllegalArgumentException); we do not police it.
        let rot: Option<Vec<Option<LayoutParamsRef<'_>>>> =
            self.params_for_rotation.as_ref().map(|v| v.iter().map(|e| e.as_ref().map(|x| LayoutParamsRef(x, *f))).collect());
        write_typed_array(p, rot.as_deref());
        p.write_i32(self.display_flags);
        p.write_f32(self.desired_hdr_headroom);
        if f.toolkit_set_frame_rate_read_only {
            p.write_bool(self.frame_rate_boost_on_touch);
            p.write_bool(self.is_frame_rate_power_savings_balanced);
        }
    }

    /// `LayoutParams(Parcel)` with explicit build flags. When the gate is off the two
    /// frame-rate fields keep their constructor defaults (true).
    pub fn read_with(p: &mut Parcel, f: &LayoutParamsFlags) -> PResult<Self> {
        let mut l = LayoutParams::new();
        l.width = p.read_i32()?;
        l.height = p.read_i32()?;
        l.x = p.read_i32()?;
        l.y = p.read_i32()?;
        l.type_ = p.read_i32()?;
        l.flags = p.read_i32()?;
        l.private_flags = p.read_i32()?;
        l.soft_input_mode = p.read_i32()?;
        l.layout_in_display_cutout_mode = p.read_i32()?;
        l.gravity = p.read_i32()?;
        l.horizontal_margin = p.read_f32()?;
        l.vertical_margin = p.read_f32()?;
        l.format = p.read_i32()?;
        l.window_animations = p.read_i32()?;
        l.alpha = p.read_f32()?;
        l.dim_amount = p.read_f32()?;
        l.screen_brightness = p.read_f32()?;
        l.button_brightness = p.read_f32()?;
        l.rotation_animation = p.read_i32()?;
        l.token = p.read_strong_binder()?;
        l.window_context_token = p.read_strong_binder()?;
        l.package_name = p.read_string16()?;
        l.title = CharSequence::read_from_parcel(p)?;
        l.screen_orientation = p.read_i32()?;
        l.preferred_refresh_rate = p.read_f32()?;
        l.preferred_display_mode_id = p.read_i32()?;
        l.preferred_min_display_refresh_rate = p.read_f32()?;
        l.preferred_max_display_refresh_rate = p.read_f32()?;
        l.system_ui_visibility = p.read_i32()?;
        l.subtree_system_ui_visibility = p.read_i32()?;
        l.has_system_ui_listeners = p.read_bool()?;
        l.input_features = p.read_i32()?;
        l.user_activity_timeout = p.read_i64()?;
        for v in &mut l.surface_insets {
            *v = p.read_i32()?;
        }
        l.has_manual_surface_insets = p.read_bool()?;
        l.receive_insets_ignoring_z_order = p.read_bool()?;
        l.preserve_previous_surface_insets = p.read_bool()?;
        l.accessibility_id_of_anchor = p.read_i64()?;
        l.accessibility_title = CharSequence::read_from_parcel(p)?;
        l.color_mode = p.read_i32()?;
        l.hide_timeout_milliseconds = p.read_i64()?;
        l.insets_appearance = p.read_i32()?;
        l.insets_behavior = p.read_i32()?;
        l.fit_insets_types = p.read_i32()?;
        l.fit_insets_sides = p.read_i32()?;
        l.fit_insets_ignoring_visibility = p.read_bool()?;
        l.prefer_minimal_post_processing = p.read_bool()?;
        l.blur_behind_radius = p.read_i32()?;
        l.wallpaper_touch_events_enabled = p.read_bool()?;
        l.provided_insets = read_typed_array::<InsetsFrameProvider>(p)?;
        l.forcibly_shown_types = p.read_i32()?;
        l.params_for_rotation = read_nested_params(p, f)?;
        l.display_flags = p.read_i32()?;
        l.desired_hdr_headroom = p.read_f32()?;
        if f.toolkit_set_frame_rate_read_only {
            l.frame_rate_boost_on_touch = p.read_bool()?;
            l.is_frame_rate_power_savings_balanced = p.read_bool()?;
        }
        Ok(l)
    }
}

/// A `LayoutParams` + the flags it is written with, so nested `paramsForRotation` elements use
/// the same gates through the generic typed-array helper.
struct LayoutParamsRef<'a>(&'a LayoutParams, LayoutParamsFlags);

impl Parcelable for LayoutParamsRef<'_> {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.0.write_with(p, &self.1)
    }
    fn read_from_parcel(_: &mut Parcel) -> PResult<Self> {
        Err(BAD_VALUE)
    }
}

fn read_nested_params(p: &mut Parcel, f: &LayoutParamsFlags) -> PResult<Option<Vec<Option<LayoutParams>>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::new();
    for _ in 0..n {
        if p.read_i32()? == 0 {
            v.push(None);
        } else {
            v.push(Some(LayoutParams::read_with(p, f)?));
        }
    }
    Ok(Some(v))
}

impl Default for LayoutParams {
    fn default() -> Self {
        Self::new()
    }
}

impl Parcelable for LayoutParams {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.write_with(p, &LayoutParamsFlags::RELEASE)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Self::read_with(p, &LayoutParamsFlags::RELEASE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32w(x: f32) -> i32 {
        x.to_bits() as i32
    }

    /// `TextUtils.writeToParcel` of a Spanned text with a StyleSpan (bold), a ForegroundColorSpan and an Annotation, as the permission
    /// controller's dialog title ("Allow <b>App</b> to ...") reaches the window manager in `relayout`'s LayoutParams.
    #[test]
    fn a_spanned_char_sequence_is_read_up_to_its_closing_zero() {
        let mut p = Parcel::new();
        p.write_i32(0);
        write_string8(&mut p, Some("Allow RubiscoSuite to access contacts?"));
        // StyleSpan(BOLD): type 7, style, fontWeightAdjustment; where = start, end, flags
        p.write_i32(7);
        p.write_i32(1);
        p.write_i32(i32::MAX);
        for v in [6, 17, 33] {
            p.write_i32(v);
        }
        // ForegroundColorSpan: type 2, colour
        p.write_i32(2);
        p.write_i32(0xff00_ff00u32 as i32);
        for v in [0, 5, 33] {
            p.write_i32(v);
        }
        // Annotation: type 18, key, value (String16)
        p.write_i32(18);
        p.write_string16(Some("k"));
        p.write_string16(Some("value"));
        for v in [0, 38, 33] {
            p.write_i32(v);
        }
        p.write_i32(0);
        // what follows in the LayoutParams must still be readable
        p.write_i32(0x1234);
        p.rewind();
        let cs = CharSequence::read_from_parcel(&mut p).unwrap();
        assert_eq!(cs.0.as_deref(), Some("Allow RubiscoSuite to access contacts?"));
        assert_eq!(p.read_i32().unwrap(), 0x1234);
    }

    #[test]
    fn a_span_with_an_object_payload_is_refused() {
        let mut p = Parcel::new();
        p.write_i32(0);
        write_string8(&mut p, Some("x"));
        p.write_i32(17); // TextAppearanceSpan: typefaces and colour state lists
        p.rewind();
        assert_eq!(CharSequence::read_from_parcel(&mut p).unwrap_err(), BAD_TYPE);
    }

    /// `writeStrongBinder(null)`: a `flat_binder_object` (type 'sb*\x85', flags
    /// `0x7f | FLAT_BINDER_FLAG_ACCEPTS_FDS`, 8 + 8 zero bytes) followed in real libbinder by the
    /// stability int (0 for null) (frameworks/native/libs/binder/Parcel.cpp `flattenBinder`).
    fn null_binder_words() -> Vec<i32> {
        null_binder()
    }

    /// Golden vector for `new LayoutParams()` with nothing changed (what an app sends by
    /// default), derived by walking `writeToParcel` (WindowManager.java:5255) field by field.
    #[test]
    fn default_layout_params_golden() {
        let lp = LayoutParams::new();
        let mut p = Parcel::new();
        lp.write_to_parcel(&mut p);
        let mut e: Vec<i32> = vec![
            -1, -1, 0, 0, // width height (MATCH_PARENT) x y
            2, 0, 0, 0, 0, 0, // type=TYPE_APPLICATION flags privateFlags softInputMode cutoutMode gravity
            f32w(0.0), f32w(0.0), // horizontalMargin verticalMargin
            -1, 0, // format=OPAQUE windowAnimations
            f32w(1.0), f32w(1.0), f32w(-1.0), f32w(-1.0), // alpha dimAmount screenBrightness buttonBrightness
            0, // rotationAnimation
        ];
        e.extend(null_binder_words()); // token
        e.extend(null_binder_words()); // mWindowContextToken
        e.extend([
            -1, // packageName null String16
            1, -1, // title: CharSequence kind 1, writeString8(null)
            -1, // screenOrientation UNSPECIFIED
            f32w(0.0), 0, f32w(0.0), f32w(0.0), // preferredRefreshRate, modeId, min, max
            0, 0, 0, // systemUiVisibility subtreeSystemUiVisibility hasSystemUiListeners
            0, // inputFeatures
            -1, -1, // userActivityTimeout = -1L
            0, 0, 0, 0, // surfaceInsets
            0, 0, 1, // hasManualSurfaceInsets receiveInsetsIgnoringZOrder preservePreviousSurfaceInsets
            0x7fff_ffff, 0x7fff_ffff, // accessibilityIdOfAnchor = UNDEFINED_NODE_ID
            1, -1, // accessibilityTitle null
            0, // mColorMode
            -1, -1, // hideTimeoutMilliseconds
            0, 0, // insetsFlags appearance behavior
            263, 15, 0, 0, // fitInsetsTypes, Sides, IgnoringVisibility, preferMinimalPostProcessing
            0, 1, // mBlurBehindRadius, mWallpaperTouchEventsEnabled
            -1, // providedInsets null
            0, // forciblyShownTypes
            -1, // paramsForRotation null
            0, // mDisplayFlags
            f32w(0.0), // mDesiredHdrHeadroom
            1, 1, // toolkit_set_frame_rate_read_only gate: boost on touch, power savings balanced
        ]);
        assert_eq!(words(&p), e);
        p.rewind();
        let back = LayoutParams::read_from_parcel(&mut p).unwrap();
        assert_eq!(back.type_, 2);
        assert_eq!(back.accessibility_id_of_anchor, LayoutParams::UNDEFINED_NODE_ID);
        assert!(back.frame_rate_boost_on_touch);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn frame_rate_gate_drops_two_words() {
        let lp = LayoutParams::new();
        let off = LayoutParamsFlags { toolkit_set_frame_rate_read_only: false };
        let mut a = Parcel::new();
        lp.write_with(&mut a, &LayoutParamsFlags::RELEASE);
        let mut b = Parcel::new();
        lp.write_with(&mut b, &off);
        assert_eq!(a.data_size(), b.data_size() + 8);
        assert_eq!(&a.data()[..b.data_size()], b.data());
        b.rewind();
        let back = LayoutParams::read_with(&mut b, &off).unwrap();
        assert!(back.is_frame_rate_power_savings_balanced);
    }

    #[test]
    fn full_roundtrip_with_nested_rotation_params_and_insets() {
        let mut lp = LayoutParams::new();
        lp.width = 1080;
        lp.height = 2340;
        lp.type_ = 2038; // TYPE_APPLICATION_OVERLAY
        lp.flags = 0x0102_0200;
        lp.token = Some(test_binder("token"));
        lp.window_context_token = Some(test_binder("ctx"));
        lp.package_name = Some("com.example".into());
        lp.title = CharSequence::text("Main \u{2603}");
        lp.accessibility_title = CharSequence::text("a11y");
        lp.surface_insets = [1, 2, 3, 4];
        lp.user_activity_timeout = 5_000;
        let mut ip = InsetsFrameProvider::new(0x105);
        ip.insets_size = Some(crate::geometry::Insets::new(0, 60, 0, 0));
        lp.provided_insets = Some(vec![Some(ip.clone())]);
        let mut rot = LayoutParams::new();
        rot.width = 2340;
        lp.params_for_rotation = Some(vec![None, Some(rot), None, None]);
        let mut p = Parcel::new();
        lp.write_to_parcel(&mut p);
        p.rewind();
        let b = LayoutParams::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert_eq!((b.width, b.height, b.type_, b.flags), (1080, 2340, 2038, 0x0102_0200));
        assert!(b.token.unwrap().ptr_eq(lp.token.as_ref().unwrap()));
        assert_eq!(b.package_name.as_deref(), Some("com.example"));
        assert_eq!(b.title, CharSequence::text("Main \u{2603}"));
        assert_eq!(b.surface_insets, [1, 2, 3, 4]);
        assert_eq!(b.provided_insets.unwrap()[0].as_ref().unwrap(), &ip);
        let r = b.params_for_rotation.unwrap();
        assert_eq!(r.len(), 4);
        assert!(r[0].is_none() && r[2].is_none());
        assert_eq!(r[1].as_ref().unwrap().width, 2340);
    }

    #[test]
    fn a_spanned_title_without_spans_reads_as_its_text() {
        let mut p = Parcel::new();
        p.write_i32(0); // kind 0 = Spanned
        write_string8(&mut p, Some("styled"));
        p.write_i32(0); // end of spans
        p.rewind();
        assert_eq!(CharSequence::read_from_parcel(&mut p), Ok(CharSequence::text("styled")));
    }
}
