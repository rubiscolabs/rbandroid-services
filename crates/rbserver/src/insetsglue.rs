//! The device's safe area for Android apps: where `rbwm`'s `ShellInsetsSpec` comes from and what follows when it changes
//! (docs/core/rbshell.md 5.8, docs/core/rbwm.md "Shell insets").
//!
//! `rbserver --insets-profile phone|desktop|file:PATH|shell`:
//!
//! * `phone`: the OnePlus 6T / Rubisco phone profile ([`ShellInsetsSpec::phone`]: status bar 88 px over the notch, gesture handle
//!   56 px, teardrop notch, rounded corners, back-gesture edges), scaled to the display's density;
//! * `desktop`: no insets (a desktop window has no system bars inside its content; its title bar is the compositor's or
//!   rbwayland's and never part of the Android display);
//! * `file:PATH`: a profile in the text format of [`ShellInsetsSpec::parse`];
//! * `shell`: what the Rubisco shell says: its session environment (`RBC_SAFE_AREA`, `RBC_DISPLAY_SCALE`, the source `rbui` reads
//!   for the shell's own apps) first, then `com.rubisco.Shell.Insets` over D-Bus when the shell serves it (changes, rotation,
//!   transient bars), then `$XDG_RUNTIME_DIR/rubisco-rotation` for the rotation. Without any of it: the phone profile.
//!
//! Default: `shell` when the shell bridge is on, else `desktop`.
//!
//! The glue owns the *rotation* of the display too: `ROTATION` frames of the compositor's input stream, the shell's `Rotation`
//! signal, `rubisco-rotation`, `rbam rotation` and the `--insets-ctl` file all end in [`InsetsGlue::set_rotation`], which turns
//! rbwm's display (cutout, bars, corners and shape follow by themselves) and tells the activity-task service the new size.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use rbsvc_task::TaskService;
use rbsvc_window::WindowService;
use rbshell::insets::InsetsSink;
use rbwm::ShellInsetsSpec;

#[derive(Clone, Debug, PartialEq)]
pub enum Profile {
    Phone,
    Desktop,
    File(PathBuf),
    Shell,
}

impl Profile {
    /// What `rbserver` runs with when nobody said (`--insets-profile`) and there is no shell bridge: a Wayland display that is a phone's (portrait,
    /// taller than 2:1 as the phone's `--display 432x936@160`; a desktop window is 420x760) gets the phone profile, everything else none.
    pub fn default_for(wayland: bool, display: (i32, i32, i32)) -> Profile {
        if wayland && display.0 > 0 && display.1 as i64 * 10 >= display.0 as i64 * 20 { Profile::Phone } else { Profile::Desktop }
    }

    pub fn parse(s: &str) -> Result<Profile, String> {
        match s {
            "phone" => Ok(Profile::Phone),
            "desktop" => Ok(Profile::Desktop),
            "shell" => Ok(Profile::Shell),
            f if f.starts_with("file:") && f.len() > 5 => Ok(Profile::File(PathBuf::from(&f[5..]))),
            o => Err(format!("--insets-profile phone|desktop|file:PATH|shell, not {o:?}")),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct St {
    spec: ShellInsetsSpec,
    /// Quarter turns of the display (Surface rotation), once somebody said.
    rotation: Option<i32>,
    /// The display's own density when the profile started: what the shell's panel pixels are in.
    density: i32,
}

pub struct InsetsGlue {
    pub profile: Profile,
    log: bool,
    st: Mutex<St>,
    window: OnceLock<WindowService>,
    task: OnceLock<TaskService>,
    /// the display is a room of desktop windows (`WaylandLink::grow_display`): the phone's rotation turns the safe area of each window, not the display
    room: std::sync::atomic::AtomicBool,
}

/// `RBC_SAFE_AREA` and `RBC_DISPLAY_SCALE` of this process's environment, as [`ShellInsetsSpec::from_env_values`] reads them.
fn spec_from_environment(density: i32) -> Option<ShellInsetsSpec> {
    ShellInsetsSpec::from_env_values(std::env::var("RBC_SAFE_AREA").ok().as_deref(), std::env::var("RBC_DISPLAY_SCALE").ok().as_deref(), density)
}

/// The shell's rotation file, in quarter turns.
pub fn read_rotation_file() -> Option<i32> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let t = std::fs::read_to_string(std::path::Path::new(&dir).join("rubisco-rotation")).ok()?;
    let d: i32 = t.trim().parse().ok()?;
    (d % 90 == 0).then(|| (d.rem_euclid(360)) / 90)
}

impl InsetsGlue {
    /// `density`: the display's (the shell's panel pixels are in it). A `file:` profile that cannot be read or parsed is an error.
    pub fn new(profile: Profile, density: i32, log: bool) -> Result<Arc<InsetsGlue>, String> {
        let spec = match &profile {
            Profile::Phone => ShellInsetsSpec::phone_panel(),
            Profile::Desktop => ShellInsetsSpec::default(),
            Profile::File(p) => {
                let text = std::fs::read_to_string(p).map_err(|e| format!("insets profile {}: {e}", p.display()))?;
                ShellInsetsSpec::parse(&text).map_err(|e| format!("insets profile {}: {e}", p.display()))?
            }
            Profile::Shell => match spec_from_environment(density) {
                Some(s) => s,
                None => {
                    // not a phone shell session: still a phone (the shell's own geometry is the OnePlus 6T's here)
                    if log {
                        eprintln!("rbserver: insets: no RBC_SAFE_AREA in the environment, using the phone profile until the shell says");
                    }
                    ShellInsetsSpec::phone_panel()
                }
            },
        };
        let rotation = if profile == Profile::Shell { read_rotation_file() } else { None };
        if log {
            eprintln!("rbserver: insets: profile {profile:?}: {} (ref density {}, safe area {:?}, rotation {rotation:?})", spec.name, spec.ref_density, spec.safe_area);
        }
        Ok(Arc::new(InsetsGlue { profile, log, st: Mutex::new(St { spec, rotation, density }), window: OnceLock::new(), task: OnceLock::new(), room: Default::default() }))
    }

    pub fn spec(&self) -> ShellInsetsSpec {
        lock(&self.st).spec.clone()
    }

    /// The window service exists: from now on the display carries the profile.
    pub fn attach_window(&self, window: &WindowService) {
        let _ = self.window.set(window.clone());
        let (mut spec, rot) = {
            let st = lock(&self.st);
            (st.spec.clone(), st.rotation)
        };
        // a spec built from the shell's environment before the display existed carries the startup density: panel pixels are display pixels
        if self.profile == Profile::Shell && spec.ref_density > 0 {
            spec.ref_density = 0;
            lock(&self.st).spec = spec.clone();
        }
        window.with_wm(|wm| {
            wm.set_shell_insets(Some(spec));
            if let Some(r) = rot {
                let _ = wm.set_display_rotation(0, r);
            }
        });
    }

    pub fn attach_task(&self, task: &TaskService) {
        let _ = self.task.set(task.clone());
    }

    /// The rotation of the display in quarter turns (0 when nobody said).
    pub fn rotation(&self) -> i32 {
        lock(&self.st).rotation.unwrap_or(0)
    }

    /// Whether the profile has system bars (a phone) at all.
    pub fn has_bars(&self) -> bool {
        lock(&self.st).spec.has_bars()
    }

    /// The display for a window of `w` x `h` logical pixels: the natural (rotation 0) size and the rotation. A phone's fullscreen
    /// window turned sideways says the phone is held that way when nobody said (the shell rotates the picture and the window with it).
    pub fn display_for_window(&self, w: i32, h: i32, fullscreen: bool) -> (i32, i32, i32) {
        let st = lock(&self.st);
        let rot = match st.rotation {
            Some(r) => r,
            None if fullscreen && st.spec.has_bars() && w > h => 1,
            None => 0,
        };
        if rot % 2 == 1 { (h, w, rot) } else { (w, h, rot) }
    }

    /// The display is a room of desktop windows (see [`InsetsGlue`]'s `room`).
    pub fn mark_room(&self) {
        self.room.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The shell turned the frame `quarter_turns` x 90 degrees clockwise onto the panel.
    pub fn set_rotation(&self, quarter_turns: i32) {
        let q = quarter_turns.rem_euclid(4);
        lock(&self.st).rotation = Some(q);
        let Some(w) = self.window.get() else { return };
        let room = self.room.load(std::sync::atomic::Ordering::Relaxed);
        let info = w.with_wm(|wm| {
            wm.set_shell_rotation(q);
            // a room of windows keeps its own (unturned) display: the safe area turns inside each window
            let changed = !room && wm.set_display_rotation(0, q).unwrap_or(false);
            changed.then(|| wm.display_info(0)).flatten()
        });
        if let Some(i) = info {
            if self.log {
                eprintln!("rbserver: insets: rotation {q}: display {}x{} @{} dpi", i.logical_width, i.logical_height, i.logical_density_dpi);
            }
            if let Some(t) = self.task.get() {
                t.set_display_follow(i.logical_width, i.logical_height, i.logical_density_dpi);
            }
        }
    }

    /// A new profile (a file the user edited, the shell's new description).
    pub fn set_spec(&self, spec: ShellInsetsSpec) {
        lock(&self.st).spec = spec.clone();
        if let Some(w) = self.window.get() {
            w.with_wm(|wm| wm.set_shell_insets(Some(spec)));
        }
    }

    /// `--insets-debug`: tints the insets on every task window (red status bars, blue navigation bars, orange gesture edges, green keyboard,
    /// black cutout) through effect layers of rbsf, following every change (a poll: rotation, size, bars hidden, keyboard).
    pub fn enable_debug_overlay(self: &Arc<Self>, surfaces: Arc<crate::sfglue::SfSurfaces>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("insets-debug".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let Some(w) = me.window.get() else { continue };
                let states = w.read_wm(|wm| wm.task_insets_states(0));
                surfaces.set_debug_overlay(Some(states.into_iter().map(|(t, st)| (t, overlay_regions(&st))).collect()));
            })
            .ok();
    }

    /// The `--insets-ctl FILE` hook (tests, tools): lines appended to the file are executed, `rotation DEGREES`, `profile
    /// phone|desktop|file:PATH`, `transient show|hide`, `keyboard PX`.
    pub fn watch_ctl(self: &Arc<Self>, path: PathBuf, keyboard: Arc<dyn Fn(i32) + Send + Sync>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("insets-ctl".into())
            .spawn(move || {
                let mut seen = 0usize;
                loop {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        let lines: Vec<&str> = text.lines().collect();
                        for l in lines.iter().skip(seen) {
                            me.ctl_line(l.trim(), &keyboard);
                        }
                        seen = lines.len();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
            .ok();
    }

    fn ctl_line(&self, line: &str, keyboard: &Arc<dyn Fn(i32) + Send + Sync>) {
        let (verb, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        let say = |m: String| {
            if self.log {
                eprintln!("rbserver: insets-ctl: {m}");
            }
        };
        match verb {
            "rotation" => match arg.parse::<i32>() {
                Ok(d) if d % 90 == 0 => {
                    say(format!("rotation {d}"));
                    self.set_rotation(d.rem_euclid(360) / 90)
                }
                _ => say(format!("bad rotation {arg:?}")),
            },
            "profile" => match Profile::parse(arg).and_then(|p| InsetsGlue::new(p, lock(&self.st).density, false)) {
                Ok(g) => {
                    say(format!("profile {arg}"));
                    self.set_spec(g.spec())
                }
                Err(e) => say(e),
            },
            "transient" => {
                say(format!("transient {arg}"));
                self.transient(arg == "show", rbwm::consts::itype::STATUS_BARS | rbwm::consts::itype::NAVIGATION_BARS)
            }
            "keyboard" => match arg.parse::<i32>() {
                Ok(px) if px >= 0 => {
                    say(format!("keyboard {px}"));
                    keyboard(px)
                }
                _ => say(format!("bad keyboard height {arg:?}")),
            },
            "" => {}
            _ => say(format!("unknown command {line:?}")),
        }
    }

    /// Polls `rubisco-rotation` (the shell's own announcement of how the screen is turned) for a `shell` profile that has no
    /// D-Bus object to say it: the file is replaced by renaming, so a stat of mtime + size is cheap and enough.
    pub fn watch_rotation_file(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("insets-rot".into())
            .spawn(move || {
                let mut last = read_rotation_file();
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let now = read_rotation_file();
                    if now != last {
                        last = now;
                        if let Some(q) = now {
                            me.set_rotation(q);
                        }
                    }
                }
            })
            .ok();
    }
}

impl InsetsSink for InsetsGlue {
    fn safe_area(&self, mut spec: ShellInsetsSpec, rotation: Option<i32>) {
        // the shell's lengths are PANEL pixels and the phone's windows are the panel 1:1, so they are display pixels as they are
        // (`ref_density` 0). Scaling them by the display's density over the startup `--display 432x936@160` one made a 88/56 px status bar /
        // handle 220 / 140 px for apps by 2.5 (the doubled padding)
        spec.ref_density = 0;
        if self.log {
            eprintln!("rbserver: insets: the shell says safe area {:?} (rotation {rotation:?})", spec.safe_area);
        }
        self.set_spec(spec);
        if let Some(d) = rotation {
            self.set_rotation(d / 90);
        }
    }

    fn rotation(&self, degrees: i32) {
        self.set_rotation(degrees.rem_euclid(360) / 90);
    }

    fn transient(&self, show: bool, types: u32) {
        if let Some(w) = self.window.get() {
            w.with_wm(|wm| {
                if show {
                    wm.show_transient(0, types);
                } else {
                    wm.hide_transient(0);
                }
            });
        }
    }
}

/// The regions the debug overlay tints for a display's insets state (display pixels): visible bars and the keyboard by their sources,
/// the gesture edges, the cutout's bounding rects last (on top).
pub fn overlay_regions(st: &rbwm::InsetsState) -> Vec<crate::sfglue::OverlayRegion> {
    use crate::sfglue::OverlayRegion;
    use rbwm::consts::itype;
    use rbwm::insets::sflag;
    let mut out = vec![];
    for s in st.sources.values() {
        if s.frame.is_empty() || !s.visible || s.flags & sflag::INVALID != 0 {
            continue;
        }
        let rgba = match s.type_ {
            itype::STATUS_BARS => [1.0, 0.0, 0.0, 0.35],
            itype::NAVIGATION_BARS => [0.0, 0.2, 1.0, 0.35],
            itype::IME => [0.0, 0.7, 0.0, 0.35],
            // the left / right back-gesture strips (the bottom one is the navigation bar's own)
            itype::SYSTEM_GESTURES if s.frame.height() > s.frame.width() => [1.0, 0.6, 0.0, 0.3],
            _ => continue,
        };
        out.push(OverlayRegion { rect: s.frame, rgba });
    }
    for (_, r) in &st.display_cutout.bounds {
        if !r.is_empty() {
            out.push(OverlayRegion { rect: *r, rgba: [0.0, 0.0, 0.0, 0.8] });
        }
    }
    out.truncate(8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_profile_follows_the_display() {
        assert_eq!(Profile::default_for(true, (432, 936, 160)), Profile::Phone, "the phone's sandbox");
        assert_eq!(Profile::default_for(true, (420, 760, 160)), Profile::Desktop, "a desktop window");
        assert_eq!(Profile::default_for(true, (1280, 800, 160)), Profile::Desktop);
        assert_eq!(Profile::default_for(false, (1080, 2340, 400)), Profile::Desktop, "the headless VM stays as it was");
    }

    #[test]
    fn profile_names() {
        assert_eq!(Profile::parse("phone"), Ok(Profile::Phone));
        assert_eq!(Profile::parse("desktop"), Ok(Profile::Desktop));
        assert_eq!(Profile::parse("shell"), Ok(Profile::Shell));
        assert_eq!(Profile::parse("file:/x/y.insets"), Ok(Profile::File("/x/y.insets".into())));
        assert!(Profile::parse("file:").is_err());
        assert!(Profile::parse("tablet").is_err());
    }

    #[test]
    fn a_phones_fullscreen_window_says_which_way_it_is_held() {
        let g = InsetsGlue::new(Profile::Phone, 420, false).unwrap();
        assert_eq!(g.display_for_window(1080, 2340, true), (1080, 2340, 0));
        // sideways and nobody said: turned 90
        assert_eq!(g.display_for_window(2340, 1080, true), (1080, 2340, 1));
        // a desktop window that is wider than tall is just a wide window
        assert_eq!(g.display_for_window(640, 420, false), (640, 420, 0));
        // somebody said: that wins, and the natural size is the other way round
        lock(&g.st).rotation = Some(3);
        assert_eq!(g.display_for_window(2340, 1080, true), (1080, 2340, 3));
        let d = InsetsGlue::new(Profile::Desktop, 160, false).unwrap();
        assert_eq!(d.display_for_window(2340, 1080, true), (2340, 1080, 0));
        assert!(!d.has_bars());
    }

    #[test]
    fn a_file_profile_is_read_and_a_bad_one_is_an_error() {
        let dir = std::env::temp_dir().join(format!("rbinsets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("p.insets");
        std::fs::write(&ok, "ref_density=420\nsafe_area=96,0,48,0\nmin_status_bar=70\nmin_nav_bar=55\n").unwrap();
        let g = InsetsGlue::new(Profile::File(ok), 420, false).unwrap();
        assert_eq!(g.spec().safe_area, [96, 0, 48, 0]);
        let bad = dir.join("bad.insets");
        std::fs::write(&bad, "nonsense\n").unwrap();
        assert!(InsetsGlue::new(Profile::File(bad), 420, false).is_err());
        assert!(InsetsGlue::new(Profile::File(dir.join("missing")), 420, false).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
