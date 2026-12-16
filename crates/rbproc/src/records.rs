//! `ServiceRecord`, `IntentBindRecord`, `AppBindRecord`, `ConnectionRecord`,
//! `ContentProviderRecord`, `ContentProviderConnection`.

use std::collections::{BTreeMap, BTreeSet};

use crate::types::*;

/// `ServiceRecord.StartItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartItem {
    pub id: i32,
    pub intent: Option<IntentRef>,
    pub task_removed: bool,
    pub calling_uid: Uid,
    pub delivery_count: i32,
    pub done_executing_count: i32,
    pub delivered_time: Millis,
}

/// `ServiceRecord.MAX_DELIVERY_COUNT`.
pub const MAX_DELIVERY_COUNT: i32 = 3;
/// `ServiceRecord.MAX_DONE_EXECUTING_COUNT`.
pub const MAX_DONE_EXECUTING_COUNT: i32 = 6;

/// `ServiceRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRecord {
    pub id: ServiceId,
    pub name: ComponentName,
    pub info: ServiceInfo,
    pub user_id: UserId,
    pub process_name: String,
    /// Intent used to resolve the service (`ServiceRecord.intent`).
    pub intent: IntentRef,
    /// The process hosting the service (`app`).
    pub app: Option<ProcId>,
    /// `isolationHostProc`: the process created for an isolated service while it is starting.
    pub isolation_host_proc: Option<ProcId>,
    /// `mStartRequested` (set by `startService`, cleared by `stopService`/`stopSelf`).
    pub start_requested: bool,
    pub delayed_stop: bool,
    /// `stopIfKilled`.
    pub stop_if_killed: bool,
    /// `callStart`: deliver a null-intent start after a sticky restart.
    pub call_start: bool,
    pub fg_required: bool,
    pub fg_waiting: bool,
    pub is_foreground: bool,
    pub foreground_id: i32,
    pub foreground_notification: Option<NotificationRef>,
    pub foreground_service_type: i32,
    pub fgs_allow_start: FgsAllowReason,
    pub start_foreground_count: u32,
    pub created_from_fg: bool,
    pub create_time: Millis,
    pub last_activity: Millis,
    pub restart_time: Millis,
    pub restart_delay: Millis,
    pub next_restart_time: Millis,
    pub restart_count: u32,
    pub total_restart_count: u32,
    pub crash_count: i32,
    pub pending_starts: Vec<StartItem>,
    pub delivered_starts: Vec<StartItem>,
    pub last_start_id: i32,
    pub start_command_result: i32,
    /// Intent bindings, keyed by `Intent.FilterComparison` key.
    pub bindings: BTreeMap<String, BindingId>,
    /// Connections grouped by the client's `IServiceConnection` binder.
    pub connections: BTreeMap<ConnHandle, Vec<ConnId>>,
    pub execute_nesting: i32,
    pub execute_fg: bool,
    pub executing_start: Millis,
    pub destroying: bool,
    pub destroy_time: Millis,
    pub keep_warming: bool,
    /// Short-FGS: time `startForeground(SHORT_SERVICE)` was called.
    pub short_fgs_start: Option<Millis>,
    /// The start/bind intent carried `Intent.FLAG_FROM_BACKGROUND` (a bad process is not retried).
    pub from_background_hint: bool,
}

impl ServiceRecord {
    pub fn is_short_fgs(&self) -> bool {
        self.is_foreground
            && self.foreground_service_type == crate::consts::FOREGROUND_SERVICE_TYPE_SHORT_SERVICE
    }
    /// `canStopIfKilled`.
    pub fn can_stop_if_killed(&self, is_start_canceled: bool) -> bool {
        if self.is_short_fgs() {
            return true;
        }
        self.start_requested
            && (self.stop_if_killed || is_start_canceled)
            && self.pending_starts.is_empty()
    }
    pub fn next_start_id(&mut self) -> i32 {
        self.last_start_id += 1;
        if self.last_start_id < 1 {
            self.last_start_id = 1;
        }
        self.last_start_id
    }
    pub fn reset_restart_counter(&mut self) {
        self.restart_count = 0;
        self.restart_delay = 0;
        self.restart_time = 0;
    }
}

/// `IntentBindRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentBindRecord {
    pub id: BindingId,
    pub service: ServiceId,
    pub intent: IntentRef,
    /// `apps`: one `AppBindRecord` per client process.
    pub apps: BTreeMap<ProcId, AppBindRecord>,
    pub binder: Option<BinderHandle>,
    pub requested: bool,
    pub received: bool,
    pub has_bound: bool,
    pub do_rebind: bool,
}

/// `AppBindRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppBindRecord {
    pub client: ProcId,
    pub connections: BTreeSet<ConnId>,
}

/// `ConnectionRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionRecord {
    pub id: ConnId,
    pub binding: BindingId,
    pub service: ServiceId,
    pub client: ProcId,
    pub conn: ConnHandle,
    pub flags: u64,
    pub client_uid: Uid,
    pub client_process_name: String,
    pub client_package: String,
    pub service_dead: bool,
    /// The client binds with an activity token that is currently visible
    /// (`BIND_ADJUST_WITH_ACTIVITY`).
    pub activity_visible: bool,
}

impl ConnectionRecord {
    pub fn has_flag(&self, f: u64) -> bool {
        self.flags & f != 0
    }
    pub fn not_has_flag(&self, f: u64) -> bool {
        self.flags & f == 0
    }
}

/// `ContentProviderRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRecord {
    pub id: ProviderId,
    pub info: ProviderInfo,
    /// `ContentProviderRecord.uid` (the provider's app uid for the user).
    pub uid: Uid,
    pub user_id: UserId,
    /// `proc`: the process that published the provider.
    pub proc: Option<ProcId>,
    /// `launchingApp`: process being started/asked to publish it.
    pub launching_app: Option<ProcId>,
    /// `provider`: the published `IContentProvider` binder.
    pub provider: Option<BinderHandle>,
    pub connections: Vec<ProviderConnId>,
    /// `externalProcessTokenToHandle`: external clients and their counts (token -> count).
    pub external_handles: BTreeMap<ExternalToken, u32>,
    pub restart_count: u32,
    pub single_user: bool,
}

/// `ContentProviderRecord.MAX_RETRY_COUNT`.
pub const PROVIDER_MAX_RETRY_COUNT: u32 = 3;

impl ProviderRecord {
    pub fn has_external_process_handles(&self) -> bool {
        !self.external_handles.is_empty()
    }
    /// `hasConnectionOrHandle`.
    pub fn has_connection_or_handle(&self) -> bool {
        !self.connections.is_empty() || !self.external_handles.is_empty()
    }
}

/// `ContentProviderConnection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConnection {
    pub id: ProviderConnId,
    pub provider: ProviderId,
    pub client: ProcId,
    pub client_package: String,
    pub stable_count: u32,
    pub unstable_count: u32,
    /// Counts of stable/unstable refs that started waiting for the provider to publish.
    pub waiting: bool,
    pub dead: bool,
}

impl ProviderConnection {
    pub fn total_ref_count(&self) -> u32 {
        self.stable_count + self.unstable_count
    }
}
