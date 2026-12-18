//! The clipboard against a REAL compositor: a private headless sway (never the user's display).
//!
//!   tools/host/desk-test.sh        starts the private sway (android/work/wltools-cb) and runs this test with RB_SWAY_SOCK set
//!
//! Without `RB_SWAY_SOCK` every test here returns at once (they cannot fail on a machine without the tools).
//! Other Wayland clients are `wl-copy` / `wl-paste` (wl-clipboard).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rbdesk::clip::{AndroidSide, Bridge, Clip, Config, Content, FakeSides, NoContent, NoFiles, UriMap};
use rbdesk::wayland_side::{WaylandSide, WaylandSink};
use rbwayland::{DataCaps, DataMode, DataSink, Handle, OfferInfo, Selection, StaticSource, WindowRegistry};

fn sock() -> Option<PathBuf> {
    std::env::var_os("RB_SWAY_SOCK").map(PathBuf::from)
}

macro_rules! need_sway {
    () => {
        match sock() {
            Some(s) => s,
            None => {
                eprintln!("RB_SWAY_SOCK not set: skipped");
                return;
            }
        }
    };
}

/// One compositor test at a time (they share the seat's selection).
fn lock() -> std::sync::MutexGuard<'static, ()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Events {
    selections: Mutex<Vec<(Selection, Option<OfferInfo>)>>,
    cancelled: Mutex<Vec<(Selection, u64)>>,
}

struct Sink(Arc<Events>);
impl DataSink for Sink {
    fn selection_changed(&self, sel: Selection, offer: Option<OfferInfo>) {
        self.0.selections.lock().unwrap().push((sel, offer));
    }
    fn source_cancelled(&self, sel: Selection, token: u64) {
        self.0.cancelled.lock().unwrap().push((sel, token));
    }
}

fn start_with(sock: &PathBuf, sink: Arc<dyn DataSink>) -> Handle {
    let (host, link) = rbwayland::channel().unwrap();
    let sf = rbsf::service::SurfaceFlinger::new(rbsf::service::ServerConfig::default(), Box::new(host));
    let mut deps = rbwayland::Deps::new(Arc::new(sf), WindowRegistry::new());
    deps.data = Some(sink);
    let h = link.spawn(rbwayland::Config::default().with_socket(sock.clone()), deps).unwrap();
    let up = h.wait_status(rbwayland::Status::Up, Duration::from_secs(5));
    assert!(up, "connected to sway (status {:?})", h.status());
    h
}

fn wl(sock: &PathBuf, prog: &str, args: &[&str]) -> std::process::Output {
    Command::new(prog).args(args).env("WAYLAND_DISPLAY", sock).env_remove("XDG_RUNTIME_DIR").stdin(Stdio::null()).output().unwrap_or_else(|e| panic!("{prog}: {e}"))
}

fn wl_copy(sock: &PathBuf, args: &[&str]) {
    // wl-copy forks into the background to serve the selection; its stdout/stderr must not be pipes we wait on
    let st = Command::new("wl-copy").args(args).env("WAYLAND_DISPLAY", sock).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    assert!(st.success());
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_data_control_device_is_used_and_primary_is_there() {
    let sock = need_sway!();
    let _g = lock();
    let ev = Arc::new(Events::default());
    let h = start_with(&sock, Arc::new(Sink(ev)));
    let caps = wait("caps", || Some(h.data().data_caps()).filter(|c| c.mode != DataMode::None));
    assert!(matches!(caps.mode, DataMode::ExtControl | DataMode::WlrControl), "sway offers data control: {caps:?}");
    assert!(caps.primary && caps.dnd, "{caps:?}");
    let _ = DataCaps::default();
}

#[test]
fn another_clients_selection_is_seen_and_read() {
    let sock = need_sway!();
    let _g = lock();
    let ev = Arc::new(Events::default());
    let h = start_with(&sock, Arc::new(Sink(ev.clone())));
    wait("caps", || Some(()).filter(|_| h.data().data_caps().mode != DataMode::None));
    wl_copy(&sock, &["--type", "text/plain;charset=utf-8", "héllo from wl-copy"]);
    let offer = wait("the selection event", || ev.selections.lock().unwrap().iter().rev().find_map(|(s, o)| (*s == Selection::Clipboard).then(|| o.clone()).flatten()));
    assert!(offer.mimes.iter().any(|m| m == "text/plain;charset=utf-8"), "{:?}", offer.mimes);
    assert!(!offer.own);
    let got = h.data().read_offer(offer.oid, "text/plain;charset=utf-8", 1 << 20, Duration::from_secs(5)).unwrap();
    assert_eq!(String::from_utf8(got).unwrap(), "héllo from wl-copy");
    // a type it does not offer
    assert!(h.data().read_offer(offer.oid, "image/png", 1 << 20, Duration::from_secs(2)).is_err());
    // the size limit
    wl_copy(&sock, &["--type", "text/plain", &"x".repeat(5000)]);
    let o2 = wait("the second selection", || ev.selections.lock().unwrap().iter().rev().find_map(|(_, o)| o.clone()).filter(|o| o.oid != offer.oid));
    assert_eq!(h.data().read_offer(o2.oid, "text/plain", 100, Duration::from_secs(5)), Err(rbwayland::ReadError::TooBig));
    // the first offer is no longer current
    assert!(h.data().read_offer(offer.oid, "text/plain;charset=utf-8", 100, Duration::from_secs(2)).is_err());
}

#[test]
fn our_selection_is_pasted_by_another_client_and_cancelled_by_the_next_copy() {
    let sock = need_sway!();
    let _g = lock();
    let ev = Arc::new(Events::default());
    let h = start_with(&sock, Arc::new(Sink(ev.clone())));
    wait("caps", || Some(()).filter(|_| h.data().data_caps().mode != DataMode::None));
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    h.data().set_selection(Selection::Clipboard, 42, Arc::new(StaticSource(vec![("text/plain".into(), b"from android".to_vec()), ("application/x-big".into(), big.clone())])));
    // paste: wl-paste reads with its own connection
    let out = wait("wl-paste to see our selection", || {
        let o = wl(&sock, "wl-paste", &["--no-newline", "--type", "text/plain"]);
        (o.status.success() && !o.stdout.is_empty()).then_some(o.stdout)
    });
    assert_eq!(out, b"from android");
    let o = wl(&sock, "wl-paste", &["--no-newline", "--type", "application/x-big"]);
    assert_eq!(o.stdout, big, "a payload larger than a pipe buffer arrives whole");
    let types = String::from_utf8(wl(&sock, "wl-paste", &["--list-types"]).stdout).unwrap();
    assert!(types.contains("x-rubisco.rbandroid.token.42"), "the marker type is offered: {types}");
    // somebody else copies: our source is cancelled
    wl_copy(&sock, &["--type", "text/plain", "other"]);
    wait("the cancel", || ev.cancelled.lock().unwrap().iter().any(|(s, t)| *s == Selection::Clipboard && *t == 42).then_some(()));
    // clearing when it is not ours does nothing, clearing ours empties the clipboard
    h.data().set_selection(Selection::Clipboard, 43, Arc::new(StaticSource(vec![("text/plain".into(), b"two".to_vec())])));
    wait("our second selection", || (wl(&sock, "wl-paste", &["--no-newline"]).stdout == b"two").then_some(()));
    h.data().clear_selection(Selection::Clipboard);
    wait("an empty clipboard", || (!wl(&sock, "wl-paste", &["--no-newline"]).status.success()).then_some(()));
}

#[test]
fn the_primary_selection_works_both_ways() {
    let sock = need_sway!();
    let _g = lock();
    let ev = Arc::new(Events::default());
    let h = start_with(&sock, Arc::new(Sink(ev.clone())));
    wait("caps", || Some(()).filter(|_| h.data().data_caps().primary));
    wl_copy(&sock, &["--primary", "--type", "text/plain", "primary text"]);
    let offer = wait("the primary event", || ev.selections.lock().unwrap().iter().rev().find_map(|(s, o)| (*s == Selection::Primary).then(|| o.clone()).flatten()));
    assert_eq!(h.data().read_offer(offer.oid, "text/plain", 1000, Duration::from_secs(5)).unwrap(), b"primary text");
    h.data().set_selection(Selection::Primary, 7, Arc::new(StaticSource(vec![("text/plain".into(), b"ours".to_vec())])));
    wait("primary paste", || (wl(&sock, "wl-paste", &["--primary", "--no-newline"]).stdout == b"ours").then_some(()));
    h.data().clear_selection(Selection::Primary);
}

struct Files;
impl UriMap for Files {
    fn to_linux(&self, _: &str) -> Option<String> {
        None
    }
    fn to_android(&self, p: &str) -> Option<String> {
        p.strip_prefix("/home/u/").map(|r| format!("content://files/{r}"))
    }
}

/// The whole bridge: Android clip -> sway -> wl-paste, wl-copy -> sway -> Android clip, echoes and sensitive clips.
#[test]
fn the_bridge_end_to_end() {
    let sock = need_sway!();
    let _g = lock();
    let bridge: Arc<OnceLock<Arc<Bridge>>> = Arc::new(OnceLock::new());
    let sink = Arc::new(WaylandSink { bridge: bridge.clone(), target: None, map: Arc::new(NoFiles) });
    let h = start_with(&sock, sink);
    wait("caps", || Some(()).filter(|_| h.data().data_caps().mode != DataMode::None));
    let fake = Arc::new(FakeSides::default());
    let b = Arc::new(Bridge::start(Config::default(), Arc::new(WaylandSide { data: h.data() }), fake.clone() as Arc<dyn AndroidSide>, Arc::new(Files), Arc::new(NoContent) as Arc<dyn Content>));
    let _ = bridge.set(b.clone());
    // Android -> Linux
    b.android_changed(Some(Clip::text("l", "copied on Android")));
    wait("wl-paste", || (wl(&sock, "wl-paste", &["--no-newline", "--type", "text/plain"]).stdout == b"copied on Android").then_some(()));
    let types = String::from_utf8(wl(&sock, "wl-paste", &["--list-types"]).stdout).unwrap();
    for t in ["text/plain;charset=utf-8", "UTF8_STRING"] {
        assert!(types.contains(t), "{types}");
    }
    // our own echo did not come back as an Android clip
    b.flush();
    assert!(fake.android_clips.lock().unwrap().is_empty(), "no echo: {:?}", fake.android_clips.lock().unwrap());
    // a sensitive clip is never published, and the old text is withdrawn
    let mut pw = Clip::text("pw", "hunter2");
    pw.sensitive = true;
    b.android_changed(Some(pw));
    wait("the withdrawn clipboard", || (!wl(&sock, "wl-paste", &["--no-newline"]).status.success()).then_some(()));
    // Linux -> Android: text, files
    wl_copy(&sock, &["--type", "text/plain;charset=utf-8", "copied on Linux"]);
    let clip = wait("the Android clip", || fake.android_clips.lock().unwrap().last().cloned());
    assert_eq!(clip.items[0].text.as_deref(), Some("copied on Linux"));
    wl_copy(&sock, &["--type", "text/uri-list", "file:///home/u/docs/a.txt\r\nhttps://x.org/\r\n"]);
    let clip = wait("the file clip", || fake.android_clips.lock().unwrap().iter().find(|c| c.items[0].uri.is_some()).cloned());
    assert_eq!(clip.items[0].uri.as_deref(), Some("content://files/docs/a.txt"));
    assert_eq!(clip.items[1].uri.as_deref(), Some("https://x.org/"));
    // and the PRIMARY selection (select-to-copy) does not replace the Android clipboard
    let n = fake.android_clips.lock().unwrap().len();
    wl_copy(&sock, &["--primary", "--type", "text/plain", "just selected"]);
    std::thread::sleep(Duration::from_millis(300));
    b.flush();
    assert_eq!(fake.android_clips.lock().unwrap().len(), n);
    assert!(b.stats.skipped_sensitive.load(std::sync::atomic::Ordering::Relaxed) >= 1);
}

/// Without a data-control manager (the Rubisco compositor today) the core `wl_data_device` is used. Both directions need our own
/// input (a serial) and the keyboard focus of one of our windows, which this test has none of: what it pins is the choice of the
/// mechanism and that nothing is forced onto the compositor without a serial.
#[test]
fn the_core_data_device_is_the_fallback() {
    let sock = need_sway!();
    let _g = lock();
    // SAFETY: the tests of this file run one at a time (`--test-threads=1` and the lock above).
    unsafe { std::env::set_var("RB_CLIP_MODE", "core") };
    let ev = Arc::new(Events::default());
    let h = start_with(&sock, Arc::new(Sink(ev)));
    let caps = wait("caps", || Some(h.data().data_caps()).filter(|c| c.mode != DataMode::None));
    unsafe { std::env::remove_var("RB_CLIP_MODE") };
    assert_eq!(caps.mode, DataMode::DataDevice, "{caps:?}");
    assert!(caps.primary, "sway also has the primary selection manager");
    // no input event of ours, so no serial: the selection WAITS (a made-up serial would make sway ignore every later copy of everybody)
    h.data().set_selection(Selection::Clipboard, 5, Arc::new(StaticSource(vec![("text/plain".into(), b"via wl_data_device".to_vec())])));
    h.data().set_selection(Selection::Primary, 6, Arc::new(StaticSource(vec![("text/plain".into(), b"prim".to_vec())])));
    assert!(h.barrier(Duration::from_secs(2)));
    std::thread::sleep(Duration::from_millis(200));
    assert_ne!(wl(&sock, "wl-paste", &["--no-newline"]).stdout, b"via wl_data_device", "nothing was published without a serial");
    // and the seat still works for everybody else
    wl_copy(&sock, &["--type", "text/plain", "still works"]);
    wait("a normal copy", || (wl(&sock, "wl-paste", &["--no-newline"]).stdout == b"still works").then_some(()));
    wl_copy(&sock, &["--primary", "--type", "text/plain", "still works too"]);
    wait("a normal primary copy", || (wl(&sock, "wl-paste", &["--primary", "--no-newline"]).stdout == b"still works too").then_some(()));
    h.data().clear_selection(Selection::Clipboard);
    h.data().clear_selection(Selection::Primary);
}
