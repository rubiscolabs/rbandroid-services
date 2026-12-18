//! Everything the core asks the outside world to do or tells other subsystems.
//!
//! The manager appends [`Effect`]s to an internal queue while it processes one public call;
//! the caller drains them with `ProcessManager::take_effects()` and executes them in order.
//! Order is meaningful (e.g. `BindApplication` precedes the `ScheduleCreateService` of the same
//! attach). The queue design (rather than `&mut dyn Host`) is deliberate: one call can fan out
//! into dozens of effects across subsystems and tests want to assert on the whole sequence.

use crate::types::*;

/// Why a process is being started (`HostingRecord.HOSTING_TYPE_*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostingType {
    Activity,
    Service,
    BroadcastReceiver,
    ContentProvider,
    Backup,
    Instrumentation,
    /// `HOSTING_TYPE_RESTART`: persistent process restart.
    Restart,
    /// `HOSTING_TYPE_SYSTEM`.
    System,
    /// `HOSTING_TYPE_ADDED_APPLICATION`.
    AddedApplication,
    /// `HOSTING_TYPE_LINK_FAIL`: death-link of the app thread failed during attach.
    LinkFail,
    Other(String),
}

/// `HostingRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostingRecord {
    pub kind: HostingType,
    /// Component (or action) the process was started for.
    pub name: String,
    /// `getDefiningPackageName` (external services run in the caller's process but are defined elsewhere).
    pub defining_package: Option<String>,
    pub defining_uid: Option<Uid>,
    pub uses_app_zygote: bool,
    pub uses_webview_zygote: bool,
    /// `HostingRecord.isTopApp()`.
    pub is_top_app: bool,
}

impl HostingRecord {
    pub fn new(kind: HostingType, name: &str) -> Self {
        Self {
            kind,
            name: name.to_string(),
            defining_package: None,
            defining_uid: None,
            uses_app_zygote: false,
            uses_webview_zygote: false,
            is_top_app: false,
        }
    }
    pub fn top_activity(name: &str) -> Self {
        Self { is_top_app: true, ..Self::new(HostingType::Activity, name) }
    }
}

/// Which zygote forks the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZygoteKind {
    /// Primary/secondary zygote (`Process.start`).
    Regular,
    /// The per-app zygote of the package (`AppZygote.startProcess`), for isolated services with
    /// `FLAG_USE_APP_ZYGOTE`.
    AppZygote,
    /// WebView zygote (`startWebView`).
    Webview,
}

/// Everything `rbabi-app`'s zygote protocol needs for one fork
/// (`Process.start` -> `ZygoteProcess.startViaZygote` arguments of Android 16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStartRequest {
    /// The record this start belongs to.
    pub proc: ProcId,
    /// `ProcessRecord.getStartSeq()`: `--startSeq`, echoed back in `attachApplication` and `--zygote-args seq=N`.
    pub start_seq: u64,
    /// `android.app.ActivityThread`.
    pub entry_point: String,
    pub process_name: String,
    /// `--setuid` (for isolated processes the allocated isolated uid).
    pub uid: Uid,
    /// `--setgid` (== uid).
    pub gid: Uid,
    /// `--setgroups`.
    pub gids: Vec<i32>,
    /// `--runtime-flags` (`ZYGOTE_*`).
    pub runtime_flags: i32,
    /// `--mount-external-*` (`MOUNT_EXTERNAL_*`).
    pub mount_external: i32,
    pub target_sdk_version: i32,
    /// `--seinfo`.
    pub se_info: String,
    /// `--abi` requested ABI.
    pub abi: String,
    /// `--instruction-set`.
    pub instruction_set: Option<String>,
    pub app_data_dir: String,
    /// `--invoke-with` wrapper (debuggable apps with `wrap.sh`); never set by the core (needs the filesystem), left for the adapter.
    pub invoke_with: Option<String>,
    pub package_name: String,
    /// `ProcessRecord.info.uid`: the app the process belongs to. For an isolated process (`uid` is the allocated
    /// 99000.. one) this is the owner `PackageManagerInternal.addIsolatedUid(uid, ownerUid)` is told about.
    pub owner_uid: Uid,
    /// `zygotePolicyFlags` (`Process.ZYGOTE_POLICY_FLAG_*`).
    pub zygote_policy_flags: i32,
    /// `--is-top-app`.
    pub is_top_app: bool,
    /// `--disabled-compat-changes` (filled by the adapter from PlatformCompat; empty in the core).
    pub disabled_compat_changes: Vec<i64>,
    /// Packages whose data dirs are bind-mounted into the app's mount namespace
    /// (`pkgDataInfoMap` keys): the packages sharing the uid, or the package itself.
    pub data_isolation_packages: Vec<String>,
    /// Extra zygote args, `["seq=<startSeq>"]` (`PROC_START_SEQ_IDENT`).
    pub zygote_args: Vec<String>,
    pub zygote: ZygoteKind,
    pub isolated: bool,
    pub hosting: HostingRecord,
    pub start_uptime: Millis,
}

/// Instrumentation attached to a process (`ActiveInstrumentation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentationInfo {
    pub class: ComponentName,
    /// `mTargetInfo`: the app under test (bindApplication's `appInfo`).
    pub target: AppInfo,
    /// Opaque handle to the argument `Bundle`.
    pub arguments_handle: u64,
    pub watcher: Option<BinderHandle>,
    pub ui_automation: Option<BinderHandle>,
    pub is_sdk_in_sandbox: bool,
}

/// Arguments of `IApplicationThread.bindApplication`
/// (core/java/android/app/IApplicationThread.aidl, Android 16 QPR2). Parcelables that the
/// core does not interpret are `*_handle` fields the adapter resolves; `configuration`,
/// `compatInfo`, `services`, `coreSettings`, `buildSerial`, `autofillOptions`,
/// `contentCaptureOptions`, `serializedSystemFontMap` and `applicationSharedMemoryFd` are
/// stateless inputs the adapter fills in itself (see docs/core/rbproc.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindApplicationArgs {
    pub proc: ProcId,
    pub thread: ThreadHandle,
    pub pid: Pid,
    /// `packageName` parameter: the *process name*.
    pub process_name: String,
    /// `info`: the application (instrumentation target when instrumented).
    pub app_info: AppInfo,
    pub sdk_sandbox_client_app_volume_uuid: Option<String>,
    pub sdk_sandbox_client_app_package: Option<String>,
    pub is_sdk_in_sandbox: bool,
    /// `providerList`: providers to install in this process (empty list = none).
    pub providers: Vec<ProviderInfo>,
    pub instrumentation_name: Option<ComponentName>,
    pub instrumentation_arguments_handle: Option<u64>,
    pub instrumentation_watcher: Option<BinderHandle>,
    pub instrumentation_ui_connection: Option<BinderHandle>,
    /// `debugMode` (`ApplicationThreadConstants.DEBUG_OFF = 0`).
    pub debug_mode: i32,
    pub enable_binder_tracking: bool,
    pub track_allocation: bool,
    /// `restrictedBackupMode || !normalMode`.
    pub restricted_backup_mode: bool,
    pub persistent: bool,
    pub disabled_compat_changes: Vec<i64>,
    pub loggable_compat_changes: Vec<i64>,
    pub log_change_checks_to_statsd: bool,
    /// `startRequestedElapsedTime`/`startRequestedUptime`.
    pub start_requested_elapsed_time: Millis,
    pub start_requested_uptime: Millis,
}

/// One `ServiceStartArgs` of `scheduleServiceArgs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStartArg {
    pub start_id: i32,
    /// `START_FLAG_REDELIVERY | START_FLAG_RETRY`.
    pub flags: i32,
    /// `None` for the null-intent redelivery of a sticky restart.
    pub intent: Option<IntentRef>,
    pub task_removed: bool,
}

/// What a `UidObserver` receives (`IUidObserver.onUidGone/onUidIdle/onUidActive/onUidCachedChanged/
/// onUidStateChanged`), already de-multiplexed by `change` bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidChange {
    pub uid: Uid,
    /// Union of `UID_CHANGE_*`.
    pub change: u32,
    /// `UidRecord.getSetProcState()` (`PROCESS_STATE_NONEXISTENT` for gone).
    pub proc_state: i32,
    pub proc_state_seq: u64,
    pub capability: i32,
    pub ephemeral: bool,
}

/// Why `kill_process` was invoked, for logging/`ApplicationExitInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KillRequest {
    pub proc: ProcId,
    pub pid: Pid,
    pub uid: Uid,
    pub process_name: String,
    /// `ApplicationExitInfo.REASON_*` (`EXIT_REASON_*`).
    pub reason: i32,
    pub subreason: i32,
    pub description: String,
}

/// `ProcessList.UnfreezeReason` subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnfreezeReason {
    None,
    ActivityStart,
    Finalizer,
    GetProvider,
    BindService,
    StartService,
    Broadcast,
    BinderTxns,
    UidActive,
    ProcessEnd,
    ShellCommand,
    FileLocks,
    Ping,
    OomAdj,
}

/// Why an app is declared not responding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnrKind {
    /// A service callback (`onCreate`/`onStartCommand`/`onBind`/`onDestroy`...) ran longer than the service timeout.
    ServiceExec { service: ComponentName, waited: Millis },
    /// `startForegroundService()` was not followed by `startForeground()` in time (informational:
    /// the real AMS stops the service and later crashes the app, see `Effect::ScheduleCrash`).
    ServiceStartForeground { service: ComponentName },
    /// `finishAttachApplication` did not arrive within `BIND_APPLICATION_TIMEOUT` ("failed to complete startup").
    BindApplication,
    /// A provider the process was asked to publish did not publish in time
    /// (`CONTENT_PROVIDER_PUBLISH_TIMEOUT_MSG`; the real AMS kills the process).
    ProviderPublish,
}

/// Effects of the process-management core.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    // ===== to the zygote / kernel =====
    /// Fork a new app process; answer with `process_started(start_seq, pid)` or `process_start_failed`.
    StartProcess(ProcessStartRequest),
    /// `Process.killProcessQuiet` + `killProcessGroup`. The Host kills it and later calls
    /// `process_died(pid)` (or the core does so itself if `process_died_on_kill` is set).
    KillProcess(KillRequest),
    /// lmkd `LMK_PROCPRIO`: `ProcessList.setOomAdj`.
    SetOomAdj { pid: Pid, uid: Uid, adj: i32 },
    /// `setProcessGroup`: cgroup/thread-group of the process (`group` = `SCHED_GROUP_*`).
    SetSchedGroup { pid: Pid, uid: Uid, group: i32 },
    /// Freeze the process (cgroup freezer). The Host answers failures via `freeze_failed`.
    FreezeProcess { pid: Pid, uid: Uid, proc: ProcId },
    UnfreezeProcess { pid: Pid, uid: Uid, proc: ProcId, reason: UnfreezeReason },

    // ===== to the app (`IApplicationThread`, all oneway) =====
    BindApplication(Box<BindApplicationArgs>),
    /// `runIsolatedEntryPoint` (replaces bindApplication for processes with a custom entry point).
    RunIsolatedEntryPoint { thread: ThreadHandle, entry_point: String, args: Vec<String> },
    ScheduleCreateService {
        thread: ThreadHandle,
        service: ServiceId,
        info: ServiceInfo,
        /// `app.getReportedProcState()`.
        process_state: i32,
    },
    ScheduleBindService {
        thread: ThreadHandle,
        service: ServiceId,
        binding: BindingId,
        intent: IntentRef,
        rebind: bool,
        process_state: i32,
        bind_seq: i64,
    },
    ScheduleUnbindService { thread: ThreadHandle, service: ServiceId, binding: BindingId, intent: IntentRef },
    ScheduleServiceArgs { thread: ThreadHandle, service: ServiceId, args: Vec<ServiceStartArg> },
    ScheduleStopService { thread: ThreadHandle, service: ServiceId },
    /// `scheduleInstallProvider` for a provider added to an already running process.
    ScheduleInstallProvider { thread: ThreadHandle, provider: ProviderInfo },
    /// `unstableProviderDied(IBinder provider)`.
    UnstableProviderDied { thread: ThreadHandle, provider: BinderHandle },
    ScheduleExit { thread: ThreadHandle },
    /// `scheduleCrash(msg, typeId, extras)`; `type_id` is `CRASH_TYPE_*`.
    ScheduleCrash { thread: ThreadHandle, message: String, type_id: i32, component: Option<ComponentName> },

    // ===== to a client's `IServiceConnection` =====
    /// `IServiceConnection.connected(name, service, dead)`.
    ServiceConnected { conn: ConnHandle, component: ComponentName, binder: Option<BinderHandle>, dead: bool },

    // ===== to other subsystems (rbtask / rbbcast / rbnotify / UidObservers) =====
    /// The process finished attaching (`finishAttachApplication` received): rbtask starts its
    /// pending activities (`ActivityTaskManagerInternal.attachApplication`), rbbcast delivers
    /// pending ordered broadcasts (`onApplicationAttachedLocked`). Services and providers
    /// already handled by the core.
    ProcessReady { proc: ProcId, pid: Pid, uid: Uid, process_name: String, thread: ThreadHandle },
    /// The process was attached (bindApplication sent) but is not yet "ready": rbtask may
    /// attach its `WindowProcessController` (`expediteActivityLaunchOnColdStart` is off by default).
    ProcessAttached { proc: ProcId, pid: Pid, uid: Uid, process_name: String },
    /// The start failed (zygote error, 10 s start timeout, link failure, bad process): everything
    /// waiting for the process must give up (activities finish/restart, broadcasts skip).
    ProcessStartFailed { proc: ProcId, process_name: String, uid: Uid, reason: String },
    /// Complete cleanup fan-out of a dead process (`cleanUpApplicationRecordLocked`): rbtask
    /// removes/restarts its activities (`ActivityTaskManagerInternal.onCleanUpApplicationRecord`),
    /// rbbcast drops its receivers (`onApplicationCleanupLocked`), `IProcessObserver.onProcessDied`.
    ProcessDied(ProcessDied),
    /// `IUidObserver` events (and `ActivityTaskManagerInternal.onUidProcStateChanged`).
    UidChanged(UidChange),
    /// `IProcessObserver.onForegroundActivitiesChanged`.
    ForegroundActivitiesChanged { pid: Pid, uid: Uid, foreground: bool },
    /// `IProcessObserver.onForegroundServicesChanged` (`foregroundServiceTypes` of the process).
    ForegroundServicesChanged { pid: Pid, uid: Uid, types: i32 },
    /// `ServiceRecord.postNotification`: show/update the FGS notification (rbnotify).
    PostForegroundNotification {
        service: ServiceId,
        component: ComponentName,
        package: String,
        uid: Uid,
        user: UserId,
        id: i32,
        notification: NotificationRef,
        /// `foregroundServiceType`.
        fgs_type: i32,
    },
    /// `cancelForegroundNotificationLocked`.
    CancelForegroundNotification { package: String, uid: Uid, user: UserId, id: i32 },
    /// Application Not Responding (`AnrHelper.appNotResponding`). The Host decides (dialog/kill).
    AppNotResponding { proc: ProcId, pid: Pid, uid: Uid, process_name: String, kind: AnrKind },
    /// `IApplicationThread.notifyContentProviderPublishStatus(holder, authorities, userId, published)`:
    /// a client whose `getContentProvider` returned a holder without a provider binder (the provider
    /// process was still launching) learns the outcome. `holder` is `None` when the provider died
    /// or did not publish in time (`published == false`).
    NotifyContentProviderPublishStatus {
        thread: ThreadHandle,
        holder: Option<ProviderHolder>,
        authorities: String,
        user: UserId,
        published: bool,
    },
}

/// Cleanup information for a dead process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessDied {
    pub proc: ProcId,
    pub pid: Pid,
    pub uid: Uid,
    pub process_name: String,
    pub user: UserId,
    pub persistent: bool,
    /// The record is kept and will be restarted (persistent process): rbtask must keep activity state.
    pub will_restart: bool,
    /// Death was caused by `kill_process`/lmkd/`bad process` rather than the process exiting on its own.
    pub killed_by_am: bool,
    /// The process was declared bad (crash loop): do not restart anything in it.
    pub bad: bool,
    pub had_activities: bool,
    pub was_foreground: bool,
}

/// `ContentProviderHolder` as the core produces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHolder {
    pub info: ProviderInfo,
    pub provider_id: ProviderId,
    /// The provider's `IContentProvider` binder. `None` with `local == false`: the provider is
    /// still launching, the client waits for `NotifyContentProviderPublishStatus`;
    /// `None` with `local == true` (`canRunHere`): the client instantiates the provider itself.
    pub provider: Option<BinderHandle>,
    /// `ContentProviderHolder.mLocal`.
    pub local: bool,
    /// `ContentProviderHolder.connection`: the stable/unstable ref-count connection (absent for
    /// local providers and external clients).
    pub connection: Option<ProviderConnId>,
    /// `noReleaseNeeded`.
    pub no_release_needed: bool,
    /// `noReleaseNeededIfUnstable` (`skip_ref_content_provider`): the host is persistent.
    pub no_release_needed_if_unstable: bool,
}

/// What `rbtask` / `rbbcast` / the notification service need from the core, as callbacks.
/// `dispatch` demultiplexes a drained effect list; every method has a no-op default so a
/// subsystem implements only what it cares about.
pub trait ProcessEvents {
    /// `finishAttachApplication` done: start pending activities / deliver pending broadcasts
    /// (`ActivityTaskManagerInternal.attachApplication`, `BroadcastQueue.onApplicationAttachedLocked`).
    fn on_process_ready(&mut self, _proc: ProcId, _pid: Pid, _uid: Uid, _process_name: &str, _thread: ThreadHandle) {}
    /// `attachApplication` accepted (bindApplication sent).
    fn on_process_attached(&mut self, _proc: ProcId, _pid: Pid, _uid: Uid, _process_name: &str) {}
    /// The process will never come up (activities/receivers waiting for it must give up).
    fn on_process_start_failed(&mut self, _proc: ProcId, _process_name: &str, _uid: Uid, _reason: &str) {}
    /// The process died; clean up (`cleanUpApplicationRecordLocked` fan-out).
    fn on_process_died(&mut self, _died: &ProcessDied) {}
    /// UidObserver event.
    fn on_uid_changed(&mut self, _change: &UidChange) {}
    /// `IProcessObserver.onForegroundActivitiesChanged`.
    fn on_foreground_activities_changed(&mut self, _pid: Pid, _uid: Uid, _foreground: bool) {}
    /// A foreground service notification must be shown / removed.
    fn on_foreground_notification(&mut self, _post: bool, _package: &str, _uid: Uid, _user: UserId, _id: i32, _notification: Option<NotificationRef>) {}
    /// An app is not responding.
    fn on_anr(&mut self, _proc: ProcId, _pid: Pid, _uid: Uid, _process_name: &str, _kind: &AnrKind) {}
}

/// Feed the notification-type effects of `effects` to `l`; returns the effects it did not handle
/// (those addressed to the zygote, lmkd, the freezer and the apps).
pub fn dispatch_events<'a>(effects: &'a [Effect], l: &mut dyn ProcessEvents) -> Vec<&'a Effect> {
    let mut rest = Vec::new();
    for e in effects {
        match e {
            Effect::ProcessReady { proc, pid, uid, process_name, thread } => {
                l.on_process_ready(*proc, *pid, *uid, process_name, *thread)
            }
            Effect::ProcessAttached { proc, pid, uid, process_name } => {
                l.on_process_attached(*proc, *pid, *uid, process_name)
            }
            Effect::ProcessStartFailed { proc, process_name, uid, reason } => {
                l.on_process_start_failed(*proc, process_name, *uid, reason)
            }
            Effect::ProcessDied(d) => l.on_process_died(d),
            Effect::UidChanged(c) => l.on_uid_changed(c),
            Effect::ForegroundActivitiesChanged { pid, uid, foreground } => {
                l.on_foreground_activities_changed(*pid, *uid, *foreground)
            }
            Effect::PostForegroundNotification { package, uid, user, id, notification, .. } => {
                l.on_foreground_notification(true, package, *uid, *user, *id, Some(*notification))
            }
            Effect::CancelForegroundNotification { package, uid, user, id } => {
                l.on_foreground_notification(false, package, *uid, *user, *id, None)
            }
            Effect::AppNotResponding { proc, pid, uid, process_name, kind } => {
                l.on_anr(*proc, *pid, *uid, process_name, kind)
            }
            other => rest.push(other),
        }
    }
    rest
}
