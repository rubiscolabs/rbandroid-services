//! `StatusBarHost for ShellBridge` against the FAKE shell on a PRIVATE bus: every effect of `IStatusBarService` becomes the
//! documented call (docs/core/rbshell.md section 5.7), state is sent again to a shell that restarts, events are not, and a
//! missing shell blocks nothing.
//!
//! Run on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell`.

#[macro_use]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbshell::dbus::Value;
use rbshell::statusbar::{PowerActions, ScreenRequest};
use rbshell::{ShellBridge, ShellConfig};
use rbshell_api::{PowerAction, StatusBarHost};

macro_rules! rig {
    () => {
        match Rig::new() {
            Some(r) => r,
            None => return,
        }
    };
}

struct Rig {
    bus: PrivateBus,
    bridge: Arc<ShellBridge>,
    shell: Option<FakeShell>,
}

impl Rig {
    fn new() -> Option<Rig> {
        let bus = PrivateBus::try_start()?;
        let cfg = ShellConfig { bus_address: Some(bus.address.clone()), applications_dir: bus.dir.join("applications"), icons_dir: bus.dir.join("icons"), call_timeout: Duration::from_secs(3), ..ShellConfig::default() };
        let shell = FakeShell::start(&bus.address);
        let bridge = ShellBridge::connect(cfg);
        assert!(bridge.wait_connected(Duration::from_secs(5)));
        let rig = Rig { bus, bridge, shell: Some(shell) };
        rig.settle();
        Some(rig)
    }

    fn settle(&self) {
        wait_for("the shell's owner", || self.bridge.bus().owner_of("com.rubisco.Shell").map(|_| ()));
    }

    fn shell(&self) -> &FakeShell {
        self.shell.as_ref().unwrap()
    }

    fn restart_shell(&mut self) {
        let old = self.shell.take().unwrap();
        old.bus.close();
        drop(old);
        wait_for("the shell's name to be free", || {
            let free = |n: &str| self.bridge.bus().get_name_owner(n).ok().is_some_and(|o| o.is_none());
            (free("com.rubisco.Shell") && free("org.freedesktop.Notifications")).then_some(())
        });
        self.shell = Some(FakeShell::start(&self.bus.address));
        self.settle();
    }
}

/// What the shell heard on the two NEW objects (the bridge's own start-up traffic, `SetAndroidBridge`, is not counted).
fn ours(r: &Rig) -> Vec<Call> {
    r.shell().all_calls().into_iter().filter(|c| c.iface == "com.rubisco.Shell.StatusBar" || c.iface == "com.rubisco.Shell.Screen").collect()
}

fn host(r: &Rig) -> &dyn StatusBarHost {
    &*r.bridge
}

#[test]
fn panels_become_expand_collapse_toggle() {
    let rig = rig!();
    let h = host(&rig);
    h.expand_notifications_panel();
    h.expand_settings_panel(Some("wifi"));
    h.expand_settings_panel(None);
    h.collapse_panels();
    h.toggle_panel();
    let sh = rig.shell();
    let e = sh.wait_call("Expand", 3);
    for c in &e {
        assert_eq!(c.path, "/com/rubisco/Shell/StatusBar");
        assert_eq!(c.iface, "com.rubisco.Shell.StatusBar");
    }
    assert_eq!((e[0].s(0), e[0].s(1)), ("notifications".into(), "".into()));
    assert_eq!((e[1].s(0), e[1].s(1)), ("settings".into(), "wifi".into()));
    assert_eq!((e[2].s(0), e[2].s(1)), ("settings".into(), "".into()));
    assert_eq!(sh.wait_call("Collapse", 1).len(), 1);
    assert_eq!(sh.wait_call("Toggle", 1).len(), 1);
}

#[test]
fn flags_icons_ime_nav_toasts_and_ambient_display() {
    let rig = rig!();
    let h = host(&rig);
    h.disable_flags(0x0001_0000, 0x4);
    h.disable_flags(0x0001_0000, 0x4); // unchanged: not sent again
    h.set_icon("rotate", true);
    h.set_icon("rotate", true);
    h.set_icon("rotate", false);
    h.ime_window_status(0, 3, 1, true);
    h.nav_bar_mode(1);
    h.pinning_toast(Some(true));
    h.pinning_toast(Some(false));
    h.pinning_toast(None);
    h.suppress_ambient_display(true);
    h.suppress_ambient_display(true);
    let sh = rig.shell();
    let f = sh.wait_call("SetDisableFlags", 1);
    assert_eq!(f[0].body, vec![Value::u(0x0001_0000), Value::u(4)]);
    let i = sh.wait_call("SetIconVisibility", 2);
    assert_eq!(i[0].body, vec![Value::s("rotate"), Value::b(true)]);
    assert_eq!(i[1].body, vec![Value::s("rotate"), Value::b(false)]);
    let m = sh.wait_call("SetImeWindowStatus", 1);
    assert_eq!(m[0].body, vec![Value::i(0), Value::i(3), Value::i(1), Value::b(true)]);
    assert_eq!(sh.wait_call("SetNavBarMode", 1)[0].body, vec![Value::i(1)]);
    let t = sh.wait_call("ShowPinningToast", 3);
    assert_eq!(t.iter().map(|c| c.s(0)).collect::<Vec<_>>(), ["enter", "exit", "escape"]);
    let a = sh.wait_call("SuppressAmbientDisplay", 1);
    assert_eq!((a[0].path.as_str(), a[0].iface.as_str()), ("/com/rubisco/Shell/Screen", "com.rubisco.Shell.Screen"));
    assert_eq!(a[0].body, vec![Value::b(true)]);
    // settle: the dedupes held
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sh.calls("SetDisableFlags").len(), 1);
    assert_eq!(sh.calls("SetIconVisibility").len(), 2);
    assert_eq!(sh.calls("SuppressAmbientDisplay").len(), 1);
}

#[test]
fn the_shell_only_hears_what_it_serves_nothing_for_the_systemui_to_server_calls() {
    let rig = rig!();
    let h = host(&rig);
    h.panel_revealed(true, 3);
    h.panel_hidden();
    h.clear_notification_effects();
    h.expand_notifications_panel();
    rig.shell().wait_call("Expand", 1);
    let all = ours(&rig);
    assert_eq!(all.len(), 1, "{all:?}");
}

#[test]
fn state_is_sent_again_to_a_restarted_shell_events_are_not() {
    let mut rig = rig!();
    {
        let h = host(&rig);
        h.disable_flags(0x0020_0000, 0);
        h.set_icon("cast", true);
        h.ime_window_status(0, 1, 0, false);
        h.nav_bar_mode(1);
        h.suppress_ambient_display(true);
        h.expand_notifications_panel();
        rig.shell().wait_call("Expand", 1);
        rig.shell().wait_call("SuppressAmbientDisplay", 1);
    }
    rig.restart_shell();
    let sh = rig.shell();
    assert_eq!(sh.wait_call("SetDisableFlags", 1)[0].body, vec![Value::u(0x0020_0000), Value::u(0)]);
    assert_eq!(sh.wait_call("SetIconVisibility", 1)[0].body, vec![Value::s("cast"), Value::b(true)]);
    assert_eq!(sh.wait_call("SetImeWindowStatus", 1)[0].body, vec![Value::i(0), Value::i(1), Value::i(0), Value::b(false)]);
    assert_eq!(sh.wait_call("SetNavBarMode", 1)[0].body, vec![Value::i(1)]);
    assert_eq!(sh.wait_call("SuppressAmbientDisplay", 1)[0].body, vec![Value::b(true)]);
    std::thread::sleep(Duration::from_millis(100));
    assert!(sh.calls("Expand").is_empty(), "an event is not replayed");
}

#[test]
fn screen_requests_go_to_the_screen_object() {
    let rig = rig!();
    rig.bridge.request_screen(ScreenRequest::Off);
    rig.bridge.request_screen(ScreenRequest::On);
    rig.bridge.request_screen(ScreenRequest::Dim);
    let c = rig.shell().wait_call("RequestState", 3);
    assert_eq!(c.iter().map(|c| c.s(0)).collect::<Vec<_>>(), ["off", "on", "dim"]);
    assert!(c.iter().all(|c| c.path == "/com/rubisco/Shell/Screen" && c.iface == "com.rubisco.Shell.Screen"));
}

#[derive(Default)]
struct RecPower(Mutex<Vec<&'static str>>);
impl PowerActions for RecPower {
    fn power_off(&self) {
        self.0.lock().unwrap().push("power_off");
    }
    fn reboot(&self) {
        self.0.lock().unwrap().push("reboot");
    }
}

#[test]
fn power_actions_go_to_the_power_backend_and_safe_mode_is_refused() {
    let rig = rig!();
    let p = Arc::new(RecPower::default());
    // no backend yet: logged, nothing happens
    host(&rig).power_action(PowerAction::Shutdown);
    assert!(p.0.lock().unwrap().is_empty());
    rig.bridge.attach_power(p.clone());
    let h = host(&rig);
    h.power_action(PowerAction::Shutdown);
    h.power_action(PowerAction::Reboot { safe_mode: false });
    h.power_action(PowerAction::Restart);
    h.power_action(PowerAction::Reboot { safe_mode: true });
    assert_eq!(*p.0.lock().unwrap(), ["power_off", "reboot", "reboot"]);
    // none of it went to the shell
    assert!(ours(&rig).is_empty());
}

#[test]
fn a_missing_shell_blocks_nothing_and_a_late_one_gets_the_state() {
    let bus = match PrivateBus::try_start() {
        Some(b) => b,
        None => return,
    };
    let cfg = ShellConfig { bus_address: Some(bus.address.clone()), applications_dir: bus.dir.join("a"), icons_dir: bus.dir.join("i"), ..ShellConfig::default() };
    let bridge = ShellBridge::connect(cfg);
    assert!(bridge.wait_connected(Duration::from_secs(5)));
    let t = std::time::Instant::now();
    for _ in 0..50 {
        bridge.expand_notifications_panel();
        bridge.request_screen(ScreenRequest::On);
    }
    bridge.disable_flags(8, 0);
    assert!(t.elapsed() < Duration::from_secs(1), "calls to an absent shell must be instant");
    let shell = FakeShell::start(&bus.address);
    assert_eq!(shell.wait_call("SetDisableFlags", 1)[0].body, vec![Value::u(8), Value::u(0)]);
    assert!(shell.calls("Expand").is_empty());
    assert!(shell.calls("RequestState").is_empty());
}
