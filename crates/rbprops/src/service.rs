//! The property service: what init's `property_service.cpp` does around the property area.
//!
//! * the rules of `HandlePropertySet`/`PropertySet`: name and value legality, typed values,
//!   `ro.*` write-once, `ctl.*` forwarded to a callback, `sys.powerctl` never stored,
//!   `persist.*` written to a store directory, a change hook on every change;
//! * permission by peer credentials ([`Policy`], instead of SELinux);
//! * the unix socket server speaking `PROP_MSG_SETPROP` (legacy, fixed size) and
//!   `PROP_MSG_SETPROP2` (length prefixed, u32 reply);
//! * boot-time loading ([`PropertyService::from_dirs`]): kernel command line, bootconfig,
//!   `build.prop` of all partitions, derived `ro.product.*`/fingerprint/ABI list.
//!
//! Hooks run on the thread that made the change, after the property area was updated and with no
//! lock held; they may call back into the service (events are queued and delivered in order by
//! whichever thread is already dispatching).

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::area::PROP_VALUE_MAX;
use crate::boot;
use crate::code::*;
use crate::info::{self, PropertyInfoEntry};
use crate::load::{LoadReport, Loader};
use crate::props::SystemProperties;
use crate::types;
use crate::PropError;

/// Peer credentials of the requester (`SO_PEERCRED`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

impl Cred {
    /// What `InitPropertySet` uses: pid 1, root.
    pub const INIT: Cred = Cred { pid: 1, uid: 0, gid: 0 };
}

pub const AID_ROOT: u32 = 0;
pub const AID_SYSTEM: u32 = 1000;
pub const AID_SHELL: u32 = 2000;
pub const AID_APP_START: u32 = 10000;

/// One rule of a [`Policy`]: uids in `uid_min..=uid_max` may (or may not) set properties whose
/// name starts with one of `prefixes` (empty = any name).
#[derive(Clone, Debug)]
pub struct PolicyRule {
    pub uid_min: u32,
    pub uid_max: u32,
    pub prefixes: Vec<String>,
    pub allow: bool,
}

/// Who may set what. The first matching rule decides; no match means denied. This replaces the
/// SELinux `property_service set` check (`CheckMacPerms`).
#[derive(Clone, Debug)]
pub struct Policy {
    pub rules: Vec<PolicyRule>,
}

fn rule(uid_min: u32, uid_max: u32, prefixes: &[&str], allow: bool) -> PolicyRule {
    PolicyRule { uid_min, uid_max, prefixes: prefixes.iter().map(|s| s.to_string()).collect(), allow }
}

impl Policy {
    /// Everybody may set everything (tests, trusted setups).
    pub fn allow_all() -> Self {
        Policy { rules: vec![rule(0, u32::MAX, &[], true)] }
    }

    /// Root and system may set anything; every other uid is denied.
    pub fn root_and_system() -> Self {
        Policy { rules: vec![rule(AID_ROOT, AID_ROOT, &[], true), rule(AID_SYSTEM, AID_SYSTEM, &[], true)] }
    }

    /// Default: root and system anything; `shell` the debugging namespaces and `sys.powerctl`;
    /// the other platform uids (below the app range: radio, bluetooth, media, ...) the namespaces
    /// of vendor/system daemons; apps nothing.
    pub fn default_policy() -> Self {
        Policy {
            rules: vec![
                rule(AID_ROOT, AID_ROOT, &[], true),
                rule(AID_SYSTEM, AID_SYSTEM, &[], true),
                rule(
                    AID_SHELL,
                    AID_SHELL,
                    &["debug.", "log.", "persist.debug.", "persist.log.", "service.adb.", "sys.powerctl"],
                    true,
                ),
                rule(AID_SHELL, AID_SHELL, &[], false),
                // SystemUI's WM Shell (DesktopModeLoggerTransitionObserver) writes debug.tracing.desktop_mode_visible_tasks on every start and CRASHES
                // (RuntimeException in SystemProperties.set) when it is refused: the real policy lets the platform apps set the debug.tracing.* trace markers
                rule(AID_APP_START, u32::MAX, &["debug.tracing."], true),
                rule(1, AID_APP_START - 1, &["debug.", "log.", "sys.", "vendor.", "net.", "bluetooth.", "ril."], true),
            ],
        }
    }

    pub fn allows(&self, uid: u32, name: &str) -> bool {
        for r in &self.rules {
            if uid >= r.uid_min
                && uid <= r.uid_max
                && (r.prefixes.is_empty() || r.prefixes.iter().any(|p| name.starts_with(p.as_str())))
            {
                return r.allow;
            }
        }
        false
    }
}

impl Default for Policy {
    fn default() -> Self {
        Policy::default_policy()
    }
}

/// A `ctl.<msg>` request that passed the policy, as delivered to the control handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CtlRequest {
    /// `start`, `stop`, `restart`, `interface_start`, ... (the property name without `ctl.`).
    pub msg: String,
    /// The property value: normally the service name.
    pub arg: String,
    pub pid: i32,
}

/// Configuration of a [`PropertyService`].
#[derive(Clone)]
pub struct ServiceConfig {
    pub policy: Policy,
    /// Where `persist.*` / `next_boot.*` properties are stored (one file per property, like
    /// init's legacy `/data/property`). `None`: not persisted.
    pub persist_dir: Option<PathBuf>,
    /// Check values against the type in `property_info` (init does).
    pub enforce_types: bool,
    /// Log sink for what init would `LOG()`.
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
    /// Per-request socket timeout (init: 5 s).
    pub socket_timeout: Duration,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        ServiceConfig {
            policy: Policy::default(),
            persist_dir: None,
            enforce_types: true,
            log: Arc::new(|_| {}),
            socket_timeout: Duration::from_millis(5000),
        }
    }
}

/// Where the `property_info` contexts come from when creating a property directory.
#[derive(Clone, Debug)]
pub enum ContextsSource {
    /// `plat_property_contexts` (+ system_ext/vendor/product/odm) under the root as init loads
    /// them; a single default context if the root has none.
    Auto,
    /// Everything in `u:object_r:default_prop:s0`, type `string`.
    Minimal,
    Entries(Vec<PropertyInfoEntry>),
}

/// Options of [`PropertyService::from_dirs`].
#[derive(Clone)]
pub struct InitOptions {
    pub config: ServiceConfig,
    pub contexts: ContextsSource,
    /// Property files on the host, loaded after all partitions (they override).
    pub extra_files: Vec<PathBuf>,
    /// Explicit overrides, applied last.
    pub overrides: Vec<(String, String)>,
    /// Kernel command line; `None` reads `/proc/cmdline`, `Some("")` uses nothing.
    pub cmdline: Option<String>,
    /// Bootconfig text; `None` reads `/proc/bootconfig`.
    pub bootconfig: Option<String>,
    /// Load `/prop.default` first (init does this in recovery only).
    pub recovery: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        InitOptions {
            config: ServiceConfig::default(),
            contexts: ContextsSource::Auto,
            extra_files: Vec::new(),
            overrides: Vec::new(),
            cmdline: None,
            bootconfig: None,
            recovery: false,
        }
    }
}

/// What [`PropertyService::from_dirs`] did.
#[derive(Clone, Debug, Default)]
pub struct InitReport {
    pub load: LoadReport,
    /// Number of context areas created.
    pub areas: usize,
    /// Properties in the area after initialization.
    pub properties: usize,
    /// How many of them are `ro.*`, and how many have long values.
    pub ro: usize,
    pub long: usize,
    /// Properties that could not be set (init logs these).
    pub failed: Vec<String>,
}

type PropHook = Arc<dyn Fn(&str, &str) + Send + Sync>;
type CtlHook = Arc<dyn Fn(&CtlRequest) + Send + Sync>;

enum Event {
    Prop(String, String),
    Ctl(CtlRequest),
}

#[derive(Default)]
struct Hooks {
    on_property: Vec<PropHook>,
    on_ctl: Option<CtlHook>,
}

/// A refused request: the `PROP_ERROR_*` code and init's log message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetError {
    pub code: u32,
    pub message: String,
}

fn err(code: u32, message: impl Into<String>) -> SetError {
    SetError { code, message: message.into() }
}

/// The property service.
pub struct PropertyService {
    props: Mutex<SystemProperties>,
    cfg: ServiceConfig,
    persistent_loaded: AtomicBool,
    hooks: Mutex<Hooks>,
    events: Mutex<VecDeque<Event>>,
    dispatching: AtomicBool,
}

const RESTORECON_PROPERTY: &str = "selinux.restorecon_recursive";

impl PropertyService {
    /// Wrap an existing property store.
    pub fn new(props: SystemProperties, cfg: ServiceConfig) -> Arc<Self> {
        Arc::new(PropertyService {
            props: Mutex::new(props),
            cfg,
            persistent_loaded: AtomicBool::new(false),
            hooks: Mutex::new(Hooks::default()),
            events: Mutex::new(VecDeque::new()),
            dispatching: AtomicBool::new(false),
        })
    }

    /// Create the property directory `dev` and fill it like init does at boot, from the device
    /// filesystem rooted at `root` (a rootfs with `/system`, `/vendor`, ...): `PropertyInit`
    /// (contexts, area, `ro.boot.*` from bootconfig and cmdline, `ExportKernelBootProps`,
    /// `PropertyLoadBootDefaults`, `PropertyLoadDerivedDefaults`) followed by the start of the
    /// property service (`ro.property_service.version=2`).
    pub fn from_dirs(root: &Path, dev: &Path, opts: &InitOptions) -> Result<(Arc<Self>, InitReport), PropError> {
        let mut report = InitReport::default();
        let entries = match &opts.contexts {
            ContextsSource::Minimal => Vec::new(),
            ContextsSource::Entries(e) => e.clone(),
            ContextsSource::Auto => load_contexts(root, &mut report.load.warnings),
        };
        let sys = SystemProperties::create(dev, &entries)?;
        report.areas = sys.info().num_contexts().unwrap_or(0) as usize;
        let svc = Self::new(sys, opts.config.clone());

        // ProcessBootconfig, ProcessKernelCmdline, ExportKernelBootProps
        let cmdline = opts.cmdline.clone().unwrap_or_else(|| fs::read_to_string("/proc/cmdline").unwrap_or_default());
        let bootconfig =
            opts.bootconfig.clone().unwrap_or_else(|| fs::read_to_string("/proc/bootconfig").unwrap_or_default());
        for (k, v) in boot::boot_properties(&cmdline, &bootconfig) {
            let _ = svc.init_set(&k, &v);
        }
        for (src, dst, default) in boot::EXPORT_MAP {
            let v = svc.get(src).or_else(|| default.map(String::from));
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                let _ = svc.init_set(dst, &v);
            }
        }

        svc.load_boot_defaults(root, opts, &mut report);

        // PropertyLoadDerivedDefaults
        if svc.get("ro.boot.hardware.cpu.pagesize").is_none_or(|v| v.is_empty()) {
            // SAFETY: sysconf has no preconditions.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let _ = svc.init_set("ro.boot.hardware.cpu.pagesize", &page.to_string());
        }
        // StartPropertyService
        let _ = svc.init_set("ro.property_service.version", "2");

        let props = svc.props.lock().unwrap().list();
        report.properties = props.len();
        report.ro = props.iter().filter(|p| p.name.starts_with("ro.")).count();
        report.long = props.iter().filter(|p| p.value.len() >= PROP_VALUE_MAX).count();
        Ok((svc, report))
    }

    // ------------------------------------------------------------------ boot defaults

    /// `PropertyLoadBootDefaults`: all `build.prop` files in partition order, then the derived
    /// properties. Called by [`from_dirs`](Self::from_dirs); public so an init that creates the
    /// store itself can run it at the right point.
    pub fn load_boot_defaults(&self, root: &Path, opts: &InitOptions, report: &mut InitReport) {
        let info = self.props.lock().unwrap().info().clone();
        let lookup = |n: &str| self.get(n);
        let mut loader = Loader::new(root, &info, self.cfg.enforce_types, &lookup);
        let mut map = loader.collect_boot_defaults(opts.recovery);
        for f in &opts.extra_files {
            if let Err(e) = loader.load_host_file(f, &mut map) {
                loader.report.warnings.push(e);
            }
        }
        for (k, v) in &opts.overrides {
            map.insert(k.clone(), v.clone());
        }
        report.load.loaded.extend(loader.report.loaded);
        report.load.warnings.extend(loader.report.warnings);

        for (name, value) in &map {
            if let Err(e) = self.init_set(name, value) {
                report.failed.push(format!("Could not set '{name}' to '{value}' while loading .prop files: {}", e.message));
            }
        }
        self.derive_ro_product_props();
        self.derive_build_fingerprint();
        self.derive_ro_cpu_abilist();
        self.derive_ro_vendor_api_level();
        self.update_sys_usb_config();
    }

    fn get_or<'a>(&self, name: &str, default: &'a str) -> std::borrow::Cow<'a, str> {
        match self.get(name) {
            Some(v) if !v.is_empty() => v.into(),
            _ => default.into(),
        }
    }

    /// `property_initialize_ro_product_props`.
    fn derive_ro_product_props(&self) {
        const PROPS: [&str; 5] = ["brand", "device", "manufacturer", "model", "name"];
        const ALLOWED: [&str; 5] = ["odm", "product", "system_ext", "system", "vendor"];
        const DEFAULT_ORDER: &str = "product,odm,vendor,system_ext,system";
        let mut order = self.get_or("ro.product.property_source_order", "").into_owned();
        if order.is_empty() {
            order = DEFAULT_ORDER.into();
        } else if order.split(',').any(|s| !ALLOWED.contains(&s)) {
            (self.cfg.log)("Found unexpected source in ro.product.property_source_order; using the default property source order");
            order = DEFAULT_ORDER.into();
        }
        for p in PROPS {
            let base = format!("ro.product.{p}");
            if self.get(&base).is_some_and(|v| !v.is_empty()) {
                continue;
            }
            for source in order.split(',') {
                let target = format!("ro.product.{source}.{p}");
                if let Some(v) = self.get(&target).filter(|v| !v.is_empty()) {
                    let _ = self.init_set(&base, &v);
                    break;
                }
            }
        }
        if self.get("ro.build.product").is_none_or(|v| v.is_empty()) {
            if let Some(dev) = self.get("ro.product.device").filter(|v| !v.is_empty()) {
                let _ = self.init_set("ro.build.product", &dev);
            }
        }
    }

    /// `property_derive_build_fingerprint`.
    fn derive_build_fingerprint(&self) {
        if self.get("ro.build.fingerprint").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let g = |n: &str| self.get_or(n, "unknown").into_owned();
        let mut fp = g("ro.product.brand");
        fp.push('/');
        fp.push_str(&g("ro.product.name"));
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if self.get("ro.product.build.16k_page.enabled").as_deref() == Some("true") && page == 16384 {
            fp.push_str("_16kb");
        }
        fp.push('/');
        fp.push_str(&g("ro.product.device"));
        fp.push(':');
        fp.push_str(&g("ro.build.version.release_or_codename"));
        fp.push('/');
        fp.push_str(&g("ro.build.id"));
        fp.push('/');
        fp.push_str(&g("ro.build.version.incremental"));
        fp.push(':');
        fp.push_str(&g("ro.build.type"));
        fp.push('/');
        fp.push_str(&g("ro.build.tags"));
        let _ = self.init_set("ro.build.fingerprint", &fp);
    }

    /// `property_initialize_ro_cpu_abilist`.
    fn derive_ro_cpu_abilist(&self) {
        if self.get("ro.product.cpu.abilist").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let (mut a32, mut a64) = (String::new(), String::new());
        for source in ["product", "odm", "vendor", "system"] {
            a32 = self.get(&format!("ro.{source}.product.cpu.abilist32")).unwrap_or_default();
            a64 = self.get(&format!("ro.{source}.product.cpu.abilist64")).unwrap_or_default();
            if !a32.is_empty() || !a64.is_empty() {
                break;
            }
        }
        let mut all = a64.clone();
        if !a32.is_empty() {
            if !all.is_empty() {
                all.push(',');
            }
            all.push_str(&a32);
        }
        for (p, v) in [("ro.product.cpu.abilist", all), ("ro.product.cpu.abilist32", a32), ("ro.product.cpu.abilist64", a64)] {
            let _ = self.init_set(p, &v);
        }
    }

    /// `property_initialize_ro_vendor_api_level` (the mapping of SDK level to vendor API level
    /// follows `AVendorSupport_getVendorApiLevelOf`: identity below 35, then 202404, 202504, ...).
    fn derive_ro_vendor_api_level(&self) {
        const VENDOR_API_MAX: i64 = 1_000_000;
        const API_FUTURE: i64 = 10_000;
        if self.get("ro.vendor.api_level").is_some() {
            return;
        }
        let int = |n: &str, d: i64| self.get(n).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(d);
        let mut vendor = int("ro.board.first_api_level", VENDOR_API_MAX);
        if vendor != VENDOR_API_MAX {
            vendor = int("ro.board.api_level", vendor);
        }
        let mut first = int("ro.product.first_api_level", API_FUTURE);
        if first == API_FUTURE {
            first = int("ro.build.version.sdk", API_FUTURE);
        }
        let of = |sdk: i64| match sdk {
            s if s >= API_FUTURE => VENDOR_API_MAX,
            s if s < 35 => s,
            35 => 202404,
            s => 202504 + 100 * (s - 36),
        };
        let mut level = of(first).min(vendor);
        if level < 0 {
            level = VENDOR_API_MAX;
        }
        let _ = self.init_set("ro.vendor.api_level", &level.to_string());
    }

    /// `update_sys_usb_config`.
    fn update_sys_usb_config(&self) {
        let debuggable = self.get("ro.debuggable").as_deref() == Some("1") || self.get("ro.debuggable").as_deref() == Some("true");
        let has_usb = !matches!(self.get("ro.adb.has_usb").as_deref(), Some("0" | "false" | "no" | "off" | "n"));
        let add_adb = debuggable && has_usb;
        let config = self.get("persist.sys.usb.config").unwrap_or_default();
        if config.is_empty() || config == "none" {
            let _ = self.init_set("persist.sys.usb.config", if add_adb { "adb" } else { "none" });
        } else if add_adb && !config.contains("adb") && config.len() + 4 < PROP_VALUE_MAX {
            let _ = self.init_set("persist.sys.usb.config", &format!("{config},adb"));
        }
    }

    // ------------------------------------------------------------------ hooks

    /// Register a hook called after every successful property change `(name, value)`,
    /// including `sys.powerctl` (which is not stored). This is the place for `on property:x=y`.
    pub fn on_property_change(&self, f: impl Fn(&str, &str) + Send + Sync + 'static) {
        self.hooks.lock().unwrap().on_property.push(Arc::new(f));
    }

    /// Register the handler of `ctl.start/stop/restart/...` requests (the lead's init starts
    /// and stops services here). Without a handler `ctl.*` is refused with
    /// `PROP_ERROR_HANDLE_CONTROL_MESSAGE`.
    pub fn set_ctl_handler(&self, f: impl Fn(&CtlRequest) + Send + Sync + 'static) {
        self.hooks.lock().unwrap().on_ctl = Some(Arc::new(f));
    }

    fn queue(&self, e: Event) {
        self.events.lock().unwrap().push_back(e);
    }

    /// Deliver queued events in order. Only one thread dispatches at a time; the others return
    /// at once (their events are picked up by the dispatching thread).
    fn dispatch(&self) {
        loop {
            if self.dispatching.swap(true, Ordering::Acquire) {
                return;
            }
            loop {
                let ev = self.events.lock().unwrap().pop_front();
                let Some(ev) = ev else { break };
                match ev {
                    Event::Prop(n, v) => {
                        let hooks: Vec<PropHook> = self.hooks.lock().unwrap().on_property.clone();
                        for h in hooks {
                            h(&n, &v);
                        }
                    }
                    Event::Ctl(r) => {
                        let h = self.hooks.lock().unwrap().on_ctl.clone();
                        if let Some(h) = h {
                            h(&r);
                        }
                    }
                }
            }
            self.dispatching.store(false, Ordering::Release);
            // an event queued between our last pop and the store would be lost: check again
            if self.events.lock().unwrap().is_empty() {
                return;
            }
        }
    }

    // ------------------------------------------------------------------ reads

    /// Current value of a property.
    pub fn get(&self, name: &str) -> Option<String> {
        self.props.lock().unwrap().get(name)
    }

    /// Every property as `(name, value)`.
    pub fn list(&self) -> Vec<crate::props::Property> {
        self.props.lock().unwrap().list()
    }

    /// Run `f` with the underlying store (single mutator: do not hold it long).
    pub fn with_props<R>(&self, f: impl FnOnce(&mut SystemProperties) -> R) -> R {
        f(&mut self.props.lock().unwrap())
    }

    // ------------------------------------------------------------------ sets

    /// `InitPropertySet`: set as init itself (pid 1, root, bypasses the policy, not persisted).
    pub fn init_set(&self, name: &str, value: &str) -> Result<(), SetError> {
        let r = self.handle_set(name, value, Cred::INIT, false, false);
        if let Err(e) = &r {
            (self.cfg.log)(&format!("Init cannot set '{name}' to '{value}': {}", e.message));
        }
        r
    }

    /// `HandlePropertySet` for an in-process client with credentials `cred`: policy, type check,
    /// `ctl.*`, persistence, hooks. This is what the socket server calls.
    pub fn set(&self, name: &str, value: &str, cred: Cred) -> Result<(), SetError> {
        self.handle_set(name, value, cred, true, true)
    }

    fn handle_set(&self, name: &str, value: &str, cred: Cred, check_policy: bool, via_socket: bool) -> Result<(), SetError> {
        // CheckPermissions
        if !types::is_legal_name(name) {
            return Err(err(PROP_ERROR_INVALID_NAME, "Illegal property name"));
        }
        if let Some(msg) = name.strip_prefix("ctl.") {
            if check_policy && !self.cfg.policy.allows(cred.uid, name) {
                return Err(err(
                    PROP_ERROR_HANDLE_CONTROL_MESSAGE,
                    format!("Invalid permissions to perform '{msg}' on '{value}'"),
                ));
            }
            // SendControlMessage
            let has_handler = self.hooks.lock().unwrap().on_ctl.is_some();
            if !has_handler {
                return Err(err(PROP_ERROR_HANDLE_CONTROL_MESSAGE, "Received control message after shutdown, ignoring"));
            }
            self.queue(Event::Ctl(CtlRequest { msg: msg.to_string(), arg: value.to_string(), pid: cred.pid }));
            self.dispatch();
            return Ok(());
        }
        if check_policy && !self.cfg.policy.allows(cred.uid, name) {
            return Err(err(PROP_ERROR_PERMISSION_DENIED, "permission check failed"));
        }
        if self.cfg.enforce_types {
            let props = self.props.lock().unwrap();
            let (_, ty) = props.info().get(name);
            if !types::check_type(ty, value) {
                return Err(err(
                    PROP_ERROR_INVALID_VALUE,
                    format!(
                        "Property type check failed, value doesn't match expected type '{}'",
                        ty.unwrap_or("(null)")
                    ),
                ));
            }
        }
        if name == "sys.powerctl" {
            (self.cfg.log)(&format!("Received sys.powerctl='{value}' from pid: {}", cred.pid));
            if value == "reboot,userspace" {
                return Err(err(PROP_ERROR_INVALID_VALUE, "Userspace reboot is deprecated."));
            }
        }
        // a process other than init asking for a restorecon: nothing to relabel without SELinux
        if name == RESTORECON_PROPERTY && cred.pid != 1 && !value.is_empty() {
            return Ok(());
        }
        self.property_set(name, value, via_socket)
    }

    /// `PropertySet`.
    fn property_set(&self, name: &str, value: &str, via_socket: bool) -> Result<(), SetError> {
        types::legal_value(name, value).map_err(|m| err(PROP_ERROR_INVALID_VALUE, m))?;
        if value.as_bytes().contains(&0) {
            return Err(err(PROP_ERROR_INVALID_VALUE, "Value contains a NUL byte"));
        }
        if name != "sys.powerctl" {
            {
                let mut props = self.props.lock().unwrap();
                let exists = props.find(name).is_some();
                if exists {
                    if name.starts_with("ro.") {
                        return Err(err(PROP_ERROR_READ_ONLY_PROPERTY, "Read-only property was already set"));
                    }
                    props.update(name, value).map_err(|e| err(PROP_ERROR_SET_FAILED, e.to_string()))?;
                } else {
                    props.add(name, value).map_err(|e| err(PROP_ERROR_SET_FAILED, format!("__system_property_add failed: {e}")))?;
                }
            }
            let need_persist = name.starts_with("persist.") || name.starts_with("next_boot.");
            if via_socket && need_persist && self.persistent_loaded.load(Ordering::Acquire) {
                if let Err(e) = self.write_persistent(name, value) {
                    (self.cfg.log)(&format!("Unable to persist '{name}': {e}"));
                }
            }
        }
        self.queue(Event::Prop(name.to_string(), value.to_string()));
        self.dispatch();
        Ok(())
    }

    // ------------------------------------------------------------------ persistence

    fn write_persistent(&self, name: &str, value: &str) -> io::Result<()> {
        let Some(dir) = &self.cfg.persist_dir else { return Ok(()) };
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".{name}.tmp"));
        {
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(value.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, dir.join(name))
    }

    /// The "load persistent properties" message of init: set every stored `persist.*` /
    /// `next_boot.*` property, then `ro.persistent_properties.ready=true`; from now on socket
    /// sets of such properties are written to the store. Returns how many were loaded.
    pub fn load_persistent(&self) -> usize {
        let mut n = 0;
        if let Some(dir) = &self.cfg.persist_dir {
            if let Ok(rd) = fs::read_dir(dir) {
                let mut names: Vec<_> = rd.filter_map(|e| e.ok()).collect();
                names.sort_by_key(|e| e.file_name());
                for e in names {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !(name.starts_with("persist.") || name.starts_with("next_boot.")) {
                        continue;
                    }
                    if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        continue;
                    }
                    if let Ok(v) = fs::read(e.path()) {
                        if let Ok(v) = String::from_utf8(v) {
                            if self.init_set(&name, &v).is_ok() {
                                n += 1;
                            }
                        }
                    }
                }
            }
        }
        let _ = self.init_set("ro.persistent_properties.ready", "true");
        self.persistent_loaded.store(true, Ordering::Release);
        n
    }

    // ------------------------------------------------------------------ socket

    /// Create the listening socket at `path` (mode e.g. `0o666`; `gid` for the `for_system`
    /// socket) and serve it on background threads. Also makes sure
    /// `ro.property_service.version` is 2 so that libc speaks `PROP_MSG_SETPROP2`.
    pub fn serve(self: &Arc<Self>, path: &Path, mode: u32, gid: Option<u32>) -> io::Result<ServerHandle> {
        let _ = self.init_set("ro.property_service.version", "2");
        let _ = fs::remove_file(path);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        if let Some(gid) = gid {
            let c = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
                .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
            // SAFETY: valid path; uid -1 leaves the owner unchanged.
            if unsafe { libc::chown(c.as_ptr(), u32::MAX, gid) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        listener.set_nonblocking(true)?;
        // SAFETY: eventfd with no preconditions; the fd is owned by the handle.
        let stop_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if stop_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let svc = Arc::clone(self);
        let active = Arc::new(AtomicUsize::new(0));
        let join = std::thread::Builder::new().name("rbprops-accept".into()).spawn(move || {
            svc.accept_loop(listener, stop_fd, active);
        })?;
        Ok(ServerHandle { path: path.to_path_buf(), stop_fd, join: Some(join) })
    }

    fn accept_loop(self: Arc<Self>, listener: UnixListener, stop_fd: RawFd, active: Arc<AtomicUsize>) {
        const MAX_CLIENTS: usize = 64;
        loop {
            let mut fds = [
                libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop_fd, events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: fds is a valid array of 2 pollfds.
            let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if r < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if fds[1].revents != 0 {
                return;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if active.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
                                active.fetch_sub(1, Ordering::AcqRel);
                                continue; // drop it: too many slow clients
                            }
                            let svc = Arc::clone(&self);
                            let active2 = Arc::clone(&active);
                            let spawned = std::thread::Builder::new().name("rbprops-conn".into()).spawn(move || {
                                svc.handle_connection(stream);
                                active2.fetch_sub(1, Ordering::AcqRel);
                            });
                            if spawned.is_err() {
                                active.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
        }
    }

    /// `handle_property_set_fd` for one accepted connection.
    pub fn handle_connection(&self, mut stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let cred = match peer_cred(&stream) {
            Some(c) => c,
            None => return,
        };
        let mut t = Timeout::new(self.cfg.socket_timeout);
        let Some(cmd) = recv_u32(&stream, &mut t) else {
            let _ = send_u32(&mut stream, PROP_ERROR_READ_CMD);
            return;
        };
        match cmd {
            PROP_MSG_SETPROP => {
                // struct prop_msg { unsigned cmd; char name[32]; char value[92]; }: cmd is read
                let mut name = [0u8; 32];
                let mut value = [0u8; PROP_VALUE_MAX];
                if !recv_exact(&stream, &mut name, &mut t) || !recv_exact(&stream, &mut value, &mut t) {
                    return;
                }
                name[31] = 0;
                value[PROP_VALUE_MAX - 1] = 0;
                let cstr = |b: &[u8]| String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned();
                let (n, v) = (cstr(&name), cstr(&value));
                if let Err(e) = self.set(&n, &v, cred) {
                    (self.cfg.log)(&format!(
                        "Unable to set property '{n}' from uid:{} gid:{} pid:{}: {}",
                        cred.uid, cred.gid, cred.pid, e.message
                    ));
                }
                // the client waits for the close; no reply in the legacy protocol
            }
            PROP_MSG_SETPROP2 => {
                let (Some(name), Some(value)) = (recv_string(&stream, &mut t), recv_string(&stream, &mut t)) else {
                    let _ = send_u32(&mut stream, PROP_ERROR_READ_DATA);
                    return;
                };
                let result = match (String::from_utf8(name), String::from_utf8(value)) {
                    (Ok(n), Ok(v)) => match self.set(&n, &v, cred) {
                        Ok(()) => PROP_SUCCESS,
                        Err(e) => {
                            (self.cfg.log)(&format!(
                                "Unable to set property '{n}' from uid:{} gid:{} pid:{}: {}",
                                cred.uid, cred.gid, cred.pid, e.message
                            ));
                            e.code
                        }
                    },
                    (Err(_), _) => PROP_ERROR_INVALID_NAME,
                    (_, Err(_)) => PROP_ERROR_INVALID_VALUE,
                };
                let _ = send_u32(&mut stream, result);
            }
            other => {
                (self.cfg.log)(&format!("sys_prop: invalid command {other}"));
                let _ = send_u32(&mut stream, PROP_ERROR_INVALID_CMD);
            }
        }
    }
}

/// A running socket server. Dropping it stops it and removes the socket file.
pub struct ServerHandle {
    path: PathBuf,
    stop_fd: RawFd,
    join: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting and join the accept thread.
    pub fn stop(&mut self) {
        if let Some(j) = self.join.take() {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes to our eventfd.
            unsafe { libc::write(self.stop_fd, (&one as *const u64).cast(), 8) };
            let _ = j.join();
            let _ = fs::remove_file(&self.path);
        }
    }

    /// Block until the server thread ends (it only ends through [`stop`](Self::stop)).
    pub fn wait(&mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: closing the eventfd we created.
        unsafe { libc::close(self.stop_fd) };
    }
}

// -------------------------------------------------------------------------------- socket I/O

fn peer_cred(s: &UnixStream) -> Option<Cred> {
    let mut cr = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cr/len describe a valid ucred buffer.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cr as *mut libc::ucred).cast(), &mut len) };
    if r < 0 { None } else { Some(Cred { pid: cr.pid, uid: cr.uid, gid: cr.gid }) }
}

/// Total time budget of one request (`timeout_ms` in `SocketConnection`).
struct Timeout {
    deadline: Instant,
}

impl Timeout {
    fn new(d: Duration) -> Self {
        Timeout { deadline: Instant::now() + d }
    }

    fn left_ms(&self) -> i32 {
        self.deadline.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32
    }
}

fn recv_exact(s: &UnixStream, buf: &mut [u8], t: &mut Timeout) -> bool {
    let mut got = 0;
    while got < buf.len() {
        let left = t.left_ms();
        if left <= 0 {
            return false;
        }
        let mut pfd = libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, left) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if r == 0 {
            return false;
        }
        // SAFETY: reading into the unfilled tail of buf.
        let n = unsafe { libc::recv(s.as_raw_fd(), buf[got..].as_mut_ptr().cast(), buf.len() - got, libc::MSG_DONTWAIT) };
        if n <= 0 {
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        got += n as usize;
    }
    true
}

fn recv_u32(s: &UnixStream, t: &mut Timeout) -> Option<u32> {
    let mut b = [0u8; 4];
    recv_exact(s, &mut b, t).then(|| u32::from_le_bytes(b))
}

/// `RecvString`: u32 length (at most 0xffff) then the bytes.
fn recv_string(s: &UnixStream, t: &mut Timeout) -> Option<Vec<u8>> {
    let len = recv_u32(s, t)? as usize;
    if len == 0 {
        return Some(Vec::new());
    }
    if len > 0xffff {
        return None;
    }
    let mut v = vec![0u8; len];
    recv_exact(s, &mut v, t).then_some(v)
}

fn send_u32(s: &mut UnixStream, v: u32) -> io::Result<()> {
    s.write_all(&v.to_le_bytes())
}

// -------------------------------------------------------------------------------- contexts

/// `CreateSerializedPropertyInfo`'s source selection: the platform contexts first, then the
/// partitions', from `/system/etc/selinux/` (or, for a ramdisk layout, `/plat_property_contexts`).
fn load_contexts(root: &Path, warnings: &mut Vec<String>) -> Vec<PropertyInfoEntry> {
    let read = |dev: &str| -> Option<String> {
        let p = crate::load::resolve_in_root(root, dev)?;
        fs::read_to_string(p).ok()
    };
    let (plat, others): (&str, [&str; 4]) = if read("/system/etc/selinux/plat_property_contexts").is_some() {
        (
            "/system/etc/selinux/plat_property_contexts",
            [
                "/system_ext/etc/selinux/system_ext_property_contexts",
                "/vendor/etc/selinux/vendor_property_contexts",
                "/product/etc/selinux/product_property_contexts",
                "/odm/etc/selinux/odm_property_contexts",
            ],
        )
    } else if read("/plat_property_contexts").is_some() {
        (
            "/plat_property_contexts",
            [
                "/system_ext_property_contexts",
                "/vendor_property_contexts",
                "/product_property_contexts",
                "/odm_property_contexts",
            ],
        )
    } else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for dev in std::iter::once(plat).chain(others) {
        if let Some(text) = read(dev) {
            let (mut e, errs) = info::parse_property_info_file(&text, true);
            for er in errs {
                warnings.push(format!("Could not read line from '{dev}': {er}"));
            }
            entries.append(&mut e);
        }
    }
    entries
}
