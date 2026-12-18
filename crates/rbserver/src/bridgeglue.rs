//! The desktop-integration bridges in the system server (docs/core/desktop-bridges.md): the composition of `rbdesk` and `rbfiles` with
//! the Android services.
//!
//! | bridge | here |
//! |---|---|
//! | clipboard | [`ClipGlue`]: `miscface`'s `ClipObserver` + `set_clip_from_host` <-> `rbdesk::clip::Bridge` <-> the compositor ([`LateDataSink`], `rbwayland`) or a directory ([`rbdesk::fake`]) |
//! | open with / share | the virtual package `com.rubisco.linuxbridge` (`rbdesk::linux`): its source and partition for the package manager ([`pm_source`], [`bridge_partition`]), the launch of its activities ([`LinuxStartHook`]), the rescans |
//! | roles | `roles.conf` / `roles.state` (`rbdesk::roles`) seed `RoleManager` (`miscface`) and are rewritten by [`Desk`]'s role observer; the package manager reads the holders through [`MiscRoles`] |
//! | files | the `rbfiles` daemon on a socket; the `com.rubisco.files` provider talks to it |
//! | media | `mediaface::enable_mpris` |
//! | drops | [`DragGlue`]: `rbdesk::dnd` + `IWindow.dispatchDragEvent` |
//!
//! Everything is switched by environment variables so a rig without a desktop (the VM, a headless sandbox) keeps working untouched:
//! `RB_DESK=0` turns it all off; `RB_CLIP_BRIDGE`, `RB_LINUX_BRIDGE=0`, `RB_MPRIS=0`, `RB_FILES=0` each bridge; `RB_DESK_BUS` the session bus
//! address; `RB_CLIP_FAKE_DIR` / `RB_LINUX_LAUNCH_DIR` the directory stand-ins ([`rbdesk::fake`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rbabi_intent::{ClipData, ClipDescription, ClipItem, Intent, Uri, Value as BValue};
use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder, FLAG_ONEWAY};
use rbdesk::clip::{self, AndroidSide, Bridge, Clip, Content, Item as CItem, LinuxSide, UriMap};
use rbdesk::dnd::{DragEventSpec, Payload, Session};
use rbdesk::linux::{self, DbusLauncher, Handler, LaunchRequest, LinuxLauncher, VirtualSource, BRIDGE_PACKAGE};
use rbdesk::roles::{Holder, Roles};
use rbdesk::wayland_side::{DropTarget, WaylandSink};
use rbpm::host::RoleSource;
use rbpm::model::PackageSource;
use rbpm::scan::{PartitionKind, ScanPartition};
use rbshell::dbus::{Bus, BusConfig};
use rbsvc_pm::service::Shared;
use rbsvc_task::{service::{StartHook, UriGrantHook}, TaskService};
use rbsvc_window::WindowService;
use rbwayland::DataSink;

use crate::miscface::{self, ClipObserver, MiscSystem};
use crate::pmglue::Pkgs;

/// `ActivityManager.START_CLASS_NOT_FOUND`, `START_ABORTED`.
const START_CLASS_NOT_FOUND: i32 = -92;
const START_ABORTED: i32 = 102;

fn off(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "0" || v == "off")
}

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0" && v != "off")
}

/// The session bus the bridges use: `RB_DESK_BUS`, else `$DBUS_SESSION_BUS_ADDRESS` (inside the Android sandbox the host's bus socket is
/// bind-mounted and the variable points at it); `None` = no bus.
pub fn session_bus_address() -> Option<String> {
    std::env::var("RB_DESK_BUS").ok().filter(|v| !v.is_empty()).or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().filter(|v| !v.is_empty()))
}

// ---- the package manager's side --------------------------------------------------------------------------------------------------

/// The scan partition of the virtual package: `<data>/system/rbandroid/pkg/rblinuxbridge/base.apk` (a JSON handler list, not an APK).
pub fn bridge_partition(data: &str) -> ScanPartition {
    ScanPartition::new(&format!("{}/system/rbandroid/pkg", data.trim_end_matches('/')), PartitionKind::System, false)
}

fn bridge_dir(data: &str) -> PathBuf {
    PathBuf::from(format!("{}/system/rbandroid/pkg/rblinuxbridge", data.trim_end_matches('/')))
}

/// `PackageSource` for `rbsvc_pm::Deps::source`: the real APK parser, with the bridge's directory parsed from its handlers file.
pub fn pm_source() -> Box<dyn PackageSource + Send> {
    Box::new(VirtualSource { inner: rbpm::apk::RbapkSource::new() })
}

/// `RoleSource` for `rbsvc_pm::Deps::roles`: the holders of `RoleManager` (`miscface`).
pub struct MiscRoles;

impl RoleSource for MiscRoles {
    fn role_holders(&self, role: &str, user_id: i32) -> Vec<String> {
        miscface::misc_system().map(|m| m.role_holders(role, user_id)).unwrap_or_default()
    }
}

pub fn pm_roles() -> Arc<dyn RoleSource + Send + Sync> {
    Arc::new(MiscRoles)
}

fn bridge_enabled() -> bool {
    !off("RB_DESK") && !off("RB_LINUX_BRIDGE")
}

/// Before the package scan: writes the handler list the virtual package is parsed from. Returns whether the partition is to be scanned.
pub fn prepare_partition(data: &str) -> bool {
    if !bridge_enabled() {
        return false;
    }
    let hs = linux::scan(&linux::ScanOptions::default());
    match linux::write_handlers(&bridge_dir(data), &hs) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("rbserver: linux bridge: {}: {e}", bridge_dir(data).display());
            false
        }
    }
}

// ---- the compositor's data sink, bound late --------------------------------------------------------------------------------------

/// `rbwayland::Deps::data`: rbsf (and so rbwayland) is built before the services the clipboard bridge needs; the bridge plugs in here later.
#[derive(Default)]
pub struct LateDataSink {
    inner: OnceLock<Arc<dyn DataSink>>,
}

impl LateDataSink {
    pub fn set(&self, s: Arc<dyn DataSink>) {
        let _ = self.inner.set(s);
    }
}

impl DataSink for LateDataSink {
    fn selection_changed(&self, sel: rbwayland::Selection, offer: Option<rbwayland::OfferInfo>) {
        if let Some(s) = self.inner.get() {
            s.selection_changed(sel, offer);
        }
    }
    fn source_cancelled(&self, sel: rbwayland::Selection, token: u64) {
        if let Some(s) = self.inner.get() {
            s.source_cancelled(sel, token);
        }
    }
    fn drag_enter(&self, task: i32, x: f32, y: f32, mimes: &[String]) -> bool {
        self.inner.get().is_some_and(|s| s.drag_enter(task, x, y, mimes))
    }
    fn drag_motion(&self, task: i32, x: f32, y: f32) {
        if let Some(s) = self.inner.get() {
            s.drag_motion(task, x, y);
        }
    }
    fn drag_leave(&self, task: i32) {
        if let Some(s) = self.inner.get() {
            s.drag_leave(task);
        }
    }
    fn dropped(&self, task: i32, x: f32, y: f32, data: Vec<(String, Vec<u8>)>) -> bool {
        self.inner.get().is_some_and(|s| s.dropped(task, x, y, data))
    }
}

// ---- files -----------------------------------------------------------------------------------------------------------------------

/// The shared directories and the clipboard's staging area.
pub struct Files {
    pub cfg: Arc<rbfiles::config::Config>,
    pub fs: Arc<rbfiles::fs::Fs>,
    stage_dir: PathBuf,
    staged: Mutex<Vec<PathBuf>>,
    counter: std::sync::atomic::AtomicU64,
}

const STAGED_KEEP: usize = 16;

impl Files {
    pub fn new(data: &str) -> Arc<Files> {
        let stage_dir = PathBuf::from(format!("{}/misc/rbfiles/clip", data.trim_end_matches('/')));
        let _ = std::fs::create_dir_all(&stage_dir);
        // old pictures of an earlier run are not kept
        if let Ok(rd) = std::fs::read_dir(&stage_dir) {
            for e in rd.flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let (cfg, log) = rbfiles::config::Config::load(Some(&stage_dir));
        for l in log {
            eprintln!("rbserver: files: {l}");
        }
        let cfg = Arc::new(cfg);
        Arc::new(Files { fs: Arc::new(rbfiles::fs::Fs::new((*cfg).clone())), cfg, stage_dir, staged: Mutex::new(vec![]), counter: Default::default() })
    }
}

impl UriMap for Files {
    fn to_linux(&self, uri: &str) -> Option<String> {
        rbfiles::uri::android_to_linux_uri(&self.cfg, uri)
    }
    fn to_android(&self, path: &str) -> Option<String> {
        rbfiles::uri::linux_path_to_android_uri(&self.cfg, path)
    }
}

impl Content for Files {
    /// Our own provider's URIs (documents and staged pictures) and `file:` URIs inside the shared directories; foreign providers are
    /// not read from the system server.
    fn read(&self, uri: &str, max: usize) -> Option<Vec<u8>> {
        use std::io::Read;
        let doc = if let Some(name) = uri.strip_prefix(&format!("content://{}/", rbfiles::uri::CLIP_AUTHORITY)) {
            format!("{}:{}", rbfiles::config::CLIP_ROOT, rbfiles::uri::decode(name.split(['?', '#']).next()?)?)
        } else if let Some(d) = rbfiles::uri::doc_id_of_uri(uri) {
            d
        } else if let Some(p) = uri.strip_prefix("file://") {
            rbfiles::uri::path_to_doc(&self.cfg, Path::new(&rbfiles::uri::decode(p)?))?
        } else {
            return None;
        };
        let f = self.fs.open(&doc, rbfiles::fs::Mode::Read).ok()?;
        let mut out = vec![];
        std::fs::File::from(f).take(max as u64 + 1).read_to_end(&mut out).ok()?;
        (out.len() <= max).then_some(out)
    }

    fn stage(&self, bytes: &[u8], mime: &str) -> Option<String> {
        let ext = match mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            _ => "bin",
        };
        // an unguessable name: the provider serves it to anyone who knows it
        let mut r = [0u8; 12];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read;
            let _ = f.read_exact(&mut r);
        }
        let n = self.counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("{}{n}.{ext}", r.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let path = self.stage_dir.join(&name);
        std::fs::write(&path, bytes).ok()?;
        let mut st = self.staged.lock().unwrap();
        st.push(path);
        while st.len() > STAGED_KEEP {
            let old = st.remove(0);
            let _ = std::fs::remove_file(old);
        }
        Some(format!("content://{}/{name}", rbfiles::uri::CLIP_AUTHORITY))
    }
}

// ---- the clipboard ---------------------------------------------------------------------------------------------------------------

/// `ClipData` -> the bridge's view.
pub fn clip_from_android(c: &ClipData) -> Clip {
    Clip {
        label: c.description.label.clone(),
        mime_types: c.description.mime_types().to_vec(),
        items: c.items.iter().map(|i| CItem { text: i.text.clone(), html: i.html_text.clone(), uri: i.uri.as_ref().map(|u| u.to_string()) }).collect(),
        sensitive: c.description.extras.as_ref().is_some_and(|e| e.get_bool(clip::EXTRA_IS_SENSITIVE)),
    }
}

/// The bridge's clip as a `ClipData`.
pub fn clip_to_android(c: &Clip) -> ClipData {
    let mimes: Vec<&str> = c.mime_types.iter().map(String::as_str).collect();
    let mut d = ClipDescription::new(c.label.as_deref(), &mimes);
    d.timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_millis() as i64).unwrap_or(0);
    ClipData::new(d, c.items.iter().map(|i| ClipItem { text: i.text.clone(), html_text: i.html.clone(), uri: i.uri.as_deref().map(Uri::parse), ..Default::default() }).collect())
}

struct MiscAndroid(Arc<MiscSystem>);

impl AndroidSide for MiscAndroid {
    fn set_clip(&self, clip: Clip) {
        if let Err(e) = self.0.set_clip_from_host(clip_to_android(&clip)) {
            eprintln!("rbserver: clipboard bridge: setting the Android clip failed: {e}");
        }
    }
    fn clear_clip(&self) {
        self.0.clear_clip_from_host();
    }
}

/// `miscface` tells the bridge about the clips apps set.
pub struct ClipGlue {
    pub bridge: Arc<Bridge>,
}

impl ClipObserver for ClipGlue {
    fn changed(&self, clip: Option<&ClipData>, _source: Option<&str>) {
        self.bridge.android_changed(clip.map(clip_from_android));
    }
}

/// `LinuxSide` over the compositor connection (created later than this glue: looked up at every call).
struct LinkSide(Arc<crate::waylandglue::WaylandLink>);

impl LinuxSide for LinkSide {
    fn publish(&self, token: u64, offers: Vec<clip::Offer>, primary: bool) {
        if let Some(h) = self.0.handle.get() {
            rbdesk::wayland_side::WaylandSide { data: h.data() }.publish(token, offers, primary);
        }
    }
    fn clear(&self) {
        if let Some(h) = self.0.handle.get() {
            rbdesk::wayland_side::WaylandSide { data: h.data() }.clear();
        }
    }
    fn read(&self, offer: u64, mime: &str, max: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        match self.0.handle.get() {
            Some(h) => rbdesk::wayland_side::WaylandSide { data: h.data() }.read(offer, mime, max, timeout),
            None => Err("no compositor".into()),
        }
    }
}

// ---- Linux handlers --------------------------------------------------------------------------------------------------------------

/// The registered Linux handlers and the way to start them.
pub struct Linux {
    handlers: Mutex<Vec<Handler>>,
    launcher: Arc<dyn LinuxLauncher>,
    files: Arc<Files>,
    /// the launches that failed, for diagnostics (`class: message`)
    pub failures: Mutex<Vec<String>>,
    pub launched: std::sync::atomic::AtomicU64,
}

impl Linux {
    fn handler_of(&self, class: &str) -> Option<Handler> {
        if class == linux::class_name_for(linux::PORTAL_HANDLER) {
            return Some(linux::portal_handler());
        }
        self.handlers.lock().unwrap().iter().find(|h| h.class_name() == class).cloned()
    }

    /// What an intent of an Android app asks of a Linux handler: the data URI, the shared stream(s) and text; Android `content://`
    /// URIs become files the Linux program can open (our own provider's documents: their real path; any other file shared with a
    /// non-file-system provider: copied into the share directory).
    pub fn request_of(&self, i: &Intent) -> LaunchRequest {
        let mut uris: Vec<String> = vec![];
        let mut push = |u: &Uri| {
            let s = u.to_string();
            let mapped = if s.starts_with("content://") || s.starts_with("file://") { self.files.to_linux(&s) } else { Some(s) };
            if let Some(m) = mapped {
                if !uris.contains(&m) {
                    uris.push(m);
                }
            }
        };
        if let Some(d) = &i.data {
            push(d);
        }
        if let Some(e) = &i.extras {
            match e.get("android.intent.extra.STREAM") {
                Some(BValue::Parcelable(p)) => {
                    if let Ok(u) = p.decode::<Uri>() {
                        push(&u);
                    }
                }
                Some(BValue::List(l)) => {
                    for v in l {
                        if let BValue::Parcelable(p) = v {
                            if let Ok(u) = p.decode::<Uri>() {
                                push(&u);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(c) = &i.clip_data {
            for it in &c.items {
                if let Some(u) = &it.uri {
                    push(u);
                }
            }
        }
        let text = i.extras.as_ref().and_then(|e| e.get_char_sequence("android.intent.extra.TEXT")).map(str::to_string);
        let subject = i.extras.as_ref().and_then(|e| e.get_char_sequence("android.intent.extra.SUBJECT")).map(str::to_string);
        LaunchRequest { uris, mime: i.mime_type.clone(), text, subject }
    }
}

struct LinuxStartHook(Arc<Linux>);

impl StartHook for LinuxStartHook {
    fn handle(&self, intent: &Intent, component: &rbtask::ComponentName, _caller_uid: i32) -> Option<i32> {
        if component.package != BRIDGE_PACKAGE {
            return None;
        }
        eprintln!("rbserver: linux bridge: start {}/{} action {:?} data {:?}", component.package, component.class, intent.action, intent.data.as_ref().map(|d| d.to_string()));
        let Some(h) = self.0.handler_of(&component.class) else { return Some(START_CLASS_NOT_FOUND) };
        let req = self.0.request_of(intent);
        if req.uris.is_empty() && req.text.is_none() {
            self.0.failures.lock().unwrap().push(format!("{}: nothing to open", h.id));
            return Some(START_ABORTED);
        }
        let me = self.0.clone();
        // never on a binder thread: the launch is a D-Bus round trip
        std::thread::Builder::new()
            .name("rbdesk-launch".into())
            .spawn(move || match me.launcher.launch(&h, &req) {
                Ok(()) => {
                    me.launched.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    eprintln!("rbserver: linux bridge: opened {:?} with {}", req.uris, h.id);
                }
                Err(e) => {
                    eprintln!("rbserver: linux bridge: launching {}: {e}", h.id);
                    me.failures.lock().unwrap().push(format!("{}: {e}", h.id));
                }
            })
            .ok();
        Some(0)
    }
}

// ---- drops of Linux drags ---------------------------------------------------------------------------------------------------------

/// `DragEvent.writeToParcel` of one event (`android.view.DragEvent`, Android 16).
pub fn drag_event_parcel(spec: &DragEventSpec, perms: Option<&SpIBinder>) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindow");
    p.write_i32(1); // the DragEvent is a non-null typed object
    p.write_i32(spec.action);
    p.write_f32(spec.x);
    p.write_f32(spec.y);
    p.write_f32(0.0); // offsetX
    p.write_f32(0.0); // offsetY
    p.write_i32(0); // displayId
    p.write_i32(0); // flags
    p.write_i32(spec.result as i32);
    match &spec.clip {
        Some(c) => {
            p.write_i32(1);
            rbbinder::parcelable::Parcelable::write_to_parcel(&clip_to_android(c), &mut p);
        }
        None => p.write_i32(0),
    }
    match &spec.description {
        Some(mimes) => {
            p.write_i32(1);
            let m: Vec<&str> = mimes.iter().map(String::as_str).collect();
            rbbinder::parcelable::Parcelable::write_to_parcel(&ClipDescription::new(None, &m), &mut p);
        }
        None => p.write_i32(0),
    }
    p.write_i32(0); // no drag surface
    match perms {
        Some(b) => {
            p.write_i32(1);
            p.write_strong_binder(Some(b));
        }
        None => p.write_i32(0),
    }
    p
}

/// `IWindow.dispatchDragEvent` is transaction 12.
const DISPATCH_DRAG_EVENT: u32 = 12;

struct ActiveDrag {
    session: Session,
    window: SpIBinder,
    /// the frame origin of the window (events are in window coordinates)
    origin: (i32, i32),
}

pub struct DragGlue {
    window: WindowService,
    active: Mutex<HashMap<i32, ActiveDrag>>,
    /// a drop waiting for `reportDropResult`: window binder id -> the answer
    waiting: Mutex<Vec<(SpIBinder, std::sync::mpsc::Sender<bool>)>>,
    files: Arc<Files>,
    grant: Arc<dyn Fn(&str, &Uri) + Send + Sync>,
    package_of_window: Arc<dyn Fn(i32) -> Option<String> + Send + Sync>,
    pub events_sent: std::sync::atomic::AtomicU64,
}

impl DragGlue {
    pub fn new(window: WindowService, files: Arc<Files>, grant: Arc<dyn Fn(&str, &Uri) + Send + Sync>, package_of_task: Arc<dyn Fn(i32) -> Option<String> + Send + Sync>) -> Arc<DragGlue> {
        let g = Arc::new(DragGlue { window, active: Mutex::new(HashMap::new()), waiting: Mutex::new(vec![]), files, grant, package_of_window: package_of_task, events_sent: Default::default() });
        let w = Arc::downgrade(&g);
        let _ = rbsvc_window::DROP_RESULT_HOOK.set(Arc::new(move |window: &SpIBinder, consumed: bool| {
            if let Some(g) = w.upgrade() {
                g.drop_result(window, consumed);
            }
        }));
        g
    }

    fn drop_result(&self, window: &SpIBinder, consumed: bool) {
        let mut w = self.waiting.lock().unwrap();
        if let Some(i) = w.iter().position(|(b, _)| b.ptr_eq(window)) {
            let (_, tx) = w.remove(i);
            let _ = tx.send(consumed);
        }
    }

    /// The top-most visible window of the task, with the origin of its frame.
    fn window_of(&self, task: i32) -> Option<(SpIBinder, (i32, i32))> {
        let id = self.window.with_wm(|wm| {
            wm.windows_top_to_bottom(0).into_iter().filter_map(|w| wm.window_info(w)).find(|i| i.task.is_some_and(|t| t.0 == task) && i.view_visibility == 0 && i.layer_shown).map(|i| (i.id, (i.frame.left, i.frame.top)))
        })?;
        Some((self.window.window_binder(id.0)?, id.1))
    }

    fn send(&self, window: &SpIBinder, specs: &[DragEventSpec], origin: (i32, i32), perms: Option<&SpIBinder>) {
        for s in specs {
            let mut s = s.clone();
            // window coordinates: the content pixels of the task minus the window's own origin
            s.x -= origin.0 as f32;
            s.y -= origin.1 as f32;
            let p = drag_event_parcel(&s, perms);
            let _ = window.transact(DISPATCH_DRAG_EVENT, &p, FLAG_ONEWAY);
            self.events_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl DropTarget for DragGlue {
    fn enter(&self, task: i32, x: f32, y: f32, mimes: &[String]) -> bool {
        let Some((window, origin)) = self.window_of(task) else { return false };
        let mut s = Session::default();
        let specs = s.enter(x, y, mimes);
        self.send(&window, &specs, origin, None);
        self.active.lock().unwrap().insert(task, ActiveDrag { session: s, window, origin });
        true
    }

    fn motion(&self, task: i32, x: f32, y: f32) {
        let mut a = self.active.lock().unwrap();
        if let Some(d) = a.get_mut(&task) {
            let specs = d.session.motion(x, y);
            let (w, o) = (d.window.clone(), d.origin);
            drop(a);
            self.send(&w, &specs, o, None);
        }
    }

    fn leave(&self, task: i32) {
        let d = self.active.lock().unwrap().remove(&task);
        if let Some(mut d) = d {
            let specs = d.session.leave();
            self.send(&d.window, &specs, d.origin, None);
        }
    }

    fn dropped(&self, task: i32, x: f32, y: f32, payload: Payload) -> bool {
        let (window, origin, specs) = {
            let mut a = self.active.lock().unwrap();
            let Some(d) = a.get_mut(&task) else { return false };
            let specs = d.session.drop_data(x, y, payload.clone());
            (d.window.clone(), d.origin, specs)
        };
        // the dropped files are readable by the app that takes the drop (the drag's own permission grants, `DragAndDropPermissions`)
        if let (Payload::Uris(us), Some(pkg)) = (&payload, (self.package_of_window)(task)) {
            for u in us {
                if u.starts_with("content://") {
                    (self.grant)(&pkg, &Uri::parse(u));
                }
            }
        }
        let perms = SpIBinder::new_local(FnService { descriptor: "android.view.IDragAndDropPermissions".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        let (tx, rx) = std::sync::mpsc::channel();
        self.waiting.lock().unwrap().push((window.clone(), tx));
        self.send(&window, &specs, origin, Some(&perms));
        let consumed = rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
        self.waiting.lock().unwrap().retain(|(b, _)| !b.ptr_eq(&window));
        let end = self.active.lock().unwrap().get_mut(&task).map(|d| d.session.result(consumed)).unwrap_or_default();
        self.send(&window, &end, origin, None);
        self.active.lock().unwrap().remove(&task);
        consumed
    }
}

/// The package whose provider serves our documents and pictures: the OWNER of every URI we hand out.
pub const FILES_PACKAGE: &str = "com.rubisco.files";

/// `grantUriPermission(pkg, uri, READ)`: the app may read that one URI. The grantor is the provider's own uid (`owner_uid`): the system
/// cannot issue grants directly (`UriGrantsManagerService.checkGrantUriPermissionUnlocked`: "For security reasons, the system cannot issue
/// grants directly"), the owner of a `grantUriPermissions` provider can.
pub fn grant_read(grants: &rbpi::svc::UriGrantsService, owner_uid: i32, pkg: &str, uri: &Uri) {
    let mut i = Intent::with_action("android.intent.action.VIEW");
    i.data = Some(uri.clone());
    i.flags = 1; // FLAG_GRANT_READ_URI_PERMISSION
    match grants.check_grant_from_intent(Some(&i), owner_uid, pkg, 0, None, None) {
        Ok(needed) => {
            if needed.is_none() {
                log(format!("granting {uri} to {pkg}: nothing to grant (the provider is not known, or the grant is not allowed)"));
            }
            grants.grant_unchecked_from_intent(needed.as_ref(), None)
        }
        Err(e) => log(format!("granting {uri} to {pkg}: {e:?}")),
    }
}

// ---- URI grants of intents ------------------------------------------------------------------------------------------------------

/// `FLAG_GRANT_READ_URI_PERMISSION` / `FLAG_GRANT_WRITE_URI_PERMISSION` on an intent that starts an activity or is its result: what the file picker (the picked
/// document), a Linux file handed over by `rbandroid open` and every app that shares a `content://` URI with a start need. AOSP does it in `ActivityStarter` and
/// `ActivityRecord.sendResult`; here the task service calls this hook at the same places.
pub struct IntentGrants {
    pub grants: rbpi::svc::UriGrantsService,
    pub pkgs: Arc<Pkgs>,
}

fn is_system_caller(uid: i32) -> bool {
    matches!(uid, 0 | 1000 | 2000)
}

/// The content URIs an intent carries (data and clip items; the callers of `startActivity` copy `EXTRA_STREAM` into the clip).
fn intent_uris(i: &Intent) -> Vec<Uri> {
    let mut v: Vec<Uri> = i.data.iter().cloned().collect();
    if let Some(c) = &i.clip_data {
        v.extend(c.items.iter().filter_map(|it| it.uri.clone()));
    }
    v.retain(|u| u.scheme().as_deref() == Some("content"));
    v
}

impl IntentGrants {
    /// The provider's own app issues the grant of each content URI of `intent` (as for the clipboard and drops).
    fn grant_as_provider(&self, intent: &Intent, to_package: &str, user: i32) {
        for u in intent_uris(intent) {
            let Some(auth) = u.authority() else { continue };
            let Some(p) = rbsvc_am::PackageQuery::resolve_provider(&*self.pkgs, &auth, user) else {
                log(format!("grant of {u} to {to_package}: no provider for {auth}"));
                continue;
            };
            let mut one = Intent::with_action("android.intent.action.VIEW");
            one.data = Some(u.clone());
            one.flags = intent.flags & 0x3;
            match self.grants.check_grant_from_intent(Some(&one), p.component.application_info.uid, to_package, user, None, None) {
                Ok(Some(needed)) => self.grants.grant_unchecked_from_intent(Some(&needed), None),
                Ok(None) => log(format!("grant of {u} to {to_package}: nothing to grant (the provider does not allow grants?)")),
                Err(e) => log(format!("grant of {u} to {to_package}: {e:?}")),
            }
        }
    }
}

impl UriGrantHook for IntentGrants {
    fn grant(&self, intent: &Intent, from_uid: i32, to_package: &str, user: i32) {
        if intent_uris(intent).is_empty() {
            return;
        }
        // "For security reasons, the system cannot issue grants directly": the shell and the system hand over documents (`rbandroid open`, the Linux
        // bridge), the provider's own app issues the grant
        if is_system_caller(from_uid) {
            return self.grant_as_provider(intent, to_package, user);
        }
        match self.grants.check_grant_from_intent(Some(intent), from_uid, to_package, user, None, None) {
            Ok(needed) => self.grants.grant_unchecked_from_intent(needed.as_ref(), None),
            Err(e) => log(format!("grant to {to_package} from uid {from_uid}: {e:?}")),
        }
    }
}

// ---- the whole --------------------------------------------------------------------------------------------------------------------

pub struct Ctx {
    pub data: String,
    pub pkgs: Arc<Pkgs>,
    pub task: TaskService,
    pub window: WindowService,
    pub wl: Option<Arc<crate::waylandglue::WaylandLink>>,
    /// `<prefix><package>` is the app's `.desktop` id
    pub app_id_prefix: String,
    pub uri_grants: rbpi::svc::UriGrantsService,
    pub verbose: bool,
}

/// Everything the bridges keep alive.
pub struct Desk {
    pub files: Arc<Files>,
    pub linux: Arc<Linux>,
    pub bridge: Option<Arc<Bridge>>,
    pub drag: Option<Arc<DragGlue>>,
    _server: Option<rbfiles::server::Server>,
}

fn log(m: String) {
    eprintln!("rbserver: bridges: {m}");
}

/// Starts the bridges (after the package scan, the window and task services and the misc faces exist).
pub fn start(ctx: Ctx) -> Option<Arc<Desk>> {
    if off("RB_DESK") {
        log("off (RB_DESK=0)".into());
        return None;
    }
    let data = ctx.data.trim_end_matches('/').to_string();
    let misc = miscface::misc_system()?;
    let files = Files::new(&data);
    let bus_addr = session_bus_address();

    // ---- files: the daemon the com.rubisco.files provider talks to
    let mut server = None;
    if !off("RB_FILES") {
        let sock = std::env::var_os("RB_FILES_SOCKET").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("{data}/misc/rbfiles/rbfiles.sock")));
        if let Some(d) = sock.parent() {
            let _ = std::fs::create_dir_all(d);
            // SAFETY: chmod of a directory we made.
            unsafe { libc::chmod(std::ffi::CString::new(d.as_os_str().as_encoded_bytes()).unwrap().as_ptr(), 0o711) };
        }
        let pkgs = ctx.pkgs.clone();
        let auth: rbfiles::server::Auth = Arc::new(move |uid| uid == 0 || uid == 1000 || pkgs.app_info("com.rubisco.files", 0).is_some_and(|a| a.uid as u32 == uid));
        match rbfiles::server::Server::start(&sock, files.fs.clone(), auth) {
            Ok(s) => {
                log(format!("files: {} ({} directories: {})", sock.display(), files.cfg.roots.iter().filter(|r| !r.hidden).count(), files.cfg.roots.iter().filter(|r| !r.hidden).map(|r| format!("{}={}{}", r.id, r.path.display(), if r.writable { ":rw" } else { ":ro" })).collect::<Vec<_>>().join(",")));
                server = Some(s);
            }
            Err(e) => log(format!("files: {}: {e}", sock.display())),
        }
    }

    // ---- Linux handlers: the launcher, the start hook, the rescans
    let launcher: Arc<dyn LinuxLauncher> = if let Some(d) = std::env::var_os("RB_LINUX_LAUNCH_DIR").filter(|d| !d.is_empty()) {
        Arc::new(rbdesk::fake::DirLauncher::new(Path::new(&d)))
    } else if let Some(a) = &bus_addr {
        let mut cfg = BusConfig::with_address(a);
        cfg.label = "linux-launcher".into();
        Arc::new(DbusLauncher::new(Bus::connect(cfg)))
    } else {
        struct NoBus;
        impl LinuxLauncher for NoBus {
            fn launch(&self, _h: &Handler, _r: &LaunchRequest) -> Result<(), linux::LaunchError> {
                Err(linux::LaunchError::NoLauncher("no session bus (RB_DESK_BUS / DBUS_SESSION_BUS_ADDRESS)".into()))
            }
        }
        Arc::new(NoBus)
    };
    let hs = linux::scan(&linux::ScanOptions::default());
    let lx = Arc::new(Linux { handlers: Mutex::new(hs), launcher, files: files.clone(), failures: Mutex::new(vec![]), launched: Default::default() });
    // grants of the intents of starts and results (the picker's result, `rbandroid open`, content shared between apps)
    ctx.task.set_uri_grant_hook(Arc::new(IntentGrants { grants: ctx.uri_grants.clone(), pkgs: ctx.pkgs.clone() }));
    if bridge_enabled() {
        ctx.task.set_start_hook(Arc::new(LinuxStartHook(lx.clone())));
        // handlers come and go with the desktop's applications: rescan, and the package manager sees a package update
        let (lx2, shared, dir, part) = (lx.clone(), ctx.pkgs.pm.clone(), bridge_dir(&data), bridge_partition(&data));
        std::thread::Builder::new()
            .name("rbdesk-handlers".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(std::env::var("RB_LINUX_RESCAN_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20)));
                rescan(&lx2, &shared, &dir, &part);
            })
            .ok();
    }

    // ---- roles: the user's choices are written back
    {
        let dir = Roles::dir_from_env();
        let roles = Mutex::new(Roles::load(&dir).0);
        misc.set_role_observer(Arc::new(move |role: &str, holders: &[String]| {
            let h = match holders.first() {
                None => Holder::None,
                Some(p) if p == BRIDGE_PACKAGE => Holder::Linux,
                Some(p) => Holder::Package(p.clone()),
            };
            if let Err(e) = roles.lock().unwrap().record(&dir, role, h) {
                log(format!("roles: {e}"));
            }
        }));
    }

    // ---- clipboard
    let mut bridge = None;
    let ccfg = clip::Config::from_env();
    if ccfg.direction != clip::Direction::Off && !off("RB_DESK") {
        let slot: Arc<OnceLock<Arc<Bridge>>> = Arc::new(OnceLock::new());
        let side: Option<Arc<dyn LinuxSide>> = if let Some(d) = std::env::var_os("RB_CLIP_FAKE_DIR").filter(|d| !d.is_empty()) {
            Some(rbdesk::fake::DirLinuxSide::start(Path::new(&d), slot.clone()))
        } else {
            ctx.wl.as_ref().map(|l| Arc::new(LinkSide(l.clone())) as Arc<dyn LinuxSide>)
        };
        if let Some(side) = side {
            let b = Arc::new(Bridge::start(ccfg, side, Arc::new(MiscAndroid(misc.clone())), files.clone(), files.clone()));
            let _ = slot.set(b.clone());
            misc.set_clip_observer(Arc::new(ClipGlue { bridge: b.clone() }));
            // whoever reads a clip with our provider's URIs in it may read those documents / pictures (`ClipboardService.grantUriLocked`)
            let (grants, pk) = (ctx.uri_grants.clone(), ctx.pkgs.clone());
            misc.set_clip_grant(Arc::new(move |clip: &ClipData, pkg: &str| {
                let Some(owner) = pk.app_info(FILES_PACKAGE, 0).map(|a| a.uid) else { return };
                for it in &clip.items {
                    if let Some(u) = &it.uri {
                        let s = u.to_string();
                        if s.starts_with(&format!("content://{}/", rbfiles::uri::AUTHORITY)) || s.starts_with(&format!("content://{}/", rbfiles::uri::CLIP_AUTHORITY)) {
                            grant_read(&grants, owner, pkg, u);
                        }
                    }
                }
            }));
            bridge = Some(b);
            log("clipboard bridge on".into());
        }
    }

    // ---- drops (Wayland drags onto Android windows)
    let mut drag = None;
    if let Some(wl) = &ctx.wl {
        let pkgs = ctx.pkgs.clone();
        let task = ctx.task.clone();
        let grants = ctx.uri_grants.clone();
        let g = DragGlue::new(
            ctx.window.clone(),
            files.clone(),
            Arc::new(move |pkg: &str, uri: &Uri| {
                // the owner of our documents is the system: the app that takes the drop may read them (and nothing else)
                if let (Some(_), Some(owner)) = (pkgs.app_info(pkg, 0), pkgs.app_info(FILES_PACKAGE, 0).map(|a| a.uid)) {
                    grant_read(&grants, owner, pkg, uri);
                }
            }),
            Arc::new(move |t| task.task_root_component(t).map(|(p, _)| p)),
        );
        let sink = Arc::new(WaylandSink { bridge: Arc::new({
            let s: OnceLock<Arc<Bridge>> = OnceLock::new();
            if let Some(b) = &bridge {
                let _ = s.set(b.clone());
            }
            s
        }), target: Some(g.clone() as Arc<dyn DropTarget>), map: files.clone() });
        wl.data.set(sink);
        drag = Some(g);
    }

    // ---- media sessions as MPRIS players
    if !off("RB_DESK") && !off("RB_MPRIS") {
        if let Some(addr) = bus_addr.clone() {
            let (pkgs, prefix) = (ctx.pkgs.clone(), ctx.app_id_prefix.clone());
            let locale = rbshell::ShellConfig::default().locale_tag();
            let task = ctx.task.clone();
            crate::mediaface::enable_mpris(crate::mediaface::MprisCfg {
                address: Some(addr),
                // The label comes out of the APK (zip + binary manifest + resources: ~400 ms for YouTube) and every `ISession.setPlaybackState` /
                // `setMetadata` asks for it ON THE BINDER THREAD the app's main thread waits for: a video feed updating its session while scrolling
                // stalled the app for 0.4 s per call ("Skipped 50 frames"). Cached per (package, source dir): an update changes the directory.
                identity: Arc::new({
                    let cache: std::sync::Mutex<std::collections::HashMap<(String, String), String>> = Default::default();
                    move |p: &str| {
                        let dir = pkgs.app_info(p, 0).and_then(|a| a.source_dir);
                        let key = (p.to_string(), dir.clone().unwrap_or_default());
                        let cached = cache.lock().unwrap().get(&key).cloned();
                        let label = match cached {
                            Some(l) => l,
                            None => {
                                let l = dir.and_then(|d| rbshell::desktop::activity_label(Path::new(&d), "", &locale)).unwrap_or_else(|| p.to_string());
                                cache.lock().unwrap().insert(key, l.clone());
                                l
                            }
                        };
                        (label, format!("{prefix}{p}"))
                    }
                }),
                raise: Arc::new(move |p: &str| {
                    let _ = task.start_activity_as_shell(&rbshell::rbam::launcher_intent(p), 0);
                }),
                clock: Arc::new(|| miscface::boottime_ms()),
            });
            log("media sessions are MPRIS players on the session bus".into());
        }
    }
    Some(Arc::new(Desk { files, linux: lx, bridge, drag, _server: server }))
}

/// Rescans the desktop's applications; a changed list is written and the package manager rescans the partition.
fn rescan(lx: &Arc<Linux>, shared: &Arc<Shared>, dir: &Path, part: &ScanPartition) {
    let hs = linux::scan(&linux::ScanOptions::default());
    if *lx.handlers.lock().unwrap() == hs {
        return;
    }
    match linux::write_handlers(dir, &hs) {
        Ok(true) => {
            let n = hs.len();
            *lx.handlers.lock().unwrap() = hs;
            let rep = shared.with_pm(|pm| pm.scan_partition(part));
            log(format!("linux handlers changed ({n}): package scan {} parsed, failures {:?}", rep.parsed, rep.failures));
        }
        Ok(false) => *lx.handlers.lock().unwrap() = hs,
        Err(e) => log(format!("linux handlers: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_intent::{Bundle, PersistableBundle};

    #[test]
    fn clips_convert_both_ways_and_the_sensitive_flag_is_read() {
        let mut d = ClipDescription::new(Some("pw"), &["text/plain"]);
        let mut ex = PersistableBundle::new();
        ex.put_bool(clip::EXTRA_IS_SENSITIVE, true);
        d.extras = Some(ex);
        let c = ClipData::new(d, vec![ClipItem { text: Some("secret".into()), html_text: Some("<b>secret</b>".into()), uri: Some(Uri::parse("https://x.org/")), ..Default::default() }]);
        let b = clip_from_android(&c);
        assert!(b.sensitive);
        assert_eq!((b.items[0].text.as_deref(), b.items[0].html.as_deref(), b.items[0].uri.as_deref()), (Some("secret"), Some("<b>secret</b>"), Some("https://x.org/")));
        let back = clip_to_android(&Clip { label: Some("l".into()), mime_types: vec!["text/uri-list".into()], items: vec![CItem { uri: Some("content://a/b".into()), ..Default::default() }], sensitive: false });
        assert_eq!(back.items[0].uri.as_ref().unwrap().to_string(), "content://a/b");
        assert_eq!(back.description.mime_types(), ["text/uri-list"]);
        assert!(!clip_from_android(&back).sensitive);
        let _ = Bundle::new();
    }

    #[test]
    fn the_drag_event_parcel_has_the_documented_layout() {
        let spec = DragEventSpec { action: rbdesk::dnd::ACTION_DROP, x: 3.0, y: 4.0, clip: Some(Clip::text("l", "dropped")), description: Some(vec!["text/plain".into()]), result: false };
        let mut p = drag_event_parcel(&spec, None);
        p.set_data_position(0).unwrap();
        assert!(p.enforce_interface("android.view.IWindow"));
        assert_eq!(p.read_i32().unwrap(), 1, "non-null typed object");
        assert_eq!((p.read_i32().unwrap(), p.read_f32().unwrap(), p.read_f32().unwrap()), (3, 3.0, 4.0));
        p.read_f32().unwrap();
        p.read_f32().unwrap();
        assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap(), p.read_i32().unwrap()), (0, 0, 0), "display, flags, result");
        assert_eq!(p.read_i32().unwrap(), 1, "clip data present");
        let c = ClipData::read_checked(&mut p).unwrap();
        assert_eq!(c.items[0].text.as_deref(), Some("dropped"));
        assert_eq!(p.read_i32().unwrap(), 1, "description present");
        let d = ClipDescription::read_checked(&mut p).unwrap();
        assert_eq!(d.mime_types(), ["text/plain"]);
        assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (0, 0), "no surface, no permissions");
        assert_eq!(p.data_avail(), 0);
    }

    /// The grant a reader of a clip / the app that takes a drop gets for our provider's documents: after `grant_read` the package may read exactly that URI
    /// (the provider itself requires `MANAGE_DOCUMENTS`, so without the grant `openInputStream` is a SecurityException).
    #[test]
    fn grant_read_lets_the_reader_open_the_document_and_nothing_else() {
        use rbpi::core::uri::{GrantUri, ProviderInfo};
        use rbpi::svc::fakes::FakeUriEnv;
        let env = Arc::new(FakeUriEnv::new());
        env.add_package("com.rubisco.files", 10_200);
        env.add_package("com.example.reader", 10_300);
        env.add_provider(ProviderInfo {
            authority: "com.rubisco.files.documents".into(),
            package: "com.rubisco.files".into(),
            name: "com.rubisco.files.RbFilesProvider".into(),
            uid: 10_200,
            exported: true,
            grant_uri_permissions: true,
            read_permission: Some("android.permission.MANAGE_DOCUMENTS".into()),
            write_permission: Some("android.permission.MANAGE_DOCUMENTS".into()),
            ..Default::default()
        });
        let svc = rbpi::svc::UriGrantsService::new(env, None);
        let doc = Uri::parse("content://com.rubisco.files.documents/document/documents%3Ahello.txt");
        let other = Uri::parse("content://com.rubisco.files.documents/document/documents%3Asecret.txt");
        assert_eq!(svc.check_uri_permission(&GrantUri::new(0, doc.clone(), 1), 10_300, 1, true), Ok(false));
        grant_read(&svc, 10_200, "com.example.reader", &doc);
        assert_eq!(svc.check_uri_permission(&GrantUri::new(0, doc.clone(), 1), 10_300, 1, true), Ok(true), "the reader may open the document it was handed");
        assert_eq!(svc.check_uri_permission(&GrantUri::new(0, other, 1), 10_300, 1, true), Ok(false), "and no other");
        assert_eq!(svc.check_uri_permission(&GrantUri::new(0, doc, 1), 10_301, 1, true), Ok(false), "another app has no access");
    }

    #[test]
    fn intents_become_launch_requests() {
        let files = Files::new(&std::env::temp_dir().join(format!("rbserver-bridge-{}", std::process::id())).to_string_lossy());
        let lx = Linux { handlers: Mutex::new(vec![]), launcher: Arc::new(rbdesk::fake::DirLauncher::new(&std::env::temp_dir().join(format!("rbserver-bridge-l-{}", std::process::id())))), files, failures: Mutex::new(vec![]), launched: Default::default() };
        let mut i = Intent::with_action("android.intent.action.VIEW");
        i.data = Some(Uri::parse("https://example.org/a"));
        i.mime_type = Some("text/html".into());
        let r = lx.request_of(&i);
        assert_eq!((r.uris.as_slice(), r.mime.as_deref()), (&["https://example.org/a".to_string()][..], Some("text/html")));
        let mut s = Intent::with_action("android.intent.action.SEND");
        let mut e = Bundle::new();
        e.put_char_sequence("android.intent.extra.TEXT", "hello");
        e.put_char_sequence("android.intent.extra.SUBJECT", "subj");
        s.extras = Some(e);
        let r = lx.request_of(&s);
        assert!(r.uris.is_empty());
        assert_eq!((r.text.as_deref(), r.subject.as_deref()), (Some("hello"), Some("subj")));
    }
}
