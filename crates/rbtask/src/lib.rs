//! `rbtask`: the core of Android's `ActivityTaskManager` for Rubisco.
//!
//! What apps experience as the activity back stack, tasks, results, `onNewIntent`, launch modes and
//! the activity lifecycle, as a deterministic state machine: no binder, no threads, no clock of its
//! own. Inputs are plain method calls that mirror the binder methods the apps (`IActivityClientController`)
//! and the callers (`IActivityTaskManager`) make, plus a few shell inputs (task visibility, focus,
//! configuration) and process events. Outputs are [`Effect`]s (client transactions, process starts,
//! shell/window-manager notifications) that the adapter drains and performs.
//!
//! Every task is one window of the Rubisco shell. The shell owns visibility and focus order and tells
//! the core ([`TaskManager::set_task_visible`], [`TaskManager::set_focused_task`]); every visible
//! task's top activity is resumed (multi-resume), exactly one is the top resumed activity.
//!
//! See `docs/core/rbtask.md` for the effect list and the exact binder methods the adapter answers.

mod effects;
mod lifecycle;
mod manager;
mod model;
mod pip;
mod pipmode;
mod process;
mod recents;
mod starter;
mod tasks;
mod types;

pub use effects::*;
pub use lifecycle::{compute_task_affinity, FinishResult};
pub use manager::{ActivityResultEvent, TaskManager, TaskManagerConfig};
pub use model::timeouts;
pub use pip::*;
pub use types::*;
