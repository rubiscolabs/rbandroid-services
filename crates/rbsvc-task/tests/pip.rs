//! Picture-in-picture through the binder faces: `IActivityClientController.enterPictureInPictureMode / setPictureInPictureParams`
//! with a real `PictureInPictureParams` parcel (a `RemoteAction` with a bitmap `Icon` and a `PendingIntent` binder), what the
//! app is sent (configuration with `WINDOWING_MODE_PINNED`, `PauseActivityItem(autoEnteringPip)`, `EnterPipRequestedItem`,
//! `PipStateTransactionItem`), what the shell is told (`ShellTasks::pip_changed`), the shell's controls (expand, close, an
//! action = `IIntentSender.send`) and `ITaskStackListener.onActivityPinned/Unpinned`.

mod common;
use common::*;

use std::sync::{Arc, Mutex};

use rbabi_intent::ComponentName;
use rbabi_lifecycle::taskinfo::{PictureInPictureParams, RemoteAction};
use rbabi_lifecycle::*;
use rbabi_notif::bitmap::Bitmap;
use rbabi_notif::icon::Icon;
use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_activity_client_controller::transactions as acc_tx;
use rbifaces::r#gen::android::app::i_task_stack_listener::transactions as listener_tx;
use rbsvc_task::fakes::*;
use rbsvc_task::*;

const PKG: &str = "com.example";

/// A PiP capable activity: `supportsPictureInPicture` and the size changes handled by the activity.
fn pip_env() -> (Env, Arc<FakeApp>, SpIBinder) {
    let env = Env::new();
    let i = ActivityInfoBuilder::new(PKG, "com.example.Player", 10100)
        .flags(rbpm_like::SUPPORTS_PICTURE_IN_PICTURE)
        .config_changes(0x0400 | 0x0800 | 0x0100 | 0x0080)
        .build();
    env.resolver.add_activity(i);
    env.add(PKG, "com.example.Other", 10100);
    let app = FakeApp::new(500, 10100, PKG);
    let tok = env.boot(&app, "com.example.Player");
    (env, app, tok)
}

mod rbpm_like {
    /// `ActivityInfo.FLAG_SUPPORTS_PICTURE_IN_PICTURE`.
    pub const SUPPORTS_PICTURE_IN_PICTURE: i32 = 0x0040_0000;
}

/// Records what the fake `IIntentSender` of a `PendingIntent` is sent.
fn pending_intent() -> (SpIBinder, Arc<Mutex<Vec<(u32, u32)>>>) {
    let sent: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(vec![]));
    let s = sent.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: "android.content.IIntentSender".into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, flags: u32| {
            let _ = d.enforce_interface("android.content.IIntentSender");
            s.lock().unwrap().push((code, flags));
            0
        },
    });
    (b, sent)
}

/// A 2x2 RGBA bitmap icon (red, green / blue, white, all opaque).
fn bitmap_icon() -> Icon {
    let px: Vec<u8> = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
    Icon::with_bitmap(Bitmap::in_place(2, 2, 4, px))
}

fn action(title: &str, icon: Icon, intent: &SpIBinder, enabled: bool) -> RemoteAction {
    RemoteAction { icon, title: title.into(), content_description: format!("{title} (cd)"), action_intent: Some(BinderRef(intent.clone())), enabled, should_show_icon: true }
}

fn enter(env: &Env, app: &FakeApp, tok: &SpIBinder, p: &PictureInPictureParams) -> Result<bool, Status> {
    let mut r = env.acc_raw(app, acc_tx::ENTER_PICTURE_IN_PICTURE_MODE, false, |d| {
        d.write_strong_binder(Some(tok));
        rbbinder::parcelable::write_typed_object(d, Some(p));
    })?;
    Ok(r.read_bool().unwrap())
}

fn set_params(env: &Env, app: &FakeApp, tok: &SpIBinder, p: &PictureInPictureParams) -> Result<(), Status> {
    env.acc_raw(app, acc_tx::SET_PICTURE_IN_PICTURE_PARAMS, false, |d| {
        d.write_strong_binder(Some(tok));
        rbbinder::parcelable::write_typed_object(d, Some(p));
    })
    .map(|_| ())
}

fn items(txs: &[ClientTransaction]) -> Vec<&ClientTransactionItem> {
    txs.iter().flat_map(|t| t.items.iter()).collect()
}

fn pip_events(env: &Env) -> Vec<(i32, Option<PipWindow>)> {
    env.shell
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ShellEvent::Pip { task, window } => Some((task, window)),
            _ => None,
        })
        .collect()
}

#[test]
fn enter_pip_over_the_binder_pins_the_task_and_the_app_is_told_through_its_configuration() {
    let (env, app, tok) = pip_env();
    let (pi, _sent) = pending_intent();
    let p = PictureInPictureParams {
        aspect_ratio: Some((16, 9)),
        actions: Some(vec![action("Pause", bitmap_icon(), &pi, true)]),
        title: Some("Now playing".into()),
        subtitle: Some("An episode".into()),
        ..Default::default()
    };
    assert_eq!(enter(&env, &app, &tok, &p), Ok(true));
    let txs = env.drain(&app);
    let all = items(&txs);
    // a configuration change with the pinned windowing mode (onPictureInPictureModeChanged), then a pause that is not auto-enter
    let cfg = all
        .iter()
        .find_map(|i| match i {
            ClientTransactionItem::ActivityConfigurationChange(c) => Some(c),
            _ => None,
        })
        .expect("ActivityConfigurationChangeItem");
    assert_eq!(cfg.configuration.window_configuration.windowing_mode, 2, "WINDOWING_MODE_PINNED");
    let b = cfg.configuration.window_configuration.bounds;
    assert!(b.width() < 1080 && b.height() < 2340, "a small window: {b:?}");
    assert!(all.iter().any(|i| matches!(i, ClientTransactionItem::PauseActivity(p) if !p.auto_entering_pip && !p.user_leaving)));
    // the shell is told: a window with the params, the action's bitmap decoded to RGBA
    let ev = pip_events(&env);
    let (task, w) = ev.last().cloned().unwrap();
    let w = w.expect("a PiP window");
    assert_eq!(task, 1);
    assert_eq!(w.package, PKG);
    assert!((w.aspect - 16.0 / 9.0).abs() < 1e-3);
    assert_eq!((w.title.as_deref(), w.subtitle.as_deref()), (Some("Now playing"), Some("An episode")));
    assert_eq!(w.actions.len(), 1);
    assert_eq!(w.actions[0].title, "Pause");
    assert!(w.actions[0].enabled && w.actions[0].show_icon);
    let icon = w.actions[0].icon.as_ref().expect("bitmap icon decoded");
    assert_eq!((icon.width, icon.height), (2, 2));
    assert_eq!(&icon.rgba[..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
    assert!(!w.detached && w.bounds[2] - w.bounds[0] == b.width());
    // the activity is visible and paused in the pinned task
    assert_eq!(env.svc.with_core(|c| c.activity_state(rbtask::ActivityToken(1))), Some(rbtask::ActivityState::Paused));
    assert_eq!(env.svc.pinned_task(), Some(1));
}

#[test]
fn enter_pip_failures_are_the_exceptions_android_throws() {
    let (env, app, tok) = pip_env();
    // too extreme: IllegalArgumentException with Android's text
    let e = enter(&env, &app, &tok, &PictureInPictureParams { aspect_ratio: Some((10, 1)), ..Default::default() }).unwrap_err();
    assert!(format!("{e:?}").contains("Aspect ratio is too extreme"), "{e:?}");
    // an activity that does not support PiP
    let plain = FakeApp::new(600, 10100, PKG);
    let _ = plain;
    let ptok = {
        env.start_activity(None, "android", &launcher(PKG, "com.example.Other"), None, None, -1, 0, None).unwrap();
        env.autorespond(&app);
        env.token_binder_of(&ComponentName::new(PKG, "com.example.Other")).unwrap()
    };
    let e = enter(&env, &app, &ptok, &PictureInPictureParams::default()).unwrap_err();
    assert!(format!("{e:?}").contains("does not support picture-in-picture"), "{e:?}");
    // an unknown token
    let e = enter(&env, &app, &PlainBinderLike::new(), &PictureInPictureParams::default()).unwrap_err();
    assert!(format!("{e:?}").contains("Can't find activity"), "{e:?}");
    // the set call has the same checks
    let e = set_params(&env, &app, &tok, &PictureInPictureParams { aspect_ratio: Some((1, 10)), ..Default::default() }).unwrap_err();
    assert!(format!("{e:?}").contains("Aspect ratio is too extreme"), "{e:?}");
}

struct PlainBinderLike;
impl PlainBinderLike {
    fn new() -> SpIBinder {
        SpIBinder::new_local(FnService { descriptor: "android.os.Binder".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 })
    }
}

#[test]
fn set_params_updates_the_shell_window_and_truncates_the_actions() {
    let (env, app, tok) = pip_env();
    let (pi, _) = pending_intent();
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams { aspect_ratio: Some((1, 1)), ..Default::default() }), Ok(true));
    env.autorespond(&app);
    env.shell.take();
    let acts: Vec<RemoteAction> = (0..5).map(|i| action(&format!("a{i}"), bitmap_icon(), &pi, i != 1)).collect();
    set_params(&env, &app, &tok, &PictureInPictureParams { actions: Some(acts), close_action: Some(action("Stop", bitmap_icon(), &pi, true)), ..Default::default() }).unwrap();
    env.svc.quiesce();
    let (_, w) = pip_events(&env).pop().expect("a window update");
    let w = w.unwrap();
    assert_eq!(w.actions.len(), 3, "config_pictureInPictureMaxNumberOfActions");
    assert_eq!(w.actions.iter().map(|a| a.enabled).collect::<Vec<_>>(), vec![true, false, true]);
    assert_eq!(w.close_action.as_ref().unwrap().title, "Stop");
    assert!((w.aspect - 1.0).abs() < 1e-3, "kept");
    // a new aspect ratio resizes the window
    let before = w.bounds;
    set_params(&env, &app, &tok, &PictureInPictureParams { aspect_ratio: Some((9, 16)), ..Default::default() }).unwrap();
    env.svc.quiesce();
    let (_, w2) = pip_events(&env).pop().unwrap();
    let w2 = w2.unwrap();
    assert_ne!(w2.bounds, before);
    assert!((w2.aspect - 9.0 / 16.0).abs() < 1e-3);
    // and the app gets the new bounds
    let txs = env.drain(&app);
    assert!(items(&txs).iter().any(|i| matches!(i, ClientTransactionItem::ActivityConfigurationChange(c) if c.configuration.window_configuration.windowing_mode == 2)));
}

#[test]
fn the_actions_of_the_window_send_their_pending_intents() {
    let (env, app, tok) = pip_env();
    let (pi_a, sent_a) = pending_intent();
    let (pi_b, sent_b) = pending_intent();
    let (pi_close, sent_close) = pending_intent();
    let p = PictureInPictureParams {
        actions: Some(vec![action("Pause", bitmap_icon(), &pi_a, true), action("Off", bitmap_icon(), &pi_b, false)]),
        close_action: Some(action("Close", bitmap_icon(), &pi_close, true)),
        ..Default::default()
    };
    assert_eq!(enter(&env, &app, &tok, &p), Ok(true));
    env.autorespond(&app);
    assert!(env.svc.pip_invoke_action(1, 0));
    assert_eq!(sent_a.lock().unwrap().clone(), vec![(1, rbbinder::FLAG_ONEWAY)], "IIntentSender.send, oneway");
    assert!(!env.svc.pip_invoke_action(1, 1), "a disabled action is not sent");
    assert!(sent_b.lock().unwrap().is_empty());
    assert!(!env.svc.pip_invoke_action(1, 7), "no such action");
    assert!(env.svc.pip_invoke_action(1, u32::MAX), "the close action");
    assert_eq!(sent_close.lock().unwrap().len(), 1);
    assert!(!env.svc.pip_invoke_action(42, 0), "not a PiP task");
}

#[test]
fn expand_and_close_from_the_shell() {
    // expand: the activity is resumed again with the old windowing mode
    let (env, app, tok) = pip_env();
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams::default()), Ok(true));
    env.autorespond(&app);
    env.shell.take();
    assert!(env.svc.pip_expand(1));
    let seq = env.autorespond(&app);
    assert!(seq.iter().any(|s| s.starts_with("Resume(Player)") || s.contains("Resume(Player)")), "{seq:?}");
    assert_eq!(env.svc.pinned_task(), None);
    let ev = pip_events(&env);
    assert_eq!(ev.last().unwrap(), &(1, None), "the shell is told it is no longer the PiP window");
    assert_eq!(env.svc.with_core(|c| c.activity_state(rbtask::ActivityToken(1))), Some(rbtask::ActivityState::Resumed));

    // close: the activity finishes
    let (env, app, tok) = pip_env();
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams::default()), Ok(true));
    env.autorespond(&app);
    assert!(env.svc.pip_close(1));
    let seq = env.autorespond(&app);
    assert!(seq.iter().any(|s| s.contains("Destroy(Player,finished)")), "{seq:?}");
    assert_eq!(env.svc.pinned_task(), None);
    assert!(env.shell.events().iter().any(|e| matches!(e, ShellEvent::Removed(1))));
    assert!(!env.svc.pip_close(1));
}

#[test]
fn auto_enter_when_the_shell_hides_the_window_sends_pause_with_auto_entering_pip() {
    let (env, app, tok) = pip_env();
    set_params(&env, &app, &tok, &PictureInPictureParams { auto_enter_enabled: Some(true), aspect_ratio: Some((16, 9)), ..Default::default() }).unwrap();
    env.svc.quiesce();
    env.shell.take();
    env.svc.set_task_visible(1, false); // the user went home
    let txs = env.drain(&app);
    let all = items(&txs);
    assert!(all.iter().any(|i| matches!(i, ClientTransactionItem::PauseActivity(p) if p.auto_entering_pip)), "PauseActivityItem(autoEnteringPip)");
    assert!(all.iter().any(|i| matches!(i, ClientTransactionItem::ActivityConfigurationChange(c) if c.configuration.window_configuration.windowing_mode == 2)));
    assert!(!all.iter().any(|i| matches!(i, ClientTransactionItem::StopActivity(_))), "never stopped");
    assert!(pip_events(&env).last().unwrap().1.is_some());
}

#[test]
fn request_pip_sends_enter_pip_requested_and_ui_state_goes_to_the_activity() {
    let (env, app, tok) = pip_env();
    assert!(env.svc.request_picture_in_picture_mode(1));
    let txs = env.drain(&app);
    assert!(items(&txs).iter().any(|i| matches!(i, ClientTransactionItem::EnterPipRequested(_))));
    // the app answers onPictureInPictureRequested -> enterPictureInPictureMode
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams::default()), Ok(true));
    env.autorespond(&app);
    // stash
    assert!(env.svc.pip_set_stashed(1, true));
    let txs = env.drain(&app);
    assert!(items(&txs).iter().any(|i| matches!(i, ClientTransactionItem::PipStateTransaction(s) if s.pip_state.is_stashed)));
    assert!(env.svc.pip_window(1).unwrap().stashed);
    // `onPictureInPictureUiStateChanged` from SystemUI over ATM needs the system; an app is refused
    let state = PictureInPictureUiState { is_stashed: false, is_transitioning_to_pip: true };
    let r = env.call(&env.atm, ATM, rbifaces::r#gen::android::app::i_activity_task_manager::transactions::ON_PICTURE_IN_PICTURE_UI_STATE_CHANGED, 500, 10100, false, |d| {
        rbbinder::parcelable::write_typed_object(d, Some(&state));
    });
    assert!(format!("{:?}", r.err()).contains("Permission Denial"));
    env.call(&env.atm, ATM, rbifaces::r#gen::android::app::i_activity_task_manager::transactions::ON_PICTURE_IN_PICTURE_UI_STATE_CHANGED, 1, 1000, false, |d| {
        rbbinder::parcelable::write_typed_object(d, Some(&state));
    })
    .unwrap();
    let txs = env.drain(&app);
    assert!(items(&txs).iter().any(|i| matches!(i, ClientTransactionItem::PipStateTransaction(s) if s.pip_state.is_transitioning_to_pip && !s.pip_state.is_stashed)));
}

#[test]
fn task_stack_listeners_hear_activity_pinned_and_unpinned() {
    let (env, app, tok) = pip_env();
    let seen: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(vec![]));
    let s = seen.clone();
    let l = SpIBinder::new_local(FnService {
        descriptor: "android.app.ITaskStackListener".into(),
        f: move |code: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            s.lock().unwrap().push(code);
            0
        },
    });
    env.svc.register_task_stack_listener(l);
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams::default()), Ok(true));
    env.autorespond(&app);
    assert!(seen.lock().unwrap().contains(&listener_tx::ON_ACTIVITY_PINNED), "{:?}", seen.lock().unwrap());
    env.svc.pip_expand(1);
    env.autorespond(&app);
    assert!(seen.lock().unwrap().contains(&listener_tx::ON_ACTIVITY_UNPINNED), "{:?}", seen.lock().unwrap());
}

#[test]
fn running_task_info_carries_the_pip_params_and_the_pinned_configuration() {
    let (env, app, tok) = pip_env();
    let (pi, _) = pending_intent();
    let p = PictureInPictureParams { aspect_ratio: Some((4, 3)), actions: Some(vec![action("A", bitmap_icon(), &pi, true)]), title: Some("T".into()), ..Default::default() };
    assert_eq!(enter(&env, &app, &tok, &p), Ok(true));
    env.autorespond(&app);
    let ti = env.svc.running_tasks(10, 1000);
    let ti = &ti[0].task;
    assert_eq!(ti.configuration.window_configuration.windowing_mode, 2);
    let got = ti.picture_in_picture_params.as_ref().expect("TaskInfo.pictureInPictureParams");
    assert_eq!(got.aspect_ratio, Some((4, 3)));
    assert_eq!(got.title.as_deref(), Some("T"));
    assert_eq!(got.actions.as_ref().unwrap().len(), 1);
    assert_eq!(got.actions.as_ref().unwrap()[0].title, "A");
}

#[test]
fn an_unreadable_icon_makes_enter_refuse_instead_of_throwing_into_the_app() {
    // a RemoteAction whose Icon has a ColorStateList tint (not decodable): enter answers false
    let (env, app, tok) = pip_env();
    let mut r = env
        .acc_raw(&app, acc_tx::ENTER_PICTURE_IN_PICTURE_MODE, false, |d| {
            d.write_strong_binder(Some(&tok));
            d.write_i32(1); // typed object
            d.write_i32(0); // aspect
            d.write_i32(0); // expanded
            d.write_i32(1); // actions set
            d.write_i32(1); // one
            d.write_i32(1); // typed
            d.write_i32(99); // an Icon of an unknown type: refused by the reader
        })
        .unwrap();
    assert!(!r.read_bool().unwrap());
    assert_eq!(env.svc.pinned_task(), None);
}

#[test]
fn display_layout_changes_do_not_unpin_or_move_the_window() {
    let (env, app, tok) = pip_env();
    assert_eq!(enter(&env, &app, &tok, &PictureInPictureParams { aspect_ratio: Some((16, 9)), ..Default::default() }), Ok(true));
    env.autorespond(&app);
    let before = env.svc.pip_window(1).unwrap().bounds;
    env.svc.set_display_layout(1080, 2340, 480, &[(1, [0, 0, 1080, 2340])]);
    env.autorespond(&app);
    let w = env.svc.pip_window(1).unwrap();
    assert_eq!(w.bounds, before, "the pinned window keeps its bounds");
    assert_eq!(env.svc.with_core(|c| c.task_windowing_mode(1)), Some(2));
    // the user drags it
    assert!(env.svc.pip_set_bounds(1, [100, 200, 500, 425]));
    assert_eq!(env.svc.pip_window(1).unwrap().bounds, [100, 200, 500, 425]);
}
