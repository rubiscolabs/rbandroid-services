//! The "long tail" fields of the infos: typed meta-data, window layout, aspect ratios, split dependencies,
//! configuration preferences, attributions, session URIs.

use rbpm::consts::*;
use rbpm::installer::*;
use rbpm::intent::*;
use rbpm::json::Json;
use rbpm::model::*;
use rbpm::testing::*;
use rbpm::{Caller, PmError};

const SYS: Caller = Caller { uid: 1000, pid: 0 };

#[test]
fn meta_data_values_are_typed_and_survive_json() {
    let md = vec![MetaData::new("s", "str"), MetaData::int("i", -5), MetaData::bool("b", true), MetaData::float("f", 1.5), MetaData::resource("r", 0x7f040001)];
    let mut p = PkgBuilder::new("com.meta").launcher_activity("com.meta.Main").build();
    p.application.meta_data = md.clone();
    p.activities[0].c.meta_data = md.clone();
    let back = ParsedPackage::from_json(&Json::parse(&p.to_json().to_compact()).unwrap());
    assert_eq!(back, p);
    assert_eq!(back.application.meta_data[2].value, MetaValue::Bool(true));
    assert_eq!(back.application.meta_data[3].value, MetaValue::Float(1.5));
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p);
    let ai = e.pm.get_application_info(SYS, "com.meta", GET_META_DATA, 0).unwrap();
    assert_eq!(ai.meta_data.unwrap(), md);
    let a = e.pm.get_activity_info(SYS, &ComponentName::new("com.meta", "com.meta.Main"), GET_META_DATA, 0).unwrap();
    assert_eq!(a.c.meta_data.unwrap()[1].value, MetaValue::Int(-5));
}

#[test]
fn activity_fields_reach_the_info() {
    let mut p = PkgBuilder::new("com.act").launcher_activity("com.act.Main").build();
    {
        let a = &mut p.activities[0];
        a.persistable_mode = 2;
        a.lock_task_launch_mode = 1;
        a.rotation_animation = 3;
        a.color_mode = 2;
        a.max_aspect_ratio = 2.4;
        a.min_aspect_ratio = 1.2;
        a.supports_size_changes = true;
        a.required_display_category = Some("cat".into());
        a.require_content_uri_permission_from_caller = 3;
        a.private_flags = 1;
        a.resize_mode = 1;
        a.window_layout = Some(WindowLayout { width: 300, width_fraction: -1.0, height: -1, height_fraction: 0.5, gravity: 0x35, min_width: 100, min_height: 120, window_layout_affinity: Some("aff".into()) });
    }
    let back = ParsedPackage::from_json(&Json::parse(&p.to_json().to_compact()).unwrap());
    assert_eq!(back, p);
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p);
    let a = e.pm.get_activity_info(SYS, &ComponentName::new("com.act", "com.act.Main"), 0, 0).unwrap();
    assert_eq!((a.persistable_mode, a.lock_task_launch_mode, a.rotation_animation, a.color_mode, a.resize_mode), (2, 1, 3, 2, 1));
    assert_eq!((a.max_aspect_ratio, a.min_aspect_ratio, a.supports_size_changes), (2.4, 1.2, true));
    assert_eq!(a.required_display_category.as_deref(), Some("cat"));
    assert_eq!((a.require_content_uri_permission_from_caller, a.private_flags), (3, 1));
    let w = a.window_layout.unwrap();
    assert_eq!((w.width, w.height_fraction, w.gravity, w.min_width, w.min_height), (300, 0.5, 0x35, 100, 120));
    assert_eq!(w.window_layout_affinity.as_deref(), Some("aff"));
}

#[test]
fn application_fields_reach_the_info() {
    let mut p = PkgBuilder::new("com.app").build();
    {
        let a = &mut p.application;
        a.class_loader_name = Some("dalvik.system.PathClassLoader".into());
        a.app_component_factory = Some("com.app.Factory".into());
        a.zygote_preload_name = Some("com.app.Preload".into());
        a.network_security_config_res = 0x7f0f0001;
        a.full_backup_content_res = 0x7f0f0002;
        a.data_extraction_rules_res = 0x7f0f0003;
        a.locale_config_res = 0x7f0f0004;
        a.gwp_asan_mode = 1;
        a.memtag_mode = 2;
        a.native_heap_zero_initialized = 1;
        a.request_raw_external_storage_access = Some(true);
        a.cross_profile = true;
        a.requires_smallest_width_dp = 600;
        a.round_icon = 0x7f020009;
    }
    p.compile_sdk_version = 35;
    p.compile_sdk_version_codename = Some("15".into());
    p.target_sandbox_version = 2;
    p.install_location = INSTALL_LOCATION_PREFER_EXTERNAL;
    let back = ParsedPackage::from_json(&Json::parse(&p.to_json().to_compact()).unwrap());
    assert_eq!(back, p);
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p);
    let a = e.pm.get_application_info(SYS, "com.app", 0, 0).unwrap();
    assert_eq!(a.class_loader_name.as_deref(), Some("dalvik.system.PathClassLoader"));
    assert_eq!((a.app_component_factory.as_deref(), a.zygote_preload_name.as_deref()), (Some("com.app.Factory"), Some("com.app.Preload")));
    assert_eq!((a.network_security_config_res, a.full_backup_content_res, a.data_extraction_rules_res, a.locale_config_res), (0x7f0f0001, 0x7f0f0002, 0x7f0f0003, 0x7f0f0004));
    assert_eq!((a.gwp_asan_mode, a.memtag_mode, a.native_heap_zero_initialized), (1, 2, 1));
    assert_eq!((a.request_raw_external_storage_access, a.cross_profile, a.requires_smallest_width_dp, a.round_icon), (Some(true), true, 600, 0x7f020009));
    assert_eq!((a.compile_sdk_version, a.compile_sdk_version_codename.as_deref(), a.target_sandbox_version, a.install_location), (35, Some("15"), 2, INSTALL_LOCATION_PREFER_EXTERNAL));
    let pi = e.pm.get_package_info(SYS, "com.app", 0, 0).unwrap();
    assert_eq!((pi.compile_sdk_version, pi.compile_sdk_version_codename.as_deref()), (35, Some("15")));
}

#[test]
fn split_dependencies_follow_split_dependency_loader() {
    let mut e = TestEnv::new();
    e.boot();
    let mut base = PkgBuilder::new("com.split").build();
    base.application.isolated_split_loading = true;
    let f1 = SplitBuilder::feature(&base, "f1", None).build();
    let f2 = SplitBuilder::feature(&base, "f2", Some("f1")).build();
    let c_base = SplitBuilder::config(&base, "config.en", None).build();
    let c_f1 = SplitBuilder::config(&base, "f1.config", Some("f1")).build();
    let mut f1 = f1;
    f1.class_loader_name = Some("dalvik.system.DelegateLastClassLoader".into());
    assert!(e.install_with(&base, &[c_base, c_f1, f1, f2], |_| {}).ok());
    let a = e.pm.get_application_info(SYS, "com.split", 0, 0).unwrap();
    // names sorted: config.en(1) f1(2) f1.config(3) f2(4)  -- the fake source sorts by file name
    let names = a.split_names.clone();
    let ix = |n: &str| names.iter().position(|x| x == n).unwrap() as i32 + 1;
    assert_eq!(a.split_dependencies[0], (0, vec![-1, ix("config.en")]));
    let dep = |k: i32| a.split_dependencies.iter().find(|(i, _)| *i == k).map(|(_, v)| v.clone());
    assert_eq!(dep(ix("f1")), Some(vec![0, ix("f1.config")]));
    assert_eq!(dep(ix("f2")), Some(vec![ix("f1")]));
    assert_eq!(a.split_class_loader_names[ix("f1") as usize - 1].as_deref(), Some("dalvik.system.DelegateLastClassLoader"));
    // without isolated split loading there are no dependencies
    let mut e = TestEnv::new();
    e.boot();
    let base = PkgBuilder::new("com.plain").build();
    assert!(e.install_with(&base, &[SplitBuilder::config(&base, "config.en", None).build()], |_| {}).ok());
    assert!(e.pm.get_application_info(SYS, "com.plain", 0, 0).unwrap().split_dependencies.is_empty());
}

#[test]
fn package_info_configurations_feature_groups_and_attributions() {
    let mut p = PkgBuilder::new("com.cfg").uses_feature("android.hardware.camera", true).build();
    p.config_preferences = vec![ConfigPreference { req_touch_screen: 3, req_keyboard_type: 2, req_navigation: 1, req_input_features: 3 }];
    p.feature_groups = vec![vec![UsesFeature { name: Some("android.hardware.nfc".into()), gl_es_version: 0, required: true }, UsesFeature { name: None, gl_es_version: 0x30002, required: true }]];
    p.attributions = vec![AttributionTag { tag: "audio".into(), label_res: 0x7f0a0010 }];
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p);
    let plain = e.pm.get_package_info(SYS, "com.cfg", 0, 0).unwrap();
    assert!(plain.config_preferences.is_none() && plain.feature_groups.is_none() && plain.attributions.is_none());
    let c = e.pm.get_package_info(SYS, "com.cfg", GET_CONFIGURATIONS, 0).unwrap();
    assert_eq!(c.config_preferences.unwrap()[0].req_touch_screen, 3);
    assert_eq!(c.feature_groups.unwrap()[0].len(), 2);
    assert!(c.req_features.is_some());
    assert!(c.attributions.is_none(), "only with GET_ATTRIBUTIONS");
    let at = e.pm.get_package_info(SYS, "com.cfg", GET_ATTRIBUTIONS_LONG, 0).unwrap();
    assert_eq!(at.attributions.unwrap()[0].tag, "audio");
    assert_eq!(ParsedPackage::from_json(&Json::parse(&p.to_json().to_compact()).unwrap()), p);
}

#[test]
fn session_uris_are_recorded_validated_and_persisted() {
    let mut e = TestEnv::new();
    e.boot();
    let id = e.pm.create_session(SYS, { let mut p = SessionParams::full(); p.originating_uri = Some("https://store.example/app".into()); p.referrer_uri = Some("https://ref.example/".into()); p.originating_uid = 10050; p }, Some("android"), 0).unwrap();
    let i = e.pm.get_session_info(SYS, id).unwrap();
    assert_eq!((i.originating_uri.as_deref(), i.referrer_uri.as_deref(), i.originating_uid), (Some("https://store.example/app"), Some("https://ref.example/"), 10050));
    e.reboot();
    e.boot();
    let i = e.pm.get_session_info(SYS, id).unwrap();
    assert_eq!((i.originating_uri.as_deref(), i.referrer_uri.as_deref(), i.originating_uid), (Some("https://store.example/app"), Some("https://ref.example/"), 10050));
    let long = "x".repeat(MAX_URI_LENGTH + 1);
    let mut p = SessionParams::full();
    p.originating_uri = Some(long.clone());
    assert_eq!(e.pm.create_session(SYS, p, Some("android"), 0), Err(PmError::IllegalArgument("Originating URI exceeds 2048 length limit".into())));
    let mut p = SessionParams::full();
    p.referrer_uri = Some(long);
    assert!(matches!(e.pm.create_session(SYS, p, Some("android"), 0), Err(PmError::IllegalArgument(m)) if m.starts_with("Referrer URI")));
}
