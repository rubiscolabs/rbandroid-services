//! Launcher icons from an APK: composing **adaptive icons** (`<adaptive-icon>` / `<layer-list>` of raster layers and
//! colours) into one PNG, because most apps since Android 8 ship no legacy raster at all.
//!
//! What is composed: the layers' PNGs and WebPs (not interlaced PNGs) and plain colours,
//! as a launcher draws them: both layers are 108dp, only the centre 72dp is visible (a 2/3 window), scaled to
//! [`ICON_SIZE`] and clipped to a rounded square. Vector layers (`<vector>`, with gradients: see `vector.rs`) and `<inset>` are drawn. **Not composed**: `<scale>`/`<clip>`/`<shape>`/gradient-only drawables, monochrome layers. An icon that needs one of those is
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

/// Decodes a WebP (lossy or lossless, with or without alpha): many apps ship their launcher icons and backgrounds as WebP.
pub fn webp_decode(data: &[u8]) -> Option<Image> {
    let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(data)).ok()?;
    let (w, h) = d.dimensions();
    if w == 0 || h == 0 || w > 4096 || h > 4096 || d.is_animated() {
        return None;
    }
    let alpha = d.has_alpha();
    let mut buf = vec![0u8; d.output_buffer_size()?];
    d.read_image(&mut buf).ok()?;
    let rgba = if alpha { buf } else { buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect() };
    (rgba.len() == (w * h * 4) as usize).then_some(Image { w: w as usize, h: h as usize, rgba })
}

/// A PNG or a WebP, told apart by their magic numbers.
pub fn raster_decode(data: &[u8]) -> Option<Image> {
    if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        webp_decode(data)
    } else {
        png_decode(data)
    }
}

/// Decodes a non-interlaced PNG (grey, grey + alpha, RGB, RGBA and palette, 1 to 16 bits).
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
    if w == 0 || h == 0 || w > 4096 || h > 4096 || interlace != 0 {
        return None;
    }
    let samples = match ctype {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    // legal depths per colour type (PNG spec table 11.1)
    let ok = match ctype {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        _ => matches!(depth, 8 | 16),
    };
    if !ok {
        return None;
    }
    let bits_pp = depth as usize * samples;
    let stride = (w * bits_pp).div_ceil(8);
    let bpp = bits_pp.div_ceil(8);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&idat[..]).take(((stride + 1) * h) as u64).read_to_end(&mut raw).ok()?;
    if raw.len() < (stride + 1) * h {
        return None;
    }
    // sample `i` (pixel x, channel c) of an unfiltered row, 8 bit
    let sample = |row: &[u8], i: usize| -> u8 {
        match depth {
            8 => row[i],
            16 => row[i * 2],
            d => {
                let bit = i * d as usize;
                let v = (row[bit / 8] >> (8 - d as usize - bit % 8)) & ((1u8 << d) - 1);
                // grey is stretched to 0..255, a palette index stays an index
                if ctype == 0 { (v as u32 * 255 / ((1u32 << d) - 1)) as u8 } else { v }
            }
        }
    };
    // unfilter
    let mut cur = vec![0u8; stride];
    let mut prev = vec![0u8; stride];
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        let ft = line[0];
        for x in 0..stride {
            let a = if x >= bpp { cur[x - bpp] } else { 0 } as i32;
            let b = prev[x] as i32;
            let c = if x >= bpp { prev[x - bpp] } else { 0 } as i32;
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
            let s = |c: usize| sample(&cur, x * samples + c);
            let (r, g, b, a) = match ctype {
                0 => (s(0), s(0), s(0), 255),
                2 => (s(0), s(1), s(2), 255),
                3 => {
                    let i = s(0) as usize;
                    (*plte.get(i * 3)?, *plte.get(i * 3 + 1)?, *plte.get(i * 3 + 2)?, *trns.get(i).unwrap_or(&255))
                }
                4 => (s(0), s(0), s(0), s(1)),
                _ => (s(0), s(1), s(2), s(3)),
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
    if lower.ends_with(".png") || lower.ends_with(".webp") {
        return raster_decode(&apk.read(&path).ok()?).map(Layer::Raster);
    }
    if lower.ends_with(".xml") {
        // a `<vector>` (the usual adaptive layer today), `<inset>`, or a `<layer-list>` / `<adaptive-icon>` nested as a layer: flatten to its own composite
        let doc = apk.xml(&path).ok()?;
        if doc.root.name == "vector" {
            return crate::vector::render_vector(apk, &doc.root, cfg, LAYER_SIZE).map(Layer::Raster);
        }
        if doc.root.name == "inset" {
            return inset_layer(apk, &doc.root, cfg, depth + 1).map(Layer::Raster);
        }
        let img = compose_element(apk, &doc.root, cfg, depth + 1)?;
        return Some(Layer::Raster(img));
    }
    None
}

/// Side of the image a vector layer is drawn at: an adaptive layer is 108dp, of which the centre 72dp (two thirds) is [`ICON_SIZE`] pixels.
const LAYER_SIZE: usize = ICON_SIZE * 3 / 2;

/// An `<inset>` drawable (`insetLeft` ... as fractions, or as dp of the 108dp layer): its child drawn in the rectangle left by the insets,
/// on a [`LAYER_SIZE`] square.
fn inset_layer(apk: &Apk, e: &Element, cfg: &Config, depth: usize) -> Option<Image> {
    let child = layer_of(apk, &e.android("drawable")?.value, cfg, depth)?;
    let side = |name: &str| -> f32 {
        match e.android(name).map(|a| &a.value) {
            Some(v @ Value::Fraction(_)) => v.complex_value().unwrap_or(0.0),
            Some(v @ Value::Dimension(_)) => v.complex_value().unwrap_or(0.0) / 108.0,
            _ => 0.0,
        }
    };
    // `inset` sets all four at once
    let all = side("inset");
    let pick = |name: &str| if e.android(name).is_some() { side(name) } else { all };
    let (l, t, r, b) = (pick("insetLeft"), pick("insetTop"), pick("insetRight"), pick("insetBottom"));
    let n = LAYER_SIZE;
    let (x0, y0) = ((l * n as f32).round() as i32, (t * n as f32).round() as i32);
    let (iw, ih) = (n as i32 - x0 - (r * n as f32).round() as i32, n as i32 - y0 - (b * n as f32).round() as i32);
    if iw <= 0 || ih <= 0 {
        return None;
    }
    let src = match child {
        Layer::Raster(img) => img,
        Layer::Color(c) => Image { w: 1, h: 1, rgba: c.to_vec() },
    };
    let mut out = vec![0u8; n * n * 4];
    for y in 0..ih {
        for x in 0..iw {
            // nearest of the child's pixels (the child is about as big as the layer already)
            let (sx, sy) = (((x as f32 + 0.5) / iw as f32 * src.w as f32) as usize, ((y as f32 + 0.5) / ih as f32 * src.h as f32) as usize);
            let s = (sy.min(src.h - 1) * src.w + sx.min(src.w - 1)) * 4;
            let (dx, dy) = (x0 + x, y0 + y);
            if dx >= 0 && dy >= 0 && (dx as usize) < n && (dy as usize) < n {
                let d = (dy as usize * n + dx as usize) * 4;
                out[d..d + 4].copy_from_slice(&src.rgba[s..s + 4]);
            }
        }
    }
    Some(Image { w: n, h: n, rgba: out })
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
    mask_sized(px, ICON_SIZE);
}

/// [`mask`] for an `side` x `side` image.
fn mask_sized(px: &mut [u8], side: usize) {
    let n = side as f32;
    let r = n * 0.22;
    for y in 0..side {
        for x in 0..side {
            let qx = ((x as f32 + 0.5) - n / 2.0).abs() - (n / 2.0 - r);
            let qy = ((y as f32 + 0.5) - n / 2.0).abs() - (n / 2.0 - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let i = (y * side + x) * 4 + 3;
            px[i] = (px[i] as f32 * cover) as u8;
        }
    }
}

/// A legacy (pre-adaptive) launcher raster that fills its whole square with opaque pixels, right up to the corners (Discord's), as a PNG with the
/// same anti-aliased rounded-square shape every composed adaptive icon has: a launcher draws such an icon in its own mask, the app grid draws
/// the file as it is, and a hard square next to rounded neighbours looks broken. `None` when the icon already has its own shape (transparent
/// corners), is not square, or cannot be decoded: the caller keeps the file as it is.
pub fn round_opaque_square(data: &[u8]) -> Option<Vec<u8>> {
    let img = raster_decode(data)?;
    let n = img.w;
    if img.w != img.h || !(32..=1024).contains(&n) {
        return None;
    }
    let alpha = |x: usize, y: usize| img.rgba[(y * n + x) * 4 + 3];
    if [(0, 0), (n - 1, 0), (0, n - 1), (n - 1, n - 1)].iter().any(|&(x, y)| alpha(x, y) < 250) {
        return None;
    }
    let mut rgba = img.rgba;
    mask_sized(&mut rgba, n);
    png_rgba(n as u32, n as u32, &rgba)
}

fn compose_element(apk: &Apk, root: &Element, cfg: &Config, depth: usize) -> Option<Image> {
    let mut canvas = vec![0u8; ICON_SIZE * ICON_SIZE * 4];
    if root.name == "vector" {
        // a plain vector icon: drawn as it is, no adaptive mask
        return crate::vector::render_vector(apk, root, cfg, ICON_SIZE);
    }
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

    /// A PNG chunk with a dummy CRC (the decoder does not check it).
    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v.extend_from_slice(&[0; 4]);
        v
    }

    fn png_of(w: u32, h: u32, depth: u8, ctype: u8, plte: &[u8], rows: &[&[u8]]) -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use std::io::Write;
        let mut ihdr = [w.to_be_bytes(), h.to_be_bytes()].concat();
        ihdr.extend_from_slice(&[depth, ctype, 0, 0, 0]);
        let mut raw = vec![];
        for r in rows {
            raw.push(0u8);
            raw.extend_from_slice(r);
        }
        let mut z = ZlibEncoder::new(vec![], flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        out.extend(chunk(b"IHDR", &ihdr));
        if !plte.is_empty() {
            out.extend(chunk(b"PLTE", plte));
        }
        out.extend(chunk(b"IDAT", &z.finish().unwrap()));
        out.extend(chunk(b"IEND", &[]));
        out
    }

    /// Bit depths below 8 (and 16): a 1-bit palette, a 4-bit grey ramp, a 16-bit RGB pixel (the high bytes).
    #[test]
    fn png_decodes_every_legal_bit_depth() {
        // 1-bit palette, 3x2: index bits 101 / 010 (rows are byte aligned)
        let p = png_of(3, 2, 1, 3, &[255, 0, 0, 0, 0, 255], &[&[0b1010_0000], &[0b0100_0000]]);
        let i = png_decode(&p).unwrap();
        let px: Vec<[u8; 3]> = i.rgba.chunks(4).map(|c| [c[0], c[1], c[2]]).collect();
        assert_eq!(px, [[0, 0, 255], [255, 0, 0], [0, 0, 255], [255, 0, 0], [0, 0, 255], [255, 0, 0]]);
        // 4-bit grey 2x1: 0 and 15 -> black and white
        let i = png_decode(&png_of(2, 1, 4, 0, &[], &[&[0x0f]])).unwrap();
        assert_eq!(&i.rgba[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
        // 16-bit RGB 1x1
        let i = png_decode(&png_of(1, 1, 16, 2, &[], &[&[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc]])).unwrap();
        assert_eq!(i.rgba, [0x12, 0x56, 0x9a, 255]);
        // not legal: 16-bit palette
        assert!(png_decode(&png_of(1, 1, 16, 3, &[0, 0, 0], &[&[0, 0]])).is_none());
    }

    #[test]
    fn opaque_squares_get_rounded() {
        // a 64 px opaque square: corners become transparent, the centre stays; one with its own transparent corners is left alone
        let opaque = |w: usize, h: usize| -> Vec<u8> { (0..w * h).flat_map(|_| [200u8, 100, 50, 255]).collect() };
        let sq = png_rgba(64, 64, &opaque(64, 64)).unwrap();
        let out = png_decode(&round_opaque_square(&sq).unwrap()).unwrap();
        assert_eq!(out.rgba[3], 0);
        assert_eq!(out.rgba[(32 * 64 + 32) * 4 + 3], 255);
        let mut shaped = opaque(64, 64);
        shaped[3] = 0;
        assert!(round_opaque_square(&png_rgba(64, 64, &shaped).unwrap()).is_none());
        // not square
        assert!(round_opaque_square(&png_rgba(64, 32, &opaque(64, 32)).unwrap()).is_none());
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
