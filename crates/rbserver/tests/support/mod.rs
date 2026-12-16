//! Test support: the whole composition (`rbserver::system::System::start`) over a throw-away binderfs device in the VM rig,
//! with an in-process servicemanager and a stand-in `installd` (nothing installs, so it is never called). No real Android:
//! no zygote, no rootfs, no packages (`no_scan`), no compositor.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use rbbinder::{ProcessState, SpIBinder, binderfs};
use rbserver::stub::{TraceLog, UnimplementedService};
use rbserver::system::{Options, System};
use rbsm::ServiceManager;

pub struct Booted {
    pub sys: System,
    pub dir: PathBuf,
    pub client: Arc<ProcessState>,
    _sm: Arc<ProcessState>,
    _srv: Arc<ProcessState>,
}

/// Boots the composition. `tweak` edits the options (the directories are already temp ones). Call at most once per test
/// binary: `netface`'s network system is a process-wide singleton.
pub fn boot(name: &str, tweak: impl FnOnce(&mut Options, &PathBuf)) -> Booted {
    // the container's eth0 does not exist here: networks only come from the push API
    unsafe { std::env::set_var("RB_NET_HOST", "0") };
    let dir = std::env::temp_dir().join(format!("rbserver-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for d in ["root", "data"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS (run through the VM runner)");
    let dev = binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    let srv = ProcessState::open(&dev, 16).unwrap();
    srv.start_thread_pool();
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    let installd = SpIBinder::Local(Arc::new(UnimplementedService::new("installd", "android.os.IInstalld", log.clone())));
    rbserver::sm::add_service(&srv.context_manager(), "installd", &installd, false, 8).unwrap();

    let mut o = Options::default();
    o.device = dev.display().to_string();
    o.root = dir.join("root").to_string_lossy().into_owned();
    o.data = dir.join("data").to_string_lossy().into_owned();
    o.no_scan = true;
    o.verbose = false;
    o.property_socket = String::new();
    o.zygote_socket = dir.join("zygote").to_string_lossy().into_owned();
    tweak(&mut o, &dir);
    let sys = System::start(&srv, o, log).expect("System::start");

    let client = ProcessState::open(&dev, 4).unwrap();
    client.start_thread_pool();
    Booted { sys, dir, client, _sm: sm_ps, _srv: srv }
}
