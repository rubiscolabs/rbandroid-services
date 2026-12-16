//! A Rust client of the audio HAL: what `libaudiohal@aidl` (`DeviceHalAidl`, `StreamHalAidl`) does with `IModule`,
//! `IStreamOut`/`IStreamIn` and the stream FMQs. Used by the tests (in the process and over the real binder driver),
//! and a reference for how the AIDL calls look on the wire.

use std::io;

use rbbinder::status::{Status, StatusT, BAD_VALUE, EX_ILLEGAL_STATE, UNEXPECTED_NULL};
use rbbinder::{Parcel, SpIBinder};

use crate::descriptor::{AudioBuffer, StreamDescriptor};
use crate::fmq::MessageQueue;
use crate::service::desc;
use crate::types::*;
use crate::wire::*;

/// Calls `code` of the interface `descriptor`: the request is `build`'s arguments after the interface header; the result
/// is the reply parcel positioned after the status header.
pub fn call(b: &SpIBinder, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    build(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn t(e: StatusT) -> Status {
    Status::Transport(e)
}

pub struct ModuleClient {
    pub binder: SpIBinder,
}

impl ModuleClient {
    pub fn new(binder: SpIBinder) -> ModuleClient {
        ModuleClient { binder }
    }

    fn call(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        call(&self.binder, desc::MODULE, code, build)
    }

    pub fn interface_version(&self) -> Result<i32, Status> {
        let mut r = self.call(0x00ff_ffff, |_| {})?;
        r.read_i32().map_err(t)
    }
    pub fn set_module_debug(&self, d: &ModuleDebug) -> Result<(), Status> {
        self.call(1, |p| write_obj(p, d)).map(|_| ())
    }
    pub fn get_telephony(&self) -> Result<Option<SpIBinder>, Status> {
        self.call(2, |_| {})?.read_strong_binder().map_err(t)
    }
    pub fn get_bluetooth(&self) -> Result<Option<SpIBinder>, Status> {
        self.call(3, |_| {})?.read_strong_binder().map_err(t)
    }
    pub fn connect_external_device(&self, port: &AudioPort) -> Result<AudioPort, Status> {
        let mut r = self.call(6, |p| write_obj(p, port))?;
        read_obj(&mut r).map_err(t)
    }
    pub fn disconnect_external_device(&self, id: i32) -> Result<(), Status> {
        self.call(7, |p| p.write_i32(id)).map(|_| ())
    }
    pub fn get_audio_patches(&self) -> Result<Vec<AudioPatch>, Status> {
        read_vec(&mut self.call(8, |_| {})?).map_err(t)
    }
    pub fn get_audio_port(&self, id: i32) -> Result<AudioPort, Status> {
        read_obj(&mut self.call(9, |p| p.write_i32(id))?).map_err(t)
    }
    pub fn get_audio_port_configs(&self) -> Result<Vec<AudioPortConfig>, Status> {
        read_vec(&mut self.call(10, |_| {})?).map_err(t)
    }
    pub fn get_audio_ports(&self) -> Result<Vec<AudioPort>, Status> {
        read_vec(&mut self.call(11, |_| {})?).map_err(t)
    }
    pub fn get_audio_routes(&self) -> Result<Vec<AudioRoute>, Status> {
        read_vec(&mut self.call(12, |_| {})?).map_err(t)
    }
    pub fn get_audio_routes_for_audio_port(&self, id: i32) -> Result<Vec<AudioRoute>, Status> {
        read_vec(&mut self.call(13, |p| p.write_i32(id))?).map_err(t)
    }

    fn open_stream(&self, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<(SpIBinder, StreamDescriptor), Status> {
        let mut r = self.call(code, build)?;
        if r.read_i32().map_err(t)? == 0 {
            return Err(t(UNEXPECTED_NULL));
        }
        let end = r.read_parcelable_end().map_err(t)?.ok_or(t(UNEXPECTED_NULL))?;
        let stream = r.read_strong_binder().map_err(t)?.ok_or(t(UNEXPECTED_NULL))?;
        if r.read_i32().map_err(t)? == 0 {
            return Err(t(UNEXPECTED_NULL));
        }
        let desc = StreamDescriptor::read_from_parcel(&mut r).map_err(t)?;
        r.skip_to(end).map_err(t)?;
        Ok((stream, desc))
    }

    /// `openInputStream(OpenInputStreamArguments)`.
    pub fn open_input_stream(&self, port_config_id: i32, sink: &SinkMetadata, buffer_size_frames: i64) -> Result<OpenedStream, Status> {
        let (stream, desc) = self.open_stream(14, |p| {
            p.write_i32(1);
            write_parcelable(p, |p| {
                p.write_i32(port_config_id);
                write_obj(p, sink);
                p.write_i64(buffer_size_frames);
            });
        })?;
        OpenedStream::new(stream, desc, true)
    }

    /// `openOutputStream(OpenOutputStreamArguments)`.
    pub fn open_output_stream(
        &self,
        port_config_id: i32,
        source: &SourceMetadata,
        offload: Option<&AudioOffloadInfo>,
        buffer_size_frames: i64,
        callback: Option<&SpIBinder>,
    ) -> Result<OpenedStream, Status> {
        let (stream, desc) = self.open_stream(15, |p| {
            p.write_i32(1);
            write_parcelable(p, |p| {
                p.write_i32(port_config_id);
                write_obj(p, source);
                write_opt(p, &offload.cloned());
                p.write_i64(buffer_size_frames);
                p.write_strong_binder(callback);
                p.write_strong_binder(None);
            });
        })?;
        OpenedStream::new(stream, desc, false)
    }

    pub fn get_supported_playback_rate_factors(&self) -> Result<SupportedPlaybackRateFactors, Status> {
        read_obj(&mut self.call(16, |_| {})?).map_err(t)
    }
    pub fn set_audio_patch(&self, patch: &AudioPatch) -> Result<AudioPatch, Status> {
        read_obj(&mut self.call(17, |p| write_obj(p, patch))?).map_err(t)
    }
    /// Returns `(applied, suggested)`.
    pub fn set_audio_port_config(&self, requested: &AudioPortConfig) -> Result<(bool, AudioPortConfig), Status> {
        let mut r = self.call(18, |p| write_obj(p, requested))?;
        let applied = r.read_bool().map_err(t)?;
        let suggested = read_obj(&mut r).map_err(t)?;
        Ok((applied, suggested))
    }
    pub fn reset_audio_patch(&self, id: i32) -> Result<(), Status> {
        self.call(19, |p| p.write_i32(id)).map(|_| ())
    }
    pub fn reset_audio_port_config(&self, id: i32) -> Result<(), Status> {
        self.call(20, |p| p.write_i32(id)).map(|_| ())
    }
    pub fn get_master_mute(&self) -> Result<bool, Status> {
        self.call(21, |_| {})?.read_bool().map_err(t)
    }
    pub fn set_master_mute(&self, m: bool) -> Result<(), Status> {
        self.call(22, |p| p.write_bool(m)).map(|_| ())
    }
    pub fn get_master_volume(&self) -> Result<f32, Status> {
        self.call(23, |_| {})?.read_f32().map_err(t)
    }
    pub fn set_master_volume(&self, v: f32) -> Result<(), Status> {
        self.call(24, |p| p.write_f32(v)).map(|_| ())
    }
    pub fn get_mic_mute(&self) -> Result<bool, Status> {
        self.call(25, |_| {})?.read_bool().map_err(t)
    }
    pub fn set_mic_mute(&self, m: bool) -> Result<(), Status> {
        self.call(26, |p| p.write_bool(m)).map(|_| ())
    }
    pub fn get_microphones(&self) -> Result<Vec<MicrophoneInfo>, Status> {
        read_vec(&mut self.call(27, |_| {})?).map_err(t)
    }
    pub fn update_audio_mode(&self, mode: i32) -> Result<(), Status> {
        self.call(28, |p| p.write_i32(mode)).map(|_| ())
    }
    pub fn update_screen_rotation(&self, r: i32) -> Result<(), Status> {
        self.call(29, |p| p.write_i32(r)).map(|_| ())
    }
    pub fn update_screen_state(&self, on: bool) -> Result<(), Status> {
        self.call(30, |p| p.write_bool(on)).map(|_| ())
    }
    pub fn get_sound_dose(&self) -> Result<Option<SpIBinder>, Status> {
        self.call(31, |_| {})?.read_strong_binder().map_err(t)
    }
    pub fn generate_hw_av_sync_id(&self) -> Result<i32, Status> {
        self.call(32, |_| {})?.read_i32().map_err(t)
    }
    pub fn get_vendor_parameters(&self, ids: &[&str]) -> Result<Vec<VendorParameter>, Status> {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        read_vec(&mut self.call(33, |p| write_strs(p, &ids))?).map_err(t)
    }
    pub fn set_vendor_parameters(&self, params: &[VendorParameter], is_async: bool) -> Result<(), Status> {
        self.call(34, |p| {
            write_vec(p, params);
            p.write_bool(is_async);
        })
        .map(|_| ())
    }
    pub fn get_mmap_policy_infos(&self, t_: i32) -> Result<Vec<AudioMMapPolicyInfo>, Status> {
        read_vec(&mut self.call(37, |p| p.write_i32(t_))?).map_err(t)
    }
    pub fn supports_variable_latency(&self) -> Result<bool, Status> {
        self.call(38, |_| {})?.read_bool().map_err(t)
    }
    pub fn get_aaudio_mixer_burst_count(&self) -> Result<i32, Status> {
        self.call(39, |_| {})?.read_i32().map_err(t)
    }
    pub fn prepare_to_disconnect_external_device(&self, id: i32) -> Result<(), Status> {
        self.call(41, |p| p.write_i32(id)).map(|_| ())
    }
}

/// An opened stream: its binder and its queues (`StreamContextAidl`).
pub struct OpenedStream {
    pub binder: SpIBinder,
    pub is_input: bool,
    pub frame_size: usize,
    pub buffer_size_frames: i64,
    pub command: MessageQueue,
    pub reply: MessageQueue,
    pub data: MessageQueue,
}

impl OpenedStream {
    fn new(binder: SpIBinder, desc: StreamDescriptor, is_input: bool) -> Result<OpenedStream, Status> {
        let io_err = |e: io::Error| Status::Exception { code: EX_ILLEGAL_STATE, message: e.to_string() };
        // like AudioFlinger: attach to the queues, resetting the pointers
        let command = MessageQueue::from_descriptor(&desc.command, Command::SIZE, true).map_err(io_err)?;
        let reply = MessageQueue::from_descriptor(&desc.reply, Reply::SIZE, true).map_err(io_err)?;
        let AudioBuffer::Fmq(d) = &desc.audio else {
            return Err(t(BAD_VALUE));
        };
        let data = MessageQueue::from_descriptor(d, 1, true).map_err(io_err)?;
        Ok(OpenedStream { binder, is_input, frame_size: desc.frame_size_bytes as usize, buffer_size_frames: desc.buffer_size_frames, command, reply, data })
    }

    /// Sends a command and waits for the reply (`StreamHalAidl::sendCommand`).
    pub fn send(&self, c: Command) -> Reply {
        assert!(self.command.write_blocking_default(&c.to_bytes(), 5_000_000_000), "writing command {c:?}");
        let mut b = [0u8; Reply::SIZE];
        assert!(self.reply.read_blocking_default(&mut b, 5_000_000_000), "reading the reply to {c:?}");
        Reply::from_bytes(&b).unwrap()
    }

    /// Output: writes `audio` into the data queue and sends a burst for all of it.
    pub fn write_burst(&self, audio: &[u8]) -> Reply {
        assert!(self.data.write(audio), "data queue full");
        self.send(Command::Burst(audio.len() as i32))
    }

    /// Input: sends a burst for `n` bytes and reads what the HAL delivered.
    pub fn read_burst(&self, n: usize) -> (Reply, Vec<u8>) {
        let r = self.send(Command::Burst(n as i32));
        let mut out = vec![0u8; self.data.available_to_read()];
        assert!(out.is_empty() || self.data.read(&mut out));
        (r, out)
    }

    fn call(&self, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        call(&self.binder, descriptor, code, build)
    }

    fn own_descriptor(&self) -> &'static str {
        if self.is_input { desc::STREAM_IN } else { desc::STREAM_OUT }
    }

    /// `getStreamCommon()`.
    pub fn get_stream_common(&self) -> Result<SpIBinder, Status> {
        self.call(self.own_descriptor(), 1, |_| {})?.read_strong_binder().map_err(t)?.ok_or(t(UNEXPECTED_NULL))
    }

    /// `IStreamCommon::close()`.
    pub fn close(&self) -> Result<(), Status> {
        let c = self.get_stream_common()?;
        call(&c, desc::STREAM_COMMON, 1, |_| {}).map(|_| ())
    }

    pub fn prepare_to_close(&self) -> Result<(), Status> {
        let c = self.get_stream_common()?;
        call(&c, desc::STREAM_COMMON, 2, |_| {}).map(|_| ())
    }

    pub fn update_source_metadata(&self, m: &SourceMetadata) -> Result<(), Status> {
        self.call(desc::STREAM_OUT, 2, |p| write_obj(p, m)).map(|_| ())
    }

    pub fn update_sink_metadata(&self, m: &SinkMetadata) -> Result<(), Status> {
        self.call(desc::STREAM_IN, 7, |p| write_obj(p, m)).map(|_| ())
    }

    pub fn get_active_microphones(&self) -> Result<Vec<MicrophoneDynamicInfo>, Status> {
        read_vec(&mut self.call(desc::STREAM_IN, 2, |_| {})?).map_err(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::status::{BAD_TYPE, EX_ILLEGAL_ARGUMENT, EX_UNSUPPORTED_OPERATION, UNKNOWN_TRANSACTION};
    use crate::backend::wav::{parse_wav, WavBackend};
    use crate::driver::FakeClock;
    use crate::service::{HalOptions, Services};
    use std::sync::Arc;

    fn services_with_wav() -> (Services, std::path::PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("rbaudio-svc-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let backend = Arc::new(WavBackend::new(&dir));
        (Services::new(HalOptions::new(backend, FakeClock::new())), dir)
    }

    fn port(m: &ModuleClient, name: &str) -> AudioPort {
        m.get_audio_ports().unwrap().into_iter().find(|p| p.name == name).unwrap()
    }

    fn mix_request(p: &AudioPort, handle: i32, rate: i32, layout: AudioChannelLayout) -> AudioPortConfig {
        AudioPortConfig {
            port_id: p.id,
            sample_rate: Some(Int { value: rate }),
            channel_mask: Some(layout),
            format: Some(AudioFormatDescription::pcm(pcm_type::INT_16_BIT)),
            flags: Some(p.flags),
            ext: AudioPortExt::Mix(AudioPortMixExt { handle, usecase: AudioPortMixExtUseCase::Stream(3), ..Default::default() }),
            ..Default::default()
        }
    }

    /// What AudioFlinger does to play a sound: configure the mix port, connect it to the speaker with a patch, open a
    /// stream and talk through the queues. Here against the in-process services, with a WAV capture as the device.
    #[test]
    fn play_a_tone_through_the_whole_stack_in_process() {
        let (svc, dir) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        assert_eq!(m.interface_version().unwrap(), 4);
        let out = port(&m, "primary output");
        let (applied, cfg) = m.set_audio_port_config(&mix_request(&out, 13, 48000, AudioChannelLayout::stereo())).unwrap();
        assert!(applied);
        let speaker = port(&m, "Speaker");
        let speaker_cfg = m.get_audio_port_configs().unwrap().into_iter().find(|c| c.port_id == speaker.id).unwrap();
        let patch = m
            .set_audio_patch(&AudioPatch { source_port_config_ids: vec![cfg.id], sink_port_config_ids: vec![speaker_cfg.id], ..Default::default() })
            .unwrap();
        assert_eq!(patch.minimum_stream_buffer_size_frames, 480);
        let s = m
            .open_output_stream(cfg.id, &SourceMetadata { tracks: vec![PlaybackTrackMetadata { usage: 1, ..Default::default() }] }, None, 960, None)
            .unwrap();
        assert_eq!(s.frame_size, 4);
        assert_eq!(s.buffer_size_frames, 960);
        assert_eq!(s.data.quantum_count(), 3840);
        let st = s.send(Command::GetStatus);
        assert_eq!((st.status, st.state), (0, stream_state::STANDBY));
        // already connected through the patch: positions are known
        assert_eq!(st.observable.frames, 0);
        assert_eq!(s.send(Command::Start).state, stream_state::IDLE);
        // 20 ms bursts of a 440 Hz tone, 10 of them
        let mut played = vec![];
        for b in 0..10 {
            let mut chunk = vec![];
            for i in 0..960 {
                let n = b * 960 + i;
                let v = ((n as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin() * 8000.0) as i16;
                chunk.extend_from_slice(&v.to_le_bytes());
                chunk.extend_from_slice(&v.to_le_bytes());
            }
            let r = s.write_burst(&chunk);
            assert_eq!((r.status, r.state, r.fmq_byte_count), (0, stream_state::ACTIVE, 3840));
            played.extend(chunk);
        }
        let r = s.send(Command::GetStatus);
        assert_eq!(r.observable.frames, 9600);
        assert!(r.latency_ms >= 0);
        assert_eq!(s.send(Command::Drain(drain_mode::DRAIN_ALL)).state, stream_state::DRAINING);
        assert_eq!(s.send(Command::GetStatus).state, stream_state::IDLE);
        assert_eq!(s.send(Command::Standby).state, stream_state::STANDBY);
        s.close().unwrap();
        assert!(s.close().is_err_and(|e| e.exception_code() == Some(EX_ILLEGAL_STATE)), "closed twice");
        // the stream is gone: the port config can be reset again
        m.reset_audio_patch(patch.id).unwrap();
        m.reset_audio_port_config(cfg.id).unwrap();
        // the capture holds exactly what was played
        let file = std::fs::read(dir.join("rbaudio-0-out.wav")).unwrap();
        let (fmt, range) = parse_wav(&file).unwrap();
        assert_eq!((fmt.sample_rate, fmt.channels), (48000, 2));
        assert_eq!(&file[range], &played[..]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn record_from_a_file_through_the_whole_stack() {
        let (svc, dir) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        let inp = port(&m, "primary input");
        let (ok, cfg) = m.set_audio_port_config(&mix_request(&inp, 14, 16000, AudioChannelLayout::mono())).unwrap();
        assert!(ok);
        let mic = port(&m, "Built-In Mic");
        let patch = m
            .set_audio_patch(&AudioPatch { source_port_config_ids: vec![mic.id], sink_port_config_ids: vec![cfg.id], ..Default::default() })
            .unwrap();
        let s = m.open_input_stream(cfg.id, &SinkMetadata { tracks: vec![RecordTrackMetadata { source: 1, ..Default::default() }] }, 320).unwrap();
        // connected to the built-in mic: it is an active microphone
        let mics = s.get_active_microphones().unwrap();
        assert_eq!(mics, vec![MicrophoneDynamicInfo { id: "Built-In Mic".into(), channel_mapping: vec![1] }]);
        assert_eq!(s.send(Command::Start).state, stream_state::IDLE);
        let (r, data) = s.read_burst(640);
        assert_eq!((r.status, r.state, r.fmq_byte_count), (0, stream_state::ACTIVE, 640));
        assert_eq!(data.len(), 640);
        assert!(data.iter().all(|b| *b == 0), "a silent source");
        assert_eq!(r.observable.frames, 320);
        // mic mute is applied by the HAL: also silence, trivially here; the flag is stored
        m.set_mic_mute(true).unwrap();
        assert!(m.get_mic_mute().unwrap());
        s.close().unwrap();
        m.reset_audio_patch(patch.id).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn module_calls_map_errors_to_exceptions() {
        let (svc, _d) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        let e = m.get_audio_port(999).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        let e = m.get_supported_playback_rate_factors().unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_UNSUPPORTED_OPERATION));
        assert_eq!(m.generate_hw_av_sync_id().unwrap_err().exception_code(), Some(EX_UNSUPPORTED_OPERATION));
        assert_eq!(m.set_master_volume(2.0).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        assert_eq!(m.update_audio_mode(77).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        assert_eq!(m.get_aaudio_mixer_burst_count().unwrap_err().exception_code(), Some(EX_UNSUPPORTED_OPERATION));
        // an unknown transaction code
        let r = call(&svc.module, desc::MODULE, 99, |_| {});
        assert!(matches!(r, Err(Status::Transport(UNKNOWN_TRANSACTION))));
        // a request for another interface is refused
        let r = call(&svc.module, "android.hardware.audio.core.IConfig", 11, |_| {});
        assert!(matches!(r, Err(Status::Transport(BAD_TYPE))));
    }

    #[test]
    fn simple_module_state_calls() {
        let (svc, _d) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        assert!(!m.get_master_mute().unwrap());
        m.set_master_mute(true).unwrap();
        assert!(m.get_master_mute().unwrap());
        assert!(svc.hal.mixer.master_mute(), "reaches the streams' mixer state");
        m.set_master_volume(0.5).unwrap();
        assert_eq!(m.get_master_volume().unwrap(), 0.5);
        assert_eq!(svc.hal.mixer.master_volume(), 0.5);
        m.update_screen_rotation(screen_rotation::DEG_90).unwrap();
        m.update_screen_state(false).unwrap();
        m.update_audio_mode(audio_mode::NORMAL).unwrap();
        assert!(!m.supports_variable_latency().unwrap());
        assert_eq!(m.get_mmap_policy_infos(1).unwrap()[0].mmap_policy, audio_mmap_policy::NEVER);
        let mics = m.get_microphones().unwrap();
        assert_eq!(mics.len(), 1);
        assert!(m.get_telephony().unwrap().is_none());
        assert!(m.get_bluetooth().unwrap().is_none());
        assert!(m.get_sound_dose().unwrap().is_some());
        m.set_module_debug(&ModuleDebug { simulate_device_connections: false, stream_transient_state_delay_ms: 5 }).unwrap();
        // vendor parameters
        let v = m.get_vendor_parameters(&["aosp.clipTransitionSupport", "aosp.forceTransientBurst"]).unwrap();
        assert_eq!(v[0].boolean_value(), Some(true));
        assert_eq!(v[1].boolean_value(), Some(false));
        assert!(m.get_vendor_parameters(&["nope"]).is_err());
        m.set_vendor_parameters(&[VendorParameter::boolean("aosp.forceTransientBurst", true)], false).unwrap();
        assert_eq!(m.get_vendor_parameters(&["aosp.forceTransientBurst"]).unwrap()[0].boolean_value(), Some(true));
        assert!(m.set_vendor_parameters(&[VendorParameter::boolean("zzz", true)], false).is_err());
    }

    #[test]
    fn config_effects_sounddose_services() {
        let (svc, _d) = services_with_wav();
        let cfg = call(&svc.config, desc::CONFIG, 2, |_| {}).unwrap();
        let mut r = cfg;
        let e: AudioHalEngineConfig = read_obj(&mut r).unwrap();
        assert_eq!(e, crate::engine::default_engine_config());
        let mut r = call(&svc.config, desc::CONFIG, 1, |_| {}).unwrap();
        let s: SurroundSoundConfig = read_obj(&mut r).unwrap();
        assert_eq!(s, crate::engine::default_surround_sound_config());
        assert_eq!(call(&svc.config, desc::CONFIG, 0x00ff_ffff, |_| {}).unwrap().read_i32().unwrap(), 4);
        assert_eq!(call(&svc.config, desc::CONFIG, 0x00ff_fffe, |_| {}).unwrap().read_str16().unwrap(), "notfrozen");
        // effects: an empty factory, version 3
        let f = &svc.effect_factory;
        let mut r = call(f, desc::EFFECT_FACTORY, 1, |p| {
            p.write_i32(0);
            p.write_i32(0);
            p.write_i32(0);
        })
        .unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
        let mut r = call(f, desc::EFFECT_FACTORY, 2, |p| p.write_i32(0)).unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(call(f, desc::EFFECT_FACTORY, 0x00ff_ffff, |_| {}).unwrap().read_i32().unwrap(), 3);
        assert!(call(f, desc::EFFECT_FACTORY, 3, |p| write_obj(p, &AudioUuid::default())).is_err());
        // sound dose
        let sd = ModuleClient::new(svc.module.clone()).get_sound_dose().unwrap().unwrap();
        let mut r = call(&sd, desc::SOUND_DOSE, 2, |_| {}).unwrap();
        assert_eq!(r.read_f32().unwrap(), 100.0);
        call(&sd, desc::SOUND_DOSE, 1, |p| p.write_f32(90.0)).unwrap();
        assert_eq!(call(&sd, desc::SOUND_DOSE, 2, |_| {}).unwrap().read_f32().unwrap(), 90.0);
        assert!(call(&sd, desc::SOUND_DOSE, 1, |p| p.write_f32(79.0)).is_err());
        assert!(call(&sd, desc::SOUND_DOSE, 1, |p| p.write_f32(101.0)).is_err());
        assert!(call(&sd, desc::SOUND_DOSE, 3, |p| p.write_strong_binder(None)).is_err());
        let cb = SpIBinder::new_local(rbbinder::FnService { descriptor: "cb".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        call(&sd, desc::SOUND_DOSE, 3, |p| p.write_strong_binder(Some(&cb))).unwrap();
        assert!(call(&sd, desc::SOUND_DOSE, 3, |p| p.write_strong_binder(Some(&cb))).is_err(), "registered twice");
        // the sound dose factory returns the module's instance for "default"
        let mut r = call(&svc.sound_dose_factory, desc::SOUND_DOSE_FACTORY, 1, |p| p.write_str16("default")).unwrap();
        let got = r.read_strong_binder().unwrap().unwrap();
        assert!(got.ptr_eq(&sd));
        let mut r = call(&svc.sound_dose_factory, desc::SOUND_DOSE_FACTORY, 1, |p| p.write_str16("usb")).unwrap();
        assert!(r.read_strong_binder().unwrap().is_none());
    }

    #[test]
    fn telephony_and_bluetooth_stubs() {
        let dir = std::env::temp_dir().join("rbaudio-tel");
        let _ = std::fs::create_dir_all(&dir);
        let mut o = HalOptions::new(Arc::new(WavBackend::new(&dir)), FakeClock::new());
        o.telephony = true;
        let svc = Services::new(o);
        let m = ModuleClient::new(svc.module.clone());
        let t_ = m.get_telephony().unwrap().expect("telephony enabled");
        let mut r = call(&t_, desc::TELEPHONY, 1, |_| {}).unwrap();
        assert_eq!(read_ints(&mut r).unwrap(), vec![0, 1, 2, 3]);
        call(&t_, desc::TELEPHONY, 2, |p| p.write_i32(2)).unwrap();
        assert_eq!(call(&t_, desc::TELEPHONY, 2, |p| p.write_i32(4)).unwrap_err().exception_code(), Some(EX_UNSUPPORTED_OPERATION));
        assert_eq!(call(&t_, desc::TELEPHONY, 2, |p| p.write_i32(9)).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        let mut r = call(&t_, desc::TELEPHONY, 3, |p| {
            write_obj(p, &TelecomConfig { voice_volume: Some(Float { value: 0.5 }), tty_mode: -1, is_hac_enabled: None })
        })
        .unwrap();
        let c: TelecomConfig = read_obj(&mut r).unwrap();
        assert_eq!(c.voice_volume, Some(Float { value: 0.5 }));
        assert_eq!(c.tty_mode, 0, "unspecified keeps the previous value");
        assert!(call(&t_, desc::TELEPHONY, 3, |p| write_obj(p, &TelecomConfig { voice_volume: Some(Float { value: 2.0 }), ..Default::default() })).is_err());
        // the same binder every time
        assert!(m.get_telephony().unwrap().unwrap().ptr_eq(&t_));
        let bt = crate::service::BluetoothService::default();
        let bt = SpIBinder::new_local(bt);
        let mut r = call(&bt, desc::BLUETOOTH, 1, |p| {
            write_obj(p, &ScoConfig { is_enabled: Some(Boolean { value: true }), ..Default::default() })
        })
        .unwrap();
        let c: ScoConfig = read_obj(&mut r).unwrap();
        assert_eq!(c.is_enabled, Some(Boolean { value: true }));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn external_device_through_the_binder_interface() {
        let (svc, _d) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        let headset = port(&m, "Wired Headset");
        let mut req = AudioPort { id: headset.id, ..Default::default() };
        req.ext = AudioPortExt::Device(AudioPortDeviceExt {
            device: AudioDevice {
                type_: AudioDeviceDescription { type_: audio_device_type::OUT_HEADSET, connection: connection::ANALOG.into() },
                address: AudioDeviceAddress::Id("h1".into()),
            },
            ..Default::default()
        });
        let c = m.connect_external_device(&req).unwrap();
        assert_eq!(c.profiles.len(), 2);
        assert_eq!(m.get_audio_port(c.id).unwrap(), c);
        assert!(m.get_audio_routes().unwrap().iter().any(|r| r.sink_port_id == c.id));
        assert_eq!(m.get_audio_routes_for_audio_port(c.id).unwrap().len(), 1);
        m.prepare_to_disconnect_external_device(c.id).unwrap();
        m.disconnect_external_device(c.id).unwrap();
        assert!(m.get_audio_port(c.id).is_err());
    }

    #[test]
    fn open_stream_validation_errors() {
        let (svc, _d) = services_with_wav();
        let m = ModuleClient::new(svc.module.clone());
        let out = port(&m, "primary output");
        let (_, cfg) = m.set_audio_port_config(&mix_request(&out, 13, 48000, AudioChannelLayout::stereo())).unwrap();
        let src = SourceMetadata::default();
        // too small a buffer
        let e = m.open_output_stream(cfg.id, &src, None, 100, None).err().unwrap();
        assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        // a vendor tag that does not match the pattern
        let bad = SourceMetadata { tracks: vec![PlaybackTrackMetadata { tags: vec!["oops".into()], ..Default::default() }] };
        assert_eq!(m.open_output_stream(cfg.id, &bad, None, 960, None).err().unwrap().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        let good = SourceMetadata { tracks: vec![PlaybackTrackMetadata { tags: vec!["VX_ABC_FOO".into()], ..Default::default() }] };
        let s = m.open_output_stream(cfg.id, &good, None, 960, None).unwrap();
        // a second stream on the same port config
        assert_eq!(m.open_output_stream(cfg.id, &src, None, 960, None).err().unwrap().exception_code(), Some(EX_ILLEGAL_STATE));
        assert_eq!(svc.hal.open_stream_count(), 1);
        // metadata updates
        s.update_source_metadata(&good).unwrap();
        assert!(s.update_source_metadata(&bad).is_err());
        s.prepare_to_close().unwrap();
        // (a stream is open on this port config, which is checked before the direction)
        assert_eq!(m.open_input_stream(cfg.id, &SinkMetadata::default(), 960).err().unwrap().exception_code(), Some(EX_ILLEGAL_STATE));
        s.close().unwrap();
        // an input stream cannot be opened on an output config
        assert_eq!(m.open_input_stream(cfg.id, &SinkMetadata::default(), 960).err().unwrap().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        assert_eq!(svc.hal.open_stream_count(), 0);
        assert!(s.update_source_metadata(&good).is_err(), "closed");
        let s2 = m.open_output_stream(cfg.id, &src, None, 960, None).unwrap();
        drop(s2);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(svc.hal.open_stream_count(), 0, "the stream closed itself when the client let go of it");
        m.open_output_stream(cfg.id, &src, None, 960, None).unwrap();
    }
}
