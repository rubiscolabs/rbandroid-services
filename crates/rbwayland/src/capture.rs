//! Pointer capture of a desktop window: when and where the compositor's pointer is locked for an Android window that called
//! `View.requestPointerCapture()` (SDL's relative mouse mode, every first-person game; docs/core/rbwayland.md "Pointer capture").
//!
//! This is the decision part, with no wire in it ([`Capture`] gets the facts and answers with [`Act`]s the presenter executes):
//!
//! * `want`: the task Android gave the capture to (the input source's `setPointerCapture`; the dispatcher already ended it when the
//!   focus moved to another Android window).
//! * the **lock** (`zwp_locked_pointer_v1`, persistent) exists only while all of this holds: the keyboard focus is in the task's window,
//!   the pointer is on the window's CONTENT (never on the title bar, a border or a button: those stay the desktop's, they are never
//!   captured), and the user has not suspended the capture. A compositor that deactivates the lock by itself (`unlocked`) is not asked
//!   again until the next focus event (a compositor that refuses must not be asked in a loop).
//! * **suspend** (the escape for an app that does not let go, `Ctrl+Alt+G`, or any change of the desktop's focus does it by losing the keyboard
//!   focus): the pointer is the desktop's again, Android still has the capture (it is not told: SDL asks again only when its window gets the
//!   focus, which did not change). The next press on the content locks again; that press does not reach the app.

/// What the presenter has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// `zwp_pointer_constraints_v1.lock_pointer` on the toplevel surface of this task
    Lock(i32),
    /// destroy the `zwp_locked_pointer_v1` (the pointer is the compositor's again)
    Unlock,
    /// `wl_pointer.set_cursor(null)`
    HideCursor,
    /// the cursor of the place under the pointer comes back
    ShowCursor,
    /// tell the system: the pointer of this task is locked / free
    State(i32, bool),
}

/// The facts the decision needs, from the presenter's input state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// the task whose window has the keyboard focus
    pub kb: Option<i32>,
    /// the task whose Android content the pointer is over (not its decoration)
    pub content: Option<i32>,
    /// the compositor offers `zwp_pointer_constraints_v1`
    pub can_lock: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Lock {
    #[default]
    None,
    /// requested, the compositor has not said `locked` yet
    Requested(i32),
    Active(i32),
}

#[derive(Debug, Default)]
pub(crate) struct Capture {
    want: Option<i32>,
    suspended: bool,
    lock: Lock,
    /// the compositor took the lock away: no new one until the next focus event
    blocked: bool,
    /// presses that resumed a suspended capture: their releases are not the app's
    swallow: u32,
}

impl Capture {
    /// The task Android gave the capture to.
    pub fn want(&self) -> Option<i32> {
        self.want
    }
    pub fn suspended(&self) -> bool {
        self.suspended
    }
    /// The lock is active on this task's window: motion comes as `relative_motion`.
    pub fn active(&self, task: i32) -> bool {
        self.lock == Lock::Active(task)
    }
    /// Android captures the pointer of `task`, but there is no compositor lock to carry it (the compositor has no pointer constraints, or the
    /// lock is not there yet): motion is derived from the positions.
    pub fn relative_fallback(&self, task: i32, f: Facts) -> bool {
        self.want == Some(task) && !self.suspended && !f.can_lock
    }

    /// `View.requestPointerCapture` (`Some`) / `releasePointerCapture` or a lost focus (`None`) of the Android side.
    pub fn set_want(&mut self, task: Option<i32>, f: Facts) -> Vec<Act> {
        self.want = task;
        self.suspended = false;
        self.blocked = false;
        self.swallow = 0;
        self.reconcile(f)
    }

    /// A focus event of the desktop (keyboard enter / leave, the pointer entered the window): a refusing compositor is asked again.
    pub fn focus_event(&mut self, f: Facts) -> Vec<Act> {
        self.blocked = false;
        self.reconcile(f)
    }

    /// Where the pointer is changed (content / decoration / outside): a lock follows it.
    pub fn moved(&mut self, f: Facts) -> Vec<Act> {
        self.reconcile(f)
    }

    /// `zwp_locked_pointer_v1.locked`
    pub fn locked(&mut self, f: Facts) -> Vec<Act> {
        match self.lock {
            Lock::Requested(t) => {
                self.lock = Lock::Active(t);
                let mut v = vec![Act::HideCursor, Act::State(t, true)];
                // everything may have changed while the compositor thought about it
                v.extend(self.reconcile(f));
                v
            }
            _ => Vec::new(),
        }
    }

    /// `zwp_locked_pointer_v1.unlocked`: the compositor deactivated the lock (a oneshot lock is dead, a persistent one may come back; we start a
    /// new one at the next focus event either way).
    pub fn unlocked(&mut self) -> Vec<Act> {
        let was = std::mem::take(&mut self.lock);
        self.blocked = true;
        match was {
            Lock::Active(t) => vec![Act::Unlock, Act::ShowCursor, Act::State(t, false)],
            Lock::Requested(_) => vec![Act::Unlock],
            Lock::None => Vec::new(),
        }
    }

    /// The user's escape: the pointer is the desktop's until the next press on the content.
    pub fn suspend(&mut self, f: Facts) -> Vec<Act> {
        if self.want.is_none() || self.suspended {
            return Vec::new();
        }
        self.suspended = true;
        self.reconcile(f)
    }

    /// A button went down on `task`'s window. `true` = the press is the capture's (it locks again) and must not reach the app.
    pub fn press(&mut self, task: i32, on_content: bool, f: Facts) -> (bool, Vec<Act>) {
        if self.want == Some(task) && self.suspended && on_content {
            self.suspended = false;
            self.blocked = false;
            self.swallow += 1;
            return (true, self.reconcile(f));
        }
        (false, Vec::new())
    }

    /// A button went up: `true` = it is the release of a press `press` took.
    pub fn release(&mut self) -> bool {
        if self.swallow > 0 {
            self.swallow -= 1;
            return true;
        }
        false
    }

    /// The window of `task` is going away (its lock goes with it, the presenter destroys the object first).
    pub fn window_gone(&mut self, task: i32) -> Vec<Act> {
        let mut v = Vec::new();
        if self.lock == Lock::Active(task) || self.lock == Lock::Requested(task) {
            v.push(Act::Unlock);
            if self.lock == Lock::Active(task) {
                v.push(Act::ShowCursor);
                v.push(Act::State(task, false));
            }
            self.lock = Lock::None;
        }
        if self.want == Some(task) {
            self.want = None;
            self.suspended = false;
            self.swallow = 0;
        }
        v
    }

    /// The compositor connection was lost: nothing locked any more, the capture Android has stays.
    pub fn connection_lost(&mut self) {
        self.lock = Lock::None;
        self.blocked = false;
        self.swallow = 0;
    }

    fn desired(&self, f: Facts) -> Option<i32> {
        let t = self.want?;
        (!self.suspended && !self.blocked && f.can_lock && f.kb == Some(t) && f.content == Some(t)).then_some(t)
    }

    fn reconcile(&mut self, f: Facts) -> Vec<Act> {
        let desired = self.desired(f);
        let mut v = Vec::new();
        match (self.lock, desired) {
            (Lock::None, Some(t)) => {
                self.lock = Lock::Requested(t);
                v.push(Act::Lock(t));
            }
            (Lock::Requested(a) | Lock::Active(a), d) if d != Some(a) => {
                let was_active = matches!(self.lock, Lock::Active(_));
                self.lock = Lock::None;
                v.push(Act::Unlock);
                if was_active {
                    v.push(Act::ShowCursor);
                    v.push(Act::State(a, false));
                }
                if let Some(t) = d {
                    self.lock = Lock::Requested(t);
                    v.push(Act::Lock(t));
                }
            }
            _ => {}
        }
        v
    }
}

/// The keys of the escape chord and the modifier state they need.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Chord {
    ctrl: u8,
    alt: u8,
    /// the `G` that triggered it is held: its release is not the app's
    swallow_g: bool,
}

const KEY_LEFTCTRL: u32 = 29;
const KEY_RIGHTCTRL: u32 = 97;
const KEY_LEFTALT: u32 = 56;
const KEY_RIGHTALT: u32 = 100;
const KEY_G: u32 = 34;

impl Chord {
    /// A key event; `true` = the chord completed (`Ctrl+Alt+G`) and the key is not the app's. `armed`: somebody wants the chord (a capture).
    pub fn key(&mut self, scancode: u32, pressed: bool, armed: bool) -> bool {
        match scancode {
            KEY_LEFTCTRL | KEY_RIGHTCTRL => {
                let bit = if scancode == KEY_LEFTCTRL { 1 } else { 2 };
                if pressed { self.ctrl |= bit } else { self.ctrl &= !bit }
            }
            KEY_LEFTALT | KEY_RIGHTALT => {
                let bit = if scancode == KEY_LEFTALT { 1 } else { 2 };
                if pressed { self.alt |= bit } else { self.alt &= !bit }
            }
            KEY_G if pressed && armed && self.ctrl != 0 && self.alt != 0 => {
                self.swallow_g = true;
                return true;
            }
            KEY_G if !pressed && self.swallow_g => {
                self.swallow_g = false;
                return true;
            }
            _ => {}
        }
        false
    }
    /// The window lost the keyboard focus: nothing is held any more.
    pub fn reset(&mut self) {
        *self = Chord::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(kb: Option<i32>, content: Option<i32>) -> Facts {
        Facts { kb, content, can_lock: true }
    }

    #[test]
    fn locks_when_android_wants_it_and_the_pointer_is_on_the_content() {
        let mut c = Capture::default();
        // nobody is there yet: wanted, not locked
        assert_eq!(c.set_want(Some(7), f(None, None)), vec![]);
        // the keyboard is in the window but the pointer is on the title bar: still nothing (the decoration is never captured)
        assert_eq!(c.focus_event(f(Some(7), None)), vec![]);
        // the pointer reaches the content: lock
        assert_eq!(c.moved(f(Some(7), Some(7))), vec![Act::Lock(7)]);
        assert!(!c.active(7));
        assert_eq!(c.locked(f(Some(7), Some(7))), vec![Act::HideCursor, Act::State(7, true)]);
        assert!(c.active(7));
        // a lock stays while nothing changes
        assert_eq!(c.moved(f(Some(7), Some(7))), vec![]);
    }

    #[test]
    fn pointer_on_a_border_or_the_keyboard_going_away_frees_the_pointer() {
        let mut c = Capture::default();
        c.set_want(Some(7), f(Some(7), Some(7)));
        c.locked(f(Some(7), Some(7)));
        assert_eq!(c.moved(f(Some(7), None)), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert_eq!(c.moved(f(Some(7), Some(7))), vec![Act::Lock(7)]);
        c.locked(f(Some(7), Some(7)));
        // alt-tab: the keyboard leaves, the capture is still Android's, the lock is gone, it comes back on refocus ("re-lock on refocus")
        assert_eq!(c.focus_event(f(None, Some(7))), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert_eq!(c.want(), Some(7));
        assert_eq!(c.focus_event(f(Some(7), Some(7))), vec![Act::Lock(7)]);
    }

    #[test]
    fn android_releasing_unlocks_and_another_window_never_gets_the_lock() {
        let mut c = Capture::default();
        c.set_want(Some(7), f(Some(7), Some(7)));
        c.locked(f(Some(7), Some(7)));
        // the pointer / keyboard are in window 8 (not the capture's): nothing locks there
        assert_eq!(c.moved(f(Some(8), Some(8))), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert_eq!(c.moved(f(Some(8), Some(8))), vec![]);
        // Android releases (the dispatcher's focus rule or `releasePointerCapture`)
        assert_eq!(c.set_want(None, f(Some(8), Some(8))), vec![]);
        c.set_want(Some(8), f(Some(8), Some(8)));
        c.locked(f(Some(8), Some(8)));
        assert_eq!(c.set_want(None, f(Some(8), Some(8))), vec![Act::Unlock, Act::ShowCursor, Act::State(8, false)]);
    }

    #[test]
    fn a_compositor_that_unlocks_is_not_asked_in_a_loop() {
        let mut c = Capture::default();
        c.set_want(Some(7), f(Some(7), Some(7)));
        c.locked(f(Some(7), Some(7)));
        assert_eq!(c.unlocked(), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert_eq!(c.moved(f(Some(7), Some(7))), vec![], "blocked until a focus event");
        assert_eq!(c.focus_event(f(Some(7), Some(7))), vec![Act::Lock(7)], "oneshot lock: a new one on refocus");
        // refused while requested
        assert_eq!(c.unlocked(), vec![Act::Unlock]);
    }

    #[test]
    fn escape_chord_suspends_and_a_click_on_the_content_locks_again_without_reaching_the_app() {
        let mut c = Capture::default();
        c.set_want(Some(7), f(Some(7), Some(7)));
        c.locked(f(Some(7), Some(7)));
        assert_eq!(c.suspend(f(Some(7), Some(7))), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert!(c.suspended());
        assert_eq!(c.want(), Some(7), "Android keeps its capture");
        // focus events do not lock while suspended
        assert_eq!(c.focus_event(f(Some(7), Some(7))), vec![]);
        // a press on the title bar is the desktop's
        assert_eq!(c.press(7, false, f(Some(7), None)), (false, vec![]));
        assert!(!c.release());
        // a press on the content resumes and is swallowed with its release
        let (swallow, acts) = c.press(7, true, f(Some(7), Some(7)));
        assert!(swallow);
        assert_eq!(acts, vec![Act::Lock(7)]);
        assert!(c.release());
        assert!(!c.release());
        assert!(!c.suspended());
    }

    #[test]
    fn no_pointer_constraints_means_no_lock_but_a_relative_fallback() {
        let mut c = Capture::default();
        let nf = Facts { kb: Some(7), content: Some(7), can_lock: false };
        assert_eq!(c.set_want(Some(7), nf), vec![]);
        assert!(c.relative_fallback(7, nf));
        assert!(!c.relative_fallback(8, nf));
        assert!(!c.relative_fallback(7, f(Some(7), Some(7))));
    }

    #[test]
    fn closing_the_window_drops_lock_and_capture() {
        let mut c = Capture::default();
        c.set_want(Some(7), f(Some(7), Some(7)));
        c.locked(f(Some(7), Some(7)));
        assert_eq!(c.window_gone(7), vec![Act::Unlock, Act::ShowCursor, Act::State(7, false)]);
        assert_eq!(c.want(), None);
        assert_eq!(c.moved(f(Some(7), Some(7))), vec![]);
        // a window that is not the capture's changes nothing
        c.set_want(Some(7), f(None, None));
        assert_eq!(c.window_gone(9), vec![]);
        assert_eq!(c.want(), Some(7));
    }

    #[test]
    fn chord_needs_ctrl_alt_g_and_only_when_armed() {
        let mut k = Chord::default();
        assert!(!k.key(34, true, true), "G alone is the app's");
        assert!(!k.key(34, false, true));
        k.key(29, true, true);
        assert!(!k.key(34, true, true), "ctrl alone is not it");
        k.key(34, false, true);
        k.key(56, true, true);
        assert!(!k.key(34, true, false), "nobody wants it");
        k.key(34, false, false);
        assert!(k.key(34, true, true), "ctrl + alt + g");
        assert!(k.key(34, false, true), "its release is swallowed too");
        assert!(!k.key(34, false, true));
        k.key(29, false, true);
        assert!(!k.key(34, true, true));
        k.key(34, false, true);
        // right ctrl and right alt count
        k.key(97, true, true);
        k.key(100, true, true);
        assert!(k.key(34, true, true));
        k.reset();
        k.key(34, false, true);
        assert!(!k.key(34, true, true));
    }
}
