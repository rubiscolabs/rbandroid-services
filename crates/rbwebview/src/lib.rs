//! `rbwebview`: the functional core of `com.android.server.webkit.WebViewUpdateServiceImpl2` (Android 16 QPR2).
//!
//! It decides **which package is the WebView implementation** and tracks the RELRO preparation that the apps wait for
//! (`IWebViewUpdateService.waitForAndGetProvider`). Everything it touches in the system goes through [`Env`] (the real
//! `SystemInterface`): the provider list of `config_webview_packages.xml`, the package manager, the user's choice, killing the
//! dependents of a package, starting the RELRO creators and the WebView zygote. The Java class is a lock + `wait()`/`notifyAll()`
//! state machine; so is this one ([`Updater`]), with the same rules in the same order, so every semantic is checkable against it:
//!
//! * a package is a **valid provider** ([`Updater::validity`]) if it targets at least Android 13, its Chromium branch number (version
//!   code / 100000) is not lower than the lowest factory version of the available-by-default providers (not enforced on debuggable
//!   builds), it is a system app or carries one of the configured signatures (not checked on debuggable builds), and declares
//!   `com.android.webview.WebViewLibrary` meta-data;
//! * the **preferred** package is the user's choice if valid and installed + enabled for every user, else the default provider
//!   (the first `availableByDefault` entry) if valid; otherwise there is none;
//! * every change of the current package starts the RELRO creation ([`Env::provider_changed`] returns how many creators started) and
//!   the app that asks `waitForAndGetProvider` blocks (up to 1 s) until they all reported [`Updater::notify_relro_creation_completed`];
//! * a missing / disabled default provider triggers one repair attempt (install existing + enable for all users).

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// `Build.VERSION_CODES.TIRAMISU`: providers must target at least this (`UserPackage.MINIMUM_SUPPORTED_SDK`).
pub const MINIMUM_SUPPORTED_SDK: i32 = 33;
/// `WAIT_TIMEOUT_MS` of the Java service (the key dispatching timeout is 5 s).
pub const WAIT_TIMEOUT: Duration = Duration::from_millis(1000);

/// `WebViewFactory.LIBLOAD_*` / `WebViewProviderResponse.STATUS_*`.
pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_FAILED_WAITING_FOR_RELRO: i32 = 3;
pub const STATUS_FAILED_LISTING_WEBVIEW_PACKAGES: i32 = 4;

const NUMBER_OF_RELROS_UNKNOWN: u32 = u32::MAX;

/// One `<webviewprovider>` of `config_webview_packages.xml` (`WebViewProviderInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub package_name: String,
    pub description: String,
    pub available_by_default: bool,
    pub is_fallback: bool,
    /// Certificates (DER) allowed for a non-system provider (`<signature>` holds them base64 encoded).
    pub signatures: Vec<Vec<u8>>,
}

/// The facts of a package's `PackageInfo` the rules look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkg {
    pub package_name: String,
    pub version_code: i64,
    pub version_name: String,
    pub target_sdk: i32,
    pub is_system: bool,
    /// `PackageInfo.signatures` (certificates, DER).
    pub signatures: Vec<Vec<u8>>,
    /// `com.android.webview.WebViewLibrary` meta-data.
    pub webview_library: Option<String>,
}

/// One user's view of a provider package (`UserPackage`): present for every user, `installed`/`enabled` false when the user has it
/// hidden / disabled / not installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserState {
    pub installed: bool,
    pub enabled: bool,
}

/// `SystemInterface` plus the process side effects of `WebViewFactory.onWebViewProviderChanged`.
pub trait Env: Send + Sync {
    /// `getWebViewPackages`: the configured providers, in order.
    fn providers(&self) -> Vec<ProviderInfo>;
    /// `getPackageInfoForProvider` (system user, `MATCH_ANY_USER`): `None` = `NameNotFoundException`.
    fn package(&self, provider: &ProviderInfo) -> Option<Pkg>;
    /// `getPackageInfoForProviderAllUsers`.
    fn package_users(&self, provider: &ProviderInfo) -> Vec<UserState>;
    /// `getFactoryPackageVersion` (`MATCH_FACTORY_ONLY`).
    fn factory_version(&self, package: &str) -> Option<i64>;
    /// `Settings.Global.WEBVIEW_PROVIDER`.
    fn user_choice(&self) -> Option<String>;
    fn set_user_choice(&self, package: &str);
    /// `Build.isDebuggable()`.
    fn debuggable(&self) -> bool;
    /// `killPackageDependents`.
    fn kill_dependents(&self, package: &str);
    fn install_existing_all_users(&self, package: &str);
    fn enable_all_users(&self, package: &str, enable: bool);
    /// `WebViewFactory.onWebViewProviderChanged`: prepare the native library (start the RELRO creators, one per ABI) and tell the
    /// WebView zygote about the new package. Returns the number of RELRO creators started. Called with the updater's lock held:
    /// do not call back into the updater from this thread (start the processes from another one).
    fn provider_changed(&self, package: &Pkg) -> u32;
    /// `WebViewZygote.getProcess()`: have the WebView zygote running. Runs on a background thread after the RELRO files exist.
    fn ensure_zygote(&self);
}

/// `WebViewProviderResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub package: Option<Pkg>,
    pub status: i32,
}

/// Why a package is not a valid provider (`VALIDITY_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validity {
    Ok,
    IncorrectSdkVersion,
    IncorrectVersionCode,
    IncorrectSignature,
    NoLibraryFlag,
}

impl Validity {
    pub fn reason(self) -> &'static str {
        match self {
            Validity::Ok => "valid",
            Validity::IncorrectSdkVersion => "SDK version too low",
            Validity::IncorrectVersionCode => "Version code too low",
            Validity::IncorrectSignature => "Incorrect signature",
            Validity::NoLibraryFlag => "No WebView-library manifest flag",
        }
    }
}

struct State {
    minimum_version_code: i64,
    relros_started: u32,
    relros_finished: u32,
    /// the package in use is out of date: redo the RELRO creation when the running one ends
    dirty: bool,
    any_installed: bool,
    attempted_repair: bool,
    current: Option<Pkg>,
}

pub struct Updater {
    env: Arc<dyn Env>,
    default_provider: ProviderInfo,
    state: Mutex<State>,
    cv: Condvar,
    /// the wait of `waitForAndGetProvider` (tests shorten it)
    wait_timeout: Duration,
}

/// `getInvalidityReason` / the dump of one provider.
pub struct ProviderReport {
    pub provider: ProviderInfo,
    pub package: Option<Pkg>,
    pub validity: Option<Validity>,
    pub all_users_ok: bool,
}

impl Updater {
    /// `WebViewUpdateServiceImpl2` constructor. `Err` when no provider is available by default (the config parser refuses such a config).
    pub fn new(env: Arc<dyn Env>) -> Result<Arc<Updater>, String> {
        Self::with_wait_timeout(env, WAIT_TIMEOUT)
    }

    /// [`Updater::new`] with another wait of `waitForAndGetProvider` (tests).
    pub fn with_wait_timeout(env: Arc<dyn Env>, wait_timeout: Duration) -> Result<Arc<Updater>, String> {
        let default_provider = env.providers().into_iter().find(|p| p.available_by_default).ok_or("There must be at least one WebView package that is available by default")?;
        Ok(Arc::new(Updater {
            env,
            default_provider,
            state: Mutex::new(State { minimum_version_code: -1, relros_started: 0, relros_finished: 0, dirty: false, any_installed: false, attempted_repair: false, current: None }),
            cv: Condvar::new(),
            wait_timeout,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn default_provider(&self) -> &ProviderInfo {
        &self.default_provider
    }

    /// `getWebViewPackages` (`getAllWebViewPackages`).
    pub fn all_packages(&self) -> Vec<ProviderInfo> {
        self.env.providers()
    }

    /// `getCurrentWebViewPackage`.
    pub fn current_package(&self) -> Option<Pkg> {
        self.lock().current.clone()
    }

    // ---- validity -------------------------------------------------------------------------------------------------------------

    /// `getMinimumVersionCode`: the lowest factory version code among the available-by-default providers (-1: none installed).
    fn minimum_version_code(&self, st: &mut State) -> i64 {
        if st.minimum_version_code > 0 {
            return st.minimum_version_code;
        }
        let mut min = -1;
        for p in self.env.providers() {
            if p.available_by_default {
                if let Some(v) = self.env.factory_version(&p.package_name) {
                    if min < 0 || v < min {
                        min = v;
                    }
                }
            }
        }
        st.minimum_version_code = min;
        min
    }

    /// `validityResult`.
    pub fn validity(&self, provider: &ProviderInfo, pkg: &Pkg) -> Validity {
        let mut st = self.lock();
        self.validity_locked(&mut st, provider, pkg)
    }

    fn validity_locked(&self, st: &mut State, provider: &ProviderInfo, pkg: &Pkg) -> Validity {
        if pkg.target_sdk < MINIMUM_SUPPORTED_SDK {
            return Validity::IncorrectSdkVersion;
        }
        let debuggable = self.env.debuggable();
        // providers may be downgraded arbitrarily low: the Chromium branch ("BBBB" of "BBBBPPPXX") must not go below the factory one
        if pkg.version_code / 100_000 < self.minimum_version_code(st) / 100_000 && !debuggable {
            return Validity::IncorrectVersionCode;
        }
        if !valid_signature(provider, pkg, debuggable) {
            return Validity::IncorrectSignature;
        }
        if pkg.webview_library.is_none() {
            return Validity::NoLibraryFlag;
        }
        Validity::Ok
    }

    /// `getValidWebViewPackages`.
    pub fn valid_packages(&self) -> Vec<ProviderInfo> {
        let mut st = self.lock();
        self.valid_packages_locked(&mut st).into_iter().map(|(p, _)| p).collect()
    }

    fn valid_packages_locked(&self, st: &mut State) -> Vec<(ProviderInfo, Pkg)> {
        let mut out = vec![];
        for p in self.env.providers() {
            if let Some(pkg) = self.env.package(&p) {
                if self.validity_locked(st, &p, &pkg) == Validity::Ok {
                    out.push((p, pkg));
                }
            }
        }
        out
    }

    fn installed_and_enabled_for_all_users(users: &[UserState]) -> bool {
        users.iter().all(|u| u.installed && u.enabled)
    }

    /// `findPreferredWebViewPackage`; `None` is `WebViewPackageMissingException` (and clears `any_installed`).
    fn find_preferred(&self, st: &mut State) -> Option<Pkg> {
        if let Some(choice) = self.env.user_choice() {
            if let Some(provider) = self.env.providers().into_iter().find(|p| p.package_name == choice) {
                if let Some(pkg) = self.env.package(&provider) {
                    if self.validity_locked(st, &provider, &pkg) == Validity::Ok && Self::installed_and_enabled_for_all_users(&self.env.package_users(&provider)) {
                        return Some(pkg);
                    }
                }
            }
        }
        // the user did not choose, or the choice failed: the default provider even if it is not installed or enabled for all users
        if let Some(pkg) = self.env.package(&self.default_provider) {
            if self.validity_locked(st, &self.default_provider, &pkg) == Validity::Ok {
                return Some(pkg);
            }
        }
        st.any_installed = false;
        None
    }

    // ---- the state machine ----------------------------------------------------------------------------------------------------

    fn should_trigger_repair(&self, st: &State) -> bool {
        if st.attempted_repair {
            return false;
        }
        match &st.current {
            None => true,
            Some(c) if c.package_name == self.default_provider.package_name => !Self::installed_and_enabled_for_all_users(&self.env.package_users(&self.default_provider)),
            Some(_) => false,
        }
    }

    fn attempt_repair(&self) {
        {
            let mut st = self.lock();
            if st.attempted_repair {
                return;
            }
            st.attempted_repair = true;
        }
        // install and enable the default package for every user: if that changes anything a package-changed event follows
        self.env.install_existing_all_users(&self.default_provider.package_name);
        self.env.enable_all_users(&self.default_provider.package_name, true);
    }

    /// `onWebViewProviderChanged` (called with the lock held).
    fn provider_changed_locked(self: &Arc<Self>, st: &mut State, new: &Pkg) {
        st.any_installed = true;
        if st.relros_started == st.relros_finished {
            st.current = Some(new.clone());
            // the creators may finish before `provider_changed` returns: the number of started ones is unknown until it does
            st.relros_started = NUMBER_OF_RELROS_UNKNOWN;
            st.relros_finished = 0;
            st.relros_started = self.env.provider_changed(new);
            self.check_relros_done_locked(st);
        } else {
            st.dirty = true;
        }
        // once the RELRO creation is under way, get the zygote ready so that it is there when apps use it
        let me = self.clone();
        std::thread::Builder::new().name("webview-zygote".into()).spawn(move || me.start_zygote_when_ready()).ok();
    }

    fn start_zygote_when_ready(&self) {
        // the result does not matter: even when the RELRO creation failed the zygote starts
        let _ = self.wait_and_get();
        self.env.ensure_zygote();
    }

    /// `checkIfRelrosDoneLocked`.
    fn check_relros_done_locked(self: &Arc<Self>, st: &mut State) {
        if st.relros_started == st.relros_finished {
            if st.dirty {
                st.dirty = false;
                // the provider changed while the creators ran: do it again with the new one
                match self.find_preferred(st) {
                    Some(p) => self.provider_changed_locked(st, &p),
                    None => st.current = None,
                }
            } else {
                self.cv.notify_all();
            }
        }
    }

    /// `notifyRelroCreationCompleted`.
    pub fn notify_relro_creation_completed(self: &Arc<Self>) {
        let mut st = self.lock();
        st.relros_finished = st.relros_finished.saturating_add(1);
        self.check_relros_done_locked(&mut st);
    }

    fn ready_locked(st: &State) -> bool {
        !st.dirty && st.relros_started == st.relros_finished && st.any_installed
    }

    /// `waitForAndGetProvider`.
    pub fn wait_and_get(&self) -> Response {
        let deadline = Instant::now() + self.wait_timeout;
        let mut st = self.lock();
        while !Self::ready_locked(&st) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self.cv.wait_timeout(st, deadline - now).unwrap_or_else(|p| p.into_inner()).0;
        }
        let ready = Self::ready_locked(&st);
        // the provider that was used to create the RELRO file
        let package = st.current.clone();
        let status = if ready {
            STATUS_SUCCESS
        } else if !st.any_installed {
            STATUS_FAILED_LISTING_WEBVIEW_PACKAGES
        } else {
            STATUS_FAILED_WAITING_FOR_RELRO
        };
        Response { package, status }
    }

    /// `prepareWebViewInSystemServer`: the first choice of the provider at boot.
    pub fn prepare_in_system_server(self: &Arc<Self>) {
        let repair;
        {
            let mut st = self.lock();
            let Some(pkg) = self.find_preferred(&mut st) else {
                st.current = None;
                // `shouldTriggerRepairLocked` with no current package
                drop(st);
                self.attempt_repair();
                return;
            };
            st.current = Some(pkg.clone());
            repair = self.should_trigger_repair(&st);
            // do not keep a choice that is not in use across boots (the device would switch to a long forgotten package later)
            if let Some(choice) = self.env.user_choice() {
                if choice != pkg.package_name {
                    self.env.set_user_choice(&pkg.package_name);
                }
            }
            self.provider_changed_locked(&mut st, &pkg);
        }
        if repair {
            self.attempt_repair();
        }
    }

    /// `packageStateChanged`: a package was added, replaced, removed, enabled or disabled.
    pub fn package_state_changed(self: &Arc<Self>, package: &str) {
        let Some(provider) = self.env.providers().into_iter().find(|p| p.package_name == package) else { return };
        let mut old_provider_name = None;
        let mut update = false;
        let mut removed_or_changed_old = false;
        let repair;
        {
            let mut st = self.lock();
            match self.find_preferred(&mut st) {
                Some(new) => {
                    old_provider_name = st.current.as_ref().map(|c| c.package_name.clone());
                    // only when the changed package is the one that will be used, the one that was used, or none was valid before
                    update = provider.package_name == new.package_name || Some(&provider.package_name) == old_provider_name.as_ref() || st.current.is_none();
                    removed_or_changed_old = Some(&provider.package_name) == old_provider_name.as_ref();
                    if update {
                        self.provider_changed_locked(&mut st, &new);
                    }
                }
                None => st.current = None,
            }
            repair = self.should_trigger_repair(&st);
        }
        if update && !removed_or_changed_old {
            if let Some(old) = &old_provider_name {
                // adding or replacing a package that was not the previous provider: the framework only kills dependents of the
                // packages it removes, so kill the old provider's dependents ourselves
                self.env.kill_dependents(old);
            }
        }
        if repair {
            self.attempt_repair();
        }
    }

    /// `handleNewUser` (the system user is handled by the boot preparation).
    pub fn handle_new_user(self: &Arc<Self>, user: i32) {
        if user != 0 {
            self.update_current(None);
        }
    }

    pub fn handle_user_removed(self: &Arc<Self>, _user: i32) {
        self.update_current(None);
    }

    /// `changeProviderAndSetting`: Settings' "WebView implementation". Returns the package now in use ("" when none).
    pub fn change_provider_and_setting(self: &Arc<Self>, new: &str) -> String {
        self.update_current(Some(new)).map(|p| p.package_name).unwrap_or_default()
    }

    /// `updateCurrentWebViewPackage`.
    fn update_current(self: &Arc<Self>, new_provider: Option<&str>) -> Option<Pkg> {
        let (old, new, changed, repair);
        {
            let mut st = self.lock();
            old = st.current.clone();
            if let Some(n) = new_provider {
                self.env.set_user_choice(n);
            }
            let Some(found) = self.find_preferred(&mut st) else {
                // the setting is kept: it is used once a package is available
                st.current = None;
                return None;
            };
            changed = old.as_ref().is_none_or(|o| o.package_name != found.package_name);
            if changed {
                self.provider_changed_locked(&mut st, &found);
            }
            // choosing another provider must not break the state: repair only after a user change
            repair = new_provider.is_none() && self.should_trigger_repair(&st);
            new = found;
        }
        if changed {
            if let Some(o) = &old {
                self.env.kill_dependents(&o.package_name);
            }
        }
        if repair {
            self.attempt_repair();
        }
        Some(new)
    }

    // ---- dump -----------------------------------------------------------------------------------------------------------------

    /// What `dumpsys webviewupdate` prints.
    pub fn dump(&self) -> String {
        let mut st = self.lock();
        let mut s = String::from("Current WebView Update Service state\n");
        match &st.current {
            Some(c) => s.push_str(&format!("  Current WebView package (name, version): ({}, {})\n", c.package_name, c.version_name)),
            None => s.push_str("  Current WebView package is null\n"),
        }
        s.push_str(&format!("  Minimum targetSdkVersion: {MINIMUM_SUPPORTED_SDK}\n  Minimum WebView version code: {}\n", st.minimum_version_code));
        let started = if st.relros_started == NUMBER_OF_RELROS_UNKNOWN { "unknown".to_string() } else { st.relros_started.to_string() };
        s.push_str(&format!("  Number of relros started: {started}\n  Number of relros finished: {}\n  WebView package dirty: {}\n  Any WebView package installed: {}\n", st.relros_finished, st.dirty, st.any_installed));
        let keep_any = st.any_installed;
        match self.find_preferred(&mut st) {
            Some(p) => s.push_str(&format!("  Preferred WebView package (name, version): ({}, {})\n", p.package_name, p.version_name)),
            None => s.push_str("  Preferred WebView package: none\n"),
        }
        st.any_installed = keep_any;
        s.push_str("  WebView packages:\n");
        for r in self.report_locked(&mut st) {
            match (&r.package, r.validity) {
                (None, _) => s.push_str(&format!("    {} is NOT installed.\n", r.provider.package_name)),
                (Some(p), Some(Validity::Ok)) => s.push_str(&format!(
                    "    Valid package {} (versionName: {}, versionCode: {}, targetSdkVersion: {}) is {} installed/enabled for all users\n",
                    p.package_name,
                    p.version_name,
                    p.version_code,
                    p.target_sdk,
                    if r.all_users_ok { "" } else { "NOT" }
                )),
                (Some(p), Some(v)) => s.push_str(&format!(
                    "    Invalid package {} (versionName: {}, versionCode: {}, targetSdkVersion: {}), reason: {}\n",
                    p.package_name,
                    p.version_name,
                    p.version_code,
                    p.target_sdk,
                    v.reason()
                )),
                (Some(_), None) => {}
            }
        }
        s
    }

    fn report_locked(&self, st: &mut State) -> Vec<ProviderReport> {
        self.env
            .providers()
            .into_iter()
            .map(|provider| {
                let package = self.env.package(&provider);
                let validity = package.as_ref().map(|p| self.validity_locked(st, &provider, p));
                let all_users_ok = Self::installed_and_enabled_for_all_users(&self.env.package_users(&provider));
                ProviderReport { provider, package, validity, all_users_ok }
            })
            .collect()
    }

    pub fn report(&self) -> Vec<ProviderReport> {
        let mut st = self.lock();
        self.report_locked(&mut st)
    }

    /// The valid providers with their packages (for `getValidWebViewPackages` callers that want the package too).
    pub fn valid_with_packages(&self) -> Vec<(ProviderInfo, Pkg)> {
        let mut st = self.lock();
        self.valid_packages_locked(&mut st)
    }
}

/// `providerHasValidSignature`.
fn valid_signature(provider: &ProviderInfo, pkg: &Pkg, debuggable: bool) -> bool {
    // signatures are not checked on debuggable builds, for development
    if debuggable {
        return true;
    }
    // system apps are valid providers whatever their signature
    if pkg.is_system {
        return true;
    }
    // packages with several signatures are not supported
    if pkg.signatures.len() != 1 {
        return false;
    }
    provider.signatures.iter().any(|s| *s == pkg.signatures[0])
}

#[cfg(test)]
mod tests;
