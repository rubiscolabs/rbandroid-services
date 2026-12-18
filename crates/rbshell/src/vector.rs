//! A small rasteriser for Android **VectorDrawables** (`<vector>`) and the gradient drawables their fills point at, so that adaptive
//! launcher icons made of vector layers (most modern apps: Claude, Google's own, Material icons ...) can be composed into a PNG (see
//! `icon.rs`) instead of falling back to the generic icon.
//!
//! Drawn: `<group>` (translate, scale, rotate, pivot; nested), `<clip-path>`, `<path>` with `fillColor` (a colour, a colour resource, or a
//! gradient: the `<gradient>` file aapt2 splits an inline `<aapt:attr>` into, or an inline one), `fillAlpha`, `fillType` (non-zero / even-odd),
//! strokes (`strokeColor`, `strokeWidth`, `strokeAlpha`, caps and joins: butt / round / square, every join drawn round) and the whole path
//! syntax (`M L H V C S Q T A Z`, absolute and relative). Gradients: linear, radial and sweep, with `tileMode` clamp / repeat / mirror.
//! **Not drawn**: `trimPath*`, `tint`, `?attr` colours (no theme), `<aapt:attr>` children other than gradients.
//!
//! Anti-aliasing: exact horizontal coverage, [`SUB`] sub-scanlines per pixel.

use rbapk::axml::Element;
use rbapk::{Apk, Config, Value};

use crate::icon::Image;

/// Sub-scanlines per pixel row.
const SUB: usize = 5;
/// Line segments a curve is flattened into (per cubic / quadratic; an arc gets that many per quarter turn).
const CURVE_STEPS: usize = 24;
/// How deep drawables may reference each other (a gradient inside a gradient file ...).
const MAX_DEPTH: usize = 6;

/// An affine transform `[a b c d e f]`: `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mat([f32; 6]);

impl Mat {

    /// `self` applied after `o` (`o` first).
    fn mul(self, o: Mat) -> Mat {
        let (a, b) = (self.0, o.0);
        Mat([
            a[0] * b[0] + a[2] * b[1],
            a[1] * b[0] + a[3] * b[1],
            a[0] * b[2] + a[2] * b[3],
            a[1] * b[2] + a[3] * b[3],
            a[0] * b[4] + a[2] * b[5] + a[4],
            a[1] * b[4] + a[3] * b[5] + a[5],
        ])
    }

    fn translate(x: f32, y: f32) -> Mat {
        Mat([1.0, 0.0, 0.0, 1.0, x, y])
    }

    fn scale(x: f32, y: f32) -> Mat {
        Mat([x, 0.0, 0.0, y, 0.0, 0.0])
    }

    fn rotate(deg: f32) -> Mat {
        let (s, c) = deg.to_radians().sin_cos();
        Mat([c, s, -s, c, 0.0, 0.0])
    }

    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (self.0[0] * x + self.0[2] * y + self.0[4], self.0[1] * x + self.0[3] * y + self.0[5])
    }

    fn invert(&self) -> Option<Mat> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            return None;
        }
        let (ia, ib, ic, id) = (d / det, -b / det, -c / det, a / det);
        Some(Mat([ia, ib, ic, id, -(ia * e + ic * f), -(ib * e + id * f)]))
    }

    /// Mean scale (for stroke widths).
    fn mean_scale(&self) -> f32 {
        (self.0[0] * self.0[3] - self.0[1] * self.0[2]).abs().sqrt()
    }
}

// ---- path data ------------------------------------------------------------------------------------------------------------------------

/// A flattened subpath: its points and whether it was closed (`Z`).
#[derive(Debug, Clone, PartialEq)]
pub struct Poly {
    pub pts: Vec<(f32, f32)>,
    pub closed: bool,
}

struct Tokens<'a> {
    s: &'a [u8],
    i: usize,
}

impl Tokens<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }

    fn peek_cmd(&mut self) -> Option<u8> {
        self.skip();
        self.s.get(self.i).copied().filter(|c| c.is_ascii_alphabetic())
    }

    /// Whether a number follows.
    fn more(&mut self) -> bool {
        self.skip();
        self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
    }

    fn num(&mut self) -> Option<f32> {
        self.skip();
        let start = self.i;
        let mut seen_dot = false;
        let mut seen_exp = false;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            let ok = match c {
                b'0'..=b'9' => true,
                b'-' | b'+' => self.i == start || matches!(self.s[self.i - 1], b'e' | b'E'),
                b'.' if !seen_dot && !seen_exp => {
                    seen_dot = true;
                    true
                }
                b'e' | b'E' if !seen_exp && self.i > start => {
                    seen_exp = true;
                    true
                }
                _ => false,
            };
            if !ok {
                break;
            }
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()
    }

    /// An arc's flag: one digit, which may have no separator after it (`a1 1 0 00.5.5`).
    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let c = *self.s.get(self.i)?;
        self.i += 1;
        match c {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        }
    }
}

fn cubic(out: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) {
    for i in 1..=CURVE_STEPS {
        let t = i as f32 / CURVE_STEPS as f32;
        let u = 1.0 - t;
        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        out.push((a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1));
    }
}

/// An elliptical arc from `p0` to `(x, y)` (the SVG endpoint parametrisation, appendix F.6.5).
fn arc(out: &mut Vec<(f32, f32)>, p0: (f32, f32), rx: f32, ry: f32, rot_deg: f32, large: bool, sweep: bool, x: f32, y: f32) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if p0 == (x, y) {
        return;
    }
    if rx < 1e-6 || ry < 1e-6 {
        out.push((x, y));
        return;
    }
    let (s, c) = rot_deg.to_radians().sin_cos();
    let (dx, dy) = ((p0.0 - x) / 2.0, (p0.1 - y) / 2.0);
    let (x1, y1) = (c * dx + s * dy, -s * dx + c * dy);
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        let k = lambda.sqrt();
        rx *= k;
        ry *= k;
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut k = if den == 0.0 { 0.0 } else { (num / den).max(0.0).sqrt() };
    if large == sweep {
        k = -k;
    }
    let (cxp, cyp) = (k * rx * y1 / ry, -k * ry * x1 / rx);
    let (cx, cy) = (c * cxp - s * cyp + (p0.0 + x) / 2.0, s * cxp + c * cyp + (p0.1 + y) / 2.0);
    let ang = |ux: f32, uy: f32, vx: f32, vy: f32| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let th1 = ang(1.0, 0.0, (x1 - cxp) / rx, (y1 - cyp) / ry);
    let mut dth = ang((x1 - cxp) / rx, (y1 - cyp) / ry, (-x1 - cxp) / rx, (-y1 - cyp) / ry);
    if !sweep && dth > 0.0 {
        dth -= std::f32::consts::TAU;
    } else if sweep && dth < 0.0 {
        dth += std::f32::consts::TAU;
    }
    let steps = ((dth.abs() / std::f32::consts::FRAC_PI_2).ceil() as usize).max(1) * CURVE_STEPS;
    for i in 1..=steps {
        let t = th1 + dth * i as f32 / steps as f32;
        let (ex, ey) = (rx * t.cos(), ry * t.sin());
        out.push((c * ex - s * ey + cx, s * ex + c * ey + cy));
    }
    // land exactly on the end point
    if let Some(l) = out.last_mut() {
        *l = (x, y);
    }
}

/// Parses SVG-style path data into flattened subpaths. `None` if the data is malformed.
pub fn parse_path(d: &str) -> Option<Vec<Poly>> {
    let mut t = Tokens { s: d.as_bytes(), i: 0 };
    let mut polys: Vec<Poly> = vec![];
    let mut cur: Vec<(f32, f32)> = vec![];
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // reflection points for S / T
    let mut last_c2: Option<(f32, f32)> = None;
    let mut last_q: Option<(f32, f32)> = None;
    let mut cmd = 0u8;
    fn flush(polys: &mut Vec<Poly>, cur: &mut Vec<(f32, f32)>, closed: bool) {
        if cur.len() > 1 || (closed && !cur.is_empty()) {
            polys.push(Poly { pts: std::mem::take(cur), closed });
        } else {
            cur.clear();
        }
    }
    loop {
        if let Some(c) = t.peek_cmd() {
            t.i += 1;
            cmd = c;
            if matches!(c, b'Z' | b'z') {
                // close: back to the start of the subpath
                if !cur.is_empty() {
                    flush(&mut polys, &mut cur, true);
                }
                x = sx;
                y = sy;
                cur.push((x, y));
                last_c2 = None;
                last_q = None;
                continue;
            }
        } else if !t.more() {
            break;
        } else if cmd == 0 || matches!(cmd, b'Z' | b'z') {
            return None;
        } else if cmd == b'M' {
            cmd = b'L';
        } else if cmd == b'm' {
            cmd = b'l';
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                flush(&mut polys, &mut cur, false);
                x = ox + t.num()?;
                y = oy + t.num()?;
                sx = x;
                sy = y;
                cur.push((x, y));
                last_c2 = None;
                last_q = None;
            }
            b'L' => {
                x = ox + t.num()?;
                y = oy + t.num()?;
                cur.push((x, y));
                last_c2 = None;
                last_q = None;
            }
            b'H' => {
                x = ox + t.num()?;
                cur.push((x, y));
                last_c2 = None;
                last_q = None;
            }
            b'V' => {
                y = oy + t.num()?;
                cur.push((x, y));
                last_c2 = None;
                last_q = None;
            }
            b'C' => {
                let p1 = (ox + t.num()?, oy + t.num()?);
                let p2 = (ox + t.num()?, oy + t.num()?);
                let p3 = (ox + t.num()?, oy + t.num()?);
                cubic(&mut cur, (x, y), p1, p2, p3);
                (x, y) = p3;
                last_c2 = Some(p2);
                last_q = None;
            }
            b'S' => {
                let p1 = last_c2.map_or((x, y), |c| (2.0 * x - c.0, 2.0 * y - c.1));
                let p2 = (ox + t.num()?, oy + t.num()?);
                let p3 = (ox + t.num()?, oy + t.num()?);
                cubic(&mut cur, (x, y), p1, p2, p3);
                (x, y) = p3;
                last_c2 = Some(p2);
                last_q = None;
            }
            b'Q' => {
                let q = (ox + t.num()?, oy + t.num()?);
                let p = (ox + t.num()?, oy + t.num()?);
                let (p0, c1, c2) = ((x, y), (x + 2.0 / 3.0 * (q.0 - x), y + 2.0 / 3.0 * (q.1 - y)), (p.0 + 2.0 / 3.0 * (q.0 - p.0), p.1 + 2.0 / 3.0 * (q.1 - p.1)));
                cubic(&mut cur, p0, c1, c2, p);
                (x, y) = p;
                last_q = Some(q);
                last_c2 = None;
            }
            b'T' => {
                let q = last_q.map_or((x, y), |c| (2.0 * x - c.0, 2.0 * y - c.1));
                let p = (ox + t.num()?, oy + t.num()?);
                let (p0, c1, c2) = ((x, y), (x + 2.0 / 3.0 * (q.0 - x), y + 2.0 / 3.0 * (q.1 - y)), (p.0 + 2.0 / 3.0 * (q.0 - p.0), p.1 + 2.0 / 3.0 * (q.1 - p.1)));
                cubic(&mut cur, p0, c1, c2, p);
                (x, y) = p;
                last_q = Some(q);
                last_c2 = None;
            }
            b'A' => {
                let (rx, ry, rot) = (t.num()?, t.num()?, t.num()?);
                let (large, sweep) = (t.flag()?, t.flag()?);
                let (ex, ey) = (ox + t.num()?, oy + t.num()?);
                arc(&mut cur, (x, y), rx, ry, rot, large, sweep, ex, ey);
                (x, y) = (ex, ey);
                last_c2 = None;
                last_q = None;
            }
            _ => return None,
        }
    }
    flush(&mut polys, &mut cur, false);
    Some(polys)
}

// ---- coverage -------------------------------------------------------------------------------------------------------------------------

/// Per-pixel coverage (0..1) of `polys` (already in pixel coordinates; every subpath is closed to fill), `evenodd` or non-zero.
fn coverage(w: usize, h: usize, polys: &[Poly], evenodd: bool) -> Vec<f32> {
    let mut cov = vec![0.0f32; w * h];
    // edges: (x0, y0, x1, y1, dir) with y0 < y1
    let mut edges: Vec<(f32, f32, f32, f32, i32)> = vec![];
    for p in polys {
        let n = p.pts.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let (a, b) = (p.pts[i], p.pts[(i + 1) % n]);
            if a.1 == b.1 {
                continue;
            }
            edges.push(if a.1 < b.1 { (a.0, a.1, b.0, b.1, 1) } else { (b.0, b.1, a.0, a.1, -1) });
        }
    }
    if edges.is_empty() {
        return cov;
    }
    let weight = 1.0 / SUB as f32;
    let mut xs: Vec<(f32, i32)> = vec![];
    for row in 0..h {
        for s in 0..SUB {
            let y = row as f32 + (s as f32 + 0.5) * weight;
            xs.clear();
            for &(x0, y0, x1, y1, dir) in &edges {
                if y >= y0 && y < y1 {
                    xs.push((x0 + (y - y0) / (y1 - y0) * (x1 - x0), dir));
                }
            }
            if xs.len() < 2 {
                continue;
            }
            xs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut wind = 0i32;
            for i in 0..xs.len() - 1 {
                wind += xs[i].1;
                let inside = if evenodd { (i + 1) % 2 == 1 } else { wind != 0 };
                if inside {
                    span(&mut cov[row * w..(row + 1) * w], xs[i].0, xs[i + 1].0, weight);
                }
            }
        }
    }
    cov
}

/// Adds `weight` times the horizontal coverage of `[x0, x1)` to a row.
fn span(row: &mut [f32], x0: f32, x1: f32, weight: f32) {
    let w = row.len() as f32;
    let (x0, x1) = (x0.clamp(0.0, w), x1.clamp(0.0, w));
    if x1 <= x0 {
        return;
    }
    let (i0, i1) = (x0.floor() as usize, (x1.ceil() as usize).min(row.len()));
    for i in i0..i1 {
        let l = (i as f32).max(x0);
        let r = ((i + 1) as f32).min(x1);
        row[i] += (r - l).max(0.0) * weight;
    }
}

/// The polygons of a stroke of `pts` (a polyline) `width` wide, every one wound the same way so a non-zero fill is their union.
fn stroke_polys(poly: &Poly, width: f32, cap: u8, out: &mut Vec<Poly>) {
    let hw = width / 2.0;
    let mut pts: Vec<(f32, f32)> = vec![];
    for &p in &poly.pts {
        if pts.last().is_none_or(|l| (l.0 - p.0).hypot(l.1 - p.1) > 1e-4) {
            pts.push(p);
        }
    }
    if poly.closed && pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    let n = pts.len();
    let disc = |c: (f32, f32), out: &mut Vec<Poly>| {
        let steps = 16;
        let ring: Vec<(f32, f32)> = (0..steps).map(|i| {
            let a = i as f32 / steps as f32 * std::f32::consts::TAU;
            (c.0 + hw * a.cos(), c.1 + hw * a.sin())
        }).collect();
        out.push(Poly { pts: ring, closed: true });
    };
    let mut quad = |a: (f32, f32), b: (f32, f32), out: &mut Vec<Poly>| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        if len < 1e-6 {
            return;
        }
        let (nx, ny) = (-dy / len * hw, dx / len * hw);
        // the same winding whatever the direction of the segment: from a, along +n, to b, back along -n
        let q = vec![(a.0 + nx, a.1 + ny), (b.0 + nx, b.1 + ny), (b.0 - nx, b.1 - ny), (a.0 - nx, a.1 - ny)];
        out.push(Poly { pts: q, closed: true });
    };
    if n == 1 {
        // a dot: only a round cap shows
        if cap == 1 {
            disc(pts[0], out);
        }
        return;
    }
    let segs = if poly.closed { n } else { n - 1 };
    for i in 0..segs {
        let (mut a, mut b) = (pts[i], pts[(i + 1) % n]);
        if cap == 2 && !poly.closed {
            // square caps: the end segments run half a width longer
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = dx.hypot(dy).max(1e-6);
            if i == 0 {
                a = (a.0 - dx / len * hw, a.1 - dy / len * hw);
            }
            if i == segs - 1 {
                b = (b.0 + dx / len * hw, b.1 + dy / len * hw);
            }
        }
        quad(a, b, out);
    }
    // joins (always round) and round caps
    let joins = if poly.closed { 0..n } else { 1..n - 1 };
    for i in joins {
        disc(pts[i], out);
    }
    if !poly.closed && cap == 1 {
        disc(pts[0], out);
        disc(pts[n - 1], out);
    }
    // a quad's winding follows the sign of the area: make every polygon positive
    for p in out.iter_mut() {
        let area: f32 = (0..p.pts.len()).map(|i| {
            let (a, b) = (p.pts[i], p.pts[(i + 1) % p.pts.len()]);
            a.0 * b.1 - b.0 * a.1
        }).sum();
        if area < 0.0 {
            p.pts.reverse();
        }
    }
}

// ---- paint ----------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Paint {
    Solid([f32; 4]),
    Gradient(Gradient),
}

#[derive(Clone, Debug, PartialEq)]
enum Shader {
    Linear { s: (f32, f32), e: (f32, f32) },
    Radial { c: (f32, f32), r: f32 },
    Sweep { c: (f32, f32) },
}

#[derive(Clone, Debug, PartialEq)]
struct Gradient {
    shader: Shader,
    /// (offset, straight RGBA 0..1), ascending offsets
    stops: Vec<(f32, [f32; 4])>,
    /// 0 clamp, 1 repeat, 2 mirror
    tile: u8,
}

fn color_f(argb: u32) -> [f32; 4] {
    [((argb >> 16) & 255) as f32 / 255.0, ((argb >> 8) & 255) as f32 / 255.0, (argb & 255) as f32 / 255.0, (argb >> 24) as f32 / 255.0]
}

impl Gradient {
    fn color_at(&self, mut t: f32) -> [f32; 4] {
        match self.tile {
            1 => t -= t.floor(),
            2 => {
                let m = t.rem_euclid(2.0);
                t = if m > 1.0 { 2.0 - m } else { m };
            }
            _ => t = t.clamp(0.0, 1.0),
        }
        let st = &self.stops;
        if t <= st[0].0 {
            return st[0].1;
        }
        for w in st.windows(2) {
            if t <= w[1].0 {
                let span = (w[1].0 - w[0].0).max(1e-9);
                let f = (t - w[0].0) / span;
                // interpolated premultiplied, as Android's shaders do
                let (a, b) = (w[0].1, w[1].1);
                let (pa, pb) = (a[3], b[3]);
                let alpha = pa + (pb - pa) * f;
                if alpha <= 0.0 {
                    return [0.0; 4];
                }
                let mix = |i: usize| (a[i] * pa + (b[i] * pb - a[i] * pa) * f) / alpha;
                return [mix(0), mix(1), mix(2), alpha];
            }
        }
        st[st.len() - 1].1
    }

    /// The colour at `(x, y)` in the gradient's own coordinates.
    fn at(&self, x: f32, y: f32) -> [f32; 4] {
        let t = match &self.shader {
            Shader::Linear { s, e } => {
                let (dx, dy) = (e.0 - s.0, e.1 - s.1);
                let d2 = dx * dx + dy * dy;
                if d2 < 1e-12 { 0.0 } else { ((x - s.0) * dx + (y - s.1) * dy) / d2 }
            }
            Shader::Radial { c, r } => (x - c.0).hypot(y - c.1) / r.max(1e-6),
            Shader::Sweep { c } => ((y - c.1).atan2(x - c.0) / std::f32::consts::TAU).rem_euclid(1.0),
        };
        self.color_at(t)
    }
}

fn num_attr(e: &Element, name: &str) -> Option<f32> {
    match &e.android(name)?.value {
        Value::Float(f) => Some(*f),
        Value::Int(i) => Some(*i as f32),
        Value::Hex(h) => Some(*h as f32),
        v @ (Value::Dimension(_) | Value::Fraction(_)) => v.complex_value(),
        _ => e.android(name)?.raw.as_deref()?.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok(),
    }
}

fn int_attr(e: &Element, name: &str) -> Option<i64> {
    match &e.android(name)?.value {
        Value::Int(i) => Some(*i as i64),
        Value::Hex(h) => Some(*h as i64),
        Value::Float(f) => Some(*f as i64),
        _ => e.android(name)?.raw.as_deref()?.parse().ok(),
    }
}

/// A colour attribute: a literal, or a reference to a colour resource (or, through [`paint_attr`], to a gradient file).
fn color_attr(apk: &Apk, e: &Element, name: &str, cfg: &Config) -> Option<[f32; 4]> {
    match &e.android(name)?.value {
        Value::Color(_, c) => Some(color_f(*c)),
        Value::Reference(id) => match apk.resources().ok().flatten()?.resolve(*id, cfg)? {
            Value::Color(_, c) => Some(color_f(c)),
            _ => None,
        },
        _ => None,
    }
}

/// The paint a `fillColor` / `strokeColor` attribute stands for, or a `<aapt:attr name="android:fillColor">` child.
fn paint_attr(apk: &Apk, e: &Element, name: &str, cfg: &Config, depth: usize) -> Option<Paint> {
    if let Some(c) = color_attr(apk, e, name, cfg) {
        return Some(Paint::Solid(c));
    }
    if let Some(a) = e.android(name) {
        // a reference to a gradient drawable file (aapt2 moves inline gradients into their own file)
        if let Value::Reference(_) = a.value {
            let path = apk.file_path(&a.value, cfg)?;
            let doc = apk.xml(&path).ok()?;
            return gradient_of(apk, &doc.root, cfg, depth + 1).map(Paint::Gradient);
        }
    }
    // an inline `<aapt:attr name="android:fillColor"><gradient/></aapt:attr>`
    let want = format!("android:{name}");
    for c in e.elements() {
        if c.name == "attr" && c.plain("name").and_then(|a| a.string()).is_some_and(|n| n == want || n == name) {
            if let Some(g) = c.first_child("gradient") {
                return gradient_of(apk, g, cfg, depth + 1).map(Paint::Gradient);
            }
        }
    }
    None
}

fn gradient_of(apk: &Apk, g: &Element, cfg: &Config, depth: usize) -> Option<Gradient> {
    if g.name != "gradient" || depth > MAX_DEPTH {
        return None;
    }
    let mut stops: Vec<(f32, [f32; 4])> = vec![];
    for it in g.children_named("item") {
        if let (Some(off), Some(c)) = (num_attr(it, "offset"), color_attr(apk, it, "color", cfg)) {
            stops.push((off, c));
        }
    }
    if stops.is_empty() {
        // `startColor` / `centerColor` / `endColor`
        let s = color_attr(apk, g, "startColor", cfg)?;
        let e = color_attr(apk, g, "endColor", cfg)?;
        stops.push((0.0, s));
        if let Some(c) = color_attr(apk, g, "centerColor", cfg) {
            stops.push((num_attr(g, "centerOffset").unwrap_or(0.5), c));
        }
        stops.push((1.0, e));
    }
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let shader = match int_attr(g, "type").unwrap_or(0) {
        1 => Shader::Radial { c: (num_attr(g, "centerX").unwrap_or(0.0), num_attr(g, "centerY").unwrap_or(0.0)), r: num_attr(g, "gradientRadius")? },
        2 => Shader::Sweep { c: (num_attr(g, "centerX").unwrap_or(0.0), num_attr(g, "centerY").unwrap_or(0.0)) },
        _ => Shader::Linear {
            s: (num_attr(g, "startX").unwrap_or(0.0), num_attr(g, "startY").unwrap_or(0.0)),
            e: (num_attr(g, "endX").unwrap_or(0.0), num_attr(g, "endY").unwrap_or(0.0)),
        },
    };
    Some(Gradient { shader, stops, tile: int_attr(g, "tileMode").unwrap_or(0).clamp(0, 2) as u8 })
}

// ---- drawing --------------------------------------------------------------------------------------------------------------------------

struct Canvas {
    w: usize,
    h: usize,
    /// premultiplied RGBA 0..1
    px: Vec<[f32; 4]>,
}

impl Canvas {
    /// Paints `paint` (in the coordinates `inv` maps pixels to) through `cov` and the optional `clip`, with `alpha`.
    fn paint(&mut self, cov: &[f32], clip: Option<&[f32]>, paint: &Paint, inv: Option<Mat>, alpha: f32) {
        for y in 0..self.h {
            for x in 0..self.w {
                let i = y * self.w + x;
                let mut a = cov[i].min(1.0);
                if a <= 0.0 {
                    continue;
                }
                if let Some(c) = clip {
                    a *= c[i];
                }
                let col = match paint {
                    Paint::Solid(c) => *c,
                    Paint::Gradient(g) => {
                        let (lx, ly) = inv.map_or((x as f32 + 0.5, y as f32 + 0.5), |m| m.apply(x as f32 + 0.5, y as f32 + 0.5));
                        g.at(lx, ly)
                    }
                };
                let sa = col[3] * alpha * a;
                if sa <= 0.0 {
                    continue;
                }
                let d = &mut self.px[i];
                let k = 1.0 - sa;
                d[0] = col[0] * sa + d[0] * k;
                d[1] = col[1] * sa + d[1] * k;
                d[2] = col[2] * sa + d[2] * k;
                d[3] = sa + d[3] * k;
            }
        }
    }
}

fn group_matrix(g: &Element) -> Mat {
    let (px, py) = (num_attr(g, "pivotX").unwrap_or(0.0), num_attr(g, "pivotY").unwrap_or(0.0));
    let (tx, ty) = (num_attr(g, "translateX").unwrap_or(0.0), num_attr(g, "translateY").unwrap_or(0.0));
    let (sx, sy) = (num_attr(g, "scaleX").unwrap_or(1.0), num_attr(g, "scaleY").unwrap_or(1.0));
    let rot = num_attr(g, "rotation").unwrap_or(0.0);
    // translate, then rotate and scale about the pivot
    Mat::translate(tx + px, ty + py).mul(Mat::rotate(rot)).mul(Mat::scale(sx, sy)).mul(Mat::translate(-px, -py))
}

fn to_pixels(polys: &[Poly], m: &Mat) -> Vec<Poly> {
    polys.iter().map(|p| Poly { pts: p.pts.iter().map(|&(x, y)| m.apply(x, y)).collect(), closed: p.closed }).collect()
}

struct Ctx<'a> {
    apk: &'a Apk,
    cfg: &'a Config,
    canvas: Canvas,
}

fn draw_children(cx: &mut Ctx, parent: &Element, m: Mat, clip: Option<&[f32]>, alpha: f32, depth: usize) {
    // `clip-path`s of a group clip the siblings that FOLLOW them (and its own subtree)
    let mut clip_here: Option<Vec<f32>> = clip.map(|c| c.to_vec());
    for e in parent.elements() {
        match e.name.as_str() {
            "clip-path" => {
                let Some(polys) = e.android("pathData").and_then(|a| a.string()).and_then(parse_path) else { continue };
                let c = coverage(cx.canvas.w, cx.canvas.h, &to_pixels(&polys, &m), false);
                clip_here = Some(match clip_here.take() {
                    Some(old) => old.iter().zip(&c).map(|(a, b)| a * b.min(1.0)).collect(),
                    None => c.iter().map(|v| v.min(1.0)).collect(),
                });
            }
            "group" => {
                if depth < MAX_DEPTH * 8 {
                    draw_children(cx, e, m.mul(group_matrix(e)), clip_here.as_deref(), alpha, depth + 1);
                }
            }
            "path" => draw_path(cx, e, m, clip_here.as_deref(), alpha, depth),
            _ => {}
        }
    }
}

fn draw_path(cx: &mut Ctx, e: &Element, m: Mat, clip: Option<&[f32]>, alpha: f32, depth: usize) {
    let Some(polys) = e.android("pathData").and_then(|a| a.string()).and_then(parse_path) else { return };
    let pix = to_pixels(&polys, &m);
    let inv = m.invert();
    // android:fillType: 0 non-zero, 1 even-odd
    let evenodd = int_attr(e, "fillType").unwrap_or(0) == 1;
    if let Some(p) = paint_attr(cx.apk, e, "fillColor", cx.cfg, depth) {
        let cov = coverage(cx.canvas.w, cx.canvas.h, &pix, evenodd);
        let a = num_attr(e, "fillAlpha").unwrap_or(1.0);
        cx.canvas.paint(&cov, clip, &p, inv, alpha * a);
    }
    let width = num_attr(e, "strokeWidth").unwrap_or(0.0);
    if width > 0.0 {
        if let Some(p) = paint_attr(cx.apk, e, "strokeColor", cx.cfg, depth) {
            // strokes are built in pixel space: the width is scaled with the transform
            let w = width * m.mean_scale();
            let cap = int_attr(e, "strokeLineCap").unwrap_or(0) as u8;
            let mut sp = vec![];
            for poly in &pix {
                stroke_polys(poly, w, cap, &mut sp);
            }
            let cov = coverage(cx.canvas.w, cx.canvas.h, &sp, false);
            let a = num_attr(e, "strokeAlpha").unwrap_or(1.0);
            cx.canvas.paint(&cov, clip, &p, inv, alpha * a);
        }
    }
}

/// Draws the `<vector>` element `root` (read from `apk`, resources resolved for `cfg`) into a `size` x `size` straight-RGBA image, the whole
/// viewport stretched over it. `None` when `root` is not a vector or has no usable viewport.
pub fn render_vector(apk: &Apk, root: &Element, cfg: &Config, size: usize) -> Option<Image> {
    if root.name != "vector" || size == 0 || size > 2048 {
        return None;
    }
    let (vw, vh) = (num_attr(root, "viewportWidth")?, num_attr(root, "viewportHeight")?);
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let m = Mat::scale(size as f32 / vw, size as f32 / vh);
    let mut cx = Ctx { apk, cfg, canvas: Canvas { w: size, h: size, px: vec![[0.0; 4]; size * size] } };
    draw_children(&mut cx, root, m, None, num_attr(root, "alpha").unwrap_or(1.0), 0);
    let mut rgba = Vec::with_capacity(size * size * 4);
    for p in &cx.canvas.px {
        let a = p[3];
        if a <= 0.0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let q = |v: f32| ((v / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            rgba.extend_from_slice(&[q(p[0]), q(p[1]), q(p[2]), (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8]);
        }
    }
    Some(Image { w: size, h: size, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &Image, x: usize, y: usize) -> [u8; 4] {
        let i = (y * img.w + x) * 4;
        [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
    }

    #[test]
    fn path_data_commands() {
        // relative / absolute, implicit repeats, H V, Z
        let p = parse_path("M10,10 l10,0 0,10 H10 V10 z").unwrap();
        assert_eq!(p.len(), 1);
        assert!(p[0].closed);
        assert_eq!(p[0].pts, vec![(10.0, 10.0), (20.0, 10.0), (20.0, 20.0), (10.0, 20.0), (10.0, 10.0)]);
        // numbers glued by signs and dots, an exponent
        let p = parse_path("M1.5.5-2e1-3").unwrap();
        assert_eq!(p[0].pts[0], (1.5, 0.5));
        assert_eq!(p[0].pts[1], (-20.0, -3.0));
        // two subpaths
        assert_eq!(parse_path("M0,0L1,1M5,5L6,6").unwrap().len(), 2);
        // a curve ends on its end point
        let p = parse_path("M0,0C10,0 10,10 0,10").unwrap();
        assert_eq!(*p[0].pts.last().unwrap(), (0.0, 10.0));
        // arc flags glued to the numbers after them: a half circle of radius 5 through (5,-5) and (10,0)
        let p = parse_path("M0,0a5,5 0 0110,0").unwrap();
        let top = p[0].pts.iter().map(|q| q.1).fold(0.0f32, f32::min);
        assert!((top + 5.0).abs() < 0.05, "top {top}");
        // garbage
        assert!(parse_path("5,5").is_none());
        assert!(parse_path("M1").is_none());
    }

    #[test]
    fn coverage_of_a_square_and_antialiasing() {
        let sq = Poly { pts: vec![(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)], closed: true };
        let c = coverage(4, 4, &[sq], false);
        assert!((c[5] - 1.0).abs() < 1e-4 && (c[10] - 1.0).abs() < 1e-4);
        assert_eq!(c[0], 0.0);
        // half a pixel in: half covered
        let half = Poly { pts: vec![(0.5, 0.0), (4.0, 0.0), (4.0, 4.0), (0.5, 4.0)], closed: true };
        let c = coverage(4, 4, &[half], false);
        assert!((c[0] - 0.5).abs() < 1e-4, "{}", c[0]);
        // even-odd: a square inside a square is a hole; non-zero (same winding) fills it
        let outer = Poly { pts: vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)], closed: true };
        let inner = Poly { pts: vec![(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)], closed: true };
        assert!(coverage(4, 4, &[outer.clone(), inner.clone()], true)[5] < 1e-4);
        assert!((coverage(4, 4, &[outer, inner], false)[5] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn gradient_colours() {
        let g = Gradient {
            shader: Shader::Linear { s: (0.0, 0.0), e: (10.0, 0.0) },
            stops: vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])],
            tile: 0,
        };
        assert_eq!(g.at(-5.0, 0.0), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(g.at(50.0, 0.0), [0.0, 0.0, 1.0, 1.0]);
        let mid = g.at(5.0, 3.0);
        assert!((mid[0] - 0.5).abs() < 1e-4 && (mid[2] - 0.5).abs() < 1e-4);
        // a radial one: the centre is the first stop
        let r = Gradient { shader: Shader::Radial { c: (5.0, 5.0), r: 5.0 }, stops: g.stops.clone(), tile: 0 };
        assert_eq!(r.at(5.0, 5.0), [1.0, 0.0, 0.0, 1.0]);
        // fading to transparent white keeps the colour white (premultiplied interpolation)
        let f = Gradient { shader: g.shader.clone(), stops: vec![(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 0.0])], tile: 0 };
        let c = f.at(5.0, 0.0);
        assert!((c[0] - 1.0).abs() < 1e-4 && (c[3] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn transforms() {
        // translate then scale about a pivot
        let g = Mat::translate(10.0, 0.0).mul(Mat::scale(2.0, 2.0));
        assert_eq!(g.apply(1.0, 1.0), (12.0, 2.0));
        let inv = g.invert().unwrap();
        let (x, y) = inv.apply(12.0, 2.0);
        assert!((x - 1.0).abs() < 1e-5 && (y - 1.0).abs() < 1e-5);
        // a quarter turn about the origin
        let r = Mat::rotate(90.0).apply(1.0, 0.0);
        assert!(r.0.abs() < 1e-5 && (r.1 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn strokes_are_a_union() {
        // an L-shaped polyline, 2 wide: the corner is covered once, not cancelled
        let l = Poly { pts: vec![(1.0, 1.0), (5.0, 1.0), (5.0, 5.0)], closed: false };
        let mut out = vec![];
        stroke_polys(&l, 2.0, 0, &mut out);
        let c = coverage(6, 6, &out, false);
        assert!((c[7] - 1.0).abs() < 1e-3, "inside the first segment {}", c[7]);
        assert!((c[4 * 6 + 5] - 1.0).abs() < 1e-3 || (c[4 * 6 + 4] - 1.0).abs() < 1e-3, "second segment");
        assert!(c[3 * 6 + 1] < 1e-3, "away from the line");
    }

    /// An APK-less smoke test of the drawing code path through `draw_path` is in `icon.rs` (a fixture icon); here only the Image shape.
    #[test]
    fn rejects_non_vectors() {
        let apk = Apk::from_bytes(include_bytes!("../../rbapk/tests/fixtures/basic.apk").to_vec()).unwrap();
        let cfg = Config::phone(480, 36);
        assert!(render_vector(&apk, &Element::new("shape"), &cfg, 64).is_none());
        let _ = px;
    }
}
