//! `rbinit::bridge` against a real, private `dbus-daemon`: a client that authenticates as another uid (what Android's `system`, 1000, does from
//! the rootless sandbox) is accepted once the relay has put the user's uid in the `AUTH EXTERNAL` line, and is refused without the relay.
//! Skipped where there is no `dbus-daemon` (the VM runner): `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbinit --test bridge_dbus`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rbinit::bridge::{listen, Bridge, Kind, Relay};

struct Daemon {
    dir: PathBuf,
    sock: PathBuf,
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start() -> Option<Daemon> {
    if std::env::var_os("RBVM").is_some() {
        return None;
    }
    // sockaddr_un is short: the runtime dir, not a project path
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir = base.join(format!("rbbd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("bus");
    let conf = dir.join("bus.conf");
    std::fs::write(
        &conf,
        format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n",
            sock.display()
        ),
    )
    .unwrap();
    let child = Command::new("dbus-daemon").arg(format!("--config-file={}", conf.display())).arg("--nofork").stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    let t = Instant::now();
    while !sock.exists() && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(Daemon { dir, sock, child })
}

fn hello(mut s: UnixStream, uid_text: &str) -> String {
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let hex: String = uid_text.bytes().map(|b| format!("{b:02x}")).collect();
    s.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes()).unwrap();
    let mut buf = [0u8; 256];
    let n = s.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).trim().to_string()
}

#[test]
fn the_bridge_lets_another_uid_authenticate_as_the_user() {
    let Some(d) = start() else {
        eprintln!("SKIPPED: no dbus-daemon");
        return;
    };
    // the baseline: asking the daemon directly with a uid that is not ours is refused
    let direct = hello(UnixStream::connect(&d.sock).unwrap(), "4242");
    assert!(direct.starts_with("REJECTED"), "the daemon refuses a foreign uid: {direct:?}");
    // through the relay
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    let lp = d.dir.join("bridge");
    let l = listen(&lp).unwrap();
    let relay = Relay::spawn(vec![Bridge { listener: l, real: d.sock.clone(), kind: Kind::Dbus, real_uid: me, allowed_peers: vec![me], label: "test".into() }]).unwrap();
    let via = hello(UnixStream::connect(&lp).unwrap(), "4242");
    assert!(via.starts_with("OK "), "through the bridge the same line is accepted: {via:?}");
    // and a full session works afterwards: NEGOTIATE_UNIX_FD is answered by the daemon, BEGIN switches to the binary protocol
    let mut s = UnixStream::connect(&lp).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"\0AUTH EXTERNAL 34323432\r\nNEGOTIATE_UNIX_FD\r\n").unwrap();
    let mut got = String::new();
    let mut buf = [0u8; 256];
    while !got.contains("AGREE_UNIX_FD") {
        let n = s.read(&mut buf).unwrap();
        assert!(n > 0, "closed: {got:?}");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(got.starts_with("OK "), "{got:?}");
    relay.stop();
}
