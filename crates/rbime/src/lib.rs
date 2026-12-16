//! `rbime`: the functional core of Android 16 QPR2's `InputMethodManagerService` for Rubisco.
//!
//! The on-screen keyboard is not an Android IME APK: it is the Rubisco shell's own keyboard, reached
//! through effects ([`ImeEffect`]). Apps keep using the real `InputMethodManager`; the shell keyboard
//! commits text, composition and deletions straight into the focused editor through the app's
//! `IRemoteInputConnection` ([`Effect::CallInputConnection`]) and the IME inset is real
//! ([`Effect::SetImeInsets`]).
//!
//! Shape (see `docs/CORE_DESIGN.md`): no binder, no threads, no clock of its own. Every call mutates
//! the [`ImeService`] and appends [`Effect`]s to an outbox ([`ImeService::take_effects`]); the few
//! synchronous questions go through [`ImeEnv`]. See `docs/core/rbime.md`.

// The Java reference is deeply nested `if`s; the port keeps that shape so it stays diffable.
#![allow(clippy::collapsible_if, clippy::collapsible_match, clippy::too_many_arguments)]

mod computer;
mod effects;
mod env;
mod ic;
mod ime_ops;
mod methods;
mod service;
mod types;

#[cfg(test)]
mod tests;

pub use computer::{ComputeContext, ImeTargetWindowState, ImeVisibilityPolicy, ImeVisibilityResult, ImeVisibilityStateComputer};
pub use effects::{Effect, ImeEffect};
pub use env::ImeEnv;
pub use ic::*;
pub use methods::{CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED, INVALID_SUBTYPE_HASHCODE};
pub use service::{is_soft_input_mode_state_visible_allowed, ImeConfig, ImeError, ImeService, StartInputArgs};
pub use types::*;
