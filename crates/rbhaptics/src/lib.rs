//! `rbhaptics`: the vibrator service core for Rubisco and the Linux devices under it.
//!
//! * [`effect`]: `VibrationEffect` segments as data, and the motor plan (steps of duration + amplitude) they become.
//! * [`service`]: usage / settings policy, one ongoing vibration, a player thread, `performHapticFeedback` constants.
//! * [`device`]: the motor: evdev force feedback (the 6T's `spmi_haptics`), a recording fake; with the `dbus` feature
//!   [`dbusdev`]: feedbackd and the Rubisco shell over the session bus.
//!
//! The binder adapter (`IVibratorManagerService` parcels) lives in `rbserver::vibface`. See `docs/core/haptics.md`.

pub mod device;
pub mod effect;
pub mod service;

#[cfg(feature = "dbus")]
pub mod dbusdev;

pub use device::{DeviceInfo, FakeDevice, FfDevice, HapticDevice};
pub use service::{Request, Settings, SettingsSource, Status, VibratorService};

use std::sync::Arc;

/// The motor of this machine, from `RB_HAPTICS` (`auto` (default), `none`, `fake`, or one of `ff`, `shell`, `feedbackd`, comma separated, first one that
/// works wins) and `RB_HAPTICS_DEVICE` / `RB_SHELL_BUS` / `RB_HAPTICS_BUS`.
pub fn device_from_env() -> Option<Arc<dyn HapticDevice>> {
    let spec = std::env::var("RB_HAPTICS").unwrap_or_else(|_| "auto".into());
    let names: Vec<&str> = match spec.as_str() {
        "auto" => vec!["ff", "shell", "feedbackd"],
        "none" | "" => return None,
        s => s.split(',').map(str::trim).collect(),
    };
    #[cfg(feature = "dbus")]
    let bus = std::env::var("RB_HAPTICS_BUS").ok().or_else(|| std::env::var("RB_SHELL_BUS").ok()).or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()).filter(|s| !s.is_empty());
    for n in names {
        match n {
            "fake" => return Some(FakeDevice::new()),
            "ff" => {
                if let Some(d) = FfDevice::discover(std::path::Path::new("/sys/class/input"), std::path::Path::new("/dev/input")) {
                    if d.info().is_some() {
                        return Some(d);
                    }
                }
            }
            #[cfg(feature = "dbus")]
            "shell" => {
                if let Some(d) = bus.as_deref().and_then(dbusdev::ShellHapticsDevice::connect) {
                    return Some(d);
                }
            }
            #[cfg(feature = "dbus")]
            "feedbackd" => {
                if let Some(d) = bus.as_deref().and_then(dbusdev::FeedbackdDevice::connect) {
                    return Some(d);
                }
            }
            other => eprintln!("rbhaptics: unknown device {other:?} in RB_HAPTICS"),
        }
    }
    None
}
