//! `rbandroid`: `rbam` under the name the shell's app entries and its `rbandroid close` / `rotation` calls use.
fn main() {
    let mut args = std::env::args();
    let _ = args.next();
    std::process::exit(rbshell::rbam::run("rbandroid", args.collect()));
}
