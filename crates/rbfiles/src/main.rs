//! `rbfiles [--socket PATH] [--print-config]`: the files daemon on its own (rbserver embeds the same server; this binary is for the
//! desktop, for tests and for `rbandroid-show.sh`'s sandbox before the system server is up).

use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let mut sock = PathBuf::from(std::env::var_os("RB_FILES_SOCKET").unwrap_or_else(|| "/data/misc/rbfiles/rbfiles.sock".into()));
    let mut print = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => sock = PathBuf::from(args.next().unwrap_or_default()),
            "--print-config" => print = true,
            _ => {
                eprintln!("usage: rbfiles [--socket PATH] [--print-config]   (roots: RB_FILES_ROOTS / RB_FILES_CONF / the XDG directories)");
                std::process::exit(2);
            }
        }
    }
    let (cfg, log) = rbfiles::config::Config::load(None);
    for l in log {
        eprintln!("rbfiles: {l}");
    }
    if print {
        for r in &cfg.roots {
            println!("{} = {} {}", r.id, r.path.display(), if r.writable { "rw" } else { "ro" });
        }
        return;
    }
    let fs = Arc::new(rbfiles::fs::Fs::new(cfg));
    let me = unsafe { libc::getuid() };
    // the desktop run: only we ourselves (and root) may talk to it
    let server = rbfiles::server::Server::start(&sock, fs, Arc::new(move |u| u == me || u == 0)).unwrap_or_else(|e| {
        eprintln!("rbfiles: {}: {e}", sock.display());
        std::process::exit(1);
    });
    eprintln!("rbfiles: serving {}", server.path.display());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
