//! The hand-written answers of the networking faces, per AIDL method name. Each handler gets the arguments (after the
//! interface token) and writes the reply (header included); `Err` becomes the binder exception.
//! Method lists follow docs/core/rbnet.md section 9.

use std::sync::Arc;

use rbabi_net::state::{DhcpInfo as WDhcp, WifiInfo as WWifi};
use rbabi_net::{self as w};
use rbbinder::{Parcel, SpIBinder, Status};
use rbnet::consts::*;
use rbnet::host::CallbackId;
use rbnet::HostNetwork as _H;

use crate::args::*;
use crate::sys::{CbKind, NetSystem};

pub type Handler = Box<dyn Fn(&mut Parcel, &mut Parcel) -> std::result::Result<(), Status> + Send + Sync>;
pub type Table = Vec<(&'static str, Handler)>;

fn h<F>(sys: &Arc<NetSystem>, f: F) -> Handler
where
    F: Fn(&Arc<NetSystem>, &mut Args, &mut Parcel) -> R<()> + Send + Sync + 'static,
{
    let sys = sys.clone();
    Box::new(move |d, r| f(&sys, &mut Args(d), r))
}

fn unsupported(sys: &Arc<NetSystem>, what: &'static str) -> Handler {
    h(sys, move |_, _, _| Err(Status::unsupported(what)))
}

const WIFI_STATE_ENABLED: i32 = 3;
const WIFI_AP_STATE_DISABLED: i32 = 11;
const TETHER_ERROR_UNSUPPORTED: i32 = 3;
const ERROR_UNSUPPORTED: i32 = -30;

fn ipv4_int(b: Option<[u8; 4]>) -> i32 {
    b.map(i32::from_le_bytes).unwrap_or(0)
}

// ================================================================================================================
// connectivity (IConnectivityManager)
// ================================================================================================================

pub fn connectivity(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("getActiveNetwork", |s, _, r| {
        let c = s.caller("");
        let n = s.with_core(|k, host| k.cs.get_active_network(host, &c)).map_err(ne)?;
        r_typed(r, n.map(w::Network).as_ref())
    });
    add!("getActiveNetworkForUid", |s, a, r| {
        let (uid, ig) = (a.i32()?, a.bool()?);
        let c = s.caller("");
        let n = s.with_core(|k, host| k.cs.get_active_network_for_uid(host, &c, uid, ig)).map_err(ne)?;
        r_typed(r, n.map(w::Network).as_ref())
    });
    add!("getActiveNetworkInfo", |s, _, r| {
        let c = s.caller("");
        let n = s.with_core(|k, host| k.cs.get_active_network_info(host, &c)).map_err(ne)?;
        r_typed(r, n.map(w::NetworkInfo).as_ref())
    });
    add!("getActiveNetworkInfoForUid", |s, a, r| {
        let (uid, ig) = (a.i32()?, a.bool()?);
        let c = s.caller("");
        let n = s.with_core(|k, host| k.cs.get_active_network_info_for_uid(host, &c, uid, ig)).map_err(ne)?;
        r_typed(r, n.map(w::NetworkInfo).as_ref())
    });
    add!("getNetworkInfo", |s, a, r| {
        let ty = a.i32()?;
        let c = s.caller("");
        let n = s.with_core(|k, host| k.cs.get_network_info(host, &c, ty)).map_err(ne)?;
        r_typed(r, n.map(w::NetworkInfo).as_ref())
    });
    add!("getNetworkInfoForUid", |s, a, r| {
        let net = a.network()?;
        let (uid, ig) = (a.i32()?, a.bool()?);
        let c = s.caller("");
        let Some(net) = net else { return r_typed::<w::NetworkInfo>(r, None) };
        let n = s.with_core(|k, host| k.cs.get_network_info_for_uid(host, &c, &net, uid, ig)).map_err(ne)?;
        r_typed(r, n.map(w::NetworkInfo).as_ref())
    });
    add!("getAllNetworkInfo", |s, _, r| {
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_all_network_info(host, &c)).map_err(ne)?;
        r_typed_list(r, &v.into_iter().map(w::NetworkInfo).collect::<Vec<_>>())
    });
    add!("getNetworkForType", |s, a, r| {
        let ty = a.i32()?;
        let n = s.with_core(|k, _| k.cs.get_network_for_type(ty));
        r_typed(r, n.map(w::Network).as_ref())
    });
    add!("getAllNetworks", |s, _, r| {
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_all_networks(host, &c)).map_err(ne)?;
        r_typed_list(r, &v.into_iter().map(w::Network).collect::<Vec<_>>())
    });
    add!("getDefaultNetworkCapabilitiesForUser", |s, a, r| {
        let user = a.i32()?;
        let pkg = a.str()?;
        let _tag = a.str()?; // callingAttributionTag
        let c = s.caller(&pkg);
        let v = s.with_core(|k, host| k.cs.get_default_network_capabilities_for_user(host, &c, user)).map_err(ne)?;
        r_typed_list(r, &v.into_iter().map(w::NetworkCapabilities).collect::<Vec<_>>())
    });
    add!("isNetworkSupported", |s, a, r| {
        let ty = a.i32()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.is_network_supported(host, &c, ty)).map_err(ne)?)
    });
    add!("getActiveLinkProperties", |s, _, r| {
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_active_link_properties(host, &c)).map_err(ne)?;
        r_typed(r, v.map(w::LinkProperties).as_ref())
    });
    add!("getLinkPropertiesForType", |s, a, r| {
        let ty = a.i32()?;
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_link_properties_for_type(host, &c, ty)).map_err(ne)?;
        r_typed(r, v.map(w::LinkProperties).as_ref())
    });
    add!("getLinkProperties", |s, a, r| {
        let n = a.network()?;
        let c = s.caller("");
        let Some(n) = n else { return r_typed::<w::LinkProperties>(r, None) };
        let v = s.with_core(|k, host| k.cs.get_link_properties(host, &c, &n)).map_err(ne)?;
        r_typed(r, v.map(w::LinkProperties).as_ref())
    });
    add!("getRedactedLinkPropertiesForPackage", |s, a, r| {
        let lp = a.lp()?;
        let _uid = a.i32()?;
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        let Some(lp) = lp else { return r_typed::<w::LinkProperties>(r, None) };
        let v = s.with_core(|k, host| k.cs.get_redacted_link_properties_for_package(host, &c, &lp)).map_err(ne)?;
        r_typed(r, Some(&w::LinkProperties(v)))
    });
    add!("getNetworkCapabilities", |s, a, r| {
        let n = a.network()?;
        let pkg = a.str()?;
        let _tag = a.str()?; // callingAttributionTag
        let c = s.caller(&pkg);
        let Some(n) = n else { return r_typed::<w::NetworkCapabilities>(r, None) };
        let v = s.with_core(|k, host| k.cs.get_network_capabilities(host, &c, &n)).map_err(ne)?;
        r_typed(r, v.map(w::NetworkCapabilities).as_ref())
    });
    add!("getRedactedNetworkCapabilitiesForPackage", |s, a, r| {
        let nc = a.nc()?;
        let _uid = a.i32()?;
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        let Some(nc) = nc else { return r_typed::<w::NetworkCapabilities>(r, None) };
        let v = s.with_core(|k, host| k.cs.get_redacted_network_capabilities_for_package(host, &c, &nc)).map_err(ne)?;
        r_typed(r, Some(&w::NetworkCapabilities(v)))
    });
    add!("getAllNetworkState", |s, _, r| {
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_all_network_state(host, &c)).map_err(ne)?;
        let v: Vec<w::NetworkState> = v
            .into_iter()
            .map(|n| w::NetworkState {
                network_info: Some(n.network_info),
                link_properties: Some(n.link_properties),
                network_capabilities: Some(n.network_capabilities),
                network: Some(n.network),
                subscriber_id: None,
                legacy_network_type: -1,
            })
            .collect();
        r_typed_list(r, &v)
    });
    add!("getAllNetworkStateSnapshots", |s, _, r| {
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_all_network_state(host, &c)).map_err(ne)?;
        let v: Vec<w::NetworkStateSnapshot> = v
            .into_iter()
            .map(|n| w::NetworkStateSnapshot {
                legacy_type: n.network_info.network_type,
                network: n.network,
                network_capabilities: n.network_capabilities,
                link_properties: n.link_properties,
                subscriber_id: None,
            })
            .collect();
        r_typed_list(r, &v)
    });
    add!("isActiveNetworkMetered", |s, _, r| {
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.is_active_network_metered(host, &c)).map_err(ne)?)
    });
    add!("requestRouteToHostAddress", |s, a, r| {
        let ty = a.i32()?;
        let addr = a.bytes()?;
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        r_bool(r, s.with_core(|k, host| k.cs.request_route_to_host_address(host, &c, ty, &addr)).map_err(ne)?)
    });
    add!("getLastTetherError", |s, a, r| {
        let i = a.str()?;
        r_i32(r, s.with_core(|k, _| k.cs.get_last_tether_error(&i)))
    });
    for n in ["getTetherableIfaces", "getTetheredIfaces", "getTetheringErroredIfaces", "getTetherableUsbRegexs", "getTetherableWifiRegexs"] {
        t.push((n, h(sys, |_, _, r| r_string_array(r, &[]))));
    }
    add!("reportNetworkConnectivity", |s, a, r| {
        let n = a.network()?;
        let ok = a.bool()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.report_network_connectivity(host, &c, n.as_ref(), ok)).map_err(ne)?;
        r_void(r)
    });
    add!("getGlobalProxy", |s, _, r| {
        let p = s.with_core(|k, _| k.cs.get_global_proxy());
        r_typed(r, p.map(w::ProxyInfo).as_ref())
    });
    add!("setGlobalProxy", |s, a, r| {
        let p = a.proxy()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_global_proxy(host, &c, p)).map_err(ne)?;
        r_void(r)
    });
    add!("getProxyForNetwork", |s, a, r| {
        let n = a.network()?;
        let c = s.caller("");
        let p = s.with_core(|k, _| k.cs.get_proxy_for_network(&c, n.as_ref()));
        r_typed(r, p.map(w::ProxyInfo).as_ref())
    });
    add!("setRequireVpnForUids", |s, a, r| {
        let req = a.bool()?;
        let ranges = a.uid_ranges()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_require_vpn_for_uids(host, &c, req, &ranges)).map_err(ne)?;
        r_void(r)
    });
    add!("requestBandwidthUpdate", |s, a, r| {
        let n = a.network()?;
        let c = s.caller("");
        let Some(n) = n else { return r_bool(r, false) };
        r_bool(r, s.with_core(|k, host| k.cs.request_bandwidth_update(host, &c, &n)).map_err(ne)?)
    });
    add!("registerNetworkProvider", |s, a, r| {
        let _m = a.messenger()?;
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.cs.register_network_provider(host, &c)).map_err(ne)?)
    });
    add!("requestNetwork", |s, a, r| {
        let as_uid = a.i32()?;
        let caps = a.nc()?;
        let req_type = a.i32()?;
        // `registerDefaultNetworkCallback` (TRACK_DEFAULT) and TRACK_SYSTEM_DEFAULT send NO capabilities (the core copies the default
        // request's): the null reached the stub's NPE and killed every app that watches the default network (F-Droid's NetworkMonitor)
        let caps = match caps {
            Some(c) => c,
            None if matches!(rbnet::caps::RequestType::from_ordinal(req_type), Some(rbnet::caps::RequestType::TrackDefault | rbnet::caps::RequestType::TrackSystemDefault)) => {
                rbnet::caps::NetworkCapabilities::new()
            }
            None => return Err(Status::null_pointer("networkCapabilities").into()),
        };
        let messenger = a.messenger()?.ok_or_else(|| Status::null_pointer("messenger"))?;
        let timeout = a.i32()?;
        let token = a.binder()?;
        let legacy = a.i32()?;
        let flags = a.i32()?;
        let pkg = a.str()?;
        let _tag = a.string()?;
        let declared = a.i32()?;
        let c = s.caller(&pkg);
        let id = s.register_callback(CbKind::Network, messenger, token.as_ref());
        match s.with_core(|k, host| k.cs.request_network(host, &c, as_uid, caps, req_type, id, timeout, legacy, flags, declared)) {
            Ok(req) => {
                s.attach_request(id, req.request_id);
                r_typed(r, Some(&w::NetworkRequest(req)))
            }
            Err(e) => {
                s.drop_callback(id);
                Err(ne(e))
            }
        }
    });
    add!("listenForNetwork", |s, a, r| {
        let caps = a.nc()?.ok_or_else(|| Status::null_pointer("networkCapabilities"))?;
        let messenger = a.messenger()?.ok_or_else(|| Status::null_pointer("messenger"))?;
        let token = a.binder()?;
        let flags = a.i32()?;
        let pkg = a.str()?;
        let _tag = a.string()?;
        let declared = a.i32()?;
        let c = s.caller(&pkg);
        let id = s.register_callback(CbKind::Network, messenger, token.as_ref());
        match s.with_core(|k, host| k.cs.listen_for_network(host, &c, caps, id, flags, declared)) {
            Ok(req) => {
                s.attach_request(id, req.request_id);
                r_typed(r, Some(&w::NetworkRequest(req)))
            }
            Err(e) => {
                s.drop_callback(id);
                Err(ne(e))
            }
        }
    });
    add!("releaseNetworkRequest", |s, a, r| {
        let req = a.request()?.ok_or_else(|| Status::null_pointer("networkRequest"))?;
        let uid = s.caller("").uid;
        s.with_core(|k, _| k.cs.release_network_request(uid, &req));
        s.detach_request(req.request_id);
        r_void(r)
    });
    add!("shouldAvoidBadWifi", |s, _, r| r_bool(r, s.with_core(|k, _| k.cs.should_avoid_bad_wifi())));
    add!("getMultipathPreference", |s, a, r| {
        let n = a.network()?.unwrap_or(rbnet::model::Network::new(0));
        r_i32(r, s.with_core(|k, _| k.cs.get_multipath_preference(&n)))
    });
    add!("getDefaultRequest", |s, _, r| {
        let q = s.with_core(|k, _| k.cs.get_default_request());
        r_typed(r, Some(&w::NetworkRequest(q)))
    });
    add!("getRestoreDefaultNetworkDelay", |s, a, r| {
        let ty = a.i32()?;
        r_i32(r, s.with_core(|k, _| k.cs.get_restore_default_network_delay(ty)))
    });
    add!("getSupportedKeepalives", |s, _, r| {
        let v = s.with_core(|k, _| k.cs.get_supported_keepalives());
        r_ints(r, &v)
    });
    add!("getCaptivePortalServerUrl", |_, _, r| r_string(r, Some(rbnet::queries::CAPTIVE_PORTAL_HTTP_URL)));
    add!("getConnectionOwnerUid", |s, _, r| r_i32(r, s.with_core(|k, _| k.cs.get_connection_owner_uid())));
    add!("isDefaultNetworkActive", |s, _, r| r_bool(r, s.with_core(|k, _| k.cs.is_default_network_active())));
    add!("getEnabledConnectivityManagerFeatures", |s, _, r| r_i64(r, s.with_core(|k, _| k.cs.get_enabled_connectivity_manager_features())));
    add!("getRestrictBackgroundStatusByCaller", |s, _, r| {
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.policy.get_restrict_background_by_caller(host, &c)).map_err(ne)?)
    });
    // keepalives: the callback gets ERROR_UNSUPPORTED
    for n in ["startNattKeepalive", "startNattKeepaliveWithFd", "startTcpKeepalive"] {
        t.push((
            n,
            Box::new(|d, r| {
                if let Some(cb) = last_binder(d) {
                    keepalive_error(&cb, ERROR_UNSUPPORTED);
                }
                r_void(r)
            }),
        ));
    }
    add!("setUidFirewallRule", |s, a, r| {
        let (chain, uid, rule) = (a.i32()?, a.i32()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_uid_firewall_rule(host, &c, chain, uid, rule)).map_err(ne)?;
        r_void(r)
    });
    add!("getUidFirewallRule", |s, a, r| {
        let (chain, uid) = (a.i32()?, a.i32()?);
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.cs.get_uid_firewall_rule(host, &c, chain, uid)).map_err(ne)?)
    });
    add!("setFirewallChainEnabled", |s, a, r| {
        let (chain, en) = (a.i32()?, a.bool()?);
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_firewall_chain_enabled(host, &c, chain, en)).map_err(ne)?;
        r_void(r)
    });
    add!("getFirewallChainEnabled", |s, a, r| {
        let chain = a.i32()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.get_firewall_chain_enabled(host, &c, chain)).map_err(ne)?)
    });
    add!("replaceFirewallChain", |s, a, r| {
        let chain = a.i32()?;
        let uids = a.ints()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.replace_firewall_chain(host, &c, chain, &uids)).map_err(ne)?;
        r_void(r)
    });
    add!("setDataSaverEnabled", |s, a, r| {
        let en = a.bool()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_data_saver_enabled(host, &c, en)).map_err(ne)?;
        r_void(r)
    });
    add!("setVpnNetworkPreference", |s, a, r| {
        let session = a.str()?;
        let ranges = a.uid_ranges()?;
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_vpn_network_preference(host, &c, &session, &ranges)).map_err(ne)?;
        r_void(r)
    });
    // not implemented (docs/core/rbnet.md section 9)
    for n in [
        "registerNetworkAgent",
        "pendingRequestForNetwork",
        "releasePendingNetworkRequest",
        "pendingListenForNetwork",
        "offerNetwork",
        "unofferNetwork",
        "setOemNetworkPreference",
        "setProfileNetworkPreferences",
        "startOrGetTestNetworkService",
    ] {
        t.push((n, unsupported(sys, "not supported by the Rubisco ConnectivityService")));
    }
    t
}

// ================================================================================================================
// vpn_management (IVpnManager)
// ================================================================================================================

pub fn vpn(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("prepareVpn", |s, a, r| {
        let (old, new, user) = (a.string()?, a.string()?, a.i32()?);
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.prepare_vpn(host, &c, old.as_deref(), new.as_deref(), user)).map_err(ne)?)
    });
    add!("setVpnPackageAuthorization", |s, a, r| {
        let (pkg, user, ty) = (a.str()?, a.i32()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| k.cs.set_vpn_package_authorization(host, &c, &pkg, user, ty)).map_err(ne)?;
        r_void(r)
    });
    add!("establishVpn", |s, a, r| {
        let cfg = a.typed::<w::VpnConfig>()?.ok_or_else(|| Status::null_pointer("config"))?;
        let c = s.caller("");
        let (class, session) = (cfg.0.user.clone(), cfg.0.session.clone());
        let res = s.with_core(|k, host| k.cs.establish_vpn(host, &c, cfg.0));
        // an app's `establish()` that fails is otherwise silent (a null fd or an exception the app swallows): say why
        match &res {
            Ok(None) => (s.log)(&format!("establishVpn {class} (session {session:?}) from uid {}: refused (not prepared by this uid, or consent revoked): null fd", c.uid)),
            Err(e) => (s.log)(&format!("establishVpn {class} (session {session:?}) from uid {}: {e:?}", c.uid)),
            Ok(Some(_)) => {}
        }
        let h = res.map_err(ne)?;
        r.write_no_exception();
        match h {
            None => rbaidl::rt::write_pfd(r, None).map_err(st)?,
            Some(h) => {
                let (name, fd) = (h.name, h.fd);
                (s.log)(&format!("establishVpn: {name} for uid {}", c.uid));
                rbaidl::rt::write_pfd(r, Some(&fd)).map_err(st)?;
            }
        }
        Ok(())
    });
    add!("addVpnAddress", |s, a, r| {
        let (addr, len) = (a.str()?, a.i32()?);
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.add_vpn_address(&c, &addr, len as u8)))
    });
    add!("removeVpnAddress", |s, a, r| {
        let (addr, len) = (a.str()?, a.i32()?);
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.remove_vpn_address(&c, &addr, len as u8)))
    });
    add!("setUnderlyingNetworksForVpn", |s, a, r| {
        let nets = a.networks()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.set_underlying_networks_for_vpn(&c, nets)))
    });
    add!("getVpnConfig", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_vpn_config(host, &c, user)).map_err(ne)?;
        r_typed(r, v.map(w::VpnConfig).as_ref())
    });
    add!("isAlwaysOnVpnPackageSupported", |s, a, r| {
        let (user, pkg) = (a.i32()?, a.string()?);
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.is_always_on_vpn_package_supported(host, &c, user, pkg.as_deref())).map_err(ne)?)
    });
    add!("setAlwaysOnVpnPackage", |s, a, r| {
        let (user, pkg, lockdown) = (a.i32()?, a.string()?, a.bool()?);
        let allow = a.strings()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.set_always_on_vpn_package(host, &c, user, pkg.as_deref(), lockdown, allow)).map_err(ne)?)
    });
    add!("getAlwaysOnVpnPackage", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_always_on_vpn_package(host, &c, user)).map_err(ne)?;
        r_string(r, v.as_deref())
    });
    add!("isVpnLockdownEnabled", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.is_vpn_lockdown_enabled(host, &c, user)).map_err(ne)?)
    });
    add!("getVpnLockdownAllowlist", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_vpn_lockdown_allowlist(host, &c, user)).map_err(ne)?;
        r.write_no_exception();
        rbabi_net::util::write_string_list(r, v.as_deref());
        Ok(())
    });
    add!("isCallerCurrentAlwaysOnVpnApp", |s, _, r| {
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.is_caller_current_always_on_vpn_app(&c)))
    });
    add!("isCallerCurrentAlwaysOnVpnLockdownApp", |s, _, r| {
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.is_caller_current_always_on_vpn_lockdown_app(&c)))
    });
    add!("setAppExclusionList", |s, a, r| {
        let (user, pkg) = (a.i32()?, a.str()?);
        let list = a.strings()?.unwrap_or_default();
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.cs.set_app_exclusion_list(host, &c, user, &pkg, list)).map_err(ne)?)
    });
    add!("getAppExclusionList", |s, a, r| {
        let (user, pkg) = (a.i32()?, a.str()?);
        let c = s.caller("");
        let v = s.with_core(|k, host| k.cs.get_app_exclusion_list(host, &c, user, &pkg)).map_err(ne)?;
        r.write_no_exception();
        rbabi_net::util::write_string_list(r, Some(&v));
        Ok(())
    });
    // `getLegacyVpnInfo(userId)`: null while no legacy (platform profile) VPN runs; Rubisco has none (`startLegacyVpn` is refused)
    add!("getLegacyVpnInfo", |_, a, r| {
        let _user = a.i32()?;
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    });
    // `updateLockdownVpn()`: the legacy lockdown profile in the keystore; none can be set, so nothing to start
    add!("updateLockdownVpn", |_, _, r| r_bool(r, false));
    add!("putIntoVpnProfileStore", |s, a, r| {
        let (name, blob) = (a.str()?, a.bytes()?);
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.profile_store_put(&c, &name, &blob)))
    });
    add!("getFromVpnProfileStore", |s, a, r| {
        let name = a.str()?;
        let c = s.caller("");
        let v = s.with_core(|k, _| k.cs.profile_store_get(&c, &name));
        r.write_no_exception();
        r.write_byte_array(v.as_deref());
        Ok(())
    });
    add!("removeFromVpnProfileStore", |s, a, r| {
        let name = a.str()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, _| k.cs.profile_store_remove(&c, &name)))
    });
    add!("listFromVpnProfileStore", |s, a, r| {
        let prefix = a.str()?;
        let c = s.caller("");
        let v = s.with_core(|k, _| k.cs.profile_store_list(&c, &prefix));
        r_string_array(r, &v)
    });
    // platform VPN profiles (IKEv2/IPsec through `VpnManager.provisionVpnProfile`) are not implemented: provisioning says no
    add!("provisionVpnProfile", |_, _, r| r_bool(r, false));
    for n in ["startVpnProfile", "startLegacyVpn"] {
        t.push((n, unsupported(sys, "platform VPN profiles are not supported")));
    }
    t
}

fn st(c: rbbinder::StatusT) -> Status {
    Status::from(c)
}

// ================================================================================================================
// netpolicy (INetworkPolicyManager)
// ================================================================================================================

pub fn netpolicy(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("setUidPolicy", |s, a, r| {
        let (uid, p) = (a.i32()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| -> rbnet::NetResult<()> {
            k.policy.set_uid_policy(host, &c, uid, p)?;
            k.policy.sync_blocked_reasons(&mut k.cs, &[uid]);
            Ok(())
        })
        .map_err(ne)?;
        r_void(r)
    });
    add!("addUidPolicy", |s, a, r| {
        let (uid, p) = (a.i32()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| -> rbnet::NetResult<()> {
            k.policy.add_uid_policy(host, &c, uid, p)?;
            k.policy.sync_blocked_reasons(&mut k.cs, &[uid]);
            Ok(())
        })
        .map_err(ne)?;
        r_void(r)
    });
    add!("removeUidPolicy", |s, a, r| {
        let (uid, p) = (a.i32()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| -> rbnet::NetResult<()> {
            k.policy.remove_uid_policy(host, &c, uid, p)?;
            k.policy.sync_blocked_reasons(&mut k.cs, &[uid]);
            Ok(())
        })
        .map_err(ne)?;
        r_void(r)
    });
    add!("getUidPolicy", |s, a, r| {
        let uid = a.i32()?;
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.policy.get_uid_policy(host, &c, uid)).map_err(ne)?)
    });
    add!("getUidsWithPolicy", |s, a, r| {
        let p = a.i32()?;
        let c = s.caller("");
        r_ints(r, &s.with_core(|k, host| k.policy.get_uids_with_policy(host, &c, p)).map_err(ne)?)
    });
    add!("registerListener", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let c = s.caller("");
        let id: CallbackId = s.register_callback(CbKind::Policy, l, None);
        if let Err(e) = s.with_core(|k, host| k.policy.register_listener(host, &c, id)) {
            s.drop_callback(id);
            return Err(ne(e));
        }
        r_void(r)
    });
    add!("unregisterListener", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        if let Some(id) = s.find_callback(CbKind::Policy, &l) {
            s.with_core(|k, _| k.policy.unregister_listener(id));
            s.drop_callback(id);
        }
        r_void(r)
    });
    add!("setRestrictBackground", |s, a, r| {
        let on = a.bool()?;
        let c = s.caller("");
        s.with_core(|k, host| k.policy.set_restrict_background(host, &c, on)).map_err(ne)?;
        r_void(r)
    });
    add!("getRestrictBackground", |s, _, r| {
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.policy.get_restrict_background(host, &c)).map_err(ne)?)
    });
    add!("getRestrictBackgroundByCaller", |s, _, r| {
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.policy.get_restrict_background_by_caller(host, &c)).map_err(ne)?)
    });
    add!("getRestrictBackgroundStatus", |s, a, r| {
        let uid = a.i32()?;
        let c = s.caller("");
        r_i32(r, s.with_core(|k, host| k.policy.get_restrict_background_status(host, &c, uid)).map_err(ne)?)
    });
    add!("getMultipathPreference", |s, a, r| {
        let n = a.network()?.unwrap_or(rbnet::model::Network::new(0));
        r_i32(r, s.with_core(|k, _| k.policy.get_multipath_preference(&n)))
    });
    add!("setWifiMeteredOverride", |s, a, r| {
        let (id, v) = (a.str()?, a.i32()?);
        let c = s.caller("");
        s.with_core(|k, host| k.policy.set_wifi_metered_override(host, &c, &id, v)).map_err(ne)?;
        r_void(r)
    });
    add!("isUidNetworkingBlocked", |s, a, r| {
        let (uid, metered) = (a.i32()?, a.bool()?);
        r_bool(r, s.with_core(|k, _| k.policy.is_uid_networking_blocked(uid, metered)))
    });
    add!("isUidRestrictedOnMeteredNetworks", |s, a, r| {
        let uid = a.i32()?;
        let c = s.caller("");
        r_bool(r, s.with_core(|k, host| k.policy.is_uid_restricted_on_metered_networks(host, &c, uid)).map_err(ne)?)
    });
    for n in ["getNetworkPolicies", "getSubscriptionPlans"] {
        t.push((n, h(sys, |_, _, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        })));
    }
    t
}

// ================================================================================================================
// netstats (INetworkStatsService): the zero-valued answers that need no NetworkStats parcel
// ================================================================================================================

pub fn netstats(sys: &Arc<NetSystem>) -> Table {
    use rbabi_net::stats::*;
    let mut t: Table = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    fn snap(s: rbnet::policy::NetworkStatsSnapshot) -> NetworkStats {
        NetworkStats {
            elapsed_realtime: s.elapsed_realtime_ms,
            rows: s
                .entries
                .into_iter()
                .map(|e| StatsRow { iface: e.iface, uid: e.uid, set: e.set, tag: e.tag, rx_bytes: e.rx_bytes, rx_packets: e.rx_packets, tx_bytes: e.tx_bytes, tx_packets: e.tx_packets, operations: e.operations })
                .collect(),
        }
    }
    add!("getMobileIfaces", |_, _, r| r_string_array(r, &[]));
    for n in ["openSession", "openSessionForUsageStats"] {
        t.push((n, h(sys, |s, _, r| {
            let id = s.with_core(|k, _| k.stats.open_session());
            let b = SpIBinder::new_local(StatsSession { sys: Arc::downgrade(s), id });
            r.write_no_exception();
            r.write_strong_binder(Some(&b));
            Ok(())
        })));
    }
    add!("getDataLayerSnapshotForUid", |s, a, r| {
        let uid = a.i32()?;
        let now = s.now_ms() as i64;
        let v = s.with_core(|k, _| k.stats.get_data_layer_snapshot_for_uid(uid, now));
        r_typed(r, Some(&snap(v)))
    });
    add!("getUidStatsForTransport", |s, a, r| {
        let tr = a.i32()?;
        let v = s.with_core(|k, _| k.stats.get_uid_stats_for_transport(tr));
        r_typed(r, Some(&snap(v)))
    });
    for n in ["getUidStats", "getIfaceStats", "getTotalStats"] {
        t.push((n, h(sys, |s, _, r| {
            let v = s.with_core(|k, _| k.stats.get_stats_result());
            r_typed(r, Some(&StatsResult { rx_bytes: v.rx_bytes, rx_packets: v.rx_packets, tx_bytes: v.tx_bytes, tx_packets: v.tx_packets }))
        })));
    }
    add!("registerUsageCallback", |s, a, r| {
        let _pkg = a.str()?;
        let req = a.typed::<DataUsageRequest>()?.ok_or_else(|| Status::null_pointer("request"))?;
        let _cb = a.binder()?;
        let id = s.with_core(|k, _| k.stats.register_usage_callback());
        r_typed(r, Some(&DataUsageRequest { request_id: id, ..req }))
    });
    add!("registerNetworkStatsProvider", |s, _, r| {
        let _ = s;
        // INetworkStatsProviderCallback: all methods oneway, accepted
        let cb = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "android.net.netstats.provider.INetworkStatsProviderCallback".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        r.write_no_exception();
        r.write_strong_binder(Some(&cb));
        Ok(())
    });
    add!("getRateLimitCacheConfig", |_, _, r| r_typed(r, Some(&TrafficStatsRateLimitCacheConfig::default())));
    t
}

/// `INetworkStatsSession`: every query is empty (codes in declaration order).
struct StatsSession {
    sys: std::sync::Weak<NetSystem>,
    id: u32,
}

impl rbbinder::Remotable for StatsSession {
    fn descriptor(&self) -> String {
        "android.net.INetworkStatsSession".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        use rbabi_net::stats::*;
        let oneway = flags & rbbinder::FLAG_ONEWAY != 0;
        if !data.enforce_interface("android.net.INetworkStatsSession") {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        reply.write_no_exception();
        match code {
            1 | 2 | 5 | 6 => rbbinder::parcelable::write_typed_object(reply, Some(&NetworkStats::default())),
            3 | 4 | 7 | 8 => rbbinder::parcelable::write_typed_object(reply, Some(&NetworkStatsHistory { bucket_duration: 3_600_000 })),
            9 => reply.write_i32_array(Some(&[])),
            10 => {
                if let Some(s) = self.sys.upgrade() {
                    let id = self.id;
                    s.with_core(|k, _| k.stats.close_session(id));
                }
            }
            _ => return rbbinder::status::UNKNOWN_TRANSACTION,
        }
        rbbinder::status::OK
    }
}

// ================================================================================================================
// wifi (IWifiManager)
// ================================================================================================================

pub fn wifi(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("getWifiEnabledState", |_, _, r| r_i32(r, WIFI_STATE_ENABLED));
    add!("getWifiApEnabledState", |_, _, r| r_i32(r, WIFI_AP_STATE_DISABLED));
    add!("getConnectionInfo", |s, a, r| {
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        let info = s.with_core(|k, host| k.wifi.get_connection_info(host, &c, &k.cs)).map_err(ne)?;
        let ip = (info.ip_address != 0).then(|| info.ip_address.to_le_bytes());
        let mut wi = WWifi::disconnected();
        wi.network_id = info.network_id;
        wi.rssi = info.rssi;
        wi.link_speed = info.link_speed_mbps;
        wi.frequency = info.frequency_mhz;
        wi.ip_address = ip;
        wi.bssid = Some(info.bssid);
        wi.mac_address = info.mac_address;
        wi.supplicant_state = info.supplicant_state.to_string();
        r_typed(r, Some(&wi))
    });
    add!("getDhcpInfo", |s, a, r| {
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        let d = s.with_core(|k, host| k.wifi.get_dhcp_info(host, &c, &k.cs)).map_err(ne)?;
        r_typed(
            r,
            Some(&WDhcp { ip_address: d.ip_address, gateway: d.gateway, netmask: d.netmask, dns1: d.dns1, dns2: d.dns2, server_address: d.server_address, lease_duration: d.lease_duration }),
        )
    });
    add!("startScan", |s, a, r| {
        let pkg = a.str()?;
        let c = s.caller(&pkg);
        r_bool(r, s.with_core(|k, host| k.wifi.start_scan(host, &c)).map_err(ne)?)
    });
    for n in ["getScanResults", "getConfiguredNetworks", "getPrivilegedConfiguredNetworks"] {
        t.push((n, h(sys, |_, _, r| r_empty_slice(r))));
    }
    add!("calculateSignalLevel", |s, a, r| {
        let rssi = a.i32()?;
        r_i32(r, s.with_core(|k, _| k.wifi.calculate_signal_level(rssi)))
    });
    add!("acquireWifiLock", |s, _, r| r_bool(r, s.with_core(|k, _| k.wifi.acquire_wifi_lock())));
    add!("releaseWifiLock", |s, _, r| r_bool(r, s.with_core(|k, _| k.wifi.release_wifi_lock())));
    add!("acquireMulticastLock", |s, _, r| {
        s.with_core(|k, _| k.wifi.acquire_multicast_lock());
        r_void(r)
    });
    add!("releaseMulticastLock", |s, _, r| {
        s.with_core(|k, _| k.wifi.release_multicast_lock());
        r_void(r)
    });
    add!("isMulticastEnabled", |s, _, r| r_bool(r, s.with_core(|k, _| k.wifi.is_multicast_enabled())));
    add!("getCurrentNetwork", |s, _, r| {
        let n = s.with_core(|k, _| if k.cs.default_is_wifi() { k.cs.default_net_id().map(rbnet::model::Network::new) } else { None });
        r_typed(r, n.map(w::Network).as_ref())
    });
    add!("setWifiEnabled", |s, _, r| {
        let _ = s;
        r_bool(r, false)
    });
    t
}

// ================================================================================================================
// ethernet (IEthernetManager) and tethering (ITetheringConnector)
// ================================================================================================================

pub fn ethernet(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    t.push(("getAvailableInterfaces", h(sys, |s, _, r| {
        let v = s.with_core(|k, _| k.eth.get_available_interfaces(&k.cs));
        r_string_array(r, &v)
    })));
    t.push(("getInterfaceList", h(sys, |s, _, r| {
        let v = s.with_core(|k, _| k.eth.get_available_interfaces(&k.cs));
        r_strings(r, &v)
    })));
    t.push(("isAvailable", h(sys, |s, a, r| {
        let i = a.str()?;
        r_bool(r, s.with_core(|k, _| k.eth.is_available(&k.cs, &i)))
    })));
    for n in ["setConfiguration", "updateConfiguration", "enableInterface", "disableInterface", "setEthernetEnabled", "requestTetheredInterface"] {
        t.push((n, unsupported(sys, "Ethernet is managed by the Rubisco host")));
    }
    t
}

pub fn tethering(sys: &Arc<NetSystem>) -> Table {
    let mut t: Table = Vec::new();
    for n in ["tether", "untether", "setUsbTethering", "startTethering", "stopTethering", "stopTetheringRequest", "isTetheringSupported", "stopAllTethering", "setPreferTestNetworks"] {
        t.push((n, Box::new(|d, _r| {
            if let Some(cb) = last_binder(d) {
                int_result(&cb, TETHER_ERROR_UNSUPPORTED);
            }
            Ok(())
        })));
    }
    t.push(("requestLatestTetheringEntitlementResult", Box::new(|d, _r| {
        if let Some(cb) = last_binder(d) {
            result_receiver_send(&cb, TETHER_ERROR_UNSUPPORTED);
        }
        Ok(())
    })));
    let _ = sys;
    t
}

/// All handler tables by service name.
pub fn all(sys: &Arc<NetSystem>) -> Vec<(&'static str, Table)> {
    vec![
        ("connectivity", connectivity(sys)),
        ("vpn_management", vpn(sys)),
        ("netpolicy", netpolicy(sys)),
        ("netstats", netstats(sys)),
        ("wifi", wifi(sys)),
        ("ethernet", ethernet(sys)),
        ("tethering", tethering(sys)),
    ]
}

#[allow(dead_code)]
fn _silence(_: Option<_H>) {
    let _ = (ipv4_int(None), PERM_INTERNET);
}
