# Networking services (`crates/rbsvc-net` + `crates/rbserver/src/netface.rs`)

Eight services over the `rbnet` cores: `connectivity`, `vpn_management`, `netpolicy`, `netstats`, `wifi`, `ethernet`, `tethering`,
`network_management`. `rbsvc-net` owns the logic and the handlers (by AIDL method name); `rbserver::netface` plugs them into
the `TableFace`s (which keep answering the neutral value for methods nobody implements and log each once as `FACE ... NEUTRAL`).

```
 app (ConnectivityManager)  --binder-->  TableFace/NetFace --handlers--> NetSystem (one lock: ConnectivityService+Vpn, policy, stats, wifi, eth, teth)
                                                                    |  effects run OUTSIDE the lock:
   host (eth0 poll / push API) ---- host_network_changed ---------->|  Callback    -> IMessenger.send (rbabi-net::callback_message)
   timer thread (500 ms): tick + poll_host                          |  Netd(op)    -> Rbnetd::apply (rtnetlink) ; Rbnetd serves fwmarkd + dnsproxyd
                                                                    |  Policy ev.  -> INetworkPolicyListener (oneway)
                                                                    |  others      -> EffectSink (broadcasts, VPN consent dialog, bind VpnService...)
```

## API
* `NetSystem::new(env, sink, host, NetOptions)`, `start()` (Rbnetd, first host poll, timer), `faces()` (stand-alone `NetFace` binders: unimplemented
  methods throw `UnsupportedOperationException`), `rbsvc_net::install(env, sink, host, opts, register)` = new + start + register every face.
* `NetEnv` (= `rbnet::Host` + `package_of_uid`): permissions, package uid, uid owns package, `BIND_VPN_SERVICE` lookup, targetSdk >= Q.
  `OpenEnv` (default): uid 0/1000/2000 hold everything, apps the normal network permissions. `rbserver::netface::PkgPermEnv` is the real one
  (over `rbsvc_am::PackageQuery` / `PermissionQuery`); `system.rs` installs it with one line before the faces are built.
* `NetworkHost` (`snapshot() -> Vec<HostNetwork>`, the full set; missing = gone) and push API `NetSystem::host_network_changed / host_network_removed`.
  Default `Eth0Host`: the container's `eth0` (rtnetlink dumps of links/addresses/main-table routes, DNS + search domains from a resolv.conf, default
  ethernet / unmetered / validated); absent while the interface is missing, down or without a global address. The Rubisco host side overrides
  `transport` / `metered` / `ssid` (NetworkManager) or pushes several networks; the ranker applies ethernet > wifi > cellular.
* `EffectSink` (`LogSink` default, `RecordingSink` in tests): `StickyBroadcast` (CONNECTIVITY_ACTION), `ProxyChanged`, `RequestVpnConsent`,
  `BindVpnService` / `RevokeAndUnbindVpnService`, `VpnAppOp`, `StartAlwaysOnVpnService`, `VpnStatusChanged`. Nothing delivers broadcasts yet
  (rbserver's default sink logs): see "Open".

## rbandroid-vpnd / Rubisco host bridge
`NetSystem::vpn_status(user) -> VpnStatus` and `NetOptions::vpn_status_file` (JSON rewritten atomically on every `VpnStatusChanged`:
`connected, package, owner_uid, net_id, interface, session, addresses, routes, dns_servers, mtu, allow_bypass, always_on, lockdown`) replace
`dumpsys connectivity` + `pm list packages` + the bpf map writes (docs/core/rbnet.md section 6). rbserver: `RB_NET_VPN_STATUS=FILE`.
The host-forwarding rules are `NetdState::set_host_forwarding` (reachable through `NetSystem::rbnetd`).

## rbserver wiring (environment, read in `netface::build`)
`RB_NET_HOST=0` no default eth0 host (push only; `RB_NET_IFACE`, `RB_NET_RESOLV`); `RB_NET_KERNEL=1` apply netd operations to the kernel and create real
tun devices (CAP_NET_ADMIN: set by `rbinit` for the guest); `RB_NET_SOCKETS=DIR` serve `fwmarkd` + `dnsproxyd` there (`/dev/socket`);
`RB_NET_VPN_STATUS=FILE`. All off by default: outside the guest nothing changes a network, and a `fwmarkd` that cannot mark (no CAP_NET_ADMIN)
would make apps' `connect()` fail (the real libnetd_client treats an ABSENT server as success but an answering one that errors as an error).
`netface::net_system()` gives the `Arc<NetSystem>` (push API for the container manager).

## Per-interface state (methods: total / real handler)
* `connectivity` 95: 66 handlers (48 of 52 non-void methods answered for real; 18 void methods with real effect: release, global proxy, firewall,
  data saver, VPN lockdown ranges, keepalive errors...); the other voids accept and ignore. Neutral non-void: `getNetworkWatchlistConfigHash`,
  `getCompanionDeviceManagerProxyService`, `getRoutingCoordinatorService`, `isConnectivityServiceFeatureEnabledForTesting`. `UnsupportedOperationException`:
  `registerNetworkAgent`, `pendingRequestForNetwork`, `releasePendingNetworkRequest`, `pendingListenForNetwork`, `offerNetwork`, `unofferNetwork`,
  `setOemNetworkPreference`, `setProfileNetworkPreferences`, `startOrGetTestNetworkService`. Keepalives call `ISocketKeepaliveCallback.onError(ERROR_UNSUPPORTED = -30)`.
* `vpn_management` 29: 18 handlers (prepare, authorization, establish with a real tun, addresses, underlying networks, getVpnConfig, always-on, lockdown).
  `startVpnProfile` / `startLegacyVpn` throw; `provisionVpnProfile`, profile store, `getLegacyVpnInfo`, `updateLockdownVpn`, `setAppExclusionList` neutral.
* `netpolicy` 26: 17 handlers (uid policies feed `set_uid_blocked_reasons`, data saver, listeners with `onUidRulesChanged`/`onMeteredIfacesChanged`/
  `onRestrictBackgroundChanged`/`onUidPoliciesChanged`/`onBlockedReasonChanged`). Neutral: `getSubscriptionPlan`, `getSubscriptionPlansOwner`.
* `netstats` 18: 1 handler (`getMobileIfaces` = []). **Everything else neutral** (needs `NetworkStats` / `NetworkStatsHistory` / `DataUsageRequest` writers and an
  `INetworkStatsSession`); the core `NetworkStatsService` answers are ready.
* `wifi` 223: 16 handlers (state ENABLED, `getConnectionInfo` with `WifiInfo`, `getDhcpInfo`, empty scan/configured lists, locks, `getCurrentNetwork`).
  No wifi management. `network_management` 30: all neutral (A16 apps only call `setUidCleartextNetworkPolicy`, a void).
* `ethernet` 14: 9 handlers (interfaces, availability, setters throw). `addListener` is accepted but no `IEthernetServiceListener.onInterfaceStateChanged`
  is sent (needs `IpConfiguration`). `tethering` 12: all answer `TETHER_ERROR_UNSUPPORTED` (3) through the call's `IIntResultListener` / `IResultReceiver`.

## Tests
`cargo test -p rbsvc-net`: `tests/net.rs` 11 in-process (hand-built parcels as the Java proxies write them, fake `IMessenger`/listeners that decode the messages:
active network, default callback Available/LinkProperties/release, listen + Lost, request errors, unsupported, wifi, policy + listeners, tethering, ethernet,
VPN prepare/consent/establish/status/always-on, status file) and `tests/kernel.rs` 4 in a private netns (Eth0Host from the kernel + resolv.conf, resolv parsing, Rbnetd sockets +
base rule, a REAL tun + uid-range rules: that one needs `RBVM_MODULES=tun cargo test -p rbsvc-net --test kernel`, otherwise it skips with a message; it passes).
`cargo test -p rbserver --test netface --test e2e_net`: the table faces serve real answers; over the real binder driver (VM) a client's `Messenger` receives the
`Available` message through the driver. The in-process tests use `NetSystem::identity_override` (test seam: the caller identity of local calls).

## Open / UNVERIFIED
* Nothing is checked against a real Android 16 framework yet: the Messenger message (keys, order, `LocalNetworkInfo` null) and the parcels are from source.
* Broadcast delivery (CONNECTIVITY_ACTION sticky, PROXY_CHANGE), the VPN consent dialog, binding/unbinding the VpnService and AppOps need the activity manager
  (`EffectSink` is the seam; rbserver logs them). Without them `VpnService.prepare` returns an intent for `com.android.vpndialogs` and `establish()` works only after consent.
* `NetworkStats` family (netstats), Ethernet listener events, wifi `WifiInfo` fields beyond the head (`mTxLinkSpeed`, `mMaxSupported*`, `mApMloLinkId` defaults assumed 0/-1).
* `NetSystem` stores `Box<dyn TunDevice>` inside a mutex with an `unsafe impl Send` (documented in `sys.rs`): `rbnet::tun::TunDevice` should be `Send` upstream.
* The `tethering` roster descriptor slip noted in docs/core/rbnet.md (`roster.rs`: `android.net.IVpnManager`) is not mine to edit; the face is registered with `ITetheringConnector`.

## Update: netstats
`rbabi_net::stats` (`NetworkStats`, `NetworkStatsHistory`, `NetworkTemplate`, `DataUsageRequest`, `StatsResult`, `TrafficStatsRateLimitCacheConfig`; exact shapes, zero rows) and handlers for
`getDataLayerSnapshotForUid`, `getUidStatsForTransport`, `getUid/Iface/TotalStats`, `registerUsageCallback` (echoes the request with a new id), `registerNetworkStatsProvider`
(accepting `INetworkStatsProviderCallback`), `getRateLimitCacheConfig`, and a real `INetworkStatsSession` binder (summaries empty, histories empty with 1 h buckets, `getRelevantUids` = [], `close`).
`rbnet::tun::TunDevice` and `rbnet::vpn::Store` are now `Send` (the `unsafe` wrapper in `sys.rs` is gone).

## Guest network (`rbinit boot --net`, `RB_NET=1 run-stage.sh`; 2026-12-15)

The VM rig can give the guest a NIC on qemu's user-mode network (docs/VM.md "Network"; nothing on the host changes). With `--net` rbinit
(`crates/rbinit/src/net.rs`): brings `eth0` up in the VM's network namespace (10.0.2.15/24, default via 10.0.2.2, MTU 1500) through
`rbnet::rtnl`, writes `nameserver 10.0.2.3` to `/dev/rb-resolv.conf` in the Android root, makes `/dev/socket` writable for uid 1000 and
starts `rbserver` with `RB_NET_HOST=1 RB_NET_IFACE=eth0 RB_NET_RESOLV=/dev/rb-resolv.conf RB_NET_KERNEL=1 RB_NET_SOCKETS=/dev/socket
RB_NET_PROBE=default`. rbserver then owns the network exactly as on the phone, only the host side differs (`Eth0Host`, no NetworkManager):

* **Default Network**: `Eth0Host` reads addresses/routes/DNS back from the kernel and registers an ethernet network with ConnectivityService
  (INTERNET, NOT_METERED, NOT_ROAMING, ...); `Rbnetd` applies the netd operations (per-network table 1000+ifindex, ip rules, fwmark) to the kernel and
  serves `/dev/socket/fwmarkd` + `/dev/socket/dnsproxyd` (bionic's `getaddrinfo` goes through `dnsproxyd`: our `StubResolver` over UDP to 10.0.2.3).
  Bugs found by the first run with a NIC (both fixed, with tests): `NetworkAddRoute default via 10.0.2.2` was applied before the on-link route
  (ENETUNREACH in the per-network table; a kernel dump lists 0.0.0.0/0 first; `cs.rs` now emits on-link routes first, `Rtnl::apply` no longer aborts the
  plan at the first failing op), and `getNetworkCapabilities` / `getDefaultNetworkCapabilitiesForUser` ignored the trailing `callingAttributionTag`.
* **Validation (`NET_CAPABILITY_VALIDATED`)**: `rbnet::probe` is the HTTP part of `NetworkMonitor`: `GET captive_portal_http_url` (default
  `http://connectivitycheck.gstatic.com/generate_204`, no redirects, resolved through our resolver): **204 = validated**, other 200..399 = captive portal (reported as
  NOT validated; `NET_CAPABILITY_CAPTIVE_PORTAL` is not published), anything else / no answer = failed, retried 1,2,4..60 s. `Eth0Host::with_probe(ProbeSettings)`:
  the network is registered unvalidated, the verdict flips `VALIDATED` on the next 2 s poll (apps get `onCapabilitiesChanged`); a change of addresses/DNS
  re-evaluates. `Settings.Global.captive_portal_mode`: `RB_NET_CAPTIVE_PORTAL_MODE` (0 = ignore: validated without traffic, 1 prompt, 2 avoid; default 1);
  URL: `RB_NET_PROBE=URL` (`off` = the Host declares validated, the default outside the guest). Not implemented: the HTTPS probe (Android also accepts a network whose HTTPS probe
  passes), fallback URLs, partial connectivity, private DNS probes, reading the two settings from the SettingsProvider.
* **Consumers of the default network**: `NetSystem::watch_default_network(f)` (500 ms timer thread, outside every lock) with `DefaultNetwork {present, internet, validated,
  metered, roaming, cellular, wifi, ethernet}`. rbserver wires the job scheduler's connectivity constraint to it (`netface::wire_job_network`, docs/svc/misc.md).
* Smoke tests without Android: `flock .work/vm.lock tools/vm/run.sh --net target/debug/rbnetcheck` (DNS, probe: `Valid`). Unit tests: `rbnet::probe` (5),
  `rbsvc_net::host::probe_tests` (4), `tests/net.rs::default_network_watchers_follow_validation_and_removal`, `tests/cs.rs::on_link_routes_reach_netd_before_gateway_routes`.
