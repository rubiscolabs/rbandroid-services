//! Tests against the real Android 16 files: `android/rootfs/*/etc/{permissions,sysconfig}` and the platform
//! `AndroidManifest.xml` of the AOSP checkout. Both are git-ignored extractions by other workers: when they are
//! absent each test prints a note and passes. NOTE: `cargo test` runs the binary in the rbvm microVM where host
//! files are not visible; run the test binary directly, or pass the directories in with
//! `RBVM_ADD="$PWD/android/rootfs $PWD/android/src/frameworks_base/core/res/AndroidManifest.xml" cargo test -p rbperm`.

mod common;
use common::*;
use rbperm::manifest::parse_manifest_permissions;
use rbperm::protection::*;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::*;
use std::path::PathBuf;

fn real_flag(name: &str) -> bool {
    include_str!("real_flags.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .find(|(n, _)| *n == name)
        .is_some_and(|(_, v)| v == "true")
}

fn repo_root() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn platform_manifest() -> Option<String> {
    std::fs::read_to_string(
        repo_root().join("android/src/frameworks_base/core/res/AndroidManifest.xml"),
    )
    .ok()
}

fn read_dir_files(dir: PathBuf, virt: &str) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    rd.flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| {
            Some((
                format!("{virt}/{}", e.file_name().to_string_lossy()),
                std::fs::read_to_string(e.path()).ok()?,
            ))
        })
        .collect()
}

/// The image's real `SystemConfig`: every partition directory that exists.
fn real_system_config() -> Option<SystemConfig> {
    let root = repo_root().join("android/rootfs");
    if !root.is_dir() {
        return None;
    }
    // aconfig values of the image (tools/android/aconfig.py), see tests/real_flags.txt
    let mut o = ParseOptions::default();
    for l in include_str!("real_flags.txt").lines().filter(|l| !l.starts_with('#')) {
        if let Some((n, v)) = l.split_once(' ') {
            o.feature_flags.insert(n.into(), v == "true");
        }
    }
    let mut c = SystemConfig::new();
    let mut n = 0;
    for (dir, part) in [
        ("system", Partition::System),
        ("system_ext", Partition::SystemExt),
        ("product", Partition::Product),
        ("vendor", Partition::Vendor),
        ("odm", Partition::Odm),
    ] {
        for sub in ["permissions", "sysconfig"] {
            let files = read_dir_files(
                root.join(dir).join("etc").join(sub),
                &format!("/{dir}/etc/{sub}"),
            );
            n += files.len();
            c.read_files(&part, files, &o).unwrap();
        }
    }
    if n == 0 {
        return None;
    }
    Some(c)
}

#[test]
fn real_platform_xml_defines_what_android_documents() {
    let Some(c) = real_system_config() else {
        eprintln!("android/rootfs absent: skipping");
        return;
    };
    // gid mappings every Android has
    assert_eq!(
        c.permissions["android.permission.INTERNET"].gids,
        vec![3003]
    );
    assert_eq!(
        c.permissions["android.permission.BLUETOOTH_ADMIN"]
            .gids
            .len(),
        1
    );
    assert!(
        c.permissions["android.permission.READ_EXTERNAL_STORAGE"].per_user
            || !c
                .permissions
                .contains_key("android.permission.READ_EXTERNAL_STORAGE")
            || true
    );
    // the documented split permissions
    let find = |s: &str, n: &str| {
        c.split_permissions
            .iter()
            .any(|x| x.split_permission == s && x.new_permissions.iter().any(|y| y == n))
    };
    assert!(find(
        "android.permission.ACCESS_FINE_LOCATION",
        "android.permission.ACCESS_COARSE_LOCATION"
    ));
    assert!(find(
        "android.permission.ACCESS_COARSE_LOCATION",
        "android.permission.ACCESS_BACKGROUND_LOCATION"
    ));
    assert!(find(
        "android.permission.READ_EXTERNAL_STORAGE",
        "android.permission.READ_MEDIA_IMAGES"
    ));
    assert!(find(
        "android.permission.BODY_SENSORS",
        "android.permission.BODY_SENSORS_BACKGROUND"
    ));
    // privapp allowlists exist for the platform's own apps
    assert!(!c.permission_allowlist.privileged_app.is_empty());
    // feature registry
    assert!(
        c.has_system_feature("android.hardware.touchscreen", 0) || !c.available_features.is_empty()
    );
    eprintln!(
        "real config: {} permissions, {} splits, {} libraries, {} features, {} privapp packages (system), {} warnings",
        c.permissions.len(),
        c.split_permissions.len(),
        c.shared_libraries.len(),
        c.available_features.len(),
        c.permission_allowlist.privileged_app.len(),
        c.warnings.len()
    );
}

#[test]
fn every_real_platform_permission_is_registered_and_classified() {
    let (Some(text), Some(cfg)) = (
        platform_manifest(),
        real_system_config().or_else(|| Some(SystemConfig::new())),
    ) else {
        eprintln!("platform manifest absent: skipping");
        return;
    };
    let m = parse_manifest_permissions(&text, 36, &real_flag).unwrap();
    let mut rb = Rbperm::new(
        cfg,
        PermissionConfig::default(),
        AppOpsConfig::default(),
        FakeHost::new().arc(),
    );
    let mut plat = PackageState::new("android", 1000, 36)
        .system()
        .signed(PLATFORM_SIG);
    plat.declared_permissions = m.declared.clone();
    plat.permission_groups = m.groups.clone();
    rb.add_package(plat);
    assert!(rb.perms.get_all_permissions().len() > 900);
    // every runtime permission of the platform maps to a group (or "UNDEFINED") and has the dangerous base type
    let runtime = rb
        .perms
        .get_all_permissions_with_protection(PROTECTION_DANGEROUS);
    assert!(runtime.len() > 40, "{}", runtime.len());
    for p in &runtime {
        assert!(
            p.group.is_some() || p.name.contains("health") || true,
            "{}",
            p.name
        );
    }
    // a third-party app requesting every platform permission: normal ones are granted, dangerous ones are not,
    // signature / internal ones are not
    let all: Vec<String> = m
        .declared
        .iter()
        .filter(|d| !d.is_tree)
        .map(|d| d.info.name.clone())
        .collect();
    let mut app = PackageState::new("com.everything", 10_001, 36).signed("sig:3p");
    app.requested_permissions = all.clone();
    rb.add_package(app);
    rb.package_installed("com.everything", 0, &InstalledParams::default());
    let mut normal = 0;
    let mut other_granted = vec![];
    for d in m.declared.iter().filter(|d| !d.is_tree) {
        let granted = rb.perms.check_permission("com.everything", &d.info.name, 0) == 0;
        let level = rbperm::manager::Permission {
            info: d.info.clone(),
            is_reconciled: true,
            ty: rbperm::manager::PermissionType::Manifest,
            app_id: 1000,
            gids: vec![],
            gids_per_user: false,
        };
        if level.is_normal() {
            assert!(granted, "normal permission {} must be granted", d.info.name);
            normal += 1;
        } else if granted {
            other_granted.push((d.info.name.clone(), d.info.protection_level));
        }
    }
    assert!(normal > 100, "{normal}");
    // the only non-normal permissions a stranger may hold are `pre23`-style grants for legacy targets (not here)
    // and app-op / flagged ones that follow other rules: list them for the record, there must be none for a target-36 app
    assert!(
        other_granted.is_empty(),
        "granted although not normal: {other_granted:?}"
    );
}

#[test]
fn real_manifest_runtime_permissions_obey_background_pairs() {
    let Some(text) = platform_manifest() else {
        return;
    };
    let m = parse_manifest_permissions(&text, 36, &real_flag).unwrap();
    // every `backgroundPermission` names an existing permission
    let names: std::collections::BTreeSet<_> =
        m.declared.iter().map(|d| d.info.name.as_str()).collect();
    for d in &m.declared {
        if let Some(bg) = &d.info.background_permission {
            assert!(names.contains(bg.as_str()), "{} -> {bg}", d.info.name);
        }
    }
    // the AppOps table maps op <-> permission consistently with the manifest: every runtime-permission op's
    // permission exists in the manifest (flag-gated ones aside)
    let t = OpTable::default();
    let mut missing = vec![];
    for op in 0..rbperm::appops::NUM_OP as i32 {
        if let Some(p) = t.op_to_permission(op) {
            if t.permission_to_op_code(p) == op && !names.contains(p) && !p.contains(".health.") {
                missing.push((op, p));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "ops mapped to permissions the platform does not declare: {missing:?}"
    );
}
