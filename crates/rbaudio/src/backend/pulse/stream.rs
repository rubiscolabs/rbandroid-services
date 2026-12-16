//! [`PulseSink`] and [`PulseSource`]: HAL streams as PulseAudio playback and record streams.
//!
//! One connection per stream (`conn`), created at `start` and dropped at `standby`, so the host sees a client only
//! while Android plays or records and may suspend the device otherwise. If the server goes away, the sink keeps
//! pace with the real time and discards (so Android never blocks on a missing host audio server) and reconnects at
//! `reconnect_interval`; the source delivers silence.
//!
//! Flow control is the protocol's: the server asks for audio with `REQUEST` commands, we write at most what was
//! requested, and a `write` blocks while the server does not ask for more: that is what paces the stream at the
//! speed of the real device (`paces_itself() == true`).

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::conn::{default_socket_path, PaConnection};
use super::proto::*;
use crate::backend::*;
use crate::module::StreamParams;

#[derive(Clone, Debug)]
pub struct PulseConfig {
    /// The server's native socket. `None`: `$PULSE_SERVER` / `$XDG_RUNTIME_DIR/pulse/native`.
    pub socket: Option<PathBuf>,
    pub cookie: Option<PathBuf>,
    /// Sink / source to play to / record from. `None`: the server's default (the host's routing decides).
    pub sink: Option<String>,
    pub source: Option<String>,
    /// `application.name` of the client.
    pub client_name: String,
    /// The latency asked for (`tlength` / `fragsize`).
    pub target_latency_ms: u32,
    /// Create the playback streams muted (tests against a real server: silent).
    pub start_muted: bool,
    /// Timeout of a request/reply.
    pub io_timeout: Duration,
    /// How long a write waits for the server to ask for data before dropping the data.
    pub stall_timeout: Duration,
    /// How soon a failed connection is retried.
    pub reconnect_interval: Duration,
}

impl Default for PulseConfig {
    fn default() -> Self {
        PulseConfig {
            socket: None,
            cookie: None,
            sink: None,
            source: None,
            client_name: "Android".into(),
            target_latency_ms: 40,
            start_muted: false,
            io_timeout: Duration::from_secs(2),
            stall_timeout: Duration::from_millis(500),
            reconnect_interval: Duration::from_secs(2),
        }
    }
}

impl PulseConfig {
    fn socket_path(&self) -> Option<PathBuf> {
        self.socket.clone().or_else(default_socket_path)
    }
}

/// `pa_sample_format_t` of a HAL sample format.
pub fn pa_sample_format(s: SampleFormat) -> u8 {
    match s {
        SampleFormat::U8 => sample_format::U8,
        SampleFormat::S16 => sample_format::S16LE,
        SampleFormat::S24 => sample_format::S24LE,
        SampleFormat::S32 => sample_format::S32LE,
        SampleFormat::F32 => sample_format::FLOAT32LE,
        SampleFormat::S24In32 => sample_format::S24_32LE,
    }
}

/// `media.role` for an `AudioUsage` (module-stream-restore and the host's policies use it).
pub fn media_role(usage: i32) -> &'static str {
    match usage {
        2 | 3 | 16 => "phone",
        4..=10 | 13 => "event",
        11 => "a11y",
        14 => "game",
        _ => "music",
    }
}

struct LiveStream {
    channel: u32,
    index: u32,
    tlength: u32,
}

#[derive(Clone, Copy)]
struct Timing {
    at: Instant,
    queued_frames: f64,
    written_at: i64,
    playing: bool,
}

fn client_props(cfg: &PulseConfig) -> Vec<(&str, &str)> {
    vec![
        ("application.name", cfg.client_name.as_str()),
        ("application.id", "org.rubisco.android.audiohal"),
        ("application.process.binary", "rbaudio-hal"),
        ("media.software", "Rubisco Android audio HAL"),
    ]
}

fn target_bytes(cfg: &PulseConfig, fmt: &PcmFormat) -> u32 {
    let frames = fmt.sample_rate as u64 * cfg.target_latency_ms as u64 / 1000;
    (frames * fmt.frame_size() as u64) as u32
}

pub struct PulseSink {
    cfg: PulseConfig,
    fmt: PcmFormat,
    info: StreamInfo,
    conn: Option<PaConnection>,
    stream: Option<LiveStream>,
    corked: bool,
    started: bool,
    gain: f32,
    mute: bool,
    applied: Option<(f32, bool)>,
    timing: Option<Timing>,
    written_frames: i64,
    dropped_bytes: u64,
    last_connect_attempt: Option<Instant>,
}

impl PulseSink {
    pub fn new(cfg: PulseConfig, fmt: PcmFormat, info: StreamInfo) -> PulseSink {
        PulseSink {
            cfg,
            fmt,
            info,
            conn: None,
            stream: None,
            corked: false,
            started: false,
            gain: 1.0,
            mute: false,
            applied: None,
            timing: None,
            written_frames: 0,
            dropped_bytes: 0,
            last_connect_attempt: None,
        }
    }

    /// Bytes that were dropped because the server did not take them (stalls, no server).
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    pub fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    fn drop_connection(&mut self) {
        self.conn = None;
        self.stream = None;
        self.timing = None;
        self.applied = None;
    }

    /// Makes sure there is a live stream. `Ok(false)` if the server is not reachable (the caller discards).
    fn ensure_stream(&mut self) -> io::Result<bool> {
        if let (Some(s), Some(c)) = (&self.stream, &self.conn) {
            if c.chans.get(&s.channel).is_some_and(|ch| ch.killed) {
                self.stream = None;
                // the stream died, the connection may live: delete the channel state and recreate below
                if let Some(c) = &mut self.conn {
                    c.chans.clear();
                }
            }
        }
        if self.stream.is_some() {
            return Ok(true);
        }
        if self.conn.is_none() {
            if let Some(t) = self.last_connect_attempt {
                if t.elapsed() < self.cfg.reconnect_interval {
                    return Ok(false);
                }
            }
            let Some(path) = self.cfg.socket_path() else { return Ok(false) };
            match PaConnection::connect(&path, self.cfg.cookie.as_deref(), &client_props(&self.cfg), self.cfg.io_timeout) {
                Ok(c) => {
                    self.last_connect_attempt = None;
                    self.conn = Some(c);
                }
                Err(_) => {
                    self.last_connect_attempt = Some(Instant::now());
                    return Ok(false);
                }
            }
        }
        match self.create_stream() {
            Ok(s) => {
                self.stream = Some(s);
                self.corked = false;
                Ok(true)
            }
            Err(_) => {
                self.drop_connection();
                self.last_connect_attempt = Some(Instant::now());
                Ok(false)
            }
        }
    }

    fn create_stream(&mut self) -> Result<LiveStream, ProtoError> {
        let fmt = self.fmt;
        let muted = self.mute || self.cfg.start_muted;
        let mut flags = stream_flags::ADJUST_LATENCY;
        if muted {
            flags |= stream_flags::START_MUTED;
        }
        let tl = target_bytes(&self.cfg, &fmt);
        let spec = SampleSpec { format: pa_sample_format(fmt.sample), channels: fmt.channels as u8, rate: fmt.sample_rate };
        let req = CreateStream {
            playback: true,
            spec,
            map: channel_map_for(&fmt.channel_layout, fmt.channels as usize),
            device: self.cfg.sink.clone(),
            maxlength: u32::MAX,
            corked: false,
            tlength: tl,
            prebuf: 0,
            minreq: u32::MAX,
            volume: Some(volume_from_linear(self.gain)),
            muted: if muted { Some(true) } else { None },
            flags,
            props: vec![
                ("media.name".into(), self.info.name.clone()),
                ("media.role".into(), media_role(self.info.usage_or_source).into()),
                ("media.software".into(), "Rubisco Android audio HAL".into()),
                // WirePlumber's stream restore would save and restore the volume/mute of the Android streams under
                // the media role: the Android mixer owns those, the host's mixer settings must not be touched.
                ("state.restore-props".into(), "false".into()),
                ("state.restore-target".into(), "false".into()),
                // a real PulseAudio's module-stream-restore keys on the media role by default: use a key of our own
                ("module-stream-restore.id".into(), "sink-input-by-rbaudio-android".into()),
            ],
        };
        let io_timeout = self.cfg.io_timeout;
        let conn = self.conn.as_mut().expect("connected");
        let tag = conn.new_tag();
        let reply = conn.request(tag, &create_stream_request(tag, &req), io_timeout)?;
        let created = parse_created_stream(&reply, true, conn.version)?;
        conn.chans.insert(
            created.channel,
            super::conn::ChanState { playback: true, requested: created.requested_bytes as i64, ..Default::default() },
        );
        self.applied = Some((self.gain, muted));
        Ok(LiveStream { channel: created.channel, index: created.index, tlength: created.tlength })
    }

    fn simple_request(&mut self, f: impl FnOnce(u32) -> Vec<u8>) -> Result<(), ProtoError> {
        let t = self.cfg.io_timeout;
        let Some(c) = self.conn.as_mut() else { return Ok(()) };
        let tag = c.new_tag();
        let bytes = f(tag);
        match c.request(tag, &bytes, t) {
            Ok(_) => Ok(()),
            Err(ProtoError::Server(_)) => Ok(()), // e.g. a stream that is already gone
            Err(e) => Err(e),
        }
    }

    fn apply_volume(&mut self) {
        let want = (self.gain, self.mute || self.cfg.start_muted);
        if self.applied == Some(want) {
            return;
        }
        let Some(s) = &self.stream else { return };
        let (index, channels) = (s.index, self.fmt.channels as usize);
        let (prev_gain, prev_mute) = self.applied.unwrap_or((f32::NAN, !want.1));
        if let Some(c) = self.conn.as_mut() {
            let mut ok = true;
            if prev_gain != want.0 {
                let tag = c.new_tag();
                ok &= c.send_no_reply(tag, &sink_input_volume_request(tag, index, channels, volume_from_linear(want.0))).is_ok();
            }
            if prev_mute != want.1 {
                let tag = c.new_tag();
                ok &= c.send_no_reply(tag, &sink_input_mute_request(tag, index, want.1)).is_ok();
            }
            if ok {
                self.applied = Some(want);
            }
        }
    }

    /// Sleeps for the duration of `bytes` of audio: the sink is gone, the stream still runs in real time.
    fn discard_paced(&mut self, bytes: usize) {
        self.dropped_bytes += bytes as u64;
        let frames = bytes / self.fmt.frame_size();
        std::thread::sleep(Duration::from_micros(frames as u64 * 1_000_000 / self.fmt.sample_rate as u64));
    }

    fn update_timing(&mut self) {
        let max_age = Duration::from_millis(20);
        if self.timing.is_some_and(|t| t.at.elapsed() < max_age) {
            return;
        }
        let Some(s) = &self.stream else { return };
        let channel = s.channel;
        let io = Duration::from_millis(200).min(self.cfg.io_timeout);
        let Some(c) = self.conn.as_mut() else { return };
        let tag = c.new_tag();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let req = latency_request(tag, true, channel, now.as_secs() as u32, now.subsec_micros());
        match c.request(tag, &req, io).and_then(|r| parse_latency(&r, true, c.version)) {
            Ok(l) => {
                let fs = self.fmt.frame_size() as f64;
                let queued_bytes = (l.write_index - l.read_index).max(0) as f64;
                let sink_frames = l.sink_usec as f64 * self.fmt.sample_rate as f64 / 1e6;
                self.timing = Some(Timing { at: Instant::now(), queued_frames: queued_bytes / fs + sink_frames, written_at: self.written_frames, playing: l.playing });
            }
            Err(ProtoError::Closed) | Err(ProtoError::Io(_)) => self.drop_connection(),
            Err(_) => {}
        }
    }

    fn queued_frames_now(&self) -> Option<f64> {
        let t = self.timing?;
        let elapsed = if t.playing { t.at.elapsed().as_secs_f64() * self.fmt.sample_rate as f64 } else { 0.0 };
        Some((t.queued_frames - elapsed).max(0.0) + (self.written_frames - t.written_at) as f64)
    }
}

impl PcmSink for PulseSink {
    fn start(&mut self) -> io::Result<()> {
        self.started = true;
        if self.ensure_stream()? && self.corked {
            let ch = self.stream.as_ref().map(|s| s.channel);
            if let Some(ch) = ch {
                if self.simple_request(|tag| cork_request(tag, true, ch, false)).is_err() {
                    self.drop_connection();
                } else {
                    self.corked = false;
                }
            }
        }
        self.apply_volume();
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let fs = self.fmt.frame_size();
        let total = data.len() - data.len() % fs;
        if !self.started {
            self.start()?;
        }
        if self.stream.is_some() && self.corked {
            self.start()?;
        }
        let mut off = 0;
        while off < total {
            if !self.ensure_stream()? {
                self.discard_paced(total - off);
                break;
            }
            let (channel, stall) = (self.stream.as_ref().unwrap().channel, self.cfg.stall_timeout);
            let conn = self.conn.as_mut().unwrap();
            // pick up the REQUESTs that arrived, without waiting
            if let Err(e) = conn.pump(Some(Duration::ZERO)) {
                let _ = e;
                self.drop_connection();
                continue;
            }
            let killed = conn.chans.get(&channel).map(|c| c.killed).unwrap_or(true);
            if killed {
                self.stream = None;
                if let Some(c) = self.conn.as_mut() {
                    c.chans.clear();
                }
                continue;
            }
            let mut budget = conn.chans.get(&channel).map(|c| c.requested).unwrap_or(0);
            if budget < fs as i64 && total - off >= fs {
                // wait for the server to ask for more: that is the pacing of the device
                let deadline = Instant::now() + stall;
                let mut failed = false;
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    if conn.pump(Some(deadline - now)).is_err() {
                        failed = true;
                        break;
                    }
                    let b = conn.chans.get(&channel).map(|c| (c.requested, c.killed)).unwrap_or((0, true));
                    budget = b.0;
                    if b.1 || budget >= fs as i64 {
                        break;
                    }
                }
                if failed {
                    self.drop_connection();
                    continue;
                }
                if budget < fs as i64 {
                    if conn.chans.get(&channel).map(|c| c.killed).unwrap_or(true) {
                        continue;
                    }
                    // the server does not want data (suspended, corked by the host...): drop it, do not block Android
                    self.dropped_bytes += (total - off) as u64;
                    break;
                }
            }
            let n = ((budget as usize).min(total - off).min(32 * 1024)) / fs * fs;
            if n == 0 {
                continue;
            }
            if conn.send_memblock(channel, &data[off..off + n]).is_err() {
                self.drop_connection();
                continue;
            }
            if let Some(c) = conn.chans.get_mut(&channel) {
                c.requested -= n as i64;
            }
            off += n;
        }
        self.written_frames += (total / fs) as i64;
        Ok(data.len())
    }

    fn pause(&mut self) -> io::Result<()> {
        if let Some(ch) = self.stream.as_ref().map(|s| s.channel) {
            if !self.corked {
                if self.simple_request(|tag| cork_request(tag, true, ch, true)).is_err() {
                    self.drop_connection();
                } else {
                    self.corked = true;
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ch) = self.stream.as_ref().map(|s| s.channel) {
            if self.simple_request(|tag| channel_request(tag, COMMAND_FLUSH_PLAYBACK_STREAM, ch)).is_err() {
                self.drop_connection();
            }
        }
        self.timing = None;
        Ok(())
    }

    fn drain(&mut self) -> io::Result<()> {
        let Some(s) = &self.stream else { return Ok(()) };
        if self.corked {
            return Ok(());
        }
        let (ch, tl) = (s.channel, s.tlength);
        let wait = Duration::from_millis(self.cfg.target_latency_ms as u64 * 4 + 1000).max(Duration::from_millis(tl as u64 * 1000 / (self.fmt.sample_rate as u64 * self.fmt.frame_size() as u64).max(1)));
        let Some(c) = self.conn.as_mut() else { return Ok(()) };
        let tag = c.new_tag();
        match c.request(tag, &channel_request(tag, COMMAND_DRAIN_PLAYBACK_STREAM, ch), wait) {
            Ok(_) | Err(ProtoError::Server(_)) | Err(ProtoError::Timeout) => {}
            Err(_) => self.drop_connection(),
        }
        Ok(())
    }

    fn standby(&mut self) -> io::Result<()> {
        if let Some(ch) = self.stream.as_ref().map(|s| s.channel) {
            let _ = self.simple_request(|tag| channel_request(tag, COMMAND_DELETE_PLAYBACK_STREAM, ch));
        }
        self.drop_connection();
        self.started = false;
        self.corked = false;
        Ok(())
    }

    fn latency_us(&mut self) -> Option<u64> {
        self.update_timing();
        self.queued_frames_now().map(|f| (f * 1e6 / self.fmt.sample_rate as f64) as u64)
    }

    fn presented_frames(&mut self) -> Option<i64> {
        self.update_timing();
        let q = self.queued_frames_now()?;
        Some((self.written_frames as f64 - q).clamp(0.0, self.written_frames as f64) as i64)
    }

    fn set_volume(&mut self, gain: f32, mute: bool) -> io::Result<()> {
        self.gain = gain;
        self.mute = mute;
        self.apply_volume();
        Ok(())
    }

    fn paces_itself(&self) -> bool {
        true
    }

    fn close(&mut self) {
        let _ = self.standby();
    }
}

impl Drop for PulseSink {
    fn drop(&mut self) {
        self.close();
    }
}

pub struct PulseSource {
    cfg: PulseConfig,
    fmt: PcmFormat,
    info: StreamInfo,
    conn: Option<PaConnection>,
    stream: Option<LiveStream>,
    corked: bool,
    last_connect_attempt: Option<Instant>,
}

impl PulseSource {
    pub fn new(cfg: PulseConfig, fmt: PcmFormat, info: StreamInfo) -> PulseSource {
        PulseSource { cfg, fmt, info, conn: None, stream: None, corked: false, last_connect_attempt: None }
    }

    fn drop_connection(&mut self) {
        self.conn = None;
        self.stream = None;
    }

    fn ensure_stream(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        if self.conn.is_none() {
            if let Some(t) = self.last_connect_attempt {
                if t.elapsed() < self.cfg.reconnect_interval {
                    return false;
                }
            }
            let Some(path) = self.cfg.socket_path() else { return false };
            match PaConnection::connect(&path, self.cfg.cookie.as_deref(), &client_props(&self.cfg), self.cfg.io_timeout) {
                Ok(c) => {
                    self.last_connect_attempt = None;
                    self.conn = Some(c);
                }
                Err(_) => {
                    self.last_connect_attempt = Some(Instant::now());
                    return false;
                }
            }
        }
        let fmt = self.fmt;
        let spec = SampleSpec { format: pa_sample_format(fmt.sample), channels: fmt.channels as u8, rate: fmt.sample_rate };
        let req = CreateStream {
            playback: false,
            spec,
            map: channel_map_for(&fmt.channel_layout, fmt.channels as usize),
            device: self.cfg.source.clone(),
            maxlength: u32::MAX,
            corked: false,
            tlength: target_bytes(&self.cfg, &fmt),
            prebuf: 0,
            minreq: 0,
            volume: None,
            muted: None,
            flags: stream_flags::ADJUST_LATENCY,
            props: vec![
                ("media.name".into(), self.info.name.clone()),
                ("media.role".into(), "phone".into()),
                ("media.software".into(), "Rubisco Android audio HAL".into()),
                ("state.restore-props".into(), "false".into()),
                ("state.restore-target".into(), "false".into()),
                ("module-stream-restore.id".into(), "source-output-by-rbaudio-android".into()),
            ],
        };
        let io_timeout = self.cfg.io_timeout;
        let conn = self.conn.as_mut().unwrap();
        let tag = conn.new_tag();
        let r = conn.request(tag, &create_stream_request(tag, &req), io_timeout).and_then(|r| parse_created_stream(&r, false, conn.version));
        match r {
            Ok(c) => {
                conn.chans.insert(c.channel, super::conn::ChanState { playback: false, ..Default::default() });
                self.stream = Some(LiveStream { channel: c.channel, index: c.index, tlength: c.fragsize });
                self.corked = false;
                true
            }
            Err(_) => {
                self.drop_connection();
                false
            }
        }
    }
}

impl PcmSource for PulseSource {
    fn start(&mut self) -> io::Result<()> {
        if self.ensure_stream() && self.corked {
            let ch = self.stream.as_ref().unwrap().channel;
            let t = self.cfg.io_timeout;
            if let Some(c) = self.conn.as_mut() {
                let tag = c.new_tag();
                if c.request(tag, &cork_request(tag, false, ch, false), t).is_ok() {
                    self.corked = false;
                } else {
                    self.drop_connection();
                }
            }
        }
        Ok(())
    }

    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let fs = self.fmt.frame_size();
        let total = out.len() - out.len() % fs;
        let mut got = 0;
        let deadline = Instant::now() + self.cfg.stall_timeout.max(Duration::from_millis(1)) + Duration::from_millis(total as u64 * 1000 / (self.fmt.sample_rate as u64 * fs as u64).max(1));
        while got < total {
            if !self.ensure_stream() {
                break;
            }
            let ch = self.stream.as_ref().unwrap().channel;
            let conn = self.conn.as_mut().unwrap();
            if let Some(c) = conn.chans.get_mut(&ch) {
                let n = c.record.len().min(total - got);
                for (i, b) in c.record.drain(..n).enumerate() {
                    out[got + i] = b;
                }
                got += n;
                if c.killed {
                    self.drop_connection();
                    continue;
                }
            }
            if got >= total {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            if conn.pump(Some(deadline - now)).is_err() {
                self.drop_connection();
            }
        }
        if got < total {
            // no audio from the server: silence
            let fill = if self.fmt.sample == SampleFormat::U8 { 0x80 } else { 0 };
            out[got..].fill(fill);
        }
        Ok(out.len())
    }

    fn pause(&mut self) -> io::Result<()> {
        if let (Some(ch), false) = (self.stream.as_ref().map(|s| s.channel), self.corked) {
            let t = self.cfg.io_timeout;
            if let Some(c) = self.conn.as_mut() {
                let tag = c.new_tag();
                if c.request(tag, &cork_request(tag, false, ch, true), t).is_ok() {
                    self.corked = true;
                } else {
                    self.drop_connection();
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ch) = self.stream.as_ref().map(|s| s.channel) {
            let t = self.cfg.io_timeout;
            if let Some(c) = self.conn.as_mut() {
                c.chans.get_mut(&ch).map(|s| s.record.clear());
                let tag = c.new_tag();
                if c.request(tag, &channel_request(tag, COMMAND_FLUSH_RECORD_STREAM, ch), t).is_err() {
                    self.drop_connection();
                }
            }
        }
        Ok(())
    }

    fn standby(&mut self) -> io::Result<()> {
        if let Some(ch) = self.stream.as_ref().map(|s| s.channel) {
            let t = self.cfg.io_timeout;
            if let Some(c) = self.conn.as_mut() {
                let tag = c.new_tag();
                let _ = c.request(tag, &channel_request(tag, COMMAND_DELETE_RECORD_STREAM, ch), t);
            }
        }
        self.drop_connection();
        self.corked = false;
        Ok(())
    }

    fn latency_us(&mut self) -> Option<u64> {
        self.stream.as_ref().map(|s| {
            let fs = self.fmt.frame_size() as u64;
            (s.tlength as u64 / fs.max(1)) * 1_000_000 / self.fmt.sample_rate as u64
        })
    }

    fn paces_itself(&self) -> bool {
        true
    }

    fn close(&mut self) {
        let _ = self.standby();
    }
}

impl Drop for PulseSource {
    fn drop(&mut self) {
        self.close();
    }
}

/// The factory: every HAL stream is a PulseAudio stream.
pub struct PulseBackend {
    pub cfg: PulseConfig,
}

impl PulseBackend {
    pub fn new(cfg: PulseConfig) -> PulseBackend {
        PulseBackend { cfg }
    }
}

impl BackendFactory for PulseBackend {
    fn open_sink(&self, _p: &StreamParams, fmt: &PcmFormat, info: &StreamInfo) -> io::Result<Box<dyn PcmSink>> {
        Ok(Box::new(PulseSink::new(self.cfg.clone(), *fmt, info.clone())))
    }
    fn open_source(&self, _p: &StreamParams, fmt: &PcmFormat, info: &StreamInfo) -> io::Result<Box<dyn PcmSource>> {
        Ok(Box::new(PulseSource::new(self.cfg.clone(), *fmt, info.clone())))
    }
}
