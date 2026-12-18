//! The picture-in-picture window of a task (docs/core/rbshell.md "Picture-in-picture"): its surface (a `wlr-layer-shell` overlay in a
//! corner, or a floating fixed-size toplevel), its size, the hover chrome drawn above the Android layers and what its controls do.
//! A child module of the presenter: it works on the presenter's own state (`Window::pip`, `Window::layer`).

use super::*;
use crate::pipchrome::{self, Look, PipCtl};

/// The state of a picture-in-picture window.
#[derive(Default)]
pub(super) struct PipWin {
    /// the pointer is inside the window: the chrome shows
    pub hover: bool,
    /// a touch showed the chrome (the next touch away from the controls hides it)
    pub touch_shown: bool,
    pub ctl_hover: Option<PipCtl>,
    pub ctl_pressed: Option<PipCtl>,
    pub chrome: Option<ChromeSub>,
    /// layer-shell window: the corner (right, bottom) it is anchored to and the margins from those two edges
    pub corner: (bool, bool),
    pub margin: (i32, i32),
    /// a press on the picture started a move: the press position (window coordinates) and the distance moved so far
    pub drag: Option<(f64, f64)>,
    pub dragged: bool,
    pub last_click: Option<Instant>,
}

/// The overlay's subsurface (above every Android layer, no input of its own).
pub(super) struct ChromeSub {
    surface: u32,
    subsurface: u32,
    viewport: u32,
    buffer: u32,
    retired: Option<u32>,
    key: u64,
}

const BTN_LEFT: u32 = 0x110;

impl Presenter {
    /// The size the window must have in logical pixels: the pinned task's bounds (Android pixels) over the scale.
    pub(super) fn pip_logical(&self, info: &WindowInfo, scale120: u32) -> (i32, i32) {
        let Some(p) = &info.pip else { return (0, 0) };
        let k = scale120.max(1) as i64;
        let l = |v: i32| (((v as i64 * 120 + k / 2) / k) as i32).max(32);
        (l(p.size_px.0), l(p.size_px.1))
    }

    /// Whether this window is made as a layer surface (`Config::pip_role` and what the compositor has).
    pub(super) fn pip_uses_layer(&self) -> bool {
        match self.cfg.pip_role {
            PipRole::Layer => true,
            PipRole::Toplevel => false,
            PipRole::Auto => self.g.layer_shell.is_some(),
        }
    }

    /// `get_layer_surface` + its first configuration request. Returns `(surface, layer_surface, viewport)`; the `xdg` / `toplevel` ids stay 0.
    pub(super) fn make_layer_surface(&mut self, task: i32, info: &WindowInfo, scale120: u32) -> Result<(u32, u32, u32), Error> {
        let Some(ls) = self.g.layer_shell else {
            self.warn_once("layer-shell", "the compositor has no zwlr_layer_shell_v1: the picture-in-picture window is not shown (RB_WL_PIP=toplevel makes a window instead)");
            return Err(Error::Usage("no layer shell".into()));
        };
        let (w, h) = self.pip_logical(info, scale120);
        let m = self.cfg.pip_margin;
        let g = &self.g;
        let c = &mut self.conn;
        let surface = c.create(g.compositor, proto::wl_compositor::req::CREATE_SURFACE, &proto::wl_surface::INTERFACE, |id| vec![Value::NewId(id)])?;
        let layer = c.create(ls, proto::zwlr_layer_shell_v1::req::GET_LAYER_SURFACE, &proto::zwlr_layer_surface_v1::INTERFACE, |id| {
            vec![Value::NewId(id), Value::Object(surface), Value::Object(0), Value::Uint(proto::zwlr_layer_shell_v1::layer::OVERLAY), Value::str("rbandroid-pip")]
        })?;
        c.request(layer, proto::zwlr_layer_surface_v1::req::SET_SIZE, vec![Value::Uint(w as u32), Value::Uint(h as u32)])?;
        c.request(layer, proto::zwlr_layer_surface_v1::req::SET_ANCHOR, vec![Value::Uint(proto::zwlr_layer_surface_v1::anchor::BOTTOM | proto::zwlr_layer_surface_v1::anchor::RIGHT)])?;
        c.request(layer, proto::zwlr_layer_surface_v1::req::SET_MARGIN, vec![Value::Int(0), Value::Int(m), Value::Int(m), Value::Int(0)])?;
        c.request(layer, proto::zwlr_layer_surface_v1::req::SET_KEYBOARD_INTERACTIVITY, vec![Value::Uint(proto::zwlr_layer_surface_v1::keyboard_interactivity::NONE)])?;
        let viewport = c.create(g.viewporter, proto::wp_viewporter::req::GET_VIEWPORT, &proto::wp_viewport::INTERFACE, |id| vec![Value::NewId(id), Value::Object(surface)])?;
        self.roles.insert(layer, Role::Layer(task));
        Ok((surface, layer, viewport))
    }

    /// The fresh state of a window that is a picture-in-picture window.
    pub(super) fn new_pip_win(&self) -> PipWin {
        PipWin { corner: (true, true), margin: (self.cfg.pip_margin, self.cfg.pip_margin), ..PipWin::default() }
    }

    /// A configure of the layer surface: the size is ours unless the compositor says otherwise.
    pub(super) fn on_layer_configure(&mut self, task: i32, serial: u32, w: u32, h: u32) -> Result<(), Error> {
        let Some(win) = self.windows.get_mut(&task) else { return Ok(()) };
        let layer = win.layer;
        win.pend_size = (w as i32, h as i32);
        win.pend_states = WindowStates::default();
        self.conn.request(layer, proto::zwlr_layer_surface_v1::req::ACK_CONFIGURE, vec![Value::Uint(serial)])?;
        self.on_configure(task)
    }

    /// `on_configure` for a picture-in-picture window: the size is Android's (the pinned task's bounds), not the compositor's.
    pub(super) fn on_configure_pip(&mut self, task: i32) -> Result<(), Error> {
        let scale_override = self.cfg.scale_override;
        let (want, fixed) = {
            let Some(w) = self.windows.get_mut(&task) else { return Ok(()) };
            w.states = w.pend_states;
            w.csd = false;
            if let Some(s) = scale_override {
                w.scale120 = s;
            }
            let want = self.pip_logical(&self.windows[&task].info, self.windows[&task].scale120);
            let w = self.windows.get_mut(&task).unwrap();
            let (pw, ph) = w.pend_size;
            // a layer surface that is told 0 x 0 is free: its size is the one it asked for; a toplevel the user resized keeps that size
            let content = if pw > 0 && ph > 0 { (pw, ph) } else { want };
            w.logical = content;
            w.configured = true;
            let first = w.limits.is_none();
            w.limits = Some(0);
            (want, w.toplevel != 0 && first)
        };
        if fixed {
            // a window of fixed size is made floating by sway / KWin / Hyprland, and mutter does not stretch it
            let top = self.windows[&task].toplevel;
            self.conn.request(top, proto::xdg_toplevel::req::SET_MIN_SIZE, vec![Value::Int(want.0), Value::Int(want.1)])?;
            self.conn.request(top, proto::xdg_toplevel::req::SET_MAX_SIZE, vec![Value::Int(want.0), Value::Int(want.1)])?;
        }
        self.report_size(task);
        let committed = self.sync_window(task, None)?;
        if !committed {
            let surface = self.windows[&task].surface;
            self.commit_window(task, surface, None)?;
        }
        self.arm_pacing()?;
        Ok(())
    }

    /// Android resized the pinned task (aspect ratio change, the user's resize reached it) or the scale changed: the window follows.
    pub(super) fn pip_resize(&mut self, task: i32) -> Result<(), Error> {
        let Some(w) = self.windows.get(&task) else { return Ok(()) };
        if !self.up || !w.wired() || !w.configured || w.info.pip.is_none() {
            return Ok(());
        }
        let want = self.pip_logical(&w.info, w.scale120);
        if want == w.logical && w.states == WindowStates::default() && w.limits == Some(0) && want.0 > 0 {
            // (nothing to do: already that size)
        }
        if want == self.windows[&task].logical {
            return Ok(());
        }
        let (layer, top, surface) = (w.layer, w.toplevel, w.surface);
        if layer != 0 {
            self.conn.request(layer, proto::zwlr_layer_surface_v1::req::SET_SIZE, vec![Value::Uint(want.0 as u32), Value::Uint(want.1 as u32)])?;
            self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
            // the configure that follows applies it
        } else if top != 0 {
            self.conn.request(top, proto::xdg_toplevel::req::SET_MIN_SIZE, vec![Value::Int(want.0), Value::Int(want.1)])?;
            self.conn.request(top, proto::xdg_toplevel::req::SET_MAX_SIZE, vec![Value::Int(want.0), Value::Int(want.1)])?;
            self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
        }
        Ok(())
    }

    // ---- the chrome ---------------------------------------------------------------------------------------------------

    fn pip_look_inputs(&self, task: i32) -> Option<((i32, i32), u32, Vec<PipControl>, Option<PipCtl>, Option<PipCtl>, bool)> {
        let w = self.windows.get(&task)?;
        let (p, pip) = (w.info.pip.as_ref()?, w.pip.as_ref()?);
        let shown = (pip.hover || pip.touch_shown) && w.configured;
        Some((w.logical, w.scale120, p.actions.clone(), pip.ctl_hover, pip.ctl_pressed, shown))
    }

    /// Brings the overlay in line with the window (creates, repaints, removes). Returns true when something was sent: the caller commits
    /// the parent (the subsurface is synchronized).
    pub(super) fn update_pip_chrome(&mut self, task: i32) -> Result<bool, Error> {
        let Some((size, scale, actions, hover, pressed, shown)) = self.pip_look_inputs(task) else { return Ok(false) };
        let have = self.windows[&task].pip.as_ref().is_some_and(|p| p.chrome.is_some());
        if !shown {
            if have {
                self.destroy_chrome(task)?;
                return Ok(true);
            }
            return Ok(false);
        }
        let look = Look { size, scale120: scale, actions: &actions, hover, pressed };
        let key = pipchrome::key(&look);
        let parent = self.windows[&task].surface;
        if !have {
            let g = &self.g;
            let c = &mut self.conn;
            let surface = c.create(g.compositor, proto::wl_compositor::req::CREATE_SURFACE, &proto::wl_surface::INTERFACE, |i| vec![Value::NewId(i)])?;
            let subsurface = c.create(g.subcompositor, proto::wl_subcompositor::req::GET_SUBSURFACE, &proto::wl_subsurface::INTERFACE, |i| vec![Value::NewId(i), Value::Object(surface), Value::Object(parent)])?;
            let viewport = c.create(g.viewporter, proto::wp_viewporter::req::GET_VIEWPORT, &proto::wp_viewport::INTERFACE, |i| vec![Value::NewId(i), Value::Object(surface)])?;
            // no input of its own: the window's surface takes the pointer and the touches
            let region = c.create(g.compositor, proto::wl_compositor::req::CREATE_REGION, &proto::wl_region::INTERFACE, |i| vec![Value::NewId(i)])?;
            c.request(surface, proto::wl_surface::req::SET_INPUT_REGION, vec![Value::Object(region)])?;
            c.request(region, proto::wl_region::req::DESTROY, vec![])?;
            c.request(subsurface, proto::wl_subsurface::req::SET_POSITION, vec![Value::Int(0), Value::Int(0)])?;
            self.windows.get_mut(&task).unwrap().pip.as_mut().unwrap().chrome = Some(ChromeSub { surface, subsurface, viewport, buffer: 0, retired: None, key: 0 });
        }
        // on top of every Android layer: above the topmost sibling (re-sent: the Android layers may have been re-ordered)
        let (sub, sib) = {
            let w = &self.windows[&task];
            let top = w.stack.items.last().and_then(|id| w.subs.get(id)).map(|s| s.surface).unwrap_or(w.surface);
            (w.pip.as_ref().unwrap().chrome.as_ref().unwrap().subsurface, top)
        };
        self.conn.request(sub, proto::wl_subsurface::req::PLACE_ABOVE, vec![Value::Object(sib)])?;
        let cur = self.windows[&task].pip.as_ref().unwrap().chrome.as_ref().unwrap().key;
        let hasbuf = self.windows[&task].pip.as_ref().unwrap().chrome.as_ref().unwrap().buffer != 0;
        if cur == key && hasbuf {
            return Ok(true);
        }
        let pm = pipchrome::paint(&look);
        let buf = self.make_shm_buffer(&pm)?;
        self.roles.insert(buf, Role::PipChromeBuf(task));
        let (surface, viewport) = {
            let ch = self.windows[&task].pip.as_ref().unwrap().chrome.as_ref().unwrap();
            (ch.surface, ch.viewport)
        };
        let c = &mut self.conn;
        c.request(viewport, proto::wp_viewport::req::SET_DESTINATION, vec![Value::Int(size.0), Value::Int(size.1)])?;
        c.request(surface, proto::wl_surface::req::ATTACH, vec![Value::Object(buf), Value::Int(0), Value::Int(0)])?;
        c.request(surface, proto::wl_surface::req::DAMAGE_BUFFER, vec![Value::Int(0), Value::Int(0), Value::Int(i32::MAX), Value::Int(i32::MAX)])?;
        c.request(surface, proto::wl_surface::req::COMMIT, vec![])?;
        let stale = {
            let ch = self.windows.get_mut(&task).unwrap().pip.as_mut().unwrap().chrome.as_mut().unwrap();
            let s = if ch.buffer != 0 { ch.retired.replace(ch.buffer) } else { None };
            ch.buffer = buf;
            ch.key = key;
            s
        };
        if let Some(b) = stale {
            self.roles.remove(&b);
            self.conn.request(b, proto::wl_buffer::req::DESTROY, vec![])?;
        }
        Ok(true)
    }

    pub(super) fn destroy_chrome(&mut self, task: i32) -> Result<(), Error> {
        let Some(ch) = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()).and_then(|p| p.chrome.take()) else { return Ok(()) };
        let c = &mut self.conn;
        c.request(ch.viewport, proto::wp_viewport::req::DESTROY, vec![])?;
        c.request(ch.subsurface, proto::wl_subsurface::req::DESTROY, vec![])?;
        c.request(ch.surface, proto::wl_surface::req::DESTROY, vec![])?;
        for b in [Some(ch.buffer), ch.retired].into_iter().flatten().filter(|b| *b != 0) {
            self.roles.remove(&b);
            self.conn.request(b, proto::wl_buffer::req::DESTROY, vec![])?;
        }
        Ok(())
    }

    /// A picture the compositor is done with (`wl_buffer.release`).
    pub(super) fn pip_chrome_released(&mut self, task: i32, b: u32) -> Result<(), Error> {
        let retired = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()).and_then(|p| p.chrome.as_mut()).and_then(|c| if c.retired == Some(b) { c.retired.take() } else { None });
        if retired.is_some() {
            self.roles.remove(&b);
            self.conn.request(b, proto::wl_buffer::req::DESTROY, vec![])?;
        }
        Ok(())
    }

    fn pip_set_state(&mut self, task: i32, f: impl FnOnce(&mut PipWin)) -> Result<(), Error> {
        let Some(p) = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()) else { return Ok(()) };
        let before = (p.hover, p.touch_shown, p.ctl_hover, p.ctl_pressed);
        f(p);
        if before != (p.hover, p.touch_shown, p.ctl_hover, p.ctl_pressed) && self.windows[&task].configured {
            self.sync_window(task, None)?;
        }
        Ok(())
    }

    // ---- the pointer and the touch ----------------------------------------------------------------------------------

    fn pip_ctl_at(&self, task: i32, pos: (f64, f64)) -> Option<PipCtl> {
        let w = self.windows.get(&task)?;
        let n = w.info.pip.as_ref()?.actions.len();
        pipchrome::hit(w.logical, n, pos.0.floor() as i32, pos.1.floor() as i32)
    }

    /// The pointer is at `pos` (window coordinates) in a picture-in-picture window. Nothing reaches Android: the PiP window is chrome
    /// (Android's own PiP does not pass touches to the app either).
    pub(super) fn pip_pointer_at(&mut self, task: i32, pos: (f64, f64)) -> Result<(), Error> {
        self.inp.ptr_pos = pos;
        let ctl = self.pip_ctl_at(task, pos);
        self.inp.ptr_hit = Some(Hit::Outside);
        // a drag of the picture moves a layer-shell window (a toplevel is moved by the compositor)
        let drag = self.windows.get(&task).and_then(|w| w.pip.as_ref()).and_then(|p| p.drag);
        if let Some(start) = drag {
            return self.pip_drag(task, start, pos);
        }
        self.pip_set_state(task, |p| {
            p.hover = true;
            p.ctl_hover = ctl;
        })?;
        self.set_cursor(if ctl.is_some() { 4 } else { 1 })?; // pointer / default
        Ok(())
    }

    pub(super) fn pip_pointer_left(&mut self, task: i32) -> Result<(), Error> {
        if self.windows.get(&task).and_then(|w| w.pip.as_ref()).is_some_and(|p| p.drag.is_some()) {
            return Ok(());
        }
        self.pip_set_state(task, |p| {
            p.hover = false;
            p.ctl_hover = None;
            p.ctl_pressed = None;
        })
    }

    /// A pointer button in a picture-in-picture window. Returns true: always consumed.
    pub(super) fn pip_button(&mut self, task: i32, serial: u32, button: u32, pressed: bool) -> Result<bool, Error> {
        if button != BTN_LEFT {
            return Ok(true);
        }
        let pos = self.inp.ptr_pos;
        let ctl = self.pip_ctl_at(task, pos);
        if pressed {
            match ctl {
                Some(c) => self.pip_set_state(task, |p| p.ctl_pressed = Some(c))?,
                None => {
                    let layer = self.windows.get(&task).is_some_and(|w| w.layer != 0);
                    if layer {
                        if let Some(p) = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()) {
                            p.drag = Some(pos);
                            p.dragged = false;
                        }
                    } else if let (Some(seat), Some(w)) = (self.g.seat, self.windows.get(&task)) {
                        // a floating toplevel: the compositor moves it
                        let top = w.toplevel;
                        self.conn.request(top, proto::xdg_toplevel::req::MOVE, vec![Value::Object(seat), Value::Uint(serial)])?;
                    }
                }
            }
            return Ok(true);
        }
        // released
        let pressed_ctl = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()).and_then(|p| p.ctl_pressed.take());
        let was_drag = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()).map(|p| (p.drag.take().is_some(), p.dragged));
        self.pip_set_state(task, |p| p.ctl_pressed = None)?;
        if let Some(c) = pressed_ctl {
            if ctl == Some(c) {
                self.pip_activate(task, c)?;
            }
            return Ok(true);
        }
        if let Some((true, dragged)) = was_drag {
            if dragged {
                self.pip_snap(task)?;
            } else {
                // a click on the picture: a double click expands (what Android's PiP does with a double tap)
                let now = Instant::now();
                let double = self.windows.get(&task).and_then(|w| w.pip.as_ref()).and_then(|p| p.last_click).is_some_and(|t| now.duration_since(t) < Duration::from_millis(400));
                if let Some(p) = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()) {
                    p.last_click = if double { None } else { Some(now) };
                }
                if double {
                    self.pip_activate(task, PipCtl::Expand)?;
                }
            }
        }
        Ok(true)
    }

    /// A touch went down in a picture-in-picture window: the first tap shows the controls, a tap on a control presses it. Returns the
    /// control (for the release), `None` when the tap was on the picture.
    pub(super) fn pip_touch_down(&mut self, task: i32, pos: (f64, f64), serial: u32) -> Result<Option<PipCtl>, Error> {
        let shown = self.windows.get(&task).and_then(|w| w.pip.as_ref()).is_some_and(|p| p.touch_shown);
        let ctl = if shown { self.pip_ctl_at(task, pos) } else { None };
        match ctl {
            Some(c) => self.pip_set_state(task, |p| p.ctl_pressed = Some(c))?,
            None => {
                self.pip_set_state(task, |p| p.touch_shown = !p.touch_shown)?;
                if !shown {
                    // the first tap only shows the chrome; a drag after it moves a floating window
                    if let (Some(seat), Some(w)) = (self.g.seat, self.windows.get(&task)) {
                        if w.layer == 0 {
                            let top = w.toplevel;
                            self.conn.request(top, proto::xdg_toplevel::req::MOVE, vec![Value::Object(seat), Value::Uint(serial)])?;
                        }
                    }
                }
            }
        }
        Ok(ctl)
    }

    pub(super) fn pip_touch_up(&mut self, task: i32, c: PipCtl) -> Result<(), Error> {
        self.pip_set_state(task, |p| p.ctl_pressed = None)?;
        self.pip_activate(task, c)
    }

    /// A control was pressed and released.
    pub(super) fn pip_activate(&mut self, task: i32, c: PipCtl) -> Result<(), Error> {
        trace!("task {task}: picture-in-picture control {c:?}");
        let custom_close = self.windows.get(&task).and_then(|w| w.info.pip.as_ref()).is_some_and(|p| p.custom_close);
        match c {
            PipCtl::Expand => self.deps.closes.pip_expand(task),
            PipCtl::Close if custom_close => self.deps.closes.pip_action(task, u32::MAX),
            PipCtl::Close => self.deps.closes.pip_close(task),
            PipCtl::Action(i) => {
                let idx = self.windows.get(&task).and_then(|w| w.info.pip.as_ref()).and_then(|p| p.actions.get(i as usize)).map(|a| a.index).unwrap_or(i);
                self.deps.closes.pip_action(task, idx)
            }
        }
        Ok(())
    }

    // ---- moving a layer-shell window --------------------------------------------------------------------------------

    fn pip_drag(&mut self, task: i32, start: (f64, f64), pos: (f64, f64)) -> Result<(), Error> {
        let (dx, dy) = (pos.0 - start.0, pos.1 - start.1);
        let Some(p) = self.windows.get_mut(&task).and_then(|w| w.pip.as_mut()) else { return Ok(()) };
        if !p.dragged && dx.abs() < 4.0 && dy.abs() < 4.0 {
            return Ok(());
        }
        p.dragged = true;
        // the window follows the pointer: anchored right / bottom, moving right / down means smaller margins
        let (right, bottom) = p.corner;
        let mx = (p.margin.0 as f64 + if right { -dx } else { dx }).round() as i32;
        let my = (p.margin.1 as f64 + if bottom { -dy } else { dy }).round() as i32;
        p.margin = (mx.max(0), my.max(0));
        self.pip_apply_margin(task)
    }

    fn pip_apply_margin(&mut self, task: i32) -> Result<(), Error> {
        let Some(w) = self.windows.get(&task) else { return Ok(()) };
        let Some(p) = w.pip.as_ref() else { return Ok(()) };
        let (layer, surface, (right, bottom), (mx, my)) = (w.layer, w.surface, p.corner, p.margin);
        if layer == 0 {
            return Ok(());
        }
        use proto::zwlr_layer_surface_v1 as ls;
        let anchor = (if bottom { ls::anchor::BOTTOM } else { ls::anchor::TOP }) | (if right { ls::anchor::RIGHT } else { ls::anchor::LEFT });
        let (top, rgt, bot, lft) = (if bottom { 0 } else { my }, if right { mx } else { 0 }, if bottom { my } else { 0 }, if right { 0 } else { mx });
        self.conn.request(layer, ls::req::SET_ANCHOR, vec![Value::Uint(anchor)])?;
        self.conn.request(layer, ls::req::SET_MARGIN, vec![Value::Int(top), Value::Int(rgt), Value::Int(bot), Value::Int(lft)])?;
        self.conn.request(surface, proto::wl_surface::req::COMMIT, vec![])
    }

    /// After a drag: the window goes to the nearest corner of the output, `pip_margin` from the edges (`PipBoundsAlgorithm` snaps to the
    /// four corners; the layer shell has no way to ask where the window is, so it is worked out from the margins and the output's size).
    fn pip_snap(&mut self, task: i32) -> Result<(), Error> {
        let (ow, oh) = {
            let o = &self.g.out;
            let s = o.scale.max(1);
            (o.width / s, o.height / s)
        };
        let m = self.cfg.pip_margin;
        let Some(w) = self.windows.get_mut(&task) else { return Ok(()) };
        let size = w.logical;
        let Some(p) = w.pip.as_mut() else { return Ok(()) };
        if ow <= 0 || oh <= 0 {
            return Ok(());
        }
        // top-left of the window on the output now
        let x = if p.corner.0 { ow - p.margin.0 - size.0 } else { p.margin.0 };
        let y = if p.corner.1 { oh - p.margin.1 - size.1 } else { p.margin.1 };
        let right = x + size.0 / 2 > ow / 2;
        let bottom = y + size.1 / 2 > oh / 2;
        p.corner = (right, bottom);
        p.margin = (m, m);
        self.pip_apply_margin(task)
    }
}
