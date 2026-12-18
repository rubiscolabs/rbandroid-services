//! In-process tests of the networking faces: the face is called with hand-built parcels (what the framework's Java
//! proxies write), apps' callbacks are fake `IMessenger`s that decode the `Message` they get.

use std::sync::{Arc, Mutex};

use rbabi_net as w;
use rbabi_intent::Bundle;
use rbbinder::parcelable::read_typed_object;
use rbbinder::{FLAG_ONEWAY, Parcel, Parcelable, Remotable, SpIBinder, Status};
use rbnet::consts::*;
use rbnet::{HostNetwork, caps as core_caps, model as core_model};
use rbsvc_net::*;

struct Rig {
    sys: Arc<NetSystem>,
    faces: std::collections::HashMap<String, SpIBinder>,
    env: Arc<OpenEnv>,
    sink: Arc<RecordingSink>,
}

fn rig() -> Rig {
    let env = Arc::new(OpenEnv::default());
    let sink = Arc::new(RecordingSink::default());
    let sys = NetSystem::new(env.clone(), sink.clone(), None, NetOptions::default());
    let faces = rbsvc_net::faces(&sys).into_iter().collect();
    Rig { sys, faces, env, sink }
}

fn eth() -> HostNetwork {
    HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"])
}

impl Rig {
    fn code(&self, service: &str, method: &str) -> u32 {
        let rows = SERVICES.iter().find(|s| s.0 == service).unwrap().2;
        rows.iter().position(|r| r.0 == method).unwrap_or_else(|| panic!("{service}.{method}")) as u32 + 1
    }
    /// Calls `service.method` with `args` written after the interface token; returns the reply positioned after the
    /// "no exception" header, or the exception.
    fn call(&self, service: &str, method: &str, args: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let desc = SERVICES.iter().find(|s| s.0 == service).unwrap().1;
        let mut d = Parcel::new();
        d.write_interface_token(desc);
        args(&mut d);
        let mut r = self.faces[service].transact(self.code(service, method), &d, 0).expect("transact");
        Status::read_header(&mut r).map(|_| r)
    }
}

fn typed<T: Parcelable>(r: &mut Parcel) -> Option<T> {
    read_typed_object(r).unwrap()
}

/// An app-side `IMessenger`: records (what, arg1, bundle).
#[derive(Default)]
struct FakeMessenger {
    got: Mutex<Vec<(i32, i32, Bundle)>>,
}
struct MessengerSvc(Arc<FakeMessenger>);
impl Remotable for MessengerSvc {
    fn descriptor(&self) -> String {
        "android.os.IMessenger".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        assert_eq!(code, 1);
        assert!(flags & FLAG_ONEWAY != 0);
        assert!(data.enforce_interface("android.os.IMessenger"));
        assert_eq!(data.read_i32().unwrap(), 1, "typed object marker");
        let what = data.read_i32().unwrap();
        let arg1 = data.read_i32().unwrap();
        let _arg2 = data.read_i32().unwrap();
        assert_eq!(data.read_i32().unwrap(), 0, "no obj");
        let _when = data.read_i64().unwrap();
        let b = Bundle::read_from_parcel(data).unwrap();
        self.0.got.lock().unwrap().push((what, arg1, b));
        0
    }
}
fn messenger() -> (SpIBinder, Arc<FakeMessenger>) {
    let fm = Arc::new(FakeMessenger::default());
    (SpIBinder::new_local(MessengerSvc(fm.clone())), fm)
}

fn request_args(p: &mut Parcel, nc: &core_caps::NetworkCapabilities, req_type: i32, m: &SpIBinder, token: &SpIBinder) {
    p.write_i32(-1); // uid = INVALID_UID
    rbbinder::parcelable::write_typed_object(p, Some(&w::NetworkCapabilities(nc.clone())));
    p.write_i32(req_type);
    p.write_i32(1); // Messenger typed object
    p.write_strong_binder(Some(m));
    p.write_i32(0); // timeout
    p.write_strong_binder(Some(token));
    p.write_i32(-1); // legacy type
    p.write_i32(0); // callback flags
    p.write_string16(Some("com.example.app"));
    p.write_string16(None);
    p.write_i32(0); // declaredMethodsFlag (0 = all)
}

fn internet_caps() -> core_caps::NetworkCapabilities {
    let mut nc = core_caps::NetworkCapabilities::new();
    nc.add_capability(NET_CAPABILITY_INTERNET);
    nc
}

fn dummy_token() -> SpIBinder {
    SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "token".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 })
}

#[test]
fn the_active_network_is_the_host_network() {
    let rig = rig();
    // before any host network: no active network, mobile is a DISCONNECTED fake
    let mut r = rig.call("connectivity", "getActiveNetwork", |_| {}).unwrap();
    assert!(typed::<w::Network>(&mut r).is_none());

    rig.sys.host_network_changed(eth());
    let mut r = rig.call("connectivity", "getActiveNetwork", |_| {}).unwrap();
    let n = typed::<w::Network>(&mut r).unwrap().0;
    assert!(n.net_id >= 100);

    let mut r = rig.call("connectivity", "getNetworkCapabilities", |p| {
        rbbinder::parcelable::write_typed_object(p, Some(&w::Network(n)));
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
    })
    .unwrap();
    let nc = typed::<w::NetworkCapabilities>(&mut r).unwrap().0;
    assert!(nc.has_capability(NET_CAPABILITY_INTERNET) && nc.has_capability(NET_CAPABILITY_VALIDATED) && nc.has_capability(NET_CAPABILITY_NOT_METERED));
    assert!(nc.has_transport(TRANSPORT_ETHERNET));

    let mut r = rig.call("connectivity", "getLinkProperties", |p| rbbinder::parcelable::write_typed_object(p, Some(&w::Network(n)))).unwrap();
    let lp = typed::<w::LinkProperties>(&mut r).unwrap().0;
    assert_eq!(lp.interface_name.as_deref(), Some("eth0"));
    assert_eq!(lp.dns_servers, vec!["192.168.240.1".parse::<std::net::IpAddr>().unwrap()]);

    let mut r = rig.call("connectivity", "getActiveNetworkInfo", |_| {}).unwrap();
    let ni = typed::<w::NetworkInfo>(&mut r).unwrap().0;
    assert!(ni.is_connected());
    assert_eq!(ni.network_type, TYPE_ETHERNET);

    let r = rig.call("connectivity", "isActiveNetworkMetered", |_| {}).unwrap();
    assert!(!{ let mut r = r; r.read_bool().unwrap() });

    // getAllNetworkInfo: the four supported legacy types, the mobile one DISCONNECTED (never null)
    let mut r = rig.call("connectivity", "getNetworkInfo", |p| p.write_i32(TYPE_MOBILE)).unwrap();
    let mobile = typed::<w::NetworkInfo>(&mut r).unwrap().0;
    assert!(!mobile.is_connected());
    let mut r = rig.call("connectivity", "getAllNetworkInfo", |_| {}).unwrap();
    let all: Vec<w::NetworkInfo> = rbbinder::parcelable::read_typed_list(&mut r).unwrap().unwrap();
    assert_eq!(all.len(), 4);

    let mut r = rig.call("connectivity", "getAllNetworks", |_| {}).unwrap();
    let nets: Vec<w::Network> = rbbinder::parcelable::read_typed_list(&mut r).unwrap().unwrap();
    assert_eq!(nets.len(), 1);

    let mut r = rig.call("connectivity", "getAllNetworkStateSnapshots", |_| {}).unwrap();
    let snaps: Vec<w::NetworkStateSnapshot> = rbbinder::parcelable::read_typed_list(&mut r).unwrap().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].link_properties.interface_name.as_deref(), Some("eth0"));
}

#[test]
fn default_callback_gets_available_then_lost_through_the_messenger() {
    let rig = rig();
    let (m, fm) = messenger();
    let token = dummy_token();
    let mut nc = core_caps::NetworkCapabilities::new();
    nc.add_capability(NET_CAPABILITY_INTERNET);
    let mut r = rig.call("connectivity", "requestNetwork", |p| request_args(p, &nc, 2 /* TRACK_DEFAULT */, &m, &token)).unwrap();
    let req = typed::<w::NetworkRequest>(&mut r).unwrap().0;
    assert_eq!(req.request_type, core_caps::RequestType::TrackDefault);
    assert!(fm.got.lock().unwrap().is_empty(), "no network yet: no callback");

    rig.sys.host_network_changed(eth());
    {
        let got = fm.got.lock().unwrap();
        assert_eq!(got.len(), 1, "{:?}", got.iter().map(|g| g.0).collect::<Vec<_>>());
        let (what, arg1, b) = &got[0];
        assert_eq!(*what, CALLBACK_AVAILABLE);
        assert_eq!(*arg1, 0, "not blocked");
        let net: w::Network = b.get_parcelable_as("Network").unwrap();
        let caps: w::NetworkCapabilities = b.get_parcelable_as("NetworkCapabilities").unwrap();
        let lp: w::LinkProperties = b.get_parcelable_as("LinkProperties").unwrap();
        let nr: w::NetworkRequest = b.get_parcelable_as("NetworkRequest").unwrap();
        assert_eq!(nr.0.request_id, req.request_id);
        assert!(caps.0.has_capability(NET_CAPABILITY_VALIDATED));
        assert_eq!(lp.0.interface_name.as_deref(), Some("eth0"));
        assert!(net.0.net_id >= 100);
    }

    // a link property change is a LinkPropertiesChanged callback
    let mut h = eth();
    h.link_properties.add_dns_server("1.1.1.1".parse().unwrap());
    rig.sys.host_network_changed(h);
    assert!(fm.got.lock().unwrap().iter().any(|g| g.0 == CALLBACK_IP_CHANGED));

    // release: later events do not reach the app
    let n_before = fm.got.lock().unwrap().len();
    rig.call("connectivity", "releaseNetworkRequest", |p| rbbinder::parcelable::write_typed_object(p, Some(&w::NetworkRequest(req.clone())))).unwrap();
    rig.sys.host_network_removed("eth0");
    assert_eq!(fm.got.lock().unwrap().len(), n_before);
    assert_eq!(rig.sys.callback_count(), 0, "the callback registration is gone with its last request");
}

#[test]
fn listen_for_network_sees_lost() {
    let rig = rig();
    rig.sys.host_network_changed(eth());
    let (m, fm) = messenger();
    let token = dummy_token();
    rig.call("connectivity", "listenForNetwork", |p| {
        rbbinder::parcelable::write_typed_object(p, Some(&w::NetworkCapabilities(internet_caps())));
        p.write_i32(1);
        p.write_strong_binder(Some(&m));
        p.write_strong_binder(Some(&token));
        p.write_i32(0);
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(fm.got.lock().unwrap()[0].0, CALLBACK_AVAILABLE, "an existing matching network is announced at registration");
    rig.sys.host_network_removed("eth0");
    assert!(fm.got.lock().unwrap().iter().any(|g| g.0 == CALLBACK_LOST));
}

#[test]
fn request_errors_become_binder_exceptions() {
    let rig = rig();
    let (m, _fm) = messenger();
    let token = dummy_token();
    // a non-requestable capability (VALIDATED) is an IllegalArgumentException
    let mut nc = internet_caps();
    nc.add_capability(NET_CAPABILITY_VALIDATED);
    let e = rig.call("connectivity", "requestNetwork", |p| request_args(p, &nc, 3, &m, &token)).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_ILLEGAL_ARGUMENT));
    assert_eq!(rig.sys.callback_count(), 0, "a refused request leaves no registration");
    // negative timeout
    let e = rig
        .call("connectivity", "requestNetwork", |p| {
            request_args(p, &internet_caps(), 3, &m, &token);
        })
        .map(|_| ());
    let _ = e;
}

#[test]
fn unimplemented_methods_throw_unsupported() {
    let rig = rig();
    let e = rig.call("connectivity", "registerNetworkAgent", |_| {}).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_UNSUPPORTED_OPERATION));
    let e = rig.call("vpn_management", "startVpnProfile", |p| p.write_string16(Some("x"))).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_UNSUPPORTED_OPERATION));
    // an unknown transaction code
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IConnectivityManager");
    assert_eq!(rig.faces["connectivity"].transact(9999, &d, 0).unwrap_err(), rbbinder::status::UNKNOWN_TRANSACTION);
    // a wrong interface token
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IOther");
    let mut r = rig.faces["connectivity"].transact(1, &d, 0).unwrap();
    assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(rbbinder::status::EX_SECURITY));
}

#[test]
fn wifi_reports_the_host_connection() {
    let rig = rig();
    let mut r = rig.call("wifi", "getWifiEnabledState", |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 3);
    // ethernet host: wifi is "enabled but not connected"
    rig.sys.host_network_changed(eth());
    let mut r = rig.call("wifi", "getConnectionInfo", |p| {
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "typed object");
    assert_eq!(r.read_i32().unwrap(), -1, "network id");
    assert_eq!(r.read_i32().unwrap(), -127, "RSSI");
    // a wifi host connection: SSID unknown, RSSI -55
    let mut h = eth();
    h.name = "wlan0".into();
    h.transport = TRANSPORT_WIFI;
    h.ssid = Some("home".into());
    rig.sys.host_network_removed("eth0");
    rig.sys.host_network_changed(h);
    let mut r = rig.call("wifi", "getConnectionInfo", |p| {
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i32().unwrap(), 0, "network id 0");
    assert_eq!(r.read_i32().unwrap(), -55);
    // scan results are an empty ParceledListSlice
    let mut r = rig.call("wifi", "getScanResults", |p| {
        p.write_string16(Some("com.example.app"));
        p.write_string16(None);
    })
    .unwrap();
    assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (1, 0));
    let mut r = rig.call("wifi", "getDhcpInfo", |p| p.write_string16(Some("com.example.app"))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    let ip = r.read_i32().unwrap();
    assert_eq!(ip.to_le_bytes(), [192, 168, 240, 112]);
}

#[test]
fn netpolicy_data_saver_is_a_switch_and_listeners_hear_it() {
    let rig = rig();
    let mut r = rig.call("netpolicy", "getRestrictBackgroundStatus", |p| p.write_i32(10_050)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "DISABLED");
    // a listener (a fake INetworkPolicyListener)
    let events = Arc::new(Mutex::new(Vec::<u32>::new()));
    let ev = events.clone();
    let l = SpIBinder::new_local(rbbinder::binder::FnService {
        descriptor: "android.net.INetworkPolicyListener".into(),
        f: move |c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            ev.lock().unwrap().push(c);
            0
        },
    });
    rig.call("netpolicy", "registerListener", |p| p.write_strong_binder(Some(&l))).unwrap();
    assert!(events.lock().unwrap().contains(&2), "initial onMeteredIfacesChanged");
    rig.call("netpolicy", "setRestrictBackground", |p| p.write_bool(true)).unwrap();
    assert!(events.lock().unwrap().contains(&3), "onRestrictBackgroundChanged");
    let mut r = rig.call("netpolicy", "getRestrictBackground", |_| {}).unwrap();
    assert!(r.read_bool().unwrap());
    // data saver on: an app uid is restricted on a metered network only
    let mut r = rig.call("netpolicy", "isUidNetworkingBlocked", |p| {
        p.write_i32(10_123);
        p.write_bool(false);
    })
    .unwrap();
    assert!(!r.read_bool().unwrap(), "unmetered networks are never blocked by data saver");
    rig.call("netpolicy", "unregisterListener", |p| p.write_strong_binder(Some(&l))).unwrap();
    assert_eq!(rig.sys.callback_count(), 0);
}

#[test]
fn tethering_answers_unsupported_through_the_result_listener() {
    let rig = rig();
    let got = Arc::new(Mutex::new(Vec::<i32>::new()));
    let g = got.clone();
    let l = SpIBinder::new_local(rbbinder::binder::FnService {
        descriptor: "android.net.IIntResultListener".into(),
        f: move |_c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            d.enforce_interface("android.net.IIntResultListener");
            g.lock().unwrap().push(d.read_i32().unwrap());
            0
        },
    });
    let desc = "android.net.ITetheringConnector";
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    d.write_string16(Some("com.example.app"));
    d.write_string16(None);
    d.write_strong_binder(Some(&l));
    rig.faces["tethering"].transact(rig.code("tethering", "isTetheringSupported"), &d, FLAG_ONEWAY).unwrap();
    assert_eq!(*got.lock().unwrap(), vec![3]);
}

#[test]
fn ethernet_lists_the_host_interface_and_refuses_changes() {
    let rig = rig();
    rig.sys.host_network_changed(eth());
    let mut r = rig.call("ethernet", "getAvailableInterfaces", |_| {}).unwrap();
    assert_eq!(r.read_string_array().unwrap().unwrap(), vec![Some("eth0".to_string())]);
    let mut r = rig.call("ethernet", "isAvailable", |p| p.write_string16(Some("eth0"))).unwrap();
    assert!(r.read_bool().unwrap());
    let e = rig.call("ethernet", "disableInterface", |p| p.write_string16(Some("eth0"))).unwrap_err();
    assert_eq!(e.exception_code(), Some(rbbinder::status::EX_UNSUPPORTED_OPERATION));
}

// ---- VPN -------------------------------------------------------------------------------------------------------

const VPN_UID: i32 = 10_050;
const VPN_PKG: &str = "org.example.vpn";
const VPN_CLASS: &str = "org.example.vpn.Service";

fn vpn_config() -> w::VpnConfig {
    let mut c = rbnet::vpn::VpnConfig::new(VPN_CLASS);
    c.session = Some("Example".into());
    c.mtu = 1400;
    c.addresses.push("10.0.0.2/32".parse().unwrap());
    c.routes.push(core_model::RouteInfo::unicast(core_model::IpPrefix::default_v4(), None, None));
    c.dns_servers = Some(vec!["10.0.0.1".into()]);
    c.allow_ipv4 = true;
    w::VpnConfig(c)
}

#[test]
fn vpn_prepare_consent_establish_and_status() {
    let rig = rig();
    rig.env.add_package(VPN_PKG, VPN_UID);
    rig.env.add_package("com.example.app", VPN_UID); // same uid (shared user id)
    rig.env.add_vpn_service(VPN_PKG, VPN_CLASS);
    rig.sys.set_tun_device(Box::new(rbnet::tun::FakeTun::default()));
    rig.sys.host_network_changed(eth());

    // not consented: prepareVpn is false and the shell is asked
    *rig.sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    let mut r = rig
        .call("vpn_management", "prepareVpn", |p| {
            p.write_string16(Some(VPN_PKG)); // VpnService.prepare(ctx) = prepareVpn(pkg, null, user)
            p.write_string16(None);
            p.write_i32(0);
        })
        .unwrap();
    assert!(!r.read_bool().unwrap());
    assert!(rig.sink.0.lock().unwrap().iter().any(|e| matches!(e, rbnet::Effect::RequestVpnConsent { package, .. } if package == VPN_PKG)));
    // the system (shell) records consent
    *rig.sys.identity_override.lock().unwrap() = Some((1000, 1));
    rig.call("vpn_management", "setVpnPackageAuthorization", |p| {
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
        p.write_i32(1);
    })
    .unwrap();
    // the system dialog (VpnDialogs, uid 1000) prepares the package; the app then asks again
    rig.call("vpn_management", "prepareVpn", |p| {
        p.write_string16(None);
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
    })
    .unwrap();
    *rig.sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    let mut r = rig
        .call("vpn_management", "prepareVpn", |p| {
            p.write_string16(Some(VPN_PKG));
            p.write_string16(None);
            p.write_i32(0);
        })
        .unwrap();
    assert!(r.read_bool().unwrap(), "consented now");

    // establish: a ParcelFileDescriptor (marker, comm flag, fd) comes back
    let mut r = rig.call("vpn_management", "establishVpn", |p| rbbinder::parcelable::write_typed_object(p, Some(&vpn_config()))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "typed ParcelFileDescriptor");
    let st = rig.sys.vpn_status(0).expect("a VPN is up");
    assert_eq!(st.package, VPN_PKG);
    assert_eq!(st.interface, "tun0");
    assert_eq!(st.owner_uid, VPN_UID);

    // getVpnConfig round trips through VpnConfig.writeToParcel
    *rig.sys.identity_override.lock().unwrap() = Some((1000, 1)); // getVpnConfig needs CONTROL_VPN
    let mut r = rig.call("vpn_management", "getVpnConfig", |p| p.write_i32(0)).unwrap();
    let cfg = typed::<w::VpnConfig>(&mut r).unwrap().0;
    assert_eq!(cfg.interfaze.as_deref(), Some("tun0"));
    assert_eq!(cfg.session.as_deref(), Some("Example"));

    // the VPN applies to the app: its active network (for its uid) is the underlying network, but a default-network
    // callback of the VPN's own user sees the VPN
    let (m, fm) = messenger();
    *rig.sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    let tok = dummy_token();
    rig.call("connectivity", "requestNetwork", |p| request_args(p, &internet_caps(), 2, &m, &tok)).unwrap();
    assert!(!fm.got.lock().unwrap().is_empty());

    // the always-on API
    *rig.sys.identity_override.lock().unwrap() = Some((1000, 1));
    let mut r = rig
        .call("vpn_management", "setAlwaysOnVpnPackage", |p| {
            p.write_i32(0);
            p.write_string16(Some(VPN_PKG));
            p.write_bool(false);
            p.write_i32(-1); // allowlist: null
        })
        .unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = rig.call("vpn_management", "getAlwaysOnVpnPackage", |p| p.write_i32(0)).unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some(VPN_PKG));
}

#[test]
fn vpn_scope_exclusions_profile_store_and_watchers_through_the_binder_face_and_the_system() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = std::env::temp_dir().join(format!("rbsvc-net-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let env = Arc::new(OpenEnv::default());
    env.add_package(VPN_PKG, VPN_UID);
    env.add_package("com.example.excluded", 10_070);
    env.add_vpn_service(VPN_PKG, VPN_CLASS);
    let file = dir.join("vpn.json");
    std::fs::create_dir_all(&dir).unwrap();
    let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), None, NetOptions { vpn_status_file: Some(file.clone()), state_dir: Some(dir.join("state")), ..Default::default() });
    sys.set_tun_device(Box::new(rbnet::tun::FakeTun::default()));
    sys.host_network_changed(eth());
    let prompt = Arc::new(rbsvc_net::RecordingVpnPrompt::default());
    sys.set_vpn_consent_prompt(prompt.clone());
    let faces: std::collections::HashMap<_, _> = rbsvc_net::faces(&sys).into_iter().collect();
    let call = |m: &str, f: &dyn Fn(&mut Parcel)| {
        let rows = SERVICES.iter().find(|s| s.0 == "vpn_management").unwrap().2;
        let code = rows.iter().position(|r| r.0 == m).unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token("android.net.IVpnManager");
        f(&mut d);
        let mut r = faces["vpn_management"].transact(code, &d, 0).unwrap();
        Status::read_header(&mut r).map(|_| r)
    };
    let changes = Arc::new(AtomicUsize::new(0));
    let c2 = changes.clone();
    sys.watch_vpns(move |_| {
        c2.fetch_add(1, Ordering::SeqCst);
    });
    *sys.identity_override.lock().unwrap() = Some((1000, 1));
    call("setVpnPackageAuthorization", &|p| {
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
        p.write_i32(1);
    })
    .unwrap();
    call("prepareVpn", &|p| {
        p.write_string16(None);
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
    })
    .unwrap();
    *sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    call("establishVpn", &|p| rbbinder::parcelable::write_typed_object(p, Some(&vpn_config()))).unwrap();
    assert!(changes.load(Ordering::SeqCst) >= 2, "the watcher heard the VPN come up");
    assert_eq!(sys.vpn_statuses().len(), 1);
    assert_eq!(sys.vpn_status(0).unwrap().scope, rbnet::vpn::VpnScope::AndroidOnly);

    // scope: an unconfirmed request raises the prompt, the answer flips it, the file and the watchers follow
    use rbnet::vpn::{ScopeAuthority, ScopeOutcome, VpnScope};
    assert_eq!(sys.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::NeedsConsent);
    assert_eq!(prompt.0.lock().unwrap().last().unwrap(), &(format!("scope:{VPN_PKG}"), 0));
    sys.vpn_scope_consent_result(0, VPN_PKG, true);
    assert_eq!(sys.vpn_status(0).unwrap().scope, VpnScope::System);
    let json = std::fs::read_to_string(&file).unwrap();
    assert!(json.contains("\"scope\":\"system\"") && json.contains("\"bypassable\":false"), "{json}");
    // the system can end the VPN
    assert!(sys.disconnect_vpn(0));
    assert!(sys.vpn_status(0).is_none());
    assert!(std::fs::read_to_string(&file).unwrap().contains("\"connected\":false"));

    // app exclusion list over binder (system caller): set, get
    *sys.identity_override.lock().unwrap() = Some((1000, 1));
    let mut r = call("setAppExclusionList", &|p| {
        p.write_i32(0);
        p.write_string16(Some(VPN_PKG));
        rbabi_net::util::write_string_list(p, Some(&["com.example.excluded".to_string()]));
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = call("getAppExclusionList", &|p| {
        p.write_i32(0);
        p.write_string16(Some(VPN_PKG));
    })
    .unwrap();
    assert_eq!(rbabi_net::util::read_string_list(&mut r).unwrap(), Some(vec!["com.example.excluded".to_string()]));
    // the platform VPN profile APIs say what they are
    let mut r = call("getLegacyVpnInfo", &|p| p.write_i32(0)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0, "null LegacyVpnInfo");
    let mut r = call("updateLockdownVpn", &|_| {}).unwrap();
    assert!(!r.read_bool().unwrap());
    let mut r = call("provisionVpnProfile", &|_| {}).unwrap();
    assert!(!r.read_bool().unwrap());
    let mut r = call("putIntoVpnProfileStore", &|p| {
        p.write_string16(Some("VPN_p1"));
        p.write_byte_array(Some(&[7, 8, 9]));
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    let mut r = call("getFromVpnProfileStore", &|p| p.write_string16(Some("VPN_p1"))).unwrap();
    assert_eq!(r.read_byte_array().unwrap(), Some(vec![7, 8, 9]));
    // an app is not the system
    *sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    let mut r = call("putIntoVpnProfileStore", &|p| {
        p.write_string16(Some("VPN_evil"));
        p.write_byte_array(Some(&[1]));
    })
    .unwrap();
    assert!(!r.read_bool().unwrap());
    // the exclusion survives a "restart": a new system on the same state dir
    let env2 = Arc::new(OpenEnv::default());
    env2.add_package(VPN_PKG, VPN_UID);
    let sys2 = NetSystem::new(env2, Arc::new(RecordingSink::default()), None, NetOptions { state_dir: Some(dir.join("state")), ..Default::default() });
    sys2.with_core(|c, h| c.cs.vpn_user_start(h, 0));
    let caller = rbnet::Caller::new(1000, 1, "android");
    assert_eq!(sys2.with_core(|c, h| c.cs.get_app_exclusion_list(h, &caller, 0, VPN_PKG)).unwrap(), vec!["com.example.excluded".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vpn_status_file_is_written() {
    let dir = std::env::temp_dir().join(format!("rbsvc-net-vpn-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("vpn.json");
    let env = Arc::new(OpenEnv::default());
    env.add_package(VPN_PKG, VPN_UID);
    env.add_vpn_service(VPN_PKG, VPN_CLASS);
    let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), None, NetOptions { vpn_status_file: Some(file.clone()), ..Default::default() });
    sys.set_tun_device(Box::new(rbnet::tun::FakeTun::default()));
    sys.host_network_changed(eth());
    let faces: std::collections::HashMap<_, _> = rbsvc_net::faces(&sys).into_iter().collect();
    *sys.identity_override.lock().unwrap() = Some((1000, 1));
    let call = |m: &str, f: &dyn Fn(&mut Parcel)| {
        let rows = SERVICES.iter().find(|s| s.0 == "vpn_management").unwrap().2;
        let code = rows.iter().position(|r| r.0 == m).unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token("android.net.IVpnManager");
        f(&mut d);
        let mut r = faces["vpn_management"].transact(code, &d, 0).unwrap();
        Status::read_header(&mut r).map(|_| r)
    };
    call("setVpnPackageAuthorization", &|p| {
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
        p.write_i32(1);
    })
    .unwrap();
    call("prepareVpn", &|p| {
        p.write_string16(None);
        p.write_string16(Some(VPN_PKG));
        p.write_i32(0);
    })
    .unwrap();
    *sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    call("establishVpn", &|p| rbbinder::parcelable::write_typed_object(p, Some(&vpn_config()))).unwrap();
    let json = std::fs::read_to_string(&file).unwrap();
    assert!(json.contains("\"connected\":true") && json.contains(VPN_PKG) && json.contains("\"interface\":\"tun0\""), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn netstats_session_and_zero_snapshots_have_exact_shapes() {
    use rbabi_net::stats::*;
    let rig = rig();
    let mut r = rig.call("netstats", "getDataLayerSnapshotForUid", |p| p.write_i32(10_050)).unwrap();
    let s: NetworkStats = typed(&mut r).unwrap();
    assert_eq!(s.rows.len(), 1);
    assert_eq!(s.rows[0].uid, 10_050);
    let mut r = rig.call("netstats", "getTotalStats", |_| {}).unwrap();
    assert_eq!(typed::<StatsResult>(&mut r).unwrap(), StatsResult::default());
    let mut r = rig.call("netstats", "getRateLimitCacheConfig", |_| {}).unwrap();
    assert!(typed::<TrafficStatsRateLimitCacheConfig>(&mut r).is_some());
    // a session: summary queries are empty NetworkStats, histories empty, close accepted
    let mut r = rig.call("netstats", "openSession", |_| {}).unwrap();
    let session = r.read_strong_binder().unwrap().expect("session");
    let call = |code: u32, args: &dyn Fn(&mut Parcel)| {
        let mut d = Parcel::new();
        d.write_interface_token("android.net.INetworkStatsSession");
        args(&mut d);
        let mut r = session.transact(code, &d, 0).unwrap();
        Status::read_header(&mut r).map(|_| r)
    };
    let tmpl = NetworkTemplate { match_rule: 4, ..Default::default() };
    let mut r = call(2, &|p| {
        rbbinder::parcelable::write_typed_object(p, Some(&tmpl));
        p.write_i64(0);
        p.write_i64(1);
    })
    .unwrap();
    assert_eq!(typed::<NetworkStats>(&mut r).unwrap().rows.len(), 0);
    let mut r = call(3, &|p| {
        rbbinder::parcelable::write_typed_object(p, Some(&tmpl));
        p.write_i32(0xff);
    })
    .unwrap();
    assert!(typed::<NetworkStatsHistory>(&mut r).is_some());
    call(10, &|_| {}).unwrap();
}

fn vpn_rig() -> Rig {
    let rig = rig();
    rig.env.add_package(VPN_PKG, VPN_UID);
    rig.env.add_vpn_service(VPN_PKG, VPN_CLASS);
    rig.sys.set_tun_device(Box::new(rbnet::tun::FakeTun::default()));
    rig.sys.host_network_changed(eth());
    rig
}

fn prepare_as_app(rig: &Rig) -> bool {
    *rig.sys.identity_override.lock().unwrap() = Some((VPN_UID, 100));
    let mut r = rig
        .call("vpn_management", "prepareVpn", |p| {
            p.write_string16(Some(VPN_PKG));
            p.write_string16(None);
            p.write_i32(0);
        })
        .unwrap();
    r.read_bool().unwrap()
}

fn requests(rig: &Rig) -> usize {
    rig.sink.0.lock().unwrap().iter().filter(|e| matches!(e, rbnet::Effect::RequestVpnConsent { .. })).count()
}

#[test]
fn the_vpn_consent_request_reaches_the_shell_prompt_and_a_grant_prepares_the_package() {
    let rig = vpn_rig();
    let prompt = Arc::new(RecordingVpnPrompt::default());
    rig.sys.set_vpn_consent_prompt(prompt.clone());
    assert!(!prepare_as_app(&rig), "no consent yet");
    assert_eq!(*prompt.0.lock().unwrap(), vec![(VPN_PKG.to_string(), 0)]);
    // asking again while the dialog is open does not open another
    assert!(!prepare_as_app(&rig));
    assert_eq!(prompt.0.lock().unwrap().len(), 1);
    // the user accepts: consent is recorded and the package is prepared
    rig.sys.vpn_consent_result(0, VPN_PKG, true);
    assert!(prepare_as_app(&rig), "consented");
    assert_eq!(prompt.0.lock().unwrap().len(), 1);
    assert_eq!(requests(&rig), 1, "the effect sink still sees it");
}

#[test]
fn a_refused_vpn_consent_stays_refused_and_a_later_prepare_asks_again() {
    let rig = vpn_rig();
    let prompt = Arc::new(RecordingVpnPrompt::default());
    rig.sys.set_vpn_consent_prompt(prompt.clone());
    assert!(!prepare_as_app(&rig));
    rig.sys.vpn_consent_result(0, VPN_PKG, false);
    assert!(!prepare_as_app(&rig), "denied");
    assert_eq!(prompt.0.lock().unwrap().len(), 2, "the second prepare() opened a new dialog");
}

#[test]
fn without_a_prompt_vpn_consent_is_denied_at_once() {
    let rig = vpn_rig();
    assert!(!prepare_as_app(&rig));
    assert!(!prepare_as_app(&rig));
    // nothing stayed pending: every prepare() raised its own request
    assert_eq!(requests(&rig), 2);
    // a prompt installed later is used from then on
    let prompt = Arc::new(RecordingVpnPrompt::default());
    rig.sys.set_vpn_consent_prompt(prompt.clone());
    assert!(!prepare_as_app(&rig));
    assert_eq!(prompt.0.lock().unwrap().len(), 1);
}

#[test]
fn a_prompt_may_answer_from_inside_the_request() {
    struct Yes(std::sync::OnceLock<std::sync::Weak<NetSystem>>);
    impl VpnConsentPrompt for Yes {
        fn request_vpn_consent(&self, package: &str, user_id: i32) {
            self.0.get().unwrap().upgrade().unwrap().vpn_consent_result(user_id, package, true);
        }
    }
    let rig = vpn_rig();
    let yes = Arc::new(Yes(Default::default()));
    yes.0.set(Arc::downgrade(&rig.sys)).ok();
    rig.sys.set_vpn_consent_prompt(yes);
    assert!(!prepare_as_app(&rig), "this prepare() still answers false: consent came after");
    assert!(prepare_as_app(&rig), "the second one is consented");
}

#[test]
fn default_network_watchers_follow_validation_and_removal() {
    // the job scheduler's connectivity constraint is fed from this (rbserver::netface::wire_job_network)
    let r = rig();
    let seen: Arc<Mutex<Vec<DefaultNetwork>>> = Default::default();
    let s2 = seen.clone();
    r.sys.watch_default_network(move |d| s2.lock().unwrap().push(*d));
    assert_eq!(seen.lock().unwrap().last().copied(), Some(DefaultNetwork::default()), "no network at first");

    // the link is up, the probe has not passed yet
    let mut n = eth();
    n.validated = false;
    r.sys.host_network_changed(n.clone());
    r.sys.tick();
    let d = *seen.lock().unwrap().last().unwrap();
    assert!(d.present && d.internet && !d.validated && !d.metered && !d.roaming && d.ethernet && !d.cellular, "{d:?}");

    // validated
    n.validated = true;
    r.sys.host_network_changed(n.clone());
    r.sys.tick();
    assert!(seen.lock().unwrap().last().unwrap().validated);
    let calls = seen.lock().unwrap().len();
    r.sys.tick();
    assert_eq!(seen.lock().unwrap().len(), calls, "no change, no call");

    // metered
    n.metered = true;
    r.sys.host_network_changed(n.clone());
    r.sys.tick();
    assert!(seen.lock().unwrap().last().unwrap().metered);

    // gone
    r.sys.host_network_removed("eth0");
    r.sys.tick();
    assert_eq!(*seen.lock().unwrap().last().unwrap(), DefaultNetwork::default());
}
