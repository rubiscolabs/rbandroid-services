//! The services nobody has implemented yet, served as NEUTRAL table faces instead of the catch-all.
//!
//! The catch-all (`stub::UnimplementedService`) answers every transaction with `UnsupportedOperationException`: an app that has not been
//! written to expect that from a system service dies, and with it everything that depended on the process (Aurora Store, Play services,
//! and every client of its providers: `docs/SYSTEM.md` section 15). A real device answers; what a device that has none of the hardware / daemon
//! answers is almost always "nothing": false, 0, null, an empty list, an acknowledged void call. This is exactly what [`TableFace`]
//! gives for the tables below (`neutral_data.rs`, generated from the image's framework jars by `tools/android/unimpl-report.py gen-neutral`: every
//! roster service that no face serves, with the real transaction codes and return types), and each such answer is logged once as
//! `FACE svc (descriptor) method code=N: NEUTRAL`, which `unimpl-report.py logs` aggregates: the to-do list for the next hand-written face.
//! Services whose interface cannot be resolved from the jars stay on the catch-all.

use std::sync::Arc;

use rbmisc::binder::Reply;

use crate::facade::{Handler, TableFace};
use crate::neutral_data::NEUTRAL;
use crate::stub::TraceLog;

/// An empty array (`int[]`, `String[]`, ...): a null array makes most clients throw.
fn empty_array() -> Handler {
    Box::new(|_d, r| {
        r.write_no_exception();
        r.write_i32(0);
        Ok(())
    })
}

/// The neutral face of roster service `name`, if it has a table.
pub fn face_for(name: &str, log: &Arc<TraceLog>) -> Option<TableFace> {
    let (service, descriptor, rows) = NEUTRAL.iter().find(|(s, _, _)| *s == name)?;
    let mut f = TableFace::new(service, descriptor, log.clone());
    for (code, method, ret, oneway) in rows.iter() {
        let reply = if *oneway || *ret == "void" { Some(Reply::Void) } else { None };
        f = f.method(*code, method, ret, *oneway, reply);
        if ret.ends_with("[]") {
            f = f.handle(method, empty_array());
        }
    }
    Some(f)
}

/// The names that have a neutral face.
pub fn names() -> impl Iterator<Item = &'static str> {
    NEUTRAL.iter().map(|(s, _, _)| *s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{Parcel, Remotable};

    fn quiet() -> Arc<TraceLog> {
        Arc::new(TraceLog::to(Box::new(std::io::sink())))
    }

    fn call(f: &TableFace, code: u32) -> (i32, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(&f.descriptor);
        d.set_data_position(0).unwrap();
        let mut r = Parcel::new();
        f.on_transact(code, &mut d, &mut r, 0);
        r.set_data_position(0).unwrap();
        let ex = r.read_i32().unwrap();
        (ex, r)
    }

    #[test]
    fn every_neutral_table_is_a_wellformed_face_whose_calls_do_not_throw() {
        let mut n = 0;
        for name in names() {
            let f = face_for(name, &quiet()).unwrap();
            let (_, _, rows) = NEUTRAL.iter().find(|(s, _, _)| *s == name).unwrap();
            assert!(!rows.is_empty(), "{name}");
            for (code, method, ret, oneway) in rows.iter() {
                if *oneway {
                    continue;
                }
                let (ex, mut r) = call(&f, *code);
                assert_eq!(ex, 0, "{name}.{method} must not throw");
                // the reply holds exactly what the return type says (an array: length 0, a bool/int: 4 bytes, a long: 8, ...)
                let left = r.data_avail();
                let want = match ret.trim() {
                    "void" => 0,
                    "long" | "double" => 8,
                    t if t.ends_with("[]") => 4,
                    _ => left, // typed null (4), string (4), list (4), ParceledListSlice (8): not asserted beyond "not an exception"
                };
                assert_eq!(left, want, "{name}.{method} ({ret})");
                n += 1;
            }
        }
        assert!(n > 100, "{n}");
    }

    #[test]
    fn the_roster_name_that_crashed_game_apps_is_served() {
        // `GameManager.getGameMode` (game, IGameManagerService): a number, not an exception
        let f = face_for("game", &quiet()).expect("game has a table");
        assert_eq!(f.descriptor, "android.app.IGameManagerService");
        let code = NEUTRAL.iter().find(|r| r.0 == "game").unwrap().2.iter().find(|m| m.1 == "getGameMode").unwrap().0;
        let (ex, mut r) = call(&f, code);
        assert_eq!((ex, r.read_i32().unwrap()), (0, 0));
        // the interface the roster has wrong for `time_zone_detector` is not used (it has a face of its own)
        assert!(face_for("time_zone_detector", &quiet()).is_none());
    }
}
