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

pub struct WaylandLink {
    pub registry: Arc<WindowRegistry>,
    pub handle: OnceLock<Handle>,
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
    /// `forceStopPackage(package)` of the activity manager (window close = the app is stopped)
    pub force_stop: OnceLock<Arc<dyn Fn(&str) + Send + Sync>>,
    ib: Mutex<InputBridge>,
    /// the display size and density last set from a desktop window (0 = none yet)
    out: Mutex<(i32, i32, i32)>,
    /// first window size (logical pixels, `--size`): what the apps are told before any window exists (scaled by the output's scale)
    pub default_size: OnceLock<(i32, i32)>,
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
            window: OnceLock::new(),
            task: OnceLock::new(),
            density,
            log,
            app_id_prefix: OnceLock::new(),
            input: OnceLock::new(),
            force_stop: OnceLock::new(),
            out: Mutex::new((0, 0, 0)),
            default_size: OnceLock::new(),
            bounds: Mutex::new(Default::default()),
            pending: Mutex::new(Default::default()),
            // ids as `InputDevices` lists them: 1 touchscreen, 2 keyboard, 3 mouse
            ib: Mutex::new(InputBridge { kb: KeyboardState::new(2), mouse: MouseAssembler::new(3, 0), touch: TouchAssembler::new(1, 0), front: None }),
        })
    }

    /// `WindowAdded { task, title, package }`: the first window of a task names the compositor window (a dialog must not rename it).
    pub fn window_added(&self, task: i32, package: &str, title: &str) {
        if self.registry.window_for_task(task).is_some() {
            return;
        }
        let mut info = WindowInfo::new(package, title);
        if let Some(p) = self.app_id_prefix.get() {
            info.app_id = Some(format!("{p}{package}"));
        }
        self.registry.set(task, info);
        if let Some(h) = self.handle.get() {
            h.window_changed(task);
        }
    }

    /// `WindowTitled`.
    pub fn window_titled(&self, task: i32, title: &str) {
        if self.registry.set_title(task, title) {
            if let Some(h) = self.handle.get() {
                h.window_changed(task);
            }
        }
    }

    /// The task went away (`ShellTasks::task_removed`), NOT a window of it (`WindowRemoved` of a dialog must not close the task's window).
    pub fn task_removed(&self, task: i32) {
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.registry.remove(task);
        if let Some(h) = self.handle.get() {
            h.window_removed(task);
        }
    }

    fn say(&self, m: String) {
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
        if self.input.get().is_some() && s.states.resizing && !s.states.fullscreen && self.out.lock().unwrap_or_else(|e| e.into_inner()).0 != 0 {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(task, s);
            return;
        }
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&task);
        self.apply_size(task, s);
    }
}

impl WaylandLink {
    /// Android density of a window at this scale (`scale120` = scale * 120).
    pub fn density_for(&self, scale120: u32) -> i32 {
        ((self.density as i64 * scale120.max(1) as i64 + 60) / 120) as i32
    }

    fn apply_size(&self, task: i32, s: WindowSize) {
        let Some(w) = self.window.get() else { return };
        let r = w.with_wm(|wm| {
            let r = wm.set_task_bounds(TaskId(task), Rect { left: 0, top: 0, right: s.width_px, bottom: s.height_px });
            if s.states.fullscreen {
                let _ = wm.set_display_size(0, s.width_px, s.height_px, self.density);
            }
            r
        });
        self.say(format!("window_size task {task} {}x{} fullscreen={} activated={} resizing={} scale {} -> {r:?}", s.width_px, s.height_px, s.states.fullscreen, s.states.activated, s.states.resizing, s.scale120 as f32 / 120.0));
        if self.input.get().is_none() || s.states.fullscreen {
            return;
        }
        let dpi = self.density_for(s.scale120);
        let want = (s.width_px, s.height_px, dpi);
        let (follow, density_changed) = {
            let mut last = self.out.lock().unwrap_or_else(|e| e.into_inner());
            let follow = (s.states.activated || last.0 == 0) && *last != want;
            let density_changed = last.2 != dpi;
            if follow {
                *last = want;
            }
            (follow, density_changed)
        };
        if follow {
            w.with_wm(|wm| {
                let _ = wm.set_display_size(0, want.0, want.1, want.2);
            });
            self.say(format!("window_size: display {}x{} @{} dpi", want.0, want.1, want.2));
        }
        let Some(t) = self.task.get() else { return };
        self.bounds.lock().unwrap_or_else(|e| e.into_inner()).insert(task, (s.width_px, s.height_px));
        if follow || density_changed {
            // the display (new tasks start with it, every task takes the density) and this window's bounds in one change per task
            t.set_display_layout(want.0, want.1, dpi, &[(task, [0, 0, s.width_px, s.height_px])]);
        } else {
            t.resize_task(task, rbabi_window::geometry::Rect::new(0, 0, s.width_px, s.height_px));
        }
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

    /// Raise the task of the window that got the keyboard focus (all desktop windows share the display origin, the dispatcher routes to the top one).
    fn raise(&self, ib: &mut InputBridge, task: i32) {
        if ib.front == Some(task) {
            return;
        }
        ib.front = Some(task);
        if let Some(t) = self.task.get() {
            let ok = t.move_task_to_front(task, 0);
            self.say(format!("input: window of task {task} focused -> move_task_to_front {ok}"));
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
            InputEvent::TouchDown { id, x, y } => ib.touch.down(id, x, y, 1.0),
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
                t.set_display(dw * sc, dh * sc, self.density_for(sc as u32 * 120));
            }
        }
        w.with_wm(|wm| {
            // desktop windows size the display themselves (`window_size`); the phone's compositor output IS the display
            if !desktop {
                let _ = wm.set_display_size(0, o.width, o.height, self.density);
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
        l.window_added(3, "com.a", "Main");
        l.window_added(3, "com.a", "A dialog"); // a later window of the task must not rename it
        assert_eq!(l.registry.window_for_task(3).unwrap().title, "Main");
        l.window_titled(3, "Renamed");
        assert_eq!(l.registry.window_for_task(3).unwrap().title, "Renamed");
        assert_eq!(l.registry.window_for_task(3).unwrap().app_id(), "android.com.a");
        l.window_titled(9, "unknown task"); // ignored
        assert!(l.registry.window_for_task(9).is_none());
        l.task_removed(3);
        assert!(l.registry.window_for_task(3).is_none());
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
    fn the_shell_bridges_prefix_names_the_compositor_window() {
        let l = WaylandLink::new(400, false);
        let _ = l.app_id_prefix.set("waydroid.".into());
        l.window_added(4, "com.b", "B");
        assert_eq!(l.registry.window_for_task(4).unwrap().app_id(), "waydroid.com.b");
        l.window_titled(4, "B2"); // a title change keeps the app id
        assert_eq!(l.registry.window_for_task(4).unwrap().app_id(), "waydroid.com.b");
    }
}
