//! `android.view.IWindowManager` (service name `window`): what apps and the framework call at
//! startup and in use. Every method of the AIDL is answered; the table in `docs/svc/window.md`
//! says which ones reach rbwm and which are adapter constants, acks or permission refusals.
//!
//! Permission policy: a method the real service guards with a signature/privileged permission
//! is refused with `SecurityException` unless [`CallerInfoSource::has_permission`] says the
//! caller (uid/pid of the binder transaction) holds it. Methods that exist for the system UI and
//! have no meaning without one (no keyguard, no recents, no wallpaper) are acknowledged.

use std::sync::Arc;

use rbabi_base::{Point, Rect};
use rbabi_window::display::DisplayInfo as WireDisplayInfo;
use rbabi_window::geometry::Region;
use rbabi_window::insets::{ImeTrackerToken, InsetsState as WireInsetsState};
use rbabi_window::relayout::WindowContextInfo;
use rbabi_window::surface::{InputChannel, SurfaceControl};
use rbbinder::{calling_pid, calling_uid, Remotable, SpIBinder, Status};
use rbifaces::r#gen::android::view::i_window::{IWindow, WindowProxy};
use rbifaces::r#gen::android::view::i_window_manager::{self as igen, IWindowManager, WindowManagerStub};
use rbwm::CallerInfo;

use crate::binder_id::{binder_id, token_id};
use crate::convert;
use crate::core::{lock, Core};
use crate::intercept::{ack, reply_bool, reply_null_typed, Intercept};
use crate::session::{new_session_binder, wm_err, SessionImpl};

const PERM_MANAGE_APP_TOKENS: &str = "android.permission.MANAGE_APP_TOKENS";
const PERM_SET_ANIMATION_SCALE: &str = "android.permission.SET_ANIMATION_SCALE";
const PERM_SET_ORIENTATION: &str = "android.permission.SET_ORIENTATION";
const PERM_WRITE_SECURE_SETTINGS: &str = "android.permission.WRITE_SECURE_SETTINGS";
const PERM_INTERNAL_SYSTEM_WINDOW: &str = "android.permission.INTERNAL_SYSTEM_WINDOW";
const PERM_MODIFY_TOUCH_MODE_STATE: &str = "android.permission.MODIFY_TOUCH_MODE_STATE";
const PERM_STATUS_BAR: &str = "android.permission.STATUS_BAR";

/// `Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL`.
const OPTIONS_PANEL_GRAVITY: i32 = 0x50 | 0x01;
/// `Gravity`-less constants of `IWindowManager` answers.
const WINDOWING_MODE_FULLSCREEN: i32 = 1;
const REMOVE_CONTENT_MODE_UNDEFINED: i32 = 0;
const DOCKED_INVALID: i32 = -1;
/// Letterbox background: opaque black (`0xFF000000`).
const LETTERBOX_BLACK: i32 = 0xFF00_0000u32 as i32;

/// The server side of `IWindowManager`.
#[derive(Clone)]
pub struct WmImpl {
    pub(crate) core: Arc<Core>,
}

type R<T> = rbbinder::Result<T>;

impl WmImpl {
    fn caller(&self) -> (u32, i32) {
        (calling_uid(), calling_pid())
    }

    fn caller_info(&self) -> CallerInfo {
        let (u, p) = self.caller();
        self.core.deps.callers.caller_info(u, p)
    }

    fn require(&self, perm: &'static str) -> R<()> {
        let (u, p) = self.caller();
        if self.core.deps.callers.has_permission(perm, u, p) {
            Ok(())
        } else {
            Err(Status::security(format!("Permission Denial: requires {perm} (uid {u})")))
        }
    }

    fn privileged(&self, perm: &'static str) -> bool {
        let (u, p) = self.caller();
        self.core.deps.callers.has_permission(perm, u, p)
    }

    fn ctx_info(&self, display: i32) -> Option<WindowContextInfo<rbabi_app::Configuration>> {
        let cfg = self.core.read(|wm| wm.display_info(display).map(|_| wm.display_configuration(display)))?;
        Some(WindowContextInfo { configuration: convert::config_of(&cfg), display_id: display })
    }
}

/// The binder object of the `window` service: the generated stub plus the interceptor for the
/// methods the generator cannot marshal (`docs/svc/window.md`).
pub(crate) fn new_window_manager_binder(core: Arc<Core>) -> SpIBinder {
    use igen::transactions as t;
    let stub: Arc<dyn Remotable> = Arc::new(WindowManagerStub::new(WmImpl { core }));
    let i = Intercept::new(igen::DESCRIPTOR, stub)
        // setConfigurationChangeSettingsForUser(List<ConfigurationChangeSetting>, int): settings UI only
        .on(t::SET_CONFIGURATION_CHANGE_SETTINGS_FOR_USER, ack())
        // overridePendingAppTransitionRemote(RemoteAnimationAdapter, int): no app transitions
        .on(t::OVERRIDE_PENDING_APP_TRANSITION_REMOTE, ack())
        // getWindowContentFrameStats(IBinder) -> WindowContentFrameStats (nullable)
        .on(t::GET_WINDOW_CONTENT_FRAME_STATS, reply_null_typed())
        // verifyDisplayHash(VerifiedDisplayHash) -> nullable VerifiedDisplayHash
        .on(t::VERIFY_DISPLAY_HASH, reply_null_typed())
        // captureDisplay / screenCapture (oneway): the callback is never invoked
        .on(t::CAPTURE_DISPLAY, ack())
        .on(t::SCREEN_CAPTURE, ack())
        // registerTrustedPresentationListener(...): trusted presentation is not tracked
        .on(t::REGISTER_TRUSTED_PRESENTATION_LISTENER, ack())
        // transferTouchGesture(InputTransferToken, InputTransferToken) -> boolean
        .on(t::TRANSFER_TOUCH_GESTURE, reply_bool(false))
        // getApplicationLaunchKeyboardShortcuts(int) -> KeyboardShortcutGroup (nullable)
        .on(t::GET_APPLICATION_LAUNCH_KEYBOARD_SHORTCUTS, reply_null_typed());
    SpIBinder::Local(Arc::new(i))
}

impl IWindowManager for WmImpl {
    /// `WindowManagerService.snapshotTaskForRecents(taskId)`: `READ_FRAME_BUFFER` (SecurityException), then the recents snapshot
    /// as a `Bitmap`, null when none could be captured. rbwm keeps no task snapshots (a task is a shell window; the shell has its
    /// own thumbnails) so a permitted caller gets null; the real service also throws `IllegalArgumentException` for an unknown task id
    /// (rbwm has no task lookup: not reproduced).
    fn snapshot_task_for_recents(&self, _task_id: i32) -> R<Option<rbabi_notif::bitmap::Bitmap>> {
        if !self.privileged("android.permission.READ_FRAME_BUFFER") {
            return Err(Status::security("Requires READ_FRAME_BUFFER permission"));
        }
        Ok(None)
    }

    /// `WindowManagerService.screenshotWallpaper`: `READ_FRAME_BUFFER` (SecurityException "Requires READ_FRAME_BUFFER permission"),
    /// then the wallpaper layer's snapshot, or null when there is no wallpaper window (`screenshotWallpaperLocked`): there is
    /// no wallpaper window in this window manager (the shell draws the wallpaper), so a permitted caller gets null.
    fn screenshot_wallpaper(&self) -> R<Option<rbabi_notif::bitmap::Bitmap>> {
        if !self.privileged("android.permission.READ_FRAME_BUFFER") {
            return Err(Status::security("Requires READ_FRAME_BUFFER permission"));
        }
        Ok(None)
    }

    // ---- view server (debug) ----------------------------------------------------------------
    fn start_view_server(&self, _port: i32) -> R<bool> {
        Ok(false)
    }
    fn stop_view_server(&self) -> R<bool> {
        Ok(false)
    }
    fn is_view_server_running(&self) -> R<bool> {
        Ok(false)
    }

    // ---- sessions ---------------------------------------------------------------------------
    fn open_session(&self, callback: &SpIBinder) -> R<SpIBinder> {
        let (uid, pid) = self.caller();
        let core = &self.core;
        let sid = core.alloc_session();
        let caller = core.deps.callers.caller_info(uid, pid);
        core.mutate(|wm| wm.open_session(sid, caller));
        let binder = new_session_binder(SessionImpl { core: core.clone(), id: sid, uid: uid as i32, pid });
        let cookie = core.link_session_death(sid, callback);
        lock(&core.reg).sessions.insert(
            sid,
            crate::core::SessionRec { callback: callback.clone(), cookie, binder: binder.clone(), uid: uid as i32, pid },
        );
        Ok(binder)
    }

    // ---- display size and density -------------------------------------------------------------
    fn get_initial_display_size(&self, display_id: i32, size: &mut Point) -> R<()> {
        let p = self.core.read(|wm| wm.get_base_display_size(display_id));
        *size = p.map(|p| Point { x: p.x, y: p.y }).unwrap_or_default();
        Ok(())
    }
    fn get_base_display_size(&self, display_id: i32, size: &mut Point) -> R<()> {
        self.get_initial_display_size(display_id, size)
    }
    fn set_forced_display_size(&self, _display_id: i32, _width: i32, _height: i32) -> R<()> {
        // Forced sizes are a developer setting: authorised callers are acknowledged, nothing changes.
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn clear_forced_display_size(&self, _display_id: i32) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn get_initial_display_density(&self, display_id: i32) -> R<i32> {
        Ok(self.core.read(|wm| wm.get_base_display_density(display_id)).unwrap_or(-1))
    }
    fn get_base_display_density(&self, display_id: i32) -> R<i32> {
        self.get_initial_display_density(display_id)
    }
    fn get_display_id_by_unique_id(&self, unique_id: &str) -> R<i32> {
        Ok(self.core.read(|wm| wm.get_display_id_by_unique_id(unique_id)))
    }
    fn set_forced_display_density_for_user(&self, _display_id: i32, _density: i32, _user_id: i32) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn clear_forced_display_density_for_user(&self, _display_id: i32, _user_id: i32) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn set_forced_display_density_ratio(&self, _display_id: i32, _ratio: f32, _user_id: i32) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn set_forced_display_scaling_mode(&self, _display_id: i32, _mode: i32) -> R<()> {
        self.require(PERM_WRITE_SECURE_SETTINGS)
    }
    fn set_event_dispatching(&self, _enabled: bool) -> R<()> {
        self.require(PERM_MANAGE_APP_TOKENS)
    }

    // ---- window tokens ------------------------------------------------------------------------
    fn is_window_token(&self, binder: &SpIBinder) -> R<bool> {
        let t = token_id(binder);
        Ok(self.core.read(|wm| wm.is_window_token(t)))
    }
    fn add_window_token(&self, token: &SpIBinder, type_: i32, display_id: i32, _options: &rbabi_intent::Bundle) -> R<()> {
        let caller = self.caller_info();
        let t = token_id(token);
        self.core.mutate(|wm| wm.add_window_token(&caller, t, type_, display_id)).map_err(wm_err)?;
        lock(&self.core.reg).tokens.insert(t.0, token.clone());
        Ok(())
    }
    fn remove_window_token(&self, token: &SpIBinder, display_id: i32) -> R<()> {
        let caller = self.caller_info();
        let t = token_id(token);
        let r = self.core.mutate(|wm| wm.remove_window_token(&caller, t, display_id));
        self.core.flush();
        r.map_err(wm_err)?;
        if !self.core.read(|wm| wm.is_window_token(t)) {
            lock(&self.core.reg).tokens.remove(&t.0);
        }
        Ok(())
    }
    fn set_display_change_window_controller(&self, _controller: &SpIBinder) -> R<()> {
        self.require(PERM_MANAGE_APP_TOKENS)
    }
    fn add_shell_root(&self, _display_id: i32, _client: &SpIBinder, _shell_root_layer: i32) -> R<SurfaceControl> {
        self.require(PERM_MANAGE_APP_TOKENS)?;
        Ok(SurfaceControl::empty())
    }
    fn set_shell_root_accessibility_window(&self, _display_id: i32, _shell_root_layer: i32, _target: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn override_pending_app_transition_multi_thumb_future(&self, _specs_future: &SpIBinder, _started_callback: &SpIBinder, _scale_up: bool, _display_id: i32) -> R<()> {
        Ok(())
    }
    fn end_prolonged_animations(&self) -> R<()> {
        Ok(())
    }

    // ---- keyguard (there is none) ---------------------------------------------------------------
    fn disable_keyguard(&self, _token: &SpIBinder, _tag: &str, _user_id: i32) -> R<()> {
        Ok(())
    }
    fn reenable_keyguard(&self, _token: &SpIBinder, _user_id: i32) -> R<()> {
        Ok(())
    }
    fn exit_keyguard_securely(&self, _callback: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn is_keyguard_locked(&self) -> R<bool> {
        Ok(false)
    }
    fn is_keyguard_secure(&self, _user_id: i32) -> R<bool> {
        Ok(false)
    }
    fn dismiss_keyguard(&self, callback: &SpIBinder, _message: &str) -> R<()> {
        // IKeyguardDismissCallback.onDismissSucceeded() (oneway, code 2): nothing to dismiss.
        let mut p = rbbinder::Parcel::new();
        p.write_interface_token("com.android.internal.policy.IKeyguardDismissCallback");
        let _ = callback.transact(2, &p, rbbinder::FLAG_ONEWAY);
        Ok(())
    }
    fn add_keyguard_locked_state_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn remove_keyguard_locked_state_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_switching_user(&self, _switching: bool) -> R<()> {
        Ok(())
    }

    // ---- dialogs ----------------------------------------------------------------------------------
    fn close_system_dialogs(&self, reason: &str) -> R<()> {
        if !self.privileged(PERM_INTERNAL_SYSTEM_WINDOW) {
            return Ok(());
        }
        self.core.close_system_dialogs(reason);
        Ok(())
    }

    // ---- animation scales ---------------------------------------------------------------------------
    fn get_animation_scale(&self, which: i32) -> R<f32> {
        Ok(lock(&self.core.reg).animation_scales.get(which as usize).copied().unwrap_or(0.0))
    }
    fn get_animation_scales(&self) -> R<Vec<f32>> {
        Ok(lock(&self.core.reg).animation_scales.to_vec())
    }
    fn set_animation_scale(&self, which: i32, scale: f32) -> R<()> {
        self.require(PERM_SET_ANIMATION_SCALE)?;
        self.core.set_animation_scale(which, scale);
        Ok(())
    }
    fn set_animation_scales(&self, scales: &[f32]) -> R<()> {
        self.require(PERM_SET_ANIMATION_SCALE)?;
        for (i, s) in scales.iter().enumerate().take(3) {
            self.core.set_animation_scale(i as i32, *s);
        }
        Ok(())
    }
    fn get_current_animator_scale(&self) -> R<f32> {
        Ok(lock(&self.core.reg).animation_scales[2])
    }

    // ---- touch mode -----------------------------------------------------------------------------------
    fn set_in_touch_mode(&self, in_touch: bool, display_id: i32) -> R<()> {
        // WindowManagerService.setInTouchMode: no exception for anyone; the input side only honours the call from a holder of
        // MODIFY_TOUCH_MODE_STATE or from the owner of the focused window (ViewRootImpl.ensureTouchMode does this on every key press)
        if !self.privileged(PERM_MODIFY_TOUCH_MODE_STATE) {
            let owner = self.core.read(|wm| wm.focused_window_owner_uid(display_id));
            if owner != Some(calling_uid() as i32) {
                return Ok(());
            }
        }
        self.core.mutate(|wm| wm.set_in_touch_mode(in_touch));
        self.core.deps.input.set_in_touch_mode(display_id, in_touch);
        Ok(())
    }
    fn set_in_touch_mode_on_all_displays(&self, in_touch: bool) -> R<()> {
        // WindowManagerService.setInTouchModeOnAllDisplays: no exception; the input side ignores a caller without MODIFY_TOUCH_MODE_STATE
        // (held directly or by the instrumentation's source)
        if !self.privileged(PERM_MODIFY_TOUCH_MODE_STATE) {
            return Ok(());
        }
        self.core.mutate(|wm| wm.set_in_touch_mode(in_touch));
        let ids = self.core.read(|wm| wm.get_display_ids(1000, true));
        for d in ids {
            self.core.deps.input.set_in_touch_mode(d, in_touch);
        }
        Ok(())
    }
    fn is_in_touch_mode(&self, display_id: i32) -> R<bool> {
        Ok(self.core.read(|wm| wm.is_in_touch_mode(display_id)))
    }

    // ---- strict mode, capture ---------------------------------------------------------------------------
    fn show_strict_mode_violation(&self, _on: bool) -> R<()> {
        Ok(())
    }
    fn set_strict_mode_visual_indicator_preference(&self, _enabled: &str) -> R<()> {
        Ok(())
    }
    fn refresh_screen_capture_disabled(&self) -> R<()> {
        Ok(())
    }

    // ---- rotation ---------------------------------------------------------------------------------------
    fn get_default_display_rotation(&self) -> R<i32> {
        Ok(self.core.read(|wm| wm.get_display_rotation(0)))
    }
    fn get_display_user_rotation(&self, display_id: i32) -> R<i32> {
        Ok(self.core.read(|wm| wm.get_display_rotation(display_id)))
    }
    fn watch_rotation(&self, watcher: &SpIBinder, display_id: i32) -> R<i32> {
        let id = binder_id(watcher);
        let cookie = self.core.link_watcher_death(id, watcher);
        lock(&self.core.reg).rotation_watchers.insert(id, (watcher.clone(), cookie));
        Ok(self.core.mutate(|wm| wm.watch_rotation(id, display_id)))
    }
    fn remove_rotation_watcher(&self, watcher: &SpIBinder) -> R<()> {
        let id = binder_id(watcher);
        if let Some((b, cookie)) = lock(&self.core.reg).rotation_watchers.remove(&id) {
            if let Some(c) = cookie {
                let _ = b.unlink_to_death(c);
            }
        }
        self.core.mutate(|wm| wm.remove_rotation_watcher(id));
        Ok(())
    }
    fn register_proposed_rotation_listener(&self, _context_token: &SpIBinder, _listener: &SpIBinder) -> R<i32> {
        // Proposed rotations come from the shell's sensor policy; the listener is not retained.
        Ok(self.core.read(|wm| wm.get_display_rotation(0)))
    }
    fn get_preferred_options_panel_gravity(&self, _display_id: i32) -> R<i32> {
        Ok(OPTIONS_PANEL_GRAVITY)
    }
    fn set_device_state_auto_rotate_setting(&self, _device_state: i32, _auto_rotate: bool) -> R<()> {
        Ok(())
    }
    fn freeze_rotation(&self, rotation: i32, _caller: &str) -> R<()> {
        self.require(PERM_SET_ORIENTATION)?;
        self.core.deps.shell.freeze_rotation(0, rotation);
        Ok(())
    }
    fn thaw_rotation(&self, _caller: &str) -> R<()> {
        self.require(PERM_SET_ORIENTATION)?;
        self.core.deps.shell.thaw_rotation(0);
        Ok(())
    }
    fn is_rotation_frozen(&self) -> R<bool> {
        Ok(self.core.deps.shell.is_rotation_frozen(0))
    }
    fn set_rotation_at_angle_if_allowed(&self, rotation: i32, _caller: &str) -> R<()> {
        self.require(PERM_SET_ORIENTATION)?;
        if !self.core.deps.shell.is_rotation_frozen(0) {
            return Ok(());
        }
        self.core.deps.shell.freeze_rotation(0, rotation);
        Ok(())
    }
    fn freeze_display_rotation(&self, display_id: i32, rotation: i32, _caller: &str) -> R<()> {
        self.require(PERM_SET_ORIENTATION)?;
        self.core.deps.shell.freeze_rotation(display_id, rotation);
        Ok(())
    }
    fn thaw_display_rotation(&self, display_id: i32, _caller: &str) -> R<()> {
        self.require(PERM_SET_ORIENTATION)?;
        self.core.deps.shell.thaw_rotation(display_id);
        Ok(())
    }
    fn is_display_rotation_frozen(&self, display_id: i32) -> R<bool> {
        Ok(self.core.deps.shell.is_rotation_frozen(display_id))
    }
    fn set_fixed_to_user_rotation(&self, _display_id: i32, _fixed_to_user_rotation: i32) -> R<()> {
        self.require(PERM_SET_ORIENTATION)
    }
    fn set_ignore_orientation_request(&self, _display_id: i32, _ignore_orientation_request: bool) -> R<()> {
        self.require(PERM_SET_ORIENTATION)
    }
    fn get_ignore_orientation_request(&self, _display_id: i32) -> R<bool> {
        Ok(false)
    }

    // ---- wallpaper and gesture listeners ---------------------------------------------------------------------
    fn mirror_wallpaper_surface(&self, _display_id: i32) -> R<SurfaceControl> {
        Ok(SurfaceControl::empty())
    }
    fn register_wallpaper_visibility_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn unregister_wallpaper_visibility_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<()> {
        Ok(())
    }
    fn register_system_gesture_exclusion_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<()> {
        Ok(())
    }
    fn unregister_system_gesture_exclusion_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<()> {
        Ok(())
    }
    fn request_assist_screenshot(&self, _receiver: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn register_decor_view_gesture_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<()> {
        Ok(())
    }
    fn unregister_decor_view_gesture_listener(&self, _listener: &SpIBinder, _display_id: i32) -> R<()> {
        Ok(())
    }

    // ---- bars ---------------------------------------------------------------------------------------------------
    fn hide_transient_bars(&self, display_id: i32) -> R<()> {
        if self.privileged(PERM_STATUS_BAR) {
            self.core.mutate(|wm| wm.hide_transient(display_id));
            self.core.flush();
        }
        Ok(())
    }
    fn set_recents_visibility(&self, _visible: bool) -> R<()> {
        Ok(())
    }
    fn update_static_privacy_indicator_bounds(&self, _display_id: i32, _static_bounds: &[Rect]) -> R<()> {
        Ok(())
    }
    fn set_nav_bar_virtual_key_haptic_feedback_enabled(&self, _enabled: bool) -> R<()> {
        Ok(())
    }
    fn has_navigation_bar(&self, display_id: i32) -> R<bool> {
        Ok(self.core.read(|wm| wm.has_navigation_bar(display_id)))
    }
    fn lock_now(&self, _options: &rbabi_intent::Bundle) -> R<()> {
        Ok(())
    }
    fn is_safe_mode_enabled(&self) -> R<bool> {
        Ok(false)
    }
    fn clear_window_content_frame_stats(&self, _token: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn get_docked_stack_side(&self) -> R<i32> {
        Ok(DOCKED_INVALID)
    }
    fn register_pinned_task_listener(&self, _display_id: i32, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }

    // ---- keyboard shortcuts -----------------------------------------------------------------------------------------
    fn request_app_keyboard_shortcuts(&self, receiver: &SpIBinder, device_id: i32) -> R<()> {
        // Ask the focused window (`WindowManagerService.requestAppKeyboardShortcuts`).
        let focused = self.core.read(|wm| wm.focused_window(wm.top_focused_display()));
        if let Some(w) = focused {
            let b = lock(&self.core.reg).windows.get(&w).map(|r| r.binder.clone());
            if let Some(b) = b {
                let _ = WindowProxy::new(b).request_app_keyboard_shortcuts(receiver, device_id);
            }
        }
        Ok(())
    }
    fn request_ime_keyboard_shortcuts(&self, receiver: &SpIBinder, device_id: i32) -> R<()> {
        self.request_app_keyboard_shortcuts(receiver, device_id)
    }
    fn register_shortcut_key(&self, _shortcut_code: i64, _key_subscriber: &SpIBinder) -> R<()> {
        self.require(PERM_INTERNAL_SYSTEM_WINDOW)
    }
    fn is_global_key(&self, _key_code: i32) -> R<bool> {
        Ok(false)
    }

    // ---- insets ------------------------------------------------------------------------------------------------------------
    fn get_stable_insets(&self, display_id: i32, out_insets: &mut Rect) -> R<()> {
        let r = self.core.read(|wm| wm.get_stable_insets(display_id));
        *out_insets = convert::rect(&r);
        Ok(())
    }
    fn get_window_insets(&self, display_id: i32, token: &SpIBinder, out_insets_state: &mut WireInsetsState) -> R<()> {
        let t = token_id(token);
        let s = self.core.read(|wm| wm.get_insets_for_window_metrics(display_id, Some(t)));
        *out_insets_state = convert::insets_state(&s);
        Ok(())
    }
    fn get_possible_display_info(&self, display_id: i32) -> R<Vec<WireDisplayInfo>> {
        Ok(self.core.read(|wm| wm.get_possible_display_info(display_id)).iter().map(convert::display_info).collect())
    }
    fn set_display_window_insets_controller(&self, _display_id: i32, _controller: &SpIBinder) -> R<()> {
        // The Rubisco shell is the remote insets controller of every display (ShellHost).
        Ok(())
    }
    fn update_display_window_requested_visible_types(&self, _display_id: i32, _visible_types: i32, _mask: i32, _stats_token: Option<&ImeTrackerToken>) -> R<()> {
        Ok(())
    }
    fn update_display_window_animating_types(&self, _display_id: i32, _animating_types: i32, _stats_token: Option<&ImeTrackerToken>) -> R<()> {
        Ok(())
    }

    // ---- input consumers ---------------------------------------------------------------------------------------------------------
    fn create_input_consumer(&self, _token: &SpIBinder, _name: &str, _display_id: i32, _input_channel: &mut InputChannel) -> R<()> {
        self.require(PERM_INTERNAL_SYSTEM_WINDOW)
    }
    fn destroy_input_consumer(&self, _token: &SpIBinder, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn get_current_ime_touch_region(&self) -> R<Region> {
        Ok(Region::empty())
    }

    // ---- display listeners --------------------------------------------------------------------------------------------------------------
    fn register_display_fold_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_display_fold_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn register_display_window_listener(&self, listener: &SpIBinder) -> R<Vec<i32>> {
        lock(&self.core.reg).display_window_listeners.push(listener.clone());
        Ok(self.core.read(|wm| wm.get_display_ids(1000, true)))
    }
    fn unregister_display_window_listener(&self, listener: &SpIBinder) -> R<()> {
        lock(&self.core.reg).display_window_listeners.retain(|l| !l.ptr_eq(listener));
        Ok(())
    }

    // ---- tracing -----------------------------------------------------------------------------------------------------------------------------
    fn start_window_trace(&self) -> R<()> {
        Ok(())
    }
    fn stop_window_trace(&self) -> R<()> {
        Ok(())
    }
    fn save_window_trace_to_file(&self) -> R<()> {
        Ok(())
    }
    fn is_window_trace_enabled(&self) -> R<bool> {
        Ok(false)
    }
    fn start_transition_trace(&self) -> R<()> {
        Ok(())
    }
    fn stop_transition_trace(&self) -> R<()> {
        Ok(())
    }
    fn is_transition_trace_enabled(&self) -> R<bool> {
        Ok(false)
    }
    fn is_layer_tracing(&self) -> R<bool> {
        Ok(false)
    }
    fn set_layer_tracing(&self, _enabled: bool) -> R<()> {
        Ok(())
    }
    fn set_layer_tracing_flags(&self, _flags: i32) -> R<()> {
        Ok(())
    }
    fn set_active_transaction_tracing(&self, _active: bool) -> R<()> {
        Ok(())
    }

    // ---- per-display policy -------------------------------------------------------------------------------------------------------------------------
    fn get_windowing_mode(&self, _display_id: i32) -> R<i32> {
        Ok(WINDOWING_MODE_FULLSCREEN)
    }
    fn set_windowing_mode(&self, _display_id: i32, _mode: i32) -> R<()> {
        Ok(())
    }
    fn get_remove_content_mode(&self, _display_id: i32) -> R<i32> {
        Ok(REMOVE_CONTENT_MODE_UNDEFINED)
    }
    fn set_remove_content_mode(&self, _display_id: i32, _mode: i32) -> R<()> {
        Ok(())
    }
    fn should_show_with_insecure_keyguard(&self, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn set_should_show_with_insecure_keyguard(&self, _display_id: i32, _should_show: bool) -> R<()> {
        Ok(())
    }
    fn should_show_system_decors(&self, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn is_eligible_for_desktop_mode(&self, _display_id: i32) -> R<bool> {
        Ok(false)
    }
    fn get_display_ime_policy(&self, display_id: i32) -> R<i32> {
        Ok(self.core.read(|wm| wm.get_display_ime_policy(display_id)))
    }
    fn set_display_ime_policy(&self, _display_id: i32, _ime_policy: i32) -> R<()> {
        Ok(())
    }
    fn on_notification_shade_expanded(&self, _token: &SpIBinder, _expanded: bool) -> R<()> {
        Ok(())
    }
    fn sync_input_transactions(&self, _wait_for_animations: bool) -> R<()> {
        Ok(())
    }
    fn mirror_display(&self, _display_id: i32, _out_surface_control: &mut SurfaceControl) -> R<bool> {
        Ok(false)
    }
    fn show_global_actions(&self) -> R<()> {
        Ok(())
    }
    fn request_scroll_capture(&self, _display_id: i32, _behind_client: &SpIBinder, _task_id: i32, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn hold_lock(&self, _token: &SpIBinder, _duration_ms: i32) -> R<()> {
        Ok(())
    }
    fn get_supported_display_hash_algorithms(&self) -> R<Vec<String>> {
        Ok(Vec::new())
    }
    fn set_display_hash_throttling_enabled(&self, _enable: bool) -> R<()> {
        Ok(())
    }

    // ---- window contexts -----------------------------------------------------------------------------------------------------------------------------------
    fn attach_window_context_to_display_area(&self, _app_thread: &SpIBinder, _client_token: &SpIBinder, _type: i32, display_id: i32, _options: Option<&rbabi_intent::Bundle>) -> R<Option<WindowContextInfo<rbabi_app::Configuration>>> {
        Ok(self.ctx_info(display_id))
    }
    fn attach_window_context_to_window_token(&self, _app_thread: &SpIBinder, _client_token: &SpIBinder, _token: &SpIBinder) -> R<Option<WindowContextInfo<rbabi_app::Configuration>>> {
        Ok(self.ctx_info(0))
    }
    fn attach_window_context_to_display_content(&self, _app_thread: &SpIBinder, _client_token: &SpIBinder, display_id: i32) -> R<Option<WindowContextInfo<rbabi_app::Configuration>>> {
        Ok(self.ctx_info(display_id))
    }
    fn detach_window_context(&self, _client_token: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn reparent_window_context_to_display_area(&self, _app_thread: &SpIBinder, _client_token: &SpIBinder, _display_id: i32) -> R<bool> {
        Ok(true)
    }

    // ---- blur, snapshots, letterbox, misc --------------------------------------------------------------------------------------------------------------------
    fn register_cross_window_blur_enabled_listener(&self, _listener: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn unregister_cross_window_blur_enabled_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn is_task_snapshot_supported(&self) -> R<bool> {
        Ok(false)
    }
    fn get_ime_display_id(&self) -> R<i32> {
        Ok(0)
    }
    fn set_task_snapshot_enabled(&self, _enabled: bool) -> R<()> {
        Ok(())
    }
    fn register_task_fps_callback(&self, _task_id: i32, _callback: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_task_fps_callback(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_recents_app_behind_system_bars(&self, _behind_system_bars: bool) -> R<()> {
        Ok(())
    }
    fn get_letterbox_background_color_in_argb(&self) -> R<i32> {
        Ok(LETTERBOX_BLACK)
    }
    fn is_letterbox_background_multi_colored(&self) -> R<bool> {
        Ok(false)
    }
    fn add_to_surface_sync_group(&self, _sync_group_token: &SpIBinder, _parent_sync_group_merge: bool, _completed_listener: Option<&SpIBinder>, _result: &mut rbifaces::r#gen::android::window::add_to_surface_sync_group_result::AddToSurfaceSyncGroupResult) -> R<bool> {
        Ok(false)
    }
    fn mark_surface_sync_group_ready(&self, _sync_group_token: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn notify_screenshot_listeners(&self, _display_id: i32) -> R<Vec<rbabi_intent::ComponentName>> {
        Ok(Vec::new())
    }
    fn replace_content_on_display(&self, _display_id: i32, _sc: &SurfaceControl) -> R<bool> {
        Ok(false)
    }
    fn unregister_trusted_presentation_listener(&self, _listener: &SpIBinder, _id: i32) -> R<()> {
        Ok(())
    }
    fn register_screen_recording_callback(&self, _callback: &SpIBinder) -> R<bool> {
        Ok(false)
    }
    fn unregister_screen_recording_callback(&self, _callback: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_global_drag_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
}
