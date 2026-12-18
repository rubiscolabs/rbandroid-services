//! The read side of `IPackageManager`: package/application/component info, listings, uid/name
//! mappings, signature comparison, install source, features, libraries, and the enabled/hidden/suspended/
//! stopped state setters (with their `PACKAGE_CHANGED` broadcasts).
//!
//! Every query takes the [`Caller`] (visibility filtering) and the `user_id`. A package filtered by
//! `AppsFilter` behaves exactly like a package that does not exist.

use crate::consts::*;
use crate::host::*;
use crate::infogen::*;
use crate::info::*;
use crate::intent::ComponentName;
use crate::model::*;
use crate::pm::*;
use crate::settings::*;
use std::collections::BTreeMap;

impl PackageManager {
    // ---- name resolution (renamed packages) -----------------------------------------------------

    /// `resolveInternalPackageName`: a package renamed via `<original-package>` is stored under its original
    /// name; callers may use either.
    pub(crate) fn resolve_internal_name(&self, name: &str) -> String {
        if self.s.packages.contains_key(name) {
            return name.to_string();
        }
        if let Some(orig) = self.s.renamed_packages.get(name) {
            if self.s.packages.contains_key(orig) {
                return orig.clone();
            }
        }
        name.to_string()
    }

    pub fn current_to_canonical_package_names(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|n| self.s.renamed_packages.get(n).cloned().unwrap_or_else(|| n.clone())).collect()
    }

    pub fn canonical_to_current_package_names(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|n| self.s.renamed_packages.iter().find(|(_, orig)| *orig == n).map(|(new, _)| new.clone()).unwrap_or_else(|| n.clone())).collect()
    }

    fn check_user(&self, user_id: i32) -> bool {
        self.user_exists(user_id)
    }

    // ---- package / application info -----------------------------------------------------------

    /// `getPackageInfo(packageName, flags, userId)`. `None` = not found / filtered.
    pub fn get_package_info(&self, caller: Caller, package: &str, flags: i64, user_id: i32) -> Option<PackageInfo> {
        self.get_package_info_versioned(caller, package, VERSION_CODE_HIGHEST, flags, user_id)
    }

    /// `getPackageInfoVersioned` (`getPackageInfoInternalBody`).
    pub fn get_package_info_versioned(&self, caller: Caller, package: &str, version_code: i64, flags: i64, user_id: i32) -> Option<PackageInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        let name = self.resolve_internal_name(package);
        if flags & MATCH_FACTORY_ONLY != 0 {
            if let Some(dps) = self.s.disabled_sys_packages.get(&name) {
                if self.filter_shared_lib_package(caller, dps, user_id, flags) || self.should_filter_application(caller, Some(dps), user_id) {
                    return None;
                }
                return self.generate_package_info(caller, dps, flags, user_id);
            }
        }
        let ps = self.s.packages.get(&name);
        if flags & MATCH_FACTORY_ONLY != 0 {
            if let Some(ps) = ps {
                if ps.pkg.is_some() && !ps.is_system() {
                    return None;
                }
            }
        }
        if let Some(ps) = ps {
            if ps.pkg.is_some() {
                if version_code != VERSION_CODE_HIGHEST && ps.version_code != version_code {
                    return None;
                }
                if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                    return None;
                }
                return self.generate_package_info(caller, ps, flags, user_id);
            }
        }
        if flags & MATCH_FACTORY_ONLY == 0 && flags & (MATCH_KNOWN_PACKAGES | MATCH_ARCHIVED_PACKAGES) != 0 {
            let ps = self.s.packages.get(&name)?;
            if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                return None;
            }
            return self.generate_package_info(caller, ps, flags, user_id);
        }
        None
    }

    /// `getApplicationInfo(packageName, flags, userId)`.
    pub fn get_application_info(&self, caller: Caller, package: &str, flags: i64, user_id: i32) -> Option<ApplicationInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        let name = self.resolve_internal_name(package);
        let ps = self.s.packages.get(&name);
        if let Some(ps) = ps {
            if let Some(pkg) = &ps.pkg {
                if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                    return None;
                }
                // "isEnabledLP() does not apply here - always return info"
                return self.generate_application_info(ps, pkg, flags, user_id);
            }
        }
        if flags & (MATCH_KNOWN_PACKAGES | MATCH_ARCHIVED_PACKAGES) != 0 {
            let ps = ps?;
            if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                return None;
            }
            return self.generate_package_info(caller, ps, flags, user_id).and_then(|pi| pi.application_info);
        }
        None
    }

    pub fn get_target_sdk_version(&self, caller: Caller, package: &str) -> i32 {
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), USER_SYSTEM) => ps.target_sdk_version,
            _ => -1,
        }
    }

    /// `getInstalledPackages(flags, userId)`: order = `mPackages` (`ArrayMap` by `String.hashCode()`),
    /// with `MATCH_UNINSTALLED_PACKAGES`/`MATCH_ARCHIVED_PACKAGES` iterating `Settings.mPackages` too.
    pub fn get_installed_packages(&self, caller: Caller, flags: i64, user_id: i32) -> Vec<PackageInfo> {
        if !self.check_user(user_id) {
            return vec![];
        }
        let flags = update_flags(flags);
        let list_uninstalled = flags & MATCH_KNOWN_PACKAGES != 0;
        let list_factory = flags & MATCH_FACTORY_ONLY != 0;
        let list_archived_only = !list_uninstalled && flags & MATCH_ARCHIVED_PACKAGES != 0;
        let mut out = vec![];
        for name in self.ordered_names() {
            let mut ps = &self.s.packages[&name];
            if !(list_uninstalled || list_archived_only) && ps.pkg.is_none() {
                continue; // mPackages only holds scanned packages
            }
            if list_factory {
                if !ps.is_system() {
                    continue;
                }
                if let Some(d) = self.s.disabled_sys_packages.get(&name) {
                    ps = d;
                }
            }
            if list_archived_only && !ps.user_state(user_id).installed {
                continue;
            }
            if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                continue;
            }
            if let Some(pi) = self.generate_package_info(caller, ps, flags, user_id) {
                out.push(pi);
            }
        }
        out
    }

    /// `getInstalledApplications(flags, userId)` (`ComputerEngine.getInstalledApplicationsBody`).
    pub fn get_installed_applications(&self, caller: Caller, flags: i64, user_id: i32) -> Vec<ApplicationInfo> {
        if !self.check_user(user_id) {
            return vec![];
        }
        let flags = update_flags(flags);
        let list_uninstalled = flags & MATCH_KNOWN_PACKAGES != 0;
        let mut out = vec![];
        for name in self.ordered_names() {
            let ps = &self.s.packages[&name];
            if !list_uninstalled && ps.pkg.is_none() {
                continue;
            }
            if self.filter_shared_lib_package(caller, ps, user_id, flags) || self.should_filter_application(caller, Some(ps), user_id) {
                continue;
            }
            let ai = match &ps.pkg {
                Some(pkg) => self.generate_application_info(ps, pkg, flags, user_id),
                None => self.generate_package_info(caller, ps, flags, user_id).and_then(|p| p.application_info),
            };
            if let Some(ai) = ai {
                out.push(ai);
            }
        }
        out
    }

    /// `getPersistentApplications(flags)`: persistent apps of the system image (`FLAG_PERSISTENT`; a
    /// non-system persistent app only counts when explicitly allowed: not in Rubisco).
    pub fn get_persistent_applications(&self, _caller: Caller, flags: i64) -> Vec<ApplicationInfo> {
        let mut out = vec![];
        for name in self.ordered_names() {
            let ps = &self.s.packages[&name];
            let Some(pkg) = &ps.pkg else { continue };
            if pkg.application.persistent && ps.is_system() && !self.cfg.safe_mode {
                if let Some(ai) = self.generate_application_info(ps, pkg, update_flags(flags), USER_SYSTEM) {
                    out.push(ai);
                }
            }
        }
        out
    }

    pub fn is_package_available(&self, caller: Caller, package: &str, user_id: i32) -> bool {
        if !self.check_user(user_id) {
            return false;
        }
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if ps.pkg.is_some() => !self.should_filter_application(caller, Some(ps), user_id) && ps.user_state(user_id).installed && !ps.user_state(user_id).hidden,
            _ => false,
        }
    }

    /// `checkPackageStartable`: throws `SecurityException` if the package is suspended/hidden/uninstalled or
    /// stopped-and-quarantined for the user.
    pub fn check_package_startable(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<()> {
        let ps = self.s.packages.get(&self.resolve_internal_name(package));
        let Some(ps) = ps.filter(|p| !self.should_filter_application(caller, Some(p), user_id)) else {
            return Err(PmError::Security(format!("Package {package} was not found!")));
        };
        let st = ps.user_state(user_id);
        if !st.installed {
            return Err(PmError::Security(format!("Package {package} was not found!")));
        }
        if st.is_suspended() {
            return Err(PmError::Security(format!("Package {package} suspended")));
        }
        if st.hidden {
            return Err(PmError::Security(format!("Package {package} is hidden")));
        }
        Ok(())
    }

    // ---- component infos -----------------------------------------------------------------------

    fn component_setting<'a>(&'a self, caller: Caller, comp: &ComponentName, user_id: i32) -> Option<&'a PackageSetting> {
        let ps = self.s.packages.get(&self.resolve_internal_name(&comp.package))?;
        if self.should_filter_application(caller, Some(ps), user_id) {
            return None;
        }
        Some(ps)
    }

    /// `getActivityInfo`: visible if `isMatch(...)` for the flags or `MATCH_UNINSTALLED...` rules; also
    /// checks `checkUseInstalledOrHidden`.
    pub fn get_activity_info(&self, caller: Caller, comp: &ComponentName, flags: i64, user_id: i32) -> Option<ActivityInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags) | MATCH_QUARANTINED_COMPONENTS;
        let ps = self.component_setting(caller, comp, user_id)?;
        let pkg = ps.pkg.clone()?;
        let a = pkg.find_activity(&comp.class).or_else(|| pkg.find_receiver(&comp.class).filter(|_| false))?;
        let state = ps.user_state(user_id);
        if !is_match(&state, ps.is_system(), pkg.application.enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, flags) {
            return None;
        }
        self.generate_activity_info(ps, &pkg, a, flags, user_id, None)
    }

    /// `getReceiverInfo`.
    pub fn get_receiver_info(&self, caller: Caller, comp: &ComponentName, flags: i64, user_id: i32) -> Option<ActivityInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        let ps = self.component_setting(caller, comp, user_id)?;
        let pkg = ps.pkg.clone()?;
        let a = pkg.find_receiver(&comp.class)?;
        let state = ps.user_state(user_id);
        if !is_match(&state, ps.is_system(), pkg.application.enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, flags) {
            return None;
        }
        self.generate_activity_info(ps, &pkg, a, flags, user_id, None)
    }

    pub fn get_service_info(&self, caller: Caller, comp: &ComponentName, flags: i64, user_id: i32) -> Option<ServiceInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        let ps = self.component_setting(caller, comp, user_id)?;
        let pkg = ps.pkg.clone()?;
        let s = pkg.find_service(&comp.class)?;
        let state = ps.user_state(user_id);
        if !is_match(&state, ps.is_system(), pkg.application.enabled, s.c.enabled, s.c.direct_boot_aware, &s.c.name, flags) {
            return None;
        }
        self.generate_service_info(ps, &pkg, s, flags, user_id, None)
    }

    pub fn get_provider_info(&self, caller: Caller, comp: &ComponentName, flags: i64, user_id: i32) -> Option<ProviderInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        let ps = self.component_setting(caller, comp, user_id)?;
        let pkg = ps.pkg.clone()?;
        let p = pkg.find_provider(&comp.class)?;
        let state = ps.user_state(user_id);
        if !is_match(&state, ps.is_system(), pkg.application.enabled, p.c.enabled, p.c.direct_boot_aware, &p.c.name, flags) {
            return None;
        }
        self.generate_provider_info(ps, &pkg, p, flags, user_id, None)
    }

    /// `resolveContentProvider(name, flags, userId)`: the provider owning authority `name`.
    pub fn resolve_content_provider(&self, caller: Caller, authority: &str, flags: i64, user_id: i32) -> Option<ProviderInfo> {
        if !self.check_user(user_id) {
            return None;
        }
        let flags = update_flags(flags);
        // `ComponentResolver.mProvidersByAuthority`: first registered owner wins; iterate packages by name
        for name in self.s.packages.keys() {
            let ps = &self.s.packages[name];
            let Some(pkg) = &ps.pkg else { continue };
            for p in &pkg.providers {
                if p.authorities.iter().any(|a| a == authority) {
                    let state = ps.user_state(user_id);
                    if !is_match(&state, ps.is_system(), pkg.application.enabled, p.c.enabled, p.c.direct_boot_aware, &p.c.name, flags) {
                        continue;
                    }
                    if self.should_filter_application(caller, Some(ps), user_id) {
                        return None;
                    }
                    return self.generate_provider_info(ps, pkg, p, flags, user_id, None);
                }
            }
        }
        None
    }

    /// `resolveContentProviderForUid`: as the given uid sees it.
    pub fn resolve_content_provider_for_uid(&self, caller: Caller, authority: &str, flags: i64, user_id: i32, uid: i32) -> PmResult<Option<ProviderInfo>> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("resolveContentProviderForUid requires a system caller".into()));
        }
        Ok(self.resolve_content_provider(Caller::new(uid), authority, flags, user_id))
    }

    /// `queryContentProviders(processName, uid, flags, metaDataKey)`: providers running in `process_name`
    /// (or any process when `None`) owned by `uid` (or any if `uid < 0`), `initOrder`-sorted.
    pub fn query_content_providers(&self, caller: Caller, process_name: Option<&str>, uid: i32, flags: i64, meta_data_key: Option<&str>) -> Vec<ProviderInfo> {
        let flags = update_flags(flags);
        let mut out: Vec<ProviderInfo> = vec![];
        for name in self.s.packages.keys() {
            let ps = &self.s.packages[name];
            let Some(pkg) = &ps.pkg else { continue };
            if uid >= 0 && app_id(uid) != ps.app_id {
                continue;
            }
            if self.should_filter_application(caller, Some(ps), user_id(uid.max(0))) {
                continue;
            }
            let state = ps.user_state(user_id(uid.max(0)));
            for p in &pkg.providers {
                if p.authorities.is_empty() {
                    continue;
                }
                let proc_name = p.c.process_name.clone().unwrap_or_else(|| pkg.application.process_name.clone());
                if process_name.is_some_and(|pn| pn != proc_name) {
                    continue;
                }
                if meta_data_key.is_some_and(|k| !p.c.meta_data.iter().any(|m| m.name == k)) {
                    continue;
                }
                if !is_match(&state, ps.is_system(), pkg.application.enabled, p.c.enabled, p.c.direct_boot_aware, &p.c.name, flags) {
                    continue;
                }
                if let Some(pi) = self.generate_provider_info(ps, pkg, p, flags, user_id(uid.max(0)), None) {
                    out.push(pi);
                }
            }
        }
        out.sort_by_key(|p| p.init_order);
        out.reverse(); // ProviderInitOrder: higher initOrder first
        out
    }

    /// `queryInstrumentationAsUser(targetPackage, flags, userId)`.
    pub fn query_instrumentation(&self, caller: Caller, target_package: Option<&str>, flags: i64, user_id: i32) -> Vec<InstrumentationInfo> {
        let mut out = vec![];
        for name in self.ordered_names() {
            let ps = &self.s.packages[&name];
            let Some(pkg) = &ps.pkg else { continue };
            if self.should_filter_application(caller, Some(ps), user_id) {
                continue;
            }
            for i in &pkg.instrumentations {
                if target_package.is_none_or(|t| t == i.target_package) {
                    if let Some(ii) = self.instrumentation_infos(ps, pkg, flags, user_id).into_iter().find(|x| x.name == i.name) {
                        out.push(ii);
                    }
                }
            }
        }
        out
    }

    pub fn get_instrumentation_info(&self, caller: Caller, comp: &ComponentName, flags: i64, user_id: i32) -> Option<InstrumentationInfo> {
        let ps = self.component_setting(caller, comp, user_id)?;
        let pkg = ps.pkg.clone()?;
        self.instrumentation_infos(ps, &pkg, flags, user_id).into_iter().find(|i| i.name == comp.class)
    }

    // ---- uid / name mappings --------------------------------------------------------------------

    /// `getPackageUid(packageName, flags, userId)`; `-1` when unknown or filtered.
    pub fn get_package_uid(&self, caller: Caller, package: &str, flags: i64, user_id: i32) -> i32 {
        if !self.check_user(user_id) {
            return -1;
        }
        let flags = update_flags(flags);
        let name = self.resolve_internal_name(package);
        if let Some(ps) = self.s.packages.get(&name) {
            if ps.pkg.is_some() {
                if !is_available(&ps.user_state(user_id), flags) || self.should_filter_application(caller, Some(ps), user_id) {
                    return -1;
                }
                return make_uid(user_id, ps.app_id);
            }
            if flags & MATCH_KNOWN_PACKAGES != 0 && is_available(&ps.user_state(user_id), flags) && !self.should_filter_application(caller, Some(ps), user_id) {
                return make_uid(user_id, ps.app_id);
            }
        }
        -1
    }

    /// `getPackageGids(packageName, flags, userId)`; `None` when unknown.
    pub fn get_package_gids(&self, caller: Caller, package: &str, flags: i64, user_id: i32) -> Option<Vec<i32>> {
        let flags = update_flags(flags);
        let name = self.resolve_internal_name(package);
        let ps = self.s.packages.get(&name)?;
        if ps.pkg.is_none() && flags & MATCH_KNOWN_PACKAGES == 0 {
            return None;
        }
        if !is_available(&ps.user_state(user_id), flags) || self.should_filter_application(caller, Some(ps), user_id) {
            return None;
        }
        Some(self.host.gids_for_uid(make_uid(user_id, ps.app_id)))
    }

    /// `getPackagesForUid(uid)`: all packages sharing the uid (filtered by visibility); `None` if none.
    pub fn get_packages_for_uid(&self, caller: Caller, uid: i32) -> Option<Vec<String>> {
        let user = user_id(uid);
        let names: Vec<String> = self
            .packages_for_uid_internal(uid)
            .into_iter()
            .filter(|n| self.s.packages.get(n).is_some_and(|ps| ps.user_state(user).installed || ps.pkg.is_some()))
            .filter(|n| !self.should_filter_application(caller, self.s.packages.get(n), user))
            .collect();
        if names.is_empty() { None } else { Some(names) }
    }

    /// `getNameForUid(uid)`: package name, or `shared:<name>` for a shared uid.
    pub fn get_name_for_uid(&self, caller: Caller, uid: i32) -> Option<String> {
        let user = user_id(uid);
        match self.s.app_ids.get(app_id(uid))? {
            IdOwner::Package(n) => {
                let ps = self.s.packages.get(n)?;
                if self.should_filter_application(caller, Some(ps), user) {
                    return None;
                }
                Some(n.clone())
            }
            IdOwner::SharedUser(n) => {
                let su = self.s.shared_users.get(n)?;
                // filtered if every member is filtered
                if !su.packages.is_empty() && su.packages.iter().all(|m| self.should_filter_application(caller, self.s.packages.get(m), user)) {
                    return None;
                }
                Some(format!("shared:{n}"))
            }
        }
    }

    pub fn get_names_for_uids(&self, caller: Caller, uids: &[i32]) -> Vec<Option<String>> {
        uids.iter().map(|u| self.get_name_for_uid(caller, *u)).collect()
    }

    /// `getUidForSharedUser(sharedUserName)`: `-1` if unknown.
    pub fn get_uid_for_shared_user(&self, _caller: Caller, name: &str) -> i32 {
        self.s.shared_users.get(name).map(|s| s.app_id).unwrap_or(-1)
    }

    /// `getFlagsForUid` (`ApplicationInfo.flags` of the id's owner).
    pub fn get_flags_for_uid(&self, uid: i32) -> i32 {
        match self.s.app_ids.get(app_id(uid)) {
            Some(IdOwner::SharedUser(n)) => self.s.shared_users.get(n).map(|s| s.flags as i32).unwrap_or(0),
            Some(IdOwner::Package(n)) => self.s.packages.get(n).map(|p| p.flags as i32).unwrap_or(0),
            None => 0,
        }
    }
    pub fn get_private_flags_for_uid(&self, uid: i32) -> i32 {
        match self.s.app_ids.get(app_id(uid)) {
            Some(IdOwner::SharedUser(n)) => self.s.shared_users.get(n).map(|s| s.private_flags as i32).unwrap_or(0),
            Some(IdOwner::Package(n)) => self.s.packages.get(n).map(|p| p.private_flags as i32).unwrap_or(0),
            None => 0,
        }
    }
    pub fn is_uid_privileged(&self, uid: i32) -> bool {
        let a = app_id(uid);
        match self.s.app_ids.get(a) {
            Some(IdOwner::SharedUser(n)) => self.s.shared_users.get(n).is_some_and(|s| s.packages.iter().any(|p| self.s.packages.get(p).is_some_and(|ps| ps.is_privileged()))),
            Some(IdOwner::Package(n)) => self.s.packages.get(n).is_some_and(|p| p.is_privileged()),
            None => false,
        }
    }

    pub fn get_all_packages(&self, caller: Caller) -> Vec<String> {
        self.ordered_names().into_iter().filter(|n| self.s.packages.get(n).is_some_and(|ps| ps.pkg.is_some() && !self.should_filter_application(caller, Some(ps), caller.user_id()))).collect()
    }

    // ---- signatures -----------------------------------------------------------------------------

    /// `checkSignatures(pkg1, pkg2, userId)`: `SIGNATURE_*`.
    pub fn check_signatures(&self, caller: Caller, pkg1: &str, pkg2: &str, user_id: i32) -> i32 {
        let get = |n: &str| self.s.packages.get(&self.resolve_internal_name(n)).filter(|ps| ps.pkg.is_some() && !self.should_filter_application(caller, Some(ps), user_id));
        match (get(pkg1), get(pkg2)) {
            (Some(a), Some(b)) => compare_signatures(&a.signing, &b.signing),
            _ => SIGNATURE_UNKNOWN_PACKAGE,
        }
    }

    /// `checkUidSignatures(uid1, uid2)`.
    pub fn check_uid_signatures(&self, caller: Caller, uid1: i32, uid2: i32) -> i32 {
        let sig = |uid: i32| -> Option<crate::signing::SigningDetails> {
            let user = user_id(uid);
            match self.s.app_ids.get(app_id(uid))? {
                IdOwner::Package(n) => {
                    let ps = self.s.packages.get(n)?;
                    if self.should_filter_application(caller, Some(ps), user) { None } else { Some(ps.signing.clone()) }
                }
                IdOwner::SharedUser(n) => {
                    let su = self.s.shared_users.get(n)?;
                    if su.packages.iter().all(|m| self.should_filter_application(caller, self.s.packages.get(m), user)) { None } else { Some(su.signing.clone()) }
                }
            }
        };
        match (sig(uid1), sig(uid2)) {
            (Some(a), Some(b)) => compare_signatures(&a, &b),
            _ => SIGNATURE_UNKNOWN_PACKAGE,
        }
    }

    /// `hasSigningCertificate(packageName, certificate, type)`: `CERT_INPUT_RAW_X509`(0) compares the cert
    /// bytes, `CERT_INPUT_SHA256`(1) the SHA-256 (the adapter pre-hashes: pass the digest as `certificate`
    /// and let [`PackageManager::set_cert_hasher`] map; here only raw certificates are compared).
    pub fn has_signing_certificate(&self, caller: Caller, package: &str, certificate: &[u8], cert_type: i32) -> bool {
        if cert_type != 0 && cert_type != 1 {
            return false;
        }
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if ps.pkg.is_some() && !self.should_filter_application(caller, Some(ps), caller.user_id()) => {
                // restricted signature spoofing (docs/GOOGLE.md 3): the same certificate `getPackageInfo` reports
                let spoofed = ps.pkg.as_ref().and_then(|pkg| self.reported_signing(ps, pkg));
                let signing = spoofed.as_ref().unwrap_or(&ps.signing);
                if cert_type == 1 { signing.has_sha256_certificate(certificate) } else { signing.has_certificate(certificate) }
            }
            _ => false,
        }
    }

    pub fn has_uid_signing_certificate(&self, caller: Caller, uid: i32, certificate: &[u8], cert_type: i32) -> bool {
        if cert_type != 0 {
            return false; // (the uid flavour with a digest is not mirrored yet)
        }
        let user = user_id(uid);
        match self.s.app_ids.get(app_id(uid)) {
            Some(IdOwner::Package(n)) => self.s.packages.get(n).is_some_and(|ps| !self.should_filter_application(caller, Some(ps), user) && ps.signing.has_certificate(certificate)),
            Some(IdOwner::SharedUser(n)) => self.s.shared_users.get(n).is_some_and(|su| su.signing.has_certificate(certificate)),
            None => false,
        }
    }

    // ---- install source ------------------------------------------------------------------------

    /// `getInstallerPackageName(packageName)` (deprecated API): the installer, if visible and still installed.
    pub fn get_installer_package_name(&self, caller: Caller, package: &str) -> PmResult<Option<String>> {
        let name = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&name) else { return Err(PmError::IllegalArgument(format!("Unknown package: {package}"))) };
        if self.should_filter_full(caller, Some(ps), caller.user_id(), true) {
            return Err(PmError::IllegalArgument(format!("Unknown package: {package}")));
        }
        let inst = ps.install_source.installer_package_name.clone();
        Ok(inst.filter(|i| self.s.packages.get(i).is_some_and(|p| !self.should_filter_full(caller, Some(p), caller.user_id(), true))))
    }

    /// `getInstallSourceInfo(packageName, userId)` with the visibility rules of `ComputerEngine`.
    pub fn get_install_source_info(&self, caller: Caller, package: &str, user_id: i32) -> Option<InstallSourceInfo> {
        let ps = self.s.packages.get(&self.resolve_internal_name(package))?;
        if self.should_filter_full(caller, Some(ps), user_id, true) {
            return None;
        }
        let src = &ps.install_source;
        let visible = |n: &Option<String>| -> Option<String> {
            let n = n.as_ref()?;
            let p = self.s.packages.get(n)?;
            if self.should_filter_full(caller, Some(p), user_id, true) { None } else { Some(n.clone()) }
        };
        let installer = visible(&src.installer_package_name);
        let caller_is_owner = |n: &str| caller.uid == SYSTEM_UID || self.s.packages.get(n).is_some_and(|p| p.app_id == caller.app_id());
        let update_owner = match &src.update_owner_package_name {
            Some(o) if visible(&src.update_owner_package_name).is_some() || caller_is_owner(o) && false => Some(o.clone()),
            _ => None,
        };
        let initiating = if src.is_initiating_package_uninstalled {
            if ps.app_id == caller.app_id() { src.initiating_package_name.clone() } else { None }
        } else if src.initiating_package_name == src.installer_package_name {
            installer.clone()
        } else {
            visible(&src.initiating_package_name)
        };
        let mut originating = visible(&src.originating_package_name);
        if originating.is_some() && !self.is_installer_caller(caller) {
            originating = None;
        }
        let initiating_signing = initiating.as_ref().and_then(|i| self.s.packages.get(i)).map(|p| p.signing.clone()).filter(|s| !s.is_unknown());
        Some(InstallSourceInfo {
            initiating_package_name: initiating,
            initiating_package_signing_info: initiating_signing,
            originating_package_name: originating,
            installing_package_name: installer,
            update_owner_package_name: update_owner,
            package_source: src.package_source,
        })
    }

    /// `getInstallReason(packageName, userId)`: `INSTALL_REASON_UNKNOWN` if unknown.
    pub fn get_install_reason(&self, caller: Caller, package: &str, user_id: i32) -> i32 {
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => ps.user_state(user_id).install_reason,
            _ => INSTALL_REASON_UNKNOWN,
        }
    }

    /// `setInstallerPackageName(targetPackage, installerPackageName)`: allowed for the installer itself,
    /// the current installer or system callers.
    pub fn set_installer_package_name(&mut self, caller: Caller, target: &str, installer: Option<&str>) -> PmResult<()> {
        let name = self.resolve_internal_name(target);
        let Some(ps) = self.s.packages.get(&name) else { return Err(PmError::IllegalArgument(format!("Unknown target package: {target}"))) };
        if self.should_filter_application(caller, Some(ps), caller.user_id()) {
            return Err(PmError::IllegalArgument(format!("Unknown target package: {target}")));
        }
        if let Some(i) = installer {
            let Some(ips) = self.s.packages.get(i) else { return Err(PmError::IllegalArgument(format!("Unknown installer package: {i}"))) };
            if self.should_filter_application(caller, Some(ips), caller.user_id()) {
                return Err(PmError::IllegalArgument(format!("Unknown installer package: {i}")));
            }
        }
        let cur = ps.install_source.installer_package_name.clone();
        if !caller.is_system_or_root() {
            let caller_pkgs = self.packages_for_uid_internal(caller.uid);
            if cur.as_ref().is_some_and(|c| !caller_pkgs.contains(c)) && !self.is_installer_caller(caller) {
                return Err(PmError::Security(format!("Caller is not the current installer of {target}")));
            }
            if cur.is_none() && !caller_pkgs.contains(&name) && !self.is_installer_caller(caller) {
                return Err(PmError::Security(format!("Neither user {} nor current process has android.permission.INSTALL_PACKAGES", caller.uid)));
            }
        }
        let ps = self.s.packages.get_mut(&name).unwrap();
        ps.install_source.installer_package_name = installer.map(|s| s.to_string());
        ps.install_source.is_orphaned = false;
        self.invalidate_visibility();
        self.write_settings();
        Ok(())
    }

    // ---- features ---------------------------------------------------------------------------------

    /// `hasSystemFeature(name, version)`: the feature is present with version >= `version` (`PackageManager`
    /// semantics: `version == 0` any).
    pub fn has_system_feature(&self, name: &str, version: i32) -> bool {
        self.host.system_features().iter().any(|f| f.name.as_deref() == Some(name) && f.version >= version)
    }

    /// `getSystemAvailableFeatures()` (always includes a `reqGlEsVersion` entry in Android; the host supplies it). That entry has NO name and is the LAST
    /// one, as `PackageManagerService` appends it after the named features: Google Play services puts the array in a `TreeSet` whose comparator is
    /// `name == null ? (other.name == null ? 0 : -1) : name.compareTo(other.name)`, which throws `NullPointerException: rhs == null` (and kills
    /// `InitConfigOperation` / the phenotype registration of `com.google.android.gms.core`) when a named feature is inserted after the nameless one.
    pub fn get_system_available_features(&self) -> Vec<FeatureInfo> {
        use std::cmp::Ordering;
        let mut f = self.host.system_features();
        f.sort_by(|a, b| match (&a.name, &b.name) {
            (Some(x), Some(y)) => x.cmp(y),
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
        });
        f
    }

    // ---- shared libraries ------------------------------------------------------------------------

    /// `getSystemSharedLibraryNames`.
    pub fn get_system_shared_library_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.cfg.builtin_libraries.iter().map(|(n, _)| n.clone()).collect();
        v.sort();
        v
    }
    pub fn get_system_shared_library_names_and_paths(&self) -> BTreeMap<String, String> {
        self.cfg.builtin_libraries.iter().cloned().collect()
    }

    fn library_infos(&self, only_package: Option<&str>) -> Vec<SharedLibraryInfo> {
        let mut out = vec![];
        if only_package.is_none() {
            for (n, p) in &self.cfg.builtin_libraries {
                out.push(SharedLibraryInfo { name: n.clone(), version: -1, type_: SHARED_LIB_BUILTIN, package_name: None, path: Some(p.clone()), dependent_packages: vec![] });
            }
        }
        for ps in self.s.packages.values() {
            let Some(p) = &ps.pkg else { continue };
            if only_package.is_some_and(|o| o != ps.name) {
                continue;
            }
            for d in &p.declared_libraries {
                let (type_, name) = match d.kind {
                    LIB_STATIC => (SHARED_LIB_STATIC, d.name.clone()),
                    LIB_SDK => (SHARED_LIB_SDK, d.name.clone()),
                    _ => (SHARED_LIB_DYNAMIC, d.name.clone()),
                };
                let deps: Vec<String> = self
                    .s
                    .packages
                    .values()
                    .filter(|o| o.pkg.as_ref().is_some_and(|op| op.uses_libraries.iter().chain(op.uses_optional_libraries.iter()).any(|l| *l == d.name) || op.uses_static_libraries.iter().any(|l| l.name == d.name && l.version == d.version) || op.uses_sdk_libraries.iter().any(|l| l.name == d.name)))
                    .map(|o| o.name.clone())
                    .collect();
                out.push(SharedLibraryInfo { name, version: if d.kind == LIB_DYNAMIC { -1 } else { d.version }, type_, package_name: Some(ps.name.clone()), path: p.base_apk().map(|b| b.path.clone()), dependent_packages: deps });
            }
        }
        out
    }

    /// `getSharedLibraries(packageName, flags, userId)`: libraries *declared by or available to* the package
    /// (here: the libraries the package depends on). `getDeclaredSharedLibraries`: the ones it declares.
    pub fn get_shared_libraries(&self, caller: Caller, package: &str, _flags: i64, user_id: i32) -> Vec<SharedLibraryInfo> {
        let Some(ps) = self.s.packages.get(&self.resolve_internal_name(package)) else { return vec![] };
        if self.should_filter_application(caller, Some(ps), user_id) {
            return vec![];
        }
        let Some(pkg) = &ps.pkg else { return vec![] };
        let all = self.library_infos(None);
        let want = |l: &SharedLibraryInfo| {
            pkg.uses_libraries.iter().chain(pkg.uses_optional_libraries.iter()).any(|n| *n == l.name) || pkg.uses_static_libraries.iter().any(|u| u.name == l.name && u.version == l.version) || pkg.uses_sdk_libraries.iter().any(|u| u.name == l.name)
        };
        all.into_iter().filter(want).collect()
    }

    pub fn get_declared_shared_libraries(&self, caller: Caller, package: &str, _flags: i64, user_id: i32) -> PmResult<Vec<SharedLibraryInfo>> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.ACCESS_SHARED_LIBRARIES") {
            return Err(PmError::Security("getDeclaredSharedLibraries requires ACCESS_SHARED_LIBRARIES".into()));
        }
        let Some(ps) = self.s.packages.get(&self.resolve_internal_name(package)) else { return Ok(vec![]) };
        if self.should_filter_application(caller, Some(ps), user_id) {
            return Ok(vec![]);
        }
        Ok(self.library_infos(Some(&ps.name)))
    }

    // ---- misc listings ----------------------------------------------------------------------------

    /// `getPackagesHoldingPermissions(permissions, flags, userId)`: packages *requesting* any of the
    /// permissions and for which the host reports it granted.
    pub fn get_packages_holding_permissions(&self, caller: Caller, permissions: &[String], flags: i64, user_id: i32) -> Vec<PackageInfo> {
        let mut out = vec![];
        for name in self.ordered_names() {
            let ps = &self.s.packages[&name];
            let Some(pkg) = &ps.pkg else { continue };
            if !pkg.uses_permissions.iter().any(|u| permissions.contains(&u.name)) {
                continue;
            }
            let granted = self.host.granted_permissions(&name, user_id);
            if !permissions.iter().any(|p| granted.contains(p)) {
                continue;
            }
            if !is_available(&ps.user_state(user_id), update_flags(flags)) {
                continue;
            }
            if let Some(pi) = self.generate_package_info(caller, ps, flags, user_id) {
                out.push(pi);
            }
        }
        out
    }

    /// `isProtectedBroadcast(actionName)`: declared by a system package's `<protected-broadcast>` (or any
    /// package: non-system declarations are ignored by `ParsingPackageUtils` for non-system apps; we only
    /// count system packages) or one of the platform defaults the framework package carries.
    pub fn is_protected_broadcast(&self, action: &str) -> bool {
        self.s.packages.values().any(|ps| ps.is_system() && ps.pkg.as_ref().is_some_and(|p| p.protected_broadcasts.iter().any(|b| b == action)))
            || action == ACTION_PACKAGE_ADDED
            || action == ACTION_PACKAGE_REMOVED
            || action == ACTION_PACKAGE_CHANGED
            || action == ACTION_PACKAGE_REPLACED
    }

    /// `getChangedPackages(sequenceNumber, userId)`: `None` if nothing changed since (or the number is too old).
    pub fn get_changed_packages(&self, caller: Caller, sequence_number: i32, user_id: i32) -> Option<ChangedPackages> {
        if sequence_number >= self.s.change_sequence || sequence_number < 0 {
            return None;
        }
        let names: Vec<String> = self.s.changed.iter().filter(|(seq, u, _)| *seq > sequence_number && *u == user_id).map(|(_, _, p)| p.clone()).filter(|p| !self.should_filter_application(caller, self.s.packages.get(p), user_id)).collect();
        if names.is_empty() {
            return None;
        }
        Some(ChangedPackages { sequence_number: self.s.change_sequence, package_names: names })
    }

    // ---- per-user state -----------------------------------------------------------------------

    fn state_target(&mut self, caller: Caller, package: &str, user_id: i32) -> PmResult<String> {
        let name = self.resolve_internal_name(package);
        match self.s.packages.get(&name) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => Ok(name),
            _ => Err(PmError::IllegalArgument(format!("Unknown package: {package}"))),
        }
    }

    /// `sendPackageChangedBroadcast(packageName, dontKillApp, componentNames, packageUid, reason)`.
    pub(crate) fn send_package_changed(&mut self, package: &str, dont_kill: bool, components: &[String], uid: i32) {
        let mut b = Broadcast::new(ACTION_PACKAGE_CHANGED, user_id(uid)).pkg(package);
        b = b.extra(EXTRA_CHANGED_COMPONENT_NAME_LIST, Extra::StrList(components.to_vec())).extra(EXTRA_DONT_KILL_APP, Extra::Bool(dont_kill)).extra(EXTRA_UID, Extra::Int(uid));
        self.host.broadcast(b);
    }

    fn enforce_component_state_permission(&self, caller: Caller, ps: &PackageSetting, what: &str) -> PmResult<()> {
        if caller.is_system_or_root_or_shell() || caller.app_id() == ps.app_id || self.host.check_uid_permission(caller.uid, "android.permission.CHANGE_COMPONENT_ENABLED_STATE") {
            return Ok(());
        }
        Err(PmError::Security(format!("Permission Denial: attempt to change {what} from pid={}, uid={}, package uid={}", caller.pid, caller.uid, ps.app_id)))
    }

    /// `setApplicationEnabledSetting(packageName, newState, flags, userId, callingPackage)`.
    pub fn set_application_enabled_setting(&mut self, caller: Caller, package: &str, new_state: i32, flags: i32, user_id: i32, calling_package: Option<&str>) -> PmResult<()> {
        if !matches!(new_state, COMPONENT_ENABLED_STATE_DEFAULT | COMPONENT_ENABLED_STATE_ENABLED | COMPONENT_ENABLED_STATE_DISABLED | COMPONENT_ENABLED_STATE_DISABLED_USER | COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED) {
            return Err(PmError::IllegalArgument(format!("Invalid new component state: {new_state}")));
        }
        if !self.user_exists(user_id) {
            return Err(PmError::IllegalArgument(format!("Unknown user {user_id}")));
        }
        let name = self.state_target(caller, package, user_id)?;
        let ps = &self.s.packages[&name];
        self.enforce_component_state_permission(caller, ps, "application enabled state")?;
        if new_state == COMPONENT_ENABLED_STATE_DISABLED_USER && !caller.is_system_or_root_or_shell() && !self.host.check_uid_permission(caller.uid, "android.permission.CHANGE_COMPONENT_ENABLED_STATE") {
            return Err(PmError::Security("DISABLED_USER may only be set by the system".into()));
        }
        if ps.user_state(user_id).enabled_state == new_state {
            return Ok(());
        }
        let app_id_ = ps.app_id;
        let ps = self.s.packages.get_mut(&name).unwrap();
        let st = ps.modify_user_state(user_id);
        st.enabled_state = new_state;
        if new_state == COMPONENT_ENABLED_STATE_DISABLED || new_state == COMPONENT_ENABLED_STATE_DISABLED_USER {
            st.last_disable_app_caller = calling_package.map(|s| s.to_string());
        } else {
            st.last_disable_app_caller = None;
        }
        self.s.record_changed(user_id, &name);
        self.invalidate();
        self.write_settings();
        let uid = make_uid(user_id, app_id_);
        let dont_kill = flags & DONT_KILL_APP != 0;
        if !dont_kill {
            self.host.kill_app(&name, uid, user_id, "change enabled");
        }
        self.send_package_changed(&name, dont_kill, &[name.clone()], uid);
        Ok(())
    }

    /// `getApplicationEnabledSetting(packageName, userId)`.
    pub fn get_application_enabled_setting(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<i32> {
        let name = self.resolve_internal_name(package);
        match self.s.packages.get(&name) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => Ok(ps.user_state(user_id).enabled_state),
            _ => Err(PmError::IllegalArgument(format!("Unknown package: {package}"))),
        }
    }

    /// `setComponentEnabledSetting(componentName, newState, flags, userId, callingPackage)`.
    pub fn set_component_enabled_setting(&mut self, caller: Caller, comp: &ComponentName, new_state: i32, flags: i32, user_id: i32, calling_package: Option<&str>) -> PmResult<()> {
        self.set_component_enabled_settings(caller, &[(comp.clone(), new_state, flags)], user_id, calling_package)
    }

    /// `setComponentEnabledSettings(List<ComponentEnabledSetting>, userId, callingPackage)`: one
    /// `PACKAGE_CHANGED` broadcast per package.
    pub fn set_component_enabled_settings(&mut self, caller: Caller, settings: &[(ComponentName, i32, i32)], user_id: i32, _calling_package: Option<&str>) -> PmResult<()> {
        if !self.user_exists(user_id) {
            return Err(PmError::IllegalArgument(format!("Unknown user {user_id}")));
        }
        // validate everything first (the whole batch fails together)
        for (comp, new_state, _) in settings {
            if !matches!(*new_state, COMPONENT_ENABLED_STATE_DEFAULT | COMPONENT_ENABLED_STATE_ENABLED | COMPONENT_ENABLED_STATE_DISABLED) {
                return Err(PmError::IllegalArgument(format!("Invalid new component state: {new_state}")));
            }
            let Some(ps) = self.component_setting(caller, comp, user_id) else {
                return Err(PmError::IllegalArgument(format!("Unknown component: {}", comp.flatten())));
            };
            self.enforce_component_state_permission(caller, ps, "component state")?;
            let has = ps.pkg.as_ref().is_some_and(|p| p.has_component(&comp.class));
            if !has && ps.target_sdk_version >= 16 {
                return Err(PmError::IllegalArgument(format!("Component class {} does not exist in {}", comp.class, comp.package)));
            }
        }
        let mut per_package: BTreeMap<String, (Vec<String>, bool, i32)> = BTreeMap::new();
        for (comp, new_state, flags) in settings {
            let name = self.resolve_internal_name(&comp.package);
            let ps = self.s.packages.get_mut(&name).unwrap();
            let app_id_ = ps.app_id;
            let st = ps.modify_user_state(user_id);
            let changed = match *new_state {
                COMPONENT_ENABLED_STATE_ENABLED => {
                    let a = st.disabled_components.remove(&comp.class);
                    let b = st.enabled_components.insert(comp.class.clone());
                    a || b
                }
                COMPONENT_ENABLED_STATE_DISABLED => {
                    let a = st.enabled_components.remove(&comp.class);
                    let b = st.disabled_components.insert(comp.class.clone());
                    a || b
                }
                _ => {
                    let a = st.enabled_components.remove(&comp.class);
                    let b = st.disabled_components.remove(&comp.class);
                    a || b
                }
            };
            if changed {
                let e = per_package.entry(name).or_insert((vec![], true, make_uid(user_id, app_id_)));
                e.0.push(comp.class.clone());
                e.1 &= flags & DONT_KILL_APP != 0;
            }
        }
        if per_package.is_empty() {
            return Ok(());
        }
        for name in per_package.keys() {
            self.s.record_changed(user_id, name);
        }
        self.invalidate();
        self.write_settings();
        for (name, (classes, dont_kill, uid)) in per_package {
            if !dont_kill {
                self.host.kill_app(&name, uid, user_id, "change component state");
            }
            self.send_package_changed(&name, dont_kill, &classes, uid);
        }
        Ok(())
    }

    /// `getComponentEnabledSetting(componentName, userId)`.
    pub fn get_component_enabled_setting(&self, caller: Caller, comp: &ComponentName, user_id: i32) -> PmResult<i32> {
        let Some(ps) = self.component_setting(caller, comp, user_id) else {
            return Err(PmError::IllegalArgument(format!("Unknown component: {}", comp.flatten())));
        };
        // ComputerEngine.getComponentEnabledSettingInternal (android16-qpr2): only an unknown PACKAGE throws; a class the package does not have
        // is simply "default" (Settings.getComponentEnabledSetting does not look at the manifest). Oracle probe pm.component.enabled_setting.NoSuchComponent.
        let st = ps.user_state(user_id);
        Ok(if st.is_component_enabled(&comp.class) {
            COMPONENT_ENABLED_STATE_ENABLED
        } else if st.is_component_disabled(&comp.class) {
            COMPONENT_ENABLED_STATE_DISABLED
        } else {
            COMPONENT_ENABLED_STATE_DEFAULT
        })
    }

    /// `setPackageStoppedState(packageName, stopped, userId)`. Un-stopping a never launched package
    /// sends `PACKAGE_FIRST_LAUNCH`.
    pub fn set_package_stopped_state(&mut self, caller: Caller, package: &str, stopped: bool, user_id: i32) -> PmResult<()> {
        let name = self.state_target(caller, package, user_id)?;
        let ps = &self.s.packages[&name];
        if !caller.is_system_or_root_or_shell() && caller.app_id() != ps.app_id && !self.host.check_uid_permission(caller.uid, "android.permission.FORCE_STOP_PACKAGES") {
            return Err(PmError::Security("Permission Denial: setPackageStoppedState requires FORCE_STOP_PACKAGES".into()));
        }
        let was_not_launched = ps.user_state(user_id).not_launched;
        let ps = self.s.packages.get_mut(&name).unwrap();
        let st = ps.modify_user_state(user_id);
        if st.stopped == stopped && !(was_not_launched && !stopped) {
            return Ok(());
        }
        st.stopped = stopped;
        let mut first_launch = false;
        if !stopped && st.not_launched {
            st.not_launched = false;
            first_launch = true;
        }
        self.invalidate_visibility();
        self.write_settings();
        if first_launch {
            let installer = self.s.packages[&name].install_source.installer_package_name.clone();
            let mut b = Broadcast::new(ACTION_PACKAGE_FIRST_LAUNCH, user_id).pkg(&name);
            if let Some(i) = installer {
                b = b.extra("android.intent.extra.INSTALLER_PACKAGE_NAME", Extra::Str(i));
            }
            self.host.broadcast(b);
        }
        Ok(())
    }

    pub fn is_package_stopped_for_user(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => Ok(ps.user_state(user_id).stopped),
            _ => Err(PmError::IllegalArgument(format!("Unknown package: {package}"))),
        }
    }

    /// `setApplicationHiddenSettingAsUser(packageName, hidden, userId)`: system / MANAGE_USERS only. Hiding
    /// kills the app and tells the world the package was removed for the user (`PACKAGE_REMOVED`); showing
    /// sends `PACKAGE_ADDED`.
    pub fn set_application_hidden_setting(&mut self, caller: Caller, package: &str, hidden: bool, user_id: i32) -> PmResult<bool> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.MANAGE_USERS") {
            return Err(PmError::Security("setApplicationHiddenSettingAsUser requires MANAGE_USERS".into()));
        }
        let name = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&name) else { return Ok(false) };
        if ps.pkg.is_none() || !self.user_exists(user_id) {
            return Ok(false);
        }
        if ps.user_state(user_id).hidden == hidden {
            return Ok(false);
        }
        let uid = make_uid(user_id, ps.app_id);
        let installed = ps.user_state(user_id).installed;
        self.s.packages.get_mut(&name).unwrap().modify_user_state(user_id).hidden = hidden;
        self.s.record_changed(user_id, &name);
        self.invalidate();
        self.write_settings();
        if hidden {
            self.host.kill_app(&name, uid, user_id, "hiding pkg");
            if installed {
                self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REMOVED, user_id).pkg(&name).extra(EXTRA_UID, Extra::Int(uid)).extra(EXTRA_DATA_REMOVED, Extra::Bool(false)));
            }
        } else if installed {
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_ADDED, user_id).pkg(&name).extra(EXTRA_UID, Extra::Int(uid)));
        }
        Ok(true)
    }

    pub fn get_application_hidden_setting(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.MANAGE_USERS") {
            return Err(PmError::Security("getApplicationHiddenSettingAsUser requires MANAGE_USERS".into()));
        }
        Ok(self.s.packages.get(&self.resolve_internal_name(package)).map(|p| p.user_state(user_id).hidden).unwrap_or(false))
    }

    /// `setPackagesSuspendedAsUser`: returns the packages that could not be (un)suspended.
    pub fn set_packages_suspended(&mut self, caller: Caller, packages: &[String], suspended: bool, dialog_message: Option<&str>, calling_package: &str, user_id: i32) -> PmResult<Vec<String>> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.SUSPEND_APPS") {
            return Err(PmError::Security("setPackagesSuspended requires SUSPEND_APPS".into()));
        }
        let mut failed = vec![];
        let mut changed: Vec<(String, i32)> = vec![];
        let unsuspendable = self.get_unsuspendable_packages(packages, user_id);
        for p in packages {
            let name = self.resolve_internal_name(p);
            let ok = self.s.packages.get(&name).is_some_and(|ps| ps.pkg.is_some() && ps.user_state(user_id).installed && !self.should_filter_application(caller, Some(ps), user_id));
            if !ok || name == calling_package || (suspended && unsuspendable.contains(p)) {
                failed.push(p.clone());
                continue;
            }
            let ps = self.s.packages.get_mut(&name).unwrap();
            let uid = make_uid(user_id, ps.app_id);
            let st = ps.modify_user_state(user_id);
            let before = st.is_suspended();
            if suspended {
                if !st.suspended_by.iter().any(|s| s.suspending_package == calling_package) {
                    st.suspended_by.push(SuspendParams { suspending_package: calling_package.to_string(), dialog_message: dialog_message.map(|s| s.to_string()) });
                }
            } else {
                st.suspended_by.retain(|s| s.suspending_package != calling_package);
            }
            if before != st.is_suspended() {
                changed.push((name, uid));
            }
        }
        if !changed.is_empty() {
            self.invalidate();
            self.write_settings();
            for (n, uid) in &changed {
                if suspended {
                    self.host.kill_app(n, *uid, user_id, "suspending pkg");
                }
                self.s.record_changed(user_id, n);
            }
            let action = if suspended { ACTION_PACKAGES_SUSPENDED } else { ACTION_PACKAGES_UNSUSPENDED };
            self.host.broadcast(
                Broadcast::new(action, user_id).extra(EXTRA_CHANGED_PACKAGE_LIST, Extra::StrList(changed.iter().map(|c| c.0.clone()).collect())).extra(EXTRA_CHANGED_UID_LIST, Extra::IntList(changed.iter().map(|c| c.1).collect())),
            );
        }
        Ok(failed)
    }

    /// `getUnsuspendablePackagesForUser`: the platform, the home package, the permission controller, installers.
    pub fn get_unsuspendable_packages(&self, packages: &[String], _user_id: i32) -> Vec<String> {
        packages.iter().filter(|p| *p == "android" || self.cfg.home_package.as_deref() == Some(p.as_str()) || self.cfg.privileged_installers.contains(p)).cloned().collect()
    }

    pub fn is_package_suspended_for_user(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        match self.s.packages.get(&self.resolve_internal_name(package)) {
            Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => Ok(ps.user_state(user_id).is_suspended()),
            _ => Err(PmError::IllegalArgument(format!("Unknown target package: {package}"))),
        }
    }

    pub fn get_suspending_package(&self, caller: Caller, package: &str, user_id: i32) -> Option<String> {
        let ps = self.s.packages.get(&self.resolve_internal_name(package)).filter(|ps| !self.should_filter_application(caller, Some(ps), user_id))?;
        ps.user_state(user_id).suspended_by.first().map(|s| s.suspending_package.clone())
    }

    /// `setBlockUninstallForUser(packageName, blockUninstall, userId)` (device-admin style; system only).
    pub fn set_block_uninstall(&mut self, caller: Caller, package: &str, block: bool, user_id: i32) -> PmResult<bool> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.MANAGE_DEVICE_ADMINS") {
            return Err(PmError::Security("setBlockUninstallForUser requires MANAGE_DEVICE_ADMINS".into()));
        }
        let name = self.resolve_internal_name(package);
        match self.s.packages.get_mut(&name) {
            Some(ps) => {
                ps.modify_user_state(user_id).block_uninstall = block;
                self.write_settings();
                Ok(true)
            }
            None => Ok(false),
        }
    }
    pub fn get_block_uninstall(&self, package: &str, user_id: i32) -> bool {
        self.s.packages.get(&self.resolve_internal_name(package)).is_some_and(|p| p.user_state(user_id).block_uninstall)
    }

    /// `overrideLabelAndIcon` / `restoreLabelAndIcon`.
    pub fn override_label_and_icon(&mut self, caller: Caller, comp: &ComponentName, label: Option<&str>, icon: i32, user_id: i32) -> PmResult<()> {
        let Some(ps) = self.component_setting(caller, comp, user_id) else { return Err(PmError::IllegalArgument(format!("Unknown component: {}", comp.flatten()))) };
        if !caller.is_system_or_root() && caller.app_id() != ps.app_id {
            return Err(PmError::Security("overrideLabelAndIcon: only the package itself or system".into()));
        }
        let name = ps.name.clone();
        self.s.packages.get_mut(&name).unwrap().modify_user_state(user_id).label_icon_overrides.insert(comp.flatten(), (label.map(|s| s.to_string()), icon));
        self.write_settings();
        Ok(())
    }
    pub fn restore_label_and_icon(&mut self, caller: Caller, comp: &ComponentName, user_id: i32) -> PmResult<()> {
        let Some(ps) = self.component_setting(caller, comp, user_id) else { return Err(PmError::IllegalArgument(format!("Unknown component: {}", comp.flatten()))) };
        let name = ps.name.clone();
        self.s.packages.get_mut(&name).unwrap().modify_user_state(user_id).label_icon_overrides.remove(&comp.flatten());
        self.write_settings();
        Ok(())
    }
}

/// `PackageManagerService.compareSignatures`: `SIGNATURE_*` for two sets of signers.
pub fn compare_signatures(a: &crate::signing::SigningDetails, b: &crate::signing::SigningDetails) -> i32 {
    match (a.is_unknown(), b.is_unknown()) {
        (true, true) => SIGNATURE_NEITHER_SIGNED,
        (true, false) => SIGNATURE_FIRST_NOT_SIGNED,
        (false, true) => SIGNATURE_SECOND_NOT_SIGNED,
        (false, false) => {
            if a.signatures_match_exactly(b) {
                SIGNATURE_MATCH
            } else {
                SIGNATURE_NO_MATCH
            }
        }
    }
}
