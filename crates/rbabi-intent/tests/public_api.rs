//! A smoke test written the way a downstream crate (Notification, ClientTransaction, ...) would use the
//! public API only.

use rbabi_intent::consts::*;
use rbabi_intent::*;
use rbbinder::{Parcel, Parcelable};

#[test]
fn notification_style_extras_roundtrip() {
    let mut extras = Bundle::new();
    extras
        .put_string("android.title", "Hello")
        .put_char_sequence("android.text", "World")
        .put_int("android.progress", 40)
        .put_bool("android.showWhen", true)
        .put_long("android.when", 1_700_000_000_000)
        .put_string_list("android.people.list", &["tel:123"]);
    let mut inner = Bundle::new();
    inner.put_string("k", "v");
    extras.put_bundle("android.extras", inner);

    let intent = {
        let mut i = Intent::with_action(ACTION_VIEW);
        i.set_data(Some(Uri::parse("https://example.com/a?b=c")));
        i.set_component(Some(ComponentName::new("com.example", "com.example.Main")));
        i.add_flags(FLAG_ACTIVITY_NEW_TASK);
        i
    };
    extras.put_parcelable("android.intent", &intent).unwrap();

    // as a server would send it: inside a larger parcel, after other data
    let mut p = Parcel::new();
    p.write_i32(7);
    extras.write_to_parcel(&mut p);
    p.write_string16(Some("tail"));

    let mut r = Parcel::from_bytes(p.data().to_vec());
    assert_eq!(r.read_i32().unwrap(), 7);
    let back = Bundle::read_from_parcel(&mut r).unwrap();
    assert_eq!(r.read_string16().unwrap().as_deref(), Some("tail"));

    assert_eq!(back.get_string("android.title"), Some("Hello"));
    assert_eq!(back.get_char_sequence("android.text"), Some("World"));
    assert_eq!(back.get_int("android.progress"), 40);
    assert!(back.get_bool("android.showWhen"));
    assert_eq!(back.get_long("android.when"), 1_700_000_000_000);
    assert_eq!(back.get_bundle("android.extras").unwrap().get_string("k"), Some("v"));
    assert_eq!(back.get_string_list("android.people.list"), Some(vec!["tel:123".to_string()]));
    let i: Intent = back.get_parcelable_as("android.intent").unwrap();
    assert_eq!(i, intent);
    assert!(back.has_intent());
}

#[test]
fn resolve_an_intent_against_filters() {
    let mut launcher = IntentFilter::with_action(ACTION_MAIN);
    launcher.add_category(CATEGORY_LAUNCHER);
    let mut view = IntentFilter::with_action(ACTION_VIEW);
    view.add_category(CATEGORY_DEFAULT);
    view.add_data_scheme("https");
    view.add_data_authority("example.com", None).unwrap();

    let mut main = Intent::with_action(ACTION_MAIN);
    main.add_category(CATEGORY_LAUNCHER);
    assert!(launcher.match_intent(&main) >= 0);
    assert!(view.match_intent(&main) < 0);

    let mut open = Intent::with_action_and_data(ACTION_VIEW, Uri::parse("https://example.com/x"));
    open.add_category(CATEGORY_DEFAULT);
    assert!(view.match_intent(&open) >= 0);
}
