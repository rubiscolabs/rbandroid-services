//! The catch-all service. Every roster service starts as one of these: it answers
//! every transaction with `UnsupportedOperationException` (what Java callers handle
//! best) and records what was asked, so a run of a real app against rbserver prints
//! exactly which calls still need implementing.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, Status};

/// Where unimplemented calls are reported (stderr by default, a file with `RB_TRACE_FILE`).
pub struct TraceLog {
    seen: Mutex<HashMap<(String, u32), u64>>,
    total: AtomicU64,
    sink: Mutex<Box<dyn Write + Send>>,
}

impl TraceLog {
    pub fn stderr() -> TraceLog {
        TraceLog::to(Box::new(std::io::stderr()))
    }
    pub fn to(w: Box<dyn Write + Send>) -> TraceLog {
        TraceLog { seen: Mutex::new(HashMap::new()), total: AtomicU64::new(0), sink: Mutex::new(w) }
    }

    fn record(&self, service: &str, descriptor: &str, code: u32, data: &Parcel, flags: u32) {
        self.total.fetch_add(1, Ordering::Relaxed);
        let first = {
            let mut m = self.seen.lock().unwrap();
            let c = m.entry((service.to_string(), code)).or_insert(0);
            *c += 1;
            *c == 1
        };
        if first {
            let hex: String = data.data().iter().take(48).map(|b| format!("{b:02x}")).collect();
            let _ = writeln!(
                self.sink.lock().unwrap(),
                "rbserver: UNIMPLEMENTED {service} ({descriptor}) code={code} oneway={} uid={} pid={} data[{}]={hex}",
                flags & FLAG_ONEWAY != 0,
                rbbinder::calling_uid(),
                rbbinder::calling_pid(),
                data.data_size(),
            );
        }
    }

    /// A free-form line in the same sink.
    pub fn line(&self, text: &str) {
        let _ = writeln!(self.sink.lock().unwrap(), "{text}");
    }

    /// (service, code) -> times called, for a summary.
    pub fn summary(&self) -> Vec<(String, u32, u64)> {
        let mut v: Vec<_> = self.seen.lock().unwrap().iter().map(|((s, c), n)| (s.clone(), *c, *n)).collect();
        v.sort();
        v
    }
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }
}

pub struct UnimplementedService {
    name: String,
    descriptor: String,
    log: std::sync::Arc<TraceLog>,
}

impl UnimplementedService {
    pub fn new(name: &str, descriptor: &str, log: std::sync::Arc<TraceLog>) -> Self {
        UnimplementedService { name: name.into(), descriptor: descriptor.into(), log }
    }
}

impl Remotable for UnimplementedService {
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        self.log.record(&self.name, &self.descriptor, code, data, flags);
        if flags & FLAG_ONEWAY != 0 {
            return OK;
        }
        Status::unsupported(format!("{}: transaction {code} is not implemented", self.name))
            .write_header(reply);
        OK
    }
}
