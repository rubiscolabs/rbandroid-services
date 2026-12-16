//! `PermissionInfo` and `PermissionGroupInfo`.
//!
//! `PermissionInfo.writeToParcel` (`PermissionInfo.java:~760-778`, reader `:~822-842`): `PackageItemInfo`, int
//! protectionLevel, int flags, String8 group, String8 backgroundPermission, int descriptionRes, int requestRes,
//! CharSequence nonLocalizedDescription (`TextUtils.writeToParcel`), `knownCerts` (`Parcelling.ForStringSet`:
//! int N / -1, String16 each), boolean requiresPurpose, int requiresPurposeTargetSdkVersion, `writeBundle(validPurposes)`.
//!
//! `PermissionGroupInfo.writeToParcel` (`PermissionGroupInfo.java`): `PackageItemInfo`, int descriptionRes,
//! requestRes, requestDetailResourceId, backgroundRequestResourceId, backgroundRequestDetailResourceId,
//! CharSequence nonLocalizedDescription, int flags, int priority.

use rbbinder::{PResult, Parcel, Parcelable};

use rbabi_app::appinfo::{read_string_set, write_string_set};
use rbabi_app::{PackageItemInfo, RawBundle};

use crate::util::*;

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionInfo {
    pub item: PackageItemInfo,
    pub protection_level: i32,
    pub flags: i32,
    pub group: Option<String>,
    pub background_permission: Option<String>,
    pub description_res: i32,
    pub request_res: i32,
    pub non_localized_description: Option<String>,
    pub known_certs: Option<Vec<Option<String>>>,
    pub requires_purpose: bool,
    pub requires_purpose_target_sdk_version: i32,
    /// `validPurposes` as the bundle Java writes (an empty bundle is `int32 0`).
    pub valid_purposes: RawBundle,
}

impl Default for PermissionInfo {
    fn default() -> Self {
        PermissionInfo {
            item: PackageItemInfo { show_user_icon: -10000, ..Default::default() },
            protection_level: 0,
            flags: 0,
            group: None,
            background_permission: None,
            description_res: 0,
            request_res: 0,
            non_localized_description: None,
            known_certs: None,
            requires_purpose: false,
            requires_purpose_target_sdk_version: 0,
            valid_purposes: RawBundle::empty(),
        }
    }
}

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
        write_string_set(p, self.known_certs.as_deref());
        p.write_bool(self.requires_purpose);
        p.write_i32(self.requires_purpose_target_sdk_version);
        RawBundle::write_nullable(Some(&self.valid_purposes), p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PermissionInfo {
            item: PackageItemInfo::read(p)?,
            protection_level: p.read_i32()?,
            flags: p.read_i32()?,
            group: p.read_string8()?,
            background_permission: p.read_string8()?,
            description_res: p.read_i32()?,
            request_res: p.read_i32()?,
            non_localized_description: read_char_sequence(p)?,
            known_certs: read_string_set(p)?,
            requires_purpose: p.read_bool()?,
            requires_purpose_target_sdk_version: p.read_i32()?,
            valid_purposes: RawBundle::read_nullable(p)?.unwrap_or_else(RawBundle::empty),
        })
    }
}

impl rbabi_intent::NamedParcelable for PermissionInfo {
    const CLASS_NAME: &'static str = classes::PERMISSION_INFO;
}

#[derive(Debug, Clone, PartialEq)]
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

impl Default for PermissionGroupInfo {
    fn default() -> Self {
        PermissionGroupInfo {
            item: PackageItemInfo { show_user_icon: -10000, ..Default::default() },
            description_res: 0,
            request_res: 0,
            request_detail_resource_id: 0,
            background_request_resource_id: 0,
            background_request_detail_resource_id: 0,
            non_localized_description: None,
            flags: 0,
            priority: 0,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A `PermissionInfo` without anything set: PackageItemInfo(10 words incl. markers) + the tail.
    #[test]
    fn permission_info_golden() {
        let mut pi = PermissionInfo::default();
        pi.item.name = Some("a.b.C".into());
        pi.item.package_name = Some("x.y".into());
        pi.protection_level = 1;
        pi.group = Some("g".into());
        let mut p = Parcel::new();
        pi.write_to_parcel(&mut p);
        let mut q = Parcel::new();
        pi.item.write(&mut q);
        let item_len = q.data_size();
        // tail: protectionLevel 1, flags 0, group String8("g") = len 1 + 'g\0' padded, bg null (-1), descRes 0, reqRes 0,
        // CharSequence (1, String8 null -1), knownCerts null (-1), requiresPurpose 0, target sdk 0, bundle 0
        let words: Vec<i32> = p.data()[item_len..].chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        assert_eq!(words, vec![1, 0, 1, 0x0000_0067, -1, 0, 0, 1, -1, -1, 0, 0, 0]);
        p.rewind();
        assert_eq!(PermissionInfo::read_from_parcel(&mut p).unwrap(), pi);
    }

    #[test]
    fn group_round_trip() {
        let mut g = PermissionGroupInfo::default();
        g.item.name = Some("android.permission-group.CAMERA".into());
        g.item.package_name = Some("android".into());
        g.priority = 980;
        g.non_localized_description = Some("cam".into());
        let mut p = Parcel::new();
        g.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(PermissionGroupInfo::read_from_parcel(&mut p).unwrap(), g);
        assert_eq!(p.data_avail(), 0);
    }
}
