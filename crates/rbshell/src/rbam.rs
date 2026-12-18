//! `rbam`: a tiny `am` / `rbandroid` for our Android: start an app's launcher activity, stop an app, tell Android which
//! way the phone is held, install and remove packages. The desktop entries this crate writes run it
//! (`Exec=rbandroid launch <pkg>`, or `rbam start <pkg>`), as the Waydroid ones ran the Python `rbandroid`.
//!
//! Two transports to rbserver:
//!
//! * **binder** (`--device /dev/binder`): exactly what `adb shell am start` does: `IActivityTaskManager.startActivity`
//!   with `MAIN` + `LAUNCHER` restricted to the package, calling package `com.android.shell`, `FLAG_ACTIVITY_NEW_TASK`;
//!   `IActivityManager.forceStopPackage` to close. rbserver sees the *kernel's* uid of the caller, so this works for uid 2000
//!   (shell), 1000 (system) and 0 only: the right transport inside the Android sandbox.
//! * **D-Bus** (`com.rubisco.Android` `/com/rubisco/Android/Apps` `Launch` / `StartComponent` / `Close` / `SetRotation`):
//!   what an app grid entry run by the desktop user needs; rbserver performs the call itself as the system
//!   ([`AppsObject`] over an [`AppControl`], [`TaskAppControl`] for the launch).
//!
//! `auto` (the default) uses D-Bus when `com.rubisco.Android` has an owner on the session bus, else binder.
//!
//! ```text
//! rbam [--via auto|dbus|binder] [--device /dev/binder] [--bus ADDRESS] COMMAND
//!   start|launch PACKAGE | PACKAGE/CLASS     open an app (its launcher activity, or that component)
//!   close|force-stop PACKAGE                 end the app (every task and process)
//!   rotation DEGREES                         the phone is held this way (0/90/180/270)
//!   install FILE.apk | remove PACKAGE        through the package installer (binder; rbpm-install)
//!   status                                   is Android there
//! ```
//! Called as `rbandroid` the same commands apply (`rbandroid launch`, `close`, `rotation`, `install`, `remove`,
//! `status`; `start` / `stop` with no argument mean "Android up / down in the background", which are always true
//! here: rbserver *is* Android, there is no container to wake).

use std::sync::Arc;
use std::time::Duration;

use rbabi_intent::{ComponentName, Intent};
use rbbinder::parcelable::write_typed_object;
use rbbinder::{Parcel, ProcessState, SpIBinder, Status};

use crate::dbus::{Bus, BusConfig, DbusError, Message, MethodError, MethodResult, ObjectHandler, Value};
use crate::proto::OWN_NAME;

/// Set when this process had to start Android (the caller then tells it which way the phone is held).
pub static STARTED_ANDROID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const APPS_PATH: &str = "/com/rubisco/Android/Apps";
pub const APPS_IFACE: &str = "com.rubisco.Android.Apps";

const ATM: &str = "android.app.IActivityTaskManager";
const AM: &str = "android.app.IActivityManager";
const SHELL_PKG: &str = "com.android.shell";
/// `IActivityTaskManager.startActivity` / `IActivityManager.forceStopPackage` transaction codes (docs/svc/task.md; rbtest).
const ATM_START_ACTIVITY: u32 = 1;
const AM_FORCE_STOP_PACKAGE: u32 = 90;
const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;

/// What starts and stops apps.
pub trait AppControl: Send + Sync {
    /// The launcher activity of `package`; the `ActivityManager.START_*` result code (negative = failed).
    fn launch(&self, package: &str) -> Result<i32, String>;
    fn start_component(&self, package: &str, class: &str) -> Result<i32, String>;
    /// Force-stops the package: tasks, processes.
    fn close(&self, package: &str) -> Result<(), String>;
    fn rotation(&self, _degrees: i32) -> Result<(), String> {
        Err("rotation is not supported by this transport".into())
    }
    /// `ACTION_VIEW` of `uris` (all with `mime` when given), in `package` or in whatever app the resolver picks (`None`): the default
    /// app, else the chooser. `rbandroid open` and the `Exec=` of the `.desktop` entries of apps that handle files and links.
    fn open(&self, _package: Option<&str>, _uris: &[String], _mime: Option<&str>) -> Result<i32, String> {
        Err("open is not supported by this transport".into())
    }
    /// The default-app roles for the shell's Settings page: `[{"role","label","holder","candidates":["pkg",...]}]` (holder `"linux"` = the desktop's own).
    fn roles(&self) -> Result<String, String> {
        Err("roles are not supported by this transport".into())
    }
    /// `package` holds `role` from now on (`None`: nobody; `"linux"` for the browser: the desktop's default).
    fn set_role(&self, _role: &str, _package: Option<&str>) -> Result<(), String> {
        Err("roles are not supported by this transport".into())
    }
    /// What the idle policy of the host needs (`rbandroid idle`): a JSON object `{"tasks":N,"foreground_services":N,"vpn":bool}`.
    fn status(&self) -> Result<String, String> {
        Err("status is not supported by this transport".into())
    }
}

// =============================================================================================
// The intents
// =============================================================================================

/// What a launcher sends to open an app: `MAIN` + `LAUNCHER`, restricted to the package, in a new task.
pub fn launcher_intent(package: &str) -> Intent {
    let mut i = Intent::with_action("android.intent.action.MAIN");
    i.add_category("android.intent.category.LAUNCHER");
    i.set_package(Some(package));
    i.add_flags(FLAG_ACTIVITY_NEW_TASK);
    i
}

/// `ACTION_VIEW` of one URI, optionally typed and restricted to a package (docs/core/desktop-bridges.md section 3).
pub fn view_intent(package: Option<&str>, uri: &str, mime: Option<&str>) -> Intent {
    let mut i = Intent::with_action("android.intent.action.VIEW");
    i.add_category("android.intent.category.DEFAULT");
    if uri.starts_with("http:") || uri.starts_with("https:") {
        i.add_category("android.intent.category.BROWSABLE");
    }
    let u = rbabi_intent::Uri::parse(uri);
    match mime {
        Some(m) => i.set_data_and_type(Some(u), Some(m)),
        None => i.set_data(Some(u)),
    };
    if let Some(p) = package {
        i.set_package(Some(p));
    }
    // content URIs of the shared directories: the app may read them
    i.add_flags(FLAG_ACTIVITY_NEW_TASK | 1 /* FLAG_GRANT_READ_URI_PERMISSION */);
    i
}

/// A command-line target (a path, `file://`, or a URI) as a URI Android can open: web and contact links as they are, files inside the
/// shared directories as document URIs of `com.rubisco.files`.
pub fn target_uri(t: &str) -> Result<String, String> {
    if t.contains("://") || t.starts_with("mailto:") || t.starts_with("tel:") || t.starts_with("geo:") || t.starts_with("sms:") {
        if let Some(p) = rbfiles_path_of(t) {
            return map_path(&p);
        }
        return Ok(t.to_string());
    }
    let abs = std::fs::canonicalize(t).map_err(|e| format!("{t}: {e}"))?;
    map_path(&abs.to_string_lossy())
}

fn rbfiles_path_of(t: &str) -> Option<String> {
    let rest = t.strip_prefix("file://")?;
    rbfiles::uri::decode(rest)
}

fn map_path(p: &str) -> Result<String, String> {
    let (cfg, _) = rbfiles::config::Config::load(None);
    rbfiles::uri::linux_path_to_android_uri(&cfg, p).ok_or_else(|| format!("{p}: not inside a directory shared with Android (see files.conf / RB_FILES_ROOTS)"))
}

pub fn component_intent(package: &str, class: &str) -> Intent {
    let class = if let Some(rest) = class.strip_prefix('.') { format!("{package}.{rest}") } else { class.to_string() };
    let mut i = Intent::with_action("android.intent.action.MAIN");
    i.set_component(Some(ComponentName::new(package, class)));
    i.add_flags(FLAG_ACTIVITY_NEW_TASK);
    i
}

// =============================================================================================
// binder
// =============================================================================================

pub struct BinderAm {
    cm: SpIBinder,
}

impl BinderAm {
    /// `cm`: the context manager (servicemanager) of the device.
    pub fn new(cm: SpIBinder) -> BinderAm {
        BinderAm { cm }
    }

    fn service(&self, name: &str) -> Result<SpIBinder, String> {
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16(name);
        let mut r = self.cm.transact(1, &d, 0).map_err(|e| format!("getService({name}): {e:?}"))?;
        Status::read_header(&mut r).map_err(|e| format!("getService({name}): {e}"))?;
        r.read_strong_binder().ok().flatten().ok_or_else(|| format!("service {name} not found"))
    }

    fn call(&self, svc: &SpIBinder, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, String> {
        let mut d = Parcel::new();
        d.write_interface_token(descriptor);
        build(&mut d);
        let mut r = svc.transact(code, &d, 0).map_err(|e| format!("transaction {code}: {e:?}"))?;
        Status::read_header(&mut r).map_err(|e| e.to_string())?;
        Ok(r)
    }

    fn start(&self, intent: &Intent) -> Result<i32, String> {
        let atm = self.service("activity_task")?;
        // `IActivityTaskManager.startActivity(caller, callingPackage, callingFeatureId, intent, resolvedType, resultTo,
        //  resultWho, requestCode, flags, profilerInfo, options)`: the call `am start` makes, as the shell
        let mut r = self.call(&atm, ATM, ATM_START_ACTIVITY, |d| {
            d.write_strong_binder(None);
            d.write_str16(SHELL_PKG);
            d.write_string16(None);
            write_typed_object(d, Some(intent));
            d.write_string16(None);
            d.write_strong_binder(None);
            d.write_string16(None);
            d.write_i32(0);
            d.write_i32(0);
            d.write_i32(0); // profilerInfo: null typed object
            d.write_i32(0); // options: null Bundle
        })?;
        r.read_i32().map_err(|e| format!("reply: {e:?}"))
    }
}

impl AppControl for BinderAm {
    fn open(&self, package: Option<&str>, uris: &[String], mime: Option<&str>) -> Result<i32, String> {
        let mut last = Err("nothing to open".to_string());
        for u in uris {
            last = self.start(&view_intent(package, u, mime));
            if matches!(last, Ok(c) if c < 0) {
                break;
            }
        }
        last
    }
    fn launch(&self, package: &str) -> Result<i32, String> {
        self.start(&launcher_intent(package))
    }
    fn start_component(&self, package: &str, class: &str) -> Result<i32, String> {
        self.start(&component_intent(package, class))
    }
    fn close(&self, package: &str) -> Result<(), String> {
        let am = self.service("activity")?;
        self.call(&am, AM, AM_FORCE_STOP_PACKAGE, |d| {
            d.write_str16(package);
            d.write_i32(0);
        })
        .map(|_| ())
    }
}

// =============================================================================================
// D-Bus: client and served object
// =============================================================================================

pub struct DbusAm {
    bus: Bus,
    name: String,
}

impl DbusAm {
    pub fn new(bus: Bus) -> DbusAm {
        DbusAm { bus, name: OWN_NAME.into() }
    }
    fn call(&self, member: &str, body: Vec<Value>) -> Result<Message, String> {
        self.bus.call(Message::method_call(&self.name, APPS_PATH, APPS_IFACE, member).with_body(body), Some(Duration::from_secs(60))).map_err(|e| e.to_string())
    }
}

impl AppControl for DbusAm {
    fn open(&self, package: Option<&str>, uris: &[String], mime: Option<&str>) -> Result<i32, String> {
        let r = self.call("Open", vec![Value::s(package.unwrap_or("")), Value::strings(uris.iter().cloned()), Value::s(mime.unwrap_or(""))])?;
        r.body.first().and_then(Value::as_i32).ok_or_else(|| "bad reply".to_string())
    }
    fn launch(&self, package: &str) -> Result<i32, String> {
        let r = self.call("Launch", vec![Value::s(package)])?;
        r.body.first().and_then(Value::as_i32).ok_or_else(|| "bad reply".to_string())
    }
    fn start_component(&self, package: &str, class: &str) -> Result<i32, String> {
        let r = self.call("StartComponent", vec![Value::s(package), Value::s(class)])?;
        r.body.first().and_then(Value::as_i32).ok_or_else(|| "bad reply".to_string())
    }
    fn close(&self, package: &str) -> Result<(), String> {
        self.call("Close", vec![Value::s(package)]).map(|_| ())
    }
    fn rotation(&self, degrees: i32) -> Result<(), String> {
        self.call("SetRotation", vec![Value::i(degrees)]).map(|_| ())
    }
    fn roles(&self) -> Result<String, String> {
        let r = self.call("Roles", vec![])?;
        r.body.first().and_then(Value::as_str).map(str::to_string).ok_or_else(|| "bad reply".to_string())
    }
    fn set_role(&self, role: &str, package: Option<&str>) -> Result<(), String> {
        self.call("SetRole", vec![Value::s(role), Value::s(package.unwrap_or(""))]).map(|_| ())
    }
    fn status(&self) -> Result<String, String> {
        let r = self.call("Status", vec![])?;
        r.body.first().and_then(Value::as_str).map(str::to_string).ok_or_else(|| "bad reply".to_string())
    }
}

/// `com.rubisco.Android.Apps`: the same four operations, performed in rbserver. Installed by [`crate::ShellBridge`]'s
/// composition: `bus.export(APPS_PATH, Arc::new(AppsObject::new(control)))`.
pub struct AppsObject {
    control: Arc<dyn AppControl>,
}

impl AppsObject {
    pub fn new(control: Arc<dyn AppControl>) -> AppsObject {
        AppsObject { control }
    }
}

const APPS_XML: &str = r#"<interface name="com.rubisco.Android.Apps">
  <method name="Launch"><arg type="s" name="package" direction="in"/><arg type="i" name="result" direction="out"/></method>
  <method name="StartComponent"><arg type="s" name="package" direction="in"/><arg type="s" name="class" direction="in"/><arg type="i" name="result" direction="out"/></method>
  <method name="Close"><arg type="s" name="package" direction="in"/></method>
  <method name="SetRotation"><arg type="i" name="degrees" direction="in"/></method>
  <method name="Status"><arg type="s" name="json" direction="out"/></method>
  <method name="Roles"><arg type="s" name="json" direction="out"/></method>
  <method name="SetRole"><arg type="s" name="role" direction="in"/><arg type="s" name="package" direction="in"/></method>
  <method name="Open"><arg type="s" name="package" direction="in"/><arg type="as" name="uris" direction="in"/><arg type="s" name="mime" direction="in"/><arg type="i" name="result" direction="out"/></method>
</interface>
"#;

impl ObjectHandler for AppsObject {
    fn introspect(&self) -> String {
        APPS_XML.into()
    }
    fn call(&self, c: &Message) -> MethodResult {
        let s = |i: usize| c.body.get(i).and_then(Value::as_str).map(str::to_string).ok_or_else(|| MethodError::invalid_args("string argument expected"));
        let valid_pkg = |p: &str| !p.is_empty() && p.len() < 256 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_');
        match c.member.as_deref().unwrap_or("") {
            "Launch" => {
                let p = s(0)?;
                if !valid_pkg(&p) {
                    return Err(MethodError::invalid_args("not a package name"));
                }
                self.control.launch(&p).map(|r| vec![Value::i(r)]).map_err(MethodError::failed)
            }
            "StartComponent" => {
                let (p, k) = (s(0)?, s(1)?);
                if !valid_pkg(&p) || k.is_empty() || k.len() > 512 {
                    return Err(MethodError::invalid_args("not a component name"));
                }
                self.control.start_component(&p, &k).map(|r| vec![Value::i(r)]).map_err(MethodError::failed)
            }
            "Close" => {
                let p = s(0)?;
                if !valid_pkg(&p) {
                    return Err(MethodError::invalid_args("not a package name"));
                }
                self.control.close(&p).map(|_| vec![]).map_err(MethodError::failed)
            }
            "Open" => {
                let (p, mime) = (s(0)?, s(2)?);
                let uris = c.body.get(1).and_then(Value::as_string_array).ok_or_else(|| MethodError::invalid_args("uris (as)"))?;
                if (!p.is_empty() && !valid_pkg(&p)) || uris.is_empty() || uris.len() > 64 || uris.iter().any(|u| u.len() > 4096) {
                    return Err(MethodError::invalid_args("package, 1..64 URIs"));
                }
                self.control.open((!p.is_empty()).then_some(p.as_str()), &uris, (!mime.is_empty()).then_some(mime.as_str())).map(|r| vec![Value::i(r)]).map_err(MethodError::failed)
            }
            "Roles" => self.control.roles().map(|j| vec![Value::s(j)]).map_err(MethodError::failed),
            "SetRole" => {
                let (r, p) = (s(0)?, s(1)?);
                if r.is_empty() || r.len() > 64 || !r.bytes().all(|b| b.is_ascii_lowercase()) || (!p.is_empty() && !valid_pkg(&p)) {
                    return Err(MethodError::invalid_args("role (lowercase name), package (or empty for none)"));
                }
                self.control.set_role(&r, (!p.is_empty()).then_some(p.as_str())).map(|_| vec![]).map_err(MethodError::failed)
            }
            "Status" => self.control.status().map(|j| vec![Value::s(j)]).map_err(MethodError::failed),
            "SetRotation" => {
                let d = c.body.first().and_then(Value::as_i32).ok_or_else(|| MethodError::invalid_args("degrees (i)"))?;
                if ![0, 90, 180, 270].contains(&d) {
                    return Err(MethodError::invalid_args("degrees must be 0, 90, 180 or 270"));
                }
                self.control.rotation(d).map(|_| vec![]).map_err(MethodError::failed)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

/// [`AppControl`] inside rbserver: the launch is `TaskService::start_activity_as_shell`, `close` and `rotation` are what
/// the composition supplies (`close`: `ActivityManager::force_stop_package`; `rotation`: the input sink's).
pub struct TaskAppControl {
    pub task: rbsvc_task::TaskService,
    pub force_stop: Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>,
    pub rotation: Box<dyn Fn(i32) -> Result<(), String> + Send + Sync>,
    /// `{"tasks":N,"foreground_services":N,"vpn":bool,"focus":"pkg"}`: what is keeping Android useful (the host's idle policy, `rbandroid idle`).
    pub status: Box<dyn Fn() -> String + Send + Sync>,
    /// The roles for the shell's "Default apps" page, and the choice of a holder.
    pub roles: Box<dyn Fn() -> String + Send + Sync>,
    pub set_role: Box<dyn Fn(&str, Option<&str>) -> Result<(), String> + Send + Sync>,
}

impl AppControl for TaskAppControl {
    fn open(&self, package: Option<&str>, uris: &[String], mime: Option<&str>) -> Result<i32, String> {
        let mut last = Err("nothing to open".to_string());
        for u in uris {
            // `file://` paths of the host's shared directories become document URIs; links stay
            let u = target_uri(u)?;
            last = self.task.start_activity_as_shell(&view_intent(package, &u, mime), 0).map_err(|e| e.to_string());
            if matches!(last, Ok(c) if c < 0) {
                break;
            }
        }
        last
    }
    fn launch(&self, package: &str) -> Result<i32, String> {
        self.task.start_activity_as_shell(&launcher_intent(package), 0).map_err(|e| e.to_string())
    }
    fn start_component(&self, package: &str, class: &str) -> Result<i32, String> {
        self.task.start_activity_as_shell(&component_intent(package, class), 0).map_err(|e| e.to_string())
    }
    fn close(&self, package: &str) -> Result<(), String> {
        (self.force_stop)(package)
    }
    fn rotation(&self, degrees: i32) -> Result<(), String> {
        (self.rotation)(degrees)
    }
    fn status(&self) -> Result<String, String> {
        Ok((self.status)())
    }
    fn roles(&self) -> Result<String, String> {
        Ok((self.roles)())
    }
    fn set_role(&self, role: &str, package: Option<&str>) -> Result<(), String> {
        (self.set_role)(role, package)
    }
}

// =============================================================================================
// The command line
// =============================================================================================

#[derive(Debug, PartialEq, Eq)]
pub enum Cmd {
    Launch(String),
    /// `open [--app PKG] [--type MIME] TARGET...`
    Open { package: Option<String>, mime: Option<String>, targets: Vec<String> },
    Component(String, String),
    Close(String),
    Rotation(i32),
    Install(String),
    Remove(String),
    Status,
    Noop(&'static str),
}

pub fn parse_command(compat: bool, rest: &[String]) -> Result<Cmd, String> {
    let a: Vec<&str> = rest.iter().map(String::as_str).collect();
    Ok(match a.as_slice() {
        // `launch PKG URI...`: what the `Exec=` of an app's `.desktop` entry runs when a file or a link is opened with it
        ["start" | "launch", pkg, targets @ ..] if !targets.is_empty() && !pkg.contains('/') => Cmd::Open { package: Some((*pkg).into()), mime: None, targets: targets.iter().map(|t| t.to_string()).collect() },
        ["open", flags @ ..] => {
            let (mut package, mut mime, mut targets) = (None, None, vec![]);
            let mut it = flags.iter();
            while let Some(f) = it.next() {
                match *f {
                    "--app" => package = Some(it.next().ok_or("open: --app needs a package")?.to_string()),
                    "--type" => mime = Some(it.next().ok_or("open: --type needs a MIME type")?.to_string()),
                    t => targets.push(t.to_string()),
                }
            }
            // `open MIME FILE...`: the first argument is a MIME type (no `:`, a `/`) and the others exist as paths
            if mime.is_none() && targets.len() >= 2 && targets[0].contains('/') && !targets[0].contains(':') && !targets[0].starts_with('/') && !targets[0].starts_with('.') && !std::path::Path::new(&targets[0]).exists() {
                mime = Some(targets.remove(0));
            }
            if targets.is_empty() {
                return Err("open: nothing to open (rbandroid open [--app PKG] [--type MIME] URI|FILE...)".into());
            }
            Cmd::Open { package, mime, targets }
        }
        ["start" | "launch", target] if target.contains('/') => {
            let (p, c) = target.split_once('/').unwrap();
            Cmd::Component(p.into(), c.into())
        }
        ["start" | "launch", pkg] => Cmd::Launch((*pkg).into()),
        ["start"] if compat => Cmd::Noop("Android is always up (rbserver is Android)"),
        ["stop"] if compat => Cmd::Noop("rbserver keeps running; nothing to stop"),
        ["close" | "force-stop", pkg] => Cmd::Close((*pkg).into()),
        ["rotation"] if compat => Cmd::Rotation(crate::hostcli::held_rotation()),
        ["rotation", d] => Cmd::Rotation(d.parse().map_err(|_| format!("rotation: {d:?} is not a number of degrees"))?),
        ["install", f] => Cmd::Install((*f).into()),
        ["remove", p] => Cmd::Remove((*p).into()),
        ["status"] => Cmd::Status,
        _ => return Err("usage: rbam [--via auto|dbus|binder] [--device DEV] [--bus ADDR] start PKG[/CLASS] [URI...] | open [--app PKG] [--type MIME] URI|FILE... | close PKG | rotation DEG | install FILE | remove PKG | status".into()),
    })
}

fn open_binder(device: &str) -> Result<BinderAm, String> {
    let ps = ProcessState::open(device, 0).map_err(|e| format!("cannot open {device}: {e}"))?;
    Ok(BinderAm::new(ps.context_manager()))
}

/// The D-Bus transport without ever starting Android (`close`, `rotation`, the idle check): `None` when nobody owns `com.rubisco.Android`.
pub fn open_dbus_noactivate(address: Option<&str>, wait: Duration) -> Option<DbusAm> {
    open_dbus_with(address, wait, false).ok().flatten()
}

fn open_dbus(address: Option<&str>, wait: Duration) -> Result<Option<DbusAm>, String> {
    open_dbus_with(address, wait, true)
}

impl DbusAm {
    /// Waits until rbserver serves `Apps` (it owns the bus name early in its boot, the object only when every service is up).
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < timeout {
            match self.status() {
                Ok(_) => return true,
                // not served YET: keep waiting; any other answer (an older service that has no `Status`, a refusal) means it is up
                Err(e) if ["UnknownObject", "UnknownMethod", "UnknownInterface", "ServiceUnknown", "NoReply", "NameHasNoOwner", "Timeout", "timed out"].iter().any(|k| e.contains(k)) => {}
                Err(_) => return true,
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    }
}

fn open_dbus_with(address: Option<&str>, wait: Duration, activate: bool) -> Result<Option<DbusAm>, String> {
    let bus = Bus::connect(BusConfig { address: address.map(str::to_string), label: "rbam".into(), ..Default::default() });
    if !bus.wait_connected(wait) {
        bus.close();
        return Ok(None);
    }
    match bus.get_name_owner(OWN_NAME) {
        Ok(Some(_)) => {
            let am = DbusAm::new(bus);
            if activate {
                // Android may still be booting (the name is owned early, `Apps` last): a launch waits for it
                am.wait_ready(Duration::from_secs(600));
            }
            Ok(Some(am))
        }
        Ok(None) | Err(DbusError::Remote { .. }) if !activate => {
            bus.close();
            Ok(None)
        }
        Ok(None) | Err(DbusError::Remote { .. }) => {
            // Lazy start (docs/INTEGRATION.md 3.4): the phone ships a session-bus activation entry for `com.rubisco.Android`
            // (dbus-1/services/com.rubisco.Android.service -> rbandroid-ng.service), so the first `rbandroid launch` of the day boots
            // the sandbox. `StartServiceByName` fails at once with `ServiceUnknown` where there is no entry (the laptop, the VM): then the
            // caller falls back to binder as before. Whether the reply comes before or after the unit owns the name differs between bus
            // daemons, so poll for the owner (a cold first boot of /data takes minutes). `RBAM_NO_ACTIVATE=1` skips all of it.
            if std::env::var_os("RBAM_NO_ACTIVATE").is_none() {
                let start = Message::method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "StartServiceByName")
                    .with_body(vec![Value::s(OWN_NAME), Value::U32(0)]);
                match bus.call(start, Some(Duration::from_secs(240))) {
                    Ok(_) => {
                        let t0 = std::time::Instant::now();
                        while t0.elapsed() < Duration::from_secs(240) {
                            if matches!(bus.get_name_owner(OWN_NAME), Ok(Some(_))) {
                                let am = DbusAm::new(bus);
                                // the name is owned early in rbserver's boot; the object when everything is up (a cold /data: minutes)
                                am.wait_ready(Duration::from_secs(600));
                                STARTED_ANDROID.store(true, std::sync::atomic::Ordering::SeqCst);
                                return Ok(Some(am));
                            }
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                    Err(_) => {}
                }
            }
            bus.close();
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// After a launch from the command line: wakes the screen and asks the shell to bring the app's window forward (`Display.ActivateApp(app_id)`; the shell
/// does it itself for a tap in its app grid). Best effort: no shell, or a shell without the method, is fine. `RBANDROID_NO_ACTIVATE=1` skips it.
fn activate_in_shell(package: &str) {
    if std::env::var_os("RBANDROID_NO_ACTIVATE").is_some() {
        return;
    }
    let bus = Bus::connect(BusConfig { label: "rbandroid-activate".into(), ..Default::default() });
    if !bus.wait_connected(Duration::from_millis(800)) {
        bus.close();
        return;
    }
    let shell = crate::proto::SHELL_NAME;
    let screen = Message::method_call(shell, crate::proto::SCREEN_PATH, crate::proto::SCREEN_IFACE, crate::proto::SCREEN_REQUEST).with_body(vec![Value::s("on")]);
    let _ = bus.call(screen, Some(Duration::from_millis(800)));
    let app_id = format!("{}{package}", crate::config::ShellConfig::default().app_id_prefix);
    let act = Message::method_call(shell, crate::proto::DISPLAY_PATH, crate::proto::DISPLAY_IFACE, "ActivateApp").with_body(vec![Value::s(app_id)]);
    let _ = bus.call(act, Some(Duration::from_millis(800)));
    bus.close();
}

/// The program: `args` without the program name; `argv0` selects the compatibility spelling (`rbandroid`).
pub fn run(argv0: &str, args: Vec<String>) -> i32 {
    // `rbandroid vpn ...`: the Android VPNs (`com.rubisco.Android.Vpn`, crate::vpn); never touches binder
    {
        let (mut i, mut bus) = (0, None::<String>);
        while i < args.len() && matches!(args[i].as_str(), "--via" | "--device" | "--bus") {
            if args[i] == "--bus" {
                bus = args.get(i + 1).cloned();
            }
            i += 2;
        }
        if args.get(i).map(String::as_str) == Some("vpn") {
            return crate::vpn::run_cli(bus.as_deref(), &args[i + 1..]);
        }
    }
    let compat = std::path::Path::new(argv0).file_name().and_then(|n| n.to_str()) == Some("rbandroid");
    // the host side of the OS image: start / stop / status / install / remove / installed / list / shell / idle / migrate-from-waydroid
    if compat && std::env::var_os("RBAM_BINDER_ONLY").is_none() {
        if let Some(rc) = crate::hostcli::run(&args) {
            return rc;
        }
    }
    let (mut via, mut device, mut bus) = (String::from("auto"), String::from("/dev/binder"), None::<String>);
    let mut rest = vec![];
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--via" => via = it.next().unwrap_or_default(),
            "--device" => device = it.next().unwrap_or_default(),
            "--bus" => bus = it.next(),
            "-h" | "--help" => {
                eprintln!("{}", parse_command(compat, &[]).unwrap_err());
                return 0;
            }
            _ => rest.push(a),
        }
    }
    let cmd = match parse_command(compat, &rest) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rbam: {e}");
            return 2;
        }
    };
    match &cmd {
        Cmd::Install(f) => return rbsvc_pm::cli::run(vec!["--device".into(), device, "install".into(), f.clone()]),
        Cmd::Remove(p) => return rbsvc_pm::cli::run(vec!["--device".into(), device, "uninstall".into(), p.clone()]),
        Cmd::Noop(m) => {
            println!("rbandroid: {m}");
            return 0;
        }
        _ => {}
    }
    // closing and turning must not boot Android for nothing: with nobody there, there is nothing to do
    let passive = compat && via == "auto" && matches!(cmd, Cmd::Close(_) | Cmd::Rotation(_));
    let mut preopened: Option<Box<dyn AppControl>> = None;
    if passive {
        match open_dbus_noactivate(bus.as_deref(), Duration::from_millis(800)) {
            Some(d) => preopened = Some(Box::new(d)),
            None => return 0,
        }
    }
    // launches take turns (two starting Android at once), and the idle check never stops Android under one
    let _launch_lock = if compat && matches!(cmd, Cmd::Launch(_) | Cmd::Open { .. } | Cmd::Component(..)) {
        crate::hostcli::Lock::take(&crate::hostcli::Paths::from_env(), "launch.lock", false, true)
    } else {
        None
    };
    // pick the transport
    let control: Result<Box<dyn AppControl>, String> = match via.as_str() {
        _ if preopened.is_some() => Ok(preopened.take().unwrap()),
        "binder" => open_binder(&device).map(|b| Box::new(b) as Box<dyn AppControl>),
        "dbus" => match open_dbus(bus.as_deref(), Duration::from_secs(3)) {
            Ok(Some(d)) => Ok(Box::new(d) as Box<dyn AppControl>),
            Ok(None) => Err(format!("{OWN_NAME} is not on the session bus")),
            Err(e) => Err(e),
        },
        _ => match open_dbus(bus.as_deref(), Duration::from_millis(800)) {
            Ok(Some(d)) => Ok(Box::new(d) as Box<dyn AppControl>),
            _ => open_binder(&device).map(|b| Box::new(b) as Box<dyn AppControl>),
        },
    };
    let control = match control {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rbam: {e}");
            return 3;
        }
    };
    if compat && STARTED_ANDROID.load(std::sync::atomic::Ordering::SeqCst) {
        // Android was just started for this: it does not know which way the phone is held
        let _ = control.rotation(crate::hostcli::held_rotation());
    }
    match cmd {
        Cmd::Launch(p) => {
            let rc = report(&format!("Launching {p}"), control.launch(&p));
            if rc == 0 && compat {
                activate_in_shell(&p);
            }
            rc
        }
        Cmd::Open { package, mime, targets } => {
            let mut uris = vec![];
            for t in &targets {
                match target_uri(t) {
                    Ok(u) => uris.push(u),
                    Err(e) => {
                        eprintln!("rbam: open: {e}");
                        return 1;
                    }
                }
            }
            report(&format!("Opening {}", targets.join(" ")), control.open(package.as_deref(), &uris, mime.as_deref()))
        }
        Cmd::Component(p, c) => report(&format!("Starting {p}/{c}"), control.start_component(&p, &c)),
        Cmd::Close(p) => match control.close(&p) {
            Ok(()) => {
                println!("closed {p}");
                0
            }
            Err(e) => {
                eprintln!("rbam: close {p}: {e}");
                1
            }
        },
        Cmd::Rotation(d) => match control.rotation(d) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("rbam: rotation: {e}");
                1
            }
        },
        Cmd::Status => {
            println!("rbserver: reachable");
            0
        }
        Cmd::Install(_) | Cmd::Remove(_) | Cmd::Noop(_) => unreachable!(),
    }
}

fn report(what: &str, r: Result<i32, String>) -> i32 {
    match r {
        Ok(code) if code >= 0 => {
            println!("{what}: result {code} (0 = START_SUCCESS, 3 = TASK_TO_FRONT)");
            0
        }
        Ok(code) => {
            eprintln!("rbam: {what}: failed with result {code}");
            1
        }
        Err(e) => {
            eprintln!("rbam: {what}: {e}");
            1
        }
    }
}

#[cfg(test)]
mod open_tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Cmd, String> {
        parse_command(true, &a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn open_and_launch_with_arguments() {
        assert_eq!(p(&["open", "https://example.org/"]).unwrap(), Cmd::Open { package: None, mime: None, targets: vec!["https://example.org/".into()] });
        assert_eq!(p(&["open", "--app", "org.videolan.vlc", "/tmp/a.mkv"]).unwrap(), Cmd::Open { package: Some("org.videolan.vlc".into()), mime: None, targets: vec!["/tmp/a.mkv".into()] });
        assert_eq!(p(&["open", "--type", "image/png", "a.png", "b.png"]).unwrap(), Cmd::Open { package: None, mime: Some("image/png".into()), targets: vec!["a.png".into(), "b.png".into()] });
        // `open MIME FILE`: the type first
        assert_eq!(p(&["open", "application/pdf", "doc.pdf"]).unwrap(), Cmd::Open { package: None, mime: Some("application/pdf".into()), targets: vec!["doc.pdf".into()] });
        // what a `.desktop` Exec runs
        assert_eq!(p(&["launch", "org.fossify.gallery", "file:///home/u/a.jpg"]).unwrap(), Cmd::Open { package: Some("org.fossify.gallery".into()), mime: None, targets: vec!["file:///home/u/a.jpg".into()] });
        // the plain launch is untouched
        assert_eq!(p(&["launch", "org.fossify.gallery"]).unwrap(), Cmd::Launch("org.fossify.gallery".into()));
        assert_eq!(p(&["launch", "pkg/.Main"]).unwrap(), Cmd::Component("pkg".into(), ".Main".into()));
        assert!(p(&["open"]).is_err() && p(&["open", "--app"]).is_err());
    }

    #[test]
    fn view_intents() {
        let i = view_intent(Some("org.mozilla.firefox"), "https://example.org/", None);
        assert_eq!(i.action.as_deref(), Some("android.intent.action.VIEW"));
        assert!(i.has_category("android.intent.category.BROWSABLE") && i.has_category("android.intent.category.DEFAULT"));
        assert_eq!(i.package.as_deref(), Some("org.mozilla.firefox"));
        let i = view_intent(None, "content://com.rubisco.files.documents/document/documents%3Aa.pdf", Some("application/pdf"));
        assert_eq!(i.mime_type.as_deref(), Some("application/pdf"));
        assert!(i.flags & 1 != 0, "the app may read the document");
        assert!(!i.has_category("android.intent.category.BROWSABLE"));
        assert_eq!(target_uri("mailto:a@b.org").unwrap(), "mailto:a@b.org");
        assert_eq!(target_uri("https://x.org/a").unwrap(), "https://x.org/a");
        assert!(target_uri("/definitely/not/here").is_err());
    }
}
