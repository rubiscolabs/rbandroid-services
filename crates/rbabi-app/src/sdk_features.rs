//! The SDK-defined system features in the order of `PackageManager.maybeGetSdkFeatureIndex` (Android 16 QPR2, google_apis_playstore x86_64:
//! `com.android.internal.pm.SystemFeaturesMetadata`, 188 names, generated at build time).
//!
//! `SystemFeaturesMetadata` keeps the names in an `android.util.ArraySet` and the index is `ArraySet.indexOf(name)`: the position by
//! `String.hashCode()` (signed, ascending; no collisions among the 188). The table below was derived from `framework.jar`'s
//! `SystemFeaturesMetadata.<clinit>` (dexdump) with exactly that ordering (`tools/android/sdk_features.py` redoes it). An app process
//! answers `hasSystemFeature` of these features ONLY from the `applicationSharedMemory` array (`SystemFeaturesCache`), never by asking
//! the package manager, so every entry that is not filled in reads as "feature missing" there.

use crate::bindapp::SDK_FEATURE_COUNT;

pub const SDK_FEATURES: [&str; SDK_FEATURE_COUNT] = [
    "android.hardware.sensor.proximity",
    "android.software.dream_overlay",
    "android.hardware.rotaryencoder.lowres",
    "android.software.leanback_only",
    "android.software.adoptable_storage",
    "android.hardware.telephony.ims.singlereg",
    "android.hardware.sensor.accelerometer",
    "android.software.controls",
    "android.hardware.faketouch",
    "android.software.telecom",
    "android.hardware.faketouch.multitouch.distinct",
    "android.hardware.telephony.subscription",
    "android.software.contextualsearch",
    "android.hardware.telephony.euicc",
    "android.hardware.reboot_escrow",
    "android.hardware.broadcastradio",
    "android.hardware.usb.accessory",
    "android.hardware.hdmi.cec",
    "android.hardware.telephony.cdma",
    "android.hardware.telephony.data",
    "android.hardware.telephony.mbms",
    "android.hardware.sensor.dynamic.head_tracker",
    "android.software.erofs_legacy",
    "android.software.backup",
    "android.hardware.touchscreen",
    "android.software.car.templates_host",
    "android.hardware.touchscreen.multitouch",
    "android.software.erofs",
    "android.software.print",
    "android.hardware.consumerir",
    "android.hardware.ethernet",
    "android.hardware.sensor.gyroscope_limited_axes_uncalibrated",
    "android.software.activities_on_secondary_displays",
    "android.hardware.wifi.rtt",
    "android.hardware.sensor.heartrate",
    "android.software.xr.api.spatial",
    "android.software.device_lock",
    "android.hardware.sensor.accelerometer_limited_axes",
    "android.software.voice_recognizers",
    "android.software.picture_in_picture",
    "android.hardware.fingerprint",
    "android.hardware.telephony.satellite",
    "android.hardware.sensor.gyroscope",
    "android.hardware.audio.low_latency",
    "android.software.vulkan.deqp.level",
    "android.software.cant_save_state",
    "android.software.app_compat_overrides",
    "android.hardware.security.model.compatible",
    "android.hardware.telephony.messaging",
    "android.hardware.telephony.calling",
    "android.hardware.opengles.aep",
    "android.hardware.type.television",
    "android.hardware.tv.tuner",
    "android.hardware.sensor.relative_humidity",
    "android.hardware.type.pc",
    "android.hardware.bluetooth",
    "android.software.window_magnification",
    "android.hardware.telephony.radio.access",
    "android.hardware.type.embedded",
    "android.hardware.camera.autofocus",
    "android.hardware.telephony.gsm",
    "android.hardware.telephony.ims",
    "android.hardware.sensor.heartrate.ecg",
    "android.software.incremental_delivery",
    "android.software.sip.voip",
    "android.hardware.se.omapi.ese",
    "android.software.opengles.deqp.level",
    "android.hardware.vr.high_performance",
    "android.software.slices_disabled",
    "android.hardware.bluetooth_le.channel_sounding",
    "android.hardware.camera.concurrent",
    "android.hardware.usb.host",
    "android.hardware.audio.output",
    "android.software.ipsec_tunnel_migration",
    "android.software.verified_boot",
    "android.hardware.camera.flash",
    "android.hardware.camera.front",
    "android.hardware.sensor.hifi_sensors",
    "android.hardware.gamepad",
    "android.hardware.se.omapi.uicc",
    "android.hardware.strongbox_keystore",
    "android.hardware.audio.spatial.headtracking.low_latency",
    "android.software.live_tv",
    "android.hardware.screen.portrait",
    "android.hardware.nfc",
    "android.hardware.uwb",
    "android.hardware.sensor.ambient_temperature",
    "android.hardware.vr.headtracking",
    "android.hardware.sensor.stepdetector",
    "android.hardware.keystore.single_use_key",
    "android.software.home_screen",
    "android.hardware.context_hub",
    "android.hardware.type.xr_peripheral",
    "android.hardware.microphone",
    "android.hardware.xr.input.controller",
    "android.software.expanded_picture_in_picture",
    "android.hardware.sensor.heading",
    "android.software.autofill",
    "android.software.car.splitscreen_multitasking",
    "android.software.securely_removes_users",
    "android.software.vr.mode",
    "android.software.leanback",
    "android.hardware.bluetooth_le",
    "android.hardware.sensor.compass",
    "android.hardware.touchscreen.multitouch.jazzhand",
    "android.hardware.sensor.barometer",
    "android.software.app_widgets",
    "android.software.sdksandbox.sdk_install_work_profile",
    "android.hardware.telephony.carrierlock",
    "android.software.input_methods",
    "android.hardware.sensor.light",
    "android.hardware.vulkan.version",
    "android.software.companion_device_setup",
    "android.software.device_admin",
    "android.hardware.keystore.limited_use_key",
    "android.hardware.wifi.passpoint",
    "android.hardware.camera",
    "android.hardware.type.watch",
    "android.hardware.identity_credential_direct_access",
    "android.software.credentials",
    "android.hardware.device_unique_attestation",
    "android.hardware.screen.landscape",
    "android.software.device_id_attestation",
    "android.hardware.felica",
    "android.hardware.xr.input.eye_tracking",
    "android.hardware.ram.normal",
    "android.hardware.sensor.hinge_angle",
    "android.hardware.type.automotive",
    "android.hardware.se.omapi.sd",
    "android.software.managed_users",
    "android.hardware.lowpan",
    "android.software.webview",
    "android.hardware.sensor.stepcounter",
    "android.hardware.camera.capability.manual_post_processing",
    "android.hardware.ram.low",
    "android.hardware.camera.any",
    "android.software.car.display_compatibility",
    "android.hardware.xr.input.hand_tracking",
    "android.hardware.camera.capability.raw",
    "android.hardware.vulkan.compute",
    "android.software.connectionservice",
    "android.hardware.touchscreen.multitouch.distinct",
    "android.hardware.location.network",
    "android.hardware.camera.ar",
    "android.software.cts",
    "android.software.sip",
    "android.hardware.camera.capability.manual_sensor",
    "android.software.app_enumeration",
    "android.hardware.camera.level.full",
    "android.software.game_service",
    "android.hardware.identity_credential",
    "android.software.car.templates_host.media",
    "android.hardware.wifi.direct",
    "android.software.live_wallpaper",
    "android.software.ipsec_tunnels",
    "android.hardware.sensor.gyroscope_limited_axes",
    "android.hardware.thread_network",
    "android.hardware.sensor.assist",
    "android.software.freeform_window_management",
    "android.software.communal_mode",
    "android.hardware.audio.pro",
    "android.hardware.nfc.hcef",
    "android.hardware.nfc.uicc",
    "android.hardware.location.gps",
    "android.sofware.nfc.beam",
    "android.software.midi",
    "android.hardware.faketouch.multitouch.jazzhand",
    "android.hardware.nfc.any",
    "android.hardware.nfc.ese",
    "android.hardware.nfc.hce",
    "android.hardware.hardware_keystore",
    "android.hardware.telephony.euicc.mep",
    "android.hardware.wifi",
    "android.hardware.location",
    "android.hardware.vulkan.level",
    "android.software.virtualization_framework",
    "android.hardware.keystore.app_attest_key",
    "android.hardware.sensor.accelerometer_limited_axes_uncalibrated",
    "android.hardware.nfc.charging",
    "android.hardware.camera.external",
    "android.software.wallet_location_based_suggestions",
    "android.hardware.wifi.aware",
    "android.software.xr.api.openxr",
    "android.software.secure_lock_screen",
    "android.hardware.biometrics.face",
    "android.hardware.biometrics.iris",
    "android.hardware.telephony",
    "android.software.file_based_encryption",
];

/// `PackageManager.maybeGetSdkFeatureIndex(name)`: `None` for a feature outside the SDK table.
pub fn sdk_feature_index(name: &str) -> Option<usize> {
    SDK_FEATURES.iter().position(|n| *n == name)
}

/// The `SystemFeaturesCache` array for the available features (`name`, `version`): `i32::MIN` marks "unavailable" (what
/// `SystemFeaturesCache(Collection<FeatureInfo>)` does: SDK features set from `FeatureInfo.version`, the others ignored).
pub fn sdk_feature_versions<'a>(available: impl IntoIterator<Item = (&'a str, i32)>) -> Vec<i32> {
    let mut v = vec![i32::MIN; SDK_FEATURE_COUNT];
    for (name, version) in available {
        if let Some(i) = sdk_feature_index(name) {
            v[i] = version;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_complete_and_hash_ordered() {
        assert_eq!(SDK_FEATURES.len(), 188);
        let hash = |s: &str| s.chars().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32));
        for w in SDK_FEATURES.windows(2) {
            assert!(hash(w[0]) < hash(w[1]), "{} / {}", w[0], w[1]);
        }
        assert_eq!(sdk_feature_index("android.hardware.wifi"), Some(172));
        assert_eq!(sdk_feature_index("android.hardware.touchscreen"), Some(24));
        assert_eq!(sdk_feature_index("com.google.android.feature.GOOGLE_BUILD"), None);
    }

    #[test]
    fn versions_array() {
        let v = sdk_feature_versions([("android.hardware.wifi", 0), ("android.hardware.camera", 3), ("x.y", 1)]);
        assert_eq!(v.len(), 188);
        assert_eq!(v[172], 0);
        assert_eq!(v.iter().filter(|x| **x != i32::MIN).count(), 2);
    }
}
