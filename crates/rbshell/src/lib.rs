//! The Rubisco shell bridge: rbserver's shell-facing seams (`ShellHost`, `ShellTasks`, `ShellSink`, `ShellKeyboard`,
//! `ShellPrompt`, `PermissionPrompt`, `StatusBarHost`, the privacy indicator, the input stream) over the host's session D-Bus.
//! Specification, interface tables and the contract with the shell: `docs/core/rbshell.md`.

pub mod bridge;
pub mod config;
pub mod core;
pub mod dbus;
pub mod desktop;
pub mod device;
pub mod icon;
pub mod input;
pub mod keyboard;
pub mod labels;
pub mod notify;
pub mod privacy;
pub mod proto;
pub mod prompt;
pub mod rbam;
pub mod statusbar;
pub mod util;
pub mod windows;

pub use bridge::ShellBridge;
pub use config::{ExecStyle, ShellConfig};
