//! The surface-placement pass (`WindowSurfacePlacer.performSurfacePlacement`): layout of all
//! windows, resize reporting (`WindowState.updateResizingWindowIfNeeded`/`reportResized`),
//! the draw state machine and layer effects.

use super::*;
use crate::config::MergedConfig;
use crate::consts::*;
use crate::geom::Point;
use crate::layout::{compute_frames, ClientWindowFrames};

impl WindowManager {
    /// Runs the placement pass to a fixed point and emits the resulting effects. Called at the
    /// end of every mutating public operation.
    pub fn place(&mut self) {
        if self.placing {
            return;
        }
        self.placing = true;
        let dids: Vec<DisplayId> = self.displays.keys().copied().collect();
        for _ in 0..8 {
            let mut again = false;
            for d in &dids {
                again |= self.rebuild_raw_insets(*d);
                again |= self.update_ime_control(*d);
            }
            again |= self.layout_all();
            for d in &dids {
                again |= self.update_focus(*d);
            }
            if !again {
                break;
            }
        }
        // IME source visibility depends on layout done above: one more rebuild.
        for d in &dids {
            self.rebuild_raw_insets(*d);
            self.queue_ime_requested(*d);
        }
        self.update_display_configs();
        self.commit_drawing();
        self.collect_resizing();
        self.apply_surface_changes();
        self.handle_resizing();
        self.notify_controls();
        self.update_system_bars_requests();
        self.update_orientation_requests();
        self.placing = false;
    }

    // ---------------------------------------------------------------------------------------
    // layout

    pub(crate) fn gone_for_layout(&self, w: &Window) -> bool {
        if w.view_visibility == VIEW_GONE || !w.relayout_called {
            return true;
        }
        let activity = self.tokens.get(&w.token).and_then(|t| t.activity.as_ref());
        match activity {
            Some(a) if !a.visible_requested => return true,
            None if !(w.layer.is_some() && w.policy_visible && !w.permanently_hidden) => return true,
            _ => {}
        }
        w.parent.and_then(|p| self.windows.get(&p)).is_some_and(|p| self.gone_for_layout(p))
    }

    fn layout_order(&self) -> Vec<WindowId> {
        let mut v: Vec<(bool, u64, WindowId)> = self.windows.values().map(|w| (w.parent.is_some(), w.add_seq, w.id)).collect();
        v.sort();
        v.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Lays out every window; returns true if any frame changed.
    fn layout_all(&mut self) -> bool {
        let mut changed = false;
        for id in self.layout_order() {
            changed |= self.layout_window(id);
        }
        changed
    }

    /// `DisplayPolicy.layoutWindowLw` + `WindowState.setFrames`.
    fn layout_window(&mut self, id: WindowId) -> bool {
        let w = &self.windows[&id];
        if self.gone_for_layout(w) {
            return false;
        }
        let Some(dc) = self.displays.get(&w.display) else { return false };
        let state = compute_insets_for_input(&dc.raw, &self.window_insets_input(w));
        let safe = dc.raw.display_cutout_safe();
        let bounds = self.window_bounds(w);
        let mode = self.window_windowing_mode(w);
        let attached = w.parent.and_then(|p| self.windows.get(&p)).map(|p| p.frames.frame);
        let mut fr = compute_frames(&w.attrs, &state, &safe, &bounds, mode, w.requested_w, w.requested_h, w.requested_visible_types, 1.0, attached);
        fr.seq = w.frames.seq;
        let changed = !w.have_frame || !fr.same_frames(&w.frames);
        let content_changed = (w.requested_w, w.requested_h) != w.last_requested || fr.parent_frame != w.frames.parent_frame;
        let w = self.windows.get_mut(&id).unwrap();
        w.frames = fr;
        w.have_frame = true;
        if content_changed {
            w.last_requested = (w.requested_w, w.requested_h);
        }
        changed
    }

    // ---------------------------------------------------------------------------------------
    // drawing

    fn can_show_windows(&self, w: &Window) -> bool {
        match self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => a.visible_requested || w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING,
            None => true,
        }
    }

    /// `commitFinishDrawingLocked` + `performShowLocked`, then layer visibility.
    fn commit_drawing(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in &ids {
            let w = &self.windows[id];
            if matches!(w.draw_state, DrawState::CommitDrawPending | DrawState::ReadyToShow) {
                let show = self.can_show_windows(w);
                let w = self.windows.get_mut(id).unwrap();
                w.draw_state = DrawState::ReadyToShow;
                if show {
                    w.draw_state = DrawState::HasDrawn;
                    w.shown_once = true;
                }
            }
        }
        self.report_activity_drawn();
        self.release_closing();
        // Layer visibility. What becomes visible goes out before what hides, so that a replaced window is never hidden by a
        // commit that does not show its replacement yet.
        let mut order: Vec<(bool, u64, WindowId)> = self.windows.values().map(|w| (w.parent.is_some(), w.add_seq, w.id)).collect();
        order.sort();
        let mut changes: Vec<(bool, WindowId, LayerId)> = vec![];
        for (_, _, id) in order {
            let w = &self.windows[&id];
            let Some(layer) = w.layer else { continue };
            let parent_ok = w.parent.and_then(|p| self.windows.get(&p)).is_none_or(|p| p.layer_shown);
            let desired = w.shown_once
                && (w.view_visibility == VIEW_VISIBLE || w.exiting)
                && w.policy_visible
                && !w.permanently_hidden
                && self.token_shown(w)
                && self.task_visible(w)
                && (parent_ok || w.parent.is_none());
            if desired != w.layer_shown {
                self.windows.get_mut(&id).unwrap().layer_shown = desired;
                changes.push((desired, id, layer));
            }
        }
        changes.sort_by_key(|(visible, _, _)| !*visible);
        for (visible, id, layer) in changes {
            if wm_trace_on() {
                let w = &self.windows[&id];
                eprintln!("rbwm: layer {layer:?} of {id:?} {}: shown_once {} view_visibility {} policy_visible {} permanently_hidden {} token_shown {} (requested {})", if visible { "shown" } else { "HIDDEN" }, w.shown_once, w.view_visibility, w.policy_visible, w.permanently_hidden, self.token_shown(w), self.token_visible_requested(w));
            }
            self.emit(Effect::SetLayerVisible { layer, window: id, visible });
        }
        self.release_lingering();
        // windows the client hid while their activity's hide was held: now they go (after the replacement was shown above)
        for id in std::mem::take(&mut self.exit_pending) {
            if self.windows.get(&id).is_some_and(|w| w.exiting && !self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.closing)) {
                self.destroy_surface(id);
            }
        }
        // the splash of an activity that has drawn goes AFTER its window was shown: never an empty frame between the two
        for t in std::mem::take(&mut self.starting_drawn) {
            self.remove_starting(t, StartingRemoval::Drawn);
        }
    }

    /// A removed window's layer goes once its activity's new window is shown (it came out of the pass above: the show first, then this
    /// destroy), or when the activity is gone or hidden for good.
    fn release_lingering(&mut self) {
        if self.lingering.is_empty() {
            return;
        }
        let all = std::mem::take(&mut self.lingering);
        for l in all {
            let replaced = self.tokens.get(&l.token).is_some_and(|t| t.windows.iter().filter_map(|w| self.windows.get(w)).any(|w| w.layer.is_some() && w.layer_shown && w.parent.is_none() && w.attrs.is_app_window() && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING));
            let hidden = self.tokens.get(&l.token).and_then(|t| t.activity.as_ref()).is_none_or(|a| !a.visible_requested && !a.closing);
            if replaced || hidden {
                self.destroy_lingering(l);
            } else {
                self.lingering.push(l);
            }
        }
    }

    pub(crate) fn destroy_lingering(&mut self, l: Lingering) {
        self.emit(Effect::SetLayerVisible { layer: l.layer, window: l.window, visible: false });
        self.emit(Effect::DestroyLayer { layer: l.layer, window: l.window });
    }

    /// The hide of an activity that was replaced goes out when the replacement has drawn (`AppTransitionController`: the closing apps
    /// are committed when the opening windows are drawn), or at once when nothing in its task is waiting to draw.
    fn release_closing(&mut self) {
        let closing: Vec<(TokenId, TaskId)> = self.tokens.iter().filter_map(|(id, t)| t.activity.as_ref().filter(|a| a.closing).map(|a| (*id, a.task))).collect();
        for (token, task) in closing {
            let waiting = self.tokens.iter().any(|(id, t)| *id != token && t.activity.as_ref().is_some_and(|a| a.task == task && a.visible_requested && !a.drawn_reported));
            if !waiting {
                self.commit_closing(token);
            }
        }
    }

    fn task_visible(&self, _w: &Window) -> bool {
        true
    }

    /// `ActivityRecord.onWindowsDrawn`: first time every app window of an activity is drawn.
    fn report_activity_drawn(&mut self) {
        let tokens: Vec<TokenId> = self.tokens.iter().filter(|(_, t)| t.activity.as_ref().is_some_and(|a| !a.drawn_reported && a.visible_requested)).map(|(id, _)| *id).collect();
        for t in tokens {
            let tk = &self.tokens[&t];
            let mains: Vec<&Window> = tk
                .windows
                .iter()
                .filter_map(|w| self.windows.get(w))
                .filter(|w| w.attrs.is_app_window() && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING && w.layer.is_some())
                .collect();
            if mains.is_empty() || !mains.iter().all(|w| w.draw_state == DrawState::HasDrawn) {
                continue;
            }
            let task = tk.activity.as_ref().map(|a| a.task);
            self.tokens.get_mut(&t).unwrap().activity.as_mut().unwrap().drawn_reported = true;
            self.emit(Effect::ActivityDrawn { token: t, task });
            // the starting window goes once the real one is shown (end of `commit_drawing`). The splash is the task's: when ANY activity of the
            // task has drawn, the one that holds it goes, whether it is the one that drew or a trampoline that never will (Luanti's `MainActivity`
            // starts `GameActivity` and finishes: its splash must not outlive the first real picture of the task, nor leave before it)
            if let Some(task) = task {
                let holders: Vec<TokenId> = self.tokens.iter().filter(|(_, k)| k.activity.as_ref().is_some_and(|a| a.task == task && a.splash)).map(|(id, _)| *id).collect();
                self.starting_drawn.extend(holders);
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // resize reporting

    fn ready_to_dispatch_insets(&self, w: &Window) -> bool {
        if w.attrs.type_ == wtype::TYPE_APPLICATION_STARTING || w.layer.is_none() || !w.relayout_called {
            return false;
        }
        match self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => a.visible_requested,
            None => self.is_visible(w),
        }
    }

    /// `WindowState.shouldSendRedrawForSync` (legacy, `mAlwaysSeqId` off).
    fn should_send_redraw_for_sync(w: &Window) -> bool {
        if w.redraw_for_sync_reported {
            return false;
        }
        if w.in_relayout && (w.prepare_sync_seq_id > 0 || (w.view_visibility == VIEW_VISIBLE && w.draw_state == DrawState::DrawPending)) {
            return false;
        }
        w.prepare_sync_seq_id > 0
    }

    /// `WindowState.updateResizingWindowIfNeeded` for every window, then `updateLastFrames`.
    fn collect_resizing(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.update_resizing_window_if_needed(id);
            let w = self.windows.get_mut(&id).unwrap();
            w.last_frame = w.frames.frame;
        }
    }

    fn update_resizing_window_if_needed(&mut self, id: WindowId) {
        let w = &self.windows[&id];
        let cur_insets = if self.ready_to_dispatch_insets(w) { self.window_insets_state(id) } else { None };
        let insets_changed = match (&cur_insets, &w.last.insets) {
            (Some(c), Some(l)) => !c.equals_with(l, false, false, true),
            _ => false,
        } || w.insets_changed;
        let has_surface = w.layer.is_some();
        if (!has_surface || self.gone_for_layout(w)) && !insets_changed {
            return;
        }
        // setReportResizeHints
        let size_changed = (w.last_frame.width(), w.last_frame.height()) != (w.frames.frame.width(), w.frames.frame.height());
        let last_force = w.last_force_reporting_resized | w.force_reporting_resized;
        let frame_size_changed = w.frame_size_changed | size_changed;
        let did_frame_insets_change = last_force || frame_size_changed;
        // Config changed since the last config reported to the client (not during relayout,
        // whose reply carries the latest configuration).
        let config_changed = !w.in_relayout && w.last.config.as_ref().is_none_or(|c| *c != self.window_config(w));
        let content_changed = did_frame_insets_change || config_changed;
        let visible_requested = self.token_visible_requested(w);
        let w = self.windows.get_mut(&id).unwrap();
        w.last_force_reporting_resized = last_force;
        w.frame_size_changed = frame_size_changed;
        if !content_changed && !w.redraw_for_sync_reported && w.prepare_sync_seq_id <= 0 {
            w.redraw_for_sync_reported = true;
        }
        let require_redraw = Self::should_send_redraw_for_sync(w);
        if content_changed || insets_changed || require_redraw {
            // consumeInsetsChange / onResizeHandled
            w.insets_changed = false;
            w.force_reporting_resized = false;
            if config_changed && visible_requested && w.layer.is_some() {
                w.draw_state = DrawState::DrawPending;
                let token = w.token;
                if let Some(a) = self.tokens.get_mut(&token).and_then(|t| t.activity.as_mut()) {
                    a.drawn_reported = false;
                }
            }
            self.resizing.insert(id);
        }
    }

    pub(crate) fn fill_client_frames(&mut self, id: WindowId) -> ClientWindowFrames {
        let attached = {
            let w = &self.windows[&id];
            w.parent.and_then(|p| self.windows.get(&p)).map(|p| p.frames.frame)
        };
        let w = self.windows.get_mut(&id).unwrap();
        let mut f = w.frames.clone();
        f.attached_frame = attached;
        f.compat_scale = 1.0;
        f.seq = crate::seq::next_seq(w.last.frames_seq);
        w.last.frames_seq = f.seq;
        w.frames.seq = f.seq;
        f
    }

    /// `fillClientWindowFramesAndConfiguration` configuration part.
    pub(crate) fn fill_config(&mut self, id: WindowId, use_latest: bool) -> MergedConfig {
        let w = &self.windows[&id];
        let latest = self.window_config(w);
        let w = self.windows.get_mut(&id).unwrap();
        if use_latest || w.last.config.is_none() {
            w.last.config = Some(latest.clone());
            latest
        } else {
            w.last.config.clone().unwrap()
        }
    }

    fn handle_resizing(&mut self) {
        let ids: Vec<WindowId> = std::mem::take(&mut self.resizing).into_iter().collect();
        for id in ids {
            self.report_resized(id);
        }
    }

    /// `WindowState.reportResized` (legacy sync path).
    fn report_resized(&mut self, id: WindowId) {
        let Some(w) = self.windows.get(&id) else { return };
        if !self.token_visible_requested(w) && self.tokens.get(&w.token).is_some_and(|t| t.activity.is_some()) {
            return;
        }
        let draw_pending = w.draw_state == DrawState::DrawPending;
        let display_id = w.display;
        let frames = self.fill_client_frames(id);
        let config = self.fill_config(id, true);
        let insets = self.fill_insets_state(id);
        let w = self.windows.get_mut(&id).unwrap();
        let sync_redraw = Self::should_send_redraw_for_sync(w);
        let sync_with_buffers = sync_redraw && w.prepare_sync_seq_id > 0;
        let report_draw = sync_redraw || draw_pending;
        let sync_seq_id = if sync_with_buffers { w.sync_seq_id } else { -1 };
        let force_layout = sync_with_buffers;
        w.last_force_reporting_resized = false;
        w.frame_size_changed = false;
        w.redraw_for_sync_reported = true; // markRedrawForSyncReported
        self.emit(Effect::ResizedCallback {
            window: id,
            frames,
            config,
            insets,
            report_draw,
            force_layout,
            display_id,
            sync_with_buffers,
            drag_resizing: false,
            sync_seq_id,
        });
    }

    // ---------------------------------------------------------------------------------------
    // surfaces

    /// `WindowLayout.computeSurfaceSize` (no drag-resizing).
    fn surface_size(w: &Window) -> (i32, i32) {
        let f = w.frames.frame;
        let (mut width, mut height) = if w.attrs.flags & flag::SCALED != 0 { (w.requested_w, w.requested_h) } else { (f.width(), f.height()) };
        width = width.max(1);
        height = height.max(1);
        let si = w.attrs.surface_insets;
        (width + si.left + si.right, height + si.top + si.bottom)
    }

    /// Geometry, alpha, stacking order and IME anchor effects.
    fn apply_surface_changes(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in &ids {
            let w = &self.windows[id];
            let Some(layer) = w.layer else { continue };
            if !w.have_frame {
                continue;
            }
            let frame = w.frames.frame;
            let origin = match w.parent.and_then(|p| self.windows.get(&p)) {
                Some(p) => Point { x: p.frames.frame.left, y: p.frames.frame.top },
                None => match self.task_of(w).and_then(|t| self.tasks.get(&t)) {
                    Some(t) => Point { x: t.info.bounds.left, y: t.info.bounds.top },
                    None => Point::default(),
                },
            };
            let si = w.attrs.surface_insets;
            let pos = Point { x: frame.left - origin.x - si.left, y: frame.top - origin.y - si.top };
            let size = Self::surface_size(w);
            let geom = (pos, size, frame);
            if w.last_geometry != Some(geom) {
                self.windows.get_mut(id).unwrap().last_geometry = Some(geom);
                self.emit(Effect::SetLayerGeometry { layer, window: *id, position: pos, size, frame });
            }
            let w = &self.windows[id];
            if w.last_alpha != w.attrs.alpha {
                let a = w.attrs.alpha;
                self.windows.get_mut(id).unwrap().last_alpha = a;
                self.emit(Effect::SetLayerAlpha { layer, window: *id, alpha: a });
            }
        }
        // Stacking order per layer parent, bottom to top.
        let dids: Vec<DisplayId> = self.displays.keys().copied().collect();
        for d in dids {
            let mut groups: BTreeMap<String, (LayerParent, Vec<(WindowId, LayerId)>)> = BTreeMap::new();
            for id in self.z_order(d).into_iter().rev() {
                let w = &self.windows[&id];
                let Some(layer) = w.layer else { continue };
                let p = self.layer_parent(w);
                groups.entry(format!("{p:?}")).or_insert_with(|| (p, vec![])).1.push((id, layer));
            }
            let dc = self.displays.get_mut(&d).unwrap();
            let stale: Vec<String> = dc.last_layer_orders.keys().filter(|k| !groups.contains_key(*k)).cloned().collect();
            for k in stale {
                dc.last_layer_orders.remove(&k);
            }
            let mut out = vec![];
            for (k, (p, order)) in groups {
                if dc.last_layer_orders.get(&k) != Some(&order) {
                    dc.last_layer_orders.insert(k, order.clone());
                    out.push(Effect::SetLayerOrder { parent: p, order });
                }
            }
            for e in out {
                self.emit(e);
            }
            // IME anchor.
            let ime_layer = self.ime_window(d).and_then(|i| self.windows.get(&i)).and_then(|w| w.layer);
            let above = self.ime_layering_target(d).and_then(|t| self.windows.get(&t)).and_then(|w| self.task_of(w));
            let cur = (ime_layer, above);
            let dc = self.displays.get_mut(&d).unwrap();
            if dc.last_ime_anchor != Some(cur) {
                let had = dc.last_ime_anchor.is_some();
                dc.last_ime_anchor = Some(cur);
                if had || ime_layer.is_some() {
                    self.emit(Effect::ImeLayerAnchor { display: d, layer: ime_layer, above_task: above });
                }
            }
        }
    }

    /// Controls changed for a window (IME control target moved, leash created/destroyed).
    fn notify_controls(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            let w = &self.windows[&id];
            let now = self.controls_for(w);
            if now != w.last.controls {
                let insets = self.fill_insets_state(id);
                let controls = self.fill_controls(id);
                self.emit(Effect::InsetsControlChanged { window: id, insets, controls });
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // display configuration, system bars, orientation

    fn update_display_configs(&mut self) {
        let dids: Vec<DisplayId> = self.displays.keys().copied().collect();
        for d in dids {
            let c = self.display_config(d);
            let dc = self.displays.get_mut(&d).unwrap();
            let had = dc.last_config.is_some();
            if dc.last_config.as_ref() != Some(&c) {
                dc.last_config = Some(c.clone());
                if had {
                    self.emit(Effect::DisplayConfigChanged { display: d, config: c });
                }
            }
        }
    }

    fn update_system_bars_requests(&mut self) {
        let dids: Vec<DisplayId> = self.displays.keys().copied().collect();
        for d in dids {
            let focused = self.displays[&d].focused_window;
            let (req, behavior, appearance, task) = match focused.and_then(|f| self.windows.get(&f)) {
                Some(w) => (w.requested_visible_types, w.attrs.insets_behavior, w.attrs.insets_appearance, self.task_of(w)),
                None => (0, 0, 0, None),
            };
            let cur = (focused, req, behavior, appearance);
            let dc = self.displays.get_mut(&d).unwrap();
            if dc.last_bars_request == Some(cur) || (dc.last_bars_request.is_none() && focused.is_none()) {
                continue;
            }
            dc.last_bars_request = Some(cur);
            self.emit(Effect::SystemBarsRequest { display: d, window: focused, task, requested_visible_types: req, behavior, appearance });
        }
    }

    /// Effective requested orientation of a task: top visible activity's
    /// `setRequestedOrientation`, else its main window's `screenOrientation`.
    fn task_orientation(&self, task: TaskId) -> Option<(Option<WindowId>, i32)> {
        let top = self
            .tokens
            .iter()
            .filter_map(|(id, t)| t.activity.as_ref().filter(|a| a.task == task && a.visible_requested).map(|a| (a.order, *id, a.requested_orientation)))
            .max_by_key(|(o, _, _)| *o)?;
        let main = self.tokens[&top.1].windows.iter().filter_map(|w| self.windows.get(w)).filter(|w| w.attrs.is_app_window() && w.parent.is_none()).min_by_key(|w| w.add_seq);
        if top.2 != orient::UNSPECIFIED && top.2 != orient::UNSET {
            return Some((main.map(|w| w.id), top.2));
        }
        let o = main.map(|w| w.attrs.screen_orientation).unwrap_or(orient::UNSPECIFIED);
        Some((main.map(|w| w.id), if o == orient::UNSET { orient::UNSPECIFIED } else { o }))
    }

    fn update_orientation_requests(&mut self) {
        let tids: Vec<TaskId> = self.tasks.keys().copied().collect();
        for t in tids {
            let Some((win, o)) = self.task_orientation(t) else { continue };
            let last = self.tasks[&t].last_orientation.unwrap_or(orient::UNSPECIFIED);
            if o != last {
                self.tasks.get_mut(&t).unwrap().last_orientation = Some(o);
                self.emit(Effect::RequestOrientation { task: Some(t), window: win, orientation: o });
            }
        }
    }
}
