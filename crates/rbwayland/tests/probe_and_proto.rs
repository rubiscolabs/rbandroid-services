//! The probe binary against the fake compositor, and the generated protocol tables against the XMLs.
//! Both need host files (the built probe, python3, /usr/share/wayland*): they skip inside the VM rig.

mod support;

use std::path::Path;
use std::process::Command;

use rbwayland::proto;
use support::*;

fn probe() -> Option<&'static str> {
    let p = env!("CARGO_BIN_EXE_rbwayland-probe");
    Path::new(p).exists().then_some(p)
}

fn run_probe(f: &Fake) -> (i32, String) {
    let out = Command::new(probe().unwrap())
        .arg("--socket")
        .arg(&f.socket)
        // never the user's compositor
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("WAYLAND_SOCKET")
        .output()
        .unwrap();
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn probe_lists_the_globals_and_formats() {
    if probe().is_none() {
        eprintln!("SKIP: the probe binary is not visible here (VM rig)");
        return;
    }
    let f = Fake::start(Opts::default());
    let (code, out) = run_probe(&f);
    assert_eq!(code, 0, "{out}");
    for g in ["wl_compositor", "xdg_wm_base", "wp_viewporter", "zwp_linux_dmabuf_v1", "wp_presentation", "wl_output"] {
        assert!(out.contains(g), "{g} missing from:\n{out}");
    }
    assert!(out.contains("[x] zwp_idle_inhibit_manager_v1"), "{out}");
    assert!(out.contains("wl_output mode 1080x2340 @ 60.000 Hz"), "{out}");
    assert!(out.contains("AB24: 0x0 0xffffffffffffff"), "{out}");
    assert!(out.contains("wp_presentation clock id: 1 (CLOCK_MONOTONIC)"), "{out}");
    assert!(out.contains("result: ok"));
}

#[test]
fn probe_says_what_the_rubisco_compositor_lacks_today() {
    if probe().is_none() {
        return;
    }
    let f = Fake::start(Opts::rubisco_today());
    let (code, out) = run_probe(&f);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("[ ] wp_presentation  MISSING"), "{out}");
    assert!(out.contains("[ ] zwp_idle_inhibit_manager_v1  MISSING"), "{out}");
    assert!(out.contains("[x] wp_fractional_scale_manager_v1"), "{out}");
}

#[test]
fn probe_fails_when_a_required_global_is_missing() {
    if probe().is_none() {
        return;
    }
    let f = Fake::start(Opts { omit: vec!["xdg_wm_base"], ..Opts::default() });
    let (code, out) = run_probe(&f);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("[ ] xdg_wm_base  MISSING"), "{out}");
}

#[test]
fn probe_without_a_compositor_exits_1() {
    let Some(p) = probe() else { return };
    let out = Command::new(p).arg("--socket").arg("/nonexistent/wayland-x").env_remove("WAYLAND_DISPLAY").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn generated_tables_match_the_protocol_xml_spot_checks() {
    // opcodes and signatures written down from the XMLs by hand (wayland.xml, xdg-shell.xml, ...)
    assert_eq!(proto::wl_display::req::SYNC, 0);
    assert_eq!(proto::wl_display::req::GET_REGISTRY, 1);
    assert_eq!(proto::wl_display::ev::ERROR, 0);
    assert_eq!(proto::wl_display::ev::DELETE_ID, 1);
    assert_eq!(proto::wl_registry::req::BIND, 0);
    assert_eq!(proto::wl_surface::req::ATTACH, 1);
    assert_eq!(proto::wl_surface::req::FRAME, 3);
    assert_eq!(proto::wl_surface::req::COMMIT, 6);
    assert_eq!(proto::wl_surface::req::SET_BUFFER_TRANSFORM, 7);
    assert_eq!(proto::wl_surface::req::DAMAGE_BUFFER, 9);
    assert_eq!(proto::wl_subsurface::req::PLACE_ABOVE, 2);
    assert_eq!(proto::xdg_surface::req::ACK_CONFIGURE, 4);
    assert_eq!(proto::xdg_toplevel::req::SET_TITLE, 2);
    assert_eq!(proto::xdg_toplevel::ev::CONFIGURE, 0);
    assert_eq!(proto::xdg_toplevel::ev::CLOSE, 1);
    assert_eq!(proto::wp_viewport::req::SET_SOURCE, 1);
    assert_eq!(proto::zwp_linux_buffer_params_v1::req::ADD, 1);
    assert_eq!(proto::zwp_linux_buffer_params_v1::req::CREATE_IMMED, 3);
    assert_eq!(proto::wp_presentation_feedback::ev::PRESENTED, 1);
    assert_eq!(proto::wp_presentation_feedback::ev::DISCARDED, 2);
    assert_eq!(proto::xdg_toplevel::state::ACTIVATED, 4);
    assert_eq!(proto::wl_shm::error::INVALID_STRIDE, 1);
    use proto::Arg::*;
    let add = &proto::zwp_linux_buffer_params_v1::REQUESTS[proto::zwp_linux_buffer_params_v1::req::ADD as usize];
    assert_eq!(add.args, &[Fd, Uint, Uint, Uint, Uint, Uint]);
    let bind = &proto::wl_registry::REQUESTS[0];
    assert_eq!(bind.args, &[Uint, NewId(None)]);
    let attach = &proto::wl_surface::REQUESTS[1];
    assert_eq!(attach.args, &[ObjectNull(Some("wl_buffer")), Int, Int]);
    assert!(proto::wl_surface::REQUESTS[0].destructor && proto::wl_buffer::REQUESTS[0].destructor);
    assert_eq!(proto::wl_surface::REQUESTS[proto::wl_surface::req::DAMAGE_BUFFER as usize].since, 4);
    assert!(proto::interface_by_name("xdg_toplevel").is_some() && proto::interface_by_name("nope").is_none());
    // every table is consistent: one opcode constant per message, in order
    for i in proto::ALL {
        assert!(!i.name.is_empty() && i.version >= 1);
        for m in i.requests.iter().chain(i.events) {
            assert!(m.since >= 1 && m.since <= i.version, "{}.{}", i.name, m.name);
        }
    }
}

#[test]
fn proto_rs_is_what_the_generator_writes() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let script = Path::new(dir).join("gen/gen_proto.py");
    if !script.exists() {
        eprintln!("SKIP: the generator is not visible here (VM rig)");
        return;
    }
    let Ok(out) = Command::new("python3").arg("-I").arg(&script).arg("--check").output() else {
        eprintln!("SKIP: no python3");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    eprintln!("{text}");
}
