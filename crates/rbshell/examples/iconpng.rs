//! `iconpng APK OUT.png`: the launcher icon of an APK as the app grid gets it (the PNG itself, or the composed adaptive / vector icon).
//!
//! `cargo run -p rbshell --example iconpng -- base.apk icon.png`

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [apk, out] = args.as_slice() else {
        eprintln!("usage: iconpng APK OUT.png");
        std::process::exit(2);
    };
    let Some((size, rgba)) = rbshell::desktop::launcher_icon_rgba(std::path::Path::new(apk), "en-US") else {
        eprintln!("{apk}: no launcher icon could be made (a vector / adaptive layer this build cannot draw?)");
        std::process::exit(1);
    };
    let png = rbshell::util::png_rgba(size as u32, size as u32, &rgba).expect("png");
    std::fs::write(out, png).expect("write");
    println!("{out}: {size}x{size}");
}
