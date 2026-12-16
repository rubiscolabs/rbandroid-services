//! Android 16 QPR2 wire layouts for the networking parcelables (docs/abi/android16/net.md): bit-exact
//! `writeToParcel` / `CREATOR` of the Connectivity module and framework classes `ConnectivityService`, `Vpn`, the
//! wifi/policy/stats faces exchange with apps, plus conversions from/to the `rbnet` core types (every wire type is a
//! newtype over the core type, `.0`).
pub mod caps;
pub mod job;
pub mod net;
pub mod state;
pub mod stats;
pub mod util;

pub use caps::{NetworkCapabilities, NetworkRequest, VpnTransportInfo};
pub use net::{IpPrefix, LinkAddress, LinkProperties, Network, NetworkInfo, ProxyInfo, RouteInfo, UidRange};
pub use state::{DhcpInfo, Message, NetworkState, NetworkStateSnapshot, VpnConfig, WifiInfo};
