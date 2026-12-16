//! The fake compositor must not be a rubber stamp: each protocol violation below is answered with the error a
//! real compositor gives, and valid use passes. (rbwayland's own requests are validated by `Connection::request`
//! first, so these tests write the offending requests with the raw wire API.)

mod support;

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use rbwayland::proto::*;
use rbwayland::wire::{self, Transport, Value};
use support::*;

/// A raw client: ids chosen by hand, requests sent without any check.
struct Raw {
    t: Transport,
}

impl Raw {
    fn connect(f: &Fake) -> Raw {
        let s = UnixStream::connect(&f.socket).unwrap();
        Raw { t: Transport::new(s).unwrap() }
    }
    fn send(&mut self, obj: u32, op: u16, args: Vec<Value>) {
        self.t.queue(wire::encode(obj, op, args).unwrap());
        self.t.flush().unwrap();
    }
    /// registry (id 2) + bind of every global we need, ids 3..
    fn bind_all(&mut self, f: &Fake) {
        self.send(1, wl_display::req::GET_REGISTRY, vec![Value::NewId(2)]);
        f.wait_ok("globals", |v| v.log.len() >= 1);
        // names are 1.. in the order the fake announces them
        let names = [("wl_compositor", 6), ("wl_subcompositor", 1), ("wl_shm", 1), ("xdg_wm_base", 6), ("wp_viewporter", 1)];
        for (i, (n, v)) in names.iter().enumerate() {
            self.send(2, wl_registry::req::BIND, vec![Value::Uint(i as u32 + 1), Value::NewIdDyn { interface: n.to_string(), version: *v, id: 3 + i as u32 }]);
        }
    }
    fn error(&mut self, f: &Fake) -> Option<String> {
        f.wait(Duration::from_secs(2), |v| !v.errors.is_empty());
        f.view().errors.first().cloned()
    }
}

// object ids after bind_all: compositor 3, subcompositor 4, shm 5, wm_base 6, viewporter 7

#[test]
fn valid_surface_lifecycle_has_no_errors() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(10, wl_surface::req::COMMIT, vec![]);
    c.send(10, wl_surface::req::DESTROY, vec![]);
    f.wait_ok("destroy", |v| v.log.iter().any(|l| l.contains("wl_surface#10.destroy")));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn request_on_a_destroyed_object_is_invalid_object() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(10, wl_surface::req::DESTROY, vec![]);
    c.send(10, wl_surface::req::COMMIT, vec![]);
    let e = c.error(&f).expect("a protocol error");
    assert!(e.contains("invalid object 10"), "{e}");
}

#[test]
fn buffer_before_the_first_configure_is_refused() {
    let f = Fake::start(Opts { auto_configure: None, ..Opts::default() });
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    // a 1x1 shm buffer
    let fd = memfd(4, &[0; 4]);
    c.send(5, wl_shm::req::CREATE_POOL, vec![Value::NewId(11), Value::Fd(fd), Value::Int(4)]);
    c.send(11, wl_shm_pool::req::CREATE_BUFFER, vec![Value::NewId(12), Value::Int(0), Value::Int(1), Value::Int(1), Value::Int(4), Value::Uint(0)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(6, xdg_wm_base::req::GET_XDG_SURFACE, vec![Value::NewId(13), Value::Object(10)]);
    c.send(13, xdg_surface::req::GET_TOPLEVEL, vec![Value::NewId(14)]);
    c.send(10, wl_surface::req::ATTACH, vec![Value::Object(12), Value::Int(0), Value::Int(0)]);
    c.send(10, wl_surface::req::COMMIT, vec![]);
    let e = c.error(&f).expect("a protocol error");
    assert!(e.contains("before the first configure"), "{e}");
}

#[test]
fn ack_of_an_unknown_serial_is_refused_and_a_valid_one_accepted() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(6, xdg_wm_base::req::GET_XDG_SURFACE, vec![Value::NewId(13), Value::Object(10)]);
    c.send(13, xdg_surface::req::GET_TOPLEVEL, vec![Value::NewId(14)]);
    c.send(10, wl_surface::req::COMMIT, vec![]);
    let v = f.wait_ok("configure", |v| v.toplevels.first().is_some_and(|t| t.sent_serial != 0));
    let serial = v.toplevels[0].sent_serial;
    c.send(13, xdg_surface::req::ACK_CONFIGURE, vec![Value::Uint(serial)]);
    f.wait_ok("acked", |v| v.toplevels[0].configured);
    assert!(f.errors().is_empty());
    c.send(13, xdg_surface::req::ACK_CONFIGURE, vec![Value::Uint(4242)]);
    let e = c.error(&f).unwrap();
    assert!(e.contains("serial 4242"), "{e}");
}

#[test]
fn viewport_source_outside_the_buffer_is_refused_at_commit() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    let fd = memfd(4 * 10 * 10, &[]);
    c.send(5, wl_shm::req::CREATE_POOL, vec![Value::NewId(11), Value::Fd(fd), Value::Int(400)]);
    c.send(11, wl_shm_pool::req::CREATE_BUFFER, vec![Value::NewId(12), Value::Int(0), Value::Int(10), Value::Int(10), Value::Int(40), Value::Uint(0)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(7, wp_viewporter::req::GET_VIEWPORT, vec![Value::NewId(15), Value::Object(10)]);
    c.send(15, wp_viewport::req::SET_SOURCE, vec![Value::fixed(5.0), Value::fixed(0.0), Value::fixed(10.0), Value::fixed(10.0)]);
    c.send(10, wl_surface::req::ATTACH, vec![Value::Object(12), Value::Int(0), Value::Int(0)]);
    c.send(10, wl_surface::req::COMMIT, vec![]);
    // a plain wl_surface has no xdg role: the commit applies and the viewport is checked
    let e = c.error(&f).expect("out_of_buffer");
    assert!(e.contains("outside the 10x10 buffer"), "{e}");
}

#[test]
fn viewport_values_are_validated_on_the_request() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(7, wp_viewporter::req::GET_VIEWPORT, vec![Value::NewId(15), Value::Object(10)]);
    c.send(15, wp_viewport::req::SET_DESTINATION, vec![Value::Int(0), Value::Int(10)]);
    assert!(c.error(&f).unwrap().contains("bad viewport destination"));
}

#[test]
fn subsurface_rules() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(11)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(12)]);
    c.send(4, wl_subcompositor::req::GET_SUBSURFACE, vec![Value::NewId(20), Value::Object(11), Value::Object(10)]);
    c.send(4, wl_subcompositor::req::GET_SUBSURFACE, vec![Value::NewId(21), Value::Object(12), Value::Object(10)]);
    // 12 above its sibling 11 is fine; above the unrelated... there is none, so use a surface that is not a sibling
    c.send(21, wl_subsurface::req::PLACE_ABOVE, vec![Value::Object(11)]);
    f.wait_ok("place", |v| v.log.iter().any(|l| l.contains("place_above")));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    // a stacking change is only visible after the parent commits
    assert_eq!(f.view().surfaces[&10].children, Vec::<u32>::new());
    c.send(10, wl_surface::req::COMMIT, vec![]);
    let v = f.wait_ok("parent commit", |v| v.surfaces[&10].children.len() == 2);
    assert_eq!(v.surfaces[&10].children, vec![11, 12]);
    // placing relative to a non-sibling is an error
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(13)]);
    c.send(21, wl_subsurface::req::PLACE_ABOVE, vec![Value::Object(13)]);
    assert!(c.error(&f).unwrap().contains("not a sibling"));
}

#[test]
fn synchronized_subsurface_state_waits_for_the_parent() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.bind_all(&f);
    let fd = memfd(4, &[1, 2, 3, 4]);
    c.send(5, wl_shm::req::CREATE_POOL, vec![Value::NewId(30), Value::Fd(fd), Value::Int(4)]);
    c.send(30, wl_shm_pool::req::CREATE_BUFFER, vec![Value::NewId(31), Value::Int(0), Value::Int(1), Value::Int(1), Value::Int(4), Value::Uint(0)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(10)]);
    c.send(3, wl_compositor::req::CREATE_SURFACE, vec![Value::NewId(11)]);
    c.send(4, wl_subcompositor::req::GET_SUBSURFACE, vec![Value::NewId(20), Value::Object(11), Value::Object(10)]);
    c.send(11, wl_surface::req::ATTACH, vec![Value::Object(31), Value::Int(0), Value::Int(0)]);
    c.send(11, wl_surface::req::COMMIT, vec![]);
    f.wait_ok("child commit", |v| v.surfaces.get(&11).is_some_and(|s| s.commits == 1));
    assert_eq!(f.view().surfaces[&11].buffer, None, "cached until the parent commits");
    c.send(10, wl_surface::req::COMMIT, vec![]);
    let v = f.wait_ok("parent commit", |v| v.surfaces[&11].buffer == Some(31));
    assert_eq!(v.buffers[&31].pixel, Some(u32::from_le_bytes([1, 2, 3, 4])));
}

#[test]
fn dmabuf_params_are_validated() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.send(1, wl_display::req::GET_REGISTRY, vec![Value::NewId(2)]);
    f.wait_ok("globals", |v| !v.log.is_empty());
    // dmabuf is global 6 (after compositor, subcompositor, shm, xdg_wm_base, viewporter)
    c.send(2, wl_registry::req::BIND, vec![Value::Uint(6), Value::NewIdDyn { interface: "zwp_linux_dmabuf_v1".into(), version: 3, id: 3 }]);
    c.send(3, zwp_linux_dmabuf_v1::req::CREATE_PARAMS, vec![Value::NewId(4)]);
    c.send(4, zwp_linux_buffer_params_v1::req::ADD, vec![Value::Fd(pipe_fd()), Value::Uint(0), Value::Uint(0), Value::Uint(256), Value::Uint(0), Value::Uint(0)]);
    // an advertised format works and the fd is the same object
    c.send(4, zwp_linux_buffer_params_v1::req::CREATE_IMMED, vec![Value::NewId(5), Value::Int(8), Value::Int(8), Value::Uint(fourcc(b"AB24")), Value::Uint(0)]);
    let v = f.wait_ok("buffer", |v| v.buffers.contains_key(&5));
    assert_eq!(v.buffers[&5].kind, "dmabuf");
    assert_eq!(v.buffers[&5].planes[0].stride, 256);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    // an unadvertised format is a protocol error
    c.send(3, zwp_linux_dmabuf_v1::req::CREATE_PARAMS, vec![Value::NewId(6)]);
    c.send(6, zwp_linux_buffer_params_v1::req::ADD, vec![Value::Fd(pipe_fd()), Value::Uint(0), Value::Uint(0), Value::Uint(256), Value::Uint(0), Value::Uint(0)]);
    c.send(6, zwp_linux_buffer_params_v1::req::CREATE_IMMED, vec![Value::NewId(7), Value::Int(8), Value::Int(8), Value::Uint(fourcc(b"RG16")), Value::Uint(0)]);
    assert!(c.error(&f).unwrap().contains("was not advertised"));
    let _ = c.t.raw_fd().as_raw_fd();
}

#[test]
fn unknown_requests_and_versions_are_refused() {
    let f = Fake::start(Opts::default());
    let mut c = Raw::connect(&f);
    c.send(1, wl_display::req::GET_REGISTRY, vec![Value::NewId(2)]);
    // bind a global at a version above what is offered
    c.send(2, wl_registry::req::BIND, vec![Value::Uint(2), Value::NewIdDyn { interface: "wl_subcompositor".into(), version: 5, id: 3 }]);
    assert!(c.error(&f).unwrap().contains("bad bind"));
}
