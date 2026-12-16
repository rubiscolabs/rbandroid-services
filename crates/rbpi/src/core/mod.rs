//! The functional cores: no binder, no threads, no clock of their own, no I/O. Inputs are method calls with plain
//! types (the wire value types of `rbabi-intent` are used as values: `Intent`, `Uri`, `Bundle`, `ClipData`), outputs are
//! return values and effect lists the adapter executes in order.

pub mod consts;
pub mod creator;
pub mod fillin;
pub mod pi;
pub mod uri;

pub use consts::*;
pub use pi::PendingIntentController;
pub use uri::UriGrants;
