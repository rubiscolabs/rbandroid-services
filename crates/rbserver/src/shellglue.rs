//! The opt-in composition of the shell bridge (`rbshell`, over the session D-Bus): `--shell-bus` / `RB_SHELL=1`.
//!
//! Off (the default), nothing here runs and the bring-up wiring stays as it was (`AutoShell`, `LogKeyboard`, `NoShellPrompt`,
//! no notification sink, no privacy indicator): the stage scripts do not need a session bus. On, [`connect`] builds the
//! [`ShellBridge`] FIRST (it never fails and never waits for the shell: a missing bus is a bridge that keeps retrying),
//! `system.rs` hands it to every seam as it builds the service, and [`wire_late`] attaches the answers once all the services
//! exist. Who does what when `--wayland` is on too:
//!
//! * `rbwayland` (through rbsf) owns the SURFACES: one `xdg_toplevel` per task, the subsurfaces, the buffers. Its window
//!   directory ([`crate::waylandglue::WaylandLink`]) is still fed by [`HostTee::first`] (the `AutoShell`), but names the windows
//!   with the bridge's app-id prefix (`waydroid.<package>`, what the shell and the desktop entries use), not `android.`.
//! * the bridge owns the METADATA the shell reads over D-Bus: app grid entries, orientation / immersive hints per app,
//!   notifications and toasts, the keyboard, permission / install / VPN prompts, the privacy indicator, `rbam`'s calls
//!   (`com.rubisco.Android.Apps`) and the compositor's input stream.
//!
//! The wiring itself is documented in docs/SYSTEM.md ("The shell bridge").

use std::path::PathBuf;
use std::sync::Arc;

use rbshell::bridge::TasksTee;
use rbshell::core::{CoreAnswers, VpnConsentSink};
use rbshell::{ShellBridge, ShellConfig};
use rbsvc_am::ActivityManager;
use rbsvc_perm::PermService;
use rbsvc_pm::PmService;
use rbsvc_task::{ShellTasks, TaskService};
use rbsvc_window::deps::ShellHost;
use rbwm::{DisplayId, Effect};

use crate::inputglue::InputGlue;
use crate::pmglue::Pkgs;

fn log(m: impl AsRef<str>) {
    eprintln!("rbserver: shell: {}", m.as_ref());
}

/// `RB_SHELL=1` (anything but empty / `0`).
pub fn enabled_by_env() -> bool {
    std::env::var("RB_SHELL").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The bridge's configuration from the environment (`ShellConfig::default()` reads `DBUS_SESSION_BUS_ADDRESS`, `HOME` and
/// `XDG_DATA_HOME` by itself): the conventional input socket, then these overrides for a root whose paths differ from the
/// shell's (bind mounts) or for tests:
/// `RB_SHELL_BUS` (a D-Bus address), `RB_SHELL_INPUT_SOCKET` (`""` = do not serve input), `RB_SHELL_APPS_DIR`,
/// `RB_SHELL_ICONS_DIR`, `RB_SHELL_HOST_ICONS_DIR`, `RB_SHELL_APP_ID_PREFIX`.
pub fn config_from_env() -> ShellConfig {
    let mut c = ShellConfig::default();
    c.input_socket = ShellConfig::default_input_socket();
    let var = |n: &str| std::env::var(n).ok();
    if let Some(v) = var("RB_SHELL_BUS").filter(|v| !v.is_empty()) {
        c.bus_address = Some(v);
    }
    if let Some(v) = var("RB_SHELL_INPUT_SOCKET") {
        c.input_socket = (!v.is_empty()).then(|| PathBuf::from(v));
    }
    if let Some(v) = var("RB_SHELL_APPS_DIR").filter(|v| !v.is_empty()) {
        c.applications_dir = v.into();
    }
    if let Some(v) = var("RB_SHELL_ICONS_DIR").filter(|v| !v.is_empty()) {
        c.icons_dir = v.into();
    }
    if let Some(v) = var("RB_SHELL_HOST_ICONS_DIR").filter(|v| !v.is_empty()) {
        c.host_icons_dir = Some(v.into());
    }
    if let Some(v) = var("RB_SHELL_APP_ID_PREFIX").filter(|v| !v.is_empty()) {
        c.app_id_prefix = v;
    }
    c
}

/// Step 1b of `system.rs`: the bridge, before any service exists.
pub fn connect(cfg: Option<ShellConfig>) -> Arc<ShellBridge> {
    let cfg = cfg.unwrap_or_else(config_from_env);
    log(format!(
        "bridge on: bus {}, app id prefix {:?}, entries {}, input socket {:?}",
        cfg.bus_address.as_deref().unwrap_or("$DBUS_SESSION_BUS_ADDRESS"),
        cfg.app_id_prefix,
        cfg.applications_dir.display(),
        cfg.input_socket
    ));
    ShellBridge::connect(cfg)
}

/// `ShellHost` for the window manager when the bridge is on: the logging / Wayland-directory host first (it keeps feeding
/// `WaylandLink` and the effect log), then the bridge (orientation and immersive hints, toplevel table). Rotation
/// freezing is kept by both; the first answers.
pub struct HostTee {
    pub first: Arc<dyn ShellHost>,
    pub second: Arc<dyn ShellHost>,
}

impl ShellHost for HostTee {
    fn on_effect(&self, effect: &Effect) {
        self.first.on_effect(effect);
        self.second.on_effect(effect);
    }
    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        self.first.freeze_rotation(display, rotation);
        self.second.freeze_rotation(display, rotation);
    }
    fn thaw_rotation(&self, display: DisplayId) {
        self.first.thaw_rotation(display);
        self.second.thaw_rotation(display);
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        self.first.is_rotation_frozen(display)
    }
}

/// `ShellTasks` for the task service: `WmGlue` first (it drives rbwm: `set_task`, `focus_task`, `remove_task`), then the bridge.
pub fn tasks_tee(wmglue: Arc<dyn ShellTasks>, bridge: &Arc<ShellBridge>) -> Arc<dyn ShellTasks> {
    Arc::new(TasksTee { first: wmglue, second: bridge.clone() })
}

/// `(package, base APK)` of every installed package, for the app grid.
pub fn installed_apks(pkgs: &Pkgs) -> Vec<(String, PathBuf)> {
    pkgs.installed_apks()
}

/// Brings the app grid in line with the package manager, off the boot path (it reads and decodes every launcher APK's icon).
pub fn sync_grid_in_background(bridge: &Arc<ShellBridge>, pkgs: &Arc<Pkgs>) {
    let (bridge, pkgs) = (bridge.clone(), pkgs.clone());
    let spawned = std::thread::Builder::new().name("rbshell-grid".into()).spawn(move || {
        let t = std::time::Instant::now();
        let apks = installed_apks(&pkgs);
        let r = bridge.desktop().sync_all(&apks);
        log(format!(
            "app grid: {} packages, {} entries written, {} without launcher, {} removed, {} failed ({:.1}s)",
            apks.len(),
            r.written.len(),
            r.no_launcher.len(),
            r.removed.len(),
            r.failed.len(),
            t.elapsed().as_secs_f32()
        ));
        for (p, e) in r.failed.iter().take(5) {
            log(format!("app grid: {p}: {e}"));
        }
    });
    if let Err(e) = spawned {
        log(format!("app grid thread: {e}"));
    }
}

/// The roles of the shell's "Default apps" page: (id, label, Android role, how candidates are found: action, category, data URI).
const ROLES: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("browser", "Browser app", "android.app.role.BROWSER", "android.intent.action.VIEW", "android.intent.category.BROWSABLE", "http://example.com/"),
    ("dialer", "Phone app", "android.app.role.DIALER", "android.intent.action.DIAL", "", "tel:123"),
    ("sms", "SMS app", "android.app.role.SMS", "android.intent.action.SENDTO", "", "smsto:123"),
    ("home", "Home app", "android.app.role.HOME", "android.intent.action.MAIN", "android.intent.category.HOME", ""),
    ("assistant", "Assistant app", "android.app.role.ASSISTANT", "android.intent.action.ASSIST", "", ""),
    ("gallery", "Gallery app", "android.app.role.SYSTEM_GALLERY", "android.intent.action.MAIN", "android.intent.category.APP_GALLERY", ""),
    ("notes", "Notes app", "android.app.role.NOTES", "android.intent.action.CREATE_NOTE", "", ""),
    ("wallet", "Wallet app", "android.app.role.WALLET", "android.intent.action.MAIN", "android.intent.category.APP_WALLET", ""),
];

/// `[{"role","label","holder":"<package>|linux|","candidates":["pkg",...]}]` for `Apps.Roles`: holders from `RoleManager`, candidates = the
/// packages with an activity answering the role's intent (a package manager query, `MATCH_ALL`).
fn roles_json(pm: &PmService) -> String {
    use rbpm::intent::{Intent, Uri};
    let Some(misc) = crate::miscface::misc_system() else { return "[]".into() };
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = vec![];
    for (id, label, role, action, category, data) in ROLES {
        if !misc.role_available(role) {
            continue;
        }
        let holder = misc.role_holders(role, 0).into_iter().next().map(|h| if h == "com.rubisco.linuxbridge" { "linux".to_string() } else { h }).unwrap_or_default();
        let mut intent = Intent { action: Some((*action).into()), ..Default::default() };
        if !category.is_empty() {
            intent.categories.insert((*category).into());
        }
        if !data.is_empty() {
            intent.data = Some(Uri::parse(data));
        }
        if *id == "browser" || *id == "gallery" || *id == "home" {
            intent.categories.insert("android.intent.category.DEFAULT".into());
        }
        let mut cands: Vec<String> = pm
            .with_pm(|p| p.query_intent_activities(rbpm::Caller::system(), &intent, None, rbpm::consts::MATCH_ALL, 0))
            .into_iter()
            .filter_map(|r| r.activity_info.map(|a| a.c.package_name))
            .map(|p| if p == "com.rubisco.linuxbridge" { "linux".to_string() } else { p })
            .collect();
        cands.sort();
        cands.dedup();
        let cj: Vec<String> = cands.iter().map(|c| format!("\"{}\"", esc(c))).collect();
        out.push(format!("{{\"role\":\"{id}\",\"label\":\"{label}\",\"holder\":\"{}\",\"candidates\":[{}]}}", esc(&holder), cj.join(",")));
    }
    format!("[{}]", out.join(","))
}

/// Hands the bridge to the two seams that capture their host when their service is built (step 8, before [`wire_late`]):
/// `IStatusBarService`'s effects (`statusbarface::set_host`: panels, disable flags, nav bar mode... as calls to the shell's NEW
/// `com.rubisco.Shell.StatusBar`, `docs/core/rbshell.md` 5.7) and the screen requests of `DeviceHost` (`devicehost::set_screen`:
/// `com.rubisco.Shell.Screen.RequestState`). With `RB_DEVICE_HOST=logind` the status bar's shutdown / reboot / restart also
/// reach logind. Called right after [`connect`], so it is "late" only in that it needs nothing but the bridge.
pub fn wire_hosts(bridge: &Arc<ShellBridge>) {
    crate::statusbarface::set_host(bridge.clone());
    crate::devicehost::set_screen(bridge.clone());
    if crate::devicehost::kind_from_env() == crate::devicehost::HostKind::Logind {
        bridge.attach_power(crate::devicehost::system_device().logind.clone());
    }
    wire_biometrics(bridge);
    log("status bar host and screen requests wired");
}

/// `RB_BIOMETRICS=dbus`: the `auth` / `fingerprint` / `face` faces ask the Rubisco biometrics service (`com.rubisco.Biometrics` on the
/// system bus, `DBUS_SYSTEM_BUS_ADDRESS` else the standard socket) and show `BiometricPrompt` through the shell. `RB_BIOMETRICS_USER` is the
/// Linux user Android user 0 is (default: `USER`, then `rubisco`). Unset: no hardware, as before.
fn wire_biometrics(bridge: &Arc<ShellBridge>) {
    if std::env::var("RB_BIOMETRICS").as_deref() != Ok("dbus") {
        return;
    }
    let addr = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap_or_else(|_| "unix:path=/run/dbus/system_bus_socket".into());
    let user = std::env::var("RB_BIOMETRICS_USER").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "rubisco".into());
    let system = rbshell::dbus::Bus::connect(rbshell::dbus::BusConfig::with_address(&addr));
    let host = rbshell::biometrics::DbusBiometrics::start(system, bridge.prompts().clone(), &user);
    crate::authface::set_biometric_host(host);
    log(&format!("biometrics: com.rubisco.Biometrics on {addr} for user {user}"));
}

/// What [`wire_late`] needs of the finished system.
pub struct Late<'a> {
    pub perm: &'a Arc<PermService>,
    pub pm: &'a PmService,
    pub task: &'a TaskService,
    pub am: &'a ActivityManager,
    pub input: &'a Arc<InputGlue>,
    pub insets: &'a Arc<crate::insetsglue::InsetsGlue>,
}

/// Step 10 of `system.rs`: everything that needs the finished services (the networking system is built in step 8):
/// the answers prompts bring back (permission, install / uninstall, VPN consent), the privacy indicator and its push from
/// AppOps, VPN consent requests, `rbam`'s D-Bus object, and the compositor's input stream.
pub fn wire_late(bridge: &Arc<ShellBridge>, l: Late<'_>) {
    let net = crate::netface::net_system();
    if let Some(n) = &net {
        n.set_vpn_consent_prompt(bridge.clone());
    }
    if let Some(n) = &net {
        crate::vpnglue::wire(bridge, n);
    }
    let vpn: Option<Arc<dyn VpnConsentSink>> = net.map(|n| n as Arc<dyn VpnConsentSink>);
    bridge.attach_answers(Arc::new(CoreAnswers { perm: Some(l.perm.clone()), pm: Some(l.pm.clone()), vpn }));
    bridge.set_privacy_source(Arc::new(rbshell::privacy::PermPrivacySource { perm: l.perm.clone(), labels: Arc::new(rbshell::labels::EntryLabels::new(bridge.config())) }));
    l.perm.add_active_ops_observer(bridge.clone());
    let core = l.am.core.clone();
    bridge.export_apps(Arc::new(rbshell::rbam::TaskAppControl {
        task: l.task.clone(),
        force_stop: Box::new(move |p| {
            core.force_stop_package(p, 0);
            Ok(())
        }),
        // the phone's rotation also reaches Android through the compositor's input stream (ROTATION frames); `rbam rotation` and the
        // shell's `Insets.Rotation` end in the same place
        rotation: {
            let insets = l.insets.clone();
            Box::new(move |degrees| {
                if degrees % 90 != 0 {
                    return Err(format!("rotation {degrees}: 0, 90, 180 or 270"));
                }
                insets.set_rotation(degrees.rem_euclid(360) / 90);
                Ok(())
            })
        },
        roles: {
            let pm = l.pm.clone();
            Box::new(move || roles_json(&pm))
        },
        set_role: Box::new(|role, package| {
            let Some(m) = crate::miscface::misc_system() else { return Err("no role manager".into()) };
            let name = ROLES.iter().find(|r| r.0 == role).map(|r| r.2).ok_or_else(|| format!("unknown role {role:?}"))?;
            let package = package.map(|p| if p == "linux" { "com.rubisco.linuxbridge" } else { p });
            m.set_role_holder_from_host(name, package)
        }),
        // what keeps Android useful: open tasks (windows), foreground services (music, navigation, a download), a running VPN
        status: {
            let (task, am) = (l.task.clone(), l.am.core.clone());
            Box::new(move || {
                let all = task.running_tasks(1000, 0);
                let tasks = all.len();
                // the package of the focused task (rbdev checks it before it types into a test window)
                let focus = all.iter().find(|t| t.task.is_focused).and_then(|t| t.task.top_activity.as_ref().or(t.task.base_activity.as_ref())).map(|c| c.package_name().to_string()).unwrap_or_default();
                let fg = am.running_services(rbsvc_am::ops::Caller { pid: 0, uid: 0 }, -1).iter().filter(|s| s.foreground).count();
                let vpn = crate::netface::net_system().is_some_and(|n| !n.vpn_statuses().is_empty());
                format!("{{\"tasks\":{tasks},\"foreground_services\":{fg},\"vpn\":{vpn},\"focus\":\"{focus}\"}}")
            })
        },
    }));
    // com.rubisco.Android.Pip: expand / close / the actions of the picture-in-picture window, called by the shell
    bridge.export_pip(l.task.clone());
    // com.rubisco.Shell.Insets: the shell's own description of the safe area, its rotation and the transient bars (when it serves it)
    bridge.attach_insets(l.insets.clone());
    if bridge.config().input_socket.is_some() {
        match bridge.serve_input(l.input.clone()) {
            Ok(()) => log(format!("serving the compositor's input on {:?}", bridge.input_socket())),
            Err(e) => log(format!("input socket: {e} (touch comes only from com.rubisco.InputShell)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>, Mutex<bool>);
    impl ShellHost for Rec {
        fn on_effect(&self, e: &Effect) {
            self.0.lock().unwrap().push(format!("{e:?}"));
        }
        fn freeze_rotation(&self, d: DisplayId, r: i32) {
            self.0.lock().unwrap().push(format!("freeze {d} {r}"));
            *self.1.lock().unwrap() = true;
        }
        fn thaw_rotation(&self, d: DisplayId) {
            self.0.lock().unwrap().push(format!("thaw {d}"));
            *self.1.lock().unwrap() = false;
        }
        fn is_rotation_frozen(&self, _d: DisplayId) -> bool {
            *self.1.lock().unwrap()
        }
    }

    #[test]
    fn the_host_tee_delivers_to_both_hosts_in_order_and_the_first_answers() {
        let (a, b) = (Arc::new(Rec::default()), Arc::new(Rec::default()));
        let t = HostTee { first: a.clone(), second: b.clone() };
        t.on_effect(&Effect::DestroyLayer { layer: rbwm::LayerId(1), window: rbwm::WindowId(2) });
        t.freeze_rotation(0, 1);
        assert!(t.is_rotation_frozen(0));
        t.thaw_rotation(0);
        assert!(!t.is_rotation_frozen(0));
        assert_eq!(a.0.lock().unwrap().len(), 3);
        assert_eq!(*a.0.lock().unwrap(), *b.0.lock().unwrap());
    }

    #[test]
    fn the_environment_overrides_the_default_configuration() {
        // (process-wide env: only this test touches these names)
        unsafe {
            std::env::set_var("RB_SHELL_BUS", "unix:path=/nonexistent/bus");
            std::env::set_var("RB_SHELL_INPUT_SOCKET", "");
            std::env::set_var("RB_SHELL_APPS_DIR", "/tmp/rbs-apps");
            std::env::set_var("RB_SHELL_APP_ID_PREFIX", "android.");
        }
        let c = config_from_env();
        assert_eq!(c.bus_address.as_deref(), Some("unix:path=/nonexistent/bus"));
        assert_eq!(c.input_socket, None);
        assert_eq!(c.applications_dir, PathBuf::from("/tmp/rbs-apps"));
        assert_eq!(c.app_id_of("com.a"), "android.com.a");
        unsafe {
            std::env::set_var("RB_SHELL", "0");
        }
        assert!(!enabled_by_env());
        unsafe {
            std::env::set_var("RB_SHELL", "1");
        }
        assert!(enabled_by_env());
    }
}
