//! `rbgralloc-sm`: the boot stages' service manager with the graphics HAL pair added. A drop-in for `rbsmtrace` (same
//! arguments: `--device PATH [--quiet-add]`, so `RB_SM_BIN=...` of `tools/android/boot/run-stage.sh` swaps it in) that
//!
//! 1. installs `mapper.rubisco.so` (`$RBGRALLOC_MAPPER`) as `<root>/vendor/lib64/hw/mapper.rubisco.so` and the VINTF fragment
//!    as `<root>/vendor/etc/vintf/manifest/android.hardware.graphics.rbgralloc.xml` (the image's /vendor is a read-only
//!    bind mount in rbinit's namespace: it is remounted read-write for the copy, as rbinit does for apex-info-list.xml),
//! 2. becomes the context manager of the device with `isDeclared` answers from that fragment (`rbsm` + [`FragmentDeclared`]),
//! 3. starts `$RBGRALLOC_HAL` (`rbgralloc-hal`) as uid 1000 on the same device, which registers `IAllocator/default`.
//!
//! Environment: `RBGRALLOC_ROOT` (default `/aroot`, the Android root as rbinit mounts it), `RBGRALLOC_MAPPER`,
//! `RBGRALLOC_HAL`. Every `isDeclared` question is logged (`rbgralloc-sm: isDeclared(name) = bool`).

#[path = "support/declared.rs"]
mod declared;

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rbbinder::ProcessState;

fn mount_remount(target: &Path, ro: bool) -> std::io::Result<()> {
    let t = CString::new(target.as_os_str().as_encoded_bytes()).unwrap();
    let flags = libc::MS_REMOUNT | libc::MS_BIND | if ro { libc::MS_RDONLY } else { 0 };
    // SAFETY: remount of an existing bind mount, valid C string.
    if unsafe { libc::mount(std::ptr::null(), t.as_ptr(), std::ptr::null(), flags, std::ptr::null()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn install(root: &Path, mapper: &Path) -> std::io::Result<()> {
    let vendor = root.join("vendor");
    mount_remount(&vendor, false)?;
    let r = (|| {
        let lib = vendor.join("lib64/hw/mapper.rubisco.so");
        std::fs::copy(mapper, &lib)?;
        std::fs::set_permissions(&lib, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        let man = vendor.join("etc/vintf/manifest");
        std::fs::create_dir_all(&man)?;
        std::fs::write(man.join("android.hardware.graphics.rbgralloc.xml"), declared::FRAGMENT)?;
        Ok(())
    })();
    let _ = mount_remount(&vendor, true);
    r
}

fn main() {
    let mut device = String::from("/dev/binder");
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--device" => device = a.next().expect("--device needs a path"),
            "--quiet-add" => {}
            _ => {
                eprintln!("usage: rbgralloc-sm [--device PATH] [--quiet-add]");
                std::process::exit(2);
            }
        }
    }
    let root = PathBuf::from(std::env::var("RBGRALLOC_ROOT").unwrap_or_else(|_| "/aroot".into()));
    let mapper = std::env::var("RBGRALLOC_MAPPER").unwrap_or_else(|_| "/rbs/mapper.rubisco.so".into());
    let hal = std::env::var("RBGRALLOC_HAL").unwrap_or_else(|_| "/rbs/rbgralloc-hal".into());
    match install(&root, Path::new(&mapper)) {
        Ok(()) => eprintln!("rbgralloc-sm: installed {mapper} as {}/vendor/lib64/hw/mapper.rubisco.so (+ the VINTF fragment)", root.display()),
        Err(e) => eprintln!("rbgralloc-sm: INSTALL FAILED: {e}"),
    }
    let ps = ProcessState::open(&device, 0).unwrap_or_else(|e| {
        eprintln!("rbgralloc-sm: cannot open {device}: {e}");
        std::process::exit(1);
    });
    // RBGRALLOC_EXTRA_VINTF=FILE[:FILE...]: more VINTF fragments whose AIDL instances are declared (the audio HAL: `isDeclared` decides whether
    // audioserver takes the AIDL HAL, crates/rbaudio/config/vintf_manifest_rbaudio.xml)
    let extra: Vec<String> = std::env::var("RBGRALLOC_EXTRA_VINTF")
        .unwrap_or_default()
        .split(':')
        .filter(|p| !p.is_empty())
        .filter_map(|p| match std::fs::read_to_string(p) {
            Ok(x) => Some(x),
            Err(e) => {
                eprintln!("rbgralloc-sm: extra VINTF fragment {p}: {e}");
                None
            }
        })
        .collect();
    let sm = rbsm::ServiceManager::with_declared(declared::FragmentDeclared::new(&extra, true));
    if let Err(e) = ps.become_context_manager(Arc::new(sm)) {
        eprintln!("rbgralloc-sm: cannot become the context manager of {device}: {e}");
        std::process::exit(1);
    }
    eprintln!("rbservicemanager: serving {device} (rbsm + rbgralloc declared set)");
    // the allocator: its own process, uid 1000 like system_server's neighbours, trace on (every allocation is evidence). It drops to 1000
    // itself (`--uid/--gid`, setuid only): `Command::uid` would also clear the supplementary groups, and rbnative --gpu relies on the host's
    // `video` group staying in the allocator's credentials to open /dev/dma_heap/system (docs/NATIVE.md)
    match std::process::Command::new(&hal).args(["--device", &device, "--trace", "--uid", "1000", "--gid", "1000"]).spawn() {
        Ok(c) => eprintln!("rbgralloc-sm: started {hal} pid {}", c.id()),
        Err(e) => eprintln!("rbgralloc-sm: cannot start {hal}: {e}"),
    }
    ps.join_thread_pool();
}
