//! The chrome of a picture-in-picture window on a compositor that does not draw one (everything but the Rubisco shell): while the
//! pointer is over the window (or after a touch) a dim layer with the controls of Android's PiP menu appears on top of the picture:
//! *expand* (top left), *close* (top right) and the app's `RemoteAction`s (bottom row, icons from the action's bitmap `Icon`, else the
//! action's title as text).
//!
//! Pure like `decor`: the layout, the hit test and the CPU drawing are functions of the window size, the scale and the controls; the
//! presenter owns the surfaces. Coordinates are logical pixels of the window (origin top left) unless a name says `px`.

use std::sync::Arc;

use crate::api::{IconImage, PipControl};
use crate::decor::{Pixmap, Rgba};
use crate::font;

/// What a control does when it is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PipCtl {
    /// Back to full screen (`PipTaskOrganizer.exitPip`).
    Expand,
    /// Dismiss: finishes the activity, or fires the app's `closeAction` when it set one.
    Close,
    /// The n-th `RemoteAction` of the params.
    Action(u32),
}

/// A rectangle, half open, logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
    pub fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> i32 {
        self.y1 - self.y0
    }
}

/// Smallest and largest control (logical pixels): the button follows the window size.
pub const MIN_BUTTON: i32 = 22;
pub const MAX_BUTTON: i32 = 40;
/// Gap between buttons and to the edges.
pub const GAP: i32 = 6;

/// The size of the round buttons of a window `size` big.
pub fn button_size(size: (i32, i32)) -> i32 {
    (size.0.min(size.1) / 5).clamp(MIN_BUTTON, MAX_BUTTON)
}

/// Where the controls are: expand top left, close top right, the actions in a row at the bottom centre (as many as fit).
pub fn layout(size: (i32, i32), actions: usize) -> Vec<(PipCtl, Rect)> {
    let b = button_size(size);
    let (w, h) = size;
    let mut v = vec![];
    v.push((PipCtl::Expand, Rect { x0: GAP, y0: GAP, x1: GAP + b, y1: GAP + b }));
    v.push((PipCtl::Close, Rect { x0: w - GAP - b, y0: GAP, x1: w - GAP, y1: GAP + b }));
    // the row of actions is centred; it only exists where it fits below the top buttons
    let fit = ((w - 2 * GAP + GAP) / (b + GAP)).max(0) as usize;
    let n = actions.min(fit);
    if n > 0 && h >= 2 * b + 3 * GAP {
        let total = n as i32 * b + (n as i32 - 1) * GAP;
        let x0 = (w - total) / 2;
        let y1 = h - GAP;
        for i in 0..n {
            let x = x0 + i as i32 * (b + GAP);
            v.push((PipCtl::Action(i as u32), Rect { x0: x, y0: y1 - b, x1: x + b, y1 }));
        }
    }
    v
}

/// The control under `(x, y)`, if any (a small slop around each button counts: it is a finger-sized target on a touch screen).
pub fn hit(size: (i32, i32), actions: usize, x: i32, y: i32) -> Option<PipCtl> {
    layout(size, actions).into_iter().find(|(_, r)| Rect { x0: r.x0 - 2, y0: r.y0 - 2, x1: r.x1 + 2, y1: r.y1 + 2 }.contains(x, y)).map(|(c, _)| c)
}

/// What the overlay shows.
#[derive(Clone, Debug)]
pub struct Look<'a> {
    pub size: (i32, i32),
    pub scale120: u32,
    pub actions: &'a [PipControl],
    pub hover: Option<PipCtl>,
    pub pressed: Option<PipCtl>,
}

fn px(v: i32, scale120: u32) -> i32 {
    (v as i64 * scale120 as i64 / 120) as i32
}

/// Nearest-neighbour blit of straight RGBA `icon` into the square `(cx, cy)` +- `half` (device pixels), tinted by `alpha`.
fn blit_icon(pm: &mut Pixmap, icon: &IconImage, cx: f32, cy: f32, half: f32, alpha: f32) {
    let n = icon.size.max(1) as usize;
    if icon.rgba.len() < n * n * 4 {
        return;
    }
    let (x0, y0) = ((cx - half).floor() as i32, (cy - half).floor() as i32);
    let side = ((half * 2.0).round() as i32).max(1);
    for dy in 0..side {
        for dx in 0..side {
            let sx = (dx as usize * n / side as usize).min(n - 1);
            let sy = (dy as usize * n / side as usize).min(n - 1);
            let o = (sy * n + sx) * 4;
            let (r, g, b, a) = (icon.rgba[o], icon.rgba[o + 1], icon.rgba[o + 2], icon.rgba[o + 3]);
            if a == 0 {
                continue;
            }
            pm.blend(x0 + dx, y0 + dy, Rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0), a as f32 / 255.0 * alpha);
        }
    }
}

/// Draws the overlay, `size` x scale device pixels, premultiplied ARGB.
pub fn paint(look: &Look) -> Pixmap {
    let sc = look.scale120 as f32 / 120.0;
    let (w, h) = (px(look.size.0, look.scale120).max(1), px(look.size.1, look.scale120).max(1));
    let mut pm = Pixmap::new(w, h);
    // a dim layer over the whole picture, a little darker at the top and the bottom where the buttons are
    pm.fill(Rgba(0.0, 0.0, 0.0, 0.38));
    let band = px(button_size(look.size) + 2 * GAP, look.scale120);
    for y in 0..band.min(h) {
        let k = 1.0 - y as f32 / band as f32;
        pm.fill_rect(0, y, w, y + 1, Rgba(0.0, 0.0, 0.0, 0.25 * k));
    }
    let white = Rgba(1.0, 1.0, 1.0, 1.0);
    for (ctl, r) in layout(look.size, look.actions.len()) {
        let (cx, cy) = ((r.x0 + r.x1) as f32 / 2.0 * sc, (r.y0 + r.y1) as f32 / 2.0 * sc);
        let rad = r.w() as f32 / 2.0 * sc;
        let enabled = match ctl {
            PipCtl::Action(i) => look.actions.get(i as usize).is_none_or(|a| a.enabled),
            _ => true,
        };
        let alpha = if enabled { 1.0 } else { 0.4 };
        let bg = if look.pressed == Some(ctl) && enabled {
            Rgba(1.0, 1.0, 1.0, 0.42)
        } else if look.hover == Some(ctl) && enabled {
            Rgba(1.0, 1.0, 1.0, 0.30)
        } else {
            Rgba(1.0, 1.0, 1.0, 0.16)
        };
        pm.fill_circle(cx, cy, rad, bg);
        let ic = Rgba(white.0, white.1, white.2, alpha);
        let a = rad * 0.38;
        let lw = (1.8 * sc).max(1.2);
        match ctl {
            PipCtl::Close => {
                pm.line((cx - a, cy - a), (cx + a, cy + a), lw, ic);
                pm.line((cx - a, cy + a), (cx + a, cy - a), lw, ic);
            }
            PipCtl::Expand => {
                // two arrows pointing at the corners (top right / bottom left): "make it bigger"
                let q = a * 1.1;
                pm.line((cx - q, cy + q), (cx + q, cy - q), lw, ic);
                pm.line((cx + q, cy - q), (cx + q - a * 0.9, cy - q), lw, ic);
                pm.line((cx + q, cy - q), (cx + q, cy - q + a * 0.9), lw, ic);
                pm.line((cx - q, cy + q), (cx - q + a * 0.9, cy + q), lw, ic);
                pm.line((cx - q, cy + q), (cx - q, cy + q - a * 0.9), lw, ic);
            }
            PipCtl::Action(i) => {
                let act = look.actions.get(i as usize);
                match act.and_then(|a| a.icon.as_ref().filter(|_| a.show_icon)) {
                    Some(icon) => blit_icon(&mut pm, icon, cx, cy, rad * 0.62, alpha),
                    None => {
                        // an icon we cannot draw (an app resource, a vector): the action's title, as much as fits
                        let label: String = act.map(|a| a.label.chars().take(4).collect()).unwrap_or_default();
                        let font_px = (rad * 0.62).max(8.0);
                        let run = font::layout(&label, font_px, rad * 1.9);
                        let (asc, desc) = font::metrics(font_px);
                        let baseline = cy + (asc - desc) / 2.0;
                        font::draw(&run, font_px, cx - run.width / 2.0, baseline, &mut |x, y, cov| pm.blend(x, y, ic, cov));
                    }
                }
            }
        }
    }
    pm
}

/// A stable hash key of everything `paint` depends on: the overlay is repainted only when it changes.
pub fn key(look: &Look) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (look.size, look.scale120, look.hover, look.pressed).hash(&mut h);
    for a in look.actions {
        (a.index, &a.label, a.enabled, a.show_icon, a.icon.as_ref().map(|i| Arc::as_ptr(i) as usize)).hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(i: u32, label: &str) -> PipControl {
        PipControl { index: i, label: label.into(), description: label.into(), enabled: true, show_icon: true, icon: None }
    }

    #[test]
    fn controls_stay_inside_the_window_and_never_overlap() {
        for size in [(160, 90), (200, 112), (320, 180), (180, 320), (432, 243), (90, 160), (60, 40)] {
            for n in 0..=5 {
                let l = layout(size, n);
                for (c, r) in &l {
                    assert!(r.x0 >= 0 && r.y0 >= 0 && r.x1 <= size.0 && r.y1 <= size.1, "{c:?} {r:?} outside {size:?}");
                    assert!(r.w() == r.h() && r.w() >= MIN_BUTTON.min(size.0.min(size.1)) || size.0 < 2 * MIN_BUTTON, "{r:?}");
                }
                for (i, (_, a)) in l.iter().enumerate() {
                    for (_, b) in l.iter().skip(i + 1) {
                        let overlap = a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
                        assert!(!overlap, "{a:?} overlaps {b:?} in {size:?} with {n} actions");
                    }
                }
            }
        }
    }

    #[test]
    fn expand_is_top_left_close_top_right_and_actions_are_centred() {
        let l = layout((320, 180), 3);
        assert_eq!(l[0].0, PipCtl::Expand);
        assert_eq!(l[1].0, PipCtl::Close);
        assert!(l[0].1.x0 < 20 && l[0].1.y0 < 20);
        assert!(320 - l[1].1.x1 < 20 && l[1].1.y0 < 20);
        let acts: Vec<_> = l.iter().filter(|(c, _)| matches!(c, PipCtl::Action(_))).collect();
        assert_eq!(acts.len(), 3);
        let (left, right) = (acts[0].1.x0, 320 - acts[2].1.x1);
        assert!((left - right).abs() <= 1, "centred: {left} vs {right}");
        assert!(acts.iter().all(|(_, r)| r.y1 > 180 - 20), "bottom row");
    }

    #[test]
    fn a_window_too_small_for_a_second_row_shows_only_expand_and_close() {
        assert_eq!(layout((160, 50), 3).len(), 2);
    }

    #[test]
    fn hit_finds_the_control_under_a_point() {
        let size = (320, 180);
        let l = layout(size, 2);
        for (c, r) in &l {
            assert_eq!(hit(size, 2, (r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2), Some(*c));
        }
        assert_eq!(hit(size, 2, 160, 90), None, "the picture itself is not a control");
        assert_eq!(hit(size, 0, 160, 170), None);
    }

    #[test]
    fn the_overlay_dims_the_picture_and_draws_every_control() {
        let acts = vec![act(0, "Pause"), act(1, "Next")];
        let look = Look { size: (320, 180), scale120: 120, actions: &acts, hover: None, pressed: None };
        let pm = paint(&look);
        assert_eq!((pm.w, pm.h), (320, 180));
        // somewhere in the middle only the dim layer: translucent black, premultiplied
        let mid = pm.get(160, 90);
        assert_eq!(mid >> 24, (0.38f32 * 255.0 + 0.5) as u32);
        assert_eq!(mid & 0xffffff, 0);
        // the centre of every button is lighter than the dim layer
        for (_, r) in layout((320, 180), 2) {
            let c = pm.get((r.x0 + r.x1) / 2 + 9, (r.y0 + r.y1) / 2 + 9);
            assert!(c >> 24 > 0x61 || c & 0xff > 0, "button background at {r:?}: {c:#x}");
        }
        // a hovered control is lighter than the same one at rest
        let rest = paint(&look);
        let hov = paint(&Look { hover: Some(PipCtl::Close), ..look.clone() });
        let (_, r) = layout((320, 180), 2).into_iter().find(|(c, _)| *c == PipCtl::Close).unwrap();
        let (x, y) = (r.x0 + 3, (r.y0 + r.y1) / 2);
        assert!(hov.get(x, y) & 0xff > rest.get(x, y) & 0xff, "hover highlights");
        assert_ne!(key(&look), key(&Look { hover: Some(PipCtl::Expand), ..look.clone() }));
    }

    #[test]
    fn a_bitmap_icon_is_drawn_and_a_disabled_action_is_dimmer() {
        let icon = Arc::new(IconImage { size: 2, rgba: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255] });
        let mut a = act(0, "x");
        a.icon = Some(icon);
        let on = paint(&Look { size: (320, 180), scale120: 120, actions: &[a.clone()], hover: None, pressed: None });
        let mut off_a = a.clone();
        off_a.enabled = false;
        let off = paint(&Look { size: (320, 180), scale120: 120, actions: &[off_a], hover: None, pressed: None });
        let (_, r) = layout((320, 180), 1).into_iter().find(|(c, _)| matches!(c, PipCtl::Action(0))).unwrap();
        let (cx, cy) = ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2);
        // the top left quadrant of the icon is red: red channel dominates
        let p = on.get(cx - 4, cy - 4);
        assert!((p >> 16) & 255 > (p & 255) + 40, "red quadrant: {p:#x}");
        let q = off.get(cx - 4, cy - 4);
        assert!((q >> 24) < (p >> 24), "disabled is fainter: {q:#x} vs {p:#x}");
    }

    #[test]
    fn scale_makes_the_picture_bigger_not_the_layout() {
        let acts = vec![act(0, "A")];
        let a = paint(&Look { size: (200, 112), scale120: 120, actions: &acts, hover: None, pressed: None });
        let b = paint(&Look { size: (200, 112), scale120: 240, actions: &acts, hover: None, pressed: None });
        assert_eq!((b.w, b.h), (a.w * 2, a.h * 2));
    }
}
