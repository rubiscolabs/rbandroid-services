//! `rbaudio-hal`: the audio HAL service. Registers `android.hardware.audio.core.IModule/default`,
//! `...IConfig/default`, `android.hardware.audio.effect.IFactory/default` and
//! `android.hardware.audio.sounddose.ISoundDoseFactory/default` in the service manager of a binder device and serves them.
//!
//! ```text
//! rbaudio-hal [--device /dev/binder] [--backend pulse|null|wav:DIR] [--pulse-socket PATH]
//!             [--pulse-sink NAME] [--pulse-source NAME] [--latency-ms N] [--volumes-dir DIR]
//!             [--telephony] [--realtime] [--start-muted] [--threads N]
//! ```
//! Environment: `RBAUDIO_DEVICE`, `RBAUDIO_BACKEND`, `PULSE_SERVER`/`XDG_RUNTIME_DIR` (the PulseAudio socket).

use std::path::PathBuf;
use std::sync::Arc;

use rbaudio::backend::null::NullBackend;
use rbaudio::backend::pulse::{PulseBackend, PulseConfig};
use rbaudio::backend::wav::WavBackend;
use rbaudio::backend::BackendFactory;
use rbaudio::driver::SystemClock;
use rbaudio::service::{HalOptions, Services};
use rbbinder::ProcessState;

fn usage() -> ! {
    eprintln!(
        "usage: rbaudio-hal [--device /dev/binder] [--backend pulse|null|wav:DIR] [--pulse-socket PATH] [--pulse-sink NAME]\n\
         \x20                  [--pulse-source NAME] [--latency-ms N] [--volumes-dir DIR] [--telephony] [--realtime] [--start-muted] [--threads N]"
    );
    std::process::exit(2);
}

fn main() {
    let mut device = std::env::var("RBAUDIO_DEVICE").unwrap_or_else(|_| "/dev/binder".into());
    let mut backend = std::env::var("RBAUDIO_BACKEND").unwrap_or_else(|_| "pulse".into());
    let mut pulse = PulseConfig::default();
    let mut volumes_dir: Option<PathBuf> = None;
    let mut telephony = false;
    let mut realtime = false;
    let mut threads = 16u32;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--device" => device = val(),
            "--backend" => backend = val(),
            "--pulse-socket" => pulse.socket = Some(val().into()),
            "--pulse-sink" => pulse.sink = Some(val()),
            "--pulse-source" => pulse.source = Some(val()),
            "--latency-ms" => pulse.target_latency_ms = val().parse().unwrap_or_else(|_| usage()),
            "--volumes-dir" => volumes_dir = Some(val().into()),
            "--telephony" => telephony = true,
            "--realtime" => realtime = true,
            "--start-muted" => pulse.start_muted = true,
            "--threads" => threads = val().parse().unwrap_or_else(|_| usage()),
            _ => usage(),
        }
    }
    let backend: Arc<dyn BackendFactory> = match backend.as_str() {
        "null" => Arc::new(NullBackend),
        "pulse" => Arc::new(PulseBackend::new(pulse)),
        s if s.starts_with("wav:") => {
            // `DIR/mic.wav` (when it exists) is what the microphone hears, looped: the harness' tone for the AudioRecord loopback test
            let mut w = WavBackend::new(&s[4..]);
            let mic = std::path::Path::new(&s[4..]).join("mic.wav");
            // (the VM rig cannot put files into /out before the run: the harness adds it as /rbs/mic.wav)
            if mic.exists() {
                w.input_wav = Some(mic);
            } else if std::path::Path::new("/rbs/mic.wav").exists() {
                w.input_wav = Some("/rbs/mic.wav".into());
            }
            Arc::new(w)
        }
        _ => usage(),
    };
    let ps = ProcessState::open(&device, threads).unwrap_or_else(|e| {
        eprintln!("rbaudio-hal: cannot open {device}: {e}");
        std::process::exit(1);
    });
    let mut opts = HalOptions::new(backend, Arc::new(SystemClock));
    opts.telephony = telephony;
    opts.realtime = realtime;
    if let Some(d) = &volumes_dir {
        opts.engine = rbaudio::engine::load_engine_config(d);
    }
    let services = Services::new(opts);
    ps.start_thread_pool();
    if let Err(e) = services.register(&ps.context_manager()) {
        eprintln!("rbaudio-hal: cannot register in the service manager of {device}: {e}");
        std::process::exit(1);
    }
    eprintln!("rbaudio-hal: serving {} services on {device}", services.named().len());
    ps.join_thread_pool();
}
