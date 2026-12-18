//! The Linux side: where raw samples come from. A backend knows which of the five RAW sensor kinds the machine has, is told at which
//! period each is wanted (`None` = stop reading it: nobody listens, the hardware may sleep), and pushes samples into a [`SampleSink`].
//! Units are Android's: accelerometer m/s2 (including gravity), gyroscope rad/s, magnetometer uT, light lux, proximity cm.
//!
//! * [`fake::FakeBackend`]: tests and the harness (values injected from code or from a file).
//! * [`iio::IioBackend`]: `/sys/bus/iio/devices/iio:device*` read-only polling (laptops: ambient light; phones with kernel IIO drivers).
//! * [`proxy::SensorProxyBackend`]: `net.hadess.SensorProxy` on the system bus (the Rubisco phone image): light, proximity, and the
//!   accelerometer's ORIENTATION as a quantised gravity vector (iio-sensor-proxy has no raw values).
//! * [`command::CommandBackend`]: a long-running helper that prints one reading per line (libssc's `ssccli` on the OnePlus 6T).

use std::sync::Arc;

pub mod command;
pub mod fake;
pub mod iio;
#[cfg(feature = "dbus")]
pub mod proxy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RawKind {
    Accelerometer,
    Gyroscope,
    Magnetometer,
    Light,
    Proximity,
}

impl RawKind {
    pub const ALL: [RawKind; 5] = [RawKind::Accelerometer, RawKind::Gyroscope, RawKind::Magnetometer, RawKind::Light, RawKind::Proximity];

    /// Continuous sensors are polled at the requested period; the others (light, proximity) report on change.
    pub fn continuous(self) -> bool {
        matches!(self, RawKind::Accelerometer | RawKind::Gyroscope | RawKind::Magnetometer)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawInfo {
    pub kind: RawKind,
    pub name: String,
    pub vendor: String,
    pub max_range: f32,
    pub resolution: f32,
    pub power_ma: f32,
    /// the fastest period the source delivers, microseconds (0 for on-change kinds)
    pub min_delay_us: i32,
}

pub trait SampleSink: Send + Sync {
    /// `timestamp_ns` is CLOCK_BOOTTIME ns (what `SensorEvent.timestamp` is). Light: `v[0]` lux. Proximity: `v[0]` cm.
    fn sample(&self, kind: RawKind, timestamp_ns: i64, v: [f32; 3]);
}

pub trait SensorBackend: Send + Sync {
    fn name(&self) -> String;
    /// What this machine has. Cheap; called once at start and may be called again.
    fn available(&self) -> Vec<RawInfo>;
    /// Starts whatever threads the backend needs; samples go to `sink` while a kind has a period set. Idempotent.
    fn start(&self, sink: Arc<dyn SampleSink>);
    /// `Some(period)`: deliver at that period (on-change kinds: report changes, the period is only an upper bound for repeats);
    /// `None`: stop and release the hardware.
    fn set_rate(&self, kind: RawKind, period_ns: Option<i64>);
    fn shutdown(&self);
}

pub trait Clock: Send + Sync {
    fn now_ns(&self) -> i64;
}

/// CLOCK_BOOTTIME.
pub struct BootClock;

impl Clock for BootClock {
    fn now_ns(&self) -> i64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime with a valid out pointer.
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
    }
}

/// Which of the backends serves which kind: the first one that has it.
pub fn assign(backends: &[Arc<dyn SensorBackend>]) -> Vec<(RawInfo, usize)> {
    let mut out: Vec<(RawInfo, usize)> = vec![];
    for (i, b) in backends.iter().enumerate() {
        for info in b.available() {
            if !out.iter().any(|(o, _)| o.kind == info.kind) {
                out.push((info, i));
            }
        }
    }
    out.sort_by_key(|(o, _)| o.kind);
    out
}

/// Applies a 3x3 mount matrix (row major, device = M * sensor) to a vector.
pub fn mount(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[3] * v[0] + m[4] * v[1] + m[5] * v[2],
        m[6] * v[0] + m[7] * v[1] + m[8] * v[2],
    ]
}

pub const IDENTITY_MATRIX: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// Parses the kernel's `mount_matrix` attribute: `"x0, y0, z0; x1, y1, z1; x2, y2, z2"` (also plain whitespace separated).
pub fn parse_mount_matrix(s: &str) -> Option<[f32; 9]> {
    let nums: Vec<f32> = s.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).collect();
    (nums.len() == 9).then(|| nums.try_into().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_matrix_parses_the_kernels_format() {
        let m = parse_mount_matrix("0, 1, 0; -1, 0, 0; 0, 0, 1\n").unwrap();
        assert_eq!(mount(&m, [1.0, 2.0, 3.0]), [2.0, -1.0, 3.0]);
        assert!(parse_mount_matrix("1, 2").is_none());
        assert_eq!(parse_mount_matrix("1 0 0 0 1 0 0 0 1"), Some(IDENTITY_MATRIX));
    }
}
