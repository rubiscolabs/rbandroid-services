//! Small self-contained helpers: a JSON writer (the `x-rubisco-android` hint), base64, a PNG encoder, and the
//! child-process-free `.desktop` quoting.

use std::fmt::Write as _;

// ---------------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------------

/// A minimal streaming JSON object writer: `{"k":v,...}` with correct string escaping. Enough for the
/// notification hint; the shell parses it with `jsonDecode`.
pub struct JsonObject {
    out: String,
    first: bool,
}

pub fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl JsonObject {
    pub fn new() -> JsonObject {
        JsonObject { out: String::from("{"), first: true }
    }
    fn key(&mut self, k: &str) {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        json_escape(k, &mut self.out);
        self.out.push(':');
    }
    pub fn str(&mut self, k: &str, v: &str) -> &mut Self {
        self.key(k);
        json_escape(v, &mut self.out);
        self
    }
    /// A string, only when it is not empty.
    pub fn str_nonempty(&mut self, k: &str, v: Option<&str>) -> &mut Self {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            self.str(k, v);
        }
        self
    }
    pub fn int(&mut self, k: &str, v: i64) -> &mut Self {
        self.key(k);
        let _ = write!(self.out, "{v}");
        self
    }
    pub fn float(&mut self, k: &str, v: f64) -> &mut Self {
        self.key(k);
        if v.is_finite() {
            let _ = write!(self.out, "{v}");
        } else {
            self.out.push('0');
        }
        self
    }
    pub fn bool(&mut self, k: &str, v: bool) -> &mut Self {
        self.key(k);
        self.out.push_str(if v { "true" } else { "false" });
        self
    }
    /// Raw JSON (an object / array built elsewhere).
    pub fn raw(&mut self, k: &str, json: &str) -> &mut Self {
        self.key(k);
        self.out.push_str(json);
        self
    }
    pub fn str_array(&mut self, k: &str, items: &[String]) -> &mut Self {
        self.key(k);
        self.out.push('[');
        for (i, s) in items.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            json_escape(s, &mut self.out);
        }
        self.out.push(']');
        self
    }
    pub fn finish(mut self) -> String {
        self.out.push('}');
        self.out
    }
}

impl Default for JsonObject {
    fn default() -> Self {
        Self::new()
    }
}

/// `[a,b,...]` of already-serialised items.
pub fn json_array(items: &[String]) -> String {
    format!("[{}]", items.join(","))
}

// ---------------------------------------------------------------------------------------------
// base64 (standard alphabet, padded: what Dart's `base64Decode` reads)
// ---------------------------------------------------------------------------------------------

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, t) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for b in data {
        c = table[((c ^ *b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// An 8-bit RGBA PNG from straight (non-premultiplied) `rgba` pixels, `width * height * 4` bytes.
pub fn png_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;
    if width == 0 || height == 0 || width > 4096 || height > 4096 || rgba.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks(width as usize * 4) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&raw).ok()?;
    let idat = z.finish().ok()?;
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bit, RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    Some(out)
}

/// Pixels of an Android `Bitmap` (`SkColorType`, `SkAlphaType`) as straight RGBA, or `None` for formats we do not
/// convert. `row_bytes` may exceed `width * bpp`.
pub fn bitmap_to_rgba(color_type: i32, alpha_type: i32, width: i32, height: i32, row_bytes: i32, pixels: &[u8]) -> Option<Vec<u8>> {
    let (w, h, rb) = (width as usize, height as usize, row_bytes as usize);
    if width <= 0 || height <= 0 || width > 4096 || height > 4096 {
        return None;
    }
    let bpp = match color_type {
        4 | 6 => 4, // kRGBA_8888, kBGRA_8888
        3 => 2,     // kRGB_565
        1 => 1,     // kAlpha_8
        _ => return None,
    };
    if rb < w * bpp || pixels.len() < rb * (h - 1) + w * bpp {
        return None;
    }
    let premul = alpha_type == 2;
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = &pixels[y * rb..y * rb + w * bpp];
        for x in 0..w {
            let (mut r, mut g, mut b, a);
            match color_type {
                4 => {
                    (r, g, b, a) = (row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]);
                }
                6 => {
                    (b, g, r, a) = (row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]);
                }
                3 => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    r = ((v >> 11) & 31) as u8;
                    g = ((v >> 5) & 63) as u8;
                    b = (v & 31) as u8;
                    r = r << 3 | r >> 2;
                    g = g << 2 | g >> 4;
                    b = b << 3 | b >> 2;
                    a = 255;
                }
                _ => {
                    (r, g, b, a) = (255, 255, 255, row[x]);
                }
            }
            if premul && color_type != 1 && a != 0 && a != 255 {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                (r, g, b) = (un(r), un(g), un(b));
            }
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// .desktop quoting
// ---------------------------------------------------------------------------------------------

/// Escapes a value for a `.desktop` file (`\\`, `\n`, `\t`, `\r`; leading spaces).
pub fn desktop_escape(v: &str) -> String {
    let mut o = String::new();
    for (i, c) in v.chars().enumerate() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            ' ' if i == 0 => o.push_str("\\s"),
            c => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escapes_and_nests() {
        let mut o = JsonObject::new();
        o.str("a", "q\"\\\n\u{1}é").int("n", -3).bool("b", true).float("f", 1.5).str_array("l", &["x".into(), "y\"".into()]);
        let inner = {
            let mut i = JsonObject::new();
            i.int("k", 1);
            i.finish()
        };
        o.raw("o", &inner).raw("arr", &json_array(&[inner.clone(), inner]));
        assert_eq!(o.finish(), r#"{"a":"q\"\\\n\u0001é","n":-3,"b":true,"f":1.5,"l":["x","y\""],"o":{"k":1},"arr":[{"k":1},{"k":1}]}"#);
    }

    #[test]
    fn base64_round_trip_and_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        for n in 0..70usize {
            let d: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            assert_eq!(base64_decode(&base64(&d)).unwrap(), d);
        }
    }

    #[test]
    fn png_has_valid_structure_and_decodes_with_flate2() {
        let px: Vec<u8> = (0..4 * 3 * 4).map(|i| i as u8).collect();
        let p = png_rgba(4, 3, &px).unwrap();
        assert_eq!(&p[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        // walk the chunks and verify every CRC; inflate IDAT and check the scanlines
        let mut pos = 8;
        let mut idat = vec![];
        let mut kinds = vec![];
        while pos < p.len() {
            let len = u32::from_be_bytes(p[pos..pos + 4].try_into().unwrap()) as usize;
            let body = &p[pos + 4..pos + 8 + len];
            let crc = u32::from_be_bytes(p[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc32(body), crc, "crc of {:?}", &body[..4]);
            kinds.push(String::from_utf8_lossy(&body[..4]).to_string());
            if &body[..4] == b"IDAT" {
                idat.extend_from_slice(&body[4..]);
            }
            pos += 12 + len;
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        use std::io::Read;
        let mut raw = vec![];
        flate2::read::ZlibDecoder::new(&idat[..]).read_to_end(&mut raw).unwrap();
        assert_eq!(raw.len(), 3 * (1 + 16));
        assert_eq!(&raw[1..17], &px[..16]);
        // the CRC of "IEND" is the well-known constant
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn bitmap_conversion() {
        // premultiplied RGBA: (128, 0, 0, 128) -> straight (255, 0, 0, 128)
        let rgba = bitmap_to_rgba(4, 2, 1, 1, 4, &[128, 0, 0, 128]).unwrap();
        assert_eq!(rgba, [255, 0, 0, 128]);
        // BGRA swaps
        assert_eq!(bitmap_to_rgba(6, 3, 1, 1, 4, &[1, 2, 3, 255]).unwrap(), [3, 2, 1, 255]);
        // RGB565 white
        assert_eq!(bitmap_to_rgba(3, 1, 1, 1, 2, &[0xFF, 0xFF]).unwrap(), [255, 255, 255, 255]);
        // row padding
        assert_eq!(bitmap_to_rgba(4, 3, 1, 2, 8, &[1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8]).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
        // too short / unsupported
        assert!(bitmap_to_rgba(4, 3, 2, 2, 8, &[0; 8]).is_none());
        assert!(bitmap_to_rgba(5, 3, 1, 1, 8, &[0; 8]).is_none());
    }

    #[test]
    fn desktop_values_are_escaped() {
        assert_eq!(desktop_escape(" a\\b\nc"), "\\sa\\\\b\\nc");
    }
}
