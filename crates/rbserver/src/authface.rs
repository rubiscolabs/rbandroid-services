//! `auth` (`android.hardware.biometrics.IAuthService`): `AuthService` + `BiometricService` of a device that has NO biometric sensor and no
//! secure lock screen (this rig; the phone's fingerprint HAL is not wired yet).
//!
//! Wire-exact to android16-qpr2 `AuthService.AuthServiceImpl` (permission checks, `userId != callingUserId` rules) and to
//! `BiometricService` / `PreAuthInfo.getInternalStatus` / `Utils` (the status of a request with an empty sensor list), see
//! `android/src/frameworks_base/services/core/java/com/android/server/biometrics/`. What follows from "no sensors, credential not available":
//!
//! | `authenticators` requested | `canAuthenticate` |
//! |---|---|
//! | any `BIOMETRIC_*` strength (alone) | `BIOMETRIC_ERROR_NO_HARDWARE` (12) |
//! | `DEVICE_CREDENTIAL` (alone or with a biometric) | `BIOMETRIC_ERROR_NONE_ENROLLED` (11): `CREDENTIAL_NOT_ENROLLED` |
//! | `DEVICE_CREDENTIAL` with a credential set | `BIOMETRIC_SUCCESS` (a lock screen the shell would have to show) |
//! | nothing / only `IDENTITY_CHECK` | `NO_HARDWARE` / `BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE` (20) |
//!
//! `authenticate` answers on the caller's `IBiometricServiceReceiver.onError(modality, error, 0)` exactly where `handleAuthenticate` does
//! when `PreAuthInfo.getPreAuthenticateStatus` is not success (the error is asynchronous, the call returns the request id).
//!
//! `fingerprint` / `face` (the modality services behind it) are served by the neutral table faces in `appface` (no sensors).

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};

use crate::appface_data::AUTH;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "auth";
pub const DESCRIPTOR: &str = "android.hardware.biometrics.IAuthService";

const USE_BIOMETRIC: &str = "android.permission.USE_BIOMETRIC";
const USE_FINGERPRINT: &str = "android.permission.USE_FINGERPRINT";
const USE_BIOMETRIC_INTERNAL: &str = "android.permission.USE_BIOMETRIC_INTERNAL";
const SET_BIOMETRIC_DIALOG_ADVANCED: &str = "android.permission.SET_BIOMETRIC_DIALOG_ADVANCED";
const TEST_BIOMETRIC: &str = "android.permission.TEST_BIOMETRIC";

/// `BiometricManager.Authenticators`.
pub mod authenticators {
    pub const EMPTY_SET: i32 = 0;
    pub const BIOMETRIC_STRONG: i32 = 0x000F;
    pub const BIOMETRIC_WEAK: i32 = 0x00FF;
    pub const BIOMETRIC_MIN_STRENGTH: i32 = 0x7FFF;
    pub const DEVICE_CREDENTIAL: i32 = 1 << 15;
    pub const IDENTITY_CHECK: i32 = 1 << 16;
}

/// `BiometricConstants` (the internal error codes) that `BiometricManager` re-exports.
pub mod codes {
    pub const BIOMETRIC_SUCCESS: i32 = 0;
    pub const BIOMETRIC_ERROR_HW_UNAVAILABLE: i32 = 1;
    pub const BIOMETRIC_ERROR_CANCELED: i32 = 5;
    pub const BIOMETRIC_ERROR_NO_BIOMETRICS: i32 = 11;
    pub const BIOMETRIC_ERROR_HW_NOT_PRESENT: i32 = 12;
    pub const BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL: i32 = 14;
    pub const BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE: i32 = 20;
}

/// `BiometricAuthenticator.TYPE_*`.
pub const TYPE_NONE: i32 = 0;
pub const TYPE_CREDENTIAL: i32 = 1;

/// Whether the device has a secure lock screen (`ITrustManager.isDeviceSecure`, which the `trust` face answers `false`).
static CREDENTIAL_AVAILABLE: AtomicBool = AtomicBool::new(false);
/// `BiometricService.mRequestCounter`: `AtomicLong(0)::incrementAndGet`.
static REQUESTS: AtomicI64 = AtomicI64::new(0);

pub fn set_credential_available(v: bool) {
    CREDENTIAL_AVAILABLE.store(v, Ordering::Relaxed);
}

/// `Utils.isValidAuthenticatorConfig(context, authenticators)`; `Err` is the `SecurityException` the real one throws for
/// `IDENTITY_CHECK` without `SET_BIOMETRIC_DIALOG_ADVANCED` (`has_advanced`).
pub fn is_valid_authenticator_config(a: i32, has_advanced: bool) -> Result<bool, ()> {
    use authenticators::*;
    if a == 0 {
        return Ok(true);
    }
    if a & !(DEVICE_CREDENTIAL | BIOMETRIC_MIN_STRENGTH | IDENTITY_CHECK) != 0 {
        return Ok(false);
    }
    let bits = a & BIOMETRIC_MIN_STRENGTH;
    if bits == EMPTY_SET && a & DEVICE_CREDENTIAL != 0 {
        Ok(true)
    } else if bits == BIOMETRIC_STRONG || bits == BIOMETRIC_WEAK {
        Ok(true)
    } else if a & IDENTITY_CHECK != 0 {
        if has_advanced {
            Ok(true)
        } else {
            Err(())
        }
    } else {
        Ok(false)
    }
}

/// `PreAuthInfo.getInternalStatus()` for a device with no sensors: `(modality, BiometricConstants code)`.
pub fn pre_auth_status(a: i32, credential_available: bool) -> (i32, i32) {
    use authenticators::*;
    use codes::*;
    let biometric = a & BIOMETRIC_WEAK != 0;
    let credential = a & DEVICE_CREDENTIAL != 0;
    if biometric && credential {
        if credential_available {
            (TYPE_CREDENTIAL, BIOMETRIC_SUCCESS)
        } else {
            (TYPE_CREDENTIAL, BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL)
        }
    } else if biometric {
        (TYPE_NONE, BIOMETRIC_ERROR_HW_NOT_PRESENT)
    } else if credential {
        (TYPE_CREDENTIAL, if credential_available { BIOMETRIC_SUCCESS } else { BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL })
    } else if a == IDENTITY_CHECK {
        // `mOnlyMandatoryBiometricsRequested && !mIsMandatoryBiometricsAuthentication`
        (TYPE_NONE, BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE)
    } else {
        // "No authenticators requested"
        (TYPE_NONE, BIOMETRIC_ERROR_HW_NOT_PRESENT)
    }
}

/// `Utils.biometricConstantsToBiometricManager`: the public `BiometricManager.BIOMETRIC_*` result.
pub fn manager_result(code: i32) -> i32 {
    use codes::*;
    match code {
        BIOMETRIC_SUCCESS => 0,
        BIOMETRIC_ERROR_NO_BIOMETRICS | BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL => BIOMETRIC_ERROR_NO_BIOMETRICS,
        BIOMETRIC_ERROR_HW_NOT_PRESENT => BIOMETRIC_ERROR_HW_NOT_PRESENT,
        15 => 15,
        7 | 9 => 7,
        18 => BIOMETRIC_ERROR_HW_UNAVAILABLE,
        BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE => BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE,
        21 => 21,
        _ => BIOMETRIC_ERROR_HW_UNAVAILABLE,
    }
}

/// `BiometricService.canAuthenticate` (after the permission and validity checks).
pub fn can_authenticate(a: i32, credential_available: bool) -> i32 {
    manager_result(pre_auth_status(a, credential_available).1)
}

/// `PreAuthInfo.getPreAuthenticateStatus()`: some failures clear the modality.
pub fn pre_authenticate_status(a: i32, credential_available: bool) -> (i32, i32) {
    let (modality, code) = pre_auth_status(a, credential_available);
    match code {
        codes::BIOMETRIC_SUCCESS | codes::BIOMETRIC_ERROR_HW_NOT_PRESENT | codes::BIOMETRIC_ERROR_NO_BIOMETRICS | codes::BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL => (modality, code),
        _ => (TYPE_NONE, code),
    }
}

/// The part of `PromptInfo` the pre-authentication needs, from its `writeToParcel` (`PromptInfo.java`).
#[derive(Debug, PartialEq)]
pub struct PromptAuth {
    pub authenticators: i32,
    pub device_credential_allowed: bool,
}

impl PromptAuth {
    /// `None` when the prompt carries what is not skipped here (a logo bitmap, a content view).
    pub fn read(p: &mut Parcel) -> Option<PromptAuth> {
        use rbabi_app::util::read_char_sequence as cs;
        let _logo_res = p.read_i32().ok()?;
        if p.read_i32().ok()? != 0 {
            return None; // writeTypedObject(mLogoBitmap)
        }
        let _logo_description = p.read_string16().ok()?;
        let _title = cs(p).ok()?;
        let _use_default_title = p.read_i32().ok()?;
        let _subtitle = cs(p).ok()?;
        let _use_default_subtitle = p.read_i32().ok()?;
        let _description = cs(p).ok()?;
        if p.read_string16().ok()?.is_some() {
            return None; // writeParcelable(mContentView)
        }
        for _ in 0..4 {
            cs(p).ok()?; // device credential title / subtitle / description, negative button
        }
        let _confirmation_requested = p.read_i32().ok()?;
        let device_credential_allowed = p.read_i32().ok()? != 0;
        let _identity_check_active = p.read_i32().ok()?;
        let authenticators = p.read_i32().ok()?;
        Some(PromptAuth { authenticators, device_credential_allowed })
    }

    /// `Utils.combineAuthenticatorBundles`.
    pub fn combined(&self) -> i32 {
        if self.authenticators != 0 {
            self.authenticators
        } else if self.device_credential_allowed {
            authenticators::DEVICE_CREDENTIAL | authenticators::BIOMETRIC_WEAK
        } else {
            authenticators::BIOMETRIC_WEAK
        }
    }
}

fn caller() -> (i32, i32) {
    (rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

fn has(perm: &str) -> bool {
    let (uid, pid) = caller();
    crate::miscface::env().has_permission(uid, pid, perm)
}

fn denied(perm: &str, msg: &str) -> Status {
    let (uid, _) = caller();
    Status::security(format!("{msg}: Neither user {uid} nor current process has {perm}."))
}

fn enforce(perm: &str, msg: &str) -> Result<(), Status> {
    if has(perm) {
        Ok(())
    } else {
        Err(denied(perm, msg))
    }
}

/// `AuthService.checkPermission`: USE_FINGERPRINT, else USE_BIOMETRIC.
fn check_permission() -> Result<(), Status> {
    if has(USE_FINGERPRINT) {
        return Ok(());
    }
    enforce(USE_BIOMETRIC, "Must have USE_BIOMETRIC permission")
}

fn check_internal() -> Result<(), Status> {
    enforce(USE_BIOMETRIC_INTERNAL, "Must have USE_BIOMETRIC_INTERNAL permission")
}

fn check_advanced() -> Result<(), Status> {
    enforce(SET_BIOMETRIC_DIALOG_ADVANCED, "Must have SET_BIOMETRIC_DIALOG_ADVANCED permission")
}

/// `userId != callingUserId ? checkInternalPermission() : checkPermission()`.
fn check_user_or_internal(user_id: i32) -> Result<(), Status> {
    let calling_user = rbbinder::calling_uid() as i32 / 100_000;
    if user_id != calling_user {
        check_internal()
    } else {
        check_permission()
    }
}

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

fn valid_or_throw(a: i32) -> Result<(), Status> {
    match is_valid_authenticator_config(a, has(SET_BIOMETRIC_DIALOG_ADVANCED)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Status::security("Invalid authenticator configuration")),
        Err(()) => Err(denied(SET_BIOMETRIC_DIALOG_ADVANCED, "Must have SET_BIOMETRIC_DIALOG_ADVANCED permission")),
    }
}

/// `IBiometricServiceReceiver.onError(modality, error, vendorCode)` (a oneway call; code 3).
fn receiver_error(receiver: &SpIBinder, modality: i32, error: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("android.hardware.biometrics.IBiometricServiceReceiver");
    d.write_i32(modality);
    d.write_i32(error);
    d.write_i32(0);
    let _ = receiver.transact(3, &d, FLAG_ONEWAY);
}

fn handler(f: impl Fn(&mut Parcel, &mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(f)
}

/// A `void` method: the exception header (none) is written after the body succeeded.
fn void(f: impl Fn(&mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(move |d, r| {
        f(d)?;
        r.write_no_exception();
        Ok(())
    })
}

fn write_cs(r: &mut Parcel, s: Option<&str>) {
    rbabi_app::util::write_char_sequence(r, s);
}

/// The strings `AuthService` takes from the framework resources (en-US `values/strings.xml`).
fn setting_name(modality: i32) -> Option<&'static str> {
    match modality {
        TYPE_NONE => None,
        TYPE_CREDENTIAL => Some("Use screen lock"),
        _ => Some("Use biometrics"),
    }
}

fn prompt_message(modality: i32, credential_allowed: bool) -> Option<&'static str> {
    match modality {
        TYPE_NONE => None,
        TYPE_CREDENTIAL => Some("Enter your screen lock to continue"),
        _ if credential_allowed => Some("Use your biometric or screen lock to continue"),
        _ => Some("Use your biometric to continue"),
    }
}

/// The `auth` service.
pub fn build(log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in AUTH.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    f
        // createTestSession(int sensorId, ITestSessionCallback, String): TEST_BIOMETRIC, then `BiometricService.createTestSession` of a
        // sensor that does not exist
        .handle("createTestSession", handler(|d, _r| {
            enforce(TEST_BIOMETRIC, "Must have TEST_BIOMETRIC permission")?;
            let sensor = d.read_i32().map_err(pe)?;
            Err(Status::illegal_argument(format!("Unable to find sensor with id {sensor}")))
        }))
        .handle("setIdentityCheckTestStatus", void(|_d| enforce(TEST_BIOMETRIC, "Must have TEST_BIOMETRIC permission")))
        // getSensorProperties(opPackageName): TEST_BIOMETRIC; the list of `SensorPropertiesInternal` is empty
        .handle("getSensorProperties", handler(|_d, r| {
            enforce(TEST_BIOMETRIC, "Must have TEST_BIOMETRIC permission")?;
            r.write_i32(0);
            Ok(())
        }))
        .handle("getUiPackage", handler(|_d, r| {
            enforce(TEST_BIOMETRIC, "Must have TEST_BIOMETRIC permission")?;
            r.write_string16(Some("com.android.systemui")); // config_biometric_prompt_ui_package
            Ok(())
        }))
        // authenticate(IBinder token, long sessionId, int userId, IBiometricServiceReceiver, String opPackageName, in PromptInfo): long
        .handle("authenticate", handler(|d, r| {
            let token = d.read_strong_binder().map_err(pe)?;
            let _session = d.read_i64().map_err(pe)?;
            let user_id = d.read_i32().map_err(pe)?;
            let receiver = d.read_strong_binder().map_err(pe)?;
            let package = d.read_string16().map_err(pe)?;
            let marker = d.read_i32().map_err(pe)?;
            let prompt = if marker != 0 { PromptAuth::read(d) } else { None };
            // the fields of `PromptInfo` after `mAuthenticators` are not needed
            let _ = d.set_data_position(d.data_size());
            let calling_user = rbbinder::calling_uid() as i32 / 100_000;
            if user_id == calling_user {
                check_permission()?;
            } else {
                check_internal()?;
            }
            if token.is_none() || receiver.is_none() || package.is_none() || marker == 0 {
                // authenticateFastFail("Unable to authenticate, one or more null arguments", receiver)
                if let Some(rc) = &receiver {
                    receiver_error(rc, TYPE_NONE, codes::BIOMETRIC_ERROR_CANCELED);
                }
                r.write_no_exception();
                r.write_i64(-1);
                return Ok(());
            }
            let receiver = receiver.unwrap();
            // `BiometricService.authenticate`: validity, `combineAuthenticatorBundles`, then the request id
            let combined = match &prompt {
                Some(p) => p.combined(),
                None => authenticators::BIOMETRIC_WEAK,
            };
            valid_or_throw(combined)?;
            let id = REQUESTS.fetch_add(1, Ordering::Relaxed) + 1;
            // `handleAuthenticate`: no eligible sensor and no credential to show: `receiver.onError(modality, error, 0)` from the handler thread
            let (modality, error) = pre_authenticate_status(combined, CREDENTIAL_AVAILABLE.load(Ordering::Relaxed));
            if error != codes::BIOMETRIC_SUCCESS {
                std::thread::spawn(move || receiver_error(&receiver, modality, error));
            }
            r.write_no_exception();
            r.write_i64(id);
            Ok(())
        }))
        .handle("cancelAuthentication", void(|_d| check_permission()))
        // canAuthenticate(String opPackageName, int userId, int authenticators): int
        .handle("canAuthenticate", handler(|d, r| {
            let _package = d.read_string16().map_err(pe)?;
            let user_id = d.read_i32().map_err(pe)?;
            let a = d.read_i32().map_err(pe)?;
            check_user_or_internal(user_id)?;
            valid_or_throw(a)?;
            r.write_no_exception();
            r.write_i32(can_authenticate(a, CREDENTIAL_AVAILABLE.load(Ordering::Relaxed)));
            Ok(())
        }))
        // getLastAuthenticationTime(int userId, int authenticators): no secure user id (no gatekeeper enrolment): BIOMETRIC_NO_AUTHENTICATION
        .handle("getLastAuthenticationTime", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            let _a = d.read_i32().map_err(pe)?;
            check_user_or_internal(user_id)?;
            r.write_no_exception();
            r.write_i64(-1);
            Ok(())
        }))
        .handle("hasEnrolledBiometrics", handler(|_d, r| {
            check_internal()?;
            r.write_no_exception();
            r.write_bool(false);
            Ok(())
        }))
        // getEnrollmentStatusList(int userId, String): SET_BIOMETRIC_DIALOG_ADVANCED, an empty list (no fingerprint / face sensors)
        .handle("getEnrollmentStatusList", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            check_advanced()?;
            if user_id != rbbinder::calling_uid() as i32 / 100_000 {
                check_internal()?;
            }
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        .handle("registerEnabledOnKeyguardCallback", void(|_d| check_internal()))
        .handle("registerAuthenticationStateListener", void(|_d| check_internal()))
        .handle("unregisterAuthenticationStateListener", void(|_d| check_internal()))
        .handle("registerIdentityCheckStateListener", void(|_d| check_internal()))
        .handle("unregisterIdentityCheckStateListener", void(|_d| check_internal()))
        // invalidateAuthenticatorIds(int userId, int fromSensorId, IInvalidationCallback): no sensor has anything pending: onCompleted()
        .handle("invalidateAuthenticatorIds", void(|d| {
            check_internal()?;
            let _user = d.read_i32().map_err(pe)?;
            let _from = d.read_i32().map_err(pe)?;
            if let Some(cb) = d.read_strong_binder().map_err(pe)? {
                let mut p = Parcel::new();
                p.write_interface_token("android.hardware.biometrics.IInvalidationCallback");
                let _ = cb.transact(1, &p, FLAG_ONEWAY);
            }
            Ok(())
        }))
        // getAuthenticatorIds(int userId): long[]: no enrolled strong sensor
        .handle("getAuthenticatorIds", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            if user_id != rbbinder::calling_uid() as i32 / 100_000 {
                check_internal()?;
            }
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        .handle("resetLockoutTimeBound", void(|_d| check_internal()))
        .handle("resetLockout", void(|_d| check_internal()))
        // getButtonLabel / getPromptMessage(int userId, String opPackageName, int authenticators): CharSequence from the current modality
        .handle("getButtonLabel", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            let _package = d.read_string16().map_err(pe)?;
            let a = d.read_i32().map_err(pe)?;
            check_user_or_internal(user_id)?;
            valid_or_throw(a)?;
            let (modality, _) = pre_authenticate_status(a, CREDENTIAL_AVAILABLE.load(Ordering::Relaxed));
            r.write_no_exception();
            write_cs(r, setting_name(modality));
            Ok(())
        }))
        .handle("getPromptMessage", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            let _package = d.read_string16().map_err(pe)?;
            let a = d.read_i32().map_err(pe)?;
            check_user_or_internal(user_id)?;
            valid_or_throw(a)?;
            let (modality, _) = pre_authenticate_status(a, CREDENTIAL_AVAILABLE.load(Ordering::Relaxed));
            r.write_no_exception();
            write_cs(r, prompt_message(modality, a & authenticators::DEVICE_CREDENTIAL != 0));
            Ok(())
        }))
        // getSettingName(int userId, String, int authenticators): `getSupportedModalities`: credential if requested, no sensor
        .handle("getSettingName", handler(|d, r| {
            let user_id = d.read_i32().map_err(pe)?;
            let _package = d.read_string16().map_err(pe)?;
            let a = d.read_i32().map_err(pe)?;
            check_user_or_internal(user_id)?;
            valid_or_throw(a)?;
            let modality = if a & authenticators::DEVICE_CREDENTIAL != 0 { TYPE_CREDENTIAL } else { TYPE_NONE };
            r.write_no_exception();
            write_cs(r, setting_name(modality));
            Ok(())
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use authenticators::*;
    use codes::*;

    #[test]
    fn a_device_without_sensors_or_lock_screen_answers_like_biometric_service() {
        // Aegis: canAuthenticate(BIOMETRIC_STRONG) / (BIOMETRIC_WEAK) / (STRONG | DEVICE_CREDENTIAL)
        assert_eq!(can_authenticate(BIOMETRIC_STRONG, false), BIOMETRIC_ERROR_HW_NOT_PRESENT);
        assert_eq!(can_authenticate(BIOMETRIC_WEAK, false), 12);
        assert_eq!(can_authenticate(BIOMETRIC_STRONG | DEVICE_CREDENTIAL, false), BIOMETRIC_ERROR_NO_BIOMETRICS);
        assert_eq!(can_authenticate(DEVICE_CREDENTIAL, false), 11);
        assert_eq!(can_authenticate(DEVICE_CREDENTIAL, true), 0);
        assert_eq!(can_authenticate(BIOMETRIC_WEAK | DEVICE_CREDENTIAL, true), 0);
        assert_eq!(can_authenticate(BIOMETRIC_WEAK, true), 12, "a lock screen does not make a biometric");
        assert_eq!(can_authenticate(0, false), 12);
        assert_eq!(can_authenticate(IDENTITY_CHECK, false), 20);
    }

    #[test]
    fn authenticator_configs_are_validated_like_utils() {
        assert_eq!(is_valid_authenticator_config(0, false), Ok(true));
        assert_eq!(is_valid_authenticator_config(BIOMETRIC_STRONG, false), Ok(true));
        assert_eq!(is_valid_authenticator_config(BIOMETRIC_WEAK | DEVICE_CREDENTIAL, false), Ok(true));
        assert_eq!(is_valid_authenticator_config(DEVICE_CREDENTIAL, false), Ok(true));
        assert_eq!(is_valid_authenticator_config(0x2, false), Ok(false), "not one of the defined strengths");
        assert_eq!(is_valid_authenticator_config(1 << 20, false), Ok(false), "a foreign bit");
        assert_eq!(is_valid_authenticator_config(IDENTITY_CHECK, false), Err(()), "needs SET_BIOMETRIC_DIALOG_ADVANCED");
        assert_eq!(is_valid_authenticator_config(IDENTITY_CHECK, true), Ok(true));
    }

    #[test]
    fn the_pre_authenticate_status_keeps_the_modality_of_no_hardware_and_clears_the_rest() {
        assert_eq!(pre_authenticate_status(BIOMETRIC_STRONG, false), (TYPE_NONE, BIOMETRIC_ERROR_HW_NOT_PRESENT));
        assert_eq!(pre_authenticate_status(DEVICE_CREDENTIAL, false), (TYPE_CREDENTIAL, BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL));
        assert_eq!(pre_authenticate_status(IDENTITY_CHECK, false), (TYPE_NONE, BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE));
    }

    /// `PromptInfo.writeToParcel` as `BiometricPrompt` sends it, written here in the field order of the framework.
    fn prompt(authenticators: i32, credential_allowed: bool) -> Parcel {
        use rbabi_app::util::write_char_sequence as cs;
        let mut p = Parcel::new();
        p.write_i32(0); // logo res
        p.write_i32(0); // logo bitmap: null typed object
        p.write_string16(None); // logo description
        cs(&mut p, Some("Unlock")); // title
        p.write_i32(0); // use default title
        cs(&mut p, None); // subtitle
        p.write_i32(1); // use default subtitle
        cs(&mut p, None); // description
        p.write_string16(None); // content view
        for _ in 0..3 {
            cs(&mut p, None); // device credential title, subtitle, description
        }
        cs(&mut p, Some("Cancel")); // negative button
        p.write_i32(1); // confirmation requested
        p.write_i32(credential_allowed as i32);
        p.write_i32(0); // identity check active
        p.write_i32(authenticators);
        p.write_i32(0); // disallow biometrics if policy exists ...
        p.set_data_position(0).unwrap();
        p
    }

    #[test]
    fn prompt_info_authenticators_are_read_from_the_parcel() {
        let mut p = prompt(BIOMETRIC_STRONG | DEVICE_CREDENTIAL, false);
        let a = PromptAuth::read(&mut p).unwrap();
        assert_eq!(a, PromptAuth { authenticators: BIOMETRIC_STRONG | DEVICE_CREDENTIAL, device_credential_allowed: false });
        assert_eq!(a.combined(), BIOMETRIC_STRONG | DEVICE_CREDENTIAL);
        // no authenticators set: the legacy flag decides (Utils.combineAuthenticatorBundles)
        let mut p = prompt(0, true);
        assert_eq!(PromptAuth::read(&mut p).unwrap().combined(), DEVICE_CREDENTIAL | BIOMETRIC_WEAK);
        let mut p = prompt(0, false);
        assert_eq!(PromptAuth::read(&mut p).unwrap().combined(), BIOMETRIC_WEAK);
    }

    fn txn(f: &TableFace, code: u32, write: impl FnOnce(&mut Parcel)) -> (rbbinder::StatusT, Parcel) {
        use rbbinder::Remotable;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        let s = f.on_transact(code, &mut d, &mut r, 0);
        r.set_data_position(0).unwrap();
        (s, r)
    }

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    #[test]
    fn the_face_answers_transaction_7_which_the_catch_all_did_not() {
        let f = build(&quiet());
        assert_eq!(AUTH[6].0, "canAuthenticate", "IAuthService.canAuthenticate is transaction 7");
        assert_eq!(AUTH.len(), 22);
        // the default miscface env lets root/system through (the VM test runs as root): the answer is the status
        let (s, mut r) = txn(&f, 7, |d| {
            d.write_string16(Some("com.beemdevelopment.aegis"));
            d.write_i32(0);
            d.write_i32(BIOMETRIC_STRONG);
        });
        assert_eq!(s, rbbinder::status::OK);
        assert_eq!(r.read_i32().unwrap(), 0, "no exception");
        assert_eq!(r.read_i32().unwrap(), BIOMETRIC_ERROR_HW_NOT_PRESENT);
        // an invalid configuration is a SecurityException
        let (_, mut r) = txn(&f, 7, |d| {
            d.write_string16(Some("p"));
            d.write_i32(0);
            d.write_i32(0x2);
        });
        assert_eq!(r.read_i32().unwrap(), rbbinder::status::EX_SECURITY);
    }

    #[test]
    fn the_button_label_and_message_follow_the_modality() {
        let f = build(&quiet());
        // getButtonLabel(user 0, pkg, DEVICE_CREDENTIAL): TYPE_CREDENTIAL -> "Use screen lock"; biometric only: TYPE_NONE -> null
        for (a, want) in [(DEVICE_CREDENTIAL, Some("Use screen lock")), (BIOMETRIC_STRONG, None)] {
            let (_, mut r) = txn(&f, 20, |d| {
                d.write_i32(0);
                d.write_string16(Some("p"));
                d.write_i32(a);
            });
            assert_eq!(r.read_i32().unwrap(), 0);
            assert_eq!(rbabi_app::util::read_char_sequence(&mut r).unwrap().as_deref(), want);
        }
    }
}
