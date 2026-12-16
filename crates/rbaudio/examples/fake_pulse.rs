//! Runs the fake PulseAudio server of the tests on a socket, for cross-checking the protocol code against real
//! clients (`pactl --server=unix:PATH info`, `paplay --server=unix:PATH --raw ...`): prints what it receives.
//!
//!     cargo build -p rbaudio --example fake_pulse && target/debug/examples/fake_pulse /tmp/fake-pa.sock 5

use rbaudio::backend::pulse::fake::FakePulse;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("socket path");
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    let server = FakePulse::start(&path).expect("start");
    std::thread::sleep(std::time::Duration::from_secs(secs));
    let st = server.state.lock().unwrap();
    println!("connections: {}, auth version {:#x}, cookie len {}", st.connections, st.auth_version, st.auth_cookie_len);
    println!("client props: {:?}", st.client_props);
    for (c, p) in &st.commands {
        let hex: String = p.iter().take(600).map(|b| format!("{b:02x}")).collect();
        println!("command {c}: {} bytes: {hex}", p.len());
    }
    for p in &st.playback {
        println!("playback: spec {:?} map {:?} device {:?} corked {} received {} bytes props {:?} volume {:?}", p.spec, p.map, p.device, p.corked, p.received.len(), p.props, p.volume);
    }
    for r in &st.record {
        println!("record: {r:?}");
    }
}
