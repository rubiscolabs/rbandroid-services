//! `rbsvc-net`: the networking system services as binder faces over the `rbnet` cores (docs/svc/net.md).
//!
//! * [`NetSystem`] owns the cores (ConnectivityService + VPN, policy, stats, wifi, ethernet, tethering), delivers
//!   their effects (callbacks to apps through `IMessenger`, policy listener events, netd operations through `Rbnetd`).
//! * [`handlers`] answers the AIDL methods by name; [`face::NetFace`] serves a table of them as a binder object.
//! * [`install`] builds everything and registers the services.
//! * [`host`]: the [`NetworkHost`] seam and the default `Eth0Host`.

pub mod args;
pub mod env;
pub mod face;
pub mod handlers;
pub mod host;
pub mod sys;
pub mod tables;

use std::sync::Arc;

use rbbinder::SpIBinder;

pub use env::{NetEnv, OpenEnv};
pub use host::{Eth0Host, NetworkHost, ProbeSettings, StaticHost};
pub use sys::{CbKind, DefaultNetwork, EffectSink, LogSink, NetOptions, NetSystem, RecordingSink, RecordingVpnPrompt, VpnConsentPrompt};

/// (service name, descriptor, rows) of the eight networking services.
pub const SERVICES: &[(&str, &str, &[tables::MethodRow])] = &[
    ("connectivity", "android.net.IConnectivityManager", tables::CONNECTIVITY),
    ("network_management", "android.os.INetworkManagementService", tables::NETWORK_MANAGEMENT),
    ("netpolicy", "android.net.INetworkPolicyManager", tables::NETPOLICY),
    ("netstats", "android.net.INetworkStatsService", tables::NETSTATS),
    ("wifi", "android.net.wifi.IWifiManager", tables::WIFI),
    ("ethernet", "android.net.IEthernetManager", tables::ETHERNET),
    ("tethering", "android.net.ITetheringConnector", tables::TETHERING),
    ("vpn_management", "android.net.IVpnManager", tables::VPN_MANAGEMENT),
];

/// The faces of `sys`, one binder per service, unimplemented methods answering `UnsupportedOperationException`.
pub fn faces(sys: &Arc<NetSystem>) -> Vec<(String, SpIBinder)> {
    let mut tables: std::collections::HashMap<&str, handlers::Table> = handlers::all(sys).into_iter().collect();
    SERVICES
        .iter()
        .map(|(name, desc, rows)| {
            let t = tables.remove(name).unwrap_or_default();
            (name.to_string(), SpIBinder::new_local(face::NetFace::new(name, desc, rows, t)))
        })
        .collect()
}

/// Builds the network system, starts it (Rbnetd, host polling, timer) and registers every face with `register`
/// (typically `|name, binder| sm::add_service(&cm, name, binder, ...)`). Returns the system for the integrator.
pub fn install(
    env: Arc<dyn NetEnv>,
    sink: Arc<dyn EffectSink>,
    host: Option<Box<dyn NetworkHost>>,
    opts: NetOptions,
    mut register: impl FnMut(&str, &SpIBinder) -> Result<(), String>,
) -> Result<Arc<NetSystem>, String> {
    let sys = NetSystem::new(env, sink, host, opts);
    sys.start();
    for (name, b) in faces(&sys) {
        register(&name, &b)?;
    }
    Ok(sys)
}
