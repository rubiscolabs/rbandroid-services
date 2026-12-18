//! `SensorProxyBackend` against a private `dbus-daemon` serving a fake `net.hadess.SensorProxy` (same object path, interface, claim
//! methods, properties and `PropertiesChanged` signals as iio-sensor-proxy 3.x). Never touches the user's buses.
#![cfg(feature = "dbus")]

#[path = "../../rbshell/tests/common/mod.rs"]
#[macro_use]
mod common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbsensor::backend::proxy::SensorProxyBackend;
use rbsensor::{ty, BootClock, EventSink, RawKind, SensorBackend, SensorEvent, SensorHub};
use rbshell::dbus::*;

struct Proxy {
    props: Mutex<Vec<(String, Value)>>,
    calls: Mutex<Vec<String>>,
    claims: AtomicU32,
}

impl ObjectHandler for Proxy {
    fn call(&self, c: &Message) -> MethodResult {
        let m = c.member.clone().unwrap_or_default();
        self.calls.lock().unwrap().push(m.clone());
        match (c.interface.as_deref(), m.as_str()) {
            (Some("org.freedesktop.DBus.Properties"), "Get") => {
                let name = c.body[1].as_str().unwrap_or_default().to_string();
                let p = self.props.lock().unwrap();
                match p.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => Ok(vec![Value::variant(v.clone())]),
                    None => Err(MethodError::failed("no such property")),
                }
            }
            (_, "ClaimAccelerometer" | "ClaimLight" | "ClaimProximity") => {
                self.claims.fetch_add(1, Ordering::SeqCst);
                Ok(vec![])
            }
            (_, "ReleaseAccelerometer" | "ReleaseLight" | "ReleaseProximity") => {
                self.claims.fetch_sub(1, Ordering::SeqCst);
                Ok(vec![])
            }
            _ => Err(MethodError::unknown_method(&m)),
        }
    }
}

#[derive(Default)]
struct Collect(Mutex<Vec<SensorEvent>>);
impl EventSink for Collect {
    fn send(&self, e: &[SensorEvent]) -> bool {
        self.0.lock().unwrap().extend_from_slice(e);
        true
    }
}

fn changed(bus: &Bus, k: &str, v: Value) {
    let dict = Value::Array(Type::DictEntry(Box::new(Type::Str), Box::new(Type::Variant)), vec![Value::DictEntry(Box::new(Value::s(k)), Box::new(Value::variant(v)))]);
    bus.emit("/net/hadess/SensorProxy", "org.freedesktop.DBus.Properties", "PropertiesChanged", vec![Value::s("net.hadess.SensorProxy"), dict, Value::Array(Type::Str, vec![])]).unwrap();
}

#[test]
fn light_proximity_and_orientation_become_android_sensors_and_claims_follow_listeners() {
    let p = private_bus!();
    let svc = Bus::connect(BusConfig { label: "fake-proxy".into(), ..BusConfig::with_address(&p.address) });
    assert!(svc.wait_connected(Duration::from_secs(5)));
    let obj = Arc::new(Proxy {
        props: Mutex::new(vec![
            ("HasAccelerometer".into(), Value::b(true)),
            ("HasAmbientLight".into(), Value::b(true)),
            ("HasProximity".into(), Value::b(true)),
            ("LightLevel".into(), Value::F64(120.0)),
            ("LightLevelUnit".into(), Value::s("lux")),
            ("ProximityNear".into(), Value::b(false)),
            ("AccelerometerOrientation".into(), Value::s("normal")),
        ]),
        calls: Mutex::new(vec![]),
        claims: AtomicU32::new(0),
    });
    svc.export("/net/hadess/SensorProxy", obj.clone());
    assert!(svc.request_name("net.hadess.SensorProxy", 0).is_some());

    let backend = SensorProxyBackend::new(Some(&p.address));
    let kinds: Vec<RawKind> = backend.available().iter().map(|i| i.kind).collect();
    assert_eq!(kinds, vec![RawKind::Accelerometer, RawKind::Light, RawKind::Proximity]);
    assert_eq!(obj.claims.load(Ordering::SeqCst), 0, "listing the sensors claims nothing");

    let hub = SensorHub::new(vec![backend.clone()], Arc::new(BootClock));
    let sink = Arc::new(Collect::default());
    let c = hub.create_connection(sink.clone(), "com.example.rot", 10010, true);
    let handle = |t: i32| hub.list().iter().find(|s| s.ty == t).unwrap().handle;
    let (acc, light, prox) = (handle(ty::ACCELEROMETER), handle(ty::LIGHT), handle(ty::PROXIMITY));
    hub.enable_disable(c, light, true, 200_000_000, 0).unwrap();
    hub.enable_disable(c, prox, true, 0, 0).unwrap();
    hub.enable_disable(c, acc, true, 50_000_000, 0).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(obj.claims.load(Ordering::SeqCst), 3, "ClaimLight, ClaimProximity, ClaimAccelerometer");
    {
        let ev = sink.0.lock().unwrap();
        let first = |t: i32| ev.iter().find(|e| e.ty == t).copied().unwrap_or_else(|| panic!("no event of type {t}: {ev:?}"));
        assert_eq!(first(ty::LIGHT).data[0], 120.0);
        assert_eq!(first(ty::PROXIMITY).data[0], 5.0, "far");
        assert_eq!(first(ty::ACCELEROMETER).data[..3], [0.0, 9.80665, 0.0], "portrait upright");
        let n = ev.iter().filter(|e| e.ty == ty::ACCELEROMETER).count();
        assert!(n >= 4, "the quantised gravity is repeated at the period: {n}");
    }
    // the phone is laid on its right side
    sink.0.lock().unwrap().clear();
    changed(&svc, "AccelerometerOrientation", Value::s("right-up"));
    changed(&svc, "LightLevel", Value::F64(30.0));
    changed(&svc, "ProximityNear", Value::b(true));
    std::thread::sleep(Duration::from_millis(250));
    {
        let ev = sink.0.lock().unwrap();
        assert_eq!(ev.iter().rev().find(|e| e.ty == ty::ACCELEROMETER).unwrap().data[..3], [9.80665, 0.0, 0.0]);
        assert_eq!(ev.iter().rev().find(|e| e.ty == ty::LIGHT).unwrap().data[0], 30.0);
        assert_eq!(ev.iter().rev().find(|e| e.ty == ty::PROXIMITY).unwrap().data[0], 0.0, "near");
    }
    hub.close_connection(c);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(obj.claims.load(Ordering::SeqCst), 0, "nobody listens: every claim released");
    hub.shutdown();
}

#[test]
fn no_system_bus_means_no_sensors_not_an_error() {
    let b = SensorProxyBackend::new(Some("unix:path=/nonexistent/rbsensor-test-bus"));
    assert!(b.available().is_empty());
    b.shutdown();
}
