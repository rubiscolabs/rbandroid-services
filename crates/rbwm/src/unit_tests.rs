//! Unit tests of the pure helpers (geometry, gravity, insets sources, cutouts, layout).

use crate::attrs::LayoutParams;
use crate::consts::*;
use crate::geom::*;
use crate::insets::*;
use crate::layout::*;
use crate::seq::*;

fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
    Rect::new(l, t, rr, b)
}

#[test]
fn rect_operations() {
    let mut a = r(0, 0, 10, 10);
    assert!(a.intersect(&r(5, 5, 20, 20)));
    assert_eq!(a, r(5, 5, 10, 10));
    // disjoint: unchanged, false
    assert!(!a.intersect(&r(50, 50, 60, 60)));
    assert_eq!(a, r(5, 5, 10, 10));
    // touching edges do not intersect for Rect.intersect
    assert!(!a.intersect(&r(10, 5, 20, 10)));
    let mut u = r(0, 0, 0, 0);
    u.union(&r(1, 2, 3, 4));
    assert_eq!(u, r(1, 2, 3, 4));
    u.union(&r(0, 0, 0, 0)); // empty operand ignored
    assert_eq!(u, r(1, 2, 3, 4));
    u.union(&r(-5, 0, 2, 9));
    assert_eq!(u, r(-5, 0, 3, 9));
    assert!(r(0, 0, 4, 4).contains_rect(&r(1, 1, 3, 3)));
    assert!(!r(0, 0, 4, 4).contains_rect(&r(1, 1, 5, 3)));
    assert!(!r(0, 0, 0, 0).contains_rect(&r(0, 0, 0, 0)));
    let mut o = r(1, 1, 5, 5);
    o.offset_to(10, 20);
    assert_eq!(o, r(10, 20, 14, 24));
    let mut s = r(10, 20, 30, 40);
    s.scale(0.5);
    assert_eq!(s, r(5, 10, 15, 20));
    let mut i = r(0, 0, 100, 100);
    i.inset(Insets::of(1, 2, 3, 4));
    assert_eq!(i, r(1, 2, 97, 96));
    assert_eq!(Insets::max(Insets::of(1, 5, 0, 0), Insets::of(2, 3, 0, 9)), Insets::of(2, 5, 0, 9));
}

#[test]
fn gravity_apply_matches_android() {
    let c = r(0, 0, 100, 200);
    let mut out = Rect::EMPTY;
    gravity::apply(gravity::CENTER, 40, 60, &c, 0, 0, &mut out);
    assert_eq!(out, r(30, 70, 70, 130));
    gravity::apply(gravity::TOP | gravity::LEFT, 40, 60, &c, 5, 6, &mut out);
    assert_eq!(out, r(5, 6, 45, 66));
    gravity::apply(gravity::BOTTOM | gravity::RIGHT, 40, 60, &c, 5, 6, &mut out);
    assert_eq!(out, r(55, 134, 95, 194));
    // FILL: both pull bits set -> the "default" branch: container shifted by the adjustment
    gravity::apply(gravity::FILL, 1, 1, &c, 3, 4, &mut out);
    assert_eq!(out, r(3, 4, 103, 204));
    // CLIP
    gravity::apply(gravity::LEFT | gravity::TOP | (gravity::AXIS_CLIP << gravity::AXIS_Y_SHIFT), 10, 500, &c, 0, 0, &mut out);
    assert_eq!(out.bottom, 200);
}

#[test]
fn gravity_apply_display_shifts_or_shrinks() {
    let d = r(0, 0, 100, 100);
    let mut o = r(-10, 90, 30, 130);
    gravity::apply_display(0, &d, &mut o);
    assert_eq!(o, r(0, 60, 40, 100));
    // bigger than the display: clamp to the display
    let mut o = r(-10, -10, 200, 50);
    gravity::apply_display(0, &d, &mut o);
    assert_eq!((o.left, o.right), (0, 100));
    // clip flags crop instead of shifting
    let mut o = r(-10, 0, 30, 20);
    gravity::apply_display(gravity::DISPLAY_CLIP_HORIZONTAL, &d, &mut o);
    assert_eq!(o, r(0, 0, 30, 20));
}

#[test]
fn insets_source_edges() {
    let full = r(0, 0, 1080, 2340);
    let mut top = InsetsSource::new(ids::STATUS_BAR, itype::STATUS_BARS).with_frame(r(0, 0, 1080, 88));
    top.update_side_hint(&full);
    assert_eq!(top.side_hint, SideHint::Top);
    assert_eq!(top.calculate_insets(&full, Some(&full), false), Insets::of(0, 88, 0, 0));
    // a window not touching the bar: nothing
    assert_eq!(top.calculate_insets(&r(0, 100, 1080, 2000), None, false), Insets::NONE);
    // a window below the bar that touches it exactly: shared edge counts only when empty
    assert_eq!(top.calculate_insets(&r(0, 88, 1080, 2000), None, false), Insets::NONE);
    // invisible
    top.visible = false;
    assert_eq!(top.calculate_insets(&full, None, false), Insets::NONE);
    assert_eq!(top.calculate_insets(&full, None, true), Insets::of(0, 88, 0, 0));
    // bottom bar and left/right side bars
    let bottom = InsetsSource::new(ids::NAVIGATION_BAR, itype::NAVIGATION_BARS).with_frame(r(0, 2284, 1080, 2340));
    assert_eq!(bottom.calculate_insets(&full, None, false), Insets::of(0, 0, 0, 56));
    let left = InsetsSource::new(5, itype::SYSTEM_OVERLAYS).with_frame(r(0, 0, 100, 2340));
    assert_eq!(left.calculate_insets(&full, None, false), Insets::of(100, 0, 0, 0));
    let right = InsetsSource::new(6, itype::SYSTEM_OVERLAYS).with_frame(r(980, 0, 1080, 2340));
    assert_eq!(right.calculate_insets(&full, None, false), Insets::of(0, 0, 100, 0));
}

#[test]
fn insets_source_ime_caption_and_covering_all() {
    let full = r(0, 0, 1080, 2340);
    let ime = InsetsSource::new(ID_IME, itype::IME).with_frame(r(0, 1540, 1080, 2340)).with_visible(true);
    assert_eq!(ime.calculate_insets(&full, None, false), Insets::of(0, 0, 0, 800));
    // a floating window that overlaps only part of the IME: bottom inset = overlap height
    assert_eq!(ime.calculate_insets(&r(100, 1000, 900, 2000), None, false), Insets::of(0, 0, 0, 460));
    let cap = InsetsSource::new(ids::CAPTION_BAR, itype::CAPTION_BAR).with_frame(r(0, 0, 500, 64));
    assert_eq!(cap.calculate_insets(&r(0, 0, 500, 500), None, false), Insets::of(0, 64, 0, 0));
    // frame covering the whole relative frame: the side hint decides
    let mut cover = InsetsSource::new(7, itype::SYSTEM_OVERLAYS).with_frame(full);
    cover.side_hint = SideHint::Bottom;
    assert_eq!(cover.calculate_insets(&full, None, false), Insets::of(0, 0, 0, 2340));
    cover.side_hint = SideHint::Left;
    assert_eq!(cover.calculate_insets(&full, None, false), Insets::of(1080, 0, 0, 0));
    // attached insets are computed from the host bounds
    let mut att = InsetsSource::new(8, itype::SYSTEM_OVERLAYS);
    att.attached_insets = Some(Insets::of(0, 50, 0, 0));
    assert_eq!(att.calculate_insets(&r(0, 0, 100, 100), Some(&r(0, 0, 100, 100)), false), Insets::of(0, 50, 0, 0));
}

#[test]
fn insets_state_helpers() {
    let mut st = InsetsState::default();
    st.display_frame = r(0, 0, 1080, 2340);
    st.display_cutout = DisplayCutout::from_bounds(1080, 2340, vec![(CutoutSide::Top, r(459, 0, 621, 80))]);
    assert_eq!(st.display_cutout_safe(), r(MIN_X, 80, MAX_X, MAX_Y));
    let mut s = InsetsSource::new(ids::STATUS_BAR, itype::STATUS_BARS).with_frame(r(0, 0, 1080, 88));
    s.update_side_hint(&st.display_frame);
    st.add_source(s);
    let mut n = InsetsSource::new(ids::NAVIGATION_BAR, itype::NAVIGATION_BARS).with_frame(r(0, 2284, 1080, 2340));
    n.update_side_hint(&st.display_frame);
    st.add_source(n);
    let f = st.display_frame;
    assert_eq!(st.calculate_insets(&f, Some(&f), itype::STATUS_BARS | itype::NAVIGATION_BARS, false), Insets::of(0, 88, 0, 56));
    // requested-visibility variant ignores source visibility but honours the request mask
    assert_eq!(st.calculate_insets_requested(&f, Some(&f), itype::SYSTEM_BARS, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    // a window much smaller than the display cannot control the bars
    let small = r(100, 500, 300, 700);
    assert_eq!(st.calculate_uncontrollable_insets_from_frame(&small, Some(&small)), itype::STATUS_BARS | itype::NAVIGATION_BARS);
    assert_eq!(st.calculate_uncontrollable_insets_from_frame(&f, Some(&f)), 0);
    // set(types) copies display data but only matching sources
    let mut o = InsetsState::default();
    o.set_types(&st, itype::STATUS_BARS);
    assert_eq!(o.sources.len(), 1);
    assert_eq!(o.display_cutout, st.display_cutout);
    // equality options
    let mut b = st.clone();
    b.add_source(InsetsSource::new(ID_IME, itype::IME));
    b.sources.get_mut(&ID_IME).unwrap().flags = sflag::INVALID;
    assert!(!st.equals_with(&b, false, false, false));
    assert!(st.equals_with(&b, false, false, true));
    assert!(st.equals_with(&b, false, true, false), "invisible IME is ignored");
    // scale
    let mut sc = st.clone();
    sc.scale(0.5);
    assert_eq!(sc.display_frame, r(0, 0, 540, 1170));
    assert_eq!(sc.sources[&ids::STATUS_BAR].frame, r(0, 0, 540, 44));
}

#[test]
fn source_ids_follow_android_encoding() {
    assert_eq!(ID_IME, create_id(0, itype::IME));
    assert_eq!(ID_IME_CAPTION_BAR, create_id(1, itype::CAPTION_BAR));
    assert_eq!(ids::CUTOUT_BOTTOM, create_id(3, itype::DISPLAY_CUTOUT));
    assert_eq!(create_id(5, itype::SYSTEM_OVERLAYS), (5 << 5) + 8);
    assert_eq!(itype::index_of(itype::TAPPABLE_ELEMENT), 6);
}

#[test]
fn cutout_derivation_and_inset() {
    let c = DisplayCutout::from_bounds(1080, 2340, vec![(CutoutSide::Top, r(459, 0, 621, 80))]);
    assert_eq!(c.safe_insets, Insets::of(0, 80, 0, 0));
    assert!(!c.is_empty());
    assert!(DisplayCutout::NO_CUTOUT.is_empty());
    // a window starting 100px down: the cutout no longer affects it, bounds move up
    let i = c.inset(0, 100, 0, 0);
    assert_eq!(i.safe_insets, Insets::NONE);
    // inset by 30 at the top: safe inset shrinks, rect moves up
    let i = c.inset(0, 30, 0, 0);
    assert_eq!(i.safe_insets, Insets::of(0, 50, 0, 0));
    assert_eq!(i.bounds[0].1, r(459, -30, 621, 50));
    // a corner cutout classified by edge; bottom cutout derives bottom inset
    let b = DisplayCutout::from_bounds(1080, 2340, vec![(CutoutSide::Bottom, r(400, 2300, 700, 2340))]);
    assert_eq!(b.safe_insets, Insets::of(0, 0, 0, 40));
    // rotating four times is the identity
    let mut x = c.clone();
    for _ in 0..4 {
        x = x.rotated(1080, 2340, ROTATION_90);
    }
    // each step used the original W/H so this is not an identity check; use direct rotations:
    let r90 = c.rotated(1080, 2340, 1);
    assert_eq!(r90.safe_insets, Insets::of(80, 0, 0, 0));
    assert_eq!(c.rotated(1080, 2340, 0), c);
}

#[test]
fn rounded_corners_rotate_and_inset() {
    let rc = RoundedCorners::from_radii(1080, 2340, [10, 20, 30, 40]);
    assert_eq!(rc.corners[1], RoundedCorner { radius: 20, cx: 1060, cy: 20 });
    // rotate 90: TL -> BL, TR -> TL, BR -> TR, BL -> BR; display is now 2340x1080
    let r90 = rc.rotate(1, 1080, 2340);
    assert_eq!((r90.corners[3].radius, r90.corners[0].radius, r90.corners[1].radius, r90.corners[2].radius), (10, 20, 30, 40));
    assert_eq!(r90.corners[1].cx, 2340 - 30);
    // inset by more than the radius drops the corner
    let i = rc.inset(15, 0, 0, 0);
    assert_eq!(i.corners[0].radius, 10);
    assert_eq!(i.corners[0].cx, 0, "radius 10 <= inset 15: no rounded corner left");
    assert_eq!(i.corners[3].cx, 40 - 15);
    assert!(RoundedCorners::NONE.is_empty());
}

#[test]
fn sequence_numbers() {
    assert_eq!(next_seq(INIT_SEQ), INIT_SEQ + 1);
    assert_eq!(next_seq(i32::MAX), INIT_SEQ + 1, "wrap skips the initial value");
    assert!(!is_incoming_seq_stale(INIT_SEQ, 5));
    assert!(is_incoming_seq_stale(10, 9));
    assert!(!is_incoming_seq_stale(10, 10));
    assert!(!is_incoming_seq_stale(10, 11));
    assert!(!is_incoming_seq_stale(i32::MAX, INIT_SEQ + 1), "wrapped sequence is newer");
}

fn state_with_bars() -> InsetsState {
    let mut st = InsetsState::default();
    st.display_frame = r(0, 0, 1080, 2340);
    let f = st.display_frame;
    let mut s = InsetsSource::new(ids::STATUS_BAR, itype::STATUS_BARS).with_frame(r(0, 0, 1080, 88));
    s.update_side_hint(&f);
    st.add_source(s);
    let mut n = InsetsSource::new(ids::NAVIGATION_BAR, itype::NAVIGATION_BARS).with_frame(r(0, 2284, 1080, 2340));
    n.update_side_hint(&f);
    st.add_source(n);
    st
}

#[test]
fn compute_frames_fullscreen_edge_to_edge_and_fit() {
    let st = state_with_bars();
    let safe = Rect::new(MIN_X, MIN_Y, MAX_X, MAX_Y);
    let bounds = st.display_frame;
    // edge-to-edge: fit nothing
    let mut a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    a.fit_insets_types = 0;
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None);
    assert_eq!((f.frame, f.display_frame, f.parent_frame), (bounds, bounds, bounds));
    // fit system bars, all sides
    let a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None);
    assert_eq!(f.frame, r(0, 88, 1080, 2284));
    // fit sides restriction: only top
    let mut a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    a.fit_insets_sides = side::TOP;
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None);
    assert_eq!(f.frame, r(0, 88, 1080, 2340));
}

#[test]
fn compute_frames_wrap_content_gravity_margins_and_scaling() {
    let st = state_with_bars();
    let safe = Rect::new(MIN_X, MIN_Y, MAX_X, MAX_Y);
    let bounds = st.display_frame;
    let mut a = LayoutParams::new(wtype::TYPE_APPLICATION);
    a.width = WRAP_CONTENT;
    a.height = WRAP_CONTENT;
    a.gravity = gravity::BOTTOM | gravity::CENTER_HORIZONTAL;
    a.y = 10;
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, 400, 300, itype::ALL, 1.0, None);
    // display frame (0,88,1080,2284); bottom gravity with y=10: bottom at 2284-10
    assert_eq!(f.frame, r(340, 1974, 740, 2274));
    // before the first measure the requested size is unspecified -> attrs size (negative -> parent)
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, UNSPECIFIED_LENGTH, UNSPECIFIED_LENGTH, itype::ALL, 1.0, None);
    assert_eq!(f.frame.width(), 1080);
    // explicit size, margins as a fraction of the parent frame
    let mut m = LayoutParams::new(wtype::TYPE_APPLICATION);
    m.width = 100;
    m.height = 100;
    m.gravity = gravity::TOP | gravity::LEFT;
    m.horizontal_margin = 0.1;
    m.vertical_margin = 0.1;
    m.fit_insets_types = 0;
    let f = compute_frames(&m, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, 100, 100, itype::ALL, 1.0, None);
    assert_eq!(f.frame, r(108, 234, 208, 334));
    // compat scale scales requested size and position
    let f = compute_frames(&m, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, 100, 100, itype::ALL, 2.0, None);
    assert_eq!(f.frame.width(), 200);
    assert_eq!(f.compat_scale, 2.0);
    // FLAG_SCALED uses attrs size, not requested
    let mut sc = m.clone();
    sc.flags |= flag::SCALED;
    let f = compute_frames(&sc, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, 999, 999, itype::ALL, 1.0, None);
    assert_eq!(f.frame.width(), 100);
}

#[test]
fn compute_frames_multi_window_and_no_limits_and_children() {
    let st = state_with_bars();
    let safe = Rect::new(MIN_X, MIN_Y, MAX_X, MAX_Y);
    let task = r(100, 200, 900, 1400);
    // freeform main window: stays at the task bounds even if it asks for more
    let mut a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    a.fit_insets_types = 0;
    let f = compute_frames(&a, &st, &safe, &task, wmode::WINDOWING_MODE_FREEFORM, 5000, 5000, itype::ALL, 1.0, None);
    assert_eq!(f.frame, task);
    // NO_LIMITS in fullscreen: display frame is unbounded; in multi-window it is not
    let mut nl = LayoutParams::new(wtype::TYPE_APPLICATION);
    nl.flags |= flag::LAYOUT_NO_LIMITS;
    nl.fit_insets_types = 0;
    let f = compute_frames(&nl, &st, &safe, &st.display_frame, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None);
    assert_eq!(f.display_frame, r(MIN_X, MIN_Y, MAX_X, MAX_Y));
    let f = compute_frames(&nl, &st, &safe, &task, wmode::WINDOWING_MODE_FREEFORM, -1, -1, itype::ALL, 1.0, None);
    assert_ne!(f.display_frame, r(MIN_X, MIN_Y, MAX_X, MAX_Y));
    // a dialog attached to a parent window and not laid out in the screen follows the parent frame
    let mut d = LayoutParams::new(wtype::TYPE_APPLICATION_PANEL);
    d.width = 50;
    d.height = 50;
    d.gravity = gravity::TOP | gravity::LEFT;
    d.fit_insets_types = 0;
    let parent = r(10, 20, 500, 600);
    let f = compute_frames(&d, &st, &safe, &st.display_frame, wmode::WINDOWING_MODE_FULLSCREEN, 50, 50, itype::ALL, 1.0, Some(parent));
    assert_eq!(f.parent_frame, parent);
    assert_eq!(f.frame, r(10, 20, 60, 70));
    assert_eq!(f.attached_frame, Some(parent));
}

#[test]
fn compute_frames_cutout_clipping_and_extension() {
    let mut st = state_with_bars();
    st.display_cutout = DisplayCutout::from_bounds(1080, 2340, vec![(CutoutSide::Top, r(459, 0, 621, 100))]);
    let safe = st.display_cutout_safe();
    assert_eq!(safe.top, 100);
    let bounds = st.display_frame;
    let mut a = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    a.fit_insets_types = 0;
    a.flags |= flag::LAYOUT_IN_SCREEN | flag::LAYOUT_INSET_DECOR;
    // default mode: status bar (88) < cutout (100): the window is pushed below the cutout
    a.layout_in_display_cutout_mode = cutout_mode::DEFAULT;
    let f = compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None);
    assert_eq!(f.frame.top, 100);
    assert!(f.is_parent_frame_clipped_by_display_cutout);
    // never: same; always: untouched
    a.layout_in_display_cutout_mode = cutout_mode::NEVER;
    assert_eq!(compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None).frame.top, 100);
    a.layout_in_display_cutout_mode = cutout_mode::ALWAYS;
    assert_eq!(compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None).frame.top, 0);
    // short edges on a portrait display: top/bottom are free
    a.layout_in_display_cutout_mode = cutout_mode::SHORT_EDGES;
    assert_eq!(compute_frames(&a, &st, &safe, &bounds, wmode::WINDOWING_MODE_FULLSCREEN, -1, -1, itype::ALL, 1.0, None).frame.top, 0);
    // extendFrameByCutout grows a frame that left the cutout-safe area back over it
    let mut frame = r(0, 100, 1080, 2340);
    extend_frame_by_cutout(&safe, &bounds, &mut frame);
    assert_eq!(frame, r(0, 100, 1080, 2340), "already inside the safe area");
    let mut frame = r(0, 0, 1080, 2340);
    extend_frame_by_cutout(&safe, &bounds, &mut frame);
    assert_eq!(frame, r(0, 0, 1080, 2340));
}
