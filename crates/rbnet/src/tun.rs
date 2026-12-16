//! The tun device behind `VpnService.establish()`.
//!
//! [`TunDevice`] is the effect boundary of the VPN core; [`KernelTun`] is the real one
//! (`/dev/net/tun` + `TUNSETIFF` `IFF_TUN | IFF_NO_PI`, address/mtu/up via [`crate::rtnl`]),
//! [`FakeTun`] records calls for tests and [`NoTun`] refuses.

use std::fs::OpenOptions;
use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::io::IntoRawFd;

use crate::model::LinkAddress;
use crate::rtnl::Rtnl;

/// What `jniCreate` returns: the interface name the kernel picked and the fd of the device.
#[derive(Debug)]
pub struct TunHandle {
    pub name: String,
    pub fd: OwnedFd,
}

/// The tun operations `Vpn.java` performs through JNI (`jniCreate`, `jniGetName`, `jniSetAddresses`,
/// `jniAddAddress`, `jniDelAddress`, `jniReset`, `jniCheck`, `setBlocking`).
pub trait TunDevice: Send {
    /// Create a tun interface (`tun%d`) with this MTU (<= 0: leave the kernel default) and bring it up.
    fn create(&mut self, mtu: i32) -> io::Result<TunHandle>;
    /// Configure addresses on the interface; returns how many were applied (`jniSetAddresses`).
    fn set_addresses(&mut self, iface: &str, addrs: &[LinkAddress]) -> io::Result<usize>;
    fn add_address(&mut self, iface: &str, addr: IpAddr, prefix_len: u8) -> bool;
    fn del_address(&mut self, iface: &str, addr: IpAddr, prefix_len: u8) -> bool;
    /// `jniReset`: remove addresses and bring the interface down.
    fn reset(&mut self, iface: &str);
    /// `jniCheck`: does the interface still exist?
    fn exists(&mut self, iface: &str) -> bool;
    fn set_blocking(&mut self, fd: &OwnedFd, blocking: bool);
}

/// Refuses everything (the default until the adapter plugs a real device).
pub struct NoTun;

impl TunDevice for NoTun {
    fn create(&mut self, _mtu: i32) -> io::Result<TunHandle> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no tun device configured"))
    }
    fn set_addresses(&mut self, _iface: &str, _addrs: &[LinkAddress]) -> io::Result<usize> {
        Ok(0)
    }
    fn add_address(&mut self, _: &str, _: IpAddr, _: u8) -> bool {
        false
    }
    fn del_address(&mut self, _: &str, _: IpAddr, _: u8) -> bool {
        false
    }
    fn reset(&mut self, _: &str) {}
    fn exists(&mut self, _: &str) -> bool {
        false
    }
    fn set_blocking(&mut self, _: &OwnedFd, _: bool) {}
}

/// `struct ifreq` as used by `TUNSETIFF`: 16 bytes of name, a short of flags, padding to 40 bytes.
#[repr(C)]
struct IfReq {
    name: [u8; libc::IFNAMSIZ],
    flags: libc::c_short,
    _pad: [u8; 22],
}

const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
const IFF_TUN: libc::c_short = 0x0001;
const IFF_NO_PI: libc::c_short = 0x1000;

/// The real tun device.
pub struct KernelTun {
    rtnl: Option<Rtnl>,
}

impl KernelTun {
    pub fn new() -> KernelTun {
        KernelTun { rtnl: None }
    }
    fn rtnl(&mut self) -> io::Result<&mut Rtnl> {
        if self.rtnl.is_none() {
            self.rtnl = Some(Rtnl::open()?);
        }
        Ok(self.rtnl.as_mut().unwrap())
    }
    /// Open `/dev/net/tun` and create a `tun%d` device; returns (name, fd).
    pub fn open_tun(pattern: &str) -> io::Result<TunHandle> {
        let f = OpenOptions::new().read(true).write(true).open("/dev/net/tun")?;
        let mut req = IfReq { name: [0; libc::IFNAMSIZ], flags: IFF_TUN | IFF_NO_PI, _pad: [0; 22] };
        let b = pattern.as_bytes();
        let n = b.len().min(libc::IFNAMSIZ - 1);
        req.name[..n].copy_from_slice(&b[..n]);
        // SAFETY: `req` is a properly sized, initialised `struct ifreq` and `f` is an open tun fd.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), TUNSETIFF as _, &mut req as *mut IfReq) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        let end = req.name.iter().position(|c| *c == 0).unwrap_or(libc::IFNAMSIZ);
        let name = String::from_utf8_lossy(&req.name[..end]).into_owned();
        // SAFETY: into_raw_fd transfers ownership of a valid open fd.
        let fd = unsafe { OwnedFd::from_raw_fd(f.into_raw_fd()) };
        Ok(TunHandle { name, fd })
    }
}

impl Default for KernelTun {
    fn default() -> Self {
        Self::new()
    }
}

impl TunDevice for KernelTun {
    fn create(&mut self, mtu: i32) -> io::Result<TunHandle> {
        let h = Self::open_tun("tun%d")?;
        let idx = ifindex(&h.name)?;
        let r = self.rtnl()?;
        r.link_set(idx, if mtu > 0 { Some(mtu as u32) } else { None }, Some(true))?;
        Ok(h)
    }
    fn set_addresses(&mut self, iface: &str, addrs: &[LinkAddress]) -> io::Result<usize> {
        let idx = ifindex(iface)?;
        let r = self.rtnl()?;
        let mut n = 0;
        for a in addrs {
            r.addr(true, idx, a)?;
            n += 1;
        }
        Ok(n)
    }
    fn add_address(&mut self, iface: &str, addr: IpAddr, prefix_len: u8) -> bool {
        match (ifindex(iface), self.rtnl()) {
            (Ok(i), Ok(r)) => r.addr(true, i, &LinkAddress::new(addr, prefix_len)).is_ok(),
            _ => false,
        }
    }
    fn del_address(&mut self, iface: &str, addr: IpAddr, prefix_len: u8) -> bool {
        match (ifindex(iface), self.rtnl()) {
            (Ok(i), Ok(r)) => r.addr(false, i, &LinkAddress::new(addr, prefix_len)).is_ok(),
            _ => false,
        }
    }
    fn reset(&mut self, iface: &str) {
        if let (Ok(i), Ok(r)) = (ifindex(iface), self.rtnl()) {
            let _ = r.flush_addrs(i);
            let _ = r.link_set(i, None, Some(false));
        }
    }
    fn exists(&mut self, iface: &str) -> bool {
        ifindex(iface).is_ok()
    }
    fn set_blocking(&mut self, fd: &OwnedFd, blocking: bool) {
        // SAFETY: plain fcntl on an fd we own.
        unsafe {
            let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            if fl >= 0 {
                let nf = if blocking { fl & !libc::O_NONBLOCK } else { fl | libc::O_NONBLOCK };
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, nf);
            }
        }
    }
}

/// `if_nametoindex`.
pub fn ifindex(name: &str) -> io::Result<u32> {
    let c = std::ffi::CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `c` is a valid NUL-terminated string.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if i == 0 { Err(io::Error::last_os_error()) } else { Ok(i) }
}

/// A recording device for tests: names `tun0`, `tun1`...; fds are one end of a socketpair.
#[derive(Default)]
pub struct FakeTun {
    pub next: u32,
    pub fail_create: bool,
    pub calls: Vec<String>,
    pub alive: Vec<String>,
    pub peers: Vec<std::os::unix::net::UnixStream>,
}

impl TunDevice for FakeTun {
    fn create(&mut self, mtu: i32) -> io::Result<TunHandle> {
        if self.fail_create {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let name = format!("tun{}", self.next);
        self.next += 1;
        self.calls.push(format!("create {name} mtu={mtu}"));
        self.alive.push(name.clone());
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        self.peers.push(b);
        Ok(TunHandle { name, fd: OwnedFd::from(a) })
    }
    fn set_addresses(&mut self, iface: &str, addrs: &[LinkAddress]) -> io::Result<usize> {
        self.calls.push(format!("set_addresses {iface} {}", addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(",")));
        Ok(addrs.len())
    }
    fn add_address(&mut self, iface: &str, addr: IpAddr, p: u8) -> bool {
        self.calls.push(format!("add_address {iface} {addr}/{p}"));
        true
    }
    fn del_address(&mut self, iface: &str, addr: IpAddr, p: u8) -> bool {
        self.calls.push(format!("del_address {iface} {addr}/{p}"));
        true
    }
    fn reset(&mut self, iface: &str) {
        self.calls.push(format!("reset {iface}"));
        self.alive.retain(|n| n != iface);
    }
    fn exists(&mut self, iface: &str) -> bool {
        self.alive.iter().any(|n| n == iface)
    }
    fn set_blocking(&mut self, _fd: &OwnedFd, blocking: bool) {
        self.calls.push(format!("blocking {blocking}"));
    }
}

/// A [`FakeTun`] that stays inspectable after being boxed into the service.
#[derive(Clone, Default)]
pub struct SharedFakeTun(pub std::sync::Arc<SharedCell>);

/// `RefCell`-shaped access (`borrow` / `borrow_mut`) to a mutex-guarded [`FakeTun`], so the fake is `Send`.
#[derive(Default)]
pub struct SharedCell(std::sync::Mutex<FakeTun>);

impl SharedCell {
    pub fn borrow(&self) -> std::sync::MutexGuard<'_, FakeTun> {
        self.0.lock().unwrap()
    }
    pub fn borrow_mut(&self) -> std::sync::MutexGuard<'_, FakeTun> {
        self.0.lock().unwrap()
    }
}

impl TunDevice for SharedFakeTun {
    fn create(&mut self, mtu: i32) -> io::Result<TunHandle> {
        self.0.borrow_mut().create(mtu)
    }
    fn set_addresses(&mut self, iface: &str, addrs: &[LinkAddress]) -> io::Result<usize> {
        self.0.borrow_mut().set_addresses(iface, addrs)
    }
    fn add_address(&mut self, iface: &str, addr: IpAddr, p: u8) -> bool {
        self.0.borrow_mut().add_address(iface, addr, p)
    }
    fn del_address(&mut self, iface: &str, addr: IpAddr, p: u8) -> bool {
        self.0.borrow_mut().del_address(iface, addr, p)
    }
    fn reset(&mut self, iface: &str) {
        self.0.borrow_mut().reset(iface)
    }
    fn exists(&mut self, iface: &str) -> bool {
        self.0.borrow_mut().exists(iface)
    }
    fn set_blocking(&mut self, fd: &OwnedFd, blocking: bool) {
        self.0.borrow_mut().set_blocking(fd, blocking)
    }
}
