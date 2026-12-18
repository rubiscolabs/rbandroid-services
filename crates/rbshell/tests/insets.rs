//! `com.rubisco.Shell.Insets` (docs/core/rbshell.md 5.8) against a fake shell on a PRIVATE bus: the bridge asks for the safe area when
//! the shell appears and when a sink is attached, follows `SafeAreaChanged` / `Rotation` / `TransientBars`, refuses a stranger's signals,
//! and a shell without the object leaves everything as it is. Plus the dictionary codec on its own.
//!
//! Run on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell --test insets`.

#[macro_use]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbshell::dbus::*;
use rbshell::insets::{dict_from_spec, spec_from_dict, InsetsSink};
use rbshell::{ShellBridge, ShellConfig};
use rbwm::shell_insets::ShapeSpec;
use rbwm::ShellInsetsSpec;

#[derive(Default)]
struct Rec(Mutex<Vec<String>>, Mutex<Vec<ShellInsetsSpec>>);

impl InsetsSink for Rec {
    fn safe_area(&self, spec: ShellInsetsSpec, rotation: Option<i32>) {
        self.0.lock().unwrap().push(format!("area {:?} rotation {rotation:?}", spec.safe_area));
        self.1.lock().unwrap().push(spec);
    }
    fn rotation(&self, degrees: i32) {
        self.0.lock().unwrap().push(format!("rotation {degrees}"));
    }
    fn transient(&self, show: bool, types: u32) {
        self.0.lock().unwrap().push(format!("transient {show} {types}"));
    }
}

impl Rec {
    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn wait(&self, n: usize) -> Vec<String> {
        wait_for(&format!("{n} sink call(s)"), || {
            let l = self.log();
            (l.len() >= n).then_some(l)
        })
    }
}

/// A shell that serves `GetSafeArea` with `reply` (None: the object does not exist).
struct Shell {
    bus: Bus,
    asked: Arc<Mutex<u32>>,
}

struct Obj {
    reply: Value,
    asked: Arc<Mutex<u32>>,
}

impl ObjectHandler for Obj {
    fn call(&self, c: &Message) -> MethodResult {
        if c.member.as_deref() == Some("GetSafeArea") {
            *self.asked.lock().unwrap() += 1;
            return Ok(vec![self.reply.clone()]);
        }
        Err(MethodError::unknown_method(c.member.as_deref().unwrap_or("")))
    }
}

impl Shell {
    fn start(address: &str, reply: Option<Value>) -> Shell {
        let bus = Bus::connect(BusConfig { label: "fakeshell".into(), ..BusConfig::with_address(address) });
        assert!(bus.wait_connected(Duration::from_secs(5)));
        let asked = Arc::new(Mutex::new(0));
        if let Some(reply) = reply {
            bus.export("/com/rubisco/Shell/Insets", Arc::new(Obj { reply, asked: asked.clone() }));
        }
        let r = bus.request_name("com.rubisco.Shell", NAME_FLAG_DO_NOT_QUEUE);
        assert!(matches!(r, Some(1) | Some(4)), "{r:?}");
        Shell { bus, asked }
    }
    fn emit(&self, member: &str, body: Vec<Value>) {
        self.bus.emit("/com/rubisco/Shell/Insets", "com.rubisco.Shell.Insets", member, body).unwrap();
    }
}

fn bridge(bus: &PrivateBus) -> Arc<ShellBridge> {
    let cfg = ShellConfig { bus_address: Some(bus.address.clone()), applications_dir: bus.dir.join("applications"), icons_dir: bus.dir.join("icons"), call_timeout: Duration::from_secs(3), ..ShellConfig::default() };
    let b = ShellBridge::connect(cfg);
    assert!(b.wait_connected(Duration::from_secs(5)));
    b
}

fn oneplus() -> Value {
    let mut spec = ShellInsetsSpec::from_safe_area("x", [88, 0, 56, 0], 2.5, 0);
    spec.shape = ShapeSpec::Path("M0,0 L1080,0 L1080,2340 L0,2340 Z".into());
    dict_from_spec(&spec, 2.5, Some(90))
}

#[test]
fn the_dictionary_round_trips() {
    let mut s = ShellInsetsSpec::from_safe_area("shell", [88, 0, 56, 0], 2.5, 0);
    s.nav_mode = rbwm::wm::NavMode::ThreeButton;
    s.corner_radii = [10, 20, 30, 40];
    let (back, rot) = spec_from_dict(&dict_from_spec(&s, 2.5, Some(270))).unwrap();
    assert_eq!(rot, Some(270));
    assert_eq!((back.safe_area, back.min_status_bar, back.min_nav_bar, back.gesture_edge, back.corner_radii, back.nav_mode), (s.safe_area, 70, 55, 45, [10, 20, 30, 40], s.nav_mode));
    assert_eq!(back.cutouts, s.cutouts);
    // an empty dictionary is a shell with no bars at all (a desktop shell)
    let (none, rot) = spec_from_dict(&Value::empty_dict_sv()).unwrap();
    assert!(!none.has_bars());
    assert_eq!(rot, None);
    // nonsense is refused, not guessed
    assert!(spec_from_dict(&Value::dict_sv([("safe_area", Value::Array(Type::I32, vec![Value::i(1)]))])).is_err());
    assert!(spec_from_dict(&Value::dict_sv([("shape", Value::s("triangle"))])).is_err());
    assert!(spec_from_dict(&Value::dict_sv([("nav_mode", Value::s("telepathy"))])).is_err());
    assert!(spec_from_dict(&Value::s("not a dict")).is_err());
    // a rotation that is not a quarter turn is dropped
    assert_eq!(spec_from_dict(&Value::dict_sv([("rotation", Value::i(45))])).unwrap().1, None);
    assert_eq!(spec_from_dict(&Value::dict_sv([("rotation", Value::i(-90))])).unwrap().1, Some(270));
}

#[test]
fn the_shells_answer_reaches_the_sink_and_changes_follow() {
    let Some(bus) = PrivateBus::try_start() else { return };
    let shell = Shell::start(&bus.address, Some(oneplus()));
    let b = bridge(&bus);
    let rec = Arc::new(Rec::default());
    b.attach_insets(rec.clone());
    // GetSafeArea answered: the spec in panel pixels (the sink says which density they are in)
    let l = rec.wait(1);
    assert_eq!(l[0], "area [88, 0, 56, 0] rotation Some(90)");
    let spec = rec.1.lock().unwrap()[0].clone();
    assert_eq!((spec.ref_density, spec.min_status_bar, spec.gesture_edge), (0, 70, 45));
    assert!(matches!(spec.shape, ShapeSpec::Path(_)));
    assert!(*shell.asked.lock().unwrap() >= 1);
    // the signals
    shell.emit("Rotation", vec![Value::i(270)]);
    shell.emit("TransientBars", vec![Value::b(true), Value::u(3)]);
    shell.emit("SafeAreaChanged", vec![dict_from_spec(&ShellInsetsSpec::from_safe_area("x", [96, 0, 48, 0], 3.0, 0), 3.0, None)]);
    let l = rec.wait(4);
    assert_eq!(&l[1..], ["rotation 270", "transient true 3", "area [96, 0, 48, 0] rotation None"]);
    // a sink attached later gets what the shell said last at once
    let late = Arc::new(Rec::default());
    b.attach_insets(late.clone());
    assert_eq!(late.wait(1)[0], "area [96, 0, 48, 0] rotation None");
}

#[test]
fn a_stranger_cannot_turn_the_screen() {
    let Some(bus) = PrivateBus::try_start() else { return };
    let _shell = Shell::start(&bus.address, Some(oneplus()));
    let b = bridge(&bus);
    let rec = Arc::new(Rec::default());
    b.attach_insets(rec.clone());
    rec.wait(1);
    let stranger = Bus::connect(BusConfig { label: "stranger".into(), ..BusConfig::with_address(&bus.address) });
    assert!(stranger.wait_connected(Duration::from_secs(5)));
    stranger.emit("/com/rubisco/Shell/Insets", "com.rubisco.Shell.Insets", "Rotation", vec![Value::i(180)]).unwrap();
    stranger.emit("/com/rubisco/Shell/Insets", "com.rubisco.Shell.Insets", "TransientBars", vec![Value::b(true), Value::u(1)]).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rec.log().len(), 1, "{:?}", rec.log());
}

#[test]
fn a_shell_without_the_object_changes_nothing() {
    let Some(bus) = PrivateBus::try_start() else { return };
    let shell = Shell::start(&bus.address, None);
    let b = bridge(&bus);
    let rec = Arc::new(Rec::default());
    b.attach_insets(rec.clone());
    std::thread::sleep(Duration::from_millis(500));
    assert!(rec.log().is_empty());
    assert_eq!(*shell.asked.lock().unwrap(), 0);
    // ... and when it starts serving later (a shell restart), the bridge asks again
    drop(shell);
    wait_for("the shell's name to be free", || b.bus().get_name_owner("com.rubisco.Shell").ok().is_some_and(|o| o.is_none()).then_some(()));
    let _shell2 = Shell::start(&bus.address, Some(oneplus()));
    assert_eq!(rec.wait(1)[0], "area [88, 0, 56, 0] rotation Some(90)");
}
