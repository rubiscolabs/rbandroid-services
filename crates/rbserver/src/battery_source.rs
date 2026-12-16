//! Where the battery numbers come from: the host-facing input of `rbmisc::battery::BatteryCore`.
//!
//! On Android the health HAL (`android.hardware.health.IHealth`) reads `/sys/class/power_supply` and calls
//! `BatteryService.update(HealthInfo)`; here [`BatterySource`] is that HAL. Two implementations:
//!
//! * [`SysfsBattery`]: the kernel's power-supply ABI (`Documentation/ABI/testing/sysfs-class-power`) under a root directory
//!   (`/sys/class/power_supply` on the phone). UPower is a daemon over exactly these files, so reading them directly gives the
//!   same numbers without a D-Bus client; the root is a parameter so the tests use a fake directory tree and never touch `/sys`.
//! * [`FixedBattery`]: a value the owner sets (tests, the VM, which has no battery): by default a full battery on AC power, like
//!   the Android emulator reports.
//!
//! [`health_from_supplies`] is the pure part (attribute maps to `HealthInfo`), unit-tested without any filesystem.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rbmisc::battery::*;

/// A source of `HealthInfo` snapshots (one call = one health report).
pub trait BatterySource: Send + Sync {
    fn read(&self) -> Result<HealthInfo, String>;
}

/// One power-supply device: its name and the attribute files that exist (name -> trimmed content).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Supply {
    pub name: String,
    pub files: BTreeMap<String, String>,
}

impl Supply {
    fn ty(&self) -> &str {
        self.files.get("type").map(String::as_str).unwrap_or("")
    }
    fn int(&self, k: &str) -> Option<i64> {
        self.files.get(k)?.trim().parse::<i64>().ok()
    }
    fn online(&self) -> bool {
        self.int("online").is_some_and(|v| v > 0)
    }
}

/// `power_supply_status` text -> `BatteryManager.BATTERY_STATUS_*` (the health HAL's `mapStatus`).
pub fn parse_status(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "charging" => BATTERY_STATUS_CHARGING,
        "discharging" => BATTERY_STATUS_DISCHARGING,
        "not charging" => BATTERY_STATUS_NOT_CHARGING,
        "full" => BATTERY_STATUS_FULL,
        _ => BATTERY_STATUS_UNKNOWN,
    }
}

/// `power_supply_health` text -> `BatteryManager.BATTERY_HEALTH_*` (`mapHealth` of the health HAL: Warm and Cool are Good,
/// the timer expiries are unspecified failures).
pub fn parse_health(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "good" | "warm" | "cool" => BATTERY_HEALTH_GOOD,
        "overheat" | "hot" => BATTERY_HEALTH_OVERHEAT,
        "dead" => BATTERY_HEALTH_DEAD,
        "over voltage" => BATTERY_HEALTH_OVER_VOLTAGE,
        "unspecified failure" | "watchdog timer expire" | "watchdog timer expiry" | "safety timer expire" | "safety timer expiry" => BATTERY_HEALTH_UNSPECIFIED_FAILURE,
        "cold" => BATTERY_HEALTH_COLD,
        _ => BATTERY_HEALTH_UNKNOWN,
    }
}

/// `power_supply_capacity_level` text -> `BatteryCapacityLevel` AIDL (UNKNOWN 0, CRITICAL 1, LOW 2, NORMAL 3, HIGH 4, FULL 5).
pub fn parse_capacity_level(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "critical" => CAPACITY_LEVEL_CRITICAL,
        "low" => 2,
        "normal" => 3,
        "high" => 4,
        "full" => 5,
        _ => CAPACITY_LEVEL_UNKNOWN,
    }
}

fn clamp_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Builds the `HealthInfo` of a set of power-supply devices: the first `Battery` supplies the battery fields, every online
/// charger sets its class flag (`Mains`/`USB*`/`Wireless`). No `Battery` device is an error (the caller keeps the last value).
pub fn health_from_supplies(supplies: &[Supply]) -> Result<HealthInfo, String> {
    let bat = supplies.iter().find(|s| s.ty().eq_ignore_ascii_case("battery")).ok_or("no power supply of type Battery")?;
    let mut h = HealthInfo::default();
    h.battery_present = bat.int("present").map(|v| v != 0).unwrap_or(true);
    h.battery_level = bat.int("capacity").map(|v| clamp_i32(v.clamp(0, 100))).unwrap_or(-1);
    h.battery_status = bat.files.get("status").map(|s| parse_status(s)).unwrap_or(BATTERY_STATUS_UNKNOWN);
    h.battery_health = bat.files.get("health").map(|s| parse_health(s)).unwrap_or(BATTERY_HEALTH_UNKNOWN);
    // voltage_now is in microvolts, the HAL reports millivolts
    h.battery_voltage_millivolts = bat.int("voltage_now").map(|v| clamp_i32(v / 1000)).unwrap_or(0);
    // temp is already in tenths of a degree Celsius
    h.battery_temperature_tenths_celsius = bat.int("temp").map(clamp_i32).unwrap_or(0);
    if let Some(t) = bat.files.get("technology").filter(|t| !t.is_empty() && t.as_str() != "Unknown") {
        h.battery_technology = t.clone();
    }
    h.battery_charge_counter_uah = bat.int("charge_counter").map(clamp_i32).unwrap_or(0);
    h.battery_current_microamps = bat.int("current_now").map(clamp_i32).unwrap_or(0);
    h.battery_current_average_microamps = bat.int("current_avg").map(clamp_i32).unwrap_or(0);
    h.battery_full_charge_uah = bat.int("charge_full").map(clamp_i32).unwrap_or(0);
    h.battery_cycle_count = bat.int("cycle_count").map(clamp_i32).unwrap_or(0);
    h.battery_capacity_level = bat.files.get("capacity_level").map(|s| parse_capacity_level(s)).unwrap_or(CAPACITY_LEVEL_UNSUPPORTED);
    h.energy_counter_nwh = bat.int("energy_now").map(|uwh| uwh * 1000);
    for s in supplies {
        if !s.online() {
            continue;
        }
        let ty = s.ty().to_ascii_lowercase();
        match ty.as_str() {
            "mains" | "ups" => h.charger_ac_online = true,
            "wireless" => h.charger_wireless_online = true,
            t if t.starts_with("usb") => h.charger_usb_online = true,
            _ => continue,
        }
        h.max_charging_current_microamps = h.max_charging_current_microamps.max(s.int("current_max").map(clamp_i32).unwrap_or(0));
        h.max_charging_voltage_microvolts = h.max_charging_voltage_microvolts.max(s.int("voltage_max").map(clamp_i32).unwrap_or(0));
    }
    Ok(h)
}

/// The attributes of a supply that `health_from_supplies` reads (everything else in the directory is ignored).
const ATTRS: &[&str] = &[
    "type", "present", "online", "capacity", "capacity_level", "status", "health", "voltage_now", "temp", "technology", "charge_counter", "current_now",
    "current_avg", "charge_full", "cycle_count", "energy_now", "current_max", "voltage_max",
];

/// Reads every supply under `root` (`/sys/class/power_supply`); unreadable attributes are simply absent.
pub fn read_supplies(root: &Path) -> Vec<Supply> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    dirs.sort();
    for d in dirs {
        let mut s = Supply { name: d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), files: BTreeMap::new() };
        for a in ATTRS {
            if let Ok(t) = std::fs::read_to_string(d.join(a)) {
                s.files.insert((*a).to_string(), t.trim().to_string());
            }
        }
        if s.files.contains_key("type") {
            out.push(s);
        }
    }
    out
}

/// The kernel power-supply class under `root`.
pub struct SysfsBattery {
    root: PathBuf,
}

impl SysfsBattery {
    pub const DEFAULT_ROOT: &'static str = "/sys/class/power_supply";

    pub fn new(root: impl Into<PathBuf>) -> SysfsBattery {
        SysfsBattery { root: root.into() }
    }

    /// Whether `root` has a `Battery` device (decides between the phone's source and the fake one).
    pub fn available(root: &Path) -> bool {
        read_supplies(root).iter().any(|s| s.ty().eq_ignore_ascii_case("battery"))
    }
}

impl BatterySource for SysfsBattery {
    fn read(&self) -> Result<HealthInfo, String> {
        health_from_supplies(&read_supplies(&self.root))
    }
}

/// A battery whose state the owner sets (tests, the VM).
pub struct FixedBattery {
    state: Mutex<HealthInfo>,
}

impl FixedBattery {
    /// 100 %, full, on AC power, good health, 4.2 V, 25 degrees: what the Android emulator reports.
    pub fn new() -> FixedBattery {
        let mut h = HealthInfo::default();
        h.battery_level = 100;
        h.battery_status = BATTERY_STATUS_FULL;
        h.charger_ac_online = true;
        h.battery_voltage_millivolts = 4200;
        FixedBattery { state: Mutex::new(h) }
    }
    pub fn with(h: HealthInfo) -> FixedBattery {
        FixedBattery { state: Mutex::new(h) }
    }
    pub fn set(&self, h: HealthInfo) {
        *self.state.lock().unwrap() = h;
    }
    pub fn update(&self, f: impl FnOnce(&mut HealthInfo)) {
        f(&mut self.state.lock().unwrap());
    }
}

impl Default for FixedBattery {
    fn default() -> Self {
        Self::new()
    }
}

impl BatterySource for FixedBattery {
    fn read(&self) -> Result<HealthInfo, String> {
        Ok(self.state.lock().unwrap().clone())
    }
}

/// The source for this machine: `$RB_BATTERY` = `fixed` (the fake), `sysfs[:DIR]`, or unset = sysfs when `/sys/class/power_supply`
/// has a battery, else the fake one.
pub fn source_from_env() -> Box<dyn BatterySource> {
    match std::env::var("RB_BATTERY").ok().as_deref() {
        Some("fixed") => Box::new(FixedBattery::new()),
        Some(v) if v.starts_with("sysfs") => Box::new(SysfsBattery::new(v.strip_prefix("sysfs:").unwrap_or(SysfsBattery::DEFAULT_ROOT))),
        _ if SysfsBattery::available(Path::new(SysfsBattery::DEFAULT_ROOT)) => Box::new(SysfsBattery::new(SysfsBattery::DEFAULT_ROOT)),
        _ => Box::new(FixedBattery::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(name: &str, kv: &[(&str, &str)]) -> Supply {
        Supply { name: name.into(), files: kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    fn battery_discharging() -> Supply {
        supply(
            "battery",
            &[
                ("type", "Battery"),
                ("present", "1"),
                ("capacity", "73"),
                ("status", "Discharging"),
                ("health", "Good"),
                ("voltage_now", "3987000"),
                ("temp", "312"),
                ("technology", "Li-poly"),
                ("charge_counter", "2310000"),
                ("current_now", "-412000"),
                ("charge_full", "3150000"),
                ("cycle_count", "212"),
                ("capacity_level", "Normal"),
            ],
        )
    }

    #[test]
    fn text_tables_follow_the_health_hal() {
        assert_eq!(parse_status("Charging"), 2);
        assert_eq!(parse_status("Discharging\n"), 3);
        assert_eq!(parse_status("Not charging"), 4);
        assert_eq!(parse_status("Full"), 5);
        assert_eq!(parse_status("whatever"), 1);
        assert_eq!(parse_health("Good"), 2);
        assert_eq!(parse_health("Overheat"), 3);
        assert_eq!(parse_health("Dead"), 4);
        assert_eq!(parse_health("Over voltage"), 5);
        assert_eq!(parse_health("Unspecified failure"), 6);
        assert_eq!(parse_health("Cold"), 7);
        assert_eq!(parse_health("Warm"), 2);
        assert_eq!(parse_health("???"), 1);
        assert_eq!(parse_capacity_level("Critical"), 1);
        assert_eq!(parse_capacity_level("Full"), 5);
        assert_eq!(parse_capacity_level("Unknown"), 0);
    }

    #[test]
    fn a_discharging_phone() {
        let h = health_from_supplies(&[battery_discharging(), supply("usb", &[("type", "USB"), ("online", "0")])]).unwrap();
        assert_eq!(h.battery_level, 73);
        assert_eq!(h.battery_status, BATTERY_STATUS_DISCHARGING);
        assert_eq!(h.battery_health, BATTERY_HEALTH_GOOD);
        assert_eq!(h.battery_voltage_millivolts, 3987, "microvolts become millivolts");
        assert_eq!(h.battery_temperature_tenths_celsius, 312);
        assert_eq!(h.battery_technology, "Li-poly");
        assert_eq!(h.battery_current_microamps, -412000);
        assert_eq!(h.battery_cycle_count, 212);
        assert_eq!(h.battery_capacity_level, 3);
        assert!(!h.charger_ac_online && !h.charger_usb_online && !h.charger_wireless_online);
        assert!(h.battery_present);
    }

    #[test]
    fn online_chargers_set_their_class_and_the_limits() {
        let mut b = battery_discharging();
        b.files.insert("status".into(), "Charging".into());
        let usb = supply("usb", &[("type", "USB"), ("online", "1"), ("current_max", "1500000"), ("voltage_max", "5000000")]);
        let h = health_from_supplies(&[b.clone(), usb]).unwrap();
        assert!(h.charger_usb_online && !h.charger_ac_online);
        assert_eq!((h.max_charging_current_microamps, h.max_charging_voltage_microvolts), (1_500_000, 5_000_000));
        // USB_PD counts as USB; Mains as AC; Wireless as wireless
        let h = health_from_supplies(&[b.clone(), supply("pd", &[("type", "USB_PD"), ("online", "1")]), supply("ac", &[("type", "Mains"), ("online", "1")]), supply("w", &[("type", "Wireless"), ("online", "1")])]).unwrap();
        assert!(h.charger_usb_online && h.charger_ac_online && h.charger_wireless_online);
        // a charger of an unknown type changes nothing
        let h = health_from_supplies(&[b, supply("x", &[("type", "BMS"), ("online", "1")])]).unwrap();
        assert!(!h.charger_usb_online && !h.charger_ac_online);
    }

    #[test]
    fn missing_attributes_and_no_battery() {
        assert!(health_from_supplies(&[supply("usb", &[("type", "USB"), ("online", "1")])]).is_err());
        assert!(health_from_supplies(&[]).is_err());
        let h = health_from_supplies(&[supply("battery", &[("type", "Battery")])]).unwrap();
        assert_eq!(h.battery_level, -1, "no capacity file: unknown level, like the HAL's -1");
        assert_eq!(h.battery_status, BATTERY_STATUS_UNKNOWN);
        assert_eq!(h.battery_capacity_level, CAPACITY_LEVEL_UNSUPPORTED);
        assert_eq!(h.battery_technology, "Li-ion", "default technology kept");
        // out-of-range capacity is clamped
        let h = health_from_supplies(&[supply("battery", &[("type", "Battery"), ("capacity", "250")])]).unwrap();
        assert_eq!(h.battery_level, 100);
    }

    /// A fake `/sys/class/power_supply` in a private directory under the target dir: the real `/sys` is never read.
    fn fake_root(tag: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp").join(format!("rbserver-battery-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(root: &Path, dev: &str, kv: &[(&str, &str)]) {
        let d = root.join(dev);
        std::fs::create_dir_all(&d).unwrap();
        for (k, v) in kv {
            std::fs::write(d.join(k), format!("{v}\n")).unwrap();
        }
    }

    #[test]
    fn sysfs_source_reads_a_fake_root() {
        let root = fake_root("sysfs");
        put(&root, "qcom-battery", &[("type", "Battery"), ("capacity", "41"), ("status", "Charging"), ("health", "Good"), ("voltage_now", "4012000"), ("temp", "287")]);
        put(&root, "usb", &[("type", "USB"), ("online", "1"), ("current_max", "500000")]);
        put(&root, "not-a-supply", &[("uevent", "x")]);
        assert!(SysfsBattery::available(&root));
        let src = SysfsBattery::new(&root);
        let h = src.read().unwrap();
        assert_eq!((h.battery_level, h.battery_status, h.battery_voltage_millivolts, h.battery_temperature_tenths_celsius), (41, 2, 4012, 287));
        assert!(h.charger_usb_online);
        assert_eq!(h.max_charging_current_microamps, 500_000);
        // a later read sees the change
        put(&root, "qcom-battery", &[("capacity", "42")]);
        assert_eq!(src.read().unwrap().battery_level, 42);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sysfs_source_without_a_directory_or_battery_is_an_error() {
        let root = fake_root("none");
        assert!(!SysfsBattery::available(&root.join("missing")));
        assert!(SysfsBattery::new(root.join("missing")).read().is_err());
        put(&root, "usb", &[("type", "USB"), ("online", "1")]);
        assert!(SysfsBattery::new(&root).read().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fixed_source_defaults_to_a_full_battery_on_ac_and_can_be_changed() {
        let f = FixedBattery::new();
        let h = f.read().unwrap();
        assert_eq!((h.battery_level, h.battery_status, h.charger_ac_online), (100, BATTERY_STATUS_FULL, true));
        f.update(|h| {
            h.battery_level = 15;
            h.charger_ac_online = false;
            h.battery_status = BATTERY_STATUS_DISCHARGING;
        });
        let h = f.read().unwrap();
        assert_eq!((h.battery_level, h.charger_ac_online), (15, false));
    }
}
