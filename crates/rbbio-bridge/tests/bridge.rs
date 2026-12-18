//! The bridge against a fake `IFingerprint` HAL over the real binder driver (rootless binderfs: `cargo test` goes through
//! tools/binderfs-run.sh) and the vendor JSON protocol of `rbbio-vendor` on a unix socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rbbinder::status::OK;
use rbbinder::*;
use rbbio_bridge::fake_hal::FakeHal;
use rbbio_bridge::serve::{Bridge, ZeroHat};
use rbbio_bridge::*;
use serde_json::{json, Value};

fn rig() -> (Arc<ProcessState>, Arc<ProcessState>, FakeHal) {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS not set: run through tools/binderfs-run.sh (cargo test does)");
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dev = binderfs::create_device(&m, &format!("b{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))).unwrap();
    let hal = FakeHal::new();
    let hal_binder = hal.binder();
    let server = ProcessState::open(&dev, 8).unwrap();
    // the context manager hands out the HAL for every GET_SERVICE (a service manager is not what is under test)
    let h = hal_binder.clone();
    server
        .become_context_manager(Arc::new(FnService {
            descriptor: "android.os.IServiceManager".into(),
            f: move |code: u32, data: &mut Parcel, reply: &mut Parcel, _| {
                let _ = data;
                if code == 1 {
                    reply.write_no_exception();
                    reply.write_strong_binder(Some(&h));
                    return OK;
                }
                rbbinder::status::UNKNOWN_TRANSACTION
            },
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 8).unwrap();
    client.start_thread_pool();
    (server, client, hal)
}

fn hal_proxy(client: &Arc<ProcessState>) -> Fingerprint {
    let cm = client.context_manager();
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(SERVICE_NAME);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    Fingerprint::new(r.read_strong_binder().unwrap().unwrap())
}

fn sock_path(tag: &str) -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/dev/shm".into());
    PathBuf::from(base).join(format!("rbbio-bridge-{tag}-{}.sock", std::process::id()))
}

fn op(path: &PathBuf, req: Value) -> (UnixStream, BufReader<UnixStream>) {
    let mut s = UnixStream::connect(path).unwrap();
    writeln!(s, "{req}").unwrap();
    let r = BufReader::new(s.try_clone().unwrap());
    (s, r)
}

fn next(r: &mut BufReader<UnixStream>) -> Value {
    r.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut l = String::new();
    r.read_line(&mut l).expect("a line");
    serde_json::from_str(&l).unwrap_or_else(|e| panic!("bad line {l:?}: {e}"))
}

#[test]
fn sensor_props_and_a_session_over_binder() {
    let (_s, client, _hal) = rig();
    let fp = hal_proxy(&client);
    let props = fp.get_sensor_props().unwrap();
    assert_eq!(props.len(), 1);
    let p = &props[0];
    assert_eq!((p.sensor_id, p.strength_word(), p.sensor_type, p.max_enrollments), (7, "strong", 3, 5));
    assert_eq!(p.components, vec!["fake-goodix".to_string()]);
    assert!(p.supports_detect_interaction && p.hal_controls_illumination);
    let (tx, rx) = std::sync::mpsc::channel();
    let cb = SessionCallback::binder(tx);
    let s = fp.create_session(7, 0, &cb).unwrap();
    s.enumerate_enrollments().unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::EnrollmentsEnumerated(vec![]));
    s.close().unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::SessionClosed);
}

#[test]
fn the_vendor_protocol_enrolls_authenticates_and_removes() {
    let (_s, client, hal) = rig();
    let path = sock_path("a");
    let bridge = Arc::new(Bridge::new(hal_proxy(&client), Arc::new(ZeroHat)));
    let b2 = bridge.clone();
    let p2 = path.clone();
    std::thread::spawn(move || {
        let _ = rbbio_bridge::serve::serve(b2, &p2);
    });
    for _ in 0..50 {
        if path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let (_c, mut r) = op(&path, json!({"op": "sensors"}));
    let v = next(&mut r);
    assert_eq!(v["sensors"][0]["id"], "7");
    assert_eq!(v["sensors"][0]["strength"], "strong");
    assert_eq!(v["sensors"][0]["modality"], "fingerprint");

    // enroll: three touches, a smudge in between gives a hint
    hal.touch("thumb");
    hal.touch("smudge");
    hal.touch("thumb");
    hal.touch("thumb");
    let (_c, mut r) = op(&path, json!({"op": "enroll", "sensor": "7", "user": "u", "label": "x"}));
    let mut seen = vec![];
    let done = loop {
        let v = next(&mut r);
        if v.get("done").is_some() {
            break v;
        }
        seen.push(v);
    };
    assert_eq!(done["done"], "ok", "{done}");
    let id = done["id"].as_str().unwrap().to_string();
    assert!(seen.iter().any(|v| v["ev"] == "hint" && v["text"] == "dirty-sensor"), "{seen:?}");
    assert_eq!(seen.last().unwrap()["remaining"], 0);

    let (_c, mut r) = op(&path, json!({"op": "list", "sensor": "7", "user": "u"}));
    assert_eq!(next(&mut r)["enrollments"][0]["id"], id.as_str());

    // authenticate: the right finger matches, another does not
    hal.touch("thumb");
    let (_c, mut r) = op(&path, json!({"op": "authenticate", "sensor": "7", "user": "u"}));
    let v = next(&mut r);
    assert_eq!((v["done"].as_str(), v["id"].as_str()), (Some("match"), Some(id.as_str())));
    hal.touch("stranger");
    let (_c, mut r) = op(&path, json!({"op": "authenticate", "sensor": "7", "user": "u"}));
    assert_eq!(next(&mut r)["done"], "no-match");

    // closing the connection cancels a waiting authentication: the next one is not eaten by a stale waiter
    let (c, r0) = op(&path, json!({"op": "authenticate", "sensor": "7", "user": "u"}));
    std::thread::sleep(Duration::from_millis(300));
    drop(r0); // both ends of the socket
    drop(c);
    std::thread::sleep(Duration::from_millis(500));
    hal.touch("thumb");
    let (_c, mut r) = op(&path, json!({"op": "authenticate", "sensor": "7", "user": "u"}));
    assert_eq!(next(&mut r)["done"], "match");

    // remove
    let (_c, mut r) = op(&path, json!({"op": "remove", "sensor": "7", "user": "u", "id": id}));
    assert_eq!(next(&mut r)["done"], "ok");
    let (_c, mut r) = op(&path, json!({"op": "list", "sensor": "7", "user": "u"}));
    assert!(next(&mut r)["enrollments"].as_array().unwrap().is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn enrollment_gets_its_token_from_gatekeeper_and_only_after_the_passcode() {
    use rbbio_bridge::fake_gatekeeper::FakeGatekeeper;
    use rbbio_bridge::gatekeeper::{Gatekeeper, GatekeeperHat};
    let (_s, client, hal) = rig();
    let gk = FakeGatekeeper::new();
    let state = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/dev/shm".into());
    let state = PathBuf::from(state).join(format!("rbbio-gk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    let hat_src = Arc::new(GatekeeperHat::new(Gatekeeper::new(gk.binder()), state.clone()));
    let path = sock_path("gk");
    let bridge = Arc::new(Bridge::new(hal_proxy(&client), hat_src));
    let (b2, p2) = (bridge.clone(), path.clone());
    std::thread::spawn(move || {
        let _ = rbbio_bridge::serve::serve(b2, &p2);
    });
    for _ in 0..50 {
        if path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let enroll = |hal: &FakeHal| {
        for _ in 0..3 {
            hal.touch("index");
        }
        let (_c, mut r) = op(&path, json!({"op": "enroll", "sensor": "7", "user": "u", "label": "x"}));
        loop {
            let v = next(&mut r);
            if v.get("done").is_some() {
                return v;
            }
        }
    };
    // no passcode yet: the HAL is never asked to enroll, the reason is said
    let v = enroll(&hal);
    assert_eq!(v["done"], "error");
    assert!(v["why"].as_str().unwrap().contains("no passcode"), "{v}");
    assert!(gk.verifies.lock().unwrap().is_empty());
    // a wrong-looking request is refused
    let (_c, mut r) = op(&path, json!({"op": "passcode", "user": "u", "passcode_hex": "zz"}));
    assert_eq!(next(&mut r)["done"], "error");
    // the passcode: enrolled in Gatekeeper once (handle file 0600), then the token minted for the HAL's challenge
    let hex = "31323334"; // "1234"
    let (_c, mut r) = op(&path, json!({"op": "passcode", "user": "u", "passcode_hex": hex}));
    assert_eq!(next(&mut r)["done"], "ok");
    let hp = state.join("u.handle");
    assert!(hp.exists());
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&hp).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // (the passcode op itself verified once with challenge 0 when a handle existed: none yet, so no verify so far)
    let v = enroll(&hal);
    assert_eq!(v["done"], "ok", "{v}");
    assert_eq!(gk.verifies.lock().unwrap().as_slice(), &[0x1234], "the token was minted for the challenge the HAL generated");
    // the passcode is single use: a second enrollment needs it again
    let v = enroll(&hal);
    assert!(v["why"].as_str().unwrap_or("").contains("no passcode"), "{v}");
    // a wrong passcode with an existing handle is refused by Gatekeeper and no token follows
    let (_c, mut r) = op(&path, json!({"op": "passcode", "user": "u", "passcode_hex": "30303030"}));
    assert_eq!(next(&mut r)["done"], "error");
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_file(&path);
}
