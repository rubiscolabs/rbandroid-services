//! `rbshell_api::biometrics::BiometricHost` over D-Bus: `com.rubisco.Biometrics` (the system bus; `rbbio/DESIGN.md` section 3) for the
//! sensors and the authentication, `com.rubisco.Shell.Prompt.RequestBiometric` for the dialog.
//!
//! Android user 0 is the Linux user the shell runs as (`user`); other Android users have no biometrics here.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbshell_api::biometrics::*;

use crate::dbus::{Bus, MatchRule, Message, Value};
use crate::prompt::PromptBridge;

pub const NAME: &str = "com.rubisco.Biometrics";
pub const PATH: &str = "/com/rubisco/Biometrics";
pub const IFACE: &str = "com.rubisco.Biometrics";

type Waiter = (u64, Arc<dyn BioEvents>, Arc<dyn Fn() + Send + Sync>);

/// Running authentications, and answers that arrived before their `Authenticate` call returned (the daemon works on its own thread).
#[derive(Default)]
pub struct Shared {
    waiters: Vec<Waiter>,
    early: Vec<(u64, BioDone)>,
}

type Waiters = Arc<Mutex<Shared>>;

fn done_of(result: &str, token: Vec<u8>, modality: BioModality) -> BioDone {
    if result == "match" {
        BioDone::Success { token, modality }
    } else if result == "cancelled" {
        BioDone::Cancelled
    } else {
        BioDone::Error { code: android_error_of(result).unwrap_or(1) }
    }
}

pub struct DbusBiometrics {
    /// The system bus (rbbiod's).
    system: Bus,
    prompt: Arc<PromptBridge>,
    /// The Linux user Android user 0 is.
    user: String,
    waiters: Waiters,
    /// Prompt id of the running authentication (one at a time, like Android).
    current_prompt: Arc<AtomicU64>,
}

fn call(bus: &Bus, member: &str, body: Vec<Value>) -> Option<Message> {
    bus.call(Message::method_call(NAME, PATH, IFACE, member).with_body(body), Some(Duration::from_secs(5))).ok()
}

pub fn strength_of(s: &str) -> Option<BioStrength> {
    match s {
        "convenience" => Some(BioStrength::Convenience),
        "weak" => Some(BioStrength::Weak),
        "strong" => Some(BioStrength::Strong),
        _ => None,
    }
}

pub fn modality_of(s: &str) -> Option<BioModality> {
    match s {
        "fingerprint" => Some(BioModality::Fingerprint),
        "face" => Some(BioModality::Face),
        _ => None,
    }
}

/// The service's `CanAuthenticate` words as the seam's availability.
pub fn availability_of(code: &str) -> BioAvailability {
    match code {
        "ok" => BioAvailability::Ok,
        "no-hardware" | "strength-too-low" | "purpose-forbidden" => BioAvailability::NoHardware,
        "none-enrolled" => BioAvailability::NoneEnrolled,
        "locked-out" => BioAvailability::LockedOut { permanent: false },
        "passcode-required-lockout" => BioAvailability::LockedOut { permanent: true },
        "passcode-required-since-boot" | "passcode-required-timeout" => BioAvailability::PasscodeRequired,
        _ => BioAvailability::Unavailable,
    }
}

/// The Android `BiometricConstants` error of an `AuthDone` result that is not a match.
pub fn android_error_of(result: &str) -> Option<i32> {
    Some(match result {
        "no-hardware" | "strength-too-low" => 12,
        "none-enrolled" => 11,
        "locked-out" | "passcode-required-since-boot" | "passcode-required-timeout" => 7,
        "passcode-required-lockout" => 9,
        "error" => 1,
        "purpose-forbidden" => 1,
        _ => return None,
    })
}

struct Cancel(Arc<dyn Fn() + Send + Sync>);
impl BioCancel for Cancel {
    fn cancel(&self) {
        (self.0)()
    }
}

impl DbusBiometrics {
    /// `system` is a connection to the system bus; the signals are subscribed once.
    pub fn start(system: Bus, prompt: Arc<PromptBridge>, user: &str) -> Arc<DbusBiometrics> {
        let waiters: Waiters = Arc::new(Mutex::new(Shared::default()));
        let w = waiters.clone();
        system.subscribe(MatchRule::signal(IFACE, "AuthDone").path(PATH), move |m| {
            // (t op, s result, s detail, s sensor, s modality, ay token)
            let b = &m.body;
            let (Some(op), Some(result)) = (b.first().and_then(|v| v.as_u64()), b.get(1).and_then(|v| v.as_str())) else { return };
            let token = b.get(5).and_then(|v| v.as_bytes()).unwrap_or_default();
            let modality = b.get(4).and_then(|v| v.as_str()).and_then(modality_of).unwrap_or(BioModality::Fingerprint);
            let done = done_of(result, token, modality);
            let entry = {
                let mut g = w.lock().unwrap();
                match g.waiters.iter().position(|(o, _, _)| *o == op) {
                    Some(p) => Some(g.waiters.remove(p)),
                    None => {
                        if g.early.len() >= 16 {
                            g.early.remove(0);
                        }
                        g.early.push((op, done.clone()));
                        None
                    }
                }
            };
            let Some((_, events, close)) = entry else { return };
            events.done(done);
            close();
        });
        let w = waiters.clone();
        system.subscribe(MatchRule::signal(IFACE, "AuthProgress").path(PATH), move |m| {
            let b = &m.body;
            let (Some(op), Some(kind)) = (b.first().and_then(|v| v.as_u64()), b.get(1).and_then(|v| v.as_str())) else { return };
            let events = w.lock().unwrap().waiters.iter().find(|(o, _, _)| *o == op).map(|(_, e, _)| e.clone());
            if let Some(e) = events {
                match kind {
                    "hint" => e.hint(b.get(2).and_then(|v| v.as_str()).unwrap_or("")),
                    "no-match" => e.mismatch(),
                    _ => {}
                }
            }
        });
        Arc::new(DbusBiometrics { system, prompt, user: user.to_string(), waiters, current_prompt: Arc::new(AtomicU64::new(0)) })
    }

    fn user_of(&self, user_id: i32) -> Option<&str> {
        (user_id == 0).then_some(self.user.as_str())
    }
}

fn strength_word(s: BioStrength) -> &'static str {
    match s {
        BioStrength::Convenience => "convenience",
        BioStrength::Weak => "weak",
        BioStrength::Strong => "strong",
    }
}

impl BiometricHost for DbusBiometrics {
    fn sensors(&self) -> Vec<BioSensor> {
        let Some(r) = call(&self.system, "GetSensors", vec![]) else { return vec![] };
        r.body.first().and_then(|v| v.as_array()).map(|a| {
            a.iter()
                .filter_map(|s| {
                    let f = s.as_struct()?;
                    Some(BioSensor { id: f.first()?.as_str()?.into(), modality: modality_of(f.get(1)?.as_str()?)?, strength: strength_of(f.get(2)?.as_str()?)?, name: f.get(4)?.as_str()?.into() })
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn availability(&self, user_id: i32, required: BioStrength) -> BioAvailability {
        let Some(user) = self.user_of(user_id) else { return BioAvailability::NoHardware };
        let Some(r) = call(&self.system, "CanAuthenticate", vec![Value::s(user), Value::s(strength_word(required)), Value::s("android-prompt"), Value::strings(Vec::<String>::new())]) else {
            return BioAvailability::Unavailable;
        };
        r.body.first().and_then(|v| v.as_str()).map(availability_of).unwrap_or(BioAvailability::Unavailable)
    }

    fn enrollments(&self, user_id: i32) -> Vec<BioEnrollment> {
        let Some(user) = self.user_of(user_id) else { return vec![] };
        let Some(r) = call(&self.system, "ListEnrollments", vec![Value::s(user)]) else { return vec![] };
        r.body.first().and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|e| { let f = e.as_struct()?; Some(BioEnrollment { sensor: f.first()?.as_str()?.into(), id: f.get(1)?.as_str()?.into(), label: f.get(2)?.as_str()?.into() }) }).collect()).unwrap_or_default()
    }

    fn authenticate(&self, req: BioRequest, events: Arc<dyn BioEvents>) -> Box<dyn BioCancel> {
        let Some(user) = self.user_of(req.user_id) else {
            events.done(BioDone::Error { code: 12 });
            return Box::new(Cancel(Arc::new(|| {})));
        };
        let opts = Value::empty_dict_sv();
        let reply = call(&self.system, "Authenticate", vec![Value::s(user), Value::strings(Vec::<String>::new()), Value::s(strength_word(req.required)), Value::s(req.purpose), Value::x(req.challenge), opts]);
        let Some(op) = reply.and_then(|r| r.body.first().and_then(|v| v.as_u64())) else {
            events.done(BioDone::Error { code: 1 });
            return Box::new(Cancel(Arc::new(|| {})));
        };
        // (the daemon answers on its own thread: an `AuthDone` that beat this registration waits in `early`)
        let prompt_id = self.current_prompt.clone();
        let prompt = self.prompt.clone();
        let close: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let id = prompt_id.swap(0, Ordering::SeqCst);
            if id != 0 {
                prompt.close_biometric(id);
            }
        });
        let early = {
            let mut g = self.waiters.lock().unwrap();
            match g.early.iter().position(|(o, _)| *o == op) {
                Some(p) => Some(g.early.remove(p).1),
                None => {
                    g.waiters.push((op, events.clone(), close.clone()));
                    None
                }
            }
        };
        if let Some(done) = early {
            events.done(done);
            close();
        }
        let bus = self.system.clone();
        Box::new(Cancel(Arc::new(move || {
            let _ = bus.call(Message::method_call(NAME, PATH, IFACE, "Cancel").with_body(vec![Value::t(op)]), Some(Duration::from_secs(2)));
        })))
    }

    fn show_prompt(&self, text: BioPromptText, on_exit: Box<dyn Fn(BioPromptExit) + Send + Sync>) -> Box<dyn BioCancel> {
        let id = self.prompt.request_biometric(text, Arc::from(on_exit));
        self.current_prompt.store(id, Ordering::SeqCst);
        let prompt = self.prompt.clone();
        Box::new(Cancel(Arc::new(move || prompt.close_biometric(id))))
    }

    fn prompt_state(&self, state: &str, message: &str) {
        let id = self.current_prompt.load(Ordering::SeqCst);
        if id != 0 {
            self.prompt.update_biometric(id, state, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_services_words_become_the_seams_and_androids() {
        assert_eq!(availability_of("ok"), BioAvailability::Ok);
        assert_eq!(availability_of("locked-out"), BioAvailability::LockedOut { permanent: false });
        assert_eq!(availability_of("passcode-required-lockout"), BioAvailability::LockedOut { permanent: true });
        assert_eq!(availability_of("passcode-required-since-boot"), BioAvailability::PasscodeRequired);
        assert_eq!(availability_of("strength-too-low"), BioAvailability::NoHardware, "a Class 1 face is no BiometricPrompt sensor");
        assert_eq!(availability_of("???"), BioAvailability::Unavailable);
        assert_eq!(android_error_of("locked-out"), Some(7));
        assert_eq!(android_error_of("passcode-required-lockout"), Some(9));
        assert_eq!(android_error_of("cancelled"), None);
        assert_eq!(strength_of("convenience"), Some(BioStrength::Convenience));
    }
}
