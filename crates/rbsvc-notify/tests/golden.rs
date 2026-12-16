//! Byte goldens of the hand marshalled transactions, derived from the Java AIDL stub / proxy behaviour
//! (INotificationManager.aidl, `Parcel.writeNoException`, `writeTypedObject`, `BaseParceledListSlice.writeToParcel`).

mod common;

use common::*;
use rbbinder::{Parcel, Status};
use rbifaces::r#gen::android::app::i_notification_manager::{DESCRIPTOR, transactions as tx};
use rbifaces::r#gen::android::service::notification::i_notification_listener::DESCRIPTOR as NLS;

fn words(v: &[i32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn s16(s: &str) -> Vec<u8> {
    let mut v = (s.len() as i32).to_le_bytes().to_vec();
    for u in s.encode_utf16() {
        v.extend(u.to_le_bytes());
    }
    v.extend([0, 0]);
    while v.len() % 4 != 0 {
        v.push(0);
    }
    v
}

fn raw(b: &rbbinder::SpIBinder, code: u32, fill: impl FnOnce(&mut Parcel)) -> Vec<u8> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    fill(&mut d);
    b.transact(code, &d, 0).unwrap().data().to_vec()
}

#[test]
fn null_returns_and_constant_replies() {
    let r = rig();
    system(&r);
    // writeNoException (0), then a null typed object (0)
    assert_eq!(raw(&r.mgr, tx::GET_NOTIFICATION_HISTORY, |d| {
        d.write_string16(Some("p"));
        d.write_string16(None);
    }), words(&[0, 0]));
    assert_eq!(raw(&r.mgr, tx::GET_EFFECTS_SUPPRESSOR, |_| {}), words(&[0, 0]));
    assert_eq!(raw(&r.mgr, tx::GET_DEFAULT_NOTIFICATION_ASSISTANT, |_| {}), words(&[0, 0]));
    // NotificationListenerFilter: typed marker, allowed types 15, empty package set
    assert_eq!(raw(&r.mgr, tx::GET_LISTENER_FILTER, |d| {
        d.write_i32(1);
        d.write_string16(Some("a"));
        d.write_string16(Some("b"));
        d.write_i32(0);
    }), words(&[0, 1, 15, 0]));
    // pullStats: long 0 + empty out list
    assert_eq!(raw(&r.mgr, tx::PULL_STATS, |d| {
        d.write_i64(0);
        d.write_i32(0);
        d.write_i32(0);
        d.write_i32(-1);
    }), words(&[0, 0, 0, 0]));
}

#[test]
fn channel_list_reply_is_a_typed_parceled_list_slice() {
    let r = rig();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("only", 3)]).unwrap();
    let bytes = raw(&r.mgr, tx::GET_NOTIFICATION_CHANNELS_FOR_PACKAGE.min(tx::GET_NOTIFICATION_CHANNELS), |d| {
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
    });
    // writeNoException, typed object marker, count (only), class name, then (1, channel) per element
    let mut want = words(&[0, 1, 1]);
    want.extend(s16("android.app.NotificationChannel"));
    assert_eq!(&bytes[..want.len()], &want[..]);
    assert_eq!(&bytes[want.len()..want.len() + 4], &words(&[1])[..], "each element carries int 1");
}

#[test]
fn listener_callbacks_are_oneway_with_the_dispatch_token_last() {
    // hints: INotificationListener.onListenerHintsChanged(int hints, long dispatchToken) (code 8)
    let (l, calls) = recording_binder(NLS);
    let p = rbsvc_notify::listener::ListenerProxy::new(l);
    p.on_listener_hints_changed(3, 0x1_0000_0002).unwrap();
    let (code, region) = calls.lock().unwrap().remove(0);
    assert_eq!(code, 8);
    let mut want = Parcel::new();
    want.write_interface_token(NLS);
    want.write_i32(3);
    want.write_i64(0x1_0000_0002);
    assert_eq!(region.bytes(), want.data());
    p.on_status_bar_icons_behavior_changed(true, 9).unwrap();
    let (code, region) = calls.lock().unwrap().remove(0);
    assert_eq!(code, 4);
    assert_eq!(&region.bytes()[region.bytes().len() - 12..], &[1, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn unknown_codes_and_wrong_interface() {
    let r = rig();
    // a code past the interface is UNKNOWN_TRANSACTION from the generated stub
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    assert_eq!(r.mgr.transact(9999, &d, 0).unwrap_err(), rbbinder::status::UNKNOWN_TRANSACTION);
    // getZenModeConfig is answered (DND off: the inactive manual rule (modes_api), no automatic rules) for system callers, refused for apps
    let mut rep = r.mgr.transact(tx::GET_ZEN_MODE_CONFIG, &d, 0).unwrap();
    Status::read_header(&mut rep).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let cfg = rbabi_notif::zen::ZenModeConfig::read(&mut rep).unwrap();
    let m = cfg.manual_rule.expect("modes_api: the manual rule always exists");
    assert!(m.condition_id.is_some() && m.condition.is_none() && m.zen_policy.is_some() && m.allow_manual_invocation);
    assert!(cfg.automatic_rules.is_empty());
    app(&r);
    let mut rep = r.mgr.transact(tx::GET_ZEN_MODE_CONFIG, &d, 0).unwrap();
    assert_eq!(Status::read_header(&mut rep).unwrap_err().exception_code(), Some(rbbinder::status::EX_SECURITY));
}
