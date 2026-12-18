//! Input from the compositor: `wl_seat` (pointer, keyboard, touch) and `zwp_text_input_v3` of the windows, handed to the system as
//! [`InputEvent`]s through an [`InputSink`]. Only active when [`crate::Deps::input`] is set (the desktop `--show` mode of
//! `tools/host/rbandroid-show.sh`; on the phone the shell owns the input and sends it through rbinput's socket).
//!
//! * Every layer of a window is a subsurface with an EMPTY input region, so all pointer and touch events arrive on the toplevel's own
//!   surface, in the window's logical coordinates (what `xdg_surface.set_window_geometry` says); they leave here in **Android window pixels**
//!   (`logical * scale120 / 120`).
//! * Keys are the compositor's evdev codes (`wl_keyboard.key`): no xkb keymap is needed (the keymap fd is closed); Android maps the key code
//!   plus the modifier state to characters with its own key character map. The caller keeps the modifier state from the key events.
//! * The keyboard focus enables `zwp_text_input_v3`, so composed text (dead keys, input methods) arrives as [`InputEvent::Text`]; ordinary
//!   typing stays `wl_keyboard.key`.
//! * **Pointer capture** ([`crate::capture`]): while Android has captured the pointer of a window and the compositor's pointer is locked to it,
//!   there is no `PointerMotion`: the movement arrives as [`InputEvent::RelativeMotion`] (raw, unaccelerated, in Android window pixels);
//!   buttons and scroll stay what they were.
//! * Scroll: `axis_value120` (wheel, 120 = one detent) or the continuous `axis` (10 units = one detent, touchpads), delivered as
//!   one [`InputEvent::Scroll`] per `wl_pointer.frame`, in detents, positive = down / right as in Wayland.

/// What happened, in the window of `task`.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// The pointer entered the window at (x, y) window pixels.
    PointerEnter { x: f32, y: f32 },
    PointerLeave,
    PointerMotion { x: f32, y: f32 },
    /// The pointer is locked (`zwp_relative_pointer_v1`, raw `dx_unaccel` / `dy_unaccel`): its movement in window pixels, positive = right / down.
    /// Also derived from the positions where the compositor cannot lock the pointer (the system decides what to do with it).
    RelativeMotion { dx: f32, dy: f32 },
    /// The compositor locked the pointer to the window (`true`) or gave it back (`false`).
    PointerLock { locked: bool },
    /// `button` is the Linux `BTN_*` code (`BTN_LEFT` 0x110, `BTN_RIGHT` 0x111, `BTN_MIDDLE` 0x112, `BTN_SIDE` 0x113, `BTN_EXTRA` 0x114).
    PointerButton { button: u32, pressed: bool },
    /// Detents: `v` > 0 scrolls down (content moves up), `h` > 0 scrolls right.
    Scroll { v: f32, h: f32 },
    TouchDown { id: i32, x: f32, y: f32 },
    TouchMotion { id: i32, x: f32, y: f32 },
    TouchUp { id: i32 },
    /// End of a group of touch events (`wl_touch.frame`).
    TouchFrame,
    TouchCancel,
    /// The window got the keyboard focus (`held`: the evdev codes already down).
    KeyboardEnter { held: Vec<u32> },
    /// The window lost it: release everything.
    KeyboardLeave,
    /// `scancode` = the evdev key code (`KEY_A` = 30).
    Key { scancode: u32, pressed: bool },
    /// Text committed by the compositor's input method.
    Text(String),
    /// The text input asked to delete text around the cursor (`before`, `after` in bytes).
    DeleteSurrounding { before: u32, after: u32 },
}

/// The system's end of the input path. Called on the dispatch thread: return quickly, never call back into this crate.
pub trait InputSink: Send + Sync {
    /// `time_ms` is the compositor's event time (`CLOCK_MONOTONIC` milliseconds in practice; 0 when the event has none).
    fn input(&self, task: i32, time_ms: u32, event: InputEvent);
}

/// Pending axis state between two `wl_pointer.frame`s.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct AxisAcc {
    /// continuous value (Wayland units, 10 = one detent) per axis: [vertical, horizontal]
    pub(crate) cont: [f64; 2],
    /// wheel detents x120 per axis (`axis_value120`), or `axis_discrete` x120
    pub(crate) v120: [i32; 2],
    pub(crate) seen: bool,
}

impl AxisAcc {
    /// The scroll of the frame in detents (down / right positive), `None` when nothing moved.
    pub(crate) fn take(&mut self) -> Option<(f32, f32)> {
        let a = std::mem::take(self);
        if !a.seen {
            return None;
        }
        let d = |i: usize| -> f32 {
            if a.v120[i] != 0 {
                a.v120[i] as f32 / 120.0
            } else {
                (a.cont[i] / 10.0) as f32
            }
        };
        let (v, h) = (d(0), d(1));
        (v != 0.0 || h != 0.0).then_some((v, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_beats_continuous_and_empty_frames_are_dropped() {
        let mut a = AxisAcc::default();
        assert_eq!(a.take(), None);
        a.seen = true;
        a.cont[0] = 15.0;
        a.v120[0] = 120;
        assert_eq!(a.take(), Some((1.0, 0.0)));
        a.seen = true;
        a.cont[1] = -5.0;
        assert_eq!(a.take(), Some((0.0, -0.5)));
        a.seen = true; // axis_stop: seen but nothing moved
        assert_eq!(a.take(), None);
    }
}
