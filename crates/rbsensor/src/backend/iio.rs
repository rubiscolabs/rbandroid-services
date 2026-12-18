//! Linux IIO through sysfs, read only: `/sys/bus/iio/devices/iio:deviceN/{in_accel,in_anglvel,in_magn,in_illuminance,in_proximity}_*`.
//! Nothing is ever written (no `sampling_frequency`, no buffer enable): the files are polled at the requested period by one thread,
//! which only runs while some kind has a period. That is slower than the triggered buffer but needs no privilege beyond read access
//! and cannot disturb whoever else uses the device. The root is a parameter (tests build a fake sysfs under a temp dir).
//!
//! Units follow the IIO ABI: acceleration m/s2, angular velocity rad/s, magnetic field GAUSS (x100 = uT), illuminance lux, proximity raw
//! (distance scale where `in_proximity_scale` exists, else raw 0/1 is mapped to near 0 cm / far 5 cm). Value = (raw + offset) * scale.
//! The device's `mount_matrix` (or `in_<chan>_mount_matrix`) is applied to the vector kinds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{mount, parse_mount_matrix, BootClock, Clock, RawInfo, RawKind, SampleSink, SensorBackend, IDENTITY_MATRIX};

#[derive(Debug, Clone)]
struct Source {
    kind: RawKind,
    dir: PathBuf,
    /// attribute names of the three raw channels (or the single one for light / proximity)
    raw: Vec<String>,
    scale: Vec<f32>,
    offset: Vec<f32>,
    matrix: [f32; 9],
    name: String,
    unit: f32,
}

pub struct IioBackend {
    sources: Vec<Source>,
    clock: Arc<dyn Clock>,
    st: Arc<Mutex<HashMap<RawKind, i64>>>,
    sink: Arc<Mutex<Option<Arc<dyn SampleSink>>>>,
    stop: Arc<AtomicBool>,
    running: AtomicBool,
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read_f(p: &Path) -> Option<f32> {
    read(p)?.parse().ok()
}

fn first_existing(dir: &Path, names: &[&str]) -> Option<String> {
    names.iter().find(|n| dir.join(n).is_file()).map(|s| s.to_string())
}

/// One scale for the family (`in_accel_scale`) or one per axis (`in_accel_x_scale`).
fn scale_of(dir: &Path, family: &str, axis: &str) -> f32 {
    read_f(&dir.join(format!("in_{family}_{axis}_scale"))).or_else(|| read_f(&dir.join(format!("in_{family}_scale")))).unwrap_or(1.0)
}

fn offset_of(dir: &Path, family: &str, axis: &str) -> f32 {
    read_f(&dir.join(format!("in_{family}_{axis}_offset"))).or_else(|| read_f(&dir.join(format!("in_{family}_offset")))).unwrap_or(0.0)
}

fn matrix_of(dir: &Path, family: &str) -> [f32; 9] {
    [format!("in_{family}_mount_matrix"), "mount_matrix".to_string()]
        .iter()
        .find_map(|n| read(&dir.join(n)).and_then(|s| parse_mount_matrix(&s)))
        .unwrap_or(IDENTITY_MATRIX)
}

impl IioBackend {
    /// Looks at `root` (normally `/sys/bus/iio/devices`). A machine without IIO has no sources and the backend offers nothing.
    pub fn discover(root: &Path) -> Arc<IioBackend> {
        let mut sources: Vec<Source> = vec![];
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root).map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default();
        dirs.sort();
        for dir in dirs {
            if !dir.file_name().map(|n| n.to_string_lossy().starts_with("iio:device")).unwrap_or(false) {
                continue;
            }
            let name = read(&dir.join("name")).unwrap_or_else(|| "iio".into());
            let mut add = |kind: RawKind, family: &str, unit: f32| {
                if sources.iter().any(|s| s.kind == kind) {
                    return;
                }
                let raw: Vec<String> = ["x", "y", "z"].iter().filter_map(|a| first_existing(&dir, &[&format!("in_{family}_{a}_raw")])).collect();
                if raw.len() == 3 {
                    sources.push(Source {
                        kind,
                        dir: dir.clone(),
                        scale: ["x", "y", "z"].iter().map(|a| scale_of(&dir, family, a)).collect(),
                        offset: ["x", "y", "z"].iter().map(|a| offset_of(&dir, family, a)).collect(),
                        raw,
                        matrix: matrix_of(&dir, family),
                        name: name.clone(),
                        unit,
                    });
                }
            };
            add(RawKind::Accelerometer, "accel", 1.0);
            add(RawKind::Gyroscope, "anglvel", 1.0);
            add(RawKind::Magnetometer, "magn", 100.0);
            if !sources.iter().any(|s| s.kind == RawKind::Light) {
                if let Some(raw) = first_existing(&dir, &["in_illuminance_raw", "in_illuminance_input", "in_illuminance0_raw", "in_illuminance0_input"]) {
                    let fam = if raw.contains("illuminance0") { "illuminance0" } else { "illuminance" };
                    sources.push(Source {
                        kind: RawKind::Light,
                        scale: vec![if raw.ends_with("_input") { 1.0 } else { scale_of(&dir, fam, "") }],
                        offset: vec![if raw.ends_with("_input") { 0.0 } else { read_f(&dir.join(format!("in_{fam}_offset"))).unwrap_or(0.0) }],
                        raw: vec![raw],
                        dir: dir.clone(),
                        matrix: IDENTITY_MATRIX,
                        name: name.clone(),
                        unit: 1.0,
                    });
                }
            }
            if !sources.iter().any(|s| s.kind == RawKind::Proximity) {
                if let Some(raw) = first_existing(&dir, &["in_proximity_raw", "in_proximity_input", "in_distance_raw", "in_distance_input"]) {
                    sources.push(Source {
                        kind: RawKind::Proximity,
                        scale: vec![read_f(&dir.join("in_proximity_scale")).unwrap_or(1.0)],
                        offset: vec![0.0],
                        raw: vec![raw],
                        dir: dir.clone(),
                        matrix: IDENTITY_MATRIX,
                        name: name.clone(),
                        unit: 1.0,
                    });
                }
            }
        }
        Arc::new(IioBackend {
            sources,
            clock: Arc::new(BootClock),
            st: Arc::new(Mutex::new(HashMap::new())),
            sink: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            running: AtomicBool::new(false),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    fn read_source(s: &Source) -> Option<[f32; 3]> {
        match s.kind {
            RawKind::Light => {
                let raw = read_f(&s.dir.join(&s.raw[0]))?;
                Some([((raw + s.offset[0]) * s.scale[0]).max(0.0), 0.0, 0.0])
            }
            RawKind::Proximity => {
                let raw = read_f(&s.dir.join(&s.raw[0]))?;
                let v = (raw + s.offset[0]) * s.scale[0];
                // a raw count with a distance scale is a distance; a 0/1 flag is near / far
                Some([if s.scale[0] == 1.0 && raw <= 1.0 { if raw > 0.5 { 0.0 } else { 5.0 } } else { v }, 0.0, 0.0])
            }
            _ => {
                let mut v = [0f32; 3];
                for i in 0..3 {
                    v[i] = (read_f(&s.dir.join(&s.raw[i]))? + s.offset[i]) * s.scale[i] * s.unit;
                }
                Some(mount(&s.matrix, v))
            }
        }
    }

    /// One reading of a kind now (tests and diagnostics).
    pub fn read_now(&self, kind: RawKind) -> Option<[f32; 3]> {
        self.sources.iter().find(|s| s.kind == kind).and_then(IioBackend::read_source)
    }

    fn info(s: &Source) -> RawInfo {
        let (max, res, power, delay) = match s.kind {
            RawKind::Accelerometer => (78.4532, 0.0024, 0.2, 10_000),
            RawKind::Gyroscope => (34.9066, 0.001, 0.5, 10_000),
            RawKind::Magnetometer => (4912.0, 0.15, 0.3, 20_000),
            RawKind::Light => (65535.0, 1.0, 0.01, 0),
            RawKind::Proximity => (5.0, 5.0, 0.01, 0),
        };
        RawInfo { kind: s.kind, name: format!("{} {}", s.name, kind_name(s.kind)), vendor: "Linux IIO".into(), max_range: max, resolution: res, power_ma: power, min_delay_us: delay }
    }
}

fn kind_name(k: RawKind) -> &'static str {
    match k {
        RawKind::Accelerometer => "Accelerometer",
        RawKind::Gyroscope => "Gyroscope",
        RawKind::Magnetometer => "Magnetometer",
        RawKind::Light => "Light Sensor",
        RawKind::Proximity => "Proximity Sensor",
    }
}

impl SensorBackend for IioBackend {
    fn name(&self) -> String {
        "iio".into()
    }

    fn available(&self) -> Vec<RawInfo> {
        self.sources.iter().map(IioBackend::info).collect()
    }

    fn start(&self, sink: Arc<dyn SampleSink>) {
        *self.sink.lock().unwrap() = Some(sink);
        if self.sources.is_empty() || self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let (sources, st, sinkc, stop, clock) = (self.sources.clone(), self.st.clone(), self.sink.clone(), self.stop.clone(), self.clock.clone());
        std::thread::Builder::new()
            .name("rbsensor-iio".into())
            .spawn(move || {
                let mut due: HashMap<RawKind, i64> = HashMap::new();
                let mut last: HashMap<RawKind, [f32; 3]> = HashMap::new();
                while !stop.load(Ordering::Relaxed) {
                    let periods: HashMap<RawKind, i64> = st.lock().unwrap().clone();
                    let now = clock.now_ns();
                    let mut wait = 50_000_000i64;
                    for s in &sources {
                        let Some(&p) = periods.get(&s.kind) else {
                            due.remove(&s.kind);
                            last.remove(&s.kind);
                            continue;
                        };
                        // on-change kinds are checked at a relaxed rate (the sensor is slow anyway)
                        let p = if s.kind.continuous() { p } else { p.clamp(100_000_000, 1_000_000_000) };
                        let d = *due.entry(s.kind).or_insert(now);
                        if now >= d {
                            due.insert(s.kind, now + p);
                            if let Some(v) = IioBackend::read_source(s) {
                                if s.kind.continuous() || last.get(&s.kind) != Some(&v) {
                                    last.insert(s.kind, v);
                                    if let Some(k) = sinkc.lock().unwrap().clone() {
                                        k.sample(s.kind, now, v);
                                    }
                                }
                            }
                        }
                        wait = wait.min((due[&s.kind] - now).max(500_000));
                    }
                    std::thread::sleep(Duration::from_nanos(wait as u64));
                }
            })
            .expect("iio thread");
    }

    fn set_rate(&self, kind: RawKind, period_ns: Option<i64>) {
        let mut st = self.st.lock().unwrap();
        match period_ns {
            Some(p) => {
                st.insert(kind, p.max(2_000_000));
            }
            None => {
                st.remove(&kind);
            }
        }
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn tree(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbsensor-iio-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn w(d: &Path, n: &str, v: &str) {
        std::fs::write(d.join(n), v).unwrap();
    }

    #[test]
    fn accelerometer_scale_offset_and_mount_matrix() {
        let root = tree("accel");
        let d = root.join("iio:device3");
        std::fs::create_dir_all(&d).unwrap();
        w(&d, "name", "bmi160\n");
        for (a, r) in [("x", "100"), ("y", "-200"), ("z", "1000")] {
            w(&d, &format!("in_accel_{a}_raw"), r);
        }
        w(&d, "in_accel_scale", "0.01");
        // sensor x is device y, sensor y is device -x
        w(&d, "in_accel_mount_matrix", "0, 1, 0; -1, 0, 0; 0, 0, 1");
        let b = IioBackend::discover(&root);
        let a = b.available();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].kind, RawKind::Accelerometer);
        assert!(a[0].name.starts_with("bmi160"));
        let v = b.read_now(RawKind::Accelerometer).unwrap();
        // (1, -2, 10) in the sensor frame -> (y, -x, z) = (-2, -1, 10)
        assert!((v[0] + 2.0).abs() < 1e-5 && (v[1] + 1.0).abs() < 1e-5 && (v[2] - 10.0).abs() < 1e-5, "{v:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ambient_light_like_a_laptop_has_it() {
        let root = tree("als");
        let d = root.join("iio:device0");
        std::fs::create_dir_all(&d).unwrap();
        w(&d, "name", "als\n");
        w(&d, "in_illuminance_raw", "24\n");
        w(&d, "in_illuminance_scale", "1.000000000\n");
        w(&d, "in_illuminance_offset", "0\n");
        let b = IioBackend::discover(&root);
        assert_eq!(b.available().len(), 1);
        assert_eq!(b.read_now(RawKind::Light), Some([24.0, 0.0, 0.0]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn magnetometer_gauss_become_microtesla() {
        let root = tree("mag");
        let d = root.join("iio:device1");
        std::fs::create_dir_all(&d).unwrap();
        for (a, r) in [("x", "0"), ("y", "200"), ("z", "-420")] {
            w(&d, &format!("in_magn_{a}_raw"), r);
        }
        w(&d, "in_magn_scale", "0.001");
        let b = IioBackend::discover(&root);
        let v = b.read_now(RawKind::Magnetometer).unwrap();
        assert!((v[1] - 20.0).abs() < 1e-3 && (v[2] + 42.0).abs() < 1e-3, "{v:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn no_iio_means_no_sensors_and_a_missing_root_is_fine() {
        let b = IioBackend::discover(Path::new("/nonexistent/iio"));
        assert!(b.is_empty() && b.available().is_empty());
        b.start(Arc::new(NopSink));
    }

    struct NopSink;
    impl SampleSink for NopSink {
        fn sample(&self, _: RawKind, _: i64, _: [f32; 3]) {}
    }

    #[test]
    fn polling_reports_changes_only_for_light_and_every_period_for_vectors() {
        let root = tree("poll");
        let d = root.join("iio:device0");
        std::fs::create_dir_all(&d).unwrap();
        w(&d, "in_illuminance_raw", "10");
        for a in ["x", "y", "z"] {
            w(&d, &format!("in_accel_{a}_raw"), "1");
        }
        let b = IioBackend::discover(&root);
        struct C(AtomicUsize, AtomicUsize);
        impl SampleSink for C {
            fn sample(&self, k: RawKind, _: i64, _: [f32; 3]) {
                if k == RawKind::Light { self.0.fetch_add(1, Ordering::SeqCst); } else { self.1.fetch_add(1, Ordering::SeqCst); }
            }
        }
        let c = Arc::new(C(AtomicUsize::new(0), AtomicUsize::new(0)));
        b.start(c.clone());
        b.set_rate(RawKind::Light, Some(100_000_000));
        b.set_rate(RawKind::Accelerometer, Some(10_000_000));
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(c.0.load(Ordering::SeqCst), 1, "unchanged light is reported once");
        assert!(c.1.load(Ordering::SeqCst) >= 15, "accelerometer polled at ~100 Hz: {}", c.1.load(Ordering::SeqCst));
        w(&d, "in_illuminance_raw", "99");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(c.0.load(Ordering::SeqCst), 2);
        b.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }
}
