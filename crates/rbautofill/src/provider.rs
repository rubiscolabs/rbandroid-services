//! The Rubisco provider model: what a Linux-side password manager (Secret Service, a CLI agent, an app registered on
//! `com.rubisco.Autofill`) tells us, and what we ask of it. The D-Bus wire is in `rbshell`; the contract is
//! `docs/core/autofill.md` section 7.

use crate::classify::CredQuery;
use crate::model::*;

/// One credential a provider offers for a query. Carries no secret: `handle` is short-lived and opaque to us.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub provider: String,
    pub handle: String,
    pub label: String,
    pub username: Option<String>,
    pub has_password: bool,
    pub has_otp: bool,
    /// Where it was saved for (domain or `android:<package>`), for display.
    pub origin: Option<String>,
}

/// What `Fill(handle)` returns once the provider authenticated the user (its own UI: master password, biometrics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Secrets {
    pub username: Option<Secret>,
    pub password: Option<Secret>,
    pub otp: Option<Secret>,
}

impl Secrets {
    /// The value for a field kind (`None`: nothing to put there).
    pub fn for_kind(&self, k: FieldKind) -> Option<Value> {
        let s = match k {
            FieldKind::Username | FieldKind::Email => self.username.as_ref(),
            FieldKind::Password | FieldKind::NewPassword => self.password.as_ref(),
            FieldKind::Otp => self.otp.as_ref(),
            FieldKind::Other => None,
        }?;
        Some(Value::Text(s.clone()))
    }
}

/// A credential the user is asked to keep (`Save(candidate)`).
#[derive(Clone, Debug, PartialEq)]
pub struct SaveCandidate {
    pub label: String,
    pub username: Option<Secret>,
    pub password: Option<Secret>,
    pub package: String,
    pub web_domain: Option<String>,
}

/// One registered provider (`Register(provider_id, name, icon)` or a built-in one).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub available: bool,
    pub builtin: bool,
}

/// What can go wrong asking a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// The user said no (or closed the provider's own unlock UI).
    Cancelled,
    NotFound,
    Locked,
    Unavailable(String),
}

/// The Rubisco provider side as the core drives it (implemented by `rbshell`'s D-Bus registry; a fake in tests).
/// Every call may block for a user interaction: the adapter runs them off the core's thread.
pub trait CredentialProviders: Send + Sync {
    fn providers(&self) -> Vec<ProviderInfo>;
    /// Fan-out over the registered providers; answers are merged, a failing provider contributes nothing.
    fn query(&self, q: &CredQuery) -> Vec<Candidate>;
    fn fill(&self, provider: &str, handle: &str) -> Result<Secrets, ProviderError>;
    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError>;
}

/// `Settings.Secure.AUTOFILL_SERVICE` value of the Rubisco provider (no such component exists in any APK).
pub const RUBISCO_SERVICE: &str = "com.rubisco.autofill/com.rubisco.autofill.Provider";
