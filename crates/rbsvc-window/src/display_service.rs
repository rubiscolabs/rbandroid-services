//! `android.hardware.display.IDisplayManager` (service name `display`), answered from rbwm's
//! `DisplayManager`: display infos, ids, callbacks with the real event masks, the stable size,
//! brightness (the shell owns the backlight) and the constants the framework asks for at
//! process start (`getPreferredWideGamutColorSpaceId`, `getOverlaySupport`).

use std::sync::Arc;

use rbabi_base::Point;
use rbabi_window::display::{DisplayInfo as WireDisplayInfo, DisplayMode as WireMode, OverlayProperties};
use rbabi_window::util::write_f32_array;
use rbbinder::status::OK;
use rbbinder::{calling_pid, calling_uid, Parcel, Remotable, SpIBinder, Status};
use rbifaces::r#gen::android::hardware::display::i_display_manager::{self as igen, DisplayManagerStub, IDisplayManager};

use crate::binder_id::callback_id;
use crate::convert;
use crate::core::{lock, Core, DisplayCbRec};
use crate::intercept::{ack, deny, Intercept};
use crate::session::wm_err;

const PERM_MANAGE_DISPLAYS: &str = "android.permission.MANAGE_DISPLAYS";
const PERM_CONTROL_BRIGHTNESS: &str = "android.permission.CONTROL_DISPLAY_BRIGHTNESS";
const PERM_CONFIGURE_DISPLAY: &str = "android.permission.CONFIGURE_DISPLAY_BRIGHTNESS";
const PERM_WIFI_DISPLAY: &str = "android.permission.CONFIGURE_WIFI_DISPLAY";
const PERM_HDR: &str = "android.permission.MODIFY_USER_PREFERRED_DISPLAY_MODE";
const PERM_WRITE_SECURE_SETTINGS: &str = "android.permission.WRITE_SECURE_SETTINGS";

/// `ColorSpace.Named.SRGB.ordinal()`: the preferred wide-gamut colour space id the display
/// service reports (`mWideColorSpace.getId()`); sRGB until the panel profile says otherwise.
pub const WIDE_GAMUT_COLOR_SPACE_ID: i32 = 0;
/// `DisplayManager.SWITCHING_TYPE_WITHIN_GROUPS`.
const SWITCHING_TYPE_WITHIN_GROUPS: i32 = 1;
/// `HdrConversionMode.HDR_CONVERSION_PASSTHROUGH` / `Display.HdrCapabilities.HDR_TYPE_INVALID`.
const HDR_CONVERSION_PASSTHROUGH: i32 = 1;
const HDR_TYPE_INVALID: i32 = -1;

type R<T> = rbbinder::Result<T>;

#[derive(Clone)]
pub struct DmImpl {
    pub(crate) core: Arc<Core>,
}

impl DmImpl {
    fn require(&self, perm: &'static str) -> R<()> {
        let (u, p) = (calling_uid(), calling_pid());
        if self.core.deps.callers.has_permission(perm, u, p) {
            Ok(())
        } else {
            Err(Status::security(format!("Permission Denial: requires {perm} (uid {u})")))
        }
    }

    fn privileged(&self, perm: &'static str) -> bool {
        self.core.deps.callers.has_permission(perm, calling_uid(), calling_pid())
    }

    fn register(&self, cb: &SpIBinder, mask: Option<i64>) -> R<()> {
        let (uid, pid) = (calling_uid() as i32, calling_pid());
        let id = callback_id(cb);
        let manage = self.privileged(PERM_MANAGE_DISPLAYS);
        let first = !lock(&self.core.reg).cb_by_pid.contains_key(&pid);
        self.core
            .mutate(|wm| match mask {
                Some(m) => wm.register_display_callback_with_event_mask(id, pid, uid, m, manage),
                None => {
                    wm.register_display_callback(id, pid, uid);
                    Ok(())
                }
            })
            .map_err(wm_err)?;
        if first {
            let cookie = self.core.link_display_cb_death(id, cb);
            let mut r = lock(&self.core.reg);
            r.display_cbs.insert(id, DisplayCbRec { binder: cb.clone(), pid, cookie });
            r.cb_by_pid.insert(pid, id);
        }
        Ok(())
    }

    fn mode_of(&self, display_id: i32) -> WireMode {
        let info = self.core.read(|wm| wm.display_info(display_id));
        match info {
            Some(i) => convert::display_info(&i).supported_modes.into_iter().find(|m| m.mode_id == i.mode_id).unwrap_or(WireMode {
                mode_id: i.mode_id,
                parent_mode_id: -1,
                flags: 0,
                width: i.logical_width,
                height: i.logical_height,
                peak_refresh_rate: i.render_frame_rate,
                vsync_rate: i.render_frame_rate,
                alternative_refresh_rates: vec![],
                supported_hdr_types: vec![],
            }),
            None => WireMode {
                mode_id: -1,
                parent_mode_id: -1,
                flags: 0,
                width: 0,
                height: 0,
                peak_refresh_rate: 0.0,
                vsync_rate: 0.0,
                alternative_refresh_rates: vec![],
                supported_hdr_types: vec![],
            },
        }
    }

    // ---- interceptor handlers (types the generator cannot marshal) ------------------------------

    /// `getDisplayInfo(int)` -> `DisplayInfo` (null for an unknown/inaccessible display).
    fn tx_get_display_info(&self, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        let id = match data.read_i32() {
            Ok(i) => i,
            Err(s) => return s,
        };
        if oneway {
            return OK;
        }
        let info = self.core.read(|wm| wm.get_display_info(calling_uid() as i32, id)).map(|i| convert::display_info(&i));
        Status::write_ok(reply);
        rbabi_window::display::write_display_info_reply_body(reply, info.as_ref());
        OK
    }

    /// `getWifiDisplayStatus()`: feature unavailable, not scanning, nothing connected, an empty
    /// `WifiDisplaySessionInfo` (`WifiDisplayStatus.writeToParcel`).
    fn tx_wifi_status(&self, _data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        if oneway {
            return OK;
        }
        let s = self.core.read(|wm| wm.get_wifi_display_status());
        Status::write_ok(reply);
        reply.write_i32(1); // AIDL non-null marker
        reply.write_i32(s.feature_state);
        reply.write_i32(s.scan_state);
        reply.write_i32(s.active_display_state);
        reply.write_i32(0); // no active display
        reply.write_i32(0); // displays.length
        // WifiDisplaySessionInfo: mClient, mSessionId, mGroupId, mPassphrase, mIP
        reply.write_i32(0);
        reply.write_i32(0);
        reply.write_str16("");
        reply.write_str16("");
        reply.write_str16("");
        OK
    }

    /// `getBrightnessInfo(int)` (`CONTROL_DISPLAY_BRIGHTNESS`) -> `BrightnessInfo`.
    fn tx_brightness_info(&self, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        let id = match data.read_i32() {
            Ok(i) => i,
            Err(s) => return s,
        };
        if oneway {
            return OK;
        }
        if let Err(e) = self.require(PERM_CONTROL_BRIGHTNESS) {
            e.write_header(reply);
            return OK;
        }
        Status::write_ok(reply);
        match self.core.read(|wm| wm.get_brightness_info(id)) {
            None => reply.write_i32(0),
            Some(b) => {
                reply.write_i32(1);
                reply.write_f32(b.brightness);
                reply.write_f32(b.adjusted_brightness);
                reply.write_f32(b.brightness_minimum);
                reply.write_f32(b.brightness_maximum);
                reply.write_i32(b.hbm_mode);
                reply.write_f32(b.hbm_transition_point);
                reply.write_i32(b.brightness_max_reason);
                reply.write_bool(false); // isBrightnessOverrideByWindow
            }
        }
        OK
    }

    /// `getMinimumBrightnessCurve()` -> `Curve` (two float arrays): a flat nits curve.
    fn tx_min_curve(&self, _data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        if !oneway {
            Status::write_ok(reply);
            reply.write_i32(1);
            write_f32_array(reply, Some(&[0.0, 1000.0]));
            write_f32_array(reply, Some(&[0.0, 0.0]));
        }
        OK
    }

    /// `getHdrConversionMode*()` -> `HdrConversionMode` (passthrough, no preferred type).
    fn tx_hdr_mode(&self, _data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        if !oneway {
            Status::write_ok(reply);
            reply.write_i32(1);
            reply.write_i32(HDR_CONVERSION_PASSTHROUGH);
            reply.write_i32(HDR_TYPE_INVALID);
        }
        OK
    }

    /// `getDisplayDecorationSupport(int)`: no hardware display decoration (null).
    fn tx_decoration_support(&self, _data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> rbbinder::StatusT {
        if !oneway {
            Status::write_ok(reply);
            reply.write_i32(0);
        }
        OK
    }
}

/// The binder object of the `display` service.
pub(crate) fn new_display_manager_binder(core: Arc<Core>) -> SpIBinder {
    use igen::transactions as t;
    let imp = DmImpl { core };
    let stub: Arc<dyn Remotable> = Arc::new(DisplayManagerStub::new(imp.clone()));
    let mut i = Intercept::new(igen::DESCRIPTOR, stub);
    macro_rules! handler {
        ($code:expr, $method:ident) => {{
            let a = imp.clone();
            i = i.on($code, Box::new(move |d, r, o| a.$method(d, r, o)));
        }};
    }
    handler!(t::GET_DISPLAY_INFO, tx_get_display_info);
    handler!(t::GET_WIFI_DISPLAY_STATUS, tx_wifi_status);
    handler!(t::GET_BRIGHTNESS_INFO, tx_brightness_info);
    handler!(t::GET_MINIMUM_BRIGHTNESS_CURVE, tx_min_curve);
    handler!(t::GET_HDR_CONVERSION_MODE_SETTING, tx_hdr_mode);
    handler!(t::GET_HDR_CONVERSION_MODE, tx_hdr_mode);
    handler!(t::GET_DISPLAY_DECORATION_SUPPORT, tx_decoration_support);
    // Surface-backed virtual displays: the Surface/IGraphicBufferProducer parcel is not modelled,
    // so createVirtualDisplay stays `UnsupportedOperationException` (the generated default).
    // The permission-gated methods: the caller needs the permission (`@EnforcePermission` in `DisplayManagerService`), and then asks about
    // what this display stack has none of (no brightness history, no stored curve, no extended display): the answer of a device nobody has tuned.
    // They used to be `deny(...)` for every caller, which threw a SecurityException at System UI (which holds the permissions) on every start:
    // a crash loop of 324 restarts in one stage-8 run (`getDisplayTopology requires MANAGE_DISPLAYS`).
    let gated = |perm: &'static str, body: fn(&mut Parcel)| -> crate::intercept::Handler {
        let a = imp.clone();
        Box::new(move |_d, reply, oneway| {
            match a.require(perm) {
                Err(e) => {
                    if !oneway {
                        e.write_header(reply);
                    }
                }
                Ok(()) => {
                    if !oneway {
                        Status::write_ok(reply);
                        body(reply);
                    }
                }
            }
            OK
        })
    };
    fn nothing(_: &mut Parcel) {}
    fn null_object(r: &mut Parcel) {
        r.write_i32(0); // writeTypedObject(null)
    }
    fn empty_slice(r: &mut Parcel) {
        r.write_i32(1); // ParceledListSlice: typed object, 0 items
        r.write_i32(0);
    }
    let i = i
        .on(t::SET_VIRTUAL_DISPLAY_SURFACE, ack())
        .on(t::SET_HDR_CONVERSION_MODE, gated("android.permission.MODIFY_HDR_CONVERSION_MODE", nothing))
        .on(t::GET_BRIGHTNESS_EVENTS, gated("android.permission.BRIGHTNESS_SLIDER_USAGE", empty_slice))
        .on(t::GET_AMBIENT_BRIGHTNESS_STATS, gated("android.permission.ACCESS_AMBIENT_LIGHT_STATS", empty_slice))
        .on(t::SET_BRIGHTNESS_CONFIGURATION_FOR_USER, gated("android.permission.CONFIGURE_DISPLAY_BRIGHTNESS", nothing))
        .on(t::SET_BRIGHTNESS_CONFIGURATION_FOR_DISPLAY, gated("android.permission.CONFIGURE_DISPLAY_BRIGHTNESS", nothing))
        .on(t::GET_BRIGHTNESS_CONFIGURATION_FOR_DISPLAY, gated("android.permission.CONFIGURE_DISPLAY_BRIGHTNESS", null_object))
        .on(t::GET_BRIGHTNESS_CONFIGURATION_FOR_USER, gated("android.permission.CONFIGURE_DISPLAY_BRIGHTNESS", null_object))
        .on(t::GET_DEFAULT_BRIGHTNESS_CONFIGURATION, gated("android.permission.CONFIGURE_DISPLAY_BRIGHTNESS", null_object))
        // `getDisplayTopology` has no permission check and answers null while no `DisplayTopologyCoordinator` exists (one display, no extended mode)
        .on(t::GET_DISPLAY_TOPOLOGY, Box::new(|_d, reply, oneway| {
            if !oneway {
                Status::write_ok(reply);
                reply.write_i32(0);
            }
            OK
        }))
        .on(t::SET_DISPLAY_TOPOLOGY, gated(PERM_MANAGE_DISPLAYS, nothing));
    SpIBinder::Local(Arc::new(i))
}

impl IDisplayManager for DmImpl {
    /// `DisplayManagerService.BinderService.getOverlaySupport`: the `OverlayProperties` SurfaceFlinger reported at start
    /// (`SurfaceControl.getOverlaySupport()`), no permission. Without SurfaceFlinger's real answer: the default device
    /// (`OverlayProperties::default_device`: RGBA_8888 / BT709 / sRGB / full range, mixed colour spaces).
    fn get_overlay_support(&self) -> R<OverlayProperties> {
        Ok(OverlayProperties::default_device())
    }

    fn get_display_info(&self, display_id: i32) -> R<WireDisplayInfo> {
        self.core
            .read(|wm| wm.get_display_info(calling_uid() as i32, display_id))
            .map(|i| convert::display_info(&i))
            .ok_or_else(|| Status::illegal_argument(format!("no display {display_id}")))
    }

    fn get_display_ids(&self, include_disabled: bool) -> R<Vec<i32>> {
        Ok(self.core.read(|wm| wm.get_display_ids(calling_uid() as i32, include_disabled)))
    }

    fn is_uid_present_on_display(&self, uid: i32, display_id: i32) -> R<bool> {
        Ok(self.core.read(|wm| wm.is_uid_present_on_display(uid, display_id)))
    }

    fn register_callback(&self, callback: &SpIBinder) -> R<()> {
        self.register(callback, None)
    }

    fn register_callback_with_event_mask(&self, callback: &SpIBinder, events_mask: i64) -> R<()> {
        self.register(callback, Some(events_mask))
    }

    // ---- wifi display (not available) ---------------------------------------------------------------
    fn start_wifi_display_scan(&self) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn stop_wifi_display_scan(&self) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn connect_wifi_display(&self, _address: &str) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn disconnect_wifi_display(&self) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn rename_wifi_display(&self, _address: &str, _alias: &str) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn forget_wifi_display(&self, _address: &str) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn pause_wifi_display(&self) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }
    fn resume_wifi_display(&self) -> R<()> {
        self.require(PERM_WIFI_DISPLAY)
    }

    // ---- HDR ----------------------------------------------------------------------------------------------
    fn set_user_disabled_hdr_types(&self, _user_disabled_types: &[i32]) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn set_are_user_disabled_hdr_types_allowed(&self, _allowed: bool) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn are_user_disabled_hdr_types_allowed(&self) -> R<bool> {
        Ok(true)
    }
    fn get_user_disabled_hdr_types(&self) -> R<Vec<i32>> {
        Ok(Vec::new())
    }
    fn override_hdr_types(&self, _display_id: i32, _modes: &[i32]) -> R<()> {
        self.require(PERM_HDR)
    }
    fn request_color_mode(&self, _display_id: i32, _color_mode: i32) -> R<()> {
        self.require(PERM_CONFIGURE_DISPLAY)
    }
    fn get_supported_hdr_output_types(&self) -> R<Vec<i32>> {
        Ok(Vec::new())
    }
    fn get_highest_hdr_sdr_ratio(&self, _display_id: i32) -> R<f32> {
        Ok(1.0)
    }

    // ---- virtual displays (model only: nothing renders into them) -------------------------------------------------
    fn resize_virtual_display(&self, _token: &SpIBinder, _width: i32, _height: i32, _density_dpi: i32) -> R<()> {
        Ok(())
    }
    fn release_virtual_display(&self, _token: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_virtual_display_rotation(&self, _token: &SpIBinder, _rotation: i32) -> R<()> {
        Ok(())
    }
    fn set_display_id_to_mirror(&self, _token: &SpIBinder, _display_id: i32) -> R<()> {
        self.require(PERM_MANAGE_DISPLAYS)
    }

    // ---- sizes, modes -------------------------------------------------------------------------------------------------
    fn get_stable_display_size(&self) -> R<Point> {
        let p = self.core.read(|wm| wm.get_stable_display_size());
        Ok(Point { x: p.x, y: p.y })
    }
    fn is_minimal_post_processing_requested(&self, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn set_user_preferred_display_mode(&self, _display_id: i32, _mode: &WireMode, _store_mode: bool) -> R<()> {
        self.require(PERM_HDR)
    }
    fn reset_user_preferred_display_mode(&self, _display_id: i32) -> R<()> {
        self.require(PERM_HDR)
    }
    fn get_user_preferred_display_mode(&self, display_id: i32) -> R<WireMode> {
        Ok(self.mode_of(display_id))
    }
    fn get_system_preferred_display_mode(&self, display_id: i32) -> R<WireMode> {
        Ok(self.mode_of(display_id))
    }
    fn set_should_always_respect_app_requested_mode(&self, _enabled: bool) -> R<()> {
        self.require(PERM_CONFIGURE_DISPLAY)
    }
    fn should_always_respect_app_requested_mode(&self) -> R<bool> {
        Ok(false)
    }
    fn set_refresh_rate_switching_type(&self, _new_value: i32) -> R<()> {
        self.require(PERM_CONFIGURE_DISPLAY)
    }
    fn get_refresh_rate_switching_type(&self) -> R<i32> {
        Ok(SWITCHING_TYPE_WITHIN_GROUPS)
    }
    fn request_display_modes(&self, _token: &SpIBinder, _display_id: i32, _mode_ids: Option<&[i32]>) -> R<()> {
        self.require(PERM_CONFIGURE_DISPLAY)
    }
    fn get_preferred_wide_gamut_color_space_id(&self) -> R<i32> {
        Ok(WIDE_GAMUT_COLOR_SPACE_ID)
    }

    // ---- brightness (the shell owns the backlight; values are the rbwm model) ----------------------------------------------
    fn set_temporary_brightness(&self, display_id: i32, brightness: f32) -> R<()> {
        self.require(PERM_CONTROL_BRIGHTNESS)?;
        self.core.mutate(|wm| wm.set_brightness(display_id, brightness)).map_err(wm_err)?;
        self.core.flush();
        Ok(())
    }
    fn set_brightness(&self, display_id: i32, brightness: f32) -> R<()> {
        self.set_temporary_brightness(display_id, brightness)
    }
    fn set_brightness_by_unit(&self, display_id: i32, value: f32, _unit: i32) -> R<()> {
        self.set_temporary_brightness(display_id, value)
    }
    fn get_brightness(&self, display_id: i32) -> R<f32> {
        Ok(self.core.read(|wm| wm.get_brightness(display_id)))
    }
    fn get_brightness_by_unit(&self, display_id: i32, _unit: i32) -> R<f32> {
        Ok(self.core.read(|wm| wm.get_brightness(display_id)))
    }
    fn set_temporary_auto_brightness_adjustment(&self, _adjustment: f32) -> R<()> {
        self.require(PERM_CONTROL_BRIGHTNESS)
    }
    fn get_doze_brightness_sensor_value_to_brightness(&self, _display_id: i32) -> R<Vec<f32>> {
        Ok(Vec::new())
    }
    fn get_default_doze_brightness(&self, _display_id: i32) -> R<f32> {
        Ok(-1.0)
    }

    // ---- connected displays ------------------------------------------------------------------------------------------------------
    fn enable_connected_display(&self, _display_id: i32) -> R<()> {
        self.require(PERM_MANAGE_DISPLAYS)
    }
    fn disable_connected_display(&self, _display_id: i32) -> R<()> {
        self.require(PERM_MANAGE_DISPLAYS)
    }
    fn request_display_power(&self, _display_id: i32, _state: i32) -> R<bool> {
        self.require(PERM_MANAGE_DISPLAYS)?;
        Ok(false)
    }
    fn set_connection_preference(&self, _unique_id: &str, _preference: i32) -> R<()> {
        self.require(PERM_MANAGE_DISPLAYS)
    }
    fn get_connection_preference(&self, _unique_id: &str) -> R<i32> {
        Ok(0)
    }
}
