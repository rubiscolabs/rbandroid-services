//! `rbsvc-autofill`: the binder face of the autofill framework (`autofill`, `IAutoFillManager`) and the credential manager
//! (`credential`, `ICredentialManager`) on top of the `rbautofill` core. See `docs/core/autofill.md`.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod assist;
pub mod remoteviews;
pub mod slice;
pub mod handles;
pub mod fill;
pub mod client;
pub mod service_proxy;
pub mod traits;
pub mod svc;
pub use svc::{AutofillSvc, Hooks};
pub mod manager;
pub mod credential;
