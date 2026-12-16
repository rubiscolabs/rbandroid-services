//! The small parcelables of the package manager interfaces.
//!
//! | class | source | wire |
//! |---|---|---|
//! | `ChangedPackages` | `ChangedPackages.java` (`writeToParcel`, `ChangedPackages(Parcel)`) | int sequenceNumber, `writeStringList(packageNames)` |
//! | `ModuleInfo` | `ModuleInfo.java` | CharSequence name, String16 packageName, boolean hidden, String16 apexModuleName, `writeStringList(apkInApexPackageNames)` |
//! | `InstantAppInfo` | `InstantAppInfo.java` | String16 packageName, CharSequence label, `writeStringArray` requested, `writeStringArray` granted, `writeParcelable(ApplicationInfo)` |
//! | `PackageManager.Property` | `PackageManager.java:343-620` | String16 name, int type, String16 packageName, String16 className, then bool/float/int/int/String16 by type |
//! | `PackageManager.ComponentEnabledSetting` | `PackageManager.java:612-790` | `writeByte(flags 1=package 2=component)` (an int32), [String16 package], [typed ComponentName], int state, int flags |
//! | `KeySet` | `KeySet.java` | one strong binder |
//! | `PackageStats` | `PackageStats.java` | String16 name, int user, 14 x long |
//! | `LauncherActivityInfoInternal` | `LauncherActivityInfoInternal.java` | typed ActivityInfo, typed IncrementalStatesInfo, typed UserHandle, boolean |
//! | `IncrementalStatesInfo` | `IncrementalStatesInfo.java` | boolean isLoading, float progress, long loadingCompletedTime |
//! | `SuspendDialogInfo` | `SuspendDialogInfo.java:340` | int iconRes, int titleRes, String16 title, int messageRes, String16 message, int neutralTextRes, String16 neutralText, int neutralAction |
//! | `StorageStats` | `app/usage/StorageStats.java:249` | String8 name, int user, int uid, 10 x long |
//! | `VerifierDeviceIdentity` | `VerifierDeviceIdentity.java` | one long |

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use rbabi_app::{ActivityInfo, ApplicationInfo};
use rbabi_intent::{ComponentName, UserHandle};

use crate::util::*;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangedPackages {
    pub sequence_number: i32,
    pub package_names: Option<Vec<String>>,
}

impl Parcelable for ChangedPackages {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.sequence_number);
        write_s16_list(p, self.package_names.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ChangedPackages { sequence_number: p.read_i32()?, package_names: read_s16_list(p)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleInfo {
    pub name: Option<String>,
    pub package_name: Option<String>,
    pub hidden: bool,
    pub apex_module_name: Option<String>,
    pub apk_in_apex_package_names: Option<Vec<String>>,
}

impl Parcelable for ModuleInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_char_sequence(p, self.name.as_deref());
        p.write_string16(self.package_name.as_deref());
        p.write_bool(self.hidden);
        p.write_string16(self.apex_module_name.as_deref());
        write_s16_list(p, self.apk_in_apex_package_names.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ModuleInfo {
            name: read_char_sequence(p)?,
            package_name: p.read_string16()?,
            hidden: p.read_bool()?,
            apex_module_name: p.read_string16()?,
            apk_in_apex_package_names: read_s16_list(p)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstantAppInfo {
    pub package_name: Option<String>,
    pub label: Option<String>,
    pub requested_permissions: Option<Vec<String>>,
    pub granted_permissions: Option<Vec<String>>,
    pub application_info: Option<ApplicationInfo>,
}

impl Parcelable for InstantAppInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.package_name.as_deref());
        write_char_sequence(p, self.label.as_deref());
        write_s16_list(p, self.requested_permissions.as_deref());
        write_s16_list(p, self.granted_permissions.as_deref());
        write_parcelable(p, classes::APPLICATION_INFO, self.application_info.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(InstantAppInfo {
            package_name: p.read_string16()?,
            label: read_char_sequence(p)?,
            requested_permissions: read_s16_list(p)?,
            granted_permissions: read_s16_list(p)?,
            application_info: read_parcelable(p, classes::APPLICATION_INFO)?,
        })
    }
}

impl rbabi_intent::NamedParcelable for InstantAppInfo {
    const CLASS_NAME: &'static str = classes::INSTANT_APP_INFO;
}

/// The value of a `PackageManager.Property` (`TYPE_BOOLEAN`=1, `TYPE_FLOAT`=2, `TYPE_INTEGER`=3, `TYPE_RESOURCE`=4, `TYPE_STRING`=5).
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    Boolean(bool),
    Float(f32),
    Integer(i32),
    Resource(i32),
    String(Option<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub package_name: String,
    pub class_name: Option<String>,
    pub value: PropertyValue,
}

impl Property {
    pub fn type_id(&self) -> i32 {
        match self.value {
            PropertyValue::Boolean(_) => 1,
            PropertyValue::Float(_) => 2,
            PropertyValue::Integer(_) => 3,
            PropertyValue::Resource(_) => 4,
            PropertyValue::String(_) => 5,
        }
    }
}

impl Parcelable for Property {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.name);
        p.write_i32(self.type_id());
        p.write_str16(&self.package_name);
        p.write_string16(self.class_name.as_deref());
        match &self.value {
            PropertyValue::Boolean(b) => p.write_bool(*b),
            PropertyValue::Float(f) => p.write_f32(*f),
            PropertyValue::Integer(i) | PropertyValue::Resource(i) => p.write_i32(*i),
            PropertyValue::String(s) => p.write_string16(s.as_deref()),
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let name = p.read_str16()?;
        let ty = p.read_i32()?;
        let package_name = p.read_str16()?;
        let class_name = p.read_string16()?;
        let value = match ty {
            1 => PropertyValue::Boolean(p.read_bool()?),
            2 => PropertyValue::Float(p.read_f32()?),
            3 => PropertyValue::Integer(p.read_i32()?),
            4 => PropertyValue::Resource(p.read_i32()?),
            5 => PropertyValue::String(p.read_string16()?),
            _ => return Err(BAD_VALUE), // the Java creator returns null
        };
        Ok(Property { name, package_name, class_name, value })
    }
}

impl rbabi_intent::NamedParcelable for Property {
    const CLASS_NAME: &'static str = classes::PROPERTY;
}

/// `PackageManager.ComponentEnabledSetting`: either a whole package or one component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentEnabledSetting {
    pub package_name: Option<String>,
    pub component_name: Option<ComponentName>,
    pub enabled_state: i32,
    pub enabled_flags: i32,
}

impl Parcelable for ComponentEnabledSetting {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut flg = 0;
        if self.package_name.is_some() {
            flg |= 1;
        }
        if self.component_name.is_some() {
            flg |= 2;
        }
        p.write_i32(flg); // writeByte(byte) = writeInt
        if let Some(n) = &self.package_name {
            p.write_str16(n);
        }
        if let Some(c) = &self.component_name {
            p.write_i32(1);
            c.write_to_parcel(p);
        }
        p.write_i32(self.enabled_state);
        p.write_i32(self.enabled_flags);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = p.read_i32()? as i8;
        let package_name = if flg & 1 != 0 { Some(p.read_str16()?) } else { None };
        let component_name = if flg & 2 != 0 { read_typed_object::<ComponentName>(p)? } else { None };
        Ok(ComponentEnabledSetting { package_name, component_name, enabled_state: p.read_i32()?, enabled_flags: p.read_i32()? })
    }
}

/// `android.content.pm.KeySet`: just the token binder (unsupported by rbpm; here for completeness).
#[derive(Debug, Clone, Default)]
pub struct KeySet {
    pub token: Option<SpIBinder>,
}

impl PartialEq for KeySet {
    fn eq(&self, o: &Self) -> bool {
        match (&self.token, &o.token) {
            (None, None) => true,
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

impl Parcelable for KeySet {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_strong_binder(self.token.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(KeySet { token: p.read_strong_binder()? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageStats {
    pub package_name: Option<String>,
    pub user_handle: i32,
    pub code_size: i64,
    pub data_size: i64,
    pub cache_size: i64,
    pub apk_size: i64,
    pub lib_size: i64,
    pub dm_size: i64,
    pub dexopt_size: i64,
    pub cur_prof_size: i64,
    pub ref_prof_size: i64,
    pub external_code_size: i64,
    pub external_data_size: i64,
    pub external_cache_size: i64,
    pub external_media_size: i64,
    pub external_obb_size: i64,
}

impl Parcelable for PackageStats {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.package_name.as_deref());
        p.write_i32(self.user_handle);
        for v in self.sizes() {
            p.write_i64(v);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut s = PackageStats { package_name: p.read_string16()?, user_handle: p.read_i32()?, ..Default::default() };
        let mut v = [0i64; 14];
        for x in v.iter_mut() {
            *x = p.read_i64()?;
        }
        s.set_sizes(v);
        Ok(s)
    }
}

impl PackageStats {
    fn sizes(&self) -> [i64; 14] {
        [
            self.code_size,
            self.data_size,
            self.cache_size,
            self.apk_size,
            self.lib_size,
            self.dm_size,
            self.dexopt_size,
            self.cur_prof_size,
            self.ref_prof_size,
            self.external_code_size,
            self.external_data_size,
            self.external_cache_size,
            self.external_media_size,
            self.external_obb_size,
        ]
    }
    fn set_sizes(&mut self, v: [i64; 14]) {
        self.code_size = v[0];
        self.data_size = v[1];
        self.cache_size = v[2];
        self.apk_size = v[3];
        self.lib_size = v[4];
        self.dm_size = v[5];
        self.dexopt_size = v[6];
        self.cur_prof_size = v[7];
        self.ref_prof_size = v[8];
        self.external_code_size = v[9];
        self.external_data_size = v[10];
        self.external_cache_size = v[11];
        self.external_media_size = v[12];
        self.external_obb_size = v[13];
    }
}

/// `android.app.usage.StorageStats` (`app/usage/StorageStats.java:249`, ctor `:227`; the result of `IStorageStatsManager.queryStatsForPackage`):
/// String8 packageName, int userHandle, int uid, then 10 x int64 (code, data, cache, dexopt, refProf, curProf, apk, lib, dm, externalCache).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageStats {
    pub package_name: Option<String>,
    pub user_handle: i32,
    pub uid: i32,
    pub code_bytes: i64,
    pub data_bytes: i64,
    pub cache_bytes: i64,
    pub dexopt_bytes: i64,
    pub ref_prof_bytes: i64,
    pub cur_prof_bytes: i64,
    pub apk_bytes: i64,
    pub lib_bytes: i64,
    pub dm_bytes: i64,
    pub external_cache_bytes: i64,
}

impl Parcelable for StorageStats {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string8(self.package_name.as_deref());
        p.write_i32(self.user_handle);
        p.write_i32(self.uid);
        for v in [
            self.code_bytes,
            self.data_bytes,
            self.cache_bytes,
            self.dexopt_bytes,
            self.ref_prof_bytes,
            self.cur_prof_bytes,
            self.apk_bytes,
            self.lib_bytes,
            self.dm_bytes,
            self.external_cache_bytes,
        ] {
            p.write_i64(v);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(StorageStats {
            package_name: p.read_string8()?,
            user_handle: p.read_i32()?,
            uid: p.read_i32()?,
            code_bytes: p.read_i64()?,
            data_bytes: p.read_i64()?,
            cache_bytes: p.read_i64()?,
            dexopt_bytes: p.read_i64()?,
            ref_prof_bytes: p.read_i64()?,
            cur_prof_bytes: p.read_i64()?,
            apk_bytes: p.read_i64()?,
            lib_bytes: p.read_i64()?,
            dm_bytes: p.read_i64()?,
            external_cache_bytes: p.read_i64()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct IncrementalStatesInfo {
    pub is_loading: bool,
    pub progress: f32,
    pub loading_completed_time: i64,
}

impl Parcelable for IncrementalStatesInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.is_loading);
        p.write_f32(self.progress);
        p.write_i64(self.loading_completed_time);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(IncrementalStatesInfo { is_loading: p.read_bool()?, progress: p.read_f32()?, loading_completed_time: p.read_i64()? })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LauncherActivityInfoInternal {
    pub activity_info: ActivityInfo,
    pub incremental_states_info: IncrementalStatesInfo,
    pub user: UserHandle,
    pub supports_multi_instance: bool,
}

impl Parcelable for LauncherActivityInfoInternal {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_typed_object(p, Some(&self.activity_info));
        write_typed_object(p, Some(&self.incremental_states_info));
        write_typed_object(p, Some(&self.user));
        p.write_bool(self.supports_multi_instance);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(LauncherActivityInfoInternal {
            activity_info: read_typed_object(p)?.ok_or(UNEXPECTED_NULL)?,
            incremental_states_info: read_typed_object(p)?.ok_or(UNEXPECTED_NULL)?,
            user: read_typed_object(p)?.ok_or(UNEXPECTED_NULL)?,
            supports_multi_instance: p.read_bool()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SuspendDialogInfo {
    pub icon_res_id: i32,
    pub title_res_id: i32,
    pub title: Option<String>,
    pub dialog_message_res_id: i32,
    pub dialog_message: Option<String>,
    pub neutral_button_text_res_id: i32,
    pub neutral_button_text: Option<String>,
    pub neutral_button_action: i32,
}

impl Parcelable for SuspendDialogInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.icon_res_id);
        p.write_i32(self.title_res_id);
        p.write_string16(self.title.as_deref());
        p.write_i32(self.dialog_message_res_id);
        p.write_string16(self.dialog_message.as_deref());
        p.write_i32(self.neutral_button_text_res_id);
        p.write_string16(self.neutral_button_text.as_deref());
        p.write_i32(self.neutral_button_action);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(SuspendDialogInfo {
            icon_res_id: p.read_i32()?,
            title_res_id: p.read_i32()?,
            title: p.read_string16()?,
            dialog_message_res_id: p.read_i32()?,
            dialog_message: p.read_string16()?,
            neutral_button_text_res_id: p.read_i32()?,
            neutral_button_text: p.read_string16()?,
            neutral_button_action: p.read_i32()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VerifierDeviceIdentity {
    pub identity: i64,
}

impl Parcelable for VerifierDeviceIdentity {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.identity);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(VerifierDeviceIdentity { identity: p.read_i64()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_app::ComponentInfo;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }
    fn rt<T: Parcelable + PartialEq + std::fmt::Debug>(v: T) -> Parcel {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        let mut q = Parcel::from_bytes(p.data().to_vec());
        assert_eq!(T::read_from_parcel(&mut q).unwrap(), v);
        assert_eq!(q.data_avail(), 0);
        p
    }

    #[test]
    fn changed_packages_golden() {
        let p = rt(ChangedPackages { sequence_number: 5, package_names: Some(vec!["a".into()]) });
        // seq 5 | N 1 | String16 "a": len 1, 'a' NUL padded (UTF-16: 61 00 00 00)
        assert_eq!(words(&p), vec![5, 1, 1, 0x61]);
        rt(ChangedPackages { sequence_number: 1, package_names: None });
    }

    #[test]
    fn module_and_instant_app_info() {
        rt(ModuleInfo {
            name: Some("Conscrypt".into()),
            package_name: Some("com.android.conscrypt".into()),
            hidden: false,
            apex_module_name: Some("com.android.conscrypt".into()),
            apk_in_apex_package_names: Some(vec![]),
        });
        let a = ApplicationInfo::minimal("a.b", "/x/base.apk", "/data/user/0/a.b", 10001, 30);
        rt(InstantAppInfo {
            package_name: Some("a.b".into()),
            label: Some("L".into()),
            requested_permissions: Some(vec!["p".into()]),
            granted_permissions: None,
            application_info: Some(a),
        });
    }

    #[test]
    fn property_variants() {
        for v in [
            PropertyValue::Boolean(true),
            PropertyValue::Float(1.5),
            PropertyValue::Integer(-7),
            PropertyValue::Resource(0x7f010000),
            PropertyValue::String(Some("s".into())),
            PropertyValue::String(None),
        ] {
            rt(Property { name: "n".into(), package_name: "a.b".into(), class_name: Some("a.b.C".into()), value: v });
        }
        // type id 3, int value
        let p = rt(Property { name: "n".into(), package_name: "a".into(), class_name: None, value: PropertyValue::Integer(9) });
        // name(len1,'n'), type 3, pkg(len1,'a'), class -1, value 9
        assert_eq!(words(&p), vec![1, 0x6e, 3, 1, 0x61, -1, 9]);
    }

    /// Byte flags are written as an int: package only = 1; component only = 2 + typed ComponentName.
    #[test]
    fn component_enabled_setting() {
        let p = rt(ComponentEnabledSetting { package_name: Some("a".into()), component_name: None, enabled_state: 2, enabled_flags: 1 });
        assert_eq!(words(&p), vec![1, 1, 0x61, 2, 1]);
        let p = rt(ComponentEnabledSetting {
            package_name: None,
            component_name: Some(ComponentName::new("a", "b")),
            enabled_state: 0,
            enabled_flags: 0,
        });
        assert_eq!(words(&p)[..2], [2, 1]);
    }

    #[test]
    fn stats_launcher_and_friends() {
        rt(PackageStats { package_name: Some("a.b".into()), user_handle: 0, code_size: 1, data_size: 2, external_obb_size: 14, ..Default::default() });
        let a = ApplicationInfo::minimal("a.b", "/x/base.apk", "/data/user/0/a.b", 10001, 30);
        rt(LauncherActivityInfoInternal {
            activity_info: ActivityInfo::new(ComponentInfo::new(a, "a.b.Main")),
            incremental_states_info: IncrementalStatesInfo::default(),
            user: UserHandle(0),
            supports_multi_instance: true,
        });
        rt(SuspendDialogInfo { title: Some("t".into()), neutral_button_action: 1, ..Default::default() });
        rt(VerifierDeviceIdentity { identity: 0x1122334455667788 });
        let p = rt(StorageStats { package_name: Some("a".into()), uid: 10001, code_bytes: 5, external_cache_bytes: 9, ..Default::default() });
        assert_eq!(p.data_size(), 8 /* String8 "a" */ + 4 + 4 + 10 * 8, "{}", p.data_size());
        assert_eq!(KeySet::default(), KeySet::default());
    }
}
