//! The recording format (JSON lines, see `docs/core/rbtap.md`) and the call view over it.
//!
//! A recording is a sequence of [`Event`]s, one JSON object per line, written by `rbtrace` (the
//! ptrace tracer) or by the tap. Events are *observations* of one side of a binder conversation;
//! [`pair_calls`] joins a request with its reply into a [`Call`].

use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::json::Json;

pub const FORMAT_VERSION: i64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// First line: tool, arch, clock.
    Header,
    /// A process was seen / exec'd / exited.
    Proc,
    /// `BC_TRANSACTION` issued by a traced thread (caller side).
    TxOut,
    /// `BR_TRANSACTION` received by a traced thread, or a request into a tap (callee side).
    TxIn,
    /// `BC_REPLY` issued by a traced thread, or a reply out of a tap (callee side).
    RepOut,
    /// `BR_REPLY` received (caller side).
    RepIn,
    /// `BR_DEAD_REPLY` / `BR_FAILED_REPLY` / `BR_FROZEN_REPLY` for a call of a traced thread.
    Fail,
    /// A `BC_TRANSACTION` seen at ioctl entry that the driver did not consume.
    Drop,
    /// death notification traffic (`BC_REQUEST_DEATH_NOTIFICATION`, `BR_DEAD_BINDER`, ...).
    Death,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Header => "header",
            Kind::Proc => "proc",
            Kind::TxOut => "tx_out",
            Kind::TxIn => "tx_in",
            Kind::RepOut => "rep_out",
            Kind::RepIn => "rep_in",
            Kind::Fail => "fail",
            Kind::Drop => "drop",
            Kind::Death => "death",
        }
    }
    pub fn from_name(s: &str) -> Option<Kind> {
        Some(match s {
            "header" => Kind::Header,
            "proc" => Kind::Proc,
            "tx_out" => Kind::TxOut,
            "tx_in" => Kind::TxIn,
            "rep_out" => Kind::RepOut,
            "rep_in" => Kind::RepIn,
            "fail" => Kind::Fail,
            "drop" => Kind::Drop,
            "death" => Kind::Death,
            _ => return None,
        })
    }
}

/// The payload of a transaction as it crossed the driver: the data bytes (with the flat
/// binder objects exactly as that side saw them), the offsets array, and for each fd object a
/// description of what it pointed to (`/proc/PID/fd/N` link target, when the tracer could read it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blob {
    pub data: Vec<u8>,
    pub offsets: Vec<usize>,
    pub fds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcInfo {
    /// "seen", "exec" or "exit".
    pub what: String,
    pub ppid: i32,
    pub comm: String,
    pub cmdline: String,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub kind: Kind,
    /// Nanoseconds, `CLOCK_MONOTONIC`.
    pub t: u64,
    /// `TxOut`/`TxIn`: this transaction's id (unique in the recording).
    pub id: u64,
    /// `RepOut`/`RepIn`/`Fail`/`Drop`: the id of the transaction answered (0 = unknown).
    pub re: u64,
    pub pid: i32,
    pub tid: i32,
    /// `TxIn`: the sender's pid and uid. `RepIn`: the replier's pid.
    pub from_pid: Option<i32>,
    pub from_uid: Option<u32>,
    /// `TxOut`: the target handle. `TxIn`: the node pointer (a tap: its serial). `Death`: handle.
    pub target: u64,
    pub cookie: u64,
    pub code: u32,
    pub flags: u32,
    /// `RepOut`/`RepIn` with `TF_STATUS_CODE`: the transport status instead of data.
    pub status: Option<i32>,
    pub blob: Blob,
    /// `TxIn`: the id of the `TxOut` that sent it, when both ends were traced.
    pub link: Option<u64>,
    /// A tap's name for the object called (`activity#IApplicationThread@pid1234`).
    pub name: Option<String>,
    /// `TxIn`: the SELinux security context string. `Death`: the sub-kind. `Fail`: which failure.
    pub text: Option<String>,
    pub proc_: Option<ProcInfo>,
    /// `Header`: free text fields (tool, arch, note...).
    pub header: Vec<(String, String)>,
}

impl Event {
    pub fn new(kind: Kind, t: u64) -> Event {
        Event {
            kind,
            t,
            id: 0,
            re: 0,
            pid: 0,
            tid: 0,
            from_pid: None,
            from_uid: None,
            target: 0,
            cookie: 0,
            code: 0,
            flags: 0,
            status: None,
            blob: Blob::default(),
            link: None,
            name: None,
            text: None,
            proc_: None,
            header: Vec::new(),
        }
    }

    pub fn oneway(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn to_json(&self) -> Json {
        let mut o: Vec<(String, Json)> = Vec::new();
        let mut put = |k: &str, v: Json| o.push((k.to_string(), v));
        put("ev", Json::Str(self.kind.name().into()));
        put("t", Json::Int(self.t as i64));
        match self.kind {
            Kind::Header => {
                put("v", Json::Int(FORMAT_VERSION));
                for (k, v) in &self.header {
                    put(k, Json::Str(v.clone()));
                }
            }
            Kind::Proc => {
                put("pid", Json::Int(self.pid as i64));
                if let Some(p) = &self.proc_ {
                    put("what", Json::Str(p.what.clone()));
                    put("ppid", Json::Int(p.ppid as i64));
                    put("comm", Json::Str(p.comm.clone()));
                    put("cmdline", Json::Str(p.cmdline.clone()));
                }
            }
            Kind::TxOut | Kind::TxIn => {
                put("id", Json::Int(self.id as i64));
                put("pid", Json::Int(self.pid as i64));
                put("tid", Json::Int(self.tid as i64));
                put(if self.kind == Kind::TxOut { "handle" } else { "node" }, Json::Int(self.target as i64));
                if self.kind == Kind::TxIn {
                    put("cookie", Json::Int(self.cookie as i64));
                    if let Some(p) = self.from_pid {
                        put("from_pid", Json::Int(p as i64));
                    }
                    if let Some(u) = self.from_uid {
                        put("from_uid", Json::Int(u as i64));
                    }
                    if let Some(l) = self.link {
                        put("link", Json::Int(l as i64));
                    }
                    if let Some(n) = &self.name {
                        put("name", Json::Str(n.clone()));
                    }
                    if let Some(s) = &self.text {
                        put("secctx", Json::Str(s.clone()));
                    }
                }
                put("code", Json::Int(self.code as i64));
                put("flags", Json::Int(self.flags as i64));
                put_blob(&mut o, &self.blob);
            }
            Kind::RepOut | Kind::RepIn => {
                put("re", Json::Int(self.re as i64));
                put("pid", Json::Int(self.pid as i64));
                put("tid", Json::Int(self.tid as i64));
                if let Some(p) = self.from_pid {
                    put("from_pid", Json::Int(p as i64));
                }
                put("flags", Json::Int(self.flags as i64));
                if let Some(s) = self.status {
                    put("status", Json::Int(s as i64));
                }
                put_blob(&mut o, &self.blob);
            }
            Kind::Fail | Kind::Drop => {
                put("re", Json::Int(self.re as i64));
                put("pid", Json::Int(self.pid as i64));
                put("tid", Json::Int(self.tid as i64));
                if let Some(s) = &self.text {
                    put("what", Json::Str(s.clone()));
                }
            }
            Kind::Death => {
                put("pid", Json::Int(self.pid as i64));
                put("tid", Json::Int(self.tid as i64));
                if let Some(s) = &self.text {
                    put("what", Json::Str(s.clone()));
                }
                put("handle", Json::Int(self.target as i64));
                put("cookie", Json::Int(self.cookie as i64));
            }
        }
        Json::Obj(o)
    }

    pub fn from_json(j: &Json) -> Result<Event, String> {
        let kind = j
            .get("ev")
            .and_then(Json::as_str)
            .and_then(Kind::from_name)
            .ok_or("missing or unknown \"ev\"")?;
        let int = |k: &str| j.get(k).and_then(Json::as_i64);
        let mut e = Event::new(kind, int("t").unwrap_or(0) as u64);
        e.id = int("id").unwrap_or(0) as u64;
        e.re = int("re").unwrap_or(0) as u64;
        e.pid = int("pid").unwrap_or(0) as i32;
        e.tid = int("tid").unwrap_or(0) as i32;
        e.from_pid = int("from_pid").map(|x| x as i32);
        e.from_uid = int("from_uid").map(|x| x as u32);
        e.target = int("handle").or(int("node")).unwrap_or(0) as u64;
        e.cookie = int("cookie").unwrap_or(0) as u64;
        e.code = int("code").unwrap_or(0) as u32;
        e.flags = int("flags").unwrap_or(0) as u32;
        e.status = int("status").map(|x| x as i32);
        e.link = int("link").map(|x| x as u64);
        e.name = j.get("name").and_then(Json::as_str).map(str::to_string);
        e.text = j
            .get("secctx")
            .or(j.get("what").filter(|_| kind != Kind::Proc))
            .and_then(Json::as_str)
            .map(str::to_string);
        if let Some(h) = j.get("data").and_then(Json::as_str) {
            e.blob.data = hex_decode(h).ok_or("bad hex in \"data\"")?;
        }
        if let Some(a) = j.get("offs").and_then(Json::as_arr) {
            e.blob.offsets = a.iter().filter_map(Json::as_i64).map(|x| x as usize).collect();
        }
        if let Some(a) = j.get("fds").and_then(Json::as_arr) {
            e.blob.fds = a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
        }
        if kind == Kind::Proc {
            e.proc_ = Some(ProcInfo {
                what: j.get("what").and_then(Json::as_str).unwrap_or("").to_string(),
                ppid: int("ppid").unwrap_or(0) as i32,
                comm: j.get("comm").and_then(Json::as_str).unwrap_or("").to_string(),
                cmdline: j.get("cmdline").and_then(Json::as_str).unwrap_or("").to_string(),
            });
        }
        if kind == Kind::Header {
            if let Json::Obj(v) = j {
                for (k, x) in v {
                    if !matches!(k.as_str(), "ev" | "t" | "v") {
                        if let Some(s) = x.as_str() {
                            e.header.push((k.clone(), s.to_string()));
                        }
                    }
                }
            }
        }
        Ok(e)
    }

    pub fn to_line(&self) -> String {
        self.to_json().to_line()
    }
}

fn put_blob(o: &mut Vec<(String, Json)>, b: &Blob) {
    o.push(("data".into(), Json::Str(hex_encode(&b.data))));
    o.push(("offs".into(), Json::Arr(b.offsets.iter().map(|x| Json::Int(*x as i64)).collect())));
    if !b.fds.is_empty() {
        o.push(("fds".into(), Json::Arr(b.fds.iter().map(|s| Json::Str(s.clone())).collect())));
    }
}

pub fn hex_encode(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let d = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    b.chunks(2).map(|p| Some(d(p[0])? << 4 | d(p[1])?)).collect()
}

/// The interface descriptor at the start of a request parcel (`policy, workSource, 'SYST',
/// String16`), if it has one.
pub fn interface_token(data: &[u8]) -> Option<String> {
    let i32at = |o: usize| data.get(o..o + 4).map(|b| i32::from_le_bytes(b.try_into().unwrap()));
    if i32at(8)? != 0x5359_5354 {
        return None;
    }
    let len = i32at(12)?;
    if !(0..=4096).contains(&len) {
        return None;
    }
    let raw = data.get(16..16 + len as usize * 2)?;
    let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(String::from_utf16_lossy(&units))
}

// ---- reading and writing files ---------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Recording {
    pub events: Vec<Event>,
}

impl Recording {
    pub fn load(path: impl AsRef<Path>) -> io::Result<Recording> {
        let f = std::fs::File::open(path)?;
        Recording::read(io::BufReader::new(f))
    }

    pub fn read(r: impl BufRead) -> io::Result<Recording> {
        let mut events = Vec::new();
        for (n, line) in r.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let j = Json::parse(&line)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("line {}: {e}", n + 1)))?;
            let e = Event::from_json(&j)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("line {}: {e}", n + 1)))?;
            events.push(e);
        }
        Ok(Recording { events })
    }

    pub fn write(&self, mut w: impl Write) -> io::Result<()> {
        for e in &self.events {
            writeln!(w, "{}", e.to_line())?;
        }
        Ok(())
    }

    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let f = std::fs::File::create(path)?;
        let mut w = io::BufWriter::new(f);
        self.write(&mut w)?;
        w.flush()
    }

    pub fn calls(&self, side: Side) -> Vec<Call> {
        pair_calls(&self.events, side)
    }
}

// ---- calls -------------------------------------------------------------------------------

/// Which observations to build calls from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The callee's view: `TxIn` + `RepOut` (what a service receives and answers; what a tap logs).
    Server,
    /// The caller's view: `TxOut` + `RepIn`.
    Client,
    /// Server calls, plus the client calls whose callee was not traced (no `TxIn` links to them).
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallReply {
    /// One-way call, or the reply was not observed.
    None,
    Data(Blob),
    /// The driver/receiver answered with a transport status (`TF_STATUS_CODE`).
    Status(i32),
    /// `dead_reply`, `failed_reply` or `frozen_reply`.
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Call {
    /// The id of the request event.
    pub id: u64,
    pub side: Side,
    pub t: u64,
    pub t_reply: Option<u64>,
    pub pid: i32,
    pub tid: i32,
    /// Server side: who called. Client side: who answered (if known, from the reply).
    pub peer_pid: Option<i32>,
    pub peer_uid: Option<u32>,
    /// Client: the handle called. Server: the node.
    pub target: u64,
    pub name: Option<String>,
    pub code: u32,
    pub flags: u32,
    pub request: Blob,
    pub reply: CallReply,
    /// For a server-side call: the client-side request it came from.
    pub link: Option<u64>,
}

impl Call {
    pub fn oneway(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn iface(&self) -> Option<String> {
        interface_token(&self.request.data)
    }
}

/// Joins requests with their replies (by `id`/`re`).
pub fn pair_calls(events: &[Event], side: Side) -> Vec<Call> {
    use std::collections::{HashMap, HashSet};
    let linked: HashSet<u64> = events.iter().filter(|e| e.kind == Kind::TxIn).filter_map(|e| e.link).collect();
    let mut replies: HashMap<u64, &Event> = HashMap::new();
    for e in events {
        if matches!(e.kind, Kind::RepOut | Kind::RepIn | Kind::Fail) && e.re != 0 {
            replies.entry(e.re).or_insert(e);
        }
    }
    let mut out = Vec::new();
    for e in events {
        let (s, want) = match e.kind {
            Kind::TxIn => (Side::Server, side == Side::Server || side == Side::Merged),
            Kind::TxOut => (
                Side::Client,
                side == Side::Client || (side == Side::Merged && !linked.contains(&e.id)),
            ),
            _ => continue,
        };
        if !want {
            continue;
        }
        let rep = replies.get(&e.id);
        let reply = match rep {
            _ if e.oneway() => CallReply::None,
            None => CallReply::None,
            Some(r) if r.kind == Kind::Fail => CallReply::Failed(r.text.clone().unwrap_or_default()),
            Some(r) => match r.status {
                Some(st) => CallReply::Status(st),
                None => CallReply::Data(r.blob.clone()),
            },
        };
        out.push(Call {
            id: e.id,
            side: s,
            t: e.t,
            t_reply: rep.map(|r| r.t),
            pid: e.pid,
            tid: e.tid,
            peer_pid: if s == Side::Server { e.from_pid } else { rep.and_then(|r| r.from_pid) },
            peer_uid: e.from_uid,
            target: e.target,
            name: e.name.clone(),
            code: e.code,
            flags: e.flags,
            request: e.blob.clone(),
            reply,
            link: e.link,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(d: &[u8]) -> Blob {
        Blob { data: d.to_vec(), offsets: vec![4], fds: vec!["/dev/null".into()] }
    }

    #[test]
    fn events_roundtrip_through_json_lines() {
        let mut tx = Event::new(Kind::TxIn, 5);
        tx.id = 3;
        tx.pid = 10;
        tx.tid = 11;
        tx.target = 0x7000_dead_beef;
        tx.cookie = 9;
        tx.from_pid = Some(20);
        tx.from_uid = Some(1000);
        tx.code = 2;
        tx.flags = 0x10;
        tx.blob = blob(&[1, 2, 3, 255]);
        tx.link = Some(1);
        tx.name = Some("activity".into());
        tx.text = Some("u:r:system_server:s0".into());
        let mut rep = Event::new(Kind::RepOut, 6);
        rep.re = 3;
        rep.status = Some(-32);
        rep.blob = blob(&[0xe0, 0xff, 0xff, 0xff]);
        let mut p = Event::new(Kind::Proc, 1);
        p.pid = 10;
        p.proc_ = Some(ProcInfo { what: "exec".into(), ppid: 1, comm: "system_server".into(), cmdline: "a b".into() });
        let mut h = Event::new(Kind::Header, 0);
        h.header = vec![("tool".into(), "rbtrace".into())];
        let rec = Recording { events: vec![h, p, tx, rep] };
        let mut buf = Vec::new();
        rec.write(&mut buf).unwrap();
        let back = Recording::read(&buf[..]).unwrap();
        assert_eq!(back.events.len(), 4);
        let t = &back.events[2];
        assert_eq!((t.id, t.pid, t.target, t.from_uid, t.link), (3, 10, 0x7000_dead_beef, Some(1000), Some(1)));
        assert_eq!(t.blob, rec.events[2].blob);
        assert_eq!(t.text.as_deref(), Some("u:r:system_server:s0"));
        assert_eq!(back.events[3].status, Some(-32));
        assert_eq!(back.events[1].proc_.as_ref().unwrap().comm, "system_server");
        assert_eq!(back.events[0].header, vec![("tool".to_string(), "rbtrace".to_string())]);
    }

    #[test]
    fn hex_and_interface_token() {
        assert_eq!(hex_decode(&hex_encode(&[0, 1, 0xab, 0xff])).unwrap(), vec![0, 1, 0xab, 0xff]);
        assert!(hex_decode("abc").is_none());
        let mut d = Vec::new();
        d.extend_from_slice(&i32::MIN.to_le_bytes());
        d.extend_from_slice(&(-1i32).to_le_bytes());
        d.extend_from_slice(&0x5359_5354i32.to_le_bytes());
        d.extend_from_slice(&2i32.to_le_bytes());
        d.extend_from_slice(&[b'a', 0, b'b', 0, 0, 0, 0, 0]);
        assert_eq!(interface_token(&d).as_deref(), Some("ab"));
        assert_eq!(interface_token(&d[..12]), None);
        assert_eq!(interface_token(&[0; 20]), None);
    }

    #[test]
    fn calls_pair_requests_and_replies_per_side() {
        let mut out = Event::new(Kind::TxOut, 1);
        out.id = 1;
        out.target = 5;
        out.code = 7;
        let mut inn = Event::new(Kind::TxIn, 2);
        inn.id = 2;
        inn.link = Some(1);
        inn.from_pid = Some(100);
        inn.code = 7;
        let mut ro = Event::new(Kind::RepOut, 3);
        ro.re = 2;
        ro.blob.data = vec![0; 4];
        let mut ri = Event::new(Kind::RepIn, 4);
        ri.re = 1;
        ri.blob.data = vec![0; 4];
        let mut ow = Event::new(Kind::TxOut, 5);
        ow.id = 3;
        ow.flags = 1;
        let mut fail = Event::new(Kind::TxOut, 6);
        fail.id = 4;
        let mut f = Event::new(Kind::Fail, 7);
        f.re = 4;
        f.text = Some("dead_reply".into());
        let ev = vec![out, inn, ro, ri, ow, fail, f];
        let s = pair_calls(&ev, Side::Server);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].peer_pid, Some(100));
        assert!(matches!(s[0].reply, CallReply::Data(_)));
        let c = pair_calls(&ev, Side::Client);
        assert_eq!(c.len(), 3);
        assert!(matches!(c[0].reply, CallReply::Data(_)));
        assert_eq!(c[1].reply, CallReply::None, "oneway");
        assert_eq!(c[2].reply, CallReply::Failed("dead_reply".into()));
        // merged: id 1 is the caller side of the linked server call, so it is not repeated
        let m = pair_calls(&ev, Side::Merged);
        assert_eq!(m.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2, 3, 4]);
    }
}
