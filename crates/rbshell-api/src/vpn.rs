//! The shell's view of the VPNs Android apps run (`com.rubisco.Android.Vpn`, docs/core/rbshell.md section 3.8): what a VPN is, who it
//! serves (Android apps only, or the whole system), and the two seams between the VPN bridge (`rbvpn`) and the D-Bus bridge
//! (`rbshell`): [`VpnControl`] (the shell and the CLI call it) and [`VpnEvents`] (it calls the shell). The consent prompt "route your whole
//! device" is not here: it travels through the shell's prompt seam like every other prompt (`rbsvc_net::VpnConsentPrompt`).
//! Traits and plain data only, so neither side depends on the other.

use std::net::IpAddr;

/// Who a VPN session's tunnel serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VpnScope {
    /// The apps of the VPN's `VpnConfig` (the Android apps), like on any Android phone.
    #[default]
    AndroidOnly,
    /// The whole Rubisco OS: Linux apps, the shell and the system daemons use the tunnel as well.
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

/// What the host side does about the session (the states of `rbandroid-vpnd`, which the shell already knows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VpnPhase {
    /// Nothing is routed (no VPN, or it just came up).
    #[default]
    Off,
    /// A VPN runs and serves Android only: the host is not routed.
    AndroidOnly,
    /// `System` was chosen: the tunnel is being probed from the host before anything is routed.
    Verifying,
    /// The host's traffic goes through the tunnel.
    Active,
    /// The tunnel stopped passing traffic: the host is direct again (fail open).
    Bypassed,
    /// Kill switch: the tunnel is gone or dead, the host's internet is blocked (the LAN is not).
    Blocked,
    /// Something looked wrong (the LAN gateway stopped answering): the routes were taken off for a while.
    Failsafe,
}

impl VpnPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            VpnPhase::Off => "off",
            VpnPhase::AndroidOnly => "android-only",
            VpnPhase::Verifying => "verifying",
            VpnPhase::Active => "active",
            VpnPhase::Bypassed => "bypassed",
            VpnPhase::Blocked => "blocked",
            VpnPhase::Failsafe => "failsafe",
        }
    }
}

/// One VPN as the shell shows it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VpnInfo {
    /// `"<user>:<package>"`, stable for the life of the session; what `SetScope` / `Disconnect` take.
    pub id: String,
    pub user_id: i32,
    /// The Android package providing the tunnel (`com.wireguard.android`).
    pub package: String,
    /// The app's label (the package name when unknown).
    pub label: String,
    /// A file with the app's icon (the desktop entry's), when there is one.
    pub icon: String,
    /// What the app calls the connection (WireGuard: the tunnel's name).
    pub session: String,
    pub interface: String,
    pub addresses: Vec<String>,
    pub routes: Vec<String>,
    pub dns: Vec<IpAddr>,
    pub search_domains: Vec<String>,
    pub mtu: i32,
    pub always_on: bool,
    /// Android's lockdown ("block connections without VPN") for Android apps.
    pub lockdown: bool,
    pub scope: VpnScope,
    pub phase: VpnPhase,
    /// Why the host side is not doing what the scope asks (probe failed, kill switch holding...).
    pub problem: String,
    /// A "route your whole device" prompt is open.
    pub scope_pending: bool,
    /// The system-wide kill switch (a setting of the host side, not of the app).
    pub kill_switch: bool,
    /// Milliseconds since the network system started when the session began.
    pub started_ms: i64,
}

/// The host side's settings (`rbandroid-vpnd set` had the same).
#[derive(Debug, Clone, PartialEq)]
pub struct VpnOptions {
    /// Block the host's internet while a `System` tunnel is lost (the LAN stays reachable).
    pub kill_switch: bool,
    /// No IPv6 to the internet while the host is tunnelled and the tunnel carries no IPv6.
    pub block_ipv6: bool,
    /// Prefixes that never go through the tunnel, on top of the connected LAN prefixes.
    pub exclude: Vec<String>,
}

impl Default for VpnOptions {
    fn default() -> Self {
        VpnOptions { kill_switch: false, block_ipv6: true, exclude: Vec::new() }
    }
}

/// What `set_scope` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeResult {
    Applied,
    /// A prompt "`app` wants to route your whole device" was raised through the shell's prompt seam (`Prompt.RequestVpnScope`);
    /// nothing changed yet. The VPN list changes when the user accepts.
    ConsentRequested,
    UnknownVpn,
    Refused(String),
}

/// Who calls `set_scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// The Rubisco shell (the trusted UI): its call IS the user's decision.
    Shell,
    /// Anything else on the session bus (the CLI, a Linux app): `System` needs the shell's prompt.
    Other,
}

/// The shell and the CLI drive the VPN bridge through this.
pub trait VpnControl: Send + Sync {
    /// Every running VPN.
    fn list(&self) -> Vec<VpnInfo>;
    fn get(&self, id: &str) -> Option<VpnInfo> {
        self.list().into_iter().find(|v| v.id == id)
    }
    /// Offers the tunnel to the whole system or back to Android only. `remember`: save the consent for this app (honoured for
    /// `Caller::Shell` only).
    fn set_scope(&self, id: &str, scope: VpnScope, caller: Caller, remember: bool) -> ScopeResult;
    /// Ends the VPN: the app is told (`VpnService.onRevoke`) and its tunnel goes away.
    fn disconnect(&self, id: &str) -> bool;
    fn options(&self) -> VpnOptions;
    fn set_options(&self, options: VpnOptions) -> Result<(), String>;
}

/// The VPN bridge tells the shell through this.
pub trait VpnEvents: Send + Sync {
    /// The list changed (a VPN came, went, changed scope or phase...): the complete new list.
    fn changed(&self, vpns: &[VpnInfo]);
}

/// Per-link DNS of the host (`systemd-resolved`, over the system bus: `rbshell::device::Resolved`; a fake in tests).
pub trait HostDns: Send + Sync {
    /// Makes the interface `ifindex` the resolver for `domains` (a leading `~` = routing-only domain, `~.` = everything) with these
    /// servers. `default_route`: it also answers names no other link claims.
    fn set_link_dns(&self, ifindex: i32, servers: &[IpAddr], domains: &[String], default_route: bool) -> Result<(), String>;
    /// Forgets everything set for the link (`RevertLink`).
    fn revert_link(&self, ifindex: i32) -> Result<(), String>;
}
