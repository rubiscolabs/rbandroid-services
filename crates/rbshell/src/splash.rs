//! What an activity's starting window (splash screen) looks like: the theme attributes `SplashscreenContentDrawer` reads, resolved from
//! the APK's own resources and the platform's (`rbapk::theme`), plus the app icon the real SplashScreen puts in the middle.
//!
//! The rules (Android 12+ `SplashscreenContentDrawer` / `SplashScreenViewSupplier`; apps older than 12 get the same system splash):
//! * no starting window at all when the activity's theme is translucent, floating, `windowNoDisplay` or `windowDisablePreview`;
//! * background = `windowSplashScreenBackground` when the theme sets one (transparent is "not set"), else the dominant colour of the
//!   theme's `windowBackground` drawable (a colour, a `<shape>` / `<layer-list>` / `<bitmap>`...), else the system default: white, black at night;
//! * icon = `windowSplashScreenAnimatedIcon` when it is a drawable we can draw, else the application's launcher icon (the activity's own
//!   `android:icon` first); `windowSplashScreenIconBackgroundColor` puts it on a disc of that colour; `windowSplashScreenBrandingImage` is
//!   drawn near the bottom edge; `windowSplashScreenBehavior=icon_preferred` keeps the icon for launches that are not the launcher's.
//!
//! Vector drawables have no rasteriser here (like [`crate::icon`]): such an icon / branding image is left out, and a `windowBackground`
//! made of them falls back to the default colour. Drawing is [`rbwayland`]'s job (`splash.rs` there); this module only decides *what*.

use std::path::Path;
use std::sync::OnceLock;

use rbapk::arsc::ResourceSet;
use rbapk::axml::Element;
use rbapk::theme::{self, attr, Theme};
use rbapk::{Apk, Config, Value};

use crate::desktop::icon_image;
use crate::icon::{raster_decode, Image};

/// The platform's resource table: the image's `framework-res.apk` (`$RB_FRAMEWORK_RES`, else `/system/framework/framework-res.apk`).
pub const FRAMEWORK_RES: &str = "/system/framework/framework-res.apk";

static FRAMEWORK: OnceLock<Option<Apk>> = OnceLock::new();

/// The parsed framework (once per process), `None` when the file is not there: themes then resolve against the app's own table only.
pub fn framework() -> Option<&'static Apk> {
    FRAMEWORK
        .get_or_init(|| {
            let p = std::env::var("RB_FRAMEWORK_RES").unwrap_or_else(|_| FRAMEWORK_RES.to_string());
            let apk = Apk::open(p).ok()?;
            apk.resources().ok().flatten()?;
            Some(apk)
        })
        .as_ref()
}

/// Where the background colour came from (for logs and tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundSource {
    /// `windowSplashScreenBackground`
    SplashAttr,
    /// `windowBackground` is (or ends in) a plain colour
    WindowColor,
    /// `windowBackground` is a drawable: its dominant colour
    WindowDrawable,
    /// nothing usable: white, black at night
    Default,
}

/// A picture for the splash: `w` x `h` straight RGBA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplashImage {
    pub w: i32,
    pub h: i32,
    pub rgba: Vec<u8>,
    /// composed from an adaptive icon: the splash clips it to a circle (a legacy raster is drawn as it is)
    pub adaptive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplashSpec {
    /// opaque `0xFFRRGGBB`
    pub background: u32,
    pub source: BackgroundSource,
    pub icon: Option<SplashImage>,
    /// `windowSplashScreenIconBackgroundColor`
    pub icon_background: Option<u32>,
    pub branding: Option<SplashImage>,
    /// `windowSplashScreenBehavior=icon_preferred`
    pub icon_preferred: bool,
    /// resolved for the night configuration
    pub night: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Translucent,
    Floating,
    NoDisplay,
    DisablePreview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Splash(SplashSpec),
    /// the theme asks for no starting window
    Skip(Skip),
}

/// The splash of activity `class` of the APK at `apk_path` (the platform's table from [`framework`]). `None` when the APK cannot be read.
pub fn resolve(apk_path: &Path, class: &str, night: bool, locale: &str) -> Option<Resolution> {
    let apk = Apk::open(apk_path).ok()?;
    resolve_in(&apk, framework(), class, night, locale)
}

/// [`resolve`] over an opened APK and an explicit framework.
pub fn resolve_in(apk: &Apk, fw: Option<&Apk>, class: &str, night: bool, locale: &str) -> Option<Resolution> {
    let cfg = Config::phone(480, 36).with_locale(locale).with_night(night);
    let m = apk.manifest_for(&cfg).ok()?;
    let whole = |n: &str| if let Some(rest) = n.strip_prefix('.') { format!("{}.{rest}", m.package) } else if n.contains('.') { n.to_string() } else { format!("{}.{n}", m.package) };
    let want = whole(class);
    let act = m.application.activities.iter().chain(m.application.activity_aliases.iter()).find(|a| whole(&a.component.name) == want);
    // an alias names its own theme or, like everything else about it, its target's
    let target = act.and_then(|a| a.target_activity.as_deref()).and_then(|t| m.application.activities.iter().find(|x| x.component.name == t));
    let theme_value = act.and_then(|a| a.theme.clone()).or_else(|| target.and_then(|t| t.theme.clone())).or_else(|| m.application.theme.clone());
    let icon_value = act.and_then(|a| a.component.icon.clone()).or_else(|| target.and_then(|t| t.component.icon.clone())).or_else(|| m.application.icon.clone());

    let app_t = apk.resources().ok().flatten();
    let fw_t = fw.and_then(|f| f.resources().ok().flatten());
    let tables: Vec<&rbapk::ResourceTable> = app_t.into_iter().chain(fw_t).collect();
    let set = ResourceSet::new(tables);
    let mut th = Theme::new(&set, &cfg);
    th.apply_style(theme::default_theme(m.target_sdk()));
    if let Some(Value::Reference(id)) = theme_value {
        th.apply_style(id);
    }

    let flag = |a: u32| th.get_bool(a).unwrap_or(false);
    if flag(attr::WINDOW_IS_TRANSLUCENT) {
        return Some(Resolution::Skip(Skip::Translucent));
    }
    if flag(attr::WINDOW_IS_FLOATING) {
        return Some(Resolution::Skip(Skip::Floating));
    }
    if flag(attr::WINDOW_NO_DISPLAY) {
        return Some(Resolution::Skip(Skip::NoDisplay));
    }
    if flag(attr::WINDOW_DISABLE_PREVIEW) {
        return Some(Resolution::Skip(Skip::DisablePreview));
    }

    let fin = Finder { apk, set: &set, cfg: &cfg };
    // background: windowSplashScreenBackground (transparent = not set), else the window background, else the default
    let opaque = |c: u32| 0xff00_0000 | (c & 0x00ff_ffff);
    let (background, source) = match th.color(attr::WINDOW_SPLASH_SCREEN_BACKGROUND).filter(|c| *c != 0) {
        Some(c) => (opaque(c), BackgroundSource::SplashAttr),
        None => match th.get(attr::WINDOW_BACKGROUND).and_then(|v| fin.drawable_color(&v, 0)) {
            Some((c, plain)) => (opaque(c), if plain { BackgroundSource::WindowColor } else { BackgroundSource::WindowDrawable }),
            None => (if night { 0xff00_0000 } else { 0xffff_ffff }, BackgroundSource::Default),
        },
    };
    // icon: the theme's own drawable when we can draw it, else the launcher icon
    let image_of = |id: u32| icon_image(apk, &Value::Reference(id), &cfg).map(|(s, rgba, adaptive)| SplashImage { w: s, h: s, rgba, adaptive });
    let icon = th
        .get_ref(attr::WINDOW_SPLASH_SCREEN_ANIMATED_ICON)
        .and_then(image_of)
        .or_else(|| icon_value.as_ref().and_then(|v| icon_image(apk, v, &cfg)).map(|(s, rgba, adaptive)| SplashImage { w: s, h: s, rgba, adaptive }));
    let icon_background = th.color(attr::WINDOW_SPLASH_SCREEN_ICON_BACKGROUND_COLOR).filter(|c| *c >> 24 != 0).map(opaque);
    let branding = th.get_ref(attr::WINDOW_SPLASH_SCREEN_BRANDING_IMAGE).and_then(|id| fin.png(id)).map(|i| SplashImage { w: i.w as i32, h: i.h as i32, rgba: i.rgba, adaptive: false });
    Some(Resolution::Splash(SplashSpec {
        background,
        source,
        icon,
        icon_background,
        branding,
        icon_preferred: th.get_int(attr::WINDOW_SPLASH_SCREEN_BEHAVIOR) == Some(1),
        night,
    }))
}

struct Finder<'a> {
    apk: &'a Apk,
    set: &'a ResourceSet<'a>,
    cfg: &'a Config,
}

const MAX_DEPTH: usize = 8;

impl Finder<'_> {
    /// A PNG resource of the app (`@drawable/x` pointing at a `.png`).
    fn png(&self, id: u32) -> Option<Image> {
        let p = self.set.file_path(id, self.cfg).filter(|p| matches!(p.rsplit('.').next(), Some("png" | "webp")))?;
        raster_decode(&self.apk.read(&p).ok()?)
    }

    /// The colour a drawable value stands for (`SplashscreenContentDrawer.estimateWindowBGColor`) and whether it is a plain colour.
    fn drawable_color(&self, v: &Value, depth: usize) -> Option<(u32, bool)> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.set.resolve_value(v, self.cfg, 0)? {
            c @ Value::Color(..) => theme::argb(&c).filter(|c| c >> 24 >= 0x80).map(|c| (c, true)),
            Value::String(path) => self.file_color(&path, depth),
            _ => None,
        }
    }

    fn file_color(&self, path: &str, depth: usize) -> Option<(u32, bool)> {
        let l = path.to_ascii_lowercase();
        if l.ends_with(".png") || l.ends_with(".webp") {
            return dominant(&raster_decode(&self.apk.read(path).ok()?)?).map(|c| (c, false));
        }
        if l.ends_with(".xml") {
            let doc = self.apk.xml(path).ok()?;
            return self.element_color(&doc.root, depth + 1);
        }
        None
    }

    /// A drawable XML element as one colour.
    fn element_color(&self, e: &Element, depth: usize) -> Option<(u32, bool)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let attr_color = |e: &Element, n: &str| e.android(n).and_then(|a| self.drawable_color(&a.value, depth + 1));
        match e.name.as_str() {
            "color" => attr_color(e, "color"),
            "shape" => e
                .first_child("solid")
                .and_then(|s| attr_color(s, "color"))
                .or_else(|| e.first_child("gradient").and_then(|g| attr_color(g, "startColor").or_else(|| attr_color(g, "centerColor")))),
            // the topmost layer that is something, else the ones below it
            "layer-list" | "transition" => e.children_named("item").collect::<Vec<_>>().into_iter().rev().find_map(|i| self.item_color(i, depth)),
            // the state the window background is in is the empty one: the first item that asks for no state, else the first
            "selector" | "level-list" | "animated-selector" => {
                let items: Vec<&Element> = e.children_named("item").collect();
                let plain = items.iter().find(|i| !i.attributes.iter().any(|a| a.name.starts_with("state_"))).or(items.first());
                plain.and_then(|i| self.item_color(i, depth))
            }
            "bitmap" | "nine-patch" => attr_color(e, "src"),
            "inset" | "scale" | "clip" | "rotate" | "animated-image" => attr_color(e, "drawable"),
            "ripple" => e.children_named("item").find_map(|i| self.item_color(i, depth)),
            _ => None,
        }
    }

    fn item_color(&self, item: &Element, depth: usize) -> Option<(u32, bool)> {
        item.android("drawable")
            .and_then(|a| self.drawable_color(&a.value, depth + 1))
            .or_else(|| item.elements().next().and_then(|c| self.element_color(c, depth + 1)))
    }
}

/// The dominant opaque colour of a picture (`DrawableColorTester`): the fullest 4-bit-per-channel bucket, averaged. `None` when nothing is opaque.
pub fn dominant(img: &Image) -> Option<u32> {
    let mut buckets: std::collections::HashMap<u16, (u32, [u64; 3])> = std::collections::HashMap::new();
    for p in img.rgba.chunks_exact(4).filter(|p| p[3] >= 0x80) {
        let k = ((p[0] as u16 >> 4) << 8) | ((p[1] as u16 >> 4) << 4) | (p[2] as u16 >> 4);
        let e = buckets.entry(k).or_insert((0, [0; 3]));
        e.0 += 1;
        for i in 0..3 {
            e.1[i] += p[i] as u64;
        }
    }
    let (n, sum) = buckets.into_values().max_by_key(|(n, s)| (*n, s[0] + s[1] + s[2]))?;
    let avg = |i: usize| (sum[i] / n as u64) as u32;
    Some(0xff00_0000 | (avg(0) << 16) | (avg(1) << 8) | avg(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ws(p: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p)
    }

    fn open(p: &str) -> Option<Apk> {
        Apk::open(ws(p)).ok()
    }

    fn fw() -> Option<Apk> {
        open("android/rootfs/system/framework/framework-res.apk")
    }

    fn splash(apk: &Apk, fw: &Apk, class: &str, night: bool) -> SplashSpec {
        match resolve_in(apk, Some(fw), class, night, "en-US").expect("resolved") {
            Resolution::Splash(s) => s,
            other => panic!("{class}: {other:?}"),
        }
    }

    #[test]
    fn dominant_colour_is_the_fullest_bucket() {
        let mut rgba = vec![];
        for i in 0..100 {
            rgba.extend_from_slice(&if i < 70 { [200, 100, 50, 255] } else { [0, 0, 255, 255] });
        }
        rgba.extend_from_slice(&[1, 2, 3, 0]); // transparent: ignored
        let img = Image { w: 101, h: 1, rgba };
        assert_eq!(dominant(&img), Some(0xffc86432));
        assert_eq!(dominant(&Image { w: 1, h: 1, rgba: vec![9, 9, 9, 0] }), None);
    }

    /// Luanti: `AppTheme` sets only `windowBackground` = a tiled bitmap, the platform says transparent for the splash attribute:
    /// the background is the bitmap's dominant colour (brown), the icon is the launcher icon, night changes nothing (no night variants).
    #[test]
    fn luanti_background_is_its_tiled_bitmaps_dominant_colour() {
        let (Some(app), Some(fw)) = (open("android/apks/net.minetest.minetest_5180001.apk"), fw()) else { return };
        let s = splash(&app, &fw, "net.minetest.minetest.MainActivity", false);
        assert_eq!(s.source, BackgroundSource::WindowDrawable);
        // `res/3D.png`: a 32x32 1-bit palette PNG (no 8-bit decoder reads it): two blues, the lighter one fills most of it
        assert_eq!(s.background, 0xff8cbafa);
        assert!(s.icon.is_some(), "the launcher icon is the splash icon");
        assert_eq!(s.icon_background, None);
        assert!(!s.icon_preferred);
    }

    /// Fossify Notes: `SplashActivity.Green` is its launcher activity and carries a splash theme of its own.
    #[test]
    fn a_real_apps_launcher_activity_has_a_theme_and_an_icon() {
        let Some(fw) = fw() else { return };
        for (apk, class) in [
            ("android/apks/org.fossify.notes_13.apk", "org.fossify.notes.activities.SplashActivity"),
            ("android/apks/org.fossify.calendar_25.apk", "org.fossify.calendar.activities.SplashActivity"),
            ("android/apks/org.schabi.newpipe_1015_cb84069.apk", "org.schabi.newpipe.MainActivity"),
            ("android/apks/org.videolan.vlc_13070208.apk", "org.videolan.vlc.StartActivity"),
            ("android/apks/F-Droid.apk", "org.fdroid.ui.main.MainActivity"),
        ] {
            let Some(a) = open(apk) else { continue };
            let m = a.manifest().unwrap();
            // the class may differ between versions: take the launcher activity of the manifest when ours is not found
            let class = if m.application.activities.iter().any(|x| x.name == class) {
                class.to_string()
            } else {
                m.application.activities.iter().chain(m.application.activity_aliases.iter()).find(|x| x.intent_filters.iter().any(|f| f.is_launcher())).unwrap().name.clone()
            };
            match resolve_in(&a, Some(&fw), &class, false, "en") {
                Some(Resolution::Splash(s)) => {
                    assert_eq!(s.background >> 24, 0xff, "{apk}: opaque");
                    eprintln!("{apk} {class}: bg {:#x} ({:?}) icon {:?} bgicon {:?}", s.background, s.source, s.icon.as_ref().map(|i| (i.w, i.adaptive)), s.icon_background);
                }
                other => eprintln!("{apk} {class}: {other:?}"),
            }
        }
    }

    /// A platform app (Settings): its theme comes from the framework table alone; light and night differ.
    #[test]
    fn a_platform_apps_background_follows_night_mode() {
        let Some(fw) = fw() else { return };
        let Some(settings) = ["android/rootfs/system_ext/priv-app/Settings/Settings.apk", "android/rootfs/system/priv-app/Settings/Settings.apk", "android/rootfs/product/priv-app/Settings/Settings.apk"].iter().find_map(|p| open(p)) else { return };
        let m = settings.manifest().unwrap();
        let class = m.application.activities.iter().chain(m.application.activity_aliases.iter()).find(|x| x.intent_filters.iter().any(|f| f.is_launcher())).unwrap().name.clone();
        let (day, night) = (splash(&settings, &fw, &class, false), splash(&settings, &fw, &class, true));
        let lum = |c: u32| ((c >> 16) & 255) + ((c >> 8) & 255) + (c & 255);
        assert!(lum(day.background) > lum(night.background) + 300, "day {:#x} night {:#x}", day.background, night.background);
        assert!(day.icon.is_some());
    }
}
