//! Creates one *muted* playback stream on the host's PulseAudio/PipeWire server, writes silence for N seconds and exits:
//! for looking at how the stream appears on the host (`pw-dump`, `pactl list sink-inputs`) without making any noise.
//!
//!     cargo run -p rbaudio --example pulse_probe -- 3

use std::time::{Duration, Instant};

use rbaudio::backend::pulse::{PulseConfig, PulseSink};
use rbaudio::backend::{PcmFormat, PcmSink, SampleFormat, StreamInfo};
use rbaudio::types::AudioChannelLayout;

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    let cfg = PulseConfig { start_muted: true, ..Default::default() };
    let fmt = PcmFormat { sample_rate: 48000, channels: 2, sample: SampleFormat::S16, channel_layout: AudioChannelLayout::stereo() };
    let mut sink = PulseSink::new(cfg, fmt, StreamInfo { usage_or_source: 1, content_type: 2, name: "rbaudio probe (muted)".into() });
    sink.set_volume(0.01, true).unwrap();
    sink.start().unwrap();
    println!("connected: {}", sink.is_connected());
    let t = Instant::now();
    let silence = vec![0u8; 480 * 4];
    while t.elapsed() < Duration::from_secs(secs) {
        sink.write(&silence).unwrap();
    }
    println!("latency {:?} us, presented {:?}, dropped {}", sink.latency_us(), sink.presented_frames(), sink.dropped_bytes());
    sink.standby().unwrap();
}
