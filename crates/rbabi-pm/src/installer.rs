//! `PackageInstaller.SessionParams`, `PackageInstaller.SessionInfo`, `InstallSourceInfo`.
//!
//! * `SessionParams.writeToParcel` (`PackageInstaller.java:4105-4149`), reader `SessionParams(Parcel)` (`:3196-3240`).
//!   Note `mPermissionStates` goes through `Parcel.writeMap` (`int N`, then `writeValue(key)`, `writeValue(value)`: type 0 +
//!   String16 and type 1 + int32), entries in `ArrayMap` order; `appIcon` is `writeParcelable(Bitmap)` and
//!   `dataLoaderParams` `writeParcelable(DataLoaderParamsParcel)`.
//! * `SessionInfo.writeToParcel` (`PackageInstaller.java:5023-5067`), reader `SessionInfo(Parcel)` (`:4367-4412`).
//! * `InstallSourceInfo.writeToParcel` (`InstallSourceInfo.java`): String16 initiatingPackageName,
//!   `writeParcelable(SigningInfo)`, String16 originating, String16 installing, String8 updateOwner, int packageSource.
//!
//! A non-null `appIcon` (a `Bitmap`: native layout with ashmem blobs) and a non-null `dataLoaderParams`
//! (incremental installs) are not decodable: reading one fails with `BAD_TYPE`; they are written as null.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use rbabi_intent::{PersistableBundle, Uri};

use crate::sign::SigningInfo;
use crate::util::*;

/// `SessionParams.MODE_*`.
pub const MODE_INVALID: i32 = -1;
pub const MODE_FULL_INSTALL: i32 = 1;
pub const MODE_INHERIT_EXISTING: i32 = 2;
/// `AppOpsManager.MODE_DEFAULT`.
pub const MODE_DEFAULT: i32 = 3;
/// `PackageManager.INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS`.
pub const INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS: i32 = 0x0040_0000;
/// `PackageManager.VERSION_CODE_HIGHEST`.
pub const VERSION_CODE_HIGHEST: i64 = -1;

const VAL_STRING: i32 = 0;
const VAL_INTEGER: i32 = 1;

fn write_uri_parcelable(p: &mut Parcel, u: Option<&Uri>) {
    match u {
        None => p.write_string16(None),
        Some(u) => {
            p.write_str16(u.class_name());
            u.write_to_parcel(p);
        }
    }
}

/// `readParcelable(null, Uri.class)`: the class name is one of the three `Uri` flavours.
fn read_uri_parcelable(p: &mut Parcel) -> PResult<Option<Uri>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(n) if matches!(n.as_str(), "android.net.Uri$StringUri" | "android.net.Uri$OpaqueUri" | "android.net.Uri$HierarchicalUri") => {
            Ok(Some(Uri::read_from_parcel(p)?))
        }
        Some(_) => Err(BAD_TYPE),
    }
}

/// `Parcel.writeMap(ArrayMap<String,Integer>)` in `ArrayMap` order (ascending `String.hashCode()`).
fn write_permission_states(p: &mut Parcel, v: &[(String, i32)]) {
    let mut sorted: Vec<&(String, i32)> = v.iter().collect();
    sorted.sort_by_key(|(k, _)| java_string_hash(k));
    p.write_i32(sorted.len() as i32);
    for (k, val) in sorted {
        p.write_i32(VAL_STRING);
        p.write_str16(k);
        p.write_i32(VAL_INTEGER);
        p.write_i32(*val);
    }
}

fn read_permission_states(p: &mut Parcel) -> PResult<Vec<(String, i32)>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(vec![]);
    }
    let n = rbabi_app::util::check_count(p, n, 16)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        if p.read_i32()? != VAL_STRING {
            return Err(BAD_TYPE);
        }
        let k = p.read_str16()?;
        if p.read_i32()? != VAL_INTEGER {
            return Err(BAD_TYPE);
        }
        out.push((k, p.read_i32()?));
    }
    Ok(out)
}

/// `PackageInstaller.SessionParams`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionParams {
    pub mode: i32,
    pub install_flags: i32,
    pub install_location: i32,
    pub install_reason: i32,
    pub install_scenario: i32,
    pub size_bytes: i64,
    pub app_package_name: Option<String>,
    pub app_label: Option<String>,
    pub originating_uri: Option<Uri>,
    pub originating_uid: i32,
    pub referrer_uri: Option<Uri>,
    pub abi_override: Option<String>,
    pub volume_uuid: Option<String>,
    pub permission_states: Vec<(String, i32)>,
    pub whitelisted_restricted_permissions: Option<Vec<String>>,
    pub auto_revoke_permissions_mode: i32,
    pub installer_package_name: Option<String>,
    pub is_multi_package: bool,
    pub is_staged: bool,
    pub force_queryable_override: bool,
    pub required_installed_version_code: i64,
    pub rollback_data_policy: i32,
    pub rollback_lifetime_millis: i64,
    pub rollback_impact_level: i32,
    pub require_user_action: i32,
    pub package_source: i32,
    pub application_enabled_setting_persistent: bool,
    pub development_install_flags: i32,
    pub unarchive_id: i32,
    pub dexopt_compiler_filter: Option<String>,
    pub force_verification: bool,
    pub is_auto_install_dependencies_enabled: bool,
    pub extension_params: Option<PersistableBundle>,
}

impl SessionParams {
    pub fn new(mode: i32) -> Self {
        SessionParams {
            mode,
            install_flags: INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS,
            install_location: 1,
            install_reason: 0,
            install_scenario: 0,
            size_bytes: -1,
            app_package_name: None,
            app_label: None,
            originating_uri: None,
            originating_uid: -1,
            referrer_uri: None,
            abi_override: None,
            volume_uuid: None,
            permission_states: vec![],
            whitelisted_restricted_permissions: None,
            auto_revoke_permissions_mode: MODE_DEFAULT,
            installer_package_name: None,
            is_multi_package: false,
            is_staged: false,
            force_queryable_override: false,
            required_installed_version_code: VERSION_CODE_HIGHEST,
            rollback_data_policy: 0,
            rollback_lifetime_millis: 0,
            rollback_impact_level: 0,
            require_user_action: 0,
            package_source: 0,
            application_enabled_setting_persistent: false,
            development_install_flags: 0,
            unarchive_id: -1,
            dexopt_compiler_filter: None,
            force_verification: false,
            is_auto_install_dependencies_enabled: true,
            extension_params: None,
        }
    }
}

impl Default for SessionParams {
    fn default() -> Self {
        SessionParams::new(MODE_INVALID)
    }
}

impl Parcelable for SessionParams {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.mode);
        p.write_i32(self.install_flags);
        p.write_i32(self.install_location);
        p.write_i32(self.install_reason);
        p.write_i32(self.install_scenario);
        p.write_i64(self.size_bytes);
        p.write_string16(self.app_package_name.as_deref());
        p.write_string16(None); // writeParcelable(appIcon = null)
        p.write_string16(self.app_label.as_deref());
        write_uri_parcelable(p, self.originating_uri.as_ref());
        p.write_i32(self.originating_uid);
        write_uri_parcelable(p, self.referrer_uri.as_ref());
        p.write_string16(self.abi_override.as_deref());
        p.write_string16(self.volume_uuid.as_deref());
        write_permission_states(p, &self.permission_states);
        write_s16_list(p, self.whitelisted_restricted_permissions.as_deref());
        p.write_i32(self.auto_revoke_permissions_mode);
        p.write_string16(self.installer_package_name.as_deref());
        p.write_bool(self.is_multi_package);
        p.write_bool(self.is_staged);
        p.write_bool(self.force_queryable_override);
        p.write_i64(self.required_installed_version_code);
        p.write_string16(None); // writeParcelable(dataLoaderParams = null)
        p.write_i32(self.rollback_data_policy);
        p.write_i64(self.rollback_lifetime_millis);
        p.write_i32(self.rollback_impact_level);
        p.write_i32(self.require_user_action);
        p.write_i32(self.package_source);
        p.write_bool(self.application_enabled_setting_persistent);
        p.write_i32(self.development_install_flags);
        p.write_i32(self.unarchive_id);
        p.write_string16(self.dexopt_compiler_filter.as_deref());
        p.write_bool(self.force_verification);
        p.write_bool(self.is_auto_install_dependencies_enabled);
        PersistableBundle::write_nullable(p, self.extension_params.as_ref());
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut s = SessionParams::new(p.read_i32()?);
        s.install_flags = p.read_i32()?;
        s.install_location = p.read_i32()?;
        s.install_reason = p.read_i32()?;
        s.install_scenario = p.read_i32()?;
        s.size_bytes = p.read_i64()?;
        s.app_package_name = p.read_string16()?;
        if p.read_string16()?.is_some() {
            return Err(BAD_TYPE); // a Bitmap app icon
        }
        s.app_label = p.read_string16()?;
        s.originating_uri = read_uri_parcelable(p)?;
        s.originating_uid = p.read_i32()?;
        s.referrer_uri = read_uri_parcelable(p)?;
        s.abi_override = p.read_string16()?;
        s.volume_uuid = p.read_string16()?;
        s.permission_states = read_permission_states(p)?;
        s.whitelisted_restricted_permissions = read_s16_list(p)?;
        s.auto_revoke_permissions_mode = p.read_i32()?;
        s.installer_package_name = p.read_string16()?;
        s.is_multi_package = p.read_bool()?;
        s.is_staged = p.read_bool()?;
        s.force_queryable_override = p.read_bool()?;
        s.required_installed_version_code = p.read_i64()?;
        if p.read_string16()?.is_some() {
            return Err(BAD_TYPE); // DataLoaderParamsParcel
        }
        s.rollback_data_policy = p.read_i32()?;
        s.rollback_lifetime_millis = p.read_i64()?;
        s.rollback_impact_level = p.read_i32()?;
        s.require_user_action = p.read_i32()?;
        s.package_source = p.read_i32()?;
        s.application_enabled_setting_persistent = p.read_bool()?;
        s.development_install_flags = p.read_i32()?;
        s.unarchive_id = p.read_i32()?;
        s.dexopt_compiler_filter = p.read_string16()?;
        s.force_verification = p.read_bool()?;
        s.is_auto_install_dependencies_enabled = p.read_bool()?;
        s.extension_params = PersistableBundle::read_nullable(p).map_err(|e| e.status)?;
        Ok(s)
    }
}

impl rbabi_intent::NamedParcelable for SessionParams {
    const CLASS_NAME: &'static str = classes::SESSION_PARAMS;
}

/// `PackageInstaller.SessionInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub session_id: i32,
    pub user_id: i32,
    pub installer_package_name: Option<String>,
    pub installer_attribution_tag: Option<String>,
    pub resolved_base_code_path: Option<String>,
    pub progress: f32,
    pub sealed: bool,
    pub active: bool,
    pub mode: i32,
    pub install_reason: i32,
    pub install_scenario: i32,
    pub size_bytes: i64,
    pub app_package_name: Option<String>,
    /// `appLabel.toString()`.
    pub app_label: Option<String>,
    pub install_location: i32,
    pub originating_uri: Option<Uri>,
    pub originating_uid: i32,
    pub referrer_uri: Option<Uri>,
    pub granted_runtime_permissions: Option<Vec<String>>,
    pub whitelisted_restricted_permissions: Option<Vec<String>>,
    pub auto_revoke_permissions_mode: i32,
    pub install_flags: i32,
    pub is_multi_package: bool,
    pub is_staged: bool,
    pub force_queryable: bool,
    pub parent_session_id: i32,
    pub child_session_ids: Vec<i32>,
    pub is_session_applied: bool,
    pub is_session_ready: bool,
    pub is_session_failed: bool,
    pub session_error_code: i32,
    pub session_error_message: Option<String>,
    pub is_committed: bool,
    pub is_preapproval_requested: bool,
    pub rollback_data_policy: i32,
    pub rollback_lifetime_millis: i64,
    pub rollback_impact_level: i32,
    pub created_millis: i64,
    pub require_user_action: i32,
    pub installer_uid: i32,
    pub package_source: i32,
    pub application_enabled_setting_persistent: bool,
    pub pending_user_action_reason: i32,
    pub is_auto_installing_dependencies_enabled: bool,
}

impl Default for SessionInfo {
    fn default() -> Self {
        SessionInfo {
            session_id: 0,
            user_id: 0,
            installer_package_name: None,
            installer_attribution_tag: None,
            resolved_base_code_path: None,
            progress: 0.0,
            sealed: false,
            active: false,
            mode: 0,
            install_reason: 0,
            install_scenario: 0,
            size_bytes: 0,
            app_package_name: None,
            app_label: None,
            install_location: 0,
            originating_uri: None,
            originating_uid: 0,
            referrer_uri: None,
            granted_runtime_permissions: None,
            whitelisted_restricted_permissions: None,
            auto_revoke_permissions_mode: MODE_DEFAULT,
            install_flags: 0,
            is_multi_package: false,
            is_staged: false,
            force_queryable: false,
            parent_session_id: -1,
            child_session_ids: vec![],
            is_session_applied: false,
            is_session_ready: false,
            is_session_failed: false,
            session_error_code: 0,
            session_error_message: None,
            is_committed: false,
            is_preapproval_requested: false,
            rollback_data_policy: 0,
            rollback_lifetime_millis: 0,
            rollback_impact_level: 0,
            created_millis: 0,
            require_user_action: 0,
            installer_uid: 0,
            package_source: 0,
            application_enabled_setting_persistent: false,
            pending_user_action_reason: 0,
            is_auto_installing_dependencies_enabled: false,
        }
    }
}

impl Parcelable for SessionInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.session_id);
        p.write_i32(self.user_id);
        p.write_string16(self.installer_package_name.as_deref());
        p.write_string16(self.installer_attribution_tag.as_deref());
        p.write_string16(self.resolved_base_code_path.as_deref());
        p.write_f32(self.progress);
        p.write_i32(self.sealed as i32);
        p.write_i32(self.active as i32);
        p.write_i32(self.mode);
        p.write_i32(self.install_reason);
        p.write_i32(self.install_scenario);
        p.write_i64(self.size_bytes);
        p.write_string16(self.app_package_name.as_deref());
        p.write_string16(None); // writeParcelable(appIcon = null)
        p.write_string16(self.app_label.as_deref());
        p.write_i32(self.install_location);
        write_uri_parcelable(p, self.originating_uri.as_ref());
        p.write_i32(self.originating_uid);
        write_uri_parcelable(p, self.referrer_uri.as_ref());
        write_s16_list(p, self.granted_runtime_permissions.as_deref()); // writeStringArray
        write_s16_list(p, self.whitelisted_restricted_permissions.as_deref());
        p.write_i32(self.auto_revoke_permissions_mode);
        p.write_i32(self.install_flags);
        p.write_bool(self.is_multi_package);
        p.write_bool(self.is_staged);
        p.write_bool(self.force_queryable);
        p.write_i32(self.parent_session_id);
        write_int_array(p, Some(&self.child_session_ids));
        p.write_bool(self.is_session_applied);
        p.write_bool(self.is_session_ready);
        p.write_bool(self.is_session_failed);
        p.write_i32(self.session_error_code);
        p.write_string16(self.session_error_message.as_deref());
        p.write_bool(self.is_committed);
        p.write_bool(self.is_preapproval_requested);
        p.write_i32(self.rollback_data_policy);
        p.write_i64(self.rollback_lifetime_millis);
        p.write_i32(self.rollback_impact_level);
        p.write_i64(self.created_millis);
        p.write_i32(self.require_user_action);
        p.write_i32(self.installer_uid);
        p.write_i32(self.package_source);
        p.write_bool(self.application_enabled_setting_persistent);
        p.write_i32(self.pending_user_action_reason);
        p.write_bool(self.is_auto_installing_dependencies_enabled);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut s = SessionInfo::default();
        s.session_id = p.read_i32()?;
        s.user_id = p.read_i32()?;
        s.installer_package_name = p.read_string16()?;
        s.installer_attribution_tag = p.read_string16()?;
        s.resolved_base_code_path = p.read_string16()?;
        s.progress = p.read_f32()?;
        s.sealed = p.read_i32()? != 0;
        s.active = p.read_i32()? != 0;
        s.mode = p.read_i32()?;
        s.install_reason = p.read_i32()?;
        s.install_scenario = p.read_i32()?;
        s.size_bytes = p.read_i64()?;
        s.app_package_name = p.read_string16()?;
        if p.read_string16()?.is_some() {
            return Err(BAD_TYPE);
        }
        s.app_label = p.read_string16()?;
        s.install_location = p.read_i32()?;
        s.originating_uri = read_uri_parcelable(p)?;
        s.originating_uid = p.read_i32()?;
        s.referrer_uri = read_uri_parcelable(p)?;
        s.granted_runtime_permissions = read_s16_list(p)?;
        s.whitelisted_restricted_permissions = read_s16_list(p)?;
        s.auto_revoke_permissions_mode = p.read_i32()?;
        s.install_flags = p.read_i32()?;
        s.is_multi_package = p.read_bool()?;
        s.is_staged = p.read_bool()?;
        s.force_queryable = p.read_bool()?;
        s.parent_session_id = p.read_i32()?;
        s.child_session_ids = read_int_array(p)?.unwrap_or_default();
        s.is_session_applied = p.read_bool()?;
        s.is_session_ready = p.read_bool()?;
        s.is_session_failed = p.read_bool()?;
        s.session_error_code = p.read_i32()?;
        s.session_error_message = p.read_string16()?;
        s.is_committed = p.read_bool()?;
        s.is_preapproval_requested = p.read_bool()?;
        s.rollback_data_policy = p.read_i32()?;
        s.rollback_lifetime_millis = p.read_i64()?;
        s.rollback_impact_level = p.read_i32()?;
        s.created_millis = p.read_i64()?;
        s.require_user_action = p.read_i32()?;
        s.installer_uid = p.read_i32()?;
        s.package_source = p.read_i32()?;
        s.application_enabled_setting_persistent = p.read_bool()?;
        s.pending_user_action_reason = p.read_i32()?;
        s.is_auto_installing_dependencies_enabled = p.read_bool()?;
        Ok(s)
    }
}

impl rbabi_intent::NamedParcelable for SessionInfo {
    const CLASS_NAME: &'static str = classes::SESSION_INFO;
}

/// `android.content.pm.InstallSourceInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallSourceInfo {
    pub initiating_package_name: Option<String>,
    pub initiating_package_signing_info: Option<SigningInfo>,
    pub originating_package_name: Option<String>,
    pub installing_package_name: Option<String>,
    pub update_owner_package_name: Option<String>,
    pub package_source: i32,
}

impl Parcelable for InstallSourceInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.initiating_package_name.as_deref());
        write_parcelable(p, classes::SIGNING_INFO, self.initiating_package_signing_info.as_ref());
        p.write_string16(self.originating_package_name.as_deref());
        p.write_string16(self.installing_package_name.as_deref());
        p.write_string8(self.update_owner_package_name.as_deref());
        p.write_i32(self.package_source);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InstallSourceInfo {
            initiating_package_name: p.read_string16()?,
            initiating_package_signing_info: read_parcelable(p, classes::SIGNING_INFO)?,
            originating_package_name: p.read_string16()?,
            installing_package_name: p.read_string16()?,
            update_owner_package_name: p.read_string8()?,
            package_source: p.read_i32()?,
        })
    }
}

impl rbabi_intent::NamedParcelable for InstallSourceInfo {
    const CLASS_NAME: &'static str = "android.content.pm.InstallSourceInfo";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// `new SessionParams(MODE_FULL_INSTALL)` written by Java (hand derived from `:4105-4149`):
    /// mode 1 | installFlags 0x400000 | location 1 | reason 0 | scenario 0 | size -1 (2) | appPackageName -1 | icon -1 |
    /// label -1 | origUri -1 | origUid -1 | referrer -1 | abi -1 | volume -1 | map N=0 | whitelist -1 | autoRevoke 3 |
    /// installer -1 | multi 0 | staged 0 | forceQ 0 | requiredVersion -1 (2) | dataLoader -1 | rbPolicy 0 | rbLifetime 0 (2) |
    /// rbImpact 0 | requireUserAction 0 | packageSource 0 | persistent 0 | devFlags 0 | unarchive -1 | dexopt -1 | forceVerif 0 |
    /// autoDeps 1 | extension -1
    #[test]
    fn session_params_golden() {
        let mut p = Parcel::new();
        SessionParams::new(MODE_FULL_INSTALL).write_to_parcel(&mut p);
        let mut expect = vec![1, 0x0040_0000, 1, 0, 0, -1, -1];
        expect.extend([-1, -1, -1, -1, -1, -1, -1, -1]); // pkg, icon, label, origUri, origUid, referrer, abi, volume
        expect.extend([0, -1, 3, -1, 0, 0, 0]); // map N, whitelist, autoRevoke, installer, multi, staged, forceQ
        expect.extend([-1, -1, -1]); // requiredVersion (2), dataLoader
        expect.extend([0, 0, 0, 0, 0, 0, 0, 0]); // rbPolicy, rbLifetime(2), rbImpact, reqUserAction, packageSource, persistent, devFlags
        expect.extend([-1, -1, 0, 1, -1]); // unarchive, dexopt, forceVerif, autoDeps, extension
        assert_eq!(words(&p), expect);
        p.rewind();
        assert_eq!(SessionParams::read_from_parcel(&mut p).unwrap(), SessionParams::new(MODE_FULL_INSTALL));
    }

    #[test]
    fn session_params_full_round_trip_with_permission_map_in_arraymap_order() {
        let mut s = SessionParams::new(MODE_INHERIT_EXISTING);
        s.app_package_name = Some("org.fdroid.fdroid".into());
        s.app_label = Some("F-Droid".into());
        s.originating_uri = Some(Uri::parse("https://f-droid.org/x"));
        s.referrer_uri = Some(Uri::parse("android-app://org.fdroid.fdroid"));
        s.originating_uid = 10042;
        s.permission_states = vec![("android.permission.CAMERA".into(), 1), ("android.permission.A".into(), 2), ("b".into(), 0)];
        s.whitelisted_restricted_permissions = Some(vec!["android.permission.SEND_SMS".into()]);
        s.installer_package_name = Some("org.fdroid.fdroid".into());
        s.required_installed_version_code = 77;
        s.require_user_action = 2;
        s.dexopt_compiler_filter = Some("speed".into());
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        p.rewind();
        let back = SessionParams::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        // the map is written in hash order: compare as sets
        let mut a = back.permission_states.clone();
        a.sort();
        let mut b = s.permission_states.clone();
        b.sort();
        assert_eq!(a, b);
        let mut back2 = back.clone();
        back2.permission_states = s.permission_states.clone();
        assert_eq!(back2, s);
        // hash order
        let hashes: Vec<i32> = back.permission_states.iter().map(|(k, _)| java_string_hash(k)).collect();
        let mut sorted = hashes.clone();
        sorted.sort();
        assert_eq!(hashes, sorted);
    }

    #[test]
    fn bitmap_icon_is_refused() {
        let mut p = Parcel::new();
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(0);
        p.write_i64(-1);
        p.write_string16(None);
        p.write_string16(Some("android.graphics.Bitmap"));
        p.rewind();
        assert_eq!(SessionParams::read_from_parcel(&mut p), Err(BAD_TYPE));
    }

    #[test]
    fn session_info_round_trip() {
        let s = SessionInfo {
            session_id: 1234,
            user_id: 0,
            installer_package_name: Some("org.fdroid.fdroid".into()),
            resolved_base_code_path: Some("/data/app/vmdl1234.tmp/base.apk".into()),
            progress: 0.5,
            sealed: true,
            active: true,
            mode: 1,
            size_bytes: 123456,
            app_package_name: Some("a.b".into()),
            app_label: Some("Label".into()),
            originating_uri: Some(Uri::parse("https://x.example/a")),
            granted_runtime_permissions: Some(vec!["p".into()]),
            child_session_ids: vec![1, 2],
            session_error_message: Some("oops".into()),
            created_millis: 1_700_000_000_000,
            installer_uid: 10042,
            is_auto_installing_dependencies_enabled: true,
            ..Default::default()
        };
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(SessionInfo::read_from_parcel(&mut p).unwrap(), s);
        assert_eq!(p.data_avail(), 0);
    }

    /// Hand derived: String16 null | writeParcelable(null) = String16 null | String16 null | String16 null | String8 null | int 0
    #[test]
    fn install_source_info_golden() {
        let mut p = Parcel::new();
        InstallSourceInfo::default().write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![-1, -1, -1, -1, -1, 0]);
        let i = InstallSourceInfo {
            initiating_package_name: Some("i".into()),
            initiating_package_signing_info: Some(SigningInfo(crate::sign::SigningDetails::unknown())),
            installing_package_name: Some("inst".into()),
            update_owner_package_name: Some("owner".into()),
            package_source: 2,
            ..Default::default()
        };
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(InstallSourceInfo::read_from_parcel(&mut p).unwrap(), i);
    }
}
