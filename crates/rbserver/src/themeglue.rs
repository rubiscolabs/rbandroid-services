//! Android's night mode follows the host's light/dark setting.
//!
//! Rubisco keeps the interface theme in `$XDG_CONFIG_HOME/rubisco/settings.json` (key `"theme"`: `"dark"`, `"light"` or
//! `"system"`; unset means dark, see `rbui/SETTINGS.md` in rubisco-os). The sandbox script mounts that folder read-only at
//! `/rbs/hostcfg` (`RB_HOST_CONFIG_DIR` overrides; a host that does not mount it keeps Android's own default, light).
//! This watcher applies it as `UiModeManager.setNightMode(YES|NO)` (what `cmd uimode night yes` does) once at start and
//! again whenever the file changes, so toggling Settings > Display > Theme turns every running Android app over live.
//!
//! The file is replaced by a rename, so a folder watch would be the textbook way; a poll of the file's mtime/size/inode
//! once a second costs nothing and cannot miss a rename on an overlay or bind mount.

use std::sync::Arc;
use std::time::Duration;

use crate::miscface::MiscSystem;

/// Where the host's config folder is mounted in the sandbox.
pub const DEFAULT_DIR: &str = "/rbs/hostcfg";

/// Whether `settings.json`'s text asks for the dark theme: anything but `"light"` does (`"dark"`, `"system"`, no key).
pub fn night_from_settings(text: &str) -> bool {
    theme_value(text).as_deref() != Some("light")
}

/// The string value of the top-level `"theme"` key of Rubisco's flat settings object, if there is one.
pub fn theme_value(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut from = 0;
    while let Some(at) = text[from..].find("\"theme\"") {
        let mut i = from + at + "\"theme\"".len();
        from = i;
        // a key, not a value: the previous significant byte is `{` or `,`
        let before = text[..from - "\"theme\"".len()].trim_end().as_bytes().last().copied();
        if !matches!(before, Some(b'{') | Some(b',')) {
            continue;
        }
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b':' {
            continue;
        }
        i += 1;
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'"' {
            return None; // not a string: the default stands
        }
        let rest = &text[i + 1..];
        return rest.find('"').map(|end| rest[..end].to_string());
    }
    None
}

/// What the settings file looks like now: `None` when the folder isn't there (nothing to follow), else the dark/light answer.
fn read_night(dir: &std::path::Path) -> Option<bool> {
    if !dir.is_dir() {
        return None;
    }
    // no file (nothing set yet) is the default theme: dark
    let text = std::fs::read_to_string(dir.join("settings.json")).unwrap_or_default();
    Some(night_from_settings(&text))
}

/// Starts the watcher (a thread) over `$RB_HOST_CONFIG_DIR` (default [`DEFAULT_DIR`]).
pub fn spawn(sys: Arc<MiscSystem>) {
    let dir = std::path::PathBuf::from(std::env::var("RB_HOST_CONFIG_DIR").unwrap_or_else(|_| DEFAULT_DIR.into()));
    if !dir.is_dir() {
        eprintln!("rbserver: theme: {} is not mounted: night mode stays as it is", dir.display());
        return;
    }
    let weak = Arc::downgrade(&sys);
    drop(sys);
    let _ = std::thread::Builder::new().name("rbfx-theme".into()).spawn(move || {
        let mut last: Option<bool> = None;
        loop {
            let Some(sys) = weak.upgrade() else { return };
            if let Some(night) = read_night(&dir) {
                if last != Some(night) {
                    eprintln!("rbserver: theme: host is {}: night mode {}", if night { "dark" } else { "light" }, if night { "yes" } else { "no" });
                    sys.set_night_mode_from_host(night, last.is_none());
                    last = Some(night);
                }
            }
            drop(sys);
            std::thread::sleep(Duration::from_millis(700));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_unless_light() {
        assert!(night_from_settings(""));
        assert!(night_from_settings("{}"));
        assert!(night_from_settings("{\"theme\": \"dark\"}"));
        assert!(night_from_settings("{\"theme\":\"system\"}"));
        assert!(!night_from_settings("{\n  \"games.filter\": \"all\",\n  \"theme\": \"light\"\n}"));
        assert!(!night_from_settings("{\"theme\":\"light\",\"x\":1}"));
        // a value, or another key that merely ends in theme, is not the key
        assert!(night_from_settings("{\"other\": \"theme\", \"x.theme\": \"light\"}"));
        assert!(night_from_settings("{\"theme\": 3}"));
        assert!(night_from_settings("not json"));
    }

    #[test]
    fn follows_the_file() {
        let d = std::env::temp_dir().join(format!("rbtheme-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(read_night(&d), Some(true), "no file: the default, dark");
        std::fs::write(d.join("settings.json"), "{\"theme\": \"light\"}").unwrap();
        assert_eq!(read_night(&d), Some(false));
        std::fs::write(d.join("settings.json"), "{\"theme\": \"dark\"}").unwrap();
        assert_eq!(read_night(&d), Some(true));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(read_night(&d), None);
    }
}
