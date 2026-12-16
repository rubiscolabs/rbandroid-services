//! Inbound queue and target resolution: from a raw event to the list of connections it goes to
//! (`dispatchOnceInnerLocked`, `dispatchKeyLocked`, `dispatchMotionLocked`,
//! `findFocusedWindowTargetLocked`, `DispatcherTouchState::findTouchedWindowTargets`,
//! `setInputWindowsLocked`, `onFocusChangedLocked`).

use std::rc::Rc;

use super::entry::*;
use super::input_state::*;
use super::touch::*;
use super::windows::*;
use super::*;
use crate::conn::Connection;
use crate::geom::Transform;

/// `checkMotionAction` + `validateMotionEvent` (InputDispatcher.cpp:181-258).
pub fn validate_motion_event(action: i32, action_button: i32, props: &[PointerProperties]) -> Result<(), String> {
    let n = props.len();
    match action_masked(action) {
        AMOTION_EVENT_ACTION_DOWN | AMOTION_EVENT_ACTION_UP => {
            if n != 1 {
                return Err(format!("invalid pointer count {n}"));
            }
        }
        AMOTION_EVENT_ACTION_MOVE
        | AMOTION_EVENT_ACTION_HOVER_ENTER
        | AMOTION_EVENT_ACTION_HOVER_MOVE
        | AMOTION_EVENT_ACTION_HOVER_EXIT => {
            if n < 1 {
                return Err(format!("invalid pointer count {n}"));
            }
        }
        AMOTION_EVENT_ACTION_CANCEL | AMOTION_EVENT_ACTION_OUTSIDE | AMOTION_EVENT_ACTION_SCROLL => {}
        AMOTION_EVENT_ACTION_POINTER_DOWN | AMOTION_EVENT_ACTION_POINTER_UP => {
            let idx = action_index(action);
            if idx >= n {
                return Err(format!("invalid index {idx} for pointerCount {n}"));
            }
            if n <= 1 {
                return Err(format!("invalid pointer count {n} for {}", motion_action_to_string(action)));
            }
        }
        AMOTION_EVENT_ACTION_BUTTON_PRESS | AMOTION_EVENT_ACTION_BUTTON_RELEASE => {
            if action_button == 0 {
                return Err("action button should be nonzero".into());
            }
        }
        _ => return Err(format!("invalid action {action}")),
    }
    if n < 1 || n > MAX_POINTERS {
        return Err(format!("invalid pointer count {n}; value must be between 1 and {MAX_POINTERS}"));
    }
    let mut seen = PointerIds::none();
    for p in props {
        if p.id < 0 || p.id > MAX_POINTER_ID {
            return Err(format!("invalid pointer id {}; value must be between 0 and {MAX_POINTER_ID}", p.id));
        }
        if seen.test(p.id) {
            return Err(format!("duplicate pointer id {}", p.id));
        }
        seen.set(p.id);
    }
    Ok(())
}

/// `shouldSplitTouch`: everything except mouse-source events is split per window.
fn should_split_touch(source: u32) -> bool {
    !is_from_source(source, AINPUT_SOURCE_MOUSE)
}

fn is_pointer_from_stylus(e: &MotionEvent, i: usize) -> bool {
    is_from_source(e.source, AINPUT_SOURCE_STYLUS) && is_stylus_tool(e.pointers[i].tool_type)
}

/// `verifyTargetedInjection`
fn verify_targeted_injection<C: Connection>(
    d: &Dispatcher<C>,
    window: Option<&WindowInfo>,
    injection: Option<InjectionId>,
) -> Option<String> {
    let id = injection?;
    let target_uid = d.injections.get(&id)?.target_uid?;
    match window {
        None => Some(format!("No valid window target for injection into uid {target_uid}.")),
        Some(w) if w.owner_uid != target_uid => Some(format!(
            "Injected event targeted at uid {target_uid} would be dispatched to window '{}' owned by uid {}.",
            w.name, w.owner_uid
        )),
        _ => None,
    }
}

impl<C: Connection> Dispatcher<C> {
    // ------------------------------------------------------------------ ingress

    /// A raw key event from the input reader / shell (`notifyKey`). Errors: action not DOWN/UP.
    pub fn notify_key(&mut self, now: Nsecs, args: &NotifyKeyArgs) -> Result<(), InputError> {
        self.now = now;
        if args.action != AKEY_EVENT_ACTION_DOWN && args.action != AKEY_EVENT_ACTION_UP {
            return Err(InputError::InvalidEvent(format!("Key event has invalid action code {}", args.action)));
        }
        let mut policy_flags = args.policy_flags;
        let mut flags = args.flags;
        let mut meta = args.meta_state;
        if policy_flags & POLICY_FLAG_VIRTUAL != 0 || flags & AKEY_EVENT_FLAG_VIRTUAL_HARD_KEY != 0 {
            policy_flags |= POLICY_FLAG_VIRTUAL;
            flags |= AKEY_EVENT_FLAG_VIRTUAL_HARD_KEY;
        }
        if policy_flags & POLICY_FLAG_FUNCTION != 0 {
            meta |= AMETA_FUNCTION_ON;
        }
        policy_flags |= POLICY_FLAG_TRUSTED;
        let id = if args.id == 0 { self.ids.next_reader_id() } else { args.id };
        let ev = KeyEvent {
            id,
            device_id: args.device_id,
            source: args.source,
            display_id: args.display_id,
            action: args.action,
            flags,
            key_code: args.key_code,
            scan_code: args.scan_code,
            meta_state: meta,
            // The dispatcher tracks and generates repeats itself: repeatCount is always 0 here.
            repeat_count: 0,
            down_time: args.down_time,
            event_time: args.event_time,
        };
        self.policy.intercept_key_before_queueing(&ev, &mut policy_flags);
        if !self.config.key_repeat_enabled {
            policy_flags |= POLICY_FLAG_DISABLE_KEY_REPEAT;
        }
        self.enqueue_inbound(EventEntry::Key(KeyEntry {
            ev,
            policy_flags,
            injection: None,
            dispatch_in_progress: false,
            synthetic_repeat: false,
            intercept: InterceptKeyResult::Unknown,
            intercept_wakeup_time: 0,
        }));
        Ok(())
    }

    /// A raw motion event from the input reader / shell (`notifyMotion`). Errors: invalid action,
    /// pointer count or pointer ids.
    pub fn notify_motion(&mut self, now: Nsecs, args: &NotifyMotionArgs) -> Result<(), InputError> {
        self.now = now;
        if args.pointers.len() != args.coords.len() {
            return Err(InputError::InvalidEvent("pointer properties and coords differ in length".into()));
        }
        validate_motion_event(args.action, args.action_button, &args.pointers).map_err(InputError::InvalidEvent)?;
        let mut policy_flags = args.policy_flags | POLICY_FLAG_TRUSTED;
        self.policy.intercept_motion_before_queueing(
            args.display_id,
            args.source,
            args.action,
            args.event_time,
            &mut policy_flags,
        );
        if policy_flags & POLICY_FLAG_PASS_TO_USER == 0 {
            // ongoing gesture: let it complete
            if self.has_touching_or_hovering_pointers(args.display_id, args.device_id) {
                policy_flags |= POLICY_FLAG_PASS_TO_USER;
            }
        }
        let id = if args.id == 0 { self.ids.next_reader_id() } else { args.id };
        let ev = MotionEvent {
            id,
            device_id: args.device_id,
            source: args.source,
            display_id: args.display_id,
            action: args.action,
            action_button: args.action_button,
            flags: args.flags,
            meta_state: args.meta_state,
            button_state: args.button_state,
            classification: args.classification,
            edge_flags: AMOTION_EVENT_EDGE_FLAG_NONE,
            x_precision: args.x_precision,
            y_precision: args.y_precision,
            x_cursor_position: args.x_cursor_position,
            y_cursor_position: args.y_cursor_position,
            down_time: args.down_time,
            event_time: args.event_time,
            pointers: args.pointers.clone(),
            coords: args.coords.clone(),
            transform: Transform::IDENTITY,
            raw_transform: Transform::IDENTITY,
            hmac: [0; 32],
        };
        self.enqueue_inbound(EventEntry::Motion(MotionEntry { ev, policy_flags, injection: None, dispatch_in_progress: false }));
        Ok(())
    }

    /// `notifyDeviceReset`: cancel everything from the device and forget its touches.
    pub fn notify_device_reset(&mut self, now: Nsecs, device_id: DeviceId) {
        self.now = now;
        let id = self.ids.next_reader_id();
        self.enqueue_inbound(EventEntry::DeviceReset(DeviceResetEntry { id, event_time: now, device_id }));
    }

    pub(crate) fn has_touching_or_hovering_pointers(&self, display: DisplayId, device: DeviceId) -> bool {
        self.touch_states.get(&display).is_some_and(|s| s.has_touching_pointers(device) || s.has_hovering_pointers(device))
    }

    pub(crate) fn enqueue_inbound(&mut self, entry: EventEntry) {
        if let EventEntry::Key(k) = &entry {
            // A new UP for a key the policy asked to retry resets the retry so it can be dropped.
            if k.ev.action == AKEY_EVENT_ACTION_UP {
                if let Some(EventEntry::Key(p)) = &mut self.pending {
                    if p.ev.key_code == k.ev.key_code && p.intercept == InterceptKeyResult::TryAgainLater {
                        p.intercept = InterceptKeyResult::Unknown;
                        p.intercept_wakeup_time = 0;
                    }
                }
            }
        }
        self.inbound.push_back(entry);
    }

    // ------------------------------------------------------------------ the dispatch loop

    /// One iteration of `dispatchOnceInnerLocked`. Returns true when an event was fully processed
    /// (so the caller loops again immediately).
    pub(crate) fn dispatch_once_inner(&mut self) -> bool {
        let now = self.now;
        if !self.dispatch_enabled {
            self.reset_key_repeat();
        }
        if self.dispatch_frozen {
            return false;
        }
        if self.pending.is_none() {
            if self.inbound.is_empty() {
                if self.key_repeat.last_key.is_some() && now >= self.key_repeat.next_repeat_time {
                    let rep = self.synthesize_key_repeat();
                    self.pending = Some(EventEntry::Key(rep));
                }
                if self.pending.is_none() {
                    return false;
                }
            } else {
                self.pending = self.inbound.pop_front();
            }
            let p = self.pending.clone().unwrap();
            if p.policy_flags() & POLICY_FLAG_PASS_TO_USER != 0 {
                self.poke_user_activity(&p);
            }
        }
        let mut entry = self.pending.take().unwrap();
        let mut drop = DropReason::NotDropped;
        if entry.policy_flags() & POLICY_FLAG_PASS_TO_USER == 0 {
            drop = DropReason::Policy;
        } else if !self.dispatch_enabled {
            drop = DropReason::Disabled;
        }
        let done = match &mut entry {
            EventEntry::DeviceReset(d) => {
                drop = DropReason::NotDropped; // never dropped
                let d = d.clone();
                self.dispatch_device_reset(&d)
            }
            EventEntry::Focus(f) => {
                drop = DropReason::NotDropped;
                let f = f.clone();
                self.dispatch_focus(&f);
                true
            }
            EventEntry::TouchModeChanged(t) => {
                drop = DropReason::NotDropped;
                let t = t.clone();
                self.dispatch_touch_mode_change(&t);
                true
            }
            EventEntry::PointerCaptureChanged(p) => {
                let p = p.clone();
                drop = self.dispatch_pointer_capture_changed(&p);
                true
            }
            EventEntry::Key(k) => {
                if drop == DropReason::NotDropped && self.policy.is_stale_event(now, k.ev.event_time) {
                    drop = DropReason::Stale;
                }
                self.dispatch_key(k, &mut drop)
            }
            EventEntry::Motion(m) => {
                if drop == DropReason::NotDropped && self.policy.is_stale_event(now, m.ev.event_time) {
                    // only drop stale events when no gesture is ongoing
                    if !self.has_touching_or_hovering_pointers(m.ev.display_id, m.ev.device_id) {
                        drop = DropReason::Stale;
                    }
                }
                self.dispatch_motion(m, &mut drop)
            }
        };
        if done {
            if drop != DropReason::NotDropped {
                self.drop_inbound_event(&entry, drop);
            }
            self.release_inbound_event(&entry);
            true
        } else {
            self.pending = Some(entry);
            false
        }
    }

    /// `releaseInboundEventLocked`: an injected event that never got a result failed.
    pub(crate) fn release_inbound_event(&mut self, e: &EventEntry) {
        if let Some(id) = e.injection() {
            if self.injections.get(&id).is_some_and(|i| i.result == InjectionResult::Pending) {
                self.set_injection_result(Some(id), InjectionResult::Failed);
            }
            self.injection_entry_processed(id);
        }
    }

    pub(crate) fn synthesize_key_repeat(&mut self) -> KeyEntry {
        let last = self.key_repeat.last_key.clone().unwrap();
        let new_repeat = last.ev.repeat_count + 1;
        let mut flags = last.ev.flags & !AKEY_EVENT_FLAG_LONG_PRESS;
        if new_repeat == 1 {
            flags |= AKEY_EVENT_FLAG_LONG_PRESS; // only the first repeat
        }
        let policy_flags = last.policy_flags & (POLICY_FLAG_RAW_MASK | POLICY_FLAG_PASS_TO_USER | POLICY_FLAG_TRUSTED);
        let mut ev = last.ev.clone();
        ev.id = self.ids.next_id();
        ev.event_time = self.now;
        ev.flags = flags;
        ev.repeat_count = new_repeat;
        let e = KeyEntry {
            ev,
            policy_flags,
            injection: None,
            dispatch_in_progress: false,
            synthetic_repeat: true,
            intercept: InterceptKeyResult::Unknown,
            intercept_wakeup_time: 0,
        };
        self.key_repeat.last_key = Some(e.clone());
        self.key_repeat.next_repeat_time = self.now + self.config.key_repeat_delay;
        e
    }

    pub(crate) fn reset_key_repeat(&mut self) {
        self.key_repeat.last_key = None;
    }

    pub(crate) fn reset_no_focused_window_timeout(&mut self) {
        self.no_focused_timeout = None;
        self.awaited_app = None;
    }

    pub(crate) fn drop_inbound_event(&mut self, e: &EventEntry, reason: DropReason) {
        let text = match reason {
            DropReason::Policy => "inbound event was dropped because the policy consumed it",
            DropReason::Disabled => "inbound event was dropped because input dispatch is disabled",
            DropReason::Stale => "inbound event was dropped because it is stale",
            DropReason::NoPointerCapture => "inbound event was dropped because there is no window with Pointer Capture",
            DropReason::NotDropped => return,
        };
        match e {
            EventEntry::Key(k) => {
                let mut o = CancelationOptions::new(CancelMode::NonPointerEvents, text);
                o.display_id = Some(k.ev.display_id);
                o.device_id = Some(k.ev.device_id);
                self.synthesize_cancelation_events_for_all_connections(o);
            }
            EventEntry::Motion(m) => {
                let mode = if m.ev.source & AINPUT_SOURCE_CLASS_POINTER != 0 {
                    CancelMode::PointerEvents
                } else {
                    CancelMode::NonPointerEvents
                };
                let mut o = CancelationOptions::new(mode, text);
                o.display_id = Some(m.ev.display_id);
                o.device_id = Some(m.ev.device_id);
                self.synthesize_cancelation_events_for_all_connections(o);
            }
            _ => {}
        }
    }

    /// `resetAndDropEverythingLocked`
    pub(crate) fn reset_and_drop_everything(&mut self, reason: &str) {
        let o = CancelationOptions::new(CancelMode::AllEvents, reason);
        self.synthesize_cancelation_events_for_all_connections(o);
        self.reset_key_repeat();
        if let Some(p) = self.pending.take() {
            self.release_inbound_event(&p);
        }
        while let Some(e) = self.inbound.pop_front() {
            self.release_inbound_event(&e);
        }
        self.reset_no_focused_window_timeout();
        self.anr.clear();
        self.touch_states.clear();
    }

    // ------------------------------------------------------------------ simple event kinds

    pub(crate) fn dispatch_device_reset(&mut self, e: &DeviceResetEntry) -> bool {
        if self.key_repeat.last_key.as_ref().is_some_and(|k| k.ev.device_id == e.device_id) {
            self.reset_key_repeat();
        }
        let mut o = CancelationOptions::new(CancelMode::AllEvents, "device was reset");
        o.device_id = Some(e.device_id);
        self.synthesize_cancelation_events_for_all_connections(o);
        for s in self.touch_states.values_mut() {
            s.remove_all_pointers_for_device(e.device_id);
        }
        true
    }

    pub(crate) fn enqueue_focus_event(&mut self, token: Token, has_focus: bool, reason: &str) {
        if let Some(p) = self.pending.take() {
            // Give the pending event the chance to go to the newly focused window.
            self.inbound.push_front(p);
        }
        let id = self.ids.next_id();
        let entry = EventEntry::Focus(FocusEntry { id, event_time: self.now, token, has_focus, reason: reason.to_string() });
        // After the last focus event already queued, before everything else.
        let pos = self.inbound.iter().rposition(|e| matches!(e, EventEntry::Focus(_))).map(|i| i + 1).unwrap_or(0);
        self.inbound.insert(pos, entry);
    }

    pub(crate) fn dispatch_focus(&mut self, f: &FocusEntry) {
        if !self.connections.contains_key(&f.token) {
            return; // connection has gone away
        }
        let t = InputTarget::new(f.token, 0);
        self.dispatch_event(&EventEntry::Focus(f.clone()), vec![t]);
    }

    pub(crate) fn dispatch_touch_mode_change(&mut self, e: &TouchModeEntry) {
        let tokens: Vec<Token> = self
            .windows
            .windows_for_display(e.display_id)
            .iter()
            .filter_map(|w| w.token)
            .filter(|t| self.connections.contains_key(t))
            .collect();
        if tokens.is_empty() {
            return;
        }
        let targets = tokens.into_iter().map(|t| InputTarget::new(t, 0)).collect();
        self.dispatch_event(&EventEntry::TouchModeChanged(e.clone()), targets);
    }

    /// Returns the drop reason (`NotDropped` when handled normally).
    pub(crate) fn dispatch_pointer_capture_changed(&mut self, e: &PointerCaptureChangedEntry) -> DropReason {
        let have_window = self.window_with_pointer_capture.is_some();
        let token;
        if e.request.is_enable() {
            if have_window && e.request == self.pointer_capture_request {
                return DropReason::NotDropped; // no state change
            }
            if !self.pointer_capture_request.is_enable() {
                return DropReason::NoPointerCapture; // requested and released immediately
            }
            if e.request.seq != self.pointer_capture_request.seq {
                return DropReason::NotDropped; // stale ack
            }
            let Some(t) = self.focus.focused_window_token(self.focused_display) else {
                return DropReason::NoPointerCapture;
            };
            if e.request.window != Some(t) {
                return DropReason::NoPointerCapture;
            }
            self.window_with_pointer_capture = Some(t);
            token = t;
        } else {
            if !have_window {
                return DropReason::NotDropped; // already forced off by a focus change
            }
            token = self.window_with_pointer_capture.take().unwrap();
            self.clear_pointer_capture();
        }
        if !self.connections.contains_key(&token) {
            self.window_with_pointer_capture = None;
            self.clear_pointer_capture();
            return DropReason::NotDropped;
        }
        let t = InputTarget::new(token, 0);
        self.dispatch_event(&EventEntry::PointerCaptureChanged(e.clone()), vec![t]);
        DropReason::NotDropped
    }

    // ------------------------------------------------------------------ keys

    pub(crate) fn target_display_for_key(&self, e: &KeyEntry) -> DisplayId {
        if e.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { e.ev.display_id }
    }

    pub(crate) fn dispatch_key(&mut self, entry: &mut KeyEntry, drop: &mut DropReason) -> bool {
        let now = self.now;
        // Preprocessing.
        if !entry.dispatch_in_progress {
            if !entry.synthetic_repeat
                && entry.ev.action == AKEY_EVENT_ACTION_DOWN
                && entry.policy_flags & POLICY_FLAG_TRUSTED != 0
                && entry.policy_flags & POLICY_FLAG_DISABLE_KEY_REPEAT == 0
            {
                let same = self
                    .key_repeat
                    .last_key
                    .as_ref()
                    .filter(|l| l.ev.key_code == entry.ev.key_code && l.ev.device_id == entry.ev.device_id)
                    .map(|l| l.ev.repeat_count);
                if let Some(rc) = same {
                    // Two identical downs in a row: the driver repeats keys itself. Note the
                    // repeat but do not generate our own.
                    entry.ev.repeat_count = rc + 1;
                    self.reset_key_repeat();
                    self.key_repeat.next_repeat_time = Nsecs::MAX;
                } else {
                    self.reset_key_repeat();
                    self.key_repeat.next_repeat_time = entry.ev.event_time + self.config.key_repeat_timeout;
                }
                self.key_repeat.last_key = Some(entry.clone());
            } else if entry.ev.action == AKEY_EVENT_ACTION_UP
                && self.key_repeat.last_key.as_ref().is_some_and(|l| l.ev.device_id != entry.ev.device_id)
            {
                // The key on another device is still down: do not stop its repeat.
            } else if !entry.synthetic_repeat {
                self.reset_key_repeat();
            }
            if entry.ev.repeat_count == 1 {
                entry.ev.flags |= AKEY_EVENT_FLAG_LONG_PRESS;
            } else {
                entry.ev.flags &= !AKEY_EVENT_FLAG_LONG_PRESS;
            }
            entry.dispatch_in_progress = true;
        }

        // The policy asked to try again later.
        if entry.intercept == InterceptKeyResult::TryAgainLater {
            if now < entry.intercept_wakeup_time {
                return false;
            }
            entry.intercept = InterceptKeyResult::Unknown;
            entry.intercept_wakeup_time = 0;
        }

        let display = self.target_display_for_key(entry);
        if entry.intercept == InterceptKeyResult::Unknown {
            if entry.policy_flags & POLICY_FLAG_PASS_TO_USER != 0 {
                let focused = self.focus.focused_window_token(display);
                let mut ev = entry.ev.clone();
                ev.display_id = display;
                match self.policy.intercept_key_before_dispatching(focused, &ev, entry.policy_flags) {
                    InterceptDecision::Skip => entry.intercept = InterceptKeyResult::Skip,
                    InterceptDecision::Continue => entry.intercept = InterceptKeyResult::Continue,
                    InterceptDecision::TryAgainLater(delay) => {
                        entry.intercept = InterceptKeyResult::TryAgainLater;
                        entry.intercept_wakeup_time = now + delay;
                        return false;
                    }
                }
            } else {
                entry.intercept = InterceptKeyResult::Continue;
            }
        }
        if entry.intercept == InterceptKeyResult::Skip && *drop == DropReason::NotDropped {
            *drop = DropReason::Policy;
        }

        // Dropping the event.
        if *drop != DropReason::NotDropped {
            let r = if *drop == DropReason::Policy { InjectionResult::Succeeded } else { InjectionResult::Failed };
            self.set_injection_result(entry.injection, r);
            return true;
        }

        // Identify targets.
        let window = match self.find_focused_window_target(display, true, entry.injection) {
            Ok(w) => w,
            Err(InjectionResult::Pending) => return false,
            Err(r) => {
                self.set_injection_result(entry.injection, r);
                return true;
            }
        };
        self.set_injection_result(entry.injection, InjectionResult::Succeeded);
        let mut targets = Vec::new();
        self.add_window_target(&window, DispatchMode::AsIs, tf::FOREGROUND, Some(entry.ev.down_time), &mut targets);
        self.add_focus_monitoring_targets(display, &mut targets);
        self.dispatch_event(&EventEntry::Key(entry.clone()), targets);
        true
    }

    /// `shouldWaitToSendKeyLocked`: a key waits for earlier events (which may move focus) to be
    /// acknowledged, for at most `key_waiting_for_events_timeout`.
    pub(crate) fn should_wait_to_send_key(&mut self) -> bool {
        let now = self.now;
        if self.anr.is_empty() {
            self.key_waiting_timeout = None;
            return false;
        }
        match self.key_waiting_timeout {
            None => {
                self.key_waiting_timeout = Some(now + self.policy.key_waiting_for_events_timeout());
                true
            }
            Some(t) if now < t => true,
            Some(_) => {
                self.key_waiting_timeout = None;
                false
            }
        }
    }

    /// `findFocusedWindowTargetLocked`
    pub(crate) fn find_focused_window_target(
        &mut self,
        display: DisplayId,
        is_key: bool,
        injection: Option<InjectionId>,
    ) -> Result<Rc<WindowInfo>, InjectionResult> {
        let now = self.now;
        let focused_window = self
            .focus
            .focused_window_token(display)
            .and_then(|t| self.windows.find_window_by_token(t, Some(display)));
        let focused_app = self.focused_apps.get(&display).cloned();
        if focused_window.is_none() && focused_app.is_none() {
            return Err(InjectionResult::Failed);
        }
        if let Some(w) = &focused_window {
            if self.windows.should_drop_input(w) {
                return Err(InjectionResult::Failed);
            }
        }
        if focused_window.is_none() {
            let app = focused_app.unwrap();
            match self.no_focused_timeout {
                None => {
                    // We just discovered there is no focused window: start the ANR timer.
                    self.no_focused_timeout = Some(now + app.dispatching_timeout);
                    self.awaited_app = Some(app);
                    self.awaited_display = display;
                    return Err(InjectionResult::Pending);
                }
                Some(t) if now > t => return Err(InjectionResult::Failed), // ANR already raised
                Some(_) => return Err(InjectionResult::Pending),
            }
        }
        let w = focused_window.unwrap();
        self.reset_no_focused_window_timeout();
        if verify_targeted_injection(self, Some(&w), injection).is_some() {
            return Err(InjectionResult::TargetMismatch);
        }
        if w.input_config.test(InputConfig::PAUSE_DISPATCHING) {
            return Err(InjectionResult::Pending);
        }
        if is_key && self.should_wait_to_send_key() {
            return Err(InjectionResult::Pending);
        }
        Ok(w)
    }

    pub(crate) fn add_focus_monitoring_targets(&self, display: DisplayId, targets: &mut Vec<InputTarget>) {
        for (token, c) in &self.connections {
            if c.is_focus_monitor && c.monitor_display == Some(display) {
                if !c.responsive {
                    continue; // ignoring unresponsive monitor
                }
                let mut t = InputTarget::new(*token, 0);
                t.raw_transform = self.windows.display_transform(display);
                t.set_default_pointer_transform(t.raw_transform);
                targets.push(t);
            }
        }
    }

    /// `addWindowTargetLocked`: one target per connection (merged), default transform.
    pub(crate) fn add_window_target(
        &self,
        window: &Rc<WindowInfo>,
        mode: DispatchMode,
        flags: u32,
        first_down: Option<Nsecs>,
        targets: &mut Vec<InputTarget>,
    ) {
        let Some(token) = window.token else { return };
        if targets.iter().any(|t| t.connection == token) {
            return;
        }
        if !self.connections.contains_key(&token) {
            return; // no input channel
        }
        let mut t = InputTarget::new(token, flags);
        t.window = Some(window.clone());
        t.dispatch_mode = mode;
        t.global_scale_factor = window.global_scale_factor;
        t.raw_transform = self.windows.display_transform(window.display_id);
        t.first_down_time_in_target = first_down;
        targets.push(t);
    }

    // ------------------------------------------------------------------ motion

    pub(crate) fn dispatch_motion(&mut self, entry: &mut MotionEntry, drop: &mut DropReason) -> bool {
        entry.dispatch_in_progress = true;
        if *drop != DropReason::NotDropped {
            let r = if *drop == DropReason::Policy { InjectionResult::Succeeded } else { InjectionResult::Failed };
            self.set_injection_result(entry.injection, r);
            return true;
        }
        let is_pointer = is_from_source(entry.ev.source, AINPUT_SOURCE_CLASS_POINTER);
        let mut targets: Vec<InputTarget> = Vec::new();
        let result: InjectionResult;
        if is_pointer {
            match self.find_touched_window_targets(entry) {
                Ok(t) => {
                    targets = t;
                    result = InjectionResult::Succeeded;
                }
                Err(r) => result = r,
            }
        } else {
            let display = if entry.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { entry.ev.display_id };
            match self.find_focused_window_target(display, false, entry.injection) {
                Ok(w) => {
                    self.add_window_target(&w, DispatchMode::AsIs, tf::FOREGROUND, Some(entry.ev.down_time), &mut targets);
                    result = InjectionResult::Succeeded;
                }
                Err(r) => result = r,
            }
        }
        if result == InjectionResult::Pending {
            return false;
        }
        self.set_injection_result(entry.injection, result);
        if result == InjectionResult::TargetMismatch {
            return true;
        }
        if result != InjectionResult::Succeeded {
            let mode = if is_pointer { CancelMode::PointerEvents } else { CancelMode::NonPointerEvents };
            let mut o = CancelationOptions::new(mode, "input event injection failed");
            o.display_id = Some(entry.ev.display_id);
            self.synthesize_cancelation_events_for_monitors(&o);
            return true;
        }
        if !is_pointer {
            let display = if entry.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { entry.ev.display_id };
            self.add_focus_monitoring_targets(display, &mut targets);
        }
        self.dispatch_event(&EventEntry::Motion(entry.clone()), targets);
        true
    }

    /// Create (or extend) the pointer target for `window` (`addPointerWindowTarget`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_pointer_window_target(
        &self,
        window: &Rc<WindowInfo>,
        mode: DispatchMode,
        flags: u32,
        ids: PointerIds,
        first_down: Option<Nsecs>,
        targets: &mut Vec<InputTarget>,
    ) {
        assert!(ids.any(), "No pointers specified for {}", window.name);
        let Some(token) = window.token else { return };
        let mut idx = targets.iter().position(|t| t.connection == token);
        // A target made for HOVER_EXIT / OUTSIDE cannot also carry other modes
        // (simultaneous_outside_and_hover_fix): make a new one.
        if let Some(i) = idx {
            if matches!(targets[i].dispatch_mode, DispatchMode::HoverExit | DispatchMode::Outside) {
                idx = None;
            }
        }
        let i = match idx {
            Some(i) => i,
            None => {
                if !self.connections.contains_key(&token) {
                    return; // no input channel
                }
                let mut t = InputTarget::new(token, flags);
                t.window = Some(window.clone());
                t.dispatch_mode = mode;
                t.global_scale_factor = window.global_scale_factor;
                t.raw_transform = self.windows.display_transform(window.display_id);
                t.first_down_time_in_target = first_down;
                targets.push(t);
                targets.len() - 1
            }
        };
        let ok = targets[i].add_pointers(ids, window.transform);
        debug_assert!(ok, "pointer ids overlap in target for {}", window.name);
    }

    pub(crate) fn get_target_flags(&self, w: &WindowInfo, x: f32, y: f32, is_split: bool) -> u32 {
        let mut f = 0;
        if can_receive_foreground_touches(w) {
            f |= tf::FOREGROUND;
        }
        if is_split {
            f |= tf::SPLIT;
        }
        if self.windows.is_window_obscured_at_point(w, x, y) {
            f |= tf::WINDOW_IS_OBSCURED;
        } else if self.windows.is_window_obscured(w) {
            f |= tf::WINDOW_IS_PARTIALLY_OBSCURED;
        }
        f
    }

    /// `canWindowReceiveMotion`
    pub(crate) fn can_window_receive_motion(&self, w: &WindowInfo, e: &MotionEntry) -> bool {
        if w.touch_occlusion_mode == TouchOcclusionMode::UseOpacity && w.alpha < 0.5 {
            return false;
        }
        if verify_targeted_injection(self, Some(w), e.injection).is_some() {
            return false;
        }
        if w.input_config.test(InputConfig::PAUSE_DISPATCHING) || w.input_config.test(InputConfig::NO_INPUT_CHANNEL) {
            return false;
        }
        let Some(conn) = w.token.and_then(|t| self.connections.get(&t)) else { return false };
        if !conn.responsive {
            return false;
        }
        let (x, y) = resolve_touched_position(&e.ev);
        let occ = self.windows.compute_touch_occlusion_info(w, x, y);
        if !self.windows.is_touch_trusted(&occ) {
            return false; // untrusted touch due to occlusion
        }
        if self.windows.should_drop_input(w) {
            return false;
        }
        true
    }

    /// `findOutsideTargets`: WATCH_OUTSIDE_TOUCH windows above the touched window.
    pub(crate) fn find_outside_targets(
        &self,
        display: DisplayId,
        touched: &Option<Rc<WindowInfo>>,
        pointer_id: i32,
    ) -> Vec<InputTarget> {
        let mut out = Vec::new();
        let Some(touched) = touched else { return out };
        for w in self.windows.windows_for_display(display) {
            if w.id == touched.id {
                return out;
            }
            if w.input_config.test(InputConfig::WATCH_OUTSIDE_TOUCH) {
                self.add_pointer_window_target(w, DispatchMode::Outside, 0, PointerIds::of(pointer_id), None, &mut out);
            }
        }
        out
    }

    /// The hover enter/exit/move targets (`getHoveringWindowsLocked`).
    pub(crate) fn get_hovering_windows(
        &self,
        old: Option<&TouchState>,
        new: &TouchState,
        e: &MotionEvent,
    ) -> Vec<(Rc<WindowInfo>, DispatchMode, u32)> {
        let masked = action_masked(e.action);
        let mut out = Vec::new();
        if masked == AMOTION_EVENT_ACTION_SCROLL {
            return out;
        }
        let pointer = e.pointers[0];
        let old_windows: Vec<i32> = old.map(|s| s.windows_with_hovering_pointer(e.device_id, pointer.id)).unwrap_or_default();
        let new_windows: Vec<i32> = new.windows_with_hovering_pointer(e.device_id, pointer.id);
        for id in &old_windows {
            if !new_windows.contains(id) {
                if let Some(w) = self.windows.find_window_by_id(*id) {
                    out.push((w, DispatchMode::HoverExit, 0));
                }
            }
        }
        for id in &new_windows {
            let Some(w) = self.windows.find_window_by_id(*id) else { continue };
            let mode = if !old_windows.contains(id) { DispatchMode::HoverEnter } else { DispatchMode::AsIs };
            let mut flags = 0;
            if can_receive_foreground_touches(&w) {
                flags |= tf::FOREGROUND;
            }
            out.push((w, mode, flags));
        }
        out
    }

    /// `DispatcherTouchState::findTouchedWindowTargets`: the heart of touch routing.
    ///
    /// Not implemented relative to the C++ (see docs "Deliberately different"): slippery windows,
    /// wallpaper duplication, drag-and-drop, touchpad navigation gestures, stylus-blocks-touch,
    /// display topology.
    pub(crate) fn find_touched_window_targets(&mut self, entry: &MotionEntry) -> Result<Vec<InputTarget>, InjectionResult> {
        let e = &entry.ev;
        let display = e.display_id;
        let action = e.action;
        let masked = action_masked(action);
        let device = e.device_id;

        let old_state: Option<TouchState> = self.touch_states.get(&display).cloned();
        let mut temp = old_state.clone().unwrap_or_default();
        let is_split = should_split_touch(e.source);
        let is_hover = matches!(
            masked,
            AMOTION_EVENT_ACTION_HOVER_MOVE | AMOTION_EVENT_ACTION_HOVER_ENTER | AMOTION_EVENT_ACTION_HOVER_EXIT
        );
        // A DOWN can be generated from POINTER_DOWN if the initial pointers hit no window.
        let was_down = old_state.as_ref().is_some_and(|s| s.is_down(device));
        let is_down = masked == AMOTION_EVENT_ACTION_DOWN || (masked == AMOTION_EVENT_ACTION_POINTER_DOWN && !was_down);
        let new_gesture = is_down
            || masked == AMOTION_EVENT_ACTION_SCROLL
            || masked == AMOTION_EVENT_ACTION_HOVER_ENTER
            || masked == AMOTION_EVENT_ACTION_HOVER_MOVE;

        if is_down && temp.has_hovering_pointers(device) {
            // compatibility: ACTION_DOWN causes HOVER_EXIT
            temp.clear_hovering_pointers(device);
        }
        if is_hover {
            if was_down {
                return Err(InjectionResult::Failed); // hover while the device is down
            }
            temp.clear_hovering_pointers(device);
        }

        let mut targets: Vec<InputTarget> = Vec::new();
        if new_gesture || (is_split && masked == AMOTION_EVENT_ACTION_POINTER_DOWN) {
            // Case 1: a new splittable pointer goes down, or we need a target for hover/scroll.
            let (x, y) = resolve_touched_position(e);
            let pointer_index = action_index(action).min(e.pointers.len() - 1);
            let pointer = e.pointers[pointer_index];
            let is_stylus = is_pointer_from_stylus(e, pointer_index);
            let mut new_touched = self.windows.find_touched_window_at(display, x, y, is_stylus, None);
            if is_down {
                targets.extend(self.find_outside_targets(display, &new_touched, pointer.id));
            }
            if verify_targeted_injection(self, new_touched.as_deref(), entry.injection).is_some() {
                return Err(InjectionResult::TargetMismatch);
            }
            if let Some(nt) = &new_touched {
                if masked == AMOTION_EVENT_ACTION_POINTER_DOWN {
                    // redirect if this window previously transferred the gesture
                    let fwd = temp
                        .windows
                        .iter()
                        .find(|tw| {
                            tw.forwarding_window_token == nt.token && nt.token.is_some() && tw.has_touching_pointers_for(device)
                        })
                        .map(|tw| tw.window_id);
                    if let Some(id) = fwd {
                        if let Some(w) = self.windows.find_window_by_id(id) {
                            new_touched = Some(w);
                        }
                    }
                }
            }
            let mut new_windows = self.windows.find_touched_spy_windows_at(display, x, y, is_stylus);
            if let Some(nt) = &new_touched {
                new_windows.insert(0, nt.clone());
            }
            if new_windows.is_empty() {
                return Err(InjectionResult::Failed); // no touchable window at this point
            }
            for w in &new_windows {
                if !self.can_window_receive_motion(w, entry) {
                    continue;
                }
                if is_hover {
                    temp.add_hovering_pointer_to_window(w.id, w.token, device, pointer, x, y);
                }
                let flags = self.get_target_flags(w, x, y, is_split);
                if !is_hover {
                    let is_down_or_pd = masked == AMOTION_EVENT_ACTION_DOWN || masked == AMOTION_EVENT_ACTION_POINTER_DOWN;
                    temp.add_or_update_window(
                        w.id,
                        w.token,
                        DispatchMode::AsIs,
                        flags,
                        device,
                        &[pointer],
                        if is_down_or_pd { Some(e.event_time) } else { None },
                        None,
                    );
                }
            }
            // A window already pilfering pointers takes this new one too.
            for tw in &mut temp.windows {
                if tw.has_touching_pointer(device, pointer.id) && tw.has_pilfering_pointers(device) {
                    tw.add_pilfering_pointer(device, pointer.id);
                }
            }
            temp.cancel_pointers_for_non_pilfering_windows(&self.windows);
        } else {
            // Case 2: pointer move, up, cancel or non-splittable pointer down.
            if !temp.is_down(device) && masked != AMOTION_EVENT_ACTION_HOVER_EXIT {
                return Err(InjectionResult::Failed); // pointer is not down (or its down was dropped)
            }
            if masked == AMOTION_EVENT_ACTION_HOVER_EXIT {
                let pid = e.pointers[0].id;
                let any = old_state.as_ref().is_some_and(|s| !s.windows_with_hovering_pointer(device, pid).is_empty());
                if !any {
                    return Err(InjectionResult::Failed); // not hovering in any window
                }
                temp.remove_hovering_pointer(device, pid);
            }
            // Non-splittable pointer down: every touched window gets the new pointer.
            if !is_split && masked == AMOTION_EVENT_ACTION_POINTER_DOWN {
                let idx = action_index(action).min(e.pointers.len() - 1);
                let p = [e.pointers[idx]];
                for tw in &mut temp.windows {
                    if tw.has_touching_pointers_for(device) {
                        tw.add_touching_pointers(device, &p);
                    }
                }
            }
        }

        // Hover enter/exit/move dispatch.
        {
            let hovering = self.get_hovering_windows(old_state.as_ref(), &temp, e);
            let ids = PointerIds::of(e.pointers[0].id);
            for (w, mode, flags) in hovering.iter() {
                let down = temp.find_window(w.id).and_then(|t| t.down_time_in_target(device));
                self.add_pointer_window_target(w, *mode, *flags, ids, down, &mut targets);
            }
        }

        // Targeted injection must be valid for every touched window.
        if entry.injection.is_some() {
            for tw in &temp.windows {
                let w = self.windows.find_window_by_id(tw.window_id);
                if verify_targeted_injection(self, w.as_deref(), entry.injection).is_some() {
                    return Err(InjectionResult::TargetMismatch);
                }
            }
        }

        // ACTION_OUTSIDE watchers owned by another uid do not learn the coordinates.
        if masked == AMOTION_EVENT_ACTION_DOWN {
            if let Some(fg) = temp.first_foreground_window(device) {
                if let Some(fgw) = self.windows.find_window_by_id(fg.window_id) {
                    let fg_uid = fgw.owner_uid;
                    for t in &mut targets {
                        if t.dispatch_mode == DispatchMode::Outside {
                            let uid = t.window.as_ref().map(|w| w.owner_uid);
                            if uid != Some(fg_uid) {
                                t.flags |= tf::ZERO_COORDS;
                            }
                        }
                    }
                }
            }
        }

        // Output targets from the touch state.
        let touched: Vec<(i32, DispatchMode, u32, Vec<PointerProperties>, Option<Nsecs>)> = temp
            .windows
            .iter()
            .map(|tw| {
                (tw.window_id, tw.dispatch_mode, tw.target_flags, tw.touching_pointers(device), tw.down_time_in_target(device))
            })
            .collect();
        for (id, mode, flags, pointers, down) in touched {
            if pointers.is_empty() {
                continue;
            }
            let Some(w) = self.windows.find_window_by_id(id) else { continue };
            self.add_pointer_window_target(&w, mode, flags, PointerIds::from_props(&pointers), down, &mut targets);
        }

        // During targeted injection only owned targets may receive events.
        if entry.injection.is_some() {
            targets.retain(|t| verify_targeted_injection(self, t.window.as_deref(), entry.injection).is_none());
        }

        if targets.is_empty() {
            return Err(InjectionResult::Failed); // no targets
        }
        if targets.iter().all(|t| t.dispatch_mode == DispatchMode::Outside) {
            return Err(InjectionResult::Failed); // nobody gets the gesture itself
        }

        // Now that all targets exist, reset the touched windows' dispatch mode to AS_IS.
        for tw in &mut temp.windows {
            tw.dispatch_mode = DispatchMode::AsIs;
        }

        // Update the final bits of the touch state.
        match masked {
            AMOTION_EVENT_ACTION_UP => temp.remove_touching_pointer(device, e.pointers[0].id),
            AMOTION_EVENT_ACTION_CANCEL => temp.remove_all_pointers_for_device(device),
            AMOTION_EVENT_ACTION_POINTER_UP => {
                let idx = action_index(action).min(e.pointers.len() - 1);
                temp.remove_touching_pointer(device, e.pointers[idx].id);
            }
            _ => {}
        }

        // Save, except for SCROLL (its temporary state only counted for this one action).
        if masked != AMOTION_EVENT_ACTION_SCROLL {
            if display >= DEFAULT_DISPLAY_ID {
                temp.clear_windows_without_pointers();
                if temp.windows.is_empty() {
                    self.touch_states.remove(&display);
                } else {
                    self.touch_states.insert(display, temp);
                }
            } else {
                self.touch_states.remove(&display);
            }
        }
        Ok(targets)
    }

    // ------------------------------------------------------------------ windows, focus, pilfer

    pub(crate) fn set_input_windows_inner(&mut self, display: DisplayId, new_windows: Vec<WindowInfo>) -> Result<(), InputError> {
        // Preconditions (LOG_ALWAYS_FATAL in the C++, a rejected update here).
        let mut ids = std::collections::BTreeSet::new();
        for w in &new_windows {
            if !ids.insert(w.id) {
                return Err(InputError::InvalidWindow(format!("duplicate entry for window id {}", w.id)));
            }
            if w.is_spy() && !w.input_config.test(InputConfig::TRUSTED_OVERLAY) {
                return Err(InputError::InvalidWindow(format!("{} has feature SPY, but is not a trusted overlay", w.name)));
            }
            if w.intercepts_stylus() && !w.input_config.test(InputConfig::TRUSTED_OVERLAY) {
                return Err(InputError::InvalidWindow(format!(
                    "{} has feature INTERCEPTS_STYLUS, but is not a trusted overlay",
                    w.name
                )));
            }
            if w.input_config.test(InputConfig::DO_NOT_PILFER) && !w.input_config.test(InputConfig::TRUSTED_OVERLAY) {
                return Err(InputError::InvalidWindow(format!(
                    "{} has feature DO_NOT_PILFER, but is not a trusted overlay",
                    w.name
                )));
            }
        }
        let old: Vec<Rc<WindowInfo>> = self.windows.windows_for_display(display).to_vec();
        let removed_focused = self
            .focus
            .focused_window_token(display)
            .and_then(|t| self.windows.find_window_by_token(t, Some(display)));

        // updateWindowHandlesForDisplay
        let mut kept: Vec<Rc<WindowInfo>> = Vec::new();
        for mut w in new_windows {
            if w.input_config.test(InputConfig::NO_INPUT_CHANNEL) && w.token.is_some() {
                w.token = None; // NO_INPUT_CHANNEL windows must not have a token: cleared
            }
            let registered = w.token.is_some_and(|t| self.connections.contains_key(&t));
            if !registered {
                let no_channel = w.input_config.test(InputConfig::NO_INPUT_CHANNEL);
                let can_receive = !w.input_config.test(InputConfig::NOT_TOUCHABLE) || !w.input_config.test(InputConfig::NOT_FOCUSABLE);
                if can_receive && !no_channel {
                    continue; // no registered input channel (yet)
                }
            }
            if w.display_id != display {
                continue; // updated by the wrong display
            }
            kept.push(Rc::new(w));
        }
        self.windows.set_windows_for_display(display, kept);

        // Focus.
        let list: Vec<Rc<WindowInfo>> = self.windows.windows_for_display(display).to_vec();
        if let Some(changes) = self.focus.set_input_windows(display, &list) {
            self.on_focus_changed(changes, removed_focused);
        }

        // Touch state: cancel gestures of windows that are gone, stop hovers that no longer fit.
        let cancels = self.update_touch_state_from_window_info(display, &old);
        for (o, w) in cancels {
            self.synthesize_cancelation_events_for_window(&o, w);
        }
        Ok(())
    }

    /// `updateFromWindowInfo`: returns the cancelations to synthesize (with the window they target,
    /// which may no longer be in the store).
    pub(crate) fn update_touch_state_from_window_info(
        &mut self,
        display: DisplayId,
        old: &[Rc<WindowInfo>],
    ) -> Vec<(CancelationOptions, Option<Rc<WindowInfo>>)> {
        let mut out = Vec::new();
        let Some(mut state) = self.touch_states.remove(&display) else { return out };
        // eraseRemovedWindowsFromWindowInfo
        let mut i = 0;
        while i < state.windows.len() {
            let tw = &state.windows[i];
            if self.windows.is_window_present(tw.window_id, tw.token) {
                i += 1;
                continue;
            }
            let mut o = CancelationOptions::new(CancelMode::PointerEvents, "touched window was removed");
            o.window_id = Some(tw.window_id);
            let old_w = old.iter().find(|w| w.id == tw.window_id).cloned();
            out.push((o, old_w));
            state.windows.remove(i);
        }
        // updateHoveringStateFromWindowInfo
        let store = &self.windows;
        let mut hover_cancels: Vec<(i32, DeviceId)> = Vec::new();
        for tw in &mut state.windows {
            let Some(w) = store.find_window_by_id(tw.window_id) else { continue };
            let erased = tw.erase_hovering_pointers_if(|props, x, y| {
                let is_stylus = props.tool_type == AMOTION_EVENT_TOOL_TYPE_STYLUS;
                !store.window_accepts_touch_at(&w, w.display_id, x, y, is_stylus)
            });
            for dev in erased {
                hover_cancels.push((tw.window_id, dev));
            }
        }
        for (wid, dev) in hover_cancels {
            let mut o = CancelationOptions::new(CancelMode::HoverEvents, "WindowInfo changed");
            o.window_id = Some(wid);
            o.device_id = Some(dev);
            out.push((o, None));
        }
        state.clear_windows_without_pointers();
        if !state.windows.is_empty() {
            self.touch_states.insert(display, state);
        }
        out
    }

    /// `onFocusChangedLocked`
    pub(crate) fn on_focus_changed(&mut self, changes: focus::FocusChanges, removed_focused: Option<Rc<WindowInfo>>) {
        if let Some(old) = changes.old_focus {
            let resolved = removed_focused.or_else(|| self.windows.find_window_by_token(old, Some(changes.display_id)));
            if let Some(w) = resolved {
                let mut o = CancelationOptions::new(CancelMode::NonPointerEvents, "focus left window");
                o.window_id = Some(w.id);
                self.synthesize_cancelation_events_for_window(&o, Some(w));
            }
            self.enqueue_focus_event(old, false, &changes.reason);
        }
        if let Some(new) = changes.new_focus {
            self.reset_no_focused_window_timeout();
            self.enqueue_focus_event(new, true, &changes.reason);
        }
        if self.focused_display == changes.display_id {
            // Pointer capture must be disabled before the focus events are delivered.
            self.disable_pointer_capture_forced();
            self.push_effect(Effect::FocusChanged { old: changes.old_focus, new: changes.new_focus });
        }
    }

    /// `pilferPointersLocked`
    pub(crate) fn pilfer_pointers_inner(&mut self, token: Token) -> Result<(), InputError> {
        // Find the touch state with a window for this token.
        let mut found: Option<(DisplayId, usize)> = None;
        for (d, s) in &self.touch_states {
            if let Some(i) = s.windows.iter().position(|w| w.token == Some(token)) {
                found = Some((*d, i));
                break;
            }
        }
        let Some((display, idx)) = found else { return Err(InputError::BadValue) }; // no ongoing streams
        let mut state = self.touch_states.remove(&display).unwrap();
        let devices = state.windows[idx].touching_device_ids();
        if devices.is_empty() {
            self.touch_states.insert(display, state);
            return Err(InputError::BadValue);
        }
        let mut cancels: Vec<(CancelationOptions, Option<Rc<WindowInfo>>)> = Vec::new();
        for dev in devices {
            // removing other windows from the state moves indexes: look the window up again
            let Some(idx) = state.windows.iter().position(|w| w.token == Some(token)) else { break };
            let pointers = state.windows[idx].touching_pointers(dev);
            let ids = PointerIds::from_props(&pointers);
            for w in &state.windows {
                if w.token == Some(token) {
                    continue; // not from the pilfering window
                }
                if self
                    .windows
                    .find_window_by_id(w.window_id)
                    .is_some_and(|i| i.input_config.test(InputConfig::DO_NOT_PILFER))
                {
                    continue;
                }
                let mut o = CancelationOptions::new(CancelMode::PointerEvents, "input channel stole pointer stream");
                o.window_id = Some(w.window_id);
                o.device_id = Some(dev);
                o.display_id = Some(display);
                o.pointer_ids = Some(ids);
                cancels.push((o, None));
            }
            state.windows[idx].add_pilfering_pointers(dev, ids);
            state.cancel_pointers_for_pilfering_request(dev, ids, token, &self.windows);
        }
        self.touch_states.insert(display, state);
        for (o, w) in cancels {
            self.synthesize_cancelation_events_for_window(&o, w);
        }
        Ok(())
    }

    // ------------------------------------------------------------------ user activity

    pub(crate) fn poke_user_activity(&mut self, e: &EventEntry) {
        let (event_type, event_time, display) = match e {
            EventEntry::Key(k) => (USER_ACTIVITY_EVENT_BUTTON, k.ev.event_time, self.target_display_for_key(k)),
            EventEntry::Motion(m) => {
                let touch = is_from_source(m.ev.source, AINPUT_SOURCE_CLASS_POINTER)
                    && matches!(
                        action_masked(m.ev.action),
                        AMOTION_EVENT_ACTION_DOWN
                            | AMOTION_EVENT_ACTION_MOVE
                            | AMOTION_EVENT_ACTION_UP
                            | AMOTION_EVENT_ACTION_POINTER_DOWN
                            | AMOTION_EVENT_ACTION_POINTER_UP
                            | AMOTION_EVENT_ACTION_CANCEL
                            | AMOTION_EVENT_ACTION_OUTSIDE
                    );
                let d = if m.ev.display_id == INVALID_DISPLAY_ID { self.focused_display } else { m.ev.display_id };
                (if touch { USER_ACTIVITY_EVENT_TOUCH } else { USER_ACTIVITY_EVENT_OTHER }, m.ev.event_time, d)
            }
            _ => return,
        };
        let last = self.last_user_activity.get(&event_type).copied().unwrap_or(i64::MIN / 2);
        if event_time - last < self.config.min_time_between_user_activity_pokes {
            return;
        }
        let focused = self
            .focus
            .focused_window_token(display)
            .and_then(|t| self.windows.find_window_by_token(t, Some(display)));
        let disabled = focused.is_some_and(|w| w.input_config.test(InputConfig::DISABLE_USER_ACTIVITY));
        match e {
            EventEntry::Motion(m) => {
                if m.ev.action == AMOTION_EVENT_ACTION_CANCEL || disabled {
                    return;
                }
            }
            EventEntry::Key(k) => {
                if k.ev.flags & AKEY_EVENT_FLAG_CANCELED != 0 {
                    return;
                }
                if disabled && k.intercept != InterceptKeyResult::Skip {
                    return;
                }
            }
            _ => {}
        }
        self.last_user_activity.insert(event_type, event_time);
        self.push_effect(Effect::PokeUserActivity { event_time, event_type, display });
    }
}
