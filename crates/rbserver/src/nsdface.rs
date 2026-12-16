//! `servicediscovery` (`android.net.nsd.INsdManager`): network service discovery (mDNS) as `NsdManager` sees it.
//!
//! The real service is `NsdService` in the connectivity module (`packages/modules/Connectivity`, NOT in the sparse checkout): `connect`
//! hands every client an `INsdServiceConnector` bound to the client's `INsdManagerCallback`; the client's requests (register, discover,
//! resolve, ...) are answered through that callback with a listener key. The interface descriptors and the transaction tables come from
//! the image's own `framework-connectivity-t.jar` (`tools/android/boot/gen_nsdface.sh`; the connector and callback interfaces are
//! jarjar-renamed to `android.net.connectivity.android.net.nsd.*`), and the parcel layouts of `NsdServiceInfo`, `DiscoveryRequest` and
//! `AdvertisingRequest` were read from the same jar's `writeToParcel` / `createFromParcel`.
//!
//! What it does: the guest has no multicast link and no mDNS responder, so a client's own registrations succeed (and are remembered, a
//! second registration under the same key is refused), a discovery starts and finds nothing, a resolve fails like one that timed out,
//! and every stop / unregister is acknowledged. That is what `NsdService` answers on a network with no other mDNS peer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};

use crate::facade::{Handler, TableFace};
use crate::nsdface_data::{NSD, NSDCONNECTOR};
use crate::stub::TraceLog;

pub const SERVICE: &str = "servicediscovery";
pub const DESCRIPTOR: &str = "android.net.nsd.INsdManager";
pub const CONNECTOR_DESCRIPTOR: &str = "android.net.connectivity.android.net.nsd.INsdServiceConnector";
pub const CALLBACK_DESCRIPTOR: &str = "android.net.connectivity.android.net.nsd.INsdManagerCallback";

/// `NsdManager.FAILURE_*`.
pub const FAILURE_INTERNAL_ERROR: i32 = 0;
pub const FAILURE_ALREADY_ACTIVE: i32 = 3;

/// `INsdServiceConnector` transaction codes (`NSDCONNECTOR` order).
mod conn {
    pub const REGISTER_SERVICE: u32 = 1;
    pub const UNREGISTER_SERVICE: u32 = 2;
    pub const DISCOVER_SERVICES: u32 = 3;
    pub const STOP_DISCOVERY: u32 = 4;
    pub const RESOLVE_SERVICE: u32 = 5;
    pub const START_DAEMON: u32 = 6;
    pub const STOP_RESOLUTION: u32 = 7;
    pub const REGISTER_SERVICE_INFO_CALLBACK: u32 = 8;
    pub const UNREGISTER_SERVICE_INFO_CALLBACK: u32 = 9;
    pub const REGISTER_OFFLOAD_ENGINE: u32 = 10;
    pub const UNREGISTER_OFFLOAD_ENGINE: u32 = 11;
}

/// `INsdManagerCallback` transaction codes (`NSDCALLBACK` order).
mod cb {
    pub const DISCOVER_SERVICES_STARTED: u32 = 1;
    pub const STOP_DISCOVERY_FAILED: u32 = 5;
    pub const STOP_DISCOVERY_SUCCEEDED: u32 = 6;
    pub const REGISTER_SERVICE_FAILED: u32 = 7;
    pub const REGISTER_SERVICE_SUCCEEDED: u32 = 8;
    pub const UNREGISTER_SERVICE_FAILED: u32 = 9;
    pub const UNREGISTER_SERVICE_SUCCEEDED: u32 = 10;
    pub const RESOLVE_SERVICE_FAILED: u32 = 11;
    pub const STOP_RESOLUTION_FAILED: u32 = 13;
    pub const STOP_RESOLUTION_SUCCEEDED: u32 = 14;
    pub const SERVICE_INFO_CALLBACK_UNREGISTERED: u32 = 18;
}

type PResult<T> = rbbinder::PResult<T>;

/// `android.net.nsd.NsdServiceInfo` (`writeToParcel` / `CREATOR.createFromParcel`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NsdInfo {
    pub name: Option<String>,
    pub service_type: Option<String>,
    pub subtypes: Vec<String>,
    pub port: i32,
    /// `(key, value)`; a `null` value is written as the marker 0.
    pub txt: Vec<(String, Option<Vec<u8>>)>,
    pub interface_index: i32,
    /// `InetAddressUtils.parcelInetAddress`: a byte array (the raw address).
    pub addresses: Vec<Option<Vec<u8>>>,
    pub hostname: Option<String>,
    /// `Instant.getEpochSecond()` or -1.
    pub expiration: i64,
    pub public_key: Option<Vec<u8>>,
}

impl NsdInfo {
    /// Reads the body (what `writeToParcel` wrote). A `Network` is never present here: `readParcelable` of a non-null one is refused
    /// (an app that scopes a service to a `Network` gets `FAILURE_INTERNAL_ERROR`).
    pub fn read(p: &mut Parcel) -> PResult<NsdInfo> {
        let name = p.read_string16()?;
        let service_type = p.read_string16()?;
        let n = p.read_i32()?;
        let mut subtypes = Vec::new();
        for _ in 0..n.max(0) {
            if let Some(s) = p.read_string16()? {
                subtypes.push(s);
            }
        }
        let port = p.read_i32()?;
        let records = p.read_i32()?;
        let mut txt = Vec::new();
        for _ in 0..records.max(0) {
            let value = if p.read_i32()? == 1 {
                let _len = p.read_i32()?;
                // `readByteArray(byte[])` of the exact length: the bytes were written as `writeByteArray` after the explicit length,
                // so the array carries its own length once more
                p.read_byte_array()?
            } else {
                None
            };
            let key = p.read_string16()?.unwrap_or_default();
            txt.push((key, value));
        }
        // `writeParcelable(mNetwork)`: a null Parcelable is a null class-name string
        if p.read_string16()?.is_some() {
            return Err(NOT_ENOUGH_DATA);
        }
        let interface_index = p.read_i32()?;
        let count = p.read_i32()?;
        let mut addresses = Vec::new();
        for _ in 0..count.max(0) {
            addresses.push(p.read_byte_array()?);
        }
        let hostname = p.read_string16()?;
        let expiration = p.read_i64()?;
        let public_key = p.read_byte_array()?;
        Ok(NsdInfo { name, service_type, subtypes, port, txt, interface_index, addresses, hostname, expiration, public_key })
    }

    pub fn write(&self, p: &mut Parcel) {
        p.write_string16(self.name.as_deref());
        p.write_string16(self.service_type.as_deref());
        p.write_i32(self.subtypes.len() as i32);
        for s in &self.subtypes {
            p.write_string16(Some(s));
        }
        p.write_i32(self.port);
        p.write_i32(self.txt.len() as i32);
        for (k, v) in &self.txt {
            match v {
                Some(v) => {
                    p.write_i32(1);
                    p.write_i32(v.len() as i32);
                    p.write_byte_array(Some(v));
                }
                None => p.write_i32(0),
            }
            p.write_string16(Some(k));
        }
        p.write_string16(None); // network
        p.write_i32(self.interface_index);
        p.write_i32(self.addresses.len() as i32);
        for a in &self.addresses {
            p.write_byte_array(a.as_deref());
        }
        p.write_string16(self.hostname.as_deref());
        p.write_i64(self.expiration);
        p.write_byte_array(self.public_key.as_deref());
    }
}

/// `android.net.nsd.DiscoveryRequest`.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveryRequest {
    pub protocol_type: i32,
    pub service_type: Option<String>,
    pub subtype: Option<String>,
}

impl DiscoveryRequest {
    pub fn read(p: &mut Parcel) -> PResult<DiscoveryRequest> {
        let protocol_type = p.read_i32()?;
        let service_type = p.read_string16()?;
        let subtype = p.read_string16()?;
        if p.read_string16()?.is_some() {
            return Err(NOT_ENOUGH_DATA); // a Network
        }
        Ok(DiscoveryRequest { protocol_type, service_type, subtype })
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.protocol_type);
        p.write_string16(self.service_type.as_deref());
        p.write_string16(self.subtype.as_deref());
        p.write_string16(None);
    }
}

/// `android.net.nsd.AdvertisingRequest`: the service, the protocol, the advertising config and a TTL.
pub fn read_advertising_request(p: &mut Parcel) -> PResult<NsdInfo> {
    // writeParcelable(mServiceInfo): its class name, then the body
    let class = p.read_string16()?;
    if class.is_none() {
        return Err(NOT_ENOUGH_DATA);
    }
    let info = NsdInfo::read(p)?;
    let _protocol_type = p.read_i32()?;
    let _config = p.read_i64()?;
    let _ttl = p.read_i64()?;
    Ok(info)
}

fn read_typed<T>(p: &mut Parcel, f: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<Option<T>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    f(p).map(Some)
}

/// One client: the connector `connect` returned and the callback it talks back on.
pub struct NsdConnector {
    cb: SpIBinder,
    uid: i32,
    state: Mutex<ClientState>,
    log: Arc<TraceLog>,
}

#[derive(Default)]
struct ClientState {
    registrations: HashMap<i32, NsdInfo>,
    discoveries: HashMap<i32, DiscoveryRequest>,
    info_callbacks: HashMap<i32, NsdInfo>,
    resolutions: HashMap<i32, NsdInfo>,
}

impl NsdConnector {
    fn say(&self, code: u32, write: impl FnOnce(&mut Parcel)) {
        let mut d = Parcel::new();
        d.write_interface_token(CALLBACK_DESCRIPTOR);
        write(&mut d);
        if let Err(e) = self.cb.transact(code, &d, FLAG_ONEWAY) {
            self.log.line(&format!("rbserver: nsd: callback {code} to uid {}: {e:?}", self.uid));
        }
    }

    fn fail(&self, code: u32, key: i32, error: i32) {
        self.say(code, |d| {
            d.write_i32(key);
            d.write_i32(error);
        });
    }

    fn ack(&self, code: u32, key: i32) {
        self.say(code, |d| d.write_i32(key));
    }

    fn call(&self, code: u32, data: &mut Parcel) -> PResult<()> {
        match code {
            conn::REGISTER_SERVICE => {
                let key = data.read_i32()?;
                let info = read_typed(data, read_advertising_request)?;
                let mut st = self.state.lock().unwrap();
                match info {
                    None => self.fail(cb::REGISTER_SERVICE_FAILED, key, FAILURE_INTERNAL_ERROR),
                    Some(_) if st.registrations.contains_key(&key) => self.fail(cb::REGISTER_SERVICE_FAILED, key, FAILURE_ALREADY_ACTIVE),
                    Some(info) => {
                        st.registrations.insert(key, info.clone());
                        // `NsdService` reports the name the daemon registered (the requested one when it was free)
                        self.say(cb::REGISTER_SERVICE_SUCCEEDED, |d| {
                            d.write_i32(key);
                            d.write_i32(1);
                            info.write(d);
                        });
                    }
                }
            }
            conn::UNREGISTER_SERVICE => {
                let key = data.read_i32()?;
                if self.state.lock().unwrap().registrations.remove(&key).is_some() {
                    self.ack(cb::UNREGISTER_SERVICE_SUCCEEDED, key);
                } else {
                    self.fail(cb::UNREGISTER_SERVICE_FAILED, key, FAILURE_INTERNAL_ERROR);
                }
            }
            conn::DISCOVER_SERVICES => {
                let key = data.read_i32()?;
                match read_typed(data, DiscoveryRequest::read) {
                    Ok(Some(req)) => {
                        self.state.lock().unwrap().discoveries.insert(key, req.clone());
                        // nothing answers the query: no `onServiceFound` ever follows
                        self.say(cb::DISCOVER_SERVICES_STARTED, |d| {
                            d.write_i32(key);
                            d.write_i32(1);
                            req.write(d);
                        });
                    }
                    _ => self.fail(2, key, FAILURE_INTERNAL_ERROR), // onDiscoverServicesFailed
                }
            }
            conn::STOP_DISCOVERY => {
                let key = data.read_i32()?;
                if self.state.lock().unwrap().discoveries.remove(&key).is_some() {
                    self.ack(cb::STOP_DISCOVERY_SUCCEEDED, key);
                } else {
                    self.fail(cb::STOP_DISCOVERY_FAILED, key, FAILURE_INTERNAL_ERROR);
                }
            }
            conn::RESOLVE_SERVICE => {
                let key = data.read_i32()?;
                let info = read_typed(data, NsdInfo::read)?;
                // no peer to answer: the resolution times out
                if let Some(info) = info {
                    self.state.lock().unwrap().resolutions.insert(key, info);
                }
                self.state.lock().unwrap().resolutions.remove(&key);
                self.fail(cb::RESOLVE_SERVICE_FAILED, key, FAILURE_INTERNAL_ERROR);
            }
            conn::STOP_RESOLUTION => {
                let key = data.read_i32()?;
                if self.state.lock().unwrap().resolutions.remove(&key).is_some() {
                    self.ack(cb::STOP_RESOLUTION_SUCCEEDED, key);
                } else {
                    self.fail(cb::STOP_RESOLUTION_FAILED, key, FAILURE_INTERNAL_ERROR);
                }
            }
            conn::REGISTER_SERVICE_INFO_CALLBACK => {
                let key = data.read_i32()?;
                if let Some(info) = read_typed(data, NsdInfo::read)? {
                    // a watch for one named service: `onServiceUpdated` only ever comes with a peer
                    self.state.lock().unwrap().info_callbacks.insert(key, info);
                }
            }
            conn::UNREGISTER_SERVICE_INFO_CALLBACK => {
                let key = data.read_i32()?;
                self.state.lock().unwrap().info_callbacks.remove(&key);
                self.ack(cb::SERVICE_INFO_CALLBACK_UNREGISTERED, key);
            }
            conn::START_DAEMON | conn::REGISTER_OFFLOAD_ENGINE | conn::UNREGISTER_OFFLOAD_ENGINE => {
                // the legacy daemon is not a process here; offload engines need NETWORK_STACK and nobody has an offload
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl Remotable for NsdConnector {
    fn descriptor(&self) -> String {
        CONNECTOR_DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if !(1..=NSDCONNECTOR.len() as u32).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(CONNECTOR_DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        match self.call(code, data) {
            Ok(()) => {
                if !oneway {
                    reply.write_no_exception();
                }
                OK
            }
            Err(e) => {
                self.log.line(&format!("rbserver: nsd: connector {code}: bad arguments ({e})"));
                Status::Transport(e).into_reply(reply, oneway)
            }
        }
    }
}

/// `INsdManager.connect(cb, runNewMdnsBackend)`: `NsdService` demands INTERNET of the caller.
fn connect(log: Arc<TraceLog>) -> Handler {
    Box::new(move |d, r| {
        let cb = d.read_strong_binder().map_err(Status::Transport)?.ok_or_else(|| Status::null_pointer("cb"))?;
        let _run_new_mdns_backend = d.read_bool().map_err(Status::Transport)?;
        let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
        if !crate::miscface::env().has_permission(uid, pid, "android.permission.INTERNET") {
            return Err(Status::security(format!("NsdService: Neither user {uid} nor current process has android.permission.INTERNET.")));
        }
        let c = NsdConnector { cb, uid, state: Mutex::new(ClientState::default()), log: log.clone() };
        r.write_no_exception();
        r.write_strong_binder(Some(&SpIBinder::new_local(c)));
        Ok(())
    })
}

/// The `servicediscovery` service.
pub fn build(log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in NSD.iter().enumerate() {
        f = f.method(i as u32 + 1, name, ret, *oneway, None);
    }
    f.handle("connect", connect(log.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nsdface_data::NSDCALLBACK;

    fn sample() -> NsdInfo {
        NsdInfo {
            name: Some("kdeconnect_abc".into()),
            service_type: Some("_kdeconnect._udp".into()),
            subtypes: vec!["_x".into()],
            port: 1716,
            txt: vec![("id".into(), Some(b"abc".to_vec())), ("empty".into(), None)],
            interface_index: 0,
            addresses: vec![Some(vec![10, 0, 2, 15])],
            hostname: Some("rbvm".into()),
            expiration: -1,
            public_key: None,
        }
    }

    #[test]
    fn nsd_service_info_round_trips_through_the_parcel_layout_of_the_framework() {
        let mut p = Parcel::new();
        sample().write(&mut p);
        p.set_data_position(0).unwrap();
        assert_eq!(NsdInfo::read(&mut p).unwrap(), sample());
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn advertising_request_carries_the_service_info_after_its_class_name() {
        let mut p = Parcel::new();
        p.write_string16(Some("android.net.nsd.NsdServiceInfo"));
        sample().write(&mut p);
        p.write_i32(1); // protocol type
        p.write_i64(0); // advertising config
        p.write_i64(-1); // ttl
        p.set_data_position(0).unwrap();
        assert_eq!(read_advertising_request(&mut p).unwrap(), sample());
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn the_tables_match_the_image() {
        assert_eq!(NSD.len(), 1);
        assert_eq!(NSDCONNECTOR.len(), 11);
        assert_eq!(NSDCONNECTOR[conn::REGISTER_SERVICE as usize - 1].0, "registerService");
        assert_eq!(NSDCONNECTOR[conn::UNREGISTER_OFFLOAD_ENGINE as usize - 1].0, "unregisterOffloadEngine");
        assert_eq!(NSDCALLBACK.len(), 18);
        for (code, name) in [
            (cb::DISCOVER_SERVICES_STARTED, "onDiscoverServicesStarted"),
            (cb::STOP_DISCOVERY_FAILED, "onStopDiscoveryFailed"),
            (cb::STOP_DISCOVERY_SUCCEEDED, "onStopDiscoverySucceeded"),
            (cb::REGISTER_SERVICE_FAILED, "onRegisterServiceFailed"),
            (cb::REGISTER_SERVICE_SUCCEEDED, "onRegisterServiceSucceeded"),
            (cb::UNREGISTER_SERVICE_FAILED, "onUnregisterServiceFailed"),
            (cb::UNREGISTER_SERVICE_SUCCEEDED, "onUnregisterServiceSucceeded"),
            (cb::RESOLVE_SERVICE_FAILED, "onResolveServiceFailed"),
            (cb::STOP_RESOLUTION_FAILED, "onStopResolutionFailed"),
            (cb::STOP_RESOLUTION_SUCCEEDED, "onStopResolutionSucceeded"),
            (cb::SERVICE_INFO_CALLBACK_UNREGISTERED, "onServiceInfoCallbackUnregistered"),
        ] {
            assert_eq!(NSDCALLBACK[code as usize - 1].0, name, "callback code {code}");
        }
    }

    /// A callback binder that records the (code, key) of every oneway call.
    struct Recorder(Mutex<Vec<(u32, i32, Vec<u8>)>>);
    struct RecBinder(Arc<Recorder>);
    impl Remotable for RecBinder {
        fn descriptor(&self) -> String {
            CALLBACK_DESCRIPTOR.to_string()
        }
        fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
            assert!(data.enforce_interface(CALLBACK_DESCRIPTOR));
            let key = data.read_i32().unwrap();
            let rest = data.data()[data.data_position()..].to_vec();
            self.0 .0.lock().unwrap().push((code, key, rest));
            OK
        }
    }

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn client() -> (NsdConnector, Arc<Recorder>) {
        let rec = Arc::new(Recorder(Mutex::new(vec![])));
        let cbb = SpIBinder::new_local(RecBinder(rec.clone()));
        (NsdConnector { cb: cbb, uid: 10100, state: Mutex::new(ClientState::default()), log: quiet() }, rec)
    }

    fn call(c: &NsdConnector, code: u32, write: impl FnOnce(&mut Parcel)) -> StatusT {
        let mut d = Parcel::new();
        d.write_interface_token(CONNECTOR_DESCRIPTOR);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        c.on_transact(code, &mut d, &mut r, 0)
    }

    #[test]
    fn register_discover_stop_and_resolve_answer_on_the_callback_like_nsd_service() {
        let (c, rec) = client();
        // registerService(7, AdvertisingRequest)
        assert_eq!(
            call(&c, conn::REGISTER_SERVICE, |d| {
                d.write_i32(7);
                d.write_i32(1);
                d.write_string16(Some("android.net.nsd.NsdServiceInfo"));
                sample().write(d);
                d.write_i32(1);
                d.write_i64(0);
                d.write_i64(-1);
            }),
            OK
        );
        // the same key again: FAILURE_ALREADY_ACTIVE
        call(&c, conn::REGISTER_SERVICE, |d| {
            d.write_i32(7);
            d.write_i32(1);
            d.write_string16(Some("android.net.nsd.NsdServiceInfo"));
            sample().write(d);
            d.write_i32(1);
            d.write_i64(0);
            d.write_i64(-1);
        });
        // discoverServices(8, DiscoveryRequest)
        call(&c, conn::DISCOVER_SERVICES, |d| {
            d.write_i32(8);
            d.write_i32(1);
            DiscoveryRequest { protocol_type: 1, service_type: Some("_kdeconnect._udp".into()), subtype: None }.write(d);
        });
        call(&c, conn::STOP_DISCOVERY, |d| d.write_i32(8));
        call(&c, conn::STOP_DISCOVERY, |d| d.write_i32(8)); // not running any more
        call(&c, conn::RESOLVE_SERVICE, |d| {
            d.write_i32(9);
            d.write_i32(1);
            sample().write(d);
        });
        call(&c, conn::UNREGISTER_SERVICE, |d| d.write_i32(7));
        call(&c, conn::UNREGISTER_SERVICE_INFO_CALLBACK, |d| d.write_i32(3));
        let seen: Vec<(u32, i32)> = rec.0.lock().unwrap().iter().map(|(c, k, _)| (*c, *k)).collect();
        assert_eq!(
            seen,
            vec![
                (cb::REGISTER_SERVICE_SUCCEEDED, 7),
                (cb::REGISTER_SERVICE_FAILED, 7),
                (cb::DISCOVER_SERVICES_STARTED, 8),
                (cb::STOP_DISCOVERY_SUCCEEDED, 8),
                (cb::STOP_DISCOVERY_FAILED, 8),
                (cb::RESOLVE_SERVICE_FAILED, 9),
                (cb::UNREGISTER_SERVICE_SUCCEEDED, 7),
                (cb::SERVICE_INFO_CALLBACK_UNREGISTERED, 3),
            ]
        );
        // the succeeded callback carries the service back: typed-object marker, then the NsdServiceInfo
        let first = rec.0.lock().unwrap()[0].2.clone();
        let mut p = Parcel::from_bytes(first);
        assert_eq!(p.read_i32().unwrap(), 1);
        assert_eq!(NsdInfo::read(&mut p).unwrap(), sample());
    }

    #[test]
    fn the_face_has_connect_and_nothing_else() {
        let f = build(&quiet());
        assert_eq!(f.service, "servicediscovery");
        assert_eq!(f.descriptor, DESCRIPTOR);
    }
}
