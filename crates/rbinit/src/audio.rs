//! Audio for the boot stages (`--audio null|pulse|wav:DIR`, docs/NATIVE.md "Audio"): the real `audioserver` (AudioFlinger + AudioPolicyService,
//! from the image) and OUR audio HAL (`rbaudio-hal`, crates/rbaudio) on the binder of the sandbox.
//!
//! Without them `AudioSystem` never finds `media.audio_flinger`: every `AudioTrack` / OpenSL ES player of a game blocks for seconds and then fails.
//! With them the app gets a real output path; the HAL's backend decides what happens to the samples: `null` discards them (silence, the default of
//! the desktop show: the sandbox must not play on the user's speakers uninvited), `pulse` plays through the host's pipewire-pulse socket (not
//! reachable from the rootless sandbox unless the socket is bound in), `wav:DIR` records them.
//!
//! Sequence (all inside the stage's rbinit): the policy / effects XML of the rbaudio config are installed over the image's emulator ones
//! (`/vendor/etc`: the image describes the ranchu HIDL HAL), the HAL starts in the outer namespace (a glibc binary, like `rbgralloc-hal`) as
//! uid `audioserver`, and `audioserver` starts in the Android root with the groups and the environment init gives it. The service manager must
//! answer `isDeclared` for the HAL's AIDL instances (`RBGRALLOC_EXTRA_VINTF`, see crates/rbgralloc/examples/rbgralloc-sm.rs).

use std::path::{Path, PathBuf};

use crate::android_fs::AndroidEnv;
use crate::svc::{self, Spec};

/// Files of the rbaudio config that replace the image's: (file in the config dir, destination under the Android root).
const CONFIG_FILES: &[(&str, &str)] = &[
    ("audio_policy_configuration.xml", "vendor/etc/audio_policy_configuration.xml"),
    ("audio_policy_volumes.xml", "vendor/etc/audio_policy_volumes.xml"),
    ("default_volume_tables.xml", "vendor/etc/default_volume_tables.xml"),
    ("audio_effects.xml", "vendor/etc/audio_effects.xml"),
    ("audio_effects.xml", "system/etc/audio_effects.xml"),
];

pub struct Audio {
    pub hal: PathBuf,
    pub config_dir: PathBuf,
    /// `null` | `pulse` | `wav:DIR` (the HAL's `--backend`).
    pub backend: String,
}

fn remount(target: &Path, ro: bool) -> std::io::Result<()> {
    let flags = libc::MS_REMOUNT | libc::MS_BIND | if ro { libc::MS_RDONLY } else { 0 };
    crate::sys::mount("none", target, None, flags as u64, None)
}

/// Installs the rbaudio policy / effects XML into the Android root (each partition is a bind mount: remounted read-write for the copy).
pub fn install_config(root: &Path, dir: &Path) -> Vec<String> {
    let mut notes = vec![];
    for part in ["vendor", "system"] {
        let mp = root.join(part);
        let _ = remount(&mp, false);
        for (src, dst) in CONFIG_FILES.iter().filter(|(_, d)| d.starts_with(part)) {
            let to = root.join(dst);
            match std::fs::copy(dir.join(src), &to) {
                Ok(n) => notes.push(format!("audio config: {} -> {} ({n} bytes)", dir.join(src).display(), to.display())),
                Err(e) => notes.push(format!("audio config: {} -> {}: {e}", dir.join(src).display(), to.display())),
            }
        }
        let _ = remount(&mp, true);
    }
    notes
}

/// Starts the HAL and audioserver. Returns their pids.
pub fn start(env: &AndroidEnv, a: &Audio, dev: &str) -> Vec<i32> {
    for n in install_config(&env.cfg.root, &a.config_dir) {
        eprintln!("rbinit: {n}");
    }
    let vol_dir = env.cfg.root.join("vendor/etc");
    // `wav:DIR`: the HAL runs as uid audioserver, the directory is the harness' (/out/audio): it must be able to create its captures there and read `mic.wav`
    if let Some(d) = a.backend.strip_prefix("wav:") {
        let _ = std::fs::create_dir_all(d);
        let _ = crate::sys::chmod(Path::new(d), 0o777);
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let _ = crate::sys::chmod(&e.path(), 0o666);
            }
        }
    }
    let mut pids = vec![];
    // the HAL: outer namespace, like rbgralloc-hal; uid audioserver (1041), groups audio (1005) media (1013)
    let mut hs = Spec::new("rbaudio-hal", &[a.hal.to_str().unwrap(), "--device", dev, "--backend", &a.backend, "--volumes-dir", vol_dir.to_str().unwrap()]);
    hs.uid = 1041;
    hs.gid = 1041;
    hs.groups = vec![1005, 1013];
    hs.env.insert("RUST_BACKTRACE".into(), "1".into());
    // the pulse backend finds its server through $PULSE_SERVER (the sandbox script's relay socket, `--env PULSE_SERVER=unix:/rbs/bridge/pulse`); the HAL starts with a CLEARED
    // environment, so without this it has no socket path and silently never opens a stream: no sound on the phone (found on the OnePlus 6T)
    if let Some(v) = std::env::var_os("PULSE_SERVER") {
        hs.env.insert("PULSE_SERVER".into(), v.to_string_lossy().into_owned());
    }
    match svc::spawn(&hs) {
        Ok(p) => {
            eprintln!("rbinit: rbaudio-hal pid {p} (backend {})", a.backend);
            pids.push(p);
        }
        Err(e) => eprintln!("rbinit: cannot start rbaudio-hal: {e}"),
    }
    // audioserver (frameworks/av/media/audioserver/audioserver.rc): user audioserver, groups audio camera drmrpc media mediadrm net_bt net_bt_admin net_bw_acct wakelock
    let mut s = Spec::new("audioserver", &["/system/bin/audioserver"]);
    s.chroot = Some(env.cfg.root.clone());
    s.root = env.cfg.root.clone();
    s.env = env.env.clone();
    s.uid = 1041;
    s.gid = 1041;
    s.groups = vec![1005, 1006, 1031, 1013, 1038, 3002, 3001, 3006, 3010];
    // AudioFlinger's FastMixer / record pipes are ashmem regions: on kernels without the ashmem driver the memfd shim the zygote gets (`--ashmem-shim`) must be in audioserver too
    if env.cfg.ashmem_shim.is_some() {
        s.env.insert("LD_PRELOAD".into(), "/system/lib64/libashmem_memfd.so".into());
    }
    match svc::spawn(&s) {
        Ok(p) => {
            eprintln!("rbinit: audioserver pid {p}");
            pids.push(p);
        }
        Err(e) => eprintln!("rbinit: cannot start audioserver: {e}"),
    }
    pids
}
