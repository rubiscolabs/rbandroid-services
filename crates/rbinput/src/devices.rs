//! Input devices and the answers `IInputManager` needs about them
//! (frameworks/base `InputManagerService.java`, `android.view.InputDevice`,
//! `IInputManager.aidl`).
//!
//! `InputManagerModel` is the device list + the few settings (pointer speed, tablet mode) behind
//! the client-side `InputManagerGlobal`/`InputDevice` calls. The binder adapter converts
//! `DeviceInfo` to the `InputDevice` parcel (field order in `InputDevice.writeToParcel`:
//! KeyCharacterMap, id, generation, controllerNumber, name, vendorId, productId, deviceBus,
//! descriptor, isExternal, isVirtual, sources, keyboardType, keyboardLanguageTag,
//! keyboardLayoutType, hasVibrator, hasMicrophone, hasSensor, hasBattery, hostUsiVersion,
//! associatedDisplayId, enabled, motion ranges (axis, source, min, max, flat, fuzz, resolution),
//! shouldSmoothScroll).

use std::collections::{BTreeMap, BTreeSet};

use crate::consts::*;
use crate::event::*;

pub const KEYBOARD_TYPE_NONE: i32 = 0;
pub const KEYBOARD_TYPE_NON_ALPHABETIC: i32 = 1;
pub const KEYBOARD_TYPE_ALPHABETIC: i32 = 2;
/// `InputDevice.MAX_RANGES`
pub const MAX_MOTION_RANGES: usize = 1000;
/// `InputManager.SWITCH_STATE_*` as returned by `isInTabletMode` / `isMicMuted`
pub const SWITCH_STATE_UNKNOWN: i32 = -1;
pub const SWITCH_STATE_OFF: i32 = 0;
pub const SWITCH_STATE_ON: i32 = 1;
/// `InputManager.MIN_POINTER_SPEED` / `MAX_POINTER_SPEED` / `DEFAULT_POINTER_SPEED`
pub const MIN_POINTER_SPEED: i32 = -7;
pub const MAX_POINTER_SPEED: i32 = 7;
pub const DEFAULT_POINTER_SPEED: i32 = 0;

/// `InputDevice.MotionRange`
#[derive(Clone, Debug, PartialEq)]
pub struct MotionRange {
    pub axis: i32,
    pub source: u32,
    pub min: f32,
    pub max: f32,
    pub flat: f32,
    pub fuzz: f32,
    pub resolution: f32,
}

/// What the dispatcher and `IInputManager` know about one input device (`InputDeviceInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub generation: i32,
    pub controller_number: i32,
    pub name: String,
    pub vendor_id: i32,
    pub product_id: i32,
    pub device_bus: i32,
    /// stable unique descriptor (`InputDeviceIdentifier::descriptor`)
    pub descriptor: String,
    pub is_external: bool,
    pub is_virtual: bool,
    pub sources: u32,
    pub keyboard_type: i32,
    pub keyboard_language_tag: Option<String>,
    pub keyboard_layout_type: Option<String>,
    pub has_vibrator: bool,
    pub has_microphone: bool,
    pub has_sensor: bool,
    pub has_battery: bool,
    /// `HostUsiVersion` (major, minor), none = not an USI host
    pub host_usi_version: Option<(i32, i32)>,
    pub associated_display_id: DisplayId,
    pub enabled: bool,
    pub motion_ranges: Vec<MotionRange>,
    pub should_smooth_scroll: bool,
    /// key codes the device can produce (for `hasKeys`)
    pub supported_keys: BTreeSet<i32>,
}

impl DeviceInfo {
    fn base(id: DeviceId, name: &str, sources: u32) -> DeviceInfo {
        DeviceInfo {
            id,
            generation: 1,
            controller_number: 0,
            name: name.to_string(),
            vendor_id: 0,
            product_id: 0,
            device_bus: 0,
            descriptor: format!("rubisco:{name}"),
            is_external: false,
            is_virtual: false,
            sources,
            keyboard_type: KEYBOARD_TYPE_NONE,
            keyboard_language_tag: None,
            keyboard_layout_type: None,
            has_vibrator: false,
            has_microphone: false,
            has_sensor: false,
            has_battery: false,
            host_usi_version: None,
            associated_display_id: INVALID_DISPLAY_ID,
            enabled: true,
            motion_ranges: Vec::new(),
            should_smooth_scroll: false,
            supported_keys: BTreeSet::new(),
        }
    }

    /// A direct-touch screen of `width x height` pixels (what the shell's wl_touch becomes):
    /// X/Y ranges are the pixel extents, pressure/size/touch axes normalized.
    pub fn touchscreen(id: DeviceId, name: &str, width: i32, height: i32, display: DisplayId) -> DeviceInfo {
        let mut d = DeviceInfo::base(id, name, AINPUT_SOURCE_TOUCHSCREEN);
        d.associated_display_id = display;
        let s = AINPUT_SOURCE_TOUCHSCREEN;
        d.motion_ranges = vec![
            MotionRange { axis: AMOTION_EVENT_AXIS_X, source: s, min: 0.0, max: (width - 1) as f32, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_Y, source: s, min: 0.0, max: (height - 1) as f32, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_PRESSURE, source: s, min: 0.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_SIZE, source: s, min: 0.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_TOUCH_MAJOR, source: s, min: 0.0, max: ((width * width + height * height) as f32).sqrt(), flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_TOUCH_MINOR, source: s, min: 0.0, max: ((width * width + height * height) as f32).sqrt(), flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_TOOL_MAJOR, source: s, min: 0.0, max: ((width * width + height * height) as f32).sqrt(), flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_TOOL_MINOR, source: s, min: 0.0, max: ((width * width + height * height) as f32).sqrt(), flat: 0.0, fuzz: 0.0, resolution: 0.0 },
        ];
        d
    }

    /// A full alphabetic keyboard (`SOURCE_KEYBOARD`, `KEYBOARD_TYPE_ALPHABETIC`).
    pub fn keyboard(id: DeviceId, name: &str) -> DeviceInfo {
        let mut d = DeviceInfo::base(id, name, AINPUT_SOURCE_KEYBOARD);
        d.keyboard_type = KEYBOARD_TYPE_ALPHABETIC;
        d.supported_keys = (1..=300).collect();
        d
    }

    /// A mouse (`SOURCE_MOUSE`): X/Y over the display, vertical and horizontal scroll.
    pub fn mouse(id: DeviceId, name: &str, display: DisplayId) -> DeviceInfo {
        let mut d = DeviceInfo::base(id, name, AINPUT_SOURCE_MOUSE);
        d.associated_display_id = display;
        d.should_smooth_scroll = true;
        let s = AINPUT_SOURCE_MOUSE;
        d.motion_ranges = vec![
            MotionRange { axis: AMOTION_EVENT_AXIS_X, source: s, min: -f32::MAX, max: f32::MAX, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_Y, source: s, min: -f32::MAX, max: f32::MAX, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_PRESSURE, source: s, min: 0.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_VSCROLL, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_HSCROLL, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
        ];
        d
    }

    /// A mouse while a window has the pointer capture (`CursorInputMapper` in `MODE_POINTER_RELATIVE`): `SOURCE_MOUSE_RELATIVE`, X / Y are
    /// movements (range -1..1 as the reader reports them), no display association, same wheel.
    pub fn mouse_relative(id: DeviceId, name: &str) -> DeviceInfo {
        let mut d = DeviceInfo::base(id, name, AINPUT_SOURCE_MOUSE_RELATIVE);
        d.should_smooth_scroll = true;
        let s = AINPUT_SOURCE_MOUSE_RELATIVE;
        d.motion_ranges = vec![
            MotionRange { axis: AMOTION_EVENT_AXIS_X, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_Y, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_PRESSURE, source: s, min: 0.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_VSCROLL, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
            MotionRange { axis: AMOTION_EVENT_AXIS_HSCROLL, source: s, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 },
        ];
        d
    }

    /// An evdev gamepad as Android lists it: `SOURCE_GAMEPAD | SOURCE_JOYSTICK` (`JoystickInputMapper`): two sticks (X, Y, Z, RZ = -1..1 with a
    /// dead zone), two triggers (LTRIGGER, RTRIGGER 0..1) and the hat (HAT_X, HAT_Y -1..1). `controller` is the player number (1-based).
    pub fn gamepad(id: DeviceId, name: &str, controller: i32) -> DeviceInfo {
        let s = AINPUT_SOURCE_GAMEPAD | AINPUT_SOURCE_JOYSTICK;
        let mut d = DeviceInfo::base(id, name, s);
        d.controller_number = controller;
        d.is_external = true;
        d.keyboard_type = KEYBOARD_TYPE_NON_ALPHABETIC;
        let stick = |axis| MotionRange { axis, source: AINPUT_SOURCE_JOYSTICK, min: -1.0, max: 1.0, flat: 0.1, fuzz: 0.0, resolution: 0.0 };
        let trig = |axis| MotionRange { axis, source: AINPUT_SOURCE_JOYSTICK, min: 0.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 };
        let hat = |axis| MotionRange { axis, source: AINPUT_SOURCE_JOYSTICK, min: -1.0, max: 1.0, flat: 0.0, fuzz: 0.0, resolution: 0.0 };
        // AMOTION_EVENT_AXIS_X Y Z RZ LTRIGGER RTRIGGER HAT_X HAT_Y = 0 1 11 14 17 18 15 16
        d.motion_ranges = vec![stick(0), stick(1), stick(11), stick(14), trig(17), trig(18), hat(15), hat(16)];
        d
    }

    /// The always-present virtual keyboard (`VIRTUAL_KEYBOARD_ID`, "Virtual"): the device id given
    /// to injected events.
    pub fn virtual_keyboard() -> DeviceInfo {
        let mut d = DeviceInfo::keyboard(VIRTUAL_KEYBOARD_ID, "Virtual");
        d.is_virtual = true;
        d.descriptor = "a718a782d34c5d7f24e24ea2cfa8f6ede6ccb6b9".into();
        d
    }

    pub fn motion_range(&self, axis: i32, source: u32) -> Option<&MotionRange> {
        self.motion_ranges.iter().find(|r| r.axis == axis && r.source & source == source)
    }
    pub fn supports_source(&self, mask: u32) -> bool {
        self.sources & mask == mask || (self.sources & mask & !AINPUT_SOURCE_CLASS_MASK) != 0
    }
}

/// A listener registered with `registerInputDevicesChangedListener`: identified by the adapter
/// (the caller pid is the key in InputManagerService: one listener per process).
pub type ListenerId = u64;

/// Errors of `IInputManager` calls, mapped by the adapter to the Java exception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerError {
    /// `SecurityException` ("The calling process has already registered an
    /// InputDevicesChangedListener.")
    AlreadyRegistered,
    /// `IllegalArgumentException`
    InvalidArgument(String),
    NoSuchDevice,
}

/// The state behind the `IInputManager` calls an app makes.
#[derive(Debug)]
pub struct InputManagerModel {
    devices: BTreeMap<DeviceId, DeviceInfo>,
    next_device_id: DeviceId,
    pointer_speed: i32,
    tentative_pointer_speed: Option<i32>,
    tablet_mode: i32,
    mic_muted: i32,
    listeners: BTreeMap<i32 /*pid*/, ListenerId>,
    changed_pending: bool,
    pub velocity_tracker_strategy: Option<String>,
}

impl Default for InputManagerModel {
    fn default() -> Self {
        InputManagerModel::new()
    }
}

impl InputManagerModel {
    /// A model containing only the virtual keyboard.
    pub fn new() -> InputManagerModel {
        let mut devices = BTreeMap::new();
        devices.insert(VIRTUAL_KEYBOARD_ID, DeviceInfo::virtual_keyboard());
        InputManagerModel {
            devices,
            next_device_id: 1,
            pointer_speed: DEFAULT_POINTER_SPEED,
            tentative_pointer_speed: None,
            tablet_mode: SWITCH_STATE_OFF,
            mic_muted: SWITCH_STATE_OFF,
            listeners: BTreeMap::new(),
            changed_pending: false,
            velocity_tracker_strategy: None,
        }
    }

    /// Add a device (the shell saw a new seat capability): assigns the id (ignoring `info.id`),
    /// generation 1. Returns the id.
    pub fn add_device(&mut self, mut info: DeviceInfo) -> DeviceId {
        let id = self.next_device_id;
        self.next_device_id += 1;
        info.id = id;
        info.generation = 1;
        self.devices.insert(id, info);
        self.changed_pending = true;
        id
    }

    pub fn remove_device(&mut self, id: DeviceId) -> bool {
        let removed = self.devices.remove(&id).is_some();
        self.changed_pending |= removed;
        removed
    }

    /// All devices in id order (the order `getInputDeviceIds` reports).
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.values().cloned().collect()
    }

    // ---- IInputManager ----------------------------------------------------------------------

    /// `getInputDevice`: null (None) for unknown ids.
    pub fn get_input_device(&self, id: DeviceId) -> Option<&DeviceInfo> {
        self.devices.get(&id)
    }

    /// `getInputDeviceIds`
    pub fn get_input_device_ids(&self) -> Vec<DeviceId> {
        self.devices.keys().copied().collect()
    }

    /// `enableInputDevice`: bumps the generation so clients refresh.
    pub fn enable_input_device(&mut self, id: DeviceId) -> Result<(), ManagerError> {
        self.set_enabled(id, true)
    }
    /// `disableInputDevice`
    pub fn disable_input_device(&mut self, id: DeviceId) -> Result<(), ManagerError> {
        self.set_enabled(id, false)
    }
    fn set_enabled(&mut self, id: DeviceId, enabled: bool) -> Result<(), ManagerError> {
        let d = self.devices.get_mut(&id).ok_or(ManagerError::NoSuchDevice)?;
        if d.enabled != enabled {
            d.enabled = enabled;
            d.generation += 1;
            self.changed_pending = true;
        }
        Ok(())
    }

    /// `hasKeys(deviceId, sourceMask, keyCodes, keyExists)`: `Some(per-key flags)` when the device
    /// exists (and matches the source mask), `None` otherwise (the AIDL returns false).
    pub fn has_keys(&self, device_id: DeviceId, source_mask: u32, key_codes: &[i32]) -> Option<Vec<bool>> {
        let sources_match = |d: &DeviceInfo| d.sources & source_mask != 0 || source_mask == AINPUT_SOURCE_ANY;
        let result = |d: &DeviceInfo| key_codes.iter().map(|k| d.supported_keys.contains(k)).collect::<Vec<_>>();
        if device_id >= 0 {
            let d = self.devices.get(&device_id)?;
            if !sources_match(d) {
                return None;
            }
            return Some(result(d));
        }
        // device id -1: any device matching the source mask has the key
        let mut out = vec![false; key_codes.len()];
        let mut any = false;
        for d in self.devices.values().filter(|d| sources_match(d)) {
            any = true;
            for (o, r) in out.iter_mut().zip(result(d)) {
                *o |= r;
            }
        }
        if any { Some(out) } else { None }
    }

    /// `getKeyCodeForKeyLocation`: without a keyboard layout map the location key code is the
    /// identity (QWERTY physical = logical).
    pub fn get_key_code_for_key_location(&self, device_id: DeviceId, location_key_code: i32) -> i32 {
        if self.devices.contains_key(&device_id) { location_key_code } else { AKEYCODE_UNKNOWN }
    }

    /// `getMousePointerSpeed`
    pub fn get_mouse_pointer_speed(&self) -> i32 {
        self.tentative_pointer_speed.unwrap_or(self.pointer_speed)
    }
    /// The persistent setting (`Settings.System.POINTER_SPEED`).
    pub fn set_pointer_speed(&mut self, speed: i32) -> Result<(), ManagerError> {
        Self::check_speed(speed)?;
        self.pointer_speed = speed;
        Ok(())
    }
    /// `tryPointerSpeed`: temporary, until the next `set_pointer_speed` / `reset_try_pointer_speed`.
    pub fn try_pointer_speed(&mut self, speed: i32) -> Result<(), ManagerError> {
        Self::check_speed(speed)?;
        self.tentative_pointer_speed = Some(speed);
        Ok(())
    }
    pub fn reset_try_pointer_speed(&mut self) {
        self.tentative_pointer_speed = None;
    }
    fn check_speed(speed: i32) -> Result<(), ManagerError> {
        if !(MIN_POINTER_SPEED..=MAX_POINTER_SPEED).contains(&speed) {
            return Err(ManagerError::InvalidArgument("speed out of range".into()));
        }
        Ok(())
    }

    /// `isInTabletMode` (`SWITCH_STATE_*`)
    pub fn is_in_tablet_mode(&self) -> i32 {
        self.tablet_mode
    }
    pub fn set_tablet_mode(&mut self, state: i32) {
        self.tablet_mode = state;
    }
    /// `isMicMuted`
    pub fn is_mic_muted(&self) -> i32 {
        self.mic_muted
    }

    /// `registerInputDevicesChangedListener`: one per calling pid, else `AlreadyRegistered`
    /// (a `SecurityException`).
    pub fn register_input_devices_changed_listener(&mut self, pid: i32, listener: ListenerId) -> Result<(), ManagerError> {
        if self.listeners.contains_key(&pid) {
            return Err(ManagerError::AlreadyRegistered);
        }
        self.listeners.insert(pid, listener);
        Ok(())
    }
    /// The listener's process died.
    pub fn listener_died(&mut self, pid: i32) {
        self.listeners.remove(&pid);
    }

    /// `[id0, generation0, id1, generation1, ...]`, the payload of
    /// `IInputDevicesChangedListener.onInputDevicesChanged`.
    pub fn device_ids_and_generation(&self) -> Vec<i32> {
        let mut v = Vec::with_capacity(self.devices.len() * 2);
        for d in self.devices.values() {
            v.push(d.id);
            v.push(d.generation);
        }
        v
    }

    /// If the device list changed since the last call: the notifications to send, one per
    /// registered listener (`deliverInputDevicesChanged`).
    pub fn take_devices_changed_notifications(&mut self) -> Vec<(ListenerId, Vec<i32>)> {
        if !self.changed_pending {
            return Vec::new();
        }
        self.changed_pending = false;
        let payload = self.device_ids_and_generation();
        self.listeners.values().map(|l| (*l, payload.clone())).collect()
    }

    /// `getSensorList`, `getLights`, `getVibratorIds`: no such hardware here.
    pub fn get_vibrator_ids(&self, _device: DeviceId) -> Vec<i32> {
        Vec::new()
    }

    /// Whole-model snapshot to feed `Dispatcher::notify_input_devices_changed`.
    pub fn snapshot(&self) -> Vec<DeviceInfo> {
        self.devices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_starts_with_virtual_keyboard() {
        let m = InputManagerModel::new();
        assert_eq!(m.get_input_device_ids(), vec![-1]);
        let d = m.get_input_device(-1).unwrap();
        assert!(d.is_virtual);
        assert_eq!(d.keyboard_type, KEYBOARD_TYPE_ALPHABETIC);
        assert!(m.get_input_device(7).is_none());
    }

    #[test]
    fn add_remove_and_change_notifications() {
        let mut m = InputManagerModel::new();
        m.register_input_devices_changed_listener(100, 1).unwrap();
        assert_eq!(m.register_input_devices_changed_listener(100, 2), Err(ManagerError::AlreadyRegistered));
        m.register_input_devices_changed_listener(101, 2).unwrap();
        let id = m.add_device(DeviceInfo::touchscreen(0, "ts", 1080, 2340, 0));
        assert_eq!(id, 1);
        let n = m.take_devices_changed_notifications();
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].1, vec![-1, 1, 1, 1]);
        assert!(m.take_devices_changed_notifications().is_empty());
        m.disable_input_device(id).unwrap();
        assert_eq!(m.get_input_device(id).unwrap().generation, 2);
        assert!(!m.get_input_device(id).unwrap().enabled);
        assert_eq!(m.take_devices_changed_notifications()[0].1, vec![-1, 1, 1, 2]);
        assert_eq!(m.disable_input_device(99), Err(ManagerError::NoSuchDevice));
        m.listener_died(100);
        assert!(m.remove_device(id));
        assert_eq!(m.take_devices_changed_notifications().len(), 1);
    }

    #[test]
    fn has_keys_and_speed() {
        let mut m = InputManagerModel::new();
        let kb = m.add_device(DeviceInfo::keyboard(0, "kb"));
        let ts = m.add_device(DeviceInfo::touchscreen(0, "ts", 100, 100, 0));
        assert_eq!(m.has_keys(kb, AINPUT_SOURCE_KEYBOARD, &[AKEYCODE_A, 9999]), Some(vec![true, false]));
        assert_eq!(m.has_keys(ts, AINPUT_SOURCE_KEYBOARD, &[AKEYCODE_A]), None); // wrong source
        assert_eq!(m.has_keys(99, AINPUT_SOURCE_ANY, &[AKEYCODE_A]), None);
        // -1: any device
        assert_eq!(m.has_keys(-1, AINPUT_SOURCE_KEYBOARD, &[AKEYCODE_A]), Some(vec![true]));
        m.set_pointer_speed(3).unwrap();
        assert_eq!(m.get_mouse_pointer_speed(), 3);
        m.try_pointer_speed(-5).unwrap();
        assert_eq!(m.get_mouse_pointer_speed(), -5);
        m.reset_try_pointer_speed();
        assert_eq!(m.get_mouse_pointer_speed(), 3);
        assert!(m.try_pointer_speed(8).is_err());
    }

    #[test]
    fn touchscreen_ranges() {
        let d = DeviceInfo::touchscreen(5, "ts", 1080, 2340, 0);
        let x = d.motion_range(AMOTION_EVENT_AXIS_X, AINPUT_SOURCE_TOUCHSCREEN).unwrap();
        assert_eq!((x.min, x.max), (0.0, 1079.0));
        let y = d.motion_range(AMOTION_EVENT_AXIS_Y, AINPUT_SOURCE_TOUCHSCREEN).unwrap();
        assert_eq!(y.max, 2339.0);
        assert!(d.motion_range(AMOTION_EVENT_AXIS_VSCROLL, AINPUT_SOURCE_TOUCHSCREEN).is_none());
        assert!(is_pointer_source(d.sources));
    }
}
