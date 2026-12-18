//! `android.app.ActivityOptions` (and its superclass `ComponentOptions`): the `Bundle` apps pass as
//! `options` to `startActivity*` and `moveTaskToFront`.
//!
//! `ActivityOptions` is not a Parcelable: it is a thin class over a `Bundle` (`toBundle()` /
//! `new ActivityOptions(Bundle)`, `ActivityOptions.java:1371-1475`, `:2524-2700`; `ComponentOptions.java:50-140`).
//! The wire form is the Bundle (a typed object in the AIDL signatures); this module lists the key
//! set (`KEY_*` constants of Android 16 QPR2) and decodes/encodes the values the activity manager
//! reads. Keys with a default are only written when they differ from it (as `toBundle` does).
//!
//! Not decoded (kept in `extra` when present, so a re-encode is lossless): `usageTimeReport`
//! (`PendingIntent`), `animThumbnail` (`HardwareBuffer`), `sceneTransitionInfo`, `remoteAnimationAdapter`,
//! `remoteTransition`, `launchIntoPipParams`, `sourceInfo`, `specsFuture`, the launch root task / display area
//! tokens (`WindowContainerToken`, a binder class: register it with [`crate::register_classes`]).

use rbabi_base::Rect;
use rbabi_intent::{Bundle, Value};
use rbbinder::SpIBinder;

/// The Bundle keys of Android 16 QPR2.
pub mod key {
    pub const PACKAGE_NAME: &str = "android:activity.packageName";
    pub const LAUNCH_BOUNDS: &str = "android:activity.launchBounds";
    pub const ANIM_TYPE: &str = "android:activity.animType";
    pub const ANIM_ENTER_RES_ID: &str = "android:activity.animEnterRes";
    pub const ANIM_EXIT_RES_ID: &str = "android:activity.animExitRes";
    pub const ANIM_IN_PLACE_RES_ID: &str = "android:activity.animInPlaceRes";
    pub const ANIM_BACKGROUND_COLOR: &str = "android:activity.backgroundColor";
    pub const ANIM_THUMBNAIL: &str = "android:activity.animThumbnail";
    pub const ANIM_START_X: &str = "android:activity.animStartX";
    pub const ANIM_START_Y: &str = "android:activity.animStartY";
    pub const ANIM_WIDTH: &str = "android:activity.animWidth";
    pub const ANIM_HEIGHT: &str = "android:activity.animHeight";
    pub const ANIM_START_LISTENER: &str = "android:activity.animStartListener";
    pub const ANIM_ABORT_LISTENER: &str = "android:activity.animAbortListener";
    pub const ANIMATION_FINISHED_LISTENER: &str = "android:activity.animationFinishedListener";
    pub const SPLASH_SCREEN_THEME: &str = "android.activity.splashScreenTheme";
    pub const LEGACY_PERMISSION_PROMPT_ELIGIBLE: &str = "android:activity.legacyPermissionPromptEligible";
    pub const LOCK_TASK_MODE: &str = "android:activity.lockTaskMode";
    pub const SHARE_IDENTITY: &str = "android:activity.shareIdentity";
    pub const LAUNCH_DISPLAY_ID: &str = "android.activity.launchDisplayId";
    pub const CALLER_DISPLAY_ID: &str = "android.activity.callerDisplayId";
    pub const LAUNCH_TASK_DISPLAY_AREA_TOKEN: &str = "android.activity.launchTaskDisplayAreaToken";
    pub const LAUNCH_TASK_DISPLAY_AREA_FEATURE_ID: &str = "android.activity.launchTaskDisplayAreaFeatureId";
    pub const LAUNCH_ROOT_TASK_TOKEN: &str = "android.activity.launchRootTaskToken";
    pub const LAUNCH_TASK_FRAGMENT_TOKEN: &str = "android.activity.launchTaskFragmentToken";
    pub const LAUNCH_WINDOWING_MODE: &str = "android.activity.windowingMode";
    pub const LAUNCH_ACTIVITY_TYPE: &str = "android.activity.activityType";
    pub const LAUNCH_TASK_ID: &str = "android.activity.launchTaskId";
    pub const DISABLE_STARTING_WINDOW: &str = "android.activity.disableStarting";
    pub const PENDING_INTENT_LAUNCH_FLAGS: &str = "android.activity.pendingIntentLaunchFlags";
    pub const TASK_ALWAYS_ON_TOP: &str = "android.activity.alwaysOnTop";
    pub const REPARENT_LEAF_TASK_TO_TDA: &str = "android.activity.reparentLeafTaskToTda";
    pub const TASK_OVERLAY: &str = "android.activity.taskOverlay";
    pub const TASK_OVERLAY_CAN_RESUME: &str = "android.activity.taskOverlayCanResume";
    pub const AVOID_MOVE_TO_FRONT: &str = "android.activity.avoidMoveToFront";
    pub const FREEZE_RECENT_TASKS_REORDERING: &str = "android.activity.freezeRecentTasksReordering";
    pub const DISALLOW_ENTER_PICTURE_IN_PICTURE_WHILE_LAUNCHING: &str =
        "android:activity.disallowEnterPictureInPictureWhileLaunching";
    pub const APPLY_ACTIVITY_FLAGS_FOR_BUBBLES: &str = "android:activity.applyActivityFlagsForBubbles";
    pub const APPLY_MULTIPLE_TASK_FLAG_FOR_SHORTCUT: &str = "android:activity.applyMultipleTaskFlagForShortcut";
    pub const APPLY_NO_USER_ACTION_FLAG_FOR_SHORTCUT: &str = "android:activity.applyNoUserActionFlagForShortcut";
    pub const SCENE_TRANSITION_INFO: &str = "android:activity.sceneTransitionInfo";
    pub const SOURCE_INFO: &str = "android.activity.sourceInfo";
    pub const USAGE_TIME_REPORT: &str = "android:activity.usageTimeReport";
    pub const ROTATION_ANIMATION_HINT: &str = "android:activity.rotationAnimationHint";
    pub const INSTANT_APP_VERIFICATION_BUNDLE: &str = "android:instantapps.installerbundle";
    pub const SPECS_FUTURE: &str = "android:activity.specsFuture";
    pub const REMOTE_ANIMATION_ADAPTER: &str = "android:activity.remoteAnimationAdapter";
    pub const REMOTE_TRANSITION: &str = "android:activity.remoteTransition";
    pub const OVERRIDE_TASK_TRANSITION: &str = "android:activity.overrideTaskTransition";
    pub const REMOVE_WITH_TASK_ORGANIZER: &str = "android.activity.removeWithTaskOrganizer";
    pub const LAUNCHED_FROM_BUBBLE: &str = "android.activity.launchTypeBubble";
    pub const LAUNCH_NEXT_TO_BUBBLE: &str = "android.activity.launchTypeBubbleNextTo";
    pub const SPLASH_SCREEN_STYLE: &str = "android.activity.splashScreenStyle";
    pub const TRANSIENT_LAUNCH: &str = "android.activity.transientLaunch";
    pub const LAUNCH_INTO_PIP_PARAMS: &str = "android.activity.launchIntoPipParams";
    pub const DISMISS_KEYGUARD_IF_INSECURE: &str = "android.activity.dismissKeyguardIfInsecure";
    pub const PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE: &str =
        "android.activity.pendingIntentCreatorBackgroundActivityStartMode";
    pub const ALLOW_PASS_THROUGH_ON_TOUCH_OUTSIDE: &str = "android.activity.allowPassThroughOnTouchOutside";
    pub const FLEXIBLE_LAUNCH_SIZE: &str = "android.activity.flexibleLaunchSize";
    pub const LAUNCH_COOKIE: &str = "android.activity.launchCookie";
    pub const WINDOWING_LAYER: &str = "android.activity.windowingLayer";
    /// `ComponentOptions.KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED`.
    pub const PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED: &str = "android.pendingIntent.backgroundActivityAllowed";
}

pub const ANIM_UNDEFINED: i32 = -1;
pub const ANIM_NONE: i32 = 0;
pub const ANIM_CUSTOM: i32 = 1;
pub const ANIM_SCALE_UP: i32 = 2;
pub const ANIM_THUMBNAIL_SCALE_UP: i32 = 3;
pub const ANIM_THUMBNAIL_SCALE_DOWN: i32 = 4;
pub const ANIM_SCENE_TRANSITION: i32 = 5;
pub const ANIM_DEFAULT: i32 = 6;
pub const ANIM_CUSTOM_IN_PLACE: i32 = 10;
pub const ANIM_CLIP_REVEAL: i32 = 11;
/// `ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED`.
pub const MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED: i32 = 0;
/// `Display.INVALID_DISPLAY`.
pub const INVALID_DISPLAY: i32 = -1;
/// `DisplayAreaOrganizer.FEATURE_UNDEFINED`.
pub const FEATURE_UNDEFINED: i32 = -1;

/// The decoded options.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityOptions {
    pub package_name: Option<String>,
    pub launch_bounds: Option<Rect>,
    pub animation_type: i32,
    pub custom_enter_res_id: i32,
    pub custom_exit_res_id: i32,
    pub custom_in_place_res_id: i32,
    pub custom_background_color: i32,
    pub start_x: i32,
    pub start_y: i32,
    pub width: i32,
    pub height: i32,
    pub lock_task_mode: bool,
    pub share_identity: bool,
    pub launch_display_id: i32,
    pub caller_display_id: i32,
    pub launch_task_display_area_feature_id: i32,
    pub launch_windowing_mode: i32,
    pub launch_activity_type: i32,
    pub launch_task_id: i32,
    pub pending_intent_launch_flags: i32,
    pub task_always_on_top: bool,
    pub reparent_leaf_task_to_tda: bool,
    pub task_overlay: bool,
    pub task_overlay_can_resume: bool,
    pub avoid_move_to_front: bool,
    pub freeze_recent_tasks_reordering: bool,
    pub disallow_enter_picture_in_picture_while_launching: bool,
    /// `makeLaunchIntoPip(params)`: `KEY_LAUNCH_INTO_PIP_PARAMS` decoded (the entry also stays in `extra`, lossless).
    pub launch_into_pip_params: Option<crate::taskinfo::PictureInPictureParams>,
    pub apply_activity_flags_for_bubbles: bool,
    pub apply_multiple_task_flag_for_shortcut: bool,
    pub apply_no_user_action_flag_for_shortcut: bool,
    pub rotation_animation_hint: i32,
    pub override_task_transition: bool,
    pub splash_screen_theme: Option<String>,
    pub remove_with_task_organizer: bool,
    pub launched_from_bubble: bool,
    pub launch_next_to_bubble: bool,
    pub transient_launch: bool,
    pub splash_screen_style: i32,
    pub legacy_permission_prompt_eligible: bool,
    pub dismiss_keyguard_if_insecure: bool,
    pub pending_intent_creator_background_activity_start_mode: i32,
    pub pending_intent_background_activity_start_mode: i32,
    pub flexible_launch_size: bool,
    pub disable_starting_window: bool,
    pub allow_pass_through_on_touch_outside: bool,
    pub windowing_layer: i32,
    /// `launchCookie` (a binder), `launchTaskFragmentToken`.
    pub launch_cookie: Option<rbabi_intent::BinderRef>,
    pub launch_task_fragment_token: Option<rbabi_intent::BinderRef>,
    /// `animStartListener`, `animAbortListener`, `animationFinishedListener` (`IRemoteCallback` binders).
    pub animation_started_listener: Option<rbabi_intent::BinderRef>,
    pub animation_abort_listener: Option<rbabi_intent::BinderRef>,
    pub animation_finished_listener: Option<rbabi_intent::BinderRef>,
    /// The entries this struct does not decode, verbatim.
    pub extra: Vec<(String, Value)>,
}

impl Default for ActivityOptions {
    /// `new ActivityOptions()` field defaults.
    fn default() -> Self {
        ActivityOptions {
            package_name: None,
            launch_bounds: None,
            animation_type: ANIM_UNDEFINED,
            custom_enter_res_id: 0,
            custom_exit_res_id: 0,
            custom_in_place_res_id: 0,
            custom_background_color: 0,
            start_x: 0,
            start_y: 0,
            width: 0,
            height: 0,
            lock_task_mode: false,
            share_identity: false,
            launch_display_id: INVALID_DISPLAY,
            caller_display_id: INVALID_DISPLAY,
            launch_task_display_area_feature_id: FEATURE_UNDEFINED,
            launch_windowing_mode: 0,
            launch_activity_type: 0,
            launch_task_id: -1,
            pending_intent_launch_flags: 0,
            task_always_on_top: false,
            reparent_leaf_task_to_tda: false,
            task_overlay: false,
            task_overlay_can_resume: false,
            avoid_move_to_front: false,
            freeze_recent_tasks_reordering: false,
            disallow_enter_picture_in_picture_while_launching: false,
            launch_into_pip_params: None,
            apply_activity_flags_for_bubbles: false,
            apply_multiple_task_flag_for_shortcut: false,
            apply_no_user_action_flag_for_shortcut: false,
            rotation_animation_hint: -1,
            override_task_transition: false,
            splash_screen_theme: None,
            remove_with_task_organizer: false,
            launched_from_bubble: false,
            launch_next_to_bubble: false,
            transient_launch: false,
            splash_screen_style: 0,
            legacy_permission_prompt_eligible: false,
            dismiss_keyguard_if_insecure: false,
            pending_intent_creator_background_activity_start_mode:
                MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED,
            pending_intent_background_activity_start_mode: MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED,
            flexible_launch_size: false,
            disable_starting_window: false,
            allow_pass_through_on_touch_outside: false,
            windowing_layer: 0,
            launch_cookie: None,
            launch_task_fragment_token: None,
            animation_started_listener: None,
            animation_abort_listener: None,
            animation_finished_listener: None,
            extra: Vec::new(),
        }
    }
}

const DECODED: &[&str] = &[
    key::PACKAGE_NAME, key::LAUNCH_BOUNDS, key::ANIM_TYPE, key::ANIM_ENTER_RES_ID, key::ANIM_EXIT_RES_ID,
    key::ANIM_IN_PLACE_RES_ID, key::ANIM_BACKGROUND_COLOR, key::ANIM_START_X, key::ANIM_START_Y, key::ANIM_WIDTH,
    key::ANIM_HEIGHT, key::ANIM_START_LISTENER, key::ANIM_ABORT_LISTENER, key::ANIMATION_FINISHED_LISTENER,
    key::SPLASH_SCREEN_THEME, key::LEGACY_PERMISSION_PROMPT_ELIGIBLE, key::LOCK_TASK_MODE, key::SHARE_IDENTITY,
    key::LAUNCH_DISPLAY_ID, key::CALLER_DISPLAY_ID, key::LAUNCH_TASK_DISPLAY_AREA_FEATURE_ID,
    key::LAUNCH_TASK_FRAGMENT_TOKEN, key::LAUNCH_WINDOWING_MODE, key::LAUNCH_ACTIVITY_TYPE, key::LAUNCH_TASK_ID,
    key::DISABLE_STARTING_WINDOW, key::PENDING_INTENT_LAUNCH_FLAGS, key::TASK_ALWAYS_ON_TOP,
    key::REPARENT_LEAF_TASK_TO_TDA, key::TASK_OVERLAY, key::TASK_OVERLAY_CAN_RESUME, key::AVOID_MOVE_TO_FRONT,
    key::FREEZE_RECENT_TASKS_REORDERING, key::DISALLOW_ENTER_PICTURE_IN_PICTURE_WHILE_LAUNCHING,
    key::APPLY_ACTIVITY_FLAGS_FOR_BUBBLES, key::APPLY_MULTIPLE_TASK_FLAG_FOR_SHORTCUT,
    key::APPLY_NO_USER_ACTION_FLAG_FOR_SHORTCUT, key::ROTATION_ANIMATION_HINT, key::OVERRIDE_TASK_TRANSITION,
    key::REMOVE_WITH_TASK_ORGANIZER, key::LAUNCHED_FROM_BUBBLE, key::LAUNCH_NEXT_TO_BUBBLE, key::SPLASH_SCREEN_STYLE,
    key::TRANSIENT_LAUNCH, key::DISMISS_KEYGUARD_IF_INSECURE,
    key::PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE, key::ALLOW_PASS_THROUGH_ON_TOUCH_OUTSIDE,
    key::FLEXIBLE_LAUNCH_SIZE, key::LAUNCH_COOKIE, key::WINDOWING_LAYER,
    key::PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED,
];

fn binder_ref(b: Option<SpIBinder>) -> Option<rbabi_intent::BinderRef> {
    b.map(rbabi_intent::BinderRef)
}

impl ActivityOptions {
    /// `new ActivityOptions(Bundle)`. A missing bundle gives the defaults (a null `options` argument).
    pub fn from_bundle(b: Option<&Bundle>) -> ActivityOptions {
        let mut o = ActivityOptions::default();
        let Some(b) = b else { return o };
        o.package_name = b.get_string(key::PACKAGE_NAME).map(String::from);
        o.launch_bounds = b.get_parcelable_as::<Rect>(key::LAUNCH_BOUNDS);
        o.animation_type = b.get_int_or(key::ANIM_TYPE, ANIM_UNDEFINED);
        // `ActivityOptions(Bundle)` reads the per-type values under `switch (mAnimationType)`; reading
        // them unconditionally gives the same result for bundles produced by `toBundle`.
        o.custom_enter_res_id = b.get_int(key::ANIM_ENTER_RES_ID);
        o.custom_exit_res_id = b.get_int(key::ANIM_EXIT_RES_ID);
        o.custom_in_place_res_id = b.get_int(key::ANIM_IN_PLACE_RES_ID);
        o.custom_background_color = b.get_int(key::ANIM_BACKGROUND_COLOR);
        o.start_x = b.get_int(key::ANIM_START_X);
        o.start_y = b.get_int(key::ANIM_START_Y);
        o.width = b.get_int(key::ANIM_WIDTH);
        o.height = b.get_int(key::ANIM_HEIGHT);
        o.lock_task_mode = b.get_bool(key::LOCK_TASK_MODE);
        o.share_identity = b.get_bool(key::SHARE_IDENTITY);
        o.launch_display_id = b.get_int_or(key::LAUNCH_DISPLAY_ID, INVALID_DISPLAY);
        o.caller_display_id = b.get_int_or(key::CALLER_DISPLAY_ID, INVALID_DISPLAY);
        o.launch_task_display_area_feature_id =
            b.get_int_or(key::LAUNCH_TASK_DISPLAY_AREA_FEATURE_ID, FEATURE_UNDEFINED);
        o.launch_windowing_mode = b.get_int(key::LAUNCH_WINDOWING_MODE);
        o.launch_activity_type = b.get_int(key::LAUNCH_ACTIVITY_TYPE);
        o.launch_task_id = b.get_int_or(key::LAUNCH_TASK_ID, -1);
        o.pending_intent_launch_flags = b.get_int(key::PENDING_INTENT_LAUNCH_FLAGS);
        o.task_always_on_top = b.get_bool(key::TASK_ALWAYS_ON_TOP);
        o.reparent_leaf_task_to_tda = b.get_bool(key::REPARENT_LEAF_TASK_TO_TDA);
        o.task_overlay = b.get_bool(key::TASK_OVERLAY);
        o.task_overlay_can_resume = b.get_bool(key::TASK_OVERLAY_CAN_RESUME);
        o.avoid_move_to_front = b.get_bool(key::AVOID_MOVE_TO_FRONT);
        o.freeze_recent_tasks_reordering = b.get_bool(key::FREEZE_RECENT_TASKS_REORDERING);
        o.launch_into_pip_params = b.get_parcelable_as::<crate::taskinfo::PictureInPictureParams>(key::LAUNCH_INTO_PIP_PARAMS);
        o.disallow_enter_picture_in_picture_while_launching =
            b.get_bool(key::DISALLOW_ENTER_PICTURE_IN_PICTURE_WHILE_LAUNCHING);
        o.apply_activity_flags_for_bubbles = b.get_bool(key::APPLY_ACTIVITY_FLAGS_FOR_BUBBLES);
        o.apply_multiple_task_flag_for_shortcut = b.get_bool(key::APPLY_MULTIPLE_TASK_FLAG_FOR_SHORTCUT);
        o.apply_no_user_action_flag_for_shortcut = b.get_bool(key::APPLY_NO_USER_ACTION_FLAG_FOR_SHORTCUT);
        o.rotation_animation_hint = b.get_int_or(key::ROTATION_ANIMATION_HINT, -1);
        o.override_task_transition = b.get_bool(key::OVERRIDE_TASK_TRANSITION);
        o.splash_screen_theme = b.get_string(key::SPLASH_SCREEN_THEME).map(String::from);
        o.remove_with_task_organizer = b.get_bool(key::REMOVE_WITH_TASK_ORGANIZER);
        o.launched_from_bubble = b.get_bool(key::LAUNCHED_FROM_BUBBLE);
        o.launch_next_to_bubble = b.get_bool(key::LAUNCH_NEXT_TO_BUBBLE);
        o.transient_launch = b.get_bool(key::TRANSIENT_LAUNCH);
        o.splash_screen_style = b.get_int(key::SPLASH_SCREEN_STYLE);
        o.legacy_permission_prompt_eligible = b.get_bool(key::LEGACY_PERMISSION_PROMPT_ELIGIBLE);
        o.dismiss_keyguard_if_insecure = b.get_bool(key::DISMISS_KEYGUARD_IF_INSECURE);
        o.pending_intent_creator_background_activity_start_mode = b.get_int_or(
            key::PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE,
            MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED,
        );
        o.pending_intent_background_activity_start_mode = b.get_int_or(
            key::PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED,
            MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED,
        );
        o.flexible_launch_size = b.get_bool(key::FLEXIBLE_LAUNCH_SIZE);
        o.disable_starting_window = b.get_bool(key::DISABLE_STARTING_WINDOW);
        o.allow_pass_through_on_touch_outside = b.get_bool(key::ALLOW_PASS_THROUGH_ON_TOUCH_OUTSIDE);
        o.windowing_layer = b.get_int(key::WINDOWING_LAYER);
        o.launch_cookie = binder_ref(b.get_binder(key::LAUNCH_COOKIE));
        o.launch_task_fragment_token = binder_ref(b.get_binder(key::LAUNCH_TASK_FRAGMENT_TOKEN));
        o.animation_started_listener = binder_ref(b.get_binder(key::ANIM_START_LISTENER));
        o.animation_abort_listener = binder_ref(b.get_binder(key::ANIM_ABORT_LISTENER));
        o.animation_finished_listener = binder_ref(b.get_binder(key::ANIMATION_FINISHED_LISTENER));
        for k in b.keys() {
            if !DECODED.contains(&k.as_str()) {
                if let Some(v) = b.get(&k) {
                    o.extra.push((k, v.clone()));
                }
            }
        }
        o
    }

    /// `toBundle()`: only non-default values are written.
    pub fn to_bundle(&self) -> Bundle {
        let mut b = Bundle::new();
        let d = ActivityOptions::default();
        if self.pending_intent_background_activity_start_mode != d.pending_intent_background_activity_start_mode {
            b.put_int(key::PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, self.pending_intent_background_activity_start_mode);
        }
        if let Some(p) = &self.package_name {
            b.put_string(key::PACKAGE_NAME, p.clone());
        }
        if let Some(r) = &self.launch_bounds {
            let _ = b.put_parcelable(key::LAUNCH_BOUNDS, r);
        }
        if self.animation_type != ANIM_UNDEFINED {
            b.put_int(key::ANIM_TYPE, self.animation_type);
        }
        match self.animation_type {
            ANIM_CUSTOM => {
                b.put_int(key::ANIM_ENTER_RES_ID, self.custom_enter_res_id);
                b.put_int(key::ANIM_EXIT_RES_ID, self.custom_exit_res_id);
                b.put_int(key::ANIM_BACKGROUND_COLOR, self.custom_background_color);
                b.put_binder(key::ANIM_START_LISTENER, self.animation_started_listener.as_ref().map(|x| x.0.clone()));
            }
            ANIM_CUSTOM_IN_PLACE => {
                b.put_int(key::ANIM_IN_PLACE_RES_ID, self.custom_in_place_res_id);
            }
            ANIM_SCALE_UP | ANIM_CLIP_REVEAL | ANIM_THUMBNAIL_SCALE_UP | ANIM_THUMBNAIL_SCALE_DOWN | 8 | 9 => {
                b.put_int(key::ANIM_START_X, self.start_x);
                b.put_int(key::ANIM_START_Y, self.start_y);
                b.put_int(key::ANIM_WIDTH, self.width);
                b.put_int(key::ANIM_HEIGHT, self.height);
                if self.animation_type != ANIM_SCALE_UP && self.animation_type != ANIM_CLIP_REVEAL {
                    b.put_binder(key::ANIM_START_LISTENER, self.animation_started_listener.as_ref().map(|x| x.0.clone()));
                }
            }
            _ => {}
        }
        macro_rules! flag {
            ($f:ident, $k:expr) => {
                if self.$f {
                    b.put_bool($k, true);
                }
            };
        }
        flag!(lock_task_mode, key::LOCK_TASK_MODE);
        flag!(share_identity, key::SHARE_IDENTITY);
        if self.launch_display_id != INVALID_DISPLAY {
            b.put_int(key::LAUNCH_DISPLAY_ID, self.launch_display_id);
        }
        if self.caller_display_id != INVALID_DISPLAY {
            b.put_int(key::CALLER_DISPLAY_ID, self.caller_display_id);
        }
        if self.launch_task_display_area_feature_id != FEATURE_UNDEFINED {
            b.put_int(key::LAUNCH_TASK_DISPLAY_AREA_FEATURE_ID, self.launch_task_display_area_feature_id);
        }
        if let Some(t) = &self.launch_task_fragment_token {
            b.put_binder(key::LAUNCH_TASK_FRAGMENT_TOKEN, Some(t.0.clone()));
        }
        if self.launch_windowing_mode != 0 {
            b.put_int(key::LAUNCH_WINDOWING_MODE, self.launch_windowing_mode);
        }
        if self.launch_activity_type != 0 {
            b.put_int(key::LAUNCH_ACTIVITY_TYPE, self.launch_activity_type);
        }
        if self.launch_task_id != -1 {
            b.put_int(key::LAUNCH_TASK_ID, self.launch_task_id);
        }
        if self.pending_intent_launch_flags != 0 {
            b.put_int(key::PENDING_INTENT_LAUNCH_FLAGS, self.pending_intent_launch_flags);
        }
        flag!(task_always_on_top, key::TASK_ALWAYS_ON_TOP);
        flag!(reparent_leaf_task_to_tda, key::REPARENT_LEAF_TASK_TO_TDA);
        flag!(task_overlay, key::TASK_OVERLAY);
        flag!(task_overlay_can_resume, key::TASK_OVERLAY_CAN_RESUME);
        flag!(avoid_move_to_front, key::AVOID_MOVE_TO_FRONT);
        flag!(freeze_recent_tasks_reordering, key::FREEZE_RECENT_TASKS_REORDERING);
        flag!(disallow_enter_picture_in_picture_while_launching, key::DISALLOW_ENTER_PICTURE_IN_PICTURE_WHILE_LAUNCHING);
        flag!(apply_activity_flags_for_bubbles, key::APPLY_ACTIVITY_FLAGS_FOR_BUBBLES);
        flag!(apply_multiple_task_flag_for_shortcut, key::APPLY_MULTIPLE_TASK_FLAG_FOR_SHORTCUT);
        flag!(apply_no_user_action_flag_for_shortcut, key::APPLY_NO_USER_ACTION_FLAG_FOR_SHORTCUT);
        if let Some(l) = &self.animation_finished_listener {
            b.put_binder(key::ANIMATION_FINISHED_LISTENER, Some(l.0.clone()));
        }
        if self.rotation_animation_hint != -1 {
            b.put_int(key::ROTATION_ANIMATION_HINT, self.rotation_animation_hint);
        }
        if let Some(c) = &self.launch_cookie {
            b.put_binder(key::LAUNCH_COOKIE, Some(c.0.clone()));
        }
        flag!(override_task_transition, key::OVERRIDE_TASK_TRANSITION);
        if let Some(t) = &self.splash_screen_theme {
            if !t.is_empty() {
                b.put_string(key::SPLASH_SCREEN_THEME, t.clone());
            }
        }
        flag!(remove_with_task_organizer, key::REMOVE_WITH_TASK_ORGANIZER);
        flag!(launched_from_bubble, key::LAUNCHED_FROM_BUBBLE);
        flag!(launch_next_to_bubble, key::LAUNCH_NEXT_TO_BUBBLE);
        flag!(transient_launch, key::TRANSIENT_LAUNCH);
        if self.splash_screen_style != 0 {
            b.put_int(key::SPLASH_SCREEN_STYLE, self.splash_screen_style);
        }
        flag!(legacy_permission_prompt_eligible, key::LEGACY_PERMISSION_PROMPT_ELIGIBLE);
        flag!(dismiss_keyguard_if_insecure, key::DISMISS_KEYGUARD_IF_INSECURE);
        if self.pending_intent_creator_background_activity_start_mode != MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED {
            b.put_int(
                key::PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE,
                self.pending_intent_creator_background_activity_start_mode,
            );
        }
        flag!(flexible_launch_size, key::FLEXIBLE_LAUNCH_SIZE);
        flag!(disable_starting_window, key::DISABLE_STARTING_WINDOW);
        flag!(allow_pass_through_on_touch_outside, key::ALLOW_PASS_THROUGH_ON_TOUCH_OUTSIDE);
        if let Some(l) = &self.animation_abort_listener {
            b.put_binder(key::ANIM_ABORT_LISTENER, Some(l.0.clone()));
        } else {
            b.put_binder(key::ANIM_ABORT_LISTENER, None); // toBundle always writes the key (null binder)
        }
        if self.windowing_layer != 0 {
            b.put_int(key::WINDOWING_LAYER, self.windowing_layer);
        }
        for (k, v) in &self.extra {
            b.put(k.clone(), v.clone());
        }
        b
    }
}
