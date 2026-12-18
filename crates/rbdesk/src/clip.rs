//! Clipboard bridge: Android's `ClipboardManager` (the `clipboard` service, `rbmisc::clipboard` + `rbserver::miscface`) <-> the Wayland
//! clipboard (`rbwayland::data`).
//!
//! The rules (docs/core/desktop-bridges.md section 2):
//!
//! * **Android -> Linux**: every clip an app sets is published as the Wayland selection UNLESS it is sensitive
//!   (`ClipDescription.EXTRA_IS_SENSITIVE`, kept on Android), empty or over the size limits. Offered types: `text/plain;charset=utf-8`,
//!   `text/plain`, `UTF8_STRING` (text of all items, URIs coerced like `ClipData.Item.coerceToText`), `text/html` (an item with
//!   `htmlText`), `text/uri-list` (URIs a Linux program can open: `http(s)`, `mailto`, ..., and `content://` URIs of our own files
//!   provider mapped back to the real path), and the image of an image item (read lazily from the content URI when somebody pastes).
//! * **Linux -> Android**: a selection another client sets becomes the Android primary clip (as a system write: the toast / focus rules
//!   of Android apply to the READERS, as always). Preference: `text/uri-list` (files), an image, then text (+ `text/html` as the item's
//!   `htmlText`). Our own echoes (marker type) and clips the bridge itself put on Android are not mirrored back.
//! * Both directions run on ONE worker thread (the compositor's dispatch thread and the binder threads never wait for each other), in
//!   order, and a newer event replaces a queued older one of its kind.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `ClipDescription.EXTRA_IS_SENSITIVE`.
pub const EXTRA_IS_SENSITIVE: &str = "android.content.extra.IS_SENSITIVE";

pub const TEXT_UTF8: &str = "text/plain;charset=utf-8";
pub const TEXT_PLAIN: &str = "text/plain";
pub const TEXT_X11: &str = "UTF8_STRING";
pub const TEXT_HTML: &str = "text/html";
pub const URI_LIST: &str = "text/uri-list";

/// Image types a paste can be satisfied with, in preference order.
pub const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub text: usize,
    pub html: usize,
    pub image: usize,
    /// at most this many URIs in a list
    pub uris: usize,
    pub read_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { text: 1 << 20, html: 2 << 20, image: 16 << 20, uris: 256, read_timeout: Duration::from_secs(5) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Off,
    /// Android -> Linux only
    Out,
    /// Linux -> Android only
    In,
    Both,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub direction: Direction,
    pub limits: Limits,
    /// also mirror an Android clip to the Linux PRIMARY selection (select-to-copy / middle click paste). Linux PRIMARY changes are
    /// never turned into the Android clip: Android has no primary selection and every text selection would clobber the clipboard.
    pub primary: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { direction: Direction::Both, limits: Limits::default(), primary: false }
    }
}

impl Config {
    /// `RB_CLIP_BRIDGE=off|out|in|both`, `RB_CLIP_PRIMARY=1`, `RB_CLIP_MAX_TEXT` / `_HTML` / `_IMAGE` (bytes).
    pub fn from_env() -> Config {
        let mut c = Config::default();
        match std::env::var("RB_CLIP_BRIDGE").ok().as_deref() {
            Some("off") | Some("0") => c.direction = Direction::Off,
            Some("out") => c.direction = Direction::Out,
            Some("in") => c.direction = Direction::In,
            _ => {}
        }
        c.primary = std::env::var("RB_CLIP_PRIMARY").is_ok_and(|v| v == "1");
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<usize>().ok());
        if let Some(n) = num("RB_CLIP_MAX_TEXT") {
            c.limits.text = n;
        }
        if let Some(n) = num("RB_CLIP_MAX_HTML") {
            c.limits.html = n;
        }
        if let Some(n) = num("RB_CLIP_MAX_IMAGE") {
            c.limits.image = n;
        }
        c
    }
}

/// One `ClipData.Item`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Item {
    pub text: Option<String>,
    pub html: Option<String>,
    pub uri: Option<String>,
}

/// A `ClipData`, as far as the bridge cares.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Clip {
    pub label: Option<String>,
    /// `ClipDescription.getMimeType(i)`
    pub mime_types: Vec<String>,
    pub items: Vec<Item>,
    /// `EXTRA_IS_SENSITIVE`
    pub sensitive: bool,
}

impl Clip {
    pub fn text(label: &str, text: &str) -> Clip {
        Clip { label: Some(label.into()), mime_types: vec![TEXT_PLAIN.into()], items: vec![Item { text: Some(text.into()), ..Default::default() }], sensitive: false }
    }

    /// A stable fingerprint (echo suppression).
    pub fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        for it in &self.items {
            it.text.hash(&mut h);
            it.html.hash(&mut h);
            it.uri.hash(&mut h);
        }
        h.finish()
    }
}

/// How Android URIs and Linux paths correspond (the `com.rubisco.files` provider in front of `rbfiles`).
pub trait UriMap: Send + Sync {
    /// An Android URI (`content://com.rubisco.files.documents/...`, `file:`) as a Linux `file://` URI; `None` = not a shared file.
    fn to_linux(&self, uri: &str) -> Option<String>;
    /// A Linux path as an Android document URI; `None` = outside the shared directories.
    fn to_android(&self, path: &str) -> Option<String>;
}

/// No file sharing: nothing maps.
pub struct NoFiles;

impl UriMap for NoFiles {
    fn to_linux(&self, _uri: &str) -> Option<String> {
        None
    }
    fn to_android(&self, _path: &str) -> Option<String> {
        None
    }
}

/// Bytes behind content URIs, and a place to put pictures that come from Linux.
pub trait Content: Send + Sync {
    /// The bytes of an Android content URI (at most `max`), `None` when unreadable or larger.
    fn read(&self, uri: &str, max: usize) -> Option<Vec<u8>>;
    /// Stores a picture for Android readers and returns the URI of the item (`None`: not possible).
    fn stage(&self, bytes: &[u8], mime: &str) -> Option<String>;
}

pub struct NoContent;

impl Content for NoContent {
    fn read(&self, _uri: &str, _max: usize) -> Option<Vec<u8>> {
        None
    }
    fn stage(&self, _bytes: &[u8], _mime: &str) -> Option<String> {
        None
    }
}

/// One thing a paste on Linux can ask for.
#[derive(Clone)]
pub struct Offer {
    pub mime: String,
    pub data: Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Offer({})", self.mime)
    }
}

impl Offer {
    fn bytes(mime: &str, b: Vec<u8>) -> Offer {
        Offer { mime: mime.to_string(), data: Arc::new(move || Some(b.clone())) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Sensitive,
    Empty,
    TooLarge,
    /// only URIs a Linux program cannot open
    Unmappable,
}

fn is_image(mime: &str) -> bool {
    mime.starts_with("image/")
}

/// Android URIs a Linux program can use as they are.
fn plain_scheme(uri: &str) -> bool {
    let s = uri.split(':').next().unwrap_or("").to_ascii_lowercase();
    matches!(s.as_str(), "http" | "https" | "mailto" | "tel" | "geo" | "sms" | "ftp" | "magnet" | "smb")
}

/// `ClipData.Item.coerceToText` (without the resolver): text, else the URI.
fn coerce(it: &Item) -> Option<String> {
    it.text.clone().or_else(|| it.uri.clone())
}

/// What Linux gets for an Android clip (or why nothing).
pub fn to_linux(clip: &Clip, limits: &Limits, map: &dyn UriMap, content: &Arc<dyn Content>) -> Result<Vec<Offer>, Skip> {
    if clip.sensitive {
        return Err(Skip::Sensitive);
    }
    if clip.items.is_empty() {
        return Err(Skip::Empty);
    }
    let mut offers: Vec<Offer> = vec![];
    // the picture: an image item (its URI has an image type in the description)
    let image_mime = clip.mime_types.iter().find(|m| is_image(m)).cloned();
    let mut image_uri = None;
    if let Some(m) = &image_mime {
        if let Some(uri) = clip.items.iter().find_map(|i| i.uri.clone()) {
            let c = content.clone();
            let (u, max) = (uri.clone(), limits.image);
            offers.push(Offer { mime: m.clone(), data: Arc::new(move || c.read(&u, max)) });
            image_uri = Some(uri);
        }
    }
    // text of all items; a picture's own URI is not text
    let texts: Vec<String> = clip.items.iter().filter(|i| i.text.is_some() || (i.uri.is_some() && i.uri != image_uri)).filter_map(coerce).collect();
    let mut too_large = false;
    if !texts.is_empty() {
        let joined = texts.join("\n");
        if joined.len() > limits.text {
            too_large = true;
        } else {
            for m in [TEXT_UTF8, TEXT_PLAIN, TEXT_X11] {
                offers.push(Offer::bytes(m, joined.clone().into_bytes()));
            }
        }
    }
    if let Some(h) = clip.items.iter().find_map(|i| i.html.clone()) {
        if h.len() > limits.html {
            too_large = true;
        } else {
            offers.push(Offer::bytes(TEXT_HTML, h.into_bytes()));
        }
    }
    let mut uris: Vec<String> = vec![];
    let mut unmappable = false;
    for u in clip.items.iter().filter_map(|i| i.uri.as_ref()).filter(|u| Some(*u) != image_uri.as_ref()) {
        if plain_scheme(u) {
            uris.push(u.clone());
        } else if let Some(l) = map.to_linux(u) {
            uris.push(l);
        } else {
            unmappable = true;
        }
    }
    uris.truncate(limits.uris);
    if !uris.is_empty() {
        let mut list = uris.join("\r\n");
        list.push_str("\r\n");
        offers.push(Offer::bytes(URI_LIST, list.into_bytes()));
    }
    if offers.is_empty() {
        return Err(if too_large { Skip::TooLarge } else if unmappable { Skip::Unmappable } else { Skip::Empty });
    }
    Ok(offers)
}

/// The tags of an HTML fragment removed (a plain-text stand-in for a clip that only had `text/html`).
pub fn html_to_text(h: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in h.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

/// `file:///a%20b` -> `/a b`
pub fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            let hex = |c: u8| (c as char).to_digit(16).unwrap() as u8;
            out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// What an offer of another Linux client becomes on Android. `read(mime, max)` fetches one type.
pub fn from_linux(mimes: &[String], limits: &Limits, map: &dyn UriMap, content: &dyn Content, read: &mut dyn FnMut(&str, usize) -> Result<Vec<u8>, String>) -> Option<Clip> {
    let has = |m: &str| mimes.iter().any(|x| x.eq_ignore_ascii_case(m));
    // files
    if has(URI_LIST) {
        if let Ok(b) = read(URI_LIST, 256 * 1024) {
            let list = String::from_utf8_lossy(&b).to_string();
            let mut items = vec![];
            for l in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).take(limits.uris) {
                let uri = match file_uri_path(l) {
                    Some(p) => map.to_android(&p),
                    None => Some(l.to_string()),
                };
                if let Some(u) = uri {
                    items.push(Item { uri: Some(u), ..Default::default() });
                }
            }
            if !items.is_empty() {
                return Some(Clip { label: Some("Linux clipboard".into()), mime_types: vec![URI_LIST.into()], items, sensitive: false });
            }
        }
    }
    // a picture
    if let Some(m) = IMAGE_TYPES.iter().find(|m| has(m)) {
        if let Ok(b) = read(m, limits.image) {
            if !b.is_empty() {
                if let Some(uri) = content.stage(&b, m) {
                    return Some(Clip { label: Some("Linux clipboard".into()), mime_types: vec![m.to_string()], items: vec![Item { uri: Some(uri), ..Default::default() }], sensitive: false });
                }
            }
        }
    }
    // text (+ html)
    let text_mime = [TEXT_UTF8, TEXT_PLAIN, TEXT_X11, "STRING", "TEXT"].into_iter().find(|m| has(m));
    let html = if has(TEXT_HTML) { read(TEXT_HTML, limits.html).ok().map(|b| String::from_utf8_lossy(&b).trim_end_matches('\0').to_string()).filter(|s| !s.is_empty()) } else { None };
    let text = text_mime.and_then(|m| read(m, limits.text).ok()).map(|b| String::from_utf8_lossy(&b).trim_end_matches('\0').to_string()).filter(|s| !s.is_empty());
    let text = match (text, &html) {
        (Some(t), _) => Some(t),
        (None, Some(h)) => Some(html_to_text(h)),
        (None, None) => None,
    };
    let text = text?;
    let mut types = vec![TEXT_PLAIN.to_string()];
    if html.is_some() {
        types = vec![TEXT_HTML.to_string()];
    }
    Some(Clip { label: Some("Linux clipboard".into()), mime_types: types, items: vec![Item { text: Some(text), html, uri: None }], sensitive: false })
}

// ---- the bridge -------------------------------------------------------------------------------------------------------------

/// What the bridge needs of the Wayland side.
pub trait LinuxSide: Send + Sync {
    /// The clipboard (and `primary`, the PRIMARY selection when asked) now offers these types; `token` tags the source.
    fn publish(&self, token: u64, offers: Vec<Offer>, primary: bool);
    /// Our offer is no longer wanted.
    fn clear(&self);
    /// Reads one type of an offer of another client.
    fn read(&self, offer: u64, mime: &str, max: usize, timeout: Duration) -> Result<Vec<u8>, String>;
}

/// What the bridge needs of the Android side.
pub trait AndroidSide: Send + Sync {
    /// `ClipboardManager.setPrimaryClip` as the system (the bridge's own write: `Bridge::android_changed` is NOT called for it).
    fn set_clip(&self, clip: Clip);
    fn clear_clip(&self);
}

/// A selection of another Wayland client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxOffer {
    pub oid: u64,
    pub mimes: Vec<String>,
    /// our own source echoed back
    pub own: bool,
}

#[derive(Default)]
pub struct Stats {
    pub published: AtomicU64,
    pub cleared: AtomicU64,
    pub imported: AtomicU64,
    pub skipped_sensitive: AtomicU64,
    pub skipped_large: AtomicU64,
    pub skipped_echo: AtomicU64,
    pub read_failures: AtomicU64,
}

enum Msg {
    Android(Option<Clip>),
    Linux(Option<LinuxOffer>),
    Flush(Sender<()>),
    Stop,
}

pub struct Bridge {
    tx: Sender<Msg>,
    pub stats: Arc<Stats>,
    cfg: Config,
}

struct Worker {
    cfg: Config,
    linux: Arc<dyn LinuxSide>,
    android: Arc<dyn AndroidSide>,
    map: Arc<dyn UriMap>,
    content: Arc<dyn Content>,
    stats: Arc<Stats>,
    next_token: u64,
    /// fingerprint of the clip we last put on Android from Linux
    from_linux: Option<u64>,
    /// fingerprint of the clip we last published to Linux
    to_linux: Option<u64>,
    published: bool,
}

impl Worker {
    fn android(&mut self, clip: Option<Clip>) {
        if !matches!(self.cfg.direction, Direction::Out | Direction::Both) {
            return;
        }
        let Some(clip) = clip else {
            // an explicit clear (or the auto-clear): take our offer back
            if self.published {
                self.published = false;
                self.to_linux = None;
                self.stats.cleared.fetch_add(1, Ordering::Relaxed);
                self.linux.clear();
            }
            return;
        };
        let fp = clip.fingerprint();
        if self.from_linux == Some(fp) {
            self.stats.skipped_echo.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match to_linux(&clip, &self.cfg.limits, &*self.map, &self.content) {
            Ok(offers) => {
                self.next_token += 1;
                self.to_linux = Some(fp);
                self.published = true;
                self.stats.published.fetch_add(1, Ordering::Relaxed);
                self.linux.publish(self.next_token, offers, self.cfg.primary);
            }
            Err(why) => {
                match why {
                    Skip::Sensitive => self.stats.skipped_sensitive.fetch_add(1, Ordering::Relaxed),
                    Skip::TooLarge => self.stats.skipped_large.fetch_add(1, Ordering::Relaxed),
                    _ => 0,
                };
                // what Linux holds from an earlier clip is stale now: a sensitive clip must not be pasteable next to the old one
                if self.published {
                    self.published = false;
                    self.to_linux = None;
                    self.linux.clear();
                }
            }
        }
    }

    fn linux(&mut self, offer: Option<LinuxOffer>) {
        if !matches!(self.cfg.direction, Direction::In | Direction::Both) {
            return;
        }
        let Some(o) = offer else { return }; // another client emptied the selection: Android keeps its clip
        if o.own {
            self.stats.skipped_echo.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let (linux, limits) = (self.linux.clone(), self.cfg.limits.clone());
        let mut failures = 0;
        let mut rd = |mime: &str, max: usize| -> Result<Vec<u8>, String> {
            let r = linux.read(o.oid, mime, max, limits.read_timeout);
            if r.is_err() {
                failures += 1;
            }
            r
        };
        let clip = from_linux(&o.mimes, &self.cfg.limits, &*self.map, &*self.content, &mut rd);
        self.stats.read_failures.fetch_add(failures, Ordering::Relaxed);
        let Some(clip) = clip else { return };
        let fp = clip.fingerprint();
        if self.to_linux == Some(fp) || self.from_linux == Some(fp) {
            self.stats.skipped_echo.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.from_linux = Some(fp);
        // the Linux selection is now the Android clip: the Android observer must not publish it back (fingerprint check above)
        self.published = false;
        self.stats.imported.fetch_add(1, Ordering::Relaxed);
        self.android.set_clip(clip);
    }
}

impl Bridge {
    /// Starts the worker thread. The bridge works until dropped.
    pub fn start(cfg: Config, linux: Arc<dyn LinuxSide>, android: Arc<dyn AndroidSide>, map: Arc<dyn UriMap>, content: Arc<dyn Content>) -> Bridge {
        let (tx, rx) = channel::<Msg>();
        let stats = Arc::new(Stats::default());
        let mut w = Worker { cfg: cfg.clone(), linux, android, map, content, stats: stats.clone(), next_token: 0, from_linux: None, to_linux: None, published: false };
        std::thread::Builder::new()
            .name("rbdesk-clip".into())
            .spawn(move || {
                while let Ok(m) = rx.recv() {
                    // coalesce: only the newest of a burst of the same kind matters
                    let mut batch = vec![m];
                    while let Ok(m) = rx.try_recv() {
                        batch.push(m);
                    }
                    let mut last_android = None;
                    let mut last_linux = None;
                    let mut flushes = vec![];
                    let mut stop = false;
                    for (i, m) in batch.into_iter().enumerate() {
                        match m {
                            Msg::Android(c) => last_android = Some((i, c)),
                            Msg::Linux(o) => last_linux = Some((i, o)),
                            Msg::Flush(s) => flushes.push(s),
                            Msg::Stop => stop = true,
                        }
                    }
                    // keep the order of arrival between the two kinds
                    let mut order = vec![];
                    if let Some((i, c)) = last_android {
                        order.push((i, Some(c), None));
                    }
                    if let Some((i, o)) = last_linux {
                        order.push((i, None, Some(o)));
                    }
                    order.sort_by_key(|(i, ..)| *i);
                    for (_, a, l) in order {
                        if let Some(c) = a {
                            w.android(c);
                        }
                        if let Some(o) = l {
                            w.linux(o);
                        }
                    }
                    for f in flushes {
                        let _ = f.send(());
                    }
                    if stop {
                        return;
                    }
                }
            })
            .expect("clip worker");
        Bridge { tx, stats, cfg }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// The Android primary clip changed (`None` = cleared) because an APP set it.
    pub fn android_changed(&self, clip: Option<Clip>) {
        let _ = self.tx.send(Msg::Android(clip));
    }

    /// Another Wayland client's selection changed (`None` = emptied).
    pub fn linux_changed(&self, offer: Option<LinuxOffer>) {
        let _ = self.tx.send(Msg::Linux(offer));
    }

    /// Waits until everything sent so far was processed.
    pub fn flush(&self) {
        let (tx, rx) = channel();
        if self.tx.send(Msg::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(30));
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

// ---- test doubles (used by the tests of this crate and of rbserver) ---------------------------------------------------------

/// Records what the bridge does; the "Linux side" holds a settable offer.
#[derive(Default)]
pub struct FakeSides {
    pub published: Mutex<Vec<(u64, Vec<String>, bool)>>,
    pub offers: Mutex<Vec<Offer>>,
    pub clears: AtomicU64,
    pub android_clips: Mutex<Vec<Clip>>,
    pub android_clears: AtomicU64,
    /// type -> bytes of the "other client's" current offer
    pub linux_data: Mutex<Vec<(String, Vec<u8>)>>,
}

impl LinuxSide for FakeSides {
    fn publish(&self, token: u64, offers: Vec<Offer>, primary: bool) {
        self.published.lock().unwrap().push((token, offers.iter().map(|o| o.mime.clone()).collect(), primary));
        *self.offers.lock().unwrap() = offers;
    }
    fn clear(&self) {
        self.clears.fetch_add(1, Ordering::SeqCst);
        self.offers.lock().unwrap().clear();
    }
    fn read(&self, _offer: u64, mime: &str, max: usize, _t: Duration) -> Result<Vec<u8>, String> {
        let d = self.linux_data.lock().unwrap();
        let b = d.iter().find(|(m, _)| m == mime).map(|(_, b)| b.clone()).ok_or("no such type")?;
        if b.len() > max {
            return Err("too big".into());
        }
        Ok(b)
    }
}

impl AndroidSide for FakeSides {
    fn set_clip(&self, clip: Clip) {
        self.android_clips.lock().unwrap().push(clip);
    }
    fn clear_clip(&self) {
        self.android_clears.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Files;
    impl UriMap for Files {
        fn to_linux(&self, uri: &str) -> Option<String> {
            uri.strip_prefix("content://com.rubisco.files.documents/document/home%3A").map(|p| format!("file:///home/u/{}", p.replace("%2F", "/")))
        }
        fn to_android(&self, path: &str) -> Option<String> {
            path.strip_prefix("/home/u/").map(|p| format!("content://com.rubisco.files.documents/document/home%3A{}", p.replace('/', "%2F")))
        }
    }

    struct Img(Mutex<Vec<(String, usize)>>);
    impl Content for Img {
        fn read(&self, uri: &str, max: usize) -> Option<Vec<u8>> {
            self.0.lock().unwrap().push((uri.to_string(), max));
            Some(vec![0x89, b'P', b'N', b'G'])
        }
        fn stage(&self, bytes: &[u8], mime: &str) -> Option<String> {
            Some(format!("content://com.rubisco.files.clip/{}/{}", mime.replace('/', "_"), bytes.len()))
        }
    }

    fn content() -> Arc<dyn Content> {
        Arc::new(Img(Mutex::new(vec![])))
    }

    fn mimes(o: &[Offer]) -> Vec<&str> {
        o.iter().map(|o| o.mime.as_str()).collect()
    }

    #[test]
    fn text_becomes_the_three_text_types() {
        let o = to_linux(&Clip::text("l", "héllo"), &Limits::default(), &NoFiles, &content()).unwrap();
        assert_eq!(mimes(&o), [TEXT_UTF8, TEXT_PLAIN, TEXT_X11]);
        assert_eq!((o[0].data)().unwrap(), "héllo".as_bytes());
    }

    #[test]
    fn sensitive_empty_and_oversized_clips_are_not_published() {
        let mut c = Clip::text("pw", "hunter2");
        c.sensitive = true;
        assert_eq!(to_linux(&c, &Limits::default(), &NoFiles, &content()).unwrap_err(), Skip::Sensitive);
        assert_eq!(to_linux(&Clip::default(), &Limits::default(), &NoFiles, &content()).unwrap_err(), Skip::Empty);
        let big = Clip::text("l", &"x".repeat(100));
        let lim = Limits { text: 99, ..Default::default() };
        assert_eq!(to_linux(&big, &lim, &NoFiles, &content()).unwrap_err(), Skip::TooLarge);
        // exactly at the limit is fine
        assert!(to_linux(&big, &Limits { text: 100, ..Default::default() }, &NoFiles, &content()).is_ok());
    }

    #[test]
    fn html_and_uri_lists_and_unmappable_content_uris() {
        let clip = Clip {
            label: None,
            mime_types: vec![TEXT_HTML.into(), URI_LIST.into()],
            items: vec![
                Item { text: Some("hi".into()), html: Some("<b>hi</b>".into()), uri: None },
                Item { uri: Some("https://example.org/a b".into()), ..Default::default() },
                Item { uri: Some("content://com.rubisco.files.documents/document/home%3Adocs%2Fa.txt".into()), ..Default::default() },
                Item { uri: Some("content://other.app/secret/1".into()), ..Default::default() },
            ],
            sensitive: false,
        };
        let o = to_linux(&clip, &Limits::default(), &Files, &content()).unwrap();
        assert!(mimes(&o).contains(&TEXT_HTML) && mimes(&o).contains(&URI_LIST));
        let list = String::from_utf8((o.iter().find(|x| x.mime == URI_LIST).unwrap().data)().unwrap()).unwrap();
        assert_eq!(list, "https://example.org/a b\r\nfile:///home/u/docs/a.txt\r\n", "the foreign content URI is not shared");
        // only an unmappable URI: nothing but the coerced text
        let only = Clip { items: vec![Item { uri: Some("content://other.app/x".into()), ..Default::default() }], mime_types: vec![URI_LIST.into()], ..Default::default() };
        let o = to_linux(&only, &Limits::default(), &NoFiles, &content()).unwrap();
        assert_eq!(mimes(&o), [TEXT_UTF8, TEXT_PLAIN, TEXT_X11], "like coerceToText: the URI as text");
    }

    #[test]
    fn an_image_item_is_read_lazily_and_is_not_text() {
        let c = Arc::new(Img(Mutex::new(vec![])));
        let clip = Clip { mime_types: vec!["image/png".into()], items: vec![Item { uri: Some("content://media/1".into()), ..Default::default() }], ..Default::default() };
        let o = to_linux(&clip, &Limits::default(), &NoFiles, &(c.clone() as Arc<dyn Content>)).unwrap();
        assert_eq!(mimes(&o), ["image/png"]);
        assert!(c.0.lock().unwrap().is_empty(), "nothing is read until somebody pastes");
        assert_eq!((o[0].data)().unwrap(), vec![0x89, b'P', b'N', b'G']);
        assert_eq!(c.0.lock().unwrap()[0], ("content://media/1".to_string(), Limits::default().image));
    }

    fn rd<'a>(data: &'a [(&'a str, &'a [u8])]) -> impl FnMut(&str, usize) -> Result<Vec<u8>, String> + 'a {
        move |m, max| data.iter().find(|(k, _)| *k == m).map(|(_, v)| v.to_vec()).filter(|v| v.len() <= max).ok_or_else(|| "no".to_string())
    }

    fn ms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn linux_offers_become_clips_in_the_documented_order() {
        let l = Limits::default();
        // files beat text
        let data: &[(&str, &[u8])] = &[(URI_LIST, b"file:///home/u/docs/a%20b.txt\r\n# comment\r\nhttps://x.org/\r\n"), (TEXT_PLAIN, b"a b.txt")];
        let c = from_linux(&ms(&[URI_LIST, TEXT_PLAIN]), &l, &Files, &*content(), &mut rd(data)).unwrap();
        assert_eq!(c.items.len(), 2);
        assert_eq!(c.items[0].uri.as_deref(), Some("content://com.rubisco.files.documents/document/home%3Adocs%2Fa b.txt"));
        assert_eq!(c.items[1].uri.as_deref(), Some("https://x.org/"));
        // a picture beats text
        let data: &[(&str, &[u8])] = &[("image/png", &[1, 2, 3]), (TEXT_HTML, b"<img>")];
        let c = from_linux(&ms(&["image/png", TEXT_HTML]), &l, &Files, &*content(), &mut rd(data)).unwrap();
        assert_eq!(c.mime_types, ["image/png"]);
        assert_eq!(c.items[0].uri.as_deref(), Some("content://com.rubisco.files.clip/image_png/3"));
        // text + html
        let data: &[(&str, &[u8])] = &[(TEXT_UTF8, "wörld\0".as_bytes()), (TEXT_HTML, b"<i>w</i>")];
        let c = from_linux(&ms(&[TEXT_UTF8, TEXT_HTML]), &l, &NoFiles, &NoContent, &mut rd(data)).unwrap();
        assert_eq!(c.items[0].text.as_deref(), Some("wörld"));
        assert_eq!(c.items[0].html.as_deref(), Some("<i>w</i>"));
        assert_eq!(c.mime_types, [TEXT_HTML]);
        // html only: a plain stand-in
        let data: &[(&str, &[u8])] = &[(TEXT_HTML, b"<p>a &amp; b</p>")];
        let c = from_linux(&ms(&[TEXT_HTML]), &l, &NoFiles, &NoContent, &mut rd(data)).unwrap();
        assert_eq!(c.items[0].text.as_deref(), Some("a & b"));
        // nothing usable
        assert!(from_linux(&ms(&["application/x-weird"]), &l, &NoFiles, &NoContent, &mut rd(&[])).is_none());
        // an over-limit text is dropped, the image path without a stage place too
        let data: &[(&str, &[u8])] = &[(TEXT_PLAIN, &[b'x'; 50])];
        assert!(from_linux(&ms(&[TEXT_PLAIN]), &Limits { text: 10, ..Default::default() }, &NoFiles, &NoContent, &mut rd(data)).is_none());
        let data: &[(&str, &[u8])] = &[("image/png", &[1])];
        assert!(from_linux(&ms(&["image/png"]), &l, &NoFiles, &NoContent, &mut rd(data)).is_none());
    }

    #[test]
    fn file_uris_decode() {
        assert_eq!(file_uri_path("file:///a%20b/%C3%A9.txt").as_deref(), Some("/a b/é.txt"));
        assert_eq!(file_uri_path("file://localhost/x").as_deref(), Some("/x"));
        assert_eq!(file_uri_path("https://x"), None);
        assert_eq!(file_uri_path("file://host/x"), None);
        assert_eq!(file_uri_path("file:///100%"), Some("/100%".into()));
    }

    fn bridge(cfg: Config) -> (Bridge, Arc<FakeSides>) {
        let f = Arc::new(FakeSides::default());
        (Bridge::start(cfg, f.clone(), f.clone(), Arc::new(Files), content()), f)
    }

    #[test]
    fn android_clip_is_published_and_clear_takes_it_back() {
        let (b, f) = bridge(Config::default());
        b.android_changed(Some(Clip::text("l", "one")));
        b.flush();
        assert_eq!(f.published.lock().unwrap().len(), 1);
        b.android_changed(None);
        b.flush();
        assert_eq!(f.clears.load(Ordering::SeqCst), 1);
        // a clear when nothing is published does nothing
        b.android_changed(None);
        b.flush();
        assert_eq!(f.clears.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_sensitive_clip_replaces_the_published_one_with_nothing() {
        let (b, f) = bridge(Config::default());
        b.android_changed(Some(Clip::text("l", "public")));
        b.flush();
        let mut pw = Clip::text("pw", "hunter2");
        pw.sensitive = true;
        b.android_changed(Some(pw));
        b.flush();
        assert_eq!(f.published.lock().unwrap().len(), 1, "the password was never offered");
        assert_eq!(f.clears.load(Ordering::SeqCst), 1, "and the earlier text is not pasteable beside it");
        assert_eq!(b.stats.skipped_sensitive.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn linux_selection_becomes_the_android_clip_once_and_does_not_echo() {
        let (b, f) = bridge(Config::default());
        *f.linux_data.lock().unwrap() = vec![(TEXT_UTF8.into(), b"from linux".to_vec())];
        let offer = LinuxOffer { oid: 7, mimes: ms(&[TEXT_UTF8]), own: false };
        b.linux_changed(Some(offer.clone()));
        b.flush();
        assert_eq!(f.android_clips.lock().unwrap().len(), 1);
        // Android's observer reports the clip the bridge itself set (as it would for any set): not published back
        let c = f.android_clips.lock().unwrap()[0].clone();
        b.android_changed(Some(c));
        b.flush();
        assert!(f.published.lock().unwrap().is_empty());
        // the same selection announced again changes nothing
        b.linux_changed(Some(offer));
        b.flush();
        assert_eq!(f.android_clips.lock().unwrap().len(), 1);
        // our own echo and an emptied selection are ignored
        b.linux_changed(Some(LinuxOffer { oid: 8, mimes: ms(&[TEXT_UTF8]), own: true }));
        b.linux_changed(None);
        b.flush();
        assert_eq!(f.android_clips.lock().unwrap().len(), 1);
    }

    #[test]
    fn direction_switches() {
        let (b, f) = bridge(Config { direction: Direction::Out, ..Default::default() });
        *f.linux_data.lock().unwrap() = vec![(TEXT_PLAIN.into(), b"x".to_vec())];
        b.linux_changed(Some(LinuxOffer { oid: 1, mimes: ms(&[TEXT_PLAIN]), own: false }));
        b.android_changed(Some(Clip::text("l", "a")));
        b.flush();
        assert!(f.android_clips.lock().unwrap().is_empty());
        assert_eq!(f.published.lock().unwrap().len(), 1);
        let (b, f) = bridge(Config { direction: Direction::In, ..Default::default() });
        *f.linux_data.lock().unwrap() = vec![(TEXT_PLAIN.into(), b"x".to_vec())];
        b.linux_changed(Some(LinuxOffer { oid: 1, mimes: ms(&[TEXT_PLAIN]), own: false }));
        b.android_changed(Some(Clip::text("l", "a")));
        b.flush();
        assert_eq!(f.android_clips.lock().unwrap().len(), 1);
        assert!(f.published.lock().unwrap().is_empty());
        let (b, f) = bridge(Config { direction: Direction::Off, ..Default::default() });
        b.android_changed(Some(Clip::text("l", "a")));
        b.flush();
        assert!(f.published.lock().unwrap().is_empty());
    }

    #[test]
    fn a_burst_publishes_only_the_newest_clip() {
        let (b, f) = bridge(Config::default());
        for i in 0..50 {
            b.android_changed(Some(Clip::text("l", &format!("v{i}"))));
        }
        b.flush();
        let p = f.published.lock().unwrap().len();
        assert!((1..=50).contains(&p));
        let last = (f.offers.lock().unwrap()[0].data)().unwrap();
        assert_eq!(last, b"v49");
    }

    #[test]
    fn primary_mirroring_is_a_flag_of_the_publish() {
        let (b, f) = bridge(Config { primary: true, ..Default::default() });
        b.android_changed(Some(Clip::text("l", "a")));
        b.flush();
        assert!(f.published.lock().unwrap()[0].2);
    }
}
