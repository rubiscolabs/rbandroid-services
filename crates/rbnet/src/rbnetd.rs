//! `rbnetd`: the netd replacement as a library object. Owns the [`NetdState`], applies the
//! [`NetdOp`]s ConnectivityService emits to the kernel through rtnetlink, and serves
//! `/dev/socket/fwmarkd` and `/dev/socket/dnsproxyd` (the two sockets `libnetd_client.so` talks to).
//!
//! The daemon `main` is a few lines around this: create the sockets (init does it for Android's netd:
//! `socket dnsproxyd stream 0660 root inet`, `socket fwmarkd stream 0660 root inet`), call
//! [`Rbnetd::serve`], feed it the ops of `ConnectivityService::take_effects()` through [`Rbnetd::apply`],
//! and call [`Rbnetd::refresh`] when `LinkMonitor` reports link changes.

use std::io;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::dns::{StubResolver, UdpTransport};
use crate::host::NetdOp;
use crate::netd::{NetdContexts, NetdState};
use crate::rtnl::{RtOp, Rtnl};

pub struct Rbnetd {
    pub state: Arc<Mutex<NetdState>>,
    rtnl: Mutex<Option<Rtnl>>,
}

impl Rbnetd {
    /// `ifindex` is normally `|n| tun::ifindex(n).ok()`. `kernel = false` plans without touching the kernel.
    pub fn new(ifindex: Box<dyn Fn(&str) -> Option<u32> + Send>, kernel: bool) -> io::Result<Rbnetd> {
        let rtnl = if kernel { Some(Rtnl::open()?) } else { None };
        let d = Rbnetd { state: Arc::new(Mutex::new(NetdState::new(ifindex))), rtnl: Mutex::new(rtnl) };
        // netd's initial rule: the explicit unreachable at 32000.
        d.send(&NetdState::base_rules())?;
        Ok(d)
    }

    fn send(&self, ops: &[RtOp]) -> io::Result<()> {
        if let Some(r) = self.rtnl.lock().unwrap().as_mut() {
            r.apply(ops)?;
        }
        Ok(())
    }

    /// Apply INetd calls; returns the kernel operations that were (or would be) done.
    pub fn apply(&self, ops: &[NetdOp]) -> io::Result<Vec<RtOp>> {
        let mut all = Vec::new();
        for op in ops {
            let plan = self.state.lock().unwrap().apply(op);
            self.send(&plan)?;
            all.extend(plan);
        }
        Ok(all)
    }

    /// Re-plan after a link appeared or disappeared.
    pub fn refresh(&self) -> io::Result<Vec<RtOp>> {
        let plan = self.state.lock().unwrap().refresh();
        self.send(&plan)?;
        Ok(plan)
    }

    /// Bind `fwmarkd` and `dnsproxyd` in `dir` and serve them on background threads (the stub resolver
    /// over UDP with `SO_MARK`). Returns the two socket paths.
    pub fn serve(&self, dir: &Path) -> io::Result<(std::path::PathBuf, std::path::PathBuf)> {
        let fw = dir.join("fwmarkd");
        let dns = dir.join("dnsproxyd");
        for p in [&fw, &dns] {
            let _ = std::fs::remove_file(p);
        }
        let l1 = UnixListener::bind(&fw)?;
        let l2 = UnixListener::bind(&dns)?;
        for p in [&fw, &dns] {
            // The sockets are world accessible inside the container (apps connect to both); netd's
            // 0660 root:inet is enforced by init's `socket` option when run as a service.
            std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
        }
        let st = self.state.clone();
        std::thread::spawn(move || {
            let _ = crate::fwmarkd::serve_listener(l1, st);
        });
        let resolver = Arc::new(StubResolver::new(UdpTransport::default()));
        let ctxs = Arc::new(NetdContexts(self.state.clone()));
        std::thread::spawn(move || {
            let _ = crate::dnsproxyd::serve_listener(l2, resolver, ctxs);
        });
        Ok((fw, dns))
    }
}
