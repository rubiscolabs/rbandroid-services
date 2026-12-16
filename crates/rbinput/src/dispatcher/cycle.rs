//! The per-connection dispatch cycle: building dispatch entries, publishing them, waiting for
//! `Finished`, ANR detection, cancelation synthesis (`enqueueDispatchEntryLocked`,
//! `startDispatchCycleLocked`, `doDispatchCycleFinishedCommand`, `processAnrsLocked`,
//! `synthesizeCancelationEvents*`).

use std::rc::Rc;

use super::entry::*;
use super::input_state::*;
use super::*;
use crate::conn::Connection;
use crate::geom::Transform;
use crate::transport::{CaptureBody, FocusBody, InputMessage, KeyBody, MessageBody, MotionBody, Status, TouchModeBody};

/// AID_SYSTEM: the uid recorded for targets without a window (monitors).
const AID_SYSTEM: i32 = 1000;

/// `resolveActionForSplitMotionEvent` (Input.cpp:60)
fn resolve_action_for_split(action: i32, flags: i32, props: &[PointerProperties], split_props: &[PointerProperties]) -> i32 {
    let masked = action_masked(action);
    if masked != AMOTION_EVENT_ACTION_POINTER_DOWN && masked != AMOTION_EVENT_ACTION_POINTER_UP {
        return action;
    }
    let idx = action_index(action);
    let affected = props[idx].id;
    let Some(split_idx) = split_props.iter().position(|p| p.id == affected) else {
        return AMOTION_EVENT_ACTION_MOVE; // the affected pointer is not part of this split
    };
    if split_props.len() > 1 {
        return make_pointer_action(masked, split_idx);
    }
    if masked == AMOTION_EVENT_ACTION_POINTER_UP {
        return if flags & AMOTION_EVENT_FLAG_CANCELED != 0 { AMOTION_EVENT_ACTION_CANCEL } else { AMOTION_EVENT_ACTION_UP };
    }
    AMOTION_EVENT_ACTION_DOWN
}

/// `expandCancellationMode`: (cancel pointer streams, cancel non-pointer streams)
fn expand_cancellation_mode(m: CancelMode) -> (bool, bool) {
    match m {
        CancelMode::AllEvents => (true, true),
        CancelMode::PointerEvents => (true, false),
        CancelMode::NonPointerEvents => (false, true),
        CancelMode::FallbackEvents => (false, true),
        CancelMode::HoverEvents => (true, false),
    }
}

impl<C: Connection> Dispatcher<C> {
    // ------------------------------------------------------------------ target -> entry

    /// `dispatchEventLocked`
    pub(crate) fn dispatch_event(&mut self, entry: &EventEntry, targets: Vec<InputTarget>) {
        self.process_interactions(entry, &targets);
        self.poke_user_activity(entry);
        for t in &targets {
            self.prepare_dispatch_cycle(entry, t);
        }
    }

    /// `processInteractionsLocked` (device interaction notification + the set of windows that
    /// recently interacted, used by `set_in_touch_mode`'s ownership check).
    pub(crate) fn process_interactions(&mut self, entry: &EventEntry, targets: &[InputTarget]) {
        let (device, time, display) = match entry {
            EventEntry::Key(k) => {
                if k.ev.action == AKEY_EVENT_ACTION_UP {
                    return;
                }
                let d = if k.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { k.ev.display_id };
                (k.ev.device_id, k.ev.event_time, d)
            }
            EventEntry::Motion(m) => {
                let a = m.ev.action;
                if a == AMOTION_EVENT_ACTION_UP
                    || a == AMOTION_EVENT_ACTION_CANCEL
                    || action_masked(a) == AMOTION_EVENT_ACTION_POINTER_UP
                {
                    return;
                }
                let d = if m.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { m.ev.display_id };
                (m.ev.device_id, m.ev.event_time, d)
            }
            _ => return,
        };
        let mut uids = std::collections::BTreeSet::new();
        let mut tokens = std::collections::BTreeSet::new();
        for t in targets {
            if t.dispatch_mode == DispatchMode::Outside {
                continue;
            }
            tokens.insert(t.connection);
            if let Some(w) = &t.window {
                uids.insert(w.owner_uid);
            }
        }
        self.push_effect(Effect::DeviceInteraction { device_id: device, timestamp: time, uids });
        self.interaction_tokens.insert(display, tokens);
    }

    /// `prepareDispatchCycleLocked`
    pub(crate) fn prepare_dispatch_cycle(&mut self, entry: &EventEntry, target: &InputTarget) {
        let token = target.connection;
        let Some(c) = self.connections.get(&token) else { return };
        if c.status != ConnectionStatus::Normal {
            return; // do not enqueue to a broken connection
        }
        if target.flags & tf::SPLIT != 0 {
            let EventEntry::Motion(orig) = entry else { return };
            if target.pointer_ids().count() != orig.ev.pointers.len() {
                let Some(first_down) = target.first_down_time_in_target else { return };
                let Some(split) = self.split_motion_event(orig, target.pointer_ids(), first_down) else { return };
                self.enqueue_dispatch_entry_and_start(token, EventEntry::Motion(split), target);
                return;
            }
        }
        self.enqueue_dispatch_entry_and_start(token, entry.clone(), target);
    }

    pub(crate) fn enqueue_dispatch_entry_and_start(&mut self, token: Token, entry: EventEntry, target: &InputTarget) {
        let was_empty = self.connections.get(&token).is_some_and(|c| c.outbound.is_empty());
        self.enqueue_dispatch_entry(token, entry, target);
        let now_empty = self.connections.get(&token).is_none_or(|c| c.outbound.is_empty());
        if was_empty && !now_empty {
            self.start_dispatch_cycle(token);
        }
    }

    /// `splitMotionEvent`: the sub-event carrying only `ids`. `None` when the event does not carry
    /// all of those pointers (a broken sequence of pointer ids).
    pub(crate) fn split_motion_event(&mut self, orig: &MotionEntry, ids: PointerIds, split_down_time: Nsecs) -> Option<MotionEntry> {
        let e = &orig.ev;
        let mut props = Vec::new();
        let mut coords = Vec::new();
        for (p, c) in e.pointers.iter().zip(e.coords.iter()) {
            if ids.test(p.id) {
                props.push(*p);
                coords.push(*c);
            }
        }
        if props.len() != ids.count() {
            return None; // missing pointers: dropping the split event
        }
        let action = resolve_action_for_split(e.action, e.flags, &e.pointers, &props);
        let mut ev = e.clone();
        ev.id = self.ids.next_id();
        ev.action = action;
        ev.down_time = split_down_time;
        ev.pointers = props;
        ev.coords = coords;
        Some(MotionEntry { ev, policy_flags: orig.policy_flags, injection: orig.injection, dispatch_in_progress: orig.dispatch_in_progress })
    }

    /// `createDispatchEntry`
    pub(crate) fn create_dispatch_entry(&mut self, target: &InputTarget, event: DispatchEvent, flags: u32, injection: Option<InjectionId>) -> DispatchEntry {
        let zero_coords = flags & tf::ZERO_COORDS != 0;
        let uid = target.window.as_ref().map(|w| w.owner_uid).unwrap_or(AID_SYSTEM);
        let window_id = target.window.as_ref().map(|w| w.id);
        let seq = self.next_seq();
        let mut de = DispatchEntry {
            seq,
            event,
            target_flags: flags,
            transform: target.default_pointer_transform(),
            raw_transform: target.raw_transform,
            global_scale_factor: target.global_scale_factor,
            delivery_time: 0,
            timeout_time: 0,
            resolved_motion_flags: 0,
            target_uid: uid,
            window_id,
            injection,
        };
        if target.use_default_pointer_transform() && !zero_coords {
            return de;
        }
        // Pointer targets: normalize every pointer to the transform of the first one.
        let DispatchEvent::Motion(m) = &mut de.event else { return de };
        if zero_coords {
            for c in &mut m.ev.coords {
                c.clear();
            }
            de.transform = Transform::IDENTITY;
        } else {
            let first = target.pointer_ids().first().unwrap_or(0);
            let t0 = target.transform_for_pointer(first);
            let inv = t0.inverse();
            let source = m.ev.source;
            for (i, p) in m.ev.pointers.iter().enumerate() {
                let cur = target.transform_for_pointer(p.id);
                let c = &mut m.ev.coords[i];
                calculate_transformed_coords_in_place(c, source, &cur); // into window space
                calculate_transformed_coords_in_place(c, source, &inv); // and into the normalized space
            }
            de.transform = t0;
        }
        de
    }

    /// `enqueueDispatchEntryLocked`: resolve the action/flags for this target (transmuting
    /// OUTSIDE/HOVER_*/hover-enter fill-in), keep the connection's stream state consistent
    /// (cancel a conflicting device's stream first; drop inconsistent events) and queue it.
    pub(crate) fn enqueue_dispatch_entry(&mut self, token: Token, entry: EventEntry, target: &InputTarget) {
        let is_key_or_motion = matches!(entry, EventEntry::Key(_) | EventEntry::Motion(_));
        let (is_monitor, status_ok) = match self.connections.get(&token) {
            Some(c) => (c.is_focus_monitor, c.status == ConnectionStatus::Normal),
            None => return,
        };
        if !status_ok {
            return;
        }
        if is_key_or_motion && target.window.is_none() && !is_monitor {
            debug_assert!(false, "all targets of non-monitors must have a window");
            return;
        }
        let injection = entry.injection();
        let event = match &entry {
            EventEntry::Key(k) => DispatchEvent::Key(k.clone()),
            EventEntry::Motion(m) => DispatchEvent::Motion(m.clone()),
            EventEntry::Focus(f) => DispatchEvent::Focus { id: f.id, has_focus: f.has_focus },
            EventEntry::PointerCaptureChanged(p) => DispatchEvent::Capture { id: p.id, enabled: p.request.is_enable() },
            EventEntry::TouchModeChanged(t) => DispatchEvent::TouchMode { id: t.id, in_touch_mode: t.in_touch_mode },
            EventEntry::DeviceReset(_) => return,
        };
        let mut de = self.create_dispatch_entry(target, event, target.flags, injection);

        match &mut de.event {
            DispatchEvent::Key(k) => {
                let c = self.connections.get_mut(&token).unwrap();
                if !c.input_state.track_key(k, k.ev.flags) {
                    return; // dropping inconsistent event
                }
            }
            DispatchEvent::Motion(me) => {
                let c = self.connections.get_mut(&token).unwrap();
                let orig_action = me.ev.action;
                let mut resolved_action = orig_action;
                let mut resolved_flags = me.ev.flags;
                match target.dispatch_mode {
                    DispatchMode::Outside => resolved_action = AMOTION_EVENT_ACTION_OUTSIDE,
                    DispatchMode::HoverExit => resolved_action = AMOTION_EVENT_ACTION_HOVER_EXIT,
                    DispatchMode::HoverEnter => resolved_action = AMOTION_EVENT_ACTION_HOVER_ENTER,
                    DispatchMode::SlipperyExit => resolved_action = AMOTION_EVENT_ACTION_CANCEL,
                    DispatchMode::SlipperyEnter => resolved_action = AMOTION_EVENT_ACTION_DOWN,
                    DispatchMode::AsIs => {}
                }
                if resolved_action == AMOTION_EVENT_ACTION_HOVER_MOVE
                    && !c.input_state.is_hovering(me.ev.device_id, me.ev.source, me.ev.display_id)
                {
                    // fill in the missing hover enter
                    resolved_action = AMOTION_EVENT_ACTION_HOVER_ENTER;
                }
                if resolved_action == AMOTION_EVENT_ACTION_CANCEL {
                    resolved_flags |= AMOTION_EVENT_FLAG_CANCELED;
                }
                if de.target_flags & tf::WINDOW_IS_OBSCURED != 0 {
                    resolved_flags |= AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED;
                }
                if de.target_flags & tf::WINDOW_IS_PARTIALLY_OBSCURED != 0 {
                    resolved_flags |= AMOTION_EVENT_FLAG_WINDOW_IS_PARTIALLY_OBSCURED;
                }
                if de.target_flags & tf::NO_FOCUS_CHANGE != 0 {
                    resolved_flags |= AMOTION_EVENT_FLAG_NO_FOCUS_CHANGE;
                }
                de.resolved_motion_flags = resolved_flags;
                if resolved_action != orig_action {
                    // A transmuted copy with a new id. HOVER_EXIT and CANCEL synthesized by the
                    // dispatcher take the coordinates of the last event the target saw.
                    let mut ev = me.ev.clone();
                    ev.id = self.ids.next_id();
                    ev.action = resolved_action;
                    ev.flags = resolved_flags;
                    if resolved_action == AMOTION_EVENT_ACTION_HOVER_EXIT || resolved_action == AMOTION_EVENT_ACTION_CANCEL {
                        let hovering = resolved_action == AMOTION_EVENT_ACTION_HOVER_EXIT;
                        let c = self.connections.get(&token).unwrap();
                        if let Some((p, co)) = c.input_state.pointers_of_last_event(&me.ev, hovering) {
                            ev.pointers = p;
                            ev.coords = co;
                        }
                    }
                    me.ev = ev;
                }
                // Only one device may be active in a window: cancel a conflicting stream first.
                let cancel = {
                    let c = self.connections.get_mut(&token).unwrap();
                    c.input_state.cancel_conflicting_input_stream(me, &mut self.ids)
                };
                if let Some(cancel) = cancel {
                    let cde = self.create_dispatch_entry(target, DispatchEvent::Motion(cancel.clone()), 0, None);
                    let mut cde = cde;
                    cde.resolved_motion_flags = cancel.ev.flags;
                    self.connections.get_mut(&token).unwrap().outbound.push_back(cde);
                }
                let c = self.connections.get_mut(&token).unwrap();
                if !c.input_state.track_motion(me, de.resolved_motion_flags) {
                    return; // dropping inconsistent event
                }
                let source = me.ev.source;
                let action = me.ev.action;
                let no_focus_change = de.resolved_motion_flags & AMOTION_EVENT_FLAG_NO_FOCUS_CHANGE != 0
                    && me.policy_flags & POLICY_FLAG_TRUSTED != 0;
                if !no_focus_change {
                    self.dispatch_pointer_down_outside_focus(source, action, token);
                }
            }
            DispatchEvent::Focus { .. } | DispatchEvent::Capture { .. } | DispatchEvent::TouchMode { .. } => {}
        }

        // Remember that the injector waits for this dispatch to complete.
        if de.has_foreground_target() {
            if let Some(id) = de.injection {
                if let Some(i) = self.injections.get_mut(&id) {
                    i.pending_foreground += 1;
                }
            }
        }
        self.connections.get_mut(&token).unwrap().outbound.push_back(de);
    }

    /// `dispatchPointerDownOutsideFocus`
    pub(crate) fn dispatch_pointer_down_outside_focus(&mut self, source: u32, action: i32, token: Token) {
        if source & AINPUT_SOURCE_CLASS_MASK != AINPUT_SOURCE_CLASS_POINTER || action_masked(action) != AMOTION_EVENT_ACTION_DOWN {
            return;
        }
        if self.focus.focused_window_token(self.focused_display) == Some(token) {
            return; // already focused
        }
        self.push_effect(Effect::PointerDownOutsideFocus { token });
    }

    // ------------------------------------------------------------------ publishing

    pub(crate) fn dispatching_timeout(&self, token: Token) -> Nsecs {
        if let Some(c) = self.connections.get(&token) {
            if c.is_focus_monitor {
                return self.config.monitor_dispatching_timeout;
            }
        }
        match self.windows.find_window_by_token(token, None) {
            Some(w) => w.dispatching_timeout,
            None => DEFAULT_INPUT_DISPATCHING_TIMEOUT_NS,
        }
    }

    /// The wire message for a dispatch entry (`publishMotionEvent` / `publishKeyEvent` / ...).
    pub(crate) fn build_message(de: &DispatchEntry) -> InputMessage {
        let body = match &de.event {
            DispatchEvent::Key(k) => MessageBody::Key(KeyBody::from_event(&k.ev, [0; 32])),
            DispatchEvent::Motion(m) => {
                let mut ev = m.ev.clone();
                ev.flags = de.resolved_motion_flags;
                ev.transform = de.transform;
                ev.raw_transform = de.raw_transform;
                ev.hmac = [0; 32];
                // Only pointer-source, non-zeroed events get the global scale on TOUCH/TOOL axes.
                if ev.source & AINPUT_SOURCE_CLASS_POINTER != 0
                    && de.target_flags & tf::ZERO_COORDS == 0
                    && de.global_scale_factor != 1.0
                {
                    for c in &mut ev.coords {
                        c.scale_global(de.global_scale_factor);
                    }
                }
                MessageBody::Motion(MotionBody::from_event(&ev))
            }
            DispatchEvent::Focus { id, has_focus } => MessageBody::Focus(FocusBody { event_id: *id, has_focus: *has_focus }),
            DispatchEvent::Capture { id, enabled } => {
                MessageBody::Capture(CaptureBody { event_id: *id, pointer_capture_enabled: *enabled })
            }
            DispatchEvent::TouchMode { id, in_touch_mode } => {
                MessageBody::TouchMode(TouchModeBody { event_id: *id, is_in_touch_mode: *in_touch_mode })
            }
        };
        InputMessage { seq: de.seq, body }
    }

    /// `startDispatchCycleLocked`: publish queued entries until the channel is full.
    pub(crate) fn start_dispatch_cycle(&mut self, token: Token) {
        let now = self.now;
        let timeout = self.dispatching_timeout(token);
        enum Outcome {
            Sent,
            Stop,
            Abort,
        }
        loop {
            let outcome = {
                let Some(c) = self.connections.get_mut(&token) else { return };
                if c.status != ConnectionStatus::Normal || c.outbound.is_empty() {
                    return;
                }
                let front = c.outbound.front_mut().unwrap();
                front.delivery_time = now;
                front.timeout_time = now + timeout;
                let msg = Self::build_message(front);
                match c.conn.send(&msg) {
                    Ok(()) => {
                        let de = c.outbound.pop_front().unwrap();
                        let t = de.timeout_time;
                        c.wait.push_back(de);
                        if c.responsive {
                            self.anr.insert(t, token);
                        }
                        Outcome::Sent
                    }
                    Err(Status::WouldBlock) => {
                        if c.wait.is_empty() {
                            // Unexpected: nothing is in flight, yet the pipe is full.
                            Outcome::Abort
                        } else {
                            // Full: wait for the app to catch up.
                            Outcome::Stop
                        }
                    }
                    Err(_) => Outcome::Abort,
                }
            };
            match outcome {
                Outcome::Sent => continue,
                Outcome::Stop => return,
                Outcome::Abort => {
                    self.abort_broken_dispatch_cycle(token, true);
                    return;
                }
            }
        }
    }

    // ------------------------------------------------------------------ finishing

    pub(crate) fn is_connection_responsive(c: &Conn<C>, now: Nsecs) -> bool {
        c.wait.iter().all(|e| e.timeout_time >= now)
    }

    /// `finishDispatchCycleLocked` + `doDispatchCycleFinishedCommand`
    pub(crate) fn finish_dispatch_cycle(&mut self, token: Token, seq: u32, handled: bool, _consume_time: Nsecs) {
        let now = self.now;
        let Some(c) = self.connections.get(&token) else { return };
        if c.status != ConnectionStatus::Normal {
            return;
        }
        let Some(pos) = c.wait.iter().position(|e| e.seq == seq) else { return };
        let (event, has_fg) = {
            let de = &c.wait[pos];
            (de.event.clone(), de.has_foreground_target())
        };
        let mut fallback: Option<KeyEntry> = None;
        if let DispatchEvent::Key(k) = &event {
            fallback = self.after_key_event(token, k.clone(), has_fg, handled);
        }
        // The wait queue may have changed (cancelations are enqueued on the outbound queue, but a
        // broken connection drains everything): look the entry up again.
        let Some(c) = self.connections.get_mut(&token) else { return };
        if let Some(pos) = c.wait.iter().position(|e| e.seq == seq) {
            let de = c.wait.remove(pos).unwrap();
            self.anr.erase(de.timeout_time, token);
            let mut became_responsive = false;
            if !c.responsive {
                c.responsive = Self::is_connection_responsive(c, now);
                became_responsive = c.responsive;
            }
            let normal = c.status == ConnectionStatus::Normal;
            if became_responsive {
                let pid = self.pid_of_connection(token);
                self.push_effect(Effect::WindowResponsive { token, pid });
            }
            if let Some(fb) = fallback {
                if normal {
                    if let Some(w) = self.windows.find_window_by_token(token, None) {
                        let mut t = InputTarget::new(token, de.target_flags);
                        t.window = Some(w.clone());
                        t.raw_transform = self.windows.display_transform(w.display_id);
                        t.global_scale_factor = w.global_scale_factor;
                        self.enqueue_dispatch_entry(token, EventEntry::Key(fb), &t);
                    }
                }
            }
            self.release_dispatch_entry(&de);
        }
        self.start_dispatch_cycle(token);
    }

    pub(crate) fn pid_of_connection(&self, token: Token) -> Option<i32> {
        let c = self.connections.get(&token)?;
        if c.is_focus_monitor {
            c.monitor_pid
        } else {
            self.windows.find_window_by_token(token, None).map(|w| w.owner_pid)
        }
    }

    /// `releaseDispatchEntry`: an injected event's dispatch to a foreground target is over.
    pub(crate) fn release_dispatch_entry(&mut self, de: &DispatchEntry) {
        if de.has_foreground_target() {
            if let Some(id) = de.injection {
                let done = match self.injections.get_mut(&id) {
                    Some(i) => {
                        i.pending_foreground = i.pending_foreground.saturating_sub(1);
                        i.pending_foreground == 0
                    }
                    None => false,
                };
                if done {
                    self.injection_dispatches_finished(id);
                }
            }
        }
    }

    /// `afterKeyEventLockedInterruptable`: unhandled-key fallback processing.
    pub(crate) fn after_key_event(&mut self, token: Token, key: KeyEntry, has_foreground: bool, handled: bool) -> Option<KeyEntry> {
        if key.ev.flags & AKEY_EVENT_FLAG_FALLBACK != 0 {
            return None; // a fallback that went unhandled is just reported
        }
        let original = key.ev.key_code;
        let c = self.connections.get_mut(&token)?;
        let mut fallback_code = c.input_state.fallback_key(original);
        if key.ev.action == AKEY_EVENT_ACTION_UP {
            c.input_state.remove_fallback_key(original);
        }
        if handled || !has_foreground {
            // The app handled the original key (or it is no longer a foreground target):
            // cancel the associated fallback, if any.
            if let Some(fc) = fallback_code {
                let mut ev = key.ev.clone();
                ev.flags |= AKEY_EVENT_FLAG_CANCELED;
                let _ = self.policy.dispatch_unhandled_key(token, &ev, key.policy_flags);
                if fc != AKEYCODE_UNKNOWN {
                    self.cancel_fallback_key(token, fc);
                }
                if let Some(c) = self.connections.get_mut(&token) {
                    c.input_state.remove_fallback_key(original);
                }
            }
            return None;
        }
        // Not handled: ask the policy what to do, but only for an initial down (or when a
        // fallback is already in flight).
        let initial_down = key.ev.action == AKEY_EVENT_ACTION_DOWN && key.ev.repeat_count == 0;
        if fallback_code.is_none() && !initial_down {
            return None;
        }
        let fb = self.policy.dispatch_unhandled_key(token, &key.ev, key.policy_flags);
        let c = self.connections.get_mut(&token)?;
        if c.status != ConnectionStatus::Normal {
            c.input_state.remove_fallback_key(original);
            return None;
        }
        let mut have_fallback = fb.is_some();
        if initial_down {
            // The fallback keycode is latched on the initial down.
            let code = fb.as_ref().map(|f| f.key_code).unwrap_or(AKEYCODE_UNKNOWN);
            fallback_code = Some(code);
            c.input_state.set_fallback_key(original, code);
        }
        let fc = fallback_code.unwrap_or(AKEYCODE_UNKNOWN);
        if fc != AKEYCODE_UNKNOWN && (!have_fallback || Some(fc) != fb.as_ref().map(|f| f.key_code)) {
            // The policy changed its mind: cancel the fallback in flight.
            self.cancel_fallback_key(token, fc);
            have_fallback = false;
            if key.ev.action != AKEY_EVENT_ACTION_UP {
                if let Some(c) = self.connections.get_mut(&token) {
                    c.input_state.set_fallback_key(original, AKEYCODE_UNKNOWN);
                }
            }
        }
        if have_fallback {
            let fb = fb.unwrap();
            let mut ev = fb.clone();
            ev.id = self.ids.next_id();
            ev.flags = fb.flags | AKEY_EVENT_FLAG_FALLBACK;
            ev.key_code = fc;
            return Some(KeyEntry {
                ev,
                policy_flags: key.policy_flags,
                injection: key.injection,
                dispatch_in_progress: true,
                synthetic_repeat: false,
                intercept: InterceptKeyResult::Continue,
                intercept_wakeup_time: 0,
            });
        }
        None
    }

    pub(crate) fn cancel_fallback_key(&mut self, token: Token, key_code: i32) {
        if let Some(w) = self.windows.find_window_by_token(token, None) {
            let mut o = CancelationOptions::new(CancelMode::FallbackEvents, "canceling previously dispatched fallback key");
            o.window_id = Some(w.id);
            o.key_code = Some(key_code);
            self.synthesize_cancelation_events_for_connection(token, &o, Some(w));
        }
    }

    // ------------------------------------------------------------------ broken / removed

    /// `abortBrokenDispatchCycleLocked`
    pub(crate) fn abort_broken_dispatch_cycle(&mut self, token: Token, notify: bool) {
        let mut released: Vec<DispatchEntry> = Vec::new();
        let mut was_normal = false;
        if let Some(c) = self.connections.get_mut(&token) {
            released.extend(c.outbound.drain(..));
            released.extend(c.wait.drain(..));
            if c.status == ConnectionStatus::Normal {
                c.status = ConnectionStatus::Broken;
                was_normal = true;
            }
        }
        for de in &released {
            self.release_dispatch_entry(de);
        }
        if was_normal && notify {
            self.push_effect(Effect::InputChannelBroken { token });
        }
    }

    /// `removeInputChannelLocked`
    pub(crate) fn remove_connection(&mut self, token: Token, notify: bool) {
        self.abort_broken_dispatch_cycle(token, notify);
        self.anr.erase_token(token);
        self.connections.remove(&token);
    }

    // ------------------------------------------------------------------ ANR

    /// `processAnrsLocked`. Returns true if it raised something (the loop runs again).
    pub(crate) fn process_anrs(&mut self) -> bool {
        let now = self.now;
        if let (Some(t), Some(_)) = (self.no_focused_timeout, &self.awaited_app) {
            if now >= t {
                self.process_no_focused_window_anr();
                self.awaited_app = None;
                self.no_focused_timeout = None;
                return true;
            }
        }
        let first = self.anr.first_timeout();
        if now < first {
            return false;
        }
        let Some(token) = self.anr.first_token() else { return false };
        if !self.connections.contains_key(&token) {
            self.anr.erase_token(token); // no longer have the connection
            return false;
        }
        if let Some(c) = self.connections.get_mut(&token) {
            c.responsive = false;
        }
        self.anr.erase_token(token); // stop waking up for this unresponsive connection
        self.on_anr(token);
        true
    }

    pub(crate) fn process_no_focused_window_anr(&mut self) {
        let Some(awaited) = self.awaited_app.clone() else { return };
        let focused_app = self.focused_apps.get(&self.awaited_display);
        if focused_app.map(|a| a.token) != Some(awaited.token) {
            return; // the focused application changed
        }
        let focused_window = self
            .focus
            .focused_window_token(self.awaited_display)
            .and_then(|t| self.windows.find_window_by_token(t, Some(self.awaited_display)));
        if focused_window.is_some() {
            return; // we now have a focused window
        }
        self.push_effect(Effect::NoFocusedWindowAnr { application: awaited });
    }

    /// `onAnrLocked(connection)`
    pub(crate) fn on_anr(&mut self, token: Token) {
        let now = self.now;
        let Some(c) = self.connections.get(&token) else { return };
        let Some(oldest) = c.wait.front() else {
            return; // the connection recovered
        };
        let waited_ms = (now - oldest.delivery_time) / 1_000_000;
        let reason = format!(
            "{} is not responding. Waited {}ms for {}",
            c.conn.name(),
            waited_ms,
            oldest.event.describe()
        );
        let pid = self.pid_of_connection(token);
        self.push_effect(Effect::WindowUnresponsive { token, pid, reason });
        self.cancel_events_for_anr(token);
    }

    /// `cancelEventsForAnrLocked`: stop the streams of the unresponsive connection; keep the
    /// connection (the policy decides whether to kill the app).
    pub(crate) fn cancel_events_for_anr(&mut self, token: Token) {
        let Some(c) = self.connections.get(&token) else { return };
        if c.status != ConnectionStatus::Normal {
            return;
        }
        let o = CancelationOptions::new(CancelMode::AllEvents, "application not responding");
        if c.is_focus_monitor {
            self.synthesize_cancelation_events_for_connection(token, &o, None);
        } else {
            let Some(w) = self.windows.find_window_by_token(token, None) else {
                return; // window removed: cancelations were already generated
            };
            let mut o = o;
            o.window_id = Some(w.id);
            self.synthesize_cancelation_events_for_connection(token, &o, Some(w));
        }
    }

    // ------------------------------------------------------------------ cancelation

    /// `synthesizeCancelationEventsForAllConnectionsLocked`
    pub(crate) fn synthesize_cancelation_events_for_all_connections(&mut self, mut o: CancelationOptions) {
        let (pointers, non_pointers) = expand_cancellation_mode(o.mode);
        if pointers {
            // Touched windows first, to avoid cancelling through an untouched window of the same
            // channel.
            let mut ids: Vec<i32> = Vec::new();
            for (d, s) in &self.touch_states {
                if o.display_id.is_some_and(|od| od != *d) {
                    continue;
                }
                for w in &s.windows {
                    ids.push(w.window_id);
                }
            }
            for id in ids {
                o.window_id = Some(id);
                self.synthesize_cancelation_events_for_window(&o, None);
            }
        }
        if non_pointers {
            // We do not track which windows have a key stream: ask all of them.
            let all: Vec<Rc<WindowInfo>> = self.windows.all_windows().cloned().collect();
            for w in all {
                o.window_id = Some(w.id);
                self.synthesize_cancelation_events_for_window(&o, Some(w));
            }
        }
        o.window_id = None;
        self.synthesize_cancelation_events_for_monitors(&o);
    }

    pub(crate) fn synthesize_cancelation_events_for_monitors(&mut self, o: &CancelationOptions) {
        let tokens: Vec<Token> = self.connections.iter().filter(|(_, c)| c.is_focus_monitor).map(|(t, _)| *t).collect();
        for t in tokens {
            self.synthesize_cancelation_events_for_connection(t, o, None);
        }
    }

    /// `synthesizeCancelationEventsForWindowLocked`: `window` overrides the lookup by
    /// `o.window_id` (needed for windows that are already gone from the store).
    pub(crate) fn synthesize_cancelation_events_for_window(&mut self, o: &CancelationOptions, window: Option<Rc<WindowInfo>>) {
        let w = window.or_else(|| o.window_id.and_then(|id| self.windows.find_window_by_id(id)));
        let Some(w) = w else { return };
        let Some(token) = w.token else { return };
        if !self.connections.contains_key(&token) {
            return;
        }
        self.synthesize_cancelation_events_for_connection(token, o, Some(w));
    }

    /// `synthesizeCancelationEventsForConnectionLocked`
    pub(crate) fn synthesize_cancelation_events_for_connection(
        &mut self,
        token: Token,
        o: &CancelationOptions,
        window: Option<Rc<WindowInfo>>,
    ) {
        let now = self.now;
        let events = {
            let Some(c) = self.connections.get_mut(&token) else { return };
            if !c.is_focus_monitor && window.is_none() {
                return; // cannot send to a non-monitor channel without a window
            }
            if c.status != ConnectionStatus::Normal {
                return;
            }
            c.input_state.synthesize_cancelation_events(now, o, &mut self.ids)
        };
        if events.is_empty() {
            return;
        }
        let was_empty = self.connections.get(&token).is_some_and(|c| c.outbound.is_empty());
        for ev in events {
            let mut targets = Vec::new();
            match &ev {
                EventEntry::Key(k) => {
                    if let Some(w) = &window {
                        self.add_window_target(w, DispatchMode::AsIs, 0, Some(k.ev.down_time), &mut targets);
                    } else {
                        targets.push(InputTarget::new(token, 0));
                    }
                }
                EventEntry::Motion(m) => {
                    if let Some(w) = &window {
                        let ids = PointerIds::from_props(&m.ev.pointers);
                        self.add_pointer_window_target(w, DispatchMode::AsIs, 0, ids, Some(m.ev.down_time), &mut targets);
                    } else {
                        let mut t = InputTarget::new(token, 0);
                        t.raw_transform = self.windows.display_transform(m.ev.display_id);
                        t.set_default_pointer_transform(t.raw_transform);
                        targets.push(t);
                    }
                }
                _ => continue,
            }
            let Some(t) = targets.into_iter().next() else { continue };
            self.enqueue_dispatch_entry(token, ev, &t);
        }
        let now_empty = self.connections.get(&token).is_none_or(|c| c.outbound.is_empty());
        if was_empty && !now_empty {
            self.start_dispatch_cycle(token);
        }
    }
}
