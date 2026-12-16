//! `android.content.res.Configuration` / `MergedConfiguration` subset a window needs.

use crate::consts::*;
use crate::geom::Rect;

/// Window-level part of a `Configuration` (`WindowConfiguration`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct WindowConfig {
    pub bounds: Rect,
    pub app_bounds: Rect,
    pub max_bounds: Rect,
    pub windowing_mode: i32,
    pub activity_type: i32,
    /// Rotation of the window container (`getRotation`), `ROTATION_UNDEFINED` if unset.
    pub rotation: i32,
    /// Rotation of the display (`getDisplayRotation`).
    pub display_rotation: i32,
}

/// Subset of `android.content.res.Configuration` that Rubisco computes.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub smallest_screen_width_dp: i32,
    pub density_dpi: i32,
    pub orientation: i32,
    pub screen_layout: i32,
    pub ui_mode: i32,
    pub font_scale: f32,
    /// BCP-47 tags, highest priority first (`LocaleList`).
    pub locales: Vec<String>,
    pub window: WindowConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            screen_width_dp: 0,
            screen_height_dp: 0,
            smallest_screen_width_dp: 0,
            density_dpi: cfg::DENSITY_DPI_DEFAULT,
            orientation: cfg::ORIENTATION_UNDEFINED,
            screen_layout: 0,
            ui_mode: cfg::UI_MODE_TYPE_NORMAL,
            font_scale: 1.0,
            locales: vec!["en-US".to_string()],
            window: WindowConfig { rotation: wmode::ROTATION_UNDEFINED, ..Default::default() },
        }
    }
}

/// `android.util.MergedConfiguration`: the global (process/display) configuration plus the
/// window's override. The client applies `merged = global.updateFrom(override)`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MergedConfig {
    pub global: Config,
    pub override_: Config,
    /// `global` with `override_` applied (what `getMergedConfiguration()` returns).
    pub merged: Config,
}

/// `Configuration.resetScreenLayout`.
pub fn reset_screen_layout(cur: i32) -> i32 {
    (cur & !(cfg::SCREENLAYOUT_LONG_MASK | cfg::SCREENLAYOUT_SIZE_MASK | cfg::SCREENLAYOUT_COMPAT_NEEDED))
        | (cfg::SCREENLAYOUT_LONG_YES | cfg::SCREENLAYOUT_SIZE_XLARGE)
}

/// `Configuration.reduceScreenLayout`.
pub fn reduce_screen_layout(mut cur: i32, long_dp: i32, short_dp: i32) -> i32 {
    let (size, long, compat);
    if long_dp < 470 {
        size = cfg::SCREENLAYOUT_SIZE_SMALL;
        long = false;
        compat = false;
    } else {
        size = if long_dp >= 960 && short_dp >= 720 {
            cfg::SCREENLAYOUT_SIZE_XLARGE
        } else if long_dp >= 640 && short_dp >= 480 {
            cfg::SCREENLAYOUT_SIZE_LARGE
        } else {
            cfg::SCREENLAYOUT_SIZE_NORMAL
        };
        compat = short_dp > 321 || long_dp > 570;
        long = (long_dp * 3) / 5 >= short_dp - 1;
    }
    if !long {
        cur = (cur & !cfg::SCREENLAYOUT_LONG_MASK) | cfg::SCREENLAYOUT_LONG_NO;
    }
    if compat {
        cur |= cfg::SCREENLAYOUT_COMPAT_NEEDED;
    }
    let cur_size = cur & cfg::SCREENLAYOUT_SIZE_MASK;
    if size < cur_size {
        cur = (cur & !cfg::SCREENLAYOUT_SIZE_MASK) | size;
    }
    cur
}

/// `WindowContainer.computeScreenLayout`.
pub fn compute_screen_layout(source: i32, w_dp: i32, h_dp: i32) -> i32 {
    let source = source & (cfg::SCREENLAYOUT_LONG_MASK | cfg::SCREENLAYOUT_SIZE_MASK);
    reduce_screen_layout(source, w_dp.max(h_dp), w_dp.min(h_dp))
}

/// Pixels to dp as `DisplayContent`/`TaskFragment` do: `(int)(px / density + 0.5)`, with
/// `density = densityDpi / 160`.
pub fn px_to_dp(px: i32, density_dpi: i32) -> i32 {
    let density = density_dpi as f32 * (1.0 / cfg::DENSITY_DPI_DEFAULT as f32);
    (px as f32 / density + 0.5) as i32
}

impl Config {
    /// `Configuration.updateFrom(delta)` restricted to our fields: fields that are "undefined"
    /// (zero / empty) in `delta` keep their value from `self`.
    pub fn updated_from(&self, d: &Config) -> Config {
        let mut o = self.clone();
        if d.screen_width_dp != 0 {
            o.screen_width_dp = d.screen_width_dp;
        }
        if d.screen_height_dp != 0 {
            o.screen_height_dp = d.screen_height_dp;
        }
        if d.smallest_screen_width_dp != 0 {
            o.smallest_screen_width_dp = d.smallest_screen_width_dp;
        }
        if d.density_dpi != 0 {
            o.density_dpi = d.density_dpi;
        }
        if d.orientation != cfg::ORIENTATION_UNDEFINED {
            o.orientation = d.orientation;
        }
        if d.screen_layout != 0 {
            o.screen_layout = d.screen_layout;
        }
        o.ui_mode = if d.ui_mode != 0 { d.ui_mode } else { o.ui_mode };
        if d.font_scale != 0.0 {
            o.font_scale = d.font_scale;
        }
        if !d.locales.is_empty() {
            o.locales = d.locales.clone();
        }
        o.window = d.window.clone();
        o
    }
}
