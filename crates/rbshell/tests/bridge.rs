//! The bridge against a FAKE shell on a PRIVATE bus: every scenario of the brief.
//!
//! Run on the host (no VM): `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell`.

#[macro_use]
mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbabi_intent::ComponentName;
use rbbinder::{Parcel, Remotable, SpIBinder};
use rbime::{EditorInfo, IcCall, IcReply, ImeToken, InputToken, RequestId, ShowHideReason};
use rbnotify::{ActionData, NotificationData, PendingIntentRef, RankingUpdate, RemoteInputData, ShellNotification};
use rbperm::PermissionDecision;
use rbshell::core::{ImeCore, PromptCore};
use rbshell::dbus::Value;
use rbshell::privacy::{PrivacySource, PrivacyUse};
use rbshell::windows::ToplevelEvent;
use rbshell::{ShellBridge, ShellConfig};
use rbsvc_ime::{ShellKeyboard, StartInput};
use rbsvc_notify::shell::{codes, SHELL_DESCRIPTOR};
use rbsvc_notify::ShellSink;
use rbsvc_perm::traits::PermissionPrompt;
use rbsvc_pm::traits::ShellPrompt;
use rbsvc_task::ShellTasks;
use rbshell_api::ShellHost;
use rbwm::{Effect, WindowId};

const APP: &str = "com.example.myfirstapp";
const APP_ID: &str = "waydroid.com.example.myfirstapp";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbapk/tests/fixtures").join(name)
}

struct Rig {
    bus: PrivateBus,
    bridge: Arc<ShellBridge>,
    shell: Option<FakeShell>,
    dir: PathBuf,
}

impl Rig {
    fn new() -> Option<Rig> {
        Rig::new_with_poll(Duration::from_millis(20))
    }

    fn new_with_poll(privacy_poll: Duration) -> Option<Rig> {
        Rig::new_with(privacy_poll, Duration::from_secs(3))
    }

    fn new_with(privacy_poll: Duration, keyboard_show_pending: Duration) -> Option<Rig> {
        Rig::new_with_retry(privacy_poll, keyboard_show_pending, Duration::ZERO)
    }

    fn new_with_retry(privacy_poll: Duration, keyboard_show_pending: Duration, keyboard_show_retry: Duration) -> Option<Rig> {
        let bus = PrivateBus::try_start()?;
        let dir = bus.dir.join("home");
        let cfg = ShellConfig {
            bus_address: Some(bus.address.clone()),
            applications_dir: dir.join("applications"),
            icons_dir: dir.join("icons"),
            locale: Some("en".into()),
            privacy_poll,
            privacy_renew: Duration::from_millis(200),
            call_timeout: Duration::from_secs(3),
            keyboard_show_pending,
            keyboard_show_retry,
            input_socket: Some(dir.join("input.sock")),
            ..ShellConfig::default()
        };
        let shell = FakeShell::start(&bus.address);
        let bridge = ShellBridge::connect(cfg);
        assert!(bridge.wait_connected(Duration::from_secs(5)));
        let rig = Rig { bus, bridge, shell: Some(shell), dir };
        rig.settle();
        Some(rig)
    }

    fn shell(&self) -> &FakeShell {
        self.shell.as_ref().unwrap()
    }

    /// Waits until the bridge knows who owns the shell's names (it only believes those).
    fn settle(&self) {
        wait_for("owners of the shell names", || {
            let b = self.bridge.bus();
            (b.owner_of("com.rubisco.Shell").is_some() && b.owner_of("org.freedesktop.Notifications").is_some()).then_some(())
        });
    }

    /// The shell goes away and a new one starts (a desktop restart).
    fn restart_shell(&mut self) {
        let old = self.shell.take().unwrap();
        old.bus.close();
        drop(old);
        wait_for("the shell's names to be free", || {
            let b = self.bridge.bus();
            let free = |n: &str| b.get_name_owner(n).ok().is_some_and(|o| o.is_none());
            (free("com.rubisco.Shell") && free("org.freedesktop.Notifications")).then_some(())
        });
        self.shell = Some(FakeShell::start(&self.bus.address));
        self.settle();
    }
}

// ---- fake cores ------------------------------------------------------------------------------------------------

#[derive(Default)]
struct FakeIme {
    log: Mutex<Vec<String>>,
    calls: Mutex<Vec<(InputToken, IcCall)>>,
    /// answers `GetSurroundingText` through the bridge
    answer_with: Mutex<Option<(Arc<ShellBridge>, IcReply)>>,
    next_req: AtomicUsize,
    /// the next N calls fail with `NoActiveInput` (the editor's connection is not there yet)
    no_active: AtomicUsize,
}

impl ImeCore for FakeIme {
    fn connected(&self, t: ImeToken) {
        self.log.lock().unwrap().push(format!("connected {}", t.0));
    }
    fn window_visible(&self, t: ImeToken, h: i32) {
        self.log.lock().unwrap().push(format!("visible {} {h}", t.0));
    }
    fn window_hidden(&self, t: ImeToken) {
        self.log.lock().unwrap().push(format!("hidden {}", t.0));
    }
    fn hide_my_soft_input(&self, t: ImeToken) {
        self.log.lock().unwrap().push(format!("hide_my_soft_input {}", t.0));
    }
    fn input_call(&self, input: InputToken, call: IcCall) -> Result<(), String> {
        if self.no_active.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Err("NoActiveInput".into());
        }
        self.calls.lock().unwrap().push((input, call));
        Ok(())
    }
    fn input_request(&self, input: InputToken, call: IcCall, on_request: &mut dyn FnMut(Option<RequestId>)) -> Result<(), String> {
        if self.no_active.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Err("NoActiveInput".into());
        }
        let id = RequestId(self.next_req.fetch_add(1, Ordering::SeqCst) as u64 + 100);
        self.calls.lock().unwrap().push((input, call));
        on_request(Some(id));
        if let Some((bridge, reply)) = self.answer_with.lock().unwrap().clone() {
            // the app answers a moment later, from another thread (binder), as it would
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                bridge.input_connection_result(id, &Ok(reply));
            });
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeAnswers {
    log: Mutex<Vec<String>>,
}
impl PromptCore for FakeAnswers {
    fn permissions_answered(&self, request_id: u64, decisions: &[(String, PermissionDecision)]) {
        self.log.lock().unwrap().push(format!("perm {request_id} {decisions:?}"));
    }
    fn permissions_cancelled(&self, request_id: u64) {
        self.log.lock().unwrap().push(format!("perm-cancel {request_id}"));
    }
    fn install_answered(&self, s: i32, a: bool) {
        self.log.lock().unwrap().push(format!("install {s} {a}"));
    }
    fn uninstall_answered(&self, t: i32, a: bool) {
        self.log.lock().unwrap().push(format!("uninstall {t} {a}"));
    }
    fn vpn_answered(&self, p: &str, u: i32, g: bool) {
        self.log.lock().unwrap().push(format!("vpn {p} {u} {g}"));
    }
}

/// `com.rubisco.INotificationShell` as a local binder that records what the bridge calls.
struct FakeNotifShell(Arc<Mutex<Vec<String>>>);
impl Remotable for FakeNotifShell {
    fn descriptor(&self) -> String {
        SHELL_DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> i32 {
        assert!(data.enforce_interface(SHELL_DESCRIPTOR));
        // the bridge speaks as the system
        assert_eq!(rbbinder::calling_uid(), 1000);
        let s = |d: &mut Parcel| d.read_str16().unwrap();
        let line = match code {
            codes::NOTIFICATION_CLICKED => format!("clicked {}", s(data)),
            codes::NOTIFICATION_CLEARED => format!("cleared {}", s(data)),
            codes::SEND_ACTION => {
                let k = s(data);
                format!("action {k} {}", data.read_i32().unwrap())
            }
            codes::SEND_REPLY => {
                let k = s(data);
                let i = data.read_i32().unwrap();
                let rk = s(data);
                let t = s(data);
                format!("reply {k} {i} {rk} {t}")
            }
            codes::TOAST_SHOWN => format!("toast-shown {}", data.read_i64().unwrap()),
            codes::TOAST_HIDDEN => format!("toast-hidden {}", data.read_i64().unwrap()),
            codes::GET_NOTIFICATION => {
                self.0.lock().unwrap().push(format!("get {}", s(data)));
                reply.write_no_exception();
                reply.write_i32(0);
                return 0;
            }
            other => format!("code {other}"),
        };
        self.0.lock().unwrap().push(line);
        reply.write_no_exception();
        0
    }
}

fn notif_shell() -> (SpIBinder, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(vec![]));
    (SpIBinder::new_local(FakeNotifShell(log.clone())), log)
}

fn notification(key: &str, title: &str) -> Arc<ShellNotification> {
    let data = NotificationData {
        title: Some(title.into()),
        text: Some("the text".into()),
        content_intent: Some(PendingIntentRef { handle: 1, immutable: true }),
        actions: vec![
            ActionData {
                title: "Reply".into(),
                remote_inputs: vec![RemoteInputData { result_key: "rk".into(), label: Some("Reply...".into()), allow_free_form: true, ..Default::default() }],
                ..Default::default()
            },
            ActionData { title: "Mark read".into(), ..Default::default() },
        ],
        ..Default::default()
    };
    Arc::new(ShellNotification {
        key: key.into(),
        package: APP.into(),
        op_package: APP.into(),
        uid: 10100,
        initial_pid: 1234,
        user_id: 0,
        id: 7,
        tag: None,
        post_time_ms: 1_700_000_000_000,
        channel_id: "msgs".into(),
        channel_name: "Messages".into(),
        importance: 4,
        channel_importance: 4,
        channel_group: None,
        group_key: "g".into(),
        override_group_key: None,
        is_group_summary: false,
        is_autogroup_summary: false,
        sort_key: None,
        when_ms: 1_700_000_000_000,
        flags: 0,
        clearable: true,
        ongoing: false,
        is_foreground_service: false,
        foreground_service_type: 0,
        color: 0,
        category: Some("msg".into()),
        visibility: 0,
        people: vec![],
        data,
    })
}

fn json_of(args: &[Value]) -> String {
    let hints = args[6].as_dict().unwrap();
    hints.into_iter().find(|(k, _)| k == "x-rubisco-android").unwrap().1.as_str().unwrap().to_string()
}

fn hint<'a>(args: &'a [Value], name: &str) -> Option<&'a Value> {
    args[6].as_dict().unwrap().into_iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

// =============================================================================================
// window lifecycle, desktop entries, the shell's display hints
// =============================================================================================

#[test]
fn apps_get_desktop_entries_and_windows_get_toplevels_and_display_hints() {
    let Some(rig) = Rig::new() else { return };
    let apks = rig.bridge.desktop();

    // an app from our package manager appears in the grid like a Waydroid one did
    assert!(matches!(apks.sync_apk(APP, &fixture("MyFirstApp.apk")), Ok(rbshell::desktop::Synced::Written)));
    let entry = std::fs::read_to_string(apks.entry_path(APP)).unwrap();
    assert!(entry.contains("Name=My First App\n"), "{entry}");
    assert!(entry.contains("Exec=rbandroid launch com.example.myfirstapp\n"), "{entry}");
    assert!(entry.contains("Categories=X-WayDroid-App;\n") && entry.contains("StartupWMClass=waydroid.com.example.myfirstapp\n"), "{entry}");
    assert_eq!(apks.entry_path(APP).file_name().unwrap(), "waydroid.com.example.myfirstapp.desktop");
    let icon = entry.lines().find_map(|l| l.strip_prefix("Icon=")).unwrap();
    assert_eq!(Path::new(icon).file_name().unwrap(), "com.example.myfirstapp.png", "named by the whole package name");
    let png = std::fs::read(icon).unwrap_or_else(|e| panic!("icon {icon}: {e}"));
    assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A], "the icon was extracted from the APK");
    // an app with no launcher activity gets none
    assert!(matches!(apks.sync_apk("com.android.basic", &fixture("basic.apk")), Ok(rbshell::desktop::Synced::NoLauncher)));
    assert!(!apks.entry_path("com.android.basic").exists());

    // a task of the app: the toplevel facts rbwayland needs (app id from the prefix, title = the label from the entry)
    let rx = rig.bridge.subscribe_toplevels();
    rig.bridge.task_created(7, Some(&ComponentName::new(APP, "com.example.myfirstapp.MainActivity")), None, true, 0);
    let t = rig.bridge.toplevel(7).unwrap();
    assert_eq!((t.app_id.as_str(), t.title.as_str(), t.package.as_str()), (APP_ID, "My First App", APP));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(ToplevelEvent::Created(c)) if c.task == 7));

    // the window manager tells the shell: window added with a title
    rig.bridge.on_effect(&Effect::WindowAdded {
        window: WindowId(1),
        token: rbwm::TokenId(1),
        task: Some(rbwm::TaskId(7)),
        display: 0,
        window_type: 1,
        title: "Chat".into(),
        package: APP.into(),
    });
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(ToplevelEvent::Titled(c)) if c.title == "Chat"));
    rig.bridge.on_effect(&Effect::FocusChanged { display: 0, lost: None, gained: Some(WindowId(1)), gained_task: Some(rbwm::TaskId(7)) });
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(ToplevelEvent::Focused(7))));
    rig.bridge.task_to_front(7);
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(ToplevelEvent::Raised(7))));

    // orientation and immersive go to the shell's existing SetWindowHints
    rig.bridge.on_effect(&Effect::RequestOrientation { task: Some(rbwm::TaskId(7)), window: Some(WindowId(1)), orientation: 6 });
    let c = &rig.shell().wait_call("SetWindowHints", 1)[0];
    assert_eq!((c.path.as_str(), c.iface.as_str(), c.s(0)), ("/com/rubisco/Shell/Display", "com.rubisco.Shell.Display", APP_ID.to_string()));
    let d = c.body[1].as_dict().unwrap();
    assert!(d.iter().any(|(k, v)| k == "orientation" && v.as_str() == Some("landscape-sensor")));
    assert!(d.iter().any(|(k, v)| k == "immersive" && v.as_bool() == Some(false)));
    // the app hides the system bars (requested visible types: none of status / navigation)
    rig.bridge.on_effect(&Effect::SystemBarsRequest { display: 0, window: Some(WindowId(1)), task: Some(rbwm::TaskId(7)), requested_visible_types: 0, behavior: 1, appearance: 0 });
    let c = &rig.shell().wait_call("SetWindowHints", 2)[1];
    assert!(c.body[1].as_dict().unwrap().iter().any(|(k, v)| k == "immersive" && v.as_bool() == Some(true)));
    // the same request again sends nothing new
    rig.bridge.on_effect(&Effect::SystemBarsRequest { display: 0, window: Some(WindowId(1)), task: Some(rbwm::TaskId(7)), requested_visible_types: 0, behavior: 1, appearance: 0 });
    // a restarted shell is told again
    let mut rig = rig;
    rig.restart_shell();
    let c = &rig.shell().wait_call("SetWindowHints", 1)[0];
    assert_eq!(c.s(0), APP_ID);
    assert!(c.body[1].as_dict().unwrap().iter().any(|(k, v)| k == "immersive" && v.as_bool() == Some(true)));
    assert_eq!(rig.shell().calls("SetWindowHints").len(), 1);

    // the task goes: hints cleared, toplevel gone
    rig.bridge.task_removed(7);
    assert_eq!(rig.shell().wait_call("ClearWindowHints", 1)[0].s(0), APP_ID);
    assert!(rig.bridge.toplevel(7).is_none());

    // rotation policy is local state
    assert!(!rig.bridge.is_rotation_frozen(0));
    rig.bridge.freeze_rotation(0, 90);
    assert!(rig.bridge.is_rotation_frozen(0));
    rig.bridge.thaw_rotation(0);
    assert!(!rig.bridge.is_rotation_frozen(0));
    rig.bridge.shutdown();
}

#[test]
fn desktop_entries_follow_package_broadcasts_and_stale_ones_are_cleaned() {
    let Some(rig) = Rig::new() else { return };
    use rbpm::host::Broadcast;
    use rbsvc_pm::traits::BroadcastSink;
    #[derive(Default)]
    struct Inner(Mutex<Vec<String>>);
    impl BroadcastSink for Inner {
        fn broadcast(&self, b: &Broadcast) {
            self.0.lock().unwrap().push(b.action.clone());
        }
        fn kill_app(&self, _: &str, _: i32, _: i32, _: &str) {}
    }
    let inner = Arc::new(Inner::default());
    let apk = fixture("MyFirstApp.apk");
    let sync = rig.bridge.desktop_sync(inner.clone(), move |p| (p == APP).then(|| apk.clone()));
    let entry = rig.bridge.desktop().entry_path(APP);

    sync.broadcast(&Broadcast::new("android.intent.action.PACKAGE_ADDED", 0).pkg(APP));
    assert!(entry.exists());
    assert_eq!(inner.0.lock().unwrap().len(), 1, "the original sink still gets every broadcast");
    // an update (REMOVED with REPLACING, then ADDED): the entry is not dropped in between
    sync.broadcast(&Broadcast::new("android.intent.action.PACKAGE_REMOVED", 0).pkg(APP).extra("android.intent.extra.REPLACING", rbpm::host::Extra::Bool(true)));
    assert!(entry.exists());
    sync.broadcast(&Broadcast::new("android.intent.action.PACKAGE_REMOVED", 0).pkg(APP));
    assert!(!entry.exists());
    assert!(!rig.dir.join("icons/com.example.myfirstapp.png").exists(), "the icon goes with it");

    // sync_all: writes the installed ones, removes our entries of packages that are gone, leaves foreign entries alone
    let apps = rig.dir.join("applications");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(apps.join("waydroid.foreign.pkg.desktop"), "[Desktop Entry]\nName=Waydroid's own\n").unwrap();
    rig.bridge.desktop().sync_apk("com.stale.app", &fixture("notifytest.apk")).unwrap();
    let r = rig.bridge.desktop().sync_all(&[(APP.to_string(), fixture("MyFirstApp.apk")), ("com.android.basic".into(), fixture("basic.apk"))]);
    assert_eq!(r.written, vec![APP.to_string()]);
    assert_eq!(r.no_launcher, vec!["com.android.basic".to_string()]);
    assert_eq!(r.removed, vec!["com.stale.app".to_string()]);
    assert!(apps.join("waydroid.foreign.pkg.desktop").exists());
    assert_eq!(rig.bridge.desktop().existing().into_iter().collect::<Vec<_>>(), vec![APP.to_string()]);
    rig.bridge.shutdown();
}

// =============================================================================================
// notifications
// =============================================================================================

#[test]
fn notification_round_trip_with_actions_reply_dismissal_and_restart() {
    let Some(mut rig) = Rig::new() else { return };
    let (core, core_log) = notif_shell();
    rig.bridge.attach_notifications(core);
    // the bridge tells the shell it is the source of Android's notifications
    rig.shell().wait_call("SetAndroidBridge", 1);

    let key = "0|com.example.myfirstapp|7|null|10100";
    let n = notification(key, "Hello \"Ann\"");
    let ranking = RankingUpdate::default();
    ShellSink::posted(&*rig.bridge, &n, &ranking);
    let calls = rig.shell().wait_call("Notify", 1);
    let a = &calls[0].body;
    assert_eq!(calls[0].path, "/org/freedesktop/Notifications");
    assert_eq!(a[1].as_u32(), Some(0), "a new notification replaces nothing");
    assert_eq!(a[3].as_str(), Some("Hello \"Ann\""));
    assert_eq!(a[4].as_str(), Some("the text"));
    assert_eq!(a[5].as_string_array().unwrap(), ["default", "", "r0", "Reply", "a1", "Mark read"]);
    assert_eq!(hint(a, "desktop-entry").unwrap().as_str(), Some(APP_ID));
    assert_eq!(hint(a, "resident").unwrap().as_bool(), Some(true));
    assert_eq!(hint(a, "category").unwrap().as_str(), Some("msg"));
    let json = json_of(a);
    for want in [
        r#""key":"0|com.example.myfirstapp|7|null|10100""#,
        r#""pkg":"com.example.myfirstapp""#,
        r#""title":"Hello \"Ann\"""#,
        r#""text":"the text""#,
        r#""channel":"Messages""#,
        r#""channelId":"msgs""#,
        r#""hasContent":true"#,
        r#""importance":4"#,
        r#""alert":true"#,
        r#""clearable":true"#,
        r#"{"index":0,"title":"Reply","reply":true,"replyLabel":"Reply..."}"#,
        r#"{"index":1,"title":"Mark read","reply":false}"#,
    ] {
        assert!(json.contains(want), "{want} in {json}");
    }
    let id = wait_for("the id", || rig.bridge.notifications().shell_id_of(key));
    assert_eq!(rig.shell().notification_count(), 1);

    // an update replaces in place
    let n2 = notification(key, "Hello again");
    ShellSink::posted(&*rig.bridge, &n2, &ranking);
    let calls = rig.shell().wait_call("Notify", 2);
    assert_eq!(calls[1].body[1].as_u32(), Some(id));
    assert_eq!(rig.shell().notification_count(), 1);

    // the user taps it, presses a button, replies, swipes: each reaches the notification service
    rig.shell().emit_action(id, "default");
    rig.shell().emit_action(id, "a1");
    rig.shell().emit_replied(id, "r0", "on my way ✓");
    rig.shell().emit_action(id, "r0"); // a reply button's plain activation does nothing: the text comes as `Replied`
    wait_for("the core calls", || (core_log.lock().unwrap().len() >= 3).then_some(()));
    assert_eq!(core_log.lock().unwrap().clone(), vec![format!("clicked {key}"), format!("action {key} 1"), format!("reply {key} 0 rk on my way ✓")]);
    rig.shell().emit_closed(id, 2);
    wait_for("dismissal", || core_log.lock().unwrap().iter().any(|l| l == &format!("cleared {key}")).then_some(()));
    assert!(rig.bridge.notifications().shell_id_of(key).is_none(), "the dismissed one is forgotten");
    // (the real core then reports the removal)
    ShellSink::removed(&*rig.bridge, &n2, &ranking, 2);

    // an impostor on the bus cannot click for the user
    let evil = FakeImpostor::new(&rig.bus.address);
    core_log.lock().unwrap().clear();
    let n3 = notification("k3", "Another");
    ShellSink::posted(&*rig.bridge, &n3, &ranking);
    let id3 = wait_for("id 3", || rig.bridge.notifications().shell_id_of("k3"));
    evil.bus.emit("/org/freedesktop/Notifications", "org.freedesktop.Notifications", "ActionInvoked", vec![Value::u(id3), Value::s("default")]).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(core_log.lock().unwrap().is_empty(), "{:?}", core_log.lock().unwrap());

    // removed by the app: CloseNotification
    ShellSink::removed(&*rig.bridge, &n3, &ranking, 8);
    assert_eq!(rig.shell().wait_call("CloseNotification", 1)[0].body[0].as_u32(), Some(id3));

    // the shell restarts: everything still live is posted again, and the bridge flag is set again
    let n4 = notification("k4", "Survivor");
    ShellSink::posted(&*rig.bridge, &n4, &ranking);
    wait_for("k4", || rig.bridge.notifications().shell_id_of("k4"));
    rig.restart_shell();
    rig.shell().wait_call("SetAndroidBridge", 1);
    let calls = rig.shell().wait_call("Notify", 1);
    assert_eq!(calls[0].body[3].as_str(), Some("Survivor"));
    assert_eq!(calls[0].body[1].as_u32(), Some(0));
    assert!(json_of(&calls[0].body).contains(r#""alert":false"#), "a re-post after a restart does not call attention again");
    wait_for("the new id", || rig.bridge.notifications().shell_id_of("k4"));
    assert_eq!(rig.shell().calls("Notify").len(), 1, "only the live one came back");
    rig.bridge.shutdown();
}

struct FakeImpostor {
    bus: rbshell::dbus::Bus,
}
impl FakeImpostor {
    fn new(addr: &str) -> FakeImpostor {
        let bus = rbshell::dbus::Bus::connect(rbshell::dbus::BusConfig { label: "impostor".into(), ..rbshell::dbus::BusConfig::with_address(addr) });
        assert!(bus.wait_connected(Duration::from_secs(5)));
        FakeImpostor { bus }
    }
}

#[test]
fn a_shell_without_notifications_or_a_failing_notify_never_blocks_the_core() {
    let Some(rig) = Rig::new() else { return };
    rig.shell().fail_notify(true);
    let n = notification("k", "x");
    let t = std::time::Instant::now();
    ShellSink::posted(&*rig.bridge, &n, &RankingUpdate::default());
    assert!(t.elapsed() < Duration::from_millis(100), "the sink call only queues");
    rig.shell().wait_call("Notify", 1);
    assert!(rig.bridge.notifications().shell_id_of("k").is_none());
    // it recovers: the next update works
    rig.shell().fail_notify(false);
    ShellSink::posted(&*rig.bridge, &n, &RankingUpdate::default());
    wait_for("id", || rig.bridge.notifications().shell_id_of("k"));
    rig.bridge.shutdown();
}

#[test]
fn text_toasts_are_transient_notifications_and_report_shown_and_hidden() {
    let Some(rig) = Rig::new() else { return };
    let (core, log) = notif_shell();
    rig.bridge.attach_notifications(core);
    let t = rbnotify::ToastShow {
        uid: 10100,
        pid: 1,
        package: APP.into(),
        token: rbnotify::ToastToken(77),
        window_token: 0,
        display_id: 0,
        duration: 0,
        is_system_toast: false,
        content: rbnotify::ToastContent::Text { text: "Saved".into(), callback: None },
    };
    ShellSink::toast_show(&*rig.bridge, &t);
    let c = &rig.shell().wait_call("Notify", 1)[0];
    assert_eq!(c.body[3].as_str(), Some("Saved"));
    assert_eq!(hint(&c.body, "transient").unwrap().as_bool(), Some(true));
    assert_eq!(c.body[7].as_i32(), Some(2000), "short toast");
    wait_for("shown", || log.lock().unwrap().iter().any(|l| l == "toast-shown 77").then_some(()));
    ShellSink::toast_hide(&*rig.bridge, APP, 77);
    rig.shell().wait_call("CloseNotification", 1);
    wait_for("hidden", || log.lock().unwrap().iter().any(|l| l == "toast-hidden 77").then_some(()));
    rig.bridge.shutdown();
}

// =============================================================================================
// keyboard
// =============================================================================================

fn start_input(bridge: &ShellBridge, token: u64, package: &str, input_type: i32, ime_options: i32) {
    let editor_info = EditorInfo { package_name: package.into(), input_type, ime_options, ..Default::default() };
    bridge.start_input(&StartInput {
        input_token: InputToken(token),
        connection: None,
        editor_info,
        restarting: false,
        nav_button_flags: 0,
        ime_back_callback: None,
        session: rbime::SessionId(1),
        client_uid: 10100,
        client_pid: 1234,
        display: 0,
    });
}

#[test]
fn text_that_arrives_before_the_field_is_connected_waits_for_it_instead_of_being_lost() {
    // the shell's keyboard is up a moment before the editor's `startInput` reaches us: the first key of a field and the keyboard's first
    // `GetSurroundingText` used to fail ("no field has the keyboard" / `NoActiveInput`)
    let Some(mut rig) = Rig::new() else { return };
    let ime = Arc::new(FakeIme::default());
    rig.bridge.attach_ime(ime.clone());
    let b = rig.bridge.clone();
    ShellKeyboard::bind(&*b, ImeToken(9), "com.rubisco.shell/.Keyboard", 0);
    let rig = &rig;
    std::thread::scope(|sc| {
        // 1. no input at all yet
        let commit = sc.spawn(|| rig.shell().call_android("/com/rubisco/Android/Ime", "com.rubisco.Android.Ime", "CommitText", vec![Value::s(APP_ID), Value::s("v"), Value::i(1)]));
        std::thread::sleep(Duration::from_millis(250));
        assert!(ime.calls.lock().unwrap().is_empty(), "nothing can be sent before the input exists");
        start_input(&b, 1, APP, 1, 0);
        assert_eq!(commit.join().unwrap().expect("the key waited for the field").body, vec![Value::b(true)]);
        // 2. the input exists, its connection not yet (two refusals)
        ime.no_active.store(2, Ordering::SeqCst);
        let r = rig.shell().call_android("/com/rubisco/Android/Ime", "com.rubisco.Android.Ime", "CommitText", vec![Value::s(APP_ID), Value::s("l"), Value::i(1)]);
        assert_eq!(r.expect("retried").body, vec![Value::b(true)]);
        // 3. the surrounding text of a field whose connection arrives a moment late
        *ime.answer_with.lock().unwrap() = Some((b.clone(), IcReply::SurroundingText(Some(rbime::SurroundingText { text: "vlc".into(), selection_start: 3, selection_end: 3, offset: 0 }))));
        ime.no_active.store(3, Ordering::SeqCst);
        let r = rig.shell().call_android("/com/rubisco/Android/Ime", "com.rubisco.Android.Ime", "GetSurroundingText", vec![Value::s(APP_ID), Value::i(10), Value::i(0)]).expect("surrounding text");
        assert_eq!(r.body, vec![Value::b(true), Value::s("vlc"), Value::i(3), Value::i(3), Value::i(0)]);
    });
    let calls = ime.calls.lock().unwrap();
    assert!(matches!(&calls[0].1, IcCall::CommitText { text, .. } if text == "v"), "{calls:?}");
    assert!(matches!(&calls[1].1, IcCall::CommitText { text, .. } if text == "l"));
    rig.bridge.shutdown();
}

#[test]
fn keyboard_show_inset_hidden_and_real_text_commit() {
    let Some(mut rig) = Rig::new() else { return };
    let ime = Arc::new(FakeIme::default());
    rig.bridge.attach_ime(ime.clone());
    let b = &rig.bridge.clone();

    ShellKeyboard::bind(&**b, ImeToken(9), "com.rubisco.shell/.Keyboard", 0);
    assert_eq!(ime.log.lock().unwrap().clone(), ["connected 9"], "the shell's keyboard is connected at once");

    // a password field of the app gets the keyboard
    start_input(b, 1, APP, 0x81, 0x6);
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    let c = &rig.shell().wait_call("ShowForApp", 1)[0];
    assert_eq!((c.path.as_str(), c.iface.as_str()), ("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard"));
    assert_eq!((c.s(0).as_str(), c.s(1).as_str()), (APP_ID, "password"));

    // the shell reports how tall it is: that is the IME inset the app lays out above
    rig.shell().emit_inset(APP_ID, 780);
    wait_for("visible", || ime.log.lock().unwrap().contains(&"visible 9 780".to_string()).then_some(()));
    // another app's inset is not ours
    rig.shell().emit_inset("org.gnome.Maps", 500);

    // text: real Unicode, through the exported object, as the shell's keyboard would call it
    let call = |member: &str, body: Vec<Value>| rig.shell().call_android("/com/rubisco/Android/Ime", "com.rubisco.Android.Ime", member, body);
    assert_eq!(call("CommitText", vec![Value::s(APP_ID), Value::s("héllo €😀"), Value::i(1)]).unwrap().body, vec![Value::b(true)]);
    call("SetComposingText", vec![Value::s(APP_ID), Value::s("wor"), Value::i(1)]).unwrap();
    call("FinishComposingText", vec![Value::s(APP_ID)]).unwrap();
    call("DeleteSurroundingText", vec![Value::s(APP_ID), Value::i(1), Value::i(0)]).unwrap();
    call("SetSelection", vec![Value::s(APP_ID), Value::i(2), Value::i(4)]).unwrap();
    call("SendKeyEvent", vec![Value::s(APP_ID), Value::u(0), Value::u(66), Value::u(0)]).unwrap();
    call("Enter", vec![Value::s(APP_ID)]).unwrap(); // imeOptions 6 = IME_ACTION_DONE -> performEditorAction(6)
    {
        let calls = ime.calls.lock().unwrap();
        assert!(calls.iter().all(|(t, _)| *t == InputToken(1)));
        let cs: Vec<&IcCall> = calls.iter().map(|(_, c)| c).collect();
        assert!(matches!(cs[0], IcCall::CommitText { text, new_cursor_position: 1, attribute: None } if text == "héllo €😀"));
        assert!(matches!(cs[1], IcCall::SetComposingText { text, .. } if text == "wor"));
        assert!(matches!(cs[2], IcCall::FinishComposingText));
        assert!(matches!(cs[3], IcCall::DeleteSurroundingTextInCodePoints { before_length: 1, after_length: 0 }));
        assert!(matches!(cs[4], IcCall::SetSelection { start: 2, end: 4 }));
        assert!(matches!(cs[5], IcCall::SendKeyEvent { event } if event.key_code == 66 && event.action == 0 && event.flags & 2 != 0));
        assert!(matches!(cs[6], IcCall::PerformEditorAction { action_code: 6 }));
    }
    // text for an app that is not being typed into, a bad argument list, and an unknown method: refused, nothing sent
    let n_before = ime.calls.lock().unwrap().len();
    let e = call("CommitText", vec![Value::s("waydroid.other.app"), Value::s("x"), Value::i(1)]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.Failed"));
    assert_eq!(call("CommitText", vec![Value::s(APP_ID)]).unwrap_err().remote_name(), Some("org.freedesktop.DBus.Error.InvalidArgs"));
    assert!(call("Nope", vec![]).unwrap_err().is_unknown_method());
    assert_eq!(ime.calls.lock().unwrap().len(), n_before);

    // surrounding text round trip: the app answers a moment later
    *ime.answer_with.lock().unwrap() = Some((rig.bridge.clone(), IcReply::SurroundingText(Some(rbime::SurroundingText { text: "abc def".into(), selection_start: 7, selection_end: 7, offset: 0 }))));
    let r = call("GetSurroundingText", vec![Value::s(APP_ID), Value::i(10), Value::i(0)]).unwrap();
    assert_eq!(r.body, vec![Value::b(true), Value::s("abc def"), Value::i(7), Value::i(7), Value::i(0)]);

    // the user puts the keyboard away: the shell says Hidden, the bridge tells the service (hide_my_soft_input)
    rig.shell().emit_hidden(APP_ID);
    wait_for("hide_my_soft_input", || ime.log.lock().unwrap().contains(&"hide_my_soft_input 9".to_string()).then_some(()));
    // and the service then hides it: HideForApp, and the core hears the window is hidden
    ShellKeyboard::hide(&**b, ShowHideReason::HideSoftInput, None);
    assert_eq!(rig.shell().wait_call("HideForApp", 1)[0].s(0), APP_ID);
    wait_for("hidden", || ime.log.lock().unwrap().contains(&"hidden 9".to_string()).then_some(()));

    // a field of another type while it is up: asked again with the new layout
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    rig.shell().wait_call("ShowForApp", 2);
    start_input(b, 2, APP, 0x21, 0); // email
    let calls = rig.shell().wait_call("ShowForApp", 3);
    assert_eq!(calls[2].s(1), "email");

    // the shell restarts while the keyboard is up: the inset is gone, and the new shell is asked again
    rig.shell().emit_inset(APP_ID, 700);
    wait_for("visible 700", || ime.log.lock().unwrap().contains(&"visible 9 700".to_string()).then_some(()));
    ime.log.lock().unwrap().clear();
    rig.restart_shell();
    wait_for("hidden by the shell going", || ime.log.lock().unwrap().contains(&"hidden 9".to_string()).then_some(()));
    let c = &rig.shell().wait_call("ShowForApp", 1)[0];
    assert_eq!((c.s(0).as_str(), c.s(1).as_str()), (APP_ID, "email"));

    // an impostor cannot type
    let evil = FakeImpostor::new(&rig.bus.address);
    let e = evil
        .bus
        .call(
            rbshell::dbus::Message::method_call("com.rubisco.Android", "/com/rubisco/Android/Ime", "com.rubisco.Android.Ime", "CommitText").with_body(vec![Value::s(APP_ID), Value::s("pwned"), Value::i(1)]),
            None,
        )
        .unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    rig.bridge.shutdown();
}

/// What a `startInput` may and may not do to the shell's keyboard (a tap in an app is a `startInput` for the window or the field,
/// never a request to show): nothing, unless the keyboard is up (or was asked for a moment ago) for another layout.
#[test]
fn a_start_input_never_raises_a_keyboard() {
    let Some(rig) = Rig::new_with(Duration::from_millis(20), Duration::from_millis(400)) else { return };
    let ime = Arc::new(FakeIme::default());
    rig.bridge.attach_ime(ime.clone());
    let b = &rig.bridge.clone();
    ShellKeyboard::bind(&**b, ImeToken(9), "com.rubisco.shell/.Keyboard", 0);
    let shows = || rig.shell().calls("ShowForApp").len();
    let hides = || rig.shell().calls("HideForApp").len();

    // windows and fields gain the input focus: taps in F-Droid (a window with no editor, then another app's window, then a text field)
    start_input(b, 1, APP, 0, 0);
    start_input(b, 2, "org.fdroid.fdroid", 0, 0);
    start_input(b, 3, "com.google.android.permissioncontroller", 0, 0);
    start_input(b, 4, "org.fdroid.fdroid", 0x8001, 0x2000003); // the search field
    start_input(b, 5, "org.fdroid.fdroid", 0x8001, 0x2000003); // restarted
    // a call that went out after them says they all went out
    ShellKeyboard::hide(&**b, ShowHideReason::HideSoftInput, None);
    rig.shell().wait_call("HideForApp", 1);
    assert_eq!(shows(), 0, "no startInput asked for a keyboard");

    // the core asks for the search field's keyboard: that, and only that, is a ShowForApp
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    let c = &rig.shell().wait_call("ShowForApp", 1)[0];
    assert_eq!((c.s(0).as_str(), c.s(1).as_str()), ("waydroid.org.fdroid.fdroid", "normal"));
    // while it is up, the same field restarting is nothing, and a field of another layout moves it
    rig.shell().emit_inset("waydroid.org.fdroid.fdroid", 700);
    wait_for("up", || ime.log.lock().unwrap().contains(&"visible 9 700".to_string()).then_some(()));
    start_input(b, 6, "org.fdroid.fdroid", 0x8001, 0x2000003);
    start_input(b, 7, "org.fdroid.fdroid", 0x81, 0x6); // a password field
    let c = &rig.shell().wait_call("ShowForApp", 2)[1];
    assert_eq!(c.s(1), "password");
    assert_eq!(shows(), 2);

    // the shell takes the keyboard down without saying Hidden (the user changed windows in the shell): nothing is up any more
    rig.shell().emit_inset("waydroid.org.fdroid.fdroid", 0);
    wait_for("down", || ime.log.lock().unwrap().contains(&"hidden 9".to_string()).then_some(()));
    // a stale request must not bring it back with the next window: not now (the shell said it is down but a request may still be on its way) ...
    std::thread::sleep(Duration::from_millis(500)); // longer than keyboard_show_pending
    start_input(b, 8, "com.google.android.permissioncontroller", 0, 0);
    start_input(b, 9, "org.fdroid.fdroid", 0, 0);
    start_input(b, 10, "org.fdroid.fdroid", 0x1, 0); // a field of another type
    ShellKeyboard::hide(&**b, ShowHideReason::HideSoftInput, None);
    rig.shell().wait_call("HideForApp", 2);
    assert_eq!(shows(), 2, "a keyboard that is not up is not raised by a startInput");
    assert_eq!(hides(), 2);
    rig.bridge.shutdown();
}

/// The shell may not have focused the app's window when the first `ShowForApp` arrives ("none is focused; ignored"): the ask is repeated until
/// the shell's `Inset` says the keyboard is up, never beyond `keyboard_show_pending`, and not after a hide.
#[test]
fn show_for_app_is_repeated_until_the_shell_has_the_window_focused() {
    let Some(rig) = Rig::new_with_retry(Duration::from_millis(20), Duration::from_millis(1500), Duration::from_millis(100)) else { return };
    let ime = Arc::new(FakeIme::default());
    rig.bridge.attach_ime(ime.clone());
    let b = &rig.bridge.clone();
    ShellKeyboard::bind(&**b, ImeToken(9), "com.rubisco.shell/.Keyboard", 0);

    // the order the service uses: startInput, then the show; the shell ignores the first asks (its focus is a moment behind)
    start_input(b, 1, APP, 0x1, 0);
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    let calls = rig.shell().wait_call("ShowForApp", 3);
    assert!(calls.iter().all(|c| (c.s(0).as_str(), c.s(1).as_str()) == (APP_ID, "normal")), "every ask names the field's app and layout");
    // the window gets the focus and the keyboard comes up: the asks stop
    rig.shell().emit_inset(APP_ID, 700);
    wait_for("up", || ime.log.lock().unwrap().contains(&"visible 9 700".to_string()).then_some(()));
    std::thread::sleep(Duration::from_millis(250));
    let n = rig.shell().calls("ShowForApp").len();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.shell().calls("ShowForApp").len(), n, "no ask after the keyboard is up");

    // a keyboard that never comes up is asked for only inside the pending window
    rig.shell().emit_inset(APP_ID, 0);
    ShellKeyboard::hide(&**b, ShowHideReason::HideSoftInput, None);
    rig.shell().wait_call("HideForApp", 1);
    rig.shell().clear();
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    rig.shell().wait_call("ShowForApp", 3);
    std::thread::sleep(Duration::from_millis(1800));
    let n = rig.shell().calls("ShowForApp").len();
    assert!(n <= 16, "bounded by keyboard_show_pending: {n}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.shell().calls("ShowForApp").len(), n, "nothing after keyboard_show_pending");

    // a hide ends the asks at once
    rig.shell().clear();
    ShellKeyboard::show(&**b, ShowHideReason::ShowSoftInput, None);
    rig.shell().wait_call("ShowForApp", 1);
    ShellKeyboard::hide(&**b, ShowHideReason::HideSoftInput, None);
    rig.shell().wait_call("HideForApp", 1);
    std::thread::sleep(Duration::from_millis(100));
    let n = rig.shell().calls("ShowForApp").len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.shell().calls("ShowForApp").len(), n, "no ask after a hide");
    rig.bridge.shutdown();
}

#[test]
fn the_keyboard_bridge_drives_the_real_ime_service() {
    use rbsvc_ime::{Hooks, ImeSvc, ThreadScheduler};
    let Some(rig) = Rig::new() else { return };
    let svc = ImeSvc::new(rbime::ImeConfig::default(), Hooks::new(ThreadScheduler::new()));
    rig.bridge.attach_ime(svc.clone());
    // the same value the composition passes as `Arc<dyn ShellKeyboard>` is the bridge itself
    let kb: Arc<dyn ShellKeyboard> = rig.bridge.clone();
    kb.bind(ImeToken(1), "x", 0);
    kb.show(ShowHideReason::ShowSoftInput, None);
    rig.shell().wait_call("ShowForApp", 1);
    rig.bridge.shutdown();
}

// =============================================================================================
// prompts
// =============================================================================================

#[test]
fn permission_install_uninstall_and_vpn_prompts_are_answered_into_the_cores() {
    let Some(mut rig) = Rig::new() else { return };
    let answers = Arc::new(FakeAnswers::default());
    rig.bridge.attach_answers(answers.clone());
    let b = &rig.bridge.clone();

    // a runtime permission request
    PermissionPrompt::request_permissions(&**b, 5, APP, 0, &["android.permission.CAMERA".into(), "android.permission.RECORD_AUDIO".into()]);
    let c = &rig.shell().wait_call("RequestPermissions", 1)[0];
    assert_eq!((c.path.as_str(), c.iface.as_str()), ("/com/rubisco/Shell/Prompt", "com.rubisco.Shell.Prompt"));
    let id = c.body[0].as_u64().unwrap();
    assert_eq!(c.s(1), APP);
    assert_eq!(c.body[3].as_string_array().unwrap(), ["android.permission.CAMERA", "android.permission.RECORD_AUDIO"]);

    let answer = |id: u64, ds: &[(&str, &str)]| {
        rig.shell().call_android(
            "/com/rubisco/Android/Prompt",
            "com.rubisco.Android.Prompt",
            "AnswerPermissions",
            vec![
                Value::t(id),
                Value::Array(
                    rbshell::dbus::Type::Struct(vec![rbshell::dbus::Type::Str, rbshell::dbus::Type::Str]),
                    ds.iter().map(|(p, d)| Value::Struct(vec![Value::s(*p), Value::s(*d)])).collect(),
                ),
            ],
        )
    };
    // a decision we do not know is refused and leaves the prompt open
    assert_eq!(answer(id, &[("android.permission.CAMERA", "maybe")]).unwrap_err().remote_name(), Some("org.freedesktop.DBus.Error.InvalidArgs"));
    assert_eq!(answer(id, &[("android.permission.CAMERA", "allow"), ("android.permission.RECORD_AUDIO", "deny_forever")]).unwrap().body, vec![Value::b(true)]);
    assert_eq!(
        answers.log.lock().unwrap().clone(),
        vec![format!("perm 5 {:?}", [("android.permission.CAMERA".to_string(), PermissionDecision::Grant), ("android.permission.RECORD_AUDIO".to_string(), PermissionDecision::DenyAndDontAskAgain)])]
    );
    // answering twice does nothing
    assert_eq!(answer(id, &[("android.permission.CAMERA", "allow")]).unwrap().body, vec![Value::b(false)]);
    assert_eq!(answers.log.lock().unwrap().len(), 1);
    assert!(b.pending_prompts().is_empty());

    // install confirmation (accepted), uninstall (refused), a closed dialog counts as a refusal
    answers.log.lock().unwrap().clear();
    ShellPrompt::request_user_confirmation(
        &**b,
        &rbpm::host::ConfirmationRequest {
            session_id: 31,
            kind: rbpm::host::ConfirmationKind::Install { pre_approval: false, package_name: Some("com.example.new".into()), app_label: Some("New App".into()), is_update: false, requester_package: "org.fdroid.fdroid".into(), requester_uid: 10050, apk_path: None },
        },
    );
    ShellPrompt::request_user_confirmation(
        &**b,
        &rbpm::host::ConfirmationRequest { session_id: 32, kind: rbpm::host::ConfirmationKind::Uninstall { package_name: "com.example.old".into(), requester_package: "org.fdroid.fdroid".into(), all_users: false } },
    );
    b.request_vpn_consent("org.wireguard.android", 0);
    let inst = &rig.shell().wait_call("RequestInstall", 1)[0];
    assert_eq!((inst.s(1).as_str(), inst.s(2).as_str(), inst.body[3].as_bool(), inst.s(4).as_str()), ("com.example.new", "New App", Some(false), "org.fdroid.fdroid"));
    let uninst = &rig.shell().wait_call("RequestUninstall", 1)[0];
    assert_eq!((uninst.s(1).as_str(), uninst.body[4].as_bool()), ("com.example.old", Some(false)));
    let vpn = &rig.shell().wait_call("RequestVpn", 1)[0];
    assert_eq!(vpn.s(1), "org.wireguard.android");
    let confirm = |id: u64, ok: bool| rig.shell().call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "AnswerConfirmation", vec![Value::t(id), Value::b(ok)]).unwrap();
    assert_eq!(confirm(inst.body[0].as_u64().unwrap(), true).body, vec![Value::b(true)]);
    assert_eq!(confirm(uninst.body[0].as_u64().unwrap(), false).body, vec![Value::b(true)]);
    // a withdrawn session closes its dialog (`ShellPrompt::cancel_user_confirmation`); unknown ids and answered ones are ignored
    ShellPrompt::request_user_confirmation(
        &**b,
        &rbpm::host::ConfirmationRequest {
            session_id: 33,
            kind: rbpm::host::ConfirmationKind::Install { pre_approval: false, package_name: Some("com.example.gone".into()), app_label: None, is_update: false, requester_package: "org.fdroid.fdroid".into(), requester_uid: 10050, apk_path: None },
        },
    );
    let gone = rig.shell().wait_call("RequestInstall", 2)[1].body[0].as_u64().unwrap();
    let cancels = rig.shell().calls("Cancel").len();
    ShellPrompt::cancel_user_confirmation(&**b, 999);
    ShellPrompt::cancel_user_confirmation(&**b, 31);
    ShellPrompt::cancel_user_confirmation(&**b, 32);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.shell().calls("Cancel").len(), cancels, "nothing open for those ids");
    ShellPrompt::cancel_user_confirmation(&**b, 33);
    let c = &rig.shell().wait_call("Cancel", cancels + 1)[cancels];
    assert_eq!(c.body[0].as_u64(), Some(gone));
    assert_eq!(confirm(gone, true).body, vec![Value::b(false)], "closed: no longer answerable");
    // the dialog names the APK (not the installer's label, not the package) and carries its icon as a PNG the shell can read; both are gone with the dialog
    ShellPrompt::request_user_confirmation(
        &**b,
        &rbpm::host::ConfirmationRequest {
            session_id: 34,
            kind: rbpm::host::ConfirmationKind::Install {
                pre_approval: false,
                package_name: Some(APP.into()),
                app_label: Some("Installer's label".into()),
                is_update: false,
                requester_package: "org.fdroid.fdroid".into(),
                requester_uid: 10050,
                apk_path: Some(fixture("MyFirstApp.apk").to_string_lossy().into_owned()),
            },
        },
    );
    let with_apk = &rig.shell().wait_call("RequestInstall", 3)[2];
    assert_eq!(with_apk.s(2), "My First App");
    let icon = with_apk.body[5].as_dict().unwrap().into_iter().find(|(k, _)| k == "icon").map(|(_, v)| v.as_str().unwrap().to_string()).expect("an icon option");
    assert!(icon.ends_with(".png") && std::fs::read(&icon).unwrap().starts_with(b"\x89PNG"), "{icon}");
    ShellPrompt::cancel_user_confirmation(&**b, 34);
    rig.shell().wait_call("Cancel", cancels + 2);
    assert!(!Path::new(&icon).exists(), "the preview icon is removed with the dialog");
    // a permission prompt cannot be answered as a confirmation
    PermissionPrompt::request_permissions(&**b, 6, APP, 0, &["android.permission.CAMERA".into()]);
    let p6 = rig.shell().wait_call("RequestPermissions", 2)[1].body[0].as_u64().unwrap();
    assert_eq!(confirm(p6, true).body, vec![Value::b(false)]);
    // the VPN dialog closed without an answer: not granted
    let dismiss = |id: u64| rig.shell().call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "Dismiss", vec![Value::t(id)]).unwrap();
    assert_eq!(dismiss(vpn.body[0].as_u64().unwrap()).body, vec![Value::b(true)]);
    assert_eq!(dismiss(p6).body, vec![Value::b(true)]);
    assert_eq!(
        answers.log.lock().unwrap().clone(),
        vec!["install 31 true", "uninstall 32 false", "vpn org.wireguard.android 0 false", "perm-cancel 6"]
    );

    // a prompt nobody answered survives a shell restart and is asked again
    PermissionPrompt::request_permissions(&**b, 9, "com.example.other", 0, &["android.permission.READ_CONTACTS".into()]);
    rig.shell().wait_call("RequestPermissions", 3);
    rig.restart_shell();
    let again = &rig.shell().wait_call("RequestPermissions", 1)[0];
    assert_eq!((again.s(1).as_str(), again.body[3].as_string_array().unwrap()), ("com.example.other", vec!["android.permission.READ_CONTACTS".to_string()]));
    // a withdrawn request is cancelled at the shell
    rig.bridge.cancel_permission_request(9);
    rig.shell().wait_call("Cancel", 1);
    assert!(rig.bridge.pending_prompts().is_empty());

    // an impostor cannot grant permissions
    PermissionPrompt::request_permissions(&**b, 10, "com.example.other", 0, &["android.permission.READ_CONTACTS".into()]);
    let pid = rig.shell().wait_call("RequestPermissions", 2)[1].body[0].as_u64().unwrap();
    let evil = FakeImpostor::new(&rig.bus.address);
    let e = evil
        .bus
        .call(rbshell::dbus::Message::method_call("com.rubisco.Android", "/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "Dismiss").with_body(vec![Value::t(pid)]), None)
        .unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    assert_eq!(rig.bridge.pending_prompts().len(), 1);
    rig.bridge.shutdown();
}

// =============================================================================================
// privacy
// =============================================================================================

struct FakeSource(Mutex<Vec<PrivacyUse>>);
impl PrivacySource for FakeSource {
    fn active_uses(&self) -> Vec<PrivacyUse> {
        self.0.lock().unwrap().clone()
    }
}
fn use_of(sensor: &str, pkg: &str, label: &str) -> PrivacyUse {
    PrivacyUse { sensor: sensor.into(), package: pkg.into(), label: label.into() }
}

#[test]
fn privacy_reports_are_sent_on_change_renewed_while_active_and_cleared() {
    let Some(mut rig) = Rig::new() else { return };
    let src = Arc::new(FakeSource(Mutex::new(vec![])));
    rig.bridge.set_privacy_source(src.clone());
    std::thread::sleep(Duration::from_millis(150));
    assert!(rig.shell().calls("SetUses").is_empty(), "nothing in use: nothing said");

    *src.0.lock().unwrap() = vec![use_of("microphone", "org.example.rec", "Recorder"), use_of("camera", "org.example.cam", "Camera")];
    let first = &rig.shell().wait_call("SetUses", 1)[0];
    assert_eq!((first.path.as_str(), first.iface.as_str(), first.s(0).as_str()), ("/com/rubisco/Shell/Privacy", "com.rubisco.Shell.Privacy", "android"));
    let rows: Vec<Vec<String>> = first.body[1].as_array().unwrap().iter().map(|r| r.as_struct().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()).collect();
    assert_eq!(rows, vec![vec!["camera", "org.example.cam", "Camera"], vec!["microphone", "org.example.rec", "Recorder"]]);

    // unchanged but active: renewed within the shell's 25 s lease (here every 200 ms)
    std::thread::sleep(Duration::from_millis(900));
    let n = rig.shell().calls("SetUses").len();
    assert!((3..=8).contains(&n), "renewals: {n}");

    // a new shell holds nothing: it is told at once
    rig.restart_shell();
    assert_eq!(rig.shell().wait_call("SetUses", 1)[0].body[1].as_array().unwrap().len(), 2);

    // it stops: one empty report, then silence
    *src.0.lock().unwrap() = vec![];
    let calls = wait_for("the empty report", || rig.shell().calls("SetUses").into_iter().find(|c| c.body[1].as_array().unwrap().is_empty()));
    assert_eq!(calls.s(0), "android");
    let n = rig.shell().calls("SetUses").len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.shell().calls("SetUses").len(), n, "nothing more once it is empty");

    // shutdown clears what is still showing
    *src.0.lock().unwrap() = vec![use_of("location", "org.example.maps", "Maps")];
    wait_for("location", || rig.shell().calls("SetUses").last().filter(|c| c.body[1].as_array().unwrap().len() == 1).map(|_| ()));
    rig.bridge.shutdown();
    wait_for("cleared at shutdown", || rig.shell().calls("SetUses").last().filter(|c| c.body[1].as_array().unwrap().is_empty()).map(|_| ()));
}

#[test]
fn an_active_op_push_replaces_the_poll() {
    use rbsvc_perm::ActiveOpsObserver;
    // the poll is an hour: only the push can make the bridge look
    let Some(rig) = Rig::new_with_poll(Duration::from_secs(3600)) else { return };
    let src = Arc::new(FakeSource(Mutex::new(vec![])));
    rig.bridge.set_privacy_source(src.clone());
    std::thread::sleep(Duration::from_millis(200));
    assert!(rig.shell().calls("SetUses").is_empty());
    *src.0.lock().unwrap() = vec![use_of("camera", "org.example.cam", "Camera")];
    std::thread::sleep(Duration::from_millis(300));
    assert!(rig.shell().calls("SetUses").is_empty(), "no push, no poll: unseen");
    // an op that is no sensor (OP_VIBRATE = 28) is not a reason to look
    rig.bridge.op_active_changed(28, 10001, "org.example.cam", None, true);
    std::thread::sleep(Duration::from_millis(300));
    assert!(rig.shell().calls("SetUses").is_empty());
    // the camera op (26) starting is
    rig.bridge.op_active_changed(26, 10001, "org.example.cam", None, true);
    let first = &rig.shell().wait_call("SetUses", 1)[0];
    assert_eq!(first.body[1].as_array().unwrap().len(), 1);
    // and finishing it: the empty report at once
    *src.0.lock().unwrap() = vec![];
    rig.bridge.op_active_changed(26, 10001, "org.example.cam", None, false);
    wait_for("the empty report", || rig.shell().calls("SetUses").into_iter().find(|c| c.body[1].as_array().unwrap().is_empty()));
    rig.bridge.shutdown();
}

#[test]
fn vpn_consent_runs_from_rbnet_through_the_shell_dialog_and_back() {
    use rbshell::core::CoreAnswers;
    use rbsvc_net::{NetOptions, NetSystem, OpenEnv, RecordingSink};
    let Some(rig) = Rig::new() else { return };
    let env = Arc::new(OpenEnv::default());
    env.add_package("org.wireguard.android", 10_060);
    let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), None, NetOptions::default());
    sys.set_vpn_consent_prompt(rig.bridge.clone());
    rig.bridge.attach_answers(rbshell::bridge::answers(CoreAnswers { vpn: Some(sys.clone()), ..CoreAnswers::default() }));
    let app = rbnet::host::Caller::new(10_060, 100, "org.wireguard.android");
    let prepare = || sys.with_core(|c, h| c.cs.prepare_vpn(h, &app, Some("org.wireguard.android"), None, 0).unwrap());
    // VpnService.prepare(): not consented, the shell is asked
    assert!(!prepare());
    let req = &rig.shell().wait_call("RequestVpn", 1)[0];
    assert_eq!(req.s(1), "org.wireguard.android");
    // the user taps OK on the shell's dialog: the consent reaches rbnet and prepare() is true
    let ok = rig.shell().call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "AnswerConfirmation", vec![Value::t(req.body[0].as_u64().unwrap()), Value::b(true)]).unwrap();
    assert_eq!(ok.body, vec![Value::b(true)]);
    assert!(prepare(), "consent recorded by the answer");
    rig.bridge.shutdown();
}

#[test]
fn package_ops_map_to_sensors() {
    use rbperm::appops::{AttributedOpEntry, OpEntry, PackageOps};
    let running = AttributedOpEntry { tag: None, is_running: true, accesses: Default::default(), rejects: Default::default() };
    let idle = AttributedOpEntry { is_running: false, ..running.clone() };
    let ops = vec![
        PackageOps { package_name: "a.cam".into(), uid: 10001, ops: vec![OpEntry { op: 26, mode: 0, attributed: vec![running.clone()] }, OpEntry { op: 27, mode: 0, attributed: vec![idle.clone()] }] },
        PackageOps { package_name: "b.maps".into(), uid: 10002, ops: vec![OpEntry { op: 0, mode: 0, attributed: vec![running.clone()] }, OpEntry { op: 1, mode: 0, attributed: vec![running.clone()] }, OpEntry { op: 70, mode: 0, attributed: vec![running] }] },
    ];
    let labels = rbshell::labels::StaticLabels::default();
    labels.set("b.maps", "Maps");
    let uses = rbshell::privacy::uses_from_package_ops(&ops, &labels);
    assert_eq!(uses, vec![use_of("camera", "a.cam", "a.cam"), use_of("location", "b.maps", "Maps")], "coarse+fine location are one use; idle and other ops are not shown");
}

// =============================================================================================
// the bus drops
// =============================================================================================

#[test]
fn the_bridge_reconnects_when_the_bus_drops_and_everything_works_again() {
    let Some(mut rig) = Rig::new() else { return };
    let ime = Arc::new(FakeIme::default());
    rig.bridge.attach_ime(ime.clone());
    let answers = Arc::new(FakeAnswers::default());
    rig.bridge.attach_answers(answers.clone());
    let (core, core_log) = notif_shell();
    rig.bridge.attach_notifications(core);
    rig.shell().wait_call("SetAndroidBridge", 1);
    let gen0 = rig.bridge.bus().generation();

    // state that must survive: a live notification, a pending prompt, a keyboard that is up
    ShellSink::posted(&*rig.bridge, &notification("k", "kept"), &RankingUpdate::default());
    rig.shell().wait_call("Notify", 1);
    PermissionPrompt::request_permissions(&*rig.bridge, 3, APP, 0, &["android.permission.CAMERA".into()]);
    rig.shell().wait_call("RequestPermissions", 1);
    ShellKeyboard::bind(&*rig.bridge, ImeToken(2), "x", 0);
    start_input(&rig.bridge, 4, APP, 1, 0);
    ShellKeyboard::show(&*rig.bridge, ShowHideReason::ShowSoftInput, None);
    rig.shell().wait_call("ShowForApp", 1);

    // the whole bus goes away and comes back; a new shell appears on it
    let old = rig.shell.take().unwrap();
    drop(old);
    rig.bus.restart();
    wait_for("the bridge to reconnect", || (rig.bridge.bus().generation() > gen0 && rig.bridge.bus().is_connected()).then_some(()));
    rig.shell = Some(FakeShell::start(&rig.bus.address));
    rig.settle();

    // the new shell is told everything again: the notification, the prompt, the keyboard
    assert_eq!(rig.shell().wait_call("Notify", 1)[0].body[3].as_str(), Some("kept"));
    rig.shell().wait_call("SetAndroidBridge", 1);
    assert_eq!(rig.shell().wait_call("RequestPermissions", 1)[0].s(1), APP);
    assert_eq!(rig.shell().wait_call("ShowForApp", 1)[0].s(0), APP_ID);
    // and its signals and calls reach us again (match rules, the owned name, the exported objects were restored)
    let id = wait_for("a fresh id", || rig.bridge.notifications().shell_id_of("k"));
    rig.shell().emit_action(id, "default");
    wait_for("click after reconnect", || core_log.lock().unwrap().iter().any(|l| l.starts_with("clicked")).then_some(()));
    rig.shell().emit_inset(APP_ID, 640);
    wait_for("inset after reconnect", || ime.log.lock().unwrap().contains(&"visible 2 640".to_string()).then_some(()));
    let pid = rig.bridge.pending_prompts()[0].0;
    let r = rig.shell().call_android("/com/rubisco/Android/Prompt", "com.rubisco.Android.Prompt", "Dismiss", vec![Value::t(pid)]).unwrap();
    assert_eq!(r.body, vec![Value::b(true)]);
    rig.bridge.shutdown();
}

// =============================================================================================
// input transport
// =============================================================================================

#[derive(Default)]
struct RecSink {
    motions: Mutex<Vec<rbinput::event::NotifyMotionArgs>>,
    keys: Mutex<Vec<rbinput::event::NotifyKeyArgs>>,
    rotations: Mutex<Vec<i32>>,
    hello: Mutex<Vec<String>>,
}
impl rbshell::input::InputSink for RecSink {
    fn motion(&self, a: rbinput::event::NotifyMotionArgs) {
        self.motions.lock().unwrap().push(a);
    }
    fn key(&self, a: rbinput::event::NotifyKeyArgs) {
        self.keys.lock().unwrap().push(a);
    }
    fn rotation(&self, d: i32) {
        self.rotations.lock().unwrap().push(d);
    }
    fn client_connected(&self, n: &str) {
        self.hello.lock().unwrap().push(n.into());
    }
}

#[test]
fn the_input_socket_carries_touch_key_and_rotation_events() {
    use rbinput::consts::*;
    use rbinput::event::{NotifyKeyArgs, NotifyMotionArgs};
    let dir = std::env::temp_dir().join(format!("rbshell-input-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sock = dir.join("rt/input.sock");
    let sink = Arc::new(RecSink::default());
    let server = rbshell::input::InputServer::start(&sock, sink.clone(), None).unwrap();
    assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode_bits() & 0o777, 0o600);
    // a second server on a live socket is refused; a stale file is replaced
    assert!(rbshell::input::InputServer::start(&sock, sink.clone(), None).is_err());

    let mut c = rbshell::input::InputClient::connect(&sock, "test-compositor").unwrap();
    let down = NotifyMotionArgs::touch(1_000, 4, 0, AMOTION_EVENT_ACTION_DOWN, 1_000, &[(0, 540.0, 1200.5)]);
    let mv = NotifyMotionArgs::touch(2_000, 4, 0, AMOTION_EVENT_ACTION_MOVE, 1_000, &[(0, 541.0, 1190.0)]);
    let up = NotifyMotionArgs::touch(3_000, 4, 0, AMOTION_EVENT_ACTION_UP, 1_000, &[(0, 541.0, 1190.0)]);
    for m in [&down, &mv, &up] {
        c.motion(m).unwrap();
    }
    c.key(&NotifyKeyArgs::key(4_000, 2, AKEY_EVENT_ACTION_DOWN, 66, 0)).unwrap();
    c.rotation(90).unwrap();
    c.ping().unwrap(); // everything above has been read when this returns
    assert_eq!(sink.hello.lock().unwrap().clone(), ["test-compositor"]);
    let ms = sink.motions.lock().unwrap().clone();
    assert_eq!(ms.len(), 3);
    assert_eq!((ms[0].action, ms[0].event_time, ms[0].coords[0].x(), ms[0].coords[0].y()), (AMOTION_EVENT_ACTION_DOWN, 1_000, 540.0, 1200.5));
    assert_eq!(ms[2].action, AMOTION_EVENT_ACTION_UP);
    assert_eq!(sink.keys.lock().unwrap().len(), 1);
    assert_eq!(sink.keys.lock().unwrap()[0].key_code, 66);
    assert_eq!(sink.rotations.lock().unwrap().clone(), vec![90]);
    assert_eq!(server.events(), 4);

    // a client that does not say HELLO first, or sends garbage, is dropped; the server lives on
    {
        use std::io::{Read, Write};
        let mut raw = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        raw.write_all(&rbshell::input::Frame::Rotation(90).encode()).unwrap();
        let mut b = [0u8; 1];
        assert_eq!(raw.read(&mut b).unwrap_or(0), 0, "closed");
        let mut raw = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        raw.write_all(&[0xff, 0xff, 0xff, 0x7f, 1, 2, 3]).unwrap();
        assert_eq!(raw.read(&mut b).unwrap_or(0), 0);
    }
    let mut c2 = rbshell::input::InputClient::connect(&sock, "second").unwrap();
    c2.ping().unwrap();
    assert_eq!(sink.rotations.lock().unwrap().len(), 1, "the refused client delivered nothing");

    // stopping the server hangs up on its clients and removes the socket
    server.stop();
    assert!(!sock.exists());
    assert!(c.ping().is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

trait ModeBits {
    fn mode_bits(&self) -> u32;
}
impl ModeBits for std::fs::Permissions {
    fn mode_bits(&self) -> u32 {
        std::os::unix::fs::PermissionsExt::mode(self)
    }
}

// =============================================================================================
// rbam
// =============================================================================================

struct FakeControl(Mutex<Vec<String>>);
impl rbshell::rbam::AppControl for FakeControl {
    fn launch(&self, p: &str) -> Result<i32, String> {
        self.0.lock().unwrap().push(format!("launch {p}"));
        Ok(0)
    }
    fn start_component(&self, p: &str, c: &str) -> Result<i32, String> {
        self.0.lock().unwrap().push(format!("component {p}/{c}"));
        Ok(0)
    }
    fn close(&self, p: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("close {p}"));
        Ok(())
    }
    fn rotation(&self, d: i32) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("rotation {d}"));
        Ok(())
    }
}

#[test]
fn rbam_over_dbus_drives_the_apps_object() {
    let Some(rig) = Rig::new() else { return };
    let control = Arc::new(FakeControl(Mutex::new(vec![])));
    rig.bridge.export_apps(control.clone());
    let run = |argv0: &str, a: &[&str]| rbshell::rbam::run(argv0, ["--via", "dbus", "--bus", rig.bus.address.as_str()].iter().chain(a.iter()).map(|s| s.to_string()).collect());
    assert_eq!(run("rbam", &["start", APP]), 0);
    assert_eq!(run("rbandroid", &["launch", "org.fdroid.fdroid/.MainActivity"]), 0);
    assert_eq!(run("rbandroid", &["close", APP]), 0);
    assert_eq!(run("rbandroid", &["rotation", "270"]), 0);
    assert_eq!(control.0.lock().unwrap().clone(), vec!["launch com.example.myfirstapp", "component org.fdroid.fdroid/.MainActivity", "close com.example.myfirstapp", "rotation 270"]);
    // bad input is refused by the object, not passed on
    assert_eq!(run("rbam", &["start", "not a package"]), 1);
    assert_eq!(run("rbam", &["rotation", "45"]), 1);
    assert_eq!(control.0.lock().unwrap().len(), 4);
    // usage errors
    assert_eq!(run("rbam", &["frobnicate"]), 2);
    // compat spellings that need no Android
    assert_eq!(run("rbandroid", &["start"]), 0);
    // `auto` finds the bus transport by itself
    assert_eq!(rbshell::rbam::run("rbam", ["--bus", rig.bus.address.as_str(), "close", APP].iter().map(|s| s.to_string()).collect()), 0);
    assert_eq!(control.0.lock().unwrap().len(), 5);
    rig.bridge.shutdown();
}

/// A servicemanager + `activity_task` + `activity` that record what `rbam` sends over binder.
struct MockCm {
    atm: SpIBinder,
    am: SpIBinder,
}
impl Remotable for MockCm {
    fn descriptor(&self) -> String {
        "android.os.IServiceManager".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32) -> i32 {
        assert_eq!(code, 1, "getService");
        assert!(data.enforce_interface("android.os.IServiceManager"));
        let name = data.read_str16().unwrap();
        reply.write_no_exception();
        match name.as_str() {
            "activity_task" => reply.write_strong_binder(Some(&self.atm)),
            "activity" => reply.write_strong_binder(Some(&self.am)),
            _ => reply.write_strong_binder(None),
        }
        0
    }
}
struct Recorder(&'static str, Arc<Mutex<Vec<String>>>);
impl Remotable for Recorder {
    fn descriptor(&self) -> String {
        self.0.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32) -> i32 {
        assert!(data.enforce_interface(self.0));
        let line = if self.0 == "android.app.IActivityTaskManager" {
            assert!(data.read_strong_binder().unwrap().is_none());
            let pkg = data.read_str16().unwrap();
            assert!(data.read_string16().unwrap().is_none());
            let intent: Option<rbabi_intent::Intent> = rbbinder::parcelable::read_typed_object(data).unwrap();
            let i = intent.unwrap();
            format!(
                "startActivity {code} {pkg} action={:?} launcher={} pkg={:?} comp={:?} flags={:#x}",
                i.action,
                i.has_category("android.intent.category.LAUNCHER"),
                i.package,
                i.component.as_ref().map(|c| format!("{}/{}", c.package_name(), c.class_name())),
                i.flags
            )
        } else {
            format!("forceStopPackage {code} {}", data.read_str16().unwrap())
        };
        self.1.lock().unwrap().push(line);
        reply.write_no_exception();
        reply.write_i32(0);
        0
    }
}

#[test]
fn rbam_over_binder_sends_what_am_start_sends() {
    let log = Arc::new(Mutex::new(vec![]));
    let cm = SpIBinder::new_local(MockCm {
        atm: SpIBinder::new_local(Recorder("android.app.IActivityTaskManager", log.clone())),
        am: SpIBinder::new_local(Recorder("android.app.IActivityManager", log.clone())),
    });
    use rbshell::rbam::AppControl;
    let am = rbshell::rbam::BinderAm::new(cm);
    assert_eq!(am.launch("org.fdroid.fdroid").unwrap(), 0);
    assert_eq!(am.start_component("org.fdroid.fdroid", ".MainActivity").unwrap(), 0);
    am.close("org.fdroid.fdroid").unwrap();
    let l = log.lock().unwrap().clone();
    assert_eq!(
        l[0],
        "startActivity 1 com.android.shell action=Some(\"android.intent.action.MAIN\") launcher=true pkg=Some(\"org.fdroid.fdroid\") comp=None flags=0x10000000"
    );
    assert!(l[1].contains("comp=Some(\"org.fdroid.fdroid/org.fdroid.fdroid.MainActivity\")"), "{}", l[1]);
    assert_eq!(l[2], "forceStopPackage 90 org.fdroid.fdroid");
}

#[test]
fn rbam_command_lines() {
    use rbshell::rbam::{parse_command, Cmd};
    let p = |compat, a: &[&str]| parse_command(compat, &a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(p(false, &["start", "a.b"]).unwrap(), Cmd::Launch("a.b".into()));
    assert_eq!(p(true, &["launch", "a.b"]).unwrap(), Cmd::Launch("a.b".into()));
    assert_eq!(p(false, &["start", "a.b/.C"]).unwrap(), Cmd::Component("a.b".into(), ".C".into()));
    assert_eq!(p(false, &["force-stop", "a.b"]).unwrap(), Cmd::Close("a.b".into()));
    assert_eq!(p(true, &["rotation", "90"]).unwrap(), Cmd::Rotation(90));
    assert_eq!(p(true, &["install", "x.apk"]).unwrap(), Cmd::Install("x.apk".into()));
    assert!(matches!(p(true, &["start"]).unwrap(), Cmd::Noop(_)));
    assert!(p(false, &["start"]).is_err(), "`rbam start` needs a package; only the rbandroid spelling means 'Android up'");
    assert!(p(false, &["rotation", "x"]).is_err());
    assert!(p(false, &["rotation"]).is_err(), "the compositor cannot be asked: degrees are required");
}

// =============================================================================================
// the seams are all implemented by the one object
// =============================================================================================

#[test]
fn the_bridge_is_every_shell_trait_object() {
    fn assert_all(b: Arc<ShellBridge>) {
        let _: Arc<dyn ShellHost> = b.clone();
        let _: Arc<dyn ShellTasks> = b.clone();
        let _: Arc<dyn ShellSink> = b.clone();
        let _: Arc<dyn ShellKeyboard> = b.clone();
        let _: Arc<dyn ShellPrompt> = b.clone();
        let _: Arc<dyn PermissionPrompt> = b.clone();
    }
    let _ = assert_all;
    // and a bridge with no bus at all is a working no-op object
    let b = ShellBridge::connect(ShellConfig { bus_address: Some("unix:path=/nonexistent/none".into()), ..ShellConfig::default() });
    b.request_permissions(1, "a.b", 0, &["p".into()]);
    ShellKeyboard::show(&*b, ShowHideReason::ShowSoftInput, None);
    ShellSink::posted(&*b, &notification("k", "t"), &RankingUpdate::default());
    b.task_created(1, Some(&ComponentName::new("a.b", "a.b.C")), None, true, 0);
    assert_eq!(b.pending_prompts().len(), 1, "a prompt is kept until there is a shell to show it");
    b.shutdown();
}

#[test]
fn the_pip_window_is_announced_with_hints_on_its_own_app_id_and_cleared_when_it_ends() {
    use rbshell_api::{PipAction, PipWindow};
    let Some(mut rig) = Rig::new() else { return };
    rig.bridge.task_created(9, Some(&ComponentName::new(APP, "com.example.myfirstapp.MainActivity")), None, true, 0);
    let w = PipWindow {
        task: 9,
        package: APP.into(),
        bounds: [600, 1500, 1040, 1750],
        aspect: 16.0 / 9.0,
        title: Some("Now playing".into()),
        subtitle: None,
        actions: vec![PipAction { index: 0, title: "Pause".into(), description: "Pause playback".into(), enabled: true, show_icon: true, icon: Some(std::sync::Arc::new(rbshell_api::PipIcon { width: 2, height: 2, rgba: vec![255; 16] })) }],
        close_action: None,
        stashed: false,
        detached: false,
    };
    rig.bridge.pip_changed(9, Some(&w));
    let c = &rig.shell().wait_call("SetWindowHints", 1)[0];
    let pip_id = format!("{APP_ID}.pip");
    assert_eq!((c.path.as_str(), c.iface.as_str(), c.s(0)), ("/com/rubisco/Shell/Display", "com.rubisco.Shell.Display", pip_id.clone()));
    let d = c.body[1].as_dict().unwrap();
    let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    assert_eq!(get("pip").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(get("always_on_top").and_then(|v| v.as_bool()), Some(true));
    assert_eq!((get("x").and_then(|v| v.as_i32()), get("y").and_then(|v| v.as_i32()), get("w").and_then(|v| v.as_i32()), get("h").and_then(|v| v.as_i32())), (Some(600), Some(1500), Some(440), Some(250)));
    assert_eq!(get("title").and_then(|v| v.as_str()), Some("Now playing"));
    assert!(get("actions").is_some(), "the actions travel as a(usbbay)");
    // the shell asks for expand / close through our object only for a window we announced
    assert_eq!(rig.bridge.windows_pip_task(&pip_id), Some(9));
    assert_eq!(rig.bridge.windows_pip_task(APP_ID), Some(9), "the plain app id finds it too");
    assert_eq!(rig.bridge.windows_pip_task("waydroid.other"), None);
    // a restarted shell is told again
    rig.restart_shell();
    assert_eq!(rig.shell().wait_call("SetWindowHints", 1)[0].s(0), pip_id);
    // PiP ends
    rig.bridge.pip_changed(9, None);
    assert_eq!(rig.shell().wait_call("ClearWindowHints", 1)[0].s(0), pip_id);
    assert_eq!(rig.bridge.windows_pip_task(&pip_id), None);
}
