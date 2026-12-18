//! `rbsensor`: the core of Android's `sensorservice` for Rubisco, and the Linux backends under it.
//!
//! * [`types`]: `Sensor` flattening and the 104-byte `ASensorEvent`, byte-exact to the image's libsensor.
//! * [`fusion`]: Mahony attitude filter, TRIAD, gravity filter, orientation: derived sensors from raw ones, tested with synthetic data.
//! * [`backend`]: raw sample sources (fake, IIO sysfs, iio-sensor-proxy, a helper command) behind one trait.
//! * [`hub`]: connections, enable / disable / flush, rate policy, derived sensors; delivery through an `EventSink` per connection.
//!
//! The binder adapter (`ISensorServer`, `ISensorEventConnection`, the BitTube socket) lives in `rbserver::sensorface`.
//! See `docs/core/sensors.md`.

pub mod backend;
pub mod fusion;
pub mod hub;
pub mod types;

pub use backend::{BootClock, Clock, RawInfo, RawKind, SampleSink, SensorBackend};
pub use hub::{EventSink, SensorHub};
pub use types::{ty, SensorEvent, SensorInfo};

use std::sync::Arc;

/// Which backends to build, from `RB_SENSORS` (`auto` (default), `fake`, `none`, or a comma list of `iio`, `proxy`, `cmd`, `fake`) and the
/// environment of each (`RB_SENSOR_IIO_ROOT`, `RB_SENSOR_BUS`, `RB_SENSOR_CMD_*`, `RB_SENSOR_INJECT`). `auto` = command (when
/// configured) + IIO + iio-sensor-proxy, in that order of preference per kind.
pub fn backends_from_env() -> Vec<Arc<dyn SensorBackend>> {
    let spec = std::env::var("RB_SENSORS").unwrap_or_else(|_| "auto".into());
    let names: Vec<&str> = match spec.as_str() {
        "auto" => vec!["cmd", "iio", "proxy"],
        "none" | "" => vec![],
        s => s.split(',').map(str::trim).collect(),
    };
    let mut v: Vec<Arc<dyn SensorBackend>> = vec![];
    for n in names {
        match n {
            "fake" => {
                let f = backend::fake::FakeBackend::new();
                if let Ok(p) = std::env::var("RB_SENSOR_INJECT") {
                    f.inject_file(std::path::Path::new(&p));
                } else {
                    f.scenario_tabletop();
                }
                v.push(f);
            }
            "cmd" => {
                let c = backend::command::CommandBackend::from_env();
                let b = backend::command::Cmd(c);
                if !b.available().is_empty() {
                    v.push(Arc::new(b));
                }
            }
            "iio" => {
                let root = std::env::var("RB_SENSOR_IIO_ROOT").unwrap_or_else(|_| "/sys/bus/iio/devices".into());
                let b = backend::iio::IioBackend::discover(std::path::Path::new(&root));
                if !b.is_empty() {
                    v.push(b);
                }
            }
            #[cfg(feature = "dbus")]
            "proxy" => {
                let addr = std::env::var("RB_SENSOR_BUS").ok();
                let b = backend::proxy::SensorProxyBackend::new(addr.as_deref());
                if !b.available().is_empty() {
                    v.push(b);
                }
            }
            other => eprintln!("rbsensor: unknown backend {other:?} in RB_SENSORS"),
        }
    }
    v
}
