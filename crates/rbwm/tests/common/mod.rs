#![allow(dead_code)]
//! Shared fixtures: a OnePlus-6T-like phone (1080x2340 @ 420dpi, small notch, status bar 88px,
//! gesture handle 56px) and helpers to drive app windows through their lifecycle.

use rbwm::consts::*;
use rbwm::insets::{CutoutSide, DisplayCutout};
use rbwm::*;

pub const W: i32 = 1080;
pub const H: i32 = 2340;
pub const STATUS_H: i32 = 88;
pub const NAV_H: i32 = 56;
pub const NOTCH_H: i32 = 80;

pub fn phone_spec() -> DisplaySpec {
    let mut s = DisplaySpec::builtin(W, H, 420);
    s.cutout = DisplayCutout::from_bounds(W, H, vec![(CutoutSide::Top, Rect::new(459, 0, 621, NOTCH_H))]);
    s.corner_radii = [60, 60, 60, 60];
    s
}

pub fn phone() -> WindowManager {
    let mut wm = WindowManager::new(phone_spec());
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, STATUS_H)), true);
    wm.set_system_bar(0, SystemBarKind::Navigation, Some(Rect::new(0, H - NAV_H, W, H)), true);
    wm.take_effects();
    wm
}

pub fn phone_no_bars() -> WindowManager {
    let mut wm = WindowManager::new(phone_spec());
    wm.take_effects();
    wm
}

pub const APP_SESSION: SessionId = SessionId(1);
pub const SYS_SESSION: SessionId = SessionId(2);
pub const APP_UID: i32 = 10100;
pub const IME_UID: i32 = 10200;

pub fn open_sessions(wm: &mut WindowManager) {
    wm.open_session(APP_SESSION, CallerInfo::app(APP_UID, 4242, "com.example.app"));
    wm.open_session(SYS_SESSION, CallerInfo::privileged(1000, 777, "android"));
}

/// Creates a fullscreen task with one visible activity token and returns (task, token).
pub fn fullscreen_task(wm: &mut WindowManager, id: i32, token: u64) -> (TaskId, TokenId) {
    let i = wm.display_info(0).unwrap();
    let task = TaskInfo::fullscreen(id, 0, Rect::new(0, 0, i.logical_width, i.logical_height));
    wm.set_task(task).unwrap();
    let t = TokenId(token);
    wm.add_app_token(t, AppTokenInfo::new(id, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(t, true);
    (TaskId(id), t)
}

/// The main window of a normal (non-floating) activity as `PhoneWindow.generateLayout` makes it:
/// `FLAG_LAYOUT_IN_SCREEN | FLAG_LAYOUT_INSET_DECOR`, no fit-insets types/sides.
pub fn app_attrs(token: TokenId) -> LayoutParams {
    let mut a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION).with_token(token).with_package("com.example.app").with_title("Main");
    a.flags |= flag::LAYOUT_IN_SCREEN | flag::LAYOUT_INSET_DECOR;
    a.fit_insets_types = 0;
    a.fit_insets_sides = 0;
    a
}

/// A floating dialog window as `Dialog`/`AlertDialog` produce it (wrap content, centered).
pub fn dialog_attrs(token: TokenId) -> LayoutParams {
    let mut a = LayoutParams::new(wtype::TYPE_APPLICATION).with_token(token).with_package("com.example.app").with_title("Dialog");
    a.width = WRAP_CONTENT;
    a.height = WRAP_CONTENT;
    a.gravity = rbwm::geom::gravity::CENTER;
    a.flags |= flag::DIM_BEHIND;
    a
}

/// Adds a window and runs relayout + finishDrawing like `ViewRootImpl.setView` +
/// `performTraversals` do. Returns the relayout result.
pub fn show_window(wm: &mut WindowManager, session: SessionId, client: u64, attrs: LayoutParams) -> RelayoutResult {
    let res = wm.add_window(session, AddWindowRequest::new(client, attrs.clone())).unwrap();
    assert!(res.code >= 0, "add failed: {}", res.code);
    let r = wm.relayout(session, WindowId(client), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    wm.finish_drawing(session, WindowId(client), 0, false);
    r
}

pub fn effects_matching<F: Fn(&Effect) -> bool>(effects: &[Effect], f: F) -> Vec<Effect> {
    effects.iter().filter(|e| f(e)).cloned().collect()
}

pub fn count<F: Fn(&Effect) -> bool>(effects: &[Effect], f: F) -> usize {
    effects.iter().filter(|e| f(e)).count()
}

pub const IME_SESSION: SessionId = SessionId(3);
pub const IME_TOKEN: TokenId = TokenId(900);

/// Registers the IME token + session and adds+shows an IME window of `height` px at the bottom
/// (attributes as `InputMethodService` builds them). Returns the IME window id.
pub fn show_ime_window(wm: &mut WindowManager, client: u64, height: i32) -> WindowId {
    use rbwm::geom::gravity;
    let priv_caller = CallerInfo::privileged(IME_UID, 555, "com.example.ime");
    wm.open_session(IME_SESSION, priv_caller.clone());
    wm.add_window_token(&priv_caller, IME_TOKEN, wtype::TYPE_INPUT_METHOD, 0).unwrap();
    let mut a = LayoutParams::new(wtype::TYPE_INPUT_METHOD).with_token(IME_TOKEN).with_package("com.example.ime").with_title("InputMethod");
    a.flags |= flag::NOT_FOCUSABLE | flag::LAYOUT_IN_SCREEN | flag::LAYOUT_INSET_DECOR;
    a.gravity = gravity::BOTTOM;
    a.width = MATCH_PARENT;
    a.height = WRAP_CONTENT;
    a.fit_insets_types = itype::STATUS_BARS | itype::NAVIGATION_BARS;
    a.fit_insets_sides = side::ALL & !side::BOTTOM;
    let r = wm.add_window(IME_SESSION, AddWindowRequest::new(client, a.clone())).unwrap();
    assert!(r.code >= 0, "ime add failed {}", r.code);
    wm.relayout(IME_SESSION, WindowId(client), Some(a), W, height, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    wm.finish_drawing(IME_SESSION, WindowId(client), 0, false);
    WindowId(client)
}
