//! The `Slice` microG's `GoogleIdService` answers with (androidx.credentials 1.2.0 `CustomCredentialEntry.toSlice`), laid out the way
//! Android 16 QPR2's `Slice` / `SliceItem` / `Icon` write them (`android/app/slice/Slice.java`, `SliceItem.java`,
//! `android/graphics/drawable/Icon.java`): a resource `Icon` carries two more fields (`useMonochrome`, `insetScale`) than older releases,
//! the reader used to stop short of them and read garbage from there ("Sign in with Google" failed with `UNEXPECTED_NULL`).

use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder};
use rbsvc_autofill::credential::entry_of_slice;
use rbsvc_autofill::slice::read_slice;

fn strings(p: &mut Parcel, hints: &[&str]) {
    let h: Vec<Option<String>> = hints.iter().map(|s| Some(s.to_string())).collect();
    p.write_string_array(Some(&h));
}

/// `SliceItem.writeToParcel` of a text item (`TextUtils.writeToParcel`: kind 1 and a nullable string).
fn text(p: &mut Parcel, hint: &str, t: Option<&str>) {
    p.write_i32(1);
    strings(p, &[hint]);
    p.write_string16(Some("text"));
    p.write_string16(None);
    p.write_i32(1);
    p.write_string8(t);
}

/// `Icon.createWithResource` on Android 16: type 2, package, resource id, `useMonochrome`, `insetScale`, no tint, blend mode.
fn resource_icon(p: &mut Parcel, hint: &str) {
    p.write_i32(1);
    strings(p, &[hint]);
    p.write_string16(Some("image"));
    p.write_string16(None);
    p.write_i32(2);
    p.write_string16(Some("com.google.android.gms"));
    p.write_i32(0x7f080123);
    p.write_bool(false);
    p.write_f32(0.0);
    p.write_i32(0);
    p.write_i32(3); // BlendMode.SRC_IN
}

fn trailer(p: &mut Parcel, spec: Option<&str>) {
    // Uri.EMPTY (StringUri form), then the typed SliceSpec
    p.write_i32(1);
    p.write_string8(Some(""));
    match spec {
        Some(t) => {
            p.write_i32(1);
            p.write_string16(Some(t));
            p.write_i32(1);
        }
        None => p.write_i32(0),
    }
}

#[test]
fn a_microg_custom_credential_entry_slice_is_read() {
    let ty = "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";
    let pi = SpIBinder::new_local(FnService { descriptor: "android.content.IIntentSender".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
    let mut p = Parcel::new();
    strings(&mut p, &[]);
    p.write_i32(7); // items: type display name (null), title, subtitle (null), auto select, option id, icon, action
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_TYPE_DISPLAY_NAME", None);
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_USER_NAME", Some("alice@example.org"));
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_CREDENTIAL_TYPE_DISPLAY_NAME", None);
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_AUTO_ALLOWED", Some("false"));
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_OPTION_ID", Some("0"));
    resource_icon(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_ICON");
    // the action: PendingIntent (a binder) and the child slice
    p.write_i32(1);
    strings(&mut p, &[]);
    p.write_string16(Some("action"));
    p.write_string16(None);
    p.write_strong_binder(Some(&pi));
    strings(&mut p, &["androidx.credentials.provider.credentialEntry.SLICE_HINT_PENDING_INTENT"]);
    p.write_i32(1);
    text(&mut p, "androidx.credentials.provider.credentialEntry.SLICE_HINT_USER_NAME", Some("alice@example.org"));
    trailer(&mut p, Some(ty));
    trailer(&mut p, Some(ty));
    p.rewind();

    let s = read_slice(&mut p).expect("a slice as microG builds it");
    let texts: Vec<String> = s.texts().into_iter().map(|t| t.1).collect();
    assert_eq!(texts.first().map(String::as_str), Some("alice@example.org"));
    assert!(s.first_action().is_some(), "the entry's PendingIntent");
    assert_eq!(s.spec.as_ref().map(|x| x.0.as_str()), Some(ty));
    assert_eq!(p.data_position(), p.data_size(), "the whole slice is consumed");

    // what the chooser shows: the title only. The auto-select flag ("false") and the option id are not the subtitle (it was shown as "false")
    let e = entry_of_slice(&s);
    assert_eq!((e.title.as_str(), e.subtitle.as_str()), ("alice@example.org", ""));
    assert!(e.intent.is_some());
}
