//! The vibrator service core: usage / settings policy, one ongoing vibration at a time, a player thread that talks to the motor.
//!
//! Policy reproduced from `VibratorManagerService` / `VibrationSettings` / `VibrationScaler` (Android 16 QPR2, behaviour only):
//! * a new vibration whose usage ranks BELOW the ongoing one is ignored (alarm > ringtone > communication > notification/accessibility >
//!   touch/feedback/media/unknown); one that ranks equal or above replaces it;
//! * `VibrationAttributes.FLAG_BYPASS_USER_VIBRATION_SETTINGS` skips the user's settings, `FLAG_BYPASS_INTERRUPTION_POLICY` skips ringer mode;
//! * touch feedback needs `haptic_feedback_enabled` (hardware feedback: `hardware_haptics_enabled`), ringtone follows the ringer mode and
//!   `vibrate_when_ringing`, notifications and communication follow the ringer mode, every usage has an intensity (0 off, 1 low, 2 medium, 3 high:
//!   off ignores the vibration, low plays at 60%);
//! * `cancel(usage_filter, token)` cancels the ongoing vibration if its usage matches the filter bits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::device::HapticDevice;
use crate::effect::{self, Combined, Effect, Plan, Step};

/// `VibrationAttributes.USAGE_*`.
pub mod usage {
    pub const UNKNOWN: i32 = 0x0;
    pub const ALARM: i32 = 0x11;
    pub const TOUCH: i32 = 0x12;
    pub const MEDIA: i32 = 0x13;
    pub const RINGTONE: i32 = 0x21;
    pub const PHYSICAL_EMULATION: i32 = 0x22;
    pub const NOTIFICATION: i32 = 0x31;
    pub const HARDWARE_FEEDBACK: i32 = 0x32;
    pub const COMMUNICATION_REQUEST: i32 = 0x41;
    pub const ACCESSIBILITY: i32 = 0x42;
}

pub const FLAG_BYPASS_INTERRUPTION_POLICY: i32 = 1;
pub const FLAG_BYPASS_USER_VIBRATION_SETTINGS: i32 = 2;
/// `VibrationAttributes.USAGE_FILTER_MATCH_ALL` of `cancelVibrate`
pub const USAGE_FILTER_MATCH_ALL: i32 = -1;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// `Settings.System.HAPTIC_FEEDBACK_ENABLED`
    pub haptic_feedback_enabled: bool,
    /// `Settings.System.HARDWARE_HAPTICS_ENABLED`
    pub hardware_haptics_enabled: bool,
    /// `Settings.System.VIBRATE_WHEN_RINGING`
    pub vibrate_when_ringing: bool,
    /// `Settings.System.VIBRATE_ON`
    pub vibrate_on: bool,
    /// `AudioManager.RINGER_MODE_*`: 0 silent, 1 vibrate, 2 normal
    pub ringer_mode: i32,
    /// 0 off, 1 low, 2 medium, 3 high
    pub alarm_intensity: i32,
    pub haptic_feedback_intensity: i32,
    pub media_intensity: i32,
    pub notification_intensity: i32,
    pub ring_intensity: i32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            haptic_feedback_enabled: true,
            hardware_haptics_enabled: true,
            vibrate_when_ringing: false,
            vibrate_on: true,
            ringer_mode: 2,
            alarm_intensity: 2,
            haptic_feedback_intensity: 2,
            media_intensity: 2,
            notification_intensity: 2,
            ring_intensity: 2,
        }
    }
}

/// Where the settings come from (the real one reads `Settings.System`; see `rbserver::vibface`).
pub trait SettingsSource: Send + Sync {
    fn read(&self) -> Settings;
}

impl SettingsSource for Mutex<Settings> {
    fn read(&self) -> Settings {
        self.lock().unwrap().clone()
    }
}

/// `key=value` lines (`haptic_feedback_enabled=0`, `ring_vibration_intensity=3`...): the file an installer / shell writes. Missing keys keep the
/// defaults; `ringer_mode` is not read here (the audio service pushes it).
pub struct FileSettings {
    pub path: std::path::PathBuf,
    pub ringer_mode: Arc<std::sync::atomic::AtomicI32>,
}

impl SettingsSource for FileSettings {
    fn read(&self) -> Settings {
        let mut s = Settings { ringer_mode: self.ringer_mode.load(Ordering::Relaxed), ..Settings::default() };
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let b = || v != "0" && !v.eq_ignore_ascii_case("false");
            let i = || v.parse::<i32>().ok().map(|x| x.clamp(0, 3));
            match k {
                "haptic_feedback_enabled" => s.haptic_feedback_enabled = b(),
                "hardware_haptics_enabled" => s.hardware_haptics_enabled = b(),
                "vibrate_when_ringing" => s.vibrate_when_ringing = b(),
                "vibrate_on" => s.vibrate_on = b(),
                "alarm_vibration_intensity" => s.alarm_intensity = i().unwrap_or(s.alarm_intensity),
                "haptic_feedback_intensity" => s.haptic_feedback_intensity = i().unwrap_or(s.haptic_feedback_intensity),
                "media_vibration_intensity" => s.media_intensity = i().unwrap_or(s.media_intensity),
                "notification_vibration_intensity" => s.notification_intensity = i().unwrap_or(s.notification_intensity),
                "ring_vibration_intensity" => s.ring_intensity = i().unwrap_or(s.ring_intensity),
                _ => {}
            }
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub uid: i32,
    pub package: String,
    pub usage: i32,
    pub flags: i32,
    pub reason: String,
    pub effect: Combined,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Started(u64),
    IgnoredByUsageSettings(&'static str),
    IgnoredForRinger,
    IgnoredForOngoing,
    IgnoredUnsupported,
    IgnoredNoVibrator,
}

/// Higher wins.
pub fn priority(usage: i32) -> i32 {
    match usage {
        usage::ALARM => 5,
        usage::RINGTONE => 4,
        usage::COMMUNICATION_REQUEST => 3,
        usage::NOTIFICATION | usage::ACCESSIBILITY => 2,
        _ => 1,
    }
}

fn intensity_scale(i: i32) -> f32 {
    match i {
        0 => 0.0,
        1 => 0.6,
        _ => 1.0,
    }
}

/// The user's verdict for one usage: `Err(reason)` ignores the vibration, `Ok(scale)` plays it at that fraction.
pub fn judge(usage_: i32, flags: i32, s: &Settings) -> Result<f32, Status> {
    let bypass_settings = flags & FLAG_BYPASS_USER_VIBRATION_SETTINGS != 0;
    let bypass_policy = flags & FLAG_BYPASS_INTERRUPTION_POLICY != 0;
    if !s.vibrate_on && !bypass_settings && usage_ != usage::ALARM {
        return Err(Status::IgnoredByUsageSettings("vibrate_on is off"));
    }
    let (intensity, ringer_gated) = match usage_ {
        usage::ALARM => (s.alarm_intensity, false),
        usage::TOUCH | usage::ACCESSIBILITY => (s.haptic_feedback_intensity, false),
        usage::HARDWARE_FEEDBACK | usage::PHYSICAL_EMULATION => (s.haptic_feedback_intensity, false),
        usage::MEDIA => (s.media_intensity, false),
        usage::RINGTONE => (s.ring_intensity, true),
        usage::NOTIFICATION | usage::COMMUNICATION_REQUEST => (s.notification_intensity, true),
        _ => (2, false),
    };
    if !bypass_settings {
        match usage_ {
            usage::TOUCH | usage::ACCESSIBILITY if !s.haptic_feedback_enabled => return Err(Status::IgnoredByUsageSettings("haptic feedback is disabled")),
            usage::HARDWARE_FEEDBACK | usage::PHYSICAL_EMULATION if !s.hardware_haptics_enabled => return Err(Status::IgnoredByUsageSettings("hardware haptics are disabled")),
            _ => {}
        }
        if intensity == 0 {
            return Err(Status::IgnoredByUsageSettings("the user turned this vibration off"));
        }
    }
    if ringer_gated && !bypass_policy {
        // RINGER_MODE_SILENT ignores them; VIBRATE keeps them; NORMAL: only a ringtone asks `vibrate_when_ringing`
        match (s.ringer_mode, usage_) {
            (0, _) => return Err(Status::IgnoredForRinger),
            (2, usage::RINGTONE) if !s.vibrate_when_ringing => return Err(Status::IgnoredForRinger),
            _ => {}
        }
    }
    Ok(if bypass_settings { 1.0 } else { intensity_scale(intensity) })
}

struct Running {
    id: u64,
    uid: i32,
    usage: i32,
    token: u64,
}

struct State {
    current: Option<Running>,
    /// handed to the player thread
    pending: Option<(u64, Plan, f32)>,
    generation: u64,
    vibrating: bool,
    shutdown: bool,
}

struct Shared {
    dev: Arc<dyn HapticDevice>,
    settings: Arc<dyn SettingsSource>,
    st: Mutex<State>,
    cv: Condvar,
    next_id: AtomicU64,
    listeners: Mutex<Vec<Arc<dyn Fn(bool) + Send + Sync>>>,
}

pub struct VibratorService {
    sh: Arc<Shared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl VibratorService {
    pub fn new(dev: Arc<dyn HapticDevice>, settings: Arc<dyn SettingsSource>) -> Arc<VibratorService> {
        let sh = Arc::new(Shared {
            dev,
            settings,
            st: Mutex::new(State { current: None, pending: None, generation: 0, vibrating: false, shutdown: false }),
            cv: Condvar::new(),
            next_id: AtomicU64::new(1),
            listeners: Mutex::new(vec![]),
        });
        let t = sh.clone();
        let h = std::thread::Builder::new().name("rbhaptics-player".into()).spawn(move || VibratorService::player(t)).expect("player thread");
        Arc::new(VibratorService { sh, thread: Mutex::new(Some(h)) })
    }

    /// `Vibrator.hasVibrator()` / `getVibratorIds`: one motor when the device reports one.
    pub fn has_vibrator(&self) -> bool {
        self.sh.dev.info().is_some()
    }

    pub fn amplitude_control(&self) -> bool {
        self.sh.dev.info().map(|i| i.amplitude_control).unwrap_or(false)
    }

    pub fn device_name(&self) -> String {
        self.sh.dev.name()
    }

    pub fn is_vibrating(&self) -> bool {
        self.sh.st.lock().unwrap().vibrating
    }

    /// Called (from the player thread) when the motor starts or stops being driven.
    pub fn add_state_listener(&self, f: Arc<dyn Fn(bool) + Send + Sync>) {
        self.sh.listeners.lock().unwrap().push(f);
    }

    pub fn vibrate(&self, req: &Request, token: u64) -> Status {
        if !self.has_vibrator() {
            return Status::IgnoredNoVibrator;
        }
        let settings = self.sh.settings.read();
        let scale = match judge(req.usage, req.flags, &settings) {
            Ok(s) => s,
            Err(st) => return st,
        };
        let Some(plan) = flatten(&req.effect) else { return Status::IgnoredUnsupported };
        if plan.steps.is_empty() {
            return Status::IgnoredUnsupported;
        }
        let mut st = self.sh.st.lock().unwrap();
        if let Some(cur) = &st.current {
            if priority(req.usage) < priority(cur.usage) && req.flags & FLAG_BYPASS_INTERRUPTION_POLICY == 0 {
                return Status::IgnoredForOngoing;
            }
        }
        let id = self.sh.next_id.fetch_add(1, Ordering::SeqCst);
        st.generation += 1;
        st.current = Some(Running { id, uid: req.uid, usage: req.usage, token });
        st.pending = Some((id, plan, scale));
        self.sh.cv.notify_all();
        Status::Started(id)
    }

    /// `cancelVibrate(usageFilter, token)`: cancels the ongoing vibration if its usage matches. `token` 0 = anyone's.
    pub fn cancel(&self, usage_filter: i32, token: u64) -> bool {
        let mut st = self.sh.st.lock().unwrap();
        let hit = st.current.as_ref().map(|c| (usage_filter == USAGE_FILTER_MATCH_ALL || (c.usage & usage_filter) != 0) && (token == 0 || c.token == token)).unwrap_or(false);
        if hit {
            st.generation += 1;
            st.current = None;
            st.pending = None;
            self.sh.cv.notify_all();
        }
        hit
    }

    /// `cancelVibrate` of everything of one app (it died, or was force stopped).
    pub fn cancel_uid(&self, uid: i32) {
        let mut st = self.sh.st.lock().unwrap();
        if st.current.as_ref().map(|c| c.uid == uid).unwrap_or(false) {
            st.generation += 1;
            st.current = None;
            st.pending = None;
            self.sh.cv.notify_all();
        }
    }

    /// The id of the ongoing vibration, if any.
    pub fn ongoing(&self) -> Option<u64> {
        self.sh.st.lock().unwrap().current.as_ref().map(|c| c.id)
    }

    pub fn shutdown(&self) {
        {
            let mut st = self.sh.st.lock().unwrap();
            st.shutdown = true;
            st.generation += 1;
            self.sh.cv.notify_all();
        }
        if let Some(h) = self.thread.lock().unwrap().take() {
            let _ = h.join();
        }
    }

    fn set_vibrating(sh: &Shared, v: bool) {
        {
            let mut st = sh.st.lock().unwrap();
            if st.vibrating == v {
                return;
            }
            st.vibrating = v;
        }
        let ls: Vec<_> = sh.listeners.lock().unwrap().clone();
        for l in ls {
            l(v);
        }
    }

    fn player(sh: Arc<Shared>) {
        loop {
            // wait for work
            let (id, plan, scale, gen_id) = {
                let mut st = sh.st.lock().unwrap();
                loop {
                    if st.shutdown {
                        return;
                    }
                    if let Some((id, plan, scale)) = st.pending.take() {
                        break (id, plan, scale, st.generation);
                    }
                    st = sh.cv.wait(st).unwrap();
                }
            };
            VibratorService::set_vibrating(&sh, true);
            let min_pulse = sh.dev.info().map(|i| i.min_pulse_ms).unwrap_or(1);
            let amp_ctl = sh.dev.info().map(|i| i.amplitude_control).unwrap_or(false);
            let mut i = 0usize;
            let mut cancelled = false;
            'play: loop {
                if i >= plan.steps.len() {
                    match plan.repeat_from {
                        Some(r) if plan.steps[r..].iter().any(|s| s.duration_ms > 0) && plan.steps[r..].iter().map(|s| s.duration_ms).sum::<u32>() > 0 => i = r,
                        _ => break,
                    }
                }
                let step: Step = plan.steps[i];
                i += 1;
                let a = (step.amplitude * scale).clamp(0.0, 1.0);
                if a > 0.0 {
                    // a device that only has on / off runs every non-zero step at full strength; a pulse shorter than the motor can make is stretched
                    let (dur, amp) = (step.duration_ms.max(min_pulse), if amp_ctl { a } else { 1.0 });
                    if let Err(e) = sh.dev.on(dur, amp) {
                        eprintln!("rbhaptics: {}: {e}", sh.dev.name());
                        break;
                    }
                }
                // wait the step out, or until cancelled / replaced
                let until = Instant::now() + Duration::from_millis(step.duration_ms as u64);
                let mut st = sh.st.lock().unwrap();
                loop {
                    if st.generation != gen_id || st.shutdown {
                        cancelled = true;
                        break 'play;
                    }
                    let now = Instant::now();
                    if now >= until {
                        break;
                    }
                    st = sh.cv.wait_timeout(st, until - now).unwrap().0;
                }
            }
            if cancelled {
                sh.dev.off();
            }
            {
                let mut st = sh.st.lock().unwrap();
                // only the vibration that ran clears `current`: a replacement may already be pending
                if !cancelled && st.current.as_ref().map(|c| c.id) == Some(id) {
                    st.current = None;
                }
                if st.pending.is_some() {
                    continue; // the next vibration starts at once; the state stays "vibrating"
                }
            }
            VibratorService::set_vibrating(&sh, false);
        }
    }
}

impl Drop for VibratorService {
    fn drop(&mut self) {
        let mut st = self.sh.st.lock().unwrap();
        st.shutdown = true;
        st.generation += 1;
        self.sh.cv.notify_all();
    }
}

/// A combined vibration for a device with ONE motor: mono plays as is, stereo plays the effect for this motor (id 0, else the first),
/// sequential concatenates with the delays. Repeats of nested parts are not supported (a repeating part ends the sequence).
pub fn flatten(c: &Combined) -> Option<Plan> {
    match c {
        Combined::Mono(e) => effect::plan(e),
        Combined::Stereo(v) => {
            let e = v.iter().find(|(id, _)| *id == 0).or(v.first()).map(|(_, e)| e)?;
            effect::plan(e)
        }
        Combined::Sequential(parts) => {
            let mut out = Plan::default();
            for (delay, part) in parts {
                if *delay > 0 {
                    out.steps.push(Step { duration_ms: (*delay).clamp(0, u32::MAX as i64) as u32, amplitude: 0.0 });
                }
                let p = flatten(part)?;
                if p.repeat_from.is_some() {
                    let base = out.steps.len();
                    out.steps.extend(p.steps);
                    out.repeat_from = p.repeat_from.map(|r| base + r);
                    break;
                }
                out.steps.extend(p.steps);
            }
            Some(out)
        }
    }
}

/// `performHapticFeedback(constant, usage, flags)`: the request the service plays (None: this constant has no feedback or the effect is off).
pub fn haptic_request(uid: i32, package: &str, constant: i32, usage_: i32, flags: i32, priv_flags: i32) -> Option<Request> {
    let steps = effect::haptic_constant(constant)?;
    // `HapticFeedbackConstants.FLAG_IGNORE_VIEW_SETTING` (1) and `FLAG_IGNORE_GLOBAL_SETTING` (2): the caller ignores the user's setting
    let mut f = 0;
    if flags & 2 != 0 || priv_flags & 1 != 0 {
        f |= FLAG_BYPASS_USER_VIBRATION_SETTINGS;
    }
    let segs = steps.into_iter().map(|s| effect::Segment::Step { amplitude: s.amplitude, frequency_hz: 0.0, duration_ms: s.duration_ms as i64 }).collect();
    Some(Request {
        uid,
        package: package.into(),
        usage: if usage_ == 0 { usage::TOUCH } else { usage_ },
        flags: f,
        reason: format!("performHapticFeedback({constant})"),
        effect: Combined::Mono(Effect::Composed { segments: segs, repeat_index: -1 }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{FakeCall, FakeDevice};
    use crate::effect::Segment;

    fn step(a: f32, ms: i64) -> Segment {
        Segment::Step { amplitude: a, frequency_hz: 0.0, duration_ms: ms }
    }

    fn req(usage_: i32, segs: Vec<Segment>, repeat: i32) -> Request {
        Request { uid: 10001, package: "com.example".into(), usage: usage_, flags: 0, reason: "test".into(), effect: Combined::Mono(Effect::Composed { segments: segs, repeat_index: repeat }) }
    }

    fn svc() -> (Arc<VibratorService>, Arc<FakeDevice>, Arc<Mutex<Settings>>) {
        let dev = FakeDevice::new();
        let set = Arc::new(Mutex::new(Settings::default()));
        (VibratorService::new(dev.clone(), set.clone()), dev, set)
    }

    fn sleep(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    #[test]
    fn a_waveform_plays_its_steps_in_order_and_ends() {
        let (s, dev, _) = svc();
        // 40 ms on, 40 ms off, 40 ms at half
        let st = s.vibrate(&req(usage::UNKNOWN, vec![step(1.0, 40), step(0.0, 40), step(0.5, 40)], -1), 1);
        assert!(matches!(st, Status::Started(_)));
        assert!(s.is_vibrating() || s.ongoing().is_some());
        sleep(250);
        assert_eq!(dev.ons(), vec![(40, 1.0), (40, 0.5)]);
        assert!(!s.is_vibrating() && s.ongoing().is_none());
        let at: Vec<u64> = dev.calls().iter().filter_map(|c| if let FakeCall::On { at_ms, .. } = c { Some(*at_ms) } else { None }).collect();
        assert!((75..=130).contains(&(at[1] - at[0])), "the second pulse starts after the pause: {at:?}");
        s.shutdown();
    }

    #[test]
    fn a_repeating_waveform_loops_until_cancelled_and_cancel_cuts_the_motor() {
        let (s, dev, _) = svc();
        s.vibrate(&req(usage::NOTIFICATION, vec![step(0.0, 10), step(1.0, 20), step(0.0, 20)], 1), 7);
        sleep(300);
        let n = dev.ons().len();
        assert!(n >= 4, "{n} pulses in 300 ms of a 40 ms loop");
        assert!(s.cancel(usage::NOTIFICATION, 7));
        sleep(60);
        assert!(matches!(dev.calls().last(), Some(FakeCall::Off { .. })), "the motor is switched off on cancel");
        let after = dev.ons().len();
        sleep(100);
        assert_eq!(dev.ons().len(), after);
        assert!(!s.is_vibrating());
        assert!(!s.cancel(USAGE_FILTER_MATCH_ALL, 0), "nothing left to cancel");
        s.shutdown();
    }

    #[test]
    fn priority_ongoing_alarm_beats_touch_and_equal_replaces() {
        let (s, dev, _) = svc();
        assert!(matches!(s.vibrate(&req(usage::ALARM, vec![step(1.0, 300)], -1), 1), Status::Started(_)));
        assert_eq!(s.vibrate(&req(usage::TOUCH, vec![step(1.0, 20)], -1), 2), Status::IgnoredForOngoing);
        let mut r = req(usage::TOUCH, vec![step(1.0, 20)], -1);
        r.flags = FLAG_BYPASS_INTERRUPTION_POLICY;
        assert!(matches!(s.vibrate(&r, 3), Status::Started(_)), "bypassing the interruption policy replaces it");
        sleep(100);
        assert!(dev.ons().iter().any(|(d, _)| *d == 20));
        // an equal usage replaces the ongoing one
        s.vibrate(&req(usage::TOUCH, vec![step(1.0, 500)], -1), 4);
        sleep(50);
        assert!(matches!(s.vibrate(&req(usage::TOUCH, vec![step(0.3, 30)], -1), 5), Status::Started(_)));
        sleep(100);
        assert!(dev.ons().contains(&(30, 0.3)));
        s.shutdown();
    }

    #[test]
    fn user_settings_gate_by_usage_and_scale_by_intensity() {
        let (s, dev, set) = svc();
        let click = req(usage::TOUCH, vec![step(1.0, 20)], -1);
        set.lock().unwrap().haptic_feedback_enabled = false;
        assert!(matches!(s.vibrate(&click, 1), Status::IgnoredByUsageSettings(_)));
        let mut forced = click.clone();
        forced.flags = FLAG_BYPASS_USER_VIBRATION_SETTINGS;
        assert!(matches!(s.vibrate(&forced, 1), Status::Started(_)), "a caller that bypasses the setting (accessibility, the user pressed a button)");
        sleep(60);
        set.lock().unwrap().haptic_feedback_enabled = true;
        set.lock().unwrap().haptic_feedback_intensity = 1;
        assert!(matches!(s.vibrate(&click, 1), Status::Started(_)));
        sleep(60);
        let amps: Vec<f32> = dev.ons().iter().map(|x| x.1).collect();
        assert_eq!(amps, vec![1.0, 0.6], "LOW intensity plays at 60%");
        set.lock().unwrap().haptic_feedback_intensity = 0;
        assert!(matches!(s.vibrate(&click, 1), Status::IgnoredByUsageSettings(_)), "intensity OFF");
        // alarms ignore the touch settings
        assert!(matches!(s.vibrate(&req(usage::ALARM, vec![step(1.0, 20)], -1), 1), Status::Started(_)));
        s.shutdown();
    }

    #[test]
    fn ringer_mode_and_vibrate_when_ringing_decide_ringtone_and_notification() {
        let s = Settings::default();
        // normal ringer: a ringtone vibrates only with vibrate_when_ringing; a notification does
        assert_eq!(judge(usage::RINGTONE, 0, &s), Err(Status::IgnoredForRinger));
        assert!(judge(usage::NOTIFICATION, 0, &s).is_ok());
        let vib = Settings { vibrate_when_ringing: true, ..s.clone() };
        assert!(judge(usage::RINGTONE, 0, &vib).is_ok());
        // vibrate ringer: both
        let v = Settings { ringer_mode: 1, ..s.clone() };
        assert!(judge(usage::RINGTONE, 0, &v).is_ok() && judge(usage::NOTIFICATION, 0, &v).is_ok());
        // silent: neither, unless the caller bypasses the interruption policy; alarms and touch are not ringer gated
        let silent = Settings { ringer_mode: 0, ..s.clone() };
        assert_eq!(judge(usage::RINGTONE, 0, &silent), Err(Status::IgnoredForRinger));
        assert_eq!(judge(usage::NOTIFICATION, 0, &silent), Err(Status::IgnoredForRinger));
        assert!(judge(usage::NOTIFICATION, FLAG_BYPASS_INTERRUPTION_POLICY, &silent).is_ok());
        assert!(judge(usage::ALARM, 0, &silent).is_ok() && judge(usage::TOUCH, 0, &silent).is_ok());
        // the master switch
        let off = Settings { vibrate_on: false, ..s };
        assert!(judge(usage::NOTIFICATION, 0, &off).is_err() && judge(usage::ALARM, 0, &off).is_ok());
    }

    #[test]
    fn state_listeners_hear_start_and_stop_and_no_motor_means_no_vibrator() {
        let (s, _dev, _) = svc();
        let seen = Arc::new(Mutex::new(vec![]));
        let t = seen.clone();
        s.add_state_listener(Arc::new(move |v| t.lock().unwrap().push(v)));
        s.vibrate(&req(usage::UNKNOWN, vec![step(1.0, 30)], -1), 1);
        sleep(120);
        assert_eq!(*seen.lock().unwrap(), vec![true, false]);
        s.shutdown();
        let none = VibratorService::new(FakeDevice::with_info(None), Arc::new(Mutex::new(Settings::default())));
        assert!(!none.has_vibrator());
        assert_eq!(none.vibrate(&req(usage::UNKNOWN, vec![step(1.0, 30)], -1), 1), Status::IgnoredNoVibrator);
        none.shutdown();
    }

    #[test]
    fn sequential_and_stereo_flatten_for_one_motor_and_haptic_requests_map_constants() {
        let e1 = Effect::Composed { segments: vec![step(1.0, 10)], repeat_index: -1 };
        let e2 = Effect::Composed { segments: vec![step(0.5, 20)], repeat_index: -1 };
        let seq = Combined::Sequential(vec![(0, Combined::Mono(e1.clone())), (50, Combined::Stereo(vec![(1, e1.clone()), (0, e2)]))]);
        let p = flatten(&seq).unwrap();
        assert_eq!(p.steps, vec![Step { duration_ms: 10, amplitude: 1.0 }, Step { duration_ms: 50, amplitude: 0.0 }, Step { duration_ms: 20, amplitude: 0.5 }]);
        let r = haptic_request(10001, "com.example", 0, 0, 0, 0).unwrap();
        assert_eq!(r.usage, usage::TOUCH);
        assert_eq!(flatten(&r.effect).unwrap().steps, effect::prebaked(effect::effect_id::HEAVY_CLICK, 1));
        assert!(haptic_request(10001, "p", -1, 0, 0, 0).is_none());
        assert_eq!(haptic_request(1, "p", 3, 0, 2, 0).unwrap().flags, FLAG_BYPASS_USER_VIBRATION_SETTINGS);
    }

    #[test]
    fn file_settings_parse_and_fall_back() {
        let d = std::env::temp_dir().join(format!("rbhaptics-set-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("vib.conf");
        std::fs::write(&p, "haptic_feedback_enabled=0\nring_vibration_intensity=3\nbogus\nvibrate_when_ringing = 1\nmedia_vibration_intensity=9\n").unwrap();
        let ringer = Arc::new(std::sync::atomic::AtomicI32::new(1));
        let s = FileSettings { path: p, ringer_mode: ringer }.read();
        assert!(!s.haptic_feedback_enabled && s.vibrate_when_ringing && s.ring_intensity == 3 && s.media_intensity == 3 && s.ringer_mode == 1);
        let none = FileSettings { path: d.join("missing"), ringer_mode: Arc::new(std::sync::atomic::AtomicI32::new(2)) }.read();
        assert_eq!(none, Settings::default());
        let _ = std::fs::remove_dir_all(d);
    }
}
