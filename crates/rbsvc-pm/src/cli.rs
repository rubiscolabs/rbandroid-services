//! `rbpm-install` (the CLI behind `src/bin/rbpm-install.rs`, a library function so the VM test can run it from its own binary): a tiny `pm` over binder. Talks to the `package` service of a binder device through
//! `IPackageInstaller` sessions (create, write, commit, wait for the status the service sends to our `IntentSender`).
//!
//! ```text
//! rbpm-install [--device /dev/binder] [--user N] [--installer PKG] [--abi A,B] [--all-splits] install FILE.apk [SPLIT.apk ...]
//! rbpm-install ... install-multiple FILE.apk SPLIT.apk ...        (the same: ONE session, base + splits)
//! rbpm-install [--abi A,B] [--all-splits] plan DIR|FILE...        (no binder: print what the session would contain)
//! rbpm-install ... install-bundle DIR | FILE.apkm | FILE.xapk | FILE.apks | FILE.apk ...   (see `bundle.rs`)
//! rbpm-install [--device ...] uninstall PACKAGE
//! rbpm-install [--device ...] list
//! rbpm-install [--device ...] info PACKAGE
//! rbpm-install [--device ...] sig PACKAGE                          (SHA-256 of the certificates the package manager reports)
//! rbpm-install [--device ...] packages                             (one JSON array: every package with version, times, signer, installer, source dir; `rbandroid packages`)
//! ```
//! Exit status: 0 success, 1 failure reported by the service (status and message are printed), 2 usage, 3 cannot reach the service.

use std::time::Duration;

use rbbinder::ProcessState;

use crate::client::*;

fn usage() -> ! {
    eprintln!("usage: rbpm-install [--device /dev/binder] [--user N] [--installer PKG] [--abi A,B] [--all-splits] (install|install-multiple|install-bundle FILE.apk|DIR|FILE.apkm|.xapk|.apks [SPLIT.apk...] | uninstall PACKAGE | list | info PACKAGE | sig PACKAGE)");
    std::process::exit(2);
}

/// Runs the tool with `args` (without the program name) and returns the exit status.
pub fn run(args: Vec<String>) -> i32 {
    let mut device = String::from("/dev/binder");
    let mut user = 0;
    let mut installer_pkg = String::from("com.android.shell");
    let mut rest: Vec<String> = vec![];
    let mut abis = crate::bundle::default_abis();
    let mut all_splits = false;
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--device" => device = args.next().unwrap_or_else(|| usage()),
            "--user" => user = args.next().and_then(|u| u.parse().ok()).unwrap_or_else(|| usage()),
            "--installer" => installer_pkg = args.next().unwrap_or_else(|| usage()),
            "--abi" => abis = args.next().unwrap_or_else(|| usage()).split(',').map(|x| x.trim().to_string()).collect(),
            "--all-splits" => all_splits = true,
            "-h" | "--help" => usage(),
            _ => rest.push(a),
        }
    }
    if rest.is_empty() {
        usage();
    }
    if rest[0] == "plan" && rest.len() >= 2 {
        // no binder: what `install-bundle` would put in the session (files, split kinds, ABIs kept / left out)
        let ex = crate::bundle::expand(&rest[1..], &abis, all_splits).unwrap_or_else(|e| {
            eprintln!("rbpm-install: {e}");
            std::process::exit(2);
        });
        for p in &ex.parts {
            println!("{}: {}", p.session_name(), p.describe());
        }
        for s in &ex.skipped {
            println!("left out {s}");
        }
        return 0;
    }
    let ps = ProcessState::open(&device, 4).unwrap_or_else(|e| {
        eprintln!("rbpm-install: cannot open {device}: {e}");
        std::process::exit(3);
    });
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let pm = match PmClient::connect(&cm) {
        Ok(Some(pm)) => pm,
        Ok(None) => {
            eprintln!("rbpm-install: no `package` service on {device}");
            std::process::exit(3);
        }
        Err(e) => {
            eprintln!("rbpm-install: {e}");
            std::process::exit(3);
        }
    };
    let fail = |what: &str, e: rbbinder::Status| -> ! {
        eprintln!("rbpm-install: {what}: {e}");
        std::process::exit(1);
    };
    match rest[0].as_str() {
        "install" | "install-multiple" | "install-bundle" if rest.len() >= 2 => {
            // exit before the session exists when the files are no good: a created session would be left behind
            let ex = crate::bundle::expand(&rest[1..], &abis, all_splits).unwrap_or_else(|e| {
                eprintln!("rbpm-install: {e}");
                std::process::exit(2);
            });
            for p in &ex.parts {
                eprintln!("rbpm-install: {}: {}", p.session_name(), p.describe());
            }
            for s in &ex.skipped {
                eprintln!("rbpm-install: left out {s}");
            }
            let installer = pm.installer().unwrap_or_else(|e| fail("getPackageInstaller", e));
            let mut params = rbabi_pm::SessionParams::new(rbabi_pm::installer::MODE_FULL_INSTALL);
            params.install_flags |= rbpm::consts::INSTALL_REPLACE_EXISTING | rbpm::consts::INSTALL_ALLOW_TEST; // like `adb install -r -t`: the CTS APKs are testOnly
            params.size_bytes = ex.parts.iter().map(|p| p.size as i64).sum();
            let id = installer.create_session(&params, &installer_pkg, user).unwrap_or_else(|e| fail("createSession", e));
            let session = installer.open_session(id).unwrap_or_else(|e| fail("openSession", e));
            for part in &ex.parts {
                let (name, f) = (part.session_name(), part.path.display().to_string());
                let mut src = std::fs::File::open(&part.path).unwrap_or_else(|e| {
                    eprintln!("rbpm-install: {f}: {e}");
                    std::process::exit(2);
                });
                let len = src.metadata().map(|m| m.len() as i64).unwrap_or(-1);
                let fd = session.open_write(&name, 0, len).unwrap_or_else(|e| fail("openWrite", e));
                let mut dst = crate::bridge::BridgeWriter::new(fd);
                std::io::copy(&mut src, &mut dst).and_then(|_| dst.fsync()).and_then(|_| dst.close()).unwrap_or_else(|e| {
                    eprintln!("rbpm-install: copy {f}: {e}");
                    std::process::exit(1);
                });
            }
            drop(ex); // the scratch copies of a bundle's entries
            let status = StatusReceiver::new();
            session.commit(&status.sender()).unwrap_or_else(|e| fail("commit", e));
            let _ = session.close();
            let got = status.wait_for(1, Duration::from_secs(600));
            let Some(i) = got.last() else {
                eprintln!("rbpm-install: no status within 10 minutes");
                std::process::exit(1);
            };
            let (st, msg, legacy, pkg, sid) = status_of(i);
            println!("status={st} legacy={legacy} package={} session={sid} message={}", pkg.unwrap_or_default(), msg.unwrap_or_default());
            std::process::exit(if st == 0 { 0 } else { 1 });
        }
        "uninstall" if rest.len() == 2 => {
            let installer = pm.installer().unwrap_or_else(|e| fail("getPackageInstaller", e));
            let status = StatusReceiver::new();
            installer.uninstall(&rest[1], &installer_pkg, 0, &status.sender(), user).unwrap_or_else(|e| fail("uninstall", e));
            let got = status.wait_for(1, Duration::from_secs(60));
            let Some(i) = got.last() else {
                eprintln!("rbpm-install: no status within 60 s");
                std::process::exit(1);
            };
            let (st, msg, legacy, pkg, _) = status_of(i);
            println!("status={st} legacy={legacy} package={} message={}", pkg.unwrap_or_default(), msg.unwrap_or_default());
            std::process::exit(if st == 0 { 0 } else { 1 });
        }
        "list" => {
            for p in pm.get_installed_packages(0, user).unwrap_or_else(|e| fail("getInstalledPackages", e)) {
                println!("package:{} versionCode:{}", p.package_name.clone().unwrap_or_default(), p.long_version_code());
            }
        }
        "info" if rest.len() == 2 => match pm.get_package_info(&rest[1], rbpm::consts::GET_ACTIVITIES as i64 | rbpm::consts::GET_PERMISSIONS as i64, user) {
            Ok(Some(p)) => {
                let app = p.application_info.as_ref();
                println!("package:{} versionCode:{} versionName:{}", rest[1], p.long_version_code(), p.version_name.clone().unwrap_or_default());
                println!("uid:{} sourceDir:{}", app.map(|a| a.uid).unwrap_or(-1), app.and_then(|a| a.source_dir.clone()).unwrap_or_default());
                println!("flags:{:#x} privateFlags:{:#x}", app.map(|a| a.flags).unwrap_or(0), app.map(|a| a.private_flags).unwrap_or(0));
                for a in p.activities.unwrap_or_default() {
                    println!("activity:{}", a.component.item.name.unwrap_or_default());
                }
                let gr = p.requested_permissions_flags.clone().unwrap_or_default();
                for (i, r) in p.requested_permissions.unwrap_or_default().into_iter().enumerate() {
                    println!("permission:{r}{}", if gr.get(i).is_some_and(|f| f & 2 != 0) { " granted" } else { "" });
                }
            }
            Ok(None) => {
                eprintln!("rbpm-install: {} is not installed", rest[1]);
                std::process::exit(1);
            }
            Err(e) => fail("getPackageInfo", e),
        },
        "packages" => {
            let hex = |b: &[u8]| rbinstalld::sha256::sha256(b).iter().map(|x| format!("{x:02x}")).collect::<String>();
            let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace(|c: char| (c as u32) < 0x20, " ");
            let flags = rbpm::consts::GET_SIGNATURES as i64 | rbpm::consts::GET_SIGNING_CERTIFICATES as i64;
            let all = pm.get_installed_packages(flags, user).unwrap_or_else(|e| fail("getInstalledPackages", e));
            let mut rows = vec![];
            for p in all {
                let name = p.package_name.clone().unwrap_or_default();
                let app = p.application_info.as_ref();
                let system = app.map(|a| a.flags & 1 != 0).unwrap_or(false);
                let installer = pm.get_install_source_info(&name, user).ok().flatten().and_then(|i| i.installing_package_name.or(i.initiating_package_name)).unwrap_or_default();
                let signer = p.signatures.as_ref().and_then(|s| s.first()).map(|s| hex(&s.0)).unwrap_or_default();
                rows.push(format!(
                    "{{\"package\":\"{}\",\"version_code\":{},\"version_name\":\"{}\",\"system\":{},\"uid\":{},\"source_dir\":\"{}\",\"installed_ms\":{},\"updated_ms\":{},\"signer\":\"{}\",\"installer\":\"{}\"}}",
                    esc(&name),
                    p.long_version_code(),
                    esc(&p.version_name.clone().unwrap_or_default()),
                    system,
                    app.map(|a| a.uid).unwrap_or(-1),
                    esc(&app.and_then(|a| a.source_dir.clone()).unwrap_or_default()),
                    p.first_install_time,
                    p.last_update_time,
                    signer,
                    esc(&installer),
                ));
            }
            println!("[{}]", rows.join(","));
        }
        // docs/GOOGLE.md: the certificates `getPackageInfo(GET_SIGNATURES | GET_SIGNING_CERTIFICATES)` reports (SHA-256 of each; spoofed ones included)
        "sig" if rest.len() == 2 => match pm.get_package_info(&rest[1], rbpm::consts::GET_SIGNATURES as i64 | rbpm::consts::GET_SIGNING_CERTIFICATES as i64, user) {
            Ok(Some(p)) => {
                let hex = |b: &[u8]| rbinstalld::sha256::sha256(b).iter().map(|x| format!("{x:02x}")).collect::<String>();
                for s in p.signatures.unwrap_or_default() {
                    println!("signature:{} len:{}", hex(&s.0), s.0.len());
                }
                println!("signing-info:{}", if p.signing_info.is_some() { "present" } else { "absent" });
            }
            Ok(None) => {
                eprintln!("rbpm-install: {} is not installed", rest[1]);
                std::process::exit(1);
            }
            Err(e) => fail("getPackageInfo", e),
        },
        _ => usage(),
    }
    0
}
