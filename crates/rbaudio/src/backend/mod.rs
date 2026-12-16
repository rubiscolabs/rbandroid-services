//! PCM backends: where the audio of a HAL stream goes to (output) or comes from (input).
//!
//! The stream state machine ([`crate::stream`]) talks to a [`Driver`](crate::stream::Driver); the drivers in
//! [`crate::driver`] adapt a [`PcmSink`] / [`PcmSource`] to it (pacing, positions, mute). Implementations:
//!
//! * [`null`]: discards (sink) / silence (source), paced like the reference `StreamStub` (a real-time clock).
//! * [`wav`]: a sink that captures into a `.wav` file, a source that plays one back. For tests.
//! * [`pulse`]: a client of the PulseAudio native protocol (the host's `pipewire-pulse`).

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use crate::module::StreamParams;
use crate::types::*;

pub mod null;
pub mod pulse;
pub mod wav;

/// A PCM sample format of the HAL (`PcmType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    U8,
    S16,
    /// 24 bit packed in 3 bytes.
    S24,
    S32,
    F32,
    /// 24 bit in the low 3 bytes of a 32 bit word (`FIXED_Q_8_24`).
    S24In32,
}

impl SampleFormat {
    pub fn from_pcm_type(pcm: i8) -> Option<SampleFormat> {
        Some(match pcm {
            pcm_type::UINT_8_BIT => SampleFormat::U8,
            pcm_type::INT_16_BIT => SampleFormat::S16,
            pcm_type::INT_24_BIT => SampleFormat::S24,
            pcm_type::INT_32_BIT => SampleFormat::S32,
            pcm_type::FLOAT_32_BIT => SampleFormat::F32,
            pcm_type::FIXED_Q_8_24 => SampleFormat::S24In32,
            _ => return None,
        })
    }
    pub fn bytes(self) -> usize {
        match self {
            SampleFormat::U8 => 1,
            SampleFormat::S16 => 2,
            SampleFormat::S24 => 3,
            SampleFormat::S32 | SampleFormat::F32 | SampleFormat::S24In32 => 4,
        }
    }
}

/// The format of a PCM stream at the backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u32,
    pub sample: SampleFormat,
    /// The Android channel mask (layout or index), for backends that map channel positions.
    pub channel_layout: AudioChannelLayout,
}

impl PcmFormat {
    pub fn frame_size(&self) -> usize {
        self.sample.bytes() * self.channels as usize
    }
    pub fn from_params(p: &StreamParams) -> Option<PcmFormat> {
        if p.format.type_ != audio_format_type::PCM {
            return None;
        }
        Some(PcmFormat {
            sample_rate: p.sample_rate as u32,
            channels: p.channel_layout.channel_count() as u32,
            sample: SampleFormat::from_pcm_type(p.format.pcm)?,
            channel_layout: p.channel_layout,
        })
    }
}

/// Settings shared by all streams of a module: what `setMasterVolume`, `setMasterMute`, `setMicMute` do.
#[derive(Debug)]
pub struct MixerState {
    master_volume: AtomicU32,
    master_mute: AtomicBool,
    mic_mute: AtomicBool,
}

impl Default for MixerState {
    fn default() -> Self {
        MixerState { master_volume: AtomicU32::new(1.0f32.to_bits()), master_mute: AtomicBool::new(false), mic_mute: AtomicBool::new(false) }
    }
}

impl MixerState {
    pub fn new() -> Arc<MixerState> {
        Arc::new(MixerState::default())
    }
    pub fn master_volume(&self) -> f32 {
        f32::from_bits(self.master_volume.load(Ordering::Relaxed))
    }
    pub fn set_master_volume(&self, v: f32) {
        self.master_volume.store(v.to_bits(), Ordering::Relaxed)
    }
    pub fn master_mute(&self) -> bool {
        self.master_mute.load(Ordering::Relaxed)
    }
    pub fn set_master_mute(&self, m: bool) {
        self.master_mute.store(m, Ordering::Relaxed)
    }
    pub fn mic_mute(&self) -> bool {
        self.mic_mute.load(Ordering::Relaxed)
    }
    pub fn set_mic_mute(&self, m: bool) {
        self.mic_mute.store(m, Ordering::Relaxed)
    }
}

/// Where the audio of an output stream goes.
pub trait PcmSink: Send {
    /// Starts (or resumes) playing: the first call after creation or after `standby`. Cheap if already started.
    fn start(&mut self) -> io::Result<()>;
    /// Plays `data` (a whole number of frames). May block until the device wants more data (that is the pacing of a
    /// real device). Returns the number of bytes accepted (`data.len()` unless the stream broke).
    fn write(&mut self, data: &[u8]) -> io::Result<usize>;
    /// Stops consuming without dropping the queued data (cork).
    fn pause(&mut self) -> io::Result<()>;
    /// Drops everything that was queued and not played yet.
    fn flush(&mut self) -> io::Result<()>;
    /// Blocks until everything queued was played.
    fn drain(&mut self) -> io::Result<()>;
    /// Releases the device (the host may suspend it); `start` re-acquires it.
    fn standby(&mut self) -> io::Result<()>;
    /// Output latency now (device buffer plus what is queued), microseconds, if known.
    fn latency_us(&mut self) -> Option<u64> {
        None
    }
    /// Frames that were actually presented (played) since the stream was created, if known.
    fn presented_frames(&mut self) -> Option<i64> {
        None
    }
    /// `master volume` (linear gain) and mute, applied by the backend if it can. Called when they change and after `start`.
    fn set_volume(&mut self, _gain: f32, _mute: bool) -> io::Result<()> {
        Ok(())
    }
    /// True if `write` blocks to the real-time rate of the device (no clock pacing needed on top).
    fn paces_itself(&self) -> bool;
    /// Releases everything.
    fn close(&mut self) {}
}

/// Where the audio of an input stream comes from.
pub trait PcmSource: Send {
    fn start(&mut self) -> io::Result<()>;
    /// Fills `out` (a whole number of frames) with captured audio, blocking until it is there if the source is real-time.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize>;
    fn pause(&mut self) -> io::Result<()>;
    /// Drops what was captured and not read yet.
    fn flush(&mut self) -> io::Result<()>;
    fn standby(&mut self) -> io::Result<()>;
    fn latency_us(&mut self) -> Option<u64> {
        None
    }
    fn paces_itself(&self) -> bool;
    fn close(&mut self) {}
}

/// Creates the backends of the streams a module opens.
pub trait BackendFactory: Send + Sync {
    fn open_sink(&self, params: &StreamParams, fmt: &PcmFormat, info: &StreamInfo) -> io::Result<Box<dyn PcmSink>>;
    fn open_source(&self, params: &StreamParams, fmt: &PcmFormat, info: &StreamInfo) -> io::Result<Box<dyn PcmSource>>;
}

/// What the HAL knows about the use of a stream (from the metadata of `openOutputStream`/`openInputStream`).
#[derive(Clone, Debug, Default)]
pub struct StreamInfo {
    /// `AudioUsage` of the first track (output) or `AudioSource` of the first track (input): -1 if unknown.
    pub usage_or_source: i32,
    pub content_type: i32,
    /// A name for the stream in the host's mixer.
    pub name: String,
}
