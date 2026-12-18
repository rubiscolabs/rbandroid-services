//! `rbbio-vendor-bridge --serve SOCKET`: rbbio's vendor protocol (newline-delimited JSON, one connection per operation, closing it cancels;
//! spec in `rubisco-os/rbbio/crates/rbbio-vendor/src/lib.rs`) on one side, `IFingerprint` on the other.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{Event, Fingerprint, Hat, Session, SessionCallback};

/// Where an enrollment's `HardwareAuthToken` comes from. The vendor HAL's trusted app checks its MAC against the key it shares with
/// Trusty's Gatekeeper, so only a Gatekeeper-issued token enrolls on a real phone (rbbio DESIGN.md 6).
pub trait HatSource: Send + Sync {
    /// `rbbiod` reports a passcode PAM accepted (and the previous one when it changed). Sources that need it keep it for the enrollment window.
    fn passcode(&self, _user: &str, _passcode: &[u8], _old: Option<&[u8]>) -> Result<(), String> {
        Ok(())
    }

    /// A fresh token for `user` (the passcode was just verified by the caller). `challenge` is the HAL's `generateChallenge` result.
    fn hat_for_enroll(&self, user: &str, challenge: i64) -> Result<Hat, String>;
}

/// No token source: `enroll` fails with a clear reason (the production state until the Gatekeeper client exists).
pub struct NoHat;

impl HatSource for NoHat {
    fn hat_for_enroll(&self, _user: &str, _challenge: i64) -> Result<Hat, String> {
        Err("no Gatekeeper token source is wired (rbbio DESIGN.md 6)".into())
    }
}

/// An all-zero token with an empty MAC: only a fake HAL accepts it.
pub struct ZeroHat;

impl HatSource for ZeroHat {
    fn hat_for_enroll(&self, _user: &str, challenge: i64) -> Result<Hat, String> {
        Ok(Hat { challenge, mac: vec![0; 32], ..Default::default() })
    }
}

pub struct Bridge {
    pub hal: Fingerprint,
    pub hat: Arc<dyn HatSource>,
    /// Android user id passed to `createSession` (0: the owner).
    pub android_user: i32,
}

fn acquired_word(info: i32) -> &'static str {
    match info {
        2 => "partial",
        3 => "insufficient",
        4 => "dirty-sensor",
        5 => "too-slow",
        6 => "too-fast",
        9 => "too-dark",
        10 => "too-bright",
        11 => "immobile",
        12 => "retrying-capture",
        13 => "lift-too-soon",
        _ => "",
    }
}

fn error_word(e: i32) -> &'static str {
    match e {
        1 => "hw-unavailable",
        2 => "unable-to-process",
        3 => "timeout",
        4 => "no-space",
        5 => "canceled",
        6 => "unable-to-remove",
        8 => "bad-calibration",
        9 => "power-press",
        _ => "unknown",
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn send(s: &mut UnixStream, v: Value) -> bool {
    writeln!(s, "{v}").is_ok()
}

/// The client closed the connection (or sent `cancel`).
fn client_gone(s: &UnixStream) -> bool {
    let mut b = [0u8; 1];
    let n = unsafe { libc_recv(s.as_raw_fd(), b.as_mut_ptr() as *mut _, 1, 0x2 /* MSG_PEEK */ | 0x40 /* MSG_DONTWAIT */) };
    n == 0
}

unsafe extern "C" {
    #[link_name = "recv"]
    fn libc_recv(fd: i32, buf: *mut std::ffi::c_void, len: usize, flags: i32) -> isize;
}

impl Bridge {
    pub fn new(hal: Fingerprint, hat: Arc<dyn HatSource>) -> Bridge {
        Bridge { hal, hat, android_user: 0 }
    }

    fn session(&self, sensor: &str) -> Result<(Session, Receiver<Event>), String> {
        let id: i32 = sensor.parse().map_err(|_| format!("bad sensor id `{sensor}`"))?;
        let (tx, rx) = channel();
        let cb = SessionCallback::binder(tx);
        let session = self.hal.create_session(id, self.android_user, &cb).map_err(|e| format!("createSession: {e:?}"))?;
        Ok((session, rx))
    }

    fn sensors(&self) -> Value {
        match self.hal.get_sensor_props() {
            Ok(v) => json!({"sensors": v.iter().map(|p| json!({
                "id": p.sensor_id.to_string(), "modality": "fingerprint", "strength": p.strength_word(),
                "name": p.components.first().cloned().unwrap_or_else(|| "vendor fingerprint sensor".into()), "max": p.max_enrollments})).collect::<Vec<_>>()}),
            Err(e) => json!({"sensors": [], "error": format!("{e:?}")}),
        }
    }

    fn wait_for(&self, rx: &Receiver<Event>, what: impl Fn(&Event) -> bool) -> Result<Event, String> {
        loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(e) if what(&e) => return Ok(e),
                Ok(Event::Error(code, _)) => return Err(error_word(code).to_string()),
                Ok(_) => {}
                Err(_) => return Err("timeout".into()),
            }
        }
    }

    /// Serves one connection (one operation).
    pub fn handle(&self, mut s: UnixStream) {
        let mut line = String::new();
        if BufReader::new(match s.try_clone() {
            Ok(c) => c,
            Err(_) => return,
        })
        .read_line(&mut line)
        .is_err()
        {
            return;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else { return };
        let user = req["user"].as_str().unwrap_or("").to_string();
        let sensor = req["sensor"].as_str().unwrap_or("").to_string();
        match req["op"].as_str() {
            Some("sensors") => {
                send(&mut s, self.sensors());
            }
            Some("list") => {
                let r = self.session(&sensor).and_then(|(sess, rx)| {
                    sess.enumerate_enrollments().map_err(|e| format!("{e:?}"))?;
                    let ev = self.wait_for(&rx, |e| matches!(e, Event::EnrollmentsEnumerated(_)));
                    let _ = sess.close();
                    ev
                });
                match r {
                    Ok(Event::EnrollmentsEnumerated(ids)) => send(&mut s, json!({"enrollments": ids.iter().map(|i| json!({"id": i.to_string(), "label": i.to_string()})).collect::<Vec<_>>()})),
                    Ok(_) => false,
                    Err(e) => send(&mut s, json!({"enrollments": [], "error": e})),
                };
            }
            Some("remove") => {
                let id: i32 = req["id"].as_str().and_then(|v| v.parse().ok()).unwrap_or(-1);
                let r = self.session(&sensor).and_then(|(sess, rx)| {
                    sess.remove_enrollments(&[id]).map_err(|e| format!("{e:?}"))?;
                    let ev = self.wait_for(&rx, |e| matches!(e, Event::EnrollmentsRemoved(_)));
                    let _ = sess.close();
                    ev
                });
                match r {
                    Ok(Event::EnrollmentsRemoved(ids)) if ids.contains(&id) => send(&mut s, json!({"done": "ok"})),
                    Ok(_) => send(&mut s, json!({"done": "error", "why": "no such enrollment"})),
                    Err(e) => send(&mut s, json!({"done": "error", "why": e})),
                };
            }
            Some("passcode") => {
                let hex = |k: &str| req[k].as_str().and_then(unhex);
                match hex("passcode_hex") {
                    Some(p) => match self.hat.passcode(&user, &p, hex("old_hex").as_deref()) {
                        Ok(()) => send(&mut s, json!({"done": "ok"})),
                        Err(e) => send(&mut s, json!({"done": "error", "why": e})),
                    },
                    None => send(&mut s, json!({"done": "error", "why": "passcode_hex missing or not hex"})),
                };
            }
            Some("enroll") => self.enroll(s, &sensor, &user),
            Some("authenticate") => self.authenticate(s, &sensor),
            _ => {
                send(&mut s, json!({"done": "error", "why": "unknown op"}));
            }
        }
    }

    fn enroll(&self, mut s: UnixStream, sensor: &str, user: &str) {
        let (sess, rx) = match self.session(sensor) {
            Ok(v) => v,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": e}));
                return;
            }
        };
        // the HAL's challenge, then a token for it
        let challenge = match sess.generate_challenge().map_err(|e| format!("{e:?}")).and_then(|_| self.wait_for(&rx, |e| matches!(e, Event::ChallengeGenerated(_)))) {
            Ok(Event::ChallengeGenerated(c)) => c,
            Ok(_) => 0,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": e}));
                let _ = sess.close();
                return;
            }
        };
        let hat = match self.hat.hat_for_enroll(user, challenge) {
            Ok(h) => h,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": format!("no auth token: {e}")}));
                let _ = sess.revoke_challenge(challenge);
                let _ = sess.close();
                return;
            }
        };
        let cancel = match sess.enroll(&hat) {
            Ok(c) => c,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": format!("{e:?}")}));
                let _ = sess.close();
                return;
            }
        };
        let mut last_id = None;
        loop {
            if client_gone(&s) {
                let _ = cancel.cancel();
                break;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::EnrollmentProgress { id, remaining }) => {
                    last_id = Some(id);
                    send(&mut s, json!({"ev": "progress", "remaining": remaining}));
                    if remaining == 0 {
                        send(&mut s, json!({"done": "ok", "id": id.to_string()}));
                        break;
                    }
                }
                Ok(Event::Acquired(info, _)) => {
                    let w = acquired_word(info);
                    if !w.is_empty() {
                        send(&mut s, json!({"ev": "hint", "text": w}));
                    }
                }
                Ok(Event::Error(code, _)) => {
                    let d = match code {
                        4 => json!({"done": "full"}),
                        5 => json!({"done": "cancelled"}),
                        c => json!({"done": "error", "why": error_word(c)}),
                    };
                    send(&mut s, d);
                    break;
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = (last_id, sess.revoke_challenge(challenge), sess.close());
    }

    fn authenticate(&self, mut s: UnixStream, sensor: &str) {
        let (sess, rx) = match self.session(sensor) {
            Ok(v) => v,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": e}));
                return;
            }
        };
        let cancel = match sess.authenticate(0) {
            Ok(c) => c,
            Err(e) => {
                send(&mut s, json!({"done": "error", "why": format!("{e:?}")}));
                let _ = sess.close();
                return;
            }
        };
        loop {
            if client_gone(&s) {
                let _ = cancel.cancel();
                break;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::AuthenticationSucceeded { id, .. }) => {
                    send(&mut s, json!({"done": "match", "id": id.to_string()}));
                    break;
                }
                Ok(Event::AuthenticationFailed) => {
                    send(&mut s, json!({"done": "no-match"}));
                    break;
                }
                Ok(Event::Acquired(info, _)) => {
                    let w = acquired_word(info);
                    if !w.is_empty() {
                        send(&mut s, json!({"ev": "hint", "text": w}));
                    }
                }
                Ok(Event::LockoutTimed(_)) | Ok(Event::LockoutPermanent) => {
                    send(&mut s, json!({"done": "error", "why": "hal-lockout"}));
                    break;
                }
                Ok(Event::Error(code, _)) => {
                    send(&mut s, if code == 5 { json!({"done": "cancelled"}) } else { json!({"done": "error", "why": error_word(code)}) });
                    break;
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = sess.close();
    }
}

/// Listens on `path` and serves each connection on its own thread. Never returns.
pub fn serve(bridge: Arc<Bridge>, path: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    for c in l.incoming().flatten() {
        let b = bridge.clone();
        std::thread::spawn(move || b.handle(c));
    }
    Ok(())
}
