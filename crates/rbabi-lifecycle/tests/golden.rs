//! Golden bytes of every item, the transaction framing and the task parcelables. The expected vectors
//! are built by `Exp` straight from the Java `writeToParcel` order (cited per test); only the
//! sub-blocks that belong to other crates (`Configuration`, `Intent`, `ActivityInfo`) are taken from
//! those crates' own writers.

mod common;
use common::*;

use rbabi_app::{ActivityInfo, ComponentInfo, Configuration, MergedConfiguration};
use rbabi_base::Rect;
use rbabi_intent::{Bundle, ComponentName, Intent, ResultReceiver};
use rbabi_lifecycle::*;
use rbabi_window::relayout::ActivityWindowInfo;
use rbbinder::{Parcel, Parcelable};

const PKG: &str = "android.app.servertransaction.";

fn intent(action: &str) -> Intent {
    let mut i = Intent::with_action(action);
    i.set_component(Some(ComponentName::new("com.example", "com.example.Main")));
    i
}

fn cls(name: &str) -> String {
    format!("{PKG}{name}")
}

/// A one-item transaction's bytes: `writeParcelableList`: N, class name, body.
fn one(class: &str, body: &[u8]) -> Vec<u8> {
    let mut e = Exp::new();
    e.i(1).s16(Some(&cls(class))).raw(body);
    e.done()
}

fn tx_bytes(item: ClientTransactionItem) -> Vec<u8> {
    let mut tx = ClientTransaction::new();
    tx.add(item);
    bytes_of(&tx)
}

fn roundtrip(item: ClientTransactionItem) -> ClientTransactionItem {
    let mut tx = ClientTransaction::new();
    tx.add(item);
    let mut p = Parcel::new();
    tx.write_to_parcel(&mut p);
    p.rewind();
    let back = ClientTransaction::read_from_parcel(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0, "reader consumed everything");
    assert_eq!(back, tx);
    back.items.into_iter().next().unwrap()
}

#[test]
fn empty_transaction_is_a_zero_count() {
    // ClientTransaction.writeToParcel (ClientTransaction.java:257): writeParcelableList(items).
    assert_bytes!(bytes_of(&ClientTransaction::new()), Exp::new().i(0).done());
}

#[test]
fn resume_item() {
    // ResumeActivityItem.writeToParcel: token, procState, isForward, shouldSendCompatFakeFocus.
    let t = binder("token");
    let item = ClientTransactionItem::ResumeActivity(ResumeActivityItem {
        activity_token: BinderRef(t),
        proc_state: PROCESS_STATE_TOP,
        is_forward: true,
        should_send_compat_fake_focus: false,
    });
    let exp = one("ResumeActivityItem", Exp::new().obj().i(2).b(true).b(false).done().as_slice());
    assert_bytes!(tx_bytes(item.clone()), exp);
    assert_eq!(item.target_state(), Some(lifecycle_state::ON_RESUME));
    roundtrip(item);
}

#[test]
fn pause_item() {
    // PauseActivityItem.writeToParcel: token, finished, userLeaving, dontReport, autoEnteringPip.
    let item = ClientTransactionItem::PauseActivity(PauseActivityItem {
        activity_token: BinderRef(binder("t")),
        finished: true,
        user_leaving: false,
        dont_report: true,
        auto_entering_pip: false,
    });
    let exp = one("PauseActivityItem", Exp::new().obj().b(true).b(false).b(true).b(false).done().as_slice());
    assert_bytes!(tx_bytes(item.clone()), exp);
    assert_eq!(item.target_state(), Some(lifecycle_state::ON_PAUSE));
    roundtrip(item);
}

#[test]
fn stop_item_is_just_the_token() {
    let item = ClientTransactionItem::StopActivity(StopActivityItem { activity_token: BinderRef(binder("t")) });
    assert_bytes!(tx_bytes(item.clone()), one("StopActivityItem", Exp::new().obj().done().as_slice()));
    assert_eq!(item.target_state(), Some(lifecycle_state::ON_STOP));
    roundtrip(item);
}

#[test]
fn destroy_item() {
    let item = ClientTransactionItem::DestroyActivity(DestroyActivityItem {
        activity_token: BinderRef(binder("t")),
        finished: true,
    });
    assert_bytes!(tx_bytes(item.clone()), one("DestroyActivityItem", Exp::new().obj().b(true).done().as_slice()));
    assert_eq!(item.target_state(), Some(lifecycle_state::ON_DESTROY));
    roundtrip(item);
}

#[test]
fn start_item_with_and_without_scene_transition_info() {
    // StartActivityItem.writeToParcel: token, writeTypedObject(sceneTransitionInfo).
    let item = ClientTransactionItem::StartActivity(StartActivityItem {
        activity_token: BinderRef(binder("t")),
        scene_transition_info: None,
    });
    assert_bytes!(tx_bytes(item.clone()), one("StartActivityItem", Exp::new().obj().i(0).done().as_slice()));
    assert_eq!(item.target_state(), Some(lifecycle_state::ON_START));
    roundtrip(item);
    let sti = SceneTransitionInfo { is_returning: true, result_code: -1, shared_element_names: Some(vec!["a".into()]), exit_coordinator_index: 3, ..Default::default() };
    let item = ClientTransactionItem::StartActivity(StartActivityItem {
        activity_token: BinderRef(binder("t")),
        scene_transition_info: Some(sti),
    });
    roundtrip(item);
}

#[test]
fn scene_transition_info_golden() {
    // ActivityOptions.SceneTransitionInfo.writeToParcel (ActivityOptions.java:3003): boolean, int,
    // typed Intent, writeStringList, typed ResultReceiver, int.
    let sti = SceneTransitionInfo {
        is_returning: true,
        result_code: 5,
        result_data: None,
        shared_element_names: Some(vec!["x".into(), "yz".into()]),
        result_receiver: Some(ResultReceiver::new(binder("rr"))),
        exit_coordinator_index: -2,
    };
    let exp = Exp::new().b(true).i(5).i(0).i(2).s16(Some("x")).s16(Some("yz")).i(1).obj().i(-2).done();
    assert_bytes!(bytes_of(&sti), exp);
    let mut p = Parcel::new();
    sti.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(SceneTransitionInfo::read_from_parcel(&mut p).unwrap(), sti);
}

#[test]
fn new_intent_item() {
    // NewIntentItem.writeToParcel: token, writeBoolean(resume), writeTypedList(intents).
    let ri = ReferrerIntent { intent: intent("a.B"), referrer: Some("com.ref".into()), caller_token: None };
    let item = ClientTransactionItem::NewIntent(NewIntentItem {
        activity_token: BinderRef(binder("t")),
        resume: true,
        intents: Some(vec![ri.clone()]),
    });
    let ri_bytes = {
        // ReferrerIntent.writeToParcel: Intent.writeToParcel, writeString(referrer), writeStrongBinder(null)
        let mut e = Exp::new();
        e.raw(&bytes_of(&intent("a.B"))).s16(Some("com.ref")).null();
        e.done()
    };
    let exp = one("NewIntentItem", Exp::new().obj().b(true).i(1).typed(&ri_bytes).done().as_slice());
    assert_bytes!(tx_bytes(item.clone()), exp);
    roundtrip(item);
    // a null list
    let item = ClientTransactionItem::NewIntent(NewIntentItem { activity_token: BinderRef(binder("t")), resume: false, intents: None });
    assert_bytes!(tx_bytes(item.clone()), one("NewIntentItem", Exp::new().obj().b(false).i(-1).done().as_slice()));
    roundtrip(item);
}

#[test]
fn result_info_golden() {
    // ResultInfo.writeToParcel (ResultInfo.java:67): writeString(who), requestCode, resultCode,
    // int32 1 + Intent / int32 0, writeStrongBinder(callerToken).
    let ri = ResultInfo { result_who: Some("w".into()), request_code: 7, result_code: -1, data: Some(intent("r.A")), caller_token: Some(BinderRef(binder("c"))) };
    let exp = Exp::new().s16(Some("w")).i(7).i(-1).typed(&bytes_of(&intent("r.A"))).obj().done();
    assert_bytes!(bytes_of(&ri), exp);
    let none = ResultInfo { result_who: None, request_code: 1, result_code: 0, data: None, caller_token: None };
    assert_bytes!(bytes_of(&none), Exp::new().s16(None).i(1).i(0).i(0).null().done());
    let mut p = Parcel::new();
    ri.write_to_parcel(&mut p);
    none.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(ResultInfo::read_from_parcel(&mut p).unwrap(), ri);
    assert_eq!(ResultInfo::read_from_parcel(&mut p).unwrap(), none);
}

#[test]
fn activity_result_item() {
    // ActivityResultItem.writeToParcel: token, writeTypedList(results).
    let ri = ResultInfo { result_who: None, request_code: 3, result_code: 0, data: None, caller_token: None };
    let item = ClientTransactionItem::ActivityResult(ActivityResultItem {
        activity_token: BinderRef(binder("t")),
        results: Some(vec![ri.clone(), ri.clone()]),
    });
    let one_ri = Exp::new().s16(None).i(3).i(0).i(0).null().done();
    let exp = one("ActivityResultItem", Exp::new().obj().i(2).typed(&one_ri).typed(&one_ri).done().as_slice());
    assert_bytes!(tx_bytes(item.clone()), exp);
    roundtrip(item);
}

#[test]
fn activity_relaunch_item() {
    // ActivityRelaunchItem.writeToParcel: token, typed list pendingResults, typed list pendingNewIntents,
    // typed MergedConfiguration, typed ActivityWindowInfo, configChanges, preserveWindow, displayId.
    let cfg = Configuration::for_display(1080, 2340, 400);
    let mc = MergedConfiguration { global: cfg.clone(), override_config: cfg.clone(), merged: cfg.clone() };
    let awi = ActivityWindowInfo { is_embedded: false, task_bounds: Rect::new(0, 0, 1080, 2340), task_fragment_bounds: Rect::new(0, 0, 1080, 2340) };
    let item = ClientTransactionItem::ActivityRelaunch(ActivityRelaunchItem {
        activity_token: BinderRef(binder("t")),
        pending_results: None,
        pending_new_intents: Some(vec![]),
        config: mc.clone(),
        activity_window_info: awi.clone(),
        config_changes: 0x480,
        preserve_window: true,
        display_id: 0,
    });
    let cb = bytes_of(&cfg);
    let mut merged = Vec::new();
    for _ in 0..3 {
        merged.extend_from_slice(&cb);
    }
    let awi_b = Exp::new().b(false).i(0).i(0).i(1080).i(2340).i(0).i(0).i(1080).i(2340).done();
    let exp = one(
        "ActivityRelaunchItem",
        Exp::new().obj().i(-1).i(0).typed(&merged).typed(&awi_b).i(0x480).b(true).i(0).done().as_slice(),
    );
    assert_bytes!(tx_bytes(item.clone()), exp);
    roundtrip(item);
}

#[test]
fn activity_configuration_change_item() {
    // ActivityConfigurationChangeItem.writeToParcel: token, typed Configuration, typed ActivityWindowInfo, displayId.
    let cfg = Configuration::phone();
    let awi = ActivityWindowInfo::default();
    let item = ClientTransactionItem::ActivityConfigurationChange(ActivityConfigurationChangeItem {
        activity_token: BinderRef(binder("t")),
        configuration: cfg.clone(),
        activity_window_info: awi,
        display_id: 2,
    });
    let awi_b = Exp::new().b(false).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).done();
    let exp = one(
        "ActivityConfigurationChangeItem",
        Exp::new().obj().typed(&bytes_of(&cfg)).typed(&awi_b).i(2).done().as_slice(),
    );
    assert_bytes!(tx_bytes(item.clone()), exp);
    roundtrip(item);
}

#[test]
fn configuration_change_item_has_no_token() {
    // ConfigurationChangeItem.writeToParcel: typed Configuration, deviceId.
    let cfg = Configuration::phone();
    let item = ClientTransactionItem::ConfigurationChange(ConfigurationChangeItem { configuration: cfg.clone(), device_id: 0 });
    assert_bytes!(tx_bytes(item.clone()), one("ConfigurationChangeItem", Exp::new().typed(&bytes_of(&cfg)).i(0).done().as_slice()));
    assert!(item.activity_token().is_none());
    roundtrip(item);
}

#[test]
fn top_resumed_item() {
    let item = ClientTransactionItem::TopResumedActivityChange(TopResumedActivityChangeItem {
        activity_token: BinderRef(binder("t")),
        on_top: true,
    });
    assert_bytes!(tx_bytes(item.clone()), one("TopResumedActivityChangeItem", Exp::new().obj().b(true).done().as_slice()));
    roundtrip(item);
}

#[test]
fn move_to_display_item() {
    // MoveToDisplayItem.writeToParcel: token, targetDisplayId, typed Configuration, typed ActivityWindowInfo.
    let cfg = Configuration::phone();
    let item = ClientTransactionItem::MoveToDisplay(MoveToDisplayItem {
        activity_token: BinderRef(binder("t")),
        target_display_id: 1,
        configuration: cfg.clone(),
        activity_window_info: ActivityWindowInfo::default(),
    });
    let awi_b = Exp::new().b(false).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).done();
    assert_bytes!(
        tx_bytes(item.clone()),
        one("MoveToDisplayItem", Exp::new().obj().i(1).typed(&bytes_of(&cfg)).typed(&awi_b).done().as_slice())
    );
    roundtrip(item);
}

#[test]
fn enter_pip_requested_and_pip_state_items() {
    let item = ClientTransactionItem::EnterPipRequested(EnterPipRequestedItem { activity_token: BinderRef(binder("t")) });
    assert_bytes!(tx_bytes(item.clone()), one("EnterPipRequestedItem", Exp::new().obj().done().as_slice()));
    roundtrip(item);
    // PipStateTransactionItem.writeToParcel: token, then PictureInPictureUiState.writeToParcel inline.
    let item = ClientTransactionItem::PipStateTransaction(PipStateTransactionItem {
        activity_token: BinderRef(binder("t")),
        pip_state: PictureInPictureUiState { is_stashed: true, is_transitioning_to_pip: false },
    });
    assert_bytes!(tx_bytes(item.clone()), one("PipStateTransactionItem", Exp::new().obj().b(true).b(false).done().as_slice()));
    roundtrip(item);
}

#[test]
fn refresh_callback_and_splash_items() {
    let item = ClientTransactionItem::RefreshCallback(RefreshCallbackItem { activity_token: BinderRef(binder("t")), post_execution_state: lifecycle_state::ON_PAUSE });
    assert_bytes!(tx_bytes(item.clone()), one("RefreshCallbackItem", Exp::new().obj().i(4).done().as_slice()));
    roundtrip(item);
    // TransferSplashScreenViewStateItem: token, typed splash (null), typed SurfaceControl (null).
    let item = ClientTransactionItem::TransferSplashScreenViewState(TransferSplashScreenViewStateItem {
        activity_token: BinderRef(binder("t")),
        splash_screen_view: None,
        starting_window_leash: None,
    });
    assert_bytes!(tx_bytes(item.clone()), one("TransferSplashScreenViewStateItem", Exp::new().obj().i(0).i(0).done().as_slice()));
    roundtrip(item);
}

#[test]
fn window_context_items() {
    // WindowContextInfoChangeItem.writeToParcel: clientToken, typed WindowContextInfo(typed Configuration, displayId).
    let cfg = Configuration::phone();
    let item = ClientTransactionItem::WindowContextInfoChange(WindowContextInfoChangeItem {
        client_token: BinderRef(binder("ct")),
        configuration: cfg.clone(),
        display_id: 4,
    });
    let info = Exp::new().typed(&bytes_of(&cfg)).i(4).done();
    assert_bytes!(tx_bytes(item.clone()), one("WindowContextInfoChangeItem", Exp::new().obj().typed(&info).done().as_slice()));
    roundtrip(item);
    let item = ClientTransactionItem::WindowContextWindowRemoval(WindowContextWindowRemovalItem { client_token: BinderRef(binder("ct")) });
    assert_bytes!(tx_bytes(item.clone()), one("WindowContextWindowRemovalItem", Exp::new().obj().done().as_slice()));
    roundtrip(item);
}

#[test]
fn window_state_resize_item_golden() {
    // WindowStateResizeItem.writeToParcel (WindowStateResizeItem.java:150): IWindow binder, then
    // WindowRelayoutResult.writeToParcel inline, reportDraw, forceLayout, displayId, syncWithBuffers, dragResizing.
    use rbabi_window::relayout::WindowRelayoutResult;
    let mut layout: WindowRelayoutResult<Configuration> = WindowRelayoutResult::default();
    layout.sync_seq_id = 9;
    layout.merged_configuration.global = Configuration::phone();
    layout.merged_configuration.override_ = Configuration::phone();
    layout.merged_configuration.merged = Configuration::phone();
    let item = ClientTransactionItem::WindowStateResize(Box::new(WindowStateResizeItem {
        window: BinderRef(binder("w")),
        layout: layout.clone(),
        report_draw: true,
        force_layout: false,
        display_id: 0,
        sync_with_buffers: false,
        drag_resizing: true,
    }));
    let mut inner = Parcel::new();
    layout.write_to_parcel(&mut inner);
    let exp = one(
        "WindowStateResizeItem",
        Exp::new().obj().raw(&masked(&inner)).b(true).b(false).i(0).b(false).b(true).done().as_slice(),
    );
    assert_bytes!(tx_bytes(item.clone()), exp);
    let back = roundtrip(item);
    assert_eq!(back.class_name(), "android.app.servertransaction.WindowStateResizeItem");
}

fn launch_item(with_controller: bool, then_class: &str) -> (ClientTransactionItem, Vec<u8>) {
    let cur = Configuration::phone();
    let over = Configuration::for_display(1080, 2000, 400);
    let mut info = ActivityInfo::new(ComponentInfo::default());
    info.component.item.name = Some("com.example.Main".into());
    info.component.item.package_name = Some("com.example".into());
    let it = intent("android.intent.action.MAIN");
    let li = LaunchActivityItem {
        activity_token: BinderRef(binder("tok")),
        ident: 0x1234,
        cur_config: cur.clone(),
        override_config: over.clone(),
        device_id: 0,
        referrer: Some("com.caller".into()),
        voice_interactor: None,
        proc_state: PROCESS_STATE_TOP,
        state: None,
        persistent_state: None,
        pending_results: Some(vec![]),
        pending_new_intents: None,
        scene_transition_info: None,
        is_forward: true,
        profiler_info: None,
        assist_token: BinderRef(binder("assist")),
        activity_client_controller: with_controller.then(|| BinderRef(binder("acc"))),
        shareable_activity_token: BinderRef(binder("share")),
        launched_from_bubble: false,
        task_fragment_token: None,
        initial_caller_info_access_token: BinderRef(binder("ica")),
        activity_window_info: ActivityWindowInfo::default(),
        display_id: 0,
        intent: it.clone(),
        info: info.clone(),
    };
    // LaunchActivityItem.writeToParcel (LaunchActivityItem.java:215-247), in order.
    let awi_b = Exp::new().b(false).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).done();
    let mut e = Exp::new();
    e.obj() // activityToken
        .i(0x1234) // ident
        .typed(&bytes_of(&cur))
        .typed(&bytes_of(&over))
        .i(0) // deviceId
        .s16(Some("com.caller"))
        .null() // voiceInteractor (writeStrongInterface(null))
        .i(PROCESS_STATE_TOP)
        .i(-1) // writeBundle(null)
        .i(-1) // writePersistableBundle(null)
        .i(0) // writeTypedList(empty)
        .i(-1) // writeTypedList(null)
        .i(0) // writeTypedObject(null sceneTransitionInfo)
        .b(true) // isForward
        .i(0) // writeTypedObject(null profilerInfo)
        .obj(); // assistToken
    if with_controller {
        e.obj();
    } else {
        e.null();
    }
    e.obj() // shareableActivityToken
        .b(false) // launchedFromBubble
        .null() // taskFragmentToken
        .obj() // initialCallerInfoAccessToken
        .typed(&awi_b)
        .i(0) // displayId
        .typed(&bytes_of(&it))
        .typed(&bytes_of(&info));
    let _ = then_class;
    (ClientTransactionItem::LaunchActivity(Box::new(li)), e.done())
}

#[test]
fn launch_activity_item_golden() {
    let (item, body) = launch_item(true, "");
    assert_bytes!(tx_bytes(item.clone()), one("LaunchActivityItem", &body));
    roundtrip(item);
    let (item, body) = launch_item(false, "");
    assert_bytes!(tx_bytes(item.clone()), one("LaunchActivityItem", &body));
    roundtrip(item);
}

#[test]
fn launch_with_state_profiler_results_and_intents_roundtrips() {
    let (item, _) = launch_item(true, "");
    let ClientTransactionItem::LaunchActivity(mut li) = item else { unreachable!() };
    let mut state = Bundle::new();
    state.put_string("k", "v");
    state.put_int("n", 3);
    li.state = Some(state);
    let mut ps = rbabi_intent::PersistableBundle::new();
    ps.put_int("p", 1);
    li.persistent_state = Some(ps);
    li.pending_results = Some(vec![ResultInfo { result_who: Some("who".into()), request_code: 1, result_code: -1, data: Some(intent("x.Y")), caller_token: Some(BinderRef(binder("c"))) }]);
    li.pending_new_intents = Some(vec![ReferrerIntent { intent: intent("n.I"), referrer: Some("r".into()), caller_token: None }]);
    li.profiler_info = Some(rbabi_app::ProfilerInfo { profile_file: Some("/data/p".into()), sampling_interval: 10, ..Default::default() });
    li.scene_transition_info = Some(SceneTransitionInfo::default());
    li.voice_interactor = Some(BinderRef(binder("vi")));
    li.task_fragment_token = Some(BinderRef(binder("tf")));
    li.launched_from_bubble = true;
    roundtrip(ClientTransactionItem::LaunchActivity(li));
}

#[test]
fn launch_plus_resume_transaction_and_its_accessors() {
    // The transaction ActivityTaskSupervisor.realStartActivityLocked sends (ActivityTaskSupervisor.java:1061-1096):
    // scheduleTransactionItems(launchActivityItem, lifecycleItem).
    let (launch, lbody) = launch_item(true, "");
    let token = launch.activity_token().unwrap().clone();
    let resume = ClientTransactionItem::ResumeActivity(ResumeActivityItem {
        activity_token: token.clone(),
        proc_state: PROCESS_STATE_UNKNOWN,
        is_forward: true,
        should_send_compat_fake_focus: false,
    });
    let mut tx = ClientTransaction::new();
    tx.add(launch).add(resume);
    // The callbacks list holds the launch, the lifecycle request is the resume, the token is the launch's.
    assert_eq!(tx.callbacks().len(), 1);
    assert!(matches!(tx.lifecycle_state_request(), Some(ClientTransactionItem::ResumeActivity(_))));
    assert_eq!(tx.activity_token(), Some(&token));
    let mut e = Exp::new();
    e.i(2).s16(Some(&cls("LaunchActivityItem"))).raw(&lbody).s16(Some(&cls("ResumeActivityItem")));
    // the token object of the Resume item is the same token as the launch's: the masked bytes agree
    e.obj().i(-1).b(true).b(false);
    assert_bytes!(bytes_of(&tx), e.done());
}

#[test]
fn schedule_transaction_request_layout() {
    // IApplicationThread.scheduleTransaction: code 55, interface token, typed object (1 + the list).
    assert_eq!(SCHEDULE_TRANSACTION, 55);
    let mut tx = ClientTransaction::new();
    tx.add(ClientTransactionItem::StopActivity(StopActivityItem { activity_token: BinderRef(binder("t")) }));
    let p = schedule_transaction_request(&tx);
    let mut e = Exp::new();
    // writeInterfaceToken: strict-mode policy (0x80), work source (-1), 'SYST', String16 descriptor
    e.i(i32::MIN).i(-1).i(0x5359_5354).s16(Some("android.app.IApplicationThread"));
    e.i(1).raw(&bytes_of(&tx));
    assert_bytes!(masked(&p), e.done());
}

#[test]
fn unknown_item_class_is_rejected() {
    let mut p = Parcel::new();
    p.write_i32(1);
    p.write_string16(Some("android.app.servertransaction.NoSuchItem"));
    p.rewind();
    assert!(ClientTransaction::read_from_parcel(&mut p).is_err());
}

#[test]
fn hostile_counts_are_rejected() {
    let mut p = Parcel::new();
    p.write_i32(i32::MAX);
    p.rewind();
    assert!(ClientTransaction::read_from_parcel(&mut p).is_err());
}

// ---- task info ---------------------------------------------------------------------------------

fn task_info_expected(cfg_bytes: &[u8], task_id: i32) -> Vec<u8> {
    // TaskInfo.writeTaskToParcel (TaskInfo.java:470-530) for `TaskInfo::new(task_id, token)`.
    let mut e = Exp::new();
    e.i(0) // userId
        .i(task_id)
        .i(0) // effectiveUid
        .i(0) // displayId
        .b(false) // isRunning
        .i(0) // baseIntent: writeTypedObject(null)
        .i(-1) // 4 x ComponentName.writeToParcel(null)
        .i(-1)
        .i(-1)
        .i(-1)
        .i(0) // numActivities
        .l(0) // lastActiveTime
        .i(0) // taskDescription null
        .b(false) // supportsMultiWindow
        .i(0) // resizeMode
        .raw(cfg_bytes)
        .obj() // token
        .i(0) // topActivityType
        .i(0) // pictureInPictureParams
        .b(false) // shouldDockBigOverlays
        .i(0)
        .i(0) // launchIntoPipHostTaskId, lastParentTaskIdBeforePip
        .i(0) // displayCutoutInsets
        .i(0) // topActivityInfo
        .b(false) // isResizeable
        .i(0)
        .i(0)
        .i(0) // minWidth, minHeight, defaultMinSize
        .i(0) // writeBinderList(empty)
        .i(0) // positionInParent
        .i(0) // parentTaskId
        .b(false) // isFocused
        .b(false) // isVisible
        .b(false) // isVisibleRequested
        .b(false) // isTopActivityNoDisplay
        .b(false) // isSleeping
        .i(0) // locusId
        .i(-1) // displayAreaFeatureId = FEATURE_UNDEFINED
        .b(false) // isTopActivityTransparent
        .b(false) // isActivityStackTransparent
        .i(0) // lastNonFullscreenBounds
        .i(0) // capturedLink
        .l(0) // capturedLinkTimestamp
        .i(0) // requestedVisibleTypes
        .l(0) // topActivityRequestOpenInBrowserEducationTimestamp
        // appCompatTaskInfo: typed object
        .i(1)
        .i(0) // mTopActivityFlags
        .i(-1)
        .i(-1)
        .i(-1)
        .i(-1) // letterbox position x2, width, height
        .typed(&Exp::new().i(0).i(0).i(0).i(0).done()) // topActivityAppBounds
        .i(0) // topActivityLetterboxBounds
        .typed(&Exp::new().i(0).i(-1).done()) // cameraCompatTaskInfo (mode 0, rotation -1)
        .f(-1.0) // topNonResizableActivityAspectRatio
        .i(0) // topActivityMainWindowFrame
        .b(false); // isAppBubble
    e.done()
}

#[test]
fn task_info_defaults_golden() {
    let ti = TaskInfo::new(7, BinderRef(binder("wct")));
    let mut p = Parcel::new();
    ti.write_task(&mut p);
    assert_bytes!(masked(&p), task_info_expected(&bytes_of(&Configuration::default()), 7));
    p.rewind();
    assert_eq!(TaskInfo::read_task(&mut p).unwrap(), ti);
}

#[test]
fn running_and_recent_task_info_prefix_their_ids() {
    // RunningTaskInfo: writeInt(id) + task. RecentTaskInfo: writeInt(id), writeInt(persistentId) + task.
    let ti = TaskInfo::new(7, BinderRef(binder("wct")));
    let task_bytes = task_info_expected(&bytes_of(&Configuration::default()), 7);
    let r = RunningTaskInfo::new(ti.clone());
    let mut e = Exp::new();
    e.i(7).raw(&task_bytes);
    assert_bytes!(bytes_of(&r), e.done());
    let mut running = ti.clone();
    running.is_running = false;
    let rc = RecentTaskInfo::new(running);
    assert_eq!(rc.id, -1, "a task that is not running has id -1 in the recents list");
    assert_eq!(rc.persistent_id, 7);
    let mut task_not_running = task_bytes.clone();
    let _ = &mut task_not_running;
    let mut e = Exp::new();
    e.i(-1).i(7).raw(&task_bytes);
    assert_bytes!(bytes_of(&rc), e.done());
    let mut p = Parcel::new();
    r.write_to_parcel(&mut p);
    rc.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(RunningTaskInfo::read_from_parcel(&mut p).unwrap(), r);
    assert_eq!(RecentTaskInfo::read_from_parcel(&mut p).unwrap(), rc);
}

#[test]
fn task_info_with_everything_roundtrips() {
    let mut ti = TaskInfo::new(3, BinderRef(binder("wct")));
    ti.user_id = 10;
    ti.effective_uid = 10123;
    ti.is_running = true;
    ti.base_intent = Some(intent("android.intent.action.MAIN"));
    ti.base_activity = Some(ComponentName::new("a", "a.B"));
    ti.top_activity = Some(ComponentName::new("a", "a.C"));
    ti.real_activity = Some(ComponentName::new("a", "a.B"));
    ti.num_activities = 2;
    ti.last_active_time = 123456789012;
    ti.task_description = Some(TaskDescription { label: Some("Label".into()), color_primary: 0xff00ff, ..Default::default() });
    ti.supports_multi_window = true;
    ti.resize_mode = 2;
    ti.configuration = Configuration::phone();
    ti.top_activity_type = 1;
    ti.picture_in_picture_params = Some(PictureInPictureParams { aspect_ratio: Some((16, 9)), title: Some("t".into()), ..Default::default() });
    ti.top_activity_info = Some(ActivityInfo::new(ComponentInfo::default()));
    ti.is_resizeable = true;
    ti.launch_cookies = vec![BinderRef(binder("cookie"))];
    ti.position_in_parent = Some(rbabi_base::Point { x: 1, y: 2 });
    ti.parent_task_id = -1;
    ti.is_focused = true;
    ti.is_visible = true;
    ti.top_activity_locus_id = Some(LocusId("loc".into()));
    ti.captured_link = Some(rbabi_intent::Uri::parse("https://example.com/x"));
    ti.last_non_fullscreen_bounds = Some(Rect::new(1, 2, 3, 4));
    ti.top_activity_main_window_frame = Some(Rect::new(0, 0, 10, 10));
    let mut p = Parcel::new();
    ti.write_task(&mut p);
    p.rewind();
    let back = TaskInfo::read_task(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0);
    assert_eq!(back, ti);
}

#[test]
fn root_task_info_golden_prefix() {
    // RootTaskInfo.writeToParcel (ActivityTaskManager.java:535): typed bounds, int[] ids, String[] names,
    // typed Rect[] bounds, int[] userIds, int visible, int position, then the task.
    let ti = TaskInfo::new(2, BinderRef(binder("wct")));
    let r = RootTaskInfo {
        bounds: Rect::new(0, 0, 100, 200),
        child_task_ids: vec![2],
        child_task_names: vec!["a/.B".into()],
        child_task_bounds: vec![Rect::new(0, 0, 100, 200)],
        child_task_user_ids: vec![0],
        visible: true,
        position: 1,
        task: ti.clone(),
    };
    let rect = Exp::new().i(0).i(0).i(100).i(200).done();
    let mut e = Exp::new();
    e.typed(&rect).i(1).i(2).i(1).s16(Some("a/.B")).i(1).typed(&rect).i(1).i(0).i(1).i(1);
    e.raw(&task_info_expected(&bytes_of(&Configuration::default()), 2));
    assert_bytes!(bytes_of(&r), e.done());
    let mut p = Parcel::new();
    r.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(RootTaskInfo::read_from_parcel(&mut p).unwrap(), r);
}

#[test]
fn task_description_golden() {
    // TaskDescription.writeToParcel (ActivityManager.java:2593).
    let td = TaskDescription {
        label: Some("Hi".into()),
        icon: Some(TaskIcon::Resource { package: Some("p".into()), res_id: 0x7f01, use_monochrome: false, inset_scale: 0.5, blend_mode: 3 }),
        color_primary: 1,
        color_background: 2,
        status_bar_color: 3,
        navigation_bar_color: 4,
        system_bars_appearance: 5,
        top_opaque_system_bars_appearance: 6,
        ensure_status_bar_contrast_when_transparent: true,
        ensure_navigation_bar_contrast_when_transparent: false,
        resize_mode: 2,
        min_width: 100,
        min_height: 200,
        icon_filename: Some("f.png".into()),
        color_background_floating: 9,
        partial: false,
    };
    let mut e = Exp::new();
    e.i(1).s16(Some("Hi"));
    // Icon.writeToParcel (Icon.java:1143): type 2 = RESOURCE: package, resId, useMonochrome, insetScale; tint 0; blendMode
    e.i(1).i(2).s16(Some("p")).i(0x7f01).b(false).f(0.5).i(0).i(3);
    e.i(1).i(2).i(3).i(4).i(5).i(6).b(true).b(false).i(2).i(100).i(200);
    e.i(1).s16(Some("f.png")).i(9);
    assert_bytes!(bytes_of(&td), e.done());
    let mut p = Parcel::new();
    td.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(TaskDescription::read_from_parcel(&mut p).unwrap(), td);
}

#[test]
fn task_description_with_bitmap_icon_is_partial() {
    // A bitmap icon (type 1) cannot be skipped: what follows is unavailable; the label survives.
    let mut p = Parcel::new();
    p.write_i32(1);
    p.write_string16(Some("Label"));
    p.write_i32(1);
    p.write_i32(1); // TYPE_BITMAP
    p.write_i32(0xdead);
    p.rewind();
    let td = TaskDescription::read_from_parcel(&mut p).unwrap();
    assert_eq!(td.label.as_deref(), Some("Label"));
    assert!(td.partial);
    assert_eq!(td.icon, Some(TaskIcon::Unparsed { icon_type: 1 }));
}

#[test]
fn task_description_without_label_or_icon() {
    let td = TaskDescription { color_primary: 7, ..Default::default() };
    let mut e = Exp::new();
    e.i(0).i(0).i(7).i(0).i(0).i(0).i(0).i(0).b(false).b(false).i(0).i(0).i(0).i(0).i(0);
    assert_bytes!(bytes_of(&td), e.done());
}

#[test]
fn wait_result_and_pip_params() {
    // WaitResult.writeToParcel: result, timeout (int), ComponentName.writeToParcel(who), totalTime, launchState.
    let w = WaitResult { result: 0, timeout: false, who: Some(ComponentName::new("a", "a.B")), total_time: 42, launch_state: 1 };
    assert_bytes!(bytes_of(&w), Exp::new().i(0).i(0).s16(Some("a")).s16(Some("a.B")).l(42).i(1).done());
    let w0 = WaitResult::default();
    assert_bytes!(bytes_of(&w0), Exp::new().i(0).i(0).i(-1).l(0).i(0).done());
    // PictureInPictureParams.writeToParcel (PictureInPictureParams.java:714).
    let pp = PictureInPictureParams { aspect_ratio: Some((4, 3)), auto_enter_enabled: Some(true), title: Some("T".into()), ..Default::default() };
    // aspect 4/3, no expanded, no actions, null close action, no hint, autoEnter true, no seamless,
    // title "T" (flag 1 + TextUtils.writeToParcel: kind 1 + String8), no subtitle, no isLaunchIntoPip.
    let mut e2 = Exp::new();
    e2.i(1).i(4).i(3).i(0).i(0).i(0).i(0).i(1).b(true).i(0).i(1).i(1).raw(&[1, 0, 0, 0, b'T', 0, 0, 0]).i(0).i(0);
    assert_bytes!(bytes_of(&pp), e2.done());
    let mut p = Parcel::new();
    pp.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(PictureInPictureParams::read_from_parcel(&mut p).unwrap(), pp);
}

#[test]
fn window_state_insets_control_change_item_golden() {
    // WindowStateInsetsControlChangeItem.writeToParcel: IWindow binder, typed InsetsState, typed InsetsSourceControl.Array.
    use rbabi_window::insets::{InsetsSourceControlArray, InsetsState};
    let item = ClientTransactionItem::WindowStateInsetsControlChange(Box::new(WindowStateInsetsControlChangeItem {
        window: BinderRef(binder("w")),
        insets_state: InsetsState::default(),
        active_controls: InsetsSourceControlArray::default(),
    }));
    let body = Exp::new()
        .obj()
        .typed(&bytes_of(&InsetsState::default()))
        .typed(&bytes_of(&InsetsSourceControlArray::default()))
        .done();
    assert_bytes!(tx_bytes(item.clone()), one("WindowStateInsetsControlChangeItem", &body));
    roundtrip(item);
}

#[test]
fn pip_params_with_remote_actions_golden() {
    // PictureInPictureParams.writeToParcel (:714): actions = int 1 + writeTypedList (count, then `1` + RemoteAction.writeToParcel (:155)
    // each: Icon (type 2 RESOURCE: String16 package, resId, boolean useMonochrome, float insetScale, int hasTint, int blendMode),
    // title and contentDescription as TextUtils.writeToParcel (kind 1 + String8), the PendingIntent's strong binder, enabled, shouldShowIcon),
    // then the close action as a typed object (`1` + the same, or 0).
    use rbabi_lifecycle::taskinfo::RemoteAction;
    use rbabi_notif::icon::Icon;
    let ic = Icon::with_resource("com.example", 0x7f08_0001);
    let a = RemoteAction { icon: ic.clone(), title: "Pause".into(), content_description: "Pause playback".into(), action_intent: None, enabled: true, should_show_icon: false };
    let pp = PictureInPictureParams { actions: Some(vec![a.clone(), a.clone()]), close_action: Some(a.clone()), ..Default::default() };
    let bytes = bytes_of(&pp);
    // no aspect ratio, no expanded ratio, actions set, two of them
    let mut head = Exp::new();
    head.i(0).i(0).i(1).i(2).i(1);
    let head = head.done();
    assert_eq!(&bytes[..head.len()], head.as_slice(), "header of the list");
    // the first action's icon: type, package, res id, monochrome, inset scale, no tint, blend mode SRC_IN (5)
    let mut icon = Exp::new();
    icon.i(2).s16(Some("com.example")).i(0x7f08_0001).b(false).raw(&0f32.to_le_bytes()).i(0).i(5);
    let off = 5 * 4;
    let icon = icon.done();
    assert_eq!(&bytes[off..off + icon.len()], icon.as_slice(), "RemoteAction.mIcon");
    // round trip, including the second action and the close action
    let mut p = Parcel::new();
    pp.write_to_parcel(&mut p);
    p.rewind();
    let back = PictureInPictureParams::read_from_parcel(&mut p).unwrap();
    assert_eq!(p.data_avail(), 0);
    assert_eq!(back, pp);
    assert_eq!(back.actions.as_ref().unwrap().len(), 2);
    assert_eq!(back.close_action.as_ref().unwrap().title, "Pause");
    // an empty list stays "set" (an app clearing its actions)
    let none = PictureInPictureParams { actions: Some(vec![]), ..Default::default() };
    let mut p = Parcel::new();
    none.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(PictureInPictureParams::read_from_parcel(&mut p).unwrap().actions, Some(vec![]));
}
