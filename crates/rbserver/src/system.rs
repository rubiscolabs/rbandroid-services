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

        // ---- 1b. the shell bridge (opt-in): first, so every seam below can be handed to it; it never waits for the shell
        let sbridge: Option<Arc<rbshell::ShellBridge>> = opts.shell_bus.then(|| crate::shellglue::connect(opts.shell_config.clone()));
        if let Some(b) = &sbridge {
            crate::shellglue::wire_hosts(b); // IStatusBarService's host and the screen requests: both capture their host at step 8
        }

        // ---- 2. permissions
        let (sys_cfg, nfiles) = load_system_config(&root);
        let image_features = crate::permglue::image_features(&sys_cfg);
        let (builtin_libraries, builtin_library_bcp) = crate::permglue::builtin_libraries(&sys_cfg, &root, 36);
        let data = opts.data.trim_end_matches('/').to_string();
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
        let installd = Arc::new(crate::pienv::GrantsAwareInstalld { inner: wait_installd(&cm)?, uri: OnceLock::new() });
        let late_pm_sender = Arc::new(crate::pienv::LatePmSender { sender: OnceLock::new() });
        let broadcasts = Arc::new(PmBroadcasts { am: OnceLock::new(), perm: perm_glue.clone(), log: opts.verbose });
        let mut config = rbsvc_pm::install::default_config(&data);
        config.builtin_libraries = builtin_libraries;
        config.builtin_library_bcp = builtin_library_bcp;
        config.auto_confirm_user_actions = opts.auto_confirm;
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
        let feature_versions = rbabi_app::sdk_features::sdk_feature_versions(pdeps.features.iter().filter_map(|f| Some((f.name.as_deref()?, f.version))));
        pdeps.intent_sender = late_pm_sender.clone();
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
            parts.insert(0, rbpm::scan::ScanPartition::new(&format!("{root}/system/framework"), rbpm::scan::PartitionKind::System, true));
            let rep = pm.boot(&parts);
            let n = perm_glue.sync_all();
            log(format!("package scan: scanned {} (from cache {}, parsed {}), failures {:?}; {n} packages handed to the permission service", rep.scanned, rep.from_cache, rep.parsed, rep.failures));
            boot_report = Some(rep);
            step("package scan + permissions", &mut t);
        }
        if let Some(b) = &sbridge {
            crate::shellglue::sync_grid_in_background(b, &pkgs);
        }
        rbsvc_perm::PackageEvents::on_system_ready(&*perm);

        // ---- 4. activity manager
        let clock: Arc<dyn rbsvc_am::Clock> = Arc::new(SystemClock);
        let sched = ThreadScheduler::new(clock.clone());
        let lookup_cm = cm.clone();
        let lookup: Arc<dyn Fn(&str) -> Option<SpIBinder> + Send + Sync> = Arc::new(move |n| sm::get_service(&lookup_cm, n).ok().flatten());
        // app processes answer hasSystemFeature for the SDK-defined features from this array (SystemFeaturesCache), not from the package manager
        let boot = DefaultBootInfo::new(Configuration::for_display(opts.display.0, opts.display.1, opts.display.2), &feature_versions, lookup)?;
        let host = AmHost {
            clock,
            scheduler: sched,
            packages: pkgs.clone(),
            perms: Arc::new(AmPerms { glue: perm_glue.clone(), pkgs: pkgs.clone() }),
            boot: Arc::new(BootInfo(boot)),
            starter: Arc::new(ZygoteProcessStarter::new(&opts.zygote_socket)),
            kernel: Arc::new(LinuxKernelOps::new()),
        };
        let am = ActivityManager::new(host, AmOptions { trace: opts.verbose, ..AmOptions::default() });
        let bridge = Arc::new(TaskBridge { notify: OnceLock::new(), pm: OnceLock::new(), task: OnceLock::new(), am: OnceLock::new(), perm: perm.clone(), log: opts.verbose });
        let _ = bridge.am.set(am.core.clone());
        let _ = bridge.pm.set(pkgs.clone());
        am.add_sink(bridge.clone());
        let _ = broadcasts.am.set(am.clone());
        let _ = killer.am.set(am.clone());
        let installed = am.install(&cm)?;
        log(format!("activity manager registered: {:?}", installed.names));
        step("activity manager", &mut t);

        // ---- 5. window manager + display
        let shell = AutoShell::new(opts.verbose);
        let wmglue = WmGlue::new(pkgs.clone(), (opts.display.0, opts.display.1), opts.verbose);
        // the Rubisco compositor path (the phone): rbwayland is the host of rbsf; the VM keeps the logging host
        let wl = opts.wayland.then(|| crate::waylandglue::WaylandLink::new(opts.display.2, opts.verbose));
        if let Some(wl) = &wl {
            let _ = shell.wayland.set(wl.clone());
            let _ = wmglue.wayland.set(wl.clone());
            if let Some(b) = &sbridge {
                // one name for the compositor window and the shell's per-app signals
                let _ = wl.app_id_prefix.set(b.config().app_id_prefix.clone());
            }
        }
        let sf = crate::sfglue::Sf::start(&cm, opts.verbose, wl.as_ref().map(|l| (l, rbwayland::Config { default_window_size: (opts.display.0, opts.display.1), ..Default::default() })))?;
        let surfaces = crate::sfglue::SfSurfaces::new(sf.sf.clone(), opts.verbose);
        let input = crate::inputglue::InputGlue::start((opts.display.0, opts.display.1), opts.verbose);
        if let Some(wl) = &wl {
            // the compositor's pointer / keyboard / touch / text input (desktop windows) end in the same dispatcher
            let _ = wl.input.set(input.clone());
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
        let mut wdeps = WindowDeps::new(callers, window_host, input.clone(), surfaces, rbwm::DisplaySpec::builtin(opts.display.0, opts.display.1, opts.display.2));
        wdeps.activities = wmglue.clone();
        let wh = rbsvc_window::install(&cm, wdeps_with_ime(&mut wdeps)).map_err(|e| format!("window install: {e}"))?;
        let window = wh.service.clone();
        let _ = wmglue.window.set(window.clone());
        if let Some(wl) = &wl {
            let _ = wl.window.set(window.clone());
        }
        input.set_window_service(window.clone());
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
        let task = TaskService::new(TaskServiceConfig::default(), hosts);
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
        let ime = rbsvc_ime::ImeSvc::new(rbime::ImeConfig::default(), hooks);
        let _ = keyboard.svc.set(Arc::downgrade(&ime));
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
        for f in crate::appface::build(&trace, std::path::Path::new(&opts.root), (opts.display.0 as i32, opts.display.1 as i32)) {
            serve(f);
        }
        for f in crate::netface::build(&trace) {
            serve(f);
        }
        crate::netface::wire_job_network();
        log(format!("table-driven faces: {}", served.join(" ")));
        // ---- 8b. the consumers of the power / battery / uimode / thermal / idle / alarm effects (broadcasts, configuration, battery source)
        crate::effectglue::wire(&am, &task, &data, opts.verbose);
        step("rbmisc + net faces", &mut t);
        // ---- 10. the shell bridge's answers, now that every service exists (prompts, privacy, rbam, input)
        if let Some(b) = &sbridge {
            crate::shellglue::wire_late(b, crate::shellglue::Late { perm: &perm, pm: &pm, task: &task, am: &am, input: &input });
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
            timings,
            keep: vec![Box::new(content), Box::new(input), Box::new(keyboard), Box::new(sf), Box::new(rbpi_inst), Box::new(task_bridge), Box::new(wmglue), Box::new(bridge), Box::new(starter), Box::new(broadcasts), Box::new(killer)],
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
            if served.iter().any(|s| s == name) {
                continue;
            }
            let svc: Arc<dyn Remotable> = Arc::new(crate::stub::UnimplementedService::new(name, descriptor, self.trace.clone()));
            if add(&self.cm, name, &SpIBinder::Local(svc), true).is_ok() {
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
        log(format!("SYSTEM READY after {:.2}s", t0.elapsed().as_secs_f32()));
    }

    pub fn registered(&self) -> usize {
        sm::list_services(&self.cm, 0b1111).map(|l| l.len()).unwrap_or(0)
    }
}

fn wdeps_with_ime(d: &mut WindowDeps) -> WindowDeps {
    // the IME bridge is attached after the IME service exists (step 7); until then rbwm runs without one
    WindowDeps { callers: d.callers.clone(), shell: d.shell.clone(), input: d.input.clone(), surfaces: d.surfaces.clone(), activities: d.activities.clone(), ime: None, default_display: d.default_display.clone(), auto_toast_timeout: true }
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
