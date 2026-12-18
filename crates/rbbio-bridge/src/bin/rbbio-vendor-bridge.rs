//! `rbbio-vendor-bridge --device /dev/binder --probe`: finds the vendor fingerprint HAL and prints what it says.
//! `--serve SOCKET` serves rbbio's vendor protocol (rbbio-vendor) on a unix socket until killed. Enrollment needs a Gatekeeper token
//! (`HatSource`): not wired yet, so `enroll` answers an error on a real HAL (rbbio DESIGN.md 6).

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use rbbinder::{Parcel, ProcessState, SpIBinder, Status};
use rbbio_bridge::*;

const SM_DESCRIPTOR: &str = "android.os.IServiceManager";

fn sm_call(cm: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(SM_DESCRIPTOR);
    build(&mut d);
    let mut r = cm.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn list(cm: &SpIBinder) -> Vec<String> {
    sm_call(cm, 6, |d| d.write_i32(0b1111)).ok().and_then(|mut r| r.read_string_array().ok().flatten()).unwrap_or_default().into_iter().flatten().collect()
}

fn get(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    sm_call(cm, 1, |d| d.write_str16(name)).ok().and_then(|mut r| r.read_strong_binder().ok().flatten())
}

fn main() {
    let mut device = String::from("/dev/binder");
    let mut probe = false;
    let mut serve_path: Option<String> = None;
    let mut gk_state: Option<String> = None;
    let mut wait = 30u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--device" => device = args.next().expect("--device PATH"),
            "--probe" => probe = true,
            "--serve" => serve_path = args.next(),
            "--gatekeeper-state" => gk_state = args.next(),
            "--wait" => wait = args.next().and_then(|v| v.parse().ok()).expect("--wait SECONDS"),
            _ => {
                eprintln!("usage: rbbio-vendor-bridge --device PATH (--probe | --serve SOCKET [--gatekeeper-state DIR]) [--wait SECONDS]");
                std::process::exit(2);
            }
        }
    }
    let ps = ProcessState::open(&device, 4).unwrap_or_else(|e| {
        eprintln!("rbbio-vendor-bridge: cannot open {device}: {e}");
        std::process::exit(1);
    });
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let mut hal = None;
    for _ in 0..wait * 2 {
        if let Some(b) = get(&cm, SERVICE_NAME) {
            hal = Some(b);
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    eprintln!("services: {:?}", list(&cm));
    let Some(hal) = hal else {
        eprintln!("rbbio-vendor-bridge: {SERVICE_NAME} did not appear within {wait} s");
        std::process::exit(3);
    };
    let fp = Fingerprint::new(hal);
    if let Some(path) = serve_path {
        // With --gatekeeper-state DIR enrollment tokens come from Trusty's Gatekeeper (handles kept in DIR); without it `enroll` says why it cannot.
        let hat: Arc<dyn rbbio_bridge::serve::HatSource> = match gk_state {
            Some(dir) => {
                let mut gk = None;
                for _ in 0..wait * 2 {
                    if let Some(b) = get(&cm, rbbio_bridge::gatekeeper::SERVICE_NAME) {
                        gk = Some(b);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                match gk {
                    Some(b) => Arc::new(rbbio_bridge::gatekeeper::GatekeeperHat::new(rbbio_bridge::gatekeeper::Gatekeeper::new(b), dir.into())),
                    None => {
                        eprintln!("rbbio-vendor-bridge: {} did not appear: enrollment will be refused", rbbio_bridge::gatekeeper::SERVICE_NAME);
                        Arc::new(rbbio_bridge::serve::NoHat)
                    }
                }
            }
            None => Arc::new(rbbio_bridge::serve::NoHat),
        };
        let bridge = Arc::new(rbbio_bridge::serve::Bridge::new(fp, hat));
        eprintln!("rbbio-vendor-bridge: serving {path}");
        if let Err(e) = rbbio_bridge::serve::serve(bridge, std::path::Path::new(&path)) {
            eprintln!("rbbio-vendor-bridge: {path}: {e}");
            std::process::exit(1);
        }
        return;
    }
    if !probe {
        return;
    }
    match fp.get_sensor_props() {
        Ok(props) => {
            for p in &props {
                println!("sensor {} strength={} type={} max_enrollments={} components={:?} locations={} detect_interaction={} hal_touches={} hal_illumination={}", p.sensor_id, p.strength_word(), p.sensor_type, p.max_enrollments, p.components, p.locations, p.supports_detect_interaction, p.hal_handles_display_touches, p.hal_controls_illumination);
            }
            if props.is_empty() {
                println!("no sensors");
            }
            let (tx, rx) = channel();
            let cb = SessionCallback::binder(tx);
            if let Some(p) = props.first() {
                match fp.create_session(p.sensor_id, 0, &cb) {
                    Ok(session) => {
                        println!("session created");
                        let _ = session.get_authenticator_id();
                        match rx.recv_timeout(Duration::from_secs(10)) {
                            Ok(ev) => println!("event: {ev:?}"),
                            Err(_) => println!("no event within 10 s"),
                        }
                        let _ = session.close();
                    }
                    Err(e) => println!("createSession failed: {e:?}"),
                }
            }
        }
        Err(e) => {
            eprintln!("getSensorProps failed: {e:?}");
            std::process::exit(4);
        }
    }
    let _ = Arc::strong_count(&ps);
}
