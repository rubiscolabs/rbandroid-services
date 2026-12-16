//! The default stays as it was: without `--shell-bus` / `RB_SHELL=1` no bridge is built, no session bus is needed, and the
//! bring-up doubles (`AutoShell`, `LogKeyboard`, `NoShellPrompt`) serve. Needs binder (the VM rig).

mod support;

#[test]
fn the_default_composition_has_no_shell_bridge_and_needs_no_bus() {
    // a stray session bus in the environment must not matter
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus") };
    let b = support::boot("shelloff", |o, _| {
        assert!(!o.shell_bus, "off by default");
        assert!(o.shell_config.is_none());
    });
    assert!(b.sys.bridge.is_none());
    assert!(b.sys.registered() > 100);
}
