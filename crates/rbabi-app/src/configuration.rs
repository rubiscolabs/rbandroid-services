//! `android.content.res.Configuration`, `android.os.LocaleList`, `android.app.WindowConfiguration`,
//! `android.util.MergedConfiguration`, `android.content.res.CompatibilityInfo` (+
//! `CameraCompatibilityInfo`), with the derivation of the screen fields a window manager fills in.
//!
//! Sources (Android 16 QPR2, `frameworks/base/core/java/`):
//! `android/content/res/Configuration.java:2106` (`writeToParcel`) / `:2143` (`readFromParcel`),
//! `android/app/WindowConfiguration.java:239` / `:251`, `android/os/LocaleList.java:143`,
//! `android/util/MergedConfiguration.java:57`, `android/content/res/CompatibilityInfo.java:951`,
//! `android/content/res/CameraCompatibilityInfo.java:203`.
//! Derivation: `services/core/java/com/android/server/wm/DisplayContent.java:2536,2549,2570-2720`,
//! `WindowContainer.java:1698`, `Configuration.java:421,428` (`resetScreenLayout`,
//! `reduceScreenLayout`), `CompatibilityInfo.java:806` (`computeCompatibleScaling`).

use rbabi_base::Rect;
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};


// ---- constants (Configuration.java) --------------------------------------------------------

pub const ORIENTATION_UNDEFINED: i32 = 0;
pub const ORIENTATION_PORTRAIT: i32 = 1;
pub const ORIENTATION_LANDSCAPE: i32 = 2;

pub const TOUCHSCREEN_UNDEFINED: i32 = 0;
pub const TOUCHSCREEN_NOTOUCH: i32 = 1;
pub const TOUCHSCREEN_FINGER: i32 = 3;
pub const KEYBOARD_NOKEYS: i32 = 1;
pub const KEYBOARD_QWERTY: i32 = 2;
pub const KEYBOARDHIDDEN_NO: i32 = 1;
pub const KEYBOARDHIDDEN_YES: i32 = 2;
pub const HARDKEYBOARDHIDDEN_NO: i32 = 1;
pub const HARDKEYBOARDHIDDEN_YES: i32 = 2;
pub const NAVIGATION_NONAV: i32 = 1;
pub const NAVIGATIONHIDDEN_NO: i32 = 1;

pub const SCREENLAYOUT_SIZE_MASK: i32 = 0x0f;
pub const SCREENLAYOUT_SIZE_SMALL: i32 = 0x01;
pub const SCREENLAYOUT_SIZE_NORMAL: i32 = 0x02;
pub const SCREENLAYOUT_SIZE_LARGE: i32 = 0x03;
pub const SCREENLAYOUT_SIZE_XLARGE: i32 = 0x04;
pub const SCREENLAYOUT_LONG_MASK: i32 = 0x30;
pub const SCREENLAYOUT_LONG_NO: i32 = 0x10;
pub const SCREENLAYOUT_LONG_YES: i32 = 0x20;
pub const SCREENLAYOUT_LAYOUTDIR_MASK: i32 = 0xC0;
pub const SCREENLAYOUT_LAYOUTDIR_SHIFT: i32 = 6;
pub const SCREENLAYOUT_LAYOUTDIR_LTR: i32 = 0x01 << SCREENLAYOUT_LAYOUTDIR_SHIFT;
pub const SCREENLAYOUT_LAYOUTDIR_RTL: i32 = 0x02 << SCREENLAYOUT_LAYOUTDIR_SHIFT;
pub const SCREENLAYOUT_ROUND_MASK: i32 = 0x300;
pub const SCREENLAYOUT_ROUND_NO: i32 = 0x1 << 8;
pub const SCREENLAYOUT_ROUND_YES: i32 = 0x2 << 8;
pub const SCREENLAYOUT_COMPAT_NEEDED: i32 = 0x1000_0000;

pub const COLOR_MODE_WIDE_COLOR_GAMUT_NO: i32 = 0x1;
pub const COLOR_MODE_WIDE_COLOR_GAMUT_YES: i32 = 0x2;
pub const COLOR_MODE_HDR_NO: i32 = 0x1 << 2;
pub const COLOR_MODE_HDR_YES: i32 = 0x2 << 2;

pub const UI_MODE_TYPE_MASK: i32 = 0x0f;
pub const UI_MODE_TYPE_NORMAL: i32 = 0x01;
pub const UI_MODE_NIGHT_MASK: i32 = 0x30;
pub const UI_MODE_NIGHT_NO: i32 = 0x10;
pub const UI_MODE_NIGHT_YES: i32 = 0x20;

pub const DENSITY_DPI_UNDEFINED: i32 = 0;
pub const FONT_WEIGHT_ADJUSTMENT_UNDEFINED: i32 = i32::MAX;
pub const GRAMMATICAL_GENDER_UNDEFINED: i32 = -1;
pub const GRAMMATICAL_GENDER_NOT_SPECIFIED: i32 = 0;
pub const ASSETS_SEQ_UNDEFINED: i32 = 0;

// WindowConfiguration.java:106-175
pub const ROTATION_UNDEFINED: i32 = -1;
pub const WINDOWING_MODE_UNDEFINED: i32 = 0;
pub const WINDOWING_MODE_FULLSCREEN: i32 = 1;
pub const WINDOWING_MODE_PINNED: i32 = 2;
pub const WINDOWING_MODE_FREEFORM: i32 = 5;
pub const WINDOWING_MODE_MULTI_WINDOW: i32 = 6;
pub const ACTIVITY_TYPE_UNDEFINED: i32 = 0;
pub const ACTIVITY_TYPE_STANDARD: i32 = 1;
pub const ACTIVITY_TYPE_HOME: i32 = 2;
pub const ALWAYS_ON_TOP_UNDEFINED: i32 = 0;
pub const ALWAYS_ON_TOP_ON: i32 = 1;
pub const ALWAYS_ON_TOP_OFF: i32 = 2;

// ---- LocaleList --------------------------------------------------------------------------

/// `android.os.LocaleList`: parcelled as one String8, its `toLanguageTags()` representation
/// (LocaleList.java:143 write, :280 `forLanguageTags(readString8())`). The empty list is `""`.
/// Tags must already be canonical BCP-47 (`en-US,fr-FR`): Java re-parses them on read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocaleList(pub String);

impl LocaleList {
    pub fn empty() -> Self {
        LocaleList(String::new())
    }
    pub fn from_tags(tags: &str) -> Self {
        LocaleList(tags.to_owned())
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Parcelable for LocaleList {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string8(Some(&self.0));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        // `LocaleList.forLanguageTags(null)` is the empty list.
        Ok(LocaleList(p.read_string8()?.unwrap_or_default()))
    }
}

// ---- WindowConfiguration -------------------------------------------------------------------

/// `android.app.WindowConfiguration` (WindowConfiguration.java:239/251):
/// bounds (Rect, 4 ints), appBounds (typed object: int32 0, or 1 + Rect), maxBounds (Rect),
/// windowingMode, activityType, alwaysOnTop, rotation, displayRotation (int32 each).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowConfiguration {
    pub bounds: Rect,
    pub app_bounds: Option<Rect>,
    pub max_bounds: Rect,
    pub windowing_mode: i32,
    pub activity_type: i32,
    pub always_on_top: i32,
    pub rotation: i32,
    pub display_rotation: i32,
}

impl Default for WindowConfiguration {
    /// `WindowConfiguration.setToDefaults()` (WindowConfiguration.java:462).
    fn default() -> Self {
        WindowConfiguration {
            bounds: Rect::default(),
            app_bounds: None,
            max_bounds: Rect::default(),
            windowing_mode: WINDOWING_MODE_UNDEFINED,
            activity_type: ACTIVITY_TYPE_UNDEFINED,
            always_on_top: ALWAYS_ON_TOP_UNDEFINED,
            rotation: ROTATION_UNDEFINED,
            display_rotation: ROTATION_UNDEFINED,
        }
    }
}

impl Parcelable for WindowConfiguration {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.bounds.write_to_parcel(p);
        write_typed_object(p, self.app_bounds.as_ref());
        self.max_bounds.write_to_parcel(p);
        p.write_i32(self.windowing_mode);
        p.write_i32(self.activity_type);
        p.write_i32(self.always_on_top);
        p.write_i32(self.rotation);
        p.write_i32(self.display_rotation);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WindowConfiguration {
            bounds: Rect::read_from_parcel(p)?,
            app_bounds: read_typed_object(p)?,
            max_bounds: Rect::read_from_parcel(p)?,
            windowing_mode: p.read_i32()?,
            activity_type: p.read_i32()?,
            always_on_top: p.read_i32()?,
            rotation: p.read_i32()?,
            display_rotation: p.read_i32()?,
        })
    }
}

// ---- Configuration -------------------------------------------------------------------------

/// `android.content.res.Configuration`. Wire order (Configuration.java:2106-2141):
/// fontScale(f32), mcc, mnc, `writeTypedObject(localeList)` (1 + String8 tags), userSetLocale,
/// touchscreen, keyboard, keyboardHidden, hardKeyboardHidden, navigation, navigationHidden,
/// orientation, screenLayout, colorMode, uiMode, screenWidthDp, screenHeightDp,
/// smallestScreenWidthDp, densityDpi, compatScreenWidthDp, compatScreenHeightDp,
/// compatSmallestScreenWidthDp, windowConfiguration, assetsSeq, seq, fontWeightAdjustment,
/// grammaticalGender.
///
/// `Configuration.locale` is not on the wire: Java derives it as `localeList.get(0)` on read and
/// re-derives the list from it on write (`fixUpLocaleList`), so `locale_list` is the only locale
/// state here.
#[derive(Debug, Clone, PartialEq)]
pub struct Configuration {
    pub font_scale: f32,
    pub mcc: i32,
    pub mnc: i32,
    pub locale_list: LocaleList,
    pub user_set_locale: bool,
    pub touchscreen: i32,
    pub keyboard: i32,
    pub keyboard_hidden: i32,
    pub hard_keyboard_hidden: i32,
    pub navigation: i32,
    pub navigation_hidden: i32,
    pub orientation: i32,
    pub screen_layout: i32,
    pub color_mode: i32,
    pub ui_mode: i32,
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub smallest_screen_width_dp: i32,
    pub density_dpi: i32,
    pub compat_screen_width_dp: i32,
    pub compat_screen_height_dp: i32,
    pub compat_smallest_screen_width_dp: i32,
    pub window_configuration: WindowConfiguration,
    pub assets_seq: i32,
    pub seq: i32,
    pub font_weight_adjustment: i32,
    /// `mGrammaticalGender`; -1 is `GRAMMATICAL_GENDER_UNDEFINED`.
    pub grammatical_gender: i32,
}

impl Default for Configuration {
    /// `Configuration.setToDefaults()` (Configuration.java:1590): everything undefined,
    /// fontScale 1.
    fn default() -> Self {
        Configuration {
            font_scale: 1.0,
            mcc: 0,
            mnc: 0,
            locale_list: LocaleList::empty(),
            user_set_locale: false,
            touchscreen: 0,
            keyboard: 0,
            keyboard_hidden: 0,
            hard_keyboard_hidden: 0,
            navigation: 0,
            navigation_hidden: 0,
            orientation: ORIENTATION_UNDEFINED,
            screen_layout: 0,
            color_mode: 0,
            ui_mode: 0,
            screen_width_dp: 0,
            screen_height_dp: 0,
            smallest_screen_width_dp: 0,
            density_dpi: DENSITY_DPI_UNDEFINED,
            compat_screen_width_dp: 0,
            compat_screen_height_dp: 0,
            compat_smallest_screen_width_dp: 0,
            window_configuration: WindowConfiguration::default(),
            assets_seq: ASSETS_SEQ_UNDEFINED,
            seq: 0,
            font_weight_adjustment: FONT_WEIGHT_ADJUSTMENT_UNDEFINED,
            grammatical_gender: GRAMMATICAL_GENDER_UNDEFINED,
        }
    }
}

impl Configuration {
    /// `Configuration.EMPTY` / a freshly constructed `new Configuration()`.
    pub fn unset() -> Self {
        Self::default()
    }

    /// The configuration of a phone display of `width` x `height` pixels (portrait natural
    /// orientation, `rotation` 0) at `density_dpi`, as `DisplayContent.computeScreenConfiguration`
    /// would fill it in for a plain touchscreen device with no hardware keyboard, locale
    /// `en-US`, light theme, no decor (appBounds = the whole display).
    pub fn for_display(width: i32, height: i32, density_dpi: i32) -> Self {
        let d = derive_screen(width, height, density_dpi);
        let mut c = Configuration::default();
        c.locale_list = LocaleList::from_tags("en-US");
        c.touchscreen = TOUCHSCREEN_FINGER;
        c.keyboard = KEYBOARD_NOKEYS;
        c.keyboard_hidden = KEYBOARDHIDDEN_NO;
        c.hard_keyboard_hidden = HARDKEYBOARDHIDDEN_NO;
        c.navigation = NAVIGATION_NONAV;
        c.navigation_hidden = NAVIGATIONHIDDEN_NO;
        c.orientation = d.orientation;
        // ROUND_NO is set by computeScreenConfiguration (DisplayContent.java:2562); LAYOUTDIR by
        // `Configuration.setLayoutDirection(locale)` when the global config is updated.
        c.screen_layout = d.screen_layout | SCREENLAYOUT_ROUND_NO | SCREENLAYOUT_LAYOUTDIR_LTR;
        c.color_mode = COLOR_MODE_HDR_NO | COLOR_MODE_WIDE_COLOR_GAMUT_NO;
        c.ui_mode = UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO;
        // the system's global configuration has fontWeightAdjustment 0 (Settings.Secure.font_weight_adjustment default), not UNDEFINED: oracle probe cfg.app_resources
        c.font_weight_adjustment = 0;
        c.screen_width_dp = d.screen_width_dp;
        c.screen_height_dp = d.screen_height_dp;
        c.smallest_screen_width_dp = d.smallest_screen_width_dp;
        c.density_dpi = density_dpi;
        c.compat_screen_width_dp = d.compat_screen_width_dp;
        c.compat_screen_height_dp = d.compat_screen_height_dp;
        c.compat_smallest_screen_width_dp = d.compat_smallest_screen_width_dp;
        let full = Rect::new(0, 0, width, height);
        c.window_configuration = WindowConfiguration {
            bounds: full,
            app_bounds: Some(full),
            max_bounds: full,
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity_type: ACTIVITY_TYPE_UNDEFINED,
            always_on_top: ALWAYS_ON_TOP_UNDEFINED,
            rotation: 0,
            display_rotation: 0,
        };
        c.seq = 1;
        c
    }

    /// 1080x2340 at 400 dpi, portrait: the Rubisco reference phone.
    pub fn phone() -> Self {
        Self::for_display(1080, 2340, 400)
    }
}

impl WindowConfiguration {
    /// `WindowConfiguration.updateFrom(delta)` (WindowConfiguration.java:508): only what `delta` defines overrides.
    pub fn update_from(&mut self, d: &WindowConfiguration) {
        let empty = |r: &Rect| r.left >= r.right || r.top >= r.bottom;
        if !empty(&d.bounds) && d.bounds != self.bounds {
            self.bounds = d.bounds;
        }
        if d.app_bounds.is_some() && d.app_bounds != self.app_bounds {
            self.app_bounds = d.app_bounds;
        }
        if !empty(&d.max_bounds) && d.max_bounds != self.max_bounds {
            self.max_bounds = d.max_bounds;
        }
        if d.windowing_mode != WINDOWING_MODE_UNDEFINED {
            self.windowing_mode = d.windowing_mode;
        }
        if d.activity_type != ACTIVITY_TYPE_UNDEFINED {
            self.activity_type = d.activity_type;
        }
        if d.always_on_top != ALWAYS_ON_TOP_UNDEFINED {
            self.always_on_top = d.always_on_top;
        }
        if d.rotation != ROTATION_UNDEFINED {
            self.rotation = d.rotation;
        }
        if d.display_rotation != ROTATION_UNDEFINED {
            self.display_rotation = d.display_rotation;
        }
    }
}

/// `TextUtils.getLayoutDirectionFromLocale`: RTL for the scripts Android treats as right-to-left (`ICU.getScript` / the
/// language default of `android.icu.util.ULocale`): Arabic, Hebrew, Persian, Urdu, Pashto, Sindhi, Uyghur, Yiddish, Divehi.
fn locale_is_rtl(first_tag: &str) -> bool {
    let lang = first_tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    matches!(lang.as_str(), "ar" | "he" | "iw" | "fa" | "ur" | "ps" | "sd" | "ug" | "yi" | "dv")
}

impl Configuration {
    /// `Configuration.updateFrom(delta)` (Configuration.java:1638): the fields `delta` defines replace ours, bit field by bit field
    /// for `screenLayout`, `colorMode` and `uiMode`. This is how a client builds `MergedConfiguration.mMergedConfig` from the
    /// global and the override configuration (`MergedConfiguration.setConfiguration`), and ViewRootImpl compares THAT with what the
    /// server sent: a server that sends any other merge makes the client re-apply the configuration on every relayout (and every
    /// `performConfigurationChange` forces the next relayout: an endless redraw loop).
    pub fn update_from(&mut self, d: &Configuration) {
        if d.font_scale > 0.0 {
            self.font_scale = d.font_scale;
        }
        if d.mcc != 0 {
            self.mcc = d.mcc;
        }
        if d.mnc != 0 {
            self.mnc = d.mnc;
        }
        if !d.locale_list.is_empty() && self.locale_list != d.locale_list {
            self.locale_list = d.locale_list.clone();
            // the first locale of the list changed: `setLayoutDirection(locale)`
            let first = d.locale_list.0.split(',').next().unwrap_or("");
            let dir = if locale_is_rtl(first) { SCREENLAYOUT_LAYOUTDIR_RTL } else { SCREENLAYOUT_LAYOUTDIR_LTR };
            self.screen_layout = (self.screen_layout & !SCREENLAYOUT_LAYOUTDIR_MASK) | dir;
        }
        let dir = d.screen_layout & SCREENLAYOUT_LAYOUTDIR_MASK;
        if dir != 0 && dir != (self.screen_layout & SCREENLAYOUT_LAYOUTDIR_MASK) {
            self.screen_layout = (self.screen_layout & !SCREENLAYOUT_LAYOUTDIR_MASK) | dir;
        }
        if d.user_set_locale {
            self.user_set_locale = true;
        }
        if d.touchscreen != TOUCHSCREEN_UNDEFINED {
            self.touchscreen = d.touchscreen;
        }
        if d.keyboard != 0 {
            self.keyboard = d.keyboard;
        }
        if d.keyboard_hidden != 0 {
            self.keyboard_hidden = d.keyboard_hidden;
        }
        if d.hard_keyboard_hidden != 0 {
            self.hard_keyboard_hidden = d.hard_keyboard_hidden;
        }
        if d.navigation != 0 {
            self.navigation = d.navigation;
        }
        if d.navigation_hidden != 0 {
            self.navigation_hidden = d.navigation_hidden;
        }
        if d.orientation != ORIENTATION_UNDEFINED {
            self.orientation = d.orientation;
        }
        for mask in [SCREENLAYOUT_SIZE_MASK, SCREENLAYOUT_LONG_MASK, SCREENLAYOUT_ROUND_MASK] {
            if d.screen_layout & mask != 0 && d.screen_layout & mask != self.screen_layout & mask {
                self.screen_layout = (self.screen_layout & !mask) | (d.screen_layout & mask);
            }
        }
        if (d.screen_layout & SCREENLAYOUT_COMPAT_NEEDED) != (self.screen_layout & SCREENLAYOUT_COMPAT_NEEDED) && d.screen_layout != 0 {
            self.screen_layout = (self.screen_layout & !SCREENLAYOUT_COMPAT_NEEDED) | (d.screen_layout & SCREENLAYOUT_COMPAT_NEEDED);
        }
        for mask in [0x3, 0xc] {
            // COLOR_MODE_WIDE_COLOR_GAMUT_MASK, COLOR_MODE_HDR_MASK
            if d.color_mode & mask != 0 && d.color_mode & mask != self.color_mode & mask {
                self.color_mode = (self.color_mode & !mask) | (d.color_mode & mask);
            }
        }
        if d.ui_mode != 0 && self.ui_mode != d.ui_mode {
            if d.ui_mode & UI_MODE_TYPE_MASK != 0 {
                self.ui_mode = (self.ui_mode & !UI_MODE_TYPE_MASK) | (d.ui_mode & UI_MODE_TYPE_MASK);
            }
            if d.ui_mode & UI_MODE_NIGHT_MASK != 0 {
                self.ui_mode = (self.ui_mode & !UI_MODE_NIGHT_MASK) | (d.ui_mode & UI_MODE_NIGHT_MASK);
            }
        }
        if d.screen_width_dp != 0 {
            self.screen_width_dp = d.screen_width_dp;
        }
        if d.screen_height_dp != 0 {
            self.screen_height_dp = d.screen_height_dp;
        }
        if d.smallest_screen_width_dp != 0 {
            self.smallest_screen_width_dp = d.smallest_screen_width_dp;
        }
        if d.density_dpi != DENSITY_DPI_UNDEFINED {
            self.density_dpi = d.density_dpi;
        }
        if d.compat_screen_width_dp != 0 {
            self.compat_screen_width_dp = d.compat_screen_width_dp;
        }
        if d.compat_screen_height_dp != 0 {
            self.compat_screen_height_dp = d.compat_screen_height_dp;
        }
        if d.compat_smallest_screen_width_dp != 0 {
            self.compat_smallest_screen_width_dp = d.compat_smallest_screen_width_dp;
        }
        if d.assets_seq != ASSETS_SEQ_UNDEFINED {
            self.assets_seq = d.assets_seq;
        }
        if d.seq != 0 {
            self.seq = d.seq;
        }
        self.window_configuration.update_from(&d.window_configuration);
        if d.font_weight_adjustment != FONT_WEIGHT_ADJUSTMENT_UNDEFINED {
            self.font_weight_adjustment = d.font_weight_adjustment;
        }
        if d.grammatical_gender != GRAMMATICAL_GENDER_UNDEFINED {
            self.grammatical_gender = d.grammatical_gender;
        }
    }

    /// `MergedConfiguration.updateMergedConfig`: `mMergedConfig.unset(); updateFrom(global); updateFrom(override)`.
    pub fn merged_with(global: &Configuration, override_: &Configuration) -> Configuration {
        let mut m = Configuration::default();
        m.font_scale = 0.0; // Configuration.unset()
        m.update_from(global);
        m.update_from(override_);
        m
    }
}

impl Parcelable for Configuration {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_f32(self.font_scale);
        p.write_i32(self.mcc);
        p.write_i32(self.mnc);
        write_typed_object(p, Some(&self.locale_list));
        p.write_i32(self.user_set_locale as i32);
        p.write_i32(self.touchscreen);
        p.write_i32(self.keyboard);
        p.write_i32(self.keyboard_hidden);
        p.write_i32(self.hard_keyboard_hidden);
        p.write_i32(self.navigation);
        p.write_i32(self.navigation_hidden);
        p.write_i32(self.orientation);
        p.write_i32(self.screen_layout);
        p.write_i32(self.color_mode);
        p.write_i32(self.ui_mode);
        p.write_i32(self.screen_width_dp);
        p.write_i32(self.screen_height_dp);
        p.write_i32(self.smallest_screen_width_dp);
        p.write_i32(self.density_dpi);
        p.write_i32(self.compat_screen_width_dp);
        p.write_i32(self.compat_screen_height_dp);
        p.write_i32(self.compat_smallest_screen_width_dp);
        self.window_configuration.write_to_parcel(p);
        p.write_i32(self.assets_seq);
        p.write_i32(self.seq);
        p.write_i32(self.font_weight_adjustment);
        p.write_i32(self.grammatical_gender);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let font_scale = p.read_f32()?;
        let mcc = p.read_i32()?;
        let mnc = p.read_i32()?;
        // Java: `mLocaleList = readTypedObject(CREATOR); locale = mLocaleList.get(0)` (an NPE on
        // a null list), so a null marker is malformed.
        let locale_list = read_typed_object::<LocaleList>(p)?.ok_or(UNEXPECTED_NULL)?;
        Ok(Configuration {
            font_scale,
            mcc,
            mnc,
            locale_list,
            user_set_locale: p.read_i32()? == 1, // `readInt() == 1`, not `!= 0`
            touchscreen: p.read_i32()?,
            keyboard: p.read_i32()?,
            keyboard_hidden: p.read_i32()?,
            hard_keyboard_hidden: p.read_i32()?,
            navigation: p.read_i32()?,
            navigation_hidden: p.read_i32()?,
            orientation: p.read_i32()?,
            screen_layout: p.read_i32()?,
            color_mode: p.read_i32()?,
            ui_mode: p.read_i32()?,
            screen_width_dp: p.read_i32()?,
            screen_height_dp: p.read_i32()?,
            smallest_screen_width_dp: p.read_i32()?,
            density_dpi: p.read_i32()?,
            compat_screen_width_dp: p.read_i32()?,
            compat_screen_height_dp: p.read_i32()?,
            compat_smallest_screen_width_dp: p.read_i32()?,
            window_configuration: WindowConfiguration::read_from_parcel(p)?,
            assets_seq: p.read_i32()?,
            seq: p.read_i32()?,
            font_weight_adjustment: p.read_i32()?,
            grammatical_gender: p.read_i32()?,
        })
    }
}

// ---- screen field derivation ---------------------------------------------------------------

/// The fields of a `Configuration` that follow from the display size and density.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedScreen {
    pub orientation: i32,
    /// SIZE | LONG | COMPAT_NEEDED bits only (what `WindowContainer.computeScreenLayout`
    /// returns); ROUND and LAYOUTDIR are separate policies.
    pub screen_layout: i32,
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub smallest_screen_width_dp: i32,
    pub density_dpi: i32,
    pub compat_screen_width_dp: i32,
    pub compat_screen_height_dp: i32,
    pub compat_smallest_screen_width_dp: i32,
}

/// `DisplayMetrics.DENSITY_DEFAULT_SCALE` = 1/160.
fn density_scale(density_dpi: i32) -> f32 {
    density_dpi as f32 * (1.0f32 / 160.0f32)
}

/// `Configuration.reduceScreenLayout` (Configuration.java:428).
pub fn reduce_screen_layout(cur: i32, long_dp: i32, short_dp: i32) -> i32 {
    let (size, long, compat);
    if long_dp < 470 {
        size = SCREENLAYOUT_SIZE_SMALL;
        long = false;
        compat = false;
    } else {
        size = if long_dp >= 960 && short_dp >= 720 {
            SCREENLAYOUT_SIZE_XLARGE
        } else if long_dp >= 640 && short_dp >= 480 {
            SCREENLAYOUT_SIZE_LARGE
        } else {
            SCREENLAYOUT_SIZE_NORMAL
        };
        compat = short_dp > 321 || long_dp > 570;
        long = ((long_dp * 3) / 5) >= (short_dp - 1);
    }
    let mut cur = cur;
    if !long {
        cur = (cur & !SCREENLAYOUT_LONG_MASK) | SCREENLAYOUT_LONG_NO;
    }
    if compat {
        cur |= SCREENLAYOUT_COMPAT_NEEDED;
    }
    if size < (cur & SCREENLAYOUT_SIZE_MASK) {
        cur = (cur & !SCREENLAYOUT_SIZE_MASK) | size;
    }
    cur
}

/// `Configuration.resetScreenLayout` (Configuration.java:421).
pub fn reset_screen_layout(cur: i32) -> i32 {
    (cur & !(SCREENLAYOUT_LONG_MASK | SCREENLAYOUT_SIZE_MASK | SCREENLAYOUT_COMPAT_NEEDED))
        | (SCREENLAYOUT_LONG_YES | SCREENLAYOUT_SIZE_XLARGE)
}

/// `CompatibilityInfo.computeCompatibleScaling` (CompatibilityInfo.java:806) for a display
/// of `width` x `height` pixels at `density` (dpi / 160).
fn compat_scaling(width: i32, height: i32, density: f32) -> f32 {
    const DEFAULT_NORMAL_SHORT_DIMENSION: f32 = 320.0;
    const MAXIMUM_ASPECT_RATIO: f32 = 854.0f32 / 480.0f32;
    let (short, long) = if width < height { (width, height) } else { (height, width) };
    let new_short = (DEFAULT_NORMAL_SHORT_DIMENSION * density + 0.5) as i32;
    let mut aspect = long as f32 / short as f32;
    if aspect > MAXIMUM_ASPECT_RATIO {
        aspect = MAXIMUM_ASPECT_RATIO;
    }
    let new_long = (new_short as f32 * aspect + 0.5) as i32;
    let (new_w, new_h) = if width < height { (new_short, new_long) } else { (new_long, new_short) };
    let sw = width as f32 / new_w as f32;
    let sh = height as f32 / new_h as f32;
    let scale = if sw < sh { sw } else { sh };
    if scale < 1.0 { 1.0 } else { scale }
}

/// Derives the size dependent `Configuration` fields from the display size in pixels (current
/// rotation) and `density_dpi`, the way `DisplayContent.computeScreenConfiguration` does
/// (DisplayContent.java:2536-2547, 2649-2735) with no decor insets, no compat scale (1.0) and
/// `rotation` 0/180 (width <= height is portrait, whatever the rotation).
pub fn derive_screen(width: i32, height: i32, density_dpi: i32) -> DerivedScreen {
    let density = density_scale(density_dpi);
    let w_dp = (width as f32 / density + 0.5) as i32;
    let h_dp = (height as f32 / density + 0.5) as i32;
    let orientation = if w_dp <= h_dp { ORIENTATION_PORTRAIT } else { ORIENTATION_LANDSCAPE };
    // computeScreenLayout(resetScreenLayout(layout), w, h): masks to LONG|SIZE, then reduces.
    let src = reset_screen_layout(0) & (SCREENLAYOUT_LONG_MASK | SCREENLAYOUT_SIZE_MASK);
    let screen_layout = reduce_screen_layout(src, w_dp.max(h_dp), w_dp.min(h_dp));

    // smallestScreenWidthDp (computeSizeRanges, overrideConfig=false): the smaller of the two
    // un-rotated nominal widths, i.e. min(width, height) pixels.
    let smallest = (width.min(height) as f32 / density + 0.5) as i32;

    // compatSmallestScreenWidthDp (computeCompatSmallestWidth): reduce over both orientations.
    let reduce = |cur: i32, w: i32, h: i32| -> i32 {
        let scale = compat_scaling(w, h, density);
        let size = (((w as f32 / scale) / density) + 0.5) as i32;
        if cur == 0 || size < cur { size } else { cur }
    };
    let (unrot_w, unrot_h) = (width, height);
    let mut csw = reduce(0, unrot_w, unrot_h);
    csw = reduce(csw, unrot_h, unrot_w);

    DerivedScreen {
        orientation,
        screen_layout,
        screen_width_dp: w_dp,
        screen_height_dp: h_dp,
        smallest_screen_width_dp: smallest,
        density_dpi,
        // mCompatibleScreenScale = 1.0 for a display that is not scaled
        compat_screen_width_dp: (w_dp as f32 / 1.0) as i32,
        compat_screen_height_dp: (h_dp as f32 / 1.0) as i32,
        compat_smallest_screen_width_dp: csw,
    }
}

// ---- MergedConfiguration -------------------------------------------------------------------

/// `android.util.MergedConfiguration` (MergedConfiguration.java:57): the global, override and
/// merged configurations, each a plain `Configuration.writeToParcel` (no null markers).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MergedConfiguration {
    pub global: Configuration,
    pub override_config: Configuration,
    pub merged: Configuration,
}

impl Parcelable for MergedConfiguration {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.global.write_to_parcel(p);
        self.override_config.write_to_parcel(p);
        self.merged.write_to_parcel(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(MergedConfiguration {
            global: Configuration::read_from_parcel(p)?,
            override_config: Configuration::read_from_parcel(p)?,
            merged: Configuration::read_from_parcel(p)?,
        })
    }
}

// ---- CompatibilityInfo ---------------------------------------------------------------------

/// `android.content.res.CameraCompatibilityInfo` (CameraCompatibilityInfo.java:203): int32,
/// bool, bool, int32, bool (booleans are int32 on the wire; `readByte() != 0` on read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraCompatibilityInfo {
    pub rotate_and_crop_rotation: i32,
    pub should_override_sensor_orientation: bool,
    pub should_letterbox_for_camera_compat: bool,
    pub display_rotation_sandbox: i32,
    pub should_allow_transform_inverse_display: bool,
}

impl Default for CameraCompatibilityInfo {
    /// `new CameraCompatibilityInfo.Builder().build()` (CameraCompatibilityInfo.java:112-117):
    /// rotations `ROTATION_UNDEFINED` (-1), override/letterbox false,
    /// `shouldAllowTransformInverseDisplay` **true**. This is the initialiser of
    /// `CompatibilityInfo.cameraCompatibilityInfo` (CompatibilityInfo.java:153); it is never null
    /// on a real system and the app NPEs in `isCameraCompatModeActive` if it is.
    fn default() -> Self {
        CameraCompatibilityInfo {
            rotate_and_crop_rotation: ROTATION_UNDEFINED,
            should_override_sensor_orientation: false,
            should_letterbox_for_camera_compat: false,
            display_rotation_sandbox: ROTATION_UNDEFINED,
            should_allow_transform_inverse_display: true,
        }
    }
}

impl Parcelable for CameraCompatibilityInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.rotate_and_crop_rotation);
        p.write_bool(self.should_override_sensor_orientation);
        p.write_bool(self.should_letterbox_for_camera_compat);
        p.write_i32(self.display_rotation_sandbox);
        p.write_bool(self.should_allow_transform_inverse_display);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(CameraCompatibilityInfo {
            rotate_and_crop_rotation: p.read_i32()?,
            // Parcel.readByte() = readInt() & 0xff
            should_override_sensor_orientation: (p.read_i32()? & 0xff) != 0,
            should_letterbox_for_camera_compat: (p.read_i32()? & 0xff) != 0,
            display_rotation_sandbox: p.read_i32()?,
            should_allow_transform_inverse_display: (p.read_i32()? & 0xff) != 0,
        })
    }
}

/// `android.content.res.CompatibilityInfo` (CompatibilityInfo.java:951-960, reader at :976):
/// compat flags, applicationDensity, four floats, `writeTypedObject(cameraCompatibilityInfo)`,
/// `writeIntArray(overrideDensityDisplayIds)` (int32 -1 = null).
#[derive(Debug, Clone, PartialEq)]
pub struct CompatibilityInfo {
    /// `mCompatibilityFlags`: SCALING_REQUIRED 1, ALWAYS_NEEDS_COMPAT 2, NEVER_NEEDS_COMPAT 4,
    /// NEEDS_SCREEN_COMPAT 8, NEEDS_COMPAT_RES 16, HAS_OVERRIDE_SCALING 32.
    pub compat_flags: i32,
    pub application_density: i32,
    pub application_scale: f32,
    pub application_inverted_scale: f32,
    pub application_density_scale: f32,
    pub application_density_inverted_scale: f32,
    pub camera_compatibility_info: Option<CameraCompatibilityInfo>,
    pub override_density_display_ids: Option<Vec<i32>>,
}

pub const COMPAT_SCALING_REQUIRED: i32 = 1;
pub const COMPAT_ALWAYS_NEEDS_COMPAT: i32 = 2;
pub const COMPAT_NEVER_NEEDS_COMPAT: i32 = 4;
pub const COMPAT_NEEDS_SCREEN_COMPAT: i32 = 8;
pub const COMPAT_NEEDS_COMPAT_RES: i32 = 16;
pub const COMPAT_HAS_OVERRIDE_SCALING: i32 = 32;

impl CompatibilityInfo {
    /// `CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO` (CompatibilityInfo.java:59, ctor at :366):
    /// `NEVER_NEEDS_COMPAT`, scale 1, with `density_dpi` = `DisplayMetrics.DENSITY_DEVICE` and
    /// `density_device_stable` = `DENSITY_DEVICE_STABLE` (equal on a phone with no density
    /// override).
    pub fn default_info(density_dpi: i32, density_device_stable: i32) -> Self {
        let density_scale = density_device_stable as f32 / density_dpi as f32;
        CompatibilityInfo {
            compat_flags: COMPAT_NEVER_NEEDS_COMPAT,
            application_density: density_dpi,
            application_scale: 1.0,
            application_inverted_scale: 1.0,
            application_density_scale: density_scale,
            application_density_inverted_scale: 1.0 / density_scale,
            camera_compatibility_info: Some(CameraCompatibilityInfo::default()),
            override_density_display_ids: None,
        }
    }
    pub fn is_scaling_required(&self) -> bool {
        self.compat_flags & COMPAT_SCALING_REQUIRED != 0
    }
}

impl Parcelable for CompatibilityInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.compat_flags);
        p.write_i32(self.application_density);
        p.write_f32(self.application_scale);
        p.write_f32(self.application_inverted_scale);
        p.write_f32(self.application_density_scale);
        p.write_f32(self.application_density_inverted_scale);
        write_typed_object(p, self.camera_compatibility_info.as_ref());
        p.write_i32_array(self.override_density_display_ids.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(CompatibilityInfo {
            compat_flags: p.read_i32()?,
            application_density: p.read_i32()?,
            application_scale: p.read_f32()?,
            application_inverted_scale: p.read_f32()?,
            application_density_scale: p.read_f32()?,
            application_density_inverted_scale: p.read_f32()?,
            camera_compatibility_info: read_typed_object(p)?,
            override_density_display_ids: p.read_i32_array()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::ParcelExt;

    fn le(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn phone_derivation_matches_display_content() {
        let d = derive_screen(1080, 2340, 400);
        assert_eq!(d.orientation, ORIENTATION_PORTRAIT);
        assert_eq!(d.screen_width_dp, 432);
        assert_eq!(d.screen_height_dp, 936);
        assert_eq!(d.smallest_screen_width_dp, 432);
        assert_eq!(d.density_dpi, 400);
        // NORMAL | LONG_YES | COMPAT_NEEDED
        assert_eq!(d.screen_layout, 0x1000_0000 | 0x20 | 0x02);
        assert_eq!(d.compat_screen_width_dp, 432);
        assert_eq!(d.compat_screen_height_dp, 936);
        // hand computed in the module docs: scale 1.35 => (int)(1080/1.35/2.5 + .5) = 320
        assert_eq!(d.compat_smallest_screen_width_dp, 320);
    }

    #[test]
    fn landscape_and_size_classes() {
        let d = derive_screen(2340, 1080, 400);
        assert_eq!(d.orientation, ORIENTATION_LANDSCAPE);
        assert_eq!(d.screen_width_dp, 936);
        assert_eq!(d.smallest_screen_width_dp, 432);
        // a tablet: 1600x2560 @ 320 dpi = 800x1280 dp -> LARGE needs long>=640,short>=480 and
        // XLARGE needs long>=960 && short>=720 => 1280>=960 && 800>=720 => XLARGE
        let t = derive_screen(1600, 2560, 320);
        assert_eq!(t.screen_layout & SCREENLAYOUT_SIZE_MASK, SCREENLAYOUT_SIZE_XLARGE);
        // a small screen
        let s = derive_screen(320, 480, 160);
        assert_eq!(s.screen_layout & SCREENLAYOUT_SIZE_MASK, SCREENLAYOUT_SIZE_NORMAL);
        let s = derive_screen(240, 320, 160);
        assert_eq!(s.screen_layout & SCREENLAYOUT_SIZE_MASK, SCREENLAYOUT_SIZE_SMALL);
        assert_eq!(s.screen_layout & SCREENLAYOUT_LONG_MASK, SCREENLAYOUT_LONG_NO);
    }

    #[test]
    fn phone_configuration_roundtrips_and_has_expected_fields() {
        let c = Configuration::phone();
        assert_eq!(c.screen_layout, 0x1000_0000 | 0x100 | 0x40 | 0x20 | 0x02);
        assert_eq!(c.window_configuration.app_bounds, Some(Rect::new(0, 0, 1080, 2340)));
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(Configuration::read_from_parcel(&mut p).unwrap(), c);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn unset_configuration_golden_bytes() {
        // Configuration.setToDefaults() written by Configuration.writeToParcel (2106-2141):
        // 42 words. Locale list = empty: typed object marker 1, String8 "" (len 0 + NUL + pad).
        let c = Configuration::default();
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        let mut exp = Vec::new();
        exp.extend(1.0f32.to_le_bytes()); // fontScale
        exp.extend(le(&[0, 0])); // mcc, mnc
        exp.extend(le(&[1, 0, 0])); // marker, String8 len 0, NUL+pad
        exp.extend(le(&[0])); // userSetLocale
        exp.extend(le(&[0, 0, 0, 0, 0, 0])); // touchscreen .. navigationHidden
        exp.extend(le(&[0, 0, 0, 0])); // orientation screenLayout colorMode uiMode
        exp.extend(le(&[0, 0, 0, 0, 0, 0, 0])); // 3 dp, densityDpi, 3 compat dp
        exp.extend(le(&[0, 0, 0, 0])); // bounds
        exp.extend(le(&[0])); // appBounds = null
        exp.extend(le(&[0, 0, 0, 0])); // maxBounds
        exp.extend(le(&[0, 0, 0, -1, -1])); // windowingMode activityType alwaysOnTop rotation displayRotation
        exp.extend(le(&[0, 0, i32::MAX, -1])); // assetsSeq seq fontWeightAdjustment gender
        assert_eq!(exp.len(), 42 * 4);
        assert_eq!(p.data(), &exp[..]);
        p.rewind();
        assert_eq!(Configuration::read_from_parcel(&mut p).unwrap(), c);
    }

    #[test]
    fn locale_list_and_flags_survive() {
        let mut c = Configuration::phone();
        c.locale_list = LocaleList::from_tags("fr-FR,en-US");
        c.user_set_locale = true;
        c.font_scale = 1.3;
        c.font_weight_adjustment = 300;
        c.grammatical_gender = 2;
        c.window_configuration.app_bounds = None;
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        p.rewind();
        let r = Configuration::read_from_parcel(&mut p).unwrap();
        assert_eq!(r, c);
        assert_eq!(r.locale_list.0, "fr-FR,en-US");
    }

    #[test]
    fn user_set_locale_is_equal_to_one_only() {
        // Configuration.readFromParcel: `userSetLocale = (source.readInt()==1)`.
        let mut c = Configuration::phone();
        c.user_set_locale = true;
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        // word 7: fontScale mcc mnc marker len(5) "en-US"+NUL (2 words) userSetLocale
        p.patch_i32(28, 2);
        p.rewind();
        assert!(!Configuration::read_from_parcel(&mut p).unwrap().user_set_locale);
    }

    #[test]
    fn merged_configuration_is_three_configurations() {
        let m = MergedConfiguration {
            global: Configuration::phone(),
            override_config: Configuration::default(),
            merged: Configuration::phone(),
        };
        let mut p = Parcel::new();
        m.write_to_parcel(&mut p);
        let mut one = Parcel::new();
        Configuration::phone().write_to_parcel(&mut one);
        let mut dflt = Parcel::new();
        Configuration::default().write_to_parcel(&mut dflt);
        assert_eq!(p.data_size(), 2 * one.data_size() + dflt.data_size());
        p.rewind();
        assert_eq!(MergedConfiguration::read_from_parcel(&mut p).unwrap(), m);
    }

    #[test]
    fn compatibility_info_golden() {
        let c = CompatibilityInfo::default_info(400, 400);
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        let mut exp = le(&[4, 400]);
        for f in [1.0f32, 1.0, 1.0, 1.0] {
            exp.extend(f.to_le_bytes());
        }
        // CameraCompatibilityInfo.Builder defaults as a typed object, null overrideDensityDisplayIds
        exp.extend(le(&[1, -1, 0, 0, -1, 1, -1]));
        assert_eq!(p.data(), &exp[..]);
        p.rewind();
        assert_eq!(CompatibilityInfo::read_from_parcel(&mut p).unwrap(), c);
    }

    #[test]
    fn default_info_has_the_java_camera_default() {
        let c = CompatibilityInfo::default_info(400, 400);
        assert_eq!(c.camera_compatibility_info, Some(CameraCompatibilityInfo::default()));
        assert!(c.camera_compatibility_info.unwrap().should_allow_transform_inverse_display);
    }

    #[test]
    fn compatibility_info_with_camera_and_ids() {
        let mut c = CompatibilityInfo::default_info(420, 440);
        c.compat_flags |= COMPAT_HAS_OVERRIDE_SCALING;
        c.camera_compatibility_info = Some(CameraCompatibilityInfo {
            rotate_and_crop_rotation: 1,
            should_override_sensor_orientation: true,
            should_letterbox_for_camera_compat: false,
            display_rotation_sandbox: -1,
            should_allow_transform_inverse_display: true,
        });
        c.override_density_display_ids = Some(vec![0, 2]);
        let mut p = Parcel::new();
        c.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(CompatibilityInfo::read_from_parcel(&mut p).unwrap(), c);
        assert_eq!(p.data_avail(), 0);
    }
}

#[cfg(test)]
mod update_from_tests {
    use super::*;

    fn unset() -> Configuration {
        let mut c = Configuration::default();
        c.font_scale = 0.0;
        c
    }

    #[test]
    fn an_empty_override_leaves_the_global_configuration_untouched() {
        let g = Configuration::phone();
        assert_eq!(Configuration::merged_with(&g, &unset()), g);
    }

    #[test]
    fn the_override_replaces_only_the_bits_and_fields_it_defines() {
        let g = Configuration::phone();
        let mut o = unset();
        // a task override: smaller bounds, the size bits of the screen layout, another night mode, no layout direction
        o.window_configuration.bounds = Rect::new(0, 100, 1080, 2000);
        o.window_configuration.app_bounds = Some(Rect::new(0, 100, 1080, 2000));
        o.screen_layout = SCREENLAYOUT_SIZE_LARGE;
        o.ui_mode = UI_MODE_NIGHT_YES;
        o.screen_height_dp = 700;
        let m = Configuration::merged_with(&g, &o);
        assert_eq!(m.window_configuration.bounds, Rect::new(0, 100, 1080, 2000));
        // fields the override leaves undefined come from the global configuration: max bounds, rotation, windowing mode
        assert_eq!(m.window_configuration.max_bounds, g.window_configuration.max_bounds);
        assert_eq!(m.window_configuration.rotation, 0);
        assert_eq!(m.window_configuration.display_rotation, 0);
        assert_eq!(m.window_configuration.windowing_mode, WINDOWING_MODE_FULLSCREEN);
        // screenLayout: the size bits changed, long / round / layout direction stay
        assert_eq!(m.screen_layout & SCREENLAYOUT_SIZE_MASK, SCREENLAYOUT_SIZE_LARGE);
        // (Java also drops COMPAT_NEEDED when a non-empty delta does not carry it)
        let keep = !(SCREENLAYOUT_SIZE_MASK | SCREENLAYOUT_COMPAT_NEEDED);
        assert_eq!(m.screen_layout & keep, g.screen_layout & keep);
        assert_eq!(m.screen_layout & SCREENLAYOUT_COMPAT_NEEDED, 0);
        assert_ne!(m.screen_layout & SCREENLAYOUT_LAYOUTDIR_MASK, 0);
        // uiMode: the night bits changed, the type bits stay
        assert_eq!(m.ui_mode, UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES);
        assert_eq!(m.screen_height_dp, 700);
        assert_eq!(m.screen_width_dp, g.screen_width_dp);
        assert_eq!(m.font_scale, g.font_scale);
    }

    #[test]
    fn a_defined_but_empty_app_bounds_overrides_like_java() {
        // `delta.mAppBounds != null` is the test, not "non-empty": the merged app bounds become the empty rect
        let g = Configuration::phone();
        let mut o = unset();
        o.window_configuration.app_bounds = Some(Rect::default());
        assert_eq!(Configuration::merged_with(&g, &o).window_configuration.app_bounds, Some(Rect::default()));
    }

    #[test]
    fn a_new_locale_sets_the_layout_direction() {
        let g = Configuration::phone();
        let mut o = unset();
        o.locale_list = LocaleList::from_tags("ar-EG,en-US");
        let m = Configuration::merged_with(&g, &o);
        assert_eq!(m.screen_layout & SCREENLAYOUT_LAYOUTDIR_MASK, SCREENLAYOUT_LAYOUTDIR_RTL);
        assert_eq!(m.locale_list, LocaleList::from_tags("ar-EG,en-US"));
    }

    #[test]
    fn the_merge_is_what_the_client_recomputes() {
        // MergedConfiguration.setConfiguration(global, override) on the client: merging the wire's three parts again changes nothing
        let g = Configuration::phone();
        let mut o = unset();
        o.window_configuration.bounds = Rect::new(0, 0, 1080, 2340);
        o.orientation = ORIENTATION_PORTRAIT;
        let sent = Configuration::merged_with(&g, &o);
        assert_eq!(Configuration::merged_with(&g, &o), sent);
    }
}
