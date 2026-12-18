//! Client-side window chrome against the fake compositor: the title bar and the shadow ring are subsurfaces below the toplevel's surface,
//! the window geometry is the Android content plus the bar, and the size Android is told is the content only.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbwayland::*;
use support::harness::*;
use support::*;

fn ab24() -> u32 {
    fourcc(b"AB24")
}

#[derive(Default)]
struct Events(Mutex<Vec<(i32, InputEvent)>>);
impl InputSink for Events {
    fn input(&self, task: i32, _t: u32, e: InputEvent) {
        self.0.lock().unwrap().push((task, e));
    }
}

fn desktop(opts: Opts, decoration: DecorationPref) -> Env {
    Env::with_input(opts, move |c| c.decoration = decoration, Some(Arc::new(Events::default())))
}

/// The CPU drawn chrome pieces (bar, shadow strips) below the toplevel; the 1x1 background fill is counted by `fills`.
fn shm_children(v: &View, parent: u32) -> Vec<(i32, i32)> {
    v.subs_of(parent).iter().filter_map(|s| s.buffer.and_then(|b| v.buffers.get(&b))).filter(|b| b.kind == "shm" && (b.width, b.height) != (1, 1)).map(|b| (b.width, b.height)).collect()
}

/// The window's background fills (1x1 shm pictures stretched with a viewport over the content area): (destination, position).
/// Android's own layer: the sub with a non-shm buffer.
fn android(v: &View) -> &SurfView {
    v.subs_of(v.top().surface).into_iter().find(|s| s.buffer.is_some_and(|b| v.buffers[&b].kind != "shm")).expect("the Android layer")
}

fn fills(v: &View, parent: u32) -> Vec<((i32, i32), (i32, i32))> {
    v.subs_of(parent).iter().filter(|s| s.buffer.and_then(|b| v.buffers.get(&b)).is_some_and(|b| b.kind == "shm" && (b.width, b.height) == (1, 1))).filter_map(|s| s.dst.map(|d| (d, s.position))).collect()
}

#[test]
fn a_decorated_window_is_the_content_plus_a_title_bar_and_android_never_sees_the_bar() {
    let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, DecorationPref::Client);
    let gb = gbuf(0x61, 432, 936, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let (cw, ch) = Config::default().default_window_size;
    // the geometry is the content + the 36 px bar; the shadow is outside it
    assert_eq!(v.top().geometry, Some((0, 0, cw, ch + 36)));
    let top = &v.surfaces[&v.top().surface];
    assert_eq!(top.dst, Some((cw, ch + 36)));
    // Android's layer starts below the bar
    let android = v.subs_of(v.top().surface).into_iter().find(|s| s.buffer.is_some_and(|b| v.buffers[&b].kind != "shm")).expect("the Android layer");
    assert_eq!(android.position, (0, 36));
    assert_eq!(android.dst, Some((cw, ch)));
    // the size Android was told is the content
    let last = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((last.width_px, last.height_px), (cw, ch));
    // title bar (content width x 36) and the four shadow strips (12 px thick) are CPU drawn shm subsurfaces
    let mut shm = shm_children(&v, v.top().surface);
    shm.sort();
    let mut want = vec![(cw, 36), (cw + 24, 12), (cw + 24, 12), (12, ch + 36), (12, ch + 36)];
    want.sort();
    assert_eq!(shm, want);
    assert!(v.errors.is_empty(), "{:?}", v.errors);
}

#[test]
fn a_configure_is_the_geometry_and_the_content_is_what_is_left_below_the_bar() {
    let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, DecorationPref::Client);
    let gb = gbuf(0x62, 500, 764, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Configure { top: 0, w: 500, h: 800, states: vec![4] });
    // the bar follows the width
    let v = e.fake.wait_ok("500x800", |v| v.top().geometry == Some((0, 0, 500, 800)) && shm_children(v, v.top().surface).contains(&(500, 36)));
    wait_until("the size reached Android", || e.rec.sizes.lock().unwrap().last().is_some_and(|s| s.1.width_px == 500));
    let s = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((s.width_px, s.height_px), (500, 764));
    assert!(v.errors.is_empty());
}

#[test]
fn maximized_drops_the_shadow_and_fullscreen_the_bar() {
    let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, DecorationPref::Client);
    let gb = gbuf(0x63, 500, 764, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    e.fake.send(Cmd::Configure { top: 0, w: 500, h: 800, states: vec![] });
    e.fake.wait_ok("normal", |v| shm_children(v, v.top().surface).len() == 5);
    // maximized: the bar stays, the shadow strips go
    e.fake.send(Cmd::Configure { top: 0, w: 1000, h: 700, states: vec![1, 4] });
    let v = e.fake.wait_ok("maximized", |v| v.top().geometry == Some((0, 0, 1000, 700)) && shm_children(v, v.top().surface) == vec![(1000, 36)]);
    assert_eq!(shm_children(&v, v.top().surface), vec![(1000, 36)]);
    let s = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((s.width_px, s.height_px), (1000, 664));
    assert!(s.states.maximized);
    // fullscreen: no bar at all, the content is the whole window
    e.fake.send(Cmd::Configure { top: 0, w: 1280, h: 800, states: vec![2, 4] });
    let v = e.fake.wait_ok("fullscreen", |v| v.top().geometry == Some((0, 0, 1280, 800)) && shm_children(v, v.top().surface).is_empty());
    let s = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!((s.width_px, s.height_px), (1280, 800));
    assert_eq!(android(&v).position, (0, 0));
    // back to a normal window: the bar and the shadow are back
    e.fake.send(Cmd::Configure { top: 0, w: 500, h: 800, states: vec![4] });
    e.fake.wait_ok("restored", |v| v.top().geometry == Some((0, 0, 500, 800)) && shm_children(v, v.top().surface).len() == 5);
    assert!(e.fake.view().errors.is_empty());
}

#[test]
fn without_decorations_the_window_is_the_content_as_before() {
    for pref in [DecorationPref::None, DecorationPref::Server] {
        let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, pref);
        let gb = gbuf(0x64, 432, 936, ab24(), Backing::Dmabuf);
        e.open_window(7, &gb);
        let v = e.wait_mapped();
        let (cw, ch) = Config::default().default_window_size;
        assert_eq!(v.top().geometry, Some((0, 0, cw, ch)), "{pref:?}");
        assert!(shm_children(&v, v.top().surface).is_empty());
        assert_eq!(android(&v).position, (0, 0));
    }
}

#[test]
fn a_window_that_is_not_a_desktop_window_is_never_decorated() {
    // no input sink = the phone: the shell draws the chrome
    let mut e = Env::with(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, |c| c.decoration = DecorationPref::Client);
    let gb = gbuf(0x65, 432, 936, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let (cw, ch) = Config::default().default_window_size;
    assert_eq!(v.top().geometry, Some((0, 0, cw, ch)));
    assert!(shm_children(&v, v.top().surface).is_empty());
}

#[test]
fn the_title_bar_follows_the_title_and_the_decoration_is_destroyed_with_the_window() {
    let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, DecorationPref::Client);
    let gb = gbuf(0x66, 432, 936, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    let v = e.wait_mapped();
    let bar = v.subs_of(v.top().surface).into_iter().find(|s| s.buffer.is_some_and(|b| v.buffers[&b].kind == "shm" && v.buffers[&b].height == 36)).unwrap().buffer.unwrap();
    e.windows.set_title(7, "Renamed");
    e.handle.window_changed(7);
    e.settle();
    let v = e.fake.wait_ok("a new bar picture", |v| v.subs_of(v.top().surface).iter().any(|s| s.buffer.is_some_and(|b| b != bar && v.buffers[&b].kind == "shm" && v.buffers[&b].height == 36)));
    assert_eq!(v.top().title, "Renamed");
    // the window goes away: every decoration piece goes with it, in protocol order (no protocol error)
    e.windows.remove(7);
    e.handle.window_removed(7);
    e.settle();
    std::thread::sleep(Duration::from_millis(50));
    let v = e.fake.view();
    assert!(v.errors.is_empty(), "{:?}", v.errors);
    assert!(!v.toplevels.iter().any(|t| t.alive));
}

#[test]
fn a_drag_reaches_android_at_a_throttled_rate_and_its_last_size_always_arrives() {
    let mut e = Env::with_input(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, |c| {
        c.decoration = DecorationPref::Client;
        c.resize_interval = Duration::from_millis(120);
    }, Some(Arc::new(Events::default())));
    let gb = gbuf(0x67, 432, 936, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    let before = e.rec.sizes.lock().unwrap().len();
    // 30 configures of a drag (state resizing = 3, activated = 4) in well under a second
    for i in 0..30 {
        e.fake.send(Cmd::Configure { top: 0, w: 440 + i * 4, h: 900, states: vec![3, 4] });
        std::thread::sleep(Duration::from_millis(8));
    }
    // the window itself follows every configure at once (geometry), Android hears of a few of them
    e.fake.wait_ok("the last geometry", |v| v.top().geometry == Some((0, 0, 440 + 29 * 4, 900)));
    wait_until("the throttled last size", || e.rec.sizes.lock().unwrap().last().is_some_and(|s| s.1.width_px == 440 + 29 * 4));
    let during: Vec<_> = e.rec.sizes.lock().unwrap().iter().skip(before).map(|s| s.1.width_px).collect();
    assert!(during.len() >= 2 && during.len() <= 6, "{during:?}");
    assert!(during.windows(2).all(|w| w[0] < w[1]));
    // the drag ends: the size is delivered at once, without the resizing state
    e.fake.send(Cmd::Configure { top: 0, w: 600, h: 900, states: vec![4] });
    wait_until("the settled size", || e.rec.sizes.lock().unwrap().last().is_some_and(|s| s.1.width_px == 600 && !s.1.states.resizing));
    let s = e.rec.sizes.lock().unwrap().last().unwrap().1;
    assert_eq!(s.height_px, 900 - 36);
}

#[test]
fn a_desktop_window_has_its_background_behind_the_content_and_it_follows_the_size() {
    for pref in [DecorationPref::Client, DecorationPref::None] {
        let mut e = desktop(Opts { auto_configure: Some((0, 0)), ..Opts::default() }, pref);
        let gb = gbuf(0x68, 432, 936, ab24(), Backing::Dmabuf);
        e.open_window(7, &gb);
        let v = e.wait_mapped();
        let (cw, ch) = Config::default().default_window_size;
        let bar = if pref == DecorationPref::Client { 36 } else { 0 };
        assert_eq!(fills(&v, v.top().surface), vec![((cw, ch), (0, bar))], "{pref:?}");
        e.fake.send(Cmd::Configure { top: 0, w: 500, h: 700 + bar, states: vec![] });
        let v = e.fake.wait_ok("resized", |v| fills(v, v.top().surface) == vec![((500, 700), (0, bar))]);
        assert!(v.errors.is_empty(), "{:?}", v.errors);
    }
}
