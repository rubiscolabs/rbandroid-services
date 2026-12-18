//! Drops of Linux drags on Android windows: what the window must be told, in which order.
//!
//! The compositor tells us a drag from another client entered / moved over / left / was dropped on the window of a task
//! (`rbwayland::data`); Android windows learn about drags through `IWindow.dispatchDragEvent(DragEvent)`
//! (`android.view.DragEvent`): `ACTION_DRAG_STARTED` (with the clip description), `ENTERED`, `LOCATION` per move, `DROP` (with the
//! `ClipData`), `ENDED` (with whether the drop was consumed, which the app reports through `IWindowSession.reportDropResult`), and
//! `EXITED` when the pointer leaves. [`Session`] produces that sequence; `rbserver::dndglue` builds the parcels and sends them.
//! Android-initiated drags (`View.startDragAndDrop` -> `IWindowSession.performDrag`) are not served (docs/core/desktop-bridges.md section 4).

use crate::clip::{file_uri_path, Clip, Item, UriMap, TEXT_PLAIN, TEXT_UTF8, TEXT_X11, URI_LIST};

pub const ACTION_DRAG_STARTED: i32 = 1;
pub const ACTION_DRAG_LOCATION: i32 = 2;
pub const ACTION_DROP: i32 = 3;
pub const ACTION_DRAG_ENDED: i32 = 4;
pub const ACTION_DRAG_ENTERED: i32 = 5;
pub const ACTION_DRAG_EXITED: i32 = 6;

/// One `DragEvent` to deliver to the window.
#[derive(Clone, Debug, PartialEq)]
pub struct DragEventSpec {
    pub action: i32,
    pub x: f32,
    pub y: f32,
    /// the data (only `ACTION_DROP`)
    pub clip: Option<Clip>,
    /// what the description says (every action but `ENDED`)
    pub description: Option<Vec<String>>,
    /// `ENDED`: whether the drop was consumed
    pub result: bool,
}

/// What a drop carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Payload {
    Text(String),
    Uris(Vec<String>),
}

impl Payload {
    pub fn mime_types(&self) -> Vec<String> {
        match self {
            Payload::Text(_) => vec![TEXT_PLAIN.into()],
            Payload::Uris(_) => vec![URI_LIST.into()],
        }
    }

    pub fn into_clip(self) -> Clip {
        let types = self.mime_types();
        match self {
            Payload::Text(t) => Clip { label: Some("Dropped text".into()), mime_types: types, items: vec![Item { text: Some(t), ..Default::default() }], sensitive: false },
            Payload::Uris(u) => Clip { label: Some("Dropped files".into()), mime_types: types, items: u.into_iter().map(|u| Item { uri: Some(u), ..Default::default() }).collect(), sensitive: false },
        }
    }
}

/// The payload of the types a drop was read in (`rbwayland::data::DROP_WANTED` order): files and links first, then text.
pub fn parse_drop(data: &[(String, Vec<u8>)], map: &dyn UriMap) -> Option<Payload> {
    let get = |m: &str| data.iter().find(|(k, _)| k.eq_ignore_ascii_case(m)).map(|(_, v)| String::from_utf8_lossy(v).to_string());
    if let Some(list) = get(URI_LIST) {
        let uris: Vec<String> = list
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| match file_uri_path(l) {
                Some(p) => map.to_android(&p),
                None => Some(l.to_string()),
            })
            .collect();
        if !uris.is_empty() {
            return Some(Payload::Uris(uris));
        }
    }
    for m in [TEXT_UTF8, TEXT_PLAIN, TEXT_X11] {
        if let Some(t) = get(m) {
            let t = t.trim_end_matches('\0').to_string();
            if !t.is_empty() {
                return Some(Payload::Text(t));
            }
        }
    }
    None
}

/// What the drag offers, as the description of `ACTION_DRAG_STARTED`.
pub fn description_of(mimes: &[String]) -> Vec<String> {
    let mut out = vec![];
    if mimes.iter().any(|m| m == URI_LIST) {
        out.push(URI_LIST.to_string());
    }
    if mimes.iter().any(|m| m.starts_with("text/plain") || m == "UTF8_STRING") {
        out.push(TEXT_PLAIN.to_string());
    }
    if out.is_empty() {
        out = mimes.to_vec();
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Over,
    Dropped,
}

/// The drag of one window.
#[derive(Debug)]
pub struct Session {
    phase: Phase,
    description: Vec<String>,
    last: (f32, f32),
}

impl Default for Session {
    fn default() -> Self {
        Session { phase: Phase::Idle, description: vec![], last: (0.0, 0.0) }
    }
}

impl Session {
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Idle
    }

    fn spec(&self, action: i32, x: f32, y: f32) -> DragEventSpec {
        DragEventSpec { action, x, y, clip: None, description: Some(self.description.clone()), result: false }
    }

    /// The drag came over the window.
    pub fn enter(&mut self, x: f32, y: f32, mimes: &[String]) -> Vec<DragEventSpec> {
        self.phase = Phase::Over;
        self.description = description_of(mimes);
        self.last = (x, y);
        vec![self.spec(ACTION_DRAG_STARTED, 0.0, 0.0), self.spec(ACTION_DRAG_ENTERED, x, y), self.spec(ACTION_DRAG_LOCATION, x, y)]
    }

    pub fn motion(&mut self, x: f32, y: f32) -> Vec<DragEventSpec> {
        if self.phase != Phase::Over {
            return vec![];
        }
        self.last = (x, y);
        vec![self.spec(ACTION_DRAG_LOCATION, x, y)]
    }

    /// The drag left (or was cancelled).
    pub fn leave(&mut self) -> Vec<DragEventSpec> {
        if self.phase != Phase::Over {
            return vec![];
        }
        self.phase = Phase::Idle;
        let mut ended = self.spec(ACTION_DRAG_ENDED, 0.0, 0.0);
        ended.description = None;
        vec![self.spec(ACTION_DRAG_EXITED, 0.0, 0.0), ended]
    }

    /// The payload arrived: the `DROP` event (the app answers through `reportDropResult`, then [`Session::result`]).
    pub fn drop_data(&mut self, x: f32, y: f32, payload: Payload) -> Vec<DragEventSpec> {
        if self.phase != Phase::Over {
            return vec![];
        }
        self.phase = Phase::Dropped;
        let mut d = self.spec(ACTION_DROP, x, y);
        d.clip = Some(payload.into_clip());
        vec![d]
    }

    /// `reportDropResult(consumed)`: the drag is over.
    pub fn result(&mut self, consumed: bool) -> Vec<DragEventSpec> {
        if self.phase != Phase::Dropped {
            return vec![];
        }
        self.phase = Phase::Idle;
        vec![DragEventSpec { action: ACTION_DRAG_ENDED, x: 0.0, y: 0.0, clip: None, description: None, result: consumed }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::NoFiles;

    fn ms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_drop_is_started_entered_located_dropped_ended() {
        let mut s = Session::default();
        let e = s.enter(10.0, 20.0, &ms(&["text/plain;charset=utf-8", "text/html"]));
        assert_eq!(e.iter().map(|e| e.action).collect::<Vec<_>>(), [ACTION_DRAG_STARTED, ACTION_DRAG_ENTERED, ACTION_DRAG_LOCATION]);
        assert_eq!(e[1].description.as_deref(), Some(&[TEXT_PLAIN.to_string()][..]));
        assert_eq!((e[2].x, e[2].y), (10.0, 20.0));
        assert_eq!(s.motion(12.0, 22.0)[0].action, ACTION_DRAG_LOCATION);
        let d = s.drop_data(12.0, 22.0, Payload::Text("hi".into()));
        assert_eq!(d[0].action, ACTION_DROP);
        assert_eq!(d[0].clip.as_ref().unwrap().items[0].text.as_deref(), Some("hi"));
        assert!(s.motion(1.0, 1.0).is_empty(), "no location after the drop");
        let end = s.result(true);
        assert_eq!((end[0].action, end[0].result), (ACTION_DRAG_ENDED, true));
        assert!(!s.is_active());
        assert!(s.result(true).is_empty());
    }

    #[test]
    fn leaving_exits_and_ends_without_a_result() {
        let mut s = Session::default();
        s.enter(0.0, 0.0, &ms(&[URI_LIST]));
        let e = s.leave();
        assert_eq!(e.iter().map(|e| e.action).collect::<Vec<_>>(), [ACTION_DRAG_EXITED, ACTION_DRAG_ENDED]);
        assert!(!e[1].result);
        assert!(s.leave().is_empty());
        assert!(s.drop_data(0.0, 0.0, Payload::Text("x".into())).is_empty(), "a drop without a drag is ignored");
    }

    struct Files;
    impl UriMap for Files {
        fn to_linux(&self, _: &str) -> Option<String> {
            None
        }
        fn to_android(&self, p: &str) -> Option<String> {
            p.strip_prefix("/home/u/").map(|r| format!("content://com.rubisco.files.documents/document/home%3A{r}"))
        }
    }

    #[test]
    fn payload_prefers_files_then_text_and_drops_unshared_files() {
        let d = |v: &[(&str, &str)]| v.iter().map(|(k, b)| (k.to_string(), b.as_bytes().to_vec())).collect::<Vec<_>>();
        let p = parse_drop(&d(&[(URI_LIST, "file:///home/u/a.txt\r\nhttps://x.org/\r\nfile:///etc/shadow\r\n"), (TEXT_PLAIN, "ignored")]), &Files).unwrap();
        assert_eq!(p, Payload::Uris(vec!["content://com.rubisco.files.documents/document/home%3Aa.txt".into(), "https://x.org/".into()]), "a file outside the shared directories is not handed over");
        assert_eq!(parse_drop(&d(&[(URI_LIST, "file:///etc/shadow\r\n"), (TEXT_PLAIN, "fallback")]), &Files), Some(Payload::Text("fallback".into())));
        assert_eq!(parse_drop(&d(&[(TEXT_UTF8, "x\0")]), &NoFiles), Some(Payload::Text("x".into())));
        assert_eq!(parse_drop(&d(&[]), &NoFiles), None);
        let c = Payload::Uris(vec!["a".into()]).into_clip();
        assert_eq!(c.mime_types, [URI_LIST]);
    }
}
