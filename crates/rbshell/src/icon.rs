//! Launcher icons from an APK: composing **adaptive icons** (`<adaptive-icon>` / `<layer-list>` of raster layers and
//! colours) into one PNG, because most apps since Android 8 ship no legacy raster at all.
//!
//! What is composed: the layers' PNGs (8-bit grey, grey+alpha, RGB, RGBA, palette; not interlaced) and plain colours,
//! as a launcher draws them: both layers are 108dp, only the centre 72dp is visible (a 2/3 window), scaled to
//! [`ICON_SIZE`] and clipped to a rounded square. **Not composed**: `VectorDrawable` layers (no rasteriser), WebP layers
//! (no decoder), `<inset>`/`<scale>`/`<clip>`/gradient drawables, monochrome layers. An icon that needs one of those is
//! left to the caller (generic icon).

use std::io::Read;

use rbapk::axml::Element;
use rbapk::{Apk, Config, Value};

use crate::util::png_rgba;

/// Side of the composed icon in pixels.
pub const ICON_SIZE: usize = 192;

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    /// straight RGBA
    pub rgba: Vec<u8>,
}

/// Decodes an 8-bit, non-interlaced PNG.
pub fn png_decode(data: &[u8]) -> Option<Image> {
    if data.len() < 33 || data[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let mut pos = 8;
    let (mut w, mut h, mut depth, mut ctype, mut interlace) = (0usize, 0usize, 0u8, 0u8, 0u8);
    let mut idat = Vec::new();
    let mut plte: Vec<u8> = vec![];
    let mut trns: Vec<u8> = vec![];
    while pos + 8 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body = data.get(pos + 8..pos + 8 + len)?;
        match kind {
            b"IHDR" if len >= 13 => {
                w = u32::from_be_bytes(body[0..4].try_into().ok()?) as usize;
                h = u32::from_be_bytes(body[4..8].try_into().ok()?) as usize;
                depth = body[8];
                ctype = body[9];
                interlace = body[12];
            }
            b"PLTE" => plte = body.to_vec(),
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if w == 0 || h == 0 || w > 4096 || h > 4096 || depth != 8 || interlace != 0 {
        return None;
    }
    let channels = match ctype {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&idat[..]).take((w * h * channels + h + 1) as u64).read_to_end(&mut raw).ok()?;
    let stride = w * channels;
    if raw.len() < (stride + 1) * h {
        return None;
    }
    // unfilter
    let mut cur = vec![0u8; stride];
    let mut prev = vec![0u8; stride];
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        let ft = line[0];
        for x in 0..stride {
            let a = if x >= channels { cur[x - channels] } else { 0 } as i32;
            let b = prev[x] as i32;
            let c = if x >= channels { prev[x - channels] } else { 0 } as i32;
            let v = line[1 + x] as i32;
            cur[x] = match ft {
                0 => v,
                1 => v + a,
                2 => v + b,
                3 => v + (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    v + if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                }
                _ => return None,
            } as u8;
        }
        for x in 0..w {
            let px = &cur[x * channels..(x + 1) * channels];
            let (r, g, b, a) = match ctype {
                0 => (px[0], px[0], px[0], 255),
                2 => (px[0], px[1], px[2], 255),
                3 => {
                    let i = px[0] as usize;
                    (*plte.get(i * 3)?, *plte.get(i * 3 + 1)?, *plte.get(i * 3 + 2)?, *trns.get(i).unwrap_or(&255))
                }
                4 => (px[0], px[0], px[0], px[1]),
                _ => (px[0], px[1], px[2], px[3]),
            };
            rgba.extend_from_slice(&[r, g, b, a]);
        }
        std::mem::swap(&mut cur, &mut prev);
    }
    Some(Image { w, h, rgba })
}

/// One layer of an icon.
enum Layer {
    Color([u8; 4]),
    Raster(Image),
}

fn argb(c: u32) -> [u8; 4] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8]
}

/// A drawable reference as a layer, for `config`.
fn layer_of(apk: &Apk, v: &Value, cfg: &Config, depth: usize) -> Option<Layer> {
    if depth > 4 {
        return None;
    }
    match v {
        Value::Color(_, c) => return Some(Layer::Color(argb(*c))),
        Value::Reference(id) => {
            if let Some(Value::Color(_, c)) = apk.resources().ok().flatten().and_then(|t| t.resolve(*id, cfg)) {
                return Some(Layer::Color(argb(c)));
            }
        }
        _ => {}
    }
    let path = apk.file_path(v, cfg)?;
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        return png_decode(&apk.read(&path).ok()?).map(Layer::Raster);
    }
    if lower.ends_with(".xml") {
        // a `<layer-list>` / `<adaptive-icon>` nested as a layer: flatten to its own composite
        let doc = apk.xml(&path).ok()?;
        let img = compose_element(apk, &doc.root, cfg, depth + 1)?;
        return Some(Layer::Raster(img));
    }
    None
}

fn fit(layer: &Layer, crop: f32) -> Vec<u8> {
    let n = ICON_SIZE;
    match layer {
        Layer::Color(c) => (0..n * n).flat_map(|_| *c).collect(),
        Layer::Raster(img) => {
            // the centre `crop` of the layer, bilinear to n x n
            let (sw, sh) = (img.w as f32 * crop, img.h as f32 * crop);
            let (ox, oy) = ((img.w as f32 - sw) / 2.0, (img.h as f32 - sh) / 2.0);
            let mut out = Vec::with_capacity(n * n * 4);
            for y in 0..n {
                for x in 0..n {
                    let fx = ox + (x as f32 + 0.5) / n as f32 * sw - 0.5;
                    let fy = oy + (y as f32 + 0.5) / n as f32 * sh - 0.5;
                    let (x0, y0) = (fx.floor().max(0.0) as usize, fy.floor().max(0.0) as usize);
                    let (x1, y1) = ((x0 + 1).min(img.w - 1), (y0 + 1).min(img.h - 1));
                    let (tx, ty) = ((fx - x0 as f32).clamp(0.0, 1.0), (fy - y0 as f32).clamp(0.0, 1.0));
                    let at = |xx: usize, yy: usize, c: usize| img.rgba[(yy.min(img.h - 1) * img.w + xx.min(img.w - 1)) * 4 + c] as f32;
                    // premultiplied interpolation
                    let mut acc = [0.0f32; 4];
                    for (wx, xx) in [(1.0 - tx, x0), (tx, x1)] {
                        for (wy, yy) in [(1.0 - ty, y0), (ty, y1)] {
                            let a = at(xx, yy, 3) / 255.0;
                            let wgt = wx * wy;
                            acc[0] += at(xx, yy, 0) * a * wgt;
                            acc[1] += at(xx, yy, 1) * a * wgt;
                            acc[2] += at(xx, yy, 2) * a * wgt;
                            acc[3] += a * wgt;
                        }
                    }
                    if acc[3] > 0.0 {
                        out.extend_from_slice(&[(acc[0] / acc[3]) as u8, (acc[1] / acc[3]) as u8, (acc[2] / acc[3]) as u8, (acc[3] * 255.0) as u8]);
                    } else {
                        out.extend_from_slice(&[0, 0, 0, 0]);
                    }
                }
            }
            out
        }
    }
}

fn over(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.chunks_mut(4).zip(src.chunks(4)) {
        let sa = s[3] as f32 / 255.0;
        let da = d[3] as f32 / 255.0;
        let oa = sa + da * (1.0 - sa);
        if oa > 0.0 {
            for c in 0..3 {
                d[c] = ((s[c] as f32 * sa + d[c] as f32 * da * (1.0 - sa)) / oa) as u8;
            }
        }
        d[3] = (oa * 255.0) as u8;
    }
}

/// Rounded-square mask (corner radius 22% of the side), anti-aliased over one pixel (signed distance to the shape).
fn mask(px: &mut [u8]) {
    let n = ICON_SIZE as f32;
    let r = n * 0.22;
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let qx = ((x as f32 + 0.5) - n / 2.0).abs() - (n / 2.0 - r);
            let qy = ((y as f32 + 0.5) - n / 2.0).abs() - (n / 2.0 - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let i = (y * ICON_SIZE + x) * 4 + 3;
            px[i] = (px[i] as f32 * cover) as u8;
        }
    }
}

fn compose_element(apk: &Apk, root: &Element, cfg: &Config, depth: usize) -> Option<Image> {
    let mut canvas = vec![0u8; ICON_SIZE * ICON_SIZE * 4];
    let adaptive = root.name == "adaptive-icon";
    let layers: Vec<&Value> = if adaptive {
        // background, then foreground (the `monochrome` layer is for themed icons)
        ["background", "foreground"].iter().filter_map(|n| root.first_child(n)).filter_map(|e| e.android("drawable").map(|a| &a.value)).collect()
    } else if root.name == "layer-list" {
        root.children_named("item").filter_map(|e| e.android("drawable").map(|a| &a.value)).collect()
    } else {
        return None;
    };
    if layers.is_empty() {
        return None;
    }
    // adaptive layers are 108dp with the middle 72dp visible; a layer-list is drawn as is
    let crop = if adaptive { 72.0 / 108.0 } else { 1.0 };
    for v in layers {
        let l = layer_of(apk, v, cfg, depth)?;
        over(&mut canvas, &fit(&l, crop));
    }
    if adaptive {
        mask(&mut canvas);
    }
    Some(Image { w: ICON_SIZE, h: ICON_SIZE, rgba: canvas })
}

/// The icon `v` (a drawable reference of the manifest) as a PNG, if it is an adaptive icon / layer list of layers we can draw.
pub fn compose_icon_png(apk: &Apk, v: &Value, cfg: &Config) -> Option<Vec<u8>> {
    let path = apk.file_path(v, cfg)?;
    if !path.to_ascii_lowercase().ends_with(".xml") {
        return None;
    }
    let doc = apk.xml(&path).ok()?;
    let img = compose_element(apk, &doc.root, cfg, 0)?;
    png_rgba(img.w as u32, img.h as u32, &img.rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_through_our_encoder() {
        let px: Vec<u8> = (0..5 * 3 * 4).map(|i| (i * 11) as u8).collect();
        let png = png_rgba(5, 3, &px).unwrap();
        let img = png_decode(&png).unwrap();
        assert_eq!((img.w, img.h), (5, 3));
        assert_eq!(img.rgba, px);
    }

    #[test]
    fn masks_and_layers() {
        // a solid red layer, no crop: every pixel red
        let f = fit(&Layer::Color([255, 0, 0, 255]), 1.0);
        assert!(f.chunks(4).all(|p| p == [255, 0, 0, 255]));
        // a 2x2 raster cropped to its middle 1/2 -> bilinear of the centre
        let img = Image { w: 2, h: 2, rgba: vec![0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255] };
        let f = fit(&Layer::Raster(img), 0.5);
        assert_eq!(f.len(), ICON_SIZE * ICON_SIZE * 4);
        // the corners of a masked canvas are transparent, the centre is not
        let mut c = vec![255u8; ICON_SIZE * ICON_SIZE * 4];
        mask(&mut c);
        assert_eq!(c[3], 0);
        assert_eq!(c[(ICON_SIZE / 2 * ICON_SIZE + ICON_SIZE / 2) * 4 + 3], 255);
        // over: opaque source wins, transparent source keeps the destination
        let mut d = [10, 20, 30, 255];
        over(&mut d, &[1, 2, 3, 0]);
        assert_eq!(d, [10, 20, 30, 255]);
        over(&mut d, &[1, 2, 3, 255]);
        assert_eq!(d, [1, 2, 3, 255]);
    }
}
