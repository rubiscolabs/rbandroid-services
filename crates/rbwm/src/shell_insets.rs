//! `ShellInsetsSpec`: the device's safe area as the Rubisco shell states it, and what it resolves to for a display.
//!
//! Android apps see the system bars, the display cutout, the rounded corners and the gesture edges as `WindowInsets`; on
//! Rubisco the shell (not SystemUI) draws the bars, so the shell is the source of truth. Its own contract for native apps
//! (`rbui`'s `RbSafeArea`, rubisco-os `rbui/lib/src/form_factor.dart`) is
//!
//! * `RBC_SAFE_AREA=top,right,bottom,left`: physical pixels of the panel held upright (OnePlus 6T: `88,0,56,0`: the status
//!   bar over the teardrop notch at the top, the gesture handle's band at the bottom),
//! * `RBC_DISPLAY_SCALE` (2.5): the shell's logical pixel, whose minimums the shell uses (`ShellGeometry`: status bar at
//!   least 28, handle at least 22, corner inset at least 20, back-swipe edges 18 logical pixels wide),
//! * `$XDG_RUNTIME_DIR/rubisco-rotation`: how far the frame is turned clockwise onto the panel (0, 90, 180, 270), and the
//!   safe area turns with it (`RbSafeArea.forRotation`, reproduced by [`for_rotation`]).
//!
//! This module is that contract as plain data plus the pure geometry: [`ShellInsetsSpec::resolve`] gives the bar frames, the
//! cutout, the corner radii, the shape and the gesture strips for a display size, density and rotation;
//! `WindowManager::set_shell_insets` keeps rbwm's display state equal to it through every size and rotation change.
//! Lengths are in pixels at `ref_density` and scale with the display's density (a phone profile on a 420x760 dp desktop window
//! gives the status bar its dp height), or are display pixels as they are when `ref_density` is 0.

use crate::geom::Rect;
use crate::insets::{CutoutSide, DisplayCutout};
use crate::wm::NavMode;

/// A cutout (notch, punch hole) on one edge of the natural-orientation panel.
#[derive(Clone, Debug, PartialEq)]
pub struct CutoutSpec {
    pub side: CutoutSide,
    /// Where along the edge its centre is, in thousandths of the edge's length (500 = centred, from the left / the top).
    pub center_permille: i32,
    /// Along the edge, in reference pixels.
    pub length: i32,
    /// Into the display, in reference pixels.
    pub depth: i32,
}

/// The outline of the panel (`DisplayInfo.displayShape`).
#[derive(Clone, Debug, PartialEq, Default)]
pub enum ShapeSpec {
    /// A plain rectangle (what Android reports without `config_mainDisplayShape`).
    #[default]
    Rect,
    /// A rectangle with the display's rounded corners.
    RoundedRect,
    /// An SVG path in natural display pixels, as given.
    Path(String),
}

/// What the shell says about the device's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellInsetsSpec {
    /// Profile name (logging only).
    pub name: String,
    /// The density the lengths are in; 0 = display pixels as they are.
    pub ref_density: i32,
    /// `RBC_SAFE_AREA`: top, right, bottom, left of the panel held upright (the status bar's height at the top, the gesture
    /// handle's band at the bottom, side insets where the hardware covers the sides).
    pub safe_area: [i32; 4],
    /// The shell's minimum status bar height (28 logical pixels): the height where the rotated safe area has no top.
    pub min_status_bar: i32,
    /// The shell's minimum gesture handle band (22 logical pixels).
    pub min_nav_bar: i32,
    /// Width of the back-gesture strips along the left and right edges (0 = none).
    pub gesture_edge: i32,
    pub cutouts: Vec<CutoutSpec>,
    /// Corner radii TL, TR, BR, BL of the natural orientation.
    pub corner_radii: [i32; 4],
    pub shape: ShapeSpec,
    pub nav_mode: NavMode,
    /// The shell hides both bars when an app asks for them hidden (immersive: `SetWindowHints`) and brings them back when it
    /// asks for them shown, so `SystemBarsRequest` changes the bars' visibility here.
    pub follow_bar_requests: bool,
}

impl Default for ShellInsetsSpec {
    /// No insets at all: the desktop profile (a window with client-side decorations has no system bars inside its content).
    fn default() -> Self {
        ShellInsetsSpec {
            name: "desktop".into(),
            ref_density: 0,
            safe_area: [0; 4],
            min_status_bar: 0,
            min_nav_bar: 0,
            gesture_edge: 0,
            cutouts: vec![],
            corner_radii: [0; 4],
            shape: ShapeSpec::Rect,
            nav_mode: NavMode::Gestural,
            follow_bar_requests: false,
        }
    }
}

/// `RbSafeArea.forRotation`: the panel's `[top, right, bottom, left]` (upright) as they are with the frame turned `degrees`
/// clockwise onto it. What the hardware covers (top, right, left) goes where the panel's edges are in the turned frame; the
/// bottom is the handle's band, which stays at the bottom of the frame (and is the notch's depth where that is larger).
pub fn for_rotation(panel: [i32; 4], degrees: i32) -> [i32; 4] {
    let (top, right, left) = (panel[0], panel[1], panel[3]);
    let band = panel[2];
    // (left, top, right, bottom) of the turned frame
    let (l, t, r, b) = match degrees.rem_euclid(360) {
        90 => (top, right, 0, left),
        180 => (right, 0, left, top),
        270 => (0, left, top, right),
        _ => (left, top, right, 0),
    };
    [t, r, b.max(band), l]
}

/// What a spec resolves to for one display (all in display pixels; frames in the rotated display's coordinates).
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedInsets {
    pub status: Option<Rect>,
    pub nav: Option<Rect>,
    pub gesture_left: Option<Rect>,
    pub gesture_right: Option<Rect>,
    /// Natural orientation (rbwm rotates it).
    pub cutout: DisplayCutout,
    pub corner_radii: [i32; 4],
    /// Natural-orientation path data, `None` = the default rectangle.
    pub shape: Option<String>,
}

impl ShellInsetsSpec {
    /// The OnePlus 6T / Rubisco phone profile: the numbers of `rubisco-de-oneplus6t.conf` and `ShellGeometry`
    /// (`RBC_SAFE_AREA=88,0,56,0`, display scale 2.5 -> 28 / 22 / 20 / 18 logical pixels), a teardrop notch 162 x 80 px at
    /// the top centre of a 1080x2340 panel at 420 dpi.
    pub fn phone() -> ShellInsetsSpec {
        ShellInsetsSpec::from_safe_area("phone", [88, 0, 56, 0], 2.5, 420)
    }

    /// The Rubisco phone's own panel: [`phone`](Self::phone)'s numbers as exact pixels at **400 dpi**, the density the shell's 2.5 display scale gives
    /// the Android display (`--display 432x936@160` x 2.5: 1080x2340 at 400 dpi, `tools/phone`'s sandbox): 88 px status bar, 56 px handle, 45 px edges.
    pub fn phone_panel() -> ShellInsetsSpec {
        ShellInsetsSpec::from_safe_area("phone", [88, 0, 56, 0], 2.5, 400)
    }

    /// The profile of a phone whose shell says `RBC_SAFE_AREA` / `RBC_DISPLAY_SCALE`, for a panel of `density` dpi: the
    /// shell's minimums are logical pixels (`scale` physical pixels each), a cutout is derived from a top inset (the notch the
    /// status bar covers: a teardrop 162 px wide at 1080 px, centred, 80 deep or the inset where that is less) because the
    /// shell does not say how wide it is.
    pub fn from_safe_area(name: &str, safe: [i32; 4], scale: f32, density: i32) -> ShellInsetsSpec {
        let lp = |logical: f32| (logical * scale).round() as i32;
        let mut cutouts = vec![];
        if safe[0] > 0 {
            cutouts.push(CutoutSpec { side: CutoutSide::Top, center_permille: 500, length: 162, depth: safe[0].min(80) });
        }
        if safe[3] > 0 || safe[1] > 0 {
            // hardware covering a whole side: a band of that width
            if safe[3] > 0 {
                cutouts.push(CutoutSpec { side: CutoutSide::Left, center_permille: 500, length: 100_000, depth: safe[3] });
            }
            if safe[1] > 0 {
                cutouts.push(CutoutSpec { side: CutoutSide::Right, center_permille: 500, length: 100_000, depth: safe[1] });
            }
        }
        let r = lp(20.0);
        ShellInsetsSpec {
            name: name.into(),
            ref_density: density.max(1),
            safe_area: safe,
            min_status_bar: lp(28.0),
            min_nav_bar: lp(22.0),
            gesture_edge: lp(18.0),
            cutouts,
            corner_radii: [r; 4],
            shape: ShapeSpec::RoundedRect,
            nav_mode: NavMode::Gestural,
            follow_bar_requests: true,
        }
    }

    /// From the environment the shell's session gives its apps: `RBC_SAFE_AREA` (`top,right,bottom,left`), `RBC_DISPLAY_SCALE`.
    /// `None` when `RBC_SAFE_AREA` is absent or unreadable (the shell is not a phone shell).
    pub fn from_env_values(safe_area: Option<&str>, scale: Option<&str>, density: i32) -> Option<ShellInsetsSpec> {
        let raw = safe_area?.trim();
        if raw.is_empty() {
            return None;
        }
        let mut p: Vec<i32> = raw.split(',').map(|x| x.trim().parse::<f64>().map(|v| v.round() as i32).unwrap_or(0)).collect();
        p.resize(4, 0);
        let scale = scale.and_then(|s| s.trim().parse::<f32>().ok()).filter(|s| *s > 0.0).unwrap_or(1.0);
        Some(ShellInsetsSpec::from_safe_area("shell", [p[0], p[1], p[2], p[3]], scale, density))
    }

    /// The text format of `--insets-profile file:PATH` and of the shell's `GetSafeArea` reply, one `key=value` per line
    /// (`#` starts a comment); keys: `name`, `ref_density`, `safe_area` (`top,right,bottom,left`), `min_status_bar`,
    /// `min_nav_bar`, `gesture_edge`, `cutout` (`side,center_permille,length,depth`; repeatable; `none` clears), `corner_radii`
    /// (`tl,tr,br,bl` or one number), `shape` (`rect`, `rounded`, `path:SVG`), `nav_mode` (`gestural`, `2button`, `3button`),
    /// `follow_bar_requests` (`true`/`false`). Unset keys are the desktop profile's (nothing).
    pub fn parse(text: &str) -> Result<ShellInsetsSpec, String> {
        let mut s = ShellInsetsSpec { name: "file".into(), ..ShellInsetsSpec::default() };
        let int = |k: &str, v: &str| v.trim().parse::<i32>().map_err(|_| format!("{k}: not an integer: {v:?}"));
        let list = |k: &str, v: &str, n: usize| -> Result<Vec<i32>, String> {
            let mut out = vec![];
            for x in v.split(',') {
                out.push(x.trim().parse::<i32>().map_err(|_| format!("{k}: not an integer: {x:?}"))?);
            }
            if out.len() == 1 && n == 4 {
                out = vec![out[0]; 4];
            }
            if out.len() != n {
                return Err(format!("{k}: needs {n} numbers, got {}", out.len()));
            }
            Ok(out)
        };
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (k, v) = line.split_once('=').ok_or_else(|| format!("line {}: expected key=value", i + 1))?;
            let (k, v) = (k.trim(), v.trim());
            match k {
                "name" => s.name = v.into(),
                "ref_density" => s.ref_density = int(k, v)?,
                "safe_area" => {
                    let a = list(k, v, 4)?;
                    s.safe_area = [a[0], a[1], a[2], a[3]];
                }
                "min_status_bar" => s.min_status_bar = int(k, v)?,
                "min_nav_bar" => s.min_nav_bar = int(k, v)?,
                "gesture_edge" => s.gesture_edge = int(k, v)?,
                "cutout" => {
                    if v == "none" {
                        s.cutouts.clear();
                        continue;
                    }
                    let (side, rest) = v.split_once(',').ok_or_else(|| format!("{k}: side,center,length,depth"))?;
                    let side = match side.trim() {
                        "left" => CutoutSide::Left,
                        "top" => CutoutSide::Top,
                        "right" => CutoutSide::Right,
                        "bottom" => CutoutSide::Bottom,
                        o => return Err(format!("{k}: unknown side {o:?}")),
                    };
                    let a = list(k, rest, 3)?;
                    s.cutouts.push(CutoutSpec { side, center_permille: a[0], length: a[1], depth: a[2] });
                }
                "corner_radii" => {
                    let a = list(k, v, 4)?;
                    s.corner_radii = [a[0], a[1], a[2], a[3]];
                }
                "shape" => {
                    s.shape = match v {
                        "rect" | "none" | "" => ShapeSpec::Rect,
                        "rounded" => ShapeSpec::RoundedRect,
                        p if p.starts_with("path:") => ShapeSpec::Path(p[5..].trim().to_string()),
                        o => return Err(format!("{k}: rect | rounded | path:SVG, not {o:?}")),
                    }
                }
                "nav_mode" => {
                    s.nav_mode = match v {
                        "gestural" | "gesture" => NavMode::Gestural,
                        "2button" | "two" => NavMode::TwoButton,
                        "3button" | "three" => NavMode::ThreeButton,
                        o => return Err(format!("{k}: gestural | 2button | 3button, not {o:?}")),
                    }
                }
                "follow_bar_requests" => s.follow_bar_requests = matches!(v, "true" | "1" | "yes"),
                o => return Err(format!("line {}: unknown key {o:?}", i + 1)),
            }
        }
        Ok(s)
    }

    /// The inverse of [`parse`](Self::parse).
    pub fn to_text(&self) -> String {
        let mut o = String::new();
        let a = self.safe_area;
        o += &format!("name={}\nref_density={}\nsafe_area={},{},{},{}\n", self.name, self.ref_density, a[0], a[1], a[2], a[3]);
        o += &format!("min_status_bar={}\nmin_nav_bar={}\ngesture_edge={}\n", self.min_status_bar, self.min_nav_bar, self.gesture_edge);
        for c in &self.cutouts {
            let side = match c.side {
                CutoutSide::Left => "left",
                CutoutSide::Top => "top",
                CutoutSide::Right => "right",
                CutoutSide::Bottom => "bottom",
            };
            o += &format!("cutout={side},{},{},{}\n", c.center_permille, c.length, c.depth);
        }
        let r = self.corner_radii;
        o += &format!("corner_radii={},{},{},{}\n", r[0], r[1], r[2], r[3]);
        o += &match &self.shape {
            ShapeSpec::Rect => "shape=rect\n".to_string(),
            ShapeSpec::RoundedRect => "shape=rounded\n".to_string(),
            ShapeSpec::Path(p) => format!("shape=path:{p}\n"),
        };
        o += match self.nav_mode {
            NavMode::Gestural => "nav_mode=gestural\n",
            NavMode::TwoButton => "nav_mode=2button\n",
            NavMode::ThreeButton => "nav_mode=3button\n",
        };
        o += &format!("follow_bar_requests={}\n", self.follow_bar_requests);
        o
    }

    /// Whether the shell draws any system bar over this device (no: the desktop profile).
    pub fn has_bars(&self) -> bool {
        self.safe_area[0] > 0 || self.safe_area[2] > 0 || self.min_status_bar > 0 || self.min_nav_bar > 0
    }

    fn scaled(&self, v: i32, density: i32) -> i32 {
        if self.ref_density > 0 && density > 0 && v != 0 {
            let r = ((v as i64 * density as i64 * 2 + self.ref_density as i64) / (self.ref_density as i64 * 2)) as i32;
            if v > 0 { r.max(1) } else { r }
        } else {
            v
        }
    }

    /// The panel `[top, right, bottom, left]` for a display of `density` dpi, turned `rotation` quarter turns
    /// (Surface rotation: 0, 1 = 90 ...), as the shell's `ShellGeometry` uses it.
    pub fn safe_for(&self, density: i32, rotation: i32) -> [i32; 4] {
        let s = self.safe_area.map(|v| self.scaled(v, density));
        for_rotation(s, rotation.rem_euclid(4) * 90)
    }

    /// Resolves the spec for a natural `w` x `h` display at `density` dpi shown at `rotation` (0..3).
    pub fn resolve(&self, w: i32, h: i32, density: i32, rotation: i32) -> ResolvedInsets {
        let rotation = rotation.rem_euclid(4);
        let (rw, rh) = if rotation % 2 == 1 { (h, w) } else { (w, h) };
        let safe = self.safe_for(density, rotation);
        let status_h = safe[0].max(self.scaled(self.min_status_bar, density));
        let nav_h = safe[2].max(self.scaled(self.min_nav_bar, density));
        let has = self.has_bars();
        let status = (has && status_h > 0).then(|| Rect::new(0, 0, rw, status_h.min(rh)));
        let nav = (has && nav_h > 0).then(|| Rect::new(0, (rh - nav_h).max(0), rw, rh));
        let edge = self.scaled(self.gesture_edge, density);
        let (gesture_left, gesture_right) = if has && edge > 0 && self.nav_mode == NavMode::Gestural {
            (Some(Rect::new(0, 0, edge, rh)), Some(Rect::new(rw - edge, 0, rw, rh)))
        } else {
            (None, None)
        };
        // the cutout, in the natural orientation
        let mut bounds = vec![];
        for c in &self.cutouts {
            let len = self.scaled(c.length, density).min(if matches!(c.side, CutoutSide::Top | CutoutSide::Bottom) { w } else { h });
            let depth = self.scaled(c.depth, density);
            if len <= 0 || depth <= 0 {
                continue;
            }
            let rect = match c.side {
                CutoutSide::Top | CutoutSide::Bottom => {
                    let cx = (w as i64 * c.center_permille as i64 / 1000) as i32;
                    let (l, r) = ((cx - len / 2).max(0), (cx + len / 2).min(w));
                    if c.side == CutoutSide::Top { Rect::new(l, 0, r, depth.min(h)) } else { Rect::new(l, (h - depth).max(0), r, h) }
                }
                CutoutSide::Left | CutoutSide::Right => {
                    let cy = (h as i64 * c.center_permille as i64 / 1000) as i32;
                    let (t, b) = ((cy - len / 2).max(0), (cy + len / 2).min(h));
                    if c.side == CutoutSide::Left { Rect::new(0, t, depth.min(w), b) } else { Rect::new((w - depth).max(0), t, w, b) }
                }
            };
            bounds.push((c.side, rect));
        }
        let cutout = if bounds.is_empty() { DisplayCutout::NO_CUTOUT } else { DisplayCutout::from_bounds(w, h, bounds) };
        let radii = self.corner_radii.map(|r| self.scaled(r, density));
        let shape = match &self.shape {
            ShapeSpec::Rect => None,
            ShapeSpec::RoundedRect => (radii.iter().any(|r| *r > 0)).then(|| rounded_rect_path(w, h, radii)),
            ShapeSpec::Path(p) => Some(p.clone()),
        };
        ResolvedInsets { status, nav, gesture_left, gesture_right, cutout, corner_radii: radii, shape }
    }
}

/// An SVG path of a `w` x `h` rectangle with the given corner radii (TL, TR, BR, BL), clockwise, in the form
/// `DisplayShape` specs use (`PathParser`: absolute `M`, `L`, `A`, `Z`).
pub fn rounded_rect_path(w: i32, h: i32, r: [i32; 4]) -> String {
    let [tl, tr, br, bl] = r.map(|v| v.max(0).min(w / 2).min(h / 2));
    let arc = |rad: i32, x: i32, y: i32| if rad > 0 { format!(" A{rad},{rad} 0 0 1 {x},{y}") } else { String::new() };
    let mut p = format!("M0,{tl}");
    p += &arc(tl, tl, 0);
    p += &format!(" L{},0", w - tr);
    p += &arc(tr, w, tr);
    p += &format!(" L{w},{}", h - br);
    p += &arc(br, w - br, h);
    p += &format!(" L{bl},{h}");
    p += &arc(bl, 0, h - bl);
    p += " Z";
    p
}
