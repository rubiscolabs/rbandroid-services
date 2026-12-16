//! `--shell-bus` / `RB_SHELL=1`: the composition boots with the shell bridge against a PRIVATE session bus (its own
//! `dbus-daemon`, never the user's) and rbshell's fake shell, and every seam the composition hands the bridge reaches it.
//!
//! Needs binder (the VM rig) AND a `dbus-daemon` inside it:
//! `RBVM_ADD=/usr/bin/dbus-daemon RB_SHELL_BUS_IN_VM=1 cargo test -p rbserver --test shell_bus`
//! (without them the test says so and returns). One boot per test binary (process-wide singletons): ONE test, in phases.

#[path = "../../rbshell/tests/common/mod.rs"]
mod common;
mod support;

use std::sync::Arc;
use std::time::Duration;

use common::{FakeShell, wait_for};
use rbperm::protection::PROTECTION_DANGEROUS;
use rbperm::{PackageState, PermissionDecision, PermissionInfo};
use rbshell::dbus::Value;
use rbsvc_net::OpenEnv;
use rbsvc_perm::PackageEvents;

const DANGEROUS: &str = "org.test.permission.SECRET";
const APP: &str = "org.test.app";
const VPN_APP: &str = "org.wireguard.android";

#[test]
fn the_composition_boots_with_the_shell_bridge_and_every_seam_reaches_the_shell() {
    let bus = private_bus!();
    // the networking environment of the composition is the package service's (none installed in this boot): a stand-in with a VPN app
    let env = Arc::new(OpenEnv::default());
    env.add_package(VPN_APP, 10_060);
    rbserver::netface::set_env(env);

    let shell = FakeShell::start(&bus.address);
    let addr = bus.address.clone();
    // a real package for the app grid and the toast: MyFirstApp (a launcher app) in the system partition of the boot scan
    // (the fixtures reach the VM with RBVM_ADD=".../crates/rbapk/tests/fixtures"; without them the package phases are skipped)
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbapk/tests/fixtures");
    let have_apk = fixtures.join("MyFirstApp.apk").is_file();
    if !have_apk {
        eprintln!("NOTE: no MyFirstApp.apk fixture (RBVM_ADD=<crates/rbapk/tests/fixtures>): the app grid and toast phases are skipped");
    }
    let b = support::boot("shellbus", move |o, dir| {
        if have_apk {
            let d = dir.join("root/system/app/MyFirstApp");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::copy(fixtures.join("MyFirstApp.apk"), d.join("MyFirstApp.apk")).unwrap();
            o.no_scan = false;
        }
        o.shell_bus = true;
        o.shell_config = Some(rbshell::ShellConfig {
            bus_address: Some(addr),
            applications_dir: dir.join("applications"),
            icons_dir: dir.join("icons"),
            locale: Some("en".into()),
            input_socket: Some(dir.join("rt/input.sock")),
            privacy_poll: Duration::from_secs(3600), // only pushes can make the bridge look
            ..Default::default()
        });
    });
    let sys = &b.sys;
    let bridge = sys.bridge.clone().expect("the bridge is part of the system");
    assert!(bridge.wait_connected(Duration::from_secs(5)));
    assert!(sys.registered() > 100, "{} services", sys.registered());

    // ---- permission prompt: the permission service asks the bridge, the shell's answer comes back into the service
    let app = PackageState::new(APP, 10_001, 34).requesting(&[DANGEROUS]).signed("app");
    let owner = PackageState::new("org.test.owner", 10_002, 34).signed("owner").declaring(vec![PermissionInfo::new(DANGEROUS, "org.test.owner", PROTECTION_DANGEROUS)]);
    sys.perm.package_added(owner);
    sys.perm.package_added(app);
    sys.perm.package_installed("org.test.owner", 0, &Default::default());
    sys.perm.package_installed(APP, 0, &Default::default());
    let id = sys.perm.request_permissions(rbperm::Caller::new(10_001, 4242), APP, &[DANGEROUS.to_string()]).unwrap().expect("something to ask");
    let req = &shell.wait_call("RequestPermissions", 1)[0];
    assert_eq!((req.path.as_str(), req.iface.as_str()), ("/com/rubisco/Shell/Prompt", "com.rubisco.Shell.Prompt"));
    assert_eq!((req.body[0].as_u64(), req.s(1)), (Some(id), APP.to_string()));
    let ok = shell
        .call_android(
            "/com/rubisco/Android/Prompt",
            "com.rubisco.Android.Prompt",
            "AnswerPermissions",
            vec![Value::t(id), Value::Array(rbshell::dbus::Type::Struct(vec![rbshell::dbus::Type::Str, rbshell::dbus::Type::Str]), vec![Value::Struct(vec![Value::s(DANGEROUS), Value::s("allow")])])],
        )
        .unwrap();
    assert_eq!(ok.body, vec![Value::b(true)]);
    assert!(sys.perm.request_permissions(rbperm::Caller::new(10_001, 4242), APP, &[DANGEROUS.to_string()]).unwrap().is_none(), "granted by the shell's answer: nothing left to ask");
    let _ = PermissionDecision::Grant;

    // ---- VPN consent: rbnet (the real network system of netface) -> the bridge -> the shell dialog -> back into rbnet
    let net = rbserver::netface::net_system().expect("the network system");
    let vpn = rbnet::host::Caller::new(10_060, 100, VPN_APP);
    let prepare = || net.with_core(|c, h| c.cs.prepare_vpn(h, &vpn, Some(VPN_APP), None, 0).unwrap());
    assert!(!prepare());
    let req = &shell.wait_call("RequestVpn", 1)[0];
    assert_eq!(req.s(1), VPN_APP);
    let ok = shell.call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "AnswerConfirmation", vec![Value::t(req.body[0].as_u64().unwrap()), Value::b(true)]).unwrap();
    assert_eq!(ok.body, vec![Value::b(true)]);
    assert!(prepare(), "the consent reached rbnet");

    if have_apk {
        // ---- the app grid: the boot scan's packages get their desktop entries (written off the boot path)
        let entry = b.dir.join("applications/waydroid.com.example.myfirstapp.desktop");
        let text = wait_for("the desktop entry of the scanned launcher app", || std::fs::read_to_string(&entry).ok());
        assert!(text.contains("Exec=rbandroid launch com.example.myfirstapp"), "{text}");

        // ---- notifications: a toast from the real notification service is a transient notification at the shell
        use rbifaces::r#gen::android::app::i_notification_manager::INotificationManager;
        let uid = sys.pkgs.app_info("com.example.myfirstapp", 0).expect("scanned").uid;
        let token = rbbinder::SpIBinder::Local(Arc::new(rbserver::stub::UnimplementedService::new("toast-token", "android.os.Binder", Arc::new(rbserver::stub::TraceLog::to(Box::new(std::io::sink()))))));
        let ok = rbbinder::with_calling_identity(4243, uid as u32, || sys.notify.manager().enqueue_text_toast("com.example.myfirstapp", &token, "Saved", 0, true, 0, None)).expect("toast accepted");
        assert!(ok);
        let n = &shell.wait_call("Notify", 1)[0];
        assert_eq!(n.body[3].as_str(), Some("Saved"));
    }

    // ---- rbam over D-Bus: the real task service answers (no such app: a failure code, not a hang)
    let r = shell.call_android("/com/rubisco/Android/Apps", "com.rubisco.Android.Apps", "Launch", vec![Value::s("org.nobody.nothing")]).expect("Launch answers");
    assert!(r.body[0].as_i32().is_some_and(|c| c < 0), "{:?}", r.body);

    // ---- the compositor's input stream is served and feeds the dispatcher
    let sock = b.dir.join("rt/input.sock");
    let mut c = rbshell::input::InputClient::connect(&sock, "test-compositor").expect("input socket");
    use rbinput::consts::*;
    c.motion(&rbinput::event::NotifyMotionArgs::touch(1_000, 4, 0, AMOTION_EVENT_ACTION_DOWN, 1_000, &[(0, 10.0, 20.0)])).unwrap();
    c.key(&rbinput::event::NotifyKeyArgs::key(2_000, 2, AKEY_EVENT_ACTION_DOWN, 66, 0)).unwrap();
    c.ping().unwrap();

    // ---- the grid thread ran against the (empty) package manager without trouble; the applications dir exists or is untouched
    let _ = wait_for("the bridge is still connected", || bridge.wait_connected(Duration::from_millis(10)).then_some(()));

    // ---- the bridge survives the shell going away: nothing blocks the cores
    drop(shell);
    assert!(sys.perm.request_permissions(rbperm::Caller::new(10_001, 4242), APP, &["not.requested".to_string()]).is_ok());
}
