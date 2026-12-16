//! `--wayland` and `--shell-bus` together, with NO compositor to connect to: the composition still boots (rbwayland keeps
//! trying to reach the compositor in the background; the bridge keeps trying to reach the bus), both in their own role:
//! Wayland handles surfaces, the bridge the metadata. Needs binder (the VM rig); a dbus-daemon is not needed (a bridge
//! whose bus does not exist is a working no-op bridge). Does not need the shell either.

mod support;

use std::time::Duration;

#[test]
fn wayland_and_the_shell_bridge_boot_together_without_any_compositor_or_bus() {
    // (the test process may be started by a session that has these)
    unsafe {
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::set_var("XDG_RUNTIME_DIR", std::env::temp_dir().join("rbserver-no-wayland"));
    }
    let b = support::boot("shellwl", |o, dir| {
        o.wayland = true;
        o.shell_bus = true;
        o.shell_config = Some(rbshell::ShellConfig {
            bus_address: Some("unix:path=/nonexistent/rbserver-test-bus".into()),
            applications_dir: dir.join("applications"),
            icons_dir: dir.join("icons"),
            locale: Some("en".into()),
            input_socket: None,
            ..Default::default()
        });
    });
    let bridge = b.sys.bridge.clone().expect("bridge");
    assert!(!bridge.wait_connected(Duration::from_millis(100)), "no bus, no connection");
    assert_eq!(bridge.config().app_id_prefix, "waydroid.");
    assert!(b.sys.registered() > 100);
}
