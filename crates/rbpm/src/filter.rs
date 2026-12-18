//! Package visibility: `AppsFilterImpl` / `AppsFilterBase` / `AppsFilterUtils` (Android 11+).
//!
//! An app targeting API 30+ only "sees" other packages when one of these holds (checked in this order,
//! `AppsFilterBase.shouldFilterApplicationInternal`):
//! same app id / core uid (< 10000) / filtering disabled / the caller targets < 30 or asks for
//! `QUERY_ALL_PACKAGES` / the target is "force queryable" (system apps flagged so, system-signed apps,
//! `config_forceQueryablePackages`) / `<queries><package>` / the caller is the target's installer, initiator
//! or update owner / `<queries><intent>` or `<queries><provider>` match an exported component of the target /
//! implicit access (the caller was started by the target, or an explicit `makeUidVisible`) / the caller
//! `<uses-library>`s a library of the target / the caller requests a permission the target defines.

use crate::consts::*;
use crate::model::ParsedPackage;
use crate::pm::{Caller, PackageManager};
use crate::settings::{IdOwner, PackageSetting};

/// `FeatureConfigImpl.packageIsEnabled`: the `FILTER_APPLICATION_QUERY` compat change applies from
/// targetSdk 30 (R).
fn filtering_applies_to(pkg: &ParsedPackage) -> bool {
    pkg.target_sdk >= SDK_R
}

/// `AppsFilterUtils.canQueryViaComponents`.
pub(crate) fn can_query_via_components(querying: &ParsedPackage, target: &ParsedPackage, protected: &[String]) -> bool {
    for q in &querying.queries_intents {
        if matches_package(q, target, protected) {
            return true;
        }
    }
    if !querying.queries_providers.is_empty() && target.providers.iter().any(|p| p.c.exported && p.authorities.iter().any(|a| querying.queries_providers.contains(a))) {
        return true;
    }
    false
}

fn matches_package(q: &crate::intent::Intent, target: &ParsedPackage, protected: &[String]) -> bool {
    let cats = q.categories_vec();
    let m = |filters: &[crate::intent::IntentFilter], ignore: &[String]| {
        filters.iter().any(|f| f.matches_wild(q.action.as_deref(), q.type_.as_deref(), q.scheme(), q.data.as_ref(), &cats, true, ignore) > 0)
    };
    let any = |comps: Vec<&crate::model::Component>, ignore: &[String]| comps.into_iter().any(|c| c.exported && m(&c.intent_filters, ignore));
    any(target.services.iter().map(|s| &s.c).collect(), &[])
        || any(target.activities.iter().map(|s| &s.c).collect(), &[])
        // receivers: a protected broadcast action must not make an app visible
        || any(target.receivers.iter().map(|s| &s.c).collect(), protected)
        || any(target.providers.iter().map(|s| &s.c).collect(), &[])
}

impl PackageManager {
    /// All protected broadcasts declared by installed packages (`mProtectedBroadcasts`).
    pub(crate) fn protected_broadcasts(&self) -> Vec<String> {
        let mut v: Vec<String> = vec![];
        for ps in self.s.packages.values() {
            if let Some(p) = &ps.pkg {
                for b in &p.protected_broadcasts {
                    if !v.contains(b) {
                        v.push(b.clone());
                    }
                }
            }
        }
        v
    }

    /// Signing of the platform package ("android"), if scanned.
    fn system_signing(&self) -> Option<crate::signing::SigningDetails> {
        self.s.packages.get("android").map(|p| p.signing.clone()).filter(|s| !s.is_unknown())
    }

    fn packages_of_app_id(&self, app_id: i32) -> Vec<&PackageSetting> {
        match self.s.app_ids.get(app_id) {
            Some(IdOwner::Package(p)) => self.s.packages.get(p).into_iter().collect(),
            Some(IdOwner::SharedUser(su)) => self.s.shared_users.get(su).map(|s| s.packages.iter().filter_map(|n| self.s.packages.get(n)).collect()).unwrap_or_default(),
            None => vec![],
        }
    }

    /// `AppsFilterBase.isForceQueryable(appId)` (computed, not cached): system apps with the
    /// `forceQueryable` manifest flag / listed in config / all system apps when `system_apps_queryable`,
    /// anything signed like the platform, `adb shell pm set-force-queryable`, or a shared-user sibling of those.
    pub(crate) fn is_force_queryable(&self, app_id: i32) -> bool {
        let sys_sig = self.system_signing();
        self.packages_of_app_id(app_id).iter().any(|ps| {
            let Some(pkg) = &ps.pkg else { return false };
            ps.force_queryable_override
                || (ps.is_system() && (self.cfg.system_apps_queryable || pkg.force_queryable || self.cfg.force_queryable_packages.contains(&ps.name)))
                || sys_sig.as_ref().is_some_and(|s| ps.signing.signatures_match_exactly(s))
        })
    }

    fn can_query_as_installer(&self, querying: &PackageSetting, target: &str) -> bool {
        let src = &querying.install_source;
        if src.installer_package_name.as_deref() == Some(target) {
            return true;
        }
        if !src.is_initiating_package_uninstalled && src.initiating_package_name.as_deref() == Some(target) {
            return true;
        }
        src.update_owner_package_name.as_deref() == Some(target)
    }

    /// Uncached `shouldFilterApplicationInternal`. `target` must have a parsed package or it is filtered.
    fn filter_uncached(&self, calling_uid: i32, target: &PackageSetting, user_id: i32) -> bool {
        let calling_app = app_id(calling_uid);
        let target_app = target.app_id;
        if calling_app == target_app || calling_app < FIRST_APPLICATION_UID || target_app < FIRST_APPLICATION_UID {
            return false;
        }
        if !self.cfg.filtering_enabled {
            return false;
        }
        let callers = self.packages_of_app_id(calling_app);
        if callers.is_empty() && self.s.app_ids.get(calling_app).is_none() {
            // "No setting found for non system uid": filtered.
            return true;
        }
        // FILTER_APPLICATION_QUERY applies per calling package; if any package of the caller is exempt
        // (targets < R) the caller is not filtered (the shared-user branch of the Java code).
        if callers.iter().any(|c| c.pkg.as_ref().is_some_and(|p| !filtering_applies_to(p))) {
            return false;
        }
        if callers.iter().any(|c| c.pkg.as_ref().is_some_and(|p| p.requests_query_all_packages())) {
            return false;
        }
        let Some(target_pkg) = &target.pkg else { return true };
        if target_pkg.is_static_shared_library() {
            return false;
        }
        if self.is_force_queryable(target_app) {
            return false;
        }
        // queries / package / installer relationships
        for c in &callers {
            if let Some(p) = &c.pkg {
                if p.queries_packages.iter().any(|q| q == &target.name) {
                    return false;
                }
            }
            if self.can_query_as_installer(c, &target.name) {
                return false;
            }
        }
        // queries / intent, provider
        let protected = self.protected_broadcasts();
        for c in &callers {
            if let Some(p) = &c.pkg {
                if can_query_via_components(p, target_pkg, &protected) {
                    return false;
                }
            }
        }
        // implicit access
        let target_uid = make_uid(user_id, target_app);
        if self.implicit.contains(&(calling_uid, target_uid)) || self.retained_implicit.contains(&(calling_uid, target_uid)) {
            return false;
        }
        // uses-library
        let libs: Vec<&str> = target_pkg.declared_libraries.iter().map(|l| l.name.as_str()).collect();
        if !libs.is_empty() {
            for c in &callers {
                if let Some(p) = &c.pkg {
                    if p.uses_libraries.iter().chain(p.uses_optional_libraries.iter()).any(|l| libs.contains(&l.as_str())) {
                        return false;
                    }
                }
            }
        }
        // uses-permission of a permission the target defines
        if !target_pkg.permissions.is_empty() {
            for c in &callers {
                if let Some(p) = &c.pkg {
                    if p.uses_permissions.iter().any(|u| target_pkg.permissions.iter().any(|d| d.name == u.name)) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// `PackageManagerInternal.addIsolatedUid(isolatedUid, ownerUid)` (`ProcessList.newProcessRecordLocked`): an isolated
    /// process asks the package manager as its owner app does (a WebView renderer looks up its provider package).
    pub fn add_isolated_uid(&mut self, isolated_uid: i32, owner_uid: i32) {
        self.isolated_owners.insert(isolated_uid, owner_uid);
    }

    /// `PackageManagerInternal.removeIsolatedUid`.
    pub fn remove_isolated_uid(&mut self, isolated_uid: i32) {
        self.isolated_owners.remove(&isolated_uid);
    }

    /// The uid a caller is judged as: the owner app for an isolated process, else itself.
    fn effective_calling_uid(&self, uid: i32) -> i32 {
        self.isolated_owners.get(&uid).copied().unwrap_or(uid)
    }

    /// `AppsFilterImpl.shouldFilterApplication(callingUid, callingSetting, targetPkgSetting, userId)`.
    pub(crate) fn should_filter_setting(&self, calling_uid: i32, target: &PackageSetting, user_id: i32) -> bool {
        let calling_uid = self.effective_calling_uid(calling_uid);
        let calling_app = app_id(calling_uid);
        if calling_app < FIRST_APPLICATION_UID || target.app_id < FIRST_APPLICATION_UID || calling_app == target.app_id {
            return false;
        }
        let key = (calling_uid, target.app_id, user_id);
        if let Some(v) = self.filter_memo.lock().unwrap().get(&key) {
            return *v;
        }
        let v = self.filter_uncached(calling_uid, target, user_id);
        self.filter_memo.lock().unwrap().insert(key, v);
        v
    }

    /// `ComputerEngine.shouldFilterApplication(ps, callingUid, userId)` (the 3-argument form used by every
    /// query): a missing package is "not filtered" (the caller then sees the real "not found").
    pub(crate) fn should_filter_application(&self, caller: Caller, ps: Option<&PackageSetting>, user_id: i32) -> bool {
        self.should_filter_full(caller, ps, user_id, false)
    }

    /// With `filterUninstall` (`shouldFilterApplicationIncludingUninstalled`): a package that is not installed
    /// for the user also counts as filtered (unless the caller is system/root/shell or it is hidden-until-installed).
    pub(crate) fn should_filter_full(&self, caller: Caller, ps: Option<&PackageSetting>, user_id: i32, filter_uninstall: bool) -> bool {
        let Some(ps) = ps else { return filter_uninstall };
        if filter_uninstall && !caller.is_system_or_root_or_shell() && !ps.is_hidden_until_installed() && !ps.user_state(user_id).installed {
            return true;
        }
        // same application: never filtered
        if app_id(self.effective_calling_uid(caller.uid)) == ps.app_id {
            return false;
        }
        // instant apps are not supported in Rubisco: no instant-app branches.
        self.should_filter_setting(caller.uid, ps, user_id)
    }

    /// `IPackageManager.canPackageQuery`.
    pub fn can_package_query(&self, caller: Caller, source: &str, targets: &[String], user_id: i32) -> Result<Vec<bool>, crate::pm::PmError> {
        let Some(src) = self.s.packages.get(source) else { return Err(crate::pm::PmError::NameNotFound(source.to_string())) };
        if self.should_filter_application(caller, Some(src), user_id) {
            return Err(crate::pm::PmError::NameNotFound(source.to_string()));
        }
        let src_uid = make_uid(user_id, src.app_id);
        Ok(targets
            .iter()
            .map(|t| match self.s.packages.get(t) {
                Some(ps) if !self.should_filter_application(caller, Some(ps), user_id) => !self.should_filter_setting(src_uid, ps, user_id),
                _ => false,
            })
            .collect())
    }

    /// `AppsFilterImpl.grantImplicitAccess`: `recipient_uid` may now see `visible_uid` (e.g. the visible app
    /// started the recipient). Returns whether anything changed.
    pub fn grant_implicit_access(&mut self, recipient_uid: i32, visible_uid: i32, retain_on_update: bool) -> bool {
        if recipient_uid == visible_uid {
            return false;
        }
        let set = if retain_on_update { &mut self.retained_implicit } else { &mut self.implicit };
        let changed = set.insert((recipient_uid, visible_uid));
        if changed {
            self.invalidate_visibility();
        }
        changed
    }

    /// `IPackageManager.makeUidVisible(recipientAppId, visibleUid)`: system only.
    pub fn make_uid_visible(&mut self, caller: Caller, recipient_app_id: i32, visible_uid: i32) -> Result<(), crate::pm::PmError> {
        if !caller.is_system_or_root() {
            return Err(crate::pm::PmError::Security("makeUidVisible requires a system caller".into()));
        }
        let user = user_id(visible_uid);
        self.grant_implicit_access(make_uid(user, recipient_app_id), visible_uid, true);
        Ok(())
    }

    /// `IPackageManager.makeProviderVisible(recipientAppId, authority)`.
    pub fn make_provider_visible(&mut self, caller: Caller, recipient_app_id: i32, authority: &str) -> Result<(), crate::pm::PmError> {
        if !caller.is_system_or_root() {
            return Err(crate::pm::PmError::Security("makeProviderVisible requires a system caller".into()));
        }
        let owner = self.s.packages.values().find(|ps| ps.pkg.as_ref().is_some_and(|p| p.providers.iter().any(|pr| pr.authorities.iter().any(|a| a == authority)))).map(|ps| ps.app_id);
        if let Some(owner) = owner {
            self.grant_implicit_access(make_uid(USER_SYSTEM, recipient_app_id), make_uid(USER_SYSTEM, owner), false);
        }
        Ok(())
    }

    /// Drop implicit grants that are not retained for an app id (package updated: `AppsFilterImpl.addPackage`
    /// with `isReplace`: `mImplicitlyQueryable` entries are cleared, `mRetainedImplicitlyQueryable` stay).
    pub(crate) fn clear_implicit_grants_for(&mut self, app_id_: i32) {
        self.implicit.retain(|(r, v)| app_id(*r) != app_id_ && app_id(*v) != app_id_);
        self.invalidate_visibility();
    }
}
