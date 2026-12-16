//! `battery`: `BatteryService` (health -> sticky `ACTION_BATTERY_CHANGED`, `ACTION_BATTERY_LOW/OKAY`,
//! `ACTION_POWER_CONNECTED/DISCONNECTED`), `IBatteryPropertiesRegistrar` and the `BatteryManager`
//! constants. The host supplies a [`HealthInfo`] (the Rubisco host power state).
//!
//! Reference: `services/core/java/com/android/server/BatteryService.java`
//! (`processValuesLocked`, `sendBatteryChangedIntentLocked`, `shouldSendBatteryLowLocked`,
//! `plugType`, `getIconLocked`, `shouldShutdownLocked`), `core/java/android/os/BatteryManager.java`,
//! `health/HealthServiceWrapperAidl.java` (`getPropertyInternal`).
//!
//! aconfig (read from the image with tools/android/aconfig.py): `com.android.server.flags.
//! rate_limit_battery_changed_broadcast` = **true**, so `ACTION_BATTERY_CHANGED` is rate limited
//! exactly like `BatteryService.rateLimitBatteryChangedBroadcast` (voltage needs >= 1 % and 20 s,
//! temperature >= 1 degree, max charging current 5 s; a charge-counter change alone never triggers),
//! and `ACTION_BATTERY_LEVEL_CHANGED` is the batched event queue (60 s throttle, `EXTRA_EVENTS`).
//! `android.os.state_of_health_public` = false (the property needs BATTERY_STATS).

use crate::common::{intent_flags::*, BroadcastIntent, Caller, Exception, Extra, JResult, Ms, PermissionHost};

pub const BATTERY_STATUS_UNKNOWN: i32 = 1;
pub const BATTERY_STATUS_CHARGING: i32 = 2;
pub const BATTERY_STATUS_DISCHARGING: i32 = 3;
pub const BATTERY_STATUS_NOT_CHARGING: i32 = 4;
pub const BATTERY_STATUS_FULL: i32 = 5;

pub const BATTERY_HEALTH_UNKNOWN: i32 = 1;
pub const BATTERY_HEALTH_GOOD: i32 = 2;
pub const BATTERY_HEALTH_OVERHEAT: i32 = 3;
pub const BATTERY_HEALTH_DEAD: i32 = 4;
pub const BATTERY_HEALTH_OVER_VOLTAGE: i32 = 5;
pub const BATTERY_HEALTH_UNSPECIFIED_FAILURE: i32 = 6;
pub const BATTERY_HEALTH_COLD: i32 = 7;

pub const BATTERY_PLUGGED_NONE: i32 = 0;
pub const BATTERY_PLUGGED_AC: i32 = 1;
pub const BATTERY_PLUGGED_USB: i32 = 2;
pub const BATTERY_PLUGGED_WIRELESS: i32 = 4;
pub const BATTERY_PLUGGED_DOCK: i32 = 8;
pub const BATTERY_PLUGGED_ANY: i32 = 15;

pub const BATTERY_PROPERTY_CHARGE_COUNTER: i32 = 1;
pub const BATTERY_PROPERTY_CURRENT_NOW: i32 = 2;
pub const BATTERY_PROPERTY_CURRENT_AVERAGE: i32 = 3;
pub const BATTERY_PROPERTY_CAPACITY: i32 = 4;
pub const BATTERY_PROPERTY_ENERGY_COUNTER: i32 = 5;
pub const BATTERY_PROPERTY_STATUS: i32 = 6;
pub const BATTERY_PROPERTY_MANUFACTURING_DATE: i32 = 7;
pub const BATTERY_PROPERTY_FIRST_USAGE_DATE: i32 = 8;
pub const BATTERY_PROPERTY_CHARGING_POLICY: i32 = 9;
pub const BATTERY_PROPERTY_STATE_OF_HEALTH: i32 = 10;
pub const BATTERY_PROPERTY_SERIAL_NUMBER: i32 = 11;
pub const BATTERY_PROPERTY_PART_STATUS: i32 = 12;

/// Battery capacity level (`BatteryCapacityLevel` AIDL); `UNSUPPORTED` = -1.
pub const CAPACITY_LEVEL_UNSUPPORTED: i32 = -1;
pub const CAPACITY_LEVEL_UNKNOWN: i32 = 0;
pub const CAPACITY_LEVEL_CRITICAL: i32 = 1;

/// `BATTERY_SCALE` of `BatteryService`
pub const BATTERY_SCALE: i32 = 100;
/// `PowerManager.SHUTDOWN_REASON_LOW_BATTERY` / `SHUTDOWN_BATTERY_THERMAL_STATE`
pub const SHUTDOWN_LOW_BATTERY: i32 = 5;
pub const SHUTDOWN_BATTERY_THERMAL_STATE: i32 = 6;

pub const ACTION_BATTERY_CHANGED: &str = "android.intent.action.BATTERY_CHANGED";
pub const ACTION_BATTERY_LOW: &str = "android.intent.action.BATTERY_LOW";
pub const ACTION_BATTERY_OKAY: &str = "android.intent.action.BATTERY_OKAY";
pub const ACTION_POWER_CONNECTED: &str = "android.intent.action.ACTION_POWER_CONNECTED";
pub const ACTION_POWER_DISCONNECTED: &str = "android.intent.action.ACTION_POWER_DISCONNECTED";
pub const ACTION_BATTERY_LEVEL_CHANGED: &str = "android.intent.action.BATTERY_LEVEL_CHANGED";
/// `BatteryService.BATTERY_LEVEL_CHANGE_THROTTLE_MS`
pub const BATTERY_LEVEL_CHANGE_THROTTLE_MS: i64 = 60_000;
const MAX_BATTERY_LEVELS_QUEUE_SIZE: usize = 100;
/// `TIME_DIFF_FOR_VOLTAGE_UPDATE_MS`, `BASE_POINT_DIFF_FOR_VOLTAGE_UPDATE`,
/// `TIME_DIFF_FOR_MAX_CHARGING_CURRENT_UPDATE_MS`, `ABSOLUTE_DECI_CELSIUS_DIFF_FOR_TEMP_UPDATE`
const TIME_DIFF_FOR_VOLTAGE_UPDATE_MS: i64 = 20_000;
const BASE_POINT_DIFF_FOR_VOLTAGE_UPDATE: f32 = 0.01;
const TIME_DIFF_FOR_MAX_CHARGING_CURRENT_UPDATE_MS: i64 = 5_000;
const ABSOLUTE_DECI_CELSIUS_DIFF_FOR_TEMP_UPDATE: i32 = 10;

/// What the Rubisco host power state provides (`android.hardware.health.HealthInfo` subset).
#[derive(Debug, Clone, PartialEq)]
pub struct HealthInfo {
    pub battery_present: bool,
    pub battery_level: i32,
    pub battery_status: i32,
    pub battery_health: i32,
    pub battery_voltage_millivolts: i32,
    pub battery_temperature_tenths_celsius: i32,
    pub battery_technology: String,
    pub charger_ac_online: bool,
    pub charger_usb_online: bool,
    pub charger_wireless_online: bool,
    pub charger_dock_online: bool,
    pub battery_charge_counter_uah: i32,
    pub battery_current_microamps: i32,
    pub battery_current_average_microamps: i32,
    pub battery_full_charge_uah: i32,
    pub battery_cycle_count: i32,
    pub charging_state: i32,
    pub battery_capacity_level: i32,
    pub max_charging_current_microamps: i32,
    pub max_charging_voltage_microvolts: i32,
    pub energy_counter_nwh: Option<i64>,
    pub charging_policy: Option<i32>,
    pub manufacturing_date_seconds: Option<i64>,
    pub first_usage_seconds: Option<i64>,
    pub state_of_health: Option<i32>,
    pub serial_number: Option<String>,
    pub part_status: Option<i32>,
}

impl Default for HealthInfo {
    fn default() -> Self {
        HealthInfo {
            battery_present: true,
            battery_level: 100,
            battery_status: BATTERY_STATUS_DISCHARGING,
            battery_health: BATTERY_HEALTH_GOOD,
            battery_voltage_millivolts: 4000,
            battery_temperature_tenths_celsius: 250,
            battery_technology: "Li-ion".into(),
            charger_ac_online: false,
            charger_usb_online: false,
            charger_wireless_online: false,
            charger_dock_online: false,
            battery_charge_counter_uah: 0,
            battery_current_microamps: 0,
            battery_current_average_microamps: 0,
            battery_full_charge_uah: 0,
            battery_cycle_count: 0,
            charging_state: 0,
            battery_capacity_level: CAPACITY_LEVEL_UNSUPPORTED,
            max_charging_current_microamps: 0,
            max_charging_voltage_microvolts: 0,
            energy_counter_nwh: None,
            charging_policy: None,
            manufacturing_date_seconds: None,
            first_usage_seconds: None,
            state_of_health: None,
            serial_number: None,
            part_status: None,
        }
    }
}

/// `android.os.BatteryProperty` value
#[derive(Debug, Clone, PartialEq)]
pub enum BatteryPropertyValue {
    Long(i64),
    Str(String),
}

/// Effects of the battery core.
#[derive(Debug, Clone, PartialEq)]
pub enum BatteryEffect {
    /// A broadcast (sticky `BATTERY_CHANGED`, or LOW / OKAY / POWER_*).
    Broadcast(BroadcastIntent),
    /// Tell `PowerManagerCore::set_plugged` (and anything else listening) the new plug type.
    PlugTypeChanged(i32),
    /// `Intent.ACTION_REQUEST_SHUTDOWN` with `EXTRA_REASON` (critical battery / overheat).
    RequestShutdown { reason: i32 },
    /// Next time `tick(now)` is needed (queued level-changed events), None = none.
    ScheduleTick { at: Option<Ms> },
}

#[derive(Debug, Clone)]
pub struct BatteryConfig {
    /// `config_lowBatteryWarningLevel`
    pub low_battery_warning_level: i32,
    /// `config_criticalBatteryWarningLevel`
    pub critical_battery_warning_level: i32,
    /// `config_lowBatteryCloseWarningBump`
    pub low_battery_close_warning_bump: i32,
    /// `config_shutdownBatteryTemperature` (tenths of a degree)
    pub shutdown_battery_temperature: i32,
    /// `config_shutdownIfNoPower`
    pub shutdown_if_no_power: bool,
    /// framework-res drawable ids `stat_sys_battery_charge`, `stat_sys_battery`,
    /// `stat_sys_battery_unknown` (the adapter fills the real ids from framework-res).
    pub icon_charge: i32,
    pub icon_discharge: i32,
    pub icon_unknown: i32,
}

impl Default for BatteryConfig {
    fn default() -> Self {
        BatteryConfig {
            low_battery_warning_level: 20,
            critical_battery_warning_level: 10,
            low_battery_close_warning_bump: 5,
            shutdown_battery_temperature: 680,
            shutdown_if_no_power: true,
            icon_charge: 0x0108_0001,
            icon_discharge: 0x0108_0002,
            icon_unknown: 0x0108_0003,
        }
    }
}

#[derive(Debug)]
pub struct BatteryCore {
    cfg: BatteryConfig,
    health: HealthInfo,
    plug_type: i32,
    sequence: i32,
    level_low: bool,
    level_critical: bool,
    sent_low_battery_broadcast: bool,
    low_close_warning_level: i32,
    last: Option<LastBroadcast>,
    last_low_warning_level: i32,
    effects: Vec<BatteryEffect>,
    first_update_done: bool,
    // rate limiting of BATTERY_CHANGED (flag rate_limit_battery_changed_broadcast = true)
    is_first_battery_changed_update: bool,
    last_broadcast_voltage_update_time: Ms,
    last_broadcast_max_charging_current_update_time: Ms,
    // batched BATTERY_LEVEL_CHANGED
    level_events: Vec<Vec<(String, Extra)>>,
    last_level_changed_sent: Ms,
    level_send_at: Option<Ms>,
}

#[derive(Debug, Clone, PartialEq)]
struct LastBroadcast {
    status: i32,
    health: i32,
    present: bool,
    level: i32,
    plug_type: i32,
    voltage: i32,
    temperature: i32,
    max_charging_current: i32,
    max_charging_voltage: i32,
    charge_counter: i32,
    level_critical: bool,
    cycle_count: i32,
    charging_state: i32,
    capacity_level: i32,
}

impl BatteryCore {
    pub fn new(cfg: BatteryConfig) -> Self {
        let close = cfg.low_battery_warning_level + cfg.low_battery_close_warning_bump;
        let low = cfg.low_battery_warning_level;
        BatteryCore {
            cfg,
            health: HealthInfo::default(),
            plug_type: BATTERY_PLUGGED_NONE,
            sequence: 1,
            level_low: false,
            level_critical: false,
            sent_low_battery_broadcast: false,
            low_close_warning_level: close,
            last: None,
            last_low_warning_level: low,
            effects: Vec::new(),
            first_update_done: false,
            is_first_battery_changed_update: true,
            last_broadcast_voltage_update_time: 0,
            last_broadcast_max_charging_current_update_time: 0,
            level_events: Vec::new(),
            last_level_changed_sent: i64::MIN / 2,
            level_send_at: None,
        }
    }

    pub fn take_effects(&mut self) -> Vec<BatteryEffect> {
        std::mem::take(&mut self.effects)
    }
    pub fn health(&self) -> &HealthInfo {
        &self.health
    }
    pub fn sequence(&self) -> i32 {
        self.sequence
    }
    pub fn level(&self) -> i32 {
        self.health.battery_level
    }
    pub fn plug_type(&self) -> i32 {
        self.plug_type
    }
    pub fn is_battery_level_low(&self) -> bool {
        self.level_low
    }
    pub fn is_battery_level_critical(&self) -> bool {
        self.level_critical
    }

    /// `BatteryManagerInternal.isPowered(plugTypeSet)`
    pub fn is_powered(&self, plug_type_set: i32) -> bool {
        // isPoweredLocked: UNKNOWN status is "never powered"
        if self.health.battery_status == BATTERY_STATUS_UNKNOWN {
            return true;
        }
        (plug_type_set & BATTERY_PLUGGED_AC != 0 && self.health.charger_ac_online)
            || (plug_type_set & BATTERY_PLUGGED_USB != 0 && self.health.charger_usb_online)
            || (plug_type_set & BATTERY_PLUGGED_WIRELESS != 0 && self.health.charger_wireless_online)
            || (plug_type_set & BATTERY_PLUGGED_DOCK != 0 && self.health.charger_dock_online)
    }

    /// `plugType(HealthInfo)`: AC, then USB, wireless, dock.
    pub fn plug_type_of(h: &HealthInfo) -> i32 {
        if h.charger_ac_online {
            BATTERY_PLUGGED_AC
        } else if h.charger_usb_online {
            BATTERY_PLUGGED_USB
        } else if h.charger_wireless_online {
            BATTERY_PLUGGED_WIRELESS
        } else if h.charger_dock_online {
            BATTERY_PLUGGED_DOCK
        } else {
            BATTERY_PLUGGED_NONE
        }
    }

    /// `getIconLocked`: charging icon, discharging icon or the unknown icon.
    pub fn icon(&self) -> i32 {
        let h = &self.health;
        match h.battery_status {
            BATTERY_STATUS_CHARGING => self.cfg.icon_charge,
            BATTERY_STATUS_DISCHARGING => self.cfg.icon_discharge,
            BATTERY_STATUS_NOT_CHARGING | BATTERY_STATUS_FULL => {
                if self.is_powered(BATTERY_PLUGGED_ANY) && h.battery_level >= 100 {
                    self.cfg.icon_charge
                } else {
                    self.cfg.icon_discharge
                }
            }
            _ => self.cfg.icon_unknown,
        }
    }

    /// The typed `Bundle` of `ACTION_BATTERY_CHANGED` (`sendBatteryChangedIntentLocked`).
    pub fn battery_changed_intent(&self) -> BroadcastIntent {
        let h = &self.health;
        let mut b = BroadcastIntent::new(ACTION_BATTERY_CHANGED, crate::common::userhandle::USER_ALL);
        b.sticky = true;
        b.flags = FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_REPLACE_PENDING;
        b.extras = vec![
            ("seq".into(), Extra::Int(self.sequence)),
            ("status".into(), Extra::Int(h.battery_status)),
            ("health".into(), Extra::Int(h.battery_health)),
            ("present".into(), Extra::Bool(h.battery_present)),
            ("level".into(), Extra::Int(h.battery_level)),
            ("battery_low".into(), Extra::Bool(self.sent_low_battery_broadcast)),
            ("scale".into(), Extra::Int(BATTERY_SCALE)),
            ("icon-small".into(), Extra::Int(self.icon())),
            ("plugged".into(), Extra::Int(self.plug_type)),
            ("voltage".into(), Extra::Int(h.battery_voltage_millivolts)),
            ("temperature".into(), Extra::Int(h.battery_temperature_tenths_celsius)),
            ("technology".into(), Extra::Str(h.battery_technology.clone())),
            ("invalid_charger".into(), Extra::Int(0)),
            ("max_charging_current".into(), Extra::Int(h.max_charging_current_microamps)),
            ("max_charging_voltage".into(), Extra::Int(h.max_charging_voltage_microvolts)),
            ("charge_counter".into(), Extra::Int(h.battery_charge_counter_uah)),
            ("android.os.extra.CYCLE_COUNT".into(), Extra::Int(h.battery_cycle_count)),
            ("android.os.extra.CHARGING_STATUS".into(), Extra::Int(h.charging_state)),
            ("android.os.extra.CAPACITY_LEVEL".into(), Extra::Int(h.battery_capacity_level)),
        ];
        b
    }

    /// Feed a fresh health report (`BatteryService.update` -> `processValuesLocked(force)`).
    pub fn update(&mut self, now: Ms, info: HealthInfo, force: bool) {
        self.health = info;
        self.process_values(now, force);
    }

    /// `rateLimitBatteryChangedBroadcast(forceUpdate)`: true = do NOT send BATTERY_CHANGED now.
    fn rate_limit(&mut self, now: Ms, force: bool) -> bool {
        if self.is_first_battery_changed_update {
            self.last_broadcast_voltage_update_time = now;
            self.last_broadcast_max_charging_current_update_time = now;
            self.is_first_battery_changed_update = false;
            return false;
        }
        let h = &self.health;
        let Some(l) = self.last.clone() else { return false };
        let voltage_updated = l.voltage != h.battery_voltage_millivolts;
        let temperature_updated = l.temperature != h.battery_temperature_tenths_celsius;
        let max_current_updated = l.max_charging_current != h.max_charging_current_microamps;
        let other_states_updated = force
            || h.battery_status != l.status
            || h.battery_health != l.health
            || h.battery_present != l.present
            || h.battery_level != l.level
            || self.plug_type != l.plug_type
            || h.max_charging_voltage_microvolts != l.max_charging_voltage
            || h.battery_cycle_count != l.cycle_count
            || h.charging_state != l.charging_state
            || h.battery_capacity_level != l.capacity_level;
        if other_states_updated {
            if voltage_updated {
                self.last_broadcast_voltage_update_time = now;
            }
            if max_current_updated {
                self.last_broadcast_max_charging_current_update_time = now;
            }
            return false;
        }
        let base_point_diff = (l.voltage - h.battery_voltage_millivolts) as f32 / l.voltage as f32;
        if voltage_updated && base_point_diff.abs() >= BASE_POINT_DIFF_FOR_VOLTAGE_UPDATE && now - self.last_broadcast_voltage_update_time >= TIME_DIFF_FOR_VOLTAGE_UPDATE_MS {
            self.last_broadcast_voltage_update_time = now;
            if max_current_updated {
                self.last_broadcast_max_charging_current_update_time = now;
            }
            return false;
        }
        if temperature_updated && (l.temperature - h.battery_temperature_tenths_celsius).abs() >= ABSOLUTE_DECI_CELSIUS_DIFF_FOR_TEMP_UPDATE {
            if voltage_updated {
                self.last_broadcast_voltage_update_time = now;
            }
            if max_current_updated {
                self.last_broadcast_max_charging_current_update_time = now;
            }
            return false;
        }
        if max_current_updated && now - self.last_broadcast_max_charging_current_update_time >= TIME_DIFF_FOR_MAX_CHARGING_CURRENT_UPDATE_MS {
            self.last_broadcast_max_charging_current_update_time = now;
            if voltage_updated {
                self.last_broadcast_voltage_update_time = now;
            }
            return false;
        }
        true
    }

    /// `sendBatteryLevelChangedIntentLocked`: queue an event, send at most once per minute.
    fn queue_level_event(&mut self, now: Ms) {
        let h = &self.health;
        let ev: Vec<(String, Extra)> = vec![
            ("seq".into(), Extra::Int(self.sequence)),
            ("status".into(), Extra::Int(h.battery_status)),
            ("health".into(), Extra::Int(h.battery_health)),
            ("present".into(), Extra::Bool(h.battery_present)),
            ("level".into(), Extra::Int(h.battery_level)),
            ("battery_low".into(), Extra::Bool(self.sent_low_battery_broadcast)),
            ("scale".into(), Extra::Int(BATTERY_SCALE)),
            ("plugged".into(), Extra::Int(self.plug_type)),
            ("voltage".into(), Extra::Int(h.battery_voltage_millivolts)),
            ("temperature".into(), Extra::Int(h.battery_temperature_tenths_celsius)),
            ("charge_counter".into(), Extra::Int(h.battery_charge_counter_uah)),
            ("android.os.extra.EVENT_TIMESTAMP".into(), Extra::Long(now)),
            ("android.os.extra.CYCLE_COUNT".into(), Extra::Int(h.battery_cycle_count)),
            ("android.os.extra.CHARGING_STATUS".into(), Extra::Int(h.charging_state)),
            ("android.os.extra.CAPACITY_LEVEL".into(), Extra::Int(h.battery_capacity_level)),
        ];
        let was_empty = self.level_events.is_empty();
        self.level_events.push(ev);
        if self.level_events.len() > MAX_BATTERY_LEVELS_QUEUE_SIZE {
            self.level_events.remove(0);
        }
        if was_empty {
            let delay = if now - self.last_level_changed_sent > BATTERY_LEVEL_CHANGE_THROTTLE_MS { 0 } else { self.last_level_changed_sent + BATTERY_LEVEL_CHANGE_THROTTLE_MS - now };
            self.level_send_at = Some(now + delay);
            if delay == 0 {
                self.flush_level_events(now);
            } else {
                self.effects.push(BatteryEffect::ScheduleTick { at: self.level_send_at });
            }
        }
    }

    fn flush_level_events(&mut self, now: Ms) {
        if self.level_events.is_empty() {
            self.level_send_at = None;
            return;
        }
        let events = std::mem::take(&mut self.level_events);
        let mut b = BroadcastIntent::new(ACTION_BATTERY_LEVEL_CHANGED, crate::common::userhandle::USER_ALL);
        b.flags = 0x0100_0000; // FLAG_RECEIVER_INCLUDE_BACKGROUND
        b.required_permission = Some("android.permission.BATTERY_STATS".into());
        b.extras.push(("android.os.extra.EVENTS".into(), Extra::BundleList(events)));
        self.effects.push(BatteryEffect::Broadcast(b));
        self.last_level_changed_sent = now;
        self.level_send_at = None;
        self.effects.push(BatteryEffect::ScheduleTick { at: None });
    }

    /// Timer: send the queued `ACTION_BATTERY_LEVEL_CHANGED` events when due.
    pub fn tick(&mut self, now: Ms) {
        if let Some(at) = self.level_send_at {
            if now >= at {
                self.flush_level_events(now);
            }
        }
    }
    pub fn next_tick(&self) -> Option<Ms> {
        self.level_send_at
    }

    fn should_send_battery_low(&self) -> bool {
        let plugged = self.plug_type != BATTERY_PLUGGED_NONE;
        let (old_plugged, last_level) = match &self.last {
            Some(l) => (l.plug_type != BATTERY_PLUGGED_NONE, l.level),
            None => (false, 0),
        };
        !plugged
            && self.health.battery_status != BATTERY_STATUS_UNKNOWN
            && self.health.battery_level <= self.cfg.low_battery_warning_level
            && (old_plugged || last_level > self.cfg.low_battery_warning_level || self.health.battery_level > self.last_low_warning_level)
    }

    fn should_shutdown(&self) -> bool {
        let h = &self.health;
        if h.battery_capacity_level != CAPACITY_LEVEL_UNSUPPORTED {
            return h.battery_capacity_level == CAPACITY_LEVEL_CRITICAL;
        }
        if !self.cfg.shutdown_if_no_power || h.battery_level > 0 || !h.battery_present {
            return false;
        }
        h.battery_status != BATTERY_STATUS_CHARGING
    }

    fn process_values(&mut self, now: Ms, force: bool) {
        let h = self.health.clone();
        self.level_critical = h.battery_status != BATTERY_STATUS_UNKNOWN && h.battery_level <= self.cfg.critical_battery_warning_level;
        self.plug_type = Self::plug_type_of(&h);
        if self.should_shutdown() {
            self.effects.push(BatteryEffect::RequestShutdown { reason: SHUTDOWN_LOW_BATTERY });
        }
        if h.battery_temperature_tenths_celsius > self.cfg.shutdown_battery_temperature {
            self.effects.push(BatteryEffect::RequestShutdown { reason: SHUTDOWN_BATTERY_THERMAL_STATE });
        }
        let changed = match &self.last {
            None => true,
            Some(l) => {
                h.battery_status != l.status
                    || h.battery_health != l.health
                    || h.battery_present != l.present
                    || h.battery_level != l.level
                    || self.plug_type != l.plug_type
                    || h.battery_voltage_millivolts != l.voltage
                    || h.battery_temperature_tenths_celsius != l.temperature
                    || h.max_charging_current_microamps != l.max_charging_current
                    || h.max_charging_voltage_microvolts != l.max_charging_voltage
                    // flag rate_limit_battery_changed_broadcast: a charge-counter change alone does not trigger
                    || h.battery_cycle_count != l.cycle_count
                    || h.charging_state != l.charging_state
                    || h.battery_capacity_level != l.capacity_level
            }
        };
        if !(force || changed || !self.first_update_done) {
            return;
        }
        self.first_update_done = true;
        // BatteryService.mLastBroadcastPlugType starts at -1 ("first run"): the first report sends POWER_DISCONNECTED when unplugged and
        // nothing when plugged (-1 is neither 0 nor a plug)
        let last_plug = self.last.as_ref().map(|l| l.plug_type).unwrap_or(-1);
        let last_level = self.last.as_ref().map(|l| l.level);

        // low battery mode
        if !self.level_low {
            if self.plug_type == BATTERY_PLUGGED_NONE
                && h.battery_status != BATTERY_STATUS_UNKNOWN
                && h.battery_level <= self.cfg.low_battery_warning_level
            {
                self.level_low = true;
            }
        } else if self.plug_type != BATTERY_PLUGGED_NONE
            || h.battery_level >= self.low_close_warning_level
            || (force && h.battery_level >= self.cfg.low_battery_warning_level)
        {
            self.level_low = false;
        }

        self.sequence += 1;
        let seq = self.sequence;
        let uall = crate::common::userhandle::USER_ALL;

        if self.plug_type != 0 && last_plug == 0 {
            let mut b = BroadcastIntent::new(ACTION_POWER_CONNECTED, uall).extra("seq", Extra::Int(seq));
            b.flags = FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
            self.effects.push(BatteryEffect::Broadcast(b));
        } else if self.plug_type == 0 && last_plug != 0 {
            let mut b = BroadcastIntent::new(ACTION_POWER_DISCONNECTED, uall).extra("seq", Extra::Int(seq));
            b.flags = FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
            self.effects.push(BatteryEffect::Broadcast(b));
        }
        if self.should_send_battery_low() {
            self.sent_low_battery_broadcast = true;
            let mut b = BroadcastIntent::new(ACTION_BATTERY_LOW, uall).extra("seq", Extra::Int(seq));
            b.flags = FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
            self.effects.push(BatteryEffect::Broadcast(b));
        } else if self.sent_low_battery_broadcast && h.battery_level >= self.low_close_warning_level {
            self.sent_low_battery_broadcast = false;
            let mut b = BroadcastIntent::new(ACTION_BATTERY_OKAY, uall).extra("seq", Extra::Int(seq));
            b.flags = FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
            self.effects.push(BatteryEffect::Broadcast(b));
        }
        // sent after LOW/OKAY, so those carry the new sequence number (comment in Android)
        let rate_limited = self.rate_limit(now, force);
        if !rate_limited {
            let changed_intent = self.battery_changed_intent();
            self.effects.push(BatteryEffect::Broadcast(changed_intent));
        }
        if last_level != Some(h.battery_level) || self.plug_type != last_plug {
            self.queue_level_event(now);
        }
        if self.plug_type != last_plug {
            self.effects.push(BatteryEffect::PlugTypeChanged(self.plug_type));
        }
        if rate_limited {
            // only the broadcast-visible state is remembered when a broadcast was sent
            self.last_low_warning_level = self.cfg.low_battery_warning_level;
            return;
        }
        self.last = Some(LastBroadcast {
            status: h.battery_status,
            health: h.battery_health,
            present: h.battery_present,
            level: h.battery_level,
            plug_type: self.plug_type,
            voltage: h.battery_voltage_millivolts,
            temperature: h.battery_temperature_tenths_celsius,
            max_charging_current: h.max_charging_current_microamps,
            max_charging_voltage: h.max_charging_voltage_microvolts,
            charge_counter: h.battery_charge_counter_uah,
            level_critical: self.level_critical,
            cycle_count: h.battery_cycle_count,
            charging_state: h.charging_state,
            capacity_level: h.battery_capacity_level,
        });
        self.last_low_warning_level = self.cfg.low_battery_warning_level;
    }

    // ---- IBatteryPropertiesRegistrar ----------------------------------------------------------

    /// `getProperty(id, prop)`: returns `(status, value)`; status 0 = ok, -1 = unsupported by the
    /// HAL (`UnsupportedOperationException`), -2 = service specific. Properties other than
    /// charge counter / current / capacity / energy / status need BATTERY_STATS, except
    /// `STATE_OF_HEALTH` (public since the `state_of_health_public` flag, UNVERIFIED: treated as
    /// protected here).
    pub fn get_property(&self, perms: &dyn PermissionHost, caller: Caller, id: i32) -> JResult<(i32, Option<BatteryPropertyValue>)> {
        match id {
            BATTERY_PROPERTY_MANUFACTURING_DATE
            | BATTERY_PROPERTY_FIRST_USAGE_DATE
            | BATTERY_PROPERTY_CHARGING_POLICY
            | BATTERY_PROPERTY_STATE_OF_HEALTH
            | BATTERY_PROPERTY_SERIAL_NUMBER
            | BATTERY_PROPERTY_PART_STATUS => {
                if !perms.has_permission(caller.uid, caller.pid, "android.permission.BATTERY_STATS") {
                    return Err(Exception::security("Permission Denial: requires android.permission.BATTERY_STATS"));
                }
            }
            _ => {}
        }
        let h = &self.health;
        let long = |v: Option<i64>| -> (i32, Option<BatteryPropertyValue>) {
            match v {
                Some(v) => (0, Some(BatteryPropertyValue::Long(v))),
                None => (-1, None),
            }
        };
        Ok(match id {
            BATTERY_PROPERTY_CHARGE_COUNTER => long(Some(h.battery_charge_counter_uah as i64)),
            BATTERY_PROPERTY_CURRENT_NOW => long(Some(h.battery_current_microamps as i64)),
            BATTERY_PROPERTY_CURRENT_AVERAGE => long(Some(h.battery_current_average_microamps as i64)),
            BATTERY_PROPERTY_CAPACITY => long(Some(h.battery_level as i64)),
            BATTERY_PROPERTY_STATUS => long(Some(h.battery_status as i64)),
            BATTERY_PROPERTY_ENERGY_COUNTER => long(h.energy_counter_nwh),
            BATTERY_PROPERTY_MANUFACTURING_DATE => long(h.manufacturing_date_seconds),
            BATTERY_PROPERTY_FIRST_USAGE_DATE => long(h.first_usage_seconds),
            BATTERY_PROPERTY_CHARGING_POLICY => long(h.charging_policy.map(i64::from)),
            BATTERY_PROPERTY_STATE_OF_HEALTH => long(h.state_of_health.map(i64::from)),
            BATTERY_PROPERTY_PART_STATUS => long(h.part_status.map(i64::from)),
            BATTERY_PROPERTY_SERIAL_NUMBER => match &h.serial_number {
                Some(s) => (0, Some(BatteryPropertyValue::Str(s.clone()))),
                None => (-1, None),
            },
            // unknown ids: the AIDL wrapper's switch falls through and returns 0 with an
            // untouched BatteryProperty (value 0)
            _ => (0, Some(BatteryPropertyValue::Long(0))),
        })
    }

    /// `BatteryManager.getIntProperty` value for a (status, value) reply: `Integer.MIN_VALUE` on
    /// error (the client maps `Long.MIN_VALUE` to that for targetSdk >= P).
    pub fn client_int_property(reply: &(i32, Option<BatteryPropertyValue>)) -> i32 {
        match reply {
            (0, Some(BatteryPropertyValue::Long(v))) => *v as i32,
            _ => i32::MIN,
        }
    }

    /// `IBatteryStats.isCharging` (`BatteryStatsImpl`): powered by any charger.
    pub fn is_charging(&self) -> bool {
        self.plug_type != BATTERY_PLUGGED_NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::AllowAll;

    fn health(level: i32, status: i32, plug: i32) -> HealthInfo {
        HealthInfo {
            battery_level: level,
            battery_status: status,
            charger_ac_online: plug == BATTERY_PLUGGED_AC,
            charger_usb_online: plug == BATTERY_PLUGGED_USB,
            charger_wireless_online: plug == BATTERY_PLUGGED_WIRELESS,
            charger_dock_online: plug == BATTERY_PLUGGED_DOCK,
            ..HealthInfo::default()
        }
    }
    fn actions(fx: &[BatteryEffect]) -> Vec<String> {
        fx.iter().filter_map(|e| if let BatteryEffect::Broadcast(b) = e { Some(b.action.clone()) } else { None }).collect()
    }
    fn changed(fx: &[BatteryEffect]) -> Option<BroadcastIntent> {
        fx.iter().find_map(|e| match e {
            BatteryEffect::Broadcast(b) if b.action == ACTION_BATTERY_CHANGED => Some(b.clone()),
            _ => None,
        })
    }
    const APP: Caller = Caller::new(10_001, 1);

    /// `BatteryService.mLastBroadcastPlugType` starts at -1: the first report of an unplugged device sends POWER_DISCONNECTED, the first
    /// report of a plugged one sends nothing (BatteryService.java:900/911).
    #[test]
    fn first_report_power_connection_broadcasts_follow_the_minus_one_start() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(80, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_AC), false);
        let a = actions(&b.take_effects());
        assert!(!a.contains(&ACTION_POWER_CONNECTED.to_string()) && !a.contains(&ACTION_POWER_DISCONNECTED.to_string()), "{a:?}");
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(80, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(actions(&b.take_effects()).contains(&ACTION_POWER_DISCONNECTED.to_string()));
    }

    #[test]
    fn first_update_sends_sticky_battery_changed_with_all_extras() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        let mut h = health(87, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_voltage_millivolts = 3987;
        h.battery_temperature_tenths_celsius = 312;
        h.battery_charge_counter_uah = 2_900_000;
        h.battery_cycle_count = 41;
        h.max_charging_current_microamps = 500_000;
        h.max_charging_voltage_microvolts = 5_000_000;
        h.charging_state = 2;
        b.update(0, h, false);
        let fx = b.take_effects();
        let i = changed(&fx).expect("BATTERY_CHANGED");
        assert!(i.sticky);
        assert_eq!(i.flags, FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_REPLACE_PENDING);
        let get = |k: &str| i.get(k).cloned().unwrap_or_else(|| panic!("missing {k}"));
        assert_eq!(get("level"), Extra::Int(87));
        assert_eq!(get("scale"), Extra::Int(100));
        assert_eq!(get("status"), Extra::Int(BATTERY_STATUS_DISCHARGING));
        assert_eq!(get("health"), Extra::Int(BATTERY_HEALTH_GOOD));
        assert_eq!(get("present"), Extra::Bool(true));
        assert_eq!(get("plugged"), Extra::Int(0));
        assert_eq!(get("voltage"), Extra::Int(3987));
        assert_eq!(get("temperature"), Extra::Int(312));
        assert_eq!(get("technology"), Extra::Str("Li-ion".into()));
        assert_eq!(get("battery_low"), Extra::Bool(false));
        assert_eq!(get("invalid_charger"), Extra::Int(0));
        assert_eq!(get("max_charging_current"), Extra::Int(500_000));
        assert_eq!(get("max_charging_voltage"), Extra::Int(5_000_000));
        assert_eq!(get("charge_counter"), Extra::Int(2_900_000));
        assert_eq!(get("android.os.extra.CYCLE_COUNT"), Extra::Int(41));
        assert_eq!(get("android.os.extra.CHARGING_STATUS"), Extra::Int(2));
        assert_eq!(get("android.os.extra.CAPACITY_LEVEL"), Extra::Int(-1));
        assert_eq!(get("icon-small"), Extra::Int(BatteryConfig::default().icon_discharge));
        assert!(i.get("seq").is_some());
        assert_eq!(i.extras.len(), 19);
    }

    #[test]
    fn unchanged_update_sends_nothing_and_force_does() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(80, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(0, health(80, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(b.take_effects().is_empty());
        b.update(0, health(80, BATTERY_STATUS_DISCHARGING, 0), true);
        assert!(changed(&b.take_effects()).is_some());
        b.update(0, health(79, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(changed(&b.take_effects()).is_some());
    }

    #[test]
    fn sequence_increases_per_broadcast_round() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(80, BATTERY_STATUS_DISCHARGING, 0), false);
        let s1 = b.sequence();
        b.update(0, health(79, BATTERY_STATUS_DISCHARGING, 0), false);
        assert_eq!(b.sequence(), s1 + 1);
    }

    #[test]
    fn plug_in_and_out_broadcasts_and_plug_effect() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(100_000, health(50, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_USB), false);
        let fx = b.take_effects();
        let a = actions(&fx);
        assert!(a.contains(&ACTION_POWER_CONNECTED.to_string()));
        assert!(!a.contains(&ACTION_POWER_DISCONNECTED.to_string()));
        assert!(fx.contains(&BatteryEffect::PlugTypeChanged(BATTERY_PLUGGED_USB)));
        let i = changed(&fx).unwrap();
        assert_eq!(i.get("plugged"), Some(&Extra::Int(2)));
        assert_eq!(i.get("icon-small"), Some(&Extra::Int(BatteryConfig::default().icon_charge)));
        assert!(a.contains(&ACTION_BATTERY_LEVEL_CHANGED.to_string())); // plug change => level changed intent
    }

    #[test]
    fn unplug_sends_power_disconnected() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_AC), false);
        b.take_effects();
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        let fx = b.take_effects();
        assert!(actions(&fx).contains(&ACTION_POWER_DISCONNECTED.to_string()));
        assert!(fx.contains(&BatteryEffect::PlugTypeChanged(0)));
    }

    #[test]
    fn plug_type_priority_ac_usb_wireless_dock() {
        let mut h = HealthInfo::default();
        h.charger_usb_online = true;
        h.charger_dock_online = true;
        assert_eq!(BatteryCore::plug_type_of(&h), BATTERY_PLUGGED_USB);
        h.charger_wireless_online = true;
        assert_eq!(BatteryCore::plug_type_of(&h), BATTERY_PLUGGED_USB);
        h.charger_usb_online = false;
        assert_eq!(BatteryCore::plug_type_of(&h), BATTERY_PLUGGED_WIRELESS);
        h.charger_ac_online = true;
        assert_eq!(BatteryCore::plug_type_of(&h), BATTERY_PLUGGED_AC);
        h = HealthInfo::default();
        h.charger_dock_online = true;
        assert_eq!(BatteryCore::plug_type_of(&h), BATTERY_PLUGGED_DOCK);
    }

    #[test]
    fn battery_low_at_20_and_okay_at_25() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(30, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(0, health(21, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(!actions(&b.take_effects()).contains(&ACTION_BATTERY_LOW.to_string()));
        b.update(0, health(20, BATTERY_STATUS_DISCHARGING, 0), false);
        let fx = b.take_effects();
        assert!(actions(&fx).contains(&ACTION_BATTERY_LOW.to_string()));
        assert_eq!(changed(&fx).unwrap().get("battery_low"), Some(&Extra::Bool(true)));
        assert!(b.is_battery_level_low());
        // still low: no second broadcast
        b.update(0, health(19, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(!actions(&b.take_effects()).contains(&ACTION_BATTERY_LOW.to_string()));
        b.update(0, health(24, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(!actions(&b.take_effects()).contains(&ACTION_BATTERY_OKAY.to_string()));
        b.update(0, health(25, BATTERY_STATUS_DISCHARGING, 0), false);
        let fx = b.take_effects();
        assert!(actions(&fx).contains(&ACTION_BATTERY_OKAY.to_string()));
        assert_eq!(changed(&fx).unwrap().get("battery_low"), Some(&Extra::Bool(false)));
        assert!(!b.is_battery_level_low());
    }

    #[test]
    fn battery_low_while_plugged_is_not_sent_and_unplug_below_threshold_sends_it() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(10, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_AC), false);
        assert!(!actions(&b.take_effects()).contains(&ACTION_BATTERY_LOW.to_string()));
        b.update(0, health(10, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(actions(&b.take_effects()).contains(&ACTION_BATTERY_LOW.to_string()));
    }

    #[test]
    fn critical_level_flag() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(10, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(b.is_battery_level_critical());
        b.update(0, health(11, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(!b.is_battery_level_critical());
        // status unknown never critical
        b.update(0, health(1, BATTERY_STATUS_UNKNOWN, 0), false);
        assert!(!b.is_battery_level_critical());
    }

    #[test]
    fn shutdown_at_zero_percent_not_charging() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(0, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(b.take_effects().contains(&BatteryEffect::RequestShutdown { reason: SHUTDOWN_LOW_BATTERY }));
        b.update(0, health(0, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_AC), true);
        assert!(!b.take_effects().iter().any(|e| matches!(e, BatteryEffect::RequestShutdown { .. })));
        let mut h = health(0, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_present = false;
        b.update(0, h, true);
        assert!(!b.take_effects().iter().any(|e| matches!(e, BatteryEffect::RequestShutdown { .. })));
    }

    #[test]
    fn capacity_level_critical_shuts_down() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_capacity_level = CAPACITY_LEVEL_CRITICAL;
        b.update(0, h, false);
        assert!(b.take_effects().contains(&BatteryEffect::RequestShutdown { reason: SHUTDOWN_LOW_BATTERY }));
    }

    #[test]
    fn over_temperature_shutdown() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_temperature_tenths_celsius = 681;
        b.update(0, h, false);
        assert!(b.take_effects().contains(&BatteryEffect::RequestShutdown { reason: SHUTDOWN_BATTERY_THERMAL_STATE }));
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_temperature_tenths_celsius = 680;
        b.update(0, h, true);
        assert!(!b.take_effects().iter().any(|e| matches!(e, BatteryEffect::RequestShutdown { .. })));
    }

    #[test]
    fn icon_selection() {
        let cfg = BatteryConfig::default();
        let mut b = BatteryCore::new(cfg.clone());
        b.update(0, health(100, BATTERY_STATUS_FULL, BATTERY_PLUGGED_AC), false);
        assert_eq!(b.icon(), cfg.icon_charge);
        b.update(0, health(90, BATTERY_STATUS_NOT_CHARGING, BATTERY_PLUGGED_AC), false);
        assert_eq!(b.icon(), cfg.icon_discharge);
        b.update(0, health(50, BATTERY_STATUS_UNKNOWN, 0), false);
        assert_eq!(b.icon(), cfg.icon_unknown);
        b.update(0, health(50, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_USB), false);
        assert_eq!(b.icon(), cfg.icon_charge);
    }

    #[test]
    fn level_changed_broadcast_has_battery_stats_permission() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        let fx = b.take_effects();
        let lc = fx.iter().find_map(|e| if let BatteryEffect::Broadcast(x) = e { (x.action == ACTION_BATTERY_LEVEL_CHANGED).then(|| x.clone()) } else { None }).unwrap();
        assert_eq!(lc.required_permission.as_deref(), Some("android.permission.BATTERY_STATS"));
    }

    #[test]
    fn is_powered_sets() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_USB), false);
        assert!(b.is_powered(BATTERY_PLUGGED_USB));
        assert!(b.is_powered(BATTERY_PLUGGED_AC | BATTERY_PLUGGED_USB));
        assert!(!b.is_powered(BATTERY_PLUGGED_AC));
        assert!(b.is_charging());
        // status unknown => treated as powered (BatteryService: no battery => "always powered")
        b.update(0, health(50, BATTERY_STATUS_UNKNOWN, 0), false);
        assert!(b.is_powered(BATTERY_PLUGGED_AC));
    }

    #[test]
    fn properties_basic() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        let mut h = health(73, BATTERY_STATUS_CHARGING, BATTERY_PLUGGED_AC);
        h.battery_charge_counter_uah = 2_000_000;
        h.battery_current_microamps = -350_000;
        h.battery_current_average_microamps = -340_000;
        h.energy_counter_nwh = Some(12_345_678_900);
        b.update(0, h, false);
        let ok = |id| b.get_property(&AllowAll, APP, id).unwrap();
        assert_eq!(ok(BATTERY_PROPERTY_CAPACITY), (0, Some(BatteryPropertyValue::Long(73))));
        assert_eq!(ok(BATTERY_PROPERTY_CHARGE_COUNTER), (0, Some(BatteryPropertyValue::Long(2_000_000))));
        assert_eq!(ok(BATTERY_PROPERTY_CURRENT_NOW), (0, Some(BatteryPropertyValue::Long(-350_000))));
        assert_eq!(ok(BATTERY_PROPERTY_CURRENT_AVERAGE), (0, Some(BatteryPropertyValue::Long(-340_000))));
        assert_eq!(ok(BATTERY_PROPERTY_STATUS), (0, Some(BatteryPropertyValue::Long(2))));
        assert_eq!(ok(BATTERY_PROPERTY_ENERGY_COUNTER), (0, Some(BatteryPropertyValue::Long(12_345_678_900))));
        assert_eq!(BatteryCore::client_int_property(&ok(BATTERY_PROPERTY_CAPACITY)), 73);
    }

    #[test]
    fn unsupported_property_reports_error_status() {
        let b = BatteryCore::new(BatteryConfig::default());
        let r = b.get_property(&AllowAll, APP, BATTERY_PROPERTY_ENERGY_COUNTER).unwrap();
        assert_eq!(r, (-1, None));
        assert_eq!(BatteryCore::client_int_property(&r), i32::MIN);
    }

    struct NoPerm;
    impl PermissionHost for NoPerm {
        fn has_permission(&self, _: i32, _: i32, _: &str) -> bool {
            false
        }
    }

    #[test]
    fn protected_properties_need_battery_stats() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        let mut h = health(73, BATTERY_STATUS_DISCHARGING, 0);
        h.serial_number = Some("SN123".into());
        h.manufacturing_date_seconds = Some(1_600_000_000);
        h.charging_policy = Some(1);
        b.update(0, h, false);
        for id in [BATTERY_PROPERTY_MANUFACTURING_DATE, BATTERY_PROPERTY_FIRST_USAGE_DATE, BATTERY_PROPERTY_CHARGING_POLICY, BATTERY_PROPERTY_STATE_OF_HEALTH, BATTERY_PROPERTY_SERIAL_NUMBER, BATTERY_PROPERTY_PART_STATUS] {
            assert!(b.get_property(&NoPerm, APP, id).is_err(), "id {id}");
        }
        assert_eq!(b.get_property(&AllowAll, APP, BATTERY_PROPERTY_SERIAL_NUMBER).unwrap(), (0, Some(BatteryPropertyValue::Str("SN123".into()))));
        assert_eq!(b.get_property(&AllowAll, APP, BATTERY_PROPERTY_MANUFACTURING_DATE).unwrap(), (0, Some(BatteryPropertyValue::Long(1_600_000_000))));
        assert_eq!(b.get_property(&AllowAll, APP, BATTERY_PROPERTY_FIRST_USAGE_DATE).unwrap(), (-1, None));
        // public ones never need the permission
        assert!(b.get_property(&NoPerm, APP, BATTERY_PROPERTY_CAPACITY).is_ok());
    }

    #[test]
    fn unknown_property_id_returns_zero() {
        let b = BatteryCore::new(BatteryConfig::default());
        assert_eq!(b.get_property(&AllowAll, APP, 99).unwrap(), (0, Some(BatteryPropertyValue::Long(0))));
    }

    #[test]
    fn health_change_triggers_broadcast_but_small_voltage_change_is_rate_limited() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_health = BATTERY_HEALTH_OVERHEAT;
        b.update(1_000, h, false);
        assert_eq!(changed(&b.take_effects()).unwrap().get("health"), Some(&Extra::Int(BATTERY_HEALTH_OVERHEAT)));
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        h.battery_health = BATTERY_HEALTH_OVERHEAT;
        h.battery_voltage_millivolts = 3999; // 0.025 %: below the 1 % threshold
        b.update(2_000, h, false);
        assert!(changed(&b.take_effects()).is_none());
    }

    // ---- rate limiting (flag rate_limit_battery_changed_broadcast = true) ----------------------------------

    fn with(f: impl FnOnce(&mut HealthInfo)) -> HealthInfo {
        let mut h = health(50, BATTERY_STATUS_DISCHARGING, 0);
        f(&mut h);
        h
    }
    fn sent(b: &mut BatteryCore) -> bool {
        changed(&b.take_effects()).is_some()
    }

    #[test]
    fn voltage_needs_one_percent_and_twenty_seconds() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false); // voltage 4000
        b.take_effects();
        // 1 % (40 mV) but only 10 s after the first update: limited
        b.update(10_000, with(|h| h.battery_voltage_millivolts = 3960), false);
        assert!(!sent(&mut b));
        // 20 s since the last voltage-update time (0): sent
        b.update(20_000, with(|h| h.battery_voltage_millivolts = 3960), false);
        assert!(sent(&mut b));
        // 0.5 % later: limited even though 20 s passed
        b.update(60_000, with(|h| h.battery_voltage_millivolts = 3940), false);
        assert!(!sent(&mut b));
        // an increase of 1 % counts too (absolute difference)
        b.update(61_000, with(|h| h.battery_voltage_millivolts = 4000), false);
        assert!(sent(&mut b));
    }

    #[test]
    fn temperature_needs_one_degree() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false); // 25.0 C
        b.take_effects();
        b.update(1, with(|h| h.battery_temperature_tenths_celsius = 259), false);
        assert!(!sent(&mut b));
        b.update(2, with(|h| h.battery_temperature_tenths_celsius = 260), false);
        assert!(sent(&mut b));
        b.update(3, with(|h| h.battery_temperature_tenths_celsius = 251), false);
        assert!(!sent(&mut b));
    }

    #[test]
    fn max_charging_current_is_limited_to_every_five_seconds() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(4_999, with(|h| h.max_charging_current_microamps = 100), false);
        assert!(!sent(&mut b));
        b.update(5_000, with(|h| h.max_charging_current_microamps = 200), false);
        assert!(sent(&mut b));
        b.update(6_000, with(|h| h.max_charging_current_microamps = 300), false);
        assert!(!sent(&mut b));
    }

    #[test]
    fn charge_counter_alone_never_triggers_a_broadcast() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(100_000, with(|h| h.battery_charge_counter_uah = 1_000_000), false);
        assert!(b.take_effects().is_empty());
    }

    #[test]
    fn level_change_and_force_bypass_the_limit_and_refresh_the_extras() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(1, with(|h| h.battery_voltage_millivolts = 3999), false);
        assert!(!sent(&mut b));
        b.update(2, with(|h| { h.battery_voltage_millivolts = 3999; h.battery_level = 49; }), false);
        let i = changed(&b.take_effects()).unwrap();
        assert_eq!(i.get("voltage"), Some(&Extra::Int(3999))); // the rate-limited value rides along
        b.update(3, with(|h| h.battery_level = 49), true);
        assert!(sent(&mut b));
    }

    #[test]
    fn rate_limited_updates_still_run_low_battery_logic() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(30, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        b.update(1, health(20, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(actions(&b.take_effects()).contains(&ACTION_BATTERY_LOW.to_string()));
    }

    // ---- BATTERY_LEVEL_CHANGED event queue ----------------------------------------------------------------

    fn level_events(fx: &[BatteryEffect]) -> Vec<Vec<Vec<(String, Extra)>>> {
        fx.iter().filter_map(|e| match e {
            BatteryEffect::Broadcast(b) if b.action == ACTION_BATTERY_LEVEL_CHANGED => match b.get("android.os.extra.EVENTS") {
                Some(Extra::BundleList(v)) => Some(v.clone()),
                _ => None,
            },
            _ => None,
        }).collect()
    }

    #[test]
    fn level_changed_events_are_batched_once_per_minute() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(100_000, health(50, BATTERY_STATUS_DISCHARGING, 0), false);
        let first = level_events(&b.take_effects());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].len(), 1);
        assert!(first[0][0].iter().any(|(k, v)| k == "android.os.extra.EVENT_TIMESTAMP" && *v == Extra::Long(100_000)));
        // two more changes inside the throttle window are queued
        b.update(110_000, health(49, BATTERY_STATUS_DISCHARGING, 0), false);
        b.update(120_000, health(48, BATTERY_STATUS_DISCHARGING, 0), false);
        assert!(level_events(&b.take_effects()).is_empty());
        assert_eq!(b.next_tick(), Some(160_000));
        b.tick(159_999);
        assert!(level_events(&b.take_effects()).is_empty());
        b.tick(160_000);
        let sent = level_events(&b.take_effects());
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].len(), 2);
        assert_eq!(b.next_tick(), None);
    }

    #[test]
    fn level_event_queue_is_bounded_to_100() {
        let mut b = BatteryCore::new(BatteryConfig::default());
        b.update(0, health(90, BATTERY_STATUS_DISCHARGING, 0), false);
        b.take_effects();
        for i in 0..150 {
            b.update(1 + i, health(89 - (i % 2) as i32, BATTERY_STATUS_DISCHARGING, 0), false);
        }
        b.tick(60_000);
        let sent = level_events(&b.take_effects());
        assert_eq!(sent[0].len(), 100);
    }
}
