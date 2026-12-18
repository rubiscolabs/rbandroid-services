//! The `cmd` / `am` / `pm` shell commands of the services (`IBinder::shellCommand`, rbbinder::shellcmd): what `cmd package list packages`,
//! `cmd activity start -n ...`, `am start`, `pm list packages` and tools that shell out send. Registered per interface descriptor; the
//! settings service is the real SettingsProvider's (it answers `cmd settings` itself).
//!
//! activity: `start|start-activity [-n PKG/CLS] [-a ACTION] [-d URI] [-t MIME] [-c CATEGORY] [-p PACKAGE] [-W] [-S] [-f FLAGS]`, `force-stop PKG`,
//! `get-current-user`, `help`. package: `list packages [-f] [-e|-d] [-s|-3] [-U] [FILTER]`, `path PKG`, `help`.
//! Not served (the command says so and exits 1): `wm`, `appops`, `broadcast`, `install` (use `rbandroid install`).

use std::io::Write;
use std::sync::Arc;

use rbbinder::shellcmd::{register, ShellCommand};
use rbsvc_am::ActivityManager;
use rbsvc_pm::PmService;
use rbsvc_task::TaskService;

pub fn register_all(pm: &PmService, am: &ActivityManager, task: &TaskService, window: &rbsvc_window::WindowService) {
    register("android.view.IWindowManager", Arc::new(WindowCmd { window: window.clone() }));
    register("android.app.IActivityManager", Arc::new(ActivityCmd { am: am.core.clone(), task: task.clone() }));
    register("android.content.pm.IPackageManager", Arc::new(PackageCmd { pm: pm.clone() }));
}

/// `wm` (`WindowManagerShellCommand`): `size` / `density` print the physical values (no override model: `size WxH`, `density N` and their `reset` are
/// accepted and change nothing), the keyguard / rotation / multi-window switches are accepted. Anything else says so and exits 1.
struct WindowCmd {
    window: rbsvc_window::WindowService,
}

impl ShellCommand for WindowCmd {
    fn run(&self, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        // `wm size -d 0`: the display option can follow the sub-command
        let mut args: Vec<String> = args.to_vec();
        if let Some(i) = args.iter().position(|a| a == "-d") {
            args.drain(i..(i + 2).min(args.len()));
        }
        let args = &args[..];
        match args.first().map(String::as_str).unwrap_or("help") {
            "size" if args.len() <= 1 => match self.window.read_wm(|wm| wm.get_base_display_size(0)) {
                Some(p) => {
                    let _ = writeln!(out, "Physical size: {}x{}", p.x, p.y);
                    0
                }
                None => {
                    let _ = writeln!(err, "Error: no default display");
                    1
                }
            },
            "density" if args.len() <= 1 => match self.window.read_wm(|wm| wm.get_base_display_density(0)) {
                Some(d) => {
                    let _ = writeln!(out, "Physical density: {d}");
                    0
                }
                None => {
                    let _ = writeln!(err, "Error: no default display");
                    1
                }
            },
            "size" | "density" | "dismiss-keyguard" | "user-rotation" | "fixed-to-user-rotation" | "set-ignore-orientation-request" | "get-ignore-orientation-request" | "set-multi-window-config" | "reset-multi-window-config" | "scaling" | "tracing" | "set-letterbox-style" | "reset-letterbox-style" | "logging" => 0,
            "help" => {
                let _ = writeln!(out, "Window manager (window) commands:\n  size [reset|WxH|WdpxHdp]\n  density [reset|DENSITY]\n  (rbandroid: the overrides are accepted and ignored)");
                0
            }
            other => {
                let _ = writeln!(err, "Unknown command: {other}");
                1
            }
        }
    }
}

struct ActivityCmd {
    am: Arc<rbsvc_am::Core>,
    task: TaskService,
}

struct PackageCmd {
    pm: PmService,
}

/// Parsed `am start` options.
#[derive(Debug, Default, PartialEq)]
pub struct StartOpts {
    pub component: Option<(String, String)>,
    pub action: Option<String>,
    pub data: Option<String>,
    pub mime: Option<String>,
    pub categories: Vec<String>,
    pub package: Option<String>,
    pub flags: i32,
}

pub fn parse_start(args: &[String]) -> Result<StartOpts, String> {
    let mut o = StartOpts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |n: &str| it.next().cloned().ok_or_else(|| format!("Error: {n} needs an argument"));
        match a.as_str() {
            "-n" => {
                let c = val("-n")?;
                let (p, k) = c.split_once('/').ok_or("Error: bad component name (PKG/CLASS)")?;
                let k = if let Some(rest) = k.strip_prefix('.') { format!("{p}.{rest}") } else { k.to_string() };
                o.component = Some((p.to_string(), k));
            }
            "-a" => o.action = Some(val("-a")?),
            "-d" => o.data = Some(val("-d")?),
            "-t" => o.mime = Some(val("-t")?),
            "-c" => o.categories.push(val("-c")?),
            "-p" => o.package = Some(val("-p")?),
            "-f" => {
                let v = val("-f")?;
                o.flags |= match v.strip_prefix("0x") {
                    Some(h) => i64::from_str_radix(h, 16).map(|x| x as i32).unwrap_or(0),
                    None => v.parse::<i32>().unwrap_or(0),
                };
            }
            "-W" | "-S" | "-R" | "--user" | "--activity-clear-top" | "--activity-new-task" => {
                if a == "--user" {
                    let _ = it.next();
                }
            }
            // a bare argument: a package (`am start com.x`) or a component
            other if !other.starts_with('-') => {
                if let Some((p, k)) = other.split_once('/') {
                    o.component = Some((p.to_string(), if let Some(r) = k.strip_prefix('.') { format!("{p}.{r}") } else { k.to_string() }));
                } else {
                    o.package = Some(other.to_string());
                }
            }
            other => return Err(format!("Error: unknown option {other}")),
        }
    }
    Ok(o)
}

impl ShellCommand for ActivityCmd {
    fn run(&self, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let cmd = args.first().map(String::as_str).unwrap_or("help");
        match cmd {
            "start" | "start-activity" => {
                let o = match parse_start(&args[1..]) {
                    Ok(o) => o,
                    Err(e) => {
                        let _ = writeln!(err, "{e}");
                        return 1;
                    }
                };
                let mut i = rbabi_intent::Intent::with_action(o.action.as_deref().unwrap_or(if o.component.is_some() || o.package.is_some() { "android.intent.action.MAIN" } else { "android.intent.action.VIEW" }));
                if o.action.is_none() && o.component.is_none() && o.package.is_some() {
                    i.add_category("android.intent.category.LAUNCHER");
                }
                if let Some((p, c)) = &o.component {
                    i.set_component(Some(rbabi_intent::ComponentName::new(p.as_str(), c.as_str())));
                }
                if let Some(d) = &o.data {
                    match &o.mime {
                        Some(m) => i.set_data_and_type(Some(rbabi_intent::Uri::parse(d)), Some(m)),
                        None => i.set_data(Some(rbabi_intent::Uri::parse(d))),
                    };
                } else if let Some(m) = &o.mime {
                    i.set_type(Some(m));
                }
                for c in &o.categories {
                    i.add_category(c);
                }
                if o.component.is_none() {
                    i.set_package(o.package.as_deref());
                }
                i.add_flags(0x1000_0000 | o.flags);
                let _ = writeln!(out, "Starting: Intent {{ act={} {}}}", o.action.as_deref().unwrap_or(""), o.component.as_ref().map(|(p, c)| format!("cmp={p}/{c} ")).unwrap_or_default());
                match self.task.start_activity_as_shell(&i, 0) {
                    Ok(code) if code >= 0 => 0,
                    Ok(code) => {
                        let _ = writeln!(err, "Error: Activity not started, result code {code} (-91: no activity answers that intent)");
                        1
                    }
                    Err(e) => {
                        let _ = writeln!(err, "Error: {e:?}");
                        1
                    }
                }
            }
            "force-stop" if args.len() >= 2 => {
                self.am.force_stop_package(args.last().map(String::as_str).unwrap_or(""), 0);
                0
            }
            "get-current-user" => {
                let _ = writeln!(out, "0");
                0
            }
            "help" | "--help" | "-h" => {
                let _ = writeln!(out, "Activity manager (activity) commands (rbserver): start [-n PKG/CLS] [-a ACTION] [-d URI] [-t MIME] [-c CAT] [-p PKG], force-stop PKG, get-current-user");
                0
            }
            other => {
                let _ = writeln!(err, "Error: `activity {other}` is not served by rbserver (start, force-stop, get-current-user)");
                1
            }
        }
    }
}

impl ShellCommand for PackageCmd {
    fn run(&self, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let apps = || {
            self.pm.with_pm(|p| p.get_installed_applications(rbpm::Caller::system(), rbpm::consts::MATCH_DISABLED_COMPONENTS | rbpm::consts::MATCH_DIRECT_BOOT_AWARE | rbpm::consts::MATCH_DIRECT_BOOT_UNAWARE, 0))
        };
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["list", "packages", opts @ ..] => {
                let (mut path, mut system, mut third, mut uid) = (false, false, false, false);
                let mut filter = None;
                for o in opts {
                    match *o {
                        "-f" => path = true,
                        "-s" => system = true,
                        "-3" => third = true,
                        "-U" => uid = true,
                        "-e" | "-d" | "-i" | "-a" | "-u" => {}
                        f if !f.starts_with('-') => filter = Some(f),
                        _ => {}
                    }
                }
                let mut list = apps();
                list.sort_by(|a, b| a.package_name.cmp(&b.package_name));
                for a in list {
                    let sys = a.flags & 1 != 0;
                    if (system && !sys) || (third && sys) || filter.is_some_and(|f| !a.package_name.contains(f)) {
                        continue;
                    }
                    let _ = writeln!(out, "package:{}{}{}", if path { format!("{}=", a.source_dir) } else { String::new() }, a.package_name, if uid { format!(" uid:{}", a.uid) } else { String::new() });
                }
                0
            }
            ["path", pkg] => match apps().into_iter().find(|a| a.package_name == *pkg) {
                Some(a) => {
                    let _ = writeln!(out, "package:{}", a.source_dir);
                    for s in &a.split_source_dirs {
                        let _ = writeln!(out, "package:{s}");
                    }
                    0
                }
                None => 1,
            },
            // `pm clear [--user N] PKG`: the app's data and cache are removed and it is killed (`clearApplicationUserData`, what Settings > Storage > Clear does)
            ["clear", rest @ ..] => {
                let (mut user, mut pkg) = (0, None);
                let mut it = rest.iter().copied();
                while let Some(a) = it.next() {
                    match a {
                        "--user" | "-u" => user = it.next().and_then(|u| u.parse().ok()).unwrap_or(0),
                        p if !p.starts_with('-') => pkg = Some(p),
                        _ => {}
                    }
                }
                let Some(pkg) = pkg else {
                    let _ = writeln!(err, "Error: `package clear` needs a package name");
                    return 1;
                };
                match self.pm.with_pm(|p| p.clear_application_user_data(rbpm::Caller::shell(), pkg, user)) {
                    Ok(true) => {
                        let _ = writeln!(out, "Success");
                        0
                    }
                    other => {
                        let _ = writeln!(err, "Failed: {other:?}");
                        1
                    }
                }
            }
            ["help"] | [] => {
                let _ = writeln!(out, "Package manager (package) commands (rbserver): list packages [-f] [-s|-3] [-U] [FILTER], path PKG, clear [--user N] PKG (install: rbandroid install)");
                0
            }
            other => {
                let _ = writeln!(err, "Error: `package {}` is not served by rbserver (list packages, path, clear)", other.join(" "));
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn am_start_options() {
        let o = parse_start(&a(&["-n", "org.fdroid.fdroid/.MainActivity", "-W"])).unwrap();
        assert_eq!(o.component, Some(("org.fdroid.fdroid".into(), "org.fdroid.fdroid.MainActivity".into())));
        let o = parse_start(&a(&["-a", "android.intent.action.VIEW", "-d", "https://x.org", "-p", "org.mozilla.firefox"])).unwrap();
        assert_eq!((o.action.as_deref(), o.data.as_deref(), o.package.as_deref()), (Some("android.intent.action.VIEW"), Some("https://x.org"), Some("org.mozilla.firefox")));
        assert!(parse_start(&a(&["-n", "nocomponent"])).is_err());
        assert!(parse_start(&a(&["--bogus"])).is_err());
    }
}
