//! The `dnsproxyd` protocol (`/dev/socket/dnsproxyd`), server side.
//!
//! Wire format, from the two ends of the real protocol:
//! * client: bionic `getaddrinfo.c` (`android_getaddrinfo_proxy`), `gethnamaddr.c`
//!   (`gethostbyname_internal`, `android_gethostbyaddrfornetcontext_proxy_internal`),
//!   `libnetd_client` `NetdClient.cpp` (`resNetworkSend`, `resNetworkResult`, `getNetworkForDnsInternal`);
//! * server: `DnsProxyListener.cpp` (commands, `sendaddrinfo`, `sendhostent`, `sendCodeAndBe32`) and
//!   `SocketClient.cpp` (`sendCode` = 3 digits + NUL, `sendBinaryMsg` = code + NUL + be32 length +
//!   data, `sendMsg` = "<code> <text>" + NUL).
//!
//! A request is one NUL-terminated string of space separated words; the connection serves any
//! number of requests until the client closes it:
//!
//! ```text
//! getaddrinfo <host|^> <service|^> <flags> <family> <socktype> <protocol> <netid>
//! gethostbyname <netid> <name|^> <af>
//! gethostbyaddr <addr> <len> <af> <netid>
//! resnsend <netid> <flags> <base64 DNS message>
//! getdnsnetid <netid>
//! ```

use std::io::{self, Read, Write};
use std::net::IpAddr;

use crate::dns::*;

/// `ResponseCode::DnsProxyQueryResult` / `DnsProxyOperationFailed` / `CommandSyntaxError` / `CommandParameterError`.
pub const DNS_PROXY_QUERY_RESULT: i32 = 222;
pub const DNS_PROXY_OPERATION_FAILED: i32 = 401;
pub const COMMAND_SYNTAX_ERROR: i32 = 500;
pub const COMMAND_PARAMETER_ERROR: i32 = 501;
/// `NETID_USE_LOCAL_NAMESERVERS` (DnsProxydProtocol.h).
pub const NETID_USE_LOCAL_NAMESERVERS: u32 = 0x8000_0000;
/// `FrameworkListener` `CMD_BUF_SIZE`: the longest command.
pub const MAX_COMMAND: usize = 4096;

/// `SocketClient::sendCode`: three digits and a NUL.
pub fn code(c: i32) -> Vec<u8> {
    let mut v = format!("{:03}", c).into_bytes();
    v.push(0);
    v
}
/// `SocketClient::sendBinaryMsg`: code, NUL, be32 length, data.
pub fn binary_msg(c: i32, data: &[u8]) -> Vec<u8> {
    let mut v = code(c);
    v.extend_from_slice(&(data.len() as u32).to_be_bytes());
    v.extend_from_slice(data);
    v
}
/// `SocketClient::sendMsg(code, text, false)`: "<code> <text>" and a NUL.
pub fn text_msg(c: i32, text: &str) -> Vec<u8> {
    let mut v = format!("{c} {text}").into_bytes();
    v.push(0);
    v
}
fn be32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}
fn len_data(v: &mut Vec<u8>, d: &[u8]) {
    be32(v, d.len() as u32);
    v.extend_from_slice(d);
}

/// `sendaddrinfo` stream: `222\0`, then for each entry `be32(1) flags family socktype protocol
/// len(addr)+addr len(canon)+canon\0`, then `be32(0)`. Failure: `401\0` + be32(4) + the EAI code.
pub fn encode_addrinfo_response(r: &Result<Vec<AddrInfo>, i32>) -> Vec<u8> {
    match r {
        Err(rv) => binary_msg(DNS_PROXY_OPERATION_FAILED, &rv.to_ne_bytes()),
        Ok(list) => {
            let mut v = code(DNS_PROXY_QUERY_RESULT);
            for a in list {
                be32(&mut v, 1);
                be32(&mut v, a.flags as u32);
                be32(&mut v, a.family as u32);
                be32(&mut v, a.socktype as u32);
                be32(&mut v, a.protocol as u32);
                len_data(&mut v, &a.addr);
                match &a.canonname {
                    Some(n) => {
                        let mut d = n.as_bytes().to_vec();
                        d.push(0);
                        len_data(&mut v, &d);
                    }
                    None => be32(&mut v, 0),
                }
            }
            be32(&mut v, 0);
            v
        }
    }
}

/// `sendhostent`: name\0, aliases (each len+data\0, then len 0), addrtype, length, addresses (each
/// 16 bytes: the real server copies a 16 byte buffer, IPv4 uses the first 4), then len 0.
pub fn encode_hostent_response(r: &Result<HostEnt, i32>) -> Vec<u8> {
    match r {
        Err(_) => binary_msg(DNS_PROXY_OPERATION_FAILED, &[]),
        Ok(h) => {
            let mut v = code(DNS_PROXY_QUERY_RESULT);
            let mut n = h.name.as_bytes().to_vec();
            n.push(0);
            len_data(&mut v, &n);
            for a in &h.aliases {
                let mut d = a.as_bytes().to_vec();
                d.push(0);
                len_data(&mut v, &d);
            }
            be32(&mut v, 0);
            be32(&mut v, h.addrtype as u32);
            be32(&mut v, h.length as u32);
            for a in &h.addrs {
                let mut d = [0u8; 16];
                match a {
                    IpAddr::V4(x) => d[..4].copy_from_slice(&x.octets()),
                    IpAddr::V6(x) => d.copy_from_slice(&x.octets()),
                }
                len_data(&mut v, &d);
            }
            be32(&mut v, 0);
            v
        }
    }
}

/// `resnsend` result: `be32(rcode) be32(len) answer`, or `be32(-errno)`.
pub fn encode_resnsend_response(r: &Result<(i32, Vec<u8>), i32>) -> Vec<u8> {
    let mut v = Vec::new();
    match r {
        Err(e) => be32(&mut v, *e as u32),
        Ok((rcode, ans)) => {
            be32(&mut v, *rcode as u32);
            len_data(&mut v, ans);
        }
    }
    v
}

/// Split the next NUL-terminated command off `buf`: `(words, bytes consumed)`.
pub fn next_command(buf: &[u8]) -> Option<(Vec<String>, usize)> {
    let end = buf.iter().position(|b| *b == 0)?;
    let words = String::from_utf8_lossy(&buf[..end]).split_whitespace().map(str::to_string).collect();
    Some((words, end + 1))
}

/// Base64 (standard alphabet, padded), what `b64_ntop` produces.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn base64_encode(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

/// Maps `(netid as the client sent it, client uid)` to the DNS context of the network.
pub trait ContextProvider {
    fn context(&self, net_id: u32, uid: i32) -> Option<DnsContext>;
    /// The `app_netid` a client of this uid uses for `getdnsnetid` (netId 0 = "the uid's network").
    fn app_net_id(&self, net_id: u32, uid: i32) -> u32;
}

fn opt(s: &str) -> Option<&str> {
    if s.starts_with('^') { None } else { Some(s) }
}

/// Execute one command; returns the bytes to write back.
pub fn handle_command(words: &[String], uid: i32, resolver: &dyn Resolver, ctxs: &dyn ContextProvider) -> Vec<u8> {
    let Some(cmd) = words.first() else { return text_msg(COMMAND_SYNTAX_ERROR, "Command not recognized") };
    let param_err = |m: &str| text_msg(COMMAND_PARAMETER_ERROR, m);
    let ctx_for = |netid: u32| -> DnsContext {
        ctxs.context(netid & !NETID_USE_LOCAL_NAMESERVERS, uid).unwrap_or_default()
    };
    match cmd.as_str() {
        "getaddrinfo" => {
            if words.len() != 8 {
                return param_err(&format!("GetAddrInfoCmd::runCommand: invalid number of arguments: {}", words.len()));
            }
            let nums: Vec<Option<i64>> = words[3..7].iter().map(|w| w.parse().ok()).collect();
            let netid: Option<u32> = words[7].parse().ok();
            let (Some(Some(flags)), Some(Some(family)), Some(Some(socktype)), Some(Some(protocol)), Some(netid)) =
                (nums.first(), nums.get(1), nums.get(2), nums.get(3), netid)
            else {
                return param_err("GetAddrInfoCmd::runCommand: ");
            };
            let hints = if [*flags, *family, *socktype, *protocol].iter().all(|x| *x == -1) {
                Hints::NONE
            } else {
                Hints { flags: *flags as i32, family: *family as i32, socktype: *socktype as i32, protocol: *protocol as i32 }
            };
            let r = resolver.getaddrinfo(&ctx_for(netid), opt(&words[1]), opt(&words[2]), hints);
            encode_addrinfo_response(&r)
        }
        "gethostbyname" => {
            if words.len() != 4 {
                return param_err(&format!("GetHostByNameCmd::runCommand: invalid number of arguments: {}", words.len()));
            }
            let (Ok(netid), Ok(af)) = (words[1].parse::<u32>(), words[3].parse::<i32>()) else {
                return param_err("GetHostByNameCmd::runCommand: ");
            };
            let Some(name) = opt(&words[2]) else { return encode_hostent_response(&Err(EAI_NONAME)) };
            encode_hostent_response(&resolver.gethostbyname(&ctx_for(netid), name, af))
        }
        "gethostbyaddr" => {
            if words.len() != 5 {
                return param_err(&format!("GetHostByAddrCmd::runCommand: invalid number of arguments: {}", words.len()));
            }
            let (Ok(addr), Ok(_len), Ok(_af), Ok(netid)) = (words[1].parse::<IpAddr>(), words[2].parse::<i32>(), words[3].parse::<i32>(), words[4].parse::<u32>()) else {
                return param_err("GetHostByAddrCmd::runCommand: ");
            };
            encode_hostent_response(&resolver.gethostbyaddr(&ctx_for(netid), addr))
        }
        "resnsend" => {
            if words.len() != 4 {
                let mut v = Vec::new();
                be32(&mut v, (-libc::EINVAL) as u32);
                return v;
            }
            let (Ok(netid), Ok(_flags), Some(msg)) = (words[1].parse::<u32>(), words[2].parse::<u32>(), base64_decode(&words[3])) else {
                let mut v = Vec::new();
                be32(&mut v, (-libc::EINVAL) as u32);
                return v;
            };
            encode_resnsend_response(&resolver.res_nsend(&ctx_for(netid), &msg))
        }
        "getdnsnetid" => {
            let mut v = code(DNS_PROXY_QUERY_RESULT);
            if words.len() != 2 {
                be32(&mut v, (-libc::EINVAL) as u32);
                return v;
            }
            match words[1].parse::<u32>() {
                Err(_) => be32(&mut v, (-libc::EINVAL) as u32),
                Ok(n) => {
                    let local = n & NETID_USE_LOCAL_NAMESERVERS;
                    be32(&mut v, ctxs.app_net_id(n & !NETID_USE_LOCAL_NAMESERVERS, uid) | local);
                }
            }
            v
        }
        _ => text_msg(COMMAND_SYNTAX_ERROR, "Command not recognized"),
    }
}

/// Serve one connection: read NUL-terminated commands until EOF, answer each.
pub fn serve_connection<S: Read + Write>(stream: &mut S, uid: i32, resolver: &dyn Resolver, ctxs: &dyn ContextProvider) -> io::Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        while let Some((words, used)) = next_command(&buf) {
            buf.drain(..used);
            let reply = handle_command(&words, uid, resolver, ctxs);
            stream.write_all(&reply)?;
        }
        if buf.len() > MAX_COMMAND {
            return Ok(());
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Peer uid of a unix socket (`SO_PEERCRED`), or -1.
pub fn peer_uid(fd: i32) -> i32 {
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred`/`len` are valid for the call; fd is an open unix socket.
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    if r == 0 { cred.uid as i32 } else { -1 }
}

/// Accept connections on a unix listener and serve each on its own thread (the effects layer;
/// the protocol code above is pure). Returns when the listener fails.
pub fn serve_listener<R, C>(listener: std::os::unix::net::UnixListener, resolver: std::sync::Arc<R>, ctxs: std::sync::Arc<C>) -> io::Result<()>
where
    R: Resolver + Send + Sync + 'static,
    C: ContextProvider + Send + Sync + 'static,
{
    use std::os::fd::AsRawFd;
    for conn in listener.incoming() {
        let mut s = conn?;
        let uid = peer_uid(s.as_raw_fd());
        let (r, c) = (resolver.clone(), ctxs.clone());
        std::thread::spawn(move || {
            let _ = serve_connection(&mut s, uid, &*r, &*c);
        });
    }
    Ok(())
}
