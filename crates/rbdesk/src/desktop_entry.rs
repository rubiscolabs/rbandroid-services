//! Freedesktop `.desktop` files: the parts the open-with bridge needs (Desktop Entry Specification 1.5): parsing, localized names,
//! the desktop file ID, `MimeType=` / scheme handlers, visibility, and `Exec=` field-code expansion.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `[Desktop Entry]` of one file: raw keys (still escaped), localized keys as `Name[de]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub keys: BTreeMap<String, String>,
}

/// `\s \n \t \r \\` (and `\;` is kept for list splitting).
pub fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(';') => out.push_str("\\;"),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Splits a list value on unescaped `;`.
pub fn split_list(v: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut esc = false;
    for c in v.chars() {
        if esc {
            cur.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ';' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter().filter(|s| !s.is_empty()).collect()
}

impl Entry {
    pub fn parse(text: &str) -> Option<Entry> {
        let mut keys = BTreeMap::new();
        let mut in_main = false;
        let mut seen = false;
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if let Some(g) = l.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                in_main = g == "Desktop Entry";
                seen |= in_main;
                continue;
            }
            if !in_main {
                continue;
            }
            if let Some((k, v)) = l.split_once('=') {
                keys.entry(k.trim().to_string()).or_insert_with(|| v.trim_start().to_string());
            }
        }
        seen.then_some(Entry { keys })
    }

    pub fn read(path: &Path) -> Option<Entry> {
        let b = std::fs::read(path).ok()?;
        if b.len() > 256 * 1024 {
            return None;
        }
        Entry::parse(&String::from_utf8_lossy(&b))
    }

    pub fn get(&self, k: &str) -> Option<String> {
        self.keys.get(k).map(|v| unescape(v))
    }

    pub fn flag(&self, k: &str) -> bool {
        self.keys.get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }

    pub fn list(&self, k: &str) -> Vec<String> {
        self.keys.get(k).map(|v| split_list(v)).unwrap_or_default()
    }

    /// A localized string: `Key[lang_COUNTRY]`, `Key[lang]`, then `Key` (`locale` like `de_DE` or `de`).
    pub fn localized(&self, key: &str, locale: &str) -> Option<String> {
        let base = locale.split(['.', '@']).next().unwrap_or("");
        let lang = base.split('_').next().unwrap_or("");
        for cand in [base, lang] {
            if !cand.is_empty() {
                if let Some(v) = self.keys.get(&format!("{key}[{cand}]")) {
                    return Some(unescape(v));
                }
            }
        }
        self.get(key)
    }

    /// `OnlyShowIn` / `NotShowIn` against `XDG_CURRENT_DESKTOP` (a `:` separated list).
    pub fn shown_in(&self, current: &str) -> bool {
        let cur: Vec<&str> = current.split(':').filter(|s| !s.is_empty()).collect();
        let only = self.list("OnlyShowIn");
        let not = self.list("NotShowIn");
        if !only.is_empty() && !only.iter().any(|o| cur.iter().any(|c| c.eq_ignore_ascii_case(o))) {
            return false;
        }
        !not.iter().any(|n| cur.iter().any(|c| c.eq_ignore_ascii_case(n)))
    }
}

/// The desktop file ID of `path` below the `applications` directory `base` (`a/b.desktop` -> `a-b.desktop`).
pub fn desktop_id(base: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let s = rel.to_str()?;
    s.ends_with(".desktop").then(|| s.replace('/', "-"))
}

/// The `applications` directories of the XDG data dirs (user first).
pub fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| home.map(|h| h.join(".local/share")));
    let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_home.into_iter().chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from)).map(|d| d.join("applications")).collect()
}

/// Splits an `Exec=` value into arguments (the spec's quoting: double quotes, backslash escapes `" ` $ \` inside them).
pub fn split_exec(exec: &str) -> Option<Vec<String>> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut have = false;
    let mut in_q = false;
    let mut it = exec.chars().peekable();
    while let Some(c) = it.next() {
        if in_q {
            match c {
                '"' => in_q = false,
                '\\' => match it.next() {
                    Some(n @ ('"' | '`' | '$' | '\\')) => cur.push(n),
                    Some(n) => {
                        cur.push('\\');
                        cur.push(n);
                    }
                    None => return None,
                },
                _ => cur.push(c),
            }
        } else {
            match c {
                '"' => {
                    in_q = true;
                    have = true;
                }
                ' ' | '\t' => {
                    if have || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        have = false;
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if in_q {
        return None;
    }
    if have || !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

/// What the field codes of an `Exec=` expand to.
#[derive(Clone, Debug, Default)]
pub struct ExecArgs {
    /// `file://` URIs or plain paths to open; `%f`/`%F` get paths (local files), `%u`/`%U` get URIs
    pub uris: Vec<String>,
    pub name: String,
    pub icon: Option<String>,
    pub entry_path: Option<String>,
}

fn uri_to_path(u: &str) -> Option<String> {
    crate::clip::file_uri_path(u)
}

/// Expands the field codes (`%f %F %u %U %i %c %k %%`; deprecated `%d %D %n %N %v %m` vanish) and returns the argv.
/// A single-file code (`%f`, `%u`) gets the first item only; the caller launches one process per item when the entry takes one
/// (`wants_one`).
pub fn expand_exec(exec: &str, a: &ExecArgs) -> Option<Vec<String>> {
    let parts = split_exec(exec)?;
    let mut out = vec![];
    for p in parts {
        // a field code is only recognised as a whole argument (except %% inside), %i expands to two arguments
        match p.as_str() {
            "%f" => {
                if let Some(path) = a.uris.first().and_then(|u| uri_to_path(u).or_else(|| (!u.contains("://")).then(|| u.clone()))) {
                    out.push(path);
                }
            }
            "%F" => out.extend(a.uris.iter().filter_map(|u| uri_to_path(u).or_else(|| (!u.contains("://")).then(|| u.clone())))),
            "%u" => {
                if let Some(u) = a.uris.first() {
                    out.push(u.clone());
                }
            }
            "%U" => out.extend(a.uris.iter().cloned()),
            "%i" => {
                if let Some(i) = &a.icon {
                    out.push("--icon".into());
                    out.push(i.clone());
                }
            }
            "%c" => out.push(a.name.clone()),
            "%k" => out.extend(a.entry_path.clone()),
            "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            _ => {
                let mut s = String::new();
                let mut it = p.chars();
                while let Some(c) = it.next() {
                    if c != '%' {
                        s.push(c);
                        continue;
                    }
                    match it.next() {
                        Some('%') => s.push('%'),
                        Some('c') => s.push_str(&a.name),
                        Some('k') => s.push_str(a.entry_path.as_deref().unwrap_or("")),
                        Some('f') | Some('u') => s.push_str(a.uris.first().map(String::as_str).unwrap_or("")),
                        Some(_) | None => {}
                    }
                }
                out.push(s);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Does the Exec line take file / URL arguments at all?
pub fn takes_args(exec: &str) -> bool {
    split_exec(exec).is_some_and(|p| p.iter().any(|a| matches!(a.as_str(), "%f" | "%F" | "%u" | "%U") || a.contains("%f") || a.contains("%u")))
}

/// Does it take only one (`%f` / `%u`) per process?
pub fn takes_one(exec: &str) -> bool {
    split_exec(exec).is_some_and(|p| p.iter().any(|a| matches!(a.as_str(), "%f" | "%u")) && !p.iter().any(|a| matches!(a.as_str(), "%F" | "%U")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "# comment\n[Desktop Entry]\nVersion=1.0\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\nName[de_AT]=Feuerfuchs AT\nExec=firefox %u\nIcon=firefox\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\nCategories=Network;\n\n[Desktop Action new-window]\nName=New Window\nExec=firefox --new-window\n";

    #[test]
    fn parse_picks_the_main_group_and_localizes() {
        let e = Entry::parse(FIREFOX).unwrap();
        assert_eq!(e.get("Name").as_deref(), Some("Firefox"));
        assert_eq!(e.get("Exec").as_deref(), Some("firefox %u"), "the action's Exec is not the entry's");
        assert_eq!(e.list("MimeType"), ["text/html", "x-scheme-handler/http", "x-scheme-handler/https"]);
        assert_eq!(e.localized("Name", "de_AT.UTF-8").as_deref(), Some("Feuerfuchs AT"));
        assert_eq!(e.localized("Name", "de_CH").as_deref(), Some("Feuerfuchs"));
        assert_eq!(e.localized("Name", "fr_FR").as_deref(), Some("Firefox"));
        assert!(Entry::parse("[Other]\nName=x\n").is_none());
    }

    #[test]
    fn escapes_and_lists() {
        assert_eq!(unescape("a\\sb\\nc\\\\d"), "a b\nc\\d");
        assert_eq!(split_list("a;b\\;c;;d"), ["a", "b;c", "d"]);
        let e = Entry::parse("[Desktop Entry]\nNoDisplay=true\nHidden=false\nOnlyShowIn=GNOME;KDE;\n").unwrap();
        assert!(e.flag("NoDisplay") && !e.flag("Hidden") && !e.flag("Missing"));
        assert!(e.shown_in("ubuntu:GNOME") && !e.shown_in("Rubisco") && !e.shown_in(""));
        let e = Entry::parse("[Desktop Entry]\nNotShowIn=Rubisco;\n").unwrap();
        assert!(!e.shown_in("Rubisco") && e.shown_in("GNOME"));
    }

    #[test]
    fn desktop_file_ids() {
        let base = Path::new("/usr/share/applications");
        assert_eq!(desktop_id(base, &base.join("org.gnome.Nautilus.desktop")).as_deref(), Some("org.gnome.Nautilus.desktop"));
        assert_eq!(desktop_id(base, &base.join("kde/okular.desktop")).as_deref(), Some("kde-okular.desktop"));
        assert_eq!(desktop_id(base, &base.join("README")), None);
    }

    #[test]
    fn exec_quoting() {
        assert_eq!(split_exec(r#"env "A B=c d" prog"#).unwrap(), ["env", "A B=c d", "prog"]);
        assert_eq!(split_exec(r#"sh -c "echo \"hi\" \$HOME""#).unwrap(), ["sh", "-c", "echo \"hi\" $HOME"]);
        assert_eq!(split_exec(r#"a "" b"#).unwrap(), ["a", "", "b"], "an empty quoted argument is an argument");
        assert!(split_exec(r#"a "b"#).is_none());
    }

    #[test]
    fn field_codes() {
        let a = ExecArgs { uris: vec!["file:///home/u/a%20b.txt".into(), "https://x.org/".into()], name: "App".into(), icon: Some("ic".into()), entry_path: Some("/p.desktop".into()) };
        assert_eq!(expand_exec("app %U", &a).unwrap(), ["app", "file:///home/u/a%20b.txt", "https://x.org/"]);
        assert_eq!(expand_exec("app %u", &a).unwrap(), ["app", "file:///home/u/a%20b.txt"]);
        assert_eq!(expand_exec("app %F", &a).unwrap(), ["app", "/home/u/a b.txt"], "%F is local files only, as paths");
        assert_eq!(expand_exec("app %f", &a).unwrap(), ["app", "/home/u/a b.txt"]);
        assert_eq!(expand_exec("app %i %c %k --x=%%", &a).unwrap(), ["app", "--icon", "ic", "App", "/p.desktop", "--x=%"]);
        assert_eq!(expand_exec("app %d %n --url=%u", &a).unwrap(), ["app", "--url=file:///home/u/a%20b.txt"]);
        let none = ExecArgs::default();
        assert_eq!(expand_exec("app %U", &none).unwrap(), ["app"], "no files: the plain command");
        assert!(takes_args("app %U") && !takes_args("app --flag"));
        assert!(takes_one("app %u") && !takes_one("app %U"));
        assert!(expand_exec("", &none).is_none());
    }
}
