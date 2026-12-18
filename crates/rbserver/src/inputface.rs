//! The device side of `IInputManager` (`input` service): the device list and the `InputDevice` parcels.
//!
//! Devices of the Rubisco phone as an app sees them: the virtual keyboard (`-1`, `Virtual.kcm`: what `KeyCharacterMap.load(-1)`
//! and injected events use), a touchscreen of the display's size (`1`, no key map), and the keyboard the shell forwards (`2`, the id
//! `InputGlue` stamps on key events, `Generic.kcm`). Field order: `InputDevice.writeToParcel` (rbinput `devices.rs` has the list).

use std::path::Path;
use std::sync::{Arc, Mutex};

use rbbinder::{Parcel, SpIBinder, FLAG_ONEWAY};
use rbinput::devices::DeviceInfo;

use crate::facade::{Handler, TableFace};
use crate::kcm::{self, KeyCharacterMap};

/// The id of the mouse in the list (the one `InputGlue`'s mouse assembler stamps on its events).
pub const MOUSE_ID: i32 = 3;
const LISTENER_DESCRIPTOR: &str = "android.hardware.input.IInputDevicesChangedListener";

pub struct InputDevices {
    devices: Mutex<Vec<(DeviceInfo, Option<KeyCharacterMap>)>>,
    /// `registerInputDevicesChangedListener`: one per calling process (pid), as `InputManagerService` keeps them
    listeners: Mutex<Vec<(i32, SpIBinder)>>,
}

impl InputDevices {
    /// `root`: the Android root as this process sees it (`/` inside the chroot).
    pub fn new(root: &Path, display: (i32, i32)) -> InputDevices {
        let load = |name: &str| {
            let path = root.join("system/usr/keychars").join(name);
            match KeyCharacterMap::load(&path, &format!("/system/usr/keychars/{name}")) {
                Ok(m) => Some(m),
                Err(e) => {
                    eprintln!("rbserver: input: key character map {name} not loaded: {e}");
                    None
                }
            }
        };
        let virt = load("Virtual.kcm");
        let generic = load("Generic.kcm").or_else(|| virt.clone());
        let mut kbd = DeviceInfo::keyboard(2, "rubisco-keyboard");
        kbd.is_external = true;
        InputDevices {
            devices: Mutex::new(vec![
                (DeviceInfo::virtual_keyboard(), virt),
                (DeviceInfo::touchscreen(1, "rubisco-touchscreen", display.0, display.1, 0), None),
                (kbd, generic),
                (DeviceInfo::mouse(MOUSE_ID, "rubisco-mouse", 0), None),
            ]),
            listeners: Mutex::new(Vec::new()),
        }
    }

    pub fn ids(&self) -> Vec<i32> {
        self.devices.lock().unwrap().iter().map(|(d, _)| d.id).collect()
    }

    /// `[id0, generation0, id1, generation1, ...]`: the payload of `onInputDevicesChanged`.
    pub fn ids_and_generations(&self) -> Vec<i32> {
        self.devices.lock().unwrap().iter().flat_map(|(d, _)| [d.id, d.generation]).collect()
    }

    /// `registerInputDevicesChangedListener`: one per process. `false` = this process already has one (a `SecurityException`).
    pub fn register_listener(&self, pid: i32, l: SpIBinder) -> bool {
        let mut v = self.listeners.lock().unwrap();
        if v.iter().any(|(p, _)| *p == pid) {
            return false;
        }
        v.push((pid, l));
        true
    }

    /// `deliverInputDevicesChanged`: tells every listener the list (ids and generations); one that cannot be reached is dropped.
    fn notify_listeners(&self) {
        let payload = self.ids_and_generations();
        let mut v = self.listeners.lock().unwrap();
        v.retain(|(_, l)| {
            let mut d = Parcel::new();
            d.write_interface_token(LISTENER_DESCRIPTOR);
            d.write_i32_array(Some(&payload));
            l.transact(1, &d, FLAG_ONEWAY).is_ok()
        });
    }

    /// A device appeared (a gamepad plugged in, a mouse): listeners are told, apps then `getInputDevice` it.
    pub fn add_device(&self, d: DeviceInfo) {
        {
            let mut v = self.devices.lock().unwrap();
            v.retain(|(x, _)| x.id != d.id);
            v.push((d, None));
        }
        self.notify_listeners();
    }

    /// A device went away.
    pub fn remove_device(&self, id: i32) -> bool {
        let gone = {
            let mut v = self.devices.lock().unwrap();
            let n = v.len();
            v.retain(|(x, _)| x.id != id);
            v.len() != n
        };
        if gone {
            self.notify_listeners();
        }
        gone
    }

    /// The window that has the pointer capture changed: the mouse is `SOURCE_MOUSE_RELATIVE` while it is captured, `SOURCE_MOUSE` else
    /// (`InputReader` reconfigures the mouse and its generation changes: apps re-read it after the listener fired).
    pub fn set_pointer_captured(&self, captured: bool) {
        let changed = {
            let mut v = self.devices.lock().unwrap();
            let Some((d, _)) = v.iter_mut().find(|(d, _)| d.id == MOUSE_ID) else { return };
            let is_rel = d.sources == rbinput::consts::AINPUT_SOURCE_MOUSE_RELATIVE;
            if is_rel == captured {
                false
            } else {
                let next_gen = d.generation + 1;
                *d = if captured { DeviceInfo::mouse_relative(MOUSE_ID, "rubisco-mouse") } else { DeviceInfo::mouse(MOUSE_ID, "rubisco-mouse", 0) };
                d.generation = next_gen;
                true
            }
        };
        if changed {
            self.notify_listeners();
        }
    }

    /// `InputDevice.writeToParcel` of device `id`.
    pub fn write_device(&self, p: &mut Parcel, id: i32) -> bool {
        let devices = self.devices.lock().unwrap();
        let Some((d, map)) = devices.iter().find(|(d, _)| d.id == id) else { return false };
        kcm::write_java(p, d.id, map.as_ref());
        p.write_i32(d.id);
        p.write_i32(d.generation);
        p.write_i32(d.controller_number);
        p.write_string16(Some(&d.name));
        p.write_i32(d.vendor_id);
        p.write_i32(d.product_id);
        p.write_i32(d.device_bus);
        p.write_string16(Some(&d.descriptor));
        p.write_i32(d.is_external as i32);
        p.write_i32(d.is_virtual as i32);
        p.write_i32(d.sources as i32);
        p.write_i32(d.keyboard_type);
        p.write_string8(d.keyboard_language_tag.as_deref());
        p.write_string8(d.keyboard_layout_type.as_deref());
        p.write_i32(d.has_vibrator as i32);
        p.write_i32(d.has_microphone as i32);
        p.write_i32(d.has_sensor as i32);
        p.write_i32(d.has_battery as i32);
        let (major, minor) = d.host_usi_version.unwrap_or((-1, -1));
        p.write_i32(major);
        p.write_i32(minor);
        p.write_i32(d.associated_display_id);
        p.write_i32(d.enabled as i32);
        p.write_i32(d.motion_ranges.len() as i32);
        for r in &d.motion_ranges {
            p.write_i32(r.axis);
            p.write_i32(r.source as i32);
            p.write_f32(r.min);
            p.write_f32(r.max);
            p.write_f32(r.flat);
            p.write_f32(r.fuzz);
            p.write_f32(r.resolution);
        }
        p.write_bool(d.should_smooth_scroll);
        true
    }
}

/// Adds the device answers to the `input` face, the device-change listeners and `requestPointerCapture` (`input` = the dispatcher's glue,
/// when the system has one).
pub fn serve(f: TableFace, devices: Arc<InputDevices>, input: Option<Arc<crate::inputglue::InputGlue>>) -> TableFace {
    if let Some(i) = &input {
        // the mouse is a relative device while a window has the capture
        let dev = devices.clone();
        i.observe_pointer_capture(Arc::new(move |c| dev.set_pointer_captured(c.mode != rbinput::dispatcher::PointerCaptureMode::Uncaptured)));
    }
    let reg = devices.clone();
    let register: Handler = Box::new(move |d, r| {
        let l = d.read_strong_binder().map_err(|_| rbbinder::Status::illegal_argument("registerInputDevicesChangedListener: no listener".to_string()))?;
        let l = l.ok_or_else(|| rbbinder::Status::null_pointer("listener"))?;
        if !reg.register_listener(rbbinder::calling_pid(), l) {
            return Err(rbbinder::Status::security("The calling process has already registered an InputDevicesChangedListener."));
        }
        r.write_no_exception();
        Ok(())
    });
    // oneway: `IInputManager.requestPointerCapture(IBinder inputChannelToken, PointerCaptureMode mode)` (A16 QPR2: the mode, not a boolean)
    let capture: Handler = Box::new(move |d, _r| {
        let token = d.read_strong_binder().ok().flatten();
        let mode = d.read_i32().unwrap_or(-1);
        if let (Some(t), Some(i)) = (token, &input) {
            i.request_pointer_capture(&t, mode);
        }
        Ok(())
    });
    let ids = devices.clone();
    let get_ids: Handler = Box::new(move |_d, r| {
        r.write_no_exception();
        let v = ids.ids();
        r.write_i32(v.len() as i32);
        for i in v {
            r.write_i32(i);
        }
        Ok(())
    });
    let get_dev: Handler = Box::new(move |d, r| {
        let id = d.read_i32().map_err(|_| rbbinder::Status::illegal_argument("getInputDevice: no id".to_string()))?;
        r.write_no_exception();
        // writeTypedObject: a marker, then the parcelable (or a lone 0 for null)
        if devices.ids().contains(&id) {
            r.write_i32(1);
            devices.write_device(r, id);
        } else {
            r.write_i32(0);
        }
        Ok(())
    });
    f.handle("getInputDeviceIds", get_ids).handle("getInputDevice", get_dev).handle("registerInputDevicesChangedListener", register).handle("requestPointerCapture", capture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::binder::FnService;
    use std::sync::atomic::{AtomicI32, Ordering};

    static SEEN: AtomicI32 = AtomicI32::new(0);
    static LAST: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    /// the listener is a plain function: its counters are global, so the two tests take turns
    static GUARD: Mutex<()> = Mutex::new(());

    fn on_changed(code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> i32 {
        assert_eq!(code, 1, "onInputDevicesChanged");
        assert!(data.enforce_interface(LISTENER_DESCRIPTOR));
        *LAST.lock().unwrap() = data.read_i32_array().unwrap().unwrap();
        SEEN.fetch_add(1, Ordering::SeqCst);
        0
    }

    fn listener() -> SpIBinder {
        SpIBinder::new_local(FnService { descriptor: LISTENER_DESCRIPTOR.into(), f: on_changed as fn(u32, &mut Parcel, &mut Parcel, u32) -> i32 })
    }

    fn devices() -> InputDevices {
        InputDevices::new(Path::new("/nonexistent"), (1080, 2340))
    }

    fn mouse_sources(d: &InputDevices) -> u32 {
        d.devices.lock().unwrap().iter().find(|(x, _)| x.id == MOUSE_ID).map(|(x, _)| x.sources).unwrap()
    }

    #[test]
    fn the_mouse_is_a_relative_device_while_captured_and_listeners_are_told() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let d = devices();
        assert_eq!(mouse_sources(&d), rbinput::consts::AINPUT_SOURCE_MOUSE);
        let before = d.ids_and_generations();
        assert!(d.register_listener(100, listener()));
        assert!(!d.register_listener(100, listener()), "one listener per process");
        assert!(d.register_listener(101, listener()));
        let seen = SEEN.load(Ordering::SeqCst);

        d.set_pointer_captured(true);
        assert_eq!(mouse_sources(&d), rbinput::consts::AINPUT_SOURCE_MOUSE_RELATIVE);
        assert_eq!(SEEN.load(Ordering::SeqCst), seen + 2, "both listeners");
        // [id, generation, ...]: the mouse's generation went up, the others did not
        let after = LAST.lock().unwrap().clone();
        let i = after.chunks(2).position(|c| c[0] == MOUSE_ID).unwrap();
        assert_eq!(after[2 * i + 1], before[2 * i + 1] + 1);
        assert_eq!(after.len(), before.len());
        // the same state again is no change
        d.set_pointer_captured(true);
        assert_eq!(SEEN.load(Ordering::SeqCst), seen + 2);
        // released: absolute mouse again, generation up once more
        d.set_pointer_captured(false);
        assert_eq!(mouse_sources(&d), rbinput::consts::AINPUT_SOURCE_MOUSE);
        let again = LAST.lock().unwrap().clone();
        assert_eq!(again[2 * i + 1], before[2 * i + 1] + 2);
    }

    #[test]
    fn a_gamepad_that_is_plugged_in_appears_and_goes_away() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let d = devices();
        let n = d.ids().len();
        assert!(d.register_listener(7, listener()));
        let seen = SEEN.load(Ordering::SeqCst);
        d.add_device(DeviceInfo::gamepad(40, "Pad", 1));
        assert_eq!(d.ids().len(), n + 1);
        assert_eq!(SEEN.load(Ordering::SeqCst), seen + 1);
        assert!(LAST.lock().unwrap().chunks(2).any(|c| c[0] == 40));
        let mut p = Parcel::new();
        assert!(d.write_device(&mut p, 40));
        assert!(d.remove_device(40));
        assert!(!d.remove_device(40));
        assert_eq!(d.ids().len(), n);
        assert_eq!(SEEN.load(Ordering::SeqCst), seen + 2);
        let pad = DeviceInfo::gamepad(41, "Pad2", 2);
        assert!(pad.sources & rbinput::consts::AINPUT_SOURCE_GAMEPAD == rbinput::consts::AINPUT_SOURCE_GAMEPAD && pad.sources & rbinput::consts::AINPUT_SOURCE_JOYSTICK == rbinput::consts::AINPUT_SOURCE_JOYSTICK);
    }
}
