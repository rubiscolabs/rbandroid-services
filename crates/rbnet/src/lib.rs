//! `rbnet`: the networking-facing system services of Rubisco's `system_server` replacement.
//!
//! Functional cores (no binder, no threads, no clock, effects returned as data):
//! * [`cs`] + [`queries`]: `ConnectivityService` (networks, requests, callbacks, default network,
//!   legacy `NetworkInfo`, `CONNECTIVITY_ACTION`),
//! * [`vpn`]: `VpnService` support (`prepareVpn`, consent, `establishVpn`, always-on/lockdown),
//! * [`policy`]: `INetworkPolicyManager`, `INetworkStatsService`, `IWifiManager`/`IEthernetManager`/
//!   `ITetheringConnector` answers,
//! * [`netd`]: the netd network table + `ip rule` planner, [`rtnl`]: rtnetlink encoder/client,
//!   [`tun`]: the tun device, [`fwmarkd`] + [`dnsproxyd`] + [`dns`]: the `libnetd_client` server side
//!   (`rbnetd`).
//!
//! See `docs/core/rbnet.md` for the design and what is not implemented.

pub mod caps;
pub mod consts;
pub mod cs;
pub mod dns;
pub mod dnsproxyd;
pub mod fwmarkd;
pub mod host;
pub mod link;
pub mod model;
pub mod netd;
pub mod policy;
pub mod probe;
pub mod queries;
pub mod rbnetd;
pub mod rtnl;
pub mod score;
pub mod testing;
pub mod tun;
pub mod vpn;

pub use cs::{ConnectivityService, HostNetwork};
pub use host::{CallbackEvent, CallbackId, Caller, Effect, Host, NetError, NetResult, NetdOp};
