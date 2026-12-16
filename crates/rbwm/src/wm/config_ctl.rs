//! Display and per-window configuration (`DisplayContent.computeScreenConfiguration`,
//! `TaskFragment.computeConfigResourceOverrides`, `ConfigurationContainer` merge).

use super::*;
use crate::config::*;
use crate::consts::*;
use crate::geom::Rect;

impl WindowManager {
    /// The display's configuration (what the process-global configuration is for apps on it).
    pub(crate) fn display_config(&self, d: DisplayId) -> Config {
        let Some(info) = self.dm.display_info(d) else { return Config::default() };
        let (dw, dh) = (info.logical_width, info.logical_height);
        let dpi = info.logical_density_dpi;
        let wdp = px_to_dp(dw, dpi);
        let hdp = px_to_dp(dh, dpi);
        let mut layout = compute_screen_layout(reset_screen_layout(0), wdp, hdp);
        layout |= cfg::SCREENLAYOUT_LAYOUTDIR_LTR;
        layout |= if info.flags & disp::FLAG_ROUND != 0 { cfg::SCREENLAYOUT_ROUND_YES } else { cfg::SCREENLAYOUT_ROUND_NO };
        let bounds = Rect::new(0, 0, dw, dh);
        Config {
            screen_width_dp: wdp,
            screen_height_dp: hdp,
            smallest_screen_width_dp: px_to_dp(info.smallest_nominal_app_width, dpi),
            density_dpi: dpi,
            orientation: if wdp <= hdp { cfg::ORIENTATION_PORTRAIT } else { cfg::ORIENTATION_LANDSCAPE },
            screen_layout: layout,
            ui_mode: cfg::UI_MODE_TYPE_NORMAL | if self.settings.night_mode { cfg::UI_MODE_NIGHT_YES } else { cfg::UI_MODE_NIGHT_NO },
            font_scale: self.settings.font_scale,
            locales: self.settings.locales.clone(),
            window: WindowConfig {
                bounds,
                app_bounds: bounds,
                max_bounds: bounds,
                windowing_mode: wmode::WINDOWING_MODE_FULLSCREEN,
                activity_type: wmode::ACTIVITY_TYPE_UNDEFINED,
                rotation: info.rotation,
                display_rotation: info.rotation,
            },
        }
    }

    /// Bounds minus the decor insets (cutout, status, navigation) on the display edges the
    /// bounds touch: legacy (`targetSdk < 35`) configuration.
    fn legacy_stable_bounds(&self, d: DisplayId, bounds: Rect) -> Rect {
        let Some(dc) = self.displays.get(&d) else { return bounds };
        let df = dc.raw.display_frame;
        let i = dc.raw.calculate_insets(&df, Some(&df), itype::DISPLAY_CUTOUT | itype::STATUS_BARS | itype::NAVIGATION_BARS, true);
        let mut r = bounds;
        if r.left == df.left {
            r.left += i.left;
        }
        if r.top == df.top {
            r.top += i.top;
        }
        if r.right == df.right {
            r.right -= i.right;
        }
        if r.bottom == df.bottom {
            r.bottom -= i.bottom;
        }
        r
    }

    /// The configuration override of a window: its activity's task resolved against the display.
    pub(crate) fn override_config(&self, w: &Window, global: &Config) -> Config {
        let activity = self.tokens.get(&w.token).and_then(|t| t.activity.as_ref());
        let task = activity.and_then(|a| self.tasks.get(&a.task));
        let (Some(a), Some(t)) = (activity, task) else {
            // No task: the override only carries the (undefined) window configuration.
            return Config { density_dpi: 0, ui_mode: 0, font_scale: 0.0, locales: vec![], window: global.window.clone(), ..Config::default_undefined() };
        };
        let bounds = if t.info.bounds.is_empty() { global.window.bounds } else { t.info.bounds };
        let floating = wmode::is_floating(t.info.windowing_mode);
        let dpi = global.density_dpi;
        let app_bounds = if a.legacy_config_insets && !floating { self.legacy_stable_bounds(w.display, bounds) } else { bounds };
        let mut wdp = px_to_dp(app_bounds.width(), dpi);
        let mut hdp = px_to_dp(app_bounds.height(), dpi);
        if global.window.bounds.contains_rect(&bounds) {
            wdp = wdp.min(global.screen_width_dp);
            hdp = hdp.min(global.screen_height_dp);
        }
        let smallest = if floating { px_to_dp(bounds.width().min(bounds.height()), dpi) } else { 0 };
        let layout = compute_screen_layout(global.screen_layout, wdp, hdp);
        Config {
            screen_width_dp: wdp,
            screen_height_dp: hdp,
            smallest_screen_width_dp: smallest,
            density_dpi: 0,
            orientation: if wdp <= hdp { cfg::ORIENTATION_PORTRAIT } else { cfg::ORIENTATION_LANDSCAPE },
            screen_layout: layout,
            ui_mode: 0,
            font_scale: 0.0,
            locales: vec![],
            window: WindowConfig {
                bounds,
                app_bounds,
                max_bounds: global.window.max_bounds,
                windowing_mode: t.info.windowing_mode,
                activity_type: t.info.activity_type,
                rotation: global.window.rotation,
                display_rotation: global.window.display_rotation,
            },
        }
    }

    /// Merged configuration for a window (`getProcessGlobalConfiguration` + override).
    pub(crate) fn window_config(&self, w: &Window) -> MergedConfig {
        let global = self.display_config(w.display);
        let ov = self.override_config(w, &global);
        let merged = global.updated_from(&ov);
        MergedConfig { global, override_: ov, merged }
    }
}

impl Config {
    /// A configuration with every field "undefined" (used for overrides).
    pub fn default_undefined() -> Config {
        Config {
            screen_width_dp: 0,
            screen_height_dp: 0,
            smallest_screen_width_dp: 0,
            density_dpi: 0,
            orientation: cfg::ORIENTATION_UNDEFINED,
            screen_layout: 0,
            ui_mode: 0,
            font_scale: 0.0,
            locales: vec![],
            window: WindowConfig::default(),
        }
    }
}
