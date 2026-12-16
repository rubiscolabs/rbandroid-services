//! `PackageBackwardCompatibility` (`com.android.server.pm.parsing.library`): the implicit shared libraries of old apps and the
//! libraries that are always present. Applied to the `<uses-library>` lists of a package when its `ApplicationInfo` is generated
//! (the parsed package stays as parsed, so the parsed-package cache does not depend on the image's library set).
//!
//! The updaters run in the order of `PackageBackwardCompatibility`: wear-sdk, android.net.ipsec.ike and com.google.android.maps are
//! removed, `org.apache.http.legacy` is added for targetSdk < 28 (P), the HIDL libraries for old SYSTEM apps (and removed for the
//! rest), `android.test.mock` follows `android.test.runner`, `android.test.base` is added for targetSdk <= 29 (Q) (or follows
//! `android.test.runner`), and the apex-style libraries from `<library on-bootclasspath-before/since>`.
//! Added libraries are skipped when the image does not have them (a required library that does not exist fails the install, an
//! implicit one must not).

/// The `on-bootclasspath-*` data of one built-in library (`SystemConfig.SharedLibraryEntry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BcpLibrary {
    pub name: String,
    /// `on-bootclasspath-before`: apps targeting an SDK below it get the library added.
    pub before: Option<String>,
    /// `canBeSafelyIgnored`: the library is on the boot class path now; `<uses-library>` of it is dropped.
    pub ignorable: bool,
}

pub const ORG_APACHE_HTTP_LEGACY: &str = "org.apache.http.legacy";
pub const ANDROID_TEST_BASE: &str = "android.test.base";
pub const ANDROID_TEST_RUNNER: &str = "android.test.runner";
pub const ANDROID_TEST_MOCK: &str = "android.test.mock";
const ANDROID_HIDL_BASE: &str = "android.hidl.base-V1.0-java";
const ANDROID_HIDL_MANAGER: &str = "android.hidl.manager-V1.0-java";

/// SDK level of a `on-bootclasspath-*` value: a number, or a released codename.
pub fn sdk_of(v: &str) -> Option<i32> {
    v.parse().ok().or(match v {
        "R" => Some(30),
        "S" => Some(31),
        "Sv2" => Some(32),
        "T" | "Tiramisu" => Some(33),
        "U" | "UpsideDownCake" => Some(34),
        "V" | "VanillaIceCream" => Some(35),
        "Baklava" => Some(36),
        _ => None,
    })
}

pub struct Updaters<'a> {
    pub device_sdk: i32,
    /// Does the image have this built-in library (or does some package declare it)?
    pub available: &'a dyn Fn(&str) -> bool,
    pub bcp: &'a [BcpLibrary],
}

fn present(req: &[String], opt: &[String], n: &str) -> bool {
    req.iter().chain(opt.iter()).any(|x| x == n)
}

impl Updaters<'_> {
    fn remove(req: &mut Vec<String>, opt: &mut Vec<String>, n: &str) {
        req.retain(|x| x != n);
        opt.retain(|x| x != n);
    }
    fn prefix_required(&self, req: &mut Vec<String>, opt: &[String], n: &str) {
        if !present(req, opt, n) && (self.available)(n) {
            req.insert(0, n.to_string());
        }
    }
    fn prefix_implicit(&self, req: &mut Vec<String>, opt: &mut Vec<String>, existing: &str, dep: &str) {
        if present(req, opt, dep) || !(self.available)(dep) {
            return;
        }
        if req.iter().any(|x| x == existing) {
            req.insert(0, dep.to_string());
        } else if opt.iter().any(|x| x == existing) {
            opt.insert(0, dep.to_string());
        }
    }

    /// The effective `(required, optional)` lists of a package.
    pub fn apply(&self, required: &[String], optional: &[String], target_sdk: i32, is_system: bool) -> (Vec<String>, Vec<String>) {
        let (mut req, mut opt) = (required.to_vec(), optional.to_vec());
        for gone in ["wear-sdk", "android.net.ipsec.ike", "com.google.android.maps"] {
            Self::remove(&mut req, &mut opt, gone);
        }
        if target_sdk < 28 {
            self.prefix_required(&mut req, &opt, ORG_APACHE_HTTP_LEGACY);
        }
        if target_sdk <= 28 && is_system {
            self.prefix_required(&mut req, &opt, ANDROID_HIDL_BASE);
            self.prefix_required(&mut req, &opt, ANDROID_HIDL_MANAGER);
        } else {
            Self::remove(&mut req, &mut opt, ANDROID_HIDL_BASE);
            Self::remove(&mut req, &mut opt, ANDROID_HIDL_MANAGER);
        }
        self.prefix_implicit(&mut req, &mut opt, ANDROID_TEST_RUNNER, ANDROID_TEST_MOCK);
        if target_sdk <= 29 {
            self.prefix_required(&mut req, &opt, ANDROID_TEST_BASE);
        } else {
            self.prefix_implicit(&mut req, &mut opt, ANDROID_TEST_RUNNER, ANDROID_TEST_BASE);
        }
        for e in self.bcp {
            if let Some(before) = &e.before {
                // a codename counts as "unbounded": targetSdk < 10000; it is not "at least" on a released device
                let target_below = sdk_of(before).map_or(target_sdk < 10000, |b| target_sdk < b);
                let device_at_least = sdk_of(before).is_some_and(|b| self.device_sdk >= b);
                if target_below && device_at_least {
                    self.prefix_required(&mut req, &opt, &e.name);
                }
            }
            if e.ignorable {
                Self::remove(&mut req, &mut opt, &e.name);
            }
        }
        (req, opt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    const ALL: &[&str] = &[ORG_APACHE_HTTP_LEGACY, ANDROID_TEST_BASE, ANDROID_TEST_RUNNER, ANDROID_TEST_MOCK, "com.old.bcp", "com.new.bcp"];

    fn up<'a>(bcp: &'a [BcpLibrary], avail: &'a dyn Fn(&str) -> bool) -> Updaters<'a> {
        Updaters { device_sdk: 36, available: avail, bcp }
    }

    #[test]
    fn declared_optional_library_is_kept_and_modern_apps_get_nothing_implicit() {
        let a = |n: &str| ALL.contains(&n);
        let (r, o) = up(&[], &a).apply(&s(&[]), &s(&[ORG_APACHE_HTTP_LEGACY, "android.ext.adservices"]), 35, false);
        assert!(r.is_empty());
        assert_eq!(o, s(&[ORG_APACHE_HTTP_LEGACY, "android.ext.adservices"]));
    }

    #[test]
    fn old_targets_get_http_legacy_and_test_base_in_front() {
        let a = |n: &str| ALL.contains(&n);
        let (r, _) = up(&[], &a).apply(&s(&["x.lib"]), &s(&[]), 27, false);
        assert_eq!(r, s(&[ANDROID_TEST_BASE, ORG_APACHE_HTTP_LEGACY, "x.lib"]));
        let (r, _) = up(&[], &a).apply(&s(&[]), &s(&[]), 28, false);
        assert_eq!(r, s(&[ANDROID_TEST_BASE]), "28 is not < P");
        let (r, _) = up(&[], &a).apply(&s(&[]), &s(&[]), 30, false);
        assert!(r.is_empty());
    }

    #[test]
    fn implicit_libraries_the_image_lacks_are_not_invented() {
        let a = |_: &str| false;
        let (r, o) = up(&[], &a).apply(&s(&[]), &s(&[]), 20, false);
        assert!(r.is_empty() && o.is_empty());
    }

    #[test]
    fn test_runner_pulls_in_mock_and_base() {
        let a = |n: &str| ALL.contains(&n);
        let (r, o) = up(&[], &a).apply(&s(&[ANDROID_TEST_RUNNER]), &s(&[]), 34, false);
        assert_eq!(r, s(&[ANDROID_TEST_BASE, ANDROID_TEST_MOCK, ANDROID_TEST_RUNNER]));
        assert!(o.is_empty());
        let (r, o) = up(&[], &a).apply(&s(&[]), &s(&[ANDROID_TEST_RUNNER]), 34, false);
        assert!(r.is_empty());
        assert_eq!(o, s(&[ANDROID_TEST_BASE, ANDROID_TEST_MOCK, ANDROID_TEST_RUNNER]));
    }

    #[test]
    fn removed_and_boot_classpath_libraries() {
        let a = |n: &str| ALL.contains(&n);
        let bcp = [
            BcpLibrary { name: "com.old.bcp".into(), before: Some("33".into()), ignorable: false },
            BcpLibrary { name: "com.new.bcp".into(), before: None, ignorable: true },
        ];
        let (r, o) = up(&bcp, &a).apply(&s(&["wear-sdk", "com.new.bcp"]), &s(&["android.net.ipsec.ike", "com.google.android.maps", "keep"]), 32, false);
        assert_eq!(r, s(&["com.old.bcp"]));
        assert_eq!(o, s(&["keep"]));
        let (r, _) = up(&bcp, &a).apply(&s(&[]), &s(&[]), 34, false);
        assert!(r.is_empty(), "targets >= 33: not added");
    }

    #[test]
    fn hidl_only_for_old_system_apps() {
        let a = |n: &str| n.starts_with("android.hidl");
        let (r, _) = up(&[], &a).apply(&s(&[]), &s(&[]), 28, true);
        assert_eq!(r, s(&[ANDROID_HIDL_MANAGER, ANDROID_HIDL_BASE]));
        let (r, _) = up(&[], &a).apply(&s(&[ANDROID_HIDL_BASE]), &s(&[]), 28, false);
        assert!(r.is_empty());
    }
}
