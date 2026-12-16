//! `Notification` <-> `rbnotify::NotificationData`: the flat decode the core wants, and the write-back of what the
//! core adjusted (`fixNotification`) plus the permission gated extras the service must strip
//! (NotificationManagerService.java:9139-9215).
//!
//! The decode follows `docs/core/rbnotify.md` ("Filling `NotificationData`"). Everything the core cannot see stays in
//! the parcelable: the adapter keeps the whole [`Notification`] under the [`BlobRef`] this module obtains from a
//! [`HandleStore`].

use rbabi_intent::PendingIntent;
use rbnotify::{
    ActionData, BlobRef, BubbleData, CallData, CallType, CustomViews, IconRef, LightData, MediaData, MessageData,
    MessagingData, NotificationData, PendingIntentRef, Progress, RemoteInputData, StyleKind,
};

use crate::extras::Extras;
use crate::icon::Icon;
use crate::keys::*;
use crate::notification::{Action, Notification, RemoteInput};
use crate::person::{self, Person};
use crate::region::Region;

/// What the adapter keeps for the handles inside [`NotificationData`] (the core never looks inside them).
pub trait HandleStore {
    /// Remember the whole parcelable (the core hands the handle back in `ShellNotification.data.parcel`).
    fn store_notification(&mut self, n: &Notification) -> BlobRef;
    fn store_extras(&mut self, e: &Extras) -> BlobRef;
    /// An opaque parcelable (a `MediaSession.Token`...), by its bytes.
    fn store_blob(&mut self, class_name: &str, data: &Region) -> BlobRef;
    /// Intern an icon by content (equal icons must share a handle: `Icon.sameAs`).
    fn intern_icon(&mut self, icon: &Icon) -> IconRef;
    /// Intern a `PendingIntent`; `immutable` is `PendingIntent.FLAG_IMMUTABLE` (asked of the activity manager).
    fn intern_pending_intent(&mut self, pi: &PendingIntent) -> PendingIntentRef;
    /// The reverse of [`HandleStore::intern_pending_intent`].
    fn pending_intent(&self, r: PendingIntentRef) -> Option<PendingIntent>;
}

fn pi(store: &mut dyn HandleStore, p: &Option<PendingIntent>) -> Option<PendingIntentRef> {
    p.as_ref().map(|p| store.intern_pending_intent(p))
}

fn icon_from_extra(e: &Extras, key: &str) -> Option<Icon> {
    let (cls, region) = e.get_parcelable(key)?;
    if cls != "android.graphics.drawable.Icon" {
        return None;
    }
    Icon::read(&mut region.reader().ok()?).ok()
}

fn person_from_extra(e: &Extras, key: &str) -> Option<Person> {
    let (cls, region) = e.get_parcelable(key)?;
    if cls != person::CLASS_NAME {
        return None;
    }
    Person::read(&mut region.reader().ok()?).ok()
}

fn remote_input_data(r: &RemoteInput) -> RemoteInputData {
    RemoteInputData {
        result_key: r.result_key.clone().unwrap_or_default(),
        label: r.label.as_ref().map(|l| l.to_plain_string()),
        choices: r.choices.iter().flatten().flatten().map(|c| c.to_plain_string()).collect(),
        allow_free_form: r.allow_free_form_input(),
        allowed_data_types: r.allowed_data_types.clone().unwrap_or_default(),
        edit_choices_before_sending: r.edit_choices_before_sending,
    }
}

fn action_data(a: &Action, store: &mut dyn HandleStore) -> ActionData {
    let mut remote_inputs: Vec<RemoteInputData> = a.remote_inputs().map(remote_input_data).collect();
    // data-only inputs live in the action extras (Action.Builder.build, Notification.java:2440)
    if let Some(ex) = &a.extras {
        if let Some(items) = ex.get_parcelable_array(EXTRA_DATA_ONLY_INPUTS) {
            for (cls, region) in items {
                if cls == "android.app.RemoteInput" {
                    if let Ok(mut rp) = region.reader() {
                        if let Ok(r) = RemoteInput::read(&mut rp) {
                            remote_inputs.push(remote_input_data(&r));
                        }
                    }
                }
            }
        }
    }
    ActionData {
        title: a.title.as_ref().map(|t| t.to_plain_string()).unwrap_or_default(),
        icon: a.icon.as_ref().map(|i| store.intern_icon(i)),
        intent: pi(store, &a.action_intent),
        remote_inputs,
        semantic_action: a.semantic_action,
        allow_generated_replies: a.allow_generated_replies,
        is_contextual: a.is_contextual,
        authentication_required: a.authentication_required,
        extras: a.extras.as_ref().filter(|e| !e.is_empty()).map(|e| store.store_extras(e)),
    }
}

fn messages(e: &Extras, key: &str, store: &mut dyn HandleStore) -> Vec<MessageData> {
    let Some(bundles) = e.get_bundle_array(key) else { return vec![] };
    bundles
        .iter()
        .map(|b| {
            let sender = person_from_extra(b, MSG_KEY_SENDER_PERSON);
            MessageData {
                text: b.get_text(MSG_KEY_TEXT).unwrap_or_default(),
                timestamp_ms: b.get_long(MSG_KEY_TIMESTAMP),
                sender_name: sender
                    .as_ref()
                    .and_then(|p| p.name.as_ref().map(|n| n.to_plain_string()))
                    .or_else(|| b.get_text(MSG_KEY_SENDER)),
                sender_key: sender.as_ref().and_then(|p| p.key.clone()),
                sender_icon: sender.as_ref().and_then(|p| p.icon.as_ref()).map(|i| store.intern_icon(i)),
                data_mime_type: b.get_string(MSG_KEY_DATA_MIME_TYPE),
                data_uri: b.get_string(MSG_KEY_DATA_URI),
            }
        })
        .collect()
}

/// Decodes a notification for the core. `public_version` is decoded recursively (without a blob of its own).
pub fn notification_to_data(n: &Notification, store: &mut dyn HandleStore) -> NotificationData {
    decode(n, store, true)
}

fn decode(n: &Notification, store: &mut dyn HandleStore, top: bool) -> NotificationData {
    let empty = Extras::empty();
    let e = n.extras.as_ref().unwrap_or(&empty);
    let template = e.get_string(EXTRA_TEMPLATE);
    let style = StyleKind::from_template(template.as_deref());

    let has_progress = e.contains_key(EXTRA_PROGRESS_MAX) || e.contains_key(EXTRA_PROGRESS_INDETERMINATE);
    let progress = has_progress.then(|| Progress {
        max: e.get_int(EXTRA_PROGRESS_MAX),
        value: e.get_int(EXTRA_PROGRESS),
        indeterminate: e.get_bool(EXTRA_PROGRESS_INDETERMINATE),
    });

    let messaging = (style == StyleKind::Messaging).then(|| MessagingData {
        conversation_title: e.get_text(EXTRA_CONVERSATION_TITLE),
        user_display_name: person_from_extra(e, EXTRA_MESSAGING_PERSON)
            .and_then(|p| p.name.map(|n| n.to_plain_string()))
            .or_else(|| e.get_text(EXTRA_SELF_DISPLAY_NAME)),
        is_group_conversation: e.get_bool(EXTRA_IS_GROUP_CONVERSATION),
        messages: messages(e, EXTRA_MESSAGES, store),
        history_messages: messages(e, EXTRA_HISTORIC_MESSAGES, store),
        conversation_icon: icon_from_extra(e, EXTRA_CONVERSATION_ICON).map(|i| store.intern_icon(&i)),
    });

    let media = matches!(style, StyleKind::Media | StyleKind::DecoratedMediaCustomView).then(|| MediaData {
        session_token: e.get_parcelable(EXTRA_MEDIA_SESSION).map(|(cls, r)| store.store_blob(&cls, &r)),
        compact_view_actions: e.get_int_array(EXTRA_COMPACT_ACTIONS).unwrap_or_default(),
    });

    let call = (style == StyleKind::Call).then(|| {
        let person = person_from_extra(e, EXTRA_CALL_PERSON);
        CallData {
            call_type: match e.get_int(EXTRA_CALL_TYPE) {
                1 => CallType::Incoming,
                2 => CallType::Ongoing,
                3 => CallType::Screening,
                _ => CallType::Unknown,
            },
            person_name: person.as_ref().and_then(|p| p.name.as_ref().map(|n| n.to_plain_string())),
            person_icon: person.as_ref().and_then(|p| p.icon.as_ref()).map(|i| store.intern_icon(i)),
            verification_text: e.get_text(EXTRA_VERIFICATION_TEXT),
            verification_icon: icon_from_extra(e, EXTRA_VERIFICATION_ICON).map(|i| store.intern_icon(&i)),
            is_video_call: e.get_bool(EXTRA_CALL_IS_VIDEO),
        }
    });

    let mut people: Vec<String> = e
        .get_parcelable_list(EXTRA_PEOPLE_LIST)
        .unwrap_or_default()
        .into_iter()
        .filter(|(c, _)| c == person::CLASS_NAME)
        .filter_map(|(_, r)| Person::read(&mut r.reader().ok()?).ok())
        .filter_map(|p| p.uri)
        .collect();
    if let Some(legacy) = e.get_string_array(EXTRA_PEOPLE) {
        people.extend(legacy.into_iter().flatten());
    }

    let public = n.public_version.as_ref().map(|p| Box::new(decode(p, store, false)));
    let pub_views = public.as_ref().map(|p| p.custom_views).unwrap_or_default();

    NotificationData {
        parcel: top.then(|| store.store_notification(n)),
        extras: n.extras.as_ref().filter(|e| !e.is_empty()).map(|e| store.store_extras(e)),
        flags: n.flags,
        channel_id: n.channel_id.clone(),
        group: n.group_key.clone(),
        sort_key: n.sort_key.clone(),
        group_alert_behavior: n.group_alert_behavior,
        category: n.category.clone(),
        priority: n.priority,
        visibility: n.visibility,
        color: n.color,
        number: n.number,
        shortcut_id: n.shortcut_id.clone(),
        local_id: n.locus_id.as_ref().and_then(|l| l.0.clone()),
        when_ms: n.when,
        has_app_provided_when: n.has_app_provided_when(),
        timeout_after_ms: n.timeout,
        defaults: n.defaults,
        foreground_service_type: 0,
        colorized_requested: e.get_bool(EXTRA_COLORIZED),
        request_promoted_ongoing: e.get_bool(EXTRA_REQUEST_PROMOTED_ONGOING),
        small_icon: n.small_icon.as_ref().map(|i| store.intern_icon(i)),
        large_icon: n.large_icon.as_ref().map(|i| store.intern_icon(i)),
        content_intent: pi(store, &n.content_intent),
        delete_intent: pi(store, &n.delete_intent),
        full_screen_intent: pi(store, &n.full_screen_intent),
        bubble: n.bubble_metadata.as_ref().map(|b| BubbleData {
            intent: pi(store, &b.pending_intent),
            flags: b.flags,
            shortcut_id: b.shortcut_id.clone(),
        }),
        public_version: public.map(|b| b),
        title: e.get_text(EXTRA_TITLE),
        text: e.get_text(EXTRA_TEXT),
        sub_text: e.get_text(EXTRA_SUB_TEXT),
        info_text: e.get_text(EXTRA_INFO_TEXT),
        summary_text: e.get_text(EXTRA_SUMMARY_TEXT),
        big_text: e.get_text(EXTRA_BIG_TEXT),
        big_content_title: e.get_text(EXTRA_TITLE_BIG),
        ticker_text: n.ticker_text.as_ref().map(|t| t.to_plain_string()),
        text_lines: e.get_char_sequence_array(EXTRA_TEXT_LINES).unwrap_or_default().into_iter().flatten().map(|c| c.to_plain_string()).collect(),
        progress,
        show_when: e.get_bool(EXTRA_SHOW_WHEN),
        uses_chronometer: e.get_bool(EXTRA_SHOW_CHRONOMETER),
        chronometer_count_down: e.get_bool(EXTRA_CHRONOMETER_COUNT_DOWN),
        big_picture: icon_from_extra(e, EXTRA_PICTURE_ICON).map(|i| store.intern_icon(&i)).or_else(|| {
            let (cls, r) = e.get_parcelable(EXTRA_PICTURE)?;
            if cls != "android.graphics.Bitmap" {
                return None;
            }
            let bmp = crate::bitmap::Bitmap::read(&mut r.reader().ok()?).ok()?;
            Some(store.intern_icon(&Icon::with_bitmap(bmp)))
        }),
        style,
        messaging,
        media,
        call,
        actions: n.actions.iter().flatten().flatten().map(|a| action_data(a, store)).collect(),
        people,
        custom_views: CustomViews {
            content: n.content_view.is_some(),
            big: n.big_content_view.is_some(),
            heads_up: n.heads_up_content_view.is_some(),
            public_content: n.public_version.as_ref().is_some_and(|p| p.content_view.is_some()) || pub_views.content,
            public_big: n.public_version.as_ref().is_some_and(|p| p.big_content_view.is_some()) || pub_views.big,
            public_heads_up: n.public_version.as_ref().is_some_and(|p| p.heads_up_content_view.is_some()) || pub_views.heads_up,
        },
        sound: n.sound.as_ref().map(|u| u.to_string()),
        audio_usage: n.audio_attributes.as_ref().map(|a| a.usage).unwrap_or(0),
        vibrate: n.vibrate.clone(),
        lights: (n.flags & FLAG_SHOW_LIGHTS != 0)
            .then(|| LightData { argb: n.led_argb, on_ms: n.led_on_ms, off_ms: n.led_off_ms }),
    }
}

/// Writes back what the core adjusted in `NotificationData` (`fixNotification`: flags, a defaulted timeout, the full
/// screen intent it dropped or the content intent it substituted, group / sort key) into the parcelable that goes to
/// listeners and to `getActiveNotifications` callers.
pub fn apply_adjusted(n: &mut Notification, adjusted: &NotificationData, store: &dyn HandleStore) {
    n.flags = adjusted.flags;
    n.timeout = adjusted.timeout_after_ms;
    n.group_key = adjusted.group.clone();
    n.sort_key = adjusted.sort_key.clone();
    if adjusted.full_screen_intent.is_none() {
        n.full_screen_intent = None;
    }
    match adjusted.content_intent {
        Some(r) => {
            if let Some(p) = store.pending_intent(r) {
                n.content_intent = Some(p);
            }
        }
        None => n.content_intent = None,
    }
}

/// Which permission gated extras a poster may keep (NotificationManagerService.java:9139-9215).
#[derive(Debug, Clone, Copy, Default)]
pub struct ExtraPermissions {
    /// `MEDIA_CONTENT_CONTROL`: `EXTRA_MEDIA_REMOTE_DEVICE/ICON/INTENT` (media styles only).
    pub media_content_control: bool,
    /// `SUBSTITUTE_NOTIFICATION_APP_NAME`: `EXTRA_SUBSTITUTE_APP_NAME`.
    pub substitute_app_name: bool,
    /// `HIDE_STATUS_BAR_NOTIFICATION`: `EXTRA_HIDE_STATUS_BAR_NOTIFICATION` (flag `android.app.hide_status_bar_notification`
    /// is true; with it off the extra is always removed).
    pub hide_status_bar_notification: bool,
}

/// Removes the permission gated extras the poster does not hold the permission for. Returns the number removed.
pub fn strip_gated_extras(n: &mut Notification, perms: ExtraPermissions) -> usize {
    let Some(e) = &n.extras else { return 0 };
    let is_media = matches!(
        StyleKind::from_template(e.get_string(EXTRA_TEMPLATE).as_deref()),
        StyleKind::Media | StyleKind::DecoratedMediaCustomView
    );
    let mut drop: Vec<&str> = vec![];
    if is_media && !perms.media_content_control {
        drop.extend([EXTRA_MEDIA_REMOTE_DEVICE, EXTRA_MEDIA_REMOTE_ICON, EXTRA_MEDIA_REMOTE_INTENT]);
    }
    if !perms.substitute_app_name {
        drop.push(EXTRA_SUBSTITUTE_APP_NAME);
    }
    if !perms.hide_status_bar_notification {
        drop.push(EXTRA_HIDE_STATUS_BAR_NOTIFICATION);
    }
    let present: Vec<&str> = drop.into_iter().filter(|k| e.contains_key(k)).collect();
    if present.is_empty() {
        return 0;
    }
    match e.without_keys(&present) {
        Ok(ne) => {
            n.extras = Some(ne);
            present.len()
        }
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extras::ExtrasBuilder;
    use rbbinder::{FnService, Parcel, SpIBinder};
    use std::collections::HashMap;

    #[derive(Default)]
    struct Store {
        notifs: Vec<Notification>,
        pis: Vec<PendingIntent>,
        icons: Vec<Icon>,
        blobs: HashMap<u64, String>,
    }
    impl HandleStore for Store {
        fn store_notification(&mut self, n: &Notification) -> BlobRef {
            self.notifs.push(n.clone());
            BlobRef(self.notifs.len() as u64)
        }
        fn store_extras(&mut self, _e: &Extras) -> BlobRef {
            BlobRef(1000)
        }
        fn store_blob(&mut self, class_name: &str, _d: &Region) -> BlobRef {
            let id = 2000 + self.blobs.len() as u64;
            self.blobs.insert(id, class_name.into());
            BlobRef(id)
        }
        fn intern_icon(&mut self, icon: &Icon) -> IconRef {
            if let Some(i) = self.icons.iter().position(|x| x == icon) {
                return IconRef(i as u64);
            }
            self.icons.push(icon.clone());
            IconRef(self.icons.len() as u64 - 1)
        }
        fn intern_pending_intent(&mut self, pi: &PendingIntent) -> PendingIntentRef {
            let i = self.pis.iter().position(|x| x == pi).unwrap_or_else(|| {
                self.pis.push(pi.clone());
                self.pis.len() - 1
            });
            PendingIntentRef { handle: i as u64, immutable: true }
        }
        fn pending_intent(&self, r: PendingIntentRef) -> Option<PendingIntent> {
            self.pis.get(r.handle as usize).cloned()
        }
    }

    fn binder() -> SpIBinder {
        fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
            0
        }
        SpIBinder::new_local(FnService { descriptor: "t.I".into(), f: noop })
    }

    #[test]
    fn decodes_messaging_style_with_actions() {
        let tok = binder();
        let pi = PendingIntent::new(tok.clone());
        let mut n = Notification::default();
        n.channel_id = Some("chat".into());
        n.group_key = Some("g".into());
        n.flags = FLAG_AUTO_CANCEL;
        n.when = 100;
        n.creation_time = 50;
        n.small_icon = Some(Icon::with_resource("com.a", 5));
        n.content_intent = Some(pi.clone());
        let mut reply = Action::new("Reply");
        reply.action_intent = Some(pi);
        reply.semantic_action = 1;
        reply.remote_inputs = Some(vec![Some(RemoteInput {
            result_key: Some("r".into()),
            label: Some("Reply".into()),
            choices: None,
            flags: 1,
            edit_choices_before_sending: 0,
            extras: Some(Extras::empty()),
            allowed_data_types: None,
        })]);
        n.actions = Some(vec![Some(reply)]);
        let msg = ExtrasBuilder::new()
            .char_sequence("text", &"hi there".into())
            .long("time", 77)
            .char_sequence("sender", &"Bob".into())
            .build();
        n.extras = Some(
            ExtrasBuilder::new()
                .char_sequence(EXTRA_TITLE, &"Chat".into())
                .char_sequence(EXTRA_TEXT, &"hi there".into())
                .string(EXTRA_TEMPLATE, "android.app.Notification$MessagingStyle")
                .char_sequence(EXTRA_CONVERSATION_TITLE, &"Group".into())
                .boolean(EXTRA_IS_GROUP_CONVERSATION, true)
                .bundle_array(EXTRA_MESSAGES, &[msg])
                .int(EXTRA_PROGRESS_MAX, 10)
                .int(EXTRA_PROGRESS, 4)
                .build(),
        );
        let mut st = Store::default();
        let d = notification_to_data(&n, &mut st);
        assert_eq!(d.channel_id.as_deref(), Some("chat"));
        assert_eq!(d.style, StyleKind::Messaging);
        assert_eq!(d.title.as_deref(), Some("Chat"));
        assert!(d.has_app_provided_when);
        assert_eq!(d.progress, Some(Progress { max: 10, value: 4, indeterminate: false }));
        let m = d.messaging.unwrap();
        assert_eq!(m.conversation_title.as_deref(), Some("Group"));
        assert!(m.is_group_conversation);
        assert_eq!(m.messages.len(), 1);
        assert_eq!(m.messages[0].text, "hi there");
        assert_eq!(m.messages[0].sender_name.as_deref(), Some("Bob"));
        assert_eq!(m.messages[0].timestamp_ms, 77);
        assert_eq!(d.actions.len(), 1);
        assert!(d.actions[0].remote_inputs[0].allow_free_form);
        assert_eq!(d.actions[0].intent, d.content_intent, "the same PendingIntent interns to the same handle");
        assert!(d.parcel.is_some());
        assert_eq!(st.notifs.len(), 1);
    }

    #[test]
    fn apply_adjusted_patches_flags_and_intents() {
        let tok = binder();
        let mut n = Notification::default();
        n.full_screen_intent = Some(PendingIntent::new(tok.clone()));
        n.flags = FLAG_ONGOING_EVENT;
        let mut st = Store::default();
        let mut d = notification_to_data(&n, &mut st);
        d.flags |= FLAG_NO_CLEAR;
        d.full_screen_intent = None;
        d.timeout_after_ms = 3 * 24 * 3600 * 1000;
        d.content_intent = Some(st.intern_pending_intent(&PendingIntent::new(tok)));
        apply_adjusted(&mut n, &d, &st);
        assert_eq!(n.flags, FLAG_ONGOING_EVENT | FLAG_NO_CLEAR);
        assert!(n.full_screen_intent.is_none());
        assert!(n.content_intent.is_some());
        assert_eq!(n.timeout, 259_200_000);
    }

    #[test]
    fn strips_permission_gated_extras() {
        let mut n = Notification::default();
        n.extras = Some(
            ExtrasBuilder::new()
                .string(EXTRA_TEMPLATE, "android.app.Notification$MediaStyle")
                .string(EXTRA_MEDIA_REMOTE_DEVICE, "dev")
                .string(EXTRA_SUBSTITUTE_APP_NAME, "Fake")
                .boolean(EXTRA_HIDE_STATUS_BAR_NOTIFICATION, true)
                .string(EXTRA_TITLE, "keep")
                .build(),
        );
        assert_eq!(strip_gated_extras(&mut n.clone(), ExtraPermissions { media_content_control: true, substitute_app_name: true, hide_status_bar_notification: true }), 0);
        assert_eq!(strip_gated_extras(&mut n, ExtraPermissions::default()), 3);
        let e = n.extras.unwrap();
        assert!(!e.contains_key(EXTRA_MEDIA_REMOTE_DEVICE) && !e.contains_key(EXTRA_SUBSTITUTE_APP_NAME));
        assert_eq!(e.get_string(EXTRA_TITLE).as_deref(), Some("keep"));
    }

    #[allow(dead_code)]
    fn _types(_: person::Person, _: BlobRef) {}
}
