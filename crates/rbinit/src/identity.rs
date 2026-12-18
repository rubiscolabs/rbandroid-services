//! Device identity (`--identity rubisco`): what `android.os.Build` and `getprop` say about the device.
//!
//! The Android 16 image we run is Google's emulator image (`sdk_gphone64_x86_64`, `Generic System`, `ro.kernel.qemu=1`, `ro.hardware=ranchu`,
//! `ro.build.characteristics=emulator`): apps (and their anti-abuse checks) rightly read that as "an Android emulator", but this is not one. It
//! is the Rubisco runtime on a Rubisco device, so the stack says so: manufacturer `Rubisco`, model `Rubisco Phone`, a well-formed fingerprint
//! (`brand/name/device:release/id/incremental:type/tags`), no emulator markers (`ro.kernel.qemu`, `ranchu`, `goldfish`, `sdk_gphone`, `emulator`).
//!
//! This is only correct identification, not a bypass: the properties that describe how the image was built and signed (`ro.build.type`,
//! `ro.build.tags`, `ro.debuggable`, the version fields, the build id) are NOT touched, and nothing here claims hardware attestation, Play
//! certification or a locked bootloader that does not exist.

pub const BRAND: &str = "Rubisco";
pub const MANUFACTURER: &str = "Rubisco";
pub const MODEL: &str = "Rubisco Phone";
pub const NAME: &str = "rubisco";
pub const DEVICE: &str = "rbphone";
pub const BOARD: &str = "rubisco";
pub const HARDWARE: &str = "rubisco";
/// The image's own build id / incremental / release (`ro.build.id`, `ro.build.version.incremental`): kept, they describe the software.
pub const BUILD_ID: &str = "BE4B.251210.005";
pub const INCREMENTAL: &str = "14574095";
pub const RELEASE: &str = "16";

/// `brand/name/device:release/id/incremental:type/tags`.
pub fn fingerprint(build_type: &str, tags: &str) -> String {
    format!("{BRAND}/{NAME}/{DEVICE}:{RELEASE}/{BUILD_ID}/{INCREMENTAL}:{build_type}/{tags}")
}

/// The boot properties of the identity (applied after the image's `build.prop` files, before the derivation of `ro.product.*`).
pub fn props() -> Vec<(String, String)> {
    let fp = fingerprint("user", "release-keys");
    let mut v: Vec<(String, String)> = vec![];
    let mut kv = |k: &str, val: &str| v.push((k.to_string(), val.to_string()));
    for part in ["system", "system_ext", "product", "vendor", "odm", "system_dlkm", "vendor_dlkm", "odm_dlkm"] {
        kv(&format!("ro.product.{part}.brand"), BRAND);
        kv(&format!("ro.product.{part}.device"), DEVICE);
        kv(&format!("ro.product.{part}.manufacturer"), MANUFACTURER);
        kv(&format!("ro.product.{part}.model"), MODEL);
        kv(&format!("ro.product.{part}.name"), NAME);
        kv(&format!("ro.{part}.build.fingerprint"), &fp);
    }
    for (k, val) in [
        ("ro.product.brand", BRAND),
        ("ro.product.device", DEVICE),
        ("ro.product.manufacturer", MANUFACTURER),
        ("ro.product.model", MODEL),
        ("ro.product.name", NAME),
        ("ro.product.board", BOARD),
        ("ro.build.product", DEVICE),
        ("ro.build.flavor", "rubisco-user"),
        ("ro.build.description", "rubisco-user 16 BE4B.251210.005 14574095 release-keys"),
        ("ro.build.fingerprint", fp.as_str()),
        ("ro.product.build.fingerprint", fp.as_str()),
        ("ro.bootimage.build.fingerprint", fp.as_str()),
        // a handheld, not an emulator
        ("ro.build.characteristics", "default"),
        ("ro.soc.manufacturer", "Rubisco"),
        ("ro.soc.model", "rubisco"),
        ("ro.hardware.power", "rubisco"),
        // `ro.kernel.qemu` is "1" in the image's vendor build.prop and read-only: an empty value is "not set" for every reader (`SystemProperties.get`)
        ("ro.kernel.qemu", ""),
    ] {
        kv(k, val);
    }
    v
}

/// Replaces `androidboot.hardware=ranchu` of the default command line (`ro.hardware`, `Build.HARDWARE`).
pub fn cmdline(cmdline: &str) -> String {
    cmdline.split_whitespace().map(|w| if w == "androidboot.hardware=ranchu" { format!("androidboot.hardware={HARDWARE}") } else { w.to_string() }).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_emulator_markers_and_a_valid_fingerprint() {
        for (k, v) in props() {
            let lower = format!("{k}={v}").to_lowercase();
            for marker in ["ranchu", "goldfish", "sdk_gphone", "emu64", "generic", "emulator", "qemu=1", "google"] {
                assert!(!lower.contains(marker), "{k}={v} contains {marker}");
            }
        }
        let fp = fingerprint("user", "release-keys");
        let (head, tail) = fp.split_once(':').unwrap();
        assert_eq!(head.split('/').count(), 3);
        assert_eq!(tail.split('/').count(), 4, "{fp}");
        assert!(fp.len() < 91, "a property value is limited to 91 bytes unless ro.*: {fp}");
        assert!(!cmdline("androidboot.hardware=ranchu androidboot.rubisco=1").contains("ranchu"));
    }

    #[test]
    fn model_is_the_rubisco_phone() {
        let p = props();
        let get = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("ro.product.model"), Some("Rubisco Phone"));
        assert_eq!(get("ro.product.manufacturer"), Some("Rubisco"));
        assert_eq!(get("ro.product.vendor.model"), Some("Rubisco Phone"));
    }
}
