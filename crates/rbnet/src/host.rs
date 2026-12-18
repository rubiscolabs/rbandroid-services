//! The seam to the rest of the system: [`Host`] (synchronous queries), the [`Effect`]s the
//! services emit, and the error/caller types shared by all the services in this crate.

use std::net::IpAddr;

use crate::caps::{NetworkCapabilities, NetworkRequest};
use crate::link::{LinkProperties, NetworkInfo};
use crate::model::{IpPrefix, Network, UidRange};

/// Who is calling (Binder.getCallingUid/Pid and the package the app passed in).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
    pub package: String,
}

impl Caller {
    pub fn new(uid: i32, pid: i32, package: &str) -> Caller {
        Caller { uid, pid, package: package.to_string() }
    }
    /// `UserHandle.getUserId(uid)`.
    pub fn user_id(&self) -> i32 {
        self.uid / crate::consts::PER_USER_RANGE
    }
}

/// The Java exceptions the services throw, as the binder status exception they map to
/// (`Status::exception_code`: EX_SECURITY = -1, EX_ILLEGAL_ARGUMENT = -3, EX_ILLEGAL_STATE = -5,
/// EX_UNSUPPORTED_OPERATION = -7, EX_SERVICE_SPECIFIC = -8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    Security(String),
    IllegalArgument(String),
    IllegalState(String),
    UnsupportedOperation(String),
    /// `ServiceSpecificException(code)`, e.g. `ConnectivityManager.Errors.TOO_MANY_REQUESTS` = 1.
    ServiceSpecific(i32),
}

impl NetError {
    pub fn exception_code(&self) -> i32 {
        match self {
            NetError::Security(_) => -1,
            NetError::IllegalArgument(_) => -3,
            NetError::IllegalState(_) => -5,
            NetError::UnsupportedOperation(_) => -7,
            NetError::ServiceSpecific(_) => -8,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            NetError::Security(m)
            | NetError::IllegalArgument(m)
            | NetError::IllegalState(m)
            | NetError::UnsupportedOperation(m) => m,
            NetError::ServiceSpecific(_) => "",
        }
    }
}

pub type NetResult<T> = Result<T, NetError>;

/// What the services need to know about the rest of the system.
pub trait Host {
    /// `Context.checkPermission(permission, pid, uid) == PERMISSION_GRANTED`
    /// (the Host also implements the "uid 0 / system uid has everything" rule).
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool;
    /// `PackageManager.getPackageUidAsUser`; `None` = no such package for that user.
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32>;
    /// `AppOpsManager.checkPackage(uid, package)`: does the package belong to the uid?
    fn uid_has_package(&self, uid: i32, package: &str) -> bool;
    /// `PackageManager.resolveService(Intent(VpnService action).setClassName(package, class))`:
    /// `None` = not found, `Some(permission)` = the permission the service declares (needs to be
    /// `android.permission.BIND_VPN_SERVICE`).
    fn vpn_service_permission(&self, package: &str, class: &str, user_id: i32) -> Option<String>;
    /// `doesPackageTargetAtLeastQ`.
    fn targets_at_least_q(&self, package: &str) -> bool;
}

/// Identifies the app side of a callback registration (the adapter keeps the `Messenger`/`IBinder`
/// it received and maps it to this id; it also uses the binder's death to call
/// `release_network_request`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallbackId(pub u64);

/// What a `Messenger.send(Message)` to the app's `ConnectivityManager.CallbackHandler` carries
/// (see `ConnectivityService.callCallbackForRequest`): `what` = [`CallbackEvent::code`],
/// `arg1` = [`CallbackEvent::arg1`], bundle = the NetworkRequest, the Network, and the
/// parcelables named per variant.
#[derive(Debug, Clone, PartialEq)]
pub enum CallbackEvent {
    /// CALLBACK_AVAILABLE: bundle has NetworkCapabilities, LinkProperties, LocalNetworkInfo(null);
    /// `arg1` = blocked reasons. The app side turns this into
    /// `onAvailable(network, nc, lp, blocked)` = onAvailable, [onNetworkSuspended],
    /// onCapabilitiesChanged, onLinkPropertiesChanged, onBlockedStatusChanged.
    Available { network: Network, caps: NetworkCapabilities, link_properties: LinkProperties, blocked: i32 },
    /// CALLBACK_LOSING: `arg1` = max ms to live.
    Losing { network: Network, max_ms_to_live: i32 },
    /// CALLBACK_LOST.
    Lost { network: Network },
    /// CALLBACK_UNAVAIL (no network in the bundle).
    Unavailable,
    /// CALLBACK_CAP_CHANGED.
    CapabilitiesChanged { network: Network, caps: NetworkCapabilities },
    /// CALLBACK_IP_CHANGED.
    LinkPropertiesChanged { network: Network, link_properties: LinkProperties },
    /// CALLBACK_SUSPENDED / CALLBACK_RESUMED.
    Suspended { network: Network },
    Resumed { network: Network },
    /// CALLBACK_BLK_CHANGED: `arg1` = blocked reasons.
    BlockedStatusChanged { network: Network, blocked: i32 },
}

impl CallbackEvent {
    pub fn code(&self) -> i32 {
        use crate::consts::*;
        match self {
            CallbackEvent::Available { .. } => CALLBACK_AVAILABLE,
            CallbackEvent::Losing { .. } => CALLBACK_LOSING,
            CallbackEvent::Lost { .. } => CALLBACK_LOST,
            CallbackEvent::Unavailable => CALLBACK_UNAVAIL,
            CallbackEvent::CapabilitiesChanged { .. } => CALLBACK_CAP_CHANGED,
            CallbackEvent::LinkPropertiesChanged { .. } => CALLBACK_IP_CHANGED,
            CallbackEvent::Suspended { .. } => CALLBACK_SUSPENDED,
            CallbackEvent::Resumed { .. } => CALLBACK_RESUMED,
            CallbackEvent::BlockedStatusChanged { .. } => CALLBACK_BLK_CHANGED,
        }
    }
    pub fn arg1(&self) -> i32 {
        match self {
            CallbackEvent::Available { blocked, .. } | CallbackEvent::BlockedStatusChanged { blocked, .. } => *blocked,
            CallbackEvent::Losing { max_ms_to_live, .. } => *max_ms_to_live,
            _ => 0,
        }
    }
    pub fn network(&self) -> Option<Network> {
        match self {
            CallbackEvent::Available { network, .. }
            | CallbackEvent::Losing { network, .. }
            | CallbackEvent::Lost { network }
            | CallbackEvent::CapabilitiesChanged { network, .. }
            | CallbackEvent::LinkPropertiesChanged { network, .. }
            | CallbackEvent::Suspended { network }
            | CallbackEvent::Resumed { network }
            | CallbackEvent::BlockedStatusChanged { network, .. } => Some(*network),
            CallbackEvent::Unavailable => None,
        }
    }
}

/// The sticky `CONNECTIVITY_ACTION` legacy broadcast (ConnectivityService.sendLegacyNetworkBroadcast).
/// Extras: `networkInfo`, `networkType`, `isFailover` (only when true), `reason`, `extraInfo`,
/// `otherNetwork`, `noConnectivity`, `inetCondition`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectivityBroadcast {
    pub network_info: NetworkInfo,
    pub network_type: i32,
    pub is_failover: bool,
    pub reason: Option<String>,
    pub extra_info: Option<String>,
    pub other_network_info: Option<NetworkInfo>,
    pub no_connectivity: bool,
    pub inet_condition: i32,
}

/// The subset of `INetd` that ConnectivityService (and Vpn) calls on netd, as data. `rbnetd`
/// applies them through [`crate::netd::NetdState`] (which plans the ip rules/routes) and
/// [`crate::rtnl`] (which sends them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetdOp {
    /// `networkCreate(NativeNetworkConfig)`: physical or virtual (VPN) network.
    NetworkCreate { net_id: i32, kind: NativeNetworkKind },
    NetworkDestroy { net_id: i32 },
    NetworkAddInterface { net_id: i32, interface: String },
    NetworkRemoveInterface { net_id: i32, interface: String },
    /// `networkAddUidRangesParcel` (VPN uid ranges, `sub_priority` 0).
    NetworkAddUidRanges { net_id: i32, ranges: Vec<UidRange> },
    NetworkRemoveUidRanges { net_id: i32, ranges: Vec<UidRange> },
    /// `networkSetDefault(netId)` / `networkClearDefault()`.
    NetworkSetDefault { net_id: Option<i32> },
    /// `networkAddRoute / networkRemoveRoute(netId, ifName, destination, nextHop)`.
    NetworkAddRoute { net_id: i32, interface: String, destination: IpPrefix, next_hop: Option<IpAddr>, mtu: i32 },
    NetworkRemoveRoute { net_id: i32, interface: String, destination: IpPrefix, next_hop: Option<IpAddr> },
    /// `setResolverConfiguration`: servers and search domains of a network's DNS.
    SetResolverConfiguration { net_id: i32, servers: Vec<IpAddr>, domains: Vec<String> },
    /// `networkSetProtectAllow(uid)` / `networkSetProtectDeny(uid)`.
    NetworkSetProtect { uid: i32, allow: bool },
    /// `networkRejectNonSecureVpn(add, ranges)` (lockdown).
    NetworkRejectNonSecureVpn { add: bool, ranges: Vec<UidRange> },
    /// `interfaceSetMtu`, used by the Vpn for the tun device.
    InterfaceSetMtu { interface: String, mtu: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeNetworkKind {
    /// `NativeNetworkType::PHYSICAL`, permission NONE.
    Physical,
    /// `NativeNetworkType::VIRTUAL`; `secure` = not bypassable; `exclude_local_routes`.
    Virtual { secure: bool, exclude_local_routes: bool },
}

/// Everything the services ask of the outside world.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send a callback message to an app (`request` is `nri.getNetworkRequestForCallback()`).
    Callback { callback: CallbackId, request: NetworkRequest, event: CallbackEvent },
    /// `sendStickyBroadcast(CONNECTIVITY_ACTION)`.
    StickyBroadcast(ConnectivityBroadcast),
    /// Apply this on netd.
    Netd(NetdOp),
    /// The proxy of the default network (or the global proxy) changed: `PROXY_CHANGE` broadcast
    /// (`ProxyTracker.sendProxyBroadcast`).
    ProxyChanged,
    /// The VPN consent dialog must be shown to the user (VpnDialogs `ConfirmDialog`): the user
    /// accepts => Host calls `ConnectivityService::vpn_set_package_authorization(.., true)` and
    /// `prepare_vpn(None, Some(package), ..)`.
    RequestVpnConsent { package: String, user_id: i32 },
    /// `bindServiceAsUser(VpnService action, class)` (BIND_AUTO_CREATE | BIND_FOREGROUND_SERVICE).
    BindVpnService { package: String, class: String, user_id: i32 },
    /// `unbindService` after telling the service to stop (`transact(LAST_CALL_TRANSACTION)` =
    /// `VpnService.onRevoke`).
    RevokeAndUnbindVpnService { package: String, user_id: i32 },
    /// `AppOpsManager.startOp/finishOp(OPSTR_ESTABLISH_VPN_SERVICE)`.
    VpnAppOp { package: String, uid: i32, started: bool },
    /// Always-on VPN: start the package's `VpnService` (`startServiceAsUser(Intent(SERVICE_INTERFACE)
    /// .setPackage(package))`); it is expected to call `establish()` soon after.
    StartAlwaysOnVpnService { package: String, user_id: i32 },
    /// The status key icon / "VPN is active" panel (the shell shows it).
    VpnStatusChanged { package: Option<String>, connected: bool },
    /// Somebody asked for `VpnScope::System` for this VPN and is not the user: the shell must ask "`package` wants to route your
    /// whole device". The answer is `ConnectivityService::vpn_scope_consent_result`.
    RequestVpnScopeConsent { package: String, user_id: i32 },
    /// The running VPN's scope changed (the Linux side installs or removes the host routes).
    VpnScopeChanged { package: String, user_id: i32, scope: crate::vpn::VpnScope },
}
