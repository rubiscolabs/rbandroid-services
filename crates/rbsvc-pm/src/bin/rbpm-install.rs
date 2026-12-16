//! `rbpm-install`: see `rbsvc_pm::cli`.
fn main() {
    std::process::exit(rbsvc_pm::cli::run(std::env::args().skip(1).collect()));
}
