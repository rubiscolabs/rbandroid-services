//! The Linux side: something that can make the motor run. One method that matters, `on(duration, amplitude)`: start now, the hardware
//! stops by itself after `duration_ms` (so a crash of this process never leaves the motor running), `off()` cuts it short.

use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceInfo {
    /// the motor can run at different strengths (FF_RUMBLE magnitude); false = on / off only
    pub amplitude_control: bool,
    /// shortest pulse that is felt, ms
    pub min_pulse_ms: u32,
}

pub trait HapticDevice: Send + Sync {
    fn name(&self) -> String;
    /// `None`: no motor here (the vibrator service then reports no vibrators).
    fn info(&self) -> Option<DeviceInfo>;
    fn on(&self, duration_ms: u32, amplitude: f32) -> Result<(), String>;
    fn off(&self);
}

/// Records what it was asked, with times; for tests and for `RB_HAPTICS=fake` runs.
pub struct FakeDevice {
    pub calls: Mutex<Vec<FakeCall>>,
    pub fail: Mutex<bool>,
    start: Instant,
    info: Option<DeviceInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FakeCall {
    On { at_ms: u64, duration_ms: u32, amplitude: f32 },
    Off { at_ms: u64 },
}

impl FakeDevice {
    pub fn new() -> Arc<FakeDevice> {
        FakeDevice::with_info(Some(DeviceInfo { amplitude_control: true, min_pulse_ms: 4 }))
    }
    pub fn with_info(info: Option<DeviceInfo>) -> Arc<FakeDevice> {
        Arc::new(FakeDevice { calls: Mutex::new(vec![]), fail: Mutex::new(false), start: Instant::now(), info })
    }
    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().unwrap().clone()
    }
    pub fn ons(&self) -> Vec<(u32, f32)> {
        self.calls().iter().filter_map(|c| if let FakeCall::On { duration_ms, amplitude, .. } = c { Some((*duration_ms, *amplitude)) } else { None }).collect()
    }
}

impl HapticDevice for FakeDevice {
    fn name(&self) -> String {
        "fake".into()
    }
    fn info(&self) -> Option<DeviceInfo> {
        self.info
    }
    fn on(&self, duration_ms: u32, amplitude: f32) -> Result<(), String> {
        if *self.fail.lock().unwrap() {
            return Err("fake failure".into());
        }
        self.calls.lock().unwrap().push(FakeCall::On { at_ms: self.start.elapsed().as_millis() as u64, duration_ms, amplitude });
        Ok(())
    }
    fn off(&self) {
        self.calls.lock().unwrap().push(FakeCall::Off { at_ms: self.start.elapsed().as_millis() as u64 });
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// evdev force feedback
// ---------------------------------------------------------------------------------------------------------------------------------

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_GAIN: u16 = 0x60;
/// `_IOW('E', 0x80, struct ff_effect)` (48 bytes) and `_IOW('E', 0x81, int)`.
const EVIOCSFF: libc::c_ulong = 0x4030_4580;
const EVIOCRMFF: libc::c_ulong = 0x4004_4581;
/// `EVIOCGBIT(EV_FF, len)` = `_IOC(_IOC_READ, 'E', 0x20 + ev, len)`
fn eviocgbit(ev: u32, len: u32) -> libc::c_ulong {
    (2u64 << 30 | (len as u64) << 16 | (b'E' as u64) << 8 | (0x20 + ev) as u64) as libc::c_ulong
}

/// `struct ff_effect` for a rumble, 48 bytes on a 64-bit kernel (same layout the compositor's `haptics.zig` uses).
#[repr(C)]
#[derive(Clone, Copy)]
struct FfEffect {
    ty: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    replay_length: u16,
    replay_delay: u16,
    _pad: u16,
    strong: u16,
    weak: u16,
    _rest: [u8; 28],
}

const _: () = assert!(std::mem::size_of::<FfEffect>() == 48);

#[repr(C)]
struct InputEvent {
    sec: i64,
    usec: i64,
    ty: u16,
    code: u16,
    value: i32,
}

/// The motor as an evdev force-feedback node (`/dev/input/eventN` of "spmi_haptics" on the OnePlus 6T). One effect slot is re-uploaded
/// for every pulse (the driver takes a duration and a magnitude per effect). FF_GAIN is NEVER touched: the shell owns the user's
/// overall strength (`rbc_haptics_set_gain`) and both of us open the same node.
pub struct FfDevice {
    path: String,
    fd: Mutex<Option<std::os::fd::OwnedFd>>,
    slot: Mutex<i16>,
}

impl FfDevice {
    /// `RB_HAPTICS_DEVICE`, else the first `/sys/class/input/event*/device/name` that says haptic / vibrator and has FF_RUMBLE.
    pub fn discover(sys_input: &std::path::Path, dev_dir: &std::path::Path) -> Option<Arc<FfDevice>> {
        if let Ok(p) = std::env::var("RB_HAPTICS_DEVICE") {
            return Some(Arc::new(FfDevice { path: p, fd: Mutex::new(None), slot: Mutex::new(-1) }));
        }
        let mut names: Vec<_> = std::fs::read_dir(sys_input).ok()?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("event")).collect();
        names.sort_by_key(|n| n[5..].parse::<u32>().unwrap_or(u32::MAX));
        for n in names {
            let name = std::fs::read_to_string(sys_input.join(&n).join("device/name")).unwrap_or_default().to_lowercase();
            if name.contains("haptic") || name.contains("vibr") {
                return Some(Arc::new(FfDevice { path: dev_dir.join(&n).to_string_lossy().into_owned(), fd: Mutex::new(None), slot: Mutex::new(-1) }));
            }
        }
        None
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    fn open(&self) -> Result<std::os::fd::RawFd, String> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let mut g = self.fd.lock().unwrap();
        if let Some(f) = g.as_ref() {
            return Ok(f.as_raw_fd());
        }
        let c = std::ffi::CString::new(self.path.clone()).map_err(|e| e.to_string())?;
        // SAFETY: open of a path with a valid C string.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(format!("open {}: {}", self.path, std::io::Error::last_os_error()));
        }
        // SAFETY: a fresh fd.
        let o = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let raw = o.as_raw_fd();
        // FF_RUMBLE must be advertised
        let mut bits = [0u8; 16];
        // SAFETY: ioctl with a buffer of the stated length.
        let r = unsafe { libc::ioctl(raw, eviocgbit(EV_FF as u32, bits.len() as u32) as _, bits.as_mut_ptr()) };
        if r < 0 || bits[(FF_RUMBLE / 8) as usize] & (1 << (FF_RUMBLE % 8)) == 0 {
            return Err(format!("{} has no FF_RUMBLE", self.path));
        }
        *g = Some(o);
        Ok(raw)
    }

    fn write_event(fd: i32, code: u16, value: i32) -> bool {
        let e = InputEvent { sec: 0, usec: 0, ty: EV_FF, code, value };
        // SAFETY: write of a repr(C) struct to our fd.
        let n = unsafe { libc::write(fd, (&e as *const InputEvent).cast(), std::mem::size_of::<InputEvent>()) };
        n == std::mem::size_of::<InputEvent>() as isize
    }
}

impl HapticDevice for FfDevice {
    fn name(&self) -> String {
        format!("evdev-ff {}", self.path)
    }

    fn info(&self) -> Option<DeviceInfo> {
        self.open().ok().map(|_| DeviceInfo { amplitude_control: true, min_pulse_ms: 4 })
    }

    fn on(&self, duration_ms: u32, amplitude: f32) -> Result<(), String> {
        let fd = self.open()?;
        let mut slot = self.slot.lock().unwrap();
        let mut e = FfEffect { ty: FF_RUMBLE, id: *slot, direction: 0, trigger_button: 0, trigger_interval: 0, replay_length: duration_ms.min(0x7fff) as u16, replay_delay: 0, _pad: 0, strong: (amplitude.clamp(0.0, 1.0) * 65535.0) as u16, weak: 0, _rest: [0; 28] };
        // SAFETY: EVIOCSFF with a 48-byte ff_effect; the kernel fills `id` for a new effect.
        if unsafe { libc::ioctl(fd, EVIOCSFF as _, &mut e as *mut FfEffect) } < 0 {
            let err = std::io::Error::last_os_error();
            // the node went away or was reopened: forget it, the next call opens again
            *self.fd.lock().unwrap() = None;
            *slot = -1;
            return Err(format!("EVIOCSFF {}: {err}", self.path));
        }
        *slot = e.id;
        if !FfDevice::write_event(fd, e.id as u16, 1) {
            *self.fd.lock().unwrap() = None;
            *slot = -1;
            return Err(format!("play on {} failed", self.path));
        }
        Ok(())
    }

    fn off(&self) {
        let (Ok(fd), slot) = (self.open(), *self.slot.lock().unwrap()) else { return };
        if slot >= 0 {
            let _ = FfDevice::write_event(fd, slot as u16, 0);
        }
    }
}

impl Drop for FfDevice {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        if let (Some(f), slot) = (self.fd.lock().unwrap().as_ref(), *self.slot.lock().unwrap()) {
            if slot >= 0 {
                // SAFETY: EVIOCRMFF takes the effect id by value.
                unsafe { libc::ioctl(f.as_raw_fd(), EVIOCRMFF as _, slot as libc::c_int) };
            }
        }
        let _ = FF_GAIN;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ff_structs_have_the_kernels_sizes_and_offsets() {
        assert_eq!(std::mem::size_of::<FfEffect>(), 48);
        let e = FfEffect { ty: 0x50, id: -1, direction: 0, trigger_button: 0, trigger_interval: 0, replay_length: 16, replay_delay: 0, _pad: 0, strong: 0x9000, weak: 0, _rest: [0; 28] };
        let b: [u8; 48] = unsafe { std::mem::transmute(e) };
        assert_eq!(u16::from_le_bytes([b[0], b[1]]), 0x50, "type @0");
        assert_eq!(i16::from_le_bytes([b[2], b[3]]), -1, "id @2");
        assert_eq!(u16::from_le_bytes([b[10], b[11]]), 16, "replay.length @10");
        assert_eq!(u16::from_le_bytes([b[16], b[17]]), 0x9000, "rumble.strong_magnitude @16 (the union starts at 16)");
        assert_eq!(std::mem::size_of::<InputEvent>(), 24);
        assert_eq!(EVIOCSFF, 0x40304580);
        // EVIOCGBIT(EV_FF=0x15, 16): read dir, 'E', 0x35, len 16
        assert_eq!(eviocgbit(0x15, 16), 0x8010_4535);
    }

    #[test]
    fn discovery_picks_the_haptics_node_by_name() {
        let d = std::env::temp_dir().join(format!("rbhaptics-sys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (n, name) in [("event0", "gpio-keys"), ("event3", "spmi_haptics"), ("event5", "Touchscreen")] {
            std::fs::create_dir_all(d.join(n).join("device")).unwrap();
            std::fs::write(d.join(n).join("device/name"), format!("{name}\n")).unwrap();
        }
        let dev = FfDevice::discover(&d, std::path::Path::new("/dev/input")).expect("found");
        assert_eq!(dev.path(), "/dev/input/event3");
        assert!(dev.info().is_none(), "no such node here: no motor reported, no panic");
        assert!(FfDevice::discover(&d.join("nope"), std::path::Path::new("/dev/input")).is_none());
        let _ = std::fs::remove_dir_all(d);
    }
}
