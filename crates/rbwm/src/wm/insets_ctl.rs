//! Insets: sources provided by the shell and the IME, the per-window policy
//! (`InsetsPolicy.enforceInsetsPolicyForTarget` + `adjustInsetsForWindow`), controls and
//! requested-visibility handling (`InsetsStateController`, `InsetsSourceProvider`).

use super::*;
use crate::consts::*;
use crate::geom::{Insets, Point, Rect};
use crate::insets::*;

/// Everything the per-window insets policy depends on, as plain data. [`compute_insets_for_input`]
/// is a pure function of `(raw state, input)` and is what the hand-computed tests exercise.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInsetsInput {
    pub window_type: i32,
    pub is_fullscreen_attrs: bool,
    pub fit_insets_types: u32,
    pub windowing_mode: i32,
    pub always_on_top: bool,
    pub insets_policy: TaskInsetsPolicy,
    /// Target is the IME input target (or shares its task) and that target requested the IME
    /// visible (`enforceInsetsPolicyForTarget` floating-window exception).
    pub shares_task_with_visible_ime_target: bool,
    /// The window opted out of the IME inset (`PRIVATE_FLAG_CONSUME_IME_INSETS`).
    pub consumes_ime: bool,
    /// Types currently shown transiently (reported invisible to clients).
    pub transient_types: u32,
    /// Task bounds for the rounded-corner frame (not set for floating tasks).
    pub rounded_corner_frame: Option<Rect>,
    /// Sources local to the window's task (e.g. caption bar drawn by the shell).
    pub local_sources: Vec<InsetsSource>,
    /// Ids of sources the window itself provides (they are removed from its own state).
    pub provided_source_ids: Vec<i32>,
    /// The window is an IME window: it never receives its own IME source and always sees a
    /// visible navigation bar (`config_hideNavBarForKeyboard` = false).
    pub is_ime_window: bool,
    /// The window's task does not cover the display (a desktop window in the display's room, a split-screen half) and the shell has a
    /// phone profile: the task is a screen of its own, with its own bars, gesture edges, cutout and corners ([`AnchoredInsets`]).
    pub anchored: Option<AnchoredInsets>,
}

/// What a phone profile gives ONE task window that is not the whole display: [`ShellInsetsSpec::resolve`] for the window's own size
/// (and the shell's rotation), moved to the window's place. Replaces the display-level bars / gestures / cutout / corners in that window's
/// state, as if the window were the phone's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchoredInsets {
    pub frame: Rect,
    pub sources: Vec<InsetsSource>,
    pub cutout: crate::insets::DisplayCutout,
    pub corners: crate::insets::RoundedCorners,
}

impl AnchoredInsets {
    /// Replaces the display-level system-bar, gesture and cutout state of `state` by this one's.
    pub fn apply(&self, state: &mut InsetsState) {
        let strip = itype::STATUS_BARS | itype::NAVIGATION_BARS | itype::SYSTEM_GESTURES | itype::MANDATORY_SYSTEM_GESTURES | itype::TAPPABLE_ELEMENT | itype::DISPLAY_CUTOUT;
        state.sources.retain(|_, s| s.type_ & strip == 0);
        for s in &self.sources {
            state.add_source(s.clone());
        }
        state.display_frame = self.frame;
        state.display_cutout = self.cutout.clone();
        state.rounded_corners = self.corners;
    }
}

impl WindowInsetsInput {
    /// Input for a plain fullscreen app window.
    pub fn fullscreen_app() -> WindowInsetsInput {
        WindowInsetsInput {
            window_type: wtype::TYPE_BASE_APPLICATION,
            is_fullscreen_attrs: true,
            fit_insets_types: 0,
            windowing_mode: wmode::WINDOWING_MODE_FULLSCREEN,
            always_on_top: false,
            insets_policy: TaskInsetsPolicy::Stock,
            shares_task_with_visible_ime_target: false,
            consumes_ime: false,
            transient_types: 0,
            rounded_corner_frame: None,
            local_sources: vec![],
            provided_source_ids: vec![],
            is_ime_window: false,
            anchored: None,
        }
    }
}

/// `InsetsPolicy.enforceInsetsPolicyForTarget` followed by `adjustInsetsForWindow`: the
/// `InsetsState` sent to one window.
///
/// With `relative_insets` enabled in the Android 16 image (checked in `aconfig_flags.pb`), the
/// caption-bar stripping of that method is skipped, so we do not strip it either.
pub fn compute_insets_for_input(raw: &InsetsState, input: &WindowInsetsInput) -> InsetsState {
    let mut state = raw.clone();
    if let Some(a) = &input.anchored {
        a.apply(&mut state);
    }
    for s in &input.local_sources {
        state.add_source(s.clone());
    }
    // The caller must not receive the insets it provides itself.
    if input.window_type == wtype::TYPE_INPUT_METHOD {
        state.remove_source(ID_IME);
    }
    for id in &input.provided_source_ids {
        state.remove_source(*id);
    }
    // Floating windows (and always-on-top multi-window) keep only caption and the IME
    // when they host the IME target; the display cutout object itself is kept.
    let floating = wmode::is_floating(input.windowing_mode) || (input.windowing_mode == wmode::WINDOWING_MODE_MULTI_WINDOW && input.always_on_top);
    if floating && input.insets_policy == TaskInsetsPolicy::Stock {
        let mut types = itype::CAPTION_BAR;
        if input.windowing_mode != wmode::WINDOWING_MODE_PINNED && input.shares_task_with_visible_ime_target {
            types |= itype::IME;
        }
        let mut n = InsetsState::default();
        n.set_types(&state, types);
        state = n;
    }
    // Transient bars are reported hidden (`getInsetsForWindowMetrics` / layout state).
    if input.transient_types != 0 {
        for s in state.sources.values_mut() {
            if s.type_ & input.transient_types != 0 {
                s.visible = false;
            }
        }
    }
    // adjustVisibilityForIme
    if input.is_ime_window {
        for s in state.sources.values_mut() {
            if s.type_ == itype::NAVIGATION_BARS {
                s.visible = true;
            }
        }
    } else if input.consumes_ime {
        if let Some(s) = state.sources.get_mut(&ID_IME) {
            s.visible = false;
        }
    }
    // adjustInsetsForRoundedCorners
    if let Some(f) = input.rounded_corner_frame {
        state.rounded_corner_frame = f;
    }
    state
}

/// Public helper: the insets state `window` would be sent right now.
pub fn compute_insets_for_window(wm: &WindowManager, window: WindowId) -> Option<InsetsStateOut> {
    wm.window_insets_state(window).map(|state| InsetsStateOut { state })
}

impl WindowManager {
    // ------------------------------------------------------------------------------------
    // raw display state

    /// The IME window of a display: the oldest `TYPE_INPUT_METHOD` window that can be touched
    /// (`DisplayContent.mInputMethodWindow`).
    pub(crate) fn ime_window(&self, d: DisplayId) -> Option<WindowId> {
        self.windows
            .values()
            .filter(|w| w.display == d && w.attrs.type_ == wtype::TYPE_INPUT_METHOD && w.attrs.flags & flag::NOT_TOUCHABLE == 0)
            .min_by_key(|w| w.add_seq)
            .map(|w| w.id)
    }

    pub(crate) fn ime_server_visible(&self, w: &Window) -> bool {
        w.layer.is_some() && w.view_visibility == VIEW_VISIBLE && w.policy_visible
    }

    fn ime_source(&self, d: DisplayId, display_frame: &Rect) -> InsetsSource {
        let mut src = InsetsSource::new(ID_IME, itype::IME);
        src.flags = sflag::INVALID;
        src.visible = false;
        let dc = &self.displays[&d];
        if let Some((h, vis)) = dc.ime.shell {
            if vis && h > 0 {
                src.flags = 0;
                src.frame = Rect::new(display_frame.left, display_frame.bottom - h, display_frame.right, display_frame.bottom);
                src.visible = dc.ime.client_visible;
                src.update_side_hint(display_frame);
            }
            return src;
        }
        if let Some(iw) = self.ime_window(d).and_then(|id| self.windows.get(&id)) {
            if self.ime_server_visible(iw) {
                src.flags = 0;
                src.frame = if iw.have_frame { iw.frames.frame } else { Rect::EMPTY };
                let g = iw.given_visible_insets;
                if g.left != 0 || g.top != 0 || g.right != 0 || g.bottom != 0 {
                    let mut vf = src.frame;
                    vf.inset_by(g.left, g.top, g.right, g.bottom);
                    src.visible_frame = Some(vf);
                }
                src.visible = dc.ime.client_visible;
                src.update_side_hint(display_frame);
            }
        }
        src
    }

    /// Rebuilds the display's raw `InsetsState` (`DisplayFrames.update` + providers). Returns
    /// whether it changed (ignoring only the sequence number).
    pub(crate) fn rebuild_raw_insets(&mut self, d: DisplayId) -> bool {
        let Some(info) = self.dm.display_info(d).cloned() else { return false };
        let mut st = InsetsState::default();
        let u = Rect::new(0, 0, info.logical_width, info.logical_height);
        st.display_frame = u;
        st.display_cutout = info.display_cutout.clone().unwrap_or_default();
        st.rounded_corners = info.rounded_corners;
        st.display_shape = Some(info.display_shape.clone());
        let safe = st.display_cutout_safe();
        let put = |st: &mut InsetsState, id: i32, ty: u32, frame: Rect, visible: bool, bounds: &Rect| {
            let s = st.get_or_create_source(id, ty);
            s.frame = frame;
            s.visible = visible;
            s.update_side_hint(bounds);
        };
        if safe.left > u.left {
            put(&mut st, ids::CUTOUT_LEFT, itype::DISPLAY_CUTOUT, Rect::new(u.left, u.top, safe.left, u.bottom), true, &u);
        }
        if safe.top > u.top {
            put(&mut st, ids::CUTOUT_TOP, itype::DISPLAY_CUTOUT, Rect::new(u.left, u.top, u.right, safe.top), true, &u);
        }
        if safe.right < u.right {
            put(&mut st, ids::CUTOUT_RIGHT, itype::DISPLAY_CUTOUT, Rect::new(safe.right, u.top, u.right, u.bottom), true, &u);
        }
        if safe.bottom < u.bottom {
            put(&mut st, ids::CUTOUT_BOTTOM, itype::DISPLAY_CUTOUT, Rect::new(u.left, safe.bottom, u.right, u.bottom), true, &u);
        }
        let nav_mode = self.settings.nav_mode;
        let dc = &self.displays[&d];
        // `ShellInsetsSpec::follow_bar_requests`: the shell hides both bars while the focused window asks for them hidden
        let hidden_by_app = self.shell_insets.as_ref().is_some_and(|s| s.follow_bar_requests)
            && dc.focused_window.and_then(|f| self.windows.get(&f)).is_some_and(|w| w.requested_visible_types & (itype::STATUS_BARS | itype::NAVIGATION_BARS) == 0);
        if let Some(b) = &dc.status {
            let b = &BarState { frame: b.frame, visible: b.visible && !hidden_by_app };
            put(&mut st, ids::STATUS_BAR, itype::STATUS_BARS, b.frame, b.visible, &u);
            put(&mut st, ids::TAPPABLE_STATUS, itype::TAPPABLE_ELEMENT, b.frame, true, &u);
        }
        if let Some(b) = &dc.nav {
            let b = &BarState { frame: b.frame, visible: b.visible && !hidden_by_app };
            put(&mut st, ids::NAVIGATION_BAR, itype::NAVIGATION_BARS, b.frame, b.visible, &u);
            put(&mut st, ids::MANDATORY_GESTURES, itype::MANDATORY_SYSTEM_GESTURES, b.frame, true, &u);
            put(&mut st, ids::SYSTEM_GESTURES, itype::SYSTEM_GESTURES, b.frame, true, &u);
            if nav_mode != NavMode::Gestural {
                put(&mut st, ids::TAPPABLE_NAV, itype::TAPPABLE_ELEMENT, b.frame, true, &u);
            }
        }
        for s in dc.extra_sources.values() {
            let mut s = s.clone();
            s.update_side_hint(&u);
            st.add_source(s);
        }
        let ime = self.ime_source(d, &u);
        st.add_source(ime);
        let dc = self.displays.get_mut(&d).unwrap();
        st.seq = dc.raw.seq;
        let changed = dc.raw != st;
        dc.raw = st;
        changed
    }

    // ------------------------------------------------------------------------------------
    // per-window state

    pub(crate) fn window_bounds(&self, w: &Window) -> Rect {
        if let Some(t) = self.task_of(w).and_then(|t| self.tasks.get(&t)) {
            if !t.info.bounds.is_empty() {
                return t.info.bounds;
            }
        }
        self.displays.get(&w.display).map(|dc| dc.raw.display_frame).unwrap_or_default()
    }

    pub(crate) fn window_windowing_mode(&self, w: &Window) -> i32 {
        match self.task_of(w).and_then(|t| self.tasks.get(&t)) {
            Some(t) => t.info.windowing_mode,
            None => wmode::WINDOWING_MODE_FULLSCREEN,
        }
    }

    pub(crate) fn window_insets_input(&self, w: &Window) -> WindowInsetsInput {
        let task = self.task_of(w).and_then(|t| self.tasks.get(&t));
        let mode = self.window_windowing_mode(w);
        let dc = &self.displays[&w.display];
        let target = dc.ime.control_target.and_then(|id| self.windows.get(&id));
        let shares = match target {
            Some(t) => {
                (t.id == w.id || (self.task_of(t).is_some() && self.task_of(t) == self.task_of(w)))
                    && t.requested_visible_types & itype::IME != 0
            }
            None => false,
        };
        let floating = wmode::is_floating(mode);
        WindowInsetsInput {
            window_type: w.attrs.type_,
            is_fullscreen_attrs: w.attrs.is_fullscreen(),
            fit_insets_types: w.attrs.fit_insets_types,
            windowing_mode: mode,
            always_on_top: task.map(|t| t.info.always_on_top).unwrap_or(false),
            insets_policy: task.map(|t| t.info.insets_policy).unwrap_or_default(),
            shares_task_with_visible_ime_target: shares,
            consumes_ime: w.attrs.private_flags & pflag::CONSUME_IME_INSETS != 0,
            transient_types: dc.transient_types,
            rounded_corner_frame: match task {
                Some(t) if !floating => Some(t.info.bounds),
                _ => None,
            },
            local_sources: task.map(|t| t.local_sources.values().cloned().collect()).unwrap_or_default(),
            provided_source_ids: w
                .attrs
                .provided_insets
                .as_ref()
                .map(|v| v.iter().filter(|p| p.type_ & itype::SYSTEM_BARS != 0).map(|p| p.id).collect())
                .unwrap_or_default(),
            is_ime_window: w.attrs.type_ == wtype::TYPE_INPUT_METHOD,
            anchored: match task {
                Some(t) if !floating => self.anchored_insets(w.display, t.info.bounds, Some(w.requested_visible_types)),
                _ => None,
            },
        }
    }

    /// The insets state a window sees now (`WindowState.getInsetsState`), without a sequence.
    pub fn window_insets_state(&self, id: WindowId) -> Option<InsetsState> {
        let w = self.windows.get(&id)?;
        let dc = self.displays.get(&w.display)?;
        Some(compute_insets_for_input(&dc.raw, &self.window_insets_input(w)))
    }

    /// Controls the window currently holds (`getControlsForDispatch`): only the IME has a
    /// real control; system bars are driven by the shell (remote insets controller).
    pub(crate) fn controls_for(&self, w: &Window) -> Vec<InsetsControl> {
        let dc = &self.displays[&w.display];
        if dc.ime.control_target != Some(w.id) {
            return vec![];
        }
        let f = if let Some((h, vis)) = dc.ime.shell {
            if !(vis && h > 0) {
                return vec![];
            }
            // the window's own bounds when it is anchored (a screen of its own in a room), else the display's
            let df = self.task_of(w).and_then(|t| self.tasks.get(&t)).map(|t| t.info.bounds).filter(|b| !b.is_empty() && self.shell_insets.as_ref().is_some_and(|s| s.has_bars())).unwrap_or(dc.raw.display_frame);
            Rect::new(df.left, df.bottom - h, df.right, df.bottom)
        } else {
            let Some(iw) = self.ime_window(w.display).and_then(|i| self.windows.get(&i)) else { return vec![] };
            if iw.layer.is_none() {
                return vec![];
            }
            if iw.have_frame { iw.frames.frame } else { Rect::EMPTY }
        };
        vec![InsetsControl {
            id: ID_IME,
            type_: itype::IME,
            leash: dc.ime.leash,
            initially_visible: dc.ime.client_visible,
            surface_position: Point { x: f.left, y: f.top },
            insets_hint: Insets::of(0, 0, 0, f.height()),
        }]
    }

    /// `fillInsetsState` + seq bump: the state to send, remembering it as last reported.
    pub(crate) fn fill_insets_state(&mut self, id: WindowId) -> InsetsState {
        let mut st = self.window_insets_state(id).unwrap_or_default();
        let w = self.windows.get_mut(&id).unwrap();
        st.seq = crate::seq::next_seq(w.last.insets_seq);
        w.last.insets_seq = st.seq;
        w.last.insets = Some(st.clone());
        st
    }

    pub(crate) fn fill_controls(&mut self, id: WindowId) -> Vec<InsetsControl> {
        let c = self.controls_for(self.windows.get(&id).unwrap());
        let w = self.windows.get_mut(&id).unwrap();
        w.last.controls_seq = crate::seq::next_seq(w.last.controls_seq);
        w.last.controls = c.clone();
        c
    }

    // ------------------------------------------------------------------------------------
    // IME control

    /// Window currently driving the IME: the explicit input target, else the focused window if
    /// it can be an IME target.
    pub(crate) fn effective_ime_target(&self, d: DisplayId) -> Option<WindowId> {
        let dc = self.displays.get(&d)?;
        if let Some(t) = dc.ime.input_target {
            if self.windows.contains_key(&t) {
                return Some(t);
            }
        }
        dc.focused_window.filter(|f| self.windows.get(f).is_some_and(|w| self.can_be_ime_target(w)))
    }

    /// Re-evaluates the IME control target and leash. Returns true when anything changed.
    pub(crate) fn update_ime_control(&mut self, d: DisplayId) -> bool {
        let target = self.effective_ime_target(d);
        let ime_win = self.ime_window(d);
        let shell = self.displays[&d].ime.shell;
        let shell_mode = shell.is_some();
        let ime_has_layer = if shell_mode { shell.is_some_and(|(h, v)| v && h > 0) } else { ime_win.and_then(|i| self.windows.get(&i)).map(|w| w.layer.is_some()).unwrap_or(false) };
        let mut changed = false;
        let old_target = self.displays[&d].ime.control_target;
        if target != old_target {
            let requested = target.and_then(|t| self.windows.get(&t)).map(|w| w.requested_visible_types & itype::IME != 0).unwrap_or(false);
            let dc = self.displays.get_mut(&d).unwrap();
            dc.ime.control_target = target;
            dc.ime.client_visible = requested;
            changed = true;
        }
        if self.displays[&d].ime.last_notified_target != target {
            self.displays.get_mut(&d).unwrap().ime.last_notified_target = target;
            self.emit(Effect::ImeTargetChanged { display: d, window: target });
        }
        // leash lifecycle
        let want = target.is_some() && ime_has_layer;
        let (have, leash_win) = {
            let ime = &self.displays[&d].ime;
            (ime.leash, ime.leash_window)
        };
        let ime_win = if shell_mode { None } else { ime_win };
        if have.is_some() && (!want || leash_win != ime_win) {
            let l = have.unwrap();
            self.emit(Effect::DestroyInsetsLeash { leash: l });
            let dc = self.displays.get_mut(&d).unwrap();
            dc.ime.leash = None;
            dc.ime.leash_window = None;
            changed = true;
        }
        if want && self.displays[&d].ime.leash.is_none() {
            let layer = ime_win.and_then(|iw| self.windows[&iw].layer);
            let l = LeashId(self.next_leash);
            self.next_leash += 1;
            self.emit(Effect::CreateInsetsLeash { leash: l, source_id: ID_IME, display: d, window: ime_win, layer });
            let dc = self.displays.get_mut(&d).unwrap();
            dc.ime.leash = Some(l);
            dc.ime.leash_window = ime_win;
            changed = true;
        }
        changed
    }

    // ------------------------------------------------------------------------------------
    // requested visible types

    /// `IWindowSession.updateRequestedVisibleTypes`.
    pub fn update_requested_visible_types(&mut self, session: SessionId, window: WindowId, types: u32) -> Result<(), crate::error::WmError> {
        let Some(w) = self.windows.get_mut(&window) else { return Ok(()) };
        if w.session != session {
            return Ok(());
        }
        let old = w.requested_visible_types;
        if old == types {
            return Ok(());
        }
        w.requested_visible_types = types;
        let changed = old ^ types;
        let d = w.display;
        // IME: only the control target changes the client visibility.
        if changed & itype::IME != 0 && self.displays[&d].ime.control_target == Some(window) {
            self.displays.get_mut(&d).unwrap().ime.client_visible = types & itype::IME != 0;
        }
        // checkAbortTransient: requesting a transient type visible makes it permanent.
        let transient = self.displays[&d].transient_types;
        if transient != 0 && self.displays[&d].focused_window == Some(window) {
            let abort = transient & types & changed;
            if abort != 0 {
                self.displays.get_mut(&d).unwrap().transient_types &= !abort;
                self.emit(Effect::AbortTransient { display: d, types: abort });
            }
        }
        self.place();
        Ok(())
    }

    // ------------------------------------------------------------------------------------
    // shell-facing sources

    /// The shell reports a system bar: `frame` in display coordinates of the current rotation
    /// (`None` removes it) and its visibility. Status and navigation bars also derive their
    /// tappable/gesture sources.
    pub fn set_system_bar(&mut self, display: DisplayId, kind: SystemBarKind, frame: Option<Rect>, visible: bool) {
        let Some(dc) = self.displays.get_mut(&display) else { return };
        let slot = match kind {
            SystemBarKind::Status => &mut dc.status,
            SystemBarKind::Navigation => &mut dc.nav,
        };
        *slot = frame.map(|f| BarState { frame: f, visible });
        self.place();
    }

    /// The shell's description of the device's safe area (`None` = no insets from the shell). The default display's
    /// system bars, display cutout, rounded corners, display shape and back-gesture strips follow it from now on, through
    /// every size, density and rotation change (the bars keep their visibility).
    pub fn set_shell_insets(&mut self, spec: Option<crate::shell_insets::ShellInsetsSpec>) {
        if let Some(s) = &spec {
            self.settings.nav_mode = s.nav_mode;
        }
        self.shell_insets = spec;
        self.apply_shell_insets();
        self.place();
    }

    pub fn shell_insets(&self) -> Option<&crate::shell_insets::ShellInsetsSpec> {
        self.shell_insets.as_ref()
    }

    /// Recomputes what the shell insets spec decides for display 0 from its current size, density and rotation.
    pub(crate) fn apply_shell_insets(&mut self) {
        let Some(mut spec) = self.shell_insets.clone() else { return };
        if self.shell_room {
            // a room of windows: the display itself has no bars, cutout or corners (each window brings its own)
            let keep = (spec.nav_mode, spec.follow_bar_requests);
            spec = crate::shell_insets::ShellInsetsSpec { nav_mode: keep.0, follow_bar_requests: keep.1, ..Default::default() };
        }
        let d: DisplayId = 0;
        let Some(ld) = self.dm.display(d) else { return };
        let (w, h, density, rotation) = (ld.spec.width, ld.spec.height, ld.spec.density_dpi, ld.rotation);
        let r = spec.resolve(w, h, density, rotation);
        let _ = self.dm.set_panel_geometry(d, r.cutout.clone(), r.corner_radii, r.shape.clone());
        let Some(dc) = self.displays.get_mut(&d) else { return };
        let keep = |old: &Option<BarState>| old.as_ref().map(|b| b.visible).unwrap_or(true);
        dc.status = r.status.map(|f| BarState { frame: f, visible: keep(&dc.status) });
        dc.nav = r.nav.map(|f| BarState { frame: f, visible: keep(&dc.nav) });
        for (id, f) in [(ids::GESTURE_LEFT, r.gesture_left), (ids::GESTURE_RIGHT, r.gesture_right)] {
            match f {
                Some(f) => {
                    let mut s = InsetsSource::new(id, itype::SYSTEM_GESTURES);
                    s.frame = f;
                    s.visible = true;
                    dc.extra_sources.insert(id, s);
                }
                None => {
                    dc.extra_sources.remove(&id);
                }
            }
        }
    }

    /// The insets state of every task of the default display as its (visible, focused) window sees the system bars: the display's, or the task's own
    /// when it is a screen of its own (`anchored_insets`). For the `--insets-debug` overlay and tools.
    pub fn task_insets_states(&self, display: DisplayId) -> Vec<(i32, InsetsState)> {
        let Some(dc) = self.displays.get(&display) else { return vec![] };
        self.tasks
            .iter()
            .filter(|(_, t)| t.info.display == display)
            .map(|(id, t)| {
                let mut st = dc.raw.clone();
                if let Some(a) = self.anchored_insets(display, t.info.bounds, None) {
                    a.apply(&mut st);
                }
                (id.0, st)
            })
            .collect()
    }

    /// The phone profile's insets for a window that is a screen of its own: `None` without a profile or when the window covers the display.
    /// `requested`: the visible types the window asked for (the bars go when the profile follows requests and it asked for none).
    pub(crate) fn anchored_insets(&self, d: DisplayId, bounds: Rect, requested: Option<u32>) -> Option<AnchoredInsets> {
        let spec = self.shell_insets.as_ref().filter(|s| s.has_bars())?;
        let display = self.displays.get(&d)?.raw.display_frame;
        if bounds.is_empty() || bounds == display {
            return None;
        }
        let density = self.dm.display(d)?.spec.density_dpi;
        let rot = self.shell_rotation.rem_euclid(4);
        let (nw, nh) = if rot % 2 == 1 { (bounds.height(), bounds.width()) } else { (bounds.width(), bounds.height()) };
        let r = spec.resolve(nw, nh, density, rot);
        let (dx, dy) = (bounds.left, bounds.top);
        let moved = |f: Rect| Rect::new(f.left + dx, f.top + dy, f.right + dx, f.bottom + dy);
        let hidden = spec.follow_bar_requests && requested.is_some_and(|t| t & (itype::STATUS_BARS | itype::NAVIGATION_BARS) == 0);
        let mut sources = vec![];
        let mut put = |id: i32, ty: u32, frame: Rect, visible: bool| {
            let mut s = InsetsSource::new(id, ty);
            s.frame = frame;
            s.visible = visible;
            s.update_side_hint(&bounds);
            sources.push(s);
        };
        if let Some(f) = r.status {
            put(ids::STATUS_BAR, itype::STATUS_BARS, moved(f), !hidden);
            put(ids::TAPPABLE_STATUS, itype::TAPPABLE_ELEMENT, moved(f), true);
        }
        if let Some(f) = r.nav {
            put(ids::NAVIGATION_BAR, itype::NAVIGATION_BARS, moved(f), !hidden);
            put(ids::MANDATORY_GESTURES, itype::MANDATORY_SYSTEM_GESTURES, moved(f), true);
            put(ids::SYSTEM_GESTURES, itype::SYSTEM_GESTURES, moved(f), true);
            if spec.nav_mode != NavMode::Gestural {
                put(ids::TAPPABLE_NAV, itype::TAPPABLE_ELEMENT, moved(f), true);
            }
        }
        if let Some(f) = r.gesture_left {
            put(ids::GESTURE_LEFT, itype::SYSTEM_GESTURES, moved(f), true);
        }
        if let Some(f) = r.gesture_right {
            put(ids::GESTURE_RIGHT, itype::SYSTEM_GESTURES, moved(f), true);
        }
        let mut cutout = r.cutout.rotated(nw, nh, rot);
        let u = Rect::new(0, 0, bounds.width(), bounds.height());
        let safe = {
            let s = cutout.safe_insets;
            Rect::new(s.left, s.top, u.right - s.right, u.bottom - s.bottom)
        };
        let uh = moved(u);
        if safe.left > u.left {
            put(ids::CUTOUT_LEFT, itype::DISPLAY_CUTOUT, Rect::new(uh.left, uh.top, uh.left + safe.left, uh.bottom), true);
        }
        if safe.top > u.top {
            put(ids::CUTOUT_TOP, itype::DISPLAY_CUTOUT, Rect::new(uh.left, uh.top, uh.right, uh.top + safe.top), true);
        }
        if safe.right < u.right {
            put(ids::CUTOUT_RIGHT, itype::DISPLAY_CUTOUT, Rect::new(uh.left + safe.right, uh.top, uh.right, uh.bottom), true);
        }
        if safe.bottom < u.bottom {
            put(ids::CUTOUT_BOTTOM, itype::DISPLAY_CUTOUT, Rect::new(uh.left, uh.top + safe.bottom, uh.right, uh.bottom), true);
        }
        for (_, b) in cutout.bounds.iter_mut() {
            *b = moved(*b);
        }
        let mut corners = RoundedCorners::from_radii(nw, nh, r.corner_radii).rotate(rot, nw, nh);
        for c in corners.corners.iter_mut() {
            if c.radius > 0 {
                c.cx += dx;
                c.cy += dy;
            }
        }
        // The shell keyboard's inset: its height is the distance from the bottom edge of the SCREEN the window fills, so it is anchored to the
        // window's own bounds like the bars (the display is a room, 10240 px tall on the phone: the display-level IME source would sit
        // far below the window and the app would never see a keyboard).
        if let Some(dc) = self.displays.get(&d) {
            if let Some((h, vis)) = dc.ime.shell {
                if vis && h > 0 {
                    let mut s = InsetsSource::new(ID_IME, itype::IME);
                    s.frame = Rect::new(bounds.left, (bounds.bottom - h).max(bounds.top), bounds.right, bounds.bottom);
                    s.visible = dc.ime.client_visible;
                    s.update_side_hint(&bounds);
                    sources.push(s);
                }
            }
        }
        Some(AnchoredInsets { frame: bounds, sources, cutout, corners })
    }

    /// The phone's rotation for windows that are screens of their own (`set_shell_insets`'s windows in a display room): they do not turn the
    /// display, only the safe area inside each window. Quarter turns.
    pub fn set_shell_rotation(&mut self, quarter_turns: i32) {
        let q = quarter_turns.rem_euclid(4);
        if q != self.shell_rotation {
            self.shell_rotation = q;
            self.place();
        }
    }

    /// The display is a room of freeform desktop windows, not a screen: the profile's bars, cutout and corners are not the display's,
    /// every window that does not cover it gets them for itself ([`anchored_insets`](Self::anchored_insets)).
    pub fn set_shell_insets_room(&mut self, room: bool) {
        if self.shell_room != room {
            self.shell_room = room;
            self.apply_shell_insets();
            self.place();
        }
    }

    /// Navigation mode (changes the tappable/gesture sources).
    pub fn set_nav_mode(&mut self, mode: NavMode) {
        self.settings.nav_mode = mode;
        self.place();
    }

    /// Adds or replaces a custom display-level source (e.g. a left dock or a floating-window caption).
    pub fn set_insets_source(&mut self, display: DisplayId, spec: SourceSpec) {
        let Some(dc) = self.displays.get_mut(&display) else { return };
        let mut s = InsetsSource::new(spec.id, spec.type_);
        s.frame = spec.frame;
        s.visible = spec.visible;
        s.flags = spec.flags;
        dc.extra_sources.insert(spec.id, s);
        self.place();
    }

    pub fn remove_insets_source(&mut self, display: DisplayId, id: i32) {
        if let Some(dc) = self.displays.get_mut(&display) {
            dc.extra_sources.remove(&id);
        }
        self.place();
    }

    /// Source local to one task window (caption bar of a shell-decorated freeform window).
    pub fn set_task_insets_source(&mut self, task: TaskId, spec: SourceSpec) {
        if let Some(t) = self.tasks.get_mut(&task) {
            let mut s = InsetsSource::new(spec.id, spec.type_);
            s.frame = spec.frame;
            s.visible = spec.visible;
            s.flags = spec.flags;
            t.local_sources.insert(spec.id, s);
        }
        self.place();
    }

    pub fn remove_task_insets_source(&mut self, task: TaskId, id: i32) {
        if let Some(t) = self.tasks.get_mut(&task) {
            t.local_sources.remove(&id);
        }
        self.place();
    }

    /// `InsetsPolicy.showTransient`: the shell reveals hidden bars over the content (swipe from
    /// an edge). Only types whose source is currently hidden qualify. Returns the types now
    /// transient. Does not change the layout.
    pub fn show_transient(&mut self, display: DisplayId, types: u32) -> u32 {
        let Some(dc) = self.displays.get_mut(&display) else { return 0 };
        let mut showing = dc.transient_types;
        for s in dc.raw.sources.values() {
            if !s.visible && s.type_ & types != 0 && s.type_ & (itype::STATUS_BARS | itype::NAVIGATION_BARS) != 0 {
                showing |= s.type_;
            }
        }
        if showing != dc.transient_types {
            let added = showing & !dc.transient_types;
            dc.transient_types = showing;
            self.emit(Effect::ShowTransient { display, types: added });
            self.place();
        }
        showing
    }

    /// `InsetsPolicy.hideTransient`.
    pub fn hide_transient(&mut self, display: DisplayId) {
        let Some(dc) = self.displays.get_mut(&display) else { return };
        let t = dc.transient_types;
        if t == 0 {
            return;
        }
        dc.transient_types = 0;
        self.emit(Effect::AbortTransient { display, types: t });
        self.place();
    }

    /// Transient types currently shown.
    pub fn transient_types(&self, display: DisplayId) -> u32 {
        self.displays.get(&display).map(|d| d.transient_types).unwrap_or(0)
    }

    /// The IMMS selected which window the IME is bound to (`WindowManagerInternal`
    /// `updateInputMethodTargetWindow`). `None` falls back to the focused window.
    pub fn set_ime_input_target(&mut self, display: DisplayId, window: Option<WindowId>) {
        if let Some(dc) = self.displays.get_mut(&display) {
            dc.ime.input_target = window;
        }
        self.place();
    }

    /// `ImeInsetsSourceProvider` -> `InsetsControlTarget.showInsets(ime)`: ask the IME target
    /// app to show or hide the IME (IMMS `showSoftInput`/`hideSoftInput`).
    pub fn request_ime_visibility(&mut self, display: DisplayId, show: bool) {
        if let Some(t) = self.effective_ime_target(display) {
            if show {
                self.emit(Effect::ShowInsets { window: t, types: itype::IME });
            } else {
                self.emit(Effect::HideInsets { window: t, types: itype::IME });
            }
        }
    }

    /// `IWindowManager.getWindowInsets(displayId, token)` / `InsetsPolicy.getInsetsForWindowMetrics`:
    /// the display state for a context without a window; transient bars are reported hidden.
    pub fn get_insets_for_window_metrics(&self, display: DisplayId, token: Option<TokenId>) -> InsetsState {
        let Some(dc) = self.displays.get(&display) else { return InsetsState::default() };
        let mut st = dc.raw.clone();
        for s in st.sources.values_mut() {
            if s.type_ & dc.transient_types != 0 {
                s.visible = false;
            }
        }
        if let Some(t) = token.and_then(|t| self.tokens.get(&t)).and_then(|t| t.activity.as_ref()).and_then(|a| self.tasks.get(&a.task)) {
            if !wmode::is_floating(t.info.windowing_mode) {
                st.rounded_corner_frame = t.info.bounds;
            }
            if !wmode::is_floating(t.info.windowing_mode) {
                if let Some(a) = self.anchored_insets(display, t.info.bounds, None) {
                    a.apply(&mut st);
                }
            }
        }
        st
    }

    /// `IWindowManager.getStableInsets`: empty on Android 16 QPR2 (`DecorInsets.Info.mConfigInsets`
    /// is never populated, see the TODO in `DisplayPolicy.DecorInsets`).
    pub fn get_stable_insets(&self, _display: DisplayId) -> Rect {
        Rect::EMPTY
    }
}
