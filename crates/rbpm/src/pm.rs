//! `PackageManager`: the state and the entry points. The behaviour lives in the sibling modules
//! (`query`, `resolve`, `filter`, `install`, `delete`, `installer`, `scan`) as `impl PackageManager`
//! blocks; this file has the struct, construction, persistence helpers and small utilities.

use crate::consts::*;
use crate::host::*;
use crate::installer::InstallerState;
use crate::model::*;
use crate::scan::PackageCache;
use crate::settings::*;
use crate::store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// Identity of the binder caller (`Binder.getCallingUid()/getCallingPid()`), passed by the adapter to every
/// call that is subject to visibility filtering or permission checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
}

impl Caller {
    pub fn new(uid: i32) -> Caller {
        Caller { uid, pid: 0 }
    }
    pub fn system() -> Caller {
        Caller { uid: SYSTEM_UID, pid: 0 }
    }
    pub fn shell() -> Caller {
        Caller { uid: SHELL_UID, pid: 0 }
    }
    pub fn root() -> Caller {
        Caller { uid: ROOT_UID, pid: 0 }
    }
    pub fn app_id(&self) -> i32 {
        app_id(self.uid)
    }
    pub fn user_id(&self) -> i32 {
        user_id(self.uid)
    }
    /// `PackageManagerServiceUtils.isSystemOrRoot`.
    pub fn is_system_or_root(&self) -> bool {
        matches!(self.app_id(), ROOT_UID | SYSTEM_UID)
    }
    /// `isSystemOrRootOrShell`.
    pub fn is_system_or_root_or_shell(&self) -> bool {
        self.is_system_or_root() || self.app_id() == SHELL_UID
    }
}

/// What can go wrong in a call, mapped by the adapter to a binder exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PmError {
    /// `IllegalArgumentException`
    IllegalArgument(String),
    /// `SecurityException`
    Security(String),
    /// `IllegalStateException`
    IllegalState(String),
    /// `PackageManager.NameNotFoundException` (the AIDL returns null / the Java wrapper throws)
    NameNotFound(String),
}

pub type PmResult<T> = Result<T, PmError>;

/// Deterministic xorshift generator for the `~~random==` directory names (no clock, no OS entropy in the core).
#[derive(Debug, Clone)]
pub(crate) struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    /// 16 random bytes encoded like `Base64.URL_SAFE` (with padding: 24 chars ending in `==`).
    pub fn b64_16(&mut self) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut bytes = [0u8; 16];
        for c in bytes.chunks_mut(8) {
            c.copy_from_slice(&self.next().to_le_bytes());
        }
        let mut out = String::with_capacity(24);
        for ch in bytes.chunks(3) {
            let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            out.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
            out.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
        }
        out
    }
}

pub struct PackageManager {
    pub(crate) cfg: Config,
    pub(crate) host: Box<dyn Host + Send>,
    pub(crate) source: Box<dyn PackageSource + Send>,
    pub(crate) store: Box<dyn Store + Send>,
    pub(crate) s: Settings,
    pub(crate) installer: InstallerState,
    pub(crate) cache: PackageCache,
    /// `AppsFilter`: implicit visibility grants (recipient uid -> visible uids).
    pub(crate) implicit: BTreeSet<(i32, i32)>,
    pub(crate) retained_implicit: BTreeSet<(i32, i32)>,
    /// `mIsolatedOwners`: isolated uid (99000.. / app-zygote 90000..) -> the uid of the app it was started for.
    pub(crate) isolated_owners: BTreeMap<i32, i32>,
    /// Memo of `should_filter` per (calling app id, target app id, user); cleared whenever packages change.
    pub(crate) filter_memo: Mutex<BTreeMap<(i32, i32, i32), bool>>,
    /// Bumped by every change that can alter what the component roster looks like (a package scanned, installed, replaced, removed, hidden,
    /// suspended, a component or application enabled/disabled): see [`PackageManager::generation`].
    pub(crate) generation: std::sync::atomic::AtomicU64,
    pub(crate) rng: Rng,
    pub(crate) first_boot: bool,
    pub(crate) device_upgrading: bool,
    pub(crate) system_ready: bool,
    pub(crate) keep_uninstalled: BTreeSet<String>,
    /// Pending status for `STATUS_PENDING_USER_ACTION` uninstalls: session id -> uninstall request.
    pub(crate) pending_uninstalls: BTreeMap<i32, crate::delete::PendingUninstall>,
    pub(crate) log: Vec<String>,
}

impl PackageManager {
    /// Create the package manager on top of a host, a source of parsed packages and a store, and load
    /// the persisted database. Call [`PackageManager::boot`] afterwards to scan the partitions.
    pub fn new(cfg: Config, host: Box<dyn Host + Send>, source: Box<dyn PackageSource + Send>, store: Box<dyn Store + Send>) -> PackageManager {
        let persisted = store.read(SETTINGS_FILE).and_then(|t| crate::json::Json::parse(&t).ok());
        let first_boot = persisted.is_none();
        let s = match &persisted {
            Some(j) => Settings::from_json(j),
            None => {
                let mut s = Settings::new();
                s.add_default_shared_users();
                s
            }
        };
        let device_upgrading = !first_boot && s.installed_fingerprint.as_deref() != Some(cfg.fingerprint.as_str());
        let seed = 0x9E37_79B9_7F4A_7C15u64 ^ (host.now_ms() as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
        let cache = PackageCache::load(store.as_ref());
        PackageManager {
            cfg,
            host,
            source,
            store,
            s,
            installer: InstallerState::default(),
            cache,
            implicit: BTreeSet::new(),
            retained_implicit: BTreeSet::new(),
            isolated_owners: BTreeMap::new(),
            filter_memo: Mutex::new(BTreeMap::new()),
            generation: std::sync::atomic::AtomicU64::new(1),
            rng: Rng(seed | 1),
            first_boot,
            device_upgrading,
            system_ready: false,
            keep_uninstalled: BTreeSet::new(),
            pending_uninstalls: BTreeMap::new(),
            log: vec![],
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
    pub fn settings(&self) -> &Settings {
        &self.s
    }
    pub fn is_first_boot(&self) -> bool {
        self.first_boot
    }
    pub fn is_device_upgrading(&self) -> bool {
        self.device_upgrading
    }
    pub fn is_safe_mode(&self) -> bool {
        self.cfg.safe_mode
    }
    /// Problems the core noted (`reportSettingsProblem`/`Slog.w`) for debugging; tests read it.
    pub fn problems(&self) -> &[String] {
        &self.log
    }
    pub(crate) fn warn(&mut self, m: String) {
        self.log.push(m);
    }

    // ---- users -------------------------------------------------------------------------------
    pub(crate) fn user_exists(&self, user_id: i32) -> bool {
        self.cfg.users.contains(&user_id)
    }
    pub(crate) fn all_users(&self) -> Vec<i32> {
        self.cfg.users.clone()
    }
    /// Resolve `USER_ALL` / `USER_CURRENT` to a list of users.
    pub(crate) fn users_for(&self, user_id: i32) -> Vec<i32> {
        if user_id == USER_ALL {
            self.all_users()
        } else if user_id == USER_CURRENT {
            vec![USER_SYSTEM]
        } else {
            vec![user_id]
        }
    }
    /// A user was added (`UserManager`): create app data for installed system apps... the adapter calls
    /// this; packages stay uninstalled for the new user except system apps.
    pub fn on_user_added(&mut self, user_id: i32) {
        if !self.cfg.users.contains(&user_id) {
            self.cfg.users.push(user_id);
        }
        let now = self.host.now_ms();
        for ps in self.s.packages.values_mut() {
            let sys = ps.is_system();
            let st = ps.users.entry(user_id).or_insert_with(PackageUserState::uninstalled);
            if sys && !st.installed && st.install_reason == INSTALL_REASON_UNKNOWN {
                st.installed = true;
                st.first_install_time = now;
                st.install_reason = INSTALL_REASON_DEVICE_SETUP;
            }
        }
        self.invalidate();
        self.write_settings();
    }

    // ---- state helpers ---------------------------------------------------------------------
    /// Drop all memoised visibility results (call after any change of packages or grants).
    pub(crate) fn invalidate(&self) {
        self.filter_memo.lock().unwrap().clear();
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Like [`Self::invalidate`] for a change that only affects who can SEE whom (implicit grants, installer name, the stopped state): the
    /// visibility memo goes, the component roster does not change.
    pub(crate) fn invalidate_visibility(&self) {
        self.filter_memo.lock().unwrap().clear();
    }

    /// A counter that changes whenever the component roster (which packages exist, their uids, their receivers/services/providers and whether
    /// they are enabled) may have changed. A reader that caches something derived from the roster (the activity manager's index of manifest
    /// broadcast receivers) compares it with the value it built the cache at; `ComponentResolver` has no such cache in Android: the broadcast
    /// queue asks the package manager again for every broadcast.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Persist `packages.json` and `packages.list` (`Settings.writeLPr`).
    pub(crate) fn write_settings(&mut self) {
        self.s.installed_fingerprint = Some(self.cfg.fingerprint.clone());
        let text = self.s.to_json().to_string_pretty();
        if let Err(e) = self.store.write(SETTINGS_FILE, &text) {
            self.warn(format!("failed to write {SETTINGS_FILE}: {e}"));
        }
        let host = &self.host;
        let list = self.s.package_list(&|uid| host.gids_for_uid(uid), &self.cfg.users);
        if let Err(e) = self.store.write(PACKAGE_LIST_FILE, &list) {
            self.warn(format!("failed to write {PACKAGE_LIST_FILE}: {e}"));
        }
    }

    /// `mPackages` iteration order: `ArrayMap` keeps keys sorted by `String.hashCode()`.
    pub(crate) fn ordered_names(&self) -> Vec<String> {
        let mut v: Vec<&String> = self.s.packages.keys().collect();
        v.sort_by(|a, b| java_string_hash(a).cmp(&java_string_hash(b)).then(a.cmp(b)));
        v.into_iter().cloned().collect()
    }

    pub(crate) fn random_code_path(&mut self, package: &str) -> String {
        loop {
            let first = format!("{}/~~{}", self.cfg.app_dir, self.rng.b64_16());
            if self.host.file_meta(&first).is_none() {
                let second = self.rng.b64_16();
                return format!("{first}/{package}-{second}");
            }
        }
    }

    /// `ApplicationInfo`-style flags stored in a `PackageSetting` for a package scanned from `partition`.
    pub(crate) fn se_info_for(&self, pkg: &ParsedPackage, privileged: bool) -> String {
        let mut s = format!("default:targetSdkVersion={}", pkg.target_sdk);
        if privileged {
            s.push_str(":privapp");
        }
        s.push_str(":complete");
        s
    }
}

/// Valid package names (`FrameworkParsingPackageUtils.validateName` with `requireSeparator`): at least two
/// dot-separated segments, each starting with a letter and made of `[A-Za-z0-9_]`.
pub fn is_valid_package_name(name: &str) -> bool {
    if name == "android" {
        return true;
    }
    let mut seg = 0;
    for part in name.split('.') {
        seg += 1;
        let mut ch = part.chars();
        match ch.next() {
            Some(c) if c.is_ascii_alphabetic() => {}
            _ => return false,
        }
        if !ch.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
    }
    seg >= 2 && name.len() <= 255
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        for ok in ["com.example", "a.b", "com.Example_1.app2"] {
            assert!(is_valid_package_name(ok), "{ok}");
        }
        for bad in ["", "com", "com..a", ".a.b", "1a.b", "a.1b", "a.b-c", "com.example.", "a b.c"] {
            assert!(!is_valid_package_name(bad), "{bad}");
        }
    }

    #[test]
    fn random_names_look_like_android() {
        let mut r = Rng(12345);
        let a = r.b64_16();
        assert_eq!(a.len(), 24);
        assert!(a.ends_with("=="));
        assert_ne!(a, r.b64_16());
    }
}
