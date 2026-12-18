//! Test support, public so the binder adapter's own tests (and `tests/`) can reuse it: a
//! [`PkgBuilder`] for synthetic manifests, an in-memory file system shared by a recording [`Host`] and a
//! [`PackageSource`], failure injection, and the recorded [`Effect`] log.

use crate::consts::*;
use crate::host::*;
use crate::intent::{ComponentName, Intent, IntentFilter};
use crate::model::*;
use crate::signing::SigningDetails;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------------------
// Builder

/// Builds `ParsedPackage`s the way the manifest parser would produce them.
#[derive(Clone)]
pub struct PkgBuilder {
    p: ParsedPackage,
    size: u64,
}

impl PkgBuilder {
    pub fn new(name: &str) -> PkgBuilder {
        let mut p = ParsedPackage::new(name);
        p.signing = SigningDetails::single(b"default-cert");
        p.apks.push(ApkLite { path: String::new(), package_name: name.to_string(), version_code: 1, min_sdk: 1, target_sdk: 36, install_location: INSTALL_LOCATION_AUTO, signing: p.signing.clone(), ..Default::default() });
        PkgBuilder { p, size: 1_000_000 }
    }
    pub fn version(mut self, v: i64) -> Self {
        self.p.version_code = v;
        self.p.apks[0].version_code = v;
        self
    }
    pub fn version_name(mut self, v: &str) -> Self {
        self.p.version_name = Some(v.to_string());
        self
    }
    pub fn revision(mut self, r: i32) -> Self {
        self.p.base_revision_code = r;
        self.p.apks[0].revision_code = r;
        self
    }
    pub fn min_sdk(mut self, v: i32) -> Self {
        self.p.min_sdk = v;
        self.p.apks[0].min_sdk = v;
        self
    }
    pub fn target_sdk(mut self, v: i32) -> Self {
        self.p.target_sdk = v;
        self.p.apks[0].target_sdk = v;
        self
    }
    pub fn shared_user(mut self, s: &str) -> Self {
        self.p.shared_user_id = Some(s.to_string());
        self
    }
    pub fn shared_user_max_sdk(mut self, v: i32) -> Self {
        self.p.shared_user_max_sdk_version = Some(v);
        self
    }
    pub fn signed_by(mut self, cert: &[u8]) -> Self {
        self.p.signing = SigningDetails::single(cert);
        self.p.apks[0].signing = self.p.signing.clone();
        self
    }
    pub fn signing(mut self, s: SigningDetails) -> Self {
        self.p.signing = s.clone();
        self.p.apks[0].signing = s;
        self
    }
    pub fn unsigned(mut self) -> Self {
        self.p.signing = SigningDetails::unknown();
        self.p.apks[0].signing = SigningDetails::unknown();
        self
    }
    pub fn debuggable(mut self) -> Self {
        self.p.application.debuggable = true;
        self.p.apks[0].debuggable = true;
        self
    }
    pub fn test_only(mut self) -> Self {
        self.p.application.test_only = true;
        self
    }
    pub fn persistent(mut self) -> Self {
        self.p.application.persistent = true;
        self
    }
    pub fn app_enabled(mut self, e: bool) -> Self {
        self.p.application.enabled = e;
        self
    }
    pub fn application_class(mut self, c: &str) -> Self {
        self.p.application.class_name = Some(c.to_string());
        self
    }
    pub fn app_meta(mut self, k: &str, v: &str) -> Self {
        self.p.application.meta_data.push(MetaData::new(k, v));
        self
    }
    pub fn extract_native_libs(mut self, e: bool) -> Self {
        self.p.application.extract_native_libs = e;
        self
    }
    pub fn force_queryable(mut self) -> Self {
        self.p.force_queryable = true;
        self
    }
    pub fn size(mut self, s: u64) -> Self {
        self.size = s;
        self
    }
    pub fn install_location(mut self, l: i32) -> Self {
        self.p.install_location = l;
        self.p.apks[0].install_location = l;
        self
    }
    pub fn activity(mut self, name: &str, exported: bool, filters: &[IntentFilter]) -> Self {
        let mut a = Activity::new(name);
        a.c.exported = exported;
        a.c.intent_filters = filters.to_vec();
        self.p.activities.push(a);
        self
    }
    pub fn activity_with(mut self, a: Activity) -> Self {
        self.p.activities.push(a);
        self
    }
    /// A `MAIN`/`LAUNCHER` activity (exported).
    pub fn launcher_activity(self, name: &str) -> Self {
        self.activity(name, true, &[IntentFilter::new().action(ACTION_MAIN).category(CATEGORY_LAUNCHER)])
    }
    /// A `MAIN`/`HOME`/`DEFAULT` activity: a launcher.
    pub fn home_activity(self, name: &str, priority: i32) -> Self {
        self.activity(name, true, &[IntentFilter::new().action(ACTION_MAIN).category(CATEGORY_HOME).category(CATEGORY_DEFAULT).priority(priority)])
    }
    pub fn receiver(mut self, name: &str, exported: bool, filters: &[IntentFilter]) -> Self {
        let mut a = Activity::new(name);
        a.c.exported = exported;
        a.c.intent_filters = filters.to_vec();
        self.p.receivers.push(a);
        self
    }
    pub fn service(mut self, name: &str, exported: bool, filters: &[IntentFilter]) -> Self {
        let mut s = Service::new(name);
        s.c.exported = exported;
        s.c.intent_filters = filters.to_vec();
        self.p.services.push(s);
        self
    }
    pub fn provider(mut self, name: &str, authorities: &str, exported: bool) -> Self {
        let mut s = Provider::new(name, authorities);
        s.c.exported = exported;
        self.p.providers.push(s);
        self
    }
    /// Mutate the last added component (any kind) generically through a closure on `Component`.
    pub fn tweak_component(mut self, name: &str, f: impl Fn(&mut Component)) -> Self {
        for a in self.p.activities.iter_mut().chain(self.p.receivers.iter_mut()) {
            if a.c.name == name {
                f(&mut a.c);
            }
        }
        for a in self.p.services.iter_mut() {
            if a.c.name == name {
                f(&mut a.c);
            }
        }
        for a in self.p.providers.iter_mut() {
            if a.c.name == name {
                f(&mut a.c);
            }
        }
        self
    }
    pub fn uses_permission(mut self, p: &str) -> Self {
        self.p.uses_permissions.push(UsesPermission { name: p.to_string(), max_sdk_version: None, flags: 0 });
        self
    }
    pub fn permission(mut self, name: &str, protection_level: i32) -> Self {
        self.p.permissions.push(Permission { name: name.to_string(), protection_level, group: None, flags: 0, label_res: 0, res: Default::default() });
        self
    }
    pub fn permission_group(mut self, name: &str) -> Self {
        self.p.permission_groups.push(PermissionGroup { name: name.to_string(), priority: 0, flags: 0, label_res: 0, res: Default::default() });
        self
    }
    pub fn queries_package(mut self, p: &str) -> Self {
        self.p.queries_packages.push(p.to_string());
        self
    }
    pub fn queries_intent(mut self, f: Intent) -> Self {
        self.p.queries_intents.push(f);
        self
    }
    pub fn queries_provider(mut self, a: &str) -> Self {
        self.p.queries_providers.push(a.to_string());
        self
    }
    pub fn query_all_packages(self) -> Self {
        self.uses_permission("android.permission.QUERY_ALL_PACKAGES")
    }
    pub fn protected_broadcast(mut self, a: &str) -> Self {
        self.p.protected_broadcasts.push(a.to_string());
        self
    }
    pub fn native_lib(mut self, abi: &str, name: &str) -> Self {
        self.p.native_libs.push(NativeLibEntry { abi: abi.to_string(), name: name.to_string(), size: 1000, stored: false });
        self
    }
    pub fn uses_library(mut self, name: &str, required: bool) -> Self {
        if required {
            self.p.uses_libraries.push(name.to_string());
        } else {
            self.p.uses_optional_libraries.push(name.to_string());
        }
        self
    }
    pub fn declares_library(mut self, name: &str, kind: i32, version: i64) -> Self {
        self.p.declared_libraries.push(DeclaredLibrary { name: name.to_string(), kind, version });
        self
    }
    pub fn uses_static_library(mut self, name: &str, version: i64) -> Self {
        self.p.uses_static_libraries.push(UsesLibrary { name: name.to_string(), required: true, version, cert_digests: vec![] });
        self
    }
    pub fn uses_feature(mut self, name: &str, required: bool) -> Self {
        self.p.uses_features.push(UsesFeature { name: Some(name.to_string()), gl_es_version: 0, required });
        self
    }
    pub fn instrumentation(mut self, name: &str, target: &str) -> Self {
        self.p.instrumentations.push(Instrumentation { name: name.to_string(), target_package: target.to_string(), target_processes: None, handle_profiling: false, functional_test: false });
        self
    }
    pub fn original_package(mut self, name: &str) -> Self {
        self.p.original_packages.push(name.to_string());
        self
    }
    pub fn build(mut self) -> ParsedPackage {
        self.p.apks[0].size = self.size;
        self.p.total_size = self.size;
        self.p
    }
}

/// A split APK of `base` (`configForSplit` / feature split).
pub struct SplitBuilder {
    lite: ApkLite,
}

impl SplitBuilder {
    pub fn config(base: &ParsedPackage, split_name: &str, config_for: Option<&str>) -> SplitBuilder {
        let b = &base.apks[0];
        SplitBuilder {
            lite: ApkLite {
                path: String::new(),
                package_name: base.package_name.clone(),
                split_name: Some(split_name.to_string()),
                config_for_split: config_for.map(|s| s.to_string()),
                is_feature_split: false,
                uses_split_name: None,
                is_split_required: false,
                version_code: base.version_code,
                revision_code: 0,
                install_location: b.install_location,
                min_sdk: base.min_sdk,
                target_sdk: base.target_sdk,
                signing: base.signing.clone(),
                debuggable: base.application.debuggable,
                size: 100_000,
                class_loader_name: None,
                split_types: vec![],
                required_split_types: vec![],
                has_code: true,
            },
        }
    }
    pub fn feature(base: &ParsedPackage, split_name: &str, uses_split: Option<&str>) -> SplitBuilder {
        let mut s = SplitBuilder::config(base, split_name, None);
        s.lite.is_feature_split = true;
        s.lite.uses_split_name = uses_split.map(|s| s.to_string());
        s
    }
    pub fn version(mut self, v: i64) -> Self {
        self.lite.version_code = v;
        self
    }
    pub fn signed_by(mut self, cert: &[u8]) -> Self {
        self.lite.signing = SigningDetails::single(cert);
        self
    }
    pub fn package(mut self, name: &str) -> Self {
        self.lite.package_name = name.to_string();
        self
    }
    pub fn revision(mut self, r: i32) -> Self {
        self.lite.revision_code = r;
        self
    }
    /// `android:splitTypes` of this split (`base__abi`).
    pub fn split_types(mut self, t: &[&str]) -> Self {
        self.lite.split_types = t.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn no_code(mut self) -> Self {
        self.lite.has_code = false;
        self
    }
    pub fn build(self) -> ApkLite {
        self.lite
    }
}

// ---------------------------------------------------------------------------------------------------
// In-memory file system shared by the recording host and the fake source.

#[derive(Clone, Debug)]
pub struct FakeFile {
    pub size: u64,
    pub mtime: i64,
    /// For APK files: what the parser would find in them.
    pub apk: Option<Arc<FakeApk>>,
}

#[derive(Debug)]
pub struct FakeApk {
    /// Base APK: the whole package. Split: None.
    pub pkg: Option<ParsedPackage>,
    pub lite: ApkLite,
}

/// Shared handle on the fake file system.
#[derive(Clone, Default)]
pub struct FakeFs {
    pub files: Arc<Mutex<BTreeMap<String, FakeFile>>>,
}

fn norm(p: &str) -> String {
    let mut s = p.to_string();
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

impl FakeFs {
    pub fn new() -> FakeFs {
        FakeFs::default()
    }
    pub fn put_file(&self, path: &str, size: u64, mtime: i64) {
        self.files.lock().unwrap().insert(norm(path), FakeFile { size, mtime, apk: None });
    }
    /// Put a base APK holding `pkg` at `path`.
    pub fn put_apk(&self, path: &str, pkg: &ParsedPackage, mtime: i64) {
        let mut p = pkg.clone();
        if p.apks.is_empty() {
            p.apks.push(ApkLite { package_name: p.package_name.clone(), version_code: p.version_code, ..Default::default() });
        }
        let lite = p.apks[0].clone();
        let size = lite.size.max(1);
        self.files.lock().unwrap().insert(norm(path), FakeFile { size, mtime, apk: Some(Arc::new(FakeApk { pkg: Some(p), lite })) });
    }
    pub fn put_split(&self, path: &str, lite: &ApkLite, mtime: i64) {
        self.files.lock().unwrap().insert(norm(path), FakeFile { size: lite.size.max(1), mtime, apk: Some(Arc::new(FakeApk { pkg: None, lite: lite.clone() })) });
    }
    /// Install `pkg` as a directory cluster `<dir>/base.apk`.
    pub fn put_package_dir(&self, dir: &str, pkg: &ParsedPackage, mtime: i64) {
        self.put_apk(&format!("{}/base.apk", norm(dir)), pkg, mtime);
    }
    pub fn exists(&self, path: &str) -> bool {
        let p = norm(path);
        let files = self.files.lock().unwrap();
        files.contains_key(&p) || files.keys().any(|k| k.starts_with(&format!("{p}/")))
    }
    pub fn paths_under(&self, dir: &str) -> Vec<String> {
        let d = format!("{}/", norm(dir));
        self.files.lock().unwrap().keys().filter(|k| k.starts_with(&d)).cloned().collect()
    }
    pub fn remove_tree(&self, path: &str) {
        let p = norm(path);
        let d = format!("{p}/");
        self.files.lock().unwrap().retain(|k, _| k != &p && !k.starts_with(&d));
    }
}

// ---------------------------------------------------------------------------------------------------
// Source

/// `PackageSource` over the fake file system: a path that is an APK file parses to its package; a
/// directory parses to the cluster (`base.apk` + `split_*.apk`) found under it.
#[derive(Clone)]
pub struct FakeSource {
    pub fs: FakeFs,
    pub parse_log: Arc<Mutex<Vec<String>>>,
    pub fail: Arc<Mutex<BTreeMap<String, ParseError>>>,
}

impl FakeSource {
    pub fn new(fs: FakeFs) -> FakeSource {
        FakeSource { fs, parse_log: Arc::default(), fail: Arc::default() }
    }
    pub fn parse_count(&self) -> usize {
        self.parse_log.lock().unwrap().len()
    }
}

impl PackageSource for FakeSource {
    fn parse_lite(&mut self, path: &str, _flags: ParseFlags) -> Result<ApkLite, ParseError> {
        let files = self.fs.files.lock().unwrap();
        let f = files.get(&norm(path)).ok_or_else(|| ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, &format!("no such apk {path}")))?;
        let apk = f.apk.as_ref().ok_or_else(|| ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, "not an apk"))?;
        let mut l = apk.lite.clone();
        l.path = norm(path);
        Ok(l)
    }

    fn parse_package(&mut self, path: &str, _flags: ParseFlags) -> Result<ParsedPackage, ParseError> {
        self.parse_log.lock().unwrap().push(path.to_string());
        if let Some(e) = self.fail.lock().unwrap().get(path) {
            return Err(e.clone());
        }
        let path = norm(path);
        let files = self.fs.files.lock().unwrap();
        // collect (path, apk) for the apks of this package
        let mut found: Vec<(String, Arc<FakeApk>)> = vec![];
        if let Some(f) = files.get(&path) {
            if let Some(a) = &f.apk {
                found.push((path.clone(), a.clone()));
            }
        } else {
            let d = format!("{path}/");
            for (k, f) in files.iter() {
                if let (Some(rest), Some(a)) = (k.strip_prefix(&d), &f.apk) {
                    if !rest.contains('/') && rest.ends_with(".apk") {
                        found.push((k.clone(), a.clone()));
                    }
                }
            }
        }
        if found.is_empty() {
            return Err(ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, &format!("no apks found in {path}")));
        }
        let base = found.iter().find(|(_, a)| a.pkg.is_some()).ok_or_else(|| ParseError::new(INSTALL_PARSE_FAILED_MANIFEST_MALFORMED, "split APKs without a base"))?;
        let mut pkg = base.1.pkg.clone().unwrap();
        let mut base_lite = base.1.lite.clone();
        base_lite.path = base.0.clone();
        let mut apks = vec![base_lite];
        let mut splits: Vec<ApkLite> = vec![];
        for (k, a) in &found {
            if a.pkg.is_none() {
                let mut l = a.lite.clone();
                l.path = k.clone();
                splits.push(l);
            }
        }
        splits.sort_by(|a, b| a.path.cmp(&b.path));
        apks.extend(splits);
        pkg.total_size = apks.iter().map(|a| a.size).sum();
        pkg.apks = apks;
        Ok(pkg)
    }
}

// ---------------------------------------------------------------------------------------------------
// Host

/// One recorded call of the [`Host`].
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Mkdirs(String),
    CopyFile { from: String, to: String },
    Rename { from: String, to: String },
    RemoveAll(String),
    CreateAppData(CreateAppDataRequest),
    DestroyAppData { package: String, user_id: i32, flags: i32 },
    ClearAppData { package: String, user_id: i32, cache_only: bool },
    ExtractNativeLibs(ExtractLibsRequest),
    Dexopt(DexoptRequest),
    GrantPermissions(GrantPermissionsRequest),
    RemovePermissions { package: String, app_id: i32, user_ids: Vec<i32> },
    Broadcast(Broadcast),
    KillApp { package: String, uid: i32, user_id: i32, reason: String },
    SendStatus(IntentSenderId, StatusIntent),
    RequestUserConfirmation(ConfirmationRequest),
    Session(SessionEvent),
}

#[derive(Default)]
pub struct HostState {
    pub effects: Vec<Effect>,
    pub now: i64,
    pub features: Vec<FeatureInfo>,
    pub gids: BTreeMap<i32, Vec<i32>>,
    /// uid -> permissions held (for `check_uid_permission`)
    pub uid_permissions: BTreeMap<i32, Vec<String>>,
    /// package -> granted permissions
    pub granted: BTreeMap<String, Vec<String>>,
    pub roles: BTreeMap<String, Vec<String>>,
    /// Fail the next call of this operation ("copy", "dexopt", "extract", "createdata", "mkdirs",
    /// "rename") with the given error; the entry is consumed.
    pub fail_next: BTreeMap<String, HostError>,
}

/// A [`Host`] that records every call and runs file operations on a [`FakeFs`].
#[derive(Clone)]
pub struct RecordingHost {
    pub state: Arc<Mutex<HostState>>,
    pub fs: FakeFs,
}

impl RecordingHost {
    pub fn new(fs: FakeFs) -> RecordingHost {
        let st = HostState { now: 1_000_000, ..Default::default() };
        RecordingHost { state: Arc::new(Mutex::new(st)), fs }
    }
    pub fn effects(&self) -> Vec<Effect> {
        self.state.lock().unwrap().effects.clone()
    }
    pub fn take_effects(&self) -> Vec<Effect> {
        std::mem::take(&mut self.state.lock().unwrap().effects)
    }
    pub fn clear(&self) {
        self.state.lock().unwrap().effects.clear();
    }
    pub fn set_now(&self, t: i64) {
        self.state.lock().unwrap().now = t;
    }
    pub fn advance(&self, ms: i64) {
        self.state.lock().unwrap().now += ms;
    }
    pub fn set_role(&self, role: &str, holders: &[&str]) {
        self.state.lock().unwrap().roles.insert(role.to_string(), holders.iter().map(|s| s.to_string()).collect());
    }
    pub fn set_features(&self, f: &[(&str, i32)]) {
        self.state.lock().unwrap().features = f.iter().map(|(n, v)| FeatureInfo { name: Some(n.to_string()), version: *v, gl_es_version: 0 }).collect();
    }
    /// The nameless `reqGlEsVersion` entry the platform adds to `getSystemAvailableFeatures` (put FIRST here on purpose: the package manager must move it last).
    pub fn set_features_with_gl_entry_first(&self, f: &[(&str, i32)], gl_es_version: u32) {
        let mut v = vec![FeatureInfo { name: None, version: 0, gl_es_version }];
        v.extend(f.iter().map(|(n, ver)| FeatureInfo { name: Some(n.to_string()), version: *ver, gl_es_version: 0 }));
        self.state.lock().unwrap().features = v;
    }
    pub fn grant_uid_permission(&self, uid: i32, perm: &str) {
        self.state.lock().unwrap().uid_permissions.entry(uid).or_default().push(perm.to_string());
    }
    pub fn set_granted(&self, package: &str, perms: &[&str]) {
        self.state.lock().unwrap().granted.insert(package.to_string(), perms.iter().map(|s| s.to_string()).collect());
    }
    pub fn fail_next(&self, op: &str, code: i32, msg: &str) {
        self.state.lock().unwrap().fail_next.insert(op.to_string(), HostError::new(code, msg));
    }
    pub fn broadcasts(&self) -> Vec<Broadcast> {
        self.effects().into_iter().filter_map(|e| if let Effect::Broadcast(b) = e { Some(b) } else { None }).collect()
    }
    pub fn broadcast_actions(&self) -> Vec<String> {
        self.broadcasts().into_iter().map(|b| b.action).collect()
    }
    pub fn statuses(&self) -> Vec<(IntentSenderId, StatusIntent)> {
        self.effects().into_iter().filter_map(|e| if let Effect::SendStatus(s, i) = e { Some((s, i)) } else { None }).collect()
    }
    pub fn dexopts(&self) -> Vec<DexoptRequest> {
        self.effects().into_iter().filter_map(|e| if let Effect::Dexopt(d) = e { Some(d) } else { None }).collect()
    }
    pub fn kills(&self) -> Vec<(String, i32)> {
        self.effects().into_iter().filter_map(|e| if let Effect::KillApp { package, uid, .. } = e { Some((package, uid)) } else { None }).collect()
    }
    fn record(&self, e: Effect) {
        self.state.lock().unwrap().effects.push(e);
    }
    fn check_fail(&self, op: &str) -> HostResult {
        match self.state.lock().unwrap().fail_next.remove(op) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl RoleSource for RecordingHost {
    fn role_holders(&self, role: &str, _user_id: i32) -> Vec<String> {
        self.state.lock().unwrap().roles.get(role).cloned().unwrap_or_default()
    }
}

impl Host for RecordingHost {
    fn now_ms(&self) -> i64 {
        self.state.lock().unwrap().now
    }
    fn system_features(&self) -> Vec<FeatureInfo> {
        self.state.lock().unwrap().features.clone()
    }
    fn gids_for_uid(&self, uid: i32) -> Vec<i32> {
        self.state.lock().unwrap().gids.get(&uid).cloned().unwrap_or_default()
    }
    fn granted_permissions(&self, package: &str, _user_id: i32) -> Vec<String> {
        self.state.lock().unwrap().granted.get(package).cloned().unwrap_or_default()
    }
    fn check_uid_permission(&self, uid: i32, permission: &str) -> bool {
        self.state.lock().unwrap().uid_permissions.get(&uid).is_some_and(|v| v.iter().any(|p| p == permission))
    }
    fn file_meta(&self, path: &str) -> Option<FileMeta> {
        let p = norm(path);
        let files = self.fs.files.lock().unwrap();
        if let Some(f) = files.get(&p) {
            return Some(FileMeta { size: f.size, mtime_ms: f.mtime, is_dir: false });
        }
        let d = format!("{p}/");
        if files.keys().any(|k| k.starts_with(&d)) {
            return Some(FileMeta { size: 0, mtime_ms: 0, is_dir: true });
        }
        None
    }
    fn list_dir(&self, path: &str) -> Vec<DirEntry> {
        let d = format!("{}/", norm(path));
        let files = self.fs.files.lock().unwrap();
        let mut out: BTreeMap<String, bool> = BTreeMap::new();
        for k in files.keys() {
            if let Some(rest) = k.strip_prefix(&d) {
                match rest.split_once('/') {
                    Some((dir, _)) => {
                        out.insert(dir.to_string(), true);
                    }
                    None => {
                        out.insert(rest.to_string(), false);
                    }
                }
            }
        }
        out.into_iter().map(|(name, is_dir)| DirEntry { name, is_dir }).collect()
    }
    fn mkdirs(&mut self, path: &str) -> HostResult {
        self.record(Effect::Mkdirs(path.to_string()));
        self.check_fail("mkdirs")
    }
    fn copy_file(&mut self, from: &str, to: &str) -> HostResult {
        self.record(Effect::CopyFile { from: from.to_string(), to: to.to_string() });
        self.check_fail("copy")?;
        let mut files = self.fs.files.lock().unwrap();
        let f = files.get(&norm(from)).cloned().ok_or_else(|| HostError::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, "copy source missing"))?;
        files.insert(norm(to), f);
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str) -> HostResult {
        self.record(Effect::Rename { from: from.to_string(), to: to.to_string() });
        self.check_fail("rename")?;
        let (f, t) = (norm(from), norm(to));
        let mut files = self.fs.files.lock().unwrap();
        let moved: Vec<(String, FakeFile)> = files.iter().filter(|(k, _)| **k == f || k.starts_with(&format!("{f}/"))).map(|(k, v)| (k.clone(), v.clone())).collect();
        if moved.is_empty() {
            return Err(HostError::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, "rename source missing"));
        }
        for (k, v) in moved {
            files.remove(&k);
            files.insert(format!("{t}{}", &k[f.len()..]), v);
        }
        Ok(())
    }
    fn remove_all(&mut self, path: &str) -> HostResult {
        self.record(Effect::RemoveAll(path.to_string()));
        self.fs.remove_tree(path);
        Ok(())
    }
    fn create_app_data(&mut self, req: &CreateAppDataRequest) -> HostResult {
        self.record(Effect::CreateAppData(req.clone()));
        self.check_fail("createdata")
    }
    fn destroy_app_data(&mut self, package: &str, user_id: i32, flags: i32) -> HostResult {
        self.record(Effect::DestroyAppData { package: package.to_string(), user_id, flags });
        Ok(())
    }
    fn clear_app_data(&mut self, package: &str, user_id: i32, cache_only: bool) -> HostResult {
        self.record(Effect::ClearAppData { package: package.to_string(), user_id, cache_only });
        self.check_fail("cleardata")
    }
    fn extract_native_libs(&mut self, req: &ExtractLibsRequest) -> HostResult {
        self.record(Effect::ExtractNativeLibs(req.clone()));
        self.check_fail("extract")
    }
    fn dexopt(&mut self, req: &DexoptRequest) -> HostResult {
        self.record(Effect::Dexopt(req.clone()));
        self.check_fail("dexopt")
    }
    fn grant_permissions(&mut self, req: &GrantPermissionsRequest) {
        self.record(Effect::GrantPermissions(req.clone()));
    }
    fn remove_permissions(&mut self, package: &str, app_id: i32, user_ids: &[i32]) {
        self.record(Effect::RemovePermissions { package: package.to_string(), app_id, user_ids: user_ids.to_vec() });
    }
    fn broadcast(&mut self, b: Broadcast) {
        self.record(Effect::Broadcast(b));
    }
    fn kill_app(&mut self, package: &str, uid: i32, user_id: i32, reason: &str) {
        self.record(Effect::KillApp { package: package.to_string(), uid, user_id, reason: reason.to_string() });
    }
    fn send_status(&mut self, sender: IntentSenderId, status: &StatusIntent) {
        self.record(Effect::SendStatus(sender, status.clone()));
    }
    fn request_user_confirmation(&mut self, req: &ConfirmationRequest) {
        self.record(Effect::RequestUserConfirmation(req.clone()));
    }
    fn session_event(&mut self, e: SessionEvent) {
        self.record(Effect::Session(e));
    }
}

/// Convenience: an explicit-component intent.
pub fn explicit(pkg: &str, cls: &str) -> Intent {
    Intent::explicit(ComponentName::new(pkg, cls))
}

// ---------------------------------------------------------------------------------------------------
// Whole-system test environment

use crate::install::{InstallParams, InstallResult};
use crate::installer::SessionParams;
use crate::pm::{Caller, PackageManager};
use crate::scan::{default_partitions, BootReport};
use crate::store::MemStore;

/// Everything a scenario needs: a `PackageManager` over a recording host, an in-memory file system and
/// store (shared, so [`TestEnv::reboot`] creates a second `PackageManager` on the same disk).
pub struct TestEnv {
    pub pm: PackageManager,
    pub host: RecordingHost,
    pub fs: FakeFs,
    pub store: MemStore,
    pub source: FakeSource,
    pub cfg: Config,
    stage_counter: u32,
    sender_counter: u64,
}

impl TestEnv {
    pub fn new() -> TestEnv {
        TestEnv::with_config(Config::default())
    }

    pub fn with_config(cfg: Config) -> TestEnv {
        let fs = FakeFs::new();
        let host = RecordingHost::new(fs.clone());
        let store = MemStore::new();
        let source = FakeSource::new(fs.clone());
        let pm = PackageManager::new(cfg.clone(), Box::new(host.clone()), Box::new(source.clone()), Box::new(store.clone()));
        TestEnv { pm, host, fs, store, source, cfg, stage_counter: 0, sender_counter: 0 }
    }

    /// A new `PackageManager` on the same disk, not booted (a "reboot" of the system server).
    pub fn reboot(&mut self) {
        self.reboot_with(self.cfg.clone());
    }

    pub fn reboot_with(&mut self, cfg: Config) {
        self.cfg = cfg.clone();
        self.pm = PackageManager::new(cfg, Box::new(self.host.clone()), Box::new(self.source.clone()), Box::new(self.store.clone()));
    }

    /// Boot, with the platform package (`android`, signed with the "PLATFORM" cert) in `/system/framework`
    /// already on the fake disk if the test put it there.
    pub fn boot_with_framework(&mut self) -> BootReport {
        let mut parts = default_partitions();
        parts.insert(0, crate::scan::ScanPartition::new("/system/framework-pkgs", crate::scan::PartitionKind::System, true));
        self.pm.boot(&parts)
    }

    pub fn boot(&mut self) -> BootReport {
        self.pm.boot(&default_partitions())
    }

    /// Put a system app on a partition: `<partition>/<Name>/<Name>.apk`. The directory name is derived
    /// from the package name's last segment.
    pub fn put_system_app(&self, partition_dir: &str, pkg: &ParsedPackage) {
        let n = pkg.package_name.rsplit('.').next().unwrap_or("App").to_string();
        self.fs.put_apk(&format!("{partition_dir}/{n}/{n}.apk"), pkg, 1_000);
    }

    pub fn next_stage(&mut self) -> String {
        self.stage_counter += 1;
        format!("/data/app/vmdlt{}.tmp", self.stage_counter)
    }

    pub fn next_sender(&mut self) -> IntentSenderId {
        self.sender_counter += 1;
        IntentSenderId(self.sender_counter)
    }

    /// Stage `pkg` (+ splits) and run `install_package` with the given flags (replace by default).
    pub fn install_with(&mut self, pkg: &ParsedPackage, splits: &[ApkLite], tweak: impl FnOnce(&mut InstallParams)) -> InstallResult {
        let stage = self.next_stage();
        self.fs.put_apk(&format!("{stage}/base.apk"), pkg, 5_000);
        for s in splits {
            let n = s.split_name.clone().unwrap();
            self.fs.put_split(&format!("{stage}/split_{n}.apk"), s, 5_000);
        }
        let mut p = InstallParams::new(&stage);
        p.installer_package_name = Some("com.android.shell".into());
        tweak(&mut p);
        self.pm.install_package(&p)
    }

    pub fn install(&mut self, pkg: &ParsedPackage) -> InstallResult {
        self.install_with(pkg, &[], |_| {})
    }

    /// Install and assert success.
    pub fn must_install(&mut self, pkg: &ParsedPackage) -> InstallResult {
        let r = self.install(pkg);
        assert!(r.ok(), "install of {} failed: {} {:?}", pkg.package_name, r.return_code, r.message);
        r
    }

    /// The uid of an installed package for user 0.
    pub fn uid(&self, pkg: &str) -> i32 {
        self.pm.get_package_uid(Caller::system(), pkg, MATCH_ALL_FOR_TEST, 0)
    }

    /// Install through a real `PackageInstaller` session as `installer` (uid + package). Returns
    /// (session id, status receiver id).
    pub fn session_install(&mut self, installer_uid: i32, installer_pkg: &str, pkg: &ParsedPackage, splits: &[ApkLite], params: SessionParams) -> Result<(i32, IntentSenderId), crate::pm::PmError> {
        let caller = Caller::new(installer_uid);
        let id = self.pm.create_session(caller, params, Some(installer_pkg), 0)?;
        let f = self.pm.open_write(caller, id, "base.apk", 0, -1)?;
        self.fs.put_apk(&f.path, pkg, 5_000);
        for s in splits {
            let n = s.split_name.clone().unwrap();
            let f = self.pm.open_write(caller, id, &format!("split_{n}.apk"), 0, -1)?;
            self.fs.put_split(&f.path, s, 5_000);
        }
        let sender = self.next_sender();
        self.pm.commit_session(caller, id, Some(sender))?;
        Ok((id, sender))
    }
}

impl Default for TestEnv {
    fn default() -> Self {
        TestEnv::new()
    }
}

/// `MATCH_KNOWN_PACKAGES | MATCH_DISABLED_COMPONENTS ...`: used by helpers that want everything.
pub const MATCH_ALL_FOR_TEST: i64 = MATCH_UNINSTALLED_PACKAGES | MATCH_DISABLED_COMPONENTS | MATCH_DISABLED_UNTIL_USED_COMPONENTS | MATCH_ANY_USER;
