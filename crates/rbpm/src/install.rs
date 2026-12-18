//! The install flow: parse -> validate (`InstallPackageHelper.preparePackageLI`,
//! `PackageManagerServiceUtils.verifySignatures`, `ReconcilePackageUtils`) -> place files
//! (`doRenameLI`) -> extract native libraries / dexopt -> commit to the database
//! (`commitReconciledScanResultLocked`, `updateSettingsLI`) -> app data, permissions, broadcasts
//! (`handlePackagePostInstall`).
//!
//! The same commit path registers system packages found by the boot scan ([`PackageManager::register_package`]).
//!
//! Deliberately reordered: dexopt runs *before* the commit so that a dexopt failure aborts the install
//! cleanly (Android commits first, then rolls back on `INSTALL_FAILED_DEXOPT`).

use crate::consts::*;
use crate::host::*;
use crate::infogen::instruction_set_for_abi;
use crate::model::*;
use crate::pm::*;
use crate::settings::*;
use crate::signing::{cap, SigningDetails};
use std::sync::Arc;

/// A failed step: the `INSTALL_*` code and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    pub code: i32,
    pub message: String,
}

impl Fail {
    pub fn new(code: i32, m: impl Into<String>) -> Fail {
        Fail { code, message: m.into() }
    }
}

impl From<ParseError> for Fail {
    fn from(e: ParseError) -> Fail {
        Fail { code: e.code, message: e.message }
    }
}
impl From<HostError> for Fail {
    fn from(e: HostError) -> Fail {
        Fail { code: e.code, message: e.message }
    }
}

/// What to install and how (`InstallingSession` / `InstallRequest`).
#[derive(Debug, Clone)]
pub struct InstallParams {
    /// Directory holding `base.apk` (+ `split_*.apk`) -- the session stage dir -- or a single APK file.
    pub code_path: String,
    pub installer_package_name: Option<String>,
    pub installer_uid: i32,
    /// `PackageManager.INSTALL_*` flags.
    pub install_flags: i32,
    /// Target user, or `USER_ALL`.
    pub user_id: i32,
    pub install_reason: i32,
    pub initiating_package_name: Option<String>,
    pub originating_package_name: Option<String>,
    pub package_source: i32,
    pub abi_override: Option<String>,
    pub volume_uuid: Option<String>,
    /// `requiredInstalledVersionCode` (`VERSION_CODE_HIGHEST` = no requirement).
    pub required_installed_version_code: i64,
    pub whitelisted_restricted_permissions: Vec<String>,
    pub request_update_ownership: bool,
    /// Expected package name from the session (`SessionParams.appPackageName`).
    pub app_package_name: Option<String>,
}

impl InstallParams {
    pub fn new(code_path: &str) -> InstallParams {
        InstallParams {
            code_path: code_path.to_string(),
            installer_package_name: None,
            installer_uid: SYSTEM_UID,
            install_flags: INSTALL_REPLACE_EXISTING,
            user_id: USER_ALL,
            install_reason: INSTALL_REASON_UNKNOWN,
            initiating_package_name: None,
            originating_package_name: None,
            package_source: PACKAGE_SOURCE_UNSPECIFIED,
            abi_override: None,
            volume_uuid: None,
            required_installed_version_code: VERSION_CODE_HIGHEST,
            whitelisted_restricted_permissions: vec![],
            request_update_ownership: false,
            app_package_name: None,
        }
    }
}

/// The outcome of an install (`PackageInstalledInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallResult {
    /// `INSTALL_SUCCEEDED` or an `INSTALL_FAILED_*`/`INSTALL_PARSE_FAILED_*` code.
    pub return_code: i32,
    pub message: Option<String>,
    pub package_name: Option<String>,
    pub uid: i32,
    pub is_update: bool,
    pub version_code: i64,
}

impl InstallResult {
    pub fn ok(&self) -> bool {
        self.return_code == INSTALL_SUCCEEDED
    }
}

/// `SigningDetails` merge for a shared user's combined signer (`mergeLineageWith`, simplified: the
/// descendant lineage wins when they are compatible).
pub(crate) fn merge_lineage(a: &SigningDetails, b: &SigningDetails) -> SigningDetails {
    if a.is_unknown() {
        return b.clone();
    }
    if b.is_unknown() {
        return a.clone();
    }
    if !a.has_past_signing_certificates() {
        return if b.has_past_signing_certificates() && b.has_ancestor_or_self(a) { b.clone() } else { a.clone() };
    }
    if !b.has_past_signing_certificates() {
        return a.clone();
    }
    if a.has_ancestor_or_self(b) {
        a.clone()
    } else if b.has_ancestor_or_self(a) {
        b.clone()
    } else {
        a.clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JoinType {
    Install,
    Update,
    System,
}

/// `PackageManagerServiceUtils.canJoinSharedUserId`.
fn can_join_shared_user(pkg_sig: &SigningDetails, su_sig: &SigningDetails, member_sigs: &[&SigningDetails], join: JoinType) -> bool {
    let capability_granted = pkg_sig.check_capability(su_sig, cap::SHARED_USER_ID) || su_sig.check_capability(pkg_sig, cap::SHARED_USER_ID);
    if capability_granted && join != JoinType::Install {
        return true;
    }
    if !capability_granted && su_sig.has_ancestor(pkg_sig) {
        return join == JoinType::System;
    }
    if !capability_granted && pkg_sig.has_ancestor(su_sig) {
        return join != JoinType::Install;
    }
    if !capability_granted {
        return false;
    }
    // new install with the capability granted: every member must be trusted by the new package
    if pkg_sig.has_past_signing_certificates() {
        for m in member_sigs {
            if pkg_sig.has_ancestor(m) && !pkg_sig.check_capability(m, cap::SHARED_USER_ID) {
                return false;
            }
        }
    }
    true
}

impl PackageManager {
    // ---- validation helpers --------------------------------------------------------------------------

    /// `PackageManagerServiceUtils.checkDowngrade` for an installed version `before` vs the new `after`.
    fn check_downgrade(&self, before_version: i64, before_base_rev: i32, before_splits: &[String], before_split_revs: &[i32], after: &ParsedPackage) -> Result<(), Fail> {
        if after.version_code < before_version {
            return Err(Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("Update version code {} is older than current {}", after.version_code, before_version)));
        }
        if after.version_code == before_version {
            if after.base_revision_code < before_base_rev {
                return Err(Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("Update base revision code {} is older than current {}", after.base_revision_code, before_base_rev)));
            }
            for s in after.splits() {
                if let Some(name) = &s.split_name {
                    if let Some(j) = before_splits.iter().position(|b| b == name) {
                        if before_split_revs.get(j).is_some_and(|r| s.revision_code < *r) {
                            return Err(Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("Update split {name} revision code {} is older than current {}", s.revision_code, before_split_revs[j])));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// `PackageManagerServiceUtils.isDowngradePermitted`.
    fn is_downgrade_permitted(&self, install_flags: i32, app_debuggable: bool) -> bool {
        if install_flags & INSTALL_REQUEST_DOWNGRADE == 0 {
            return false;
        }
        if self.cfg.debuggable_build || app_debuggable {
            return true;
        }
        install_flags & INSTALL_ALLOW_DOWNGRADE != 0
    }

    /// `InstallPackageHelper.verifyReplacingVersionCode` + `checkDowngrade` on the data owner.
    fn check_replacing_version(&self, existing: &PackageSetting, pkg: &ParsedPackage, p: &InstallParams) -> Result<(), Fail> {
        if p.required_installed_version_code != VERSION_CODE_HIGHEST {
            match &existing.pkg {
                None => return Err(Fail::new(INSTALL_FAILED_WRONG_INSTALLED_VERSION, format!("Required installed version code was {} but package is not installed", p.required_installed_version_code))),
                Some(cur) if cur.version_code != p.required_installed_version_code => {
                    return Err(Fail::new(INSTALL_FAILED_WRONG_INSTALLED_VERSION, format!("Required installed version code was {} but actual installed version is {}", p.required_installed_version_code, cur.version_code)));
                }
                _ => {}
            }
        }
        let debuggable = existing.pkg.as_ref().map(|c| c.application.debuggable).unwrap_or(existing.debuggable);
        match &existing.pkg {
            None => {
                // uninstalled with DELETE_KEEP_DATA: data is still there, so the downgrade rule applies
                if !self.is_downgrade_permitted(p.install_flags, debuggable) {
                    self.check_downgrade(existing.version_code, existing.base_revision_code, &existing.split_names, &existing.split_revision_codes, pkg).map_err(|e| Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("Downgrade detected on app uninstalled with DELETE_KEEP_DATA: {}", e.message)))?;
                }
            }
            Some(cur) => {
                if !cur.is_sdk_library() {
                    if !self.is_downgrade_permitted(p.install_flags, cur.application.debuggable) {
                        self.check_downgrade(cur.version_code, cur.base_revision_code, &cur.split_names(), &cur.splits().map(|s| s.revision_code).collect::<Vec<_>>(), pkg).map_err(|e| Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("Downgrade detected: {}", e.message)))?;
                    } else if existing.is_system() {
                        // permitted downgrade must not go below the preloaded system image version
                        if let Some(d) = self.s.disabled_sys_packages.get(&existing.name).and_then(|d| d.pkg.clone()) {
                            if !self.cfg.debuggable_build && !d.application.debuggable {
                                self.check_downgrade(d.version_code, d.base_revision_code, &d.split_names(), &d.splits().map(|s| s.revision_code).collect::<Vec<_>>(), pkg).map_err(|e| Fail::new(INSTALL_FAILED_VERSION_DOWNGRADE, format!("System app: {} cannot be downgraded to older than its preloaded version on the system image. {}", existing.name, e.message)))?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Split consistency: `PackageInstallerSession.validateApkInstallLocked` +
    /// `ParsingPackageUtils.parseClusterPackage` dependency checks.
    pub(crate) fn validate_apk_set(&self, pkg: &ParsedPackage, params: &InstallParams) -> Result<(), Fail> {
        let Some(base) = pkg.base_apk() else { return Err(Fail::new(INSTALL_FAILED_INVALID_APK, "No base package")) };
        if base.split_name.is_some() {
            return Err(Fail::new(INSTALL_FAILED_INVALID_APK, "Full install must include a base package"));
        }
        let mut seen: Vec<&str> = vec![];
        for apk in pkg.apks.iter() {
            let tag = apk.path.clone();
            let sn = apk.split_name.as_deref().unwrap_or("");
            if seen.contains(&sn) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Split {} was defined multiple times", if sn.is_empty() { "null" } else { sn })));
            }
            seen.push(sn);
            if apk.package_name != pkg.package_name {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{tag} package {} inconsistent with {}", apk.package_name, pkg.package_name)));
            }
            if let Some(expected) = &params.app_package_name {
                if *expected != apk.package_name {
                    return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{tag} specified package {expected} inconsistent with {}", apk.package_name)));
                }
            }
            if apk.version_code != pkg.version_code {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{tag} version code {} inconsistent with {}", apk.version_code, pkg.version_code)));
            }
            if !pkg.signing.signatures_match_exactly(&apk.signing) {
                return Err(Fail::new(INSTALL_FAILED_INVALID_APK, format!("{tag} signatures are inconsistent")));
            }
        }
        // dependencies: configForSplit / usesSplit must name an existing split (or the base)
        let names: Vec<&str> = pkg.splits().filter_map(|s| s.split_name.as_deref()).collect();
        for s in pkg.splits() {
            let me = s.split_name.as_deref().unwrap_or("");
            if let Some(cfg) = &s.config_for_split {
                if !names.contains(&cfg.as_str()) {
                    return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Split {me} configures non-existent split {cfg}")));
                }
                if cfg == me {
                    return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Split {me} configures itself")));
                }
            }
            if let Some(u) = &s.uses_split_name {
                if !names.contains(&u.as_str()) {
                    return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Split {me} requires missing split {u}")));
                }
                if u == me {
                    return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Split {me} depends on itself")));
                }
            }
            if s.config_for_split.is_some() && s.is_feature_split {
                return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Split {me} is both a feature split and a config split")));
            }
        }
        // dependency cycles among feature splits
        for s in pkg.splits() {
            let mut cur = s;
            for _ in 0..=pkg.apks.len() {
                match cur.uses_split_name.as_deref().and_then(|u| pkg.splits().find(|x| x.split_name.as_deref() == Some(u))) {
                    Some(next) => cur = next,
                    None => break,
                }
                if std::ptr::eq(cur, s) {
                    return Err(Fail::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, format!("Cycle detected in split dependencies at {}", s.split_name.clone().unwrap_or_default())));
                }
            }
        }
        // `requiredSplitTypes`: an app bundle's base names the kinds of split it cannot run without (`base__abi`); some split must provide each
        let provided: Vec<&str> = pkg.splits().flat_map(|s| s.split_types.iter().map(|t| t.as_str())).collect();
        for apk in pkg.apks.iter() {
            for need in &apk.required_split_types {
                if !provided.contains(&need.as_str()) {
                    return Err(Fail::new(INSTALL_FAILED_MISSING_SPLIT, format!("Missing split for {}: required split type {need} is not provided by any split", pkg.package_name)));
                }
            }
        }
        if base.is_split_required && pkg.apks.len() <= 1 {
            return Err(Fail::new(INSTALL_FAILED_MISSING_SPLIT, format!("Missing split for {}", pkg.package_name)));
        }
        Ok(())
    }

    /// `doesSignatureMatchForPermissions`.
    fn signature_matches_for_permissions(&self, source: &str, pkg: &ParsedPackage) -> bool {
        if source == pkg.package_name {
            return true;
        }
        let Some(src) = self.s.packages.get(source) else { return true };
        src.signing.check_capability(&pkg.signing, cap::PERMISSION) || pkg.signing.check_capability(&src.signing, cap::PERMISSION)
    }

    /// Permission and permission-group redeclaration (`INSTALL_FAILED_DUPLICATE_PERMISSION[_GROUP]`).
    fn check_permission_declarations(&self, pkg: &mut ParsedPackage) -> Result<(), Fail> {
        for g in &pkg.permission_groups {
            for (name, ps) in &self.s.packages {
                if *name == pkg.package_name {
                    continue;
                }
                if ps.pkg.as_ref().is_some_and(|o| o.permission_groups.iter().any(|og| og.name == g.name)) && !self.signature_matches_for_permissions(name, pkg) {
                    return Err(Fail::new(INSTALL_FAILED_DUPLICATE_PERMISSION_GROUP, format!("Package {} attempting to redeclare permission group {} already owned by {}", pkg.package_name, g.name, name)));
                }
            }
        }
        let mut drop_idx = vec![];
        for (i, perm) in pkg.permissions.iter().enumerate() {
            for (name, ps) in &self.s.packages {
                if *name == pkg.package_name {
                    continue;
                }
                if ps.pkg.as_ref().is_some_and(|o| o.permissions.iter().any(|op| op.name == perm.name)) && !self.signature_matches_for_permissions(name, pkg) {
                    if name == "android" {
                        // redeclaring a platform permission: the declaration is ignored, the install proceeds
                        drop_idx.push(i);
                    } else {
                        return Err(Fail::new(INSTALL_FAILED_DUPLICATE_PERMISSION, format!("Package {} attempting to redeclare permission {} already owned by {}", pkg.package_name, perm.name, name)));
                    }
                }
            }
        }
        for i in drop_idx.into_iter().rev() {
            pkg.permissions.remove(i);
        }
        Ok(())
    }

    /// `ComponentResolver.assertProvidersNotDefined`: a content authority is owned by one package.
    fn check_provider_authorities(&self, pkg: &ParsedPackage) -> Result<(), Fail> {
        for prov in &pkg.providers {
            for a in &prov.authorities {
                for (other, ps) in &self.s.packages {
                    if *other == pkg.package_name {
                        continue;
                    }
                    if ps.pkg.as_ref().is_some_and(|o| o.providers.iter().any(|p| p.authorities.contains(a))) {
                        return Err(Fail::new(INSTALL_FAILED_CONFLICTING_PROVIDER, format!("Can't install because provider name {a} (in package {}) is already used by {other}", pkg.package_name)));
                    }
                }
            }
        }
        Ok(())
    }

    /// `SharedLibrariesImpl`/`ReconcilePackageUtils`: required libraries must exist.
    fn check_shared_libraries(&self, pkg: &ParsedPackage, is_system: bool) -> Result<(), Fail> {
        let missing = |what: &str, name: &str| Fail::new(INSTALL_FAILED_MISSING_SHARED_LIBRARY, format!("Package {} requires unavailable {what} {name}; failing!", pkg.package_name));
        // the required libraries after `PackageBackwardCompatibility` (libraries it removes, e.g. `wear-sdk`, are no requirement)
        let (required, _) = self.effective_uses_libraries(pkg, is_system);
        for lib in &required {
            let builtin = self.cfg.builtin_libraries.iter().any(|(n, _)| n == lib);
            let declared = self.s.packages.values().any(|ps| ps.name != pkg.package_name && ps.pkg.as_ref().is_some_and(|o| o.declared_libraries.iter().any(|d| d.kind == LIB_DYNAMIC && &d.name == lib)));
            if !builtin && !declared {
                return Err(missing("shared library", lib));
            }
        }
        for sl in &pkg.uses_static_libraries {
            if self.find_static_library(&sl.name, sl.version).is_none() {
                return Err(missing("static shared library", &format!("{}:{}", sl.name, sl.version)));
            }
        }
        for sl in &pkg.uses_sdk_libraries {
            if sl.required && !self.s.packages.values().any(|ps| ps.pkg.as_ref().is_some_and(|o| o.declared_libraries.iter().any(|d| d.kind == LIB_SDK && d.name == sl.name && (sl.version < 0 || d.version == sl.version)))) {
                return Err(missing("SDK library", &sl.name));
            }
        }
        Ok(())
    }

    /// `PackageAbiHelperImpl.derivePackageAbi`: (primary, secondary) ABI.
    pub(crate) fn derive_abis(&self, pkg: &ParsedPackage, abi_override: Option<&str>) -> Result<(Option<String>, Option<String>), Fail> {
        let pkg_abis = pkg.native_abis();
        if pkg_abis.is_empty() || !pkg.application.has_code && pkg_abis.is_empty() {
            return Ok((None, None));
        }
        let device: Vec<String> = match abi_override {
            Some(o) => vec![o.to_string()],
            None => self.cfg.cpu_abis.clone(),
        };
        let primary = device.iter().find(|d| pkg_abis.contains(d)).cloned();
        let Some(primary) = primary else {
            return Err(Fail::new(INSTALL_FAILED_NO_MATCHING_ABIS, format!("Failed to extract native libraries, res={INSTALL_FAILED_NO_MATCHING_ABIS}")));
        };
        let is64 = |a: &str| a.ends_with("64") || a == "arm64-v8a";
        let mut secondary = None;
        if pkg.application.multi_arch && is64(&primary) {
            secondary = self.cfg.cpu_abis.iter().find(|d| !is64(d) && pkg_abis.contains(d)).cloned();
        }
        Ok((Some(primary), secondary))
    }

    // ---- registering a package in the database -----------------------------------------------------------

    /// Create or update the `PackageSetting` of a scanned package and register it (`scanPackageNewLI` +
    /// `commitReconciledScanResultLocked`): app id / shared user, signing, flags, per-user state. Used by
    /// installs and by the boot scan. Does no I/O.
    pub(crate) fn register_package(&mut self, mut pkg: ParsedPackage, ctx: RegisterCtx) -> Result<(), Fail> {
        let name = pkg.package_name.clone();
        let existing = self.s.packages.get(&name).cloned();
        let now = ctx.now;
        let sdk = self.cfg.sdk_int;
        let leaving = pkg.shared_user_max_sdk_version.is_some_and(|m| sdk > m);
        let shared_name = if leaving { None } else { pkg.shared_user_id.clone() };
        let sys_flags = ctx.flags & FLAG_SYSTEM;

        // ---- shared user: signature agreement
        if let Some(su_name) = &shared_name {
            let join = if ctx.system_scan { JoinType::System } else if existing.is_some() { JoinType::Update } else { JoinType::Install };
            if let Some(su) = self.s.shared_users.get(su_name) {
                if !su.signing.is_unknown() {
                    let others: Vec<SigningDetails> = su.packages.iter().filter(|m| **m != name).filter_map(|m| self.s.packages.get(m)).map(|p| p.signing.clone()).collect();
                    let refs: Vec<&SigningDetails> = others.iter().collect();
                    if !can_join_shared_user(&pkg.signing, &su.signing, &refs, join) {
                        return Err(Fail::new(INSTALL_FAILED_SHARED_USER_INCOMPATIBLE, format!("Package {name} has no signatures that match those in shared user {su_name}; ignoring!")));
                    }
                    if !pkg.signing.has_common_ancestor(&su.signing) {
                        return Err(Fail::new(INSTALL_FAILED_SHARED_USER_INCOMPATIBLE, format!("Package {name} has a signing lineage that diverges from the lineage of the sharedUserId")));
                    }
                }
            }
        }

        // ---- app id
        let (app_id_, su_for_ps) = match (&existing, &shared_name) {
            (Some(ex), _) if ex.shared_user.is_some() && ex.shared_user != shared_name && !ctx.system_scan => {
                // stays in its shared user: the prepare step already rejected a change
                (ex.app_id, ex.shared_user.clone())
            }
            (Some(ex), None) if ex.shared_user.is_none() => (ex.app_id, None),
            (_, Some(su)) => {
                let su_flags = ctx.flags & FLAG_SYSTEM;
                match self.s.get_or_create_shared_user(su, su_flags, ctx.private_flags, true) {
                    Ok(Some(s)) => (s.app_id, Some(su.clone())),
                    _ => return Err(Fail::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, format!("Creating shared user {su} failed"))),
                }
            }
            (Some(ex), None) => {
                // left its shared user (sharedUserMaxSdkVersion): keeps the uid
                (ex.app_id, None)
            }
            (None, None) => {
                if let Some(fixed) = ctx.fixed_app_id {
                    if !self.s.app_ids.register_existing(fixed, IdOwner::Package(name.clone())) {
                        return Err(Fail::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, format!("Package {name} could not be assigned uid {fixed}")));
                    }
                    (fixed, None)
                } else {
                    match self.s.app_ids.acquire_new(IdOwner::Package(name.clone())) {
                        Some(id) => (id, None),
                        None => return Err(Fail::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, format!("Package {name} could not be assigned a uid"))),
                    }
                }
            }
        };

        // ---- setting
        let mut ps = existing.clone().unwrap_or_else(|| {
            let mut p = PackageSetting::new(&name, &ctx.code_path, ctx.flags, ctx.private_flags);
            for u in &self.cfg.users {
                p.users.insert(*u, PackageUserState::uninstalled());
            }
            p
        });
        let is_new_setting = existing.is_none();
        ps.app_id = app_id_;
        ps.shared_user = su_for_ps.clone();
        ps.leaving_shared_user = leaving || (existing.as_ref().is_some_and(|e| e.leaving_shared_user) && pkg.shared_user_id.is_none());
        ps.code_path = ctx.code_path.clone();
        if is_new_setting || ctx.system_scan {
            ps.flags = (ps.flags & !FLAG_SYSTEM) | sys_flags;
            ps.private_flags = (ps.private_flags & !(PRIVATE_FLAG_PRIVILEGED | PRIVATE_FLAG_VENDOR | PRIVATE_FLAG_PRODUCT | PRIVATE_FLAG_OEM | PRIVATE_FLAG_ODM | PRIVATE_FLAG_SYSTEM_EXT)) | ctx.private_flags;
        }
        ps.version_code = pkg.version_code;
        ps.target_sdk_version = pkg.target_sdk;
        ps.base_revision_code = pkg.base_revision_code;
        ps.split_names = pkg.split_names();
        ps.split_revision_codes = pkg.splits().map(|s| s.revision_code).collect();
        ps.signing = pkg.signing.clone();
        ps.primary_cpu_abi = ctx.abis.0.clone();
        ps.secondary_cpu_abi = ctx.abis.1.clone();
        ps.cpu_abi_override = ctx.abi_override.clone().or(if is_new_setting { None } else { ps.cpu_abi_override.clone() });
        ps.debuggable = pkg.application.debuggable;
        ps.se_info = self.se_info_for(&pkg, ps.is_privileged());
        ps.update_available = false;
        ps.hidden_until_installed = ctx.hidden_until_installed || ps.hidden_until_installed;
        ps.volume_uuid = ctx.volume_uuid.clone();
        if ctx.update_times {
            ps.last_update_time = now;
        } else if ps.last_update_time == 0 {
            ps.last_update_time = ctx.file_mtime.unwrap_or(now);
        }
        ps.last_modified_time = ctx.file_mtime.unwrap_or(now);
        if let Some(src) = &ctx.install_source {
            ps.install_source = src.clone();
        }
        if let Some(real) = &ctx.real_name {
            ps.real_name = Some(real.clone());
            self.s.renamed_packages.insert(real.clone(), name.clone());
        }
        // per-user state
        for u in &self.cfg.users {
            let st = ps.users.entry(*u).or_insert_with(PackageUserState::uninstalled);
            if ctx.install_users.contains(u) {
                let was_installed = st.installed;
                st.installed = true;
                st.hidden = false;
                if !was_installed {
                    st.first_install_time = if ctx.system_scan { ctx.file_mtime.unwrap_or(now) } else { now };
                    st.install_reason = ctx.install_reason;
                    st.stopped = ctx.stopped;
                    st.not_launched = ctx.stopped;
                    st.enabled_state = COMPONENT_ENABLED_STATE_DEFAULT;
                    st.disabled_components.clear();
                    st.enabled_components.clear();
                    st.uninstall_reason = UNINSTALL_REASON_UNKNOWN;
                } else if st.first_install_time == 0 {
                    st.first_install_time = now;
                }
            }
        }
        // mutate the package: paths
        self.relocate_apks(&mut pkg, &ctx.code_path);
        ps.pkg = Some(Arc::new(pkg));

        // ---- commit
        if let Some(su) = &su_for_ps {
            if let Some(s) = self.s.shared_users.get_mut(su) {
                s.packages.insert(name.clone());
                s.signing = merge_lineage(&s.signing, &ps.signing);
            }
        }
        // old shared user bookkeeping if the package left it
        if let Some(ex) = &existing {
            if ex.shared_user.is_some() && ex.shared_user != su_for_ps {
                if let Some(old) = &ex.shared_user {
                    if let Some(s) = self.s.shared_users.get_mut(old) {
                        s.packages.remove(&name);
                    }
                    self.s.prune_shared_user(old);
                }
            }
        }
        self.s.packages.insert(name.clone(), ps);
        // renamed packages (`<original-package>`)
        Ok(())
    }

    /// Point the APK paths of a parsed package into `dir` (`ParsedPackage.setPath` after rename).
    pub(crate) fn relocate_apks(&self, pkg: &mut ParsedPackage, dir: &str) {
        if dir.ends_with(".apk") {
            return;
        }
        for apk in pkg.apks.iter_mut() {
            let fname = apk.split_name.as_ref().map(|s| format!("split_{s}.apk")).unwrap_or_else(|| "base.apk".to_string());
            // keep the existing file name when it is not a canonical one (system apps: `Foo.apk`)
            let old_name = apk.path.rsplit('/').next().unwrap_or("").to_string();
            let name = if old_name.ends_with(".apk") && !(old_name == "base.apk" || old_name.starts_with("split_")) && !dir.contains("/data/app") { old_name } else { fname };
            apk.path = format!("{dir}/{name}");
        }
    }

    // ---- the install entry point ---------------------------------------------------------------------------

    /// Install the package staged at `p.code_path` (`PackageManagerService.installPackages`). Returns the
    /// outcome; on failure nothing is changed (the staged files are left for the session to clean up).
    pub fn install_package(&mut self, p: &InstallParams) -> InstallResult {
        match self.install_package_inner(p) {
            Ok(r) => r,
            Err((f, pkgname)) => InstallResult { return_code: f.code, message: Some(f.message), package_name: pkgname, uid: -1, is_update: false, version_code: 0 },
        }
    }

    fn install_package_inner(&mut self, p: &InstallParams) -> Result<InstallResult, (Fail, Option<String>)> {
        let mut pkg = self.source.parse_package(&p.code_path, ParseFlags { skip_verify: false }).map_err(|e| (Fail::from(e), None))?;
        let orig_name = pkg.package_name.clone();
        let nm = Some(orig_name.clone());
        let fail = |f: Fail| (f, nm.clone());
        if !is_valid_package_name(&pkg.package_name) {
            return Err(fail(Fail::new(INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME, format!("Invalid manifest package: {}", pkg.package_name))));
        }
        self.validate_apk_set(&pkg, p).map_err(fail)?;

        // --- preparePackageLI
        if pkg.min_sdk > self.cfg.sdk_int {
            return Err(fail(Fail::new(INSTALL_FAILED_OLDER_SDK, format!("Requires newer sdk version #{} (current version is #{})", pkg.min_sdk, self.cfg.sdk_int))));
        }
        let bypass_low_target = p.install_flags & INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK != 0 || pkg.application.test_only;
        if !bypass_low_target && pkg.target_sdk < self.cfg.min_installable_target_sdk {
            return Err(fail(Fail::new(INSTALL_FAILED_DEPRECATED_SDK_VERSION, format!("App package must target at least SDK version {}, but found {}", self.cfg.min_installable_target_sdk, pkg.target_sdk))));
        }
        if pkg.application.test_only && p.install_flags & INSTALL_ALLOW_TEST == 0 {
            return Err(fail(Fail::new(INSTALL_FAILED_TEST_ONLY, "Failed to install test-only apk. Did you forget to add -t?")));
        }
        if pkg.signing.is_unknown() {
            return Err(fail(Fail::new(INSTALL_PARSE_FAILED_NO_CERTIFICATES, format!("Package {} has no certificates", pkg.package_name))));
        }
        // static shared libraries have synthetic package names (`name_VERSION`)
        pkg.package_name = stored_name(&pkg);
        let manifest_name = pkg.package_name.clone();
        let mut name = manifest_name.clone();

        // `<original-package>`: a package that renamed itself keeps installing under its original name
        // (`InstallPackageHelper.preparePackageLI` / `ScanPackageUtils`): the setting stays under the old
        // name, apps see the new one (`PackageSetting.realName`).
        if p.install_flags & INSTALL_REPLACE_EXISTING != 0 {
            if let Some(old) = self.s.renamed_packages.get(&name).cloned() {
                if pkg.original_packages.contains(&old) && self.s.packages.contains_key(&old) {
                    name = old;
                }
            } else if !self.s.packages.contains_key(&name) {
                if let Some(orig) = pkg.original_packages.iter().find(|o| self.s.packages.contains_key(*o)).cloned() {
                    name = orig;
                }
            }
        }
        let real_name = if name != manifest_name { Some(manifest_name.clone()) } else { None };
        pkg.package_name = name.clone();

        let existing = self.s.packages.get(&name).cloned();
        let replace_flag = p.install_flags & INSTALL_REPLACE_EXISTING != 0;
        let replace = replace_flag && existing.is_some();
        let mut dont_kill = p.install_flags & INSTALL_DONT_KILL_APP != 0;
        let _ = &mut dont_kill;

        if existing.is_none() && p.required_installed_version_code != VERSION_CODE_HIGHEST {
            return Err(fail(Fail::new(INSTALL_FAILED_WRONG_INSTALLED_VERSION, format!("Required installed version code was {} but package is not installed", p.required_installed_version_code))));
        }
        match (&existing, replace_flag) {
            (Some(ex), false) if ex.pkg.is_some() => {
                return Err(fail(Fail::new(INSTALL_FAILED_ALREADY_EXISTS, format!("Attempt to re-install {name} without first uninstalling."))));
            }
            (None, _) => {
                if let Some(r) = self.s.renamed_packages.get(&name) {
                    return Err(fail(Fail::new(INSTALL_FAILED_ALREADY_EXISTS, format!("Attempt to re-install {name} without first uninstalling package running as {r}"))));
                }
                // name collision with an existing static shared library
                if self.s.packages.values().any(|o| o.pkg.as_ref().is_some_and(|op| op.declared_libraries.iter().any(|d| d.kind == LIB_STATIC && d.name == name))) {
                    return Err(fail(Fail::new(INSTALL_FAILED_DUPLICATE_PACKAGE, "The package name is same as an existing shared libs")));
                }
            }
            _ => {}
        }

        if let Some(ex) = &existing {
            // verifyReplacingVersionCode + downgrade
            self.check_replacing_version(ex, &pkg, p).map_err(fail)?;
            if replace {
                if let Some(cur) = &ex.pkg {
                    if cur.target_sdk > SDK_LOLLIPOP_MR1 && pkg.target_sdk <= SDK_LOLLIPOP_MR1 {
                        return Err(fail(Fail::new(INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE, format!("Package {} new target SDK {} doesn't support runtime permissions but the old target SDK {} does.", pkg.package_name, pkg.target_sdk, cur.target_sdk))));
                    }
                    if cur.application.persistent && p.install_flags & INSTALL_STAGED == 0 {
                        return Err(fail(Fail::new(INSTALL_FAILED_INVALID_APK, format!("Package {name} is a persistent app. Persistent apps are not updateable."))));
                    }
                    if cur.is_static_shared_library() && p.install_flags & INSTALL_FROM_ADB == 0 {
                        return Err(fail(Fail::new(INSTALL_FAILED_DUPLICATE_PACKAGE, "Packages declaring static-shared libs cannot be updated")));
                    }
                }
            }
            // signatures: new must be able to update old (or rollback capability)
            let ok = pkg.signing.check_capability(&ex.signing, cap::INSTALLED_DATA) || ex.signing.check_capability(&pkg.signing, cap::ROLLBACK) || (p.install_reason == INSTALL_REASON_ROLLBACK && ex.signing.has_ancestor_or_self(&pkg.signing));
            if !ok && !ex.signing.is_unknown() {
                return Err(fail(Fail::new(INSTALL_FAILED_UPDATE_INCOMPATIBLE, format!("New package has a different signature: {name}"))));
            }
            // disabled system package must agree as well
            if let Some(d) = self.s.disabled_sys_packages.get(&name) {
                if !d.signing.is_unknown() && !pkg.signing.check_capability(&d.signing, cap::INSTALLED_DATA) && !d.signing.check_capability(&pkg.signing, cap::ROLLBACK) {
                    return Err(fail(Fail::new(INSTALL_FAILED_UPDATE_INCOMPATIBLE, format!("Package {name} signatures do not match the system image version"))));
                }
            }
            // sharedUserId must not change
            let old_su = ex.shared_user.clone();
            let leaving_new = pkg.shared_user_max_sdk_version.is_some_and(|m| self.cfg.sdk_int > m);
            let mut new_su = pkg.shared_user_id.clone();
            if old_su.is_none() && leaving_new {
                new_su = None;
            }
            if old_su != new_su && !(old_su.is_some() && leaving_new) {
                return Err(fail(Fail::new(INSTALL_FAILED_UID_CHANGED, format!("Package {} shared user changed from {} to {}", pkg.package_name, old_su.as_deref().unwrap_or("<nothing>"), new_su.as_deref().unwrap_or("<nothing>")))));
            }
            if ex.leaving_shared_user && pkg.shared_user_id.is_some() && !leaving_new {
                return Err(fail(Fail::new(INSTALL_FAILED_UID_CHANGED, format!("Package {} attempting to rejoin {}", pkg.package_name, pkg.shared_user_id.clone().unwrap()))));
            }
        }
        self.check_permission_declarations(&mut pkg).map_err(fail)?;
        self.check_provider_authorities(&pkg).map_err(fail)?;
        let system_app = existing.as_ref().is_some_and(|e| e.is_system());
        self.check_shared_libraries(&pkg, system_app).map_err(fail)?;
        if system_app && p.install_flags & INSTALL_INSTANT_APP != 0 {
            return Err(fail(Fail::new(INSTALL_FAILED_SESSION_INVALID, "Cannot update a system app with an instant app")));
        }
        let abis = self.derive_abis(&pkg, p.abi_override.as_deref()).map_err(fail)?;

        // shared user join check happens in register_package: do a dry run now so nothing is touched on failure
        {
            let su_check = pkg.shared_user_id.clone().filter(|_| !pkg.shared_user_max_sdk_version.is_some_and(|m| self.cfg.sdk_int > m));
            if let Some(su_name) = su_check {
                if let Some(su) = self.s.shared_users.get(&su_name) {
                    if !su.signing.is_unknown() {
                        let others: Vec<SigningDetails> = su.packages.iter().filter(|m| **m != name).filter_map(|m| self.s.packages.get(m)).map(|x| x.signing.clone()).collect();
                        let refs: Vec<&SigningDetails> = others.iter().collect();
                        let join = if existing.is_some() { JoinType::Update } else { JoinType::Install };
                        if !can_join_shared_user(&pkg.signing, &su.signing, &refs, join) {
                            return Err(fail(Fail::new(INSTALL_FAILED_SHARED_USER_INCOMPATIBLE, format!("Package {name} has no signatures that match those in shared user {su_name}; ignoring!"))));
                        }
                        if !pkg.signing.has_common_ancestor(&su.signing) {
                            return Err(fail(Fail::new(INSTALL_FAILED_SHARED_USER_INCOMPATIBLE, format!("Package {name} has a signing lineage that diverges from the lineage of the sharedUserId"))));
                        }
                    }
                }
            }
        }

        // --- place the files: <app_dir>/~~rand==/<pkg>-rand==
        let final_dir = self.random_code_path(&name);
        let parent = final_dir.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
        self.host.mkdirs(&parent).map_err(|e| fail(Fail::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, format!("Failed to rename: {}", e.message))))?;
        if let Err(e) = self.host.rename(&p.code_path, &final_dir) {
            return Err(fail(Fail::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, format!("Failed to rename: {}", e.message))));
        }
        let cleanup = |this: &mut PackageManager| {
            let _ = this.host.remove_all(&final_dir);
        };

        // --- native libraries
        let has_native = !pkg.native_libs.is_empty();
        if has_native && pkg.application.extract_native_libs && pkg.application.has_code {
            for abi in [abis.0.clone(), abis.1.clone()].into_iter().flatten() {
                let req = ExtractLibsRequest { apk_paths: pkg.apks.iter().map(|a| rebase(&a.path, &p.code_path, &final_dir)).collect(), lib_dir: format!("{final_dir}/lib/{}", instruction_set_for_abi(&abi)), abi: abi.clone(), package: name.clone() };
                if let Err(e) = self.host.extract_native_libs(&req) {
                    cleanup(self);
                    return Err(fail(Fail::new(if e.code == INSTALL_SUCCEEDED { INSTALL_FAILED_INTERNAL_ERROR } else { e.code }, format!("Failed to extract native libraries, res={}", e.code))));
                }
            }
        }

        // --- dexopt (before the commit, see module docs)
        if pkg.application.has_code {
            let isas: Vec<String> = {
                let mut v: Vec<String> = vec![];
                let abis_list = [abis.0.clone(), abis.1.clone()];
                let abis_list: Vec<String> = abis_list.into_iter().flatten().collect();
                let isa_src = if abis_list.is_empty() { self.cfg.cpu_abis.first().cloned().into_iter().collect() } else { abis_list };
                for a in isa_src {
                    let isa = instruction_set_for_abi(&a).to_string();
                    if !v.contains(&isa) {
                        v.push(isa);
                    }
                }
                v
            };
            // the app id the package will get (existing, its shared user's, or the next free one: it is only
            // taken at the commit, so a failed dexopt consumes nothing)
            let su_name = pkg.shared_user_id.clone().filter(|_| !pkg.shared_user_max_sdk_version.is_some_and(|m| self.cfg.sdk_int > m));
            let app_id_hint = match (&existing, su_name.and_then(|n| self.s.shared_users.get(&n).map(|s| s.app_id))) {
                (Some(e), _) => e.app_id,
                (None, Some(id)) => id,
                (None, None) => self.s.app_ids.peek_new().unwrap_or(0),
            };
            let target_user = if p.user_id == USER_ALL || p.install_flags & INSTALL_ALL_USERS != 0 { self.all_users().first().copied().unwrap_or(USER_SYSTEM) } else { self.users_for(p.user_id).first().copied().unwrap_or(USER_SYSTEM) };
            let uid_hint = make_uid(target_user, app_id_hint);
            for isa in isas {
                let req = DexoptRequest { package: name.clone(), uid: uid_hint, target_sdk: pkg.target_sdk, code_paths: pkg.apks.iter().filter(|a| a.split_name.is_none() || a.has_code).map(|a| rebase(&a.path, &p.code_path, &final_dir)).collect(), isa, compiler_filter: "speed-profile".into(), reason: "install".into() };
                if let Err(e) = self.host.dexopt(&req) {
                    cleanup(self);
                    return Err(fail(Fail::new(INSTALL_FAILED_DEXOPT, format!("Dexopt failed for {name}: {}", e.message))));
                }
            }
        }

        // --- kill the running app (replace)
        if replace {
            let ex = existing.as_ref().unwrap();
            for u in self.s.packages[&name].query_installed_users(&self.cfg.users, true) {
                if p.install_flags & INSTALL_DONT_KILL_APP == 0 {
                    self.host.kill_app(&name, make_uid(u, ex.app_id), u, "replace pkg");
                }
            }
        }

        // --- commit
        let now = self.host.now_ms();
        let target_users: Vec<i32> = if p.user_id == USER_ALL || p.install_flags & INSTALL_ALL_USERS != 0 { self.all_users() } else { self.users_for(p.user_id) };
        let old_code_path = existing.as_ref().map(|e| e.code_path.clone());
        // a system package updated from /data: remember the system version
        let mut disabled_now = false;
        if let Some(ex) = &existing {
            if ex.is_system() && !ex.updated_system_app && !self.s.disabled_sys_packages.contains_key(&name) {
                let mut shadow = ex.clone();
                shadow.updated_system_app = false;
                self.s.disabled_sys_packages.insert(name.clone(), shadow);
                if let Some(su) = &ex.shared_user {
                    if let Some(s) = self.s.shared_users.get_mut(su) {
                        s.disabled_packages.insert(name.clone());
                    }
                }
                disabled_now = true;
            }
        }
        let prev_src = existing.as_ref().map(|e| e.install_source.clone()).unwrap_or_default();
        let installer = p.installer_package_name.clone();
        let update_owner = if p.request_update_ownership { installer.clone().or(prev_src.update_owner_package_name.clone()) } else { prev_src.update_owner_package_name.clone() };
        let src = InstallSource {
            initiating_package_name: p.initiating_package_name.clone().or(installer.clone()),
            originating_package_name: p.originating_package_name.clone(),
            installer_package_name: installer.clone(),
            update_owner_package_name: update_owner,
            installer_attribution_tag: None,
            package_source: p.package_source,
            is_orphaned: false,
            is_initiating_package_uninstalled: false,
        };
        let (flags, pflags) = existing.as_ref().map(|e| (e.flags, e.private_flags)).unwrap_or((0, 0));
        let ctx = RegisterCtx {
            code_path: final_dir.clone(),
            flags,
            private_flags: pflags,
            install_users: target_users.clone(),
            install_reason: p.install_reason,
            install_source: Some(src),
            now,
            update_times: true,
            file_mtime: None,
            stopped: true,
            abis: abis.clone(),
            abi_override: p.abi_override.clone(),
            volume_uuid: p.volume_uuid.clone(),
            system_scan: false,
            fixed_app_id: None,
            hidden_until_installed: false,
            real_name: real_name.clone(),
        };
        if let Err(f) = self.register_package(pkg.clone(), ctx) {
            if disabled_now {
                self.s.disabled_sys_packages.remove(&name);
            }
            cleanup(self);
            return Err(fail(f));
        }
        if disabled_now {
            self.s.packages.get_mut(&name).unwrap().updated_system_app = true;
        }
        let app_id_ = self.s.packages[&name].app_id;
        let first_time_users: Vec<i32> = target_users.clone();

        // app data
        for u in &first_time_users {
            let req = CreateAppDataRequest { package: name.clone(), user_id: *u, flags: 3, app_id: app_id_, se_info: self.s.packages[&name].se_info.clone(), target_sdk: pkg.target_sdk, volume_uuid: p.volume_uuid.clone() };
            match self.host.create_app_data(&req) {
                Ok(()) => {
                    self.s.packages.get_mut(&name).unwrap().modify_user_state(*u).data_exists = true;
                }
                Err(e) => self.warn(format!("Failed to create app data for {name} user {u}: {}", e.message)),
            }
        }
        // permissions (rbperm)
        self.host.grant_permissions(&GrantPermissionsRequest {
            package: name.clone(),
            app_id: app_id_,
            user_ids: first_time_users.clone(),
            grant_all_requested: p.install_flags & INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS != 0,
            whitelisted_restricted: p.whitelisted_restricted_permissions.clone(),
            is_update: replace,
            is_system: system_app,
            package_info: ParsedPackageRef::of(&pkg),
        });
        self.s.record_changed(first_time_users.first().copied().unwrap_or(USER_SYSTEM), &name);
        self.clear_implicit_grants_for(app_id_);
        self.invalidate();
        self.write_settings();

        // the previous code (not for system partitions)
        if replace {
            if let Some(old) = old_code_path {
                if old != final_dir && !is_system_path(&old) {
                    let _ = self.host.remove_all(&old);
                }
            }
        }

        // broadcasts (handlePackagePostInstall)
        let uid0 = make_uid(first_time_users.first().copied().unwrap_or(USER_SYSTEM), app_id_);
        let all_users_bc = USER_ALL;
        if replace {
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REMOVED, all_users_bc).pkg(&name).extra(EXTRA_UID, Extra::Int(uid0)).extra(EXTRA_REPLACING, Extra::Bool(true)).extra(EXTRA_DATA_REMOVED, Extra::Bool(false)));
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_ADDED, all_users_bc).pkg(&name).extra(EXTRA_UID, Extra::Int(uid0)).extra(EXTRA_REPLACING, Extra::Bool(true)));
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REPLACED, all_users_bc).pkg(&name).extra(EXTRA_UID, Extra::Int(uid0)));
            self.host.broadcast(Broadcast::new(ACTION_MY_PACKAGE_REPLACED, all_users_bc).pkg(&name).to(&name).extra(EXTRA_UID, Extra::Int(uid0)));
        } else {
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_ADDED, all_users_bc).pkg(&name).extra(EXTRA_UID, Extra::Int(uid0)));
        }
        Ok(InstallResult { return_code: INSTALL_SUCCEEDED, message: None, package_name: Some(name), uid: uid0, is_update: replace, version_code: pkg.version_code })
    }

    /// `installExistingPackageAsUser(packageName, userId, installFlags, installReason, whiteListedPermissions)`:
    /// make an already-known package (installed for another user, or system app uninstalled for the user)
    /// available to `user_id`. Returns an `INSTALL_*` code.
    pub fn install_existing_package(&mut self, caller: Caller, package: &str, user_id: i32, install_flags: i32, install_reason: i32) -> i32 {
        if !self.user_exists(user_id) {
            return INSTALL_FAILED_USER_RESTRICTED;
        }
        if !caller.is_system_or_root_or_shell() && !self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_PACKAGES") {
            return INSTALL_FAILED_USER_RESTRICTED;
        }
        let name = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&name) else { return INSTALL_FAILED_INVALID_URI };
        if ps.pkg.is_none() {
            return INSTALL_FAILED_INVALID_URI;
        }
        let already = ps.user_state(user_id).installed;
        let now = self.host.now_ms();
        let (app_id_, target_sdk, se_info) = (ps.app_id, ps.target_sdk_version, ps.se_info.clone());
        let pkg = ps.pkg.clone().unwrap();
        let ps = self.s.packages.get_mut(&name).unwrap();
        let st = ps.modify_user_state(user_id);
        if !already {
            st.installed = true;
            st.hidden = false;
            st.first_install_time = now;
            st.install_reason = install_reason;
            st.stopped = true;
            st.not_launched = true;
        }
        if install_flags & INSTALL_ALL_USERS != 0 {
            // leave other users alone: the flag selects users at the session level
        }
        self.s.packages.get_mut(&name).unwrap().hidden_until_installed = false;
        if !already {
            let req = CreateAppDataRequest { package: name.clone(), user_id, flags: 3, app_id: app_id_, se_info, target_sdk, volume_uuid: None };
            if self.host.create_app_data(&req).is_ok() {
                self.s.packages.get_mut(&name).unwrap().modify_user_state(user_id).data_exists = true;
            }
            self.host.grant_permissions(&GrantPermissionsRequest { package: name.clone(), app_id: app_id_, user_ids: vec![user_id], grant_all_requested: false, whitelisted_restricted: vec![], is_update: false, is_system: self.s.packages[&name].is_system(), package_info: ParsedPackageRef::of(&pkg) });
            self.s.record_changed(user_id, &name);
            self.invalidate();
            self.write_settings();
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_ADDED, user_id).pkg(&name).extra(EXTRA_UID, Extra::Int(make_uid(user_id, app_id_))));
        }
        INSTALL_SUCCEEDED
    }
}

/// The name a package is stored under: static shared libraries get a synthetic `<name>_<version>`
/// (`PackageManagerService.renameStaticSharedLibraryPackage`) so several versions can coexist.
pub(crate) fn stored_name(pkg: &ParsedPackage) -> String {
    match pkg.declared_libraries.iter().find(|l| l.kind == LIB_STATIC) {
        Some(l) => format!("{}_{}", pkg.package_name, l.version),
        None => pkg.package_name.clone(),
    }
}

/// `/system`, `/vendor`, ... code paths are read-only partitions.
pub(crate) fn is_system_path(p: &str) -> bool {
    ["/system/", "/vendor/", "/product/", "/system_ext/", "/odm/", "/oem/", "/apex/"].iter().any(|s| p.starts_with(s))
}

fn rebase(path: &str, from: &str, to: &str) -> String {
    match path.strip_prefix(from) {
        Some(rest) => format!("{to}{rest}"),
        None => {
            let f = path.rsplit('/').next().unwrap_or(path);
            format!("{to}/{f}")
        }
    }
}

/// Everything `register_package` needs besides the parsed package.
#[derive(Debug, Clone)]
pub(crate) struct RegisterCtx {
    pub code_path: String,
    /// `ApplicationInfo.FLAG_SYSTEM` (and friends) for the setting.
    pub flags: u32,
    pub private_flags: u32,
    pub install_users: Vec<i32>,
    pub install_reason: i32,
    pub install_source: Option<InstallSource>,
    pub now: i64,
    /// Set `lastUpdateTime = now` (installs) vs the file's mtime (boot scan).
    pub update_times: bool,
    pub file_mtime: Option<i64>,
    /// Newly installed users start stopped / not launched (third-party installs); system apps are not.
    pub stopped: bool,
    pub abis: (Option<String>, Option<String>),
    pub abi_override: Option<String>,
    pub volume_uuid: Option<String>,
    pub system_scan: bool,
    pub fixed_app_id: Option<i32>,
    pub hidden_until_installed: bool,
    /// The manifest name when the setting is stored under an original name.
    pub real_name: Option<String>,
}
