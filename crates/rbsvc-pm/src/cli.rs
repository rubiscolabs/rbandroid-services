//! `rbpm-install` (the CLI behind `src/bin/rbpm-install.rs`, a library function so the VM test can run it from its own binary): a tiny `pm` over binder. Talks to the `package` service of a binder device through
//! `IPackageInstaller` sessions (create, write, commit, wait for the status the service sends to our `IntentSender`).
//!
//! ```text
//! rbpm-install [--device /dev/binder] [--user N] [--installer PKG] install FILE.apk [SPLIT.apk ...]
//! rbpm-install [--device ...] uninstall PACKAGE
//! rbpm-install [--device ...] list
//! rbpm-install [--device ...] info PACKAGE
//! ```
//! Exit status: 0 success, 1 failure reported by the service (status and message are printed), 2 usage, 3 cannot reach the service.

use std::time::Duration;

use rbbinder::ProcessState;

use crate::client::*;

fn usage() -> ! {
    eprintln!("usage: rbpm-install [--device /dev/binder] [--user N] [--installer PKG] (install FILE.apk [SPLIT.apk...] | uninstall PACKAGE | list | info PACKAGE)");
    std::process::exit(2);
}

/// Runs the tool with `args` (without the program name) and returns the exit status.
pub fn run(args: Vec<String>) -> i32 {
    let mut device = String::from("/dev/binder");
    let mut user = 0;
    let mut installer_pkg = String::from("com.android.shell");
    let mut rest: Vec<String> = vec![];
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--device" => device = args.next().unwrap_or_else(|| usage()),
            "--user" => user = args.next().and_then(|u| u.parse().ok()).unwrap_or_else(|| usage()),
            "--installer" => installer_pkg = args.next().unwrap_or_else(|| usage()),
            "-h" | "--help" => usage(),
            _ => rest.push(a),
        }
    }
    if rest.is_empty() {
        usage();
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
        "install" if rest.len() >= 2 => {
            let installer = pm.installer().unwrap_or_else(|e| fail("getPackageInstaller", e));
            let mut params = rbabi_pm::SessionParams::new(rbabi_pm::installer::MODE_FULL_INSTALL);
            params.install_flags |= rbpm::consts::INSTALL_REPLACE_EXISTING | rbpm::consts::INSTALL_ALLOW_TEST; // like `adb install -r -t`: the CTS APKs are testOnly
            let id = installer.create_session(&params, &installer_pkg, user).unwrap_or_else(|e| fail("createSession", e));
            let session = installer.open_session(id).unwrap_or_else(|e| fail("openSession", e));
            for (i, f) in rest[1..].iter().enumerate() {
                let name = if i == 0 { "base.apk".to_string() } else { format!("split_{i}.apk") };
                let mut src = std::fs::File::open(f).unwrap_or_else(|e| {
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
                for a in p.activities.unwrap_or_default() {
                    println!("activity:{}", a.component.item.name.unwrap_or_default());
                }
                for r in p.requested_permissions.unwrap_or_default() {
                    println!("permission:{r}");
                }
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
