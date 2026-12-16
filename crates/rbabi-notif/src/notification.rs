//! `android.app.Notification` and its nested parcelables (`Action`, `RemoteInput`, `BubbleMetadata`).
//!
//! Sources (core/java/android/app/, Android 16 QPR2):
//!
//! * `Notification.writeToParcel` :3646 -> `writeToParcelImpl` :3698 -> `readFromParcelImpl` :2897, then
//!   `parcel.writeArraySet(allPendingIntents)` / `readArraySet` ("must be written last", :3680, :2893).
//! * `Notification.Action` `writeToParcel` :2496 / `Action(Parcel)` :2096, `BubbleMetadata` :14442 / :14244,
//!   `RemoteInput` `writeToParcel` :554 / `RemoteInput(Parcel)` :368.
//!
//! ```text
//! Notification:
//!   int32 version (1)            strong binder mAllowlistToken (may be null)
//!   int64 when, int64 creationTime
//!   int32 hasSmallIcon [Icon]    int32 number
//!   int32 [PendingIntent] x2     contentIntent, deleteIntent        (flag 1 + one strong binder)
//!   int32 hasTicker [CharSequence]   int32 [RemoteViews] tickerView, contentView
//!   int32 hasLargeIcon [Icon]    int32 defaults, int32 flags
//!   int32 hasSound [Uri]         int32 audioStreamType
//!   int32 hasAudioAttributes [AudioAttributes]   long[] vibrate (-1 null)
//!   int32 ledARGB, ledOnMS, ledOffMS, iconLevel
//!   int32 [PendingIntent] fullScreenIntent   int32 priority
//!   String8 category, groupKey, sortKey (nullable)
//!   Bundle extras (-1 null)      typedArray<Action> (-1 null)
//!   int32 [RemoteViews] bigContentView, headsUpContentView
//!   int32 visibility             int32 hasPublic [Notification (recursive, with its own trailing set)]
//!   int32 color                  int32 hasChannel [String8]    int64 timeout
//!   int32 hasShortcut [String8]  int32 hasLocus [LocusId]      int32 badgeIcon
//!   int32 hasSettingsText [CharSequence]   int32 groupAlertBehavior   int32 hasBubble [BubbleMetadata]
//!   boolean allowSystemGeneratedContextualActions   int32 fgsDeferBehavior
//!   ArraySet<PendingIntent> allPendingIntents: int32 N (-1 null) + N x writeValue(PendingIntent)
//! ```
//!
//! Unlike `AIDL` structured parcelables a `Notification` has no size prefix, so *every* field must be parsed to
//! find the end; unparseable content (an unknown `RemoteViews` action tag, a span kind we cannot skip) is a typed
//! [`AbiError`], never a silent skip. Nothing is dropped: `RemoteViews`, `extras` and all bitmaps are carried
//! (see `remoteviews`, `extras`, `bitmap`). Flags consulted via `tools/android/aconfig.py`: none change this
//! layout in the image (the parcel code in this class has no flag branches).

use rbabi_intent::{PendingIntent, Uri};
use rbbinder::{Parcel, Parcelable, SpIBinder};

use crate::extras::Extras;
use crate::icon::Icon;
use crate::media::{AudioAttributes, LocusId};
use crate::remoteviews::RemoteViews;
use crate::text::{CharSeq, read_char_sequence_array, write_char_sequence_array};
use crate::util::*;

pub const CLASS_NAME: &str = "android.app.Notification";

// ---- RemoteInput ------------------------------------------------------------------------------------

/// `android.app.RemoteInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteInput {
    pub result_key: Option<String>,
    pub label: Option<CharSeq>,
    pub choices: Option<Vec<Option<CharSeq>>>,
    /// `FLAG_ALLOW_FREE_FORM_INPUT` = 1
    pub flags: i32,
    pub edit_choices_before_sending: i32,
    pub extras: Option<Extras>,
    /// `ArraySet<String>` in wire (`ArraySet`) order.
    pub allowed_data_types: Option<Vec<String>>,
}

pub const REMOTE_INPUT_FLAG_ALLOW_FREE_FORM: i32 = 1;

impl RemoteInput {
    pub fn read(p: &mut Parcel) -> AbiResult<RemoteInput> {
        Ok(RemoteInput {
            result_key: p.read_string16()?,
            label: CharSeq::read(p)?,
            choices: read_char_sequence_array(p)?,
            flags: p.read_i32()?,
            edit_choices_before_sending: p.read_i32()?,
            extras: Extras::read(p)?,
            allowed_data_types: read_string_array_set(p)?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_string16(self.result_key.as_deref());
        CharSeq::write(self.label.as_ref(), p);
        write_char_sequence_array(p, self.choices.as_deref());
        p.write_i32(self.flags);
        p.write_i32(self.edit_choices_before_sending);
        Extras::write(self.extras.as_ref(), p)?;
        write_string_array_set(p, self.allowed_data_types.as_deref());
        Ok(())
    }
    pub fn allow_free_form_input(&self) -> bool {
        self.flags & REMOTE_INPUT_FLAG_ALLOW_FREE_FORM != 0
    }
    /// `RemoteInput.isDataOnly()`: no free form text, no choices, some allowed data types.
    pub fn is_data_only(&self) -> bool {
        !self.allow_free_form_input()
            && self.choices.as_ref().is_none_or(|c| c.is_empty())
            && self.allowed_data_types.as_ref().is_some_and(|t| !t.is_empty())
    }
}
crate::impl_parcelable!(RemoteInput);

/// `Parcel.writeArraySet` of strings: int N (-1 null), each `writeValue(String)` (tag 0 + String16).
pub(crate) fn write_string_array_set(p: &mut Parcel, v: Option<&[String]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for s in v {
                p.write_i32(crate::extras::VAL_STRING);
                p.write_string16(Some(s));
            }
        }
    }
}
pub(crate) fn read_string_array_set(p: &mut Parcel) -> AbiResult<Option<Vec<String>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let tag = p.read_i32()?;
        if tag != crate::extras::VAL_STRING {
            return Err(AbiError::unsupported(format!("ArraySet<String> element of value type {tag}")));
        }
        out.push(p.read_string16()?.unwrap_or_default());
    }
    Ok(Some(out))
}

// ---- Action -----------------------------------------------------------------------------------------

/// `Notification.Action`.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub icon: Option<Icon>,
    pub title: Option<CharSeq>,
    pub action_intent: Option<PendingIntent>,
    pub extras: Option<Extras>,
    pub remote_inputs: Option<Vec<Option<RemoteInput>>>,
    pub allow_generated_replies: bool,
    pub semantic_action: i32,
    pub is_contextual: bool,
    pub authentication_required: bool,
}

pub const SEMANTIC_ACTION_NONE: i32 = 0;
pub const SEMANTIC_ACTION_REPLY: i32 = 1;

impl Action {
    pub fn new(title: &str) -> Action {
        Action {
            icon: None,
            title: Some(CharSeq::plain(title)),
            action_intent: None,
            extras: Some(Extras::empty()),
            remote_inputs: None,
            allow_generated_replies: true,
            semantic_action: SEMANTIC_ACTION_NONE,
            is_contextual: false,
            authentication_required: false,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<Action> {
        let icon = if p.read_i32()? != 0 { Some(Icon::read(p)?) } else { None };
        let title = CharSeq::read(p)?;
        // `if (in.readInt() == 1)` (:2102)
        let action_intent = if p.read_i32()? == 1 { PendingIntent::read_nullable(p)? } else { None };
        let extras = Extras::read(p)?;
        let remote_inputs = read_typed_array(p, RemoteInput::read)?;
        Ok(Action {
            icon,
            title,
            action_intent,
            extras,
            remote_inputs,
            allow_generated_replies: p.read_i32()? == 1,
            semantic_action: p.read_i32()?,
            is_contextual: p.read_i32()? == 1,
            authentication_required: p.read_i32()? == 1,
        })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        match &self.icon {
            None => p.write_i32(0),
            Some(i) => {
                p.write_i32(1);
                i.write(p)?;
            }
        }
        CharSeq::write(self.title.as_ref(), p);
        match &self.action_intent {
            None => p.write_i32(0),
            Some(pi) => {
                p.write_i32(1);
                PendingIntent::write_nullable(p, Some(pi));
            }
        }
        Extras::write(self.extras.as_ref(), p)?;
        write_typed_array(p, self.remote_inputs.as_deref(), |r, p| r.write(p))?;
        p.write_i32(self.allow_generated_replies as i32);
        p.write_i32(self.semantic_action);
        p.write_i32(self.is_contextual as i32);
        p.write_i32(self.authentication_required as i32);
        Ok(())
    }

    /// `Action.getRemoteInputs()` (text inputs) and the data-only ones kept in `extras` are not split here:
    /// this is the `mRemoteInputs` array as written.
    pub fn remote_inputs(&self) -> impl Iterator<Item = &RemoteInput> {
        self.remote_inputs.iter().flatten().flatten()
    }
    pub fn title_text(&self) -> Option<&str> {
        self.title.as_ref().map(|t| t.as_str())
    }
}
crate::impl_parcelable!(Action);

/// `Parcel.createTypedArray(CREATOR)`: int N (-1 null), each `readInt() != 0` + element.
pub(crate) fn read_typed_array<T>(
    p: &mut Parcel,
    f: impl Fn(&mut Parcel) -> AbiResult<T>,
) -> AbiResult<Option<Vec<Option<T>>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 4)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        out.push(if p.read_i32()? != 0 { Some(f(p)?) } else { None });
    }
    Ok(Some(out))
}
/// `Parcel.writeTypedArray`.
pub(crate) fn write_typed_array<T>(
    p: &mut Parcel,
    v: Option<&[Option<T>]>,
    f: impl Fn(&T, &mut Parcel) -> AbiResult<()>,
) -> AbiResult<()> {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                match e {
                    None => p.write_i32(0),
                    Some(e) => {
                        p.write_i32(1);
                        f(e, p)?;
                    }
                }
            }
        }
    }
    Ok(())
}

// ---- BubbleMetadata ---------------------------------------------------------------------------------

/// `Notification.BubbleMetadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct BubbleMetadata {
    pub pending_intent: Option<PendingIntent>,
    pub icon: Option<Icon>,
    pub desired_height: i32,
    pub flags: i32,
    pub delete_intent: Option<PendingIntent>,
    pub desired_height_res_id: i32,
    pub shortcut_id: Option<String>,
}

impl BubbleMetadata {
    pub fn read(p: &mut Parcel) -> AbiResult<BubbleMetadata> {
        let pending_intent = if p.read_i32()? != 0 { PendingIntent::read_nullable(p)? } else { None };
        let icon = if p.read_i32()? != 0 { Some(Icon::read(p)?) } else { None };
        let desired_height = p.read_i32()?;
        let flags = p.read_i32()?;
        let delete_intent = if p.read_i32()? != 0 { PendingIntent::read_nullable(p)? } else { None };
        let desired_height_res_id = p.read_i32()?;
        let shortcut_id = if p.read_i32()? != 0 { read_string8(p)? } else { None };
        Ok(BubbleMetadata { pending_intent, icon, desired_height, flags, delete_intent, desired_height_res_id, shortcut_id })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_flagged_pi(p, self.pending_intent.as_ref());
        match &self.icon {
            None => p.write_i32(0),
            Some(i) => {
                p.write_i32(1);
                i.write(p)?;
            }
        }
        p.write_i32(self.desired_height);
        p.write_i32(self.flags);
        write_flagged_pi(p, self.delete_intent.as_ref());
        p.write_i32(self.desired_height_res_id);
        match self.shortcut_id.as_deref().filter(|s| !s.is_empty()) {
            None => p.write_i32(0),
            Some(s) => {
                p.write_i32(1);
                write_string8(p, Some(s));
            }
        }
        Ok(())
    }
}
crate::impl_parcelable!(BubbleMetadata);

fn write_flagged_pi(p: &mut Parcel, pi: Option<&PendingIntent>) {
    match pi {
        None => p.write_i32(0),
        Some(pi) => {
            p.write_i32(1);
            PendingIntent::write_nullable(p, Some(pi));
        }
    }
}
fn read_flagged_pi(p: &mut Parcel) -> AbiResult<Option<PendingIntent>> {
    if p.read_i32()? != 0 { Ok(PendingIntent::read_nullable(p)?) } else { Ok(None) }
}

// ---- Notification -----------------------------------------------------------------------------------

/// `android.app.Notification`.
#[derive(Debug, Clone)]
pub struct Notification {
    pub version: i32,
    pub allowlist_token: Option<SpIBinder>,
    pub when: i64,
    pub creation_time: i64,
    pub small_icon: Option<Icon>,
    pub number: i32,
    pub content_intent: Option<PendingIntent>,
    pub delete_intent: Option<PendingIntent>,
    pub ticker_text: Option<CharSeq>,
    pub ticker_view: Option<RemoteViews>,
    pub content_view: Option<RemoteViews>,
    pub large_icon: Option<Icon>,
    pub defaults: i32,
    pub flags: i32,
    pub sound: Option<Uri>,
    pub audio_stream_type: i32,
    pub audio_attributes: Option<AudioAttributes>,
    pub vibrate: Option<Vec<i64>>,
    pub led_argb: i32,
    pub led_on_ms: i32,
    pub led_off_ms: i32,
    pub icon_level: i32,
    pub full_screen_intent: Option<PendingIntent>,
    pub priority: i32,
    pub category: Option<String>,
    pub group_key: Option<String>,
    pub sort_key: Option<String>,
    pub extras: Option<Extras>,
    pub actions: Option<Vec<Option<Action>>>,
    pub big_content_view: Option<RemoteViews>,
    pub heads_up_content_view: Option<RemoteViews>,
    pub visibility: i32,
    pub public_version: Option<Box<Notification>>,
    pub color: i32,
    pub channel_id: Option<String>,
    pub timeout: i64,
    pub shortcut_id: Option<String>,
    pub locus_id: Option<LocusId>,
    pub badge_icon: i32,
    pub settings_text: Option<CharSeq>,
    pub group_alert_behavior: i32,
    pub bubble_metadata: Option<BubbleMetadata>,
    pub allow_system_generated_contextual_actions: bool,
    pub fgs_defer_behavior: i32,
    /// `allPendingIntents` (the trailing `ArraySet`), in wire order.
    pub all_pending_intents: Option<Vec<PendingIntent>>,
}

impl PartialEq for Notification {
    fn eq(&self, o: &Self) -> bool {
        let tok = match (&self.allowlist_token, &o.allowlist_token) {
            (None, None) => true,
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        };
        tok && self.version == o.version
            && self.when == o.when
            && self.creation_time == o.creation_time
            && self.small_icon == o.small_icon
            && self.number == o.number
            && self.content_intent == o.content_intent
            && self.delete_intent == o.delete_intent
            && self.ticker_text == o.ticker_text
            && self.ticker_view == o.ticker_view
            && self.content_view == o.content_view
            && self.large_icon == o.large_icon
            && self.defaults == o.defaults
            && self.flags == o.flags
            && self.sound == o.sound
            && self.audio_stream_type == o.audio_stream_type
            && self.audio_attributes == o.audio_attributes
            && self.vibrate == o.vibrate
            && self.led_argb == o.led_argb
            && self.led_on_ms == o.led_on_ms
            && self.led_off_ms == o.led_off_ms
            && self.icon_level == o.icon_level
            && self.full_screen_intent == o.full_screen_intent
            && self.priority == o.priority
            && self.category == o.category
            && self.group_key == o.group_key
            && self.sort_key == o.sort_key
            && self.extras == o.extras
            && self.actions == o.actions
            && self.big_content_view == o.big_content_view
            && self.heads_up_content_view == o.heads_up_content_view
            && self.visibility == o.visibility
            && self.public_version == o.public_version
            && self.color == o.color
            && self.channel_id == o.channel_id
            && self.timeout == o.timeout
            && self.shortcut_id == o.shortcut_id
            && self.locus_id == o.locus_id
            && self.badge_icon == o.badge_icon
            && self.settings_text == o.settings_text
            && self.group_alert_behavior == o.group_alert_behavior
            && self.bubble_metadata == o.bubble_metadata
            && self.allow_system_generated_contextual_actions == o.allow_system_generated_contextual_actions
            && self.fgs_defer_behavior == o.fgs_defer_behavior
            && self.all_pending_intents == o.all_pending_intents
    }
}

impl Default for Notification {
    /// `new Notification()` (Notification.java:2862): `when = currentTimeMillis` is left to the caller (0 here).
    fn default() -> Self {
        Notification {
            version: 1,
            allowlist_token: None,
            when: 0,
            creation_time: 0,
            small_icon: None,
            number: 0,
            content_intent: None,
            delete_intent: None,
            ticker_text: None,
            ticker_view: None,
            content_view: None,
            large_icon: None,
            defaults: 0,
            flags: 0,
            sound: None,
            audio_stream_type: -1, // STREAM_DEFAULT
            audio_attributes: None,
            vibrate: None,
            led_argb: 0,
            led_on_ms: 0,
            led_off_ms: 0,
            icon_level: 0,
            full_screen_intent: None,
            priority: 0,
            category: None,
            group_key: None,
            sort_key: None,
            extras: Some(Extras::empty()),
            actions: None,
            big_content_view: None,
            heads_up_content_view: None,
            visibility: 0, // VISIBILITY_PRIVATE
            public_version: None,
            color: 0, // COLOR_DEFAULT
            channel_id: None,
            timeout: 0,
            shortcut_id: None,
            locus_id: None,
            badge_icon: 0,
            settings_text: None,
            group_alert_behavior: 0,
            bubble_metadata: None,
            allow_system_generated_contextual_actions: true,
            fgs_defer_behavior: 0,
            all_pending_intents: None,
        }
    }
}

fn read_opt_rv(p: &mut Parcel) -> AbiResult<Option<RemoteViews>> {
    if p.read_i32()? != 0 { Ok(Some(RemoteViews::read(p)?)) } else { Ok(None) }
}
fn write_opt_rv(p: &mut Parcel, v: Option<&RemoteViews>) -> AbiResult<()> {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            v.write(p)?;
        }
    }
    Ok(())
}
fn read_opt_flagged<T>(p: &mut Parcel, f: impl FnOnce(&mut Parcel) -> AbiResult<T>) -> AbiResult<Option<T>> {
    if p.read_i32()? != 0 { Ok(Some(f(p)?)) } else { Ok(None) }
}

/// `Parcel.readArraySet` of `PendingIntent`s (each `readValue` -> VAL_PARCELABLE).
fn read_pending_intent_set(p: &mut Parcel) -> AbiResult<Option<Vec<PendingIntent>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        match rbabi_intent::Value::read(p)? {
            rbabi_intent::Value::Parcelable(rbabi_intent::ParcelableValue {
                class_name,
                payload: rbabi_intent::Payload::Binder(b),
            }) if class_name == PendingIntent::CLASS_NAME_STR => out.push(PendingIntent { binder: b.map(|b| b.0) }),
            other => {
                return Err(AbiError::unsupported(format!("allPendingIntents element is not a PendingIntent: {other:?}")))
            }
        }
    }
    Ok(Some(out))
}
fn write_pending_intent_set(p: &mut Parcel, v: Option<&[PendingIntent]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for pi in v {
                rbabi_intent::Value::Parcelable(rbabi_intent::ParcelableValue::from_binder(
                    PendingIntent::CLASS_NAME_STR,
                    pi.binder.clone(),
                ))
                .write(p);
            }
        }
    }
}

trait PiName {
    const CLASS_NAME_STR: &'static str;
}
impl PiName for PendingIntent {
    const CLASS_NAME_STR: &'static str = "android.app.PendingIntent";
}

impl Notification {
    /// `Notification.CREATOR.createFromParcel` (`Notification(Parcel)` :2889).
    pub fn read(p: &mut Parcel) -> AbiResult<Notification> {
        let version = p.read_i32()?;
        let allowlist_token = p.read_strong_binder()?;
        let when = p.read_i64()?;
        let creation_time = p.read_i64()?;
        let small_icon = read_opt_flagged(p, Icon::read)?;
        let number = p.read_i32()?;
        let content_intent = read_flagged_pi(p)?;
        let delete_intent = read_flagged_pi(p)?;
        let ticker_text = if p.read_i32()? != 0 { CharSeq::read(p)? } else { None };
        let ticker_view = read_opt_rv(p)?;
        let content_view = read_opt_rv(p)?;
        let large_icon = read_opt_flagged(p, Icon::read)?;
        let defaults = p.read_i32()?;
        let flags = p.read_i32()?;
        let sound = read_opt_flagged(p, |p| <Uri as Parcelable>::read_from_parcel(p).map_err(status_to_abi_intent))?;
        let audio_stream_type = p.read_i32()?;
        let audio_attributes = read_opt_flagged(p, AudioAttributes::read)?;
        let vibrate = p.read_i64_array()?;
        let led_argb = p.read_i32()?;
        let led_on_ms = p.read_i32()?;
        let led_off_ms = p.read_i32()?;
        let icon_level = p.read_i32()?;
        let full_screen_intent = read_flagged_pi(p)?;
        let priority = p.read_i32()?;
        let category = read_string8(p)?;
        let group_key = read_string8(p)?;
        let sort_key = read_string8(p)?;
        let extras = Extras::read(p)?;
        let actions = read_typed_array(p, Action::read)?;
        let big_content_view = read_opt_rv(p)?;
        let heads_up_content_view = read_opt_rv(p)?;
        let visibility = p.read_i32()?;
        let public_version = if p.read_i32()? != 0 { Some(Box::new(Notification::read(p)?)) } else { None };
        let color = p.read_i32()?;
        let channel_id = if p.read_i32()? != 0 { read_string8(p)? } else { None };
        let timeout = p.read_i64()?;
        let shortcut_id = if p.read_i32()? != 0 { read_string8(p)? } else { None };
        let locus_id = read_opt_flagged(p, LocusId::read)?;
        let badge_icon = p.read_i32()?;
        let settings_text = if p.read_i32()? != 0 { CharSeq::read(p)? } else { None };
        let group_alert_behavior = p.read_i32()?;
        let bubble_metadata = read_opt_flagged(p, BubbleMetadata::read)?;
        let allow_system_generated_contextual_actions = read_bool(p)?;
        let fgs_defer_behavior = p.read_i32()?;
        let all_pending_intents = read_pending_intent_set(p)?;
        Ok(Notification {
            version,
            allowlist_token,
            when,
            creation_time,
            small_icon,
            number,
            content_intent,
            delete_intent,
            ticker_text,
            ticker_view,
            content_view,
            large_icon,
            defaults,
            flags,
            sound,
            audio_stream_type,
            audio_attributes,
            vibrate,
            led_argb,
            led_on_ms,
            led_off_ms,
            icon_level,
            full_screen_intent,
            priority,
            category,
            group_key,
            sort_key,
            extras,
            actions,
            big_content_view,
            heads_up_content_view,
            visibility,
            public_version,
            color,
            channel_id,
            timeout,
            shortcut_id,
            locus_id,
            badge_icon,
            settings_text,
            group_alert_behavior,
            bubble_metadata,
            allow_system_generated_contextual_actions,
            fgs_defer_behavior,
            all_pending_intents,
        })
    }

    /// `Notification.writeToParcel` (without the typed-object marker an AIDL parameter adds).
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.version);
        p.write_strong_binder(self.allowlist_token.as_ref());
        p.write_i64(self.when);
        p.write_i64(self.creation_time);
        write_opt_icon(p, self.small_icon.as_ref())?;
        p.write_i32(self.number);
        write_flagged_pi(p, self.content_intent.as_ref());
        write_flagged_pi(p, self.delete_intent.as_ref());
        match &self.ticker_text {
            None => p.write_i32(0),
            Some(t) => {
                p.write_i32(1);
                CharSeq::write(Some(t), p);
            }
        }
        write_opt_rv(p, self.ticker_view.as_ref())?;
        write_opt_rv(p, self.content_view.as_ref())?;
        write_opt_icon(p, self.large_icon.as_ref())?;
        p.write_i32(self.defaults);
        p.write_i32(self.flags);
        match &self.sound {
            None => p.write_i32(0),
            Some(u) => {
                p.write_i32(1);
                u.write_to_parcel(p);
            }
        }
        p.write_i32(self.audio_stream_type);
        match &self.audio_attributes {
            None => p.write_i32(0),
            Some(a) => {
                p.write_i32(1);
                a.write(p)?;
            }
        }
        p.write_i64_array(self.vibrate.as_deref());
        p.write_i32(self.led_argb);
        p.write_i32(self.led_on_ms);
        p.write_i32(self.led_off_ms);
        p.write_i32(self.icon_level);
        write_flagged_pi(p, self.full_screen_intent.as_ref());
        p.write_i32(self.priority);
        write_string8(p, self.category.as_deref());
        write_string8(p, self.group_key.as_deref());
        write_string8(p, self.sort_key.as_deref());
        Extras::write(self.extras.as_ref(), p)?;
        write_typed_array(p, self.actions.as_deref(), |a, p| a.write(p))?;
        write_opt_rv(p, self.big_content_view.as_ref())?;
        write_opt_rv(p, self.heads_up_content_view.as_ref())?;
        p.write_i32(self.visibility);
        match &self.public_version {
            None => p.write_i32(0),
            Some(n) => {
                p.write_i32(1);
                n.write(p)?;
            }
        }
        p.write_i32(self.color);
        match &self.channel_id {
            None => p.write_i32(0),
            Some(c) => {
                p.write_i32(1);
                write_string8(p, Some(c));
            }
        }
        p.write_i64(self.timeout);
        match &self.shortcut_id {
            None => p.write_i32(0),
            Some(c) => {
                p.write_i32(1);
                write_string8(p, Some(c));
            }
        }
        match &self.locus_id {
            None => p.write_i32(0),
            Some(l) => {
                p.write_i32(1);
                l.write(p)?;
            }
        }
        p.write_i32(self.badge_icon);
        match &self.settings_text {
            None => p.write_i32(0),
            Some(t) => {
                p.write_i32(1);
                CharSeq::write(Some(t), p);
            }
        }
        p.write_i32(self.group_alert_behavior);
        match &self.bubble_metadata {
            None => p.write_i32(0),
            Some(b) => {
                p.write_i32(1);
                b.write(p)?;
            }
        }
        write_bool(p, self.allow_system_generated_contextual_actions);
        p.write_i32(self.fgs_defer_behavior);
        write_pending_intent_set(p, self.all_pending_intents.as_deref());
        Ok(())
    }

    // ---- typed access ---------------------------------------------------------------------------

    pub fn extras_ref(&self) -> Option<&Extras> {
        self.extras.as_ref()
    }
    /// `Notification.getChannelId()`.
    pub fn channel_id(&self) -> Option<&str> {
        self.channel_id.as_deref()
    }
    /// `Notification.hasAppProvidedWhen()` (:4602).
    pub fn has_app_provided_when(&self) -> bool {
        self.when != 0 && self.when != self.creation_time
    }
    /// `Notification.isGroupSummary()`.
    pub fn is_group_summary(&self) -> bool {
        self.group_key.is_some() && self.flags & crate::keys::FLAG_GROUP_SUMMARY != 0
    }
    pub fn title(&self) -> Option<String> {
        self.extras.as_ref()?.get_text(crate::keys::EXTRA_TITLE)
    }
    pub fn text(&self) -> Option<String> {
        self.extras.as_ref()?.get_text(crate::keys::EXTRA_TEXT)
    }
    pub fn template(&self) -> Option<String> {
        self.extras.as_ref()?.get_string(crate::keys::EXTRA_TEMPLATE)
    }

    /// All `PendingIntent`s the notification refers to directly (not those inside `RemoteViews` / extras).
    pub fn direct_pending_intents(&self) -> Vec<&PendingIntent> {
        let mut v = vec![];
        v.extend(self.content_intent.iter());
        v.extend(self.delete_intent.iter());
        v.extend(self.full_screen_intent.iter());
        for a in self.actions.iter().flatten().flatten() {
            v.extend(a.action_intent.iter());
        }
        if let Some(b) = &self.bubble_metadata {
            v.extend(b.pending_intent.iter());
            v.extend(b.delete_intent.iter());
        }
        v
    }
}
crate::impl_parcelable!(Notification);

fn write_opt_icon(p: &mut Parcel, i: Option<&Icon>) -> AbiResult<()> {
    match i {
        None => p.write_i32(0),
        Some(i) => {
            p.write_i32(1);
            i.write(p)?;
        }
    }
    Ok(())
}

fn status_to_abi_intent(st: rbbinder::StatusT) -> AbiError {
    rbabi_intent::value::status_to_abi(st)
}

#[cfg(test)]
mod tests;
