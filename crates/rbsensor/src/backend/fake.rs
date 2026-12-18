//! A backend that makes its own data: the harness' injection point and the tests' control.
//!
//! * `inject(kind, v)` sets the current value of a kind and pushes a sample at once (what a driver does on an interrupt).
//! * While a kind has a period set, the last value is repeated at that period by one pacing thread (continuous kinds; on-change kinds
//!   only when injected).
//! * `inject_file(path)`: the file is re-read every 20 ms when its mtime changes; each line `accel|gyro|mag X Y Z`, `light LUX`,
//!   `prox CM` sets that kind (a host script appends to it: `RB_SENSOR_INJECT=/out/sensors.inject`).
//! * `scenario_tabletop()`: a phone lying flat that is slowly turned about its z axis (what `RB_SENSORS=fake` runs with no injection).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::{BootClock, Clock, RawInfo, RawKind, SampleSink, SensorBackend};

pub const G: f32 = 9.80665;

struct State {
    sink: Option<Arc<dyn SampleSink>>,
    values: HashMap<RawKind, [f32; 3]>,
    periods: HashMap<RawKind, i64>,
    next_due: HashMap<RawKind, i64>,
    file: Option<(std::path::PathBuf, Option<SystemTime>)>,
    scenario: bool,
}

pub struct FakeBackend {
    kinds: Vec<RawKind>,
    clock: Arc<dyn Clock>,
    st: Arc<Mutex<State>>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl FakeBackend {
    /// All five kinds, resting flat: accelerometer (0, 0, g), no rotation, a field of (0, 20, -42) uT, 100 lux, far.
    pub fn new() -> Arc<FakeBackend> {
        FakeBackend::with_kinds(&RawKind::ALL)
    }

    pub fn with_kinds(kinds: &[RawKind]) -> Arc<FakeBackend> {
        let mut values = HashMap::new();
        values.insert(RawKind::Accelerometer, [0.0, 0.0, G]);
        values.insert(RawKind::Gyroscope, [0.0; 3]);
        values.insert(RawKind::Magnetometer, [0.0, 20.0, -42.0]);
        values.insert(RawKind::Light, [100.0, 0.0, 0.0]);
        values.insert(RawKind::Proximity, [5.0, 0.0, 0.0]);
        Arc::new(FakeBackend {
            kinds: kinds.to_vec(),
            clock: Arc::new(BootClock),
            st: Arc::new(Mutex::new(State { sink: None, values, periods: HashMap::new(), next_due: HashMap::new(), file: None, scenario: false })),
            running: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn with_clock(self: Arc<Self>, clock: Arc<dyn Clock>) -> Arc<FakeBackend> {
        let s = Arc::try_unwrap(self).ok().expect("with_clock before sharing");
        Arc::new(FakeBackend { clock, ..s })
    }

    pub fn inject_file(&self, path: &std::path::Path) {
        self.st.lock().unwrap().file = Some((path.to_path_buf(), None));
    }

    pub fn scenario_tabletop(&self) {
        self.st.lock().unwrap().scenario = true;
    }

    pub fn inject(&self, kind: RawKind, v: [f32; 3]) {
        let (sink, ts) = {
            let mut st = self.st.lock().unwrap();
            st.values.insert(kind, v);
            (st.sink.clone(), self.clock.now_ns())
        };
        if let Some(s) = sink {
            if self.st.lock().unwrap().periods.contains_key(&kind) {
                s.sample(kind, ts, v);
            }
        }
    }

    pub fn current(&self, kind: RawKind) -> [f32; 3] {
        self.st.lock().unwrap().values[&kind]
    }

    pub fn period_of(&self, kind: RawKind) -> Option<i64> {
        self.st.lock().unwrap().periods.get(&kind).copied()
    }

    fn info(kind: RawKind) -> RawInfo {
        let (name, max, res, power, min_delay) = match kind {
            RawKind::Accelerometer => ("Rubisco Fake Accelerometer", 78.4532, 0.0024, 0.2, 5000),
            RawKind::Gyroscope => ("Rubisco Fake Gyroscope", 34.906586, 0.0010, 0.5, 5000),
            RawKind::Magnetometer => ("Rubisco Fake Magnetometer", 4912.0, 0.15, 0.3, 10000),
            RawKind::Light => ("Rubisco Fake Light Sensor", 40000.0, 1.0, 0.01, 0),
            RawKind::Proximity => ("Rubisco Fake Proximity Sensor", 5.0, 5.0, 0.01, 0),
        };
        RawInfo { kind, name: name.into(), vendor: "Rubisco".into(), max_range: max, resolution: res, power_ma: power, min_delay_us: min_delay }
    }

    fn run(st: Arc<Mutex<State>>, clock: Arc<dyn Clock>, stop: Arc<AtomicBool>) {
        let t0 = clock.now_ns();
        let mut yaw = 0f32;
        let mut last = t0;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
            let now = clock.now_ns();
            let mut out: Vec<(RawKind, [f32; 3])> = vec![];
            let sink;
            {
                let mut s = st.lock().unwrap();
                sink = s.sink.clone();
                if let Some((path, seen)) = s.file.clone() {
                    if let Ok(md) = std::fs::metadata(&path) {
                        let m = md.modified().ok();
                        if m != seen {
                            if let Ok(text) = std::fs::read_to_string(&path) {
                                let mut changed = vec![];
                                for line in text.lines() {
                                    if let Some((k, v)) = parse_line(line) {
                                        s.values.insert(k, v);
                                        changed.push(k);
                                    }
                                }
                                for k in changed {
                                    if !k.continuous() && s.periods.contains_key(&k) {
                                        out.push((k, s.values[&k]));
                                    }
                                }
                            }
                            s.file = Some((path, m));
                        }
                    }
                }
                if s.scenario {
                    // turning about z at 0.5 rad/s: gyro z, constant gravity, the field rotates with the device
                    let dt = (now - last) as f32 / 1e9;
                    yaw += 0.5 * dt;
                    s.values.insert(RawKind::Gyroscope, [0.0, 0.0, 0.5]);
                    s.values.insert(RawKind::Magnetometer, [20.0 * yaw.sin(), 20.0 * yaw.cos(), -42.0]);
                }
                last = now;
                let kinds: Vec<RawKind> = s.periods.keys().copied().collect();
                for k in kinds {
                    if !k.continuous() {
                        continue;
                    }
                    let period = s.periods[&k];
                    let due = *s.next_due.get(&k).unwrap_or(&0);
                    if now >= due {
                        s.next_due.insert(k, now + period);
                        out.push((k, s.values[&k]));
                    }
                }
            }
            if let Some(sink) = sink {
                for (k, v) in out {
                    sink.sample(k, now, v);
                }
            }
        }
    }
}

fn parse_line(line: &str) -> Option<(RawKind, [f32; 3])> {
    let mut it = line.split_whitespace();
    let k = match it.next()? {
        "accel" => RawKind::Accelerometer,
        "gyro" => RawKind::Gyroscope,
        "mag" => RawKind::Magnetometer,
        "light" => RawKind::Light,
        "prox" => RawKind::Proximity,
        _ => return None,
    };
    let mut v = [0f32; 3];
    for (i, t) in it.take(3).enumerate() {
        v[i] = t.parse().ok()?;
    }
    Some((k, v))
}

impl SensorBackend for FakeBackend {
    fn name(&self) -> String {
        "fake".into()
    }

    fn available(&self) -> Vec<RawInfo> {
        self.kinds.iter().map(|k| FakeBackend::info(*k)).collect()
    }

    fn start(&self, sink: Arc<dyn SampleSink>) {
        self.st.lock().unwrap().sink = Some(sink);
        if !self.running.swap(true, Ordering::SeqCst) {
            let (st, clock, stop) = (self.st.clone(), self.clock.clone(), self.stop.clone());
            std::thread::Builder::new().name("rbsensor-fake".into()).spawn(move || FakeBackend::run(st, clock, stop)).expect("fake sensor thread");
        }
    }

    fn set_rate(&self, kind: RawKind, period_ns: Option<i64>) {
        let (sink, v, ts) = {
            let mut st = self.st.lock().unwrap();
            match period_ns {
                Some(p) => {
                    let fresh = !st.periods.contains_key(&kind);
                    st.periods.insert(kind, p.max(1_000_000));
                    if fresh {
                        st.next_due.insert(kind, 0);
                    }
                    (if fresh && !kind.continuous() { st.sink.clone() } else { None }, st.values[&kind], self.clock.now_ns())
                }
                None => {
                    st.periods.remove(&kind);
                    st.next_due.remove(&kind);
                    (None, [0.0; 3], 0)
                }
            }
        };
        // an on-change sensor reports its current value when it is switched on
        if let Some(s) = sink {
            s.sample(kind, ts, v);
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

    struct Count(AtomicUsize, Mutex<Vec<(RawKind, [f32; 3])>>);
    impl SampleSink for Count {
        fn sample(&self, kind: RawKind, _t: i64, v: [f32; 3]) {
            self.0.fetch_add(1, Ordering::SeqCst);
            self.1.lock().unwrap().push((kind, v));
        }
    }

    #[test]
    fn repeats_the_last_value_at_the_period_and_stops_when_released() {
        let b = FakeBackend::new();
        let c = Arc::new(Count(AtomicUsize::new(0), Mutex::new(vec![])));
        b.start(c.clone());
        b.set_rate(RawKind::Accelerometer, Some(5_000_000));
        std::thread::sleep(Duration::from_millis(120));
        b.set_rate(RawKind::Accelerometer, None);
        let n = c.0.load(Ordering::SeqCst);
        assert!((12..=30).contains(&n), "{n} samples in 120 ms at 200 Hz");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(c.0.load(Ordering::SeqCst), n, "nothing after the release");
        b.shutdown();
    }

    #[test]
    fn on_change_kinds_report_when_enabled_and_when_injected() {
        let b = FakeBackend::new();
        let c = Arc::new(Count(AtomicUsize::new(0), Mutex::new(vec![])));
        b.start(c.clone());
        b.set_rate(RawKind::Light, Some(200_000_000));
        assert_eq!(c.1.lock().unwrap().as_slice(), &[(RawKind::Light, [100.0, 0.0, 0.0])]);
        b.inject(RawKind::Light, [250.0, 0.0, 0.0]);
        assert_eq!(c.1.lock().unwrap().len(), 2);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(c.1.lock().unwrap().len(), 2, "no periodic repeat for on-change kinds");
        b.shutdown();
    }

    #[test]
    fn inject_file_sets_values() {
        let dir = std::env::temp_dir().join(format!("rbsensor-fake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("inject");
        std::fs::write(&f, "# comment\naccel 1 2 3\nlight 42\n").unwrap();
        let b = FakeBackend::new();
        b.inject_file(&f);
        let c = Arc::new(Count(AtomicUsize::new(0), Mutex::new(vec![])));
        b.start(c.clone());
        b.set_rate(RawKind::Light, Some(1_000_000));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(b.current(RawKind::Accelerometer), [1.0, 2.0, 3.0]);
        assert_eq!(b.current(RawKind::Light)[0], 42.0);
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_line_rejects_junk() {
        assert_eq!(parse_line("gyro 0.1 0.2 0.3"), Some((RawKind::Gyroscope, [0.1, 0.2, 0.3])));
        assert!(parse_line("gyro a b c").is_none());
        assert!(parse_line("nope 1 2 3").is_none());
    }
}
