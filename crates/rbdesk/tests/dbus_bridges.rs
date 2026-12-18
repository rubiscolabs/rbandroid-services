//! MPRIS, the Linux launcher and the screencast portal on a PRIVATE session bus (never the user's), with python-dbus as an
//! independent MPRIS client and fakes of the portal, `systemd --user` and a D-Bus activatable application.
//!
//! Run on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbdesk --test dbus_bridges`
//! (inside the VM runner there is no dbus-daemon: the tests skip).

mod common;

use std::process::Command;
use std::sync::{Arc, Mutex};

use rbdesk::linux::{DbusLauncher, Handler, LaunchRequest, LinuxLauncher};
use rbdesk::mpris::{self, Command as MprisCmd, CommandSink, Metadata, Playback, Player, SessionState};
use rbdesk::screencast::{Outcome, PortalScreenCast, ScreenCastBridge};
use rbshell::dbus::*;

use common::wait_for;

#[derive(Default)]
struct Rec(Mutex<Vec<MprisCmd>>);
impl CommandSink for Rec {
    fn command(&self, c: MprisCmd) {
        self.0.lock().unwrap().push(c);
    }
}

fn state(title: &str, st: i32, pos: i64) -> SessionState {
    SessionState {
        package: "org.schabi.newpipe".into(),
        label: "NewPipe".into(),
        desktop_entry: "waydroid.org.schabi.newpipe".into(),
        active: true,
        metadata: Metadata { title: Some(title.into()), artist: Some("Artist".into()), album: Some("Album".into()), duration_ms: Some(180_000), media_id: Some("yt:1".into()), ..Default::default() },
        playback: Playback { state: st, position_ms: pos, update_time_ms: 1_000, speed: 1.0, actions: mpris::ACTION_PLAY | mpris::ACTION_PAUSE | mpris::ACTION_SKIP_TO_NEXT | mpris::ACTION_SEEK_TO },
    }
}

fn client(addr: &str) -> Bus {
    let b = Bus::connect(BusConfig::with_address(addr));
    assert!(b.wait_connected(std::time::Duration::from_secs(5)));
    b
}

fn call(b: &Bus, dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Result<Message, DbusError> {
    let mut m = Message::method_call(dest, path, iface, member);
    m.body = body;
    b.call(m, Some(std::time::Duration::from_secs(5)))
}

#[test]
fn a_media_session_is_an_mpris_player_that_commands_reach() {
    let bus = private_bus!();
    let rec = Arc::new(Rec::default());
    let player = Player::start(Some(&bus.address), state("Song One", mpris::STATE_PLAYING, 5_000), 0, rec.clone(), Arc::new(|| 3_000));
    let name = player.bus_name().to_string();
    assert_eq!(name, "org.mpris.MediaPlayer2.rbandroid.org_schabi_newpipe");
    let c = client(&bus.address);
    wait_for("the player name", || c.get_name_owner(&name).ok().flatten());
    // discovery the way playerctl does it: ListNames with the MPRIS prefix
    let names = call(&c, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", vec![]).unwrap();
    assert!(names.body[0].as_string_array().unwrap().contains(&name));
    // properties
    let all = call(&c, &name, mpris::PATH, mpris::IFACE_PROPS, "GetAll", vec![Value::s(mpris::IFACE_PLAYER)]).unwrap();
    let d = all.body[0].as_dict().unwrap();
    let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| (*v).clone()).unwrap();
    assert_eq!(get("PlaybackStatus").as_str(), Some("Playing"));
    assert_eq!(get("Position").as_i64(), Some(7_000_000), "5 s + the 2 s since the update, in microseconds");
    assert_eq!(get("CanGoNext").as_bool(), Some(true));
    assert_eq!(get("CanGoPrevious").as_bool(), Some(false));
    let md = get("Metadata");
    let md = md.as_dict().unwrap();
    assert_eq!(md.iter().find(|(k, _)| k == "xesam:title").unwrap().1.as_str(), Some("Song One"));
    let root = call(&c, &name, mpris::PATH, mpris::IFACE_PROPS, "Get", vec![Value::s(mpris::IFACE_ROOT), Value::s("Identity")]).unwrap();
    assert_eq!(root.body[0].as_str(), Some("NewPipe"));
    // commands
    for m in ["Play", "Pause", "PlayPause", "Next", "Previous", "Stop"] {
        call(&c, &name, mpris::PATH, mpris::IFACE_PLAYER, m, vec![]).unwrap();
    }
    call(&c, &name, mpris::PATH, mpris::IFACE_PLAYER, "Seek", vec![Value::x(10_000_000)]).unwrap();
    call(&c, &name, mpris::PATH, mpris::IFACE_ROOT, "Raise", vec![]).unwrap();
    let got = rec.0.lock().unwrap().clone();
    assert_eq!(got, vec![MprisCmd::Play, MprisCmd::Pause, MprisCmd::Pause, MprisCmd::Next, MprisCmd::Previous, MprisCmd::Stop, MprisCmd::SeekTo(17_000), MprisCmd::Raise]);
    // changes are announced
    let seen: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    c.subscribe(MatchRule::signal(mpris::IFACE_PROPS, "PropertiesChanged").path(mpris::PATH), move |m| s2.lock().unwrap().push(m.body.clone()));
    player.update(|s| {
        s.playback.state = mpris::STATE_PAUSED;
        s.metadata.title = Some("Song Two".into());
    });
    let body = wait_for("PropertiesChanged", || seen.lock().unwrap().iter().find(|b| b[0].as_str() == Some(mpris::IFACE_PLAYER)).cloned());
    let changed = body[1].as_dict().unwrap();
    assert!(changed.iter().any(|(k, v)| k == "PlaybackStatus" && v.as_str() == Some("Paused")));
    assert!(changed.iter().any(|(k, _)| k == "Metadata"));
    assert!(!changed.iter().any(|(k, _)| k == "Position"), "Position is polled, not announced");
    // the player goes away with the session
    drop(player);
    wait_for("the name to go", || c.get_name_owner(&name).ok().flatten().is_none().then_some(()));
}

#[test]
fn two_sessions_of_one_app_get_two_names() {
    let bus = private_bus!();
    let rec = Arc::new(Rec::default());
    let a = Player::start(Some(&bus.address), state("A", mpris::STATE_PAUSED, 0), 0, rec.clone(), Arc::new(|| 0));
    let b = Player::start(Some(&bus.address), state("B", mpris::STATE_PAUSED, 0), 1, rec, Arc::new(|| 0));
    let c = client(&bus.address);
    wait_for("both names", || (c.get_name_owner(a.bus_name()).ok().flatten().is_some() && c.get_name_owner(b.bus_name()).ok().flatten().is_some()).then_some(()));
    assert!(b.bus_name().ends_with(".i1"));
}

/// An independent client: python-dbus, the library most MPRIS scripts use.
#[test]
fn python_dbus_can_control_the_player() {
    let bus = private_bus!();
    if !common::which("python3") || Command::new("python3").args(["-c", "import dbus"]).status().map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIPPED: python3 with dbus is not available");
        return;
    }
    let rec = Arc::new(Rec::default());
    let player = Player::start(Some(&bus.address), state("Py", mpris::STATE_PLAYING, 1_000), 0, rec.clone(), Arc::new(|| 1_000));
    let c = client(&bus.address);
    wait_for("the player name", || c.get_name_owner(player.bus_name()).ok().flatten());
    let script = r#"
import dbus, sys
bus = dbus.bus.BusConnection(sys.argv[1])
names = [n for n in bus.list_names() if n.startswith("org.mpris.MediaPlayer2.")]
assert len(names) == 1, names
obj = bus.get_object(names[0], "/org/mpris/MediaPlayer2")
props = dbus.Interface(obj, "org.freedesktop.DBus.Properties")
player = dbus.Interface(obj, "org.mpris.MediaPlayer2.Player")
assert str(props.Get("org.mpris.MediaPlayer2.Player", "PlaybackStatus")) == "Playing"
md = props.Get("org.mpris.MediaPlayer2.Player", "Metadata")
assert str(md["xesam:title"]) == "Py" and str(md["xesam:artist"][0]) == "Artist", md
assert int(md["mpris:length"]) == 180000000
assert str(props.Get("org.mpris.MediaPlayer2", "Identity")) == "NewPipe"
player.PlayPause(); player.Next(); player.SetPosition(md["mpris:trackid"], dbus.Int64(30000000))
print("ok")
"#;
    let out = Command::new("python3").args(["-I", "-c", script, &bus.address]).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(rec.0.lock().unwrap().clone(), vec![MprisCmd::Pause, MprisCmd::Next, MprisCmd::SeekTo(30_000)]);
}

// ---- the launcher -------------------------------------------------------------------------------------------------------------

struct Fakes {
    calls: Arc<Mutex<Vec<(String, String, Vec<Value>)>>>,
    _bus: Bus,
}

struct Fake(Arc<Mutex<Vec<(String, String, Vec<Value>)>>>, &'static str);
impl ObjectHandler for Fake {
    fn call(&self, c: &Message) -> MethodResult {
        self.0.lock().unwrap().push((self.1.to_string(), c.member.clone().unwrap_or_default(), c.body.clone()));
        Ok(vec![])
    }
}

/// Fake portal (OpenURI) + fake systemd user manager + a fake D-Bus activatable app, all on one connection owning three names.
fn fakes(addr: &str) -> Fakes {
    let calls: Arc<Mutex<Vec<(String, String, Vec<Value>)>>> = Arc::default();
    let bus = client(addr);
    bus.export("/org/freedesktop/portal/desktop", Arc::new(Fake(calls.clone(), "portal")));
    bus.export("/org/freedesktop/systemd1", Arc::new(Fake(calls.clone(), "systemd")));
    bus.export("/org/example/App", Arc::new(Fake(calls.clone(), "app")));
    for n in ["org.freedesktop.portal.Desktop", "org.freedesktop.systemd1", "org.example.App"] {
        bus.request_name(n, 0);
    }
    Fakes { calls, _bus: bus }
}

fn h(id: &str, exec: &str, dbus: bool) -> Handler {
    Handler { id: id.into(), name: "Example".into(), icon: None, exec: exec.into(), path: None, mime_types: vec!["text/plain".into()], schemes: vec!["https".into()], dbus_activatable: dbus, terminal: false }
}

#[test]
fn the_launcher_uses_the_portal_application_open_and_systemd() {
    let bus = private_bus!();
    let f = fakes(&bus.address);
    let mut l = DbusLauncher::new(client(&bus.address));
    l.env_file = Some("/run/user/1000/rbandroid-ng/linux-launch.env".into());
    wait_for("the fake names", || {
        let c = client(&bus.address);
        ["org.freedesktop.portal.Desktop", "org.freedesktop.systemd1", "org.example.App"].iter().all(|n| c.get_name_owner(n).ok().flatten().is_some()).then_some(())
    });
    // the default app of the desktop: the portal's OpenURI
    l.launch(&rbdesk::linux::portal_handler(), &LaunchRequest { uris: vec!["https://example.org/a".into()], ..Default::default() }).unwrap();
    // a D-Bus activatable entry: org.freedesktop.Application.Open on its own name
    l.launch(&h("org.example.App.desktop", "example %U", true), &LaunchRequest { uris: vec!["https://example.org/b".into()], ..Default::default() }).unwrap();
    // an ordinary entry: a transient systemd --user unit with the expanded Exec
    l.launch(&h("plain.desktop", "/usr/bin/true %u --flag", false), &LaunchRequest { uris: vec!["https://example.org/c".into()], ..Default::default() }).unwrap();
    // a file: the portal cannot take file: URIs, xdg-open does (as a unit)
    l.launch(&rbdesk::linux::portal_handler(), &LaunchRequest { uris: vec!["file:///home/u/a.txt".into()], ..Default::default() }).unwrap();
    let calls = f.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!((calls[0].0.as_str(), calls[0].1.as_str()), ("portal", "OpenURI"));
    assert_eq!(calls[0].2[1].as_str(), Some("https://example.org/a"));
    assert_eq!((calls[1].0.as_str(), calls[1].1.as_str()), ("app", "Open"));
    assert_eq!(calls[1].2[0].as_string_array(), Some(vec!["https://example.org/b".to_string()]));
    assert_eq!((calls[2].0.as_str(), calls[2].1.as_str()), ("systemd", "StartTransientUnit"));
    assert!(calls[2].2[0].as_str().unwrap().starts_with("app-rbandroid-plain-"));
    let props = calls[2].2[2].as_array().unwrap();
    let exec = props.iter().find_map(|p| match p {
        Value::Struct(f) if f[0].as_str() == Some("ExecStart") => Some(f[1].clone()),
        _ => None,
    });
    let exec = exec.expect("ExecStart");
    let Value::Variant(v) = exec else { panic!("variant") };
    let items = v.as_array().unwrap();
    // the desktop's environment reaches the unit (a Wayland program started by systemd has none of the session's)
    let env = props.iter().find_map(|p| match p {
        Value::Struct(f) if f[0].as_str() == Some("EnvironmentFiles") => Some(f[1].clone()),
        _ => None,
    });
    assert!(env.is_some(), "EnvironmentFiles property: {props:?}");
    let Value::Struct(first) = &items[0] else { panic!() };
    assert_eq!(first[0].as_str(), Some("/usr/bin/true"));
    assert_eq!(first[1].as_string_array(), Some(vec!["/usr/bin/true".into(), "https://example.org/c".into(), "--flag".into()]));
    assert_eq!((calls[3].0.as_str(), calls[3].1.as_str()), ("systemd", "StartTransientUnit"));
}

#[test]
fn without_a_session_bus_the_launch_fails_cleanly() {
    let l = DbusLauncher::new(Bus::connect(BusConfig::with_address("unix:path=/nonexistent/bus")));
    let e = l.launch(&rbdesk::linux::portal_handler(), &LaunchRequest { uris: vec!["https://x.org/".into()], ..Default::default() }).unwrap_err();
    assert!(matches!(e, rbdesk::linux::LaunchError::NoLauncher(_)), "{e:?}");
}

// ---- screencast ---------------------------------------------------------------------------------------------------------------

/// A portal that answers CreateSession / SelectSources / Start with a `Response` signal on the request path.
struct ScPortal {
    bus: Bus,
    code: u32,
}

impl ObjectHandler for ScPortal {
    fn call(&self, c: &Message) -> MethodResult {
        let member = c.member.clone().unwrap_or_default();
        let opts = c.body.iter().rev().find_map(|v| v.as_dict()).unwrap_or_default();
        let token = opts.iter().find(|(k, _)| k == "handle_token").and_then(|(_, v)| v.as_str().map(String::from)).unwrap_or_default();
        let sender = c.sender.clone().unwrap_or_default().trim_start_matches(':').replace('.', "_");
        let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let (bus, code) = (self.bus.clone(), if member == "SelectSources" && self.code == 7 { 0 } else { self.code });
        let p2 = path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            let _ = bus.emit(&p2, "org.freedesktop.portal.Request", "Response", vec![Value::u(code), Value::empty_dict_sv()]);
        });
        Ok(vec![Value::ObjectPath(path)])
    }
}

#[test]
fn screencast_denies_cleanly_without_a_portal_and_walks_it_with_one() {
    let bus = private_bus!();
    let sc = PortalScreenCast { bus: client(&bus.address), timeout: std::time::Duration::from_secs(5) };
    assert_eq!(sc.request("com.example.rec"), Outcome::Unavailable, "no portal on the bus");
    let pb = client(&bus.address);
    pb.export("/org/freedesktop/portal/desktop", Arc::new(ScPortal { bus: pb.clone(), code: 0 }));
    pb.request_name("org.freedesktop.portal.Desktop", 0);
    wait_for("the portal name", || client(&bus.address).get_name_owner("org.freedesktop.portal.Desktop").ok().flatten());
    assert_eq!(sc.request("com.example.rec"), Outcome::NoStream, "the user said yes; the stream itself is not handed over (no descriptor passing)");
    pb.export("/org/freedesktop/portal/desktop", Arc::new(ScPortal { bus: pb.clone(), code: 1 }));
    assert_eq!(sc.request("com.example.rec"), Outcome::Denied, "the user said no");
}
