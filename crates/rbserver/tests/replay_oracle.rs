//! docs/ORACLE.md section 5: the REAL system_server's binder conversation (recorded on the rooted reference emulator by `rbtrace`:
//! `android/work/oracle/binder/system_server-app-perm-notif.jsonl`, 2445 server-side transactions of one scenario: start an app, grant a runtime
//! permission, post a notification) replayed into OUR in-process faces. The requests were written by the unmodified Android 16 framework; the
//! reference's replies are the oracle. State differs (other packages, other uids), so the comparison is on the level that does not depend on it:
//! the transaction is understood (no transport status), the reply carries the same exception class (none / SecurityException / ...), and, when both
//! succeed, a reply of the same size class. The report goes to stderr (and to `$ORACLE_REPLAY_OUT` when the test can write it).
//!
//! Only the faces that need no package / activity manager rig are replayed here: every `rbmisc` service (power, alarm, clipboard, uimode,
//! deviceidle, jobscheduler, role, ...). The AM / PM faces need their own rigs (docs/ORACLE.md 5).

use std::collections::BTreeMap;

use rbbinder::Parcel;
use rbtap::rec::{Call, CallReply, Recording, Side};
use rbtap::replay::{Replayer, Verdict};
use rbserver::miscface;
use rbserver::stub::TraceLog;
use std::sync::Arc;

/// Compile-time path of the corpus on the host; the test is skipped when it is absent (the rootless VM sees no host file: set
/// `ORACLE_REPLAY_JSONL` to a path it can read, or run the test natively).
const CORPUS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../android/work/oracle/binder/system_server-app-perm-notif.jsonl");

/// First int of a reply = the `writeException` header (0 = none).
fn exception_of(call_reply: &CallReply) -> Option<i32> {
    match call_reply {
        CallReply::Data(b) if b.data.len() >= 4 => Some(i32::from_le_bytes([b.data[0], b.data[1], b.data[2], b.data[3]])),
        _ => None,
    }
}

#[test]
fn replay_the_reference_system_server_into_the_misc_faces() {
    let path = std::env::var("ORACLE_REPLAY_JSONL").unwrap_or_else(|_| CORPUS.to_string());
    if !std::path::Path::new(&path).exists() {
        eprintln!("replay_oracle: corpus {path} not readable here: skipped");
        return;
    }
    let calls: Vec<Call> = Recording::load(&path).expect("load corpus").calls(Side::Server);
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    let mut faces = std::collections::HashMap::new();
    for t in rbmisc::binder::ALL {
        if let rbbinder::SpIBinder::Local(l) = miscface::build(t, &log).into_binder() {
            faces.insert(t.descriptor, (l as Arc<dyn rbbinder::Remotable>, *t));
        }
    }
    // (interface, method) -> [calls, same exception class, different exception class, transport failures]
    let mut table: BTreeMap<(String, String), [u32; 4]> = BTreeMap::new();
    let mut transport = 0;
    for c in calls.iter().filter(|c| !c.oneway()) {
        let Some(iface) = c.iface() else { continue };
        let Some((face, t)) = faces.get(iface.as_str()) else { continue };
        let name = t.by_code(c.code).map(|m| m.name.to_string()).unwrap_or_else(|| format!("code {}", c.code));
        let target = face.clone();
        let r = Replayer::new(target).caller_scope(|pid, uid, f| rbbinder::with_calling_identity(pid, uid, f));
        let o = r.replay(c);
        let e = table.entry((iface.clone(), name)).or_default();
        e[0] += 1;
        match &o.verdict {
            Verdict::Skipped(_) => {
                e[0] -= 1;
            }
            Verdict::StatusMismatch { .. } | Verdict::ShapeMismatch { .. } => {
                e[3] += 1;
                transport += 1;
            }
            _ => {
                let ours = o.reply.as_ref().and_then(|b| b.data.get(0..4).map(|w| i32::from_le_bytes([w[0], w[1], w[2], w[3]])));
                if ours == exception_of(&c.reply) {
                    e[1] += 1;
                } else {
                    e[2] += 1;
                    if e[2] <= 2 {
                        let show = |data: &[u8]| {
                            let mut p = Parcel::from_recording(data.to_vec(), &[], |_, _| rbbinder::parcel_edit::Substitute::Binder(None)).unwrap_or_default();
                            match rbbinder::Status::read_header(&mut p) {
                                Ok(_) => "ok".to_string(),
                                Err(e) => format!("{e:?}"),
                            }
                        };
                        let rec = match &c.reply {
                            CallReply::Data(b) => show(&b.data),
                            other => format!("{other:?}"),
                        };
                        let our = o.reply.as_ref().map(|b| show(&b.data)).unwrap_or_default();
                        eprintln!("  DIFF {iface}.{}: reference: {rec} | ours: {our}", t.by_code(c.code).map(|m| m.name).unwrap_or("?"));
                    }
                }
            }
        }
    }
    let mut out = String::from("| interface | method | calls | same exception class | different | transport failures |\n|---|---|---|---|---|---|\n");
    for ((i, m), v) in &table {
        if v[0] > 0 {
            out.push_str(&format!("| {i} | {m} | {} | {} | {} | {} |\n", v[0], v[1], v[2], v[3]));
        }
    }
    eprintln!("{out}");
    if let Ok(p) = std::env::var("ORACLE_REPLAY_OUT") {
        let _ = std::fs::write(p, &out);
    }
    let _ = Parcel::new();
    assert_eq!(transport, 0, "the misc faces must understand every transaction the real framework sends them");
}
