//! The audio HAL over the real kernel binder driver (run in the VM rig, `cargo test -p rbaudio` does): a servicemanager
//! (`rbsm`), the HAL registered in it under the names audioserver looks up, and a client in another binder process
//! state that finds the services and plays/records through them, the queues' file descriptors crossing the driver.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use rbaudio::backend::wav::{parse_wav, WavBackend};
use rbaudio::client::{call, ModuleClient};
use rbaudio::driver::SystemClock;
use rbaudio::service::{desc, service_names, HalOptions, Services};
use rbaudio::types::*;
use rbaudio::wire::*;
use rbbinder::status::*;
use rbbinder::{binderfs, Parcel, ProcessState, SpIBinder, Status};
use rbsm::ServiceManager;

static N: AtomicU32 = AtomicU32::new(0);

struct World {
    _sm: Arc<ProcessState>,
    _hal_ps: Arc<ProcessState>,
    hal: Services,
    client_ps: Arc<ProcessState>,
    dir: std::path::PathBuf,
    dev: std::path::PathBuf,
}

fn world() -> World {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS (run through the VM rig)");
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dev = binderfs::create_device(&m, &format!("audio-{}-{n}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    let dir = std::env::temp_dir().join(format!("rbaudio-e2e-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hal_ps = ProcessState::open(&dev, 8).unwrap();
    hal_ps.start_thread_pool();
    let hal = Services::new(HalOptions::new(Arc::new(WavBackend::new(&dir)), Arc::new(SystemClock)));
    hal.register(&hal_ps.context_manager()).expect("registered in the servicemanager");

    let client_ps = ProcessState::open(&dev, 4).unwrap();
    client_ps.start_thread_pool();
    World { _sm: sm_ps, _hal_ps: hal_ps, hal, client_ps, dir, dev }
}

/// `IServiceManager::getService`.
fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    let mut r = call(cm, "android.os.IServiceManager", 1, |p| p.write_str16(name)).unwrap();
    r.read_strong_binder().unwrap()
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

#[test]
fn the_four_services_are_registered_under_the_names_audioserver_uses() {
    let w = world();
    let cm = w.client_ps.context_manager();
    for (name, d) in [
        (service_names::MODULE, desc::MODULE),
        (service_names::CONFIG, desc::CONFIG),
        (service_names::EFFECT_FACTORY, desc::EFFECT_FACTORY),
        (service_names::SOUND_DOSE_FACTORY, desc::SOUND_DOSE_FACTORY),
    ] {
        let b = get_service(&cm, name).unwrap_or_else(|| panic!("{name} is not registered"));
        assert!(b.ping(), "{name}");
        assert_eq!(b.interface_descriptor().unwrap(), d, "{name}");
    }
    assert_eq!(service_names::MODULE, "android.hardware.audio.core.IModule/default");
    assert_eq!(service_names::CONFIG, "android.hardware.audio.core.IConfig/default");
    assert_eq!(service_names::EFFECT_FACTORY, "android.hardware.audio.effect.IFactory/default");
    assert_eq!(service_names::SOUND_DOSE_FACTORY, "android.hardware.audio.sounddose.ISoundDoseFactory/default");
    assert!(get_service(&cm, "android.hardware.audio.core.IModule/nothing").is_none());
}

#[test]
fn query_the_module_over_binder() {
    let w = world();
    let b = get_service(&w.client_ps.context_manager(), service_names::MODULE).unwrap();
    let m = ModuleClient::new(b);
    assert_eq!(m.interface_version().unwrap(), 4);
    let ports = m.get_audio_ports().unwrap();
    assert_eq!(ports.len(), 6);
    assert_eq!(ports[0].name, "Speaker");
    assert_eq!(m.get_audio_routes().unwrap().len(), 3);
    assert_eq!(m.get_audio_port_configs().unwrap().len(), 2);
    let e = m.get_audio_port(99).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // the config service
    let cfg = get_service(&w.client_ps.context_manager(), service_names::CONFIG).unwrap();
    let mut r = call(&cfg, desc::CONFIG, 2, |_| {}).unwrap();
    let e: AudioHalEngineConfig = read_obj(&mut r).unwrap();
    assert!(e.volume_groups.len() >= 14);
    // the effect factory has none
    let f = get_service(&w.client_ps.context_manager(), service_names::EFFECT_FACTORY).unwrap();
    let mut r = call(&f, desc::EFFECT_FACTORY, 1, |p| {
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    let _ = (&w.hal, &w.dir);
}

#[test]
fn play_a_tone_and_record_through_the_real_driver() {
    let w = world();
    let m = ModuleClient::new(get_service(&w.client_ps.context_manager(), service_names::MODULE).unwrap());

    // ---- playback
    let out = port(&m, "primary output");
    let (ok, out_cfg) = m.set_audio_port_config(&mix_request(&out, 13, 48000, AudioChannelLayout::stereo())).unwrap();
    assert!(ok);
    let speaker_cfg = m.get_audio_port_configs().unwrap().into_iter().find(|c| c.port_id == port(&m, "Speaker").id).unwrap();
    let patch = m
        .set_audio_patch(&AudioPatch { source_port_config_ids: vec![out_cfg.id], sink_port_config_ids: vec![speaker_cfg.id], ..Default::default() })
        .unwrap();
    let s = m
        .open_output_stream(out_cfg.id, &SourceMetadata { tracks: vec![PlaybackTrackMetadata { usage: 1, ..Default::default() }] }, None, 960, None)
        .unwrap();
    assert_eq!(s.send(Command::GetStatus).state, stream_state::STANDBY);
    assert_eq!(s.send(Command::Start).state, stream_state::IDLE);
    let mut played = vec![];
    for b in 0..25 {
        let mut chunk = vec![];
        for i in 0..960 {
            let n = b * 960 + i;
            let v = ((n as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin() * 8000.0) as i16;
            chunk.extend_from_slice(&v.to_le_bytes());
            chunk.extend_from_slice(&v.to_le_bytes());
        }
        let r = s.write_burst(&chunk);
        assert_eq!((r.status, r.fmq_byte_count), (0, 3840));
        played.extend(chunk);
    }
    let st = s.send(Command::GetStatus);
    assert_eq!(st.observable.frames, 25 * 960);
    assert_eq!(st.state, stream_state::ACTIVE);

    // ---- recording at the same time, from a second client state ("another process" for the driver)
    let inp = port(&m, "primary input");
    let (ok, in_cfg) = m.set_audio_port_config(&mix_request(&inp, 14, 16000, AudioChannelLayout::mono())).unwrap();
    assert!(ok);
    let mic_cfg = m.get_audio_port_configs().unwrap().into_iter().find(|c| c.port_id == port(&m, "Built-In Mic").id).unwrap();
    m.set_audio_patch(&AudioPatch { source_port_config_ids: vec![mic_cfg.id], sink_port_config_ids: vec![in_cfg.id], ..Default::default() }).unwrap();
    let r = m.open_input_stream(in_cfg.id, &SinkMetadata { tracks: vec![RecordTrackMetadata { source: 1, ..Default::default() }] }, 640).unwrap();
    r.send(Command::Start);
    for _ in 0..5 {
        let (reply, data) = r.read_burst(640);
        assert_eq!((reply.status, reply.fmq_byte_count), (0, 640));
        assert_eq!(data.len(), 640);
    }

    // ---- closing: everything goes away cleanly
    assert_eq!(s.send(Command::Drain(drain_mode::DRAIN_ALL)).state, stream_state::DRAINING);
    s.close().unwrap();
    r.close().unwrap();
    m.reset_audio_patch(patch.id).unwrap();
    assert_eq!(w.hal.hal.open_stream_count(), 0);
    let file = std::fs::read(w.dir.join("rbaudio-0-out.wav")).unwrap();
    let (fmt, range) = parse_wav(&file).unwrap();
    assert_eq!((fmt.sample_rate, fmt.channels), (48000, 2));
    assert_eq!(&file[range], &played[..], "the tone came out of the HAL bit-exact through the queues");
}

#[test]
fn a_dead_client_does_not_leave_streams_open() {
    let w = world();
    let m = ModuleClient::new(get_service(&w.client_ps.context_manager(), service_names::MODULE).unwrap());
    let out = port(&m, "primary output");
    let (_, cfg) = m.set_audio_port_config(&mix_request(&out, 13, 48000, AudioChannelLayout::stereo())).unwrap();
    {
        let s = m.open_output_stream(cfg.id, &SourceMetadata::default(), None, 960, None).unwrap();
        s.send(Command::Start);
        assert_eq!(w.hal.hal.open_stream_count(), 1);
    } // the client lets go of the stream (binder reference counts reach zero in the HAL)
    for _ in 0..300 {
        if w.hal.hal.open_stream_count() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(w.hal.hal.open_stream_count(), 0, "the HAL closed the stream when the last reference to it went away");
    // and the port config is free again
    m.open_output_stream(cfg.id, &SourceMetadata::default(), None, 960, None).unwrap();
}

#[test]
fn many_clients_in_parallel() {
    let w = world();
    let cm = w.client_ps.context_manager();
    let mut handles = vec![];
    for t in 0..4 {
        let cm = cm.clone();
        handles.push(std::thread::spawn(move || {
            let m = ModuleClient::new(get_service(&cm, service_names::MODULE).unwrap());
            for i in 0..50 {
                assert_eq!(m.get_audio_ports().unwrap().len(), 6, "thread {t} call {i}");
                m.set_master_volume(((t * 50 + i) % 100) as f32 / 100.0).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let _ = (Parcel::new(), Status::Transport(0));
}

/// The client in a *different OS process* (the test binary re-executed): the queues are then really shared memory between
/// two address spaces and the futex wakes cross processes, like audioserver and the HAL.
#[test]
fn a_client_in_another_process_plays_through_the_queues() {
    if let Ok(dev) = std::env::var("RB_AUDIO_CHILD_DEVICE") {
        let ps = ProcessState::open(&dev, 2).unwrap();
        ps.start_thread_pool();
        let m = ModuleClient::new(get_service(&ps.context_manager(), service_names::MODULE).unwrap());
        let out = port(&m, "primary output");
        let (ok, cfg) = m.set_audio_port_config(&mix_request(&out, 13, 44100, AudioChannelLayout::mono())).unwrap();
        assert!(ok);
        // without a patch to a device the HAL discards the audio (there is no observer): connect it to the speaker
        let speaker_cfg = m.get_audio_port_configs().unwrap().into_iter().find(|c| c.port_id == port(&m, "Speaker").id).unwrap();
        m.set_audio_patch(&AudioPatch { source_port_config_ids: vec![cfg.id], sink_port_config_ids: vec![speaker_cfg.id], ..Default::default() }).unwrap();
        let s = m.open_output_stream(cfg.id, &SourceMetadata::default(), None, 882, None).unwrap();
        s.send(Command::Start);
        for b in 0..40u32 {
            let chunk: Vec<u8> = (0..441u32 * 2).map(|i| (i + b) as u8).collect();
            let r = s.write_burst(&chunk);
            assert_eq!((r.status, r.fmq_byte_count), (0, 882), "burst {b}");
        }
        s.close().unwrap();
        std::process::exit(0);
    }
    let w = world();
    let dev = w.dev.clone();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_client_in_another_process_plays_through_the_queues", "--nocapture", "--test-threads=1"])
        .env("RB_AUDIO_CHILD_DEVICE", &dev)
        .status()
        .unwrap();
    assert!(status.success(), "the child client failed: {status:?}");
    let file = std::fs::read(w.dir.join("rbaudio-0-out.wav")).unwrap();
    let (fmt, range) = parse_wav(&file).unwrap();
    assert_eq!((fmt.sample_rate, fmt.channels), (44100, 1));
    let expect: Vec<u8> = (0..40u32).flat_map(|b| (0..441u32 * 2).map(move |i| (i + b) as u8)).collect();
    assert_eq!(&file[range], &expect[..]);
}
