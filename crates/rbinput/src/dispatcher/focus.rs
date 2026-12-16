//! Which window has input focus on each display (`FocusResolver.cpp`).
//!
//! The WM requests focus for a window token (`set_focused_window`); the resolver grants it only
//! while that window is focusable and visible, remembers the request while it is not, and
//! re-resolves whenever the window list changes (`set_input_windows`). A window may hand focus to
//! another via `focus_transfer_target` (cycles are broken).

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::entry::Token;
use crate::event::DisplayId;
use crate::window::{InputConfig, WindowInfo};

/// `gui::FocusRequest`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusRequest {
    pub token: Token,
    pub window_name: String,
    pub display_id: DisplayId,
}

/// `FocusResolver::Focusability`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focusability {
    Ok,
    NoWindow,
    NotFocusable,
    NotVisible,
}

/// A focus transition (`FocusResolver::FocusChanges`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusChanges {
    pub old_focus: Option<Token>,
    pub new_focus: Option<Token>,
    pub display_id: DisplayId,
    pub reason: String,
}

#[derive(Default, Debug)]
pub struct FocusResolver {
    focused_by_display: BTreeMap<DisplayId, (String, Token)>,
    request_by_display: BTreeMap<DisplayId, FocusRequest>,
    last_result_by_display: BTreeMap<DisplayId, Focusability>,
}

impl FocusResolver {
    pub fn focused_window_token(&self, display: DisplayId) -> Option<Token> {
        self.focused_by_display.get(&display).map(|(_, t)| *t)
    }
    pub fn focus_request(&self, display: DisplayId) -> Option<&FocusRequest> {
        self.request_by_display.get(&display)
    }
    pub fn last_result(&self, display: DisplayId) -> Option<Focusability> {
        self.last_result_by_display.get(&display).copied()
    }

    /// `setInputWindows`: the window list changed; keep or move or drop focus.
    pub fn set_input_windows(&mut self, display: DisplayId, windows: &[Rc<WindowInfo>]) -> Option<FocusChanges> {
        let mut remove_reason = String::new();
        let request = self.request_by_display.get(&display).cloned();
        let current = self.focused_window_token(display);
        if let Some(req) = request {
            let (result, resolved) = Self::resolved_focus_window(req.token, windows);
            if result == Focusability::Ok && resolved.as_ref().and_then(|w| w.token) == current {
                return None;
            }
            let previous = self.last_result_by_display.get(&display).copied().unwrap_or(Focusability::Ok);
            self.last_result_by_display.insert(display, result);
            if result == Focusability::Ok {
                let w = resolved.expect("resolved focus window");
                return self.update_focused_window(
                    display,
                    &format!("Window became focusable. Previous reason: {previous:?}"),
                    w.token,
                    &w.name,
                );
            }
            remove_reason = format!("{result:?}");
        }
        // The focused window is no longer focusable and there is nothing suitable to grant.
        self.update_focused_window(display, &remove_reason, None, "")
    }

    /// `setFocusedWindow`
    pub fn set_focused_window(&mut self, request: FocusRequest, windows: &[Rc<WindowInfo>]) -> Option<FocusChanges> {
        let display = request.display_id;
        let current = self.focused_window_token(display);
        if current == Some(request.token) {
            return None;
        }
        let (result, resolved) = Self::resolved_focus_window(request.token, windows);
        self.request_by_display.insert(display, request);
        self.last_result_by_display.insert(display, result);
        if result == Focusability::Ok {
            let w = resolved.expect("resolved focus window");
            return self.update_focused_window(display, "setFocusedWindow", w.token, &w.name);
        }
        // Not focusable now: wait for it, but take focus away from the current window so events
        // queue up for the future focus.
        self.update_focused_window(display, &format!("Waiting for window because {result:?}"), None, "")
    }

    fn resolved_focus_window(token: Token, windows: &[Rc<WindowInfo>]) -> (Focusability, Option<Rc<WindowInfo>>) {
        let mut candidate = Some(token);
        let mut found: Option<Rc<WindowInfo>> = None;
        let mut reached: BTreeSet<Token> = BTreeSet::new();
        while let Some(c) = candidate {
            if !reached.insert(c) {
                break;
            }
            let (res, w) = Self::is_token_focusable(c, windows);
            if res == Focusability::Ok {
                let w = w.expect("focusable window");
                candidate = w.focus_transfer_target;
                found = Some(w);
            } else {
                if found.is_none() {
                    return (res, None);
                }
                break;
            }
        }
        match found {
            Some(w) => (Focusability::Ok, Some(w)),
            None => (Focusability::NoWindow, None),
        }
    }

    fn is_token_focusable(token: Token, windows: &[Rc<WindowInfo>]) -> (Focusability, Option<Rc<WindowInfo>>) {
        let mut all_focusable = true;
        let mut found = false;
        let mut visible: Option<Rc<WindowInfo>> = None;
        for w in windows {
            if w.token != Some(token) {
                continue;
            }
            found = true;
            if !w.input_config.test(InputConfig::NOT_VISIBLE) {
                visible = Some(w.clone());
            }
            if w.input_config.test(InputConfig::NOT_FOCUSABLE) {
                all_focusable = false;
                break;
            }
        }
        if !found {
            return (Focusability::NoWindow, None);
        }
        if !all_focusable {
            return (Focusability::NotFocusable, None);
        }
        match visible {
            None => (Focusability::NotVisible, None),
            Some(w) => (Focusability::Ok, Some(w)),
        }
    }

    fn update_focused_window(
        &mut self,
        display: DisplayId,
        reason: &str,
        new_focus: Option<Token>,
        name: &str,
    ) -> Option<FocusChanges> {
        let old = self.focused_window_token(display);
        if new_focus == old {
            return None;
        }
        match new_focus {
            Some(t) => {
                self.focused_by_display.insert(display, (name.to_string(), t));
            }
            None => {
                self.focused_by_display.remove(&display);
            }
        }
        Some(FocusChanges { old_focus: old, new_focus, display_id: display, reason: reason.to_string() })
    }

    pub fn display_removed(&mut self, display: DisplayId) {
        self.request_by_display.remove(&display);
        self.last_result_by_display.remove(&display);
        self.focused_by_display.remove(&display);
    }
}
