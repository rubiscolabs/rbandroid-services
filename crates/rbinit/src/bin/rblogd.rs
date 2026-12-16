//! `rblogd [--socket /dev/socket/logdw]`: print Android log entries to stderr.
fn main() {
    let mut path = String::from("/dev/socket/logdw");
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--socket" => path = a.next().expect("--socket needs a path"),
            _ => {
                eprintln!("usage: rblogd [--socket PATH]");
                std::process::exit(2);
            }
        }
    }
    let l = rbinit::logd::Logd::new(1000);
    l.print_to_stderr();
    if let Err(e) = l.serve(std::path::Path::new(&path)) {
        eprintln!("rblogd: {path}: {e}");
        std::process::exit(1);
    }
    loop {
        std::thread::park();
    }
}
