//! `rbautofill`: the functional core of Android 16 QPR2's `AutofillManagerService` for Rubisco, and the model of
//! the Rubisco credential providers that sit next to it.
//!
//! Shape (`docs/CORE_DESIGN.md`): no binder, no threads, no clock of its own. Calls mutate [`AutofillCore`] and
//! append [`Effect`]s to an outbox ([`AutofillCore::take_effects`]); the binder adapter (`rbsvc-autofill`) performs
//! them in order. Things the core must not look inside (a `Bundle`, an `IntentSender`) are [`Handle`]s of the adapter.
//! See `docs/core/autofill.md`.
//!
//! * [`model`]: ids, values, the assist structure, datasets, responses, `SaveInfo`.
//! * [`classify`]: which fields are credentials; the [`CredQuery`] the Rubisco providers are asked.
//! * [`core`]: the session state machine ([`AutofillCore`]).
//! * [`provider`]: candidates, secrets, the provider registry model of the `com.rubisco.Autofill` contract.
//! * [`credman`]: the Credential Manager request state machine ([`credman::CredCore`]).

#![allow(clippy::too_many_arguments, clippy::collapsible_if)]

pub mod classify;
pub mod core;
pub mod credman;
pub mod model;
pub mod provider;

pub use crate::core::*;
pub use classify::{build_query, classify, ClassifiedField, CredQuery};
pub use model::*;
pub use provider::*;

#[cfg(test)]
mod tests;
