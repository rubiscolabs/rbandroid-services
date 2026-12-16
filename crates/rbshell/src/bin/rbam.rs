//! `rbam` / `rbandroid`: see `rbshell::rbam`.
fn main() {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    std::process::exit(rbshell::rbam::run(&argv0, args.collect()));
}
