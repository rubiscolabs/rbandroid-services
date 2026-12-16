//! Frame readback for the headless VM compositor: what the apps' layers look like, as PNG files.
//!
//! The VM has no display, so the logging compositor ([`crate::sfglue`]'s `SfHost`) only counted buffers. With
//! `RB_SF_DUMP=DIR` it also keeps the latest buffer of every layer (the gralloc handle is a memfd the app draws into,
//! `rbgralloc`'s `rubisco_gralloc_handle_v1`) and, when the file `DIR/request` appears, composes the visible layers in
//! z-order (position, scale, clip, layer alpha, premultiplied source-over) into `DIR/screen.png` plus one PNG per layer
//! (`layer-<id>-<name>.png`) and a `screen.txt` with the layer list, then removes `request` and writes `DIR/done`.
//! This is the "screencap oracle" of the test rig: `screencap` itself needs an offscreen render path (docs/core/rbsf.md).
//!
//! Not composited: rotation/shear transforms (axis-aligned scale + translate only), blur, shadows, rounded corners,
//! dataspace conversion, YUV buffers.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rbsf::gbuf::GraphicBuffer;
use rbsf::host::{Commit, LayerKind, LayerSnapshot};

const FOURCC_ABGR8888: i32 = 0x3432_4241;
const FOURCC_XBGR8888: i32 = 0x3432_4258;
const FOURCC_ARGB8888: i32 = 0x3432_5241;
const FOURCC_XRGB8888: i32 = 0x3432_5258;
const FOURCC_RGB565: i32 = 0x3631_4752;

/// Pixel layouts we can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// bytes R G B A
    Rgba,
    /// bytes R G B X
    Rgbx,
    /// bytes B G R A
    Bgra,
    /// bytes B G R X
    Bgrx,
    Rgb565,
}

/// The layout from the gralloc handle's ints (`HandleV1`: [2] fourcc, [19] HAL format) or, without a handle, the HAL format.
pub fn layout_of(hal_format: i32, handle_ints: Option<&[i32]>) -> Option<Layout> {
    if let Some(i) = handle_ints.filter(|i| i.len() >= 24 && i[0] == 0x5242_4742) {
        match i[2] {
            FOURCC_ABGR8888 => return Some(Layout::Rgba),
            FOURCC_XBGR8888 => return Some(Layout::Rgbx),
            FOURCC_ARGB8888 => return Some(Layout::Bgra),
            FOURCC_XRGB8888 => return Some(Layout::Bgrx),
            FOURCC_RGB565 => return Some(Layout::Rgb565),
            _ => {}
        }
    }
    match hal_format {
        1 => Some(Layout::Rgba),
        2 => Some(Layout::Rgbx),
        5 => Some(Layout::Bgra),
        4 => Some(Layout::Rgb565),
        _ => None,
    }
}

/// Convert rows of `layout` pixels (`stride_bytes` per row) to straight-copied RGBA bytes (premultiplied stays premultiplied;
/// X formats get alpha 255).
pub fn to_rgba(src: &[u8], width: usize, height: usize, stride_bytes: usize, layout: Layout) -> Option<Vec<u8>> {
    let bpp = if layout == Layout::Rgb565 { 2 } else { 4 };
    if width == 0 || height == 0 || stride_bytes < width * bpp || src.len() < stride_bytes * (height - 1) + width * bpp {
        return None;
    }
    let mut out = vec![0u8; width * height * 4];
    for y in 0..height {
        let row = &src[y * stride_bytes..y * stride_bytes + width * bpp];
        let o = &mut out[y * width * 4..(y + 1) * width * 4];
        for x in 0..width {
            let d = &mut o[x * 4..x * 4 + 4];
            match layout {
                Layout::Rgba => d.copy_from_slice(&row[x * 4..x * 4 + 4]),
                Layout::Rgbx => d.copy_from_slice(&[row[x * 4], row[x * 4 + 1], row[x * 4 + 2], 255]),
                Layout::Bgra => d.copy_from_slice(&[row[x * 4 + 2], row[x * 4 + 1], row[x * 4], row[x * 4 + 3]]),
                Layout::Bgrx => d.copy_from_slice(&[row[x * 4 + 2], row[x * 4 + 1], row[x * 4], 255]),
                Layout::Rgb565 => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    let (r, g, b) = ((v >> 11) & 31, (v >> 5) & 63, v & 31);
                    d.copy_from_slice(&[(r * 255 / 31) as u8, (g * 255 / 63) as u8, (b * 255 / 31) as u8, 255]);
                }
            }
        }
    }
    Some(out)
}

/// `premultiplied` RGBA canvas.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        let mut px = vec![0u8; w * h * 4];
        for p in px.chunks_mut(4) {
            p[3] = 255; // opaque black
        }
        Canvas { w, h, px }
    }

    /// Source-over of premultiplied `src` (`sw`x`sh`) scaled by `(sx, sy)` and placed at `(tx, ty)`, limited to `clip`
    /// (x0, y0, x1, y1), times `alpha`.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(&mut self, src: &[u8], sw: usize, sh: usize, tx: f32, ty: f32, sx: f32, sy: f32, clip: Option<(f32, f32, f32, f32)>, alpha: f32) {
        if sx <= 0.0 || sy <= 0.0 || sw == 0 || sh == 0 {
            return;
        }
        let (dw, dh) = (sw as f32 * sx, sh as f32 * sy);
        let (mut x0, mut y0, mut x1, mut y1) = (tx.max(0.0), ty.max(0.0), (tx + dw).min(self.w as f32), (ty + dh).min(self.h as f32));
        if let Some((cx0, cy0, cx1, cy1)) = clip {
            x0 = x0.max(cx0);
            y0 = y0.max(cy0);
            x1 = x1.min(cx1);
            y1 = y1.min(cy1);
        }
        let a = alpha.clamp(0.0, 1.0);
        for y in (y0.floor() as usize)..(y1.ceil().max(0.0) as usize).min(self.h) {
            let syy = (((y as f32 + 0.5 - ty) / sy) as usize).min(sh - 1);
            for x in (x0.floor() as usize)..(x1.ceil().max(0.0) as usize).min(self.w) {
                let sxx = (((x as f32 + 0.5 - tx) / sx) as usize).min(sw - 1);
                let s = &src[(syy * sw + sxx) * 4..(syy * sw + sxx) * 4 + 4];
                let sa = s[3] as f32 / 255.0 * a;
                let d = &mut self.px[(y * self.w + x) * 4..(y * self.w + x) * 4 + 4];
                for c in 0..3 {
                    d[c] = (s[c] as f32 * a + d[c] as f32 * (1.0 - sa)).round().min(255.0) as u8;
                }
                d[3] = (255.0f32 * sa + d[3] as f32 * (1.0 - sa)).round().min(255.0) as u8;
            }
        }
    }

    /// Un-premultiplied PNG bytes.
    pub fn png(&self) -> Option<Vec<u8>> {
        let mut straight = self.px.clone();
        for p in straight.chunks_mut(4) {
            if p[3] != 0 && p[3] != 255 {
                for c in 0..3 {
                    p[c] = ((p[c] as u32 * 255 / p[3] as u32).min(255)) as u8;
                }
            }
        }
        rbshell::util::png_rgba(self.w as u32, self.h as u32, &straight)
    }
}

/// Maps `len` bytes at `offset` of `fd` read-only and runs `f` on them.
fn with_mapping<R>(fd: i32, offset: usize, len: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let page = 4096usize;
    let aligned = offset / page * page;
    let delta = offset - aligned;
    // SAFETY: a shared read-only mapping of an fd we hold, unmapped before returning; the memfd has sealed size so the pages
    // stay valid (a writer racing with us only produces a torn picture).
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), len + delta, libc::PROT_READ, libc::MAP_SHARED, fd, aligned as libc::off_t);
        if p == libc::MAP_FAILED {
            return None;
        }
        let r = f(std::slice::from_raw_parts((p as *const u8).add(delta), len));
        libc::munmap(p, len + delta);
        Some(r)
    }
}

/// RGBA of a buffer through its gralloc handle.
pub fn read_buffer(b: &GraphicBuffer) -> Option<(usize, usize, Vec<u8>)> {
    let h = b.handle.as_ref()?;
    let fd = h.fds.first()?.as_raw_fd();
    let layout = layout_of(b.format, Some(&h.ints))?;
    let (w, hh) = (b.width.max(0) as usize, b.height.max(0) as usize);
    let (off, size, stride) = if h.ints.len() >= 24 && h.ints[0] == 0x5242_4742 {
        (h.ints[8] as usize, h.ints[12] as usize, h.ints[4] as usize)
    } else {
        let bpp = if layout == Layout::Rgb565 { 2 } else { 4 };
        (0, b.stride.max(0) as usize * bpp * hh, b.stride.max(0) as usize * bpp)
    };
    if size == 0 || w == 0 || hh == 0 {
        return None;
    }
    with_mapping(fd, off, size, |m| to_rgba(m, w, hh, stride, layout)).flatten().map(|v| (w, hh, v))
}

struct Held {
    snap: LayerSnapshot,
    buffer: Option<Arc<GraphicBuffer>>,
}

pub struct FrameDump {
    pub dir: PathBuf,
    bufs: Mutex<HashMap<u64, Arc<GraphicBuffer>>>,
    layers: Mutex<HashMap<i32, Held>>,
    z: Mutex<Vec<i32>>,
    display: Mutex<(usize, usize)>,
}

impl FrameDump {
    pub fn new(dir: impl Into<PathBuf>, display: (usize, usize)) -> Arc<FrameDump> {
        let dir = dir.into();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o777));
        Arc::new(FrameDump { dir, bufs: Default::default(), layers: Default::default(), z: Default::default(), display: Mutex::new(display) })
    }

    pub fn import(&self, buffer_id: u64, buffer: Arc<GraphicBuffer>) {
        self.bufs.lock().unwrap().insert(buffer_id, buffer);
    }

    pub fn commit(&self, c: &Commit) {
        if let Some(d) = c.displays.first() {
            if d.width > 0 && d.height > 0 && d.orientation % 2 == 0 {
                *self.display.lock().unwrap() = (d.width as usize, d.height as usize);
            }
        }
        let bufs = self.bufs.lock().unwrap();
        let mut layers = self.layers.lock().unwrap();
        for s in &c.changed {
            let prev = layers.get(&s.layer_id).and_then(|h| h.buffer.clone());
            let buffer = s.buffer.as_ref().and_then(|b| bufs.get(&b.buffer_id).cloned()).or(prev);
            layers.insert(s.layer_id, Held { snap: s.clone(), buffer });
        }
        for r in &c.removed {
            layers.remove(r);
        }
        if let Some(z) = &c.z_order {
            *self.z.lock().unwrap() = z.iter().find(|(stack, _)| *stack == 0).or(z.first()).map(|(_, v)| v.clone()).unwrap_or_default();
        }
    }

    pub fn layer_removed(&self, id: i32) {
        self.layers.lock().unwrap().remove(&id);
    }

    /// Called from the compositor thread: serve a pending `request` file.
    pub fn poll(&self) {
        let req = self.dir.join("request");
        if !req.exists() {
            return;
        }
        let _ = std::fs::remove_file(self.dir.join("done"));
        let report = self.render(&self.dir);
        let _ = std::fs::write(self.dir.join("screen.txt"), report);
        let _ = std::fs::remove_file(&req);
        let _ = std::fs::write(self.dir.join("done"), b"1\n");
    }

    /// Compose to `dir/screen.png`, write the layer PNGs; the report lists every layer.
    pub fn render(&self, dir: &Path) -> String {
        let (w, h) = *self.display.lock().unwrap();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("layer-") && n.ends_with(".png") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let mut canvas = Canvas::new(w, h);
        let layers = self.layers.lock().unwrap();
        let z = self.z.lock().unwrap().clone();
        let mut report = format!("display {w}x{h}\n");
        let mut order: Vec<i32> = z.clone();
        for id in layers.keys() {
            if !order.contains(id) {
                order.push(*id); // not in the z list (children order unknown): draw last
            }
        }
        for id in order {
            let Some(held) = layers.get(&id) else { continue };
            let s = &held.snap;
            let drawable = s.visible && s.kind == LayerKind::BufferState;
            let mut line = format!("layer {id} '{}' kind={:?} visible={} task={} pos=({:.0},{:.0}) alpha={:.2}", s.name, s.kind, s.visible, s.task_id, s.transform.tx, s.transform.ty, s.alpha);
            match held.buffer.as_ref() {
                None => line.push_str(" buffer=none"),
                Some(b) => {
                    line.push_str(&format!(" buffer={}x{} fmt={}", b.width, b.height, b.format));
                    match read_buffer(b) {
                        None => line.push_str(" (unreadable)"),
                        Some((bw, bh, rgba)) => {
                            let nonzero = rgba.chunks(4).filter(|p| p[3] != 0 && (p[0] | p[1] | p[2]) != 0).count();
                            line.push_str(&format!(" lit_pixels={nonzero}"));
                            let mut one = Canvas::new(bw, bh);
                            one.px.copy_from_slice(&rgba);
                            let safe: String = s.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(60).collect();
                            if let Some(p) = one.png() {
                                let _ = std::fs::write(dir.join(format!("layer-{id}-{safe}.png")), p);
                            }
                            if drawable {
                                let clip = s.clip.map(|r| (r.left, r.top, r.right, r.bottom));
                                canvas.blit(&rgba, bw, bh, s.transform.tx, s.transform.ty, s.transform.a, s.transform.d, clip, s.alpha);
                            }
                        }
                    }
                }
            }
            report.push_str(&line);
            report.push('\n');
        }
        if let Some(p) = canvas.png() {
            let _ = std::fs::write(dir.join("screen.png"), p);
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_layouts() {
        // 2x1, stride 8: RGBA
        let rgba = to_rgba(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1, 8, Layout::Rgba).unwrap();
        assert_eq!(rgba, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let bgra = to_rgba(&[3, 2, 1, 4, 7, 6, 5, 8], 2, 1, 8, Layout::Bgra).unwrap();
        assert_eq!(bgra, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let x = to_rgba(&[1, 2, 3, 99, 5, 6, 7, 99], 2, 1, 8, Layout::Rgbx).unwrap();
        assert_eq!(x, vec![1, 2, 3, 255, 5, 6, 7, 255]);
        // 565: pure red, pure green
        let c = to_rgba(&[0x00, 0xf8, 0xe0, 0x07], 2, 1, 4, Layout::Rgb565).unwrap();
        assert_eq!(c, vec![255, 0, 0, 255, 0, 255, 0, 255]);
        // stride larger than the row, too short input
        assert!(to_rgba(&[0; 16], 2, 2, 8, Layout::Rgba).is_some());
        assert!(to_rgba(&[0; 10], 2, 2, 8, Layout::Rgba).is_none());
        assert!(to_rgba(&[0; 16], 2, 2, 4, Layout::Rgba).is_none());
    }

    #[test]
    fn layout_from_the_handle_or_the_hal_format() {
        let mut ints = [0i32; 24];
        ints[0] = 0x5242_4742;
        ints[2] = FOURCC_ARGB8888;
        assert_eq!(layout_of(0x22, Some(&ints)), Some(Layout::Bgra));
        ints[2] = FOURCC_ABGR8888;
        assert_eq!(layout_of(0x22, Some(&ints)), Some(Layout::Rgba));
        assert_eq!(layout_of(5, None), Some(Layout::Bgra));
        assert_eq!(layout_of(0x22, None), None);
    }

    #[test]
    fn blit_places_scales_clips_and_blends() {
        let mut c = Canvas::new(4, 4);
        // 2x2 opaque red at (1,1)
        let red = [255u8, 0, 0, 255].repeat(4);
        c.blit(&red, 2, 2, 1.0, 1.0, 1.0, 1.0, None, 1.0);
        let at = |c: &Canvas, x: usize, y: usize| c.px[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].to_vec();
        assert_eq!(at(&c, 1, 1), vec![255, 0, 0, 255]);
        assert_eq!(at(&c, 2, 2), vec![255, 0, 0, 255]);
        assert_eq!(at(&c, 0, 0), vec![0, 0, 0, 255]);
        assert_eq!(at(&c, 3, 3), vec![0, 0, 0, 255]);
        // scaled 2x from a 1x1 green into the corner, clipped to x < 1
        let green = [0u8, 255, 0, 255];
        let mut c = Canvas::new(4, 4);
        c.blit(&green, 1, 1, 0.0, 0.0, 2.0, 2.0, Some((0.0, 0.0, 1.0, 4.0)), 1.0);
        assert_eq!(at(&c, 0, 0), vec![0, 255, 0, 255]);
        assert_eq!(at(&c, 1, 0), vec![0, 0, 0, 255]);
        // half alpha over black (premultiplied source of full red at alpha .5 layer alpha)
        let mut c = Canvas::new(1, 1);
        c.blit(&[255, 0, 0, 255], 1, 1, 0.0, 0.0, 1.0, 1.0, None, 0.5);
        assert_eq!(c.px, vec![128, 0, 0, 255]);
        assert!(c.png().unwrap().starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
