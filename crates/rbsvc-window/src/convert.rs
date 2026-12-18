//! rbwm's plain types <-> the wire types of `rbabi-window` / `rbabi-app`.
//!
//! Everything here is a pure function (no registry, no locks): the executor and the services
//! call them while building replies and `IWindow` callbacks.

use rbabi_app::{Configuration, LocaleList, WindowConfiguration};
use rbabi_base::Rect as WRect;
use rbabi_window::display as wd;
use rbabi_window::geometry::Insets as WInsets;
use rbabi_window::insets as wi;
use rbabi_window::layout_params as wl;
use rbabi_window::relayout::{ClientWindowFrames as WFrames, MergedConfiguration, WindowRelayoutResult};
use rbabi_window::surface::SurfaceControl;
use rbbinder::{Parcel, Parcelable};
use rbwm::consts::wtype;
use rbwm::insets::{CutoutSide, DisplayCutout, InsetsControl, LeashId, RoundedCorners, SideHint};
use rbwm::layout::ClientWindowFrames;
use rbwm::{Config, DisplayInfo, Insets, InsetsState, MergedConfig, Rect, RelayoutData};

use crate::binder_id::token_id;

// ---- geometry ------------------------------------------------------------------------------

pub fn rect(r: &Rect) -> WRect {
    WRect::new(r.left, r.top, r.right, r.bottom)
}

pub fn rect_back(r: &WRect) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

pub fn insets(i: &Insets) -> WInsets {
    WInsets::new(i.left, i.top, i.right, i.bottom)
}

// ---- configuration -------------------------------------------------------------------------

/// The `Configuration` fields a phone has no opinion about in rbwm (touchscreen, keyboard,
/// navigation, colour mode): `DisplayContent.computeScreenConfiguration` / `Configuration` of a
/// plain touchscreen device with no hardware keyboard (the same constants as
/// `rbabi_app::Configuration::for_display`).
fn device_base() -> Configuration {
    let mut c = Configuration::default();
    c.touchscreen = rbabi_app::TOUCHSCREEN_FINGER;
    c.keyboard = rbabi_app::KEYBOARD_NOKEYS;
    c.keyboard_hidden = rbabi_app::KEYBOARDHIDDEN_NO;
    c.hard_keyboard_hidden = rbabi_app::HARDKEYBOARDHIDDEN_NO;
    c.navigation = rbabi_app::NAVIGATION_NONAV;
    c.navigation_hidden = rbabi_app::NAVIGATIONHIDDEN_NO;
    c.color_mode = rbabi_app::COLOR_MODE_HDR_NO | rbabi_app::COLOR_MODE_WIDE_COLOR_GAMUT_NO;
    c
}

/// `Configuration.unset()`: every field undefined and `fontScale = 0` (what a window
/// container's override configuration starts from).
fn unset_base() -> Configuration {
    let mut c = Configuration::default();
    c.font_scale = 0.0;
    c
}

fn apply(c: &Config, w: &mut Configuration) {
    w.font_scale = c.font_scale;
    w.locale_list = LocaleList::from_tags(&c.locales.join(","));
    w.orientation = c.orientation;
    w.screen_layout = c.screen_layout;
    w.ui_mode = c.ui_mode;
    w.screen_width_dp = c.screen_width_dp;
    w.screen_height_dp = c.screen_height_dp;
    w.smallest_screen_width_dp = c.smallest_screen_width_dp;
    w.density_dpi = c.density_dpi;
    // `mCompatibleScreenScale` is 1 (frames are never scaled): the compat sizes equal the real ones.
    w.compat_screen_width_dp = c.screen_width_dp;
    w.compat_screen_height_dp = c.screen_height_dp;
    w.compat_smallest_screen_width_dp = c.smallest_screen_width_dp;
    let wc = &c.window;
    let any_bounds = !wc.bounds.is_empty() || !wc.app_bounds.is_empty();
    w.window_configuration = WindowConfiguration {
        bounds: rect(&wc.bounds),
        app_bounds: if any_bounds { Some(rect(&wc.app_bounds)) } else { None },
        max_bounds: rect(&wc.max_bounds),
        windowing_mode: wc.windowing_mode,
        activity_type: wc.activity_type,
        always_on_top: rbabi_app::ALWAYS_ON_TOP_UNDEFINED,
        rotation: wc.rotation,
        display_rotation: wc.display_rotation,
    };
}

/// A complete (global or merged) configuration.
pub fn configuration_full(c: &Config) -> Configuration {
    let mut w = device_base();
    apply(c, &mut w);
    w
}

/// A window container's override: fields rbwm left undefined stay undefined on the wire.
pub fn configuration_override(c: &Config) -> Configuration {
    let mut w = unset_base();
    apply(c, &mut w);
    if c.locales.is_empty() {
        w.locale_list = LocaleList::empty();
    }
    w
}

/// `Configuration.writeToParcel` bytes.
pub fn configuration_bytes(c: &Configuration) -> Vec<u8> {
    let mut p = Parcel::new();
    c.write_to_parcel(&mut p);
    p.data().to_vec()
}

/// The `MergedConfiguration` of a window (`WindowRelayoutResult.mergedConfiguration`): the display's global configuration, the
/// window container's override (a delta: only the fields the container overrides) and the merge of both, as real `Configuration`s.
pub fn merged_config(m: &MergedConfig) -> MergedConfiguration<Configuration> {
    let global = configuration_full(&m.global);
    let override_ = configuration_override(&m.override_);
    // The merge is the CLIENT's (`MergedConfiguration.setConfiguration`: `Configuration.updateFrom`), not a conversion of rbwm's own
    // `merged`: ViewRootImpl compares the merged configuration of a relayout reply with the one it rebuilt from (global, override) after
    // the previous reply, and re-applies the configuration (which forces another relayout and a redraw) whenever they differ.
    let merged = Configuration::merged_with(&global, &override_);
    MergedConfiguration { global, override_, merged }
}

/// `new MergedConfiguration()`: three default `Configuration`s (what `addToDisplay*` returns).
pub fn merged_config_default() -> MergedConfiguration<Configuration> {
    let c = Configuration::default();
    MergedConfiguration { global: c.clone(), override_: c.clone(), merged: c }
}

/// The `Configuration` of one full display configuration (`WindowContextInfo.configuration`).
pub fn config_of(c: &Config) -> Configuration {
    configuration_full(c)
}

// ---- frames and insets ---------------------------------------------------------------------

pub fn frames(f: &ClientWindowFrames) -> WFrames {
    WFrames {
        frame: rect(&f.frame),
        display_frame: rect(&f.display_frame),
        parent_frame: rect(&f.parent_frame),
        attached_frame: f.attached_frame.as_ref().map(rect),
        is_parent_frame_clipped_by_display_cutout: f.is_parent_frame_clipped_by_display_cutout,
        // Never zero: ViewRootImpl divides by it.
        compat_scale: if f.compat_scale > 0.0 { f.compat_scale } else { 1.0 },
        seq: f.seq,
    }
}

fn side_hint(s: SideHint) -> i32 {
    match s {
        SideHint::None => 0,
        SideHint::Left => 1,
        SideHint::Top => 2,
        SideHint::Right => 3,
        SideHint::Bottom => 4,
        SideHint::Unknown => 5,
    }
}

fn source(s: &rbwm::InsetsSource) -> wi::InsetsSource {
    wi::InsetsSource {
        id: s.id,
        type_: s.type_ as i32,
        frame: rect(&s.frame),
        visible_frame: s.visible_frame.as_ref().map(rect),
        visible: s.visible,
        flags: s.flags as i32,
        side_hint: side_hint(s.side_hint),
        bounding_rects: s.bounding_rects.as_ref().map(|v| v.iter().map(|r| Some(rect(r))).collect()),
        attached_insets: s.attached_insets.as_ref().map(insets),
    }
}

/// `DisplayCutout.ParcelableWrapper` of a cutout on a `w` x `h` display (bounds order of
/// `DisplayCutout.BOUNDS_POSITION_*`: left, top, right, bottom).
pub fn cutout(c: &DisplayCutout, w: i32, h: i32) -> wi::CutoutParcel {
    if c.is_empty() {
        return wi::CutoutParcel::NoCutout;
    }
    let mut bounds = [WRect::default(); 4];
    for (side, r) in &c.bounds {
        let i = match side {
            CutoutSide::Left => 0,
            CutoutSide::Top => 1,
            CutoutSide::Right => 2,
            CutoutSide::Bottom => 3,
        };
        bounds[i] = rect(r);
    }
    wi::CutoutParcel::Cutout(wi::DisplayCutout {
        safe_insets: WRect::new(c.safe_insets.left, c.safe_insets.top, c.safe_insets.right, c.safe_insets.bottom),
        bounds,
        waterfall_insets: insets(&c.waterfall_insets),
        path_info: wi::CutoutPathParserInfo {
            display_width: w,
            display_height: h,
            physical_display_width: w,
            physical_display_height: h,
            density: 0.0,
            cutout_spec: None,
            rotation: 0,
            scale: 1.0,
            physical_pixel_display_size_ratio: 1.0,
        },
        side_overrides: None,
    })
}

/// `DisplayShape` of a display: the natural-orientation outline at the display's rotation.
pub fn display_shape(s: &rbwm::insets::ShapeInfo) -> wi::DisplayShape {
    wi::DisplayShape {
        spec: s.spec.clone(),
        display_width: s.width,
        display_height: s.height,
        physical_pixel_display_size_ratio: 1.0,
        rotation: s.rotation,
        offset_x: 0,
        offset_y: 0,
        scale: 1.0,
    }
}

pub fn rounded_corners(r: &RoundedCorners) -> wi::RoundedCorners {
    let mut out = wi::RoundedCorners::NONE;
    for (i, c) in r.corners.iter().enumerate() {
        out.corners[i] = if c.radius > 0 {
            wi::RoundedCorner { position: i as i32, radius: c.radius, center: rbabi_base::Point { x: c.cx, y: c.cy } }
        } else {
            wi::RoundedCorner::none(i as i32)
        };
    }
    out
}

/// `InsetsState` (sources ascending by id, as the `SparseArray` writes them).
pub fn insets_state(s: &InsetsState) -> wi::InsetsState {
    let mut out = wi::InsetsState::default();
    out.display_frame = rect(&s.display_frame);
    out.display_cutout = cutout(&s.display_cutout, s.display_frame.width(), s.display_frame.height());
    out.rounded_corners = Some(rounded_corners(&s.rounded_corners));
    out.rounded_corner_frame = rect(&s.rounded_corner_frame);
    if let Some(shape) = &s.display_shape {
        out.display_shape = Some(display_shape(shape));
    }
    out.seq = s.seq;
    out.sources = s.sources.values().map(source).collect();
    out
}

/// `InsetsSourceControl.Array` of a window's active controls. `leash_of` resolves the leash
/// handles rbwm refers to (the executor creates them). An empty list is the default array
/// (null controls); `seq` is a per-window counter that must increase between reports.
pub fn controls_array(
    controls: &[InsetsControl],
    seq: i32,
    leash_of: &dyn Fn(LeashId) -> Option<SurfaceControl>,
) -> wi::InsetsSourceControlArray {
    if controls.is_empty() {
        return wi::InsetsSourceControlArray { controls: None, seq };
    }
    let v = controls
        .iter()
        .map(|c| {
            Some(wi::InsetsSourceControl {
                id: c.id,
                type_: c.type_ as i32,
                leash: c.leash.and_then(leash_of),
                initially_visible: c.initially_visible,
                surface_position: rbabi_base::Point { x: c.surface_position.x, y: c.surface_position.y },
                insets_hint: insets(&c.insets_hint),
                skip_animation_once: false,
                ime_stats_token: None,
            })
        })
        .collect();
    wi::InsetsSourceControlArray { controls: Some(v), seq }
}

/// `WindowRelayoutResult` of a relayout (everything filled).
pub fn relayout_result(
    d: &RelayoutData,
    controls: wi::InsetsSourceControlArray,
) -> WindowRelayoutResult<Configuration> {
    WindowRelayoutResult {
        frames: frames(&d.frames),
        merged_configuration: merged_config(&d.config),
        insets_state: insets_state(&d.insets),
        active_controls: Some(controls),
        sync_seq_id: d.sync_seq_id,
        activity_window_info: None,
    }
}

/// `WindowRelayoutResult` of `addToDisplay*` (`WindowManagerService.addWindow`, :2050..2075):
/// insets state, active controls, `attachedFrame`, `compatScale`, `syncSeqId`; frames and
/// configuration stay at their defaults.
pub fn add_result(d: &RelayoutData, controls: wi::InsetsSourceControlArray) -> WindowRelayoutResult<Configuration> {
    let mut f = WFrames::default();
    f.attached_frame = d.frames.attached_frame.as_ref().map(rect);
    f.compat_scale = if d.frames.compat_scale > 0.0 { d.frames.compat_scale } else { 1.0 };
    WindowRelayoutResult {
        frames: f,
        merged_configuration: merged_config_default(),
        insets_state: insets_state(&d.insets),
        active_controls: Some(controls),
        sync_seq_id: d.sync_seq_id,
        activity_window_info: None,
    }
}

// ---- LayoutParams --------------------------------------------------------------------------

/// The wire `LayoutParams` as the window manager sees it. `token` is the binder identity of
/// `attrs.token` (or, failing that, of the window-context token).
pub fn layout_params(p: &wl::LayoutParams) -> rbwm::LayoutParams {
    let provided = p.provided_insets.as_ref().map(|v| {
        v.iter()
            .flatten()
            .map(|f| rbwm::InsetsFrameProvider {
                id: f.id,
                type_: wi::insets_source_type(f.id) as u32,
                index: wi::insets_source_index(f.id),
            })
            .collect::<Vec<_>>()
    });
    rbwm::LayoutParams {
        type_: p.type_,
        flags: p.flags,
        private_flags: p.private_flags,
        soft_input_mode: p.soft_input_mode,
        gravity: p.gravity,
        x: p.x,
        y: p.y,
        width: p.width,
        height: p.height,
        horizontal_margin: p.horizontal_margin,
        vertical_margin: p.vertical_margin,
        alpha: p.alpha,
        format: p.format,
        token: p.token.as_ref().or(p.window_context_token.as_ref()).map(token_id),
        package_name: p.package_name.clone().unwrap_or_default(),
        title: p.title.0.clone().unwrap_or_default(),
        layout_in_display_cutout_mode: p.layout_in_display_cutout_mode,
        fit_insets_types: p.fit_insets_types as u32,
        fit_insets_sides: p.fit_insets_sides as u32,
        fit_insets_ignoring_visibility: p.fit_insets_ignoring_visibility,
        provided_insets: provided,
        surface_insets: Rect::new(p.surface_insets[0], p.surface_insets[1], p.surface_insets[2], p.surface_insets[3]),
        input_features: p.input_features,
        screen_orientation: p.screen_orientation,
        system_ui_visibility: p.system_ui_visibility | p.subtree_system_ui_visibility,
        insets_behavior: p.insets_behavior,
        insets_appearance: p.insets_appearance,
        hide_timeout_ms: p.hide_timeout_milliseconds,
        receive_insets_ignoring_z_order: p.receive_insets_ignoring_z_order,
    }
}

/// Is it a system window type the framework hides behind permissions? (used for the layer
/// metadata only, kept here so the table of types lives with the other conversions)
pub fn is_system_type(t: i32) -> bool {
    (wtype::FIRST_SYSTEM_WINDOW..=wtype::LAST_SYSTEM_WINDOW).contains(&t)
}

// ---- display -------------------------------------------------------------------------------

fn mode(m: &rbwm::display::DisplayMode) -> wd::DisplayMode {
    wd::DisplayMode {
        mode_id: m.mode_id,
        parent_mode_id: -1,
        flags: m.flags,
        width: m.width,
        height: m.height,
        peak_refresh_rate: m.refresh_rate,
        vsync_rate: m.refresh_rate,
        alternative_refresh_rates: m.alternative_refresh_rates.clone(),
        supported_hdr_types: m.supported_hdr_types.clone(),
    }
}

/// `android.view.DisplayInfo` of a logical display. Fields rbwm does not model
/// (`frameRateCategoryRate`, `layoutLimitedRefreshRate`, `thermalRefreshRateThrottling`)
/// are written in their absent form.
pub fn display_info(i: &DisplayInfo) -> wd::DisplayInfo {
    let mut o = wd::DisplayInfo::simple(i.display_id, i.logical_width, i.logical_height, i.logical_density_dpi, i.render_frame_rate);
    o.layer_stack = i.layer_stack;
    o.flags = i.flags;
    o.type_ = i.type_;
    o.display_group_id = i.display_group_id;
    o.address = i.address.map(|a| wd::DisplayAddress::Physical(a as i64));
    o.name = Some(i.name.clone());
    o.app_width = i.app_width;
    o.app_height = i.app_height;
    o.smallest_nominal_app_width = i.smallest_nominal_app_width;
    o.smallest_nominal_app_height = i.smallest_nominal_app_height;
    o.largest_nominal_app_width = i.largest_nominal_app_width;
    o.largest_nominal_app_height = i.largest_nominal_app_height;
    o.logical_width = i.logical_width;
    o.logical_height = i.logical_height;
    o.display_cutout = match &i.display_cutout {
        None => wi::CutoutParcel::Null,
        Some(c) => cutout(c, i.logical_width, i.logical_height),
    };
    o.rotation = i.rotation;
    o.mode_id = i.mode_id;
    o.render_frame_rate = i.render_frame_rate;
    o.has_arr_support = i.has_arr_support;
    o.supported_refresh_rates = i.supported_refresh_rates.clone();
    o.default_mode_id = i.default_mode_id;
    o.user_preferred_mode_id = i.user_preferred_mode_id;
    o.supported_modes = i.supported_modes.iter().map(mode).collect();
    o.apps_supported_modes = i.apps_supported_modes.iter().map(mode).collect();
    o.color_mode = i.color_mode;
    o.supported_color_modes = i.supported_color_modes.clone();
    o.hdr_capabilities = i.hdr_capabilities.as_ref().map(|h| wd::HdrCapabilities {
        supported_hdr_types: h.supported_hdr_types.clone(),
        max_luminance: h.max_luminance,
        max_average_luminance: h.max_average_luminance,
        min_luminance: h.min_luminance,
    });
    o.is_force_sdr = i.is_force_sdr;
    o.minimal_post_processing_supported = i.minimal_post_processing_supported;
    o.logical_density_dpi = i.logical_density_dpi;
    o.physical_x_dpi = i.physical_xdpi;
    o.physical_y_dpi = i.physical_ydpi;
    o.app_vsync_offset_nanos = i.app_vsync_offset_nanos;
    o.presentation_deadline_nanos = i.presentation_deadline_nanos;
    o.state = i.state;
    o.committed_state = i.committed_state;
    o.owner_uid = i.owner_uid;
    o.owner_package_name = i.owner_package_name.clone();
    o.unique_id = Some(i.unique_id.clone());
    o.remove_mode = i.remove_mode;
    o.refresh_rate_override = i.refresh_rate_override;
    o.brightness_minimum = i.brightness_minimum;
    o.brightness_maximum = i.brightness_maximum;
    o.brightness_default = i.brightness_default;
    o.brightness_dim = i.brightness_dim;
    o.rounded_corners = Some(rounded_corners(&i.rounded_corners));
    o.display_shape = Some(display_shape(&i.display_shape));
    o.user_disabled_hdr_types = i.user_disabled_hdr_types.clone();
    o.install_orientation = i.install_orientation;
    o.hdr_sdr_ratio = i.hdr_sdr_ratio;
    o.thermal_brightness_throttling_data_id = i.thermal_brightness_throttling_data_id.clone();
    o.can_host_tasks = i.can_host_tasks;
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbwm::consts::itype;
    use rbwm::InsetsSource;

    #[test]
    fn insets_state_orders_sources_and_keeps_fields() {
        let mut s = InsetsState::default();
        s.display_frame = Rect::new(0, 0, 1080, 2340);
        s.add_source(InsetsSource::new(5, itype::MANDATORY_SYSTEM_GESTURES).with_frame(Rect::new(0, 2284, 1080, 2340)));
        s.add_source(InsetsSource::new(0, itype::STATUS_BARS).with_frame(Rect::new(0, 0, 1080, 88)));
        let w = insets_state(&s);
        assert_eq!(w.sources.iter().map(|s| s.id).collect::<Vec<_>>(), vec![0, 5]);
        assert_eq!(w.sources[0].type_, itype::STATUS_BARS as i32);
        assert_eq!(w.display_frame, WRect::new(0, 0, 1080, 2340));
        assert_eq!(w.seq, i32::MIN);
    }

    #[test]
    fn override_configuration_stays_undefined() {
        let c = Config::default_undefined();
        let w = configuration_override(&c);
        assert_eq!(w.font_scale, 0.0);
        assert_eq!(w.density_dpi, 0);
        assert_eq!(w.orientation, 0);
        assert!(w.locale_list.is_empty());
        assert!(w.window_configuration.app_bounds.is_none());
    }

    #[test]
    fn frames_never_have_zero_compat_scale() {
        let mut f = ClientWindowFrames::default();
        f.compat_scale = 0.0;
        assert_eq!(frames(&f).compat_scale, 1.0);
    }
}
