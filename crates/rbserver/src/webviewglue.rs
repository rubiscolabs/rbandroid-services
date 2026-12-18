//! `webviewupdate` (`IWebViewUpdateService`): which package is the WebView implementation, and everything that makes it loadable
//! (docs/SYSTEM.md section 15). The decisions are `rbwebview::Updater` (a port of `WebViewUpdateServiceImpl2`); this module is its
//! [`rbwebview::Env`] over the real services, and the binder face.
//!
//! * **Provider list**: `res/xml/config_webview_packages.xml` of the highest-priority overlay of the image that has one (the Google
//!   image: `/product/overlay/GoogleWebViewOverlay.apk`, `com.google.android.webview` available by default, `com.android.chrome` ...), else
//!   the framework's own (`com.android.webview`).
//! * **RELRO**: `WebViewLibraryLoader.prepareNativeLibraries` starts one isolated process per ABI (`startIsolatedProcess`: uid
//!   `SHARED_RELRO_UID`, entry point `WebViewLibraryLoader$RelroFileCreator`) that maps the provider's native library at the address
//!   the zygote reserved and writes `/data/misc/shared_relro/libwebviewchromium64.relro`; it reports back with
//!   `notifyRelroCreationCompleted`, or its death counts as the report (`crashHandler`).
//! * **WebView zygote**: `WebViewZygote` (`rbsvc_am::zygote`): a child of the root zygote that loads the provider with that RELRO and forks
//!   the isolated `SandboxedProcessService*` / `PrivilegedProcessService*` of the provider package.
//! * **Package changes**: the package manager's `PACKAGE_*` broadcasts (`on_package_broadcast`) drive `Updater::package_state_changed`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rbabi_app::zygote::base64_decode;
use rbbinder::{Parcel, Parcelable, Status};
use rbpm::consts::*;
use rbpm::pm::Caller;
use rbproc::{AppInfo, HostingRecord, HostingType, ProcId, StartOutcome, StartRequest};
use rbsvc_am::zygote::{WebViewSpec, ZygoteProcessStarter};
use rbsvc_am::{Core, ProcessDirectory, ProcessEventsSink};
use rbsvc_pm::convert;
use rbsvc_pm::service::Shared;
use rbwebview::{Env, Pkg, ProviderInfo, Updater, UserState};

use crate::appface_data::WEBVIEWUPDATE;
use crate::facade::TableFace;
use crate::stub::TraceLog;

pub const SERVICE: &str = "webviewupdate";
pub const DESCRIPTOR: &str = "android.webkit.IWebViewUpdateService";
/// `Process.SHARED_RELRO_UID`.
pub const SHARED_RELRO_UID: i32 = 1037;
const RELRO_ENTRY_POINT: &str = "android.webkit.WebViewLibraryLoader$RelroFileCreator";
const CONFIG_ENTRY: &str = "res/xml/config_webview_packages.xml";
const WEBVIEW_LIBRARY_META: &str = "com.android.webview.WebViewLibrary";
/// `SystemImpl.PACKAGE_FLAGS`: what the framework asks the package manager for about a provider.
const PACKAGE_FLAGS: i64 = GET_META_DATA | GET_SIGNATURES | GET_SHARED_LIBRARY_FILES | MATCH_ANY_USER;
/// `Settings.Global.WEBVIEW_PROVIDER` lives here (the settings provider is an app; nobody else reads it).
const CHOICE_FILE: &str = "system/webview_provider";

// ------------------------------------------------------------------------------------------------------------------------------
// config_webview_packages.xml
// ------------------------------------------------------------------------------------------------------------------------------

/// The `<webviewprovider>` elements of a binary `config_webview_packages.xml` (`SystemImpl` constructor, same checks).
pub fn parse_config(xml: &[u8]) -> Result<Vec<ProviderInfo>, String> {
    let doc = rbapk::axml::XmlDocument::parse(xml).map_err(|e| format!("config_webview_packages: {e}"))?;
    let mut out: Vec<ProviderInfo> = vec![];
    let (mut fallbacks, mut defaults) = (0, 0);
    for e in doc.root.elements() {
        if e.name != "webviewprovider" {
            continue;
        }
        let attr = |n: &str| e.plain(n).and_then(|a| a.string()).map(str::to_string);
        let package_name = attr("packageName").ok_or("WebView provider in framework resources missing package name")?;
        let description = attr("description").ok_or("WebView provider in framework resources missing description")?;
        // `availableByDefault="true"` compiles to a typed boolean (the raw string is dropped by aapt2): accept both forms
        let flag = |n: &str| e.plain(n).is_some_and(|a| matches!(a.value, rbapk::value::Value::Bool(true)) || a.string() == Some("true"));
        let available_by_default = flag("availableByDefault");
        let is_fallback = flag("isFallback");
        if is_fallback {
            fallbacks += 1;
            if !available_by_default {
                return Err("Each WebView fallback package must be available by default.".into());
            }
            if fallbacks > 1 {
                return Err("There can be at most one WebView fallback package.".into());
            }
        }
        if available_by_default {
            defaults += 1;
        }
        let mut signatures = vec![];
        for s in e.children_named("signature") {
            let text: String = s.text().chars().filter(|c| !c.is_whitespace()).collect();
            signatures.push(base64_decode(&text).ok_or_else(|| format!("{package_name}: signature is not base64"))?);
        }
        out.push(ProviderInfo { package_name, description, available_by_default, is_fallback, signatures });
    }
    if defaults == 0 {
        return Err("There must be at least one WebView package that is available by default".into());
    }
    Ok(out)
}

/// The provider list of an image rooted at `root`: the last overlay (partition order, then name) with a
/// `config_webview_packages.xml`, else the framework's own.
pub fn load_providers(root: &Path) -> Result<Vec<ProviderInfo>, String> {
    let mut found: Option<(PathBuf, Vec<u8>)> = None;
    for part in ["system", "vendor", "odm", "oem", "product", "system_ext"] {
        let dir = root.join(part).join("overlay");
        let mut apks: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "apk")).collect();
        apks.sort();
        for apk in apks {
            if let Some(xml) = read_entry(&apk, CONFIG_ENTRY) {
                found = Some((apk, xml));
            }
        }
    }
    if found.is_none() {
        let fw = root.join("system/framework/framework-res.apk");
        if let Some(xml) = read_entry(&fw, CONFIG_ENTRY) {
            found = Some((fw, xml));
        }
    }
    let (path, xml) = found.ok_or("no config_webview_packages.xml in the image")?;
    let v = parse_config(&xml).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(v)
}

fn read_entry(apk: &Path, name: &str) -> Option<Vec<u8>> {
    let src = rbapk::zip::FileSource::open(apk).ok()?;
    let z = rbapk::zip::ZipArchive::open(Arc::new(src)).ok()?;
    z.read_by_name(name).ok()
}

// ------------------------------------------------------------------------------------------------------------------------------
// The environment
// ------------------------------------------------------------------------------------------------------------------------------

pub struct RealEnv {
    pm: Arc<Shared>,
    am: Arc<Core>,
    starter: Arc<ZygoteProcessStarter>,
    providers: Vec<ProviderInfo>,
    data: PathBuf,
    debuggable: bool,
    /// the ABIs a RELRO file is made for (`Build.SUPPORTED_64_BIT_ABIS`; no 32-bit zygote runs here)
    abis: Vec<String>,
    /// RELRO creators started and not yet reported (their death is the report)
    creators: Mutex<HashSet<ProcId>>,
    updater: OnceLock<Weak<Updater>>,
    users: Vec<i32>,
    log: bool,
}

impl RealEnv {
    fn updater(&self) -> Option<Arc<Updater>> {
        self.updater.get().and_then(Weak::upgrade)
    }

    fn pkg_of(&self, pi: &rbpm::info::PackageInfo) -> Option<Pkg> {
        let ai = pi.application_info.as_ref()?;
        let library = ai.meta_data.as_ref().and_then(|m| m.iter().find(|d| d.name == WEBVIEW_LIBRARY_META)).and_then(|d| match &d.value {
            rbpm::model::MetaValue::Str(s) => Some(s.clone()),
            _ => None,
        });
        Some(Pkg {
            package_name: pi.package_name.clone(),
            version_code: pi.version_code,
            version_name: pi.version_name.clone().unwrap_or_default(),
            target_sdk: ai.target_sdk_version,
            is_system: ai.flags & FLAG_SYSTEM != 0,
            signatures: pi.signatures.clone().unwrap_or_default(),
            webview_library: library,
        })
    }

    fn info(&self, package: &str, user: i32) -> Option<rbpm::info::PackageInfo> {
        self.pm.with_pm(|pm| pm.get_package_info(Caller::system(), package, PACKAGE_FLAGS, user))
    }

    /// `WebViewZygote.onWebViewProviderChanged`: the zygote is (re)started lazily for this package.
    fn zygote_spec(&self, pi: &rbpm::info::PackageInfo) -> Option<WebViewSpec> {
        let ai = pi.application_info.as_ref()?;
        let mut w = convert::app_info(ai);
        crate::pmglue::fix_app(&mut w);
        let mut p = Parcel::new();
        w.write_to_parcel(&mut p);
        let abi = ai.primary_cpu_abi.clone().unwrap_or_else(|| self.abis.first().cloned().unwrap_or_default());
        let app_id = ai.uid % 100_000;
        Some(WebViewSpec {
            package: pi.package_name.clone(),
            abi,
            accepted_abis: self.abis.join(","),
            shared_app_gid: 50_000 + app_id - 10_000, // `UserHandle.getSharedAppGid`
            app_info_parcel: p.data().to_vec(),
        })
    }

    /// `WebViewLibraryLoader.createRelroFile`: `ActivityManagerInternal.startIsolatedProcess(...)`. False: nothing was started.
    fn start_relro_creator(&self, abi: &str, package: &str, library: &str) -> bool {
        let name = format!("WebViewLoader-{abi}");
        let mut app = AppInfo::new("android", SHARED_RELRO_UID);
        app.process_name = name.clone();
        app.primary_cpu_abi = Some(abi.to_string());
        app.target_sdk_version = 36;
        app.data_dir = String::new();
        let mut req = StartRequest::new(&app, HostingRecord::new(HostingType::Other("webview_relro".into()), &name));
        req.process_name = name;
        req.isolated = true;
        req.isolated_uid = Some(SHARED_RELRO_UID);
        req.isolated_entry_point = Some((RELRO_ENTRY_POINT.to_string(), vec![package.to_string(), library.to_string()]));
        req.abi_override = Some(abi.to_string());
        match self.am.start_process(req) {
            StartOutcome::Started(p) => {
                self.creators.lock().unwrap().insert(p);
                true
            }
            other => {
                eprintln!("rbserver: webview: the RELRO creator for {abi} was not started: {other:?}");
                false
            }
        }
    }
}

impl Env for RealEnv {
    fn providers(&self) -> Vec<ProviderInfo> {
        self.providers.clone()
    }

    fn package(&self, p: &ProviderInfo) -> Option<Pkg> {
        self.info(&p.package_name, 0).and_then(|i| self.pkg_of(&i))
    }

    fn package_users(&self, p: &ProviderInfo) -> Vec<UserState> {
        self.users
            .iter()
            .map(|&u| match self.info(&p.package_name, u).and_then(|i| i.application_info) {
                Some(ai) => UserState { installed: ai.flags & FLAG_INSTALLED != 0 && ai.private_flags & PRIVATE_FLAG_HIDDEN == 0, enabled: ai.enabled },
                None => UserState { installed: false, enabled: false },
            })
            .collect()
    }

    fn factory_version(&self, package: &str) -> Option<i64> {
        self.pm.with_pm(|pm| pm.get_package_info(Caller::system(), package, MATCH_FACTORY_ONLY | MATCH_ANY_USER, 0)).map(|i| i.version_code)
    }

    fn user_choice(&self) -> Option<String> {
        std::fs::read_to_string(self.data.join(CHOICE_FILE)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    fn set_user_choice(&self, package: &str) {
        let _ = std::fs::write(self.data.join(CHOICE_FILE), package);
    }

    fn debuggable(&self) -> bool {
        self.debuggable
    }

    fn kill_dependents(&self, package: &str) {
        let pids = self.am.kill_package_dependents(package, -1);
        if self.log || !pids.is_empty() {
            eprintln!("rbserver: webview: killed the dependents of {package}: {pids:?}");
        }
    }

    fn install_existing_all_users(&self, package: &str) {
        for &u in &self.users {
            self.pm.with_pm(|pm| pm.install_existing_package(Caller::system(), package, u, 0, 0));
        }
    }

    fn enable_all_users(&self, package: &str, enable: bool) {
        let state = if enable { 0 } else { 3 }; // COMPONENT_ENABLED_STATE_DEFAULT / _DISABLED_USER
        for &u in &self.users {
            let _ = self.pm.with_pm(|pm| pm.set_application_enabled_setting(Caller::system(), package, state, 0, u, None));
        }
    }

    fn provider_changed(&self, package: &Pkg) -> u32 {
        // `WebViewZygote.onWebViewProviderChanged`: the isolated services of this package now come from the WebView zygote
        let spec = self.info(&package.package_name, 0).and_then(|i| self.zygote_spec(&i));
        self.starter.set_webview_provider(spec);
        self.am.run(|st, now, _| {
            let _ = now;
            st.pm.set_webview_zygote_package(Some(package.package_name.clone()));
        });
        let Some(library) = package.webview_library.clone() else { return 0 };
        // `createRelros`: one creator per ABI, from another thread (the caller holds the updater's lock and the creators' reports take it)
        let n = self.abis.len() as u32;
        let (abis, pkg) = (self.abis.clone(), package.package_name.clone());
        let me = self.self_ref();
        std::thread::Builder::new()
            .name("webview-relro".into())
            .spawn(move || {
                let Some(me) = me else { return };
                for abi in &abis {
                    if !me.start_relro_creator(abi, &pkg, &library) {
                        // nothing runs that could report: `crashHandler.run()`
                        if let Some(u) = me.updater() {
                            u.notify_relro_creation_completed();
                        }
                    }
                }
            })
            .ok();
        n
    }

    fn ensure_zygote(&self) {
        match self.starter.ensure_webview_zygote() {
            Ok(pid) => eprintln!("rbserver: webview: zygote running as pid {pid}"),
            Err(e) => eprintln!("rbserver: webview: zygote: {e}"),
        }
    }
}

impl RealEnv {
    fn self_ref(&self) -> Option<Arc<RealEnv>> {
        SELF.get().and_then(|w| w.upgrade())
    }
}

/// The one environment (the service is a singleton; the creators' thread needs an `Arc` to it).
static SELF: OnceLock<Weak<RealEnv>> = OnceLock::new();

// ------------------------------------------------------------------------------------------------------------------------------
// The service
// ------------------------------------------------------------------------------------------------------------------------------

pub struct WebViewGlue {
    pub updater: Arc<Updater>,
    env: Arc<RealEnv>,
}

pub struct Wiring {
    pub root: PathBuf,
    pub data: PathBuf,
    pub pm: Arc<Shared>,
    pub am: Arc<Core>,
    pub starter: Arc<ZygoteProcessStarter>,
    pub log: bool,
}

impl WebViewGlue {
    pub fn new(w: Wiring) -> Result<Arc<WebViewGlue>, String> {
        let providers = load_providers(&w.root)?;
        let debuggable = std::fs::read_to_string(w.root.join("system/build.prop")).map(|s| s.lines().any(|l| l.trim() == "ro.debuggable=1")).unwrap_or(false);
        let abis = if cfg!(target_arch = "x86_64") { vec!["x86_64".to_string()] } else { vec!["arm64-v8a".to_string()] };
        let env = Arc::new(RealEnv {
            pm: w.pm,
            am: w.am,
            starter: w.starter,
            providers,
            data: w.data,
            debuggable,
            abis,
            creators: Mutex::new(HashSet::new()),
            updater: OnceLock::new(),
            users: vec![0],
            log: w.log,
        });
        let _ = SELF.set(Arc::downgrade(&env));
        let updater = Updater::new(env.clone())?;
        let _ = env.updater.set(Arc::downgrade(&updater));
        Ok(Arc::new(WebViewGlue { updater, env }))
    }

    /// `prepareWebViewInSystemServer` (the package manager has scanned, the activity manager runs).
    pub fn start(&self) {
        self.updater.prepare_in_system_server();
        let cur = self.updater.current_package().map(|p| format!("{} {}", p.package_name, p.version_name));
        eprintln!("rbserver: webview: provider {}", cur.as_deref().unwrap_or("none (no valid WebView package)"));
    }

    /// The package manager's `PACKAGE_ADDED/REMOVED/CHANGED` (`WebViewUpdateService`'s receiver).
    pub fn on_package_broadcast(&self, action: &str, package: &str, replacing: bool, entire_package: bool) {
        let relevant = match action {
            "android.intent.action.PACKAGE_REMOVED" => !replacing,
            "android.intent.action.PACKAGE_ADDED" => true,
            "android.intent.action.PACKAGE_CHANGED" => entire_package,
            _ => false,
        };
        if relevant && self.env.providers.iter().any(|p| p.package_name == package) {
            self.updater.package_state_changed(package);
        }
    }

    fn package_info_parcel(&self, name: &str) -> Option<rbabi_pm::PackageInfo> {
        self.env.info(name, 0).map(|i| convert::package_info(&i))
    }

    /// `grantVisibilityToCaller`
    fn grant_visibility(&self, package: &str) {
        let caller = rbbinder::calling_uid() as i32;
        let (user, app) = (caller / 100_000, caller % 100_000);
        self.env.pm.with_pm(|pm| {
            let uid = pm.get_package_uid(Caller::system(), package, 0, user);
            if uid >= 0 {
                let _ = pm.make_uid_visible(Caller::system(), app, uid);
            }
        });
    }

    pub fn dump(&self) -> String {
        self.updater.dump()
    }

    /// `IWebViewUpdateService` as a table face with the methods answered here.
    pub fn face(self: &Arc<Self>, log: &Arc<TraceLog>, perms: Arc<dyn rbsvc_am::PermissionQuery>) -> TableFace {
        let g = self.clone();
        let g2 = self.clone();
        let g3 = self.clone();
        let g4 = self.clone();
        let g5 = self.clone();
        let g6 = self.clone();
        let g7 = self.clone();
        crate::appface::face(SERVICE, DESCRIPTOR, WEBVIEWUPDATE, log)
            .handle(
                "notifyRelroCreationCompleted",
                Box::new(move |_d, r| {
                    let uid = rbbinder::calling_uid();
                    r.write_no_exception();
                    if uid != SHARED_RELRO_UID as u32 && uid != 1000 {
                        return Ok(());
                    }
                    // the creator that reports is not counted again when it dies
                    if let Some(snap) = g.env.am.process_by_pid(rbbinder::calling_pid()) {
                        g.env.creators.lock().unwrap().remove(&snap.proc);
                    }
                    g.updater.notify_relro_creation_completed();
                    Ok(())
                }),
            )
            .handle(
                "waitForAndGetProvider",
                Box::new(move |_d, r| {
                    let resp = g2.updater.wait_and_get();
                    r.write_no_exception();
                    r.write_i32(1); // WebViewProviderResponse: typed object
                    match resp.package.as_ref().and_then(|p| g2.package_info_parcel(&p.package_name)) {
                        Some(pi) => {
                            r.write_i32(1);
                            pi.write_to_parcel(r);
                            g2.grant_visibility(&pi.package_name.clone().unwrap_or_default());
                        }
                        None => r.write_i32(0),
                    }
                    r.write_i32(resp.status);
                    Ok(())
                }),
            )
            .handle(
                "changeProviderAndSetting",
                Box::new(move |d, r| {
                    let new = d.read_string16().map_err(Status::Transport)?.unwrap_or_default();
                    let (pid, uid) = (rbbinder::calling_pid(), rbbinder::calling_uid() as i32);
                    if uid != 0 && uid != 1000 && !perms.check_permission("android.permission.WRITE_SECURE_SETTINGS", pid, uid) {
                        return Err(Status::security(format!("Permission Denial: changeProviderAndSetting() from pid={pid}, uid={uid} requires android.permission.WRITE_SECURE_SETTINGS")));
                    }
                    let now = g3.updater.change_provider_and_setting(&new);
                    r.write_no_exception();
                    r.write_string16(Some(&now));
                    Ok(())
                }),
            )
            .handle("getValidWebViewPackages", Box::new(move |_d, r| write_providers(r, &g4.updater.valid_packages())))
            .handle("getAllWebViewPackages", Box::new(move |_d, r| write_providers(r, &g5.updater.all_packages())))
            .handle(
                "getCurrentWebViewPackageName",
                Box::new(move |_d, r| {
                    let cur = g6.updater.current_package();
                    if let Some(c) = &cur {
                        g6.grant_visibility(&c.package_name);
                    }
                    r.write_no_exception();
                    r.write_string16(cur.as_ref().map(|c| c.package_name.as_str()));
                    Ok(())
                }),
            )
            .handle(
                "getCurrentWebViewPackage",
                Box::new({
                    let g = g7.clone();
                    move |_d, r| {
                        let pi = g.updater.current_package().and_then(|c| g.package_info_parcel(&c.package_name));
                        r.write_no_exception();
                        match pi {
                            Some(pi) => {
                                r.write_i32(1);
                                pi.write_to_parcel(r);
                                g.grant_visibility(&pi.package_name.clone().unwrap_or_default());
                            }
                            None => r.write_i32(0),
                        }
                        Ok(())
                    }
                }),
            )
            .handle(
                "getDefaultWebViewPackage",
                Box::new({
                    let g = g7;
                    move |_d, r| {
                        r.write_no_exception();
                        r.write_i32(1);
                        write_provider(r, g.updater.default_provider());
                        Ok(())
                    }
                }),
            )
    }
}

/// `WebViewProviderInfo.writeToParcel`
fn write_provider(r: &mut Parcel, p: &ProviderInfo) {
    r.write_string16(Some(&p.package_name));
    r.write_string16(Some(&p.description));
    r.write_i32(p.available_by_default as i32);
    r.write_i32(p.is_fallback as i32);
    // `Signature[]` as a typed array: a count, then each element as a non-null typed object holding a byte array
    r.write_i32(p.signatures.len() as i32);
    for s in &p.signatures {
        r.write_i32(1);
        r.write_byte_array(Some(s));
    }
}

fn write_providers(r: &mut Parcel, v: &[ProviderInfo]) -> Result<(), Status> {
    r.write_no_exception();
    r.write_i32(v.len() as i32);
    for p in v {
        r.write_i32(1);
        write_provider(r, p);
    }
    Ok(())
}

impl ProcessEventsSink for WebViewGlue {
    fn process_died(&self, d: &rbproc::ProcessDied) {
        // `crashHandler`: a RELRO creator that died without reporting counts as finished
        if self.env.creators.lock().unwrap().remove(&d.proc) {
            eprintln!("rbserver: webview: the RELRO creator {} (pid {}) died without reporting", d.process_name, d.pid);
            self.updater.notify_relro_creation_completed();
        }
    }

    fn process_start_failed(&self, process_name: &str, _uid: i32, reason: &str) {
        if process_name.starts_with("WebViewLoader-") {
            eprintln!("rbserver: webview: the RELRO creator {process_name} did not start: {reason}");
            // the record is removed with the failure: it can no longer die, so report it here
            let mut c = self.env.creators.lock().unwrap();
            if let Some(p) = c.iter().next().copied() {
                c.remove(&p);
                drop(c);
                self.updater.notify_relro_creation_completed();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_google_overlay_of_the_image_lists_the_providers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs");
        if !root.join("product/overlay/GoogleWebViewOverlay.apk").exists() {
            return; // no extracted image here
        }
        let v = load_providers(&root).unwrap();
        assert_eq!(v[0].package_name, "com.google.android.webview");
        assert!(v[0].available_by_default);
        assert!(!v[0].signatures.is_empty());
        assert!(v.iter().any(|p| p.package_name == "com.android.chrome"));
    }

    #[test]
    fn provider_parcel_layout() {
        let mut p = Parcel::new();
        write_provider(&mut p, &ProviderInfo { package_name: "a".into(), description: "d".into(), available_by_default: true, is_fallback: false, signatures: vec![vec![1, 2, 3]] });
        p.set_data_position(0).unwrap();
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("a"));
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("d"));
        assert_eq!(p.read_i32().unwrap(), 1);
        assert_eq!(p.read_i32().unwrap(), 0);
        assert_eq!(p.read_i32().unwrap(), 1); // one signature
        assert_eq!(p.read_i32().unwrap(), 1); // non-null
        assert_eq!(p.read_byte_array().unwrap().unwrap(), vec![1, 2, 3]);
    }
}
