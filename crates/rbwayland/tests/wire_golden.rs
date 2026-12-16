//! Golden bytes of the requests the Rubisco compositor will see, written from the Wayland wire-format spec
//! (wayland.xml, "Wire Format"; all words little endian here) and the protocol XMLs, not from our encoder.
//! Object ids are the deterministic ones `Connection` hands out.

mod support;

use std::os::unix::net::UnixStream;

use rbwayland::conn::Connection;
use rbwayland::proto::*;
use rbwayland::wire::{Transport, Value};

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// header words for `object`, `opcode`, total `size` in bytes
fn hdr(object: u32, opcode: u32, size: u32) -> [u32; 2] {
    [object, (size << 16) | opcode]
}

fn pair() -> (Connection, Transport) {
    let (a, b) = UnixStream::pair().unwrap();
    (Connection::from_stream(a).unwrap(), Transport::new(b).unwrap())
}

fn drain(c: &mut Connection, t: &mut Transport) -> (Vec<u8>, usize) {
    assert!(c.flush().unwrap());
    t.fill().unwrap();
    let mut bytes = vec![];
    while let Some(m) = t.next_raw().unwrap() {
        bytes.extend(words(&hdr(m.object, m.opcode as u32, m.body.len() as u32 + 8)));
        bytes.extend(m.body);
    }
    (bytes, t.in_fds.len())
}

#[test]
fn display_registry_and_bind() {
    let (mut c, mut t) = pair();
    let reg = c.init_registry().unwrap();
    assert_eq!(reg, 2);
    let cb = c.sync().unwrap();
    assert_eq!(cb, 3);
    let (b, _) = drain(&mut c, &mut t);
    let mut want = words(&hdr(1, 1, 12)); // wl_display.get_registry(new_id 2)
    want.extend(words(&[2]));
    want.extend(words(&hdr(1, 0, 12))); // wl_display.sync(new_id 3)
    want.extend(words(&[3]));
    assert_eq!(b, want);
}

#[test]
fn registry_bind_bytes() {
    let (mut c, mut t) = pair();
    c.init_registry().unwrap();
    // fake a global announcement the way the server would
    c.globals.push(rbwayland::conn::Global { name: 7, interface: "wl_compositor".into(), version: 6 });
    let g = c.globals[0].clone();
    let id = c.bind(&g, &wl_compositor::INTERFACE, 6).unwrap();
    assert_eq!(id, 3);
    let (b, _) = drain(&mut c, &mut t);
    let mut want = words(&hdr(1, 1, 12));
    want.extend(words(&[2]));
    // wl_registry.bind(name 7, "wl_compositor" (14 bytes with NUL, padded to 16), version 6, id 3): 8+4+4+16+4+4 = 40
    want.extend(words(&hdr(2, 0, 40)));
    want.extend(words(&[7, 14]));
    want.extend(b"wl_compositor\0\0\0");
    want.extend(words(&[6, 3]));
    assert_eq!(b, want);
}

fn bound(c: &mut Connection, t: &mut Transport) {
    c.init_registry().unwrap();
    for (n, name) in ["wl_compositor", "wl_subcompositor", "wl_shm", "xdg_wm_base", "wp_viewporter", "zwp_linux_dmabuf_v1"].iter().enumerate() {
        c.globals.push(rbwayland::conn::Global { name: n as u32 + 1, interface: name.to_string(), version: 6 });
    }
    let list = c.globals.clone();
    c.bind(&list[0], &wl_compositor::INTERFACE, 6).unwrap(); // 3
    c.bind(&list[1], &wl_subcompositor::INTERFACE, 1).unwrap(); // 4
    c.bind(&list[2], &wl_shm::INTERFACE, 1).unwrap(); // 5
    c.bind(&list[3], &xdg_wm_base::INTERFACE, 6).unwrap(); // 6
    c.bind(&list[4], &wp_viewporter::INTERFACE, 1).unwrap(); // 7
    c.bind(&list[5], &zwp_linux_dmabuf_v1::INTERFACE, 3).unwrap(); // 8
    drain(c, t);
}

#[test]
fn surface_requests() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let s = c.create(3, wl_compositor::req::CREATE_SURFACE, &wl_surface::INTERFACE, |id| vec![Value::NewId(id)]).unwrap();
    assert_eq!(s, 9);
    let buf = c.new_object(&wl_buffer::INTERFACE, 1);
    assert_eq!(buf, 10);
    c.request(s, wl_surface::req::ATTACH, vec![Value::Object(buf), Value::Int(0), Value::Int(0)]).unwrap();
    c.request(s, wl_surface::req::DAMAGE_BUFFER, vec![Value::Int(0), Value::Int(0), Value::Int(i32::MAX), Value::Int(-5)]).unwrap();
    c.request(s, wl_surface::req::SET_BUFFER_TRANSFORM, vec![Value::Int(7)]).unwrap();
    c.request(s, wl_surface::req::COMMIT, vec![]).unwrap();
    // attach(null)
    c.request(s, wl_surface::req::ATTACH, vec![Value::Object(0), Value::Int(0), Value::Int(0)]).unwrap();
    let (b, fds) = drain(&mut c, &mut t);
    assert_eq!(fds, 0);
    let mut want = words(&hdr(3, 0, 12)); // wl_compositor.create_surface(new_id 9)
    want.extend(words(&[9]));
    want.extend(words(&hdr(9, 1, 20))); // wl_surface.attach(buffer 10, 0, 0)
    want.extend(words(&[10, 0, 0]));
    want.extend(words(&hdr(9, 9, 24))); // wl_surface.damage_buffer(0, 0, i32::MAX, -5)
    want.extend(words(&[0, 0, i32::MAX as u32, (-5i32) as u32]));
    want.extend(words(&hdr(9, 7, 12))); // set_buffer_transform(7)
    want.extend(words(&[7]));
    want.extend(words(&hdr(9, 6, 8))); // commit
    want.extend(words(&hdr(9, 1, 20))); // attach(null)
    want.extend(words(&[0, 0, 0]));
    assert_eq!(b, want);
}

#[test]
fn subsurface_and_viewport_requests() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let parent = c.create(3, wl_compositor::req::CREATE_SURFACE, &wl_surface::INTERFACE, |id| vec![Value::NewId(id)]).unwrap(); // 9
    let child = c.create(3, wl_compositor::req::CREATE_SURFACE, &wl_surface::INTERFACE, |id| vec![Value::NewId(id)]).unwrap(); // 10
    let sub = c.create(4, wl_subcompositor::req::GET_SUBSURFACE, &wl_subsurface::INTERFACE, |id| vec![Value::NewId(id), Value::Object(child), Value::Object(parent)]).unwrap(); // 11
    let vp = c.create(7, wp_viewporter::req::GET_VIEWPORT, &wp_viewport::INTERFACE, |id| vec![Value::NewId(id), Value::Object(child)]).unwrap(); // 12
    c.request(sub, wl_subsurface::req::SET_POSITION, vec![Value::Int(-25), Value::Int(40)]).unwrap();
    c.request(sub, wl_subsurface::req::PLACE_ABOVE, vec![Value::Object(parent)]).unwrap();
    c.request(vp, wp_viewport::req::SET_SOURCE, vec![Value::fixed(25.0), Value::fixed(25.5), Value::fixed(1080.0), Value::fixed(2195.0)]).unwrap();
    c.request(vp, wp_viewport::req::SET_DESTINATION, vec![Value::Int(432), Value::Int(878)]).unwrap();
    let (b, _) = drain(&mut c, &mut t);
    let mut want = words(&hdr(3, 0, 12));
    want.extend(words(&[9]));
    want.extend(words(&hdr(3, 0, 12)));
    want.extend(words(&[10]));
    // wl_subcompositor.get_subsurface(new_id 11, surface 10, parent 9)
    want.extend(words(&hdr(4, 1, 20)));
    want.extend(words(&[11, 10, 9]));
    // wp_viewporter.get_viewport(new_id 12, surface 10)
    want.extend(words(&hdr(7, 1, 16)));
    want.extend(words(&[12, 10]));
    // wl_subsurface.set_position(-25, 40): opcode 1
    want.extend(words(&hdr(11, 1, 16)));
    want.extend(words(&[(-25i32) as u32, 40]));
    // wl_subsurface.place_above(parent 9): opcode 2
    want.extend(words(&hdr(11, 2, 12)));
    want.extend(words(&[9]));
    // wp_viewport.set_source: 24.8 fixed: 25.0 = 6400, 25.5 = 6528, 1080.0 = 276480, 2195.0 = 561920
    want.extend(words(&hdr(12, 1, 24)));
    want.extend(words(&[6400, 6528, 276_480, 561_920]));
    want.extend(words(&hdr(12, 2, 16)));
    want.extend(words(&[432, 878]));
    assert_eq!(b, want);
}

#[test]
fn xdg_requests_with_strings() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let s = c.create(3, wl_compositor::req::CREATE_SURFACE, &wl_surface::INTERFACE, |id| vec![Value::NewId(id)]).unwrap(); // 9
    let x = c.create(6, xdg_wm_base::req::GET_XDG_SURFACE, &xdg_surface::INTERFACE, |id| vec![Value::NewId(id), Value::Object(s)]).unwrap(); // 10
    let top = c.create(x, xdg_surface::req::GET_TOPLEVEL, &xdg_toplevel::INTERFACE, |id| vec![Value::NewId(id)]).unwrap(); // 11
    c.request(top, xdg_toplevel::req::SET_TITLE, vec![Value::str("Settings")]).unwrap();
    c.request(top, xdg_toplevel::req::SET_APP_ID, vec![Value::str("android.com.android.settings")]).unwrap();
    c.request(x, xdg_surface::req::ACK_CONFIGURE, vec![Value::Uint(101)]).unwrap();
    c.request(x, xdg_surface::req::SET_WINDOW_GEOMETRY, vec![Value::Int(0), Value::Int(0), Value::Int(432), Value::Int(936)]).unwrap();
    let (b, _) = drain(&mut c, &mut t);
    let mut want = words(&hdr(3, 0, 12));
    want.extend(words(&[9]));
    want.extend(words(&hdr(6, 2, 16))); // xdg_wm_base.get_xdg_surface(new_id 10, surface 9)
    want.extend(words(&[10, 9]));
    want.extend(words(&hdr(10, 1, 12))); // xdg_surface.get_toplevel(new_id 11)
    want.extend(words(&[11]));
    // xdg_toplevel.set_title("Settings"): opcode 2; 8+4+ (9 bytes padded to 12) = 24
    want.extend(words(&hdr(11, 2, 24)));
    want.extend(words(&[9]));
    want.extend(b"Settings\0\0\0\0");
    // set_app_id (opcode 3): "android.com.android.settings" = 28 chars + NUL = 29 bytes, padded to 32: 8+4+32 = 44
    want.extend(words(&hdr(11, 3, 44)));
    want.extend(words(&[29]));
    want.extend(b"android.com.android.settings\0\0\0\0");
    // xdg_surface.ack_configure(101): opcode 4
    want.extend(words(&hdr(10, 4, 12)));
    want.extend(words(&[101]));
    // set_window_geometry(0,0,432,936): opcode 3
    want.extend(words(&hdr(10, 3, 24)));
    want.extend(words(&[0, 0, 432, 936]));
    assert_eq!(b, want);
}

#[test]
fn dmabuf_import_requests_carry_the_fd_with_the_add() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let params = c.create(8, zwp_linux_dmabuf_v1::req::CREATE_PARAMS, &zwp_linux_buffer_params_v1::INTERFACE, |id| vec![Value::NewId(id)]).unwrap(); // 9
    let fd = support::pipe_fd();
    c.request(params, zwp_linux_buffer_params_v1::req::ADD, vec![Value::Fd(fd), Value::Uint(0), Value::Uint(0), Value::Uint(4352), Value::Uint(0x0100_0000), Value::Uint(0x0000_0002)]).unwrap();
    let buf = c.create(params, zwp_linux_buffer_params_v1::req::CREATE_IMMED, &wl_buffer::INTERFACE, |id| vec![Value::NewId(id), Value::Int(1080), Value::Int(2340), Value::Uint(0x34324241), Value::Uint(0)]).unwrap(); // 10
    assert_eq!(buf, 10);
    c.request(params, zwp_linux_buffer_params_v1::req::DESTROY, vec![]).unwrap();
    let (b, fds) = drain(&mut c, &mut t);
    assert_eq!(fds, 1, "exactly one fd travels, with the add request");
    let mut want = words(&hdr(8, 1, 12)); // create_params(new_id 9)
    want.extend(words(&[9]));
    // add(fd, plane_idx 0, offset 0, stride 4352, modifier_hi, modifier_lo): the fd takes no space: 8 + 5*4 = 28
    want.extend(words(&hdr(9, 1, 32 - 4)));
    want.extend(words(&[0, 0, 4352, 0x0100_0000, 2]));
    // create_immed(new_id 10, 1080, 2340, 'AB24', 0): opcode 3
    want.extend(words(&hdr(9, 3, 28)));
    want.extend(words(&[10, 1080, 2340, 0x3432_4241, 0]));
    want.extend(words(&hdr(9, 0, 8))); // destroy
    assert_eq!(b, want);
}

#[test]
fn shm_pool_request_has_fd_and_size() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let pool = c.create(5, wl_shm::req::CREATE_POOL, &wl_shm_pool::INTERFACE, |id| vec![Value::NewId(id), Value::Fd(support::memfd(4, &[0; 4])), Value::Int(4)]).unwrap(); // 9
    let buf = c.create(pool, wl_shm_pool::req::CREATE_BUFFER, &wl_buffer::INTERFACE, |id| vec![Value::NewId(id), Value::Int(0), Value::Int(1), Value::Int(1), Value::Int(4), Value::Uint(0)]).unwrap();
    assert_eq!(buf, 10);
    let (b, fds) = drain(&mut c, &mut t);
    assert_eq!(fds, 1);
    let mut want = words(&hdr(5, 0, 16)); // create_pool(new_id 9, fd, size 4)
    want.extend(words(&[9, 4]));
    want.extend(words(&hdr(9, 0, 32))); // create_buffer(10, offset 0, 1, 1, stride 4, format 0)
    want.extend(words(&[10, 0, 1, 1, 4, 0]));
    assert_eq!(b, want);
}

#[test]
fn bad_requests_never_reach_the_wire() {
    let (mut c, mut t) = pair();
    bound(&mut c, &mut t);
    let s = c.create(3, wl_compositor::req::CREATE_SURFACE, &wl_surface::INTERFACE, |id| vec![Value::NewId(id)]).unwrap();
    // wrong arity, wrong kind, a null for a non-null object, a destroyed object, a version too new
    assert!(c.request(s, wl_surface::req::ATTACH, vec![Value::Int(1)]).is_err());
    assert!(c.request(s, wl_surface::req::COMMIT, vec![Value::Int(1)]).is_err());
    assert!(c.request(8, zwp_linux_dmabuf_v1::req::CREATE_PARAMS, vec![Value::NewId(0)]).is_err());
    c.request(s, wl_surface::req::DESTROY, vec![]).unwrap();
    assert!(c.request(s, wl_surface::req::COMMIT, vec![]).is_err(), "use after destroy");
    let (b, _) = drain(&mut c, &mut t);
    let mut want = words(&hdr(3, 0, 12));
    want.extend(words(&[s]));
    want.extend(words(&hdr(s, 0, 8)));
    assert_eq!(b, want, "only the valid requests were sent");
    // wl_callback has no requests at all
    let cb = c.sync().unwrap();
    assert!(c.request(cb, 0, vec![]).is_err());
}
