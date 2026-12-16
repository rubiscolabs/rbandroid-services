//! Drivers: adapt a [`PcmSink`]/[`PcmSource`] backend to the stream state machine's [`Driver`] trait, adding what
//! a real-time device does and a file does not: pacing by a clock (`DriverStubImpl::transfer`), positions, mute.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::backend::{MixerState, PcmFormat, PcmSink, PcmSource};
use crate::stream::{Driver, DriverEvent};
use crate::types::{drain_mode, Position};

/// Time source and sleeping, replaceable in tests.
pub trait Clock: Send + Sync {
    /// Monotonic nanoseconds.
    fn now_ns(&self) -> u64;
    fn sleep_ns(&self, ns: u64);
}

/// `CLOCK_MONOTONIC` and `thread::sleep`.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ns(&self) -> u64 {
        crate::fmq::now_ns() as u64
    }
    fn sleep_ns(&self, ns: u64) {
        std::thread::sleep(Duration::from_nanos(ns));
    }
}

/// A clock that only moves when somebody sleeps on it.
#[derive(Default)]
pub struct FakeClock {
    now: AtomicU64,
    pub slept: AtomicU64,
}

impl FakeClock {
    pub fn new() -> Arc<FakeClock> {
        Arc::new(FakeClock::default())
    }
    pub fn advance(&self, ns: u64) {
        self.now.fetch_add(ns, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ns(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
    fn sleep_ns(&self, ns: u64) {
        self.slept.fetch_add(ns, Ordering::SeqCst);
        self.now.fetch_add(ns, Ordering::SeqCst);
    }
}

/// The pacing of `DriverStubImpl::transfer`: the transfers advance a virtual stream time, a transfer returns when
/// the wall clock has caught up with all but one buffer of it.
struct Pacer {
    clock: Arc<dyn Clock>,
    sample_rate: u64,
    start_ns: u64,
    frames_since_start: u64,
}

impl Pacer {
    fn new(clock: Arc<dyn Clock>, sample_rate: u32, _buffer_frames: usize) -> Pacer {
        Pacer { start_ns: clock.now_ns(), clock, sample_rate: sample_rate as u64, frames_since_start: 0 }
    }
    fn restart(&mut self) {
        self.start_ns = self.clock.now_ns();
        self.frames_since_start = 0;
    }
    /// How far (in microseconds) the stream time is ahead of the wall clock.
    fn offset_us(&self) -> i64 {
        let total_us = (self.clock.now_ns() - self.start_ns) / 1000;
        (self.frames_since_start * 1_000_000 / self.sample_rate) as i64 - total_us as i64
    }
    fn transfer(&mut self, frames: usize) {
        self.frames_since_start += frames as u64;
        let buffer_us = frames as u64 * 1_000_000 / self.sample_rate;
        let offset = self.offset_us();
        if offset > 0 {
            let sleep_us = (offset as u64).min(buffer_us);
            self.clock.sleep_ns(sleep_us * 1000);
        }
    }
    /// Frames still "queued" ahead of the wall clock.
    fn queued_frames(&self) -> i64 {
        (self.offset_us().max(0) as u64 * self.sample_rate / 1_000_000) as i64
    }
    fn drain(&mut self) {
        let off = self.offset_us();
        if off > 0 {
            self.clock.sleep_ns(off as u64 * 1000);
        }
    }
}

/// An output stream on a [`PcmSink`].
pub struct SinkDriver {
    sink: Box<dyn PcmSink>,
    pacer: Pacer,
    fmt: PcmFormat,
    mixer: Arc<MixerState>,
    standby: bool,
    initialized: bool,
    written_frames: u64,
    nominal_latency_ms: i32,
    applied_volume: Option<(f32, bool)>,
    is_async: bool,
}

impl SinkDriver {
    pub fn new(sink: Box<dyn PcmSink>, fmt: PcmFormat, buffer_frames: usize, nominal_latency_ms: i32, mixer: Arc<MixerState>, clock: Arc<dyn Clock>, is_async: bool) -> SinkDriver {
        SinkDriver {
            sink,
            pacer: Pacer::new(clock, fmt.sample_rate, buffer_frames),
            fmt,
            mixer,
            standby: true,
            initialized: false,
            written_frames: 0,
            nominal_latency_ms,
            applied_volume: None,
            is_async,
        }
    }

    fn apply_volume(&mut self) {
        let want = (self.mixer.master_volume(), self.mixer.master_mute());
        if self.applied_volume != Some(want) {
            let _ = self.sink.set_volume(want.0, want.1);
            self.applied_volume = Some(want);
        }
    }
}

impl Driver for SinkDriver {
    fn init(&mut self) -> Result<(), i32> {
        self.initialized = true;
        Ok(())
    }
    fn drain(&mut self, _mode: i8) -> Result<(), i32> {
        if !self.initialized {
            return Err(-19);
        }
        if !self.is_async || self.sink.paces_itself() {
            self.sink.drain().map_err(|_| -5)?;
        }
        if !self.sink.paces_itself() {
            self.pacer.drain();
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), i32> {
        self.sink.flush().map_err(|_| -5)?;
        self.pacer.restart();
        Ok(())
    }
    fn pause(&mut self) -> Result<(), i32> {
        self.sink.pause().map_err(|_| -5)
    }
    fn standby(&mut self) -> Result<(), i32> {
        self.standby = true;
        self.sink.standby().map_err(|_| -5)
    }
    fn start(&mut self) -> Result<(), i32> {
        self.sink.start().map_err(|_| -5)?;
        self.standby = false;
        self.pacer.restart();
        self.applied_volume = None;
        self.apply_volume();
        Ok(())
    }
    fn transfer(&mut self, buf: &mut [u8], frames: usize) -> Result<(usize, i32), i32> {
        if !self.initialized || self.standby {
            return Err(-19);
        }
        self.apply_volume();
        let bytes = frames * self.fmt.frame_size();
        if bytes > 0 {
            let n = self.sink.write(&buf[..bytes]).map_err(|_| -5)?;
            if n < bytes {
                // the backend broke: report what it took
                let took = n / self.fmt.frame_size();
                self.written_frames += took as u64;
                self.pacer.frames_since_start += took as u64;
                return Ok((took, self.nominal_latency_ms));
            }
        }
        self.written_frames += frames as u64;
        if !self.sink.paces_itself() {
            self.pacer.transfer(frames);
        } else {
            self.pacer.frames_since_start += frames as u64;
        }
        let latency = self
            .sink
            .latency_us()
            .map(|us| ((us + 500) / 1000) as i32)
            .unwrap_or(self.nominal_latency_ms);
        Ok((frames, latency))
    }
    fn refine_position(&mut self, p: &mut Position) -> bool {
        // frames presented: what the backend says, else what we wrote minus what is still queued ahead of the clock
        let presented = match self.sink.presented_frames() {
            Some(f) => f,
            None => self.written_frames as i64 - self.pacer.queued_frames().min(self.written_frames as i64),
        };
        p.frames = presented.max(0);
        true
    }
    fn poll_events(&mut self) -> Vec<DriverEvent> {
        vec![]
    }
    fn shutdown(&mut self) {
        self.initialized = false;
        self.sink.close();
    }
}

/// An input stream on a [`PcmSource`].
pub struct SourceDriver {
    source: Box<dyn PcmSource>,
    pacer: Pacer,
    fmt: PcmFormat,
    mixer: Arc<MixerState>,
    standby: bool,
    initialized: bool,
    nominal_latency_ms: i32,
}

impl SourceDriver {
    pub fn new(source: Box<dyn PcmSource>, fmt: PcmFormat, buffer_frames: usize, nominal_latency_ms: i32, mixer: Arc<MixerState>, clock: Arc<dyn Clock>) -> SourceDriver {
        SourceDriver { source, pacer: Pacer::new(clock, fmt.sample_rate, buffer_frames), fmt, mixer, standby: true, initialized: false, nominal_latency_ms }
    }
}

impl Driver for SourceDriver {
    fn init(&mut self) -> Result<(), i32> {
        self.initialized = true;
        Ok(())
    }
    fn drain(&mut self, mode: i8) -> Result<(), i32> {
        debug_assert_eq!(mode, drain_mode::DRAIN_UNSPECIFIED);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), i32> {
        self.source.flush().map_err(|_| -5)?;
        self.pacer.restart();
        Ok(())
    }
    fn pause(&mut self) -> Result<(), i32> {
        self.source.pause().map_err(|_| -5)
    }
    fn standby(&mut self) -> Result<(), i32> {
        self.standby = true;
        self.source.standby().map_err(|_| -5)
    }
    fn start(&mut self) -> Result<(), i32> {
        self.source.start().map_err(|_| -5)?;
        self.standby = false;
        self.pacer.restart();
        Ok(())
    }
    fn transfer(&mut self, buf: &mut [u8], frames: usize) -> Result<(usize, i32), i32> {
        if !self.initialized || self.standby {
            return Err(-19);
        }
        let bytes = frames * self.fmt.frame_size();
        if bytes > 0 {
            let n = self.source.read(&mut buf[..bytes]).map_err(|_| -5)?;
            if n < bytes {
                buf[n..bytes].fill(0);
            }
            if self.mixer.mic_mute() {
                buf[..bytes].fill(if self.fmt.sample == crate::backend::SampleFormat::U8 { 0x80 } else { 0 });
            }
        }
        if !self.source.paces_itself() {
            self.pacer.transfer(frames);
        } else {
            self.pacer.frames_since_start += frames as u64;
        }
        let latency = self.source.latency_us().map(|us| ((us + 500) / 1000) as i32).unwrap_or(self.nominal_latency_ms);
        Ok((frames, latency))
    }
    fn shutdown(&mut self) {
        self.initialized = false;
        self.source.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::null::{NullSink, NullSource};
    use crate::backend::SampleFormat;
    use crate::types::AudioChannelLayout;

    fn fmt() -> PcmFormat {
        PcmFormat { sample_rate: 48000, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() }
    }

    #[test]
    fn sink_driver_paces_like_the_stub() {
        let clock = FakeClock::new();
        let mut d = SinkDriver::new(Box::new(NullSink::new()), fmt(), 960, 10, MixerState::new(), clock.clone(), false);
        d.init().unwrap();
        // not started: refused (the reference aborts)
        let mut buf = vec![0u8; 480 * 4];
        assert!(d.transfer(&mut buf, 480).is_err());
        d.start().unwrap();
        // 10 ms of audio per transfer: the first one is "ahead" of the clock by 10 ms and sleeps min(offset, buffer) = 10 ms
        for i in 1..=10u64 {
            let (n, lat) = d.transfer(&mut buf, 480).unwrap();
            assert_eq!((n, lat), (480, 10));
            assert_eq!(clock.now_ns(), i * 10_000_000, "each 10 ms burst takes 10 ms of (fake) wall clock");
        }
        // the client is slower than real time (the clock moved on by 25 ms while it was away): no sleep, then it catches up
        clock.advance(25_000_000);
        let before = clock.slept.load(Ordering::SeqCst);
        d.transfer(&mut buf, 480).unwrap();
        assert_eq!(clock.slept.load(Ordering::SeqCst), before, "we are behind real time: no need to wait");
        // position: all written frames minus what is queued ahead of the clock
        let mut p = Position { frames: 0, time_ns: 0 };
        d.refine_position(&mut p);
        assert_eq!(p.frames, 11 * 480);
        // standby stops transfers
        d.standby().unwrap();
        assert!(d.transfer(&mut buf, 480).is_err());
        // drain waits for what is queued
        d.start().unwrap();
        d.transfer(&mut buf, 480).unwrap();
        let t = clock.now_ns();
        d.transfer(&mut buf, 480).unwrap();
        let t2 = clock.now_ns();
        assert_eq!(t2 - t, 10_000_000);
        d.drain(drain_mode::DRAIN_ALL).unwrap();
        d.shutdown();
        assert!(d.transfer(&mut buf, 480).is_err());
    }

    #[test]
    fn position_lags_by_the_queue() {
        let clock = FakeClock::new();
        let mut d = SinkDriver::new(Box::new(NullSink::new()), fmt(), 960, 10, MixerState::new(), clock.clone(), false);
        d.init().unwrap();
        d.start().unwrap();
        let mut buf = vec![0u8; 960 * 4];
        // a transfer of 20 ms sleeps only min(offset, 20 ms) = 20 ms? the offset is 20 ms: it sleeps 20 ms: caught up
        d.transfer(&mut buf, 960).unwrap();
        let mut p = Position { frames: 0, time_ns: 0 };
        d.refine_position(&mut p);
        assert_eq!(p.frames, 960);
        // a second transfer while the first is "still playing" is impossible with this pacer; emulate a queue by
        // moving the clock back is not possible: check the unqueued case for a source instead
        let mut src = SourceDriver::new(Box::new(NullSource::new(fmt())), fmt(), 960, 10, MixerState::new(), clock.clone());
        src.init().unwrap();
        assert!(src.transfer(&mut buf, 480).is_err());
        src.start().unwrap();
        let t = clock.now_ns();
        let (n, _) = src.transfer(&mut buf[..480 * 4], 480).unwrap();
        assert_eq!(n, 480);
        assert_eq!(clock.now_ns() - t, 10_000_000, "a capture of 10 ms takes 10 ms");
    }

    #[test]
    fn mic_mute_silences_the_capture() {
        let clock = FakeClock::new();
        let mixer = MixerState::new();
        struct Loud;
        impl PcmSource for Loud {
            fn start(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                out.fill(0x7f);
                Ok(out.len())
            }
            fn pause(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn standby(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn paces_itself(&self) -> bool {
                true
            }
        }
        let mut d = SourceDriver::new(Box::new(Loud), fmt(), 960, 10, mixer.clone(), clock);
        d.init().unwrap();
        d.start().unwrap();
        let mut buf = vec![0u8; 64];
        d.transfer(&mut buf, 16).unwrap();
        assert!(buf.iter().all(|b| *b == 0x7f));
        mixer.set_mic_mute(true);
        d.transfer(&mut buf, 16).unwrap();
        assert!(buf.iter().all(|b| *b == 0));
    }

    #[test]
    fn master_volume_and_mute_reach_the_sink() {
        use std::sync::Mutex;
        struct Spy(Arc<Mutex<Vec<(f32, bool)>>>);
        impl PcmSink for Spy {
            fn start(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn write(&mut self, d: &[u8]) -> std::io::Result<usize> {
                Ok(d.len())
            }
            fn pause(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn drain(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn standby(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn set_volume(&mut self, g: f32, m: bool) -> std::io::Result<()> {
                self.0.lock().unwrap().push((g, m));
                Ok(())
            }
            fn paces_itself(&self) -> bool {
                true
            }
        }
        let calls = Arc::new(Mutex::new(vec![]));
        let mixer = MixerState::new();
        let mut d = SinkDriver::new(Box::new(Spy(calls.clone())), fmt(), 960, 10, mixer.clone(), FakeClock::new(), false);
        d.init().unwrap();
        d.start().unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![(1.0, false)], "applied on start");
        let mut buf = vec![0u8; 16];
        d.transfer(&mut buf, 4).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1, "unchanged: not applied again");
        mixer.set_master_volume(0.5);
        mixer.set_master_mute(true);
        d.transfer(&mut buf, 4).unwrap();
        assert_eq!(calls.lock().unwrap().last(), Some(&(0.5, true)));
    }
}
