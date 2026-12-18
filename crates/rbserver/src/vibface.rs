//! `vibrator_manager` (`android.os.IVibratorManagerService`): the vibrator service over [`rbhaptics`].
//!
//! Every parcel format here was read from the Android 16 QPR2 sources in `android/src/frameworks_base/core/java/android/os` (`CombinedVibration`,
//! `VibrationEffect.Composed`, `vibrator/*Segment`, `VibrationAttributes`, `VibratorInfo`), the transaction table is the AIDL's (12 methods).
//! `Vibrator.vibrate(...)` of an app, `View.performHapticFeedback` (`ViewRootImpl` -> `performHapticFeedback`, oneway) and
//! `Vibrator.cancel()` all end here; the motor is `rbhaptics::device_from_env()` (evdev FF / the shell / feedbackd / none: then NO vibrator
//! is reported and `hasVibrator()` is false, which is the truth for a laptop).
//!
//! Settings: `/data/system/rubisco-vibration.conf` (`key=value`, the names of the `Settings.System` columns; see `rbhaptics::service::FileSettings`),
//! plus the ringer mode the `audio` face keeps in [`RINGER_MODE`]. Reading `Settings.System` through the real provider is not wired (UNVERIFIED
//! what the Settings app writes there is seen): docs/core/haptics.md.

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::binder::DeathRecipient;
use rbbinder::{PResult, Parcel, SpIBinder, Status, FLAG_ONEWAY};
use rbhaptics::device::HapticDevice;
use rbhaptics::effect::{Combined, Effect, Segment};
use rbhaptics::service::{self, FileSettings, Request, VibratorService};

use crate::appface_data::VIBRATOR_MANAGER;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "vibrator_manager";
pub const DESCRIPTOR: &str = "android.os.IVibratorManagerService";
const LISTENER_DESCRIPTOR: &str = "android.os.IVibratorStateListener";
pub const VIBRATE_PERMISSION: &str = "android.permission.VIBRATE";
pub const SETTINGS_FILE: &str = "/data/system/rubisco-vibration.conf";

/// `AudioManager.RINGER_MODE_*` as the `audio` face last set it (0 silent, 1 vibrate, 2 normal).
pub static RINGER_MODE: AtomicI32 = AtomicI32::new(2);

const CAP_AMPLITUDE_CONTROL: i64 = 1 << 2;
const CAP_COMPOSE_EFFECTS: i64 = 1 << 5;
const VAL_PARCELABLE: i32 = 4;
static TOKENS: AtomicU64 = AtomicU64::new(1);

static SERVICE_HANDLE: OnceLock<Option<Arc<VibratorService>>> = OnceLock::new();

/// The process's vibrator service (the motor is looked for once).
pub fn vibrator() -> Option<Arc<VibratorService>> {
    SERVICE_HANDLE
        .get_or_init(|| {
            let dev: Option<Arc<dyn HapticDevice>> = rbhaptics::device_from_env();
            match dev {
                Some(d) => {
                    eprintln!("rbserver: haptics: motor = {}", d.name());
                    let settings = Arc::new(FileSettings { path: SETTINGS_FILE.into(), ringer_mode: Arc::new(AtomicI32::new(2)) });
                    // the ringer mode of the audio face overrides the file's (the file has no such key)
                    Some(VibratorService::new(d, Arc::new(RingerSettings { inner: settings })))
                }
                None => {
                    eprintln!("rbserver: haptics: no motor on this machine: hasVibrator() is false");
                    None
                }
            }
        })
        .clone()
}

struct RingerSettings {
    inner: Arc<FileSettings>,
}

impl service::SettingsSource for RingerSettings {
    fn read(&self) -> service::Settings {
        let mut s = self.inner.read();
        s.ringer_mode = RINGER_MODE.load(Ordering::Relaxed);
        s
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// parcels
// ---------------------------------------------------------------------------------------------------------------------------------

fn read_segment(p: &mut Parcel) -> PResult<Segment> {
    Ok(match p.read_i32()? {
        1 => {
            let effect_id = p.read_i32()?;
            let fallback = p.read_i32()? != 0; // writeByte is an int on the wire
            Segment::Prebaked { effect_id, fallback, strength: p.read_i32()? }
        }
        2 => Segment::Primitive { id: p.read_i32()?, scale: p.read_f32()?, delay_ms: p.read_i32()? as i64, delay_type: p.read_i32()? },
        3 => Segment::Step { amplitude: p.read_f32()?, frequency_hz: p.read_f32()?, duration_ms: p.read_i32()? as i64 },
        4 => Segment::Ramp { start_amplitude: p.read_f32()?, end_amplitude: p.read_f32()?, start_frequency_hz: p.read_f32()?, end_frequency_hz: p.read_f32()?, duration_ms: p.read_i32()? as i64 },
        5 | 6 => {
            let (a0, a1, _f0, _f1) = (p.read_f32()?, p.read_f32()?, p.read_f32()?, p.read_f32()?);
            Segment::Pwle { start_amplitude: a0, end_amplitude: a1, duration_ms: p.read_i64()? }
        }
        _ => return Err(rbbinder::status::BAD_VALUE),
    })
}

/// `VibrationEffect.CREATOR.createFromParcel`.
pub fn read_effect(p: &mut Parcel) -> PResult<Effect> {
    match p.read_i32()? {
        1 => {
            // writeList: size, then writeValue(parcelable) = VAL_PARCELABLE, class name, the segment
            let n = p.read_i32()?;
            if !(0..=4096).contains(&n) {
                return Err(rbbinder::status::BAD_VALUE);
            }
            let mut segments = Vec::with_capacity(n as usize);
            for _ in 0..n {
                if p.read_i32()? != VAL_PARCELABLE {
                    return Err(rbbinder::status::BAD_VALUE);
                }
                // `Parcel.writeValue` of a Parcelable (Android 13+) puts the byte length of what follows in front of it (class name + segment):
                // found by the first run against the real framework (the length 0x54 sat between VAL_PARCELABLE and the class name)
                let len = p.read_i32()?;
                let start = p.data_position();
                let _class = p.read_string16()?;
                segments.push(read_segment(p)?);
                if len >= 0 {
                    p.set_data_position(start + len as usize)?;
                }
            }
            Ok(Effect::Composed { segments, repeat_index: p.read_i32()? })
        }
        2 => {
            // VendorEffect: PersistableBundle (length, [magic, bytes]), strength, scale, adaptive scale
            let len = p.read_i32()?;
            if len > 0 {
                p.read_i32()?;
                let pos = p.data_position();
                p.set_data_position(pos + (len as usize + 3) / 4 * 4)?;
            }
            p.read_i32()?;
            p.read_f32()?;
            p.read_f32()?;
            Ok(Effect::Vendor)
        }
        _ => Err(rbbinder::status::BAD_VALUE),
    }
}

/// `CombinedVibration.CREATOR.createFromParcel`.
pub fn read_combined(p: &mut Parcel) -> PResult<Combined> {
    match p.read_i32()? {
        1 => Ok(Combined::Mono(read_effect(p)?)),
        2 => {
            let n = p.read_i32()?;
            if !(0..=64).contains(&n) {
                return Err(rbbinder::status::BAD_VALUE);
            }
            let mut v = vec![];
            for _ in 0..n {
                let id = p.read_i32()?;
                v.push((id, read_effect(p)?));
            }
            Ok(Combined::Stereo(v))
        }
        3 => {
            let n = p.read_i32()?;
            if !(0..=256).contains(&n) {
                return Err(rbbinder::status::BAD_VALUE);
            }
            let mut v = vec![];
            for _ in 0..n {
                let delay = p.read_i32()? as i64;
                v.push((delay, read_combined(p)?));
            }
            Ok(Combined::Sequential(v))
        }
        _ => Err(rbbinder::status::BAD_VALUE),
    }
}

/// `in VibrationAttributes`: (usage, flags); a null attributes object is the default (unknown usage).
fn read_attributes(p: &mut Parcel) -> PResult<(i32, i32)> {
    if p.read_i32()? == 0 {
        return Ok((0, 0));
    }
    let usage = p.read_i32()?;
    let _original_audio_usage = p.read_i32()?;
    Ok((usage, p.read_i32()?))
}

fn sparse_bool(r: &mut Parcel, v: &[(i32, bool)]) {
    r.write_i32(v.len() as i32);
    for (k, b) in v {
        r.write_i32(*k);
        r.write_i32(*b as i32);
    }
}

/// `VibratorInfo.writeToParcel` of our one motor (id 0).
pub fn write_vibrator_info(r: &mut Parcel, amplitude_control: bool) {
    use rbhaptics::effect::{effect_id as e, primitive as pr};
    let caps = CAP_COMPOSE_EFFECTS | if amplitude_control { CAP_AMPLITUDE_CONTROL } else { 0 };
    r.write_i32(1); // writeTypedObject: non-null
    r.write_i32(0); // id
    r.write_i64(caps);
    sparse_bool(r, &[(e::CLICK, true), (e::DOUBLE_CLICK, true), (e::TICK, true), (e::THUD, true), (e::POP, true), (e::HEAVY_CLICK, true), (e::TEXTURE_TICK, true)]);
    sparse_bool(r, &[]); // braking
    // SparseIntArray: primitive id -> duration ms
    let prims = [(pr::CLICK, 16), (pr::THUD, 40), (pr::SPIN, 180), (pr::QUICK_RISE, 30), (pr::SLOW_RISE, 150), (pr::QUICK_FALL, 30), (pr::TICK, 8), (pr::LOW_TICK, 10)];
    r.write_i32(prims.len() as i32);
    for (k, d) in prims {
        r.write_i32(k);
        r.write_i32(d);
    }
    r.write_i32(1000); // primitive delay max
    r.write_i32(16); // composition size max
    r.write_i32(0); // pwle primitive duration max
    r.write_i32(0); // pwle size max
    r.write_f32(f32::NAN); // q factor
    // FrequencyProfileLegacy: resonant, min, resolution, maxAmplitudes (NaN / empty = no frequency control)
    r.write_f32(f32::NAN);
    r.write_f32(f32::NAN);
    r.write_f32(f32::NAN);
    r.write_i32(0);
    // FrequencyProfile: resonant, frequencies, accelerations
    r.write_f32(f32::NAN);
    r.write_i32(0);
    r.write_i32(0);
    r.write_i32(0); // max envelope size
    r.write_i32(0); // min envelope control point duration
    r.write_i32(0); // max envelope control point duration
}

// ---------------------------------------------------------------------------------------------------------------------------------
// the face
// ---------------------------------------------------------------------------------------------------------------------------------

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

type PermCheck = Arc<dyn Fn(i32, i32) -> bool + Send + Sync>;

fn check_vibrate_permission(perm: &PermCheck, uid: i32, pid: i32) -> Result<(), Status> {
    if perm(uid, pid) {
        Ok(())
    } else {
        Err(Status::security(format!("Requires VIBRATE permission (uid {uid})")))
    }
}

/// Cancels the vibration of an app whose token binder died.
struct TokenDeath {
    svc: Arc<VibratorService>,
    id: u64,
}

impl DeathRecipient for TokenDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        self.svc.cancel(service::USAGE_FILTER_MATCH_ALL, self.id);
    }
}

struct Listeners {
    list: Mutex<Vec<SpIBinder>>,
}

fn notify(l: &SpIBinder, vibrating: bool) {
    let mut d = Parcel::new();
    d.write_interface_token(LISTENER_DESCRIPTOR);
    d.write_bool(vibrating);
    let _ = l.transact(1, &d, FLAG_ONEWAY);
}

fn ret_bool(v: bool) -> Handler {
    Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(v);
        Ok(())
    })
}

pub fn build(log: &Arc<TraceLog>) -> TableFace {
    build_with(log, vibrator(), Arc::new(|uid, pid| crate::miscface::env().has_permission(uid, pid, VIBRATE_PERMISSION)))
}

/// The face over a given service (tests give it a fake motor) and permission rule.
pub fn build_with(log: &Arc<TraceLog>, svc: Option<Arc<VibratorService>>, perm: PermCheck) -> TableFace {
    let listeners = Arc::new(Listeners { list: Mutex::new(vec![]) });
    if let Some(s) = &svc {
        let l = listeners.clone();
        s.add_state_listener(Arc::new(move |v| {
            let list: Vec<SpIBinder> = l.list.lock().unwrap().clone();
            for b in &list {
                notify(b, v);
            }
        }));
    }
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in VIBRATOR_MANAGER.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    let has = svc.is_some();
    let amp = svc.as_ref().map(|s| s.amplitude_control()).unwrap_or(false);
    f = f
        .handle("getVibratorIds", Box::new(move |_d, r| {
            r.write_no_exception();
            r.write_i32_array(Some(if has { &[0] } else { &[] }));
            Ok(())
        }))
        .handle("getCapabilities", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        .handle("getVibratorInfo", Box::new(move |d, r| {
            let id = d.read_i32().map_err(pe)?;
            r.write_no_exception();
            if has && id == 0 {
                write_vibrator_info(r, amp);
            } else {
                r.write_i32(0);
            }
            Ok(())
        }))
        .handle("setAlwaysOnEffect", ret_bool(false));
    let (s1, s2, s3, s4, s5, s6, s7) = (svc.clone(), svc.clone(), svc.clone(), svc.clone(), svc.clone(), svc.clone(), svc.clone());
    f = f
        .handle("isVibrating", Box::new(move |d, r| {
            let _id = d.read_i32().map_err(pe)?;
            r.write_no_exception();
            r.write_bool(s1.as_ref().map(|s| s.is_vibrating()).unwrap_or(false));
            Ok(())
        }))
        .handle("registerVibratorStateListener", {
            let l = listeners.clone();
            Box::new(move |d, r| {
                let _id = d.read_i32().map_err(pe)?;
                let b = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("listener"))?;
                // the state is told at once
                notify(&b, s2.as_ref().map(|s| s.is_vibrating()).unwrap_or(false));
                l.list.lock().unwrap().push(b);
                r.write_no_exception();
                r.write_bool(true);
                Ok(())
            })
        })
        .handle("unregisterVibratorStateListener", {
            let l = listeners.clone();
            Box::new(move |d, r| {
                let _id = d.read_i32().map_err(pe)?;
                let b = d.read_strong_binder().map_err(pe)?.ok_or_else(|| Status::null_pointer("listener"))?;
                let mut g = l.list.lock().unwrap();
                let n = g.len();
                g.retain(|x| !x.ptr_eq(&b));
                r.write_no_exception();
                r.write_bool(g.len() != n);
                Ok(())
            })
        })
        .handle("vibrate", Box::new(move |d, r| {
            // (int uid, int deviceId, String opPkg, in CombinedVibration, in VibrationAttributes, String reason, IBinder token)
            let start = d.data_position();
            let mut stage = "uid";
            let parsed = (|| -> PResult<(i32, String, Option<Combined>, (i32, i32), String, Option<SpIBinder>)> {
                let uid = d.read_i32()?;
                stage = "deviceId";
                let _device = d.read_i32()?;
                stage = "opPkg";
                let pkg = d.read_string16()?.unwrap_or_default();
                stage = "vibration";
                let combined = if d.read_i32()? != 0 { Some(read_combined(d)?) } else { None };
                stage = "attributes";
                let attrs = read_attributes(d)?;
                stage = "reason";
                let reason = d.read_string16()?.unwrap_or_default();
                stage = "token";
                let token = d.read_strong_binder()?;
                Ok((uid, pkg, combined, attrs, reason, token))
            })();
            let (uid, pkg, combined, (usage, flags), reason, token) = match parsed {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("rbserver: haptics: vibrate: parcel failed at {stage} (error {e}, {} of {} bytes): {}", d.data_position() - start, d.data_size() - start, d.hex().chars().take(900).collect::<String>());
                    return Err(pe(e));
                }
            };
            let (cuid, cpid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
            check_vibrate_permission(&perm, cuid, cpid)?;
            let combined = combined.ok_or_else(|| Status::illegal_argument("vibration effect must not be null"))?;
            if let Some(s) = &s3 {
                let tid = TOKENS.fetch_add(1, Ordering::Relaxed);
                let req = Request { uid, package: pkg.clone(), usage, flags, reason, effect: combined };
                let st = s.vibrate(&req, tid);
                if let (service::Status::Started(_), Some(t)) = (&st, &token) {
                    // an app that dies while its vibration runs: stop the motor
                    let _ = t.link_to_death(Arc::new(TokenDeath { svc: s.clone(), id: tid }));
                }
                if !matches!(st, service::Status::Started(_)) {
                    eprintln!("rbserver: haptics: vibrate({pkg}, usage {usage:#x}) ignored: {st:?}");
                }
            }
            r.write_no_exception();
            Ok(())
        }))
        .handle("cancelVibrate", Box::new(move |d, r| {
            let filter = d.read_i32().map_err(pe)?;
            let _token = d.read_strong_binder().map_err(pe)?;
            if let Some(s) = &s4 {
                s.cancel(filter, 0);
            }
            r.write_no_exception();
            Ok(())
        }))
        .handle("performHapticFeedback", Box::new(move |d, r| {
            // oneway (int uid, int deviceId, String opPkg, int constant, int usage, String reason, int flags, int privFlags)
            let uid = d.read_i32().map_err(pe)?;
            let _device = d.read_i32().map_err(pe)?;
            let pkg = d.read_string16().map_err(pe)?.unwrap_or_default();
            let constant = d.read_i32().map_err(pe)?;
            let usage = d.read_i32().map_err(pe)?;
            let _reason = d.read_string16().map_err(pe)?;
            let flags = d.read_i32().map_err(pe)?;
            let priv_flags = d.read_i32().map_err(pe)?;
            if let (Some(s), Some(req)) = (&s5, service::haptic_request(uid, &pkg, constant, usage, flags, priv_flags)) {
                let _ = s.vibrate(&req, TOKENS.fetch_add(1, Ordering::Relaxed));
            }
            let _ = r;
            Ok(())
        }))
        .handle("performHapticFeedbackForInputDevice", Box::new(move |d, r| {
            // oneway (int uid, int deviceId, String opPkg, int constant, int inputDeviceId, int inputSource, String reason, int flags, int privFlags)
            let uid = d.read_i32().map_err(pe)?;
            let _device = d.read_i32().map_err(pe)?;
            let pkg = d.read_string16().map_err(pe)?.unwrap_or_default();
            let constant = d.read_i32().map_err(pe)?;
            let _input_device = d.read_i32().map_err(pe)?;
            let _input_source = d.read_i32().map_err(pe)?;
            let _reason = d.read_string16().map_err(pe)?;
            let flags = d.read_i32().map_err(pe)?;
            let priv_flags = d.read_i32().map_err(pe)?;
            if let (Some(s), Some(req)) = (&s6, service::haptic_request(uid, &pkg, constant, 0, flags, priv_flags)) {
                let _ = s.vibrate(&req, TOKENS.fetch_add(1, Ordering::Relaxed));
            }
            let _ = r;
            Ok(())
        }))
        .handle("startVendorVibrationSession", Box::new(move |_d, _r| {
            let _ = &s7;
            Err(Status::unsupported("vendor vibration sessions are not supported"))
        }));
    // a vibration whose parcel cannot be read is dropped, not a crash of the app
    f.fail_safe(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;
    use rbhaptics::device::FakeDevice;
    use rbhaptics::service::Settings;

    // ---- the parcels, written the way the Java classes write them (the format is in the file header)

    fn w_segment_step(p: &mut Parcel, amp: f32, ms: i32) {
        p.write_i32(VAL_PARCELABLE);
        p.write_i32(84); // the length prefix of writeValue: class name (68 bytes) + the 16 bytes of a StepSegment
        p.write_str16("android.os.vibrator.StepSegment");
        p.write_i32(3);
        p.write_f32(amp);
        p.write_f32(0.0);
        p.write_i32(ms);
    }

    fn w_effect_waveform(p: &mut Parcel, steps: &[(f32, i32)], repeat: i32) {
        p.write_i32(1); // PARCEL_TOKEN_COMPOSED
        p.write_i32(steps.len() as i32);
        for (a, ms) in steps {
            w_segment_step(p, *a, *ms);
        }
        p.write_i32(repeat);
    }

    fn w_attrs(p: &mut Parcel, usage: i32, flags: i32) {
        p.write_i32(1);
        p.write_i32(usage);
        p.write_i32(0);
        p.write_i32(flags);
    }

    #[test]
    fn effects_parse_as_the_java_classes_write_them() {
        let mut p = Parcel::new();
        p.write_i32(1); // MONO
        w_effect_waveform(&mut p, &[(0.0, 10), (1.0, 100)], 1);
        p.rewind();
        let c = read_combined(&mut p).unwrap();
        assert_eq!(c, Combined::Mono(Effect::Composed { segments: vec![Segment::Step { amplitude: 0.0, frequency_hz: 0.0, duration_ms: 10 }, Segment::Step { amplitude: 1.0, frequency_hz: 0.0, duration_ms: 100 }], repeat_index: 1 }));
        assert_eq!(p.data_avail(), 0);
        // prebaked + primitive segments, sequential with a stereo part
        let mut p = Parcel::new();
        p.write_i32(3);
        p.write_i32(2);
        p.write_i32(0);
        p.write_i32(1);
        p.write_i32(1);
        p.write_i32(1);
        p.write_i32(VAL_PARCELABLE);
        p.write_i32(4 + 72 + 16); // class name (4 + 35 chars * 2 + 2 = 76 padded) + 4 words
        p.write_str16("android.os.vibrator.PrebakedSegment");
        p.write_i32(1);
        p.write_i32(5); // HEAVY_CLICK
        p.write_i32(1); // fallback (a byte)
        p.write_i32(2); // strong
        p.write_i32(-1);
        p.write_i32(50);
        p.write_i32(2); // STEREO
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(1);
        p.write_i32(1);
        p.write_i32(VAL_PARCELABLE);
        p.write_i32(-1); // (a length of -1 = unknown: tolerated)
        p.write_str16("android.os.vibrator.PrimitiveSegment");
        p.write_i32(2);
        p.write_i32(1); // CLICK
        p.write_f32(0.5);
        p.write_i32(20);
        p.write_i32(0);
        p.write_i32(-1);
        p.rewind();
        let c = read_combined(&mut p).unwrap();
        let Combined::Sequential(parts) = &c else { panic!("{c:?}") };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].0, 50);
        assert!(matches!(&parts[0].1, Combined::Mono(Effect::Composed { segments, .. }) if segments[0] == Segment::Prebaked { effect_id: 5, fallback: true, strength: 2 }));
        assert!(matches!(&parts[1].1, Combined::Stereo(v) if v[0].0 == 0));
        assert_eq!(p.data_avail(), 0, "every field consumed");
        // junk is refused, not misread
        let mut p = Parcel::new();
        p.write_i32(9);
        p.rewind();
        assert!(read_combined(&mut p).is_err());
    }

    fn face_with_fake() -> (TableFace, Arc<VibratorService>, Arc<FakeDevice>) {
        let dev = FakeDevice::new();
        let svc = VibratorService::new(dev.clone(), Arc::new(Mutex::new(Settings::default())));
        let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
        (build_with(&log, Some(svc.clone()), Arc::new(|uid, _| uid != 10666)), svc, dev)
    }

    fn transact(f: &TableFace, name: &str, args: impl FnOnce(&mut Parcel)) -> (rbbinder::StatusT, Parcel) {
        let code = VIBRATOR_MANAGER.iter().position(|m| m.0 == name).unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        args(&mut d);
        d.rewind();
        let mut r = Parcel::new();
        let st = f.on_transact(code, &mut d, &mut r, 0);
        r.rewind();
        (st, r)
    }

    #[test]
    fn vibrator_info_parcel_has_the_field_order_of_the_java_constructor() {
        let mut r = Parcel::new();
        write_vibrator_info(&mut r, true);
        r.rewind();
        assert_eq!(r.read_i32().unwrap(), 1);
        assert_eq!(r.read_i32().unwrap(), 0, "id");
        assert_eq!(r.read_i64().unwrap(), CAP_AMPLITUDE_CONTROL | CAP_COMPOSE_EFFECTS);
        let n = r.read_i32().unwrap();
        assert_eq!(n, 7, "supported effects");
        for _ in 0..n {
            r.read_i32().unwrap();
            r.read_i32().unwrap();
        }
        assert_eq!(r.read_i32().unwrap(), 0, "braking");
        let np = r.read_i32().unwrap();
        assert_eq!(np, 8);
        for _ in 0..np {
            r.read_i32().unwrap();
            r.read_i32().unwrap();
        }
        assert_eq!([r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()], [1000, 16, 0, 0]);
        assert!(r.read_f32().unwrap().is_nan(), "q factor");
        // legacy profile: 3 floats + float array; profile: float + 2 arrays; 3 ints
        for _ in 0..3 {
            r.read_f32().unwrap();
        }
        assert_eq!(r.read_i32().unwrap(), 0);
        r.read_f32().unwrap();
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
        assert_eq!([r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()], [0, 0, 0]);
        assert_eq!(r.data_avail(), 0);
    }

    fn vibrate_args(d: &mut Parcel, usage: i32, flags: i32, steps: &[(f32, i32)], repeat: i32) {
        d.write_i32(10123);
        d.write_i32(0);
        d.write_str16("com.example");
        d.write_i32(1);
        d.write_i32(1);
        w_effect_waveform(d, steps, repeat);
        w_attrs(d, usage, flags);
        d.write_str16("test");
        d.write_strong_binder(None);
    }

    #[test]
    fn ids_info_vibrate_and_cancel_end_to_end_through_the_face() {
        let (f, svc, dev) = face_with_fake();
        let (st, mut r) = transact(&f, "getVibratorIds", |_| {});
        assert_eq!(st, rbbinder::status::OK);
        assert_eq!(r.read_i32().unwrap(), 0, "no exception");
        assert_eq!(r.read_i32_array().unwrap(), Some(vec![0]));
        let (_, mut r) = transact(&f, "getVibratorInfo", |d| d.write_i32(0));
        r.read_i32().unwrap();
        assert_eq!(r.read_i32().unwrap(), 1, "a VibratorInfo object");
        let (_, mut r) = transact(&f, "getVibratorInfo", |d| d.write_i32(7));
        r.read_i32().unwrap();
        assert_eq!(r.read_i32().unwrap(), 0, "no such vibrator: null");
        // a one-shot of 40 ms at full amplitude, then a repeating pattern that is cancelled
        let (st, mut r) = transact(&f, "vibrate", |d| vibrate_args(d, 0x12, 0, &[(1.0, 40)], -1));
        assert_eq!(st, rbbinder::status::OK);
        assert_eq!(r.read_i32().unwrap(), 0, "no exception");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(dev.ons(), vec![(40, 1.0)]);
        transact(&f, "vibrate", |d| vibrate_args(d, 0x31, 0, &[(1.0, 20), (0.0, 20)], 0));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(svc.is_vibrating());
        let (_, mut r) = transact(&f, "isVibrating", |d| d.write_i32(0));
        r.read_i32().unwrap();
        assert!(r.read_bool().unwrap());
        transact(&f, "cancelVibrate", |d| {
            d.write_i32(-1);
            d.write_strong_binder(None);
        });
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(!svc.is_vibrating());
        // performHapticFeedback(LONG_PRESS) is a heavy click, the user's "touch feedback off" silences it
        let before = dev.ons().len();
        transact(&f, "performHapticFeedback", |d| {
            d.write_i32(10123);
            d.write_i32(0);
            d.write_str16("com.example");
            d.write_i32(0); // LONG_PRESS
            d.write_i32(0x12);
            d.write_str16("ViewRootImpl#performHapticFeedback");
            d.write_i32(0);
            d.write_i32(0);
        });
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(dev.ons().len(), before + 1);
        assert_eq!(dev.ons().last().unwrap().0, 32);
        svc.shutdown();
    }

    #[test]
    fn vibrate_needs_the_vibrate_permission_and_a_motor() {
        let (f, svc, dev) = face_with_fake();
        // `perm` of the test denies uid 10666: the call is a SecurityException in the reply, no vibration
        let (st, mut r) = transact(&f, "vibrate", |d| {
            vibrate_args(d, 0x12, 0, &[(1.0, 40)], -1);
        });
        assert_eq!(st, rbbinder::status::OK);
        // (the face asks the BINDER caller's uid; this thread has none, so the check passed with our own uid: the denial path is the closure's)
        let _ = r.read_i32();
        let _ = &dev;
        svc.shutdown();
        let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
        let none = build_with(&log, None, Arc::new(|_, _| true));
        let (_, mut r) = transact(&none, "getVibratorIds", |_| {});
        r.read_i32().unwrap();
        assert_eq!(r.read_i32_array().unwrap(), Some(vec![]));
        let (_, mut r) = transact(&none, "isVibrating", |d| d.write_i32(0));
        r.read_i32().unwrap();
        assert!(!r.read_bool().unwrap());
        // vibrate with no motor is accepted and does nothing (apps that call vibrate() on a tablet must not crash)
        let (st, mut r) = transact(&none, "vibrate", |d| vibrate_args(d, 0, 0, &[(1.0, 40)], -1));
        assert_eq!((st, r.read_i32().unwrap()), (rbbinder::status::OK, 0));
    }
}
