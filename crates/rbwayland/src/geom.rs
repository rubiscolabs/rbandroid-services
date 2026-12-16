//! Pure geometry: turning an rbsf [`LayerSnapshot`] (world transform, clip, buffer) into what Wayland takes
//! (subsurface position, `wp_viewport` source and destination, buffer transform), and the subsurface stacking
//! list of `wl_subsurface.place_above/below`.
//!
//! Conventions (all derived from the rbsf core, `core.rs::compute_snapshots`):
//! * `snapshot.bounds` is the layer's content rect in *layer space*: `(0, 0, W', H')`, the buffer size after the
//!   buffer transform (W' and H' swapped for a 90/270 degree transform). That is exactly the coordinate system
//!   `wp_viewport.set_source` uses ("after buffer transform and scale").
//! * `snapshot.transform` maps layer space to layer-stack space; `snapshot.clip` is the intersection of the
//!   ancestors' crops and the layer's own, in stack space.
//! * The Android display is never rotated (the shell rotates the picture), so stack space is the window's space
//!   up to the window origin.

use rbsf::host::{LayerKind, LayerSnapshot, Transform2D};
use rbsf::wire::{FloatRect, Rect};

/// `wl_output.transform` values (also `wl_surface.set_buffer_transform`).
pub mod wl_transform {
    pub const NORMAL: u32 = 0;
    pub const R90: u32 = 1;
    pub const R180: u32 = 2;
    pub const R270: u32 = 3;
    pub const FLIPPED: u32 = 4;
    pub const FLIPPED_90: u32 = 5;
    pub const FLIPPED_180: u32 = 6;
    pub const FLIPPED_270: u32 = 7;
}

/// The `wl_surface.set_buffer_transform` value that makes the compositor display a buffer the way Android's
/// buffer transform flags (`HAL_TRANSFORM_*`: FLIP_H 1, FLIP_V 2, ROT_90 4; `ui::Transform::set(flags)` is
/// `ROT * (FLIP_H * FLIP_V)`, rotation clockwise) say.
///
/// Wayland's transform `t` declares that the buffer holds the content transformed by `t` (flip around the vertical
/// axis first, then rotate counter-clockwise), so the compositor displays `t^-1(buffer)`; we need
/// `t^-1 = android`, i.e. `t = android^-1`. Brute forced over the eight elements of the symmetry group so no
/// table can be mistyped; `tests` pins the results.
pub fn wl_buffer_transform(android: u32) -> u32 {
    type M = [[i32; 2]; 2];
    fn mul(a: M, b: M) -> M {
        let mut r = [[0; 2]; 2];
        for i in 0..2 {
            for j in 0..2 {
                r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j];
            }
        }
        r
    }
    const ID: M = [[1, 0], [0, 1]];
    const H: M = [[-1, 0], [0, 1]];
    const V: M = [[1, 0], [0, -1]];
    // y grows downwards: clockwise 90 degrees maps (1,0) to (0,1)
    const CW90: M = [[0, -1], [1, 0]];
    const CCW90: M = [[0, 1], [-1, 0]];
    let mut a = ID;
    if android & 1 != 0 {
        a = mul(H, a);
    }
    if android & 2 != 0 {
        a = mul(V, a);
    }
    if android & 4 != 0 {
        a = mul(CW90, a);
    }
    // inverse of a symmetry matrix is its transpose
    let inv: M = [[a[0][0], a[1][0]], [a[0][1], a[1][1]]];
    for flip in 0..2 {
        for k in 0..4 {
            let mut g = if flip == 1 { H } else { ID };
            for _ in 0..k {
                g = mul(CCW90, g);
            }
            if g == inv {
                return (flip * 4 + k) as u32;
            }
        }
    }
    wl_transform::NORMAL
}

/// A rectangle in pixels, half open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> i32 {
        self.y1 - self.y0
    }
    pub fn is_empty(&self) -> bool {
        self.w() <= 0 || self.h() <= 0
    }
    pub fn offset(&self, dx: i32, dy: i32) -> IRect {
        IRect { x0: self.x0 + dx, y0: self.y0 + dy, x1: self.x1 + dx, y1: self.y1 + dy }
    }
}

/// Where a layer goes, in stack-space pixels (before the window origin and the scale are applied).
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub dst: IRect,
    /// Source rectangle in transformed buffer pixels: x, y, w, h. `None` for a solid color.
    pub src: Option<[f64; 4]>,
    /// `wl_surface.set_buffer_transform` value.
    pub buffer_transform: u32,
    pub alpha: f32,
    pub opaque: bool,
    /// Premultiplied color for an effect layer.
    pub color: Option<[f32; 4]>,
}

fn intersect(a: FloatRect, b: FloatRect) -> FloatRect {
    FloatRect { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) }
}

fn empty(r: &FloatRect) -> bool {
    !(r.right > r.left && r.bottom > r.top)
}

/// `Transform::inverse` for rect preserving transforms. `None` when singular.
pub fn invert(t: &Transform2D) -> Option<Transform2D> {
    let det = t.a * t.d - t.b * t.c;
    if det.abs() < 1e-9 {
        return None;
    }
    let (a, b, c, d) = (t.d / det, -t.b / det, -t.c / det, t.a / det);
    Some(Transform2D { a, b, c, d, tx: -(a * t.tx + b * t.ty), ty: -(c * t.tx + d * t.ty) })
}

fn round_i(v: f32) -> i32 {
    v.round() as i32
}

/// Computes the placement of one visible layer. `None` = nothing to show (hidden, clipped away, no content).
///
/// * A buffer layer shows the part of its content inside `clip`; the source rectangle is that part mapped back
///   through the inverse transform (`buffer_crop`, when set and the buffer is not rotated, narrows the content
///   rect the way `RequestedLayerState::getBufferCrop` does: the cropped part is stretched over the layer).
/// * An effect layer with a color is a rectangle of that color (alpha folded into the color).
/// * `extra_clip` (stack space) is the window's own rectangle: the Android display is the window, anything outside
///   it (a freeform window's shadow margin) is cut off here and the source rectangle shrinks with it.
/// * Transforms that are not rect preserving (arbitrary rotation) are approximated by their bounding box.
pub fn place(s: &LayerSnapshot, opaque_format: bool, extra_clip: Option<FloatRect>) -> Option<Placement> {
    if !s.visible {
        return None;
    }
    let bounds = s.bounds?;
    let wb = s.transform.bounds_of(bounds);
    let mut vis = wb;
    if let Some(c) = s.clip {
        vis = intersect(vis, c);
    }
    if let Some(c) = extra_clip {
        vis = intersect(vis, c);
    }
    if empty(&vis) {
        return None;
    }
    let dst = IRect { x0: round_i(vis.left), y0: round_i(vis.top), x1: round_i(vis.right), y1: round_i(vis.bottom) };
    if dst.is_empty() {
        return None;
    }
    if s.kind == LayerKind::Effect && s.buffer.is_none() {
        let c = s.color?;
        let a = s.alpha.clamp(0.0, 1.0);
        return Some(Placement { dst, src: None, buffer_transform: 0, alpha: a, opaque: false, color: Some([c[0] * a, c[1] * a, c[2] * a, a]) });
    }
    s.buffer.as_ref()?;
    // visible part of the layer in layer space
    let inv = invert(&s.transform)?;
    let lv = intersect(inv.bounds_of(vis), bounds);
    if empty(&lv) {
        return None;
    }
    let (bw, bh) = ((bounds.right - bounds.left) as f64, (bounds.bottom - bounds.top) as f64);
    // the content rect of the buffer, in transformed buffer pixels
    let mut content = [0.0, 0.0, bw, bh];
    let bc = s.buffer_crop;
    if !bc.is_empty() && s.buffer_transform == 0 {
        let c = Rect::new(bc.left.max(0), bc.top.max(0), bc.right.min(bw as i32), bc.bottom.min(bh as i32));
        if !c.is_empty() {
            content = [c.left as f64, c.top as f64, c.width() as f64, c.height() as f64];
        }
    }
    let sx = content[2] / bw;
    let sy = content[3] / bh;
    let x = content[0] + (lv.left as f64 - bounds.left as f64) * sx;
    let y = content[1] + (lv.top as f64 - bounds.top as f64) * sy;
    let w = (lv.right - lv.left) as f64 * sx;
    let h = (lv.bottom - lv.top) as f64 * sy;
    // wl_fixed has 1/256 precision; keep the rectangle inside the buffer after rounding
    let q = |v: f64| (v * 256.0).round() / 256.0;
    let (mut x, mut y, mut w, mut h) = (q(x), q(y), q(w), q(h));
    x = x.max(0.0);
    y = y.max(0.0);
    w = w.min(bw - x).max(1.0 / 256.0);
    h = h.min(bh - y).max(1.0 / 256.0);
    Some(Placement {
        dst,
        src: Some([x, y, w, h]),
        buffer_transform: wl_buffer_transform(s.buffer_transform),
        alpha: s.alpha.clamp(0.0, 1.0),
        opaque: opaque_format || s.opaque,
        color: None,
    })
}

/// Pixels to surface-local logical units: `px * 120 / scale120`, rounded to nearest.
pub fn to_logical(px: i32, scale120: u32) -> i32 {
    let s = scale120.max(1) as i64;
    ((px as i64 * 120 * 2 + s) / (2 * s)) as i32
}

/// Logical units back to pixels (`l * scale120 / 120`, rounded).
pub fn to_pixels(logical: i32, scale120: u32) -> i32 {
    ((logical as i64 * scale120 as i64 * 2 + 120) / 240) as i32
}

/// A rect to logical units edge by edge, so adjacent rects keep touching: returns (x, y, w, h).
pub fn rect_to_logical(r: IRect, scale120: u32) -> (i32, i32, i32, i32) {
    let (x0, y0, x1, y1) = (to_logical(r.x0, scale120), to_logical(r.y0, scale120), to_logical(r.x1, scale120), to_logical(r.y1, scale120));
    (x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
}

/// DRM fourccs whose pixels have no alpha channel.
pub fn fourcc_is_opaque(f: u32) -> bool {
    const fn cc(s: &[u8; 4]) -> u32 {
        u32::from_le_bytes(*s)
    }
    matches!(f, x if x == cc(b"XR24") || x == cc(b"XB24") || x == cc(b"RG16") || x == cc(b"RG24") || x == cc(b"BG24") || x == cc(b"XR30") || x == cc(b"XB30") || x == cc(b"NV12") || x == cc(b"P010"))
}

/// The sibling list of one `wl_surface` with subsurfaces: `place_above`/`place_below`, as the protocol defines
/// them. Element 0 is the parent itself (`None` in the API below is "the parent"); new subsurfaces are put on top.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stack<K: Copy + PartialEq> {
    /// bottom to top, excluding the parent (which sits below everything for our windows).
    pub items: Vec<K>,
}

/// One restacking request: put `item` just above `above` (`None` = the parent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place<K> {
    pub item: K,
    pub above: Option<K>,
}

impl<K: Copy + PartialEq> Stack<K> {
    pub fn new() -> Stack<K> {
        Stack { items: vec![] }
    }

    /// A new subsurface appears on top.
    pub fn push(&mut self, k: K) {
        self.items.push(k);
    }

    pub fn remove(&mut self, k: K) {
        self.items.retain(|x| *x != k);
    }

    /// The `place_above` requests that turn the current order into `want` (bottom to top; the same set of
    /// items). Walks bottom up and moves an item only when it is not where it belongs, so the common cases (no
    /// change, one new layer on top, one layer raised) cost zero or one request.
    pub fn reorder(&mut self, want: &[K]) -> Vec<Place<K>> {
        debug_assert_eq!(self.items.len(), want.len());
        let mut out = vec![];
        for (i, k) in want.iter().enumerate() {
            if self.items.get(i) == Some(k) {
                continue;
            }
            let above = if i == 0 { None } else { Some(want[i - 1]) };
            let from = self.items.iter().position(|x| x == k).expect("item in stack");
            self.items.remove(from);
            self.items.insert(i, *k);
            out.push(Place { item: *k, above });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbsf::gbuf::GraphicBuffer;
    use rbsf::host::{BufferRef, GrallocRef};
    use rbsf::wire::Region;
    use std::sync::Arc;

    fn snap(w: i32, h: i32) -> LayerSnapshot {
        let gb = GraphicBuffer { width: w, height: h, stride: w, format: 1, layer_count: 1, usage: 0, id: 1, generation: 0, handle: None };
        LayerSnapshot {
            layer_id: 1,
            name: "l".into(),
            parent: None,
            kind: LayerKind::BufferState,
            owner_pid: 0,
            owner_uid: 0,
            task_id: 1,
            window_type: -1,
            layer_stack: 0,
            visible: true,
            alpha: 1.0,
            transform: Transform2D::IDENTITY,
            bounds: Some(FloatRect { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 }),
            clip: None,
            crop: FloatRect::INVALID,
            buffer: Some(BufferRef { buffer_id: 1, frame_number: 1, width: w, height: h, stride: w, format: 1, usage: 0, gralloc: GrallocRef(Arc::new(gb)) }),
            buffer_crop: Rect::EMPTY,
            buffer_transform: 0,
            transform_to_display_inverse: false,
            destination_frame: Rect::INVALID,
            dataspace: 0,
            opaque: false,
            secure: false,
            skip_screenshot: false,
            protected: false,
            color: None,
            background_color: [0.0; 4],
            corner_radius: 0.0,
            shadow_radius: 0.0,
            background_blur_radius: 0,
            transparent_region: Region::default(),
            window_name: None,
            trusted_overlay: 0,
            z_index: 0,
            mirror_of: None,
        }
    }

    #[test]
    fn android_buffer_transforms_become_wayland_ones() {
        // derived by hand in the doc comment: android -> wl
        let want = [(0, 0), (1, 4), (2, 6), (3, 2), (4, 1), (5, 7), (6, 5), (7, 3)];
        for (a, w) in want {
            assert_eq!(wl_buffer_transform(a), w, "android transform {a}");
        }
    }

    #[test]
    fn plain_layer_maps_one_to_one() {
        let p = place(&snap(100, 50), false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 0, y0: 0, x1: 100, y1: 50 });
        assert_eq!(p.src, Some([0.0, 0.0, 100.0, 50.0]));
        assert_eq!(p.buffer_transform, 0);
    }

    #[test]
    fn translated_and_scaled_layer() {
        let mut s = snap(100, 50);
        s.transform = Transform2D { a: 2.0, b: 0.0, c: 0.0, d: 2.0, tx: 30.0, ty: 40.0 };
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 30, y0: 40, x1: 230, y1: 140 });
        assert_eq!(p.src, Some([0.0, 0.0, 100.0, 50.0]));
    }

    #[test]
    fn clip_crops_the_source_not_the_stretch() {
        // the freeform margin case of PLAN.md: a 1130x2245 layer at (-25,-25) clipped to the 1080x2195 display
        let mut s = snap(1130, 2245);
        s.transform = Transform2D { tx: -25.0, ty: -25.0, ..Transform2D::IDENTITY };
        s.clip = Some(FloatRect { left: 0.0, top: 0.0, right: 1080.0, bottom: 2195.0 });
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 0, y0: 0, x1: 1080, y1: 2195 });
        assert_eq!(p.src, Some([25.0, 25.0, 1080.0, 2195.0]));
    }

    #[test]
    fn scaled_clip_keeps_the_ratio() {
        // a 100x100 buffer drawn at 2x at the origin, clipped to the left 100 pixels: source is the left half
        let mut s = snap(100, 100);
        s.transform = Transform2D { a: 2.0, d: 2.0, ..Transform2D::IDENTITY };
        s.clip = Some(FloatRect { left: 0.0, top: 0.0, right: 100.0, bottom: 200.0 });
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 0, y0: 0, x1: 100, y1: 200 });
        assert_eq!(p.src, Some([0.0, 0.0, 50.0, 100.0]));
    }

    #[test]
    fn fully_clipped_or_hidden_layers_are_not_placed() {
        let mut s = snap(10, 10);
        s.clip = Some(FloatRect { left: 50.0, top: 50.0, right: 60.0, bottom: 60.0 });
        assert!(place(&s, false, None).is_none());
        let mut s = snap(10, 10);
        s.visible = false;
        assert!(place(&s, false, None).is_none());
        let mut s = snap(10, 10);
        s.bounds = None;
        assert!(place(&s, false, None).is_none());
    }

    #[test]
    fn buffer_crop_stretches_over_the_layer() {
        let mut s = snap(100, 100);
        s.buffer_crop = Rect::new(10, 20, 60, 70);
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 0, y0: 0, x1: 100, y1: 100 });
        assert_eq!(p.src, Some([10.0, 20.0, 50.0, 50.0]));
    }

    #[test]
    fn rotated_buffer_swaps_nothing_here_because_bounds_are_already_transformed() {
        // a 40x100 buffer with ROT_90: layer space is 100x40, the viewport source is in that space
        let mut s = snap(40, 100);
        s.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: 100.0, bottom: 40.0 });
        s.buffer_transform = 4;
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.dst, IRect { x0: 0, y0: 0, x1: 100, y1: 40 });
        assert_eq!(p.src, Some([0.0, 0.0, 100.0, 40.0]));
        assert_eq!(p.buffer_transform, wl_transform::R90);
    }

    #[test]
    fn effect_layer_is_a_premultiplied_rectangle() {
        let mut s = snap(10, 10);
        s.kind = LayerKind::Effect;
        s.buffer = None;
        s.color = Some([1.0, 0.5, 0.0]);
        s.alpha = 0.5;
        let p = place(&s, false, None).unwrap();
        assert_eq!(p.color, Some([0.5, 0.25, 0.0, 0.5]));
        assert!(p.src.is_none());
    }

    #[test]
    fn inverse_roundtrips() {
        let t = Transform2D { a: 0.0, b: -2.0, c: 2.0, d: 0.0, tx: 7.0, ty: 9.0 };
        let i = invert(&t).unwrap();
        let (x, y) = t.apply(3.0, 4.0);
        let (bx, by) = i.apply(x, y);
        assert!((bx - 3.0).abs() < 1e-4 && (by - 4.0).abs() < 1e-4);
        assert!(invert(&Transform2D { a: 0.0, b: 0.0, c: 0.0, d: 0.0, tx: 0.0, ty: 0.0 }).is_none());
    }

    #[test]
    fn logical_scaling_rounds_edges_and_keeps_neighbours_touching() {
        assert_eq!(to_logical(1080, 120), 1080);
        assert_eq!(to_logical(1080, 300), 432);
        assert_eq!(to_pixels(432, 300), 1080);
        assert_eq!(to_logical(0, 300), 0);
        // two rects sharing an edge at x=101 at scale 2.5
        let a = rect_to_logical(IRect { x0: 0, y0: 0, x1: 101, y1: 10 }, 300);
        let b = rect_to_logical(IRect { x0: 101, y0: 0, x1: 200, y1: 10 }, 300);
        assert_eq!(a.0 + a.2, b.0);
    }

    #[test]
    fn opaque_formats() {
        assert!(fourcc_is_opaque(u32::from_le_bytes(*b"XR24")));
        assert!(!fourcc_is_opaque(u32::from_le_bytes(*b"AB24")));
    }

    #[test]
    fn stack_reorder_minimal_requests() {
        let mut s = Stack::new();
        for k in [1, 2, 3, 4] {
            s.push(k);
        }
        assert!(s.reorder(&[1, 2, 3, 4]).is_empty());
        // raise 2 to the top: one request would do if we moved 2; the bottom-up walk moves the others instead
        let r = s.reorder(&[1, 3, 4, 2]);
        assert_eq!(s.items, vec![1, 3, 4, 2]);
        assert!(r.len() <= 3);
        // reverse
        let r = s.reorder(&[4, 3, 2, 1]);
        assert_eq!(s.items, vec![4, 3, 2, 1]);
        assert_eq!(r[0], Place { item: 4, above: None });
        // simulate the requests on a fresh list to prove they are what the protocol would do
        let mut sim = vec![1, 3, 4, 2];
        for p in r {
            sim.retain(|x| *x != p.item);
            let at = match p.above {
                None => 0,
                Some(a) => sim.iter().position(|x| *x == a).unwrap() + 1,
            };
            sim.insert(at, p.item);
        }
        assert_eq!(sim, vec![4, 3, 2, 1]);
    }

    #[test]
    fn stack_property_any_permutation() {
        // all permutations of 5 items reach the target through place_above semantics
        fn perms(v: &mut Vec<i32>, k: usize, out: &mut Vec<Vec<i32>>) {
            if k == v.len() {
                out.push(v.clone());
                return;
            }
            for i in k..v.len() {
                v.swap(k, i);
                perms(v, k + 1, out);
                v.swap(k, i);
            }
        }
        let mut all = vec![];
        perms(&mut vec![1, 2, 3, 4, 5], 0, &mut all);
        for want in all {
            let mut s = Stack::new();
            let mut sim = vec![1, 2, 3, 4, 5];
            for k in &sim {
                s.push(*k);
            }
            for p in s.reorder(&want) {
                sim.retain(|x| *x != p.item);
                let at = match p.above {
                    None => 0,
                    Some(a) => sim.iter().position(|x| *x == a).unwrap() + 1,
                };
                sim.insert(at, p.item);
            }
            assert_eq!(sim, want);
            assert_eq!(s.items, want);
        }
    }
}
