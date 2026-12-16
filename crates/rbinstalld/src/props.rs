//! System properties as installd reads them (`android::base::GetProperty` and friends).
//!
//! installd consults `dalvik.vm.*`, `ro.*` and `persist.device_config.*` properties to decide
//! which dex2oat flags to pass. Where they come from (the property service, a build.prop file) is
//! the daemon's business: this trait is the seam.

use std::collections::BTreeMap;
use std::sync::Mutex;

pub trait Properties: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;

    /// Sets a property, if this source is writable (the in-memory one is; a read-only view ignores it).
    fn set(&self, _key: &str, _value: &str) {}

    /// `GetProperty(key, default)`.
    fn get_or(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or_else(|| default.to_string())
    }

    /// `GetBoolProperty`: `1/y/yes/on/true` and `0/n/no/off/false`, otherwise the default.
    fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.get(key).as_deref() {
            Some("1" | "y" | "yes" | "on" | "true") => true,
            Some("0" | "n" | "no" | "off" | "false") => false,
            _ => default,
        }
    }

    /// `GetUintProperty<u32>`: the default when unset or not a number.
    fn get_u32(&self, key: &str, default: u32) -> u32 {
        self.get(key).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(default)
    }

    /// `server_configurable_flags::GetServerConfigurableFlag(namespace, name, default)`: the
    /// flag's value lives in the property `persist.device_config.<namespace>.<name>` (the
    /// `device_config` service writes it there). UNVERIFIED against libserver_configurable_flags.
    fn get_flag(&self, namespace: &str, name: &str, default: &str) -> String {
        self.get_or(&format!("persist.device_config.{namespace}.{name}"), default)
    }
}

/// An in-memory property set (tests, and the daemon's `--prop` / `--props-file` options).
#[derive(Default)]
pub struct MapProps(Mutex<BTreeMap<String, String>>);

impl MapProps {
    pub fn new() -> MapProps {
        MapProps::default()
    }
    /// `ro.debuggable`-style boolean convenience (the daemon's TEST uuid switch).
    pub fn get_or_default(&self, key: &str) -> bool {
        self.get_bool(key, false)
    }
    pub fn from_pairs(pairs: &[(&str, &str)]) -> MapProps {
        let m = MapProps::new();
        for (k, v) in pairs {
            m.set(k, v);
        }
        m
    }
    /// Parses `key=value` lines (`build.prop` style, `#` comments).
    pub fn load_text(&self, text: &str) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                self.set(k.trim(), v.trim());
            }
        }
    }
}

impl Properties for MapProps {
    fn set(&self, k: &str, v: &str) {
        self.0.lock().unwrap().insert(k.to_string(), v.to_string());
    }
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).filter(|v| !v.is_empty()).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_getters() {
        let p = MapProps::from_pairs(&[
            ("a", "true"), ("b", "0"), ("c", "maybe"), ("n", "12"), ("bad", "x"), ("empty", ""),
            ("persist.device_config.runtime_native_boot.enable_apex_image", "true"),
        ]);
        assert!(p.get_bool("a", false));
        assert!(!p.get_bool("b", true));
        assert!(p.get_bool("c", true));
        assert!(!p.get_bool("nope", false));
        assert_eq!(p.get_u32("n", 7), 12);
        assert_eq!(p.get_u32("bad", 7), 7);
        assert_eq!(p.get_or("empty", "d"), "d", "an empty property reads as unset");
        assert_eq!(p.get_flag("runtime_native_boot", "enable_apex_image", ""), "true");
        assert_eq!(p.get_flag("runtime_native_boot", "other", "z"), "z");
    }

    #[test]
    fn text_loading() {
        let p = MapProps::new();
        p.load_text("# comment\nro.x = 1\n\ndalvik.vm.dex2oat-Xmx=512m\nbroken line\n");
        assert_eq!(p.get("ro.x").as_deref(), Some("1"));
        assert_eq!(p.get("dalvik.vm.dex2oat-Xmx").as_deref(), Some("512m"));
        assert_eq!(p.get("broken line"), None);
    }
}
