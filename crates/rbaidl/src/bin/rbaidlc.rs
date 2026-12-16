//! `rbaidlc`: generates Rust stubs and proxies from AIDL.
//!
//! ```text
//! rbaidlc --root DIR... [--config map.cfg] --out DIR [--only NAME...] [--only-file FILE] [--check]
//! rbaidlc --root DIR... [--config map.cfg] --report [--only NAME...] [--top N]
//! ```

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rbaidl::codegen;
use rbaidl::config::Config;
use rbaidl::tree::SourceTree;

fn usage() -> ! {
    eprintln!(
        "usage: rbaidlc --root DIR... [--config FILE] (--out DIR [--check] | --report [--top N]) [--only NAME...] [--only-file FILE]\n\
         \n  --root DIR       a source root (the directory the package paths start at); repeatable, first wins\n\
         \n  --config FILE    the type mapping (crates/rbifaces/map.cfg)\n\
         \n  --out DIR        where to write the generated modules (stale generated files there are removed)\n\
         \n  --only NAME...   interfaces to generate: qualified names, `pkg.*` (a package), `pkg.**` (and below)\n\
         \n  --only-file F    the same, one per line (`#` comments)\n\
         \n  --check          write nothing; fail if --out is not up to date\n\
         \n  --report [--top N]  the unmapped types that block methods, most blocking first\n\
         \n  --crate-path P, --rt-path P   how generated code names its own tree and rbaidl::rt (default crate::gen, ::rbaidl::rt)"
    );
    std::process::exit(2)
}

fn main() -> ExitCode {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut config: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut only: Vec<String> = Vec::new();
    let mut report = false;
    let mut check = false;
    let mut verbose = false;
    let mut top: Option<usize> = None;
    let mut crate_path = None;
    let mut rt_path = None;
    let mut args = std::env::args().skip(1).peekable();
    while let Some(a) = args.next() {
        let list = |dst: &mut Vec<String>, args: &mut std::iter::Peekable<std::iter::Skip<std::env::Args>>| {
            while let Some(n) = args.peek() {
                if n.starts_with("--") {
                    break;
                }
                dst.push(args.next().unwrap());
            }
        };
        match a.as_str() {
            "--root" => {
                let mut v = Vec::new();
                list(&mut v, &mut args);
                roots.extend(v.into_iter().map(PathBuf::from));
            }
            "--only" => list(&mut only, &mut args),
            "--only-file" => {
                let Some(f) = args.next() else { usage() };
                match std::fs::read_to_string(&f) {
                    Ok(t) => only.extend(
                        t.lines().map(|l| l.split('#').next().unwrap_or("").trim().to_string()).filter(|l| !l.is_empty()),
                    ),
                    Err(e) => {
                        eprintln!("rbaidlc: cannot read {f}: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--config" => config = args.next().map(PathBuf::from),
            "--out" => out = args.next().map(PathBuf::from),
            "--report" => report = true,
            "--check" => check = true,
            "--verbose" | "-v" => verbose = true,
            "--top" => top = args.next().and_then(|n| n.parse().ok()),
            "--crate-path" => crate_path = args.next(),
            "--rt-path" => rt_path = args.next(),
            "-h" | "--help" => usage(),
            other => {
                eprintln!("rbaidlc: unknown argument {other}");
                usage()
            }
        }
    }
    if roots.is_empty() || (out.is_none() && !report) {
        usage();
    }
    let mut cfg = match &config {
        Some(p) => match std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| Config::parse(&t)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rbaidlc: {}: {e}", p.display());
                return ExitCode::from(2);
            }
        },
        None => Config::default(),
    };
    if let Some(c) = crate_path {
        cfg.crate_path = c;
    }
    if let Some(r) = rt_path {
        cfg.rt_path = r;
    }
    let tree = SourceTree::load(&roots);
    for e in &tree.errors {
        eprintln!("rbaidlc: warning: {e}");
    }
    if !tree.duplicates.is_empty() {
        eprintln!(
            "rbaidlc: note: {} types are declared more than once (the first declaration is used; --verbose lists them)",
            tree.duplicates.len()
        );
        if verbose {
            for (name, kept, ignored) in &tree.duplicates {
                eprintln!("rbaidlc:   {name}: {kept} / {ignored}");
            }
        }
    }

    if report {
        let r = codegen::report(&tree, &cfg, &only);
        print!("{}", r.render(top));
        return ExitCode::SUCCESS;
    }
    let out = out.unwrap();
    let g = codegen::generate(&tree, &cfg, &only);
    for n in &g.notes {
        eprintln!("rbaidlc: note: {n}");
    }
    let mut stale = Vec::new();
    // what is in the output directory
    let mut existing = Vec::new();
    collect_rs(&out, &out, &mut existing);
    let want: BTreeSet<&String> = g.files.keys().collect();
    for rel in &existing {
        if !want.contains(rel) && std::fs::read_to_string(out.join(rel)).is_ok_and(|t| t.starts_with("// @generated by rbaidlc")) {
            stale.push(rel.clone());
        }
    }
    let mut changed = 0;
    for (rel, text) in &g.files {
        let path = out.join(rel);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
            continue;
        }
        changed += 1;
        if check {
            eprintln!("rbaidlc: {} is out of date", path.display());
            continue;
        }
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("rbaidlc: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }
    for rel in &stale {
        changed += 1;
        if check {
            eprintln!("rbaidlc: {} is stale", out.join(rel).display());
        } else {
            let _ = std::fs::remove_file(out.join(rel));
        }
    }
    if !check {
        remove_empty_dirs(&out);
    }
    eprintln!("rbaidlc: {} files generated, {} changed", g.files.len(), changed);
    if check && changed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn collect_rs(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_rs(base, &p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

fn remove_empty_dirs(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            remove_empty_dirs(&p);
            let _ = std::fs::remove_dir(&p); // only succeeds when empty
        }
    }
}
