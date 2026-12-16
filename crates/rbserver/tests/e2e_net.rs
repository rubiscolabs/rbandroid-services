//! Networking and misc faces over a REAL binder device (run in the VM rig): servicemanager, the faces registered the way
//! `system.rs` does, and a client process state that calls them and receives the `IMessenger` callbacks through the driver.

use std::sync::{Arc, Mutex};

use rbabi_intent::Bundle;
use rbabi_net as w;
use rbbinder::Parcelable;
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::{FLAG_ONEWAY, Parcel, ProcessState, Remotable, SpIBinder, Status, binderfs};
use rbserver::stub::TraceLog;
use rbserver::{miscface, netface, sm};
use rbsm::ServiceManager;

struct Messenger(Arc<Mutex<Vec<(i32, i32, Vec<String>)>>>);
impl Remotable for Messenger {
    fn descriptor(&self) -> String {
        "android.os.IMessenger".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        assert_eq!(code, 1);
        assert!(flags & FLAG_ONEWAY != 0);
        assert!(data.enforce_interface("android.os.IMessenger"));
        assert_eq!(data.read_i32().unwrap(), 1);
        let what = data.read_i32().unwrap();
        let arg1 = data.read_i32().unwrap();
        data.read_i32().unwrap();
        data.read_i32().unwrap();
        data.read_i64().unwrap();
        let b = Bundle::read_from_parcel(data).unwrap();
        self.0.lock().unwrap().push((what, arg1, b.keys()));
        0
    }
}

#[test]
fn connectivity_callbacks_and_power_over_the_real_driver() {
    unsafe { std::env::set_var("RB_NET_HOST", "0") };
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    let dev = binderfs::create_device(&m, &format!("e2enet-{}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    // the server side: the faces, registered with the service manager
    let srv = ProcessState::open(&dev, 8).unwrap();
    srv.start_thread_pool();
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    for f in netface::build(&log) {
        let name = f.service.clone();
        sm::add_service(&srv.context_manager(), &name, &f.into_binder(), true, 8).unwrap();
    }
    for t in rbmisc::binder::ALL.iter().filter(|t| t.service_name == "power") {
        sm::add_service(&srv.context_manager(), "power", &miscface::build(t, &log).into_binder(), true, 8).unwrap();
    }

    // the client: another ProcessState
    let app = ProcessState::open(&dev, 4).unwrap();
    app.start_thread_pool();
    let cm = app.context_manager();
    let conn = sm::get_service(&cm, "connectivity").unwrap().expect("connectivity");
    assert_eq!(conn.interface_descriptor().unwrap(), "android.net.IConnectivityManager");

    let got = Arc::new(Mutex::new(Vec::new()));
    let messenger = SpIBinder::new_local(Messenger(got.clone()));
    let token = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "token".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
    let code = |m: &str| rbsvc_net::SERVICES[0].2.iter().position(|r| r.0 == m).unwrap() as u32 + 1;

    // registerDefaultNetworkCallback = requestNetwork(TRACK_DEFAULT) with INTERNET
    let mut nc = rbnet::caps::NetworkCapabilities::new();
    nc.add_capability(rbnet::consts::NET_CAPABILITY_INTERNET);
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IConnectivityManager");
    d.write_i32(-1);
    write_typed_object(&mut d, Some(&w::NetworkCapabilities(nc)));
    d.write_i32(2);
    d.write_i32(1);
    d.write_strong_binder(Some(&messenger));
    d.write_i32(0);
    d.write_strong_binder(Some(&token));
    d.write_i32(-1);
    d.write_i32(0);
    d.write_string16(Some("com.example.app"));
    d.write_string16(None);
    d.write_i32(0);
    let mut r = conn.transact(code("requestNetwork"), &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(read_typed_object::<w::NetworkRequest>(&mut r).unwrap().is_some());

    // the host brings a network up: the callback reaches the client through the driver
    netface::net_system().unwrap().host_network_changed(rbnet::HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]));
    for _ in 0..100 {
        if !got.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    {
        let g = got.lock().unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].0, rbnet::consts::CALLBACK_AVAILABLE);
        for k in ["Network", "NetworkCapabilities", "LinkProperties", "NetworkRequest"] {
            assert!(g[0].2.iter().any(|x| x == k), "{k} in {:?}", g[0].2);
        }
    }

    // power over the driver: a wake lock whose token is a binder object of the client
    let power = sm::get_service(&cm, "power").unwrap().expect("power");
    let lock = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "lock".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
    let t = rbmisc::binder::ALL.iter().find(|t| t.service_name == "power").unwrap();
    let mut d = Parcel::new();
    d.write_interface_token(t.descriptor);
    d.write_strong_binder(Some(&lock));
    d.write_i32(1);
    d.write_string16(Some("e2e"));
    d.write_string16(Some("android"));
    d.write_i32(0);
    d.write_string16(None);
    d.write_i32(0);
    d.write_strong_binder(None);
    let mut r = power.transact(t.method("acquireWakeLock").unwrap().code, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(miscface::misc_system().unwrap().power().wake_locks().iter().any(|w| w.tag == "e2e"));
}
