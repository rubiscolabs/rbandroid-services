//! System services that real Android always runs but that this rig had left to the catch-all (every call `UnsupportedOperationException`,
//! which killed whatever app made it): found by `tools/android/unimpl-report.py` over the logs of every run, ordered by how many apps died of
//! them. Each is the service of a device WITHOUT the optional hardware / daemons (no foldable, no context hub, no lock screen, no statsd,
//! no telephony or location for time detection), wire-exact to android16-qpr2 where the source is in `android/src` and noted where it is not.
//! The method tables are generated from the image's jars (`tools/android/boot/gen_sysface.sh`); a method that has no hand-written answer
//! gets the neutral value of its return type (and a `FACE ... NEUTRAL` line in the log, the to-do list of the next sweep).
//!
//! | service | who died without it | answer |
//! |---|---|---|
//! | `device_state` | System UI, in a crash loop (1900 crashes in one stage-8 run) | one state `DEFAULT` (id 0): `registerCallback` hands the info back |
//! | `media_metrics` | YouTube, YouTube Music, every ExoPlayer app | `MediaMetricsManagerService`: random 96-bit URL-safe session ids, reports accepted |
//! | `device_identifiers` | Play services (`Build.getSerial`) | `ro.serialno` is unset in this image: `unknown`; the `READ_PRIVILEGED_PHONE_STATE` rule |
//! | `time_detector`, `time_zone_detector` | System UI | a device with no telephony and no location: manual time, auto detection off |
//! | `credential` | System UI, `CredentialManager` apps | no providers: `onError(TYPE_NO_CREDENTIAL / TYPE_NO_CREATE_OPTIONS)` |
//! | `sensor_privacy`, `color_display`, `dynamic_system`, `lock_settings` | System UI, Settings, Play services | no toggles, no night light, no DSU, no credential |
//! | `statsmanager` (new name) | Play services' persistent process (NPE in `StatsManager`), and every client of it | statsd with no configs: everything accepted |
//!
//! `persistent_data_block` is NOT served any more (see `system.rs`, `ABSENT`): `SystemServer` only starts it when `ro.frp.pst` names a
//! partition, so on a device without one `getSystemService` returns null and apps handle that.

use std::sync::Arc;

use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};

use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;
use crate::sysface_data::*;

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

fn caller() -> (i32, i32) {
    (rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

fn has_permission(perm: &str) -> bool {
    let (uid, pid) = caller();
    matches!(uid, 0 | 1000) || crate::miscface::env().has_permission(uid, pid, perm)
}

/// `Context.enforceCallingPermission(permission, message)`.
fn enforce_calling(perm: &str, message: &str) -> Result<(), Status> {
    if has_permission(perm) {
        Ok(())
    } else {
        Err(Status::security(format!("{message}: Neither user {} nor current process has {perm}.", caller().0)))
    }
}

/// The table of an interface: void and oneway methods are acknowledged, every other method answers the neutral value of its return type.
fn face(service: &str, descriptor: &str, rows: &[(&str, &str, bool)], log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(service, descriptor, log.clone());
    for (i, (name, ret, oneway)) in rows.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    f
}

fn handler(f: impl Fn(&mut Parcel, &mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    Box::new(f)
}

fn skip_rest(d: &mut Parcel) {
    let _ = d.set_data_position(d.data_size());
}

/// A method that ignores its arguments and answers `body`.
fn reply(body: impl Fn(&mut Parcel) + Send + Sync + 'static) -> Handler {
    handler(move |d, r| {
        skip_rest(d);
        r.write_no_exception();
        body(r);
        Ok(())
    })
}

fn ret_bool(v: bool) -> Handler {
    reply(move |r| r.write_bool(v))
}

fn ret_int(v: i32) -> Handler {
    reply(move |r| r.write_i32(v))
}

/// An empty array (`long[]`, `byte[]`...): length 0 (a null array makes most clients throw).
fn empty_array() -> Handler {
    reply(|r| r.write_i32(0))
}

/// A void method that first enforces `perm`.
fn void_enforcing(perm: &'static str, message: &'static str) -> Handler {
    handler(move |d, r| {
        enforce_calling(perm, message)?;
        skip_rest(d);
        r.write_no_exception();
        Ok(())
    })
}

/// A oneway call on a client's callback binder (the 4-byte interface token, then what `write` adds).
fn callback(cb: &SpIBinder, descriptor: &str, code: u32, write: impl FnOnce(&mut Parcel)) {
    let mut p = Parcel::new();
    p.write_interface_token(descriptor);
    write(&mut p);
    let _ = cb.transact(code, &p, FLAG_ONEWAY);
}

fn cancellation_signal() -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: "android.os.ICancellationSignal".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 })
}

fn random_bytes<const N: usize>() -> [u8; N] {
    use std::io::Read;
    let mut b = [0u8; N];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(131);
        }
    }
    b
}

/// `Base64.encodeToString(bytes, NO_PADDING | NO_WRAP | URL_SAFE)`.
pub fn base64_url_nopad(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if c.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if c.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

// ================================================================================================================
// device_state
// ================================================================================================================

pub const DEVICE_STATE_DESCRIPTOR: &str = "android.hardware.devicestate.IDeviceStateManager";

/// `DeviceStateInfo` of a device whose only state is `DEFAULT` (id 0, no properties): `DeviceStateInfo.writeToParcel`, each state a typed
/// `DeviceState.Configuration` (`id`, `writeString8(name)`, two empty `ArraySet`s).
pub fn write_device_state_info(r: &mut Parcel) {
    fn state(r: &mut Parcel) {
        r.write_i32(1); // writeTypedObject
        r.write_i32(0); // identifier
        r.write_string8(Some("DEFAULT"));
        r.write_i32(0); // system properties: writeArraySet(empty)
        r.write_i32(0); // physical properties
    }
    r.write_i32(1); // supportedStates.size()
    state(r);
    state(r); // baseState
    state(r); // currentState
}

static DEVICE_STATE_CLIENTS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

fn device_state(log: &Arc<TraceLog>) -> TableFace {
    face("device_state", DEVICE_STATE_DESCRIPTOR, DEVICESTATE, log)
        .handle("getDeviceStateInfo", handler(|_d, r| {
            r.write_no_exception();
            r.write_i32(1);
            write_device_state_info(r);
            Ok(())
        }))
        // registerCallback(in IDeviceStateManagerCallback): `registerProcess` -> the committed state's info (a service that has not committed one yet answers null: ours always has)
        .handle("registerCallback", handler(|d, r| {
            let cb = d.read_strong_binder().map_err(pe)?;
            if cb.is_none() {
                return Err(Status::illegal_argument("Device state callback must not be null."));
            }
            let pid = caller().1;
            let mut g = DEVICE_STATE_CLIENTS.lock().unwrap();
            if g.contains(&pid) {
                return Err(Status::illegal_state(format!("The calling process has already registered an IDeviceStateManagerCallback.")));
            }
            g.push(pid);
            r.write_no_exception();
            r.write_i32(1);
            write_device_state_info(r);
            Ok(())
        }))
        .handle("requestState", handler(|d, r| {
            let token = d.read_strong_binder().map_err(pe)?;
            let state = d.read_i32().map_err(pe)?;
            let _flags = d.read_i32().map_err(pe)?;
            // `enforceRequestDeviceStatePermitted`: the top app or CONTROL_DEVICE_STATE (the top-app test is not modelled: every caller that is not
            // privileged is refused, which only matters for a foldable)
            enforce_calling("android.permission.CONTROL_DEVICE_STATE", "Permission required to request device state, or the calling app must be the top app")?;
            if token.is_none() {
                return Err(Status::illegal_argument("Request token must not be null."));
            }
            if !DEVICE_STATE_CLIENTS.lock().unwrap().contains(&caller().1) {
                return Err(Status::illegal_state(format!("Process {} has no registered callback.", caller().1)));
            }
            if state != 0 {
                return Err(Status::illegal_argument(format!("Requested state: {state} is not supported.")));
            }
            r.write_no_exception();
            Ok(())
        }))
        .handle("cancelStateRequest", void_enforcing("android.permission.CONTROL_DEVICE_STATE", "Permission required to cancel a device state request"))
        .handle("requestBaseStateOverride", handler(|d, r| {
            let token = d.read_strong_binder().map_err(pe)?;
            let state = d.read_i32().map_err(pe)?;
            enforce_calling("android.permission.CONTROL_DEVICE_STATE", "Permission required to control base state of device.")?;
            if token.is_none() {
                return Err(Status::illegal_argument("Request token must not be null."));
            }
            if state != 0 {
                return Err(Status::illegal_argument(format!("Requested state: {state} is not supported.")));
            }
            if !DEVICE_STATE_CLIENTS.lock().unwrap().contains(&caller().1) {
                return Err(Status::illegal_state(format!("Process {} has no registered callback.", caller().1)));
            }
            r.write_no_exception();
            Ok(())
        }))
        .handle("cancelBaseStateOverride", void_enforcing("android.permission.CONTROL_DEVICE_STATE", "Permission required to control base state of device."))
        .handle("onStateRequestOverlayDismissed", void_enforcing("android.permission.CONTROL_DEVICE_STATE", "Access denied, requires"))
}

// ================================================================================================================
// media_metrics
// ================================================================================================================

fn media_metrics(log: &Arc<TraceLog>) -> TableFace {
    let id = || handler(|d, r| {
        skip_rest(d);
        r.write_no_exception();
        r.write_string16(Some(&base64_url_nopad(&random_bytes::<12>())));
        Ok(())
    });
    face("media_metrics", "android.media.metrics.IMediaMetricsManager", MEDIAMETRICS, log)
        .handle("getPlaybackSessionId", id())
        .handle("getRecordingSessionId", id())
        .handle("getTranscodingSessionId", id())
        .handle("getEditingSessionId", id())
        .handle("getBundleSessionId", id())
}

// ================================================================================================================
// device_identifiers
// ================================================================================================================

/// `TelephonyPermissions.checkCallingOrSelfReadDeviceIdentifiers` for what this device can grant: the privileged phone-state permission (or
/// root / system / shell), otherwise a `SecurityException` for apps that target Q and above, `unknown` for older ones.
fn serial_answer(package: Option<&str>) -> Result<String, Status> {
    let (uid, _) = caller();
    let privileged = matches!(uid, 0 | 1000 | 2000) || has_permission("android.permission.READ_PRIVILEGED_PHONE_STATE");
    if privileged {
        return Ok("unknown".into()); // `SystemProperties.get("ro.serialno", Build.UNKNOWN)`: the property is not set in this image
    }
    let target = package.map(|p| crate::miscface::env().target_sdk(p, uid / 100_000)).unwrap_or(36);
    if target >= 29 {
        Err(Status::security(format!("getSerial: The user {uid} does not meet the requirements to access device identifiers.")))
    } else {
        Ok("unknown".into())
    }
}

fn device_identifiers(log: &Arc<TraceLog>) -> TableFace {
    face("device_identifiers", "android.os.IDeviceIdentifiersPolicyService", DEVICEIDENTIFIERS, log)
        .handle("getSerial", handler(|_d, r| {
            let s = serial_answer(None)?;
            r.write_no_exception();
            r.write_string16(Some(&s));
            Ok(())
        }))
        .handle("getSerialForPackage", handler(|d, r| {
            let package = d.read_string16().map_err(pe)?;
            let _feature = d.read_string16().map_err(pe)?;
            let (uid, _) = caller();
            // `checkPackageBelongsToCaller`
            let belongs = package.as_deref().is_some_and(|p| crate::miscface::env().package_uid(p, uid / 100_000) == Some(uid) || matches!(uid, 0 | 1000));
            if !belongs {
                return Err(Status::illegal_argument(format!("Invalid callingPackage or callingPackage does not belong to caller's uid:{uid}")));
            }
            let s = serial_answer(package.as_deref())?;
            r.write_no_exception();
            r.write_string16(Some(&s));
            Ok(())
        }))
}

// ================================================================================================================
// time_detector / time_zone_detector
// ================================================================================================================

const CAPABILITY_NOT_SUPPORTED: i32 = 10;
const CAPABILITY_NOT_APPLICABLE: i32 = 30;
const CAPABILITY_POSSESSED: i32 = 40;
const BUNDLE_MAGIC: i32 = 0x4C44_4E42;

/// `Parcel.writeBundle` of a bundle of boolean entries (`VAL_BOOLEAN` = 9).
fn write_bool_bundle(r: &mut Parcel, entries: &[(&str, bool)]) {
    let len_pos = r.data_position();
    r.write_i32(0); // length, patched below
    let start = r.data_position();
    r.write_i32(BUNDLE_MAGIC);
    r.write_i32(entries.len() as i32);
    for (k, v) in entries {
        r.write_string16(Some(k));
        r.write_i32(9);
        r.write_i32(*v as i32);
    }
    let end = r.data_position();
    let _ = r.set_data_position(len_pos);
    r.write_i32((end - start) as i32);
    let _ = r.set_data_position(end);
}

/// `UserHandle.writeToParcel(handle, parcel)`: the user id.
fn write_user(r: &mut Parcel) {
    r.write_i32(caller().0 / 100_000);
}

fn clock() -> (i64, i64) {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    let elapsed = ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000;
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    (elapsed, unix)
}

fn manage_time(perm_msg: &'static str) -> Result<(), Status> {
    enforce_calling("android.permission.MANAGE_TIME_AND_ZONE_DETECTION", perm_msg)
}

const MANAGE_MSG: &str = "manage time and time zone detection";

/// A method of the time services: the `MANAGE_TIME_AND_ZONE_DETECTION` check, then `body`.
fn managed(body: impl Fn(&mut Parcel, &mut Parcel) -> Result<(), Status> + Send + Sync + 'static) -> Handler {
    handler(move |d, r| {
        manage_time(MANAGE_MSG)?;
        body(d, r)?;
        skip_rest(d);
        Ok(())
    })
}

fn time_detector(log: &Arc<TraceLog>) -> TableFace {
    face("time_detector", "android.app.timedetector.ITimeDetectorService", TIMEDETECTOR, log)
        // `TimeCapabilitiesAndConfig`: capabilities (user, configure-auto, set-manual), configuration (bundle): a device with no telephony, no
        // NTP trust and no GNSS time: automatic detection is off and the user may switch it on or set the time
        .handle("getCapabilitiesAndConfig", managed(|_d, r| {
            r.write_no_exception();
            r.write_i32(1);
            r.write_string16(Some("android.app.time.TimeCapabilities"));
            write_user(r);
            r.write_i32(CAPABILITY_POSSESSED);
            r.write_i32(CAPABILITY_POSSESSED);
            r.write_string16(Some("android.app.time.TimeConfiguration"));
            write_bool_bundle(r, &[("autoDetectionEnabled", false)]);
            Ok(())
        }))
        .handle("addListener", managed(|_d, r| {
            r.write_no_exception();
            Ok(())
        }))
        .handle("removeListener", managed(|_d, r| {
            r.write_no_exception();
            Ok(())
        }))
        .handle("updateConfiguration", managed(|_d, r| {
            r.write_no_exception();
            r.write_bool(false); // nothing could be changed (there is no setting store behind it)
            Ok(())
        }))
        .handle("getTimeState", managed(|_d, r| {
            let (elapsed, unix) = clock();
            r.write_no_exception();
            r.write_i32(1);
            r.write_string16(Some("android.app.time.UnixEpochTime"));
            r.write_i64(elapsed);
            r.write_i64(unix);
            r.write_bool(false); // userShouldConfirmTime
            Ok(())
        }))
        // latestNetworkTime(): `ParcelableException(DateTimeException("Missing network time fix"))` is what the service throws; the neutral null is closer to
        // "no fix" than an exception class this rig cannot write, and is logged
}

fn time_zone_detector(log: &Arc<TraceLog>) -> TableFace {
    face("time_zone_detector", "android.app.timezonedetector.ITimeZoneDetectorService", TIMEZONEDETECTOR, log)
        .handle("getCapabilitiesAndConfig", managed(|_d, r| {
            r.write_no_exception();
            r.write_i32(1);
            // TimeZoneDetectorStatus: detector NOT_SUPPORTED, telephony algorithm NOT_SUPPORTED, location algorithm NOT_SUPPORTED with both providers not present
            r.write_string16(Some("android.app.time.TimeZoneDetectorStatus"));
            r.write_i32(1);
            r.write_string16(Some("android.app.time.TelephonyTimeZoneAlgorithmStatus"));
            r.write_i32(1);
            r.write_string16(Some("android.app.time.LocationTimeZoneAlgorithmStatus"));
            r.write_i32(1); // status
            r.write_i32(1); // primary provider status: NOT_PRESENT
            r.write_string16(None); // primary reported status
            r.write_i32(1); // secondary provider status: NOT_PRESENT
            r.write_string16(None);
            // TimeZoneCapabilities: user, configure-auto, use-location, configure-geo, set-manual, configure-notifications
            r.write_string16(Some("android.app.time.TimeZoneCapabilities"));
            write_user(r);
            r.write_i32(CAPABILITY_POSSESSED);
            r.write_bool(false);
            r.write_i32(CAPABILITY_NOT_SUPPORTED);
            r.write_i32(CAPABILITY_POSSESSED);
            r.write_i32(CAPABILITY_NOT_APPLICABLE);
            r.write_string16(Some("android.app.time.TimeZoneConfiguration"));
            write_bool_bundle(r, &[("autoDetectionEnabled", false), ("geoDetectionEnabled", false), ("notificationsEnabled", false)]);
            Ok(())
        }))
        .handle("addListener", managed(|_d, r| {
            r.write_no_exception();
            Ok(())
        }))
        .handle("removeListener", managed(|_d, r| {
            r.write_no_exception();
            Ok(())
        }))
        .handle("updateConfiguration", managed(|_d, r| {
            r.write_no_exception();
            r.write_bool(false);
            Ok(())
        }))
        .handle("getTimeZoneState", managed(|_d, r| {
            r.write_no_exception();
            r.write_i32(1);
            r.write_string8(Some("UTC"));
            r.write_bool(false);
            Ok(())
        }))
}

// ================================================================================================================
// credential
// ================================================================================================================

const CREDENTIAL_DESCRIPTOR: &str = "android.credentials.ICredentialManager";

/// `CredentialManagerService` with no credential provider installed: every request session finds no provider session and answers its callback
/// with the error the real sessions use (`GetRequestSession` / `CreateRequestSession` / `clearCredentialState`).
fn credential(log: &Arc<TraceLog>) -> TableFace {
    // (method, callback descriptor, callback `onError` code, error type, message): the callback is the last IBinder of the call but one that
    // the AIDL names (`callback` / `getCredentialCallback`): the first binder after the request parcelable
    fn with_callback(desc: &'static str, code: u32, ty: &'static str, msg: &'static str, which: usize) -> Handler {
        handler(move |d, r| {
            // the request is a Parcelable written with a length-prefixed typed object: skip to the binders by scanning the object table
            let offs = d.binder_object_offsets();
            let cb = offs.get(which).copied().and_then(|off| {
                let _ = d.set_data_position(off);
                d.read_strong_binder().ok().flatten()
            });
            skip_rest(d);
            if let Some(cb) = cb {
                callback(&cb, desc, code, |p| {
                    p.write_string16(Some(ty));
                    p.write_string16(Some(msg));
                });
            }
            r.write_no_exception();
            r.write_strong_binder(Some(&cancellation_signal()));
            Ok(())
        })
    }
    face("credential", CREDENTIAL_DESCRIPTOR, CREDENTIAL, log)
        .handle("isServiceEnabled", ret_bool(true)) // `DeviceConfig.getBoolean(NAMESPACE_CREDENTIAL, "enable_credential_manager", true)`
        .handle("isEnabledCredentialProviderService", ret_bool(false))
        .handle("getCredentialProviderServices", reply(|r| r.write_i32(0)))
        .handle("getCredentialProviderServicesForTesting", reply(|r| r.write_i32(0)))
        .handle("executeGetCredential", with_callback("android.credentials.IGetCredentialCallback", 3, "android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL", "No credentials available.", 0))
        .handle("executePrepareGetCredential", with_callback("android.credentials.IPrepareGetCredentialCallback", 2, "android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL", "No credentials available.", 0))
        .handle("executeCreateCredential", with_callback("android.credentials.ICreateCredentialCallback", 3, "android.credentials.CreateCredentialException.TYPE_NO_CREATE_OPTIONS", "No create options available.", 0))
        .handle("getCandidateCredentials", with_callback("android.credentials.IGetCandidateCredentialsCallback", 2, "android.credentials.GetCandidateCredentialsException.TYPE_NO_CREDENTIAL", "No credentials available on this device.", 0))
        // clearCredentialState: with no providers the real service answers `onError("UNKNOWN", "No credentials available on this device.")`
        .handle("clearCredentialState", with_callback("android.credentials.IClearCredentialStateCallback", 2, "UNKNOWN", "No credentials available on this device.", 0))
}

// ================================================================================================================
// sensor_privacy, color_display, dynamic_system, lock_settings
// ================================================================================================================

fn sensor_privacy(log: &Arc<TraceLog>) -> TableFace {
    // no microphone / camera toggle on this device: `supportsSensorToggle` false (neutral), nothing enabled, `STATE_DISABLED` (2) for the state of a toggle
    face("sensor_privacy", "android.hardware.ISensorPrivacyManager", SENSORPRIVACY, log)
        .handle("getToggleSensorPrivacyState", ret_int(2))
        .handle("getCameraPrivacyAllowlist", reply(|r| r.write_i32(0)))
        .handle("requiresAuthentication", ret_bool(false))
}

fn color_display(log: &Arc<TraceLog>) -> TableFace {
    // a display with no colour management and no night light: every capability/mode 0, every toggle off
    face("color_display", "android.hardware.display.IColorDisplayManager", COLORDISPLAY, log)
        .handle("getNightDisplayColorTemperature", ret_int(2850))
        .handle("getReduceBrightColorsStrength", ret_int(0))
}

fn dynamic_system(log: &Arc<TraceLog>) -> TableFace {
    // `ro.gsid.image_running` / `gsid.image_installed` are not set and there is no gsid: not in use, not installed, nothing enabled
    face("dynamic_system", "android.os.image.IDynamicSystemService", DYNAMICSYSTEM, log)
}

/// `LockSettingsService` of a device with no lock screen: the getters answer their default argument, the credential type is NONE.
fn lock_settings(log: &Arc<TraceLog>) -> TableFace {
    face("lock_settings", "com.android.internal.widget.ILockSettings", LOCKSETTINGS, log)
        // getBoolean(String key, boolean defaultValue, int userId)
        .handle("getBoolean", handler(|d, r| {
            let _key = d.read_string16().map_err(pe)?;
            let def = d.read_bool().map_err(pe)?;
            skip_rest(d);
            r.write_no_exception();
            r.write_bool(def);
            Ok(())
        }))
        .handle("getLong", handler(|d, r| {
            let _key = d.read_string16().map_err(pe)?;
            let def = d.read_i64().map_err(pe)?;
            skip_rest(d);
            r.write_no_exception();
            r.write_i64(def);
            Ok(())
        }))
        .handle("getString", handler(|d, r| {
            let _key = d.read_string16().map_err(pe)?;
            let def = d.read_string16().map_err(pe)?;
            skip_rest(d);
            r.write_no_exception();
            r.write_string16(def.as_deref());
            Ok(())
        }))
        .handle("getCredentialType", ret_int(-1)) // CREDENTIAL_TYPE_NONE
        .handle("getPinLength", ret_int(-1)) // PIN_LENGTH_UNAVAILABLE
        .handle("getStrongAuthForUser", ret_int(0)) // STRONG_AUTH_NOT_REQUIRED
        .handle("getSeparateProfileChallengeEnabled", ret_bool(false))
        .handle("hasSecureLockScreen", ret_bool(false))
        .handle("getHashFactor", empty_array())
        .handle("getRecoverySecretTypes", empty_array())
}

// ================================================================================================================
// statsmanager
// ================================================================================================================

/// `StatsManagerService` with a statsd that has no configs: everything is accepted and answers "nothing" (the real one forwards to the
/// native daemon; without it `StatsManager.setBroadcastSubscriber` died with an NPE in Play services' persistent process).
fn stats_manager(log: &Arc<TraceLog>) -> TableFace {
    face("statsmanager", "android.os.IStatsManagerService", STATSMANAGER, log)
        .handle("setActiveConfigsChangedOperation", empty_array())
        .handle("setRestrictedMetricsChangedOperation", empty_array())
        .handle("getRegisteredExperimentIds", empty_array())
        .handle("getMetadata", empty_array())
        .handle("getData", empty_array())
}

/// Every face of this module.
pub fn build(log: &Arc<TraceLog>) -> Vec<TableFace> {
    vec![
        device_state(log),
        media_metrics(log),
        device_identifiers(log),
        time_detector(log),
        time_zone_detector(log),
        credential(log),
        sensor_privacy(log),
        color_display(log),
        dynamic_system(log),
        lock_settings(log),
        stats_manager(log),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;
    use std::sync::Mutex;

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn code(rows: &[(&str, &str, bool)], name: &str) -> u32 {
        rows.iter().position(|m| m.0 == name).unwrap() as u32 + 1
    }

    fn call(f: &TableFace, rows: &[(&str, &str, bool)], pid: i32, uid: u32, name: &str, write: impl FnOnce(&mut Parcel)) -> (i32, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(&f.descriptor);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        rbbinder::with_calling_identity(pid, uid, || f.on_transact(code(rows, name), &mut d, &mut r, 0));
        r.set_data_position(0).unwrap();
        let ex = r.read_i32().unwrap();
        (ex, r)
    }

    fn by_name(name: &str) -> TableFace {
        build(&quiet()).into_iter().find(|f| f.service == name).unwrap()
    }

    /// Reads one `DeviceState.Configuration` (typed): returns (id, name).
    fn read_state(r: &mut Parcel) -> (i32, String) {
        assert_eq!(r.read_i32().unwrap(), 1);
        let id = r.read_i32().unwrap();
        let name = r.read_string8().unwrap().unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), 0);
        (id, name)
    }

    struct Rec(Arc<Mutex<Vec<(u32, Vec<u8>)>>>, String);
    impl Remotable for Rec {
        fn descriptor(&self) -> String {
            self.1.clone()
        }
        fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> rbbinder::StatusT {
            assert!(data.enforce_interface(&self.1));
            self.0.lock().unwrap().push((code, data.data()[data.data_position()..].to_vec()));
            rbbinder::status::OK
        }
    }

    #[test]
    fn every_table_matches_the_image_and_the_crash_codes_are_what_the_logs_said() {
        // the codes the logs reported: device_state 2, dynamic_system 7, media_metrics 2, device_identifiers 2, lock_settings 14 / 6, credential 12, ...
        assert_eq!(DEVICESTATE[1].0, "registerCallback");
        assert_eq!(DYNAMICSYSTEM[6].0, "isInUse");
        assert_eq!(MEDIAMETRICS[1].0, "getPlaybackSessionId");
        assert_eq!(DEVICEIDENTIFIERS[1].0, "getSerialForPackage");
        assert_eq!(LOCKSETTINGS[13].0, "getCredentialType");
        assert_eq!(LOCKSETTINGS[5].0, "getString");
        assert_eq!(CREDENTIAL[11].0, "isServiceEnabled");
        assert_eq!(TIMEDETECTOR[0].0, "getCapabilitiesAndConfig");
        assert_eq!(TIMEZONEDETECTOR[0].0, "getCapabilitiesAndConfig");
        assert_eq!(SENSORPRIVACY[2].0, "addToggleSensorPrivacyListener");
        assert_eq!(COLORDISPLAY[0].0, "isDeviceColorManaged");
        assert_eq!(STATSMANAGER[4].0, "setBroadcastSubscriber");
        assert_eq!(build(&quiet()).len(), 11);
    }

    #[test]
    fn device_state_hands_out_the_one_default_state_and_registers_the_process_once() {
        let f = by_name("device_state");
        let cb = SpIBinder::new_local(Rec(Arc::new(Mutex::new(vec![])), "android.hardware.devicestate.IDeviceStateManagerCallback".into()));
        let (ex, mut r) = call(&f, DEVICESTATE, 500, 10035, "registerCallback", |d| d.write_strong_binder(Some(&cb)));
        assert_eq!(ex, 0);
        assert_eq!(r.read_i32().unwrap(), 1); // typed DeviceStateInfo
        assert_eq!(r.read_i32().unwrap(), 1); // one supported state
        assert_eq!(read_state(&mut r), (0, "DEFAULT".into()));
        assert_eq!(read_state(&mut r), (0, "DEFAULT".into())); // base
        assert_eq!(read_state(&mut r), (0, "DEFAULT".into())); // current
        assert_eq!(r.data_avail(), 0);
        // a second registration of the same process
        let (ex, _) = call(&f, DEVICESTATE, 500, 10035, "registerCallback", |d| d.write_strong_binder(Some(&cb)));
        assert_eq!(ex, -5); // IllegalStateException
        // a null callback
        let (ex, mut r) = call(&f, DEVICESTATE, 501, 10035, "registerCallback", |d| d.write_strong_binder(None));
        assert_eq!(ex, -3);
        assert_eq!(r.read_string16().unwrap().unwrap(), "Device state callback must not be null.");
        // getDeviceStateInfo needs nothing
        let (ex, mut r) = call(&f, DEVICESTATE, 502, 10035, "getDeviceStateInfo", |_| {});
        assert_eq!((ex, r.read_i32().unwrap()), (0, 1));
        // requests: refused without CONTROL_DEVICE_STATE, unsupported state for the system
        let tok = SpIBinder::new_local(Rec(Arc::new(Mutex::new(vec![])), "t".into()));
        let (ex, _) = call(&f, DEVICESTATE, 500, 10035, "requestState", |d| {
            d.write_strong_binder(Some(&tok));
            d.write_i32(0);
            d.write_i32(0);
        });
        assert_eq!(ex, -1);
        let (ex, mut r) = call(&f, DEVICESTATE, 500, 1000, "requestBaseStateOverride", |d| {
            d.write_strong_binder(Some(&tok));
            d.write_i32(3);
            d.write_i32(0);
        });
        assert_eq!(ex, -3);
        assert_eq!(r.read_string16().unwrap().unwrap(), "Requested state: 3 is not supported.");
    }

    #[test]
    fn media_metrics_session_ids_are_16_url_safe_characters_and_unique() {
        let f = by_name("media_metrics");
        let id = |name: &str| {
            let (ex, mut r) = call(&f, MEDIAMETRICS, 1, 10100, name, |d| d.write_i32(0));
            assert_eq!(ex, 0);
            r.read_string16().unwrap().unwrap()
        };
        let a = id("getPlaybackSessionId");
        let b = id("getPlaybackSessionId");
        assert_eq!(a.len(), 16);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        assert_eq!(id("getRecordingSessionId").len(), 16);
        assert_eq!(base64_url_nopad(&[0xfb, 0xff, 0xbf]), "-_-_");
        assert_eq!(base64_url_nopad(b"ab"), "YWI");
    }

    #[test]
    fn serial_is_unknown_for_the_privileged_and_a_security_exception_for_other_apps() {
        let f = by_name("device_identifiers");
        let (ex, mut r) = call(&f, DEVICEIDENTIFIERS, 1, 1000, "getSerial", |_| {});
        assert_eq!((ex, r.read_string16().unwrap().unwrap().as_str()), (0, "unknown"));
        let (ex, mut r) = call(&f, DEVICEIDENTIFIERS, 1, 10100, "getSerial", |_| {});
        assert_eq!(ex, -1);
        assert!(r.read_string16().unwrap().unwrap().contains("does not meet the requirements to access device identifiers"));
        // a package that is not the caller's
        let (ex, mut r) = call(&f, DEVICEIDENTIFIERS, 1, 10100, "getSerialForPackage", |d| {
            d.write_string16(Some("com.other"));
            d.write_string16(None);
        });
        assert_eq!(ex, -3);
        assert!(r.read_string16().unwrap().unwrap().starts_with("Invalid callingPackage"));
    }

    #[test]
    fn time_services_need_the_manage_permission_and_write_the_framework_parcels() {
        let f = by_name("time_detector");
        let (ex, mut r) = call(&f, TIMEDETECTOR, 1, 10035, "getCapabilitiesAndConfig", |_| {});
        assert_eq!(ex, -1);
        assert!(r.read_string16().unwrap().unwrap().starts_with("manage time and time zone detection: Neither user 10035"));
        let (ex, mut r) = call(&f, TIMEDETECTOR, 1, 1000, "getCapabilitiesAndConfig", |_| {});
        assert_eq!(ex, 0);
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TimeCapabilities");
        assert_eq!(r.read_i32().unwrap(), 0); // user 0
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (40, 40));
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TimeConfiguration");
        // the bundle: length, magic, one entry
        let len = r.read_i32().unwrap() as usize;
        let start = r.data_position();
        assert_eq!(r.read_i32().unwrap(), BUNDLE_MAGIC);
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "autoDetectionEnabled");
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (9, 0));
        assert_eq!(r.data_position() - start, len);
        assert_eq!(r.data_avail(), 0);

        let z = by_name("time_zone_detector");
        let (ex, mut r) = call(&z, TIMEZONEDETECTOR, 1, 1000, "getCapabilitiesAndConfig", |_| {});
        assert_eq!(ex, 0);
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TimeZoneDetectorStatus");
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TelephonyTimeZoneAlgorithmStatus");
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.LocationTimeZoneAlgorithmStatus");
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (1, 1));
        assert_eq!(r.read_string16().unwrap(), None);
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_string16().unwrap(), None);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TimeZoneCapabilities");
        assert_eq!(r.read_i32().unwrap(), 0);
        let caps: Vec<i32> = (0..5).map(|_| r.read_i32().unwrap()).collect();
        assert_eq!(caps, vec![40, 0, 10, 40, 30]);
        assert_eq!(r.read_string16().unwrap().unwrap(), "android.app.time.TimeZoneConfiguration");
        let len = r.read_i32().unwrap() as usize;
        assert_eq!(r.data_avail(), len);
        let (ex, mut r) = call(&z, TIMEZONEDETECTOR, 1, 1000, "getTimeZoneState", |_| {});
        assert_eq!((ex, r.read_i32().unwrap(), r.read_string8().unwrap().unwrap().as_str(), r.read_i32().unwrap()), (0, 1, "UTC", 0));
    }

    #[test]
    fn credential_requests_are_answered_on_their_callback_with_the_no_provider_errors() {
        let f = by_name("credential");
        let seen = Arc::new(Mutex::new(vec![]));
        let cb = SpIBinder::new_local(Rec(seen.clone(), "android.credentials.IGetCredentialCallback".into()));
        let (ex, mut r) = call(&f, CREDENTIAL, 1, 10100, "executeGetCredential", |d| {
            d.write_i32(1); // GetCredentialRequest (opaque to the face: only the binder counts)
            d.write_i32(0);
            d.write_strong_binder(Some(&cb));
            d.write_string16(Some("com.app"));
        });
        assert_eq!(ex, 0);
        assert!(r.read_strong_binder().unwrap().is_some()); // the ICancellationSignal
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 3); // onError
        let mut p = Parcel::from_bytes(got[0].1.clone());
        assert_eq!(p.read_string16().unwrap().unwrap(), "android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL");
        assert_eq!(p.read_string16().unwrap().unwrap(), "No credentials available.");
        let (ex, mut r) = call(&f, CREDENTIAL, 1, 10035, "isServiceEnabled", |_| {});
        assert_eq!((ex, r.read_i32().unwrap()), (0, 1));
    }

    #[test]
    fn lock_settings_getters_return_their_default_and_the_credential_is_none() {
        let f = by_name("lock_settings");
        let (_, mut r) = call(&f, LOCKSETTINGS, 1, 10035, "getCredentialType", |d| d.write_i32(0));
        assert_eq!(r.read_i32().unwrap(), -1);
        let (_, mut r) = call(&f, LOCKSETTINGS, 1, 10035, "getString", |d| {
            d.write_string16(Some("k"));
            d.write_string16(Some("dflt"));
            d.write_i32(0);
        });
        assert_eq!(r.read_string16().unwrap().unwrap(), "dflt");
        let (_, mut r) = call(&f, LOCKSETTINGS, 1, 10035, "getLong", |d| {
            d.write_string16(Some("k"));
            d.write_i64(77);
            d.write_i32(0);
        });
        assert_eq!(r.read_i64().unwrap(), 77);
    }

    #[test]
    fn stats_manager_accepts_what_play_services_sends_and_answers_empty_arrays() {
        let f = by_name("statsmanager");
        assert_eq!(f.service, "statsmanager");
        let (ex, _) = call(&f, STATSMANAGER, 1, 10072, "setBroadcastSubscriber", |d| {
            d.write_i64(1);
            d.write_i64(2);
            d.write_i32(0);
            d.write_string16(Some("com.google.android.gms"));
        });
        assert_eq!(ex, 0);
        let (ex, mut r) = call(&f, STATSMANAGER, 1, 10072, "getData", |d| {
            d.write_i64(1);
            d.write_string16(Some("p"));
        });
        assert_eq!((ex, r.read_i32().unwrap()), (0, 0));
    }
}
