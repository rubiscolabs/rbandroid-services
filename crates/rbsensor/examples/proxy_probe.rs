//! Lists what the system bus' `net.hadess.SensorProxy` offers, WITHOUT claiming anything (property reads only).
use rbsensor::SensorBackend;
fn main() {
    let b = rbsensor::backend::proxy::SensorProxyBackend::new(None);
    println!("net.hadess.SensorProxy offers: {:?}", b.available().iter().map(|i| (i.kind, i.name.clone())).collect::<Vec<_>>());
    b.shutdown();
}
