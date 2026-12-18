//! Android `MediaSession`s on the session bus as MPRIS players (`org.mpris.MediaPlayer2`), so the Rubisco shell's media controls, the
//! keyboard's media keys, lock-screen controls and every MPRIS client (`playerctl`, GNOME / KDE widgets) work with Android players
//! (NewPipe, VLC...).
//!
//! One [`Player`] per session: its OWN D-Bus connection owning `org.mpris.MediaPlayer2.rbandroid.<package>[.i<N>]` (MPRIS names the
//! player by bus name, and every player serves the same object path `/org/mpris/MediaPlayer2`, so one connection each). State comes
//! from the app (`ISession.setMetadata` / `setPlaybackState` / `setActive`), commands go back to the app's `ISessionCallback`
//! through a [`CommandSink`]. Position is extrapolated like Android's own controllers do (`PlaybackState.getPosition`).
//!
//! Mapping (docs/core/desktop-bridges.md section 5):
//!
//! | MPRIS | Android |
//! |---|---|
//! | `PlaybackStatus` | `STATE_PLAYING / BUFFERING / FAST_FORWARDING / REWINDING / SKIPPING_*` = Playing; `PAUSED / CONNECTING` = Paused; `STOPPED / NONE / ERROR` = Stopped |
//! | `Position`, `Rate` | `PlaybackState.position` + (now - updateTime) x speed while playing; `speed` |
//! | `Metadata` | `METADATA_KEY_TITLE / ARTIST / ALBUM / ALBUM_ARTIST / DURATION / ART_URI / TRACK_NUMBER / GENRE / MEDIA_ID` (display title / subtitle as fallbacks) |
//! | `CanGoNext / CanGoPrevious / CanPlay / CanPause / CanSeek` | `ACTION_SKIP_TO_NEXT / SKIP_TO_PREVIOUS / PLAY(+PLAY_PAUSE) / PAUSE(+PLAY_PAUSE) / SEEK_TO` bits of `PlaybackState.actions` |
//! | `Play / Pause / PlayPause / Stop / Next / Previous / Seek / SetPosition / OpenUri` | `onPlay / onPause / onPlay or onPause by state / onStop / onSkipToNext / onSkipToPrevious / onSeekTo(position + offset) / onSeekTo / onPlayFromUri` |
//! | `Raise` | the app's window to the front (`CommandSink::raise`) |

use std::sync::{Arc, Mutex};

use rbshell::dbus::{Bus, BusConfig, Message, MethodError, MethodResult, ObjectHandler, Type, Value};

pub const PATH: &str = "/org/mpris/MediaPlayer2";
pub const IFACE_ROOT: &str = "org.mpris.MediaPlayer2";
pub const IFACE_PLAYER: &str = "org.mpris.MediaPlayer2.Player";
pub const IFACE_PROPS: &str = "org.freedesktop.DBus.Properties";
pub const NAME_PREFIX: &str = "org.mpris.MediaPlayer2.rbandroid.";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

// `PlaybackState`
pub const STATE_NONE: i32 = 0;
pub const STATE_STOPPED: i32 = 1;
pub const STATE_PAUSED: i32 = 2;
pub const STATE_PLAYING: i32 = 3;
pub const STATE_FAST_FORWARDING: i32 = 4;
pub const STATE_REWINDING: i32 = 5;
pub const STATE_BUFFERING: i32 = 6;
pub const STATE_ERROR: i32 = 7;
pub const STATE_CONNECTING: i32 = 8;
pub const STATE_SKIPPING_TO_PREVIOUS: i32 = 9;
pub const STATE_SKIPPING_TO_NEXT: i32 = 10;
pub const STATE_SKIPPING_TO_QUEUE_ITEM: i32 = 11;
pub const ACTION_STOP: i64 = 1;
pub const ACTION_PAUSE: i64 = 2;
pub const ACTION_PLAY: i64 = 4;
pub const ACTION_REWIND: i64 = 8;
pub const ACTION_SKIP_TO_PREVIOUS: i64 = 16;
pub const ACTION_SKIP_TO_NEXT: i64 = 32;
pub const ACTION_FAST_FORWARD: i64 = 64;
pub const ACTION_SEEK_TO: i64 = 256;
pub const ACTION_PLAY_PAUSE: i64 = 512;
pub const ACTION_PLAY_FROM_URI: i64 = 8192;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Metadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub display_title: Option<String>,
    pub display_subtitle: Option<String>,
    pub art_uri: Option<String>,
    pub media_id: Option<String>,
    pub track_number: Option<i64>,
    pub duration_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playback {
    pub state: i32,
    pub position_ms: i64,
    /// `SystemClock.elapsedRealtime()` of the update
    pub update_time_ms: i64,
    pub speed: f32,
    pub actions: i64,
}

impl Default for Playback {
    fn default() -> Self {
        Playback { state: STATE_NONE, position_ms: 0, update_time_ms: 0, speed: 1.0, actions: 0 }
    }
}

impl Playback {
    pub fn status(&self) -> &'static str {
        match self.state {
            STATE_PLAYING | STATE_BUFFERING | STATE_FAST_FORWARDING | STATE_REWINDING | STATE_SKIPPING_TO_PREVIOUS | STATE_SKIPPING_TO_NEXT | STATE_SKIPPING_TO_QUEUE_ITEM => "Playing",
            STATE_PAUSED | STATE_CONNECTING => "Paused",
            _ => "Stopped",
        }
    }

    /// `PlaybackState.getPosition`-style extrapolation (ms).
    pub fn position_at(&self, now_ms: i64, duration_ms: Option<i64>) -> i64 {
        let mut p = self.position_ms;
        if matches!(self.state, STATE_PLAYING | STATE_FAST_FORWARDING | STATE_REWINDING) && self.update_time_ms > 0 && now_ms >= self.update_time_ms {
            p += ((now_ms - self.update_time_ms) as f64 * self.speed as f64) as i64;
        }
        if let Some(d) = duration_ms.filter(|d| *d > 0) {
            p = p.min(d);
        }
        p.max(0)
    }

    fn can_play(&self) -> bool {
        self.actions & (ACTION_PLAY | ACTION_PLAY_PAUSE) != 0
    }
    fn can_pause(&self) -> bool {
        self.actions & (ACTION_PAUSE | ACTION_PLAY_PAUSE) != 0
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SessionState {
    pub package: String,
    /// the app's label (the player's `Identity`)
    pub label: String,
    /// `DesktopEntry` (the app's `.desktop` file without the suffix)
    pub desktop_entry: String,
    pub active: bool,
    pub metadata: Metadata,
    pub playback: Playback,
}

/// What a client asked of the player.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    FastForward,
    Rewind,
    SeekTo(i64),
    PlayFromUri(String),
    Raise,
}

/// The app's end: `ISessionCallback` in `rbserver`.
pub trait CommandSink: Send + Sync {
    fn command(&self, c: Command);
}

/// `SystemClock.elapsedRealtime()` in ms.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// A bus-name element: `[A-Za-z0-9_]`, not starting with a digit.
pub fn name_element(package: &str) -> String {
    let mut s: String = package.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if s.is_empty() || s.as_bytes()[0].is_ascii_digit() {
        s.insert(0, '_');
    }
    s
}

fn track_path(s: &SessionState) -> String {
    match &s.metadata.media_id {
        Some(id) if !id.is_empty() => {
            let mut h: u32 = 2166136261;
            for b in id.bytes() {
                h = (h ^ b as u32).wrapping_mul(16777619);
            }
            format!("/org/rbandroid/track/{h:08x}")
        }
        _ if s.metadata.title.is_some() || s.metadata.display_title.is_some() => "/org/rbandroid/track/0".into(),
        _ => NO_TRACK.into(),
    }
}

fn metadata_value(s: &SessionState) -> Value {
    let m = &s.metadata;
    let mut kv: Vec<(&str, Value)> = vec![("mpris:trackid", Value::ObjectPath(track_path(s)))];
    if let Some(d) = m.duration_ms.filter(|d| *d > 0) {
        kv.push(("mpris:length", Value::x(d * 1000)));
    }
    if let Some(a) = &m.art_uri {
        kv.push(("mpris:artUrl", Value::s(a.clone())));
    }
    if let Some(t) = m.title.clone().or_else(|| m.display_title.clone()) {
        kv.push(("xesam:title", Value::s(t)));
    }
    if let Some(a) = m.artist.clone().or_else(|| m.display_subtitle.clone()) {
        kv.push(("xesam:artist", Value::strings([a])));
    }
    if let Some(a) = &m.album {
        kv.push(("xesam:album", Value::s(a.clone())));
    }
    if let Some(a) = &m.album_artist {
        kv.push(("xesam:albumArtist", Value::strings([a.clone()])));
    }
    if let Some(g) = &m.genre {
        kv.push(("xesam:genre", Value::strings([g.clone()])));
    }
    if let Some(n) = m.track_number {
        kv.push(("xesam:trackNumber", Value::i(n as i32)));
    }
    Value::dict_sv(kv)
}

/// Every property of `iface` as `(name, value)` (not yet wrapped in variants).
pub fn properties(iface: &str, s: &SessionState, now_ms: i64) -> Vec<(&'static str, Value)> {
    let p = &s.playback;
    match iface {
        IFACE_ROOT => vec![
            ("CanQuit", Value::b(false)),
            ("CanRaise", Value::b(true)),
            ("HasTrackList", Value::b(false)),
            ("Identity", Value::s(s.label.clone())),
            ("DesktopEntry", Value::s(s.desktop_entry.clone())),
            ("SupportedUriSchemes", Value::strings(Vec::<String>::new())),
            ("SupportedMimeTypes", Value::strings(Vec::<String>::new())),
        ],
        IFACE_PLAYER => vec![
            ("PlaybackStatus", Value::s(p.status())),
            ("LoopStatus", Value::s("None")),
            ("Rate", Value::F64(if p.speed > 0.0 { p.speed as f64 } else { 1.0 })),
            ("Shuffle", Value::b(false)),
            ("Metadata", metadata_value(s)),
            ("Volume", Value::F64(1.0)),
            ("Position", Value::x(p.position_at(now_ms, s.metadata.duration_ms) * 1000)),
            ("MinimumRate", Value::F64(1.0)),
            ("MaximumRate", Value::F64(1.0)),
            ("CanGoNext", Value::b(p.actions & ACTION_SKIP_TO_NEXT != 0)),
            ("CanGoPrevious", Value::b(p.actions & ACTION_SKIP_TO_PREVIOUS != 0)),
            ("CanPlay", Value::b(p.can_play())),
            ("CanPause", Value::b(p.can_pause())),
            ("CanSeek", Value::b(p.actions & ACTION_SEEK_TO != 0)),
            ("CanControl", Value::b(s.active)),
        ],
        _ => vec![],
    }
}

/// The properties whose change is announced with `PropertiesChanged` (`Position` is never: clients poll it, and `Seeked` says jumps).
fn announced(iface: &str, s: &SessionState) -> Vec<(&'static str, Value)> {
    properties(iface, s, 0).into_iter().filter(|(n, _)| *n != "Position").collect()
}

const INTROSPECT: &str = r#"<interface name="org.mpris.MediaPlayer2">
 <method name="Raise"/><method name="Quit"/>
 <property name="CanQuit" type="b" access="read"/><property name="CanRaise" type="b" access="read"/>
 <property name="HasTrackList" type="b" access="read"/><property name="Identity" type="s" access="read"/>
 <property name="DesktopEntry" type="s" access="read"/>
 <property name="SupportedUriSchemes" type="as" access="read"/><property name="SupportedMimeTypes" type="as" access="read"/>
</interface>
<interface name="org.mpris.MediaPlayer2.Player">
 <method name="Next"/><method name="Previous"/><method name="Pause"/><method name="PlayPause"/><method name="Stop"/><method name="Play"/>
 <method name="Seek"><arg direction="in" type="x"/></method>
 <method name="SetPosition"><arg direction="in" type="o"/><arg direction="in" type="x"/></method>
 <method name="OpenUri"><arg direction="in" type="s"/></method>
 <signal name="Seeked"><arg type="x"/></signal>
 <property name="PlaybackStatus" type="s" access="read"/><property name="LoopStatus" type="s" access="readwrite"/>
 <property name="Rate" type="d" access="readwrite"/><property name="Shuffle" type="b" access="readwrite"/>
 <property name="Metadata" type="a{sv}" access="read"/><property name="Volume" type="d" access="readwrite"/>
 <property name="Position" type="x" access="read"/><property name="MinimumRate" type="d" access="read"/>
 <property name="MaximumRate" type="d" access="read"/><property name="CanGoNext" type="b" access="read"/>
 <property name="CanGoPrevious" type="b" access="read"/><property name="CanPlay" type="b" access="read"/>
 <property name="CanPause" type="b" access="read"/><property name="CanSeek" type="b" access="read"/>
 <property name="CanControl" type="b" access="read"/>
</interface>
<interface name="org.freedesktop.DBus.Properties">
 <method name="Get"><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="out" type="v"/></method>
 <method name="GetAll"><arg direction="in" type="s"/><arg direction="out" type="a{sv}"/></method>
 <method name="Set"><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="in" type="v"/></method>
 <signal name="PropertiesChanged"><arg type="s"/><arg type="a{sv}"/><arg type="as"/></signal>
</interface>"#;

struct Shared {
    state: Mutex<SessionState>,
    sink: Arc<dyn CommandSink>,
    clock: Clock,
}

struct Object(Arc<Shared>);

impl ObjectHandler for Object {
    fn introspect(&self) -> String {
        INTROSPECT.into()
    }

    fn call(&self, m: &Message) -> MethodResult {
        let (iface, member) = (m.interface.as_deref().unwrap_or(""), m.member.as_deref().unwrap_or(""));
        let now = (self.0.clock)();
        let st = self.0.state.lock().unwrap().clone();
        match (iface, member) {
            (IFACE_PROPS, "Get") => {
                let (i, p) = (arg_str(m, 0)?, arg_str(m, 1)?);
                let all = properties(i, &st, now);
                match all.into_iter().find(|(n, _)| *n == p) {
                    Some((_, v)) => Ok(vec![Value::variant(v)]),
                    None => Err(MethodError::new("org.freedesktop.DBus.Error.InvalidArgs", format!("no property {p} on {i}"))),
                }
            }
            (IFACE_PROPS, "GetAll") => {
                let i = arg_str(m, 0)?;
                Ok(vec![Value::dict_sv(properties(i, &st, now))])
            }
            (IFACE_PROPS, "Set") => {
                // Volume, Rate, LoopStatus, Shuffle: accepted and ignored (an Android session has no such controls), the rest is read-only
                let (i, p) = (arg_str(m, 0)?, arg_str(m, 1)?);
                if matches!((i, p), (IFACE_PLAYER, "Volume" | "Rate" | "LoopStatus" | "Shuffle")) {
                    Ok(vec![])
                } else {
                    Err(MethodError::new("org.freedesktop.DBus.Error.PropertyReadOnly", format!("{p} is read-only")))
                }
            }
            (IFACE_ROOT, "Raise") => {
                self.0.sink.command(Command::Raise);
                Ok(vec![])
            }
            (IFACE_ROOT, "Quit") => Ok(vec![]),
            (IFACE_PLAYER, _) => self.player_method(member, m, &st, now),
            _ => Err(MethodError::unknown_method(member)),
        }
    }
}

fn arg_str(m: &Message, i: usize) -> Result<&str, MethodError> {
    m.body.get(i).and_then(Value::as_str).ok_or_else(|| MethodError::invalid_args(format!("argument {i} must be a string")))
}

fn arg_i64(m: &Message, i: usize) -> Result<i64, MethodError> {
    m.body.get(i).and_then(Value::as_i64).ok_or_else(|| MethodError::invalid_args(format!("argument {i} must be an int64")))
}

impl Object {
    fn player_method(&self, member: &str, m: &Message, st: &SessionState, now: i64) -> MethodResult {
        let p = &st.playback;
        let send = |c: Command| {
            self.0.sink.command(c);
            Ok(vec![])
        };
        match member {
            "Play" => send(Command::Play),
            "Pause" => send(Command::Pause),
            "PlayPause" => send(if p.status() == "Playing" { Command::Pause } else { Command::Play }),
            "Stop" => send(Command::Stop),
            "Next" => send(Command::Next),
            "Previous" => send(Command::Previous),
            "Seek" => {
                let off = arg_i64(m, 0)?;
                let to = (p.position_at(now, st.metadata.duration_ms) + off / 1000).max(0);
                send(Command::SeekTo(to))
            }
            "SetPosition" => {
                let track = m.body.first().and_then(Value::as_str).unwrap_or("");
                if track != track_path(st) {
                    return Ok(vec![]); // the track changed meanwhile: MPRIS says ignore
                }
                let pos = arg_i64(m, 1)?;
                if pos < 0 || st.metadata.duration_ms.is_some_and(|d| pos / 1000 > d) {
                    return Ok(vec![]);
                }
                send(Command::SeekTo(pos / 1000))
            }
            "OpenUri" => send(Command::PlayFromUri(arg_str(m, 0)?.to_string())),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

/// One MPRIS player on its own bus connection.
pub struct Player {
    bus: Bus,
    shared: Arc<Shared>,
    name: String,
}

impl Player {
    /// Connects to `address` (`None` = the session bus), exports the object and owns the name. `instance` > 0 adds `.i<N>`.
    pub fn start(address: Option<&str>, state: SessionState, instance: u32, sink: Arc<dyn CommandSink>, clock: Clock) -> Player {
        let name = format!("{NAME_PREFIX}{}{}", name_element(&state.package), if instance > 0 { format!(".i{instance}") } else { String::new() });
        let mut cfg = BusConfig::default();
        cfg.address = address.map(str::to_string);
        cfg.label = format!("mpris-{}", state.package);
        let bus = Bus::connect(cfg);
        let shared = Arc::new(Shared { state: Mutex::new(state), sink, clock });
        bus.export(PATH, Arc::new(Object(shared.clone())));
        bus.request_name(&name, rbshell::dbus::NAME_FLAG_DO_NOT_QUEUE);
        Player { bus, shared, name }
    }

    pub fn bus_name(&self) -> &str {
        &self.name
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    pub fn state(&self) -> SessionState {
        self.shared.state.lock().unwrap().clone()
    }

    /// Changes the state and announces what changed (`PropertiesChanged`, and `Seeked` when the position jumped).
    pub fn update(&self, f: impl FnOnce(&mut SessionState)) {
        let now = (self.shared.clock)();
        let (old, new) = {
            let mut st = self.shared.state.lock().unwrap();
            let old = st.clone();
            f(&mut st);
            (old, st.clone())
        };
        for iface in [IFACE_ROOT, IFACE_PLAYER] {
            let (a, b) = (announced(iface, &old), announced(iface, &new));
            let changed: Vec<(&str, Value)> = b.iter().filter(|(n, v)| a.iter().find(|(m, _)| m == n).is_none_or(|(_, o)| o != v)).map(|(n, v)| (*n, v.clone())).collect();
            if !changed.is_empty() {
                let _ = self.bus.emit(PATH, IFACE_PROPS, "PropertiesChanged", vec![Value::s(iface), Value::dict_sv(changed), Value::Array(Type::Str, vec![])]);
            }
        }
        // a jump of the position that playing alone does not explain
        let (po, pn) = (old.playback.position_at(now, old.metadata.duration_ms), new.playback.position_at(now, new.metadata.duration_ms));
        let jumped = (pn - po).abs() > 1500 && (old.playback.position_ms != new.playback.position_ms || old.playback.update_time_ms != new.playback.update_time_ms);
        if jumped || old.metadata.media_id != new.metadata.media_id && old.metadata.media_id.is_some() {
            let _ = self.bus.emit(PATH, IFACE_PLAYER, "Seeked", vec![Value::x(pn * 1000)]);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.bus.unexport(PATH);
        self.bus.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(state: i32, pos: i64, upd: i64, speed: f32, actions: i64) -> SessionState {
        SessionState {
            package: "org.schabi.newpipe".into(),
            label: "NewPipe".into(),
            desktop_entry: "waydroid.org.schabi.newpipe".into(),
            active: true,
            metadata: Metadata { title: Some("Song".into()), artist: Some("Band".into()), duration_ms: Some(200_000), media_id: Some("yt:abc".into()), ..Default::default() },
            playback: Playback { state, position_ms: pos, update_time_ms: upd, speed, actions },
        }
    }

    fn get(props: &[(&'static str, Value)], n: &str) -> Value {
        props.iter().find(|(k, _)| *k == n).unwrap().1.clone()
    }

    #[test]
    fn status_mapping_covers_every_state() {
        let m = |s| Playback { state: s, ..Default::default() }.status();
        assert_eq!([m(STATE_PLAYING), m(STATE_BUFFERING), m(STATE_FAST_FORWARDING), m(STATE_SKIPPING_TO_NEXT)], ["Playing"; 4]);
        assert_eq!([m(STATE_PAUSED), m(STATE_CONNECTING)], ["Paused"; 2]);
        assert_eq!([m(STATE_NONE), m(STATE_STOPPED), m(STATE_ERROR)], ["Stopped"; 3]);
    }

    #[test]
    fn position_extrapolates_only_while_moving_and_stays_inside_the_track() {
        let p = Playback { state: STATE_PLAYING, position_ms: 10_000, update_time_ms: 1_000, speed: 2.0, actions: 0 };
        assert_eq!(p.position_at(1_000, None), 10_000);
        assert_eq!(p.position_at(4_000, None), 16_000, "3 s at 2x");
        assert_eq!(p.position_at(4_000, Some(12_000)), 12_000, "clamped to the duration");
        let paused = Playback { state: STATE_PAUSED, ..p.clone() };
        assert_eq!(paused.position_at(9_000, None), 10_000);
        assert_eq!(p.position_at(500, None), 10_000, "an update from the future does not run backwards");
    }

    #[test]
    fn properties_follow_the_actions_and_the_metadata() {
        let s = st(STATE_PLAYING, 5_000, 100, 1.0, ACTION_PAUSE | ACTION_SKIP_TO_NEXT | ACTION_SEEK_TO);
        let p = properties(IFACE_PLAYER, &s, 2_100);
        assert_eq!(get(&p, "PlaybackStatus"), Value::s("Playing"));
        assert_eq!(get(&p, "Position"), Value::x(7_000_000), "5 s + 2 s, in microseconds");
        assert_eq!((get(&p, "CanGoNext"), get(&p, "CanGoPrevious"), get(&p, "CanPause"), get(&p, "CanPlay"), get(&p, "CanSeek")), (Value::b(true), Value::b(false), Value::b(true), Value::b(false), Value::b(true)));
        let md = get(&p, "Metadata");
        let d = md.as_dict().unwrap();
        let find = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| (*v).clone());
        assert_eq!(find("xesam:title").unwrap().as_str(), Some("Song"));
        assert_eq!(find("xesam:artist").unwrap().as_string_array(), Some(vec!["Band".to_string()]));
        assert_eq!(find("mpris:length").unwrap().as_i64(), Some(200_000_000));
        assert!(find("mpris:trackid").unwrap().as_str().unwrap().starts_with("/org/rbandroid/track/"));
        let root = properties(IFACE_ROOT, &s, 0);
        assert_eq!(get(&root, "Identity"), Value::s("NewPipe"));
        assert_eq!(get(&root, "DesktopEntry"), Value::s("waydroid.org.schabi.newpipe"));
        assert_eq!(get(&root, "CanQuit"), Value::b(false));
        // PLAY_PAUSE alone enables both
        let s2 = st(STATE_PAUSED, 0, 0, 1.0, ACTION_PLAY_PAUSE);
        let p2 = properties(IFACE_PLAYER, &s2, 0);
        assert_eq!((get(&p2, "CanPlay"), get(&p2, "CanPause")), (Value::b(true), Value::b(true)));
        // no metadata: the "no track" path
        let mut s3 = s;
        s3.metadata = Metadata::default();
        let d3 = get(&properties(IFACE_PLAYER, &s3, 0), "Metadata");
        assert_eq!(d3.as_dict().unwrap().iter().find(|(n, _)| n == "mpris:trackid").unwrap().1.as_str(), Some(NO_TRACK));
    }

    #[test]
    fn bus_names_are_valid_elements() {
        assert_eq!(name_element("org.schabi.newpipe"), "org_schabi_newpipe");
        assert_eq!(name_element("1app"), "_1app");
        assert_eq!(name_element("a-b"), "a_b");
    }

    #[derive(Default)]
    struct Rec(Mutex<Vec<Command>>);
    impl CommandSink for Rec {
        fn command(&self, c: Command) {
            self.0.lock().unwrap().push(c);
        }
    }

    fn call(o: &Object, iface: &str, member: &str, body: Vec<Value>) -> MethodResult {
        let mut m = Message::method_call("x", PATH, iface, member);
        m.body = body;
        o.call(&m)
    }

    #[test]
    fn methods_become_commands() {
        let rec = Arc::new(Rec::default());
        let s = st(STATE_PLAYING, 10_000, 0, 1.0, ACTION_PLAY | ACTION_PAUSE | ACTION_SEEK_TO);
        let sh = Arc::new(Shared { state: Mutex::new(s.clone()), sink: rec.clone(), clock: Arc::new(|| 5_000) });
        let o = Object(sh.clone());
        let track = track_path(&s);
        for m in ["Play", "Pause", "Stop", "Next", "Previous", "PlayPause"] {
            call(&o, IFACE_PLAYER, m, vec![]).unwrap();
        }
        call(&o, IFACE_ROOT, "Raise", vec![]).unwrap();
        call(&o, IFACE_PLAYER, "Seek", vec![Value::x(-3_000_000)]).unwrap();
        call(&o, IFACE_PLAYER, "SetPosition", vec![Value::ObjectPath(track.clone()), Value::x(60_000_000)]).unwrap();
        call(&o, IFACE_PLAYER, "SetPosition", vec![Value::ObjectPath("/other".into()), Value::x(1_000_000)]).unwrap();
        call(&o, IFACE_PLAYER, "SetPosition", vec![Value::ObjectPath(track), Value::x(999_000_000)]).unwrap();
        call(&o, IFACE_PLAYER, "OpenUri", vec![Value::s("https://x.org/a.mp3")]).unwrap();
        assert_eq!(
            *rec.0.lock().unwrap(),
            vec![
                Command::Play,
                Command::Pause,
                Command::Stop,
                Command::Next,
                Command::Previous,
                Command::Pause, // PlayPause while playing
                Command::Raise,
                Command::SeekTo(7_000), // 10 s (no update time: not extrapolated) - 3 s
                Command::SeekTo(60_000),
                Command::PlayFromUri("https://x.org/a.mp3".into()),
            ],
            "a stale track id and an out-of-range position are ignored"
        );
        assert!(call(&o, IFACE_PLAYER, "Nope", vec![]).is_err());
    }

    #[test]
    fn properties_interface_get_getall_set() {
        let rec = Arc::new(Rec::default());
        let sh = Arc::new(Shared { state: Mutex::new(st(STATE_PAUSED, 0, 0, 1.0, ACTION_PLAY)), sink: rec, clock: Arc::new(|| 0) });
        let o = Object(sh);
        let r = call(&o, IFACE_PROPS, "Get", vec![Value::s(IFACE_PLAYER), Value::s("PlaybackStatus")]).unwrap();
        assert_eq!(r[0], Value::variant(Value::s("Paused")));
        let all = call(&o, IFACE_PROPS, "GetAll", vec![Value::s(IFACE_PLAYER)]).unwrap();
        assert!(all[0].as_dict().unwrap().iter().any(|(k, _)| k == "CanControl"));
        assert!(call(&o, IFACE_PROPS, "Get", vec![Value::s(IFACE_PLAYER), Value::s("Nope")]).is_err());
        assert!(call(&o, IFACE_PROPS, "Set", vec![Value::s(IFACE_PLAYER), Value::s("Volume"), Value::variant(Value::F64(0.5))]).is_ok());
        assert!(call(&o, IFACE_PROPS, "Set", vec![Value::s(IFACE_PLAYER), Value::s("Position"), Value::variant(Value::x(1))]).is_err());
        assert!(call(&o, IFACE_PROPS, "GetAll", vec![]).is_err());
    }
}
