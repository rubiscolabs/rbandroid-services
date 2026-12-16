//! `PackageInfo` (+ `Attribution`, `FeatureGroupInfo`).
//!
//! `PackageInfo.writeToParcel` (`PackageInfo.java:599-662`), reader `PackageInfo(Parcel)` (`:678`). With
//! `Parcel.allowSquashing()` on, so every component's `ApplicationInfo` equal to an earlier one is a back reference
//! (see [`crate::squash`]). Field order:
//!
//! ```text
//! String8 packageName | String8[] splitNames | int versionCode | int versionCodeMajor | String8 versionName
//! int baseRevisionCode | int[] splitRevisionCodes | String8 sharedUserId | int sharedUserLabel
//! int hasApp, ApplicationInfo (squash marker + body) | long firstInstallTime | long lastUpdateTime | int[] gids
//! typed arrays: activities receivers services providers instrumentation permissions
//! String8[] requestedPermissions | int[] requestedPermissionsFlags
//! typed arrays: signatures(Signature) configPreferences reqFeatures featureGroups attributions
//! int installLocation | int isStub | int coreApp | int requiredForAllUsers
//! String8 restrictedAccountType, requiredAccountType, overlayTarget, overlayCategory | int overlayPriority
//! boolean mOverlayIsStatic | int compileSdkVersion | String8 compileSdkVersionCodename
//! int hasSigningInfo, SigningInfo | boolean isApex | boolean isActiveApex | long mArchiveTimeMillis
//! int hasApexPackageName, String8 | boolean mIsAppMetadataVerified
//! ```
//!
//! Not on the wire (so absent): `targetOverlayableName`.

use rbbinder::{PResult, Parcel, Parcelable};

use rbabi_app::{
    ActivityInfo, ApplicationInfo, ConfigurationInfo, FeatureInfo, InstrumentationInfo, ProviderInfo, ServiceInfo, SquashWriter,
};

use crate::perm::PermissionInfo;
use crate::sign::{Signature, SigningInfo};
use crate::squash::*;
use crate::util::*;

/// `PackageInfo.INSTALL_LOCATION_*`.
pub const INSTALL_LOCATION_UNSPECIFIED: i32 = -1;
pub const INSTALL_LOCATION_AUTO: i32 = 0;
pub const INSTALL_LOCATION_INTERNAL_ONLY: i32 = 1;
pub const INSTALL_LOCATION_PREFER_EXTERNAL: i32 = 2;

/// `android.content.pm.Attribution` (`<attribution>` tags; AIDL `parcelable Attribution;` with a hand written
/// Java class): String16 tag, int label.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attribution {
    pub tag: String,
    pub label: i32,
}

impl Parcelable for Attribution {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.tag);
        p.write_i32(self.label);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(Attribution { tag: p.read_string16()?.ok_or(rbbinder::status::UNEXPECTED_NULL)?, label: p.read_i32()? })
    }
}

/// `android.content.pm.FeatureGroupInfo` (`FeatureGroupInfo.java`): one typed array of `FeatureInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeatureGroupInfo {
    pub features: Option<Vec<FeatureInfo>>,
}

impl Parcelable for FeatureGroupInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_typed_array(p, self.features.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(FeatureGroupInfo { features: read_typed_array(p)? })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackageInfo {
    pub package_name: Option<String>,
    pub split_names: Option<Vec<String>>,
    pub version_code: i32,
    pub version_code_major: i32,
    pub version_name: Option<String>,
    pub base_revision_code: i32,
    pub split_revision_codes: Option<Vec<i32>>,
    pub shared_user_id: Option<String>,
    pub shared_user_label: i32,
    pub application_info: Option<ApplicationInfo>,
    pub first_install_time: i64,
    pub last_update_time: i64,
    pub gids: Option<Vec<i32>>,
    pub activities: Option<Vec<ActivityInfo>>,
    pub receivers: Option<Vec<ActivityInfo>>,
    pub services: Option<Vec<ServiceInfo>>,
    pub providers: Option<Vec<ProviderInfo>>,
    pub instrumentation: Option<Vec<InstrumentationInfo>>,
    pub permissions: Option<Vec<PermissionInfo>>,
    pub requested_permissions: Option<Vec<String>>,
    pub requested_permissions_flags: Option<Vec<i32>>,
    pub signatures: Option<Vec<Signature>>,
    pub config_preferences: Option<Vec<ConfigurationInfo>>,
    pub req_features: Option<Vec<FeatureInfo>>,
    pub feature_groups: Option<Vec<FeatureGroupInfo>>,
    pub attributions: Option<Vec<Attribution>>,
    pub install_location: i32,
    pub is_stub: bool,
    pub core_app: bool,
    pub required_for_all_users: bool,
    pub restricted_account_type: Option<String>,
    pub required_account_type: Option<String>,
    pub overlay_target: Option<String>,
    pub overlay_category: Option<String>,
    pub overlay_priority: i32,
    pub overlay_is_static: bool,
    pub compile_sdk_version: i32,
    pub compile_sdk_version_codename: Option<String>,
    pub signing_info: Option<SigningInfo>,
    pub is_apex: bool,
    pub is_active_apex: bool,
    pub archive_time_millis: i64,
    pub apex_package_name: Option<String>,
    pub is_app_metadata_verified: bool,
}

impl Default for PackageInfo {
    fn default() -> Self {
        PackageInfo {
            package_name: None,
            split_names: None,
            version_code: 0,
            version_code_major: 0,
            version_name: None,
            base_revision_code: 0,
            split_revision_codes: None,
            shared_user_id: None,
            shared_user_label: 0,
            application_info: None,
            first_install_time: 0,
            last_update_time: 0,
            gids: None,
            activities: None,
            receivers: None,
            services: None,
            providers: None,
            instrumentation: None,
            permissions: None,
            requested_permissions: None,
            requested_permissions_flags: None,
            signatures: None,
            config_preferences: None,
            req_features: None,
            feature_groups: None,
            attributions: None,
            install_location: INSTALL_LOCATION_INTERNAL_ONLY,
            is_stub: false,
            core_app: false,
            required_for_all_users: false,
            restricted_account_type: None,
            required_account_type: None,
            overlay_target: None,
            overlay_category: None,
            overlay_priority: 0,
            overlay_is_static: false,
            compile_sdk_version: 0,
            compile_sdk_version_codename: None,
            signing_info: None,
            is_apex: false,
            is_active_apex: false,
            archive_time_millis: 0,
            apex_package_name: None,
            is_app_metadata_verified: false,
        }
    }
}

impl PackageInfo {
    /// `getLongVersionCode()`.
    pub fn long_version_code(&self) -> i64 {
        ((self.version_code_major as i64) << 32) | (self.version_code as u32 as i64)
    }
    pub fn set_long_version_code(&mut self, v: i64) {
        self.version_code_major = (v >> 32) as i32;
        self.version_code = v as i32;
    }
}

impl Parcelable for PackageInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut sq = SquashWriter::new();
        p.write_string8(self.package_name.as_deref());
        write_s8_array(p, self.split_names.as_deref());
        p.write_i32(self.version_code);
        p.write_i32(self.version_code_major);
        p.write_string8(self.version_name.as_deref());
        p.write_i32(self.base_revision_code);
        write_int_array(p, self.split_revision_codes.as_deref());
        p.write_string8(self.shared_user_id.as_deref());
        p.write_i32(self.shared_user_label);
        match &self.application_info {
            Some(a) => {
                p.write_i32(1);
                sq.write_application_info(p, a);
            }
            None => p.write_i32(0),
        }
        p.write_i64(self.first_install_time);
        p.write_i64(self.last_update_time);
        write_int_array(p, self.gids.as_deref());
        write_array(p, self.activities.as_deref(), &mut sq, write_activity);
        write_array(p, self.receivers.as_deref(), &mut sq, write_activity);
        write_array(p, self.services.as_deref(), &mut sq, write_service);
        write_array(p, self.providers.as_deref(), &mut sq, write_provider);
        write_typed_array(p, self.instrumentation.as_deref());
        write_typed_array(p, self.permissions.as_deref());
        write_s8_array(p, self.requested_permissions.as_deref());
        write_int_array(p, self.requested_permissions_flags.as_deref());
        write_typed_array(p, self.signatures.as_deref());
        write_typed_array(p, self.config_preferences.as_deref());
        write_typed_array(p, self.req_features.as_deref());
        write_typed_array(p, self.feature_groups.as_deref());
        write_typed_array(p, self.attributions.as_deref());
        p.write_i32(self.install_location);
        p.write_i32(self.is_stub as i32);
        p.write_i32(self.core_app as i32);
        p.write_i32(self.required_for_all_users as i32);
        p.write_string8(self.restricted_account_type.as_deref());
        p.write_string8(self.required_account_type.as_deref());
        p.write_string8(self.overlay_target.as_deref());
        p.write_string8(self.overlay_category.as_deref());
        p.write_i32(self.overlay_priority);
        p.write_bool(self.overlay_is_static);
        p.write_i32(self.compile_sdk_version);
        p.write_string8(self.compile_sdk_version_codename.as_deref());
        write_has(p, self.signing_info.as_ref(), |s, p| s.write_to_parcel(p));
        p.write_bool(self.is_apex);
        p.write_bool(self.is_active_apex);
        p.write_i64(self.archive_time_millis);
        match &self.apex_package_name {
            Some(n) => {
                p.write_i32(1);
                p.write_string8(Some(n));
            }
            None => p.write_i32(0),
        }
        p.write_bool(self.is_app_metadata_verified);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let package_name = p.read_string8()?;
        let split_names = read_s8_array(p)?;
        let version_code = p.read_i32()?;
        let version_code_major = p.read_i32()?;
        let version_name = p.read_string8()?;
        let base_revision_code = p.read_i32()?;
        let split_revision_codes = read_int_array(p)?;
        let shared_user_id = p.read_string8()?;
        let shared_user_label = p.read_i32()?;
        let application_info = if p.read_i32()? != 0 { Some(ApplicationInfo::read(p)?) } else { None };
        Ok(PackageInfo {
            package_name,
            split_names,
            version_code,
            version_code_major,
            version_name,
            base_revision_code,
            split_revision_codes,
            shared_user_id,
            shared_user_label,
            application_info,
            first_install_time: p.read_i64()?,
            last_update_time: p.read_i64()?,
            gids: read_int_array(p)?,
            activities: read_typed_array(p)?,
            receivers: read_typed_array(p)?,
            services: read_typed_array(p)?,
            providers: read_typed_array(p)?,
            instrumentation: read_typed_array(p)?,
            permissions: read_typed_array(p)?,
            requested_permissions: read_s8_array(p)?,
            requested_permissions_flags: read_int_array(p)?,
            signatures: read_typed_array(p)?,
            config_preferences: read_typed_array(p)?,
            req_features: read_typed_array(p)?,
            feature_groups: read_typed_array(p)?,
            attributions: read_typed_array(p)?,
            install_location: p.read_i32()?,
            is_stub: p.read_i32()? != 0,
            core_app: p.read_i32()? != 0,
            required_for_all_users: p.read_i32()? != 0,
            restricted_account_type: p.read_string8()?,
            required_account_type: p.read_string8()?,
            overlay_target: p.read_string8()?,
            overlay_category: p.read_string8()?,
            overlay_priority: p.read_i32()?,
            overlay_is_static: p.read_bool()?,
            compile_sdk_version: p.read_i32()?,
            compile_sdk_version_codename: p.read_string8()?,
            signing_info: if p.read_i32()? != 0 { Some(SigningInfo::read_from_parcel(p)?) } else { None },
            is_apex: p.read_bool()?,
            is_active_apex: p.read_bool()?,
            archive_time_millis: p.read_i64()?,
            apex_package_name: if p.read_i32()? != 0 { p.read_string8()? } else { None },
            is_app_metadata_verified: p.read_bool()?,
        })
    }
}

impl rbabi_intent::NamedParcelable for PackageInfo {
    const CLASS_NAME: &'static str = classes::PACKAGE_INFO;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_app::ComponentInfo;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// An empty `PackageInfo` (all arrays null, no appinfo/signing): hand counted from PackageInfo.java:599-662.
    ///   packageName -1 | splitNames -1 | versionCode 0 | major 0 | versionName -1 | baseRev 0 | splitRev -1 | sharedUserId -1 |
    ///   label 0 | hasApp 0 | first (2) | last (2) | gids -1 | 6 typed arrays -1 | reqPerms -1 | reqPermFlags -1 |
    ///   5 typed arrays -1 | installLocation 1 | stub 0 | core 0 | reqAll 0 | 4 x String8 -1 | prio 0 | static 0 | compileSdk 0 |
    ///   codename -1 | hasSigning 0 | apex 0 | active 0 | archiveTime (2) | hasApexName 0 | verified 0
    #[test]
    fn empty_package_info_golden() {
        let mut p = Parcel::new();
        PackageInfo::default().write_to_parcel(&mut p);
        let mut e = vec![-1, -1, 0, 0, -1, 0, -1, -1, 0, 0, 0, 0, 0, 0, -1];
        e.extend([-1; 6]); // activities receivers services providers instrumentation permissions
        e.extend([-1, -1]); // requestedPermissions, flags
        e.extend([-1; 5]); // signatures configPreferences reqFeatures featureGroups attributions
        e.extend([1, 0, 0, 0]); // installLocation, isStub, coreApp, requiredForAllUsers
        e.extend([-1, -1, -1, -1]); // restricted/required account, overlay target/category
        e.extend([0, 0, 0, -1]); // overlayPriority, static, compileSdkVersion, codename
        e.extend([0, 0, 0, 0, 0, 0, 0]); // hasSigning, isApex, isActiveApex, archive(2), hasApexName, verified
        assert_eq!(words(&p), e);
        assert_eq!(e.len() * 4, p.data_size());
        p.rewind();
        assert_eq!(PackageInfo::read_from_parcel(&mut p).unwrap(), PackageInfo::default());
    }

    fn app(pkg: &str) -> ApplicationInfo {
        ApplicationInfo::minimal(pkg, &format!("/data/app/{pkg}/base.apk"), &format!("/data/user/0/{pkg}"), 10100, 35)
    }

    fn rich() -> PackageInfo {
        let a = app("org.example.app");
        let act = |n: &str| {
            let mut c = ComponentInfo::new(a.clone(), n);
            c.exported = true;
            c.enabled = true;
            ActivityInfo::new(c)
        };
        PackageInfo {
            package_name: Some("org.example.app".into()),
            split_names: Some(vec!["config.en".into()]),
            version_code: 7,
            version_code_major: 1,
            version_name: Some("1.7".into()),
            split_revision_codes: Some(vec![0]),
            shared_user_id: Some("org.example.uid".into()),
            application_info: Some(a.clone()),
            first_install_time: 1_700_000_000_000,
            last_update_time: 1_700_000_001_000,
            gids: Some(vec![3003, 1015]),
            activities: Some(vec![act("org.example.app.Main"), act("org.example.app.Second")]),
            receivers: Some(vec![act("org.example.app.Boot")]),
            services: Some(vec![ServiceInfo::new(ComponentInfo::new(a.clone(), "org.example.app.Svc"))]),
            providers: Some(vec![ProviderInfo::new(ComponentInfo::new(a.clone(), "org.example.app.Prov"), "org.example.auth")]),
            permissions: Some(vec![PermissionInfo::default()]),
            requested_permissions: Some(vec!["android.permission.INTERNET".into()]),
            requested_permissions_flags: Some(vec![3]),
            signatures: Some(vec![Signature(vec![1, 2, 3])]),
            config_preferences: Some(vec![ConfigurationInfo::default()]),
            req_features: Some(vec![FeatureInfo { name: Some("android.hardware.camera".into()), flags: 1, ..Default::default() }]),
            feature_groups: Some(vec![FeatureGroupInfo { features: None }]),
            attributions: Some(vec![Attribution { tag: "net".into(), label: 0x7f010001 }]),
            signing_info: Some(SigningInfo(crate::sign::SigningDetails::new(&[vec![9, 9, 9]], 3, None))),
            compile_sdk_version: 35,
            compile_sdk_version_codename: Some("15".into()),
            apex_package_name: Some("com.android.x".into()),
            is_app_metadata_verified: true,
            ..Default::default()
        }
    }

    #[test]
    fn rich_round_trip_and_squashing() {
        let pi = rich();
        let mut p = Parcel::new();
        pi.write_to_parcel(&mut p);
        let len = p.data_size();
        p.rewind();
        let back = PackageInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert_eq!(back, pi);
        assert_eq!(back.long_version_code(), (1i64 << 32) | 7);
        // squashed: much smaller than writing the ApplicationInfo five times in the components
        let mut unsq = Parcel::new();
        let mut a = Parcel::new();
        pi.application_info.as_ref().unwrap().write(&mut a);
        for _ in 0..5 {
            unsq.append_from(&a, 0, a.data_size()).unwrap();
        }
        assert!(len < unsq.data_size() + 600, "len {len} vs 5 bodies {}", unsq.data_size());
    }

    /// The back reference marker is `position after the marker - position of the first body` (Parcel.java:3045): for two
    /// activities written back to back, the second one's marker equals the start offset of the second activity.
    #[test]
    fn second_component_references_the_first_application_info() {
        let a = app("org.example.app");
        let act = ActivityInfo::new(ComponentInfo::new(a.clone(), "org.example.app.Main"));
        let mut item = Parcel::new();
        act.component.item.write(&mut item);
        let item_len = item.data_size();
        let mut sq = SquashWriter::new();
        let mut p = Parcel::new();
        write_activity(&mut p, &act, &mut sq);
        let second_start = p.data_size();
        write_activity(&mut p, &act, &mut sq);
        let w = words(&p);
        assert_eq!(w[item_len / 4], 0, "first body follows");
        assert_eq!(w[(second_start + item_len) / 4] as usize, second_start);
        // both read back equal through the stock reader
        p.rewind();
        assert_eq!(ActivityInfo::read(&mut p).unwrap(), act);
        assert_eq!(ActivityInfo::read(&mut p).unwrap(), act);
        assert_eq!(p.data_avail(), 0);
    }

    /// A small but real-looking `PackageInfo`, hand encoded from PackageInfo.java:599-662 (String8 values are
    /// `int length`, bytes, NUL, padded).
    #[test]
    fn small_package_info_golden() {
        let pi = PackageInfo {
            package_name: Some("a.b".into()),
            version_code: 5,
            version_name: Some("1.0".into()),
            gids: Some(vec![7]),
            requested_permissions: Some(vec!["p".into()]),
            requested_permissions_flags: Some(vec![3]),
            signatures: Some(vec![Signature(vec![1])]),
            ..Default::default()
        };
        let mut p = Parcel::new();
        pi.write_to_parcel(&mut p);
        let mut e = vec![3, 0x0062_2E61, -1, 5, 0, 3, 0x0030_2E31, 0, -1, -1, 0, 0, 0, 0, 0, 0, 1, 7];
        e.extend([-1; 6]); // activities .. permissions
        e.extend([1, 1, 0x70, 1, 3]); // requestedPermissions ["p"], flags [3]
        e.extend([1, 1, 1, 1]); // signatures: N, marker, byte[1], 0x01
        e.extend([-1; 4]); // configPreferences reqFeatures featureGroups attributions
        e.extend([1, 0, 0, 0]);
        e.extend([-1, -1, -1, -1, 0, 0, 0, -1]);
        e.extend([0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&p), e);
        p.rewind();
        assert_eq!(PackageInfo::read_from_parcel(&mut p).unwrap(), pi);
    }

    #[test]
    fn attribution_and_feature_group() {
        let mut p = Parcel::new();
        Attribution { tag: "t".into(), label: 5 }.write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![1, 0x0000_0074, 5]);
        let mut q = Parcel::new();
        FeatureGroupInfo { features: Some(vec![]) }.write_to_parcel(&mut q);
        assert_eq!(words(&q), vec![0]);
    }
}
