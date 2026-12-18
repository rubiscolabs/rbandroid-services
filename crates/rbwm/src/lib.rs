//! `rbwm`: the functional core of Android's `WindowManagerService` and `DisplayManagerService`
//! as apps see them, for Rubisco. See `docs/core/rbwm.md` and `docs/CORE_DESIGN.md`.
//!
//! No binder, no threads, no clock, no global state: every call mutates a
//! [`WindowManager`] and appends [`Effect`]s which the adapter applies through a [`Host`].

pub mod attrs;
pub mod config;
pub mod consts;
pub mod display;
pub mod error;
pub mod geom;
pub mod host;
pub mod ids;
pub mod insets;
pub mod layout;
pub mod seq;
pub mod shell_insets;
pub mod wm;

pub use attrs::{CallerInfo, InsetsFrameProvider, LayoutParams};
pub use config::{Config, MergedConfig, WindowConfig};
pub use display::{DisplayInfo, DisplayManager, DisplaySpec, VirtualDisplayConfig};
pub use error::WmError;
pub use geom::{Insets, Point, Rect};
pub use host::{Effect, Host, LayerParent, RecordingHost};
pub use ids::*;
pub use insets::{InsetsControl, InsetsSource, InsetsState};
pub use shell_insets::{ShellInsetsSpec, ResolvedInsets};
pub use wm::*;

#[cfg(test)]
mod unit_tests;
