//! Our packages in the shell's app grid: `.desktop` entries (and icons) the way Waydroid's `user_manager` wrote them.
//!
//! The shell reads `~/.local/share/applications/*.desktop`. For an Android app Waydroid wrote
//! `waydroid.<package>.desktop` with `Exec=rbandroid launch <package>`, an `Icon=` PNG path and
//! `Categories=X-WayDroid-App`. [`DesktopEntryWriter`] writes the same file from the APK our package manager
//! installed (label from the manifest and resources, icon extracted from the APK by `rbapk`), so the shell's grid,
//! its window matching (`DesktopEntry.matchesAppId`: the file name is the app id) and its `isAndroidEntry` check
//! need no change. [`DesktopSync`] keeps them current from the package manager's `PACKAGE_*` broadcasts.

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rbapk::{Apk, Config as ArscConfig, Value as ApkValue};
use rbpm::host::Broadcast;
use rbsvc_pm::traits::BroadcastSink;

use crate::config::{ExecStyle, ShellConfig};
use crate::util::desktop_escape;

/// Marks the files this crate wrote, so cleaning up never touches an entry somebody else made.
pub const MARKER_KEY: &str = "X-Rubisco-AndroidApp";

#[derive(Debug, Clone, PartialEq)]
pub struct LauncherInfo {
    pub package: String,
    pub label: String,
    /// `pkg/class` of the first `MAIN`/`LAUNCHER` activity.
    pub component: String,
    /// The icon's path inside the APK: a raster (`png`/`webp`), picked by density.
    pub icon_path: Option<String>,
    /// The icon the manifest names (an adaptive icon when `icon_path` is `None`), for composing.
    pub icon_value: Option<ApkValue>,
    /// What the app opens (`ACTION_VIEW` filters with `DEFAULT`): `MimeType=` of the entry (concrete types and `x-scheme-handler/*`), so
    /// `xdg-open` and the desktop's "open with" offer the Android app (docs/core/desktop-bridges.md section 3).
    pub open_types: Vec<String>,
}

/// Wildcard types a desktop entry cannot say: the concrete ones they stand for.
fn expand_wildcard(m: &str) -> Vec<&'static str> {
    match m {
        "image/*" => vec!["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp", "image/svg+xml"],
        "video/*" => vec!["video/mp4", "video/x-matroska", "video/webm", "video/quicktime"],
        "audio/*" => vec!["audio/mpeg", "audio/ogg", "audio/flac", "audio/x-wav", "audio/mp4"],
        "text/*" => vec!["text/plain", "text/html", "text/markdown", "text/csv"],
        _ => vec![],
    }
}

/// The `MimeType=` list of an app: its exported, enabled activities' `VIEW` + `DEFAULT` filters.
pub fn open_types_of(m: &rbapk::ApkManifest) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for a in m.application.activities.iter().chain(m.application.activity_aliases.iter()) {
        if !a.component.enabled || !a.component.exported {
            continue;
        }
        for f in a.component.intent_filters.iter().filter(|f| f.has_action("android.intent.action.VIEW") && f.has_category("android.intent.category.DEFAULT")) {
            for d in &f.data {
                if let Some(s) = &d.scheme {
                    if !matches!(s.as_str(), "content" | "file" | "android-app" | "package" | "market") && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') {
                        add(format!("x-scheme-handler/{}", s.to_ascii_lowercase()));
                    }
                }
                if let Some(t) = &d.mime_type {
                    let t = t.to_ascii_lowercase();
                    if t == "*/*" || t.is_empty() {
                        continue;
                    }
                    if t.ends_with("/*") {
                        for c in expand_wildcard(&t) {
                            add(c.to_string());
                        }
                    } else if t.contains('/') && !t.contains(char::is_whitespace) && !t.contains(';') {
                        add(t);
                    }
                }
            }
        }
    }
    out.truncate(64);
    out
}

#[derive(Debug)]
pub enum DesktopError {
    Apk(String),
    NoLauncher,
    Io(std::io::Error),
}

impl std::fmt::Display for DesktopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DesktopError::Apk(m) => write!(f, "apk: {m}"),
            DesktopError::NoLauncher => write!(f, "no launcher activity"),
            DesktopError::Io(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for DesktopError {}
impl From<std::io::Error> for DesktopError {
    fn from(e: std::io::Error) -> Self {
        DesktopError::Io(e)
    }
}

fn is_raster(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    l.ends_with(".png") || l.ends_with(".webp") || l.ends_with(".jpg") || l.ends_with(".jpeg")
}

/// The label, launcher component and a raster icon of an APK.
pub fn read_launcher_info(apk_path: &Path, locale: &str) -> Result<LauncherInfo, DesktopError> {
    let apk = Apk::open(apk_path).map_err(|e| DesktopError::Apk(e.to_string()))?;
    let cfg = ArscConfig::phone(480, 36).with_locale(locale);
    let m = apk.manifest_for(&cfg).map_err(|e| DesktopError::Apk(e.to_string()))?;
    // the first enabled MAIN+LAUNCHER activity (aliases count: that is how most launchers are declared)
    let launcher = m
        .application
        .activities
        .iter()
        .chain(m.application.activity_aliases.iter())
        .find(|a| a.component.enabled && a.component.intent_filters.iter().any(|f| f.is_launcher()))
        .ok_or(DesktopError::NoLauncher)?;
    let label = launcher
        .component
        .label
        .as_ref()
        .and_then(|v| apk.string(v, &cfg))
        .filter(|s| !s.trim().is_empty())
        .or_else(|| apk.app_label(&m, &cfg).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| m.package.clone());
    // the icon: the activity's, else the application's (`PackageItemInfo.loadIcon`)
    let icon_value = launcher.component.icon.clone().or_else(|| m.application.icon.clone());
    let icon_path = icon_value.as_ref().and_then(|v| pick_raster_icon(&apk, v, &cfg));
    let open_types = open_types_of(&m);
    Ok(LauncherInfo { package: m.package.clone(), label, component: format!("{}/{}", m.package, launcher.component.name), icon_path, icon_value, open_types })
}

/// The label a window of the activity `class` is called by (`PackageManager`'s `ActivityInfo.loadLabel`): the activity's (or its alias') own
/// `android:label`, else the application's, else `None` (the caller falls back to the package name). `class` may be relative (`.Main`) or whole.
pub fn activity_label(apk_path: &Path, class: &str, locale: &str) -> Option<String> {
    let apk = Apk::open(apk_path).ok()?;
    let cfg = ArscConfig::phone(480, 36).with_locale(locale);
    let m = apk.manifest_for(&cfg).ok()?;
    let whole = |n: &str| if let Some(rest) = n.strip_prefix('.') { format!("{}.{rest}", m.package) } else if n.contains('.') { n.to_string() } else { format!("{}.{n}", m.package) };
    let want = whole(class);
    let own = m
        .application
        .activities
        .iter()
        .chain(m.application.activity_aliases.iter())
        .find(|a| whole(&a.component.name) == want)
        .and_then(|a| a.component.label.as_ref())
        .and_then(|v| apk.string(v, &cfg))
        .filter(|s| !s.trim().is_empty());
    own.or_else(|| apk.app_label(&m, &cfg).filter(|s| !s.trim().is_empty()))
}

/// The launcher icon of an APK as `size x size` straight RGBA bytes (the PNG, or the composed adaptive icon), for a window's icon. `None` for a
/// vector-only icon (no rasteriser here) or a non-square one.
pub fn launcher_icon_rgba(apk_path: &Path, locale: &str) -> Option<(i32, Vec<u8>)> {
    let info = read_launcher_info(apk_path, locale).ok()?;
    let apk = Apk::open(apk_path).ok()?;
    let png = match (&info.icon_path, &info.icon_value) {
        (Some(p), _) => apk.read(p).ok()?,
        (None, Some(v)) => crate::icon::compose_icon_png(&apk, v, &ArscConfig::phone(480, 36).with_locale(locale))?,
        _ => return None,
    };
    let img = crate::icon::raster_decode(&png)?;
    (img.w == img.h && img.w <= 512 && img.rgba.len() == img.w * img.h * 4).then_some((img.w as i32, img.rgba))
}

/// The icon `v` (an icon reference of the manifest) as `size x size` straight RGBA, and whether it was composed from an adaptive icon (a
/// splash screen clips those to a circle; a legacy raster is drawn as it is). `None` for a vector-only icon or a non-square one.
pub fn icon_image(apk: &Apk, v: &ApkValue, cfg: &ArscConfig) -> Option<(i32, Vec<u8>, bool)> {
    // an adaptive icon first (the real one: the same picture the launcher shows); the legacy raster every such app also ships otherwise
    let composed = apk.file_path(v, cfg).filter(|p| p.to_ascii_lowercase().ends_with(".xml")).and_then(|_| crate::icon::compose_icon_png(apk, v, cfg));
    let (png, adaptive) = match composed {
        Some(png) => (png, true),
        None => (apk.read(&pick_raster_icon(apk, v, cfg).filter(|p| matches!(p.rsplit('.').next(), Some("png" | "webp")))?).ok()?, false),
    };
    let img = crate::icon::raster_decode(&png)?;
    (img.w == img.h && img.w <= 512 && img.rgba.len() == img.w * img.h * 4).then_some((img.w as i32, img.rgba, adaptive))
}

/// A PNG/WebP path for an icon reference: the best-fitting one for the phone configuration; for an adaptive or
/// vector icon (an `.xml` resource) the legacy raster that every such app also ships, the densest one.
fn pick_raster_icon(apk: &Apk, v: &ApkValue, cfg: &ArscConfig) -> Option<String> {
    if let Some(p) = apk.file_path(v, cfg).filter(|p| is_raster(p)) {
        return Some(p);
    }
    let ApkValue::Reference(id) = v else { return None };
    let table = apk.resources().ok().flatten()?;
    let mut best: Option<(u16, String)> = None;
    for (c, val) in table.variants(*id) {
        if let ApkValue::String(p) = val {
            if is_raster(&p) {
                // anydpi / nodpi count as the densest
                let d = if c.density == 0 || c.density == 0xFFFE || c.density == 0xFFFF { 1 } else { c.density };
                if best.as_ref().is_none_or(|(bd, _)| d > *bd) {
                    best = Some((d, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Synced {
    /// The entry file now exists (new or rewritten).
    Written,
    /// The app has no launcher activity: no entry (a stale one was removed).
    NoLauncher,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub written: Vec<String>,
    pub no_launcher: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub removed: Vec<String>,
}

pub struct DesktopEntryWriter {
    apps_dir: PathBuf,
    icons_dir: PathBuf,
    host_icons_dir: PathBuf,
    prefix: String,
    exec: ExecStyle,
    locale: String,
}

impl DesktopEntryWriter {
    pub fn new(cfg: &ShellConfig) -> DesktopEntryWriter {
        DesktopEntryWriter {
            apps_dir: cfg.applications_dir.clone(),
            icons_dir: cfg.icons_dir.clone(),
            host_icons_dir: cfg.host_icons_dir.clone().unwrap_or_else(|| cfg.icons_dir.clone()),
            prefix: cfg.app_id_prefix.clone(),
            exec: cfg.exec_style,
            locale: cfg.locale_tag(),
        }
    }

    pub fn entry_path(&self, package: &str) -> PathBuf {
        self.apps_dir.join(format!("{}{}.desktop", self.prefix, package))
    }

    /// `<icons_dir>/<package>.<ext>` (not `with_extension`: a package name is full of dots).
    fn icon_file(&self, package: &str, ext: &str) -> PathBuf {
        self.icons_dir.join(format!("{package}.{ext}"))
    }

    fn exec_line(&self, package: &str) -> String {
        match self.exec {
            ExecStyle::RbandroidCompat => format!("rbandroid launch {package}"),
            ExecStyle::Rbam => format!("rbam start {package}"),
        }
    }

    /// The text of the entry.
    pub fn render(&self, info: &LauncherInfo, icon: Option<&Path>) -> String {
        let mut s = String::new();
        s.push_str("[Desktop Entry]\nType=Application\n");
        s.push_str(&format!("Name={}\n", desktop_escape(&info.label)));
        // an app that opens files or links takes them as arguments (`%U`): `rbandroid launch PKG URI...`; the shell strips the field code
        // when it launches the entry itself
        let fields = if info.open_types.is_empty() { "" } else { " %U" };
        s.push_str(&format!("Exec={}{fields}\n", self.exec_line(&info.package)));
        match icon {
            Some(p) => s.push_str(&format!("Icon={}\n", desktop_escape(&p.to_string_lossy()))),
            None => s.push_str("Icon=application-x-executable\n"),
        }
        s.push_str("Categories=X-WayDroid-App;\n");
        if !info.open_types.is_empty() {
            s.push_str(&format!("MimeType={};\n", info.open_types.join(";")));
        }
        s.push_str("X-Purism-FormFactor=Workstation;Mobile;\n");
        s.push_str(&format!("StartupWMClass={}{}\n", self.prefix, info.package));
        s.push_str(&format!("{MARKER_KEY}=true\nX-Rubisco-AndroidPackage={}\n", info.package));
        s
    }

    /// Writes (or replaces) the entry and icon of `package` from its APK. An app without a launcher activity gets no
    /// entry (and loses a stale one), as Waydroid's `updateDesktopFile` does.
    pub fn sync_apk(&self, package: &str, apk: &Path) -> Result<Synced, DesktopError> {
        let info = match read_launcher_info(apk, &self.locale) {
            Ok(i) => i,
            Err(DesktopError::NoLauncher) => {
                self.remove(package);
                return Ok(Synced::NoLauncher);
            }
            Err(e) => return Err(e),
        };
        // an adaptive icon first (as a launcher shows it: masked to the shell's rounded square), composed from its layers (rasters, colours, vectors
        // and gradients); the legacy raster such an app also ships only when that cannot be done
        let composed = info.icon_value.as_ref().and_then(|v| self.compose_icon(package, apk, v));
        let icon = match (composed, &info.icon_path) {
            (Some(f), _) => Some(f),
            // the entry names the file as the shell sees it
            (None, Some(p)) => self.extract_icon(package, apk, p).ok(),
            (None, None) => None,
        };
        let icon = match icon {
            Some(f) => f.file_name().map(|n| self.host_icons_dir.join(n)),
            None => {
                self.remove_icons(package);
                None
            }
        };
        std::fs::create_dir_all(&self.apps_dir)?;
        write_atomic(&self.entry_path(package), self.render(&info, icon.as_deref()).as_bytes())?;
        Ok(Synced::Written)
    }

    fn extract_icon(&self, package: &str, apk: &Path, inside: &str) -> Result<PathBuf, DesktopError> {
        let a = Apk::open(apk).map_err(|e| DesktopError::Apk(e.to_string()))?;
        let data = a.read(inside).map_err(|e| DesktopError::Apk(e.to_string()))?;
        std::fs::create_dir_all(&self.icons_dir)?;
        let mut ext = Path::new(inside).extension().and_then(|e| e.to_str()).unwrap_or("png").to_ascii_lowercase();
        // a raster that is an opaque square to its corners (Discord's) gets the rounded-square shape the composed icons have
        let data = match crate::icon::round_opaque_square(&data) {
            Some(png) => {
                ext = "png".into();
                png
            }
            None => data,
        };
        self.remove_icons(package);
        let path = self.icon_file(package, &ext);
        write_atomic(&path, &data)?;
        Ok(path)
    }

    fn compose_icon(&self, package: &str, apk_path: &Path, v: &ApkValue) -> Option<PathBuf> {
        let apk = Apk::open(apk_path).ok()?;
        let cfg = ArscConfig::phone(480, 36).with_locale(&self.locale);
        let png = crate::icon::compose_icon_png(&apk, v, &cfg)?;
        std::fs::create_dir_all(&self.icons_dir).ok()?;
        self.remove_icons(package);
        let path = self.icon_file(package, "png");
        write_atomic(&path, &png).ok()?;
        Some(path)
    }

    fn remove_icons(&self, package: &str) {
        for ext in ["png", "webp", "jpg", "jpeg"] {
            let _ = std::fs::remove_file(self.icon_file(package, ext));
        }
    }

    /// Removes the entry and icon. Whether an entry of ours existed.
    pub fn remove(&self, package: &str) -> bool {
        self.remove_icons(package);
        let p = self.entry_path(package);
        if is_ours(&p) {
            std::fs::remove_file(&p).is_ok()
        } else {
            false
        }
    }

    /// The packages that have an entry of ours.
    pub fn existing(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Ok(rd) = std::fs::read_dir(&self.apps_dir) else { return out };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(pkg) = name.strip_prefix(self.prefix.as_str()).and_then(|n| n.strip_suffix(".desktop")) {
                if is_ours(&e.path()) {
                    out.insert(pkg.to_string());
                }
            }
        }
        out
    }

    /// Makes the entries match `installed` (package, apk): writes each, removes our entries of packages not listed.
    pub fn sync_all(&self, installed: &[(String, PathBuf)]) -> SyncReport {
        let mut r = SyncReport::default();
        let mut keep = HashSet::new();
        for (pkg, apk) in installed {
            keep.insert(pkg.clone());
            match self.sync_apk(pkg, apk) {
                Ok(Synced::Written) => r.written.push(pkg.clone()),
                Ok(Synced::NoLauncher) => r.no_launcher.push(pkg.clone()),
                Err(e) => r.failed.push((pkg.clone(), e.to_string())),
            }
        }
        for pkg in self.existing() {
            if !keep.contains(&pkg) && self.remove(&pkg) {
                r.removed.push(pkg);
            }
        }
        r
    }
}

fn is_ours(p: &Path) -> bool {
    std::fs::read_to_string(p).map(|t| t.lines().any(|l| l.trim() == format!("{MARKER_KEY}=true"))).unwrap_or(false)
}

/// Writes `data` to a temporary file next to `path` and renames it over: readers never see half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".{}.tmp{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("x"), std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, path)
}

// =============================================================================================
// Keeping the grid current: a BroadcastSink decorator
// =============================================================================================

/// Wraps the package manager's `BroadcastSink` (`rbserver` `PmBroadcasts`): every `PACKAGE_ADDED` /
/// `PACKAGE_REPLACED` / `PACKAGE_CHANGED` writes the app's entry, `PACKAGE_REMOVED` (not a replacement) removes it.
/// `apk_of` tells where the package manager keeps a package's base APK.
pub struct DesktopSync {
    inner: Arc<dyn BroadcastSink>,
    writer: Arc<DesktopEntryWriter>,
    apk_of: Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>,
}

impl DesktopSync {
    pub fn new(inner: Arc<dyn BroadcastSink>, writer: Arc<DesktopEntryWriter>, apk_of: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> DesktopSync {
        DesktopSync { inner, writer, apk_of: Box::new(apk_of) }
    }

    fn update(&self, package: &str) {
        match (self.apk_of)(package) {
            Some(apk) => {
                if let Err(e) = self.writer.sync_apk(package, &apk) {
                    eprintln!("rbshell: desktop entry of {package}: {e}");
                }
            }
            None => {
                self.writer.remove(package);
            }
        }
    }
}

impl BroadcastSink for DesktopSync {
    fn broadcast(&self, b: &Broadcast) {
        // the inner sink first: the package manager's own consumers must not wait for file writes
        self.inner.broadcast(b);
        let Some(pkg) = b.data_package.as_deref() else { return };
        let replacing = matches!(b.extras.get("android.intent.extra.REPLACING"), Some(rbpm::host::Extra::Bool(true)));
        match b.action.as_str() {
            "android.intent.action.PACKAGE_ADDED" | "android.intent.action.PACKAGE_REPLACED" | "android.intent.action.PACKAGE_CHANGED" => self.update(pkg),
            "android.intent.action.PACKAGE_REMOVED" if !replacing => {
                self.writer.remove(pkg);
            }
            _ => {}
        }
    }
    fn kill_app(&self, package: &str, uid: i32, user_id: i32, reason: &str) {
        self.inner.kill_app(package, uid, user_id, reason)
    }
    fn send_device_customization_ready(&self) {
        self.inner.send_device_customization_ready()
    }
    fn launch_intent_sender(&self, package: &str, calling_package: &str, user_id: i32) -> Option<rbbinder::SpIBinder> {
        self.inner.launch_intent_sender(package, calling_package, user_id)
    }
}

#[cfg(test)]
mod open_types_tests {
    use super::*;

    #[test]
    fn wildcards_are_spelled_out_and_the_entry_takes_arguments() {
        assert_eq!(expand_wildcard("image/*").first().copied(), Some("image/png"));
        assert!(expand_wildcard("application/*").is_empty());
        let w = DesktopEntryWriter::new(&ShellConfig::default());
        let mut info = LauncherInfo { package: "org.fossify.gallery".into(), label: "Gallery".into(), component: "org.fossify.gallery/.Main".into(), icon_path: None, icon_value: None, open_types: vec![] };
        let plain = w.render(&info, None);
        assert!(plain.contains("Exec=rbandroid launch org.fossify.gallery\n") && !plain.contains("MimeType="), "{plain}");
        info.open_types = vec!["image/png".into(), "x-scheme-handler/geo".into()];
        let t = w.render(&info, None);
        assert!(t.contains("Exec=rbandroid launch org.fossify.gallery %U\n"), "{t}");
        assert!(t.contains("MimeType=image/png;x-scheme-handler/geo;\n"), "{t}");
        // the shell's own launch strips the field code and runs the plain command (rbmobile `launchAndroidApp`)
        let stripped = t.lines().find(|l| l.starts_with("Exec=")).unwrap().replace(" %U", "");
        assert_eq!(stripped, "Exec=rbandroid launch org.fossify.gallery");
    }
}
