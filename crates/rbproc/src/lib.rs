//! `rbproc`: the process-management core of Android 16's `ActivityManagerService`, as a pure,
//! deterministic state machine (no binder, no threads, no clock).
//!
//! See `docs/core/rbproc.md` for the effect list and the binder methods the adapter must answer.
//!
//! ```text
//!   binder adapter ──calls──▶ ProcessManager::{start_process, attach_application, start_service, ...}(now, ..)
//!                  ◀─effects── ProcessManager::take_effects()   (StartProcess, BindApplication, SetOomAdj, ...)
//!   Host event loop ─ next_deadline() / tick(now) ─▶ timeouts (start, ANR, restart, freeze, idle)
//! ```

pub mod config;
pub mod consts;
pub mod effects;
pub mod lifecycle;
pub mod manager;
pub mod oom;
pub mod process;
pub mod providers;
pub mod records;
pub mod services;
pub mod traits;
pub mod types;

pub use config::Config;
pub use consts::*;
pub use effects::*;
pub use lifecycle::{
    compute_gids_for_process, instruction_set_for_abi, AttachOutcome, CrashOutcome, StartOutcome, StartRefusal,
    StartRequest,
};
pub use manager::{BadProcessInfo, ProcessManager, RunningAppProcess};
pub use process::{ActivityState, ProcessRecord, ReceiverState, UidRecord};
pub use providers::{GetProviderOutcome, GetProviderRequest, PublishedProvider};
pub use records::*;
pub use services::{BindOutcome, BindServiceRequest, StartServiceOutcome, StartServiceRequest};
pub use traits::{PackageInfoSource, PermissionSource};
pub use types::*;

#[cfg(test)]
mod tests;
