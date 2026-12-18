//! Text for the client-side decorations: a CPU glyph rasteriser (`ab_glyph`, pure Rust) over an embedded font.
//!
//! The font is a Latin / Greek / Cyrillic subset of Adwaita Sans (SIL OFL 1.1, `assets/AdwaitaSans-OFL.txt`), 65 KB. A character the font
//! does not have is drawn as `?`; titles in other scripts therefore degrade instead of vanishing (a fontconfig lookup would need
//! a font file the sandbox cannot be sure of). `RB_WL_FONT=/path/to/font.ttf` replaces the embedded font (testing, other scripts).

use ab_glyph::{point, Font, FontRef, FontVec, PxScale, ScaleFont};
use std::sync::OnceLock;

static EMBEDDED: &[u8] = include_bytes!("../assets/AdwaitaSans-Subset.ttf");

enum Face {
    Embedded(FontRef<'static>),
    Owned(FontVec),
}

fn face() -> &'static Face {
    static F: OnceLock<Face> = OnceLock::new();
    F.get_or_init(|| {
        if let Some(p) = std::env::var_os("RB_WL_FONT") {
            if let Ok(data) = std::fs::read(&p) {
                if let Ok(f) = FontVec::try_from_vec(data) {
                    return Face::Owned(f);
                }
            }
            eprintln!("rbwayland: RB_WL_FONT {p:?} is not a usable font: using the embedded one");
        }
        Face::Embedded(FontRef::try_from_slice(EMBEDDED).expect("the embedded font is valid"))
    })
}

/// One positioned glyph run: what to draw for a string at a pixel size.
pub struct Run {
    /// (character as drawn, x of its origin in pixels)
    pub glyphs: Vec<(char, f32)>,
    pub width: f32,
}

fn with_font<R>(f: impl FnOnce(&dyn FontOps) -> R) -> R {
    match face() {
        Face::Embedded(x) => f(x),
        Face::Owned(x) => f(x),
    }
}

/// The few operations we need, object safe (`ab_glyph::Font` is generic over the outline type).
trait FontOps {
    fn advance(&self, c: char, px: f32) -> f32;
    fn kern(&self, a: char, b: char, px: f32) -> f32;
    fn has(&self, c: char) -> bool;
    /// Calls `put(x, y, coverage)` for every pixel of the glyph placed with its origin on the baseline at (0, 0).
    fn raster(&self, c: char, px: f32, ox: f32, put: &mut dyn FnMut(i32, i32, f32)) -> bool;
    fn ascent(&self, px: f32) -> f32;
    fn descent(&self, px: f32) -> f32;
}

impl<T: Font> FontOps for T {
    fn advance(&self, c: char, px: f32) -> f32 {
        self.as_scaled(PxScale::from(px)).h_advance(self.glyph_id(c))
    }
    fn kern(&self, a: char, b: char, px: f32) -> f32 {
        self.as_scaled(PxScale::from(px)).kern(self.glyph_id(a), self.glyph_id(b))
    }
    fn has(&self, c: char) -> bool {
        self.glyph_id(c).0 != 0
    }
    fn raster(&self, c: char, px: f32, ox: f32, put: &mut dyn FnMut(i32, i32, f32)) -> bool {
        let g = self.glyph_id(c).with_scale_and_position(PxScale::from(px), point(ox, 0.0));
        match self.outline_glyph(g) {
            Some(o) => {
                let b = o.px_bounds();
                let (bx, by) = (b.min.x.floor() as i32, b.min.y.floor() as i32);
                o.draw(|x, y, cov| put(bx + x as i32, by + y as i32, cov));
                true
            }
            None => false,
        }
    }
    fn ascent(&self, px: f32) -> f32 {
        self.as_scaled(PxScale::from(px)).ascent()
    }
    fn descent(&self, px: f32) -> f32 {
        self.as_scaled(PxScale::from(px)).descent()
    }
}

fn drawn(c: char, ops: &dyn FontOps) -> char {
    if c.is_control() {
        ' '
    } else if ops.has(c) {
        c
    } else {
        '?'
    }
}

/// Lays `text` out on one line at `px` pixels. Longer than `max_width` it is cut and ends with an ellipsis.
pub fn layout(text: &str, px: f32, max_width: f32) -> Run {
    with_font(|f| {
        let line = |s: &mut dyn Iterator<Item = char>| -> Run {
            let mut glyphs = vec![];
            let mut x = 0.0f32;
            let mut prev: Option<char> = None;
            for c in s {
                let c = drawn(c, f);
                if let Some(p) = prev {
                    x += f.kern(p, c, px);
                }
                glyphs.push((c, x));
                x += f.advance(c, px);
                prev = Some(c);
            }
            Run { glyphs, width: x }
        };
        let full = line(&mut text.chars());
        if full.width <= max_width {
            return full;
        }
        // cut until the ellipsis fits
        let ell = f.advance('\u{2026}', px).max(f.advance('.', px) * 3.0);
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let mut r = line(&mut chars.iter().copied());
            if r.width + ell <= max_width {
                let x = r.width;
                r.glyphs.push(('\u{2026}', x));
                r.width += ell;
                return r;
            }
        }
        Run { glyphs: vec![], width: 0.0 }
    })
}

/// (ascent, descent) in pixels of the face at `px`; descent is negative.
pub fn metrics(px: f32) -> (f32, f32) {
    with_font(|f| (f.ascent(px), f.descent(px)))
}

/// Draws a run with its first glyph's origin at (x, baseline) into `put(x, y, coverage)`.
pub fn draw(run: &Run, px: f32, x: f32, baseline: f32, put: &mut dyn FnMut(i32, i32, f32)) {
    with_font(|f| {
        for (c, gx) in &run.glyphs {
            let ox = x + gx;
            // position fractional x in the rasteriser, whole pixels for the baseline
            let (ix, fx) = (ox.floor(), ox - ox.floor());
            let (iy, _) = (baseline.round(), 0.0);
            f.raster(*c, px, fx, &mut |gx, gy, cov| put(ix as i32 + gx, iy as i32 + gy, cov));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_font_has_latin_greek_cyrillic_and_not_cjk() {
        with_font(|f| {
            for c in ['A', 'z', '0', 'é', 'Ω', 'ж', '\u{2026}'] {
                assert!(f.has(c), "{c}");
            }
            assert!(!f.has('日'));
        });
        let r = layout("日本", 14.0, 100.0);
        assert!(r.glyphs.iter().all(|(c, _)| *c == '?'));
    }

    #[test]
    fn layout_is_monotonic_and_ellipsizes_to_the_width() {
        let r = layout("F-Droid", 14.0, 1000.0);
        assert_eq!(r.glyphs.len(), 7);
        assert!(r.glyphs.windows(2).all(|w| w[1].1 > w[0].1));
        assert!(r.width > 30.0 && r.width < 100.0, "{}", r.width);
        let long = layout("A very long window title that cannot possibly fit", 14.0, 90.0);
        assert!(long.width <= 90.0, "{}", long.width);
        assert_eq!(long.glyphs.last().unwrap().0, '\u{2026}');
        let none = layout("abc", 14.0, 2.0);
        assert!(none.glyphs.is_empty());
    }

    #[test]
    fn drawing_puts_ink_near_the_baseline() {
        let r = layout("H", 20.0, 100.0);
        let mut ys = vec![];
        draw(&r, 20.0, 2.0, 20.0, &mut |_, y, c| {
            if c > 0.5 {
                ys.push(y)
            }
        });
        assert!(!ys.is_empty());
        // a capital letter sits above its baseline (y grows down) and does not go below it
        assert!(*ys.iter().max().unwrap() <= 20 && *ys.iter().min().unwrap() < 10);
    }
}
