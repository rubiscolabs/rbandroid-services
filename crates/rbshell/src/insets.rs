//! The device's safe area, from the shell: [`InsetsBridge`] reads `com.rubisco.Shell.Insets` (NEW, docs/core/rbshell.md 5.8) and
//! hands what it says to an [`InsetsSink`] (`rbserver`'s `insetsglue`, which feeds `rbwm`'s `ShellInsetsSpec`).
//!
//! The shell can say the safe area two ways and rbserver takes either: the environment of its session (`RBC_SAFE_AREA`,
//! `RBC_DISPLAY_SCALE`, `$XDG_RUNTIME_DIR/rubisco-rotation`, which `rbui` reads for the shell's own apps), which needs nothing from
//! the shell; and this object, which also carries the notch's real shape, the corner radii, the display shape, and tells when the
//! phone is turned and when the user swipes a hidden bar back (transient bars). A shell without the object answers
//! `UnknownObject` and nothing changes.
//!
//! The reply / signal payload is an `a{sv}`; every key is optional (see [`spec_from_dict`]). Lengths are physical pixels of the
//! panel held upright.

use std::sync::{Arc, Mutex, MutexGuard};

use rbwm::insets::CutoutSide;
use rbwm::shell_insets::{CutoutSpec, ShapeSpec, ShellInsetsSpec};
use rbwm::wm::NavMode;

use crate::config::ShellConfig;
use crate::dbus::{Bus, MatchRule, Message, Type, Value, WeakBus};
use crate::proto::*;

/// Who wants to know what the shell says about the screen.
pub trait InsetsSink: Send + Sync {
    /// The shell's description (lengths in panel pixels: `ref_density` is 0, the sink says which density they are in).
    fn safe_area(&self, spec: ShellInsetsSpec, rotation: Option<i32>);
    /// The frame is turned `degrees` clockwise onto the panel (0, 90, 180, 270).
    fn rotation(&self, degrees: i32);
    /// The user swiped a hidden bar back (`show`) or it went away again; `types` are `WindowInsets.Type` bits (status bars 1,
    /// navigation bars 2).
    fn transient(&self, show: bool, types: u32);
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `a{sv}` -> spec and rotation. Keys (all optional, ints are `i`, `u` or `x`): `safe_area` (`ai`: top, right, bottom, left),
/// `scale` (`d`: the shell's logical pixel in panel pixels, default 1), `min_status_bar`, `min_nav_bar`, `gesture_edge`,
/// `corner_radii` (`ai`: TL TR BR BL), `cutouts` (`a(siii)`: side `left|top|right|bottom`, centre in thousandths along the edge,
/// length, depth), `shape` (`s`: `rect`, `rounded` or `path:SVG`), `nav_mode` (`s`), `follow_bar_requests` (`b`), `rotation` (`i`).
/// What is absent takes the phone defaults derived from `safe_area` and `scale`
/// ([`ShellInsetsSpec::from_safe_area`]); no `safe_area` and no `cutouts`: no bars (a desktop shell).
pub fn spec_from_dict(v: &Value) -> Result<(ShellInsetsSpec, Option<i32>), String> {
    let entries = v.as_array().ok_or("not an a{sv}")?;
    let mut map = std::collections::BTreeMap::new();
    for e in entries {
        if let Value::DictEntry(k, val) = e {
            if let Some(k) = k.as_str() {
                map.insert(k.to_string(), (**val).clone());
            }
        }
    }
    let int = |v: &Value| v.as_i32().or_else(|| v.as_u32().map(|u| u as i32)).or_else(|| v.as_i64().map(|x| x as i32)).or_else(|| v.as_f64().map(|f| f.round() as i32));
    let ints = |k: &str| -> Option<Vec<i32>> { map.get(k)?.as_array()?.iter().map(int).collect() };
    let scale = map.get("scale").and_then(Value::as_f64).filter(|s| *s > 0.0).unwrap_or(1.0) as f32;
    let mut s = match ints("safe_area") {
        Some(a) if a.len() == 4 => ShellInsetsSpec::from_safe_area("shell", [a[0], a[1], a[2], a[3]], scale, 0),
        Some(_) => return Err("safe_area needs 4 numbers".into()),
        None => ShellInsetsSpec { name: "shell".into(), ..ShellInsetsSpec::default() },
    };
    // lengths are panel pixels: the sink says which density they are in
    s.ref_density = 0;
    if let Some(v) = map.get("min_status_bar").and_then(int) {
        s.min_status_bar = v;
    }
    if let Some(v) = map.get("min_nav_bar").and_then(int) {
        s.min_nav_bar = v;
    }
    if let Some(v) = map.get("gesture_edge").and_then(int) {
        s.gesture_edge = v;
    }
    if let Some(a) = ints("corner_radii") {
        match a.len() {
            4 => s.corner_radii = [a[0], a[1], a[2], a[3]],
            1 => s.corner_radii = [a[0]; 4],
            _ => return Err("corner_radii needs 4 numbers".into()),
        }
    }
    if let Some(list) = map.get("cutouts").and_then(Value::as_array) {
        s.cutouts.clear();
        for c in list {
            let f = c.as_struct().ok_or("cutouts: not a struct")?;
            let side = match f.first().and_then(Value::as_str) {
                Some("left") => CutoutSide::Left,
                Some("top") => CutoutSide::Top,
                Some("right") => CutoutSide::Right,
                Some("bottom") => CutoutSide::Bottom,
                o => return Err(format!("cutouts: unknown side {o:?}")),
            };
            let n = |i: usize| f.get(i).and_then(int).ok_or_else(|| "cutouts: (siii) expected".to_string());
            s.cutouts.push(CutoutSpec { side, center_permille: n(1)?, length: n(2)?, depth: n(3)? });
        }
    }
    if let Some(v) = map.get("shape").and_then(Value::as_str) {
        s.shape = match v {
            "rounded" => ShapeSpec::RoundedRect,
            "rect" | "" | "none" => ShapeSpec::Rect,
            p if p.starts_with("path:") => ShapeSpec::Path(p[5..].to_string()),
            o => return Err(format!("shape: {o:?}")),
        };
    }
    if let Some(v) = map.get("nav_mode").and_then(Value::as_str) {
        s.nav_mode = match v {
            "gestural" => NavMode::Gestural,
            "2button" => NavMode::TwoButton,
            "3button" => NavMode::ThreeButton,
            o => return Err(format!("nav_mode: {o:?}")),
        };
    }
    if let Some(v) = map.get("follow_bar_requests").and_then(Value::as_bool) {
        s.follow_bar_requests = v;
    }
    let rotation = map.get("rotation").and_then(int).filter(|d| d.rem_euclid(90) == 0).map(|d| d.rem_euclid(360));
    Ok((s, rotation))
}

/// The inverse (what a shell, or a test standing for it, sends).
pub fn dict_from_spec(s: &ShellInsetsSpec, scale: f64, rotation: Option<i32>) -> Value {
    let ai = |v: &[i32]| Value::Array(Type::I32, v.iter().map(|x| Value::I32(*x)).collect());
    let side = |s: CutoutSide| match s {
        CutoutSide::Left => "left",
        CutoutSide::Top => "top",
        CutoutSide::Right => "right",
        CutoutSide::Bottom => "bottom",
    };
    let cutouts = Value::Array(
        Type::Struct(vec![Type::Str, Type::I32, Type::I32, Type::I32]),
        s.cutouts.iter().map(|c| Value::Struct(vec![Value::s(side(c.side)), Value::i(c.center_permille), Value::i(c.length), Value::i(c.depth)])).collect(),
    );
    let mut items: Vec<(&str, Value)> = vec![
        ("safe_area", ai(&s.safe_area)),
        ("scale", Value::F64(scale)),
        ("min_status_bar", Value::i(s.min_status_bar)),
        ("min_nav_bar", Value::i(s.min_nav_bar)),
        ("gesture_edge", Value::i(s.gesture_edge)),
        ("corner_radii", ai(&s.corner_radii)),
        ("cutouts", cutouts),
        (
            "shape",
            Value::s(match &s.shape {
                ShapeSpec::Rect => "rect".to_string(),
                ShapeSpec::RoundedRect => "rounded".to_string(),
                ShapeSpec::Path(p) => format!("path:{p}"),
            }),
        ),
        (
            "nav_mode",
            Value::s(match s.nav_mode {
                NavMode::Gestural => "gestural",
                NavMode::TwoButton => "2button",
                NavMode::ThreeButton => "3button",
            }),
        ),
        ("follow_bar_requests", Value::b(s.follow_bar_requests)),
    ];
    if let Some(r) = rotation {
        items.push(("rotation", Value::i(r)));
    }
    Value::dict_sv(items)
}

pub struct InsetsBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    sink: Mutex<Option<Arc<dyn InsetsSink>>>,
    /// What the shell said last (kept for a sink attached later).
    last: Mutex<Option<(ShellInsetsSpec, Option<i32>)>>,
}

impl InsetsBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus) -> Arc<InsetsBridge> {
        let me = Arc::new(InsetsBridge { cfg, bus: bus.downgrade(), sink: Mutex::new(None), last: Mutex::new(None) });
        let rule = |member: &str| MatchRule::signal(INSETS_IFACE, member).path(INSETS_PATH);
        let m = Arc::downgrade(&me);
        bus.subscribe(rule(INSETS_SIG_CHANGED), move |msg| {
            if let Some(m) = m.upgrade() {
                m.on_dict(msg);
            }
        });
        let m = Arc::downgrade(&me);
        bus.subscribe(rule(INSETS_SIG_ROTATION), move |msg| {
            if let Some(m) = m.upgrade() {
                m.on_rotation(msg);
            }
        });
        let m = Arc::downgrade(&me);
        bus.subscribe(rule(INSETS_SIG_TRANSIENT), move |msg| {
            if let Some(m) = m.upgrade() {
                m.on_transient(msg);
            }
        });
        let m = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if owner.is_none() {
                return;
            }
            if let Some(m) = m.upgrade() {
                // not on the dispatch thread: the call waits for its reply
                std::thread::spawn(move || m.fetch());
            }
        });
        me
    }

    fn trusted(&self, m: &Message) -> bool {
        if !self.cfg.verify_sender {
            return true;
        }
        match (&m.sender, self.bus.upgrade().and_then(|b| b.owner_of(&self.cfg.shell_name))) {
            (Some(s), Some(o)) => *s == o,
            _ => false,
        }
    }

    /// Attaches the one who wants the answers; what the shell said already is delivered at once.
    pub fn set_sink(self: &Arc<Self>, sink: Arc<dyn InsetsSink>) {
        *lock(&self.sink) = Some(sink.clone());
        let last = lock(&self.last).clone();
        if let Some((s, r)) = last {
            sink.safe_area(s, r);
        } else {
            let me = self.clone();
            std::thread::spawn(move || me.fetch());
        }
    }

    /// Asks the shell for the safe area (`GetSafeArea`); a shell without the object is silently the shell without one.
    pub fn fetch(&self) {
        let Some(bus) = self.bus.upgrade() else { return };
        let call = Message::method_call(&self.cfg.shell_name, INSETS_PATH, INSETS_IFACE, INSETS_GET);
        match bus.call(call, None) {
            Ok(reply) => {
                if let Some(v) = reply.body.first() {
                    self.apply(v);
                }
            }
            Err(_) => {}
        }
    }

    fn on_dict(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        if let Some(v) = m.body.first() {
            self.apply(v);
        }
    }

    fn apply(&self, v: &Value) {
        match spec_from_dict(v) {
            Ok((spec, rot)) => {
                {
                    let mut last = lock(&self.last);
                    if last.as_ref() == Some(&(spec.clone(), rot)) {
                        return; // the same again (asked twice, or said and asked)
                    }
                    *last = Some((spec.clone(), rot));
                }
                if let Some(s) = lock(&self.sink).clone() {
                    s.safe_area(spec, rot);
                }
            }
            Err(e) => eprintln!("rbshell: insets: {e}"),
        }
    }

    fn on_rotation(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let Some(d) = m.body.first().and_then(Value::as_i32).filter(|d| d.rem_euclid(90) == 0) else { return };
        let d = d.rem_euclid(360);
        if let Some((_, r)) = lock(&self.last).as_mut() {
            *r = Some(d);
        }
        if let Some(s) = lock(&self.sink).clone() {
            s.rotation(d);
        }
    }

    fn on_transient(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let (Some(show), Some(types)) = (m.body.first().and_then(Value::as_bool), m.body.get(1).and_then(Value::as_u32)) else { return };
        if let Some(s) = lock(&self.sink).clone() {
            s.transient(show, types);
        }
    }
}
