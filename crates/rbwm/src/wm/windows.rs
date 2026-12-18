//! `IWindowSession` operations: add, remove, relayout, finishDrawing and small hooks.

use super::*;
use crate::consts::add::*;
use crate::consts::relayout::*;
use crate::consts::*;
use crate::error::WmError;
use crate::geom::Rect;

/// `DisplayPolicy.TOAST_WINDOW_TIMEOUT` (`3500` ms).
const TOAST_WINDOW_TIMEOUT: i64 = 3500;
/// `Build.VERSION_CODES.N_MR1` / `O`.
const N_MR1: i32 = 25;
const O: i32 = 26;

fn is_system_alert_type(t: i32) -> bool {
    wtype::is_system_alert_window_type(t)
}

impl WindowManager {
    // ------------------------------------------------------------------------------------
    // sessions

    /// `IWindowManager.openSession`: registers a session for a client process.
    pub fn open_session(&mut self, session: SessionId, caller: CallerInfo) {
        self.sessions.insert(session, Session { caller, windows: vec![] });
    }

    /// Client process died (`Session.binderDied` -> `killSessionLocked`): all its windows go.
    pub fn session_died(&mut self, session: SessionId) {
        let Some(s) = self.sessions.remove(&session) else { return };
        // Remove roots first; children go with them.
        let mut ids = s.windows;
        ids.sort_by_key(|id| self.windows.get(id).map(|w| w.parent.is_some()).unwrap_or(false));
        for id in ids {
            self.remove_window_inner(id);
        }
        // Embedded input channels owned by the session are not tracked per session.
        self.place();
    }

    // ------------------------------------------------------------------------------------
    // add

    /// `DisplayPolicy`/`PhoneWindowManager.checkAddPermission`. Returns `ADD_OKAY` or an error.
    fn check_add_permission(&self, caller: &CallerInfo, attrs: &LayoutParams) -> i32 {
        let t = attrs.type_;
        if attrs.private_flags & pflag::IS_ROUNDED_CORNERS_OVERLAY != 0 && !caller.can_add_internal_system_window {
            return ADD_PERMISSION_DENIED;
        }
        if !(attrs.is_app_window() || attrs.is_sub_window() || attrs.is_system_window()) {
            return ADD_INVALID_TYPE;
        }
        if !attrs.is_system_window() {
            return ADD_OKAY;
        }
        if !is_system_alert_type(t) {
            use wtype::*;
            return match t {
                TYPE_TOAST | TYPE_ACCESSIBILITY_OVERLAY | TYPE_INPUT_METHOD | TYPE_WALLPAPER | TYPE_PRESENTATION | TYPE_PRIVATE_PRESENTATION
                | TYPE_VOICE_INTERACTION | TYPE_QS_DIALOG | TYPE_NAVIGATION_BAR_PANEL | TYPE_STATUS_BAR | TYPE_NOTIFICATION_SHADE | TYPE_NAVIGATION_BAR
                | TYPE_STATUS_BAR_ADDITIONAL | TYPE_STATUS_BAR_SUB_PANEL | TYPE_VOICE_INTERACTION_STARTING => ADD_OKAY,
                _ => {
                    if caller.can_add_internal_system_window { ADD_OKAY } else { ADD_PERMISSION_DENIED }
                }
            };
        }
        // System alert windows: apps need the overlay permission (and TYPE_APPLICATION_OVERLAY
        // from O on).
        if caller.is_system {
            return ADD_OKAY;
        }
        if t != wtype::TYPE_APPLICATION_OVERLAY && caller.target_sdk >= O {
            return if caller.can_add_internal_system_window { ADD_OKAY } else { ADD_PERMISSION_DENIED };
        }
        if caller.can_draw_overlays || caller.can_add_internal_system_window { ADD_OKAY } else { ADD_PERMISSION_DENIED }
    }

    /// `DisplayPolicy.adjustWindowParamsLw` and the sanitizers of `WindowManagerService`.
    fn adjust_window_params(&self, caller: &CallerInfo, attrs: &mut LayoutParams) -> Result<(), WmError> {
        use wtype::*;
        match attrs.type_ {
            TYPE_SYSTEM_OVERLAY | TYPE_SECURE_SYSTEM_OVERLAY => {
                attrs.flags |= flag::NOT_FOCUSABLE | flag::NOT_TOUCHABLE;
                attrs.flags &= !flag::WATCH_OUTSIDE_TOUCH;
            }
            TYPE_WALLPAPER => attrs.layout_in_display_cutout_mode = cutout_mode::ALWAYS,
            TYPE_TOAST => {
                if attrs.hide_timeout_ms < 0 || attrs.hide_timeout_ms > TOAST_WINDOW_TIMEOUT {
                    attrs.hide_timeout_ms = TOAST_WINDOW_TIMEOUT;
                }
                attrs.flags |= flag::NOT_TOUCHABLE;
            }
            TYPE_BASE_APPLICATION => {
                if attrs.is_fullscreen() && attrs.private_flags & pflag::FORCE_DRAW_BAR_BACKGROUNDS != 0 && attrs.fit_insets_types != 0 {
                    return Err(WmError::IllegalArgument(format!(
                        "Illegal attributes: Main window of {} that isn't translucent trying to fit insets. fitInsetsTypes={}",
                        attrs.package_name, attrs.fit_insets_types
                    )));
                }
            }
            _ => {}
        }
        if !caller.can_set_unrestricted_gesture_exclusion {
            attrs.private_flags &= !0x20; // PRIVATE_FLAG_UNRESTRICTED_GESTURE_EXCLUSION
        }
        // sanitizeFlagSlippery: only system callers keep FLAG_SLIPPERY.
        if attrs.flags & flag::SLIPPERY != 0 && !caller.can_add_internal_system_window && !caller.is_system {
            attrs.flags &= !flag::SLIPPERY;
        }
        Ok(())
    }

    /// `DisplayPolicy.validateAddingWindowLw`: permission/singleton rules. `Err` is a
    /// SecurityException, `Ok(code)` an `ADD_*` code.
    fn validate_adding_window(&self, caller: &CallerInfo, attrs: &LayoutParams, display: DisplayId) -> Result<i32, WmError> {
        use wtype::*;
        if attrs.private_flags & pflag::TRUSTED_OVERLAY != 0 && !caller.can_add_internal_system_window {
            return Err(WmError::Security("INTERNAL_SYSTEM_WINDOW required for TRUSTED_OVERLAY".into()));
        }
        if attrs.private_flags & pflag::INTERCEPT_GLOBAL_DRAG_AND_DROP != 0 && !caller.can_add_internal_system_window {
            return Err(WmError::Security("MANAGE_ACTIVITY_TASKS required".into()));
        }
        let singleton = matches!(attrs.type_, TYPE_STATUS_BAR | TYPE_NAVIGATION_BAR | TYPE_NOTIFICATION_SHADE | TYPE_KEYGUARD);
        if singleton {
            if !caller.has_status_bar_permission {
                return Err(WmError::Security("STATUS_BAR_SERVICE required".into()));
            }
            if self.windows.values().any(|w| w.display == display && w.attrs.type_ == attrs.type_) {
                return Ok(ADD_MULTIPLE_SINGLETON);
            }
        }
        match attrs.type_ {
            TYPE_NAVIGATION_BAR_PANEL | TYPE_STATUS_BAR_ADDITIONAL | TYPE_STATUS_BAR_SUB_PANEL | TYPE_VOICE_INTERACTION_STARTING => {
                if !caller.has_status_bar_permission {
                    return Err(WmError::Security("STATUS_BAR_SERVICE required".into()));
                }
            }
            TYPE_STATUS_BAR_PANEL => return Ok(ADD_INVALID_TYPE),
            _ => {}
        }
        if attrs.provided_insets.is_some() && !caller.has_status_bar_permission {
            return Err(WmError::Security("STATUS_BAR_SERVICE required to provide insets".into()));
        }
        Ok(ADD_OKAY)
    }

    /// `WindowManagerService.unprivilegedAppCanCreateTokenWith`.
    fn unprivileged_can_create_token(&self, caller: &CallerInfo, has_parent: bool, root_type: i32, ty: i32) -> bool {
        use wtype::*;
        if (FIRST_APPLICATION_WINDOW..=LAST_APPLICATION_WINDOW).contains(&root_type) {
            return false;
        }
        if matches!(root_type, TYPE_INPUT_METHOD | TYPE_VOICE_INTERACTION | TYPE_WALLPAPER | TYPE_QS_DIALOG | TYPE_ACCESSIBILITY_OVERLAY) {
            return false;
        }
        if ty == TYPE_TOAST && Self::toast_requires_token(caller, has_parent) {
            return false;
        }
        true
    }

    /// `doesAddToastWindowRequireToken`: apps targeting above N MR1 must use the token the
    /// notification service hands out.
    fn toast_requires_token(caller: &CallerInfo, has_parent: bool) -> bool {
        !has_parent && caller.target_sdk > N_MR1 && !caller.is_system
    }

    /// `IWindowSession.addToDisplayAsUser`.
    pub fn add_window(&mut self, session: SessionId, req: AddWindowRequest) -> Result<AddWindowResult, WmError> {
        let caller = self.sessions.get(&session).ok_or_else(|| WmError::IllegalState("unknown session".into()))?.caller.clone();
        let mut attrs = req.attrs.clone();
        let fail = |code: i32| Ok(AddWindowResult { code, data: None });

        let res = self.check_add_permission(&caller, &attrs);
        if res != ADD_OKAY {
            return fail(res);
        }
        let ty = attrs.type_;

        // Sub-windows attach to an existing, non-sub window named by `attrs.token`.
        let mut parent: Option<WindowId> = None;
        if attrs.is_sub_window() {
            let p = attrs.token.and_then(|t| self.windows.get(&WindowId(t.0)));
            match p {
                None => return fail(ADD_BAD_SUBWINDOW_TOKEN),
                Some(p) if p.attrs.is_sub_window() => return fail(ADD_BAD_SUBWINDOW_TOKEN),
                Some(p) => parent = Some(p.id),
            }
        }

        let display = parent.map(|p| self.windows[&p].display).unwrap_or(req.display_id);
        let info = self.dm.display_info(display);
        if !self.displays.contains_key(&display) || info.is_none() || !info.unwrap().has_access(caller.uid) {
            return fail(ADD_INVALID_DISPLAY);
        }
        if self.windows.contains_key(&req.client) {
            return fail(ADD_DUPLICATE_ADD);
        }
        let dflags = info.unwrap().flags;
        if ty == wtype::TYPE_PRIVATE_PRESENTATION && (dflags & disp::FLAG_PRIVATE == 0 || info.unwrap().owner_uid != caller.uid) {
            return fail(ADD_PERMISSION_DENIED);
        }
        if ty == wtype::TYPE_PRESENTATION && display == disp::DEFAULT_DISPLAY {
            return fail(ADD_INVALID_DISPLAY);
        }
        // Single device user: another user id is only allowed to privileged callers.
        let session_user = caller.uid / 100000;
        if req.user_id != session_user && !caller.can_add_internal_system_window {
            return fail(ADD_INVALID_USER);
        }

        // ---- token resolution (WindowManagerService.addWindow) ----
        let parent_attrs_token = parent.map(|p| self.windows[&p].token);
        let lookup = parent_attrs_token.or(attrs.token);
        let mut token_id = lookup.filter(|t| self.tokens.get(t).is_some_and(|tk| tk.display == display));
        let root_type = parent.map(|p| self.windows[&p].attrs.type_).unwrap_or(ty);
        let has_parent = parent.is_some();
        let mut new_token: Option<(TokenId, i32)> = None;
        let mut starting_marker = false;
        match token_id {
            None => {
                if !self.unprivileged_can_create_token(&caller, has_parent, root_type, ty) {
                    return fail(ADD_BAD_APP_TOKEN);
                }
                if has_parent {
                    token_id = parent_attrs_token;
                } else {
                    let id = attrs.token.unwrap_or(TokenId(req.client.0));
                    new_token = Some((id, ty));
                    token_id = Some(id);
                }
            }
            Some(tid) => {
                let tk = &self.tokens[&tid];
                if (wtype::FIRST_APPLICATION_WINDOW..=wtype::LAST_APPLICATION_WINDOW).contains(&root_type) {
                    let Some(a) = tk.activity.as_ref() else { return fail(ADD_NOT_APP_TOKEN) };
                    if !self.tasks.contains_key(&a.task) {
                        return fail(ADD_APP_EXITING);
                    }
                    if ty == wtype::TYPE_APPLICATION_STARTING {
                        if a.has_starting {
                            return fail(ADD_DUPLICATE_ADD);
                        }
                        if !a.starting_expected {
                            return fail(ADD_STARTING_NOT_NEEDED);
                        }
                        starting_marker = true;
                    }
                } else if root_type == wtype::TYPE_INPUT_METHOD
                    || root_type == wtype::TYPE_VOICE_INTERACTION
                    || root_type == wtype::TYPE_WALLPAPER
                    || root_type == wtype::TYPE_ACCESSIBILITY_OVERLAY
                    || root_type == wtype::TYPE_QS_DIALOG
                {
                    if tk.window_type != root_type {
                        return fail(ADD_BAD_APP_TOKEN);
                    }
                } else if ty == wtype::TYPE_TOAST {
                    if Self::toast_requires_token(&caller, has_parent) && tk.window_type != wtype::TYPE_TOAST {
                        return fail(ADD_BAD_APP_TOKEN);
                    }
                } else if tk.activity.is_some() {
                    // An app token cannot be used with other system types: make a fresh one.
                    attrs.token = None;
                    let id = TokenId(req.client.0);
                    new_token = Some((id, ty));
                    token_id = Some(id);
                }
            }
        }

        self.adjust_window_params(&caller, &mut attrs)?;
        let code = self.validate_adding_window(&caller, &attrs, display)?;
        if code != ADD_OKAY {
            return fail(code);
        }
        if ty == wtype::TYPE_TOAST && self.windows.values().any(|w| w.attrs.type_ == wtype::TYPE_TOAST && w.owner_uid == caller.uid) {
            return fail(ADD_DUPLICATE_ADD);
        }

        // ---- no failures from here on ----
        if let Some((id, t)) = new_token {
            self.tokens.insert(
                id,
                Token { window_type: t, display, activity: None, owner_can_manage_app_tokens: caller.can_add_internal_system_window, windows: vec![], persist_on_empty: false },
            );
        }
        let token_id = token_id.unwrap();
        if starting_marker {
            if let Some(a) = self.tokens.get_mut(&token_id).and_then(|t| t.activity.as_mut()) {
                a.has_starting = true;
            }
        }
        let seq = self.alloc_seq();
        let mut wattrs = attrs.clone();
        wattrs.token = Some(token_id);
        let policy_ok = true;
        let w = Window {
            id: req.client,
            session,
            token: token_id,
            parent,
            children: vec![],
            attrs: wattrs,
            display,
            owner_uid: caller.uid,
            add_seq: seq,
            view_visibility: req.view_visibility,
            requested_w: -1,
            requested_h: -1,
            requested_visible_types: req.requested_visible_types,
            relayout_called: false,
            in_relayout: false,
            relayout_seq: -1,
            removed: false,
            policy_visible: policy_ok,
            permanently_hidden: false,
            draw_state: DrawState::NoSurface,
            layer: None,
            layer_shown: false,
            shown_once: false,
            exiting: false,
            last_geometry: None,
            last_alpha: 1.0,
            frames: ClientWindowFrames::default(),
            last_frame: Rect::EMPTY,
            have_frame: false,
            force_reporting_resized: false,
            last_force_reporting_resized: false,
            frame_size_changed: false,
            insets_changed: false,
            last_requested: (-1, -1),
            sync_seq_id: 0,
            prepare_sync_seq_id: 0,
            redraw_for_sync_reported: true,
            last: LastReported { frames_seq: crate::seq::INIT_SEQ, insets_seq: crate::seq::INIT_SEQ, controls_seq: crate::seq::INIT_SEQ, ..Default::default() },
            given_content_insets: Rect::EMPTY,
            given_visible_insets: Rect::EMPTY,
            given_touchable_insets: 0,
            given_insets_pending: false,
            back_callback: None,
            input_channel: attrs.input_features & 1 == 0,
            focused: false,
            app_visibility_seq: 0,
            sent_app_visible: None,
        };
        self.windows.insert(req.client, w);
        self.tokens.get_mut(&token_id).unwrap().windows.push(req.client);
        if let Some(p) = parent {
            self.windows.get_mut(&p).unwrap().children.push(req.client);
        }
        self.sessions.get_mut(&session).unwrap().windows.push(req.client);

        if ty == wtype::TYPE_TOAST {
            let focus_uid = self.displays[&display].focused_window.and_then(|f| self.windows.get(&f)).map(|w| w.owner_uid);
            let w = &self.windows[&req.client];
            if Self::toast_requires_token(&caller, parent.is_some()) || attrs.flags & flag::NOT_FOCUSABLE == 0 || focus_uid.is_none() || focus_uid != Some(caller.uid) {
                let delay = w.attrs.hide_timeout_ms;
                self.emit(Effect::ScheduleToastTimeout { window: req.client, delay_ms: delay });
            }
        }

        let task = self.task_of(&self.windows[&req.client]);
        self.emit(Effect::WindowAdded {
            window: req.client,
            token: token_id,
            task,
            display,
            window_type: ty,
            title: attrs.title.clone(),
            package: attrs.package_name.clone(),
        });
        self.place();

        // Build the reply.
        let mut res = ADD_OKAY;
        if self.settings.in_touch_mode {
            res |= ADD_FLAG_IN_TOUCH_MODE;
        }
        let w = &self.windows[&req.client];
        if self.token_visible_requested(w) {
            res |= ADD_FLAG_APP_VISIBLE;
        }
        let attached = parent.map(|p| self.windows[&p].frames.frame);
        let insets = self.fill_insets_state(req.client);
        let controls = self.fill_controls(req.client);
        let mut frames = ClientWindowFrames::default();
        frames.attached_frame = attached;
        // The reply of addWindow carries no configuration (the first relayout does).
        Ok(AddWindowResult {
            code: res,
            data: Some(RelayoutData { frames, config: MergedConfig::default(), insets, controls, sync_seq_id: -1 }),
        })
    }

    // ------------------------------------------------------------------------------------
    // remove

    /// `IWindowSession.remove(clientToken)`.
    pub fn remove_window(&mut self, session: SessionId, window: WindowId) {
        match self.windows.get(&window) {
            Some(w) if w.session == session => {}
            _ => return,
        }
        self.client_removes = true;
        self.remove_window_inner(window);
        self.client_removes = false;
        self.place();
    }

    /// `WindowState.DeathRecipient`: the window's `IWindow` died with its process: nothing will replace the window, so no last frame is kept.
    pub fn remove_dead_window(&mut self, session: SessionId, window: WindowId) {
        match self.windows.get(&window) {
            Some(w) if w.session == session => {}
            _ => return,
        }
        self.remove_window_inner(window);
        self.place();
    }

    /// Destroys a window's surface: hide, then destroy the layer, exactly once.
    pub(crate) fn destroy_surface(&mut self, id: WindowId) {
        if wm_trace_on() {
            eprintln!("rbwm: destroy_surface {id:?}");
        }
        let Some(w) = self.windows.get_mut(&id) else { return };
        let Some(layer) = w.layer.take() else {
            w.draw_state = DrawState::NoSurface;
            return;
        };
        w.exiting = false;
        let shown = std::mem::replace(&mut w.layer_shown, false);
        w.shown_once = false;
        w.draw_state = DrawState::NoSurface;
        w.last_geometry = None;
        w.last_alpha = 1.0;
        if shown {
            self.emit(Effect::SetLayerVisible { layer, window: id, visible: false });
        }
        self.emit(Effect::DestroyLayer { layer, window: id });
    }

    pub(crate) fn remove_window_inner(&mut self, id: WindowId) {
        let Some(w) = self.windows.get(&id) else { return };
        if w.removed {
            return;
        }
        // Children first (WindowContainer.removeImmediately).
        for c in w.children.clone() {
            self.remove_window_inner(c);
        }
        let Some(w) = self.windows.get_mut(&id) else { return };
        w.removed = true;
        let (display, token, parent, session) = (w.display, w.token, w.parent, w.session);
        let was_focused = w.focused;
        let task = self.task_of(&self.windows[&id]);
        if wm_trace_on() {
            let w = &self.windows[&id];
            eprintln!("rbwm: remove_window {id:?} client_removes {} layer_shown {} token_removing {:?} requested {}", self.client_removes, w.layer_shown, self.token_removing, self.token_visible_requested(w));
        }
        let replaceable = {
            let w = &self.windows[&id];
            w.layer.is_some()
                && w.layer_shown
                && w.parent.is_none()
                && w.attrs.is_app_window()
                && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING
                && self.client_removes
                && self.token_removing != Some(w.token)
                && self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.visible_requested)
                && closing_hold_enabled()
        };
        if replaceable {
            // the activity is still on screen and will add a window again (a relaunch): its last frame stays until that one has drawn
            let w = self.windows.get_mut(&id).unwrap();
            let layer = w.layer.take().unwrap();
            w.layer_shown = false;
            w.shown_once = false;
            w.draw_state = DrawState::NoSurface;
            w.last_geometry = None;
            w.last_alpha = 1.0;
            self.lingering.push(Lingering { token, layer, window: id });
            self.emit(Effect::ScheduleClosingTimeout { token, delay_ms: CLOSING_TIMEOUT_MS });
        } else {
            self.destroy_surface(id);
        }
        let pending_sync = self.windows[&id].prepare_sync_seq_id;
        if pending_sync > 0 {
            // A removed window can never draw again: complete its sync.
            let seq = pending_sync;
            self.emit(Effect::SyncFinished { window: id, seq });
        }
        self.windows.remove(&id);
        self.resizing.remove(&id);
        if let Some(p) = parent.and_then(|p| self.windows.get_mut(&p)) {
            p.children.retain(|c| *c != id);
        }
        if let Some(s) = self.sessions.get_mut(&session) {
            s.windows.retain(|w| *w != id);
        }
        let mut drop_token = false;
        if let Some(t) = self.tokens.get_mut(&token) {
            t.windows.retain(|w| *w != id);
            drop_token = t.windows.is_empty() && !t.persist_on_empty && t.activity.is_none();
        }
        if drop_token {
            self.tokens.remove(&token);
        }
        if let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) {
            if self.windows.values().all(|w| w.token != token || w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING) {
                a.drawn_reported = false;
            }
        }
        if let Some(dc) = self.displays.get_mut(&display) {
            if dc.ime.input_target == Some(id) {
                dc.ime.input_target = None;
            }
        }
        let _ = was_focused; // the placement pass reports the focus loss/move (`update_focus`)
        self.ime_restore.remove(&id);
        self.ime_calls.push(ImeCall::WindowRemoved(id));
        self.emit(Effect::WindowRemoved { window: id, task, display });
    }

    // ------------------------------------------------------------------------------------
    // relayout

    fn window_for_client(&self, session: SessionId, id: WindowId) -> Option<&Window> {
        self.windows.get(&id).filter(|w| w.session == session && !w.removed)
    }

    /// `IWindowSession.relayout` (`want_surface` = `outSurface != null`, `want_result` =
    /// `outRelayoutResult != null`). Use `relayout_async` for the oneway variant.
    #[allow(clippy::too_many_arguments)]
    pub fn relayout(
        &mut self,
        session: SessionId,
        window: WindowId,
        attrs: Option<LayoutParams>,
        requested_width: i32,
        requested_height: i32,
        view_visibility: i32,
        flags: i32,
        seq: i32,
        last_sync_seq_id: i32,
        want_result: bool,
        want_surface: bool,
    ) -> Result<RelayoutResult, WmError> {
        let zero = RelayoutResult { code: 0, data: None, surface: SurfaceAction::None };
        if self.window_for_client(session, window).is_none() {
            return Ok(zero);
        }
        let caller = self.sessions[&session].caller.clone();
        {
            let w = self.windows.get_mut(&window).unwrap();
            if w.relayout_seq < seq {
                w.relayout_seq = seq;
            } else if w.relayout_seq > seq {
                return Ok(zero);
            }
        }
        let mut result = 0;
        // cancelAndRedraw (legacy sync path).
        {
            let w = &self.windows[&window];
            if w.prepare_sync_seq_id > 0 && w.prepare_sync_seq_id <= last_sync_seq_id {
                result |= RELAYOUT_RES_CANCEL_AND_REDRAW;
            }
        }
        if view_visibility != VIEW_GONE {
            let w = self.windows.get_mut(&window).unwrap();
            w.requested_w = requested_width;
            w.requested_h = requested_height;
        }

        let mut flag_changes = 0;
        let mut orientation_changed = false;
        if let Some(mut a) = attrs {
            self.adjust_window_params(&caller, &mut a)?;
            let w = &self.windows[&window];
            if w.attrs.type_ != a.type_ {
                return Err(WmError::IllegalArgument("Window type can not be changed after the window is added.".into()));
            }
            match (&w.attrs.provided_insets, &a.provided_insets) {
                (None, None) => {}
                (Some(x), Some(y)) if x.len() == y.len() => {
                    if x.iter().zip(y.iter()).any(|(p, q)| p.id != q.id) {
                        return Err(WmError::IllegalArgument("Insets ID can not be changed after the window is added.".into()));
                    }
                }
                _ => return Err(WmError::IllegalArgument("Insets amount can not be changed after the window is added.".into())),
            }
            flag_changes = w.attrs.flags ^ a.flags;
            orientation_changed = w.attrs.screen_orientation != a.screen_orientation;
            let title_changed = w.attrs.title != a.title;
            let alpha_changed = w.attrs.alpha != a.alpha;
            let token = w.attrs.token;
            let task = self.task_of(w);
            let w = self.windows.get_mut(&window).unwrap();
            let mut na = a;
            na.token = token;
            w.attrs = na;
            if title_changed {
                let title = w.attrs.title.clone();
                self.emit(Effect::WindowTitled { window, task, title });
            }
            if alpha_changed {
                let w = &self.windows[&window];
                if let Some(layer) = w.layer {
                    let alpha = w.attrs.alpha;
                    self.emit(Effect::SetLayerAlpha { layer, window, alpha });
                    self.windows.get_mut(&window).unwrap().last_alpha = alpha;
                }
            }
        }
        let _ = orientation_changed;

        let old_visibility = self.windows[&window].view_visibility;
        let became_visible = (old_visibility == VIEW_INVISIBLE || old_visibility == VIEW_GONE) && view_visibility == VIEW_VISIBLE;
        let mut focus_may_change = old_visibility != view_visibility || (flag_changes & flag::NOT_FOCUSABLE) != 0 || !self.windows[&window].relayout_called;
        let _ = became_visible;
        let was_visible = self.is_visible(&self.windows[&window]);

        {
            let w = self.windows.get_mut(&window).unwrap();
            w.relayout_called = true;
            w.in_relayout = true;
            w.view_visibility = view_visibility;
            w.given_insets_pending = flags & RELAYOUT_INSETS_PENDING != 0;
        }
        let should_relayout = {
            let w = &self.windows[&window];
            view_visibility == VIEW_VISIBLE
                && (self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()).is_none()
                    || w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING
                    // `ActivityRecord.isClientVisible()`: an activity that was told to hide but whose windows are held on screen for its
                    // replacement (`closing`) still has surfaces: a relayout of its window must not destroy the layer being shown
                    || self.token_shown(w))
        };

        if wm_trace_on() {
            let w = &self.windows[&window];
            eprintln!("rbwm: relayout {window:?} visibility {view_visibility} should_relayout {should_relayout} layer {:?} token_shown {} requested {}", w.layer, self.token_shown(w), self.token_visible_requested(w));
        }
        if !should_relayout && self.windows[&window].layer.is_some() {
            result |= RELAYOUT_RES_SURFACE_CHANGED;
            // the stopped activity's window while the activity that replaces it has not drawn: its picture stays until then
            let held = closing_hold_enabled() && self.windows[&window].layer_shown && self.tokens.get(&self.windows[&window].token).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.closing);
            if held {
                self.windows.get_mut(&window).unwrap().exiting = true;
            } else {
                self.destroy_surface(window);
            }
        } else if should_relayout {
            self.windows.get_mut(&window).unwrap().exiting = false;
        }
        let mut surface = SurfaceAction::None;
        if should_relayout && want_surface {
            if self.windows[&window].layer.is_none() {
                result |= RELAYOUT_RES_SURFACE_CHANGED;
                self.create_surface(window);
            }
        }

        self.place();

        if should_relayout {
            let w = &self.windows[&window];
            if !was_visible || w.draw_state != DrawState::HasDrawn {
                result |= RELAYOUT_RES_FIRST_TIME;
                focus_may_change = true;
            }
            if want_surface {
                if let Some(l) = w.layer {
                    surface = SurfaceAction::Use(l);
                }
            }
        } else if want_surface {
            let w = &self.windows[&window];
            surface = match (view_visibility == VIEW_VISIBLE, w.layer) {
                (true, Some(l)) => SurfaceAction::Use(l),
                _ => SurfaceAction::Release,
            };
        }
        let _ = focus_may_change; // focus is recomputed by every placement pass

        // Fill the outputs.
        let mut data = None;
        if want_result {
            let frames = self.fill_client_frames(window);
            let use_latest = should_relayout && self.token_visible_requested(&self.windows[&window]);
            let config = self.fill_config(window, use_latest);
            let insets = self.fill_insets_state(window);
            let controls = self.fill_controls(window);
            let w = self.windows.get_mut(&window).unwrap();
            let sync_next = w.prepare_sync_seq_id > 0;
            let sync_seq_id = if sync_next && view_visibility == VIEW_VISIBLE && w.sync_seq_id > last_sync_seq_id {
                w.redraw_for_sync_reported = true;
                w.sync_seq_id
            } else {
                -1
            };
            data = Some(RelayoutData { frames, config, insets, controls, sync_seq_id });
        }
        let w = self.windows.get_mut(&window).unwrap();
        w.force_reporting_resized = false; // onResizeHandled
        w.in_relayout = false;
        Ok(RelayoutResult { code: result, data, surface })
    }

    /// `IWindowSession.relayoutAsync` (oneway: no result, no surface).
    #[allow(clippy::too_many_arguments)]
    pub fn relayout_async(
        &mut self,
        session: SessionId,
        window: WindowId,
        attrs: Option<LayoutParams>,
        requested_width: i32,
        requested_height: i32,
        view_visibility: i32,
        flags: i32,
        seq: i32,
        last_sync_seq_id: i32,
    ) -> Result<(), WmError> {
        self.relayout(session, window, attrs, requested_width, requested_height, view_visibility, flags, seq, last_sync_seq_id, false, false).map(|_| ())
    }

    /// `WindowState.isVisible`: has a surface and is visible by policy and token.
    pub(crate) fn is_visible(&self, w: &Window) -> bool {
        w.layer.is_some() && w.view_visibility == VIEW_VISIBLE && w.policy_visible && !w.permanently_hidden && self.token_visible_requested(w) && !self.parent_not_visible(w)
    }

    fn parent_not_visible(&self, w: &Window) -> bool {
        w.parent.and_then(|p| self.windows.get(&p)).is_some_and(|p| !self.is_visible(p))
    }

    pub(crate) fn create_surface(&mut self, id: WindowId) {
        let layer = self.alloc_layer();
        let w = &self.windows[&id];
        let parent = self.layer_parent(w);
        let name = if w.attrs.title.is_empty() { format!("Window{{{:x}}}", id.0) } else { w.attrs.title.clone() };
        let ty = w.attrs.type_;
        self.emit(Effect::CreateLayer { layer, window: id, name, parent, window_type: ty });
        let w = self.windows.get_mut(&id).unwrap();
        w.layer = Some(layer);
        w.layer_shown = false;
        w.shown_once = false;
        w.draw_state = DrawState::DrawPending;
        w.last_geometry = None;
        // The activity must draw again before it counts as drawn.
        let token = w.token;
        if let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) {
            a.drawn_reported = false;
        }
    }

    // ------------------------------------------------------------------------------------
    // finishDrawing and friends

    /// `IWindowSession.finishDrawing(window, postDrawTransaction, seqId)`. `has_transaction`
    /// tells whether the client attached a transaction (buffers) to apply.
    pub fn finish_drawing(&mut self, session: SessionId, window: WindowId, seq_id: i32, has_transaction: bool) {
        let Some(w) = self.window_for_client(session, window) else { return };
        let sync_active = w.prepare_sync_seq_id > 0;
        let sync_still_pending = sync_active && w.prepare_sync_seq_id > seq_id;
        let layer = w.layer;
        let mut apply_tx = has_transaction;
        if sync_still_pending && has_transaction {
            // Stale buffer for an older sync request: dropped.
            apply_tx = false;
        }
        if sync_active && !sync_still_pending {
            let w = self.windows.get_mut(&window).unwrap();
            let seq = w.prepare_sync_seq_id;
            w.prepare_sync_seq_id = 0;
            w.redraw_for_sync_reported = true;
            self.emit(Effect::SyncFinished { window, seq });
        }
        {
            let w = self.windows.get_mut(&window).unwrap();
            if w.draw_state == DrawState::DrawPending {
                w.draw_state = DrawState::CommitDrawPending;
            }
        }
        if apply_tx {
            if let Some(layer) = layer {
                self.emit(Effect::ApplyPostDrawTransaction { window, layer, seq_id });
            }
        }
        self.place();
    }

    /// `IWindowSession.cancelDraw`: true if the client must redraw (a sync is pending).
    pub fn cancel_draw(&mut self, session: SessionId, window: WindowId, _seq_id: i32) -> bool {
        self.window_for_client(session, window).map(|w| w.prepare_sync_seq_id > 0).unwrap_or(false)
    }

    /// `IWindowSession.outOfMemory`: we never reclaim; the client keeps its surface.
    pub fn out_of_memory(&mut self, _session: SessionId, _window: WindowId) -> bool {
        false
    }

    /// `WindowState.applyWithNextDraw` / BLAST sync: ask the client for a synced draw. The next
    /// `ResizedCallback` carries `sync_with_buffers` and the sequence; `SyncFinished` is emitted
    /// when the client's `finishDrawing` covers it. Returns the sequence.
    pub fn request_sync(&mut self, window: WindowId) -> Option<i32> {
        let w = self.windows.get_mut(&window)?;
        self.next_sync += 1;
        let seq = self.next_sync;
        w.prepare_sync_seq_id = seq;
        w.sync_seq_id = seq;
        w.redraw_for_sync_reported = false;
        w.force_reporting_resized = true;
        self.resizing.insert(window);
        self.place();
        Some(seq)
    }

    /// `IWindowSession.setInsets`: the window's given content/visible insets (IME frame
    /// reporting). Clears the "insets pending" state of a relayout.
    pub fn set_insets(&mut self, session: SessionId, window: WindowId, touchable_insets: i32, content: Rect, visible: Rect) {
        let Some(w) = self.window_for_client(session, window) else { return };
        let _ = w;
        let w = self.windows.get_mut(&window).unwrap();
        w.given_touchable_insets = touchable_insets;
        w.given_content_insets = content;
        w.given_visible_insets = visible;
        w.given_insets_pending = false;
        self.place();
    }

    /// `IWindowSession.setOnBackInvokedCallbackInfo`: `(callback id, priority)`; `None` clears.
    pub fn set_on_back_invoked_callback_info(&mut self, session: SessionId, window: WindowId, info: Option<(u64, i32)>) {
        if self.window_for_client(session, window).is_some() {
            self.windows.get_mut(&window).unwrap().back_callback = info;
        }
    }

    /// The back callback currently registered by a window.
    pub fn back_callback_info(&self, window: WindowId) -> Option<(u64, i32)> {
        self.windows.get(&window).and_then(|w| w.back_callback)
    }

    /// `IWindowSession.grantInputChannel`: an embedded (`SurfaceControlViewHost`) window gets
    /// an input channel. The input subsystem is told through `Effect::EmbeddedInput`.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_input_channel(&mut self, session: SessionId, display: DisplayId, client_token: u64, host_window: Option<WindowId>, flags: i32, window_type: i32, input_features: i32) -> Result<(), WmError> {
        let caller = self.sessions.get(&session).ok_or_else(|| WmError::IllegalState("unknown session".into()))?.caller.clone();
        if !self.displays.contains_key(&display) {
            return Err(WmError::IllegalArgument(format!("unknown display {display}")));
        }
        if window_type != wtype::TYPE_APPLICATION && window_type != wtype::TYPE_BASE_APPLICATION && !caller.can_add_internal_system_window {
            return Err(WmError::Security("embedded windows other than application windows need INTERNAL_SYSTEM_WINDOW".into()));
        }
        self.emit(Effect::EmbeddedInput { client_token, display, host_window, window_type, flags, input_features, revoked: false });
        Ok(())
    }

    /// Embedded input channel update/removal.
    pub fn update_input_channel(&mut self, client_token: u64, display: DisplayId, flags: i32, input_features: i32, revoke: bool) {
        self.emit(Effect::EmbeddedInput { client_token, display, host_window: None, window_type: 0, flags, input_features, revoked: revoke });
    }

    /// `IWindowSession.startMovingTask`: only freeform task windows can be dragged by the app.
    pub fn start_moving_task(&mut self, session: SessionId, window: WindowId, x: f32, y: f32) -> bool {
        let Some(w) = self.window_for_client(session, window) else { return false };
        let Some(task) = self.task_of(w) else { return false };
        if self.tasks.get(&task).map(|t| t.info.windowing_mode) != Some(wmode::WINDOWING_MODE_FREEFORM) {
            return false;
        }
        self.emit(Effect::StartMovingTask { window, task, start_x: x, start_y: y });
        true
    }

    pub fn finish_moving_task(&mut self, session: SessionId, window: WindowId) {
        let Some(w) = self.window_for_client(session, window) else { return };
        if let Some(task) = self.task_of(w) {
            self.emit(Effect::FinishMovingTask { window, task });
        }
    }

    /// `WindowManagerService.H.WINDOW_HIDE_TIMEOUT`: hides a toast window for good.
    pub fn toast_timeout(&mut self, window: WindowId) {
        if let Some(w) = self.windows.get_mut(&window) {
            if w.attrs.type_ == wtype::TYPE_TOAST {
                w.permanently_hidden = true;
            }
        }
        self.place();
    }
}
