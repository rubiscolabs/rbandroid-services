//! The tap against the real binder driver (VM): a real service registers with a service manager
//! that hands out taps; a client calls through them.

use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rbbinder::status::*;
use rbbinder::*;
use rbtap::minism::MiniSm;
use rbtap::rec::{hex_encode, Kind, Side, Recording};
use rbtap::tap::{MemorySink, TapFactory, TapOptions, TapServiceManager};

static N: AtomicU32 = AtomicU32::new(0);

fn device() -> Option<PathBuf> {
    let mount = binderfs::sandbox_mount()?;
    let name = format!("tap{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    Some(binderfs::create_device(&mount, &name).unwrap())
}

fn svc(desc: &str, f: impl Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static) -> Arc<dyn Remotable> {
    Arc::new(FnService {
        descriptor: desc.into(),
        f: move |c: u32, d: &mut Parcel, r: &mut Parcel, fl: u32| f(c, d, r, fl),
    })
}

fn req(desc: &str, build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    build(&mut d);
    d
}

struct World {
    sink: Arc<MemorySink>,
    _tap_ps: Arc<ProcessState>,
    _real_ps: Arc<ProcessState>,
    client_ps: Arc<ProcessState>,
    oneways: Arc<AtomicUsize>,
    cb_seen_by_service: Arc<Mutex<Vec<bool>>>,
    uid_seen: Arc<Mutex<Vec<u32>>>,
}

/// tap SM (context manager) + a real service "svc" registered through it + a client connection.
fn world(opts: TapOptions) -> Option<World> {
    let dev = device()?;
    let sink = Arc::new(MemorySink::default());
    let factory = TapFactory::new(sink.clone(), opts);
    let tap_ps = ProcessState::open(&dev, 8).unwrap();
    let sm = TapServiceManager::new(Arc::new(MiniSm::new()), factory);
    tap_ps.become_context_manager(Arc::new(sm)).unwrap();
    tap_ps.start_thread_pool();

    let oneways = Arc::new(AtomicUsize::new(0));
    let ow = oneways.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sn = seen.clone();
    let uids = Arc::new(Mutex::new(Vec::new()));
    let us = uids.clone();
    let real_ps = ProcessState::open(&dev, 8).unwrap();
    real_ps.start_thread_pool();
    let service = svc("test.IEcho", move |code, data, reply, flags| {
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
                // call the client's callback (through the tap that the request carried)
                let cb = data.read_strong_binder().unwrap().expect("cb");
                sn.lock().unwrap().push(matches!(cb, SpIBinder::Remote(_)));
                let mut r = cb.transact(1, &req("test.ICb", |d| d.write_i32(5)), 0).unwrap();
                Status::read_header(&mut r).unwrap();
                let v = r.read_i32().unwrap();
                reply.write_no_exception();
                reply.write_i32(v + 100);
                OK
            }
            3 => {
                assert!(flags & FLAG_ONEWAY != 0, "one-way stays one-way");
                ow.fetch_add(1, Ordering::SeqCst);
                OK
            }
            4 => {
                let thing = svc("test.IThing", |c, d, r, _| {
                    assert_eq!(c, 1);
                    assert!(d.enforce_interface("test.IThing"));
                    r.write_no_exception();
                    r.write_i32(d.read_i32().unwrap() * 3);
                    OK
                });
                reply.write_no_exception();
                reply.write_strong_binder(Some(&SpIBinder::Local(thing)));
                OK
            }
            5 => {
                us.lock().unwrap().push(calling_uid());
                reply.write_no_exception();
                reply.write_u32(calling_uid());
                OK
            }
            6 => {
                let fd = data.read_file_descriptor().unwrap();
                std::fs::File::from(fd).write_all(b"via tap").unwrap();
                reply.write_no_exception();
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    });
    let sm_proxy = real_ps.context_manager();
    let mut r = sm_proxy
        .transact(
            5,
            &req("android.os.IServiceManager", |d| {
                d.write_str16("svc");
                d.write_strong_binder(Some(&SpIBinder::Local(service)));
                d.write_bool(false);
                d.write_i32(8);
            }),
            0,
        )
        .unwrap();
    Status::read_header(&mut r).unwrap();

    let client_ps = ProcessState::open(&dev, 4).unwrap();
    client_ps.start_thread_pool();
    Some(World { sink, _tap_ps: tap_ps, _real_ps: real_ps, client_ps, oneways, cb_seen_by_service: seen, uid_seen: uids })
}

fn get_service(ps: &Arc<ProcessState>, name: &str) -> SpIBinder {
    let mut r = ps
        .context_manager()
        .transact(1, &req("android.os.IServiceManager", |d| d.write_str16(name)), 0)
        .unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap().expect("service")
}

#[test]
fn calls_are_logged_forwarded_and_objects_are_wrapped() {
    let Some(w) = world(TapOptions::default()) else { return };
    let svc_b = get_service(&w.client_ps, "svc");
    // the client holds a handle to a tap, not to the service
    assert_eq!(svc_b.interface_descriptor().unwrap(), "test.IEcho");

    // 1. plain call: bytes in the log equal the bytes the client sent and received
    let d = req("test.IEcho", |d| d.write_str16("hi"));
    let mut r = svc_b.transact(1, &d, 0).unwrap();
    let reply_hex = hex_encode(r.data());
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_str16().unwrap(), "echo:hi");
    let ev = w.sink.take();
    let txin: Vec<_> = ev.iter().filter(|e| e.kind == Kind::TxIn && e.code == 1 && e.name.as_deref() == Some("svc")).collect();
    assert_eq!(txin.len(), 1, "{ev:#?}");
    assert_eq!(hex_encode(&txin[0].blob.data), hex_encode(d.data()));
    assert_eq!(txin[0].from_pid, Some(std::process::id() as i32));
    let rep = ev.iter().find(|e| e.kind == Kind::RepOut && e.re == txin[0].id).unwrap();
    assert_eq!(hex_encode(&rep.blob.data), reply_hex);

    // 2. a callback: the real service gets a binder (a tap of the client's callback) and calls it
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let cb = svc("test.ICb", move |c, d, r, _| {
        assert_eq!(c, 1);
        assert!(d.enforce_interface("test.ICb"));
        h.fetch_add(1, Ordering::SeqCst);
        r.write_no_exception();
        r.write_i32(d.read_i32().unwrap() * 2);
        OK
    });
    let mut r = svc_b
        .transact(2, &req("test.IEcho", |d| d.write_strong_binder(Some(&SpIBinder::Local(cb)))), 0)
        .unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 110);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(*w.cb_seen_by_service.lock().unwrap(), vec![true]);
    let ev = w.sink.take();
    let nested: Vec<_> = ev.iter().filter(|e| e.kind == Kind::TxIn && e.name.as_deref().is_some_and(|n| n.starts_with("svc#"))).collect();
    assert_eq!(nested.len(), 1, "the callback call went through its own tap: {ev:#?}");
    assert!(nested[0].name.as_deref().unwrap().starts_with("svc#ICb@pid"), "{:?}", nested[0].name);

    // 3. one-way stays one-way, in order
    for _ in 0..3 {
        svc_b.transact(3, &req("test.IEcho", |_| {}), FLAG_ONEWAY).unwrap();
    }
    let t0 = std::time::Instant::now();
    while w.oneways.load(Ordering::SeqCst) < 3 {
        assert!(t0.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let ev = w.sink.take();
    assert_eq!(ev.iter().filter(|e| e.kind == Kind::TxIn && e.code == 3 && e.oneway()).count(), 3);
    assert!(ev.iter().all(|e| e.kind != Kind::RepOut), "no reply for one-way");

    // 4. an object returned by the service is a tap too
    let mut r = svc_b.transact(4, &req("test.IEcho", |_| {}), 0).unwrap();
    Status::read_header(&mut r).unwrap();
    let thing = r.read_strong_binder().unwrap().unwrap();
    let mut r = thing.transact(1, &req("test.IThing", |d| d.write_i32(7)), 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 21);
    let ev = w.sink.take();
    assert!(
        ev.iter().any(|e| e.kind == Kind::TxIn && e.name.as_deref().is_some_and(|n| n.starts_with("svc#IThing"))),
        "{:#?}",
        ev.iter().map(|e| (&e.kind, &e.name)).collect::<Vec<_>>()
    );

    // 5. a transport status survives
    assert_eq!(svc_b.transact(99, &req("test.IEcho", |_| {}), 0).unwrap_err(), UNKNOWN_TRANSACTION);
    let ev = w.sink.take();
    assert!(ev.iter().any(|e| e.kind == Kind::RepOut && e.status == Some(UNKNOWN_TRANSACTION)));

    // 6. fds are dup'd through
    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let (mut rd, wr) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
    svc_b.transact(6, &req("test.IEcho", |d| d.write_file_descriptor(wr.as_fd()).unwrap()), 0).unwrap();
    drop(wr);
    let mut s = String::new();
    rd.read_to_string(&mut s).unwrap();
    assert_eq!(s, "via tap");
    let ev = w.sink.take();
    let fdev = ev.iter().find(|e| e.kind == Kind::TxIn && e.code == 6).unwrap();
    assert!(fdev.blob.fds[0].starts_with("pipe:"), "{:?}", fdev.blob.fds);

    // the log is a valid recording: server-side calls pair up
    let mut all = vec![];
    all.extend(ev);
    let rec = Recording { events: all };
    let calls = rec.calls(Side::Server);
    assert!(calls.iter().any(|c| c.code == 6));
}

#[test]
fn the_same_real_object_gets_the_same_tap() {
    let Some(w) = world(TapOptions::default()) else { return };
    let a = get_service(&w.client_ps, "svc");
    let b = get_service(&w.client_ps, "svc");
    assert!(a.ptr_eq(&b), "binder identity is preserved");
}

/// Runs `f` on a thread whose uid (as the driver sees it) is `uid`.
fn as_uid<T: Send + 'static>(uid: u32, f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::spawn(move || {
        // SAFETY: raw per-thread syscall; this thread ends afterwards.
        assert_eq!(unsafe { libc::syscall(libc::SYS_setresuid, uid, uid, -1i32) }, 0);
        f()
    })
    .join()
    .unwrap()
}

#[test]
fn spoof_uid_forwards_the_callers_uid() {
    for spoof in [false, true] {
        let Some(w) = world(TapOptions { spoof_uid: spoof, ..Default::default() }) else { return };
        let svc_b = get_service(&w.client_ps, "svc");
        let seen = as_uid(1234, move || {
            let mut r = svc_b.transact(5, &req("test.IEcho", |_| {}), 0).unwrap();
            Status::read_header(&mut r).unwrap();
            r.read_u32().unwrap()
        });
        let ev = w.sink.take();
        let txin = ev.iter().find(|e| e.kind == Kind::TxIn && e.code == 5 && e.name.as_deref() == Some("svc")).unwrap();
        assert_eq!(txin.from_uid, Some(1234), "the tap always records the original uid");
        assert_eq!(seen, if spoof { 1234 } else { 0 }, "spoof_uid = {spoof}");
        assert_eq!(*w.uid_seen.lock().unwrap(), vec![seen]);
    }
}
