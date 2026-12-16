# Networking parcelables (`crates/rbabi-net`), Android 16 QPR2

Bit-exact `writeToParcel` / `CREATOR` forms of the Connectivity-module and framework classes the networking services
exchange with apps. Sources: `packages/modules/Connectivity` (`framework/src/android/net/*.java`,
`framework-t/src/android/net/NetworkStateSnapshot.java`, `service/.../ConnectivityService.java`), the Wifi module
(`WifiInfo.java`, `SupplicantState.java`, `WifiSsid.java`, fetched singly from googlesource, branch
`android16-qpr2-release`) and `android/src/frameworks_base` (`VpnConfig`, `Message`, `WorkSource`, `StringNetworkSpecifier`).
Every wire type is a newtype over the `rbnet` core type (`.0`), so conversion in both directions is the constructor / field.
Extra wire fields the core does not model (address lifetimes, `pcscf`, DHCP server, wake-on-lan, captive portal data,
`subIds`, `enterpriseId`, `reservationId`, `privateDnsBroken`) are written with the Java defaults and dropped on read.

| type (class name for `writeParcelable`) | wire layout | test |
|---|---|---|
| `Network` (`android.net.Network`) | int netId, boolean privateDnsBypass | golden |
| `UidRange` | int start, int stop (a range with start > stop is refused on read: `IllegalArgumentException`) | golden |
| `IpPrefix` | byte[] address (host bits masked), int prefixLength | golden |
| `LinkAddress` | byte[] address, int prefixLength, int flags, int scope, long deprecationTime, long expirationTime (-1 = unknown) | golden |
| `RouteInfo` | `writeParcelable(IpPrefix)`, byte[] gateway (an on-link route writes `0.0.0.0` / `::`: the constructor replaces a null gateway), String iface, int type, int mtu | golden |
| `ProxyInfo` | byte 1 + Uri + int port (PAC) or byte 0, byte 1 + String host + int port, String exclusionList, String[] parsedExclusionList (lower-cased, split on `,`) | golden |
| `LinkProperties` | String iface, int N + `writeParcelable(LinkAddress)`, dns list (byte[] + for IPv6 a boolean `hasScopeId`), validated private DNS list, boolean usePrivateDns, String privateDnsServerName, pcscf list, String domains, byte[] dhcpServer, int mtu, String tcpBufferSizes, int N + `writeParcelable(RouteInfo)`, byte 0/1 + `writeParcelable(ProxyInfo)`, `writeParcelable(nat64Prefix)`, `writeList(stackedLinks)` (empty), boolean wakeOnLan, `writeParcelable(captivePortalApiUrl)`, `writeParcelable(captivePortalData)` (both null) | golden + full round trip |
| `NetworkInfo` | int type, int subtype, String typeName, String subtypeName, String `State.name()`, String `DetailedState.name()`, int failover, int available, int roaming, String reason, String extraInfo (unknown enum names refused: `valueOf`) | golden |
| `NetworkCapabilities` | long caps, long forbidden, long transports (all masked with `ALL_VALID_*` on read), int up kbps, int down kbps, `writeParcelable(specifier)`, `writeParcelable(transportInfo)`, int signal, int N / -1 + `writeParcelable(UidRange)`, int[] allowedUids, String ssid, boolean privateDnsBroken, int[] administratorUids, int ownerUid, int requestorUid, String requestorPackage, int[] subIds, typed list underlyingNetworks (-1 null), int enterpriseId, int reservationId, boolean matchNonThreadLocal | golden (default caps), round trip (VPN caps with every field), masking |
| `StringNetworkSpecifier` / `MatchAllNetworkSpecifier` / `VpnTransportInfo` | String; nothing; int type, String session, boolean bypassable, boolean longLivedTcpExpensive. Other specifier / transport-info classes are refused on read (their length is unknown) | round trip |
| `NetworkRequest` | the capabilities inline (NO class name), int legacyType, int requestId, String `Type.name()` | golden |
| `NetworkState` | `writeParcelable` networkInfo, linkProperties, networkCapabilities, network; String subscriberId; int legacyType | golden |
| `NetworkStateSnapshot` | `writeParcelable` network, networkCapabilities, linkProperties; String subscriberId; int legacyType | round trip |
| `DhcpInfo` | 7 ints (ipAddress, gateway, netmask, dns1, dns2, serverAddress, leaseDuration; IPv4 as LE ints) | golden |
| `VpnConfig` (`com.android.internal.net.VpnConfig`) | String user, interfaze, session, int mtu, typed list addresses, typed list routes, 4 string lists (dns, search, allowed, disallowed; -1 = null), `writeParcelable(configureIntent)` (read: class name + binder, then dropped), long startTime, 8 ints (legacy, blocking, allowBypass, allowIPv4, allowIPv6, isMetered, requiresInternetValidation, excludeLocalRoutes), typed array underlyingNetworks, `writeParcelable(proxyInfo)` | golden prefix + round trip |
| `WifiInfo` (`android.net.wifi.WifiInfo`) | write only; 52 fields in `WifiInfo.writeToParcel` order, `new WifiInfo()` defaults (netId -1, RSSI -127, link speed -1, SSID null so `getSSID()` = `<unknown ssid>`, MAC `02:00:00:00:00:00`, supplicant state by name) | golden of the head |
| `android.os.Message` + `IMessenger.send` | int what, arg1, arg2, int 0 (no obj), long when, `writeBundle(data)` (-1 null), null Messenger, int sendingUid, int workSourceUid (-1/-1); `IMessenger.send` is oneway code 1 with the Message as a typed object | wire layout test |
| callback messages (`callback_message`) | `ConnectivityService.callCallbackForRequest`: `what` = CALLBACK_*, `arg1`, Bundle keyed by simple class names: `NetworkRequest`, `Network`, then `NetworkCapabilities` + `LinkProperties` + `LocalNetworkInfo` (null) for AVAILABLE, `NetworkCapabilities` for CAP_CHANGED, `LinkProperties` for IP_CHANGED | test |

Findings from reading the source (useful to anyone parsing these):
* `INetworkCallback` does not exist in A16: callbacks are `Messenger` messages (`IConnectivityManager.requestNetwork(..., in Messenger, ..., in IBinder token, ...)`).
  The token binder is what ConnectivityService links to death.
* `requestNetwork` takes the `NetworkCapabilities` (not a `NetworkRequest`) and returns the registered `NetworkRequest`; the timeout parameter is
  named `timeoutSec` in the AIDL but `ConnectivityManager` passes milliseconds.
* `Network.writeToParcel` writes `privateDnsBypass` only on SDK B (the module runs as B here).

Not here (apps never send them / the services answer without them): `NetworkStats`, `NetworkStatsHistory`, `NetworkTemplate`,
`NetworkPolicy`, `SubscriptionPlan`, `ScanResult` (an empty `ParceledListSlice` is written by hand), `IpConfiguration`,
`CaptivePortalData`, `NetworkAgentConfig`, `LocalNetworkInfo` (always null), `VpnProfileState`, `QosSocketInfo`.

Tests: `cargo test -p rbabi-net` (22).
