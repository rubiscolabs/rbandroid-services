//! The parcelables of `IPermissionManager`.
//!
//! Sources (android16-qpr2-release, `frameworks/base/core/java/`):
//! `android/content/pm/PackageItemInfo.java:460` (shared prefix, see `rbabi_app::PackageItemInfo`),
//! `android/content/pm/PermissionInfo.java:765,829`, `android/content/pm/PermissionGroupInfo.java:192,214`,
//! `android/content/pm/ValidPurposeInfo.java:77`, `android/content/pm/permission/SplitPermissionInfoParcelable.java:161`,
//! `android/permission/PermissionManager.java:2183` (`PermissionState`),
//! `android/permission/RuntimePermissionPresentationInfo.java:94` and
//! `android/content/pm/permission/RuntimePermissionPresentationInfo.java`.

use rbabi_app::util::{read_char_sequence, write_char_sequence};
use rbabi_app::PackageItemInfo;
use rbabi_intent::{Bundle, NamedParcelable};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::wire::*;

/// `android.content.pm.ValidPurposeInfo` (`@DataClass` genParcelable: `writeString(name)`, `writeInt(maxTargetSdkVersion)`,
/// ValidPurposeInfo.java:77). Only reachable as a value of `PermissionInfo.validPurposes`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValidPurposeInfo {
    pub name: String,
    pub max_target_sdk_version: i32,
}

impl Parcelable for ValidPurposeInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.name);
        p.write_i32(self.max_target_sdk_version);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ValidPurposeInfo { name: p.read_str16()?, max_target_sdk_version: p.read_i32()? })
    }
}
impl NamedParcelable for ValidPurposeInfo {
    const CLASS_NAME: &'static str = "android.content.pm.ValidPurposeInfo";
}

/// `android.content.pm.PermissionInfo` (PermissionInfo.java:765-778).
///
/// Wire: the `PackageItemInfo` prefix, `int protectionLevel`, `int flags`, `String8 group`,
/// `String8 backgroundPermission`, `int descriptionRes`, `int requestRes`, `CharSequence nonLocalizedDescription`,
/// `Set<String> knownCerts` (`ForStringSet.parcel`: int N, -1 null, N x String16; Parcelling.java:173),
/// `boolean requiresPurpose`, `int requiresPurposeTargetSdkVersion`, then `validPurposes` as a **Bundle**
/// (`writeValidPurposes`, :856: `writeBundle`, key -> `ValidPurposeInfo` as `VAL_PARCELABLE`; always written, an empty
/// map is the single int32 0). The flag `purpose_declaration_enabled` is off in the image but the fields are
/// written unconditionally.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PermissionInfo {
    pub item: PackageItemInfo,
    pub protection_level: i32,
    pub flags: i32,
    pub group: Option<String>,
    pub background_permission: Option<String>,
    pub description_res: i32,
    pub request_res: i32,
    pub non_localized_description: Option<String>,
    /// `Set<String> knownCerts` in iteration order (`None` = a null set, which Java reads as empty).
    pub known_certs: Option<Vec<String>>,
    pub requires_purpose: bool,
    pub requires_purpose_target_sdk_version: i32,
    /// `Map<String, ValidPurposeInfo> validPurposes` in bundle order.
    pub valid_purposes: Vec<(String, ValidPurposeInfo)>,
}

impl PermissionInfo {
    /// What `new PermissionInfo()` + `name`/`packageName`/`protectionLevel` give (`PackageItemInfo()` sets
    /// `showUserIcon = UserHandle.USER_NULL`, PackageItemInfo.java:188).
    pub fn new(name: &str, package_name: &str, protection_level: i32) -> Self {
        PermissionInfo {
            item: PackageItemInfo {
                name: Some(name.to_string()),
                package_name: Some(package_name.to_string()),
                show_user_icon: USER_NULL,
                ..Default::default()
            },
            protection_level,
            ..Default::default()
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.item.name.as_deref()
    }
}

/// `UserHandle.USER_NULL`.
pub const USER_NULL: i32 = -10000;

impl Parcelable for PermissionInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.item.write(p);
        p.write_i32(self.protection_level);
        p.write_i32(self.flags);
        p.write_string8(self.group.as_deref());
        p.write_string8(self.background_permission.as_deref());
        p.write_i32(self.description_res);
        p.write_i32(self.request_res);
        write_char_sequence(p, self.non_localized_description.as_deref());
        match &self.known_certs {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for s in v {
                    p.write_str16(s);
                }
            }
        }
        p.write_bool(self.requires_purpose);
        p.write_i32(self.requires_purpose_target_sdk_version);
        let mut b = Bundle::new();
        for (k, v) in &self.valid_purposes {
            // cannot fail: a ValidPurposeInfo holds no binder or fd
            b.put_parcelable(k.clone(), v).expect("ValidPurposeInfo encodes");
        }
        Bundle::write_nullable(p, Some(&b));
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let item = PackageItemInfo::read(p)?;
        let protection_level = p.read_i32()?;
        let flags = p.read_i32()?;
        let group = p.read_string8()?;
        let background_permission = p.read_string8()?;
        let description_res = p.read_i32()?;
        let request_res = p.read_i32()?;
        let non_localized_description = read_char_sequence(p)?;
        let n = p.read_i32()?;
        let known_certs = if n < 0 {
            None
        } else {
            let n = count(p, n, 4)?;
            let mut v = Vec::with_capacity(n.min(256));
            for _ in 0..n {
                v.push(p.read_str16()?);
            }
            Some(v)
        };
        let requires_purpose = p.read_bool()?;
        let requires_purpose_target_sdk_version = p.read_i32()?;
        let bundle = Bundle::read_nullable(p).map_err(|e| e.status)?.ok_or(BAD_VALUE)?;
        let mut valid_purposes = Vec::new();
        for k in bundle.keys() {
            if let Some(v) = bundle.get_parcelable_as::<ValidPurposeInfo>(&k) {
                valid_purposes.push((k, v));
            }
        }
        Ok(PermissionInfo {
            item,
            protection_level,
            flags,
            group,
            background_permission,
            description_res,
            request_res,
            non_localized_description,
            known_certs,
            requires_purpose,
            requires_purpose_target_sdk_version,
            valid_purposes,
        })
    }
}
impl NamedParcelable for PermissionInfo {
    const CLASS_NAME: &'static str = "android.content.pm.PermissionInfo";
}

/// `android.content.pm.PermissionGroupInfo` (PermissionGroupInfo.java:192-202, ctor :214).
///
/// Wire: the `PackageItemInfo` prefix, then `int descriptionRes`, `int requestRes`, `int requestDetailResourceId`,
/// `int backgroundRequestResourceId`, `int backgroundRequestDetailResourceId`, `CharSequence nonLocalizedDescription`,
/// `int flags`, `int priority`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PermissionGroupInfo {
    pub item: PackageItemInfo,
    pub description_res: i32,
    pub request_res: i32,
    pub request_detail_resource_id: i32,
    pub background_request_resource_id: i32,
    pub background_request_detail_resource_id: i32,
    pub non_localized_description: Option<String>,
    pub flags: i32,
    pub priority: i32,
}

impl PermissionGroupInfo {
    pub fn new(name: &str, package_name: &str) -> Self {
        PermissionGroupInfo {
            item: PackageItemInfo {
                name: Some(name.to_string()),
                package_name: Some(package_name.to_string()),
                show_user_icon: USER_NULL,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

impl Parcelable for PermissionGroupInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.item.write(p);
        p.write_i32(self.description_res);
        p.write_i32(self.request_res);
        p.write_i32(self.request_detail_resource_id);
        p.write_i32(self.background_request_resource_id);
        p.write_i32(self.background_request_detail_resource_id);
        write_char_sequence(p, self.non_localized_description.as_deref());
        p.write_i32(self.flags);
        p.write_i32(self.priority);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PermissionGroupInfo {
            item: PackageItemInfo::read(p)?,
            description_res: p.read_i32()?,
            request_res: p.read_i32()?,
            request_detail_resource_id: p.read_i32()?,
            background_request_resource_id: p.read_i32()?,
            background_request_detail_resource_id: p.read_i32()?,
            non_localized_description: read_char_sequence(p)?,
            flags: p.read_i32()?,
            priority: p.read_i32()?,
        })
    }
}
impl NamedParcelable for PermissionGroupInfo {
    const CLASS_NAME: &'static str = "android.content.pm.PermissionGroupInfo";
}

/// `android.content.pm.permission.SplitPermissionInfoParcelable` (SplitPermissionInfoParcelable.java:161, `@DataClass`).
/// `PermissionManager.SplitPermissionInfo` (PermissionManager.java:1450) is a wrapper of exactly this parcelable, so it
/// has no wire form of its own and this is its model too.
///
/// Wire: `writeString(splitPermission)`, `writeStringList(newPermissions)`, `writeInt(targetSdk)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitPermissionInfoParcelable {
    pub split_permission: String,
    pub new_permissions: Vec<String>,
    pub target_sdk: i32,
}

impl Parcelable for SplitPermissionInfoParcelable {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.split_permission);
        write_string_list(p, &self.new_permissions);
        p.write_i32(self.target_sdk);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(SplitPermissionInfoParcelable {
            split_permission: p.read_str16()?,
            new_permissions: read_string_list(p)?,
            target_sdk: p.read_i32()?,
        })
    }
}
impl NamedParcelable for SplitPermissionInfoParcelable {
    const CLASS_NAME: &'static str = "android.content.pm.permission.SplitPermissionInfoParcelable";
}

/// `android.permission.PermissionManager.PermissionState` (PermissionManager.java:2183):
/// `writeBoolean(granted)`, `writeInt(flags)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PermissionState {
    pub granted: bool,
    pub flags: i32,
}

impl Parcelable for PermissionState {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.granted);
        p.write_i32(self.flags);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PermissionState { granted: p.read_bool()?, flags: p.read_i32()? })
    }
}
impl NamedParcelable for PermissionState {
    const CLASS_NAME: &'static str = "android.permission.PermissionManager$PermissionState";
}

/// `android.permission.RuntimePermissionPresentationInfo` and its deprecated twin
/// `android.content.pm.permission.RuntimePermissionPresentationInfo` (same bytes; RuntimePermissionPresentationInfo.java:94):
/// `writeCharSequence(label)` (`TextUtils.writeToParcel`: int 1 + String8 for plain text), `writeInt(flags)`
/// where `FLAG_GRANTED = 1`, `FLAG_STANDARD = 2`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimePermissionPresentationInfo {
    pub label: String,
    pub granted: bool,
    pub standard: bool,
}

impl RuntimePermissionPresentationInfo {
    const FLAG_GRANTED: i32 = 1 << 0;
    const FLAG_STANDARD: i32 = 1 << 1;
}

impl Parcelable for RuntimePermissionPresentationInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_char_sequence(p, Some(&self.label));
        let mut f = 0;
        if self.granted {
            f |= Self::FLAG_GRANTED;
        }
        if self.standard {
            f |= Self::FLAG_STANDARD;
        }
        p.write_i32(f);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let label = read_char_sequence(p)?.ok_or(BAD_VALUE)?;
        let f = p.read_i32()?;
        Ok(RuntimePermissionPresentationInfo {
            label,
            granted: f & Self::FLAG_GRANTED != 0,
            standard: f & Self::FLAG_STANDARD != 0,
        })
    }
}
impl NamedParcelable for RuntimePermissionPresentationInfo {
    const CLASS_NAME: &'static str = "android.permission.RuntimePermissionPresentationInfo";
}
