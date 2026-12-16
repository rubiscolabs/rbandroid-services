//! The binder adapters: `IModule`, `IStreamOut`/`IStreamIn`/`IStreamCommon`, `IConfig`, the effects `IFactory`,
//! `ISoundDoseFactory`/`ISoundDose`, `ITelephony` and `IBluetooth`, as [`Remotable`]s.
//!
//! The transaction codes are the AIDL method indices (`FIRST_CALL_TRANSACTION + n`, the order of the
//! `current` AIDL of `android.hardware.audio.core` V4, checked against the frozen `aidl_api` dump), plus the two
//! generated ones: `getInterfaceVersion` (`0x00ffffff`) and `getInterfaceHash` (`0x00fffffe`).
//! Replies follow the AIDL wire rules of [`crate::wire`]: the status header, then the return value, then the `out`
//! arguments.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, FLAG_ONEWAY};

use crate::backend::{BackendFactory, MixerState, PcmFormat, StreamInfo};
use crate::descriptor::{AudioBuffer, StreamDescriptor};
use crate::driver::{Clock, SinkDriver, SourceDriver};
use crate::module::*;
use crate::stream::{CallbackEvent, StreamConfig, StreamCore};
use crate::types::*;
use crate::wire::*;
use crate::worker::{StreamQueues, StreamShared, StreamWorker};

/// `FIRST_CALL_TRANSACTION + 16777214`: the generated `getInterfaceVersion` of the NDK/C++ AIDL backends. (libbinder_ndk's
/// `kGetInterfaceVersionId = 0x00fffffe` is only used to name the trace section and is off by one.) Seen on the wire from the
/// real audioserver.
pub const GET_INTERFACE_VERSION: u32 = 0x00ff_ffff;
/// `FIRST_CALL_TRANSACTION + 16777213`: `getInterfaceHash`.
pub const GET_INTERFACE_HASH: u32 = 0x00ff_fffe;

/// Interface descriptors.
pub mod desc {
    pub const MODULE: &str = "android.hardware.audio.core.IModule";
    pub const CONFIG: &str = "android.hardware.audio.core.IConfig";
    pub const STREAM_IN: &str = "android.hardware.audio.core.IStreamIn";
    pub const STREAM_OUT: &str = "android.hardware.audio.core.IStreamOut";
    pub const STREAM_COMMON: &str = "android.hardware.audio.core.IStreamCommon";
    pub const STREAM_CALLBACK: &str = "android.hardware.audio.core.IStreamCallback";
    pub const STREAM_OUT_EVENT_CALLBACK: &str = "android.hardware.audio.core.IStreamOutEventCallback";
    pub const TELEPHONY: &str = "android.hardware.audio.core.ITelephony";
    pub const BLUETOOTH: &str = "android.hardware.audio.core.IBluetooth";
    pub const SOUND_DOSE: &str = "android.hardware.audio.core.sounddose.ISoundDose";
    pub const SOUND_DOSE_FACTORY: &str = "android.hardware.audio.sounddose.ISoundDoseFactory";
    pub const EFFECT_FACTORY: &str = "android.hardware.audio.effect.IFactory";
}

/// The versions of the interfaces this HAL implements (what `getInterfaceVersion` returns: the NDK libraries of the
/// Android 16 QPR2 image are `android.hardware.audio.core-V4`, `effect-V3`, `sounddose-V3`).
pub mod version {
    pub const CORE: i32 = 4;
    pub const EFFECT: i32 = 3;
    pub const SOUND_DOSE: i32 = 3;
}

/// The service manager names under which the HAL registers (`<descriptor>/default`).
pub mod service_names {
    pub const MODULE: &str = "android.hardware.audio.core.IModule/default";
    pub const CONFIG: &str = "android.hardware.audio.core.IConfig/default";
    pub const EFFECT_FACTORY: &str = "android.hardware.audio.effect.IFactory/default";
    pub const SOUND_DOSE_FACTORY: &str = "android.hardware.audio.sounddose.ISoundDoseFactory/default";
}

// ---- helpers -------------------------------------------------------------------------------------------------

fn reply_ok(reply: &mut Parcel) -> StatusT {
    reply.write_no_exception();
    OK
}

fn reply_err(reply: &mut Parcel, e: &HalError) -> StatusT {
    Status::Exception { code: e.code(), message: e.message().to_string() }.write_header(reply);
    OK
}

fn unsupported(reply: &mut Parcel, what: &str) -> StatusT {
    reply_err(reply, &HalError::Unsupported(what.to_string()))
}

/// Handles the codes every AIDL stub answers; `Some(status)` if `code` was one of them.
fn builtin(code: u32, descriptor: &str, version: i32, data: &mut Parcel, reply: &mut Parcel) -> Option<StatusT> {
    match code {
        // `dump(fd, args)` (audioserver dumps its HAL streams and modules): nothing to say
        rbbinder::binder::DUMP_TRANSACTION => Some(OK),
        GET_INTERFACE_VERSION => {
            if !data.enforce_interface(descriptor) {
                return Some(BAD_TYPE);
            }
            reply.write_no_exception();
            reply.write_i32(version);
            Some(OK)
        }
        GET_INTERFACE_HASH => {
            if !data.enforce_interface(descriptor) {
                return Some(BAD_TYPE);
            }
            reply.write_no_exception();
            reply.write_str16("notfrozen");
            Some(OK)
        }
        _ => None,
    }
}

macro_rules! tryp {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(s) => return s,
        }
    };
}

/// The vendor extension tag rule of `isVendorExtension`: `VX_[A-Z0-9]{3,}_[_A-Z0-9]+`.
pub fn is_vendor_extension(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("VX_") else { return false };
    let Some(us) = rest.find('_') else { return false };
    let (vendor, tail) = rest.split_at(us);
    let tail = &tail[1..];
    vendor.len() >= 3
        && vendor.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !tail.is_empty()
        && tail.bytes().all(|c| c == b'_' || c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn validate_tags(tags: &[String]) -> HalResult<()> {
    for t in tags {
        if !is_vendor_extension(t) {
            return Err(HalError::IllegalArgument(format!("metadata attribute tag {t} is invalid")));
        }
    }
    Ok(())
}

const BOOLEAN_TYPE_NAME: &str = "android.media.audio.common.Boolean";

impl VendorParameter {
    /// A parameter whose `ParcelableHolder` carries a `android.media.audio.common.Boolean`.
    pub fn boolean(id: &str, value: bool) -> VendorParameter {
        let mut p = Parcel::new();
        p.write_str16(BOOLEAN_TYPE_NAME);
        Boolean { value }.write(&mut p);
        VendorParameter { id: id.to_string(), ext_stability: 1, ext_data: p.data().to_vec() }
    }

    /// The boolean in the holder, if it is one.
    pub fn boolean_value(&self) -> Option<bool> {
        let mut p = Parcel::from_bytes(self.ext_data.clone());
        if p.read_str16().ok()? != BOOLEAN_TYPE_NAME {
            return None;
        }
        Boolean::read(&mut p).ok().map(|b| b.value)
    }
}

// ---- the HAL -------------------------------------------------------------------------------------------------

/// Everything a module needs from the outside.
#[derive(Clone)]
pub struct HalOptions {
    pub backend: Arc<dyn BackendFactory>,
    pub clock: Arc<dyn Clock>,
    pub module: ModuleConfig,
    pub engine: AudioHalEngineConfig,
    pub surround: SurroundSoundConfig,
    /// Hand out an `ITelephony` (the default module does not: no telephony ports).
    pub telephony: bool,
    /// Give FAST streams a `SCHED_FIFO` worker thread (best effort).
    pub realtime: bool,
}

impl HalOptions {
    pub fn new(backend: Arc<dyn BackendFactory>, clock: Arc<dyn Clock>) -> HalOptions {
        HalOptions {
            backend,
            clock,
            module: ModuleConfig::primary(),
            engine: crate::engine::default_engine_config(),
            surround: crate::engine::default_surround_sound_config(),
            telephony: false,
            realtime: false,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct VendorDebug {
    force_transient_burst: bool,
    force_synchronous_drain: bool,
}

const FORCE_TRANSIENT_BURST: &str = "aosp.forceTransientBurst";
const FORCE_SYNCHRONOUS_DRAIN: &str = "aosp.forceSynchronousDrain";
const CLIP_TRANSITION_SUPPORT: &str = "aosp.clipTransitionSupport";

/// The module: its state machine, the open streams and the services around it.
pub struct AudioHal {
    core: Mutex<ModuleCore>,
    pub mixer: Arc<MixerState>,
    opts: HalOptions,
    streams: Mutex<HashMap<i32, Weak<StreamHandle>>>,
    vendor: Mutex<VendorDebug>,
    pub sound_dose: Arc<SoundDoseService>,
    telephony: OnceLock<Arc<TelephonyService>>,
    cookie_seed: AtomicU32,
    stream_counter: AtomicU32,
}

impl AudioHal {
    pub fn new(opts: HalOptions) -> Arc<AudioHal> {
        Arc::new(AudioHal {
            core: Mutex::new(ModuleCore::new(opts.module.clone())),
            mixer: MixerState::new(),
            opts,
            streams: Mutex::new(HashMap::new()),
            vendor: Mutex::new(VendorDebug::default()),
            sound_dose: Arc::new(SoundDoseService::default()),
            telephony: OnceLock::new(),
            cookie_seed: AtomicU32::new(0x2545_f491),
            stream_counter: AtomicU32::new(0),
        })
    }

    /// Runs `f` on the module state and carries out the effects it produced.
    pub fn with_core<R>(&self, f: impl FnOnce(&mut ModuleCore) -> R) -> R {
        let mut core = self.core.lock().unwrap();
        let r = f(&mut core);
        let fx = core.take_effects();
        drop(core);
        self.apply_effects(fx);
        r
    }

    fn apply_effects(&self, fx: Vec<ModuleEffect>) {
        for e in fx {
            match e {
                ModuleEffect::StreamConnectedDevices { port_config_id, devices } => {
                    let h = self.streams.lock().unwrap().get(&port_config_id).and_then(|w| w.upgrade());
                    if let Some(h) = h {
                        h.set_connected_devices(devices);
                    }
                }
                ModuleEffect::MasterMute(m) => self.mixer.set_master_mute(m),
                ModuleEffect::MasterVolume(v) => self.mixer.set_master_volume(v),
                ModuleEffect::ExternalDeviceConnectionChanged { .. } | ModuleEffect::StreamGain { .. } => {}
            }
        }
    }

    pub fn open_stream_count(&self) -> usize {
        self.streams.lock().unwrap().values().filter(|w| w.upgrade().is_some()).count()
    }

    fn next_cookie(&self) -> i32 {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(1);
        let n = self.cookie_seed.fetch_add(0x9e37_79b1, Ordering::Relaxed);
        ((t ^ n) | 1) as i32
    }

    /// Opens a stream on a prepared port config. Called with the module lock held.
    fn open_stream(
        self: &Arc<Self>,
        core: &mut ModuleCore,
        params: StreamParams,
        callback: Option<SpIBinder>,
        event_callback: Option<SpIBinder>,
        source_metadata: Option<SourceMetadata>,
        sink_metadata: Option<SinkMetadata>,
    ) -> HalResult<(Arc<StreamHandle>, StreamDescriptor)> {
        let fmt = PcmFormat::from_params(&params).ok_or_else(|| HalError::Unsupported("only PCM streams are supported".into()))?;
        let debug = core.debug();
        let vendor = *self.vendor.lock().unwrap();
        let data_bytes = params.frame_size * params.buffer_size_frames as usize;
        let queues = Arc::new(StreamQueues::create(data_bytes).map_err(|e| HalError::IllegalState(format!("could not create the stream queues: {e}")))?);
        let n = self.stream_counter.fetch_add(1, Ordering::Relaxed);
        let (usage, content) = match (&source_metadata, &sink_metadata) {
            (Some(m), _) => m.tracks.first().map(|t| (t.usage, t.content_type)).unwrap_or((-1, 0)),
            (_, Some(m)) => m.tracks.first().map(|t| (t.source, 0)).unwrap_or((-1, 0)),
            _ => (-1, 0),
        };
        let info = StreamInfo {
            usage_or_source: usage,
            content_type: content,
            name: format!("Android {} #{}", if params.is_input { "input" } else { "output" }, n),
        };
        let async_cb = !params.is_input && params.flags.has(output_flags::NON_BLOCKING) && callback.is_some();
        let driver: Box<dyn crate::stream::Driver> = if params.is_input {
            let src = self.opts.backend.open_source(&params, &fmt, &info).map_err(|e| HalError::IllegalState(format!("could not open the capture backend: {e}")))?;
            Box::new(SourceDriver::new(src, fmt, params.buffer_size_frames as usize, params.nominal_latency_ms, self.mixer.clone(), self.opts.clock.clone()))
        } else {
            let sink = self.opts.backend.open_sink(&params, &fmt, &info).map_err(|e| HalError::IllegalState(format!("could not open the playback backend: {e}")))?;
            Box::new(SinkDriver::new(
                sink,
                fmt,
                params.buffer_size_frames as usize,
                params.nominal_latency_ms,
                self.mixer.clone(),
                self.opts.clock.clone(),
                async_cb,
            ))
        };
        let cfg = StreamConfig {
            is_input: params.is_input,
            frame_size: params.frame_size,
            sample_rate: params.sample_rate as u32,
            data_buffer_size: data_bytes,
            nominal_latency_ms: params.nominal_latency_ms,
            has_async_callback: async_cb,
            transient_state_delay_ms: debug.stream_transient_state_delay_ms,
            force_transient_burst: vendor.force_transient_burst,
            force_synchronous_drain: vendor.force_synchronous_drain,
            exit_cookie: self.next_cookie(),
        };
        let stream_core = StreamCore::new(cfg, driver)?;
        let shared = StreamShared::new();
        shared.connected.store(!params.connected_devices.is_empty(), Ordering::SeqCst);
        let cb_sink: Option<crate::worker::CallbackSink> = if async_cb {
            let cb = callback.clone().expect("checked");
            Some(Arc::new(move |ev| {
                let mut d = Parcel::new();
                d.write_interface_token(desc::STREAM_CALLBACK);
                let code = match ev {
                    CallbackEvent::TransferReady => 1,
                    CallbackEvent::Error => 2,
                    CallbackEvent::DrainReady => 3,
                };
                let _ = cb.transact(code, &d, FLAG_ONEWAY);
            }))
        } else {
            None
        };
        let realtime = self.opts.realtime && (params.flags.has(if params.is_input { input_flags::FAST } else { output_flags::FAST }));
        let name = if params.is_input { "reader" } else { "writer" };
        let worker = StreamWorker::spawn(stream_core, queues.clone(), shared.clone(), cb_sink, self.opts.clock.clone(), name, realtime)
            .map_err(|e| HalError::IllegalState(format!("Worker start error: {e}")))?;
        let descriptor = StreamDescriptor {
            command: queues.command.dupe_desc().map_err(|e| HalError::IllegalState(e.to_string()))?,
            reply: queues.reply.dupe_desc().map_err(|e| HalError::IllegalState(e.to_string()))?,
            frame_size_bytes: params.frame_size as i32,
            buffer_size_frames: params.buffer_size_frames,
            audio: AudioBuffer::Fmq(queues.data.dupe_desc().map_err(|e| HalError::IllegalState(e.to_string()))?),
        };
        core.register_stream(params.port_config_id, params.port_id);
        let handle = Arc::new(StreamHandle {
            hal: self.clone(),
            port_config_id: params.port_config_id,
            is_input: params.is_input,
            devices: Mutex::new(params.connected_devices.clone()),
            params,
            queues,
            worker: Mutex::new(Some(worker)),
            shared,
            closed: AtomicBool::new(false),
            common: OnceLock::new(),
            source_metadata: Mutex::new(source_metadata.unwrap_or_default()),
            sink_metadata: Mutex::new(sink_metadata.unwrap_or_default()),
            _callbacks: (callback, event_callback),
        });
        self.streams.lock().unwrap().insert(handle.port_config_id, Arc::downgrade(&handle));
        Ok((handle, descriptor))
    }

    fn stream_closed(&self, port_config_id: i32) {
        self.streams.lock().unwrap().remove(&port_config_id);
        self.with_core(|c| c.unregister_stream(port_config_id));
    }

    pub fn telephony_service(&self) -> Option<SpIBinder> {
        if !self.opts.telephony {
            return None;
        }
        let t = self.telephony.get_or_init(|| Arc::new(TelephonyService::default()));
        Some(SpIBinder::Local(t.clone() as Arc<dyn Remotable>))
    }
}

// ---- IModule -------------------------------------------------------------------------------------------------

pub struct ModuleService {
    hal: Arc<AudioHal>,
}

impl ModuleService {
    pub fn new(hal: Arc<AudioHal>) -> ModuleService {
        ModuleService { hal }
    }
}

macro_rules! m {
    ($self:ident, $f:ident($($a:expr),*)) => {
        $self.hal.with_core(|c| c.$f($($a),*))
    };
}

impl ModuleService {
    fn open_stream_call(&self, input: bool, data: &mut Parcel, reply: &mut Parcel) -> StatusT {
        // OpenInputStreamArguments / OpenOutputStreamArguments: a non-null parcelable (marker + size + fields)
        if tryp!(data.read_i32()) == 0 {
            return BAD_VALUE;
        }
        let end = tryp!(data.read_parcelable_end()).ok_or(UNEXPECTED_NULL);
        let end = tryp!(end);
        let port_config_id = tryp!(data.read_i32());
        let mut source_metadata = None;
        let mut sink_metadata = None;
        let mut offload: Option<AudioOffloadInfo> = None;
        let mut callback = None;
        let mut event_callback = None;
        let buffer_size_frames;
        if input {
            sink_metadata = Some(tryp!(read_obj::<SinkMetadata>(data)));
            buffer_size_frames = tryp!(data.read_i64());
        } else {
            source_metadata = Some(tryp!(read_obj::<SourceMetadata>(data)));
            offload = tryp!(read_opt::<AudioOffloadInfo>(data));
            buffer_size_frames = tryp!(data.read_i64());
            if data.data_position() < end {
                callback = tryp!(data.read_strong_binder());
            }
            if data.data_position() < end {
                event_callback = tryp!(data.read_strong_binder());
            }
        }
        tryp!(data.skip_to(end));
        // validate the metadata tags first, like the reference
        let tags_ok = if let Some(m) = &source_metadata {
            m.tracks.iter().try_for_each(|t| validate_tags(&t.tags))
        } else if let Some(m) = &sink_metadata {
            m.tracks.iter().try_for_each(|t| validate_tags(&t.tags))
        } else {
            Ok(())
        };
        if let Err(e) = tags_ok {
            return reply_err(reply, &e);
        }
        let hal = self.hal.clone();
        let mut fx = vec![];
        let result = {
            let mut core = hal.core.lock().unwrap();
            let r = (|| {
                let params = core.prepare_stream(port_config_id, buffer_size_frames, input, offload.is_some(), callback.is_some())?;
                hal.open_stream(&mut core, params, callback, event_callback, source_metadata, sink_metadata)
            })();
            fx.extend(core.take_effects());
            r
        };
        hal.apply_effects(fx);
        match result {
            Ok((handle, descriptor)) => {
                reply.write_no_exception();
                // OpenInputStreamReturn / OpenOutputStreamReturn { IStream* stream; StreamDescriptor desc; }
                reply.write_i32(1);
                let start = reply.begin_parcelable();
                let binder = handle.stream_binder();
                reply.write_strong_binder(Some(&binder));
                reply.write_i32(1);
                if descriptor.write_to_parcel(reply).is_err() {
                    return FDS_NOT_ALLOWED;
                }
                reply.end_parcelable(start);
                OK
            }
            Err(e) => reply_err(reply, &e),
        }
    }
}

impl Remotable for ModuleService {
    fn descriptor(&self) -> String {
        desc::MODULE.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::MODULE, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::MODULE) {
            return BAD_TYPE;
        }
        match code {
            // 1: setModuleDebug(in ModuleDebug debug)
            1 => {
                let d: ModuleDebug = tryp!(read_obj(data));
                match m!(self, set_module_debug(d)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 2..5: getTelephony, getBluetooth, getBluetoothA2dp, getBluetoothLe: @nullable binders
            2 => {
                reply.write_no_exception();
                reply.write_strong_binder(self.hal.telephony_service().as_ref());
                OK
            }
            3..=5 => {
                reply.write_no_exception();
                reply.write_strong_binder(None);
                OK
            }
            // 6: AudioPort connectExternalDevice(in AudioPort templateIdAndAdditionalData)
            6 => {
                let port: AudioPort = tryp!(read_obj(data));
                match m!(self, connect_external_device(&port)) {
                    Ok(p) => {
                        reply.write_no_exception();
                        write_obj(reply, &p);
                        OK
                    }
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 7: void disconnectExternalDevice(int portId)
            7 => {
                let id = tryp!(data.read_i32());
                match m!(self, disconnect_external_device(id)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 8: AudioPatch[] getAudioPatches()
            8 => {
                let v = self.hal.with_core(|c| c.get_audio_patches());
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 9: AudioPort getAudioPort(int portId)
            9 => {
                let id = tryp!(data.read_i32());
                match m!(self, get_audio_port(id)) {
                    Ok(p) => {
                        reply.write_no_exception();
                        write_obj(reply, &p);
                        OK
                    }
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 10: AudioPortConfig[] getAudioPortConfigs()
            10 => {
                let v = self.hal.with_core(|c| c.get_audio_port_configs());
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 11: AudioPort[] getAudioPorts()
            11 => {
                let v = self.hal.with_core(|c| c.get_audio_ports());
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 12: AudioRoute[] getAudioRoutes()
            12 => {
                let v = self.hal.with_core(|c| c.get_audio_routes());
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 13: AudioRoute[] getAudioRoutesForAudioPort(int portId)
            13 => {
                let id = tryp!(data.read_i32());
                match m!(self, get_audio_routes_for_audio_port(id)) {
                    Ok(v) => {
                        reply.write_no_exception();
                        write_vec(reply, &v);
                        OK
                    }
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 14, 15: openInputStream / openOutputStream
            14 => self.open_stream_call(true, data, reply),
            15 => self.open_stream_call(false, data, reply),
            // 16: SupportedPlaybackRateFactors getSupportedPlaybackRateFactors(): not supported
            16 => unsupported(reply, "setting of playback rate parameters is not supported"),
            // 17: AudioPatch setAudioPatch(in AudioPatch requested)
            17 => {
                let p: AudioPatch = tryp!(read_obj(data));
                match m!(self, set_audio_patch(&p)) {
                    Ok(p) => {
                        reply.write_no_exception();
                        write_obj(reply, &p);
                        OK
                    }
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 18: boolean setAudioPortConfig(in AudioPortConfig requested, out AudioPortConfig suggested)
            18 => {
                let c: AudioPortConfig = tryp!(read_obj(data));
                match m!(self, set_audio_port_config(&c)) {
                    Ok((applied, suggested)) => {
                        reply.write_no_exception();
                        reply.write_bool(applied);
                        write_obj(reply, &suggested);
                        OK
                    }
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 19: void resetAudioPatch(int patchId)
            19 => {
                let id = tryp!(data.read_i32());
                match m!(self, reset_audio_patch(id)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 20: void resetAudioPortConfig(int portConfigId)
            20 => {
                let id = tryp!(data.read_i32());
                match m!(self, reset_audio_port_config(id)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 21..26: master mute/volume, mic mute
            21 => {
                let v = self.hal.with_core(|c| c.get_master_mute());
                reply.write_no_exception();
                reply.write_bool(v);
                OK
            }
            22 => {
                let v = tryp!(data.read_bool());
                match m!(self, set_master_mute(v)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            23 => {
                let v = self.hal.with_core(|c| c.get_master_volume());
                reply.write_no_exception();
                reply.write_f32(v);
                OK
            }
            24 => {
                let v = tryp!(data.read_f32());
                match m!(self, set_master_volume(v)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            25 => {
                let v = self.hal.with_core(|c| c.get_mic_mute());
                reply.write_no_exception();
                reply.write_bool(v);
                OK
            }
            26 => {
                let v = tryp!(data.read_bool());
                self.hal.mixer.set_mic_mute(v);
                match m!(self, set_mic_mute(v)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 27: MicrophoneInfo[] getMicrophones()
            27 => {
                let v = self.hal.with_core(|c| c.get_microphones());
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 28: void updateAudioMode(AudioMode mode)
            28 => {
                let mode = tryp!(data.read_i32());
                match m!(self, update_audio_mode(mode)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            // 29: void updateScreenRotation(ScreenRotation rotation), 30: void updateScreenState(boolean isTurnedOn): informative
            29 | 30 => {
                tryp!(data.read_i32());
                reply_ok(reply)
            }
            // 31: @nullable ISoundDose getSoundDose()
            31 => {
                reply.write_no_exception();
                let b = SpIBinder::Local(self.hal.sound_dose.clone() as Arc<dyn Remotable>);
                reply.write_strong_binder(Some(&b));
                OK
            }
            // 32: int generateHwAvSyncId()
            32 => unsupported(reply, "generateHwAvSyncId"),
            // 33: VendorParameter[] getVendorParameters(in @utf8InCpp String[] ids)
            33 => {
                let ids = tryp!(read_strs(data));
                let vendor = *self.hal.vendor.lock().unwrap();
                let mut out = vec![];
                let mut all_known = true;
                for id in &ids {
                    match id.as_str() {
                        FORCE_TRANSIENT_BURST => out.push(VendorParameter::boolean(id, vendor.force_transient_burst)),
                        FORCE_SYNCHRONOUS_DRAIN => out.push(VendorParameter::boolean(id, vendor.force_synchronous_drain)),
                        CLIP_TRANSITION_SUPPORT => out.push(VendorParameter::boolean(id, true)),
                        _ => all_known = false,
                    }
                }
                if all_known {
                    reply.write_no_exception();
                    write_vec(reply, &out);
                    OK
                } else {
                    reply_err(reply, &HalError::IllegalArgument("unrecognized vendor parameter".into()))
                }
            }
            // 34: void setVendorParameters(in VendorParameter[] parameters, boolean async)
            34 => {
                let params: Vec<VendorParameter> = tryp!(read_vec(data));
                let _async = tryp!(data.read_bool());
                let mut all_known = true;
                for p in &params {
                    match p.id.as_str() {
                        FORCE_TRANSIENT_BURST | FORCE_SYNCHRONOUS_DRAIN => match p.boolean_value() {
                            Some(v) => {
                                let mut g = self.hal.vendor.lock().unwrap();
                                if p.id == FORCE_TRANSIENT_BURST {
                                    g.force_transient_burst = v;
                                } else {
                                    g.force_synchronous_drain = v;
                                }
                            }
                            None => return reply_err(reply, &HalError::IllegalArgument(format!("failed to read the value of the parameter \"{}\"", p.id))),
                        },
                        _ => all_known = false,
                    }
                }
                if all_known {
                    reply_ok(reply)
                } else {
                    reply_err(reply, &HalError::IllegalArgument("unrecognized vendor parameter".into()))
                }
            }
            // 35, 36: addDeviceEffect / removeDeviceEffect(int portConfigId, in IEffect effect): no effects exist
            35 | 36 => unsupported(reply, "device effects"),
            // 37: AudioMMapPolicyInfo[] getMmapPolicyInfos(AudioMMapPolicyType mmapPolicyType)
            37 => {
                let t = tryp!(data.read_i32());
                let v = self.hal.with_core(|c| c.get_mmap_policy_infos(t));
                reply.write_no_exception();
                write_vec(reply, &v);
                OK
            }
            // 38: boolean supportsVariableLatency()
            38 => {
                reply.write_no_exception();
                reply.write_bool(false);
                OK
            }
            // 39, 40: getAAudioMixerBurstCount / getAAudioHardwareBurstMinUsec: MMap is not supported
            39 | 40 => unsupported(reply, "mmap is not supported"),
            // 41: void prepareToDisconnectExternalDevice(int portId)
            41 => {
                let id = tryp!(data.read_i32());
                match m!(self, prepare_to_disconnect_external_device(id)) {
                    Ok(()) => reply_ok(reply),
                    Err(e) => reply_err(reply, &e),
                }
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

// ---- streams ---------------------------------------------------------------------------------------------------

/// An open stream: its queues, worker, and the bookkeeping of the AIDL interface.
pub struct StreamHandle {
    hal: Arc<AudioHal>,
    pub port_config_id: i32,
    pub is_input: bool,
    pub params: StreamParams,
    pub queues: Arc<StreamQueues>,
    worker: Mutex<Option<StreamWorker>>,
    pub shared: Arc<StreamShared>,
    closed: AtomicBool,
    devices: Mutex<Vec<AudioDevice>>,
    common: OnceLock<SpIBinder>,
    source_metadata: Mutex<SourceMetadata>,
    sink_metadata: Mutex<SinkMetadata>,
    /// Keeps the client's callback binders alive.
    _callbacks: (Option<SpIBinder>, Option<SpIBinder>),
}

impl StreamHandle {
    fn set_connected_devices(&self, devices: Vec<AudioDevice>) {
        self.shared.connected.store(!devices.is_empty(), Ordering::SeqCst);
        *self.devices.lock().unwrap() = devices;
    }

    pub fn connected_devices(&self) -> Vec<AudioDevice> {
        self.devices.lock().unwrap().clone()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// `IStreamCommon::close`: false if the stream was already closed.
    fn close(&self) -> bool {
        if self.closed.swap(true, Ordering::SeqCst) {
            return false;
        }
        if let Some(mut w) = self.worker.lock().unwrap().take() {
            w.stop();
        }
        self.hal.stream_closed(self.port_config_id);
        true
    }

    /// The `IStreamIn` / `IStreamOut` binder of this stream.
    pub fn stream_binder(self: &Arc<Self>) -> SpIBinder {
        if self.is_input {
            SpIBinder::Local(Arc::new(Traced(StreamInService { handle: self.clone() })) as Arc<dyn Remotable>)
        } else {
            SpIBinder::Local(Arc::new(Traced(StreamOutService { handle: self.clone() })) as Arc<dyn Remotable>)
        }
    }

    fn common_binder(self: &Arc<Self>) -> SpIBinder {
        self.common
            .get_or_init(|| SpIBinder::Local(Arc::new(Traced(StreamCommonService { handle: Arc::downgrade(self) })) as Arc<dyn Remotable>))
            .clone()
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            if let Some(mut w) = self.worker.lock().unwrap().take() {
                w.stop();
            }
            self.hal.stream_closed(self.port_config_id);
        }
    }
}

/// `IStreamCommon`.
pub struct StreamCommonService {
    handle: Weak<StreamHandle>,
}

impl Remotable for StreamCommonService {
    fn descriptor(&self) -> String {
        desc::STREAM_COMMON.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::STREAM_COMMON, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::STREAM_COMMON) {
            return BAD_TYPE;
        }
        let Some(h) = self.handle.upgrade() else {
            return reply_err(reply, &HalError::IllegalState("the stream does not exist anymore".into()));
        };
        match code {
            // 1: void close()
            1 => {
                if h.close() {
                    reply_ok(reply)
                } else {
                    reply_err(reply, &HalError::IllegalState("stream was already closed".into()))
                }
            }
            // 2: void prepareToClose()
            2 => {
                if !h.is_closed() {
                    reply_ok(reply)
                } else {
                    reply_err(reply, &HalError::IllegalState("stream was closed".into()))
                }
            }
            // 3: updateHwAvSyncId(int), 4: getVendorParameters, 5: setVendorParameters, 6/7: add/removeEffect, 8: createMmapBuffer
            3 => unsupported(reply, "updateHwAvSyncId"),
            4 => unsupported(reply, "getVendorParameters"),
            5 => unsupported(reply, "setVendorParameters"),
            6 | 7 => unsupported(reply, "stream effects"),
            8 => unsupported(reply, "createMmapBuffer"),
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `IStreamOut`.
pub struct StreamOutService {
    handle: Arc<StreamHandle>,
}

impl Remotable for StreamOutService {
    fn descriptor(&self) -> String {
        desc::STREAM_OUT.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::STREAM_OUT, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::STREAM_OUT) {
            return BAD_TYPE;
        }
        let h = &self.handle;
        match code {
            // 1: IStreamCommon getStreamCommon()
            1 => {
                reply.write_no_exception();
                reply.write_strong_binder(Some(&h.common_binder()));
                OK
            }
            // 2: void updateMetadata(in SourceMetadata sourceMetadata)
            2 => {
                let m: SourceMetadata = tryp!(read_obj(data));
                if h.is_closed() {
                    return reply_err(reply, &HalError::IllegalState("stream was closed".into()));
                }
                if let Err(e) = m.tracks.iter().try_for_each(|t| validate_tags(&t.tags)) {
                    return reply_err(reply, &e);
                }
                *h.source_metadata.lock().unwrap() = m;
                reply_ok(reply)
            }
            // 3: updateOffloadMetadata: only for compressed offload streams
            3 => unsupported(reply, "not a compressed offload stream"),
            // 4..14: hw volume, description mix level, dual mono, latency modes, playback rate, presentation: not supported
            4..=14 => unsupported(reply, "optional stream feature"),
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `IStreamIn`.
pub struct StreamInService {
    handle: Arc<StreamHandle>,
}

impl Remotable for StreamInService {
    fn descriptor(&self) -> String {
        desc::STREAM_IN.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::STREAM_IN, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::STREAM_IN) {
            return BAD_TYPE;
        }
        let h = &self.handle;
        match code {
            // 1: IStreamCommon getStreamCommon()
            1 => {
                reply.write_no_exception();
                reply.write_strong_binder(Some(&h.common_binder()));
                OK
            }
            // 2: MicrophoneDynamicInfo[] getActiveMicrophones()
            2 => {
                let mics = h.hal.with_core(|c| c.get_microphones());
                let channels = h.params.channel_layout.channel_count();
                let mut out = vec![];
                for dev in h.connected_devices() {
                    if let Some(m) = mics.iter().find(|m| m.device == dev) {
                        out.push(MicrophoneDynamicInfo { id: m.id.clone(), channel_mapping: vec![1; channels] });
                    }
                }
                reply.write_no_exception();
                write_vec(reply, &out);
                OK
            }
            // 3..6: microphone direction / field dimension: not supported
            3..=6 => unsupported(reply, "microphone direction and zoom"),
            // 7: void updateMetadata(in SinkMetadata sinkMetadata)
            7 => {
                let m: SinkMetadata = tryp!(read_obj(data));
                if h.is_closed() {
                    return reply_err(reply, &HalError::IllegalState("stream was closed".into()));
                }
                if let Err(e) = m.tracks.iter().try_for_each(|t| validate_tags(&t.tags)) {
                    return reply_err(reply, &e);
                }
                *h.sink_metadata.lock().unwrap() = m;
                reply_ok(reply)
            }
            // 8, 9: getHwGain / setHwGain
            8 | 9 => unsupported(reply, "hardware gain"),
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

// ---- IConfig, effects, sound dose, telephony, bluetooth -------------------------------------------------------------

/// `IConfig`.
pub struct ConfigService {
    engine: AudioHalEngineConfig,
    surround: SurroundSoundConfig,
}

impl ConfigService {
    pub fn new(hal: &HalOptions) -> ConfigService {
        ConfigService { engine: hal.engine.clone(), surround: hal.surround.clone() }
    }
}

impl Remotable for ConfigService {
    fn descriptor(&self) -> String {
        desc::CONFIG.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::CONFIG, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::CONFIG) {
            return BAD_TYPE;
        }
        match code {
            1 => {
                reply.write_no_exception();
                write_obj(reply, &self.surround);
                OK
            }
            2 => {
                reply.write_no_exception();
                write_obj(reply, &self.engine);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `android.hardware.audio.effect.IFactory` with no effects at all.
#[derive(Default)]
pub struct EffectFactoryService;

impl Remotable for EffectFactoryService {
    fn descriptor(&self) -> String {
        desc::EFFECT_FACTORY.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::EFFECT_FACTORY, version::EFFECT, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::EFFECT_FACTORY) {
            return BAD_TYPE;
        }
        match code {
            // 1: Descriptor[] queryEffects(in @nullable AudioUuid type, in @nullable AudioUuid implementation, in @nullable AudioUuid proxy)
            1 | 2 => {
                // the arguments are not needed: there is nothing to match
                reply.write_no_exception();
                reply.write_i32(0);
                OK
            }
            // 3: IEffect createEffect(in AudioUuid implUuid)
            3 => reply_err(reply, &HalError::IllegalArgument("this HAL has no effects".into())),
            // 4: void destroyEffect(in IEffect handle)
            4 => reply_err(reply, &HalError::IllegalArgument("this HAL has no effects".into())),
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `ISoundDose`: the RS2 upper bound and the callback registration (no MEL values are produced).
pub struct SoundDoseService {
    rs2: Mutex<f32>,
    callback: Mutex<Option<SpIBinder>>,
}

impl SoundDoseService {
    pub const DEFAULT_MAX_RS2: f32 = 100.0;
    pub const MIN_RS2: f32 = 80.0;
}

impl Default for SoundDoseService {
    fn default() -> Self {
        SoundDoseService { rs2: Mutex::new(Self::DEFAULT_MAX_RS2), callback: Mutex::new(None) }
    }
}

impl Remotable for SoundDoseService {
    fn descriptor(&self) -> String {
        desc::SOUND_DOSE.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::SOUND_DOSE, version::SOUND_DOSE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::SOUND_DOSE) {
            return BAD_TYPE;
        }
        match code {
            // 1: void setOutputRs2UpperBound(float rs2ValueDbA)
            1 => {
                let v = tryp!(data.read_f32());
                if !(Self::MIN_RS2..=Self::DEFAULT_MAX_RS2).contains(&v) {
                    return reply_err(reply, &HalError::IllegalArgument(format!("RS2 value is invalid: {v}")));
                }
                *self.rs2.lock().unwrap() = v;
                reply_ok(reply)
            }
            // 2: float getOutputRs2UpperBound()
            2 => {
                reply.write_no_exception();
                reply.write_f32(*self.rs2.lock().unwrap());
                OK
            }
            // 3: void registerSoundDoseCallback(in IHalSoundDoseCallback callback)
            3 => {
                let cb = tryp!(data.read_strong_binder());
                let Some(cb) = cb else {
                    return reply_err(reply, &HalError::IllegalArgument("Callback is nullptr".into()));
                };
                let mut g = self.callback.lock().unwrap();
                if g.is_some() {
                    return reply_err(reply, &HalError::IllegalState("Sound dose callback was already registered".into()));
                }
                *g = Some(cb);
                reply_ok(reply)
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `ISoundDoseFactory`.
pub struct SoundDoseFactoryService {
    hal: Arc<AudioHal>,
}

impl SoundDoseFactoryService {
    pub fn new(hal: Arc<AudioHal>) -> Self {
        SoundDoseFactoryService { hal }
    }
}

impl Remotable for SoundDoseFactoryService {
    fn descriptor(&self) -> String {
        desc::SOUND_DOSE_FACTORY.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::SOUND_DOSE_FACTORY, version::SOUND_DOSE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::SOUND_DOSE_FACTORY) {
            return BAD_TYPE;
        }
        match code {
            // 1: @nullable ISoundDose getSoundDose(in @utf8InCpp String module)
            1 => {
                let module = tryp!(data.read_str16());
                reply.write_no_exception();
                if module == "default" || module == "primary" {
                    let b = SpIBinder::Local(self.hal.sound_dose.clone() as Arc<dyn Remotable>);
                    reply.write_strong_binder(Some(&b));
                } else {
                    reply.write_strong_binder(None);
                }
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `ITelephony`: the supported modes and the telecom config.
pub struct TelephonyService {
    config: Mutex<TelecomConfig>,
}

impl Default for TelephonyService {
    fn default() -> Self {
        TelephonyService {
            config: Mutex::new(TelecomConfig { voice_volume: Some(Float { value: 1.0 }), tty_mode: 0, is_hac_enabled: Some(Boolean { value: false }) }),
        }
    }
}

impl TelephonyService {
    const SUPPORTED_MODES: [i32; 4] = [audio_mode::NORMAL, audio_mode::RINGTONE, audio_mode::IN_CALL, audio_mode::IN_COMMUNICATION];
}

impl Remotable for TelephonyService {
    fn descriptor(&self) -> String {
        desc::TELEPHONY.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::TELEPHONY, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::TELEPHONY) {
            return BAD_TYPE;
        }
        match code {
            // 1: AudioMode[] getSupportedAudioModes()
            1 => {
                reply.write_no_exception();
                write_ints(reply, &Self::SUPPORTED_MODES);
                OK
            }
            // 2: void switchAudioMode(AudioMode mode)
            2 => {
                let mode = tryp!(data.read_i32());
                let valid = [0, 1, 2, 3, 4].contains(&mode);
                if !valid {
                    return reply_err(reply, &HalError::IllegalArgument(format!("invalid mode {mode}")));
                }
                if Self::SUPPORTED_MODES.contains(&mode) {
                    reply_ok(reply)
                } else {
                    unsupported(reply, "unsupported mode")
                }
            }
            // 3: TelecomConfig setTelecomConfig(in TelecomConfig config)
            3 => {
                let c: TelecomConfig = tryp!(read_obj(data));
                if let Some(v) = c.voice_volume {
                    if !(0.0..=1.0).contains(&v.value) {
                        return reply_err(reply, &HalError::IllegalArgument(format!("voice volume value is invalid: {}", v.value)));
                    }
                }
                let mut cur = self.config.lock().unwrap();
                if c.voice_volume.is_some() {
                    cur.voice_volume = c.voice_volume;
                }
                if c.tty_mode != -1 {
                    cur.tty_mode = c.tty_mode;
                }
                if c.is_hac_enabled.is_some() {
                    cur.is_hac_enabled = c.is_hac_enabled;
                }
                reply.write_no_exception();
                write_obj(reply, &*cur);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

/// `IBluetooth` (SCO and HFP): accepts and echoes the configuration.
#[derive(Default)]
pub struct BluetoothService {
    sco: Mutex<ScoConfig>,
    hfp: Mutex<HfpConfig>,
}

impl Remotable for BluetoothService {
    fn descriptor(&self) -> String {
        desc::BLUETOOTH.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if let Some(s) = builtin(code, desc::BLUETOOTH, version::CORE, data, reply) {
            return s;
        }
        if !data.enforce_interface(desc::BLUETOOTH) {
            return BAD_TYPE;
        }
        match code {
            1 => {
                let c: ScoConfig = tryp!(read_obj(data));
                let mut cur = self.sco.lock().unwrap();
                if c.is_enabled.is_some() {
                    cur.is_enabled = c.is_enabled;
                }
                if c.is_nrec_enabled.is_some() {
                    cur.is_nrec_enabled = c.is_nrec_enabled;
                }
                if c.mode != 0 {
                    cur.mode = c.mode;
                }
                if c.debug_name.is_some() {
                    cur.debug_name = c.debug_name;
                }
                reply.write_no_exception();
                write_obj(reply, &*cur);
                OK
            }
            2 => {
                let c: HfpConfig = tryp!(read_obj(data));
                let mut cur = self.hfp.lock().unwrap();
                if c.is_enabled.is_some() {
                    cur.is_enabled = c.is_enabled;
                }
                if c.sample_rate.is_some() {
                    cur.sample_rate = c.sample_rate;
                }
                if let Some(v) = c.volume {
                    if !(0.0..=1.0).contains(&v.value) {
                        return reply_err(reply, &HalError::IllegalArgument("HFP volume is invalid".into()));
                    }
                    cur.volume = c.volume;
                }
                reply.write_no_exception();
                write_obj(reply, &*cur);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

// ---- assembling and registering -------------------------------------------------------------------------------------

/// The binder objects of one HAL instance.
pub struct Services {
    pub hal: Arc<AudioHal>,
    pub module: SpIBinder,
    pub config: SpIBinder,
    pub effect_factory: SpIBinder,
    pub sound_dose_factory: SpIBinder,
}

impl Services {
    pub fn new(opts: HalOptions) -> Services {
        let config = ConfigService::new(&opts);
        let hal = AudioHal::new(opts);
        Services {
            module: SpIBinder::Local(Arc::new(Traced(ModuleService::new(hal.clone())))),
            config: SpIBinder::Local(Arc::new(Traced(config))),
            effect_factory: SpIBinder::Local(Arc::new(Traced(EffectFactoryService))),
            sound_dose_factory: SpIBinder::Local(Arc::new(Traced(SoundDoseFactoryService::new(hal.clone())))),
            hal,
        }
    }

    /// `(service manager name, binder)` of everything that audioserver looks up.
    pub fn named(&self) -> Vec<(&'static str, SpIBinder)> {
        vec![
            (service_names::MODULE, self.module.clone()),
            (service_names::CONFIG, self.config.clone()),
            (service_names::EFFECT_FACTORY, self.effect_factory.clone()),
            (service_names::SOUND_DOSE_FACTORY, self.sound_dose_factory.clone()),
        ]
    }

    /// Registers them in the service manager `sm` (`IServiceManager::addService`).
    pub fn register(&self, sm: &SpIBinder) -> rbbinder::Result<()> {
        for (name, b) in self.named() {
            add_service(sm, name, b)?;
        }
        Ok(())
    }
}

/// `IServiceManager::addService(String name, IBinder service, boolean allowIsolated, int dumpPriority)`: transaction 5
/// (`FIRST_CALL_TRANSACTION + 4`), the `android.os.IServiceManager` interface.
pub fn add_service(sm: &SpIBinder, name: &str, binder: SpIBinder) -> rbbinder::Result<()> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    d.write_strong_binder(Some(&binder));
    d.write_bool(false);
    d.write_i32(0x8); // DUMP_FLAG_PRIORITY_DEFAULT, what AServiceManager_addService passes
    let mut r = sm.transact(5, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_extension_tags() {
        assert!(is_vendor_extension("VX_ABC_TAG"));
        assert!(is_vendor_extension("VX_GOOG123_A_B_9"));
        assert!(!is_vendor_extension("VX_AB_TAG"), "vendor part needs 3 characters");
        assert!(!is_vendor_extension("VX_abc_TAG"));
        assert!(!is_vendor_extension("VX_ABC_"));
        assert!(!is_vendor_extension("ABC_TAG"));
        assert!(!is_vendor_extension("VX_ABC_tag"));
        assert!(!is_vendor_extension(""));
    }

    #[test]
    fn boolean_vendor_parameter_roundtrip() {
        let p = VendorParameter::boolean("aosp.x", true);
        assert_eq!(p.boolean_value(), Some(true));
        let mut parcel = Parcel::new();
        write_obj(&mut parcel, &p);
        parcel.rewind();
        let back: VendorParameter = read_obj(&mut parcel).unwrap();
        assert_eq!(back.boolean_value(), Some(true));
        assert_eq!(back.ext_stability, 1);
        assert_eq!(VendorParameter { id: "a".into(), ..Default::default() }.boolean_value(), None);
    }
}

// ---- tracing ----------------------------------------------------------------------------------------------------

/// The method names of the interfaces, by transaction code - 1 (for the trace).
pub fn method_name(descriptor: &str, code: u32) -> String {
    const MODULE: [&str; 41] = [
        "setModuleDebug", "getTelephony", "getBluetooth", "getBluetoothA2dp", "getBluetoothLe", "connectExternalDevice", "disconnectExternalDevice",
        "getAudioPatches", "getAudioPort", "getAudioPortConfigs", "getAudioPorts", "getAudioRoutes", "getAudioRoutesForAudioPort", "openInputStream",
        "openOutputStream", "getSupportedPlaybackRateFactors", "setAudioPatch", "setAudioPortConfig", "resetAudioPatch", "resetAudioPortConfig",
        "getMasterMute", "setMasterMute", "getMasterVolume", "setMasterVolume", "getMicMute", "setMicMute", "getMicrophones", "updateAudioMode",
        "updateScreenRotation", "updateScreenState", "getSoundDose", "generateHwAvSyncId", "getVendorParameters", "setVendorParameters",
        "addDeviceEffect", "removeDeviceEffect", "getMmapPolicyInfos", "supportsVariableLatency", "getAAudioMixerBurstCount",
        "getAAudioHardwareBurstMinUsec", "prepareToDisconnectExternalDevice",
    ];
    const COMMON: [&str; 8] = ["close", "prepareToClose", "updateHwAvSyncId", "getVendorParameters", "setVendorParameters", "addEffect", "removeEffect", "createMmapBuffer"];
    const OUT: [&str; 14] = [
        "getStreamCommon", "updateMetadata", "updateOffloadMetadata", "getHwVolume", "setHwVolume", "getAudioDescriptionMixLevel",
        "setAudioDescriptionMixLevel", "getDualMonoMode", "setDualMonoMode", "getRecommendedLatencyModes", "setLatencyMode",
        "getPlaybackRateParameters", "setPlaybackRateParameters", "selectPresentation",
    ];
    const IN: [&str; 9] = [
        "getStreamCommon", "getActiveMicrophones", "getMicrophoneDirection", "setMicrophoneDirection", "getMicrophoneFieldDimension",
        "setMicrophoneFieldDimension", "updateMetadata", "getHwGain", "setHwGain",
    ];
    let table: &[&str] = match descriptor {
        desc::MODULE => &MODULE,
        desc::STREAM_COMMON => &COMMON,
        desc::STREAM_OUT => &OUT,
        desc::STREAM_IN => &IN,
        desc::CONFIG => &["getSurroundSoundConfig", "getEngineConfig"],
        desc::EFFECT_FACTORY => &["queryEffects", "queryProcessing", "createEffect", "destroyEffect"],
        desc::SOUND_DOSE => &["setOutputRs2UpperBound", "getOutputRs2UpperBound", "registerSoundDoseCallback"],
        desc::SOUND_DOSE_FACTORY => &["getSoundDose"],
        desc::TELEPHONY => &["getSupportedAudioModes", "switchAudioMode", "setTelecomConfig"],
        _ => &[],
    };
    match code {
        GET_INTERFACE_VERSION => "getInterfaceVersion".into(),
        GET_INTERFACE_HASH => "getInterfaceHash".into(),
        c if c >= 1 && (c as usize) <= table.len() => table[c as usize - 1].to_string(),
        c => format!("#{c}"),
    }
}

/// Whether `RBAUDIO_TRACE` is set: every transaction is then logged on stderr (method, status, the first exception).
pub fn trace_enabled() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| std::env::var_os("RBAUDIO_TRACE").is_some())
}

/// Wraps a service and logs its transactions when tracing is on (`RBAUDIO_TRACE=1`).
pub struct Traced<T: Remotable>(pub T);

impl<T: Remotable> Remotable for Traced<T> {
    fn descriptor(&self) -> String {
        self.0.descriptor()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if !trace_enabled() {
            return self.0.on_transact(code, data, reply, flags);
        }
        let d = self.0.descriptor();
        let name = method_name(&d, code);
        let t = std::time::Instant::now();
        let st = self.0.on_transact(code, data, reply, flags);
        // peek at the exception of the reply header
        let (exc, msg) = if st == OK && reply.data_size() >= 4 {
            let code = i32::from_le_bytes(reply.data()[0..4].try_into().unwrap());
            if code != 0 {
                let mut p = Parcel::from_bytes(reply.data().to_vec());
                let _ = p.read_i32();
                (code, p.read_string16().ok().flatten().unwrap_or_default())
            } else {
                (0, String::new())
            }
        } else {
            (0, String::new())
        };
        let short = d.rsplit('.').next().unwrap_or(&d);
        eprintln!("rbaudio: {short}.{name} -> status {st}, exception {exc} {msg} ({:?}, uid {})", t.elapsed(), rbbinder::calling_uid());
        st
    }
}
