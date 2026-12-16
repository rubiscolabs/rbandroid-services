//! The public seams of the crate: what the system process plugs in.
//!
//! * [`WindowDirectory`]: which task is which shell window, its title and app id (the composition worker
//!   fills a [`WindowRegistry`] from rbwm's `WindowAdded` / `WindowTitled` / `WindowRemoved` effects).
//! * [`WindowSizeSink`], [`WindowCloseSink`], [`OutputSink`]: what the compositor tells Android (the window size
//!   becomes the task bounds, a close request finishes the task, the output size/refresh the display).
//! * [`SfSink`]: the calls back into rbsf (implemented for `rbsf::service::SurfaceFlinger`).
//!
//! All callbacks run on the dispatch thread: they must return quickly and must not call back into this crate
//! synchronously (queue the work).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbsf::gbuf::{Fence, GrallocLayout, RubiscoGralloc};
use rbsf::host::{LayerId, LayerSnapshot};

use crate::conn::{Connection, Error};

/// What the shell shows for one Android task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub package: String,
    pub title: String,
    /// Overrides `android.<package>`.
    pub app_id: Option<String>,
    /// Where the task sits in layer-stack space (its container layer's position); `None` = taken from the
    /// task's root layer in the commit.
    pub origin: Option<(i32, i32)>,
}

impl WindowInfo {
    pub fn new(package: &str, title: &str) -> WindowInfo {
        WindowInfo { package: package.into(), title: title.into(), app_id: None, origin: None }
    }
    /// `android.<package>`, the app id the shell maps to the Android app.
    pub fn app_id(&self) -> String {
        self.app_id.clone().unwrap_or_else(|| format!("android.{}", self.package))
    }
}

/// Which layer subtree is which window.
pub trait WindowDirectory: Send + Sync {
    /// The window of a task, or `None` while the window manager has not announced it (its layers wait).
    fn window_for_task(&self, task: i32) -> Option<WindowInfo>;

    /// The task a layer belongs to *by itself* (`METADATA_TASK_ID`); the presenter also looks at the parents.
    fn task_of_layer(&self, layer: &LayerSnapshot) -> Option<i32> {
        (layer.task_id >= 0).then_some(layer.task_id)
    }
}

/// A [`WindowDirectory`] with a lock and setters: the composition worker calls these from rbwm's effects.
#[derive(Default)]
pub struct WindowRegistry {
    map: Mutex<HashMap<i32, WindowInfo>>,
}

impl WindowRegistry {
    pub fn new() -> Arc<WindowRegistry> {
        Arc::new(WindowRegistry::default())
    }
    /// `WindowAdded { task, title, package }`.
    pub fn set(&self, task: i32, info: WindowInfo) {
        self.map.lock().unwrap().insert(task, info);
    }
    /// `WindowTitled`. Returns false for an unknown task.
    pub fn set_title(&self, task: i32, title: &str) -> bool {
        match self.map.lock().unwrap().get_mut(&task) {
            Some(i) => {
                i.title = title.to_string();
                true
            }
            None => false,
        }
    }
    /// `WindowRemoved`.
    pub fn remove(&self, task: i32) -> Option<WindowInfo> {
        self.map.lock().unwrap().remove(&task)
    }
}

impl WindowDirectory for WindowRegistry {
    fn window_for_task(&self, task: i32) -> Option<WindowInfo> {
        self.map.lock().unwrap().get(&task).cloned()
    }
}

/// The `xdg_toplevel` states the shell reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowStates {
    pub maximized: bool,
    pub fullscreen: bool,
    pub resizing: bool,
    pub activated: bool,
    /// `xdg_toplevel.state.suspended` (v6): hidden / occluded / minimized; the compositor sends no frame callbacks
    pub suspended: bool,
}

/// A configure, converted to Android pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSize {
    /// Android display pixels (`logical * scale`).
    pub width_px: i32,
    pub height_px: i32,
    /// `scale * 120` (fractional-scale numerator): 120 = 1.0, 300 = 2.5.
    pub scale120: u32,
    pub states: WindowStates,
}

pub trait WindowSizeSink: Send + Sync {
    /// The shell decided this window's size (every `xdg_toplevel.configure` that changes size, state or scale).
    /// Becomes `set_task_bounds` (and the display size for a full screen task).
    fn window_size(&self, task: i32, size: WindowSize);
}

pub trait WindowCloseSink: Send + Sync {
    /// `xdg_toplevel.close`: the user closed the window; finish the task. The toplevel stays until the
    /// directory drops the task.
    fn window_close(&self, task: i32);
}

/// The compositor's output (`wl_output`), for `DisplayChanged` / the display size and refresh of rbwm.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OutputInfo {
    pub width: i32,
    pub height: i32,
    /// millihertz, as `wl_output.mode` reports
    pub refresh_mhz: i32,
    pub scale: i32,
    pub transform: u32,
    pub name: String,
}

pub trait OutputSink: Send + Sync {
    fn output_changed(&self, info: &OutputInfo);
}

/// Ignores everything.
pub struct NullSinks;
impl WindowSizeSink for NullSinks {
    fn window_size(&self, _: i32, _: WindowSize) {}
}
impl WindowCloseSink for NullSinks {
    fn window_close(&self, _: i32) {}
}
impl OutputSink for NullSinks {
    fn output_changed(&self, _: &OutputInfo) {}
}

/// The calls the compositor side makes into rbsf (`rbsf::service::SurfaceFlinger`'s public methods).
pub trait SfSink: Send + Sync {
    fn vsync(&self, now: i64, vsync_ts: i64, period: i64);
    fn frame_presented(&self, commit_id: u64, present_time: i64, fence: Fence);
    fn buffer_released(&self, layer_id: LayerId, buffer_id: u64, fence: Fence) -> bool;
    fn buffer_import_failed(&self, layer_id: LayerId, buffer_id: u64);
}

impl SfSink for rbsf::service::SurfaceFlinger {
    fn vsync(&self, now: i64, vsync_ts: i64, period: i64) {
        rbsf::service::SurfaceFlinger::vsync(self, now, vsync_ts, period)
    }
    fn frame_presented(&self, commit_id: u64, present_time: i64, fence: Fence) {
        rbsf::service::SurfaceFlinger::frame_presented(self, commit_id, present_time, fence)
    }
    fn buffer_released(&self, layer_id: LayerId, buffer_id: u64, fence: Fence) -> bool {
        rbsf::service::SurfaceFlinger::buffer_released(self, layer_id, buffer_id, fence)
    }
    fn buffer_import_failed(&self, layer_id: LayerId, buffer_id: u64) {
        rbsf::service::SurfaceFlinger::buffer_import_failed(self, layer_id, buffer_id)
    }
}

/// How `ImportBuffer`s become `wl_buffer`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportPolicy {
    /// `zwp_linux_dmabuf_v1` when the compositor has it and the (format, modifier) is advertised and the fd is not
    /// a memfd; `wl_shm` over the fd otherwise (single plane only).
    Auto,
    DmabufOnly,
    ShmOnly,
}

pub type ConnectFn = Arc<dyn Fn() -> Result<Connection, Error> + Send + Sync>;

#[derive(Clone)]
pub struct Config {
    /// `None`: the compositor's `preferred_scale`; `Some(n)`: scale * 120 forced (tests, compositors without
    /// fractional-scale).
    pub scale_override: Option<u32>,
    /// Logical size used when the shell's configure says 0x0 and nothing was configured before.
    pub default_window_size: (i32, i32),
    /// An acquire fence not signaled after this long is ignored (a hung GPU must not freeze the screen).
    pub fence_timeout: Duration,
    /// Interval of synthetic vsyncs while the windows are `suspended` (hidden / minimized) or none is mapped. A compositor that merely never
    /// answers the frame callback of an undamaged commit (wlroots) gets the display's own period instead (`presenter::tick_delay`).
    pub fallback_vsync: Duration,
    /// Try to reconnect this often after the compositor went away; `None` = give up.
    pub reconnect_interval: Option<Duration>,
    pub import: ImportPolicy,
    /// Tried in order to read a buffer's native handle.
    pub layouts: Vec<Arc<dyn GrallocLayout>>,
    pub connect: ConnectFn,
    /// Nominal period before anything was measured.
    pub nominal_period_ns: i64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            scale_override: None,
            default_window_size: (432, 936),
            fence_timeout: Duration::from_millis(1000),
            fallback_vsync: Duration::from_millis(50),
            reconnect_interval: Some(Duration::from_secs(1)),
            import: ImportPolicy::Auto,
            layouts: vec![Arc::new(RubiscoGralloc)],
            connect: Arc::new(Connection::connect_env),
            nominal_period_ns: 16_666_667,
        }
    }
}

impl Config {
    /// Connects to a socket path instead of `$WAYLAND_DISPLAY` (tests and tools).
    pub fn with_socket(mut self, path: PathBuf) -> Config {
        self.connect = Arc::new(move || Connection::connect_path(&path));
        self
    }
}

/// Everything the dispatch thread talks to.
#[derive(Clone)]
pub struct Deps {
    pub sf: Arc<dyn SfSink>,
    pub windows: Arc<dyn WindowDirectory>,
    pub sizes: Arc<dyn WindowSizeSink>,
    pub closes: Arc<dyn WindowCloseSink>,
    pub outputs: Arc<dyn OutputSink>,
    /// Pointer / keyboard / touch / text input of the compositor's seat (`None`: the seat is not even bound, the shell owns the input).
    pub input: Option<Arc<dyn crate::input::InputSink>>,
}

impl Deps {
    /// Sinks that ignore everything (`windows` must still be given).
    pub fn new(sf: Arc<dyn SfSink>, windows: Arc<dyn WindowDirectory>) -> Deps {
        Deps { sf, windows, sizes: Arc::new(NullSinks), closes: Arc::new(NullSinks), outputs: Arc::new(NullSinks), input: None }
    }
}

/// Counters, for logs and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub commits: u64,
    pub wayland_commits: u64,
    pub imports_dmabuf: u64,
    pub imports_shm: u64,
    pub import_failures: u64,
    pub releases: u64,
    pub presented: u64,
    pub vsyncs_frame: u64,
    pub vsyncs_fallback: u64,
    pub windows: u64,
    pub reconnects: u64,
    pub ignored_layers: u64,
    /// Iterations of the dispatch loop (a spin shows here).
    pub loops: u64,
    /// Spacing of consecutive windows' frame commits (`wl_surface.commit` of a rbsf commit), a histogram for frame-time measurements:
    /// `gaps[0]` <= 8.4 ms, `[1]` <= 16.8 ms (one 60 Hz frame), `[2]` <= 25 ms, `[3]` <= 33.4 ms (two frames), `[4]` longer; gaps over 500 ms (idle)
    /// are not counted.
    pub gaps: [u64; 5],
    pub gap_max_ns: u64,
}

/// Connection state, as the system sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Up,
    /// The compositor went away: rbsf's vsync is paused until it is back.
    Down,
    Stopped,
}
