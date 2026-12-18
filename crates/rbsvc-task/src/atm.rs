//! `activity_task`: `android.app.IActivityTaskManager`.
//!
//! The binder object is [`AtmBinder`]: a `Remotable` that handles by hand the transactions whose parameters
//! the generated stub cannot carry or would reject (see [`HAND_CODED`]) and delegates every other code to the
//! generated `ActivityTaskManagerStub` over [`AtmImpl`].

use std::sync::Arc;

use rbabi_app::{ConfigurationInfo, Configuration as WireConfig};
use rbabi_base::{Point, Rect};
use rbabi_intent::{Bundle, ComponentName as WireComponent, Intent as WireIntent, ParceledListSlice, Value};
use rbabi_lifecycle::*;
use rbbinder::parcelable::write_typed_list;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::app::i_activity_task_manager::{
    transactions as tx, ActivityTaskManagerStub, IActivityTaskManager, DESCRIPTOR,
};
use rbtask::{ActivityToken, Caller, TaskId};

use crate::service::*;
use crate::wire::*;

/// The transaction codes [`AtmBinder`] decodes itself, and why.
pub const HAND_CODED: &[(u32, &str)] = &[
    (tx::START_ACTIVITY, "null resultTo/profilerInfo/options"),
    (tx::START_ACTIVITIES, "null resultTo/options"),
    (tx::START_ACTIVITY_AS_USER, "null resultTo/profilerInfo/options"),
    (tx::START_NEXT_MATCHING_ACTIVITY, "null options"),
    (tx::START_ACTIVITY_INTENT_SENDER, "null fillInIntent/resultTo/options"),
    (tx::START_ACTIVITY_AND_WAIT, "WaitResult unmapped"),
    (tx::START_ACTIVITY_WITH_CONFIG, "null newConfig/resultTo/options"),
    (tx::START_ACTIVITY_FROM_RECENTS, "null options"),
    (tx::START_ACTIVITY_AS_CALLER, "null resultTo/profilerInfo/options"),
    (tx::GET_TASKS, "List<RunningTaskInfo> unmapped"),
    (tx::MOVE_TASK_TO_FRONT, "null options"),
    (tx::GET_RECENT_TASKS, "ParceledListSlice<RecentTaskInfo> unmapped"),
    (tx::REPORT_ASSIST_CONTEXT_EXTRAS, "AssistStructure/AssistContent unmapped"),
    (tx::GET_FOCUSED_ROOT_TASK_INFO, "RootTaskInfo unmapped"),
    (tx::ADD_APP_TASK, "TaskDescription/Bitmap unmapped"),
    (tx::GET_TASK_DESCRIPTION_ICON, "Bitmap unmapped"),
    (tx::GET_ALL_ROOT_TASK_INFOS, "RootTaskInfo unmapped"),
    (tx::GET_ROOT_TASK_INFO, "RootTaskInfo unmapped"),
    (tx::GET_ALL_ROOT_TASK_INFOS_ON_DISPLAY, "RootTaskInfo unmapped"),
    (tx::GET_ROOT_TASK_INFO_ON_DISPLAY, "RootTaskInfo unmapped"),
    (tx::GET_TASK_SNAPSHOT, "TaskSnapshot unmapped"),
    (tx::TAKE_TASK_SNAPSHOT, "TaskSnapshot unmapped"),
    (tx::REGISTER_REMOTE_ANIMATION_FOR_NEXT_ACTIVITY_START, "RemoteAnimationAdapter unmapped"),
    (tx::REGISTER_REMOTE_ANIMATIONS_FOR_DISPLAY, "RemoteAnimationDefinition unmapped"),
    (tx::ON_SPLASH_SCREEN_VIEW_COPY_FINISHED, "SplashScreenViewParcelable unmapped"),
    (tx::ON_PICTURE_IN_PICTURE_UI_STATE_CHANGED, "PictureInPictureUiState unmapped"),
    (tx::START_BACK_NAVIGATION, "BackNavigationInfo unmapped"),
    (tx::REPORT_HANDOFF_ACTIVITY_DATA, "HandoffActivityData unmapped"),
];

/// Resolves the `IIntentSender` of `startActivityIntentSender` (the `PendingIntent` record store, owned by the
/// activity-manager adapter). Without one the call answers `UnsupportedOperationException`.
pub trait IntentSenderResolver: Send + Sync {
    /// The intent the sender stands for, with `fill_in` merged, and the creator's `(uid, package)`.
    fn resolve(
        &self,
        target: &SpIBinder,
        fill_in: Option<&WireIntent>,
        resolved_type: Option<&str>,
        flags_mask: i32,
        flags_values: i32,
    ) -> Option<(WireIntent, i32, String)>;
}

/// Receives what an app answers to `IApplicationThread.requestAssistContextExtras`
/// (`IActivityTaskManager.reportAssistContextExtras(assistToken, extras, structure, content, referrer)`).
pub trait AssistReportSink: Send + Sync {
    /// `structure` is the parcel positioned after the typed marker of the `AssistStructure` (`None`: the app sent none); it holds
    /// a binder: read what is needed before returning.
    fn report(&self, assist_token: Option<SpIBinder>, structure: Option<&mut Parcel>);
}

/// The `IActivityTaskManager` binder.
pub struct AtmBinder {
    svc: TaskService,
    stub: ActivityTaskManagerStub<AtmImpl>,
}

impl AtmBinder {
    pub fn new(svc: TaskService) -> AtmBinder {
        AtmBinder { stub: ActivityTaskManagerStub::new(AtmImpl { svc: svc.clone() }), svc }
    }

    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::Local(Arc::new(self))
    }

    fn hand(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        match self.hand_inner(code, data, reply, oneway) {
            Ok(st) => st,
            Err(e) => bad_args(e),
        }
    }

    fn start_common(
        &self,
        data: &mut Parcel,
        reply: &mut Parcel,
        oneway: bool,
        with_user: bool,
        with_feature: bool,
    ) -> Result<StatusT, StatusT> {
        // startActivity / startActivityAsUser:
        //   caller, callingPackage, callingFeatureId, intent, resolvedType, resultTo, resultWho,
        //   requestCode, flags, profilerInfo, options [, userId]
        let mut a = Args(data);
        let caller = a.binder()?;
        let pkg = a.string_or_empty()?;
        if with_feature {
            let _feature = a.string()?;
        }
        let intent = a.intent()?;
        let resolved = a.string_or_empty()?;
        let result_to = a.binder()?;
        let who = a.string()?;
        let code = a.int()?;
        let flags = a.int()?;
        let _profiler = a.profiler_info()?;
        let options = a.bundle()?;
        let user = if with_user { a.int()? } else { USER_CURRENT };
        let r = match intent {
            None => Err(Status::illegal_argument("intent is null")),
            Some(i) => self.svc.start_activity_binder(StartArgs {
                caller_thread: caller.as_ref(),
                calling_package: &pkg,
                intent: &i,
                resolved_type: nonempty(&resolved),
                result_to: result_to.as_ref(),
                result_who: who.as_deref(),
                request_code: code,
                start_flags: flags,
                options: options.as_ref(),
                user_id: user,
                in_task: None,
            }),
        };
        Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
    }

    fn hand_inner(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> Result<StatusT, StatusT> {
        let svc = &self.svc;
        match code {
            tx::START_ACTIVITY => self.start_common(data, reply, oneway, false, true),
            tx::START_ACTIVITY_AS_USER => self.start_common(data, reply, oneway, true, true),
            tx::START_ACTIVITIES => {
                let mut a = Args(data);
                let caller = a.binder()?;
                let pkg = a.string_or_empty()?;
                let _feature = a.string()?;
                let intents = a.intent_array()?;
                let types = a.string_array()?;
                let result_to = a.binder()?;
                let options = a.bundle()?;
                let user = a.int()?;
                let r = svc.start_activities_binder(caller.as_ref(), &pkg, &intents, &types, result_to.as_ref(), options.as_ref(), user);
                Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
            }
            tx::START_ACTIVITY_WITH_CONFIG => {
                let mut a = Args(data);
                let caller = a.binder()?;
                let pkg = a.string_or_empty()?;
                let _feature = a.string()?;
                let intent = a.intent()?;
                let resolved = a.string_or_empty()?;
                let result_to = a.binder()?;
                let who = a.string()?;
                let code = a.int()?;
                let start_flags = a.int()?;
                let _config = a.configuration()?;
                let options = a.bundle()?;
                let user = a.int()?;
                let r = match intent {
                    None => Err(Status::illegal_argument("intent is null")),
                    Some(i) => svc.start_activity_binder(StartArgs {
                        caller_thread: caller.as_ref(),
                        calling_package: &pkg,
                        intent: &i,
                        resolved_type: nonempty(&resolved),
                        result_to: result_to.as_ref(),
                        result_who: who.as_deref(),
                        request_code: code,
                        start_flags,
                        options: options.as_ref(),
                        user_id: user,
                        in_task: None,
                    }),
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
            }
            tx::START_ACTIVITY_AS_CALLER => {
                // caller, callingPackage, intent, resolvedType, resultTo, resultWho, requestCode, flags,
                // profilerInfo, options, ignoreTargetSecurity, userId
                let mut a = Args(data);
                let caller = a.binder()?;
                let pkg = a.string_or_empty()?;
                let intent = a.intent()?;
                let resolved = a.string_or_empty()?;
                let result_to = a.binder()?;
                let who = a.string()?;
                let code = a.int()?;
                let flags = a.int()?;
                let _profiler = a.profiler_info()?;
                let options = a.bundle()?;
                let _ignore_target_security = a.boolean()?;
                let user = a.int()?;
                let r = match intent {
                    None => Err(Status::illegal_argument("intent is null")),
                    Some(i) => svc.start_activity_binder(StartArgs {
                        caller_thread: caller.as_ref(),
                        calling_package: &pkg,
                        intent: &i,
                        resolved_type: nonempty(&resolved),
                        result_to: result_to.as_ref(),
                        result_who: who.as_deref(),
                        request_code: code,
                        start_flags: flags,
                        options: options.as_ref(),
                        user_id: user,
                        in_task: None,
                    }),
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
            }
            tx::START_ACTIVITY_AND_WAIT => {
                // caller, callingPackage, callingFeatureId, intent, resolvedType, resultTo, resultWho,
                // requestCode, flags, profilerInfo, options, userId -> WaitResult
                let mut a = Args(data);
                let caller = a.binder()?;
                let pkg = a.string_or_empty()?;
                let _feature = a.string()?;
                let intent = a.intent()?;
                let resolved = a.string_or_empty()?;
                let result_to = a.binder()?;
                let who = a.string()?;
                let code = a.int()?;
                let flags = a.int()?;
                let _profiler = a.profiler_info()?;
                let options = a.bundle()?;
                let user = a.int()?;
                let r = match intent {
                    None => Err(Status::illegal_argument("intent is null")),
                    Some(i) => svc
                        .start_activity_binder(StartArgs {
                            caller_thread: caller.as_ref(),
                            calling_package: &pkg,
                            intent: &i,
                            resolved_type: nonempty(&resolved),
                            result_to: result_to.as_ref(),
                            result_who: who.as_deref(),
                            request_code: code,
                            start_flags: flags,
                            options: options.as_ref(),
                            user_id: user,
                            in_task: None,
                        })
                        .map(|res| WaitResult {
                            result: res,
                            timeout: false,
                            who: i.component.clone().or_else(|| {
                                // the resolved component is what the start used
                                None
                            }),
                            total_time: 0,
                            launch_state: WaitResult::LAUNCH_STATE_COLD,
                        }),
                };
                Ok(reply_with(r, reply, oneway, |p, w| rbbinder::parcelable::write_typed_object(p, Some(&w))))
            }
            tx::START_NEXT_MATCHING_ACTIVITY => {
                let mut a = Args(data);
                let calling = a.binder()?;
                let intent = a.intent()?;
                let options = a.bundle()?;
                let r = match (calling, intent) {
                    (Some(c), Some(i)) => svc.start_next_matching_activity(&c, &i, options.as_ref()),
                    _ => Ok(false),
                };
                Ok(reply_with(r, reply, oneway, |p, v| p.write_bool(v)))
            }
            tx::START_ACTIVITY_INTENT_SENDER => {
                // caller, target, whitelistToken, fillInIntent, resolvedType, resultTo, resultWho, requestCode,
                // flagsMask, flagsValues, options
                let mut a = Args(data);
                let caller = a.binder()?;
                let target = a.binder()?;
                let _whitelist = a.binder()?;
                let fill_in = a.intent()?;
                let resolved = a.string_or_empty()?;
                let result_to = a.binder()?;
                let who = a.string()?;
                let code = a.int()?;
                let mask = a.int()?;
                let values = a.int()?;
                let options = a.bundle()?;
                let r = svc.start_activity_intent_sender(
                    caller.as_ref(),
                    target.as_ref(),
                    fill_in.as_ref(),
                    nonempty(&resolved),
                    result_to.as_ref(),
                    who.as_deref(),
                    code,
                    mask,
                    values,
                    options.as_ref(),
                );
                Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
            }
            tx::START_ACTIVITY_FROM_RECENTS => {
                let mut a = Args(data);
                let task = a.int()?;
                let _options = a.bundle()?;
                let r = svc.enforce_permission("android.permission.START_TASKS_FROM_RECENTS", "startActivityFromRecents()")
                    .and_then(|_| svc.start_activity_from_recents(task));
                Ok(reply_with(r, reply, oneway, |p, v| p.write_i32(v)))
            }
            tx::MOVE_TASK_TO_FRONT => {
                let mut a = Args(data);
                let app = a.binder()?;
                let pkg = a.string_or_empty()?;
                let task = a.int()?;
                let flags = a.int()?;
                let _options = a.bundle()?;
                let r = svc
                    .enforce_permission("android.permission.REORDER_TASKS", "moveTaskToFront()")
                    .and_then(|_| svc.check_calling_package(rbbinder::calling_uid() as i32, &pkg))
                    .map(|_| {
                        let _ = app;
                        svc.move_task_to_front(task, flags);
                    });
                Ok(reply_with(r, reply, oneway, |_, _| {}))
            }
            tx::GET_TASKS => {
                let mut a = Args(data);
                let max = a.int()?;
                let _only_visible_recents = a.boolean()?;
                let keep_extras = a.boolean()?;
                let _display = a.int()?;
                let mut list = svc.running_tasks(max.max(0) as usize, rbbinder::calling_uid() as i32);
                if !keep_extras {
                    for t in &mut list {
                        if let Some(i) = &mut t.task.base_intent {
                            i.extras = None;
                        }
                    }
                }
                Ok(reply_with(Ok(list), reply, oneway, |p, l| write_typed_list(p, Some(&l))))
            }
            tx::GET_RECENT_TASKS => {
                let mut a = Args(data);
                let max = a.int()?;
                let flags = a.int()?;
                let user = a.int()?;
                let r = svc
                    .handle_incoming_user(rbbinder::calling_uid() as i32, user)
                    .map(|_| svc.recent_tasks(max.max(0) as usize, flags, rbbinder::calling_uid() as i32));
                Ok(reply_with(r, reply, oneway, |p, l| {
                    // a parcelable return value: marker + `ParceledListSlice.writeToParcel`
                    p.write_i32(1);
                    ParceledListSlice::new(RecentTaskInfo::CLASS_NAME, l).write_inline(p);
                }))
            }
            tx::GET_FOCUSED_ROOT_TASK_INFO => {
                let r = Ok(svc.focused_root_task_info());
                Ok(reply_with(r, reply, oneway, |p, v| rbbinder::parcelable::write_typed_object(p, v.as_ref())))
            }
            tx::GET_ALL_ROOT_TASK_INFOS | tx::GET_ALL_ROOT_TASK_INFOS_ON_DISPLAY => {
                if code == tx::GET_ALL_ROOT_TASK_INFOS_ON_DISPLAY {
                    let _display = Args(data).int()?;
                }
                let r = Ok(svc.all_root_task_infos());
                Ok(reply_with(r, reply, oneway, |p, l| write_typed_list(p, Some(&l))))
            }
            tx::GET_ROOT_TASK_INFO | tx::GET_ROOT_TASK_INFO_ON_DISPLAY => {
                // (windowingMode, activityType [, displayId]): the focused one stands for "the" root task
                let mut a = Args(data);
                let _mode = a.int()?;
                let _ty = a.int()?;
                if code == tx::GET_ROOT_TASK_INFO_ON_DISPLAY {
                    let _d = a.int()?;
                }
                let r = Ok(svc.focused_root_task_info());
                Ok(reply_with(r, reply, oneway, |p, v| rbbinder::parcelable::write_typed_object(p, v.as_ref())))
            }
            tx::REPORT_ASSIST_CONTEXT_EXTRAS => {
                // (IBinder assistToken, in Bundle extras, in AssistStructure structure, in AssistContent content, in Uri referrer)
                let sink = svc.inner.assist_sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(sink) = sink {
                    let token = data.read_strong_binder().ok().flatten();
                    let has_extras = data.read_i32().unwrap_or(0) != 0;
                    let extras_ok = !has_extras || rbabi_intent::Bundle::read_nullable(data).is_ok();
                    if extras_ok && data.read_i32().unwrap_or(0) != 0 {
                        sink.report(token, Some(data));
                    } else {
                        sink.report(token, None);
                    }
                }
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::REGISTER_REMOTE_ANIMATION_FOR_NEXT_ACTIVITY_START
            | tx::REGISTER_REMOTE_ANIMATIONS_FOR_DISPLAY
            | tx::ON_SPLASH_SCREEN_VIEW_COPY_FINISHED
            | tx::REPORT_HANDOFF_ACTIVITY_DATA => {
                // void methods whose arguments we neither need nor can decode: accepted and ignored
                Ok(reply_with(Ok(()), reply, oneway, |_, _| {}))
            }
            tx::ON_PICTURE_IN_PICTURE_UI_STATE_CHANGED => {
                // `ATMS.onPictureInPictureUiStateChanged` (SystemUI -> the pinned activity), `enforceTaskPermission`: only the system / shell
                let state = { let mut a = Args(data); a.typed::<PictureInPictureUiState>()? };
                let uid = rbbinder::calling_uid();
                let r = if matches!(uid, 0 | 1000 | 2000) {
                    if let Some(s) = state {
                        self.svc.with_state(|st| st.core.0.on_pip_ui_state_changed(s.is_stashed, s.is_transitioning_to_pip));
                    }
                    Ok(())
                } else {
                    Err(Status::security(format!("Permission Denial: onPictureInPictureUiStateChanged() from uid={uid} requires android.permission.MANAGE_ACTIVITY_TASKS")))
                };
                Ok(reply_with(r, reply, oneway, |_, _| {}))
            }
            tx::GET_TASK_DESCRIPTION_ICON | tx::GET_TASK_SNAPSHOT | tx::TAKE_TASK_SNAPSHOT | tx::START_BACK_NAVIGATION => {
                // nullable returns (Bitmap, TaskSnapshot, BackNavigationInfo): null = "none"
                Ok(reply_with(Ok(()), reply, oneway, |p, _| p.write_i32(0)))
            }
            tx::ADD_APP_TASK => {
                // addAppTask(IBinder activityToken, Intent intent, TaskDescription, Bitmap): not modelled
                Ok(reply_with(Err(Status::unsupported("IActivityTaskManager.addAppTask")), reply, oneway, |_: &mut Parcel, _: ()| {}))
            }
            _ => Ok(rbaidl::rt::unsupported("IActivityTaskManager (hand)", reply, oneway)),
        }
    }
}

impl Remotable for AtmBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if HAND_CODED.iter().any(|(c, _)| *c == code) {
            let oneway = flags & rbbinder::FLAG_ONEWAY != 0;
            if !data.enforce_interface(DESCRIPTOR) {
                return rbaidl::rt::wrong_interface(reply, oneway);
            }
            return self.hand(code, data, reply, oneway);
        }
        self.stub.on_transact(code, data, reply, flags)
    }
}

/// The methods the generated stub decodes for us.
pub struct AtmImpl {
    svc: TaskService,
}

type R<T> = rbbinder::Result<T>;

/// `android.window.ITaskSnapshotManager` for the launcher's `TaskSnapshotManager` (it registers a listener at startup; Launcher3 crashed in
/// `Unable to start activity ... IActivityTaskManager.getTaskSnapshotManager` and restarted forever). No snapshots are ever taken: listeners are
/// accepted and never called, `getTaskSnapshot` / `takeTaskSnapshot` stay unsupported (the recents thumbnails stay empty).
struct NoSnapshots;

impl rbifaces::r#gen::android::window::i_task_snapshot_manager::ITaskSnapshotManager for NoSnapshots {
    fn register_task_snapshot_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_task_snapshot_listener(&self, _listener: &SpIBinder) -> R<()> {
        Ok(())
    }
}

/// `android.window.IWindowOrganizerController` and the sub-controllers it hands out (task / display-area / task-fragment organizers, multitasking,
/// transition metrics): the system has no shell, nobody organizes windows. Launcher3's `TaskFragmentOrganizer` thread died on
/// `UnsupportedOperationException: IActivityTaskManager.getWindowOrganizerController` (restart loop). Every call is accepted and does nothing:
/// void and boolean answers are the empty reply (a reader past the end of a `Parcel` gets 0 / null), the controllers are neutral binders again,
/// `registerTaskOrganizer` answers an empty `ParceledListSlice`.
struct NeutralController {
    descriptor: &'static str,
    /// Where the default display's configuration comes from (the `DisplayAreaInfo`s of `registerOrganizer`).
    svc: Option<TaskService>,
}

/// The stable `WindowContainerToken` binder of the display area of `feature` on the default display.
fn area_token(feature: i32) -> SpIBinder {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static TOKENS: OnceLock<Mutex<HashMap<i32, SpIBinder>>> = OnceLock::new();
    let mut m = TOKENS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    m.entry(feature).or_insert_with(|| SpIBinder::new_local(NeutralController { descriptor: "android.window.IWindowContainerToken", svc: None })).clone()
}

/// `android.window.DisplayAreaInfo` (token, configuration, displayId, featureId, rootDisplayAreaId).
struct DisplayAreaInfo {
    token: SpIBinder,
    configuration: WireConfig,
    display_id: i32,
    feature_id: i32,
    root_display_area_id: i32,
}

/// `android.window.DisplayAreaAppearedInfo`: typed info and typed leash. The leash is a `SurfaceControl` without a native object (nothing of
/// the shell's is organized by us, so nothing is ever attached to it).
struct DisplayAreaAppearedInfo {
    info: DisplayAreaInfo,
}

impl rbbinder::Parcelable for DisplayAreaAppearedInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(1);
        p.write_strong_binder(Some(&self.info.token));
        rbbinder::Parcelable::write_to_parcel(&self.info.configuration, p);
        p.write_i32(self.info.display_id);
        p.write_i32(self.info.feature_id);
        p.write_i32(self.info.root_display_area_id);
        p.write_i32(1); // the leash: a non-null SurfaceControl ...
        rbbinder::Parcelable::write_to_parcel(&rbabi_window::surface::SurfaceControl::empty(), p); // ... without a native object
    }
    fn read_from_parcel(_p: &mut Parcel) -> rbbinder::PResult<Self> {
        Err(rbbinder::status::BAD_VALUE)
    }
}

impl Remotable for NeutralController {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        let _ = data.enforce_interface(self.descriptor);
        reply.write_no_exception();
        match (self.descriptor, code) {
            // IWindowOrganizerController: getTaskOrganizerController .. getMultitaskingController, getTransitionMetricsReporter, getApplyToken
            ("android.window.IWindowOrganizerController", 6 | 7 | 8 | 9 | 12 | 13) => {
                let child = match code {
                    6 => "android.window.ITaskOrganizerController",
                    7 => "android.window.IDisplayAreaOrganizerController",
                    8 => "android.window.ITaskFragmentOrganizerController",
                    9 => "android.window.IMultitaskingController",
                    12 => "android.window.ITransitionMetricsReporter",
                    _ => "android.window.IWindowContainerToken",
                };
                reply.write_strong_binder(Some(&SpIBinder::new_local(NeutralController { descriptor: child, svc: self.svc.clone() })));
            }
            // ITaskOrganizerController.registerTaskOrganizer: List<TaskAppearedInfo> as an empty ParceledListSlice
            // IDisplayAreaOrganizerController.registerOrganizer(organizer, feature): List<DisplayAreaAppearedInfo>, empty too (System UI's WM shell
            // `DisplayAreaOrganizer.registerOrganizer` NPE-d on the neutral null: 3308 crashes in one stage-8 run)
            ("android.window.IDisplayAreaOrganizerController", 1) if self.svc.is_some() => {
                // registerOrganizer(organizer, feature): the display areas the System UI shell (RootDisplayAreaOrganizer, RootTaskDisplayAreaOrganizer)
                // asks for. Without an answer its `SplitStatusBarHider` died on a null `DisplayAreaInfo` at every start (docs/ORACLE.md 8). Only the
                // default display exists: FEATURE_ROOT and FEATURE_DEFAULT_TASK_CONTAINER are answered, every other feature has no area here.
                let _organizer = data.read_strong_binder();
                let feature = data.read_i32().unwrap_or(-1);
                let infos = match (feature, &self.svc) {
                    (0 | 1, Some(svc)) => vec![DisplayAreaAppearedInfo {
                        info: DisplayAreaInfo { token: area_token(feature), configuration: svc.default_wire_config(), display_id: 0, feature_id: feature, root_display_area_id: 0 },
                    }],
                    _ => Vec::new(),
                };
                reply.write_i32(1);
                ParceledListSlice::new("android.window.DisplayAreaAppearedInfo", infos).write_inline(reply);
            }
            ("android.window.ITaskOrganizerController", 1) | ("android.window.IDisplayAreaOrganizerController", 1) => {
                reply.write_i32(1);
                reply.write_i32(0);
            }
            _ => {}
        }
        rbbinder::status::OK
    }
}

impl IActivityTaskManager for AtmImpl {
    fn get_window_organizer_controller(&self) -> R<SpIBinder> {
        Ok(SpIBinder::new_local(NeutralController { descriptor: "android.window.IWindowOrganizerController", svc: Some(self.svc.clone()) }))
    }

    fn get_task_snapshot_manager(&self) -> R<SpIBinder> {
        Ok(rbifaces::r#gen::android::window::i_task_snapshot_manager::TaskSnapshotManagerStub::new(NoSnapshots).into_binder())
    }

    fn get_activity_client_controller(&self) -> R<SpIBinder> {
        self.svc.controller_binder().ok_or_else(|| Status::illegal_state("activity client controller not created"))
    }

    fn register_task_stack_listener(&self, listener: &SpIBinder) -> R<()> {
        self.svc.enforce_permission("android.permission.MANAGE_ACTIVITY_TASKS", "registerTaskStackListener()")?;
        self.svc.register_task_stack_listener(listener.clone());
        Ok(())
    }

    fn unregister_task_stack_listener(&self, listener: &SpIBinder) -> R<()> {
        self.svc.unregister_task_stack_listener(listener);
        Ok(())
    }

    fn set_focused_task(&self, task_id: i32) -> R<()> {
        self.svc.enforce_permission("android.permission.MANAGE_ACTIVITY_TASKS", "setFocusedTask()")?;
        self.svc.set_focused_task(task_id);
        Ok(())
    }

    fn set_focused_root_task(&self, task_id: i32) -> R<()> {
        self.svc.enforce_permission("android.permission.MANAGE_ACTIVITY_TASKS", "setFocusedRootTask()")?;
        self.svc.set_focused_task(task_id);
        Ok(())
    }

    fn focus_top_task(&self, _display_id: i32) -> R<()> {
        self.svc.enforce_permission("android.permission.MANAGE_ACTIVITY_TASKS", "focusTopTask()")?;
        // the top-most visible task of the z-order
        let top = self.svc.with_core(|c| c.task_z_order().into_iter().rev().find(|t| c.task_is_visible(*t)));
        if let Some(t) = top {
            self.svc.set_focused_task(t);
        }
        Ok(())
    }

    fn remove_task(&self, task_id: i32) -> R<bool> {
        self.svc.enforce_permission("android.permission.REMOVE_TASKS", "removeTask()")?;
        Ok(self.svc.remove_task(task_id))
    }

    fn remove_all_visible_recent_tasks(&self) -> R<()> {
        self.svc.enforce_permission("android.permission.REMOVE_TASKS", "removeAllVisibleRecentTasks()")?;
        self.svc.remove_all_visible_recent_tasks();
        Ok(())
    }

    fn start_activity_from_game_session(&self, _c: &SpIBinder, _p: &str, _f: &str, _pid: i32, _uid: i32, _i: &WireIntent, _t: i32, _u: i32) -> R<i32> {
        Err(Status::unsupported("IActivityTaskManager.startActivityFromGameSession"))
    }

    fn unhandled_back(&self) -> R<()> {
        // `ActivityTaskManagerService.unhandledBack`: back on the top activity (the shell sends it)
        self.svc.back_on_focused();
        Ok(())
    }

    fn is_task_move_allowed_on_display(&self, _display_id: i32) -> R<bool> {
        Ok(true)
    }

    fn is_activity_start_allowed_on_display(&self, _d: i32, _i: &WireIntent, _rt: &str, _u: i32) -> R<bool> {
        Ok(true)
    }

    fn preload_recents_activity(&self, _intent: &WireIntent) -> R<()> {
        Ok(())
    }

    fn get_front_activity_screen_compat_mode(&self) -> R<i32> {
        Ok(-3) // ActivityManager.COMPAT_MODE_UNKNOWN
    }

    fn set_front_activity_screen_compat_mode(&self, _mode: i32) -> R<()> {
        Ok(())
    }

    fn set_task_is_perceptible(&self, _task_id: i32, _p: bool) -> R<bool> {
        Ok(false)
    }

    fn is_top_activity_immersive(&self) -> R<bool> {
        Ok(false)
    }

    fn can_be_universal_resizeable(&self, _info: &rbabi_app::ApplicationInfo) -> R<bool> {
        Ok(false)
    }

    fn get_task_bounds(&self, task_id: i32) -> R<Rect> {
        Ok(self.svc.task_bounds(task_id))
    }

    fn update_lock_task_packages(&self, _u: i32, _p: &[String]) -> R<()> {
        Ok(())
    }
    fn is_in_lock_task_mode(&self) -> R<bool> {
        Ok(false)
    }
    fn get_lock_task_mode_state(&self) -> R<i32> {
        Ok(0) // LOCK_TASK_MODE_NONE
    }
    fn start_system_lock_task_mode(&self, _t: i32) -> R<()> {
        Ok(())
    }
    fn stop_system_lock_task_mode(&self) -> R<()> {
        Ok(())
    }
    fn update_lock_task_features(&self, _u: i32, _f: i32) -> R<()> {
        Ok(())
    }

    fn get_app_tasks(&self, calling_package: &str) -> R<Vec<SpIBinder>> {
        Ok(self.svc.app_tasks(calling_package, rbbinder::calling_uid() as i32))
    }

    fn get_app_task_thumbnail_size(&self) -> R<Point> {
        Ok(Point { x: 0, y: 0 })
    }

    fn release_some_activities(&self, _app: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn set_task_resizeable(&self, _task: i32, _mode: i32) -> R<()> {
        Ok(())
    }

    fn resize_task(&self, task_id: i32, bounds: &Rect, _resize_mode: i32) -> R<()> {
        self.svc.enforce_permission("android.permission.MANAGE_ACTIVITY_TASKS", "resizeTask()")?;
        self.svc.resize_task(task_id, *bounds);
        Ok(())
    }

    fn move_root_task_to_display(&self, _t: i32, _d: i32) -> R<()> {
        Ok(())
    }
    fn move_root_task_to_display_on_top_or_bottom(&self, _t: i32, _d: i32, _top: bool) -> R<()> {
        Ok(())
    }
    fn move_task_to_root_task(&self, _t: i32, _r: i32, _top: bool) -> R<()> {
        Ok(())
    }
    fn remove_root_tasks_in_windowing_modes(&self, _m: &[i32]) -> R<()> {
        Ok(())
    }
    fn remove_root_tasks_with_activity_types(&self, _t: &[i32]) -> R<()> {
        Ok(())
    }
    fn set_lock_screen_shown(&self, _k: bool, _a: bool) -> R<()> {
        Ok(())
    }
    fn get_assist_context_extras(&self, _t: i32) -> R<Bundle> {
        Ok(Bundle::new())
    }
    fn request_assist_context_extras(&self, _t: i32, _r: &SpIBinder, _e: &Bundle, _a: &SpIBinder, _f: bool, _n: bool) -> R<bool> {
        Ok(false)
    }
    fn request_autofill_data(&self, _r: &SpIBinder, _e: &Bundle, _a: &SpIBinder, _f: i32) -> R<bool> {
        Ok(false)
    }
    fn is_assist_data_allowed(&self) -> R<bool> {
        Ok(false)
    }
    fn request_assist_data_for_task(&self, _r: &SpIBinder, _t: i32, _p: &str, _a: &str, _f: bool) -> R<bool> {
        Ok(false)
    }
    fn keyguard_going_away(&self, _f: i32) -> R<()> {
        Ok(())
    }
    fn suppress_resize_config_changes(&self, _s: bool) -> R<()> {
        Ok(())
    }
    fn supports_local_voice_interaction(&self) -> R<bool> {
        Ok(false)
    }
    fn request_open_in_browser_education(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }

    fn get_device_configuration_info(&self) -> R<ConfigurationInfo> {
        // touchscreen finger, no keyboard, no nav, OpenGL ES 3.2
        Ok(ConfigurationInfo { req_touch_screen: 3, req_keyboard_type: 1, req_navigation: 1, req_input_features: 0, req_gl_es_version: 0x0003_0002 })
    }

    fn cancel_task_window_transition(&self, _t: i32) -> R<()> {
        Ok(())
    }

    fn get_last_resumed_activity_user_id(&self) -> R<i32> {
        Ok(0)
    }

    fn update_configuration(&self, values: &WireConfig) -> R<bool> {
        self.svc.enforce_permission("android.permission.CHANGE_CONFIGURATION", "updateConfiguration()")?;
        self.svc.update_configuration(values);
        Ok(true)
    }

    fn always_show_unsupported_compile_sdk_warning(&self, _a: &WireComponent) -> R<()> {
        Ok(())
    }
    fn set_vr_thread(&self, _t: i32) -> R<()> {
        Ok(())
    }
    fn set_persistent_vr_thread(&self, _t: i32) -> R<()> {
        Ok(())
    }
    fn stop_app_switches(&self) -> R<()> {
        Ok(())
    }
    fn resume_app_switches(&self) -> R<()> {
        Ok(())
    }
    fn set_activity_controller(&self, _w: &SpIBinder, _m: bool) -> R<()> {
        Ok(())
    }
    fn set_voice_keep_awake(&self, _s: &SpIBinder, _k: bool) -> R<()> {
        Ok(())
    }
    fn get_package_screen_compat_mode(&self, _p: &str) -> R<i32> {
        Ok(-3)
    }
    fn set_package_screen_compat_mode(&self, _p: &str, _m: i32) -> R<()> {
        Ok(())
    }
    fn get_package_ask_screen_compat(&self, _p: &str) -> R<bool> {
        Ok(false)
    }
    fn set_package_ask_screen_compat(&self, _p: &str, _a: bool) -> R<()> {
        Ok(())
    }
    fn clear_launch_params_for_packages(&self, _p: &[String]) -> R<()> {
        Ok(())
    }
    fn detach_navigation_bar_from_app(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_running_remote_transition_delegate(&self, _c: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn start_predictive_back_animation(&self) -> R<bool> {
        Ok(false)
    }
    fn register_background_activity_start_callback(&self, _b: &SpIBinder) -> R<bool> {
        Ok(true)
    }
    fn unregister_background_activity_start_callback(&self, _b: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn register_screen_capture_observer(&self, _a: &SpIBinder, _o: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_screen_capture_observer(&self, _a: &SpIBinder, _o: &SpIBinder) -> R<()> {
        Ok(())
    }
}

#[allow(dead_code)]
fn _unused(_: Value, _: ActivityToken, _: TaskId, _: Caller) {}

#[cfg(test)]
mod neutral_controller_tests {
    use super::*;

    fn call(descriptor: &'static str, code: u32) -> Parcel {
        let c = NeutralController { descriptor, svc: None };
        let mut d = Parcel::new();
        d.write_interface_token(descriptor);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        c.on_transact(code, &mut d, &mut r, 0);
        r.set_data_position(0).unwrap();
        r
    }

    /// System UI's WM shell died on `DisplayAreaOrganizer.registerOrganizer`: `ParceledListSlice.getList()` on null (3308 crashes in one run).
    #[test]
    fn organizers_answer_an_empty_parceled_list_slice_not_null() {
        for d in ["android.window.ITaskOrganizerController", "android.window.IDisplayAreaOrganizerController"] {
            let mut r = call(d, 1);
            assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 1, 0), "{d}");
            assert_eq!(r.data_avail(), 0);
        }
    }
}
