//! `rbwayland-probe`: connects to the compositor (`$WAYLAND_DISPLAY` under `$XDG_RUNTIME_DIR`, or `--socket PATH`)
//! and prints the globals it advertises, which of them rbwayland uses, and what degrades without the missing
//! ones. It opens no window and creates no surface.
//!
//! Exit status: 0 = everything rbwayland requires is there, 2 = a required global is missing, 1 = cannot connect.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use rbwayland::conn::{Connection, Error};
use rbwayland::proto;

/// (interface, role, what is lost without it)
const WANTED: &[(&str, bool, &str)] = &[
    ("wl_compositor", true, "windows (required)"),
    ("wl_subcompositor", true, "one subsurface per Android layer (required)"),
    ("wl_shm", true, "the 1x1 backdrop, solid layers, software buffers (required)"),
    ("xdg_wm_base", true, "toplevel windows (required)"),
    ("wp_viewporter", true, "layer crop and scaling, the stretched backdrop (required)"),
    ("zwp_linux_dmabuf_v1", false, "zero-copy GPU buffers: every buffer would go through wl_shm"),
    ("wp_fractional_scale_manager_v1", false, "scale 1.0 is assumed: Android pixels = window units (blurry or wrong size on a scaled output)"),
    ("wp_presentation", false, "real present timestamps; frame callbacks stand in (no refresh period)"),
    ("zwp_idle_inhibit_manager_v1", false, "keep-screen-on while a video plays is ignored (the screen may time out)"),
    ("wp_alpha_modifier_v1", false, "layer alpha below 1 is shown opaque"),
    ("wl_output", false, "output size and refresh for the Android display (nominal 60 Hz assumed)"),
    ("wp_linux_drm_syncobj_manager_v1", false, "explicit sync (not used yet: acquire fences are waited on before attach)"),
    ("wp_single_pixel_buffer_manager_v1", false, "(not used: solid layers use a 1x1 wl_shm buffer)"),
];

fn usage() -> ExitCode {
    eprintln!("usage: rbwayland-probe [--socket PATH]\n  connects to $WAYLAND_DISPLAY (relative to $XDG_RUNTIME_DIR) unless --socket is given");
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => match args.next() {
                Some(p) => socket = Some(p.into()),
                None => return usage(),
            },
            _ => return usage(),
        }
    }
    match run(socket) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("rbwayland-probe: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(socket: Option<PathBuf>) -> Result<u8, Error> {
    let mut c = match &socket {
        Some(p) => Connection::connect_path(p)?,
        None => Connection::connect_env()?,
    };
    c.init_registry()?;
    c.roundtrip(Duration::from_secs(5))?;
    let globals = c.globals.clone();
    println!("globals ({}):", globals.len());
    let mut sorted = globals.clone();
    sorted.sort_by(|a, b| a.interface.cmp(&b.interface));
    for g in &sorted {
        let tag = WANTED.iter().find(|w| w.0 == g.interface).map(|w| if w.1 { "required" } else { "used" }).unwrap_or("-");
        println!("  {:>3}  {:<40} v{:<3} {}", g.name, g.interface, g.version, tag);
    }
    let have: BTreeSet<&str> = globals.iter().map(|g| g.interface.as_str()).collect();
    let mut missing_required = false;
    println!("\nwhat rbwayland uses:");
    for (name, required, loss) in WANTED {
        let ok = have.contains(name);
        println!("  [{}] {name}{}", if ok { "x" } else { " " }, if ok { String::new() } else { format!("  MISSING: {loss}") });
        if !ok && *required {
            missing_required = true;
        }
    }
    // details of the ones with state: shm formats, dmabuf modifiers, presentation clock, output mode
    let mut shm = vec![];
    let mut dmabuf: Vec<(u32, u64)> = vec![];
    let mut clk = None;
    let mut outs = vec![];
    if let Some(g) = c.find_global("wl_shm").cloned() {
        c.bind(&g, &proto::wl_shm::INTERFACE, 1)?;
    }
    if let Some(g) = c.find_global("zwp_linux_dmabuf_v1").cloned() {
        c.bind(&g, &proto::zwp_linux_dmabuf_v1::INTERFACE, 3)?;
    }
    if let Some(g) = c.find_global("wp_presentation").cloned() {
        c.bind(&g, &proto::wp_presentation::INTERFACE, 1)?;
    }
    for g in c.globals.clone().iter().filter(|g| g.interface == "wl_output") {
        c.bind(g, &proto::wl_output::INTERFACE, 4)?;
    }
    c.roundtrip(Duration::from_secs(5))?;
    while let Some(ev) = c.next_event() {
        match (ev.iface.name, ev.name()) {
            ("wl_shm", "format") => shm.push(ev.u32(0)),
            ("zwp_linux_dmabuf_v1", "modifier") => dmabuf.push((ev.u32(0), ((ev.u32(1) as u64) << 32) | ev.u32(2) as u64)),
            ("wp_presentation", "clock_id") => clk = Some(ev.u32(0)),
            ("wl_output", "mode") => outs.push(format!("mode {}x{} @ {:.3} Hz (flags {:#x})", ev.i32(1), ev.i32(2), ev.i32(3) as f64 / 1000.0, ev.u32(0))),
            ("wl_output", "name") => outs.push(format!("name {}", ev.str(0))),
            ("wl_output", "scale") => outs.push(format!("scale {}", ev.i32(0))),
            _ => {}
        }
    }
    if !shm.is_empty() {
        println!("\nwl_shm formats: {}", shm.iter().map(|f| fourcc(*f)).collect::<Vec<_>>().join(" "));
    }
    if !dmabuf.is_empty() {
        println!("linux-dmabuf (format, modifier) pairs: {}", dmabuf.len());
        let mut by: std::collections::BTreeMap<u32, Vec<u64>> = Default::default();
        for (f, m) in &dmabuf {
            by.entry(*f).or_default().push(*m);
        }
        for (f, ms) in by {
            println!("  {}: {}", fourcc(f), ms.iter().map(|m| format!("{m:#x}")).collect::<Vec<_>>().join(" "));
        }
    }
    if let Some(k) = clk {
        println!("wp_presentation clock id: {k}{}", if k == 1 { " (CLOCK_MONOTONIC)" } else { "" });
    }
    for o in outs {
        println!("wl_output {o}");
    }
    if missing_required {
        println!("\nresult: a required global is missing: rbwayland cannot run on this compositor");
        Ok(2)
    } else {
        println!("\nresult: ok");
        Ok(0)
    }
}

fn fourcc(f: u32) -> String {
    let b = f.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic()) {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("{f:#x}")
    }
}
