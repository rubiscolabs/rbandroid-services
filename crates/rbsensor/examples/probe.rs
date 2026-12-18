//! `cargo run -p rbsensor --example probe [-- SECONDS]`: lists the sensors of this machine as Android would see them, turns each
//! on for a while at 50 Hz and prints event counts and the last value. `RB_SENSORS=iio` (read only, no claims, nothing written) is the
//! safe choice on a laptop; `RB_SENSORS=fake` for the scenario.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbsensor::{BootClock, EventSink, SensorEvent, SensorHub};

struct Collect(Mutex<std::collections::BTreeMap<i32, (usize, SensorEvent)>>);
impl EventSink for Collect {
    fn send(&self, e: &[SensorEvent]) -> bool {
        let mut m = self.0.lock().unwrap();
        for ev in e {
            let n = m.get(&ev.sensor).map(|x| x.0).unwrap_or(0);
            m.insert(ev.sensor, (n + 1, *ev));
        }
        true
    }
}

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(2);
    let backends = rbsensor::backends_from_env();
    let hub = SensorHub::new(backends, Arc::new(BootClock));
    let list = hub.list();
    println!("RB_SENSORS={:?}: {} sensors, features {:?}", std::env::var("RB_SENSORS").unwrap_or_else(|_| "auto".into()), list.len(), hub.features());
    let sink = Arc::new(Collect(Mutex::new(Default::default())));
    let c = hub.create_connection(sink.clone(), "probe", 0, false);
    for s in &list {
        println!("  #{:<2} type {:<2} {:<34} {:<28} range {:>9.4} res {:<8} minDelay {} us", s.handle, s.ty, s.name, s.string_type, s.max_value, s.resolution, s.min_delay_us);
        let _ = hub.enable_disable(c, s.handle, true, 20_000_000, 0);
    }
    std::thread::sleep(Duration::from_secs(secs));
    let m = sink.0.lock().unwrap();
    for s in &list {
        match m.get(&s.handle) {
            Some((n, e)) => println!("  #{:<2} {:<34} {:>5} events ({:.0}/s)  last {:?}", s.handle, s.name, n, *n as f64 / secs as f64, &e.data[..3.min(e.data.len())]),
            None => println!("  #{:<2} {:<34} no events", s.handle, s.name),
        }
    }
    drop(m);
    hub.close_connection(c);
    hub.shutdown();
}
