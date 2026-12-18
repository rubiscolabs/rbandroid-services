//! The HOST's audio as the Android audio service sees it: the default output's volume and mute, the default input's mute, the devices
//! (with the active port: speaker / headphones / Bluetooth) and a way to hear about changes (the shell's volume keys move the same
//! volume). [`PulseHost`] speaks the PulseAudio native protocol to `pipewire-pulse` (`GET_SERVER_INFO`, `GET_SINK_INFO`, `SET_SINK_VOLUME`,
//! `SET_SINK_MUTE`, `SET_SOURCE_MUTE`, `SUBSCRIBE`); [`FakeHost`] is the test double. Volumes are 0..1 on the user-facing (cubic) scale:
//! `pa_volume_t / 0x10000`, what `pactl` shows as a percentage and `wpctl` as `Volume: 0.40`.
//!
//! The service writes the default sink only (never a card profile, a port, the default-device choice or a stream's own volume).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::backend::pulse::conn::{default_socket_path, PaConnection};
use crate::backend::pulse::proto::*;

#[derive(Debug, Clone, PartialEq)]
pub struct DevicePort {
    pub name: String,
    pub description: String,
    pub priority: u32,
    /// `PA_PORT_AVAILABLE_*`: 0 unknown, 1 no, 2 yes
    pub available: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostDevice {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub is_sink: bool,
    pub volume: f32,
    pub muted: bool,
    pub active_port: Option<String>,
    pub ports: Vec<DevicePort>,
}

impl HostDevice {
    /// What kind of Android device this port is (`AudioDeviceInfo.TYPE_*`): 2 built-in speaker, 3 wired headset... 15 built-in mic.
    pub fn android_type(&self) -> i32 {
        let p = self.active_port.clone().unwrap_or_default().to_lowercase();
        let n = self.name.to_lowercase();
        if n.contains("bluez") || p.contains("bluetooth") {
            if self.is_sink { 8 } else { 7 } // BLUETOOTH_A2DP / BLUETOOTH_SCO
        } else if p.contains("headphone") || p.contains("headset") {
            if self.is_sink { 4 } else { 3 } // WIRED_HEADPHONES / WIRED_HEADSET
        } else if n.contains("hdmi") || p.contains("hdmi") {
            9
        } else if n.contains("usb") {
            if self.is_sink { 11 } else { 12 }
        } else if self.is_sink {
            2 // BUILTIN_SPEAKER
        } else {
            15 // BUILTIN_MIC
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// the default output changed: volume 0..1 and mute
    Sink { volume: f32, muted: bool },
    SourceMuted(bool),
    /// the set of devices or their active ports changed
    Devices,
    /// the connection to the audio server came or went
    Connected(bool),
}

pub type HostListener = Arc<dyn Fn(HostEvent) + Send + Sync>;

pub trait HostAudio: Send + Sync {
    fn name(&self) -> String;
    fn connected(&self) -> bool;
    /// (volume 0..1, muted) of the default output
    fn sink(&self) -> Option<(f32, bool)>;
    fn source_muted(&self) -> Option<bool>;
    fn set_sink_volume(&self, v: f32);
    fn set_sink_muted(&self, m: bool);
    fn set_source_muted(&self, m: bool);
    fn devices(&self) -> Vec<HostDevice>;
    fn subscribe(&self, l: HostListener);
}

// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct FakeState {
    sink: Option<(f32, bool)>,
    source_muted: Option<bool>,
    devices: Vec<HostDevice>,
    writes: Vec<String>,
    listeners: Vec<HostListener>,
}

/// A host that is a few variables: tests drive it with `host_*`, the service's writes show in `writes()`.
pub struct FakeHost {
    st: Mutex<FakeState>,
}

impl FakeHost {
    pub fn new() -> Arc<FakeHost> {
        Arc::new(FakeHost {
            st: Mutex::new(FakeState {
                sink: Some((0.5, false)),
                source_muted: Some(false),
                devices: vec![HostDevice { index: 1, name: "fake.sink".into(), description: "Fake speakers".into(), is_sink: true, volume: 0.5, muted: false, active_port: Some("analog-output-speaker".into()), ports: vec![] }],
                writes: vec![],
                listeners: vec![],
            }),
        })
    }

    /// The host changed behind the service's back.
    pub fn host_sets_sink(&self, v: f32, m: bool) {
        let ls = {
            let mut st = self.st.lock().unwrap();
            st.sink = Some((v, m));
            st.listeners.clone()
        };
        for l in ls {
            l(HostEvent::Sink { volume: v, muted: m });
        }
    }

    pub fn host_sets_devices(&self, d: Vec<HostDevice>) {
        let ls = {
            let mut st = self.st.lock().unwrap();
            st.devices = d;
            st.listeners.clone()
        };
        for l in ls {
            l(HostEvent::Devices);
        }
    }

    pub fn writes(&self) -> Vec<String> {
        self.st.lock().unwrap().writes.clone()
    }
}

impl HostAudio for FakeHost {
    fn name(&self) -> String {
        "fake".into()
    }
    fn connected(&self) -> bool {
        true
    }
    fn sink(&self) -> Option<(f32, bool)> {
        self.st.lock().unwrap().sink
    }
    fn source_muted(&self) -> Option<bool> {
        self.st.lock().unwrap().source_muted
    }
    fn set_sink_volume(&self, v: f32) {
        let mut st = self.st.lock().unwrap();
        st.writes.push(format!("volume {v:.4}"));
        let m = st.sink.map(|s| s.1).unwrap_or(false);
        st.sink = Some((v, m));
    }
    fn set_sink_muted(&self, m: bool) {
        let mut st = self.st.lock().unwrap();
        st.writes.push(format!("mute {m}"));
        let v = st.sink.map(|s| s.0).unwrap_or(0.5);
        st.sink = Some((v, m));
    }
    fn set_source_muted(&self, m: bool) {
        let mut st = self.st.lock().unwrap();
        st.writes.push(format!("source-mute {m}"));
        st.source_muted = Some(m);
    }
    fn devices(&self) -> Vec<HostDevice> {
        self.st.lock().unwrap().devices.clone()
    }
    fn subscribe(&self, l: HostListener) {
        self.st.lock().unwrap().listeners.push(l);
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// PulseAudio native protocol
// ---------------------------------------------------------------------------------------------------------------------------------

/// `sink_fill_tagstruct` / `source_fill_tagstruct` (protocol 35), the part that is read back; `None` ports when the server is old.
pub fn parse_device_info(payload: &[u8], is_sink: bool) -> Result<HostDevice, ProtoError> {
    let mut r = TagReader::new(payload);
    let index = r.u32()?;
    let name = r.string()?.unwrap_or_default();
    let description = r.string()?.unwrap_or_default();
    let _spec = r.sample_spec()?;
    let _map = r.channel_map()?;
    let _module = r.u32()?;
    let cv = r.cvolume()?;
    let muted = r.boolean()?;
    let _monitor_index = r.u32()?;
    let _monitor_name = r.string()?;
    let _latency = r.usec()?;
    let _driver = r.string()?;
    let _flags = r.u32()?;
    let _props = r.proplist()?;
    let _configured_latency = r.usec()?;
    let _base_volume = r.volume()?;
    let _state = r.u32()?;
    let _steps = r.u32()?;
    let _card = r.u32()?;
    let n_ports = r.u32()?;
    let mut ports = vec![];
    for _ in 0..n_ports.min(64) {
        let n = r.string()?.unwrap_or_default();
        let d = r.string()?.unwrap_or_default();
        let priority = r.u32()?;
        let available = r.u32()?;
        // protocol 34: availability group and port type
        let _group = r.string()?;
        let _type = r.u32()?;
        ports.push(DevicePort { name: n, description: d, priority, available });
    }
    let active_port = r.string()?;
    let avg = if cv.is_empty() { 0.0 } else { cv.iter().map(|v| *v as f64).sum::<f64>() / cv.len() as f64 / VOLUME_NORM as f64 };
    Ok(HostDevice { index, name, description, is_sink, volume: avg as f32, muted, active_port, ports })
}

enum Cmd {
    SinkVolume(f32),
    SinkMute(bool),
    SourceMute(bool),
    Stop,
}

struct Shared {
    connected: bool,
    sink: Option<HostDevice>,
    source: Option<HostDevice>,
    devices: Vec<HostDevice>,
    listeners: Vec<HostListener>,
}

pub struct PulseHost {
    shared: Arc<Mutex<Shared>>,
    tx: Mutex<Sender<Cmd>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PulseHost {
    /// Connects in the background (retrying every 2 s while the server is away). `socket`: `None` = the default search
    /// (`$PULSE_SERVER`, `$PULSE_RUNTIME_PATH/native`, `$XDG_RUNTIME_DIR/pulse/native`).
    pub fn start(socket: Option<PathBuf>) -> Arc<PulseHost> {
        let shared = Arc::new(Mutex::new(Shared { connected: false, sink: None, source: None, devices: vec![], listeners: vec![] }));
        let (tx, rx) = channel();
        let sh = shared.clone();
        let th = std::thread::Builder::new().name("rbaudio-host".into()).spawn(move || PulseHost::run(sh, rx, socket)).expect("host thread");
        Arc::new(PulseHost { shared, tx: Mutex::new(tx), thread: Mutex::new(Some(th)) })
    }

    pub fn stop(&self) {
        let _ = self.tx.lock().unwrap().send(Cmd::Stop);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }

    fn notify(sh: &Arc<Mutex<Shared>>, e: HostEvent) {
        let ls = sh.lock().unwrap().listeners.clone();
        for l in ls {
            l(e.clone());
        }
    }

    fn refresh(c: &mut PaConnection, sh: &Arc<Mutex<Shared>>) -> Result<(), ProtoError> {
        let t = Duration::from_secs(3);
        let tag = c.new_tag();
        let mut w = TagWriter::command(COMMAND_GET_SERVER_INFO, tag);
        let _ = &mut w;
        let reply = c.request(tag, &encode_control(w.as_bytes()), t)?;
        let mut r = TagReader::new(&reply);
        let (_n, _v, _u, _h) = (r.string()?, r.string()?, r.string()?, r.string()?);
        let _ss = r.sample_spec()?;
        let default_sink = r.string()?;
        let default_source = r.string()?;
        let get = |c: &mut PaConnection, command: u32, name: &Option<String>, is_sink: bool| -> Result<Option<HostDevice>, ProtoError> {
            let Some(name) = name else { return Ok(None) };
            let tag = c.new_tag();
            let mut w = TagWriter::command(command, tag);
            w.u32(INVALID_INDEX).string(Some(name));
            match c.request(tag, &encode_control(w.as_bytes()), t) {
                Ok(p) => Ok(Some(parse_device_info(&p, is_sink)?)),
                Err(ProtoError::Server(_)) => Ok(None),
                Err(e) => Err(e),
            }
        };
        let sink = get(c, COMMAND_GET_SINK_INFO, &default_sink, true)?;
        let source = get(c, COMMAND_GET_SOURCE_INFO, &default_source, false)?;
        let mut devices = vec![];
        for (command, is_sink) in [(COMMAND_GET_SINK_INFO_LIST, true), (COMMAND_GET_SOURCE_INFO_LIST, false)] {
            let tag = c.new_tag();
            let w = TagWriter::command(command, tag);
            let reply = c.request(tag, &encode_control(w.as_bytes()), t)?;
            // a list reply is the entries one after the other (each starts with its index)
            let mut rest: &[u8] = &reply;
            while !rest.is_empty() {
                let mut probe = TagReader::new(rest);
                let before = rest.len();
                // parse one entry by re-running the parser on a slice and measuring how much it consumed
                match parse_device_info_len(&mut probe, is_sink) {
                    Ok(d) => {
                        let used = before - probe.remaining().len();
                        devices.push(d);
                        rest = &rest[used..];
                    }
                    Err(_) => break,
                }
            }
        }
        let (old_sink, old_source, old_devices) = {
            let g = sh.lock().unwrap();
            (g.sink.clone(), g.source.clone(), g.devices.clone())
        };
        {
            let mut g = sh.lock().unwrap();
            g.sink = sink.clone();
            g.source = source.clone();
            g.devices = devices.clone();
        }
        let key = |d: &Option<HostDevice>| d.as_ref().map(|d| (d.name.clone(), (d.volume * 1000.0).round() as i32, d.muted));
        if key(&sink) != key(&old_sink) {
            if let Some(d) = &sink {
                PulseHost::notify(sh, HostEvent::Sink { volume: d.volume, muted: d.muted });
            }
        }
        if source.as_ref().map(|d| d.muted) != old_source.as_ref().map(|d| d.muted) {
            if let Some(d) = &source {
                PulseHost::notify(sh, HostEvent::SourceMuted(d.muted));
            }
        }
        let names = |v: &Vec<HostDevice>| v.iter().map(|d| (d.name.clone(), d.active_port.clone())).collect::<Vec<_>>();
        if names(&devices) != names(&old_devices) {
            PulseHost::notify(sh, HostEvent::Devices);
        }
        Ok(())
    }

    fn run(sh: Arc<Mutex<Shared>>, rx: Receiver<Cmd>, socket: Option<PathBuf>) {
        let mut pending: VecDeque<Cmd> = VecDeque::new();
        'outer: loop {
            let Some(path) = socket.clone().or_else(default_socket_path) else {
                std::thread::sleep(Duration::from_secs(2));
                if matches!(rx.try_recv(), Ok(Cmd::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected)) {
                    return;
                }
                continue;
            };
            let conn = PaConnection::connect(&path, None, &[("application.name", "Rubisco Android audio service"), ("application.id", "com.rubisco.android.audio")], Duration::from_secs(3));
            let mut c = match conn {
                Ok(c) => c,
                Err(_) => {
                    // wait 2 s, still answering Stop
                    let until = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < until {
                        match rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(Cmd::Stop) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                            Ok(other) => {
                                if pending.len() < 16 {
                                    pending.push_back(other)
                                }
                            }
                            Err(_) => {}
                        }
                    }
                    continue;
                }
            };
            // sinks, sources and server changes
            let tag = c.new_tag();
            let mut w = TagWriter::command(COMMAND_SUBSCRIBE, tag);
            w.u32(0x1 | 0x2 | 0x80 | 0x200);
            if c.request(tag, &encode_control(w.as_bytes()), Duration::from_secs(3)).is_err() || PulseHost::refresh(&mut c, &sh).is_err() {
                continue;
            }
            sh.lock().unwrap().connected = true;
            PulseHost::notify(&sh, HostEvent::Connected(true));
            loop {
                // commands from the service
                loop {
                    let cmd = match pending.pop_front() {
                        Some(c) => c,
                        None => match rx.try_recv() {
                            Ok(c) => c,
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                        },
                    };
                    let (sink, source) = {
                        let g = sh.lock().unwrap();
                        (g.sink.clone(), g.source.clone())
                    };
                    let tag = c.new_tag();
                    let sent = match cmd {
                        Cmd::Stop => return,
                        Cmd::SinkVolume(v) => sink.map(|d| {
                            let pa = (v.clamp(0.0, 1.5) * VOLUME_NORM as f32).round() as u32;
                            let mut w = TagWriter::command(COMMAND_SET_SINK_VOLUME, tag);
                            w.u32(d.index).string(None).cvolume(&[pa, pa]);
                            c.send_no_reply(tag, &encode_control(w.as_bytes()))
                        }),
                        Cmd::SinkMute(m) => sink.map(|d| {
                            let mut w = TagWriter::command(COMMAND_SET_SINK_MUTE, tag);
                            w.u32(d.index).string(None).boolean(m);
                            c.send_no_reply(tag, &encode_control(w.as_bytes()))
                        }),
                        Cmd::SourceMute(m) => source.map(|d| {
                            let mut w = TagWriter::command(COMMAND_SET_SOURCE_MUTE, tag);
                            w.u32(d.index).string(None).boolean(m);
                            c.send_no_reply(tag, &encode_control(w.as_bytes()))
                        }),
                    };
                    if matches!(sent, Some(Err(_))) {
                        break;
                    }
                }
                match c.pump(Some(Duration::from_millis(50))) {
                    Ok(_) => {}
                    Err(_) => break,
                }
                let mut changed = false;
                while let Some((ev, _idx)) = c.events.pop_front() {
                    // facility: SINK 0, SOURCE 1, SERVER 7, CARD 9
                    if matches!(ev & 0xf, 0 | 1 | 7 | 9) {
                        changed = true;
                    }
                }
                if changed && PulseHost::refresh(&mut c, &sh).is_err() {
                    break;
                }
            }
            sh.lock().unwrap().connected = false;
            PulseHost::notify(&sh, HostEvent::Connected(false));
            if matches!(rx.try_recv(), Ok(Cmd::Stop)) {
                break 'outer;
            }
        }
    }
}

/// Like [`parse_device_info`] on a reader that stays valid after the call (to measure the entry's length in a list reply).
fn parse_device_info_len(r: &mut TagReader<'_>, is_sink: bool) -> Result<HostDevice, ProtoError> {
    let rest = r.remaining();
    // parse with a copy, then advance `r` by re-reading the same fields
    let d = parse_device_info(rest, is_sink)?;
    // re-run on the real reader to consume exactly the entry
    let _ = r.u32()?;
    let _ = (r.string()?, r.string()?);
    let _ = (r.sample_spec()?, r.channel_map()?, r.u32()?, r.cvolume()?, r.boolean()?, r.u32()?, r.string()?, r.usec()?, r.string()?, r.u32()?, r.proplist()?, r.usec()?, r.volume()?, r.u32()?, r.u32()?, r.u32()?);
    let n = r.u32()?;
    for _ in 0..n.min(64) {
        let _ = (r.string()?, r.string()?, r.u32()?, r.u32()?, r.string()?, r.u32()?);
    }
    let _ = r.string()?;
    Ok(d)
}

impl HostAudio for PulseHost {
    fn name(&self) -> String {
        "pulse".into()
    }
    fn connected(&self) -> bool {
        self.shared.lock().unwrap().connected
    }
    fn sink(&self) -> Option<(f32, bool)> {
        self.shared.lock().unwrap().sink.as_ref().map(|d| (d.volume.min(1.0), d.muted))
    }
    fn source_muted(&self) -> Option<bool> {
        self.shared.lock().unwrap().source.as_ref().map(|d| d.muted)
    }
    fn set_sink_volume(&self, v: f32) {
        let _ = self.tx.lock().unwrap().send(Cmd::SinkVolume(v));
    }
    fn set_sink_muted(&self, m: bool) {
        let _ = self.tx.lock().unwrap().send(Cmd::SinkMute(m));
    }
    fn set_source_muted(&self, m: bool) {
        let _ = self.tx.lock().unwrap().send(Cmd::SourceMute(m));
    }
    fn devices(&self) -> Vec<HostDevice> {
        self.shared.lock().unwrap().devices.clone()
    }
    fn subscribe(&self, l: HostListener) {
        self.shared.lock().unwrap().listeners.push(l);
    }
}

impl Drop for PulseHost {
    fn drop(&mut self) {
        let _ = self.tx.lock().unwrap().send(Cmd::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::pulse::fake::FakePulse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sock(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbhost-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("s")
    }

    fn wait(f: impl Fn() -> bool) -> bool {
        for _ in 0..300 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn reads_the_default_output_writes_it_and_hears_the_hosts_changes() {
        let path = sock("a");
        let fake = FakePulse::start(&path).unwrap();
        let host = PulseHost::start(Some(path.clone()));
        let events = Arc::new(Mutex::new(vec![]));
        let e2 = events.clone();
        host.subscribe(Arc::new(move |e| e2.lock().unwrap().push(e)));
        assert!(wait(|| host.connected()), "connected");
        // 0x8000 = 50% of PA_VOLUME_NORM
        assert_eq!(host.sink(), Some((0.5, false)));
        assert_eq!(host.source_muted(), Some(false));
        let d = host.devices();
        assert_eq!(d.len(), 2, "one sink and one source: {d:?}");
        assert_eq!(d[0].android_type(), 2, "speaker port -> TYPE_BUILTIN_SPEAKER");
        assert_eq!((d[0].ports.len(), d[0].ports[1].available), (2, 1));
        assert_eq!(d[1].android_type(), 15);
        // our writes reach the server as SET_SINK_VOLUME / SET_SINK_MUTE / SET_SOURCE_MUTE on the default device
        host.set_sink_volume(0.8);
        host.set_sink_muted(true);
        host.set_source_muted(true);
        assert!(fake.wait_for(|s| s.sink.volume == vec![52429, 52429] && s.sink.mute && s.source.mute), "writes arrived");
        // the shell's volume key moves the host to 30%: we hear it through SUBSCRIBE_EVENT
        fake.host_changes_sink(Some(vec![0x4CCD, 0x4CCD]), Some(false));
        assert!(wait(|| events.lock().unwrap().iter().any(|e| matches!(e, HostEvent::Sink { volume, muted: false } if (*volume - 0.3).abs() < 0.001))), "{:?}", events.lock().unwrap());
        assert!((host.sink().unwrap().0 - 0.3).abs() < 0.001);
        host.stop();
        drop(fake);
    }

    #[test]
    fn no_server_is_not_an_error_and_a_late_server_is_found() {
        let path = sock("b");
        let _ = std::fs::remove_file(&path);
        let host = PulseHost::start(Some(path.clone()));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!host.connected() && host.sink().is_none() && host.devices().is_empty());
        host.set_sink_volume(0.5); // dropped quietly
        let fake = FakePulse::start(&path).unwrap();
        let mut ok = false;
        for _ in 0..500 {
            if host.connected() {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ok, "connected after the server came up (retry every 2 s)");
        let _ = fake;
        host.stop();
    }

    #[test]
    fn fake_host_records_writes_and_notifies() {
        let h = FakeHost::new();
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        h.subscribe(Arc::new(move |_| {
            n2.fetch_add(1, Ordering::SeqCst);
        }));
        h.set_sink_volume(0.25);
        h.host_sets_sink(0.9, true);
        assert_eq!((h.writes(), h.sink(), n.load(Ordering::SeqCst)), (vec!["volume 0.2500".to_string()], Some((0.9, true)), 1));
    }
}
