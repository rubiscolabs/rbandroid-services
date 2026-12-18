//! `uimode`: `UiModeManagerService` (night mode, car/desk/TV = normal only) + `LocaleManagerService`
//! (per-app locales).
//!
//! Reference: `services/core/java/com/android/server/UiModeManagerService.java`
//! (`mService.setNightMode`, `setNightModeInternal`, `getNightMode`, `updateConfigurationLocked`,
//! `computeCustomNightMode`, `setNightModeActivatedForModeInternal`, projection), `IUiModeManager.aidl`,
//! `services/core/java/com/android/server/locales/LocaleManagerService.java`, `ILocaleManager.aidl`.
//!
//! Shipped aconfig (tools/android/aconfig.py): `android.view.accessibility.force_invert_color` = true, so
//! `getForceInvertState` is DARK while night mode is active AND
//! `Settings.Secure.ACCESSIBILITY_FORCE_INVERT_COLOR_ENABLED` is 1 (see `set_force_invert_enabled`).
//!
//! Night mode resolution: `YES`/`NO` are applied at once; `AUTO` follows the Host's twilight
//! input and, like Android, is applied only when the screen is off (unless `apply_immediately`
//! holds: car mode, non-interactive, bedtime custom type); `CUSTOM` follows the schedule
//! (host feeds the local time of day) or bedtime requests.

use crate::common::{perm, userhandle as uh, Caller, Exception, JResult, PermissionHost};
use std::collections::BTreeMap;

pub const MODE_NIGHT_AUTO: i32 = 0;
pub const MODE_NIGHT_NO: i32 = 1;
pub const MODE_NIGHT_YES: i32 = 2;
pub const MODE_NIGHT_CUSTOM: i32 = 3;
pub const MODE_NIGHT_CUSTOM_TYPE_UNKNOWN: i32 = -1;
pub const MODE_NIGHT_CUSTOM_TYPE_SCHEDULE: i32 = 0;
pub const MODE_NIGHT_CUSTOM_TYPE_BEDTIME: i32 = 1;
pub const MODE_ATTENTION_THEME_OVERLAY_OFF: i32 = 1000;
pub const MODE_ATTENTION_THEME_OVERLAY_NIGHT: i32 = 1001;
pub const MODE_ATTENTION_THEME_OVERLAY_DAY: i32 = 1002;
pub const FORCE_INVERT_TYPE_OFF: i32 = 0;
pub const FORCE_INVERT_TYPE_DARK: i32 = 1;
pub const FORCE_INVERT_PACKAGE_ALLOWED: i32 = 0;
pub const FORCE_INVERT_PACKAGE_ALWAYS_ENABLE: i32 = 1;
pub const FORCE_INVERT_PACKAGE_ALWAYS_DISABLE: i32 = 2;
pub const PROJECTION_TYPE_NONE: i32 = 0;
pub const PROJECTION_TYPE_AUTOMOTIVE: i32 = 1;

/// `Configuration.UI_MODE_*`
pub const UI_MODE_TYPE_NORMAL: i32 = 0x01;
pub const UI_MODE_NIGHT_NO: i32 = 0x10;
pub const UI_MODE_NIGHT_YES: i32 = 0x20;
pub const UI_MODE_NIGHT_MASK: i32 = 0x30;
pub const UI_MODE_TYPE_MASK: i32 = 0x0f;

pub const ACTION_ENTER_CAR_MODE: &str = "android.app.action.ENTER_CAR_MODE";
pub const ACTION_EXIT_CAR_MODE: &str = "android.app.action.EXIT_CAR_MODE";
pub const ACTION_ENTER_DESK_MODE: &str = "android.app.action.ENTER_DESK_MODE";
pub const ACTION_EXIT_DESK_MODE: &str = "android.app.action.EXIT_DESK_MODE";

const MICROS_PER_DAY: i64 = 24 * 3600 * 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum UiModeEffect {
    /// `ActivityTaskManager.updateConfiguration(uiMode)`: the global configuration's ui mode
    /// changed. `ui_mode` has `UI_MODE_TYPE_*` | `UI_MODE_NIGHT_*`.
    ConfigurationChanged { ui_mode: i32 },
    /// `Settings.Secure.UI_NIGHT_MODE` (+ custom type) must be written for the user.
    PersistNightMode { user_id: i32, mode: i32, custom_type: i32 },
    /// `Settings.Secure.DARK_THEME_CUSTOM_START_TIME / END_TIME` (microseconds of day)
    PersistCustomTime { user_id: i32, start_us: i64, end_us: i64 },
    /// `PackageConfigurationUpdater.setNightMode(config)` for the calling app (`setApplicationNightMode`).
    SetApplicationNightMode { uid: i32, user_id: i32, ui_mode_night: i32 },
    /// `IUiModeManagerCallback.notifyContrastChanged(contrast)`
    NotifyContrast { callback: u64, contrast: f32 },
    /// `IUiModeManagerCallback.notifyForceInvertStateChanged(state)`
    NotifyForceInvertState { callback: u64, state: i32 },
}

pub trait UiModeHost: PermissionHost {}
impl<T: PermissionHost> UiModeHost for T {}

#[derive(Debug, Clone)]
pub struct UiModeConfig {
    /// `config_defaultNightMode` (1 = NO)
    pub default_night_mode: i32,
    /// `Settings.Secure.CONTRAST_LEVEL` default
    pub contrast: f32,
    pub night_mode_locked: bool,
    pub ui_mode_locked: bool,
}
impl Default for UiModeConfig {
    fn default() -> Self {
        UiModeConfig { default_night_mode: MODE_NIGHT_NO, contrast: 0.0, night_mode_locked: false, ui_mode_locked: false }
    }
}

pub struct UiModeCore {
    cfg: UiModeConfig,
    night_mode: i32,
    custom_type: i32,
    computed_night: bool,
    attention_overlay: i32,
    custom_start_us: i64,
    custom_end_us: i64,
    twilight_night: Option<bool>,
    bedtime_night: bool,
    time_of_day_us: i64,
    interactive: bool,
    pending_apply: bool,
    ui_mode: i32,
    callbacks: Vec<u64>,
    force_invert_enabled: bool,
    force_invert_state: i32,
    force_invert_overrides: BTreeMap<String, i32>,
    projections: BTreeMap<i32, Vec<String>>,
    effects: Vec<UiModeEffect>,
}

impl UiModeCore {
    pub fn new(cfg: UiModeConfig) -> Self {
        let mode = cfg.default_night_mode;
        let mut c = UiModeCore {
            cfg,
            night_mode: mode,
            custom_type: MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
            computed_night: false,
            attention_overlay: MODE_ATTENTION_THEME_OVERLAY_OFF,
            custom_start_us: 22 * 3600 * 1_000_000,
            custom_end_us: 6 * 3600 * 1_000_000,
            twilight_night: None,
            bedtime_night: false,
            time_of_day_us: 12 * 3600 * 1_000_000,
            interactive: true,
            pending_apply: false,
            ui_mode: UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO,
            callbacks: Vec::new(),
            force_invert_enabled: false,
            force_invert_state: FORCE_INVERT_TYPE_OFF,
            force_invert_overrides: BTreeMap::new(),
            projections: BTreeMap::new(),
            effects: Vec::new(),
        };
        c.update_locked(true);
        c.effects.clear();
        c
    }
    pub fn take_effects(&mut self) -> Vec<UiModeEffect> {
        std::mem::take(&mut self.effects)
    }

    /// Load the persisted settings at boot / user switch (`readPersistedSetting`).
    pub fn load_settings(&mut self, mode: i32, custom_type: i32, start_us: i64, end_us: i64) {
        self.night_mode = mode;
        self.custom_type = custom_type;
        self.custom_start_us = start_us;
        self.custom_end_us = end_us;
        self.update_locked(true);
    }

    /// Sends the current ui mode to the configuration again (`ConfigurationChanged` effect), also when it did not change: a host that
    /// starts following its own setting once the services are up needs the global configuration to be put right even where the
    /// persisted night mode already is the one it asks for.
    pub fn resend_configuration(&mut self) {
        self.update_locked(true);
    }

    /// The effective ui mode configuration value.
    pub fn ui_mode(&self) -> i32 {
        self.ui_mode
    }
    /// `isNightModeActive()` (client reads the configuration; same value).
    pub fn is_night_mode_active(&self) -> bool {
        self.computed_night
    }

    fn apply_immediately(&self) -> bool {
        !self.interactive || self.custom_type == MODE_NIGHT_CUSTOM_TYPE_BEDTIME
    }

    /// `computeCustomNightMode`: `isTimeBetween(now, start, end)` (wraps midnight)
    fn compute_custom(&self) -> bool {
        let (s, e, n) = (self.custom_start_us, self.custom_end_us, self.time_of_day_us);
        if s < e {
            n >= s && n < e
        } else {
            n >= s || n < e
        }
    }

    /// `updateLocked` / `updateConfigurationLocked` + `sendConfigurationLocked`.
    fn update_locked(&mut self, force_send: bool) {
        let night = match self.night_mode {
            MODE_NIGHT_YES => true,
            MODE_NIGHT_NO => false,
            MODE_NIGHT_AUTO => self.twilight_night.unwrap_or(self.computed_night),
            MODE_NIGHT_CUSTOM => {
                if self.custom_type == MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
                    self.bedtime_night
                } else {
                    self.compute_custom()
                }
            }
            _ => false,
        };
        self.computed_night = night;
        let ui = UI_MODE_TYPE_NORMAL | if night { UI_MODE_NIGHT_YES } else { UI_MODE_NIGHT_NO };
        if ui != self.ui_mode || force_send {
            self.ui_mode = ui;
            self.effects.push(UiModeEffect::ConfigurationChanged { ui_mode: ui });
        }
        self.pending_apply = false;
        self.refresh_force_invert();
    }

    fn refresh_force_invert(&mut self) {
        let st = if self.computed_night && self.force_invert_enabled { FORCE_INVERT_TYPE_DARK } else { FORCE_INVERT_TYPE_OFF };
        if st != self.force_invert_state {
            self.force_invert_state = st;
            for cb in &self.callbacks {
                self.effects.push(UiModeEffect::NotifyForceInvertState { callback: *cb, state: st });
            }
        }
    }

    /// `Settings.Secure.ACCESSIBILITY_FORCE_INVERT_COLOR_ENABLED` changed.
    pub fn set_force_invert_enabled(&mut self, enabled: bool) {
        self.force_invert_enabled = enabled;
        self.refresh_force_invert();
    }
    /// per-package override (`ForceInvertOverrideState`): ALLOWED / ALWAYS_ENABLE / ALWAYS_DISABLE
    pub fn set_force_invert_package_override(&mut self, package: &str, state: i32) {
        if state == FORCE_INVERT_PACKAGE_ALLOWED {
            self.force_invert_overrides.remove(package);
        } else {
            self.force_invert_overrides.insert(package.to_string(), state);
        }
    }
    /// `getForceInvertOverrideState(userId, package)`
    pub fn get_force_invert_override_state(&self, _user_id: i32, package: &str) -> i32 {
        self.force_invert_overrides.get(package).copied().unwrap_or(FORCE_INVERT_PACKAGE_ALLOWED)
    }

    // ---- IUiModeManager -------------------------------------------------------------------------

    /// `getCurrentModeType(displayId)`: always `UI_MODE_TYPE_NORMAL`
    pub fn get_current_mode_type(&self, _display_id: i32) -> i32 {
        self.ui_mode & UI_MODE_TYPE_MASK
    }
    /// `getNightMode(displayId)`
    pub fn get_night_mode(&self, _display_id: i32) -> i32 {
        self.night_mode
    }
    pub fn is_night_mode_locked(&self) -> bool {
        self.cfg.night_mode_locked
    }
    pub fn is_ui_mode_locked(&self) -> bool {
        self.cfg.ui_mode_locked
    }

    /// `setNightMode(mode)`: IAE for an unknown mode; ignored (logged) when locked w/o permission.
    pub fn set_night_mode(&mut self, h: &dyn PermissionHost, c: Caller, mode: i32) -> JResult<()> {
        let custom = if mode == MODE_NIGHT_CUSTOM { MODE_NIGHT_CUSTOM_TYPE_SCHEDULE } else { MODE_NIGHT_CUSTOM_TYPE_UNKNOWN };
        self.set_night_mode_internal(h, c, mode, custom)
    }
    /// `setNightModeCustomType(type)`: MODIFY_DAY_NIGHT_MODE
    pub fn set_night_mode_custom_type(&mut self, h: &dyn PermissionHost, c: Caller, custom_type: i32) -> JResult<()> {
        h.enforce(c, perm::MODIFY_DAY_NIGHT_MODE, "setNightModeCustomType")?;
        self.set_night_mode_internal(h, c, MODE_NIGHT_CUSTOM, custom_type)
    }
    fn set_night_mode_internal(&mut self, h: &dyn PermissionHost, c: Caller, mode: i32, custom_type: i32) -> JResult<()> {
        if self.cfg.night_mode_locked && !h.has_permission(c.uid, c.pid, perm::MODIFY_DAY_NIGHT_MODE) {
            return Ok(());
        }
        match mode {
            MODE_NIGHT_NO | MODE_NIGHT_YES | MODE_NIGHT_AUTO => {}
            MODE_NIGHT_CUSTOM => {
                if custom_type != MODE_NIGHT_CUSTOM_TYPE_SCHEDULE && custom_type != MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
                    return Err(Exception::illegal_argument(format!("Can't set the custom type to {custom_type}")));
                }
            }
            _ => return Err(Exception::illegal_argument(format!("Unknown mode: {mode}"))),
        }
        let new_custom = if mode == MODE_NIGHT_CUSTOM { custom_type } else { MODE_NIGHT_CUSTOM_TYPE_UNKNOWN };
        if self.night_mode != mode || self.custom_type != new_custom {
            self.custom_type = new_custom;
            self.night_mode = mode;
            self.bedtime_night = false;
            self.effects.push(UiModeEffect::PersistNightMode { user_id: c.user_id(), mode, custom_type: new_custom });
            let auto = mode == MODE_NIGHT_AUTO || mode == MODE_NIGHT_CUSTOM;
            if !auto || self.apply_immediately() {
                self.update_locked(false);
            } else {
                // wait for the screen to turn off so the UI does not flip under the user
                self.pending_apply = true;
            }
        }
        Ok(())
    }
    pub fn get_night_mode_custom_type(&self, h: &dyn PermissionHost, c: Caller) -> JResult<i32> {
        h.enforce(c, perm::MODIFY_DAY_NIGHT_MODE, "getNightModeCustomType")?;
        Ok(self.custom_type)
    }
    /// `setApplicationNightMode(mode)`: per-app override (CUSTOM and AUTO mean "follow system").
    pub fn set_application_night_mode(&mut self, c: Caller, mode: i32) -> JResult<()> {
        let night = match mode {
            MODE_NIGHT_YES => 0x20,
            MODE_NIGHT_NO => 0x10,
            MODE_NIGHT_AUTO | MODE_NIGHT_CUSTOM => 0,
            _ => return Err(Exception::illegal_argument(format!("Unknown mode: {mode}"))),
        };
        self.effects.push(UiModeEffect::SetApplicationNightMode { uid: c.uid, user_id: c.user_id(), ui_mode_night: night });
        Ok(())
    }
    /// `setNightModeActivated(active)` (MODIFY_DAY_NIGHT_MODE): lets bedtime / UIs flip the
    /// computed state; returns false without the permission.
    pub fn set_night_mode_activated(&mut self, h: &dyn PermissionHost, c: Caller, active: bool) -> bool {
        if !h.has_permission(c.uid, c.pid, perm::MODIFY_DAY_NIGHT_MODE) {
            return false;
        }
        if self.night_mode == MODE_NIGHT_CUSTOM && self.custom_type == MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
            self.bedtime_night = active;
            self.update_locked(false);
            return true;
        }
        if self.night_mode == MODE_NIGHT_AUTO || self.night_mode == MODE_NIGHT_CUSTOM {
            // a manual override of the computed state until the next automatic change
            self.twilight_night = Some(active);
            self.update_locked(false);
            return true;
        }
        false
    }
    pub fn set_night_mode_activated_for_custom_mode(&mut self, h: &dyn PermissionHost, c: Caller, custom_type: i32, active: bool) -> bool {
        if !h.has_permission(c.uid, c.pid, perm::MODIFY_DAY_NIGHT_MODE) || self.night_mode != MODE_NIGHT_CUSTOM || self.custom_type != custom_type {
            return false;
        }
        self.set_night_mode_activated(h, c, active)
    }
    /// `getCustomNightModeStart()`: *microseconds* of day (`toNanoOfDay() / 1000`, a long-standing quirk).
    pub fn get_custom_night_mode_start(&self) -> i64 {
        self.custom_start_us
    }
    pub fn get_custom_night_mode_end(&self) -> i64 {
        self.custom_end_us
    }
    /// `setCustomNightModeStart(time)`: `time` in microseconds of day (see above)
    pub fn set_custom_night_mode_start(&mut self, h: &dyn PermissionHost, c: Caller, us: i64) {
        if self.cfg.night_mode_locked && !h.has_permission(c.uid, c.pid, perm::MODIFY_DAY_NIGHT_MODE) {
            return;
        }
        self.custom_start_us = us.rem_euclid(MICROS_PER_DAY);
        self.after_custom_time(c);
    }
    pub fn set_custom_night_mode_end(&mut self, h: &dyn PermissionHost, c: Caller, us: i64) {
        if self.cfg.night_mode_locked && !h.has_permission(c.uid, c.pid, perm::MODIFY_DAY_NIGHT_MODE) {
            return;
        }
        self.custom_end_us = us.rem_euclid(MICROS_PER_DAY);
        self.after_custom_time(c);
    }
    fn after_custom_time(&mut self, c: Caller) {
        self.effects.push(UiModeEffect::PersistCustomTime { user_id: c.user_id(), start_us: self.custom_start_us, end_us: self.custom_end_us });
        if self.night_mode == MODE_NIGHT_CUSTOM && self.custom_type == MODE_NIGHT_CUSTOM_TYPE_SCHEDULE {
            self.update_locked(false);
        }
    }
    pub fn get_attention_mode_theme_overlay(&self, h: &dyn PermissionHost, c: Caller) -> JResult<i32> {
        h.enforce(c, perm::MODIFY_DAY_NIGHT_MODE, "getAttentionModeThemeOverlay")?;
        Ok(self.attention_overlay)
    }
    pub fn set_attention_mode_theme_overlay(&mut self, h: &dyn PermissionHost, c: Caller, v: i32) -> JResult<()> {
        h.enforce(c, perm::MODIFY_DAY_NIGHT_MODE, "setAttentionModeThemeOverlay")?;
        self.attention_overlay = v;
        Ok(())
    }
    /// `enableCarMode` / `disableCarMode*`: Rubisco has no car mode, accepted and ignored.
    pub fn enable_car_mode(&mut self, _flags: i32, _priority: i32, _pkg: &str) {}
    pub fn disable_car_mode(&mut self, _flags: i32) {}
    /// `requestProjection(binder, type, pkg)`: PROJECTION_TYPE_NONE / unknown -> IAE; permission
    /// per type is the adapter's; automotive is exclusive.
    pub fn request_projection(&mut self, pkg: &str, projection_type: i32) -> JResult<bool> {
        if projection_type == PROJECTION_TYPE_NONE || projection_type & (projection_type - 1) != 0 {
            return Err(Exception::illegal_argument("Must specify exactly one projection type."));
        }
        let holders = self.projections.entry(projection_type).or_default();
        if holders.iter().any(|p| p == pkg) {
            return Ok(true);
        }
        if projection_type == PROJECTION_TYPE_AUTOMOTIVE && !holders.is_empty() {
            return Ok(false);
        }
        holders.push(pkg.to_string());
        Ok(true)
    }
    pub fn release_projection(&mut self, projection_type: i32, pkg: &str) -> bool {
        match self.projections.get_mut(&projection_type) {
            Some(h) => {
                let n = h.len();
                h.retain(|p| p != pkg);
                n != h.len()
            }
            None => false,
        }
    }
    pub fn get_projecting_packages(&self, projection_type: i32) -> Vec<String> {
        let mut out = Vec::new();
        for (t, h) in &self.projections {
            if projection_type & *t != 0 {
                out.extend(h.iter().cloned());
            }
        }
        out
    }
    pub fn get_active_projection_types(&self) -> i32 {
        self.projections.iter().filter(|(_, h)| !h.is_empty()).fold(0, |a, (t, _)| a | *t)
    }
    pub fn get_contrast(&self, _user_id: i32) -> f32 {
        self.cfg.contrast
    }
    pub fn set_contrast(&mut self, v: f32) {
        self.cfg.contrast = v;
        for cb in &self.callbacks {
            self.effects.push(UiModeEffect::NotifyContrast { callback: *cb, contrast: v });
        }
    }
    pub fn get_force_invert_state(&self, _user_id: i32) -> i32 {
        self.force_invert_state
    }
    pub fn add_callback(&mut self, callback: u64, _user_id: i32) {
        if !self.callbacks.contains(&callback) {
            self.callbacks.push(callback);
        }
    }
    pub fn remove_callback(&mut self, callback: u64, _user_id: i32) {
        self.callbacks.retain(|c| *c != callback);
    }

    // ---- host inputs ------------------------------------------------------------------------------------

    /// Twilight (sunrise/sunset) state; `None` = no data yet.
    pub fn set_twilight(&mut self, night: Option<bool>) {
        self.twilight_night = night;
        if self.night_mode == MODE_NIGHT_AUTO {
            if self.apply_immediately() {
                self.update_locked(false);
            } else {
                self.pending_apply = true;
            }
        }
    }
    /// Local time of day, microseconds (the schedule timer / `ACTION_TIME_CHANGED` handler).
    pub fn set_time_of_day(&mut self, us: i64) {
        self.time_of_day_us = us.rem_euclid(MICROS_PER_DAY);
        if self.night_mode == MODE_NIGHT_CUSTOM && self.custom_type == MODE_NIGHT_CUSTOM_TYPE_SCHEDULE {
            if self.apply_immediately() {
                self.update_locked(false);
            } else {
                self.pending_apply = true;
            }
        }
    }
    /// Screen state: pending automatic changes are applied once the screen goes off.
    pub fn set_interactive(&mut self, interactive: bool) {
        self.interactive = interactive;
        if !interactive && self.pending_apply {
            self.update_locked(false);
        }
    }
    /// Next time of day (microseconds) at which the custom schedule flips the mode, for the
    /// adapter's timer (None when not in schedule mode).
    pub fn next_custom_flip_us(&self) -> Option<i64> {
        if self.night_mode == MODE_NIGHT_CUSTOM && self.custom_type == MODE_NIGHT_CUSTOM_TYPE_SCHEDULE {
            Some(if self.compute_custom() { self.custom_end_us } else { self.custom_start_us })
        } else {
            None
        }
    }
}

// ---- LocaleManager -------------------------------------------------------------------------------------

/// Effects of the locale core.
#[derive(Debug, Clone, PartialEq)]
pub enum LocaleEffect {
    /// `ActivityTaskManager` package configuration commit: the app's configuration locales changed.
    CommitPackageLocales { package: String, user_id: i32, locales: String },
    /// `ACTION_APPLICATION_LOCALE_CHANGED` to the app (`notifyAppWhoseLocaleChanged`), the installer and
    /// registered receivers.
    LocaleChangedBroadcast { package: String, user_id: i32, locales: String },
}

pub trait LocaleHost: PermissionHost {
    /// `getPackageUid`: -1 when unknown.
    fn package_uid(&self, package: &str, user_id: i32) -> i32;
    fn is_caller_installer(&self, _c: Caller, _package: &str, _user_id: i32) -> bool {
        false
    }
    fn is_caller_current_input_method_and_target_foreground(&self, _c: Caller, _package: &str, _user_id: i32) -> bool {
        false
    }
}

#[derive(Default)]
pub struct LocaleCore {
    app_locales: BTreeMap<(i32, String), String>, // BCP-47 language tags, comma separated; "" = none
    system_locales: String,
    effects: Vec<LocaleEffect>,
}

impl LocaleCore {
    pub fn new(system_locales: &str) -> Self {
        LocaleCore { app_locales: BTreeMap::new(), system_locales: system_locales.to_string(), effects: Vec::new() }
    }
    pub fn take_effects(&mut self) -> Vec<LocaleEffect> {
        std::mem::take(&mut self.effects)
    }
    fn handle_user(&self, h: &dyn LocaleHost, c: Caller, user_id: i32) -> JResult<i32> {
        if user_id == c.user_id() || user_id == uh::USER_CURRENT || user_id == uh::USER_CURRENT_OR_SELF {
            return Ok(if user_id < 0 { c.user_id() } else { user_id });
        }
        if user_id == uh::USER_ALL {
            return Err(Exception::illegal_argument("Call does not support special user #-1"));
        }
        if h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) || h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS_FULL) {
            Ok(user_id)
        } else {
            Err(Exception::security("Permission Denial: requires android.permission.INTERACT_ACROSS_USERS"))
        }
    }
    /// `setApplicationLocales(pkg, userId, locales, fromDelegate)`: owner of the package or
    /// CHANGE_CONFIGURATION; unknown package -> IllegalArgumentException.
    pub fn set_application_locales(&mut self, h: &dyn LocaleHost, c: Caller, package: Option<&str>, user_id: i32, locales: Option<&str>, _from_delegate: bool) -> JResult<()> {
        let Some(package) = package else { return Err(Exception::null_pointer("appPackageName")) };
        let Some(locales) = locales else { return Err(Exception::null_pointer("locales")) };
        let user = self.handle_user(h, c, user_id)?;
        let uid = h.package_uid(package, user);
        if uid < 0 {
            return Err(Exception::illegal_argument(format!("Unknown package: {package} for user {user}")));
        }
        if !uh::is_same_app(c.uid, uid) {
            h.enforce(c, "android.permission.CHANGE_CONFIGURATION", "setApplicationLocales")?;
        }
        let key = (user, package.to_string());
        let old = self.app_locales.get(&key).cloned().unwrap_or_default();
        if old != locales {
            if locales.is_empty() {
                self.app_locales.remove(&key);
            } else {
                self.app_locales.insert(key, locales.to_string());
            }
            self.effects.push(LocaleEffect::CommitPackageLocales { package: package.to_string(), user_id: user, locales: locales.to_string() });
            self.effects.push(LocaleEffect::LocaleChangedBroadcast { package: package.to_string(), user_id: user, locales: locales.to_string() });
        }
        Ok(())
    }
    /// `getApplicationLocales(pkg, userId)`: the app itself, its installer, the current IME
    /// (foreground target), or READ_APP_SPECIFIC_LOCALES.
    pub fn get_application_locales(&self, h: &dyn LocaleHost, c: Caller, package: Option<&str>, user_id: i32) -> JResult<String> {
        let Some(package) = package else { return Err(Exception::null_pointer("appPackageName")) };
        let user = self.handle_user(h, c, user_id)?;
        let uid = h.package_uid(package, user);
        if uid < 0 {
            return Err(Exception::illegal_argument(format!("Unknown package: {package} for user {user}")));
        }
        if !uh::is_same_app(c.uid, uid) && !h.is_caller_installer(c, package, user) && !h.is_caller_current_input_method_and_target_foreground(c, package, user) {
            h.enforce(c, "android.permission.READ_APP_SPECIFIC_LOCALES", "getApplicationLocales")?;
        }
        Ok(self.app_locales.get(&(user, package.to_string())).cloned().unwrap_or_default())
    }
    /// `getSystemLocales()`: the system `LocaleList` as language tags.
    pub fn get_system_locales(&self) -> &str {
        &self.system_locales
    }
    pub fn set_system_locales(&mut self, tags: &str) {
        self.system_locales = tags.to_string();
    }
    /// Package removed: drop its locales.
    pub fn package_removed(&mut self, package: &str, user_id: i32) {
        self.app_locales.remove(&(user_id, package.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{AllowAll, ExceptionKind};
    use std::collections::BTreeSet;

    struct P(BTreeSet<&'static str>);
    impl PermissionHost for P {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool {
            self.0.contains(p)
        }
    }
    fn none() -> P {
        P(BTreeSet::new())
    }
    const APP: Caller = Caller::new(10_100, 1);
    const SYS: Caller = Caller::new(1000, 1);
    fn effects_ui(c: &mut UiModeCore) -> Vec<i32> {
        c.take_effects().into_iter().filter_map(|e| if let UiModeEffect::ConfigurationChanged { ui_mode } = e { Some(ui_mode) } else { None }).collect()
    }

    #[test]
    fn defaults() {
        let c = UiModeCore::new(UiModeConfig::default());
        assert_eq!(c.get_night_mode(0), MODE_NIGHT_NO);
        assert_eq!(c.get_current_mode_type(0), UI_MODE_TYPE_NORMAL);
        assert!(!c.is_night_mode_active());
        assert_eq!(c.ui_mode(), UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO);
        assert!(!c.is_night_mode_locked() && !c.is_ui_mode_locked());
        assert_eq!(c.get_custom_night_mode_start(), 22 * 3_600_000_000);
        assert_eq!(c.get_custom_night_mode_end(), 6 * 3_600_000_000);
        assert_eq!(c.get_contrast(0), 0.0);
        assert_eq!(c.get_force_invert_state(0), FORCE_INVERT_TYPE_OFF);
        assert_eq!(c.get_active_projection_types(), 0);
    }

    #[test]
    fn night_yes_and_no_apply_immediately_and_persist() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_night_mode(&none(), APP, MODE_NIGHT_YES).unwrap();
        assert_eq!(c.get_night_mode(0), MODE_NIGHT_YES);
        assert!(c.is_night_mode_active());
        let fx = c.take_effects();
        assert!(fx.contains(&UiModeEffect::PersistNightMode { user_id: 0, mode: MODE_NIGHT_YES, custom_type: -1 }));
        assert!(fx.contains(&UiModeEffect::ConfigurationChanged { ui_mode: UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES }));
        c.set_night_mode(&none(), APP, MODE_NIGHT_NO).unwrap();
        assert!(!c.is_night_mode_active());
        assert_eq!(effects_ui(&mut c), vec![UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO]);
    }

    #[test]
    fn setting_the_same_mode_does_nothing() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_night_mode(&none(), APP, MODE_NIGHT_NO).unwrap();
        assert!(c.take_effects().is_empty());
    }

    #[test]
    fn invalid_mode_is_illegal_argument() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        let e = c.set_night_mode(&none(), APP, 9).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        assert_eq!(e.message, "Unknown mode: 9");
        assert!(c.set_night_mode(&none(), APP, -1).is_err());
        assert_eq!(c.set_application_night_mode(APP, 7).unwrap_err().message, "Unknown mode: 7");
    }

    #[test]
    fn locked_night_mode_ignores_unprivileged_callers() {
        let mut cfg = UiModeConfig::default();
        cfg.night_mode_locked = true;
        let mut c = UiModeCore::new(cfg);
        c.set_night_mode(&none(), APP, MODE_NIGHT_YES).unwrap();
        assert_eq!(c.get_night_mode(0), MODE_NIGHT_NO);
        c.set_night_mode(&P([perm::MODIFY_DAY_NIGHT_MODE].into_iter().collect()), SYS, MODE_NIGHT_YES).unwrap();
        assert_eq!(c.get_night_mode(0), MODE_NIGHT_YES);
    }

    #[test]
    fn auto_mode_waits_for_screen_off_then_follows_twilight() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_twilight(Some(true));
        c.set_night_mode(&none(), APP, MODE_NIGHT_AUTO).unwrap();
        // screen is on: nothing changes yet
        assert!(!c.is_night_mode_active());
        assert!(effects_ui(&mut c).is_empty());
        c.set_interactive(false);
        assert!(c.is_night_mode_active());
        assert_eq!(effects_ui(&mut c), vec![UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES]);
        // sunrise while the screen is off applies at once
        c.set_twilight(Some(false));
        assert!(!c.is_night_mode_active());
    }

    #[test]
    fn auto_mode_with_screen_off_applies_immediately() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_interactive(false);
        c.set_twilight(Some(true));
        c.set_night_mode(&none(), APP, MODE_NIGHT_AUTO).unwrap();
        assert!(c.is_night_mode_active());
    }

    #[test]
    fn auto_without_twilight_data_keeps_last_computed() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_night_mode(&none(), APP, MODE_NIGHT_YES).unwrap();
        c.set_interactive(false);
        c.set_night_mode(&none(), APP, MODE_NIGHT_AUTO).unwrap();
        assert!(c.is_night_mode_active());
    }

    #[test]
    fn custom_schedule_wraps_midnight() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_interactive(false);
        let h = |hh: i64| hh * 3_600_000_000;
        c.set_night_mode(&none(), APP, MODE_NIGHT_CUSTOM).unwrap();
        assert_eq!(c.get_night_mode_custom_type(&AllowAll, SYS), Ok(MODE_NIGHT_CUSTOM_TYPE_SCHEDULE));
        for (t, night) in [(h(12), false), (h(21), false), (h(22), true), (h(23), true), (0, true), (h(5), true), (h(6), false), (h(7), false)] {
            c.set_time_of_day(t);
            assert_eq!(c.is_night_mode_active(), night, "time {t}");
        }
        // 22:00 -> 06:00 schedule, next flip
        c.set_time_of_day(h(12));
        assert_eq!(c.next_custom_flip_us(), Some(h(22)));
        c.set_time_of_day(h(23));
        assert_eq!(c.next_custom_flip_us(), Some(h(6)));
    }

    #[test]
    fn custom_schedule_non_wrapping_and_changed_times() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_interactive(false);
        c.set_night_mode(&none(), APP, MODE_NIGHT_CUSTOM).unwrap();
        let h = |hh: i64| hh * 3_600_000_000;
        c.set_custom_night_mode_start(&none(), APP, h(8));
        c.set_custom_night_mode_end(&none(), APP, h(17));
        c.set_time_of_day(h(9));
        assert!(c.is_night_mode_active());
        c.set_time_of_day(h(18));
        assert!(!c.is_night_mode_active());
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, UiModeEffect::PersistCustomTime { start_us, end_us, .. } if *start_us == h(8) && *end_us == h(17))));
    }

    #[test]
    fn custom_bedtime_type_needs_permission_and_follows_activation() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        assert!(c.set_night_mode_custom_type(&none(), APP, MODE_NIGHT_CUSTOM_TYPE_BEDTIME).is_err());
        let priv_ = P([perm::MODIFY_DAY_NIGHT_MODE].into_iter().collect());
        c.set_night_mode_custom_type(&priv_, SYS, MODE_NIGHT_CUSTOM_TYPE_BEDTIME).unwrap();
        assert_eq!(c.get_night_mode(0), MODE_NIGHT_CUSTOM);
        assert!(!c.is_night_mode_active());
        assert!(c.set_night_mode_activated(&priv_, SYS, true));
        assert!(c.is_night_mode_active());
        assert!(!c.set_night_mode_activated(&none(), APP, false));
        assert!(c.is_night_mode_active());
        assert!(c.set_night_mode_activated_for_custom_mode(&priv_, SYS, MODE_NIGHT_CUSTOM_TYPE_BEDTIME, false));
        assert!(!c.is_night_mode_active());
        assert!(!c.set_night_mode_activated_for_custom_mode(&priv_, SYS, MODE_NIGHT_CUSTOM_TYPE_SCHEDULE, true));
        // invalid custom type
        let e = c.set_night_mode_custom_type(&priv_, SYS, 5).unwrap_err();
        assert_eq!(e.message, "Can't set the custom type to 5");
    }

    #[test]
    fn set_night_mode_activated_in_plain_modes_is_refused() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        let priv_ = P([perm::MODIFY_DAY_NIGHT_MODE].into_iter().collect());
        assert!(!c.set_night_mode_activated(&priv_, SYS, true));
    }

    #[test]
    fn application_night_mode_maps_to_config_bits() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.set_application_night_mode(APP, MODE_NIGHT_YES).unwrap();
        c.set_application_night_mode(APP, MODE_NIGHT_NO).unwrap();
        c.set_application_night_mode(APP, MODE_NIGHT_AUTO).unwrap();
        let v: Vec<i32> = c.take_effects().into_iter().filter_map(|e| if let UiModeEffect::SetApplicationNightMode { ui_mode_night, .. } = e { Some(ui_mode_night) } else { None }).collect();
        assert_eq!(v, vec![0x20, 0x10, 0]);
    }

    #[test]
    fn car_mode_is_accepted_but_ignored() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.enable_car_mode(0, 0, "com.x");
        assert_eq!(c.get_current_mode_type(0), UI_MODE_TYPE_NORMAL);
        c.disable_car_mode(0);
    }

    #[test]
    fn projection_rules() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        assert!(c.request_projection("a", 0).is_err());
        assert!(c.request_projection("a", 3).is_err()); // two types at once
        assert_eq!(c.request_projection("a", PROJECTION_TYPE_AUTOMOTIVE), Ok(true));
        assert_eq!(c.request_projection("a", PROJECTION_TYPE_AUTOMOTIVE), Ok(true)); // no-op when held
        assert_eq!(c.request_projection("b", PROJECTION_TYPE_AUTOMOTIVE), Ok(false)); // exclusive
        assert_eq!(c.get_projecting_packages(PROJECTION_TYPE_AUTOMOTIVE), vec!["a".to_string()]);
        assert_eq!(c.get_active_projection_types(), PROJECTION_TYPE_AUTOMOTIVE);
        assert!(c.release_projection(PROJECTION_TYPE_AUTOMOTIVE, "a"));
        assert!(!c.release_projection(PROJECTION_TYPE_AUTOMOTIVE, "a"));
        assert_eq!(c.get_active_projection_types(), 0);
    }

    #[test]
    fn contrast_callbacks() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.add_callback(5, 0);
        c.add_callback(5, 0);
        c.set_contrast(0.5);
        assert_eq!(c.take_effects(), vec![UiModeEffect::NotifyContrast { callback: 5, contrast: 0.5 }]);
        c.remove_callback(5, 0);
        c.set_contrast(1.0);
        assert!(c.take_effects().is_empty());
    }

    #[test]
    fn force_invert_follows_night_mode_and_the_accessibility_setting() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.add_callback(3, 0);
        assert_eq!(c.get_force_invert_state(0), FORCE_INVERT_TYPE_OFF);
        c.set_force_invert_enabled(true);
        assert_eq!(c.get_force_invert_state(0), FORCE_INVERT_TYPE_OFF); // day
        c.take_effects();
        c.set_night_mode(&none(), APP, MODE_NIGHT_YES).unwrap();
        assert_eq!(c.get_force_invert_state(0), FORCE_INVERT_TYPE_DARK);
        assert!(c.take_effects().contains(&UiModeEffect::NotifyForceInvertState { callback: 3, state: FORCE_INVERT_TYPE_DARK }));
        c.set_force_invert_enabled(false);
        assert_eq!(c.get_force_invert_state(0), FORCE_INVERT_TYPE_OFF);
        assert!(c.take_effects().contains(&UiModeEffect::NotifyForceInvertState { callback: 3, state: FORCE_INVERT_TYPE_OFF }));
        c.set_force_invert_package_override("com.x", FORCE_INVERT_PACKAGE_ALWAYS_DISABLE);
        assert_eq!(c.get_force_invert_override_state(0, "com.x"), FORCE_INVERT_PACKAGE_ALWAYS_DISABLE);
        assert_eq!(c.get_force_invert_override_state(0, "com.y"), FORCE_INVERT_PACKAGE_ALLOWED);
    }

    #[test]
    fn attention_overlay_needs_permission() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        let priv_ = P([perm::MODIFY_DAY_NIGHT_MODE].into_iter().collect());
        assert!(c.get_attention_mode_theme_overlay(&none(), APP).is_err());
        assert_eq!(c.get_attention_mode_theme_overlay(&priv_, SYS), Ok(MODE_ATTENTION_THEME_OVERLAY_OFF));
        c.set_attention_mode_theme_overlay(&priv_, SYS, MODE_ATTENTION_THEME_OVERLAY_NIGHT).unwrap();
        assert_eq!(c.get_attention_mode_theme_overlay(&priv_, SYS), Ok(MODE_ATTENTION_THEME_OVERLAY_NIGHT));
    }

    #[test]
    fn loading_persisted_settings() {
        let mut c = UiModeCore::new(UiModeConfig::default());
        c.load_settings(MODE_NIGHT_YES, -1, 1, 2);
        assert!(c.is_night_mode_active());
        assert_eq!(c.get_custom_night_mode_start(), 1);
    }

    // ---- locales -----------------------------------------------------------------------------------------

    struct L {
        perms: BTreeSet<&'static str>,
        installer: bool,
        ime: bool,
    }
    impl PermissionHost for L {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool {
            self.perms.contains(p)
        }
    }
    impl LocaleHost for L {
        fn package_uid(&self, package: &str, user_id: i32) -> i32 {
            match package {
                "com.app" => uh::get_uid(user_id, 10_100),
                "com.other" => uh::get_uid(user_id, 10_200),
                _ => -1,
            }
        }
        fn is_caller_installer(&self, _: Caller, _: &str, _: i32) -> bool {
            self.installer
        }
        fn is_caller_current_input_method_and_target_foreground(&self, _: Caller, _: &str, _: i32) -> bool {
            self.ime
        }
    }
    fn l() -> L {
        L { perms: BTreeSet::new(), installer: false, ime: false }
    }

    #[test]
    fn app_sets_and_reads_its_own_locales() {
        let mut c = LocaleCore::new("en-US");
        let h = l();
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 0).unwrap(), "");
        c.set_application_locales(&h, APP, Some("com.app"), 0, Some("fr-CA,en"), false).unwrap();
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 0).unwrap(), "fr-CA,en");
        let fx = c.take_effects();
        assert_eq!(fx.len(), 2);
        assert!(matches!(&fx[0], LocaleEffect::CommitPackageLocales { package, locales, .. } if package == "com.app" && locales == "fr-CA,en"));
        // unchanged: no effects
        c.set_application_locales(&h, APP, Some("com.app"), 0, Some("fr-CA,en"), false).unwrap();
        assert!(c.take_effects().is_empty());
        // reset
        c.set_application_locales(&h, APP, Some("com.app"), 0, Some(""), false).unwrap();
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 0).unwrap(), "");
    }

    #[test]
    fn setting_another_apps_locales_needs_change_configuration() {
        let mut c = LocaleCore::new("en-US");
        let mut h = l();
        let e = c.set_application_locales(&h, APP, Some("com.other"), 0, Some("de"), false).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        h.perms.insert("android.permission.CHANGE_CONFIGURATION");
        c.set_application_locales(&h, APP, Some("com.other"), 0, Some("de"), false).unwrap();
    }

    #[test]
    fn reading_another_apps_locales_rules() {
        let mut c = LocaleCore::new("en-US");
        let mut h = l();
        c.set_application_locales(&AllowAllLocale, SYS, Some("com.other"), 0, Some("de"), false).unwrap();
        assert!(c.get_application_locales(&h, APP, Some("com.other"), 0).is_err());
        h.installer = true;
        assert_eq!(c.get_application_locales(&h, APP, Some("com.other"), 0).unwrap(), "de");
        h.installer = false;
        h.ime = true;
        assert_eq!(c.get_application_locales(&h, APP, Some("com.other"), 0).unwrap(), "de");
        h.ime = false;
        h.perms.insert("android.permission.READ_APP_SPECIFIC_LOCALES");
        assert_eq!(c.get_application_locales(&h, APP, Some("com.other"), 0).unwrap(), "de");
    }
    struct AllowAllLocale;
    impl PermissionHost for AllowAllLocale {
        fn has_permission(&self, _: i32, _: i32, _: &str) -> bool {
            true
        }
    }
    impl LocaleHost for AllowAllLocale {
        fn package_uid(&self, package: &str, user_id: i32) -> i32 {
            l().package_uid(package, user_id)
        }
    }

    #[test]
    fn unknown_package_and_nulls() {
        let mut c = LocaleCore::new("en-US");
        let h = l();
        assert_eq!(c.set_application_locales(&h, APP, Some("nope"), 0, Some("de"), false).unwrap_err().kind, ExceptionKind::IllegalArgument);
        assert_eq!(c.get_application_locales(&h, APP, Some("nope"), 0).unwrap_err().kind, ExceptionKind::IllegalArgument);
        assert_eq!(c.set_application_locales(&h, APP, None, 0, Some("de"), false).unwrap_err().kind, ExceptionKind::NullPointer);
        assert_eq!(c.set_application_locales(&h, APP, Some("com.app"), 0, None, false).unwrap_err().kind, ExceptionKind::NullPointer);
        assert_eq!(c.get_application_locales(&h, APP, None, 0).unwrap_err().kind, ExceptionKind::NullPointer);
    }

    #[test]
    fn cross_user_locale_access_needs_interact_across_users() {
        let mut c = LocaleCore::new("en-US");
        let mut h = l();
        assert!(c.get_application_locales(&h, APP, Some("com.app"), 10).is_err());
        h.perms.insert(perm::INTERACT_ACROSS_USERS);
        // the package is the app's own (app id matches), so the read is allowed
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 10).unwrap(), "");
        assert!(c.get_application_locales(&h, APP, Some("com.app"), uh::USER_ALL).is_err());
        c.set_application_locales(&h, APP, Some("com.app"), 10, Some("es"), false).unwrap();
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 0).unwrap(), "");
        c.package_removed("com.app", 10);
        assert_eq!(c.get_application_locales(&h, APP, Some("com.app"), 10).unwrap(), "");
    }

    #[test]
    fn system_locales() {
        let mut c = LocaleCore::new("en-US,fr-FR");
        assert_eq!(c.get_system_locales(), "en-US,fr-FR");
        c.set_system_locales("de-DE");
        assert_eq!(c.get_system_locales(), "de-DE");
    }
}
