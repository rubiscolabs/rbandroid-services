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
    /// The app's launcher icon (`xdg-toplevel-icon-v1`, when the compositor has it).
    pub icon: Option<Arc<IconImage>>,
    /// Dark title bar (the Android night mode of the app / the system); `None` = `Config::dark`, else light.
    pub dark: Option<bool>,
    /// The size (logical pixels, Android content) the window had when it was last closed: the first size when the compositor leaves it to us.
    pub initial_size: Option<(i32, i32)>,
    /// The window is the picture-in-picture window of its task (`WINDOWING_MODE_PINNED`): a small always-on-top window, see [`PipInfo`].
    pub pip: Option<Arc<PipInfo>>,
    /// The task's starting window (splash screen) while the activity has not drawn: the window's own surface shows it, below the Android
    /// layers, from the first commit of the toplevel on (see [`StartingState`]).
    pub starting: Option<StartingState>,
    /// The window's background colour (opaque `0xFFRRGGBB`) when the app's theme is known (it fills what the app's picture does not cover while
    /// a window is resized or replaced); `None` = a neutral one by night mode.
    pub background: Option<u32>,
}

/// A starting window as the presenter shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartingState {
    pub content: Arc<crate::splash::StartingContent>,
    /// The window manager has taken it away because the activity drew: it goes in the same commit that first shows the activity's own
    /// buffers (never before: no empty frame between the two). `false` = shown until the entry is cleared.
    pub release_when_drawn: bool,
}

/// What makes a window the picture-in-picture window (docs/core/rbshell.md "Picture-in-picture").
///
/// The window is not the task's normal toplevel any more: it is created as its own surface with the app id [`WindowInfo::app_id`]` + ".pip"`
/// and a small fixed size, as a `wlr-layer-shell` overlay in the corner where the compositor has that protocol (sway, KWin, Hyprland), else
/// as a toplevel that asks to be floating (fixed min = max size: GNOME has no always on top, the user pins it with the window menu).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipInfo {
    /// Android display pixels, from the pinned task's bounds. The window's logical size is this divided by the scale.
    pub size_px: (i32, i32),
    /// width / height x 1000 (`PictureInPictureParams.aspectRatio`, default 16:9).
    pub aspect_milli: i32,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    /// The app's `RemoteAction`s, the first three.
    pub actions: Vec<PipControl>,
    /// The app replaced the system *close* by its own `closeAction`.
    pub custom_close: bool,
    pub stashed: bool,
}

/// One `RemoteAction` for the chrome of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipControl {
    pub index: u32,
    /// The action's title (shown when there is no icon bitmap).
    pub label: String,
    pub description: String,
    pub enabled: bool,
    pub show_icon: bool,
    pub icon: Option<Arc<IconImage>>,
}

/// Appended to the app id of a picture-in-picture window.
pub const PIP_APP_ID_SUFFIX: &str = ".pip";

/// A window icon: `size` x `size` straight RGBA bytes (R, G, B, A per pixel, rows top to bottom).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconImage {
    pub size: i32,
    pub rgba: Vec<u8>,
}

impl WindowInfo {
    pub fn new(package: &str, title: &str) -> WindowInfo {
        WindowInfo { package: package.into(), title: title.into(), app_id: None, origin: None, icon: None, dark: None, initial_size: None, pip: None, starting: None, background: None }
    }
    /// `android.<package>`, the app id the shell maps to the Android app.
    pub fn app_id(&self) -> String {
        let base = self.app_id.clone().unwrap_or_else(|| format!("android.{}", self.package));
        // the picture-in-picture window is told apart by its own app id (the compositor's window rules / hints are keyed by it)
        if self.pip.is_some() { format!("{base}{PIP_APP_ID_SUFFIX}") } else { base }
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
    /// The tasks that have a window entry.
    pub fn tasks(&self) -> Vec<i32> {
        self.map.lock().unwrap().keys().copied().collect()
    }
    /// The look of the title bar changed (Android night mode). Returns false for an unknown task or no change.
    pub fn set_dark(&self, task: i32, dark: Option<bool>) -> bool {
        match self.map.lock().unwrap().get_mut(&task) {
            Some(i) if i.dark != dark => {
                i.dark = dark;
                true
            }
            _ => false,
        }
    }
    /// The task's starting window is up (`Some`), or gone for good (`None`: the activity died / was destroyed or the safety timeout passed).
    /// Returns whether the entry changed (false for an unknown task: add it first, see [`Self::set`]).
    pub fn set_starting(&self, task: i32, content: Option<Arc<crate::splash::StartingContent>>) -> bool {
        match self.map.lock().unwrap().get_mut(&task) {
            Some(i) => {
                let new = content.map(|content| StartingState { content, release_when_drawn: false });
                let changed = i.starting != new;
                i.starting = new;
                changed
            }
            None => false,
        }
    }
    /// The activity drew: the starting window leaves with the first frame of its own window. Returns whether the entry changed.
    pub fn release_starting(&self, task: i32) -> bool {
        match self.map.lock().unwrap().get_mut(&task) {
            Some(i) => match &mut i.starting {
                Some(s) if !s.release_when_drawn => {
                    s.release_when_drawn = true;
                    true
                }
                _ => false,
            },
            None => false,
        }
    }
    /// The task's window became (`Some`) or stopped being (`None`) the picture-in-picture window, or its params changed. Returns
    /// whether the entry changed (false for an unknown task: add it first).
    pub fn set_pip(&self, task: i32, pip: Option<Arc<PipInfo>>) -> bool {
        match self.map.lock().unwrap().get_mut(&task) {
            Some(i) if i.pip != pip => {
                i.pip = pip;
                true
            }
            _ => false,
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

/// A configure, converted to Android pixels. With client-side decorations the size is the Android CONTENT: the title bar and the shadow
/// are not part of it (the window geometry is the content plus the bar).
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

    /// The user pressed *expand* in the chrome of the picture-in-picture window of `task` (or the compositor's own expand).
    fn pip_expand(&self, task: i32) {
        let _ = task;
    }
    /// *Close* in the chrome of the picture-in-picture window (default: the same as [`WindowCloseSink::window_close`]).
    fn pip_close(&self, task: i32) {
        self.window_close(task)
    }
    /// The user pressed the `index`-th action of the picture-in-picture window (`u32::MAX`: the app's own close action).
    fn pip_action(&self, task: i32, index: u32) {
        let _ = (task, index);
    }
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

/// Who draws the title bar and the resize borders of a window (`RB_WL_DECORATION=client|server|none|auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DecorationPref {
    /// The compositor when it offers `xdg-decoration` and agrees, else we draw them (GNOME / mutter never offers it).
    #[default]
    Auto,
    /// Always ours (asks the compositor not to draw its own).
    Client,
    /// Only the compositor's: no bar of ours even when it has none.
    Server,
    /// No title bar and no border at all (the window is the Android content, as on the phone).
    None,
}

impl DecorationPref {
    pub fn parse(s: &str) -> Option<DecorationPref> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => DecorationPref::Auto,
            "client" | "csd" => DecorationPref::Client,
            "server" | "ssd" => DecorationPref::Server,
            "none" | "off" => DecorationPref::None,
            _ => return None,
        })
    }
    /// `$RB_WL_DECORATION`.
    pub fn from_env() -> DecorationPref {
        match std::env::var("RB_WL_DECORATION") {
            Ok(v) => DecorationPref::parse(&v).unwrap_or_else(|| {
                eprintln!("rbwayland: RB_WL_DECORATION={v:?}: expected client|server|none|auto");
                DecorationPref::Auto
            }),
            Err(_) => DecorationPref::Auto,
        }
    }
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
    /// Title bar / resize borders (`RB_WL_DECORATION`). Only desktop windows (`Deps::input` set) are ever decorated by us.
    pub decoration: DecorationPref,
    /// Dark title bars for windows that do not say (`RB_WL_THEME=dark|light`).
    pub dark: Option<bool>,
    /// While a window is being resized by the user, the new size reaches Android at most this often (the last one always).
    pub resize_interval: Duration,
    /// How the picture-in-picture window is made (`RB_WL_PIP=layer|toplevel|auto`).
    pub pip_role: PipRole,
    /// Distance of the layer-shell PiP window from the screen edges, logical pixels (`config_defaultPictureInPictureScreenEdgeInsets` = 16dp).
    pub pip_margin: i32,
    /// Enable `zwp_text_input_v3` on the compositor's seat when a window gets the keyboard focus (desktop windows: the compositor's input method
    /// types into them). Off for the phone, where the shell's keyboard is drawn OVER the window and Android gets the keyboard as an IME inset
    /// (`com.rubisco.Shell.Keyboard`): a text-input field would make the compositor shrink the window above the keyboard as well (`RB_WL_TEXT_INPUT=0|1`).
    pub text_input: bool,
}

/// What kind of surface the picture-in-picture window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PipRole {
    /// `wlr-layer-shell` (an overlay layer surface anchored bottom right) when the compositor offers it, else a floating toplevel.
    #[default]
    Auto,
    /// Always the layer-shell overlay (nothing is shown when the compositor has no layer shell).
    Layer,
    /// Always an `xdg_toplevel` of fixed size (GNOME / mutter has no layer shell).
    Toplevel,
}

impl PipRole {
    pub fn parse(s: &str) -> Option<PipRole> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => PipRole::Auto,
            "layer" | "layer-shell" | "overlay" => PipRole::Layer,
            "toplevel" | "window" | "xdg" => PipRole::Toplevel,
            _ => return None,
        })
    }
    pub fn from_env() -> PipRole {
        std::env::var("RB_WL_PIP").ok().and_then(|v| PipRole::parse(&v)).unwrap_or_default()
    }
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
            decoration: DecorationPref::from_env(),
            dark: match std::env::var("RB_WL_THEME").ok().as_deref() {
                Some("dark") => Some(true),
                Some("light") => Some(false),
                _ => None,
            },
            resize_interval: Duration::from_millis(16),
            pip_role: PipRole::from_env(),
            pip_margin: 16,
            text_input: std::env::var("RB_WL_TEXT_INPUT").map(|v| v != "0").unwrap_or(true),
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
    /// Clipboard and drag and drop of the compositor's seat (`None`: no data device is bound; docs/core/desktop-bridges.md).
    pub data: Option<Arc<dyn crate::data::DataSink>>,
}

impl Deps {
    /// Sinks that ignore everything (`windows` must still be given).
    pub fn new(sf: Arc<dyn SfSink>, windows: Arc<dyn WindowDirectory>) -> Deps {
        Deps { sf, windows, sizes: Arc::new(NullSinks), closes: Arc::new(NullSinks), outputs: Arc::new(NullSinks), input: None, data: None }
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
    /// CPU YUV conversions done by the presenter (count, total ns, buffers set up for it) -- `RB_WLSTATS`
    pub convs: u64,
    pub conv_ns: u64,
    pub conv_imports: u64,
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
