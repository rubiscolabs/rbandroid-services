//! The D-Bus client against a real `dbus-daemon` (a private one), and against independent clients
//! (`dbus-send`, python-dbus) as oracles for the wire format.

#[macro_use]
mod common;

use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbshell::dbus::*;

fn bus(p: &PrivateBus, label: &str) -> Bus {
    let b = Bus::connect(BusConfig { label: label.into(), ..BusConfig::with_address(&p.address) });
    assert!(b.wait_connected(Duration::from_secs(5)), "{label} connects");
    b
}

struct Echo {
    calls: Mutex<Vec<String>>,
}
impl ObjectHandler for Echo {
    fn introspect(&self) -> String {
        "<interface name=\"com.test.Echo\"><method name=\"Echo\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"out\"/></method>\
         <method name=\"Sum\"><arg type=\"ai\" direction=\"in\"/><arg type=\"i\" direction=\"out\"/></method>\
         <method name=\"Dict\"><arg type=\"a{sv}\" direction=\"in\"/><arg type=\"a{ss}\" direction=\"out\"/></method></interface>\n"
            .into()
    }
    fn call(&self, c: &Message) -> MethodResult {
        let member = c.member.clone().unwrap_or_default();
        self.calls.lock().unwrap().push(member.clone());
        match member.as_str() {
            "Echo" => Ok(vec![c.body[0].clone()]),
            "Sum" => {
                let sum: i32 = c.body[0].as_array().unwrap().iter().filter_map(Value::as_i32).sum();
                Ok(vec![Value::I32(sum)])
            }
            "Dict" => {
                let d = c.body[0].as_dict().ok_or_else(|| MethodError::invalid_args("a{sv}"))?;
                let out: Vec<Value> = d
                    .into_iter()
                    .map(|(k, v)| Value::DictEntry(Box::new(Value::s(k)), Box::new(Value::s(format!("{v:?}")))))
                    .collect();
                Ok(vec![Value::Array(Type::DictEntry(Box::new(Type::Str), Box::new(Type::Str)), out)])
            }
            "Boom" => Err(MethodError::failed("boom")),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

#[test]
fn connects_calls_and_gets_signals() {
    let p = private_bus!();
    let a = bus(&p, "a");
    let b = bus(&p, "b");
    assert!(a.unique_name().unwrap().starts_with(':'));

    // a plain daemon call
    let r = a.call(Message::method_call(BUS_NAME, BUS_PATH, BUS_NAME, "ListNames"), None).unwrap();
    let names = r.body[0].as_string_array().unwrap();
    assert!(names.contains(&"org.freedesktop.DBus".to_string()));
    assert!(names.contains(&b.unique_name().unwrap()));

    // signals: b subscribes, a emits
    let got = Arc::new(Mutex::new(vec![]));
    let g = got.clone();
    b.subscribe(MatchRule::signal("com.test.S", "Ping").path("/p"), move |m| g.lock().unwrap().push(m.body.clone()));
    a.emit("/p", "com.test.S", "Ping", vec![Value::s("hello"), Value::u(5)]).unwrap();
    a.emit("/other", "com.test.S", "Ping", vec![Value::s("not for b")]).unwrap();
    let v = wait_for("signal", || got.lock().unwrap().first().cloned());
    assert_eq!(v, vec![Value::s("hello"), Value::u(5)]);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(got.lock().unwrap().len(), 1, "the other path did not match");

    // an error reply
    let e = a.call(Message::method_call(BUS_NAME, BUS_PATH, BUS_NAME, "NoSuchMethod"), None).unwrap_err();
    assert!(e.is_unknown_method(), "{e:?}");
    // a call to a name nobody owns
    let e = a.call(Message::method_call("com.nobody.Here", "/", "a.B", "C"), None).unwrap_err();
    assert!(e.is_unknown_method(), "{e:?}");
    a.close();
    b.close();
}

#[test]
fn names_owner_watch_and_exported_objects() {
    let p = private_bus!();
    let server = bus(&p, "server");
    let client = bus(&p, "client");

    let echo = Arc::new(Echo { calls: Mutex::new(vec![]) });
    server.export("/com/test/Echo", echo.clone());
    assert!(matches!(server.request_name("com.test.Service", NAME_FLAG_DO_NOT_QUEUE), Some(1) | Some(4)));

    // the client watches the name: told of the current owner, then of changes
    let owners = Arc::new(Mutex::new(vec![]));
    let o = owners.clone();
    client.watch_name("com.test.Service", move |x| o.lock().unwrap().push(x));
    wait_for("initial owner", || (owners.lock().unwrap().last() == Some(&Some(server.unique_name().unwrap()))).then_some(()));

    let call = |member: &str, body: Vec<Value>| client.call(Message::method_call("com.test.Service", "/com/test/Echo", "com.test.Echo", member).with_body(body), None);
    assert_eq!(call("Echo", vec![Value::s("héllo")]).unwrap().body, vec![Value::s("héllo")]);
    assert_eq!(call("Sum", vec![Value::Array(Type::I32, vec![Value::I32(3), Value::I32(4)])]).unwrap().body, vec![Value::I32(7)]);
    let d = call("Dict", vec![Value::dict_sv([("a", Value::Byte(1)), ("b", Value::bytes(&[9]))])]).unwrap();
    assert_eq!(d.body[0].as_dict().unwrap().len(), 2);
    let e = call("Boom", vec![]).unwrap_err();
    assert_eq!(e, DbusError::Remote { name: "org.freedesktop.DBus.Error.Failed".into(), message: "boom".into() });
    assert!(call("Nope", vec![]).unwrap_err().is_unknown_method());
    let e = client.call(Message::method_call("com.test.Service", "/no/such", "com.test.Echo", "Echo").with_body(vec![Value::s("x")]), None).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.UnknownObject"));

    // standard interfaces
    client.call(Message::method_call("com.test.Service", "/com/test/Echo", "org.freedesktop.DBus.Peer", "Ping"), None).unwrap();
    let xml = client.call(Message::method_call("com.test.Service", "/com/test", "org.freedesktop.DBus.Introspectable", "Introspect"), None).unwrap();
    assert!(xml.body[0].as_str().unwrap().contains("<node name=\"Echo\"/>"));

    // the owner goes away: the watcher hears None
    server.close();
    wait_for("owner gone", || (owners.lock().unwrap().last() == Some(&None)).then_some(()));
    client.close();
}

#[test]
fn a_blocking_handler_can_call_back_and_calls_time_out() {
    let p = private_bus!();
    let a = bus(&p, "a");
    let b = bus(&p, "b");
    // b exports `Relay`, which calls a method of a while handling (the dispatch thread blocks in `call`)
    struct Relay {
        bus: WeakBus,
        target: String,
    }
    impl ObjectHandler for Relay {
        fn call(&self, c: &Message) -> MethodResult {
            if c.member.as_deref() == Some("Slow") {
                std::thread::sleep(Duration::from_millis(600));
                return Ok(vec![]);
            }
            let bus = self.bus.upgrade().unwrap();
            let r = bus
                .call(Message::method_call(&self.target, "/x", "com.test.X", "Value"), Some(Duration::from_secs(3)))
                .map_err(|e| MethodError::failed(e.to_string()))?;
            Ok(r.body)
        }
    }
    struct Val;
    impl ObjectHandler for Val {
        fn call(&self, _: &Message) -> MethodResult {
            Ok(vec![Value::u(42)])
        }
    }
    a.export("/x", Arc::new(Val));
    b.export("/relay", Arc::new(Relay { bus: b.downgrade(), target: a.unique_name().unwrap() }));
    let r = a.call(Message::method_call(&b.unique_name().unwrap(), "/relay", "com.test.R", "Go"), None).unwrap();
    assert_eq!(r.body, vec![Value::u(42)]);
    // a call that takes longer than its deadline
    let e = a.call(Message::method_call(&b.unique_name().unwrap(), "/relay", "com.test.R", "Slow"), Some(Duration::from_millis(150))).unwrap_err();
    assert_eq!(e, DbusError::Timeout);
}

#[test]
fn reconnects_and_restores_names_exports_matches_and_hooks() {
    let mut p = private_bus!();
    let svc = bus(&p, "svc");
    let peer = bus(&p, "peer");
    let echo = Arc::new(Echo { calls: Mutex::new(vec![]) });
    svc.export("/e", echo);
    svc.request_name("com.test.Persist", NAME_FLAG_DO_NOT_QUEUE);
    let sigs = Arc::new(AtomicU32::new(0));
    let s = sigs.clone();
    svc.subscribe(MatchRule::signal("com.test.S", "Tick"), move |_| {
        s.fetch_add(1, Ordering::SeqCst);
    });
    let connects = Arc::new(AtomicU32::new(0));
    let disconnects = Arc::new(AtomicU32::new(0));
    let (c, d) = (connects.clone(), disconnects.clone());
    svc.on_connect(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    svc.on_disconnect(move || {
        d.fetch_add(1, Ordering::SeqCst);
    });
    wait_for("first hook", || (connects.load(Ordering::SeqCst) == 1).then_some(()));
    let gen0 = svc.generation();

    // a pending call when the daemon dies fails; then everything comes back
    p.restart();
    wait_for("hooks after the restart", || (connects.load(Ordering::SeqCst) == 2 && disconnects.load(Ordering::SeqCst) == 1).then_some(()));
    assert!(svc.generation() > gen0);
    assert!(peer.wait_connected(Duration::from_secs(10)));
    // the name is ours again, the object answers, the match rule works
    wait_for("name restored", || peer.get_name_owner("com.test.Persist").ok().flatten());
    let r = peer.call(Message::method_call("com.test.Persist", "/e", "com.test.Echo", "Echo").with_body(vec![Value::s("again")]), None).unwrap();
    assert_eq!(r.body, vec![Value::s("again")]);
    peer.emit("/", "com.test.S", "Tick", vec![]).unwrap();
    wait_for("signal after reconnect", || (sigs.load(Ordering::SeqCst) == 1).then_some(()));
    svc.close();
    peer.close();
}

#[test]
fn calls_fail_fast_while_the_bus_is_down_and_a_missing_bus_is_not_an_error() {
    // nothing listens here: the bus never connects, calls fail at once, nothing panics or hangs
    let b = Bus::connect(BusConfig { reconnect_max: Duration::from_millis(200), ..BusConfig::with_address("unix:path=/nonexistent/rbshell-test/bus") });
    assert!(!b.wait_connected(Duration::from_millis(300)));
    assert_eq!(b.call(Message::method_call("a.b", "/", "a.b", "C"), None).unwrap_err(), DbusError::NotConnected);
    assert_eq!(b.emit("/", "a.b", "C", vec![]).unwrap_err(), DbusError::NotConnected);
    b.close();
    assert_eq!(b.call(Message::method_call("a.b", "/", "a.b", "C"), None).unwrap_err(), DbusError::Closed);
}

#[test]
fn address_parsing() {
    assert_eq!(parse_address("unix:path=/run/user/1000/bus"), vec![Transport::Path("/run/user/1000/bus".into())]);
    assert_eq!(
        parse_address("unix:path=/a%20b/bus,guid=abc;unix:abstract=/tmp/dbus-XYZ,guid=1;tcp:host=x,port=1"),
        vec![Transport::Path("/a b/bus".into()), Transport::Abstract("/tmp/dbus-XYZ".into())]
    );
    assert!(parse_address("tcp:host=localhost").is_empty());
    assert!(parse_address("").is_empty());
}

// ---- independent oracles -------------------------------------------------------------------------

#[test]
fn dbus_send_and_busctl_can_talk_to_our_object() {
    if !which("dbus-send") || !which("busctl") {
        eprintln!("skipped: dbus-send / busctl missing");
        return;
    }
    let p = private_bus!();
    let svc = bus(&p, "svc");
    svc.export("/com/test/Echo", Arc::new(Echo { calls: Mutex::new(vec![]) }));
    svc.request_name("com.test.Service", NAME_FLAG_DO_NOT_QUEUE);

    // dbus-send encodes the call, decodes our reply
    let out = Command::new("dbus-send")
        .args([&format!("--bus={}", p.address), "--print-reply", "--dest=com.test.Service", "/com/test/Echo", "com.test.Echo.Echo", "string:from dbus-send ✓"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text} {}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("from dbus-send ✓"), "{text}");
    let out = Command::new("dbus-send")
        .args([&format!("--bus={}", p.address), "--print-reply", "--dest=com.test.Service", "/com/test/Echo", "com.test.Echo.Sum", "array:int32:1,2,39"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("int32 42"), "{}", String::from_utf8_lossy(&out.stdout));

    // busctl introspects it (uses our XML) and calls a{sv}
    let out = Command::new("busctl").args(["--address", &p.address, "introspect", "com.test.Service", "/com/test/Echo"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("com.test.Echo") && text.contains(".Echo"), "{text}");
    let out = Command::new("busctl")
        .args(["--address", &p.address, "call", "com.test.Service", "/com/test/Echo", "com.test.Echo", "Dict", "a{sv}", "2", "n", "i", "5", "m", "s", "x"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text} {}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("a{ss} 2"), "{text}");
    svc.close();
}

#[test]
fn python_dbus_is_an_independent_peer() {
    let ok = Command::new("python3").args(["-I", "-c", "import dbus"]).output().map(|o| o.status.success()).unwrap_or(false);
    if !ok {
        eprintln!("skipped: python-dbus missing");
        return;
    }
    let p = private_bus!();
    let svc = bus(&p, "svc");
    svc.export("/com/test/Echo", Arc::new(Echo { calls: Mutex::new(vec![]) }));
    svc.request_name("com.test.Service", NAME_FLAG_DO_NOT_QUEUE);
    // a python client calls us with rich types and listens for our signals
    let script = r#"
import sys, dbus
bus = dbus.bus.BusConnection(sys.argv[1])
o = bus.get_object('com.test.Service', '/com/test/Echo')
i = dbus.Interface(o, 'com.test.Echo')
assert i.Echo('xé€') == 'xé€'
assert i.Sum(dbus.Array([1, 2, 3], signature='i')) == 6
d = i.Dict(dbus.Dictionary({'u': dbus.Byte(4), 's': 'str', 'a': dbus.Array(['q', 'r'], signature='s'), 'st': dbus.Struct(('a', dbus.UInt32(1)), signature='su')}, signature='sv'))
assert set(d.keys()) == {'u', 's', 'a', 'st'}, d
try:
    i.Boom()
    raise SystemExit('no error')
except dbus.DBusException as e:
    assert 'boom' in str(e)
print('python ok')
"#;
    let out = Command::new("python3").args(["-I", "-c", script, &p.address]).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("python ok"));

    // and a python service whose method calls we make (decoding what libdbus encodes)
    let service = r#"
import sys, dbus, dbus.service, dbus.mainloop.glib
from gi.repository import GLib
dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.bus.BusConnection(sys.argv[1], mainloop=dbus.mainloop.glib.DBusGMainLoop())
name = dbus.service.BusName('com.test.Py', bus)
class O(dbus.service.Object):
    @dbus.service.method('com.test.Py', in_signature='', out_signature='sa{sv}a(sss)ayx')
    def Get(self):
        return ('é', {'k': dbus.Boolean(True), 'n': dbus.Int64(-5)}, [('a','b','c')], dbus.ByteArray(b'\x01\x02\x03'), dbus.Int64(1 << 40))
O(bus, '/py')
print('ready', flush=True)
GLib.timeout_add(8000, lambda: sys.exit(0))
GLib.MainLoop().run()
"#;
    let mut child = Command::new("python3").args(["-I", "-c", service, &p.address]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
    assert!(line.starts_with("ready"), "{line}");
    let r = svc.call(Message::method_call("com.test.Py", "/py", "com.test.Py", "Get"), None).unwrap();
    assert_eq!(r.signature(), "sa{sv}a(sss)ayx");
    assert_eq!(r.body[0], Value::s("é"));
    let d = r.body[1].as_dict().unwrap();
    assert!(d.iter().any(|(k, v)| k == "k" && v.as_bool() == Some(true)));
    assert!(d.iter().any(|(k, v)| k == "n" && v.as_i64() == Some(-5)));
    assert_eq!(r.body[2].as_array().unwrap()[0], Value::Struct(vec![Value::s("a"), Value::s("b"), Value::s("c")]));
    assert_eq!(r.body[3].as_bytes().unwrap(), vec![1, 2, 3]);
    assert_eq!(r.body[4].as_i64(), Some(1 << 40));
    let _ = child.kill();
    svc.close();
}
