//! Network validation: the HTTP captive-portal probe of Android's `NetworkMonitor`, as a small functional core plus one
//! blocking effect.
//!
//! What `NetworkMonitor.sendDnsAndHttpProbes` / `CaptivePortalProbeResult` decide (packages/modules/NetworkStack):
//! the probe is `GET <captive_portal_http_url>` (default `http://connectivitycheck.gstatic.com/generate_204`) without
//! following redirects; **204 = valid**, **200..=399 (any other success or redirect) = captive portal** (the network
//! works only after a login), **anything else or no answer = failed** (not validated, retried with a growing delay).
//! `Settings.Global.captive_portal_mode` decides whether there is a probe at all: `IGNORE` (0) = the network is
//! treated as validated without probing, `PROMPT` (1, default) and `AVOID_BAD_WIFI` (2) probe.
//!
//! Not implemented: the HTTPS probe (needs TLS: a network where only the HTTPS probe succeeds counts as valid in
//! Android), the fallback URLs, partial connectivity, private-DNS probes. A captive portal result is reported as
//! "not validated" (`NET_CAPABILITY_CAPTIVE_PORTAL` is not published).

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::time::Duration;

/// `Settings.Global.CAPTIVE_PORTAL_MODE_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptivePortalMode {
    Ignore = 0,
    Prompt = 1,
    AvoidBadWifi = 2,
}

impl CaptivePortalMode {
    pub fn from_setting(v: i64) -> CaptivePortalMode {
        match v {
            0 => CaptivePortalMode::Ignore,
            2 => CaptivePortalMode::AvoidBadWifi,
            _ => CaptivePortalMode::Prompt,
        }
    }
}

/// The result of one evaluation (`CaptivePortalProbeResult`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No verdict yet (the first probe is running).
    Pending,
    /// 204, or the mode says not to probe.
    Valid,
    /// A 200..=399 answer that is not 204: a login page or redirect (`Location` if there was one).
    CaptivePortal(Option<String>),
    /// No answer, a bad status line or a status outside 200..=399.
    Failed(String),
}

impl Verdict {
    pub fn is_valid(&self) -> bool {
        *self == Verdict::Valid
    }
}

/// A parsed `http://host[:port]/path` URL (only plain HTTP is probed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_http_url(url: &str) -> Option<HttpUrl> {
    let rest = url.strip_prefix("http://")?;
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (h.trim_matches(|c| c == '[' || c == ']'), p.parse().ok()?),
        _ => (auth, 80),
    };
    if host.is_empty() {
        return None;
    }
    Some(HttpUrl { host: host.into(), port, path: path.into() })
}

/// The request line and headers `NetworkMonitor` sends (`HttpURLConnection`, no redirects, `Connection: close`).
pub fn request_bytes(u: &HttpUrl, user_agent: &str) -> Vec<u8> {
    let host = if u.port == 80 { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
    format!("GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {user_agent}\r\nAccept: */*\r\nConnection: close\r\n\r\n", u.path).into_bytes()
}

/// `CaptivePortalProbeResult.isSuccessCode/isPortalCode`: 204 valid, 200..=399 portal, else failed.
pub fn verdict_for_status(status: u16, location: Option<String>) -> Verdict {
    match status {
        204 => Verdict::Valid,
        200..=399 => Verdict::CaptivePortal(location),
        s => Verdict::Failed(format!("HTTP {s}")),
    }
}

/// Status code and `Location` of a response head.
pub fn parse_response_head(head: &str) -> Option<(u16, Option<String>)> {
    let mut lines = head.split("\r\n");
    let status = lines.next()?;
    let mut it = status.split_whitespace();
    if !it.next()?.starts_with("HTTP/") {
        return None;
    }
    let code: u16 = it.next()?.parse().ok()?;
    let loc = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.trim().to_string());
    Some((code, loc))
}

/// One probe: resolve, connect (each socket carries `SO_MARK = mark`), send, read the response head.
pub fn probe_http(
    url: &HttpUrl,
    resolve: &dyn Fn(&str) -> io::Result<Vec<IpAddr>>,
    mark: u32,
    timeout: Duration,
) -> Verdict {
    let addrs = match url.host.parse::<IpAddr>() {
        Ok(a) => vec![a],
        Err(_) => match resolve(&url.host) {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => return Verdict::Failed(format!("{}: no addresses", url.host)),
            Err(e) => return Verdict::Failed(format!("DNS {}: {e}", url.host)),
        },
    };
    let mut last = String::from("no address");
    for a in addrs {
        match probe_one(SocketAddr::new(a, url.port), url, mark, timeout) {
            Ok(v) => return v,
            Err(e) => last = format!("{a}: {e}"),
        }
    }
    Verdict::Failed(last)
}

fn probe_one(addr: SocketAddr, url: &HttpUrl, mark: u32, timeout: Duration) -> io::Result<Verdict> {
    let mut s = TcpStream::connect_timeout(&addr, timeout)?;
    if mark != 0 {
        // SAFETY: setsockopt with a u32 on an open socket; failure is ignored (default routing then).
        unsafe {
            libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_MARK, &mark as *const u32 as *const libc::c_void, 4);
        }
    }
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(&request_bytes(url, "Rubisco-NetworkMonitor"))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    let head = text.split("\r\n\r\n").next().unwrap_or("");
    Ok(match parse_response_head(head) {
        Some((code, loc)) => verdict_for_status(code, loc),
        None => Verdict::Failed("not an HTTP response".into()),
    })
}

/// Delay before the next evaluation after `failures` failed ones (`NetworkMonitor`: 1 s doubling up to 10 minutes; capped
/// at 60 s here so that a test run does not wait for minutes).
pub fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.min(6)).min(60))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn urls() {
        let u = parse_http_url("http://connectivitycheck.gstatic.com/generate_204").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("connectivitycheck.gstatic.com", 80, "/generate_204"));
        let u = parse_http_url("http://127.0.0.1:8080/x?y=1").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("127.0.0.1", 8080, "/x?y=1"));
        assert_eq!(parse_http_url("http://h").unwrap().path, "/");
        assert!(parse_http_url("https://h/").is_none());
        assert!(parse_http_url("http:///x").is_none());
    }

    #[test]
    fn statuses() {
        assert_eq!(verdict_for_status(204, None), Verdict::Valid);
        assert_eq!(verdict_for_status(200, None), Verdict::CaptivePortal(None));
        assert_eq!(verdict_for_status(302, Some("http://login".into())), Verdict::CaptivePortal(Some("http://login".into())));
        assert!(matches!(verdict_for_status(404, None), Verdict::Failed(_)));
        assert!(matches!(verdict_for_status(500, None), Verdict::Failed(_)));
        assert_eq!(parse_response_head("HTTP/1.1 302 Found\r\nLocation: http://x/\r\nA: b"), Some((302, Some("http://x/".into()))));
        assert_eq!(parse_response_head("garbage"), None);
        assert_eq!(CaptivePortalMode::from_setting(0), CaptivePortalMode::Ignore);
        assert_eq!(CaptivePortalMode::from_setting(1), CaptivePortalMode::Prompt);
        assert_eq!(CaptivePortalMode::from_setting(7), CaptivePortalMode::Prompt);
    }

    fn server(reply: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut b = [0u8; 2048];
            let n = c.read(&mut b).unwrap();
            c.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&b[..n]).to_string()
        });
        (port, h)
    }

    fn no_dns(_: &str) -> io::Result<Vec<IpAddr>> {
        Err(io::Error::other("no dns"))
    }

    #[test]
    fn probe_against_local_servers() {
        let t = Duration::from_secs(3);
        let (p, h) = server("HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
        let v = probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/generate_204".into() }, &no_dns, 0, t);
        assert_eq!(v, Verdict::Valid);
        let req = h.join().unwrap();
        assert!(req.starts_with("GET /generate_204 HTTP/1.1\r\n"), "{req}");
        assert!(req.contains(&format!("Host: 127.0.0.1:{p}\r\n")));

        let (p, _) = server("HTTP/1.1 302 Found\r\nLocation: http://portal.example/login\r\n\r\n");
        let v = probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/".into() }, &no_dns, 0, t);
        assert_eq!(v, Verdict::CaptivePortal(Some("http://portal.example/login".into())));

        let (p, _) = server("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nlogin");
        assert!(matches!(probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/".into() }, &no_dns, 0, t), Verdict::CaptivePortal(None)));

        let (p, _) = server("HTTP/1.1 503 Service Unavailable\r\n\r\n");
        assert!(matches!(probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/".into() }, &no_dns, 0, t), Verdict::Failed(_)));

        let (p, _) = server("not http at all\r\n\r\n");
        assert!(matches!(probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/".into() }, &no_dns, 0, t), Verdict::Failed(_)));
    }

    #[test]
    fn dns_failure_and_closed_port_fail() {
        let t = Duration::from_millis(500);
        assert!(matches!(probe_http(&HttpUrl { host: "no.such.host".into(), port: 80, path: "/".into() }, &no_dns, 0, t), Verdict::Failed(m) if m.contains("DNS")));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        assert!(matches!(probe_http(&HttpUrl { host: "127.0.0.1".into(), port: p, path: "/".into() }, &no_dns, 0, t), Verdict::Failed(_)));
    }

    #[test]
    fn retry_backoff() {
        assert_eq!(retry_delay(0), Duration::from_secs(1));
        assert_eq!(retry_delay(3), Duration::from_secs(8));
        assert_eq!(retry_delay(30), Duration::from_secs(60));
    }
}
