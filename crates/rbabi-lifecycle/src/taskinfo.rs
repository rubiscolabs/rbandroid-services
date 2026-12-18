//! The task descriptions `IActivityTaskManager` returns and `ITaskStackListener` receives:
//! `ActivityManager.RunningTaskInfo`, `RecentTaskInfo`, `ActivityTaskManager.RootTaskInfo` (all
//! `TaskInfo` subclasses) and their parts, plus `ActivityManager.TaskDescription`, `WaitResult`.
//!
//! Source (Android 16 QPR2, `frameworks/base/core/java/android/`): `app/TaskInfo.java:420-540`
//! (`readTaskFromParcel` / `writeTaskToParcel`), `app/ActivityManager.java:2593-2650`
//! (`TaskDescription`), `:2793-2806` (`RecentTaskInfo`), `:2980-2995` (`RunningTaskInfo`),
//! `app/ActivityTaskManager.java:526-600` (`RootTaskInfo`), `app/AppCompatTaskInfo.java:209-230`,
//! `app/CameraCompatTaskInfo.java:141-153`, `window/WindowContainerToken.java`,
//! `content/LocusId.java`, `app/WaitResult.java:31-55`, `graphics/drawable/Icon.java:1101-1176`.
//!
//! `TaskInfo` has no aconfig-gated branch in its parcel code. Fields that exist in the class but are
//! not parceled (`isInteractivePictureInPicture`) are not modelled.

use rbabi_app::{ActivityInfo, Configuration};
use rbabi_base::{Point, Rect};
use rbabi_intent::{ComponentName, Intent, Uri};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

// ---- WindowContainerToken ---------------------------------------------------------------------

/// `android.window.WindowContainerToken`: a single strong binder (`IWindowContainerToken`). It is
/// non-null in a `TaskInfo` (the Java `writeToParcel` dereferences it).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowContainerToken(pub BinderRef);

impl Parcelable for WindowContainerToken {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_binder(p, Some(&self.0));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        // `IWindowContainerToken.Stub.asInterface(null)` is null; the TaskInfo then holds a broken token
        // but parsing succeeds. We require a binder (the server always sends one).
        Ok(WindowContainerToken(read_binder_nn(p)?))
    }
}

/// `android.content.LocusId`: `writeString(mId)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocusId(pub String);

impl Parcelable for LocusId {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(Some(&self.0));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(LocusId(p.read_string16()?.unwrap_or_default()))
    }
}

/// `android.app.CameraCompatTaskInfo`: cameraCompatMode, displayRotation (int32 each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraCompatTaskInfo {
    pub camera_compat_mode: i32,
    pub display_rotation: i32,
}

impl Default for CameraCompatTaskInfo {
    /// `CameraCompatTaskInfo.create()`: `CAMERA_COMPAT_UNSPECIFIED` (0), `ROTATION_UNDEFINED` (-1).
    fn default() -> Self {
        CameraCompatTaskInfo { camera_compat_mode: 0, display_rotation: -1 }
    }
}

impl Parcelable for CameraCompatTaskInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.camera_compat_mode);
        p.write_i32(self.display_rotation);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(CameraCompatTaskInfo { camera_compat_mode: p.read_i32()?, display_rotation: p.read_i32()? })
    }
}

/// `android.app.AppCompatTaskInfo` (`AppCompatTaskInfo.java:209-230`): `mTopActivityFlags`,
/// letterbox vertical/horizontal position, width, height (int32 each, `-1` = unset), typed
/// `topActivityAppBounds`, typed `topActivityLetterboxBounds`, typed `CameraCompatTaskInfo`,
/// `topNonResizableActivityAspectRatio` (float, `-1` = unset).
#[derive(Debug, Clone, PartialEq)]
pub struct AppCompatTaskInfo {
    pub top_activity_flags: i32,
    pub letterbox_vertical_position: i32,
    pub letterbox_horizontal_position: i32,
    pub letterbox_width: i32,
    pub letterbox_height: i32,
    pub top_activity_app_bounds: Rect,
    pub top_activity_letterbox_bounds: Option<Rect>,
    pub camera_compat_task_info: Option<CameraCompatTaskInfo>,
    pub top_non_resizable_activity_aspect_ratio: f32,
}

impl Default for AppCompatTaskInfo {
    /// `AppCompatTaskInfo.create()`.
    fn default() -> Self {
        AppCompatTaskInfo {
            top_activity_flags: 0,
            letterbox_vertical_position: -1,
            letterbox_horizontal_position: -1,
            letterbox_width: -1,
            letterbox_height: -1,
            top_activity_app_bounds: Rect::default(),
            top_activity_letterbox_bounds: None,
            camera_compat_task_info: Some(CameraCompatTaskInfo::default()),
            top_non_resizable_activity_aspect_ratio: -1.0,
        }
    }
}

impl Parcelable for AppCompatTaskInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.top_activity_flags);
        p.write_i32(self.letterbox_vertical_position);
        p.write_i32(self.letterbox_horizontal_position);
        p.write_i32(self.letterbox_width);
        p.write_i32(self.letterbox_height);
        typed(p, Some(&self.top_activity_app_bounds));
        typed(p, self.top_activity_letterbox_bounds.as_ref());
        typed(p, self.camera_compat_task_info.as_ref());
        p.write_f32(self.top_non_resizable_activity_aspect_ratio);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(AppCompatTaskInfo {
            top_activity_flags: p.read_i32()?,
            letterbox_vertical_position: p.read_i32()?,
            letterbox_horizontal_position: p.read_i32()?,
            letterbox_width: p.read_i32()?,
            letterbox_height: p.read_i32()?,
            top_activity_app_bounds: read_typed_nn(p)?,
            top_activity_letterbox_bounds: read_typed(p)?,
            camera_compat_task_info: read_typed(p)?,
            top_non_resizable_activity_aspect_ratio: p.read_f32()?,
        })
    }
}

// ---- PictureInPictureParams -------------------------------------------------------------------

/// `android.app.RemoteAction` (`RemoteAction.java:43-50` read, `:155-162` write): an `Icon`, two `CharSequence`s (`TextUtils`
/// form: kind int32 + String8), the action's `PendingIntent` (one strong binder) and two booleans.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteAction {
    pub icon: rbabi_notif::icon::Icon,
    pub title: String,
    pub content_description: String,
    /// `None`: a null `PendingIntent` (the creator returns null for a null binder).
    pub action_intent: Option<BinderRef>,
    pub enabled: bool,
    pub should_show_icon: bool,
}

impl RemoteAction {
    fn write(&self, p: &mut Parcel) {
        self.icon.write(p).expect("Icon.writeToParcel");
        rbabi_app::util::write_char_sequence(p, Some(&self.title));
        rbabi_app::util::write_char_sequence(p, Some(&self.content_description));
        write_binder(p, self.action_intent.as_ref());
        p.write_bool(self.enabled);
        p.write_bool(self.should_show_icon);
    }
    fn read(p: &mut Parcel) -> PResult<RemoteAction> {
        let icon = rbabi_notif::icon::Icon::read(p).map_err(|_| BAD_TYPE)?;
        Ok(RemoteAction {
            icon,
            title: rbabi_app::util::read_char_sequence(p)?.unwrap_or_default(),
            content_description: rbabi_app::util::read_char_sequence(p)?.unwrap_or_default(),
            action_intent: read_binder(p)?,
            enabled: p.read_bool()?,
            should_show_icon: p.read_bool()?,
        })
    }
}

/// `android.app.PictureInPictureParams` (`PictureInPictureParams.java:350-376` read, `:714-762` write): each optional
/// field is `int32 1 + value` or `int32 0`.
///
/// Order: aspectRatio (`Rational`: num, den), expandedAspectRatio, user actions (`1` + `writeTypedList`: count, then
/// `int32 1` + [`RemoteAction`] each), typed close action (`int32 1` + action | `0`), sourceRectHint (`1` + Rect),
/// autoEnterEnabled (`1` + boolean), seamlessResizeEnabled, title (`1` + CharSequence), subtitle, isLaunchIntoPip.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PictureInPictureParams {
    pub aspect_ratio: Option<(i32, i32)>,
    pub expanded_aspect_ratio: Option<(i32, i32)>,
    /// `None` = never set (`int32 0`); `Some(vec![])` = set to no actions.
    pub actions: Option<Vec<RemoteAction>>,
    pub close_action: Option<RemoteAction>,
    pub source_rect_hint: Option<Rect>,
    pub auto_enter_enabled: Option<bool>,
    pub seamless_resize_enabled: Option<bool>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub is_launch_into_pip: Option<bool>,
}

impl rbabi_intent::value::NamedParcelable for PictureInPictureParams {
    const CLASS_NAME: &'static str = "android.app.PictureInPictureParams";
}

fn write_rational(p: &mut Parcel, r: Option<(i32, i32)>) {
    match r {
        Some((n, d)) => {
            p.write_i32(1);
            p.write_i32(n);
            p.write_i32(d);
        }
        None => p.write_i32(0),
    }
}
fn read_rational(p: &mut Parcel) -> PResult<Option<(i32, i32)>> {
    Ok(if p.read_i32()? != 0 { Some((p.read_i32()?, p.read_i32()?)) } else { None })
}
fn write_opt_bool(p: &mut Parcel, b: Option<bool>) {
    match b {
        Some(b) => {
            p.write_i32(1);
            p.write_bool(b);
        }
        None => p.write_i32(0),
    }
}
fn read_opt_bool(p: &mut Parcel) -> PResult<Option<bool>> {
    Ok(if p.read_i32()? != 0 { Some(p.read_bool()?) } else { None })
}

impl Parcelable for PictureInPictureParams {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_rational(p, self.aspect_ratio);
        write_rational(p, self.expanded_aspect_ratio);
        match &self.actions {
            Some(list) => {
                p.write_i32(1);
                p.write_i32(list.len() as i32); // writeTypedList: count, then writeTypedObject each
                for a in list {
                    p.write_i32(1);
                    a.write(p);
                }
            }
            None => p.write_i32(0),
        }
        match &self.close_action {
            Some(a) => {
                p.write_i32(1);
                a.write(p);
            }
            None => p.write_i32(0), // writeTypedObject(null)
        }
        match &self.source_rect_hint {
            Some(r) => {
                p.write_i32(1);
                r.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        write_opt_bool(p, self.auto_enter_enabled);
        write_opt_bool(p, self.seamless_resize_enabled);
        write_flagged_char_sequence(p, self.title.as_deref());
        write_flagged_char_sequence(p, self.subtitle.as_deref());
        write_opt_bool(p, self.is_launch_into_pip);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let aspect_ratio = read_rational(p)?;
        let expanded_aspect_ratio = read_rational(p)?;
        let actions = if p.read_i32()? != 0 {
            // `readTypedList`: count (-1 / 0 = empty), each element `readTypedObject`
            let n = p.read_i32()?;
            let n = if n <= 0 { 0 } else { rbabi_app::util::check_count(p, n, 8)? };
            let mut v = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                if p.read_i32()? != 0 {
                    v.push(RemoteAction::read(p)?);
                }
            }
            Some(v)
        } else {
            None
        };
        let close_action = if p.read_i32()? != 0 { Some(RemoteAction::read(p)?) } else { None };
        Ok(PictureInPictureParams {
            aspect_ratio,
            expanded_aspect_ratio,
            actions,
            close_action,
            source_rect_hint: if p.read_i32()? != 0 { Some(Rect::read_from_parcel(p)?) } else { None },
            auto_enter_enabled: read_opt_bool(p)?,
            seamless_resize_enabled: read_opt_bool(p)?,
            title: read_flagged_char_sequence(p)?,
            subtitle: read_flagged_char_sequence(p)?,
            is_launch_into_pip: read_opt_bool(p)?,
        })
    }
}

// ---- TaskDescription --------------------------------------------------------------------------

/// The `android.graphics.drawable.Icon` of a `TaskDescription` (`Icon.java:1101-1176`): type int32,
/// the type's data, tint (`int32 0/1`, a `ColorStateList` is refused), blend mode int32.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskIcon {
    /// `TYPE_RESOURCE` (2): package String16, resId, useMonochrome boolean, insetScale float.
    Resource { package: Option<String>, res_id: i32, use_monochrome: bool, inset_scale: f32, blend_mode: i32 },
    /// `TYPE_URI` (4) / `TYPE_URI_ADAPTIVE_BITMAP` (6): the URI string.
    Uri { adaptive: bool, uri: Option<String>, blend_mode: i32 },
    /// `TYPE_BITMAP` (1), `TYPE_ADAPTIVE_BITMAP` (5) or `TYPE_DATA` (3): the payload (an ashmem
    /// `Bitmap`, a blob) is not decoded and the rest of the parcel cannot be located.
    Unparsed { icon_type: i32 },
}

/// `ActivityManager.TaskDescription` (`ActivityManager.java:2593-2650`).
///
/// ```text
/// int32 1 + String16 label | int32 0
/// int32 1 + Icon | int32 0
/// colorPrimary, colorBackground, statusBarColor, navigationBarColor, systemBarsAppearance,
/// topOpaqueSystemBarsAppearance (int32), ensureStatusBarContrastWhenTransparent,
/// ensureNavigationBarContrastWhenTransparent (boolean), resizeMode, minWidth, minHeight (int32),
/// int32 1 + String16 iconFilename | int32 0, colorBackgroundFloating (int32)
/// ```
///
/// `partial` is true when the icon was a bitmap: everything after it (the colors...) is then not
/// available and keeps its default.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskDescription {
    pub label: Option<String>,
    pub icon: Option<TaskIcon>,
    pub color_primary: i32,
    pub color_background: i32,
    pub status_bar_color: i32,
    pub navigation_bar_color: i32,
    pub system_bars_appearance: i32,
    pub top_opaque_system_bars_appearance: i32,
    pub ensure_status_bar_contrast_when_transparent: bool,
    pub ensure_navigation_bar_contrast_when_transparent: bool,
    pub resize_mode: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub icon_filename: Option<String>,
    pub color_background_floating: i32,
    pub partial: bool,
}

impl TaskDescription {
    fn write_icon(p: &mut Parcel, ic: &TaskIcon) {
        match ic {
            TaskIcon::Resource { package, res_id, use_monochrome, inset_scale, blend_mode } => {
                p.write_i32(2);
                p.write_string16(package.as_deref());
                p.write_i32(*res_id);
                p.write_bool(*use_monochrome);
                p.write_f32(*inset_scale);
                p.write_i32(0); // no tint list
                p.write_i32(*blend_mode);
            }
            TaskIcon::Uri { adaptive, uri, blend_mode } => {
                p.write_i32(if *adaptive { 6 } else { 4 });
                p.write_string16(uri.as_deref());
                p.write_i32(0);
                p.write_i32(*blend_mode);
            }
            TaskIcon::Unparsed { .. } => panic!("an unparsed Icon cannot be written"),
        }
    }

    fn read_icon(p: &mut Parcel) -> PResult<TaskIcon> {
        let t = p.read_i32()?;
        match t {
            2 => {
                let package = p.read_string16()?;
                let res_id = p.read_i32()?;
                let use_monochrome = p.read_bool()?;
                let inset_scale = p.read_f32()?;
                if p.read_i32()? == 1 {
                    return Ok(TaskIcon::Unparsed { icon_type: t }); // ColorStateList tint
                }
                Ok(TaskIcon::Resource { package, res_id, use_monochrome, inset_scale, blend_mode: p.read_i32()? })
            }
            4 | 6 => {
                let uri = p.read_string16()?;
                if p.read_i32()? == 1 {
                    return Ok(TaskIcon::Unparsed { icon_type: t });
                }
                Ok(TaskIcon::Uri { adaptive: t == 6, uri, blend_mode: p.read_i32()? })
            }
            _ => Ok(TaskIcon::Unparsed { icon_type: t }),
        }
    }
}

impl Parcelable for TaskDescription {
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.label {
            Some(l) => {
                p.write_i32(1);
                p.write_string16(Some(l));
            }
            None => p.write_i32(0),
        }
        match &self.icon {
            // an icon the reader could not decode (a Bitmap, a tint list) cannot be written back: it is dropped (as `TaskDescription.writeToParcel`
            // does for an icon that is gone) instead of panicking in the binder thread, which answered DEAD_OBJECT to `getRecentTasks` for good
            Some(ic) if !matches!(ic, TaskIcon::Unparsed { .. }) => {
                p.write_i32(1);
                Self::write_icon(p, ic);
            }
            _ => p.write_i32(0),
        }
        p.write_i32(self.color_primary);
        p.write_i32(self.color_background);
        p.write_i32(self.status_bar_color);
        p.write_i32(self.navigation_bar_color);
        p.write_i32(self.system_bars_appearance);
        p.write_i32(self.top_opaque_system_bars_appearance);
        p.write_bool(self.ensure_status_bar_contrast_when_transparent);
        p.write_bool(self.ensure_navigation_bar_contrast_when_transparent);
        p.write_i32(self.resize_mode);
        p.write_i32(self.min_width);
        p.write_i32(self.min_height);
        match &self.icon_filename {
            Some(f) => {
                p.write_i32(1);
                p.write_string16(Some(f));
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.color_background_floating);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut t = TaskDescription::default();
        if p.read_i32()? > 0 {
            t.label = p.read_string16()?;
        }
        if p.read_i32()? > 0 {
            let ic = Self::read_icon(p)?;
            let unparsed = matches!(ic, TaskIcon::Unparsed { .. });
            t.icon = Some(ic);
            if unparsed {
                t.partial = true;
                return Ok(t);
            }
        }
        t.color_primary = p.read_i32()?;
        t.color_background = p.read_i32()?;
        t.status_bar_color = p.read_i32()?;
        t.navigation_bar_color = p.read_i32()?;
        t.system_bars_appearance = p.read_i32()?;
        t.top_opaque_system_bars_appearance = p.read_i32()?;
        t.ensure_status_bar_contrast_when_transparent = p.read_bool()?;
        t.ensure_navigation_bar_contrast_when_transparent = p.read_bool()?;
        t.resize_mode = p.read_i32()?;
        t.min_width = p.read_i32()?;
        t.min_height = p.read_i32()?;
        if p.read_i32()? > 0 {
            t.icon_filename = p.read_string16()?;
        }
        t.color_background_floating = p.read_i32()?;
        Ok(t)
    }
}

// ---- TaskInfo ---------------------------------------------------------------------------------

/// `TaskInfo.PROPERTY_VALUE_UNSET`.
pub const PROPERTY_VALUE_UNSET: i32 = -1;
/// `DisplayAreaOrganizer.FEATURE_UNDEFINED`.
pub const FEATURE_UNDEFINED: i32 = -1;
/// `WindowConfiguration.ACTIVITY_TYPE_*` (the type of the top activity).
pub const ACTIVITY_TYPE_STANDARD: i32 = 1;

/// `android.app.TaskInfo` (the common part of `RunningTaskInfo`, `RecentTaskInfo`,
/// `RootTaskInfo`), field by field in `writeTaskToParcel` order.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskInfo {
    pub user_id: i32,
    pub task_id: i32,
    pub effective_uid: i32,
    pub display_id: i32,
    pub is_running: bool,
    /// `baseIntent` (`@NonNull` in the Java class; the server may send null for a task that has none).
    pub base_intent: Option<Intent>,
    pub base_activity: Option<ComponentName>,
    pub top_activity: Option<ComponentName>,
    pub orig_activity: Option<ComponentName>,
    pub real_activity: Option<ComponentName>,
    pub num_activities: i32,
    pub last_active_time: i64,
    pub task_description: Option<TaskDescription>,
    pub supports_multi_window: bool,
    pub resize_mode: i32,
    pub configuration: Configuration,
    pub token: WindowContainerToken,
    pub top_activity_type: i32,
    pub picture_in_picture_params: Option<PictureInPictureParams>,
    pub should_dock_big_overlays: bool,
    pub launch_into_pip_host_task_id: i32,
    pub last_parent_task_id_before_pip: i32,
    pub display_cutout_insets: Option<Rect>,
    pub top_activity_info: Option<ActivityInfo>,
    pub is_resizeable: bool,
    pub min_width: i32,
    pub min_height: i32,
    pub default_min_size: i32,
    pub launch_cookies: Vec<BinderRef>,
    pub position_in_parent: Option<Point>,
    pub parent_task_id: i32,
    pub is_focused: bool,
    pub is_visible: bool,
    pub is_visible_requested: bool,
    pub is_top_activity_no_display: bool,
    pub is_sleeping: bool,
    pub top_activity_locus_id: Option<LocusId>,
    pub display_area_feature_id: i32,
    pub is_top_activity_transparent: bool,
    pub is_activity_stack_transparent: bool,
    pub last_non_fullscreen_bounds: Option<Rect>,
    pub captured_link: Option<Uri>,
    pub captured_link_timestamp: i64,
    pub requested_visible_types: i32,
    pub top_activity_request_open_in_browser_education_timestamp: i64,
    pub app_compat_task_info: AppCompatTaskInfo,
    pub top_activity_main_window_frame: Option<Rect>,
    pub is_app_bubble: bool,
}

impl TaskInfo {
    /// `new TaskInfo()`: Java's field defaults (zero/false/null; `displayAreaFeatureId = FEATURE_UNDEFINED`, an
    /// `AppCompatTaskInfo.create()`, no launch cookies) with the given id and token. `Task.fillTaskInfo` then sets
    /// the ids it knows (`parentTaskId = -1` for a root task, ...): that is the adapter's job.
    pub fn new(task_id: i32, token: BinderRef) -> Self {
        TaskInfo {
            user_id: 0,
            task_id,
            effective_uid: 0,
            display_id: 0,
            is_running: false,
            base_intent: None,
            base_activity: None,
            top_activity: None,
            orig_activity: None,
            real_activity: None,
            num_activities: 0,
            last_active_time: 0,
            task_description: None,
            supports_multi_window: false,
            resize_mode: 0,
            configuration: Configuration::default(),
            token: WindowContainerToken(token),
            top_activity_type: 0,
            picture_in_picture_params: None,
            should_dock_big_overlays: false,
            launch_into_pip_host_task_id: 0,
            last_parent_task_id_before_pip: 0,
            display_cutout_insets: None,
            top_activity_info: None,
            is_resizeable: false,
            min_width: 0,
            min_height: 0,
            default_min_size: 0,
            launch_cookies: Vec::new(),
            position_in_parent: None,
            parent_task_id: 0,
            is_focused: false,
            is_visible: false,
            is_visible_requested: false,
            is_top_activity_no_display: false,
            is_sleeping: false,
            top_activity_locus_id: None,
            display_area_feature_id: FEATURE_UNDEFINED,
            is_top_activity_transparent: false,
            is_activity_stack_transparent: false,
            last_non_fullscreen_bounds: None,
            captured_link: None,
            captured_link_timestamp: 0,
            requested_visible_types: 0,
            top_activity_request_open_in_browser_education_timestamp: 0,
            app_compat_task_info: AppCompatTaskInfo::default(),
            top_activity_main_window_frame: None,
            is_app_bubble: false,
        }
    }

    /// `TaskInfo.writeTaskToParcel`.
    pub fn write_task(&self, p: &mut Parcel) {
        p.write_i32(self.user_id);
        p.write_i32(self.task_id);
        p.write_i32(self.effective_uid);
        p.write_i32(self.display_id);
        p.write_bool(self.is_running);
        typed(p, self.base_intent.as_ref());
        write_component_nullable(p, self.base_activity.as_ref());
        write_component_nullable(p, self.top_activity.as_ref());
        write_component_nullable(p, self.orig_activity.as_ref());
        write_component_nullable(p, self.real_activity.as_ref());
        p.write_i32(self.num_activities);
        p.write_i64(self.last_active_time);
        typed(p, self.task_description.as_ref());
        p.write_bool(self.supports_multi_window);
        p.write_i32(self.resize_mode);
        self.configuration.write_to_parcel(p);
        self.token.write_to_parcel(p);
        p.write_i32(self.top_activity_type);
        typed(p, self.picture_in_picture_params.as_ref());
        p.write_bool(self.should_dock_big_overlays);
        p.write_i32(self.launch_into_pip_host_task_id);
        p.write_i32(self.last_parent_task_id_before_pip);
        typed(p, self.display_cutout_insets.as_ref());
        typed(p, self.top_activity_info.as_ref());
        p.write_bool(self.is_resizeable);
        p.write_i32(self.min_width);
        p.write_i32(self.min_height);
        p.write_i32(self.default_min_size);
        write_binder_list(p, &self.launch_cookies);
        typed(p, self.position_in_parent.as_ref());
        p.write_i32(self.parent_task_id);
        p.write_bool(self.is_focused);
        p.write_bool(self.is_visible);
        p.write_bool(self.is_visible_requested);
        p.write_bool(self.is_top_activity_no_display);
        p.write_bool(self.is_sleeping);
        typed(p, self.top_activity_locus_id.as_ref());
        p.write_i32(self.display_area_feature_id);
        p.write_bool(self.is_top_activity_transparent);
        p.write_bool(self.is_activity_stack_transparent);
        typed(p, self.last_non_fullscreen_bounds.as_ref());
        typed(p, self.captured_link.as_ref());
        p.write_i64(self.captured_link_timestamp);
        p.write_i32(self.requested_visible_types);
        p.write_i64(self.top_activity_request_open_in_browser_education_timestamp);
        typed(p, Some(&self.app_compat_task_info));
        typed(p, self.top_activity_main_window_frame.as_ref());
        p.write_bool(self.is_app_bubble);
    }

    /// `TaskInfo.readTaskFromParcel`.
    pub fn read_task(p: &mut Parcel) -> PResult<TaskInfo> {
        let user_id = p.read_i32()?;
        let task_id = p.read_i32()?;
        let effective_uid = p.read_i32()?;
        let display_id = p.read_i32()?;
        let is_running = p.read_bool()?;
        let base_intent = read_typed::<Intent>(p)?;
        let base_activity = read_component_nullable(p)?;
        let top_activity = read_component_nullable(p)?;
        let orig_activity = read_component_nullable(p)?;
        let real_activity = read_component_nullable(p)?;
        let num_activities = p.read_i32()?;
        let last_active_time = p.read_i64()?;
        let task_description = read_typed::<TaskDescription>(p)?;
        let supports_multi_window = p.read_bool()?;
        let resize_mode = p.read_i32()?;
        let configuration = Configuration::read_from_parcel(p)?;
        let token = WindowContainerToken::read_from_parcel(p)?;
        Ok(TaskInfo {
            user_id,
            task_id,
            effective_uid,
            display_id,
            is_running,
            base_intent,
            base_activity,
            top_activity,
            orig_activity,
            real_activity,
            num_activities,
            last_active_time,
            task_description,
            supports_multi_window,
            resize_mode,
            configuration,
            token,
            top_activity_type: p.read_i32()?,
            picture_in_picture_params: read_typed(p)?,
            should_dock_big_overlays: p.read_bool()?,
            launch_into_pip_host_task_id: p.read_i32()?,
            last_parent_task_id_before_pip: p.read_i32()?,
            display_cutout_insets: read_typed(p)?,
            top_activity_info: read_typed(p)?,
            is_resizeable: p.read_bool()?,
            min_width: p.read_i32()?,
            min_height: p.read_i32()?,
            default_min_size: p.read_i32()?,
            launch_cookies: read_binder_list(p)?,
            position_in_parent: read_typed(p)?,
            parent_task_id: p.read_i32()?,
            is_focused: p.read_bool()?,
            is_visible: p.read_bool()?,
            is_visible_requested: p.read_bool()?,
            is_top_activity_no_display: p.read_bool()?,
            is_sleeping: p.read_bool()?,
            top_activity_locus_id: read_typed(p)?,
            display_area_feature_id: p.read_i32()?,
            is_top_activity_transparent: p.read_bool()?,
            is_activity_stack_transparent: p.read_bool()?,
            last_non_fullscreen_bounds: read_typed(p)?,
            captured_link: read_typed(p)?,
            captured_link_timestamp: p.read_i64()?,
            requested_visible_types: p.read_i32()?,
            top_activity_request_open_in_browser_education_timestamp: p.read_i64()?,
            app_compat_task_info: read_typed_nn(p)?,
            top_activity_main_window_frame: read_typed(p)?,
            is_app_bubble: p.read_bool()?,
        })
    }
}

/// `ActivityManager.RunningTaskInfo`: `writeInt(id)` then the task. (`id` is the deprecated alias of `taskId`.)
#[derive(Debug, Clone, PartialEq)]
pub struct RunningTaskInfo {
    pub id: i32,
    pub task: TaskInfo,
}

impl Parcelable for RunningTaskInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        self.task.write_task(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RunningTaskInfo { id: p.read_i32()?, task: TaskInfo::read_task(p)? })
    }
}

impl RunningTaskInfo {
    pub const CLASS_NAME: &'static str = "android.app.ActivityManager$RunningTaskInfo";
    pub fn new(task: TaskInfo) -> Self {
        RunningTaskInfo { id: task.task_id, task }
    }
}

/// `ActivityManager.RecentTaskInfo`: `writeInt(id)`, `writeInt(persistentId)`, then the task.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentTaskInfo {
    pub id: i32,
    pub persistent_id: i32,
    pub task: TaskInfo,
}

impl Parcelable for RecentTaskInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.id);
        p.write_i32(self.persistent_id);
        self.task.write_task(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RecentTaskInfo { id: p.read_i32()?, persistent_id: p.read_i32()?, task: TaskInfo::read_task(p)? })
    }
}

impl RecentTaskInfo {
    pub const CLASS_NAME: &'static str = "android.app.ActivityManager$RecentTaskInfo";
    /// `id` is the task id of a running task and -1 for a task that is not running (`RecentTasks.createRecentTaskInfo`);
    /// `persistentId` is always the task id.
    pub fn new(task: TaskInfo) -> Self {
        RecentTaskInfo { id: if task.is_running { task.task_id } else { -1 }, persistent_id: task.task_id, task }
    }
}

impl rbabi_intent::NamedParcelable for RecentTaskInfo {
    const CLASS_NAME: &'static str = RecentTaskInfo::CLASS_NAME;
}
impl rbabi_intent::NamedParcelable for RunningTaskInfo {
    const CLASS_NAME: &'static str = RunningTaskInfo::CLASS_NAME;
}

/// `ActivityTaskManager.RootTaskInfo` (`ActivityTaskManager.java:535-560`): typed `bounds`, int
/// array childTaskIds, String array childTaskNames, typed array of Rect childTaskBounds, int array
/// childTaskUserIds, `writeInt(visible)`, `writeInt(position)`, then the task.
#[derive(Debug, Clone, PartialEq)]
pub struct RootTaskInfo {
    pub bounds: Rect,
    pub child_task_ids: Vec<i32>,
    pub child_task_names: Vec<String>,
    pub child_task_bounds: Vec<Rect>,
    pub child_task_user_ids: Vec<i32>,
    pub visible: bool,
    pub position: i32,
    pub task: TaskInfo,
}

impl Parcelable for RootTaskInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        typed(p, Some(&self.bounds));
        write_ints(p, Some(&self.child_task_ids));
        write_strings(p, Some(&self.child_task_names));
        rbbinder::parcelable::write_typed_list(p, Some(&self.child_task_bounds));
        write_ints(p, Some(&self.child_task_user_ids));
        p.write_i32(self.visible as i32);
        p.write_i32(self.position);
        self.task.write_task(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(RootTaskInfo {
            bounds: read_typed_nn(p)?,
            child_task_ids: p.read_i32_array()?.unwrap_or_default(),
            child_task_names: read_strings(p)?.unwrap_or_default(),
            child_task_bounds: rbbinder::parcelable::read_typed_list(p)?.unwrap_or_default(),
            child_task_user_ids: p.read_i32_array()?.unwrap_or_default(),
            visible: p.read_i32()? > 0,
            position: p.read_i32()?,
            task: TaskInfo::read_task(p)?,
        })
    }
}

/// `android.app.WaitResult` (`WaitResult.java:31-55`): result, `writeInt(timeout)`, nullable
/// ComponentName (`ComponentName.writeToParcel(who, dest)`), totalTime (long), launchState.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaitResult {
    pub result: i32,
    pub timeout: bool,
    pub who: Option<ComponentName>,
    pub total_time: i64,
    pub launch_state: i32,
}

impl WaitResult {
    pub const LAUNCH_STATE_UNKNOWN: i32 = 0;
    pub const LAUNCH_STATE_COLD: i32 = 1;
    pub const LAUNCH_STATE_WARM: i32 = 2;
    pub const LAUNCH_STATE_HOT: i32 = 3;
}

impl Parcelable for WaitResult {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.result);
        p.write_i32(self.timeout as i32);
        write_component_nullable(p, self.who.as_ref());
        p.write_i64(self.total_time);
        p.write_i32(self.launch_state);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WaitResult {
            result: p.read_i32()?,
            timeout: p.read_i32()? != 0,
            who: read_component_nullable(p)?,
            total_time: p.read_i64()?,
            launch_state: p.read_i32()?,
        })
    }
}

