//! `rbprops`: create, inspect and serve an Android property directory.
//!
//! ```text
//! rbprops init  --root ROOTFS --dev DIR [--extra FILE]... [--set k=v]... [--minimal]
//!               [--cmdline STR] [--bootconfig FILE]
//! rbprops get   --dev DIR NAME
//! rbprops list  --dev DIR
//! rbprops set   (--dev DIR | --socket PATH) NAME VALUE
//! rbprops serve --dev DIR --socket PATH [--system-socket PATH] [--persist-dir DIR]
//!               [--root ROOTFS [--extra FILE]... [--set k=v]... [--minimal]]   (init first)
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rbprops::client;
use rbprops::service::{ContextsSource, InitOptions, ServiceConfig};
use rbprops::{PropertyReader, PropertyService, SystemProperties};

fn usage() -> ExitCode {
    eprintln!(
        "usage:
  rbprops init  --root ROOTFS --dev DIR [--extra FILE]... [--set k=v]... [--minimal] [--cmdline STR] [--bootconfig FILE]
  rbprops get   --dev DIR NAME
  rbprops list  --dev DIR
  rbprops set   (--dev DIR | --socket PATH) NAME VALUE
  rbprops serve --dev DIR --socket PATH [--system-socket PATH] [--persist-dir DIR]
                [--root ROOTFS [--extra FILE]... [--set k=v]... [--minimal]]
  rbprops create --dev DIR [--contexts FILE] | apply --dev DIR SCRIPT
  rbprops info-build CONTEXTS_FILE OUT | info-lookup PROPERTY_INFO NAME..."
    );
    ExitCode::from(2)
}

#[derive(Default)]
struct Args {
    root: Option<PathBuf>,
    dev: Option<PathBuf>,
    socket: Option<PathBuf>,
    system_socket: Option<PathBuf>,
    persist_dir: Option<PathBuf>,
    extra: Vec<PathBuf>,
    sets: Vec<(String, String)>,
    minimal: bool,
    cmdline: Option<String>,
    bootconfig: Option<String>,
    contexts: Option<PathBuf>,
    apply: Option<PathBuf>,
    rest: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--root" => a.root = Some(val("--root")?.into()),
            "--dev" => a.dev = Some(val("--dev")?.into()),
            "--socket" => a.socket = Some(val("--socket")?.into()),
            "--system-socket" => a.system_socket = Some(val("--system-socket")?.into()),
            "--persist-dir" => a.persist_dir = Some(val("--persist-dir")?.into()),
            "--extra" => a.extra.push(val("--extra")?.into()),
            "--minimal" => a.minimal = true,
            "--contexts" => a.contexts = Some(val("--contexts")?.into()),
            "--apply" => a.apply = Some(val("--apply")?.into()),
            "--cmdline" => a.cmdline = Some(val("--cmdline")?),
            "--bootconfig" => {
                let f = val("--bootconfig")?;
                a.bootconfig = Some(std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?);
            }
            "--set" => {
                let kv = val("--set")?;
                let (k, v) = kv.split_once('=').ok_or("--set needs k=v")?;
                a.sets.push((k.to_string(), v.to_string()));
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => a.rest.push(arg.clone()),
        }
    }
    Ok(a)
}

fn init_opts(a: &Args, persist_dir: Option<PathBuf>) -> InitOptions {
    let mut config = ServiceConfig::default();
    config.persist_dir = persist_dir;
    config.log = Arc::new(|m| eprintln!("rbprops: {m}"));
    InitOptions {
        config,
        contexts: if a.minimal { ContextsSource::Minimal } else { ContextsSource::Auto },
        extra_files: a.extra.clone(),
        overrides: a.sets.clone(),
        cmdline: a.cmdline.clone(),
        bootconfig: a.bootconfig.clone(),
        recovery: false,
    }
}

fn print_report(r: &rbprops::service::InitReport) {
    println!(
        "properties: {} (ro: {}, long: {}); areas: {}; files: {}; warnings: {}; failed: {}",
        r.properties,
        r.ro,
        r.long,
        r.areas,
        r.load.loaded.len(),
        r.load.warnings.len(),
        r.failed.len()
    );
    for f in &r.load.loaded {
        println!("  loaded {f}");
    }
    for w in r.load.warnings.iter().chain(&r.failed) {
        eprintln!("  warning: {w}");
    }
}

fn run() -> Result<ExitCode, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first() else { return Ok(usage()) };
    let a = parse(&argv[1..])?;
    let need = |o: &Option<PathBuf>, n: &str| o.clone().ok_or(format!("{n} is required"));
    match cmd.as_str() {
        "init" => {
            let root = need(&a.root, "--root")?;
            let dev = need(&a.dev, "--dev")?;
            let (_svc, report) = PropertyService::from_dirs(&root, &dev, &init_opts(&a, None)).map_err(|e| e.to_string())?;
            print_report(&report);
        }
        "get" => {
            let dev = need(&a.dev, "--dev")?;
            let name = a.rest.first().ok_or("get needs a NAME")?;
            let r = PropertyReader::open(&dev).map_err(|e| e.to_string())?;
            match r.get(name) {
                Some(v) => println!("{v}"),
                None => return Ok(ExitCode::from(1)),
            }
        }
        "list" => {
            let dev = need(&a.dev, "--dev")?;
            let r = PropertyReader::open(&dev).map_err(|e| e.to_string())?;
            let mut all = r.list();
            all.sort_by(|x, y| x.name.cmp(&y.name));
            for p in all {
                println!("[{}]: [{}]", p.name, p.value);
            }
        }
        "set" => {
            if a.rest.len() != 2 {
                return Ok(usage());
            }
            let (name, value) = (&a.rest[0], &a.rest[1]);
            if let Some(sock) = &a.socket {
                let code = client::set_property(sock, name, value).map_err(|e| e.to_string())?;
                if code != 0 {
                    return Err(format!("property service refused: 0x{code:x}"));
                }
            } else {
                // direct write: only safe when no service is running on this directory
                let dev = need(&a.dev, "--dev")?;
                let mut p = SystemProperties::open(&dev).map_err(|e| e.to_string())?;
                p.set(name, value).map_err(|e| e.to_string())?;
            }
        }
        "create" | "apply" => {
            // rbprops create --dev DIR [--contexts FILE] [--apply SCRIPT]: an empty property directory
            // rbprops apply  --dev DIR SCRIPT: lines `add NAME VALUE` / `update NAME VALUE` / `set NAME VALUE`
            let dev = need(&a.dev, "--dev")?;
            let mut script = a.apply.clone();
            let mut sp = if cmd == "create" {
                let entries = match &a.contexts {
                    Some(f) => {
                        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
                        rbprops::info::parse_property_info_file(&text, true).0
                    }
                    None => Vec::new(),
                };
                let sp = SystemProperties::create(&dev, &entries).map_err(|e| e.to_string())?;
                println!("created {} ({} contexts)", dev.display(), sp.info().num_contexts().unwrap_or(0));
                sp
            } else {
                script = Some(a.rest.first().ok_or("apply needs a SCRIPT")?.into());
                SystemProperties::open(&dev).map_err(|e| e.to_string())?
            };
            if let Some(script) = script {
                let script = std::fs::read_to_string(&script).map_err(|e| format!("{}: {e}", script.display()))?;
                for (n, line) in script.lines().enumerate() {
                    let mut it = line.splitn(3, ' ');
                    let (Some(op), Some(name)) = (it.next(), it.next()) else { continue };
                    let value = it.next().unwrap_or("");
                    let r = match op {
                        "add" => sp.add(name, value),
                        "update" => sp.update(name, value),
                        "set" => sp.set(name, value),
                        _ => continue,
                    };
                    r.map_err(|e| format!("line {}: {op} {name}: {e}", n + 1))?;
                }
            }
        }
        "info-build" => {
            // rbprops info-build CONTEXTS_FILE OUT: serialize a property_contexts file
            if a.rest.len() != 2 {
                return Ok(usage());
            }
            let text = std::fs::read_to_string(&a.rest[0]).map_err(|e| e.to_string())?;
            let (entries, errors) = rbprops::info::parse_property_info_file(&text, true);
            for e in errors {
                eprintln!("parse error: {e}");
            }
            let bytes = rbprops::info::build_trie(&entries, rbprops::info::DEFAULT_CONTEXT, rbprops::info::DEFAULT_TYPE)?;
            std::fs::write(&a.rest[1], &bytes).map_err(|e| e.to_string())?;
            println!("{} entries, {} bytes", entries.len(), bytes.len());
        }
        "info-lookup" => {
            // rbprops info-lookup PROPERTY_INFO NAME...: context and type of names
            let Some((file, names)) = a.rest.split_first() else { return Ok(usage()) };
            let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
            let area = rbprops::PropertyInfoArea::parse(&bytes).map_err(|e| e.to_string())?;
            for n in names {
                let (c, t) = area.get(n);
                println!("{n} {} {}", c.unwrap_or("(null)"), t.unwrap_or("(null)"));
            }
        }
        "serve" => {
            let dev = need(&a.dev, "--dev")?;
            let socket = need(&a.socket, "--socket")?;
            let svc = if let Some(root) = &a.root {
                let (svc, report) =
                    PropertyService::from_dirs(root, &dev, &init_opts(&a, a.persist_dir.clone())).map_err(|e| e.to_string())?;
                print_report(&report);
                svc
            } else {
                let sys = SystemProperties::open(&dev).map_err(|e| e.to_string())?;
                let mut cfg = ServiceConfig::default();
                cfg.persist_dir = a.persist_dir.clone();
                cfg.log = Arc::new(|m| eprintln!("rbprops: {m}"));
                PropertyService::new(sys, cfg)
            };
            let n = svc.load_persistent();
            eprintln!("rbprops: {n} persistent properties loaded");
            // `ctl.*` has no init to talk to here: log it
            svc.set_ctl_handler(|r| eprintln!("rbprops: ctl.{} {} (pid {})", r.msg, r.arg, r.pid));
            let mut main = svc.serve(&socket, 0o666, None).map_err(|e| format!("{}: {e}", socket.display()))?;
            let mut system = match &a.system_socket {
                Some(p) => Some(svc.serve(p, 0o660, Some(rbprops::service::AID_SYSTEM)).map_err(|e| e.to_string())?),
                None => None,
            };
            eprintln!("rbprops: serving {}", socket.display());
            main.wait();
            if let Some(s) = system.as_mut() {
                s.stop();
            }
        }
        _ => return Ok(usage()),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rbprops: {e}");
            ExitCode::FAILURE
        }
    }
}
