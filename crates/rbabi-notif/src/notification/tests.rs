use super::*;
use crate::bitmap::{Bitmap, BitmapBlob};
use crate::extras::ExtrasBuilder;
use crate::keys::*;
use crate::person::Person;
use crate::remoteviews::*;
use rbabi_app::FdHandle;
use rbbinder::{FnService, Parcel, SpIBinder};
use std::os::fd::{FromRawFd, OwnedFd};

fn binder() -> SpIBinder {
    fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        0
    }
    SpIBinder::new_local(FnService { descriptor: "t.I".to_string(), f: noop })
}

fn memfd() -> FdHandle {
    // SAFETY: memfd_create returns a fresh descriptor that we own.
    let raw = unsafe { libc::memfd_create(c"nt".as_ptr(), 0) };
    assert!(raw >= 0);
    FdHandle::new(unsafe { OwnedFd::from_raw_fd(raw) })
}

#[test]
fn golden_minimal_notification() {
    let mut n = Notification::default();
    n.when = 1000;
    n.creation_time = 1000;
    let mut p = Parcel::new();
    n.write(&mut p).unwrap();
    let w = |v: &[i32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    // derived from writeToParcelImpl (Notification.java:3698-3871), one word per line group
    let mut want: Vec<u8> = vec![];
    want.extend(w(&[1])); // version
    want.extend(w(&[0x7362_2a85u32 as i32, 0x17f, 0, 0, 0, 0, 0])); // null strong binder + stability word
    want.extend(w(&[1000, 0, 1000, 0])); // when, creationTime
    want.extend(w(&[0, 0, 0, 0, 0, 0, 0, 0])); // smallIcon, number, content, delete, ticker, tickerView, contentView, largeIcon
    want.extend(w(&[0, 0])); // defaults, flags
    want.extend(w(&[0, -1, 0, -1])); // sound, audioStreamType, audioAttributes, vibrate (null long[])
    want.extend(w(&[0, 0, 0, 0])); // led argb/on/off, iconLevel
    want.extend(w(&[0, 0])); // fullScreenIntent, priority
    want.extend(w(&[-1, -1, -1])); // category, group, sortKey (String8 null)
    want.extend(w(&[0])); // extras: empty bundle is the word 0
    want.extend(w(&[-1])); // actions (null typed array)
    want.extend(w(&[0, 0, 0, 0])); // bigContentView, headsUp, visibility, publicVersion
    want.extend(w(&[0, 0, 0, 0])); // color, hasChannel, timeout (long)
    want.extend(w(&[0, 0, 0, 0, 0, 0])); // hasShortcut, hasLocus, badgeIcon, hasSettingsText, groupAlertBehavior, hasBubble
    want.extend(w(&[1, 0])); // allowSystemGeneratedContextualActions, fgsDeferBehavior
    want.extend(w(&[-1])); // allPendingIntents (null ArraySet)
    assert_eq!(p.data(), &want[..], "got {} want {}", p.hex(), Parcel::from_bytes(want.clone()).hex());
    p.rewind();
    let r = Notification::read(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0);
    assert_eq!(r, n);
}

fn rich(token: &SpIBinder) -> Notification {
    let pi = PendingIntent::new(token.clone());
    let mut n = Notification::default();
    n.allowlist_token = Some(token.clone());
    n.when = 1_700_000_000_000;
    n.creation_time = 1_699_999_999_999;
    n.small_icon = Some(Icon::with_resource("com.example", 0x7f080001));
    n.large_icon = Some(Icon::with_bitmap(Bitmap::in_place(2, 2, 4, vec![7; 16])));
    n.content_intent = Some(pi.clone());
    n.delete_intent = Some(pi.clone());
    n.full_screen_intent = Some(pi.clone());
    n.ticker_text = Some(CharSeq::plain("ticker"));
    n.defaults = 1 | 2;
    n.flags = FLAG_ONGOING_EVENT | FLAG_AUTO_CANCEL;
    n.sound = Some(Uri::parse("content://settings/system/notification_sound"));
    n.audio_attributes = Some(AudioAttributes::simple(5, 4));
    n.vibrate = Some(vec![0, 100, 50, 100]);
    n.led_argb = 0xff00ff00u32 as i32;
    n.led_on_ms = 500;
    n.led_off_ms = 500;
    n.priority = 1;
    n.category = Some("msg".into());
    n.group_key = Some("g1".into());
    n.sort_key = Some("0001".into());
    n.visibility = 1;
    n.color = 0xff0000ffu32 as i32;
    n.channel_id = Some("chat".into());
    n.timeout = 60_000;
    n.shortcut_id = Some("sc".into());
    n.locus_id = Some(LocusId(Some("loc".into())));
    n.badge_icon = 2;
    n.settings_text = Some(CharSeq::plain("settings"));
    n.group_alert_behavior = 1;
    n.bubble_metadata = Some(BubbleMetadata {
        pending_intent: Some(pi.clone()),
        icon: Some(Icon::with_resource("com.example", 5)),
        desired_height: 600,
        flags: 1,
        delete_intent: None,
        desired_height_res_id: 0,
        shortcut_id: Some("sc".into()),
    });
    let mut reply = Action::new("Reply");
    reply.icon = Some(Icon::with_resource("com.example", 9));
    reply.action_intent = Some(pi.clone());
    reply.semantic_action = SEMANTIC_ACTION_REPLY;
    reply.remote_inputs = Some(vec![Some(RemoteInput {
        result_key: Some("key_reply".into()),
        label: Some(CharSeq::plain("Reply...")),
        choices: Some(vec![Some("Yes".into()), Some("No".into())]),
        flags: 1,
        edit_choices_before_sending: 0,
        extras: Some(Extras::empty()),
        allowed_data_types: Some(vec!["image/png".into()]),
    })]);
    n.actions = Some(vec![Some(reply), Some(Action::new("Dismiss"))]);
    let msg = ExtrasBuilder::new().char_sequence("text", &"hello".into()).long("time", 5).build();
    n.extras = Some(
        ExtrasBuilder::new()
            .char_sequence(EXTRA_TITLE, &"Alice".into())
            .char_sequence(EXTRA_TEXT, &"hello".into())
            .string(EXTRA_TEMPLATE, "android.app.Notification$MessagingStyle")
            .boolean(EXTRA_SHOW_WHEN, true)
            .int(EXTRA_PROGRESS, 3)
            .int(EXTRA_PROGRESS_MAX, 10)
            .bundle_array(EXTRA_MESSAGES, &[msg])
            .parcelable(EXTRA_LARGE_ICON_BIG, "android.graphics.drawable.Icon", |p| {
                let mut b = Bitmap::in_place(1, 1, 4, vec![1, 2, 3, 4]);
                b.blob = BitmapBlob::Ashmem { size: 4, fd: memfd() };
                Icon::with_bitmap(b).write(p).unwrap();
            })
            .list(EXTRA_PEOPLE_LIST, 1, |p| {
                p.write_i32(crate::extras::VAL_PARCELABLE);
                let lp = p.data_position();
                p.write_i32(-1);
                let s = p.data_position();
                p.write_string16(Some("android.app.Person"));
                Person::named("Alice").write(p).unwrap();
                let e = p.data_position();
                p.set_data_position(lp).unwrap();
                p.write_i32((e - s) as i32);
                p.set_data_position(e).unwrap();
            })
            .build(),
    );
    n.all_pending_intents = Some(vec![pi]);
    // a custom content view
    n.content_view = Some(RemoteViews {
        bitmap_cache: Some(Some(vec![Some(Bitmap::in_place(1, 1, 4, vec![9; 4]))])),
        collection_cache: Some(vec![]),
        body: Body::Normal {
            application: None,
            package: None,
            ideal_size: None,
            layout_id: 0x7f0d0003,
            view_id: -1,
            light_background_layout_id: 0,
            actions: vec![
                view_text(1, "custom"),
                crate::remoteviews::ViewAction::BitmapReflection { view_id: 2, method_name: Some("setImageBitmap".into()), bitmap_id: 0 },
            ],
        },
        apply_flags: 0,
        provider_instance_id: -1,
        has_draw_instructions: false,
    });
    let mut public = Notification::default();
    public.allowlist_token = Some(token.clone());
    public.small_icon = Some(Icon::with_resource("com.example", 1));
    public.extras = Some(ExtrasBuilder::new().char_sequence(EXTRA_TITLE, &"Hidden".into()).build());
    public.channel_id = Some("chat".into());
    n.public_version = Some(Box::new(public));
    n
}

#[allow(non_snake_case)]
fn view_text(view_id: i32, s: &str) -> crate::remoteviews::ViewAction {
    crate::remoteviews::ViewAction::Reflection {
        view_id,
        method_name: Some("setText".into()),
        ty: R_CHAR_SEQUENCE,
        value: ReflectionValue::CharSequence(Some(s.into())),
    }
}

#[test]
fn rich_notification_roundtrips_exactly() {
    let token = binder();
    let n = rich(&token);
    let mut p = Parcel::new();
    n.write(&mut p).unwrap();
    assert!(take_write_error().is_none());
    assert!(p.has_file_descriptors(), "the ashmem bitmap inside the extras keeps its descriptor");
    let bytes = p.data().to_vec();
    p.rewind();
    let r = Notification::read(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0, "the whole parcel was consumed");
    assert_eq!(r, n);
    // read -> write == original bytes (binder objects are re-written at the same places)
    let mut q = Parcel::new();
    r.write(&mut q).unwrap();
    assert_eq!(q.data().len(), bytes.len());
    assert!(crate::region::eq_modulo_objects(q.data(), &bytes), "bytes differ beyond the fd numbers");
    assert!(q.has_file_descriptors());
    // typed access
    assert_eq!(r.title().as_deref(), Some("Alice"));
    assert_eq!(r.template().as_deref(), Some("android.app.Notification$MessagingStyle"));
    assert_eq!(r.channel_id(), Some("chat"));
    assert!(r.has_app_provided_when());
    assert_eq!(r.direct_pending_intents().len(), 5); // content, delete, full screen, reply action, bubble
    let msgs = r.extras.as_ref().unwrap().get_bundle_array(EXTRA_MESSAGES).unwrap();
    assert_eq!(msgs[0].get_text("text").as_deref(), Some("hello"));
    let people = r.extras.as_ref().unwrap().get_parcelable_list(EXTRA_PEOPLE_LIST).unwrap();
    assert_eq!(people[0].0, "android.app.Person");
}

#[test]
fn nested_public_version_has_its_own_trailing_set() {
    let token = binder();
    let n = rich(&token);
    let mut p = Parcel::new();
    n.public_version.as_ref().unwrap().write(&mut p).unwrap();
    // version word first, last word is the (null) arraySet
    assert_eq!(&p.data()[..4], &[1, 0, 0, 0]);
    assert_eq!(&p.data()[p.data_size() - 4..], &[255, 255, 255, 255]);
}

#[test]
fn parcelable_impl_matches_typed_object_framing() {
    // an AIDL `in Notification` is writeTypedObject: int 1 + the parcelable
    let mut n = Notification::default();
    n.channel_id = Some("c".into());
    let mut p = Parcel::new();
    rbbinder::parcelable::write_typed_object(&mut p, Some(&n));
    assert_eq!(&p.data()[..8], &[1, 0, 0, 0, 1, 0, 0, 0]);
    p.rewind();
    let r: Notification = rbbinder::parcelable::read_typed_object(&mut p).unwrap().unwrap();
    assert_eq!(r.channel_id(), Some("c"));
}

#[test]
fn truncated_notification_is_an_error() {
    let n = rich(&binder());
    let mut p = Parcel::new();
    n.write(&mut p).unwrap();
    let cut = p.data()[..p.data_size() / 2].to_vec();
    let mut q = Parcel::from_bytes(cut);
    assert!(Notification::read(&mut q).is_err());
}

#[test]
fn remote_input_is_data_only() {
    let ri = RemoteInput {
        result_key: Some("k".into()),
        label: None,
        choices: None,
        flags: 0,
        edit_choices_before_sending: 0,
        extras: None,
        allowed_data_types: Some(vec!["image/png".into()]),
    };
    assert!(ri.is_data_only());
    let mut p = Parcel::new();
    ri.write(&mut p).unwrap();
    // writeString("k"), writeCharSequence(null) = 1,-1, writeCharSequenceArray(null) = -1, flags 0, edit 0,
    // writeBundle(null) = -1, arraySet 1 element: tag 0 + String16
    let b = p.data();
    assert_eq!(&b[..8], &[1, 0, 0, 0, b'k', 0, 0, 0]);
    assert_eq!(&b[8..16], &[1, 0, 0, 0, 255, 255, 255, 255]);
    assert_eq!(&b[16..20], &[255, 255, 255, 255]);
    p.rewind();
    assert_eq!(RemoteInput::read(&mut p).unwrap(), ri);
}

#[test]
fn action_layout() {
    // Notification.Action.writeToParcel (:2496): hasIcon, title (CharSequence), hasIntent, extras, typed array of
    // remote inputs, allowGeneratedReplies, semanticAction, isContextual, authRequired
    let mut a = Action::new("Go");
    a.extras = None;
    a.allow_generated_replies = false;
    let mut p = Parcel::new();
    a.write(&mut p).unwrap();
    let w = |v: &[i32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let mut want = w(&[0]); // no icon
    want.extend(w(&[1, 2]));
    want.extend(b"Go\0\0");
    want.extend(w(&[0])); // no intent
    want.extend(w(&[-1])); // extras null
    want.extend(w(&[-1])); // remote inputs null
    want.extend(w(&[0, 0, 0, 0]));
    assert_eq!(p.data(), &want[..]);
    p.rewind();
    assert_eq!(Action::read(&mut p).unwrap(), a);
}

#[test]
fn every_truncation_of_a_rich_notification_is_an_error_not_a_panic() {
    let token = binder();
    let n = rich(&token);
    let mut p = Parcel::new();
    n.write(&mut p).unwrap();
    let bytes = p.data().to_vec();
    // fds / binder objects are dropped by from_bytes, so reads that reach them fail: all that matters is "no panic,
    // and a prefix never parses as a complete notification"
    for cut in (0..bytes.len()).step_by(4) {
        let mut q = Parcel::from_bytes(bytes[..cut].to_vec());
        let r = Notification::read(&mut q);
        assert!(r.is_err(), "a {cut} byte prefix of {} parsed", bytes.len());
    }
}

#[test]
fn seeded_byte_mutations_never_panic() {
    let token = binder();
    let n = rich(&token);
    let mut p = Parcel::new();
    n.write(&mut p).unwrap();
    let bytes = p.data().to_vec();
    let mut x: u64 = 0x9e3779b97f4a7c15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut ok = 0;
    for _ in 0..3000 {
        let mut b = bytes.clone();
        for _ in 0..(1 + next() % 4) {
            let i = (next() as usize % (b.len() / 4)) * 4;
            b[i + (next() as usize % 4)] = next() as u8;
        }
        let mut q = Parcel::from_bytes(b);
        if Notification::read(&mut q).is_ok() {
            ok += 1;
        }
    }
    // a few mutations land in free-form data (text, ints) and still parse; most are rejected
    assert!(ok < 3000);
}

#[test]
fn remote_views_with_a_squashed_application_info() {
    // landscape writes the ApplicationInfo in full (squash marker 0 + body), portrait refers back to it
    let app = rbabi_app::ApplicationInfo::minimal("com.example.widget", "/data/app/x/base.apk", "/data/user/0/com.example.widget", 10555, 35);
    let mut sq = rbabi_app::SquashWriter::new();
    let mut p = Parcel::new();
    p.write_i32(1); // MODE_HAS_LANDSCAPE_AND_PORTRAIT
    p.write_i32(0); // bitmap cache
    p.write_i32(0); // collection cache
    for layout in [10, 20] {
        p.write_i32(0); // MODE_NORMAL
        p.write_i32(1); // typed ApplicationInfo
        sq.write_application_info(&mut p, &app);
        p.write_i32(0); // ideal size
        p.write_i32(layout);
        p.write_i32(-1);
        p.write_i32(0);
        p.write_i32(0); // no actions
        p.write_i32(0); // applyFlags
        p.write_i64(-1);
        p.write_i32(0);
    }
    p.write_i32(0);
    p.write_i64(-1);
    p.write_i32(0);
    let bytes = p.data().to_vec();
    p.rewind();
    let rv = RemoteViews::read(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0);
    assert_eq!(rv.layout_id(), Some(20), "the portrait view");
    match &rv.body {
        Body::LandscapePortrait { landscape, portrait } => {
            assert_eq!(landscape.package(), Some("com.example.widget"));
            assert_eq!(portrait.package(), Some("com.example.widget"), "the back reference resolves");
        }
        other => panic!("{other:?}"),
    }
    let mut q = Parcel::new();
    rv.write(&mut q).unwrap();
    assert_eq!(q.data(), &bytes[..], "the squash marker is carried verbatim");
}
