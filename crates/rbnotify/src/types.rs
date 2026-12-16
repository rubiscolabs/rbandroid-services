//! Plain data types shared by the service, the adapter and the shell.
//!
//! The central one is [`NotificationData`]: the *flat, adapter-filled* description of an
//! `android.app.Notification` parcelable. The adapter decodes the parcelable once (reading the
//! `Notification` fields and its `extras` Bundle) and hands us this struct together with an opaque
//! [`BlobRef`] to the full parcelable, so that everything the shell (or a third-party listener) needs
//! can be redelivered unchanged. Nothing in the core ever looks inside a [`BlobRef`], [`IconRef`] or
//! [`PendingIntentRef`].

use crate::consts::*;

/// Opaque handle to adapter-owned data (the full `Notification` parcelable, an extras `Bundle`, a
/// `MediaSession.Token`...). The core only stores and returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlobRef(pub u64);

/// Opaque handle to an `android.graphics.drawable.Icon` held by the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IconRef(pub u64);

impl IconRef {
    /// `Icon.sameAs` as far as the core can tell: same handle. (The adapter should intern icons by
    /// content so that equal icons share a handle.)
    pub fn same_as(&self, other: &IconRef) -> bool {
        self.0 == other.0
    }
}

/// Opaque handle to a `PendingIntent` (content/delete/full-screen intent, action intent...).
/// The only thing the core needs to know about one is whether it is immutable
/// (`PendingIntent.FLAG_IMMUTABLE`), see the "must be mutable" checks in `checkDisqualifyingFeatures`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PendingIntentRef {
    pub handle: u64,
    pub immutable: bool,
}

/// Which `Notification.Style` subclass the app used (the `EXTRA_TEMPLATE` string,
/// e.g. `android.app.Notification$BigTextStyle`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum StyleKind {
    /// No style (standard template).
    #[default]
    None,
    BigText,
    BigPicture,
    Inbox,
    Messaging,
    Media,
    DecoratedMediaCustomView,
    DecoratedCustomView,
    Call,
    /// `Notification.MetricStyle` (promotable).
    Metric,
    /// `Notification.ProgressStyle` (Android 16 progress-centric notifications).
    Progress,
    /// Any other template class name.
    Other(String),
}

impl StyleKind {
    /// Map the `EXTRA_TEMPLATE` class name to a kind (`Notification.getNotificationStyle`).
    pub fn from_template(template: Option<&str>) -> StyleKind {
        let Some(t) = template else { return StyleKind::None };
        let short = t.rsplit(['$', '.']).next().unwrap_or(t);
        match short {
            "BigTextStyle" => StyleKind::BigText,
            "BigPictureStyle" => StyleKind::BigPicture,
            "InboxStyle" => StyleKind::Inbox,
            "MessagingStyle" => StyleKind::Messaging,
            "MediaStyle" => StyleKind::Media,
            "DecoratedMediaCustomViewStyle" => StyleKind::DecoratedMediaCustomView,
            "DecoratedCustomViewStyle" => StyleKind::DecoratedCustomView,
            "CallStyle" => StyleKind::Call,
            "MetricStyle" => StyleKind::Metric,
            "ProgressStyle" => StyleKind::Progress,
            "" => StyleKind::None,
            _ => StyleKind::Other(t.to_string()),
        }
    }
}

/// `Notification.Builder.setProgress` state (extras `android.progress*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    pub max: i32,
    pub value: i32,
    pub indeterminate: bool,
}

/// One `MessagingStyle.Message` (also used for history messages).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageData {
    pub text: String,
    pub timestamp_ms: i64,
    pub sender_name: Option<String>,
    /// `Person.getKey()`.
    pub sender_key: Option<String>,
    pub sender_icon: Option<IconRef>,
    pub data_mime_type: Option<String>,
    pub data_uri: Option<String>,
}

/// `MessagingStyle` state (extras `android.messages`, `android.messagingUser`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessagingData {
    pub conversation_title: Option<String>,
    /// Display name of the device user (`android.messagingUser` name).
    pub user_display_name: Option<String>,
    pub is_group_conversation: bool,
    pub messages: Vec<MessageData>,
    pub history_messages: Vec<MessageData>,
    pub conversation_icon: Option<IconRef>,
}

/// `MediaStyle` state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaData {
    /// `MediaSession.Token` (`EXTRA_MEDIA_SESSION`), required for `isMediaNotification`.
    pub session_token: Option<BlobRef>,
    /// `EXTRA_COMPACT_ACTIONS`: indices into `actions` shown in the compact view.
    pub compact_view_actions: Vec<i32>,
}

/// `CallStyle.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallType {
    #[default]
    Unknown,
    Incoming,
    Ongoing,
    Screening,
}

/// `CallStyle` state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallData {
    pub call_type: CallType,
    pub person_name: Option<String>,
    pub person_icon: Option<IconRef>,
    pub verification_text: Option<String>,
    pub verification_icon: Option<IconRef>,
    pub is_video_call: bool,
}

/// `RemoteInput` (the inline-reply field of an action).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteInputData {
    /// `RemoteInput.getResultKey()`.
    pub result_key: String,
    pub label: Option<String>,
    pub choices: Vec<String>,
    pub allow_free_form: bool,
    /// MIME types accepted (`getAllowedDataTypes`).
    pub allowed_data_types: Vec<String>,
    /// `RemoteInput.getEditChoicesBeforeSending`.
    pub edit_choices_before_sending: i32,
}

impl RemoteInputData {
    /// `RemoteInput.isDataOnly()`: only accepts data URIs (no text entry, no choices).
    pub fn is_data_only(&self) -> bool {
        !self.allow_free_form && self.choices.is_empty() && !self.allowed_data_types.is_empty()
    }
}

/// `Notification.Action`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionData {
    pub title: String,
    pub icon: Option<IconRef>,
    /// `Action.actionIntent`.
    pub intent: Option<PendingIntentRef>,
    /// All remote inputs (the data-only ones included; see [`RemoteInputData::is_data_only`]).
    pub remote_inputs: Vec<RemoteInputData>,
    pub semantic_action: i32,
    pub allow_generated_replies: bool,
    /// `Action.isContextual()` (assistant-generated).
    pub is_contextual: bool,
    pub authentication_required: bool,
    /// Extras bundle of the action (e.g. `EXTRA_IS_ANIMATED`).
    pub extras: Option<BlobRef>,
}

impl ActionData {
    /// Whether the action has any remote input (`getRemoteInputs() != null || getDataOnlyRemoteInputs() != null`).
    pub fn has_remote_input(&self) -> bool {
        !self.remote_inputs.is_empty()
    }
}

/// `Notification.BubbleMetadata`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BubbleData {
    pub intent: Option<PendingIntentRef>,
    pub flags: i32,
    pub shortcut_id: Option<String>,
}

/// `Notification.ledARGB/ledOnMS/ledOffMS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LightData {
    pub argb: i32,
    pub on_ms: i32,
    pub off_ms: i32,
}

/// Custom `RemoteViews` presence (`contentView`, `bigContentView`, `headsUpContentView`), including
/// the public version's. The views themselves stay inside the parcelable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CustomViews {
    pub content: bool,
    pub big: bool,
    pub heads_up: bool,
    pub public_content: bool,
    pub public_big: bool,
    pub public_heads_up: bool,
}

/// The flat decode of an `android.app.Notification` that the adapter fills.
///
/// Field names follow `Notification` (and its extras keys) so the mapping is mechanical. Everything
/// the adapter cannot express flat is reachable through [`NotificationData::parcel`] /
/// [`NotificationData::extras`], which the core returns untouched to whoever needs the original.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NotificationData {
    /// The full `Notification` parcelable (adapter owned). Used to build `StatusBarNotification`s for
    /// binder listeners and to hand the real object to the shell. The adapter must patch `flags` and
    /// the override group key on a copy from the [`ShellNotification`] it receives in effects.
    pub parcel: Option<BlobRef>,
    /// `Notification.extras` Bundle (opaque handle).
    pub extras: Option<BlobRef>,

    // --- identity / behaviour
    /// `Notification.flags` (as posted; the service adjusts them like `fixNotification`).
    pub flags: i32,
    /// `Notification.getChannelId()`; `None` for pre-O notifications.
    pub channel_id: Option<String>,
    /// `Notification.getGroup()`.
    pub group: Option<String>,
    /// `Notification.getSortKey()`.
    pub sort_key: Option<String>,
    pub group_alert_behavior: i32,
    pub category: Option<String>,
    pub priority: i32,
    pub visibility: i32,
    pub color: i32,
    pub number: i32,
    pub shortcut_id: Option<String>,
    pub local_id: Option<String>,
    /// `Notification.when`.
    pub when_ms: i64,
    /// `Notification.hasAppProvidedWhen()` (the app set `when` itself).
    pub has_app_provided_when: bool,
    /// `Notification.getTimeoutAfter()`, 0 = none (the service substitutes the 3 day TTL).
    pub timeout_after_ms: i64,
    /// `Notification.defaults` (`DEFAULT_SOUND|VIBRATE|LIGHTS`).
    pub defaults: i32,
    /// Foreground service type bits (`ServiceInfo.FOREGROUND_SERVICE_TYPE_*`), 0 if none.
    pub foreground_service_type: i32,
    /// `EXTRA_COLORIZED`: the app asks to be colorized (honoured only with `FLAG_CAN_COLORIZE`, FGS...).
    pub colorized_requested: bool,
    /// `EXTRA_REQUEST_PROMOTED_ONGOING` (`Notification.isRequestPromotedOngoing`).
    pub request_promoted_ongoing: bool,
    /// `Notification.getSmallIcon() != null` after `fixLegacySmallIcon`.
    pub small_icon: Option<IconRef>,
    pub large_icon: Option<IconRef>,
    pub content_intent: Option<PendingIntentRef>,
    pub delete_intent: Option<PendingIntentRef>,
    pub full_screen_intent: Option<PendingIntentRef>,
    pub bubble: Option<BubbleData>,
    /// `Notification.publicVersion`.
    pub public_version: Option<Box<NotificationData>>,

    // --- text content (extras android.title, android.text, ...)
    pub title: Option<String>,
    pub text: Option<String>,
    pub sub_text: Option<String>,
    pub info_text: Option<String>,
    pub summary_text: Option<String>,
    pub big_text: Option<String>,
    pub big_content_title: Option<String>,
    pub ticker_text: Option<String>,
    /// `android.textLines` (InboxStyle).
    pub text_lines: Vec<String>,
    pub progress: Option<Progress>,
    pub show_when: bool,
    pub uses_chronometer: bool,
    pub chronometer_count_down: bool,
    /// `android.picture` / `android.pictureIcon` for BigPictureStyle.
    pub big_picture: Option<IconRef>,
    pub style: StyleKind,
    pub messaging: Option<MessagingData>,
    pub media: Option<MediaData>,
    pub call: Option<CallData>,
    pub actions: Vec<ActionData>,
    /// `android.people.list` URIs (and `Person` uris).
    pub people: Vec<String>,
    pub custom_views: CustomViews,

    // --- pre-channel alert description (honoured only when the notification is pre-O)
    pub sound: Option<String>,
    /// `Notification.audioAttributes` usage (`AudioAttributes.USAGE_*`), 0 = unknown.
    pub audio_usage: i32,
    pub vibrate: Option<Vec<i64>>,
    pub lights: Option<LightData>,
}

impl NotificationData {
    /// `Notification.isGroupSummary()` (`mGroupKey != null && FLAG_GROUP_SUMMARY`).
    pub fn is_group_summary(&self) -> bool {
        self.group.is_some() && self.flags & FLAG_GROUP_SUMMARY != 0
    }
    /// `Notification.isGroupChild()`.
    pub fn is_group_child(&self) -> bool {
        self.group.is_some() && self.flags & FLAG_GROUP_SUMMARY == 0
    }
    /// `Notification.isForegroundService()`.
    pub fn is_foreground_service(&self) -> bool {
        self.flags & FLAG_FOREGROUND_SERVICE != 0
    }
    /// `Notification.isUserInitiatedJob()`.
    pub fn is_user_initiated_job(&self) -> bool {
        self.flags & FLAG_USER_INITIATED_JOB != 0
    }
    /// `Notification.isFgsOrUij()`.
    pub fn is_fgs_or_uij(&self) -> bool {
        self.is_foreground_service() || self.is_user_initiated_job()
    }
    /// `Notification.isStyle`.
    pub fn is_style(&self, k: &StyleKind) -> bool {
        &self.style == k
    }
    /// `Notification.isMediaNotification()`: media style *and* a media session token.
    pub fn is_media_notification(&self) -> bool {
        matches!(self.style, StyleKind::Media | StyleKind::DecoratedMediaCustomView)
            && self.media.as_ref().is_some_and(|m| m.session_token.is_some())
    }
    /// `Notification.containsCustomViews()`.
    pub fn contains_custom_views(&self) -> bool {
        let c = &self.custom_views;
        c.content || c.big || c.heads_up || c.public_content || c.public_big || c.public_heads_up
    }
    /// `Notification.isCustomNotification()`: custom views, or a decorated custom view style.
    pub fn is_custom_notification(&self) -> bool {
        self.contains_custom_views()
            || matches!(self.style, StyleKind::DecoratedCustomView | StyleKind::DecoratedMediaCustomView)
    }
    /// `Notification.hasCompletedProgress()`.
    pub fn has_completed_progress(&self) -> bool {
        match self.progress {
            Some(p) => p.max != 0 && p.value == p.max,
            None => false,
        }
    }
    /// `Notification.getProgressState()`: 0 none, 1 ongoing, 2 complete.
    pub fn progress_state(&self) -> i32 {
        match self.progress {
            Some(p) if p.max != 0 || p.indeterminate => {
                if p.value == p.max && !p.indeterminate { 2 } else { 1 }
            }
            _ => 0,
        }
    }
    /// `Notification.suppressAlertingDueToGrouping()`.
    pub fn suppress_alerting_due_to_grouping(&self) -> bool {
        (self.is_group_summary() && self.group_alert_behavior == GROUP_ALERT_CHILDREN)
            || (self.is_group_child() && self.group_alert_behavior == GROUP_ALERT_SUMMARY)
    }
    /// `Notification.hasPromotableStyle()`.
    pub fn has_promotable_style(&self) -> bool {
        matches!(self.style, StyleKind::None | StyleKind::BigText | StyleKind::Call | StyleKind::Metric | StyleKind::Progress)
    }
    /// `Notification.hasTitle()` (CallStyle uses the person's name).
    pub fn has_title(&self) -> bool {
        if matches!(self.style, StyleKind::Call) {
            return self.call.as_ref().is_some_and(|c| c.person_name.as_deref().is_some_and(|n| !n.is_empty()));
        }
        self.title.as_deref().is_some_and(|t| !t.is_empty())
    }
    /// `Notification.hasPromotableCharacteristics()` with `ui_rich_ongoing` ON.
    pub fn has_promotable_characteristics(&self) -> bool {
        self.request_promoted_ongoing
            && self.flags & FLAG_ONGOING_EVENT != 0
            && self.has_title()
            && self.has_promotable_style()
            && !self.is_group_summary()
            && !self.contains_custom_views()
            && !self.colorized_requested
    }
    /// `Notification.isPromotedOngoing()`.
    pub fn is_promoted_ongoing(&self) -> bool {
        self.flags & FLAG_PROMOTED_ONGOING != 0
    }
    /// `Notification.isBubbleNotification()`.
    pub fn is_bubble_notification(&self) -> bool {
        self.flags & FLAG_BUBBLE != 0
    }
    /// `Notification.isCategory`.
    pub fn is_category(&self, c: &str) -> bool {
        self.category.as_deref() == Some(c)
    }
    /// The `NotificationMessagingUtil.isMessaging` approximation: messaging style or `msg` category.
    pub fn is_messaging(&self) -> bool {
        matches!(self.style, StyleKind::Messaging) || self.is_category(CATEGORY_MESSAGE)
    }
}

/// Everything the Rubisco shell needs to draw one notification, plus identity. Sent in effects and
/// returned by the query APIs. Built by the service from its record; `data` carries the content
/// with `flags` already adjusted (`fixNotification`, FGS, NO_CLEAR...).
#[derive(Debug, Clone, PartialEq)]
pub struct ShellNotification {
    /// `StatusBarNotification.getKey()`: `user|pkg|id|tag|uid` (+ `|overrideGroupKey` for autogroup summaries).
    pub key: String,
    pub package: String,
    pub op_package: String,
    pub uid: i32,
    pub initial_pid: i32,
    pub user_id: i32,
    pub id: i32,
    pub tag: Option<String>,
    /// `StatusBarNotification.getPostTime()`.
    pub post_time_ms: i64,
    pub channel_id: String,
    pub channel_name: String,
    /// The channel's importance *as ranked* (`Ranking.getImportance`), not the channel setting.
    pub importance: i32,
    pub channel_importance: i32,
    pub channel_group: Option<String>,
    /// `StatusBarNotification.getGroupKey()`.
    pub group_key: String,
    /// The autogroup override (`getOverrideGroupKey`), `Some("ranker_group")` once autogrouped.
    pub override_group_key: Option<String>,
    pub is_group_summary: bool,
    pub is_autogroup_summary: bool,
    pub sort_key: Option<String>,
    pub when_ms: i64,
    /// `Notification.flags` after the service's adjustments.
    pub flags: i32,
    /// Can the user swipe it away? `!(ONGOING|NO_CLEAR)` (`StatusBarNotification.isClearable`).
    pub clearable: bool,
    pub ongoing: bool,
    pub is_foreground_service: bool,
    pub foreground_service_type: i32,
    pub color: i32,
    pub category: Option<String>,
    pub visibility: i32,
    pub people: Vec<String>,
    /// The content as decoded by the adapter (flags adjusted).
    pub data: NotificationData,
}

impl ShellNotification {
    pub fn title(&self) -> Option<&str> {
        self.data.title.as_deref()
    }
    pub fn text(&self) -> Option<&str> {
        self.data.text.as_deref()
    }
    pub fn style(&self) -> &StyleKind {
        &self.data.style
    }
    pub fn actions(&self) -> &[ActionData] {
        &self.data.actions
    }
}
