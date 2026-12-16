//! Reading permission declarations from a *textual* `AndroidManifest.xml` (as found in the AOSP tree, e.g.
//! `core/res/AndroidManifest.xml` of the platform package `android`). Binary manifests are decoded by rbapk; the
//! package source can feed the same fields to [`crate::PackageState`] directly.

use crate::pkg::DeclaredPermission;
use crate::protection::*;
use crate::xml::{self, Element};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManifestPermissions {
    pub package_name: String,
    pub target_sdk_version: Option<i32>,
    pub declared: Vec<DeclaredPermission>,
    pub groups: Vec<PermissionGroupInfo>,
    /// `<uses-permission>` / `<uses-permission-sdk-23>` names (after `maxSdkVersion` filtering), in order,
    /// de-duplicated.
    pub requested: Vec<String>,
    pub adopt_permissions: Vec<String>,
}

/// Parse the permission-relevant parts of a manifest. `device_sdk` filters `android:maxSdkVersion` on
/// `<uses-permission>` and `<permission>` (the parser drops entries whose max is below the device SDK). `flag`
/// answers aconfig flag lookups for `android:featureFlag="[!]package.flag"` on elements (an element whose flag value
/// equals its negation is skipped, `AconfigFlags.skip`); pass `&|_| false` for "all flags undefined".
pub fn parse_manifest_permissions(
    text: &str,
    device_sdk: i32,
    flag: &dyn Fn(&str) -> bool,
) -> Result<ManifestPermissions, xml::XmlError> {
    let root = xml::parse(text)?;
    let mut m = ManifestPermissions {
        package_name: root.attr("package").unwrap_or("").to_string(),
        ..Default::default()
    };
    let pkg = m.package_name.clone();
    let attr = |e: &Element, n: &str| e.attr(&format!("android:{n}")).map(str::to_string);
    for e in &root.children {
        if let Some(f) = e.attr("android:featureFlag") {
            let f = f.trim();
            let (negated, name) = match f.strip_prefix('!') {
                Some(n) => (true, n.trim()),
                None => (false, f),
            };
            if flag(name) == negated {
                continue;
            }
        }
        let max_ok = || {
            attr(e, "maxSdkVersion")
                .and_then(|v| v.parse::<i32>().ok())
                .is_none_or(|max| device_sdk <= max)
        };
        match e.name.as_str() {
            "uses-sdk" => {
                m.target_sdk_version = attr(e, "targetSdkVersion").and_then(|v| v.parse().ok())
            }
            "uses-permission" | "uses-permission-sdk-23" => {
                if let Some(n) = attr(e, "name") {
                    if max_ok() && !m.requested.contains(&n) {
                        m.requested.push(n);
                    }
                }
            }
            "permission" | "permission-tree" => {
                let Some(name) = attr(e, "name") else {
                    continue;
                };
                if !max_ok() {
                    continue;
                }
                let mut info = PermissionInfo::new(&name, &pkg, 0);
                if e.name == "permission" {
                    let level = attr(e, "protectionLevel")
                        .and_then(|v| parse_protection_level(&v))
                        .unwrap_or(0);
                    info.protection_level = fix_protection_level(level);
                    info.flags = attr(e, "permissionFlags")
                        .and_then(|v| parse_permission_flags(&v))
                        .unwrap_or(0);
                    info.group = attr(e, "permissionGroup");
                    info.background_permission = attr(e, "backgroundPermission");
                }
                info.label = attr(e, "label");
                m.declared.push(DeclaredPermission {
                    info,
                    is_tree: e.name == "permission-tree",
                });
            }
            "permission-group" => {
                if let Some(name) = attr(e, "name") {
                    m.groups.push(PermissionGroupInfo {
                        name,
                        package_name: pkg.clone(),
                        priority: attr(e, "priority")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0),
                        label: attr(e, "label"),
                        description: attr(e, "description"),
                        ..Default::default()
                    });
                }
            }
            "adopt-permissions" => {
                if let Some(n) = attr(e, "name") {
                    m.adopt_permissions.push(n);
                }
            }
            _ => {}
        }
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_declarations() {
        let m = parse_manifest_permissions(
            r#"<manifest package="com.x" xmlns:android="http://schemas.android.com/apk/res/android">
              <uses-sdk android:targetSdkVersion="34"/>
              <uses-permission android:name="android.permission.INTERNET"/>
              <uses-permission android:name="android.permission.INTERNET"/>
              <uses-permission android:name="old.P" android:maxSdkVersion="20"/>
              <uses-permission-sdk-23 android:name="android.permission.CAMERA"/>
              <permission android:name="com.x.SIG" android:protectionLevel="signature|privileged"/>
              <permission android:name="com.x.RT" android:protectionLevel="dangerous" android:permissionGroup="com.x.G"
                  android:permissionFlags="hardRestricted|immutablyRestricted" android:backgroundPermission="com.x.BG"/>
              <permission-tree android:name="com.x.tree"/>
              <permission-group android:name="com.x.G" android:priority="5"/>
              <adopt-permissions android:name="com.old"/>
              <permission android:name="com.x.FLAGGED" android:protectionLevel="normal" android:featureFlag="a.b.on"/>
              <permission android:name="com.x.FLAGGED" android:protectionLevel="signature" android:featureFlag="!a.b.on"/>
              <permission android:name="com.x.OFFONLY" android:featureFlag="a.b.off"/>
            </manifest>"#,
            36,
            &|f| f == "a.b.on",
        )
        .unwrap();
        assert_eq!(m.package_name, "com.x");
        assert_eq!(m.target_sdk_version, Some(34));
        assert_eq!(
            m.requested,
            ["android.permission.INTERNET", "android.permission.CAMERA"]
        );
        assert_eq!(
            m.declared.len(),
            4,
            "the feature-flagged duplicates resolve to the enabled one"
        );
        assert_eq!(m.declared[3].info.name, "com.x.FLAGGED");
        assert_eq!(m.declared[3].info.protection(), PROTECTION_NORMAL);
        assert_eq!(m.declared[0].info.protection_level, 0x12);
        assert!(m.declared[1].info.is_runtime() && m.declared[1].info.is_hard_restricted());
        assert_eq!(m.declared[1].info.group.as_deref(), Some("com.x.G"));
        assert_eq!(
            m.declared[1].info.background_permission.as_deref(),
            Some("com.x.BG")
        );
        assert!(m.declared[2].is_tree);
        assert_eq!(m.groups[0].priority, 5);
        assert_eq!(m.adopt_permissions, ["com.old"]);
    }

    #[test]
    fn real_platform_manifest_when_present() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("android/src/frameworks_base/core/res/AndroidManifest.xml");
        let Ok(t) = std::fs::read_to_string(&p) else {
            eprintln!("platform manifest absent: skipping");
            return;
        };
        let m = parse_manifest_permissions(&t, 36, &|f| crate::sysconfig::real_flag(f)).unwrap();
        assert_eq!(m.package_name, "android");
        assert!(m.declared.len() > 900, "declared {}", m.declared.len());
        let find = |n: &str| {
            m.declared
                .iter()
                .find(|d| d.info.name == n)
                .unwrap()
                .info
                .clone()
        };
        assert!(find("android.permission.READ_CONTACTS").is_runtime());
        assert_eq!(
            find("android.permission.INTERNET").protection(),
            PROTECTION_NORMAL
        );
        let sig = find("android.permission.INSTALL_PACKAGES");
        assert_eq!(sig.protection(), PROTECTION_SIGNATURE);
        assert!(sig.protection_flags() & PROTECTION_FLAG_PRIVILEGED != 0);
        assert_eq!(
            find("android.permission.ACCESS_COARSE_LOCATION")
                .background_permission
                .as_deref(),
            Some("android.permission.ACCESS_BACKGROUND_LOCATION")
        );
        assert_eq!(
            find("android.permission.ACCESS_FINE_LOCATION")
                .background_permission
                .as_deref(),
            Some("android.permission.ACCESS_BACKGROUND_LOCATION")
        );
        assert!(
            find("android.permission.SEND_SMS").is_hard_restricted()
                || find("android.permission.SEND_SMS").is_soft_restricted()
        );
    }
}
