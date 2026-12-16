//! `idle`: `DeviceIdleController`'s allowlist API (accept + store; no Doze state machine) and
//! `StatusBarManagerService`'s panel calls (effects for the Rubisco shell).
//!
//! Reference: `apex/jobscheduler/service/java/com/android/server/DeviceIdleController.java`
//! (`BinderService`), `IDeviceIdleController.aidl`;
//! `services/core/java/com/android/server/statusbar/StatusBarManagerService.java`.
//!
//! Doze itself never starts (`isDeviceIdleMode() == false`); the lists are real so that
//! `PowerManager.isIgnoringBatteryOptimizations`, alarm exemptions and job/wake-lock exemptions work.

use crate::common::{perm, userhandle as uh, Caller, Exception, JResult, Ms, PermissionHost};
use std::collections::{BTreeMap, BTreeSet};

// (aconfig: `use_cpu_time_for_temp_allowlist` = true in the image: Android measures the temp allowlist in
// CPU time; this core uses the elapsed clock the adapter passes, so suspended time also counts.)
pub const DEFAULT_MAX_TEMP_APP_ALLOWLIST_DURATION_MS: Ms = 5 * 60 * 1000;
pub const DEFAULT_MMS_TEMP_APP_ALLOWLIST_DURATION_MS: Ms = 60 * 1000;
pub const DEFAULT_SMS_TEMP_APP_ALLOWLIST_DURATION_MS: Ms = 20 * 1000;

#[derive(Debug, Clone, PartialEq)]
pub enum IdleEffect {
    /// `PowerManagerInternal.setDeviceIdleWhitelist(appIds)` (full allowlist: except-idle + user + system)
    WhitelistChanged { app_ids: Vec<i32> },
    /// `setDeviceIdleTempWhitelist(appIds)`
    TempWhitelistChanged { app_ids: Vec<i32> },
    /// `ACTION_POWER_SAVE_WHITELIST_CHANGED` / `ACTION_POWER_SAVE_TEMP_WHITELIST_CHANGED`
    Broadcast { action: String },
    /// persist the user allowlist (`deviceidle.xml`)
    Persist,
    ScheduleTick { at: Option<Ms> },
}

pub trait IdleHost: PermissionHost {
    /// package -> appId for the user; None when not installed.
    fn package_app_id(&self, package: &str, user_id: i32) -> Option<i32>;
    /// `filterAppAccess` (package visibility): true = hidden from the caller
    fn filter_app_access(&self, _package: &str, _uid: i32, _user_id: i32) -> bool {
        false
    }
}

#[derive(Debug, Clone)]
pub struct IdleConfig {
    pub max_temp: Ms,
    pub mms_temp: Ms,
    pub sms_temp: Ms,
}
impl Default for IdleConfig {
    fn default() -> Self {
        IdleConfig { max_temp: DEFAULT_MAX_TEMP_APP_ALLOWLIST_DURATION_MS, mms_temp: DEFAULT_MMS_TEMP_APP_ALLOWLIST_DURATION_MS, sms_temp: DEFAULT_SMS_TEMP_APP_ALLOWLIST_DURATION_MS }
    }
}

pub struct DeviceIdleCore {
    cfg: IdleConfig,
    /// `SystemConfig.getAllowInPowerSave()` (full)
    system_whitelist: BTreeSet<String>,
    /// `SystemConfig.getAllowInPowerSaveExceptIdle()`
    system_except_idle: BTreeSet<String>,
    removed_system: BTreeSet<String>,
    user_whitelist: BTreeSet<String>,
    temp: BTreeMap<i32, Ms>, // appId -> expiry
    app_ids: BTreeMap<String, i32>,
    effects: Vec<IdleEffect>,
    last_tick: Option<Ms>,
}

impl DeviceIdleCore {
    pub fn new(cfg: IdleConfig) -> Self {
        DeviceIdleCore { cfg, system_whitelist: BTreeSet::new(), system_except_idle: BTreeSet::new(), removed_system: BTreeSet::new(), user_whitelist: BTreeSet::new(), temp: BTreeMap::new(), app_ids: BTreeMap::new(), effects: Vec::new(), last_tick: None }
    }
    pub fn take_effects(&mut self) -> Vec<IdleEffect> {
        std::mem::take(&mut self.effects)
    }
    /// Seed the system lists (`allow-in-power-save` / `allow-in-power-save-except-idle` of sysconfig).
    pub fn seed_system(&mut self, h: &dyn IdleHost, full: &[&str], except_idle: &[&str]) {
        for p in full {
            self.system_whitelist.insert(p.to_string());
            if let Some(id) = h.package_app_id(p, 0) {
                self.app_ids.insert(p.to_string(), id);
            }
        }
        for p in except_idle {
            self.system_except_idle.insert(p.to_string());
            if let Some(id) = h.package_app_id(p, 0) {
                self.app_ids.insert(p.to_string(), id);
            }
        }
        self.publish();
    }

    fn app_id_of(&self, h: &dyn IdleHost, p: &str) -> Option<i32> {
        h.package_app_id(p, 0).or_else(|| self.app_ids.get(p).copied())
    }
    fn effective_system(&self) -> BTreeSet<&String> {
        self.system_whitelist.iter().filter(|p| !self.removed_system.contains(*p)).collect()
    }
    fn ids(&self, h: &dyn IdleHost, names: impl Iterator<Item = String>) -> Vec<i32> {
        let mut v: Vec<i32> = names.filter_map(|n| self.app_id_of(h, &n)).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
    fn publish(&mut self) {
        self.effects.push(IdleEffect::Broadcast { action: "android.os.action.POWER_SAVE_WHITELIST_CHANGED".into() });
    }
    fn emit_ids(&mut self, h: &dyn IdleHost) {
        let app_ids = self.app_id_whitelist(h);
        self.effects.push(IdleEffect::WhitelistChanged { app_ids });
        self.publish();
    }

    // ---- IDeviceIdleController ----------------------------------------------------------------

    pub fn add_power_save_whitelist_apps(&mut self, h: &dyn IdleHost, c: Caller, packages: &[&str]) -> JResult<i32> {
        h.enforce(c, perm::DEVICE_POWER, "addPowerSaveWhitelistApps")?;
        let mut added = 0;
        for p in packages {
            if h.package_app_id(p, 0).is_none() {
                continue; // NameNotFoundException => skipped
            }
            if self.system_except_idle.contains(*p) || self.system_whitelist.contains(*p) && !self.removed_system.contains(*p) {
                // already on a system list: counts as added (it is whitelisted)
                added += 1;
                continue;
            }
            self.app_ids.insert(p.to_string(), h.package_app_id(p, 0).unwrap());
            if self.user_whitelist.insert(p.to_string()) {
                self.effects.push(IdleEffect::Persist);
            }
            added += 1;
        }
        self.emit_ids(h);
        Ok(added)
    }
    pub fn add_power_save_whitelist_app(&mut self, h: &dyn IdleHost, c: Caller, name: &str) -> JResult<()> {
        self.add_power_save_whitelist_apps(h, c, &[name]).map(|_| ())
    }
    /// `removePowerSaveWhitelistApp(name)`: UnsupportedOperationException for system apps.
    pub fn remove_power_save_whitelist_app(&mut self, h: &dyn IdleHost, c: Caller, name: &str) -> JResult<()> {
        h.enforce(c, perm::DEVICE_POWER, "removePowerSaveWhitelistApp")?;
        if self.user_whitelist.remove(name) {
            self.effects.push(IdleEffect::Persist);
            self.emit_ids(h);
            return Ok(());
        }
        if self.system_except_idle.contains(name) {
            return Err(Exception::unsupported("Cannot remove system whitelisted app"));
        }
        Ok(())
    }
    pub fn remove_system_power_whitelist_app(&mut self, h: &dyn IdleHost, c: Caller, name: &str) -> JResult<()> {
        h.enforce(c, perm::DEVICE_POWER, "removeSystemPowerWhitelistApp")?;
        if self.system_whitelist.contains(name) && self.removed_system.insert(name.to_string()) {
            self.effects.push(IdleEffect::Persist);
            self.emit_ids(h);
        }
        Ok(())
    }
    pub fn restore_system_power_whitelist_app(&mut self, h: &dyn IdleHost, c: Caller, name: &str) -> JResult<()> {
        h.enforce(c, perm::DEVICE_POWER, "restoreSystemPowerWhitelistApp")?;
        if self.removed_system.remove(name) {
            self.effects.push(IdleEffect::Persist);
            self.emit_ids(h);
        }
        Ok(())
    }
    fn filter(&self, h: &dyn IdleHost, c: Caller, names: Vec<String>) -> Vec<String> {
        names.into_iter().filter(|n| !h.filter_app_access(n, c.uid, c.user_id())).collect()
    }
    pub fn get_removed_system_power_whitelist_apps(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        self.filter(h, c, self.removed_system.iter().cloned().collect())
    }
    pub fn get_system_power_whitelist_except_idle(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        self.filter(h, c, self.system_except_idle.iter().cloned().collect())
    }
    pub fn get_system_power_whitelist(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        self.filter(h, c, self.effective_system().into_iter().cloned().collect())
    }
    pub fn get_user_power_whitelist(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        self.filter(h, c, self.user_whitelist.iter().cloned().collect())
    }
    pub fn get_full_power_whitelist_except_idle(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        let mut s: BTreeSet<String> = self.system_except_idle.clone();
        s.extend(self.effective_system().into_iter().cloned());
        s.extend(self.user_whitelist.iter().cloned());
        self.filter(h, c, s.into_iter().collect())
    }
    pub fn get_full_power_whitelist(&self, h: &dyn IdleHost, c: Caller) -> Vec<String> {
        let mut s: BTreeSet<String> = self.effective_system().into_iter().cloned().collect();
        s.extend(self.user_whitelist.iter().cloned());
        self.filter(h, c, s.into_iter().collect())
    }
    /// `getAppIdWhitelistExceptIdle()` (apps that stay allowed even in light idle)
    pub fn app_id_whitelist_except_idle(&self, h: &dyn IdleHost) -> Vec<i32> {
        self.ids(h, self.system_except_idle.iter().cloned().chain(self.system_whitelist.iter().filter(|p| !self.removed_system.contains(*p)).cloned()).chain(self.user_whitelist.iter().cloned()))
    }
    /// `getAppIdWhitelist()` (full)
    pub fn app_id_whitelist(&self, h: &dyn IdleHost) -> Vec<i32> {
        self.ids(h, self.system_whitelist.iter().filter(|p| !self.removed_system.contains(*p)).cloned().chain(self.user_whitelist.iter().cloned()))
    }
    pub fn app_id_user_whitelist(&self, h: &dyn IdleHost) -> Vec<i32> {
        self.ids(h, self.user_whitelist.iter().cloned())
    }
    pub fn app_id_temp_whitelist(&self) -> Vec<i32> {
        self.temp.keys().copied().collect()
    }
    /// `isPowerSaveWhitelistExceptIdleApp(name)`: also true for the full lists
    pub fn is_power_save_whitelist_except_idle_app(&self, h: &dyn IdleHost, c: Caller, name: &str) -> bool {
        if h.filter_app_access(name, c.uid, c.user_id()) {
            return false;
        }
        self.system_except_idle.contains(name) || self.is_whitelist_app_internal(name)
    }
    /// `isPowerSaveWhitelistApp(name)`: full system list (minus removed) or the user list
    /// -- this is what `PowerManager.isIgnoringBatteryOptimizations(pkg)` calls.
    pub fn is_power_save_whitelist_app(&self, h: &dyn IdleHost, c: Caller, name: &str) -> bool {
        if h.filter_app_access(name, c.uid, c.user_id()) {
            return false;
        }
        self.is_whitelist_app_internal(name)
    }
    fn is_whitelist_app_internal(&self, name: &str) -> bool {
        (self.system_whitelist.contains(name) && !self.removed_system.contains(name)) || self.user_whitelist.contains(name)
    }

    /// `addPowerSaveTempWhitelistApp(name, duration, userId, reasonCode, reason)`:
    /// CHANGE_DEVICE_IDLE_TEMP_WHITELIST; duration is capped at `MAX_TEMP_APP_ALLOWLIST_DURATION_MS`.
    pub fn add_power_save_temp_whitelist_app(&mut self, h: &dyn IdleHost, c: Caller, now: Ms, name: &str, duration: Ms, user_id: i32) -> JResult<()> {
        if !h.has_permission(c.uid, c.pid, "android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST") {
            return Err(Exception::security("No permission to change device idle whitelist"));
        }
        if user_id != c.user_id() && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Err(Exception::security("Permission Denial: addPowerSaveTempWhitelistApp requires INTERACT_ACROSS_USERS"));
        }
        let Some(app) = h.package_app_id(name, user_id) else { return Ok(()) };
        let d = duration.min(self.cfg.max_temp);
        let appid = uh::get_app_id(uh::get_uid(user_id, app));
        let until = now + d;
        let e = self.temp.entry(appid).or_insert(0);
        if *e < until {
            *e = until;
        }
        self.effects.push(IdleEffect::TempWhitelistChanged { app_ids: self.temp.keys().copied().collect() });
        self.sync_tick();
        Ok(())
    }
    /// `addPowerSaveTempWhitelistAppForMms`: returns the duration used
    pub fn add_power_save_temp_whitelist_app_for_mms(&mut self, h: &dyn IdleHost, c: Caller, now: Ms, name: &str, user_id: i32) -> JResult<Ms> {
        let d = self.cfg.mms_temp;
        self.add_power_save_temp_whitelist_app(h, c, now, name, d, user_id)?;
        Ok(d)
    }
    pub fn add_power_save_temp_whitelist_app_for_sms(&mut self, h: &dyn IdleHost, c: Caller, now: Ms, name: &str, user_id: i32) -> JResult<Ms> {
        let d = self.cfg.sms_temp;
        self.add_power_save_temp_whitelist_app(h, c, now, name, d, user_id)?;
        Ok(d)
    }
    /// `whitelistAppTemporarily`: at least 10 s, half of the max
    pub fn whitelist_app_temporarily(&mut self, h: &dyn IdleHost, c: Caller, now: Ms, name: &str, user_id: i32) -> JResult<Ms> {
        let d = (self.cfg.max_temp / 2).max(10_000);
        self.add_power_save_temp_whitelist_app(h, c, now, name, d, user_id)?;
        Ok(d)
    }
    /// `exitIdle(reason)`: DEVICE_POWER; nothing to do (we never idle)
    pub fn exit_idle(&mut self, h: &dyn IdleHost, c: Caller, _reason: &str) -> JResult<()> {
        h.enforce(c, perm::DEVICE_POWER, "exitIdle")
    }
    fn sync_tick(&mut self) {
        let next = self.temp.values().copied().min();
        if next != self.last_tick {
            self.last_tick = next;
            self.effects.push(IdleEffect::ScheduleTick { at: next });
        }
    }
    /// Expire temporary allowlist entries.
    pub fn tick(&mut self, now: Ms) {
        let n = self.temp.len();
        self.temp.retain(|_, until| *until > now);
        if n != self.temp.len() {
            self.effects.push(IdleEffect::TempWhitelistChanged { app_ids: self.temp.keys().copied().collect() });
        }
        self.sync_tick();
    }
    /// App uninstalled: drop from the user lists.
    pub fn package_removed(&mut self, h: &dyn IdleHost, package: &str) {
        if self.user_whitelist.remove(package) {
            self.effects.push(IdleEffect::Persist);
            self.emit_ids(h);
        }
    }
}

// ---- status bar -------------------------------------------------------------------------------------

/// What the Rubisco shell has to do for `IStatusBarService`.
#[derive(Debug, Clone, PartialEq)]
pub enum StatusBarEffect {
    CollapsePanels,
    ExpandNotificationsPanel,
    ExpandSettingsPanel { sub_panel: Option<String> },
    TogglePanel,
    ToggleNotificationsPanel,
    ToggleQuickSettingsPanel,
    /// `disable(what, token, pkg)` / `disable2`: the effective flag set changed
    DisableFlagsChanged { disable1: i32, disable2: i32 },
    /// `setIcon(slot, ...)` / `removeIcon(slot)`
    SetIcon { slot: String, visible: bool },
    /// `setSystemUiVisibility`/`setNavigationBarColor...`: forwarded opaque names
    Forward { method: String },
}

#[derive(Debug, Default)]
pub struct StatusBarCore {
    disable1: BTreeMap<u64, (i32, String)>,
    disable2: BTreeMap<u64, (i32, String)>,
    effects: Vec<StatusBarEffect>,
    visible_icons: BTreeMap<String, bool>,
}

impl StatusBarCore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn take_effects(&mut self) -> Vec<StatusBarEffect> {
        std::mem::take(&mut self.effects)
    }
    fn expand_perm(h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        h.enforce(c, perm::EXPAND_STATUS_BAR, "StatusBarManagerService")
    }
    fn status_bar_perm(h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        h.enforce(c, perm::STATUS_BAR, "StatusBarManagerService")
    }
    /// `collapsePanels()`: EXPAND_STATUS_BAR
    pub fn collapse_panels(&mut self, h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        Self::expand_perm(h, c)?;
        self.effects.push(StatusBarEffect::CollapsePanels);
        Ok(())
    }
    pub fn expand_notifications_panel(&mut self, h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        Self::expand_perm(h, c)?;
        self.effects.push(StatusBarEffect::ExpandNotificationsPanel);
        Ok(())
    }
    pub fn expand_settings_panel(&mut self, h: &dyn PermissionHost, c: Caller, sub_panel: Option<&str>) -> JResult<()> {
        Self::expand_perm(h, c)?;
        self.effects.push(StatusBarEffect::ExpandSettingsPanel { sub_panel: sub_panel.map(str::to_string) });
        Ok(())
    }
    pub fn toggle_panel(&mut self, h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        Self::expand_perm(h, c)?;
        self.effects.push(StatusBarEffect::TogglePanel);
        Ok(())
    }
    pub fn toggle_notifications_panel(&mut self, h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        Self::status_bar_perm(h, c)?;
        self.effects.push(StatusBarEffect::ToggleNotificationsPanel);
        Ok(())
    }
    pub fn toggle_quick_settings_panel(&mut self, h: &dyn PermissionHost, c: Caller) -> JResult<()> {
        Self::status_bar_perm(h, c)?;
        self.effects.push(StatusBarEffect::ToggleQuickSettingsPanel);
        Ok(())
    }
    fn combined(map: &BTreeMap<u64, (i32, String)>) -> i32 {
        map.values().fold(0, |a, (w, _)| a | *w)
    }
    /// `disable(what, token, pkg)`: STATUS_BAR; a zero `what` clears the token's flags.
    pub fn disable(&mut self, h: &dyn PermissionHost, c: Caller, what: i32, token: u64, pkg: &str) -> JResult<()> {
        Self::status_bar_perm(h, c)?;
        if what == 0 {
            self.disable1.remove(&token);
        } else {
            self.disable1.insert(token, (what, pkg.to_string()));
        }
        self.effects.push(StatusBarEffect::DisableFlagsChanged { disable1: Self::combined(&self.disable1), disable2: Self::combined(&self.disable2) });
        Ok(())
    }
    pub fn disable2(&mut self, h: &dyn PermissionHost, c: Caller, what: i32, token: u64, pkg: &str) -> JResult<()> {
        Self::status_bar_perm(h, c)?;
        if what == 0 {
            self.disable2.remove(&token);
        } else {
            self.disable2.insert(token, (what, pkg.to_string()));
        }
        self.effects.push(StatusBarEffect::DisableFlagsChanged { disable1: Self::combined(&self.disable1), disable2: Self::combined(&self.disable2) });
        Ok(())
    }
    /// The disabling binder died.
    pub fn token_died(&mut self, token: u64) {
        let a = self.disable1.remove(&token).is_some();
        let b = self.disable2.remove(&token).is_some();
        if a || b {
            self.effects.push(StatusBarEffect::DisableFlagsChanged { disable1: Self::combined(&self.disable1), disable2: Self::combined(&self.disable2) });
        }
    }
    pub fn gather_disable_actions(&self) -> (i32, i32) {
        (Self::combined(&self.disable1), Self::combined(&self.disable2))
    }
    pub fn set_icon_visibility(&mut self, h: &dyn PermissionHost, c: Caller, slot: &str, visible: bool) -> JResult<()> {
        Self::status_bar_perm(h, c)?;
        if self.visible_icons.insert(slot.to_string(), visible) != Some(visible) {
            self.effects.push(StatusBarEffect::SetIcon { slot: slot.to_string(), visible });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;

    struct H {
        perms: BTreeSet<&'static str>,
    }
    impl PermissionHost for H {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool {
            self.perms.contains(p)
        }
    }
    impl IdleHost for H {
        fn package_app_id(&self, package: &str, _: i32) -> Option<i32> {
            match package {
                "com.app" => Some(10_100),
                "com.other" => Some(10_101),
                "com.sys" => Some(1_100),
                "com.sys2" => Some(1_101),
                _ => None,
            }
        }
        fn filter_app_access(&self, package: &str, _: i32, _: i32) -> bool {
            package == "com.hidden"
        }
    }
    fn h(perms: &[&'static str]) -> H {
        H { perms: perms.iter().copied().collect() }
    }
    const APP: Caller = Caller::new(10_100, 1);
    const SYS: Caller = Caller::new(1000, 1);

    fn core() -> DeviceIdleCore {
        let mut c = DeviceIdleCore::new(IdleConfig::default());
        c.seed_system(&h(&[]), &["com.sys"], &["com.sys2"]);
        c.take_effects();
        c
    }

    #[test]
    fn nothing_is_ignoring_optimizations_by_default() {
        let c = DeviceIdleCore::new(IdleConfig::default());
        assert!(!c.is_power_save_whitelist_app(&h(&[]), APP, "com.app"));
        assert!(c.get_user_power_whitelist(&h(&[]), APP).is_empty());
        assert!(c.app_id_temp_whitelist().is_empty());
    }

    #[test]
    fn add_and_remove_user_whitelist() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        assert!(c.add_power_save_whitelist_app(&h(&[]), APP, "com.app").is_err());
        c.add_power_save_whitelist_app(&hh, SYS, "com.app").unwrap();
        assert!(c.is_power_save_whitelist_app(&hh, APP, "com.app"));
        assert!(c.is_power_save_whitelist_except_idle_app(&hh, APP, "com.app"));
        assert_eq!(c.get_user_power_whitelist(&hh, APP), vec!["com.app".to_string()]);
        assert_eq!(c.app_id_user_whitelist(&hh), vec![10_100]);
        let fx = c.take_effects();
        assert!(fx.contains(&IdleEffect::Persist));
        assert!(fx.contains(&IdleEffect::WhitelistChanged { app_ids: vec![1_100, 10_100] }));
        c.remove_power_save_whitelist_app(&hh, SYS, "com.app").unwrap();
        assert!(!c.is_power_save_whitelist_app(&hh, APP, "com.app"));
        assert!(c.remove_power_save_whitelist_app(&h(&[]), APP, "com.app").is_err());
    }

    #[test]
    fn adding_several_counts_known_packages_only() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        assert_eq!(c.add_power_save_whitelist_apps(&hh, SYS, &["com.app", "nope", "com.other"]), Ok(2));
    }

    #[test]
    fn system_except_idle_cannot_be_removed() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        let e = c.remove_power_save_whitelist_app(&hh, SYS, "com.sys2").unwrap_err();
        assert_eq!(e.kind, ExceptionKind::UnsupportedOperation);
        assert_eq!(e.message, "Cannot remove system whitelisted app");
        assert!(c.is_power_save_whitelist_except_idle_app(&hh, APP, "com.sys2"));
        assert!(!c.is_power_save_whitelist_app(&hh, APP, "com.sys2")); // except-idle apps are not "ignoring optimizations"
    }

    #[test]
    fn system_whitelist_remove_and_restore() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        assert!(c.is_power_save_whitelist_app(&hh, APP, "com.sys"));
        c.remove_system_power_whitelist_app(&hh, SYS, "com.sys").unwrap();
        assert!(!c.is_power_save_whitelist_app(&hh, APP, "com.sys"));
        assert_eq!(c.get_removed_system_power_whitelist_apps(&hh, APP), vec!["com.sys".to_string()]);
        assert!(c.get_system_power_whitelist(&hh, APP).is_empty());
        c.restore_system_power_whitelist_app(&hh, SYS, "com.sys").unwrap();
        assert!(c.is_power_save_whitelist_app(&hh, APP, "com.sys"));
        assert!(c.remove_system_power_whitelist_app(&h(&[]), APP, "com.sys").is_err());
        assert!(c.restore_system_power_whitelist_app(&h(&[]), APP, "com.sys").is_err());
    }

    #[test]
    fn full_lists() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        c.add_power_save_whitelist_app(&hh, SYS, "com.app").unwrap();
        assert_eq!(c.get_full_power_whitelist(&hh, APP), vec!["com.app".to_string(), "com.sys".to_string()]);
        assert_eq!(c.get_full_power_whitelist_except_idle(&hh, APP), vec!["com.app".to_string(), "com.sys".to_string(), "com.sys2".to_string()]);
        assert_eq!(c.get_system_power_whitelist_except_idle(&hh, APP), vec!["com.sys2".to_string()]);
        assert_eq!(c.app_id_whitelist(&hh), vec![1_100, 10_100]);
        assert_eq!(c.app_id_whitelist_except_idle(&hh), vec![1_100, 1_101, 10_100]);
    }

    #[test]
    fn hidden_packages_are_filtered() {
        let c = core();
        assert!(!c.is_power_save_whitelist_app(&h(&[]), APP, "com.hidden"));
        let mut c2 = DeviceIdleCore::new(IdleConfig::default());
        c2.seed_system(&h(&[]), &["com.hidden"], &[]);
        assert!(c2.get_system_power_whitelist(&h(&[]), APP).is_empty());
    }

    #[test]
    fn temp_whitelist_expires() {
        let mut c = core();
        let hh = h(&["android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST"]);
        assert!(c.add_power_save_temp_whitelist_app(&h(&[]), APP, 0, "com.app", 1000, 0).is_err());
        c.add_power_save_temp_whitelist_app(&hh, APP, 1_000, "com.app", 30_000, 0).unwrap();
        assert_eq!(c.app_id_temp_whitelist(), vec![10_100]);
        let fx = c.take_effects();
        assert!(fx.contains(&IdleEffect::TempWhitelistChanged { app_ids: vec![10_100] }));
        assert!(fx.contains(&IdleEffect::ScheduleTick { at: Some(31_000) }));
        c.tick(30_999);
        assert_eq!(c.app_id_temp_whitelist(), vec![10_100]);
        c.tick(31_000);
        assert!(c.app_id_temp_whitelist().is_empty());
        assert!(c.take_effects().contains(&IdleEffect::TempWhitelistChanged { app_ids: vec![] }));
    }

    #[test]
    fn temp_whitelist_duration_cap_and_fixed_durations() {
        let mut c = core();
        let hh = h(&["android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST"]);
        c.add_power_save_temp_whitelist_app(&hh, APP, 0, "com.app", 10 * 60 * 1000, 0).unwrap();
        c.tick(5 * 60 * 1000 - 1);
        assert!(!c.app_id_temp_whitelist().is_empty());
        c.tick(5 * 60 * 1000);
        assert!(c.app_id_temp_whitelist().is_empty());
        assert_eq!(c.add_power_save_temp_whitelist_app_for_mms(&hh, APP, 0, "com.app", 0), Ok(60_000));
        assert_eq!(c.add_power_save_temp_whitelist_app_for_sms(&hh, APP, 0, "com.app", 0), Ok(20_000));
        assert_eq!(c.whitelist_app_temporarily(&hh, APP, 0, "com.app", 0), Ok(150_000));
        // unknown package: no-op
        c.add_power_save_temp_whitelist_app(&hh, APP, 0, "nope", 1_000, 0).unwrap();
        // other user needs INTERACT_ACROSS_USERS
        assert!(c.add_power_save_temp_whitelist_app(&hh, APP, 0, "com.app", 1_000, 10).is_err());
    }

    #[test]
    fn exit_idle_needs_device_power() {
        let mut c = core();
        assert!(c.exit_idle(&h(&[]), APP, "x").is_err());
        assert!(c.exit_idle(&h(&[perm::DEVICE_POWER]), SYS, "x").is_ok());
    }

    #[test]
    fn package_removed_drops_user_entry() {
        let mut c = core();
        let hh = h(&[perm::DEVICE_POWER]);
        c.add_power_save_whitelist_app(&hh, SYS, "com.app").unwrap();
        c.package_removed(&hh, "com.app");
        assert!(!c.is_power_save_whitelist_app(&hh, APP, "com.app"));
    }

    // ---- status bar ---------------------------------------------------------------------------------

    #[test]
    fn collapse_and_expand_need_expand_status_bar() {
        let mut s = StatusBarCore::new();
        assert!(s.collapse_panels(&h(&[]), APP).is_err());
        let hh = h(&[perm::EXPAND_STATUS_BAR]);
        s.collapse_panels(&hh, APP).unwrap();
        s.expand_notifications_panel(&hh, APP).unwrap();
        s.expand_settings_panel(&hh, APP, Some("wifi")).unwrap();
        s.toggle_panel(&hh, APP).unwrap();
        assert_eq!(s.take_effects(), vec![
            StatusBarEffect::CollapsePanels,
            StatusBarEffect::ExpandNotificationsPanel,
            StatusBarEffect::ExpandSettingsPanel { sub_panel: Some("wifi".into()) },
            StatusBarEffect::TogglePanel,
        ]);
    }

    #[test]
    fn disable_flags_combine_per_token_and_clear() {
        let mut s = StatusBarCore::new();
        let hh = h(&[perm::STATUS_BAR]);
        assert!(s.disable(&h(&[]), APP, 1, 1, "p").is_err());
        s.disable(&hh, SYS, 0x10000, 1, "a").unwrap();
        s.disable(&hh, SYS, 0x20000, 2, "b").unwrap();
        assert_eq!(s.gather_disable_actions(), (0x30000, 0));
        s.disable2(&hh, SYS, 4, 3, "c").unwrap();
        assert_eq!(s.gather_disable_actions(), (0x30000, 4));
        s.disable(&hh, SYS, 0, 1, "a").unwrap();
        assert_eq!(s.gather_disable_actions(), (0x20000, 4));
        s.take_effects();
        s.token_died(2);
        assert_eq!(s.take_effects(), vec![StatusBarEffect::DisableFlagsChanged { disable1: 0, disable2: 4 }]);
        s.token_died(99);
        assert!(s.take_effects().is_empty());
    }

    #[test]
    fn toggle_and_icon_need_status_bar_permission() {
        let mut s = StatusBarCore::new();
        assert!(s.toggle_notifications_panel(&h(&[perm::EXPAND_STATUS_BAR]), APP).is_err());
        let hh = h(&[perm::STATUS_BAR]);
        s.toggle_notifications_panel(&hh, SYS).unwrap();
        s.toggle_quick_settings_panel(&hh, SYS).unwrap();
        s.set_icon_visibility(&hh, SYS, "volume", true).unwrap();
        s.set_icon_visibility(&hh, SYS, "volume", true).unwrap();
        assert_eq!(s.take_effects().len(), 3);
    }
}
