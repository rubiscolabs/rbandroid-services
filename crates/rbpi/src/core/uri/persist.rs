//! Persistence of the persistable grants (`urigrants.xml` in Android) behind [`UriStore`], in a plain line format.
//!
//! ```text
//! rbpi-uri-grants 1
//! <sourceUserId>\t<targetUserId>\t<sourcePkg>\t<targetPkg>\t<prefix 0|1>\t<modeFlags>\t<createdTime>\t<uri>
//! ```
//!
//! Fields are escaped (`\\`, `\t`, `\n`). Reference: `UriGrantsManagerService.writeGrantedUriPermissions` (:1593) and
//! `readGrantedUriPermissionsLocked` (:870): a grant is restored only if the provider still belongs to the source package
//! and the target package still has a uid.

use std::path::PathBuf;
use std::sync::Mutex;

use rbabi_intent::Uri;

use super::grants::UriGrants;
use super::*;

/// Where the text goes.
pub trait UriStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, text: &str) -> Result<(), String>;
}

/// In memory (tests, bring-up).
#[derive(Default)]
pub struct MemoryStore {
    pub text: Mutex<Option<String>>,
}

impl UriStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.text.lock().unwrap().clone())
    }
    fn save(&self, text: &str) -> Result<(), String> {
        *self.text.lock().unwrap() = Some(text.to_string());
        Ok(())
    }
}

/// A file, written atomically (temp file + rename), like `AtomicFile`.
pub struct FileStore(pub PathBuf);

impl UriStore for FileStore {
    fn load(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.0) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self, text: &str) -> Result<(), String> {
        let tmp = self.0.with_extension("tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.0).map_err(|e| e.to_string())
    }
}

const HEADER: &str = "rbpi-uri-grants 1";

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\t' => o.push_str("\\t"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('t') => o.push('\t'),
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some('\\') => o.push('\\'),
            Some(x) => {
                o.push('\\');
                o.push(x);
            }
            None => o.push('\\'),
        }
    }
    o
}

/// One persisted grant (`UriPermission.Snapshot`).
#[derive(Clone, Debug, PartialEq)]
pub struct PersistedGrant {
    pub source_user_id: i32,
    pub target_user_id: i32,
    pub source_pkg: String,
    pub target_pkg: String,
    pub uri: String,
    pub prefix: bool,
    pub mode_flags: i32,
    pub created_time: i64,
}

/// Renders the grants (header + one line each).
pub fn render(grants: &[PersistedGrant]) -> String {
    let mut s = String::from(HEADER);
    s.push('\n');
    for g in grants {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            g.source_user_id,
            g.target_user_id,
            esc(&g.source_pkg),
            esc(&g.target_pkg),
            g.prefix as i32,
            g.mode_flags,
            g.created_time,
            esc(&g.uri)
        ));
    }
    s
}

/// Parses the text; malformed lines are skipped (`Failed reading Uri grants` is logged, not fatal).
pub fn parse(text: &str) -> Vec<PersistedGrant> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return out;
    }
    for l in lines {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() != 8 {
            continue;
        }
        let (Ok(su), Ok(tu), Ok(mode), Ok(created)) = (f[0].parse::<i32>(), f[1].parse::<i32>(), f[5].parse::<i32>(), f[6].parse::<i64>()) else { continue };
        out.push(PersistedGrant {
            source_user_id: su,
            target_user_id: tu,
            source_pkg: unesc(f[2]),
            target_pkg: unesc(f[3]),
            prefix: f[4] == "1",
            mode_flags: mode,
            created_time: created,
            uri: unesc(f[7]),
        });
    }
    out
}

impl UriGrants {
    /// `UriPermission.Snapshot`s of every grant that has persisted modes, in a stable order.
    pub fn snapshot_persisted(&self) -> Vec<PersistedGrant> {
        let mut v = Vec::new();
        for perms in self.perms.values() {
            for p in perms.values() {
                if p.persisted_mode_flags != 0 {
                    v.push(PersistedGrant {
                        source_user_id: p.uri.source_user_id,
                        target_user_id: p.target_user_id,
                        source_pkg: p.source_pkg.clone(),
                        target_pkg: p.target_pkg.clone(),
                        uri: p.uri.uri.to_string(),
                        prefix: p.uri.prefix,
                        mode_flags: p.persisted_mode_flags,
                        created_time: p.persisted_create_time,
                    });
                }
            }
        }
        v
    }

    /// `writeGrantedUriPermissions`: writes the persisted grants and clears the dirty flag.
    pub fn persist(&mut self, store: &dyn UriStore) -> Result<usize, String> {
        let snap = self.snapshot_persisted();
        store.save(&render(&snap))?;
        self.dirty = false;
        Ok(snap.len())
    }

    /// `readGrantedUriPermissionsLocked`: restores grants whose provider still belongs to the source package and whose
    /// target package still has a uid. Returns how many were restored and the effects.
    pub fn restore(&mut self, env: &dyn UriEnv, store: &dyn UriStore, now_ms: i64) -> Result<(usize, Vec<UriEffect>), String> {
        let Some(text) = store.load()? else { return Ok((0, Vec::new())) };
        let mut n = 0;
        let mut effects = Vec::new();
        for g in parse(&text) {
            let uri = Uri::parse(&g.uri);
            let Some(auth) = uri.authority() else { continue };
            // Validity check that provider still belongs to source package
            let Some(pi) = env.resolve_content_provider(&auth, g.source_user_id, 1000) else { continue };
            if pi.package != g.source_pkg {
                continue;
            }
            let Some(target_uid) = env.package_uid(&g.target_pkg, g.target_user_id) else { continue };
            let grant_uri = GrantUri::new(g.source_user_id, uri, if g.prefix { rbabi_intent::consts::FLAG_GRANT_PREFIX_URI_PERMISSION } else { 0 });
            let created = if g.created_time == INVALID_TIME { now_ms } else { g.created_time };
            self.restore_one(&g.source_pkg, &g.target_pkg, target_uid, &grant_uri, g.mode_flags, created);
            effects.push(UriEffect::GrantImplicitAccess {
                target_user_id: g.target_user_id,
                target_app_id: app_id(target_uid),
                provider_uid: pi.uid,
                direct: false,
                retain_on_update: true,
            });
            n += 1;
        }
        Ok((n, effects))
    }
}
