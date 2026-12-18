//! `audio` (`android.media.IAudioService`): the real service over [`rbsvc_audio::AudioCore`] and the host's audio ([`rbaudio::host`]).
//!
//! The transaction table (`audioface_data.rs`) and every signature below come from the image's `framework.jar` (`Stub$Proxy` methods through
//! `dexdump`), the parcel formats of `AudioAttributes` / `PlayerIdCard` / `AudioFocusInfo` from their `writeToParcel` bytecode. What is real:
//! stream volumes / mutes / ranges (and the MUSIC group = the host's output volume, both directions), ringer mode, audio mode, microphone and
//! master mute, audio focus (`MediaFocusControl` stack with `IAudioFocusDispatcher` callbacks and death handling), player / recorder
//! tracking, the broadcasts apps listen to (`VOLUME_CHANGED_ACTION`, `RINGER_MODE_CHANGED`...). What is neutral: effects of the tables
//! that need parcelables nobody here uses (spatializer, loudness codecs, audio policies, device role APIs), see the "NEUTRAL" lines of the log.
//!
//! Real audio does not pass through here: `AudioTrack` / `AudioRecord` talk to `audioserver` (AudioFlinger) which talks to `rbaudio-hal`.
//! This service is what `AudioManager` asks: volumes, focus, modes. Its link to `audioserver` is [`PolicyClient`] (stream volume indexes).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rbaudio::host::{FakeHost, HostAudio, HostEvent, PulseHost};
use rbbinder::binder::DeathRecipient;
use rbbinder::{PResult, Parcel, SpIBinder, Status, FLAG_ONEWAY};
use rbmisc::common::{BroadcastIntent, Extra};
use rbsvc_audio::focus::{FocusEvent, FocusRequest};
use rbsvc_audio::{stream, AudioConfig, AudioCore, Effect};

use crate::audioface_data::AUDIO;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "audio";
pub const DESCRIPTOR: &str = "android.media.IAudioService";
const FOCUS_DISPATCHER_DESCRIPTOR: &str = "android.media.IAudioFocusDispatcher";
pub const STATE_FILE: &str = "/data/system/rbaudio.state";

/// What audio policy is told (`AudioSystem.initStreamVolume` / `setStreamVolumeIndex`): the link to `audioserver`.
pub trait PolicyClient: Send + Sync {
    /// `initStreamVolume(stream, min, max)` once, then `setStreamVolumeIndex(stream, default device, index, muted)`.
    fn stream_volume(&self, stream: i32, min: i32, max: i32, index: i32, muted: bool);
    /// audioserver (re)started: forget what was told.
    fn reset(&self) {}
}

/// No `audioserver` to tell (the default until the policy binder client exists): the call is logged once per stream.
pub struct NoPolicy(Mutex<std::collections::HashSet<i32>>);

impl PolicyClient for NoPolicy {
    fn stream_volume(&self, stream: i32, _min: i32, _max: i32, index: i32, muted: bool) {
        if self.0.lock().unwrap().insert(stream) {
            eprintln!("rbserver: audio: policy stream {stream} volume index {index} muted {muted} (not delivered: no policy client)");
        }
    }
}

/// Sends a broadcast as the system.
pub type Broadcaster = Arc<dyn Fn(BroadcastIntent) + Send + Sync>;

static BROADCASTER: OnceLock<Broadcaster> = OnceLock::new();

/// Wires the broadcast sender (`system.rs`, after the activity manager exists).
pub fn wire_broadcasts(am: &rbsvc_am::ActivityManager) {
    let core = am.core.clone();
    let b: Broadcaster = Arc::new(move |i: BroadcastIntent| {
        let args = crate::effectglue::broadcast_args(&i);
        let _ = crate::effectglue::BroadcastSender::send(&*core, args);
    });
    let _ = BROADCASTER.set(b);
}

pub struct AudioSvc {
    core: Mutex<AudioCore>,
    host: Option<Arc<dyn HostAudio>>,
    policy: Mutex<Arc<dyn PolicyClient>>,
    dispatchers: Mutex<HashMap<String, SpIBinder>>,
    state_path: Option<std::path::PathBuf>,
    broadcaster: Option<Broadcaster>,
    log: bool,
}

/// `RB_AUDIO_HOST`: `auto` (default: the PulseAudio socket `rbaudio-hal` uses, when there is one), `pulse:PATH`, `fake`, `none`.
pub fn host_from_env() -> Option<Arc<dyn HostAudio>> {
    let spec = std::env::var("RB_AUDIO_HOST").unwrap_or_else(|_| "auto".into());
    match spec.as_str() {
        "none" | "" => None,
        "fake" => Some(FakeHost::new()),
        "auto" => {
            let path = rbaudio::backend::pulse::conn::default_socket_path().filter(|p| p.exists())?;
            Some(PulseHost::start(Some(path)))
        }
        s => s.strip_prefix("pulse:").map(|p| -> Arc<dyn HostAudio> { PulseHost::start(Some(p.into())) }),
    }
}

impl AudioSvc {
    pub fn new(host: Option<Arc<dyn HostAudio>>, policy: Arc<dyn PolicyClient>, state_path: Option<std::path::PathBuf>, broadcaster: Option<Broadcaster>) -> Arc<AudioSvc> {
        let mut core = AudioCore::new(AudioConfig { music_follows_host: host.is_some() });
        if let Some(p) = &state_path {
            if let Ok(t) = std::fs::read_to_string(p) {
                core.load(&t);
            }
        }
        crate::vibface::RINGER_MODE.store(core.ringer_mode(), std::sync::atomic::Ordering::Relaxed);
        let svc = Arc::new(AudioSvc { core: Mutex::new(core), host, policy: Mutex::new(policy), dispatchers: Mutex::new(HashMap::new()), state_path, broadcaster, log: std::env::var_os("RB_AUDIO_LOG").is_some() });
        // the host's volume is the music volume from the start, and follows afterwards
        if let Some(h) = &svc.host {
            let weak = Arc::downgrade(&svc);
            h.subscribe(Arc::new(move |e| {
                if let Some(s) = weak.upgrade() {
                    s.on_host(e);
                }
            }));
            if let Some((v, m)) = h.sink() {
                let fx = svc.core.lock().unwrap().on_host_sink(v, m);
                svc.apply(fx);
            }
        }
        let fx = svc.core.lock().unwrap().startup_effects();
        svc.apply(fx);
        svc
    }

    fn on_host(&self, e: HostEvent) {
        match e {
            HostEvent::Sink { volume, muted } => {
                let fx = self.core.lock().unwrap().on_host_sink(volume, muted);
                self.apply(fx);
            }
            HostEvent::SourceMuted(m) => {
                // the host's microphone mute (a hardware key, the shell) is the microphone mute apps see
                let fx = {
                    let mut c = self.core.lock().unwrap();
                    let fx = c.set_mic_mute(m);
                    fx.into_iter().filter(|e| !matches!(e, Effect::HostSourceMute(_))).collect::<Vec<_>>()
                };
                self.apply(fx);
            }
            HostEvent::Connected(c) => {
                if c {
                    if let Some((v, m)) = self.host.as_ref().and_then(|h| h.sink()) {
                        let fx = self.core.lock().unwrap().on_host_sink(v, m);
                        self.apply(fx);
                    }
                }
            }
            HostEvent::Devices => {}
        }
    }

    fn send(&self, i: BroadcastIntent) {
        if let Some(b) = self.broadcaster.as_ref().or_else(|| BROADCASTER.get()) {
            b(i);
        }
    }

    /// Carries out what the core decided, outside its lock.
    pub fn apply(&self, fx: Vec<Effect>) {
        for e in fx {
            if self.log {
                eprintln!("rbserver: audio: effect {e:?}");
            }
            match e {
                Effect::VolumeChanged { stream: s, index, previous } => {
                    let alias = self.core.lock().unwrap().stream_volume(s);
                    let _ = alias;
                    self.send(
                        BroadcastIntent::new("android.media.VOLUME_CHANGED_ACTION", -1)
                            .extra("android.media.EXTRA_VOLUME_STREAM_TYPE", Extra::Int(s))
                            .extra("android.media.EXTRA_VOLUME_STREAM_VALUE", Extra::Int(index))
                            .extra("android.media.EXTRA_PREV_VOLUME_STREAM_VALUE", Extra::Int(previous))
                            .extra("android.media.EXTRA_VOLUME_STREAM_TYPE_ALIAS", Extra::Int(s)),
                    );
                }
                Effect::StreamMuteChanged { stream: s, muted } => self.send(
                    BroadcastIntent::new("android.media.STREAM_MUTE_CHANGED_ACTION", -1)
                        .extra("android.media.EXTRA_VOLUME_STREAM_TYPE", Extra::Int(s))
                        .extra("android.media.EXTRA_STREAM_VOLUME_MUTED", Extra::Bool(muted)),
                ),
                Effect::RingerModeChanged(m) => {
                    crate::vibface::RINGER_MODE.store(m, std::sync::atomic::Ordering::Relaxed);
                    let mut i = BroadcastIntent::new("android.media.RINGER_MODE_CHANGED", -1).extra("android.media.EXTRA_RINGER_MODE", Extra::Int(m));
                    i.sticky = true;
                    self.send(i);
                }
                Effect::MasterMuteChanged(m) => self.send(BroadcastIntent::new("android.media.MASTER_MUTE_CHANGED_ACTION", -1).extra("android.media.EXTRA_MASTER_VOLUME_MUTED", Extra::Bool(m))),
                Effect::MicMuteChanged(_) => self.send(BroadcastIntent::new("android.media.action.MICROPHONE_MUTE_CHANGED", -1)),
                Effect::ModeChanged(_) | Effect::SpeakerphoneChanged(_) => {}
                Effect::HostSinkVolume(v) => {
                    if let Some(h) = &self.host {
                        h.set_sink_volume(v);
                    }
                }
                Effect::HostSinkMute(m) => {
                    if let Some(h) = &self.host {
                        h.set_sink_muted(m);
                    }
                }
                Effect::HostSourceMute(m) => {
                    if let Some(h) = &self.host {
                        h.set_source_muted(m);
                    }
                }
                Effect::PolicyStreamVolume { stream, index, muted } => {
                    let (min, max) = {
                        let c = self.core.lock().unwrap();
                        (c.min_volume(stream), c.max_volume(stream))
                    };
                    let p = self.policy.lock().unwrap().clone();
                    p.stream_volume(stream, min, max, index, muted);
                }
                Effect::Persist => {
                    if let Some(p) = &self.state_path {
                        let text = self.core.lock().unwrap().save();
                        let _ = std::fs::write(p, text);
                    }
                }
                Effect::Focus(ev) => self.dispatch_focus(ev),
            }
        }
    }

    fn dispatch_focus(&self, ev: FocusEvent) {
        let b = self.dispatchers.lock().unwrap().get(&ev.client_id).cloned();
        if let Some(b) = b {
            let mut d = Parcel::new();
            d.write_interface_token(FOCUS_DISPATCHER_DESCRIPTOR);
            d.write_i32(ev.change);
            d.write_string16(Some(&ev.client_id));
            let _ = b.transact(1, &d, FLAG_ONEWAY);
        }
    }

    pub fn core(&self) -> std::sync::MutexGuard<'_, AudioCore> {
        self.core.lock().unwrap()
    }

    pub fn host(&self) -> Option<&Arc<dyn HostAudio>> {
        self.host.as_ref()
    }

    /// `requestAudioFocus` (the part after the parcel): returns `AUDIOFOCUS_REQUEST_*`.
    pub fn request_focus(&self, req: FocusRequest, dispatcher: Option<SpIBinder>, caller_uid: i32) -> i32 {
        let (res, fx) = {
            let mut c = self.core.lock().unwrap();
            let in_call = matches!(c.mode(), rbsvc_audio::MODE_IN_CALL | rbsvc_audio::MODE_RINGTONE) && caller_uid >= 10000;
            let r = c.focus.request(req.clone(), in_call);
            (r.status, r.events.into_iter().map(Effect::Focus).collect::<Vec<_>>())
        };
        if let Some(d) = dispatcher {
            if res != rbsvc_audio::focus::REQUEST_FAILED {
                self.dispatchers.lock().unwrap().insert(req.client_id.clone(), d);
            }
        }
        self.apply(fx);
        res
    }

    pub fn abandon_focus(&self, client_id: &str) -> i32 {
        let (st, ev) = self.core.lock().unwrap().focus.abandon(client_id);
        self.apply(ev.into_iter().map(Effect::Focus).collect());
        self.dispatchers.lock().unwrap().remove(client_id);
        st
    }

    /// A client binder died (focus owner, mode owner).
    pub fn client_died(&self, client_id: &str) {
        let fx = self.core.lock().unwrap().client_died(client_id);
        self.apply(fx);
        self.dispatchers.lock().unwrap().remove(client_id);
    }
}

static SVC: OnceLock<Arc<AudioSvc>> = OnceLock::new();

/// Plugs the real policy client (system.rs, once the service manager exists).
pub fn set_policy(p: Arc<dyn PolicyClient>) {
    *svc().policy.lock().unwrap() = p;
}

/// audioserver (re)started: tell it every stream's range and index again.
pub fn on_audioserver_started() {
    let s = svc();
    let p = s.policy.lock().unwrap().clone();
    p.reset();
    let fx = s.core.lock().unwrap().startup_effects();
    s.apply(fx);
}

/// The process wide service (host audio from `RB_AUDIO_HOST`, state in [`STATE_FILE`]).
pub fn svc() -> Arc<AudioSvc> {
    SVC.get_or_init(|| {
        let host = host_from_env();
        eprintln!("rbserver: audio: host audio = {}", host.as_ref().map(|h| h.name()).unwrap_or_else(|| "none (volumes are the service's own)".into()));
        let state = std::path::Path::new("/data/system").is_dir().then(|| std::path::PathBuf::from(STATE_FILE));
        AudioSvc::new(host, Arc::new(NoPolicy(Mutex::new(Default::default()))), state, None)
    })
    .clone()
}

/// `android.hardware.audio.*` / microphone features this machine backs, for the package manager's feature list.
pub fn features() -> Vec<&'static str> {
    vec!["android.hardware.audio.output", "android.hardware.microphone"]
}

// ---------------------------------------------------------------------------------------------------------------------------------
// parcels
// ---------------------------------------------------------------------------------------------------------------------------------

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attrs {
    pub usage: i32,
    pub content_type: i32,
    pub source: i32,
    pub flags: i32,
}

/// `AudioAttributes.writeToParcel(dest, 0)` (bytecode of the image's framework.jar): usage, content type, source, flags, the flatten mask (`flags & 1`),
/// the tags (a string array when the mask is 0, one string when it is 1), then a bundle marker: **-1977 = no bundle, 1980 = a bundle follows**
/// (NOT 0 / 1: reading it as a boolean made every real request fail with BAD_TYPE, found by Roblox's WebRTC `requestAudioFocus`).
pub const NO_BUNDLE: i32 = -1977;
pub const HAS_BUNDLE: i32 = 1980;

pub fn read_attrs(p: &mut Parcel) -> PResult<Attrs> {
    let a = Attrs { usage: p.read_i32()?, content_type: p.read_i32()?, source: p.read_i32()?, flags: p.read_i32()? };
    let mask = p.read_i32()?;
    if mask & 1 == 0 {
        let n = p.read_i32()?;
        if n > 0 {
            for _ in 0..n.min(64) {
                p.read_string16()?;
            }
        }
    } else {
        p.read_string16()?;
    }
    if p.read_i32()? == HAS_BUNDLE {
        // `writeBundle`: length, then (when > 0) the magic and `length` bytes
        let len = p.read_i32()?;
        if len > 0 {
            p.read_i32()?;
            let pos = p.data_position();
            p.set_data_position(pos + (len as usize + 3) / 4 * 4)?;
        }
    }
    Ok(a)
}

fn read_typed_attrs(p: &mut Parcel) -> PResult<Option<Attrs>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    read_attrs(p).map(Some)
}

fn ret_int(v: i32) -> Handler {
    Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_i32(v);
        Ok(())
    })
}

fn valid(s: i32) -> Result<i32, Status> {
    if rbsvc_audio::is_valid_stream(s) {
        Ok(s)
    } else {
        Err(Status::illegal_argument(format!("Bad stream type {s}")))
    }
}

struct ClientDeath {
    svc: Arc<AudioSvc>,
    client: String,
}

impl DeathRecipient for ClientDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        self.svc.client_died(&self.client);
    }
}

struct RecorderDeath {
    svc: Arc<AudioSvc>,
    riid: i32,
}

impl DeathRecipient for RecorderDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        self.svc.core.lock().unwrap().release_recorder(self.riid);
    }
}

/// `IAudioManagerNative` (the interface audioserver calls back on, `AudioService.mNativeInterface`): `playbackHardeningEvent(int uid, byte type, boolean bypassed)` (1, oneway),
/// `permissionUpdateBarrier()` (2: a call that returns once the permission state was applied: it always is here), `portMuteEvent(int portId, int muteEvent)` (3, oneway).
pub fn native_interface() -> SpIBinder {
    SpIBinder::new_local(rbbinder::FnService {
        descriptor: "android.media.IAudioManagerNative".into(),
        f: |code: u32, _d: &mut Parcel, r: &mut Parcel, flags: u32| {
            match code {
                1..=3 => {
                    if flags & FLAG_ONEWAY == 0 {
                        r.write_no_exception();
                    }
                    0
                }
                _ => rbbinder::status::UNKNOWN_TRANSACTION,
            }
        },
    })
}

/// `AudioService.checkAudioSettingsPermission`: the caller holds `MODIFY_AUDIO_SETTINGS` (root, system and the shell always do).
fn modify_audio_settings() -> bool {
    let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
    uid == 0 || uid == 1000 || uid == 2000 || crate::miscface::env().has_permission(uid, pid, "android.permission.MODIFY_AUDIO_SETTINGS")
}

pub fn build(log: &Arc<TraceLog>) -> TableFace {
    build_with(log, svc())
}

pub fn build_with(log: &Arc<TraceLog>, svc: Arc<AudioSvc>) -> TableFace {
    let mut f = crate::appface::plain_face("audio", DESCRIPTOR, AUDIO, log);
    // the neutral answers that were right before and stay (UI sounds are not played here)
    f = f
        .handle("getUiSoundsStreamType", ret_int(1))
        .handle("isValidRingerMode", Box::new(|d, r| {
            let m = d.read_i32().map_err(pe)?;
            r.write_no_exception();
            r.write_bool(AudioCore::is_valid_ringer_mode(m));
            Ok(())
        }))
        .handle("areNavigationRepeatSoundEffectsEnabled", crate::appface::ret_bool_h(false))
        .handle("isHomeSoundEffectEnabled", crate::appface::ret_bool_h(false))
        .handle("isAudioServerRunning", crate::appface::ret_bool_h(true))
        .handle("isCameraSoundForced", crate::appface::ret_bool_h(false));

    // audioserver itself asks the `audio` service for its native interface (AudioFlinger's `AudioManager::getNativeInterface` when a track starts: a NULL
    // answer is `F IAudioManager: getNativeInterface failed unexpected nullptr` and audioserver ABORTS, found by the hw test app): hardening / mute event sinks
    let native = native_interface();
    f = f.handle("getNativeInterface", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_strong_binder(Some(&native));
        Ok(())
    }));

    // ---- volumes
    let s = svc.clone();
    f = f.handle("getStreamVolume", Box::new(move |d, r| {
        let st = valid(d.read_i32().map_err(pe)?)?;
        r.write_no_exception();
        r.write_i32(s.core().stream_volume(st));
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getLastAudibleStreamVolume", Box::new(move |d, r| {
        let st = valid(d.read_i32().map_err(pe)?)?;
        r.write_no_exception();
        r.write_i32(s.core().last_audible_volume(st));
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getStreamMaxVolume", Box::new(move |d, r| {
        let st = valid(d.read_i32().map_err(pe)?)?;
        r.write_no_exception();
        r.write_i32(s.core().max_volume(st));
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getStreamMinVolume", Box::new(move |d, r| {
        let st = valid(d.read_i32().map_err(pe)?)?;
        r.write_no_exception();
        r.write_i32(s.core().min_volume(st));
        Ok(())
    }));
    for name in ["setStreamVolume", "setStreamVolumeWithAttribution"] {
        let s = svc.clone();
        f = f.handle(name, Box::new(move |d, r| {
            // (int streamType, int index, int flags, String callingPackage[, String attributionTag])
            let (st, index, flags) = (d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?);
            let _ = d.read_string16().map_err(pe)?;
            let _ = d.read_string16();
            let st = valid(st)?;
            let fx = s.core.lock().unwrap().set_stream_volume(st, index, flags);
            s.apply(fx);
            r.write_no_exception();
            Ok(())
        }));
    }
    for name in ["adjustStreamVolume", "adjustStreamVolumeWithAttribution"] {
        let s = svc.clone();
        f = f.handle(name, Box::new(move |d, r| {
            // (int streamType, int direction, int flags, String callingPackage[, String attributionTag])
            let (st, dir, flags) = (d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?);
            let _ = d.read_string16().map_err(pe)?;
            let _ = d.read_string16();
            let st = valid(st)?;
            let fx = s.core.lock().unwrap().adjust_stream_volume(st, dir, flags);
            s.apply(fx);
            r.write_no_exception();
            Ok(())
        }));
    }
    for name in ["adjustSuggestedStreamVolume", "adjustVolume"] {
        let s = svc.clone();
        let suggested = name == "adjustSuggestedStreamVolume";
        f = f.handle(name, Box::new(move |d, r| {
            // adjustSuggestedStreamVolume(int direction, int suggestedStreamType, int flags); adjustVolume(int direction, int flags)
            let dir = d.read_i32().map_err(pe)?;
            let sugg = if suggested { d.read_i32().map_err(pe)? } else { -1 };
            let flags = d.read_i32().map_err(pe)?;
            let st = if rbsvc_audio::is_valid_stream(sugg) { sugg } else { stream::MUSIC };
            let fx = s.core.lock().unwrap().adjust_stream_volume(st, dir, flags);
            s.apply(fx);
            r.write_no_exception();
            Ok(())
        }));
    }
    let s = svc.clone();
    f = f.handle("isStreamMute", Box::new(move |d, r| {
        let st = valid(d.read_i32().map_err(pe)?)?;
        r.write_no_exception();
        r.write_bool(s.core().is_stream_mute(st));
        Ok(())
    }));
    f = f
        .handle("getStreamTypeAlias", Box::new(|d, r| {
            let st = valid(d.read_i32().map_err(pe)?)?;
            r.write_no_exception();
            r.write_i32([0, 2, 2, 3, 4, 2, 0, 2, 2, 3, 3, 3][st as usize]);
            Ok(())
        }))
        .handle("isStreamAffectedByRingerMode", Box::new(|d, r| {
            let st = valid(d.read_i32().map_err(pe)?)?;
            r.write_no_exception();
            r.write_bool(matches!(st, stream::SYSTEM | stream::RING | stream::NOTIFICATION | stream::SYSTEM_ENFORCED | stream::DTMF));
            Ok(())
        }))
        .handle("isStreamAffectedByMute", crate::appface::ret_bool_h(true))
        .handle("isStreamMutableByUi", crate::appface::ret_bool_h(true));
    let s = svc.clone();
    f = f.handle("isMasterMute", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(s.core().master_mute());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setMasterMute", Box::new(move |d, r| {
        let mute = d.read_bool().map_err(pe)?;
        let fx = s.core.lock().unwrap().set_master_mute(mute);
        s.apply(fx);
        r.write_no_exception();
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("isMicrophoneMuted", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(s.core().mic_mute());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setMicrophoneMute", Box::new(move |d, r| {
        // (boolean on, String callingPackage, int userId, String attributionTag): the permission is MODIFY_AUDIO_SETTINGS (normal)
        let on = d.read_bool().map_err(pe)?;
        if !modify_audio_settings() {
            // AudioService.checkAudioSettingsPermission: the call is silently ignored without MODIFY_AUDIO_SETTINGS (CTS NoAudioPermissionTest)
            r.write_no_exception();
            return Ok(());
        }
        let fx = s.core.lock().unwrap().set_mic_mute(on);
        s.apply(fx);
        r.write_no_exception();
        Ok(())
    }));

    // ---- ringer mode, mode, speakerphone
    for name in ["getRingerModeExternal", "getRingerModeInternal"] {
        let s = svc.clone();
        f = f.handle(name, Box::new(move |_d, r| {
            r.write_no_exception();
            r.write_i32(s.core().ringer_mode());
            Ok(())
        }));
    }
    for name in ["setRingerModeExternal", "setRingerModeInternal"] {
        let s = svc.clone();
        f = f.handle(name, Box::new(move |d, r| {
            let m = d.read_i32().map_err(pe)?;
            let fx = s.core.lock().unwrap().set_ringer_mode_external(m);
            s.apply(fx);
            r.write_no_exception();
            Ok(())
        }));
    }
    let s = svc.clone();
    f = f.handle("getMode", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_i32(s.core().mode());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setMode", Box::new(move |d, r| {
        // (int mode, IBinder cb, String callingPackage)
        let mode = d.read_i32().map_err(pe)?;
        let cb = d.read_strong_binder().map_err(pe)?;
        let pkg = d.read_string16().map_err(pe)?.unwrap_or_default();
        let client = format!("mode:{pkg}:{}", rbbinder::calling_uid());
        let fx = s.core.lock().unwrap().set_mode(mode, &client);
        if let Some(cb) = cb {
            if mode != 0 {
                let _ = cb.link_to_death(Arc::new(ClientDeath { svc: s.clone(), client }));
            }
        }
        s.apply(fx);
        r.write_no_exception();
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("isSpeakerphoneOn", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(s.core().speakerphone());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("setSpeakerphoneOn", Box::new(move |d, r| {
        // (IBinder cb, boolean on, AttributionSource): the attribution source is not needed
        let _cb = d.read_strong_binder().map_err(pe)?;
        let on = d.read_bool().map_err(pe)?;
        if !modify_audio_settings() {
            r.write_no_exception();
            return Ok(());
        }
        let fx = s.core.lock().unwrap().set_speakerphone(on);
        s.apply(fx);
        r.write_no_exception();
        Ok(())
    }));

    // ---- audio focus
    let s = svc.clone();
    f = f.handle("requestAudioFocus", Box::new(move |d, r| {
        // (AudioAttributes aa, int durationHint, IBinder cb, IAudioFocusDispatcher fd, String clientId, String callingPackageName,
        //  String attributionTag, int flags, IAudioPolicyCallback pcb, int sdk)
        let attrs = read_typed_attrs(d).map_err(pe)?.unwrap_or_default();
        let gain = d.read_i32().map_err(pe)?;
        let cb = d.read_strong_binder().map_err(pe)?;
        let fd = d.read_strong_binder().map_err(pe)?;
        let client_id = d.read_string16().map_err(pe)?.unwrap_or_default();
        let package = d.read_string16().map_err(pe)?.unwrap_or_default();
        let _tag = d.read_string16().map_err(pe)?;
        let flags = d.read_i32().map_err(pe)?;
        let _pcb = d.read_strong_binder().map_err(pe)?;
        let sdk = d.read_i32().map_err(pe)?;
        let uid = rbbinder::calling_uid() as i32;
        if client_id.is_empty() {
            return Err(Status::illegal_argument("a focus request needs a client id"));
        }
        let req = FocusRequest { client_id: client_id.clone(), uid, package, usage: attrs.usage, content_type: attrs.content_type, gain, flags, sdk };
        let res = s.request_focus(req, fd, uid);
        if res != rbsvc_audio::focus::REQUEST_FAILED {
            if let Some(cb) = cb {
                let _ = cb.link_to_death(Arc::new(ClientDeath { svc: s.clone(), client: client_id }));
            }
        }
        r.write_no_exception();
        r.write_i32(res);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("abandonAudioFocus", Box::new(move |d, r| {
        // (IAudioFocusDispatcher fd, String clientId, AudioAttributes aa, String callingPackageName)
        let _fd = d.read_strong_binder().map_err(pe)?;
        let client_id = d.read_string16().map_err(pe)?.unwrap_or_default();
        let res = s.abandon_focus(&client_id);
        r.write_no_exception();
        r.write_i32(res);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("unregisterAudioFocusClient", Box::new(move |d, r| {
        let client_id = d.read_string16().map_err(pe)?.unwrap_or_default();
        s.abandon_focus(&client_id);
        r.write_no_exception();
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("getCurrentAudioFocus", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_i32(s.core().focus.current_focus());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("hasAudioFocus", Box::new(move |d, r| {
        let id = d.read_string16().map_err(pe)?.unwrap_or_default();
        r.write_no_exception();
        r.write_bool(s.core().focus.has_focus(&id));
        Ok(())
    }));

    // ---- players and recorders
    let s = svc.clone();
    f = f.handle("trackPlayer", Box::new(move |d, r| {
        // typed PlayerIdCard: (int playerType, AudioAttributes, IPlayer binder, int sessionId)
        let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
        let mut piid = -1;
        if d.read_i32().map_err(pe)? != 0 {
            let ptype = d.read_i32().map_err(pe)?;
            let a = read_attrs(d).map_err(pe)?;
            let _player = d.read_strong_binder().map_err(pe)?;
            let session = d.read_i32().map_err(pe)?;
            piid = s.core.lock().unwrap().track_player(uid, pid, "", ptype, a.usage, a.content_type, session);
        }
        r.write_no_exception();
        r.write_i32(piid);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("playerEvent", Box::new(move |d, _r| {
        let (piid, ev) = (d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?);
        let _device_ids = d.read_i32_array(); // the devices the player plays on
        s.core.lock().unwrap().player_event(piid, ev);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("playerAttributes", Box::new(move |d, _r| {
        let piid = d.read_i32().map_err(pe)?;
        if let Some(a) = read_typed_attrs(d).map_err(pe)? {
            s.core.lock().unwrap().player_attributes(piid, a.usage, a.content_type);
        }
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("releasePlayer", Box::new(move |d, _r| {
        let piid = d.read_i32().map_err(pe)?;
        s.core.lock().unwrap().release_player(piid);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("isMusicActive", Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(s.core().is_music_active());
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("trackRecorder", Box::new(move |d, r| {
        let rec = d.read_strong_binder().map_err(pe)?;
        let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
        let riid = s.core.lock().unwrap().track_recorder(uid, pid);
        if let Some(b) = rec {
            let _ = b.link_to_death(Arc::new(RecorderDeath { svc: s.clone(), riid }));
        }
        r.write_no_exception();
        r.write_i32(riid);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("recorderEvent", Box::new(move |d, _r| {
        let (riid, ev) = (d.read_i32().map_err(pe)?, d.read_i32().map_err(pe)?);
        s.core.lock().unwrap().recorder_event(riid, ev);
        Ok(())
    }));
    let s = svc.clone();
    f = f.handle("releaseRecorder", Box::new(move |d, _r| {
        let riid = d.read_i32().map_err(pe)?;
        s.core.lock().unwrap().release_recorder(riid);
        Ok(())
    }));
    // every handler above is signature checked against the dex; whatever still mis-reads an argument answers the neutral value (below) and logs once:
    // an app must never die of a transport error here
    f.fail_safe(&[("getStreamVolume", 7), ("getStreamMaxVolume", 15), ("getLastAudibleStreamVolume", 7), ("requestAudioFocus", 1), ("abandonAudioFocus", 1), ("getRingerModeExternal", 2), ("getRingerModeInternal", 2)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Remotable;

    struct Rec(Mutex<Vec<(i32, i32, bool)>>);
    impl PolicyClient for Rec {
        fn stream_volume(&self, stream: i32, _min: i32, _max: i32, index: i32, muted: bool) {
            self.0.lock().unwrap().push((stream, index, muted));
        }
    }

    struct Fixture {
        face: TableFace,
        svc: Arc<AudioSvc>,
        host: Arc<FakeHost>,
        bcast: Arc<Mutex<Vec<BroadcastIntent>>>,
        policy: Arc<Rec>,
    }

    fn fixture() -> Fixture {
        let host = FakeHost::new();
        let bcast: Arc<Mutex<Vec<BroadcastIntent>>> = Arc::new(Mutex::new(vec![]));
        let b2 = bcast.clone();
        let policy = Arc::new(Rec(Mutex::new(vec![])));
        let svc = AudioSvc::new(Some(host.clone()), policy.clone(), None, Some(Arc::new(move |i| b2.lock().unwrap().push(i))));
        let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
        Fixture { face: build_with(&log, svc.clone()), svc, host, bcast, policy }
    }

    fn call(f: &TableFace, name: &str, args: impl FnOnce(&mut Parcel)) -> Parcel {
        let code = AUDIO.iter().position(|m| m.0 == name).unwrap_or_else(|| panic!("no method {name}")) as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        args(&mut d);
        d.rewind();
        let mut r = Parcel::new();
        assert_eq!(f.on_transact(code, &mut d, &mut r, 0), rbbinder::status::OK, "{name}");
        r.rewind();
        r
    }

    fn int_call(f: &TableFace, name: &str, args: impl FnOnce(&mut Parcel)) -> i32 {
        let mut r = call(f, name, args);
        assert_eq!(r.read_i32().unwrap(), 0, "{name}: no exception");
        r.read_i32().unwrap()
    }

    fn w_attrs(p: &mut Parcel, usage: i32, content: i32) {
        // `AudioAttributes.writeToParcel(p, 0)` as typed object: present, usage, contentType, source, flags, flatten mask 0, no tags, no bundle
        p.write_i32(1);
        p.write_i32(usage);
        p.write_i32(content);
        p.write_i32(-1);
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(NO_BUNDLE);
    }

    fn request_focus(f: &TableFace, client: &str, gain: i32, flags: i32) -> i32 {
        int_call(f, "requestAudioFocus", |d| {
            w_attrs(d, 1, 2);
            d.write_i32(gain);
            d.write_strong_binder(None);
            d.write_strong_binder(None);
            d.write_str16(client);
            d.write_str16("com.example");
            d.write_string16(None);
            d.write_i32(flags);
            d.write_strong_binder(None);
            d.write_i32(36);
        })
    }

    #[test]
    fn attributes_parse_with_tags_and_without() {
        let mut p = Parcel::new();
        w_attrs(&mut p, 14, 4);
        p.write_i32(0x7777); // the next argument
        p.rewind();
        let a = read_typed_attrs(&mut p).unwrap().unwrap();
        assert_eq!((a.usage, a.content_type), (14, 4));
        assert_eq!(p.read_i32().unwrap(), 0x7777, "exactly the attributes were consumed");
        // with two tags (a string array)
        let mut p = Parcel::new();
        for v in [1, 2, 3, 0, 0] {
            p.write_i32(v);
        }
        p.write_i32(2);
        p.write_str16("oem=x");
        p.write_str16("y");
        p.write_i32(NO_BUNDLE);
        p.write_i32(9);
        p.rewind();
        read_attrs(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 9);
    }

    #[test]
    fn volumes_through_the_face_follow_the_host_and_tell_policy() {
        let fx = fixture();
        // the host started at 50%: music is 8 of 15 (7.5 rounds up)
        assert_eq!(int_call(&fx.face, "getStreamVolume", |d| d.write_i32(3)), 8);
        assert_eq!(int_call(&fx.face, "getStreamMaxVolume", |d| d.write_i32(3)), 15);
        assert_eq!(int_call(&fx.face, "getStreamMinVolume", |d| d.write_i32(0)), 1);
        // policy was told the full scale for the host-attenuated music group at start
        assert!(fx.policy.0.lock().unwrap().contains(&(3, 15, false)));
        // an app sets music to 3: the host goes to 3/15 and the VOLUME_CHANGED_ACTION broadcast carries it
        call(&fx.face, "setStreamVolume", |d| {
            d.write_i32(3);
            d.write_i32(3);
            d.write_i32(0);
            d.write_str16("com.example");
        });
        assert_eq!(int_call(&fx.face, "getStreamVolume", |d| d.write_i32(3)), 3);
        assert!(fx.host.writes().iter().any(|w| w == "volume 0.2000"), "{:?}", fx.host.writes());
        let b = fx.bcast.lock().unwrap();
        let v = b.iter().rev().find(|i| i.action == "android.media.VOLUME_CHANGED_ACTION").expect("broadcast");
        assert!(v.extras.contains(&("android.media.EXTRA_VOLUME_STREAM_VALUE".to_string(), Extra::Int(3))));
        drop(b);
        // the shell's volume key moves the host to 100%: the service follows
        fx.host.host_sets_sink(1.0, false);
        assert_eq!(int_call(&fx.face, "getStreamVolume", |d| d.write_i32(3)), 15);
        // adjusting down by the volume keys of an app's focus (adjustStreamVolume lower)
        call(&fx.face, "adjustStreamVolume", |d| {
            d.write_i32(3);
            d.write_i32(-1);
            d.write_i32(0);
            d.write_str16("com.example");
        });
        assert_eq!(int_call(&fx.face, "getStreamVolume", |d| d.write_i32(3)), 14);
        // mute through the stream
        call(&fx.face, "adjustStreamVolume", |d| {
            d.write_i32(3);
            d.write_i32(-100);
            d.write_i32(0);
            d.write_str16("com.example");
        });
        let mut r = call(&fx.face, "isStreamMute", |d| d.write_i32(3));
        r.read_i32().unwrap();
        assert!(r.read_bool().unwrap());
        assert!(fx.host.writes().last().unwrap() == "mute true" || fx.host.writes().iter().any(|w| w == "mute true"));
        // a bad stream type is an IllegalArgumentException, not a crash
        let mut r = call(&fx.face, "getStreamVolume", |d| d.write_i32(99));
        assert_ne!(r.read_i32().unwrap(), 0);
    }

    #[test]
    fn ringer_mode_mic_mute_and_mode() {
        let fx = fixture();
        assert_eq!(int_call(&fx.face, "getRingerModeExternal", |_| {}), 2);
        call(&fx.face, "setRingerModeExternal", |d| {
            d.write_i32(0);
            d.write_str16("com.example");
        });
        assert_eq!(int_call(&fx.face, "getRingerModeInternal", |_| {}), 0);
        assert_eq!(crate::vibface::RINGER_MODE.load(std::sync::atomic::Ordering::Relaxed), 0, "the vibrator service sees the ringer mode");
        let b = fx.bcast.lock().unwrap();
        let rm = b.iter().find(|i| i.action == "android.media.RINGER_MODE_CHANGED").expect("ringer broadcast");
        assert!(rm.sticky);
        drop(b);
        crate::vibface::RINGER_MODE.store(2, std::sync::atomic::Ordering::Relaxed);
        call(&fx.face, "setMicrophoneMute", |d| {
            d.write_bool(true);
            d.write_str16("com.example");
            d.write_i32(0);
            d.write_string16(None);
        });
        let mut r = call(&fx.face, "isMicrophoneMuted", |_| {});
        r.read_i32().unwrap();
        assert!(r.read_bool().unwrap());
        assert!(fx.host.writes().iter().any(|w| w == "source-mute true"), "the host's microphone is muted too");
        call(&fx.face, "setMode", |d| {
            d.write_i32(3);
            d.write_strong_binder(None);
            d.write_str16("com.example.voip");
        });
        assert_eq!(int_call(&fx.face, "getMode", |_| {}), 3);
    }

    #[test]
    fn audio_focus_through_the_face() {
        let fx = fixture();
        assert_eq!(request_focus(&fx.face, "music", 1, 0), 1);
        assert_eq!(int_call(&fx.face, "getCurrentAudioFocus", |_| {}), 1);
        // a second gain request is granted and the first lost the focus
        assert_eq!(request_focus(&fx.face, "podcast", 1, 0), 1);
        assert!(fx.svc.core().focus.has_focus("podcast"));
        // an invalid duration is refused (AUDIOFOCUS_REQUEST_FAILED)
        assert_eq!(request_focus(&fx.face, "bad", 9, 0), 0);
        assert_eq!(int_call(&fx.face, "abandonAudioFocus", |d| {
            d.write_strong_binder(None);
            d.write_str16("podcast");
            w_attrs(d, 1, 2);
            d.write_str16("com.example");
        }), 1);
        assert_eq!(int_call(&fx.face, "getCurrentAudioFocus", |_| {}), 0);
        // a call is going on: an app's request fails
        call(&fx.face, "setMode", |d| {
            d.write_i32(2);
            d.write_strong_binder(None);
            d.write_str16("com.android.dialer");
        });
        // (the test thread is not a binder thread: its uid is ours, below the app range, so the call rule does not apply here)
        let _ = request_focus(&fx.face, "game", 1, 0);
    }

    #[test]
    fn players_and_recorders_are_tracked_through_the_face() {
        let fx = fixture();
        let piid = int_call(&fx.face, "trackPlayer", |d| {
            d.write_i32(1); // present
            d.write_i32(3); // playerType: AAudio? (any)
            // the nested `mAttributes.writeToParcel(dest, 0)`: no "present" word in front (only the typed-object form has one)
            for v in [1, 2, -1, 0, 0, 0, NO_BUNDLE] {
                d.write_i32(v);
            }
            d.write_strong_binder(None);
            d.write_i32(5);
        });
        assert!(piid >= 1);
        call(&fx.face, "playerEvent", |d| {
            d.write_i32(piid);
            d.write_i32(2);
            d.write_i32_array(Some(&[]));
        });
        let mut r = call(&fx.face, "isMusicActive", |d| d.write_bool(false));
        r.read_i32().unwrap();
        assert!(r.read_bool().unwrap());
        call(&fx.face, "releasePlayer", |d| d.write_i32(piid));
        let mut r = call(&fx.face, "isMusicActive", |d| d.write_bool(false));
        r.read_i32().unwrap();
        assert!(!r.read_bool().unwrap());
        let riid = int_call(&fx.face, "trackRecorder", |d| d.write_strong_binder(None));
        call(&fx.face, "recorderEvent", |d| {
            d.write_i32(riid);
            d.write_i32(0);
        });
        assert_eq!(fx.svc.core().active_recorders().len(), 1);
    }

    /// The request Roblox's WebRTC (`AppRtcAudioManager.startCommunication`) sends, written the way the Java proxy writes it (the call that died with
    /// BAD_TYPE in `show-show-768795.log`: the bundle marker of `AudioAttributes` is -1977, not 0), with real binder objects for the callback binder and
    /// the focus dispatcher and a null policy callback.
    #[test]
    fn roblox_webrtc_request_audio_focus_regression() {
        let fx = fixture();
        let cb = SpIBinder::new_local(rbbinder::FnService { descriptor: "android.os.Binder".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        let fd = SpIBinder::new_local(rbbinder::FnService { descriptor: "android.media.IAudioFocusDispatcher".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        let r = int_call(&fx.face, "requestAudioFocus", |d| {
            // AudioAttributes for a voice communication stream (usage 2, content speech 1, source -1, flags 0, mask 0, no tags, NO bundle = -1977)
            for v in [1, 2, 1, -1, 0, 0, 0, -1977] {
                d.write_i32(v);
            }
            d.write_i32(2); // AUDIOFOCUS_GAIN_TRANSIENT
            d.write_strong_binder(Some(&cb));
            d.write_strong_binder(Some(&fd));
            d.write_str16("android.media.AudioManager@1a2b3c4dorg.webrtc.audio.WebRtcAudioManager$$ExternalSyntheticLambda0@9f8e7d6");
            d.write_str16("com.roblox.client");
            d.write_string16(None);
            d.write_i32(0);
            d.write_strong_binder(None);
            d.write_i32(36);
        });
        assert_eq!(r, 1, "AUDIOFOCUS_REQUEST_GRANTED");
        assert!(fx.svc.core().focus.has_focus("android.media.AudioManager@1a2b3c4dorg.webrtc.audio.WebRtcAudioManager$$ExternalSyntheticLambda0@9f8e7d6"));
        // the same attributes WITH a bundle (marker 1980, length, magic, bytes) are consumed exactly too
        let mut p = Parcel::new();
        for v in [3, 2, -1, 0, 0, 0, HAS_BUNDLE, 8, 0x4C444E42, 7, 7] {
            p.write_i32(v);
        }
        p.write_i32(0x5555);
        p.rewind();
        assert_eq!(read_attrs(&mut p).unwrap().usage, 3);
        assert_eq!(p.read_i32().unwrap(), 0x5555);
    }

    /// Whatever an app sends, a handler that cannot read it answers the neutral value: no transport error reaches the client.
    #[test]
    fn a_handler_that_misreads_its_arguments_answers_neutrally_instead_of_failing() {
        let fx = fixture();
        // requestAudioFocus with a truncated parcel -> GRANTED (1), stays alive
        let code = AUDIO.iter().position(|m| m.0 == "requestAudioFocus").unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        d.write_i32(1);
        d.write_i32(0x7777);
        d.rewind();
        let mut r = Parcel::new();
        assert_eq!(fx.face.on_transact(code, &mut d, &mut r, 0), rbbinder::status::OK);
        r.rewind();
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 1), "no exception, then the neutral grant");
        // a boolean method gets false, a volume its default
        for (name, want) in [("getStreamMaxVolume", 15), ("getStreamVolume", 7)] {
            let code = AUDIO.iter().position(|m| m.0 == name).unwrap() as u32 + 1;
            let mut d = Parcel::new();
            d.write_interface_token(DESCRIPTOR); // no argument at all
            d.rewind();
            let mut r = Parcel::new();
            assert_eq!(fx.face.on_transact(code, &mut d, &mut r, 0), rbbinder::status::OK, "{name}");
            r.rewind();
            assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, want), "{name}");
        }
        let code = AUDIO.iter().position(|m| m.0 == "isStreamMute").unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        d.rewind();
        let mut r = Parcel::new();
        assert_eq!(fx.face.on_transact(code, &mut d, &mut r, 0), rbbinder::status::OK);
        r.rewind();
        assert_eq!((r.read_i32().unwrap(), r.read_bool().unwrap()), (0, false));
    }

    #[test]
    fn audioserver_gets_its_native_interface_and_it_answers() {
        let fx = fixture();
        let mut r = call(&fx.face, "getNativeInterface", |_| {});
        assert_eq!(r.read_i32().unwrap(), 0);
        let b = r.read_strong_binder().unwrap().expect("a binder: a NULL here aborts audioserver");
        let mut d = Parcel::new();
        d.write_interface_token("android.media.IAudioManagerNative");
        let mut rep = b.transact(2, &d, 0).expect("permissionUpdateBarrier");
        rep.rewind();
        assert_eq!(rep.read_i32().unwrap(), 0);
        let mut d = Parcel::new();
        d.write_interface_token("android.media.IAudioManagerNative");
        d.write_i32(10101);
        d.write_i32(0);
        d.write_bool(true);
        assert!(b.transact(1, &d, rbbinder::FLAG_ONEWAY).is_ok(), "playbackHardeningEvent");
    }
}
