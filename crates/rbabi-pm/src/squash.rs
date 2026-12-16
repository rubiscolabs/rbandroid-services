//! Writers of the component infos that share one `ApplicationInfo` through `Parcel.allowSquashing`
//! (`PackageInfo.writeToParcel`, `PackageInfo.java:599`): the first `ApplicationInfo` is written in full, equal
//! ones after it become a back reference (`Parcel.maybeWriteSquashed`, Parcel.java:2995). `rbabi-app` only
//! squashes inside `ProviderInfoList`, so the other components are re-implemented here from the same
//! source lines (`ComponentInfo.java:234`, `ActivityInfo.java:2286`, `ServiceInfo.java:726`, `ProviderInfo.java:156`).
//! Readers need nothing special: `ApplicationInfo::read` resolves back references.

use rbbinder::Parcel;
use rbbinder::parcelable::write_typed_list;

use rbabi_app::appinfo::write_string_set;
use rbabi_app::{ActivityInfo, ComponentInfo, ProviderInfo, ServiceInfo, SquashWriter};

pub fn write_component(p: &mut Parcel, c: &ComponentInfo, sq: &mut SquashWriter) {
    c.item.write(p);
    sq.write_application_info(p, &c.application_info);
    p.write_string8(c.process_name.as_deref());
    p.write_string8(c.split_name.as_deref());
    p.write_string8_array(c.attribution_tags.as_deref());
    p.write_i32(c.description_res);
    p.write_i32(c.enabled as i32);
    p.write_i32(c.exported as i32);
    p.write_i32(c.direct_boot_aware as i32);
}

pub fn write_activity(p: &mut Parcel, a: &ActivityInfo, sq: &mut SquashWriter) {
    write_component(p, &a.component, sq);
    p.write_i32(a.theme);
    p.write_i32(a.launch_mode);
    p.write_i32(a.document_launch_mode);
    p.write_string8(a.permission.as_deref());
    p.write_string8(a.task_affinity.as_deref());
    p.write_string8(a.target_activity.as_deref());
    p.write_string8(a.launch_token.as_deref());
    p.write_i32(a.flags);
    p.write_i32(a.private_flags);
    p.write_i32(a.screen_orientation);
    p.write_i32(a.config_changes);
    p.write_i32(a.soft_input_mode);
    p.write_i32(a.ui_options);
    p.write_string8(a.parent_activity_name.as_deref());
    p.write_i32(a.persistable_mode);
    p.write_i32(a.max_recents);
    p.write_i32(a.lock_task_launch_mode);
    match &a.window_layout {
        Some(w) => {
            p.write_i32(1);
            p.write_i32(w.width);
            p.write_f32(w.width_fraction);
            p.write_i32(w.height);
            p.write_f32(w.height_fraction);
            p.write_i32(w.gravity);
            p.write_i32(w.min_width);
            p.write_i32(w.min_height);
            p.write_string8(w.window_layout_affinity.as_deref());
        }
        None => p.write_i32(0),
    }
    p.write_i32(a.resize_mode);
    p.write_string8(a.requested_vr_component.as_deref());
    p.write_i32(a.rotation_animation);
    p.write_i32(a.color_mode);
    p.write_f32(a.max_aspect_ratio);
    p.write_f32(a.min_aspect_ratio);
    p.write_bool(a.supports_size_changes);
    write_string_set(p, a.known_activity_embedding_certs.as_deref());
    p.write_string8(a.required_display_category.as_deref());
    p.write_i32(a.require_content_uri_permission_from_caller);
}

pub fn write_service(p: &mut Parcel, s: &ServiceInfo, sq: &mut SquashWriter) {
    write_component(p, &s.component, sq);
    p.write_string8(s.permission.as_deref());
    p.write_i32(s.flags);
    p.write_i32(s.foreground_service_type);
}

pub fn write_provider(p: &mut Parcel, s: &ProviderInfo, sq: &mut SquashWriter) {
    write_component(p, &s.component, sq);
    p.write_string8(s.authority.as_deref());
    p.write_string8(s.read_permission.as_deref());
    p.write_string8(s.write_permission.as_deref());
    p.write_i32(s.grant_uri_permissions as i32);
    p.write_i32(s.force_uri_permissions as i32);
    write_typed_list(p, s.uri_permission_patterns.as_deref());
    write_typed_list(p, s.path_permissions.as_deref());
    p.write_i32(s.multiprocess as i32);
    p.write_i32(s.init_order);
    p.write_i32(s.flags);
    p.write_i32(s.is_syncable as i32);
}

/// `writeTypedArray` with a custom element writer.
pub fn write_array<T>(p: &mut Parcel, v: Option<&[T]>, sq: &mut SquashWriter, w: fn(&mut Parcel, &T, &mut SquashWriter)) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                p.write_i32(1);
                w(p, e, sq);
            }
        }
    }
}
