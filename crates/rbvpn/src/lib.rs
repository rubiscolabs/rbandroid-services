//! `rbvpn`: an Android VPN app's tunnel for the rest of the Rubisco OS (docs/svc/net.md "Android VPNs for the whole system").
//!
//! An Android app (WireGuard, Mullvad, Proton, OpenVPN for Android, Tailscale...) calls `VpnService.Builder.establish()`;
//! `rbnet` creates the tun, registers the VPN network and gives the app the fd. That serves the Android apps. This crate decides
//! whether the **rest of the system** uses the tunnel too (`VpnScope::System`) and makes it so, on the host that runs the services:
//!
//! * [`plan`]: from a tunnel and a policy, the exact ordered list of [`hostnet::HostOp`]s (ip rules, routes in one table, per-link DNS,
//!   an nftables kill switch) and their exact inverse. Pure.
//! * [`controller::Controller`]: the state machine (verify with probes, route, fail open or hold with the kill switch, LAN failsafe).
//! * [`hostnet`]: the effect boundary. [`hostnet::KernelHostNet`] speaks rtnetlink (through `rbnet::rtnl`), `nft -f -` and
//!   `systemd-resolved` (through `rbshell_api::vpn::HostDns`); [`hostnet::RecordingHostNet`] records the operations and the
//!   netlink messages, so tests prove what would run without touching a network.
//! * [`socks`]: the rootless fallback: a SOCKS5 server (+ a DNS forwarder) whose connections leave through the tunnel, for the
//!   Linux apps that choose to use it when the whole-system routes cannot be installed.
//! * [`manager::VpnManager`]: what the shell and `rbandroid vpn` talk to (`rbshell_api::vpn::VpnControl`).

pub mod controller;
pub mod hostnet;
pub mod manager;
pub mod nft;
pub mod plan;
pub mod prober;
pub mod socks;

pub use controller::{Controller, Settings};
pub use hostnet::{HostNet, HostOp, KernelHostNet, RecordingHostNet};
pub use manager::{NetBackend, VpnBackend, VpnManager};
pub use plan::{Policy, Tunnel};
