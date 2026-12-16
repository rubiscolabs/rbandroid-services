//! `ResTable_config`: the configuration qualifiers of a resource, with Android's
//! matching (`ResTable_config::match`) and ranking (`isBetterThan`) rules.
//!
//! Locale handling is an approximation of `LocaleData` (a mini likely-script table and
//! a simple region ranking instead of the CLDR parent-locale tables); everything else
//! follows ResourceTypes.cpp rule for rule.

use crate::error::{Error, Rd, Result};

pub const DENSITY_DEFAULT: u16 = 0;
pub const DENSITY_LOW: u16 = 120;
pub const DENSITY_MEDIUM: u16 = 160;
pub const DENSITY_TV: u16 = 213;
pub const DENSITY_HIGH: u16 = 240;
pub const DENSITY_XHIGH: u16 = 320;
pub const DENSITY_XXHIGH: u16 = 480;
pub const DENSITY_XXXHIGH: u16 = 640;
pub const DENSITY_ANY: u16 = 0xFFFE;
pub const DENSITY_NONE: u16 = 0xFFFF;

pub const MASK_SCREENSIZE: u8 = 0x0f;
pub const SCREENSIZE_SMALL: u8 = 1;
pub const SCREENSIZE_NORMAL: u8 = 2;
pub const SCREENSIZE_LARGE: u8 = 3;
pub const SCREENSIZE_XLARGE: u8 = 4;
pub const MASK_SCREENLONG: u8 = 0x30;
pub const SCREENLONG_NO: u8 = 0x10;
pub const SCREENLONG_YES: u8 = 0x20;
pub const MASK_LAYOUTDIR: u8 = 0xc0;
pub const LAYOUTDIR_LTR: u8 = 0x40;
pub const LAYOUTDIR_RTL: u8 = 0x80;
pub const MASK_UI_MODE_TYPE: u8 = 0x0f;
pub const UI_MODE_TYPE_NORMAL: u8 = 1;
pub const UI_MODE_TYPE_DESK: u8 = 2;
pub const UI_MODE_TYPE_CAR: u8 = 3;
pub const UI_MODE_TYPE_TELEVISION: u8 = 4;
pub const UI_MODE_TYPE_APPLIANCE: u8 = 5;
pub const UI_MODE_TYPE_WATCH: u8 = 6;
pub const UI_MODE_TYPE_VR: u8 = 7;
pub const MASK_UI_MODE_NIGHT: u8 = 0x30;
pub const UI_MODE_NIGHT_NO: u8 = 0x10;
pub const UI_MODE_NIGHT_YES: u8 = 0x20;
pub const MASK_SCREENROUND: u8 = 0x03;
pub const MASK_WIDE_COLOR_GAMUT: u8 = 0x03;
pub const MASK_HDR: u8 = 0x0c;
pub const MASK_KEYSHIDDEN: u8 = 0x03;
pub const KEYSHIDDEN_NO: u8 = 1;
pub const KEYSHIDDEN_YES: u8 = 2;
pub const KEYSHIDDEN_SOFT: u8 = 3;
pub const MASK_NAVHIDDEN: u8 = 0x0c;

/// A decoded `ResTable_config`. The all-zero value is the default ("any") configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Config {
    pub mcc: u16,
    pub mnc: u16,
    /// Packed language (see [`Config::language`]).
    pub language: [u8; 2],
    /// Packed region.
    pub country: [u8; 2],
    pub orientation: u8,
    pub touchscreen: u8,
    pub density: u16,
    pub keyboard: u8,
    pub navigation: u8,
    pub input_flags: u8,
    pub grammatical_inflection: u8,
    pub screen_width: u16,
    pub screen_height: u16,
    pub sdk_version: u16,
    pub minor_version: u16,
    pub screen_layout: u8,
    pub ui_mode: u8,
    pub smallest_screen_width_dp: u16,
    pub screen_width_dp: u16,
    pub screen_height_dp: u16,
    pub locale_script: [u8; 4],
    pub locale_variant: [u8; 8],
    pub screen_layout2: u8,
    pub color_mode: u8,
    pub locale_script_was_computed: bool,
    pub locale_numbering_system: [u8; 8],
}

fn unpack(p: [u8; 2], base: u8) -> String {
    if p[0] == 0 {
        return String::new();
    }
    if p[0] & 0x80 != 0 {
        let first = p[1] & 0x1f;
        let second = ((p[1] & 0xe0) >> 5) + ((p[0] & 0x03) << 3);
        let third = (p[0] & 0x7c) >> 2;
        [first, second, third]
            .iter()
            .map(|&c| (c + base) as char)
            .collect()
    } else {
        let mut s = String::new();
        s.push(p[0] as char);
        if p[1] != 0 {
            s.push(p[1] as char);
        }
        s
    }
}

fn pack(s: &str, base: u8) -> [u8; 2] {
    let b = s.as_bytes();
    match b.len() {
        2 => [b[0], b[1]],
        3 => {
            let (f, sec, t) = (
                b[0].wrapping_sub(base),
                b[1].wrapping_sub(base),
                b[2].wrapping_sub(base),
            );
            [0x80 | (t << 2) | (sec >> 3), (sec << 5) | f]
        }
        _ => [0, 0],
    }
}

fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

fn fill<const N: usize>(s: &str) -> [u8; N] {
    let mut o = [0u8; N];
    for (i, c) in s.bytes().take(N).enumerate() {
        o[i] = c;
    }
    o
}

impl Config {
    /// Parse a `ResTable_config` whose first u32 is its own size. Fields beyond `size`
    /// are zero. Returns the config and its declared size.
    pub fn parse(d: &[u8], mk: fn(String) -> Error) -> Result<(Config, usize)> {
        let full = Rd::new(d, mk);
        let size = full.u32(0)? as usize;
        if size < 28 {
            return full.err(format!("ResTable_config size {size} too small"));
        }
        if size > d.len() {
            return full.err(format!(
                "ResTable_config size {size} exceeds chunk ({})",
                d.len()
            ));
        }
        // Zero-extend to the largest known layout so absent fields read as 0.
        let mut buf = [0u8; 64];
        let n = size.min(64);
        buf[..n].copy_from_slice(&d[..n]);
        let r = Rd::new(&buf, mk);
        let mut c = Config {
            mcc: r.u16(4)?,
            mnc: r.u16(6)?,
            language: [buf[8], buf[9]],
            country: [buf[10], buf[11]],
            orientation: buf[12],
            touchscreen: buf[13],
            density: r.u16(14)?,
            keyboard: buf[16],
            navigation: buf[17],
            input_flags: buf[18],
            grammatical_inflection: buf[19],
            screen_width: r.u16(20)?,
            screen_height: r.u16(22)?,
            sdk_version: r.u16(24)?,
            minor_version: r.u16(26)?,
            screen_layout: buf[28],
            ui_mode: buf[29],
            smallest_screen_width_dp: r.u16(30)?,
            screen_width_dp: r.u16(32)?,
            screen_height_dp: r.u16(34)?,
            locale_script: [buf[36], buf[37], buf[38], buf[39]],
            locale_variant: [0; 8],
            screen_layout2: buf[48],
            color_mode: buf[49],
            locale_script_was_computed: buf[52] != 0,
            locale_numbering_system: [0; 8],
        };
        c.locale_variant.copy_from_slice(&buf[40..48]);
        c.locale_numbering_system.copy_from_slice(&buf[53..61]);
        Ok((c, size))
    }

    // ---- accessors -----------------------------------------------------------------

    /// Language code ("en", "fil"), empty if unset.
    pub fn language(&self) -> String {
        unpack(self.language, b'a')
    }
    /// Region ("US", "419"), empty if unset.
    pub fn region(&self) -> String {
        unpack(self.country, b'0')
    }
    pub fn script(&self) -> String {
        cstr(&self.locale_script)
    }
    pub fn variant(&self) -> String {
        cstr(&self.locale_variant)
    }
    /// BCP 47 tag of the locale ("" for the default), e.g. "en-US", "sr-Latn-RS".
    pub fn locale_tag(&self) -> String {
        let mut s = self.language();
        if s.is_empty() && self.region().is_empty() {
            return s;
        }
        if self.locale_script[0] != 0 && !self.locale_script_was_computed {
            s.push('-');
            s.push_str(&self.script());
        }
        let r = self.region();
        if !r.is_empty() {
            s.push('-');
            s.push_str(&r);
        }
        if self.locale_variant[0] != 0 {
            s.push('-');
            s.push_str(&self.variant());
        }
        s
    }

    fn imsi(&self) -> u32 {
        (self.mcc as u32) | ((self.mnc as u32) << 16)
    }
    fn locale(&self) -> u32 {
        u32::from_le_bytes([
            self.language[0],
            self.language[1],
            self.country[0],
            self.country[1],
        ])
    }
    fn screen_type(&self) -> u32 {
        (self.orientation as u32) | ((self.touchscreen as u32) << 8) | ((self.density as u32) << 16)
    }
    fn input(&self) -> u32 {
        (self.keyboard as u32) | ((self.navigation as u32) << 8) | ((self.input_flags as u32) << 16)
    }
    fn screen_size(&self) -> u32 {
        (self.screen_width as u32) | ((self.screen_height as u32) << 16)
    }
    fn version(&self) -> u32 {
        (self.sdk_version as u32) | ((self.minor_version as u32) << 16)
    }
    fn screen_config(&self) -> u32 {
        (self.screen_layout as u32)
            | ((self.ui_mode as u32) << 8)
            | ((self.smallest_screen_width_dp as u32) << 16)
    }
    fn screen_size_dp(&self) -> u32 {
        (self.screen_width_dp as u32) | ((self.screen_height_dp as u32) << 16)
    }
    fn screen_config2(&self) -> u32 {
        (self.screen_layout2 as u32) | ((self.color_mode as u32) << 8)
    }

    // ---- building a "device" configuration -------------------------------------------

    /// A typical phone: normal size screen, portrait, touch, no hardware keyboard, light
    /// theme, LTR, given density (dpi) and SDK level, default locale.
    pub fn phone(density: u16, sdk: u16) -> Config {
        Config {
            density,
            sdk_version: sdk,
            orientation: 1,
            touchscreen: 3,
            keyboard: 1,
            navigation: 1,
            input_flags: KEYSHIDDEN_SOFT | 4,
            screen_layout: SCREENSIZE_NORMAL | SCREENLONG_YES | LAYOUTDIR_LTR,
            ui_mode: UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_NO,
            screen_layout2: 1,
            color_mode: 0x01 | 0x04,
            ..Config::default()
        }
    }
    /// Set the locale from a BCP 47 tag ("en", "en-US", "pt-BR", "zh-Hant-TW"). The script
    /// is computed for known languages like Android does.
    pub fn with_locale(mut self, tag: &str) -> Config {
        let parts: Vec<&str> = tag.split(['-', '_']).collect();
        self.language = [0; 2];
        self.country = [0; 2];
        self.locale_script = [0; 4];
        self.locale_variant = [0; 8];
        if let Some(l) = parts.first().filter(|l| (2..=3).contains(&l.len())) {
            self.language = pack(&l.to_ascii_lowercase(), b'a');
        }
        for p in parts.iter().skip(1) {
            if p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()) {
                let mut s = p.to_ascii_lowercase();
                s[..1].make_ascii_uppercase();
                self.locale_script = fill(&s);
            } else if (p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
                || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
            {
                self.country = pack(&p.to_ascii_uppercase(), b'0');
            } else if p.len() >= 5 {
                self.locale_variant = fill(p);
            }
        }
        if self.locale_script[0] == 0 {
            if let Some(s) = compute_script(&self.language(), &self.region()) {
                self.locale_script = fill(s);
                self.locale_script_was_computed = true;
            }
        } else {
            self.locale_script_was_computed = false;
        }
        self
    }
    pub fn with_density(mut self, dpi: u16) -> Config {
        self.density = dpi;
        self
    }
    pub fn with_sdk(mut self, sdk: u16) -> Config {
        self.sdk_version = sdk;
        self
    }
    pub fn with_night(mut self, night: bool) -> Config {
        self.ui_mode = (self.ui_mode & !MASK_UI_MODE_NIGHT)
            | if night {
                UI_MODE_NIGHT_YES
            } else {
                UI_MODE_NIGHT_NO
            };
        self
    }
    pub fn with_ui_type(mut self, t: u8) -> Config {
        self.ui_mode = (self.ui_mode & !MASK_UI_MODE_TYPE) | t;
        self
    }
    /// Screen dimensions in dp (also sets smallestScreenWidthDp and the size class).
    pub fn with_screen_dp(mut self, w: u16, h: u16) -> Config {
        self.screen_width_dp = w;
        self.screen_height_dp = h;
        self.smallest_screen_width_dp = w.min(h);
        let (long, short) = (w.max(h), w.min(h));
        let size = if long >= 960 && short >= 720 {
            SCREENSIZE_XLARGE
        } else if long >= 640 && short >= 480 {
            SCREENSIZE_LARGE
        } else if long >= 470 && short >= 320 {
            SCREENSIZE_NORMAL
        } else {
            SCREENSIZE_SMALL
        };
        let is_long = (long as u32 * 10) >= (short as u32 * 15) && long > short;
        self.screen_layout = (self.screen_layout & MASK_LAYOUTDIR)
            | size
            | if is_long {
                SCREENLONG_YES
            } else {
                SCREENLONG_NO
            };
        self.orientation = if w > h { 2 } else { 1 };
        self
    }
    pub fn with_screen_px(mut self, w: u16, h: u16) -> Config {
        self.screen_width = w;
        self.screen_height = h;
        self
    }

    // ---- matching ----------------------------------------------------------------------

    /// `ResTable_config::match`: can a resource with this config be used for `settings`?
    pub fn matches(&self, settings: &Config) -> bool {
        if self.imsi() != 0 {
            if self.mcc != 0 && self.mcc != settings.mcc {
                return false;
            }
            if self.mnc != 0 && self.mnc != settings.mnc {
                return false;
            }
        }
        if self.locale() != 0 {
            if !langs_equivalent(self.language, settings.language) {
                return false;
            }
            let mut countries_must_match = false;
            let mut script: Option<[u8; 4]> = None;
            if settings.locale_script[0] == 0 {
                countries_must_match = true;
            } else if self.locale_script[0] == 0 && !self.locale_script_was_computed {
                match compute_script(&self.language(), &self.region()) {
                    Some(s) => script = Some(fill(s)),
                    None => countries_must_match = true,
                }
            } else {
                script = Some(self.locale_script);
            }
            if countries_must_match {
                if self.country[0] != 0 && self.country != settings.country {
                    return false;
                }
            } else if script != Some(settings.locale_script) {
                return false;
            }
        }
        if self.grammatical_inflection != 0
            && self.grammatical_inflection != settings.grammatical_inflection
        {
            return false;
        }
        if self.screen_config() != 0 {
            let ld = self.screen_layout & MASK_LAYOUTDIR;
            if ld != 0 && ld != settings.screen_layout & MASK_LAYOUTDIR {
                return false;
            }
            let ss = self.screen_layout & MASK_SCREENSIZE;
            if ss != 0 && ss > settings.screen_layout & MASK_SCREENSIZE {
                return false;
            }
            let sl = self.screen_layout & MASK_SCREENLONG;
            if sl != 0 && sl != settings.screen_layout & MASK_SCREENLONG {
                return false;
            }
            let ut = self.ui_mode & MASK_UI_MODE_TYPE;
            if ut != 0 && ut != settings.ui_mode & MASK_UI_MODE_TYPE {
                return false;
            }
            let un = self.ui_mode & MASK_UI_MODE_NIGHT;
            if un != 0 && un != settings.ui_mode & MASK_UI_MODE_NIGHT {
                return false;
            }
            if self.smallest_screen_width_dp != 0
                && self.smallest_screen_width_dp > settings.smallest_screen_width_dp
            {
                return false;
            }
        }
        if self.screen_config2() != 0 {
            let sr = self.screen_layout2 & MASK_SCREENROUND;
            if sr != 0 && sr != settings.screen_layout2 & MASK_SCREENROUND {
                return false;
            }
            let hdr = self.color_mode & MASK_HDR;
            if hdr != 0 && hdr != settings.color_mode & MASK_HDR {
                return false;
            }
            let wcg = self.color_mode & MASK_WIDE_COLOR_GAMUT;
            if wcg != 0 && wcg != settings.color_mode & MASK_WIDE_COLOR_GAMUT {
                return false;
            }
        }
        if self.screen_size_dp() != 0 {
            if self.screen_width_dp != 0 && self.screen_width_dp > settings.screen_width_dp {
                return false;
            }
            if self.screen_height_dp != 0 && self.screen_height_dp > settings.screen_height_dp {
                return false;
            }
        }
        if self.screen_type() != 0 {
            if self.orientation != 0 && self.orientation != settings.orientation {
                return false;
            }
            // density always matches: the system can scale
            if self.touchscreen != 0 && self.touchscreen != settings.touchscreen {
                return false;
            }
        }
        if self.input() != 0 {
            let kh = self.input_flags & MASK_KEYSHIDDEN;
            let skh = settings.input_flags & MASK_KEYSHIDDEN;
            if kh != 0 && kh != skh && (kh != KEYSHIDDEN_NO || skh != KEYSHIDDEN_SOFT) {
                return false;
            }
            let nh = self.input_flags & MASK_NAVHIDDEN;
            if nh != 0 && nh != settings.input_flags & MASK_NAVHIDDEN {
                return false;
            }
            if self.keyboard != 0 && self.keyboard != settings.keyboard {
                return false;
            }
            if self.navigation != 0 && self.navigation != settings.navigation {
                return false;
            }
        }
        if self.screen_size() != 0 {
            if self.screen_width != 0 && self.screen_width > settings.screen_width {
                return false;
            }
            if self.screen_height != 0 && self.screen_height > settings.screen_height {
                return false;
            }
        }
        if self.sdk_version != 0 && self.sdk_version > settings.sdk_version {
            return false;
        }
        if self.minor_version != 0 {
            if self.sdk_version == 0 {
                return false;
            }
            if self.sdk_version == settings.sdk_version
                && self.minor_version > settings.minor_version
            {
                return false;
            }
        }
        true
    }

    /// `ResTable_config::isBetterThan(o, requested)`: among two configs that both
    /// match `requested`, is `self` the better one?
    pub fn is_better_than(&self, o: &Config, requested: &Config) -> bool {
        let q = requested;
        if self.imsi() != 0 || o.imsi() != 0 {
            if self.mcc != o.mcc && q.mcc != 0 {
                return self.mcc != 0;
            }
            if self.mnc != o.mnc && q.mnc != 0 {
                return self.mnc != 0;
            }
        }
        if q.locale() != 0
            && (self.locale() != 0 || o.locale() != 0)
            && self.is_locale_better_than(o, q)
        {
            return true;
        }
        if (self.grammatical_inflection != 0 || o.grammatical_inflection != 0)
            && self.grammatical_inflection != o.grammatical_inflection
            && q.grammatical_inflection != 0
        {
            return self.grammatical_inflection != 0;
        }
        if self.screen_layout != 0 || o.screen_layout != 0 {
            if (self.screen_layout ^ o.screen_layout) & MASK_LAYOUTDIR != 0
                && q.screen_layout & MASK_LAYOUTDIR != 0
            {
                return (self.screen_layout & MASK_LAYOUTDIR) > (o.screen_layout & MASK_LAYOUTDIR);
            }
        }
        if (self.smallest_screen_width_dp != 0 || o.smallest_screen_width_dp != 0)
            && self.smallest_screen_width_dp != o.smallest_screen_width_dp
        {
            return self.smallest_screen_width_dp > o.smallest_screen_width_dp;
        }
        if self.screen_size_dp() != 0 || o.screen_size_dp() != 0 {
            let (mut my, mut ot) = (0i32, 0i32);
            if q.screen_width_dp != 0 {
                my += q.screen_width_dp as i32 - self.screen_width_dp as i32;
                ot += q.screen_width_dp as i32 - o.screen_width_dp as i32;
            }
            if q.screen_height_dp != 0 {
                my += q.screen_height_dp as i32 - self.screen_height_dp as i32;
                ot += q.screen_height_dp as i32 - o.screen_height_dp as i32;
            }
            if my != ot {
                return my < ot;
            }
        }
        if self.screen_layout != 0 || o.screen_layout != 0 {
            if (self.screen_layout ^ o.screen_layout) & MASK_SCREENSIZE != 0
                && q.screen_layout & MASK_SCREENSIZE != 0
            {
                let my = (self.screen_layout & MASK_SCREENSIZE) as i32;
                let ot = (o.screen_layout & MASK_SCREENSIZE) as i32;
                let (mut fm, mut fo) = (my, ot);
                if (q.screen_layout & MASK_SCREENSIZE) >= SCREENSIZE_NORMAL {
                    if fm == 0 {
                        fm = SCREENSIZE_NORMAL as i32;
                    }
                    if fo == 0 {
                        fo = SCREENSIZE_NORMAL as i32;
                    }
                }
                if fm == fo {
                    return my != 0;
                }
                return fm > fo;
            }
            if (self.screen_layout ^ o.screen_layout) & MASK_SCREENLONG != 0
                && q.screen_layout & MASK_SCREENLONG != 0
            {
                return self.screen_layout & MASK_SCREENLONG != 0;
            }
        }
        if (self.screen_layout2 != 0 || o.screen_layout2 != 0)
            && (self.screen_layout2 ^ o.screen_layout2) & MASK_SCREENROUND != 0
            && q.screen_layout2 & MASK_SCREENROUND != 0
        {
            return self.screen_layout2 & MASK_SCREENROUND != 0;
        }
        if self.color_mode != 0 || o.color_mode != 0 {
            if (self.color_mode ^ o.color_mode) & MASK_WIDE_COLOR_GAMUT != 0
                && q.color_mode & MASK_WIDE_COLOR_GAMUT != 0
            {
                return self.color_mode & MASK_WIDE_COLOR_GAMUT != 0;
            }
            if (self.color_mode ^ o.color_mode) & MASK_HDR != 0 && q.color_mode & MASK_HDR != 0 {
                return self.color_mode & MASK_HDR != 0;
            }
        }
        if self.orientation != o.orientation && q.orientation != 0 {
            return self.orientation != 0;
        }
        if self.ui_mode != 0 || o.ui_mode != 0 {
            if (self.ui_mode ^ o.ui_mode) & MASK_UI_MODE_TYPE != 0
                && q.ui_mode & MASK_UI_MODE_TYPE != 0
            {
                return self.ui_mode & MASK_UI_MODE_TYPE != 0;
            }
            if (self.ui_mode ^ o.ui_mode) & MASK_UI_MODE_NIGHT != 0
                && q.ui_mode & MASK_UI_MODE_NIGHT != 0
            {
                return self.ui_mode & MASK_UI_MODE_NIGHT != 0;
            }
        }
        if self.screen_type() != 0 || o.screen_type() != 0 {
            if self.density != o.density {
                let this_d = if self.density != 0 {
                    self.density as i32
                } else {
                    DENSITY_MEDIUM as i32
                };
                let other_d = if o.density != 0 {
                    o.density as i32
                } else {
                    DENSITY_MEDIUM as i32
                };
                if this_d == DENSITY_ANY as i32 {
                    return true;
                } else if other_d == DENSITY_ANY as i32 {
                    return false;
                }
                let mut req = q.density as i32;
                if q.density == 0 || q.density == DENSITY_ANY {
                    req = DENSITY_MEDIUM as i32;
                }
                let (mut h, mut l) = (this_d, other_d);
                let mut im_bigger = true;
                if l > h {
                    std::mem::swap(&mut l, &mut h);
                    im_bigger = false;
                }
                if h == req {
                    return im_bigger;
                } else if l >= req {
                    return !im_bigger;
                } else {
                    return im_bigger;
                }
            }
            if self.touchscreen != o.touchscreen && q.touchscreen != 0 {
                return self.touchscreen != 0;
            }
        }
        if self.input() != 0 || o.input() != 0 {
            let kh = self.input_flags & MASK_KEYSHIDDEN;
            let okh = o.input_flags & MASK_KEYSHIDDEN;
            if kh != okh {
                let req = q.input_flags & MASK_KEYSHIDDEN;
                if req != 0 {
                    if kh == 0 {
                        return false;
                    }
                    if okh == 0 {
                        return true;
                    }
                    if req == kh {
                        return true;
                    }
                    if req == okh {
                        return false;
                    }
                }
            }
            let nh = self.input_flags & MASK_NAVHIDDEN;
            let onh = o.input_flags & MASK_NAVHIDDEN;
            if nh != onh {
                let req = q.input_flags & MASK_NAVHIDDEN;
                if req != 0 {
                    if nh == 0 {
                        return false;
                    }
                    if onh == 0 {
                        return true;
                    }
                }
            }
            if self.keyboard != o.keyboard && q.keyboard != 0 {
                return self.keyboard != 0;
            }
            if self.navigation != o.navigation && q.navigation != 0 {
                return self.navigation != 0;
            }
        }
        if self.screen_size() != 0 || o.screen_size() != 0 {
            let (mut my, mut ot) = (0i32, 0i32);
            if q.screen_width != 0 {
                my += q.screen_width as i32 - self.screen_width as i32;
                ot += q.screen_width as i32 - o.screen_width as i32;
            }
            if q.screen_height != 0 {
                my += q.screen_height as i32 - self.screen_height as i32;
                ot += q.screen_height as i32 - o.screen_height as i32;
            }
            if my != ot {
                return my < ot;
            }
        }
        if (self.version() != 0 || o.version() != 0) && q.version() != 0 {
            if self.sdk_version != o.sdk_version {
                return self.sdk_version > o.sdk_version;
            }
            if self.minor_version != o.minor_version {
                return self.minor_version > o.minor_version;
            }
        }
        false
    }

    fn is_locale_better_than(&self, o: &Config, q: &Config) -> bool {
        if q.locale() == 0 || (self.locale() == 0 && o.locale() == 0) {
            return false;
        }
        if !langs_equivalent(self.language, o.language) {
            // One has no language, the other a matching one. A no-language resource is
            // the right answer for US English and descendants of en-001 prefer it too.
            if q.language() == "en" {
                let qr = q.region();
                let us_like = |c: [u8; 2], l0: u8| {
                    let r = unpack(c, b'0');
                    let _ = l0;
                    r.is_empty()
                        || r == "US"
                        || r == "PR"
                        || r == "GU"
                        || r == "VI"
                        || r == "AS"
                        || r == "MP"
                        || r == "UM"
                };
                if qr == "US" || qr.is_empty() {
                    if self.language[0] != 0 {
                        return us_like(self.country, 0);
                    } else {
                        return !us_like(o.country, 0);
                    }
                }
            }
            return self.language[0] != 0;
        }
        // Equivalent languages: compare regions.
        let rank = |c: [u8; 2]| -> i32 {
            let r = unpack(c, b'0');
            if r == q.region() {
                3
            } else if r.is_empty() {
                2
            } else {
                1
            }
        };
        let (a, b) = (rank(self.country), rank(o.country));
        if a != b {
            return a > b;
        }
        let lm = self.locale_variant == q.locale_variant;
        let om = o.locale_variant == q.locale_variant;
        if lm != om {
            return lm;
        }
        let lm = self.locale_numbering_system == q.locale_numbering_system;
        let om = o.locale_numbering_system == q.locale_numbering_system;
        if lm != om {
            return lm;
        }
        self.language == q.language && o.language != q.language
    }

    /// aapt-style qualifier string ("en-rUS-night-xxhdpi-v26"), "" for the default.
    pub fn qualifiers(&self) -> String {
        let mut p: Vec<String> = Vec::new();
        if self.mcc != 0 {
            p.push(format!("mcc{}", self.mcc));
        }
        if self.mnc != 0 {
            p.push(format!("mnc{}", self.mnc));
        }
        if self.language[0] != 0 || self.country[0] != 0 {
            let lang = self.language();
            let reg = self.region();
            let scripted = (self.locale_script[0] != 0 && !self.locale_script_was_computed)
                || self.locale_variant[0] != 0
                || self.locale_numbering_system[0] != 0;
            if !scripted {
                let mut s = lang;
                if !reg.is_empty() {
                    s.push_str("-r");
                    s.push_str(&reg);
                }
                p.push(s);
            } else {
                let mut s = format!("b+{lang}");
                if self.locale_script[0] != 0 && !self.locale_script_was_computed {
                    s.push('+');
                    s.push_str(&self.script());
                }
                if !reg.is_empty() {
                    s.push('+');
                    s.push_str(&reg);
                }
                if self.locale_variant[0] != 0 {
                    s.push('+');
                    s.push_str(&self.variant());
                }
                p.push(s);
            }
        }
        match self.grammatical_inflection & 3 {
            1 => p.push("neuter".into()),
            2 => p.push("feminine".into()),
            3 => p.push("masculine".into()),
            _ => {}
        }
        match self.screen_layout & MASK_LAYOUTDIR {
            LAYOUTDIR_LTR => p.push("ldltr".into()),
            LAYOUTDIR_RTL => p.push("ldrtl".into()),
            _ => {}
        }
        if self.smallest_screen_width_dp != 0 {
            p.push(format!("sw{}dp", self.smallest_screen_width_dp));
        }
        if self.screen_width_dp != 0 {
            p.push(format!("w{}dp", self.screen_width_dp));
        }
        if self.screen_height_dp != 0 {
            p.push(format!("h{}dp", self.screen_height_dp));
        }
        match self.screen_layout & MASK_SCREENSIZE {
            1 => p.push("small".into()),
            2 => p.push("normal".into()),
            3 => p.push("large".into()),
            4 => p.push("xlarge".into()),
            _ => {}
        }
        match self.screen_layout & MASK_SCREENLONG {
            SCREENLONG_NO => p.push("notlong".into()),
            SCREENLONG_YES => p.push("long".into()),
            _ => {}
        }
        match self.screen_layout2 & MASK_SCREENROUND {
            1 => p.push("notround".into()),
            2 => p.push("round".into()),
            _ => {}
        }
        match self.color_mode & MASK_WIDE_COLOR_GAMUT {
            1 => p.push("nowidecg".into()),
            2 => p.push("widecg".into()),
            _ => {}
        }
        match self.color_mode & MASK_HDR {
            4 => p.push("lowdr".into()),
            8 => p.push("highdr".into()),
            _ => {}
        }
        match self.orientation {
            1 => p.push("port".into()),
            2 => p.push("land".into()),
            3 => p.push("square".into()),
            _ => {}
        }
        match self.ui_mode & MASK_UI_MODE_TYPE {
            2 => p.push("desk".into()),
            3 => p.push("car".into()),
            4 => p.push("television".into()),
            5 => p.push("appliance".into()),
            6 => p.push("watch".into()),
            7 => p.push("vrheadset".into()),
            _ => {}
        }
        match self.ui_mode & MASK_UI_MODE_NIGHT {
            UI_MODE_NIGHT_NO => p.push("notnight".into()),
            UI_MODE_NIGHT_YES => p.push("night".into()),
            _ => {}
        }
        match self.density {
            0 => {}
            DENSITY_LOW => p.push("ldpi".into()),
            DENSITY_MEDIUM => p.push("mdpi".into()),
            DENSITY_TV => p.push("tvdpi".into()),
            DENSITY_HIGH => p.push("hdpi".into()),
            DENSITY_XHIGH => p.push("xhdpi".into()),
            DENSITY_XXHIGH => p.push("xxhdpi".into()),
            DENSITY_XXXHIGH => p.push("xxxhdpi".into()),
            DENSITY_ANY => p.push("anydpi".into()),
            DENSITY_NONE => p.push("nodpi".into()),
            d => p.push(format!("{d}dpi")),
        }
        match self.touchscreen {
            1 => p.push("notouch".into()),
            2 => p.push("stylus".into()),
            3 => p.push("finger".into()),
            _ => {}
        }
        match self.input_flags & MASK_KEYSHIDDEN {
            KEYSHIDDEN_NO => p.push("keysexposed".into()),
            KEYSHIDDEN_YES => p.push("keyshidden".into()),
            KEYSHIDDEN_SOFT => p.push("keyssoft".into()),
            _ => {}
        }
        match self.keyboard {
            1 => p.push("nokeys".into()),
            2 => p.push("qwerty".into()),
            3 => p.push("12key".into()),
            _ => {}
        }
        match self.input_flags & MASK_NAVHIDDEN {
            4 => p.push("navexposed".into()),
            8 => p.push("navhidden".into()),
            _ => {}
        }
        match self.navigation {
            1 => p.push("nonav".into()),
            2 => p.push("dpad".into()),
            3 => p.push("trackball".into()),
            4 => p.push("wheel".into()),
            _ => {}
        }
        if self.screen_width != 0 || self.screen_height != 0 {
            p.push(format!("{}x{}", self.screen_width, self.screen_height));
        }
        if self.sdk_version != 0 || self.minor_version != 0 {
            let mut s = format!("v{}", self.sdk_version);
            if self.minor_version != 0 {
                s.push_str(&format!(".{}", self.minor_version));
            }
            p.push(s);
        }
        p.join("-")
    }
}

impl std::fmt::Display for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let q = self.qualifiers();
        f.write_str(if q.is_empty() { "(default)" } else { &q })
    }
}

fn langs_equivalent(a: [u8; 2], b: [u8; 2]) -> bool {
    if a == b {
        return true;
    }
    // tl / fil are the same language ("fil" is packed in three letters).
    let (la, lb) = (unpack(a, b'a'), unpack(b, b'a'));
    matches!(
        (la.as_str(), lb.as_str()),
        ("tl", "fil") | ("fil", "tl") | ("iw", "he") | ("he", "iw") | ("in", "id") | ("id", "in")
    )
}

/// Likely script of a language/region (a small subset of ICU's likely subtags).
pub fn compute_script(lang: &str, region: &str) -> Option<&'static str> {
    Some(match lang {
        "zh" => match region {
            "TW" | "HK" | "MO" => "Hant",
            _ => "Hans",
        },
        "sr" => "Cyrl",
        "pa" => {
            if region == "PK" {
                "Arab"
            } else {
                "Guru"
            }
        }
        "uz" => {
            if region == "AF" {
                "Arab"
            } else {
                "Latn"
            }
        }
        "ar" | "fa" | "ur" | "ps" | "ckb" | "sd" | "ug" => "Arab",
        "he" | "iw" | "yi" => "Hebr",
        "ru" | "uk" | "bg" | "be" | "mk" | "kk" | "ky" | "tg" | "mn" => "Cyrl",
        "el" => "Grek",
        "hi" | "mr" | "ne" | "sa" => "Deva",
        "bn" | "as" => "Beng",
        "ta" => "Taml",
        "te" => "Telu",
        "kn" => "Knda",
        "ml" => "Mlym",
        "gu" => "Gujr",
        "or" => "Orya",
        "th" => "Thai",
        "ja" => "Jpan",
        "ko" => "Kore",
        "ka" => "Geor",
        "hy" => "Armn",
        "my" => "Mymr",
        "km" => "Khmr",
        "lo" => "Laoo",
        "si" => "Sinh",
        "am" => "Ethi",
        "bo" => "Tibt",
        "en" | "es" | "fr" | "de" | "it" | "pt" | "nl" | "sv" | "da" | "nb" | "no" | "nn"
        | "fi" | "pl" | "cs" | "sk" | "sl" | "hr" | "bs" | "hu" | "ro" | "tr" | "id" | "in"
        | "ms" | "vi" | "ca" | "eu" | "gl" | "et" | "lv" | "lt" | "is" | "sq" | "af" | "sw"
        | "fil" | "tl" | "az" | "cy" | "ga" | "mt" | "lb" | "zu" | "xh" | "eo" | "la" => "Latn",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(f: impl FnOnce(&mut Config)) -> Config {
        let mut c = Config::default();
        f(&mut c);
        c
    }

    #[test]
    fn density_selection() {
        let req = Config::phone(480, 36);
        let c = |d| cfg(|c| c.density = d);
        // xxhdpi exact
        assert!(c(480).is_better_than(&c(320), &req));
        // prefer scaling down: xxxhdpi over xhdpi when 480 requested and none exact
        assert!(c(640).is_better_than(&c(320), &req));
        assert!(!c(320).is_better_than(&c(640), &req));
        // anydpi wins over everything
        assert!(c(DENSITY_ANY).is_better_than(&c(480), &req));
        // default (0 = mdpi) loses to hdpi when xxhdpi is requested
        assert!(c(240).is_better_than(&c(0), &req));
    }

    #[test]
    fn sdk_and_night() {
        let req = Config::phone(480, 33).with_night(false);
        assert!(cfg(|c| c.sdk_version = 26).matches(&req));
        assert!(!cfg(|c| c.sdk_version = 34).matches(&req));
        assert!(cfg(|c| c.sdk_version = 26).is_better_than(&cfg(|c| c.sdk_version = 21), &req));
        assert!(!cfg(|c| c.ui_mode = UI_MODE_NIGHT_YES).matches(&req));
        assert!(cfg(|c| c.ui_mode = UI_MODE_NIGHT_NO).matches(&req));
    }

    #[test]
    fn locale() {
        let req = Config::phone(160, 33).with_locale("en-US");
        let l = |t: &str| Config::default().with_locale(t);
        let mut fr = l("fr");
        fr.locale_script_was_computed = false;
        assert!(!fr.matches(&req));
        assert!(l("en").matches(&req));
        let mut pt = Config::default();
        pt.language = pack("pt", b'a');
        pt.country = pack("BR", b'0');
        assert!(!pt.matches(&req));
        let mut en = Config::default();
        en.language = pack("en", b'a');
        let mut engb = en.clone();
        engb.country = pack("GB", b'0');
        assert!(en.matches(&req));
        // en-GB resource still matches an en-US request on script, but loses to plain en
        assert!(en.is_better_than(&engb, &req));
        assert_eq!(engb.qualifiers(), "en-rGB");
        let fil = pack("fil", b'a');
        assert_eq!(unpack(fil, b'a'), "fil");
        assert_eq!(unpack(pack("419", b'0'), b'0'), "419");
    }

    #[test]
    fn locale_fallbacks() {
        let res = |l: &str, c: &str| {
            let mut x = Config::default();
            if !l.is_empty() {
                x.language = pack(l, b'a');
            }
            if !c.is_empty() {
                x.country = pack(c, b'0');
            }
            x
        };
        let dflt = Config::default();
        let (_en, en_gb, fr, fr_ca, fr_fr) = (
            res("en", ""),
            res("en", "GB"),
            res("fr", ""),
            res("fr", "CA"),
            res("fr", "FR"),
        );
        let us = Config::phone(160, 33).with_locale("en-US");
        // US English prefers the unqualified resources over en-GB
        assert!(dflt.is_better_than(&en_gb, &us));
        assert!(!en_gb.is_better_than(&dflt, &us));
        // French: exact region, then language only, then other regions
        let fr_req = Config::phone(160, 33).with_locale("fr-FR");
        assert!(fr_fr.is_better_than(&fr, &fr_req));
        assert!(fr.is_better_than(&fr_ca, &fr_req));
        assert!(
            fr_ca.matches(&fr_req),
            "same script: another region still matches"
        );
        assert!(fr.is_better_than(&dflt, &fr_req));
        // zh-Hant never satisfies zh-Hans
        let hans = Config::phone(160, 33).with_locale("zh-CN");
        let mut hant = Config::default().with_locale("zh-TW");
        hant.locale_script_was_computed = false;
        assert!(!hant.matches(&hans));
        let mut zh = Config::default();
        zh.language = pack("zh", b'a');
        assert!(zh.matches(&hans));
        assert!(!zh.matches(&Config::phone(160, 33).with_locale("zh-TW")));
        // an explicit script wins
        assert_eq!(Config::default().with_locale("zh-Hant-TW").script(), "Hant");
        assert_eq!(
            Config::default().with_locale("sr-Latn").locale_tag(),
            "sr-Latn"
        );
        assert_eq!(Config::default().with_locale("pt-BR").locale_tag(), "pt-BR");
    }

    #[test]
    fn parse_sizes() {
        let mut b = vec![0u8; 28];
        b[0] = 28;
        b[14] = 0xe0;
        b[15] = 0x01; // density 480
        b[24] = 26; // sdk
        let (c, n) = Config::parse(&b, Error::Arsc).unwrap();
        assert_eq!(n, 28);
        assert_eq!(c.density, 480);
        assert_eq!(c.sdk_version, 26);
        assert_eq!(c.qualifiers(), "xxhdpi-v26");
        assert!(Config::parse(&b[..20], Error::Arsc).is_err());
        let mut b2 = b.clone();
        b2[0] = 12;
        assert!(Config::parse(&b2, Error::Arsc).is_err());
    }
}
