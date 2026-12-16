//! Tests against the real kernel binder driver, in the rootless binderfs sandbox
//! (`cargo test` runs them through tools/binderfs-run.sh).

use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::status::*;
use rbbinder::*;

static DEV_N: AtomicU32 = AtomicU32::new(0);

/// A fresh binder context (device) in the sandbox's binderfs.
fn device() -> PathBuf {
    let m = binderfs_mount();
    let name = format!("t{}-{}", std::process::id(), DEV_N.fetch_add(1, Ordering::Relaxed));
    binderfs::create_device(&m, &name).expect("create binder device")
}

fn binderfs_mount() -> PathBuf {
    binderfs::sandbox_mount().expect("RB_BINDERFS not set: run through tools/binderfs-run.sh (cargo test does)")
}

type Handler = dyn Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static;

fn service(desc: &str, f: impl Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static) -> Arc<dyn Remotable> {
    let f: Box<Handler> = Box::new(f);
    Arc::new(FnService { descriptor: desc.to_string(), f })
}

fn call(b: &SpIBinder, desc: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    build(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

/// A context manager that is the "echo" service, and a client on the same device.
fn echo_pair() -> (Arc<ProcessState>, Arc<ProcessState>, SpIBinder) {
    let dev = device();
    let server = ProcessState::open(&dev, 8).unwrap();
    server
        .become_context_manager(service("test.IEcho", |code, data, reply, _| {
            if !data.enforce_interface("test.IEcho") {
                return BAD_TYPE;
            }
            match code {
                1 => {
                    let s = data.read_str16().unwrap();
                    reply.write_no_exception();
                    reply.write_str16(&format!("echo:{s}"));
                    OK
                }
                2 => {
                    let n = data.read_i32().unwrap();
                    if n < 0 {
                        Status::illegal_argument("negative").write_header(reply);
                    } else {
                        reply.write_no_exception();
                        reply.write_i32(n * 2);
                    }
                    OK
                }
                3 => {
                    let b = data.read_byte_array().unwrap().unwrap();
                    reply.write_no_exception();
                    reply.write_i64(b.len() as i64);
                    reply.write_i32(b.iter().fold(0u32, |a, x| a.wrapping_mul(31).wrapping_add(*x as u32)) as i32);
                    OK
                }
                _ => UNKNOWN_TRANSACTION,
            }
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    let cm = client.context_manager();
    (server, client, cm)
}

#[test]
fn echo_roundtrip() {
    let (_s, _c, cm) = echo_pair();
    let mut r = call(&cm, "test.IEcho", 1, |d| d.write_str16("hi ☃")).unwrap();
    assert_eq!(r.read_str16().unwrap(), "echo:hi ☃");
}

#[test]
fn ping_and_interface_descriptor() {
    let (_s, _c, cm) = echo_pair();
    assert!(cm.ping());
    assert_eq!(cm.interface_descriptor().unwrap(), "test.IEcho");
}

#[test]
fn exceptions_and_unknown_transactions() {
    let (_s, _c, cm) = echo_pair();
    let r = call(&cm, "test.IEcho", 2, |d| d.write_i32(21)).unwrap();
    assert_eq!(r.data_avail(), 4);
    let e = call(&cm, "test.IEcho", 2, |d| d.write_i32(-1)).unwrap_err();
    assert_eq!(e, Status::illegal_argument("negative"));
    let e = call(&cm, "test.IEcho", 99, |_| {}).unwrap_err();
    assert_eq!(e, Status::Transport(UNKNOWN_TRANSACTION));
    // wrong interface token: the service refuses with BAD_TYPE
    let e = call(&cm, "test.Other", 1, |d| d.write_str16("x")).unwrap_err();
    assert_eq!(e, Status::Transport(BAD_TYPE));
}

#[test]
fn large_payload() {
    let (_s, _c, cm) = echo_pair();
    let payload: Vec<u8> = (0..400_000u32).map(|i| (i * 7 + 3) as u8).collect();
    let want = payload.iter().fold(0u32, |a, x| a.wrapping_mul(31).wrapping_add(*x as u32)) as i32;
    let mut r = call(&cm, "test.IEcho", 3, |d| d.write_byte_array(Some(&payload))).unwrap();
    assert_eq!(r.read_i64().unwrap(), 400_000);
    assert_eq!(r.read_i32().unwrap(), want);
}

#[test]
fn many_threads_calling_at_once() {
    let (_s, c, cm) = echo_pair();
    let mut hs = Vec::new();
    for t in 0..8 {
        let cm = cm.clone();
        hs.push(std::thread::spawn(move || {
            for i in 0..200 {
                let mut r = call(&cm, "test.IEcho", 2, |d| d.write_i32(t * 1000 + i)).unwrap();
                assert_eq!(r.read_i32().unwrap(), (t * 1000 + i) * 2);
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    drop(c);
}

#[test]
fn binder_objects_cross_the_driver_and_nested_calls_work() {
    // The context manager keeps a "registry"; the client gives it a callback
    // object, the manager calls it back (the call re-enters the client while
    // the client waits for its own call to return: a nested transaction).
    let dev = device();
    let server = ProcessState::open(&dev, 8).unwrap();
    server
        .become_context_manager(service("test.IReg", |code, data, reply, _| {
            if !data.enforce_interface("test.IReg") {
                return BAD_TYPE;
            }
            match code {
                1 => {
                    let cb = data.read_strong_binder().unwrap().expect("callback");
                    let mut r = call(&cb, "test.ICallback", 1, |d| d.write_i32(20)).unwrap();
                    let v = r.read_i32().unwrap();
                    reply.write_no_exception();
                    reply.write_i32(v + 1);
                    OK
                }
                _ => UNKNOWN_TRANSACTION,
            }
        }))
        .unwrap();
    server.start_thread_pool();

    let client = ProcessState::open(&dev, 4).unwrap();
    let cm = client.context_manager();
    let cb = SpIBinder::Local(service("test.ICallback", |code, data, reply, _| {
        assert!(data.enforce_interface("test.ICallback"));
        assert_eq!(code, 1);
        let x = data.read_i32().unwrap();
        reply.write_no_exception();
        reply.write_i32(x * 2);
        OK
    }));
    // No thread pool in the client on purpose: the waiting thread itself serves the nested call.
    let mut r = call(&cm, "test.IReg", 1, |d| d.write_strong_binder(Some(&cb))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 41);
}

#[test]
fn a_binder_comes_back_as_the_same_local_object() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    // The manager hands back whatever binder it was given.
    server
        .become_context_manager(service("test.IBounce", |_code, data, reply, _| {
            assert!(data.enforce_interface("test.IBounce"));
            let b = data.read_strong_binder().unwrap();
            reply.write_no_exception();
            reply.write_strong_binder(b.as_ref());
            OK
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    client.start_thread_pool();
    let cm = client.context_manager();
    let mine = SpIBinder::Local(service("test.IMine", |_, _, _, _| OK));
    let mut r = call(&cm, "test.IBounce", 1, |d| d.write_strong_binder(Some(&mine))).unwrap();
    let back = r.read_strong_binder().unwrap().unwrap();
    assert!(back.ptr_eq(&mine), "a local object that went through the driver is the same object");
    // null survives too
    let mut r = call(&cm, "test.IBounce", 1, |d| d.write_strong_binder(None)).unwrap();
    assert!(r.read_strong_binder().unwrap().is_none());
}

#[test]
fn file_descriptors_are_passed() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    server
        .become_context_manager(service("test.IFd", |_code, data, reply, _| {
            assert!(data.enforce_interface("test.IFd"));
            let fd = data.read_file_descriptor().unwrap();
            let mut f = std::fs::File::from(fd);
            f.write_all(b"through binder").unwrap();
            reply.write_no_exception();
            OK
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    let cm = client.context_manager();

    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let (rd, wr) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
    call(&cm, "test.IFd", 1, |d| d.write_file_descriptor(wr.as_fd()).unwrap()).unwrap();
    drop(wr);
    let mut s = String::new();
    let mut rd = rd;
    rd.read_to_string(&mut s).unwrap();
    assert_eq!(s, "through binder");
}

#[test]
fn oneway_calls_do_not_wait() {
    let dev = device();
    let (tx, rx) = mpsc::channel::<i32>();
    let tx = Mutex::new(tx);
    let server = ProcessState::open(&dev, 4).unwrap();
    server
        .become_context_manager(service("test.IOneway", move |code, data, _reply, flags| {
            assert!(flags & FLAG_ONEWAY != 0);
            assert!(data.enforce_interface("test.IOneway"));
            let v = data.read_i32().unwrap();
            tx.lock().unwrap().send(v * 10 + code as i32).unwrap();
            OK
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    let cm = client.context_manager();
    for i in 0..5 {
        let mut d = Parcel::new();
        d.write_interface_token("test.IOneway");
        d.write_i32(i);
        cm.transact(1, &d, FLAG_ONEWAY).unwrap();
    }
    let got: Vec<i32> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
    assert_eq!(got, vec![1, 11, 21, 31, 41], "oneway transactions to one node arrive in order");
}

#[test]
fn calling_identity_is_the_callers() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    server
        .become_context_manager(service("test.IWho", |_code, _data, reply, _| {
            reply.write_no_exception();
            reply.write_i32(calling_pid());
            reply.write_u32(calling_uid());
            let t = clear_calling_identity();
            let own = calling_pid();
            restore_calling_identity(t);
            reply.write_i32(own);
            OK
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    let cm = client.context_manager();
    let mut r = call(&cm, "test.IWho", 1, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), std::process::id() as i32);
    assert_eq!(r.read_u32().unwrap(), unsafe { libc::getuid() });
    assert_eq!(r.read_i32().unwrap(), std::process::id() as i32);
}

// ---- death notifications need a second process: re-exec this test binary ----

struct Died(mpsc::Sender<()>);
impl DeathRecipient for Died {
    fn binder_died(&self, _who: &SpIBinder) {
        let _ = self.0.send(());
    }
}

/// Role of the child process in `death_notification`.
#[test]
fn role_binder_holder() {
    let Ok(dev) = std::env::var("RB_TEST_HOLDER_DEVICE") else { return };
    let ps = ProcessState::open(&dev, 2).unwrap();
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let obj = SpIBinder::Local(service("test.IHeld", |_, _, reply, _| {
        reply.write_no_exception();
        OK
    }));
    call(&cm, "test.IStore", 1, |d| d.write_strong_binder(Some(&obj))).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    std::process::exit(0);
}

#[test]
fn death_notification() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    let stored: Arc<Mutex<Option<SpIBinder>>> = Arc::new(Mutex::new(None));
    let st = stored.clone();
    server
        .become_context_manager(service("test.IStore", move |_code, data, reply, _| {
            assert!(data.enforce_interface("test.IStore"));
            *st.lock().unwrap() = data.read_strong_binder().unwrap();
            reply.write_no_exception();
            OK
        }))
        .unwrap();
    server.start_thread_pool();

    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "role_binder_holder", "--nocapture", "--test-threads=1"])
        .env("RB_TEST_HOLDER_DEVICE", &dev)
        .spawn()
        .unwrap();

    // wait for the child to register its object
    let held = loop {
        if let Some(b) = stored.lock().unwrap().clone() {
            break b;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(held.ping(), "the child's object answers while it lives");
    let (tx, rx) = mpsc::channel();
    let rec: Arc<dyn DeathRecipient> = Arc::new(Died(tx));
    held.link_to_death(rec.clone()).unwrap();
    child.wait().unwrap();
    rx.recv_timeout(Duration::from_secs(5)).expect("death notification");
    assert!(!held.ping(), "a dead object no longer answers");
}
