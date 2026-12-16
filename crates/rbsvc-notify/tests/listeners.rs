//! Listeners, toasts and the shell service, in process.

mod common;

use common::*;
use rbabi_notif::notification::Notification;
use rbabi_notif::ranking::RankingUpdate;
use rbabi_notif::sbn::StatusBarNotification;
use rbabi_notif::zen::NotificationStats;
use rbbinder::status::*;
use std::result::Result;
use rbbinder::{Parcel, Parcelable, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_notification_manager::{INotificationManager, transactions as tx};
use rbifaces::r#gen::android::service::notification::i_notification_listener::{DESCRIPTOR as NLS, transactions as nls};
use rbnotify::consts::*;
use rbsvc_notify::shell::{ShellNotificationParcel, SHELL_CALLBACK_DESCRIPTOR, SHELL_DESCRIPTOR, cb, codes};
use rbsvc_notify::ShellEvent;

const NLS_COMPONENT: &str = "com.example.nls/com.example.nls.ListenerService";

fn connect_listener(r: &Rig) -> (SpIBinder, Calls) {
    r.env.set_setting("enabled_notification_listeners", NLS_COMPONENT);
    r.env.set_caller(LISTENER_UID, 7000);
    let (l, calls) = recording_binder(NLS);
    proxy(&r.mgr).register_listener(&l, &comp("com.example.nls", "com.example.nls.ListenerService"), 0).unwrap();
    (l, calls)
}

fn reader(region: &rbabi_notif::region::Region) -> Parcel {
    let mut p = region.reader().unwrap();
    assert!(p.enforce_interface(NLS), "interface token");
    p
}

fn typed<T: Parcelable>(p: &mut Parcel) -> T {
    assert_eq!(p.read_i32().unwrap(), 1, "typed object marker");
    T::read_from_parcel(p).unwrap_or_else(|e| panic!("{e}: {:?}", rbabi_notif::last_error()))
}

#[test]
fn listener_connects_receives_posts_removals_and_can_cancel() {
    let r = rig();
    let pi = fake_binder();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("c", 3)]).unwrap();
    let (l, calls) = connect_listener(&r);

    // onListenerConnected(update, completion, token): the first (oneway) call
    let first = calls.lock().unwrap().remove(0);
    assert_eq!(first.0, nls::ON_LISTENER_CONNECTED);
    let mut p = reader(&first.1);
    let upd: RankingUpdate = typed(&mut p);
    assert!(upd.rankings.is_empty());
    let completion = p.read_strong_binder().unwrap().expect("a completion listener");
    assert_eq!(completion.interface_descriptor().unwrap(), "android.service.notification.IDispatchCompletionListener");
    let token = p.read_i64().unwrap();
    assert_eq!(p.data_avail(), 0);
    // the NLS reports the dispatch complete
    let mut d = Parcel::new();
    d.write_interface_token("android.service.notification.IDispatchCompletionListener");
    d.write_i64(token);
    completion.transact(1, &d, rbbinder::FLAG_ONEWAY).unwrap();

    // the app posts: onNotificationPostedFull(sbn, update, token)
    app(&r);
    post(&r, APP_PKG, None, 7, &simple_notification("c", "Hi", &pi)).unwrap();
    let (code, region) = calls.lock().unwrap().remove(0);
    assert_eq!(code, nls::ON_NOTIFICATION_POSTED_FULL);
    let mut p = reader(&region);
    let sbn: StatusBarNotification = typed(&mut p);
    let upd: RankingUpdate = typed(&mut p);
    let _tok = p.read_i64().unwrap();
    assert_eq!(p.data_avail(), 0);
    let key = format!("0|{APP_PKG}|7|null|{APP_UID}");
    assert_eq!(sbn.key(), key);
    assert_eq!(sbn.notification.title().as_deref(), Some("Hi"));
    assert_eq!(upd.rankings.len(), 1);
    assert_eq!(upd.rankings[0].key.as_deref(), Some(key.as_str()));
    assert_eq!(upd.rankings[0].channel.as_ref().unwrap().id.as_deref(), Some("c"));

    // the listener pulls the active list (hand marshalled: keys null, trim 0)
    r.env.set_caller(LISTENER_UID, 7000);
    let mut rep = call(&r.mgr, tx::GET_ACTIVE_NOTIFICATIONS_FROM_LISTENER, |d| {
        d.write_strong_binder(Some(&l));
        d.write_i32(-1);
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let list = rbabi_intent::ParceledListSlice::<StatusBarNotification>::read_checked(&mut rep).unwrap();
    assert_eq!(list.class_name, "android.service.notification.StatusBarNotification");
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].key(), key);

    // light trim drops the heavy parts (setOnNotificationPostedTrimFromListener(1))
    proxy(&r.mgr).set_on_notification_posted_trim_from_listener(&l, 1).unwrap();

    // the listener cancels it: onNotificationRemovedFull(sbn, update, stats, reason, token) with REASON_LISTENER_CANCEL
    proxy(&r.mgr).cancel_notification_from_listener(&l, APP_PKG, "", 7).unwrap();
    let (code, region) = calls.lock().unwrap().pop().unwrap();
    assert_eq!(code, nls::ON_NOTIFICATION_REMOVED_FULL);
    let mut p = reader(&region);
    let sbn: StatusBarNotification = typed(&mut p);
    let _upd: RankingUpdate = typed(&mut p);
    let _stats: NotificationStats = typed(&mut p);
    assert_eq!(p.read_i32().unwrap(), REASON_LISTENER_CANCEL);
    assert_eq!(sbn.key(), key);

    // after unregisterListener nothing more is delivered
    proxy(&r.mgr).unregister_listener(&l, 0).unwrap();
    let n_before = calls.lock().unwrap().len();
    app(&r);
    post(&r, APP_PKG, None, 8, &simple_notification("c", "again", &pi)).unwrap();
    assert_eq!(calls.lock().unwrap().len(), n_before);
}

#[test]
fn unregistered_or_unauthorised_listeners_are_refused() {
    let r = rig();
    // not in enabled_notification_listeners
    r.env.set_caller(LISTENER_UID, 7000);
    let (l, _calls) = recording_binder(NLS);
    let e = proxy(&r.mgr).register_listener(&l, &comp("com.example.nls", "X"), 0).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    // a token that was never registered
    let e = proxy(&r.mgr).cancel_notification_from_listener(&l, APP_PKG, "", 1).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    // hints and the global filter go through the core
    let (l2, _) = connect_listener(&r);
    proxy(&r.mgr).request_hints_from_listener(&l2, 1).unwrap();
    assert_eq!(proxy(&r.mgr).get_hints_from_listener(&l2).unwrap(), 1);
    system(&r);
    assert_eq!(proxy(&r.mgr).get_hints_from_listener_no_token().unwrap(), 1);
    proxy(&r.mgr).set_zen_mode(2, &rbabi_intent::Uri::parse("x://y"), "test", true).unwrap();
    assert_eq!(proxy(&r.mgr).get_zen_mode().unwrap(), 2);
}

#[test]
fn listener_gets_channel_and_hint_callbacks() {
    let r = rig();
    app(&r);
    let (l, calls) = connect_listener(&r);
    calls.lock().unwrap().clear();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("late", 3)]).unwrap();
    let got = calls.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>();
    assert!(got.contains(&nls::ON_NOTIFICATION_CHANNEL_MODIFICATION), "{got:?}");
    let (_, region) = calls.lock().unwrap().iter().find(|c| c.0 == nls::ON_NOTIFICATION_CHANNEL_MODIFICATION).cloned().unwrap();
    let mut p = reader(&region);
    assert_eq!(p.read_string16().unwrap().as_deref(), Some(APP_PKG));
    let _user: rbabi_intent::UserHandle = typed(&mut p);
    let ch: rbabi_notif::channel::NotificationChannel = typed(&mut p);
    assert_eq!(ch.id.as_deref(), Some("late"));
    assert_eq!(p.read_i32().unwrap(), 1, "NOTIFICATION_CHANNEL_OR_GROUP_ADDED");
    let _ = l;
}

#[test]
fn text_toast_flow_through_the_shell() {
    let r = rig();
    app(&r);
    let token = fake_binder();
    let (cbk, cb_calls) = recording_binder("android.app.ITransientNotificationCallback");
    let ok = proxy(&r.mgr).enqueue_text_toast(APP_PKG, &token, "hello toast", 0, true, 0, Some(&cbk)).unwrap();
    assert!(ok);
    let ev = r.shell.take();
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::ToastShow { package, text: Some(t), .. } if package == APP_PKG && t == "hello toast")), "{ev:?}");

    // the shell shows it and reports back through the shell service
    let shell_b = r.server.shell_binder();
    system(&r);
    let tok = match ev.iter().find_map(|e| if let ShellEvent::ToastShow { token, .. } = e { Some(*token) } else { None }) {
        Some(t) => t,
        None => panic!(),
    };
    let mut d = Parcel::new();
    d.write_interface_token(SHELL_DESCRIPTOR);
    d.write_i64(tok as i64);
    let mut rep = shell_b.transact(codes::TOAST_SHOWN + 1000 - 1000, &d, 0).unwrap();
    Status::read_header(&mut rep).unwrap();
    assert_eq!(cb_calls.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>(), vec![1], "onToastShown");

    // the duration elapses: the core hides it and the callback hears onToastHidden when the shell reports it
    r.env.advance(2000 + 400);
    r.server.tick();
    let ev = r.shell.take();
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::ToastHide { token, .. } if *token == tok)), "{ev:?}");
    let mut d = Parcel::new();
    d.write_interface_token(SHELL_DESCRIPTOR);
    d.write_i64(tok as i64);
    let mut rep = shell_b.transact(codes::TOAST_HIDDEN, &d, 0).unwrap();
    Status::read_header(&mut rep).unwrap();
    assert_eq!(cb_calls.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>(), vec![1, 2], "onToastHidden");
}

#[test]
fn custom_toast_is_shown_and_hidden_on_the_apps_callback() {
    let r = rig();
    app(&r);
    r.env.state.lock().unwrap().foreground_uids.insert(APP_UID);
    let token = fake_binder();
    let (cbk, calls) = recording_binder("android.app.ITransientNotification");
    assert!(proxy(&r.mgr).enqueue_toast(APP_PKG, &token, &cbk, 1, true, 0).unwrap());
    {
        let c = calls.lock().unwrap();
        assert_eq!(c.len(), 1, "show(windowToken)");
        assert_eq!(c[0].0, 1);
        let mut p = c[0].1.reader().unwrap();
        assert!(p.enforce_interface("android.app.ITransientNotification"));
        assert!(p.read_strong_binder().unwrap().is_some(), "a window token binder");
    }
    assert!(r.env.state.lock().unwrap().toast_windows.contains(&(0, true)), "TYPE_TOAST window token added");
    proxy(&r.mgr).cancel_toast(APP_PKG, &token).unwrap();
    assert_eq!(calls.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>(), vec![1, 2], "hide()");
}

// ---- the shell service -------------------------------------------------------------------------------------

#[test]
fn shell_service_end_to_end() {
    let r = rig();
    let pi = fake_binder();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("c", 4)]).unwrap();

    // the shell registers a callback binder
    let shell_b = r.server.shell_binder();
    let (scb, scalls) = recording_binder(SHELL_CALLBACK_DESCRIPTOR);
    system(&r);
    let shell_call = |code: u32, fill: &dyn Fn(&mut Parcel)| -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(SHELL_DESCRIPTOR);
        fill(&mut d);
        let mut rep = shell_b.transact(code, &d, 0).map_err(Status::Transport)?;
        Status::read_header(&mut rep)?;
        Ok(rep)
    };
    shell_call(codes::REGISTER_CALLBACK, &|d| d.write_strong_binder(Some(&scb))).unwrap();
    assert_eq!(scalls.lock().unwrap()[0].0, cb::ON_CONNECTED);

    // an app posts with an auto-cancel content intent and a reply action
    r.env.state.lock().unwrap().immutable_intents = false;
    app(&r);
    let mut n = simple_notification("c", "From app", &pi);
    n.flags = rbabi_notif::keys::FLAG_AUTO_CANCEL;
    let mut act = rbabi_notif::notification::Action::new("Reply");
    let pi2 = fake_binder();
    act.action_intent = Some(rbabi_intent::PendingIntent::new(pi2));
    act.remote_inputs = Some(vec![Some(rbabi_notif::notification::RemoteInput {
        result_key: Some("rk".into()),
        label: None,
        choices: None,
        flags: 1,
        edit_choices_before_sending: 0,
        extras: Some(rbabi_notif::extras::Extras::empty()),
        allowed_data_types: None,
    })]);
    n.actions = Some(vec![Some(act)]);
    post(&r, APP_PKG, None, 3, &n).unwrap();
    let (code, region) = scalls.lock().unwrap().iter().rev().find(|c| c.0 == cb::ON_POSTED).cloned().unwrap();
    assert_eq!(code, cb::ON_POSTED);
    let mut p = region.reader().unwrap();
    assert!(p.enforce_interface(SHELL_CALLBACK_DESCRIPTOR));
    let sn = ShellNotificationParcel::read(&mut p).unwrap();
    let key = format!("0|{APP_PKG}|3|null|{APP_UID}");
    assert_eq!(sn.key, key);
    assert_eq!(sn.channel_id, "c");
    assert_eq!(sn.importance, 4);
    assert!(sn.clearable);
    assert_eq!(sn.notification.title().as_deref(), Some("From app"));
    assert_eq!(sn.notification.actions.as_ref().unwrap().len(), 1);

    // the shell lists, fetches the full parcelable, replies inline, clicks
    system(&r);
    let mut rep = shell_call(codes::GET_ACTIVE_NOTIFICATIONS, &|_| {}).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    assert_eq!(ShellNotificationParcel::read(&mut rep).unwrap().key, key);
    let mut rep = shell_call(codes::GET_NOTIFICATION, &|d| d.write_string16(Some(&key))).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let full = Notification::read(&mut rep).unwrap();
    assert_eq!(full.channel_id(), Some("c"));

    shell_call(codes::SEND_REPLY, &|d| {
        d.write_string16(Some(&key));
        d.write_i32(0);
        d.write_string16(Some("rk"));
        d.write_string16(Some("typed text"));
    })
    .unwrap();
    {
        let s = r.env.state.lock().unwrap();
        assert_eq!(s.sent_intents.len(), 1);
        assert_eq!(s.sent_intents[0].1.reply, vec![("rk".to_string(), "typed text".to_string())]);
    }
    // a reply to an input that does not exist is refused
    let e = shell_call(codes::SEND_REPLY, &|d| {
        d.write_string16(Some(&key));
        d.write_i32(0);
        d.write_string16(Some("zz"));
        d.write_string16(Some("x"));
    })
    .unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));

    scalls.lock().unwrap().clear();
    shell_call(codes::NOTIFICATION_CLICKED, &|d| d.write_string16(Some(&key))).unwrap();
    assert_eq!(r.env.state.lock().unwrap().sent_intents.len(), 2, "content intent sent");
    assert!(scalls.lock().unwrap().iter().any(|c| c.0 == cb::ON_REMOVED), "AUTO_CANCEL: removed by the click");
    assert!(app_active(&r, APP_PKG).unwrap().is_empty());

    // clear all / apps cannot use the shell service
    app(&r);
    post(&r, APP_PKG, None, 4, &simple_notification("c", "x", &pi)).unwrap();
    app(&r);
    let e = shell_call(codes::CLEAR_ALL, &|d| d.write_i32(0)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    system(&r);
    shell_call(codes::CLEAR_ALL, &|d| d.write_i32(0)).unwrap();
    app(&r);
    assert!(app_active(&r, APP_PKG).unwrap().is_empty());
}

#[test]
fn permission_gated_extras_are_stripped_before_the_shell_sees_them() {
    let r = rig();
    let pi = fake_binder();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("c", 3)]).unwrap();
    let mut n = simple_notification("c", "t", &pi);
    n.extras = Some(
        rbabi_notif::extras::ExtrasBuilder::new()
            .char_sequence(rbabi_notif::keys::EXTRA_TITLE, &"t".into())
            .string(rbabi_notif::keys::EXTRA_SUBSTITUTE_APP_NAME, "Fake Bank")
            .boolean(rbabi_notif::keys::EXTRA_HIDE_STATUS_BAR_NOTIFICATION, true)
            .build(),
    );
    post(&r, APP_PKG, None, 1, &n).unwrap();
    let e = app_active(&r, APP_PKG).unwrap().remove(0).notification.extras.unwrap();
    assert!(!e.contains_key(rbabi_notif::keys::EXTRA_SUBSTITUTE_APP_NAME));
    assert!(!e.contains_key(rbabi_notif::keys::EXTRA_HIDE_STATUS_BAR_NOTIFICATION));
    assert_eq!(e.get_text(rbabi_notif::keys::EXTRA_TITLE).as_deref(), Some("t"));
    // with the permission it is kept
    r.env.grant("android.permission.SUBSTITUTE_NOTIFICATION_APP_NAME", APP_UID);
    post(&r, APP_PKG, None, 2, &n).unwrap();
    let all = app_active(&r, APP_PKG).unwrap();
    let kept = all.iter().find(|s| s.id == 2).unwrap().notification.extras.as_ref().unwrap();
    assert_eq!(kept.get_string(rbabi_notif::keys::EXTRA_SUBSTITUTE_APP_NAME).as_deref(), Some("Fake Bank"));
}

#[test]
fn policy_is_persisted_through_the_store() {
    use std::sync::{Arc, Mutex};
    struct Mem(Arc<Mutex<Option<String>>>);
    impl rbnotify::Store for Mem {
        fn load(&mut self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        fn store(&mut self, data: &str) -> Result<(), String> {
            *self.0.lock().unwrap() = Some(data.to_string());
            Ok(())
        }
    }
    let r = rig();
    let cell = Arc::new(Mutex::new(None));
    r.server.set_policy_store(Box::new(Mem(cell.clone()))).unwrap();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("persist-me", 3)]).unwrap();
    let text = cell.lock().unwrap().clone().expect("saved after PolicyDirty");
    assert!(text.contains("persist-me"), "{text}");
    // a new server restores it
    let r2 = rig();
    r2.server.set_policy_store(Box::new(Mem(cell.clone()))).unwrap();
    app(&r2);
    let mut rep = call(&r2.mgr, tx::GET_NOTIFICATION_CHANNELS, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
    })
    .unwrap();
    rep.read_i32().unwrap();
    let items = rbabi_intent::ParceledListSlice::<rbabi_notif::channel::NotificationChannel>::read_checked(&mut rep).unwrap().items;
    assert!(items.iter().any(|c| c.id.as_deref() == Some("persist-me")));
}

#[test]
fn a_dead_listener_is_dropped_from_the_core() {
    let r = rig();
    r.env.set_setting("enabled_notification_listeners", NLS_COMPONENT);
    r.env.set_caller(LISTENER_UID, 7000);
    // every callback to it fails with DEAD_OBJECT (the process is gone)
    fn dead(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        rbbinder::status::DEAD_OBJECT
    }
    let l = SpIBinder::new_local(rbbinder::FnService { descriptor: NLS.to_string(), f: dead });
    // the connect callback fails: the registration is rolled back by the death handling
    proxy(&r.mgr).register_listener(&l, &comp("com.example.nls", "com.example.nls.ListenerService"), 0).unwrap();
    let e = proxy(&r.mgr).get_hints_from_listener(&l).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY), "the token is no longer a registered listener");
}
