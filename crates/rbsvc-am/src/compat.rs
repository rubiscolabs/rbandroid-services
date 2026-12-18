//! `PlatformCompat`'s per-app change list: `CompatConfig.getDisabledChanges(app)`, what `bindApplication` and the zygote start carry as
//! `disabledCompatChanges` and what the app's own `Compatibility.isChangeEnabled(id)` answers from (a change is enabled in the app
//! unless its id is in the list). It decides, among others, whether a window is **edge-to-edge enforced** (`ENFORCE_EDGE_TO_EDGE`
//! 309578419, enabled since target SDK 35: `PhoneWindow.isEdgeToEdgeEnforced`), whether it may opt out
//! (`DISABLE_OPT_OUT_EDGE_TO_EDGE` 377864165, since 36) and whether the system overrides its `layoutInDisplayCutoutMode`
//! (`OVERRIDE_LAYOUT_IN_DISPLAY_CUTOUT_MODE` 332679525, off). With an empty list every change is enabled for every app, including a
//! target SDK 28 app that is then drawn behind the bars.
//!
//! Source: the `compat-change` elements of every `etc/compatconfig/*.xml` of the image (`/system`, `/system_ext`, `/product`,
//! `/vendor`, each APEX), as `CompatConfig.initConfigFromLib` reads them. Rules (`CompatChange.isEnabled`, no overrides): `disabled="true"`
//! -> disabled; `enableSinceTargetSdk=N` (or `enableAfterTargetSdk=N-1`) -> enabled iff `min(app target, platform target 36) >= N`;
//! otherwise enabled.

use std::path::Path;
use std::sync::OnceLock;

/// The platform's own target SDK (`AndroidBuildClassifier.platformTargetSdk()`, Android 16).
pub const PLATFORM_TARGET_SDK: i32 = 36;

#[derive(Clone, Debug, PartialEq)]
pub struct CompatChange {
    pub id: i64,
    pub disabled: bool,
    /// `enableSinceTargetSdk` (`enableAfterTargetSdk` + 1), -1 = none.
    pub since: i32,
}

#[derive(Clone, Debug, Default)]
pub struct CompatTable {
    changes: Vec<CompatChange>,
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')?;
    Some(&tag[i..i + j])
}

impl CompatTable {
    /// Adds the `<compat-change>` elements of one file.
    pub fn add_xml(&mut self, xml: &str) {
        let mut rest = xml;
        while let Some(i) = rest.find("<compat-change") {
            let tail = &rest[i..];
            let end = tail.find('>').unwrap_or(tail.len());
            let tag = &tail[..end];
            if let Some(id) = attr(tag, "id").and_then(|v| v.parse::<i64>().ok()) {
                let after = attr(tag, "enableAfterTargetSdk").and_then(|v| v.parse::<i32>().ok()).filter(|v| *v > 0);
                let since = attr(tag, "enableSinceTargetSdk").and_then(|v| v.parse::<i32>().ok()).filter(|v| *v > 0);
                let c = CompatChange { id, disabled: attr(tag, "disabled") == Some("true"), since: after.map(|a| a + 1).or(since).unwrap_or(-1) };
                match self.changes.iter_mut().find(|x| x.id == id) {
                    Some(x) => *x = c,
                    None => self.changes.push(c),
                }
            }
            rest = &tail[end..];
        }
    }

    /// Every `etc/compatconfig/*.xml` under the image root.
    pub fn load(root: &Path) -> CompatTable {
        let mut t = CompatTable::default();
        let mut dirs: Vec<std::path::PathBuf> = ["system", "system_ext", "product", "vendor", "odm"].iter().map(|p| root.join(p).join("etc/compatconfig")).collect();
        if let Ok(rd) = std::fs::read_dir(root.join("apex")) {
            let mut apexes: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            apexes.sort();
            dirs.extend(apexes.into_iter().map(|a| a.join("etc/compatconfig")));
        }
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
            files.sort();
            for f in files {
                if let Ok(x) = std::fs::read_to_string(&f) {
                    t.add_xml(&x);
                }
            }
        }
        t
    }

    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// `CompatChange.isEnabled(app)` without overrides.
    pub fn is_enabled(&self, id: i64, target_sdk: i32) -> Option<bool> {
        self.changes.iter().find(|c| c.id == id).map(|c| Self::enabled(c, target_sdk))
    }

    fn enabled(c: &CompatChange, target_sdk: i32) -> bool {
        if c.disabled {
            return false;
        }
        if c.since != -1 {
            return target_sdk.min(PLATFORM_TARGET_SDK) >= c.since;
        }
        true
    }

    /// `CompatConfig.getDisabledChanges(app)`: sorted ids.
    pub fn disabled_changes(&self, target_sdk: i32) -> Vec<i64> {
        let mut v: Vec<i64> = self.changes.iter().filter(|c| !Self::enabled(c, target_sdk)).map(|c| c.id).collect();
        v.sort_unstable();
        v
    }
}

static TABLE: OnceLock<CompatTable> = OnceLock::new();

/// Installs the table the process manager's starts and `bindApplication` use (once, at startup).
pub fn install(t: CompatTable) {
    let _ = TABLE.set(t);
}

/// The disabled-changes list of an app of `target_sdk` (empty before [`install`]: everything enabled).
pub fn disabled_for(target_sdk: i32) -> Vec<i64> {
    TABLE.get().map(|t| t.disabled_changes(target_sdk)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<config><compat-change enableSinceTargetSdk="35" id="309578419" name="ENFORCE_EDGE_TO_EDGE" /><compat-change enableSinceTargetSdk="36" id="377864165" name="DISABLE_OPT_OUT_EDGE_TO_EDGE" /><compat-change disabled="true" id="332679525" name="OVERRIDE_LAYOUT_IN_DISPLAY_CUTOUT_MODE" overridable="true" /><compat-change enableAfterTargetSdk="29" id="136293963" name="REQUEST_ACCESSIBILITY_BUTTON_CHANGE" /><compat-change id="174664120" name="DROP_CLOSE_SYSTEM_DIALOGS" /><compat-change enableSinceTargetSdk="10000" id="360196209" name="FUTURE" /></config>"#;

    fn table() -> CompatTable {
        let mut t = CompatTable::default();
        t.add_xml(XML);
        t
    }

    #[test]
    fn edge_to_edge_is_enforced_from_target_35_and_cannot_be_opted_out_from_36() {
        let t = table();
        assert_eq!(t.len(), 6);
        for (sdk, enforced, no_opt_out) in [(28, false, false), (34, false, false), (35, true, false), (36, true, true), (37, true, true)] {
            assert_eq!(t.is_enabled(309578419, sdk), Some(enforced), "ENFORCE_EDGE_TO_EDGE at {sdk}");
            assert_eq!(t.is_enabled(377864165, sdk), Some(no_opt_out), "DISABLE_OPT_OUT_EDGE_TO_EDGE at {sdk}");
        }
    }

    #[test]
    fn disabled_changes_list() {
        let t = table();
        // the cutout override is off for everybody, the future change too, the always-on change is never in the list
        assert_eq!(t.disabled_changes(36), vec![332679525, 360196209]);
        assert_eq!(t.disabled_changes(34), vec![309578419, 332679525, 360196209, 377864165]);
        // enableAfterTargetSdk=29 means since 30
        assert!(t.disabled_changes(29).contains(&136293963));
        assert!(!t.disabled_changes(30).contains(&136293963));
        assert!(!t.disabled_changes(1).contains(&174664120));
    }

    #[test]
    fn the_image_has_the_edge_to_edge_changes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs");
        if !root.join("system/etc/compatconfig").exists() {
            return; // no extracted image on this machine
        }
        let t = CompatTable::load(&root);
        assert!(t.len() > 300, "{}", t.len());
        assert_eq!(t.is_enabled(309578419, 34), Some(false));
        assert_eq!(t.is_enabled(309578419, 35), Some(true));
    }
}
