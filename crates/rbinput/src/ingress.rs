//! Turning raw shell events (Wayland `wl_keyboard`/`wl_touch`/`wl_pointer`, libinput) into the
//! `NotifyKeyArgs` / `NotifyMotionArgs` the dispatcher expects: the part of `InputReader` that
//! matters here (KeyboardInputMapper meta state, MultiTouchInputMapper pointer bookkeeping,
//! CursorInputMapper button/hover/scroll sequencing).
//!
//! All of it is pure: events in, notify-args out; no clock (the caller passes event times).

use std::collections::BTreeMap;

use crate::consts::*;
use crate::event::*;

// ---- keyboard meta state (libs/input/Keyboard.cpp) -------------------------------------------

fn normalize_meta_state(old: i32) -> i32 {
    let mut m = old;
    if m & (AMETA_ALT_LEFT_ON | AMETA_ALT_RIGHT_ON) != 0 {
        m |= AMETA_ALT_ON;
    }
    if m & (AMETA_SHIFT_LEFT_ON | AMETA_SHIFT_RIGHT_ON) != 0 {
        m |= AMETA_SHIFT_ON;
    }
    if m & (AMETA_CTRL_LEFT_ON | AMETA_CTRL_RIGHT_ON) != 0 {
        m |= AMETA_CTRL_ON;
    }
    if m & (AMETA_META_LEFT_ON | AMETA_META_RIGHT_ON) != 0 {
        m |= AMETA_META_ON;
    }
    m
}

fn set_ephemeral(mask: i32, down: bool, old: i32) -> i32 {
    let m = if down {
        old | mask
    } else {
        old & !(mask | AMETA_ALT_ON | AMETA_SHIFT_ON | AMETA_CTRL_ON | AMETA_META_ON)
    };
    normalize_meta_state(m)
}

fn toggle_locked(mask: i32, down: bool, old: i32) -> i32 {
    if down { old } else { old ^ mask }
}

/// `android::updateMetaState(keyCode, down, oldMetaState)`: modifiers set while held (the generic
/// ALT/SHIFT/CTRL/META bit follows the left/right bits), lock keys toggle on release.
pub fn update_meta_state(key_code: i32, down: bool, old: i32) -> i32 {
    match key_code {
        AKEYCODE_ALT_LEFT => set_ephemeral(AMETA_ALT_LEFT_ON, down, old),
        AKEYCODE_ALT_RIGHT => set_ephemeral(AMETA_ALT_RIGHT_ON, down, old),
        AKEYCODE_SHIFT_LEFT => set_ephemeral(AMETA_SHIFT_LEFT_ON, down, old),
        AKEYCODE_SHIFT_RIGHT => set_ephemeral(AMETA_SHIFT_RIGHT_ON, down, old),
        AKEYCODE_SYM => set_ephemeral(AMETA_SYM_ON, down, old),
        AKEYCODE_FUNCTION => set_ephemeral(AMETA_FUNCTION_ON, down, old),
        AKEYCODE_CTRL_LEFT => set_ephemeral(AMETA_CTRL_LEFT_ON, down, old),
        AKEYCODE_CTRL_RIGHT => set_ephemeral(AMETA_CTRL_RIGHT_ON, down, old),
        AKEYCODE_META_LEFT => set_ephemeral(AMETA_META_LEFT_ON, down, old),
        AKEYCODE_META_RIGHT => set_ephemeral(AMETA_META_RIGHT_ON, down, old),
        AKEYCODE_CAPS_LOCK => toggle_locked(AMETA_CAPS_LOCK_ON, down, old),
        AKEYCODE_NUM_LOCK => toggle_locked(AMETA_NUM_LOCK_ON, down, old),
        AKEYCODE_SCROLL_LOCK => toggle_locked(AMETA_SCROLL_LOCK_ON, down, old),
        _ => old,
    }
}

/// `isMetaKey`
pub fn is_meta_key(key_code: i32) -> bool {
    matches!(
        key_code,
        AKEYCODE_ALT_LEFT
            | AKEYCODE_ALT_RIGHT
            | AKEYCODE_SHIFT_LEFT
            | AKEYCODE_SHIFT_RIGHT
            | AKEYCODE_SYM
            | AKEYCODE_FUNCTION
            | AKEYCODE_CTRL_LEFT
            | AKEYCODE_CTRL_RIGHT
            | AKEYCODE_META_LEFT
            | AKEYCODE_META_RIGHT
            | AKEYCODE_CAPS_LOCK
            | AKEYCODE_NUM_LOCK
            | AKEYCODE_SCROLL_LOCK
    )
}

/// One keyboard: tracks its modifier state and which keys are down (for `downTime`).
#[derive(Debug, Default)]
pub struct KeyboardState {
    pub device_id: DeviceId,
    pub display_id: DisplayId,
    meta_state: i32,
    /// scan code -> (key code, down time)
    down: BTreeMap<i32, (i32, Nsecs)>,
}

impl KeyboardState {
    pub fn new(device_id: DeviceId) -> KeyboardState {
        KeyboardState { device_id, display_id: INVALID_DISPLAY_ID, meta_state: 0, down: BTreeMap::new() }
    }
    pub fn meta_state(&self) -> i32 {
        self.meta_state
    }
    /// A key went down/up. The event carries the meta state *after* the update (a Shift DOWN
    /// already has `META_SHIFT_ON`). Repeated downs of a held key keep the original down time.
    pub fn key(&mut self, time: Nsecs, scan_code: i32, key_code: i32, down: bool) -> NotifyKeyArgs {
        self.meta_state = update_meta_state(key_code, down, self.meta_state);
        let down_time = if down {
            match self.down.get(&scan_code) {
                Some((_, t)) => *t,
                None => {
                    self.down.insert(scan_code, (key_code, time));
                    time
                }
            }
        } else {
            self.down.remove(&scan_code).map(|(_, t)| t).unwrap_or(time)
        };
        NotifyKeyArgs {
            id: 0,
            event_time: time,
            device_id: self.device_id,
            source: AINPUT_SOURCE_KEYBOARD,
            display_id: self.display_id,
            policy_flags: 0,
            action: if down { AKEY_EVENT_ACTION_DOWN } else { AKEY_EVENT_ACTION_UP },
            flags: AKEY_EVENT_FLAG_FROM_SYSTEM,
            key_code,
            scan_code,
            meta_state: self.meta_state,
            down_time,
        }
    }
    /// The keyboard went away (device removal / focus loss): release everything.
    pub fn reset(&mut self, time: Nsecs) -> Vec<NotifyKeyArgs> {
        let held: Vec<(i32, (i32, Nsecs))> = self.down.iter().map(|(s, v)| (*s, *v)).collect();
        held.into_iter().map(|(scan, (key, _))| self.key(time, scan, key, false)).collect()
    }
}

// ---- multitouch (MultiTouchInputMapper / TouchInputMapper::dispatchTouches) ------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct Contact {
    pointer_id: i32,
    x: f32,
    y: f32,
    pressure: f32,
}

/// Assembles `wl_touch`-style events (down/motion/up per slot, then a frame) into
/// DOWN / POINTER_DOWN / MOVE / POINTER_UP / UP / CANCEL motion events with stable pointer ids.
///
/// Pointer ids are the lowest free id (0..); pointers appear in an event ordered by id, like
/// InputReader. Per frame the order is: ups, then one MOVE of the continuing pointers (if any of
/// them moved), then downs.
#[derive(Debug)]
pub struct TouchAssembler {
    pub device_id: DeviceId,
    pub display_id: DisplayId,
    pub source: u32,
    pub tool_type: i32,
    /// slot -> current contact (None until the first frame after its down)
    current: BTreeMap<i32, Contact>,
    /// what the dispatcher was last told (pointer id -> contact)
    reported: BTreeMap<i32, Contact>,
    /// contacts that went down AND up since the last frame: the dispatcher still gets their DOWN, then their UP (a tap whose two ends
    /// share one frame is a tap, not nothing)
    transient: Vec<Contact>,
    down_time: Nsecs,
    canceled: bool,
}

impl TouchAssembler {
    pub fn new(device_id: DeviceId, display_id: DisplayId) -> TouchAssembler {
        TouchAssembler {
            device_id,
            display_id,
            source: AINPUT_SOURCE_TOUCHSCREEN,
            tool_type: AMOTION_EVENT_TOOL_TYPE_FINGER,
            current: BTreeMap::new(),
            reported: BTreeMap::new(),
            transient: Vec::new(),
            down_time: 0,
            canceled: false,
        }
    }

    fn lowest_free_id(&self) -> i32 {
        (0..=MAX_POINTER_ID)
            .find(|id| !self.current.values().any(|c| c.pointer_id == *id) && !self.reported.contains_key(id) && !self.transient.iter().any(|c| c.pointer_id == *id))
            .unwrap_or(MAX_POINTER_ID)
    }

    /// A finger touched down in `slot` at display coordinates (x, y).
    pub fn down(&mut self, slot: i32, x: f32, y: f32, pressure: f32) {
        if self.current.len() >= MAX_POINTERS {
            return; // more fingers than a motion event can carry
        }
        let id = self.lowest_free_id();
        self.current.insert(slot, Contact { pointer_id: id, x, y, pressure });
    }
    pub fn motion(&mut self, slot: i32, x: f32, y: f32, pressure: f32) {
        if let Some(c) = self.current.get_mut(&slot) {
            c.x = x;
            c.y = y;
            c.pressure = pressure;
        }
    }
    pub fn up(&mut self, slot: i32) {
        if let Some(c) = self.current.remove(&slot) {
            if !self.reported.contains_key(&c.pointer_id) {
                // never reported: no frame between its down and its up
                self.transient.push(c);
            }
        }
    }
    /// `wl_touch.cancel`: the compositor takes the whole gesture away.
    pub fn cancel(&mut self) {
        self.canceled = true;
        self.current.clear();
        self.transient.clear();
    }

    fn coords(c: &Contact) -> PointerCoords {
        let mut p = PointerCoords::xy(c.x, c.y);
        let _ = p.set_axis_value(AMOTION_EVENT_AXIS_PRESSURE, c.pressure);
        p
    }

    fn make(&self, time: Nsecs, action: i32, ids: &[i32], contacts: &BTreeMap<i32, Contact>) -> NotifyMotionArgs {
        let mut pointers = Vec::new();
        let mut coords = Vec::new();
        for id in ids {
            let c = &contacts[id];
            pointers.push(PointerProperties { id: *id, tool_type: self.tool_type });
            coords.push(Self::coords(c));
        }
        NotifyMotionArgs {
            id: 0,
            event_time: time,
            device_id: self.device_id,
            source: self.source,
            display_id: self.display_id,
            policy_flags: 0,
            action,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: AMOTION_EVENT_CLASSIFICATION_NONE,
            pointers,
            coords,
            x_precision: 1.0,
            y_precision: 1.0,
            x_cursor_position: AMOTION_EVENT_INVALID_CURSOR_POSITION,
            y_cursor_position: AMOTION_EVENT_INVALID_CURSOR_POSITION,
            down_time: self.down_time,
        }
    }

    /// `wl_touch.frame`: the events that bring the dispatcher in sync with the current contacts.
    pub fn frame(&mut self, time: Nsecs) -> Vec<NotifyMotionArgs> {
        let mut out = Vec::new();
        if self.canceled {
            self.canceled = false;
            if !self.reported.is_empty() {
                let ids: Vec<i32> = self.reported.keys().copied().collect();
                out.push(self.make(time, AMOTION_EVENT_ACTION_CANCEL, &ids, &self.reported));
            }
            self.reported.clear();
            return out;
        }
        let mut now_by_id: BTreeMap<i32, Contact> = self.current.values().map(|c| (c.pointer_id, *c)).collect();
        let transient = std::mem::take(&mut self.transient);
        if transient.is_empty() {
            self.sync(time, &now_by_id, &mut out);
        } else {
            // a contact that came and went inside this frame: first the state with it (its DOWN), then the state without (its UP)
            let without = now_by_id.clone();
            for c in transient {
                now_by_id.insert(c.pointer_id, c);
            }
            self.sync(time, &now_by_id, &mut out);
            self.sync(time, &without, &mut out);
        }
        out
    }

    /// Bring what the dispatcher was told (`reported`) to `now_by_id`: ups, then one MOVE of the continuing pointers, then downs.
    fn sync(&mut self, time: Nsecs, now_by_id: &BTreeMap<i32, Contact>, out: &mut Vec<NotifyMotionArgs>) {
        let up_ids: Vec<i32> = self.reported.keys().filter(|id| !now_by_id.contains_key(id)).copied().collect();
        let down_ids: Vec<i32> = now_by_id.keys().filter(|id| !self.reported.contains_key(id)).copied().collect();
        let mut dispatched: BTreeMap<i32, Contact> = self.reported.clone();

        // ups
        for id in up_ids {
            let ids: Vec<i32> = dispatched.keys().copied().collect();
            let action = if ids.len() == 1 {
                AMOTION_EVENT_ACTION_UP
            } else {
                make_pointer_action(AMOTION_EVENT_ACTION_POINTER_UP, ids.iter().position(|i| *i == id).unwrap())
            };
            out.push(self.make(time, action, &ids, &dispatched));
            dispatched.remove(&id);
        }
        // moves of the continuing pointers
        let moved = dispatched.iter().any(|(id, c)| now_by_id.get(id).is_some_and(|n| n != c));
        if moved {
            for (id, c) in dispatched.iter_mut() {
                *c = now_by_id[id];
            }
            let ids: Vec<i32> = dispatched.keys().copied().collect();
            out.push(self.make(time, AMOTION_EVENT_ACTION_MOVE, &ids, &dispatched));
        }
        // downs
        for id in down_ids {
            let action;
            if dispatched.is_empty() {
                self.down_time = time;
                action = AMOTION_EVENT_ACTION_DOWN;
                dispatched.insert(id, now_by_id[&id]);
            } else {
                dispatched.insert(id, now_by_id[&id]);
                let ids: Vec<i32> = dispatched.keys().copied().collect();
                action = make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, ids.iter().position(|i| *i == id).unwrap());
            }
            let ids: Vec<i32> = dispatched.keys().copied().collect();
            out.push(self.make(time, action, &ids, &dispatched));
        }
        self.reported = dispatched;
    }

    pub fn active_pointer_count(&self) -> usize {
        self.reported.len()
    }
}

// ---- mouse (CursorInputMapper) ---------------------------------------------------------------

/// A mouse: absolute cursor position (the shell owns the pointer), buttons, scroll wheel.
/// Buttons down turn hover into a touch-like stream: DOWN + BUTTON_PRESS, MOVE while pressed,
/// BUTTON_RELEASE + UP; without buttons moves are HOVER_MOVE.
///
/// **Pointer capture** ([`MouseAssembler::set_captured`], `View.requestPointerCapture`): the mouse becomes a relative device,
/// as `CursorInputMapper` in `MODE_POINTER_RELATIVE` makes it: every event has the source `SOURCE_MOUSE_RELATIVE`, motion is
/// `ACTION_MOVE` (also without a button) whose X / Y and `AXIS_RELATIVE_X/Y` are the movement since the last event in window
/// pixels, there is no cursor position, buttons and wheel are as before.
#[derive(Debug)]
pub struct MouseAssembler {
    pub device_id: DeviceId,
    pub display_id: DisplayId,
    x: f32,
    y: f32,
    buttons: i32,
    down_time: Nsecs,
    meta_state: i32,
    captured: bool,
    /// the movement the next event carries (captured mode only)
    dx: f32,
    dy: f32,
    /// a position has been seen (the first motion has no delta)
    has_pos: bool,
}

impl MouseAssembler {
    pub fn new(device_id: DeviceId, display_id: DisplayId) -> MouseAssembler {
        MouseAssembler { device_id, display_id, x: 0.0, y: 0.0, buttons: 0, down_time: 0, meta_state: 0, captured: false, dx: 0.0, dy: 0.0, has_pos: false }
    }
    pub fn is_captured(&self) -> bool {
        self.captured
    }
    /// Pointer capture starts or ends (`InputReader` reconfigures the mouse: `CursorInputMapper::reconfigure` resets it first). Buttons that
    /// are down are released in the OLD source (an `UP` of a stream that began as `SOURCE_MOUSE` must not arrive as `SOURCE_MOUSE_RELATIVE`:
    /// the dispatcher's input state would drop it); their later physical release produces nothing.
    pub fn set_captured(&mut self, time: Nsecs, on: bool) -> Vec<NotifyMotionArgs> {
        if self.captured == on {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.buttons != 0 {
            for b in [AMOTION_EVENT_BUTTON_PRIMARY, AMOTION_EVENT_BUTTON_SECONDARY, AMOTION_EVENT_BUTTON_TERTIARY, AMOTION_EVENT_BUTTON_BACK, AMOTION_EVENT_BUTTON_FORWARD] {
                if self.buttons & b != 0 {
                    out.extend(self.button(time, b, false));
                }
            }
        }
        self.captured = on;
        out
    }
    /// Captured mode: the mouse moved by (`dx`, `dy`) window pixels (`ACTION_MOVE` of `SOURCE_MOUSE_RELATIVE`).
    pub fn relative_motion(&mut self, time: Nsecs, dx: f32, dy: f32) -> Vec<NotifyMotionArgs> {
        if !self.captured || (dx == 0.0 && dy == 0.0) {
            return Vec::new();
        }
        self.dx = dx;
        self.dy = dy;
        let e = self.make(time, AMOTION_EVENT_ACTION_MOVE, 0, self.buttons, 0.0, 0.0);
        self.dx = 0.0;
        self.dy = 0.0;
        vec![e]
    }
    pub fn set_meta_state(&mut self, meta: i32) {
        self.meta_state = meta;
    }
    pub fn position(&self) -> (f32, f32) {
        (self.x, self.y)
    }

    fn make(&self, time: Nsecs, action: i32, action_button: i32, buttons: i32, vscroll: f32, hscroll: f32) -> NotifyMotionArgs {
        let mut c = if self.captured { PointerCoords::xy(self.dx, self.dy) } else { PointerCoords::xy(self.x, self.y) };
        // captured: the movement is the whole event; not captured: it rides along the absolute position (0 on button / scroll events)
        let _ = c.set_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X, self.dx);
        let _ = c.set_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y, self.dy);
        let _ = c.set_axis_value(AMOTION_EVENT_AXIS_PRESSURE, if self.buttons != 0 { 1.0 } else { 0.0 });
        let _ = c.set_axis_value(AMOTION_EVENT_AXIS_VSCROLL, vscroll);
        let _ = c.set_axis_value(AMOTION_EVENT_AXIS_HSCROLL, hscroll);
        NotifyMotionArgs {
            id: 0,
            event_time: time,
            device_id: self.device_id,
            source: if self.captured { AINPUT_SOURCE_MOUSE_RELATIVE } else { AINPUT_SOURCE_MOUSE },
            display_id: self.display_id,
            policy_flags: 0,
            action,
            action_button,
            flags: 0,
            meta_state: self.meta_state,
            button_state: buttons,
            classification: AMOTION_EVENT_CLASSIFICATION_NONE,
            pointers: vec![PointerProperties::mouse(0)],
            coords: vec![c],
            x_precision: 1.0,
            y_precision: 1.0,
            x_cursor_position: if self.captured { AMOTION_EVENT_INVALID_CURSOR_POSITION } else { self.x },
            y_cursor_position: if self.captured { AMOTION_EVENT_INVALID_CURSOR_POSITION } else { self.y },
            down_time: self.down_time,
        }
    }

    /// The cursor moved to display position (x, y). Ignored while captured (the pointer does not move then).
    pub fn motion(&mut self, time: Nsecs, x: f32, y: f32) -> Vec<NotifyMotionArgs> {
        if self.captured {
            return Vec::new();
        }
        // `CursorInputMapper::sync` reports the physical movement as AXIS_RELATIVE_X/Y in every mode: games that track the mouse by deltas
        // (Roblox: `GetRelativeMousePosition`) never see the cursor move without them. The first position of the device has no movement.
        let (px, py, had) = (self.x, self.y, self.has_pos);
        self.x = x;
        self.y = y;
        self.has_pos = true;
        if had {
            self.dx = x - px;
            self.dy = y - py;
        }
        let action = if self.buttons != 0 { AMOTION_EVENT_ACTION_MOVE } else { AMOTION_EVENT_ACTION_HOVER_MOVE };
        let e = self.make(time, action, 0, self.buttons, 0.0, 0.0);
        self.dx = 0.0;
        self.dy = 0.0;
        vec![e]
    }

    /// A button (`AMOTION_EVENT_BUTTON_*`) was pressed or released.
    pub fn button(&mut self, time: Nsecs, button: i32, pressed: bool) -> Vec<NotifyMotionArgs> {
        let old = self.buttons;
        let new = if pressed { old | button } else { old & !button };
        if new == old {
            return Vec::new();
        }
        let mut out = Vec::new();
        if pressed {
            self.buttons = new;
            if old == 0 {
                self.down_time = time;
                out.push(self.make(time, AMOTION_EVENT_ACTION_DOWN, 0, new, 0.0, 0.0));
            }
            out.push(self.make(time, AMOTION_EVENT_ACTION_BUTTON_PRESS, button, new, 0.0, 0.0));
        } else {
            self.buttons = new;
            out.push(self.make(time, AMOTION_EVENT_ACTION_BUTTON_RELEASE, button, new, 0.0, 0.0));
            if new == 0 {
                out.push(self.make(time, AMOTION_EVENT_ACTION_UP, 0, 0, 0.0, 0.0));
            }
        }
        out
    }

    /// Wheel scroll in detents (positive vertical = up/away).
    pub fn scroll(&mut self, time: Nsecs, vscroll: f32, hscroll: f32) -> Vec<NotifyMotionArgs> {
        vec![self.make(time, AMOTION_EVENT_ACTION_SCROLL, 0, self.buttons, vscroll, hscroll)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn meta_state_shift_and_lock_keys() {
        let mut kb = KeyboardState::new(3);
        let e = kb.key(10, 42, AKEYCODE_SHIFT_LEFT, true);
        assert_eq!(e.meta_state, AMETA_SHIFT_LEFT_ON | AMETA_SHIFT_ON);
        let e = kb.key(11, 54, AKEYCODE_SHIFT_RIGHT, true);
        assert_eq!(e.meta_state, AMETA_SHIFT_LEFT_ON | AMETA_SHIFT_RIGHT_ON | AMETA_SHIFT_ON);
        let e = kb.key(12, 30, AKEYCODE_A, true);
        assert_eq!(e.meta_state, kb.meta_state());
        assert_eq!(e.down_time, 12);
        // releasing one shift clears the generic bit (and re-derives it from the other side)
        let e = kb.key(13, 42, AKEYCODE_SHIFT_LEFT, false);
        assert_eq!(e.meta_state, AMETA_SHIFT_RIGHT_ON | AMETA_SHIFT_ON);
        let e = kb.key(14, 54, AKEYCODE_SHIFT_RIGHT, false);
        assert_eq!(e.meta_state, 0);
        // caps lock toggles on release
        let e = kb.key(15, 58, AKEYCODE_CAPS_LOCK, true);
        assert_eq!(e.meta_state, 0);
        let e = kb.key(16, 58, AKEYCODE_CAPS_LOCK, false);
        assert_eq!(e.meta_state, AMETA_CAPS_LOCK_ON);
        let _ = kb.key(17, 58, AKEYCODE_CAPS_LOCK, true);
        let e = kb.key(18, 58, AKEYCODE_CAPS_LOCK, false);
        assert_eq!(e.meta_state, 0);
    }

    #[test]
    fn key_down_time_stable_across_repeats_and_reset_releases() {
        let mut kb = KeyboardState::new(3);
        let a = kb.key(100, 30, AKEYCODE_A, true);
        let b = kb.key(200, 30, AKEYCODE_A, true); // driver repeat
        assert_eq!(a.down_time, 100);
        assert_eq!(b.down_time, 100);
        let up = kb.key(300, 30, AKEYCODE_A, false);
        assert_eq!(up.down_time, 100);
        kb.key(400, 31, AKEYCODE_A + 1, true);
        let ups = kb.reset(500);
        assert_eq!(ups.len(), 1);
        assert_eq!(ups[0].action, AKEY_EVENT_ACTION_UP);
    }

    fn actions(v: &[NotifyMotionArgs]) -> Vec<String> {
        v.iter().map(|a| format!("{}:{}", motion_action_to_string(a.action), a.pointers.len())).collect()
    }

    #[test]
    fn touch_two_finger_gesture() {
        let mut t = TouchAssembler::new(7, 0);
        t.down(0, 10.0, 10.0, 1.0);
        let e = t.frame(100);
        assert_eq!(actions(&e), vec!["DOWN:1"]);
        assert_eq!(e[0].down_time, 100);
        t.down(1, 50.0, 50.0, 1.0);
        let e = t.frame(110);
        assert_eq!(actions(&e), vec!["POINTER_DOWN(1):2"]);
        assert_eq!(e[0].down_time, 100);
        assert_eq!(e[0].pointers[1].id, 1);
        t.motion(0, 11.0, 10.0, 1.0);
        let e = t.frame(120);
        assert_eq!(actions(&e), vec!["MOVE:2"]);
        // no change: no event
        assert!(t.frame(130).is_empty());
        t.up(0);
        let e = t.frame(140);
        assert_eq!(actions(&e), vec!["POINTER_UP(0):2"]);
        assert_eq!(t.active_pointer_count(), 1);
        t.up(1);
        let e = t.frame(150);
        assert_eq!(actions(&e), vec!["UP:1"]);
        assert_eq!(e[0].pointers[0].id, 1);
        assert_eq!(t.active_pointer_count(), 0);
    }

    #[test]
    fn touch_pointer_ids_are_reused_lowest_first_and_cancel() {
        let mut t = TouchAssembler::new(7, 0);
        t.down(5, 1.0, 1.0, 1.0);
        t.down(6, 2.0, 2.0, 1.0);
        let e = t.frame(10);
        // two downs in one frame: DOWN then POINTER_DOWN
        assert_eq!(actions(&e), vec!["DOWN:1", "POINTER_DOWN(1):2"]);
        t.up(5);
        t.frame(20);
        t.down(9, 3.0, 3.0, 1.0);
        let e = t.frame(30);
        // id 0 was freed by slot 5 and is reused, so the pointer order is [0, 1]
        assert_eq!(e[0].pointers.iter().map(|p| p.id).collect::<Vec<_>>(), vec![0, 1]);
        t.cancel();
        let e = t.frame(40);
        assert_eq!(actions(&e), vec!["CANCEL:2"]);
        assert_eq!(t.active_pointer_count(), 0);
        assert!(t.frame(50).is_empty());
    }

    #[test]
    fn a_tap_whose_down_and_up_share_one_frame_is_still_a_tap() {
        // a 0 ms tap: `wl_touch.down`, `wl_touch.up`, `wl_touch.frame` (or the frame between them never arrives): the dispatcher must still
        // get DOWN then UP, in that order, for the same pointer
        let mut t = TouchAssembler::new(7, 0);
        t.down(3, 40.0, 50.0, 1.0);
        t.up(3);
        let e = t.frame(100);
        assert_eq!(actions(&e), vec!["DOWN:1", "UP:1"]);
        assert_eq!((e[0].coords[0].values[0], e[0].coords[0].values[1]), (40.0, 50.0));
        assert_eq!(e[0].down_time, e[1].down_time);
        assert_eq!(t.active_pointer_count(), 0);
        assert!(t.frame(110).is_empty());
        // beside a finger that stays: DOWN of the second finger then its POINTER_UP, ids kept apart
        t.down(0, 1.0, 1.0, 1.0);
        t.frame(120);
        t.down(1, 9.0, 9.0, 1.0);
        t.up(1);
        let e = t.frame(130);
        assert_eq!(actions(&e), vec!["POINTER_DOWN(1):2", "POINTER_UP(1):2"]);
        assert_eq!(e[0].pointers.iter().map(|p| p.id).collect::<Vec<_>>(), vec![0, 1]);
        t.up(0);
        assert_eq!(actions(&t.frame(140)), vec!["UP:1"]);
        // a cancel drops the pending tap
        t.down(5, 1.0, 1.0, 1.0);
        t.up(5);
        t.cancel();
        assert!(t.frame(150).is_empty());
        assert!(t.frame(160).is_empty());
    }

    /// 2000 random tap / swipe / multi-finger / cancel sequences with frames at random places (also none at all between a down and its
    /// up): every DOWN the dispatcher sees gets its UP / CANCEL, no event is for a pointer that is not down, the first event of a gesture
    /// is DOWN, times never go back, and after the last finger lifted (and one more frame) nothing is left pressed.
    #[test]
    fn random_touch_sequences_never_leave_a_pointer_pressed() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rnd = move |n: u64| {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545F4914F6CDD1D) % n
        };
        for _ in 0..2000 {
            let mut t = TouchAssembler::new(7, 0);
            let mut down: Vec<i32> = vec![];
            let mut next_slot = 0;
            let mut time = 1;
            let mut pressed: BTreeSet<i32> = BTreeSet::new();
            let mut last_time = 0;
            let mut check = |ev: Vec<NotifyMotionArgs>, pressed: &mut BTreeSet<i32>| {
                for a in ev {
                    assert!(a.event_time >= last_time, "time went back");
                    last_time = a.event_time;
                    let ids: BTreeSet<i32> = a.pointers.iter().map(|p| p.id).collect();
                    let act = a.action & AMOTION_EVENT_ACTION_MASK;
                    let idx = ((a.action & AMOTION_EVENT_ACTION_POINTER_INDEX_MASK) >> AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT) as usize;
                    match act {
                        AMOTION_EVENT_ACTION_DOWN => {
                            assert!(pressed.is_empty(), "DOWN while pointers are down");
                            assert_eq!(ids.len(), 1);
                            pressed.extend(ids);
                        }
                        AMOTION_EVENT_ACTION_POINTER_DOWN => {
                            assert!(!pressed.is_empty());
                            let id = a.pointers[idx].id;
                            assert!(!pressed.contains(&id));
                            pressed.insert(id);
                            assert_eq!(*pressed, ids);
                        }
                        AMOTION_EVENT_ACTION_MOVE => assert_eq!(*pressed, ids),
                        AMOTION_EVENT_ACTION_POINTER_UP | AMOTION_EVENT_ACTION_UP => {
                            assert_eq!(*pressed, ids, "an up must carry every pointer that is down");
                            assert!(pressed.remove(&a.pointers[if act == AMOTION_EVENT_ACTION_UP { 0 } else { idx }].id));
                        }
                        AMOTION_EVENT_ACTION_CANCEL => {
                            assert_eq!(*pressed, ids);
                            pressed.clear();
                        }
                        other => panic!("unexpected action {other}"),
                    }
                }
            };
            for _ in 0..rnd(40) + 1 {
                time += rnd(30) as i64;
                match rnd(8) {
                    0 | 1 if down.len() < 4 => {
                        next_slot += 1;
                        t.down(next_slot, rnd(1000) as f32, rnd(2000) as f32, 1.0);
                        down.push(next_slot);
                    }
                    2 | 3 if !down.is_empty() => t.motion(down[rnd(down.len() as u64) as usize], rnd(1000) as f32, rnd(2000) as f32, 1.0),
                    4 | 5 if !down.is_empty() => {
                        let s = down.remove(rnd(down.len() as u64) as usize);
                        t.up(s);
                    }
                    6 if rnd(10) == 0 => {
                        t.cancel();
                        down.clear();
                    }
                    _ => {}
                }
                // a frame only some of the time: a down and its up often share one
                if rnd(100) < 60 {
                    check(t.frame(time), &mut pressed);
                }
            }
            for s in down.drain(..) {
                t.up(s);
            }
            check(t.frame(time + 1), &mut pressed);
            check(t.frame(time + 2), &mut pressed);
            assert!(pressed.is_empty(), "a pointer is still pressed after every finger lifted");
            assert_eq!(t.active_pointer_count(), 0);
        }
    }

    #[test]
    fn touch_up_and_move_and_down_in_one_frame_order() {
        let mut t = TouchAssembler::new(1, 0);
        t.down(0, 0.0, 0.0, 1.0);
        t.down(1, 5.0, 5.0, 1.0);
        t.frame(1);
        t.up(0);
        t.motion(1, 6.0, 6.0, 1.0);
        t.down(2, 9.0, 9.0, 1.0);
        let e = t.frame(2);
        assert_eq!(actions(&e), vec!["POINTER_UP(0):2", "MOVE:1", "POINTER_DOWN(1):2"]);
    }

    #[test]
    fn mouse_hover_press_move_release_scroll() {
        let mut m = MouseAssembler::new(4, 0);
        let e = m.motion(1, 10.0, 20.0);
        assert_eq!(e[0].action, AMOTION_EVENT_ACTION_HOVER_MOVE);
        assert_eq!((e[0].x_cursor_position, e[0].y_cursor_position), (10.0, 20.0));
        let e = m.button(2, AMOTION_EVENT_BUTTON_PRIMARY, true);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_DOWN, AMOTION_EVENT_ACTION_BUTTON_PRESS]);
        assert_eq!(e[1].action_button, AMOTION_EVENT_BUTTON_PRIMARY);
        assert_eq!(e[0].down_time, 2);
        let e = m.motion(3, 12.0, 20.0);
        assert_eq!(e[0].action, AMOTION_EVENT_ACTION_MOVE);
        assert_eq!(e[0].button_state, AMOTION_EVENT_BUTTON_PRIMARY);
        // a second button: only BUTTON_PRESS
        let e = m.button(4, AMOTION_EVENT_BUTTON_SECONDARY, true);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_BUTTON_PRESS]);
        let e = m.button(5, AMOTION_EVENT_BUTTON_SECONDARY, false);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_BUTTON_RELEASE]);
        let e = m.button(6, AMOTION_EVENT_BUTTON_PRIMARY, false);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_BUTTON_RELEASE, AMOTION_EVENT_ACTION_UP]);
        assert!(m.button(7, AMOTION_EVENT_BUTTON_PRIMARY, false).is_empty());
        let e = m.scroll(8, 1.0, 0.0);
        assert_eq!(e[0].action, AMOTION_EVENT_ACTION_SCROLL);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_VSCROLL), 1.0);
    }

    #[test]
    fn a_free_mouse_reports_its_movement_as_relative_axes() {
        let mut m = MouseAssembler::new(4, 0);
        let e = m.motion(1, 100.0, 200.0);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X), 0.0, "the first position has no movement");
        let e = m.motion(2, 107.0, 195.0);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X), 7.0);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y), -5.0);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_X), 107.0);
        let e = m.button(3, AMOTION_EVENT_BUTTON_PRIMARY, true);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X), 0.0);
    }

    #[test]
    fn captured_mouse_is_relative_move_with_deltas_and_no_cursor() {
        let mut m = MouseAssembler::new(4, 0);
        m.motion(1, 100.0, 200.0);
        assert!(m.set_captured(2, true).is_empty());
        assert!(m.is_captured());
        // absolute motion is ignored, relative motion is MOVE of SOURCE_MOUSE_RELATIVE without a button too
        assert!(m.motion(3, 5.0, 5.0).is_empty());
        assert!(m.relative_motion(3, 0.0, 0.0).is_empty());
        let e = m.relative_motion(4, 7.0, -3.0);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].action, AMOTION_EVENT_ACTION_MOVE);
        assert_eq!(e[0].source, AINPUT_SOURCE_MOUSE_RELATIVE);
        assert_eq!((e[0].coords[0].x(), e[0].coords[0].y()), (7.0, -3.0));
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X), 7.0);
        assert_eq!(e[0].coords[0].get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y), -3.0);
        assert!(e[0].x_cursor_position.is_nan() && e[0].y_cursor_position.is_nan());
        // a button: DOWN / BUTTON_PRESS / BUTTON_RELEASE / UP, zero movement, same source; the wheel too
        let e = m.button(5, AMOTION_EVENT_BUTTON_PRIMARY, true);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_DOWN, AMOTION_EVENT_ACTION_BUTTON_PRESS]);
        assert!(e.iter().all(|a| a.source == AINPUT_SOURCE_MOUSE_RELATIVE && a.coords[0].x() == 0.0 && a.button_state == AMOTION_EVENT_BUTTON_PRIMARY));
        let e = m.relative_motion(6, 1.0, 2.0);
        assert_eq!((e[0].action, e[0].button_state), (AMOTION_EVENT_ACTION_MOVE, AMOTION_EVENT_BUTTON_PRIMARY));
        let e = m.scroll(7, -1.0, 0.0);
        assert_eq!((e[0].action, e[0].source), (AMOTION_EVENT_ACTION_SCROLL, AINPUT_SOURCE_MOUSE_RELATIVE));
        let e = m.button(8, AMOTION_EVENT_BUTTON_PRIMARY, false);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_BUTTON_RELEASE, AMOTION_EVENT_ACTION_UP]);
    }

    #[test]
    fn capture_started_with_a_button_down_releases_it_in_the_old_source_and_back_to_absolute() {
        let mut m = MouseAssembler::new(4, 0);
        m.motion(1, 10.0, 10.0);
        m.button(2, AMOTION_EVENT_BUTTON_PRIMARY, true);
        let e = m.set_captured(3, true);
        assert_eq!(e.iter().map(|a| a.action).collect::<Vec<_>>(), vec![AMOTION_EVENT_ACTION_BUTTON_RELEASE, AMOTION_EVENT_ACTION_UP]);
        assert!(e.iter().all(|a| a.source == AINPUT_SOURCE_MOUSE), "the old stream ends in the old source");
        // the physical release that follows is nothing
        assert!(m.button(4, AMOTION_EVENT_BUTTON_PRIMARY, false).is_empty());
        // leaving capture: absolute again at the last position, HOVER_MOVE
        assert!(m.set_captured(5, false).is_empty());
        let e = m.motion(6, 30.0, 40.0);
        assert_eq!((e[0].action, e[0].source), (AMOTION_EVENT_ACTION_HOVER_MOVE, AINPUT_SOURCE_MOUSE));
        assert_eq!((e[0].coords[0].x(), e[0].x_cursor_position), (30.0, 30.0));
    }
}
