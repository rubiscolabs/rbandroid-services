//! Parses every APK of the extracted Android 16 image (`android/rootfs`, a few hundred
//! system apps, apex apps, overlays, the framework). Skips cleanly when the directory is
//! absent (and in the test VM, which has no host files).
//!
//! * every APK opens, the manifest parses, resources.arsc parses and decodes;
//! * label and icon resolve (the label/icon of `aapt2 dump badging` must be reproduced when
//!   an aapt2 binary is available: `$AAPT2`, or `~/Android/Sdk/build-tools/*/aapt2`);
//! * signatures of the smaller APKs verify (set `RBAPK_VERIFY_ALL=1` to verify all of them).

use rbapk::{Apk, Config};
use std::path::{Path, PathBuf};

fn rootfs() -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs");
    p.is_dir().then_some(p)
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            collect(&p, out);
        } else if ft.is_file() && p.extension().is_some_and(|x| x == "apk") {
            out.push(p);
        }
    }
}

fn find_aapt2() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AAPT2") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var("HOME").ok()?;
    let mut v: Vec<PathBuf> = std::fs::read_dir(format!("{home}/Android/Sdk/build-tools"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("aapt2"))
        .filter(|p| p.is_file())
        .collect();
    v.sort();
    v.pop()
}

/// (label, icon) from `aapt2 dump badging`: `application: label='X' icon='Y'`.
fn aapt2_label_icon(aapt2: &Path, apk: &Path) -> Option<(String, String)> {
    let out = std::process::Command::new(aapt2)
        .args(["dump", "badging"])
        .arg(apk)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find(|l| l.starts_with("application: label='"))?;
    let rest = line.strip_prefix("application: label='")?;
    let i = rest.rfind("' icon='")?;
    let label = rest[..i].to_string();
    let icon = rest[i + "' icon='".len()..].split('\'').next()?.to_string();
    Some((label, icon))
}

#[test]
fn every_rootfs_apk_parses() {
    let Some(root) = rootfs() else {
        eprintln!("skipping: android/rootfs is not present");
        return;
    };
    let mut apks = Vec::new();
    collect(&root, &mut apks);
    apks.sort();
    if apks.is_empty() {
        eprintln!("skipping: no APKs under android/rootfs");
        return;
    }
    let aapt2 = find_aapt2();
    let verify_all = std::env::var("RBAPK_VERIFY_ALL").is_ok();
    let cfg = Config::phone(160, 36).with_locale("en-US");
    let (mut labels, mut icons, mut multi_pkg) = (0, 0, 0);
    let mut problems: Vec<String> = Vec::new();
    for p in &apks {
        let name = p.strip_prefix(&root).unwrap_or(p).display().to_string();
        let apk = match Apk::open(p) {
            Ok(a) => a,
            Err(e) => {
                problems.push(format!("{name}: open: {e}"));
                continue;
            }
        };
        let m = match apk.manifest() {
            Ok(m) => m,
            Err(e) => {
                problems.push(format!("{name}: manifest: {e}"));
                continue;
            }
        };
        // resources decode (a sample of ids, all configurations)
        match apk.resources() {
            Err(e) => problems.push(format!("{name}: resources: {e}")),
            Ok(Some(t)) => {
                if t.packages().len() > 1 {
                    multi_pkg += 1;
                }
                let ids = t.all_ids();
                let step = (ids.len() / 3000).max(1);
                for id in ids.iter().step_by(step) {
                    if let Err(e) = t.entries_for(*id) {
                        problems.push(format!("{name}: entries_for {id:08x}: {e}"));
                        break;
                    }
                    let _ = t.resolve(*id, &cfg);
                }
            }
            Ok(None) => {}
        }
        let _ = apk
            .native_libs()
            .unwrap_or_else(|e| panic!("{name}: libs {e}"));
        let _ = apk
            .dex_files()
            .unwrap_or_else(|e| panic!("{name}: dex {e}"));
        let _ = m.launcher_activities();
        // label / icon, compared with aapt2 where possible
        let label = apk.app_label(&m, &cfg);
        let icon = apk.app_icon(&m, &cfg, false);
        if label.is_some() {
            labels += 1;
        }
        if icon.is_some() {
            icons += 1;
        }
        if let Some(l) = m.application.label.as_ref() {
            if l.is_reference() && label.is_none() {
                problems.push(format!("{name}: label {l:?} does not resolve"));
            }
        }
        if let Some(a) = &aapt2 {
            if let Some((al, ai)) = aapt2_label_icon(a, p) {
                // aapt2 prints the label with one level of escaping for quotes
                if label.clone().unwrap_or_default().replace('\'', "\\'") != al {
                    problems.push(format!("{name}: label {:?} but aapt2 says {al:?}", label));
                }
                if icon.clone().unwrap_or_default() != ai {
                    problems.push(format!("{name}: icon {:?} but aapt2 says {ai:?}", icon));
                }
            }
        }
        // signatures (cheap ones always)
        if verify_all || apk.file_size() < 8 << 20 {
            let s = apk.signatures();
            if !s.schemes.is_empty() && !s.verified {
                problems.push(format!("{name}: signatures: {:?}", s.errors));
            }
        }
    }
    eprintln!(
        "{} APKs, {labels} with a label, {icons} with an icon, {multi_pkg} with several resource packages; aapt2: {}",
        apks.len(),
        aapt2.is_some()
    );
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn framework_res_has_several_android_packages() {
    let Some(root) = rootfs() else {
        eprintln!("skipping: android/rootfs is not present");
        return;
    };
    let p = root.join("system/framework/framework-res.apk");
    let Ok(apk) = Apk::open(&p) else { return };
    let t = apk.resources().unwrap().unwrap();
    // seven packages named `android` with id 0x01: the real one plus stubs holding the
    // variants of resources that are still addressed by their staged ids
    assert!(t.packages().len() > 1);
    assert!(
        t.packages()
            .iter()
            .all(|p| p.id == 1 && p.name == "android")
    );
    let phone = Config::phone(320, 36);
    let watch = Config::phone(320, 36).with_ui_type(rbapk::config::UI_MODE_TYPE_WATCH);
    // integer/config_motionStandardFastEffectStiffness, staged id 0x01a60001 (see aapt2's STAGED_ID)
    let e = t.entry(0x010e0005, &watch).unwrap().unwrap();
    assert_eq!(
        e.simple(),
        Some(&rbapk::Value::Int(1400)),
        "watch variant lives under the staged id"
    );
    assert_eq!(t.resolve(0x010e0005, &phone), Some(rbapk::Value::Int(3800)));
    assert_eq!(
        t.resolve(0x01a6_0001, &phone),
        t.resolve(0x010e0005, &phone),
        "staged alias"
    );
    assert_eq!(
        t.resource_name(0x01a6_0001).unwrap().entry,
        "config_motionStandardFastEffectStiffness"
    );
    // staged ids are not definitions of their own
    assert!(!t.all_ids().contains(&0x01a6_0000));
    // ordinary lookups: the app_name style strings of the real package
    let id = t.find_id("android:string/cancel").unwrap();
    assert_eq!(id, 0x0104_0000);
}

#[test]
fn unverified_signatures_match_and_are_fast() {
    let Some(root) = rootfs() else {
        eprintln!("skipping: android/rootfs is not present");
        return;
    };
    let mut apks = Vec::new();
    collect(&root, &mut apks);
    apks.sort();
    let mut biggest: Option<(u64, PathBuf)> = None;
    for p in &apks {
        let Ok(apk) = Apk::open(p) else { continue };
        let u = apk.signatures_unverified();
        let name = p.strip_prefix(&root).unwrap_or(p).display().to_string();
        assert!(!u.verified);
        if apk.file_size() < 8 << 20 {
            let v = apk.signatures();
            assert_eq!(u.schemes, v.schemes, "{name}");
            assert_eq!(u.signers, v.signers, "{name}");
            for (a, b) in u.results.iter().zip(&v.results) {
                for (x, y) in a.signers.iter().zip(&b.signers) {
                    assert_eq!(x.certs, y.certs, "{name} {}", a.scheme);
                    assert_eq!(x.lineage, y.lineage, "{name} {}", a.scheme);
                }
            }
        }
        if biggest.as_ref().is_none_or(|(s, _)| apk.file_size() > *s) {
            biggest = Some((apk.file_size(), p.clone()));
        }
    }
    // timing sanity on the biggest APK: no hashing of the contents
    let (size, p) = biggest.unwrap();
    let apk = Apk::open(&p).unwrap();
    let t0 = std::time::Instant::now();
    let u = apk.signatures_unverified();
    let fast = t0.elapsed();
    let t0 = std::time::Instant::now();
    let v = apk.signatures();
    let slow = t0.elapsed();
    eprintln!(
        "{} ({} MB): unverified {fast:?}, verified {slow:?}",
        p.display(),
        size >> 20
    );
    assert_eq!(u.signers, v.signers);
    assert!(
        fast * 10 < slow,
        "unverified {fast:?} is not much faster than verified {slow:?}"
    );
}
