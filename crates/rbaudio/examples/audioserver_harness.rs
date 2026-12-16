//! Runs the real Android 16 `audioserver` (AudioFlinger + AudioPolicyService, from the extracted rootfs) against this HAL, in
//! the VM rig. See `tools/audioserver-smoke.sh`, which builds this and starts the VM.
//!
//! Inside the VM, as root: this process
//!  1. becomes the context manager (`rbsm`) of the guest's `/dev/binderfs/binder`, declaring the audio HAL instances,
//!  2. runs the HAL (`Services`) in another binder process state and registers it,
//!  3. starts `smoke` (the chroot helper of tools/android) running `/system/bin/audioserver`,
//!  4. after a while runs `dumpsys media.audio_flinger` and `dumpsys media.audio_policy` in the same way,
//!  5. prints the services that got registered and the HAL transactions that audioserver made (`RBAUDIO_TRACE`).
//!
//! Arguments: `--smoke PATH --root /mnt/data --config DIR --props FILE [--secs N] [--backend null|wav]`.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbaudio::backend::null::NullBackend;
use rbaudio::driver::SystemClock;
use rbaudio::service::{service_names, HalOptions, Services};
use rbbinder::ProcessState;
use rbsm::{Declared, ServiceManager};

struct Decl(Vec<String>);

impl Declared for Decl {
    fn is_declared(&self, name: &str) -> bool {
        self.0.iter().any(|n| n == name)
    }
    fn declared_instances(&self, iface: &str) -> Vec<String> {
        self.0.iter().filter_map(|n| n.strip_prefix(&format!("{iface}/")).map(|s| s.to_string())).collect()
    }
}

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

fn chroot_cmd(smoke: &str, root: &str, binds: &[(String, String)], script: &str) -> Command {
    let mut c = Command::new(smoke);
    c.arg(root);
    for (s, d) in binds {
        c.arg("--bind").arg(format!("{s}:{d}"));
    }
    c.args(["--", "/system/bin/sh", "-c", script]);
    c
}

fn main() {
    let smoke = arg("--smoke").expect("--smoke");
    let root = arg("--root").unwrap_or_else(|| "/mnt/data".into());
    let config = arg("--config").expect("--config DIR");
    let props = arg("--props").expect("--props FILE");
    let secs: u64 = arg("--secs").and_then(|s| s.parse().ok()).unwrap_or(20);
    unsafe { std::env::set_var("RBAUDIO_TRACE", "1") };

    let dev = "/dev/binderfs/binder";
    let declared = Decl(vec![
        service_names::MODULE.into(),
        service_names::CONFIG.into(),
        service_names::EFFECT_FACTORY.into(),
        service_names::SOUND_DOSE_FACTORY.into(),
    ]);
    let sm = ServiceManager::with_declared(declared);
    let sm_ps = ProcessState::open(dev, 4).expect("open binder");
    sm_ps.become_context_manager(Arc::new(sm.clone())).expect("become the context manager");
    sm_ps.start_thread_pool();

    let hal_ps = ProcessState::open(dev, 16).unwrap();
    hal_ps.start_thread_pool();
    let hal = Services::new(HalOptions::new(Arc::new(NullBackend), Arc::new(SystemClock)));
    hal.register(&hal_ps.context_manager()).expect("register the HAL");
    eprintln!("[harness] HAL registered: {:?}", sm.service_names());

    // system_server's services that audioserver looks up: stubs that refuse every call (UnsupportedOperationException);
    // without `activity` AudioPolicyService waits for the ActivityManager and never gets published.
    let stub_ps = ProcessState::open(dev, 4).unwrap();
    stub_ps.start_thread_pool();
    let stub_names = [
        "activity", "permission", "permission_checker", "appops", "package", "package_native", "batterystats", "audio", "sensor_privacy",
        "media.metrics", "power", "activity_task", "uri_grants", "package_manager_native", "media.player", "media.extractor",
    ];
    let stub: Arc<dyn rbbinder::Remotable> = Arc::new(rbbinder::FnService {
        descriptor: "rbaudio.test.Stub".to_string(),
        f: |_c: u32, _d: &mut rbbinder::Parcel, r: &mut rbbinder::Parcel, _f: u32| {
            rbbinder::Status::unsupported("stub").write_header(r);
            rbbinder::status::OK
        },
    });
    for n in stub_names {
        rbaudio::service::add_service(&stub_ps.context_manager(), n, rbbinder::SpIBinder::Local(stub.clone())).expect("stub");
    }

    let binds: Vec<(String, String)> = vec![
        (props.clone(), "/dev/__properties__".into()),
        (format!("{config}/audio_policy_configuration.xml"), "/vendor/etc/audio_policy_configuration.xml".into()),
        (format!("{config}/audio_effects.xml"), "/vendor/etc/audio_effects.xml".into()),
        (format!("{config}/audio_effects.xml"), "/system/etc/audio_effects.xml".into()),
    ];
    let lc = "mkdir -p /linkerconfig; /apex/com.android.runtime/bin/linkerconfig --target /linkerconfig >/dev/null 2>&1;";
    let mut server = chroot_cmd(&smoke, &root, &binds, &format!("{lc} exec /system/bin/audioserver"))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn audioserver");

    // wait for audioserver to register its services
    let start = Instant::now();
    let mut seen = vec![];
    while start.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(500));
        let names = sm.service_names();
        if names != seen {
            eprintln!("[harness] t={:.1}s services: {:?}", start.elapsed().as_secs_f32(), names);
            seen = names;
        }
        if let Ok(Some(st)) = server.try_wait() {
            eprintln!("[harness] audioserver exited early: {st:?}");
            break;
        }
    }
    eprintln!("[harness] services at the end: {:?}", sm.service_names());
    {
        let mut out = chroot_cmd(&smoke, &root, &binds, &format!("{lc} /system/bin/dumpsys -l"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("dumpsys -l");
        let mut s = String::new();
        if let Some(mut o) = out.stdout.take() {
            let _ = o.read_to_string(&mut s);
        }
        let _ = out.wait();
        eprintln!("[harness] dumpsys -l: {}", s.replace('\n', " "));
    }
    for svc in ["media.audio_flinger", "media.audio_policy"] {
        if sm.get(svc).is_none() {
            eprintln!("[harness] {svc} is not registered");
            continue;
        }
        let mut out = chroot_cmd(&smoke, &root, &binds, &format!("{lc} /system/bin/dumpsys {svc}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("dumpsys");
        let mut s = String::new();
        if let Some(mut o) = out.stdout.take() {
            let _ = o.read_to_string(&mut s);
        }
        let _ = out.wait();
        eprintln!("[harness] ===== dumpsys {svc} ({} bytes) =====", s.len());
        for l in s.lines().take(120) {
            eprintln!("[dump] {l}");
        }
    }
    eprintln!("[harness] HAL open streams: {}", hal.hal.open_stream_count());
    let _ = server.kill();
    let _ = server.wait();
    eprintln!("[harness] done");
}
