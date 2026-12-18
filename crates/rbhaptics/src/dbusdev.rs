//! Motors reached over the session bus (the same bridge the shell already uses): `org.sigxcpu.Feedback` (feedbackd, phosh) and
//! `com.rubisco.Shell.Haptics` (NEW, the shell's compositor owns the motor: contract in `docs/core/haptics.md`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbshell::dbus::{Bus, BusConfig, Message, Value};

use crate::device::{DeviceInfo, HapticDevice};

pub const FEEDBACKD_NAME: &str = "org.sigxcpu.Feedback";
pub const FEEDBACKD_PATH: &str = "/org/sigxcpu/Feedback";
pub const FEEDBACKD_IFACE: &str = "org.sigxcpu.Feedback";
pub const SHELL_NAME: &str = "com.rubisco.Shell";
pub const SHELL_HAPTICS_PATH: &str = "/com/rubisco/Shell/Haptics";
pub const SHELL_HAPTICS_IFACE: &str = "com.rubisco.Shell.Haptics";

fn connect(address: &str, label: &str) -> Option<Bus> {
    let b = Bus::connect(BusConfig { call_timeout: Duration::from_secs(2), label: label.into(), ..BusConfig::with_address(address) });
    if b.wait_connected(Duration::from_millis(1500)) {
        Some(b)
    } else {
        b.close();
        None
    }
}

fn owner_present(bus: &Bus, name: &str) -> bool {
    bus.get_name_owner(name).ok().flatten().is_some()
}

/// feedbackd has events, not amplitudes: a vibration becomes the event whose profile is closest ("button-pressed" for a short tap,
/// "message-new-instant" for a long one) and feedbackd decides what the motor does (honouring the user's profile, e.g. silent).
pub struct FeedbackdDevice {
    bus: Bus,
    last: Mutex<Option<u32>>,
}

impl FeedbackdDevice {
    pub fn connect(address: &str) -> Option<Arc<FeedbackdDevice>> {
        let bus = connect(address, "rbhaptics-feedbackd")?;
        if !owner_present(&bus, FEEDBACKD_NAME) {
            bus.close();
            return None;
        }
        Some(Arc::new(FeedbackdDevice { bus, last: Mutex::new(None) }))
    }

    /// The feedbackd event for a pulse of this length and strength.
    pub fn event_for(duration_ms: u32, amplitude: f32) -> &'static str {
        match (duration_ms, amplitude) {
            (0..=12, _) => "button-released",
            (13..=60, _) => "button-pressed",
            (61..=400, _) => "message-new-instant",
            _ => "phone-incoming-call",
        }
    }
}

impl HapticDevice for FeedbackdDevice {
    fn name(&self) -> String {
        "feedbackd".into()
    }

    fn info(&self) -> Option<DeviceInfo> {
        owner_present(&self.bus, FEEDBACKD_NAME).then_some(DeviceInfo { amplitude_control: false, min_pulse_ms: 10 })
    }

    fn on(&self, duration_ms: u32, amplitude: f32) -> Result<(), String> {
        // TriggerFeedback(s app_id, s event, a{sv} hints, i timeout) -> u id; hints `important` would bypass the user's profile: never set
        let hints = Value::Array(rbshell::dbus::Type::DictEntry(Box::new(rbshell::dbus::Type::Str), Box::new(rbshell::dbus::Type::Variant)), vec![]);
        let m = Message::method_call(FEEDBACKD_NAME, FEEDBACKD_PATH, FEEDBACKD_IFACE, "TriggerFeedback")
            .with_body(vec![Value::s("com.rubisco.Android"), Value::s(FeedbackdDevice::event_for(duration_ms, amplitude)), hints, Value::i(duration_ms.min(i32::MAX as u32) as i32)]);
        let r = self.bus.call(m, Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
        *self.last.lock().unwrap() = r.body.first().and_then(|v| v.as_u32());
        Ok(())
    }

    fn off(&self) {
        if let Some(id) = self.last.lock().unwrap().take() {
            let _ = self.bus.call(Message::method_call(FEEDBACKD_NAME, FEEDBACKD_PATH, FEEDBACKD_IFACE, "EndFeedback").with_body(vec![Value::u(id)]), Some(Duration::from_secs(2)));
        }
    }
}

/// The Rubisco shell's own motor (`rbcomposite/src/haptics.zig`) through a NEW object `com.rubisco.Shell.Haptics`:
/// `Vibrate(u duration_ms, d amplitude)` and `Cancel()`; property `Available` (b). The shell keeps the user's gain.
pub struct ShellHapticsDevice {
    bus: Bus,
}

impl ShellHapticsDevice {
    pub fn connect(address: &str) -> Option<Arc<ShellHapticsDevice>> {
        let bus = connect(address, "rbhaptics-shell")?;
        if !owner_present(&bus, SHELL_NAME) {
            bus.close();
            return None;
        }
        let d = Arc::new(ShellHapticsDevice { bus });
        d.info()?;
        Some(d)
    }
}

impl HapticDevice for ShellHapticsDevice {
    fn name(&self) -> String {
        "shell".into()
    }

    fn info(&self) -> Option<DeviceInfo> {
        let r = self
            .bus
            .call(Message::method_call(SHELL_NAME, SHELL_HAPTICS_PATH, "org.freedesktop.DBus.Properties", "Get").with_body(vec![Value::s(SHELL_HAPTICS_IFACE), Value::s("Available")]), Some(Duration::from_secs(2)))
            .ok()?;
        match r.body.into_iter().next()? {
            Value::Variant(v) if v.as_bool() == Some(true) => Some(DeviceInfo { amplitude_control: true, min_pulse_ms: 4 }),
            _ => None,
        }
    }

    fn on(&self, duration_ms: u32, amplitude: f32) -> Result<(), String> {
        self.bus
            .call(Message::method_call(SHELL_NAME, SHELL_HAPTICS_PATH, SHELL_HAPTICS_IFACE, "Vibrate").with_body(vec![Value::u(duration_ms), Value::F64(amplitude as f64)]), Some(Duration::from_secs(2)))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn off(&self) {
        let _ = self.bus.send_noreply(Message::method_call(SHELL_NAME, SHELL_HAPTICS_PATH, SHELL_HAPTICS_IFACE, "Cancel"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedbackd_events_follow_pulse_length() {
        assert_eq!(FeedbackdDevice::event_for(8, 0.4), "button-released");
        assert_eq!(FeedbackdDevice::event_for(16, 0.75), "button-pressed");
        assert_eq!(FeedbackdDevice::event_for(200, 1.0), "message-new-instant");
        assert_eq!(FeedbackdDevice::event_for(2000, 1.0), "phone-incoming-call");
    }
}
