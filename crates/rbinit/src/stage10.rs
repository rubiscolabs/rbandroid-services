//! Stage 10: a REAL Android VPN app end to end (docs/svc/net.md "Verification: WireGuard in the VM").
//!
//! The guest has a NIC on qemu's user-mode network (`--net`); `tools/vpn/run-vpn-test.sh` runs a userspace WireGuard peer
//! (`tools/vpn/wgpeer`, wireguard-go on a netstack) on the host's loopback, which the guest reaches as `10.0.2.2:PORT`. This stage:
//!
//! 1. installs the real WireGuard APK (`--ext-apk`) and the suite app (`--install-apk`),
//! 2. checks that, without a VPN, the suite app's active network is not a VPN,
//! 3. gives WireGuard its tunnel config (`--vpn-conf`) and its "remote control" setting, does what VpnDialogs' ConfirmDialog does
//!    (`rbtest vpn authorize`), and switches the tunnel on the way a controller app does (the suite app sends WireGuard's documented
//!    `SET_TUNNEL_UP` broadcast),
//! 4. waits for WireGuard's `VpnService.establish()` (a real tun fd from `rbnet`, `protect()` through `fwmarkd`, wireguard-go in the app
//!    encrypting, the peer decrypting): the suite app must see a VPN as its active network and fetch `http://10.99.0.1:8080/hello`, an address
//!    that exists only inside the tunnel, and resolve `tunnel.test` through the tunnel's DNS,
//! 5. the same from a process outside the Android user's uid range (a "Linux" uid): it must NOT reach the tunnel while the scope is
//!    `android-only`, and MUST after `system` (rbvpn's routes on this host; the test hook `RB_VPN_TEST_SCOPE_FILE` stands in for the shell),
//!    and not again after `android-only`,
//! 6. disconnects (`rbvpn` / the Android side revoke) and checks that everything is gone.
//!
//! Every check prints `VPNTEST ok|FAIL name: detail`; the process exit code is the number of failures.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::android_fs::AndroidEnv;
use crate::boot::Opts;
use crate::logd::Entry;
use crate::stage5::{as_shell, Checks};
use crate::stage8::provision;
use crate::svc::{self, Reaper};

const SUITE: &str = "com.rubisco.test.suite";
const WG: &str = "com.wireguard.android";
const WG_RECEIVER: &str = "com.wireguard.android/com.wireguard.android.model.TunnelManager$IntentReceiver";
/// A uid outside the Android user 0 range (0..99999): a "Linux" process.
const LINUX_UID: u32 = 150_000;
const SCOPE_FILE: &str = "/data/local/tmp/vpn-scope";

struct Tape(Arc<Mutex<Vec<Entry>>>);

impl Tape {
    fn new(env: &AndroidEnv) -> Tape {
        let v: Arc<Mutex<Vec<Entry>>> = Default::default();
        let w = v.clone();
        env.logd.add_sink(move |e| w.lock().unwrap().push(e.clone()));
        Tape(v)
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn wait(&self, from: usize, needle: &str, secs: u64) -> Option<Entry> {
        let t = Instant::now();
        loop {
            if let Some(e) = self.0.lock().unwrap().iter().skip(from).find(|e| e.msg.contains(needle)) {
                return Some(e.clone());
            }
            if t.elapsed() > Duration::from_secs(secs) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    fn results(&self, from: usize) -> Vec<String> {
        self.0.lock().unwrap().iter().skip(from).filter(|e| e.tag == "RbSuite" && e.msg.starts_with("RESULT vpn.")).map(|e| e.msg.clone()).collect()
    }
}

fn vpntest(c: &mut Checks, ok: bool, name: &str, detail: &str) {
    eprintln!("VPNTEST {} {name}: {detail}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        c.bad += 1;
    }
}

fn wait_rbserver(from: usize, needle: &str, secs: u64) -> Option<String> {
    let t = Instant::now();
    loop {
        if let Some(l) = svc::captured("rbserver").into_iter().skip(from).find(|l| l.contains(needle)) {
            return Some(l);
        }
        if t.elapsed() > Duration::from_secs(secs) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn uid_of(info: &str) -> i64 {
    info.split("uid:").nth(1).and_then(|x| x.split_whitespace().next()).and_then(|x| x.parse().ok()).unwrap_or(-1)
}

/// What a process with this uid gets from `GET /hello` of the peer inside the tunnel (toybox `nc`).
fn http_as(env: &AndroidEnv, uid: u32, what: &str) -> String {
    let script = "printf 'GET /hello HTTP/1.0\\r\\nHost: x\\r\\n\\r\\n' | nc -w 6 10.99.0.1 8080";
    match svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", script], &env.env, uid, uid, &[]) {
        Ok((st, out)) => {
            eprintln!("--- {what} (uid {uid}): {} {:?}", svc::describe_status(st), out.trim());
            out
        }
        Err(e) => {
            eprintln!("--- {what} (uid {uid}): ERROR {e}");
            String::new()
        }
    }
}

/// What a process with this uid gets from the suite VPN app's echo (`10.50.0.1`, answered by `SuiteVpnService` on its tun): UDP echo through toybox `nc`.
fn udp_echo_as(env: &AndroidEnv, uid: u32, what: &str) -> bool {
    let script = "printf 'ping-through-the-vpn' | nc -u -w 3 10.50.0.1 7";
    match svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", script], &env.env, uid, uid, &[]) {
        Ok((st, out)) => {
            eprintln!("--- {what} (uid {uid}): {} {:?}", svc::describe_status(st), out.trim());
            out.contains("ping-through-the-vpn")
        }
        Err(e) => {
            eprintln!("--- {what} (uid {uid}): ERROR {e}");
            false
        }
    }
}

/// An ICMP echo to the echo VPN (`ping`), as this uid.
fn ping_as(env: &AndroidEnv, uid: u32) -> bool {
    match svc::run_in_root(&env.cfg.root, &["/system/bin/ping", "-c", "2", "-W", "3", "10.50.0.1"], &env.env, uid, uid, &[]) {
        Ok((st, out)) => {
            eprintln!("--- ping (uid {uid}): {} {:?}", svc::describe_status(st), out.trim().lines().last().unwrap_or(""));
            out.contains("bytes from") || out.contains("2 received") || out.contains("2 packets received")
        }
        Err(_) => false,
    }
}

/// The suite app's `vpnprobe` step: its `RESULT vpn.*` lines (`name -> PASS|FAIL detail`).
fn probe(env: &AndroidEnv, test: &str, tape: &Tape, expect_vpn: bool, url: Option<&str>, dns: Option<&str>) -> Vec<String> {
    let m = tape.len();
    let ev = if expect_vpn { "true" } else { "false" };
    let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "vpnprobe", "--ez", "expect_vpn", ev];
    if let Some(u) = url {
        a.extend(["--es", "url", u]);
    }
    if let Some(d) = dns {
        a.extend(["--es", "dnsname", d]);
    }
    let _ = as_shell(env, &a);
    let done = tape.wait(m, "DONE vpnprobe", 90).is_some();
    let r = tape.results(m);
    for l in &r {
        eprintln!("  suite: {l}");
    }
    if !done {
        eprintln!("  suite: the probe did not finish");
    }
    r
}

fn passed(results: &[String], name: &str) -> Option<(bool, String)> {
    results.iter().find_map(|l| {
        let rest = l.strip_prefix("RESULT ")?;
        let (n, tail) = rest.split_once(' ')?;
        (n == name).then(|| (tail.starts_with("PASS"), tail.to_string()))
    })
}

pub fn stage10(o: &Opts, env: &AndroidEnv, _reaper: &Reaper) -> i32 {
    let (Some(test), Some(inst)) = (&o.rbtest, &o.rbpm_install) else {
        eprintln!("rbinit: stage 10 needs --rbtest and --rbpm-install");
        return 1;
    };
    let (test, inst) = (test.to_str().unwrap(), inst.to_str().unwrap());
    let Some(conf) = &o.vpn_conf else {
        eprintln!("rbinit: stage 10 needs --vpn-conf FILE");
        return 1;
    };
    let tape = Tape::new(env);
    let mut c = Checks { bad: 0, limits: 0 };
    provision(env, test);

    // ---------------------------------------------------------------------------------------------------- 1. install
    for apk in o.ext_apks.iter().chain(o.install_apks.iter()) {
        let p = apk.to_str().unwrap();
        let t = Instant::now();
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", p]);
        vpntest(&mut c, rc == 0, "install", &format!("{p} ({:.1}s): {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or("")));
    }
    let (_, wg_info) = as_shell(env, &[inst, "--device", "/dev/binder", "info", WG]);
    let wg_uid = uid_of(&wg_info);
    vpntest(&mut c, wg_uid >= 10000, "wireguard.installed", &format!("uid {wg_uid}"));
    if wg_uid < 10000 {
        return 1;
    }

    // ---------------------------------------------------------------------------------------------------- 2. the network, without a VPN
    let up = wait_rbserver(0, "validated: true", 90).is_some();
    vpntest(&mut c, up, "network.default_validated", "the guest's default network is up and validated (the peer's UDP port is reachable through 10.0.2.2)");
    let base = probe(env, test, &tape, false, None, None);
    let (ok, d) = passed(&base, "vpn.network").unwrap_or((false, "no result".into()));
    vpntest(&mut c, ok, "baseline.no_vpn", &d);

    // ---------------------------------------------------------------------------------------------------- 2b. the suite's own VPN app (an echo on its tun)
    // This isolates the platform (consent, establishVpn, the tun fd, the VPN network, netd's rules, scope, revocation) from the app under test.
    {
        let rb = svc::captured("rbserver").len();
        let mut e = env.env.clone();
        e.insert("RUST_BACKTRACE".into(), "1".into());
        let (_, out) = svc::run_in_root(&env.cfg.root, &[test, "--device", "/dev/binder", "vpn", "authorize", SUITE], &e, 1000, 1000, &[]).unwrap_or((-1, String::new()));
        vpntest(&mut c, out.contains("prepareVpn -> true"), "echo_vpn.consent", out.trim());
        let m0 = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "vpnsvc"]);
        let est = wait_rbserver(rb, "establishVpn:", 60);
        vpntest(&mut c, est.is_some(), "echo_vpn.establish", &est.unwrap_or_else(|| "the suite's VpnService never established".into()));
        let up = tape.wait(m0, "VPNSVC established", 20).is_some();
        vpntest(&mut c, up, "echo_vpn.tun_fd", "the app got a ParcelFileDescriptor of the tun and runs its echo thread");
        let bound = wait_rbserver(rb, "bound com.rubisco.test.suite", 20);
        vpntest(&mut c, bound.is_some(), "echo_vpn.bound", &bound.unwrap_or_else(|| "the system never bound the VpnService".into()));
        let probe1 = probe(env, test, &tape, true, None, None);
        let (ok, d) = passed(&probe1, "vpn.network").unwrap_or((false, "no result".into()));
        vpntest(&mut c, ok, "echo_vpn.active_network_is_the_vpn", &d);
        vpntest(&mut c, ping_as(env, 2000), "echo_vpn.icmp_shell_uid", "ping 10.50.0.1 as the shell uid is answered by the app's echo through the tun");
        vpntest(&mut c, udp_echo_as(env, 10_200, "an app uid, UDP echo"), "echo_vpn.udp_app_uid", "an Android app uid reaches the echo");
        vpntest(&mut c, !udp_echo_as(env, LINUX_UID, "Linux uid, scope android-only"), "echo_vpn.linux_uid_android_only", "a uid outside the Android user's range does NOT use the tunnel");
        let r1 = svc::captured("rbserver").len();
        let _ = std::fs::write(env.host(SCOPE_FILE), "system\n");
        let active = wait_rbserver(r1, "scope system phase active", 40);
        vpntest(&mut c, active.is_some(), "echo_vpn.scope_system_active", &active.unwrap_or_else(|| "the host side never became active".into()));
        vpntest(&mut c, udp_echo_as(env, LINUX_UID, "Linux uid, scope system"), "echo_vpn.linux_uid_system", "after `system` the Linux uid reaches the echo through the tunnel");
        vpntest(&mut c, udp_echo_as(env, 10_200, "an app uid, still"), "echo_vpn.udp_app_uid_still", "the Android app uid still does");
        let r2 = svc::captured("rbserver").len();
        let _ = std::fs::write(env.host(SCOPE_FILE), "android-only\n");
        let back = wait_rbserver(r2, "scope android-only phase android-only", 30);
        vpntest(&mut c, back.is_some(), "echo_vpn.scope_android_only_again", &back.unwrap_or_else(|| "the scope did not go back".into()));
        vpntest(&mut c, !udp_echo_as(env, LINUX_UID, "Linux uid, android-only again"), "echo_vpn.linux_uid_android_only_again", "the Linux uid is out of the tunnel again");
        // the user disconnects in the shell: the app is told (VpnService.onRevoke through the AM bind), the VPN network goes away
        let r3 = svc::captured("rbserver").len();
        let m1 = tape.len();
        let _ = std::fs::write(env.host(SCOPE_FILE), "disconnect\n");
        let revoked = tape.wait(m1, "VPNSVC onRevoke", 30);
        vpntest(&mut c, revoked.is_some(), "echo_vpn.on_revoke", "VpnService.onRevoke() reached the app (bound by the system, LAST_CALL_TRANSACTION)");
        let gone = wait_rbserver(r3, "connected: false", 30);
        vpntest(&mut c, gone.is_some(), "echo_vpn.disconnected", &gone.unwrap_or_else(|| "the VPN network was not removed".into()));
        let after = probe(env, test, &tape, false, None, None);
        let (ok, d) = passed(&after, "vpn.network").unwrap_or((false, "no result".into()));
        vpntest(&mut c, ok, "echo_vpn.after_disconnect_no_vpn", &d);
        // an app that dies: stop the process, its tun goes with it (RTM_DELLINK), the network goes away (new: the link monitor)
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "vpnsvc"]);
        let est2 = wait_rbserver(r3, "establishVpn:", 60);
        vpntest(&mut c, est2.is_some(), "echo_vpn.reestablish", "the same app can establish again after a disconnect (consent kept)");
        let r4 = svc::captured("rbserver").len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
        let died = wait_rbserver(r4, "connected: false", 40);
        vpntest(&mut c, died.is_some(), "echo_vpn.app_killed_ends_the_vpn", &died.unwrap_or_else(|| "the VPN network survived the death of its app".into()));
        let _ = std::fs::write(env.host(SCOPE_FILE), "android-only\n");
    }

    // ---------------------------------------------------------------------------------------------------- 3. give WireGuard its tunnel
    let dir = env.host(&format!("/data/data/{WG}"));
    let files = dir.join("files");
    let ds = files.join("datastore");
    let _ = std::fs::create_dir_all(&ds);
    let conf_text = std::fs::read_to_string(conf).unwrap_or_default();
    vpntest(&mut c, conf_text.contains("[Peer]"), "conf.read", &format!("{} bytes of tunnel config", conf_text.len()));
    let _ = std::fs::write(files.join("home.conf"), &conf_text);
    // androidx DataStore `settings.preferences_pb`: { "allow_remote_control_intents": true } (the setting that lets other apps switch tunnels)
    let key = b"allow_remote_control_intents";
    let mut pb = vec![0x0a, (2 + key.len() + 4) as u8, 0x0a, key.len() as u8];
    pb.extend_from_slice(key);
    pb.extend_from_slice(&[0x12, 0x02, 0x08, 0x01]);
    let _ = std::fs::write(ds.join("settings.preferences_pb"), &pb);
    for p in [&dir, &files, &ds, &files.join("home.conf"), &ds.join("settings.preferences_pb")] {
        let cp = std::ffi::CString::new(p.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: chown/chmod of paths we just created.
        unsafe {
            libc::chown(cp.as_ptr(), wg_uid as u32, wg_uid as u32);
            libc::chmod(cp.as_ptr(), if p.is_dir() { 0o771 } else { 0o660 });
        }
    }
    // the user's consent, as VpnDialogs' ConfirmDialog records it (`rbtest` as uid 1000 like VpnDialogs)
    let mut e = env.env.clone();
    e.insert("RUST_BACKTRACE".into(), "1".into());
    let (st, out) = svc::run_in_root(&env.cfg.root, &[test, "--device", "/dev/binder", "vpn", "authorize", WG], &e, 1000, 1000, &[]).unwrap_or((-1, String::new()));
    eprintln!("--- system$ rbtest vpn authorize {WG}: {} {}", svc::describe_status(st), out.trim());
    vpntest(&mut c, out.contains("prepareVpn -> true"), "consent", out.trim());
    let (rc, o2) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", SUITE, "com.wireguard.android.permission.CONTROL_TUNNELS"]);
    eprintln!("  pm grant CONTROL_TUNNELS to the suite app: rc {rc} {}", o2.trim());

    // ---------------------------------------------------------------------------------------------------- 4. the tunnel
    let rb0 = svc::captured("rbserver").len();
    let m = tape.len();
    // A user switches a tunnel on inside WireGuard's own UI, so WireGuard is the foreground app when it starts its VpnService (Android lets a foreground
    // app start services; a background one is refused by `ActiveServices`): open WireGuard first, then send its remote-control broadcast from a
    // receiver of the suite app (no activity of ours takes the foreground).
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.wireguard.android/.activity.MainActivity"]);
    eprintln!("  open WireGuard: rc {rc} {}", out.trim());
    let up = wait_rbserver(rb0, "com.wireguard.android/com.wireguard.android.activity.MainActivity", 30).is_some() || tape.wait(m, "WireGuard/Application", 30).is_some();
    eprintln!("  WireGuard is up: {up}");
    std::thread::sleep(Duration::from_secs(8));
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "broadcast", "com.rubisco.test.suite/com.rubisco.test.suite.SuiteReceiver", "com.rubisco.test.suite.WGCTL", "--es", "tunnel", "home"]);
    vpntest(&mut c, rc == 0, "wgctl.sent", out.trim());
    let est = wait_rbserver(rb0, "establishVpn:", 60);
    vpntest(&mut c, est.is_some(), "vpnservice.establish", &est.clone().unwrap_or_else(|| "WireGuard never called VpnService.establish()".into()));
    if est.is_none() {
        // everything the WireGuard process and the services said, to see why
        let pids: Vec<i32> = tape.0.lock().unwrap().iter().skip(m).filter(|e| e.msg.contains("created for com.wireguard.android")).map(|e| e.pid).collect();
        for e in tape.0.lock().unwrap().iter().skip(m).filter(|e| pids.contains(&e.pid) && !e.msg.contains("nativeloader") && !e.msg.contains("userfaultfd")).take(120) {
            eprintln!("  LOG {}", e.format().chars().take(240).collect::<String>());
        }
        for l in svc::captured("rbserver").into_iter().skip(rb0).filter(|l| l.contains("ervice") || l.contains("vpn") || l.contains("Vpn")).take(40) {
            eprintln!("  [rbserver] {}", &l[..l.len().min(260)]);
        }
        return c.bad as i32;
    }
    let connected = wait_rbserver(rb0, "VpnStatusChanged { package: Some(\"com.wireguard.android\"), connected: true }", 20).is_some();
    vpntest(&mut c, connected, "vpn.connected", "ConnectivityService registered the VPN network (VpnStatusChanged connected)");
    // WireGuard's handshake with the peer happens on the first packet: the probe below sends it
    let apps = probe(env, test, &tape, true, Some("http://10.99.0.1:8080/hello"), Some("tunnel.test"));
    for name in ["vpn.network", "vpn.dns", "vpn.http", "vpn.http.big"] {
        let (ok, d) = passed(&apps, name).unwrap_or((false, "no result".into()));
        vpntest(&mut c, ok, &format!("android_app.{name}"), &d);
    }
    // a process of the Android user that is not an app (the shell, uid 2000): in the VPN's uid range too
    let out = http_as(env, 2000, "shell uid through the VPN");
    vpntest(&mut c, out.contains("hello through the tunnel"), "android_uid.shell_http", out.trim());

    // ---------------------------------------------------------------------------------------------------- 5. the whole system
    let out = http_as(env, LINUX_UID, "Linux uid, scope android-only");
    vpntest(&mut c, !out.contains("hello through the tunnel"), "linux_uid.android_only_does_not_use_the_tunnel", out.trim());
    let rb1 = svc::captured("rbserver").len();
    let _ = std::fs::write(env.host(SCOPE_FILE), "system\n");
    let active = wait_rbserver(rb1, "scope system phase active", 40);
    vpntest(&mut c, active.is_some(), "scope.system_active", &active.clone().unwrap_or_else(|| "the host side never became active".into()));
    for l in svc::captured("rbserver").into_iter().skip(rb1).filter(|l| l.contains("vpn")).take(12) {
        eprintln!("  [rbserver] {}", &l[..l.len().min(220)]);
    }
    let out = http_as(env, LINUX_UID, "Linux uid, scope system");
    vpntest(&mut c, out.contains("hello through the tunnel"), "linux_uid.system_uses_the_tunnel", out.trim());
    let rb2 = svc::captured("rbserver").len();
    let _ = std::fs::write(env.host(SCOPE_FILE), "android-only\n");
    let back = wait_rbserver(rb2, "scope android-only phase android-only", 30);
    vpntest(&mut c, back.is_some(), "scope.android_only_again", &back.unwrap_or_else(|| "the scope did not go back".into()));
    let out = http_as(env, LINUX_UID, "Linux uid, scope android-only again");
    vpntest(&mut c, !out.contains("hello through the tunnel"), "linux_uid.android_only_again", out.trim());
    let out = http_as(env, 2000, "shell uid, still through the VPN");
    vpntest(&mut c, out.contains("hello through the tunnel"), "android_uid.still_uses_the_tunnel", out.trim());

    // ---------------------------------------------------------------------------------------------------- 6. the app disconnects
    let rb3 = svc::captured("rbserver").len();
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "wgctl", "--ez", "up", "false", "--es", "tunnel", "home"]);
    let gone = wait_rbserver(rb3, "connected: false", 40);
    vpntest(&mut c, rc == 0 && gone.is_some(), "vpn.disconnected", &gone.unwrap_or_else(|| "no VpnStatusChanged(connected=false) after SET_TUNNEL_DOWN".into()));
    let after = probe(env, test, &tape, false, None, None);
    let (ok, d) = passed(&after, "vpn.network").unwrap_or((false, "no result".into()));
    vpntest(&mut c, ok, "after.no_vpn", &d);
    for l in svc::captured("rbserver").into_iter().filter(|l| l.contains("vpn") || l.contains("establishVpn") || l.contains("VpnStatusChanged")).take(60) {
        eprintln!("  [rbserver] {}", &l[..l.len().min(260)]);
    }
    eprintln!("rbinit: STAGE 10: {} check(s) failed", c.bad);
    c.bad as i32
}
