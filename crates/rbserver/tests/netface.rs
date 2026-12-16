//! The networking table faces answer for real (not neutral) once a host network exists.
use std::sync::Arc;

use rbbinder::parcelable::read_typed_object;
use rbbinder::{Parcel, Status};
use rbserver::stub::TraceLog;

#[test]
fn table_faces_serve_the_network_system_not_neutral_values() {
    // the container's eth0 does not exist on the test host: networks come from the push API only
    unsafe { std::env::set_var("RB_NET_HOST", "0") };
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    let faces = rbserver::netface::build(&log);
    assert_eq!(faces.len(), 8);
    let sys = rbserver::netface::net_system().expect("built");
    sys.host_network_changed(rbnet::HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]));
    let conn = faces.into_iter().find(|f| f.service == "connectivity").unwrap().into_binder();
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IConnectivityManager");
    let mut r = conn.transact(1, &d, 0).unwrap(); // getActiveNetwork
    Status::read_header(&mut r).unwrap();
    let n: Option<rbabi_net::Network> = read_typed_object(&mut r).unwrap();
    assert!(n.unwrap().0.net_id >= 100, "a real Network, not the neutral null");
    // getRestrictBackgroundStatusByCaller: DISABLED (1) from the policy core
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IConnectivityManager");
    let code = rbsvc_net::SERVICES[0].2.iter().position(|r| r.0 == "getRestrictBackgroundStatusByCaller").unwrap() as u32 + 1;
    let mut r = conn.transact(code, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
}
