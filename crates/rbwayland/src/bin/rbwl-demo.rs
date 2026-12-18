//! `rbwl-demo`: a stand-in for an Android app, to look at and test the window chrome (title bar, borders, resizing, stretching) on a PRIVATE
//! compositor without booting Android. It is a real rbwayland client (the same presenter as rbserver's): one task window whose content is a
//! CPU picture; every size the window gets is answered, after `--lag MS`, by a buffer of exactly that size, as an app that lays out again.
//!
//!   rbwl-demo --socket PATH [--title T] [--size WxH] [--lag MS] [--scale120 N] [--decoration auto|client|server|none] [--live] [--pip WxH] [--capture]
//!
//! `--capture` plays a first-person game: the first press on the content asks for the pointer capture (as `View.requestPointerCapture()` does, through
//! `Handle::set_pointer_capture`), Esc gives it back (a game's pause menu); the relative motion it gets is printed as `rel DX DY (sum SX SY)`.
//!
//! Prints `size WxH ...`, `input ...`, `close` lines. `--live` makes the "app" follow every size at once (a window that handles configuration
//! changes), else only the sizes that settle (not `resizing`) are answered, like an app that is relaunched by a size change.

use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbsf::gbuf::{Fence, GraphicBuffer, NativeHandle, RubiscoGralloc};
use rbsf::host::*;
use rbsf::wire::{FloatRect, Rect, Region};
use rbwayland::decor::{Pixmap, Rgba};
use rbwayland::{Config, DecorationPref, Deps, InputEvent, InputSink, SfSink, WindowCloseSink, WindowInfo, WindowRegistry, WindowSize, WindowSizeSink};

struct Sf;
impl SfSink for Sf {
    fn vsync(&self, _: i64, _: i64, _: i64) {}
    fn frame_presented(&self, _: u64, _: i64, _: Fence) {}
    fn buffer_released(&self, _: i32, _: u64, _: Fence) -> bool {
        true
    }
    fn buffer_import_failed(&self, l: i32, b: u64) {
        eprintln!("rbwl-demo: import of buffer {b:#x} of layer {l} failed");
    }
}

struct Sizes(Mutex<Sender<WindowSize>>);
impl WindowSizeSink for Sizes {
    fn window_size(&self, _: i32, s: WindowSize) {
        let _ = self.0.lock().unwrap().send(s);
    }
}
/// The handle of the dispatch thread, for the stand-in "system" that ends picture-in-picture (expand, close).
static HANDLE: std::sync::OnceLock<Arc<rbwayland::Handle>> = std::sync::OnceLock::new();

struct Closes(Arc<WindowRegistry>);
impl Closes {
    fn end_pip(&self, task: i32) {
        if self.0.set_pip(task, None) {
            if let Some(h) = HANDLE.get() {
                h.window_changed(task);
            }
        }
    }
}
impl WindowCloseSink for Closes {
    fn window_close(&self, task: i32) {
        println!("close task {task}");
    }
    fn pip_expand(&self, task: i32) {
        println!("pip expand task {task}");
        self.end_pip(task);
    }
    fn pip_close(&self, task: i32) {
        println!("pip close task {task}");
        self.end_pip(task);
    }
    fn pip_action(&self, task: i32, index: u32) {
        println!("pip action {index} task {task}");
    }
}
struct Input {
    /// `--capture`: play a game that captures the pointer on the first click
    game: bool,
    captured: std::sync::atomic::AtomicBool,
    sum: Mutex<(f32, f32)>,
}
impl InputSink for Input {
    fn input(&self, task: i32, _t: u32, e: InputEvent) {
        use std::sync::atomic::Ordering::SeqCst;
        match e {
            InputEvent::PointerMotion { .. } | InputEvent::TouchMotion { .. } => {}
            InputEvent::RelativeMotion { dx, dy } => {
                let mut s = self.sum.lock().unwrap();
                *s = (s.0 + dx, s.1 + dy);
                println!("rel {dx} {dy} (sum {} {})", s.0, s.1);
            }
            e => {
                println!("input task {task} {e:?}");
                if !self.game {
                    return;
                }
                let h = HANDLE.get();
                match e {
                    InputEvent::PointerButton { pressed: true, .. } if !self.captured.swap(true, SeqCst) => {
                        println!("game: requestPointerCapture");
                        if let Some(h) = h {
                            h.set_pointer_capture(task, true);
                        }
                    }
                    InputEvent::Key { scancode: 1, pressed: true } if self.captured.swap(false, SeqCst) => {
                        println!("game: releasePointerCapture");
                        if let Some(h) = h {
                            h.set_pointer_capture(task, false);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn memfd_of(bytes: &[u8]) -> OwnedFd {
    // SAFETY: memfd_create + write on our own descriptor.
    unsafe {
        let fd = libc::memfd_create(c"rbwl-demo".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        assert_eq!(libc::write(fd, bytes.as_ptr().cast(), bytes.len()), bytes.len() as isize);
        OwnedFd::from_raw_fd(fd)
    }
}

/// The picture of a w x h window: a gradient, a grid every 40 px and the size in the middle.
fn picture(w: i32, h: i32, tag: &str) -> Vec<u8> {
    let mut pm = Pixmap::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let c = Rgba(0.2 + 0.5 * u, 0.45 + 0.3 * v, 0.85 - 0.5 * u, 1.0);
            pm.blend(x, y, c, 1.0);
        }
    }
    for x in (0..w).step_by(40) {
        pm.fill_rect(x, 0, x + 1, h, Rgba(1.0, 1.0, 1.0, 0.35));
    }
    for y in (0..h).step_by(40) {
        pm.fill_rect(0, y, w, y + 1, Rgba(1.0, 1.0, 1.0, 0.35));
    }
    // a frame around the content so that its edges are visible, and a marker in each corner
    pm.rect_outline(0.0, 0.0, w as f32, h as f32, 3.0, Rgba(1.0, 0.85, 0.1, 1.0));
    for (cx, cy) in [(14.0, 14.0), (w as f32 - 14.0, 14.0), (14.0, h as f32 - 14.0), (w as f32 - 14.0, h as f32 - 14.0)] {
        pm.fill_circle(cx, cy, 8.0, Rgba(1.0, 0.2, 0.2, 1.0));
    }
    let text = format!("{w} x {h} {tag}");
    let run = rbwayland::font::layout(&text, 28.0, w as f32 - 20.0);
    let x = (w as f32 - run.width) / 2.0;
    rbwayland::font::draw(&run, 28.0, x, h as f32 / 2.0, &mut |px, py, cov| pm.blend(px, py, Rgba(1.0, 1.0, 1.0, 1.0), cov));
    // the buffer is opaque XRGB8888
    pm.data.iter().flat_map(|p| (p | 0xff00_0000).to_le_bytes()).collect()
}

fn gbuf(id: u64, w: i32, h: i32, tag: &str) -> Arc<GraphicBuffer> {
    let bytes = picture(w, h, tag);
    let (stride, size) = (w as u32 * 4, bytes.len() as u32);
    let fd = memfd_of(&bytes);
    let xr24 = u32::from_le_bytes(*b"XR24");
    Arc::new(GraphicBuffer {
        width: w,
        height: h,
        stride: w,
        format: 2,
        layer_count: 1,
        usage: 0x933,
        id,
        generation: 0,
        handle: Some(NativeHandle { fds: vec![Arc::new(fd)], ints: RubiscoGralloc::make_ints(xr24, &[(stride, 0, size)], 0, w, 2, 0x933, false, id) }),
    })
}

fn snap(id: i32, task: i32, name: &str) -> LayerSnapshot {
    LayerSnapshot {
        layer_id: id,
        name: name.into(),
        parent: None,
        kind: LayerKind::Container,
        owner_pid: 1,
        owner_uid: 10000,
        task_id: task,
        window_type: -1,
        layer_stack: 0,
        visible: false,
        alpha: 1.0,
        transform: Transform2D::IDENTITY,
        bounds: None,
        clip: None,
        crop: FloatRect::INVALID,
        buffer: None,
        buffer_crop: Rect::EMPTY,
        buffer_transform: 0,
        transform_to_display_inverse: false,
        destination_frame: Rect::INVALID,
        dataspace: 0,
        opaque: false,
        secure: false,
        skip_screenshot: false,
        protected: false,
        color: None,
        background_color: [0.0; 4],
        corner_radius: 0.0,
        shadow_radius: 0.0,
        background_blur_radius: 0,
        transparent_region: Region::default(),
        window_name: None,
        trusted_overlay: 0,
        z_index: usize::MAX,
        mirror_of: None,
    }
}

fn main() {
    let (mut socket, mut title, mut size, mut lag, mut scale, mut live) = (None::<PathBuf>, "Demo App".to_string(), (420, 760), 250u64, None::<u32>, false);
    let mut pip: Option<(i32, i32)> = None;
    let mut game = false;
    let mut deco = DecorationPref::from_env();
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--socket" => socket = a.next().map(PathBuf::from),
            "--title" => title = a.next().unwrap_or_default(),
            "--size" => {
                let v: Vec<i32> = a.next().unwrap_or_default().split('x').filter_map(|n| n.parse().ok()).collect();
                if v.len() == 2 {
                    size = (v[0], v[1]);
                }
            }
            "--lag" => lag = a.next().and_then(|v| v.parse().ok()).unwrap_or(lag),
            "--scale120" => scale = a.next().and_then(|v| v.parse().ok()),
            "--decoration" => deco = DecorationPref::parse(&a.next().unwrap_or_default()).unwrap_or(deco),
            "--live" => live = true,
            "--capture" => game = true,
            "--pip" => {
                let v: Vec<i32> = a.next().unwrap_or_default().split('x').filter_map(|n| n.parse().ok()).collect();
                if v.len() == 2 {
                    pip = Some((v[0], v[1]));
                }
            }
            _ => {
                eprintln!("usage: rbwl-demo --socket PATH [--title T] [--size WxH] [--lag MS] [--scale120 N] [--decoration MODE] [--live]");
                std::process::exit(2);
            }
        }
    }
    let mut cfg = Config::default();
    if let Some(p) = &socket {
        cfg = cfg.with_socket(p.clone());
    }
    cfg.decoration = deco;
    cfg.default_window_size = size;
    cfg.scale_override = scale;
    let windows = WindowRegistry::new();
    let (tx, rx) = channel();
    let (host, link) = rbwayland::channel().expect("channel");
    let deps = Deps { sf: Arc::new(Sf), windows: windows.clone(), sizes: Arc::new(Sizes(Mutex::new(tx))), closes: Arc::new(Closes(windows.clone())), outputs: Arc::new(rbwayland::NullSinks), input: Some(Arc::new(Input { game, captured: Default::default(), sum: Mutex::new((0.0, 0.0)) })), data: None };
    let handle = Arc::new(link.spawn(cfg, deps).expect("spawn"));
    let task = 7;
    let mut first = WindowInfo::new("com.demo", &title);
    if let Some(p) = std::env::var("RB_APP_ID_PREFIX").ok().filter(|p| !p.is_empty()) {
        // the names rbcomposite keys on (`waydroid.<package>`, `.pip`), as rbserver's RB_APP_ID_PREFIX gives them
        first.app_id = Some(format!("{p}com.demo"));
    }
    windows.set(task, first);
    if let Some((pw, ph)) = pip {
        // the task is the picture-in-picture window from the start: a layer-shell overlay (or a floating toplevel) of that size, with two actions
        let act = |i: u32, l: &str| rbwayland::PipControl { index: i, label: l.into(), description: l.into(), enabled: true, show_icon: true, icon: None };
        windows.set_pip(task, Some(Arc::new(rbwayland::PipInfo { size_px: (pw, ph), aspect_milli: pw * 1000 / ph, title: Some("PiP demo".into()), subtitle: None, actions: vec![act(0, "Pause"), act(1, "Next")], custom_close: false, stashed: false })));
        size = (pw, ph);
    }
    let mut host = host;
    let mut frame = 1u64;
    let mut commit_id = 1u64;
    let mut show = |host: &mut rbwayland::WaylandHost, w: i32, h: i32, tag: &str| {
        let gb = gbuf(0x1000 + frame, w, h, tag);
        host.apply(HostEffect::ImportBuffer(ImportBuffer { layer_id: 2, buffer_id: gb.id, frame_number: frame, buffer: gb.clone(), acquire_fence: Fence::NO_FENCE }));
        let mut c = snap(1, task, &format!("Task={task}"));
        c.transform = Transform2D::IDENTITY;
        let mut l = snap(2, task, "Window#2");
        l.parent = Some(1);
        l.kind = LayerKind::BufferState;
        l.visible = true;
        l.opaque = true;
        l.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 });
        l.buffer = Some(BufferRef { buffer_id: gb.id, frame_number: frame, width: w, height: h, stride: w, format: 2, usage: gb.usage, gralloc: GrallocRef(gb.clone()) });
        let latched = vec![(2, gb.id, frame)];
        host.apply(HostEffect::Commit(Commit { commit_id, vsync_id: commit_id as i64, expected_present_time: 0, timestamp: 0, displays: vec![], changed: vec![c, l], z_order: Some(vec![(0, vec![2])]), removed: vec![], latched }));
        commit_id += 1;
        frame += 1;
    };
    let _ = HANDLE.set(handle.clone());
    host.apply(HostEffect::SetVsyncEnabled(true));
    show(&mut host, size.0, size.1, "initial");
    let mut last: Option<(i32, i32)> = None;
    loop {
        let Ok(mut s) = rx.recv_timeout(Duration::from_secs(3600)) else { break };
        println!("size {}x{} px scale {} maximized {} fullscreen {} resizing {} activated {}", s.width_px, s.height_px, s.scale120, s.states.maximized, s.states.fullscreen, s.states.resizing, s.states.activated);
        // an app that lays out for the newest size only: older ones are dropped while it "thinks"
        loop {
            match rx.recv_timeout(Duration::from_millis(lag)) {
                Ok(n) => {
                    println!("size {}x{} px scale {} maximized {} fullscreen {} resizing {} activated {}", n.width_px, n.height_px, n.scale120, n.states.maximized, n.states.fullscreen, n.states.resizing, n.states.activated);
                    s = n
                }
                Err(_) => break,
            }
        }
        if s.states.resizing && !live {
            continue;
        }
        if last != Some((s.width_px, s.height_px)) {
            last = Some((s.width_px, s.height_px));
            show(&mut host, s.width_px, s.height_px, if s.states.maximized { "(maximized)" } else { "" });
            println!("drew {}x{}", s.width_px, s.height_px);
        }
    }
    handle.shutdown();
}
