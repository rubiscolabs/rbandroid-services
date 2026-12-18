//! The client side of `android.hardware.gatekeeper.IGatekeeper` (Google's Trusty Gatekeeper, `android.hardware.gatekeeper-service.trusty`) and the
//! `HatSource` built on it: the `HardwareAuthToken` the fingerprint HAL needs to enroll is minted by Gatekeeper from the user's passcode.
//!
//! Trust boundary (rbbio DESIGN.md 6): the Rubisco passcode and its PAM check stay authoritative; Gatekeeper only keeps a password handle (here:
//! `STATE/<user>.handle`, 0600) to mint tokens. The passcode reaches this process once, as `{"op":"passcode","user","passcode_hex"}` from `rbbiod`
//! right after PAM accepted it, is kept in memory for 5 minutes (the enrollment window) and is erased when used or expired. If Gatekeeper is down, the
//! handle is lost or the passcode is absent, `hat_for_enroll` fails and the HAL is never asked to enroll: biometrics for new fingers are simply off.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rbbinder::status::StatusT;
use rbbinder::{Parcel, SpIBinder, Status};

use crate::serve::HatSource;
use crate::Hat;

pub const IGATEKEEPER: &str = "android.hardware.gatekeeper.IGatekeeper";
pub const SERVICE_NAME: &str = "android.hardware.gatekeeper.IGatekeeper/default";
const ENROLL: u32 = 3;
const VERIFY: u32 = 4;
pub const STATUS_OK: i32 = 0;
pub const STATUS_REENROLL: i32 = 1;

fn bad(e: StatusT) -> Status {
    Status::Transport(e)
}

#[derive(Debug, PartialEq, Eq)]
pub struct EnrollResponse {
    pub status: i32,
    pub timeout_ms: i32,
    pub secure_user_id: i64,
    pub handle: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerifyResponse {
    pub status: i32,
    pub timeout_ms: i32,
    pub hat: Option<Hat>,
}

pub struct Gatekeeper {
    pub binder: SpIBinder,
}

impl Gatekeeper {
    pub fn new(binder: SpIBinder) -> Gatekeeper {
        Gatekeeper { binder }
    }

    fn call(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(IGATEKEEPER);
        build(&mut d);
        let mut r = self.binder.transact(code, &d, 0).map_err(bad)?;
        Status::read_header(&mut r)?;
        Ok(r)
    }

    /// `enroll(uid, currentPasswordHandle, currentPassword, desiredPassword)`; pass empty current handle and password for a first enrollment.
    pub fn enroll(&self, uid: i32, current_handle: &[u8], current_password: &[u8], desired_password: &[u8]) -> Result<EnrollResponse, Status> {
        let mut r = self.call(ENROLL, |d| {
            d.write_i32(uid);
            d.write_byte_array(Some(current_handle));
            d.write_byte_array(Some(current_password));
            d.write_byte_array(Some(desired_password));
        })?;
        let end = r.read_parcelable_end().map_err(bad)?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))?;
        let status = r.read_i32().map_err(bad)?;
        let timeout_ms = r.read_i32().map_err(bad)?;
        let secure_user_id = r.read_i64().map_err(bad)?;
        let handle = r.read_byte_array().map_err(bad)?.unwrap_or_default();
        r.skip_to(end).map_err(bad)?;
        Ok(EnrollResponse { status, timeout_ms, secure_user_id, handle })
    }

    /// `verify(uid, challenge, enrolledPasswordHandle, providedPassword)`: on success the response carries the token.
    pub fn verify(&self, uid: i32, challenge: i64, handle: &[u8], password: &[u8]) -> Result<VerifyResponse, Status> {
        let mut r = self.call(VERIFY, |d| {
            d.write_i32(uid);
            d.write_i64(challenge);
            d.write_byte_array(Some(handle));
            d.write_byte_array(Some(password));
        })?;
        let end = r.read_parcelable_end().map_err(bad)?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))?;
        let status = r.read_i32().map_err(bad)?;
        let timeout_ms = r.read_i32().map_err(bad)?;
        let hat = Hat::read(&mut r).map_err(bad)?;
        r.skip_to(end).map_err(bad)?;
        Ok(VerifyResponse { status, timeout_ms, hat })
    }
}

/// The passcode window: kept in memory, erased on use or after `WINDOW`.
const WINDOW: Duration = Duration::from_secs(300);

pub struct GatekeeperHat {
    gk: Gatekeeper,
    state_dir: PathBuf,
    /// Android user id given to Gatekeeper (0: the owner; there is one Rubisco user).
    uid: i32,
    passcode: Mutex<Option<(Vec<u8>, Instant)>>,
}

impl GatekeeperHat {
    pub fn new(gk: Gatekeeper, state_dir: PathBuf) -> GatekeeperHat {
        GatekeeperHat { gk, state_dir, uid: 0, passcode: Mutex::new(None) }
    }

    fn handle_path(&self, user: &str) -> PathBuf {
        // user names come from the daemon after it resolved them; keep the file name tame anyway
        let safe: String = user.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        self.state_dir.join(format!("{safe}.handle"))
    }

    fn write_handle(&self, user: &str, h: &[u8]) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&self.state_dir)?;
        let p = self.handle_path(user);
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, h)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, &p)
    }

    /// `rbbiod` reports a passcode PAM has just accepted. Enrolls it in Gatekeeper when there is no handle (or Gatekeeper asks for a re-enrollment, or
    /// the passcode changed: `old` is then the previous one).
    pub fn accept_passcode(&self, user: &str, passcode: &[u8], old: Option<&[u8]>) -> Result<(), String> {
        let existing = std::fs::read(self.handle_path(user)).ok();
        let mut need_enroll = existing.is_none();
        if let Some(h) = &existing {
            match self.gk.verify(self.uid, 0, h, passcode) {
                Ok(v) if v.status == STATUS_OK => {}
                Ok(v) if v.status == STATUS_REENROLL => need_enroll = true,
                // not this passcode: it changed (or Gatekeeper is throttling): enroll the new one over the old if we know the old
                Ok(_) if old.is_some() => need_enroll = true,
                Ok(v) => return Err(format!("gatekeeper refused the passcode (status {}, timeout {} ms)", v.status, v.timeout_ms)),
                Err(e) => return Err(format!("gatekeeper unreachable: {e:?}")),
            }
        }
        if need_enroll {
            let (cur_h, cur_p): (&[u8], &[u8]) = match (&existing, old) {
                (Some(h), Some(o)) => (h.as_slice(), o),
                _ => (&[], &[]),
            };
            let r = self.gk.enroll(self.uid, cur_h, cur_p, passcode).map_err(|e| format!("gatekeeper enroll: {e:?}"))?;
            if r.status != STATUS_OK || r.handle.is_empty() {
                return Err(format!("gatekeeper enroll refused (status {}, timeout {} ms)", r.status, r.timeout_ms));
            }
            self.write_handle(user, &r.handle).map_err(|e| format!("cannot keep the gatekeeper handle: {e}"))?;
        }
        *self.passcode.lock().unwrap() = Some((passcode.to_vec(), Instant::now()));
        Ok(())
    }
}

impl HatSource for GatekeeperHat {
    fn passcode(&self, user: &str, passcode: &[u8], old: Option<&[u8]>) -> Result<(), String> {
        self.accept_passcode(user, passcode, old)
    }

    fn hat_for_enroll(&self, user: &str, challenge: i64) -> Result<Hat, String> {
        let pass = match self.passcode.lock().unwrap().take() {
            Some((p, t)) if t.elapsed() < WINDOW => p,
            Some(_) => return Err("the passcode window (5 minutes) has passed".into()),
            None => return Err("no passcode was given for this enrollment".into()),
        };
        let handle = std::fs::read(self.handle_path(user)).map_err(|_| "no gatekeeper handle for this user".to_string())?;
        let r = self.gk.verify(self.uid, challenge, &handle, &pass).map_err(|e| format!("gatekeeper unreachable: {e:?}"))?;
        match (r.status, r.hat) {
            (STATUS_OK, Some(h)) | (STATUS_REENROLL, Some(h)) if !h.mac.is_empty() => Ok(h),
            (s, _) => Err(format!("gatekeeper gave no token (status {s}, timeout {} ms)", r.timeout_ms)),
        }
    }
}
