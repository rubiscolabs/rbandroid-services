//! The composition root: builds every service in startup order, connects the traits of the adapters to each other
//! (docs/SYSTEM.md has the diagram), registers everything with the service manager.
//!
//! Startup order (each step needs only the steps before it):
//!  1. binder + service manager handle (done by `main`)
//!  2. permission service (`rbsvc-perm`): system config XMLs, `permissionmgr`, `appops`, `permission_checker`, ...
//!  3. package manager (`rbsvc-pm`) over the `installd` service, boot scan, hand the scan to the permission service
//!  4. activity manager (`rbsvc-am`): zygote starter, package/permission queries, `activity`
//!  5. window / display manager (`rbsvc-window`) + input + surfaces
//!  6. activity-task manager (`rbsvc-task`) wired to the window manager (`WmHooks`/`ShellTasks`) and to the activity manager
//!  7. input method (`rbsvc-ime`), notifications (`rbsvc-notify`)
//!  8. the table-driven faces of rbmisc/rbnet, then every roster name that is still unserved gets the catch-all stub
//!  9. system ready: `systemReady` of each, `sys.boot_completed`
//!
//! With `Options::shell_bus` (`--shell-bus`, `RB_SHELL=1`) a step 1b builds the shell bridge (`rbshell`, over the session D-Bus)
//! before everything else, steps 2-8 hand it to their seams, and a step 10 attaches its answers (`crate::shellglue`).

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use rbabi_app::Configuration;
use rbbinder::{ProcessState, Remotable, SpIBinder};
use rbsvc_am::boot::DefaultBootInfo;
use rbsvc_am::kernel::LinuxKernelOps;
use rbsvc_am::timer::ThreadScheduler;
use rbsvc_am::zygote::ZygoteProcessStarter;
use rbsvc_am::{ActivityManager, AmOptions, Host as AmHost, SystemClock};
use rbsvc_perm::{FileStore, PermService};
use rbsvc_task::{Hosts, TaskService, TaskServiceConfig};
use rbsvc_window::deps::{Deps as WindowDeps, ShellHost};

use crate::amglue::*;
use crate::permglue::*;
use crate::pmglue::Pkgs;
use crate::sm;
use crate::stub::TraceLog;
use crate::wmglue::*;

/// What the command line decides.
#[derive(Clone, Debug)]
pub struct Options {
    /// Binder device as this process sees it.
    pub device: String,
    /// `ANDROID_DATA` (`/data`).
    pub data: String,
    /// The Android root as this process sees it (`/` inside the Android namespace, a rootfs directory on the dev machine).
    pub root: String,
    /// Serve only the catch-all stubs (stages 1-4 of docs/BOOT.md).
    pub stubs_only: bool,
    /// The zygote socket.
    pub zygote_socket: String,
    /// Packages the shell may start background services of (Rubisco policy of the bring-up, see docs/SYSTEM.md).
    pub bg_allow: Vec<String>,
    /// Display size in pixels and density.
    pub display: (i32, i32, i32),
    /// Skip the boot scan of the system partitions (measure / debug).
    pub no_scan: bool,
    /// Log what the glue does (activity, window, shell).
    pub verbose: bool,
    /// rbsf's host is the Rubisco compositor over Wayland (`--wayland` or `$WAYLAND_DISPLAY`) instead of the headless host of the VM
    pub wayland: bool,
    /// `sys.boot_completed` through the property service socket (`""` = do not).
    pub property_socket: String,
    /// The Rubisco shell over the session D-Bus (`--shell-bus` / `RB_SHELL=1`, `crate::shellglue`): off, the bring-up doubles
    /// (`AutoShell`, `LogKeyboard`, `NoShellPrompt`) stay in place and no bus is needed.
    pub shell_bus: bool,
    /// The bridge's configuration (`None`: `crate::shellglue::config_from_env()`).
    pub shell_config: Option<rbshell::ShellConfig>,
    /// Install / update / uninstall confirmations the user would be asked for are taken as accepted (`--confirm accept`; desktop windows,
    /// where no shell prompt exists): no `STATUS_PENDING_USER_ACTION`, the install just goes through. `--confirm prompt` keeps the shell's dialog.
    pub auto_confirm: bool,
    /// `--desktop-dir DIR`: write a `.desktop` entry (and the icon) of every installed app that has a launcher into `DIR/applications` and
    /// `DIR/icons` and keep them current, named `<app id>.desktop` like the window's app id (`android.<package>`), for a host desktop that
    /// wants its dash / alt-tab to show the app's name and icon (`tools/host/rbandroid-show.sh --desktop-entries` mirrors them).
    pub desktop_dir: Option<String>,
    /// The device's safe area for apps (`--insets-profile`, docs/core/rbshell.md 5.8); `None` = `shell` with the shell bridge, else `desktop`.
    pub insets_profile: Option<crate::insetsglue::Profile>,
    /// `--insets-ctl FILE`: lines appended to it are commands (`rotation DEG`, `keyboard PX`, `transient show|hide`, `profile NAME`); tests and tools.
    pub insets_ctl: Option<String>,
    /// `--pip-ctl FILE`: lines appended to it drive the picture-in-picture window (`crate::pipctl`; tests and tools).
    pub pip_ctl: Option<String>,
    /// `--insets-debug`: tint the system bars, the cutout and the gesture edges on every window of the compositor.
    pub insets_debug: bool,
    /// The compositor's text-input (`zwp_text_input_v3`) on the Android windows: `None` = on for desktop windows, off with the shell bridge (the shell's keyboard is
    /// drawn over the window and reaches Android as the IME inset of `Keyboard.Inset`; one mechanism, docs/core/rbshell.md 5.8). `--text-input on|off`.
    pub text_input: Option<bool>,
    /// `--no-starting-window`: no splash screens (the toplevel of a task appears with its first Android window, as before; for before / after comparisons)
    pub no_starting_window: bool,
    /// Google services policy (`--google`, docs/GOOGLE.md); `None` = microG when its pinned APKs are in `google_src`, else the image's own.
    pub google: Option<crate::google::Mode>,
    /// Where the pinned microG APKs are (`--google-src`).
    pub google_src: String,
    /// microG's FakeStore as `com.android.vending` (`--google-store fakestore|none`).
    pub google_fake_store: bool,
    /// `--location-host HOST:PORT`: Rubisco's location service (`rbandroid-locationd`'s line protocol) as the source of the `gps` / `network` providers.
    pub location_host: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            device: "/dev/binder".into(),
            data: "/data".into(),
            root: "/".into(),
            stubs_only: false,
            zygote_socket: "/dev/socket/zygote".into(),
            bg_allow: vec![],
            display: (1080, 2340, 400),
            no_scan: false,
            verbose: true,
            wayland: false,
            property_socket: "/dev/socket/property_service".into(),
            shell_bus: false,
            shell_config: None,
            auto_confirm: false,
            desktop_dir: None,
            insets_profile: None,
            insets_ctl: None,
            pip_ctl: None,
            insets_debug: false,
            text_input: None,
            no_starting_window: false,
            google: None,
            google_src: "/rbs/google".into(),
            google_fake_store: true,
            location_host: None,
        }
    }
}

/// Everything that lives for the life of the server.
pub struct System {
    pub cm: SpIBinder,
    pub opts: Options,
    pub perm: Arc<PermService>,
    pub perm_glue: Arc<PermGlue>,
    pub pkgs: Arc<Pkgs>,
    pub pm: rbsvc_pm::PmService,
    pub am: ActivityManager,
    pub window: rbsvc_window::WindowService,
    pub task: TaskService,
    pub ime: Arc<rbsvc_ime::ImeSvc>,
    pub notify: rbsvc_notify::NotifyServer,
    pub shell: Arc<AutoShell>,
    /// The shell bridge (`Options::shell_bus`).
    pub bridge: Option<Arc<rbshell::ShellBridge>>,
    pub trace: Arc<TraceLog>,
    pub boot_report: Option<rbpm::scan::BootReport>,
    /// `WebViewUpdateService` (None when the image has no provider list).
    pub webview: Option<Arc<crate::webviewglue::WebViewGlue>>,
    pub timings: Vec<(String, f32)>,
    /// bindings that must stay alive
    keep: Vec<Box<dyn std::any::Any + Send + Sync>>,
}

fn log(m: impl AsRef<str>) {
    eprintln!("rbserver: {}", m.as_ref());
}

fn add(cm: &SpIBinder, name: &str, b: &SpIBinder, isolated: bool) -> Result<(), String> {
    sm::add_service(cm, name, b, isolated, crate::DUMP_PRIORITY_DEFAULT).map_err(|e| format!("addService({name}): {e}"))
}

impl System {
    /// Builds and registers all services. `ps` must be open and its thread pool started (services may be called while
    /// others are still being built).
    pub fn start(ps: &Arc<ProcessState>, opts: Options, trace: Arc<TraceLog>) -> Result<System, String> {
        let t0 = Instant::now();
        let mut timings = vec![];
        let mut step = |name: &str, t: &mut Instant| {
            let d = t.elapsed().as_secs_f32();
            timings.push((name.to_string(), d));
            log(format!("[{:6.2}s] {name} ({d:.2}s)", t0.elapsed().as_secs_f32()));
            *t = Instant::now();
        };
        let mut t = Instant::now();
        let counts = crate::count::Counts::new();
        let cm = crate::count::CountingCm::wrap(ps.context_manager(), counts.clone());
        let cm2 = cm.clone();
        let root = opts.root.trim_end_matches('/').to_string();
        // PlatformCompat: which behaviour changes (edge-to-edge enforcement from target SDK 35...) are off for an app of a given target SDK
        let compat = rbsvc_am::compat::CompatTable::load(std::path::Path::new(if root.is_empty() { "/" } else { &root }));
        log(format!("compat changes: {} from the image's compatconfig (edge-to-edge enforced from target SDK 35: {})", compat.len(), compat.is_enabled(309578419, 35).unwrap_or(false)));
        rbsvc_am::compat::install(compat);

        // ---- 1b. the shell bridge (opt-in): first, so every seam below can be handed to it; it never waits for the shell
        let sbridge: Option<Arc<rbshell::ShellBridge>> = opts.shell_bus.then(|| crate::shellglue::connect(opts.shell_config.clone()));
        if let Some(b) = &sbridge {
            crate::shellglue::wire_hosts(b); // IStatusBarService's host and the screen requests: both capture their host at step 8
        }

        // ---- 1c. Google services policy (docs/GOOGLE.md): verify + stage microG, so the allowlist and the package policy below are final.
        // The installer daemon is needed (native libraries of the staged APKs), so it is awaited here instead of at step 3.
        let installd_inner = wait_installd(&cm)?;
        let data = opts.data.trim_end_matches('/').to_string();
        let cpu_abi = if cfg!(target_arch = "x86_64") { "x86_64" } else { "arm64-v8a" };
        let (google, google_log) = crate::google::Google::resolve(opts.google, &opts.google_src, &data, opts.google_fake_store).activate(cpu_abi, rbpm::infogen::instruction_set_for_abi(cpu_abi), &|req| installd_inner.extract_native_libs(req).map_err(|e| e.message));
        for l in google_log {
            log(l);
        }

        // ---- 2. permissions
        let (mut sys_cfg, nfiles) = load_system_config(&root);
        crate::google::extend_system_config(&mut sys_cfg, google);
        // `allow-in-power-save[-except-idle]` of the image's sysconfig (`SystemConfig.getAllowInPowerSave*`): DeviceIdleController's system allowlists. Google Play services
        // is on it: exact alarms (`SCHEDULE_EXACT_ALARM` exemption), its push socket and background work rely on it (seeded in `effectglue::restore`).
        let _ = crate::effectglue::SYSTEM_POWER_SAVE_ALLOW.set((sys_cfg.allow_in_power_save.iter().cloned().collect(), sys_cfg.allow_in_power_save_except_idle.iter().cloned().collect()));
        let image_features = crate::permglue::image_features(&sys_cfg);
        let (builtin_libraries, builtin_library_bcp) = crate::permglue::builtin_libraries(&sys_cfg, &root, 36);
        crate::accountface::init(&data);
        let mut deps = rbsvc_perm::Deps::new(Box::new(FileStore::new(format!("{data}/system/rbperm"))));
        let killer = Arc::new(AmKiller { am: OnceLock::new() });
        deps.killer = killer.clone();
        deps.scheduler = Some(Arc::new(rbsvc_perm::ThreadScheduler));
        if let Some(b) = &sbridge {
            deps.prompt = b.clone(); // PermissionPrompt: the shell's permission dialogs
        }
        let _ = std::fs::create_dir_all(format!("{data}/system/rbperm"));
        let perm = PermService::new(sys_cfg, rbperm::PermissionConfig::default(), rbperm::AppOpsConfig::default(), deps);
        perm.load().map_err(|e| format!("permission state: {e}"))?;
        let perm_glue = PermGlue::new(perm.clone());
        *perm_glue.bg_allow.lock().unwrap() = opts.bg_allow.clone();
        let faces = rbsvc_perm::install(&cm, &perm).map_err(|e| format!("perm install: {e}"))?;
        step(&format!("permission service ({nfiles} sysconfig files)"), &mut t);

        // ---- 3. package manager
        let installd = Arc::new(crate::pienv::GrantsAwareInstalld { inner: installd_inner.clone(), uri: OnceLock::new() });
        let late_pm_sender = Arc::new(crate::pienv::LatePmSender { sender: OnceLock::new() });
        let broadcasts = Arc::new(PmBroadcasts { am: OnceLock::new(), webview: OnceLock::new(), perm: perm_glue.clone(), log: opts.verbose });
        let mut config = rbsvc_pm::install::default_config(&data);
        config.builtin_libraries = builtin_libraries;
        config.builtin_library_bcp = builtin_library_bcp;
        config.auto_confirm_user_actions = opts.auto_confirm;
        google.configure_pm(&mut config);
        config.fingerprint = std::env::var("RB_FINGERPRINT").unwrap_or_else(|_| "rubisco/rbserver/2".into());
        let pm_dir = format!("{data}/system/rbpm");
        let _ = std::fs::create_dir_all(&pm_dir);
        // with the bridge: the package manager's broadcasts also keep the app grid current (the APK is looked up once `pkgs`
        // exists), and its install / uninstall confirmations are the shell's dialogs
        let apk_slot: Arc<OnceLock<Arc<Pkgs>>> = Arc::new(OnceLock::new());
        let mut test_prompt: Option<Arc<TestShellPrompt>> = None;
        let (pm_sink, pm_prompt): (Arc<dyn rbsvc_pm::traits::BroadcastSink>, Arc<dyn rbsvc_pm::traits::ShellPrompt>) = match &sbridge {
            Some(b) => {
                let slot = apk_slot.clone();
                let apk_of = move |p: &str| slot.get()?.app_info(p, 0)?.source_dir.map(std::path::PathBuf::from);
                (b.desktop_sync(broadcasts.clone(), apk_of), b.clone())
            }
            None if opts.desktop_dir.is_some() => {
                // desktop windows: no shell bridge, but the apps still get `.desktop` entries the host desktop can pick up
                let writer = crate::desktopglue::writer(opts.desktop_dir.as_deref().unwrap_or("/out/desktop"));
                let slot = apk_slot.clone();
                let apk_of = move |p: &str| slot.get()?.app_info(p, 0)?.source_dir.map(std::path::PathBuf::from);
                let sink: Arc<dyn rbsvc_pm::traits::BroadcastSink> = Arc::new(rbshell::desktop::DesktopSync::new(broadcasts.clone(), writer, apk_of));
                (sink, Arc::new(NoShellPrompt) as Arc<dyn rbsvc_pm::traits::ShellPrompt>)
            }
            None => match TestShellPrompt::from_env() {
                // `RB_SHELL_CONFIRM=accept|deny`: a stand-in for the shell's dialog that answers after a moment (stage 8's installer flow)
                Some(t) => {
                    let t = Arc::new(t);
                    test_prompt = Some(t.clone());
                    (broadcasts.clone(), t as Arc<dyn rbsvc_pm::traits::ShellPrompt>)
                }
                None => (broadcasts.clone(), Arc::new(NoShellPrompt)),
            },
        };
        let mut pdeps = rbsvc_pm::Deps::new(config, &pm_dir, installd.clone(), perm_glue.clone(), pm_sink, pm_prompt);
        // the image's features that something here backs + the Rubisco defaults; no GL/Vulkan under the software UI policy
        pdeps.features = rbsvc_pm::host::system_features_for_image(&image_features, rbpm::consts::software_ui_forced());
        // the hardware bridges this machine backs (sensors from the sensor hub, audio output / microphone, the host's cameras): docs/core/{sensors,audio}.md, docs/CAMERA.md
        for name in crate::sensorface::features().into_iter().chain(crate::audioface::features()).chain(crate::camface::features()) {
            if !pdeps.features.iter().any(|f| f.name.as_deref() == Some(name)) {
                pdeps.features.push(rbpm::host::FeatureInfo { name: Some(name.into()), version: 0, gl_es_version: 0 });
            }
        }
        let feature_versions = rbabi_app::sdk_features::sdk_feature_versions(pdeps.features.iter().filter_map(|f| Some((f.name.as_deref()?, f.version))));
        pdeps.intent_sender = late_pm_sender.clone();
        // the Linux bridge package (docs/core/desktop-bridges.md): its source, and the role holders from RoleManager
        pdeps.source = crate::bridgeglue::pm_source();
        pdeps.roles = crate::bridgeglue::pm_roles();
        let handles = rbsvc_pm::install(&cm, pdeps).map_err(|e| format!("package install: {e}"))?;
        let pm = handles.service;
        if let Some(t) = &test_prompt {
            t.set_pm(pm.clone());
        }
        let pkgs = Pkgs::new(pm.shared().clone());
        let _ = apk_slot.set(pkgs.clone());
        perm_glue.set_pm(pm.shared().clone());
        step("package manager registered", &mut t);
        let mut boot_report = None;
        if !opts.no_scan {
            let mut parts = rbsvc_pm::install::boot_partitions(&root, &data);
            // compressed system packages (Chrome, WebView, Trichrome): decompress next to the data, scan the copies as system packages
            let extra = rbsvc_pm::stubs::expand(&parts, &data, &mut |l| log(l));
            parts.extend(extra);
            parts.insert(0, rbpm::scan::ScanPartition::new(&format!("{root}/system/framework"), rbpm::scan::PartitionKind::System, true));
            parts.extend(google.partition()); // microG's staged privileged apps (after the image's partitions: same names would win by version)
            if crate::bridgeglue::prepare_partition(&data) {
                parts.push(crate::bridgeglue::bridge_partition(&data));
            }
            let rep = pm.boot(&parts);
            let n = perm_glue.sync_all();
            if google.mode == crate::google::Mode::Image {
                // the image's own Google apps: the platform's default grants (`etc/default-permissions/*.xml`) are what Play services / Play Store expect
                let g = crate::imagegrants::ImageGrants::load(&root);
                log(format!("default grants: {} exception(s) of the image's default-permissions", g.exceptions.len()));
                perm.with_rbperm(|rb| rb.grant_default_permissions(0, &g));
            }
            if google.mode == crate::google::Mode::Microg {
                perm.with_rbperm(|rb| rb.grant_default_permissions(0, &crate::google::MicrogGrants));
                perm.with_rbperm(|rb| rb.perms.set_pinned_app_grants(crate::google::pinned_app_grants()));
            }
            log(format!("package scan: scanned {} (from cache {}, parsed {}), failures {:?}; {n} packages handed to the permission service", rep.scanned, rep.from_cache, rep.parsed, rep.failures));
            boot_report = Some(rep);
            step("package scan + permissions", &mut t);
        }
        if let Some(b) = &sbridge {
            crate::shellglue::sync_grid_in_background(b, &pkgs);
        } else if let Some(d) = &opts.desktop_dir {
            crate::desktopglue::sync_in_background(crate::desktopglue::writer(d), &pkgs);
        }
        rbsvc_perm::PackageEvents::on_system_ready(&*perm);

        // ---- 4. activity manager
        let clock: Arc<dyn rbsvc_am::Clock> = Arc::new(SystemClock);
        let sched = ThreadScheduler::new(clock.clone());
        let lookup_cm = cm.clone();
        let lookup: Arc<dyn Fn(&str) -> Option<SpIBinder> + Send + Sync> = Arc::new(move |n| sm::get_service(&lookup_cm, n).ok().flatten());
        // app processes answer hasSystemFeature for the SDK-defined features from this array (SystemFeaturesCache), not from the package manager
        let boot = DefaultBootInfo::new(Configuration::for_display(opts.display.0, opts.display.1, opts.display.2), &feature_versions, lookup)?;
        let zygote_starter = Arc::new(ZygoteProcessStarter::new(&opts.zygote_socket));
        let host = AmHost {
            clock,
            scheduler: sched,
            packages: pkgs.clone(),
            perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }),
            boot: Arc::new(BootInfo(boot)),
            starter: zygote_starter.clone(),
            kernel: Arc::new(LinuxKernelOps::new()),
        };
        // `Build.HW_TIMEOUT_MULTIPLIER` (ro.hw_timeout_multiplier) of the AMS timeouts: the test rig (a guest under `/rbs`, often sharing the host with several
        // other guests) starts an app process in far more than the 10 s of `PROC_START_TIMEOUT`, and a healthy CTS process was killed mid-class
        // ("startup timeout"). `RB_HW_TIMEOUT_MULTIPLIER` overrides; the rig default is 6, a phone 1.
        let hw_mult: u64 = std::env::var("RB_HW_TIMEOUT_MULTIPLIER").ok().and_then(|v| v.parse().ok()).unwrap_or(if std::path::Path::new("/rbs").is_dir() { 6 } else { 1 }).max(1);
        let mut am_opts = AmOptions { trace: opts.verbose, ..AmOptions::default() };
        am_opts.proc.proc_start_timeout *= hw_mult;
        let am = ActivityManager::new(host, am_opts);
        let bridge = Arc::new(TaskBridge { notify: OnceLock::new(), pm: OnceLock::new(), task: OnceLock::new(), am: OnceLock::new(), pm_service: OnceLock::new(), perm: perm.clone(), log: opts.verbose });
        let _ = bridge.am.set(am.core.clone());
        let _ = bridge.pm.set(pkgs.clone());
        am.add_sink(bridge.clone());
        let _ = broadcasts.am.set(am.clone());
        let _ = killer.am.set(am.clone());
        crate::googleglue::wire(pm.shared(), &am.core, &perm_glue); // account + location managers: package / activity / permission seams (docs/GOOGLE.md)
        if let Some(a) = &opts.location_host {
            crate::locationface::LocationHost::start(crate::locationface::global().clone(), a.clone());
        }
        let installed = am.install(&cm)?;
        log(format!("activity manager registered: {:?}", installed.names));
        step("activity manager", &mut t);

        // ---- 5. window manager + display
        let shell = AutoShell::new(opts.verbose);
        let wmglue = WmGlue::new(pkgs.clone(), (opts.display.0, opts.display.1), opts.verbose);
        // the Rubisco compositor path (the phone): rbwayland is the host of rbsf; the VM keeps the logging host
        let wl = opts.wayland.then(|| crate::waylandglue::WaylandLink::new(opts.display.2, opts.verbose));
        if let Some(wl) = &wl {
            // window titles are the apps' own labels (the launcher entry's `Name=`, the same text), and each app's last window size is remembered
            let (pk, locale) = (pkgs.clone(), rbshell::ShellConfig::default().locale_tag());
            // Reading the label out of the APK (zip, binary manifest, resource table) takes 350-400 ms for a big app. `setTaskDescription` asks for it on
            // the app's own binder call (its main thread waits for the reply: every activity change cost a visible stall), so it is read once per
            // (apk, class) and kept; an update installs a new apk path / the cache lives as long as the server.
            let label_cache: std::sync::Mutex<std::collections::HashMap<(std::path::PathBuf, String), Option<String>>> = Default::default();
            let _ = wl.labeler.set(Arc::new(move |package: &str, class: &str| {
                let apk = pk.app_info(package, 0)?.source_dir.map(std::path::PathBuf::from)?;
                let key = (apk.clone(), class.to_string());
                if let Some(l) = label_cache.lock().unwrap().get(&key) {
                    return l.clone();
                }
                let l = rbshell::desktop::activity_label(&apk, class, &locale);
                label_cache.lock().unwrap().insert(key, l.clone());
                l
            }));
            let (pk2, locale2) = (pkgs.clone(), rbshell::ShellConfig::default().locale_tag());
            let _ = wl.icons.set(Arc::new(move |package: &str| {
                let apk = pk2.app_info(package, 0)?.source_dir.map(std::path::PathBuf::from)?;
                rbshell::desktop::launcher_icon_rgba(&apk, &locale2)
            }));
            // the starting window of an activity: its theme's colours and its icon (docs/core/rbwayland.md "Starting windows")
            let (pk3, locale3) = (pkgs.clone(), rbshell::ShellConfig::default().locale_tag());
            if !opts.no_starting_window {
                let _ = wl.splash.set(Arc::new(move |package: &str, class: &str, night: bool| {
                    let apk = pk3.app_info(package, 0)?.source_dir.map(std::path::PathBuf::from)?;
                    match rbshell::splash::resolve(&apk, class, night, &locale3)? {
                        rbshell::splash::Resolution::Splash(spec) => Some(crate::waylandglue::starting_content(spec)),
                        rbshell::splash::Resolution::Skip(_) => None,
                    }
                }));
                // the platform's resource table is parsed once (~170 ms): not on the first launch's way to its first pixel
                std::thread::spawn(|| {
                    let _ = rbshell::splash::framework();
                });
            }
            let night = wl.clone();
            let _ = crate::effectglue::UI_MODE_OBSERVER.set(Arc::new(move |m| night.ui_mode_changed(m)));
            let _ = wl.sizes_file.set(std::path::PathBuf::from(format!("{data}/system/rbwayland-window-sizes")));
            let _ = shell.wayland.set(wl.clone());
            let _ = wmglue.wayland.set(wl.clone());
            if let Some(b) = &sbridge {
                // one name for the compositor window and the shell's per-app signals
                let _ = wl.app_id_prefix.set(b.config().app_id_prefix.clone());
            } else if let Some(p) = std::env::var("RB_APP_ID_PREFIX").ok().filter(|p| !p.is_empty()) {
                // no shell bridge (phone bring-up, docs/INTEGRATION.md 4): `RB_APP_ID_PREFIX=waydroid.` gives the compositor windows the
                // names rbcomposite / rbdev key on (`waydroid.<package>`) without the D-Bus bridge
                let _ = wl.app_id_prefix.set(p);
            }
        }
        let sf = crate::sfglue::Sf::start(&cm, opts.verbose, wl.as_ref().map(|l| (l, rbwayland::Config { default_window_size: (opts.display.0, opts.display.1), text_input: opts.text_input.unwrap_or(!opts.shell_bus), ..Default::default() })))?;
        let surfaces = crate::sfglue::SfSurfaces::new(sf.sf.clone(), opts.verbose);
        let input = crate::inputglue::InputGlue::start((opts.display.0, opts.display.1), opts.verbose);
        if let Some(wl) = &wl {
            // the compositor's pointer / keyboard / touch / text input (desktop windows) end in the same dispatcher
            let _ = wl.input.set(input.clone());
            // Android's pointer capture (`View.requestPointerCapture`): the compositor's pointer is locked to the window
            let capture_link = wl.clone();
            input.observe_pointer_capture(Arc::new(move |c| capture_link.capture_changed(c)));
            let core = am.core.clone();
            let _ = wl.force_stop.set(Arc::new(move |p: &str| {
                // never on the compositor's dispatch thread: the activity manager takes its own locks
                let (core, p) = (core.clone(), p.to_string());
                std::thread::spawn(move || core.force_stop_package(&p, 0));
            }));
        }
        let callers = Arc::new(Callers { perms: perm_glue.clone(), pkgs: pkgs.clone() });
        // with the bridge, the effects of the window manager go to both: AutoShell keeps the Wayland directory / the log
        let window_host: Arc<dyn ShellHost> = match &sbridge {
            Some(b) => Arc::new(crate::shellglue::HostTee { first: shell.clone(), second: b.clone() }),
            None => shell.clone(),
        };
        let sf_surfaces = surfaces.clone();
        let mut wdeps = WindowDeps::new(callers, window_host, input.clone(), surfaces, rbwm::DisplaySpec::builtin(opts.display.0, opts.display.1, opts.display.2));
        wdeps.activities = wmglue.clone();
        // rbwm -> input method service (requested IME visibility, focus loss, removal): attached to the service at step 7
        let late_ime = Arc::new(std::sync::Mutex::new(rbsvc_ime::rbwm_glue::LateImeBridge::new()));
        let wh = rbsvc_window::install(&cm, wdeps_with_ime(&mut wdeps, late_ime.clone())).map_err(|e| format!("window install: {e}"))?;
        let window = wh.service.clone();
        let _ = wmglue.window.set(window.clone());
        if let Some(wl) = &wl {
            let _ = wl.window.set(window.clone());
        }
        input.set_window_service(window.clone());
        // the device's safe area: bars, cutout, corners, gesture edges and rotation of the display (docs/core/rbshell.md 5.8)
        let insets_profile = opts.insets_profile.clone().unwrap_or(if sbridge.is_some() { crate::insetsglue::Profile::Shell } else { crate::insetsglue::Profile::default_for(opts.wayland, opts.display) });
        let insets = crate::insetsglue::InsetsGlue::new(insets_profile.clone(), opts.display.2, opts.verbose)?;
        insets.attach_window(&window);
        let _ = input.insets.set(insets.clone());
        if let Some(wl) = &wl {
            let _ = wl.insets.set(insets.clone());
        }
        if opts.insets_debug {
            insets.enable_debug_overlay(sf_surfaces.clone());
        }
        if insets_profile == crate::insetsglue::Profile::Shell {
            insets.watch_rotation_file();
        }
        step("window + display", &mut t);

        // ---- 6. activity-task manager
        let starter = Arc::new(TaskStarter { am: am.core.clone(), task: OnceLock::new() });
        let hosts = Hosts {
            resolver: pkgs.clone(),
            starter: starter.clone(),
            wm: wmglue.clone(),
            shell: match &sbridge {
                Some(b) => crate::shellglue::tasks_tee(wmglue.clone(), b), // WmGlue keeps driving rbwm; the bridge follows
                None => wmglue.clone(),
            },
            clock: Arc::new(rbsvc_task::SystemClock::new()),
            permissions: perm_glue.clone(),
        };
        let mut tcfg = TaskServiceConfig::default();
        // picture-in-picture: with the Rubisco shell the display is the screen and the PiP window has real screen coordinates; for a desktop
        // window (`--wayland` without the shell bridge) the PiP window is its own toplevel / overlay and its rectangle is parked beyond the display
        // (`RB_PIP_PLACEMENT=display|detached` forces one)
        tcfg.core.pip.placement = match std::env::var("RB_PIP_PLACEMENT").ok().as_deref() {
            Some("display") => rbtask::PipPlacement::OnDisplay,
            Some("detached") => rbtask::PipPlacement::Detached,
            _ if wl.is_some() && sbridge.is_none() => rbtask::PipPlacement::Detached,
            _ => rbtask::PipPlacement::OnDisplay,
        };
        let task = TaskService::new(tcfg, hosts);
        let _ = wmglue.task.set(task.clone());
        task.spawn_timer();
        rbsvc_task::install(&cm, &task).map_err(|e| format!("activity_task install: {e}"))?;
        let _ = bridge.task.set(task.clone());
        if let Some(wl) = &wl {
            let _ = wl.task.set(task.clone());
            // the apps' first configuration is the first window's size and density, not the phone default of the task service
            let _ = wl.default_size.set((opts.display.0, opts.display.1));
            task.set_display(opts.display.0, opts.display.1, opts.display.2);
        }
        let _ = starter.task.set(task.clone());
        if let Some(p) = &opts.pip_ctl {
            crate::pipctl::watch(p.into(), task.clone());
        }
        insets.attach_task(&task);
        step("activity_task", &mut t);

        // ---- 6b. PendingIntents + URI grants (rbpi) and the seams that use them
        let dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let uri_env = Arc::new(crate::pienv::UriEnvImpl { pkgs: pkgs.clone(), perms: perm_glue.clone(), am: am.core.clone(), dirty: dirty.clone() });
        let _ = std::fs::create_dir_all(format!("{data}/system/rbpi"));
        let uri_store: Arc<dyn rbpi::core::uri::UriStore> = Arc::new(rbpi::core::uri::FileStore(format!("{data}/system/rbpi/uri-grants.txt").into()));
        let task_bridge = rbpi::svc::TaskBridge::new(task.clone());
        let rbpi_inst = rbpi::svc::install::install(&am, &cm, task_bridge.clone(), uri_env, Some(uri_store)).map_err(|e| format!("rbpi install: {e}"))?;
        task_bridge.attach(rbpi_inst.pending_intents.clone());
        let _ = installd.uri.set(rbpi_inst.uri_grants.clone());
        let _ = late_pm_sender.sender.set(rbpi::svc::PmSender { svc: rbpi_inst.pending_intents.clone() });
        crate::pienv::spawn_persist_timer(rbpi_inst.uri_grants.clone(), dirty);
        step("PendingIntents + uri_grants (rbpi)", &mut t);

        // ---- 7. input method, notifications
        let ime_window = Arc::new(OnceLock::new());
        let _ = ime_window.set(window.clone());
        let mut hooks = rbsvc_ime::Hooks::new(rbsvc_ime::ThreadScheduler::new());
        hooks.env = Arc::new(ImeEnv { window: ime_window.clone(), pkgs: pkgs.clone() });
        hooks.tokens = Arc::new(ImeTokens);
        hooks.perms = perm_glue.clone();
        let keyboard = crate::imeglue::LogKeyboard::new(opts.verbose);
        match &sbridge {
            Some(b) => hooks.shell = Some(b.clone()), // ShellKeyboard: the shell's on-screen keyboard
            None => hooks.shell = Some(keyboard.clone()),
        }
        // the keyboard's height becomes the display's IME inset (rbime -> rbwm); every call goes through a queue so the window service's lock order is never entered from inside an IME call
        let (inset_tx, inset_rx) = std::sync::mpsc::channel::<(i32, i32, bool)>();
        {
            let w = window.clone();
            std::thread::Builder::new().name("ime-insets".into()).spawn(move || {
                while let Ok((d, h, v)) = inset_rx.recv() {
                    w.set_ime_insets(d, h, v);
                }
            }).map_err(|e| format!("ime-insets thread: {e}"))?;
        }
        let inset_tx = std::sync::Mutex::new(inset_tx);
        hooks.wm = Some(Arc::new(rbsvc_ime::rbwm_glue::FnWmBridge(move |d, h, v| {
            let _ = inset_tx.lock().unwrap_or_else(|e| e.into_inner()).send((d, h, v));
        })));
        let ime = rbsvc_ime::ImeSvc::new(rbime::ImeConfig::default(), hooks);
        late_ime.lock().unwrap_or_else(|e| e.into_inner()).attach(&ime);
        let _ = keyboard.svc.set(Arc::downgrade(&ime));
        if let Some(ctl) = &opts.insets_ctl {
            // tests and tools: `keyboard PX` plays the shell's keyboard of that height (no shell bridge)
            let k = keyboard.clone();
            insets.watch_ctl(ctl.into(), Arc::new(move |px| k.set_height(px)));
        }
        if let Some(b) = &sbridge {
            b.attach_ime(ime.clone());
        }
        rbsvc_ime::install(&cm, &ime).map_err(|e| format!("input_method install: {e}"))?;
        add(&cm, crate::sensorface::SERVICE, &crate::sensorface::binder(), false)?;
        add(&cm, crate::inputglue::INPUT_SHELL_SERVICE, &crate::inputglue::input_shell_binder(input.clone()), false)?;
        ime.system_ready();
        let notify = crate::notifyglue::build(&pkgs, &perm_glue, rbpi_inst.pending_intents.clone());
        rbsvc_notify::install(&cm, &notify).map_err(|e| format!("notification install: {e}"))?;
        let _ = bridge.notify.set(notify.clone());
        if let Some(b) = &sbridge {
            notify.set_shell(b.clone()).map_err(|e| format!("shell sink: {e}"))?; // ShellSink + the shell as the privileged listener
            b.attach_notifications(notify.shell_binder());
        }
        step("input_method, notification", &mut t);

        let _ = faces;
        add(&cm, crate::count::DEBUG_SERVICE, &SpIBinder::new_local(crate::count::DebugService { counts: counts.clone() }), false)?;
        spawn_activity_watch(task.clone());
        crate::procstate::spawn(task.clone(), am.core.clone());
        // ---- 8. the table-driven faces: rbmisc's 24 interfaces and the networking services
        crate::netface::set_env(Arc::new(crate::netface::PkgPermEnv { pkgs: pkgs.clone(), perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }) }));
        crate::miscface::set_env(Arc::new(crate::miscface::PermMiscEnv { pkgs: pkgs.clone(), perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }) }));
        crate::miscface::set_job_binder(crate::miscface::AmJobBinder::new(am.core.clone()));
        crate::storageface::set_env(Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }));
        let mut served: Vec<String> = vec![];
        let mut serve = |f: crate::facade::TableFace| {
            let name = f.service.clone();
            match add(&cm2, &name, &f.into_binder(), true) {
                Ok(()) => served.push(name),
                Err(e) => log(e),
            }
        };
        for t in rbmisc::binder::ALL {
            serve(crate::miscface::build(t, &trace));
        }
        for f in crate::miscface::extra_faces(&trace) {
            serve(f);
        }
        let content = crate::appface::content_service(&trace);
        add(&cm2, "content", &content.into_binder(), true)?;
        // `webviewupdate`: the real WebViewUpdateService (docs/SYSTEM.md 15); `start()` at the end of the boot, with the zygote and the AM running
        let webview = match crate::webviewglue::WebViewGlue::new(crate::webviewglue::Wiring {
            root: std::path::PathBuf::from(&opts.root),
            data: std::path::PathBuf::from(&data),
            pm: pkgs.pm.clone(),
            am: am.core.clone(),
            starter: zygote_starter.clone(),
            log: opts.verbose,
        }) {
            Ok(w) => {
                am.add_sink(w.clone());
                let _ = broadcasts.webview.set(w.clone());
                let perms: Arc<dyn rbsvc_am::PermissionQuery> = Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() });
                match add(&cm2, crate::webviewglue::SERVICE, &w.face(&trace, perms).into_binder(), true) {
                    Ok(()) => Some(w),
                    Err(e) => {
                        log(e);
                        None
                    }
                }
            }
            Err(e) => {
                log(format!("webview: {e} (no WebView provider service: apps that load a WebView get no package)"));
                None
            }
        };
        for f in crate::appface::build(&trace, std::path::Path::new(&opts.root), (opts.display.0 as i32, opts.display.1 as i32), Some(input.clone())) {
            serve(f);
        }
        // `domain_verification`: the manifests' app-link hosts from the package manager, the user's selections persisted under /data/system
        crate::domainface::set_env(Arc::new(crate::domainface::PmDomainEnv { pkgs: pkgs.clone(), perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }) }));
        serve(crate::domainface::build(&trace, std::path::Path::new(&data)));
        for f in crate::sysface::build(&trace) {
            serve(f);
        }
        for f in crate::netface::build(&trace) {
            serve(f);
        }
        crate::netface::wire_job_network();
        if let Some(n) = crate::netface::net_system() {
            crate::vpnglue::bind_sink(&n, am.core.clone());
            let _ = crate::vpnglue::wire_headless(&n);
        }
        let bg_exempt: Arc<dyn Fn(&str) + Send + Sync> = {
            let g = perm_glue.clone();
            Arc::new(move |p: &str| {
                let mut v = g.bg_allow.lock().unwrap();
                if !v.iter().any(|x| x == p) {
                    v.push(p.to_string());
                }
            })
        };
        // ---- 8a. autofill (`IAutoFillManager`): replaces rbmisc's stub, which answered "no autofill service" to everything
        {
            let (shell_af, rubisco): (Option<Arc<dyn rbsvc_autofill::traits::ShellAutofill>>, Option<Arc<dyn rbautofill::CredentialProviders>>) = match &sbridge {
                Some(b) => (Some(b.autofill_shell()), Some(b.credential_providers() as Arc<dyn rbautofill::CredentialProviders>)),
                None => (None, None),
            };
            let (af, bin, ctl) = crate::autofillglue::build(pkgs.clone(), task.clone(), am.core.clone(), bg_exempt.clone(), &data, &rbshell::ShellConfig::default().locale_tag(), shell_af, rubisco);
            if let Some(b) = &sbridge {
                b.autofill().set_core(Arc::new(crate::autofillglue::SvcCore(af.clone())));
            }
            crate::autofillglue::spawn_settings_watch(af.clone(), &data);
            // the credential manager (`ICredentialManager`): replaces the stub of sysface
            let (cshell, crubisco): (Option<Arc<dyn rbsvc_autofill::credential::ShellCredentials>>, Option<Arc<dyn rbautofill::CredentialProviders>>) = match &sbridge {
                Some(b) => (Some(b.credential_shell()), Some(b.credential_providers() as Arc<dyn rbautofill::CredentialProviders>)),
                None => (None, None),
            };
            let (cred, cbin) = crate::autofillglue::build_credential(pkgs.clone(), task.clone(), am.core.clone(), bg_exempt.clone(), &data, &rbshell::ShellConfig::default().locale_tag(), cshell, crubisco);
            if let Some(b) = &sbridge {
                b.autofill().set_credential_core(Arc::new(crate::autofillglue::CredCore(cred.clone())));
            }
            // `safety_center` (`ISafetyCenterManager`, the Safety Center mainline module's service): not part of our roster. Google Play services' Password Checkup
            // initializer does `getSystemService(SafetyCenterManager.class)!!` and dies (FATAL EXCEPTION `getValue(...) must not be null`, the GMS process restarts in a loop)
            // when the service does not exist. A device without Safety Center answers `isSafetyCenterEnabled() = false` (transaction 1); nothing else is called then.
            let sc = SpIBinder::new_local(rbbinder::binder::FnService {
                descriptor: "android.safetycenter.ISafetyCenterManager".into(),
                f: |code: u32, d: &mut rbbinder::Parcel, r: &mut rbbinder::Parcel, _f: u32| {
                    if code == rbbinder::FIRST_CALL_TRANSACTION && d.enforce_interface("android.safetycenter.ISafetyCenterManager") {
                        r.write_no_exception();
                        r.write_bool(false);
                        0
                    } else {
                        rbbinder::status::UNKNOWN_TRANSACTION
                    }
                },
            });
            match add(&cm2, "safety_center", &sc, false) {
                Ok(()) => log("safety_center installed (disabled)"),
                Err(e) => log(e),
            }
            // `sec_key_att_app_id_provider`: keystore2 asks it for the application id of a key generated with an attestation challenge
            let ka = SpIBinder::new_local(crate::keyattest::KeyAttestationAppId { pkgs: pkgs.clone() });
            match add(&cm2, crate::keyattest::SERVICE_NAME, &ka, false) {
                Ok(()) => log("sec_key_att_app_id_provider installed"),
                Err(e) => log(e),
            }
            if let Err(e) = add(&cm2, rbsvc_autofill::credential::SERVICE_NAME, &cbin, true) {
                log(e);
            } else {
                log("credential service installed");
            }
            match add(&cm2, rbsvc_autofill::manager::SERVICE_NAME, &bin, true).and_then(|_| add(&cm2, crate::autofillglue::CONTROL_SERVICE, &ctl, false)) {
                Ok(()) => log("autofill service installed"),
                Err(e) => log(e),
            }
        }
        log(format!("table-driven faces: {}", served.join(" ")));
        // ---- 8b. the consumers of the power / battery / uimode / thermal / idle / alarm effects (broadcasts, configuration, battery source)
        crate::effectglue::wire(&am, &task, &data, opts.verbose);
        // Android's night mode follows the host's light/dark theme (Rubisco's settings.json), now and when it changes
        if let Some(m) = crate::miscface::misc_system() {
            crate::themeglue::spawn(m);
        }
        crate::audioface::wire_broadcasts(&am);
        // audioserver refuses every AudioTrack until system_server populated its NativePermissionController (docs/core/audio.md section 4)
        crate::audiopolicy::wire(cm.clone(), Arc::new(crate::audiopolicy::SystemSource { pkgs: pkgs.clone(), perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }) }));
        step("rbmisc + net faces", &mut t);
        // ---- 9. the desktop bridges: clipboard, Linux handlers, files, media sessions, drops (docs/core/desktop-bridges.md)
        let desk = crate::bridgeglue::start(crate::bridgeglue::Ctx {
            data: data.clone(),
            pkgs: pkgs.clone(),
            task: task.clone(),
            window: window.clone(),
            wl: wl.clone(),
            app_id_prefix: match &sbridge {
                Some(b) => b.config().app_id_prefix.clone(),
                None => std::env::var("RB_APP_ID_PREFIX").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "waydroid.".into()),
            },
            uri_grants: rbpi_inst.uri_grants.clone(),
            verbose: opts.verbose,
        });
        // `cmd activity ...` / `cmd package ...` / `am` / `pm` (IBinder.shellCommand): handlers per interface (docs/INTEGRATION.md 8.2)
        crate::shellcmds::register_all(&pm, &am, &task, &window);
        // a force-stopped package: its install sessions are abandoned, its notifications cancelled
        let _ = bridge.pm_service.set(pm.clone());
        am.add_handler(Arc::new(ForceStopCleanup { pm: pm.clone(), notify: notify.clone(), log: opts.verbose }));
        // ---- 10. the shell bridge's answers, now that every service exists (prompts, privacy, rbam, input)
        if let Some(b) = &sbridge {
            crate::shellglue::wire_late(b, crate::shellglue::Late { perm: &perm, pm: &pm, task: &task, am: &am, input: &input, insets: &insets });
            step("shell bridge", &mut t);
        }
        let mut sys = System {
            cm: cm.clone(),
            opts,
            perm,
            perm_glue,
            pkgs,
            pm,
            am,
            window,
            task,
            ime,
            notify,
            shell,
            bridge: sbridge,
            trace,
            boot_report,
            webview,
            timings,
            keep: vec![Box::new(desk), Box::new(content), Box::new(input), Box::new(keyboard), Box::new(sf), Box::new(rbpi_inst), Box::new(task_bridge), Box::new(wmglue), Box::new(bridge), Box::new(starter), Box::new(broadcasts), Box::new(killer)],
        };
        sys.finish_boot(t0);
        Ok(sys)
    }

    /// Step 8-9: the remaining roster names, system ready, `sys.boot_completed`.
    fn finish_boot(&mut self, t0: Instant) {
        // every roster name nobody serves yet answers through the catch-all stub (and logs what apps ask of it)
        let served: Vec<String> = sm::list_services(&self.cm, 0b1111).unwrap_or_default();
        let mut n = 0;
        for (name, descriptor, _) in crate::roster::ROSTER {
            if served.iter().any(|s| s == name) || ABSENT.contains(name) {
                continue;
            }
            // a neutral table face where the interface is known (nothing configured, nothing present), the throwing catch-all otherwise
            let binder = match crate::neutralface::face_for(name, &self.trace) {
                Some(f) => f.into_binder(),
                None => SpIBinder::Local(Arc::new(crate::stub::UnimplementedService::new(name, descriptor, self.trace.clone()))),
            };
            if add(&self.cm, name, &binder, true).is_ok() {
                n += 1;
            }
        }
        log(format!("{n} roster names served by the catch-all stub"));
        self.am.system_ready();
        if !self.opts.property_socket.is_empty() {
            match rbprops::client::set_property(std::path::Path::new(&self.opts.property_socket), "sys.boot_completed", "1") {
                Ok(0) => log("sys.boot_completed=1"),
                Ok(c) => log(format!("sys.boot_completed: property service answered {c:#x}")),
                Err(e) => log(format!("sys.boot_completed: {e}")),
            }
        }
        crate::effectglue::boot_completed_hook();
        // `SystemServer.startOtherServices`: `mWebViewUpdateService.prepareWebViewInSystemServer()` once the package and activity managers run
        if let Some(w) = &self.webview {
            w.start();
        }
        log(format!("SYSTEM READY after {:.2}s", t0.elapsed().as_secs_f32()));
    }

    pub fn registered(&self) -> usize {
        sm::list_services(&self.cm, 0b1111).map(|l| l.len()).unwrap_or(0)
    }
}

/// Roster names that a device without the matching hardware / property does not publish at all (`getSystemService` then returns null, which apps
/// handle; the catch-all made every call throw instead): `persistent_data_block` starts only when `ro.frp.pst` names a partition.
const ABSENT: &[&str] = &["persistent_data_block"];

fn wdeps_with_ime(d: &mut WindowDeps, ime: rbsvc_window::deps::SharedImeBridge) -> WindowDeps {
    // the bridge forwards to the IME service once it exists (step 7); until then its calls are dropped
    WindowDeps { callers: d.callers.clone(), shell: d.shell.clone(), input: d.input.clone(), surfaces: d.surfaces.clone(), activities: d.activities.clone(), ime: Some(ime), default_display: d.default_display.clone(), auto_toast_timeout: true }
}

/// `installd` is a separate process (rbinstalld, root): wait for it like `Installer.connect` does.
fn wait_installd(cm: &SpIBinder) -> Result<Arc<dyn rbsvc_pm::traits::InstalldApi>, String> {
    for _ in 0..200 {
        if let Ok(Some(b)) = sm::get_service(cm, "installd") {
            return Ok(Arc::new(rbsvc_pm::installd::BinderInstalld::new(rbinstalld::client::InstalldClient::new(b))));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err("installd did not register within 10 s".into())
}

/// A test stand-in for the shell's install/uninstall dialog (`RB_SHELL_CONFIRM=accept|deny`, no shell bridge): answers every
/// confirmation request through the same calls the shell makes (`setPermissionsResult` / `confirmUninstall`) after `RB_SHELL_CONFIRM_MS`
/// (default 1500) milliseconds, so the app sees `STATUS_PENDING_USER_ACTION` first and the result later, like with a person.
pub struct TestShellPrompt {
    accept: bool,
    delay_ms: u64,
    pm: OnceLock<rbsvc_pm::PmService>,
}

impl TestShellPrompt {
    pub fn from_env() -> Option<TestShellPrompt> {
        let accept = match std::env::var("RB_SHELL_CONFIRM").ok()?.as_str() {
            "accept" | "yes" | "1" => true,
            "deny" | "no" | "0" => false,
            _ => return None,
        };
        let delay_ms = std::env::var("RB_SHELL_CONFIRM_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        Some(TestShellPrompt { accept, delay_ms, pm: OnceLock::new() })
    }
    pub fn set_pm(&self, pm: rbsvc_pm::PmService) {
        let _ = self.pm.set(pm);
    }
}

impl rbsvc_pm::traits::ShellPrompt for TestShellPrompt {
    fn request_user_confirmation(&self, req: &rbpm::host::ConfirmationRequest) {
        log(format!("shell confirmation requested (test shell answers {} in {} ms): {req:?}", if self.accept { "ACCEPT" } else { "DENY" }, self.delay_ms));
        let (accept, ms, id, kind) = (self.accept, self.delay_ms, req.session_id, req.kind.clone());
        let Some(pm) = self.pm.get().cloned() else { return };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            let r = match kind {
                rbpm::host::ConfirmationKind::Install { .. } => pm.set_permissions_result(id, accept),
                rbpm::host::ConfirmationKind::Uninstall { .. } => pm.confirm_uninstall(id, accept),
            };
            log(format!("test shell answered session/token {id}: {r:?}"));
        });
    }
}

/// The shell's install/uninstall confirmation: none yet, the request is logged and stays pending.
pub struct NoShellPrompt;
impl rbsvc_pm::traits::ShellPrompt for NoShellPrompt {
    fn request_user_confirmation(&self, req: &rbpm::host::ConfirmationRequest) {
        log(format!("shell confirmation requested (no shell connected): {req:?}"));
    }
}

/// Logs every state change of every activity record (`rbserver: task: pkg/Cls -> Resumed`): the lifecycle evidence for apps that
/// have no log lines of their own (stage 7).
fn spawn_activity_watch(task: TaskService) {
    std::thread::Builder::new()
        .name("rbtask-watch".into())
        .spawn(move || {
            let mut last: std::collections::HashMap<u64, String> = Default::default();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let now: Vec<(u64, String)> = task.with_core(|c| {
                    c.all_activities()
                        .into_iter()
                        .map(|a| {
                            let comp = c.activity_component(a).map(|x| format!("{}/{}", x.package, x.class)).unwrap_or_default();
                            let st = c.activity_state(a).map(|s| format!("{s:?}")).unwrap_or_default();
                            let fin = if c.activity_finishing(a) { " finishing" } else { "" };
                            (a.0, format!("{comp} -> {st}{fin}"))
                        })
                        .collect()
                });
                for (id, s) in &now {
                    if last.get(id) != Some(s) {
                        eprintln!("rbserver: task: activity#{id} {s}");
                        last.insert(*id, s.clone());
                    }
                }
                let alive: std::collections::HashSet<u64> = now.iter().map(|x| x.0).collect();
                last.retain(|k, _| alive.contains(k));
            }
        })
        .expect("watch thread");
}
