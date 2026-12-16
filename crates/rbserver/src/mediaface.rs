//! `media_session` (`android.media.session.ISessionManager`): `MediaSessionService` as far as an app that publishes a media session needs it
//! (`MediaSession` / `MediaSessionCompat`: NewPipe's `PlayerService.onCreate`, VLC, every music player).
//!
//! The AIDL files are not in the sparse checkout; the method tables of `ISessionManager`, `ISession`, `ISessionController` and
//! `ISessionCallback` come from the image's `framework.jar` (`mediaface_data.rs`, `tools/android/boot/gen_dexface.py`, see
//! `tools/android/boot/gen_mediaface.sh`).
//!
//! `createSession` hands the app a stateful `ISession` binder (every setter is accepted and remembered nowhere: there is no System UI
//! media controller here), whose `getController()` is an `ISessionController` binder and whose `getBinderForSetQueue()` is a sink for
//! the queue slices. `getSessions` (controller side, `MEDIA_CONTENT_CONTROL`) lists nothing: no session is shown to anybody.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rbbinder::binder::FnService;
use rbbinder::{Parcel, Remotable, SpIBinder, Status};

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
fn session(log: &Arc<TraceLog>) -> SpIBinder {
    SESSIONS_CREATED.fetch_add(1, Ordering::Relaxed);
    let controller = table("session_controller", CONTROLLER_DESCRIPTOR, SESSIONCONTROLLER, log).into_binder();
    table("session", SESSION_DESCRIPTOR, SESSION, log)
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
        r.write_strong_binder(Some(&session(&log)));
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

    #[test]
    fn the_tables_match_the_image() {
        assert_eq!(SESSIONMANAGER[0].0, "createSession");
        assert_eq!(SESSIONMANAGER.len(), 30);
        assert_eq!(SESSION.len(), 18);
        assert_eq!(SESSION[1].0, "getController");
        assert_eq!(SESSION[11].0, "getBinderForSetQueue");
    }
}
