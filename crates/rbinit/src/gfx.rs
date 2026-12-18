//! Graphics policy of the boot: which GL/Vulkan the apps may use (docs/SYSTEM.md "GL in the VM and on the phone").
//!
//! * [`Gfx::Software`] (the VM rig, the default of `rbinit boot`): the host has no GPU and the Android 16 image has NO software GL
//!   (its only drivers are ranchu/gfxstream, which need the emulator's host renderer; ANGLE in the image is Vulkan-only).
//!   Every window therefore draws with Skia's CPU canvas: the package manager reports no `FLAG_HARDWARE_ACCELERATED`
//!   (`RB_PM_SOFTWARE_UI=1` for the process hosting it, see `rbpm::consts::software_ui_forced`), so no app ever starts
//!   `RenderThread`/EGL, and the properties below tell libraries and apps that there is no GL.
//! * [`Gfx::Native`] (the phone, `--gfx native`): nothing is overridden; the real GPU is reached through Mesa (`ro.hardware.egl=mesa`,
//!   `ro.hardware.vulkan=freedreno`) over the Rubisco gralloc. The launcher of the phone image sets those properties itself.
//! * [`Gfx::Vulkan`] (`--gfx vulkan`, docs/SYSTEM.md "Rendering"): OUR Mesa build for bionic (`android/mesa/build.sh`: radv on the
//!   laptop, turnip on the phone) is the only GPU driver. Vulkan HAL `vulkan.<hal>.so` (`ro.hardware.vulkan`, `--vulkan-hal`, default
//!   `radv`) reached through the image's own `libvulkan.so`; HWUI draws with Skia-Vulkan; GLES (Skia-GL users, `GLSurfaceView`, Flutter's GL,
//!   WebView) goes through the image's ANGLE (`libEGL_angle.so`, `libGLESv2_angle.so`) on top of that Vulkan. Buffers come from rbgralloc.
//!   The software UI policy is OFF (apps keep `FLAG_HARDWARE_ACCELERATED`). The driver tree is layered over `/vendor` by
//!   [`mount_vendor_overlay`] (`--vendor-overlay DIR`, repeatable, DIR laid out like /vendor: `android/mesa/out/<arch>/vendor`).

/// Which graphics stack the apps get.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Gfx {
    #[default]
    Software,
    Native,
    /// Our Mesa Vulkan driver + ANGLE for GLES + Skia-Vulkan (see the module doc).
    Vulkan,
}

/// Vulkan HAL name of the laptop (radv) build: `ro.hardware.vulkan`, file `vulkan.radv.so`. The phone's turnip build is `freedreno`.
pub const DEFAULT_VULKAN_HAL: &str = "radv";

impl Gfx {
    pub fn parse(s: &str) -> Option<Gfx> {
        match s {
            "software" | "sw" | "cpu" => Some(Gfx::Software),
            "native" | "gpu" | "hw" => Some(Gfx::Native),
            "vulkan" | "vk" | "mesa" => Some(Gfx::Vulkan),
            _ => None,
        }
    }

    /// Properties added to the boot's `--set` overrides (applied last, they win over the image's build.prop; `--set` given on the
    /// command line wins over these because it is pushed first).
    pub fn props(self) -> Vec<(String, String)> {
        self.props_with_hal(DEFAULT_VULKAN_HAL)
    }

    /// [`Gfx::props`] with the name of the Vulkan HAL of [`Gfx::Vulkan`] (`vulkan.<hal>.so`).
    pub fn props_with_hal(self, hal: &str) -> Vec<(String, String)> {
        let kv = |k: &str, v: &str| (k.to_string(), v.to_string());
        match self {
            Gfx::Software => vec![
                kv("ro.rubisco.gfx", "software"),
                // no GL ES: libraries that ask (`ro.opengles.version` is the encoded version, 0 = none) and apps that read
                // `ActivityManager.getDeviceConfigurationInfo().reqGlEsVersion` see a device without GL
                kv("ro.opengles.version", "0"),
                // if some process nevertheless starts HWUI, ask for the pipeline that fails earliest instead of probing Vulkan
                kv("debug.hwui.renderer", "skiagl"),
                kv("ro.hwui.use_vulkan", "false"),
            ],
            Gfx::Native => vec![kv("ro.rubisco.gfx", "native")],
            Gfx::Vulkan => {
                let mut v = vec![
                kv("ro.rubisco.gfx", "vulkan"),
                // libvulkan.so (the image's loader) opens `vulkan.<ro.hardware.vulkan>.so` from the sphal namespace (/vendor/lib64/hw)
                kv("ro.hardware.vulkan", hal),
                // HWUI: Skia on Vulkan (`Properties::useVulkan` reads ro.hwui.use_vulkan, the renderer is chosen by debug.hwui.renderer)
                kv("ro.hwui.use_vulkan", "true"),
                kv("debug.hwui.renderer", "skiavk"),
                // GLES for everything that still wants it: libEGL loads libEGL_angle.so (ANGLE of the image, Vulkan backend) when
                // ro.hardware.egl=angle. 0x30002 = GLES 3.2 (what ANGLE-on-Vulkan reports on a driver with the full feature set).
                kv("ro.hardware.egl", "angle"),
                kv("ro.opengles.version", "196610"),
                ];
                // PanVK (the Pixel 9a's Mali): WebView's in-process GPU thread (Chrome_InProcGp, ANGLE on Vulkan) died with SIGSEGV 0x48 in
                // panvk_v11_cmd_init_render_state (panvk_vX_cmd_draw.c, render_state_set_color_attachment): get_ms2ss_image_view() returns
                // iview->ms_views[idx] for VK_EXT_multisampled_render_to_single_sampled, which is NULL for a sample count PanVK made no ms image
                // for (the assert is compiled out), and `iview->vk.image` dereferences it. ANGLE (Skia's MSAA through EXT_multisampled_render_to_texture)
                // hit it when Google's sign-in page changed, killing com.google.android.gms:ui. ANGLE reads its feature overrides from
                // debug.angle.feature_overrides_disabled (colon separated, value <= 91 bytes): without this feature ANGLE emulates the extension
                // with an MSAA renderbuffer + resolve. See docs/SYSTEM.md F65b.
                if hal == "panfrost" {
                    v.push(kv("debug.angle.feature_overrides_disabled", "supportsMultisampledRenderToSingleSampled"));
                }
                v
            }
        }
    }

    /// Environment of the process hosting the package manager (rbserver).
    pub fn rbserver_env(self) -> Vec<(String, String)> {
        match self {
            Gfx::Software => vec![("RB_PM_SOFTWARE_UI".to_string(), "1".to_string())],
            Gfx::Native | Gfx::Vulkan => vec![],
        }
    }
}

/// Layer the driver trees `dirs` (each laid out like `/vendor`: `lib64/hw/vulkan.radv.so`, `share/libdrm/amdgpu.ids`) over `root/vendor`
/// with a read-only overlayfs, in rbinit's own mount namespace (nothing on the image is modified: it is the same mechanism a real
/// device uses for a vendor partition, minus the partition). The first directory wins. `root/vendor` must already be the (read-only)
/// bind of the image's vendor. Retries with `userxattr` when the plain mount is refused (user namespaces: the rbnative sandbox).
pub fn mount_vendor_overlay(root: &std::path::Path, dirs: &[std::path::PathBuf]) -> std::io::Result<()> {
    if dirs.is_empty() {
        return Ok(());
    }
    let target = root.join("vendor");
    let mut lower = String::new();
    for d in dirs {
        let d = std::fs::canonicalize(d).map_err(|e| std::io::Error::new(e.kind(), format!("vendor overlay {}: {e}", d.display())))?;
        if d.to_string_lossy().contains([':', ',']) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "vendor overlay path with ':' or ','"));
        }
        lower.push_str(&d.to_string_lossy());
        lower.push(':');
    }
    // a lowerdir naming the mount point itself is resolved before the new mount covers it
    lower.push_str(&target.to_string_lossy());
    // WRITABLE overlay with a private tmpfs upper layer, then read-only again at the MOUNT level (like the other partitions): the image and the
    // driver tree are never modified, and whoever installs more into /vendor later (rbgralloc-sm: mapper.rubisco.so + the VINTF fragment) does
    // what it does for a plain /vendor: remounts the bind read-write for the copy and read-only again. A superblock mounted read-only
    // (the first version of this function) made that `INSTALL FAILED: Read-only file system`.
    let up_root = std::path::Path::new("/run/rb-vendor-upper");
    let upper = up_root.join("upper");
    let work = up_root.join("work");
    let writable = (|| -> std::io::Result<()> {
        crate::sys::mount_fs("tmpfs", up_root, "tmpfs", (libc::MS_NOSUID | libc::MS_NODEV) as u64, Some("mode=0755,size=64m"))?;
        crate::sys::mkdir_p(&upper, 0o755)?;
        crate::sys::mkdir_p(&work, 0o755)
    })();
    if writable.is_ok() {
        let data = format!("lowerdir={lower},upperdir={},workdir={}", upper.display(), work.display());
        let r = crate::sys::mount("overlay", &target, Some("overlay"), 0, Some(&data)).or_else(|_| crate::sys::mount("overlay", &target, Some("overlay"), 0, Some(&format!("{data},userxattr"))));
        if r.is_ok() {
            return crate::sys::remount_ro(&target);
        }
        eprintln!("rbinit: vendor overlay: writable upper layer refused ({}): read-only overlay, rbgralloc-sm cannot install into it", r.unwrap_err());
    }
    let flags = libc::MS_RDONLY as u64;
    crate::sys::mount("overlay", &target, Some("overlay"), flags, Some(&format!("lowerdir={lower}")))
        .or_else(|_| crate::sys::mount("overlay", &target, Some("overlay"), flags, Some(&format!("lowerdir={lower},userxattr"))))
        // The kernel stacks overlayfs two deep: on the phone's image the Android tree is on composefs (an overlay) and the sandbox's own /vendor is an
        // overlay of it, so a third one is refused ("maximum fs stacking depth exceeded"). /vendor is already a private writable layer there: copy the
        // driver files into it (a few MB) instead of stacking.
        .or_else(|e| {
            eprintln!("rbinit: vendor overlay: {e}: copying the driver files into /vendor instead");
            copy_into_vendor(&target, dirs)
        })
}

/// The files of each directory of `dirs` (first wins) copied into `target` (`/vendor`, a private writable layer), which is remounted writable for it
/// and read-only again.
fn copy_into_vendor(target: &std::path::Path, dirs: &[std::path::PathBuf]) -> std::io::Result<()> {
    fn copy_tree(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            let (from, to) = (e.path(), dst.join(e.file_name()));
            let ft = e.file_type()?;
            if ft.is_dir() {
                copy_tree(&from, &to)?;
            } else if ft.is_symlink() {
                let _ = std::fs::remove_file(&to);
                std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
            } else {
                let _ = std::fs::remove_file(&to);
                std::fs::copy(&from, &to)?;
            }
        }
        Ok(())
    }
    let rw = libc::MS_REMOUNT | libc::MS_BIND;
    crate::sys::mount("none", target, None, rw as u64, None).map_err(|e| std::io::Error::new(e.kind(), format!("remount {} writable: {e}", target.display())))?;
    let mut r = Ok(());
    // later directories first, so that the first directory's files win
    for d in dirs.iter().rev() {
        if let Err(e) = copy_tree(d, target) {
            r = Err(std::io::Error::new(e.kind(), format!("copy {} into {}: {e}", d.display(), target.display())));
            break;
        }
    }
    let ro = crate::sys::mount("none", target, None, (rw | libc::MS_RDONLY) as u64, None);
    r.and(ro)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_overlay() {
        assert_eq!(Gfx::parse("software"), Some(Gfx::Software));
        assert_eq!(Gfx::parse("native"), Some(Gfx::Native));
        assert_eq!(Gfx::parse("vulkan"), Some(Gfx::Vulkan));
        assert_eq!(Gfx::parse("x"), None);
        assert_eq!(Gfx::default(), Gfx::Software);
        assert!(Gfx::Software.props().iter().any(|(k, v)| k == "ro.rubisco.gfx" && v == "software"));
        assert_eq!(Gfx::Software.rbserver_env(), vec![("RB_PM_SOFTWARE_UI".to_string(), "1".to_string())]);
        assert!(Gfx::Native.rbserver_env().is_empty());
        // vulkan: no software policy, our HAL, HWUI on Skia-Vulkan, GLES from ANGLE
        assert!(Gfx::Vulkan.rbserver_env().is_empty());
        let v = Gfx::Vulkan.props_with_hal("freedreno");
        for (k, want) in [("ro.hardware.vulkan", "freedreno"), ("ro.hwui.use_vulkan", "true"), ("debug.hwui.renderer", "skiavk"), ("ro.hardware.egl", "angle")] {
            assert!(v.iter().any(|(pk, pv)| pk == k && pv == want), "{k}");
        }
        assert!(Gfx::Vulkan.props().iter().any(|(k, v)| k == "ro.hardware.vulkan" && v == "radv"));
    }

    /// `mount_vendor_overlay` for real: needs a mount namespace, so it is ignored by default. Run it rootless with
    /// `cargo test -p rbinit --lib --no-run` then `RB_OVL_TMP=$PWD/android/work/ovl-test unshare -Urm <the printed test binary> vendor_overlay --ignored`
    /// (run through `unshare -Urm cargo test` the mount is refused with ENODEV; the test binary itself passes).
    #[test]
    #[ignore]
    fn vendor_overlay_layers_over_the_image_vendor() {
        let base = std::path::PathBuf::from(std::env::var("RB_OVL_TMP").expect("RB_OVL_TMP"));
        let _ = std::fs::remove_dir_all(&base);
        let (root, a, b) = (base.join("root"), base.join("a"), base.join("b"));
        for d in [root.join("vendor/lib64/hw"), a.join("lib64/hw"), b.join("lib64/hw")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(root.join("vendor/lib64/hw/gralloc.default.so"), "image").unwrap();
        std::fs::write(a.join("lib64/hw/vulkan.radv.so"), "radv").unwrap();
        std::fs::write(b.join("lib64/hw/vulkan.radv.so"), "second").unwrap();
        std::fs::write(b.join("lib64/hw/mapper.rubisco.so"), "mapper").unwrap();
        mount_vendor_overlay(&root, &[a, b]).expect("overlay mount (run inside `unshare -Urm`)");
        let rd = |n: &str| std::fs::read_to_string(root.join("vendor/lib64/hw").join(n)).unwrap();
        assert_eq!(rd("gralloc.default.so"), "image", "the image's own files stay");
        assert_eq!(rd("vulkan.radv.so"), "radv", "the first directory wins");
        assert_eq!(rd("mapper.rubisco.so"), "mapper");
        assert!(std::fs::write(root.join("vendor/lib64/hw/x"), "w").is_err(), "read-only");
    }
}
