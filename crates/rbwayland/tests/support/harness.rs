//! Synthetic rbsf effects, a recording stand-in for `SurfaceFlinger`, and an environment that runs the real
//! dispatch thread against the fake compositor.
#![allow(dead_code)]

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbsf::gbuf::{Fence, GraphicBuffer, NativeHandle, RubiscoGralloc};
use rbsf::host::*;
use rbsf::wire::{FloatRect, Rect, Region};
use rbsf::host::Host;
use rbwayland::{Config, Deps, Handle, OutputInfo, OutputSink, SfSink, Status, WaylandHost, WindowCloseSink, WindowInfo, WindowRegistry, WindowSize, WindowSizeSink};

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Vsync,
    Presented(u64, i64),
    Released(i32, u64),
    ImportFailed(i32, u64),
}

#[derive(Default)]
pub struct MockSf {
    pub calls: Mutex<Vec<Call>>,
    pub periods: Mutex<Vec<i64>>,
}

impl MockSf {
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    pub fn count(&self, f: impl Fn(&Call) -> bool) -> usize {
        self.calls.lock().unwrap().iter().filter(|c| f(c)).count()
    }
    pub fn released(&self) -> Vec<(i32, u64)> {
        self.calls().into_iter().filter_map(|c| if let Call::Released(l, b) = c { Some((l, b)) } else { None }).collect()
    }
    pub fn vsyncs(&self) -> usize {
        self.count(|c| *c == Call::Vsync)
    }
    pub fn presented(&self) -> Vec<u64> {
        self.calls().into_iter().filter_map(|c| if let Call::Presented(c, _) = c { Some(c) } else { None }).collect()
    }
}

impl SfSink for MockSf {
    fn vsync(&self, _: i64, _: i64, period: i64) {
        self.periods.lock().unwrap().push(period);
        self.calls.lock().unwrap().push(Call::Vsync);
    }
    fn frame_presented(&self, c: u64, t: i64, _: Fence) {
        self.calls.lock().unwrap().push(Call::Presented(c, t));
    }
    fn buffer_released(&self, l: i32, b: u64, _: Fence) -> bool {
        self.calls.lock().unwrap().push(Call::Released(l, b));
        true
    }
    fn buffer_import_failed(&self, l: i32, b: u64) {
        self.calls.lock().unwrap().push(Call::ImportFailed(l, b));
    }
}

#[derive(Default)]
pub struct Rec {
    pub sizes: Mutex<Vec<(i32, WindowSize)>>,
    pub closes: Mutex<Vec<i32>>,
    pub outputs: Mutex<Vec<OutputInfo>>,
}

impl WindowSizeSink for Rec {
    fn window_size(&self, task: i32, size: WindowSize) {
        self.sizes.lock().unwrap().push((task, size));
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

pub fn wait_until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for {what}");
}

pub enum Backing {
    /// a pipe end: looks like a dmabuf (not a memfd) to the importer
    Dmabuf,
    /// a memfd with the right size: the software path
    Memfd,
}

/// A native-handle buffer in `rubisco_gralloc_handle_v1`. `id` is the gralloc id and `GraphicBuffer::id`.
pub fn gbuf(id: u64, w: i32, h: i32, fourcc: u32, backing: Backing) -> Arc<GraphicBuffer> {
    let stride = w as u32 * 4;
    let size = stride * h as u32;
    let fd: OwnedFd = match backing {
        Backing::Dmabuf => pipe_fd(),
        Backing::Memfd => memfd(size as usize, &(id as u32).to_le_bytes()),
    };
    Arc::new(GraphicBuffer {
        width: w,
        height: h,
        stride: w,
        format: 1,
        layer_count: 1,
        usage: 0x933,
        id,
        generation: 0,
        handle: Some(NativeHandle { fds: vec![Arc::new(fd)], ints: RubiscoGralloc::make_ints(fourcc, &[(stride, 0, size)], 0, w, 1, 0x933, false, id) }),
    })
}

pub fn snap(id: i32, task: i32, name: &str) -> LayerSnapshot {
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

/// The task's container layer ("Task=N") at `(x, y)`.
pub fn container(id: i32, task: i32, x: f32, y: f32) -> LayerSnapshot {
    let mut s = snap(id, task, &format!("Task={task}"));
    s.transform = Transform2D { tx: x, ty: y, ..Transform2D::IDENTITY };
    s
}

/// A buffer layer showing `gb` as frame `frame`.
pub fn layer(id: i32, parent: i32, task: i32, gb: &Arc<GraphicBuffer>, frame: u64, tx: f32, ty: f32) -> LayerSnapshot {
    let mut s = snap(id, task, &format!("Window#{id}"));
    s.parent = Some(parent);
    s.kind = LayerKind::BufferState;
    s.visible = true;
    s.transform = Transform2D { tx, ty, ..Transform2D::IDENTITY };
    s.bounds = Some(FloatRect { left: 0.0, top: 0.0, right: gb.width as f32, bottom: gb.height as f32 });
    s.buffer = Some(BufferRef { buffer_id: gb.id, frame_number: frame, width: gb.width, height: gb.height, stride: gb.stride, format: gb.format, usage: gb.usage, gralloc: GrallocRef(gb.clone()) });
    s
}

pub fn commit(id: u64, changed: Vec<LayerSnapshot>, z: Option<Vec<i32>>, removed: Vec<i32>) -> Commit {
    let latched = changed.iter().filter_map(|s| s.buffer.as_ref().map(|b| (s.layer_id, b.buffer_id, b.frame_number))).collect();
    Commit {
        commit_id: id,
        vsync_id: id as i64,
        expected_present_time: 0,
        timestamp: 0,
        displays: vec![],
        changed,
        z_order: z.map(|v| vec![(0, v)]),
        removed,
        latched,
    }
}

pub fn import(layer: i32, gb: &Arc<GraphicBuffer>, frame: u64) -> HostEffect {
    HostEffect::ImportBuffer(ImportBuffer { layer_id: layer, buffer_id: gb.id, frame_number: frame, buffer: gb.clone(), acquire_fence: Fence::NO_FENCE })
}

pub struct Env {
    pub fake: Fake,
    pub sf: Arc<MockSf>,
    pub host: WaylandHost,
    pub handle: Handle,
    pub windows: Arc<WindowRegistry>,
    pub rec: Arc<Rec>,
    pub next_commit: u64,
}

impl Env {
    pub fn new(opts: Opts) -> Env {
        Env::with(opts, |_| {})
    }

    pub fn with(opts: Opts, tweak: impl FnOnce(&mut Config)) -> Env {
        Env::with_input(opts, tweak, None)
    }

    /// A desktop window environment: `input` set, so the window may get client-side decorations.
    pub fn with_input(opts: Opts, tweak: impl FnOnce(&mut Config), input: Option<Arc<dyn rbwayland::InputSink>>) -> Env {
        let fake = Fake::start(opts);
        let mut cfg = Config::default().with_socket(fake.socket.clone());
        cfg.reconnect_interval = Some(Duration::from_millis(30));
        cfg.fallback_vsync = Duration::from_millis(15);
        tweak(&mut cfg);
        let sf = Arc::new(MockSf::default());
        let windows = WindowRegistry::new();
        let rec = Arc::new(Rec::default());
        let (host, link) = rbwayland::channel().unwrap();
        let deps = Deps { sf: sf.clone(), windows: windows.clone(), sizes: rec.clone(), closes: rec.clone(), outputs: rec.clone(), input, data: None };
        let handle = link.spawn(cfg, deps).unwrap();
        assert!(handle.wait_status(Status::Up, Duration::from_secs(5)), "the dispatch thread did not connect");
        Env { fake, sf, host, handle, windows, rec, next_commit: 1 }
    }

    pub fn apply(&mut self, e: HostEffect) {
        self.host.apply(e);
    }

    pub fn settle(&self) {
        assert!(self.handle.barrier(Duration::from_secs(5)));
    }

    /// Sends a commit built from `changed` (ids increase by one); returns its id.
    pub fn commit(&mut self, changed: Vec<LayerSnapshot>, z: Option<Vec<i32>>, removed: Vec<i32>) -> u64 {
        let id = self.next_commit;
        self.next_commit += 1;
        self.host.apply(HostEffect::Commit(commit(id, changed, z, removed)));
        id
    }

    /// Announces the task to the directory, imports `gb` for layer 2 and commits container (id 1) + layer (id 2).
    pub fn open_window(&mut self, task: i32, gb: &Arc<GraphicBuffer>) -> u64 {
        self.windows.set(task, WindowInfo::new("com.example.app", "Example"));
        self.host.apply(import(2, gb, 1));
        self.commit(vec![container(1, task, 0.0, 0.0), layer(2, 1, task, gb, 1, 0.0, 0.0)], Some(vec![2]), vec![])
    }

    pub fn wait_mapped(&self) -> View {
        self.fake.wait_ok("a mapped toplevel", |v| v.toplevels.iter().any(|t| t.alive && t.mapped))
    }
}
