//! Tests of the PulseAudio client against the fake server.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::fake::FakePulse;
use super::proto::*;
use super::*;
use crate::backend::*;
use crate::types::AudioChannelLayout;

static N: AtomicU32 = AtomicU32::new(0);

fn sock() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("rbpa-{}-{}.sock", std::process::id(), N.fetch_add(1, Ordering::SeqCst)))
}

fn fmt() -> PcmFormat {
    PcmFormat { sample_rate: 48000, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() }
}

fn cfg(path: &std::path::Path) -> PulseConfig {
    PulseConfig {
        socket: Some(path.to_path_buf()),
        cookie: Some("/nonexistent".into()),
        stall_timeout: Duration::from_millis(150),
        io_timeout: Duration::from_secs(2),
        ..Default::default()
    }
}

fn info() -> StreamInfo {
    StreamInfo { usage_or_source: 1, content_type: 2, name: "Android: music".into() }
}

#[test]
fn handshake_and_stream_creation() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    assert!(sink.is_connected());
    let st = server.state.lock().unwrap();
    assert_eq!(st.auth_version, 35, "protocol 35 without the SHM/memfd flags");
    assert_eq!(st.auth_cookie_len, 256);
    assert!(st.client_props.contains(&("application.name".to_string(), "Android".to_string())));
    let p = &st.playback[0];
    assert_eq!(p.spec, Some((sample_format::S16LE, 2, 48000)));
    assert_eq!(p.map, vec![1, 2]);
    assert_eq!(p.device, None, "the server's default sink: the host's routing decides");
    assert!(!p.corked);
    assert_eq!(p.tlength, 48000 * 40 / 1000 * 4);
    assert!(p.props.contains(&("media.name".to_string(), "Android: music".to_string())));
    assert!(p.props.contains(&("media.role".to_string(), "music".to_string())));
    assert!(!p.start_muted && !p.muted);
    assert_eq!(p.volume, vec![VOLUME_NORM; 2]);
}

#[test]
fn audio_arrives_in_order_and_complete() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    let mut want = vec![];
    for i in 0..50u32 {
        let chunk: Vec<u8> = (0..1920u32).map(|j| (i * 7 + j) as u8).collect();
        assert_eq!(sink.write(&chunk).unwrap(), chunk.len());
        want.extend(chunk);
    }
    assert!(server.wait_for(|s| s.playback[0].received.len() == want.len()));
    assert_eq!(server.received_audio(), want);
    assert_eq!(sink.dropped_bytes(), 0);
    // a partial frame is not sent
    sink.write(&[1, 2, 3]).unwrap();
    assert_eq!(server.state.lock().unwrap().playback[0].received.len(), want.len());
}

#[test]
fn write_waits_for_requests_the_pacing_of_the_device() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    server.state.lock().unwrap().initial_request = 960 * 4;
    server.state.lock().unwrap().request_every = 0; // the server never asks by itself
    let mut c = cfg(&path);
    c.stall_timeout = Duration::from_secs(3);
    let mut sink = PulseSink::new(c, fmt(), info());
    sink.start().unwrap();
    // 2 * 960 frames: the first half goes right away, the second waits for a REQUEST
    let data = vec![9u8; 960 * 4 * 2];
    let t = Instant::now();
    let h = std::thread::scope(|s| {
        let h = s.spawn(|| sink.write(&data).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!h.is_finished(), "blocked: the server asked for half of it");
        assert_eq!(server.state.lock().unwrap().playback[0].received.len(), 960 * 4);
        server.grant(960 * 4);
        h.join().unwrap()
    });
    assert_eq!(h, data.len());
    assert!(t.elapsed() >= Duration::from_millis(100));
    assert!(server.wait_for(|s| s.playback[0].received.len() == data.len()));
}

#[test]
fn a_stalled_server_drops_the_data_and_does_not_block_forever() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    server.state.lock().unwrap().initial_request = 0;
    server.state.lock().unwrap().request_every = 0;
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    let t = Instant::now();
    assert_eq!(sink.write(&vec![0u8; 3840]).unwrap(), 3840);
    let dt = t.elapsed();
    assert!(dt >= Duration::from_millis(140) && dt < Duration::from_secs(2), "{dt:?}");
    assert_eq!(sink.dropped_bytes(), 3840);
}

#[test]
fn cork_flush_drain_standby() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    sink.write(&vec![1u8; 3840]).unwrap();
    sink.pause().unwrap();
    assert!(server.state.lock().unwrap().playback[0].corked);
    sink.pause().unwrap(); // idempotent
    assert_eq!(server.commands(COMMAND_CORK_PLAYBACK_STREAM).len(), 1);
    // writing resumes (uncorks)
    sink.write(&vec![1u8; 3840]).unwrap();
    assert!(!server.state.lock().unwrap().playback[0].corked);
    sink.flush().unwrap();
    assert_eq!(server.commands(COMMAND_FLUSH_PLAYBACK_STREAM).len(), 1);
    sink.drain().unwrap();
    assert_eq!(server.state.lock().unwrap().playback[0].drains, 1);
    // a corked stream is not drained (it would never finish)
    sink.pause().unwrap();
    sink.drain().unwrap();
    assert_eq!(server.state.lock().unwrap().playback[0].drains, 1);
    sink.start().unwrap();
    // standby deletes the stream and closes the connection (the host may suspend the device)
    sink.standby().unwrap();
    assert!(!sink.is_connected());
    assert!(server.state.lock().unwrap().playback[0].deleted);
    assert_eq!(server.commands(COMMAND_DELETE_PLAYBACK_STREAM).len(), 1);
    // start again: a new connection and stream
    sink.start().unwrap();
    assert!(sink.is_connected());
    assert_eq!(server.state.lock().unwrap().playback.len(), 2);
    assert_eq!(server.state.lock().unwrap().connections, 2);
}

#[test]
fn latency_and_presented_frames() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    {
        let mut st = server.state.lock().unwrap();
        st.sink_usec = 10_000; // 480 frames in the sink
        st.queued_bytes = 960 * 4; // 960 frames queued in the stream
    }
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    sink.write(&vec![0u8; 4800 * 4]).unwrap(); // 4800 frames written
    let lat = sink.latency_us().unwrap();
    // (960 + 480) frames queued at 48 kHz = 30 ms, minus the little time that passed
    assert!(lat > 25_000 && lat <= 30_000, "{lat}");
    let p = sink.presented_frames().unwrap();
    assert!(p >= 4800 - 1440 && p <= 4800 - 1440 + 400, "{p}");
    assert_eq!(server.commands(COMMAND_GET_PLAYBACK_LATENCY).len(), 1, "cached for 20 ms");
    // more audio is queued
    sink.write(&vec![0u8; 480 * 4]).unwrap();
    let p2 = sink.presented_frames().unwrap();
    assert!(p2 >= p, "monotonic: {p} -> {p2}");
    // corked: the queue does not drain
    sink.pause().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let a = sink.presented_frames().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let b = sink.presented_frames().unwrap();
    assert!((b - a).abs() <= 1, "{a} {b}");
}

#[test]
fn volume_and_mute_go_to_the_sink_input_not_to_the_sink() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    // set before the stream exists: used at creation
    sink.set_volume(0.125, false).unwrap();
    sink.start().unwrap();
    {
        let st = server.state.lock().unwrap();
        assert_eq!(st.playback[0].volume, vec![VOLUME_NORM / 2; 2]);
        assert!(!st.playback[0].muted);
    }
    // changes while playing: SET_SINK_INPUT_VOLUME / SET_SINK_INPUT_MUTE of the sink input index
    sink.set_volume(1.0, true).unwrap();
    assert!(server.wait_for(|s| s.playback[0].muted && s.playback[0].volume == vec![VOLUME_NORM; 2]));
    let idx = server.state.lock().unwrap().playback[0].index;
    let vols = server.commands(COMMAND_SET_SINK_INPUT_VOLUME);
    assert_eq!(TagReader::new(&vols[0]).u32().unwrap(), idx);
    assert_eq!(server.commands(COMMAND_SET_SINK_INPUT_MUTE).len(), 1);
    // no other volume commands exist in the subset: the host's sink is never touched
    let cmds: Vec<u32> = server.state.lock().unwrap().commands.iter().map(|(c, _)| *c).collect();
    assert!(cmds.iter().all(|c| ![36, 38, 39, 40, 44, 45, 51].contains(c)), "{cmds:?}");
    sink.set_volume(1.0, false).unwrap();
    assert!(server.wait_for(|s| !s.playback[0].muted));
}

#[test]
fn start_muted_streams_are_silent_from_the_first_byte() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut c = cfg(&path);
    c.start_muted = true;
    let mut sink = PulseSink::new(c, fmt(), info());
    sink.start().unwrap();
    let st = server.state.lock().unwrap();
    assert!(st.playback[0].start_muted && st.playback[0].muted);
}

#[test]
fn a_killed_stream_is_recreated() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    sink.write(&vec![1u8; 1920]).unwrap();
    server.kill_playback();
    // wait for the notification to be processed by the next write
    std::thread::sleep(Duration::from_millis(50));
    sink.write(&vec![2u8; 1920]).unwrap();
    assert!(server.wait_for(|s| s.playback.len() == 2));
    assert!(server.wait_for(|s| s.playback[1].received.len() == 1920));
}

#[test]
fn no_server_means_discard_in_real_time() {
    let mut sink = PulseSink::new(cfg(&sock()), fmt(), info());
    sink.start().unwrap();
    assert!(!sink.is_connected());
    let t = Instant::now();
    // 20 ms of audio takes 20 ms: Android keeps its clock
    assert_eq!(sink.write(&vec![0u8; 960 * 4]).unwrap(), 960 * 4);
    let dt = t.elapsed();
    assert!(dt >= Duration::from_millis(19) && dt < Duration::from_millis(500), "{dt:?}");
    assert_eq!(sink.dropped_bytes(), 960 * 4);
    assert_eq!(sink.latency_us(), None);
    sink.standby().unwrap();
    sink.close();
}

#[test]
fn the_server_comes_back() {
    let path = sock();
    let mut c = cfg(&path);
    c.reconnect_interval = Duration::from_millis(50);
    let mut sink = PulseSink::new(c, fmt(), info());
    sink.start().unwrap();
    sink.write(&vec![0u8; 480 * 4]).unwrap();
    assert!(!sink.is_connected());
    let server = FakePulse::start(&path).unwrap();
    std::thread::sleep(Duration::from_millis(60));
    sink.write(&vec![7u8; 480 * 4]).unwrap();
    assert!(sink.is_connected());
    assert!(server.wait_for(|s| s.playback.first().is_some_and(|p| p.received.len() == 480 * 4)));
}

#[test]
fn record_stream_delivers_server_data() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let f = PcmFormat { sample_rate: 16000, channels: 1, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::mono() };
    let mut src = PulseSource::new(cfg(&path), f, StreamInfo { usage_or_source: 1, content_type: 0, name: "Android: mic".into() });
    src.start().unwrap();
    {
        let st = server.state.lock().unwrap();
        assert_eq!(st.record[0].spec, Some((sample_format::S16LE, 1, 16000)));
        assert_eq!(st.record[0].fragsize, 16000 * 40 / 1000 * 2);
        assert_eq!(st.record[0].device, None);
    }
    let data: Vec<u8> = (0..640u32).map(|i| i as u8).collect();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            server.push_record(&data[..300]);
            std::thread::sleep(Duration::from_millis(30));
            server.push_record(&data[300..]);
        });
        let mut out = vec![0u8; 640];
        assert_eq!(src.read(&mut out).unwrap(), 640);
        assert_eq!(out, data);
    });
    assert!(src.latency_us().unwrap() > 0);
    // nothing from the server for longer than the stall timeout: silence
    let mut out = vec![0x55u8; 320];
    let t = Instant::now();
    src.read(&mut out).unwrap();
    assert!(out.iter().all(|b| *b == 0));
    assert!(t.elapsed() >= Duration::from_millis(140));
    // cork, flush (drops what is queued), standby deletes the stream
    src.pause().unwrap();
    assert!(server.state.lock().unwrap().record[0].corked);
    server.push_record(&[1, 2, 3, 4]);
    std::thread::sleep(Duration::from_millis(20));
    src.flush().unwrap();
    assert_eq!(server.state.lock().unwrap().record[0].flushes, 1);
    src.start().unwrap();
    assert!(!server.state.lock().unwrap().record[0].corked);
    src.standby().unwrap();
    assert!(server.state.lock().unwrap().record[0].deleted);
}

#[test]
fn server_errors_are_not_fatal() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    server.state.lock().unwrap().fail_create = Some(error::ACCESS);
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    assert!(!sink.is_connected());
    sink.write(&vec![0u8; 192]).unwrap();
    assert_eq!(sink.dropped_bytes(), 192);
}

#[test]
fn sample_formats_and_roles() {
    assert_eq!(stream::pa_sample_format(SampleFormat::S16), 3);
    assert_eq!(stream::pa_sample_format(SampleFormat::F32), 5);
    assert_eq!(stream::pa_sample_format(SampleFormat::S24), 9);
    assert_eq!(stream::pa_sample_format(SampleFormat::S24In32), 11);
    assert_eq!(stream::pa_sample_format(SampleFormat::S32), 7);
    assert_eq!(stream::pa_sample_format(SampleFormat::U8), 0);
    assert_eq!(stream::media_role(1), "music");
    assert_eq!(stream::media_role(2), "phone");
    assert_eq!(stream::media_role(4), "event");
    assert_eq!(stream::media_role(14), "game");
}

#[test]
fn streams_opt_out_of_the_hosts_stream_restore() {
    let path = sock();
    let server = FakePulse::start(&path).unwrap();
    let mut sink = PulseSink::new(cfg(&path), fmt(), info());
    sink.start().unwrap();
    let props = server.state.lock().unwrap().playback[0].props.clone();
    assert!(props.contains(&("state.restore-props".to_string(), "false".to_string())));
    assert!(props.contains(&("state.restore-target".to_string(), "false".to_string())));
}

/// A real smoke test against the host's PulseAudio/PipeWire server, **silent and non-invasive**: the stream is created
/// muted (`PA_STREAM_START_MUTED`) at a tiny volume, it opts out of WirePlumber's stream restore, nothing of the host
/// (sinks, default device, volumes) is touched. Skipped when there is no server socket or it does not accept us.
#[test]
fn real_server_smoke_muted_tone() {
    let Some(path) = conn::default_socket_path().filter(|p| p.exists()) else {
        eprintln!("skipped: no PulseAudio socket");
        return;
    };
    let mut c = cfg(&path);
    c.cookie = None;
    c.start_muted = true;
    c.stall_timeout = Duration::from_millis(500);
    // the tone: 0.1 s of 440 Hz at 1% (and muted anyway)
    let fmt = PcmFormat { sample_rate: 48000, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() };
    let mut sink = PulseSink::new(c, fmt, StreamInfo { usage_or_source: 1, content_type: 2, name: "rbaudio test (muted)".into() });
    sink.set_volume(0.01, true).unwrap();
    sink.start().unwrap();
    if !sink.is_connected() {
        eprintln!("skipped: the server at {} did not accept the test stream", path.display());
        return;
    }
    let mut tone = vec![];
    for i in 0..4800 {
        let v = ((i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin() * 327.0) as i16;
        tone.extend_from_slice(&v.to_le_bytes());
        tone.extend_from_slice(&v.to_le_bytes());
    }
    let t = Instant::now();
    for chunk in tone.chunks(480 * 4) {
        assert_eq!(sink.write(chunk).unwrap(), chunk.len());
    }
    // the real server paced us (or buffered it): at most a few hundred ms, and nothing was dropped
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(sink.dropped_bytes(), 0);
    let lat = sink.latency_us().expect("latency from the server");
    assert!(lat < 2_000_000, "{lat}");
    let presented = sink.presented_frames().unwrap();
    assert!((0..=4800).contains(&presented), "{presented}");
    sink.drain().unwrap();
    sink.pause().unwrap();
    sink.start().unwrap();
    sink.flush().unwrap();
    sink.standby().unwrap();
    assert!(!sink.is_connected());
}
