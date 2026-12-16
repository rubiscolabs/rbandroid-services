//! `rbmisc`: functional cores of the "small" Android system services real apps touch constantly.
//! See `docs/core/rbmisc.md` and `docs/CORE_DESIGN.md`.
pub mod alarm;
pub mod battery;
pub mod binder;
mod binder_data;
pub mod clipboard;
pub mod common;
pub mod idle;
pub mod job;
pub mod power;
pub mod role;
pub mod uimode;
pub mod user;
