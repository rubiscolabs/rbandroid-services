//! `rbandroid migrate-from-waydroid`: brings the apps and (where possible) their data from a Waydroid install of the same user over to this stack.
//! Waydroid keeps Android's `/data` under `~/.local/share/waydroid/data`; this stack keeps its own under `~/.local/share/rbandroid-ng/data`.
//!
//! ```text
//! rbandroid migrate-from-waydroid [--dry-run] [--no-data] [--no-media] [--waydroid-data DIR]
//! ```
//!
//! 1. **Apps**: every package with an APK under `data/app/*/<package>-*/` (what a person installed; Android's own apps live in the system
//!    image) is installed again through the package installer (`base.apk` + its `split_*.apk` as one session), unless it is installed already.
//!    Needs nothing but read access to those directories (Waydroid's `system` uid 1000 is the desktop user's own uid, so they are readable).
//! 2. **App data** (`data/data/<package>`, only for packages installed by THIS run, so newer data is never overwritten): the files belong to the
//!    app's uid in Waydroid (`10000+`, real host ids, mode 0700) and so need root to read: with `sudo -n` they are streamed (`tar --numeric-owner`)
//!    into the user namespace of the sandbox (`rbnative --run`, where ids 1..29999 exist: the same numbering) and there handed to the NEW uid the
//!    installer gave the app (`chown --from`). `cache` and `code_cache` are left out. Without passwordless sudo the data of every app is reported as
//!    skipped, and the exact command to run as root is printed.
//! 3. **Shared storage** (`data/media/0`: Pictures, Download...): the same way, ids kept.
//!
//! Not migrated, by design: Android accounts and their tokens, app permission grants, settings, the system apps' data, notification
//! channels, VPN consent. A report is printed and kept in `~/.local/share/rbandroid-ng/migration-report.txt`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::hostcli::{self, Paths};

/// What `system/packages.list` says of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub package: String,
    pub uid: u32,
}

pub fn parse_packages_list(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let package = w.next()?.to_string();
            let uid = w.next()?.parse().ok()?;
            Some(Entry { package, uid })
        })
        .collect()
}

/// The APKs of a user-installed package: `data/app/<random>/<package>-<random>/{base.apk, split_*.apk}`.
pub fn app_dirs(data: &Path) -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    let Ok(top) = fs::read_dir(data.join("app")) else { return out };
    for t in top.flatten() {
        let Ok(inner) = fs::read_dir(t.path()) else { continue };
        for d in inner.flatten() {
            let name = d.file_name().to_string_lossy().into_owned();
            if let Some((pkg, _)) = name.rsplit_once('-') {
                if d.path().join("base.apk").is_file() && hostcli::valid_package(pkg) {
                    out.push((pkg.to_string(), d.path()));
                }
            }
        }
    }
    out.sort();
    out
}

/// Waydroid's own bridges and shell parts, which this stack replaces: never migrated.
pub fn is_bridge_package(pkg: &str) -> bool {
    pkg.starts_with("com.rubisco.android.") || pkg.starts_with("com.rubisco.rbandroid") || pkg == "org.lineageos.aperture.waydroid" || pkg.starts_with("id.waydro.")
}

/// The cache group of an app uid (`AID_CACHE_GID_START + appid`).
pub fn cache_gid(uid: u32) -> u32 {
    20000 + uid.saturating_sub(10000)
}

/// The script run inside the user namespace after the tar stream: extract, then give the tree to the new uid.
pub fn extract_script(dst: &str, package: &str, old_uid: u32, new_uid: u32) -> String {
    let (og, ng) = (cache_gid(old_uid), cache_gid(new_uid));
    format!(
        "set -e; mkdir -p '{dst}'; tar --numeric-owner -xpf - -C '{dst}'; t='{dst}/{package}'; \
         chown -hR --from={old_uid}:{old_uid} {new_uid}:{new_uid} \"$t\"; \
         chown -hR --from={old_uid}:{og} {new_uid}:{ng} \"$t\"; \
         chown -hR --from=:{og} :{ng} \"$t\" || true"
    )
}

fn can_sudo() -> bool {
    Command::new("sudo").args(["-n", "true"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// `[sudo -n] tar ... | rbnative --run -- sh -c SCRIPT`
fn pipe_tree(p: &Paths, src_dir: &Path, tar_args: &[&str], script: &str, as_root: bool) -> Result<(), String> {
    let mut tar = if as_root { Command::new("sudo") } else { Command::new("tar") };
    if as_root {
        tar.args(["-n", "tar"]);
    }
    tar.arg("--numeric-owner").arg("-C").arg(src_dir).args(tar_args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut tar = tar.spawn().map_err(|e| format!("tar: {e}"))?;
    let rbnative = p.base.join("bin/rbnative");
    let status = Command::new(&rbnative)
        .args(["--run", "--name", "migrate", "--dir"])
        .arg(p.cli.join("migrate"))
        .args(["--idmap", "android", "--", "/bin/sh", "-c", script])
        .stdin(tar.stdout.take().ok_or("no pipe")?)
        .output()
        .map_err(|e| format!("{}: {e}", rbnative.display()))?;
    let tar_out = tar.wait_with_output().map_err(|e| e.to_string())?;
    if !tar_out.status.success() {
        return Err(format!("reading the old data failed: {}", String::from_utf8_lossy(&tar_out.stderr).trim().lines().last().unwrap_or("")));
    }
    if !status.status.success() {
        return Err(format!("writing the new data failed: {}", String::from_utf8_lossy(&status.stderr).trim().lines().last().unwrap_or("")));
    }
    Ok(())
}

pub fn run(p: &Paths, args: &[String]) -> i32 {
    let (mut dry, mut no_data, mut no_media) = (false, false, false);
    let mut src = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/waydroid/data")).unwrap_or_default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dry-run" => dry = true,
            "--no-data" => no_data = true,
            "--no-media" => no_media = true,
            "--waydroid-data" => src = it.next().map(PathBuf::from).unwrap_or_default(),
            _ => {
                eprintln!("usage: rbandroid migrate-from-waydroid [--dry-run] [--no-data] [--no-media] [--waydroid-data DIR]");
                return 2;
            }
        }
    }
    let mut report: Vec<String> = vec![];
    let mut say = |m: String| {
        println!("{m}");
        report.push(m);
    };
    if !src.join("system").is_dir() && !src.join("app").is_dir() {
        println!("Nothing to migrate: no Waydroid data at {}", src.display());
        return 0;
    }
    let entries = parse_packages_list(&fs::read_to_string(src.join("system/packages.list")).unwrap_or_default());
    let apps: Vec<(String, PathBuf)> = app_dirs(&src).into_iter().filter(|(p, _)| !is_bridge_package(p)).collect();
    say(format!("Waydroid data: {} ({} user-installed apps found)", src.display(), apps.len()));
    if dry {
        for (pkg, dir) in &apps {
            let uid = entries.iter().find(|e| &e.package == pkg).map(|e| e.uid.to_string()).unwrap_or_else(|| "?".into());
            say(format!("  would install {pkg} (uid {uid}) from {}", dir.display()));
        }
        return 0;
    }
    if !apps.is_empty() {
        if let Err(e) = hostcli::ensure_running(p, Duration::from_secs(900)) {
            eprintln!("rbandroid: {e}");
            return 1;
        }
    }
    let sudo = !no_data && can_sudo();
    if !no_data && !sudo && !apps.is_empty() {
        say("App data: needs root to read (passwordless sudo is not available): apps are migrated without their data.".into());
    }
    let (mut installed, mut skipped, mut failed, mut data_ok, mut data_skipped) = (0, 0, 0, 0, 0);
    let _ = fs::create_dir_all(&p.apks);
    for (pkg, dir) in &apps {
        if matches!(hostcli::ctl_call(p, &format!("info {pkg}"), Duration::from_secs(30)), Ok((0, _))) {
            say(format!("  {pkg}: already installed, skipped"));
            skipped += 1;
            continue;
        }
        // base + splits as ONE session, staged in a directory of the sandbox's staging area
        let stage = format!("rbm-{}-{}", std::process::id(), pkg);
        let sdir = p.apks.join(&stage);
        let _ = fs::remove_dir_all(&sdir);
        let ok = fs::create_dir_all(&sdir).is_ok()
            && fs::read_dir(dir).map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".apk")).all(|e| Command::new("cp").arg("--reflink=auto").arg(e.path()).arg(sdir.join(e.file_name())).status().map(|s| s.success()).unwrap_or(false))).unwrap_or(false);
        let r = if ok { hostcli::ctl_call(p, &format!("install-bundle /rbs/ext/{stage}"), Duration::from_secs(900)) } else { Err("copying the APKs failed".into()) };
        let _ = fs::remove_dir_all(&sdir);
        match r {
            Ok((0, _)) => {
                installed += 1;
                say(format!("  {pkg}: installed"));
            }
            Ok((_, out)) => {
                failed += 1;
                say(format!("  {pkg}: NOT installed: {}", hostcli::explain(&out.join("\n"))));
                continue;
            }
            Err(e) => {
                failed += 1;
                say(format!("  {pkg}: NOT installed: {e}"));
                continue;
            }
        }
        // its data: only now that the installer made the app's own directory and uid
        let Some(old) = entries.iter().find(|e| &e.package == pkg) else { continue };
        let src_data = src.join("data").join(pkg);
        if no_data || !src_data.exists() {
            continue;
        }
        if !sudo {
            data_skipped += 1;
            continue;
        }
        let new_uid = hostcli::ctl_call(p, &format!("info {pkg}"), Duration::from_secs(30))
            .ok()
            .and_then(|(_, out)| out.iter().find_map(|l| l.split("uid:").nth(1)?.split_whitespace().next()?.parse::<u32>().ok()));
        let Some(new_uid) = new_uid else {
            say(format!("  {pkg}: data skipped (the new uid is unknown)"));
            data_skipped += 1;
            continue;
        };
        let dst = p.data.join("data");
        let script = extract_script(&dst.to_string_lossy(), pkg, old.uid, new_uid);
        let excl = [format!("--exclude={pkg}/cache"), format!("--exclude={pkg}/code_cache")];
        let targs: Vec<&str> = excl.iter().map(String::as_str).chain(["-cf", "-", pkg.as_str()]).collect();
        match pipe_tree(p, &src.join("data"), &targs, &script, true) {
            Ok(()) => {
                data_ok += 1;
                say(format!("  {pkg}: data copied (uid {} -> {new_uid})", old.uid));
            }
            Err(e) => {
                data_skipped += 1;
                say(format!("  {pkg}: data NOT copied: {e}"));
            }
        }
    }
    if !no_media && !no_data && src.join("media/0").is_dir() {
        if sudo {
            let dst = p.data.join("media");
            let script = format!("set -e; mkdir -p '{}'; tar --numeric-owner -xpf - -C '{}'", dst.display(), dst.display());
            match pipe_tree(p, &src.join("media"), &["-cf", "-", "0"], &script, true) {
                Ok(()) => say("Shared storage (Pictures, Download, ...): copied".into()),
                Err(e) => say(format!("Shared storage: NOT copied: {e}")),
            }
        } else {
            say("Shared storage: needs root to read; skipped.".into());
        }
    }
    for (f, n) in crate::hostcli::waydroid_leftovers(true) {
        say(format!("  removed Waydroid's app entry {} ({n})", f.display()));
    }
    say(format!("Done: {installed} installed, {skipped} already there, {failed} failed; data of {data_ok} apps copied, {data_skipped} skipped."));
    if data_skipped > 0 && !sudo {
        say("To copy app data later, from a root shell: run this command again as a user with `sudo -n`, or use --no-data to leave it.".into());
    }
    say("Not migrated: accounts, permission grants, settings, system apps' data. Waydroid's own data is untouched; remove it with `rm -rf ~/.local/share/waydroid` (as root) when you are satisfied.".into());
    let _ = fs::create_dir_all(p.data.parent().unwrap_or(Path::new("/")));
    let _ = fs::write(p.data.parent().unwrap_or(Path::new("/")).join("migration-report.txt"), report.join("\n") + "\n");
    if failed > 0 { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_list_and_app_dirs() {
        let l = parse_packages_list("org.fdroid.fdroid 10123 0 /data/user/0/org.fdroid.fdroid default:targetSdkVersion=34 3002,3003 0 1020 @null\nbad\n");
        assert_eq!(l, vec![Entry { package: "org.fdroid.fdroid".into(), uid: 10123 }]);
        assert!(is_bridge_package("com.rubisco.android.notify") && is_bridge_package("com.rubisco.android.ime") && !is_bridge_package("org.fdroid.fdroid"));
        let d = std::env::temp_dir().join(format!("rbmig-{}", std::process::id()));
        let app = d.join("app/~~abc==/org.fdroid.fdroid-xyz==");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("base.apk"), b"x").unwrap();
        fs::create_dir_all(d.join("app/~~abc==/not-an-app-1")).unwrap();
        assert_eq!(app_dirs(&d), vec![("org.fdroid.fdroid".to_string(), app.clone())]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_uid_remap() {
        assert_eq!(cache_gid(10123), 20123);
        let s = extract_script("/d/data", "a.b", 10123, 10005);
        assert!(s.contains("--from=10123:10123 10005:10005"));
        assert!(s.contains("--from=10123:20123 10005:20005"));
        assert!(s.contains("tar --numeric-owner -xpf - -C '/d/data'"));
    }
}
