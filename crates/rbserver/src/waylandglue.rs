//! The Rubisco compositor path (`--wayland` / `$WAYLAND_DISPLAY`, the phone): rbsf's host is `rbwayland` instead of the logging
//! host of the VM. This module is what `docs/core/rbwayland.md` section 5 asks the composition root for:
//!
//! * [`WaylandLink`]: the window directory (task -> package/title, filled from rbwm's shell effects), the handle of the dispatch
//!   thread, and the three sinks the compositor side calls into (`window_size` -> `set_task_bounds`, `window_close` -> finish the
//!   task, `output_changed` -> display size / refresh rate of rbwm).
//! * the `OnceLock`s are filled once the window service and the task service exist (rbsf is started before both).
//!
//! Not testable in the VM (no compositor): `rbwayland`'s own tests run the real rbsf core against a fake compositor.

use std::sync::{Arc, Mutex, OnceLock};

use rbsvc_task::TaskService;
use rbsvc_window::WindowService;
use rbwayland::{Handle, OutputInfo, OutputSink, WindowCloseSink, WindowDirectory, WindowInfo, WindowRegistry, WindowSize, WindowSizeSink};
use rbwm::{Rect, TaskId};

use rbinput::consts::*;
use rbinput::ingress::{KeyboardState, MouseAssembler, TouchAssembler};
use rbinput::keymap;
use rbwayland::{InputEvent, InputSink};

/// What `rbshell::splash` decided for an activity, as the compositor side draws it (the density is the link's, set when it is announced).
pub fn starting_content(spec: rbshell::splash::SplashSpec) -> rbwayland::StartingContent {
    let img = |i: rbshell::splash::SplashImage| rbwayland::SplashImage { w: i.w, h: i.h, rgba: i.rgba, adaptive: i.adaptive };
    rbwayland::StartingContent {
        background: spec.background,
        icon: spec.icon.map(img),
        icon_background: spec.icon_background,
        branding: spec.branding.map(img),
        // every launch here is the user's own (the app grid, `rbandroid launch`): the launcher's rule, icon shown
        show_icon: true,
        dpi_per_logical: 0,
    }
}

pub struct WaylandLink {
    pub registry: Arc<WindowRegistry>,
    pub handle: OnceLock<Handle>,
    /// clipboard and drops of the compositor's seat: bound late (`crate::bridgeglue`)
    pub data: Arc<crate::bridgeglue::LateDataSink>,
    pub window: OnceLock<WindowService>,
    pub task: OnceLock<TaskService>,
    /// density of the display (dpi), kept when the compositor resizes it
    pub density: i32,
    pub log: bool,
    /// The shell bridge's app id prefix (`waydroid.`): when set, a window's app id is `<prefix><package>` (what the shell
    /// keys keyboard insets, display hints and notification icons on) instead of rbwayland's own `android.<package>`.
    pub app_id_prefix: OnceLock<String>,
    /// the Android input dispatcher: the compositor's pointer / keyboard / touch / text input go here (`--wayland`, desktop windows)
    pub input: OnceLock<Arc<crate::inputglue::InputGlue>>,
    /// the device's safe area and the display's rotation (`--insets-profile`): a window's size becomes the display's size and rotation through it
    pub insets: OnceLock<Arc<crate::insetsglue::InsetsGlue>>,
    /// `forceStopPackage(package)` of the activity manager (window close = the app is stopped)
    pub force_stop: OnceLock<Arc<dyn Fn(&str) + Send + Sync>>,
    ib: Mutex<InputBridge>,
    /// the task whose window the compositor's pointer is locked for (Android's pointer capture)
    capture_task: Mutex<Option<i32>>,
    /// the display size and density last set from a desktop window (0 = none yet)
    out: Mutex<(i32, i32, i32)>,
    /// first window size (logical pixels, `--size`): what the apps are told before any window exists (scaled by the output's scale)
    pub default_size: OnceLock<(i32, i32)>,
    /// `(package, activity class)` -> the label `PackageManager` gives that activity (the app's own `android:label`), for the window title
    pub labeler: OnceLock<Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>>,
    /// package -> `(side, straight RGBA)` of its launcher icon, for `xdg-toplevel-icon-v1`
    pub icons: OnceLock<Arc<dyn Fn(&str) -> Option<(i32, Vec<u8>)> + Send + Sync>>,
    /// `(package, activity class, night mode)` -> what that activity's starting window shows (`rbshell::splash`), `None` = it asks for none
    /// (a translucent / floating theme, `windowDisablePreview`) or its APK cannot be read. Slow (opens the APK): never on a binder thread.
    pub splash: OnceLock<Arc<dyn Fn(&str, &str, bool) -> Option<rbwayland::StartingContent> + Send + Sync>>,
    /// task -> the starting window the window manager has been asked for and has not announced yet (`StartingWindowAdded` takes it)
    pending_splash: Mutex<std::collections::HashMap<i32, (Arc<rbwayland::StartingContent>, String, std::time::Instant)>>,
    /// where the last size of every app's window is remembered (`package W H`, logical content pixels), and the table
    pub sizes_file: OnceLock<std::path::PathBuf>,
    sizes: Mutex<Option<std::collections::BTreeMap<String, (i32, i32)>>>,
    /// Android's night mode (`UI_MODE_NIGHT_YES`): the title bars follow it
    night: Mutex<Option<bool>>,
    /// the output's integer scale (`wl_output.scale`) until a window gives the precise one
    output_scale: std::sync::atomic::AtomicI32,
    /// the size (dp) of the Configuration each task last got: a drag delivers a new one to an app that would be relaunched only when the size crosses a
    /// window-size-class breakpoint ([`size_class`])
    cfg_sent: Mutex<std::collections::HashMap<i32, (i32, i32)>>,
    /// package -> the window background colour its theme resolved (a starting window knows it): fills what the app's picture does not cover
    backgrounds: Mutex<std::collections::HashMap<String, u32>>,
    /// when a live-resizing app last got a Configuration during the current drag
    last_cfg: Mutex<std::collections::HashMap<i32, std::time::Instant>>,
    /// the scale x 120 of the window that was sized last (a new task starts at the scale the user is working at)
    last_scale120: std::sync::atomic::AtomicU32,
    /// last applied window size (Android pixels) per task
    bounds: Mutex<std::collections::HashMap<i32, (i32, i32)>>,
    /// the size of a window the user is still dragging (applied by the configure that ends it)
    pending: Mutex<std::collections::HashMap<i32, WindowSize>>,
}

/// The assemblers that turn the compositor's raw events into the dispatcher's (one keyboard, one mouse, one touch screen).
struct InputBridge {
    kb: KeyboardState,
    mouse: MouseAssembler,
    touch: TouchAssembler,
    /// the task the keyboard focus is in (the one brought to the front)
    front: Option<i32>,
}

impl WaylandLink {
    pub fn new(density: i32, log: bool) -> Arc<WaylandLink> {
        Arc::new(WaylandLink {
            registry: WindowRegistry::new(),
            handle: OnceLock::new(),
            data: Arc::new(Default::default()),
            window: OnceLock::new(),
            task: OnceLock::new(),
            density,
            log,
            app_id_prefix: OnceLock::new(),
            input: OnceLock::new(),
            insets: OnceLock::new(),
            force_stop: OnceLock::new(),
            out: Mutex::new((0, 0, 0)),
            default_size: OnceLock::new(),
            labeler: OnceLock::new(),
            icons: OnceLock::new(),
            splash: OnceLock::new(),
            pending_splash: Mutex::new(Default::default()),
            sizes_file: OnceLock::new(),
            sizes: Mutex::new(None),
            night: Mutex::new(None),
            output_scale: std::sync::atomic::AtomicI32::new(1),
            last_scale120: std::sync::atomic::AtomicU32::new(0),
            last_cfg: Mutex::new(Default::default()),
            cfg_sent: Mutex::new(Default::default()),
            backgrounds: Mutex::new(Default::default()),
            bounds: Mutex::new(Default::default()),
            pending: Mutex::new(Default::default()),
            // ids as `InputDevices` lists them: 1 touchscreen, 2 keyboard, 3 mouse
            capture_task: Mutex::new(None),
            ib: Mutex::new(InputBridge { kb: KeyboardState::new(2), mouse: MouseAssembler::new(3, 0), touch: TouchAssembler::new(1, 0), front: None }),
        })
    }

    /// What a window of the task is called: the label the task's root activity gave it (`TaskDescription`, as the real recents screen shows
    /// it), else the activity's own `android:label`, else the application's, else the package name. NEVER the window's own title
    /// (`pkg/Activity`, the component name) or an activity's `setTitle`.
    pub fn title_for(&self, task: i32, package: &str) -> String {
        let t = self.task.get();
        if let Some(l) = t.and_then(|t| t.task_description_label(task)) {
            return l;
        }
        if let Some(f) = self.labeler.get() {
            if let Some((pkg, class)) = t.and_then(|t| t.task_root_component(task)) {
                if let Some(l) = f(&pkg, &class) {
                    return l;
                }
            }
            if let Some(l) = f(package, "") {
                return l;
            }
        }
        package.to_string()
    }

    /// `WindowAdded { task, title, package }`: the first window of a task names the compositor window (a dialog must not rename it).
    /// `window_title` is the Android window's own title: only logged, the toplevel's title is the app's label ([`Self::title_for`]).
    pub fn window_added(&self, task: i32, package: &str, window_title: &str) {
        if self.registry.window_for_task(task).is_some() {
            return;
        }
        let title = self.title_for(task, package);
        self.say(format!("window of task {task}: title {title:?} (android window title {window_title:?})"));
        let mut info = WindowInfo::new(package, &title);
        if let Some(p) = self.app_id_prefix.get() {
            info.app_id = Some(format!("{p}{package}"));
        }
        info.initial_size = self.remembered_size(package);
        info.background = self.backgrounds.lock().unwrap_or_else(|e| e.into_inner()).get(package).copied();
        info.dark = *self.night.lock().unwrap_or_else(|e| e.into_inner());
        info.icon = self.icons.get().and_then(|f| f(package)).map(|(size, rgba)| Arc::new(rbwayland::IconImage { size, rgba }));
        self.registry.set(task, info);
        if let Some(h) = self.handle.get() {
            h.window_changed(task);
        }
    }

    /// An activity of `task` needs a starting window (a splash screen): resolves its look from its theme (slow: the caller is a worker) and
    /// parks it for rbwm's `StartingWindowAdded`. Returns false when the theme wants none or this is not a desktop / phone window path.
    pub fn starting_wanted(&self, task: i32, package: &str, class: &str) -> bool {
        let Some(f) = self.splash.get() else { return false };
        let t0 = std::time::Instant::now();
        let night = self.night.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(false);
        let Some(mut c) = f(package, class, night) else {
            self.say(format!("task {task}: {package}/{class} asks for no starting window"));
            return false;
        };
        c.dpi_per_logical = self.density;
        self.backgrounds.lock().unwrap_or_else(|e| e.into_inner()).insert(package.to_string(), c.background);
        self.say(format!("task {task}: starting window for {package}/{class} resolved in {} ms: background {:#010x}, icon {}", t0.elapsed().as_millis(), c.background, c.icon.is_some()));
        self.pending_splash.lock().unwrap_or_else(|e| e.into_inner()).insert(task, (Arc::new(c), package.to_string(), t0));
        true
    }

    /// rbwm's `StartingWindowAdded`: the toplevel is created now (the app has no window yet) with the splash as its first picture.
    pub fn starting_added(&self, task: i32) {
        let Some((content, package, t0)) = self.pending_splash.lock().unwrap_or_else(|e| e.into_inner()).remove(&task) else { return };
        if self.registry.window_for_task(task).is_none() {
            self.window_added(task, &package, "");
        }
        if self.registry.set_starting(task, Some(content)) {
            self.say(format!("task {task}: starting window up ({} ms after the request)", t0.elapsed().as_millis()));
            if let Some(h) = self.handle.get() {
                h.window_changed(task);
            }
        }
    }

    /// rbwm's `StartingWindowRemoved`. `drawn`: the activity's first window drew, so the splash leaves in the commit that shows it;
    /// otherwise (destroyed, died, timed out) it goes at once.
    pub fn starting_removed(&self, task: i32, drawn: bool) {
        self.pending_splash.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        let changed = if drawn { self.registry.release_starting(task) } else { self.registry.set_starting(task, None) };
        self.say(format!("task {task}: starting window {}", if drawn { "released (the activity drew)" } else { "removed" }));
        if changed {
            if let Some(h) = self.handle.get() {
                h.window_changed(task);
            }
        }
    }

    /// The task's window is now the picture-in-picture window (`Some`), its params / bounds changed, or it stopped being one (`None`):
    /// `rbwayland` makes it a small always-on-top surface (layer-shell overlay or a fixed-size toplevel) with the app's controls on hover.
    pub fn pip_changed(&self, task: i32, pip: Option<&rbsvc_task::PipWindow>) {
        if pip.is_some() && self.registry.window_for_task(task).is_none() {
            // the task was made for the activity that left its task: its first window was added to the old one, so nothing named this one yet
            let package = pip.map(|p| p.package.clone()).unwrap_or_default();
            self.window_added(task, &package, "");
        }
        let info = pip.map(|w| {
            let img = |i: &rbsvc_task::PipIcon| {
                // straight RGBA, square: a non-square icon is centred on a transparent square
                let n = i.width.max(i.height).max(1);
                let mut rgba = vec![0u8; (n * n * 4) as usize];
                for y in 0..i.height {
                    for x in 0..i.width {
                        let (ox, oy) = (x + (n - i.width) / 2, y + (n - i.height) / 2);
                        let (s, d) = (((y * i.width + x) * 4) as usize, ((oy * n + ox) * 4) as usize);
                        if s + 4 <= i.rgba.len() {
                            rgba[d..d + 4].copy_from_slice(&i.rgba[s..s + 4]);
                        }
                    }
                }
                Arc::new(rbwayland::IconImage { size: n, rgba })
            };
            Arc::new(rbwayland::PipInfo {
                size_px: (w.bounds[2] - w.bounds[0], w.bounds[3] - w.bounds[1]),
                aspect_milli: (w.aspect * 1000.0).round() as i32,
                title: w.title.clone(),
                subtitle: w.subtitle.clone(),
                actions: w
                    .actions
                    .iter()
                    .take(3)
                    .map(|a| rbwayland::PipControl { index: a.index, label: a.title.clone(), description: a.description.clone(), enabled: a.enabled, show_icon: a.show_icon, icon: a.icon.as_deref().map(img) })
                    .collect(),
                custom_close: w.close_action.is_some(),
                stashed: w.stashed,
            })
        });
        self.say(format!("task {task}: picture-in-picture window {}", match &info {
            Some(i) => format!("{}x{} px aspect {} with {} action(s)", i.size_px.0, i.size_px.1, i.aspect_milli as f32 / 1000.0, i.actions.len()),
            None => "ended".into(),
        }));
        if self.registry.set_pip(task, info) {
            if let Some(h) = self.handle.get() {
                h.window_changed(task);
            }
        }
    }

    /// The global configuration's ui mode changed (`Configuration.uiMode`): dark title bars while Android is in night mode.
    pub fn ui_mode_changed(&self, ui_mode: i32) {
        let night = match ui_mode & 0x30 {
            0x20 => Some(true),
            0x10 => Some(false),
            _ => None,
        };
        *self.night.lock().unwrap_or_else(|e| e.into_inner()) = night;
        // the window manager's own global configuration (what relayout replies and window configuration changes merge in) follows too:
        // without it every relayout puts the old night bit back into the app's configuration
        if let (Some(n), Some(w)) = (night, self.window.get()) {
            w.with_wm(|wm| wm.set_night_mode(n));
        }
        for t in self.registry.tasks() {
            if self.registry.set_dark(t, night) {
                if let Some(h) = self.handle.get() {
                    h.window_changed(t);
                }
            }
        }
    }

    /// `WindowTitled`: an Android window title (`Activity.setTitle`, the component name) does not name the desktop window.
    pub fn window_titled(&self, _task: i32, _title: &str) {}

    /// The task's `TaskDescription` label changed (`Activity.setTaskDescription`): the title follows, as the real recents screen does.
    pub fn task_label_changed(&self, task: i32) {
        let Some(info) = self.registry.window_for_task(task) else { return };
        let title = self.title_for(task, &info.package);
        if self.registry.set_title(task, &title) {
            self.say(format!("window of task {task}: title now {title:?}"));
            if let Some(h) = self.handle.get() {
                h.window_changed(task);
            }
        }
    }

    // ---- the size of an app's window is remembered ----------------------------------------------------------------------

    fn with_sizes<R>(&self, f: impl FnOnce(&mut std::collections::BTreeMap<String, (i32, i32)>) -> R) -> R {
        let mut g = self.sizes.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(|| {
            let mut m = std::collections::BTreeMap::new();
            if let Some(Ok(text)) = self.sizes_file.get().map(std::fs::read_to_string) {
                for l in text.lines() {
                    let v: Vec<&str> = l.split_whitespace().collect();
                    if let [p, w, h] = v[..] {
                        if let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>()) {
                            m.insert(p.to_string(), (w, h));
                        }
                    }
                }
            }
            m
        });
        f(m)
    }

    /// The content size (logical pixels) this package's window had last time.
    pub fn remembered_size(&self, package: &str) -> Option<(i32, i32)> {
        self.with_sizes(|m| m.get(package).copied()).map(|(w, h)| (w.clamp(320, 4096), h.clamp(480, 4096)))
    }

    /// A window settled on a size (not while dragging, not maximized / fullscreen): the next launch of the app starts with it.
    fn remember_size(&self, package: &str, logical: (i32, i32)) {
        let changed = self.with_sizes(|m| m.insert(package.to_string(), logical) != Some(logical));
        if !changed {
            return;
        }
        if let Some(path) = self.sizes_file.get() {
            let text = self.with_sizes(|m| m.iter().map(|(p, (w, h))| format!("{p} {w} {h}\n")).collect::<String>());
            if let Some(d) = path.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(path, text);
        }
    }

    /// A task was created: when its app's window was resized last time, the app starts at that size (no relaunch after the window shows).
    pub fn task_created(&self, task: i32, package: &str) {
        if self.input.get().is_none() {
            return;
        }
        let (Some(t), Some(w)) = (self.task.get(), self.window.get()) else { return };
        // a desktop task has bounds of its own from the start: its last window size, else the default window size (never "the display")
        let Some((lw, lh)) = self.remembered_size(package).or_else(|| self.default_size.get().copied()) else { return };
        let Some(scale) = self.out_scale() else { return };
        let (pw, ph) = (to_px(lw, scale), to_px(lh, scale));
        let dpi = self.density_for(scale);
        let r = w.with_wm(|wm| wm.set_task_bounds(TaskId(task), Rect { left: 0, top: 0, right: pw, bottom: ph }));
        t.resize_task_with_density(task, rbabi_window::geometry::Rect::new(0, 0, pw, ph), dpi);
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).insert(task, (pw, ph));
        self.say(format!("task {task} ({package}) starts with its own bounds {lw}x{lh} logical = {pw}x{ph} px @{dpi} dpi -> {r:?}"));
    }

    /// The last bounds (Android pixels) the task's own window was given.
    pub fn task_bounds(&self, task: i32) -> Option<(i32, i32)> {
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).get(&task).copied()
    }

    /// scale x 120 of the display the apps are laid out for (`None` before any window / output is known).
    fn out_scale(&self) -> Option<u32> {
        let last = self.last_scale120.load(std::sync::atomic::Ordering::Relaxed);
        if last > 0 {
            Some(last)
        } else {
            Some(self.output_scale.load(std::sync::atomic::Ordering::Relaxed).max(1) as u32 * 120)
        }
    }

    /// The task went away (`ShellTasks::task_removed`), NOT a window of it (`WindowRemoved` of a dialog must not close the task's window).
    pub fn task_removed(&self, task: i32) {
        self.pending_splash.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.registry.remove(task);
        if let Some(h) = self.handle.get() {
            h.window_removed(task);
        }
    }

    pub fn say(&self, m: String) {
        if self.log {
            eprintln!("rbserver: wayland: {m}");
        }
    }
}

impl WindowSizeSink for WaylandLink {
    /// The compositor decided a window's size (every `xdg_toplevel.configure` that changes size, state or scale).
    ///
    /// Display model of the desktop windows (docs/NATIVE.md "Size, scale and density"): the Android display IS the focused window (dialogs,
    /// menus and popups are laid out against the display), its size in Android pixels is `logical size * output scale` and its density is
    /// `--dpi * output scale` (1 dp = 1 logical pixel at the default 160), so apps keep their dp size on every output scale and only get
    /// sharper. rbwm (window frames, insets, relayout configuration) and the activity-task service (`LaunchActivityItem` and later
    /// configuration changes: `screenWidthDp`, `smallestScreenWidthDp`, `densityDpi`, orientation, bounds) are fed the same numbers.
    /// While the user drags a window edge (`resizing`) nothing is applied; the configure that ends the drag is, so an app that
    /// handles no configuration change is relaunched once, not on every pixel.
    fn window_size(&self, task: i32, s: WindowSize) {
        // the picture-in-picture window: its size is Android's own (the pinned task's bounds), the user's resize reaches the task as new bounds
        if self.registry.window_for_task(task).is_some_and(|w| w.pip.is_some()) {
            if let Some(t) = self.task.get() {
                if let Some(p) = t.pip_window(task) {
                    let (w, h) = (p.bounds[2] - p.bounds[0], p.bounds[3] - p.bounds[1]);
                    if (w - s.width_px).abs() > 1 || (h - s.height_px).abs() > 1 {
                        t.pip_set_bounds(task, [p.bounds[0], p.bounds[1], p.bounds[0] + s.width_px, p.bounds[1] + s.height_px]);
                        self.say(format!("window_size: picture-in-picture task {task} resized to {}x{}", s.width_px, s.height_px));
                    }
                }
            }
            return;
        }
        // an app that handles the size changes itself (`android:configChanges`) follows a drag live (rbwayland throttles to ~30 Hz); an app
        // that would be relaunched for each one gets only the size where the drag ends (rbwayland stretches its picture meanwhile)
        let live = self.task.get().is_some_and(|t| t.task_handles_resize(task));
        if self.input.get().is_some() && s.states.resizing && !s.states.fullscreen && self.out.lock().unwrap_or_else(|e| e.into_inner()).0 != 0 {
            // A DRAG, as real Android's freeform resize does it: the window's new FRAME goes to the app at once (rbwm task bounds -> `IWindow.resized`
            // with the new frame -> ViewRootImpl lays out and draws at the new size, no relaunch, no Configuration change); the Configuration
            // (`screenWidthDp`...) follows when the drag ends, since an app that does not handle it is relaunched by it, or live (<= 30 Hz) for an app
            // that declares `configChanges`.
            self.apply_frame(task, s);
            let now = std::time::Instant::now();
            let mut last = self.last_cfg.lock().unwrap_or_else(|e| e.into_inner());
            let every = if live {
                std::time::Duration::from_millis(33)
            } else {
                // an app that would be relaunched by the Configuration: only when the size crosses a window-size-class breakpoint (the layout
                // changes there: phone / tablet / desktop), at most every 400 ms; the exact one follows when the drag ends
                let dpi = self.density_for(s.scale120).max(1) as i64;
                let dp = |px: i32| (px as i64 * 160 / dpi) as i32;
                let now_dp = (dp(s.width_px), dp(s.height_px));
                let crossed = match self.cfg_sent.lock().unwrap_or_else(|e| e.into_inner()).get(&task) {
                    Some(&(w, h)) => size_class(w, h) != size_class(now_dp.0, now_dp.1),
                    None => false,
                };
                if !crossed {
                    drop(last);
                    self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(task, s);
                    return;
                }
                std::time::Duration::from_millis(400)
            };
            if last.get(&task).is_some_and(|t| now.duration_since(*t) < every) {
                drop(last);
                if !live {
                    self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(task, s);
                }
                return;
            }
            last.insert(task, now);
        }
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.apply_size(task, s);
        if self.input.get().is_some() && !s.states.resizing && !s.states.maximized && !s.states.fullscreen && s.scale120 > 0 {
            if let Some(w) = self.registry.window_for_task(task) {
                let k = s.scale120 as i64;
                self.remember_size(&w.package, (((s.width_px as i64 * 120 + k / 2) / k) as i32, ((s.height_px as i64 * 120 + k / 2) / k) as i32));
            }
        }
    }
}

impl WaylandLink {
    /// Android density of a window at this scale (`scale120` = scale * 120).
    pub fn density_for(&self, scale120: u32) -> i32 {
        ((self.density as i64 * scale120.max(1) as i64 + 60) / 120) as i32
    }

    /// The Android display for a window of this size: with an insets profile (`--insets-profile`) the natural size and the rotation the
    /// profile says (a phone held sideways is a rotated portrait display), else the window's size as it is.
    /// The Android display of the desktop windows: a fixed room that only GROWS (big enough for the largest window), with one density. It is NOT the
    /// focused window: each task has its own bounds / configuration from its own window, and no task follows the display
    /// (`set_display_size_keep_tasks`), so resizing or focusing window A never changes window B.
    fn grow_display(&self, wm: &mut rbwm::WindowManager, w: i32, h: i32, density: i32) {
        // a room of windows, not a screen: a phone profile (`--insets-profile`) is every window's own, not the display's
        if let Some(i) = self.insets.get() {
            i.mark_room();
            wm.set_shell_insets_room(true);
        }
        let _ = wm.set_display_size_keep_tasks(0, w, h, density);
    }

    fn set_display(&self, wm: &mut rbwm::WindowManager, w: i32, h: i32, density: i32, fullscreen: bool) {
        match self.insets.get() {
            Some(i) => {
                let (nw, nh, rot) = i.display_for_window(w, h, fullscreen);
                let _ = wm.set_display_size(0, nw, nh, density);
                let _ = wm.set_display_rotation(0, rot);
            }
            None => {
                let _ = wm.set_display_size(0, w, h, density);
            }
        }
    }

    /// The FRAME of a desktop window: the display room (once, fixed) and this task's rbwm bounds, which rbwm turns into the window's new frame for the
    /// app (`IWindow.resized` / the next relayout). No Android Configuration. Returns (this was the first window, the default window size in pixels).
    fn apply_frame(&self, task: i32, s: WindowSize) -> (bool, (i32, i32)) {
        let Some(w) = self.window.get() else { return (false, (0, 0)) };
        let dpi = self.density_for(s.scale120);
        self.last_scale120.store(s.scale120, std::sync::atomic::Ordering::Relaxed);
        // the display: FIXED room for the largest window (4096 logical px, the biggest window we allow) with one density. It is not the focused window
        // and it does not change while windows are dragged (every change would reconfigure every window's maxBounds).
        let base = self.default_size.get().map(|&(dw, dh)| (to_px(dw, s.scale120), to_px(dh, s.scale120))).unwrap_or((0, 0));
        let room = to_px(4096, s.scale120);
        let (first, grew, disp) = {
            let mut last = self.out.lock().unwrap_or_else(|e| e.into_inner());
            let first = last.0 == 0;
            let nw = last.0.max(s.width_px).max(base.0).max(room);
            let nh = last.1.max(s.height_px).max(base.1).max(room);
            let nd = if first { dpi } else { last.2 };
            let grew = first || (nw, nh) != (last.0, last.1);
            *last = (nw, nh, nd);
            (first, grew, *last)
        };
        if grew {
            w.with_wm(|wm| self.grow_display(wm, disp.0, disp.1, disp.2));
            self.say(format!("window_size: display room {}x{} @{} dpi (fixed density)", disp.0, disp.1, disp.2));
        }
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).insert(task, (s.width_px, s.height_px));
        let r = w.with_wm(|wm| wm.set_task_bounds(TaskId(task), Rect { left: 0, top: 0, right: s.width_px, bottom: s.height_px }));
        self.say(format!("window_size: frame of task {task} {}x{} (resizing={}) -> {r:?}", s.width_px, s.height_px, s.states.resizing));
        (first, base)
    }

    fn apply_size(&self, task: i32, s: WindowSize) {
        let Some(w) = self.window.get() else { return };
        let r = w.with_wm(|wm| {
            let r = wm.set_task_bounds(TaskId(task), Rect { left: 0, top: 0, right: s.width_px, bottom: s.height_px });
            if s.states.fullscreen {
                self.set_display(wm, s.width_px, s.height_px, self.density, true);
            }
            r
        });
        if s.states.fullscreen {
            // a phone: the window is the screen, and turning it turns the display (the tasks follow: screenWidthDp, orientation)
            if let (Some(t), Some(i)) = (self.task.get(), self.insets.get()) {
                if i.has_bars() {
                    t.set_display_follow(s.width_px, s.height_px, self.density);
                }
            }
        }
        self.say(format!("window_size task {task} {}x{} fullscreen={} activated={} resizing={} scale {} -> {r:?}", s.width_px, s.height_px, s.states.fullscreen, s.states.activated, s.states.resizing, s.scale120 as f32 / 120.0));
        if self.input.get().is_none() || s.states.fullscreen {
            return;
        }
        // ---- desktop windows: every task has its OWN bounds / configuration from its own window (freeform windowing) ----
        let dpi = self.density_for(s.scale120);
        let (first, base) = self.apply_frame(task, s);
        let Some(t) = self.task.get() else { return };
        let rect = [0, 0, s.width_px, s.height_px];
        if first {
            // tasks created from now on start at the default window size at this scale; this one at its own window's
            let (dw, dh) = if base.0 > 0 { base } else { (s.width_px, s.height_px) };
            t.set_display_layout(dw, dh, dpi, &[(task, rect)]);
        } else {
            t.resize_task_with_density(task, rbabi_window::geometry::Rect::new(0, 0, s.width_px, s.height_px), dpi);
        }
        self.cfg_sent.lock().unwrap_or_else(|e| e.into_inner()).insert(task, (s.width_px * 160 / dpi.max(1), s.height_px * 160 / dpi.max(1)));
        self.say(format!("window_size: task {task} configuration {}x{} px @{dpi} dpi = {}x{} dp", s.width_px, s.height_px, s.width_px * 160 / dpi.max(1), s.height_px * 160 / dpi.max(1)));
    }
}

impl WindowCloseSink for WaylandLink {
    fn window_close(&self, task: i32) {
        let Some(t) = self.task.get() else { return };
        // closing the window of an app = stopping the app (a desktop window has no recents to come back from)
        let package = self.registry.window_for_task(task).map(|w| w.package);
        let ok = t.remove_task(task);
        if let (Some(p), Some(f)) = (&package, self.force_stop.get()) {
            f(p);
        }
        self.say(format!("window_close task {task} -> remove_task {ok}, force-stop {package:?}"));
    }

    fn pip_expand(&self, task: i32) {
        let ok = self.task.get().is_some_and(|t| t.pip_expand(task));
        self.say(format!("picture-in-picture task {task}: expand -> {ok}"));
    }

    fn pip_close(&self, task: i32) {
        // closing the PiP window finishes the activity (not the app: the activity of the host task, if any, lives on)
        let ok = self.task.get().is_some_and(|t| t.pip_close(task));
        self.say(format!("picture-in-picture task {task}: close -> {ok}"));
    }

    fn pip_action(&self, task: i32, index: u32) {
        let ok = self.task.get().is_some_and(|t| t.pip_invoke_action(task, index));
        self.say(format!("picture-in-picture task {task}: action {index} -> {ok}"));
    }
}

/// The window-size class of a window of `w` x `h` dp, as Compose's `WindowSizeClass` / Material's breakpoints and the smallest-width qualifiers cut
/// it: (width: < 600 / 600 / 840 / 1200, height: < 480 / 480 / 900, smallest width: < 600 / 600 / 720). A layout switches only where the class changes.
pub fn size_class(w: i32, h: i32) -> (u8, u8, u8) {
    let n = |v: i32, cuts: &[i32]| cuts.iter().filter(|c| v >= **c).count() as u8;
    (n(w, &[600, 840, 1200]), n(h, &[480, 900]), n(w.min(h), &[600, 720]))
}

/// Logical -> Android pixels at `scale120`, rounded.
fn to_px(v: i32, scale120: u32) -> i32 {
    ((v as i64 * scale120 as i64 + 60) / 120) as i32
}

fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

impl WaylandLink {
    fn send_motion(&self, v: Vec<rbinput::event::NotifyMotionArgs>) {
        if let Some(i) = self.input.get() {
            for a in v {
                i.notify_motion(a);
            }
        }
    }

    fn send_key(&self, mut a: rbinput::event::NotifyKeyArgs) {
        a.display_id = 0;
        a.policy_flags = POLICY_FLAG_PASS_TO_USER;
        if let Some(i) = self.input.get() {
            i.notify_key(a);
        }
    }

    /// A character typed as key events on the US layout (an input method's commit). Characters Android cannot get from a key are dropped.
    fn type_text(&self, ib: &mut InputBridge, s: &str) {
        let held = ib.kb.meta_state();
        for ch in s.chars() {
            let Some((code, shift)) = keymap::ascii_key(ch) else {
                self.say(format!("input: no key for {ch:?} (non-ASCII text needs an Android input method): dropped"));
                continue;
            };
            let meta = held | if shift { AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON } else { 0 };
            let now = now_ns();
            for action in [AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP] {
                self.send_key(rbinput::event::NotifyKeyArgs { id: 0, event_time: now, device_id: 2, source: AINPUT_SOURCE_KEYBOARD, display_id: 0, policy_flags: POLICY_FLAG_PASS_TO_USER, action, flags: AKEY_EVENT_FLAG_FROM_SYSTEM, key_code: code, scan_code: 0, meta_state: meta, down_time: now });
            }
        }
    }

    /// The input source applied a pointer capture request (`InputGlue`'s observer, on its thread): the mouse becomes a relative device
    /// (`SOURCE_MOUSE_RELATIVE`: the old stream of a held button ends in the old source) and the compositor's pointer is locked to the window
    /// of the task that has the capture, or given back.
    pub fn capture_changed(&self, c: crate::inputglue::CaptureChange) {
        let now = now_ns();
        let on = c.mode != rbinput::dispatcher::PointerCaptureMode::Uncaptured;
        {
            let mut ib = self.ib.lock().unwrap_or_else(|e| e.into_inner());
            let m = ib.mouse.set_captured(now, on);
            self.send_motion(m);
        }
        let prev = std::mem::replace(&mut *self.capture_task.lock().unwrap_or_else(|e| e.into_inner()), c.task);
        self.say(format!("pointer capture {:?}: task {:?} (was {:?})", c.mode, c.task, prev));
        if let Some(h) = self.handle.get() {
            if let Some(p) = prev.filter(|p| Some(*p) != c.task) {
                h.set_pointer_capture(p, false);
            }
            if let Some(t) = c.task {
                h.set_pointer_capture(t, true);
            }
        }
    }

    /// Raise the task of the window that got the keyboard focus (all desktop windows share the display origin, the dispatcher routes to the top one).
    ///
    /// `ib.front` is only a cache of the last raise: Android moves tasks by itself too (`startActivity` of another app, a finishing task), so the shortcut is
    /// valid only while the task manager's REAL focused task is still this one. A stale cache left a shown window's activity Stopped (a flat background
    /// colour) until another event resumed it. The decision is logged (always, rate limited: one line per change of the shell's front window).
    fn raise(&self, ib: &mut InputBridge, task: i32) {
        let real = self.task.get().and_then(|t| t.focused_task());
        if ib.front == Some(task) && real.map_or(true, |r| r == task) {
            return;
        }
        let stale = ib.front == Some(task);
        ib.front = Some(task);
        if let Some(t) = self.task.get() {
            let ok = t.move_task_to_front(task, 0);
            // at most 4 lines a second (a task that cannot take focus, like a PiP window, would otherwise log on every touch)
            static LAST_LOG_NS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
            let now = now_ns();
            if now - LAST_LOG_NS.load(std::sync::atomic::Ordering::Relaxed) >= 250_000_000 {
                LAST_LOG_NS.store(now, std::sync::atomic::Ordering::Relaxed);
                eprintln!("rbserver: window focus: task {task} raised (android front was {real:?}, cache {}) -> move_task_to_front {ok}", if stale { "STALE" } else { "ok" });
            }
        }
    }
}

impl InputSink for WaylandLink {
    fn input(&self, task: i32, _time_ms: u32, ev: InputEvent) {
        let now = now_ns();
        let mut ib = self.ib.lock().unwrap_or_else(|e| e.into_inner());
        match ev {
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMotion { x, y } => {
                // all desktop windows share the display origin and the dispatcher routes to the top one: the window under the pointer is
                // the one a click is for, even before the compositor gives it the keyboard focus (which arrives after the press)
                if matches!(ev, InputEvent::PointerEnter { .. }) {
                    self.raise(&mut ib, task);
                }
                let m = ib.mouse.motion(now, x, y);
                self.send_motion(m);
            }
            InputEvent::PointerLeave => {}
            // the compositor's pointer is locked to the window: the mouse look of a game. Only while Android has the capture (else the
            // movement is nobody's)
            InputEvent::RelativeMotion { dx, dy } => {
                let m = ib.mouse.relative_motion(now, dx, dy);
                self.send_motion(m);
            }
            InputEvent::PointerLock { locked } => self.say(format!("input: pointer of task {task} {}", if locked { "locked" } else { "free" })),
            InputEvent::PointerButton { button, pressed } => {
                if pressed {
                    self.raise(&mut ib, task);
                }
                if let Some(b) = keymap::evdev_button_to_android(button) {
                    let meta = ib.kb.meta_state();
                    ib.mouse.set_meta_state(meta);
                    let m = ib.mouse.button(now, b, pressed);
                    self.send_motion(m);
                }
            }
            // Wayland: positive = down / right. Android: VSCROLL positive = up, HSCROLL positive = right
            InputEvent::Scroll { v, h } => {
                let m = ib.mouse.scroll(now, -v, h);
                self.send_motion(m);
            }
            InputEvent::TouchDown { id, x, y } => {
                // a finger on a window is a focus request too (on the phone the shell may show a window without a fresh keyboard enter)
                self.raise(&mut ib, task);
                ib.touch.down(id, x, y, 1.0)
            }
            InputEvent::TouchMotion { id, x, y } => ib.touch.motion(id, x, y, 1.0),
            InputEvent::TouchUp { id } => ib.touch.up(id),
            InputEvent::TouchFrame => {
                let m = ib.touch.frame(now);
                self.send_motion(m);
            }
            InputEvent::TouchCancel => {
                ib.touch.cancel();
                let m = ib.touch.frame(now);
                self.send_motion(m);
            }
            InputEvent::KeyboardEnter { .. } => self.raise(&mut ib, task),
            InputEvent::KeyboardLeave => {
                for k in ib.kb.reset(now) {
                    self.send_key(k);
                }
            }
            InputEvent::Key { scancode, pressed } => {
                // Escape is the desktop's Back
                let code = if scancode == 1 { Some(4) } else { keymap::evdev_to_android(scancode) };
                match code {
                    Some(c) => {
                        let k = ib.kb.key(now, scancode as i32, c, pressed);
                        self.send_key(k);
                    }
                    None => self.say(format!("input: evdev key {scancode} has no Android key code")),
                }
            }
            InputEvent::Text(s) => self.type_text(&mut ib, &s),
            InputEvent::DeleteSurrounding { before, .. } => {
                for _ in 0..before.min(64) {
                    for action in [AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP] {
                        self.send_key(rbinput::event::NotifyKeyArgs { id: 0, event_time: now, device_id: 2, source: AINPUT_SOURCE_KEYBOARD, display_id: 0, policy_flags: POLICY_FLAG_PASS_TO_USER, action, flags: AKEY_EVENT_FLAG_FROM_SYSTEM, key_code: 67, scan_code: 0, meta_state: 0, down_time: now });
                    }
                }
            }
        }
    }
}

impl OutputSink for WaylandLink {
    fn output_changed(&self, o: &OutputInfo) {
        let Some(w) = self.window.get() else { return };
        let desktop = self.input.get().is_some();
        if desktop && self.out.lock().unwrap_or_else(|e| e.into_inner()).0 == 0 {
            // no window yet: apps that start now already get the output's (integer) scale; a fractional preferred scale refines it per window
            if let (Some(t), Some((dw, dh))) = (self.task.get(), self.default_size.get()) {
                let sc = o.scale.max(1);
                self.output_scale.store(sc, std::sync::atomic::Ordering::Relaxed);
                t.set_display(dw * sc, dh * sc, self.density_for(sc as u32 * 120));
            }
        }
        w.with_wm(|wm| {
            // desktop windows size the display themselves (`window_size`); the phone's compositor output IS the display
            if !desktop {
                self.set_display(wm, o.width, o.height, self.density, true);
            }
            if o.refresh_mhz > 0 {
                let _ = wm.set_display_refresh_rate(0, o.refresh_mhz as f32 / 1000.0);
            }
        });
        self.say(format!("output {} {}x{} @{} mHz", o.name, o.width, o.height, o.refresh_mhz));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_window_names_the_task_title_follows_removal_is_by_task() {
        let l = WaylandLink::new(400, false);
        let _ = l.labeler.set(Arc::new(|pkg: &str, class: &str| (pkg == "com.a" && class.is_empty()).then(|| "Example App".to_string())));
        l.window_added(3, "com.a", "com.a/com.a.Main");
        l.window_added(3, "com.a", "A dialog"); // a later window of the task must not rename it
        assert_eq!(l.registry.window_for_task(3).unwrap().title, "Example App"); // the app's label, not the component name
        l.window_titled(3, "Renamed"); // an Android window title never names the desktop window
        assert_eq!(l.registry.window_for_task(3).unwrap().title, "Example App");
        assert_eq!(l.registry.window_for_task(3).unwrap().app_id(), "android.com.a");
        l.window_titled(9, "unknown task"); // ignored
        assert!(l.registry.window_for_task(9).is_none());
        l.task_removed(3);
        assert!(l.registry.window_for_task(3).is_none());
    }

    fn fake_content() -> rbwayland::StartingContent {
        rbwayland::StartingContent { background: 0xff112233, icon: None, icon_background: None, branding: None, show_icon: true, dpi_per_logical: 0 }
    }

    /// The glue of a starting window: resolved when wanted (the link's density put in), the toplevel's registry entry made when rbwm announces it
    /// (before any Android window exists), released when the activity drew, gone for good when it died, and forgotten with its task.
    #[test]
    fn a_starting_window_goes_from_wanted_to_announced_to_released_or_removed() {
        let l = WaylandLink::new(160, false);
        let _ = l.labeler.set(Arc::new(|_: &str, _: &str| Some("Example App".to_string())));
        // no resolver: nothing is wanted; a theme that asks for none (translucent): nothing either
        assert!(!l.starting_wanted(3, "com.a", "com.a.Main"));
        let _ = l.splash.set(Arc::new(|pkg: &str, class: &str, night: bool| (pkg == "com.a" && class == "com.a.Main" && !night).then(fake_content)));
        assert!(!l.starting_wanted(4, "com.b", "com.b.Main"));
        assert!(l.registry.window_for_task(4).is_none());
        // wanted: still no window (rbwm has not said yes)
        assert!(l.starting_wanted(3, "com.a", "com.a.Main"));
        assert!(l.registry.window_for_task(3).is_none());
        // announced: the toplevel's entry exists with the splash and the link's dpi, and the title is the app's label
        l.starting_added(3);
        let w = l.registry.window_for_task(3).unwrap();
        assert_eq!(w.title, "Example App");
        let st = w.starting.unwrap();
        assert!(!st.release_when_drawn);
        assert_eq!((st.content.background, st.content.dpi_per_logical), (0xff112233, 160));
        // the real window's WindowAdded later does not make a second entry nor rename it
        l.window_added(3, "com.a", "com.a/com.a.Main");
        assert_eq!(l.registry.window_for_task(3).unwrap().title, "Example App");
        // the activity drew: released (stays until the compositor side has the app's picture)
        l.starting_removed(3, true);
        assert!(l.registry.window_for_task(3).unwrap().starting.unwrap().release_when_drawn);
        // died / destroyed / timed out: gone at once
        l.starting_removed(3, false);
        assert!(l.registry.window_for_task(3).unwrap().starting.is_none());

        // a request that rbwm turned down (the activity drew meanwhile) leaves nothing behind; the task going away forgets a parked one
        assert!(l.starting_wanted(5, "com.a", "com.a.Main"));
        l.starting_removed(5, false);
        l.starting_added(5);
        assert!(l.registry.window_for_task(5).is_none(), "a dropped request is not announced later");
        assert!(l.starting_wanted(6, "com.a", "com.a.Main"));
        l.task_removed(6);
        l.starting_added(6);
        assert!(l.registry.window_for_task(6).is_none());
        // night mode is passed to the resolver
        l.ui_mode_changed(0x20 | 1);
        assert!(!l.starting_wanted(7, "com.a", "com.a.Main"), "the fake only knows the day theme");
    }

    #[test]
    fn density_is_the_logical_density_times_the_output_scale() {
        let l = WaylandLink::new(160, false);
        assert_eq!(l.density_for(120), 160); // 1 dp = 1 logical pixel
        assert_eq!(l.density_for(240), 320); // HiDPI: the same dp size, twice the pixels
        assert_eq!(l.density_for(150), 200); // 125 %
        assert_eq!(l.density_for(180), 240); // 150 %
        let l = WaylandLink::new(192, false);
        assert_eq!(l.density_for(150), 240);
    }

    #[test]
    fn the_pip_window_gets_its_own_entry_app_id_and_actions_and_goes_back() {
        let l = WaylandLink::new(400, false);
        let _ = l.app_id_prefix.set("waydroid.".into());
        let w = rbsvc_task::PipWindow {
            task: 5,
            package: "com.v".into(),
            bounds: [600, 1500, 1040, 1750],
            aspect: 16.0 / 9.0,
            title: None,
            subtitle: None,
            actions: vec![rbsvc_task::PipAction { index: 0, title: "Pause".into(), description: String::new(), enabled: true, show_icon: true, icon: Some(Arc::new(rbsvc_task::PipIcon { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255] })) }],
            close_action: None,
            stashed: false,
            detached: false,
        };
        // a task made for the activity that left its task has no window entry yet: pip_changed makes it
        l.pip_changed(5, Some(&w));
        let info = l.registry.window_for_task(5).unwrap();
        assert_eq!(info.app_id(), "waydroid.com.v.pip");
        let p = info.pip.unwrap();
        assert_eq!((p.size_px, p.aspect_milli), ((440, 250), 1778));
        assert_eq!(p.actions.len(), 1);
        // a 2x1 icon sits on a transparent 2x2 square (rounded down: the first row)
        let icon = p.actions[0].icon.as_ref().unwrap();
        assert_eq!(icon.size, 2);
        assert_eq!(&icon.rgba[..8], &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(&icon.rgba[8..], &[0; 8]);
        l.pip_changed(5, None);
        assert_eq!(l.registry.window_for_task(5).unwrap().app_id(), "waydroid.com.v");
    }

    #[test]
    fn the_shell_bridges_prefix_names_the_compositor_window() {
        let l = WaylandLink::new(400, false);
        let _ = l.app_id_prefix.set("waydroid.".into());
        l.window_added(4, "com.b", "B");
        assert_eq!(l.registry.window_for_task(4).unwrap().app_id(), "waydroid.com.b");
        l.window_titled(4, "B2");
        assert_eq!(l.registry.window_for_task(4).unwrap().app_id(), "waydroid.com.b");
    }

    #[test]
    fn a_window_without_a_resolvable_label_is_called_by_its_package_never_by_the_component() {
        let l = WaylandLink::new(400, false);
        l.window_added(5, "com.nolabel", "com.nolabel/com.nolabel.Main");
        assert_eq!(l.registry.window_for_task(5).unwrap().title, "com.nolabel");
    }

    #[test]
    fn the_last_window_size_of_an_app_is_remembered_across_runs_and_clamped() {
        let dir = std::env::temp_dir().join(format!("rbwl-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("sizes");
        let a = WaylandLink::new(160, false);
        let _ = a.sizes_file.set(file.clone());
        assert_eq!(a.remembered_size("com.a"), None);
        a.remember_size("com.a", (640, 700));
        a.remember_size("com.b", (100, 100));
        // a new process (a new link) reads what was written
        let b = WaylandLink::new(160, false);
        let _ = b.sizes_file.set(file);
        assert_eq!(b.remembered_size("com.a"), Some((640, 700)));
        assert_eq!(b.remembered_size("com.b"), Some((320, 480))); // never below the minimum
        // a window of the app starts with it
        b.window_added(1, "com.a", "x");
        assert_eq!(b.registry.window_for_task(1).unwrap().initial_size, Some((640, 700)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A desktop WaylandLink with a real window manager (rbsvc-window over its fakes) and a real task service: what the two tests below drive.
    fn desktop_link() -> (Arc<WaylandLink>, WindowService, TaskService) {
        use rbsvc_task::fakes::*;
        let ws = WindowService::new(rbsvc_window::Deps::new(
            rbsvc_window::fakes::StaticCallers::new(),
            rbsvc_window::fakes::RecordingShell::new(),
            rbsvc_window::fakes::RecordingInput::new(),
            rbsvc_window::fakes::FakeSurfaceProvider::new(),
            rbwm::DisplaySpec::builtin(420, 760, 160),
        ));
        let hosts = rbsvc_task::Hosts {
            resolver: Arc::new(FakePackageResolver::new()),
            starter: Arc::new(RecordingProcessStarter::new()),
            wm: Arc::new(RecordingWm::new()),
            shell: Arc::new(RecordingShell::new()),
            clock: Arc::new(rbsvc_task::SystemClock::new()),
            permissions: Arc::new(rbsvc_task::AllowAllPermissions),
        };
        let ts = TaskService::new(rbsvc_task::TaskServiceConfig::default(), hosts);
        let l = WaylandLink::new(160, false);
        let _ = l.window.set(ws.clone());
        let _ = l.task.set(ts.clone());
        let _ = l.default_size.set((420, 760));
        let _ = l.input.set(crate::inputglue::InputGlue::start((420, 760), false));
        // two tasks, both exactly as large as the display (the case where "the display follows the focused window" resized the other)
        ws.with_wm(|wm| {
            for t in [1, 2] {
                wm.set_task(rbwm::TaskInfo::fullscreen(t, 0, Rect { left: 0, top: 0, right: 420, bottom: 760 })).unwrap();
            }
        });
        (l, ws, ts)
    }

    fn sized(w: i32, h: i32, activated: bool) -> WindowSize {
        WindowSize { width_px: w, height_px: h, scale120: 120, states: rbwayland::WindowStates { activated, ..Default::default() } }
    }

    /// Both a task's rbwm bounds and its Android configuration (what the app is told).
    fn own(ws: &WindowService, ts: &TaskService, t: i32) -> ((i32, i32), (i32, i32, i32)) {
        let b = ws.read_wm(|wm| wm.task_bounds(TaskId(t))).unwrap();
        let c = ts.task_config(Some(t));
        ((b.right - b.left, b.bottom - b.top), (c.screen_width_dp, c.screen_height_dp, c.density_dpi))
    }

    #[test]
    fn resizing_or_focusing_one_desktop_window_never_changes_the_size_of_another() {
        let (l, ws, ts) = desktop_link();
        l.window_size(1, sized(420, 760, true));
        l.window_size(2, sized(420, 760, true));
        let (a0, b0) = (own(&ws, &ts, 1), own(&ws, &ts, 2));
        assert_eq!((a0.0, b0.0), ((420, 760), (420, 760)));
        // A is dragged bigger (activated), then B is focused: every configure of B is for B's size only
        l.window_size(1, sized(640, 820, true));
        l.window_size(2, sized(420, 760, false));
        l.window_size(2, sized(420, 760, true)); // focus moves to B
        l.window_size(1, sized(640, 820, false));
        assert_eq!(own(&ws, &ts, 1), ((640, 820), (640, 820, 160)));
        assert_eq!(own(&ws, &ts, 2), ((420, 760), (420, 760, 160)), "B must keep its own size");
        // B is resized smaller while A is NOT focused, then A focused again: A keeps its own
        l.window_size(2, sized(360, 600, true));
        l.window_size(1, sized(640, 820, true));
        assert_eq!(own(&ws, &ts, 1), ((640, 820), (640, 820, 160)));
        assert_eq!(own(&ws, &ts, 2), ((360, 600), (360, 600, 160)));
        // the display is room for the largest window, with one density, and a new task starts at the default window size
        let d = ws.read_wm(|wm| wm.display_info(0)).unwrap();
        assert!(d.logical_width >= 640 && d.logical_height >= 820, "{}x{}", d.logical_width, d.logical_height);
        assert_eq!(ts.task_config(None).screen_width_dp, 420);
    }

    #[test]
    fn a_window_on_an_output_with_another_scale_has_its_own_density_and_nobody_elses_changes() {
        let (l, ws, ts) = desktop_link();
        l.window_size(1, sized(420, 760, true));
        l.window_size(2, sized(420, 760, true));
        // task 2's window moves to a HiDPI output: 2x pixels, 2x density = the same dp size; task 1 is untouched
        l.window_size(2, WindowSize { width_px: 840, height_px: 1520, scale120: 240, states: rbwayland::WindowStates { activated: true, ..Default::default() } });
        assert_eq!(own(&ws, &ts, 2), ((840, 1520), (420, 760, 320)));
        assert_eq!(own(&ws, &ts, 1), ((420, 760), (420, 760, 160)));
    }

    #[test]
    fn a_drag_sends_the_app_its_new_frame_at_once_but_the_configuration_only_when_it_ends() {
        let (l, ws, ts) = desktop_link();
        l.window_size(1, sized(420, 760, true));
        let drag = |w: i32, h: i32| WindowSize { width_px: w, height_px: h, scale120: 120, states: rbwayland::WindowStates { activated: true, resizing: true, ..Default::default() } };
        for w in [440, 480, 520, 560] {
            l.window_size(1, drag(w, 760));
            // the frame (rbwm task bounds -> IWindow.resized / relayout) follows every step ...
            assert_eq!(ws.read_wm(|wm| wm.task_bounds(TaskId(1))).map(|b| b.right - b.left), Some(w));
            // ... the Configuration (what may relaunch an app that does not handle it) stays what it was
            let c = ts.task_config(Some(1));
            assert_eq!((c.screen_width_dp, c.screen_height_dp), (420, 760), "no Configuration change during the drag");
        }
        // the drag ends: one consistent configuration change
        l.window_size(1, sized(560, 760, true));
        let c = ts.task_config(Some(1));
        assert_eq!((c.screen_width_dp, c.screen_height_dp), (560, 760));
        // the display did not move while the window was dragged (room for the biggest window, never the dragged one)
        let d = ws.read_wm(|wm| wm.display_info(0)).unwrap();
        assert!(d.logical_width >= 4096 && d.logical_height >= 4096);
    }

    #[test]
    fn size_classes_cut_at_the_material_breakpoints() {
        assert_eq!(size_class(420, 760), (0, 1, 0));
        assert_eq!(size_class(599, 760), (0, 1, 0));
        assert_eq!(size_class(600, 760), (1, 1, 1)); // medium width, smallest width 600
        assert_eq!(size_class(840, 700), (2, 1, 1));
        assert_eq!(size_class(900, 950), (2, 2, 2));
        assert_eq!(size_class(1200, 800), (3, 1, 2));
        assert_eq!(size_class(1300, 900), (3, 2, 2));
        assert_eq!(size_class(700, 400), (1, 0, 0));
    }

    #[test]
    fn a_drag_delivers_the_configuration_of_an_app_that_would_relaunch_only_at_a_breakpoint() {
        let (l, ws, ts) = desktop_link();
        l.window_size(1, sized(420, 760, true));
        let drag = |w: i32| WindowSize { width_px: w, height_px: 760, scale120: 120, states: rbwayland::WindowStates { activated: true, resizing: true, ..Default::default() } };
        let cfg_w = || ts.task_config(Some(1)).screen_width_dp;
        let frame_w = || ws.read_wm(|wm| wm.task_bounds(TaskId(1))).map(|b| b.right - b.left).unwrap();
        // inside the phone class: frames only
        for w in [440, 500, 560, 599] {
            l.window_size(1, drag(w));
            assert_eq!((frame_w(), cfg_w()), (w, 420), "inside a class nothing relaunches the app");
        }
        // crossing 600 dp: the Configuration (the layout switches) is delivered at once
        l.window_size(1, drag(610));
        assert_eq!((frame_w(), cfg_w()), (610, 610));
        // at most once per 400 ms, even over another breakpoint (840): the frame follows, the configuration waits
        l.window_size(1, drag(850));
        assert_eq!((frame_w(), cfg_w()), (850, 610));
        // the release brings the exact one
        l.window_size(1, sized(870, 760, true));
        assert_eq!((frame_w(), cfg_w()), (870, 870));
    }
}
