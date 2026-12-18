//! `rbwl-conformance`: what a REAL compositor (the Rubisco one, `rbcomposite`, headless on the host or on the phone) does with rbwayland's windows,
//! measured from the client's side with the real presenter and real dmabufs (the system dma-heap), not a fake. Prints `PASS|FAIL|INFO scenario: ...`
//! lines; exit status 1 if anything FAILed.
//!
//!   rbwl-conformance --socket PATH [--log COMPOSITOR_LOG] [--prefix waydroid.] [--size WxH] [--frames N] [--hold SECS] SCENARIO...
//!
//! scenarios:
//!   globals   every protocol the Android windows use is offered, at the versions needed (dmabuf v4 feedback among them)
//!   pace      a 3-buffer app at the compositor's rate: frame callbacks (vsync), wp_presentation feedback (presented, period), release latency of the
//!             displaced buffers, import failures; real linear dmabufs from the dma-heap (or `--shm`)
//!   pip       a task becomes picture-in-picture: its window is the picture's size, not the work area; never maximized; no focus taken (needs --log)
//!   alpha     a blue layer with a red layer at alpha 0.5 over it (wp_alpha_modifier): the window stays up `--hold` seconds for a picture (rbdev shot)
//!   idle      holds a keep-screen-on inhibitor for `--hold` seconds (an outside check watches the screen)
//!   solid     a task background colour layer under an opaque app layer (the zero-copy occlusion rule): stays up `--hold` seconds (log: "shown from one buffer")
//!   dialog    a dialog-themed activity (a small opaque box over the transparent backdrop, 18 % of the window): it must stay an ordinary window: full size, focused, never "picture-in-picture" (needs --log)
//!   yuv0|yuv1|yuv2  one full-window picture of 8 colour bars (white yellow cyan green magenta red blue black): NV12 BT.601 / NV12 BT.709 / YV12 BT.601 (converted by the presenter); stays up `--hold` s for a shot (tells a chroma swap from a matrix/range error)
//!   (old text) three stacked layers of 8 colour bars (white yellow cyan green magenta red blue black): NV12 BT.601 limited, NV12 BT.709 limited, YV12 BT.601 limited (the
//!             presenter converts it to NV12): the window stays up `--hold` seconds for a picture (rbdev shot): tells a chroma swap from a matrix/range error
//!   state     prints what the compositor configured (size, maximized, fullscreen, activated) for a normal window

use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rbsf::gbuf::{Fence, GraphicBuffer, NativeHandle, RubiscoGralloc};
use rbsf::host::*;
use rbsf::wire::{FloatRect, Rect, Region};
use rbwayland::conn::Connection;
use rbwayland::{Config, Deps, Handle, OutputInfo, OutputSink, PipControl, PipInfo, SfSink, WindowCloseSink, WindowInfo, WindowRegistry, WindowSize, WindowSizeSink};

fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain clock_gettime on our own struct.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

#[derive(Default)]
struct Rec {
    commits: Mutex<HashMap<u64, i64>>,
    presented: Mutex<Vec<(u64, i64, i64)>>, // (commit, reported time, our time of the report)
    released: Mutex<Vec<(u64, i64)>>,       // (buffer id, our time)
    imports_failed: Mutex<Vec<u64>>,
    vsyncs: Mutex<Vec<(i64, i64)>>, // (our time, period)
    vsync_cv: Condvar,
    vsync_n: AtomicI64,
    sizes: Mutex<Vec<(i32, WindowSize)>>,
    outputs: Mutex<Vec<OutputInfo>>,
    closes: Mutex<Vec<i32>>,
}

impl SfSink for Rec {
    fn vsync(&self, _now: i64, _ts: i64, period: i64) {
        self.vsyncs.lock().unwrap().push((now_ns(), period));
        self.vsync_n.fetch_add(1, Ordering::SeqCst);
        self.vsync_cv.notify_all();
    }
    fn frame_presented(&self, commit: u64, t: i64, _: Fence) {
        self.presented.lock().unwrap().push((commit, t, now_ns()));
    }
    fn buffer_released(&self, _layer: i32, buffer: u64, _: Fence) -> bool {
        self.released.lock().unwrap().push((buffer, now_ns()));
        true
    }
    fn buffer_import_failed(&self, _l: i32, b: u64) {
        self.imports_failed.lock().unwrap().push(b);
    }
}
impl WindowSizeSink for Rec {
    fn window_size(&self, task: i32, s: WindowSize) {
        self.sizes.lock().unwrap().push((task, s));
    }
}
impl WindowCloseSink for Rec {
    fn window_close(&self, task: i32) {
        self.closes.lock().unwrap().push(task);
    }
}
impl OutputSink for Rec {
    fn output_changed(&self, o: &OutputInfo) {
        self.outputs.lock().unwrap().push(o.clone());
    }
}

impl Rec {
    /// Waits for `n` more vsyncs than there were; false on timeout.
    fn wait_vsync(&self, after: i64, timeout: Duration) -> bool {
        let g = self.vsyncs.lock().unwrap();
        let (_g, r) = self.vsync_cv.wait_timeout_while(g, timeout, |_| self.vsync_n.load(Ordering::SeqCst) <= after).unwrap();
        !r.timed_out()
    }
}

// ---- real dmabufs -----------------------------------------------------------------------------------------------------------------

struct Pixels {
    fd: OwnedFd,
    ptr: *mut u8,
    len: usize,
    stride: usize,
}
unsafe impl Send for Pixels {}

fn dma_heap_alloc(len: usize) -> Option<OwnedFd> {
    #[repr(C)]
    struct Alloc {
        len: u64,
        fd: u32,
        fd_flags: u32,
        heap_flags: u64,
    }
    // SAFETY: open + the DMA_HEAP_IOCTL_ALLOC ioctl on a descriptor we own.
    unsafe {
        let heap = libc::open(c"/dev/dma_heap/system".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        if heap < 0 {
            return None;
        }
        let mut a = Alloc { len: len as u64, fd: 0, fd_flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32, heap_flags: 0 };
        let r = libc::ioctl(heap, 0xC018_4800u64 as _, &mut a as *mut Alloc);
        libc::close(heap);
        if r < 0 {
            return None;
        }
        Some(OwnedFd::from_raw_fd(a.fd as i32))
    }
}

fn memfd(len: usize) -> OwnedFd {
    // SAFETY: memfd_create + ftruncate on our own descriptor.
    unsafe {
        let fd = libc::memfd_create(c"rbwl-conformance".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0);
        assert_eq!(libc::ftruncate(fd, len as i64), 0);
        OwnedFd::from_raw_fd(fd)
    }
}

/// A w x h XRGB8888/ARGB8888 buffer: a dma-heap dmabuf (LINEAR, stride a multiple of 256 so any GPU takes it) or a memfd (`shm`).
fn pixels(w: i32, h: i32, shm: bool) -> Pixels {
    let stride = (w as usize * 4 + 255) & !255;
    let len = (stride * h as usize + 4095) & !4095;
    let heap = if shm { None } else { dma_heap_alloc(len) };
    let dmabuf = heap.is_some();
    let fd = heap.unwrap_or_else(|| memfd(len));
    use std::os::fd::AsRawFd;
    // SAFETY: mapping the descriptor we just made, `len` bytes.
    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
    assert!(ptr != libc::MAP_FAILED, "mmap");
    let _ = dmabuf;
    Pixels { fd, ptr: ptr as *mut u8, len, stride }
}

impl Pixels {
    fn is_memfd(&self) -> bool {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).map(|p| p.to_string_lossy().contains("memfd")).unwrap_or(false)
    }
    /// Fills with one colour (premultiplied ARGB bytes B G R A).
    fn fill(&self, b: u8, g: u8, r: u8, a: u8) {
        for y in 0..(self.len / self.stride) {
            for x in 0..self.stride / 4 {
                // SAFETY: inside the mapping.
                unsafe {
                    let p = self.ptr.add(y * self.stride + x * 4);
                    *p = b;
                    *p.add(1) = g;
                    *p.add(2) = r;
                    *p.add(3) = a;
                }
            }
        }
    }
}

fn gbuf(id: u64, w: i32, h: i32, fourcc: [u8; 4], px: Pixels) -> Arc<GraphicBuffer> {
    let size = px.len as u32;
    let stride = px.stride as u32;
    let ints = RubiscoGralloc::make_ints(u32::from_le_bytes(fourcc), &[(stride, 0, size)], 0, (stride / 4) as i32, 1, 0x933, false, id);
    let fd = px.fd;
    // the mapping stays (the test process is short lived)
    Arc::new(GraphicBuffer { width: w, height: h, stride: (stride / 4) as i32, format: 1, layer_count: 1, usage: 0x933, id, generation: 0, handle: Some(NativeHandle { fds: vec![Arc::new(fd)], ints }) })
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

fn layer(id: i32, parent: i32, task: i32, gb: &Arc<GraphicBuffer>, frame: u64, w: i32, h: i32, opaque: bool, alpha: f32) -> LayerSnapshot {
    let mut l = snap(id, task, &format!("Window#{id}"));
    l.parent = Some(parent);
    l.kind = LayerKind::BufferState;
    l.visible = true;
    l.opaque = opaque;
    l.alpha = alpha;
    l.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 });
    l.buffer = Some(BufferRef { buffer_id: gb.id, frame_number: frame, width: w, height: h, stride: gb.stride, format: gb.format, usage: gb.usage, gralloc: GrallocRef(gb.clone()) });
    l
}

fn import(layer: i32, gb: &Arc<GraphicBuffer>, frame: u64) -> HostEffect {
    HostEffect::ImportBuffer(ImportBuffer { layer_id: layer, buffer_id: gb.id, frame_number: frame, buffer: gb.clone(), acquire_fence: Fence::NO_FENCE })
}

// ---- the run ----------------------------------------------------------------------------------------------------------------------

struct Run {
    rec: Arc<Rec>,
    windows: Arc<WindowRegistry>,
    host: rbwayland::WaylandHost,
    handle: Arc<Handle>,
    next_commit: u64,
    shm: bool,
    size: (i32, i32),
    prefix: String,
    log: Option<PathBuf>,
}

static FAILED: AtomicBool = AtomicBool::new(false);
fn pass(s: &str, m: String) {
    println!("PASS {s}: {m}");
}
fn fail(s: &str, m: String) {
    FAILED.store(true, Ordering::SeqCst);
    println!("FAIL {s}: {m}");
}
fn info(s: &str, m: String) {
    println!("INFO {s}: {m}");
}
fn check(s: &str, ok: bool, what: &str, detail: String) {
    if ok {
        pass(s, format!("{what} ({detail})"));
    } else {
        fail(s, format!("{what} ({detail})"));
    }
}

impl Run {
    fn commit(&mut self, changed: Vec<LayerSnapshot>, z: Vec<i32>) -> u64 {
        let id = self.next_commit;
        self.next_commit += 1;
        let latched: Vec<(i32, u64, u64)> = changed.iter().filter_map(|s| s.buffer.as_ref().map(|b| (s.layer_id, b.buffer_id, b.frame_number))).collect();
        self.rec.commits.lock().unwrap().insert(id, now_ns());
        self.host.apply(HostEffect::Commit(Commit { commit_id: id, vsync_id: id as i64, expected_present_time: 0, timestamp: 0, displays: vec![], changed, z_order: Some(vec![(0, z)]), removed: vec![], latched }));
        id
    }
    fn buf(&self, id: u64, w: i32, h: i32, rgb: (u8, u8, u8), alpha: u8) -> Arc<GraphicBuffer> {
        let px = pixels(w, h, self.shm);
        if !self.shm && px.is_memfd() {
            info("buffers", "no /dev/dma_heap/system: memfd (wl_shm) buffers".into());
        }
        // premultiplied
        let m = |c: u8| ((c as u32 * alpha as u32) / 255) as u8;
        px.fill(m(rgb.2), m(rgb.1), m(rgb.0), alpha);
        gbuf(id, w, h, if alpha == 255 { *b"XR24" } else { *b"AR24" }, px)
    }
    fn open_task(&mut self, task: i32, pkg: &str) {
        let mut info = WindowInfo::new(pkg, "Conformance");
        info.app_id = Some(format!("{}{}", self.prefix, pkg));
        self.windows.set(task, info);
    }
    fn wait_size(&self, task: i32, secs: u64) -> Option<WindowSize> {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Some((_, s)) = self.rec.sizes.lock().unwrap().iter().rev().find(|(t, _)| *t == task) {
                return Some(s.clone());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
    fn log_text(&self) -> String {
        self.log.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
    }
}

fn pct(v: &mut Vec<f64>, p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn scenario_globals(socket: &PathBuf) {
    let s = "globals";
    let mut c = match Connection::connect_path(socket) {
        Ok(c) => c,
        Err(e) => return fail(s, format!("cannot connect: {e}")),
    };
    c.init_registry().unwrap();
    c.roundtrip(Duration::from_secs(5)).unwrap();
    let want: &[(&str, u32)] = &[
        ("wl_compositor", 6),
        ("wl_subcompositor", 1),
        ("wl_shm", 1),
        ("xdg_wm_base", 6),
        ("wp_viewporter", 1),
        ("wp_fractional_scale_manager_v1", 1),
        ("zwp_linux_dmabuf_v1", 4),
        ("wp_presentation", 1),
        ("zwp_idle_inhibit_manager_v1", 1),
        ("wp_alpha_modifier_v1", 1),
        ("wp_single_pixel_buffer_manager_v1", 1),
        ("zwp_pointer_constraints_v1", 1),
        ("zwp_relative_pointer_manager_v1", 1),
        ("wp_cursor_shape_manager_v1", 1),
        ("xdg_toplevel_icon_manager_v1", 1),
        ("ext_data_control_manager_v1", 1),
        ("zwlr_data_control_manager_v1", 1),
        ("zwp_primary_selection_device_manager_v1", 1),
        ("zwp_text_input_manager_v3", 1),
        ("zxdg_decoration_manager_v1", 1),
        ("wl_seat", 7),
        ("wl_data_device_manager", 3),
        ("wl_output", 4),
    ];
    for (name, v) in want {
        match c.find_global(name) {
            Some(g) => check(s, g.version >= *v, &format!("{name}"), format!("v{} >= v{v}", g.version)),
            None => fail(s, format!("{name} is not offered")),
        }
    }
    // not offered on purpose: the picture-in-picture window is a toplevel the shell shows (docs/core/rbshell.md 5.9)
    check(s, c.find_global("zwlr_layer_shell_v1").is_none(), "no layer shell (pip is a toplevel with the .pip app id)", String::new());
}

fn scenario_pace(r: &mut Run, frames: usize) {
    let s = "pace";
    r.open_task(7, "com.rbconf.pace");
    let (w, h) = r.size;
    let bufs: Vec<Arc<GraphicBuffer>> = (0..3).map(|i| r.buf(0x100 + i, w, h, (40 + i as u8 * 70, 90, 200 - i as u8 * 60), 255)).collect();
    for (i, b) in bufs.iter().enumerate() {
        r.host.apply(import(2, b, 1 + i as u64));
    }
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    let mut c = snap(1, 7, "Task=7");
    c.visible = false;
    let mut frame = 1u64;
    // like BBQ: the first commit makes the window, then one commit per vsync
    r.commit(vec![c.clone(), layer(2, 1, 7, &bufs[0], frame, w, h, true, 1.0)], vec![2]);
    match r.wait_size(7, 15) {
        Some(sz) => info(s, format!("window configured {}x{} px, scale120 {}, maximized {}, fullscreen {}, activated {}", sz.width_px, sz.height_px, sz.scale120, sz.states.maximized, sz.states.fullscreen, sz.states.activated)),
        None => return fail(s, "the compositor never configured the toplevel (no map in 15 s)".into()),
    }
    let start_v = r.rec.vsync_n.load(Ordering::SeqCst);
    let mut ids = Vec::new();
    let mut displaced: Vec<(u64, u64)> = Vec::new(); // (commit id that displaced, buffer id displaced)
    let mut missed = 0;
    for i in 0..frames {
        let seen = r.rec.vsync_n.load(Ordering::SeqCst);
        if !r.rec.wait_vsync(seen, Duration::from_secs(1)) {
            missed += 1;
        }
        frame += 1;
        let cur = (i + 1) % 3;
        let prev = i % 3;
        // rbsf sends an ImportBuffer with every latch of a buffer (the presenter's "released" memory is reset by it)
        r.host.apply(import(2, &bufs[cur], frame));
        let id = r.commit(vec![layer(2, 1, 7, &bufs[cur], frame, w, h, true, 1.0)], vec![2]);
        displaced.push((id, bufs[prev].id));
        ids.push(id);
    }
    std::thread::sleep(Duration::from_millis(300));
    let vs = r.rec.vsyncs.lock().unwrap().clone();
    let mut gaps: Vec<f64> = vs.windows(2).skip(start_v as usize).map(|p| (p[1].0 - p[0].0) as f64 / 1e6).collect();
    let periods: Vec<i64> = vs.iter().map(|p| p.1).collect();
    let nominal = periods.last().copied().unwrap_or(0) as f64 / 1e6;
    info(s, format!("vsync period reported {:.3} ms; callbacks {} ({} waits timed out), gap p50 {:.2} p95 {:.2} max {:.2} ms", nominal, vs.len(), missed, pct(&mut gaps, 0.5), pct(&mut gaps, 0.95), pct(&mut gaps, 1.0)));
    check(s, missed == 0, "a frame callback reached the app every time it waited (1 s)", format!("{missed} misses of {frames}"));
    check(s, (8.0..40.0).contains(&nominal) && (pct(&mut gaps, 0.5) - nominal).abs() < nominal * 0.35, "the vsync period is the panel's and the callbacks keep to it", format!("period {nominal:.2} ms, p50 gap {:.2} ms", pct(&mut gaps, 0.5)));
    let pres = r.rec.presented.lock().unwrap().clone();
    let commits = r.rec.commits.lock().unwrap().clone();
    let got: Vec<&(u64, i64, i64)> = pres.iter().filter(|p| ids.contains(&p.0)).collect();
    check(s, got.len() * 100 >= ids.len() * 95, "presentation feedback came for the commits", format!("{} of {}", got.len(), ids.len()));
    let mut lat: Vec<f64> = got.iter().filter_map(|p| commits.get(&p.0).map(|c| (p.2 - *c) as f64 / 1e6)).collect();
    info(s, format!("commit -> presented report: p50 {:.2} p95 {:.2} max {:.2} ms", pct(&mut lat, 0.5), pct(&mut lat, 0.95), pct(&mut lat, 1.0)));
    check(s, pct(&mut lat, 0.95) < 60.0, "a frame is reported presented within 60 ms of its commit (p95)", format!("{:.2} ms", pct(&mut lat, 0.95)));
    // the reported times are the panel's flips: strictly later than the commit, and ordered
    let mut ordered = true;
    let mut last = 0;
    for p in &got {
        if p.1 != 0 && p.1 < last {
            ordered = false;
        }
        last = p.1.max(last);
    }
    check(s, ordered, "presented times never go back", String::new());
    // releases
    let rel = r.rec.released.lock().unwrap().clone();
    let mut rl: Vec<f64> = displaced
        .iter()
        .filter_map(|(c, b)| {
            let t = commits.get(c)?;
            rel.iter().find(|(rb, rt)| rb == b && rt >= t).map(|(_, rt)| (*rt - *t) as f64 / 1e6)
        })
        .collect();
    info(s, format!("buffer release after the commit that displaced it: n {} p50 {:.2} p95 {:.2} max {:.2} ms", rl.len(), pct(&mut rl, 0.5), pct(&mut rl, 0.95), pct(&mut rl, 1.0)));
    check(s, rl.len() * 100 >= displaced.len() * 90, "displaced buffers come back", format!("{} of {}", rl.len(), displaced.len()));
    check(s, pct(&mut rl, 0.95) < 50.0, "a displaced buffer is released within 50 ms (p95)", format!("{:.2} ms", pct(&mut rl, 0.95)));
    let failed = r.rec.imports_failed.lock().unwrap().clone();
    check(s, failed.is_empty(), "every dmabuf was imported by the compositor", format!("{failed:?}"));
    let st = r.handle.stats();
    info(s, format!("presenter stats: {st:?}"));
}

fn scenario_state(r: &mut Run) {
    let s = "state";
    r.open_task(7, "com.rbconf.state");
    let (w, h) = r.size;
    let b = r.buf(0x200, w, h, (30, 160, 90), 255);
    r.host.apply(import(2, &b, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), layer(2, 1, 7, &b, 1, w, h, true, 1.0)], vec![2]);
    match r.wait_size(7, 15) {
        Some(sz) => {
            info(s, format!("configured {}x{} px (scale120 {}), maximized {}, fullscreen {}, activated {}", sz.width_px, sz.height_px, sz.scale120, sz.states.maximized, sz.states.fullscreen, sz.states.activated));
            pass(s, "the window got a configure".into());
        }
        None => fail(s, "no configure".into()),
    }
    let outs = r.rec.outputs.lock().unwrap().clone();
    info(s, format!("outputs: {outs:?}"));
}

fn scenario_pip(r: &mut Run) {
    let s = "pip";
    r.open_task(7, "com.rbconf.pictures");
    let (w, h) = r.size;
    let b = r.buf(0x300, w, h, (200, 40, 40), 255);
    r.host.apply(import(2, &b, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), layer(2, 1, 7, &b, 1, w, h, true, 1.0)], vec![2]);
    let full = match r.wait_size(7, 15) {
        Some(sz) => sz,
        None => return fail(s, "the normal window never got its size".into()),
    };
    info(s, format!("normal window {}x{} px maximized {}", full.width_px, full.height_px, full.states.maximized));
    let (pw, ph) = (480, 270);
    r.rec.sizes.lock().unwrap().clear();
    let act = |i: u32, l: &str| PipControl { index: i, label: l.into(), description: l.into(), enabled: true, show_icon: true, icon: None };
    r.windows.set_pip(7, Some(Arc::new(PipInfo { size_px: (pw, ph), aspect_milli: pw * 1000 / ph, title: Some("Video".into()), subtitle: None, actions: vec![act(0, "Pause"), act(1, "Next")], custom_close: false, stashed: false })));
    r.handle.window_changed(7);
    // the picture the app draws in its pip window
    let pb = r.buf(0x301, pw, ph, (40, 200, 200), 255);
    r.host.apply(import(2, &pb, 2));
    r.commit(vec![layer(2, 1, 7, &pb, 2, pw, ph, true, 1.0)], vec![2]);
    let sz = match r.wait_size(7, 15) {
        Some(sz) => sz,
        None => return fail(s, "the pip window never got a configure".into()),
    };
    std::thread::sleep(Duration::from_millis(1200));
    let sz2 = r.rec.sizes.lock().unwrap().last().map(|x| x.1.clone()).unwrap_or(sz.clone());
    info(s, format!("pip window configured {}x{} px maximized {} fullscreen {} activated {}", sz2.width_px, sz2.height_px, sz2.states.maximized, sz2.states.fullscreen, sz2.states.activated));
    check(s, (sz2.width_px - pw).abs() <= 3 && (sz2.height_px - ph).abs() <= 3, "the pip window is the picture's size, not the work area", format!("{}x{} vs {pw}x{ph}", sz2.width_px, sz2.height_px));
    check(s, !sz2.states.maximized && !sz2.states.fullscreen, "it is not maximized or fullscreen", String::new());
    check(s, !sz2.states.activated, "it is not activated (no focus)", String::new());
    let log = r.log_text();
    if r.log.is_some() {
        let pipapp = format!("{}com.rbconf.pictures.pip", r.prefix);
        check(s, log.contains(&format!("({pipapp}): picture-in-picture window")), "the compositor placed it as a picture-in-picture window", String::new());
        let stole = log.lines().any(|l| l.contains("focus -> window") && l.contains(&pipapp));
        check(s, !stole, "the compositor never gave it the keyboard", String::new());
    }
    // back to a normal window
    r.windows.set_pip(7, None);
    r.handle.window_changed(7);
    r.rec.sizes.lock().unwrap().clear();
    let nb = r.buf(0x302, w, h, (200, 40, 40), 255);
    r.host.apply(import(2, &nb, 3));
    r.commit(vec![layer(2, 1, 7, &nb, 3, w, h, true, 1.0)], vec![2]);
    match r.wait_size(7, 15) {
        Some(sz) => check(s, sz.width_px > pw * 2, "after the pip ends the window is a full one again", format!("{}x{}", sz.width_px, sz.height_px)),
        None => fail(s, "no window after pip ended".into()),
    }
}

fn scenario_dialog(r: &mut Run) {
    let s = "dialog";
    r.open_task(7, "com.rbconf.installer");
    let (w, h) = r.size;
    let (dw, dh) = (w * 3 / 4, h / 4);
    let b = r.buf(0x700, dw, dh, (240, 240, 240), 255);
    r.host.apply(import(2, &b, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    let mut l = layer(2, 1, 7, &b, 1, dw, dh, true, 1.0);
    l.transform = Transform2D { tx: (w / 8) as f32, ty: (h / 3) as f32, ..Transform2D::IDENTITY };
    r.commit(vec![snap(1, 7, "Task=7"), l], vec![2]);
    let sz = match r.wait_size(7, 15) {
        Some(sz) => sz,
        None => return fail(s, "no window".into()),
    };
    // longer than the old size classifier needed (400 ms) to decide
    std::thread::sleep(Duration::from_millis(1500));
    let sz = r.rec.sizes.lock().unwrap().last().map(|x| x.1.clone()).unwrap_or(sz);
    check(s, sz.width_px == w && sz.height_px == h && sz.states.maximized, "the window keeps the whole screen, maximized", format!("{}x{} maximized {}", sz.width_px, sz.height_px, sz.states.maximized));
    check(s, sz.states.activated, "it keeps the keyboard focus (activated)", String::new());
    if r.log.is_some() {
        let log = r.log_text();
        let app = format!("{}com.rbconf.installer", r.prefix);
        check(s, !log.lines().any(|l| l.contains("picture-in-picture") && l.contains(&app)), "the compositor never took it for a picture-in-picture window", String::new());
        check(s, log.lines().any(|l| l.contains("focus -> window") && l.contains(&app)), "the compositor focused it on map", String::new());
    }
}

fn scenario_alpha(r: &mut Run, hold: u64) {
    let s = "alpha";
    r.open_task(7, "com.rbconf.alpha");
    let (w, h) = r.size;
    let blue = r.buf(0x400, w, h, (20, 40, 220), 255);
    let red = r.buf(0x401, w, h, (230, 20, 20), 255);
    r.host.apply(import(2, &blue, 1));
    r.host.apply(import(3, &red, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), layer(2, 1, 7, &blue, 1, w, h, true, 1.0), layer(3, 1, 7, &red, 1, w / 2, h / 2, false, 0.5)], vec![2, 3]);
    if r.wait_size(7, 15).is_none() {
        return fail(s, "no window".into());
    }
    info(s, format!("up for {hold} s: a red layer at alpha 0.5 over blue in its top left quarter (expect purple 50/50 there, blue elsewhere)"));
    std::thread::sleep(Duration::from_secs(hold));
    pass(s, "shown".into());
}

// BT.601 / BT.709 limited range YCbCr (Y 16..235, Cb/Cr 16..240) of the 8 bars
fn bar_ycc(i: usize, bt709: bool) -> (u8, u8, u8) {
    const RGB: [(f32, f32, f32); 8] = [(1.0, 1.0, 1.0), (1.0, 1.0, 0.0), (0.0, 1.0, 1.0), (0.0, 1.0, 0.0), (1.0, 0.0, 1.0), (1.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 0.0)];
    let (r, g, b) = RGB[i];
    let (kr, kb) = if bt709 { (0.2126, 0.0722) } else { (0.299, 0.114) };
    let kg = 1.0 - kr - kb;
    let y = kr * r + kg * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    ((16.0 + 219.0 * y).round() as u8, (128.0 + 224.0 * cb).round() as u8, (128.0 + 224.0 * cr).round() as u8)
}

/// A w x h picture of the 8 bars in NV12 (`yv12` false) or YV12 (planar, Cr before Cb), one dma-heap object.
fn yuv_gbuf(id: u64, w: i32, h: i32, bt709: bool, yv12: bool) -> Arc<GraphicBuffer> {
    let (wu, hu) = (w as usize, h as usize);
    let stride = (wu + 255) & !255;
    let cstride = if yv12 { (stride / 2 + 15) & !15 } else { stride };
    let ysz = stride * hu;
    let csz = if yv12 { cstride * hu / 2 } else { stride * hu / 2 };
    let len = (ysz + if yv12 { 2 * csz } else { csz } + 4095) & !4095;
    let fd = dma_heap_alloc(len).unwrap_or_else(|| memfd(len));
    use std::os::fd::AsRawFd;
    // SAFETY: mapping the descriptor we just made.
    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) } as *mut u8;
    assert!(ptr != libc::MAP_FAILED as *mut u8, "mmap");
    for y in 0..hu {
        for x in 0..wu {
            let bar = x * 8 / wu;
            let (yy, _, _) = bar_ycc(bar, bt709);
            // SAFETY: inside the mapping.
            unsafe { *ptr.add(y * stride + x) = yy };
        }
    }
    for y in 0..hu / 2 {
        for x in 0..wu / 2 {
            let bar = (x * 2) * 8 / wu;
            let (_, cb, cr) = bar_ycc(bar, bt709);
            // SAFETY: inside the mapping.
            unsafe {
                if yv12 {
                    *ptr.add(ysz + y * cstride + x) = cr;
                    *ptr.add(ysz + csz + y * cstride + x) = cb;
                } else {
                    *ptr.add(ysz + y * stride + 2 * x) = cb;
                    *ptr.add(ysz + y * stride + 2 * x + 1) = cr;
                }
            }
        }
    }
    let planes: Vec<(u32, u32, u32)> = if yv12 {
        vec![(stride as u32, 0, ysz as u32), (cstride as u32, ysz as u32, csz as u32), (cstride as u32, (ysz + csz) as u32, csz as u32)]
    } else {
        vec![(stride as u32, 0, ysz as u32), (stride as u32, ysz as u32, csz as u32)]
    };
    let fourcc = if yv12 { *b"YV12" } else { *b"NV12" };
    let hal = if yv12 { 0x3231_5659 } else { 0x23 };
    let ints = RubiscoGralloc::make_ints(u32::from_le_bytes(fourcc), &planes, 0, stride as i32, hal, 0x933, false, id);
    Arc::new(GraphicBuffer { width: w, height: h, stride: stride as i32, format: hal, layer_count: 1, usage: 0x933, id, generation: 0, handle: Some(NativeHandle { fds: (0..planes.len()).map(|_| Arc::new(fd.try_clone().unwrap())).collect(), ints }) })
}

fn scenario_yuv(r: &mut Run, hold: u64, kind: usize) {
    // one full-window picture of the 8 bars: 0 = NV12 BT.601, 1 = NV12 BT.709, 2 = YV12 BT.601 (the presenter converts it to NV12)
    let s = "yuv";
    r.open_task(7, "com.rbconf.yuv");
    let (w, h) = r.size;
    let g = yuv_gbuf(0x600 + kind as u64, w, h, kind == 1, kind == 2);
    r.host.apply(import(2, &g, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), layer(2, 1, 7, &g, 1, w, h, true, 1.0)], vec![2]);
    if r.wait_size(7, 15).is_none() {
        return fail(s, "no window".into());
    }
    info(s, format!("kind {kind} up for {hold} s: {} bars: white yellow cyan green magenta red blue black", ["NV12 BT.601", "NV12 BT.709", "YV12 BT.601 (converted)"][kind]));
    std::thread::sleep(Duration::from_secs(hold));
    pass(s, "shown".into());
}

fn scenario_solid(r: &mut Run, hold: u64) {
    let s = "solid";
    r.open_task(7, "com.rbconf.solid");
    let (w, h) = r.size;
    let app = r.buf(0x500, w, h, (250, 250, 250), 255);
    let mut bg = snap(4, 7, "Background for Task=7");
    bg.parent = Some(1);
    bg.kind = LayerKind::Effect;
    bg.visible = true;
    bg.opaque = true;
    bg.color = Some([0.9, 0.2, 0.2]);
    bg.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 });
    r.host.apply(import(2, &app, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), bg, layer(2, 1, 7, &app, 1, w, h, true, 1.0)], vec![4, 2]);
    if r.wait_size(7, 15).is_none() {
        return fail(s, "no window".into());
    }
    info(s, format!("up for {hold} s: an opaque app layer over a red colour layer (expect the app's light grey only)"));
    std::thread::sleep(Duration::from_secs(hold));
    pass(s, "shown".into());
}

fn scenario_idle(r: &mut Run, hold: u64) {
    let s = "idle";
    r.open_task(7, "com.rbconf.idle");
    let (w, h) = r.size;
    let b = r.buf(0x600, w, h, (20, 120, 20), 255);
    r.host.apply(import(2, &b, 1));
    r.host.apply(HostEffect::SetVsyncEnabled(true));
    r.commit(vec![snap(1, 7, "Task=7"), layer(2, 1, 7, &b, 1, w, h, true, 1.0)], vec![2]);
    if r.wait_size(7, 15).is_none() {
        return fail(s, "no window".into());
    }
    r.handle.set_idle_inhibit(7, true);
    info(s, format!("inhibitor held for {hold} s (IDLE-INHIBIT-ON at {})", now_ns() / 1_000_000));
    std::thread::sleep(Duration::from_secs(hold));
    r.handle.set_idle_inhibit(7, false);
    info(s, format!("inhibitor released (IDLE-INHIBIT-OFF at {})", now_ns() / 1_000_000));
    std::thread::sleep(Duration::from_secs(2));
    pass(s, "done".into());
}

fn main() -> ExitCode {
    let (mut socket, mut log, mut prefix, mut size, mut frames, mut hold, mut shm) = (None::<PathBuf>, None::<PathBuf>, "waydroid.".to_string(), (1080, 2340), 180usize, 6u64, false);
    let mut scenarios = Vec::new();
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--socket" => socket = a.next().map(PathBuf::from),
            "--log" => log = a.next().map(PathBuf::from),
            "--prefix" => prefix = a.next().unwrap_or(prefix),
            "--size" => {
                let v: Vec<i32> = a.next().unwrap_or_default().split('x').filter_map(|n| n.parse().ok()).collect();
                if v.len() == 2 {
                    size = (v[0], v[1]);
                }
            }
            "--frames" => frames = a.next().and_then(|v| v.parse().ok()).unwrap_or(frames),
            "--hold" => hold = a.next().and_then(|v| v.parse().ok()).unwrap_or(hold),
            "--shm" => shm = true,
            s if !s.starts_with("--") => scenarios.push(s.to_string()),
            _ => {
                eprintln!("usage: rbwl-conformance --socket PATH [--log FILE] [--prefix P] [--size WxH] [--frames N] [--hold S] [--shm] globals|pace|pip|dialog|alpha|idle|solid|state ...");
                return ExitCode::from(2);
            }
        }
    }
    let Some(sock) = socket else {
        eprintln!("--socket PATH is required");
        return ExitCode::from(2);
    };
    if scenarios.is_empty() {
        scenarios = vec!["globals".into(), "pace".into(), "pip".into()];
    }
    for sc in &scenarios {
        if sc == "globals" {
            scenario_globals(&sock);
            continue;
        }
        // a fresh presenter (and connection) per scenario: a closed window is a clean slate
        let rec = Arc::new(Rec::default());
        let windows = WindowRegistry::new();
        let (host, link) = rbwayland::channel().expect("channel");
        let mut cfg = Config::default().with_socket(sock.clone());
        cfg.default_window_size = (size.0 * 2 / 5, size.1 * 2 / 5);
        let deps = Deps { sf: rec.clone(), windows: windows.clone(), sizes: rec.clone(), closes: rec.clone(), outputs: rec.clone(), input: None, data: None };
        let handle = Arc::new(link.spawn(cfg, deps).expect("spawn"));
        if !handle.wait_status(rbwayland::Status::Up, Duration::from_secs(10)) {
            fail(sc, "cannot connect to the compositor".into());
            continue;
        }
        let mut run = Run { rec, windows, host, handle: handle.clone(), next_commit: 1, shm, size, prefix: prefix.clone(), log: log.clone() };
        match sc.as_str() {
            "pace" => scenario_pace(&mut run, frames),
            "pip" => scenario_pip(&mut run),
            "alpha" => scenario_alpha(&mut run, hold),
            "idle" => scenario_idle(&mut run, hold),
            "solid" => scenario_solid(&mut run, hold),
            "yuv0" => scenario_yuv(&mut run, hold, 0),
            "yuv1" => scenario_yuv(&mut run, hold, 1),
            "yuv2" => scenario_yuv(&mut run, hold, 2),
            "state" => scenario_state(&mut run),
            "dialog" => scenario_dialog(&mut run),
            other => fail(other, "unknown scenario".into()),
        }
        handle.shutdown();
        // the compositor takes a moment to see the window go
        std::thread::sleep(Duration::from_millis(500));
    }
    if FAILED.load(Ordering::SeqCst) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
