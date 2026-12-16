//! Per-connection record of the key/motion streams that were published, so the dispatcher can
//! tell whether an outgoing event is consistent and synthesize cancelations when a stream is cut
//! (services/inputflinger/dispatcher/InputState.cpp). Release: `enable_multi_device_same_window_stream`
//! is OFF (aconfig default), i.e. one active device per window.

use std::collections::BTreeMap;

use super::entry::*;
use crate::consts::*;
use crate::event::*;

/// `CancelationOptions::Mode`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelMode {
    AllEvents,
    PointerEvents,
    NonPointerEvents,
    FallbackEvents,
    HoverEvents,
}

/// What to cancel and why (`CancelationOptions`).
#[derive(Clone, Debug)]
pub struct CancelationOptions {
    pub mode: CancelMode,
    pub reason: String,
    /// target window (`windowHandle`), by window id
    pub window_id: Option<i32>,
    pub key_code: Option<i32>,
    pub device_id: Option<DeviceId>,
    pub display_id: Option<DisplayId>,
    pub pointer_ids: Option<PointerIds>,
}

impl CancelationOptions {
    pub fn new(mode: CancelMode, reason: &str) -> CancelationOptions {
        CancelationOptions {
            mode,
            reason: reason.to_string(),
            window_id: None,
            key_code: None,
            device_id: None,
            display_id: None,
            pointer_ids: None,
        }
    }
}

#[derive(Clone, Debug)]
struct KeyMemento {
    device_id: DeviceId,
    source: u32,
    display_id: DisplayId,
    key_code: i32,
    scan_code: i32,
    meta_state: i32,
    flags: i32,
    down_time: Nsecs,
    policy_flags: u32,
}

#[derive(Clone, Debug)]
struct MotionMemento {
    device_id: DeviceId,
    source: u32,
    display_id: DisplayId,
    flags: i32,
    x_precision: f32,
    y_precision: f32,
    x_cursor: f32,
    y_cursor: f32,
    down_time: Nsecs,
    props: Vec<PointerProperties>,
    coords: Vec<PointerCoords>,
    /// index of the first pointer the target does not know yet (-1 = none)
    first_new_pointer_idx: i32,
    hovering: bool,
    policy_flags: u32,
}

impl MotionMemento {
    fn set_pointers(&mut self, e: &MotionEvent) {
        self.props.clear();
        self.coords.clear();
        for i in 0..e.pointers.len() {
            if action_masked(e.action) == AMOTION_EVENT_ACTION_POINTER_UP && i == action_index(e.action) {
                // the departing pointer is not recorded
                continue;
            }
            self.props.push(e.pointers[i]);
            self.coords.push(e.coords[i]);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct InputState {
    key_mementos: Vec<KeyMemento>,
    motion_mementos: Vec<MotionMemento>,
    fallback_keys: BTreeMap<i32, i32>,
}

impl InputState {
    pub fn new() -> InputState {
        InputState::default()
    }

    pub fn is_empty(&self) -> bool {
        self.key_mementos.is_empty() && self.motion_mementos.is_empty()
    }
    /// Number of tracked (still open) motion streams, for tests/invariants.
    pub fn motion_stream_count(&self) -> usize {
        self.motion_mementos.len()
    }
    pub fn key_count(&self) -> usize {
        self.key_mementos.len()
    }

    pub fn is_hovering(&self, device: DeviceId, source: u32, display: DisplayId) -> bool {
        self.motion_mementos
            .iter()
            .any(|m| m.device_id == device && m.source == source && m.display_id == display && m.hovering)
    }

    fn find_key(&self, e: &KeyEvent) -> Option<usize> {
        self.key_mementos.iter().position(|m| {
            m.device_id == e.device_id
                && m.source == e.source
                && m.display_id == e.display_id
                && m.key_code == e.key_code
                && m.scan_code == e.scan_code
        })
    }

    fn find_motion(&self, e: &MotionEvent, hovering: bool) -> Option<usize> {
        self.motion_mementos.iter().position(|m| {
            m.device_id == e.device_id && m.source == e.source && m.hovering == hovering && m.display_id == e.display_id
        })
    }

    /// `trackKey`: true if the event should be delivered. An UP without a DOWN is still delivered
    /// (popup windows opened while a key is held), see the FIXME in InputState.cpp.
    pub fn track_key(&mut self, e: &KeyEntry, flags: i32) -> bool {
        match e.ev.action {
            AKEY_EVENT_ACTION_UP => {
                if e.ev.flags & AKEY_EVENT_FLAG_FALLBACK != 0 {
                    let kc = e.ev.key_code;
                    self.fallback_keys.retain(|_, v| *v != kc);
                }
                if let Some(i) = self.find_key(&e.ev) {
                    self.key_mementos.remove(i);
                }
                true
            }
            AKEY_EVENT_ACTION_DOWN => {
                if let Some(i) = self.find_key(&e.ev) {
                    self.key_mementos.remove(i);
                }
                self.key_mementos.push(KeyMemento {
                    device_id: e.ev.device_id,
                    source: e.ev.source,
                    display_id: e.ev.display_id,
                    key_code: e.ev.key_code,
                    scan_code: e.ev.scan_code,
                    meta_state: e.ev.meta_state,
                    flags,
                    down_time: e.ev.down_time,
                    policy_flags: e.policy_flags,
                });
                true
            }
            _ => true,
        }
    }

    fn add_motion_memento(&mut self, e: &MotionEntry, flags: i32, hovering: bool) {
        let mut m = MotionMemento {
            device_id: e.ev.device_id,
            source: e.ev.source,
            display_id: e.ev.display_id,
            flags,
            x_precision: e.ev.x_precision,
            y_precision: e.ev.y_precision,
            x_cursor: e.ev.x_cursor_position,
            y_cursor: e.ev.y_cursor_position,
            down_time: e.ev.down_time,
            props: vec![],
            coords: vec![],
            first_new_pointer_idx: -1,
            hovering,
            policy_flags: e.policy_flags,
        };
        m.set_pointers(&e.ev);
        self.motion_mementos.push(m);
    }

    /// `trackMotion`: true if the event is consistent with what was published before.
    pub fn track_motion(&mut self, e: &MotionEntry, flags: i32) -> bool {
        if !is_pointer_source(e.ev.source) {
            // focus-dispatched event; its state is not tracked
            return true;
        }
        // enable_multi_device_same_window_stream off: a stylus stream blocks other devices.
        if let Some(last) = self.motion_mementos.last() {
            if super::entry::is_stylus_event(last.source, &last.props)
                && !super::entry::is_stylus_event(e.ev.source, &e.ev.pointers)
            {
                return false;
            }
        }
        let masked = action_masked(e.ev.action);
        match masked {
            AMOTION_EVENT_ACTION_UP | AMOTION_EVENT_ACTION_CANCEL => {
                if let Some(i) = self.find_motion(&e.ev, false) {
                    self.motion_mementos.remove(i);
                    true
                } else {
                    false
                }
            }
            AMOTION_EVENT_ACTION_DOWN => {
                if let Some(i) = self.find_motion(&e.ev, false) {
                    self.motion_mementos.remove(i);
                }
                self.add_motion_memento(e, flags, false);
                true
            }
            AMOTION_EVENT_ACTION_POINTER_UP | AMOTION_EVENT_ACTION_POINTER_DOWN | AMOTION_EVENT_ACTION_MOVE => {
                if e.ev.source & AINPUT_SOURCE_CLASS_NAVIGATION != 0 {
                    return true;
                }
                let idx = self.find_motion(&e.ev, false);
                if e.ev.source & AINPUT_SOURCE_CLASS_JOYSTICK != 0 {
                    if let Some(i) = idx {
                        if e.ev.coords[0].is_empty() {
                            self.motion_mementos.remove(i);
                        } else {
                            self.motion_mementos[i].set_pointers(&e.ev);
                        }
                    } else if !e.ev.coords[0].is_empty() {
                        self.add_motion_memento(e, flags, false);
                    }
                    return true;
                }
                if let Some(i) = idx {
                    if self.motion_mementos[i].first_new_pointer_idx < 0 {
                        self.motion_mementos[i].set_pointers(&e.ev);
                        return true;
                    }
                }
                false
            }
            AMOTION_EVENT_ACTION_HOVER_EXIT => {
                if let Some(i) = self.find_motion(&e.ev, true) {
                    self.motion_mementos.remove(i);
                    true
                } else {
                    false
                }
            }
            AMOTION_EVENT_ACTION_HOVER_ENTER | AMOTION_EVENT_ACTION_HOVER_MOVE => {
                if let Some(i) = self.find_motion(&e.ev, true) {
                    self.motion_mementos.remove(i);
                }
                self.add_motion_memento(e, flags, true);
                true
            }
            _ => true,
        }
    }

    /// Pointers of the last event of this stream (used for synthesized HOVER_EXIT/CANCEL).
    pub fn pointers_of_last_event(
        &self,
        e: &MotionEvent,
        hovering: bool,
    ) -> Option<(Vec<PointerProperties>, Vec<PointerCoords>)> {
        let i = self.find_motion(e, hovering)?;
        Some((self.motion_mementos[i].props.clone(), self.motion_mementos[i].coords.clone()))
    }

    fn should_cancel_previous_stream(&self, e: &MotionEvent) -> bool {
        if !is_pointer_source(e.source) {
            return false;
        }
        let Some(last) = self.motion_mementos.last() else { return false };
        let masked = action_masked(e.action);
        if last.device_id == e.device_id {
            // ACTION_DOWN without HOVER_EXIT: cancel the hovering stream
            if masked == AMOTION_EVENT_ACTION_DOWN && last.hovering {
                return true;
            }
            // a source change cancels the gesture to be safe
            if e.source != last.source {
                return true;
            }
            // injection into two displays with one device id
            if e.display_id != last.display_id {
                return true;
            }
            return false;
        }
        // multi-device-same-window off: one device at a time
        if super::entry::is_stylus_event(last.source, &last.props) {
            // a stylus is active; another stylus going down takes over, otherwise keep it
            return super::entry::is_stylus_event(e.source, &e.pointers) && masked == AMOTION_EVENT_ACTION_DOWN;
        }
        masked == AMOTION_EVENT_ACTION_DOWN || masked == AMOTION_EVENT_ACTION_HOVER_ENTER
    }

    fn create_cancel_entry(m: &MotionMemento, event_time: Nsecs, ids: &mut IdGen) -> MotionEntry {
        let action = if m.hovering { AMOTION_EVENT_ACTION_HOVER_EXIT } else { AMOTION_EVENT_ACTION_CANCEL };
        let mut flags = m.flags;
        if action == AMOTION_EVENT_ACTION_CANCEL {
            flags |= AMOTION_EVENT_FLAG_CANCELED;
        }
        MotionEntry {
            ev: MotionEvent {
                id: ids.next_id(),
                device_id: m.device_id,
                source: m.source,
                display_id: m.display_id,
                action,
                action_button: 0,
                flags,
                meta_state: AMETA_NONE,
                button_state: 0,
                classification: AMOTION_EVENT_CLASSIFICATION_NONE,
                edge_flags: 0,
                x_precision: m.x_precision,
                y_precision: m.y_precision,
                x_cursor_position: m.x_cursor,
                y_cursor_position: m.y_cursor,
                down_time: m.down_time,
                event_time,
                pointers: m.props.clone(),
                coords: m.coords.clone(),
                transform: Default::default(),
                raw_transform: Default::default(),
                hmac: [0; 32],
            },
            policy_flags: m.policy_flags,
            injection: None,
            dispatch_in_progress: false,
        }
    }

    /// `cancelConflictingInputStream`: if `e` starts a stream from a new device, cancel the old
    /// device's stream first.
    pub fn cancel_conflicting_input_stream(&mut self, e: &MotionEntry, ids: &mut IdGen) -> Option<MotionEntry> {
        if !self.should_cancel_previous_stream(&e.ev) {
            return None;
        }
        let m = self.motion_mementos.last().unwrap().clone();
        let cancel = Self::create_cancel_entry(&m, e.ev.event_time, ids);
        let ok = self.track_motion(&cancel, cancel.ev.flags);
        debug_assert!(ok, "generated inconsistent cancel event");
        Some(cancel)
    }

    fn should_cancel_key(m: &KeyMemento, o: &CancelationOptions) -> bool {
        if o.key_code.is_some_and(|k| m.key_code != k) {
            return false;
        }
        if o.device_id.is_some_and(|d| m.device_id != d) {
            return false;
        }
        if o.display_id.is_some_and(|d| m.display_id != d) {
            return false;
        }
        match o.mode {
            CancelMode::AllEvents | CancelMode::NonPointerEvents => true,
            CancelMode::FallbackEvents => m.flags & AKEY_EVENT_FLAG_FALLBACK != 0,
            _ => false,
        }
    }

    fn should_cancel_motion(m: &MotionMemento, o: &CancelationOptions) -> bool {
        if o.device_id.is_some_and(|d| m.device_id != d) {
            return false;
        }
        if o.display_id.is_some_and(|d| m.display_id != d) {
            return false;
        }
        match o.mode {
            CancelMode::AllEvents => true,
            CancelMode::PointerEvents => m.source & AINPUT_SOURCE_CLASS_POINTER != 0,
            CancelMode::NonPointerEvents => m.source & AINPUT_SOURCE_CLASS_POINTER == 0,
            CancelMode::HoverEvents => m.hovering,
            CancelMode::FallbackEvents => false,
        }
    }

    /// `synthesizeCancelationEvents`: KEY_UP|CANCELED for open keys, CANCEL (or HOVER_EXIT, or a
    /// per-pointer POINTER_UP|CANCELED sequence) for open motion streams. The mementos are NOT
    /// removed here; tracking the synthesized events through `track_*` removes them.
    pub fn synthesize_cancelation_events(
        &mut self,
        now: Nsecs,
        o: &CancelationOptions,
        ids: &mut IdGen,
    ) -> Vec<EventEntry> {
        let mut out = Vec::new();
        for m in &self.key_mementos {
            if Self::should_cancel_key(m, o) {
                out.push(EventEntry::Key(KeyEntry {
                    ev: KeyEvent {
                        id: ids.next_id(),
                        device_id: m.device_id,
                        source: m.source,
                        display_id: m.display_id,
                        action: AKEY_EVENT_ACTION_UP,
                        flags: m.flags | AKEY_EVENT_FLAG_CANCELED,
                        key_code: m.key_code,
                        scan_code: m.scan_code,
                        meta_state: m.meta_state,
                        repeat_count: 0,
                        down_time: m.down_time,
                        event_time: now,
                    },
                    policy_flags: m.policy_flags,
                    injection: None,
                    dispatch_in_progress: false,
                    synthetic_repeat: false,
                    intercept: InterceptKeyResult::Continue,
                    intercept_wakeup_time: 0,
                }));
            }
        }
        for m in &self.motion_mementos {
            if Self::should_cancel_motion(m, o) {
                match o.pointer_ids {
                    None => out.push(EventEntry::Motion(Self::create_cancel_entry(m, now, ids))),
                    Some(pids) => {
                        for e in Self::cancel_for_pointers(m, pids, now, ids) {
                            out.push(EventEntry::Motion(e));
                        }
                    }
                }
            }
        }
        out
    }

    fn cancel_for_pointers(m: &MotionMemento, pids: PointerIds, now: Nsecs, ids: &mut IdGen) -> Vec<MotionEntry> {
        let mut canceled: Vec<usize> = Vec::new();
        for (i, p) in m.props.iter().enumerate() {
            if pids.test(p.id) {
                canceled.push(i);
            }
        }
        if canceled.len() == m.props.len() {
            return vec![Self::create_cancel_entry(m, now, ids)];
        }
        // Not all pointers: POINTER_UP|CANCELED for each, highest index first, shrinking the
        // pointer arrays as pointers are canceled.
        canceled.sort_unstable_by(|a, b| b.cmp(a));
        let mut props = m.props.clone();
        let mut coords = m.coords.clone();
        let mut out = Vec::new();
        for idx in canceled {
            if props.len() <= 1 {
                break;
            }
            let action = make_pointer_action(AMOTION_EVENT_ACTION_POINTER_UP, idx);
            let mut e = Self::create_cancel_entry(m, now, ids);
            e.ev.action = action;
            e.ev.flags = m.flags | AMOTION_EVENT_FLAG_CANCELED;
            e.ev.pointers = props.clone();
            e.ev.coords = coords.clone();
            out.push(e);
            props.remove(idx);
            coords.remove(idx);
        }
        out
    }

    /// `synthesizePointerDownEvents`: DOWN/POINTER_DOWN for pointers the target does not know yet
    /// (after a touch transfer). Provided for completeness / tests.
    pub fn synthesize_pointer_down_events(&mut self, now: Nsecs, ids: &mut IdGen) -> Vec<MotionEntry> {
        let mut out = Vec::new();
        for m in &mut self.motion_mementos {
            if !is_pointer_source(m.source) || m.first_new_pointer_idx < 0 {
                continue;
            }
            let first_new = m.first_new_pointer_idx as usize;
            let mut props: Vec<PointerProperties> = m.props[..first_new].to_vec();
            let mut coords: Vec<PointerCoords> = m.coords[..first_new].to_vec();
            for i in first_new..m.props.len() {
                props.push(m.props[i]);
                coords.push(m.coords[i]);
                let action = if props.len() <= 1 {
                    AMOTION_EVENT_ACTION_DOWN
                } else {
                    make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, i)
                };
                let mut e = Self::create_cancel_entry(m, now, ids);
                e.ev.action = action;
                e.ev.flags = m.flags;
                e.ev.pointers = props.clone();
                e.ev.coords = coords.clone();
                out.push(e);
            }
            m.first_new_pointer_idx = -1;
        }
        out
    }

    pub fn clear(&mut self) {
        self.key_mementos.clear();
        self.motion_mementos.clear();
        self.fallback_keys.clear();
    }

    pub fn fallback_key(&self, original: i32) -> Option<i32> {
        self.fallback_keys.get(&original).copied()
    }
    pub fn set_fallback_key(&mut self, original: i32, fallback: i32) {
        self.fallback_keys.insert(original, fallback);
    }
    pub fn remove_fallback_key(&mut self, original: i32) {
        self.fallback_keys.remove(&original);
    }
}
