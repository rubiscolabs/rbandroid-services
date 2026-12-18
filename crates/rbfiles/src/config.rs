//! The allowlist: which host directories Android may see, and whether it may write there.

use std::path::{Path, PathBuf};

/// The id of the hidden root where pictures from the Linux clipboard are staged (`rbdesk::clip::Content::stage`): never listed to apps.
pub const CLIP_ROOT: &str = "clip";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    /// `documents`: the first part of document ids (`[a-z0-9_-]+`)
    pub id: String,
    pub title: String,
    pub path: PathBuf,
    pub writable: bool,
    /// not listed in the picker (the staging area)
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub roots: Vec<Root>,
}

fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl Config {
    pub fn root(&self, id: &str) -> Option<&Root> {
        self.roots.iter().find(|r| r.id == id)
    }

    /// `id = /path [ro|rw] [Title words]` per line (`#` comments). Returns the config and the lines that were refused.
    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut c = Config::default();
        let mut bad = vec![];
        for l in text.lines() {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let Some((id, rest)) = l.split_once('=') else {
                bad.push(l.to_string());
                continue;
            };
            let (id, rest) = (id.trim(), rest.trim());
            let mut it = rest.split_whitespace();
            let path = it.next().unwrap_or("");
            let mode = it.next();
            let title: String = it.collect::<Vec<_>>().join(" ");
            let writable = match mode {
                Some("rw") => true,
                Some("ro") | None => false,
                Some(_) => {
                    bad.push(l.to_string());
                    continue;
                }
            };
            if !id_ok(id) || !path.starts_with('/') || id == CLIP_ROOT || c.root(id).is_some() {
                bad.push(l.to_string());
                continue;
            }
            let title = if title.is_empty() { id[..1].to_uppercase() + &id[1..] } else { title };
            c.roots.push(Root { id: id.into(), title, path: PathBuf::from(path), writable, hidden: false });
        }
        (c, bad)
    }

    /// `RB_FILES_ROOTS="documents=/home/u/Documents:rw,downloads=/home/u/Downloads:rw"` (what the launcher scripts hand the sandbox).
    pub fn parse_env(v: &str) -> (Config, Vec<String>) {
        let lines: Vec<String> = v
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(|s| match s.split_once('=') {
                Some((id, rest)) => match rest.rsplit_once(':') {
                    Some((p, m)) if m == "ro" || m == "rw" => format!("{id} = {p} {m}"),
                    _ => format!("{id} = {rest}"),
                },
                None => s.to_string(),
            })
            .collect();
        Config::parse(&lines.join("\n"))
    }

    /// The user's XDG directories (`user-dirs.dirs` or the usual names under `home`): Documents, Downloads, Pictures, Music, Videos.
    /// Only directories that exist; all read-write by default (`writable_all`), the knob of `files.conf` narrows it.
    pub fn from_xdg(home: &Path, user_dirs: Option<&str>, writable_all: bool) -> Config {
        let mut c = Config::default();
        let var = |name: &str| -> Option<PathBuf> {
            let t = user_dirs?;
            let l = t.lines().map(str::trim).find(|l| l.starts_with(name))?;
            let v = l.split_once('=')?.1.trim().trim_matches('"');
            let v = v.replace("$HOME", &home.to_string_lossy());
            v.starts_with('/').then(|| PathBuf::from(v))
        };
        for (id, title, key, fallback) in [
            ("documents", "Documents", "XDG_DOCUMENTS_DIR", "Documents"),
            ("downloads", "Downloads", "XDG_DOWNLOAD_DIR", "Downloads"),
            ("pictures", "Pictures", "XDG_PICTURES_DIR", "Pictures"),
            ("music", "Music", "XDG_MUSIC_DIR", "Music"),
            ("videos", "Videos", "XDG_VIDEOS_DIR", "Videos"),
        ] {
            let p = var(key).unwrap_or_else(|| home.join(fallback));
            if p.is_dir() && p != home {
                c.roots.push(Root { id: id.into(), title: title.into(), path: p, writable: writable_all, hidden: false });
            }
        }
        c
    }

    /// The effective configuration: `$RB_FILES_ROOTS`, else the file (`$RB_FILES_CONF`, `/data/system/rbandroid/files.conf`), else the
    /// XDG directories of `$HOME`. Plus the staging root when `clip_dir` is given.
    pub fn load(clip_dir: Option<&Path>) -> (Config, Vec<String>) {
        let mut log = vec![];
        let mut c = if let Some(v) = std::env::var("RB_FILES_ROOTS").ok().filter(|v| !v.is_empty()) {
            let (c, bad) = Config::parse_env(&v);
            log.extend(bad.into_iter().map(|b| format!("RB_FILES_ROOTS: refused {b}")));
            c
        } else {
            let file = std::env::var_os("RB_FILES_CONF").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/data/system/rbandroid/files.conf"));
            match std::fs::read_to_string(&file) {
                Ok(t) => {
                    let (c, bad) = Config::parse(&t);
                    log.extend(bad.into_iter().map(|b| format!("{}: refused {b}", file.display())));
                    c
                }
                Err(_) => match std::env::var_os("HOME").map(PathBuf::from) {
                    Some(h) if std::env::var_os("RB_FILES_NO_XDG").is_none() => {
                        let ud = std::fs::read_to_string(h.join(".config/user-dirs.dirs")).ok();
                        Config::from_xdg(&h, ud.as_deref(), true)
                    }
                    _ => Config::default(),
                },
            }
        };
        if let Some(d) = clip_dir {
            c.roots.push(Root { id: CLIP_ROOT.into(), title: "Clipboard".into(), path: d.to_path_buf(), writable: true, hidden: true });
        }
        (c, log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lines() {
        let (c, bad) = Config::parse("# x\ndocuments = /home/u/Documents rw\ndownloads = /home/u/Downloads\nmusic = /home/u/Music ro Tunes and more\nbad id = /x rw\nrel = relative/path\nclip = /x rw\ndocuments = /again rw\nmode = /m wr\nnoequals\n");
        assert_eq!(c.roots.len(), 3);
        assert_eq!((c.roots[0].writable, c.roots[1].writable), (true, false), "read-only is the default");
        assert_eq!(c.roots[1].title, "Downloads");
        assert_eq!(c.roots[2].title, "Tunes and more");
        assert_eq!(bad.len(), 6, "{bad:?}");
    }

    #[test]
    fn env_syntax() {
        let (c, bad) = Config::parse_env("documents=/h/Documents:rw,pictures=/h/Pictures:ro,videos=/h/Videos");
        assert!(bad.is_empty());
        assert_eq!(c.roots.iter().map(|r| (r.id.as_str(), r.writable)).collect::<Vec<_>>(), [("documents", true), ("pictures", false), ("videos", false)]);
        assert_eq!(c.roots[0].path, PathBuf::from("/h/Documents"));
    }

    #[test]
    fn xdg_dirs_follow_user_dirs_and_only_existing_ones() {
        let d = std::env::temp_dir().join(format!("rbfiles-xdg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for s in ["Docs", "Downloads", "Pictures"] {
            std::fs::create_dir_all(d.join(s)).unwrap();
        }
        let ud = "XDG_DOCUMENTS_DIR=\"$HOME/Docs\"\nXDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n# comment\nXDG_MUSIC_DIR=\"$HOME/Music\"\n";
        let c = Config::from_xdg(&d, Some(ud), true);
        assert_eq!(c.roots.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["documents", "downloads", "pictures"], "music and videos do not exist");
        assert_eq!(c.roots[0].path, d.join("Docs"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
