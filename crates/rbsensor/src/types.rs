//! Sensor descriptions and the 104-byte event, byte-exact to what the image's `libsensor.so` reads and `libandroid`'s `ASensorEvent` is.
//!
//! The `Sensor` flattening was read from the real `libsensor.so` (`Sensor::unflatten`, Android 16 QPR2, x86_64 disassembly), not from
//! memory: all fields byte-packed in this order
//! `name:S8 vendor:S8 | version handle type minValue maxValue resolution power minDelay fifoReserved fifoMax (10 x 4) | stringType:S8
//! requiredPermission:S8 | runtimePerm:u8 appOp:i32 maxDelay:i32 flags:u32 uuid:[16] id:i32`, where `S8` = `u32 len, bytes, pad to 4`.

/// `ASENSOR_TYPE_*` (`frameworks/native/include/android/sensor.h`).
pub mod ty {
    pub const META_DATA: i32 = 0;
    pub const ACCELEROMETER: i32 = 1;
    pub const MAGNETIC_FIELD: i32 = 2;
    pub const ORIENTATION: i32 = 3;
    pub const GYROSCOPE: i32 = 4;
    pub const LIGHT: i32 = 5;
    pub const PRESSURE: i32 = 6;
    pub const PROXIMITY: i32 = 8;
    pub const GRAVITY: i32 = 9;
    pub const LINEAR_ACCELERATION: i32 = 10;
    pub const ROTATION_VECTOR: i32 = 11;
    pub const MAGNETIC_FIELD_UNCALIBRATED: i32 = 14;
    pub const GAME_ROTATION_VECTOR: i32 = 15;
    pub const GYROSCOPE_UNCALIBRATED: i32 = 16;
    pub const GEOMAGNETIC_ROTATION_VECTOR: i32 = 20;
    pub const ACCELEROMETER_UNCALIBRATED: i32 = 35;
}

/// `SENSOR_FLAG_*` of `hardware/sensors.h`.
pub mod flag {
    pub const WAKE_UP: u32 = 1;
    pub const SHIFT_REPORTING_MODE: u32 = 1;
    pub const MASK_REPORTING_MODE: u32 = 0xE;
    pub const DATA_INJECTION: u32 = 0x10;
}

/// `SENSOR_FLAG_*_MODE` values (before the shift).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportingMode {
    Continuous = 0,
    OnChange = 1,
    OneShot = 2,
    Special = 3,
}

pub const META_DATA_FLUSH_COMPLETE: i32 = 1;
/// `sizeof(ASensorEvent)`; also the `version` field of every event.
pub const EVENT_SIZE: usize = 104;
/// `AppOpsManager.OP_NONE`.
pub const OP_NONE: i32 = -1;

#[derive(Debug, Clone, PartialEq)]
pub struct SensorInfo {
    pub name: String,
    pub vendor: String,
    pub version: i32,
    pub handle: i32,
    pub ty: i32,
    pub min_value: f32,
    pub max_value: f32,
    pub resolution: f32,
    /// mA
    pub power: f32,
    /// microseconds; 0 = on change / special, -1 = one shot
    pub min_delay_us: i32,
    pub fifo_reserved: u32,
    pub fifo_max: u32,
    pub string_type: String,
    pub required_permission: String,
    pub requires_runtime_permission: bool,
    pub required_app_op: i32,
    pub max_delay_us: i32,
    pub flags: u32,
    pub uuid: [u8; 16],
    pub id: i32,
}

impl SensorInfo {
    pub fn reporting_mode(&self) -> ReportingMode {
        match (self.flags & flag::MASK_REPORTING_MODE) >> flag::SHIFT_REPORTING_MODE {
            0 => ReportingMode::Continuous,
            1 => ReportingMode::OnChange,
            2 => ReportingMode::OneShot,
            _ => ReportingMode::Special,
        }
    }

    pub fn flags_for(mode: ReportingMode, wake_up: bool) -> u32 {
        ((mode as u32) << flag::SHIFT_REPORTING_MODE) | if wake_up { flag::WAKE_UP } else { 0 }
    }

    /// The bytes `Sensor::flatten` writes (the size is written separately by the caller).
    pub fn flatten(&self) -> Vec<u8> {
        fn s8(o: &mut Vec<u8>, s: &str) {
            o.extend_from_slice(&(s.len() as u32).to_le_bytes());
            o.extend_from_slice(s.as_bytes());
            while o.len() % 4 != 0 {
                o.push(0);
            }
        }
        let mut o = Vec::with_capacity(160);
        s8(&mut o, &self.name);
        s8(&mut o, &self.vendor);
        o.extend_from_slice(&self.version.to_le_bytes());
        o.extend_from_slice(&self.handle.to_le_bytes());
        o.extend_from_slice(&self.ty.to_le_bytes());
        o.extend_from_slice(&self.min_value.to_le_bytes());
        o.extend_from_slice(&self.max_value.to_le_bytes());
        o.extend_from_slice(&self.resolution.to_le_bytes());
        o.extend_from_slice(&self.power.to_le_bytes());
        o.extend_from_slice(&self.min_delay_us.to_le_bytes());
        o.extend_from_slice(&self.fifo_reserved.to_le_bytes());
        o.extend_from_slice(&self.fifo_max.to_le_bytes());
        s8(&mut o, &self.string_type);
        s8(&mut o, &self.required_permission);
        o.push(self.requires_runtime_permission as u8);
        o.extend_from_slice(&self.required_app_op.to_le_bytes());
        o.extend_from_slice(&self.max_delay_us.to_le_bytes());
        o.extend_from_slice(&self.flags.to_le_bytes());
        o.extend_from_slice(&self.uuid);
        o.extend_from_slice(&self.id.to_le_bytes());
        o
    }

    /// The inverse (the way `Sensor::unflatten` reads it); used by the tests and by anyone who wants to look at a list.
    pub fn unflatten(b: &[u8]) -> Option<SensorInfo> {
        struct R<'a>(&'a [u8], usize);
        impl R<'_> {
            fn take(&mut self, n: usize) -> Option<&[u8]> {
                let s = self.0.get(self.1..self.1.checked_add(n)?)?;
                self.1 += n;
                Some(s)
            }
            fn u32(&mut self) -> Option<u32> {
                Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
            }
            fn i32(&mut self) -> Option<i32> {
                Some(self.u32()? as i32)
            }
            fn f32(&mut self) -> Option<f32> {
                Some(f32::from_bits(self.u32()?))
            }
            fn s8(&mut self) -> Option<String> {
                let n = self.u32()? as usize;
                let s = String::from_utf8_lossy(self.take(n)?).into_owned();
                self.take((4 - n % 4) % 4)?;
                Some(s)
            }
        }
        let mut r = R(b, 0);
        let name = r.s8()?;
        let vendor = r.s8()?;
        let version = r.i32()?;
        let handle = r.i32()?;
        let ty = r.i32()?;
        let min_value = r.f32()?;
        let max_value = r.f32()?;
        let resolution = r.f32()?;
        let power = r.f32()?;
        let min_delay_us = r.i32()?;
        let fifo_reserved = r.u32()?;
        let fifo_max = r.u32()?;
        let string_type = r.s8()?;
        let required_permission = r.s8()?;
        let requires_runtime_permission = r.take(1)?[0] != 0;
        let required_app_op = r.i32()?;
        let max_delay_us = r.i32()?;
        let flags = r.u32()?;
        let uuid: [u8; 16] = r.take(16)?.try_into().ok()?;
        let id = r.i32()?;
        Some(SensorInfo {
            name,
            vendor,
            version,
            handle,
            ty,
            min_value,
            max_value,
            resolution,
            power,
            min_delay_us,
            fifo_reserved,
            fifo_max,
            string_type,
            required_permission,
            requires_runtime_permission,
            required_app_op,
            max_delay_us,
            flags,
            uuid,
            id,
        })
    }
}

/// `ASensorEvent` / `sensors_event_t` (little endian, 104 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensorEvent {
    pub sensor: i32,
    pub ty: i32,
    pub timestamp_ns: i64,
    pub data: [f32; 16],
    pub flags: i32,
}

impl SensorEvent {
    pub fn new(sensor: i32, ty: i32, timestamp_ns: i64, values: &[f32]) -> SensorEvent {
        let mut data = [0f32; 16];
        for (d, v) in data.iter_mut().zip(values) {
            *d = *v;
        }
        SensorEvent { sensor, ty, timestamp_ns, data, flags: 0 }
    }

    /// `SENSOR_TYPE_META_DATA` / `META_DATA_FLUSH_COMPLETE` of `handle` (what `SensorEventConnection::flushSensor` sends).
    pub fn flush_complete(handle: i32, timestamp_ns: i64) -> SensorEvent {
        let mut e = SensorEvent { sensor: 0, ty: ty::META_DATA, timestamp_ns, data: [0.0; 16], flags: 0 };
        e.data[0] = f32::from_bits(META_DATA_FLUSH_COMPLETE as u32);
        e.data[1] = f32::from_bits(handle as u32);
        e
    }

    pub fn is_flush_complete(&self) -> Option<i32> {
        (self.ty == ty::META_DATA && self.data[0].to_bits() as i32 == META_DATA_FLUSH_COMPLETE).then(|| self.data[1].to_bits() as i32)
    }

    pub fn to_bytes(&self) -> [u8; EVENT_SIZE] {
        let mut o = [0u8; EVENT_SIZE];
        o[0..4].copy_from_slice(&(EVENT_SIZE as i32).to_le_bytes());
        o[4..8].copy_from_slice(&self.sensor.to_le_bytes());
        o[8..12].copy_from_slice(&self.ty.to_le_bytes());
        // reserved0 stays 0
        o[16..24].copy_from_slice(&self.timestamp_ns.to_le_bytes());
        for (i, f) in self.data.iter().enumerate() {
            o[24 + 4 * i..28 + 4 * i].copy_from_slice(&f.to_bits().to_le_bytes());
        }
        o[88..92].copy_from_slice(&self.flags.to_le_bytes());
        o
    }

    pub fn from_bytes(b: &[u8]) -> Option<SensorEvent> {
        if b.len() < EVENT_SIZE || i32::from_le_bytes(b[0..4].try_into().ok()?) != EVENT_SIZE as i32 {
            return None;
        }
        let mut data = [0f32; 16];
        for (i, d) in data.iter_mut().enumerate() {
            *d = f32::from_bits(u32::from_le_bytes(b[24 + 4 * i..28 + 4 * i].try_into().ok()?));
        }
        Some(SensorEvent {
            sensor: i32::from_le_bytes(b[4..8].try_into().ok()?),
            ty: i32::from_le_bytes(b[8..12].try_into().ok()?),
            timestamp_ns: i64::from_le_bytes(b[16..24].try_into().ok()?),
            data,
            flags: i32::from_le_bytes(b[88..92].try_into().ok()?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SensorInfo {
        SensorInfo {
            name: "Rubisco Accelerometer".into(),
            vendor: "Rubisco".into(),
            version: 1,
            handle: 3,
            ty: ty::ACCELEROMETER,
            min_value: -39.2,
            max_value: 39.2,
            resolution: 0.0012,
            power: 0.2,
            min_delay_us: 5000,
            fifo_reserved: 0,
            fifo_max: 0,
            string_type: "android.sensor.accelerometer".into(),
            required_permission: String::new(),
            requires_runtime_permission: false,
            required_app_op: OP_NONE,
            max_delay_us: 200_000,
            flags: SensorInfo::flags_for(ReportingMode::Continuous, false),
            uuid: [0; 16],
            id: -1,
        }
    }

    #[test]
    fn flatten_round_trips_and_is_byte_packed() {
        let s = sample();
        let b = s.flatten();
        assert_eq!(SensorInfo::unflatten(&b), Some(s.clone()));
        // name (4 + 21 -> 28), vendor (4 + 7 -> 12), 10 words, two strings, then 1 + 4 + 4 + 4 + 16 + 4
        let strings = 28 + 12 + 4 + 28 + 4;
        assert_eq!(b.len(), strings + 40 + 33);
        // the layout libsensor reads: the first fixed word after the two strings is the version, the third the type
        assert_eq!(&b[40..44], &1i32.to_le_bytes());
        assert_eq!(&b[48..52], &1i32.to_le_bytes());
        assert!(SensorInfo::unflatten(&b[..b.len() - 1]).is_none());
    }

    #[test]
    fn event_layout_is_asensorevent() {
        let e = SensorEvent::new(7, ty::GYROSCOPE, 123_456_789, &[1.0, 2.0, 3.0]);
        let b = e.to_bytes();
        assert_eq!(b.len(), 104);
        assert_eq!(i32::from_le_bytes(b[0..4].try_into().unwrap()), 104);
        assert_eq!(i32::from_le_bytes(b[4..8].try_into().unwrap()), 7);
        assert_eq!(i32::from_le_bytes(b[8..12].try_into().unwrap()), 4);
        assert_eq!(i64::from_le_bytes(b[16..24].try_into().unwrap()), 123_456_789);
        assert_eq!(f32::from_le_bytes(b[24..28].try_into().unwrap()), 1.0);
        assert_eq!(f32::from_le_bytes(b[32..36].try_into().unwrap()), 3.0);
        assert_eq!(SensorEvent::from_bytes(&b), Some(e));
    }

    #[test]
    fn flush_complete_carries_the_handle_in_meta_data() {
        let e = SensorEvent::flush_complete(9, 5);
        let b = e.to_bytes();
        assert_eq!(i32::from_le_bytes(b[4..8].try_into().unwrap()), 0, "sensor field of a meta event is 0");
        assert_eq!(i32::from_le_bytes(b[24..28].try_into().unwrap()), META_DATA_FLUSH_COMPLETE);
        assert_eq!(i32::from_le_bytes(b[28..32].try_into().unwrap()), 9);
        assert_eq!(e.is_flush_complete(), Some(9));
    }
}
