//! The sensor service's core: which sensors exist, who listens to what at which rate, and turning raw samples into events.
//! No binder, no sockets (delivery is an [`EventSink`] per connection), no clock of its own beyond the injected [`Clock`].
//!
//! Semantics reproduced from `frameworks/native/services/sensorservice` (Android 16, behaviour only):
//! * a connection enables a sensor with a sampling period; events are delivered at roughly that period (decimated by timestamps:
//!   a sample is sent when it is at least 90% of a period after the last one), on-change sensors report the current value when
//!   they are enabled and then every change, one-shot sensors are not offered;
//! * apps without HIGH_SAMPLING_RATE_SENSORS are capped at 200 Hz (`SENSOR_SERVICE_RATE_CAP`, the period is raised, not refused);
//! * a period below the sensor's minimum is raised to it, above `maxDelay` lowered to it;
//! * `flush` makes the sensor deliver what it has batched (nothing here is batched) and then a META_DATA flush-complete event;
//! * closing a connection disables everything it enabled; the underlying hardware is released when nobody wants a kind.
//! Derived sensors (gravity, linear acceleration, game rotation vector, rotation vector, geomagnetic rotation vector, orientation,
//! the uncalibrated trio) are computed here from the raw kinds ([`crate::fusion`]), exactly when their inputs exist.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use crate::backend::{assign, Clock, RawInfo, RawKind, SampleSink, SensorBackend};
use crate::fusion::{self, GravityFilter, Mahony, Quat, V3};
use crate::types::{flag, ty, ReportingMode, SensorEvent, SensorInfo, OP_NONE};

/// `ENOENT`-style errors the connection calls return (negative errno, like the service's `status_t`).
pub const EINVAL: i32 = -22;
pub const EPERM: i32 = -1;
pub const ENOENT: i32 = -2;

pub const RATE_CAP_NS: i64 = 5_000_000;
/// the rate the fusion inputs are asked for while a derived sensor is on
pub const FUSION_PERIOD_NS: i64 = 10_000_000;
const STATUS_ACCURACY_HIGH: i32 = 3;

pub trait EventSink: Send + Sync {
    /// Delivers events to one connection; `false` when the connection is gone (the hub drops it).
    fn send(&self, events: &[SensorEvent]) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Derived {
    Gravity,
    LinearAcceleration,
    GameRotation,
    Rotation,
    GeomagneticRotation,
    Orientation,
    AccelUncal,
    GyroUncal,
    MagUncal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Src {
    Raw(RawKind),
    Derived(Derived),
}

struct Def {
    info: SensorInfo,
    src: Src,
}

struct Sub {
    period_ns: i64,
    last_ts: Option<i64>,
}

struct Conn {
    sink: Arc<dyn EventSink>,
    uid: u32,
    package: String,
    high_rate: bool,
    subs: HashMap<i32, Sub>,
}

#[derive(Default)]
struct Fusion {
    acc: Option<(i64, V3)>,
    gyr: Option<(i64, V3)>,
    mag: Option<(i64, V3)>,
    game: Option<Mahony>,
    abs: Option<Mahony>,
    geo: Option<Quat>,
    grav: Option<GravityFilter>,
    gravity: V3,
    linear: V3,
    last_game_ts: Option<i64>,
    last_abs_ts: Option<i64>,
}

struct Inner {
    sensors: Vec<Def>,
    owners: HashMap<RawKind, usize>,
    conns: HashMap<u64, Conn>,
    next_conn: u64,
    applied: HashMap<RawKind, Option<i64>>,
    f: Fusion,
    /// last raw values (for on-change kinds: delivered when a connection enables)
    last: HashMap<RawKind, (i64, [f32; 3])>,
    dropped_events: u64,
}

pub struct SensorHub {
    inner: Mutex<Inner>,
    backends: Vec<Arc<dyn SensorBackend>>,
    clock: Arc<dyn Clock>,
    me: Weak<SensorHub>,
}

fn string_type(t: i32) -> &'static str {
    match t {
        ty::ACCELEROMETER => "android.sensor.accelerometer",
        ty::MAGNETIC_FIELD => "android.sensor.magnetic_field",
        ty::ORIENTATION => "android.sensor.orientation",
        ty::GYROSCOPE => "android.sensor.gyroscope",
        ty::LIGHT => "android.sensor.light",
        ty::PROXIMITY => "android.sensor.proximity",
        ty::GRAVITY => "android.sensor.gravity",
        ty::LINEAR_ACCELERATION => "android.sensor.linear_acceleration",
        ty::ROTATION_VECTOR => "android.sensor.rotation_vector",
        ty::MAGNETIC_FIELD_UNCALIBRATED => "android.sensor.magnetic_field_uncalibrated",
        ty::GAME_ROTATION_VECTOR => "android.sensor.game_rotation_vector",
        ty::GYROSCOPE_UNCALIBRATED => "android.sensor.gyroscope_uncalibrated",
        ty::GEOMAGNETIC_ROTATION_VECTOR => "android.sensor.geomagnetic_rotation_vector",
        ty::ACCELEROMETER_UNCALIBRATED => "android.sensor.accelerometer_uncalibrated",
        _ => "",
    }
}

fn raw_type(k: RawKind) -> i32 {
    match k {
        RawKind::Accelerometer => ty::ACCELEROMETER,
        RawKind::Gyroscope => ty::GYROSCOPE,
        RawKind::Magnetometer => ty::MAGNETIC_FIELD,
        RawKind::Light => ty::LIGHT,
        RawKind::Proximity => ty::PROXIMITY,
    }
}

fn derived_type(d: Derived) -> i32 {
    match d {
        Derived::Gravity => ty::GRAVITY,
        Derived::LinearAcceleration => ty::LINEAR_ACCELERATION,
        Derived::GameRotation => ty::GAME_ROTATION_VECTOR,
        Derived::Rotation => ty::ROTATION_VECTOR,
        Derived::GeomagneticRotation => ty::GEOMAGNETIC_ROTATION_VECTOR,
        Derived::Orientation => ty::ORIENTATION,
        Derived::AccelUncal => ty::ACCELEROMETER_UNCALIBRATED,
        Derived::GyroUncal => ty::GYROSCOPE_UNCALIBRATED,
        Derived::MagUncal => ty::MAGNETIC_FIELD_UNCALIBRATED,
    }
}

/// The raw kinds a derived sensor needs (all of them: with fewer the sensor is not offered).
fn inputs(d: Derived, have_gyro: bool) -> Vec<RawKind> {
    use RawKind::*;
    match d {
        Derived::Gravity | Derived::LinearAcceleration | Derived::AccelUncal => vec![Accelerometer],
        Derived::GyroUncal => vec![Gyroscope],
        Derived::MagUncal => vec![Magnetometer],
        Derived::GameRotation => if have_gyro { vec![Accelerometer, Gyroscope] } else { vec![Accelerometer] },
        Derived::Rotation => if have_gyro { vec![Accelerometer, Gyroscope, Magnetometer] } else { vec![Accelerometer, Magnetometer] },
        Derived::GeomagneticRotation | Derived::Orientation => vec![Accelerometer, Magnetometer],
    }
}

/// Which raw kind's sample makes a derived sensor produce an event.
fn trigger(d: Derived, have_gyro: bool) -> RawKind {
    use RawKind::*;
    match d {
        Derived::Gravity | Derived::LinearAcceleration | Derived::AccelUncal => Accelerometer,
        Derived::GyroUncal => Gyroscope,
        Derived::MagUncal | Derived::GeomagneticRotation => Magnetometer,
        Derived::GameRotation | Derived::Rotation | Derived::Orientation => {
            if have_gyro { Gyroscope } else { Accelerometer }
        }
    }
}

impl SensorHub {
    pub fn new(backends: Vec<Arc<dyn SensorBackend>>, clock: Arc<dyn Clock>) -> Arc<SensorHub> {
        let assigned = assign(&backends);
        let have: Vec<RawKind> = assigned.iter().map(|(i, _)| i.kind).collect();
        let have_gyro = have.contains(&RawKind::Gyroscope);
        let mut sensors: Vec<Def> = vec![];
        let mut owners = HashMap::new();
        let mut handle = 0;
        let mut mk = |name: String, vendor: String, t: i32, max: f32, res: f32, power: f32, min_delay: i32, mode: ReportingMode| -> SensorInfo {
            handle += 1;
            SensorInfo {
                name,
                vendor,
                version: 1,
                handle,
                ty: t,
                min_value: -max,
                max_value: max,
                resolution: res,
                power,
                min_delay_us: min_delay,
                fifo_reserved: 0,
                fifo_max: 0,
                string_type: string_type(t).into(),
                required_permission: String::new(),
                requires_runtime_permission: false,
                required_app_op: OP_NONE,
                max_delay_us: if mode == ReportingMode::Continuous { 1_000_000 } else { 0 },
                flags: SensorInfo::flags_for(mode, false),
                uuid: [0; 16],
                id: -1,
            }
        };
        for (info, bi) in &assigned {
            let RawInfo { kind, name, vendor, max_range, resolution, power_ma, min_delay_us } = info.clone();
            let mode = if kind.continuous() { ReportingMode::Continuous } else { ReportingMode::OnChange };
            let mut si = mk(name, vendor, raw_type(kind), max_range, resolution, power_ma, min_delay_us, mode);
            if !kind.continuous() {
                si.min_value = 0.0; // light and proximity range from 0
            }
            // `SensorManager.getDefaultSensor(TYPE_PROXIMITY)` returns only the WAKE-UP proximity sensor (it is the screen-off sensor): flag it
            if kind == RawKind::Proximity {
                si.flags |= flag::WAKE_UP;
            }
            owners.insert(kind, *bi);
            sensors.push(Def { info: si, src: Src::Raw(kind) });
        }
        for d in [
            Derived::AccelUncal,
            Derived::GyroUncal,
            Derived::MagUncal,
            Derived::Gravity,
            Derived::LinearAcceleration,
            Derived::GameRotation,
            Derived::Rotation,
            Derived::GeomagneticRotation,
            Derived::Orientation,
        ] {
            let need = inputs(d, have_gyro);
            if !need.iter().all(|k| have.contains(k)) {
                continue;
            }
            // `GameRotation` is also offered for an accelerometer-only machine (tilt, yaw free) so tilt games still work
            let min_delay = need.iter().filter_map(|k| assigned.iter().find(|(i, _)| i.kind == *k)).map(|(i, _)| i.min_delay_us).max().unwrap_or(10_000).max(10_000);
            let (name, range, res) = match d {
                Derived::Gravity => ("Gravity", 19.6133, 0.0024),
                Derived::LinearAcceleration => ("Linear Acceleration", 19.6133, 0.0024),
                Derived::GameRotation => ("Game Rotation Vector", 1.0, 1e-5),
                Derived::Rotation => ("Rotation Vector", 1.0, 1e-5),
                Derived::GeomagneticRotation => ("Geomagnetic Rotation Vector", 1.0, 1e-5),
                Derived::Orientation => ("Orientation", 360.0, 0.00001),
                Derived::AccelUncal => ("Accelerometer Uncalibrated", 78.4532, 0.0024),
                Derived::GyroUncal => ("Gyroscope Uncalibrated", 34.9066, 0.001),
                Derived::MagUncal => ("Magnetometer Uncalibrated", 4912.0, 0.15),
            };
            let si = mk(name.into(), "Rubisco".into(), derived_type(d), range, res, 0.5, min_delay, ReportingMode::Continuous);
            sensors.push(Def { info: si, src: Src::Derived(d) });
        }
        let hub = Arc::new_cyclic(|me| SensorHub {
            inner: Mutex::new(Inner {
                sensors,
                owners,
                conns: HashMap::new(),
                next_conn: 1,
                applied: HashMap::new(),
                f: Fusion::default(),
                last: HashMap::new(),
                dropped_events: 0,
            }),
            backends,
            clock,
            me: me.clone(),
        });
        for b in &hub.backends {
            let sink: Arc<dyn SampleSink> = hub.clone();
            b.start(sink);
        }
        hub
    }

    pub fn list(&self) -> Vec<SensorInfo> {
        self.inner.lock().unwrap().sensors.iter().map(|d| d.info.clone()).collect()
    }

    pub fn sensor(&self, handle: i32) -> Option<SensorInfo> {
        self.inner.lock().unwrap().sensors.iter().find(|d| d.info.handle == handle).map(|d| d.info.clone())
    }

    /// The `android.hardware.sensor.*` system features this machine backs, for the package manager.
    pub fn features(&self) -> Vec<&'static str> {
        let g = self.inner.lock().unwrap();
        let has = |t: i32| g.sensors.iter().any(|d| d.info.ty == t);
        let mut v = vec![];
        if has(ty::ACCELEROMETER) {
            v.push("android.hardware.sensor.accelerometer");
        }
        if has(ty::GYROSCOPE) {
            v.push("android.hardware.sensor.gyroscope");
        }
        if has(ty::MAGNETIC_FIELD) {
            v.push("android.hardware.sensor.compass");
        }
        if has(ty::LIGHT) {
            v.push("android.hardware.sensor.light");
        }
        if has(ty::PROXIMITY) {
            v.push("android.hardware.sensor.proximity");
        }
        v
    }

    pub fn create_connection(&self, sink: Arc<dyn EventSink>, package: &str, uid: u32, high_rate: bool) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let id = g.next_conn;
        g.next_conn += 1;
        g.conns.insert(id, Conn { sink, uid, package: package.to_string(), high_rate, subs: HashMap::new() });
        id
    }

    pub fn close_connection(&self, id: u64) {
        let todo = {
            let mut g = self.inner.lock().unwrap();
            if g.conns.remove(&id).is_some() { self.apply_rates(&mut g) } else { vec![] }
        };
        self.push_rates(todo);
    }

    pub fn connections(&self) -> usize {
        self.inner.lock().unwrap().conns.len()
    }

    pub fn dropped_events(&self) -> u64 {
        self.inner.lock().unwrap().dropped_events
    }

    /// `ISensorEventConnection::enableDisable`. `Err` is the negative errno the service returns.
    pub fn enable_disable(&self, conn: u64, handle: i32, enabled: bool, period_ns: i64, _max_latency_ns: i64) -> Result<(), i32> {
        let todo = {
            let mut g = self.inner.lock().unwrap();
            let def_idx = g.sensors.iter().position(|d| d.info.handle == handle).ok_or(EINVAL)?;
            if !g.conns.contains_key(&conn) {
                return Err(EINVAL);
            }
            if !enabled {
                g.conns.get_mut(&conn).unwrap().subs.remove(&handle);
                self.apply_rates(&mut g)
            } else {
                let info = g.sensors[def_idx].info.clone();
                let period = Self::clamp_period(&info, period_ns, g.conns[&conn].high_rate);
                g.conns.get_mut(&conn).unwrap().subs.insert(handle, Sub { period_ns: period, last_ts: None });
                // an on-change sensor reports its current value now
                if let Src::Raw(k) = g.sensors[def_idx].src {
                    if !k.continuous() {
                        if let Some((ts, v)) = g.last.get(&k).copied() {
                            let ev = Self::raw_event(&info, k, ts, v);
                            let now = self.clock.now_ns();
                            let c = g.conns.get_mut(&conn).unwrap();
                            c.subs.get_mut(&handle).unwrap().last_ts = Some(now);
                            let _ = c.sink.send(&[ev]);
                        }
                    }
                }
                self.apply_rates(&mut g)
            }
        };
        self.push_rates(todo);
        Ok(())
    }

    pub fn set_event_rate(&self, conn: u64, handle: i32, period_ns: i64) -> Result<(), i32> {
        let todo = {
            let mut g = self.inner.lock().unwrap();
            let info = g.sensors.iter().find(|d| d.info.handle == handle).map(|d| d.info.clone()).ok_or(EINVAL)?;
            let hr = g.conns.get(&conn).ok_or(EINVAL)?.high_rate;
            let period = Self::clamp_period(&info, period_ns, hr);
            match g.conns.get_mut(&conn).unwrap().subs.get_mut(&handle) {
                Some(s) => s.period_ns = period,
                None => return Err(EINVAL), // setEventRate of a sensor that is not enabled
            }
            self.apply_rates(&mut g)
        };
        self.push_rates(todo);
        Ok(())
    }

    /// `flushSensor`: continuous and on-change sensors answer with a flush-complete event; one-shot ones are refused (`-EINVAL`).
    pub fn flush(&self, conn: u64) -> Result<usize, i32> {
        let mut g = self.inner.lock().unwrap();
        let now = self.clock.now_ns();
        let c = g.conns.get_mut(&conn).ok_or(EINVAL)?;
        let handles: Vec<i32> = c.subs.keys().copied().collect();
        if handles.is_empty() {
            return Err(EINVAL);
        }
        let evs: Vec<SensorEvent> = handles.iter().map(|h| SensorEvent::flush_complete(*h, now)).collect();
        let _ = c.sink.send(&evs);
        Ok(evs.len())
    }

    fn clamp_period(info: &SensorInfo, period_ns: i64, high_rate: bool) -> i64 {
        let mut p = period_ns.max(0);
        let min = info.min_delay_us as i64 * 1000;
        if info.reporting_mode() == ReportingMode::Continuous {
            p = p.max(min);
            if !high_rate {
                p = p.max(RATE_CAP_NS);
            }
            if info.max_delay_us > 0 {
                p = p.min(info.max_delay_us as i64 * 1000);
            }
        }
        p
    }

    fn have_gyro(g: &Inner) -> bool {
        g.owners.contains_key(&RawKind::Gyroscope)
    }

    /// The period each raw kind must run at now, from every connection's subscriptions; tells the backends what changed.
    fn apply_rates(&self, g: &mut Inner) -> Vec<(usize, RawKind, Option<i64>)> {
        let mut todo: Vec<(usize, RawKind, Option<i64>)> = vec![];
        let have_gyro = Self::have_gyro(g);
        let mut want: HashMap<RawKind, i64> = HashMap::new();
        for c in g.conns.values() {
            for (h, s) in &c.subs {
                let Some(d) = g.sensors.iter().find(|d| d.info.handle == *h) else { continue };
                match d.src {
                    Src::Raw(k) => {
                        let e = want.entry(k).or_insert(i64::MAX);
                        *e = (*e).min(s.period_ns.max(1));
                    }
                    Src::Derived(dv) => {
                        for k in inputs(dv, have_gyro) {
                            let e = want.entry(k).or_insert(i64::MAX);
                            // the filters want 100 Hz inputs whatever the app asks for
                            *e = (*e).min(s.period_ns.max(1).min(FUSION_PERIOD_NS));
                        }
                    }
                }
            }
        }
        // a fusion state that nobody uses restarts from the next sample
        let any_game = self.any_sub(g, |d| matches!(d, Derived::GameRotation));
        let any_abs = self.any_sub(g, |d| matches!(d, Derived::Rotation | Derived::Orientation));
        if !any_game {
            g.f.game = None;
            g.f.last_game_ts = None;
        }
        if !any_abs {
            g.f.abs = None;
            g.f.last_abs_ts = None;
            g.f.geo = None;
        }
        if !self.any_sub(g, |d| matches!(d, Derived::Gravity | Derived::LinearAcceleration)) {
            g.f.grav = None;
        }
        for k in RawKind::ALL {
            let Some(&owner) = g.owners.get(&k) else { continue };
            let w = want.get(&k).copied();
            if g.applied.get(&k).copied().unwrap_or(None) != w {
                g.applied.insert(k, w);
                if w.is_none() {
                    // the raw stream stops: forget the stale value so a restart does not mix epochs
                    match k {
                        RawKind::Accelerometer => g.f.acc = None,
                        RawKind::Gyroscope => g.f.gyr = None,
                        RawKind::Magnetometer => g.f.mag = None,
                        _ => {}
                    }
                }
                todo.push((owner, k, w.map(|p| if p == i64::MAX { 20_000_000 } else { p })));
            }
        }
        todo
    }

    /// The backend calls `apply_rates` decided on; made after the hub's lock is released (a backend may report a sample from inside).
    fn push_rates(&self, todo: Vec<(usize, RawKind, Option<i64>)>) {
        for (owner, k, p) in todo {
            self.backends[owner].set_rate(k, p);
        }
    }

    fn any_sub(&self, g: &Inner, f: impl Fn(Derived) -> bool) -> bool {
        g.conns.values().any(|c| c.subs.keys().any(|h| g.sensors.iter().any(|d| d.info.handle == *h && matches!(d.src, Src::Derived(dv) if f(dv)))))
    }

    /// The requested period of the fastest connection for a sensor handle (diagnostics and tests).
    pub fn effective_period_ns(&self, handle: i32) -> Option<i64> {
        let g = self.inner.lock().unwrap();
        g.conns.values().filter_map(|c| c.subs.get(&handle).map(|s| s.period_ns)).min()
    }

    /// The period the backend of `kind` is running at (tests).
    pub fn raw_period_ns(&self, kind: RawKind) -> Option<i64> {
        self.inner.lock().unwrap().applied.get(&kind).copied().flatten()
    }

    fn vec_event(info: &SensorInfo, ts: i64, v: V3) -> SensorEvent {
        let mut e = SensorEvent::new(info.handle, info.ty, ts, &v);
        e.data[3] = f32::from_bits(STATUS_ACCURACY_HIGH as u32);
        e
    }

    fn raw_event(info: &SensorInfo, k: RawKind, ts: i64, v: [f32; 3]) -> SensorEvent {
        match k {
            RawKind::Light | RawKind::Proximity => SensorEvent::new(info.handle, info.ty, ts, &[v[0]]),
            _ => SensorHub::vec_event(info, ts, v),
        }
    }

    fn quat_event(info: &SensorInfo, ts: i64, q: Quat) -> SensorEvent {
        // the rotation vector: x sin(a/2), y sin(a/2), z sin(a/2), cos(a/2) (>= 0), estimated heading accuracy (-1: none)
        let q = if q.w < 0.0 { Quat { w: -q.w, x: -q.x, y: -q.y, z: -q.z } } else { q };
        SensorEvent::new(info.handle, info.ty, ts, &[q.x, q.y, q.z, q.w, -1.0])
    }

    fn update_fusion(g: &mut Inner, kind: RawKind, ts: i64, v: V3, have_gyro: bool) {
        let f = &mut g.f;
        let dt_of = |prev: Option<i64>| -> Option<f32> {
            let d = (ts - prev?) as f32 / 1e9;
            (d > 0.0 && d < 0.2).then_some(d)
        };
        match kind {
            RawKind::Accelerometer => {
                let dt = f.acc.and_then(|(t, _)| dt_of(Some(t))).unwrap_or(0.01);
                f.acc = Some((ts, v));
                let gf = f.grav.get_or_insert_with(|| GravityFilter::new(0.5));
                let (gr, lin) = gf.update(v, dt);
                f.gravity = gr;
                f.linear = lin;
                if !have_gyro {
                    // accelerometer-only attitude (tilt, yaw 0), and the absolute one when a field is known
                    if let Some(gm) = f.game.as_mut() {
                        gm.update_imu([0.0; 3], v, dt);
                    }
                    if let (Some(a), Some((_, m))) = (f.abs.as_mut(), f.mag) {
                        a.update_marg([0.0; 3], v, m, dt);
                    }
                }
            }
            RawKind::Gyroscope => {
                let dt = f.gyr.and_then(|(t, _)| dt_of(Some(t))).unwrap_or(0.01);
                f.gyr = Some((ts, v));
                if let Some((_, a)) = f.acc {
                    if let Some(gm) = f.game.as_mut() {
                        gm.update_imu(v, a, dt);
                    }
                    if let (Some(ab), Some((_, m))) = (f.abs.as_mut(), f.mag) {
                        ab.update_marg(v, a, m, dt);
                    }
                }
            }
            RawKind::Magnetometer => {
                f.mag = Some((ts, v));
                if let Some((_, a)) = f.acc {
                    if let Some(q) = fusion::triad(a, v) {
                        // geomagnetic rotation vector: the absolute attitude of the last two samples, smoothed
                        f.geo = Some(match f.geo {
                            None => q,
                            Some(prev) => nlerp(prev, q, 0.2),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn ensure_filters(g: &mut Inner) {
        // created lazily from the first sample after a subscription (the filters seed themselves from it)
        let game = g.conns.values().any(|c| c.subs.keys().any(|h| g.sensors.iter().any(|d| d.info.handle == *h && matches!(d.src, Src::Derived(Derived::GameRotation)))));
        let abs = g.conns.values().any(|c| c.subs.keys().any(|h| g.sensors.iter().any(|d| d.info.handle == *h && matches!(d.src, Src::Derived(Derived::Rotation | Derived::Orientation)))));
        if game && g.f.game.is_none() {
            g.f.game = Some(Mahony::new(1.0));
        }
        if abs && g.f.abs.is_none() {
            g.f.abs = Some(Mahony::new(1.5));
        }
    }

    fn derived_event(g: &Inner, info: &SensorInfo, d: Derived, ts: i64, v: V3, have_gyro: bool) -> Option<SensorEvent> {
        let f = &g.f;
        Some(match d {
            Derived::Gravity => SensorHub::vec_event(info, ts, f.gravity),
            Derived::LinearAcceleration => SensorHub::vec_event(info, ts, f.linear),
            Derived::AccelUncal | Derived::GyroUncal | Derived::MagUncal => {
                let mut e = SensorEvent::new(info.handle, info.ty, ts, &[v[0], v[1], v[2], 0.0, 0.0, 0.0]);
                e.flags = 0;
                e
            }
            Derived::GameRotation => {
                let m = f.game.as_ref().filter(|m| m.is_seeded())?;
                SensorHub::quat_event(info, ts, m.q)
            }
            Derived::Rotation => {
                let m = f.abs.as_ref().filter(|m| m.is_seeded())?;
                SensorHub::quat_event(info, ts, m.q)
            }
            Derived::GeomagneticRotation => SensorHub::quat_event(info, ts, f.geo?),
            Derived::Orientation => {
                let m = f.abs.as_ref().filter(|m| m.is_seeded()).map(|m| m.q).or(f.geo)?;
                let o = fusion::orientation_degrees(m);
                let _ = have_gyro;
                SensorHub::vec_event(info, ts, o)
            }
        })
    }
}

fn nlerp(a: Quat, b: Quat, t: f32) -> Quat {
    let b = if a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z < 0.0 { Quat { w: -b.w, x: -b.x, y: -b.y, z: -b.z } } else { b };
    Quat { w: a.w + (b.w - a.w) * t, x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, z: a.z + (b.z - a.z) * t }.normalized()
}

impl SampleSink for SensorHub {
    fn sample(&self, kind: RawKind, ts: i64, v: [f32; 3]) {
        let mut g = self.inner.lock().unwrap();
        // a sample for a kind nobody wants any more (a backend still draining): ignore
        if g.applied.get(&kind).copied().flatten().is_none() {
            return;
        }
        let have_gyro = Self::have_gyro(&g);
        Self::ensure_filters(&mut g);
        if g.last.get(&kind).map(|(_, old)| *old == v).unwrap_or(false) && !kind.continuous() {
            g.last.insert(kind, (ts, v));
            return; // on-change sensors only report changes
        }
        g.last.insert(kind, (ts, v));
        Self::update_fusion(&mut g, kind, ts, v, have_gyro);
        // collect events per connection
        let mut dead: Vec<u64> = vec![];
        let mut dropped = 0u64;
        let handles: Vec<(i32, Src, SensorInfo)> = g.sensors.iter().map(|d| (d.info.handle, d.src, d.info.clone())).collect();
        let ids: Vec<u64> = g.conns.keys().copied().collect();
        for id in ids {
            let mut out: Vec<SensorEvent> = vec![];
            let sub_handles: Vec<i32> = g.conns[&id].subs.keys().copied().collect();
            for h in sub_handles {
                let Some((_, src, info)) = handles.iter().find(|(hh, _, _)| *hh == h) else { continue };
                let triggers = match src {
                    Src::Raw(k) => *k == kind,
                    Src::Derived(d) => trigger(*d, have_gyro) == kind,
                };
                if !triggers {
                    continue;
                }
                let sub = &g.conns[&id].subs[&h];
                let cont = !matches!(src, Src::Raw(k) if !k.continuous());
                if cont {
                    if let Some(last) = sub.last_ts {
                        if ts - last < sub.period_ns * 9 / 10 {
                            continue;
                        }
                    }
                }
                let ev = match src {
                    Src::Raw(k) => Some(Self::raw_event(info, *k, ts, v)),
                    Src::Derived(d) => {
                        // the uncalibrated trio mirror their raw kind; the rest need the whole fusion state
                        Self::derived_event(&g, info, *d, ts, v, have_gyro)
                    }
                };
                if let Some(ev) = ev {
                    g.conns.get_mut(&id).unwrap().subs.get_mut(&h).unwrap().last_ts = Some(ts);
                    out.push(ev);
                }
            }
            if !out.is_empty() {
                let c = &g.conns[&id];
                if !c.sink.send(&out) {
                    dead.push(id);
                    dropped += out.len() as u64;
                }
            }
        }
        g.dropped_events += dropped;
        if !dead.is_empty() {
            for id in dead {
                g.conns.remove(&id);
            }
            let todo = self.apply_rates(&mut g);
            drop(g);
            self.push_rates(todo);
        }
    }
}

impl SensorHub {
    /// Stops every backend (process exit, tests).
    pub fn shutdown(&self) {
        for b in &self.backends {
            b.shutdown();
        }
    }

    pub fn me(&self) -> Option<Arc<SensorHub>> {
        self.me.upgrade()
    }

    /// For diagnostics: who is connected.
    pub fn describe_connections(&self) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.conns.values().map(|c| format!("{}(uid {}) {} sensors", c.package, c.uid, c.subs.len())).collect()
    }

    /// Wake-up flag helper kept for callers that build their own descriptions.
    pub fn is_wake_up(info: &SensorInfo) -> bool {
        info.flags & flag::WAKE_UP != 0
    }
}
