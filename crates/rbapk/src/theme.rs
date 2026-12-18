//! Theme attribute resolution (`Resources.Theme`) over one or more resource tables.
//!
//! A theme is an ordered list of styles (`applyStyle`, the later one wins) and every style is a chain: the style's own items, then its
//! parent's, and so on (`Bag::parent`; `aapt2` writes the implicit `Foo.Bar` -> `Foo` parent explicitly). An attribute is looked up in
//! the last applied style's chain first. A value that is itself a theme attribute (`?attr/colorBackground`) is looked up again in the
//! same theme; a resource reference (`@color/x`, `@drawable/y`) is left to the caller ([`ResourceSet::resolve_value`] /
//! [`Theme::color`]), because what a drawable *is* depends on who asks.
//!
//! This is what `ContextThemeWrapper` / `TypedArray` do for the system server's starting window (`SplashscreenContentDrawer` reads
//! `windowSplashScreenBackground`, `windowBackground`... from the activity's theme): the framework's own table has to be in the
//! set, because `Theme.AppCompat.*` ends in `android:Theme.Material` / `Theme.Holo` and many items are `?android:attr/...`.

use crate::arsc::{EntryValue, ResourceSet};
use crate::config::Config;
use crate::value::{Value, ty};

/// Public framework attribute ids (`android.R.attr`, stable API; checked against the image's `framework-res.apk` by the tests).
pub mod attr {
    pub const COLOR_BACKGROUND: u32 = 0x0101_0031;
    pub const WINDOW_BACKGROUND: u32 = 0x0101_0054;
    pub const WINDOW_IS_FLOATING: u32 = 0x0101_0057;
    pub const WINDOW_IS_TRANSLUCENT: u32 = 0x0101_0058;
    pub const WINDOW_FULLSCREEN: u32 = 0x0101_020d;
    pub const WINDOW_NO_DISPLAY: u32 = 0x0101_021e;
    pub const WINDOW_DISABLE_PREVIEW: u32 = 0x0101_0222;
    pub const WINDOW_SHOW_WALLPAPER: u32 = 0x0101_0292;
    pub const WINDOW_SPLASH_SCREEN_BACKGROUND: u32 = 0x0101_062c;
    pub const WINDOW_SPLASH_SCREEN_ANIMATED_ICON: u32 = 0x0101_062d;
    pub const WINDOW_SPLASH_SCREEN_BRANDING_IMAGE: u32 = 0x0101_062f;
    pub const WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR: u32 = 0x0101_0630;
    pub const WINDOW_SPLASH_SCREEN_BEHAVIOR: u32 = 0x0101_0668;
}

/// Framework styles (`android.R.style`) the platform picks as the base theme of an activity that names none.
pub mod style {
    pub const THEME: u32 = 0x0103_0005;
    pub const THEME_HOLO: u32 = 0x0103_006b;
    pub const THEME_DEVICE_DEFAULT: u32 = 0x0103_0128;
    pub const THEME_DEVICE_DEFAULT_LIGHT_DARK_ACTION_BAR: u32 = 0x0103_013f;
    pub const THEME_DEVICE_DEFAULT_DAY_NIGHT: u32 = 0x0103_02e3;
}

/// `Resources.selectDefaultTheme(0, targetSdk)`: the theme of an activity whose manifest names none (and neither does its application).
pub fn default_theme(target_sdk: i32) -> u32 {
    match target_sdk {
        ..=10 => style::THEME,
        11..=13 => style::THEME_HOLO,
        14..=23 => style::THEME_DEVICE_DEFAULT,
        24..=28 => style::THEME_DEVICE_DEFAULT_LIGHT_DARK_ACTION_BAR,
        _ => style::THEME_DEVICE_DEFAULT_DAY_NIGHT,
    }
}

const MAX_DEPTH: usize = 32;

pub struct Theme<'a> {
    set: &'a ResourceSet<'a>,
    cfg: &'a Config,
    applied: Vec<u32>,
}

impl<'a> Theme<'a> {
    pub fn new(set: &'a ResourceSet<'a>, cfg: &'a Config) -> Theme<'a> {
        Theme { set, cfg, applied: vec![] }
    }

    /// `Theme.applyStyle(style, force = true)`. A style id that is not a style is ignored by lookups.
    pub fn apply_style(&mut self, style: u32) -> &mut Self {
        if style != 0 {
            self.applied.push(style);
        }
        self
    }

    /// The style and its parents, child first (cycles and absurd depths cut).
    pub fn style_chain(&self, style: u32) -> Vec<u32> {
        let mut out = vec![];
        let mut cur = style;
        while cur != 0 && out.len() < MAX_DEPTH && !out.contains(&cur) {
            out.push(cur);
            cur = match self.set.entry(cur, self.cfg) {
                Ok(Some(e)) => match e.value {
                    EntryValue::Bag(b) => b.parent,
                    EntryValue::Simple(_) => 0,
                },
                _ => 0,
            };
        }
        out
    }

    fn in_style(&self, style: u32, attr: u32) -> Option<Value> {
        for s in self.style_chain(style) {
            if let Ok(Some(e)) = self.set.entry(s, self.cfg) {
                if let EntryValue::Bag(b) = e.value {
                    if let Some(i) = b.items.iter().find(|i| i.name == attr) {
                        return Some(i.value.clone());
                    }
                }
            }
        }
        None
    }

    /// The item the theme gives `attr`, as written (a `?attr` reference is not followed).
    pub fn raw(&self, attr: u32) -> Option<Value> {
        self.applied.iter().rev().find_map(|s| self.in_style(*s, attr))
    }

    /// `Theme.resolveAttribute(attr)`: `?attr` references are followed through the theme; resource references are not.
    pub fn get(&self, attr: u32) -> Option<Value> {
        let mut v = self.raw(attr)?;
        for _ in 0..MAX_DEPTH {
            match v {
                Value::Attribute(a) | Value::DynamicAttribute(a) => v = self.raw(a)?,
                other => return Some(other),
            }
        }
        None
    }

    /// A boolean attribute (`@bool/x` followed).
    pub fn get_bool(&self, attr: u32) -> Option<bool> {
        match self.set.resolve_value(&self.get(attr)?, self.cfg, 0)? {
            Value::Bool(b) => Some(b),
            Value::Int(i) => Some(i != 0),
            Value::Hex(h) => Some(h != 0),
            _ => None,
        }
    }

    /// An integer / enum attribute (`windowSplashScreenBehavior`).
    pub fn get_int(&self, attr: u32) -> Option<i32> {
        match self.set.resolve_value(&self.get(attr)?, self.cfg, 0)? {
            Value::Int(i) => Some(i),
            Value::Hex(h) => Some(h as i32),
            Value::Bool(b) => Some(b as i32),
            _ => None,
        }
    }

    /// The resource id an attribute refers to (`@drawable/bg`), `None` for an inline value or `@null`.
    pub fn get_ref(&self, attr: u32) -> Option<u32> {
        match self.get(attr)? {
            Value::Reference(id) | Value::DynamicReference(id) if id != 0 => Some(id),
            _ => None,
        }
    }

    /// A colour attribute, ARGB. Inline colours and `@color/x` chains; a colour state list (a file) has no single colour: `None`.
    pub fn color(&self, attr: u32) -> Option<u32> {
        argb(&self.set.resolve_value(&self.get(attr)?, self.cfg, 0)?)
    }
}

/// The ARGB word of a colour value (`#RGB` / `#RRGGBB` get alpha 0xff).
pub fn argb(v: &Value) -> Option<u32> {
    match v {
        Value::Color(t, d) => Some(match *t {
            ty::INT_COLOR_RGB8 | ty::INT_COLOR_RGB4 => 0xff00_0000 | (d & 0x00ff_ffff),
            _ => *d,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Apk;
    use std::path::{Path, PathBuf};

    fn ws(p: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p)
    }

    fn framework() -> Option<Apk> {
        Apk::open(ws("android/rootfs/system/framework/framework-res.apk")).ok()
    }

    /// The constants above are the ids of the image's framework (so a wrong one cannot hide behind a stable-API assumption).
    #[test]
    fn attribute_and_style_ids_are_the_frameworks() {
        let Some(fw) = framework() else { return };
        let t = fw.resources().unwrap().unwrap();
        for (name, id) in [
            ("colorBackground", attr::COLOR_BACKGROUND),
            ("windowBackground", attr::WINDOW_BACKGROUND),
            ("windowIsFloating", attr::WINDOW_IS_FLOATING),
            ("windowIsTranslucent", attr::WINDOW_IS_TRANSLUCENT),
            ("windowFullscreen", attr::WINDOW_FULLSCREEN),
            ("windowNoDisplay", attr::WINDOW_NO_DISPLAY),
            ("windowDisablePreview", attr::WINDOW_DISABLE_PREVIEW),
            ("windowShowWallpaper", attr::WINDOW_SHOW_WALLPAPER),
            ("windowSplashScreenBackground", attr::WINDOW_SPLASH_SCREEN_BACKGROUND),
            ("windowSplashScreenAnimatedIcon", attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON),
            ("windowSplashScreenBrandingImage", attr::WINDOW_SPLASH_SCREEN_BRANDING_IMAGE),
            ("windowSplashScreenIconBackgroundColor", attr::WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR),
            ("windowSplashScreenBehavior", attr::WINDOW_SPLASH_SCREEN_BEHAVIOR),
        ] {
            assert_eq!(t.find_id(&format!("android:attr/{name}")), Some(id), "{name}");
        }
        for (name, id) in [
            ("Theme", style::THEME),
            ("Theme.Holo", style::THEME_HOLO),
            ("Theme.DeviceDefault", style::THEME_DEVICE_DEFAULT),
            ("Theme.DeviceDefault.Light.DarkActionBar", style::THEME_DEVICE_DEFAULT_LIGHT_DARK_ACTION_BAR),
            ("Theme.DeviceDefault.DayNight", style::THEME_DEVICE_DEFAULT_DAY_NIGHT),
        ] {
            assert_eq!(t.find_id(&format!("android:style/{name}")), Some(id), "{name}");
        }
    }

    #[test]
    fn the_default_theme_follows_the_target_sdk() {
        assert_eq!(default_theme(8), style::THEME);
        assert_eq!(default_theme(12), style::THEME_HOLO);
        assert_eq!(default_theme(22), style::THEME_DEVICE_DEFAULT);
        assert_eq!(default_theme(26), style::THEME_DEVICE_DEFAULT_LIGHT_DARK_ACTION_BAR);
        assert_eq!(default_theme(36), style::THEME_DEVICE_DEFAULT_DAY_NIGHT);
    }

    /// The framework's own day / night theme: light gives a light `colorBackground`, night a dark one, through `?attr` chains in the framework table.
    #[test]
    fn framework_day_night_theme_resolves_through_attribute_references() {
        let Some(fw) = framework() else { return };
        let t = fw.resources().unwrap().unwrap();
        let set = ResourceSet::new(vec![t]);
        let day = Config::phone(480, 36);
        let night = Config::phone(480, 36).with_night(true);
        let mut d = Theme::new(&set, &day);
        d.apply_style(style::THEME_DEVICE_DEFAULT_DAY_NIGHT);
        let mut n = Theme::new(&set, &night);
        n.apply_style(style::THEME_DEVICE_DEFAULT_DAY_NIGHT);
        let lum = |c: u32| ((c >> 16) & 255) + ((c >> 8) & 255) + (c & 255);
        let (cd, cn) = (d.color(attr::COLOR_BACKGROUND).expect("day colorBackground"), n.color(attr::COLOR_BACKGROUND).expect("night colorBackground"));
        assert!(lum(cd) > 600, "day background is light: {cd:#x}");
        assert!(lum(cn) < 200, "night background is dark: {cn:#x}");
        // windowBackground is `?colorBackground` in the platform's own theme: the same colour through one more hop
        assert_eq!(d.get(attr::WINDOW_BACKGROUND).and_then(|v| set.resolve_value(&v, &day, 0)).as_ref().and_then(argb), Some(cd));
    }

    fn luanti() -> Option<Apk> {
        Apk::open(ws("android/apks/net.minetest.minetest_5180001.apk")).ok()
    }

    /// A real app (Luanti): `AppTheme` -> `Theme.AppCompat.DayNight.NoActionBar` -> ... -> the framework; the app's own `windowBackground`
    /// (a drawable reference) wins over everything above it, the fullscreen flag it sets is read, the splash attributes it does not set are absent.
    #[test]
    fn luanti_theme_chain_crosses_from_the_app_into_the_framework() {
        let (Some(app), Some(fw)) = (luanti(), framework()) else { return };
        let (at, ft) = (app.resources().unwrap().unwrap(), fw.resources().unwrap().unwrap());
        let set = ResourceSet::new(vec![at, ft]);
        let cfg = Config::phone(480, 36);
        let m = app.manifest().unwrap();
        let main = m.application.activities.iter().find(|a| a.name.ends_with("MainActivity")).unwrap();
        let Some(Value::Reference(theme)) = main.theme.clone() else { panic!("no theme") };
        let mut th = Theme::new(&set, &cfg);
        th.apply_style(default_theme(36));
        th.apply_style(theme);
        let chain = th.style_chain(theme);
        assert!(chain.len() >= 4, "AppTheme has a deep chain: {chain:x?}");
        assert!(chain.iter().any(|s| s >> 24 == 0x01), "the chain reaches framework styles: {chain:x?}");
        assert_eq!(th.get_ref(attr::WINDOW_BACKGROUND).map(|r| r >> 24), Some(0x7f), "the app's own drawable");
        assert_eq!(th.get_bool(attr::WINDOW_FULLSCREEN), Some(true));
        assert!(!th.get_bool(attr::WINDOW_IS_TRANSLUCENT).unwrap_or(false));
        // the platform's own theme gives it `@color/transparent`: transparent is how SplashscreenContentDrawer reads "not set"
        assert_eq!(th.color(attr::WINDOW_SPLASH_SCREEN_BACKGROUND).unwrap_or(0), 0);
        assert_eq!(th.get_ref(attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON), None); // `@null` in the platform theme
    }
}
