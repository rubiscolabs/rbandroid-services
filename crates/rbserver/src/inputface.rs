//! The device side of `IInputManager` (`input` service): the device list and the `InputDevice` parcels.
//!
//! Devices of the Rubisco phone as an app sees them: the virtual keyboard (`-1`, `Virtual.kcm`: what `KeyCharacterMap.load(-1)`
//! and injected events use), a touchscreen of the display's size (`1`, no key map), and the keyboard the shell forwards (`2`, the id
//! `InputGlue` stamps on key events, `Generic.kcm`). Field order: `InputDevice.writeToParcel` (rbinput `devices.rs` has the list).

use std::path::Path;
use std::sync::Arc;

use rbbinder::Parcel;
use rbinput::devices::DeviceInfo;

use crate::facade::{Handler, TableFace};
use crate::kcm::{self, KeyCharacterMap};

pub struct InputDevices {
    devices: Vec<(DeviceInfo, Option<KeyCharacterMap>)>,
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
            devices: vec![
                (DeviceInfo::virtual_keyboard(), virt),
                (DeviceInfo::touchscreen(1, "rubisco-touchscreen", display.0, display.1, 0), None),
                (kbd, generic),
                (DeviceInfo::mouse(3, "rubisco-mouse", 0), None),
            ],
        }
    }

    pub fn ids(&self) -> Vec<i32> {
        self.devices.iter().map(|(d, _)| d.id).collect()
    }

    /// `InputDevice.writeToParcel` of device `id`.
    pub fn write_device(&self, p: &mut Parcel, id: i32) -> bool {
        let Some((d, map)) = self.devices.iter().find(|(d, _)| d.id == id) else { return false };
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

/// Adds the device answers to the `input` face.
pub fn serve(f: TableFace, devices: Arc<InputDevices>) -> TableFace {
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
    f.handle("getInputDeviceIds", get_ids).handle("getInputDevice", get_dev)
}
