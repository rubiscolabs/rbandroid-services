//! Boot scan of the partitions (`InitAppsHelper`, `ScanPartition`, `PackageParser` cache) and the
//! system-vs-data reconciliation (`InstallPackageHelper.scanSystemPackageLI`, "updated system app"
//! handling, pruning of packages that vanished).
//!
//! * `/system/app`, `/system/priv-app`, `/system_ext`, `/product`, `/vendor`, `/odm`, `/oem`: system
//!   packages (`FLAG_SYSTEM`; `priv-app` adds `PRIVATE_FLAG_PRIVILEGED`; the partition adds
//!   `VENDOR`/`PRODUCT`/`SYSTEM_EXT`/`ODM`/`OEM`).
//! * `/data/app`: `~~random==/pkg-random==/base.apk` (and the legacy flat `pkg-N/base.apk`).
//!
//! Parsing is expensive, so parsed packages are cached by (path, file name/size/mtime fingerprint) in the
//! store; a changed fingerprint reparses, and the whole cache is dropped when the build fingerprint
//! changes (OTA).

use crate::consts::*;
use crate::host::*;
use crate::install::{is_system_path, stored_name, RegisterCtx};
use crate::json::Json;
use crate::model::*;
use crate::pm::*;
use crate::store::Store;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const PACKAGE_CACHE_FILE: &str = "package_cache.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionKind {
    System,
    Vendor,
    Odm,
    Oem,
    Product,
    SystemExt,
    /// `/data/app`
    Data,
}

/// `ScanPartition`: a folder holding packages and the flags they get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPartition {
    pub folder: String,
    pub kind: PartitionKind,
    /// `priv-app`: `PRIVATE_FLAG_PRIVILEGED`.
    pub privileged: bool,
}

impl ScanPartition {
    pub fn new(folder: &str, kind: PartitionKind, privileged: bool) -> ScanPartition {
        ScanPartition { folder: folder.to_string(), kind, privileged }
    }
    pub fn is_system(&self) -> bool {
        self.kind != PartitionKind::Data
    }
    /// (`ApplicationInfo.flags`, `privateFlags`) the packages of this partition get.
    pub fn flags(&self) -> (u32, u32) {
        if !self.is_system() {
            return (0, 0);
        }
        let mut pf = if self.privileged { PRIVATE_FLAG_PRIVILEGED } else { 0 };
        pf |= match self.kind {
            PartitionKind::Vendor => PRIVATE_FLAG_VENDOR,
            PartitionKind::Odm => PRIVATE_FLAG_ODM,
            PartitionKind::Oem => PRIVATE_FLAG_OEM,
            PartitionKind::Product => PRIVATE_FLAG_PRODUCT,
            PartitionKind::SystemExt => PRIVATE_FLAG_SYSTEM_EXT,
            _ => 0,
        };
        (FLAG_SYSTEM, pf)
    }
}

/// `PackagePartitions.getOrderedPartitions` (scan order: system, vendor, odm, oem, product, system_ext).
pub fn default_partitions() -> Vec<ScanPartition> {
    let mut v = vec![];
    for (root, kind) in [("/system", PartitionKind::System), ("/vendor", PartitionKind::Vendor), ("/odm", PartitionKind::Odm), ("/oem", PartitionKind::Oem), ("/product", PartitionKind::Product), ("/system_ext", PartitionKind::SystemExt)] {
        v.push(ScanPartition::new(&format!("{root}/priv-app"), kind, true));
        v.push(ScanPartition::new(&format!("{root}/app"), kind, false));
    }
    v
}

#[derive(Debug, Clone)]
struct CacheEntry {
    fingerprint: String,
    pkg: Arc<ParsedPackage>,
}

/// Parsed-package cache keyed by path + file fingerprint.
#[derive(Debug, Default)]
pub struct PackageCache {
    entries: BTreeMap<String, CacheEntry>,
    dirty: bool,
    pub hits: usize,
    pub misses: usize,
    build: Option<String>,
}

impl PackageCache {
    pub fn load(store: &dyn Store) -> PackageCache {
        let mut c = PackageCache::default();
        if let Some(j) = store.read(PACKAGE_CACHE_FILE).and_then(|t| Json::parse(&t).ok()) {
            c.build = j.s("build");
            if let Some(Json::Obj(m)) = j.get("entries") {
                for (path, e) in m {
                    if let Some(p) = e.get("pkg") {
                        c.entries.insert(path.clone(), CacheEntry { fingerprint: e.str_or("fp", ""), pkg: Arc::new(ParsedPackage::from_json(p)) });
                    }
                }
            }
        }
        c
    }
    pub fn save(&mut self, store: &mut dyn Store) {
        if !self.dirty {
            return;
        }
        let entries: BTreeMap<String, Json> = self.entries.iter().map(|(k, e)| (k.clone(), Json::obj().with("fp", e.fingerprint.as_str()).with("pkg", e.pkg.to_json()))).collect();
        let j = Json::obj().with("build", self.build.clone()).with("entries", Json::Obj(entries));
        if store.write(PACKAGE_CACHE_FILE, &j.to_compact()).is_ok() {
            self.dirty = false;
        }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    fn lookup(&mut self, path: &str, fp: &str) -> Option<Arc<ParsedPackage>> {
        match self.entries.get(path) {
            Some(e) if e.fingerprint == fp => {
                self.hits += 1;
                Some(e.pkg.clone())
            }
            _ => {
                self.misses += 1;
                None
            }
        }
    }
    fn put(&mut self, path: &str, fp: String, pkg: Arc<ParsedPackage>) {
        self.entries.insert(path.to_string(), CacheEntry { fingerprint: fp, pkg });
        self.dirty = true;
    }
    fn retain_paths(&mut self, keep: &std::collections::BTreeSet<String>) {
        let before = self.entries.len();
        self.entries.retain(|k, _| keep.contains(k));
        if self.entries.len() != before {
            self.dirty = true;
        }
    }
    fn reset(&mut self, build: &str) {
        self.entries.clear();
        self.build = Some(build.to_string());
        self.dirty = true;
    }
}

/// One package found on disk.
#[derive(Debug, Clone)]
pub struct Scanned {
    pub path: String,
    pub partition: ScanPartition,
    pub mtime: i64,
    pub from_cache: bool,
    pub result: Result<Arc<ParsedPackage>, ParseError>,
}

/// Summary of a scan/boot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootReport {
    pub scanned: usize,
    pub from_cache: usize,
    pub parsed: usize,
    /// (path, code, message) of packages that failed to parse.
    pub failures: Vec<(String, i32, String)>,
    /// System packages that were not on the image anymore.
    pub removed_system: Vec<String>,
    /// Data packages whose code vanished.
    pub removed_missing: Vec<String>,
    /// System apps whose /data update was older than the (new) system version: the update was dropped.
    pub dropped_stale_updates: Vec<String>,
    /// Data apps that were signed with an incompatible key vs the system version: dropped.
    pub dropped_incompatible_updates: Vec<String>,
    pub registered: Vec<String>,
}

/// Bump when `ParsedPackage` keeps more of the manifest (2: permission / permission-group resource references).
pub const PARSED_MODEL_VERSION: u32 = 2;

impl PackageManager {
    /// `(fingerprint, newest mtime)` of a package path. The fingerprint also names the version of the parsed-package model
    /// ([`PARSED_MODEL_VERSION`]): entries cached by a build that kept less of the manifest are parsed again.
    fn path_fingerprint(&self, path: &str) -> Option<(String, i64)> {
        self.path_fingerprint_raw(path).map(|(fp, m)| (format!("{fp}#m{PARSED_MODEL_VERSION}"), m))
    }

    fn path_fingerprint_raw(&self, path: &str) -> Option<(String, i64)> {
        let meta = self.host.file_meta(path)?;
        if !meta.is_dir {
            return Some((format!("{}:{}", meta.size, meta.mtime_ms), meta.mtime_ms));
        }
        let mut fp = String::new();
        let mut max_mtime = meta.mtime_ms;
        let mut entries = self.host.list_dir(path);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for e in entries {
            if e.is_dir || !e.name.ends_with(".apk") {
                continue;
            }
            if let Some(m) = self.host.file_meta(&format!("{path}/{}", e.name)) {
                fp.push_str(&format!("{}:{}:{};", e.name, m.size, m.mtime_ms));
                max_mtime = max_mtime.max(m.mtime_ms);
            }
        }
        Some((fp, max_mtime))
    }

    /// The package directories/files under a partition folder.
    fn find_package_paths(&self, folder: &str, kind: PartitionKind) -> Vec<String> {
        let mut out = vec![];
        let mut entries = self.host.list_dir(folder);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for e in entries {
            let p = format!("{folder}/{}", e.name);
            if !e.is_dir {
                if e.name.ends_with(".apk") {
                    out.push(p);
                }
                continue;
            }
            // staging dirs of unfinished sessions are not packages
            if e.name.starts_with("vmdl") && e.name.ends_with(".tmp") {
                continue;
            }
            // `<Name>-Stub` next to a `<Name>` directory holding `*.gz`: a compressed system package. The stub is not the
            // package; its decompressed copy is scanned from another folder (`rbsvc_pm::stubs`).
            if kind != PartitionKind::Data {
                if let Some(base) = e.name.strip_suffix("-Stub") {
                    let sibling = format!("{folder}/{base}");
                    if self.host.list_dir(&sibling).iter().any(|x| !x.is_dir && x.name.ends_with(".gz")) {
                        continue;
                    }
                }
            }
            if kind == PartitionKind::Data && e.name.starts_with("~~") {
                // /data/app/~~random==/<pkg>-random==/
                let mut sub = self.host.list_dir(&p);
                sub.sort_by(|a, b| a.name.cmp(&b.name));
                for s in sub {
                    if s.is_dir {
                        out.push(format!("{p}/{}", s.name));
                    }
                }
                continue;
            }
            // a package directory is any directory with an apk inside
            if self.host.list_dir(&p).iter().any(|x| !x.is_dir && x.name.ends_with(".apk")) {
                out.push(p);
            }
        }
        out
    }

    /// Parse every package of one partition folder (cache first). Registers nothing.
    pub fn collect_partition(&mut self, part: &ScanPartition) -> Vec<Scanned> {
        let mut out = vec![];
        for path in self.find_package_paths(&part.folder, part.kind) {
            let Some((fp, mtime)) = self.path_fingerprint(&path) else { continue };
            if let Some(p) = self.cache.lookup(&path, &fp) {
                out.push(Scanned { path, partition: part.clone(), mtime, from_cache: true, result: Ok(p) });
                continue;
            }
            match self.source.parse_package(&path, ParseFlags { skip_verify: part.is_system() }) {
                Ok(pkg) => {
                    let arc = Arc::new(pkg);
                    self.cache.put(&path, fp, arc.clone());
                    out.push(Scanned { path, partition: part.clone(), mtime, from_cache: false, result: Ok(arc) });
                }
                Err(e) => out.push(Scanned { path, partition: part.clone(), mtime, from_cache: false, result: Err(e) }),
            }
        }
        out
    }

    fn ctx_for(&self, sc: &Scanned, install_users: Vec<i32>, system: bool) -> RegisterCtx {
        let (flags, pflags) = sc.partition.flags();
        let now = self.host.now_ms();
        RegisterCtx {
            code_path: sc.path.clone(),
            flags,
            private_flags: pflags,
            install_users,
            install_reason: if system { INSTALL_REASON_DEVICE_SETUP } else { INSTALL_REASON_UNKNOWN },
            install_source: None,
            now,
            update_times: false,
            file_mtime: Some(sc.mtime),
            stopped: false,
            abis: (None, None),
            abi_override: None,
            volume_uuid: None,
            system_scan: system,
            fixed_app_id: None,
            hidden_until_installed: false,
            real_name: None,
        }
    }

    /// Register one scanned package given everything known about its name.
    fn register_scanned(&mut self, sc: &Scanned, is_active_system: bool, report: &mut BootReport) {
        let Ok(arc) = &sc.result else { return };
        let mut pkg = (**arc).clone();
        pkg.package_name = stored_name(&pkg);
        let name = pkg.package_name.clone();
        // ABI of the stored setting survives a rescan unless the package changed
        let abis = self.derive_abis(&pkg, None).unwrap_or((None, None));
        let existing = self.s.packages.get(&name).cloned();
        let all = self.all_users();
        let system = sc.partition.is_system();
        // which users get it: system apps everywhere; data apps keep their persisted state
        let install_users = if system && is_active_system && existing.is_none() { all.clone() } else if existing.is_none() { vec![USER_SYSTEM] } else { vec![] };
        let mut ctx = self.ctx_for(sc, install_users, system);
        ctx.abis = abis;
        if let Some(ex) = &existing {
            // keep the persisted flags of a data app; a system package scanned as system
            if !system {
                ctx.flags = ex.flags;
                ctx.private_flags = ex.private_flags;
            }
            if system && ex.updated_system_app {
                // handled by the caller (disabled shadow)
            }
            ctx.install_source = None;
        }
        if let Err(f) = self.register_package(pkg.clone(), ctx) {
            report.failures.push((sc.path.clone(), f.code, f.message));
            return;
        }
        if let Some(ps) = self.s.packages.get_mut(&name) {
            if existing.is_none() && !system {
                // a data package that is not in settings (e.g. restored files): treated as installed for user 0
                ps.modify_user_state(USER_SYSTEM).installed = true;
            }
            if system && existing.is_none() {
                for u in all.iter() {
                    let st = ps.modify_user_state(*u);
                    st.data_exists = false;
                }
            }
        }
        pkg.package_name = name.clone();
        report.registered.push(name);
    }

    /// Scan one partition folder and register what is found, reconciled with what the database knows
    /// (`scanDirTracedLI`). For a full boot use [`PackageManager::boot`].
    pub fn scan_partition(&mut self, part: &ScanPartition) -> BootReport {
        let mut report = BootReport::default();
        let found = self.collect_partition(part);
        report.scanned = found.len();
        report.from_cache = found.iter().filter(|s| s.from_cache).count();
        report.parsed = report.scanned - report.from_cache;
        if part.is_system() {
            self.reconcile(&found, &[], &mut report, false);
        } else {
            self.reconcile(&[], &found, &mut report, false);
        }
        self.cache.save(self.store.as_mut());
        self.invalidate();
        self.write_settings();
        report
    }

    /// Scan every partition (system ones first, then the data folder), reconcile with the persisted
    /// settings, prune what disappeared, and run first-boot / post-OTA dexopt. This is the
    /// `PackageManagerService` constructor's scan phase.
    pub fn boot(&mut self, partitions: &[ScanPartition]) -> BootReport {
        let mut report = BootReport::default();
        self.load_sessions();
        if self.device_upgrading || self.first_boot {
            self.cache.reset(&self.cfg.fingerprint.clone());
        }
        let mut system: Vec<Scanned> = vec![];
        for p in partitions.iter().filter(|p| p.is_system()) {
            system.extend(self.collect_partition(p));
        }
        // Rubisco policy (docs/GOOGLE.md): packages of the image that another package replaces are not run at all
        let mut skipped_paths = vec![]; // stay in the parsed-package cache (parsing the image's Play services takes seconds)
        if !self.cfg.system_policy.skip.is_empty() {
            let skip = self.cfg.system_policy.skip.clone();
            let keep = self.cfg.system_policy.replacements.clone();
            system.retain(|s| {
                let skipped = s.result.as_ref().is_ok_and(|p| skip.contains(&stored_name(p))) && !keep.iter().any(|k| s.partition.folder == *k);
                if skipped {
                    skipped_paths.push(s.path.clone());
                }
                !skipped
            });
        }
        let data_part = ScanPartition::new(&self.cfg.app_dir.clone(), PartitionKind::Data, false);
        let data = self.collect_partition(&data_part);
        report.scanned = system.len() + data.len();
        report.from_cache = system.iter().chain(data.iter()).filter(|s| s.from_cache).count();
        report.parsed = report.scanned - report.from_cache;
        self.cleanup_staging_dirs();
        self.reconcile(&system, &data, &mut report, true);
        // drop cache entries for files that are gone
        let keep: std::collections::BTreeSet<String> = system.iter().chain(data.iter()).map(|s| s.path.clone()).chain(skipped_paths).collect();
        self.cache.retain_paths(&keep);
        self.cache.save(self.store.as_mut());
        self.apply_system_policy();
        // data directories for packages that have none yet (first boot / new user)
        self.prepare_app_data_after_boot();
        // first-boot / post-OTA dexopt
        if self.first_boot || self.device_upgrading {
            let reason = if self.first_boot { "first-boot" } else { "boot-after-ota" };
            let names: Vec<String> = self.s.packages.keys().cloned().collect();
            for n in names {
                let Some(ps) = self.s.packages.get(&n) else { continue };
                let Some(pkg) = ps.pkg.clone() else { continue };
                if !pkg.application.has_code || !ps.user_state(USER_SYSTEM).installed {
                    continue;
                }
                let isa = crate::infogen::instruction_set_for_abi(ps.primary_cpu_abi.as_deref().or(self.cfg.cpu_abis.first().map(|s| s.as_str())).unwrap_or("arm64-v8a")).to_string();
                let req = DexoptRequest { package: n.clone(), uid: make_uid(USER_SYSTEM, ps.app_id), target_sdk: pkg.target_sdk, code_paths: pkg.apks.iter().map(|a| a.path.clone()).collect(), isa, compiler_filter: "verify".into(), reason: reason.into() };
                if let Err(e) = self.host.dexopt(&req) {
                    self.warn(format!("dexopt of {n} failed at boot: {}", e.message));
                }
            }
        }
        self.system_ready = true;
        self.invalidate();
        self.write_settings();
        report
    }

    /// Delete `vmdl*.tmp` staging directories that no live session owns (`cleanStageDirs`).
    pub(crate) fn cleanup_staging_dirs(&mut self) {
        let dir = self.cfg.app_dir.clone();
        let live: Vec<String> = self.installer.live_stage_dirs();
        for e in self.host.list_dir(&dir) {
            if e.is_dir && e.name.starts_with("vmdl") && e.name.ends_with(".tmp") {
                let p = format!("{dir}/{}", e.name);
                if !live.contains(&p) {
                    let _ = self.host.remove_all(&p);
                }
            }
        }
    }

    /// Rubisco policy: `uninstall` packages are not installed for any user, `reinstate` ones are (an earlier boot of another mode may have
    /// uninstalled them; the choice is persisted with the package settings). Only system packages are touched.
    fn apply_system_policy(&mut self) {
        let users = self.all_users();
        let pol = self.cfg.system_policy.clone();
        for (names, installed) in [(&pol.uninstall, false), (&pol.reinstate, true)] {
            for n in names {
                let Some(ps) = self.s.packages.get_mut(n) else { continue };
                if !ps.is_system() {
                    continue;
                }
                for u in &users {
                    let st = ps.modify_user_state(*u);
                    if st.installed != installed {
                        st.installed = installed;
                        if !installed {
                            st.data_exists = false;
                        }
                    }
                }
            }
        }
    }

    fn prepare_app_data_after_boot(&mut self) {
        let users = self.all_users();
        let names: Vec<String> = self.s.packages.keys().cloned().collect();
        for n in names {
            for u in &users {
                let (need, req) = {
                    let ps = &self.s.packages[&n];
                    let st = ps.user_state(*u);
                    (ps.pkg.is_some() && st.installed && !st.data_exists, CreateAppDataRequest { package: n.clone(), user_id: *u, flags: 3, app_id: ps.app_id, se_info: ps.se_info.clone(), target_sdk: ps.target_sdk_version, volume_uuid: ps.volume_uuid.clone() })
                };
                if need && self.host.create_app_data(&req).is_ok() {
                    self.s.packages.get_mut(&n).unwrap().modify_user_state(*u).data_exists = true;
                }
            }
        }
    }

    /// Decide, per package name, which scanned copy is active (see module docs), then prune the database.
    fn reconcile(&mut self, system: &[Scanned], data: &[Scanned], report: &mut BootReport, prune: bool) {
        for s in system.iter().chain(data.iter()) {
            if let Err(e) = &s.result {
                report.failures.push((s.path.clone(), e.code, e.message.clone()));
                // Android deletes invalid *data* packages (not system ones)
                if !s.partition.is_system() && e.code != INSTALL_PARSE_FAILED_SKIPPED {
                    let _ = self.host.remove_all(&s.path);
                }
            }
        }
        let by_name = |list: &[Scanned]| -> BTreeMap<String, Vec<Scanned>> {
            let mut m: BTreeMap<String, Vec<Scanned>> = BTreeMap::new();
            for s in list {
                if let Ok(p) = &s.result {
                    m.entry(stored_name(p)).or_default().push(s.clone());
                }
            }
            m
        };
        let sys = by_name(system);
        let dat = by_name(data);
        let mut names: Vec<String> = sys.keys().chain(dat.keys()).cloned().collect();
        names.sort();
        names.dedup();
        for name in &names {
            // the highest version wins among duplicates in the same class (system: later partition wins on tie)
            let pick = |v: Option<&Vec<Scanned>>| -> Option<Scanned> {
                v.and_then(|v| {
                    let mut best: Option<&Scanned> = None;
                    for s in v {
                        let ver = s.result.as_ref().map(|p| p.version_code).unwrap_or(0);
                        if best.is_none_or(|b| ver >= b.result.as_ref().map(|p| p.version_code).unwrap_or(0)) {
                            best = Some(s);
                        }
                    }
                    best.cloned()
                })
            };
            let s_sys = pick(sys.get(name));
            let s_dat = pick(dat.get(name));
            let existing = self.s.packages.get(name).cloned();
            match (s_sys, s_dat) {
                (Some(sc), None) => {
                    // system only: if a previous data update vanished, revert to the system version
                    if let Some(ex) = &existing {
                        if ex.updated_system_app || self.s.disabled_sys_packages.contains_key(name) {
                            self.s.disabled_sys_packages.remove(name);
                            if let Some(p) = self.s.packages.get_mut(name) {
                                p.updated_system_app = false;
                            }
                            report.dropped_stale_updates.push(name.clone());
                        }
                    }
                    self.register_scanned(&sc, true, report);
                }
                (None, Some(sc)) => {
                    // data only. An updated system app whose system version was removed from the image stays
                    // as a regular app.
                    if let Some(ex) = &existing {
                        if ex.is_system() {
                            let flags = ex.flags & !FLAG_SYSTEM;
                            let su = ex.shared_user.clone();
                            let p = self.s.packages.get_mut(name).unwrap();
                            p.flags = flags;
                            p.private_flags = 0;
                            p.updated_system_app = false;
                            self.s.disabled_sys_packages.remove(name);
                            if let Some(su) = su {
                                if let Some(s) = self.s.shared_users.get_mut(&su) {
                                    s.disabled_packages.remove(name);
                                }
                            }
                        }
                    }
                    self.register_scanned(&sc, false, report);
                }
                (Some(sys_sc), Some(dat_sc)) => {
                    let sys_pkg = sys_sc.result.as_ref().unwrap().clone();
                    let dat_pkg = dat_sc.result.as_ref().unwrap().clone();
                    let compatible = dat_pkg.signing.check_capability(&sys_pkg.signing, crate::signing::cap::INSTALLED_DATA) || sys_pkg.signing.check_capability(&dat_pkg.signing, crate::signing::cap::ROLLBACK) || sys_pkg.signing.is_unknown();
                    if dat_pkg.version_code >= sys_pkg.version_code && compatible {
                        // the update wins; the system version becomes the shadow
                        self.register_scanned(&sys_sc, true, report);
                        let shadow = self.s.packages.get(name).cloned();
                        if let Some(mut sh) = shadow {
                            sh.updated_system_app = false;
                            if let Some(su) = &sh.shared_user {
                                if let Some(s) = self.s.shared_users.get_mut(su) {
                                    s.disabled_packages.insert(name.clone());
                                }
                            }
                            self.s.disabled_sys_packages.insert(name.clone(), sh);
                        }
                        // now the data copy is the active package, flagged as an updated system app
                        let (flags, pflags) = sys_sc.partition.flags();
                        let mut ctx = self.ctx_for(&dat_sc, vec![], true);
                        ctx.flags = flags;
                        ctx.private_flags = pflags;
                        ctx.system_scan = true;
                        ctx.abis = self.derive_abis(&dat_pkg, None).unwrap_or((None, None));
                        match self.register_package((*dat_pkg).clone(), ctx) {
                            Ok(()) => {
                                self.s.packages.get_mut(name).unwrap().updated_system_app = true;
                                report.registered.push(name.clone());
                            }
                            Err(f) => report.failures.push((dat_sc.path.clone(), f.code, f.message)),
                        }
                    } else {
                        // the system image is newer (OTA) or the update is signed with another key: drop the update
                        if !compatible {
                            report.dropped_incompatible_updates.push(name.clone());
                        } else {
                            report.dropped_stale_updates.push(name.clone());
                        }
                        let _ = self.host.remove_all(&dat_sc.path);
                        self.s.disabled_sys_packages.remove(name);
                        if let Some(p) = self.s.packages.get_mut(name) {
                            p.updated_system_app = false;
                        }
                        self.register_scanned(&sys_sc, true, report);
                    }
                }
                (None, None) => {}
            }
        }
        if prune {
            self.prune_vanished(&names, report);
        }
    }

    /// Packages in the database whose code was not found (`Settings` entries without a scanned package).
    fn prune_vanished(&mut self, scanned: &[String], report: &mut BootReport) {
        let all = self.all_users();
        let names: Vec<String> = self.s.packages.keys().cloned().collect();
        for n in names {
            if scanned.contains(&n) {
                continue;
            }
            let ps = self.s.packages[&n].clone();
            let kept_data = ps.pkg.is_none() && all.iter().any(|u| ps.user_state(*u).data_exists && !ps.user_state(*u).installed);
            if kept_data {
                continue; // uninstalled with DELETE_KEEP_DATA: the setting survives without code
            }
            let installed_somewhere = all.iter().any(|u| ps.user_state(*u).installed);
            if ps.is_system() {
                report.removed_system.push(n.clone());
            } else if installed_somewhere || ps.pkg.is_some() {
                report.removed_missing.push(n.clone());
            }
            if ps.is_system() || installed_somewhere || ps.pkg.is_some() {
                for u in &all {
                    if ps.user_state(*u).data_exists || ps.user_state(*u).installed {
                        let _ = self.host.destroy_app_data(&n, *u, 3);
                    }
                }
                self.host.remove_permissions(&n, ps.app_id, &all);
            }
            self.s.disabled_sys_packages.remove(&n);
            self.s.remove_package(&n);
        }
        // shadows whose package is not even in packages anymore
        let shadows: Vec<String> = self.s.disabled_sys_packages.keys().cloned().collect();
        for n in shadows {
            if !self.s.packages.contains_key(&n) && !scanned.contains(&n) {
                self.s.disabled_sys_packages.remove(&n);
            }
        }
        let _ = is_system_path("");
    }
}
