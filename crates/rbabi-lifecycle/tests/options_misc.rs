mod common;
use common::*;

use rbabi_base::Rect;
use rbabi_intent::{Bundle, ComponentName, PersistableBundle, Uri, Value};
use rbabi_lifecycle::options::{key, *};
use rbabi_lifecycle::*;
use rbbinder::{Parcel, Parcelable};

#[test]
fn null_options_are_the_defaults() {
    let o = ActivityOptions::from_bundle(None);
    assert_eq!(o, ActivityOptions::default());
    assert_eq!(o.launch_task_id, -1);
    assert_eq!(o.launch_display_id, INVALID_DISPLAY);
    assert_eq!(o.animation_type, ANIM_UNDEFINED);
    // toBundle of the defaults: only the always-written abort-listener binder key
    let b = o.to_bundle();
    assert_eq!(b.keys(), vec![key::ANIM_ABORT_LISTENER.to_string()]);
}

#[test]
fn key_names_are_the_android16_strings() {
    assert_eq!(key::AVOID_MOVE_TO_FRONT, "android.activity.avoidMoveToFront");
    assert_eq!(key::LAUNCH_TASK_ID, "android.activity.launchTaskId");
    assert_eq!(key::LAUNCH_BOUNDS, "android:activity.launchBounds");
    assert_eq!(key::ANIM_TYPE, "android:activity.animType");
    assert_eq!(key::LAUNCH_WINDOWING_MODE, "android.activity.windowingMode");
    assert_eq!(key::PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED, "android.pendingIntent.backgroundActivityAllowed");
    assert_eq!(key::LAUNCH_COOKIE, "android.activity.launchCookie");
}

#[test]
fn decodes_a_bundle_the_way_activity_options_does() {
    let mut b = Bundle::new();
    b.put_bool(key::AVOID_MOVE_TO_FRONT, true);
    b.put_int(key::LAUNCH_TASK_ID, 12);
    b.put_int(key::LAUNCH_DISPLAY_ID, 3);
    b.put_int(key::ANIM_TYPE, ANIM_CUSTOM);
    b.put_int(key::ANIM_ENTER_RES_ID, 0x10);
    b.put_int(key::ANIM_EXIT_RES_ID, 0x11);
    b.put_int(key::ANIM_BACKGROUND_COLOR, -1);
    b.put_string(key::SPLASH_SCREEN_THEME, "Theme.X");
    b.put_parcelable(key::LAUNCH_BOUNDS, &Rect::new(10, 20, 300, 400)).unwrap();
    b.put_binder(key::LAUNCH_COOKIE, Some(binder("cookie")));
    b.put_string("android.some.future.key", "v");
    // through the wire, as the app sends it
    let mut p = Parcel::new();
    Bundle::write_nullable(&mut p, Some(&b));
    p.rewind();
    let b2 = Bundle::read_nullable(&mut p).unwrap().unwrap();
    let o = ActivityOptions::from_bundle(Some(&b2));
    assert!(o.avoid_move_to_front);
    assert_eq!(o.launch_task_id, 12);
    assert_eq!(o.launch_display_id, 3);
    assert_eq!(o.animation_type, ANIM_CUSTOM);
    assert_eq!((o.custom_enter_res_id, o.custom_exit_res_id, o.custom_background_color), (0x10, 0x11, -1));
    assert_eq!(o.splash_screen_theme.as_deref(), Some("Theme.X"));
    assert_eq!(o.launch_bounds, Some(Rect::new(10, 20, 300, 400)));
    assert!(o.launch_cookie.is_some());
    assert_eq!(o.extra.len(), 1, "unknown keys are kept");
}

#[test]
fn to_bundle_writes_only_non_defaults_and_roundtrips() {
    let mut o = ActivityOptions::default();
    o.avoid_move_to_front = true;
    o.launch_task_id = 5;
    o.launch_windowing_mode = 5;
    o.launch_bounds = Some(Rect::new(1, 2, 3, 4));
    o.animation_type = ANIM_SCALE_UP;
    o.start_x = 1;
    o.start_y = 2;
    o.width = 3;
    o.height = 4;
    o.pending_intent_creator_background_activity_start_mode = 2;
    o.extra.push(("zzz".into(), Value::Int(1)));
    let b = o.to_bundle();
    let keys = b.keys();
    assert!(keys.contains(&key::AVOID_MOVE_TO_FRONT.to_string()));
    assert!(!keys.contains(&key::LOCK_TASK_MODE.to_string()), "defaults are not written");
    assert!(keys.contains(&key::ANIM_START_X.to_string()));
    let back = ActivityOptions::from_bundle(Some(&b));
    let mut want = o.clone();
    want.animation_abort_listener = None;
    assert_eq!(back, want);
}

#[test]
fn size_configuration_buckets_golden() {
    // SizeConfigurationBuckets.writeToParcel (:337): flag byte as int32 (0x1 horizontal, 0x2 vertical,
    // 0x4 smallest, 0x8 layout size, 0x10 long set) then each present array.
    let s = SizeConfigurationBuckets {
        horizontal: Some(vec![320, 480]),
        vertical: None,
        smallest: Some(vec![320]),
        screen_layout_size: None,
        screen_layout_long_set: true,
    };
    let mut e = Exp::new();
    e.i(0x1 | 0x4 | 0x10).i(2).i(320).i(480).i(1).i(320);
    assert_bytes!(bytes_of(&s), e.done());
    let mut p = Parcel::new();
    s.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(SizeConfigurationBuckets::read_from_parcel(&mut p).unwrap(), s);
}

#[test]
fn handoff_activity_data_golden() {
    // HandoffActivityData.writeToParcel (:61): ComponentName, writePersistableBundle(extras), 1 + Uri | 0.
    let h = HandoffActivityData { component_name: ComponentName::new("a", "a.B"), extras: None, fallback_uri: None };
    assert_bytes!(bytes_of(&h), Exp::new().s16(Some("a")).s16(Some("a.B")).i(-1).i(0).done());
    let mut ex = PersistableBundle::new();
    ex.put_int("k", 1);
    let h2 = HandoffActivityData {
        component_name: ComponentName::new("a", "a.B"),
        extras: Some(ex),
        fallback_uri: Some(Uri::parse("https://x.y/z")),
    };
    let mut p = Parcel::new();
    h2.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(HandoffActivityData::read_from_parcel(&mut p).unwrap(), h2);
}

#[test]
fn activity_stopped_args_roundtrip_and_layout() {
    // IActivityClientController.activityStopped: token, typed Bundle, typed PersistableBundle,
    // typed HandoffActivityData, CharSequence (1 + TextUtils form).
    let mut st = Bundle::new();
    st.put_string("android:viewHierarchyState", "x");
    let a = ActivityStoppedArgs {
        token: BinderRef(binder("t")),
        state: Some(st),
        persistent_state: None,
        handoff_activity_data: None,
        description: Some("desc".into()),
    };
    let mut p = Parcel::new();
    a.write(&mut p);
    p.rewind();
    let back = ActivityStoppedArgs::read(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0);
    assert_eq!(back, a);
    // null everything
    let n = ActivityStoppedArgs { token: BinderRef(binder("t")), state: None, persistent_state: None, handoff_activity_data: None, description: None };
    let mut p = Parcel::new();
    n.write(&mut p);
    assert_bytes!(masked(&p), Exp::new().obj().i(0).i(0).i(0).i(0).done());
}

#[test]
fn register_classes_makes_window_container_token_bundle_safe() {
    register_classes();
    assert!(rbabi_intent::ClassRegistry::global().contains("android.window.WindowContainerToken"));
}
