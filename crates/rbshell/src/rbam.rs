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
}

impl AppControl for TaskAppControl {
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
}

// =============================================================================================
// The command line
// =============================================================================================

#[derive(Debug, PartialEq, Eq)]
pub enum Cmd {
    Launch(String),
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
        ["start" | "launch", target] if target.contains('/') => {
            let (p, c) = target.split_once('/').unwrap();
            Cmd::Component(p.into(), c.into())
        }
        ["start" | "launch", pkg] => Cmd::Launch((*pkg).into()),
        ["start"] if compat => Cmd::Noop("Android is always up (rbserver is Android)"),
        ["stop"] if compat => Cmd::Noop("rbserver keeps running; nothing to stop"),
        ["close" | "force-stop", pkg] => Cmd::Close((*pkg).into()),
        ["rotation", d] => Cmd::Rotation(d.parse().map_err(|_| format!("rotation: {d:?} is not a number of degrees"))?),
        ["install", f] => Cmd::Install((*f).into()),
        ["remove", p] => Cmd::Remove((*p).into()),
        ["status"] => Cmd::Status,
        _ => return Err("usage: rbam [--via auto|dbus|binder] [--device DEV] [--bus ADDR] start PKG[/CLASS] | close PKG | rotation DEG | install FILE | remove PKG | status".into()),
    })
}

fn open_binder(device: &str) -> Result<BinderAm, String> {
    let ps = ProcessState::open(device, 0).map_err(|e| format!("cannot open {device}: {e}"))?;
    Ok(BinderAm::new(ps.context_manager()))
}

fn open_dbus(address: Option<&str>, wait: Duration) -> Result<Option<DbusAm>, String> {
    let bus = Bus::connect(BusConfig { address: address.map(str::to_string), label: "rbam".into(), ..Default::default() });
    if !bus.wait_connected(wait) {
        bus.close();
        return Ok(None);
    }
    match bus.get_name_owner(OWN_NAME) {
        Ok(Some(_)) => Ok(Some(DbusAm::new(bus))),
        Ok(None) | Err(DbusError::Remote { .. }) => {
            bus.close();
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// The program: `args` without the program name; `argv0` selects the compatibility spelling (`rbandroid`).
pub fn run(argv0: &str, args: Vec<String>) -> i32 {
    let compat = std::path::Path::new(argv0).file_name().and_then(|n| n.to_str()) == Some("rbandroid");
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
    // pick the transport
    let control: Result<Box<dyn AppControl>, String> = match via.as_str() {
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
    match cmd {
        Cmd::Launch(p) => report(&format!("Launching {p}"), control.launch(&p)),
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
