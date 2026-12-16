//! `rbtrace`: records the binder transactions of an unmodified process tree (ptrace), and reads
//! recordings.
//!
//! ```text
//! rbtrace record [-o FILE] [--no-seccomp] [-p PID]... [--] [CMD ARGS...]
//! rbtrace dump  FILE [--methods TABLE] [--aidl DIR] [--hex N]
//! rbtrace calls FILE [--side server|client|merged] [--methods TABLE] [--aidl DIR]
//! ```
//! `record` with a command forks it under a seccomp filter that stops only binder ioctls and
//! follows everything it forks/execs (use it to start zygote, servicemanager, a whole init script).
//! `-p` attaches to running processes instead (PTRACE_SYSCALL: every syscall stops, slow).
//! Format and limits: docs/core/rbtap.md.

use std::io::Write;
use std::sync::{Arc, Mutex};

use rbtap::decode::{format_recording, DumpOptions, MethodTable};
use rbtap::ptrace::{now_ns, Options, Tracer};
use rbtap::rec::{CallReply, Event, Kind, Recording, Side};

fn usage() -> ! {
    eprintln!(
        "usage:\n  rbtrace record [-o FILE] [--no-seccomp] [-p PID]... [--] [CMD ARGS...]\n  \
         rbtrace dump FILE [--methods TABLE] [--aidl DIR] [--hex N]\n  \
         rbtrace calls FILE [--side server|client|merged] [--methods TABLE] [--aidl DIR]"
    );
    std::process::exit(2)
}

fn die(msg: String) -> ! {
    eprintln!("rbtrace: {msg}");
    std::process::exit(1)
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let sub = args.remove(0);
    match sub.as_str() {
        "record" => record(args),
        "dump" | "calls" => show(&sub, args),
        _ => usage(),
    }
}

fn record(args: Vec<String>) {
    let mut out = String::from("rbtrace.jsonl");
    let mut seccomp = true;
    let mut pids = Vec::new();
    let mut cmd: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => out = it.next().unwrap_or_else(|| usage()),
            "--no-seccomp" => seccomp = false,
            "-p" => pids.push(it.next().and_then(|p| p.parse::<i32>().ok()).unwrap_or_else(|| usage())),
            "--" => {
                cmd = it.collect();
                break;
            }
            _ => {
                cmd.push(a);
                cmd.extend(it.by_ref());
                break;
            }
        }
    }
    if cmd.is_empty() && pids.is_empty() {
        usage();
    }
    let file: Arc<Mutex<std::fs::File>> = Arc::new(Mutex::new(
        std::fs::File::create(&out).unwrap_or_else(|e| die(format!("cannot create {out}: {e}"))),
    ));
    let f2 = file.clone();
    let write = move |e: &Event| {
        let mut f = f2.lock().unwrap();
        let _ = writeln!(f, "{}", e.to_line());
    };
    let mut h = Event::new(Kind::Header, now_ns());
    h.header = vec![
        ("tool".into(), "rbtrace".into()),
        ("arch".into(), std::env::consts::ARCH.into()),
        ("clock".into(), "CLOCK_MONOTONIC ns".into()),
        ("mode".into(), if pids.is_empty() && seccomp { "spawn+seccomp" } else if pids.is_empty() { "spawn+syscall" } else { "attach+syscall" }.into()),
        ("cmd".into(), cmd.join(" ")),
    ];
    write(&h);
    let w2 = write.clone();
    let mut tracer = Tracer::new(Options { seccomp: seccomp && pids.is_empty() }, move |e| w2(&e));
    for p in &pids {
        tracer.attach(*p).unwrap_or_else(|e| die(format!("cannot attach to {p}: {e}")));
    }
    if !cmd.is_empty() {
        tracer.spawn(&cmd).unwrap_or_else(|e| die(format!("cannot start {}: {e}", cmd[0])));
    }
    let code = tracer.run().unwrap_or_else(|e| die(format!("tracing failed: {e}")));
    let _ = file.lock().unwrap().flush();
    eprintln!("rbtrace: done, recording in {out}");
    std::process::exit(code);
}

fn show(sub: &str, args: Vec<String>) {
    let mut file = None;
    let mut table = MethodTable::new();
    let mut opts = DumpOptions::default();
    let mut side = Side::Merged;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--methods" => {
                let p = it.next().unwrap_or_else(|| usage());
                table.load_text(&std::fs::read_to_string(&p).unwrap_or_else(|e| die(format!("{p}: {e}"))));
            }
            "--aidl" => {
                let p = it.next().unwrap_or_else(|| usage());
                let n = table.load_aidl_dir(std::path::Path::new(&p)).unwrap_or_else(|e| die(format!("{p}: {e}")));
                eprintln!("rbtrace: {n} methods from {p}");
            }
            "--hex" => opts.hex_bytes = it.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            "--side" => {
                side = match it.next().as_deref() {
                    Some("server") => Side::Server,
                    Some("client") => Side::Client,
                    Some("merged") => Side::Merged,
                    _ => usage(),
                }
            }
            f if file.is_none() => file = Some(f.to_string()),
            _ => usage(),
        }
    }
    let file = file.unwrap_or_else(|| usage());
    let rec = Recording::load(&file).unwrap_or_else(|e| die(format!("{file}: {e}")));
    if sub == "dump" {
        print!("{}", format_recording(&rec, &table, &opts));
        return;
    }
    let mut comm = std::collections::HashMap::new();
    for e in &rec.events {
        if let (Kind::Proc, Some(p)) = (e.kind, &e.proc_) {
            if !p.comm.is_empty() {
                comm.insert(e.pid, p.comm.clone());
            }
        }
    }
    for c in rec.calls(side) {
        let iface = c.iface();
        let m = iface.as_deref().and_then(|d| table.lookup(d, c.code)).map(|m| format!(".{m}")).unwrap_or_else(|| format!(" code {}", c.code));
        let reply = match &c.reply {
            CallReply::None => "-".to_string(),
            CallReply::Data(b) => format!("{}B", b.data.len()),
            CallReply::Status(s) => format!("status {s}"),
            CallReply::Failed(f) => f.clone(),
        };
        println!(
            "#{} {}:{} {}{}{} {}B -> {}",
            c.id,
            c.pid,
            comm.get(&c.pid).cloned().unwrap_or_default(),
            iface.unwrap_or_else(|| "?".into()),
            m,
            if c.oneway() { " ONEWAY" } else { "" },
            c.request.data.len(),
            reply
        );
    }
}
