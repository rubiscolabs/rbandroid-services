//! In-process tests: the real generated proxy / hand written transactions as the app, the service in the same process.

mod common;

use common::*;
use rbabi_intent::{ParceledListSlice, PendingIntent};
use rbabi_notif::channel::{NotificationChannel, NotificationChannelGroup};
use rbabi_notif::extras::{Extras, ExtrasBuilder};
use rbabi_notif::keys::{EXTRA_BIG_TEXT, EXTRA_MESSAGES, EXTRA_PROGRESS, EXTRA_PROGRESS_MAX, EXTRA_SHOW_WHEN, EXTRA_TEMPLATE, EXTRA_TEXT, EXTRA_TITLE};
use rbabi_notif::notification::{Action, RemoteInput};
use rbbinder::status::*;
use rbbinder::{Parcel, Parcelable};
use rbifaces::r#gen::android::app::i_notification_manager::{INotificationManager, transactions as tx};
use rbnotify::consts::*;
use rbbinder::Parcelable as _;
use rbsvc_notify::ShellEvent;

#[test]
fn post_update_cancel_with_actions_reply_progress_bigtext_and_messaging() {
    let r = rig();
    let pi = fake_binder();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("chat", 4)]).unwrap();

    // MessagingStyle + inline reply + progress + big text in one notification
    let mut n = simple_notification("chat", "Alice", &pi);
    let msg = ExtrasBuilder::new().char_sequence("text", &"hello there".into()).long("time", 5).char_sequence("sender", &"Alice".into()).build();
    n.extras = Some(
        ExtrasBuilder::new()
            .char_sequence(EXTRA_TITLE, &"Alice".into())
            .char_sequence(EXTRA_TEXT, &"hello there".into())
            .char_sequence(EXTRA_BIG_TEXT, &"a much longer body".into())
            .string(EXTRA_TEMPLATE, "android.app.Notification$MessagingStyle")
            .bundle_array(EXTRA_MESSAGES, &[msg])
            .int(EXTRA_PROGRESS_MAX, 100)
            .int(EXTRA_PROGRESS, 40)
            .boolean(EXTRA_SHOW_WHEN, true)
            .build(),
    );
    let mut reply = Action::new("Reply");
    reply.action_intent = Some(PendingIntent::new(pi.clone()));
    reply.semantic_action = 1;
    reply.remote_inputs = Some(vec![Some(RemoteInput {
        result_key: Some("key_text_reply".into()),
        label: Some("Reply".into()),
        choices: None,
        flags: 1,
        edit_choices_before_sending: 0,
        extras: Some(Extras::empty()),
        allowed_data_types: None,
    })]);
    n.actions = Some(vec![Some(reply)]);
    n.flags = FLAG_AUTO_CANCEL;
    // the reply action's PendingIntent must be mutable (checkDisqualifyingFeatures): prove the rule is wired first
    let e = post(&r, APP_PKG, None, 1, &n).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    r.env.state.lock().unwrap().immutable_intents = false;
    let pi = fake_binder(); // a new PendingIntent (its immutability is read once)
    n.actions.as_mut().unwrap()[0].as_mut().unwrap().action_intent = Some(PendingIntent::new(pi.clone()));
    post(&r, APP_PKG, None, 1, &n).unwrap();

    let ev = r.shell.take();
    let key = format!("0|{APP_PKG}|1|null|{APP_UID}");
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Posted { key: k, .. } if *k == key)), "{ev:?}");

    // the app reads its notification back with every field intact
    let active = app_active(&r, APP_PKG).unwrap();
    assert_eq!(active.len(), 1);
    let got = &active[0];
    assert_eq!(got.key(), key);
    assert_eq!(got.notification.title().as_deref(), Some("Alice"));
    assert_eq!(got.notification.actions.as_ref().unwrap().len(), 1);
    assert_eq!(got.notification.template().as_deref(), Some("android.app.Notification$MessagingStyle"));
    assert_eq!(got.uid, APP_UID);
    assert_eq!(got.notification.channel_id(), Some("chat"));
    assert!(got.notification.flags & FLAG_AUTO_CANCEL != 0);
    // the core defaulted the 3 day timeout into the parcelable
    assert_eq!(got.notification.timeout, NOTIFICATION_TTL_MS);

    // update: same id, new title
    let mut n2 = n.clone();
    n2.extras = Some(ExtrasBuilder::new().char_sequence(EXTRA_TITLE, &"Alice (2)".into()).build());
    post(&r, APP_PKG, None, 1, &n2).unwrap();
    assert_eq!(app_active(&r, APP_PKG).unwrap()[0].notification.title().as_deref(), Some("Alice (2)"));
    assert!(r.shell.take().iter().any(|e| matches!(e, ShellEvent::Posted { .. })));

    // cancel by the app
    cancel(&r, APP_PKG, None, 1).unwrap();
    let ev = r.shell.take();
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Removed { key: k, reason, .. } if *k == key && *reason == REASON_APP_CANCEL)), "{ev:?}");
    assert!(app_active(&r, APP_PKG).unwrap().is_empty());
}

#[test]
fn errors_become_java_exceptions_with_android_messages() {
    let r = rig();
    let pi = fake_binder();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("c", 3)]).unwrap();
    let n = simple_notification("c", "t", &pi);
    // posting for another package
    let e = post(&r, OTHER_PKG, None, 1, &n).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    match e {
        Status::Exception { message, .. } => assert!(message.contains("cannot post for pkg"), "{message}"),
        other => panic!("{other:?}"),
    }
    // no small icon
    let mut bad = n.clone();
    bad.small_icon = None;
    let e = post(&r, APP_PKG, None, 2, &bad).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // a channel the app does not own cannot be read by another app
    r.env.set_caller(OTHER_UID, 5000);
    let e = call(&r.mgr, tx::GET_NOTIFICATION_CHANNELS, |d| {
        d.write_string16(Some(OTHER_PKG));
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
    })
    .unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    // wrong interface token on a hand marshalled code
    let mut d = Parcel::new();
    d.write_interface_token("not.the.Interface");
    let mut rep = r.mgr.transact(tx::ENQUEUE_NOTIFICATION_WITH_TAG, &d, 0).unwrap();
    assert_eq!(Status::read_header(&mut rep).unwrap_err().exception_code(), Some(EX_SECURITY));
}

#[test]
fn channels_and_groups_crud() {
    let r = rig();
    app(&r);
    let mut g = NotificationChannelGroup::new("grp", "Group");
    g.channels = None;
    call(&r.mgr, tx::CREATE_NOTIFICATION_CHANNEL_GROUPS, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(1);
        ParceledListSlice::new("android.app.NotificationChannelGroup", vec![g]).write_inline(d);
    })
    .unwrap();
    let mut c1 = channel("c1", 3);
    c1.group = Some("grp".into());
    c1.description = Some("first".into());
    create_channels(&r, APP_PKG, vec![c1, channel("c2", 2)]).unwrap();

    let list = |r: &Rig| -> Vec<NotificationChannel> {
        let mut rep = call(&r.mgr, tx::GET_NOTIFICATION_CHANNELS, |d| {
            d.write_string16(Some(APP_PKG));
            d.write_string16(Some(APP_PKG));
            d.write_i32(0);
        })
        .unwrap();
        assert_eq!(rep.read_i32().unwrap(), 1);
        ParceledListSlice::<NotificationChannel>::read_checked(&mut rep).unwrap().items
    };
    let chans = list(&r);
    let mut ids: Vec<_> = chans.iter().map(|c| c.id.clone().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, vec!["c1", "c2", "miscellaneous"].into_iter().filter(|i| ids.contains(&i.to_string())).map(String::from).collect::<Vec<_>>());
    assert!(ids.contains(&"c1".to_string()) && ids.contains(&"c2".to_string()));
    let c1 = chans.iter().find(|c| c.id.as_deref() == Some("c1")).unwrap();
    assert_eq!(c1.group.as_deref(), Some("grp"));
    assert_eq!(c1.description.as_deref(), Some("first"));
    assert_eq!(c1.importance, 3);

    // single channel
    let mut rep = call(&r.mgr, tx::GET_NOTIFICATION_CHANNEL, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some("c2"));
    })
    .unwrap();
    let c2: NotificationChannel = rbbinder::parcelable::read_typed_object(&mut rep).unwrap().unwrap();
    assert_eq!(c2.name.as_deref(), Some("Channel c2"));
    // unknown channel -> typed null
    let mut rep = call(&r.mgr, tx::GET_NOTIFICATION_CHANNEL, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some("nope"));
    })
    .unwrap();
    assert!(rbbinder::parcelable::read_typed_object::<NotificationChannel>(&mut rep).unwrap().is_none());

    // groups with channels
    let mut rep = call(&r.mgr, tx::GET_NOTIFICATION_CHANNEL_GROUPS, |d| d.write_string16(Some(APP_PKG))).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let groups = ParceledListSlice::<NotificationChannelGroup>::read_checked(&mut rep).unwrap().items;
    let grp = groups.iter().find(|g| g.id.as_deref() == Some("grp")).unwrap();
    assert_eq!(grp.channels.as_ref().unwrap().len(), 1);

    // delete via the generated proxy (a supported method), the channel disappears and the shell is told
    r.shell.take();
    proxy(&r.mgr).delete_notification_channel(APP_PKG, "c2").unwrap();
    assert!(list(&r).iter().all(|c| c.id.as_deref() != Some("c2")));
    let ev = r.shell.take();
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Channel { channel, modification: 3, .. } if channel == "c2")), "{ev:?}");

    // the default channel cannot be deleted
    let e = proxy(&r.mgr).delete_notification_channel(APP_PKG, "miscellaneous").unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn system_callers_read_and_update_channels() {
    let r = rig();
    app(&r);
    create_channels(&r, APP_PKG, vec![channel("c", 3)]).unwrap();
    system(&r);
    let mut rep = call(&r.mgr, tx::GET_NOTIFICATION_CHANNELS_FOR_PACKAGE, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(APP_UID);
        d.write_i32(0);
    })
    .unwrap();
    rep.read_i32().unwrap();
    let mut chans = ParceledListSlice::<NotificationChannel>::read_checked(&mut rep).unwrap().items;
    let mut c = chans.drain(..).find(|c| c.id.as_deref() == Some("c")).unwrap();
    c.importance = 2;
    call(&r.mgr, tx::UPDATE_NOTIFICATION_CHANNEL_FOR_PACKAGE, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(APP_UID);
        d.write_i32(1);
        c.write_to_parcel(d);
    })
    .unwrap();
    assert_eq!(proxy(&r.mgr).get_num_notification_channels_for_package(APP_PKG, APP_UID, false).unwrap() >= 1, true);
    // an app may not do that
    app(&r);
    let e = call(&r.mgr, tx::UPDATE_NOTIFICATION_CHANNEL_FOR_PACKAGE, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(APP_UID);
        d.write_i32(1);
        c.write_to_parcel(d);
    })
    .unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
}

#[test]
fn zen_config_and_automatic_rules_for_settings() {
    use rbabi_notif::zen::{AutomaticZenRule, AzrWithId, ZenModeConfig};
    let r = rig();
    system(&r);
    r.env.grant(PERM_MANAGE_NOTIFICATIONS, 1000);
    // DND on + one automatic rule owned by a package
    proxy(&r.mgr).set_zen_mode(1, &rbabi_intent::Uri::parse("x://y"), "t", true).unwrap();
    let rule = AutomaticZenRule {
        enabled: true,
        name: Some("Bedtime".into()),
        interruption_filter: 2,
        condition_id: Some(rbabi_intent::Uri::parse("condition://bed")),
        owner: None,
        configuration_activity: None,
        creation_time: 0,
        zen_policy: None,
        pkg: Some("android".into()),
        device_effects: None,
        allow_manual_invocation: false,
        icon_res_id: 0,
        trigger_description: None,
        rule_type: 0,
    };
    let mut rep = call(&r.mgr, tx::ADD_AUTOMATIC_ZEN_RULE, |d| {
        d.write_i32(1);
        rule.write_to_parcel(d);
        d.write_string16(Some("android"));
        d.write_i32(1);
    })
    .unwrap();
    let id = rep.read_string16().unwrap().unwrap();
    // getZenModeConfig
    let mut rep = call(&r.mgr, tx::GET_ZEN_MODE_CONFIG, |_| {}).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let cfg = ZenModeConfig::read(&mut rep).unwrap();
    assert_eq!(rep.data_avail(), 0);
    let manual = cfg.manual_rule.expect("DND on => manual rule");
    assert!(manual.enabled && manual.zen_mode == 1);
    assert_eq!(cfg.automatic_rules.len(), 1);
    assert_eq!(cfg.automatic_rules[0].0, id);
    assert_eq!(cfg.automatic_rules[0].1.name.as_deref(), Some("Bedtime"));
    // getAutomaticZenRules: AzrWithId elements
    let mut rep = call(&r.mgr, tx::GET_AUTOMATIC_ZEN_RULES, |_| {}).unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let s = ParceledListSlice::<AzrWithId>::read_checked(&mut rep).unwrap();
    assert_eq!(s.class_name, "android.app.AutomaticZenRule$AzrWithId");
    assert_eq!(s.items[0].id.as_deref(), Some(id.as_str()));
    assert_eq!(s.items[0].rule.as_ref().unwrap().name.as_deref(), Some("Bedtime"));
    // the other policy getters Settings calls
    for code in [tx::GET_CONSOLIDATED_NOTIFICATION_POLICY, tx::GET_DEFAULT_ZEN_POLICY, tx::GET_EFFECTS_SUPPRESSOR] {
        call(&r.mgr, code, |_| {}).unwrap();
    }
    call(&r.mgr, tx::GET_NOTIFICATION_POLICY, |d| d.write_string16(Some("android"))).unwrap();
    assert!(proxy(&r.mgr).are_channels_bypassing_dnd().is_ok());
    proxy(&r.mgr).has_enabled_notification_listener("android", 0).unwrap();
    for code in [tx::GET_ACTIVE_NOTIFICATIONS_WITH_ATTRIBUTION, tx::GET_HISTORICAL_NOTIFICATIONS_WITH_ATTRIBUTION] {
        r.env.grant(PERM_ACCESS_NOTIFICATIONS, 1000);
        call(&r.mgr, code, |d| {
            d.write_string16(Some("android"));
            d.write_string16(None);
            d.write_i32(10);
            d.write_i32(0);
        })
        .unwrap();
    }
    call(&r.mgr, tx::GET_NOTIFICATION_CHANNELS_BYPASSING_DND, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(APP_UID);
    })
    .unwrap();
    call(&r.mgr, tx::GET_POPULATED_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(APP_UID);
        d.write_string16(Some("nogroup"));
        d.write_i32(0);
    })
    .unwrap();
}
