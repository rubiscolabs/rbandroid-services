//! The permission service as the other services see it.
//!
//! * [`SysConfig`] reads `/system/etc/{permissions,sysconfig}` (+ the other partitions and APEXes) into `rbperm::SystemConfig`.
//! * [`PermGlue`] is `rbsvc-pm`'s `PermissionHost` over `rbsvc-perm`, the activity manager's `PermissionQuery`, the
//!   permission checker of the task / IME services and the window manager's caller source.
//!
//! `grant_permissions` is called by the package manager *under its lock*, so it only queues the request; the package
//! database is read and handed to rbperm by [`PermGlue::sync`], which the broadcast sink calls once the package manager
//! lock has been released (after every install, and after the boot scan).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use rbpm::host::GrantPermissionsRequest;
use rbpm::model::ParsedPackage;
use rbpm::pm::Caller;
use rbpm::settings::PackageSetting;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::{DeclaredPermission, InstalledParams, KnownPackage, PackageState, SystemConfig};
use rbsvc_perm::{PackageEvents, PermService};
use rbsvc_pm::service::Shared;
use rbsvc_pm::traits::{PermissionHost, PERMISSION_DENIED, PERMISSION_GRANTED};

/// Reads every permission / sysconfig XML under `root` like `SystemConfig.readAllPermissionsFromXml`.
pub fn load_system_config(root: &str) -> (SystemConfig, usize) {
    let root = Path::new(root);
    let mut o = ParseOptions::default();
    for l in include_str!("../../rbperm/tests/real_flags.txt").lines().filter(|l| !l.starts_with('#')) {
        if let Some((n, v)) = l.split_once(' ') {
            o.feature_flags.insert(n.into(), v == "true");
        }
    }
    let mut cfg = SystemConfig::new();
    let mut n = 0;
    for (dir, part) in [
        ("system", Partition::System),
        ("system_ext", Partition::SystemExt),
        ("product", Partition::Product),
        ("vendor", Partition::Vendor),
        ("odm", Partition::Odm),
    ] {
        for sub in ["permissions", "sysconfig"] {
            let d = root.join(dir).join("etc").join(sub);
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            let mut files = vec![];
            for e in rd.flatten() {
                if e.path().is_file() {
                    if let Ok(t) = std::fs::read_to_string(e.path()) {
                        files.push((format!("/{dir}/etc/{sub}/{}", e.file_name().to_string_lossy()), t));
                    }
                }
            }
            n += files.len();
            if let Err(e) = cfg.read_files(&part, files, &o) {
                eprintln!("rbserver: sysconfig {dir}/{sub}: {e:?}");
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(root.join("apex")) {
        for m in rd.flatten() {
            let d = m.path().join("etc/permissions");
            let Ok(files) = std::fs::read_dir(&d) else { continue };
            let mut v = vec![];
            for e in files.flatten() {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    v.push((format!("/apex/{}/etc/permissions/{}", m.file_name().to_string_lossy(), e.file_name().to_string_lossy()), t));
                }
            }
            n += v.len();
            let _ = cfg.read_files(&Partition::Apex(m.file_name().to_string_lossy().into_owned()), v, &o);
        }
    }
    (cfg, n)
}

/// The features the image declares (`SystemConfig.getAvailableFeatures()` after `readAllPermissions`: `<unavailable-feature>` applied,
/// the environment features of an Android 16 device added): input of `rbsvc_pm::host::system_features_for_image`.
pub fn image_features(cfg: &SystemConfig) -> Vec<(String, i32)> {
    let mut c = cfg.clone();
    c.finalize(&rbperm::sysconfig::EnvFeatures { device_initial_sdk: 36, ..Default::default() });
    c.system_available_features().into_iter().map(|f| (f.name, f.version)).collect()
}

/// The built-in shared libraries of the image (`SystemConfig.getSharedLibraries()`: the `<library name file>` of `permissions/*.xml` whose jar exists
/// under `root`; native `public.libraries` entries are not Java libraries) for the package manager: `(name, jar path)` and the
/// `on-bootclasspath-*` data. Without them no app gets `ApplicationInfo.sharedLibraryInfos` / `sharedLibraryFiles` and e.g. Finsky's
/// `<uses-library org.apache.http.legacy>` finds no `org.apache.http.client.HttpClient`.
pub fn builtin_libraries(cfg: &SystemConfig, root: &str, device_sdk: i32) -> (Vec<(String, String)>, Vec<rbpm::libcompat::BcpLibrary>) {
    use rbpm::libcompat::{sdk_of, BcpLibrary};
    let (mut libs, mut bcp) = (vec![], vec![]);
    for e in cfg.libraries_in_dependency_order() {
        if e.is_native || !Path::new(root).join(e.filename.trim_start_matches('/')).exists() {
            continue;
        }
        libs.push((e.name.clone(), e.filename.clone()));
        // `SharedLibraryEntry.canBeSafelyIgnored`
        let since = e.on_bootclasspath_since.as_deref().and_then(sdk_of).is_some_and(|v| device_sdk >= v);
        let before = e.on_bootclasspath_before.as_deref().and_then(sdk_of).is_some_and(|v| device_sdk < v);
        if e.on_bootclasspath_before.is_some() || since || before {
            bcp.push(BcpLibrary { name: e.name.clone(), before: e.on_bootclasspath_before.clone(), ignorable: since || before });
        }
    }
    (libs, bcp)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn signing_of(ps: &PackageSetting) -> rbperm::signing::SigningInfo {
    let d = &ps.signing;
    let digest = |der: &[u8]| hex(&rbinstalld::sha256::sha256(der));
    if d.signatures.is_empty() {
        return rbperm::signing::SigningInfo::unknown();
    }
    if d.past.len() > 1 {
        let l: Vec<(String, u32)> = d.past.iter().map(|c| (digest(&c.der), c.flags as u32)).collect();
        let r: Vec<(&str, u32)> = l.iter().map(|(a, b)| (a.as_str(), *b)).collect();
        return rbperm::signing::SigningInfo::with_lineage(&r);
    }
    let sigs: Vec<String> = d.signatures.iter().map(|s| digest(s)).collect();
    rbperm::signing::SigningInfo { signatures: sigs, past_signing_certificates: vec![] }
}

/// `PackageState` (what the permission policy reads of a package) from the package database.
pub fn package_state(ps: &PackageSetting, pkg: &ParsedPackage) -> PackageState {
    let mut st = PackageState::new(&ps.name, ps.app_id, pkg.target_sdk);
    st.requested_permissions = pkg.uses_permissions.iter().map(|u| u.name.clone()).collect();
    for p in &pkg.permissions {
        let mut info = rbperm::PermissionInfo::new(&p.name, &ps.name, p.protection_level);
        info.group = p.group.clone();
        info.flags = p.flags;
        info.label = p.res.label.clone();
        info.res = rbperm::ItemResources { label_res: p.label_res, icon: p.res.icon, logo: p.res.logo, banner: p.res.banner, description_res: p.res.description_res, ..Default::default() };
        st.declared_permissions.push(DeclaredPermission { info, is_tree: false });
    }
    // Rubisco platform permissions the image's framework-res does not declare (docs/GOOGLE.md 3)
    for (name, level) in crate::google::platform_permissions(&ps.name) {
        if !st.declared_permissions.iter().any(|d| d.info.name == name) {
            st.declared_permissions.push(DeclaredPermission { info: rbperm::PermissionInfo::new(name, &ps.name, level), is_tree: false });
        }
    }
    for g in &pkg.permission_groups {
        st.permission_groups.push(rbperm::PermissionGroupInfo {
            name: g.name.clone(),
            package_name: ps.name.clone(),
            priority: g.priority,
            label: g.res.label.clone(),
            description: g.res.description.clone(),
            flags: g.flags,
            res: rbperm::ItemResources {
                label_res: g.label_res,
                icon: g.res.icon,
                logo: g.res.logo,
                banner: g.res.banner,
                description_res: g.res.description_res,
                request_res: g.res.request_res,
                request_detail_res: g.res.request_detail_res,
                background_request_res: g.res.background_request_res,
                background_request_detail_res: g.res.background_request_detail_res,
            },
        });
    }
    st.adopt_permissions = pkg.adopt_permissions.clone();
    st.signing = signing_of(ps);
    st.is_system = ps.is_system();
    st.is_privileged = ps.is_privileged();
    st.is_vendor = ps.is_vendor();
    st.is_product = ps.is_product();
    st.is_system_ext = ps.is_system_ext();
    st.is_updated_system_app = ps.is_updated_system_app();
    st.path = ps.code_path.clone();
    // an APK inside an APEX (`/apex/<module>/priv-app/...`): its privileged permissions come from the module's own allowlist
    // (`/apex/<module>/etc/permissions/privapp_allowlist_*.xml`), found by module name (`PermissionManagerService.getPrivilegedPermissionAllowlistState`)
    if let Some(m) = ps.code_path.strip_prefix("/apex/").and_then(|r| r.split('/').next()) {
        st.apex_module_name = Some(m.split('@').next().unwrap_or(m).to_string());
    }
    st
}

/// The roles of `KnownPackages.getKnownPackageNames` and the package-manager role key each one resolves through
/// (`rbpm::Config::well_known_packages`). Roles without a key have no package in this system (no verifier, no wellbeing...).
pub const KNOWN_ROLES: &[(KnownPackage, &str)] = &[
    (KnownPackage::Installer, "package_installer"),
    (KnownPackage::SetupWizard, "setup_wizard"),
    (KnownPackage::SystemTextClassifier, "text_classifier"),
    (KnownPackage::PermissionController, "permission_controller"),
    (KnownPackage::IncidentReportApprover, "incident_report_approver"),
    (KnownPackage::AppPredictor, "app_prediction"),
    (KnownPackage::Companion, "companion"),
    (KnownPackage::Recents, "recents"),
    (KnownPackage::Configurator, "configurator"),
    (KnownPackage::Verifier, "verifier"),
    (KnownPackage::Documenter, "documenter"),
];

/// `KnownPackages.getKnownPackageNames(role)`: the package the role resolves to, only when it is installed and a system package
/// (`Computer.filterOnlySystemPackages`). `well_known` answers a role key with its installed package, `is_system` tells system packages.
pub fn known_package_names(well_known: &dyn Fn(&str) -> Option<String>, is_system: &dyn Fn(&str) -> bool) -> Vec<(KnownPackage, Vec<String>)> {
    KNOWN_ROLES.iter().map(|(role, key)| (*role, well_known(key).filter(|n| is_system(n)).into_iter().collect())).collect()
}

pub struct PermGlue {
    pub perm: Arc<PermService>,
    pending: Mutex<Vec<GrantPermissionsRequest>>,
    pm: OnceLock<Arc<Shared>>,
    /// packages whose background service starts the shell may make (Rubisco policy: see `--bg-allow`).
    pub bg_allow: Mutex<Vec<String>>,
}

impl PermGlue {
    pub fn new(perm: Arc<PermService>) -> Arc<PermGlue> {
        Arc::new(PermGlue { perm, pending: Mutex::new(vec![]), pm: OnceLock::new(), bg_allow: Mutex::new(vec![]) })
    }

    pub fn set_pm(&self, pm: Arc<Shared>) {
        let _ = self.pm.set(pm);
    }

    /// Hands the permission service every package that was installed or scanned since the last call. Must not be called
    /// with the package manager lock held.
    pub fn sync(&self) -> usize {
        let reqs: Vec<GrantPermissionsRequest> = std::mem::take(&mut *self.pending.lock().unwrap());
        let Some(pm) = self.pm.get() else { return 0 };
        self.refresh_known_packages();
        let mut n = 0;
        for r in reqs {
            let st = pm.with_pm(|pm| {
                let ps = pm.package_setting(&r.package)?;
                let pkg = ps.pkg.clone()?;
                Some(package_state(ps, &pkg))
            });
            let Some(st) = st else { continue };
            self.perm.package_added(st);
            for u in &r.user_ids {
                let mut params = InstalledParams::default();
                params.allowlisted_restricted_permissions = r.whitelisted_restricted.clone();
                if r.grant_all_requested {
                    let pkg_perms: Vec<String> = r.package_info.requested_permissions.clone();
                    for p in pkg_perms {
                        params.permission_states.insert(p, rbperm::manager::PERMISSION_STATE_GRANTED);
                    }
                }
                self.perm.package_installed(&r.package, *u, &params);
            }
            n += 1;
        }
        n
    }

    /// After the boot scan: every installed package is announced to the permission service (the scan does not go
    /// through `grant_permissions`). Must not be called with the package manager lock held.
    pub fn sync_all(&self) -> usize {
        let Some(pm) = self.pm.get() else { return 0 };
        self.refresh_known_packages();
        let states: Vec<PackageState> = pm.with_pm(|pm| {
            let mut v: Vec<PackageState> = pm.package_settings().filter_map(|ps| ps.pkg.as_ref().map(|p| package_state(ps, p))).collect();
            // the platform package ("android", framework-res) first: it declares the permissions the others request
            v.sort_by_key(|s| s.package_name != "android");
            v
        });
        let n = states.len();
        for st in states {
            let name = st.package_name.clone();
            self.perm.package_added(st);
            self.perm.package_installed(&name, 0, &InstalledParams::default());
        }
        n
    }

    /// Tells the permission policy which packages hold the platform roles (`KnownPackages`): `AppIdPermissionPolicy` grants the
    /// `installer`, `verifier`, `setup`... permissions by role, and the permission controller needs `GRANT_RUNTIME_PERMISSIONS` /
    /// `REVOKE_RUNTIME_PERMISSIONS` (`signature|installer|verifier`) to run the permission dialog. Called before packages are evaluated.
    pub fn refresh_known_packages(&self) {
        let Some(pm) = self.pm.get() else { return };
        let roles = pm.with_pm(|pm| known_package_names(&|k| pm.well_known_package(k), &|n| pm.package_setting(n).is_some_and(|ps| ps.is_system())));
        for (role, names) in roles {
            self.perm.set_known_packages(role, &names);
        }
    }

    fn check_uid(&self, uid: i32, permission: &str) -> bool {
        if uid == 0 || uid == 1000 {
            return true;
        }
        self.perm.read_rbperm(|rb| rb.perms.check_uid_permission(uid, permission)) == 0
    }
}

impl PermissionHost for PermGlue {
    fn grant_permissions(&self, req: &GrantPermissionsRequest) {
        self.pending.lock().unwrap().push(req.clone());
    }
    fn remove_permissions(&self, package: &str, _app_id: i32, user_ids: &[i32]) {
        for u in user_ids {
            self.perm.package_uninstalled_for_user(package, *u);
        }
        self.perm.package_removed(package);
    }
    fn gids_for_uid(&self, uid: i32) -> Vec<i32> {
        self.perm.read_rbperm(|rb| rb.perms.get_gids_for_uid(uid))
    }
    fn granted_permissions(&self, package: &str, user_id: i32) -> Vec<String> {
        self.perm.read_rbperm(|rb| rb.perms.get_granted_permissions(package, user_id)).into_iter().collect()
    }
    fn check_uid_permission(&self, uid: i32, permission: &str) -> bool {
        self.check_uid(uid, permission)
    }
    /// "Install unknown apps": `OP_REQUEST_INSTALL_PACKAGES` must be `MODE_ALLOWED` (the user's Settings toggle; the default of an app that
    /// merely declares the permission is not allowed).
    fn is_install_from_unknown_sources_allowed(&self, package: &str, uid: i32, _user_id: i32) -> bool {
        let r = self.perm.read_rbperm(|rb| {
            rb.appops.check_operation(&rb.perms, rbperm::host::Caller::system(std::process::id() as i32), 66 /* OP_REQUEST_INSTALL_PACKAGES */, uid, Some(package), None, false)
        });
        matches!(r, Ok(rbperm::appops::MODE_ALLOWED))
    }
    /// `IPackageManager.getAppOpPermissionPackages`: the packages that request an app-op permission. Settings' "Install unknown apps" page
    /// (`InstallUnknownAppsListModel.isChangeable`) enables an app's switch while its op is still the default only if the app is in this
    /// list for `android.permission.REQUEST_INSTALL_PACKAGES`: an empty answer left the switch greyed out for every app until the op was set by hand.
    fn app_op_permission_packages(&self, permission: &str, _user_id: i32) -> Vec<String> {
        self.perm.read_rbperm(|rb| rb.perms.get_app_op_permission_packages(permission))
    }
    fn check_permission(&self, permission: &str, package: &str, user_id: i32) -> i32 {
        if self.perm.read_rbperm(|rb| rb.perms.check_permission(package, permission, user_id)) == 0 {
            PERMISSION_GRANTED
        } else {
            PERMISSION_DENIED
        }
    }
}

/// `ActivityManagerService.checkPermission` & friends.
pub struct AmPerms {
    pub glue: Arc<PermGlue>,
    pub pkgs: Arc<crate::pmglue::Pkgs>,
}

impl rbsvc_am::PermissionQuery for AmPerms {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        self.glue.check_uid(uid, permission)
    }
    fn start_shell_delegate(&self, delegator: i32, delegate: i32, permissions: &[String]) {
        rbperm::manager::shell_delegate::start(delegator, delegate, permissions);
    }
    fn instrumentation_started(&self, app_uid: i32, source_uid: i32) {
        rbperm::manager::shell_delegate::instrumentation_start(app_uid, source_uid);
    }
    fn instrumentation_finished(&self, app_uid: i32) {
        rbperm::manager::shell_delegate::instrumentation_stop(app_uid);
    }
    fn stop_shell_delegate(&self, delegator: i32) {
        rbperm::manager::shell_delegate::stop(delegator);
    }
    fn package_has_permission(&self, permission: &str, package: &str, user: i32) -> bool {
        self.glue.check_permission(permission, package, user) == PERMISSION_GRANTED
    }
    fn package_gids(&self, package: &str, user: i32) -> Vec<i32> {
        self.pkgs.pm.with_pm(|pm| pm.get_package_gids(Caller::system(), package, 0, user)).unwrap_or_default()
    }
    fn mount_external(&self, uid: i32, package: &str) -> i32 {
        // `StorageManagerService.getMountModeInternal`. The zygote bind-mounts `/mnt/user/0` (or the pass-through / installer view) at
        // `/storage` for every mode but NONE: rbinit builds those trees (`android_fs::emulated_storage`, docs/SYSTEM.md 8.9)
        crate::storageface::StorageEnv::mount_mode(self, uid, package)
    }
    fn has_external_storage_access(&self, uid: i32, package: &str) -> bool {
        crate::storageface::StorageEnv::has_external_storage_access(self, uid, package)
    }
    fn background_check_exempt(&self, _uid: i32, package: &str) -> bool {
        self.glue.bg_allow.lock().unwrap().iter().any(|p| p == package)
    }
}

const OP_REQUEST_INSTALL_PACKAGES: i32 = 66;
const OP_MANAGE_EXTERNAL_STORAGE: i32 = 92;

impl AmPerms {
    /// `mIAppOpsService.checkOperation(op, uid, package)`.
    fn op_mode(&self, op: i32, uid: i32, package: &str) -> i32 {
        let r = self.glue.perm.read_rbperm(|rb| rb.appops.check_operation(&rb.perms, rbperm::host::Caller::system(std::process::id() as i32), op, uid, Some(package), None, false));
        r.unwrap_or(rbperm::appops::MODE_DEFAULT)
    }

    /// The app id of the package that serves `authority` (`StorageManagerService.getProviderInfo(...).applicationInfo.uid`).
    fn authority_app_id(&self, authority: &str) -> Option<i32> {
        use rbsvc_am::PackageQuery;
        self.pkgs.resolve_provider(authority, 0).map(|p| p.component.application_info.uid % 100_000)
    }
}

/// `StorageManagerService.getMountModeInternal` and `hasExternalStorageAccess` over the package and permission services.
impl crate::storageface::StorageEnv for AmPerms {
    fn mount_mode(&self, uid: i32, package: &str) -> i32 {
        use crate::storageface::*;
        use rbsvc_am::PackageQuery;
        if std::env::var_os("RB_NO_EXTERNAL_MOUNT").is_some() {
            return MOUNT_MODE_NONE; // debugging aid: no zygote storage mount at all (the pre-8.9 behaviour)
        }
        let app_id = uid % 100_000;
        // `Process.isIsolated` (99000-99999) and `isSdkSandboxUid` (90000-98999)
        if (90_000..100_000).contains(&app_id) {
            return MOUNT_MODE_NONE;
        }
        let packages = self.pkgs.packages_for_uid(uid);
        if packages.is_empty() {
            return MOUNT_MODE_NONE; // uninstalled meanwhile
        }
        let package = if package.is_empty() { packages[0].as_str() } else { package };
        if self.authority_app_id("media") == Some(app_id) {
            return MOUNT_MODE_PASS_THROUGH; // `isExternalStorageService`: every process of MediaProvider's uid
        }
        if self.authority_app_id("downloads") == Some(app_id) || self.authority_app_id("com.android.externalstorage.documents") == Some(app_id) {
            return MOUNT_MODE_ANDROID_WRITABLE;
        }
        let _ = package;
        // INSTALL_PACKAGES, or the user's "install unknown apps" toggle for any package of the uid
        let has_install = self.glue.check_uid(uid, "android.permission.INSTALL_PACKAGES");
        let has_install_op = packages.iter().any(|p| self.op_mode(OP_REQUEST_INSTALL_PACKAGES, uid, p) == rbperm::appops::MODE_ALLOWED);
        if has_install || has_install_op {
            return MOUNT_MODE_INSTALLER;
        }
        MOUNT_MODE_DEFAULT
    }

    fn has_external_storage_access(&self, uid: i32, package: &str) -> bool {
        let mode = self.op_mode(OP_MANAGE_EXTERNAL_STORAGE, uid, package);
        if mode == rbperm::appops::MODE_DEFAULT {
            return self.glue.check_uid(uid, "android.permission.MANAGE_EXTERNAL_STORAGE");
        }
        mode == rbperm::appops::MODE_ALLOWED
    }

    fn media_app_id(&self) -> Option<i32> {
        self.authority_app_id("media")
    }

    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        use rbsvc_am::PackageQuery;
        self.pkgs.packages_for_uid(uid)
    }
}

impl rbsvc_task::PermissionChecker for PermGlue {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        // the real policy except START_ANY_ACTIVITY, which only root/system hold implicitly
        self.check_uid(uid, permission)
    }
    fn check_pip_app_op(&self, uid: i32, package: &str) -> bool {
        // `checkOpNoThrow(OP_PICTURE_IN_PICTURE, uid, package) == MODE_ALLOWED` (the op's default mode is allowed)
        let r = self.perm.read_rbperm(|rb| rb.appops.check_operation(&rb.perms, rbperm::host::Caller::system(std::process::id() as i32), rbtask::OP_PICTURE_IN_PICTURE, uid, Some(package), None, false));
        !matches!(r, Ok(m) if m != rbperm::appops::MODE_ALLOWED)
    }
}

impl rbsvc_ime::PermissionChecker for PermGlue {
    fn check(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        self.check_uid(uid, permission)
    }
}

/// Kept for symmetry with the other glue modules.
pub type PermStates = BTreeMap<String, i32>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_roles_resolve_only_installed_system_packages() {
        let installed = |k: &str| match k {
            "permission_controller" => Some("com.google.android.permissioncontroller".to_string()),
            "setup_wizard" => Some("com.example.setup".to_string()),
            _ => None,
        };
        let system = |n: &str| n == "com.google.android.permissioncontroller";
        let got = known_package_names(&installed, &system);
        let of = |r: KnownPackage| got.iter().find(|(k, _)| *k == r).unwrap().1.clone();
        assert_eq!(of(KnownPackage::PermissionController), vec!["com.google.android.permissioncontroller".to_string()]);
        // installed but not a system package: `filterOnlySystemPackages` drops it
        assert!(of(KnownPackage::SetupWizard).is_empty());
        // no package for the role
        assert!(of(KnownPackage::Verifier).is_empty());
        assert_eq!(got.len(), KNOWN_ROLES.len());
    }
}
