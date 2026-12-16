//! The client connection against a hand-driven peer: id reuse, zombies, errors, hostile events.

use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use rbwayland::conn::{Connection, Error};
use rbwayland::proto::*;
use rbwayland::wire::{self, Transport, Value};

fn pair() -> (Connection, Transport) {
    let (a, b) = UnixStream::pair().unwrap();
    (Connection::from_stream(a).unwrap(), Transport::new(b).unwrap())
}

fn serve(t: &mut Transport, obj: u32, op: u16, args: Vec<Value>) {
    t.queue(wire::encode(obj, op, args).unwrap());
    t.flush().unwrap();
}

fn read(c: &mut Connection) -> Result<usize, Error> {
    // the peer wrote synchronously on a socketpair: the data is there
    std::thread::sleep(Duration::from_millis(5));
    c.read()
}

#[test]
fn destroyed_objects_are_zombies_until_delete_id_and_their_ids_are_reused() {
    let (mut c, mut s) = pair();
    let cb = c.sync().unwrap();
    assert_eq!(cb, 2);
    // the compositor answers (done) and releases the id
    serve(&mut s, cb, wl_callback::ev::DONE, vec![Value::Uint(1)]);
    assert_eq!(read(&mut c).unwrap(), 1);
    let ev = c.next_event().unwrap();
    assert!(ev.is("wl_callback", wl_callback::ev::DONE));
    assert!(!c.is_alive(cb), "a callback is finished by its done event");
    // the id is still taken: a new object gets a fresh one
    let other = c.sync().unwrap();
    assert_eq!(other, 3);
    serve(&mut s, 1, wl_display::ev::DELETE_ID, vec![Value::Uint(cb)]);
    read(&mut c).unwrap();
    let reuse = c.sync().unwrap();
    assert_eq!(reuse, cb, "freed by delete_id, reused");
}

#[test]
fn a_late_event_for_a_destroyed_object_is_dropped_and_its_fd_consumed() {
    let (mut c, mut s) = pair();
    // dmabuf feedback's format_table carries an fd: an event on a destroyed object must still consume it
    let dmabuf = c.new_object(&zwp_linux_dmabuf_v1::INTERFACE, 4);
    let fb = c.create(dmabuf, zwp_linux_dmabuf_v1::req::GET_DEFAULT_FEEDBACK, &zwp_linux_dmabuf_feedback_v1::INTERFACE, |id| vec![Value::NewId(id)]).unwrap();
    c.request(fb, zwp_linux_dmabuf_feedback_v1::req::DESTROY, vec![]).unwrap();
    let mut p = [0i32; 2];
    // SAFETY: pipe(2).
    let (r, _w) = unsafe {
        libc::pipe(p.as_mut_ptr());
        (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1]))
    };
    serve(&mut s, fb, zwp_linux_dmabuf_feedback_v1::ev::FORMAT_TABLE, vec![Value::Fd(r), Value::Uint(8)]);
    assert_eq!(read(&mut c).unwrap(), 1);
    assert!(c.next_event().is_none());
    assert_eq!(c.late_events, 1);
    // the descriptor was taken from the queue (the next event must not receive it by mistake)
    serve(&mut s, 1, wl_display::ev::DELETE_ID, vec![Value::Uint(fb)]);
    read(&mut c).unwrap();
}

#[test]
fn a_display_error_is_fatal_and_carries_its_fields() {
    let (mut c, mut s) = pair();
    serve(&mut s, 1, wl_display::ev::ERROR, vec![Value::Object(7), Value::Uint(3), Value::str("no such thing")]);
    match read(&mut c) {
        Err(Error::Protocol(p)) => assert_eq!((p.object, p.code, p.message.as_str()), (7, 3, "no such thing")),
        o => panic!("{o:?}"),
    }
    // nothing more can be sent
    assert!(c.sync().is_err());
}

#[test]
fn eof_is_a_disconnect() {
    let (mut c, s) = pair();
    drop(s);
    assert!(matches!(read(&mut c), Err(Error::Disconnected)));
}

#[test]
fn a_nonsense_event_is_a_wire_error() {
    let (mut c, mut s) = pair();
    let cb = c.sync().unwrap();
    // wl_callback has one event (opcode 0); opcode 9 is nonsense
    s.queue(wire::Encoded { bytes: [cb.to_ne_bytes(), ((8u32 << 16) | 9).to_ne_bytes()].concat(), fds: vec![] });
    s.flush().unwrap();
    assert!(matches!(read(&mut c), Err(Error::Wire(_))));
}

#[test]
fn a_garbage_frame_size_is_a_wire_error() {
    let (mut c, mut s) = pair();
    s.queue(wire::Encoded { bytes: [1u32.to_ne_bytes(), ((3u32 << 16) | 0).to_ne_bytes()].concat(), fds: vec![] });
    s.flush().unwrap();
    assert!(matches!(read(&mut c), Err(Error::Wire(_))));
}

#[test]
fn events_for_unknown_objects_are_ignored() {
    let (mut c, mut s) = pair();
    serve(&mut s, 99, wl_callback::ev::DONE, vec![Value::Uint(0)]);
    assert_eq!(read(&mut c).unwrap(), 1);
    assert!(c.next_event().is_none());
    assert_eq!(c.late_events, 1);
}

#[test]
fn registry_tracks_global_and_global_remove() {
    let (mut c, mut s) = pair();
    let reg = c.init_registry().unwrap();
    serve(&mut s, reg, wl_registry::ev::GLOBAL, vec![Value::Uint(1), Value::str("wl_shm"), Value::Uint(1)]);
    serve(&mut s, reg, wl_registry::ev::GLOBAL, vec![Value::Uint(2), Value::str("wl_output"), Value::Uint(4)]);
    read(&mut c).unwrap();
    assert_eq!(c.globals.len(), 2);
    assert_eq!(c.find_global("wl_output").unwrap().version, 4);
    serve(&mut s, reg, wl_registry::ev::GLOBAL_REMOVE, vec![Value::Uint(1)]);
    read(&mut c).unwrap();
    assert!(c.find_global("wl_shm").is_none());
}

#[test]
fn bind_clamps_the_version_to_what_we_know() {
    let (mut c, _s) = pair();
    c.init_registry().unwrap();
    c.globals.push(rbwayland::conn::Global { name: 1, interface: "wl_compositor".into(), version: 99 });
    let g = c.globals[0].clone();
    let id = c.bind(&g, &wl_compositor::INTERFACE, 6).unwrap();
    assert_eq!(c.version_of(id), Some(6));
    // requests newer than the bound version are refused locally
    let sub = c.new_object(&wl_surface::INTERFACE, 1);
    assert!(c.request(sub, wl_surface::req::SET_BUFFER_TRANSFORM, vec![Value::Int(0)]).is_err(), "needs version 2");
}
