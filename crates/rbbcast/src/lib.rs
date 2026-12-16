//! `rbbcast`: the functional core of Android 16 QPR2's broadcast delivery (what
//! `Context.sendBroadcast / sendOrderedBroadcast / sendStickyBroadcast / registerReceiver` end up
//! asking `system_server` for), for Rubisco's replacement of `system_server`.
//!
//! Follows the **modern per-process queue** implementation (`BroadcastQueueImpl` +
//! `BroadcastProcessQueue`, the only one in Android 16), not the legacy two-queue dispatcher.
//! See `docs/core/rbbcast.md` for the design, the binder methods an adapter must answer, and the
//! lists of deliberate differences and unverified points.
//!
//! Shape (docs/CORE_DESIGN.md): no binder, no threads, no clock of its own. Every input takes
//! `(&dyn Env, now_ms, ...)`, mutates the core, and returns the [`Effect`]s to perform.
//! `Env` = [`Host`] (read-only queries) + [`PackageInfoSource`] (manifest receivers).

pub mod consts;
pub mod engine;
pub mod filter;
pub mod helpers;
pub mod host;
pub mod intent;
mod query;
mod register;
mod send;
mod skip;
pub mod types;

pub use engine::{Broadcaster, Delivery, Env, Outcome, Reason, Stats};
pub use filter::{AuthorityEntry, Filter, PatternMatcher, PatternType};
pub use host::*;
pub use intent::{Bundle, ComponentName, Intent, Uri, Value};
pub use register::Registered;
pub use types::*;
