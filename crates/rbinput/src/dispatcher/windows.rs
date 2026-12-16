//! The dispatcher's view of windows and displays (`DispatcherWindowInfo` in InputDispatcher.h):
//! per-display window lists in z-order (front to back), display transforms, and the hit-test and
//! occlusion rules.

use std::collections::BTreeMap;
use std::rc::Rc;

use super::entry::Token;
use crate::consts::*;
use crate::event::*;
use crate::geom::Transform;
use crate::window::*;

#[derive(Debug)]
pub struct WindowStore {
    by_display: BTreeMap<DisplayId, Vec<Rc<WindowInfo>>>,
    display_infos: BTreeMap<DisplayId, DisplayInfo>,
    /// `mMaximumObscuringOpacityForTouch` (Settings.Global default 0.8 applied by InputManagerService)
    pub max_obscuring_opacity_for_touch: f32,
}

impl Default for WindowStore {
    fn default() -> Self {
        WindowStore {
            by_display: BTreeMap::new(),
            display_infos: BTreeMap::new(),
            max_obscuring_opacity_for_touch: 0.8,
        }
    }
}

/// Result of `computeTouchOcclusionInfo`.
#[derive(Clone, Debug, Default)]
pub struct TouchOcclusionInfo {
    pub has_blocking_occlusion: bool,
    pub obscuring_opacity: f32,
    pub obscuring_uid: Option<i32>,
    pub obscuring_package: String,
}

impl WindowStore {
    pub fn windows_for_display(&self, display: DisplayId) -> &[Rc<WindowInfo>] {
        self.by_display.get(&display).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn set_windows_for_display(&mut self, display: DisplayId, windows: Vec<Rc<WindowInfo>>) {
        if windows.is_empty() {
            self.by_display.remove(&display);
        } else {
            self.by_display.insert(display, windows);
        }
    }
    pub fn remove_display(&mut self, display: DisplayId) {
        self.by_display.remove(&display);
    }
    pub fn display_ids(&self) -> Vec<DisplayId> {
        self.by_display.keys().copied().collect()
    }
    pub fn set_display_info(&mut self, info: DisplayInfo) {
        self.display_infos.insert(info.display_id, info);
    }
    pub fn set_display_infos(&mut self, infos: Vec<DisplayInfo>) {
        self.display_infos.clear();
        for i in infos {
            self.display_infos.insert(i.display_id, i);
        }
    }
    pub fn display_transform(&self, display: DisplayId) -> Transform {
        self.display_infos.get(&display).map(|d| d.transform).unwrap_or(Transform::IDENTITY)
    }
    pub fn all_windows(&self) -> impl Iterator<Item = &Rc<WindowInfo>> {
        self.by_display.values().flat_map(|v| v.iter())
    }

    pub fn find_window_by_id(&self, id: i32) -> Option<Rc<WindowInfo>> {
        self.all_windows().find(|w| w.id == id).cloned()
    }

    /// `findWindowHandle(token, displayId?)`: the first window with this connection token.
    pub fn find_window_by_token(&self, token: Token, display: Option<DisplayId>) -> Option<Rc<WindowInfo>> {
        match display {
            Some(d) => self.windows_for_display(d).iter().find(|w| w.token == Some(token)).cloned(),
            None => self.all_windows().find(|w| w.token == Some(token)).cloned(),
        }
    }

    /// `isWindowPresent`: same id and same token.
    pub fn is_window_present(&self, id: i32, token: Option<Token>) -> bool {
        self.all_windows().any(|w| w.id == id && w.token == token)
    }

    /// `windowAcceptsTouchAt`: visible, touchable (or a stylus interceptor for stylus), and the
    /// point is inside the touchable region, evaluated in the *logical display* space (so that
    /// right/bottom edges are right under rotation).
    pub fn window_accepts_touch_at(&self, w: &WindowInfo, display: DisplayId, x: f32, y: f32, is_stylus: bool) -> bool {
        if w.display_id != display || w.input_config.test(InputConfig::NOT_VISIBLE) {
            return false;
        }
        let can_intercept = is_stylus && w.intercepts_stylus();
        if w.input_config.test(InputConfig::NOT_TOUCHABLE) && !can_intercept {
            return false;
        }
        let dt = self.display_transform(w.display_id);
        let region = dt.apply_region(&w.touchable_region);
        let (px, py) = dt.apply(x, y);
        region.contains(px.floor() as i32, py.floor() as i32)
    }

    /// `findTouchedWindowAt`: the topmost non-spy window that accepts a touch at `(x, y)`.
    pub fn find_touched_window_at(
        &self,
        display: DisplayId,
        x: f32,
        y: f32,
        is_stylus: bool,
        ignore_token: Option<Token>,
    ) -> Option<Rc<WindowInfo>> {
        for w in self.windows_for_display(display) {
            if ignore_token.is_some() && w.token == ignore_token {
                continue;
            }
            if !w.is_spy() && self.window_accepts_touch_at(w, display, x, y, is_stylus) {
                return Some(w.clone());
            }
        }
        None
    }

    /// `findTouchedSpyWindowsAt`: spy windows above the first touched non-spy window.
    pub fn find_touched_spy_windows_at(&self, display: DisplayId, x: f32, y: f32, is_stylus: bool) -> Vec<Rc<WindowInfo>> {
        let mut spies = Vec::new();
        for w in self.windows_for_display(display) {
            if !self.window_accepts_touch_at(w, display, x, y, is_stylus) {
                continue;
            }
            if !w.is_spy() {
                return spies;
            }
            spies.push(w.clone());
        }
        spies
    }

    /// `windowOccludesTouchAt`: frame hit test in logical display space.
    fn window_occludes_touch_at(&self, w: &WindowInfo, display: DisplayId, x: f32, y: f32) -> bool {
        if w.display_id != display {
            return false;
        }
        let dt = self.display_transform(display);
        let frame = dt.apply_rect(&w.frame);
        let (px, py) = dt.apply(x, y);
        let (px, py) = (px.floor() as i32, py.floor() as i32);
        px >= frame.left && px < frame.right && py >= frame.top && py < frame.bottom
    }

    /// `canBeObscuredBy`
    fn can_be_obscured_by(window: &WindowInfo, other: &WindowInfo) -> bool {
        if window.token == other.token {
            return false;
        }
        if other.input_config.test(InputConfig::NOT_VISIBLE) {
            return false;
        }
        if other.alpha == 0.0 && other.input_config.test(InputConfig::NOT_TOUCHABLE) {
            return false;
        }
        if window.owner_uid == other.owner_uid {
            return false;
        }
        if other.input_config.test(InputConfig::TRUSTED_OVERLAY) {
            return false;
        }
        if other.display_id != window.display_id {
            return false;
        }
        true
    }

    fn same_application_token(a: &WindowInfo, b: &WindowInfo) -> bool {
        match (a.application_token(), b.application_token()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        }
    }

    /// `computeTouchOcclusionInfo`
    pub fn compute_touch_occlusion_info(&self, window: &WindowInfo, x: f32, y: f32) -> TouchOcclusionInfo {
        let display = window.display_id;
        let mut info = TouchOcclusionInfo::default();
        let mut opacity_by_uid: BTreeMap<i32, f32> = BTreeMap::new();
        for other in self.windows_for_display(display) {
            if other.id == window.id {
                break; // all following windows are below
            }
            if Self::can_be_obscured_by(window, other)
                && self.window_occludes_touch_at(other, display, x, y)
                && !Self::same_application_token(window, other)
            {
                match other.touch_occlusion_mode {
                    TouchOcclusionMode::BlockUntrusted => {
                        info.has_blocking_occlusion = true;
                        info.obscuring_uid = Some(other.owner_uid);
                        info.obscuring_package = other.package_name.clone();
                        break;
                    }
                    TouchOcclusionMode::UseOpacity => {
                        let uid = other.owner_uid;
                        let mut op = opacity_by_uid.get(&uid).copied().unwrap_or(0.0);
                        op = 1.0 - (1.0 - op) * (1.0 - other.alpha);
                        opacity_by_uid.insert(uid, op);
                        if op > info.obscuring_opacity {
                            info.obscuring_opacity = op;
                            info.obscuring_uid = Some(uid);
                            info.obscuring_package = other.package_name.clone();
                        }
                    }
                    TouchOcclusionMode::Allow => {}
                }
            }
        }
        info
    }

    /// `isTouchTrusted`
    pub fn is_touch_trusted(&self, o: &TouchOcclusionInfo) -> bool {
        if o.has_blocking_occlusion {
            return false;
        }
        o.obscuring_opacity <= self.max_obscuring_opacity_for_touch
    }

    /// `isWindowObscuredAtPoint`
    pub fn is_window_obscured_at_point(&self, window: &WindowInfo, x: f32, y: f32) -> bool {
        let display = window.display_id;
        for other in self.windows_for_display(display) {
            if other.id == window.id {
                break;
            }
            if Self::can_be_obscured_by(window, other) && self.window_occludes_touch_at(other, display, x, y) {
                return true;
            }
        }
        false
    }

    /// `isWindowObscured`: any window above that overlaps this window's frame.
    pub fn is_window_obscured(&self, window: &WindowInfo) -> bool {
        for other in self.windows_for_display(window.display_id) {
            if other.id == window.id {
                break;
            }
            if Self::can_be_obscured_by(window, other) && other.frame.overlaps(&window.frame) {
                return true;
            }
        }
        false
    }

    /// `shouldDropInput`: DROP_INPUT, or DROP_INPUT_IF_OBSCURED while obscured.
    pub fn should_drop_input(&self, w: &WindowInfo) -> bool {
        w.input_config.test(InputConfig::DROP_INPUT)
            || (w.input_config.test(InputConfig::DROP_INPUT_IF_OBSCURED) && self.is_window_obscured(w))
    }
}

/// Window flags to input-target flags for `canReceiveForegroundTouches`.
pub fn can_receive_foreground_touches(w: &WindowInfo) -> bool {
    !w.input_config.test(InputConfig::NOT_TOUCHABLE) && !w.is_spy()
}

/// `resolveTouchedPosition`: where a pointer event is "pointing": the cursor for a mouse,
/// otherwise the action pointer.
pub fn resolve_touched_position(e: &MotionEvent) -> (f32, f32) {
    if is_from_source(e.source, AINPUT_SOURCE_MOUSE) && !e.x_cursor_position.is_nan() && !e.y_cursor_position.is_nan() {
        return (e.x_cursor_position, e.y_cursor_position);
    }
    let i = action_index(e.action).min(e.coords.len().saturating_sub(1));
    (e.coords[i].x(), e.coords[i].y())
}
