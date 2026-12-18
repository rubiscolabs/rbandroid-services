//! Client-side window decorations: the geometry, the hit testing and the CPU drawing of the title bar, the buttons, the resize borders
//! and the shadow of an Android window on a compositor that does not draw them (GNOME / mutter has no `xdg-decoration`).
//!
//! Everything in this module is pure (no Wayland, no I/O) and unit tested; [`crate::presenter`] owns the surfaces and feeds it.
//!
//! **Coordinates.** *Window coordinates* are logical pixels with the origin at the top left of the **window geometry** (what
//! `xdg_surface.set_window_geometry` and `xdg_toplevel.configure` talk about): the title bar is `y in 0..BAR_H`, the Android content
//! is `y >= BAR_H`. The shadow and the outer part of the resize border lie OUTSIDE the geometry (negative coordinates, or beyond the
//! size); the compositor does not count them as the window's size (they are never part of a configure, a maximize or a tiling) and
//! the Android display is the content only: the bar and the shadow are never part of it.
//!
//! **Pieces.** The decoration is five subsurfaces *below* the toplevel's own surface (so they never interleave with the Android
//! layers above it): the bar (inside the geometry) and four strips of shadow around it. The toplevel's surface (a transparent
//! backdrop stretched over the geometry) takes every pointer / touch event inside the geometry, and the strips take the ones in the
//! outer resize border (they alone have an input region).

use crate::font;

/// Height of the title bar, logical pixels.
pub const BAR_H: i32 = 36;
/// Width of a title bar button (the whole bar height is its hit area).
pub const BTN_W: i32 = 38;
/// The shadow ring around the geometry.
pub const SHADOW: i32 = 12;
/// How far the resize border reaches outside the geometry (<= `SHADOW`) and inside it.
pub const RESIZE_OUT: i32 = 8;
pub const RESIZE_IN: i32 = 5;
/// Length of the corner zones along an edge.
pub const CORNER: i32 = 16;
/// Corner radius of the bar (top corners only: the Android content below is square).
pub const RADIUS: i32 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Edge {
    /// `xdg_toplevel.resize_edge`.
    pub fn xdg(self) -> u32 {
        match self {
            Edge::Top => 1,
            Edge::Bottom => 2,
            Edge::Left => 4,
            Edge::TopLeft => 5,
            Edge::BottomLeft => 6,
            Edge::Right => 8,
            Edge::TopRight => 9,
            Edge::BottomRight => 10,
        }
    }
    /// `wp_cursor_shape_device_v1.shape`.
    pub fn cursor(self) -> u32 {
        match self {
            Edge::Top => 19,
            Edge::Bottom => 22,
            Edge::Left => 25,
            Edge::Right => 18,
            Edge::TopLeft => 21,
            Edge::TopRight => 20,
            Edge::BottomLeft => 24,
            Edge::BottomRight => 23,
        }
    }
}

/// Where a point of the window lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Android content (coordinates relative to its top left: `y - BAR_H`).
    Content,
    /// The draggable part of the title bar.
    Title,
    Button(Button),
    Resize(Edge),
    /// Outside the window and its resize border.
    Outside,
}

impl Hit {
    /// `wp_cursor_shape_device_v1.shape` for the pointer over this.
    pub fn cursor(self) -> u32 {
        match self {
            Hit::Resize(e) => e.cursor(),
            _ => 1, // default
        }
    }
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
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }
    pub fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> i32 {
        self.y1 - self.y0
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
    pub fn is_empty(&self) -> bool {
        self.w() <= 0 || self.h() <= 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PieceKind {
    Bar,
    ShadowTop,
    ShadowBottom,
    ShadowLeft,
    ShadowRight,
    /// A solid colour behind the Android content (the window's background): shown where the app's picture does not cover the window yet
    /// (a window that grew, a relaunch), never a stretched picture.
    Fill,
}

/// One decoration subsurface: where it is in window coordinates and what part of it takes pointer input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub kind: PieceKind,
    pub rect: Rect,
    /// Input region in window coordinates (`None`: the piece takes no input).
    pub input: Option<Rect>,
}

/// The decorations of one window: its shape decides everything below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The window's background colour fills the content area behind the Android layers.
    pub fill: bool,
    /// Android content size, logical pixels.
    pub content: (i32, i32),
    /// A title bar is drawn (client-side decorations, not fullscreen).
    pub bar: bool,
    /// Shadow and outer resize border (not maximized / fullscreen).
    pub shadow: bool,
    /// Resize edges are active (not maximized / fullscreen; the toplevel is resizable).
    pub resizable: bool,
}

impl Frame {
    pub fn bar_h(&self) -> i32 {
        if self.bar {
            BAR_H
        } else {
            0
        }
    }
    /// The window geometry (`set_window_geometry`, configure sizes): the content plus the bar, never the shadow.
    pub fn geometry(&self) -> (i32, i32) {
        (self.content.0, self.content.1 + self.bar_h())
    }

    /// Rectangle of a title bar button. Close is the rightmost; they have the bar's full height.
    pub fn button_rect(&self, b: Button) -> Rect {
        let (gw, _) = self.geometry();
        let i = match b {
            Button::Close => 1,
            Button::Maximize => 2,
            Button::Minimize => 3,
        };
        Rect::new(gw - i * BTN_W - 4, 0, gw - (i - 1) * BTN_W - 4, BAR_H)
    }

    /// The buttons that fit (a very narrow window loses the left ones first, never the close button).
    pub fn buttons(&self) -> Vec<Button> {
        let (gw, _) = self.geometry();
        let mut v = vec![];
        for (b, need) in [(Button::Close, 120), (Button::Maximize, 190), (Button::Minimize, 260)] {
            if gw >= need {
                v.push(b);
            }
        }
        v
    }

    /// Where a point in window coordinates lands.
    pub fn hit(&self, x: i32, y: i32) -> Hit {
        let (gw, gh) = self.geometry();
        if self.resizable && self.bar {
            if let Some(e) = self.edge_at(x, y, gw, gh) {
                return Hit::Resize(e);
            }
        }
        let inside = x >= 0 && x < gw && y >= 0 && y < gh;
        if !inside {
            return Hit::Outside;
        }
        if self.bar && y < BAR_H {
            for b in self.buttons() {
                if self.button_rect(b).contains(x, y) {
                    return Hit::Button(b);
                }
            }
            return Hit::Title;
        }
        Hit::Content
    }

    fn edge_at(&self, x: i32, y: i32, gw: i32, gh: i32) -> Option<Edge> {
        let (out, inn) = if self.shadow { (RESIZE_OUT, RESIZE_IN) } else { (0, RESIZE_IN) };
        if x < -out || x >= gw + out || y < -out || y >= gh + out {
            return None;
        }
        let mut h = if x < inn { Some(false) } else if x >= gw - inn { Some(true) } else { None };
        let mut v = if y < inn { Some(false) } else if y >= gh - inn { Some(true) } else { None };
        // along an edge, the ends are the corners
        if h.is_some() && v.is_none() {
            if y < CORNER {
                v = Some(false)
            } else if y >= gh - CORNER {
                v = Some(true)
            }
        }
        if v.is_some() && h.is_none() {
            if x < CORNER {
                h = Some(false)
            } else if x >= gw - CORNER {
                h = Some(true)
            }
        }
        match (h, v) {
            (None, None) => None,
            (Some(false), None) => Some(Edge::Left),
            (Some(true), None) => Some(Edge::Right),
            (None, Some(false)) => Some(Edge::Top),
            (None, Some(true)) => Some(Edge::Bottom),
            (Some(false), Some(false)) => Some(Edge::TopLeft),
            (Some(true), Some(false)) => Some(Edge::TopRight),
            (Some(false), Some(true)) => Some(Edge::BottomLeft),
            (Some(true), Some(true)) => Some(Edge::BottomRight),
        }
    }

    /// The subsurfaces of the decoration, in window coordinates.
    pub fn pieces(&self) -> Vec<Piece> {
        let (gw, gh) = self.geometry();
        let mut v = vec![];
        if self.fill && self.content.0 > 0 && self.content.1 > 0 {
            v.push(Piece { kind: PieceKind::Fill, rect: Rect::new(0, self.bar_h(), gw, gh), input: None });
        }
        if self.bar {
            v.push(Piece { kind: PieceKind::Bar, rect: Rect::new(0, 0, gw, BAR_H), input: None });
        }
        if self.shadow && self.bar {
            let m = SHADOW;
            let o = RESIZE_OUT;
            let resize = self.resizable;
            let inp = |r: Rect| if resize { Some(r) } else { None };
            v.push(Piece { kind: PieceKind::ShadowTop, rect: Rect::new(-m, -m, gw + m, 0), input: inp(Rect::new(-o, -o, gw + o, 0)) });
            v.push(Piece { kind: PieceKind::ShadowBottom, rect: Rect::new(-m, gh, gw + m, gh + m), input: inp(Rect::new(-o, gh, gw + o, gh + o)) });
            v.push(Piece { kind: PieceKind::ShadowLeft, rect: Rect::new(-m, 0, 0, gh), input: inp(Rect::new(-o, 0, 0, gh)) });
            v.push(Piece { kind: PieceKind::ShadowRight, rect: Rect::new(gw, 0, gw + m, gh), input: inp(Rect::new(gw, 0, gw + o, gh)) });
        }
        v
    }
}

/// Logical -> device pixels at `scale120` (scale x 120), rounded.
pub fn px(v: i32, scale120: u32) -> i32 {
    ((v as i64 * scale120 as i64 + 60).div_euclid(120)) as i32
}

/// The size in device pixels of a decoration piece.
pub fn piece_px(r: &Rect, scale120: u32) -> (i32, i32) {
    (px(r.w(), scale120).max(1), px(r.h(), scale120).max(1))
}

// ---- the window's own geometry rules ------------------------------------------------------------------------------------

/// The content size (Android pixels follow from it) a configure of `geometry` size gives, `None` when the compositor leaves the size to
/// the client (0 x 0 or a bar taller than the window).
pub fn content_from_geometry(geometry: (i32, i32), bar_h: i32) -> Option<(i32, i32)> {
    (geometry.0 > 0 && geometry.1 > bar_h).then_some((geometry.0, geometry.1 - bar_h))
}

/// Smallest / largest content size (logical pixels). Android apps lay out from 320 dp wide; below that nothing is usable.
pub const MIN_CONTENT: (i32, i32) = (320, 480);
pub const MAX_CONTENT: (i32, i32) = (4096, 4096);

/// Clamps a content size into `[MIN_CONTENT, MAX_CONTENT]` (only for sizes the user or we choose, never for a compositor's configure: a tiled
/// or maximized window takes what the compositor says).
pub fn clamp_content(c: (i32, i32)) -> (i32, i32) {
    (c.0.clamp(MIN_CONTENT.0, MAX_CONTENT.0), c.1.clamp(MIN_CONTENT.1, MAX_CONTENT.1))
}

// ---- drawing --------------------------------------------------------------------------------------------------------------

/// A premultiplied ARGB8888 picture (`wl_shm` format ARGB8888 on a little endian machine: `0xAARRGGBB` words).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixmap {
    pub w: i32,
    pub h: i32,
    pub data: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    pub fn hex(rgb: u32, a: f32) -> Rgba {
        Rgba(((rgb >> 16) & 255) as f32 / 255.0, ((rgb >> 8) & 255) as f32 / 255.0, (rgb & 255) as f32 / 255.0, a)
    }
}

impl Pixmap {
    pub fn new(w: i32, h: i32) -> Pixmap {
        Pixmap { w, h, data: vec![0; (w.max(0) * h.max(0)) as usize] }
    }
    pub fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.data.len() * 4);
        for p in &self.data {
            v.extend_from_slice(&p.to_le_bytes());
        }
        v
    }
    pub fn get(&self, x: i32, y: i32) -> u32 {
        self.data[(y * self.w + x) as usize]
    }
    /// Source-over of a straight colour with extra coverage.
    pub fn blend(&mut self, x: i32, y: i32, c: Rgba, cov: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let a = (c.3 * cov).clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        let d = self.data[i];
        let (da, dr, dg, db) = ((d >> 24) as f32 / 255.0, ((d >> 16) & 255) as f32 / 255.0, ((d >> 8) & 255) as f32 / 255.0, (d & 255) as f32 / 255.0);
        let inv = 1.0 - a;
        let (oa, or, og, ob) = (a + da * inv, c.0 * a + dr * inv, c.1 * a + dg * inv, c.2 * a + db * inv);
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        self.data[i] = (q(oa) << 24) | (q(or) << 16) | (q(og) << 8) | q(ob);
    }
    pub fn fill(&mut self, c: Rgba) {
        for y in 0..self.h {
            for x in 0..self.w {
                self.blend(x, y, c, 1.0);
            }
        }
    }
    /// Fills a rectangle (device pixels) with a straight colour.
    pub fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgba) {
        for y in y0.max(0)..y1.min(self.h) {
            for x in x0.max(0)..x1.min(self.w) {
                self.blend(x, y, c, 1.0);
            }
        }
    }
    /// An anti aliased disc.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgba) {
        let (x0, x1, y0, y1) = ((cx - r - 1.0).floor() as i32, (cx + r + 1.0).ceil() as i32, (cy - r - 1.0).floor() as i32, (cy + r + 1.0).ceil() as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = (((x as f32 + 0.5) - cx).powi(2) + ((y as f32 + 0.5) - cy).powi(2)).sqrt() - r;
                self.blend(x, y, c, (0.5 - d).clamp(0.0, 1.0));
            }
        }
    }
    /// An anti aliased line segment of width `w` with round-less (butt) ends is approximated by a capsule.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: Rgba) {
        let (x0, x1) = ((a.0.min(b.0) - w - 1.0).floor() as i32, (a.0.max(b.0) + w + 1.0).ceil() as i32);
        let (y0, y1) = ((a.1.min(b.1) - w - 1.0).floor() as i32, (a.1.max(b.1) + w + 1.0).ceil() as i32);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in y0..y1 {
            for x in x0..x1 {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
                let d = ((px - t * dx).powi(2) + (py - t * dy).powi(2)).sqrt() - w / 2.0;
                self.blend(x, y, c, (0.5 - d).clamp(0.0, 1.0));
            }
        }
    }
    /// A rectangle outline (`w` thick, inside the rectangle).
    pub fn rect_outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Rgba) {
        let h = w / 2.0;
        self.line((x0 + h, y0 + h), (x1 - h, y0 + h), w, c);
        self.line((x1 - h, y0 + h), (x1 - h, y1 - h), w, c);
        self.line((x1 - h, y1 - h), (x0 + h, y1 - h), w, c);
        self.line((x0 + h, y1 - h), (x0 + h, y0 + h), w, c);
    }
}

/// Colours of one theme (light / dark) in the look of GNOME's header bars.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bar: Rgba,
    pub bar_inactive: Rgba,
    pub fg: Rgba,
    pub fg_inactive: Rgba,
    pub separator: Rgba,
    pub hover: Rgba,
    pub pressed: Rgba,
    pub close_hover: Rgba,
    pub outline: Rgba,
}

impl Palette {
    pub fn new(dark: bool) -> Palette {
        if dark {
            Palette {
                bar: Rgba::hex(0x303030, 1.0),
                bar_inactive: Rgba::hex(0x242424, 1.0),
                fg: Rgba::hex(0xffffff, 1.0),
                fg_inactive: Rgba::hex(0x9a9a9a, 1.0),
                separator: Rgba::hex(0x000000, 0.45),
                hover: Rgba::hex(0xffffff, 0.12),
                pressed: Rgba::hex(0xffffff, 0.22),
                close_hover: Rgba::hex(0xc0392b, 1.0),
                outline: Rgba::hex(0xffffff, 0.14),
            }
        } else {
            Palette {
                bar: Rgba::hex(0xebebeb, 1.0),
                bar_inactive: Rgba::hex(0xfafafa, 1.0),
                fg: Rgba::hex(0x2e3436, 1.0),
                fg_inactive: Rgba::hex(0x8c8f91, 1.0),
                separator: Rgba::hex(0x000000, 0.18),
                hover: Rgba::hex(0x000000, 0.09),
                pressed: Rgba::hex(0x000000, 0.17),
                close_hover: Rgba::hex(0xe5483c, 1.0),
                outline: Rgba::hex(0x000000, 0.22),
            }
        }
    }
}

/// What the bar shows.
#[derive(Clone, Debug, PartialEq)]
pub struct BarState {
    pub title: String,
    pub active: bool,
    pub maximized: bool,
    pub dark: bool,
    pub hover: Option<Button>,
    pub pressed: Option<Button>,
}

/// Draws the title bar of a window whose geometry is `gw` logical pixels wide, at `scale120`.
pub fn paint_bar(frame: &Frame, s: &BarState, scale120: u32) -> Pixmap {
    let (gw, _) = frame.geometry();
    let (w, h) = (px(gw, scale120).max(1), px(BAR_H, scale120).max(1));
    let sc = scale120 as f32 / 120.0;
    let pal = Palette::new(s.dark);
    let mut pm = Pixmap::new(w, h);
    // the bar with rounded top corners (a maximized window is square)
    let r = if s.maximized { 0.0 } else { RADIUS as f32 * sc };
    let bg = if s.active { pal.bar } else { pal.bar_inactive };
    for y in 0..h {
        for x in 0..w {
            let cov = corner_coverage(x, y, w, r);
            pm.blend(x, y, bg, cov);
        }
    }
    // the separator on the bottom edge
    let sep = (sc.round() as i32).max(1);
    pm.fill_rect(0, h - sep, w, h, pal.separator);
    let fg = if s.active { pal.fg } else { pal.fg_inactive };
    // the buttons
    let buttons = frame.buttons();
    for b in &buttons {
        let rc = frame.button_rect(*b);
        let (cx, cy) = ((rc.x0 + rc.x1) as f32 / 2.0 * sc, rc.h() as f32 / 2.0 * sc);
        let bg = match (s.pressed == Some(*b), s.hover == Some(*b)) {
            (true, _) => Some(if *b == Button::Close { pal.close_hover } else { pal.pressed }),
            (false, true) => Some(if *b == Button::Close { pal.close_hover } else { pal.hover }),
            _ => None,
        };
        if let Some(c) = bg {
            pm.fill_circle(cx, cy, 11.5 * sc, c);
        }
        let on_red = *b == Button::Close && (s.hover == Some(*b) || s.pressed == Some(*b));
        let ic = if on_red { Rgba(1.0, 1.0, 1.0, 1.0) } else { fg };
        let lw = (1.4 * sc).max(1.0);
        let a = 4.5 * sc;
        match b {
            Button::Close => {
                pm.line((cx - a, cy - a), (cx + a, cy + a), lw, ic);
                pm.line((cx - a, cy + a), (cx + a, cy - a), lw, ic);
            }
            Button::Minimize => pm.line((cx - a, cy + a * 0.7), (cx + a, cy + a * 0.7), lw, ic),
            Button::Maximize => {
                if s.maximized {
                    // restore: two overlapping squares
                    let q = a * 0.8;
                    pm.rect_outline(cx - a, cy - q + 1.5 * sc, cx + q - 1.5 * sc, cy + a, lw, ic);
                    pm.line((cx - q + 1.5 * sc + lw, cy - a), (cx + a, cy - a), lw, ic);
                    pm.line((cx + a, cy - a), (cx + a, cy + q - 1.5 * sc), lw, ic);
                } else {
                    pm.rect_outline(cx - a, cy - a, cx + a, cy + a, lw, ic);
                }
            }
        }
    }
    // the title, centred in what the buttons leave, with an ellipsis
    let left = 12.0 * sc;
    let right_edge = buttons.last().map(|b| frame.button_rect(*b).x0).unwrap_or(gw) as f32 * sc - 8.0 * sc;
    let avail = (right_edge - left).max(0.0);
    let font_px = 13.5 * sc;
    let run = font::layout(&s.title, font_px, avail);
    let (asc, desc) = font::metrics(font_px);
    let baseline = (h as f32 - (asc - desc)) / 2.0 + asc - sep as f32 / 2.0;
    let centred = (gw as f32 * sc - run.width) / 2.0;
    let x0 = if centred >= left && centred + run.width <= right_edge { centred } else { left };
    font::draw(&run, font_px, x0, baseline, &mut |x, y, cov| pm.blend(x, y, fg, cov));
    pm
}

/// Coverage of pixel (x, y) of a bar `w` wide whose top two corners have radius `r` (1.0 inside).
fn corner_coverage(x: i32, y: i32, w: i32, r: f32) -> f32 {
    if r <= 0.0 {
        return 1.0;
    }
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let cx = if fx < r { r } else if fx > w as f32 - r { w as f32 - r } else { return 1.0 };
    if fy >= r {
        return 1.0;
    }
    let d = ((fx - cx).powi(2) + (fy - r).powi(2)).sqrt() - r;
    (0.5 - d).clamp(0.0, 1.0)
}

/// Draws one strip of the shadow ring. `piece` is the strip, `frame` the window (window coordinates; the geometry rectangle is the shadow
/// caster, lowered by 2 logical pixels).
pub fn paint_shadow(frame: &Frame, piece: &Piece, active: bool, dark: bool, scale120: u32) -> Pixmap {
    let (gw, gh) = frame.geometry();
    let (w, h) = piece_px(&piece.rect, scale120);
    let sc = scale120 as f32 / 120.0;
    let pal = Palette::new(dark);
    let mut pm = Pixmap::new(w, h);
    let strength = if active { 0.34 } else { 0.18 };
    let reach = SHADOW as f32 * sc;
    for y in 0..h {
        for x in 0..w {
            // window coordinates of the pixel's centre, in device pixels
            let wx = piece.rect.x0 as f32 * sc + x as f32 + 0.5;
            let wy = piece.rect.y0 as f32 * sc + y as f32 + 0.5;
            // distance outside the geometry rectangle (lowered a little for the light from above)
            let dx = (-wx).max(wx - gw as f32 * sc).max(0.0);
            let dy = (-(wy - 2.0 * sc)).max((wy - 2.0 * sc) - gh as f32 * sc).max(0.0);
            let d = (dx * dx + dy * dy).sqrt();
            let t = (1.0 - d / reach).clamp(0.0, 1.0);
            let a = strength * t * t * t;
            if a > 0.0 {
                pm.blend(x, y, Rgba(0.0, 0.0, 0.0, 1.0), a);
            }
            // a hairline just outside the geometry
            let od = (-wx).max(wx - gw as f32 * sc).max(-wy).max(wy - gh as f32 * sc);
            if od >= 0.0 && od < sc.max(1.0) {
                pm.blend(x, y, pal.outline, 1.0);
            }
        }
    }
    pm
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame { fill: false, content: (420, 760), bar: true, shadow: true, resizable: true }
    }

    #[test]
    fn geometry_is_content_plus_bar_and_never_the_shadow() {
        let f = frame();
        assert_eq!(f.geometry(), (420, 796));
        assert_eq!(Frame { bar: false, ..f }.geometry(), (420, 760));
        assert_eq!(content_from_geometry((420, 796), BAR_H), Some((420, 760)));
        assert_eq!(content_from_geometry((0, 0), BAR_H), None);
        assert_eq!(content_from_geometry((300, BAR_H), BAR_H), None);
        assert_eq!(content_from_geometry((300, 500), 0), Some((300, 500)));
        assert_eq!(clamp_content((100, 100)), MIN_CONTENT);
        assert_eq!(clamp_content((10_000, 700)), (MAX_CONTENT.0, 700));
    }

    #[test]
    fn hit_testing_the_bar_the_buttons_the_content_and_the_outside() {
        let f = frame();
        assert_eq!(f.hit(200, 18), Hit::Title);
        assert_eq!(f.hit(200, 36), Hit::Content);
        assert_eq!(f.hit(200, 700), Hit::Content);
        // the buttons, close rightmost, inside the bar
        let c = f.button_rect(Button::Close);
        assert_eq!(f.hit((c.x0 + c.x1) / 2, 18), Hit::Button(Button::Close));
        let m = f.button_rect(Button::Maximize);
        assert_eq!(m.x1, c.x0);
        assert_eq!(f.hit(m.x0 + 3, 18), Hit::Button(Button::Maximize));
        let n = f.button_rect(Button::Minimize);
        assert_eq!(f.hit(n.x0 + 3, 18), Hit::Button(Button::Minimize));
        assert_eq!(f.hit(n.x0 - 1, 18), Hit::Title);
        // far outside the border
        assert_eq!(f.hit(-RESIZE_OUT - 1, 300), Hit::Outside);
        assert_eq!(f.hit(300, 796 + RESIZE_OUT), Hit::Outside);
    }

    #[test]
    fn resize_edges_are_eight_pixels_outside_and_five_inside_with_corners() {
        let f = frame();
        let (gw, gh) = f.geometry();
        // left edge: outside and inside the border, in the middle of the side
        assert_eq!(f.hit(-8, 300), Hit::Resize(Edge::Left));
        assert_eq!(f.hit(0, 300), Hit::Resize(Edge::Left));
        assert_eq!(f.hit(4, 300), Hit::Resize(Edge::Left));
        assert_eq!(f.hit(5, 300), Hit::Content);
        assert_eq!(f.hit(gw + 7, 300), Hit::Resize(Edge::Right));
        assert_eq!(f.hit(gw - 5, 300), Hit::Resize(Edge::Right));
        assert_eq!(f.hit(gw - 6, 300), Hit::Content);
        assert_eq!(f.hit(200, gh + 7), Hit::Resize(Edge::Bottom));
        assert_eq!(f.hit(200, gh - 5), Hit::Resize(Edge::Bottom));
        assert_eq!(f.hit(200, -8), Hit::Resize(Edge::Top));
        assert_eq!(f.hit(200, 4), Hit::Resize(Edge::Top));
        // the corners: both bands, or the end of an edge
        assert_eq!(f.hit(-3, -3), Hit::Resize(Edge::TopLeft));
        assert_eq!(f.hit(2, 12), Hit::Resize(Edge::TopLeft));
        assert_eq!(f.hit(12, 2), Hit::Resize(Edge::TopLeft));
        assert_eq!(f.hit(gw + 3, -3), Hit::Resize(Edge::TopRight));
        assert_eq!(f.hit(gw - 1, 10), Hit::Resize(Edge::TopRight));
        assert_eq!(f.hit(-3, gh + 3), Hit::Resize(Edge::BottomLeft));
        assert_eq!(f.hit(gw - 3, gh - 12), Hit::Resize(Edge::BottomRight));
        assert_eq!(f.hit(gw + 7, gh + 7), Hit::Resize(Edge::BottomRight));
        // just past the corner zone the edge is a plain edge again
        assert_eq!(f.hit(1, CORNER), Hit::Resize(Edge::Left));
        assert_eq!(f.hit(CORNER, 1), Hit::Resize(Edge::Top));
        // the top band wins over the bar's buttons only in its 5 pixels
        let c = f.button_rect(Button::Close);
        assert_eq!(f.hit((c.x0 + c.x1) / 2, 2), Hit::Resize(Edge::Top));
        assert_eq!(f.hit((c.x0 + c.x1) / 2, 6), Hit::Button(Button::Close));
    }

    #[test]
    fn maximized_and_fixed_windows_have_no_edges_and_no_shadow_pieces() {
        let f = Frame { shadow: false, resizable: false, ..frame() };
        assert_eq!(f.hit(0, 300), Hit::Content);
        assert_eq!(f.hit(-3, 300), Hit::Outside);
        assert_eq!(f.hit(200, 2), Hit::Title);
        let kinds: Vec<PieceKind> = f.pieces().iter().map(|p| p.kind).collect();
        assert_eq!(kinds, vec![PieceKind::Bar]);
        // no bar (fullscreen / server-side): nothing at all, every point is content
        let n = Frame { bar: false, shadow: false, resizable: false, ..frame() };
        assert!(n.pieces().is_empty());
        assert_eq!(n.hit(5, 5), Hit::Content);
        // a window the user may not resize keeps its shadow but takes no input outside
        let fixed = Frame { resizable: false, ..frame() };
        assert!(fixed.pieces().iter().all(|p| p.input.is_none()));
        assert_eq!(fixed.hit(0, 300), Hit::Content);
    }

    #[test]
    fn pieces_surround_the_geometry_and_only_the_ring_takes_input() {
        let f = frame();
        let (gw, gh) = f.geometry();
        let ps = f.pieces();
        assert_eq!(ps.len(), 5);
        let get = |k| ps.iter().find(|p| p.kind == k).unwrap();
        assert_eq!(get(PieceKind::Bar).rect, Rect::new(0, 0, gw, BAR_H));
        assert!(get(PieceKind::Bar).input.is_none());
        let t = get(PieceKind::ShadowTop);
        assert_eq!(t.rect, Rect::new(-SHADOW, -SHADOW, gw + SHADOW, 0));
        assert_eq!(t.input, Some(Rect::new(-RESIZE_OUT, -RESIZE_OUT, gw + RESIZE_OUT, 0)));
        let r = get(PieceKind::ShadowRight);
        assert_eq!(r.rect, Rect::new(gw, 0, gw + SHADOW, gh));
        // no shadow piece overlaps the geometry
        for p in ps.iter().filter(|p| p.kind != PieceKind::Bar) {
            assert!(p.rect.x1 <= 0 || p.rect.x0 >= gw || p.rect.y1 <= 0 || p.rect.y0 >= gh, "{p:?}");
            // the input region is a part of the piece
            let i = p.input.unwrap();
            assert!(i.x0 >= p.rect.x0 && i.x1 <= p.rect.x1 && i.y0 >= p.rect.y0 && i.y1 <= p.rect.y1);
            // and every point of it hits a resize edge
            for (x, y) in [(i.x0, i.y0), (i.x1 - 1, i.y1 - 1), ((i.x0 + i.x1) / 2, (i.y0 + i.y1) / 2)] {
                assert!(matches!(f.hit(x, y), Hit::Resize(_)), "{p:?} {x},{y} -> {:?}", f.hit(x, y));
            }
        }
    }

    #[test]
    fn the_fill_covers_exactly_the_content_below_the_bar_and_takes_no_input() {
        let f = Frame { fill: true, ..frame() };
        let ps = f.pieces();
        let fill = ps.iter().find(|p| p.kind == PieceKind::Fill).unwrap();
        assert_eq!(fill.rect, Rect::new(0, BAR_H, 420, 796));
        assert!(fill.input.is_none());
        assert_eq!(ps.len(), 6);
        // without a bar (server-side decorations / fullscreen) it is the whole window
        let n = Frame { fill: true, bar: false, shadow: false, resizable: false, ..frame() };
        assert_eq!(n.pieces().iter().map(|p| (p.kind, p.rect)).collect::<Vec<_>>(), vec![(PieceKind::Fill, Rect::new(0, 0, 420, 760))]);
        // never part of the hit testing: a point of the content is the content
        assert_eq!(f.hit(200, 400), Hit::Content);
    }

    #[test]
    fn narrow_windows_lose_the_left_buttons_first() {
        let mk = |w| Frame { content: (w, 500), ..frame() };
        assert_eq!(mk(320).buttons(), vec![Button::Close, Button::Maximize, Button::Minimize]);
        assert_eq!(mk(250).buttons(), vec![Button::Close, Button::Maximize]);
        assert_eq!(mk(150).buttons(), vec![Button::Close]);
        // the buttons never overlap and stay inside the bar
        let f = mk(320);
        for b in f.buttons() {
            let r = f.button_rect(b);
            assert!(r.x0 >= 0 && r.x1 <= 320 && r.h() == BAR_H);
        }
    }

    #[test]
    fn edges_map_to_xdg_and_cursor_values() {
        assert_eq!(Edge::TopLeft.xdg(), 5);
        assert_eq!(Edge::BottomRight.xdg(), 10);
        assert_eq!(Edge::Right.xdg(), 8);
        assert_eq!(Edge::Top.cursor(), crate::proto::wp_cursor_shape_device_v1::shape::N_RESIZE);
        assert_eq!(Edge::BottomLeft.cursor(), crate::proto::wp_cursor_shape_device_v1::shape::SW_RESIZE);
        assert_eq!(Edge::Left.cursor(), crate::proto::wp_cursor_shape_device_v1::shape::W_RESIZE);
        assert_eq!(Hit::Title.cursor(), crate::proto::wp_cursor_shape_device_v1::shape::DEFAULT);
    }

    #[test]
    fn device_pixels_round_like_the_compositor() {
        assert_eq!(px(36, 120), 36);
        assert_eq!(px(36, 240), 72);
        assert_eq!(px(36, 150), 45);
        assert_eq!(px(-8, 150), -10);
        assert_eq!(piece_px(&Rect::new(-12, -12, 432, 0), 120), (444, 12));
    }

    #[test]
    fn the_bar_is_painted_with_its_colour_title_buttons_and_rounded_corners() {
        let f = Frame { content: (420, 300), ..frame() };
        let st = BarState { title: "F-Droid".into(), active: true, maximized: false, dark: false, hover: None, pressed: None };
        let pm = paint_bar(&f, &st, 120);
        assert_eq!((pm.w, pm.h), (420, BAR_H));
        assert_eq!(pm.get(100, 5), 0xffebebeb);
        // the top left pixel is outside the rounded corner, the middle of the top edge is not
        assert_eq!(pm.get(0, 0) >> 24, 0);
        assert_eq!(pm.get(210, 0) >> 24, 255);
        // ink: the title and the close glyph exist
        let dark_px = |x0: i32, x1: i32| (x0..x1).any(|x| (0..BAR_H).any(|y| (pm.get(x, y) & 0xff) < 0x90 && (pm.get(x, y) >> 24) == 255));
        assert!(dark_px(150, 270), "title ink");
        let c = f.button_rect(Button::Close);
        assert!(dark_px(c.x0, c.x1), "close glyph ink");
        // a maximized window has square corners; hovering the close button colours it red
        let sq = paint_bar(&f, &BarState { maximized: true, ..st.clone() }, 120);
        assert_eq!(sq.get(0, 0) >> 24, 255);
        let hov = paint_bar(&f, &BarState { hover: Some(Button::Close), ..st.clone() }, 120);
        let cx = (c.x0 + c.x1) / 2;
        assert_eq!(hov.get(cx - 9, 18) >> 16 & 255, 0xe5);
        // the inactive bar is lighter and dark mode is dark
        assert_eq!(paint_bar(&f, &BarState { active: false, ..st.clone() }, 120).get(100, 5), 0xfffafafa);
        assert_eq!(paint_bar(&f, &BarState { dark: true, ..st.clone() }, 120).get(100, 5), 0xff303030);
    }

    #[test]
    fn the_bar_scales_with_the_output() {
        let f = Frame { content: (420, 300), ..frame() };
        let st = BarState { title: "Settings".into(), active: true, maximized: false, dark: false, hover: None, pressed: None };
        for (s, w, h) in [(120, 420, 36), (240, 840, 72), (150, 525, 45)] {
            let pm = paint_bar(&f, &st, s);
            assert_eq!((pm.w, pm.h), (w, h), "scale {s}");
            assert_eq!(pm.data.len(), (w * h) as usize);
        }
    }

    #[test]
    fn a_long_title_is_cut_before_the_buttons() {
        let f = Frame { content: (320, 300), ..frame() };
        let st = BarState { title: "An extremely long window title that has to be shortened to fit".into(), active: true, maximized: false, dark: false, hover: None, pressed: None };
        let pm = paint_bar(&f, &st, 120);
        // nothing but the background and the buttons right of the leftmost button
        let n = f.button_rect(Button::Minimize);
        for y in 2..BAR_H - 2 {
            for x in (n.x0 - 8)..n.x0 {
                assert_eq!(pm.get(x, y), 0xffebebeb, "{x},{y}");
            }
        }
    }

    #[test]
    fn the_shadow_fades_outwards_and_leaves_the_inside_alone() {
        let f = frame();
        let ps = f.pieces();
        let top = ps.iter().find(|p| p.kind == PieceKind::ShadowTop).unwrap();
        let pm = paint_shadow(&f, top, true, false, 120);
        assert_eq!((pm.w, pm.h), (444, 12));
        let a = |x: i32, y: i32| pm.get(x, y) >> 24;
        // the strip is darker next to the window than at its outer edge
        assert!(a(200, 11) > a(200, 0), "{} {}", a(200, 11), a(200, 0));
        assert!(a(200, 11) > 0);
        // the inactive window casts a lighter one
        let pi = paint_shadow(&f, top, false, false, 120);
        assert!(pi.get(200, 10) >> 24 < pm.get(200, 10) >> 24);
        // the corner region (beyond the window's side) fades too
        assert!(a(0, 11) < a(200, 11));
    }
}
