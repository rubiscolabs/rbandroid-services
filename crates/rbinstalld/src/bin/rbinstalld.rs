//! `rbinstalld --device /dev/binder --data /data`: the installd daemon (see [`rbinstalld::daemon`]).

fn main() {
    std::process::exit(rbinstalld::daemon::run(std::env::args().skip(1).collect()));
}
