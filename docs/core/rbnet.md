# rbnet: ConnectivityService, VPN, policy/stats/wifi stubs, and the netd replacement (`rbnetd`)

Crate `crates/rbnet` (dependency: `libc` only). It replaces, for Rubisco, the networking half of Android 16 QPR2's
`system_server` (`ConnectivityService`, `Vpn`/`VpnManagerService`, `NetworkPolicyManagerService`,
`NetworkStatsService`, the wifi/ethernet/tethering Binder services) and the one native daemon those depend on
(`netd`: routing rules, DNS resolver proxy, socket marking).

Rubisco's *host* owns the real network (NetworkManager / systemd-networkd, WireGuard, ...). Android's apps must see
"a connected, validated network" and must be able to use VPN apps. So the model is:

```
 Rubisco host (NetworkManager, WireGuard...)                    Android container (rbserver + app processes)
 ------------------------------------------   eth0 <-> waydroid0  ----------------------------------------------
 HostNetwork snapshots  ───────────────────────────────────────►  ConnectivityService::host_network_changed()
                                                                   │  (this crate, functional core, Effects out)
 rbandroid-vpnd (host routes for the VPN)  ◄── VpnStatus ─────────┤
                                                                   ├─ Effect::Callback  ─► apps (Messenger)
                                                                   ├─ Effect::Netd(op)  ─► rbnetd: NetdState ► ip rules/routes (rtnetlink)
 apps: libc DNS ─► /dev/socket/dnsproxyd ─► rbnetd stub resolver    └─ Effect::RequestVpnConsent ─► shell dialog
 apps: connect()/protect() ─► /dev/socket/fwmarkd ─► rbnetd (SO_MARK)
```

## 1. What exists

| module | what | Android source it ports |
|---|---|---|
| `consts` | every `NET_CAPABILITY_*` (0..37), `TRANSPORT_*` (0..10), `TYPE_*`, `CALLBACK_*`, `BLOCKED_*`, `RESTRICT_BACKGROUND_*` number, permission names, fwmark bits, capability bit-sets (`MUTABLE`, `NON_REQUESTABLE`, `DEFAULT`, `RESTRICTED`...) | `NetworkCapabilities.java`, `ConnectivityManager.java`, `NetworkCapabilitiesUtils.java`, netd `Fwmark.h`/`Permission.h` |
| `model`, `link` | `Network`, `UidRange`, `IpPrefix`, `LinkAddress`, `RouteInfo`, `ProxyInfo`, `LinkProperties`, legacy `NetworkInfo` (+ `State`/`DetailedState` and the `stateMap`) | the same-named framework classes |
| `caps` | `NetworkCapabilities` with the exact `satisfiedByNetworkCapabilities` (required/forbidden caps, transports, bandwidth, specifier, signal, **uids**, SSID, requestor, `LOCAL_NETWORK`), `satisfiedByImmutable…`, `maybeMarkCapabilitiesRestricted`, `NetworkRequest`(+`Type` ordinals, `Builder`) | `NetworkCapabilities.java:2253`, `NetworkRequest.java` |
| `score` | `FullScore` policy bits and `NetworkRanker.getBestNetworkByPolicy` (invincible, VPN, user-selected, validated, exiting, primary transport, ethernet > wifi > bluetooth > cellular, VCN, destroyed, keep the incumbent) | `FullScore.java`, `NetworkRanker.java` |
| `cs`, `queries` | `ConnectivityService` core: networks, requests, rematch, callbacks, default network, legacy views, `CONNECTIVITY_ACTION`, blocked state, proxies, firewall bookkeeping | `ConnectivityService.java` (service-connectivity, `packages/modules/Connectivity`) |
| `vpn`, `tun` | `Vpn` + `VpnManagerService`: prepare/consent/establish/always-on/lockdown; `TunDevice` (`KernelTun`: `/dev/net/tun` + `TUNSETIFF` + rtnetlink) | `Vpn.java`, `VpnManagerService.java`, `VpnConfig.java`, `VpnService.java` |
| `rtnl` | rtnetlink encoder/decoder (golden-tested) + client (`RTM_NEW/DEL/GET` LINK, ADDR, ROUTE, RULE incl. `FRA_UID_RANGE`, `FRA_FWMARK/FWMASK`, `FRA_DST`, route lookup with uid/mark/iif) + `LinkMonitor` | netd `RouteController.cpp:modifyIpRule` |
| `netd` | `NetdState`: netd's `NetworkController` (networks, ifaces, uid ranges, default net, protect allowances, permissions, DNS config) + `RouteController` planner (declarative: desired rules/routes diffed against installed → `Vec<RtOp>`) | `NetworkController.cpp`, `RouteController.{h,cpp}` |
| `fwmarkd` | the `fwmarkd` server logic (pure `process()`), struct layouts, fd-passing server and client | `FwmarkServer.cpp`, `FwmarkClient.cpp`, `FwmarkCommand.h`, `Fwmark.h` |
| `dns`, `dnsproxyd` | stub resolver (A/AAAA/PTR/CNAME, search list, TC→TCP, `SO_MARK` sockets) and the `dnsproxyd` text/binary protocol server | `DnsProxyListener.cpp`, `SocketClient.cpp`, bionic `getaddrinfo.c`/`gethnamaddr.c`, `NetdClient.cpp` |
| `rbnetd` | `Rbnetd`: `NetdState` + `Rtnl` + the two sockets, as one object | the `netd` daemon |
| `policy` | `NetworkPolicyService`, `NetworkStatsService`, `WifiService`, `EthernetService`, `TetheringService` | NPMS / NetworkStatsService / IWifiManager / IEthernetManager / ITetheringConnector answers |
| `testing` | `FakeHost`, callback helpers | — |

**Tests: 222** (`cargo test -p rbnet`, runs in the rootless VM rig like every crate: `caps` 25, `cs` 55, `vpn` 44, `rtnl` 20,
`netd` 19, `dns` 29 (resolver + dnsproxyd), `fwmark` 14, `policy` 11, `kernel_vpn` 3, `rbnetd` 2). They include
golden rtnetlink bytes, a bionic-reader roundtrip of the `dnsproxyd` protocol, a real-kernel suite in a private network
namespace the tests create (rules with uid ranges and fwmarks in both families, real `RTM_GETROUTE` lookups with uid/mark/iif),
and a unix-socket `fwmarkd` that marks a real socket via fd passing. **Real tun devices need the `tun` kernel module**,
which the default VM does not load: those tests skip with a message under `cargo test`; run them for real with
`tools/vm/run.sh --module tun <test binary>` (done: all pass, see §9).

## 2. Design (CORE_DESIGN.md)

* **Functional core, effects returned as data.** `ConnectivityService` has no binder, thread, clock, or I/O. Every call is
  `&mut self` + `&dyn Host` (read-only queries: permissions, package→uid, "does this service require
  BIND_VPN_SERVICE") + `&Caller{uid,pid,package}`. State changes are *queued* `Effect`s that the adapter drains with
  `take_effects()` after the call. Why a queue and not `Vec<Effect>` in every return type: a single call (a disconnect, a
  rematch) emits tens of ordered effects from deep inside, and the Java service's observable behaviour *is* that order
  (callbacks `Lost` before `Available`, netd ops before the callbacks that depend on them). A queue keeps the order trivially
  and keeps the signatures the Java signatures.
* **Time** is `tick(now_ms)` (request timeouts → `onUnavailable`; scheduled teardown after `onLosing`). Nothing sleeps.
* **Errors** are `NetError` = the Java exception (`Security`, `IllegalArgument`, `IllegalState`, `UnsupportedOperation`,
  `ServiceSpecific(code)` for `TooManyRequestsException`), with `exception_code()` = the binder exception code (-1, -3, -5, -7, -8).
* **Persistence**: the VPN consent (`OP_ACTIVATE_VPN`) and always-on settings go through a `Store` trait (`MemStore`
  provided); plain strings (`vpn/consent/<user>` = package per line, `vpn/always_on/<user>` = `pkg\nlockdown\nallow,list`).
* **`Effect`** (everything the service asks of the world):

| effect | what the adapter does |
|---|---|
| `Callback{callback, request, event}` | `Messenger.send(Message{what=event.code(), arg1=event.arg1(), data=Bundle{NetworkRequest, Network, NetworkCapabilities…}})` to the `CallbackId`'s messenger. `Available` carries caps + link properties + blocked reasons in the one message; the framework (`NetworkCallback.onAvailable(network, nc, lp, blocked)`) then calls `onAvailable`, [`onNetworkSuspended`], `onCapabilitiesChanged`, `onLinkPropertiesChanged`, `onBlockedStatusChanged` itself. Calls for methods the app did not override are already filtered (`declaredMethodsFlag`, bit `1 << CALLBACK_*`). |
| `StickyBroadcast(ConnectivityBroadcast)` | `sendStickyBroadcast(CONNECTIVITY_ACTION)` with extras `networkInfo`, `networkType`, `isFailover`, `reason`, `extraInfo`, `otherNetwork`, `noConnectivity`, `inetCondition` |
| `Netd(NetdOp)` | `NetworkCreate/Destroy`, `AddInterface/RemoveInterface`, `AddUidRanges/RemoveUidRanges`, `SetDefault`, `AddRoute/RemoveRoute`, `SetResolverConfiguration`, `NetworkSetProtect`, `NetworkRejectNonSecureVpn`, `InterfaceSetMtu`: the `INetd` calls ConnectivityService/Vpn make; feed them to `Rbnetd::apply` |
| `ProxyChanged` | `PROXY_CHANGE` broadcast (`ProxyTracker.sendProxyBroadcast`) |
| `RequestVpnConsent{package,user}` | show the VPN consent dialog (see §5) |
| `BindVpnService`, `RevokeAndUnbindVpnService` | `bindServiceAsUser(VpnService action, class, BIND_AUTO_CREATE\|BIND_FOREGROUND_SERVICE)`; `transact(LAST_CALL_TRANSACTION)` (= `VpnService.onRevoke`) then `unbindService` |
| `VpnAppOp{started}` | `AppOpsManager.startOp/finishOp(OPSTR_ESTABLISH_VPN_SERVICE)` |
| `StartAlwaysOnVpnService` | `startServiceAsUser(Intent(android.net.VpnService).setPackage(pkg))` |
| `VpnStatusChanged{package,connected}` | the shell's VPN indicator |

## 3. ConnectivityService semantics (what was read, what is reproduced)

All cites are `packages/modules/Connectivity` (branch `android16-qpr2-release`, **not in the sparse `frameworks_base`
checkout**: single files were fetched from googlesource; `Vpn.java`, `VpnManagerService.java`, `INetworkPolicyManager.aidl`,
`IVpnManager.aidl`, `VpnConfig.java`, `VpnService.java` *are* under `android/src/frameworks_base`).

**Networks.** A network is a `NetworkAgentInfo` (netId from 100, `MIN_NET_ID`; unique, not reused immediately) with declared
capabilities (what the Host/Vpn say), the capabilities apps see (`mixInCapabilities`: `VALIDATED` from the Host's verdict,
`FOREGROUND` unless it only satisfies background requests, `NOT_SUSPENDED`/`NOT_ROAMING` forced for non-cellular, and for VPNs
`applyUnderlyingCapabilities`: transports = VPN ∪ underlying, metered if declared metered or any underlying metered, bandwidth
= min, `NOT_ROAMING/NOT_CONGESTED/NOT_SUSPENDED` from the underlying; underlying = declared, or the default network of the
VPN owner), link properties, a legacy `NetworkInfo` (type from the transport: ethernet 9, wifi 1, vpn 17), `FullScore`.

**Default request** (`createDefaultRequest`): `INTERNET + NOT_VCN_MANAGED` on top of the default capabilities
(`NOT_RESTRICTED, TRUSTED, NOT_VPN, NOT_BANDWIDTH_CONSTRAINED`): **`NOT_VPN` means a VPN never satisfies the system default
request**; the VPN is the active network *of the uids it applies to* (`getActiveNetworkForUidInternal`: `getVpnForUid` if it
satisfies `createDefaultNetworkCapabilitiesForUid`), and for `registerDefaultNetworkCallback`
(`TRACK_DEFAULT`: `NOT_VPN` removed, uids = the caller) the ranker's "connected VPN wins" rule picks it
(its uid ranges must contain the caller: `satisfiedByUids`, owner uid always counts).

**Rematch** (`rematchAllNetworksAndRequests` + `applyNetworkReassignment`), order reproduced:
(1) per non-listen request rank the satisfying networks, keep the incumbent on ties; (2) update satisfier sets; (3) system
default changed → `networkSetDefault`, proxy, legacy inet condition; (4) callbacks of the reassignments: `Available(new)`
or `Lost(old)` — a default switch is **one `onAvailable` for the new network**, never a `Lost` for the old; (5) listen
requests per network: `processNewlyLostListenRequests` (Lost) before `processNewlySatisfiedListenRequests` (Available);
(6) background/foreground capability change; (7) legacy tracker.
A *disconnect* (`disconnectAndDestroyNetwork`) sends `Lost` to every request the network served **before** removing it, then
rematches: `Lost(old)`, `Available(new)`.
A capability change that does not alter score or requestable caps takes the `processListenRequests` path (lost, `CapsChanged`,
available); otherwise rematch + `CapsChanged`. `LinkPropertiesChanged` on a change, `Suspended`/`Resumed` on `NOT_SUSPENDED`
flips, `BlockedStatusChanged` when `getBlockedState` changes (`BLOCKED_METERED_*` reasons only count on metered networks;
`LOCKDOWN_VPN` from `setRequireVpnForUids`, cancelled for uids a non-bypassable VPN applies to: `isUidBlockedByVpn`).

**Request validation** (`requestNetwork`, `listenForNetwork`): legacy type needs NETWORK_STACK; `asUid` needs settings
permission; `TRACK_DEFAULT` needs ACCESS_NETWORK_STATE, `TRACK_SYSTEM_DEFAULT` settings, `BACKGROUND_REQUEST` settings,
`REQUEST` needs CHANGE_NETWORK_STATE (or WRITE_SETTINGS) and, if `NOT_RESTRICTED` is absent,
CONNECTIVITY_USE_RESTRICTED_NETWORKS; non-requestable capabilities (`VALIDATED`…) rejected with `IllegalArgumentException`;
`MatchAllNetworkSpecifier` rejected; the package must belong to the uid; unprivileged apps' uids are forced to their own uid
and requestor info is stamped; unprivileged listeners get `FOREGROUND`; `LOCAL_NETWORK` is added to the forbidden capabilities unless requested; 99 requests per uid
(`TooManyRequestsException` = `ServiceSpecific(1)`); `timeout < 0` → `IllegalArgumentException`; timeout → `onUnavailable`
and removal.

**Legacy views.** `getActiveNetworkInfo` = `getNetworkAgentInfoForUid` (the **underlying** network when a VPN applies: apps
see "ethernet/wifi connected", not "VPN"; a VPN with declared underlying networks shows the first of them), type forced to the
legacy type, `BLOCKED` when blocked. `getNetworkInfo(type)`: supported types are WIFI, ETHERNET, MOBILE, VPN; an absent supported
type answers a `DISCONNECTED` info (never null: old apps do `getNetworkInfo(TYPE_MOBILE).isConnected()`), unsupported types
answer null. `getAllNetworkInfo` lists the supported ones. `LegacyTypeTracker` + `sendLegacyNetworkBroadcast` reproduce the
sticky `CONNECTIVITY_ACTION` sequence (CONNECTED on the first network of a type or the default; DISCONNECTED with
`noConnectivity` / `otherNetwork`, followed by CONNECTED of the replacement).

**Capability redaction** (`createWithSensitiveInfoSanitizedIfNecessaryWhenParceled`): without settings permission `uids` and
`ssid` are removed; administrator uids need NETWORK_STACK; the owner uid is only visible to the VPN owner.

### Deliberately different (from Android, on purpose)

1. **No validation, no captive portal.** The Host says `validated`; `VALIDATED` is on from the first `Available` (Android
   announces the network unvalidated, then a `CapsChanged(+VALIDATED)`). No `NetworkMonitor`, no probes, no
   `CAPTIVE_PORTAL`, no `PARTIAL_CONNECTIVITY`; `setAcceptUnvalidated`/`startCaptivePortalApp` are no-ops.
2. **No linger/teardown by demand.** Android tears down a network no request wants. Here the Host owns network lifetime
   (`host_network_removed`); a graceful removal is `begin_network_teardown(name, linger_ms)` → `onLosing(maxMsToLive)`,
   then `Lost` at `tick`. `NetworkOffer`/`NetworkProvider`/external `NetworkAgent` registration are not implemented
   (`registerNetworkProvider` only hands out ids).
3. **Single device user** (user 0), but `userId` parameters, per-user `Vpn` and per-user uid ranges (`uid / 100000`) are real.
4. **No per-profile / per-app default network preferences, no OEM preference, no VCN, no local networks, no multilayer
   requests.** `TRACK_DEFAULT` for every uid shares one system default. `YIELD_TO_BAD_WIFI` is not modelled.
5. **No frozen-app callback queue** (`maybeQueueCallback`): callbacks are delivered immediately; the Rubisco freezer should
   drop/queue at the adapter if it needs that.
6. **`NETWORK_BLOCKED_WITHOUT_INTERNET_PERMISSION` compat change** (targetSdk ≥ 37) is not modelled: the blocked state is
   the policy's reasons + lockdown only.
7. **BPF (`BpfNetMaps`) is not used anywhere**: firewall chains/data-saver are bookkeeping (`set_uid_firewall_rule`…) with no
   enforcement; the policy service computes `blocked_reasons(uid)` and the adapter feeds it to `set_uid_blocked_reasons`
   (callbacks and `NetworkInfo.BLOCKED` follow; packets are not dropped).
8. IPv6-first sorting is *not* RFC 6724 (the stub resolver answers AAAA before A, without source-address selection).

## 4. The host network contract

`HostNetwork { name, transport, link_properties, metered, validated, ssid, up_kbps, down_kbps }`, by key `name`:

* `host_network_changed(snapshot)`: new name → registers, connects (`netd networkCreate`, interface, routes, resolver
  configuration, rematch → callbacks, default), known name → updates link properties / capabilities in place (diff of netd
  routes, `LinkPropertiesChanged`/`CapabilitiesChanged`, metered flips produce `BlockedStatusChanged` when it matters).
* `host_network_removed(name)`, `host_network_validated(name, bool)`, `begin_network_teardown(name, linger_ms)`.

Inside the Android container the only interface is `eth0` (veth on the `waydroid0` bridge, `192.168.240.0/24`, the host is
`192.168.240.1` and also the DNS server). The integrator builds one snapshot: interface `eth0`, the DHCP lease addresses
and routes from the container's own netlink view, DNS from the lease, and **`transport`/`metered` from the host's active
connection** (NetworkManager `Metered`, device type), so an app behaves as it would on the host's real link while the
Android-side interface stays `eth0`. A host with several links reports several snapshots; the ranker applies
ethernet > wifi > cellular. Wifi, when reported, is presented with an unknown SSID (§8).

## 5. VPN (`vpn.rs`)

### Flow a `VpnService` app goes through (and what answers each step)

1. `VpnService.prepare(ctx)` → `IVpnManager.prepareVpn(pkg, null, user)` = `prepare_vpn(Some(pkg), None, user)`.
   *Consented*: `true` (and the package becomes the prepared one: netd `networkSetProtectAllow(uid)`); *not consented*: `false`
   and **`Effect::RequestVpnConsent{package}`** (emitted once while the dialog is pending). The app then receives
   `VpnConfig.getIntentForConfirmation()` (`config_customVpnConfirmDialogComponent`: `com.android.vpndialogs/.ConfirmDialog`)
   and starts it: rbserver's activity manager must either run the real VpnDialogs APK (which calls
   `prepareVpn(null, pkg)` + `setVpnPackageAuthorization(pkg, user, TYPE_VPN_SERVICE)`, both implemented) or intercept that
   component and show the shell's dialog, whose answer is **`vpn_consent_result(user, pkg, granted)`**.
2. Consent persists (AppOps `ACTIVATE_VPN` = `consented` set + `Store`); revoked with `setVpnPackageAuthorization(.., TYPE_VPN_NONE)`.
   A running VPN whose consent was revoked is un-prepared by the next `prepare` (returns false, asks again).
3. `Builder.establish()` → `IVpnManager.establishVpn(VpnConfig)` = `establish_vpn`. Returns `None` (Java `null`) if the caller is
   not the prepared uid or consent is gone; throws `SecurityException("Cannot find <class>")` / `"... does not require
   android.permission.BIND_VPN_SERVICE"`, `IllegalArgumentException("At least one address must be specified")`. On success:
   creates the tun (`TunDevice::create(mtu)`: `/dev/net/tun`, `TUNSETIFF tun%d IFF_TUN|IFF_NO_PI`, MTU + up via rtnetlink),
   sets the addresses (`RTM_NEWADDR`), binds the service, registers a **VPN network** (see below) and returns the tun fd
   (`TunHandle{name, fd}` → `ParcelFileDescriptor`). A second `establish` of the same app is a seamless handover (same netId,
   `LinkPropertiesChanged`) unless `allowBypass` or the allowed/disallowed app lists changed (then a new network and the old
   one is destroyed *after* the new one is up, `startNewNetworkAgent`).
4. `protect(fd)` is `NetworkUtilsInternal.protectFromVpn` = libnetd_client `protectFromVpn` → **fwmarkd** `PROTECT_FROM_VPN`
   (§7). `addAddress/removeAddress/setUnderlyingNetworks` only by the established owner.
5. The VPN ends when the tun interface disappears (`vpn_interface_removed(name)`, fed from `LinkMonitor`), when another
   package is prepared (`Effect::RevokeAndUnbindVpnService`), or by revocation.

### The VPN network

Capabilities (`Vpn()` + `agentConnect`): `TRANSPORT_VPN` (+ underlying transports), no `NOT_VPN`, `INTERNET`, `TRUSTED`,
`NOT_VCN_MANAGED`; `owner uid` = the app, `administratorUids` = [app]; **uid ranges** = the user's `[u*100000, u*100000+99999]`
(`createUserAndRestrictedProfilesRanges`) restricted to `allowedApplications` or minus `disallowedApplications` — each package's
uid **plus its SDK-sandbox uid** (`+10000`) — exactly `addUserToRanges`; `VpnTransportInfo{type=1, session, bypassable,
expensive=false}`; metered iff the app targets ≥ Q **and** `isMetered` (default true). Link properties: interface, addresses,
routes, DNS, search domains, MTU, proxy, plus an `RTN_UNREACHABLE` default route for each IP family the config does not use
(`makeLinkProperties`). `bypassable = allowBypass && !lockdown`.

### Always-on and lockdown

`setAlwaysOnVpnPackage(user, pkg, lockdown, allowlist)`: rejects `[Legacy VPN]`, commas in the allowlist, unknown packages;
marks consent; `lockdown` blocks **every uid of the user except the VPN app and the allowlisted apps (uid 0 never)**: ranges
= user range minus exempted uids, `(0,N)` becomes `(1,N)`, told to ConnectivityService (`setRequireVpnForUids` →
`NetworkRejectNonSecureVpn` + `BlockedStatusChanged(LOCKDOWN_VPN)`), lifted automatically for uids a non-bypassable VPN
applies to once it is up. Another package cannot dethrone an always-on VPN (`prepare` returns false). Persisted; restored by
`vpn_user_start`, which emits `StartAlwaysOnVpnService`.

### Routing: what netd does and what `NetdState` plans

Per netd (`RouteController.h` priorities, table = 1000 + ifindex): physical network → rules *explicit* (16000:
`fwmark netId|explicit / netId|explicit`, `iif lo`), *implicit* (23000), default (31000: `fwmark 0/0xffff`, any iif), oif rules
(17000, and uid-0 override 11000); **secure VPN** → for each uid range `uidrange A-B fwmark 0/0x20000 iif lo lookup T_vpn` at
13000 (a socket is captured unless the *protect* bit is set), plus the system-permission rule
`fwmark netId|0xc0000 / …` for DNS; **bypassable VPN** → priority 24000 and the mask also covers the *explicit* bit (a socket
explicitly bound to the physical network by `Network.bindSocket` escapes), plus the split-tunnel fallthrough (28000:
`fwmark vpnNetId/0xffff lookup <default network's table>`); lockdown → `prohibit` at 14000 for `fwmark 0/0x20000` + uid range; an
explicit `unreachable` at 32000. **Verified against a real kernel** (`tests/kernel_vpn.rs`, §9): an app of the VPN's user routes
into the VPN; the same app with an *explicit physical* mark still does (secure VPN); a *protected* socket of the VPN app
(`fwmark 0x20064`) leaves via the physical interface and gateway; another Android user is not captured; with the VPN gone
every rule is deleted and the app goes out physically.

## 6. How rbandroid-vpnd worked on stock Android, and what we do instead

`rubisco-os/rbandroid/bin/rbandroid-vpnd` (read-only, Python, host root daemon) routes the **host's** traffic through the VPN app's
`tun0` inside the Waydroid container:

```
host process → policy rule (table 5100) → waydroid0 → container eth0
  → [container: iif eth0 → table 5100 → tun0, nft masquerade] → the VPN app
```

It relied on stock `ConnectivityService`/`netd` in four ways:

| vpnd depends on | why | with rbnet |
|---|---|---|
| `dumpsys connectivity` text (`NetworkAgentInfo … ni{VPN … InterfaceName/LinkAddresses/DnsAddresses/Routes/OwnerUid/VpnTransportInfo sessionId`) and `pm list packages --uid` over `lxc-attach` each second | learn that a VPN is up, its interface, DNS, routes, owner package | **`ConnectivityService::vpn_status(user) -> VpnStatus{package, owner_uid, interface, session, addresses, routes, dns_servers, mtu, allow_bypass, always_on, lockdown}`** and `Effect::VpnStatusChanged`; rbserver writes it (JSON/socket) for vpnd. No scraping, no lxc-attach, event driven. |
| netd's per-uid VPN routing (left alone) | Android apps also use the tunnel | identical: `NetdState` plans the same rules (13000/24000, see §5) |
| ConnectivityService filling the **bpf uid-owner map** with `IIF_MATCH` (`map_netd_uid_owner_map`: app uids in the VPN's range only *accept* packets arriving on the VPN iface) | it dropped the host bridge services' replies to Rubisco's helper apps (`com.rubisco.android.*`, uid ≥ 10000) arriving on eth0, so vpnd cleared the bit for those uids every second through raw `bpf(2)` | **Not needed: rbnet never programs BpfNetMaps.** There is no ingress filter, so the helper apps work with no patching; the cost is that Android's ingress anti-leak filter is absent (it cannot be reproduced with nftables: the socket owner is not known at the input hook for new connections). |
| the **bridge exemption** rule `to 192.168.240.0/24 iif lo lookup main` at 5050 installed by vpnd inside the container (otherwise the VPN's default route swallows the keyboard/location/privacy bridges to `192.168.240.1`) | host services on the bridge must never enter the tunnel, for any uid | **`NetdState::set_host_forwarding(Some(HostForwarding{eth_iface, bridge_subnet, forward}))`** plans, in the container, exactly vpnd's rules at the same priorities: `5050` bridge→main (iif lo), `5099` bridge via the tunnel iif→main, `5100` `iif eth0 → T_vpn`, `5101` `iif eth0 unreachable` (never leak to eth0). They exist only while a VPN has an interface and follow it automatically. **Verified on a real kernel**: with the rules, LAN traffic of every uid (VPN app included) stays on the bridge; a packet forwarded from the host on `eth0` to `8.8.8.8` is routed into the tunnel; the reply from the tunnel to the host goes back through the bridge; without them, LAN traffic enters the tunnel (the problem). |

What remains in vpnd (host side, unchanged): the policy routes in table 5100 via `waydroid0`, host DNS (`resolvectl`),
probes, fail-open safety, kill switch, the LAN/USB exemptions, the container `nft masquerade` + MSS clamp script, and the
sysctls it sets in the container (`ip_forward=1`, `rp_filter=0`, which the kernel test also sets). **Concrete migration:**
(1) rbserver exposes `vpn_status` (file/socket); (2) vpnd stops running `dumpsys`/`pm`/`bpf` and reads that;
(3) `rbnetd` owns the container rules (`set_host_forwarding(.., forward = vpnd's mode != none)`) instead of `lxc-attach ip rule`;
(4) nft stays a three-line script run by the container manager when `forward` is on.

## 7. Netd shim analysis: what `libnetd_client.so` / `netd` are needed for

Everything below is read from the sources (`system/netd` client+server, `packages/modules/DnsResolver`, `bionic/libc`,
`system/core/libsysutils`, all `android16-qpr2-release`) **and checked against the real binaries in the image**
(`android/rootfs/system/lib64/libnetd_client.so`, `system/bin/netd`, `system/etc/init/netd.rc`).

**Who loads what.** bionic's `libc.so` loads `libnetd_client.so` into **every process** at startup (strings in the image:
`libnetd_client.so`, `Failed to initialize libnetd_client`, `Skipping libnetd_client init since *we* are netd`). The library
hooks `socket`, `accept4`, `connect` (`sendto/sendmsg/sendmmsg` only if `ro.vendor.redirect_socket_calls`) and replaces two libc
function pointers (`netIdForResolv`, `dnsOpenProxy`; defaults in `bionic/libc/bionic/NetdClientDispatch.cpp`: identity and
`return -1`). Its strings confirm the two sockets: `/dev/socket/fwmarkd`, `/dev/socket/dnsproxyd`, and the env knobs
`ANDROID_NO_USE_FWMARK_CLIENT` (root only) and `ANDROID_DNS_MODE` (`local` = don't use the proxy). `netd.rc` creates exactly
those sockets (`socket dnsproxyd stream 0660 root inet`, `socket fwmarkd stream 0660 root inet`, plus `mdns`).
The `netd` *binder* service (`INetd`) is used **only by system_server** (ConnectivityService, Vpn, NetworkManagementService,
NPMS): in this design `rbserver` has no binder client of it — `Effect::Netd(NetdOp)` is its replacement.

**What happens when the sockets are absent** (the question "does it fall back to plain sockets?"):

* **fwmarkd absent → yes, silently.** `FwmarkClient::send` (`FwmarkClient.cpp`): *"If we are unable to connect to the fwmark
  server, assume there's no error"* and returns 0. So `socket()`, `connect()`, `accept()`, `Network.bindSocket()`,
  `bindProcessToNetwork()`, `VpnService.protect()` all *succeed* and mark nothing. Consequences: with a single default network
  nothing visible changes; **`protect()` becomes a no-op → a VPN app's own tunnel socket loops back into its tun** (a
  `VpnService` cannot work); `Network.bindSocket(otherNetwork)` is silently ignored; `bindProcessToNetwork` has no
  server side at all (it only sets the process's netId used for the *next* marks).
* **dnsproxyd absent → DNS falls back to bionic's in-process resolver.** `dns_open_proxy()` fails, `fdopen(-1)` is NULL,
  `android_getaddrinfo_proxy` returns `EAI_SYSTEM`, and `getaddrinfo.c:733` then *continues* with the classic resolver
  (`res_nsend`, `libc/dns/resolv/res_send.c`), whose nameserver list (`res_init.c:203-220`, `USELOOPBACK` undefined) is
  `INADDR_ANY`/`::` = **localhost:53** (resolv.conf is ignored under `ANDROID_CHANGES`). `gethostbyname/gethostbyaddr`
  likewise (`gethnamaddr.c:794,897`). So a UDP stub on `127.0.0.1:53` inside the container would be enough for plain DNS —
  but it knows nothing about per-network DNS (a VPN's DNS servers), search domains, or network marks.

**Decision**: provide both sockets with a Rust **`rbnetd`** (this crate's `Rbnetd`), *not* run stock `netd`. Stock netd would pull
in `libnetd_resolv.so` from the resolv APEX, `netbpfload` + the bpf programs/maps, iptables-restore, tethering, clatd, and the
system_server-only binder `INetd`; we only need two small unix servers plus a rule planner. (If ever wanted, `NetdOp` is a
1:1 subset of `INetd` — `networkCreate`, `networkAddInterface`, `networkAddUidRangesParcel`, `networkSetDefault`,
`networkAddRouteParcel`, `setResolverConfiguration`, `networkSetProtectAllow`, `networkRejectNonSecureVpn` — so an adapter could
drive stock netd instead.)

### `fwmarkd` protocol (implemented, `fwmarkd.rs`)

Client (`FwmarkClient::send`): connect `AF_UNIX/SOCK_STREAM`; `sendmsg` of `FwmarkCommand` (4×`u32`: `cmdId, netId, uid,
trafficCtrlInfo`, 16 bytes, native endian) followed, for `ON_CONNECT/ON_CONNECT_COMPLETE/ON_SEND*`, by `FwmarkConnectInfo`
(`i32 error, u32 latencyMs, 28-byte sockaddr union`, 36 bytes), with the socket to mark as one `SCM_RIGHTS` fd (none for
`QUERY_USER_ACCESS`); read one `i32` (0 or -errno). Server (`FwmarkServer::processClient`, ported as `fwmarkd::process`):
identifies the peer by `SO_PEERCRED`, checks the exact message length (`-EBADMSG`), `SO_DOMAIN` must be inet
(`-EAFNOSUPPORT`), reads `SO_MARK`, computes the new mark and sets it, **always answers**, closes. Fwmark layout (`Fwmark.h`):
`netId` bits 0-15, `explicitlySelected` 16, `protectedFromVpn` 17, `permission` 18-19, `uidBillingDone` 20.

| command | effect (as ported) |
|---|---|
| `ON_CONNECT` | unless explicit: link-local IPv6 → the network of the scope interface; else if not protected → `getNetworkForConnect(uid)` (a **bypassable** VPN's netId, else the default network — a secure VPN is never put in the mark, the uid rules capture the traffic); else if protected and the netId is not a VPN → default network. Then `permission := the uid's permission`. |
| `SELECT_NETWORK n` | `n==0` clears explicit/protected/permission; else `checkUserNetworkAccess(uid,n)` (VPN only if it applies to the uid; under a secure VPN another network only if the uid may protect; `-ENONET`, `-EPERM`), sets explicit, `protected = canProtect(uid)` |
| `PROTECT_FROM_VPN` | `canProtect(uid)` (system uids, or the uid `networkSetProtectAllow`ed = the prepared VPN app) else `-EPERM`; an implicit VPN netId is reset to the default network; sets the protected bit |
| `SELECT_FOR_USER`, `QUERY_USER_ACCESS` | system uids only (`-EPERM`) |
| `ON_ACCEPT` | permission := union with the kernel-marked permission |
| `TAG_SOCKET/UNTAG_SOCKET`, `ON_SEND*` | accepted, no mark change (traffic tagging needs the bpf `netd_updatable`: not available) |
| unknown | `-EPROTO` |

### `dnsproxyd` protocol (implemented, `dnsproxyd.rs`)

A connection carries NUL-terminated, space-separated commands (`FrameworkListener`, max 4096 bytes) until the client closes:

```
getaddrinfo <host|^> <service|^> <flags> <family> <socktype> <protocol> <netid>      (^ = NULL; hints -1 = none)
gethostbyname <netid> <name|^> <af>        gethostbyaddr <addr> <len> <af> <netid>
resnsend <netid> <flags> <base64 DNS message>        getdnsnetid <netid>
```
Replies (`SocketClient`): `sendCode(c)` = `"%03d"` + NUL; `sendBinaryMsg(c, d)` = code + NUL + `be32(len)` + data;
`sendMsg` = `"<code> <text>"` + NUL. `getaddrinfo`: `222\0`, then per entry `be32(1) flags family socktype protocol`
(each `be32`), `be32(addrlen)` + raw `sockaddr`, `be32(canonlen incl. NUL)` + name (or `be32(0)`), then `be32(0)`; failure
`401\0 be32(4) <EAI code, native int>` (bionic then reports `EAI_NODATA` whatever the code). `gethostbyname/addr`: `222\0`,
`be32(len+1)`+name\0, aliases (same framing, ended by `be32(0)`), `be32(addrtype)`, `be32(addrlen)`, then each address as a
**16-byte** chunk (`be32(16)`+16 bytes, IPv4 uses the first 4), `be32(0)`; failure `401\0 be32(0)`. `resnsend`: `be32(rcode)`
`be32(len)` answer, or `be32(-errno)`. `getdnsnetid`: `222\0 be32(netId)`. Unknown command `500 Command not recognized\0`;
bad arity `501 <message>\0`. `NETID_USE_LOCAL_NAMESERVERS` (0x80000000) is stripped for the lookup and kept in `getdnsnetid`.
The test suite includes a transcription of bionic's two readers (`android_getaddrinfo_proxy`, `android_read_hostent`) and
round-trips our output through them.

The resolver (`dns::StubResolver`) answers per network: servers and search domains from `setResolverConfiguration` (so a VPN's
DNS servers apply to the uids the VPN covers, `NetdContexts`: netId 0 means "the uid's network"), `ndots=1`, A/AAAA/CNAME chain
following, PTR, UDP then TCP on truncation, per-query sockets with `SO_MARK = netId | explicit | PERMISSION_SYSTEM`
(+ the protected bit for a physical network so the query is not captured by the VPN's uid rule; VPN DNS is queried through the
tunnel). `getaddrinfo` expands socktypes like bionic's `explore` table (STREAM/6, DGRAM/17, RAW/0), reads `/etc/services`
names from a small table, `localhost`, numeric hosts, `AI_PASSIVE/CANONNAME/NUMERICHOST/NUMERICSERV`, and returns bionic's
`EAI_*` numbers (`ai_errlist` order: ADDRFAMILY=1 … NODATA=7, NONAME=8, SERVICE=9, SOCKTYPE=10, SYSTEM=11, BADHINTS=12).
Not done: caching, DNS64, DNS-over-TLS, EDNS, RFC 6724 sorting, `/etc/hosts`, DNS event reporting.

### Running it (`Rbnetd`)

Init creates the sockets (`/dev/socket/fwmarkd`, `/dev/socket/dnsproxyd`, `0660 root inet`) or `Rbnetd::serve(dir)` binds them;
`Rbnetd::apply(&ops)` takes `ConnectivityService::take_effects()`' `Netd` ops (plans, then sends over rtnetlink);
`Rbnetd::refresh()` re-plans when `LinkMonitor` sees links appear (a network whose interface does not exist yet is planned
when it does). The daemon needs `CAP_NET_ADMIN` (rules, routes, `SO_MARK`) and runs as root.

## 8. Policy / stats / wifi / ethernet / tethering: answer per AIDL method

`INetworkPolicyManager` (`NetworkPolicyService`): Data Saver is a real switch, **off** by default. `getRestrictBackgroundStatus`
and `getRestrictBackgroundByCaller` = `DISABLED (1)` (`WHITELISTED 2`/`ENABLED 3` only if someone turns it on and for
non-allowlisted app uids), `isUidNetworkingBlocked(uid, metered)` = false unless Data Saver or `POLICY_REJECT_METERED_BACKGROUND`
applies on a metered network, `isUidRestrictedOnMeteredNetworks` same, `registerListener/unregisterListener` accepted (the
listener immediately gets `onMeteredIfacesChanged` + `onRestrictBackgroundChanged`; later `onUidPoliciesChanged`,
`onRestrictBackgroundChanged`), `set/add/removeUidPolicy`, `getUidPolicy`, `getUidsWithPolicy` bookkeeping
(MANAGE_NETWORK_POLICY), `setRestrictBackground`/`getRestrictBackground`, `getMultipathPreference` = 0,
`setWifiMeteredOverride` stored, `setDeviceIdleMode`/`snoozeLimit`/`notifyStatsProviderWarningOrLimitReached`/`factoryReset`
accepted and ignored, `getNetworkPolicies`/`getSubscriptionPlan(s)` empty/null, `setNetworkPolicies`/`setSubscriptionPlans`/
`setSubscriptionOverride` accepted.

`INetworkStatsService` (`NetworkStatsService`): `getDataLayerSnapshotForUid(uid)` = one all-zero row; `openSession` /
`openSessionForUsageStats` hand out sessions whose every query (`getDeviceSummaryForNetwork`, `getSummaryForNetwork`,
`getHistoryForNetwork`, `getHistoryIntervalForNetwork`, `getSummaryForAllUid`, `getTaggedSummaryForAllUid`, `getHistoryForUid`,
`getHistoryIntervalForUid`) is empty, `getRelevantUids` = [], `close` frees it; `getUidStatsForTransport` empty;
`getMobileIfaces` = []; `getUidStats/getIfaceStats/getTotalStats` = zeros; `registerUsageCallback`/`unregisterUsageRequest`
accepted (never fires); `registerNetworkStatsProvider` returns a handle; `incrementOperationCount`, `forceUpdate`,
`noteUidForeground`, `advisePersistThreshold`, `setStatsProviderWarningAndLimitAsync` accepted and ignored;
`notifyNetworkStatus` records the active iface; `getRateLimitCacheConfig` = disabled.

`IWifiManager` (`WifiService`): `getWifiEnabledState` = `WIFI_STATE_ENABLED (3)` (so `isWifiEnabled()` is true);
`setWifiEnabled` = false; `getConnectionInfo` = when the default network is wifi: SSID `<unknown ssid>`, BSSID/MAC
`02:00:00:00:00:00`, RSSI -55, link speed from the network's downstream bandwidth, netId 0, `COMPLETED`, the IPv4
address as `WifiInfo.getIpAddress` (LE int); otherwise (no network or ethernet): SSID `<unknown ssid>`, RSSI -127, netId -1,
link speed -1, `DISCONNECTED`; `getDhcpInfo` from the default network's IPv4 link properties; `startScan` = true,
`getScanResults` = empty, `getConfiguredNetworks`/`getPrivilegedConfiguredNetworks` = empty, `isScanAlwaysAvailable` = false,
`isFeatureSupported` = false, `calculateSignalLevel` (5 levels, -100…-55 dBm), `acquire/releaseWifiLock` true,
`acquire/releaseMulticastLock`/`isMulticastEnabled`, `startSoftAp`/`startTetheredHotspot` = false,
`startLocalOnlyHotspot` = `ERROR_TETHERING_DISALLOWED (4)`. Everything else (network add/remove/enable, suggestions,
Passpoint, DPP, TDLS…) → `UnsupportedOperationException`.
`IEthernetManager` (`EthernetService`): `getAvailableInterfaces`/`getInterfaceList`/`isAvailable` from the host's ethernet
network, `addListener` initial state `STATE_LINK_UP`/`ROLE_CLIENT` per interface, configuration is read-only DHCP,
every setter → `UnsupportedOperationException`. `ITetheringConnector` (`TetheringService`): `isTetheringSupported` →
`TETHER_ERROR_UNSUPPORTED (3)`, every start/stop/tether → the same code through `IIntResultListener`, event callbacks accepted;
`ConnectivityManager`'s legacy `getTetherableIfaces()` etc. = empty, `getLastTetherError` = `TETHER_ERROR_UNKNOWN_IFACE (1)`.

## 9. Per-binder-method table for the adapter

Service names: `connectivity` (`android.net.IConnectivityManager`), `vpn_management` (`android.net.IVpnManager`),
`netpolicy` (`INetworkPolicyManager`), `netstats` (`INetworkStatsService`), `wifi` (`IWifiManager`), `ethernet`
(`IEthernetManager`), `tethering` (`ITetheringConnector`). *Note for the roster*: `crates/rbserver/src/roster.rs:116` lists
`tethering` with descriptor `android.net.IVpnManager` (copy/paste slip: it must be `android.net.ITetheringConnector`), and the
roster has **no** `wifi`, `ethernet` or `netstats` entries at all (those names are registered by the Connectivity/Wifi modules'
framework initializers, not by `SystemServiceRegistry`); they need adding next to `connectivity`, `netpolicy`, `vpn_management`.

**`IConnectivityManager`** (from `Connectivity/framework/src/android/net/IConnectivityManager.aidl`; the adapter marshals
`NetworkRequest`, `NetworkCapabilities`, `LinkProperties`, `NetworkInfo`, `Network`, `ProxyInfo`, `UidRange`,
`NetworkState`, `NetworkAgentConfig`... through `rbabi-*`).

| method | answer |
|---|---|
| `getActiveNetwork`, `getActiveNetworkForUid`, `getActiveNetworkInfo`, `getActiveNetworkInfoForUid`, `getNetworkInfo`, `getNetworkInfoForUid`, `getAllNetworkInfo`, `getNetworkForType`, `getAllNetworks`, `getDefaultNetworkCapabilitiesForUser`, `isNetworkSupported`, `getActiveLinkProperties`, `getLinkPropertiesForType`, `getLinkProperties`, `getNetworkCapabilities`, `getRedactedNetworkCapabilitiesForPackage`, `getRedactedLinkPropertiesForPackage`, `getAllNetworkState`, `getAllNetworkStateSnapshots`, `isActiveNetworkMetered`, `requestRouteToHostAddress`, `reportNetworkConnectivity`, `getGlobalProxy`, `setGlobalProxy`, `getProxyForNetwork`, `requestBandwidthUpdate` | implemented (`queries.rs`) |
| `requestNetwork`, `listenForNetwork`, `releaseNetworkRequest`, `getDefaultRequest` | implemented (`cs.rs`); binder death of a callback → `release_callback` |
| `setRequireVpnForUids`, `setVpnNetworkPreference` | implemented |
| `setUidFirewallRule`, `getUidFirewallRule`, `setFirewallChainEnabled`, `getFirewallChainEnabled`, `replaceFirewallChain`, `setDataSaverEnabled` | bookkeeping only |
| `getRestrictBackgroundStatusByCaller` | `NetworkPolicyService::get_restrict_background_by_caller` |
| `shouldAvoidBadWifi` (true), `getMultipathPreference` (0), `getRestoreDefaultNetworkDelay` (60000), `getSupportedKeepalives` ([]), `getCaptivePortalServerUrl` (`CAPTIVE_PORTAL_HTTP_URL`), `getEnabledConnectivityManagerFeatures` (1), `getConnectionOwnerUid` (-1: needs `sock_diag`, not implemented), `isDefaultNetworkActive`, `registerNetworkProvider` (ids from 1), tether getters (empty) / `getLastTetherError` (1) | implemented / constant |
| *(no crate method: the adapter answers directly)* `reportInetCondition`, `setProvisioningNotificationVisible`, `setAcceptUnvalidated`, `setAcceptPartialConnectivity`, `setAvoidUnvalidated`, `startCaptivePortalApp`, `startCaptivePortalAppInternal`, `declareNetworkRequestUnfulfillable`, `unregisterNetworkProvider`, `systemReady`, `factoryReset`, `setTestAllowBadWifiUntil`, `setTestLowTcpPollingTimerForKeepalive`, `register/unregisterConnectivityDiagnosticsCallback`, `register/unregisterNetworkActivityListener`, `stopKeepalive`, `register/unregisterQuicConnectionClosePayload` (oneway), `simulateDataStall`, `setLegacyLockdownVpnEnabled`, `setAirplaneMode` | accept and ignore |
| `getNetworkWatchlistConfigHash`, `getCompanionDeviceManagerProxyService`, `getRoutingCoordinatorService` | null |
| `startNattKeepalive`, `startNattKeepaliveWithFd`, `startTcpKeepalive` | `ISocketKeepaliveCallback.onError(ERROR_UNSUPPORTED)` |
| `registerQosSocketCallback` / `unregisterQosCallback` | `IQosCallback.onError` / ignore |
| **NOT implemented** → `UnsupportedOperationException`: `registerNetworkAgent`, `pendingRequestForNetwork`, `releasePendingNetworkRequest`, `pendingListenForNetwork` (PendingIntent callbacks), `offerNetwork`, `unofferNetwork`, `setOemNetworkPreference`, `setProfileNetworkPreferences`, `startOrGetTestNetworkService`, `isConnectivityServiceFeatureEnabledForTesting` (false) | |

**`IVpnManager`**: implemented: `prepareVpn`, `setVpnPackageAuthorization`, `establishVpn`, `addVpnAddress`, `removeVpnAddress`,
`setUnderlyingNetworksForVpn`, `getVpnConfig`, `isAlwaysOnVpnPackageSupported`, `setAlwaysOnVpnPackage`,
`getAlwaysOnVpnPackage`, `isVpnLockdownEnabled`, `getVpnLockdownAllowlist`, `isCallerCurrentAlwaysOnVpnApp`,
`isCallerCurrentAlwaysOnVpnLockdownApp`. Not implemented (platform VPN profiles = IKEv2/IPsec, legacy VPN, keystore store):
`provisionVpnProfile` (false), `deleteVpnProfile`/`stopVpnProfile` (no-op), `startVpnProfile`, `startLegacyVpn`
(`UnsupportedOperationException`), `getProvisionedVpnProfileState` (null), `getLegacyVpnInfo` (null), `setAppExclusionList`
(false), `getAppExclusionList` ([]), `updateLockdownVpn` (false), `getFromVpnProfileStore`/`putIntoVpnProfileStore`/
`removeFromVpnProfileStore`/`listFromVpnProfileStore` (null/false/false/[]), `factoryReset` (no-op).

**Callbacks the adapter receives from other components** (not binder methods): `host_network_*` (the container manager),
`set_uid_blocked_reasons` (policy), `vpn_interface_removed` (`LinkMonitor`), `vpn_consent_result` (shell),
`vpn_user_start` (boot), `tick`.

The `VpnConfig` parcel (for `establishVpn`): `user, interfaze, session` (strings), `mtu`, `addresses` (typed list of
`LinkAddress`), `routes` (typed list of `RouteInfo`), `dnsServers, searchDomains, allowedApplications,
disallowedApplications` (string lists, null allowed), `configureIntent` (PendingIntent, ignored), `startTime` (long), then
ints `legacy, blocking, allowBypass, allowIPv4, allowIPv6, isMetered, requiresInternetValidation, excludeLocalRoutes`,
`underlyingNetworks` (typed array of `Network`), `proxyInfo` — as in `VpnConfig.writeToParcel`; `rbnet::vpn::VpnConfig`
has the same fields in the same order. The reply is `ParcelFileDescriptor` ← `TunHandle.fd`.

## 10. Test inventory

* **caps (25)**: constants exact; defaults; add/forbid interplay; required/forbidden caps; transports any-of; single transport;
  bandwidth; specifier (MatchAll); signal/SSID; uid containment (owner, ranges, null); immutable matching; LOCAL_NETWORK;
  requestor; restricted inference; requestable caps; equalRequestable; `Builder` (restricted marking, `NOT_VCN_MANAGED`
  deduction, specifier, `setIncludeOtherUidNetworks`); `Type` ordinals; ranker (validated > transport > incumbent, VPN,
  invincible, exiting, destroyed, primary); uid helpers; ip model.
* **cs (55)**: netd setup order, caps of a host network, metered/validated/unvalidated, permissions per call, default
  callbacks before/after the network, uid restriction of `TRACK_DEFAULT`, `requestNetwork` for a missing transport (timeout →
  `Unavailable`, none if satisfied), request errors (negative timeout, bad type, non-requestable cap, missing permissions,
  legacy type, `asUid`), listen lifecycle (Available/LpChanged/CapsChanged/Lost, no callback on an unchanged update),
  listen for VALIDATED, default switches (`Available(new)`, then `Lost(eth)`+`Available(wifi)`), release (own, foreign, default),
  binder death, per-uid limit, declared-methods filter, registration order, `onLosing`→`Lost`, legacy `NetworkInfo`
  (fake DISCONNECTED, unsupported null, `getAllNetworkInfo`), blocked (`BLOCKED`, metered reasons, callbacks, at registration,
  metered change), sticky broadcasts, redaction, proxies, firewall, route to host, track-system-default/listen-for-best, ids.
* **vpn (44)**: ranges (allowed/disallowed/users), config defaults, consent (once, grant, deny, pre-consent, persistence),
  package verification, ConfirmDialog path, establish (needs prepare+consent, tun calls, netd ops, effects, caps, LP,
  active network, legacy view, default callbacks, teardown on interface removal, metered logic, underlying networks,
  allowed/disallowed apps, bypassable, errors, seamless handover vs new network, add/remove address, revoke by another
  package, consent revocation, always-on + lockdown (ranges, blocked callbacks, lifted when up), dethrone protection,
  validation, restart persistence, `setRequireVpnForUids`, `VpnStatus`.
* **rtnl (20)**: golden bytes for rule (uid range+fwmark+iif, delete, unreachable, oif padding, prohibit, `FRA_DST`), addr v4/v6,
  link set, route (gateway, on-link+mtu), route get; roundtrips; garbage never panics; message splitting; **real kernel in a
  private netns**: link/addr/route add-delete-dump, rules with uid ranges and fwmarks in both families, planner output applied
  and read back, a real tun device (+ link monitor).
* **netd (19)**, **fwmark (14)**, **dns (29)**, **policy (11)**, **rbnetd (2)**: described above.
* **kernel_vpn (3)**: the design on a real kernel (§5, §6).

How the kernel tests are run: `cargo test -p rbnet` (VM runner: root, private netns via `unshare(CLONE_NEWNET)`; tun tests skip
because the guest has no `tun` driver). With the driver: `B=$(ls -t target/debug/build/rbnet/*/out/rtnl-* | grep -v '\.d$' | head -1);
tools/vm/run.sh --module tun $B` and the same for `kernel_vpn-*`: **all pass** (rtnl 20/20, kernel_vpn 3/3, nothing skipped).
On a host with user namespaces the same binaries run in `unshare -rn <binary>`; the tests never touch the host's network:
every kernel test moves its own thread into a fresh network namespace first and skips when it cannot.

## 11. UNVERIFIED / not implemented

UNVERIFIED (read from source, not checked against the real Android 16 userland yet — first real evidence comes with
STATUS.md step 4/5):
* the `Messenger` message layout (`Bundle` keys = simple class names: `NetworkRequest`, `Network`, `NetworkCapabilities`,
  `LinkProperties`, `LocalNetworkInfo`), the parcels of `NetworkCapabilities`/`LinkProperties`/`NetworkInfo`/`VpnConfig`
  (adapter + `rbabi-*`); `INetworkPolicyListener` events as `oneway` calls;
* the real VPN apps' behaviour (WireGuard, Mullvad, Proton, Tailscale, OpenVPN) against `establishVpn`/`protect`, and that
  the framework accepts our `Available`-with-VALIDATED-first order;
* DNS answers vs `libnetd_resolv` (sorting, caching, DNS64) and `ANDROID_DNS_MODE`/private DNS settings;
* `getRestrictBackgroundStatus`/`TrafficStats` readers that use the bpf maps natively (`libnetworkstats`): they find no maps and
  report `UNSUPPORTED` (-1);
* `config_customVpnConfirmDialogComponent` resolution and who runs the consent dialog (VpnDialogs APK vs shell);
* IPv6 rules are sent and verified to be accepted by the kernel, but IPv6 *routing decisions* are only tested through the
  rule dump, not through `RTM_GETROUTE`.

Not implemented (decisions in §3, §9): validation/captive portal, external agents/providers/offers, PendingIntent requests,
keepalives, QoS, connectivity diagnostics, OEM/profile preferences, VCN, IKEv2/platform VPN profiles, legacy VPN, `VpnProfileStore`,
local networks, multilayer requests, linger-by-demand, frozen-app callback queue, bpf firewall/data-saver enforcement,
traffic stats and tagging, tethering, wifi management, DNS caching/DNS64/DoT, clatd/464xlat, mDNS (`mdnsd`), `sock_diag`
owner lookup, incoming-packet marking (netd's mangle rules), tun creation by `rbnetd` as a separate privileged process (the
`TunDevice` trait is the seam: `KernelTun` runs in whatever process owns CAP_NET_ADMIN).
