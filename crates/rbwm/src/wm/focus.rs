//! Window ordering and focus: `DisplayContent.findFocusedWindow`, `WindowState.canReceiveKeys`,
//! IME layering/target eligibility, `WindowManagerService.updateFocusedWindowLocked`.

use super::*;
use crate::consts::*;

/// `WindowManagerPolicy.getWindowLayerFromTypeLw` (approximate relative order; the app layer is 2,
/// everything above is a system window).
pub(crate) fn type_layer(t: i32) -> i32 {
    use wtype::*;
    match t {
        1..=99 => 2,
        TYPE_WALLPAPER => 1,
        TYPE_PRESENTATION | TYPE_PRIVATE_PRESENTATION | TYPE_DOCK_DIVIDER | TYPE_QS_DIALOG => 2,
        TYPE_PHONE => 3,
        TYPE_SEARCH_BAR | TYPE_VOICE_INTERACTION_STARTING => 4,
        TYPE_VOICE_INTERACTION => 5,
        TYPE_INPUT_CONSUMER => 6,
        TYPE_SYSTEM_DIALOG => 7,
        TYPE_TOAST => 8,
        TYPE_PRIORITY_PHONE => 9,
        TYPE_SYSTEM_ALERT => 10,
        TYPE_APPLICATION_OVERLAY => 11,
        TYPE_INPUT_METHOD | TYPE_INPUT_METHOD_DIALOG => 12,
        TYPE_STATUS_BAR | TYPE_STATUS_BAR_PANEL | TYPE_STATUS_BAR_SUB_PANEL | TYPE_STATUS_BAR_ADDITIONAL | TYPE_NAVIGATION_BAR | TYPE_NAVIGATION_BAR_PANEL => 20,
        TYPE_NOTIFICATION_SHADE => 21,
        TYPE_KEYGUARD | TYPE_KEYGUARD_DIALOG => 22,
        TYPE_SYSTEM_OVERLAY | TYPE_SECURE_SYSTEM_OVERLAY => 23,
        TYPE_SYSTEM_ERROR => 25,
        TYPE_DRAG | TYPE_SCREENSHOT => 26,
        TYPE_POINTER => 30,
        _ => 12,
    }
}

/// `WindowState.mSubLayer` ordering of sub-window types.
fn sub_rank(t: i32) -> i32 {
    use wtype::*;
    match t {
        TYPE_APPLICATION_MEDIA => -2,
        TYPE_APPLICATION_MEDIA_OVERLAY => -1,
        TYPE_APPLICATION_PANEL | TYPE_APPLICATION_ATTACHED_DIALOG => 1,
        TYPE_APPLICATION_SUB_PANEL => 2,
        TYPE_APPLICATION_ABOVE_SUB_PANEL => 3,
        _ => 1,
    }
}

type ZKey = (i32, i64, i64, u64, i32, u64);

/// Added to the task rank of a pinned task: above any real position.
const PINNED_RANK_BASE: i64 = 1 << 40;

impl WindowManager {
    fn root_of<'a>(&'a self, w: &'a Window) -> &'a Window {
        let mut cur = w;
        while let Some(p) = cur.parent.and_then(|p| self.windows.get(&p)) {
            cur = p;
        }
        cur
    }

    /// Ordering key of a non-IME window.
    fn base_key(&self, w: &Window) -> ZKey {
        let root = self.root_of(w);
        let group = type_layer(root.attrs.type_);
        let (task_rank, act_rank) = match self.tokens.get(&root.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => {
                let mut rank = self.displays.get(&root.display).and_then(|dc| dc.task_order.iter().position(|t| *t == a.task)).map(|p| p as i64 + 1).unwrap_or(0);
                // the pinned (picture-in-picture) task is always on top of every other task (`WindowConfiguration.isAlwaysOnTop`)
                if self.tasks.get(&a.task).is_some_and(|t| t.info.windowing_mode == wmode::WINDOWING_MODE_PINNED) {
                    rank += PINNED_RANK_BASE;
                }
                (rank, a.order as i64)
            }
            None => (0, 0),
        };
        let sub = if w.id == root.id { 0 } else { sub_rank(w.attrs.type_) };
        // An activity's base application window is the bottom of its token, whenever it was added: a dialog an activity shows in
        // `onCreate` (the permission controller's role request) is added BEFORE the decor window, and must still be above it. Ordered by
        // add time alone the transparent decor window covered the dialog and took its touches.
        let seq = match self.tokens.get(&root.token) {
            Some(t) if t.activity.is_some() && root.attrs.type_ == wtype::TYPE_BASE_APPLICATION => {
                let first_other = t.windows.iter().filter(|id| **id != root.id).filter_map(|id| self.windows.get(id)).filter(|x| x.parent.is_none() && x.attrs.type_ != wtype::TYPE_APPLICATION_STARTING).map(|x| x.add_seq).min();
                match first_other {
                    Some(m) if m < root.add_seq => m.saturating_sub(1),
                    _ => root.add_seq,
                }
            }
            _ => root.add_seq,
        };
        (group, task_rank, act_rank, seq, sub, w.add_seq)
    }

    /// `DisplayContent.computeImeLayeringTarget`: the top window the IME is layered above.
    pub(crate) fn ime_layering_target(&self, d: DisplayId) -> Option<WindowId> {
        let mut best: Option<(ZKey, WindowId)> = None;
        for w in self.windows.values().filter(|w| w.display == d) {
            if !self.can_be_ime_target(w) {
                continue;
            }
            let k = self.base_key(w);
            if best.as_ref().is_none_or(|(bk, _)| k > *bk) {
                best = Some((k, w.id));
            }
        }
        best.map(|(_, id)| id)
    }

    pub(crate) fn is_ime_type(t: i32) -> bool {
        t == wtype::TYPE_INPUT_METHOD || t == wtype::TYPE_INPUT_METHOD_DIALOG
    }

    fn z_key(&self, w: &Window, ime_target_key: Option<ZKey>) -> ZKey {
        if Self::is_ime_type(self.root_of(w).attrs.type_) {
            let sub = if w.attrs.type_ == wtype::TYPE_INPUT_METHOD_DIALOG { 1 } else { 0 };
            return match ime_target_key {
                Some((g, t, _, _, _, _)) => (g, t, i64::MAX, u64::MAX, sub, w.add_seq),
                None => (12, 0, 0, 0, sub, w.add_seq),
            };
        }
        self.base_key(w)
    }

    /// All windows of a display, top-most first.
    pub(crate) fn z_order(&self, d: DisplayId) -> Vec<WindowId> {
        let target_key = self.ime_layering_target(d).and_then(|t| self.windows.get(&t)).map(|w| self.base_key(w));
        let mut v: Vec<(ZKey, WindowId)> = self.windows.values().filter(|w| w.display == d).map(|w| (self.z_key(w, target_key), w.id)).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().map(|(_, id)| id).collect()
    }

    /// `ActivityRecord.isVisibleRequested()` of the window's token (true for non-activity windows).
    pub(crate) fn token_visible_requested(&self, w: &Window) -> bool {
        match self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => a.visible_requested,
            None => true,
        }
    }

    /// `ActivityRecord.isVisible()` as opposed to `isVisibleRequested()`: what is on screen. An activity that was told to hide stays
    /// on screen while `closing` (see [`ActivityData::closing`]).
    pub(crate) fn token_shown(&self, w: &Window) -> bool {
        match self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => a.visible_requested || a.closing,
            None => true,
        }
    }

    fn parent_hidden(&self, w: &Window) -> bool {
        w.parent.and_then(|p| self.windows.get(&p)).is_some_and(|p| p.view_visibility != VIEW_VISIBLE || !p.policy_visible)
    }

    /// `WindowState.isVisibleRequestedOrAdding`.
    pub(crate) fn visible_requested_or_adding(&self, w: &Window) -> bool {
        (w.layer.is_some() || (!w.relayout_called && w.view_visibility == VIEW_VISIBLE))
            && w.policy_visible
            && !w.permanently_hidden
            && !self.parent_hidden(w)
            && self.token_visible_requested(w)
    }

    /// `WindowState.canReceiveKeys()`.
    pub(crate) fn can_receive_keys(&self, w: &Window) -> bool {
        // `WindowConfiguration.canReceiveKeys`: a window of the pinned (picture-in-picture) task is touchable but never focused
        self.visible_requested_or_adding(w)
            && w.view_visibility == VIEW_VISIBLE
            && (w.attrs.flags & flag::NOT_FOCUSABLE) == 0
            && self.window_windowing_mode(w) != wmode::WINDOWING_MODE_PINNED
    }

    /// `WindowState.canBeImeTarget()`.
    pub(crate) fn can_be_ime_target(&self, w: &Window) -> bool {
        if Self::is_ime_type(w.attrs.type_) {
            return false;
        }
        if self.window_windowing_mode(w) == wmode::WINDOWING_MODE_PINNED {
            return false;
        }
        // mayUseInputMethod: both NOT_FOCUSABLE and ALT_FOCUSABLE_IM set or both clear.
        let fl = w.attrs.flags & (flag::NOT_FOCUSABLE | flag::ALT_FOCUSABLE_IM);
        if fl != 0 && fl != (flag::NOT_FOCUSABLE | flag::ALT_FOCUSABLE_IM) && w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING {
            return false;
        }
        self.visible_requested_or_adding(w)
    }

    /// `DisplayContent.findFocusedWindow`.
    pub(crate) fn find_focused_window(&self, d: DisplayId) -> Option<WindowId> {
        let dc = self.displays.get(&d)?;
        let focused_app_key = dc
            .focused_app
            .and_then(|t| self.tokens.get(&t))
            .and_then(|t| t.activity.as_ref())
            .map(|a| (dc.task_order.iter().position(|t| *t == a.task).map(|p| p as i64 + 1).unwrap_or(0), a.order as i64));
        let focused_app_focusable = dc.focused_app.and_then(|t| self.tokens.get(&t)).and_then(|t| t.activity.as_ref()).is_some_and(|a| a.visible_requested);
        for id in self.z_order(d) {
            let w = &self.windows[&id];
            if !self.can_receive_keys(w) {
                continue;
            }
            if let (Some(fk), true) = (focused_app_key, focused_app_focusable) {
                if let Some(a) = self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
                    if w.attrs.type_ != wtype::TYPE_APPLICATION_STARTING {
                        let wk = (dc.task_order.iter().position(|t| *t == a.task).map(|p| p as i64 + 1).unwrap_or(0), a.order as i64);
                        // focusedApp.compareTo(activity) > 0: the focused app is above this window.
                        if fk > wk {
                            return None;
                        }
                    }
                }
            }
            return Some(id);
        }
        None
    }

    /// `WindowManagerService.updateFocusedWindowLocked`. Returns true when focus changed.
    pub(crate) fn update_focus(&mut self, d: DisplayId) -> bool {
        let new = self.find_focused_window(d);
        let old = self.displays[&d].focused_window;
        if new == old {
            return false;
        }
        if let Some(o) = old.and_then(|o| self.windows.get_mut(&o)) {
            o.focused = false;
        }
        let mut gained_task = None;
        if let Some(n) = new {
            let task = self.task_of(&self.windows[&n]);
            gained_task = task;
            self.windows.get_mut(&n).unwrap().focused = true;
        }
        self.displays.get_mut(&d).unwrap().focused_window = new;
        if new.is_some() {
            self.top_focused_display = d;
        }
        self.queue_focus_lost(old, new);
        self.emit(Effect::FocusChanged { display: d, lost: old, gained: new, gained_task });
        self.emit(Effect::SetInputFocus { display: d, window: new });
        true
    }
}
