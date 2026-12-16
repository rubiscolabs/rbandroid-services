//! The label / launcher / icon pipeline against the REAL Android 16 system apps of the extracted rootfs
//! (`android/rootfs`, git-ignored, made by `tools/android/extract.sh`). Skipped when it is not there.

use std::path::{Path, PathBuf};

fn apks(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            apks(&p, out);
        } else if p.extension().is_some_and(|x| x == "apk") {
            out.push(p);
        }
    }
}

#[test]
fn real_system_apps_have_labels_launchers_and_raster_icons() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs");
    if !root.join("system").is_dir() {
        eprintln!("skipped: no android/rootfs");
        return;
    }
    let mut all = vec![];
    for d in ["system/app", "system/priv-app", "product/app", "product/priv-app", "system_ext/app", "system_ext/priv-app"] {
        apks(&root.join(d), &mut all);
    }
    assert!(all.len() > 20, "{} apks", all.len());
    // write every app's entry the way the bridge does and look at what the grid would get
    let dir = std::env::temp_dir().join(format!("rbshell-sysapks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = rbshell::ShellConfig { applications_dir: dir.join("apps"), icons_dir: dir.join("icons"), locale: Some("en".into()), ..Default::default() };
    let w = rbshell::desktop::DesktopEntryWriter::new(&cfg);
    let (mut launchers, mut with_icon, mut composed) = (0, 0, 0);
    let mut no_icon = vec![];
    for a in &all {
        let info = match rbshell::desktop::read_launcher_info(a, "en") {
            Ok(i) => i,
            Err(rbshell::desktop::DesktopError::NoLauncher) => continue,
            Err(e) => panic!("{a:?}: {e}"),
        };
        launchers += 1;
        assert!(!info.label.trim().is_empty(), "{a:?}");
        assert!(info.component.contains('/'), "{a:?}");
        w.sync_apk(&info.package, a).unwrap_or_else(|e| panic!("{a:?}: {e}"));
        let entry = std::fs::read_to_string(w.entry_path(&info.package)).unwrap();
        let icon = entry.lines().find_map(|l| l.strip_prefix("Icon=")).unwrap();
        if icon.starts_with('/') {
            with_icon += 1;
            let data = std::fs::read(icon).unwrap();
            assert!(data.starts_with(&[0x89, b'P', b'N', b'G']) || (data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP"), "{a:?}: {icon} is not an image");
            if info.icon_path.is_none() {
                composed += 1;
            }
        } else {
            no_icon.push(a.file_name().unwrap().to_string_lossy().to_string());
        }
    }
    eprintln!("system apps: {} apks, {launchers} with a launcher, {with_icon} with an icon ({composed} composed from adaptive layers); generic icon: {no_icon:?}", all.len());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(launchers >= 3, "only {launchers} launcher apps");
    assert!(with_icon >= 1);
}

/// Writes the composed icons of a few system apps to `$RBSHELL_ICON_DIR` for looking at (skipped unless set).
#[test]
fn dump_composed_icons_for_inspection() {
    let (Ok(out), root) = (std::env::var("RBSHELL_ICON_DIR"), Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs")) else { return };
    let mut all = vec![];
    for d in ["system_ext/priv-app", "product/app", "product/priv-app"] {
        apks(&root.join(d), &mut all);
    }
    let cfg = rbshell::ShellConfig { applications_dir: Path::new(&out).join("apps"), icons_dir: Path::new(&out).join("icons"), locale: Some("en".into()), ..Default::default() };
    let w = rbshell::desktop::DesktopEntryWriter::new(&cfg);
    for a in &all {
        if let Ok(i) = rbshell::desktop::read_launcher_info(a, "en") {
            let _ = w.sync_apk(&i.package, a);
        }
    }
}
