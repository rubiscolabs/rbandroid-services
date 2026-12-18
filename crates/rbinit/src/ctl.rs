//! The control socket of the production sandbox (`/out/ctl.sock`, which is `$XDG_RUNTIME_DIR/rbandroid-ng/out/ctl.sock` on the host):
//! what the desktop user's `rbandroid` (crates/rbshell, `rbandroid install|remove|list|shell|...`) talks to for everything that is not an app
//! launch (those go over D-Bus to rbserver itself, `com.rubisco.Android.Apps`).
//!
//! It replaces stage 9's `/out/cmd` file + log scraping (still there for the test tools). Protocol, one request per connection:
//!
//! ```text
//! client:  VERB ARGS...\n
//! server:  o <output line>\n   (zero or more; the program's output, in order)
//!          rc <status>\n       (exactly once: the program's exit status; -1 = could not run)
//! ```
//!
//! Every verb runs as the shell uid (2000) in the Android root, like `adb shell`, except `rsh` (root, diagnostics). The socket is a file of the
//! user's run directory (mode 0600): whoever can open it is the user.
//!
//! | verb | runs |
//! |---|---|
//! | `ping` | nothing: `rc 0` |
//! | `install FILE [SPLIT...]` / `install-bundle FILE\|DIR` | `rbpm-install` (one `PackageInstaller` session; bundles: .apkm .xapk .apks) |
//! | `uninstall PKG` / `info PKG` / `list` / `packages` | `rbpm-install` (`packages`: one JSON array of every package) |
//! | `sizes` | root: `du -sk` of every app's code and data directory (`<KB> data/<pkg>` / `<KB> app/<dir>/<pkg>-<hash>`) |
//! | `sh COMMAND LINE` | `/system/bin/sh -c` |
//! | `rsh COMMAND LINE` | the same as root |
//! | `input ARGS` / `am ARGS` | `rbtest input` / `rbtest am` (the injector and the activity launcher of the test driver) |
//! | `launch PKG[/CLASS]` / `stop PKG` | `rbtest am launch` / `am force-stop` (when the D-Bus object is not up) |

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::android_fs::AndroidEnv;
use crate::stage5::as_shell;
use crate::svc;

pub struct Tools<'a> {
    /// `rbtest` and `rbpm-install` inside the sandbox.
    pub test: &'a str,
    pub inst: &'a str,
    /// Extra arguments of every `rbpm-install` (`--install-arg`).
    pub install_args: &'a [String],
}

/// Serves `/out/ctl.sock` until `stop` is set.
pub fn serve(env: &AndroidEnv, tools: &Tools<'_>, path: &str, stop: &AtomicBool) {
    let _ = std::fs::remove_file(path);
    let l = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("rbinit: ctl: cannot listen on {path}: {e}");
            return;
        }
    };
    let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    let _ = l.set_nonblocking(true);
    eprintln!("rbinit: CTL READY {path}");
    std::thread::scope(|scope| {
        while !stop.load(Ordering::SeqCst) {
            match l.accept() {
                Ok((c, _)) => {
                    scope.spawn(move || handle(env, tools, c));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    });
    let _ = std::fs::remove_file(path);
}

fn handle(env: &AndroidEnv, tools: &Tools<'_>, mut c: UnixStream) {
    let _ = c.set_nonblocking(false);
    let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    {
        let mut r = BufReader::new(&c).take_line();
        if r.read_line(&mut line).is_err() {
            return;
        }
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let (rc, out) = run(env, tools, verb, rest);
    let mut text = String::new();
    for l in out.lines() {
        text.push_str("o ");
        text.push_str(l);
        text.push('\n');
    }
    text.push_str(&format!("rc {rc}\n"));
    let _ = c.write_all(text.as_bytes());
}

/// `BufReader::take`-like cap so a client cannot make us buffer without end.
trait TakeLine {
    fn take_line(self) -> std::io::Take<Self>
    where
        Self: Sized + std::io::Read;
}
impl<R: std::io::Read> TakeLine for BufReader<R> {
    fn take_line(self) -> std::io::Take<Self> {
        std::io::Read::take(self, 64 * 1024)
    }
}

fn run(env: &AndroidEnv, t: &Tools<'_>, verb: &str, rest: &str) -> (i32, String) {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let dev = ["--device", "/dev/binder"];
    let installer = |extra: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = vec![t.inst.into(), "--device".into(), "/dev/binder".into(), "--installer".into(), "com.android.shell".into()];
        v.extend(t.install_args.iter().cloned());
        v.extend(extra.iter().map(|s| s.to_string()));
        v
    };
    let shell = |v: Vec<String>| -> (i32, String) {
        let r: Vec<&str> = v.iter().map(String::as_str).collect();
        as_shell(env, &r)
    };
    match verb {
        "ping" => (0, String::new()),
        "install" | "install-multiple" | "install-bundle" if !words.is_empty() => {
            let mut v = installer(&[verb]);
            v.extend(words.iter().map(|s| s.to_string()));
            shell(v)
        }
        "uninstall" | "info" if words.len() == 1 => shell(vec![t.inst.into(), dev[0].into(), dev[1].into(), verb.into(), words[0].into()]),
        "list" | "packages" => shell(vec![t.inst.into(), dev[0].into(), dev[1].into(), verb.into()]),
        "sizes" => match svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", "cd /data && du -sk data/* app/*/* 2>/dev/null"], &env.env, 0, 0, &[]) {
            Ok((_, out)) => (0, out),
            Err(e) => (-1, format!("{e}")),
        },
        "sh" if !rest.is_empty() => as_shell(env, &["/system/bin/sh", "-c", rest]),
        "rsh" if !rest.is_empty() => match svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", rest], &env.env, 0, 0, &[]) {
            Ok((st, out)) => (if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 }, out),
            Err(e) => (-1, format!("{e}")),
        },
        "input" | "am" if !words.is_empty() => {
            let mut v: Vec<String> = vec![t.test.into(), dev[0].into(), dev[1].into(), verb.into()];
            v.extend(words.iter().map(|s| s.to_string()));
            shell(v)
        }
        "launch" if words.len() == 1 => shell(vec![t.test.into(), dev[0].into(), dev[1].into(), "am".into(), "launch".into(), words[0].into()]),
        "stop" if words.len() == 1 => shell(vec![t.test.into(), dev[0].into(), dev[1].into(), "am".into(), "force-stop".into(), words[0].into()]),
        _ => (2, format!("unknown or incomplete request: {verb} {rest}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reply_format_is_lines_then_rc() {
        // the framing the CLI parses: output lines are prefixed, the status line is last
        let out = "a\nb";
        let mut text = String::new();
        for l in out.lines() {
            text.push_str(&format!("o {l}\n"));
        }
        text.push_str("rc 0\n");
        assert_eq!(text, "o a\no b\nrc 0\n");
    }
}
