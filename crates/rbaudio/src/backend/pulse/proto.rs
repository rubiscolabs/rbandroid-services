//! The PulseAudio native protocol, the subset the HAL needs.
//!
//! Sources: `src/pulsecore/native-common.h` (command numbers), `src/pulsecore/tagstruct.{h,c}` (tagged values),
//! `src/pulsecore/pstream.c` (framing), `src/pulse/stream.c` (`create_stream`, `pa_create_stream_callback`,
//! `stream_get_timing_info_callback`), `src/pulse/context.c` (`AUTH`, `SET_CLIENT_NAME`) of PulseAudio v17.0, and the
//! documented behaviour of `pipewire-pulse`, which implements the same wire protocol.
//!
//! # Framing (`pstream.c`)
//! A packet is a 20 byte descriptor of five big-endian `u32`: `length` (of the payload), `channel`, `offset_hi`,
//! `offset_lo`, `flags`; then the payload. `channel == 0xFFFFFFFF` is a *control* packet whose payload is a
//! tagstruct; any other channel is the stream's *memblock* (audio data) at byte `offset` (`flags & 0xFF` is the seek mode,
//! 0 = relative). The high flag bits (`0xFF000000`) mark shared-memory blocks and are never set by us (we do not negotiate SHM).
//!
//! # Tagstruct (`tagstruct.c`)
//! A sequence of typed values: `'L'` u32, `'B'` u8, `'R'` u64, `'r'` s64, `'a'` sample spec (`format u8, channels u8, rate u32`),
//! `'t'` string (NUL terminated) / `'N'` null string, `'x'` arbitrary (`u32 len` + bytes), `'1'`/`'0'` booleans, `'T'` timeval,
//! `'U'` usec (u64), `'m'` channel map (`channels u8` + a position byte each), `'v'` cvolume (`channels u8` + a u32 each),
//! `'V'` volume (u32), `'P'` proplist (`'t'` key, `'L'` length, `'x'` value ... terminated by a null string), `'f'` format info.
//! A command is `'L'` command, `'L'` tag (request id), then its arguments; a reply is command `REPLY` and the request's tag.

use std::io;

// ---- commands (native-common.h, in enum order) ---------------------------------------------------------

pub const COMMAND_ERROR: u32 = 0;
pub const COMMAND_TIMEOUT: u32 = 1;
pub const COMMAND_REPLY: u32 = 2;
pub const COMMAND_CREATE_PLAYBACK_STREAM: u32 = 3;
pub const COMMAND_DELETE_PLAYBACK_STREAM: u32 = 4;
pub const COMMAND_CREATE_RECORD_STREAM: u32 = 5;
pub const COMMAND_DELETE_RECORD_STREAM: u32 = 6;
pub const COMMAND_EXIT: u32 = 7;
pub const COMMAND_AUTH: u32 = 8;
pub const COMMAND_SET_CLIENT_NAME: u32 = 9;
pub const COMMAND_LOOKUP_SINK: u32 = 10;
pub const COMMAND_LOOKUP_SOURCE: u32 = 11;
pub const COMMAND_DRAIN_PLAYBACK_STREAM: u32 = 12;
pub const COMMAND_STAT: u32 = 13;
pub const COMMAND_GET_PLAYBACK_LATENCY: u32 = 14;
pub const COMMAND_GET_SERVER_INFO: u32 = 20;
pub const COMMAND_GET_SINK_INFO: u32 = 21;
pub const COMMAND_GET_SINK_INFO_LIST: u32 = 22;
pub const COMMAND_GET_SOURCE_INFO: u32 = 23;
pub const COMMAND_GET_SOURCE_INFO_LIST: u32 = 24;
pub const COMMAND_SUBSCRIBE: u32 = 35;
pub const COMMAND_SET_SINK_VOLUME: u32 = 36;
pub const COMMAND_SET_SINK_INPUT_VOLUME: u32 = 37;
pub const COMMAND_SET_SOURCE_VOLUME: u32 = 38;
pub const COMMAND_SET_SINK_MUTE: u32 = 39;
pub const COMMAND_SET_SOURCE_MUTE: u32 = 40;
pub const COMMAND_CORK_PLAYBACK_STREAM: u32 = 41;
pub const COMMAND_FLUSH_PLAYBACK_STREAM: u32 = 42;
pub const COMMAND_TRIGGER_PLAYBACK_STREAM: u32 = 43;
pub const COMMAND_GET_RECORD_LATENCY: u32 = 57;
pub const COMMAND_CORK_RECORD_STREAM: u32 = 58;
pub const COMMAND_FLUSH_RECORD_STREAM: u32 = 59;
pub const COMMAND_PREBUF_PLAYBACK_STREAM: u32 = 60;
pub const COMMAND_REQUEST: u32 = 61;
pub const COMMAND_OVERFLOW: u32 = 62;
pub const COMMAND_UNDERFLOW: u32 = 63;
pub const COMMAND_PLAYBACK_STREAM_KILLED: u32 = 64;
pub const COMMAND_RECORD_STREAM_KILLED: u32 = 65;
pub const COMMAND_SUBSCRIBE_EVENT: u32 = 66;
pub const COMMAND_SET_SINK_INPUT_MUTE: u32 = 69;
pub const COMMAND_PLAYBACK_STREAM_SUSPENDED: u32 = 76;
pub const COMMAND_RECORD_STREAM_SUSPENDED: u32 = 77;
pub const COMMAND_PLAYBACK_STREAM_MOVED: u32 = 78;
pub const COMMAND_RECORD_STREAM_MOVED: u32 = 79;
pub const COMMAND_STARTED: u32 = 86;
pub const COMMAND_PLAYBACK_STREAM_EVENT: u32 = 93;
pub const COMMAND_RECORD_STREAM_EVENT: u32 = 94;
pub const COMMAND_PLAYBACK_BUFFER_ATTR_CHANGED: u32 = 95;
pub const COMMAND_RECORD_BUFFER_ATTR_CHANGED: u32 = 96;

/// The protocol version we speak (`PA_PROTOCOL_VERSION` of PulseAudio 17).
pub const PROTOCOL_VERSION: u32 = 35;
pub const PROTOCOL_FLAG_SHM: u32 = 0x8000_0000;
pub const PROTOCOL_FLAG_MEMFD: u32 = 0x4000_0000;
pub const PROTOCOL_VERSION_MASK: u32 = 0x0000_FFFF;
pub const COOKIE_LENGTH: usize = 256;

pub const INVALID_INDEX: u32 = u32::MAX;
pub const CONTROL_CHANNEL: u32 = 0xFFFF_FFFF;
pub const DESCRIPTOR_LEN: usize = 20;
/// `FRAME_SIZE_MAX_ALLOW` of pstream.c.
pub const FRAME_SIZE_MAX: usize = 16 * 1024 * 1024;

// ---- sample specs, channel maps, volumes -----------------------------------------------------------

/// `pa_sample_format_t`.
pub mod sample_format {
    pub const U8: u8 = 0;
    pub const S16LE: u8 = 3;
    pub const FLOAT32LE: u8 = 5;
    pub const S32LE: u8 = 7;
    pub const S24LE: u8 = 9;
    pub const S24_32LE: u8 = 11;
}

/// `pa_channel_position_t`.
pub mod channel_position {
    pub const MONO: u8 = 0;
    pub const FRONT_LEFT: u8 = 1;
    pub const FRONT_RIGHT: u8 = 2;
    pub const FRONT_CENTER: u8 = 3;
    pub const REAR_CENTER: u8 = 4;
    pub const REAR_LEFT: u8 = 5;
    pub const REAR_RIGHT: u8 = 6;
    pub const LFE: u8 = 7;
    pub const FRONT_LEFT_OF_CENTER: u8 = 8;
    pub const FRONT_RIGHT_OF_CENTER: u8 = 9;
    pub const SIDE_LEFT: u8 = 10;
    pub const SIDE_RIGHT: u8 = 11;
    pub const AUX0: u8 = 12;
    pub const TOP_CENTER: u8 = 44;
    pub const TOP_FRONT_LEFT: u8 = 45;
    pub const TOP_FRONT_RIGHT: u8 = 46;
    pub const TOP_FRONT_CENTER: u8 = 47;
    pub const TOP_REAR_LEFT: u8 = 48;
    pub const TOP_REAR_RIGHT: u8 = 49;
    pub const TOP_REAR_CENTER: u8 = 50;
}

pub const VOLUME_NORM: u32 = 0x10000;
pub const VOLUME_MUTED: u32 = 0;
pub const VOLUME_MAX: u32 = u32::MAX / 2;

/// `pa_sw_volume_from_linear`: the volume value that scales amplitude by `linear` (PulseAudio's volumes are cubic).
pub fn volume_from_linear(linear: f32) -> u32 {
    if linear <= 0.0 {
        return VOLUME_MUTED;
    }
    ((linear as f64).cbrt() * VOLUME_NORM as f64).round().min(VOLUME_MAX as f64) as u32
}

/// `pa_sw_volume_to_linear`.
pub fn volume_to_linear(v: u32) -> f32 {
    if v == VOLUME_MUTED {
        return 0.0;
    }
    let f = v as f64 / VOLUME_NORM as f64;
    (f * f * f) as f32
}

/// `pa_stream_flags_t` bits we use.
pub mod stream_flags {
    pub const START_CORKED: u32 = 0x0001;
    pub const NO_REMAP_CHANNELS: u32 = 0x0010;
    pub const NO_REMIX_CHANNELS: u32 = 0x0020;
    pub const FIX_FORMAT: u32 = 0x0040;
    pub const FIX_RATE: u32 = 0x0080;
    pub const FIX_CHANNELS: u32 = 0x0100;
    pub const DONT_MOVE: u32 = 0x0200;
    pub const VARIABLE_RATE: u32 = 0x0400;
    pub const START_MUTED: u32 = 0x1000;
    pub const ADJUST_LATENCY: u32 = 0x2000;
    pub const EARLY_REQUESTS: u32 = 0x4000;
    pub const DONT_INHIBIT_AUTO_SUSPEND: u32 = 0x8000;
    pub const START_UNMUTED: u32 = 0x10000;
    pub const FAIL_ON_SUSPEND: u32 = 0x20000;
    pub const RELATIVE_VOLUME: u32 = 0x40000;
    pub const PASSTHROUGH: u32 = 0x80000;
}

/// `pa_error_code_t` (the ones we name).
pub mod error {
    pub const OK: u32 = 0;
    pub const ACCESS: u32 = 1;
    pub const COMMAND: u32 = 2;
    pub const INVALID: u32 = 3;
    pub const EXIST: u32 = 4;
    pub const NOENTITY: u32 = 5;
    pub const CONNECTIONREFUSED: u32 = 6;
    pub const PROTOCOL: u32 = 7;
    pub const TIMEOUT: u32 = 8;
    pub const AUTHKEY: u32 = 9;
    pub const INTERNAL: u32 = 10;
    pub const CONNECTIONTERMINATED: u32 = 11;
    pub const KILLED: u32 = 12;
    pub const INVALIDSERVER: u32 = 13;
    pub const NOTSUPPORTED: u32 = 19;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleSpec {
    pub format: u8,
    pub channels: u8,
    pub rate: u32,
}

#[derive(Debug)]
pub enum ProtoError {
    /// Not enough data, or a value of the wrong type.
    Malformed(&'static str),
    Io(io::Error),
    /// The server answered `PA_COMMAND_ERROR` with this code.
    Server(u32),
    Timeout,
    Closed,
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Malformed(m) => write!(f, "malformed PulseAudio packet: {m}"),
            ProtoError::Io(e) => write!(f, "PulseAudio connection: {e}"),
            ProtoError::Server(c) => write!(f, "PulseAudio server error {c}"),
            ProtoError::Timeout => write!(f, "PulseAudio server did not answer in time"),
            ProtoError::Closed => write!(f, "PulseAudio connection closed"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<io::Error> for ProtoError {
    fn from(e: io::Error) -> Self {
        ProtoError::Io(e)
    }
}

impl From<ProtoError> for io::Error {
    fn from(e: ProtoError) -> io::Error {
        match e {
            ProtoError::Io(e) => e,
            ProtoError::Timeout => io::Error::new(io::ErrorKind::TimedOut, e.to_string()),
            ProtoError::Closed => io::Error::new(io::ErrorKind::ConnectionReset, e.to_string()),
            e => io::Error::other(e.to_string()),
        }
    }
}

// ---- tagstruct writer / reader -------------------------------------------------------------------

/// Builds a tagstruct (`pa_tagstruct_put*`).
#[derive(Default, Clone, Debug)]
pub struct TagWriter {
    buf: Vec<u8>,
}

impl TagWriter {
    pub fn new() -> TagWriter {
        TagWriter { buf: Vec::new() }
    }
    /// A command header: `'L'` command, `'L'` tag.
    pub fn command(command: u32, tag: u32) -> TagWriter {
        let mut w = TagWriter::new();
        w.u32(command);
        w.u32(tag);
        w
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.push(b'L');
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(b'B');
        self.buf.push(v);
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.push(b'R');
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn s64(&mut self, v: i64) -> &mut Self {
        self.buf.push(b'r');
        self.buf.extend_from_slice(&(v as u64).to_be_bytes());
        self
    }
    pub fn usec(&mut self, v: u64) -> &mut Self {
        self.buf.push(b'U');
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn timeval(&mut self, sec: u32, usec: u32) -> &mut Self {
        self.buf.push(b'T');
        self.buf.extend_from_slice(&sec.to_be_bytes());
        self.buf.extend_from_slice(&usec.to_be_bytes());
        self
    }
    pub fn string(&mut self, s: Option<&str>) -> &mut Self {
        match s {
            Some(s) => {
                self.buf.push(b't');
                self.buf.extend_from_slice(s.as_bytes());
                self.buf.push(0);
            }
            None => self.buf.push(b'N'),
        }
        self
    }
    pub fn boolean(&mut self, b: bool) -> &mut Self {
        self.buf.push(if b { b'1' } else { b'0' });
        self
    }
    pub fn arbitrary(&mut self, data: &[u8]) -> &mut Self {
        self.buf.push(b'x');
        self.buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
        self.buf.extend_from_slice(data);
        self
    }
    pub fn sample_spec(&mut self, ss: &SampleSpec) -> &mut Self {
        self.buf.push(b'a');
        self.buf.push(ss.format);
        self.buf.push(ss.channels);
        self.buf.extend_from_slice(&ss.rate.to_be_bytes());
        self
    }
    pub fn channel_map(&mut self, map: &[u8]) -> &mut Self {
        self.buf.push(b'm');
        self.buf.push(map.len() as u8);
        self.buf.extend_from_slice(map);
        self
    }
    pub fn cvolume(&mut self, volumes: &[u32]) -> &mut Self {
        self.buf.push(b'v');
        self.buf.push(volumes.len() as u8);
        for v in volumes {
            self.buf.extend_from_slice(&v.to_be_bytes());
        }
        self
    }
    pub fn volume(&mut self, v: u32) -> &mut Self {
        self.buf.push(b'V');
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    /// A format info: `'f'`, the encoding (`pa_encoding_t`, 1 = PCM) and a proplist.
    pub fn format_info(&mut self, encoding: u8, props: &[(&str, &str)]) -> &mut Self {
        self.buf.push(b'f');
        self.u8(encoding);
        self.proplist(props)
    }
    /// A proplist: each value is written as a NUL terminated string (`pa_proplist_sets`) with its length including the NUL.
    pub fn proplist(&mut self, props: &[(&str, &str)]) -> &mut Self {
        self.buf.push(b'P');
        for (k, v) in props {
            self.string(Some(k));
            self.u32(v.len() as u32 + 1);
            let mut d = v.as_bytes().to_vec();
            d.push(0);
            self.arbitrary(&d);
        }
        self.string(None);
        self
    }
}

/// Reads a tagstruct (`pa_tagstruct_get*`).
pub struct TagReader<'a> {
    data: &'a [u8],
    pos: usize,
}

type PR<T> = Result<T, ProtoError>;

impl<'a> TagReader<'a> {
    pub fn new(data: &'a [u8]) -> TagReader<'a> {
        TagReader { data, pos: 0 }
    }
    pub fn eof(&self) -> bool {
        self.pos >= self.data.len()
    }
    pub fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }
    fn tag(&mut self, t: u8) -> PR<()> {
        if self.data.get(self.pos) != Some(&t) {
            return Err(ProtoError::Malformed("unexpected tag"));
        }
        self.pos += 1;
        Ok(())
    }
    fn take(&mut self, n: usize) -> PR<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.data.len()).ok_or(ProtoError::Malformed("truncated"))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn u32(&mut self) -> PR<u32> {
        self.tag(b'L')?;
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u8(&mut self) -> PR<u8> {
        self.tag(b'B')?;
        Ok(self.take(1)?[0])
    }
    pub fn u64(&mut self) -> PR<u64> {
        self.tag(b'R')?;
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn s64(&mut self) -> PR<i64> {
        self.tag(b'r')?;
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()) as i64)
    }
    pub fn usec(&mut self) -> PR<u64> {
        self.tag(b'U')?;
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn timeval(&mut self) -> PR<(u32, u32)> {
        self.tag(b'T')?;
        let b = self.take(8)?;
        Ok((u32::from_be_bytes(b[0..4].try_into().unwrap()), u32::from_be_bytes(b[4..8].try_into().unwrap())))
    }
    pub fn string(&mut self) -> PR<Option<String>> {
        match self.data.get(self.pos) {
            Some(b'N') => {
                self.pos += 1;
                Ok(None)
            }
            Some(b't') => {
                self.pos += 1;
                let rest = &self.data[self.pos..];
                let n = rest.iter().position(|b| *b == 0).ok_or(ProtoError::Malformed("unterminated string"))?;
                let s = String::from_utf8_lossy(&rest[..n]).into_owned();
                self.pos += n + 1;
                Ok(Some(s))
            }
            _ => Err(ProtoError::Malformed("expected a string")),
        }
    }
    pub fn boolean(&mut self) -> PR<bool> {
        match self.data.get(self.pos) {
            Some(b'1') => {
                self.pos += 1;
                Ok(true)
            }
            Some(b'0') => {
                self.pos += 1;
                Ok(false)
            }
            _ => Err(ProtoError::Malformed("expected a boolean")),
        }
    }
    pub fn arbitrary(&mut self) -> PR<&'a [u8]> {
        self.tag(b'x')?;
        let n = u32::from_be_bytes(self.take(4)?.try_into().unwrap()) as usize;
        self.take(n)
    }
    pub fn sample_spec(&mut self) -> PR<SampleSpec> {
        self.tag(b'a')?;
        let b = self.take(6)?;
        Ok(SampleSpec { format: b[0], channels: b[1], rate: u32::from_be_bytes(b[2..6].try_into().unwrap()) })
    }
    pub fn channel_map(&mut self) -> PR<Vec<u8>> {
        self.tag(b'm')?;
        let n = self.take(1)?[0] as usize;
        Ok(self.take(n)?.to_vec())
    }
    pub fn cvolume(&mut self) -> PR<Vec<u32>> {
        self.tag(b'v')?;
        let n = self.take(1)?[0] as usize;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(u32::from_be_bytes(self.take(4)?.try_into().unwrap()));
        }
        Ok(v)
    }
    pub fn volume(&mut self) -> PR<u32> {
        self.tag(b'V')?;
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    /// A proplist as (key, value bytes).
    pub fn proplist(&mut self) -> PR<Vec<(String, Vec<u8>)>> {
        self.tag(b'P')?;
        let mut out = vec![];
        loop {
            let Some(key) = self.string()? else { break };
            let len = self.u32()? as usize;
            let val = self.arbitrary()?;
            if val.len() != len {
                return Err(ProtoError::Malformed("proplist value length mismatch"));
            }
            out.push((key, val.to_vec()));
        }
        Ok(out)
    }
    /// A format info (`'f'`, encoding `u8`, proplist).
    pub fn format_info(&mut self) -> PR<(u8, Vec<(String, Vec<u8>)>)> {
        self.tag(b'f')?;
        let enc = self.u8()?;
        Ok((enc, self.proplist()?))
    }
}

// ---- packets --------------------------------------------------------------------------------------

/// One frame of the stream: a control packet or a memblock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub channel: u32,
    pub offset: i64,
    pub flags: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn is_control(&self) -> bool {
        self.channel == CONTROL_CHANNEL
    }
}

/// A control packet carrying a tagstruct.
pub fn encode_control(payload: &[u8]) -> Vec<u8> {
    encode_frame(CONTROL_CHANNEL, 0, 0, payload)
}

/// Any frame.
pub fn encode_frame(channel: u32, offset: i64, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(DESCRIPTOR_LEN + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&((offset >> 32) as u32).to_be_bytes());
    out.extend_from_slice(&(offset as u32).to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// The descriptor of a memblock frame (`pa_pstream_send_memblock`) followed by the data: `flags` 0 is the relative seek mode.
pub fn encode_memblock(channel: u32, data: &[u8]) -> Vec<u8> {
    encode_frame(channel, 0, 0, data)
}

/// Splits a growing receive buffer into frames. Returns `Ok(None)` if a whole frame is not there yet.
pub fn decode_frame(buf: &mut Vec<u8>) -> PR<Option<Frame>> {
    if buf.len() < DESCRIPTOR_LEN {
        return Ok(None);
    }
    let w = |i: usize| u32::from_be_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
    let len = w(0) as usize;
    if len > FRAME_SIZE_MAX {
        return Err(ProtoError::Malformed("frame too large"));
    }
    if buf.len() < DESCRIPTOR_LEN + len {
        return Ok(None);
    }
    let channel = w(1);
    let offset = (((w(2) as u64) << 32) | w(3) as u64) as i64;
    let flags = w(4);
    if flags & 0xFF00_0000 != 0 {
        return Err(ProtoError::Malformed("shared memory frames are not supported (not negotiated)"));
    }
    let payload = buf[DESCRIPTOR_LEN..DESCRIPTOR_LEN + len].to_vec();
    buf.drain(..DESCRIPTOR_LEN + len);
    Ok(Some(Frame { channel, offset, flags, payload }))
}

/// The AUTH request (`context.c`): version + flags (no SHM, no memfd), the 256 byte cookie.
pub fn auth_request(tag: u32, cookie: &[u8; COOKIE_LENGTH]) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_AUTH, tag);
    w.u32(PROTOCOL_VERSION);
    w.arbitrary(cookie);
    encode_control(w.as_bytes())
}

/// `SET_CLIENT_NAME` for protocol >= 13: a proplist with `application.name` etc.
pub fn set_client_name_request(tag: u32, props: &[(&str, &str)]) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_SET_CLIENT_NAME, tag);
    w.proplist(props);
    encode_control(w.as_bytes())
}

/// Parameters of a playback or record stream (`create_stream`, `stream.c`).
#[derive(Clone, Debug)]
pub struct CreateStream {
    pub playback: bool,
    pub spec: SampleSpec,
    pub map: Vec<u8>,
    /// Device (sink or source) name; `None` = the server's default.
    pub device: Option<String>,
    pub maxlength: u32,
    pub corked: bool,
    /// Playback: `tlength`, `prebuf`, `minreq`. Record: `fragsize` in `tlength`.
    pub tlength: u32,
    pub prebuf: u32,
    pub minreq: u32,
    /// The stream's own volume (playback), as a cvolume of `spec.channels` entries, if the client wants to set it.
    pub volume: Option<u32>,
    pub muted: Option<bool>,
    pub flags: u32,
    pub props: Vec<(String, String)>,
}

pub fn create_stream_request(tag: u32, c: &CreateStream) -> Vec<u8> {
    let cmd = if c.playback { COMMAND_CREATE_PLAYBACK_STREAM } else { COMMAND_CREATE_RECORD_STREAM };
    let mut w = TagWriter::command(cmd, tag);
    w.sample_spec(&c.spec);
    w.channel_map(&c.map);
    w.u32(INVALID_INDEX); // sink/source index
    w.string(c.device.as_deref());
    w.u32(c.maxlength);
    w.boolean(c.corked);
    let channels = c.spec.channels as usize;
    let cv = vec![c.volume.unwrap_or(VOLUME_NORM); channels];
    if c.playback {
        w.u32(c.tlength);
        w.u32(c.prebuf);
        w.u32(c.minreq);
        w.u32(0); // syncid
        w.cvolume(&cv);
    } else {
        w.u32(c.tlength); // fragsize
    }
    // v >= 12
    let f = c.flags;
    w.boolean(f & stream_flags::NO_REMAP_CHANNELS != 0);
    w.boolean(f & stream_flags::NO_REMIX_CHANNELS != 0);
    w.boolean(f & stream_flags::FIX_FORMAT != 0);
    w.boolean(f & stream_flags::FIX_RATE != 0);
    w.boolean(f & stream_flags::FIX_CHANNELS != 0);
    w.boolean(f & stream_flags::DONT_MOVE != 0);
    w.boolean(f & stream_flags::VARIABLE_RATE != 0);
    // v >= 13
    w.boolean(f & stream_flags::START_MUTED != 0); // playback: start_muted; record: peak_detect (never set by us)
    w.boolean(f & stream_flags::ADJUST_LATENCY != 0);
    let props: Vec<(&str, &str)> = c.props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    w.proplist(&props);
    if !c.playback {
        w.u32(INVALID_INDEX); // direct_on_input
    }
    // v >= 14
    if c.playback {
        w.boolean(c.volume.is_some()); // volume_set
    }
    w.boolean(f & stream_flags::EARLY_REQUESTS != 0);
    // v >= 15
    if c.playback {
        w.boolean(c.muted.is_some()); // muted_set
    }
    w.boolean(f & stream_flags::DONT_INHIBIT_AUTO_SUSPEND != 0);
    w.boolean(f & stream_flags::FAIL_ON_SUSPEND != 0);
    // v >= 17, 18
    if c.playback {
        w.boolean(f & stream_flags::RELATIVE_VOLUME != 0);
        w.boolean(f & stream_flags::PASSTHROUGH != 0);
    }
    // v >= 21 (playback) / 22 (both): no format infos
    w.u8(0);
    // v >= 22 record: volume, muted, volume_set, muted_set, relative_volume, passthrough
    if !c.playback {
        w.cvolume(&cv);
        w.boolean(c.muted == Some(true));
        w.boolean(c.volume.is_some());
        w.boolean(c.muted.is_some());
        w.boolean(f & stream_flags::RELATIVE_VOLUME != 0);
        w.boolean(f & stream_flags::PASSTHROUGH != 0);
    }
    let _ = c.muted;
    encode_control(w.as_bytes())
}

/// What the server answered to a `CREATE_*_STREAM` (`pa_create_stream_callback`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedStream {
    pub channel: u32,
    /// The index of the sink input / source output (what volume commands are addressed to).
    pub index: u32,
    pub requested_bytes: u32,
    pub maxlength: u32,
    pub tlength: u32,
    pub prebuf: u32,
    pub minreq: u32,
    pub fragsize: u32,
    pub spec: Option<SampleSpec>,
    pub map: Vec<u8>,
    pub device_index: u32,
    pub device_name: Option<String>,
    pub suspended: bool,
    pub configured_latency_us: u64,
}

pub fn parse_created_stream(payload: &[u8], playback: bool, version: u32) -> PR<CreatedStream> {
    let mut r = TagReader::new(payload);
    let mut c = CreatedStream {
        channel: r.u32()?,
        index: r.u32()?,
        requested_bytes: 0,
        maxlength: 0,
        tlength: 0,
        prebuf: 0,
        minreq: 0,
        fragsize: 0,
        spec: None,
        map: vec![],
        device_index: INVALID_INDEX,
        device_name: None,
        suspended: false,
        configured_latency_us: 0,
    };
    if c.channel == INVALID_INDEX || c.index == INVALID_INDEX {
        return Err(ProtoError::Malformed("invalid stream index"));
    }
    if playback {
        c.requested_bytes = r.u32()?;
    }
    if version >= 9 {
        if playback {
            c.maxlength = r.u32()?;
            c.tlength = r.u32()?;
            c.prebuf = r.u32()?;
            c.minreq = r.u32()?;
        } else {
            c.maxlength = r.u32()?;
            c.fragsize = r.u32()?;
        }
    }
    if version >= 12 {
        c.spec = Some(r.sample_spec()?);
        c.map = r.channel_map()?;
        c.device_index = r.u32()?;
        c.device_name = r.string()?;
        c.suspended = r.boolean()?;
    }
    if version >= 13 {
        c.configured_latency_us = r.usec()?;
    }
    // v >= 21: a format info follows; we do not need it.
    Ok(c)
}

/// The reply to `GET_PLAYBACK_LATENCY` / `GET_RECORD_LATENCY` (`stream_get_timing_info_callback`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatencyInfo {
    pub sink_usec: u64,
    pub source_usec: u64,
    pub playing: bool,
    pub local: (u32, u32),
    pub remote: (u32, u32),
    pub write_index: i64,
    pub read_index: i64,
    pub underrun_for: u64,
    pub playing_for: u64,
}

pub fn parse_latency(payload: &[u8], playback: bool, version: u32) -> PR<LatencyInfo> {
    let mut r = TagReader::new(payload);
    let mut l = LatencyInfo {
        sink_usec: r.usec()?,
        source_usec: r.usec()?,
        playing: r.boolean()?,
        local: r.timeval()?,
        remote: r.timeval()?,
        write_index: r.s64()?,
        read_index: r.s64()?,
        underrun_for: 0,
        playing_for: 0,
    };
    if version >= 13 && playback {
        l.underrun_for = r.u64()?;
        l.playing_for = r.u64()?;
    }
    Ok(l)
}

pub fn latency_request(tag: u32, playback: bool, channel: u32, now_sec: u32, now_usec: u32) -> Vec<u8> {
    let mut w = TagWriter::command(if playback { COMMAND_GET_PLAYBACK_LATENCY } else { COMMAND_GET_RECORD_LATENCY }, tag);
    w.u32(channel);
    w.timeval(now_sec, now_usec);
    encode_control(w.as_bytes())
}

/// `CORK_PLAYBACK_STREAM` / `CORK_RECORD_STREAM`.
pub fn cork_request(tag: u32, playback: bool, channel: u32, cork: bool) -> Vec<u8> {
    let mut w = TagWriter::command(if playback { COMMAND_CORK_PLAYBACK_STREAM } else { COMMAND_CORK_RECORD_STREAM }, tag);
    w.u32(channel);
    w.boolean(cork);
    encode_control(w.as_bytes())
}

/// `FLUSH_*`, `DRAIN_PLAYBACK_STREAM`, `DELETE_*`, `TRIGGER_PLAYBACK_STREAM`: a command with just the channel.
pub fn channel_request(tag: u32, command: u32, channel: u32) -> Vec<u8> {
    let mut w = TagWriter::command(command, tag);
    w.u32(channel);
    encode_control(w.as_bytes())
}

/// `SET_SINK_INPUT_VOLUME`: the index of the sink input and a cvolume (one entry per channel).
pub fn sink_input_volume_request(tag: u32, index: u32, channels: usize, volume: u32) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_SET_SINK_INPUT_VOLUME, tag);
    w.u32(index);
    w.cvolume(&vec![volume; channels]);
    encode_control(w.as_bytes())
}

/// `SET_SINK_INPUT_MUTE`.
pub fn sink_input_mute_request(tag: u32, index: u32, mute: bool) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_SET_SINK_INPUT_MUTE, tag);
    w.u32(index);
    w.boolean(mute);
    encode_control(w.as_bytes())
}

/// The Android channel layout as a PulseAudio channel map (`pa_channel_map`), one position per set bit, in the
/// order of the Android mask bits. A single channel is `MONO`, as the server then centers it on any speakers.
pub fn channel_map_for(layout: &crate::types::AudioChannelLayout, channels: usize) -> Vec<u8> {
    use channel_position as p;
    if channels == 1 {
        return vec![p::MONO];
    }
    if let crate::types::AudioChannelLayout::LayoutMask(mask) = layout {
        // Android channel bit -> PA position
        const MAP: [(u32, u8); 26] = [
            (0, p::FRONT_LEFT),
            (1, p::FRONT_RIGHT),
            (2, p::FRONT_CENTER),
            (3, p::LFE),
            (4, p::REAR_LEFT),
            (5, p::REAR_RIGHT),
            (6, p::FRONT_LEFT_OF_CENTER),
            (7, p::FRONT_RIGHT_OF_CENTER),
            (8, p::REAR_CENTER),
            (9, p::SIDE_LEFT),
            (10, p::SIDE_RIGHT),
            (11, p::TOP_CENTER),
            (12, p::TOP_FRONT_LEFT),
            (13, p::TOP_FRONT_CENTER),
            (14, p::TOP_FRONT_RIGHT),
            (15, p::TOP_REAR_LEFT),
            (16, p::TOP_REAR_CENTER),
            (17, p::TOP_REAR_RIGHT),
            (18, p::AUX0),
            (19, p::AUX0 + 1),
            (20, p::AUX0 + 2),
            (21, p::AUX0 + 3),
            (22, p::AUX0 + 4),
            (23, p::AUX0 + 5),
            (24, p::AUX0 + 6),
            (25, p::AUX0 + 7),
        ];
        let mut out = vec![];
        let mut aux = 8u8;
        for (bit, pos) in MAP {
            if (*mask as u32 >> bit) & 1 != 0 {
                out.push(pos);
            }
        }
        // other bits (haptic, voice...) get auxiliary positions
        while out.len() < channels {
            out.push(p::AUX0 + aux);
            aux += 1;
        }
        out.truncate(channels);
        return out;
    }
    // index masks and the rest: auxiliary channels
    (0..channels).map(|i| p::AUX0 + i as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AudioChannelLayout;

    #[test]
    fn command_numbers_follow_native_common_h() {
        // The enum starts at PA_COMMAND_ERROR = 0 and has no explicit values: pin the ones we use.
        assert_eq!(COMMAND_REPLY, 2);
        assert_eq!(COMMAND_CREATE_PLAYBACK_STREAM, 3);
        assert_eq!(COMMAND_CREATE_RECORD_STREAM, 5);
        assert_eq!(COMMAND_AUTH, 8);
        assert_eq!(COMMAND_SET_CLIENT_NAME, 9);
        assert_eq!(COMMAND_DRAIN_PLAYBACK_STREAM, 12);
        assert_eq!(COMMAND_GET_PLAYBACK_LATENCY, 14);
        assert_eq!(COMMAND_SET_SINK_INPUT_VOLUME, 37);
        assert_eq!(COMMAND_CORK_PLAYBACK_STREAM, 41);
        assert_eq!(COMMAND_FLUSH_PLAYBACK_STREAM, 42);
        assert_eq!(COMMAND_GET_RECORD_LATENCY, 57);
        assert_eq!(COMMAND_CORK_RECORD_STREAM, 58);
        assert_eq!(COMMAND_FLUSH_RECORD_STREAM, 59);
        assert_eq!(COMMAND_REQUEST, 61);
        assert_eq!(COMMAND_UNDERFLOW, 63);
        assert_eq!(COMMAND_PLAYBACK_STREAM_KILLED, 64);
        assert_eq!(COMMAND_SET_SINK_INPUT_MUTE, 69);
        assert_eq!(COMMAND_STARTED, 86);
        assert_eq!(COMMAND_PLAYBACK_STREAM_EVENT, 93);
    }

    #[test]
    fn tagstruct_golden_bytes() {
        let mut w = TagWriter::new();
        w.u32(8)
            .u32(1)
            .u8(7)
            .u64(0x0102030405060708)
            .s64(-2)
            .string(Some("ab"))
            .string(None)
            .boolean(true)
            .boolean(false)
            .arbitrary(&[9, 8])
            .sample_spec(&SampleSpec { format: sample_format::S16LE, channels: 2, rate: 48000 })
            .channel_map(&[1, 2])
            .cvolume(&[0x10000, 0x8000])
            .volume(0x10000)
            .usec(5)
            .timeval(1, 2);
        let want: Vec<u8> = [
            &b"L\x00\x00\x00\x08"[..],
            b"L\x00\x00\x00\x01",
            b"B\x07",
            b"R\x01\x02\x03\x04\x05\x06\x07\x08",
            b"r\xff\xff\xff\xff\xff\xff\xff\xfe",
            b"tab\x00",
            b"N",
            b"1",
            b"0",
            b"x\x00\x00\x00\x02\x09\x08",
            b"a\x03\x02\x00\x00\xbb\x80",
            b"m\x02\x01\x02",
            b"v\x02\x00\x01\x00\x00\x00\x00\x80\x00",
            b"V\x00\x01\x00\x00",
            b"U\x00\x00\x00\x00\x00\x00\x00\x05",
            b"T\x00\x00\x00\x01\x00\x00\x00\x02",
        ]
        .concat();
        assert_eq!(w.as_bytes(), &want[..]);
        let mut r = TagReader::new(&want);
        assert_eq!(r.u32().unwrap(), 8);
        assert_eq!(r.u32().unwrap(), 1);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u64().unwrap(), 0x0102030405060708);
        assert_eq!(r.s64().unwrap(), -2);
        assert_eq!(r.string().unwrap().as_deref(), Some("ab"));
        assert_eq!(r.string().unwrap(), None);
        assert!(r.boolean().unwrap());
        assert!(!r.boolean().unwrap());
        assert_eq!(r.arbitrary().unwrap(), &[9, 8]);
        assert_eq!(r.sample_spec().unwrap(), SampleSpec { format: 3, channels: 2, rate: 48000 });
        assert_eq!(r.channel_map().unwrap(), vec![1, 2]);
        assert_eq!(r.cvolume().unwrap(), vec![0x10000, 0x8000]);
        assert_eq!(r.volume().unwrap(), 0x10000);
        assert_eq!(r.usec().unwrap(), 5);
        assert_eq!(r.timeval().unwrap(), (1, 2));
        assert!(r.eof());
        // type confusion and truncation are errors, not panics
        assert!(TagReader::new(b"B\x01").u32().is_err());
        assert!(TagReader::new(b"L\x00\x00").u32().is_err());
        assert!(TagReader::new(b"tabc").string().is_err());
        assert!(TagReader::new(b"x\xff\xff\xff\xffab").arbitrary().is_err());
    }

    #[test]
    fn proplist_encoding() {
        let mut w = TagWriter::new();
        w.proplist(&[("media.name", "hi")]);
        // 'P' key "media.name" 'L' len(3) 'x' len(3) "hi\0" then the terminating null string
        let mut want = b"P".to_vec();
        want.extend(b"tmedia.name\0");
        want.extend(b"L\x00\x00\x00\x03");
        want.extend(b"x\x00\x00\x00\x03hi\0");
        want.extend(b"N");
        assert_eq!(w.as_bytes(), &want[..]);
        let mut r = TagReader::new(w.as_bytes());
        assert_eq!(r.proplist().unwrap(), vec![("media.name".to_string(), b"hi\0".to_vec())]);
        assert!(r.eof());
    }

    #[test]
    fn framing() {
        let f = encode_control(b"abc");
        assert_eq!(&f[..20], &[0, 0, 0, 3, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&f[20..], b"abc");
        let m = encode_frame(5, 0x1_0000_0002, 0, &[1, 2, 3, 4]);
        assert_eq!(&m[..20], &[0, 0, 0, 4, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0]);
        // incremental decoding: byte by byte
        let mut stream = f.clone();
        stream.extend(&m);
        let mut buf = vec![];
        let mut frames = vec![];
        for b in stream {
            buf.push(b);
            while let Some(fr) = decode_frame(&mut buf).unwrap() {
                frames.push(fr);
            }
        }
        assert_eq!(frames.len(), 2);
        assert!(frames[0].is_control() && frames[0].payload == b"abc");
        assert_eq!((frames[1].channel, frames[1].offset, frames[1].payload.clone()), (5, 0x1_0000_0002, vec![1, 2, 3, 4]));
        assert!(buf.is_empty());
        // SHM frames and huge frames are refused
        let mut shm = encode_frame(1, 0, 0x8000_0000, &[]);
        assert!(decode_frame(&mut shm).is_err());
        let mut huge = vec![0xff, 0xff, 0xff, 0xff];
        huge.extend([0u8; 16]);
        assert!(decode_frame(&mut huge).is_err());
    }

    /// The AUTH packet as `pa_context_connect` builds it with PA_PROTOCOL_VERSION 35, no SHM, an all-zero cookie.
    #[test]
    fn auth_packet_golden() {
        let p = auth_request(0, &[0u8; COOKIE_LENGTH]);
        let mut want = vec![];
        want.extend([0, 0, 1, 0x14, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // 5 + 5 + 5 + (1 + 4 + 256) = 276 = 0x114
        want.extend(b"L\x00\x00\x00\x08"); // PA_COMMAND_AUTH
        want.extend(b"L\x00\x00\x00\x00"); // tag
        want.extend(b"L\x00\x00\x00\x23"); // version 35, flags 0
        want.extend(b"x\x00\x00\x01\x00");
        want.extend([0u8; 256]);
        assert_eq!(p, want);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    /// Captured from the real libpulse 17.0 (`paplay --raw --format=s16le --rate=48000 --channels=2 --latency-msec=40`)
    /// talking to the fake server (see `examples/fake_pulse.rs`): the payload of `CREATE_PLAYBACK_STREAM` after the
    /// command and tag. Our request builder must produce the same bytes for the same parameters.
    #[test]
    fn create_playback_stream_matches_libpulse_golden() {
        let golden = hex(concat!(
            "6103020000bb806d0201024cffffffff4e4cffffffff304c00001e004cffffffff4cffffffff4c000000007602",
            "000100000001000030303030303030303150746170706c69636174696f6e2e6e616d65004c0000000778000000",
            "077061706c617900746d656469612e6e616d65004c0000000778000000077061706c6179004e30303030303030",
            "4200"
        ));
        let c = CreateStream {
            playback: true,
            spec: SampleSpec { format: sample_format::S16LE, channels: 2, rate: 48000 },
            map: vec![1, 2],
            device: None,
            maxlength: u32::MAX,
            corked: false,
            tlength: 7680,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            volume: None,
            muted: None,
            flags: stream_flags::ADJUST_LATENCY,
            props: vec![("application.name".into(), "paplay".into()), ("media.name".into(), "paplay".into())],
        };
        let mut buf = create_stream_request(0, &c);
        let f = decode_frame(&mut buf).unwrap().unwrap();
        let mut r = TagReader::new(&f.payload);
        assert_eq!(r.u32().unwrap(), COMMAND_CREATE_PLAYBACK_STREAM);
        r.u32().unwrap();
        assert_eq!(r.remaining(), &golden[..]);
    }

    /// The same for `parec --raw --format=s16le --rate=16000 --channels=1 --latency-msec=40`: `CREATE_RECORD_STREAM`.
    #[test]
    fn create_record_stream_matches_libpulse_golden() {
        let golden = hex(concat!(
            "61030100003e806d01004cffffffff4e4cffffffff304c0000050030303030303030303150746170706c69636174",
            "696f6e2e6e616d65004c000000067800000006706172656300746d656469612e6e616d65004c00000006780000",
            "00067061726563004e4cffffffff30303042007601000100003030303030"
        ));
        let c = CreateStream {
            playback: false,
            spec: SampleSpec { format: sample_format::S16LE, channels: 1, rate: 16000 },
            map: vec![0],
            device: None,
            maxlength: u32::MAX,
            corked: false,
            tlength: 1280,
            prebuf: 0,
            minreq: 0,
            volume: None,
            muted: None,
            flags: stream_flags::ADJUST_LATENCY,
            props: vec![("application.name".into(), "parec".into()), ("media.name".into(), "parec".into())],
        };
        let mut buf = create_stream_request(0, &c);
        let f = decode_frame(&mut buf).unwrap().unwrap();
        let mut r = TagReader::new(&f.payload);
        assert_eq!(r.u32().unwrap(), COMMAND_CREATE_RECORD_STREAM);
        r.u32().unwrap();
        assert_eq!(r.remaining(), &golden[..]);
    }

    /// `DRAIN_PLAYBACK_STREAM` and `DELETE_PLAYBACK_STREAM` of paplay: just the channel (captured: `4c00000064`).
    #[test]
    fn channel_requests_match_libpulse() {
        for cmd in [COMMAND_DRAIN_PLAYBACK_STREAM, COMMAND_DELETE_PLAYBACK_STREAM] {
            let mut buf = channel_request(9, cmd, 100);
            let f = decode_frame(&mut buf).unwrap().unwrap();
            let mut r = TagReader::new(&f.payload);
            assert_eq!(r.u32().unwrap(), cmd);
            assert_eq!(r.u32().unwrap(), 9);
            assert_eq!(r.remaining(), &hex("4c00000064")[..]);
        }
    }

    #[test]
    fn volumes_are_cubic() {
        assert_eq!(volume_from_linear(1.0), VOLUME_NORM);
        assert_eq!(volume_from_linear(0.0), 0);
        assert_eq!(volume_from_linear(-1.0), 0);
        assert_eq!(volume_from_linear(0.125), VOLUME_NORM / 2);
        assert!((volume_to_linear(VOLUME_NORM / 2) - 0.125).abs() < 1e-6);
        for l in [0.001f32, 0.1, 0.5, 0.9, 1.0] {
            assert!((volume_to_linear(volume_from_linear(l)) - l).abs() < l * 0.01 + 1e-6);
        }
    }

    #[test]
    fn channel_maps() {
        let st = AudioChannelLayout::stereo();
        assert_eq!(channel_map_for(&AudioChannelLayout::mono(), 1), vec![channel_position::MONO]);
        assert_eq!(channel_map_for(&st, 2), vec![1, 2]);
        // 5.1: FL FR FC LFE BL BR (Android order) = PA 1 2 3 7 5 6
        assert_eq!(channel_map_for(&AudioChannelLayout::LayoutMask(0b11_1111), 6), vec![1, 2, 3, 7, 5, 6]);
        assert_eq!(channel_map_for(&AudioChannelLayout::IndexMask(3), 2), vec![12, 13]);
    }

    #[test]
    fn create_playback_stream_request_layout() {
        let c = CreateStream {
            playback: true,
            spec: SampleSpec { format: sample_format::S16LE, channels: 2, rate: 48000 },
            map: vec![1, 2],
            device: None,
            maxlength: u32::MAX,
            corked: false,
            tlength: 9600,
            prebuf: 0,
            minreq: u32::MAX,
            volume: Some(VOLUME_NORM),
            muted: Some(true),
            flags: stream_flags::ADJUST_LATENCY | stream_flags::START_MUTED | stream_flags::DONT_MOVE,
            props: vec![("media.name".into(), "x".into())],
        };
        let f = create_stream_request(7, &c);
        let (frame, _) = {
            let mut b = f.clone();
            (decode_frame(&mut b).unwrap().unwrap(), b)
        };
        let mut r = TagReader::new(&frame.payload);
        assert_eq!(r.u32().unwrap(), COMMAND_CREATE_PLAYBACK_STREAM);
        assert_eq!(r.u32().unwrap(), 7);
        assert_eq!(r.sample_spec().unwrap().rate, 48000);
        assert_eq!(r.channel_map().unwrap(), vec![1, 2]);
        assert_eq!(r.u32().unwrap(), INVALID_INDEX);
        assert_eq!(r.string().unwrap(), None);
        assert_eq!(r.u32().unwrap(), u32::MAX);
        assert!(!r.boolean().unwrap());
        assert_eq!((r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap()), (9600, 0, u32::MAX, 0));
        assert_eq!(r.cvolume().unwrap(), vec![VOLUME_NORM; 2]);
        let flags: Vec<bool> = (0..7).map(|_| r.boolean().unwrap()).collect();
        assert_eq!(flags, vec![false, false, false, false, false, true, false], "only DONT_MOVE");
        assert!(r.boolean().unwrap(), "start_muted");
        assert!(r.boolean().unwrap(), "adjust_latency");
        assert_eq!(r.proplist().unwrap().len(), 1);
        assert!(r.boolean().unwrap(), "volume_set");
        assert!(!r.boolean().unwrap(), "early_requests");
        assert!(r.boolean().unwrap(), "muted_set");
        assert!(!r.boolean().unwrap() && !r.boolean().unwrap(), "inhibit, fail on suspend");
        assert!(!r.boolean().unwrap() && !r.boolean().unwrap(), "relative volume, passthrough");
        assert_eq!(r.u8().unwrap(), 0, "no formats");
        assert!(r.eof());
    }

    #[test]
    fn created_stream_and_latency_parsing() {
        let mut w = TagWriter::new();
        w.u32(3).u32(77).u32(4096); // channel, index, requested
        w.u32(65536).u32(9600).u32(0).u32(1920); // maxlength tlength prebuf minreq
        w.sample_spec(&SampleSpec { format: 3, channels: 2, rate: 48000 }).channel_map(&[1, 2]);
        w.u32(5).string(Some("alsa_output.pci")).boolean(false);
        w.usec(20_000);
        let c = parse_created_stream(w.as_bytes(), true, 35).unwrap();
        assert_eq!((c.channel, c.index, c.requested_bytes, c.tlength, c.minreq), (3, 77, 4096, 9600, 1920));
        assert_eq!(c.device_name.as_deref(), Some("alsa_output.pci"));
        assert_eq!(c.configured_latency_us, 20_000);
        assert!(parse_created_stream(&w.as_bytes()[..10], true, 35).is_err());

        let mut w = TagWriter::new();
        w.usec(15_000).usec(0).boolean(true).timeval(10, 5).timeval(10, 9).s64(48000).s64(40000).u64(0).u64(123);
        let l = parse_latency(w.as_bytes(), true, 35).unwrap();
        assert_eq!((l.sink_usec, l.write_index, l.read_index, l.playing, l.playing_for), (15_000, 48000, 40000, true, 123));
    }
}
