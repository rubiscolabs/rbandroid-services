//! The small remaining `IPackageManager` methods: per-package preferences (splash screen theme, aspect ratio,
//! harmful-app warning), the install location setting, "who is the permission controller / setup wizard"
//! roles, instant-app stubs (Rubisco has no instant apps), `canRequestPackageInstalls`.

use crate::consts::*;
use crate::intent::IntentFilter;
use crate::pm::*;

impl PackageManager {
    fn visible_setting(&self, caller: Caller, package: &str, user_id: i32) -> Option<String> {
        let name = self.resolve_internal_name(package);
        let ps = self.s.packages.get(&name)?;
        if self.should_filter_application(caller, Some(ps), user_id) { None } else { Some(name) }
    }

    /// `canRequestPackageInstalls(packageName, userId)`: needs `REQUEST_INSTALL_PACKAGES` in the manifest,
    /// then reports the "install unknown apps" app-op.
    pub fn can_request_package_installs(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<bool> {
        let name = self.visible_setting(caller, package, user_id).ok_or_else(|| PmError::IllegalArgument(format!("Unknown package: {package}")))?;
        let ps = &self.s.packages[&name];
        if !caller.is_system_or_root() && caller.app_id() != ps.app_id {
            return Err(PmError::Security(format!("Caller does not own {package}")));
        }
        if !ps.pkg.as_ref().is_some_and(|p| p.requests_permission("android.permission.REQUEST_INSTALL_PACKAGES")) {
            return Err(PmError::Security("Need to declare android.permission.REQUEST_INSTALL_PACKAGES to call this api".into()));
        }
        Ok(self.host.is_install_from_unknown_sources_allowed(&name, make_uid(user_id, ps.app_id), user_id))
    }

    pub fn get_splash_screen_theme(&self, caller: Caller, package: &str, user_id: i32) -> Option<String> {
        let n = self.visible_setting(caller, package, user_id)?;
        self.s.packages[&n].user_state(user_id).splash_screen_theme
    }
    pub fn set_splash_screen_theme(&mut self, caller: Caller, package: &str, theme: Option<&str>, user_id: i32) -> PmResult<()> {
        let n = self.visible_setting(caller, package, user_id).ok_or_else(|| PmError::IllegalArgument(format!("Unknown package: {package}")))?;
        if caller.app_id() != self.s.packages[&n].app_id && !caller.is_system_or_root() {
            return Err(PmError::Security("Calling uid does not own the package".into()));
        }
        self.s.packages.get_mut(&n).unwrap().modify_user_state(user_id).splash_screen_theme = theme.map(|s| s.to_string());
        self.write_settings();
        Ok(())
    }
    pub fn get_user_min_aspect_ratio(&self, caller: Caller, package: &str, user_id: i32) -> i32 {
        self.visible_setting(caller, package, user_id).map(|n| self.s.packages[&n].user_state(user_id).min_aspect_ratio).unwrap_or(0)
    }
    pub fn set_user_min_aspect_ratio(&mut self, caller: Caller, package: &str, user_id: i32, ratio: i32) -> PmResult<()> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.INTERACT_ACROSS_USERS_FULL") {
            return Err(PmError::Security("setUserMinAspectRatio requires a privileged caller".into()));
        }
        let n = self.visible_setting(caller, package, user_id).ok_or_else(|| PmError::IllegalArgument(format!("Unknown package: {package}")))?;
        self.s.packages.get_mut(&n).unwrap().modify_user_state(user_id).min_aspect_ratio = ratio;
        self.write_settings();
        Ok(())
    }
    pub fn get_harmful_app_warning(&self, caller: Caller, package: &str, user_id: i32) -> PmResult<Option<String>> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("getHarmfulAppWarning requires SET_HARMFUL_APP_WARNINGS".into()));
        }
        let n = self.visible_setting(caller, package, user_id).ok_or_else(|| PmError::IllegalArgument(format!("Unknown package: {package}")))?;
        Ok(self.s.packages[&n].user_state(user_id).harmful_app_warning)
    }
    pub fn set_harmful_app_warning(&mut self, caller: Caller, package: &str, warning: Option<&str>, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("setHarmfulAppWarning requires SET_HARMFUL_APP_WARNINGS".into()));
        }
        let n = self.visible_setting(caller, package, user_id).ok_or_else(|| PmError::IllegalArgument(format!("Unknown package: {package}")))?;
        self.s.packages.get_mut(&n).unwrap().modify_user_state(user_id).harmful_app_warning = warning.map(|s| s.to_string());
        self.write_settings();
        Ok(())
    }

    /// `getInstallLocation` / `setInstallLocation` (`Settings.Global.DEFAULT_INSTALL_LOCATION`).
    pub fn get_install_location(&self) -> i32 {
        self.s.default_install_location
    }
    pub fn set_install_location(&mut self, caller: Caller, loc: i32) -> PmResult<bool> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("setInstallLocation requires WRITE_SECURE_SETTINGS".into()));
        }
        if !matches!(loc, INSTALL_LOCATION_AUTO | INSTALL_LOCATION_INTERNAL_ONLY | INSTALL_LOCATION_PREFER_EXTERNAL) {
            return Ok(false);
        }
        self.s.default_install_location = loc;
        self.write_settings();
        Ok(true)
    }

    /// `getRuntimePermissionsVersion` / `setRuntimePermissionsVersion`.
    pub fn get_runtime_permissions_version(&self, user_id: i32) -> i32 {
        self.s.runtime_permissions_version.get(&user_id).copied().unwrap_or(0)
    }
    pub fn set_runtime_permissions_version(&mut self, caller: Caller, version: i32, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("setRuntimePermissionsVersion requires ADJUST_RUNTIME_PERMISSIONS_POLICY".into()));
        }
        self.s.runtime_permissions_version.insert(user_id, version);
        self.write_settings();
        Ok(())
    }

    /// `getPermissionControllerPackageName`, `getSetupWizardPackageName`, ...: `key` as in
    /// `Config::well_known_packages`. The package must be installed to be returned.
    pub fn well_known_package(&self, key: &str) -> Option<String> {
        let p = self.cfg.well_known_packages.get(key)?;
        self.s.packages.get(p).filter(|ps| ps.pkg.is_some()).map(|_| p.clone())
    }

    /// `getAllIntentFilters(packageName)`: every filter of every component of the package.
    pub fn get_all_intent_filters(&self, caller: Caller, package: &str) -> Vec<IntentFilter> {
        let Some(n) = self.visible_setting(caller, package, caller.user_id()) else { return vec![] };
        let Some(pkg) = self.s.packages[&n].pkg.clone() else { return vec![] };
        pkg.all_components().flat_map(|c| c.intent_filters.iter().cloned()).collect()
    }

    /// `getIntentVerificationStatus`: `INTENT_FILTER_DOMAIN_VERIFICATION_STATUS_UNDEFINED` (Rubisco does not
    /// run domain verification).
    pub fn get_intent_verification_status(&self, _package: &str, _user_id: i32) -> i32 {
        0
    }

    /// `isInstantApp` / `getInstantApps`: Rubisco has none.
    pub fn is_instant_app(&self, caller: Caller, package: &str, user_id: i32) -> bool {
        self.visible_setting(caller, package, user_id).is_some_and(|n| self.s.packages[&n].user_state(user_id).instant_app)
    }
    pub fn get_instant_apps(&self, _caller: Caller, _user_id: i32) -> Vec<String> {
        vec![]
    }

    /// `setSystemAppHiddenUntilInstalled(packageName, hidden)`.
    pub fn set_system_app_hidden_until_installed(&mut self, caller: Caller, package: &str, hidden: bool) -> PmResult<()> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.SUSPEND_APPS") {
            return Err(PmError::Security("setSystemAppHiddenUntilInstalled requires a privileged caller".into()));
        }
        let n = self.resolve_internal_name(package);
        match self.s.packages.get_mut(&n) {
            Some(ps) if ps.is_system() => {
                ps.hidden_until_installed = hidden;
                self.invalidate();
                self.write_settings();
                Ok(())
            }
            _ => Err(PmError::IllegalArgument(format!("Unknown system package: {package}"))),
        }
    }

    /// `setUpdateAvailable(packageName, updateAvailable)`: the installer (of record) says an update exists.
    pub fn set_update_available(&mut self, caller: Caller, package: &str, available: bool) -> PmResult<()> {
        let n = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&n) else { return Err(PmError::IllegalArgument(format!("Unknown package: {package}"))) };
        let is_installer = ps.install_source.installer_package_name.as_ref().is_some_and(|i| self.packages_for_uid_internal(caller.uid).contains(i));
        if !caller.is_system_or_root() && !is_installer {
            return Err(PmError::Security("Caller is not the installer of record".into()));
        }
        self.s.packages.get_mut(&n).unwrap().update_available = available;
        self.write_settings();
        Ok(())
    }

    /// `setApplicationCategoryHint(packageName, categoryHint, callerPackageName)`: only the installer of record.
    pub fn set_application_category_hint(&mut self, caller: Caller, package: &str, hint: i32, caller_package: &str) -> PmResult<()> {
        if !caller.is_system_or_root() && !self.packages_for_uid_internal(caller.uid).iter().any(|p| p == caller_package) {
            return Err(PmError::Security(format!("Package {caller_package} does not belong to {}", caller.uid)));
        }
        let n = self.resolve_internal_name(package);
        let Some(ps) = self.s.packages.get(&n) else { return Err(PmError::IllegalArgument(format!("Unknown package: {package}"))) };
        if !caller.is_system_or_root() && ps.install_source.installer_package_name.as_deref() != Some(caller_package) {
            return Err(PmError::Security("Caller is not the installer of record".into()));
        }
        self.s.packages.get_mut(&n).unwrap().category_override = hint;
        self.write_settings();
        Ok(())
    }

    /// `isPackageStateProtected` (device policy / protected packages): none in Rubisco.
    pub fn is_package_state_protected(&self, _package: &str, _user_id: i32) -> bool {
        false
    }
}
