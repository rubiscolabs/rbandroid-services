//! The client side of `android.hardware.biometrics.fingerprint` (AIDL V3, `hardware/interfaces` frozen version 3):
//! `IFingerprint`, `ISession`, `ISessionCallback`, `ICancellationSignal`, and the `HardwareAuthToken` they carry.
//!
//! Wire facts used here (stable AIDL): a parcelable is `i32 size` (counting itself) then its fields; a `byte` enum is one `i32`; the
//! transaction code of a method is `1 + its index` in the interface. `ISessionCallback` is OUR object: it must declare VINTF stability or
//! libbinder in the HAL refuses it. Source of the interface files: `.work/src/hw-interfaces/biometrics/fingerprint/aidl/aidl_api/.../3`.

pub mod fake_gatekeeper;
pub mod fake_hal;
pub mod gatekeeper;
pub mod serve;

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use rbbinder::binder::STABILITY_VINTF;
use rbbinder::status::{StatusT, OK, UNKNOWN_TRANSACTION};
use rbbinder::{Parcel, Remotable, SpIBinder, Status};

pub const IFINGERPRINT: &str = "android.hardware.biometrics.fingerprint.IFingerprint";
pub const ISESSION: &str = "android.hardware.biometrics.fingerprint.ISession";
pub const ISESSION_CALLBACK: &str = "android.hardware.biometrics.fingerprint.ISessionCallback";
pub const ICANCELLATION_SIGNAL: &str = "android.hardware.biometrics.common.ICancellationSignal";
/// The instance a vendor HAL registers: `<descriptor>/default`.
pub const SERVICE_NAME: &str = "android.hardware.biometrics.fingerprint.IFingerprint/default";

// IFingerprint
const GET_SENSOR_PROPS: u32 = 1;
const CREATE_SESSION: u32 = 2;
// ISession (index + 1)
pub const S_GENERATE_CHALLENGE: u32 = 1;
pub const S_REVOKE_CHALLENGE: u32 = 2;
pub const S_ENROLL: u32 = 3;
pub const S_AUTHENTICATE: u32 = 4;
pub const S_DETECT_INTERACTION: u32 = 5;
pub const S_ENUMERATE_ENROLLMENTS: u32 = 6;
pub const S_REMOVE_ENROLLMENTS: u32 = 7;
pub const S_GET_AUTHENTICATOR_ID: u32 = 8;
pub const S_INVALIDATE_AUTHENTICATOR_ID: u32 = 9;
pub const S_RESET_LOCKOUT: u32 = 10;
pub const S_CLOSE: u32 = 11;
pub const S_ON_POINTER_DOWN: u32 = 12;
pub const S_ON_POINTER_UP: u32 = 13;
pub const S_ON_UI_READY: u32 = 14;

fn bad(e: StatusT) -> Status {
    Status::Transport(e)
}

/// `android.hardware.keymaster.HardwareAuthToken` (the one the biometric HALs use): `authenticator_type` is the `HardwareAuthenticatorType`
/// bit (NONE 0, PASSWORD 1, FINGERPRINT 2, FACE 8), `timestamp_ms` the `Timestamp` parcelable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hat {
    pub challenge: i64,
    pub user_id: i64,
    pub authenticator_id: i64,
    pub authenticator_type: i32,
    pub timestamp_ms: i64,
    pub mac: Vec<u8>,
}

impl Hat {
    pub fn write(&self, p: &mut Parcel) {
        let start = p.begin_parcelable();
        p.write_i64(self.challenge);
        p.write_i64(self.user_id);
        p.write_i64(self.authenticator_id);
        p.write_i32(self.authenticator_type);
        let ts = p.begin_parcelable();
        p.write_i64(self.timestamp_ms);
        p.end_parcelable(ts);
        p.write_byte_array(Some(&self.mac));
        p.end_parcelable(start);
    }

    pub fn read(p: &mut Parcel) -> Result<Option<Hat>, StatusT> {
        let Some(end) = p.read_parcelable_end()? else { return Ok(None) };
        let challenge = p.read_i64()?;
        let user_id = p.read_i64()?;
        let authenticator_id = p.read_i64()?;
        let authenticator_type = p.read_i32()?;
        let ts_end = p.read_parcelable_end()?;
        let timestamp_ms = p.read_i64()?;
        if let Some(e) = ts_end {
            p.skip_to(e)?;
        }
        let mac = p.read_byte_array()?.unwrap_or_default();
        p.skip_to(end)?;
        Ok(Some(Hat { challenge, user_id, authenticator_id, authenticator_type, timestamp_ms, mac }))
    }

    /// From the 69-byte `hw_auth_token_t` form (`rbbio-core`'s token, Gatekeeper's): `0 | challenge LE | user_id LE | authenticator_id LE |
    /// type BE | timestamp BE | mac[32]`.
    pub fn from_hw_token(b: &[u8]) -> Option<Hat> {
        if b.len() != 69 || b[0] != 0 {
            return None;
        }
        let le = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        Some(Hat {
            challenge: le(1),
            user_id: le(9),
            authenticator_id: le(17),
            authenticator_type: i32::from_be_bytes(b[25..29].try_into().unwrap()),
            timestamp_ms: i64::from_be_bytes(b[29..37].try_into().unwrap()),
            mac: b[37..69].to_vec(),
        })
    }

    pub fn to_hw_token(&self) -> Option<Vec<u8>> {
        if self.mac.len() != 32 {
            return None;
        }
        let mut v = vec![0u8];
        v.extend_from_slice(&self.challenge.to_le_bytes());
        v.extend_from_slice(&self.user_id.to_le_bytes());
        v.extend_from_slice(&self.authenticator_id.to_le_bytes());
        v.extend_from_slice(&self.authenticator_type.to_be_bytes());
        v.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        v.extend_from_slice(&self.mac);
        Some(v)
    }
}

/// What `getSensorProps` says about one sensor (the parts a client needs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorProps {
    pub sensor_id: i32,
    /// `SensorStrength`: 0 convenience, 1 weak, 2 strong.
    pub strength: i32,
    pub max_enrollments: i32,
    pub components: Vec<String>,
    /// `FingerprintSensorType`: 0 unknown, 1 rear, 2 under-display ultrasonic, 3 under-display optical, 4 power button, 5 home button.
    pub sensor_type: i32,
    pub locations: usize,
    pub supports_detect_interaction: bool,
    pub hal_handles_display_touches: bool,
    pub hal_controls_illumination: bool,
}

impl SensorProps {
    pub fn strength_word(&self) -> &'static str {
        match self.strength {
            2 => "strong",
            1 => "weak",
            _ => "convenience",
        }
    }

    fn read(p: &mut Parcel) -> Result<Option<SensorProps>, StatusT> {
        let Some(end) = p.read_parcelable_end()? else { return Ok(None) };
        // CommonProps
        let cend = p.read_parcelable_end()?.ok_or(rbbinder::status::BAD_VALUE)?;
        let sensor_id = p.read_i32()?;
        let strength = p.read_i32()?;
        let max_enrollments = p.read_i32()?;
        let n = p.read_i32()?;
        let mut components = vec![];
        for _ in 0..n.max(0) {
            let ce = p.read_parcelable_end()?.ok_or(rbbinder::status::BAD_VALUE)?;
            if let Some(id) = p.read_string16()? {
                components.push(id);
            }
            p.skip_to(ce)?;
        }
        p.skip_to(cend)?;
        let sensor_type = p.read_i32()?;
        let nloc = p.read_i32()?;
        for _ in 0..nloc.max(0) {
            let le = p.read_parcelable_end()?.ok_or(rbbinder::status::BAD_VALUE)?;
            p.skip_to(le)?;
        }
        let _nav = p.read_bool()?;
        let supports_detect_interaction = p.read_bool()?;
        let hal_handles_display_touches = p.read_bool()?;
        let hal_controls_illumination = p.read_bool()?;
        p.skip_to(end)?;
        Ok(Some(SensorProps {
            sensor_id,
            strength,
            max_enrollments,
            components,
            sensor_type,
            locations: nloc.max(0) as usize,
            supports_detect_interaction,
            hal_handles_display_touches,
            hal_controls_illumination,
        }))
    }
}

/// An `IFingerprint` proxy.
pub struct Fingerprint {
    pub binder: SpIBinder,
}

fn call(b: &SpIBinder, descriptor: &str, code: u32, flags: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    build(&mut d);
    let mut r = b.transact(code, &d, flags).map_err(bad)?;
    if flags & rbbinder::FLAG_ONEWAY == 0 {
        Status::read_header(&mut r)?;
    }
    Ok(r)
}

impl Fingerprint {
    pub fn new(binder: SpIBinder) -> Fingerprint {
        Fingerprint { binder }
    }

    pub fn get_sensor_props(&self) -> Result<Vec<SensorProps>, Status> {
        let mut r = call(&self.binder, IFINGERPRINT, GET_SENSOR_PROPS, 0, |_| {})?;
        let n = r.read_i32().map_err(bad)?;
        let mut out = vec![];
        for _ in 0..n.max(0) {
            if let Some(p) = SensorProps::read(&mut r).map_err(bad)? {
                out.push(p);
            }
        }
        Ok(out)
    }

    pub fn create_session(&self, sensor_id: i32, user_id: i32, cb: &SpIBinder) -> Result<Session, Status> {
        let mut r = call(&self.binder, IFINGERPRINT, CREATE_SESSION, 0, |d| {
            d.write_i32(sensor_id);
            d.write_i32(user_id);
            d.write_strong_binder(Some(cb));
        })?;
        let b = r.read_strong_binder().map_err(bad)?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))?;
        Ok(Session { binder: b })
    }
}

/// An `ISession` proxy. Results come back through the callback.
pub struct Session {
    pub binder: SpIBinder,
}

impl Session {
    fn simple(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        call(&self.binder, ISESSION, code, 0, build)
    }

    fn cancellable(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Cancel, Status> {
        let mut r = self.simple(code, build)?;
        Ok(Cancel { binder: r.read_strong_binder().map_err(bad)? })
    }

    pub fn generate_challenge(&self) -> Result<(), Status> {
        self.simple(S_GENERATE_CHALLENGE, |_| {}).map(|_| ())
    }
    pub fn revoke_challenge(&self, challenge: i64) -> Result<(), Status> {
        self.simple(S_REVOKE_CHALLENGE, |d| d.write_i64(challenge)).map(|_| ())
    }
    pub fn enroll(&self, hat: &Hat) -> Result<Cancel, Status> {
        self.cancellable(S_ENROLL, |d| hat.write(d))
    }
    pub fn authenticate(&self, operation_id: i64) -> Result<Cancel, Status> {
        self.cancellable(S_AUTHENTICATE, |d| d.write_i64(operation_id))
    }
    pub fn enumerate_enrollments(&self) -> Result<(), Status> {
        self.simple(S_ENUMERATE_ENROLLMENTS, |_| {}).map(|_| ())
    }
    pub fn remove_enrollments(&self, ids: &[i32]) -> Result<(), Status> {
        self.simple(S_REMOVE_ENROLLMENTS, |d| d.write_i32_array(Some(ids))).map(|_| ())
    }
    pub fn get_authenticator_id(&self) -> Result<(), Status> {
        self.simple(S_GET_AUTHENTICATOR_ID, |_| {}).map(|_| ())
    }
    pub fn close(&self) -> Result<(), Status> {
        self.simple(S_CLOSE, |_| {}).map(|_| ())
    }
    pub fn on_pointer_down(&self, pointer_id: i32, x: i32, y: i32, minor: f32, major: f32) -> Result<(), Status> {
        self.simple(S_ON_POINTER_DOWN, |d| {
            d.write_i32(pointer_id);
            d.write_i32(x);
            d.write_i32(y);
            d.write_f32(minor);
            d.write_f32(major);
        })
        .map(|_| ())
    }
    pub fn on_pointer_up(&self, pointer_id: i32) -> Result<(), Status> {
        self.simple(S_ON_POINTER_UP, |d| d.write_i32(pointer_id)).map(|_| ())
    }
    pub fn on_ui_ready(&self) -> Result<(), Status> {
        self.simple(S_ON_UI_READY, |_| {}).map(|_| ())
    }
}

/// An `ICancellationSignal` proxy (`cancel` is transaction 1).
pub struct Cancel {
    pub binder: Option<SpIBinder>,
}

impl Cancel {
    pub fn cancel(&self) -> Result<(), Status> {
        match &self.binder {
            Some(b) => call(b, ICANCELLATION_SIGNAL, 1, 0, |_| {}).map(|_| ()),
            None => Ok(()),
        }
    }
}

/// What the HAL tells us through `ISessionCallback`.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    ChallengeGenerated(i64),
    ChallengeRevoked(i64),
    /// `AcquiredInfo`, vendor code.
    Acquired(i32, i32),
    /// `Error`, vendor code.
    Error(i32, i32),
    EnrollmentProgress { id: i32, remaining: i32 },
    AuthenticationSucceeded { id: i32, hat: Option<Hat> },
    AuthenticationFailed,
    LockoutTimed(i64),
    LockoutPermanent,
    LockoutCleared,
    InteractionDetected,
    EnrollmentsEnumerated(Vec<i32>),
    EnrollmentsRemoved(Vec<i32>),
    AuthenticatorIdRetrieved(i64),
    AuthenticatorIdInvalidated(i64),
    SessionClosed,
}

/// Our `ISessionCallback`: turns every call into an [`Event`] on a channel.
pub struct SessionCallback {
    tx: Mutex<Sender<Event>>,
}

impl SessionCallback {
    pub fn binder(tx: Sender<Event>) -> SpIBinder {
        SpIBinder::new_local(SessionCallback { tx: Mutex::new(tx) })
    }

    /// Parses one callback transaction (separate from the binder plumbing so it is unit-testable).
    pub fn parse(code: u32, data: &mut Parcel) -> Result<Option<Event>, StatusT> {
        Ok(Some(match code {
            1 => Event::ChallengeGenerated(data.read_i64()?),
            2 => Event::ChallengeRevoked(data.read_i64()?),
            3 => Event::Acquired(data.read_i32()?, data.read_i32()?),
            4 => Event::Error(data.read_i32()?, data.read_i32()?),
            5 => Event::EnrollmentProgress { id: data.read_i32()?, remaining: data.read_i32()? },
            6 => {
                let id = data.read_i32()?;
                Event::AuthenticationSucceeded { id, hat: Hat::read(data)? }
            }
            7 => Event::AuthenticationFailed,
            8 => Event::LockoutTimed(data.read_i64()?),
            9 => Event::LockoutPermanent,
            10 => Event::LockoutCleared,
            11 => Event::InteractionDetected,
            12 => Event::EnrollmentsEnumerated(data.read_i32_array()?.unwrap_or_default()),
            13 => Event::EnrollmentsRemoved(data.read_i32_array()?.unwrap_or_default()),
            14 => Event::AuthenticatorIdRetrieved(data.read_i64()?),
            15 => Event::AuthenticatorIdInvalidated(data.read_i64()?),
            16 => Event::SessionClosed,
            _ => return Ok(None),
        }))
    }
}

impl Remotable for SessionCallback {
    fn descriptor(&self) -> String {
        ISESSION_CALLBACK.to_string()
    }
    fn stability(&self) -> i32 {
        STABILITY_VINTF
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(ISESSION_CALLBACK) {
            return rbbinder::status::PERMISSION_DENIED;
        }
        match Self::parse(code, data) {
            Ok(Some(ev)) => {
                let _ = self.tx.lock().unwrap().send(ev);
                reply.write_no_exception();
                OK
            }
            Ok(None) => UNKNOWN_TRANSACTION,
            Err(e) => e,
        }
    }
}

/// Keeps `Arc` in the public API without exposing the channel type.
pub type Shared<T> = Arc<T>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hat_round_trips_through_a_parcel_and_the_hw_token_form() {
        let h = Hat { challenge: 7, user_id: 42, authenticator_id: 9, authenticator_type: 2, timestamp_ms: 123456, mac: (0..32).collect() };
        let mut p = Parcel::new();
        h.write(&mut p);
        p.set_data_position(0).unwrap();
        assert_eq!(Hat::read(&mut p).unwrap(), Some(h.clone()));
        let t = h.to_hw_token().unwrap();
        assert_eq!(t.len(), 69);
        assert_eq!(Hat::from_hw_token(&t), Some(h));
    }

    #[test]
    fn callbacks_parse() {
        let mut p = Parcel::new();
        p.write_i32(17);
        p.write_i32(3);
        p.set_data_position(0).unwrap();
        assert_eq!(SessionCallback::parse(5, &mut p).unwrap(), Some(Event::EnrollmentProgress { id: 17, remaining: 3 }));
        let mut p = Parcel::new();
        p.write_i32(5);
        let h = Hat { mac: vec![1; 32], ..Default::default() };
        h.write(&mut p);
        p.set_data_position(0).unwrap();
        let ev = SessionCallback::parse(6, &mut p).unwrap();
        assert_eq!(ev, Some(Event::AuthenticationSucceeded { id: 5, hat: Some(h) }));
        assert_eq!(SessionCallback::parse(99, &mut Parcel::new()).unwrap(), None);
    }
}
