//! App labels: what the shell calls an Android app (notification headers, prompts, window titles).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// Where labels come from. The composition implements it over the package manager; [`StaticLabels`] and
/// [`ApkLabels`] are the simple ones.
pub trait AppLabels: Send + Sync {
    /// The user-visible name of `package` (`None`: unknown, callers fall back to the package name).
    fn label(&self, package: &str) -> Option<String>;

    /// The path (readable by the shell) of a PNG of the installed `package`'s launcher icon, if there is one.
    fn icon(&self, _package: &str) -> Option<String> {
        None
    }

    /// The name and icon of an APK that is not installed yet (an install dialog): `(label, icon PNG path readable by the shell)`.
    /// The icon file is the caller's to delete when the dialog is gone.
    fn preview_apk(&self, _apk: &std::path::Path, _key: &str) -> Option<(String, Option<(String, PathBuf)>)> {
        None
    }
}

/// A fixed table (tests, tools).
#[derive(Default)]
pub struct StaticLabels(pub Mutex<HashMap<String, String>>);

impl StaticLabels {
    pub fn set(&self, package: &str, label: &str) {
        self.0.lock().unwrap().insert(package.into(), label.into());
    }
}

impl AppLabels for StaticLabels {
    fn label(&self, package: &str) -> Option<String> {
        self.0.lock().unwrap().get(package).cloned()
    }
}

/// Reads the label from the APK that `apk_of` names (cached).
pub struct ApkLabels {
    apk_of: Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>,
    locale: String,
    cache: Mutex<HashMap<String, Option<String>>>,
}

impl ApkLabels {
    pub fn new(locale: &str, apk_of: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> ApkLabels {
        ApkLabels { apk_of: Box::new(apk_of), locale: locale.into(), cache: Mutex::new(HashMap::new()) }
    }
    /// Forget a package (it was updated or removed).
    pub fn forget(&self, package: &str) {
        self.cache.lock().unwrap().remove(package);
    }
}

impl AppLabels for ApkLabels {
    fn label(&self, package: &str) -> Option<String> {
        if let Some(c) = self.cache.lock().unwrap().get(package) {
            return c.clone();
        }
        let l = (self.apk_of)(package).and_then(|p| crate::desktop::read_launcher_info(&p, &self.locale).ok()).map(|i| i.label);
        self.cache.lock().unwrap().insert(package.into(), l.clone());
        l
    }
}

/// Reads the label from the desktop entry this crate wrote for the package (`Name=`): whatever the app grid shows is
/// what notifications, prompts and window titles call the app. The default of [`crate::ShellBridge::connect`].
pub struct EntryLabels {
    apps_dir: PathBuf,
    prefix: String,
    icons_dir: PathBuf,
    host_icons_dir: PathBuf,
    locale: String,
}

impl EntryLabels {
    pub fn new(cfg: &crate::config::ShellConfig) -> EntryLabels {
        EntryLabels {
            apps_dir: cfg.applications_dir.clone(),
            prefix: cfg.app_id_prefix.clone(),
            icons_dir: cfg.icons_dir.clone(),
            host_icons_dir: cfg.host_icons_dir.clone().unwrap_or_else(|| cfg.icons_dir.clone()),
            locale: cfg.locale_tag(),
        }
    }
}

impl AppLabels for EntryLabels {
    fn label(&self, package: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.apps_dir.join(format!("{}{}.desktop", self.prefix, package))).ok()?;
        text.lines().find_map(|l| l.strip_prefix("Name=")).map(|v| unescape_desktop(v.trim())).filter(|s| !s.is_empty())
    }

    fn icon(&self, package: &str) -> Option<String> {
        EntryLabels::icon(self, package)
    }

    /// Label and launcher icon read from the (staged) APK; the icon is written as `<icons>/pending/<key>.png`.
    fn preview_apk(&self, apk: &std::path::Path, key: &str) -> Option<(String, Option<(String, PathBuf)>)> {
        let label = crate::desktop::read_launcher_info(apk, &self.locale).ok()?.label;
        let icon = crate::desktop::launcher_icon_rgba(apk, &self.locale).and_then(|(size, rgba)| {
            let png = crate::util::png_rgba(size as u32, size as u32, &rgba)?;
            let name = format!("{}.png", key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect::<String>());
            let inside = self.icons_dir.join("pending");
            std::fs::create_dir_all(&inside).ok()?;
            let file = inside.join(&name);
            crate::desktop::write_atomic(&file, &png).ok()?;
            Some((self.host_icons_dir.join("pending").join(&name).to_string_lossy().into_owned(), file))
        });
        Some((label, icon))
    }
}

fn unescape_desktop(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('s') => out.push(' '),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

impl EntryLabels {
    /// The `Icon=` of the package's desktop entry (a PNG path this crate wrote), if the entry has a real one.
    pub fn icon(&self, package: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.apps_dir.join(format!("{}{}.desktop", self.prefix, package))).ok()?;
        text.lines().find_map(|l| l.strip_prefix("Icon=")).map(|v| unescape_desktop(v.trim())).filter(|s| !s.is_empty() && s.starts_with('/'))
    }
}
