//! Multi-APK installs for `rbpm-install`: turns the arguments of `install` / `install-multiple` / `install-bundle` into the files of ONE session.
//!
//! An argument is
//! * an `.apk` file,
//! * a directory (its `*.apk`, non-recursive; a `splits/` or `standalones/` directory of a bundletool output is looked into, too),
//! * a bundle: `.apkm` (APKMirror), `.xapk` (APKPure), `.apks` (bundletool), `.zip`: every `*.apk` entry (bundletool: `splits/*.apk` only when
//!   there are any, else `standalones/*.apk`, never `universal.apk` next to splits). Entries are copied to a scratch directory first (an APK has to
//!   be read at random to be classified; the scratch files are removed at exit).
//!
//! Every file is classified by its own manifest (`split`, `configForSplit`, `isFeatureSplit`, the ABIs of its `lib/` entries), the base goes first and
//! is written as `base.apk`, a split as `split_<name>.apk`. A split that only carries native libraries of ABIs the device does not run (the three
//! `config.<abi>` splits of a bundle) is left out, and of several matching ABIs only the best one is installed, like Play and bundletool do
//! (`--all-splits` keeps everything; the package manager then picks the primary ABI itself, `rbpm::install::derive_abis`).
//!
//! The wanted ABIs, best first, come from `--abi a,b` / `$RB_INSTALL_ABIS`, else from the architecture this binary was built for
//! (x86_64: `x86_64,x86`; aarch64: `arm64-v8a,armeabi-v7a`).

use std::path::{Path, PathBuf};

use rbapk::Apk;
use rbapk::zip::{FileSource, ZipArchive};

/// One file of the session.
#[derive(Debug, Clone)]
pub struct Part {
    pub path: PathBuf,
    /// `None` for the base APK.
    pub split: Option<String>,
    pub config_for_split: Option<String>,
    pub is_feature: bool,
    pub has_dex: bool,
    /// ABIs of the `lib/<abi>/` entries.
    pub abis: Vec<String>,
    pub size: u64,
}

impl Part {
    /// The session file name (`PackageInstallerSession` normalises to the same names).
    pub fn session_name(&self) -> String {
        match &self.split {
            None => "base.apk".to_string(),
            Some(s) => format!("split_{s}.apk"),
        }
    }
    pub fn describe(&self) -> String {
        let mut s = match &self.split {
            None => "base".to_string(),
            Some(n) => format!("split {n}"),
        };
        if self.is_feature {
            s.push_str(" (feature)");
        }
        if let Some(c) = &self.config_for_split {
            s.push_str(&format!(" (config for {c})"));
        }
        if !self.abis.is_empty() {
            s.push_str(&format!(" [libs: {}]", self.abis.join(",")));
        }
        format!("{s} {} MB", self.size / 1_000_000)
    }
}

/// The ABIs this binary's device runs, best first.
pub fn default_abis() -> Vec<String> {
    if let Ok(v) = std::env::var("RB_INSTALL_ABIS") {
        let v: Vec<String> = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if !v.is_empty() {
            return v;
        }
    }
    if cfg!(target_arch = "x86_64") {
        vec!["x86_64".into(), "x86".into()]
    } else {
        vec!["arm64-v8a".into(), "armeabi-v7a".into()]
    }
}

pub struct Expanded {
    pub parts: Vec<Part>,
    /// Scratch files to delete when done.
    pub scratch: Vec<PathBuf>,
    /// What was left out and why (printed by the CLI).
    pub skipped: Vec<String>,
}

impl Drop for Expanded {
    fn drop(&mut self) {
        for p in &self.scratch {
            let _ = std::fs::remove_file(p);
        }
        if let Some(d) = self.scratch.first().and_then(|p| p.parent()) {
            let _ = std::fs::remove_dir(d);
        }
    }
}

fn is_bundle(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).is_some_and(|e| matches!(e.as_str(), "apkm" | "xapk" | "apks" | "zip"))
}

fn scratch_dir() -> PathBuf {
    let base = std::env::var_os("RB_BUNDLE_TMP").map(PathBuf::from).or_else(|| std::env::var_os("TMPDIR").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("/data/local/tmp"));
    let d = base.join(format!("rbpm-bundle-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d
}

fn classify(path: &Path) -> Result<Part, String> {
    let apk = Apk::open(path).map_err(|e| format!("{}: not an APK: {e}", path.display()))?;
    let m = apk.manifest().map_err(|e| format!("{}: bad manifest: {e}", path.display()))?;
    let mut abis: Vec<String> = apk.native_libs().map(|l| l.libs.iter().map(|x| x.abi.clone()).collect()).unwrap_or_default();
    abis.sort();
    abis.dedup();
    let has_dex = apk.entries().iter().any(|e| e.name.starts_with("classes") && e.name.ends_with(".dex") && !e.name.contains('/'));
    Ok(Part {
        path: path.to_path_buf(),
        split: m.split.clone().filter(|s| !s.is_empty()),
        config_for_split: m.config_for_split.clone().filter(|s| !s.is_empty()),
        is_feature: m.is_feature_split,
        has_dex,
        abis,
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
    })
}

/// The `*.apk` entries of a bundle to install.
fn bundle_entries(z: &ZipArchive) -> Vec<String> {
    let names: Vec<String> = z.entries().iter().filter(|e| !e.is_dir() && e.name.ends_with(".apk")).map(|e| e.name.clone()).collect();
    let splits: Vec<String> = names.iter().filter(|n| n.starts_with("splits/")).cloned().collect();
    if !splits.is_empty() {
        return splits;
    }
    let standalones: Vec<String> = names.iter().filter(|n| n.starts_with("standalones/")).cloned().collect();
    if !standalones.is_empty() {
        return standalones;
    }
    names.into_iter().filter(|n| n != "universal.apk").collect()
}

fn dir_apks(d: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "apk")).collect();
    v.sort();
    if v.is_empty() {
        for sub in ["splits", "standalones"] {
            let s = d.join(sub);
            if s.is_dir() {
                return dir_apks(&s);
            }
        }
    }
    v
}

/// Expands the arguments to the files of one session, base first. `abis` is the wanted ABI list (best first); `all` keeps every ABI split.
pub fn expand(args: &[String], abis: &[String], all: bool) -> Result<Expanded, String> {
    let mut files: Vec<PathBuf> = vec![];
    let mut scratch: Vec<PathBuf> = vec![];
    for a in args {
        let p = Path::new(a);
        if p.is_dir() {
            files.extend(dir_apks(p));
        } else if is_bundle(p) {
            let src = FileSource::open(p).map_err(|e| format!("{a}: {e}"))?;
            let z = ZipArchive::open(std::sync::Arc::new(src)).map_err(|e| format!("{a}: not a zip bundle: {e}"))?;
            let dir = scratch_dir();
            for name in bundle_entries(&z) {
                let e = z.by_name(&name).ok_or_else(|| format!("{a}: {name} vanished"))?.clone();
                let out = dir.join(name.replace('/', "_"));
                let mut r = z.reader(&e).map_err(|e| format!("{a}: {name}: {e}"))?;
                let mut w = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
                std::io::copy(&mut r, &mut w).map_err(|e| format!("{a}: {name}: {e}"))?;
                scratch.push(out.clone());
                files.push(out);
            }
        } else {
            files.push(p.to_path_buf());
        }
    }
    if files.is_empty() {
        return Err("no APK files found".into());
    }
    let mut parts: Vec<Part> = vec![];
    for f in &files {
        match classify(f) {
            Ok(p) => parts.push(p),
            Err(e) => {
                // a bundle may carry non-APK `.apk` junk; a plainly named file must be an APK
                if scratch.contains(f) {
                    continue;
                }
                return Err(e);
            }
        }
    }
    let mut skipped = vec![];
    if !all {
        // splits that are nothing but native libraries: keep only the best wanted ABI
        let is_abi_only = |p: &Part| p.split.is_some() && !p.has_dex && !p.abis.is_empty();
        let present: Vec<&str> = parts.iter().filter(|p| is_abi_only(p)).flat_map(|p| p.abis.iter().map(|s| s.as_str())).collect();
        let best = abis.iter().find(|a| present.contains(&a.as_str())).cloned();
        parts.retain(|p| {
            if !is_abi_only(p) {
                return true;
            }
            let keep = best.as_ref().is_some_and(|b| p.abis.iter().any(|a| a == b));
            if !keep {
                skipped.push(format!("{} (ABIs {}; wanted {})", p.session_name(), p.abis.join(","), abis.join(",")));
            }
            keep
        });
    }
    parts.sort_by(|a, b| a.split.is_some().cmp(&b.split.is_some()).then(a.split.cmp(&b.split)));
    let bases = parts.iter().filter(|p| p.split.is_none()).count();
    if bases != 1 {
        return Err(format!("{} base APKs among the files (need exactly one)", bases));
    }
    Ok(Expanded { parts, scratch, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_detection() {
        assert!(is_bundle(Path::new("/x/a.apkm")));
        assert!(is_bundle(Path::new("/x/A.XAPK")));
        assert!(is_bundle(Path::new("b.apks")));
        assert!(!is_bundle(Path::new("b.apk")));
    }

    /// The Roblox bundle of `android/apks/roblox` (skipped when absent): base first, one ABI split of the three, both feature splits.
    #[test]
    fn roblox_directory_keeps_the_abi_of_the_device() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/apks/roblox");
        if !dir.join("base.apk").is_file() {
            eprintln!("skipping: no Roblox bundle");
            return;
        }
        let args = vec![dir.to_string_lossy().to_string()];
        let ex = expand(&args, &["x86_64".into(), "x86".into()], false).unwrap();
        let names: Vec<String> = ex.parts.iter().map(|p| p.session_name()).collect();
        assert_eq!(names, vec!["base.apk", "split_config.x86_64.apk", "split_gmasdk.apk", "split_pgs.apk"]);
        assert_eq!(ex.skipped.len(), 2);
        let ex = expand(&args, &["arm64-v8a".into(), "armeabi-v7a".into()], false).unwrap();
        assert!(ex.parts.iter().any(|p| p.session_name() == "split_config.arm64_v8a.apk"));
        assert_eq!(ex.parts.len(), 4);
        let all = expand(&args, &[], true).unwrap();
        assert_eq!(all.parts.len(), 6);
        assert_eq!(all.parts[0].split, None);
    }

    #[test]
    fn default_abis_follow_the_arch() {
        let v = default_abis();
        assert!(v.first().is_some_and(|a| a == "x86_64" || a == "arm64-v8a"));
    }
}
