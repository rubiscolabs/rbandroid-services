//! Camera for the sandbox (`--camera-shim FILE`, docs/CAMERA.md "Implemented: the host's camera"): the REAL `cameraserver` (CameraService, from the
//! image) and the image's emulator camera provider HAL (`android.hardware.camera.provider.ranchu`), whose "emulator" is the host's camera daemon.
//!
//! The emulator HAL asks its host for cameras and frames over `qemu_pipe_open_ns("qemud", "camera")`, which is an AF_VSOCK stream to the host
//! (cid 2, port 5000) there. The sandbox has no vsock and no emulator, so the HAL is started with `librbcamera_shim.so` (tools/android/camera-shim)
//! LD_PRELOADed: it turns that one connection into an AF_UNIX connection to `/rbs/bridge/camera`, the sandbox bridge's relay of the host's
//! `rbandroid-camerad` socket (rubisco-os `rbandroid-ng/camera`), which serves the emulator's camera protocol from libcamera. Android never touches
//! the camera hardware: Linux owns it, and only opens it while an Android app does.
//!
//! Sequence: the service manager must say the HAL's AIDL instance is declared ([`VINTF`], through `RBGRALLOC_EXTRA_VINTF`: cameraserver asks the
//! service manager which provider instances exist); the shim goes into `/vendor/lib64` (a vendor executable's linker namespace only preloads
//! libraries under /vendor), next to a copy of the ashmem shim (the HAL's buffers are ashmem regions); the HAL runs as `system` and cameraserver as
//! `cameraserver`, both inside the Android root.

use std::path::{Path, PathBuf};

use crate::android_fs::AndroidEnv;
use crate::svc::{self, Spec};

/// Declared AIDL instances (the image's `android.hardware.camera.provider.ranchu.xml` plus the vendor-facing camera service of cameraserver).
pub const VINTF: &str = "<manifest version=\"1.0\" type=\"device\">\n  <hal format=\"aidl\">\n    <name>android.hardware.camera.provider</name>\n    <version>3</version>\n    <fqname>ICameraProvider/internal/1</fqname>\n  </hal>\n  <hal format=\"aidl\">\n    <name>android.frameworks.cameraservice.service</name>\n    <fqname>ICameraService/default</fqname>\n  </hal>\n</manifest>\n";

/// The HAL and cameraserver binaries (paths inside the Android root).
pub const HAL: &str = "/vendor/bin/hw/android.hardware.camera.provider.ranchu";
pub const CAMERASERVER: &str = "/system/bin/cameraserver";
/// Where the shim finds the host daemon's relay inside the Android root (`--bridge-socket ...:/rbs/bridge/camera:raw:uid=1000` of the sandbox script).
pub const SOCKET: &str = "/rbs/bridge/camera";
const SHIM_NAME: &str = "librbcamera_shim.so";
/// `media.camera.proxy` stand-in (tools/android/camera-shim/camproxy.c), next to the shim in the outer namespace.
const PROXY_NAME: &str = "rbcamproxy";

pub struct Camera {
    /// The shim as rbinit sees it (`/rbs/librbcamera_shim.so`).
    pub shim: PathBuf,
}

/// Is there a camera stack in this image (the HAL and cameraserver)?
pub fn present(env: &AndroidEnv) -> bool {
    env.host(HAL).exists() && env.host(CAMERASERVER).exists()
}

/// Writes the VINTF fragment for the service manager; returns its path.
pub fn write_vintf() -> Option<String> {
    let f = "/tmp/rb-camera-vintf.xml";
    std::fs::write(f, VINTF).ok().map(|_| f.to_string())
}

fn remount(target: &Path, ro: bool) -> std::io::Result<()> {
    let flags = libc::MS_REMOUNT | libc::MS_BIND | if ro { libc::MS_RDONLY } else { 0 };
    crate::sys::mount("none", target, None, flags as u64, None)
}

fn copy_note(notes: &mut Vec<String>, from: &Path, to: &Path, mode: Option<u32>) {
    match std::fs::copy(from, to) {
        Ok(n) => {
            if let Some(m) = mode {
                let _ = crate::sys::chmod(to, m);
            }
            notes.push(format!("camera: {} -> {} ({n} bytes)", from.display(), to.display()));
        }
        Err(e) => notes.push(format!("camera: {} -> {}: {e}", from.display(), to.display())),
    }
}

/// Copies the shims and the `media.camera.proxy` stand-in into the vendor partition (a bind mount: remounted read-write for the copy).
pub fn install(env: &AndroidEnv, cam: &Camera) -> Vec<String> {
    let mut notes = vec![];
    let vendor = env.cfg.root.join("vendor");
    let _ = remount(&vendor, false);
    copy_note(&mut notes, &cam.shim, &vendor.join("lib64").join(SHIM_NAME), None);
    if let Some(a) = &env.cfg.ashmem_shim {
        copy_note(&mut notes, a, &vendor.join("lib64/libashmem_memfd.so"), None);
    }
    copy_note(&mut notes, &cam.shim.with_file_name(PROXY_NAME), &vendor.join("bin").join(PROXY_NAME), Some(0o755));
    let _ = remount(&vendor, true);
    notes
}

/// Starts the provider HAL and cameraserver. Returns their pids.
pub fn start(env: &AndroidEnv, cam: &Camera) -> Vec<i32> {
    for n in install(env, cam) {
        eprintln!("rbinit: {n}");
    }
    let mut pids = vec![];
    // the HAL (vendor.camera-provider-ranchu: user system, group system)
    let mut h = Spec::new("camera-provider", &[HAL]);
    h.chroot = Some(env.cfg.root.clone());
    h.root = env.cfg.root.clone();
    h.env = env.env.clone();
    h.uid = 1000;
    h.gid = 1000;
    h.groups = vec![1000];
    let mut pre = vec![];
    if env.cfg.ashmem_shim.is_some() {
        pre.push("/vendor/lib64/libashmem_memfd.so");
    }
    pre.push("/vendor/lib64/librbcamera_shim.so");
    h.env.insert("LD_PRELOAD".into(), pre.join(":"));
    h.env.insert("RB_CAMERA_SOCK".into(), SOCKET.into());
    match svc::spawn(&h) {
        Ok(p) => {
            eprintln!("rbinit: camera provider HAL pid {p}");
            pids.push(p);
        }
        Err(e) => eprintln!("rbinit: cannot start the camera provider HAL: {e}"),
    }
    // `media.camera.proxy`: without it cameraserver answers every connect with "Camera disabled by device policy" (camproxy.c)
    let mut x = Spec::new("rbcamproxy", &["/vendor/bin/rbcamproxy"]);
    x.chroot = Some(env.cfg.root.clone());
    x.root = env.cfg.root.clone();
    x.env = env.env.clone();
    x.uid = 1047;
    x.gid = 1047;
    x.groups = vec![1047];
    match svc::spawn(&x) {
        Ok(p) => {
            eprintln!("rbinit: rbcamproxy pid {p}");
            pids.push(p);
        }
        Err(e) => eprintln!("rbinit: cannot start rbcamproxy: {e}"),
    }
    // cameraserver (frameworks/av/camera/cameraserver/cameraserver.rc): user cameraserver, groups audio camera input drmrpc
    let mut s = Spec::new("cameraserver", &[CAMERASERVER]);
    s.chroot = Some(env.cfg.root.clone());
    s.root = env.cfg.root.clone();
    s.env = env.env.clone();
    s.uid = 1047;
    s.gid = 1047;
    s.groups = vec![1005, 1006, 1004, 1031];
    if env.cfg.ashmem_shim.is_some() {
        s.env.insert("LD_PRELOAD".into(), "/system/lib64/libashmem_memfd.so".into());
    }
    match svc::spawn(&s) {
        Ok(p) => {
            eprintln!("rbinit: cameraserver pid {p}");
            pids.push(p);
        }
        Err(e) => eprintln!("rbinit: cannot start cameraserver: {e}"),
    }
    pids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vintf_fragment_declares_the_hal_instance_cameraserver_asks_for() {
        // the instance the emulator HAL registers (its own manifest fragment: ICameraProvider/internal/1) and cameraserver's vendor-facing service
        assert!(VINTF.contains("<name>android.hardware.camera.provider</name>"));
        assert!(VINTF.contains("<fqname>ICameraProvider/internal/1</fqname>"));
        assert!(VINTF.contains("<fqname>ICameraService/default</fqname>"));
        assert_eq!(VINTF.matches("<hal format=\"aidl\">").count(), VINTF.matches("</hal>").count());
    }
}
