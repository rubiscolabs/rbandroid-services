//! logind and timedated clients against FAKE objects of the same names on a PRIVATE bus (never the real system bus: the
//! address is always explicit). Run on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell`.

#[macro_use]
mod common;

use std::time::Duration;

use common::*;
use rbshell::device::{reboot_reason_supported, valid_time_zone, DeviceConfig, SystemDevice};
use rbshell::dbus::Value;
use rbshell::statusbar::PowerActions;

fn device(bus: &PrivateBus) -> SystemDevice {
    SystemDevice::new(DeviceConfig { connect_timeout: Duration::from_secs(5), ..DeviceConfig::with_address(&bus.address) })
}

#[test]
fn reboot_and_power_off_call_logind_non_interactively() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    d.reboot(None, false).unwrap();
    d.shutdown();
    d.reboot(Some("userrequested"), false).unwrap();
    let r = sys.wait_call("Reboot", 2);
    let p = sys.wait_call("PowerOff", 1);
    for c in r.iter().chain(&p) {
        assert_eq!(c.path, "/org/freedesktop/login1");
        assert_eq!(c.iface, "org.freedesktop.login1.Manager");
        assert_eq!(c.body, vec![Value::b(false)], "interactive must be false: there is no polkit agent");
    }
}

#[test]
fn the_power_actions_trait_does_the_same() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    PowerActions::reboot(&*d.logind);
    PowerActions::power_off(&*d.logind);
    sys.wait_call("Reboot", 1);
    sys.wait_call("PowerOff", 1);
}

#[test]
fn reboots_without_an_equivalent_are_refused_and_never_reach_logind() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    for reason in ["recovery", "bootloader", "fastboot", "sideload", "userspace", "safemode"] {
        assert!(d.reboot(Some(reason), false).is_err(), "{reason}");
    }
    assert!(d.reboot(None, true).is_err(), "safe mode");
    std::thread::sleep(Duration::from_millis(200));
    assert!(sys.calls().is_empty(), "{:?}", sys.calls());
    assert!(reboot_reason_supported(Some("restart")).is_ok());
}

#[test]
fn the_clock_is_set_in_microseconds_absolute_and_non_interactive() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    d.timedate.set_time(1_700_000_000_123).unwrap();
    let c = &sys.wait_call("SetTime", 1)[0];
    assert_eq!(c.path, "/org/freedesktop/timedate1");
    assert_eq!(c.iface, "org.freedesktop.timedate1");
    assert_eq!(c.body, vec![Value::x(1_700_000_000_123_000), Value::b(false), Value::b(false)]);
    // out of range
    assert!(d.timedate.set_time(i64::MAX).is_err());
}

#[test]
fn a_clock_refused_by_ntp_is_an_error_with_timedateds_words() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    sys.set_ntp(true);
    let e = d.timedate.set_time(1).unwrap_err();
    assert!(e.contains("Automatic time synchronization is enabled"), "{e}");
}

#[test]
fn the_time_zone_is_validated_then_set() {
    let bus = private_bus!();
    let sys = FakeSystem::start(&bus.address);
    let d = device(&bus);
    d.timedate.set_time_zone("Europe/Paris").unwrap();
    let c = &sys.wait_call("SetTimezone", 1)[0];
    assert_eq!(c.body, vec![Value::s("Europe/Paris"), Value::b(false)]);
    for bad in ["", "/etc/passwd", "../x", "a b", "Europe/Paris\n", "ü"] {
        assert!(d.timedate.set_time_zone(bad).is_err(), "{bad:?}");
    }
    assert!(valid_time_zone("America/Argentina/Buenos_Aires") && valid_time_zone("Etc/GMT+5") && valid_time_zone("UTC"));
    assert_eq!(sys.calls().iter().filter(|c| c.member == "SetTimezone").count(), 1);
}

#[test]
fn an_absent_system_bus_is_a_quick_error_not_a_hang() {
    let dir = std::env::temp_dir().join(format!("rbdevice-none-{}", std::process::id()));
    let d = SystemDevice::new(DeviceConfig { connect_timeout: Duration::from_millis(300), ..DeviceConfig::with_address(&format!("unix:path={}/nope", dir.display())) });
    let t = std::time::Instant::now();
    let e = d.timedate.set_time_zone("UTC").unwrap_err();
    assert!(e.contains("not reachable"), "{e}");
    assert!(d.logind.try_reboot().is_err());
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn logind_missing_on_a_live_bus_is_an_error() {
    let bus = private_bus!();
    let d = device(&bus);
    let e = d.logind.try_power_off().unwrap_err();
    assert!(e.contains("login1") || e.contains("ServiceUnknown") || e.contains("not provided"), "{e}");
}
