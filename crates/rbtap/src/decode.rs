//! Reading recordings as a human: interface tokens, method names, objects, service names.
//!
//! Method names come from a [`MethodTable`] (descriptor + transaction code -> name). Fill it
//! from a text file (`descriptor code name` per line; what `rbaidl` can print) or by scanning
//! `.aidl` sources ([`scan_aidl`]): the transaction code of a method is `FIRST_CALL_TRANSACTION`
//! (1) plus its position among the interface's methods, unless an explicit `= N` id is given.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use rbbinder::parcel_edit::ObjectKind;

use crate::rec::{interface_token, Blob, Event, Kind, Recording};

#[derive(Default, Clone, Debug)]
pub struct MethodTable {
    by_iface: HashMap<String, HashMap<u32, String>>,
}

impl MethodTable {
    pub fn new() -> MethodTable {
        MethodTable::default()
    }

    pub fn add(&mut self, descriptor: &str, code: u32, name: &str) {
        self.by_iface.entry(descriptor.to_string()).or_default().insert(code, name.to_string());
    }

    pub fn lookup(&self, descriptor: &str, code: u32) -> Option<&str> {
        self.by_iface.get(descriptor)?.get(&code).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.by_iface.values().map(|m| m.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `descriptor code name` per line; `#` starts a comment.
    pub fn load_text(&mut self, text: &str) {
        for l in text.lines() {
            let l = l.split('#').next().unwrap_or("").trim();
            let f: Vec<&str> = l.split_whitespace().collect();
            if let [d, c, n] = f[..] {
                if let Ok(c) = c.parse::<u32>() {
                    self.add(d, c, n);
                }
            }
        }
    }

    /// Adds every interface found in the `.aidl` files under `dir` (recursively).
    pub fn load_aidl_dir(&mut self, dir: &Path) -> std::io::Result<usize> {
        let mut n = 0;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d)?.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "aidl") {
                    if let Ok(src) = std::fs::read_to_string(&p) {
                        if let Some((desc, methods)) = scan_aidl(&src) {
                            for (c, m) in methods {
                                self.add(&desc, c, &m);
                                n += 1;
                            }
                        }
                    }
                }
            }
        }
        Ok(n)
    }
}

fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Drops leading annotations (`@nullable`, `@Foo(a="(")`) from a declaration.
fn strip_annotations(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if !s.starts_with('@') {
            return s;
        }
        let rest = &s[1..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).unwrap_or(rest.len());
        s = rest[end..].trim_start();
        if s.starts_with('(') {
            let mut depth = 0;
            let mut in_str = false;
            for (i, c) in s.char_indices() {
                match c {
                    '"' => in_str = !in_str,
                    '(' if !in_str => depth += 1,
                    ')' if !in_str => {
                        depth -= 1;
                        if depth == 0 {
                            s = &s[i + 1..];
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Scans one AIDL file for its (first) interface: `(descriptor, [(code, method)])`.
pub fn scan_aidl(src: &str) -> Option<(String, Vec<(u32, String)>)> {
    let s = strip_comments(src);
    let package = s
        .split(';')
        .find_map(|st| st.trim().strip_prefix("package ").map(|p| p.trim().to_string()))
        .unwrap_or_default();
    // the interface keyword as a whole word
    let mut pos = None;
    for (i, _) in s.match_indices("interface") {
        let before = s[..i].chars().last();
        let after = s[i + 9..].chars().next();
        if before.is_none_or(|c| !(c.is_alphanumeric() || c == '_')) && after.is_some_and(|c| c.is_whitespace()) {
            pos = Some(i);
            break;
        }
    }
    let i = pos?;
    let rest = &s[i + 9..];
    let open = rest.find('{')?;
    let name = rest[..open].split_whitespace().next()?.to_string();
    let body = &rest[open + 1..];
    let mut depth = 0i32;
    let mut stmts = Vec::new();
    let mut cur = String::new();
    for c in body.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => break,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    cur.clear(); // a nested declaration's header and body
                }
            }
            ';' if depth == 0 => {
                stmts.push(std::mem::take(&mut cur));
            }
            c if depth == 0 => cur.push(c),
            _ => {}
        }
    }
    let mut methods = Vec::new();
    let mut next = 1u32;
    for st in stmts {
        let st = strip_annotations(st.trim());
        if st.starts_with("const ") || st.starts_with("parcelable ") || st.starts_with("enum ") || st.starts_with("union ") {
            continue;
        }
        let Some(lp) = st.find('(') else { continue };
        let mname = st[..lp].split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).next_back();
        let Some(mname) = mname else { continue };
        let code = st
            .rfind(')')
            .and_then(|rp| st[rp + 1..].trim().strip_prefix('='))
            .and_then(|n| n.trim().parse::<u32>().ok())
            .unwrap_or(next);
        next = code + 1;
        methods.push((code, mname.to_string()));
    }
    let desc = if package.is_empty() { name } else { format!("{package}.{name}") };
    Some((desc, methods))
}

/// `_PNG`-style codes every binder answers.
pub fn special_code_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x5f50_4e47 => "PING_TRANSACTION",
        0x5f44_4d50 => "DUMP_TRANSACTION",
        0x5f43_4d44 => "SHELL_COMMAND_TRANSACTION",
        0x5f4e_5446 => "INTERFACE_TRANSACTION",
        0x5f53_5052 => "SYSPROPS_TRANSACTION",
        0x5f45_5854 => "EXTENSION_TRANSACTION",
        0x5f50_4944 => "DEBUG_PID_TRANSACTION",
        _ => return None,
    })
}

/// One flat object found in a blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjDesc {
    pub offset: usize,
    pub kind: ObjectKind,
    /// handle / node pointer / fd number.
    pub value: u64,
}

pub fn describe_objects(b: &Blob) -> Vec<ObjDesc> {
    b.offsets
        .iter()
        .filter_map(|&off| {
            let w = b.data.get(off..off + 24)?;
            let t = u32::from_le_bytes(w[0..4].try_into().unwrap());
            let v = u64::from_le_bytes(w[8..16].try_into().unwrap());
            let kind = ObjectKind::from_raw(t);
            let value = if kind == ObjectKind::Fd || kind == ObjectKind::Handle || kind == ObjectKind::WeakHandle {
                v & 0xffff_ffff
            } else {
                v
            };
            Some(ObjDesc { offset: off, kind, value })
        })
        .collect()
}

/// Learns names while walking a recording in order.
#[derive(Default)]
pub struct Names {
    pub comm: HashMap<i32, String>,
    /// `(pid, handle)` -> service name, from `IServiceManager.getService`/`checkService` replies.
    pub handles: HashMap<(i32, u32), String>,
    pending: HashMap<u64, String>,
}

const SM: &str = "android.os.IServiceManager";

fn read_str16_at(data: &[u8], off: usize) -> Option<String> {
    let len = i32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?);
    if !(0..=4096).contains(&len) {
        return None;
    }
    let raw = data.get(off + 4..off + 4 + len as usize * 2)?;
    let u: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(String::from_utf16_lossy(&u))
}

impl Names {
    pub fn observe(&mut self, e: &Event) {
        match e.kind {
            Kind::Proc => {
                if let Some(p) = &e.proc_ {
                    if p.what != "exit" && !p.comm.is_empty() {
                        self.comm.insert(e.pid, p.comm.clone());
                    }
                }
            }
            Kind::TxOut if (1..=4).contains(&e.code) && interface_token(&e.blob.data).as_deref() == Some(SM) => {
                // header: 3 words + String16 descriptor, then the name
                let len = i32::from_le_bytes(e.blob.data[12..16].try_into().unwrap()).max(0) as usize;
                let off = 16 + (len * 2 + 2).div_ceil(4) * 4;
                if let Some(name) = read_str16_at(&e.blob.data, off) {
                    self.pending.insert(e.id, name);
                }
            }
            Kind::RepIn => {
                if let Some(name) = self.pending.remove(&e.re) {
                    if let Some(o) = describe_objects(&e.blob).iter().find(|o| o.kind == ObjectKind::Handle) {
                        self.handles.insert((e.pid, o.value as u32), name);
                    }
                }
            }
            _ => {}
        }
    }

    fn proc_label(&self, pid: i32) -> String {
        match self.comm.get(&pid) {
            Some(c) => format!("{pid}:{c}"),
            None => pid.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DumpOptions {
    /// Print at most this many data bytes as hex (0 = none, usize::MAX = all).
    pub hex_bytes: usize,
}

impl Default for DumpOptions {
    fn default() -> Self {
        DumpOptions { hex_bytes: 64 }
    }
}

fn hex_trunc(d: &[u8], max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let n = d.len().min(max);
    let mut s = String::new();
    for (i, c) in d[..n].chunks(4).enumerate() {
        if i > 0 {
            s.push(' ');
        }
        for b in c {
            let _ = write!(s, "{b:02x}");
        }
    }
    if n < d.len() {
        let _ = write!(s, " ...(+{}B)", d.len() - n);
    }
    s
}

fn objs_text(b: &Blob) -> String {
    if b.offsets.is_empty() {
        return String::new();
    }
    let mut fd_i = 0;
    let parts: Vec<String> = describe_objects(b)
        .iter()
        .map(|o| match o.kind {
            ObjectKind::Fd => {
                let l = b.fds.get(fd_i).cloned().unwrap_or_default();
                fd_i += 1;
                format!("@{} fd {} {}", o.offset, o.value, l)
            }
            ObjectKind::Handle | ObjectKind::WeakHandle => format!("@{} handle {}", o.offset, o.value),
            ObjectKind::Binder | ObjectKind::WeakBinder => format!("@{} node {:#x}", o.offset, o.value),
            k => format!("@{} {}", o.offset, k.name()),
        })
        .collect();
    format!(" objs[{}]", parts.join(", "))
}

fn method_label(table: &MethodTable, e: &Event) -> String {
    let iface = interface_token(&e.blob.data);
    let m = special_code_name(e.code)
        .map(str::to_string)
        .or_else(|| iface.as_deref().and_then(|d| table.lookup(d, e.code)).map(str::to_string));
    match (iface, m) {
        (Some(i), Some(m)) => format!("{i}.{m}"),
        (Some(i), None) => format!("{i} code {}", e.code),
        (None, Some(m)) => m,
        (None, None) => format!("code {}", e.code),
    }
}

/// One line per event.
pub fn format_recording(rec: &Recording, table: &MethodTable, opts: &DumpOptions) -> String {
    let mut names = Names::default();
    let mut out = String::new();
    let t0 = rec.events.iter().find(|e| e.kind != Kind::Header).map(|e| e.t).unwrap_or(0);
    // method of each open request, to label replies
    let mut labels: HashMap<u64, String> = HashMap::new();
    for e in &rec.events {
        names.observe(e);
        let ts = format!("{:>10.6}", (e.t.saturating_sub(t0)) as f64 / 1e9);
        let who = |n: &Names| format!("[{}/{}]", n.proc_label(e.pid), e.tid);
        match e.kind {
            Kind::Header => {
                let _ = writeln!(out, "# {}", e.header.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" "));
            }
            Kind::Proc => {
                let p = e.proc_.clone().unwrap_or_default();
                let _ = writeln!(out, "{ts} proc {} {} ppid={} {:?}", p.what, e.pid, p.ppid, if p.cmdline.is_empty() { p.comm } else { p.cmdline });
            }
            Kind::TxOut => {
                let lbl = method_label(table, e);
                labels.insert(e.id, lbl.clone());
                let svc = names.handles.get(&(e.pid, e.target as u32)).map(|s| format!(" ({s})")).unwrap_or_default();
                let _ = writeln!(out, "{ts} {} TX_OUT #{} -> handle {}{svc} {lbl}{} flags={:#x} {}B{} {}", who(&names), e.id, e.target, if e.oneway() { " ONEWAY" } else { "" }, e.flags, e.blob.data.len(), objs_text(&e.blob), hex_trunc(&e.blob.data, opts.hex_bytes));
            }
            Kind::TxIn => {
                let lbl = method_label(table, e);
                labels.insert(e.id, lbl.clone());
                let from = match (e.from_pid, e.from_uid) {
                    (Some(p), Some(u)) => format!(" <- {} uid {u}", names.proc_label(p)),
                    _ => String::new(),
                };
                let name = e.name.as_ref().map(|n| format!(" [{n}]")).unwrap_or_default();
                let link = e.link.map(|l| format!(" (from #{l})")).unwrap_or_default();
                let _ = writeln!(out, "{ts} {} TX_IN  #{}{from}{link}{name} {lbl}{} flags={:#x} {}B{} {}", who(&names), e.id, if e.oneway() { " ONEWAY" } else { "" }, e.flags, e.blob.data.len(), objs_text(&e.blob), hex_trunc(&e.blob.data, opts.hex_bytes));
            }
            Kind::RepOut | Kind::RepIn => {
                let lbl = labels.get(&e.re).cloned().unwrap_or_else(|| "?".into());
                let dir = if e.kind == Kind::RepOut { "REP_OUT" } else { "REP_IN " };
                let body = match e.status {
                    Some(s) => format!("status {s} ({})", rbbinder::status::status_name(s)),
                    None => format!("{}B{} {}", e.blob.data.len(), objs_text(&e.blob), hex_trunc(&e.blob.data, opts.hex_bytes)),
                };
                let _ = writeln!(out, "{ts} {} {dir} re #{} {lbl}: {body}", who(&names), e.re);
            }
            Kind::Fail => {
                let lbl = labels.get(&e.re).cloned().unwrap_or_else(|| "?".into());
                let _ = writeln!(out, "{ts} {} FAIL {} re #{} {lbl}", who(&names), e.text.clone().unwrap_or_default(), e.re);
            }
            Kind::Drop => {
                let _ = writeln!(out, "{ts} {} DROP re #{}", who(&names), e.re);
            }
            Kind::Death => {
                let _ = writeln!(out, "{ts} {} DEATH {} handle {} cookie {:#x}", who(&names), e.text.clone().unwrap_or_default(), e.target, e.cookie);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const AIDL: &str = r#"
/** doc */
package android.app;
import android.os.Bundle;

@VintfStability
interface IFoo {
    const int X = 3; // not a method
    void a(in String s, @nullable Bundle b);
    /* comment ( with paren */
    @nullable List<String> b();
    oneway void c(int x) = 10;
    @JavaPassthrough(annotation="@Foo(\"x\")") int d();
    parcelable Inner { int q; }
    void e();
}
"#;

    #[test]
    fn aidl_scanner_numbers_methods() {
        let (d, m) = scan_aidl(AIDL).unwrap();
        assert_eq!(d, "android.app.IFoo");
        assert_eq!(
            m,
            vec![(1, "a".into()), (2, "b".into()), (10, "c".into()), (11, "d".into()), (12, "e".into())]
        );
    }

    #[test]
    fn table_text_and_lookup() {
        let mut t = MethodTable::new();
        t.load_text("# c\nandroid.app.IFoo 3 bar\nbad line\n");
        assert_eq!(t.lookup("android.app.IFoo", 3), Some("bar"));
        assert_eq!(t.lookup("android.app.IFoo", 4), None);
        assert_eq!(special_code_name(0x5f50_4e47), Some("PING_TRANSACTION"));
    }

    #[test]
    fn dump_names_services_and_methods() {
        // getService("activity") from pid 7 returns handle 5; later a call to handle 5
        let mut req = Event::new(Kind::TxOut, 1_000);
        req.id = 1;
        req.pid = 7;
        req.tid = 7;
        req.target = 0;
        req.code = 1;
        let mut d = Vec::new();
        d.extend_from_slice(&i32::MIN.to_le_bytes());
        d.extend_from_slice(&(-1i32).to_le_bytes());
        d.extend_from_slice(&0x5359_5354i32.to_le_bytes());
        let desc: Vec<u16> = SM.encode_utf16().collect();
        d.extend_from_slice(&(desc.len() as i32).to_le_bytes());
        for u in &desc {
            d.extend_from_slice(&u.to_le_bytes());
        }
        d.extend_from_slice(&[0, 0]);
        while d.len() % 4 != 0 {
            d.push(0);
        }
        let name: Vec<u16> = "activity".encode_utf16().collect();
        d.extend_from_slice(&(name.len() as i32).to_le_bytes());
        for u in &name {
            d.extend_from_slice(&u.to_le_bytes());
        }
        d.extend_from_slice(&[0, 0]);
        while d.len() % 4 != 0 {
            d.push(0);
        }
        req.blob.data = d;
        let mut rep = Event::new(Kind::RepIn, 2_000);
        rep.re = 1;
        rep.pid = 7;
        let mut obj = vec![0u8; 32];
        obj[0..4].copy_from_slice(&0x7368_2a85u32.to_le_bytes());
        obj[8..12].copy_from_slice(&5u32.to_le_bytes());
        rep.blob.data = [0u8, 0, 0, 0].into_iter().chain(obj).collect();
        rep.blob.offsets = vec![4];
        let mut call = req.clone();
        call.id = 2;
        call.t = 3_000;
        call.target = 5;
        call.code = 2;
        let mut table = MethodTable::new();
        table.add(SM, 1, "getService");
        let rec = Recording { events: vec![req, rep, call] };
        let txt = format_recording(&rec, &table, &DumpOptions::default());
        assert!(txt.contains("android.os.IServiceManager.getService"), "{txt}");
        assert!(txt.contains("-> handle 5 (activity)"), "{txt}");
        assert!(txt.contains("objs[@4 handle 5]"), "{txt}");
    }
}
