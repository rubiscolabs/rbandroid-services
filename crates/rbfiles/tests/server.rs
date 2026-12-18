//! The daemon over a real socket: the protocol, descriptors, scoped access, and who may connect.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use rbfiles::config::{Config, Root};
use rbfiles::fs::Fs;
use rbfiles::protocol::*;
use rbfiles::server::Server;

struct Env {
    dir: PathBuf,
    server: Server,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn env(tag: &str, auth: impl Fn(u32) -> bool + Send + Sync + 'static) -> Env {
    // a SHORT path: unix socket names are limited to ~107 bytes and the project path is long
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/d");
    std::fs::create_dir_all(&base).unwrap();
    let dir = base.canonicalize().unwrap().join(format!("fs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("docs/sub")).unwrap();
    std::fs::create_dir_all(dir.join("pics")).unwrap();
    std::fs::write(dir.join("docs/hello.txt"), "hello").unwrap();
    std::fs::write(dir.join("pics/p.png"), [1, 2, 3, 4]).unwrap();
    std::fs::write(dir.join("secret.txt"), "top secret").unwrap();
    std::os::unix::fs::symlink("../secret.txt", dir.join("docs/link")).unwrap();
    let cfg = Config { roots: vec![
        Root { id: "documents".into(), title: "Documents".into(), path: dir.join("docs"), writable: true, hidden: false },
        Root { id: "pictures".into(), title: "Pictures".into(), path: dir.join("pics"), writable: false, hidden: false },
        Root { id: "clip".into(), title: "Clipboard".into(), path: dir.join("pics"), writable: false, hidden: true },
    ] };
    let server = Server::start(&dir.join("s.sock"), Arc::new(Fs::new(cfg)), Arc::new(auth)).unwrap();
    Env { dir, server }
}

fn ok(r: std::io::Result<Result<Vec<u8>, RemoteError>>) -> Vec<u8> {
    r.unwrap().unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn roots_stat_list_open_and_write_through_descriptors() {
    let e = env("basic", |_| true);
    let mut c = Client::connect(&e.server.path).unwrap();
    let hello = ok(c.request(op::HELLO, |_| {}));
    assert_eq!(Rd::new(&hello).u32(), Some(VERSION));
    // roots: the hidden one is not listed
    let r = ok(c.request(op::ROOTS, |_| {}));
    let mut rd = Rd::new(&r);
    assert_eq!(rd.u16(), Some(2));
    assert_eq!((rd.str().unwrap(), rd.str().unwrap(), rd.u8().unwrap()), ("documents".to_string(), "Documents".to_string(), 1));
    rd.i64().unwrap();
    assert_eq!((rd.str().unwrap(), rd.str().unwrap(), rd.u8().unwrap()), ("pictures".to_string(), "Pictures".to_string(), 0));
    // list
    let l = ok(c.request(op::LIST, |w| {
        w.str("documents:");
    }));
    let mut rd = Rd::new(&l);
    assert_eq!(rd.u32(), Some(2), "hello.txt and sub; the symlink is not listed");
    assert_eq!(rd.str().as_deref(), Some("hello.txt"));
    // read through a descriptor
    let mut f = std::fs::File::from(c.open("documents:hello.txt", "r").unwrap().unwrap());
    let mut s = String::new();
    f.read_to_string(&mut s).unwrap();
    assert_eq!(s, "hello");
    // create + write through a descriptor
    let created = ok(c.request(op::CREATE, |w| {
        w.str("documents:").str("new.txt").u8(0);
    }));
    assert_eq!(Rd::new(&created).str().as_deref(), Some("documents:new.txt"));
    let mut f = std::fs::File::from(c.open("documents:new.txt", "w").unwrap().unwrap());
    f.write_all(b"written by the app").unwrap();
    drop(f);
    assert_eq!(std::fs::read_to_string(e.dir.join("docs/new.txt")).unwrap(), "written by the app");
    // several requests on one connection keep working
    for _ in 0..20 {
        ok(c.request(op::STAT, |w| {
            w.str("documents:new.txt");
        }));
    }
}

#[test]
fn errors_are_statused_and_the_scope_holds() {
    let e = env("scope", |_| true);
    let mut c = Client::connect(&e.server.path).unwrap();
    let err = |r: std::io::Result<Result<Vec<u8>, RemoteError>>| r.unwrap().unwrap_err().status;
    assert_eq!(err(c.request(op::STAT, |w| { w.str("documents:nope"); })), status::NOT_FOUND);
    assert_eq!(err(c.request(op::STAT, |w| { w.str("documents:../secret.txt"); })), status::INVALID);
    assert_eq!(err(c.request(op::STAT, |w| { w.str("documents:link"); })), status::NOT_FOUND, "a link out is not a document");
    assert_eq!(c.open("documents:link", "r").unwrap().unwrap_err().status, status::DENIED);
    assert_eq!(c.open("pictures:p.png", "w").unwrap().unwrap_err().status, status::DENIED, "read-only root");
    assert_eq!(c.open("pictures:p.png", "r").unwrap().is_ok(), true);
    assert_eq!(c.open("nosuch:x", "r").unwrap().unwrap_err().status, status::NOT_FOUND);
    assert_eq!(c.open("documents:hello.txt", "zz").unwrap().unwrap_err().status, status::INVALID);
    assert_eq!(err(c.request(op::DELETE, |w| { w.str("pictures:p.png"); })), status::DENIED);
    assert!(e.dir.join("pics/p.png").exists());
    assert_eq!(err(c.request(77, |_| {})), status::UNKNOWN_OP);
    // a truncated request is answered, not fatal
    assert_eq!(err(c.request(op::STAT, |_| {})), status::INVALID);
    ok(c.request(op::HELLO, |_| {}));
    assert_eq!(e.dir.join("secret.txt").exists(), true);
}

#[test]
fn only_allowed_uids_are_served() {
    let me = unsafe { libc::getuid() };
    let e = env("auth", move |u| u != me);
    let mut c = Client::connect(&e.server.path).unwrap();
    // the connection is accepted by the kernel and then dropped by the daemon
    assert!(c.request(op::HELLO, |_| {}).is_err());
    assert!(e.server.counters.refused.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    assert_eq!(e.server.counters.accepted.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn rename_copy_move_delete_over_the_wire() {
    let e = env("ops", |_| true);
    let mut c = Client::connect(&e.server.path).unwrap();
    let r = ok(c.request(op::RENAME, |w| { w.str("documents:hello.txt").str("hi.txt"); }));
    assert_eq!(Rd::new(&r).str().as_deref(), Some("documents:hi.txt"));
    let r = ok(c.request(op::COPY, |w| { w.str("documents:hi.txt").str("documents:sub"); }));
    assert_eq!(Rd::new(&r).str().as_deref(), Some("documents:sub/hi.txt"));
    let r = ok(c.request(op::MOVE, |w| { w.str("documents:sub/hi.txt").str("documents:"); }));
    assert_eq!(Rd::new(&r).str().as_deref(), Some("documents:hi (1).txt"));
    let r = ok(c.request(op::IS_CHILD, |w| { w.str("documents:").str("documents:hi.txt"); }));
    assert_eq!(r, [1]);
    let r = ok(c.request(op::SEARCH, |w| { w.str("documents:").str("HI").u32(10); }));
    assert_eq!(Rd::new(&r).u32(), Some(2));
    ok(c.request(op::DELETE, |w| { w.str("documents:hi.txt"); }));
    assert!(!e.dir.join("docs/hi.txt").exists());
}
