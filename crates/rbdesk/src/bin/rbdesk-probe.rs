//! `rbdesk-probe`: a tiny D-Bus client for the desktop bridges' own tests (the stage-8 desk driver runs it inside the Android sandbox, where no
//! `busctl` is installed): MPRIS players of Android media sessions, and a ping of the session bus.
//!
//!   rbdesk-probe [--bus ADDR] mpris list                      one line per `org.mpris.MediaPlayer2.*` name
//!   rbdesk-probe [--bus ADDR] mpris get NAME PROPERTY         `PROPERTY=value` (Metadata as `key=value` lines)
//!   rbdesk-probe [--bus ADDR] mpris call NAME METHOD [ARG]    Play / Pause / PlayPause / Stop / Next / Previous / Seek US / SetPosition US / OpenUri URI / Raise

use std::time::Duration;

use rbshell::dbus::{Bus, BusConfig, Message, Value};

fn show(v: &Value) -> String {
    match v {
        Value::Variant(b) => show(b),
        Value::Str(s) | Value::ObjectPath(s) | Value::Signature(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::I32(i) => i.to_string(),
        Value::U32(i) => i.to_string(),
        Value::I64(i) => i.to_string(),
        Value::U64(i) => i.to_string(),
        Value::F64(f) => f.to_string(),
        Value::Array(_, items) => items.iter().map(show).collect::<Vec<_>>().join(","),
        Value::DictEntry(k, v) => format!("{}={}", show(k), show(v)),
        other => format!("{other:?}"),
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut addr = None;
    if args.first().map(String::as_str) == Some("--bus") {
        addr = Some(args.get(1).cloned().unwrap_or_default());
        args.drain(..2.min(args.len()));
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let bus = Bus::connect(BusConfig { address: addr, label: "rbdesk-probe".into(), ..Default::default() });
    if !bus.wait_connected(Duration::from_secs(5)) {
        eprintln!("rbdesk-probe: no session bus");
        std::process::exit(3);
    }
    let call = |dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>| bus.call(Message::method_call(dest, path, iface, member).with_body(body), Some(Duration::from_secs(5)));
    match a.as_slice() {
        ["mpris", "list"] => {
            let r = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", vec![]).unwrap_or_else(|e| fail(e));
            for n in r.body[0].as_string_array().unwrap_or_default().into_iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")) {
                println!("{n}");
            }
        }
        ["mpris", "get", name, prop] => {
            let iface = if matches!(*prop, "Identity" | "DesktopEntry" | "CanRaise" | "CanQuit") { "org.mpris.MediaPlayer2" } else { "org.mpris.MediaPlayer2.Player" };
            let r = call(name, "/org/mpris/MediaPlayer2", "org.freedesktop.DBus.Properties", "Get", vec![Value::s(iface), Value::s(*prop)]).unwrap_or_else(|e| fail(e));
            match r.body[0].as_dict() {
                Some(d) if *prop == "Metadata" => {
                    for (k, v) in d {
                        println!("{k}={}", show(v));
                    }
                }
                _ => println!("{prop}={}", show(&r.body[0])),
            }
        }
        ["mpris", "call", name, method, rest @ ..] => {
            let (iface, body) = match (*method, rest.first()) {
                ("Raise" | "Quit", _) => ("org.mpris.MediaPlayer2", vec![]),
                ("Seek", Some(x)) => ("org.mpris.MediaPlayer2.Player", vec![Value::x(x.parse().unwrap_or(0))]),
                ("SetPosition", Some(x)) => {
                    // the current track id
                    let md = call(name, "/org/mpris/MediaPlayer2", "org.freedesktop.DBus.Properties", "Get", vec![Value::s("org.mpris.MediaPlayer2.Player"), Value::s("Metadata")]).unwrap_or_else(|e| fail(e));
                    let id = md.body[0].as_dict().and_then(|d| d.iter().find(|(k, _)| k == "mpris:trackid").map(|(_, v)| show(v))).unwrap_or_default();
                    ("org.mpris.MediaPlayer2.Player", vec![Value::ObjectPath(id), Value::x(x.parse().unwrap_or(0))])
                }
                ("OpenUri", Some(u)) => ("org.mpris.MediaPlayer2.Player", vec![Value::s(*u)]),
                _ => ("org.mpris.MediaPlayer2.Player", vec![]),
            };
            call(name, "/org/mpris/MediaPlayer2", iface, method, body).unwrap_or_else(|e| fail(e));
            println!("ok");
        }
        _ => {
            eprintln!("usage: rbdesk-probe [--bus ADDR] mpris list | get NAME PROP | call NAME METHOD [ARG]");
            std::process::exit(2);
        }
    }
}

fn fail<T>(e: rbshell::dbus::DbusError) -> T {
    eprintln!("rbdesk-probe: {e}");
    std::process::exit(1)
}
