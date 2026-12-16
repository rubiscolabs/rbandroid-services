//! Uninstall: `DeletePackageHelper.deletePackageX` / `deletePackageLIF` /
//! `deleteInstalledPackageLIF` / `deleteSystemPackageLIF`, `RemovePackageHelper.removePackageDataLIF` and
//! the `PACKAGE_REMOVED` family of broadcasts.
//!
//! Rules implemented:
//! * unknown package -> `DELETE_FAILED_INTERNAL_ERROR`;
//! * blocked-uninstall for the user -> `DELETE_FAILED_OWNER_BLOCKED`;
//! * another package depends on a library this one declares -> `DELETE_FAILED_USED_SHARED_LIBRARY`;
//! * a system app can be removed only *for a user* (flag `DELETE_SYSTEM_APP`, a specific user) -- the
//!   package stays for the others -- never for all users; deleting a system app that has an update on
//!   /data reverts to the system image version;
//! * an app installed for other users is only removed for the requested user unless `DELETE_ALL_USERS`;
//! * `DELETE_KEEP_DATA` keeps the `PackageSetting` (without code) and the app data.

use crate::consts::*;
use crate::host::*;
use crate::install::is_system_path;
use crate::pm::*;
use std::collections::BTreeMap;

/// An uninstall waiting for user confirmation (`STATUS_PENDING_USER_ACTION`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUninstall {
    pub package: String,
    pub version_code: i64,
    pub user_id: i32,
    pub flags: i32,
    pub sender: Option<IntentSenderId>,
    pub caller_package: String,
    pub caller: (i32, i32),
}

/// Outcome of `delete_package`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteResult {
    pub code: i32,
    pub message: Option<String>,
}

impl PackageManager {
    /// Is `name` still needed by other packages as a library provider?
    fn used_as_library_by(&self, name: &str) -> Option<String> {
        let pkg = self.s.packages.get(name)?.pkg.clone()?;
        for d in &pkg.declared_libraries {
            for (other, ps) in &self.s.packages {
                if other == name {
                    continue;
                }
                let Some(op) = &ps.pkg else { continue };
                let uses = match d.kind {
                    crate::model::LIB_STATIC => op.uses_static_libraries.iter().any(|l| l.name == d.name && l.version == d.version),
                    crate::model::LIB_SDK => op.uses_sdk_libraries.iter().any(|l| l.name == d.name),
                    _ => op.uses_libraries.iter().any(|l| *l == d.name),
                };
                if uses {
                    return Some(other.clone());
                }
            }
        }
        None
    }

    /// `deletePackageVersioned` (no confirmation: the caller already has the right to delete).
    /// `flags`: `DELETE_*`; `user_id` may be `USER_ALL`.
    pub fn delete_package(&mut self, caller: Caller, package: &str, version_code: i64, user_id: i32, flags: i32) -> DeleteResult {
        let r = self.delete_package_inner(caller, package, version_code, user_id, flags);
        match r {
            Ok(()) => DeleteResult { code: DELETE_SUCCEEDED, message: None },
            Err((code, m)) => DeleteResult { code, message: Some(m) },
        }
    }

    fn delete_package_inner(&mut self, caller: Caller, package: &str, version_code: i64, user_id: i32, flags: i32) -> Result<(), (i32, String)> {
        let fail = |c: i32, m: &str| Err((c, m.to_string()));
        if !caller.is_system_or_root_or_shell() && !self.host.check_uid_permission(caller.uid, "android.permission.DELETE_PACKAGES") {
            return Err((DELETE_FAILED_INTERNAL_ERROR, "Neither user nor current process has android.permission.DELETE_PACKAGES".to_string()));
        }
        if user_id != USER_ALL && !self.user_exists(user_id) {
            return fail(DELETE_FAILED_USER_RESTRICTED, "Unknown user");
        }
        let name = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&name) else { return fail(DELETE_FAILED_INTERNAL_ERROR, &format!("Attempt to delete unknown package {package}")) };
        if self.should_filter_application(caller, Some(ps), if user_id == USER_ALL { USER_SYSTEM } else { user_id }) {
            return fail(DELETE_FAILED_INTERNAL_ERROR, &format!("Attempt to delete unknown package {package}"));
        }
        if version_code != VERSION_CODE_HIGHEST && ps.version_code != version_code {
            return fail(DELETE_FAILED_INTERNAL_ERROR, &format!("Attempt to delete package {package} with the wrong version"));
        }
        let all_users_flag = flags & DELETE_ALL_USERS != 0 || user_id == USER_ALL;
        let target_users: Vec<i32> = if all_users_flag { self.all_users() } else { vec![user_id] };
        if target_users.iter().any(|u| ps.user_state(*u).block_uninstall) {
            return fail(DELETE_FAILED_OWNER_BLOCKED, "Uninstall is blocked for this package");
        }
        if let Some(dep) = self.used_as_library_by(&name) {
            return fail(DELETE_FAILED_USED_SHARED_LIBRARY, &format!("Package {name} is used by {dep} as a shared library"));
        }
        // the home package cannot be removed
        if self.cfg.home_package.as_deref() == Some(name.as_str()) && ps.user_state(target_users[0]).installed && flags & DELETE_SYSTEM_APP == 0 && !ps.is_system() {
            return fail(DELETE_FAILED_OWNER_BLOCKED, "Cannot uninstall the active home package");
        }
        let keep_data = flags & DELETE_KEEP_DATA != 0;
        let installed_users: Vec<i32> = self.all_users().into_iter().filter(|u| ps.user_state(*u).installed).collect();
        let others_have_it = installed_users.iter().any(|u| !target_users.contains(u));
        let has_update = self.s.disabled_sys_packages.contains_key(&name);

        // --- system packages
        if ps.is_system() {
            let delete_system = flags & DELETE_SYSTEM_APP != 0;
            if (!delete_system || all_users_flag) && !has_update {
                return fail(DELETE_FAILED_INTERNAL_ERROR, &format!("Attempt to delete unknown system package {name}"));
            }
            if has_update {
                return self.revert_system_update(&name, &target_users, flags);
            }
            // a system app without update, removed for specific users (DELETE_SYSTEM_APP)
            return self.remove_for_users(&name, &target_users, flags, false, false);
        }

        // --- regular packages
        let remove_everywhere = !others_have_it;
        if remove_everywhere {
            self.remove_package_completely(&name, keep_data, &target_users, flags)
        } else {
            self.remove_for_users(&name, &target_users, flags, false, true)
        }
    }

    /// Remove a package from some users only (`clearPackageStateForUserLIF` + `setInstalled(false)`).
    fn remove_for_users(&mut self, name: &str, users: &[i32], flags: i32, _replacing: bool, send_removed: bool) -> Result<(), (i32, String)> {
        let keep_data = flags & DELETE_KEEP_DATA != 0;
        let (app_id_, was_installed): (i32, Vec<i32>) = {
            let ps = &self.s.packages[name];
            (ps.app_id, users.iter().copied().filter(|u| ps.user_state(*u).installed).collect())
        };
        for u in users {
            let uid = make_uid(*u, app_id_);
            if was_installed.contains(u) {
                self.host.kill_app(name, uid, *u, "uninstall pkg");
            }
            if !keep_data {
                let _ = self.host.destroy_app_data(name, *u, 3);
            }
            let ps = self.s.packages.get_mut(name).unwrap();
            let st = ps.modify_user_state(*u);
            st.installed = false;
            st.stopped = true;
            st.not_launched = true;
            st.hidden = false;
            st.enabled_state = COMPONENT_ENABLED_STATE_DEFAULT;
            st.enabled_components.clear();
            st.disabled_components.clear();
            st.suspended_by.clear();
            st.install_reason = INSTALL_REASON_UNKNOWN;
            st.uninstall_reason = UNINSTALL_REASON_USER_TYPE;
            if !keep_data {
                st.data_exists = false;
            }
            self.s.preferred.retain(|p| !(p.user_id == *u && (p.activity.package == name || p.set.iter().any(|c| c.package == name))));
        }
        if !was_installed.is_empty() {
            for u in &was_installed {
                self.s.record_changed(*u, name);
            }
        }
        self.invalidate();
        self.write_settings();
        if send_removed || !was_installed.is_empty() {
            for u in &was_installed {
                let uid = make_uid(*u, app_id_);
                self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REMOVED, *u).pkg(name).extra(EXTRA_UID, Extra::Int(uid)).extra(EXTRA_DATA_REMOVED, Extra::Bool(!keep_data)).extra(EXTRA_REMOVED_FOR_ALL_USERS, Extra::Bool(false)));
                if !keep_data {
                    self.host.broadcast(Broadcast::new(ACTION_PACKAGE_FULLY_REMOVED, *u).pkg(name).extra(EXTRA_UID, Extra::Int(uid)));
                }
            }
        }
        Ok(())
    }

    /// Remove the package from the device (`deleteInstalledPackageLIF`): code, data, setting, uid.
    pub(crate) fn remove_package_completely(&mut self, name: &str, keep_data: bool, users: &[i32], flags: i32) -> Result<(), (i32, String)> {
        let keep_data = keep_data || self.keep_uninstalled.contains(name);
        let Some(ps) = self.s.packages.get(name).cloned() else { return Err((DELETE_FAILED_INTERNAL_ERROR, format!("unknown package {name}"))) };
        let all = self.all_users();
        let was_installed: Vec<i32> = all.iter().copied().filter(|u| ps.user_state(*u).installed).collect();
        for u in &was_installed {
            self.host.kill_app(name, make_uid(*u, ps.app_id), *u, "uninstall pkg");
        }
        // code
        if !is_system_path(&ps.code_path) {
            let _ = self.host.remove_all(&ps.code_path);
        }
        // data
        if !keep_data {
            for u in &all {
                if ps.user_state(*u).data_exists || ps.user_state(*u).installed {
                    let _ = self.host.destroy_app_data(name, *u, 3);
                }
            }
        }
        for u in &was_installed {
            self.s.record_changed(*u, name);
        }
        self.s.preferred.retain(|p| p.activity.package != name && !p.set.iter().any(|c| c.package == name));
        self.implicit.retain(|(r, v)| app_id(*r) != ps.app_id && app_id(*v) != ps.app_id);
        self.retained_implicit.retain(|(r, v)| app_id(*r) != ps.app_id && app_id(*v) != ps.app_id);
        let _ = users;
        let uid_freed;
        if keep_data {
            // keep the setting (uid, signing, per-user data state), drop the code
            let p = self.s.packages.get_mut(name).unwrap();
            p.pkg = None;
            for u in &all {
                let st = p.modify_user_state(*u);
                st.installed = false;
                st.stopped = true;
                st.hidden = false;
                st.uninstall_reason = UNINSTALL_REASON_USER_TYPE;
            }
            uid_freed = false;
            self.host.remove_permissions(name, ps.app_id, &was_installed);
        } else {
            self.s.remove_package(name);
            uid_freed = ps.shared_user.is_none() || !self.s.shared_users.contains_key(ps.shared_user.as_ref().unwrap());
            self.host.remove_permissions(name, ps.app_id, &all);
        }
        self.invalidate();
        self.write_settings();
        // broadcasts (`PackageRemovedInfo.sendPackageRemovedBroadcasts`)
        let uid0 = make_uid(was_installed.first().copied().unwrap_or(USER_SYSTEM), ps.app_id);
        let _ = flags;
        self.host.broadcast(
            Broadcast::new(ACTION_PACKAGE_REMOVED, USER_ALL)
                .pkg(name)
                .extra(EXTRA_UID, Extra::Int(uid0))
                .extra(EXTRA_DATA_REMOVED, Extra::Bool(!keep_data))
                .extra(EXTRA_REMOVED_FOR_ALL_USERS, Extra::Bool(true)),
        );
        if !keep_data {
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_FULLY_REMOVED, USER_ALL).pkg(name).extra(EXTRA_UID, Extra::Int(uid0)).extra(EXTRA_DATA_REMOVED, Extra::Bool(true)));
        }
        if uid_freed && !keep_data {
            self.host.broadcast(Broadcast::new(ACTION_UID_REMOVED, USER_ALL).extra(EXTRA_UID, Extra::Int(uid0)));
        }
        Ok(())
    }

    /// `deleteInstalledSystemPackage`: remove the /data update and make the system image version the
    /// active one again.
    fn revert_system_update(&mut self, name: &str, users: &[i32], flags: i32) -> Result<(), (i32, String)> {
        let keep_data = flags & DELETE_KEEP_DATA != 0;
        let Some(shadow) = self.s.disabled_sys_packages.get(name).cloned() else { return Err((DELETE_FAILED_INTERNAL_ERROR, "no system version".into())) };
        let cur = self.s.packages[name].clone();
        let all = self.all_users();
        let installed: Vec<i32> = all.iter().copied().filter(|u| cur.user_state(*u).installed).collect();
        for u in &installed {
            self.host.kill_app(name, make_uid(*u, cur.app_id), *u, "replace pkg");
        }
        if !is_system_path(&cur.code_path) {
            let _ = self.host.remove_all(&cur.code_path);
        }
        if !keep_data {
            for u in &installed {
                let _ = self.host.clear_app_data(name, *u, false);
            }
        }
        // the shadow becomes the active setting again, keeping the current per-user state
        let mut restored = shadow.clone();
        restored.users = cur.users.clone();
        restored.updated_system_app = false;
        restored.last_update_time = self.host.now_ms();
        if let Some(su) = &cur.shared_user {
            if let Some(s) = self.s.shared_users.get_mut(su) {
                s.disabled_packages.remove(name);
                s.signing = crate::install::merge_lineage(&crate::signing::SigningDetails::unknown(), &restored.signing);
            }
        }
        self.s.disabled_sys_packages.remove(name);
        self.s.packages.insert(name.to_string(), restored);
        self.s.preferred.retain(|p| p.activity.package != name);
        self.s.record_changed(installed.first().copied().unwrap_or(USER_SYSTEM), name);
        let _ = users;
        self.invalidate();
        self.write_settings();
        let uid0 = make_uid(installed.first().copied().unwrap_or(USER_SYSTEM), cur.app_id);
        // an update that goes back to the system version: removed(replacing) -> added(replacing) -> replaced
        self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REMOVED, USER_ALL).pkg(name).extra(EXTRA_UID, Extra::Int(uid0)).extra(EXTRA_REPLACING, Extra::Bool(true)).extra(EXTRA_DATA_REMOVED, Extra::Bool(false)));
        self.host.broadcast(Broadcast::new(ACTION_PACKAGE_ADDED, USER_ALL).pkg(name).extra(EXTRA_UID, Extra::Int(uid0)).extra(EXTRA_REPLACING, Extra::Bool(true)));
        self.host.broadcast(Broadcast::new(ACTION_PACKAGE_REPLACED, USER_ALL).pkg(name).extra(EXTRA_UID, Extra::Int(uid0)));
        self.host.broadcast(Broadcast::new(ACTION_MY_PACKAGE_REPLACED, USER_ALL).pkg(name).to(name).extra(EXTRA_UID, Extra::Int(uid0)));
        Ok(())
    }

    /// `deleteExistingPackageAsUser`: uninstall a package for one user only, keeping it available to be
    /// re-installed (`installExistingPackage`): `DELETE_KEEP_DATA`-less, system semantics.
    pub fn delete_existing_package(&mut self, caller: Caller, package: &str, user_id: i32) -> DeleteResult {
        self.delete_package(caller, package, VERSION_CODE_HIGHEST, user_id, DELETE_SYSTEM_APP)
    }

    /// `clearApplicationUserData(packageName, observer, userId)`: `Ok(true)` when cleared. Broadcasts
    /// `PACKAGE_DATA_CLEARED`.
    pub fn clear_application_user_data(&mut self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        let name = self.resolve_internal_name(package);
        let own = self.s.packages.get(&name).is_some_and(|p| p.app_id == caller.app_id());
        if !caller.is_system_or_root_or_shell() && !own && !self.host.check_uid_permission(caller.uid, "android.permission.CLEAR_APP_USER_DATA") {
            return Err(PmError::Security("clearApplicationUserData requires CLEAR_APP_USER_DATA".into()));
        }
        let Some(ps) = self.s.packages.get(&name) else { return Ok(false) };
        if self.should_filter_application(caller, Some(ps), user_id) {
            return Ok(false);
        }
        let uid = make_uid(user_id, ps.app_id);
        self.host.kill_app(&name, uid, user_id, "clear data");
        let ok = self.host.clear_app_data(&name, user_id, false).is_ok();
        if ok {
            self.host.broadcast(Broadcast::new(ACTION_PACKAGE_DATA_CLEARED, user_id).pkg(&name).extra(EXTRA_UID, Extra::Int(uid)));
        }
        Ok(ok)
    }

    /// `deleteApplicationCacheFilesAsUser`.
    pub fn delete_application_cache_files(&mut self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        let name = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&name) else { return Ok(false) };
        if !caller.is_system_or_root_or_shell() && caller.app_id() != ps.app_id && !self.host.check_uid_permission(caller.uid, "android.permission.DELETE_CACHE_FILES") {
            return Err(PmError::Security("deleteApplicationCacheFiles requires DELETE_CACHE_FILES".into()));
        }
        Ok(self.host.clear_app_data(&name, user_id, true).is_ok())
    }

    /// `setKeepUninstalledPackages`: packages whose data is kept when they are uninstalled (so a restore
    /// can bring them back).
    pub fn set_keep_uninstalled_packages(&mut self, caller: Caller, packages: &[String]) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("setKeepUninstalledPackages requires a system caller".into()));
        }
        self.keep_uninstalled = packages.iter().cloned().collect();
        Ok(())
    }

    /// Pending uninstalls that are waiting for the shell's confirmation.
    pub fn pending_uninstalls(&self) -> &BTreeMap<i32, PendingUninstall> {
        &self.pending_uninstalls
    }
}
