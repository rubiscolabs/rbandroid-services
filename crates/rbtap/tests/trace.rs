//! End-to-end test of `rbtrace`'s engine on real binder traffic (runs in the VM, as root, see
//! docs/VM.md; `harness = false`: this file's `main` is both the driver and, re-executed with
//! `RBTAP_ROLE=...`, the traced programs).
//!
//! Driver: makes a binder device, runs the *scenario* program under the tracer (twice: forked
//! under a seccomp filter, and attached to a running process with PTRACE_SYSCALL), then checks that
//! the recorded transactions are exactly what the programs themselves say they sent and received.
//!
//! Programs (all in this file):
//! * `scenario` (server S): context manager `test.IEcho` + thread pool; spawns the client.
//! * `client` (C): echo, int, 300 KB payload, nested call (S calls back into C), oneway x3,
//!   fd passing, a binder returned by S and called, an unknown code (status reply).
//!
//! Each program appends what it sent/received (the parcel bytes it handed to / got from libbinder,
//! i.e. `Parcel::data()`) to `$RBTAP_TRUTH`; the driver requires every such parcel to appear
//! byte-identical (data, object offsets) in the recording, at the right side and process.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::status::*;
use rbbinder::*;
use rbtap::ptrace::{Options, Tracer};
use rbtap::rec::{hex_encode, CallReply, Event, Kind, Recording, Side};

const IFACE: &str = "test.IEcho";

fn main() {
    match std::env::var("RBTAP_ROLE").as_deref() {
        Ok("scenario") => return role_server(false),
        Ok("scenario_wait") => return role_server(true),
        Ok("client") => return role_client(),
        _ => {}
    }
    let Some(mount) = binderfs::sandbox_mount() else {
        eprintln!("RB_BINDERFS not set: run through tools/vm/run.sh (cargo test does); skipping");
        return;
    };
    for mode in ["seccomp", "attach"] {
        run_mode(&mount, mode);
        println!("trace e2e [{mode}]: ok");
    }
}

// ---- truth log ---------------------------------------------------------------------------

fn truth(who: &str, kind: &str, p: &Parcel) {
    truth_raw(who, kind, &hex_encode(p.data()), &p.binder_object_offsets());
}

fn truth_raw(who: &str, kind: &str, hex: &str, offs: &[usize]) {
    let Ok(path) = std::env::var("RBTAP_TRUTH") else { return };
    let offs: Vec<String> = offs.iter().map(|o| o.to_string()).collect();
    let line = format!("{who}|{}|{kind}|{hex}|{}\n", std::process::id(), offs.join(","));
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
    f.write_all(line.as_bytes()).unwrap();
}

/// Calls `b` and logs what was sent and received.
fn call(who: &str, b: &SpIBinder, code: u32, flags: u32, build: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, StatusT> {
    let mut d = Parcel::new();
    d.write_interface_token(IFACE);
    build(&mut d);
    truth(who, "out", &d);
    match b.transact(code, &d, flags) {
        Ok(r) => {
            if flags & FLAG_ONEWAY == 0 {
                truth(who, "rep_in", &r);
            }
            Ok(r)
        }
        Err(s) => {
            truth_raw(who, "status", &s.to_string(), &[]);
            Err(s)
        }
    }
}

type Handler = dyn Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static;

/// A service whose every request and reply is logged as truth.
fn svc(desc: &str, who: &'static str, f: impl Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static) -> Arc<dyn Remotable> {
    let f: Box<Handler> = Box::new(f);
    Arc::new(FnService {
        descriptor: desc.to_string(),
        f: move |code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32| {
            truth(who, "in", data);
            let st = f(code, data, reply, flags);
            if st == OK && flags & FLAG_ONEWAY == 0 {
                truth(who, "rep_out", reply);
            }
            st
        },
    })
}

// ---- the programs ---------------------------------------------------------------------------

fn role_server(wait_for_go: bool) {
    let dev = std::env::var("RB_DEV").unwrap();
    if wait_for_go {
        let go = std::env::var("RBTAP_GO").unwrap();
        while !Path::new(&go).exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let ps = ProcessState::open(&dev, 8).unwrap();
    let oneways: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
    let ow = oneways.clone();
    let echo = svc(IFACE, "S", move |code, data, reply, flags| {
        if !data.enforce_interface(IFACE) {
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
                reply.write_no_exception();
                reply.write_i32(n * 2);
                OK
            }
            3 => {
                let b = data.read_byte_array().unwrap().unwrap();
                reply.write_no_exception();
                reply.write_i64(b.len() as i64);
                reply.write_byte_array(Some(&b[..b.len().min(100_000)]));
                OK
            }
            4 => {
                let cb = data.read_strong_binder().unwrap().expect("callback");
                let mut r = call("S", &cb, 1, 0, |d| d.write_i32(20)).unwrap();
                Status::read_header(&mut r).unwrap();
                let v = r.read_i32().unwrap();
                reply.write_no_exception();
                reply.write_i32(v + 1);
                OK
            }
            5 => {
                assert!(flags & FLAG_ONEWAY != 0);
                ow.lock().unwrap().push(data.read_i32().unwrap());
                OK
            }
            6 => {
                let fd = data.read_file_descriptor().unwrap();
                let mut f = std::fs::File::from(fd);
                f.write_all(b"fdwrite").unwrap();
                reply.write_no_exception();
                OK
            }
            7 => {
                let thing = svc("test.IThing", "S", |c, d, r, _| {
                    assert_eq!(c, 1);
                    assert!(d.enforce_interface("test.IThing"));
                    let x = d.read_i32().unwrap();
                    r.write_no_exception();
                    r.write_i32(x * 3);
                    OK
                });
                reply.write_no_exception();
                reply.write_strong_binder(Some(&SpIBinder::Local(thing)));
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    });
    ps.become_context_manager(echo).unwrap();
    ps.start_thread_pool();

    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .env("RBTAP_ROLE", "client")
        .spawn()
        .expect("spawn client");
    let st = child.wait().unwrap();
    assert!(st.success(), "client failed: {st}");
    let t0 = std::time::Instant::now();
    while oneways.lock().unwrap().len() < 3 {
        assert!(t0.elapsed() < Duration::from_secs(10), "oneway calls never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*oneways.lock().unwrap(), vec![100, 101, 102]);
}

fn role_client() {
    let dev = std::env::var("RB_DEV").unwrap();
    let ps = ProcessState::open(&dev, 4).unwrap();
    let cm = ps.context_manager();

    let mut r = call("C", &cm, 1, 0, |d| d.write_str16("hello binder")).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_str16().unwrap(), "echo:hello binder");

    let mut r = call("C", &cm, 2, 0, |d| d.write_i32(21)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 42);

    // large payload: the data lives in the driver's buffer, the read buffer only has the command
    let big: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let mut r = call("C", &cm, 3, 0, |d| d.write_byte_array(Some(&big))).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i64().unwrap(), 300_000);
    assert_eq!(r.read_byte_array().unwrap().unwrap(), &big[..100_000]);

    // nested: S calls this callback while C waits for its own call
    let cb = SpIBinder::Local(svc("test.ICb", "C", |code, data, reply, _| {
        assert_eq!(code, 1);
        assert!(data.enforce_interface(IFACE));
        let x = data.read_i32().unwrap();
        reply.write_no_exception();
        reply.write_i32(x * 2);
        OK
    }));
    let mut r = call("C", &cm, 4, 0, |d| d.write_strong_binder(Some(&cb))).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 41);

    // oneway, in order
    for i in 0..3 {
        call("C", &cm, 5, FLAG_ONEWAY, |d| d.write_i32(100 + i)).unwrap();
    }

    // a file descriptor
    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: fresh descriptors from pipe(2).
    let (mut rd, wr) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
    let r = call("C", &cm, 6, 0, |d| d.write_file_descriptor(wr.as_fd()).unwrap()).unwrap();
    drop(r);
    drop(wr);
    let mut s = String::new();
    rd.read_to_string(&mut s).unwrap();
    assert_eq!(s, "fdwrite");

    // S returns a binder, we call it
    let mut r = call("C", &cm, 7, 0, |_| {}).unwrap();
    Status::read_header(&mut r).unwrap();
    let thing = r.read_strong_binder().unwrap().unwrap();
    let mut d = Parcel::new();
    d.write_interface_token("test.IThing");
    d.write_i32(5);
    truth("C", "out", &d);
    let mut r = thing.transact(1, &d, 0).unwrap();
    truth("C", "rep_in", &r);
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 15);

    // an unknown code: a transport status instead of data
    let e = call("C", &cm, 99, 0, |_| {}).unwrap_err();
    assert_eq!(e, UNKNOWN_TRANSACTION);
}

// ---- the driver ----------------------------------------------------------------------------

fn run_mode(mount: &Path, mode: &str) {
    let pid = std::process::id();
    let dev = binderfs::create_device(mount, &format!("e2e-{mode}-{pid}")).unwrap();
    let truth_path = format!("/tmp/rbtap-truth-{mode}-{pid}");
    let _ = std::fs::remove_file(&truth_path);
    // SAFETY: the driver is single-threaded here; the children inherit these.
    unsafe {
        std::env::set_var("RB_DEV", &dev);
        std::env::set_var("RBTAP_TRUTH", &truth_path);
    }
    let events: Rc<RefCell<Vec<Event>>> = Rc::default();
    let sink = events.clone();
    let mut tracer = Tracer::new(Options { seccomp: mode == "seccomp" }, move |e| sink.borrow_mut().push(e));
    let exe = std::env::current_exe().unwrap();
    let mut code = 0;
    match mode {
        "seccomp" => {
            // SAFETY: as above.
            unsafe { std::env::set_var("RBTAP_ROLE", "scenario") };
            tracer.spawn(&[exe.to_string_lossy().into_owned()]).expect("spawn");
        }
        _ => {
            let go = format!("/tmp/rbtap-go-{pid}");
            let _ = std::fs::remove_file(&go);
            let child = std::process::Command::new(&exe)
                .env("RBTAP_ROLE", "scenario_wait")
                .env("RBTAP_GO", &go)
                .spawn()
                .unwrap();
            tracer.attach(child.id() as i32).expect("attach");
            std::fs::write(&go, b"go").unwrap();
        }
    }
    let rc = tracer.run().expect("run");
    if mode == "seccomp" {
        code = rc;
    }
    assert_eq!(code, 0, "the traced scenario failed (its own assertions): see stderr above");
    drop(tracer);
    let events = events.take();

    // the recording survives a trip through the file format
    let rec = Recording { events };
    let path = format!("/tmp/rbtap-rec-{mode}-{pid}.jsonl");
    rec.save(&path).unwrap();
    let rec = Recording::load(&path).unwrap();
    verify(&rec, &truth_path);
}

type Key = (&'static str, i32, String, String);

fn verify(rec: &Recording, truth_path: &str) {
    let ev = &rec.events;
    // 1. every parcel the programs say they sent/received is in the recording, byte for byte
    let mut seen: HashMap<Key, usize> = HashMap::new();
    for e in ev {
        let kind = match e.kind {
            Kind::TxOut => "out",
            Kind::TxIn => "in",
            Kind::RepOut => "rep_out",
            Kind::RepIn => "rep_in",
            _ => continue,
        };
        let offs = e.blob.offsets.iter().map(|o| o.to_string()).collect::<Vec<_>>().join(",");
        *seen.entry((kind, e.pid, hex_encode(&e.blob.data), offs)).or_default() += 1;
        if let (Some(st), Kind::RepIn) = (e.status, e.kind) {
            *seen.entry(("status", e.pid, st.to_string(), String::new())).or_default() += 1;
        }
        assert!(
            e.text.is_none() || e.kind == Kind::TxIn,
            "tracer could not read a payload: {:?}",
            e.text
        );
    }
    let text = std::fs::read_to_string(truth_path).expect("truth file");
    let mut n = 0;
    let mut kinds: HashMap<String, usize> = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('|').collect();
        let (who, pid, kind, hex, offs) = (f[0], f[1].parse::<i32>().unwrap(), f[2], f[3], f.get(4).copied().unwrap_or(""));
        let key: Key = (
            match kind {
                "out" => "out",
                "in" => "in",
                "rep_out" => "rep_out",
                "rep_in" => "rep_in",
                "status" => "status",
                k => panic!("truth kind {k}"),
            },
            pid,
            hex.to_string(),
            offs.to_string(),
        );
        let c = seen.get_mut(&key).unwrap_or_else(|| {
            panic!("{who} pid {pid} {kind}: parcel {} (offsets [{offs}]) is not in the recording", &hex[..hex.len().min(120)])
        });
        assert!(*c > 0, "{who} {kind}: parcel seen fewer times than the program says");
        *c -= 1;
        n += 1;
        *kinds.entry(format!("{who}.{kind}")).or_default() += 1;
    }
    println!("  {n} program-side parcels all found in the recording ({} events)", ev.len());
    assert!(n >= 30, "scenario too small: {kinds:?}");

    // 2. structure: pairing, linking across processes, nesting, oneway, fds, large payloads
    let server = rec.calls(Side::Server);
    let merged = rec.calls(Side::Merged);
    if merged.len() != server.len() {
        for c in &merged {
            if c.side == Side::Client {
                eprintln!("unlinked client call: id {} pid {} code {} flags {:#x} len {}", c.id, c.pid, c.code, c.flags, c.request.data.len());
            }
        }
        for e in ev.iter().filter(|e| e.kind == Kind::TxIn) {
            eprintln!("txin id {} pid {} code {} flags {:#x} from {:?} link {:?} len {}", e.id, e.pid, e.code, e.flags, e.from_pid, e.link, e.blob.data.len());
        }
    }
    assert_eq!(merged.len(), server.len(), "every client call was linked to the call its server received");
    let s_pid = ev.iter().find(|e| e.kind == Kind::TxIn && e.code == 4).unwrap().pid;
    let c_pid = ev.iter().find(|e| e.kind == Kind::TxOut && e.code == 4).unwrap().pid;
    assert_ne!(s_pid, c_pid);
    let iface = |c: &rbtap::Call| c.iface().unwrap_or_default();

    let echo = server.iter().find(|c| c.pid == s_pid && c.code == 1 && iface(c) == IFACE).unwrap();
    assert_eq!(echo.peer_pid, Some(c_pid));
    assert!(echo.link.is_some());
    let CallReply::Data(r) = &echo.reply else { panic!("echo reply: {:?}", echo.reply) };
    assert!(r.data.windows(4).any(|w| w == b"e\0c\0"), "reply carries the echoed string");

    let big = server.iter().find(|c| c.pid == s_pid && c.code == 3).unwrap();
    assert!(big.request.data.len() > 300_000, "large request fully captured: {}", big.request.data.len());
    let CallReply::Data(r) = &big.reply else { panic!() };
    assert!(r.data.len() > 100_000);

    // nested: server -> client call lies inside the client's call 4, and answers before it does
    let c4 = server.iter().find(|c| c.pid == s_pid && c.code == 4).unwrap();
    let cb = server.iter().find(|c| c.pid == c_pid && c.code == 1 && iface(c) == IFACE).unwrap();
    assert!(c4.t <= cb.t && cb.t <= cb.t_reply.unwrap() && cb.t_reply.unwrap() <= c4.t_reply.unwrap(), "nesting order");
    assert_eq!(cb.peer_pid, Some(s_pid));
    assert!(matches!(cb.reply, CallReply::Data(_)));
    assert_eq!(c4.request.offsets.len(), 1, "the callback binder object is listed");

    // oneway
    let ow: Vec<_> = server.iter().filter(|c| c.pid == s_pid && c.code == 5).collect();
    assert_eq!(ow.len(), 3);
    assert!(ow.iter().all(|c| c.oneway() && c.reply == CallReply::None));
    let vals: Vec<i32> = ow
        .iter()
        .map(|c| i32::from_le_bytes(c.request.data[c.request.data.len() - 4..].try_into().unwrap()))
        .collect();
    assert_eq!(vals, vec![100, 101, 102], "oneway order");

    // fds
    let fdcall = server.iter().find(|c| c.pid == s_pid && c.code == 6).unwrap();
    assert_eq!(fdcall.request.fds.len(), 1);
    assert!(fdcall.request.fds[0].starts_with("pipe:"), "fd described by its link target: {:?}", fdcall.request.fds);
    let client_fd = rec.calls(Side::Client).into_iter().find(|c| c.pid == c_pid && c.code == 6).unwrap();
    assert!(client_fd.request.fds[0].starts_with("pipe:"));

    // the object returned by S is called by C: handle != 0 on the client side
    let thing = rec.calls(Side::Client).into_iter().find(|c| c.pid == c_pid && c.iface().as_deref() == Some("test.IThing")).unwrap();
    assert_ne!(thing.target, 0);

    // status replies
    let bad = server.iter().find(|c| c.pid == s_pid && c.code == 99).unwrap();
    assert_eq!(bad.reply, CallReply::Status(UNKNOWN_TRANSACTION));

    // the pretty printer names interfaces, methods, processes and fds
    let mut table = rbtap::decode::MethodTable::new();
    table.add(IFACE, 4, "nested");
    let txt = rbtap::decode::format_recording(rec, &table, &rbtap::decode::DumpOptions::default());
    if std::env::var("RB_TAP_PRINT").is_ok() {
        println!("{txt}");
    }
    assert!(txt.contains("test.IEcho.nested"), "{txt}");
    assert!(txt.contains("TX_IN") && txt.contains("REP_OUT") && txt.contains("ONEWAY") && txt.contains("fd "), "{txt}");

    // processes were seen
    let procs: Vec<_> = ev.iter().filter(|e| e.kind == Kind::Proc).collect();
    assert!(procs.iter().any(|e| e.pid == s_pid) && procs.iter().any(|e| e.pid == c_pid));
    // timestamps never go backwards
    assert!(ev.windows(2).all(|w| w[0].t <= w[1].t));
}
