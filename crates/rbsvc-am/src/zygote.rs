//! [`ProcessStarter`] over the zygote socket (`rbabi_app::zygote::ZygoteClient`).
//!
//! The process connecting to `/dev/socket/zygote` must run as uid 1000 (`ZygoteConnection` checks the peer credentials;
//! `rbabi_app::zygote::check_spawn_security` is the same check).

use std::path::PathBuf;
use std::sync::Mutex;

use rbabi_app::zygote::{AppSpawn, MountExternal, ZygoteClient, ZygoteError};
use rbproc::{ProcessStartRequest, ZygoteKind};

use crate::traits::ProcessStarter;

pub struct ZygoteProcessStarter {
    path: PathBuf,
    client: Mutex<Option<ZygoteClient>>,
    /// `--pkg-data-info-map` / bind-mount of app data dirs (`ProcessList.mAppDataIsolationEnabled`). Needs the zygote's
    /// mount namespace setup; off unless the rootfs supports it.
    pub data_isolation: bool,
}

impl ZygoteProcessStarter {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        ZygoteProcessStarter { path: socket_path.into(), client: Mutex::new(None), data_isolation: false }
    }

    /// Wraps an already connected client (tests with a `FakeZygote` on a socketpair).
    pub fn with_client(client: ZygoteClient) -> Self {
        ZygoteProcessStarter { path: PathBuf::new(), client: Mutex::new(Some(client)), data_isolation: false }
    }

    /// The spawn request exactly as `ProcessList.startProcess` -> `Process.start` -> `startViaZygote` builds it.
    pub fn spawn_for(&self, req: &ProcessStartRequest) -> AppSpawn {
        let mount = match req.mount_external {
            1 => MountExternal::Default,
            2 => MountExternal::Installer,
            3 => MountExternal::PassThrough,
            4 => MountExternal::AndroidWritable,
            _ => MountExternal::None,
        };
        let mut s = AppSpawn::app(
            &req.process_name,
            &req.package_name,
            req.uid,
            req.gids.clone(),
            req.runtime_flags,
            mount,
            req.target_sdk_version,
            &req.se_info,
            &req.abi,
            req.instruction_set.as_deref().unwrap_or(""),
            &req.app_data_dir,
            req.start_seq as i64,
        );
        s.process_class = req.entry_point.clone();
        s.gid = req.gid;
        s.is_top_app = req.is_top_app;
        s.invoke_with = req.invoke_with.clone();
        s.disabled_compat_changes = req.disabled_compat_changes.clone();
        if req.instruction_set.is_none() {
            s.instruction_set = None;
        }
        s.extra_args = req.zygote_args.clone();
        if self.data_isolation && !req.isolated {
            s.bind_mount_app_data_dirs = true;
            s.bind_mount_app_storage_dirs = true;
            use std::os::unix::fs::MetadataExt;
            for pkg in &req.data_isolation_packages {
                let dir = format!("/data/user/{}/{}", rbproc::user_id_of(req.uid), pkg);
                if let Ok(m) = std::fs::metadata(&dir) {
                    s.pkg_data_info_map.push((pkg.clone(), None, m.ino() as i64));
                }
            }
        }
        s
    }

    fn with_connection<R>(&self, f: impl Fn(&mut ZygoteClient) -> Result<R, ZygoteError>) -> Result<R, String> {
        let mut g = self.client.lock().unwrap();
        for attempt in 0..2 {
            if g.is_none() {
                *g = Some(ZygoteClient::connect_path(&self.path).map_err(|e| e.to_string())?);
            }
            match f(g.as_mut().unwrap()) {
                Ok(r) => return Ok(r),
                Err(ZygoteError::Io(e)) if attempt == 0 && !self.path.as_os_str().is_empty() => {
                    // the zygote restarted: reconnect once
                    let _ = e;
                    *g = None;
                }
                Err(e) => {
                    *g = None;
                    return Err(e.to_string());
                }
            }
        }
        Err("zygote unreachable".into())
    }
}

impl ProcessStarter for ZygoteProcessStarter {
    fn start(&self, req: &ProcessStartRequest) -> Result<i32, String> {
        if req.zygote != ZygoteKind::Regular {
            return Err(format!("{:?} zygote is not supported", req.zygote));
        }
        let spawn = self.spawn_for(req);
        self.with_connection(|c| c.spawn(&spawn).map(|r| r.pid))
    }
}
