//! A tiny fake PulseAudio server for the tests: speaks exactly the subset of the native protocol the HAL client uses,
//! over a unix socket, and records what it receives. It is written from the *server* side of the protocol
//! (`protocol-native.c` of PulseAudio 17), independently from the client code, so a mistake in the framing or in a
//! command layout shows up as a test failure. (The client was also checked against the real libpulse and the real
//! `pipewire-pulse`, see `docs/core/rbaudio.md`.)

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::proto::*;

#[derive(Debug, Default, Clone)]
pub struct FakePlayback {
    pub channel: u32,
    pub index: u32,
    pub spec: Option<(u8, u8, u32)>,
    pub map: Vec<u8>,
    pub device: Option<String>,
    pub corked: bool,
    pub start_muted: bool,
    pub volume_set: bool,
    pub muted: bool,
    pub volume: Vec<u32>,
    pub tlength: u32,
    pub props: Vec<(String, String)>,
    pub received: Vec<u8>,
    pub flushed_bytes: u64,
    pub drains: u32,
    pub deleted: bool,
}

#[derive(Debug, Default, Clone)]
pub struct FakeRecord {
    pub channel: u32,
    pub index: u32,
    pub spec: Option<(u8, u8, u32)>,
    pub device: Option<String>,
    pub corked: bool,
    pub fragsize: u32,
    pub deleted: bool,
    pub flushes: u32,
}

pub struct FakeState {
    pub connections: u32,
    pub auth_version: u32,
    pub auth_cookie_len: usize,
    pub auth_cookie_first: u8,
    pub client_props: Vec<(String, String)>,
    /// Every control request: (command, payload after the command and tag).
    pub commands: Vec<(u32, Vec<u8>)>,
    pub playback: Vec<FakePlayback>,
    pub record: Vec<FakeRecord>,
    /// Bytes asked for in the reply to CREATE_PLAYBACK_STREAM.
    pub initial_request: u32,
    /// A REQUEST of this many bytes follows every `request_every` bytes received (0 = no REQUESTs at all).
    pub request_every: usize,
    pub sink_usec: u64,
    /// Bytes the sink holds back: `write_index - read_index`.
    pub queued_bytes: i64,
    pub fail_create: Option<u32>,
    next_index: u32,
    since_request: usize,
}

pub struct FakePulse {
    pub path: PathBuf,
    pub state: Arc<Mutex<FakeState>>,
    writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn reply(tag: u32, f: impl FnOnce(&mut TagWriter)) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_REPLY, tag);
    f(&mut w);
    encode_control(w.as_bytes())
}

fn error_reply(tag: u32, code: u32) -> Vec<u8> {
    let mut w = TagWriter::command(COMMAND_ERROR, tag);
    w.u32(code);
    encode_control(w.as_bytes())
}

impl FakePulse {
    pub fn start(path: impl AsRef<Path>) -> io::Result<FakePulse> {
        let path = path.as_ref().to_path_buf();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(Mutex::new(FakeState {
            connections: 0,
            auth_version: 0,
            auth_cookie_len: 0,
            auth_cookie_first: 0,
            client_props: vec![],
            commands: vec![],
            playback: vec![],
            record: vec![],
            initial_request: 4096,
            request_every: 1,
            sink_usec: 10_000,
            queued_bytes: 0,
            fail_create: None,
            next_index: 100,
            since_request: 0,
        }));
        let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::new(Mutex::new(vec![]));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, wr, sp) = (state.clone(), writers.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut handlers: Vec<JoinHandle<()>> = vec![];
            while !sp.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_read_timeout(Some(Duration::from_millis(20)));
                        let writer = Arc::new(Mutex::new(s.try_clone().unwrap()));
                        wr.lock().unwrap().push(writer.clone());
                        st.lock().unwrap().connections += 1;
                        let (st2, sp2) = (st.clone(), sp.clone());
                        handlers.push(std::thread::spawn(move || serve(s, writer, st2, sp2)));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
            for h in handlers {
                let _ = h.join();
            }
        });
        Ok(FakePulse { path, state, writers, stop, thread: Some(thread) })
    }

    fn send_all(&self, bytes: &[u8]) {
        for w in self.writers.lock().unwrap().iter() {
            let _ = w.lock().unwrap().write_all(bytes);
        }
    }

    /// Sends record data on the (first) record stream's channel.
    pub fn push_record(&self, data: &[u8]) {
        let ch = self.state.lock().unwrap().record.iter().find(|r| !r.deleted).map(|r| r.channel).expect("a record stream");
        self.send_all(&encode_memblock(ch, data));
    }

    /// Tells the client that the playback stream was killed.
    pub fn kill_playback(&self) {
        let ch = self.state.lock().unwrap().playback.iter().find(|p| !p.deleted).map(|p| p.channel).expect("a playback stream");
        let mut w = TagWriter::command(COMMAND_PLAYBACK_STREAM_KILLED, u32::MAX);
        w.u32(ch);
        self.send_all(&encode_control(w.as_bytes()));
    }

    /// Sends a REQUEST for `bytes` on the (first) playback stream.
    pub fn grant(&self, bytes: u32) {
        let ch = self.state.lock().unwrap().playback.iter().find(|p| !p.deleted).map(|p| p.channel).expect("a playback stream");
        let mut w = TagWriter::command(COMMAND_REQUEST, u32::MAX);
        w.u32(ch).u32(bytes);
        self.send_all(&encode_control(w.as_bytes()));
    }

    pub fn received_audio(&self) -> Vec<u8> {
        self.state.lock().unwrap().playback.iter().flat_map(|p| p.received.clone()).collect()
    }

    pub fn commands(&self, command: u32) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().commands.iter().filter(|(c, _)| *c == command).map(|(_, p)| p.clone()).collect()
    }

    /// Waits until `f` holds for the state (up to 3 s).
    pub fn wait_for(&self, f: impl Fn(&FakeState) -> bool) -> bool {
        for _ in 0..600 {
            if f(&self.state.lock().unwrap()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

impl Drop for FakePulse {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(mut sock: UnixStream, writer: Arc<Mutex<UnixStream>>, state: Arc<Mutex<FakeState>>, stop: Arc<AtomicBool>) {
    let mut buf: Vec<u8> = vec![];
    let mut chunk = [0u8; 65536];
    let mut streams: HashMap<u32, bool> = HashMap::new(); // channel -> playback?
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match sock.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        loop {
            let frame = match decode_frame(&mut buf) {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(_) => return,
            };
            let out = if frame.is_control() {
                handle_control(&frame.payload, &state, &mut streams)
            } else {
                handle_data(frame.channel, &frame.payload, &state)
            };
            for o in out {
                if writer.lock().unwrap().write_all(&o).is_err() {
                    return;
                }
            }
        }
    }
}

fn handle_data(channel: u32, data: &[u8], state: &Arc<Mutex<FakeState>>) -> Vec<Vec<u8>> {
    let mut st = state.lock().unwrap();
    let every = st.request_every;
    let Some(p) = st.playback.iter_mut().find(|p| p.channel == channel && !p.deleted) else { return vec![] };
    p.received.extend_from_slice(data);
    let mut out = vec![];
    if every > 0 {
        st.since_request += data.len();
        if st.since_request >= every {
            let n = st.since_request;
            st.since_request = 0;
            let mut w = TagWriter::command(COMMAND_REQUEST, u32::MAX);
            w.u32(channel).u32(n as u32);
            out.push(encode_control(w.as_bytes()));
        }
    }
    out
}

fn handle_control(payload: &[u8], state: &Arc<Mutex<FakeState>>, streams: &mut HashMap<u32, bool>) -> Vec<Vec<u8>> {
    let mut r = TagReader::new(payload);
    let (Ok(command), Ok(tag)) = (r.u32(), r.u32()) else { return vec![] };
    let rest = r.remaining().to_vec();
    let mut st = state.lock().unwrap();
    st.commands.push((command, rest.clone()));
    let mut r = TagReader::new(&rest);
    match command {
        COMMAND_AUTH => {
            let version = r.u32().unwrap_or(0);
            let cookie = r.arbitrary().unwrap_or(&[]);
            st.auth_version = version;
            st.auth_cookie_len = cookie.len();
            st.auth_cookie_first = cookie.first().copied().unwrap_or(0);
            vec![reply(tag, |w| {
                w.u32(PROTOCOL_VERSION);
            })]
        }
        COMMAND_SET_CLIENT_NAME => match r.proplist() {
            Ok(props) => {
                st.client_props = props.into_iter().map(|(k, v)| (k, String::from_utf8_lossy(v.split(|b| *b == 0).next().unwrap_or(&[])).into_owned())).collect();
                vec![reply(tag, |w| {
                    w.u32(7);
                })]
            }
            Err(_) => vec![error_reply(tag, error::PROTOCOL)],
        },
        COMMAND_CREATE_PLAYBACK_STREAM | COMMAND_CREATE_RECORD_STREAM => {
            let playback = command == COMMAND_CREATE_PLAYBACK_STREAM;
            if let Some(code) = st.fail_create {
                return vec![error_reply(tag, code)];
            }
            match parse_create(&mut r, playback) {
                Ok(c) => {
                    let channel = st.next_index;
                    let index = st.next_index + 1000;
                    st.next_index += 1;
                    streams.insert(channel, playback);
                    let spec = (c.spec.format, c.spec.channels, c.spec.rate);
                    if playback {
                        let tlength = if c.tlength == u32::MAX { 9600 } else { c.tlength };
                        st.playback.push(FakePlayback {
                            channel,
                            index,
                            spec: Some(spec),
                            map: c.map.clone(),
                            device: c.device.clone(),
                            corked: c.corked,
                            start_muted: c.muted,
                            volume_set: c.volume_set,
                            muted: c.muted,
                            volume: c.volume.clone(),
                            tlength,
                            props: c.props.clone(),
                            ..Default::default()
                        });
                        let req = st.initial_request;
                        vec![reply(tag, |w| {
                            w.u32(channel).u32(index).u32(req);
                            w.u32(65536).u32(tlength).u32(0).u32(1920);
                            w.sample_spec(&c.spec).channel_map(&c.map);
                            w.u32(5).string(Some("fake_sink")).boolean(false);
                            w.usec(20_000);
                            // v21: format info (pcm)
                            w.format_info(1, &[]);
                        })]
                    } else {
                        let frag = if c.tlength == u32::MAX { 3840 } else { c.tlength };
                        st.record.push(FakeRecord { channel, index, spec: Some(spec), device: c.device.clone(), corked: c.corked, fragsize: frag, ..Default::default() });
                        vec![reply(tag, |w| {
                            w.u32(channel).u32(index);
                            w.u32(65536).u32(frag);
                            w.sample_spec(&c.spec).channel_map(&c.map);
                            w.u32(6).string(Some("fake_source.monitor")).boolean(false);
                            w.usec(20_000);
                            w.format_info(1, &[]);
                        })]
                    }
                }
                Err(_) => vec![error_reply(tag, error::PROTOCOL)],
            }
        }
        COMMAND_DELETE_PLAYBACK_STREAM | COMMAND_DELETE_RECORD_STREAM => {
            let ch = r.u32().unwrap_or(u32::MAX);
            if let Some(p) = st.playback.iter_mut().find(|p| p.channel == ch) {
                p.deleted = true;
            }
            if let Some(p) = st.record.iter_mut().find(|p| p.channel == ch) {
                p.deleted = true;
            }
            streams.remove(&ch);
            vec![reply(tag, |_| {})]
        }
        COMMAND_CORK_PLAYBACK_STREAM | COMMAND_CORK_RECORD_STREAM => {
            let ch = r.u32().unwrap_or(u32::MAX);
            let cork = r.boolean().unwrap_or(false);
            if let Some(p) = st.playback.iter_mut().find(|p| p.channel == ch) {
                p.corked = cork;
            }
            if let Some(p) = st.record.iter_mut().find(|p| p.channel == ch) {
                p.corked = cork;
            }
            vec![reply(tag, |_| {})]
        }
        COMMAND_FLUSH_PLAYBACK_STREAM | COMMAND_FLUSH_RECORD_STREAM => {
            let ch = r.u32().unwrap_or(u32::MAX);
            if let Some(p) = st.playback.iter_mut().find(|p| p.channel == ch) {
                p.flushed_bytes += 1;
            }
            if let Some(p) = st.record.iter_mut().find(|p| p.channel == ch) {
                p.flushes += 1;
            }
            vec![reply(tag, |_| {})]
        }
        COMMAND_DRAIN_PLAYBACK_STREAM => {
            let ch = r.u32().unwrap_or(u32::MAX);
            if let Some(p) = st.playback.iter_mut().find(|p| p.channel == ch) {
                p.drains += 1;
            }
            vec![reply(tag, |_| {})]
        }
        COMMAND_GET_PLAYBACK_LATENCY | COMMAND_GET_RECORD_LATENCY => {
            let ch = r.u32().unwrap_or(u32::MAX);
            let tv = r.timeval().unwrap_or((0, 0));
            let total: usize = st.playback.iter().find(|p| p.channel == ch).map(|p| p.received.len()).unwrap_or(0);
            let corked = st.playback.iter().find(|p| p.channel == ch).map(|p| p.corked).unwrap_or(false);
            let queued = st.queued_bytes.min(total as i64);
            let sink_usec = st.sink_usec;
            let playback = command == COMMAND_GET_PLAYBACK_LATENCY;
            vec![reply(tag, |w| {
                w.usec(sink_usec).usec(0).boolean(!corked);
                w.timeval(tv.0, tv.1).timeval(tv.0, tv.1 + 1);
                w.s64(total as i64).s64(total as i64 - queued);
                if playback {
                    w.u64(0).u64(0);
                }
            })]
        }
        COMMAND_SET_SINK_INPUT_VOLUME => {
            let idx = r.u32().unwrap_or(0);
            let v = r.cvolume().unwrap_or_default();
            if let Some(p) = st.playback.iter_mut().find(|p| p.index == idx) {
                p.volume = v;
            }
            vec![reply(tag, |_| {})]
        }
        COMMAND_SET_SINK_INPUT_MUTE => {
            let idx = r.u32().unwrap_or(0);
            let m = r.boolean().unwrap_or(false);
            if let Some(p) = st.playback.iter_mut().find(|p| p.index == idx) {
                p.muted = m;
            }
            vec![reply(tag, |_| {})]
        }
        _ => vec![error_reply(tag, error::NOTSUPPORTED)],
    }
}

struct ParsedCreate {
    spec: SampleSpec,
    map: Vec<u8>,
    device: Option<String>,
    corked: bool,
    tlength: u32,
    volume: Vec<u32>,
    volume_set: bool,
    muted: bool,
    props: Vec<(String, String)>,
}

/// The server side of `command_create_playback_stream` / `command_create_record_stream` for protocol 35.
fn parse_create(r: &mut TagReader<'_>, playback: bool) -> Result<ParsedCreate, ProtoError> {
    let spec = r.sample_spec()?;
    let map = r.channel_map()?;
    let _sink_index = r.u32()?;
    let device = r.string()?;
    let _maxlength = r.u32()?;
    let corked = r.boolean()?;
    let mut tlength = u32::MAX;
    let mut volume = vec![];
    if playback {
        tlength = r.u32()?;
        let _prebuf = r.u32()?;
        let _minreq = r.u32()?;
        let _syncid = r.u32()?;
        volume = r.cvolume()?;
    } else {
        tlength = tlength.min(r.u32()?);
    }
    for _ in 0..7 {
        r.boolean()?; // no_remap, no_remix, fix_format, fix_rate, fix_channels, dont_move, variable_rate
    }
    let start_muted = r.boolean()?; // playback: start muted; record: peak detect
    let _adjust_latency = r.boolean()?;
    let props = r
        .proplist()?
        .into_iter()
        .map(|(k, v)| (k, String::from_utf8_lossy(v.split(|b| *b == 0).next().unwrap_or(&[])).into_owned()))
        .collect();
    if !playback {
        let _direct_on_input = r.u32()?;
    }
    let mut volume_set = false;
    if playback {
        volume_set = r.boolean()?;
    }
    let _early = r.boolean()?;
    let mut muted_set = false;
    if playback {
        muted_set = r.boolean()?;
    }
    let _dont_inhibit = r.boolean()?;
    let _fail_on_suspend = r.boolean()?;
    if playback {
        let _relative = r.boolean()?;
        let _passthrough = r.boolean()?;
    }
    let n_formats = r.u8()?;
    for _ in 0..n_formats {
        r.format_info()?;
    }
    if !playback {
        volume = r.cvolume()?;
        let _m = r.boolean()?;
        volume_set = r.boolean()?;
        let _ms = r.boolean()?;
        let _rel = r.boolean()?;
        let _pt = r.boolean()?;
    }
    if !r.eof() {
        return Err(ProtoError::Malformed("trailing data in create stream"));
    }
    Ok(ParsedCreate { spec, map, device, corked, tlength, volume, volume_set, muted: start_muted && (muted_set || !playback), props })
}

