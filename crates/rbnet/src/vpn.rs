//! The VPN side of ConnectivityService: `Vpn.java` + `VpnManagerService.java` (IVpnManager).
//!
//! Flow of a `VpnService` app (what the framework does, and what answers each step):
//! 1. `VpnService.prepare(ctx)` -> `IVpnManager.prepareVpn(pkg, null, user)` ([`ConnectivityService::prepare_vpn`]).
//!    Not consented => `false`, the app gets the confirmation `Intent`, and this service emits
//!    `Effect::RequestVpnConsent{package}` so the shell can show its consent dialog (the real
//!    `VpnDialogs ConfirmDialog` would call `prepareVpn(null, pkg)` + `setVpnPackageAuthorization`).
//! 2. The user accepts => the Host calls [`ConnectivityService::vpn_consent_result`].
//! 3. `VpnService.Builder.establish()` -> `IVpnManager.establishVpn(VpnConfig)`
//!    ([`ConnectivityService::establish_vpn`]): creates the tun device, sets its addresses, binds the
//!    service, registers a VPN network (uid ranges, routes, DNS, transport VPN) with this
//!    ConnectivityService, and returns the tun fd.
//! 4. `protect(fd)` is `libnetd_client.protectFromVpn` -> `fwmarkd` (see [`crate::fwmarkd`]).
//! 5. The network disappears when the tun interface is removed ([`ConnectivityService::vpn_interface_removed`]),
//!    when the VPN is re-prepared by another app or revoked.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::OwnedFd;

use crate::caps::*;
use crate::consts::*;
use crate::cs::*;
use crate::host::*;
use crate::link::*;
use crate::model::*;
use crate::tun::TunHandle;

/// `VpnConfig.LEGACY_VPN`: the "no app VPN prepared" placeholder package.
pub const LEGACY_VPN: &str = "[Legacy VPN]";
/// `VpnManager.TYPE_VPN_NONE`.
pub const TYPE_VPN_NONE: i32 = -1;
/// `VPN_DEFAULT_SCORE` legacy int (telemetry only).
pub const VPN_DEFAULT_SCORE: i32 = 101;

/// Persistence behind the VPN settings (CORE_DESIGN item 5): plain strings by key.
pub trait Store: Send {
    fn read(&self, key: &str) -> Option<String>;
    fn write(&mut self, key: &str, value: &str);
}

/// In-memory [`Store`].
#[derive(Default, Debug, Clone)]
pub struct MemStore(pub BTreeMap<String, String>);

impl Store for MemStore {
    fn read(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
    fn write(&mut self, key: &str, value: &str) {
        self.0.insert(key.to_string(), value.to_string());
    }
}

/// A [`Store`] in a directory: one file per key (the key's `/` become `__`), written atomically (tmp + rename), so consent,
/// always-on and scope settings survive a restart of the system server.
#[derive(Debug, Clone)]
pub struct DirStore(pub std::path::PathBuf);

impl DirStore {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> DirStore {
        let d = dir.into();
        let _ = std::fs::create_dir_all(&d);
        DirStore(d)
    }
    fn path(&self, key: &str) -> std::path::PathBuf {
        // keys are `vpn/consent/0`, `vpn/exclusion/0/org.pkg`: never a path escape
        self.0.join(key.replace(['/', '\\'], "__").replace("..", "_"))
    }
}

impl Store for DirStore {
    fn read(&self, key: &str) -> Option<String> {
        std::fs::read_to_string(self.path(key)).ok()
    }
    fn write(&mut self, key: &str, value: &str) {
        let p = self.path(key);
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, value).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// Who a VPN session's traffic is offered to (the Rubisco addition to `Vpn.java`).
///
/// * `AndroidOnly` (the default, and what every Android phone does): the tunnel carries the uids of its `VpnConfig` (Android apps).
/// * `System`: the whole Rubisco OS (Linux apps, the shell, system daemons) goes through the tunnel too: `rbvpn` installs the host
///   side. Moving to `System` is a privilege escalation of the VPN app (it sees all the device's traffic) and needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PartialOrd, Ord, Hash)]
pub enum VpnScope {
    #[default]
    AndroidOnly,
    System,
}

impl VpnScope {
    pub fn as_str(self) -> &'static str {
        match self {
            VpnScope::AndroidOnly => "android-only",
            VpnScope::System => "system",
        }
    }
    pub fn parse(s: &str) -> Option<VpnScope> {
        match s {
            "android-only" | "android_only" | "android" => Some(VpnScope::AndroidOnly),
            "system" => Some(VpnScope::System),
            _ => None,
        }
    }
}

/// Where a scope change comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeAuthority {
    /// The user decided in the trusted shell UI (or the shell's own prompt just returned "accepted").
    User,
    /// Anyone else (a D-Bus client, the CLI): moving to `System` needs the user's consent first.
    Unconfirmed,
}

/// What `set_vpn_scope` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeOutcome {
    Applied,
    /// A consent request was raised (`Effect::RequestVpnScopeConsent`); the answer comes with `vpn_scope_consent_result`.
    NeedsConsent,
}

/// `com.android.internal.net.VpnConfig` (parcel order: user, interfaze, session, mtu, addresses,
/// routes, dnsServers, searchDomains, allowedApplications, disallowedApplications, configureIntent,
/// startTime, legacy, blocking, allowBypass, allowIPv4, allowIPv6, isMetered,
/// requiresInternetValidation, excludeLocalRoutes, underlyingNetworks, proxyInfo).
#[derive(Debug, Clone, PartialEq)]
pub struct VpnConfig {
    /// On input: the VpnService class name; after `establish`: the package.
    pub user: String,
    pub interfaze: Option<String>,
    pub session: Option<String>,
    pub mtu: i32,
    pub addresses: Vec<LinkAddress>,
    pub routes: Vec<RouteInfo>,
    pub dns_servers: Option<Vec<String>>,
    pub search_domains: Option<Vec<String>>,
    pub allowed_applications: Option<Vec<String>>,
    pub disallowed_applications: Option<Vec<String>>,
    pub start_time: i64,
    pub legacy: bool,
    pub blocking: bool,
    pub allow_bypass: bool,
    pub allow_ipv4: bool,
    pub allow_ipv6: bool,
    pub is_metered: bool,
    pub requires_internet_validation: bool,
    pub exclude_local_routes: bool,
    pub underlying_networks: Option<Vec<Network>>,
    pub proxy_info: Option<ProxyInfo>,
}

impl VpnConfig {
    /// `new VpnConfig()` defaults (mtu -1, startTime -1, isMetered true).
    pub fn new(service_class: &str) -> VpnConfig {
        VpnConfig {
            user: service_class.into(),
            interfaze: None,
            session: None,
            mtu: -1,
            addresses: Vec::new(),
            routes: Vec::new(),
            dns_servers: None,
            search_domains: None,
            allowed_applications: None,
            disallowed_applications: None,
            start_time: -1,
            legacy: false,
            blocking: false,
            allow_bypass: false,
            allow_ipv4: false,
            allow_ipv6: false,
            is_metered: true,
            requires_internet_validation: false,
            exclude_local_routes: false,
            underlying_networks: None,
            proxy_info: None,
        }
    }
}

/// Per-user VPN state (`Vpn`).
#[derive(Debug, Clone)]
pub struct Vpn {
    pub user_id: i32,
    /// The prepared package (`mPackage`), `LEGACY_VPN` when none.
    pub package: String,
    /// `mOwnerUID` (-1 when no package is prepared).
    pub owner_uid: i32,
    pub config: Option<VpnConfig>,
    pub interface: Option<String>,
    pub always_on: bool,
    pub lockdown: bool,
    pub lockdown_allowlist: Vec<String>,
    pub detailed_state: DetailedState,
    /// The ConnectivityService network of the current agent.
    pub net_id: Option<i32>,
    /// The `VpnService` class bound by `establish` (`mConnection`).
    pub connection_class: Option<String>,
    pub package_targets_q: bool,
    /// `mBlockedUidsAsToldToConnectivity`.
    pub blocked_told: Vec<UidRange>,
    /// Packages the user consented to (`OP_ACTIVATE_VPN == MODE_ALLOWED`).
    pub consented: BTreeSet<String>,
    /// Consent dialogs requested but not answered yet.
    pub pending_consent: BTreeSet<String>,
    /// Who the running session is offered to (reset to `AndroidOnly` whenever the session or the prepared package changes).
    pub scope: VpnScope,
    /// Packages the user allowed to route the whole device ("always for this app"); persisted.
    pub scope_consented: BTreeSet<String>,
    /// System-scope consent requests raised and not answered yet.
    pub pending_scope_consent: BTreeSet<String>,
    /// `setAppExclusionList`: apps that never use a package's VPN (persisted per VPN package).
    pub app_exclusions: BTreeMap<String, Vec<String>>,
}

impl Vpn {
    pub fn new(user_id: i32) -> Vpn {
        Vpn {
            user_id,
            package: LEGACY_VPN.to_string(),
            owner_uid: -1,
            config: None,
            interface: None,
            always_on: false,
            lockdown: false,
            lockdown_allowlist: Vec::new(),
            detailed_state: DetailedState::Disconnected,
            net_id: None,
            connection_class: None,
            package_targets_q: false,
            blocked_told: Vec::new(),
            consented: BTreeSet::new(),
            pending_consent: BTreeSet::new(),
            scope: VpnScope::AndroidOnly,
            scope_consented: BTreeSet::new(),
            pending_scope_consent: BTreeSet::new(),
            app_exclusions: BTreeMap::new(),
        }
    }
    fn is_running(&self) -> bool {
        self.net_id.is_some() && self.interface.is_some()
    }
}

/// A typed snapshot of a running VPN for the host side (it replaces scraping `dumpsys connectivity`
/// and `pm list packages --uid` in rbandroid-vpnd).
#[derive(Debug, Clone, PartialEq)]
pub struct VpnStatus {
    pub user_id: i32,
    pub package: String,
    pub owner_uid: i32,
    pub net_id: i32,
    pub interface: String,
    pub session: Option<String>,
    pub addresses: Vec<LinkAddress>,
    /// Prefixes the tunnel carries (`RouteInfo` destinations of unicast routes).
    pub routes: Vec<IpPrefix>,
    pub dns_servers: Vec<std::net::IpAddr>,
    pub mtu: i32,
    pub allow_bypass: bool,
    pub always_on: bool,
    pub lockdown: bool,
    /// Who the session is offered to (see [`VpnScope`]).
    pub scope: VpnScope,
    /// `VpnConfig.startTime` (ms since the network system started).
    pub start_time_ms: i64,
    /// The uids the VPN network applies to (`NetworkCapabilities.getUids`).
    pub uid_ranges: Vec<UidRange>,
    /// `allowBypass && !lockdown`.
    pub bypassable: bool,
    /// A system-scope consent request is open.
    pub scope_pending: bool,
    pub search_domains: Vec<String>,
}

/// `Vpn.createUidRangeForUser`.
pub fn uid_range_for_user(user_id: i32) -> UidRange {
    UidRange::for_user(user_id)
}

/// `Vpn.addUserToRanges` (Vpn.java:1960): uid ranges of one user, restricted to the allowed
/// applications, or all but the disallowed ones. `uids_of` maps the package list to the sorted,
/// deduplicated uids (apps plus their SDK sandbox uids).
pub fn user_ranges(user_id: i32, allowed: Option<&[i32]>, disallowed: Option<&[i32]>) -> Vec<UidRange> {
    let mut ranges: Vec<UidRange> = Vec::new();
    if let Some(a) = allowed {
        let (mut start, mut stop) = (-1i64, -1i64);
        for &uid in a {
            let uid = uid as i64;
            if start == -1 {
                start = uid;
            } else if uid != stop + 1 {
                ranges.push(UidRange { start: start as i32, stop: stop as i32 });
                start = uid;
            }
            stop = uid;
        }
        if start != -1 {
            ranges.push(UidRange { start: start as i32, stop: stop as i32 });
        }
    } else if let Some(d) = disallowed {
        let user = uid_range_for_user(user_id);
        let mut start = user.start as i64;
        for &uid in d {
            let uid = uid as i64;
            if uid == start {
                start += 1;
            } else {
                ranges.push(UidRange { start: start as i32, stop: (uid - 1) as i32 });
                start = uid + 1;
            }
        }
        if start <= user.stop as i64 {
            ranges.push(UidRange { start: start as i32, stop: user.stop });
        }
    } else {
        ranges.push(uid_range_for_user(user_id));
    }
    ranges
}

impl ConnectivityService {
    fn vpn_entry(&mut self, user_id: i32) -> &mut Vpn {
        self.vpns.entry(user_id).or_insert_with(|| Vpn::new(user_id))
    }

    /// The running VPN of a user (connected network + interface), if any.
    pub fn vpn_status(&self, user_id: i32) -> Option<VpnStatus> {
        let v = self.vpns.get(&user_id)?;
        let (net_id, iface, cfg) = (v.net_id?, v.interface.clone()?, v.config.as_ref()?);
        let lp = self.networks.get(&net_id)?.lp.clone();
        Some(VpnStatus {
            user_id,
            package: v.package.clone(),
            owner_uid: v.owner_uid,
            net_id,
            interface: iface,
            session: cfg.session.clone(),
            addresses: lp.link_addresses.clone(),
            routes: lp.routes.iter().filter(|r| r.route_type == RTN_UNICAST).map(|r| r.destination).collect(),
            dns_servers: lp.dns_servers.clone(),
            mtu: cfg.mtu,
            allow_bypass: cfg.allow_bypass,
            always_on: v.always_on,
            lockdown: v.lockdown,
            scope: v.scope,
            start_time_ms: cfg.start_time,
            uid_ranges: self.networks.get(&net_id).and_then(|n| n.declared_caps.uids.clone()).unwrap_or_default(),
            bypassable: cfg.allow_bypass && !v.lockdown,
            scope_pending: v.pending_scope_consent.contains(&v.package),
            search_domains: lp.domains.as_deref().map(|d| d.split_whitespace().map(str::to_string).collect()).unwrap_or_default(),
        })
    }

    /// Every user's running VPN (the shell lists them; Rubisco has one device user, so normally zero or one).
    pub fn vpn_statuses(&self) -> Vec<VpnStatus> {
        self.vpns.keys().filter_map(|u| self.vpn_status(*u)).collect()
    }

    /// Read-only view of a user's VPN state.
    pub fn vpn(&self, user_id: i32) -> Option<&Vpn> {
        self.vpns.get(&user_id)
    }

    /// `VpnManagerService.onUserStart` + `Vpn.loadAlwaysOnPackage` + consent from the store.
    /// Emits `StartAlwaysOnVpnService` for an always-on package.
    pub fn vpn_user_start(&mut self, host: &dyn Host, user_id: i32) {
        let consent_key = format!("vpn/consent/{user_id}");
        let consented: BTreeSet<String> =
            self.store.read(&consent_key).map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        let always = self.store.read(&format!("vpn/always_on/{user_id}"));
        let scope_ok: BTreeSet<String> =
            self.store.read(&format!("vpn/scope/{user_id}")).map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        let excl_pkgs: Vec<String> =
            self.store.read(&format!("vpn/exclusion_pkgs/{user_id}")).map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        let exclusions: BTreeMap<String, Vec<String>> = excl_pkgs
            .into_iter()
            .map(|p| {
                let l = self.store.read(&format!("vpn/exclusion/{user_id}/{p}")).map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
                (p, l)
            })
            .collect();
        let v = self.vpn_entry(user_id);
        v.consented = consented;
        v.scope_consented = scope_ok;
        v.app_exclusions = exclusions;
        if let Some(s) = always {
            // "package\nlockdown(0|1)\nallowlist,comma,separated"
            let mut l = s.lines();
            let pkg = l.next().unwrap_or("").to_string();
            let lockdown = l.next() == Some("1");
            let allow: Vec<String> = l.next().unwrap_or("").split(',').filter(|x| !x.is_empty()).map(str::to_string).collect();
            if !pkg.is_empty() && host.package_uid(&pkg, user_id).is_some() {
                self.set_always_on_internal(host, user_id, Some(&pkg), lockdown, Some(allow));
                self.push(Effect::StartAlwaysOnVpnService { package: pkg, user_id });
            }
        }
    }

    fn save_consent(&mut self, user_id: i32) {
        let s: Vec<String> = self.vpns[&user_id].consented.iter().cloned().collect();
        self.store.write(&format!("vpn/consent/{user_id}"), &s.join("\n"));
    }

    fn save_always_on(&mut self, user_id: i32) {
        let v = &self.vpns[&user_id];
        let s = if v.always_on {
            format!("{}\n{}\n{}", v.package, if v.lockdown { 1 } else { 0 }, v.lockdown_allowlist.join(","))
        } else {
            String::new()
        };
        self.store.write(&format!("vpn/always_on/{user_id}"), &s);
    }

    fn enforce_cross_user(&self, host: &dyn Host, c: &Caller, user_id: i32) -> NetResult<()> {
        if c.user_id() == user_id
            || host.check_permission("android.permission.INTERACT_ACROSS_USERS_FULL", c.pid, c.uid)
            || host.check_permission("android.permission.INTERACT_ACROSS_USERS", c.pid, c.uid)
        {
            Ok(())
        } else {
            Err(NetError::Security(format!("Calling uid {} cannot act on user {}", c.uid, user_id)))
        }
    }

    /// `enforceControlPermissionOrInternalCaller`: CONTROL_VPN or a system caller.
    fn enforce_control(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        if host.check_permission(PERM_CONTROL_VPN, c.pid, c.uid) || c.uid == SYSTEM_UID || c.uid == ROOT_UID {
            Ok(())
        } else {
            Err(NetError::Security(format!("Neither user {} nor current process has {}.", c.uid, PERM_CONTROL_VPN)))
        }
    }

    fn verify_calling_uid_and_package(&self, host: &dyn Host, c: &Caller, package: &str) -> NetResult<()> {
        if host.package_uid(package, c.user_id()) != Some(c.uid) {
            return Err(NetError::Security("Failed to verify package".into()));
        }
        Ok(())
    }

    fn throw_if_lockdown_enabled(&self) -> NetResult<()> {
        // mLockdownEnabled (legacy lockdown VPN profile in the keystore) is not supported here.
        Ok(())
    }

    fn is_current_prepared_package(&self, host: &dyn Host, user_id: i32, package: &str) -> bool {
        let v = &self.vpns[&user_id];
        let uid = host.package_uid(package, user_id).unwrap_or(-1);
        uid == v.owner_uid && v.package == package
    }

    /// `IVpnManager.prepareVpn(oldPackage, newPackage, userId)` = `Vpn.prepare`.
    ///
    /// * `old` set, `new` None: an app calling `VpnService.prepare()`: true when it may establish;
    /// * `old` None, `new` set: the confirmation dialog preparing `new` (needs CONTROL_VPN or a system caller);
    /// * both None: always true.
    pub fn prepare_vpn(&mut self, host: &dyn Host, c: &Caller, old: Option<&str>, new: Option<&str>, user_id: i32) -> NetResult<bool> {
        self.enforce_cross_user(host, c, user_id)?;
        self.throw_if_lockdown_enabled()?;
        self.vpn_entry(user_id);
        // Except for Settings and VpnDialogs, the caller must match one of the packages (b/191382886).
        if !host.check_permission(PERM_CONTROL_VPN, c.pid, c.uid) {
            if let Some(o) = old {
                self.verify_calling_uid_and_package(host, c, o)?;
            }
            if let Some(n) = new {
                self.verify_calling_uid_and_package(host, c, n)?;
            }
        }
        if let Some(old) = old {
            let always_on = self.vpns[&user_id].always_on;
            // Stop an existing always-on VPN from being dethroned by other apps.
            if always_on && !self.is_current_prepared_package(host, user_id, old) {
                return Ok(false);
            }
            if !self.is_current_prepared_package(host, user_id, old) {
                // The package doesn't match: false (to obtain user consent) unless it is pre-consented.
                if old != LEGACY_VPN && self.vpns[&user_id].consented.contains(old) {
                    self.prepare_internal(host, user_id, old);
                    return Ok(true);
                }
                if old != LEGACY_VPN && host.package_uid(old, user_id).is_some() && self.vpns.get_mut(&user_id).unwrap().pending_consent.insert(old.to_string()) {
                    self.push(Effect::RequestVpnConsent { package: old.to_string(), user_id });
                }
                return Ok(false);
            } else if old != LEGACY_VPN && !self.vpns[&user_id].consented.contains(old) {
                // Currently prepared VPN is revoked, so unprepare it and return false.
                self.prepare_internal(host, user_id, LEGACY_VPN);
                if self.vpns.get_mut(&user_id).unwrap().pending_consent.insert(old.to_string()) {
                    self.push(Effect::RequestVpnConsent { package: old.to_string(), user_id });
                }
                return Ok(false);
            }
        }
        // Return true if we do not need to revoke.
        match new {
            None => return Ok(true),
            Some(n) if n != LEGACY_VPN && self.is_current_prepared_package(host, user_id, n) => return Ok(true),
            _ => {}
        }
        let new = new.unwrap();
        // Check that the caller is authorized.
        self.enforce_control(host, c)?;
        if self.vpns[&user_id].always_on && !self.is_current_prepared_package(host, user_id, new) {
            return Ok(false);
        }
        self.prepare_internal(host, user_id, new);
        Ok(true)
    }

    /// `Vpn.prepareInternal`: reset the interface and connection, switch the prepared package and
    /// the netd protect allowance.
    fn prepare_internal(&mut self, host: &dyn Host, user_id: i32, new_package: &str) {
        // Reset the interface.
        if self.vpns[&user_id].interface.is_some() {
            self.agent_disconnect(user_id);
            let iface = self.vpns.get_mut(&user_id).unwrap().interface.take().unwrap();
            self.tun.reset(&iface);
            self.reset_vpn_network_capabilities(user_id);
        }
        // Revoke the connection.
        if self.vpns[&user_id].connection_class.is_some() {
            let (pkg, uid) = {
                let v = &self.vpns[&user_id];
                (v.package.clone(), v.owner_uid)
            };
            self.push(Effect::RevokeAndUnbindVpnService { package: pkg.clone(), user_id });
            self.push(Effect::VpnAppOp { package: pkg, uid, started: false });
            self.cleanup_vpn_state(user_id);
        }
        let old_uid = self.vpns[&user_id].owner_uid;
        self.push(Effect::Netd(NetdOp::NetworkSetProtect { uid: old_uid, allow: false }));
        let uid = host.package_uid(new_package, user_id).unwrap_or(-1);
        let targets_q = host.targets_at_least_q(new_package);
        {
            let v = self.vpns.get_mut(&user_id).unwrap();
            v.package = new_package.to_string();
            v.owner_uid = uid;
            v.package_targets_q = targets_q;
            v.config = None;
            v.scope = VpnScope::AndroidOnly;
            v.pending_scope_consent.clear();
        }
        self.push(Effect::Netd(NetdOp::NetworkSetProtect { uid, allow: true }));
        self.update_vpn_state(user_id, DetailedState::Disconnected);
        let lockdown = self.vpns[&user_id].lockdown;
        self.set_vpn_forced(host, user_id, lockdown);
    }

    fn reset_vpn_network_capabilities(&mut self, _user_id: i32) {
        // The capabilities live in the registered agent; on disconnect the agent is gone.
    }

    fn cleanup_vpn_state(&mut self, user_id: i32) {
        self.agent_disconnect(user_id);
        let v = self.vpns.get_mut(&user_id).unwrap();
        v.config = None;
        v.interface = None;
        v.connection_class = None;
        v.scope = VpnScope::AndroidOnly;
        v.pending_scope_consent.clear();
    }

    /// `agentDisconnect()` = `updateState(DISCONNECTED)`: unregister the network agent.
    fn agent_disconnect(&mut self, user_id: i32) {
        if let Some(id) = self.vpns.get_mut(&user_id).and_then(|v| v.net_id.take()) {
            self.disconnect_and_destroy(id);
        }
        self.update_vpn_state(user_id, DetailedState::Disconnected);
    }

    fn update_vpn_state(&mut self, user_id: i32, st: DetailedState) {
        let (pkg, was) = {
            let v = &self.vpns[&user_id];
            (v.package.clone(), v.detailed_state)
        };
        self.vpns.get_mut(&user_id).unwrap().detailed_state = st;
        if was != st {
            let connected = st == DetailedState::Connected;
            self.push(Effect::VpnStatusChanged { package: if pkg == LEGACY_VPN { None } else { Some(pkg) }, connected });
        }
    }

    /// `IVpnManager.setVpnPackageAuthorization(package, userId, vpnType)` = `Vpn.setPackageAuthorization`:
    /// `TYPE_VPN_SERVICE` grants the consent (`OP_ACTIVATE_VPN` allowed), `TYPE_VPN_NONE` revokes it.
    pub fn set_vpn_package_authorization(&mut self, host: &dyn Host, c: &Caller, package: &str, user_id: i32, vpn_type: i32) -> NetResult<()> {
        self.enforce_cross_user(host, c, user_id)?;
        self.vpn_entry(user_id);
        self.enforce_control(host, c)?;
        if host.package_uid(package, user_id).is_none() || package == LEGACY_VPN {
            return Ok(()); // "Authorization for nonexistent packages can't be updated."
        }
        match vpn_type {
            TYPE_VPN_NONE => {
                self.vpns.get_mut(&user_id).unwrap().consented.remove(package);
            }
            TYPE_VPN_SERVICE => {
                self.vpns.get_mut(&user_id).unwrap().consented.insert(package.to_string());
            }
            _ => return Ok(()), // PLATFORM: IKEv2 profiles are not supported; LEGACY: false.
        }
        self.vpns.get_mut(&user_id).unwrap().pending_consent.remove(package);
        self.save_consent(user_id);
        Ok(())
    }

    /// The shell's answer to `Effect::RequestVpnConsent`: grant (consent + prepare the package, what
    /// `ConfirmDialog` does) or deny (no consent; the app's `prepare()` stays false).
    pub fn vpn_consent_result(&mut self, host: &dyn Host, user_id: i32, package: &str, granted: bool) {
        self.vpn_entry(user_id);
        self.vpns.get_mut(&user_id).unwrap().pending_consent.remove(package);
        if !granted || host.package_uid(package, user_id).is_none() {
            return;
        }
        self.vpns.get_mut(&user_id).unwrap().consented.insert(package.to_string());
        self.save_consent(user_id);
        let always_on = self.vpns[&user_id].always_on;
        if !always_on || self.is_current_prepared_package(host, user_id, package) {
            self.prepare_internal(host, user_id, package);
        }
    }

    /// `Vpn.makeLinkProperties`.
    fn make_vpn_link_properties(&self, v: &Vpn) -> LinkProperties {
        let cfg = v.config.as_ref().expect("config");
        let mut allow4 = cfg.allow_ipv4;
        let mut allow6 = cfg.allow_ipv6;
        let mut lp = LinkProperties::new();
        lp.set_interface_name(v.interface.as_deref().unwrap_or(""));
        for a in &cfg.addresses {
            lp.add_link_address(*a);
            allow4 |= a.is_ipv4();
            allow6 |= a.is_ipv6();
        }
        for r in &cfg.routes {
            let _ = lp.add_route(r.clone());
            if r.route_type == RTN_UNICAST {
                allow4 |= r.destination.is_ipv4();
                allow6 |= r.destination.is_ipv6();
            }
        }
        if let Some(d) = &cfg.dns_servers {
            for s in d {
                if let Ok(a) = s.parse() {
                    lp.add_dns_server(a);
                    let a: std::net::IpAddr = a;
                    allow4 |= a.is_ipv4();
                    allow6 |= a.is_ipv6();
                }
            }
        }
        lp.http_proxy = cfg.proxy_info.clone();
        if !allow4 {
            let _ = lp.add_route(RouteInfo { destination: IpPrefix::default_v4(), gateway: None, interface: None, route_type: RTN_UNREACHABLE, mtu: 0 });
        }
        if !allow6 {
            let _ = lp.add_route(RouteInfo { destination: IpPrefix::default_v6(), gateway: None, interface: None, route_type: RTN_UNREACHABLE, mtu: 0 });
        }
        let domains = cfg.search_domains.as_ref().map(|d| d.join(" ")).unwrap_or_default();
        lp.set_domains(Some(domains.trim()));
        if cfg.mtu > 0 {
            lp.mtu = cfg.mtu;
        }
        lp
    }

    /// `getAppsUids`: uids of the packages plus their SDK sandbox uids, sorted, deduplicated.
    fn apps_uids(host: &dyn Host, packages: &[String], user_id: i32) -> Vec<i32> {
        let mut s = BTreeSet::new();
        for p in packages {
            if let Some(uid) = host.package_uid(p, user_id) {
                s.insert(uid);
                let app_id = uid % PER_USER_RANGE;
                if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
                    // Process.toSdkSandboxUid
                    s.insert(uid + (FIRST_SDK_SANDBOX_UID - FIRST_APPLICATION_UID));
                }
            }
        }
        s.into_iter().collect()
    }

    /// `agentConnect()`: build capabilities + link properties, register the VPN network.
    fn vpn_agent_connect(&mut self, host: &dyn Host, user_id: i32) -> i32 {
        let (cfg, owner, pkg, targets_q, lockdown, iface, mut underlying_cfg) = {
            let v = &self.vpns[&user_id];
            (v.config.clone().unwrap(), v.owner_uid, v.package.clone(), v.package_targets_q, v.lockdown, v.interface.clone().unwrap(), None::<Vec<Network>>)
        };
        underlying_cfg = cfg.underlying_networks.clone().or(underlying_cfg);
        let lp = self.make_vpn_link_properties(&self.vpns[&user_id]);
        let bypassable = cfg.allow_bypass && !lockdown;
        self.update_vpn_state(user_id, DetailedState::Connecting);
        // Capabilities (Vpn constructor + agentConnect).
        let mut nc = NetworkCapabilities::new();
        nc.add_transport_type(TRANSPORT_VPN);
        nc.remove_capability(NET_CAPABILITY_NOT_VPN);
        nc.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
        nc.add_capability(NET_CAPABILITY_INTERNET);
        nc.owner_uid = owner;
        nc.administrator_uids = vec![owner];
        let allowed = cfg.allowed_applications.as_ref().map(|a| Self::apps_uids(host, a, user_id));
        // `setAppExclusionList`: the user's per-app exclusions add to what the app itself disallowed (never to an allow-list VPN)
        let excluded = self.vpns[&user_id].app_exclusions.get(&pkg).filter(|l| !l.is_empty());
        let disallowed = match (&cfg.disallowed_applications, excluded, &cfg.allowed_applications) {
            (d, Some(e), None) => {
                let mut all: Vec<String> = d.clone().unwrap_or_default();
                all.extend(e.iter().cloned());
                Some(Self::apps_uids(host, &all, user_id))
            }
            (Some(d), _, _) => Some(Self::apps_uids(host, d, user_id)),
            _ => None,
        };
        nc.set_uids(Some(user_ranges(user_id, allowed.as_deref(), disallowed.as_deref())));
        nc.transport_info = Some(VpnTransportInfo {
            vpn_type: TYPE_VPN_SERVICE,
            session_id: cfg.session.clone(),
            bypassable,
            long_lived_tcp_connections_expensive: false,
        });
        // Only apps targeting Q and above can explicitly declare themselves as metered.
        if targets_q && cfg.is_metered {
            nc.remove_capability(NET_CAPABILITY_NOT_METERED);
        } else {
            nc.add_capability(NET_CAPABILITY_NOT_METERED);
        }
        nc.underlying_networks = underlying_cfg.clone();
        let _ = pkg;
        let id = self.register_agent(AgentKind::Vpn(user_id), nc, lp, TYPE_VPN, true, bypassable, cfg.exclude_local_routes);
        if let Some(n) = self.networks.get_mut(&id) {
            n.declared_underlying = underlying_cfg;
            n.info.extra_info = Some(format!("VPN:{}", self.vpns[&user_id].package));
        }
        // Underlying networks were set after registration; recompute the derived capabilities.
        self.refresh_vpn_capabilities();
        let _ = iface;
        self.vpns.get_mut(&user_id).unwrap().net_id = Some(id);
        self.update_vpn_state(user_id, DetailedState::Connected);
        id
    }

    /// `Vpn.establish` / `IVpnManager.establishVpn(VpnConfig)`: `Ok(None)` is the Java `null` (not
    /// prepared by the caller, or consent revoked).
    pub fn establish_vpn(&mut self, host: &dyn Host, c: &Caller, mut config: VpnConfig) -> NetResult<Option<TunHandle>> {
        self.throw_if_lockdown_enabled()?;
        let user_id = c.user_id();
        self.vpn_entry(user_id);
        let (owner, package) = {
            let v = &self.vpns[&user_id];
            (v.owner_uid, v.package.clone())
        };
        // Check if the caller is already prepared.
        if c.uid != owner {
            return Ok(None);
        }
        // Check to ensure consent hasn't been revoked since we were prepared.
        if !self.vpns[&user_id].consented.contains(&package) {
            return Ok(None);
        }
        // Check if the service is properly declared.
        match host.vpn_service_permission(&package, &config.user, user_id) {
            None => return Err(NetError::Security(format!("Cannot find {}", config.user))),
            Some(p) if p != PERM_BIND_VPN_SERVICE => {
                return Err(NetError::Security(format!("{} does not require {}", config.user, PERM_BIND_VPN_SERVICE)));
            }
            _ => {}
        }
        // Save the old state in case we need to go back.
        let old_config = self.vpns[&user_id].config.clone();
        let old_interface = self.vpns[&user_id].interface.clone();
        let old_connection = self.vpns[&user_id].connection_class.clone();
        let old_net = self.vpns[&user_id].net_id;
        // Configure the interface. Abort if any of these steps fails.
        let tun = self.tun.create(config.mtu).map_err(|e| NetError::IllegalState(format!("cannot create tun: {e}")))?;
        let n_addr = self.tun.set_addresses(&tun.name, &config.addresses).unwrap_or(0);
        if n_addr < 1 {
            self.tun.reset(&tun.name);
            return Err(NetError::IllegalArgument("At least one address must be specified".into()));
        }
        let service_class = config.user.clone();
        self.push(Effect::BindVpnService { package: package.clone(), class: service_class.clone(), user_id });
        {
            let v = self.vpns.get_mut(&user_id).unwrap();
            v.connection_class = Some(service_class);
            v.interface = Some(tun.name.clone());
            config.user = package.clone();
            config.interfaze = Some(tun.name.clone());
            config.start_time = self.now_ms as i64;
            v.config = Some(config.clone());
        }
        // Seamless handover first, else a new network agent (keep the old one until the new is up).
        let seamless = match (&old_config, old_net) {
            (Some(oc), Some(net)) if self.networks.contains_key(&net) => self.try_update_link_properties_in_place(user_id, net, oc),
            _ => false,
        };
        if seamless {
            if old_config.as_ref().unwrap().underlying_networks != config.underlying_networks {
                self.set_vpn_underlying(user_id, config.underlying_networks.clone());
            }
        } else {
            self.vpns.get_mut(&user_id).unwrap().net_id = None;
            self.update_vpn_state(user_id, DetailedState::Connecting);
            self.vpn_agent_connect(host, user_id);
            if let Some(old) = old_net {
                self.disconnect_and_destroy(old);
            }
        }
        if old_connection.is_some() {
            self.push(Effect::RevokeAndUnbindVpnService { package: package.clone(), user_id });
        }
        if let Some(oi) = old_interface {
            if Some(&oi) != Some(&tun.name) {
                self.tun.reset(&oi);
            }
        }
        self.tun.set_blocking(&tun.fd, config.blocking);
        if old_net != self.vpns[&user_id].net_id {
            self.push(Effect::VpnAppOp { package, uid: owner, started: true });
        }
        Ok(Some(tun))
    }

    /// `updateLinkPropertiesInPlaceIfPossible`.
    fn try_update_link_properties_in_place(&mut self, user_id: i32, net_id: i32, old: &VpnConfig) -> bool {
        let cfg = self.vpns[&user_id].config.clone().unwrap();
        if old.allow_bypass != cfg.allow_bypass {
            return false;
        }
        if old.allowed_applications != cfg.allowed_applications || old.disallowed_applications != cfg.disallowed_applications {
            return false;
        }
        let lp = self.make_vpn_link_properties(&self.vpns[&user_id]);
        self.update_agent_link_properties(net_id, lp);
        true
    }

    fn set_vpn_underlying(&mut self, user_id: i32, nets: Option<Vec<Network>>) {
        if let Some(id) = self.vpns[&user_id].net_id {
            if let Some(n) = self.networks.get_mut(&id) {
                n.declared_underlying = nets.clone();
                let mut d = n.declared_caps.clone();
                d.underlying_networks = nets;
                self.update_agent_capabilities(id, d);
            }
        }
    }

    /// `Vpn.addAddress`: only the established owner may.
    pub fn add_vpn_address(&mut self, c: &Caller, address: &str, prefix_length: u8) -> bool {
        self.change_vpn_address(c, address, prefix_length, true)
    }
    /// `Vpn.removeAddress`.
    pub fn remove_vpn_address(&mut self, c: &Caller, address: &str, prefix_length: u8) -> bool {
        self.change_vpn_address(c, address, prefix_length, false)
    }
    fn change_vpn_address(&mut self, c: &Caller, address: &str, prefix: u8, add: bool) -> bool {
        let user_id = c.user_id();
        let Some(v) = self.vpns.get(&user_id) else { return false };
        if !(v.is_running() && c.uid == v.owner_uid) {
            return false;
        }
        let Ok(a) = address.parse::<std::net::IpAddr>() else { return false };
        let iface = v.interface.clone().unwrap();
        let ok = if add { self.tun.add_address(&iface, a, prefix) } else { self.tun.del_address(&iface, a, prefix) };
        let net = v.net_id.unwrap();
        // The config's address list follows (doSendLinkProperties(makeLinkProperties())).
        {
            let v = self.vpns.get_mut(&user_id).unwrap();
            let cfg = v.config.as_mut().unwrap();
            let la = LinkAddress::new(a, prefix);
            if add {
                if !cfg.addresses.contains(&la) {
                    cfg.addresses.push(la);
                }
            } else {
                cfg.addresses.retain(|x| !(x.address == a && x.prefix_length == prefix));
            }
        }
        let lp = self.make_vpn_link_properties(&self.vpns[&user_id]);
        self.update_agent_link_properties(net, lp);
        ok
    }

    /// `Vpn.setUnderlyingNetworks` (IVpnManager.setUnderlyingNetworksForVpn): only the established owner.
    pub fn set_underlying_networks_for_vpn(&mut self, c: &Caller, networks: Option<Vec<Network>>) -> bool {
        let user_id = c.user_id();
        let Some(v) = self.vpns.get(&user_id) else { return false };
        if !(v.is_running() && c.uid == v.owner_uid) {
            return false;
        }
        self.vpns.get_mut(&user_id).unwrap().config.as_mut().unwrap().underlying_networks = networks.clone();
        self.set_vpn_underlying(user_id, networks);
        true
    }

    /// `Vpn.getVpnConfig` (CONTROL_VPN): a copy of the running config.
    pub fn get_vpn_config(&self, host: &dyn Host, c: &Caller, user_id: i32) -> NetResult<Option<VpnConfig>> {
        self.enforce_cross_user(host, c, user_id)?;
        if !host.check_permission(PERM_CONTROL_VPN, c.pid, c.uid) {
            return Err(NetError::Security(format!("Neither user {} nor current process has {}.", c.uid, PERM_CONTROL_VPN)));
        }
        Ok(self.vpns.get(&user_id).and_then(|v| v.config.clone()))
    }

    /// The `INetworkManagementEventObserver.interfaceRemoved` of `Vpn`: the app closed its tun fd
    /// (or died) and the kernel removed the interface => unbind the service, drop the network.
    pub fn vpn_interface_removed(&mut self, iface: &str) {
        let users: Vec<i32> = self.vpns.iter().filter(|(_, v)| v.interface.as_deref() == Some(iface)).map(|(u, _)| *u).collect();
        for u in users {
            if self.tun.exists(iface) {
                continue; // jniCheck(interface) == 0 means the interface is gone
            }
            let (pkg, uid, had_conn) = {
                let v = &self.vpns[&u];
                (v.package.clone(), v.owner_uid, v.connection_class.is_some())
            };
            if had_conn {
                self.push(Effect::VpnAppOp { package: pkg.clone(), uid, started: false });
                self.push(Effect::RevokeAndUnbindVpnService { package: pkg, user_id: u });
            }
            self.cleanup_vpn_state(u);
        }
    }

    // ------------------------------------------------------------------ scope (Rubisco): who the tunnel serves

    /// Offers the running VPN's tunnel to the whole system (`VpnScope::System`) or back to Android only.
    ///
    /// Going back to `AndroidOnly` is always allowed (it removes privilege) and, when `remember` is true, also forgets a saved
    /// consent. `System` needs the user: [`ScopeAuthority::User`] (the shell's own UI) applies it at once; anything else
    /// ([`ScopeAuthority::Unconfirmed`]) applies it only if the user saved a consent for this package, otherwise it raises
    /// `Effect::RequestVpnScopeConsent` and returns [`ScopeOutcome::NeedsConsent`]. `remember` (honoured for `User` only) saves the
    /// consent so a later session of the same package comes up with `System` at once.
    pub fn set_vpn_scope(&mut self, user_id: i32, scope: VpnScope, authority: ScopeAuthority, remember: bool) -> NetResult<ScopeOutcome> {
        self.vpn_entry(user_id);
        if !self.vpns[&user_id].is_running() {
            return Err(NetError::IllegalState("no VPN is running".into()));
        }
        let package = self.vpns[&user_id].package.clone();
        match scope {
            VpnScope::AndroidOnly => {
                if remember && self.vpns.get_mut(&user_id).unwrap().scope_consented.remove(&package) {
                    self.save_scope_consent(user_id);
                }
                self.apply_scope(user_id, VpnScope::AndroidOnly);
                Ok(ScopeOutcome::Applied)
            }
            VpnScope::System => {
                let saved = self.vpns[&user_id].scope_consented.contains(&package);
                if authority == ScopeAuthority::User || saved {
                    if authority == ScopeAuthority::User && remember && self.vpns.get_mut(&user_id).unwrap().scope_consented.insert(package.clone()) {
                        self.save_scope_consent(user_id);
                    }
                    self.apply_scope(user_id, VpnScope::System);
                    Ok(ScopeOutcome::Applied)
                } else {
                    if self.vpns.get_mut(&user_id).unwrap().pending_scope_consent.insert(package.clone()) {
                        self.push(Effect::RequestVpnScopeConsent { package, user_id });
                    }
                    Ok(ScopeOutcome::NeedsConsent)
                }
            }
        }
    }

    /// The shell's answer to `Effect::RequestVpnScopeConsent`. A grant applies to the session that was asked about: if the VPN
    /// of that package is not the running one any more (it was replaced while the prompt was open) nothing changes.
    pub fn vpn_scope_consent_result(&mut self, user_id: i32, package: &str, granted: bool) {
        self.vpn_entry(user_id);
        let was_pending = self.vpns.get_mut(&user_id).unwrap().pending_scope_consent.remove(package);
        let v = &self.vpns[&user_id];
        if granted && was_pending && v.is_running() && v.package == package {
            self.apply_scope(user_id, VpnScope::System);
        }
    }

    fn apply_scope(&mut self, user_id: i32, scope: VpnScope) {
        let v = self.vpns.get_mut(&user_id).unwrap();
        v.pending_scope_consent.remove(&v.package.clone());
        if v.scope == scope {
            return;
        }
        v.scope = scope;
        let package = v.package.clone();
        self.push(Effect::VpnScopeChanged { package: package.clone(), user_id, scope });
        // the shell's indicator and the host side read `vpn_status`
        self.push(Effect::VpnStatusChanged { package: Some(package), connected: true });
    }

    fn save_scope_consent(&mut self, user_id: i32) {
        let s: Vec<String> = self.vpns[&user_id].scope_consented.iter().cloned().collect();
        self.store.write(&format!("vpn/scope/{user_id}"), &s.join("\n"));
    }

    /// Ends the running VPN from the system side (the shell's "disconnect"): the same as another package being prepared
    /// (`Vpn.prepareInternal(LEGACY_VPN)`): the app's `VpnService.onRevoke()` is called through `RevokeAndUnbindVpnService`, the tun
    /// is reset, the network goes away. The consent stays (the user can connect again); an always-on VPN is restarted by the system
    /// like on Android.
    pub fn disconnect_vpn(&mut self, host: &dyn Host, user_id: i32) -> bool {
        if !self.vpns.get(&user_id).is_some_and(|v| v.is_running()) {
            return false;
        }
        let always = self.vpns[&user_id].always_on;
        let pkg = self.vpns[&user_id].package.clone();
        // an always-on VPN stays the prepared package (nobody else may take its place) and its service is started again
        self.prepare_internal(host, user_id, if always { &pkg } else { LEGACY_VPN });
        if always {
            self.push(Effect::StartAlwaysOnVpnService { package: pkg, user_id });
        }
        true
    }

    /// `Vpn.setAppExclusionList(userId, vpnPackage, excluded)` (IVpnManager.setAppExclusionList): the listed apps never use the
    /// package's VPN (they go out on the underlying network). A running VPN of that package gets a new network with the new uid ranges.
    pub fn set_app_exclusion_list(&mut self, host: &dyn Host, c: &Caller, user_id: i32, vpn_package: &str, excluded: Vec<String>) -> NetResult<bool> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        self.vpn_entry(user_id);
        if host.package_uid(vpn_package, user_id).is_none() {
            return Ok(false);
        }
        let mut excluded = excluded;
        excluded.sort();
        excluded.dedup();
        {
            let v = self.vpns.get_mut(&user_id).unwrap();
            if excluded.is_empty() {
                v.app_exclusions.remove(vpn_package);
            } else {
                v.app_exclusions.insert(vpn_package.to_string(), excluded.clone());
            }
        }
        let pkgs: Vec<String> = self.vpns[&user_id].app_exclusions.keys().cloned().collect();
        self.store.write(&format!("vpn/exclusion_pkgs/{user_id}"), &pkgs.join("\n"));
        self.store.write(&format!("vpn/exclusion/{user_id}/{vpn_package}"), &excluded.join("\n"));
        // a running VPN of that package: a new agent with the new ranges, the old one removed after
        let v = &self.vpns[&user_id];
        if v.is_running() && v.package == vpn_package {
            let old = v.net_id;
            self.vpns.get_mut(&user_id).unwrap().net_id = None;
            self.vpn_agent_connect(host, user_id);
            if let Some(o) = old {
                self.disconnect_and_destroy(o);
            }
        }
        Ok(true)
    }

    /// `getAppExclusionList`.
    pub fn get_app_exclusion_list(&self, host: &dyn Host, c: &Caller, user_id: i32, vpn_package: &str) -> NetResult<Vec<String>> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        Ok(self.vpns.get(&user_id).and_then(|v| v.app_exclusions.get(vpn_package).cloned()).unwrap_or_default())
    }

    /// `VpnProfileStore` (`putIntoVpnProfileStore` / `getFromVpnProfileStore` / `removeFromVpnProfileStore` / `listFromVpnProfileStore`):
    /// the keystore of platform VPN profiles. Blobs are kept hex-encoded in the [`Store`]; the index of names in `vpn/profiles`.
    pub fn profile_store_put(&mut self, c: &Caller, name: &str, blob: &[u8]) -> bool {
        if c.uid != SYSTEM_UID && c.uid != ROOT_UID {
            return false;
        }
        let mut names: BTreeSet<String> = self.store.read("vpn/profiles").map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        names.insert(name.to_string());
        self.store.write("vpn/profiles", &names.into_iter().collect::<Vec<_>>().join("\n"));
        self.store.write(&format!("vpn/profile/{name}"), &blob.iter().map(|b| format!("{b:02x}")).collect::<String>());
        true
    }
    pub fn profile_store_get(&self, c: &Caller, name: &str) -> Option<Vec<u8>> {
        if c.uid != SYSTEM_UID && c.uid != ROOT_UID {
            return None;
        }
        let h = self.store.read(&format!("vpn/profile/{name}"))?;
        (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()
    }
    pub fn profile_store_remove(&mut self, c: &Caller, name: &str) -> bool {
        if c.uid != SYSTEM_UID && c.uid != ROOT_UID {
            return false;
        }
        let mut names: BTreeSet<String> = self.store.read("vpn/profiles").map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        let had = names.remove(name);
        self.store.write("vpn/profiles", &names.into_iter().collect::<Vec<_>>().join("\n"));
        self.store.write(&format!("vpn/profile/{name}"), "");
        had
    }
    pub fn profile_store_list(&self, c: &Caller, prefix: &str) -> Vec<String> {
        if c.uid != SYSTEM_UID && c.uid != ROOT_UID {
            return vec![];
        }
        self.store.read("vpn/profiles").map(|s| s.lines().filter(|l| l.starts_with(prefix)).map(str::to_string).collect()).unwrap_or_default()
    }

    // ------------------------------------------------------------------ always-on / lockdown

    /// `isAlwaysOnVpnPackageSupported`: the package exists (the `SUPPORTS_ALWAYS_ON` meta-data check
    /// needs the package manager: Host decides by answering `package_uid`).
    pub fn is_always_on_vpn_package_supported(&self, host: &dyn Host, c: &Caller, user_id: i32, package: Option<&str>) -> NetResult<bool> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_network_stack_or_settings(host, c)?;
        Ok(package.map_or(false, |p| host.package_uid(p, user_id).is_some()))
    }

    /// `setAlwaysOnVpnPackage(userId, package, lockdown, lockdownAllowlist)`.
    pub fn set_always_on_vpn_package(&mut self, host: &dyn Host, c: &Caller, user_id: i32, package: Option<&str>, lockdown: bool, allowlist: Option<Vec<String>>) -> NetResult<bool> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        self.throw_if_lockdown_enabled()?;
        self.vpn_entry(user_id);
        let ok = self.set_always_on_internal(host, user_id, package, lockdown, allowlist);
        if ok {
            self.save_always_on(user_id);
            if let Some(p) = package {
                if !self.vpns[&user_id].is_running() {
                    self.push(Effect::StartAlwaysOnVpnService { package: p.to_string(), user_id });
                }
            }
        }
        Ok(ok)
    }

    /// `Vpn.setAlwaysOnPackageInternal`.
    fn set_always_on_internal(&mut self, host: &dyn Host, user_id: i32, package: Option<&str>, lockdown: bool, allowlist: Option<Vec<String>>) -> bool {
        self.vpn_entry(user_id);
        if package == Some(LEGACY_VPN) {
            return false;
        }
        if let Some(a) = &allowlist {
            if a.iter().any(|p| p.contains(',')) {
                return false;
            }
        }
        let pkg: String;
        if let Some(p) = package {
            // setPackageAuthorization(package, TYPE_VPN_SERVICE): marks it consented.
            if host.package_uid(p, user_id).is_none() {
                return false;
            }
            self.vpns.get_mut(&user_id).unwrap().consented.insert(p.to_string());
            self.save_consent(user_id);
            self.vpns.get_mut(&user_id).unwrap().always_on = true;
            pkg = p.to_string();
        } else {
            pkg = LEGACY_VPN.to_string();
            self.vpns.get_mut(&user_id).unwrap().always_on = false;
        }
        let old_lockdown = self.vpns[&user_id].lockdown;
        {
            let v = self.vpns.get_mut(&user_id).unwrap();
            v.lockdown = v.always_on && lockdown;
            v.lockdown_allowlist = if v.lockdown { allowlist.unwrap_or_default() } else { Vec::new() };
        }
        if self.is_current_prepared_package(host, user_id, &pkg) {
            let l = self.vpns[&user_id].lockdown;
            self.set_vpn_forced(host, user_id, l);
            if self.vpns[&user_id].net_id.is_some() && old_lockdown != l {
                // startNewNetworkAgent: the bypassability changes with lockdown.
                let old = self.vpns[&user_id].net_id;
                self.vpns.get_mut(&user_id).unwrap().net_id = None;
                self.vpn_agent_connect(host, user_id);
                if let Some(o) = old {
                    self.disconnect_and_destroy(o);
                }
            }
        } else {
            self.prepare_internal(host, user_id, &pkg);
        }
        true
    }

    /// `Vpn.setVpnForcedLocked`: block every uid of the user but the VPN app and the allowlist, to
    /// sockets that were `protect()`ed.
    fn set_vpn_forced(&mut self, host: &dyn Host, user_id: i32, enforce: bool) {
        let (pkg, allow, told) = {
            let v = &self.vpns[&user_id];
            (v.package.clone(), v.lockdown_allowlist.clone(), v.blocked_told.clone())
        };
        let exempt: Option<Vec<String>> = if pkg == LEGACY_VPN {
            None
        } else {
            let mut e = allow;
            e.push(pkg);
            Some(e)
        };
        let mut to_remove: Vec<UidRange> = told.clone();
        let mut to_add: Vec<UidRange> = Vec::new();
        if enforce {
            let dis = exempt.as_ref().map(|e| Self::apps_uids(host, e, user_id));
            let ranges = user_ranges(user_id, None, dis.as_deref());
            let mut should: Vec<UidRange> = Vec::new();
            for r in ranges {
                if r.start == 0 && r.stop != 0 {
                    should.push(UidRange { start: 1, stop: r.stop });
                } else if r.start != 0 {
                    should.push(r);
                }
            }
            to_remove.retain(|r| !should.contains(r));
            to_add = should.into_iter().filter(|r| !told.contains(r)).collect();
        }
        if !to_remove.is_empty() {
            self.apply_require_vpn_for_uids(false, &to_remove);
            self.vpns.get_mut(&user_id).unwrap().blocked_told.retain(|r| !to_remove.contains(r));
        }
        if !to_add.is_empty() {
            self.apply_require_vpn_for_uids(true, &to_add);
            self.vpns.get_mut(&user_id).unwrap().blocked_told.extend(to_add);
        }
    }

    /// `getAlwaysOnVpnPackage(userId)`.
    pub fn get_always_on_vpn_package(&self, host: &dyn Host, c: &Caller, user_id: i32) -> NetResult<Option<String>> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        Ok(self.vpns.get(&user_id).filter(|v| v.always_on).map(|v| v.package.clone()))
    }
    /// `isVpnLockdownEnabled(userId)`.
    pub fn is_vpn_lockdown_enabled(&self, host: &dyn Host, c: &Caller, user_id: i32) -> NetResult<bool> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        Ok(self.vpns.get(&user_id).map_or(false, |v| v.lockdown))
    }
    /// `getVpnLockdownAllowlist(userId)`: `None` when lockdown is off.
    pub fn get_vpn_lockdown_allowlist(&self, host: &dyn Host, c: &Caller, user_id: i32) -> NetResult<Option<Vec<String>>> {
        self.enforce_cross_user(host, c, user_id)?;
        self.enforce_control(host, c)?;
        Ok(self.vpns.get(&user_id).filter(|v| v.lockdown).map(|v| v.lockdown_allowlist.clone()))
    }
    /// `isCallerCurrentAlwaysOnVpnApp`.
    pub fn is_caller_current_always_on_vpn_app(&self, c: &Caller) -> bool {
        self.vpns.get(&c.user_id()).map_or(false, |v| v.always_on && v.owner_uid == c.uid)
    }
    /// `isCallerCurrentAlwaysOnVpnLockdownApp`.
    pub fn is_caller_current_always_on_vpn_lockdown_app(&self, c: &Caller) -> bool {
        self.vpns.get(&c.user_id()).map_or(false, |v| v.always_on && v.lockdown && v.owner_uid == c.uid)
    }

    /// The tun fd handed to `ParcelFileDescriptor`; kept as a helper so adapters do not need to
    /// import `std::os::fd` themselves.
    pub fn into_owned_fd(h: TunHandle) -> (String, OwnedFd) {
        (h.name, h.fd)
    }
}
