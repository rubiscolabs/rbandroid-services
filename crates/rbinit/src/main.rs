//! `rbinit boot --stage N [options]` (run it in the VM: `tools/android/boot/run-stage.sh N`)
//! `rbinit zyclient --socket PATH` (internal: the system_server-side zygote handshake, run as uid 1000)

use rbinit::boot::{self, Opts};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("sysserver") => std::process::exit(boot::sysserver(&args[1..])),
        Some("zyclient") => std::process::exit(boot::zyclient(&args[1..])),
        Some("boot") => {
            if let Some(fd) = std::env::var("RB_WAYLAND_FD").ok().and_then(|v| v.parse::<i32>().ok()) {
                // the compositor socket `rbnative --wayland` connected: no child of ours may inherit it except rbserver (boot.rs)
                // SAFETY: fcntl on an inherited fd.
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
            let mut o = Opts { zygote_timeout: 120, stage7_secs: 30, feature_count: 188, ..Default::default() };
            o.stage = 1;
            let mut it = args[1..].iter();
            let mut vulkan_hal: Option<String> = None;
            let mut identity = false;
            let val = |it: &mut std::slice::Iter<String>, n: &str| it.next().cloned().unwrap_or_else(|| usage(&format!("{n} needs a value")));
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--stage" => o.stage = val(&mut it, a).parse().unwrap_or_else(|_| usage("bad --stage")),
                    "--root-src" => o.cfg.root_src = val(&mut it, a).into(),
                    "--root" => o.cfg.root = val(&mut it, a).into(),
                    "--data" => o.cfg.data_src = Some(val(&mut it, a).into()),
                    "--classpaths-env" => o.cfg.classpaths_env = Some(val(&mut it, a).into()),
                    "--ashmem-shim" => o.cfg.ashmem_shim = Some(val(&mut it, a).into()),
                    "--native-shim" => o.cfg.native_shim = Some(val(&mut it, a).into()),
                    "--no-derive-classpath" => o.cfg.skip_derive_classpath = true,
                    "--cmdline" => o.cfg.cmdline = val(&mut it, a),
                    "--set" => {
                        let kv = val(&mut it, a);
                        let (k, v) = kv.split_once('=').unwrap_or_else(|| usage("--set k=v"));
                        o.cfg.props.push((k.into(), v.into()));
                    }
                    "--identity" => match val(&mut it, a).as_str() {
                        "rubisco" => {
                            identity = true;
                        }
                        "image" => {}
                        _ => usage("--identity rubisco|image"),
                    },
                    "--gfx" => o.gfx = rbinit::gfx::Gfx::parse(&val(&mut it, a)).unwrap_or_else(|| usage("--gfx software|native|vulkan")),
                    "--vulkan-hal" => vulkan_hal = Some(val(&mut it, a)),
                    "--vendor-overlay" => o.cfg.vendor_overlay.push(val(&mut it, a).into()),
                    "--zygote-arg" => o.zygote_args.push(val(&mut it, a)),
                    "--zygote-timeout" => o.zygote_timeout = val(&mut it, a).parse().unwrap_or(120),
                    "--rbservicemanager" => o.rbservicemanager = Some(val(&mut it, a).into()),
                    "--rbserver" => o.rbserver = Some(val(&mut it, a).into()),
                    "--apk" => o.apk = Some(val(&mut it, a).into()),
                    "--rbinstalld" => o.rbinstalld = Some(val(&mut it, a).into()),
                    "--rbpm-install" => o.rbpm_install = Some(val(&mut it, a).into()),
                    "--rbtest" => o.rbtest = Some(val(&mut it, a).into()),
                    "--hwservicemanager" => o.hwsm = true,
                    "--rbhwcodec" => o.rbhwcodec = Some(val(&mut it, a).into()),
                    "--audio" => o.audio = Some(val(&mut it, a)),
                    "--camera-shim" => o.camera_shim = Some(val(&mut it, a).into()),
                    "--rbaudio-hal" => o.rbaudio_hal = Some(val(&mut it, a).into()),
                    "--grant" => o.grants.push(val(&mut it, a)),
                    "--audio-config" => o.audio_config = Some(val(&mut it, a).into()),
                    "--install-apk" => o.install_apks.push(val(&mut it, a).into()),
                    "--launch-extra" => o.launch_extra.push(val(&mut it, a)),
                    "--ext-apk" => o.ext_apks.push(val(&mut it, a).into()),
                    "--ext-bundle" => o.ext_bundles.push(val(&mut it, a).into()),
                    "--install-arg" => o.install_args.push(val(&mut it, a).into()),
                    "--app" => o.apps.push(val(&mut it, a)),
                    "--boot-broadcasts" => o.boot_broadcasts = Some(val(&mut it, a) != "0"),
                    "--stage7-secs" => o.stage7_secs = val(&mut it, a).parse().unwrap_or(30),
                    "--app-script" => o.app_scripts.push(val(&mut it, a)),
                    "--session-apk" => o.session_apks.push(val(&mut it, a).into()),
                    "--net" => o.net = true,
                    "--oracle" => o.oracle = true,
                    "--autofill" => o.autofill = true,
                    "--desk" => o.desk = true,
                    "--rbdesk-probe" => o.rbdesk_probe = Some(val(&mut it, a).into()),
                    "--oracle-no-probes" => o.oracle_no_probes = true,
                    "--oracle-secs" => o.oracle_secs = val(&mut it, a).parse().unwrap_or(900),
                    "--rbtrace" => o.rbtrace = Some(val(&mut it, a).into()),
                    "--record" => o.record = Some(val(&mut it, a).into()),
                    "--rbserver-arg" => o.rbserver_args.push(val(&mut it, a)),
                    "--rbserver-env" => {
                        let kv = val(&mut it, a);
                        match kv.split_once('=') {
                            Some((k, v)) => o.rbserver_env.push((k.to_string(), v.to_string())),
                            None => usage("--rbserver-env needs KEY=VALUE"),
                        }
                    }
                    "--vpn-conf" => o.vpn_conf = Some(val(&mut it, a).into()),
                    "--feature-count" => o.feature_count = val(&mut it, a).parse().unwrap_or(300),
                    "--keep" => o.keep = val(&mut it, a).parse().unwrap_or(0),
                    _ => usage(&format!("unknown option {a}")),
                }
            }
            // the device identity goes FIRST: explicit `--set` and the graphics policy come after it and win
            if identity {
                let mut ip = rbinit::identity::props();
                ip.retain(|(k, _)| !o.cfg.props.iter().any(|(ek, _)| ek == k));
                ip.extend(std::mem::take(&mut o.cfg.props));
                o.cfg.props = ip;
                o.cfg.cmdline = rbinit::identity::cmdline(&o.cfg.cmdline);
            }
            // graphics overlay: properties of the chosen policy; explicit `--set` (already in o.cfg.props) wins because later overrides replace earlier ones only when pushed later
            let mut gp = o.gfx.props_with_hal(vulkan_hal.as_deref().unwrap_or(rbinit::gfx::DEFAULT_VULKAN_HAL));
            gp.retain(|(k, _)| !o.cfg.props.iter().any(|(ek, _)| ek == k));
            o.cfg.props.extend(gp);
            std::process::exit(boot::run(&o));
        }
        _ => usage(""),
    }
}

fn usage(m: &str) -> ! {
    if !m.is_empty() {
        eprintln!("rbinit: {m}");
    }
    eprintln!(
        "usage: rbinit boot [--stage N] [--root-src DIR] [--root DIR] [--data DIR] [--classpaths-env FILE] [--no-derive-classpath]
                   [--cmdline STR] [--set k=v]... [--gfx software|native|vulkan] [--vulkan-hal NAME] [--vendor-overlay DIR]... [--zygote-arg A]... [--zygote-timeout S] [--keep S]
                   [--rbservicemanager BIN] [--rbserver BIN] [--rbinstalld BIN] [--rbpm-install BIN] [--rbtest BIN] [--rbserver-arg A]... [--apk APK]
                   [--install-apk APK]... [--ext-apk APK]... [--app PKG]... [--stage7-secs S] [--boot-broadcasts 0|1]
       rbinit zyclient --socket PATH"
    );
    std::process::exit(2)
}
