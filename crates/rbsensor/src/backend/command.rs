//! A helper process that prints readings, one per line, for sensors that have no kernel driver in the usual place: libssc's `ssccli` on
//! the OnePlus 6T (accelerometer, gyroscope, magnetometer behind the Qualcomm sensor DSP; `rbimage/oneplus6t/SENSORS.md`).
//!
//! The command line is configuration (`RB_SENSOR_CMD_ACCEL="ssccli --sensor accelerometer"`, `..._GYRO`, `..._MAG`), the output format
//! is tolerant: the first three numbers found on a line are x y z (`x: 0.1 y: 9.8 z: 0.3`, `0.1 9.8 0.3`, `[0.1, 9.8, 0.3]` all work),
//! times a per-kind scale (`RB_SENSOR_SCALE_ACCEL`, default 1.0) and a mount matrix (`RB_SENSOR_MATRIX_ACCEL="0 1 0 -1 0 0 0 0 1"`).
//! The child is started when somebody listens and killed (SIGKILL on the process group leader, then reaped) when nobody does, so the DSP
//! sleeps. A child that exits is restarted after 2 s while a listener remains. UNVERIFIED against a real `ssccli`: the 6T was not
//! available while this was written; the parser is tested with the formats above.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{mount, BootClock, Clock, RawInfo, RawKind, SampleSink, SensorBackend, IDENTITY_MATRIX};

#[derive(Clone)]
pub struct CommandSpec {
    pub kind: RawKind,
    pub argv: Vec<String>,
    pub scale: f32,
    pub matrix: [f32; 9],
}

pub struct CommandBackend {
    specs: Vec<CommandSpec>,
    sink: Mutex<Option<Arc<dyn SampleSink>>>,
    wanted: Mutex<HashMap<RawKind, i64>>,
    children: Mutex<HashMap<RawKind, Child>>,
    generation: Mutex<HashMap<RawKind, u64>>,
    clock: Arc<dyn Clock>,
    stop: AtomicBool,
}

/// The first three finite numbers on a line.
pub fn parse_reading(line: &str) -> Option<[f32; 3]> {
    let mut out = [0f32; 3];
    let mut n = 0;
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && n < 3 {
        let c = b[i] as char;
        let starts = c.is_ascii_digit() || ((c == '-' || c == '+' || c == '.') && b.get(i + 1).map(|d| (*d as char).is_ascii_digit() || *d == b'.').unwrap_or(false));
        // do not take digits that are part of a word (`x1: `, `ch2`)
        let glued = i > 0 && ((b[i - 1] as char).is_ascii_alphabetic() || b[i - 1] == b'_');
        if starts && !glued {
            let mut j = i + 1;
            while j < b.len() && ((b[j] as char).is_ascii_digit() || matches!(b[j], b'.' | b'e' | b'E') || ((b[j] == b'-' || b[j] == b'+') && matches!(b[j - 1], b'e' | b'E'))) {
                j += 1;
            }
            if let Ok(v) = line[i..j].parse::<f32>() {
                if v.is_finite() {
                    out[n] = v;
                    n += 1;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    (n == 3).then_some(out)
}

impl CommandBackend {
    pub fn new(specs: Vec<CommandSpec>) -> Arc<CommandBackend> {
        Arc::new(CommandBackend {
            specs,
            sink: Mutex::new(None),
            wanted: Mutex::new(HashMap::new()),
            children: Mutex::new(HashMap::new()),
            generation: Mutex::new(HashMap::new()),
            clock: Arc::new(BootClock),
            stop: AtomicBool::new(false),
        })
    }

    /// `RB_SENSOR_CMD_ACCEL` / `_GYRO` / `_MAG` (+ `RB_SENSOR_SCALE_*`, `RB_SENSOR_MATRIX_*`); empty when none is set.
    pub fn from_env() -> Arc<CommandBackend> {
        let mut specs = vec![];
        for (kind, key) in [(RawKind::Accelerometer, "ACCEL"), (RawKind::Gyroscope, "GYRO"), (RawKind::Magnetometer, "MAG")] {
            if let Ok(cmd) = std::env::var(format!("RB_SENSOR_CMD_{key}")) {
                let argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
                if argv.is_empty() {
                    continue;
                }
                let scale = std::env::var(format!("RB_SENSOR_SCALE_{key}")).ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
                let matrix = std::env::var(format!("RB_SENSOR_MATRIX_{key}")).ok().and_then(|s| super::parse_mount_matrix(&s)).unwrap_or(IDENTITY_MATRIX);
                specs.push(CommandSpec { kind, argv, scale, matrix });
            }
        }
        CommandBackend::new(specs)
    }

    fn spawn(self: &Arc<Self>, spec: &CommandSpec) {
        let mut child = match Command::new(&spec.argv[0]).args(&spec.argv[1..]).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rbsensor: command backend: cannot start {:?}: {e}", spec.argv);
                return;
            }
        };
        let out = child.stdout.take().unwrap();
        let gen_id = {
            let mut g = self.generation.lock().unwrap();
            let e = g.entry(spec.kind).or_insert(0);
            *e += 1;
            *e
        };
        self.children.lock().unwrap().insert(spec.kind, child);
        let me = self.clone();
        let spec = spec.clone();
        let _ = std::thread::Builder::new().name("rbsensor-cmd".into()).spawn(move || {
            let mut last_ts = 0i64;
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if me.generation.lock().unwrap().get(&spec.kind) != Some(&gen_id) {
                    return;
                }
                let Some(v) = parse_reading(&line) else { continue };
                let v = mount(&spec.matrix, [v[0] * spec.scale, v[1] * spec.scale, v[2] * spec.scale]);
                let now = me.clock.now_ns();
                // honour the period as an upper bound on the rate
                let period = me.wanted.lock().unwrap().get(&spec.kind).copied().unwrap_or(0);
                if now - last_ts < period * 9 / 10 {
                    continue;
                }
                last_ts = now;
                if let Some(s) = me.sink.lock().unwrap().clone() {
                    s.sample(spec.kind, now, v);
                }
            }
            // the child ended: restart while somebody listens
            if !me.stop.load(Ordering::Relaxed) && me.generation.lock().unwrap().get(&spec.kind) == Some(&gen_id) && me.wanted.lock().unwrap().contains_key(&spec.kind) {
                std::thread::sleep(Duration::from_secs(2));
                if me.wanted.lock().unwrap().contains_key(&spec.kind) && me.generation.lock().unwrap().get(&spec.kind) == Some(&gen_id) {
                    me.children.lock().unwrap().remove(&spec.kind);
                    me.spawn(&spec);
                }
            }
        });
    }
}

/// `SensorBackend` needs `&self`; the command backend needs the `Arc` to hand to reader threads, so it is used through this wrapper.
pub struct Cmd(pub Arc<CommandBackend>);

impl SensorBackend for Cmd {
    fn name(&self) -> String {
        "command".into()
    }

    fn available(&self) -> Vec<RawInfo> {
        self.0
            .specs
            .iter()
            .map(|s| {
                let (name, max, res) = match s.kind {
                    RawKind::Accelerometer => ("DSP Accelerometer", 78.4532, 0.0024),
                    RawKind::Gyroscope => ("DSP Gyroscope", 34.9066, 0.001),
                    _ => ("DSP Magnetometer", 4912.0, 0.15),
                };
                RawInfo { kind: s.kind, name: name.into(), vendor: "Qualcomm SSC".into(), max_range: max, resolution: res, power_ma: 0.3, min_delay_us: 10_000 }
            })
            .collect()
    }

    fn start(&self, sink: Arc<dyn SampleSink>) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }

    fn set_rate(&self, kind: RawKind, period_ns: Option<i64>) {
        let Some(spec) = self.0.specs.iter().find(|s| s.kind == kind).cloned() else { return };
        match period_ns {
            Some(p) => {
                let fresh = self.0.wanted.lock().unwrap().insert(kind, p).is_none();
                if fresh {
                    self.0.spawn(&spec);
                }
            }
            None => {
                self.0.wanted.lock().unwrap().remove(&kind);
                *self.0.generation.lock().unwrap().entry(kind).or_insert(0) += 1;
                if let Some(mut c) = self.0.children.lock().unwrap().remove(&kind) {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
    }

    fn shutdown(&self) {
        self.0.stop.store(true, Ordering::SeqCst);
        for k in RawKind::ALL {
            self.set_rate(k, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_formats_helpers_print() {
        assert_eq!(parse_reading("0.1 9.8 0.3"), Some([0.1, 9.8, 0.3]));
        assert_eq!(parse_reading("x: 0.1 y: -9.8 z: 3e-1"), Some([0.1, -9.8, 0.3]));
        assert_eq!(parse_reading("[0.1, 9.8, 0.3]"), Some([0.1, 9.8, 0.3]));
        assert_eq!(parse_reading("accelerometer ch1: 1.5 2.5 -3.5 (m/s^2)"), Some([1.5, 2.5, -3.5]));
        assert_eq!(parse_reading("starting up..."), None);
        assert_eq!(parse_reading("1 2"), None);
    }

    #[test]
    fn a_child_that_prints_readings_feeds_the_sink_until_released() {
        use std::sync::atomic::AtomicUsize;
        struct C(AtomicUsize, Mutex<Vec<[f32; 3]>>);
        impl SampleSink for C {
            fn sample(&self, _k: RawKind, _t: i64, v: [f32; 3]) {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.lock().unwrap().push(v);
            }
        }
        let b = Cmd(CommandBackend::new(vec![CommandSpec {
            kind: RawKind::Accelerometer,
            argv: vec!["sh".into(), "-c".into(), "while :; do echo 'x: 1.0 y: 2.0 z: 3.0'; sleep 0.01; done".into()],
            scale: 2.0,
            matrix: [0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        }]));
        let c = Arc::new(C(AtomicUsize::new(0), Mutex::new(vec![])));
        b.start(c.clone());
        b.set_rate(RawKind::Accelerometer, Some(20_000_000));
        std::thread::sleep(Duration::from_millis(400));
        b.set_rate(RawKind::Accelerometer, None);
        let n = c.0.load(Ordering::SeqCst);
        assert!((5..=25).contains(&n), "rate-limited to ~50 Hz: {n}");
        assert_eq!(c.1.lock().unwrap()[0], [4.0, 2.0, 6.0], "scale then mount matrix (x and y swapped)");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(c.0.load(Ordering::SeqCst), n, "the child was killed");
        b.shutdown();
    }
}
