//! Tokens, tasks, displays and the shell-facing calls, plus read-only queries.

use super::*;
use crate::consts::*;
use crate::display::{BrightnessInfo, DisplayInfo, VirtualDisplayConfig, WifiDisplayStatus};
use crate::error::WmError;
use crate::geom::{Point, Rect};
use crate::insets::DisplayCutout;

impl WindowManager {
    // =========================================================================================
    // activity tokens (called by the task manager)
    // =========================================================================================

    /// Registers an activity token (`ActivityRecord` created) in an existing task.
    pub fn add_app_token(&mut self, token: TokenId, info: AppTokenInfo) -> Result<(), WmError> {
        let Some(task) = self.tasks.get(&info.task) else {
            return Err(WmError::IllegalArgument(format!("unknown task {:?}", info.task)));
        };
        if self.tokens.contains_key(&token) {
            return Err(WmError::IllegalArgument(format!("token {token:?} already exists")));
        }
        let display = task.info.display;
        let order = self.alloc_seq();
        self.tokens.insert(
            token,
            Token {
                window_type: wtype::TYPE_APPLICATION,
                display,
                activity: Some(ActivityData {
                    task: info.task,
                    package: info.package,
                    uid: info.uid,
                    legacy_config_insets: info.legacy_config_insets,
                    starting_expected: info.starting_window_expected,
                    has_starting: false,
                    splash: false,
                    visible_requested: false,
                    closing: false,
                    requested_orientation: orient::UNSET,
                    drawn_reported: false,
                    order,
                }),
                owner_can_manage_app_tokens: true,
                windows: vec![],
                persist_on_empty: true,
            },
        );
        self.place();
        Ok(())
    }

    /// `ActivityRecord.reparent(task)`: the activity (its windows and their layers) moves to another task, e.g. the activity that
    /// enters picture-in-picture leaves its task for the pinned one. The layers are reparented (`ReparentLayer`) and the windows laid
    /// out again against the new task's bounds and configuration.
    pub fn reparent_app_token(&mut self, token: TokenId, task: TaskId) -> Result<(), WmError> {
        if !self.tasks.contains_key(&task) {
            return Err(WmError::IllegalArgument(format!("unknown task {task:?}")));
        }
        let display = self.tasks[&task].info.display;
        let Some(t) = self.tokens.get_mut(&token) else {
            return Err(WmError::IllegalArgument(format!("unknown token {token:?}")));
        };
        let Some(a) = t.activity.as_mut() else {
            return Err(WmError::IllegalArgument(format!("{token:?} is not an activity token")));
        };
        if a.task == task {
            return Ok(());
        }
        a.task = task;
        t.display = display;
        let wins = t.windows.clone();
        for id in wins {
            let Some(w) = self.windows.get(&id) else { continue };
            // sub-windows hang off their parent window and move with it
            if w.parent.is_some() {
                continue;
            }
            if let Some(layer) = w.layer {
                self.emit(Effect::ReparentLayer { layer, window: id, parent: LayerParent::Task(task) });
            }
        }
        self.place();
        Ok(())
    }

    /// The activity was destroyed/removed: its windows are removed with it.
    pub fn remove_app_token(&mut self, token: TokenId) {
        self.remove_token_inner(token);
        self.place();
    }

    fn remove_token_inner(&mut self, token: TokenId) {
        self.remove_starting(token, StartingRemoval::Destroyed);
        let Some(t) = self.tokens.get(&token) else { return };
        let display = t.display;
        let wins: Vec<WindowId> = t.windows.clone();
        self.token_removing = Some(token);
        for w in wins {
            self.remove_window_inner(w);
        }
        self.token_removing = None;
        self.tokens.remove(&token);
        if let Some(dc) = self.displays.get_mut(&display) {
            if dc.focused_app == Some(token) {
                dc.focused_app = None;
            }
        }
    }

    /// `ActivityRecord.addStartingWindow` for a splash screen the adapter draws itself (the system's, not the app's: it exists before the
    /// app's process does). Returns `Ok(true)` when it was added (`Effect::StartingWindowAdded`, and a timeout is scheduled), `Ok(false)`
    /// when none is needed: the activity already drew, or already has one. It stays until the activity's first window has drawn
    /// (`Effect::StartingWindowRemoved { Drawn }`, after the effects that show that window), the activity is destroyed or its task is
    /// removed, or [`STARTING_WINDOW_TIMEOUT_MS`] passed.
    pub fn add_starting_window(&mut self, token: TokenId) -> Result<bool, WmError> {
        let Some(t) = self.tokens.get(&token) else {
            return Err(WmError::IllegalArgument(format!("unknown token {token:?}")));
        };
        let Some(a) = t.activity.as_ref() else {
            return Err(WmError::IllegalArgument(format!("{token:?} is not an activity token")));
        };
        let task = a.task;
        let drawn = a.drawn_reported || t.windows.iter().filter_map(|w| self.windows.get(w)).any(|w| w.attrs.is_app_window() && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING && w.draw_state == DrawState::HasDrawn);
        if a.splash || drawn {
            return Ok(false);
        }
        self.tokens.get_mut(&token).unwrap().activity.as_mut().unwrap().splash = true;
        self.emit(Effect::StartingWindowAdded { token, task });
        self.emit(Effect::ScheduleStartingTimeout { token, delay_ms: STARTING_WINDOW_TIMEOUT_MS });
        Ok(true)
    }

    /// Whether the activity's starting window is up.
    pub fn has_starting_window(&self, token: TokenId) -> bool {
        self.tokens.get(&token).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.splash)
    }

    /// `H.STARTING_WINDOW_TIMEOUT`: the splash of an activity that never drew goes anyway.
    pub fn starting_window_timeout(&mut self, token: TokenId) {
        self.remove_starting(token, StartingRemoval::TimedOut);
    }

    pub(crate) fn remove_starting(&mut self, token: TokenId, reason: StartingRemoval) {
        let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) else { return };
        if !std::mem::replace(&mut a.splash, false) {
            return;
        }
        let task = a.task;
        // `ActivityRecord.transferStartingWindow`: an activity that finishes before it drew hands its splash to the next one of its task that has
        // not drawn either (a trampoline); the splash only goes when that one has drawn
        if reason == StartingRemoval::Destroyed {
            let to = self
                .tokens
                .iter()
                .filter(|(id, t)| **id != token && t.activity.as_ref().is_some_and(|x| x.task == task && !x.splash && !x.drawn_reported && !x.closing))
                .max_by_key(|(_, t)| t.activity.as_ref().map_or(0, |x| x.order))
                .map(|(id, _)| *id);
            if let Some(to) = to {
                self.tokens.get_mut(&to).unwrap().activity.as_mut().unwrap().splash = true;
                self.emit(Effect::StartingWindowTransferred { from: token, to, task });
                self.emit(Effect::ScheduleStartingTimeout { token: to, delay_ms: STARTING_WINDOW_TIMEOUT_MS });
                return;
            }
        }
        self.emit(Effect::StartingWindowRemoved { token, task, reason });
    }

    /// `ActivityRecord.setVisibility`/`setClientVisible`: the activity became (in)visible.
    /// Sends `dispatchAppVisibility` to its windows when the client-visible state changes.
    pub fn set_app_visibility(&mut self, token: TokenId, visible: bool) {
        let Some(t) = self.tokens.get_mut(&token) else { return };
        let Some(a) = t.activity.as_mut() else { return };
        if a.visible_requested == visible {
            return;
        }
        a.visible_requested = visible;
        if !visible {
            a.drawn_reported = false;
        }
        let was_closing = std::mem::replace(&mut a.closing, false);
        let wins = t.windows.clone();
        if visible && was_closing {
            // shown again before the hide was committed (a trampoline activity finished): nothing changed for the client
            self.place();
            return;
        }
        if !visible {
            // the old activity's windows that are on screen stay there until the replacement has drawn (`commit_closing`)
            let on_screen = wins.iter().any(|id| self.windows.get(id).is_some_and(|w| w.layer_shown && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING));
            if wm_trace_on() {
                eprintln!("rbwm: token {token:?} hidden: on screen {on_screen}, windows {wins:?}");
            }
            if on_screen && closing_hold_enabled() {
                if let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) {
                    a.closing = true;
                }
                self.emit(Effect::ScheduleClosingTimeout { token, delay_ms: CLOSING_TIMEOUT_MS });
                self.place();
                return;
            }
        }
        for id in wins {
            let Some(w) = self.windows.get_mut(&id) else { continue };
            // The starting window is never hidden.
            if w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING && !visible {
                continue;
            }
            let seq_id = if visible {
                w.app_visibility_seq += 1;
                w.app_visibility_seq
            } else {
                -1
            };
            w.sent_app_visible = Some(visible);
            self.emit(Effect::DispatchAppVisibility { window: id, visible, seq_id });
        }
        self.place();
    }

    /// `WindowManagerService.H.APP_TRANSITION_TIMEOUT`: the closing activity's windows are hidden at last even if the
    /// replacement never drew (a crashed or stuck app).
    pub fn closing_timeout(&mut self, token: TokenId) {
        let closing = self.tokens.get(&token).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.closing);
        let lingering = self.lingering.iter().any(|l| l.token == token);
        if closing {
            self.commit_closing(token);
        }
        if lingering {
            // the replacement never drew: the old picture goes anyway
            let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.lingering).into_iter().partition(|l| l.token == token);
            self.lingering = keep;
            for l in gone {
                self.destroy_lingering(l);
            }
        }
        if closing || lingering {
            self.place();
        }
    }

    /// Gives up every old window frame that waits for its activity's new window (see [`WindowManager::closing_timeout`]).
    pub fn drop_lingering(&mut self) {
        for l in std::mem::take(&mut self.lingering) {
            self.destroy_lingering(l);
        }
        self.place();
    }

    /// `ActivityRecord.commitVisibility(false)`: the hide the transition held back goes out: the client is told, the layer hides.
    pub(crate) fn commit_closing(&mut self, token: TokenId) {
        let Some(t) = self.tokens.get_mut(&token) else { return };
        let Some(a) = t.activity.as_mut() else { return };
        if !std::mem::replace(&mut a.closing, false) {
            return;
        }
        let wins = t.windows.clone();
        self.exit_pending.extend(wins.iter().copied());
        for id in wins {
            let Some(w) = self.windows.get_mut(&id) else { continue };
            if w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING {
                continue;
            }
            w.sent_app_visible = Some(false);
            self.emit(Effect::DispatchAppVisibility { window: id, visible: false, seq_id: -1 });
        }
    }

    /// `ActivityRecord.setRequestedOrientation` (`ActivityInfo.SCREEN_ORIENTATION_*`).
    pub fn set_app_requested_orientation(&mut self, token: TokenId, orientation: i32) {
        if let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) {
            a.requested_orientation = orientation;
        }
        self.place();
    }

    /// The task manager's resumed/focused activity on a display (`mFocusedApp`).
    pub fn set_focused_app(&mut self, display: DisplayId, token: Option<TokenId>) {
        if let Some(dc) = self.displays.get_mut(&display) {
            dc.focused_app = token;
        }
        self.place();
    }

    /// `IWindowManager.addWindowToken(token, type, displayId)` (needs `MANAGE_APP_TOKENS`).
    pub fn add_window_token(&mut self, caller: &CallerInfo, token: TokenId, window_type: i32, display: DisplayId) -> Result<(), WmError> {
        if !caller.can_manage_app_tokens {
            return Err(WmError::Security("addWindowToken requires MANAGE_APP_TOKENS".into()));
        }
        if !self.displays.contains_key(&display) {
            return Err(WmError::IllegalArgument(format!("unknown display {display}")));
        }
        if self.tokens.contains_key(&token) {
            // Stock logs and ignores an existing token.
            return Ok(());
        }
        self.tokens.insert(token, Token { window_type, display, activity: None, owner_can_manage_app_tokens: true, windows: vec![], persist_on_empty: true });
        Ok(())
    }

    /// `IWindowManager.removeWindowToken`.
    pub fn remove_window_token(&mut self, caller: &CallerInfo, token: TokenId, display: DisplayId) -> Result<(), WmError> {
        if !caller.can_manage_app_tokens {
            return Err(WmError::Security("removeWindowToken requires MANAGE_APP_TOKENS".into()));
        }
        match self.tokens.get(&token) {
            Some(t) if t.display == display && t.activity.is_none() => {}
            _ => return Ok(()),
        }
        self.remove_token_inner(token);
        self.place();
        Ok(())
    }

    /// `IWindowManager.isWindowToken`.
    pub fn is_window_token(&self, token: TokenId) -> bool {
        self.tokens.contains_key(&token)
    }

    // =========================================================================================
    // tasks (called by the shell and the task manager)
    // =========================================================================================

    /// Creates or updates a task (= one shell window). A new task goes on top of its display.
    pub fn set_task(&mut self, info: TaskInfo) -> Result<(), WmError> {
        if !self.displays.contains_key(&info.display) {
            return Err(WmError::IllegalArgument(format!("unknown display {}", info.display)));
        }
        match self.tasks.get_mut(&info.id) {
            Some(t) => t.info = info,
            None => {
                let d = info.display;
                let id = info.id;
                self.tasks.insert(id, Task { info, local_sources: BTreeMap::new(), last_orientation: None });
                self.displays.get_mut(&d).unwrap().task_order.push(id);
            }
        }
        self.place();
        Ok(())
    }

    /// The bounds of a task's window.
    pub fn task_bounds(&self, task: TaskId) -> Option<Rect> {
        self.tasks.get(&task).map(|t| t.info.bounds)
    }

    /// Updates the bounds of a task (the shell moved/resized its window).
    pub fn set_task_bounds(&mut self, task: TaskId, bounds: Rect) -> Result<(), WmError> {
        let t = self.tasks.get_mut(&task).ok_or_else(|| WmError::IllegalArgument(format!("unknown task {task:?}")))?;
        t.info.bounds = bounds;
        self.place();
        Ok(())
    }

    /// Changes the insets policy of a task window.
    pub fn set_task_insets_policy(&mut self, task: TaskId, policy: TaskInsetsPolicy) -> Result<(), WmError> {
        let t = self.tasks.get_mut(&task).ok_or_else(|| WmError::IllegalArgument(format!("unknown task {task:?}")))?;
        t.info.insets_policy = policy;
        self.place();
        Ok(())
    }

    /// Removes a task and all its activities/windows.
    pub fn remove_task(&mut self, task: TaskId) {
        let Some(t) = self.tasks.get(&task) else { return };
        let display = t.info.display;
        let toks: Vec<TokenId> = self.tokens.iter().filter(|(_, t)| t.activity.as_ref().is_some_and(|a| a.task == task)).map(|(id, _)| *id).collect();
        for tok in toks {
            self.remove_token_inner(tok);
        }
        self.tasks.remove(&task);
        if let Some(dc) = self.displays.get_mut(&display) {
            dc.task_order.retain(|t| *t != task);
        }
        self.place();
    }

    /// The shell focused a task window: raise it and make its top activity the focused app, so
    /// the focused window is picked among that task's (and system) windows.
    pub fn focus_task(&mut self, task: TaskId) -> Result<(), WmError> {
        let display = self.tasks.get(&task).map(|t| t.info.display).ok_or_else(|| WmError::IllegalArgument(format!("unknown task {task:?}")))?;
        // a pinned task cannot take focus (`WindowConfiguration.canReceiveKeys`) and is on top anyway
        if self.tasks.get(&task).is_some_and(|t| t.info.windowing_mode == crate::consts::wmode::WINDOWING_MODE_PINNED) {
            return Ok(());
        }
        let top = self
            .tokens
            .iter()
            .filter_map(|(id, t)| t.activity.as_ref().filter(|a| a.task == task && a.visible_requested).map(|a| (a.order, *id)))
            .max_by_key(|(o, _)| *o)
            .map(|(_, id)| id);
        let dc = self.displays.get_mut(&display).unwrap();
        dc.task_order.retain(|t| *t != task);
        dc.task_order.push(task);
        dc.focused_app = top;
        self.place();
        Ok(())
    }

    /// Sets the bottom-to-top task order explicitly (shell reorder, e.g. recents).
    pub fn set_task_order(&mut self, display: DisplayId, order: Vec<TaskId>) {
        if let Some(dc) = self.displays.get_mut(&display) {
            let mut o: Vec<TaskId> = order.into_iter().filter(|t| self.tasks.get(t).is_some_and(|x| x.info.display == display)).collect();
            for t in dc.task_order.iter() {
                if !o.contains(t) {
                    o.insert(0, *t);
                }
            }
            dc.task_order = o;
        }
        self.place();
    }

    /// Shell policy visibility (`WindowState.hide/show`): hides a window without removing it.
    pub fn set_window_visible(&mut self, window: WindowId, visible: bool) {
        if let Some(w) = self.windows.get_mut(&window) {
            w.policy_visible = visible;
        }
        self.place();
    }

    // =========================================================================================
    // global settings
    // =========================================================================================

    pub fn set_night_mode(&mut self, night: bool) {
        self.settings.night_mode = night;
        self.place();
    }

    pub fn set_font_scale(&mut self, scale: f32) {
        self.settings.font_scale = scale;
        self.place();
    }

    pub fn set_locales(&mut self, locales: Vec<String>) {
        self.settings.locales = locales;
        self.place();
    }

    /// `IWindowManager.setInTouchMode`.
    pub fn set_in_touch_mode(&mut self, touch: bool) {
        self.settings.in_touch_mode = touch;
    }

    pub fn is_in_touch_mode(&self, _display: DisplayId) -> bool {
        self.settings.in_touch_mode
    }

    pub fn settings(&self) -> &WmSettings {
        &self.settings
    }

    // =========================================================================================
    // displays
    // =========================================================================================

    /// Fullscreen tasks that covered the old display bounds follow a display size change.
    fn follow_display_bounds(&mut self, d: DisplayId, old: Rect) {
        let new = match self.dm.display_info(d) {
            Some(i) => Rect::new(0, 0, i.logical_width, i.logical_height),
            None => return,
        };
        for t in self.tasks.values_mut() {
            if t.info.display == d && t.info.windowing_mode == wmode::WINDOWING_MODE_FULLSCREEN && t.info.bounds == old {
                t.info.bounds = new;
            }
        }
    }

    fn display_bounds(&self, d: DisplayId) -> Rect {
        self.dm.display_info(d).map(|i| Rect::new(0, 0, i.logical_width, i.logical_height)).unwrap_or_default()
    }

    /// The Rubisco shell rotated the picture: apps see the new `Display.getRotation()` and
    /// configuration. The shell must also resend its system-bar frames for the new rotation.
    /// Returns whether the rotation changed.
    pub fn set_display_rotation(&mut self, display: DisplayId, rotation: i32) -> Result<bool, WmError> {
        let old = self.display_bounds(display);
        let changed = self.dm.set_rotation(display, rotation)?;
        if changed {
            self.apply_shell_insets();
            self.follow_display_bounds(display, old);
            // Bars are in the old rotation's coordinates until the shell resends them.
            let new_rot = self.dm.rotation(display);
            let watchers: Vec<u64> = self.rotation_watchers.iter().filter(|(_, d)| **d == display).map(|(w, _)| *w).collect();
            for w in watchers {
                self.emit(Effect::RotationChanged { watcher: w, display, rotation: new_rot });
            }
        }
        self.place();
        Ok(changed)
    }

    pub fn set_display_size(&mut self, display: DisplayId, width: i32, height: i32, density_dpi: i32) -> Result<(), WmError> {
        let old = self.display_bounds(display);
        self.dm.set_natural_size(display, width, height, density_dpi)?;
        self.apply_shell_insets();
        self.follow_display_bounds(display, old);
        self.place();
        Ok(())
    }

    /// [`set_display_size`](Self::set_display_size) for freeform desktop windows: the display only provides room, **no task follows it**. Fullscreen-mode
    /// tasks whose bounds equal the old display bounds normally take the new ones (a phone turning); a desktop window has bounds of its own (the user's
    /// window), and another window growing the display must never change them.
    pub fn set_display_size_keep_tasks(&mut self, display: DisplayId, width: i32, height: i32, density_dpi: i32) -> Result<(), WmError> {
        self.dm.set_natural_size(display, width, height, density_dpi)?;
        self.apply_shell_insets();
        self.place();
        Ok(())
    }

    pub fn set_display_cutout(&mut self, display: DisplayId, cutout: DisplayCutout) -> Result<(), WmError> {
        self.dm.set_cutout(display, cutout)?;
        self.place();
        Ok(())
    }

    pub fn set_display_corner_radii(&mut self, display: DisplayId, radii: [i32; 4]) -> Result<(), WmError> {
        self.dm.set_corner_radii(display, radii)?;
        self.place();
        Ok(())
    }

    pub fn set_display_state(&mut self, display: DisplayId, state: i32) -> Result<(), WmError> {
        self.dm.set_state(display, state)
    }

    pub fn set_display_refresh_rate(&mut self, display: DisplayId, hz: f32) -> Result<(), WmError> {
        self.dm.set_refresh_rate(display, hz)
    }

    /// Model-only virtual display (nothing renders into it yet). Returns its id.
    pub fn create_virtual_display(&mut self, config: &VirtualDisplayConfig) -> Result<DisplayId, WmError> {
        let id = self.dm.create_virtual_display(config)?;
        self.displays.insert(id, DisplayContent::new(id));
        self.place();
        Ok(id)
    }

    /// Releases a virtual display. Fails while windows or tasks still live on it.
    pub fn release_virtual_display(&mut self, display: DisplayId) -> Result<(), WmError> {
        if self.windows.values().any(|w| w.display == display) || self.tasks.values().any(|t| t.info.display == display) {
            return Err(WmError::IllegalState(format!("display {display} still has windows or tasks")));
        }
        self.dm.remove_display(display)?;
        self.displays.remove(&display);
        self.tokens.retain(|_, t| t.display != display);
        Ok(())
    }

    // ----- IDisplayManager -----

    pub fn get_display_ids(&self, caller_uid: i32, include_disabled: bool) -> Vec<DisplayId> {
        self.dm.get_display_ids(caller_uid, include_disabled)
    }

    pub fn get_display_info(&self, caller_uid: i32, display: DisplayId) -> Option<DisplayInfo> {
        self.dm.get_display_info(caller_uid, display)
    }

    /// `display_info(display_id)`: unrestricted snapshot used by the adapter's parcel code.
    pub fn display_info(&self, display: DisplayId) -> Option<DisplayInfo> {
        self.dm.display_info(display).cloned()
    }

    pub fn register_display_callback(&mut self, cb: CallbackId, pid: i32, uid: i32) {
        self.dm.register_callback(cb, pid, uid);
    }

    pub fn register_display_callback_with_event_mask(&mut self, cb: CallbackId, pid: i32, uid: i32, mask: i64, has_manage_displays: bool) -> Result<(), WmError> {
        self.dm.try_register(cb, pid, uid, mask, has_manage_displays)
    }

    pub fn unregister_display_callback(&mut self, cb: CallbackId) {
        self.dm.unregister_callback(cb);
    }

    pub fn is_uid_present_on_display(&self, uid: i32, display: DisplayId) -> bool {
        self.dm.is_uid_present_on_display(uid, display)
    }

    pub fn get_stable_display_size(&self) -> Point {
        self.dm.get_stable_display_size()
    }

    pub fn get_wifi_display_status(&self) -> WifiDisplayStatus {
        self.dm.get_wifi_display_status()
    }

    pub fn get_brightness(&self, display: DisplayId) -> f32 {
        self.dm.get_brightness(display)
    }

    pub fn set_brightness(&mut self, display: DisplayId, b: f32) -> Result<(), WmError> {
        self.dm.set_brightness(display, b)
    }

    pub fn get_brightness_info(&self, display: DisplayId) -> Option<BrightnessInfo> {
        self.dm.get_brightness_info(display)
    }

    /// Read access to the display manager.
    pub fn display_manager(&self) -> &DisplayManager {
        &self.dm
    }

    // ----- IWindowManager display queries -----

    /// `getInitialDisplaySize`/`getBaseDisplaySize`: natural size (rotation 0).
    pub fn get_base_display_size(&self, display: DisplayId) -> Option<Point> {
        self.dm.display(display).map(|d| Point { x: d.spec.width, y: d.spec.height })
    }

    pub fn get_base_display_density(&self, display: DisplayId) -> Option<i32> {
        self.dm.display(display).map(|d| d.spec.density_dpi)
    }

    /// `getDisplayIdByUniqueId`: -1 (`INVALID_DISPLAY`) when unknown.
    pub fn get_display_id_by_unique_id(&self, unique_id: &str) -> DisplayId {
        for id in self.dm.get_display_ids(0, true) {
            if self.dm.display(id).is_some_and(|d| d.spec.unique_id == unique_id) {
                return id;
            }
        }
        disp::INVALID_DISPLAY
    }

    /// `getDefaultDisplayRotation` / `getDisplayUserRotation`.
    pub fn get_display_rotation(&self, display: DisplayId) -> i32 {
        self.dm.rotation(display)
    }

    /// `hasNavigationBar(displayId)`: true when the shell shows a navigation bar.
    pub fn has_navigation_bar(&self, display: DisplayId) -> bool {
        self.displays.get(&display).is_some_and(|d| d.nav.is_some())
    }

    /// `getPossibleDisplayInfo`: the display as it would look in each rotation.
    pub fn get_possible_display_info(&self, display: DisplayId) -> Vec<DisplayInfo> {
        match self.dm.display_info(display) {
            Some(i) => vec![i.clone()],
            None => vec![],
        }
    }

    /// `getDisplayImePolicy`: `DISPLAY_IME_POLICY_LOCAL` (0) on trusted displays, `HIDE` (2) else.
    pub fn get_display_ime_policy(&self, display: DisplayId) -> i32 {
        match self.dm.display_info(display) {
            Some(i) if i.flags & disp::FLAG_TRUSTED != 0 => 0,
            Some(_) => 2,
            None => 2,
        }
    }

    /// `watchRotation`: returns the current rotation; `Effect::RotationChanged` follows changes.
    pub fn watch_rotation(&mut self, watcher: u64, display: DisplayId) -> i32 {
        self.rotation_watchers.insert(watcher, display);
        self.dm.rotation(display)
    }

    pub fn remove_rotation_watcher(&mut self, watcher: u64) {
        self.rotation_watchers.remove(&watcher);
    }

    // =========================================================================================
    // read-only queries (shell, tests, adapter)
    // =========================================================================================

    pub fn window_info(&self, id: WindowId) -> Option<WindowInfo> {
        let w = self.windows.get(&id)?;
        Some(WindowInfo {
            id,
            token: w.token,
            task: self.task_of(w),
            display: w.display,
            window_type: w.attrs.type_,
            title: w.attrs.title.clone(),
            frame: w.frames.frame,
            display_frame: w.frames.display_frame,
            parent_frame: w.frames.parent_frame,
            view_visibility: w.view_visibility,
            draw_state: w.draw_state,
            layer: w.layer,
            layer_shown: w.layer_shown,
            has_focus: w.focused,
            requested_visible_types: w.requested_visible_types,
            policy_visible: w.policy_visible,
            parent: w.parent,
        })
    }

    /// Windows of a display, top-most first (`forAllWindows(topToBottom)`).
    pub fn windows_top_to_bottom(&self, display: DisplayId) -> Vec<WindowId> {
        self.z_order(display)
    }

    pub fn focused_window(&self, display: DisplayId) -> Option<WindowId> {
        self.displays.get(&display).and_then(|d| d.focused_window)
    }

    /// Uid of the app that owns the focused window of `display` (`InputManagerService.setInTouchMode`: only that app, or one holding
    /// `MODIFY_TOUCH_MODE_STATE`, may change the touch mode).
    pub fn focused_window_owner_uid(&self, display: DisplayId) -> Option<i32> {
        self.focused_window(display).and_then(|w| self.windows.get(&w)).map(|w| w.owner_uid)
    }

    pub fn focused_app(&self, display: DisplayId) -> Option<TokenId> {
        self.displays.get(&display).and_then(|d| d.focused_app)
    }

    pub fn task_order(&self, display: DisplayId) -> Vec<TaskId> {
        self.displays.get(&display).map(|d| d.task_order.clone()).unwrap_or_default()
    }

    /// Layers that currently exist (created and not yet destroyed).
    pub fn live_layers(&self) -> Vec<LayerId> {
        self.windows.values().filter_map(|w| w.layer).chain(self.lingering.iter().map(|l| l.layer)).collect()
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// The display's raw insets state (all sources, before per-window policy).
    pub fn raw_insets_state(&self, display: DisplayId) -> Option<InsetsState> {
        self.displays.get(&display).map(|d| d.raw.clone())
    }

    /// The merged configuration of a window as it would be reported now.
    pub fn window_merged_config(&self, id: WindowId) -> Option<MergedConfig> {
        self.windows.get(&id).map(|w| self.window_config(w))
    }

    /// The last frames reported to a window (what the app believes).
    pub fn last_reported_frames_seq(&self, id: WindowId) -> Option<i32> {
        self.windows.get(&id).map(|w| w.last.frames_seq)
    }

    /// IME control target of a display.
    pub fn ime_control_target(&self, display: DisplayId) -> Option<WindowId> {
        self.displays.get(&display).and_then(|d| d.ime.control_target)
    }

    /// Whether the IME is currently requested visible by its control target.
    pub fn ime_client_visible(&self, display: DisplayId) -> bool {
        self.displays.get(&display).is_some_and(|d| d.ime.client_visible)
    }

    /// Full display configuration (what `Configuration` apps on this display start from).
    pub fn display_configuration(&self, display: DisplayId) -> Config {
        self.display_config(display)
    }
}
