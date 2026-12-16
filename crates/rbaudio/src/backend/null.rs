//! The null backend: sink discards, source delivers silence. Paced by the driver's clock like `StreamStub`
//! (`paces_itself() == false`).

use std::io;

use super::*;

pub struct NullSink {
    pub bytes_written: u64,
}

impl NullSink {
    pub fn new() -> NullSink {
        NullSink { bytes_written: 0 }
    }
}

impl Default for NullSink {
    fn default() -> Self {
        Self::new()
    }
}

impl PcmSink for NullSink {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.bytes_written += data.len() as u64;
        Ok(data.len())
    }
    fn pause(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn drain(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn standby(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn paces_itself(&self) -> bool {
        false
    }
}

/// Silence, or (with `tone_hz`) a sine wave for 16 bit and float formats.
pub struct NullSource {
    fmt: PcmFormat,
    tone_hz: Option<f32>,
    phase: f64,
}

impl NullSource {
    pub fn new(fmt: PcmFormat) -> NullSource {
        NullSource { fmt, tone_hz: None, phase: 0.0 }
    }
    pub fn with_tone(fmt: PcmFormat, hz: f32) -> NullSource {
        NullSource { fmt, tone_hz: Some(hz), phase: 0.0 }
    }
}

impl PcmSource for NullSource {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Some(hz) = self.tone_hz else {
            // silence: zero for signed formats, 0x80 for unsigned 8 bit
            let fill = if self.fmt.sample == SampleFormat::U8 { 0x80 } else { 0 };
            out.fill(fill);
            return Ok(out.len());
        };
        let fs = self.fmt.frame_size();
        let step = 2.0 * std::f64::consts::PI * hz as f64 / self.fmt.sample_rate as f64;
        for frame in out.chunks_exact_mut(fs) {
            let v = (self.phase.sin() * 0.25) as f32;
            self.phase += step;
            for ch in frame.chunks_exact_mut(self.fmt.sample.bytes()) {
                match self.fmt.sample {
                    SampleFormat::S16 => ch.copy_from_slice(&((v * 32767.0) as i16).to_le_bytes()),
                    SampleFormat::F32 => ch.copy_from_slice(&v.to_le_bytes()),
                    _ => ch.fill(0),
                }
            }
        }
        Ok(out.len())
    }
    fn pause(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn standby(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn paces_itself(&self) -> bool {
        false
    }
}

/// A factory of null sinks and sources.
#[derive(Default)]
pub struct NullBackend;

impl BackendFactory for NullBackend {
    fn open_sink(&self, _p: &StreamParams, _fmt: &PcmFormat, _i: &StreamInfo) -> io::Result<Box<dyn PcmSink>> {
        Ok(Box::new(NullSink::new()))
    }
    fn open_source(&self, _p: &StreamParams, fmt: &PcmFormat, _i: &StreamInfo) -> io::Result<Box<dyn PcmSource>> {
        Ok(Box::new(NullSource::new(*fmt)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt() -> PcmFormat {
        PcmFormat { sample_rate: 48000, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() }
    }

    #[test]
    fn sink_counts_and_source_is_silent() {
        let mut s = NullSink::new();
        assert_eq!(s.write(&[1u8; 100]).unwrap(), 100);
        assert_eq!(s.bytes_written, 100);
        assert!(!s.paces_itself());
        let mut src = NullSource::new(fmt());
        let mut b = [7u8; 64];
        assert_eq!(src.read(&mut b).unwrap(), 64);
        assert!(b.iter().all(|x| *x == 0));
        let mut u8src = NullSource::new(PcmFormat { sample: SampleFormat::U8, ..fmt() });
        u8src.read(&mut b).unwrap();
        assert!(b.iter().all(|x| *x == 0x80));
    }

    #[test]
    fn tone_has_the_right_period() {
        let mut src = NullSource::with_tone(fmt(), 480.0);
        let mut b = vec![0u8; 4 * 480];
        src.read(&mut b).unwrap();
        // 480 Hz at 48 kHz: 100 frames per period; samples 0 and 100 are both ~0 and sample 25 is the peak (0.25 * 32767)
        let s = |i: usize| i16::from_le_bytes([b[i * 4], b[i * 4 + 1]]);
        assert!(s(0).abs() < 100 && s(100).abs() < 100);
        assert!((s(25) as i32 - 8191).abs() < 100, "{}", s(25));
        assert!((s(75) as i32 + 8191).abs() < 100);
        // both channels carry it
        assert_eq!(&b[0..2], &b[2..4]);
    }
}
