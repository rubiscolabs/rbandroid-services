//! `android.view.WindowLayout.computeFrames` (the shared server/client frame computation).

use crate::attrs::LayoutParams;
use crate::consts::*;
use crate::geom::{gravity, Rect};
use crate::insets::InsetsState;

/// `UNSPECIFIED_LENGTH`: the view hierarchy has not been measured yet.
pub const UNSPECIFIED_LENGTH: i32 = -1;

/// `android.window.ClientWindowFrames`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClientWindowFrames {
    pub frame: Rect,
    pub display_frame: Rect,
    pub parent_frame: Rect,
    pub attached_frame: Option<Rect>,
    pub is_parent_frame_clipped_by_display_cutout: bool,
    pub compat_scale: f32,
    pub seq: i32,
}

impl Default for ClientWindowFrames {
    fn default() -> Self {
        ClientWindowFrames {
            frame: Rect::EMPTY,
            display_frame: Rect::EMPTY,
            parent_frame: Rect::EMPTY,
            attached_frame: None,
            is_parent_frame_clipped_by_display_cutout: false,
            compat_scale: 1.0,
            seq: crate::seq::INIT_SEQ,
        }
    }
}

impl ClientWindowFrames {
    /// `ClientWindowFrames.equals`: `seq` is internal bookkeeping and ignored.
    pub fn same_frames(&self, o: &ClientWindowFrames) -> bool {
        self.frame == o.frame
            && self.display_frame == o.display_frame
            && self.parent_frame == o.parent_frame
            && self.attached_frame == o.attached_frame
            && self.is_parent_frame_clipped_by_display_cutout == o.is_parent_frame_clipped_by_display_cutout
            && self.compat_scale == o.compat_scale
    }
}

/// `WindowLayout.intersectOrClamp`.
fn intersect_or_clamp(r: &mut Rect, o: &Rect) {
    r.left = r.left.max(o.left).min(r.right);
    r.top = r.top.max(o.top).min(r.bottom);
    r.right = r.right.min(o.right).max(r.left);
    r.bottom = r.bottom.min(o.bottom).max(r.top);
}

/// `WindowLayout.extendFrameByCutout`.
pub fn extend_frame_by_cutout(cutout_safe: &Rect, display_frame: &Rect, in_out: &mut Rect) {
    if cutout_safe.contains_rect(in_out) {
        return;
    }
    let mut t = *in_out;
    gravity::apply_display(0, cutout_safe, &mut t);
    if t.intersect(display_frame) {
        in_out.union(&t);
    }
}

/// `WindowLayout.computeFrames`. `attached` is the parent window frame for child windows.
#[allow(clippy::too_many_arguments)]
pub fn compute_frames(
    attrs: &LayoutParams,
    state: &InsetsState,
    display_cutout_safe: &Rect,
    window_bounds: &Rect,
    windowing_mode: i32,
    requested_width: i32,
    requested_height: i32,
    requested_visible_types: u32,
    compat_scale: f32,
    attached: Option<Rect>,
) -> ClientWindowFrames {
    let ty = attrs.type_;
    let fl = attrs.flags;
    let pfl = attrs.private_flags;
    let layout_in_screen = fl & flag::LAYOUT_IN_SCREEN == flag::LAYOUT_IN_SCREEN;
    let mut out = ClientWindowFrames { attached_frame: attached, compat_scale, ..Default::default() };

    // Compute bounds restricted by insets.
    let insets = state.calculate_insets(window_bounds, Some(window_bounds), attrs.fit_insets_types, attrs.fit_insets_ignoring_visibility);
    let sides = attrs.fit_insets_sides;
    let left = if sides & side::LEFT != 0 { insets.left } else { 0 };
    let top = if sides & side::TOP != 0 { insets.top } else { 0 };
    let right = if sides & side::RIGHT != 0 { insets.right } else { 0 };
    let bottom = if sides & side::BOTTOM != 0 { insets.bottom } else { 0 };
    out.display_frame = Rect::new(window_bounds.left + left, window_bounds.top + top, window_bounds.right - right, window_bounds.bottom - bottom);

    if attached.is_none() {
        out.parent_frame = out.display_frame;
        if pfl & pflag::INSET_PARENT_FRAME_BY_IME != 0 {
            if let Some(src) = state.peek_source(crate::insets::ID_IME) {
                let i = src.calculate_insets(&out.parent_frame, Some(window_bounds), false);
                out.parent_frame.inset(i);
            }
        }
    } else {
        out.parent_frame = if !layout_in_screen { attached.unwrap() } else { out.display_frame };
    }

    // Compute bounds restricted by display cutout.
    let cutout_mode = attrs.layout_in_display_cutout_mode;
    let cutout = &state.display_cutout;
    let mut safe_except_maybe_bars = *display_cutout_safe;
    out.is_parent_frame_clipped_by_display_cutout = false;
    if cutout_mode != cutout_mode::ALWAYS && !cutout.is_empty() {
        let display_frame = state.display_frame;
        if cutout_mode == cutout_mode::SHORT_EDGES {
            if display_frame.width() < display_frame.height() {
                safe_except_maybe_bars.top = MIN_Y;
                safe_except_maybe_bars.bottom = MAX_Y;
            } else {
                safe_except_maybe_bars.left = MIN_X;
                safe_except_maybe_bars.right = MAX_X;
            }
        }
        let layout_inset_decor = attrs.flags & flag::LAYOUT_INSET_DECOR != 0;
        if layout_in_screen && layout_inset_decor && (cutout_mode == cutout_mode::DEFAULT || cutout_mode == cutout_mode::SHORT_EDGES) {
            let sb = state.calculate_insets_requested(&display_frame, Some(window_bounds), itype::SYSTEM_BARS, requested_visible_types);
            if sb.left >= cutout.safe_insets.left {
                safe_except_maybe_bars.left = MIN_X;
            }
            if sb.top >= cutout.safe_insets.top {
                safe_except_maybe_bars.top = MIN_Y;
            }
            if sb.right >= cutout.safe_insets.right {
                safe_except_maybe_bars.right = MAX_X;
            }
            if sb.bottom >= cutout.safe_insets.bottom {
                safe_except_maybe_bars.bottom = MAX_Y;
            }
        }
        if ty == wtype::TYPE_INPUT_METHOD
            && safe_except_maybe_bars.bottom != MAX_Y
            && state.calculate_insets(&display_frame, Some(window_bounds), itype::NAVIGATION_BARS, true).bottom > 0
        {
            // The IME can always extend under the bottom cutout if the navbar is there.
            safe_except_maybe_bars.bottom = MAX_Y;
        }
        let attached_in_parent = attached.is_some() && !layout_in_screen;
        // TYPE_BASE_APPLICATION windows are never considered floating here.
        let floating_in_screen = !attrs.is_fullscreen() && layout_in_screen && ty != wtype::TYPE_BASE_APPLICATION;
        if !attached_in_parent && !floating_in_screen {
            let before = out.parent_frame;
            intersect_or_clamp(&mut out.parent_frame, &safe_except_maybe_bars);
            out.is_parent_frame_clipped_by_display_cutout = before != out.parent_frame;
        }
        intersect_or_clamp(&mut out.display_frame, &safe_except_maybe_bars);
    }

    let no_limits = attrs.flags & flag::LAYOUT_NO_LIMITS != 0;
    let in_multi_window = wmode::in_multi_window_mode(windowing_mode);
    // TYPE_SYSTEM_ERROR is above the navigation bar; windows in multi-window mode may not
    // extend out of the screen.
    if no_limits && ty != wtype::TYPE_SYSTEM_ERROR && !in_multi_window {
        out.display_frame = Rect::new(MIN_X, MIN_Y, MAX_X, MAX_Y);
    }

    let has_compat_scale = compat_scale != 1.0;
    let pw = out.parent_frame.width();
    let ph = out.parent_frame.height();
    let extended_by_cutout = pfl & pflag::LAYOUT_SIZE_EXTENDED_BY_CUTOUT != 0;
    let mut rw = requested_width;
    let mut rh = requested_height;
    if rw == UNSPECIFIED_LENGTH || extended_by_cutout {
        rw = if attrs.width >= 0 { attrs.width } else { pw };
    }
    if rh == UNSPECIFIED_LENGTH || extended_by_cutout {
        rh = if attrs.height >= 0 { attrs.height } else { ph };
    }
    let scale = |v: i32| -> i32 { (v as f32 * compat_scale + 0.5) as i32 };
    let (mut w, mut h);
    if attrs.flags & flag::SCALED != 0 {
        w = if attrs.width < 0 { pw } else if has_compat_scale { scale(attrs.width) } else { attrs.width };
        h = if attrs.height < 0 { ph } else if has_compat_scale { scale(attrs.height) } else { attrs.height };
    } else {
        w = if attrs.width == MATCH_PARENT { pw } else if has_compat_scale { scale(rw) } else { rw };
        h = if attrs.height == MATCH_PARENT { ph } else if has_compat_scale { scale(rh) } else { rh };
    }
    let (x, y) = if has_compat_scale { (attrs.x as f32 * compat_scale, attrs.y as f32 * compat_scale) } else { (attrs.x as f32, attrs.y as f32) };

    if in_multi_window && pflag::LAYOUT_CHILD_WINDOW_IN_PARENT_FRAME & pfl == 0 {
        // Make sure the window fits in the parent frame since it is in a non-fullscreen task.
        w = w.min(pw);
        h = h.min(ph);
    }

    // Fit to the display if in a fullscreen container, or if a secondary app window that is
    // not NO_LIMITS (popups/dialogs on screen; SurfaceViews stay where they are).
    let fit_to_display = !in_multi_window || (attrs.type_ != wtype::TYPE_BASE_APPLICATION && !no_limits);

    gravity::apply(
        attrs.gravity,
        w,
        h,
        &out.parent_frame,
        (x + attrs.horizontal_margin * pw as f32) as i32,
        (y + attrs.vertical_margin * ph as f32) as i32,
        &mut out.frame,
    );
    if fit_to_display {
        gravity::apply_display(attrs.gravity, &out.display_frame, &mut out.frame);
    }
    if extended_by_cutout {
        let df = out.display_frame;
        extend_frame_by_cutout(display_cutout_safe, &df, &mut out.frame);
    }
    out
}
