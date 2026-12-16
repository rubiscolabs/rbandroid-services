//! WAV capture (sink) and playback (source), for tests and for debugging a stream.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// The 44 byte header of a canonical WAV file.
pub fn wav_header(fmt: &PcmFormat, data_len: u32) -> [u8; 44] {
    let (tag, bits): (u16, u16) = match fmt.sample {
        SampleFormat::U8 => (1, 8),
        SampleFormat::S16 => (1, 16),
        SampleFormat::S24 => (1, 24),
        SampleFormat::S32 | SampleFormat::S24In32 => (1, 32),
        SampleFormat::F32 => (3, 32),
    };
    let block = fmt.frame_size() as u16;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36u32.wrapping_add(data_len)).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&tag.to_le_bytes());
    h[22..24].copy_from_slice(&(fmt.channels as u16).to_le_bytes());
    h[24..28].copy_from_slice(&fmt.sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&(fmt.sample_rate * block as u32).to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes());
    h[34..36].copy_from_slice(&bits.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

/// Parses a WAV file: the format and the byte range of the sample data.
pub fn parse_wav(b: &[u8]) -> Option<(PcmFormat, std::ops::Range<usize>)> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut fmt: Option<PcmFormat> = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " && len >= 16 && body + 16 <= b.len() {
            let tag = u16::from_le_bytes(b[body..body + 2].try_into().ok()?);
            let ch = u16::from_le_bytes(b[body + 2..body + 4].try_into().ok()?) as u32;
            let rate = u32::from_le_bytes(b[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes(b[body + 14..body + 16].try_into().ok()?);
            let sample = match (tag, bits) {
                (1, 8) => SampleFormat::U8,
                (1, 16) => SampleFormat::S16,
                (1, 24) => SampleFormat::S24,
                (1, 32) => SampleFormat::S32,
                (3, 32) => SampleFormat::F32,
                _ => return None,
            };
            let layout = match ch {
                1 => AudioChannelLayout::mono(),
                2 => AudioChannelLayout::stereo(),
                n => AudioChannelLayout::IndexMask(((1u64 << n) - 1) as i32),
            };
            fmt = Some(PcmFormat { sample_rate: rate, channels: ch, sample, channel_layout: layout });
        } else if id == b"data" {
            let end = (body + len).min(b.len());
            return Some((fmt?, body..end));
        }
        pos = body + len + (len & 1);
    }
    None
}

/// Writes everything it is given into a WAV file; the header is finalized on `flush`, `standby`, `close` and drop.
pub struct WavSink {
    file: File,
    fmt: PcmFormat,
    data_len: u64,
    pub path: PathBuf,
}

impl WavSink {
    pub fn create(path: impl AsRef<Path>, fmt: PcmFormat) -> io::Result<WavSink> {
        let mut file = File::create(path.as_ref())?;
        file.write_all(&wav_header(&fmt, 0))?;
        Ok(WavSink { file, fmt, data_len: 0, path: path.as_ref().to_path_buf() })
    }

    fn patch_header(&mut self) -> io::Result<()> {
        let end = self.file.stream_position()?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&wav_header(&self.fmt, self.data_len.min(u32::MAX as u64) as u32))?;
        self.file.seek(SeekFrom::Start(end))?;
        Ok(())
    }
}

impl Drop for WavSink {
    fn drop(&mut self) {
        let _ = self.patch_header();
    }
}

impl PcmSink for WavSink {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.file.write_all(data)?;
        self.data_len += data.len() as u64;
        Ok(data.len())
    }
    fn pause(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        // nothing is queued: the data is already in the file
        self.patch_header()
    }
    fn drain(&mut self) -> io::Result<()> {
        self.patch_header()
    }
    fn standby(&mut self) -> io::Result<()> {
        self.patch_header()
    }
    fn paces_itself(&self) -> bool {
        false
    }
    fn close(&mut self) {
        let _ = self.patch_header();
    }
}

/// Plays a WAV file as the microphone: the file in a loop (or silence once it ended with `looping == false`).
pub struct WavSource {
    data: Vec<u8>,
    pos: usize,
    looping: bool,
    pub fmt: PcmFormat,
}

impl WavSource {
    pub fn open(path: impl AsRef<Path>, looping: bool) -> io::Result<WavSource> {
        let mut raw = Vec::new();
        File::open(path)?.read_to_end(&mut raw)?;
        let (fmt, range) = parse_wav(&raw).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a PCM WAV file"))?;
        Ok(WavSource { data: raw[range].to_vec(), pos: 0, looping, fmt })
    }
    pub fn from_samples(fmt: PcmFormat, data: Vec<u8>, looping: bool) -> WavSource {
        WavSource { data, pos: 0, looping, fmt }
    }
}

impl PcmSource for WavSource {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < out.len() {
            if self.pos >= self.data.len() {
                if self.looping && !self.data.is_empty() {
                    self.pos = 0;
                } else {
                    out[n..].fill(if self.fmt.sample == SampleFormat::U8 { 0x80 } else { 0 });
                    break;
                }
            }
            let k = (out.len() - n).min(self.data.len() - self.pos);
            out[n..n + k].copy_from_slice(&self.data[self.pos..self.pos + k]);
            self.pos += k;
            n += k;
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

/// A factory writing every output stream to `dir/rbaudio-N-out.wav` and reading every input stream from
/// `input_wav` (or silence).
pub struct WavBackend {
    pub dir: PathBuf,
    pub input_wav: Option<PathBuf>,
    counter: AtomicU32,
}

impl WavBackend {
    pub fn new(dir: impl Into<PathBuf>) -> WavBackend {
        WavBackend { dir: dir.into(), input_wav: None, counter: AtomicU32::new(0) }
    }
}

impl BackendFactory for WavBackend {
    fn open_sink(&self, _p: &StreamParams, fmt: &PcmFormat, _i: &StreamInfo) -> io::Result<Box<dyn PcmSink>> {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(WavSink::create(self.dir.join(format!("rbaudio-{n}-out.wav")), *fmt)?))
    }
    fn open_source(&self, _p: &StreamParams, fmt: &PcmFormat, _i: &StreamInfo) -> io::Result<Box<dyn PcmSource>> {
        match &self.input_wav {
            Some(p) => Ok(Box::new(WavSource::open(p, true)?)),
            None => Ok(Box::new(super::null::NullSource::new(*fmt))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt() -> PcmFormat {
        PcmFormat { sample_rate: 44100, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() }
    }

    #[test]
    fn header_bytes_and_parse() {
        let h = wav_header(&fmt(), 1000);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 1036);
        assert_eq!(&h[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes(h[20..22].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 44100 * 4);
        assert_eq!(u16::from_le_bytes(h[32..34].try_into().unwrap()), 4);
        let mut file = h.to_vec();
        file.extend(vec![0u8; 1000]);
        let (f, r) = parse_wav(&file).unwrap();
        assert_eq!(f, fmt());
        assert_eq!(r, 44..1044);
        assert!(parse_wav(b"RIFF").is_none());
        let fl = PcmFormat { sample: SampleFormat::F32, ..fmt() };
        let mut file = wav_header(&fl, 8).to_vec();
        file.extend([0u8; 8]);
        assert_eq!(parse_wav(&file).unwrap().0.sample, SampleFormat::F32);
    }

    #[test]
    fn sink_finalizes_the_header_and_source_loops() {
        let dir = std::env::temp_dir().join(format!("rbaudio-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        {
            let mut s = WavSink::create(&path, fmt()).unwrap();
            s.write(&[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
            s.write(&[9, 10, 11, 12]).unwrap();
            s.standby().unwrap();
            // readable while still open
            let raw = std::fs::read(&path).unwrap();
            let (_, r) = parse_wav(&raw).unwrap();
            assert_eq!(&raw[r], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        }
        let mut src = WavSource::open(&path, true).unwrap();
        let mut out = [0u8; 16];
        assert_eq!(src.read(&mut out).unwrap(), 16);
        assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 1, 2, 3, 4]);
        let mut once = WavSource::open(&path, false).unwrap();
        once.read(&mut out).unwrap();
        assert_eq!(&out[12..], &[0, 0, 0, 0], "silence after the end");
        std::fs::remove_dir_all(&dir).ok();
    }
}
