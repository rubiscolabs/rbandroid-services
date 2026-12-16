//! Text persistence of the AppOps state (`appops` in the store): modes and recent accesses.
//!
//! ```text
//! rbperm-appops-state 1
//! umode <uid> <op> <mode>                 non-default uid mode (switch op)
//! pmode <user> <package> <op> <mode>      non-default package mode
//! acc <uid> <package> <op> <tag?> <uidState> <flags> <time> <duration> <proxyUid> <proxyPkg?> <proxyTag?>
//! rej <uid> <package> <op> <tag?> <uidState> <flags> <time>
//! ```
//! Running (in-progress) ops are never persisted. Runtime-permission ops have no `umode`: their mode comes from
//! the permission state.

use crate::appops::{AppOpsService, OpEventProxyInfo, PersistedAccess};
use crate::persist::{esc, esc_opt, unesc, unesc_opt};
use std::collections::BTreeMap;

pub(crate) fn serialize(s: &AppOpsService) -> String {
    let raw = s.raw_state();
    let mut o = String::from("rbperm-appops-state 1\n");
    for (u, m) in raw.uid_modes {
        for (op, mode) in m {
            o.push_str(&format!("umode {u} {op} {mode}\n"));
        }
    }
    for ((user, pkg), m) in raw.package_modes {
        for (op, mode) in m {
            o.push_str(&format!("pmode {user} {} {op} {mode}\n", esc(pkg)));
        }
    }
    for a in raw.accesses() {
        if a.reject {
            o.push_str(&format!(
                "rej {} {} {} {} {} {} {}\n",
                a.uid,
                esc(&a.package),
                a.op,
                esc_opt(&a.tag),
                a.uid_state,
                a.flags,
                a.time
            ));
        } else {
            let (pu, pp, pt) = match &a.proxy {
                Some(p) => (p.uid, esc_opt(&p.package_name), esc_opt(&p.attribution_tag)),
                None => (-1, "-".to_string(), "-".to_string()),
            };
            o.push_str(&format!(
                "acc {} {} {} {} {} {} {} {} {pu} {pp} {pt}\n",
                a.uid,
                esc(&a.package),
                a.op,
                esc_opt(&a.tag),
                a.uid_state,
                a.flags,
                a.time,
                a.duration
            ));
        }
    }
    o
}

pub(crate) fn restore(s: &mut AppOpsService, text: &str) -> Result<(), String> {
    let mut lines = text.lines();
    if lines.next() != Some("rbperm-appops-state 1") {
        return Err("missing or unsupported header".into());
    }
    let mut uid_modes: BTreeMap<i32, BTreeMap<i32, i32>> = BTreeMap::new();
    let mut package_modes: BTreeMap<(i32, String), BTreeMap<i32, i32>> = BTreeMap::new();
    let mut acc = vec![];
    for (n, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let t: Vec<&str> = line.split(' ').collect();
        let bad = |what: &str| format!("line {}: bad {what}", n + 2);
        let i = |k: usize, w: &str| {
            t.get(k)
                .ok_or_else(|| bad(w))?
                .parse::<i32>()
                .map_err(|_| bad(w))
        };
        match (t[0], t.len()) {
            ("umode", 4) => {
                uid_modes
                    .entry(i(1, "uid")?)
                    .or_default()
                    .insert(i(2, "op")?, i(3, "mode")?);
            }
            ("pmode", 5) => {
                package_modes
                    .entry((i(1, "user")?, unesc(t[2])?))
                    .or_default()
                    .insert(i(3, "op")?, i(4, "mode")?);
            }
            ("acc", 12) => {
                let proxy_uid = i(9, "proxy uid")?;
                acc.push(PersistedAccess {
                    uid: i(1, "uid")?,
                    package: unesc(t[2])?,
                    op: i(3, "op")?,
                    tag: unesc_opt(t[4])?,
                    uid_state: i(5, "uidState")?,
                    flags: i(6, "flags")?,
                    time: t[7].parse().map_err(|_| bad("time"))?,
                    duration: t[8].parse().map_err(|_| bad("duration"))?,
                    reject: false,
                    proxy: if proxy_uid < 0 && t[10] == "-" {
                        None
                    } else {
                        Some(OpEventProxyInfo {
                            uid: proxy_uid,
                            package_name: unesc_opt(t[10])?,
                            attribution_tag: unesc_opt(t[11])?,
                        })
                    },
                });
            }
            ("rej", 8) => acc.push(PersistedAccess {
                uid: i(1, "uid")?,
                package: unesc(t[2])?,
                op: i(3, "op")?,
                tag: unesc_opt(t[4])?,
                uid_state: i(5, "uidState")?,
                flags: i(6, "flags")?,
                time: t[7].parse().map_err(|_| bad("time"))?,
                duration: -1,
                reject: true,
                proxy: None,
            }),
            _ => {
                return Err(format!(
                    "line {}: unknown or malformed record {:?}",
                    n + 2,
                    t[0]
                ));
            }
        }
    }
    s.restore_parts(uid_modes, package_modes, acc);
    Ok(())
}
