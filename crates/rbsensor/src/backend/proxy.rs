//! `net.hadess.SensorProxy` (iio-sensor-proxy) on the system bus: what the Rubisco phone image has (`rbimage/oneplus6t/SENSORS.md`: the
//! 6T's accelerometer, light, proximity and compass sit behind the sensor DSP, `iio-sensor-proxy` + libssc turn them into this service,
//! and the shell reads it for auto-rotate).
//!
//! What the service gives, and how it becomes Android sensors:
//! * `HasAmbientLight` / `LightLevel` (lux when `LightLevelUnit` is `lux`; the vendor unit 0..255 is scaled to 0..~4000 lux): LIGHT.
//! * `HasProximity` / `ProximityNear`: PROXIMITY, near = 0 cm, far = 5 cm (the sensor's max range).
//! * `HasAccelerometer` / `AccelerometerOrientation` (`normal`, `bottom-up`, `left-up`, `right-up`, `face-up`, `face-down`,
//!   `undefined`): the accelerometer as a QUANTISED GRAVITY VECTOR (|g| = 9.80665 along the axis the orientation names), repeated
//!   at the requested period. iio-sensor-proxy has no raw values: this is enough for apps that only need a rotation hint or a shake
//!   gate, NOT for tilt controls; the raw path is [`super::command`] (libssc) or kernel IIO.
//! A sensor is `Claim*`ed only while somebody listens and `Release*`d after (the daemon powers the hardware by claims); claims
//! belong to our connection, so they vanish if we do.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbshell::dbus::{Bus, BusConfig, MatchRule, Message, Value};

use super::{BootClock, Clock, RawInfo, RawKind, SampleSink, SensorBackend};

pub const NAME: &str = "net.hadess.SensorProxy";
pub const PATH: &str = "/net/hadess/SensorProxy";
pub const IFACE: &str = "net.hadess.SensorProxy";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const G: f32 = 9.80665;

/// The reaction force the accelerometer feels, device frame, for an iio-sensor-proxy orientation (x right, y up the screen, z out of it).
pub fn gravity_for_orientation(o: &str) -> [f32; 3] {
    match o {
        "normal" => [0.0, G, 0.0],
        "bottom-up" => [0.0, -G, 0.0],
        // the left edge of the screen is up: the device's -x axis points up
        "left-up" => [-G, 0.0, 0.0],
        "right-up" => [G, 0.0, 0.0],
        "face-down" => [0.0, 0.0, -G],
        // face-up and undefined (flat is the neutral guess: no axis is favoured)
        _ => [0.0, 0.0, G],
    }
}

/// `LightLevel` in lux: the `vendor` unit is a 0..255 scale (iio-sensor-proxy docs); map it onto lux roughly like the daemon's own
/// brightness table does (value^2 / 16, 255 -> ~4000 lux) so auto-brightness style apps see a believable range.
pub fn lux_of(level: f64, unit: &str) -> f32 {
    if unit == "lux" {
        level as f32
    } else {
        ((level * level) / 16.0) as f32
    }
}

struct Shared {
    sink: Option<Arc<dyn SampleSink>>,
    periods: std::collections::HashMap<RawKind, i64>,
    claimed: std::collections::HashSet<RawKind>,
    gravity: [f32; 3],
    unit: String,
}

pub struct SensorProxyBackend {
    address: String,
    bus: Mutex<Option<Bus>>,
    shared: Arc<Mutex<Shared>>,
    clock: Arc<dyn Clock>,
    stop: Arc<AtomicBool>,
    have: Mutex<Option<Vec<RawKind>>>,
}

impl SensorProxyBackend {
    pub fn new(address: Option<&str>) -> Arc<SensorProxyBackend> {
        let address = address
            .map(str::to_string)
            .or_else(|| std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "unix:path=/run/dbus/system_bus_socket".into());
        Arc::new(SensorProxyBackend {
            address,
            bus: Mutex::new(None),
            shared: Arc::new(Mutex::new(Shared { sink: None, periods: Default::default(), claimed: Default::default(), gravity: [0.0, 0.0, G], unit: "lux".into() })),
            clock: Arc::new(BootClock),
            stop: Arc::new(AtomicBool::new(false)),
            have: Mutex::new(None),
        })
    }

    fn bus(&self) -> Option<Bus> {
        let mut g = self.bus.lock().unwrap();
        if g.is_none() {
            let b = Bus::connect(BusConfig { call_timeout: Duration::from_secs(3), label: "rbsensor-proxy".into(), ..BusConfig::with_address(&self.address) });
            if !b.wait_connected(Duration::from_millis(1500)) {
                b.close();
                return None;
            }
            *g = Some(b);
        }
        g.clone()
    }

    fn get(bus: &Bus, prop: &str) -> Option<Value> {
        let r = bus.call(Message::method_call(NAME, PATH, PROPS, "Get").with_body(vec![Value::s(IFACE), Value::s(prop)]), Some(Duration::from_secs(2))).ok()?;
        match r.body.into_iter().next()? {
            Value::Variant(v) => Some(*v),
            other => Some(other),
        }
    }

    fn claim_method(kind: RawKind) -> Option<(&'static str, &'static str)> {
        match kind {
            RawKind::Accelerometer => Some(("ClaimAccelerometer", "ReleaseAccelerometer")),
            RawKind::Light => Some(("ClaimLight", "ReleaseLight")),
            RawKind::Proximity => Some(("ClaimProximity", "ReleaseProximity")),
            _ => None,
        }
    }

    fn handle_props(shared: &Arc<Mutex<Shared>>, clock: &Arc<dyn Clock>, changed: &[(String, Value)]) {
        let mut out: Vec<(RawKind, [f32; 3])> = vec![];
        let sink;
        {
            let mut s = shared.lock().unwrap();
            sink = s.sink.clone();
            for (k, v) in changed {
                let v = match v {
                    Value::Variant(b) => &**b,
                    o => o,
                };
                match k.as_str() {
                    "LightLevelUnit" => {
                        if let Some(u) = v.as_str() {
                            s.unit = u.to_string();
                        }
                    }
                    "LightLevel" => {
                        if let Some(l) = v.as_f64() {
                            if s.claimed.contains(&RawKind::Light) {
                                out.push((RawKind::Light, [lux_of(l, &s.unit), 0.0, 0.0]));
                            }
                        }
                    }
                    "ProximityNear" => {
                        if let Some(n) = v.as_bool() {
                            if s.claimed.contains(&RawKind::Proximity) {
                                out.push((RawKind::Proximity, [if n { 0.0 } else { 5.0 }, 0.0, 0.0]));
                            }
                        }
                    }
                    "AccelerometerOrientation" => {
                        if let Some(o) = v.as_str() {
                            s.gravity = gravity_for_orientation(o);
                            // the repeat thread delivers it at the next period; a change is also pushed at once
                            if s.claimed.contains(&RawKind::Accelerometer) {
                                out.push((RawKind::Accelerometer, s.gravity));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(sink) = sink {
            let now = clock.now_ns();
            for (k, v) in out {
                sink.sample(k, now, v);
            }
        }
    }
}

impl SensorBackend for SensorProxyBackend {
    fn name(&self) -> String {
        "sensorproxy".into()
    }

    fn available(&self) -> Vec<RawInfo> {
        let mut have = self.have.lock().unwrap();
        if have.is_none() {
            let mut v = vec![];
            if let Some(bus) = self.bus() {
                if SensorProxyBackend::get(&bus, "HasAccelerometer").and_then(|x| x.as_bool()) == Some(true) {
                    v.push(RawKind::Accelerometer);
                }
                if SensorProxyBackend::get(&bus, "HasAmbientLight").and_then(|x| x.as_bool()) == Some(true) {
                    v.push(RawKind::Light);
                }
                if SensorProxyBackend::get(&bus, "HasProximity").and_then(|x| x.as_bool()) == Some(true) {
                    v.push(RawKind::Proximity);
                }
            }
            *have = Some(v);
        }
        have.clone().unwrap().into_iter().map(|k| {
            let (name, max, res, power, delay) = match k {
                RawKind::Accelerometer => ("Orientation Accelerometer (iio-sensor-proxy)", 78.4532, 9.80665, 0.2, 100_000),
                RawKind::Light => ("Ambient Light Sensor (iio-sensor-proxy)", 40000.0, 1.0, 0.01, 0),
                _ => ("Proximity Sensor (iio-sensor-proxy)", 5.0, 5.0, 0.01, 0),
            };
            RawInfo { kind: k, name: name.into(), vendor: "iio-sensor-proxy".into(), max_range: max, resolution: res, power_ma: power, min_delay_us: delay }
        }).collect()
    }

    fn start(&self, sink: Arc<dyn SampleSink>) {
        self.shared.lock().unwrap().sink = Some(sink);
        let Some(bus) = self.bus() else { return };
        let (shared, clock) = (self.shared.clone(), self.clock.clone());
        bus.subscribe(MatchRule::signal(PROPS, "PropertiesChanged").path(PATH), move |m| {
            // (s interface, a{sv} changed, as invalidated)
            if let Some(changed) = m.body.get(1).and_then(|d| d.as_dict()) {
                let v: Vec<(String, Value)> = changed.into_iter().map(|(k, v)| (k, v.clone())).collect();
                SensorProxyBackend::handle_props(&shared, &clock, &v);
            }
        });
        // the accelerometer's repeat thread (orientation only changes now and then; a continuous sensor reports on its period)
        let (shared, clock, stop) = (self.shared.clone(), self.clock.clone(), self.stop.clone());
        let _ = std::thread::Builder::new().name("rbsensor-proxy-rep".into()).spawn(move || {
            let mut next = 0i64;
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
                let now = clock.now_ns();
                let (sink, p, g) = {
                    let s = shared.lock().unwrap();
                    (s.sink.clone(), s.periods.get(&RawKind::Accelerometer).copied(), s.gravity)
                };
                if let (Some(sink), Some(p)) = (sink, p) {
                    if now >= next {
                        next = now + p.max(20_000_000);
                        sink.sample(RawKind::Accelerometer, now, g);
                    }
                }
            }
        });
    }

    fn set_rate(&self, kind: RawKind, period_ns: Option<i64>) {
        let Some((claim, release)) = SensorProxyBackend::claim_method(kind) else { return };
        let Some(bus) = self.bus() else { return };
        let (do_claim, do_release);
        {
            let mut s = self.shared.lock().unwrap();
            match period_ns {
                Some(p) => {
                    s.periods.insert(kind, p);
                    do_claim = s.claimed.insert(kind);
                    do_release = false;
                }
                None => {
                    s.periods.remove(&kind);
                    do_release = s.claimed.remove(&kind);
                    do_claim = false;
                }
            }
        }
        let call = |m: &str| {
            let _ = bus.call(Message::method_call(NAME, PATH, IFACE, m), Some(Duration::from_secs(3)));
        };
        if do_claim {
            call(claim);
            // on-change sensors report their current value when switched on
            let mut cur: Vec<(String, Value)> = vec![];
            for p in ["LightLevelUnit", "LightLevel", "ProximityNear", "AccelerometerOrientation"] {
                let wanted = match (kind, p) {
                    (RawKind::Light, "LightLevelUnit" | "LightLevel") => true,
                    (RawKind::Proximity, "ProximityNear") => true,
                    (RawKind::Accelerometer, "AccelerometerOrientation") => true,
                    _ => false,
                };
                if wanted {
                    if let Some(v) = SensorProxyBackend::get(&bus, p) {
                        cur.push((p.to_string(), v));
                    }
                }
            }
            SensorProxyBackend::handle_props(&self.shared, &self.clock, &cur);
        }
        if do_release {
            call(release);
        }
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let kinds: Vec<RawKind> = self.shared.lock().unwrap().claimed.iter().copied().collect();
        for k in kinds {
            self.set_rate(k, None);
        }
        if let Some(b) = self.bus.lock().unwrap().take() {
            b.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientations_map_to_the_axis_that_points_up() {
        assert_eq!(gravity_for_orientation("normal"), [0.0, G, 0.0]);
        assert_eq!(gravity_for_orientation("bottom-up")[1], -G);
        assert_eq!(gravity_for_orientation("left-up")[0], -G);
        assert_eq!(gravity_for_orientation("right-up")[0], G);
        assert_eq!(gravity_for_orientation("face-down")[2], -G);
        assert_eq!(gravity_for_orientation("undefined")[2], G);
        for o in ["normal", "bottom-up", "left-up", "right-up", "face-up", "face-down", "undefined"] {
            let g = gravity_for_orientation(o);
            assert!(((g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt() - G).abs() < 1e-4);
        }
    }

    #[test]
    fn vendor_light_units_scale_and_lux_pass_through() {
        assert_eq!(lux_of(120.0, "lux"), 120.0);
        assert!((lux_of(255.0, "vendor") - 4064.0).abs() < 1.0);
    }
}
