//! Conversions between the core's plain types and the wire types of `rbabi-perm`.
//!
//! Deliberately lossy in one direction: the core keeps no resource ids (labelRes, icon, descriptionRes...) for manifest
//! permissions, so the infos it produces carry `0` there and the readable label as `nonLocalizedLabel`.

use rbabi_app::PackageItemInfo;
use rbabi_intent::java_string_hash;
use rbabi_perm as w;
use rbabi_perm::appops::make_key;
use rbperm::appops as core_ops;
use rbperm::protection as p;

pub(crate) const USER_NULL: i32 = -10000;

pub(crate) fn item(name: &str, package: &str, label: Option<&str>) -> PackageItemInfo {
    PackageItemInfo {
        name: Some(name.to_string()),
        package_name: Some(package.to_string()),
        non_localized_label: label.map(str::to_string),
        show_user_icon: USER_NULL,
        ..Default::default()
    }
}

/// The resource ids of the declaring manifest on a `PackageItemInfo` (`labelRes`, `icon`, `logo`, `banner`).
fn item_res(mut it: PackageItemInfo, r: &rbperm::ItemResources) -> PackageItemInfo {
    it.label_res = r.label_res;
    it.icon = r.icon;
    it.logo = r.logo;
    it.banner = r.banner;
    it
}

pub(crate) fn permission_info(i: &p::PermissionInfo) -> w::PermissionInfo {
    let mut certs: Vec<String> = i.known_certs.iter().cloned().collect();
    certs.sort_by_key(|c| java_string_hash(c)); // ArraySet iteration order
    w::PermissionInfo {
        item: item_res(item(&i.name, &i.package_name, i.label.as_deref()), &i.res),
        description_res: i.res.description_res,
        protection_level: i.protection_level,
        flags: i.flags,
        group: i.group.clone(),
        background_permission: i.background_permission.clone(),
        known_certs: Some(certs),
        ..Default::default()
    }
}

pub(crate) fn permission_group_info(g: &p::PermissionGroupInfo) -> w::PermissionGroupInfo {
    w::PermissionGroupInfo {
        item: item_res(item(&g.name, &g.package_name, g.label.as_deref()), &g.res),
        description_res: g.res.description_res,
        request_res: g.res.request_res,
        request_detail_resource_id: g.res.request_detail_res,
        background_request_resource_id: g.res.background_request_res,
        background_request_detail_resource_id: g.res.background_request_detail_res,
        non_localized_description: g.description.clone(),
        flags: g.flags,
        priority: g.priority,
        ..Default::default()
    }
}

/// `addPermission(info)` -> the core's declaration. `labelRes != 0` counts as having a label (Java accepts either).
pub(crate) fn core_permission_info(i: &w::PermissionInfo) -> rbperm::PermissionInfo {
    let label = match (&i.item.non_localized_label, i.item.label_res) {
        (Some(l), _) => Some(l.clone()),
        (None, r) if r != 0 => Some(String::new()),
        _ => None,
    };
    rbperm::PermissionInfo {
        name: i.item.name.clone().unwrap_or_default(),
        package_name: i.item.package_name.clone().unwrap_or_default(),
        group: i.group.clone(),
        protection_level: p::fix_protection_level(i.protection_level),
        flags: i.flags,
        background_permission: i.background_permission.clone(),
        known_certs: i.known_certs.iter().flatten().cloned().collect(),
        label,
        res: rbperm::ItemResources {
            label_res: i.item.label_res,
            icon: i.item.icon,
            logo: i.item.logo,
            banner: i.item.banner,
            description_res: i.description_res,
            ..Default::default()
        },
    }
}

pub(crate) fn split_permission(s: &rbperm::sysconfig::SplitPermissionInfo) -> w::SplitPermissionInfoParcelable {
    w::SplitPermissionInfoParcelable {
        split_permission: s.split_permission.clone(),
        new_permissions: s.new_permissions.clone(),
        target_sdk: s.target_sdk,
    }
}

pub(crate) fn sync_noted(s: &core_ops::SyncNotedAppOp) -> w::SyncNotedAppOp {
    w::SyncNotedAppOp {
        op_mode: s.op_mode,
        op_code: s.op,
        attribution_tag: s.attribution_tag.clone(),
        package_name: Some(s.package_name.clone()),
    }
}

fn proxy(p: &core_ops::OpEventProxyInfo) -> w::OpEventProxyInfo {
    w::OpEventProxyInfo::new(p.uid, p.package_name.as_deref(), p.attribution_tag.as_deref())
}

fn events(m: &std::collections::BTreeMap<(i32, i32), core_ops::NoteOpEvent>) -> Option<Vec<(i64, w::NoteOpEvent)>> {
    if m.is_empty() {
        return None; // a never accessed / never rejected op has no LongSparseArray
    }
    Some(
        m.iter()
            .map(|((state, flags), e)| {
                (
                    make_key(*state, *flags),
                    w::NoteOpEvent { note_time: e.time as i64, duration: e.duration, proxy: e.proxy.as_ref().map(proxy) },
                )
            })
            .collect(),
    )
}

pub(crate) fn op_entry(e: &core_ops::OpEntry) -> w::OpEntry {
    w::OpEntry {
        op: e.op,
        mode: e.mode,
        attributed: e
            .attributed
            .iter()
            .map(|a| {
                (
                    a.tag.clone(),
                    w::AttributedOpEntry {
                        op: e.op,
                        running: a.is_running,
                        access_events: events(&a.accesses),
                        reject_events: events(&a.rejects),
                    },
                )
            })
            .collect(),
    }
}

pub(crate) fn package_ops(po: &core_ops::PackageOps) -> w::PackageOps {
    w::PackageOps { package_name: po.package_name.clone(), uid: po.uid, ops: po.ops.iter().map(op_entry).collect() }
}

pub(crate) fn async_noted(a: &core_ops::AsyncNotedAppOp) -> w::AsyncNotedAppOp {
    w::AsyncNotedAppOp {
        op_code: a.op,
        noting_uid: a.notting_uid,
        attribution_tag: a.attribution_tag.clone(),
        message: a.message.clone(),
        time: a.time as i64,
    }
}

/// `PackageTagsList` (wire: an empty tag list = every tag) -> the core's.
pub(crate) fn package_tags(l: &w::PackageTagsList) -> core_ops::PackageTagsList {
    let mut out = core_ops::PackageTagsList::default();
    for (pkg, tags) in &l.packages {
        if tags.is_empty() {
            out.add_package(pkg);
        } else {
            for t in tags {
                out.add(pkg, t.as_deref());
            }
        }
    }
    out
}

/// A package name argument: Java's `null` reads as the empty string through the lenient null policy.
pub(crate) fn opt(s: &str) -> Option<&str> {
    if s.is_empty() { None } else { Some(s) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_and_permission_carry_their_resource_ids_to_the_wire() {
        // the permission controller loads the group icon and the request strings by these ids (Icon.createWithResource(pkg, icon))
        let g = p::PermissionGroupInfo {
            name: "android.permission-group.CAMERA".into(),
            package_name: "android".into(),
            priority: 1100,
            flags: 1,
            res: rbperm::ItemResources { label_res: 1, icon: 2, logo: 3, banner: 4, description_res: 5, request_res: 6, request_detail_res: 7, background_request_res: 8, background_request_detail_res: 9 },
            ..Default::default()
        };
        let w = permission_group_info(&g);
        assert_eq!((w.item.label_res, w.item.icon, w.item.logo, w.item.banner), (1, 2, 3, 4));
        assert_eq!((w.description_res, w.request_res, w.request_detail_resource_id), (5, 6, 7));
        assert_eq!((w.background_request_resource_id, w.background_request_detail_resource_id, w.flags), (8, 9, 1));
        let mut i = p::PermissionInfo::new("android.permission.CAMERA", "android", 1);
        i.res = rbperm::ItemResources { label_res: 11, icon: 12, description_res: 13, ..Default::default() };
        let w = permission_info(&i);
        assert_eq!((w.item.label_res, w.item.icon, w.description_res), (11, 12, 13));
        // and back (addPermission of a dynamic permission)
        assert_eq!(core_permission_info(&w).res, i.res);
    }
}
