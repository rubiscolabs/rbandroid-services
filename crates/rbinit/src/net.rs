//! The guest NIC (`--net`): rbinit brings `eth0` up with the addresses of qemu's user-mode ("slirp") network, in the
//! VM's own network namespace, before `rbserver` starts. The Android side then sees it through `rbnet`'s `Eth0Host`
//! (addresses, routes and DNS read back from the kernel and the resolv.conf rbinit writes), which is what makes
//! `ConnectivityManager` report a default Network with `INTERNET` and `VALIDATED`.
//!
//! Static, not DHCP: slirp's layout is fixed (`tools/vm/run.py --net`): guest 10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3.
//! Nothing here touches the host: slirp lives inside the qemu process.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rbnet::model::{IpPrefix, LinkAddress};
use rbnet::rtnl::{RouteSpec, Rtnl};

/// What was configured (for the log and the checks).
#[derive(Debug, Clone)]
pub struct NetConf {
    pub iface: String,
    pub address: LinkAddress,
    pub gateway: Ipv4Addr,
    pub dns: Ipv4Addr,
    /// resolv.conf inside the Android root, as the host sees it.
    pub resolv_host_path: PathBuf,
    /// The same file as Android processes (rbserver is chroot'ed) see it.
    pub resolv_android_path: &'static str,
}

pub const RESOLV_ANDROID_PATH: &str = "/dev/rb-resolv.conf";

static CONF: std::sync::OnceLock<NetConf> = std::sync::OnceLock::new();

/// The configuration [`bring_up`] applied (None without `--net`).
pub fn conf() -> Option<&'static NetConf> {
    CONF.get()
}

/// Bring `eth0` up with slirp's addresses and write the resolv.conf into the Android root's `/dev`.
/// Waits for the interface (the rig loads `virtio_net`; the device appears a moment after PID 1 starts).
pub fn bring_up(root: &Path) -> io::Result<NetConf> {
    let iface = "eth0";
    let t = Instant::now();
    let mut rt = Rtnl::open()?;
    let ifindex = loop {
        if let Some(l) = rt.dump_links()?.into_iter().find(|l| l.2 == iface) {
            break l.0;
        }
        if t.elapsed() > Duration::from_secs(10) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no eth0 (the VM has no NIC: run it with `--net`)"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let address = LinkAddress::new(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 15)), 24);
    let gateway = Ipv4Addr::new(10, 0, 2, 2);
    let dns = Ipv4Addr::new(10, 0, 2, 3);
    rt.link_set(ifindex, Some(1500), Some(true))?;
    rt.flush_addrs(ifindex)?;
    rt.addr(true, ifindex, &address)?;
    let def = RouteSpec { table: 254, dst: IpPrefix::default_v4(), gateway: Some(IpAddr::V4(gateway)), oif: ifindex, mtu: None, route_type: 1 };
    match rt.route(true, &def) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {}
        r => r?,
    }
    let resolv_host_path = root.join(RESOLV_ANDROID_PATH.trim_start_matches('/'));
    std::fs::write(&resolv_host_path, format!("nameserver {dns}\n"))?;
    std::fs::set_permissions(&resolv_host_path, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    let c = NetConf { iface: iface.into(), address, gateway, dns, resolv_host_path, resolv_android_path: RESOLV_ANDROID_PATH };
    let _ = CONF.set(c.clone());
    Ok(c)
}

/// The environment `rbserver` needs to own the network (rbsvc-net / rbserver `netface`): netd operations applied to the
/// kernel, `fwmarkd` + `dnsproxyd` served in `/dev/socket`, DNS from our resolv.conf.
pub fn rbserver_env(c: &NetConf) -> Vec<(String, String)> {
    vec![
        ("RB_NET_HOST".into(), "1".into()),
        ("RB_NET_IFACE".into(), c.iface.clone()),
        ("RB_NET_RESOLV".into(), c.resolv_android_path.into()),
        ("RB_NET_KERNEL".into(), "1".into()),
        ("RB_NET_SOCKETS".into(), "/dev/socket".into()),
        // validate with Android's own probe (generate_204) instead of declaring eth0 validated; the env of rbinit can override
        ("RB_NET_PROBE".into(), std::env::var("RB_NET_PROBE").unwrap_or_else(|_| "default".into())),
        ("RB_NET_CAPTIVE_PORTAL_MODE".into(), std::env::var("RB_NET_CAPTIVE_PORTAL_MODE").unwrap_or_else(|_| "1".into())),
    ]
}

/// Take `eth0` down or up again (a test that wants the network to disappear at a given moment, e.g. after F-Droid's index download
/// so that its icon loader, which needs GL for hardware bitmaps in the VM, has nothing to decode). The Android side sees the network
/// lost through `Eth0Host` within its 2 s poll.
pub fn set_link(up: bool) -> io::Result<()> {
    let mut rt = Rtnl::open()?;
    let idx = rt.dump_links()?.into_iter().find(|l| l.2 == "eth0").map(|l| l.0).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no eth0"))?;
    rt.link_set(idx, None, Some(up))
}
