//! The biometrics seam: what `rbserver`'s `auth` / `fingerprint` / `face` faces need from the Rubisco biometrics service
//! (`com.rubisco.Biometrics`, `rubisco-os/rbbio`), and the prompt UI the shell shows meanwhile (`Prompt.RequestBiometric`).
//!
//! Android never touches a sensor: it asks THIS seam, which `rbshell::biometrics` implements over the system D-Bus. The default,
//! [`NoBiometrics`], answers "no hardware" (what the faces did before this existed).

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BioModality {
    Fingerprint,
    Face,
}

impl BioModality {
    /// `BiometricAuthenticator.TYPE_*`.
    pub fn android_type(self) -> i32 {
        match self {
            BioModality::Fingerprint => 2,
            BioModality::Face => 8,
        }
    }
}

/// Android's classes: `Convenience` = Class 1 (never serves `BiometricPrompt`), `Weak` = Class 2, `Strong` = Class 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BioStrength {
    Convenience,
    Weak,
    Strong,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BioSensor {
    pub id: String,
    pub modality: BioModality,
    pub strength: BioStrength,
    pub name: String,
}

/// Whether a biometric of at least some strength can be used by a user right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BioAvailability {
    Ok,
    NoHardware,
    NoneEnrolled,
    /// Locked out for a while (`BIOMETRIC_LOCKOUT_TIMED`), or until the passcode (`permanent`).
    LockedOut { permanent: bool },
    /// The passcode must be entered first (since boot, or too long ago): Android's "strong auth required".
    PasscodeRequired,
    /// The service is not reachable.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BioEnrollment {
    pub sensor: String,
    pub id: String,
    pub label: String,
}

/// How an authentication ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BioDone {
    /// `token` is the service's `HardwareAuthToken`-shaped token (69 bytes), `modality` the one that matched.
    Success { token: Vec<u8>, modality: BioModality },
    /// Refused by policy / hardware: the Android `BiometricConstants` error to report.
    Error { code: i32 },
    /// Cancelled (by `cancel`, or the user dismissed the prompt).
    Cancelled,
}

/// Progress of one authentication, from the service's thread.
pub trait BioEvents: Send + Sync {
    /// A bad capture or a hint (`"dirty-sensor"`, `"move-left"`...).
    fn hint(&self, text: &str);
    /// A real mismatch (Android's `onAuthenticationFailed`).
    fn mismatch(&self);
    fn done(&self, result: BioDone);
}

pub trait BioCancel: Send + Sync {
    fn cancel(&self);
}

pub struct BioRequest {
    pub user_id: i32,
    pub required: BioStrength,
    /// A `BiometricPrompt` (not the lock screen): `"android-prompt"`.
    pub purpose: &'static str,
    pub challenge: i64,
}

/// The text of a `BiometricPrompt` dialog, as the shell shows it (`Prompt.RequestBiometric`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BioPromptText {
    pub package: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub negative_text: String,
    /// "Use passcode" is offered.
    pub credential_allowed: bool,
    /// The modalities that can answer, `"fingerprint"` / `"face"`.
    pub modalities: Vec<String>,
    /// Face prompts: ask the user to confirm after a match.
    pub confirmation_required: bool,
}

/// How the user left a prompt before the biometric decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BioPromptExit {
    /// The negative button or back.
    Dismissed,
    /// "Use passcode".
    UseCredential,
}

pub trait BiometricHost: Send + Sync {
    fn sensors(&self) -> Vec<BioSensor>;
    fn availability(&self, user_id: i32, required: BioStrength) -> BioAvailability;
    fn enrollments(&self, user_id: i32) -> Vec<BioEnrollment>;
    /// Starts one authentication; `events` is called from another thread. Cancel through the handle.
    fn authenticate(&self, req: BioRequest, events: Arc<dyn BioEvents>) -> Box<dyn BioCancel>;
    /// The `HardwareAuthToken` secure id / authenticator id of the sensor for `user_id` (0 = none).
    fn authenticator_id(&self, user_id: i32) -> i64 {
        let _ = user_id;
        0
    }
    /// Shows the shell's prompt; `on_exit` is called when the user leaves it. The returned handle closes it.
    fn show_prompt(&self, text: BioPromptText, on_exit: Box<dyn Fn(BioPromptExit) + Send + Sync>) -> Box<dyn BioCancel>;
    /// Tells the prompt what is going on: `"waiting"`, `"hint"`, `"no-match"`, `"locked-out"`, `"success"`, `"error"`.
    fn prompt_state(&self, _state: &str, _message: &str) {}
}

/// No sensor, no prompt: every question is answered "no hardware".
pub struct NoBiometrics;

struct Nothing;
impl BioCancel for Nothing {
    fn cancel(&self) {}
}

impl BiometricHost for NoBiometrics {
    fn sensors(&self) -> Vec<BioSensor> {
        vec![]
    }
    fn availability(&self, _user_id: i32, _required: BioStrength) -> BioAvailability {
        BioAvailability::NoHardware
    }
    fn enrollments(&self, _user_id: i32) -> Vec<BioEnrollment> {
        vec![]
    }
    fn authenticate(&self, _req: BioRequest, events: Arc<dyn BioEvents>) -> Box<dyn BioCancel> {
        events.done(BioDone::Error { code: 12 });
        Box::new(Nothing)
    }
    fn show_prompt(&self, _text: BioPromptText, _on_exit: Box<dyn Fn(BioPromptExit) + Send + Sync>) -> Box<dyn BioCancel> {
        Box::new(Nothing)
    }
}
