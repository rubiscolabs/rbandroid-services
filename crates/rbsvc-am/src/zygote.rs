//! [`ProcessStarter`] over the zygote socket (`rbabi_app::zygote::ZygoteClient`).
//!
//! The process connecting to `/dev/socket/zygote` must run as uid 1000 (`ZygoteConnection` checks the peer credentials;
//! `rbabi_app::zygote::check_spawn_security` is the same check).

use std::path::PathBuf;
use std::sync::Mutex;

use rbabi_app::zygote::{AppSpawn, MountExternal, ZygoteClient, ZygoteError};
use rbproc::{ProcessStartRequest, ZygoteKind};

use crate::traits::ProcessStarter;

/// The WebView zygote: a child of the root zygote (`ZygoteProcess.startChildZygote`, `webkit/WebViewZygote.java`) that has loaded the
/// provider's native library with the shared RELRO and forks the isolated renderer / GPU services of the WebView package.
struct Running {
    client: ZygoteClient,
    pid: i32,
}

/// What `WebViewZygote.sPackage` stands for: the provider the zygote is started for.
#[derive(Debug, Clone)]
pub struct WebViewSpec {
    pub package: String,
    pub abi: String,
    /// `Build.SUPPORTED_ABIS` joined with `,`.
    pub accepted_abis: String,
    /// `UserHandle.getSharedAppGid(appId)` of the provider (access to the shared app GID for ART profiles).
    pub shared_app_gid: i32,
    /// `ApplicationInfo.writeToParcel` of the provider package (`preloadApp`).
    pub app_info_parcel: Vec<u8>,
}

#[derive(Default)]
struct WebViewSlot {
    spec: Option<WebViewSpec>,
    running: Option<Running>,
}

pub struct ZygoteProcessStarter {
    path: PathBuf,
    client: Mutex<Option<ZygoteClient>>,
    webview: Mutex<WebViewSlot>,
    /// `--pkg-data-info-map` / bind-mount of app data dirs (`ProcessList.mAppDataIsolationEnabled`). Needs the zygote's
    /// mount namespace setup; off unless the rootfs supports it.
    pub data_isolation: bool,
}

impl ZygoteProcessStarter {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        ZygoteProcessStarter { path: socket_path.into(), client: Mutex::new(None), webview: Mutex::new(WebViewSlot::default()), data_isolation: false }
    }

    /// Wraps an already connected client (tests with a `FakeZygote` on a socketpair).
    pub fn with_client(client: ZygoteClient) -> Self {
        ZygoteProcessStarter { path: PathBuf::new(), client: Mutex::new(Some(client)), webview: Mutex::new(WebViewSlot::default()), data_isolation: false }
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
        s.disabled_compat_changes = if req.disabled_compat_changes.is_empty() { crate::compat::disabled_for(req.target_sdk_version) } else { req.disabled_compat_changes.clone() };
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
                // The zygote comes up a few seconds after the service roster (rbserver is "ready" long before it): a start asked for in that
                // window waits for its socket instead of failing (an app launched the moment Android boots).
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
                loop {
                    match ZygoteClient::connect_path(&self.path) {
                        Ok(c) => {
                            *g = Some(c);
                            break;
                        }
                        Err(e) if !self.path.as_os_str().is_empty() && std::time::Instant::now() < deadline => {
                            let _ = e;
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                }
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

/// `WebViewZygote.connectToZygoteIfNeededLocked`'s `startChildZygote` request.
pub fn webview_zygote_spawn(abi: &str, accepted_abis: &str, shared_app_gid: i32, socket_name: &str) -> AppSpawn {
    AppSpawn::child_zygote(
        WEBVIEW_ZYGOTE_INIT,
        "webview_zygote",
        WEBVIEW_ZYGOTE_UID,
        WEBVIEW_ZYGOTE_UID,
        vec![shared_app_gid],
        0,
        "webview_zygote",
        abi,
        accepted_abis,
        None,
        FIRST_ISOLATED_UID,
        i32::MAX,
        socket_name,
    )
}

pub const WEBVIEW_ZYGOTE_INIT: &str = "com.android.internal.os.WebViewZygoteInit";
/// `Process.WEBVIEW_ZYGOTE_UID`.
pub const WEBVIEW_ZYGOTE_UID: i32 = 1053;
/// `Process.FIRST_ISOLATED_UID`.
pub const FIRST_ISOLATED_UID: i32 = 99000;

impl ZygoteProcessStarter {
    /// `WebViewZygote.onWebViewProviderChanged`: the provider package changed (or went away: `None`). A running zygote is closed and
    /// killed (its children live on until the dependents of the old package are killed); the next fork starts a new one.
    pub fn set_webview_provider(&self, spec: Option<WebViewSpec>) {
        let mut g = self.webview.lock().unwrap();
        g.spec = spec;
        Self::stop_locked(&mut g);
    }

    fn stop_locked(g: &mut WebViewSlot) {
        if let Some(r) = g.running.take() {
            drop(r.client);
            unsafe { libc::kill(r.pid, libc::SIGKILL) };
        }
    }

    /// `WebViewZygote.getProcess()`: the zygote of the current provider, started if it is not running: forked from the root zygote
    /// (`startChildZygote`), connected through its abstract socket, and told to preload the provider (`preloadApp`: native library
    /// with the shared RELRO + `preloadInZygote`). Returns the pid.
    pub fn ensure_webview_zygote(&self) -> Result<i32, String> {
        let mut g = self.webview.lock().unwrap();
        self.ensure_locked(&mut g)
    }

    fn ensure_locked(&self, g: &mut WebViewSlot) -> Result<i32, String> {
        if let Some(r) = &g.running {
            return Ok(r.pid);
        }
        let spec = g.spec.clone().ok_or("Cannot connect to zygote, no package specified")?;
        let socket = format!("{WEBVIEW_ZYGOTE_INIT}/{}", unique_id());
        let child = webview_zygote_spawn(&spec.abi, &spec.accepted_abis, spec.shared_app_gid, &socket);
        let pid = self.with_connection(|c| c.spawn(&child).map(|r| r.pid))?;
        // `ZygoteProcess.waitForConnectionToZygote`: the child needs a moment to listen (50 ms retries, up to a minute)
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut client = loop {
            match ZygoteClient::connect_abstract(&socket) {
                Ok(c) => break c,
                Err(e) => {
                    if std::time::Instant::now() > deadline {
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                        return Err(format!("webview zygote (pid {pid}) never listened on {socket}: {e}"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        };
        match client.preload_app(&spec.app_info_parcel) {
            Ok(true) => {}
            // it still forks, without the preloaded provider: the children load it themselves
            Ok(false) => eprintln!("rbsvc-am: webview zygote (pid {pid}): preloadApp reported a failure"),
            Err(e) => {
                unsafe { libc::kill(pid, libc::SIGKILL) };
                return Err(format!("webview zygote preload failed: {e}"));
            }
        }
        g.running = Some(Running { client, pid });
        Ok(pid)
    }

    /// `WebViewZygote.getPackageName()`: set from the provider change on, whether the zygote runs yet or not.
    pub fn webview_zygote_package(&self) -> Option<String> {
        self.webview.lock().unwrap().spec.as_ref().map(|s| s.package.clone())
    }

    pub fn webview_zygote_pid(&self) -> Option<i32> {
        self.webview.lock().unwrap().running.as_ref().map(|r| r.pid)
    }

    fn start_in_webview_zygote(&self, req: &ProcessStartRequest) -> Result<i32, String> {
        let spawn = self.spawn_for(req);
        let mut g = self.webview.lock().unwrap();
        self.ensure_locked(&mut g)?;
        let r = g.running.as_mut().expect("ensure_locked started it");
        match r.client.spawn(&spawn) {
            Ok(r) => Ok(r.pid),
            Err(e) => {
                // a dead zygote: forget it, the next fork starts a new one
                Self::stop_locked(&mut g);
                Err(e.to_string())
            }
        }
    }
}

fn unique_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:016x}-{:04x}-{}", t, std::process::id() & 0xffff, N.fetch_add(1, Ordering::Relaxed))
}

impl ProcessStarter for ZygoteProcessStarter {
    fn start(&self, req: &ProcessStartRequest) -> Result<i32, String> {
        match req.zygote {
            ZygoteKind::Regular => {
                let spawn = self.spawn_for(req);
                self.with_connection(|c| c.spawn(&spawn).map(|r| r.pid))
            }
            ZygoteKind::Webview => self.start_in_webview_zygote(req),
            ZygoteKind::AppZygote => Err("app zygotes are not supported".to_string()),
        }
    }
}
