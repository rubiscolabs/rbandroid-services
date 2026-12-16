//! Parses every .aidl in the Android 16 QPR2 checkout.

use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|e| e == "aidl") {
            out.push(p);
        }
    }
}

#[test]
fn every_aidl_in_the_checkout_parses() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/src");
    if !root.exists() {
        eprintln!("android/src missing: corpus test skipped");
        return;
    }
    let mut files = Vec::new();
    for d in ["frameworks_base", "frameworks_native", "system_core"] {
        walk(&root.join(d), &mut files);
    }
    let mut failures = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        if let Err(e) = rbaidl::parser::parse(&f.display().to_string(), &src) {
            failures.push(e.to_string());
        }
    }
    eprintln!("corpus: {} files, {} parse failures", files.len(), failures.len());
    for f in &failures {
        eprintln!("  {f}");
    }
    assert!(failures.is_empty(), "{} files failed to parse", failures.len());
}
