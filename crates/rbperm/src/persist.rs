//! Persistence format and the `Store` trait.
//!
//! Dependency-free, line-oriented text (CORE_DESIGN item 5). Every field is `%`-escaped so values may contain
//! spaces, newlines or `%`. Optional strings are `-` (absent) or `+<escaped>` (present).
//!
//! Permission state (`rbperm-perm-state 1`):
//! ```text
//! flags <user> <appId> <permission> <hexflags>
//! dperm <name> <package> <hexProtectionLevel> <hexFlags> <appId> <group?> <label?> <background?>
//! ```
//! Like `AppIdPermissionPersistence`, a one-time grant is never persisted as granted (`ONE_TIME` keeps its bit but
//! `RUNTIME_GRANTED` is dropped). Manifest-declared permissions are not persisted: they are re-derived from the
//! packages when they are added.

use crate::manager::{Permission, PermissionType};
use crate::protection::{PermissionInfo, pf};
use std::collections::BTreeMap;

/// Where the cores persist their state (`/data/system/...` in the integrator).
pub trait Store {
    fn read(&self, key: &str) -> Option<String>;
    fn write(&mut self, key: &str, data: &str);
}

/// In-memory [`Store`] (tests, tools).
#[derive(Debug, Default, Clone)]
pub struct MemStore {
    pub files: BTreeMap<String, String>,
}
impl Store for MemStore {
    fn read(&self, key: &str) -> Option<String> {
        self.files.get(key).cloned()
    }
    fn write(&mut self, key: &str, data: &str) {
        self.files.insert(key.to_string(), data.to_string());
    }
}

pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'.' | b'_' | b'-' | b':' | b'/' | b'$' | b'@' | b'#')
        {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    if o.is_empty() {
        o.push_str("%00%00"); // empty string marker (decodes to "")
    }
    o
}

pub(crate) fn unesc(s: &str) -> Result<String, String> {
    if s == "%00%00" {
        return Ok(String::new());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s
                .get(i + 1..i + 3)
                .ok_or_else(|| format!("truncated escape in {s:?}"))?;
            out.push(u8::from_str_radix(h, 16).map_err(|_| format!("bad escape in {s:?}"))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("invalid utf-8 in {s:?}"))
}

pub(crate) fn esc_opt(s: &Option<String>) -> String {
    match s {
        None => "-".into(),
        Some(v) => format!("+{}", esc(v)),
    }
}
pub(crate) fn unesc_opt(s: &str) -> Result<Option<String>, String> {
    if s == "-" {
        Ok(None)
    } else if let Some(r) = s.strip_prefix('+') {
        Ok(Some(unesc(r)?))
    } else {
        Err(format!("bad optional field {s:?}"))
    }
}

type FlagMap = BTreeMap<i32, BTreeMap<i32, BTreeMap<String, u32>>>;

pub(crate) fn serialize_permission_state(
    flags: &FlagMap,
    permissions: &BTreeMap<String, Permission>,
) -> String {
    let mut o = String::from("rbperm-perm-state 1\n");
    for (u, apps) in flags {
        for (a, perms) in apps {
            for (p, f) in perms {
                let f = if f & pf::ONE_TIME != 0 {
                    f & !pf::RUNTIME_GRANTED
                } else {
                    *f
                };
                o.push_str(&format!("flags {u} {a} {} {f:x}\n", esc(p)));
            }
        }
    }
    for p in permissions
        .values()
        .filter(|p| p.ty == PermissionType::Dynamic)
    {
        let i = &p.info;
        o.push_str(&format!(
            "dperm {} {} {:x} {:x} {} {} {} {}\n",
            esc(&i.name),
            esc(&i.package_name),
            i.protection_level,
            i.flags,
            p.app_id,
            esc_opt(&i.group),
            esc_opt(&i.label),
            esc_opt(&i.background_permission)
        ));
    }
    o
}

pub(crate) fn parse_permission_state(text: &str) -> Result<(FlagMap, Vec<Permission>), String> {
    let mut lines = text.lines();
    if lines.next() != Some("rbperm-perm-state 1") {
        return Err("missing or unsupported header".into());
    }
    let mut flags: FlagMap = BTreeMap::new();
    let mut dynamic = vec![];
    for (n, line) in lines.enumerate() {
        let n = n + 2;
        if line.trim().is_empty() {
            continue;
        }
        let t: Vec<&str> = line.split(' ').collect();
        let err = |m: &str| format!("line {n}: {m}");
        match t[0] {
            "flags" if t.len() == 5 => {
                let u: i32 = t[1].parse().map_err(|_| err("bad user"))?;
                let a: i32 = t[2].parse().map_err(|_| err("bad appId"))?;
                let p = unesc(t[3])?;
                let f = u32::from_str_radix(t[4], 16).map_err(|_| err("bad flags"))?;
                if f != 0 {
                    flags
                        .entry(u)
                        .or_default()
                        .entry(a)
                        .or_default()
                        .insert(p, f);
                }
            }
            "dperm" if t.len() == 9 => {
                let mut info = PermissionInfo::default();
                info.name = unesc(t[1])?;
                info.package_name = unesc(t[2])?;
                info.protection_level =
                    i32::from_str_radix(t[3], 16).map_err(|_| err("bad level"))?;
                info.flags = i32::from_str_radix(t[4], 16).map_err(|_| err("bad flags"))?;
                let app_id: i32 = t[5].parse().map_err(|_| err("bad appId"))?;
                info.group = unesc_opt(t[6])?;
                info.label = unesc_opt(t[7])?;
                info.background_permission = unesc_opt(t[8])?;
                dynamic.push(Permission {
                    info,
                    is_reconciled: false,
                    ty: PermissionType::Dynamic,
                    app_id,
                    gids: vec![],
                    gids_per_user: false,
                });
            }
            other => return Err(err(&format!("unknown or malformed record {other:?}"))),
        }
    }
    Ok((flags, dynamic))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_round_trip() {
        for s in [
            "",
            "a.b.C",
            "with space",
            "per%cent",
            "new\nline",
            "ünïcode €",
            "-",
            "+x",
        ] {
            assert_eq!(unesc(&esc(s)).unwrap(), s, "{s:?}");
            assert!(!esc(s).contains(' ') && !esc(s).contains('\n'));
        }
        assert!(unesc("%G1").is_err());
        assert!(unesc("%4").is_err());
        assert_eq!(unesc_opt("-").unwrap(), None);
        assert_eq!(
            unesc_opt(&esc_opt(&Some(String::new()))).unwrap(),
            Some(String::new())
        );
        assert!(unesc_opt("x").is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_permission_state("").is_err());
        assert!(parse_permission_state("rbperm-perm-state 2\n").is_err());
        assert!(parse_permission_state("rbperm-perm-state 1\nflags 0 1 p\n").is_err());
        assert!(parse_permission_state("rbperm-perm-state 1\nwat\n").is_err());
    }
}
