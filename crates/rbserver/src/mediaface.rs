//! `media_session` (`android.media.session.ISessionManager`): `MediaSessionService` as far as an app that publishes a media session needs it
//! (`MediaSession` / `MediaSessionCompat`: NewPipe's `PlayerService.onCreate`, VLC, every music player).
//!
//! The AIDL files are not in the sparse checkout; the method tables of `ISessionManager`, `ISession`, `ISessionController` and
//! `ISessionCallback` come from the image's `framework.jar` (`mediaface_data.rs`, `tools/android/boot/gen_dexface.py`, see
//! `tools/android/boot/gen_mediaface.sh`).
//!
//! `createSession` hands the app a stateful `ISession` binder, whose `getController()` is an `ISessionController` binder and whose
//! `getBinderForSetQueue()` is a sink for the queue slices. `getSessions` (controller side, `MEDIA_CONTENT_CONTROL`) lists nothing: no
//! Android controller app is shown the sessions.
//!
//! **Sessions on the desktop** (docs/core/desktop-bridges.md section 5): the session's `setActive` / `setMetadata` / `setPlaybackState` are
//! parsed and kept ([`SessionRec`]); when the MPRIS bridge is on ([`enable_mpris`], `crate::deskglue`) an active session is an
//! `org.mpris.MediaPlayer2` player on the session bus (`rbdesk::mpris`) and the commands of the desktop (media keys, the shell's
//! controls, `playerctl`) are delivered to the app's `ISessionCallback` (`onPlay`, `onPause`, `onNext`, `onSeekTo`...).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rbabi_intent::Bundle;
use rbbinder::binder::{DeathRecipient, FnService};
use rbbinder::{Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};
use rbdesk::mpris::{self, Command, CommandSink, Metadata, Playback, SessionState};

use crate::facade::{Handler, TableFace};
use crate::mediaface_data::{SESSION, SESSIONCONTROLLER, SESSIONMANAGER};
use crate::stub::TraceLog;

pub const SERVICE: &str = "media_session";
pub const DESCRIPTOR: &str = "android.media.session.ISessionManager";
const SESSION_DESCRIPTOR: &str = "android.media.session.ISession";
const CONTROLLER_DESCRIPTOR: &str = "android.media.session.ISessionController";

static SESSIONS_CREATED: AtomicU64 = AtomicU64::new(0);

/// How many sessions were created (tests, diagnostics).
pub fn sessions_created() -> u64 {
    SESSIONS_CREATED.load(Ordering::Relaxed)
}


// ================================================================================================================
// sessions: state, parcels, MPRIS
// ================================================================================================================

/// What the MPRIS bridge needs of the system (`enable_mpris`).
pub struct MprisCfg {
    /// the session bus address (`None`: `$DBUS_SESSION_BUS_ADDRESS`)
    pub address: Option<String>,
    /// `(label of the app, desktop entry id)` of a package
    pub identity: Arc<dyn Fn(&str) -> (String, String) + Send + Sync>,
    /// bring the app's window to the front (`Raise`)
    pub raise: Arc<dyn Fn(&str) + Send + Sync>,
    /// `SystemClock.elapsedRealtime()` in ms
    pub clock: mpris::Clock,
}

static MPRIS: OnceLock<MprisCfg> = OnceLock::new();
static HUB: Mutex<Vec<Arc<SessionRec>>> = Mutex::new(Vec::new());

/// Turns the MPRIS bridge on (once). Sessions that are already active get their player.
pub fn enable_mpris(cfg: MprisCfg) {
    if MPRIS.set(cfg).is_ok() {
        let all: Vec<_> = HUB.lock().unwrap().clone();
        for r in all {
            r.sync_player();
        }
    }
}

/// The live sessions (tests, diagnostics): `(package, tag, state)`.
pub fn sessions() -> Vec<(String, String, SessionState)> {
    HUB.lock().unwrap().iter().map(|r| (r.package.clone(), r.tag.clone(), r.state.lock().unwrap().clone())).collect()
}

/// One `MediaSession` of an app.
pub struct SessionRec {
    pub package: String,
    pub tag: String,
    pub uid: i32,
    cb: SpIBinder,
    state: Mutex<SessionState>,
    player: Mutex<Option<mpris::Player>>,
}

struct SessionDeath(std::sync::Weak<SessionRec>);
impl DeathRecipient for SessionDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(r) = self.0.upgrade() {
            r.destroy();
        }
    }
}

impl CommandSink for SessionRec {
    fn command(&self, c: Command) {
        if c == Command::Raise {
            if let Some(m) = MPRIS.get() {
                (m.raise)(&self.package);
            }
            return;
        }
        // `ISessionCallback.onX(String packageName, int pid, int uid, ...)`: oneway; the caller is the system (the desktop's media keys)
        let (code, pos, uri): (u32, Option<i64>, Option<String>) = match c {
            Command::Play => (8, None, None),
            Command::PlayFromUri(u) => (11, None, Some(u)),
            Command::Pause => (13, None, None),
            Command::Stop => (14, None, None),
            Command::Next => (15, None, None),
            Command::Previous => (16, None, None),
            Command::FastForward => (17, None, None),
            Command::Rewind => (18, None, None),
            Command::SeekTo(p) => (19, Some(p), None),
            Command::Raise => return,
        };
        let mut d = Parcel::new();
        d.write_interface_token("android.media.session.ISessionCallback");
        d.write_string16(Some("android"));
        d.write_i32(std::process::id() as i32);
        d.write_i32(1000);
        if let Some(p) = pos {
            d.write_i64(p);
        }
        if let Some(u) = uri {
            rbbinder::parcelable::write_typed_object(&mut d, Some(&rbabi_intent::Uri::parse(&u)));
            rbbinder::parcelable::write_typed_object::<Bundle>(&mut d, None);
        }
        let _ = self.cb.transact(code, &d, FLAG_ONEWAY);
    }
}

impl SessionRec {
    fn sync_player(self: &Arc<Self>) {
        let Some(m) = MPRIS.get() else { return };
        // the instance number first, WITHOUT holding our own player lock (two sessions syncing at once would take the locks in opposite order)
        let instance = {
            let hub = HUB.lock().unwrap().clone();
            hub.iter().filter(|r| !Arc::ptr_eq(r, self) && r.package == self.package && r.player.try_lock().map(|p| p.is_some()).unwrap_or(true)).count() as u32
        };
        let st = {
            let mut st = self.state.lock().unwrap();
            let (label, entry) = (m.identity)(&self.package);
            st.label = label;
            st.desktop_entry = entry;
            st.clone()
        };
        let mut pl = self.player.lock().unwrap();
        if !st.active {
            *pl = None;
            return;
        }
        match pl.as_ref() {
            Some(p) => p.update(|s| *s = st),
            None => *pl = Some(mpris::Player::start(m.address.as_deref(), st, instance, self.clone(), m.clock.clone())),
        }
    }

    fn update(self: &Arc<Self>, f: impl FnOnce(&mut SessionState)) {
        f(&mut self.state.lock().unwrap());
        self.sync_player();
    }

    fn destroy(self: &Arc<Self>) {
        self.state.lock().unwrap().active = false;
        *self.player.lock().unwrap() = None;
        HUB.lock().unwrap().retain(|r| !Arc::ptr_eq(r, self));
    }
}

/// The fields MPRIS has from a `MediaMetadata` bundle. A session that publishes only `DISPLAY_*` text is shown by those.
pub fn metadata_from(b: &Bundle, duration: i64) -> Metadata {
    let t = |k: &str| b.get_char_sequence(&format!("android.media.metadata.{k}")).filter(|s| !s.is_empty()).map(str::to_string);
    let long = |k: &str| b.get(&format!("android.media.metadata.{k}")).and_then(|v| if let rbabi_intent::Value::Long(l) = v { Some(*l) } else { None });
    let dur = if duration > 0 { Some(duration) } else { long("DURATION").filter(|d| *d > 0) };
    Metadata {
        title: t("TITLE"),
        artist: t("ARTIST"),
        album: t("ALBUM"),
        album_artist: t("ALBUM_ARTIST"),
        genre: t("GENRE"),
        display_title: t("DISPLAY_TITLE"),
        display_subtitle: t("DISPLAY_SUBTITLE"),
        art_uri: t("ALBUM_ART_URI").or_else(|| t("ART_URI")).or_else(|| t("DISPLAY_ICON_URI")),
        media_id: t("MEDIA_ID"),
        track_number: long("TRACK_NUMBER"),
        duration_ms: dur,
    }
}

/// `ISession.setMetadata(in MediaMetadata metadata, long duration, String metadataDescription)`: the `MediaMetadata` is a typed object
/// holding one `Bundle` (`writeBundle`), then the duration.
pub fn parse_set_metadata(d: &mut Parcel) -> Option<Metadata> {
    if d.read_i32().ok()? == 0 {
        return Some(Metadata::default());
    }
    let b = Bundle::read_nullable(d).ok()?.unwrap_or_default();
    let duration = d.read_i64().ok()?;
    Some(metadata_from(&b, duration))
}

/// `PlaybackState.writeToParcel`: state, position, speed, updateTime, bufferedPosition, actions, (custom actions, active item, error,
/// extras: not needed). Verified against the image's `framework.jar` (dexdump of `PlaybackState.writeToParcel`).
pub fn parse_playback(d: &mut Parcel) -> Option<Playback> {
    if d.read_i32().ok()? == 0 {
        return Some(Playback::default());
    }
    let state = d.read_i32().ok()?;
    let position_ms = d.read_i64().ok()?;
    let speed = d.read_f32().ok()?;
    let update_time_ms = d.read_i64().ok()?;
    let _buffered = d.read_i64().ok()?;
    let actions = d.read_i64().ok()?;
    Some(Playback { state, position_ms, update_time_ms, speed, actions })
}

fn new_session(package: &str, tag: &str, uid: i32, cb: SpIBinder) -> Arc<SessionRec> {
    let rec = Arc::new(SessionRec {
        package: package.to_string(),
        tag: tag.to_string(),
        uid,
        cb: cb.clone(),
        state: Mutex::new(SessionState { package: package.to_string(), label: package.to_string(), ..Default::default() }),
        player: Mutex::new(None),
    });
    let _ = cb.link_to_death(Arc::new(SessionDeath(Arc::downgrade(&rec))));
    HUB.lock().unwrap().push(rec.clone());
    rec
}

fn pe(e: rbbinder::StatusT) -> Status {
    Status::Transport(e)
}

fn table(service: &str, descriptor: &str, rows: &[(&str, &str, bool)], log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(service, descriptor, log.clone());
    for (i, (name, ret, oneway)) in rows.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    f
}

fn ret_bool(v: bool) -> Handler {
    Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(v);
        Ok(())
    })
}

/// A binder that takes any transaction and answers "no exception" (`ParcelableListBinder`'s sink for `setQueue` slices).
fn sink_binder() -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: "android.media.session.ParcelableListBinder".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 })
}

/// The `ISession` of one app (`MediaSessionRecord.SessionStub`).
fn session(log: &Arc<TraceLog>, rec: Arc<SessionRec>) -> SpIBinder {
    SESSIONS_CREATED.fetch_add(1, Ordering::Relaxed);
    let controller = table("session_controller", CONTROLLER_DESCRIPTOR, SESSIONCONTROLLER, log).into_binder();
    let (r1, r2, r3, r4) = (rec.clone(), rec.clone(), rec.clone(), rec);
    table("session", SESSION_DESCRIPTOR, SESSION, log)
        // setActive(boolean)
        .handle("setActive", Box::new(move |d, r| {
            let on = d.read_i32().map_err(pe)? != 0;
            r1.update(|s| s.active = on);
            r.write_no_exception();
            Ok(())
        }))
        // setMetadata(in MediaMetadata metadata, long duration, String metadataDescription)
        .handle("setMetadata", Box::new(move |d, r| {
            if let Some(md) = parse_set_metadata(d) {
                r2.update(|s| s.metadata = md);
            }
            r.write_no_exception();
            Ok(())
        }))
        // setPlaybackState(in PlaybackState state)
        .handle("setPlaybackState", Box::new(move |d, r| {
            if let Some(p) = parse_playback(d) {
                r3.update(|s| s.playback = p);
            }
            r.write_no_exception();
            Ok(())
        }))
        .handle("destroySession", Box::new(move |_d, r| {
            r4.destroy();
            r.write_no_exception();
            Ok(())
        }))
        .handle("getController", Box::new(move |_d, r| {
            r.write_no_exception();
            r.write_strong_binder(Some(&controller));
            Ok(())
        }))
        .handle("getBinderForSetQueue", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_strong_binder(Some(&sink_binder()));
            Ok(())
        }))
        .into_binder()
}

/// `MediaSessionService.SessionManagerImpl.createSession(packageName, ISessionCallback cb, tag, Bundle sessionInfo, userId)`.
fn create_session(log: Arc<TraceLog>) -> Handler {
    Box::new(move |d, r| {
        let package = d.read_string16().map_err(pe)?;
        let cb = d.read_strong_binder().map_err(pe)?;
        let tag = d.read_string16().map_err(pe)?;
        let uid = rbbinder::calling_uid() as i32;
        // `enforcePackageName(packageName, uid)` and the argument checks, in the service's order
        let Some(package) = package.filter(|p| !p.is_empty()) else { return Err(Status::illegal_argument("packageName may not be empty")) };
        if !(uid == 1000 || uid == 0 || crate::miscface::env().package_belongs_to_uid(uid, &package)) {
            return Err(Status::security(format!("packageName {package} does not belong to uid {uid}")));
        }
        if cb.is_none() {
            return Err(Status::illegal_argument("Controller callback cannot be null"));
        }
        if tag.as_deref().is_none_or(str::is_empty) {
            return Err(Status::illegal_argument("tag cannot be null or empty"));
        }
        r.write_no_exception();
        let cb = cb.expect("checked above");
        r.write_strong_binder(Some(&session(&log, new_session(&package, tag.as_deref().unwrap_or(""), uid, cb))));
        Ok(())
    })
}

/// The `media_session` service.
pub fn build(log: &Arc<TraceLog>) -> TableFace {
    let l = log.clone();
    table(SERVICE, DESCRIPTOR, SESSIONMANAGER, log)
        .handle("createSession", create_session(l))
        // getSessions(ComponentName, userId): the sessions a controller may see (MEDIA_CONTENT_CONTROL): none are published to anybody
        .handle("getSessions", Box::new(|_d, r| {
            let (uid, pid) = (rbbinder::calling_uid() as i32, rbbinder::calling_pid());
            if !crate::miscface::env().has_permission(uid, pid, "android.permission.MEDIA_CONTENT_CONTROL") {
                return Err(Status::security(format!("Permission Denial: requires android.permission.MEDIA_CONTENT_CONTROL (uid={uid}, pid={pid})")));
            }
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        .handle("getMediaKeyEventSession", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0); // Token: null
            Ok(())
        }))
        .handle("getMediaKeyEventSessionPackageName", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_string16(Some(""));
            Ok(())
        }))
        .handle("dispatchMediaKeyEventToSessionAsSystemService", ret_bool(false))
        .handle("isGlobalPriorityActive", ret_bool(false))
        .handle("isTrusted", ret_bool(false))
        .handle("hasCustomMediaKeyDispatcher", ret_bool(false))
        .handle("hasCustomMediaSessionPolicyProvider", ret_bool(false))
        .handle("getSessionPolicies", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn txn(f: &TableFace, name: &str, write: impl FnOnce(&mut Parcel)) -> Parcel {
        let code = SESSIONMANAGER.iter().position(|r| r.0 == name).unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        write(&mut d);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        assert_eq!(f.on_transact(code, &mut d, &mut r, 0), rbbinder::status::OK);
        r.set_data_position(0).unwrap();
        r
    }

    fn cb() -> SpIBinder {
        sink_binder()
    }

    #[test]
    fn create_session_returns_a_session_whose_controller_is_a_binder() {
        let f = build(&quiet());
        let n0 = sessions_created();
        let mut r = txn(&f, "createSession", |d| {
            d.write_string16(Some("org.schabi.newpipe"));
            d.write_strong_binder(Some(&cb()));
            d.write_string16(Some("NewPipe"));
            d.write_i32(0); // sessionInfo: null Bundle
            d.write_i32(0); // userId
        });
        assert_eq!(r.read_i32().unwrap(), 0, "no exception");
        let session = r.read_strong_binder().unwrap().expect("an ISession");
        assert!(sessions_created() > n0);
        // ISession.getController(): code 2
        let mut d = Parcel::new();
        d.write_interface_token(SESSION_DESCRIPTOR);
        let mut rep = session.transact(2, &d, 0).unwrap();
        assert_eq!(rep.read_i32().unwrap(), 0);
        assert!(rep.read_strong_binder().unwrap().is_some(), "the ISessionController the app wraps in a Token");
        // setActive(true) (code 4), setPlaybackState(null) (code 10): accepted
        for code in [4u32, 10] {
            let mut d = Parcel::new();
            d.write_interface_token(SESSION_DESCRIPTOR);
            d.write_i32(1);
            let mut rep = session.transact(code, &d, 0).unwrap();
            assert_eq!(rep.read_i32().unwrap(), 0, "code {code}");
        }
        // getBinderForSetQueue (code 12) is a binder that takes the queue slices
        let mut d = Parcel::new();
        d.write_interface_token(SESSION_DESCRIPTOR);
        let mut rep = session.transact(12, &d, 0).unwrap();
        assert_eq!(rep.read_i32().unwrap(), 0);
        assert!(rep.read_strong_binder().unwrap().is_some());
    }

    #[test]
    fn create_session_checks_its_arguments_like_media_session_service() {
        let f = build(&quiet());
        let call = |pkg: Option<&str>, with_cb: bool, tag: Option<&str>| {
            let mut r = txn(&f, "createSession", |d| {
                d.write_string16(pkg);
                d.write_strong_binder(if with_cb { Some(cb()) } else { None }.as_ref());
                d.write_string16(tag);
                d.write_i32(0);
                d.write_i32(0);
            });
            r.read_i32().unwrap()
        };
        assert_eq!(call(Some("a.b"), true, Some("t")), 0);
        assert_eq!(call(Some(""), true, Some("t")), rbbinder::status::EX_ILLEGAL_ARGUMENT);
        assert_eq!(call(Some("a.b"), false, Some("t")), rbbinder::status::EX_ILLEGAL_ARGUMENT);
        assert_eq!(call(Some("a.b"), true, Some("")), rbbinder::status::EX_ILLEGAL_ARGUMENT);
        assert_eq!(call(Some("a.b"), true, None), rbbinder::status::EX_ILLEGAL_ARGUMENT);
    }

    fn playback_parcel(state: i32, pos: i64, speed: f32, update: i64, buffered: i64, actions: i64) -> Parcel {
        let mut p = Parcel::new();
        p.write_i32(1); // non-null typed object
        p.write_i32(state);
        p.write_i64(pos);
        p.write_f32(speed);
        p.write_i64(update);
        p.write_i64(buffered);
        p.write_i64(actions);
        p.write_i32(-1); // customActions: null list
        p.write_i64(-1); // activeItemId
        p.write_i32(1); // TextUtils.writeToParcel: a plain String
        p.write_string16(None);
        p.write_i32(-1); // extras: null Bundle
        p.set_data_position(0).unwrap();
        p
    }

    #[test]
    fn playback_state_parcels_are_read_in_the_framework_order() {
        let mut p = playback_parcel(mpris::STATE_PLAYING, 12_345, 1.5, 99_000, 20_000, mpris::ACTION_PAUSE | mpris::ACTION_SKIP_TO_NEXT);
        let pb = parse_playback(&mut p).unwrap();
        assert_eq!((pb.state, pb.position_ms, pb.speed, pb.update_time_ms, pb.actions), (3, 12_345, 1.5, 99_000, 34));
        let mut null = Parcel::new();
        null.write_i32(0);
        null.set_data_position(0).unwrap();
        assert_eq!(parse_playback(&mut null).unwrap(), Playback::default());
        let mut short = Parcel::new();
        short.write_i32(1);
        short.write_i32(3);
        short.set_data_position(0).unwrap();
        assert!(parse_playback(&mut short).is_none(), "a truncated parcel is refused, not read as garbage");
    }

    #[test]
    fn metadata_parcels_carry_a_bundle_and_the_duration() {
        let mut b = Bundle::new();
        b.put_char_sequence("android.media.metadata.TITLE", "A Title");
        b.put_char_sequence("android.media.metadata.ARTIST", "An Artist");
        b.put_char_sequence("android.media.metadata.DISPLAY_SUBTITLE", "sub");
        b.put_char_sequence("android.media.metadata.ART_URI", "https://x.org/art.jpg");
        b.put_long("android.media.metadata.DURATION", 111_000);
        b.put_long("android.media.metadata.TRACK_NUMBER", 7);
        let mut p = Parcel::new();
        p.write_i32(1);
        rbbinder::parcelable::Parcelable::write_to_parcel(&b, &mut p);
        p.write_i64(0); // duration argument: unknown, the bundle's counts
        p.write_string16(None);
        p.set_data_position(0).unwrap();
        let m = parse_set_metadata(&mut p).unwrap();
        assert_eq!((m.title.as_deref(), m.artist.as_deref(), m.art_uri.as_deref()), (Some("A Title"), Some("An Artist"), Some("https://x.org/art.jpg")));
        assert_eq!((m.duration_ms, m.track_number, m.display_subtitle.as_deref()), (Some(111_000), Some(7), Some("sub")));
        // the duration argument of setMetadata wins
        let mut p = Parcel::new();
        p.write_i32(1);
        rbbinder::parcelable::Parcelable::write_to_parcel(&b, &mut p);
        p.write_i64(222_000);
        p.set_data_position(0).unwrap();
        assert_eq!(parse_set_metadata(&mut p).unwrap().duration_ms, Some(222_000));
        // null metadata = cleared
        let mut n = Parcel::new();
        n.write_i32(0);
        n.set_data_position(0).unwrap();
        assert_eq!(parse_set_metadata(&mut n).unwrap(), Metadata::default());
    }

    /// An app's `ISessionCallback`: records every transaction `(code, first string, ints, rest)`.
    fn recording_callback() -> (SpIBinder, Arc<Mutex<Vec<(u32, String, Vec<i64>)>>>) {
        let log: Arc<Mutex<Vec<(u32, String, Vec<i64>)>>> = Arc::default();
        let l = log.clone();
        let b = SpIBinder::new_local(FnService {
            descriptor: "android.media.session.ISessionCallback".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                let _ = d.enforce_interface("android.media.session.ISessionCallback");
                let pkg = d.read_string16().ok().flatten().unwrap_or_default();
                let mut ints = vec![d.read_i32().unwrap_or(-9) as i64, d.read_i32().unwrap_or(-9) as i64];
                if code == 19 {
                    ints.push(d.read_i64().unwrap_or(-9));
                }
                l.lock().unwrap().push((code, pkg, ints));
                0
            },
        });
        (b, log)
    }

    #[test]
    fn a_session_keeps_its_state_and_takes_commands_for_the_app() {
        let f = build(&quiet());
        let (cb, log) = recording_callback();
        let mut r = txn(&f, "createSession", |d| {
            d.write_string16(Some("org.videolan.vlc"));
            d.write_strong_binder(Some(&cb));
            d.write_string16(Some("VLC"));
            d.write_i32(0);
            d.write_i32(0);
        });
        assert_eq!(r.read_i32().unwrap(), 0);
        let session = r.read_strong_binder().unwrap().unwrap();
        let call = |code: u32, fill: &dyn Fn(&mut Parcel)| {
            let mut d = Parcel::new();
            d.write_interface_token(SESSION_DESCRIPTOR);
            fill(&mut d);
            let mut rep = session.transact(code, &d, 0).unwrap();
            assert_eq!(rep.read_i32().unwrap(), 0, "code {code}");
        };
        call(10, &|d| {
            let p = playback_parcel(mpris::STATE_PAUSED, 4_000, 1.0, 500, 0, mpris::ACTION_PLAY);
            d.append_from(&p, 0, p.data_size()).unwrap();
        });
        call(4, &|d| d.write_i32(1)); // setActive(true)
        let rec = sessions().into_iter().find(|s| s.0 == "org.videolan.vlc").expect("the session is registered");
        assert_eq!((rec.2.active, rec.2.playback.state, rec.2.playback.position_ms, rec.2.playback.actions), (true, mpris::STATE_PAUSED, 4_000, mpris::ACTION_PLAY));
        // commands: the app's callback gets onPlay (8), onPause (13), onNext (15), onSeekTo (19) with the caller's identity
        let live = HUB.lock().unwrap().iter().find(|r| r.package == "org.videolan.vlc").cloned().unwrap();
        for c in [Command::Play, Command::Pause, Command::Next, Command::SeekTo(31_000)] {
            live.command(c);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let got = log.lock().unwrap().clone();
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), [8, 13, 15, 19]);
        assert!(got.iter().all(|g| g.1 == "android" && g.2[1] == 1000), "{got:?}");
        assert_eq!(got[3].2[2], 31_000);
        // destroySession and a dead callback remove it
        call(8, &|_| {});
        assert!(sessions().iter().all(|s| s.0 != "org.videolan.vlc"));
    }

    #[test]
    fn the_tables_match_the_image() {
        assert_eq!(SESSIONMANAGER[0].0, "createSession");
        assert_eq!(SESSIONMANAGER.len(), 30);
        assert_eq!(SESSION.len(), 18);
        assert_eq!(SESSION[1].0, "getController");
        assert_eq!(SESSION[11].0, "getBinderForSetQueue");
    }
}
