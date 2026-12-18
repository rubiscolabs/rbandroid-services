//! `rbsvc-task`: the binder face of `rbtask` (the core of Android's `ActivityTaskManager`).
//!
//! Registers the service **`activity_task`** (`android.app.IActivityTaskManager`) and serves the per-system
//! `android.app.IActivityClientController` it hands out. The core (`rbtask`) knows nothing of binder; this
//! crate:
//!
//! * decodes the calls (parcels via `rbabi-*`, generated stubs from `rbifaces` where they fit) and turns them
//!   into core inputs ([`atm`], [`acc`]);
//! * performs the core's effects: client lifecycle effects become `ClientTransaction`s (`rbabi-lifecycle`) sent
//!   through `IApplicationThread.scheduleTransaction`; process starts, window-manager and shell effects go through
//!   the traits of [`hosts`] ([`service`]);
//! * keeps what the wire needs and the core does not model (original `Intent`s, wire `ActivityInfo`s, token
//!   binders, saved state bundles) in side tables ([`convert`]).
//!
//! Entry points: [`TaskService::new`], [`install`] (registers `activity_task` with the servicemanager),
//! [`TaskService::process_attached`] / [`TaskService::process_died`] for the activity-manager adapter, and the shell
//! inputs (`set_task_visible`, `set_focused_task`, ...). Spec: `docs/svc/task.md`.

pub mod acc;
pub mod atm;
pub mod binders;
pub mod convert;
pub mod directory;
pub mod fakes;
pub mod hosts;
mod ops;
mod pip;
pub mod service;
pub mod wire;

pub use acc::AccBinder;
pub use atm::{AtmBinder, IntentSenderResolver};
pub use directory::{ProcessDirectory, ProcessRecord};
pub use hosts::*;
pub use service::{ActivityResult, StartArgs, TaskService, TaskServiceConfig};

use rbbinder::{Parcel, SpIBinder, Status};

/// The name the service is registered under (`Context.ACTIVITY_TASK_SERVICE`).
pub const SERVICE_NAME: &str = "activity_task";

/// Registers `activity_task` with the servicemanager reachable through `context_manager` (like
/// `rbserver::sm::add_service`: `IServiceManager.addService(name, binder, allowIsolated=false, dumpPriority=DUMP_FLAG_PRIORITY_DEFAULT)`).
pub fn install(context_manager: &SpIBinder, svc: &TaskService) -> Result<(), Status> {
    const DESCRIPTOR: &str = "android.os.IServiceManager";
    const ADD_SERVICE: u32 = 5;
    const DUMP_FLAG_PRIORITY_DEFAULT: i32 = 8;
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    d.write_str16(SERVICE_NAME);
    d.write_strong_binder(Some(&svc.atm_binder()));
    d.write_bool(false);
    d.write_i32(DUMP_FLAG_PRIORITY_DEFAULT);
    let mut r = context_manager.transact(ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}
