//! Native input event model: `PointerProperties`, `PointerCoords`, `KeyEvent`, `MotionEvent`
//! (include/input/Input.h, libs/input/Input.cpp) and the raw-event ingress records
//! `NotifyKeyArgs` / `NotifyMotionArgs` (services/inputflinger/include/NotifyArgs.h).

use crate::consts::*;
use crate::geom::Transform;

pub type Nsecs = i64;
pub type DeviceId = i32;
pub type DisplayId = i32;

/// Per-pointer identity: pointer id (0..=31) and tool type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PointerProperties {
    pub id: i32,
    pub tool_type: i32,
}

impl PointerProperties {
    pub const fn finger(id: i32) -> PointerProperties {
        PointerProperties { id, tool_type: AMOTION_EVENT_TOOL_TYPE_FINGER }
    }
    pub const fn mouse(id: i32) -> PointerProperties {
        PointerProperties { id, tool_type: AMOTION_EVENT_TOOL_TYPE_MOUSE }
    }
    pub const fn stylus(id: i32) -> PointerProperties {
        PointerProperties { id, tool_type: AMOTION_EVENT_TOOL_TYPE_STYLUS }
    }
}

/// `BitSet64::valueForBit(n)`: axis `n` is bit `63 - n` (the MSB is axis 0).
#[inline]
pub const fn axis_bit(axis: u32) -> u64 {
    0x8000_0000_0000_0000u64 >> axis
}

/// `BitSet64::getIndexOfBit(value, n)`: index of axis `n` in the packed value array = the number
/// of present axes with a smaller id.
#[inline]
pub fn axis_index(bits: u64, axis: u32) -> usize {
    (bits & !(u64::MAX >> axis)).count_ones() as usize
}

/// Axis values of one pointer, packed: only axes whose bit is set in `bits` are stored, in axis
/// id order (X = 0, Y = 1, PRESSURE = 2, ...). Axes with value 0 are normally not stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerCoords {
    pub bits: u64,
    pub values: [f32; MAX_AXES],
    pub is_resampled: bool,
}

impl Default for PointerCoords {
    fn default() -> Self {
        PointerCoords { bits: 0, values: [0.0; MAX_AXES], is_resampled: false }
    }
}

/// `PointerCoords::setAxisValue` failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxisError {
    /// axis id outside 0..=63 (`NAME_NOT_FOUND`)
    BadAxis,
    /// more than `MAX_AXES` axes (`NO_MEMORY`)
    TooManyAxes,
}

impl PointerCoords {
    pub fn new() -> PointerCoords {
        PointerCoords::default()
    }
    /// A coordinate set with just X and Y.
    pub fn xy(x: f32, y: f32) -> PointerCoords {
        let mut c = PointerCoords::default();
        c.set_axis_value(AMOTION_EVENT_AXIS_X, x).unwrap();
        c.set_axis_value(AMOTION_EVENT_AXIS_Y, y).unwrap();
        c
    }
    pub fn clear(&mut self) {
        self.bits = 0;
        self.is_resampled = false;
        self.values = [0.0; MAX_AXES];
    }
    pub fn is_empty(&self) -> bool {
        self.bits == 0
    }
    /// Number of stored axes.
    pub fn count(&self) -> usize {
        self.bits.count_ones() as usize
    }
    pub fn has_axis(&self, axis: i32) -> bool {
        (0..=63).contains(&axis) && self.bits & axis_bit(axis as u32) != 0
    }
    /// `PointerCoords::getAxisValue`
    pub fn get_axis_value(&self, axis: i32) -> f32 {
        if !self.has_axis(axis) {
            return 0.0;
        }
        self.values[axis_index(self.bits, axis as u32)]
    }
    /// `PointerCoords::setAxisValue`: a new axis with value 0 is not stored.
    pub fn set_axis_value(&mut self, axis: i32, value: f32) -> Result<(), AxisError> {
        if !(0..=63).contains(&axis) {
            return Err(AxisError::BadAxis);
        }
        let a = axis as u32;
        let index = axis_index(self.bits, a);
        if self.bits & axis_bit(a) == 0 {
            if value == 0.0 {
                return Ok(());
            }
            let count = self.count();
            if count >= MAX_AXES {
                return Err(AxisError::TooManyAxes);
            }
            self.bits |= axis_bit(a);
            let mut i = count;
            while i > index {
                self.values[i] = self.values[i - 1];
                i -= 1;
            }
        }
        self.values[index] = value;
        Ok(())
    }
    pub fn x(&self) -> f32 {
        self.get_axis_value(AMOTION_EVENT_AXIS_X)
    }
    pub fn y(&self) -> f32 {
        self.get_axis_value(AMOTION_EVENT_AXIS_Y)
    }
    /// Builder-style `set_axis_value` (panics on error: for tests and literals).
    pub fn with(mut self, axis: i32, value: f32) -> PointerCoords {
        self.set_axis_value(axis, value).expect("axis");
        self
    }
    /// `PointerCoords::scale(globalScale, 1, 1)` as `InputDispatcher::publishMotionEvent` calls it
    /// for a window with `globalScaleFactor != 1`: only the TOUCH_* and TOOL_* axes are scaled
    /// (X/Y/RELATIVE_* are scaled by the window scale, which is 1 here; the real window scale
    /// travels in the transform).
    pub fn scale_global(&mut self, global_scale: f32) {
        for axis in [
            AMOTION_EVENT_AXIS_TOUCH_MAJOR,
            AMOTION_EVENT_AXIS_TOUCH_MINOR,
            AMOTION_EVENT_AXIS_TOOL_MAJOR,
            AMOTION_EVENT_AXIS_TOOL_MINOR,
        ] {
            let v = self.get_axis_value(axis);
            if v != 0.0 {
                let _ = self.set_axis_value(axis, v * global_scale);
            }
        }
    }
}

/// `shouldDisregardTransformation` (Input.cpp:46): joystick, touchpad-position and relative-mouse
/// axes are never transformed.
pub fn should_disregard_transformation(source: u32) -> bool {
    is_from_source(source, AINPUT_SOURCE_CLASS_JOYSTICK)
        || is_from_source(source, AINPUT_SOURCE_CLASS_POSITION)
        || is_from_source(source, AINPUT_SOURCE_MOUSE_RELATIVE)
}

/// `roundTransformedCoords` (libs/input/Input.cpp:188): `std::round(val * 1024) / 1024`.
pub fn round_transformed(v: f32) -> f32 {
    (v * 1024.0).round() / 1024.0
}

/// `MotionEvent::calculateTransformedCoordsInPlace` (without the orientation axis): X/Y (with the
/// translation for pointer sources, without it for others) and RELATIVE_X/Y.
pub fn calculate_transformed_coords_in_place(c: &mut PointerCoords, source: u32, t: &Transform) {
    if should_disregard_transformation(source) {
        return;
    }
    let (x, y) = if is_pointer_source(source) {
        let (x, y) = t.apply(c.x(), c.y());
        (round_transformed(x), round_transformed(y))
    } else {
        without_translation(t, c.x(), c.y())
    };
    let _ = c.set_axis_value(AMOTION_EVENT_AXIS_X, x);
    let _ = c.set_axis_value(AMOTION_EVENT_AXIS_Y, y);
    let (rx, ry) = without_translation(
        t,
        c.get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X),
        c.get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y),
    );
    let _ = c.set_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X, rx);
    let _ = c.set_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y, ry);
}

/// `transformWithoutTranslation` (Input.cpp:198)
fn without_translation(t: &Transform, x: f32, y: f32) -> (f32, f32) {
    let (tx, ty) = t.apply(x, y);
    let (ox, oy) = t.apply(0.0, 0.0);
    (round_transformed(tx - ox), round_transformed(ty - oy))
}

// ---- action helpers (MotionEvent::getActionMasked / getActionIndex) ---------------------------
#[inline]
pub fn action_masked(action: i32) -> i32 {
    action & AMOTION_EVENT_ACTION_MASK
}
#[inline]
pub fn action_index(action: i32) -> usize {
    ((action & AMOTION_EVENT_ACTION_POINTER_INDEX_MASK) >> AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT)
        as usize
}
#[inline]
pub fn make_pointer_action(masked: i32, index: usize) -> i32 {
    masked | ((index as i32) << AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT)
}
#[inline]
pub fn is_from_source(source: u32, test: u32) -> bool {
    (source & test) == test
}
pub fn is_pointer_source(source: u32) -> bool {
    is_from_source(source, AINPUT_SOURCE_CLASS_POINTER)
}
pub fn is_stylus_tool(tool: i32) -> bool {
    tool == AMOTION_EVENT_TOOL_TYPE_STYLUS || tool == AMOTION_EVENT_TOOL_TYPE_ERASER
}
/// `isFromMouse`/`isMouseOrTouchpad` helper: the plain mouse source.
pub fn is_mouse_source(source: u32) -> bool {
    is_from_source(source, AINPUT_SOURCE_MOUSE)
}
pub fn is_hover_action(action: i32) -> bool {
    matches!(
        action_masked(action),
        AMOTION_EVENT_ACTION_HOVER_MOVE | AMOTION_EVENT_ACTION_HOVER_ENTER | AMOTION_EVENT_ACTION_HOVER_EXIT
    )
}

/// `MotionEvent::actionToString`.
pub fn motion_action_to_string(action: i32) -> String {
    match action_masked(action) {
        AMOTION_EVENT_ACTION_DOWN => "DOWN".into(),
        AMOTION_EVENT_ACTION_UP => "UP".into(),
        AMOTION_EVENT_ACTION_MOVE => "MOVE".into(),
        AMOTION_EVENT_ACTION_CANCEL => "CANCEL".into(),
        AMOTION_EVENT_ACTION_OUTSIDE => "OUTSIDE".into(),
        AMOTION_EVENT_ACTION_POINTER_DOWN => format!("POINTER_DOWN({})", action_index(action)),
        AMOTION_EVENT_ACTION_POINTER_UP => format!("POINTER_UP({})", action_index(action)),
        AMOTION_EVENT_ACTION_HOVER_MOVE => "HOVER_MOVE".into(),
        AMOTION_EVENT_ACTION_SCROLL => "SCROLL".into(),
        AMOTION_EVENT_ACTION_HOVER_ENTER => "HOVER_ENTER".into(),
        AMOTION_EVENT_ACTION_HOVER_EXIT => "HOVER_EXIT".into(),
        AMOTION_EVENT_ACTION_BUTTON_PRESS => "BUTTON_PRESS".into(),
        AMOTION_EVENT_ACTION_BUTTON_RELEASE => "BUTTON_RELEASE".into(),
        _ => action.to_string(),
    }
}

/// A key event as the dispatcher publishes it (`KeyEntry` / `KeyEvent::initialize`).
#[derive(Clone, Debug, PartialEq)]
pub struct KeyEvent {
    pub id: i32,
    pub device_id: DeviceId,
    pub source: u32,
    pub display_id: DisplayId,
    pub action: i32,
    pub flags: i32,
    pub key_code: i32,
    pub scan_code: i32,
    pub meta_state: i32,
    pub repeat_count: i32,
    pub down_time: Nsecs,
    pub event_time: Nsecs,
}

/// A motion event (`MotionEntry`, and the consumer-side `MotionEvent` with transforms).
/// Pointer coordinates are in *display space* (raw); `transform` maps display space to window
/// space and is what the app applies when it calls `getX()` (see `docs/core/rbinput.md`).
#[derive(Clone, Debug, PartialEq)]
pub struct MotionEvent {
    pub id: i32,
    pub device_id: DeviceId,
    pub source: u32,
    pub display_id: DisplayId,
    pub action: i32,
    pub action_button: i32,
    pub flags: i32,
    pub meta_state: i32,
    pub button_state: i32,
    pub classification: u8,
    pub edge_flags: i32,
    pub x_precision: f32,
    pub y_precision: f32,
    pub x_cursor_position: f32,
    pub y_cursor_position: f32,
    pub down_time: Nsecs,
    pub event_time: Nsecs,
    pub pointers: Vec<PointerProperties>,
    pub coords: Vec<PointerCoords>,
    /// window transform (display -> window), identity before dispatch
    pub transform: Transform,
    /// raw transform (display -> logical display), for `getRawX`
    pub raw_transform: Transform,
    pub hmac: [u8; 32],
}

impl MotionEvent {
    pub fn pointer_count(&self) -> usize {
        self.pointers.len()
    }
    pub fn action_masked(&self) -> i32 {
        action_masked(self.action)
    }
    pub fn action_index(&self) -> usize {
        action_index(self.action)
    }
    /// Index of the pointer with `id`, if present.
    pub fn find_pointer_index(&self, id: i32) -> Option<usize> {
        self.pointers.iter().position(|p| p.id == id)
    }
    /// Pointer `i` in window space (`MotionEvent::getX/getY`): applies the window transform for
    /// pointer sources (translation included) as `calculateTransformedXY` does.
    pub fn window_xy(&self, i: usize) -> (f32, f32) {
        let c = &self.coords[i];
        if is_from_source(self.source, AINPUT_SOURCE_CLASS_JOYSTICK)
            || is_from_source(self.source, AINPUT_SOURCE_CLASS_POSITION)
            || is_from_source(self.source, AINPUT_SOURCE_MOUSE_RELATIVE)
        {
            return (c.x(), c.y());
        }
        if is_pointer_source(self.source) {
            let (x, y) = self.transform.apply(c.x(), c.y());
            (round_coord(x), round_coord(y))
        } else {
            self.transform.apply_vector(c.x(), c.y())
        }
    }
    /// Pointer `i` in logical display space (`getRawX/getRawY`).
    pub fn raw_xy(&self, i: usize) -> (f32, f32) {
        let c = &self.coords[i];
        if is_pointer_source(self.source) {
            let (x, y) = self.raw_transform.apply(c.x(), c.y());
            (round_coord(x), round_coord(y))
        } else {
            (c.x(), c.y())
        }
    }
}

/// `roundTransformedCoords` (libs/input/Input.cpp:188): `std::round(val * 1024) / 1024`.
fn round_coord(v: f32) -> f32 {
    (v * 1024.0).round() / 1024.0
}

/// A raw key event from the shell/input reader (`NotifyKeyArgs`).
#[derive(Clone, Debug, PartialEq)]
pub struct NotifyKeyArgs {
    pub id: i32,
    pub event_time: Nsecs,
    pub device_id: DeviceId,
    pub source: u32,
    pub display_id: DisplayId,
    pub policy_flags: u32,
    pub action: i32,
    pub flags: i32,
    pub key_code: i32,
    pub scan_code: i32,
    pub meta_state: i32,
    pub down_time: Nsecs,
}

/// A raw motion event from the shell/input reader (`NotifyMotionArgs`). Coordinates are display
/// space; a DOWN carries 1 pointer, POINTER_DOWN/UP carry all pointers with the action index of
/// the changing one, UP carries 1 pointer, MOVE all pointers, CANCEL all pointers.
#[derive(Clone, Debug, PartialEq)]
pub struct NotifyMotionArgs {
    pub id: i32,
    pub event_time: Nsecs,
    pub device_id: DeviceId,
    pub source: u32,
    pub display_id: DisplayId,
    pub policy_flags: u32,
    pub action: i32,
    pub action_button: i32,
    pub flags: i32,
    pub meta_state: i32,
    pub button_state: i32,
    pub classification: u8,
    pub pointers: Vec<PointerProperties>,
    pub coords: Vec<PointerCoords>,
    pub x_precision: f32,
    pub y_precision: f32,
    pub x_cursor_position: f32,
    pub y_cursor_position: f32,
    pub down_time: Nsecs,
}

impl NotifyMotionArgs {
    /// A touchscreen event with the given pointers (id, x, y) on display 0, with sensible
    /// defaults (precision 1, cursor position invalid).
    pub fn touch(
        event_time: Nsecs,
        device_id: DeviceId,
        display_id: DisplayId,
        action: i32,
        down_time: Nsecs,
        pointers: &[(i32, f32, f32)],
    ) -> NotifyMotionArgs {
        NotifyMotionArgs {
            id: 0,
            event_time,
            device_id,
            source: AINPUT_SOURCE_TOUCHSCREEN,
            display_id,
            policy_flags: POLICY_FLAG_PASS_TO_USER,
            action,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: AMOTION_EVENT_CLASSIFICATION_NONE,
            pointers: pointers.iter().map(|p| PointerProperties::finger(p.0)).collect(),
            coords: pointers.iter().map(|p| PointerCoords::xy(p.1, p.2).with(AMOTION_EVENT_AXIS_PRESSURE, 1.0)).collect(),
            x_precision: 1.0,
            y_precision: 1.0,
            x_cursor_position: AMOTION_EVENT_INVALID_CURSOR_POSITION,
            y_cursor_position: AMOTION_EVENT_INVALID_CURSOR_POSITION,
            down_time,
        }
    }
}

impl NotifyKeyArgs {
    pub fn key(event_time: Nsecs, device_id: DeviceId, action: i32, key_code: i32, meta_state: i32) -> NotifyKeyArgs {
        NotifyKeyArgs {
            id: 0,
            event_time,
            device_id,
            source: AINPUT_SOURCE_KEYBOARD,
            display_id: INVALID_DISPLAY_ID,
            policy_flags: POLICY_FLAG_PASS_TO_USER,
            action,
            flags: 0,
            key_code,
            scan_code: 0,
            meta_state,
            down_time: event_time,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_bits_msb_first() {
        assert_eq!(axis_bit(0), 0x8000_0000_0000_0000);
        assert_eq!(axis_bit(1), 0x4000_0000_0000_0000);
        assert_eq!(axis_bit(63), 1);
    }

    #[test]
    fn pack_in_axis_order() {
        let mut c = PointerCoords::new();
        c.set_axis_value(AMOTION_EVENT_AXIS_PRESSURE, 0.5).unwrap();
        c.set_axis_value(AMOTION_EVENT_AXIS_X, 10.0).unwrap();
        c.set_axis_value(AMOTION_EVENT_AXIS_Y, 20.0).unwrap();
        assert_eq!(c.bits, axis_bit(0) | axis_bit(1) | axis_bit(2));
        assert_eq!(&c.values[..3], &[10.0, 20.0, 0.5]);
        assert_eq!(c.get_axis_value(AMOTION_EVENT_AXIS_SIZE), 0.0);
        // zero for a new axis does not store
        c.set_axis_value(AMOTION_EVENT_AXIS_SIZE, 0.0).unwrap();
        assert_eq!(c.count(), 3);
        // overwrite keeps position
        c.set_axis_value(AMOTION_EVENT_AXIS_Y, 21.0).unwrap();
        assert_eq!(c.values[1], 21.0);
        assert_eq!(c.set_axis_value(64, 1.0), Err(AxisError::BadAxis));
    }

    #[test]
    fn too_many_axes() {
        let mut c = PointerCoords::new();
        for a in 0..30 {
            c.set_axis_value(a, 1.0).unwrap();
        }
        assert_eq!(c.set_axis_value(40, 1.0), Err(AxisError::TooManyAxes));
        assert_eq!(c.count(), 30);
    }

    #[test]
    fn action_helpers() {
        let a = make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 3);
        assert_eq!(a, 0x305);
        assert_eq!(action_masked(a), AMOTION_EVENT_ACTION_POINTER_DOWN);
        assert_eq!(action_index(a), 3);
        assert_eq!(motion_action_to_string(a), "POINTER_DOWN(3)");
    }
}
