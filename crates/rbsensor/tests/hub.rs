//! The hub against the fake backend with real time (short sleeps): rates, caps, on-change, derived sensors, flush, dead connections.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbsensor::backend::fake::{FakeBackend, G};
use rbsensor::fusion::{self, Quat};
use rbsensor::{ty, BootClock, EventSink, RawKind, SensorEvent, SensorHub};

#[derive(Default)]
struct Collect {
    events: Mutex<Vec<SensorEvent>>,
    dead: AtomicBool,
}

impl EventSink for Collect {
    fn send(&self, e: &[SensorEvent]) -> bool {
        if self.dead.load(Ordering::SeqCst) {
            return false;
        }
        self.events.lock().unwrap().extend_from_slice(e);
        true
    }
}

impl Collect {
    fn of(&self, t: i32) -> Vec<SensorEvent> {
        self.events.lock().unwrap().iter().filter(|e| e.ty == t).copied().collect()
    }
    fn clear(&self) {
        self.events.lock().unwrap().clear();
    }
}

fn hub_with(kinds: &[RawKind]) -> (Arc<SensorHub>, Arc<FakeBackend>) {
    let f = FakeBackend::with_kinds(kinds);
    let h = SensorHub::new(vec![f.clone()], Arc::new(BootClock));
    (h, f)
}

fn handle(h: &SensorHub, t: i32) -> i32 {
    h.list().iter().find(|s| s.ty == t).unwrap_or_else(|| panic!("no sensor of type {t}")).handle
}

fn ms(n: u64) {
    std::thread::sleep(Duration::from_millis(n));
}

#[test]
fn a_full_machine_lists_raw_and_derived_sensors_with_unique_handles() {
    let (h, _f) = hub_with(&RawKind::ALL);
    let l = h.list();
    let types: Vec<i32> = l.iter().map(|s| s.ty).collect();
    for t in [
        ty::ACCELEROMETER, ty::MAGNETIC_FIELD, ty::GYROSCOPE, ty::LIGHT, ty::PROXIMITY, ty::GRAVITY, ty::LINEAR_ACCELERATION, ty::GAME_ROTATION_VECTOR,
        ty::ROTATION_VECTOR, ty::GEOMAGNETIC_ROTATION_VECTOR, ty::ORIENTATION, ty::ACCELEROMETER_UNCALIBRATED, ty::GYROSCOPE_UNCALIBRATED, ty::MAGNETIC_FIELD_UNCALIBRATED,
    ] {
        assert!(types.contains(&t), "missing type {t}: {types:?}");
    }
    let mut hs: Vec<i32> = l.iter().map(|s| s.handle).collect();
    hs.sort();
    hs.dedup();
    assert_eq!(hs.len(), l.len());
    assert!(l.iter().all(|s| s.string_type.starts_with("android.sensor.")));
    assert_eq!(h.features(), vec!["android.hardware.sensor.accelerometer", "android.hardware.sensor.gyroscope", "android.hardware.sensor.compass", "android.hardware.sensor.light", "android.hardware.sensor.proximity"]);
    h.shutdown();
}

#[test]
fn sensors_follow_the_hardware_that_exists() {
    let (h, _) = hub_with(&[RawKind::Light]);
    assert_eq!(h.list().len(), 1);
    assert_eq!(h.features(), vec!["android.hardware.sensor.light"]);
    h.shutdown();
    // accelerometer only: gravity, linear acceleration, tilt-only game rotation vector; no absolute rotation, no orientation
    let (h, _) = hub_with(&[RawKind::Accelerometer]);
    let types: Vec<i32> = h.list().iter().map(|s| s.ty).collect();
    assert!(types.contains(&ty::GRAVITY) && types.contains(&ty::LINEAR_ACCELERATION) && types.contains(&ty::GAME_ROTATION_VECTOR));
    assert!(!types.contains(&ty::ROTATION_VECTOR) && !types.contains(&ty::ORIENTATION) && !types.contains(&ty::GYROSCOPE));
    h.shutdown();
    // accelerometer + magnetometer: the absolute ones appear without a gyro
    let (h, _) = hub_with(&[RawKind::Accelerometer, RawKind::Magnetometer]);
    let types: Vec<i32> = h.list().iter().map(|s| s.ty).collect();
    assert!(types.contains(&ty::ROTATION_VECTOR) && types.contains(&ty::ORIENTATION) && types.contains(&ty::GEOMAGNETIC_ROTATION_VECTOR));
    h.shutdown();
    let (h, _) = hub_with(&[]);
    assert!(h.list().is_empty() && h.features().is_empty());
    h.shutdown();
}

#[test]
fn accelerometer_events_arrive_at_the_requested_rate_and_stop_on_disable() {
    let (h, f) = hub_with(&RawKind::ALL);
    let sink = Arc::new(Collect::default());
    let c = h.create_connection(sink.clone(), "com.example.game", 10123, true);
    let a = handle(&h, ty::ACCELEROMETER);
    h.enable_disable(c, a, true, 10_000_000, 0).unwrap(); // 100 Hz
    ms(500);
    let ev = sink.of(ty::ACCELEROMETER);
    assert!((35..=60).contains(&ev.len()), "{} events in 0.5 s at 100 Hz (decimated by the 90% rule)", ev.len());
    assert_eq!(ev[0].sensor, a);
    assert_eq!(ev[0].data[..3], [0.0, 0.0, G]);
    assert_eq!(ev[0].data[3].to_bits(), 3, "accuracy status HIGH rides in the fourth slot");
    assert!(ev.windows(2).all(|w| w[1].timestamp_ns > w[0].timestamp_ns));
    assert_eq!(f.period_of(RawKind::Accelerometer), Some(10_000_000));
    h.enable_disable(c, a, false, 0, 0).unwrap();
    assert_eq!(f.period_of(RawKind::Accelerometer), None, "nobody listens: the backend is released");
    let n = sink.of(ty::ACCELEROMETER).len();
    ms(60);
    assert_eq!(sink.of(ty::ACCELEROMETER).len(), n);
    h.shutdown();
}

#[test]
fn apps_without_the_high_rate_permission_are_capped_at_200_hz_and_min_delay_applies() {
    let (h, _f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let slow = h.create_connection(s.clone(), "com.example.plain", 10200, false);
    let a = handle(&h, ty::ACCELEROMETER);
    h.enable_disable(slow, a, true, 1_000_000, 0).unwrap(); // asks for 1 kHz
    assert_eq!(h.effective_period_ns(a), Some(5_000_000));
    let fast = h.create_connection(s.clone(), "com.example.pro", 10201, true);
    h.enable_disable(fast, a, true, 1_000_000, 0).unwrap();
    // the sensor's own minimum delay (5 ms in the fake) still floors it
    assert_eq!(h.effective_period_ns(a), Some(5_000_000));
    // lower bound of max delay: 10 s is brought down to the sensor's maxDelay (1 s)
    h.enable_disable(slow, a, true, 10_000_000_000, 0).unwrap();
    assert!(h.effective_period_ns(a).unwrap() <= 5_000_000, "the fastest listener wins");
    h.close_connection(fast);
    assert_eq!(h.effective_period_ns(a), Some(1_000_000_000));
    h.shutdown();
}

#[test]
fn two_listeners_share_the_backend_at_the_fastest_period_and_each_gets_its_own_rate() {
    let (h, f) = hub_with(&RawKind::ALL);
    let (s1, s2) = (Arc::new(Collect::default()), Arc::new(Collect::default()));
    let c1 = h.create_connection(s1.clone(), "a", 10001, true);
    let c2 = h.create_connection(s2.clone(), "b", 10002, true);
    let a = handle(&h, ty::ACCELEROMETER);
    h.enable_disable(c1, a, true, 100_000_000, 0).unwrap(); // 10 Hz
    h.enable_disable(c2, a, true, 10_000_000, 0).unwrap(); // 100 Hz
    assert_eq!(f.period_of(RawKind::Accelerometer), Some(10_000_000));
    ms(600);
    let (n1, n2) = (s1.of(ty::ACCELEROMETER).len(), s2.of(ty::ACCELEROMETER).len());
    assert!((4..=8).contains(&n1), "10 Hz listener got {n1}");
    assert!(n2 > 3 * n1, "100 Hz listener got {n2}");
    h.close_connection(c2);
    assert_eq!(f.period_of(RawKind::Accelerometer), Some(100_000_000), "the backend slows down when the fast listener leaves");
    h.close_connection(c1);
    assert_eq!(f.period_of(RawKind::Accelerometer), None);
    assert_eq!(h.connections(), 0);
    h.shutdown();
}

#[test]
fn on_change_sensors_report_current_value_on_enable_and_changes_after() {
    let (h, f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.lux", 10003, false);
    let l = handle(&h, ty::LIGHT);
    // the hardware has to run once to know a value: enabling starts it and the initial report follows
    h.enable_disable(c, l, true, 200_000_000, 0).unwrap();
    ms(60);
    let ev = s.of(ty::LIGHT);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0].data[0], 100.0);
    f.inject(RawKind::Light, [250.0, 0.0, 0.0]);
    f.inject(RawKind::Light, [250.0, 0.0, 0.0]); // the same value again: no event
    ms(40);
    let ev = s.of(ty::LIGHT);
    assert_eq!(ev.len(), 2);
    assert_eq!(ev[1].data[0], 250.0);
    // a second app enabling later gets the current value at once
    let s2 = Arc::new(Collect::default());
    let c2 = h.create_connection(s2.clone(), "com.example.lux2", 10004, false);
    h.enable_disable(c2, l, true, 200_000_000, 0).unwrap();
    assert_eq!(s2.of(ty::LIGHT).len(), 1);
    assert_eq!(s2.of(ty::LIGHT)[0].data[0], 250.0);
    // proximity: near = 0
    let p = handle(&h, ty::PROXIMITY);
    h.enable_disable(c, p, true, 0, 0).unwrap();
    f.inject(RawKind::Proximity, [0.0, 0.0, 0.0]);
    ms(30);
    assert_eq!(s.of(ty::PROXIMITY).last().unwrap().data[0], 0.0);
    h.shutdown();
}

#[test]
fn gravity_and_linear_acceleration_split_a_shake() {
    let (h, f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.shake", 10005, true);
    let (g, l) = (handle(&h, ty::GRAVITY), handle(&h, ty::LINEAR_ACCELERATION));
    h.enable_disable(c, g, true, 10_000_000, 0).unwrap();
    h.enable_disable(c, l, true, 10_000_000, 0).unwrap();
    ms(300);
    let last_g = s.of(ty::GRAVITY).last().copied().unwrap();
    let last_l = s.of(ty::LINEAR_ACCELERATION).last().copied().unwrap();
    assert!((last_g.data[2] - G).abs() < 0.05, "{:?}", &last_g.data[..3]);
    assert!(fusion::norm([last_l.data[0], last_l.data[1], last_l.data[2]]) < 0.05);
    f.inject(RawKind::Accelerometer, [4.0, 0.0, G]);
    ms(60);
    let l2 = s.of(ty::LINEAR_ACCELERATION).last().copied().unwrap();
    assert!(l2.data[0] > 2.5, "an impulse on x is linear acceleration: {:?}", &l2.data[..3]);
    h.shutdown();
}

fn quat_of(e: &SensorEvent) -> Quat {
    Quat { x: e.data[0], y: e.data[1], z: e.data[2], w: e.data[3] }
}

#[test]
fn rotation_vector_follows_the_attitude_the_hardware_reports() {
    let (h, f) = hub_with(&RawKind::ALL);
    // a phone held at 40 degrees roll, turned 70 degrees from north, at rest
    let truth = Quat::from_axis_angle([0.0, 0.0, 1.0], -1.2).mul(Quat::from_axis_angle([1.0, 0.0, 0.0], 0.7));
    f.inject(RawKind::Accelerometer, truth.rotate_inv([0.0, 0.0, G]));
    f.inject(RawKind::Magnetometer, truth.rotate_inv([0.0, 20.0, -42.0]));
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.ar", 10006, true);
    let (rv, game, geo, ori) = (handle(&h, ty::ROTATION_VECTOR), handle(&h, ty::GAME_ROTATION_VECTOR), handle(&h, ty::GEOMAGNETIC_ROTATION_VECTOR), handle(&h, ty::ORIENTATION));
    for x in [rv, game, geo, ori] {
        h.enable_disable(c, x, true, 20_000_000, 0).unwrap();
    }
    ms(1500);
    let r = s.of(ty::ROTATION_VECTOR).last().copied().expect("rotation vector events");
    assert!(quat_of(&r).angle_to(truth) < 0.05, "rotation vector off by {} rad", quat_of(&r).angle_to(truth));
    assert!(r.data[3] >= 0.0 && r.data[4] == -1.0, "w is non-negative, heading accuracy -1 = unknown");
    let ge = s.of(ty::GEOMAGNETIC_ROTATION_VECTOR).last().copied().expect("geomagnetic events");
    assert!(quat_of(&ge).angle_to(truth) < 0.05);
    // the game rotation vector knows gravity (tilt) but not north: its "up" agrees with the truth
    let gm = s.of(ty::GAME_ROTATION_VECTOR).last().copied().expect("game rotation events");
    let up_est = quat_of(&gm).rotate_inv([0.0, 0.0, 1.0]);
    let up_true = truth.rotate_inv([0.0, 0.0, 1.0]);
    assert!(fusion::norm([up_est[0] - up_true[0], up_est[1] - up_true[1], up_est[2] - up_true[2]]) < 0.05);
    // orientation: azimuth of a phone turned 1.2 rad clockwise from north is 68.75 degrees
    let o = s.of(ty::ORIENTATION).last().copied().expect("orientation events");
    assert!((o.data[0] - 68.75).abs() < 3.0, "azimuth {}", o.data[0]);
    h.shutdown();
}

#[test]
fn gyro_driven_game_rotation_vector_tracks_a_turn() {
    let (h, f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.game", 10007, true);
    let game = handle(&h, ty::GAME_ROTATION_VECTOR);
    h.enable_disable(c, game, true, 10_000_000, 0).unwrap();
    ms(200);
    f.inject(RawKind::Gyroscope, [0.0, 0.0, 1.0]); // 1 rad/s about z
    ms(1000);
    f.inject(RawKind::Gyroscope, [0.0; 3]);
    ms(100);
    let q = quat_of(&s.of(ty::GAME_ROTATION_VECTOR).last().copied().unwrap());
    let first = quat_of(&s.of(ty::GAME_ROTATION_VECTOR)[0]);
    let turned = first.angle_to(q);
    assert!((turned - 1.0).abs() < 0.25, "turned {turned} rad in ~1 s at 1 rad/s");
    h.shutdown();
}

#[test]
fn flush_sends_a_flush_complete_per_enabled_sensor() {
    let (h, _f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.flush", 10008, true);
    assert_eq!(h.flush(c), Err(-22), "flush with nothing enabled is refused");
    let a = handle(&h, ty::ACCELEROMETER);
    h.enable_disable(c, a, true, 50_000_000, 0).unwrap();
    s.clear();
    assert_eq!(h.flush(c), Ok(1));
    let e = s.events.lock().unwrap()[0];
    assert_eq!(e.is_flush_complete(), Some(a));
    assert_eq!(h.enable_disable(c, 9999, true, 0, 0), Err(-22), "unknown handle");
    assert_eq!(h.set_event_rate(c, a, 20_000_000), Ok(()));
    assert_eq!(h.effective_period_ns(a), Some(20_000_000));
    assert_eq!(h.set_event_rate(c, handle(&h, ty::GYROSCOPE), 20_000_000), Err(-22), "rate of a sensor that is not enabled");
    h.shutdown();
}

#[test]
fn a_dead_connection_is_dropped_and_the_hardware_released() {
    let (h, f) = hub_with(&RawKind::ALL);
    let s = Arc::new(Collect::default());
    let c = h.create_connection(s.clone(), "com.example.crash", 10009, true);
    let a = handle(&h, ty::ACCELEROMETER);
    h.enable_disable(c, a, true, 10_000_000, 0).unwrap();
    ms(50);
    s.dead.store(true, Ordering::SeqCst);
    ms(80);
    assert_eq!(h.connections(), 0, "the first failed send removes the connection");
    assert_eq!(f.period_of(RawKind::Accelerometer), None);
    assert!(h.dropped_events() > 0);
    h.shutdown();
}
