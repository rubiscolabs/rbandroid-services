//! The picture of a starting window (splash screen), drawn on the CPU (docs/core/rbwayland.md "Starting windows").
//!
//! It is what Android 12's `SplashscreenContentDrawer` shows between the moment an activity is launched and the moment its first frame
//! is drawn: an opaque background and, in the middle, the app's icon (the adaptive icon clipped to a 192 dp circle; on a disc of its own
//! colour, 240 dp with the icon at 160 dp inside, when the theme names an icon background colour) and a branding image near the bottom.
//! The *what* (colours, icon, which attributes) is decided where the APK's theme can be read (`rbshell::splash`); this is only the *how*.
//!
//! The window's own surface carries this picture below the Android layers (they are its subsurfaces), so it is there from the first
//! commit of the toplevel, whatever the app is doing: the toplevel is never empty or transparent.

use crate::decor::Pixmap;

/// A picture for the splash: `w` x `h` straight RGBA bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplashImage {
    pub w: i32,
    pub h: i32,
    pub rgba: Vec<u8>,
    /// composed from an adaptive icon: clipped to a circle (a legacy raster icon is drawn as it is)
    pub adaptive: bool,
}

/// What a starting window shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartingContent {
    /// opaque `0xFFRRGGBB`
    pub background: u32,
    pub icon: Option<SplashImage>,
    /// `windowSplashScreenIconBackgroundColor` (opaque): the icon sits on a disc of this colour
    pub icon_background: Option<u32>,
    pub branding: Option<SplashImage>,
    /// draw the icon at all (a launch that is not the launcher's shows the colour only, unless the theme prefers the icon)
    pub show_icon: bool,
    /// Android dpi per LOGICAL pixel (`--dpi`, 160 on the desktop): with the window's scale it gives the size of a dp
    pub dpi_per_logical: i32,
}

/// The icon's diameter without / with an icon background, the disc, and the branding image's box, in dp (the platform's dimens).
pub const ICON_DP: f32 = 192.0;
pub const ICON_ON_DISC_DP: f32 = 160.0;
pub const DISC_DP: f32 = 240.0;
pub const BRANDING_W_DP: f32 = 200.0;
pub const BRANDING_H_DP: f32 = 80.0;
pub const BRANDING_BOTTOM_DP: f32 = 60.0;

/// Device pixels per dp of a window at `scale120` (scale x 120).
pub fn px_per_dp(c: &StartingContent, scale120: u32) -> f32 {
    c.dpi_per_logical.max(1) as f32 / 160.0 * scale120.max(1) as f32 / 120.0
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Where things go (device pixels), for a canvas whose first `top` rows are left to the title bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// the disc behind the icon: centre and radius
    pub disc: Option<(f32, f32, f32)>,
    /// the icon's box (square) and the radius of its circular clip
    pub icon: Option<(RectF, Option<f32>)>,
    pub branding: Option<RectF>,
}

pub fn layout(c: &StartingContent, w: i32, h: i32, top: i32, scale120: u32) -> Layout {
    let ppd = px_per_dp(c, scale120);
    let (cx, cy) = (w as f32 / 2.0, top as f32 + (h - top) as f32 / 2.0);
    let mut l = Layout { disc: None, icon: None, branding: None };
    if let (true, Some(img)) = (c.show_icon, c.icon.as_ref()) {
        let (side, disc) = match c.icon_background {
            Some(_) => (ICON_ON_DISC_DP * ppd, Some(DISC_DP * ppd / 2.0)),
            None => (ICON_DP * ppd, None),
        };
        l.disc = disc.map(|r| (cx, cy, r));
        let r = RectF { x0: cx - side / 2.0, y0: cy - side / 2.0, x1: cx + side / 2.0, y1: cy + side / 2.0 };
        l.icon = Some((r, img.adaptive.then_some(side / 2.0)));
    }
    if let Some(b) = &c.branding {
        // fitted into a 200 x 80 dp box, centred, 60 dp above the bottom edge
        let (bw, bh) = (BRANDING_W_DP * ppd, BRANDING_H_DP * ppd);
        let k = (bw / b.w.max(1) as f32).min(bh / b.h.max(1) as f32);
        let (iw, ih) = (b.w as f32 * k, b.h as f32 * k);
        let bottom = h as f32 - BRANDING_BOTTOM_DP * ppd;
        l.branding = Some(RectF { x0: cx - iw / 2.0, y0: bottom - ih, x1: cx + iw / 2.0, y1: bottom });
    }
    l
}

/// The picture for a `w` x `h` (device pixels) window whose first `top` rows belong to the title bar (left transparent: the bar's own
/// subsurfaces are below the toplevel's surface and show through). Premultiplied ARGB, opaque below `top`.
pub fn render(c: &StartingContent, w: i32, h: i32, top: i32, scale120: u32) -> Pixmap {
    let mut pm = Pixmap::new(w, h);
    if w <= 0 || h <= 0 {
        return pm;
    }
    let top = top.clamp(0, h);
    let bg = 0xff00_0000 | (c.background & 0x00ff_ffff);
    for p in pm.data[(top * w) as usize..].iter_mut() {
        *p = bg;
    }
    let l = layout(c, w, h, top, scale120);
    if let (Some((cx, cy, r)), Some(d)) = (l.disc, c.icon_background) {
        pm.fill_circle(cx, cy, r, crate::decor::Rgba::hex(d, 1.0));
    }
    if let (Some((r, clip)), Some(img)) = (l.icon, c.icon.as_ref()) {
        draw_image(&mut pm, img, r, clip.map(|rad| ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0, rad)), top);
    }
    if let (Some(r), Some(img)) = (l.branding, c.branding.as_ref()) {
        draw_image(&mut pm, img, r, None, top);
    }
    pm
}

/// Bilinear `img` into `dst` (device pixels), optionally clipped to a circle (anti aliased), source-over; never above row `top`.
fn draw_image(pm: &mut Pixmap, img: &SplashImage, dst: RectF, circle: Option<(f32, f32, f32)>, top: i32) {
    if img.w <= 0 || img.h <= 0 || img.rgba.len() < (img.w * img.h * 4) as usize {
        return;
    }
    let (dw, dh) = (dst.x1 - dst.x0, dst.y1 - dst.y0);
    if dw <= 0.0 || dh <= 0.0 {
        return;
    }
    let (x0, x1) = (dst.x0.floor().max(0.0) as i32, (dst.x1.ceil() as i32).min(pm.w));
    let (y0, y1) = (dst.y0.floor().max(top as f32) as i32, (dst.y1.ceil() as i32).min(pm.h));
    let at = |x: i32, y: i32, c: usize| img.rgba[(((y.clamp(0, img.h - 1)) * img.w + x.clamp(0, img.w - 1)) * 4) as usize + c] as f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let mut cov = 1.0f32;
            if let Some((cx, cy, r)) = circle {
                let d = (((x as f32 + 0.5) - cx).powi(2) + ((y as f32 + 0.5) - cy).powi(2)).sqrt() - r;
                cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
            }
            // source position of the pixel centre
            let fx = ((x as f32 + 0.5 - dst.x0) / dw * img.w as f32 - 0.5).clamp(0.0, (img.w - 1) as f32);
            let fy = ((y as f32 + 0.5 - dst.y0) / dh * img.h as f32 - 0.5).clamp(0.0, (img.h - 1) as f32);
            let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
            let (tx, ty) = (fx - ix as f32, fy - iy as f32);
            // premultiplied bilinear
            let mut acc = [0.0f32; 4];
            for (wx, xx) in [(1.0 - tx, ix), (tx, ix + 1)] {
                for (wy, yy) in [(1.0 - ty, iy), (ty, iy + 1)] {
                    let a = at(xx, yy, 3) / 255.0;
                    let k = wx * wy;
                    for (i, v) in acc.iter_mut().take(3).enumerate() {
                        *v += at(xx, yy, i) * a * k;
                    }
                    acc[3] += a * k;
                }
            }
            let a = acc[3] * cov;
            if a <= 0.0 {
                continue;
            }
            let i = (y * pm.w + x) as usize;
            let d = pm.data[i];
            let inv = 1.0 - a;
            let ch = |s: f32, sh: u32| (s * cov + ((d >> sh) & 255) as f32 * inv).clamp(0.0, 255.0).round() as u32;
            let oa = ((a * 255.0 + ((d >> 24) & 255) as f32 * inv).clamp(0.0, 255.0)).round() as u32;
            pm.data[i] = (oa << 24) | (ch(acc[0], 16) << 16) | (ch(acc[1], 8) << 8) | ch(acc[2], 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: i32, h: i32, rgba: [u8; 4], adaptive: bool) -> SplashImage {
        SplashImage { w, h, rgba: (0..w * h).flat_map(|_| rgba).collect(), adaptive }
    }

    fn content() -> StartingContent {
        StartingContent { background: 0xff123456, icon: Some(solid(16, 16, [255, 0, 0, 255], true)), icon_background: None, branding: None, show_icon: true, dpi_per_logical: 160 }
    }

    #[test]
    fn a_dp_is_a_logical_pixel_on_the_desktop_and_follows_the_density_and_scale() {
        let mut c = content();
        assert_eq!(px_per_dp(&c, 120), 1.0);
        assert_eq!(px_per_dp(&c, 240), 2.0, "output scale 2: twice the pixels");
        c.dpi_per_logical = 420;
        assert!((px_per_dp(&c, 120) - 2.625).abs() < 1e-6, "the phone: 420 dpi");
    }

    #[test]
    fn background_fills_below_the_title_bar_and_the_bar_stays_transparent() {
        let pm = render(&content(), 400, 600, 36, 120);
        assert_eq!((pm.w, pm.h), (400, 600));
        assert_eq!(pm.get(0, 0), 0);
        assert_eq!(pm.get(399, 35), 0);
        assert_eq!(pm.get(0, 36), 0xff123456);
        assert_eq!(pm.get(399, 599), 0xff123456);
        // opaque everywhere the bar is not
        assert!(pm.data[(36 * 400) as usize..].iter().all(|p| p >> 24 == 0xff));
    }

    #[test]
    fn the_icon_is_centred_in_the_content_area_192_dp_wide_and_a_circle() {
        let pm = render(&content(), 400, 600, 36, 120);
        // centre of the content area: x 200, y 36 + (600 - 36) / 2 = 318
        assert_eq!(pm.get(200, 318), 0xffff0000);
        // 192 dp = 192 px wide: the circle reaches x = 200 +- 96 on its horizontal diameter, not beyond
        assert_eq!(pm.get(200 + 94, 318), 0xffff0000);
        assert_eq!(pm.get(200 + 99, 318), 0xff123456);
        // the corner of the icon's box is outside the circle: background
        assert_eq!(pm.get(200 + 90, 318 + 90), 0xff123456);
        // a legacy (non adaptive) icon is not clipped
        let mut c = content();
        c.icon = Some(solid(16, 16, [0, 255, 0, 255], false));
        let pm = render(&c, 400, 600, 36, 120);
        assert_eq!(pm.get(200 + 90, 318 + 90), 0xff00ff00);
    }

    #[test]
    fn it_scales_with_the_output_and_the_density() {
        let mut c = content();
        c.dpi_per_logical = 160;
        // scale 2: the same 192 dp are 384 px
        let pm = render(&c, 800, 1200, 72, 240);
        assert_eq!(pm.get(400 + 190, 72 + (1200 - 72) / 2), 0xffff0000);
        assert_eq!(pm.get(400 + 198, 72 + (1200 - 72) / 2), 0xff123456);
        // the phone: 420 dpi at scale 1 -> 504 px
        c.dpi_per_logical = 420;
        let l = layout(&c, 1080, 2340, 0, 120);
        let (r, _) = l.icon.unwrap();
        assert!(((r.x1 - r.x0) - 192.0 * 2.625).abs() < 0.01);
    }

    #[test]
    fn an_icon_background_puts_the_icon_on_a_240_dp_disc() {
        let mut c = content();
        c.icon_background = Some(0x00_00_00_ff);
        let l = layout(&c, 400, 600, 0, 120);
        let (_, _, r) = l.disc.unwrap();
        assert_eq!(r, 120.0);
        let (ib, clip) = l.icon.unwrap();
        assert_eq!(ib.x1 - ib.x0, 160.0, "the icon shrinks to 160 dp on the disc");
        assert_eq!(clip, Some(80.0));
        let pm = render(&c, 400, 600, 0, 120);
        assert_eq!(pm.get(200, 300), 0xffff0000);
        assert_eq!(pm.get(200 + 110, 300), 0xff0000ff, "on the disc, outside the icon");
        assert_eq!(pm.get(200 + 130, 300), 0xff123456, "outside the disc");
    }

    #[test]
    fn no_icon_when_not_wanted_or_missing_and_the_branding_sits_near_the_bottom() {
        let mut c = content();
        c.show_icon = false;
        let pm = render(&c, 400, 600, 0, 120);
        assert!(pm.data.iter().all(|p| *p == 0xff123456));
        let mut c = content();
        c.icon = None;
        assert!(render(&c, 400, 600, 0, 120).data.iter().all(|p| *p == 0xff123456));
        // a 100 x 20 branding image: fitted into 200 x 80 dp (so 200 x 40 px), 60 dp above the bottom
        c.branding = Some(solid(100, 20, [255, 255, 255, 255], false));
        let l = layout(&c, 400, 600, 0, 120);
        let b = l.branding.unwrap();
        assert_eq!((b.x1 - b.x0, b.y1 - b.y0, b.y1), (200.0, 40.0, 540.0));
        let pm = render(&c, 400, 600, 0, 120);
        assert_eq!(pm.get(200, 520), 0xffffffff);
        assert_eq!(pm.get(200, 560), 0xff123456);
    }

    #[test]
    fn a_degenerate_canvas_is_harmless() {
        assert!(render(&content(), 0, 0, 0, 120).data.is_empty());
        let pm = render(&content(), 10, 10, 50, 120); // the bar is taller than the window
        assert!(pm.data.iter().all(|p| *p == 0));
    }
}
