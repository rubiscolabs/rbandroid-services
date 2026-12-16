//! A small interpreter for the subset of Android init `*.rc` files that builds the filesystem skeleton.
//!
//! We do not run Android's init, but the *real* `/system/etc/init/hw/init.rc` is the specification of the directory
//! skeleton (`/data/...`, `/dev/cpuset`, `/mnt`, ...) the runtime expects, so rbinit executes its `on early-init`,
//! `on init` and `on post-fs-data` sections' filesystem commands (`mkdir chmod chown symlink write copy mount export
//! setrlimit`) against the Android root and ignores the rest (`start`, `exec_start`, `restorecon`, `class_start`...),
//! reporting what it skipped. The version-specific knowledge stays in the image, not in this crate.
//!
//! Syntax (system/core/init/README.md): `on TRIGGER` starts a section; indented lines are commands; `#` comments;
//! words are split on whitespace, `"..."` quotes, `\` escapes and a trailing `\` continues the line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::aid;
use crate::sys;

#[derive(Debug, Clone)]
pub struct Command {
    pub args: Vec<String>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub trigger: String,
    pub commands: Vec<Command>,
}

/// Split one rc line into words.
pub fn tokenize(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut has = false;
    let mut quoted = false;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '#' if !quoted => break,
            '\\' => {
                if let Some(n) = it.next() {
                    cur.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                    has = true;
                }
            }
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

pub fn parse(text: &str) -> Vec<Section> {
    let mut sections: Vec<Section> = vec![];
    let mut pending = String::new();
    let mut pending_line = 0;
    for (i, raw) in text.lines().enumerate() {
        if pending.is_empty() {
            pending_line = i + 1;
        }
        // continuation: a trailing backslash (not an escaped "\#" or "\n")
        if raw.ends_with('\\') && !raw.ends_with("\\\\") && !raw.trim_start().starts_with('#') {
            pending.push_str(&raw[..raw.len() - 1]);
            pending.push(' ');
            continue;
        }
        pending.push_str(raw);
        let line = std::mem::take(&mut pending);
        let words = tokenize(&line);
        if words.is_empty() {
            continue;
        }
        match words[0].as_str() {
            "on" => sections.push(Section { trigger: words[1..].join(" "), commands: vec![] }),
            "service" | "import" => {
                // services are not run by us; a `service` block's options are indented lines of their own
                sections.push(Section { trigger: format!("\0{}", words[0]), commands: vec![] });
            }
            _ => {
                if let Some(s) = sections.last_mut() {
                    s.commands.push(Command { args: words, line: pending_line });
                }
            }
        }
    }
    sections
}

/// What running a command did.
#[derive(Debug, Default)]
pub struct RunReport {
    pub executed: usize,
    pub failed: Vec<String>,
    /// Commands we do not implement (name -> count).
    pub ignored: BTreeMap<String, usize>,
    /// `exec_start NAME` / `start NAME` the caller may implement.
    pub services: Vec<(String, String)>,
}

pub struct Interp<'a> {
    /// Android root as seen by rbinit (`/aroot`); device path `/x` is `root/x`.
    pub root: &'a Path,
    pub env: BTreeMap<String, String>,
    /// Property lookup for `${name:-default}`.
    pub getprop: &'a dyn Fn(&str) -> Option<String>,
    pub report: RunReport,
}

impl<'a> Interp<'a> {
    pub fn new(root: &'a Path, getprop: &'a dyn Fn(&str) -> Option<String>) -> Self {
        Interp { root, env: BTreeMap::new(), getprop, report: RunReport::default() }
    }

    fn host(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    fn expand(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find("${") {
            out.push_str(&rest[..i]);
            let Some(j) = rest[i..].find('}') else { break };
            let inner = &rest[i + 2..i + j];
            let (name, def) = inner.split_once(":-").map_or((inner, ""), |(n, d)| (n, d));
            out.push_str(&(self.getprop)(name).filter(|v| !v.is_empty()).unwrap_or_else(|| def.to_string()));
            rest = &rest[i + j + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Run every command of the sections named exactly `trigger`.
    pub fn run_trigger(&mut self, sections: &[Section], trigger: &str) {
        for s in sections.iter().filter(|s| s.trigger == trigger) {
            for c in &s.commands {
                self.run(c);
            }
        }
    }

    pub fn run(&mut self, c: &Command) {
        let args: Vec<String> = c.args.iter().map(|a| self.expand(a)).collect();
        let name = args[0].as_str();
        let a = &args[1..];
        let touches = |p: &str| p.starts_with("/linkerconfig");
        let r: std::io::Result<()> = match name {
            // linkerconfig is generated natively (see android_fs), not through init's bootstrap/default dance
            _ if a.iter().any(|x| touches(x)) => {
                *self.report.ignored.entry(format!("{name} /linkerconfig")).or_default() += 1;
                return;
            }
            "mkdir" if !a.is_empty() => {
                let p = self.host(&a[0]);
                let mode = a.get(1).and_then(|m| u32::from_str_radix(m, 8).ok()).unwrap_or(0o755);
                let uid = a.get(2).filter(|x| !x.contains('=')).and_then(|u| aid::id_of(u)).unwrap_or(0);
                let gid = a.get(3).filter(|x| !x.contains('=')).and_then(|u| aid::id_of(u)).unwrap_or(0);
                sys::mkdir_own(&p, mode, uid, gid)
            }
            "chmod" if a.len() >= 2 => match u32::from_str_radix(&a[0], 8) {
                Ok(m) => sys::chmod(&self.host(&a[1]), m),
                Err(_) => Ok(()),
            },
            "chown" if a.len() >= 2 => {
                let (u, g, p) = if a.len() >= 3 { (&a[0], &a[1], &a[2]) } else { (&a[0], &a[0], &a[1]) };
                match aid::id_of(u) {
                    Some(uid) => sys::chown(&self.host(p), uid, aid::id_of(g).unwrap_or(uid)),
                    None => Ok(()),
                }
            }
            "symlink" if a.len() == 2 => sys::symlink(&a[0], &self.host(&a[1])),
            "write" if a.len() == 2 => sys::write_file(self.host(&a[0]), &a[1]),
            "copy" if a.len() == 2 => std::fs::read(self.host(&a[0]))
                .and_then(|d| std::fs::write(self.host(&a[1]), d))
                .map_err(|e| std::io::Error::new(e.kind(), format!("copy {} {}: {e}", a[0], a[1]))),
            "export" if a.len() == 2 => {
                self.env.insert(a[0].clone(), a[1].clone());
                Ok(())
            }
            "setrlimit" if a.len() == 3 => {
                setrlimit(&a[0], &a[1], &a[2]);
                Ok(())
            }
            "mount" if a.len() >= 3 => self.mount(a),
            "exec_start" | "start" | "exec" | "exec_background" if !a.is_empty() => {
                self.report.services.push((name.to_string(), a.join(" ")));
                return;
            }
            _ => {
                *self.report.ignored.entry(name.to_string()).or_default() += 1;
                return;
            }
        };
        match r {
            Ok(()) => self.report.executed += 1,
            Err(e) => self.report.failed.push(format!("line {}: {}: {e}", c.line, args.join(" "))),
        }
    }

    fn mount(&self, a: &[String]) -> std::io::Result<()> {
        let (fstype, src, target) = (&a[0], &a[1], &a[2]);
        if target == "/" {
            return Ok(()); // `mount rootfs rootfs / remount bind ro nodev`: our root is not init's rootfs
        }
        let mut flags = 0u64;
        let mut data = vec![];
        for w in &a[3..] {
            flags |= match w.as_str() {
                "bind" => libc::MS_BIND,
                "rec" => libc::MS_REC,
                "nodev" => libc::MS_NODEV,
                "noexec" => libc::MS_NOEXEC,
                "nosuid" => libc::MS_NOSUID,
                "ro" => libc::MS_RDONLY,
                "remount" => libc::MS_REMOUNT,
                "noatime" => libc::MS_NOATIME,
                "slave" => libc::MS_SLAVE,
                "shared" => libc::MS_SHARED,
                "private" => libc::MS_PRIVATE,
                "unbindable" => libc::MS_UNBINDABLE,
                "rw" | "silent" | "relatime" => 0,
                o => {
                    data.push(o.to_string());
                    0
                }
            };
        }
        let t = self.host(target);
        let data = if data.is_empty() { None } else { Some(data.join(",")) };
        if flags & libc::MS_BIND != 0 {
            let s = self.host(src);
            sys::mkdir_p(&t, 0o755)?;
            return sys::mount(&s.to_string_lossy(), &t, None, flags, None);
        }
        if flags & (libc::MS_SLAVE | libc::MS_SHARED | libc::MS_PRIVATE | libc::MS_UNBINDABLE) != 0 {
            return sys::mount("none", &t, None, flags, None);
        }
        if sys::is_mountpoint(&t) && flags & libc::MS_REMOUNT == 0 {
            return Ok(()); // already mounted by rbinit itself (binderfs, /tmp, ...)
        }
        sys::mkdir_p(&t, 0o755)?;
        sys::mount(src, &t, Some(fstype), flags, data.as_deref())
    }
}

fn setrlimit(res: &str, soft: &str, hard: &str) {
    let r = match res {
        "nice" => libc::RLIMIT_NICE,
        "nofile" => libc::RLIMIT_NOFILE,
        "memlock" => libc::RLIMIT_MEMLOCK,
        "core" => libc::RLIMIT_CORE,
        _ => return,
    };
    let v = |s: &str| if s == "unlimited" { libc::RLIM_INFINITY } else { s.parse().unwrap_or(0) };
    let l = libc::rlimit { rlim_cur: v(soft), rlim_max: v(hard) };
    // SAFETY: valid resource constant, pointer to a live rlimit.
    unsafe { libc::setrlimit(r, &l) };
}

/// Parse `export NAME VALUE` lines of an rc file or of the `/data/system/environ/classpath` file
/// (`load_exports` in init: lines `export NAME VALUE`).
pub fn parse_exports(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let w = tokenize(l);
            (w.len() == 3 && w[0] == "export").then(|| (w[1].clone(), w[2].clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_like_init() {
        assert_eq!(tokenize("write /x \"a b\" # c"), ["write", "/x", "a b"]);
        assert_eq!(tokenize("write /linkerconfig/a \\#"), ["write", "/linkerconfig/a", "#"]);
        assert_eq!(tokenize("write /proc/sys/kernel/modprobe \\n"), ["write", "/proc/sys/kernel/modprobe", "\n"]);
    }

    #[test]
    fn parses_sections_and_continuations() {
        let s = parse("import /x.rc\n\non early-init\n    mkdir /a 0755 system system\n    write /b 1 \\\n     2\non init\n    export X y\n");
        let early = s.iter().find(|s| s.trigger == "early-init").unwrap();
        assert_eq!(early.commands.len(), 2);
        assert_eq!(early.commands[1].args, ["write", "/b", "1", "2"]);
        assert_eq!(s.iter().find(|s| s.trigger == "init").unwrap().commands[0].args, ["export", "X", "y"]);
    }

    #[test]
    fn expands_property_defaults() {
        let get = |n: &str| (n == "a.b").then(|| "v".to_string());
        let i = Interp::new(Path::new("/"), &get);
        assert_eq!(i.expand("x${a.b:-d}y${c:-d}z"), "xvydz");
    }
}
