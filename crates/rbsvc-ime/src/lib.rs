//! `rbsvc-ime`: the binder face of the input method manager.
//!
//! The functional core is `rbime` (`ImeService`: calls in, [`rbime::Effect`]s out). This crate exposes it as the
//! real Android 16 service `input_method` (`com.android.internal.view.IInputMethodManager`), with the per-client
//! `IInputMethodClient` calls, the per-session `IInputMethodSession` stubs, and the `IRemoteInputConnection`
//! calls into the focused app's editor, and connects the on-screen keyboard (the Rubisco shell's own) through
//! a small binder protocol ([`shell_bridge`]). See `docs/svc/ime.md`.
//!
//! ```text
//!  app (InputMethodManager)  --IInputMethodManager-->  ManagerBinder --\
//!  app (IInputMethodSession) -------------------------> SessionBinder ---+--> ImeSvc --> rbime::ImeService
//!  shell keyboard ------------IImeShell---------------> ShellBridge ----/       |
//!                                                                              v effects, after the lock
//!     app <-IInputMethodClient / IRemoteInputConnection-   exec.rs   -> ShellKeyboard / WmBridge / app binders
//! ```

// the bit-exact parcelable code follows the Java field order, which makes some signatures long
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod exec;
pub mod future;
pub mod ic_wire;
pub mod ids;
pub mod install;
pub mod manager;
pub mod parcelables;
pub mod rbwm_glue;
pub mod session;
pub mod shell_bridge;
pub mod svc;
pub mod traits;
pub mod wire;

pub use ids::{DefaultWindowTokens, IdTable};
pub use install::{install, Installed};
pub use manager::{ManagerBinder, ManagerImpl};
pub use shell_bridge::{ShellBridge, ShellCallbackProxy, ShellCallbackStub, ShellMsg};
pub use svc::{Hooks, ImeSvc};
pub use traits::*;
