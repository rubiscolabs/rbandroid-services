//! `role`: `RoleManager` (`RoleService` of the Permission mainline module): which package
//! holds HOME / BROWSER / SMS / DIALER / ... on this device.
//!
//! Reference: `packages/modules/Permission/service/java/com/android/role/RoleService.java`
//! (fetched from the `android16-qpr2-release` branch, not part of the local checkout),
//! `framework-s/java/android/app/role/{RoleManager,IRoleManager.aidl}`.
//!
//! Model: the role *definitions* (exclusive / available) are static (Rubisco has no telephony, so
//! the telephony roles are unavailable unless `RoleConfig::telephony`); the *holders* are seeded
//! by the host (`HOME = Rubisco shell`, browser, ...) and changed through the binder methods.
//! Holder changes are answered through a `RemoteCallback` result and notify observers.

use crate::common::{perm, userhandle as uh, Caller, Exception, JResult, PermissionHost};
use std::collections::BTreeMap;

pub const ROLE_ASSISTANT: &str = "android.app.role.ASSISTANT";
pub const ROLE_SYSTEM_GALLERY: &str = "android.app.role.SYSTEM_GALLERY";
pub const ROLE_BROWSER: &str = "android.app.role.BROWSER";
pub const ROLE_DIALER: &str = "android.app.role.DIALER";
pub const ROLE_SMS: &str = "android.app.role.SMS";
pub const ROLE_EMERGENCY: &str = "android.app.role.EMERGENCY";
pub const ROLE_HOME: &str = "android.app.role.HOME";
pub const ROLE_CALL_REDIRECTION: &str = "android.app.role.CALL_REDIRECTION";
pub const ROLE_CALL_SCREENING: &str = "android.app.role.CALL_SCREENING";
pub const ROLE_NOTES: &str = "android.app.role.NOTES";
pub const ROLE_WALLET: &str = "android.app.role.WALLET";
pub const ROLE_SYSTEM_WELLBEING: &str = "android.app.role.SYSTEM_WELLBEING";
pub const ROLE_SYSTEM_SUPERVISION: &str = "android.app.role.SYSTEM_SUPERVISION";
pub const ROLE_SUPERVISION: &str = "android.app.role.SUPERVISION";
pub const ROLE_CONTENT_RESTRICTION: &str = "android.app.role.CONTENT_RESTRICTION";
pub const MANAGE_HOLDERS_FLAG_DONT_KILL_APP: i32 = 1;

/// `(role, exclusive, needs telephony)`
const ROLES: &[(&str, bool, bool)] = &[
    (ROLE_ASSISTANT, true, false),
    (ROLE_SYSTEM_GALLERY, true, false),
    (ROLE_BROWSER, true, false),
    (ROLE_DIALER, true, true),
    (ROLE_SMS, true, true),
    (ROLE_EMERGENCY, true, true),
    (ROLE_HOME, true, false),
    (ROLE_CALL_REDIRECTION, true, true),
    (ROLE_CALL_SCREENING, true, true),
    (ROLE_NOTES, true, false),
    (ROLE_WALLET, true, false),
    (ROLE_SYSTEM_WELLBEING, true, false),
    (ROLE_SYSTEM_SUPERVISION, true, false),
    (ROLE_SUPERVISION, true, false),
    (ROLE_CONTENT_RESTRICTION, true, false),
];

#[derive(Debug, Clone, Default)]
pub struct RoleConfig {
    /// Does the device have telephony (dialer / SMS / emergency / call roles available)?
    pub telephony: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RoleEffect {
    /// `RemoteCallback.sendResult(bundle { RESULT_KEY: success })` of an add / remove / clear.
    CallbackResult { callback: u64, success: bool },
    /// `IOnRoleHoldersChangedListener.onRoleHoldersChanged(role, user)`
    NotifyRoleHoldersChanged { listener: u64, role: String, user_id: i32 },
    /// A role holder lost / gained the role: the package manager must update preferred activities
    /// (HOME / BROWSER defaults) and, unless DONT_KILL_APP, the app may be killed.
    HoldersApplied { role: String, user_id: i32, holders: Vec<String>, kill_app: bool },
}

pub trait RoleHost: PermissionHost {
    /// Does the user exist?
    fn user_exists(&self, user_id: i32) -> bool {
        user_id == 0
    }
    /// Does `package` satisfy the role's requirements (`Role.isPackageQualified`)?
    fn is_qualified(&self, _role: &str, _package: &str, _user_id: i32) -> bool {
        true
    }
    /// `AppOpsManager.checkPackage(callingUid, packageName)`
    fn package_belongs_to_uid(&self, _uid: i32, _package: &str) -> bool {
        true
    }
}

pub struct RoleManagerCore {
    cfg: RoleConfig,
    holders: BTreeMap<(i32, String), Vec<String>>,
    listeners: Vec<(u64, i32)>,
    bypass_qualification: bool,
    fallback_disabled: BTreeMap<(i32, String), bool>,
    visible_for_test: BTreeMap<(i32, String), bool>,
    default_holders_for_test: BTreeMap<(i32, String), Vec<String>>,
    effects: Vec<RoleEffect>,
}

impl RoleManagerCore {
    pub fn new(cfg: RoleConfig) -> Self {
        RoleManagerCore {
            cfg,
            holders: BTreeMap::new(),
            listeners: Vec::new(),
            bypass_qualification: false,
            fallback_disabled: BTreeMap::new(),
            visible_for_test: BTreeMap::new(),
            default_holders_for_test: BTreeMap::new(),
            effects: Vec::new(),
        }
    }
    pub fn take_effects(&mut self) -> Vec<RoleEffect> {
        std::mem::take(&mut self.effects)
    }
    /// Seed a holder (boot-time default: `HOME = org.rubisco.shell`). Does not notify.
    pub fn seed_holder(&mut self, role: &str, user_id: i32, package: &str) {
        let e = self.holders.entry((user_id, role.to_string())).or_default();
        if !e.iter().any(|p| p == package) {
            if Self::is_exclusive(role) {
                e.clear();
            }
            e.push(package.to_string());
        }
    }
    /// Seed "nobody holds this role" (a configured `none`, docs/core/desktop-bridges.md): removes the seeded holder, does not notify.
    pub fn seed_clear(&mut self, role: &str, user_id: i32) {
        self.holders.insert((user_id, role.to_string()), Vec::new());
    }
    fn is_exclusive(role: &str) -> bool {
        ROLES.iter().find(|r| r.0 == role).map(|r| r.1).unwrap_or(true)
    }
    fn role_known(role: &str) -> bool {
        ROLES.iter().any(|r| r.0 == role)
    }
    /// The role table (`roles.xml`): known and, for telephony roles, only when telephony exists.
    pub fn is_role_available(&self, role: &str) -> bool {
        ROLES.iter().find(|r| r.0 == role).map(|r| !r.2 || self.cfg.telephony).unwrap_or(false)
    }
    pub fn known_roles(&self) -> Vec<&'static str> {
        ROLES.iter().map(|r| r.0).collect()
    }

    fn cross_user(&self, h: &dyn RoleHost, c: Caller, user_id: i32, name: &str) -> JResult<()> {
        if user_id == uh::USER_ALL {
            return Err(Exception::illegal_argument(format!("Call does not support special user #-1 in {name}")));
        }
        if user_id != c.user_id() && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS_FULL) && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Err(Exception::security(format!("Neither user {} nor current process has android.permission.INTERACT_ACROSS_USERS_FULL ({name})", c.uid)));
        }
        Ok(())
    }
    fn non_empty(v: &str, what: &str) -> JResult<()> {
        if v.is_empty() {
            Err(Exception::illegal_argument(format!("{what} cannot be null or empty")))
        } else {
            Ok(())
        }
    }

    // ---- IRoleManager ------------------------------------------------------------------------------

    /// `isRoleAvailableAsUser(role, user)`
    pub fn is_role_available_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<bool> {
        self.cross_user(h, c, user_id, "isRoleAvailableAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(false);
        }
        Self::non_empty(role, "roleName")?;
        Ok(self.is_role_available(role))
    }
    /// `isRoleHeldAsUser(role, package, user)`
    pub fn is_role_held_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, package: &str, user_id: i32) -> JResult<bool> {
        if !h.package_belongs_to_uid(c.uid, package) {
            return Err(Exception::security(format!("Package {package} does not belong to {}", c.uid)));
        }
        self.cross_user(h, c, user_id, "isRoleHeldAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(false);
        }
        Self::non_empty(role, "roleName")?;
        Self::non_empty(package, "packageName")?;
        Ok(self.holders.get(&(user_id, role.to_string())).map_or(false, |v| v.iter().any(|p| p == package)))
    }
    /// `getRoleHoldersAsUser(role, user)`: MANAGE_ROLE_HOLDERS or GET_ROLE_HOLDERS
    pub fn get_role_holders_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<Vec<String>> {
        self.cross_user(h, c, user_id, "getRoleHoldersAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(Vec::new());
        }
        if !h.has_permission(c.uid, c.pid, perm::MANAGE_ROLE_HOLDERS) && !h.has_permission(c.uid, c.pid, perm::GET_ROLE_HOLDERS) {
            return Err(Exception::security(format!("Neither user {} nor current process has any of [{}, {}]", c.uid, perm::MANAGE_ROLE_HOLDERS, perm::GET_ROLE_HOLDERS)));
        }
        Self::non_empty(role, "roleName")?;
        Ok(self.holders.get(&(user_id, role.to_string())).cloned().unwrap_or_default())
    }

    fn notify(&mut self, role: &str, user_id: i32, kill_app: bool) {
        let holders = self.holders.get(&(user_id, role.to_string())).cloned().unwrap_or_default();
        self.effects.push(RoleEffect::HoldersApplied { role: role.to_string(), user_id, holders, kill_app });
        let ls: Vec<(u64, i32)> = self.listeners.iter().copied().filter(|(_, u)| *u == user_id || *u == uh::USER_ALL).collect();
        for (l, _) in ls {
            self.effects.push(RoleEffect::NotifyRoleHoldersChanged { listener: l, role: role.to_string(), user_id });
        }
    }

    /// `addRoleHolderAsUser(role, package, flags, user, callback)`: MANAGE_ROLE_HOLDERS; the
    /// result goes to `callback`. Exclusive roles replace the previous holder.
    pub fn add_role_holder_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, package: &str, flags: i32, user_id: i32, callback: Option<u64>) -> JResult<()> {
        self.cross_user(h, c, user_id, "addRoleHolderAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(());
        }
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "addRoleHolderAsUser")?;
        Self::non_empty(role, "roleName")?;
        Self::non_empty(package, "packageName")?;
        let Some(callback) = callback else { return Err(Exception::null_pointer("callback cannot be null")) };
        let ok = Self::role_known(role) && self.is_role_available(role) && (self.bypass_qualification || h.is_qualified(role, package, user_id));
        if ok {
            let kill = flags & MANAGE_HOLDERS_FLAG_DONT_KILL_APP == 0;
            let e = self.holders.entry((user_id, role.to_string())).or_default();
            let changed = !e.iter().any(|p| p == package) || (Self::is_exclusive(role) && e.len() > 1);
            if Self::is_exclusive(role) {
                e.clear();
            }
            if !e.iter().any(|p| p == package) {
                e.push(package.to_string());
            }
            if changed {
                self.notify(role, user_id, kill);
            }
        }
        self.effects.push(RoleEffect::CallbackResult { callback, success: ok });
        Ok(())
    }
    /// `removeRoleHolderAsUser`
    pub fn remove_role_holder_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, package: &str, flags: i32, user_id: i32, callback: Option<u64>) -> JResult<()> {
        self.cross_user(h, c, user_id, "removeRoleHolderAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(());
        }
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "removeRoleHolderAsUser")?;
        Self::non_empty(role, "roleName")?;
        Self::non_empty(package, "packageName")?;
        let Some(callback) = callback else { return Err(Exception::null_pointer("callback cannot be null")) };
        let ok = Self::role_known(role) && self.is_role_available(role);
        if ok {
            if let Some(e) = self.holders.get_mut(&(user_id, role.to_string())) {
                let n = e.len();
                e.retain(|p| p != package);
                if n != e.len() {
                    self.notify(role, user_id, flags & MANAGE_HOLDERS_FLAG_DONT_KILL_APP == 0);
                }
            }
        }
        self.effects.push(RoleEffect::CallbackResult { callback, success: ok });
        Ok(())
    }
    /// `clearRoleHoldersAsUser`
    pub fn clear_role_holders_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, flags: i32, user_id: i32, callback: Option<u64>) -> JResult<()> {
        self.cross_user(h, c, user_id, "clearRoleHoldersAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(());
        }
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "clearRoleHoldersAsUser")?;
        Self::non_empty(role, "roleName")?;
        let Some(callback) = callback else { return Err(Exception::null_pointer("callback cannot be null")) };
        let ok = Self::role_known(role) && self.is_role_available(role);
        if ok {
            let had = self.holders.get_mut(&(user_id, role.to_string())).map(|e| std::mem::take(e)).map_or(false, |e| !e.is_empty());
            if had {
                self.notify(role, user_id, flags & MANAGE_HOLDERS_FLAG_DONT_KILL_APP == 0);
            }
        }
        self.effects.push(RoleEffect::CallbackResult { callback, success: ok });
        Ok(())
    }
    /// `getDefaultApplicationAsUser(role, user)`: first holder of the (exclusive) role; null
    /// when none. Needs MANAGE_ROLE_HOLDERS.
    pub fn get_default_application_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<Option<String>> {
        self.cross_user(h, c, user_id, "getDefaultApplicationAsUser")?;
        if !h.user_exists(user_id) {
            return Ok(None);
        }
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "getDefaultApplicationAsUser")?;
        Self::non_empty(role, "roleName")?;
        Ok(self.holders.get(&(user_id, role.to_string())).and_then(|v| v.first().cloned()))
    }
    /// `setDefaultApplicationAsUser(role, package, flags, user, callback)`: None package clears.
    pub fn set_default_application_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, package: Option<&str>, flags: i32, user_id: i32, callback: Option<u64>) -> JResult<()> {
        match package {
            Some(p) => self.add_role_holder_as_user(h, c, role, p, flags, user_id, callback),
            None => self.clear_role_holders_as_user(h, c, role, flags, user_id, callback),
        }
    }
    pub fn add_on_role_holders_changed_listener_as_user(&mut self, h: &dyn RoleHost, c: Caller, listener: u64, user_id: i32) -> JResult<()> {
        self.cross_user_all_ok(h, c, user_id)?;
        h.enforce(c, perm::OBSERVE_ROLE_HOLDERS, "addOnRoleHoldersChangedListenerAsUser")?;
        if !self.listeners.iter().any(|(l, _)| *l == listener) {
            self.listeners.push((listener, user_id));
        }
        Ok(())
    }
    fn cross_user_all_ok(&self, h: &dyn RoleHost, c: Caller, user_id: i32) -> JResult<()> {
        if user_id == uh::USER_ALL {
            return Ok(());
        }
        self.cross_user(h, c, user_id, "addOnRoleHoldersChangedListenerAsUser")
    }
    pub fn remove_on_role_holders_changed_listener_as_user(&mut self, h: &dyn RoleHost, c: Caller, listener: u64, user_id: i32) -> JResult<()> {
        self.cross_user_all_ok(h, c, user_id)?;
        h.enforce(c, perm::OBSERVE_ROLE_HOLDERS, "removeOnRoleHoldersChangedListenerAsUser")?;
        self.listeners.retain(|(l, _)| *l != listener);
        Ok(())
    }
    pub fn listener_died(&mut self, listener: u64) {
        self.listeners.retain(|(l, _)| *l != listener);
    }
    pub fn is_bypassing_role_qualification(&self, h: &dyn RoleHost, c: Caller) -> JResult<bool> {
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "isBypassingRoleQualification")?;
        Ok(self.bypass_qualification)
    }
    pub fn set_bypassing_role_qualification(&mut self, h: &dyn RoleHost, c: Caller, v: bool) -> JResult<()> {
        h.enforce(c, perm::BYPASS_ROLE_QUALIFICATION, "setBypassingRoleQualification")?;
        self.bypass_qualification = v;
        Ok(())
    }
    pub fn is_role_fallback_enabled_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<bool> {
        self.cross_user(h, c, user_id, "isRoleFallbackEnabledAsUser")?;
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "isRoleFallbackEnabledAsUser")?;
        Ok(!self.fallback_disabled.get(&(user_id, role.to_string())).copied().unwrap_or(false))
    }
    pub fn set_role_fallback_enabled_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, enabled: bool, user_id: i32) -> JResult<()> {
        self.cross_user(h, c, user_id, "setRoleFallbackEnabledAsUser")?;
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "setRoleFallbackEnabledAsUser")?;
        self.fallback_disabled.insert((user_id, role.to_string()), !enabled);
        Ok(())
    }
    /// `getBrowserRoleHolder(userId)`: null when none
    pub fn get_browser_role_holder(&self, h: &dyn RoleHost, c: Caller, user_id: i32) -> JResult<Option<String>> {
        self.cross_user(h, c, user_id, "getBrowserRoleHolder")?;
        Ok(self.holders.get(&(user_id, ROLE_BROWSER.to_string())).and_then(|v| v.first().cloned()))
    }
    /// `setBrowserRoleHolder(package, userId)`: SET_PREFERRED_APPLICATIONS; None clears; false if
    /// unqualified.
    pub fn set_browser_role_holder(&mut self, h: &dyn RoleHost, c: Caller, package: Option<&str>, user_id: i32) -> JResult<bool> {
        self.cross_user(h, c, user_id, "setBrowserRoleHolder")?;
        if !h.has_permission(c.uid, c.pid, "android.permission.SET_PREFERRED_APPLICATIONS") && !h.has_permission(c.uid, c.pid, perm::MANAGE_ROLE_HOLDERS) {
            return Err(Exception::security("setBrowserRoleHolder requires SET_PREFERRED_APPLICATIONS"));
        }
        match package {
            Some(p) => {
                if !(self.bypass_qualification || h.is_qualified(ROLE_BROWSER, p, user_id)) {
                    return Ok(false);
                }
                let e = self.holders.entry((user_id, ROLE_BROWSER.to_string())).or_default();
                if e.first().map(String::as_str) != Some(p) {
                    e.clear();
                    e.push(p.to_string());
                    self.notify(ROLE_BROWSER, user_id, false);
                }
                Ok(true)
            }
            None => {
                if self.holders.remove(&(user_id, ROLE_BROWSER.to_string())).map_or(false, |v| !v.is_empty()) {
                    self.notify(ROLE_BROWSER, user_id, false);
                }
                Ok(true)
            }
        }
    }
    pub fn get_sms_role_holder(&self, h: &dyn RoleHost, c: Caller, user_id: i32) -> JResult<Option<String>> {
        self.cross_user(h, c, user_id, "getSmsRoleHolder")?;
        Ok(self.holders.get(&(user_id, ROLE_SMS.to_string())).and_then(|v| v.first().cloned()))
    }
    pub fn get_emergency_role_holder(&self, h: &dyn RoleHost, c: Caller, user_id: i32) -> JResult<Option<String>> {
        self.cross_user(h, c, user_id, "getEmergencyRoleHolder")?;
        Ok(self.holders.get(&(user_id, ROLE_EMERGENCY.to_string())).and_then(|v| v.first().cloned()))
    }
    /// `getHeldRolesFromControllerAsUser(package, user)`: MANAGE_ROLE_HOLDERS (system)
    pub fn get_held_roles_from_controller_as_user(&self, h: &dyn RoleHost, c: Caller, package: &str, user_id: i32) -> JResult<Vec<String>> {
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "getHeldRolesFromControllerAsUser")?;
        Ok(self.holders.iter().filter(|((u, _), v)| *u == user_id && v.iter().any(|p| p == package)).map(|((_, r), _)| r.clone()).collect())
    }
    /// `isRoleVisibleAsUser`: visible when available (test override aside)
    pub fn is_role_visible_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<bool> {
        self.cross_user(h, c, user_id, "isRoleVisibleAsUser")?;
        Ok(self.visible_for_test.get(&(user_id, role.to_string())).copied().unwrap_or_else(|| self.is_role_available(role)))
    }
    pub fn is_application_visible_for_role_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, package: &str, user_id: i32) -> JResult<bool> {
        self.cross_user(h, c, user_id, "isApplicationVisibleForRoleAsUser")?;
        Ok(self.is_role_available(role) && h.is_qualified(role, package, user_id))
    }
    pub fn set_role_visible_for_test_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, visible: bool, user_id: i32) -> JResult<()> {
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "setRoleVisibleForTestAsUser")?;
        self.visible_for_test.insert((user_id, role.to_string()), visible);
        Ok(())
    }
    pub fn set_default_holders_for_test_as_user(&mut self, h: &dyn RoleHost, c: Caller, role: &str, packages: Vec<String>, user_id: i32) -> JResult<()> {
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "setDefaultHoldersForTestAsUser")?;
        self.default_holders_for_test.insert((user_id, role.to_string()), packages);
        Ok(())
    }
    pub fn get_default_holders_for_test_as_user(&self, h: &dyn RoleHost, c: Caller, role: &str, user_id: i32) -> JResult<Vec<String>> {
        h.enforce(c, perm::MANAGE_ROLE_HOLDERS, "getDefaultHoldersForTestAsUser")?;
        Ok(self.default_holders_for_test.get(&(user_id, role.to_string())).cloned().unwrap_or_default())
    }
    /// A package was removed: it loses all its roles (`onPackageRemoved`).
    pub fn package_removed(&mut self, package: &str, user_id: i32) {
        let roles: Vec<String> = self.holders.iter().filter(|((u, _), v)| *u == user_id && v.iter().any(|p| p == package)).map(|((_, r), _)| r.clone()).collect();
        for r in roles {
            if let Some(v) = self.holders.get_mut(&(user_id, r.clone())) {
                v.retain(|p| p != package);
            }
            self.notify(&r, user_id, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;
    use std::collections::BTreeSet;

    struct H {
        perms: BTreeSet<&'static str>,
        unqualified: BTreeSet<(String, String)>,
    }
    impl PermissionHost for H {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool {
            self.perms.contains(p)
        }
    }
    impl RoleHost for H {
        fn is_qualified(&self, role: &str, package: &str, _: i32) -> bool {
            !self.unqualified.contains(&(role.to_string(), package.to_string()))
        }
    }
    fn h(perms: &[&'static str]) -> H {
        H { perms: perms.iter().copied().collect(), unqualified: BTreeSet::new() }
    }
    const APP: Caller = Caller::new(10_100, 1);
    const SYS: Caller = Caller::new(1000, 1);
    fn core() -> RoleManagerCore {
        let mut c = RoleManagerCore::new(RoleConfig::default());
        c.seed_holder(ROLE_HOME, 0, "org.rubisco.shell");
        c.seed_holder(ROLE_BROWSER, 0, "org.mozilla.firefox");
        c
    }

    #[test]
    fn availability_of_roles() {
        let c = core();
        let hh = h(&[]);
        assert_eq!(c.is_role_available_as_user(&hh, APP, ROLE_HOME, 0), Ok(true));
        assert_eq!(c.is_role_available_as_user(&hh, APP, ROLE_BROWSER, 0), Ok(true));
        assert_eq!(c.is_role_available_as_user(&hh, APP, ROLE_SMS, 0), Ok(false)); // no telephony
        assert_eq!(c.is_role_available_as_user(&hh, APP, ROLE_DIALER, 0), Ok(false));
        assert_eq!(c.is_role_available_as_user(&hh, APP, "android.app.role.NOPE", 0), Ok(false));
        // another user needs the cross-user permission first; an unknown user is then "not available"
        assert!(c.is_role_available_as_user(&hh, APP, ROLE_HOME, 5).is_err());
        assert_eq!(c.is_role_available_as_user(&h(&[perm::INTERACT_ACROSS_USERS_FULL]), APP, ROLE_HOME, 5), Ok(false));
    }

    #[test]
    fn telephony_config_enables_telephony_roles() {
        let c = RoleManagerCore::new(RoleConfig { telephony: true });
        assert!(c.is_role_available(ROLE_SMS) && c.is_role_available(ROLE_DIALER) && c.is_role_available(ROLE_EMERGENCY));
        assert_eq!(c.known_roles().len(), 15, "the 14 of roles.xml + SYSTEM_GALLERY (the desktop bridges' gallery default)");
    }

    #[test]
    fn cross_user_requires_interact_across_users() {
        let c = core();
        let e = c.is_role_available_as_user(&h(&[]), APP, ROLE_HOME, 10).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert!(c.is_role_available_as_user(&h(&[perm::INTERACT_ACROSS_USERS_FULL]), APP, ROLE_HOME, 10).is_ok());
        assert_eq!(c.is_role_available_as_user(&h(&[]), APP, ROLE_HOME, uh::USER_ALL).unwrap_err().kind, ExceptionKind::IllegalArgument);
    }

    #[test]
    fn home_holder_is_the_shell() {
        let c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        assert_eq!(c.get_role_holders_as_user(&hh, APP, ROLE_HOME, 0).unwrap(), vec!["org.rubisco.shell".to_string()]);
        assert_eq!(c.is_role_held_as_user(&h(&[]), APP, ROLE_HOME, "org.rubisco.shell", 0), Ok(true));
        assert_eq!(c.is_role_held_as_user(&h(&[]), APP, ROLE_HOME, "com.other.launcher", 0), Ok(false));
        assert_eq!(c.is_role_held_as_user(&h(&[]), APP, ROLE_SMS, "x", 0), Ok(false));
        assert_eq!(c.get_default_application_as_user(&hh, APP, ROLE_HOME, 0).unwrap().as_deref(), Some("org.rubisco.shell"));
        assert_eq!(c.get_default_application_as_user(&hh, APP, ROLE_NOTES, 0).unwrap(), None);
    }

    #[test]
    fn get_holders_needs_a_permission_and_non_empty_names() {
        let c = core();
        assert_eq!(c.get_role_holders_as_user(&h(&[]), APP, ROLE_HOME, 0).unwrap_err().kind, ExceptionKind::Security);
        assert!(c.get_role_holders_as_user(&h(&[perm::GET_ROLE_HOLDERS]), APP, ROLE_HOME, 0).is_ok());
        let e = c.get_role_holders_as_user(&h(&[perm::GET_ROLE_HOLDERS]), APP, "", 0).unwrap_err();
        assert_eq!(e.message, "roleName cannot be null or empty");
        assert_eq!(c.is_role_held_as_user(&h(&[]), APP, ROLE_HOME, "", 0).unwrap_err().message, "packageName cannot be null or empty");
    }

    #[test]
    fn adding_a_holder_replaces_the_exclusive_one_and_notifies() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS, perm::OBSERVE_ROLE_HOLDERS]);
        c.add_on_role_holders_changed_listener_as_user(&hh, APP, 9, 0).unwrap();
        c.add_role_holder_as_user(&hh, APP, ROLE_HOME, "com.other.launcher", 0, 0, Some(1)).unwrap();
        let fx = c.take_effects();
        assert!(fx.contains(&RoleEffect::CallbackResult { callback: 1, success: true }));
        assert!(fx.contains(&RoleEffect::NotifyRoleHoldersChanged { listener: 9, role: ROLE_HOME.into(), user_id: 0 }));
        assert!(fx.contains(&RoleEffect::HoldersApplied { role: ROLE_HOME.into(), user_id: 0, holders: vec!["com.other.launcher".into()], kill_app: true }));
        assert_eq!(c.get_role_holders_as_user(&hh, APP, ROLE_HOME, 0).unwrap(), vec!["com.other.launcher".to_string()]);
        // same again: no notification, still success
        c.add_role_holder_as_user(&hh, APP, ROLE_HOME, "com.other.launcher", MANAGE_HOLDERS_FLAG_DONT_KILL_APP, 0, Some(2)).unwrap();
        assert_eq!(c.take_effects(), vec![RoleEffect::CallbackResult { callback: 2, success: true }]);
    }

    #[test]
    fn dont_kill_flag_is_forwarded() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        c.add_role_holder_as_user(&hh, APP, ROLE_NOTES, "com.notes", MANAGE_HOLDERS_FLAG_DONT_KILL_APP, 0, Some(1)).unwrap();
        assert!(c.take_effects().iter().any(|e| matches!(e, RoleEffect::HoldersApplied { kill_app: false, .. })));
    }

    #[test]
    fn unqualified_or_unavailable_roles_fail_through_the_callback() {
        let mut c = core();
        let mut hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        hh.unqualified.insert((ROLE_HOME.into(), "com.bad".into()));
        c.add_role_holder_as_user(&hh, APP, ROLE_HOME, "com.bad", 0, 0, Some(1)).unwrap();
        c.add_role_holder_as_user(&hh, APP, ROLE_SMS, "com.sms", 0, 0, Some(2)).unwrap();
        c.add_role_holder_as_user(&hh, APP, "android.app.role.NOPE", "com.x", 0, 0, Some(3)).unwrap();
        let fx = c.take_effects();
        assert_eq!(fx, vec![
            RoleEffect::CallbackResult { callback: 1, success: false },
            RoleEffect::CallbackResult { callback: 2, success: false },
            RoleEffect::CallbackResult { callback: 3, success: false },
        ]);
        assert_eq!(c.get_role_holders_as_user(&hh, APP, ROLE_HOME, 0).unwrap(), vec!["org.rubisco.shell".to_string()]);
    }

    #[test]
    fn qualification_can_be_bypassed() {
        let mut c = core();
        let mut hh = h(&[perm::MANAGE_ROLE_HOLDERS, perm::BYPASS_ROLE_QUALIFICATION]);
        hh.unqualified.insert((ROLE_HOME.into(), "com.bad".into()));
        assert_eq!(c.is_bypassing_role_qualification(&hh, SYS), Ok(false));
        c.set_bypassing_role_qualification(&hh, SYS, true).unwrap();
        assert_eq!(c.is_bypassing_role_qualification(&hh, SYS), Ok(true));
        c.add_role_holder_as_user(&hh, APP, ROLE_HOME, "com.bad", 0, 0, Some(1)).unwrap();
        assert!(c.take_effects().contains(&RoleEffect::CallbackResult { callback: 1, success: true }));
        assert!(c.set_bypassing_role_qualification(&h(&[]), APP, false).is_err());
    }

    #[test]
    fn add_remove_clear_need_manage_role_holders() {
        let mut c = core();
        let none = h(&[]);
        assert_eq!(c.add_role_holder_as_user(&none, APP, ROLE_HOME, "x", 0, 0, Some(1)).unwrap_err().kind, ExceptionKind::Security);
        assert!(c.remove_role_holder_as_user(&none, APP, ROLE_HOME, "x", 0, 0, Some(1)).is_err());
        assert!(c.clear_role_holders_as_user(&none, APP, ROLE_HOME, 0, 0, Some(1)).is_err());
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        assert_eq!(c.add_role_holder_as_user(&hh, APP, ROLE_HOME, "x", 0, 0, None).unwrap_err().kind, ExceptionKind::NullPointer);
        // unknown user: silently returns without calling back
        assert!(c.add_role_holder_as_user(&h(&[perm::MANAGE_ROLE_HOLDERS, perm::INTERACT_ACROSS_USERS_FULL]), APP, ROLE_HOME, "x", 0, 11, Some(1)).is_ok());
        assert!(c.take_effects().is_empty());
    }

    #[test]
    fn remove_and_clear() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        c.remove_role_holder_as_user(&hh, APP, ROLE_BROWSER, "not.a.holder", 0, 0, Some(1)).unwrap();
        assert_eq!(c.take_effects(), vec![RoleEffect::CallbackResult { callback: 1, success: true }]);
        c.remove_role_holder_as_user(&hh, APP, ROLE_BROWSER, "org.mozilla.firefox", 0, 0, Some(2)).unwrap();
        let fx = c.take_effects();
        assert!(fx.contains(&RoleEffect::CallbackResult { callback: 2, success: true }));
        assert!(fx.iter().any(|e| matches!(e, RoleEffect::HoldersApplied { holders, .. } if holders.is_empty())));
        c.clear_role_holders_as_user(&hh, APP, ROLE_HOME, 0, 0, Some(3)).unwrap();
        assert!(c.get_role_holders_as_user(&hh, APP, ROLE_HOME, 0).unwrap().is_empty());
    }

    #[test]
    fn default_application_setters() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        c.set_default_application_as_user(&hh, APP, ROLE_NOTES, Some("com.notes"), 0, 0, Some(1)).unwrap();
        assert_eq!(c.get_default_application_as_user(&hh, APP, ROLE_NOTES, 0).unwrap().as_deref(), Some("com.notes"));
        c.set_default_application_as_user(&hh, APP, ROLE_NOTES, None, 0, 0, Some(2)).unwrap();
        assert_eq!(c.get_default_application_as_user(&hh, APP, ROLE_NOTES, 0).unwrap(), None);
    }

    #[test]
    fn browser_role_shortcuts() {
        let mut c = core();
        let none = h(&[]);
        assert_eq!(c.get_browser_role_holder(&none, APP, 0).unwrap().as_deref(), Some("org.mozilla.firefox"));
        assert!(c.set_browser_role_holder(&none, APP, Some("org.other.browser"), 0).is_err());
        let sp = h(&["android.permission.SET_PREFERRED_APPLICATIONS"]);
        assert_eq!(c.set_browser_role_holder(&sp, APP, Some("org.other.browser"), 0), Ok(true));
        assert_eq!(c.get_browser_role_holder(&none, APP, 0).unwrap().as_deref(), Some("org.other.browser"));
        let mut bad = h(&["android.permission.SET_PREFERRED_APPLICATIONS"]);
        bad.unqualified.insert((ROLE_BROWSER.into(), "org.not.browser".into()));
        assert_eq!(c.set_browser_role_holder(&bad, APP, Some("org.not.browser"), 0), Ok(false));
        assert_eq!(c.set_browser_role_holder(&sp, APP, None, 0), Ok(true));
        assert_eq!(c.get_browser_role_holder(&none, APP, 0).unwrap(), None);
        assert_eq!(c.get_sms_role_holder(&none, APP, 0).unwrap(), None);
        assert_eq!(c.get_emergency_role_holder(&none, APP, 0).unwrap(), None);
    }

    #[test]
    fn listeners_are_filtered_by_user_and_removed() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS, perm::OBSERVE_ROLE_HOLDERS, perm::INTERACT_ACROSS_USERS_FULL]);
        c.add_on_role_holders_changed_listener_as_user(&hh, APP, 1, uh::USER_ALL).unwrap();
        c.add_on_role_holders_changed_listener_as_user(&hh, APP, 2, 10).unwrap();
        c.add_role_holder_as_user(&hh, APP, ROLE_NOTES, "n", 0, 0, Some(5)).unwrap();
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, RoleEffect::NotifyRoleHoldersChanged { listener: 1, .. })));
        assert!(!fx.iter().any(|e| matches!(e, RoleEffect::NotifyRoleHoldersChanged { listener: 2, .. })));
        c.remove_on_role_holders_changed_listener_as_user(&hh, APP, 1, uh::USER_ALL).unwrap();
        c.add_role_holder_as_user(&hh, APP, ROLE_NOTES, "n2", 0, 0, Some(6)).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, RoleEffect::NotifyRoleHoldersChanged { .. })));
        assert!(c.add_on_role_holders_changed_listener_as_user(&h(&[]), APP, 3, 0).is_err());
    }

    #[test]
    fn package_removal_drops_roles() {
        let mut c = core();
        c.package_removed("org.mozilla.firefox", 0);
        assert_eq!(c.get_browser_role_holder(&h(&[]), APP, 0).unwrap(), None);
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, RoleEffect::HoldersApplied { role, .. } if role == ROLE_BROWSER)));
    }

    #[test]
    fn held_roles_from_controller() {
        let c = core();
        let sys = h(&[perm::MANAGE_ROLE_HOLDERS]);
        assert_eq!(c.get_held_roles_from_controller_as_user(&sys, SYS, "org.rubisco.shell", 0).unwrap(), vec![ROLE_HOME.to_string()]);
        assert!(c.get_held_roles_from_controller_as_user(&h(&[]), APP, "x", 0).is_err());
    }

    #[test]
    fn fallback_and_test_hooks() {
        let mut c = core();
        let hh = h(&[perm::MANAGE_ROLE_HOLDERS]);
        assert_eq!(c.is_role_fallback_enabled_as_user(&hh, SYS, ROLE_HOME, 0), Ok(true));
        c.set_role_fallback_enabled_as_user(&hh, SYS, ROLE_HOME, false, 0).unwrap();
        assert_eq!(c.is_role_fallback_enabled_as_user(&hh, SYS, ROLE_HOME, 0), Ok(false));
        assert_eq!(c.is_role_visible_as_user(&hh, APP, ROLE_HOME, 0), Ok(true));
        c.set_role_visible_for_test_as_user(&hh, SYS, ROLE_HOME, false, 0).unwrap();
        assert_eq!(c.is_role_visible_as_user(&hh, APP, ROLE_HOME, 0), Ok(false));
        c.set_default_holders_for_test_as_user(&hh, SYS, ROLE_HOME, vec!["a".into()], 0).unwrap();
        assert_eq!(c.get_default_holders_for_test_as_user(&hh, SYS, ROLE_HOME, 0), Ok(vec!["a".to_string()]));
        assert_eq!(c.is_application_visible_for_role_as_user(&hh, APP, ROLE_HOME, "p", 0), Ok(true));
    }

    #[test]
    fn exclusive_seed_replaces() {
        let mut c = RoleManagerCore::new(RoleConfig::default());
        c.seed_holder(ROLE_HOME, 0, "a");
        c.seed_holder(ROLE_HOME, 0, "b");
        assert_eq!(c.get_role_holders_as_user(&h(&[perm::GET_ROLE_HOLDERS]), APP, ROLE_HOME, 0).unwrap(), vec!["b".to_string()]);
    }
}
