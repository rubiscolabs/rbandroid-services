//! Event injection (`InputDispatcher::injectInputEvent`, `setInjectionResult`,
//! `InjectionState.cpp`): events from other processes (`IInputManager.injectInputEvent`, the
//! shell's own synthetic events, accessibility) enter the same queue as hardware events, flagged
//! `POLICY_FLAG_INJECTED`, and the injector learns the outcome.
//!
//! (`event_time == 0` / `down_time == 0` in an injected event mean "now".)
//!
//! Because the core has no threads, a synchronous inject cannot block: `inject` returns a ticket;
//! if the result is not known yet it arrives later as `Effect::InjectionResult` (the adapter
//! parks the binder call until then; `InputManagerService` uses a 30 s timeout).

use super::entry::*;
use super::route::validate_motion_event;
use super::*;
use crate::conn::Connection;
use crate::geom::Transform;

/// `os::InputEventInjectionResult` (+ `PermissionDenied`, which the dispatcher never produces:
/// permission is checked by the adapter, mapping to a `SecurityException`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectionResult {
    Pending,
    Succeeded,
    /// targeted injection reached a window of another uid
    TargetMismatch,
    Failed,
    TimedOut,
    PermissionDenied,
}

/// `os::InputEventInjectionSync`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectionSync {
    /// return immediately (the result is `Succeeded` if the event was queued)
    None,
    /// wait until the dispatcher decided what to do with the event
    WaitForResult,
    /// wait until the app finished (or the timeout)
    WaitForFinished,
}

/// The event handed to `inject`.
#[derive(Clone, Debug)]
pub enum InjectEvent {
    Key(KeyEvent),
    /// `MotionEvent::transform` is the transform of the injector's coordinate space to the
    /// *logical display* (identity for the usual case).
    Motion(MotionEvent),
}

/// Returned by `Dispatcher::inject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectionTicket {
    pub id: InjectionId,
    /// `Some` when the call is already answered (invalid event, asynchronous mode); otherwise the
    /// result arrives as `Effect::InjectionResult { id, .. }`.
    pub result: Option<InjectionResult>,
}

#[derive(Debug)]
pub(crate) struct InjectionState {
    pub target_uid: Option<i32>,
    pub sync: InjectionSync,
    pub result: InjectionResult,
    pub pending_foreground: u32,
    pub deadline: Nsecs,
    pub reported: bool,
}

impl<C: Connection> Dispatcher<C> {
    /// `injectInputEvent`.
    ///
    /// * `target_uid`: if set, the event may only be delivered to windows of that uid
    ///   (`TARGET_MISMATCH` otherwise).
    /// * `policy_flags`: e.g. `POLICY_FLAG_FILTERED` / `POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY`;
    ///   `INJECTED | TRUSTED` are added. Without `FILTERED` the device id is forced to
    ///   `VIRTUAL_KEYBOARD_ID`.
    pub fn inject(
        &mut self,
        now: Nsecs,
        event: InjectEvent,
        target_uid: Option<i32>,
        sync: InjectionSync,
        timeout: Nsecs,
        mut policy_flags: u32,
    ) -> InjectionTicket {
        self.now = now;
        let id = self.next_injection;
        self.next_injection += 1;
        let fail = |id| InjectionTicket { id, result: Some(InjectionResult::Failed) };

        policy_flags |= POLICY_FLAG_INJECTED | POLICY_FLAG_TRUSTED;
        let is_async = sync == InjectionSync::None;
        let state = InjectionState {
            target_uid,
            sync,
            result: InjectionResult::Pending,
            pending_foreground: 0,
            deadline: now.saturating_add(timeout),
            reported: is_async,
        };

        match event {
            InjectEvent::Key(k) => {
                if k.action != AKEY_EVENT_ACTION_DOWN && k.action != AKEY_EVENT_ACTION_UP {
                    return fail(id);
                }
                let resolved_device =
                    if policy_flags & POLICY_FLAG_FILTERED != 0 { k.device_id } else { VIRTUAL_KEYBOARD_ID };
                let mut flags = k.flags;
                if policy_flags & POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY != 0 {
                    flags |= AKEY_EVENT_FLAG_IS_ACCESSIBILITY_EVENT;
                }
                let mut ev = k.clone();
                ev.device_id = resolved_device;
                ev.flags = flags;
                ev.repeat_count = k.repeat_count;
                if ev.event_time == 0 {
                    ev.event_time = now; // convenience: 0 means "now"
                }
                if ev.down_time == 0 {
                    ev.down_time = ev.event_time;
                }
                if flags & AKEY_EVENT_FLAG_VIRTUAL_HARD_KEY != 0 {
                    policy_flags |= POLICY_FLAG_VIRTUAL;
                }
                if policy_flags & POLICY_FLAG_FILTERED == 0 {
                    self.policy.intercept_key_before_queueing(&ev, &mut policy_flags);
                }
                if ev.id == 0 {
                    ev.id = self.ids.next_reader_id() | ID_SOURCE_OTHER;
                }
                self.injections.insert(id, state);
                self.enqueue_inbound(EventEntry::Key(KeyEntry {
                    ev,
                    policy_flags,
                    injection: Some(id),
                    dispatch_in_progress: false,
                    synthetic_repeat: false,
                    intercept: InterceptKeyResult::Unknown,
                    intercept_wakeup_time: 0,
                }));
            }
            InjectEvent::Motion(m) => {
                if m.pointers.len() != m.coords.len() || validate_motion_event(m.action, m.action_button, &m.pointers).is_err() {
                    return fail(id);
                }
                let resolved_device =
                    if policy_flags & POLICY_FLAG_FILTERED != 0 { m.device_id } else { VIRTUAL_KEYBOARD_ID };
                let is_pointer = is_from_source(m.source, AINPUT_SOURCE_CLASS_POINTER);
                let display = if is_pointer && m.display_id == INVALID_DISPLAY_ID { DEFAULT_DISPLAY_ID } else { m.display_id };
                if policy_flags & POLICY_FLAG_FILTERED == 0 {
                    self.policy.intercept_motion_before_queueing(display, m.source, m.action, m.event_time, &mut policy_flags);
                }
                let mut flags = m.flags;
                if policy_flags & POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY != 0 {
                    flags |= AMOTION_EVENT_FLAG_IS_ACCESSIBILITY_EVENT;
                }
                if policy_flags & POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY_TOOL != 0 {
                    flags |= AMOTION_EVENT_FLAG_INJECTED_FROM_ACCESSIBILITY_TOOL;
                }
                if policy_flags & POLICY_FLAG_PASS_TO_USER == 0
                    && self.has_touching_or_hovering_pointers(display, resolved_device)
                {
                    policy_flags |= POLICY_FLAG_PASS_TO_USER; // let an ongoing stroke finish
                }
                let mut ev = m.clone();
                ev.device_id = resolved_device;
                ev.display_id = display;
                ev.flags = flags;
                if ev.event_time == 0 {
                    ev.event_time = now; // convenience: 0 means "now"
                }
                if ev.down_time == 0 {
                    ev.down_time = ev.event_time;
                }
                if ev.id == 0 {
                    ev.id = self.ids.next_reader_id() | ID_SOURCE_OTHER;
                }
                // Injection works in the logical display space; the pipeline works in display
                // space: coords' = displayTransform^-1 * injectedTransform * coords.
                let to_display = self.windows.display_transform(display).inverse().mul(&m.transform);
                if to_display != Transform::IDENTITY {
                    for c in &mut ev.coords {
                        calculate_transformed_coords_in_place(c, ev.source, &to_display);
                    }
                    if !ev.x_cursor_position.is_nan() && !ev.y_cursor_position.is_nan() {
                        let (x, y) = to_display.apply(ev.x_cursor_position, ev.y_cursor_position);
                        ev.x_cursor_position = round_transformed(x);
                        ev.y_cursor_position = round_transformed(y);
                    }
                }
                ev.transform = Transform::IDENTITY;
                self.injections.insert(id, state);
                self.enqueue_inbound(EventEntry::Motion(MotionEntry {
                    ev,
                    policy_flags,
                    injection: Some(id),
                    dispatch_in_progress: false,
                }));
            }
        }
        InjectionTicket { id, result: if is_async { Some(InjectionResult::Succeeded) } else { None } }
    }

    /// `setInjectionResult`
    pub(crate) fn set_injection_result(&mut self, id: Option<InjectionId>, result: InjectionResult) {
        let Some(id) = id else { return };
        let Some(st) = self.injections.get_mut(&id) else { return };
        st.result = result;
        if st.reported {
            return;
        }
        let final_now = match st.sync {
            InjectionSync::None => false,
            InjectionSync::WaitForResult => true,
            // A success is final only once the foreground dispatches are finished.
            InjectionSync::WaitForFinished => result != InjectionResult::Succeeded,
        };
        if final_now {
            self.report_injection(id, result);
        }
    }

    pub(crate) fn report_injection(&mut self, id: InjectionId, result: InjectionResult) {
        if let Some(st) = self.injections.get_mut(&id) {
            if st.reported {
                return;
            }
            st.reported = true;
            self.push_effect(Effect::InjectionResult { id, result });
        }
    }

    /// `WAIT_FOR_FINISHED`: report a success once nothing is pending for the injected event.
    pub(crate) fn check_injection_finished(&mut self, id: InjectionId) {
        let ready = self.injections.get(&id).is_some_and(|st| {
            !st.reported
                && st.sync == InjectionSync::WaitForFinished
                && st.result == InjectionResult::Succeeded
                && st.pending_foreground == 0
        });
        if ready {
            self.report_injection(id, InjectionResult::Succeeded);
        }
    }

    pub(crate) fn injection_dispatches_finished(&mut self, id: InjectionId) {
        self.check_injection_finished(id);
    }

    /// Called when an inbound entry is fully processed: a finished injection with nothing in
    /// flight can be reported.
    pub(crate) fn injection_entry_processed(&mut self, id: InjectionId) {
        self.check_injection_finished(id);
    }

    pub(crate) fn process_injection_timeouts(&mut self) {
        let now = self.now;
        let due: Vec<InjectionId> =
            self.injections.iter().filter(|(_, s)| !s.reported && s.deadline <= now).map(|(i, _)| *i).collect();
        for id in due {
            self.report_injection(id, InjectionResult::TimedOut);
        }
        self.gc_injections();
    }

    /// Forget injection states that nothing references any more.
    pub(crate) fn gc_injections(&mut self) {
        if self.injections.is_empty() {
            return;
        }
        let mut live: std::collections::BTreeSet<InjectionId> = std::collections::BTreeSet::new();
        for e in self.inbound.iter().chain(self.pending.iter()) {
            if let Some(i) = e.injection() {
                live.insert(i);
            }
        }
        for c in self.connections.values() {
            for de in c.outbound.iter().chain(c.wait.iter()) {
                if let Some(i) = de.injection {
                    live.insert(i);
                }
            }
        }
        self.injections.retain(|id, st| !st.reported || live.contains(id));
    }
}
