//! Permission declaration types: `PermissionInfo`, `PermissionGroupInfo`, protection levels and flags, and the two
//! flag vocabularies of the permission system (the public `PackageManager.FLAG_PERMISSION_*` API flags and the
//! internal `PermissionFlags` bits of the Android 16 `AppIdPermissionPolicy`).
//!
//! References: `core/java/android/content/pm/PermissionInfo.java`,
//! `services/permission/.../permission/PermissionFlags.kt`, `core/java/android/content/pm/PackageManager.java`.

use std::collections::BTreeSet;

// ---- PermissionInfo.PROTECTION_* ----------------------------------------------------------------------------
pub const PROTECTION_NORMAL: i32 = 0;
pub const PROTECTION_DANGEROUS: i32 = 1;
pub const PROTECTION_SIGNATURE: i32 = 2;
pub const PROTECTION_SIGNATURE_OR_SYSTEM: i32 = 3;
pub const PROTECTION_INTERNAL: i32 = 4;
pub const PROTECTION_FLAG_PRIVILEGED: i32 = 0x10;
pub const PROTECTION_FLAG_SYSTEM: i32 = 0x10;
pub const PROTECTION_FLAG_DEVELOPMENT: i32 = 0x20;
pub const PROTECTION_FLAG_APPOP: i32 = 0x40;
pub const PROTECTION_FLAG_PRE23: i32 = 0x80;
pub const PROTECTION_FLAG_INSTALLER: i32 = 0x100;
pub const PROTECTION_FLAG_VERIFIER: i32 = 0x200;
pub const PROTECTION_FLAG_PREINSTALLED: i32 = 0x400;
pub const PROTECTION_FLAG_SETUP: i32 = 0x800;
pub const PROTECTION_FLAG_INSTANT: i32 = 0x1000;
pub const PROTECTION_FLAG_RUNTIME_ONLY: i32 = 0x2000;
pub const PROTECTION_FLAG_OEM: i32 = 0x4000;
pub const PROTECTION_FLAG_VENDOR_PRIVILEGED: i32 = 0x8000;
pub const PROTECTION_FLAG_SYSTEM_TEXT_CLASSIFIER: i32 = 0x10000;
pub const PROTECTION_FLAG_WELLBEING: i32 = 0x20000;
pub const PROTECTION_FLAG_DOCUMENTER: i32 = 0x40000;
pub const PROTECTION_FLAG_CONFIGURATOR: i32 = 0x80000;
pub const PROTECTION_FLAG_INCIDENT_REPORT_APPROVER: i32 = 0x100000;
pub const PROTECTION_FLAG_APP_PREDICTOR: i32 = 0x200000;
pub const PROTECTION_FLAG_MODULE: i32 = 0x400000;
pub const PROTECTION_FLAG_COMPANION: i32 = 0x800000;
pub const PROTECTION_FLAG_RETAIL_DEMO: i32 = 0x1000000;
pub const PROTECTION_FLAG_RECENTS: i32 = 0x2000000;
pub const PROTECTION_FLAG_ROLE: i32 = 0x4000000;
pub const PROTECTION_FLAG_KNOWN_SIGNER: i32 = 0x8000000;
pub const PROTECTION_MASK_BASE: i32 = 0xf;
pub const PROTECTION_MASK_FLAGS: i32 = 0xfff0;

// ---- PermissionInfo.FLAG_* ----------------------------------------------------------------------------------
pub const FLAG_COSTS_MONEY: i32 = 1 << 0;
pub const FLAG_REMOVED: i32 = 1 << 1;
pub const FLAG_HARD_RESTRICTED: i32 = 1 << 2;
pub const FLAG_SOFT_RESTRICTED: i32 = 1 << 3;
pub const FLAG_IMMUTABLY_RESTRICTED: i32 = 1 << 4;
pub const FLAG_INSTALLER_EXEMPT_IGNORED: i32 = 1 << 5;
pub const FLAG_INSTALLED: i32 = 1 << 30;

// ---- PackageManager.FLAG_PERMISSION_* (the public per-permission flags) ------------------------------------------
pub const FLAG_PERMISSION_USER_SET: i32 = 1 << 0;
pub const FLAG_PERMISSION_USER_FIXED: i32 = 1 << 1;
pub const FLAG_PERMISSION_POLICY_FIXED: i32 = 1 << 2;
pub const FLAG_PERMISSION_REVOKE_ON_UPGRADE: i32 = 1 << 3;
pub const FLAG_PERMISSION_SYSTEM_FIXED: i32 = 1 << 4;
pub const FLAG_PERMISSION_GRANTED_BY_DEFAULT: i32 = 1 << 5;
pub const FLAG_PERMISSION_REVIEW_REQUIRED: i32 = 1 << 6;
pub const FLAG_PERMISSION_REVOKE_WHEN_REQUESTED: i32 = 1 << 7;
pub const FLAG_PERMISSION_USER_SENSITIVE_WHEN_GRANTED: i32 = 1 << 8;
pub const FLAG_PERMISSION_USER_SENSITIVE_WHEN_DENIED: i32 = 1 << 9;
pub const FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT: i32 = 1 << 11;
pub const FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT: i32 = 1 << 12;
pub const FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT: i32 = 1 << 13;
pub const FLAG_PERMISSION_APPLY_RESTRICTION: i32 = 1 << 14;
pub const FLAG_PERMISSION_GRANTED_BY_ROLE: i32 = 1 << 15;
pub const FLAG_PERMISSION_REVOKED_COMPAT: i32 = FLAG_PERMISSION_REVOKE_ON_UPGRADE;
pub const FLAG_PERMISSION_ONE_TIME: i32 = 1 << 16;
pub const FLAG_PERMISSION_AUTO_REVOKED: i32 = 1 << 17;
pub const FLAG_PERMISSION_SELECTED_LOCATION_ACCURACY: i32 = 1 << 19;
/// `PackageManager.FLAGS_PERMISSION_RESTRICTION_ANY_EXEMPT`.
pub const FLAGS_PERMISSION_RESTRICTION_ANY_EXEMPT: i32 =
    FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT
        | FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT
        | FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT;
/// `PackageManager.MASK_PERMISSION_FLAGS_ALL`.
pub const MASK_PERMISSION_FLAGS_ALL: i32 = FLAG_PERMISSION_USER_SET
    | FLAG_PERMISSION_USER_FIXED
    | FLAG_PERMISSION_POLICY_FIXED
    | FLAG_PERMISSION_REVOKE_ON_UPGRADE
    | FLAG_PERMISSION_SYSTEM_FIXED
    | FLAG_PERMISSION_GRANTED_BY_DEFAULT
    | FLAG_PERMISSION_REVIEW_REQUIRED
    | FLAG_PERMISSION_REVOKE_WHEN_REQUESTED
    | FLAG_PERMISSION_USER_SENSITIVE_WHEN_GRANTED
    | FLAG_PERMISSION_USER_SENSITIVE_WHEN_DENIED
    | FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT
    | FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT
    | FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT
    | FLAG_PERMISSION_APPLY_RESTRICTION
    | FLAG_PERMISSION_GRANTED_BY_ROLE
    | FLAG_PERMISSION_REVOKED_COMPAT
    | FLAG_PERMISSION_ONE_TIME
    | FLAG_PERMISSION_AUTO_REVOKED;

// ---- allowlist flags (PackageManager.FLAG_PERMISSION_WHITELIST_*) -----------------------------------------------
pub const FLAG_PERMISSION_WHITELIST_SYSTEM: i32 = 1 << 0;
pub const FLAG_PERMISSION_WHITELIST_INSTALLER: i32 = 1 << 1;
pub const FLAG_PERMISSION_WHITELIST_UPGRADE: i32 = 1 << 2;

/// `Build.VERSION_CODES` used by the permission rules.
pub mod sdk {
    pub const DONUT: i32 = 4;
    pub const M: i32 = 23;
    pub const Q: i32 = 29;
    pub const R: i32 = 30;
    pub const S: i32 = 31;
    pub const TIRAMISU: i32 = 33;
    pub const BAKLAVA: i32 = 36;
    pub const CUR_DEVELOPMENT: i32 = 10000;
}

/// `PermissionInfo.fixProtectionLevel`.
pub fn fix_protection_level(mut level: i32) -> i32 {
    if level == PROTECTION_SIGNATURE_OR_SYSTEM {
        level = PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED;
    }
    if level & PROTECTION_FLAG_VENDOR_PRIVILEGED != 0 && level & PROTECTION_FLAG_PRIVILEGED == 0 {
        // 'vendorPrivileged' must be 'privileged'. If not, drop the vendorPrivileged.
        level &= !PROTECTION_FLAG_VENDOR_PRIVILEGED;
    }
    level
}

/// Manifest attribute `android:protectionLevel` (`normal|dangerous|signature|...` flags separated by `|`) to its
/// integer value. Returns `None` for an unknown flag name.
pub fn parse_protection_level(s: &str) -> Option<i32> {
    let mut v = 0;
    for part in s.split('|') {
        v |= match part.trim() {
            "normal" => 0,
            "dangerous" => 1,
            "signature" => 2,
            "signatureOrSystem" => 3,
            "internal" => 4,
            "privileged" | "system" => 0x10,
            "development" => 0x20,
            "appop" => 0x40,
            "pre23" => 0x80,
            "installer" => 0x100,
            "verifier" => 0x200,
            "preinstalled" => 0x400,
            "setup" => 0x800,
            "instant" => 0x1000,
            "runtime" => 0x2000,
            "oem" => 0x4000,
            "vendorPrivileged" => 0x8000,
            "textClassifier" => 0x10000,
            "wellbeing" => 0x20000,
            "documenter" => 0x40000,
            "configurator" => 0x80000,
            "incidentReportApprover" => 0x100000,
            "appPredictor" => 0x200000,
            "module" => 0x400000,
            "companion" => 0x800000,
            "retailDemo" => 0x1000000,
            "recents" => 0x2000000,
            "role" => 0x4000000,
            "knownSigner" => 0x8000000,
            _ => return None,
        };
    }
    Some(v)
}

/// Manifest attribute `android:permissionFlags`.
pub fn parse_permission_flags(s: &str) -> Option<i32> {
    let mut v = 0;
    for part in s.split('|') {
        v |= match part.trim() {
            "costsMoney" => FLAG_COSTS_MONEY,
            "removed" => FLAG_REMOVED,
            "hardRestricted" => FLAG_HARD_RESTRICTED,
            "softRestricted" => FLAG_SOFT_RESTRICTED,
            "immutablyRestricted" => FLAG_IMMUTABLY_RESTRICTED,
            "installerExemptIgnored" => FLAG_INSTALLER_EXEMPT_IGNORED,
            _ => return None,
        };
    }
    Some(v)
}

/// `PermissionInfo.protectionToString`.
pub fn protection_to_string(level: i32) -> String {
    let mut s = String::from(match level & PROTECTION_MASK_BASE {
        PROTECTION_DANGEROUS => "dangerous",
        PROTECTION_NORMAL => "normal",
        PROTECTION_SIGNATURE => "signature",
        PROTECTION_SIGNATURE_OR_SYSTEM => "signatureOrSystem",
        PROTECTION_INTERNAL => "internal",
        _ => "????",
    });
    const NAMES: &[(i32, &str)] = &[
        (PROTECTION_FLAG_PRIVILEGED, "privileged"),
        (PROTECTION_FLAG_DEVELOPMENT, "development"),
        (PROTECTION_FLAG_APPOP, "appop"),
        (PROTECTION_FLAG_PRE23, "pre23"),
        (PROTECTION_FLAG_INSTALLER, "installer"),
        (PROTECTION_FLAG_VERIFIER, "verifier"),
        (PROTECTION_FLAG_PREINSTALLED, "preinstalled"),
        (PROTECTION_FLAG_SETUP, "setup"),
        (PROTECTION_FLAG_INSTANT, "instant"),
        (PROTECTION_FLAG_RUNTIME_ONLY, "runtime"),
        (PROTECTION_FLAG_OEM, "oem"),
        (PROTECTION_FLAG_VENDOR_PRIVILEGED, "vendorPrivileged"),
        (PROTECTION_FLAG_SYSTEM_TEXT_CLASSIFIER, "textClassifier"),
        (PROTECTION_FLAG_WELLBEING, "wellbeing"),
        (PROTECTION_FLAG_DOCUMENTER, "documenter"),
        (PROTECTION_FLAG_CONFIGURATOR, "configurator"),
        (
            PROTECTION_FLAG_INCIDENT_REPORT_APPROVER,
            "incidentReportApprover",
        ),
        (PROTECTION_FLAG_APP_PREDICTOR, "appPredictor"),
        (PROTECTION_FLAG_MODULE, "module"),
        (PROTECTION_FLAG_COMPANION, "companion"),
        (PROTECTION_FLAG_RETAIL_DEMO, "retailDemo"),
        (PROTECTION_FLAG_RECENTS, "recents"),
        (PROTECTION_FLAG_ROLE, "role"),
        (PROTECTION_FLAG_KNOWN_SIGNER, "knownSigner"),
    ];
    for &(bit, name) in NAMES {
        if level & bit != 0 {
            s.push('|');
            s.push_str(name);
        }
    }
    s
}

/// A permission declaration (`PermissionInfo` + the manifest bits that matter).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionInfo {
    pub name: String,
    /// Declaring package.
    pub package_name: String,
    /// `android:permissionGroup`.
    pub group: Option<String>,
    /// Base type + flags, already passed through [`fix_protection_level`].
    pub protection_level: i32,
    /// `PermissionInfo.FLAG_*`.
    pub flags: i32,
    /// `android:backgroundPermission`.
    pub background_permission: Option<String>,
    /// `android:knownCerts` as SHA-256 digests.
    pub known_certs: BTreeSet<String>,
    /// `android:label` (non-localized); `addPermission` rejects dynamic permissions without a label.
    pub label: Option<String>,
    /// Resource references of the declaring manifest (icon, label, description...).
    pub res: ItemResources,
}

/// The resource ids of a `PackageItemInfo` (+ description / request strings of a permission group). 0 = none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemResources {
    pub label_res: i32,
    pub icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub description_res: i32,
    /// `PermissionGroupInfo.requestRes` and the detail / background variants.
    pub request_res: i32,
    pub request_detail_res: i32,
    pub background_request_res: i32,
    pub background_request_detail_res: i32,
}

impl PermissionInfo {
    pub fn new(name: &str, package_name: &str, protection_level: i32) -> Self {
        PermissionInfo {
            name: name.into(),
            package_name: package_name.into(),
            protection_level: fix_protection_level(protection_level),
            ..Default::default()
        }
    }
    pub fn protection(&self) -> i32 {
        self.protection_level & PROTECTION_MASK_BASE
    }
    pub fn protection_flags(&self) -> i32 {
        self.protection_level & !PROTECTION_MASK_BASE
    }
    pub fn is_runtime(&self) -> bool {
        self.protection() == PROTECTION_DANGEROUS
    }
    pub fn is_app_op(&self) -> bool {
        self.protection_level & PROTECTION_FLAG_APPOP != 0
    }
    pub fn is_hard_restricted(&self) -> bool {
        self.flags & FLAG_HARD_RESTRICTED != 0
    }
    pub fn is_soft_restricted(&self) -> bool {
        self.flags & FLAG_SOFT_RESTRICTED != 0
    }
    pub fn is_restricted(&self) -> bool {
        self.is_hard_restricted() || self.is_soft_restricted()
    }
}

/// `PermissionGroupInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionGroupInfo {
    pub name: String,
    pub package_name: String,
    pub priority: i32,
    pub label: Option<String>,
    pub description: Option<String>,
    /// `PermissionGroupInfo.flags` (`android:permissionGroupFlags`).
    pub flags: i32,
    pub res: ItemResources,
}

/// The internal permission flag word of `AppIdPermissionPolicy` (`PermissionFlags.kt`).
pub mod pf {
    pub const INSTALL_GRANTED: u32 = 1 << 0;
    pub const INSTALL_REVOKED: u32 = 1 << 1;
    pub const PROTECTION_GRANTED: u32 = 1 << 2;
    pub const ROLE: u32 = 1 << 3;
    pub const RUNTIME_GRANTED: u32 = 1 << 4;
    pub const USER_SET: u32 = 1 << 5;
    pub const USER_FIXED: u32 = 1 << 6;
    pub const POLICY_FIXED: u32 = 1 << 7;
    pub const SYSTEM_FIXED: u32 = 1 << 8;
    pub const PREGRANT: u32 = 1 << 9;
    pub const LEGACY_GRANTED: u32 = 1 << 10;
    pub const IMPLICIT_GRANTED: u32 = 1 << 11;
    pub const IMPLICIT: u32 = 1 << 12;
    pub const USER_SENSITIVE_WHEN_GRANTED: u32 = 1 << 13;
    pub const USER_SENSITIVE_WHEN_REVOKED: u32 = 1 << 14;
    pub const INSTALLER_EXEMPT: u32 = 1 << 15;
    pub const SYSTEM_EXEMPT: u32 = 1 << 16;
    pub const UPGRADE_EXEMPT: u32 = 1 << 17;
    pub const RESTRICTION_REVOKED: u32 = 1 << 18;
    pub const SOFT_RESTRICTED: u32 = 1 << 19;
    pub const APP_OP_REVOKED: u32 = 1 << 20;
    pub const ONE_TIME: u32 = 1 << 21;
    pub const HIBERNATION: u32 = 1 << 22;
    pub const USER_SELECTED: u32 = 1 << 23;
    pub const PURPOSE_REVOKED: u32 = 1 << 24;

    pub const MASK_ALL: u32 = !0;
    pub const MASK_RUNTIME: u32 = ROLE
        | RUNTIME_GRANTED
        | USER_SET
        | USER_FIXED
        | POLICY_FIXED
        | SYSTEM_FIXED
        | PREGRANT
        | LEGACY_GRANTED
        | IMPLICIT_GRANTED
        | IMPLICIT
        | USER_SENSITIVE_WHEN_GRANTED
        | USER_SENSITIVE_WHEN_REVOKED
        | INSTALLER_EXEMPT
        | SYSTEM_EXEMPT
        | UPGRADE_EXEMPT
        | RESTRICTION_REVOKED
        | SOFT_RESTRICTED
        | APP_OP_REVOKED
        | ONE_TIME
        | HIBERNATION
        | USER_SELECTED;
    pub const MASK_EXEMPT: u32 = INSTALLER_EXEMPT | SYSTEM_EXEMPT | UPGRADE_EXEMPT;
    pub const MASK_RESTRICTED: u32 = RESTRICTION_REVOKED | SOFT_RESTRICTED;

    /// `PermissionFlags.isPermissionGranted`.
    pub fn is_permission_granted(flags: u32) -> bool {
        if flags & PURPOSE_REVOKED != 0 {
            return false;
        }
        if flags & INSTALL_GRANTED != 0 {
            return true;
        }
        if flags & INSTALL_REVOKED != 0 {
            return false;
        }
        if flags & PROTECTION_GRANTED != 0 {
            return true;
        }
        if flags & (LEGACY_GRANTED | IMPLICIT_GRANTED) != 0 {
            return true;
        }
        if flags & RESTRICTION_REVOKED != 0 {
            return false;
        }
        flags & RUNTIME_GRANTED != 0
    }

    /// `PermissionFlags.isAppOpGranted`.
    pub fn is_app_op_granted(flags: u32) -> bool {
        is_permission_granted(flags) && flags & MASK_RESTRICTED == 0 && flags & APP_OP_REVOKED == 0
    }

    /// `PermissionFlags.toApiFlags`: internal -> `PackageManager.FLAG_PERMISSION_*`.
    pub fn to_api_flags(flags: u32) -> i32 {
        use crate::protection::*;
        let mut api = 0;
        let mut set = |cond: bool, f: i32| {
            if cond {
                api |= f;
            }
        };
        set(flags & USER_SET != 0, FLAG_PERMISSION_USER_SET);
        set(flags & USER_FIXED != 0, FLAG_PERMISSION_USER_FIXED);
        set(flags & POLICY_FIXED != 0, FLAG_PERMISSION_POLICY_FIXED);
        set(flags & SYSTEM_FIXED != 0, FLAG_PERMISSION_SYSTEM_FIXED);
        set(flags & PREGRANT != 0, FLAG_PERMISSION_GRANTED_BY_DEFAULT);
        if flags & IMPLICIT != 0 {
            set(
                true,
                if flags & LEGACY_GRANTED != 0 {
                    FLAG_PERMISSION_REVIEW_REQUIRED
                } else {
                    FLAG_PERMISSION_REVOKE_WHEN_REQUESTED
                },
            );
        }
        set(
            flags & USER_SENSITIVE_WHEN_GRANTED != 0,
            FLAG_PERMISSION_USER_SENSITIVE_WHEN_GRANTED,
        );
        set(
            flags & USER_SENSITIVE_WHEN_REVOKED != 0,
            FLAG_PERMISSION_USER_SENSITIVE_WHEN_DENIED,
        );
        set(
            flags & INSTALLER_EXEMPT != 0,
            FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT,
        );
        set(
            flags & SYSTEM_EXEMPT != 0,
            FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT,
        );
        set(
            flags & UPGRADE_EXEMPT != 0,
            FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT,
        );
        set(
            flags & (RESTRICTION_REVOKED | SOFT_RESTRICTED) != 0,
            FLAG_PERMISSION_APPLY_RESTRICTION,
        );
        set(flags & ROLE != 0, FLAG_PERMISSION_GRANTED_BY_ROLE);
        set(flags & APP_OP_REVOKED != 0, FLAG_PERMISSION_REVOKED_COMPAT);
        set(flags & ONE_TIME != 0, FLAG_PERMISSION_ONE_TIME);
        set(flags & HIBERNATION != 0, FLAG_PERMISSION_AUTO_REVOKED);
        set(
            flags & USER_SELECTED != 0,
            FLAG_PERMISSION_SELECTED_LOCATION_ACCURACY,
        );
        api
    }

    pub fn flag_to_string(flag: u32) -> String {
        match flag {
            INSTALL_GRANTED => "INSTALL_GRANTED",
            INSTALL_REVOKED => "INSTALL_REVOKED",
            PROTECTION_GRANTED => "PROTECTION_GRANTED",
            ROLE => "ROLE",
            RUNTIME_GRANTED => "RUNTIME_GRANTED",
            USER_SET => "USER_SET",
            USER_FIXED => "USER_FIXED",
            POLICY_FIXED => "POLICY_FIXED",
            SYSTEM_FIXED => "SYSTEM_FIXED",
            PREGRANT => "PREGRANT",
            LEGACY_GRANTED => "LEGACY_GRANTED",
            IMPLICIT_GRANTED => "IMPLICIT_GRANTED",
            IMPLICIT => "IMPLICIT",
            USER_SENSITIVE_WHEN_GRANTED => "USER_SENSITIVE_WHEN_GRANTED",
            USER_SENSITIVE_WHEN_REVOKED => "USER_SENSITIVE_WHEN_REVOKED",
            INSTALLER_EXEMPT => "INSTALLER_EXEMPT",
            SYSTEM_EXEMPT => "SYSTEM_EXEMPT",
            UPGRADE_EXEMPT => "UPGRADE_EXEMPT",
            RESTRICTION_REVOKED => "RESTRICTION_REVOKED",
            SOFT_RESTRICTED => "SOFT_RESTRICTED",
            APP_OP_REVOKED => "APP_OP_REVOKED",
            ONE_TIME => "ONE_TIME",
            HIBERNATION => "HIBERNATION",
            USER_SELECTED => "USER_SELECTED",
            PURPOSE_REVOKED => "PURPOSE_REVOKED",
            o => return format!("0x{o:X}"),
        }
        .to_string()
    }

    /// `PermissionFlags.toString`.
    pub fn to_string(flags: u32) -> String {
        if flags == 0 {
            return "0".into();
        }
        (0..32)
            .map(|b| 1u32 << b)
            .filter(|b| flags & b != 0)
            .map(flag_to_string)
            .collect::<Vec<_>>()
            .join("|")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protection_level_parse_and_fix() {
        assert_eq!(parse_protection_level("normal"), Some(0));
        assert_eq!(parse_protection_level("signature|privileged"), Some(0x12));
        assert_eq!(
            parse_protection_level("signature|system|development"),
            Some(0x32)
        );
        assert_eq!(parse_protection_level("dangerous|bogus"), None);
        assert_eq!(fix_protection_level(PROTECTION_SIGNATURE_OR_SYSTEM), 0x12);
        // vendorPrivileged without privileged is dropped
        assert_eq!(
            fix_protection_level(PROTECTION_SIGNATURE | PROTECTION_FLAG_VENDOR_PRIVILEGED),
            2
        );
        assert_eq!(
            fix_protection_level(
                PROTECTION_SIGNATURE
                    | PROTECTION_FLAG_PRIVILEGED
                    | PROTECTION_FLAG_VENDOR_PRIVILEGED
            ),
            0x8012
        );
        assert_eq!(
            protection_to_string(0x8012),
            "signature|privileged|vendorPrivileged"
        );
    }

    #[test]
    fn info_accessors() {
        let p = PermissionInfo::new("a.B", "pkg", PROTECTION_DANGEROUS | PROTECTION_FLAG_APPOP);
        assert!(p.is_runtime() && p.is_app_op());
        assert_eq!(p.protection_flags(), PROTECTION_FLAG_APPOP);
        let q = PermissionInfo::new("a.C", "pkg", PROTECTION_SIGNATURE_OR_SYSTEM);
        assert_eq!(q.protection(), PROTECTION_SIGNATURE);
        assert_eq!(q.protection_flags(), PROTECTION_FLAG_PRIVILEGED);
    }

    #[test]
    fn granted_precedence_matches_permission_flags_kt() {
        use pf::*;
        assert!(!is_permission_granted(0));
        assert!(is_permission_granted(INSTALL_GRANTED));
        // INSTALL_GRANTED beats everything below it, PURPOSE_REVOKED beats it
        assert!(is_permission_granted(INSTALL_GRANTED | RESTRICTION_REVOKED));
        assert!(!is_permission_granted(INSTALL_GRANTED | PURPOSE_REVOKED));
        assert!(!is_permission_granted(
            INSTALL_REVOKED | PROTECTION_GRANTED | RUNTIME_GRANTED
        ));
        assert!(is_permission_granted(PROTECTION_GRANTED));
        assert!(is_permission_granted(LEGACY_GRANTED | RESTRICTION_REVOKED));
        assert!(is_permission_granted(IMPLICIT_GRANTED));
        assert!(!is_permission_granted(
            RUNTIME_GRANTED | RESTRICTION_REVOKED
        ));
        assert!(is_permission_granted(RUNTIME_GRANTED));
        // app op granted additionally needs no restriction and no APP_OP_REVOKED
        assert!(is_app_op_granted(RUNTIME_GRANTED));
        assert!(!is_app_op_granted(RUNTIME_GRANTED | APP_OP_REVOKED));
        assert!(!is_app_op_granted(LEGACY_GRANTED | SOFT_RESTRICTED));
        assert!(is_app_op_granted(LEGACY_GRANTED));
    }

    #[test]
    fn api_flag_conversion() {
        use pf::*;
        assert_eq!(
            to_api_flags(USER_SET | USER_FIXED),
            FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED
        );
        assert_eq!(
            to_api_flags(IMPLICIT),
            FLAG_PERMISSION_REVOKE_WHEN_REQUESTED
        );
        assert_eq!(
            to_api_flags(IMPLICIT | LEGACY_GRANTED),
            FLAG_PERMISSION_REVIEW_REQUIRED
        );
        assert_eq!(
            to_api_flags(RESTRICTION_REVOKED),
            FLAG_PERMISSION_APPLY_RESTRICTION
        );
        assert_eq!(
            to_api_flags(SOFT_RESTRICTED | RESTRICTION_REVOKED),
            FLAG_PERMISSION_APPLY_RESTRICTION
        );
        assert_eq!(
            to_api_flags(APP_OP_REVOKED),
            FLAG_PERMISSION_REVOKE_ON_UPGRADE
        );
        assert_eq!(
            to_api_flags(RUNTIME_GRANTED | INSTALL_GRANTED),
            0,
            "grant bits are not api flags"
        );
        assert_eq!(
            to_string(USER_SET | RUNTIME_GRANTED),
            "RUNTIME_GRANTED|USER_SET"
        );
        assert_eq!(to_string(0), "0");
    }
}
