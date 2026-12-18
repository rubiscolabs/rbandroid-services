//! A generic binder face for the "small" services: a table of every method of an AIDL interface (transaction code,
//! name, return type, oneway) plus what to answer: a canned [`Reply`], a hand-written handler, or (for the methods
//! whose core exists but whose parcelables are not modelled here) the neutral value of the return type.
//!
//! The tables of `rbmisc::binder` (24 interfaces, 826 methods) feed [`TableFace::from_rbmisc`]; the networking
//! services (`rbnet` has cores, no tables) are described by hand in [`crate::netface`].
//!
//! Every call that gets only a neutral answer is logged once (service, method): that log is the to-do list of the
//! services that still need a real implementation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, Status};
use rbmisc::binder::{Answer, Reply, ServiceTable, ThrowKind};

use crate::stub::TraceLog;

/// A hand-written method: `data` is positioned after the interface token; write the result into `reply` (the caller
/// has already written the "no exception" header) or return the exception.
pub type Handler = Box<dyn Fn(&mut Parcel, &mut Parcel) -> std::result::Result<(), Status> + Send + Sync>;

pub struct MethodDesc {
    pub code: u32,
    pub name: String,
    pub ret: String,
    pub oneway: bool,
    pub reply: Option<Reply>,
}

pub struct TableFace {
    pub service: String,
    pub descriptor: String,
    methods: HashMap<u32, MethodDesc>,
    handlers: HashMap<String, Handler>,
    seen: Mutex<std::collections::HashSet<u32>>,
    log: Arc<TraceLog>,
    /// `Some(int answers)`: a hand-written handler that fails with a transport error (arguments it could not read) is answered with the
    /// neutral value of the method's return type (or the listed int) instead of killing the client; logged once per method
    fail_safe: Option<HashMap<String, i32>>,
}

impl TableFace {
    pub fn new(service: &str, descriptor: &str, log: Arc<TraceLog>) -> TableFace {
        TableFace { service: service.into(), descriptor: descriptor.into(), methods: HashMap::new(), handlers: HashMap::new(), seen: Mutex::new(Default::default()), log, fail_safe: None }
    }

    pub fn from_rbmisc(t: &'static ServiceTable, log: Arc<TraceLog>) -> TableFace {
        let mut f = TableFace::new(t.service_name, t.descriptor, log);
        for m in t.methods {
            f.methods.insert(
                m.code,
                MethodDesc {
                    code: m.code,
                    name: m.name.into(),
                    ret: m.ret.into(),
                    oneway: m.oneway,
                    reply: match m.answer {
                        Answer::Stub(r) => Some(r),
                        Answer::Core(_) => None,
                    },
                },
            );
        }
        f
    }

    pub fn method(mut self, code: u32, name: &str, ret: &str, oneway: bool, reply: Option<Reply>) -> Self {
        self.methods.insert(code, MethodDesc { code, name: name.into(), ret: ret.into(), oneway, reply });
        self
    }

    /// Answer method `name` with `h` (wins over the table).
    pub fn handle(mut self, name: &str, h: Handler) -> Self {
        self.handlers.insert(name.into(), h);
        self
    }

    /// Fail safe handlers (see the field): `ints` are method name -> the int answered for it (the rest get the neutral value of their type).
    pub fn fail_safe(mut self, ints: &[(&str, i32)]) -> Self {
        self.fail_safe = Some(ints.iter().map(|(n, v)| (n.to_string(), *v)).collect());
        self
    }

    pub fn into_binder(self) -> rbbinder::SpIBinder {
        rbbinder::SpIBinder::new_local(self)
    }
}

fn is_binder(ret: &str) -> bool {
    let r = ret.trim();
    r == "IBinder" || (r.starts_with('I') && r.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()) && !r.contains('<'))
}

/// The value Java would read for "nothing" of AIDL return type `ret`.
fn write_neutral(ret: &str, reply: &mut Parcel) {
    let r = ret.trim();
    match r {
        "void" => {}
        "boolean" => reply.write_bool(false),
        "int" | "byte" | "short" | "char" => reply.write_i32(0),
        "long" => reply.write_i64(0),
        "float" => reply.write_f32(0.0),
        "double" => reply.write_f64(0.0),
        "String" | "CharSequence" => reply.write_string16(None),
        "Bundle" | "PersistableBundle" => {
            reply.write_i32(1);
            reply.write_i32(0);
        }
        _ if r.ends_with("[]") => reply.write_i32(-1),
        _ if r.contains("ParceledListSlice") => {
            reply.write_i32(1);
            reply.write_i32(0);
        }
        _ if r.starts_with("List<") || r.starts_with("Map<") => reply.write_i32(0),
        _ if is_binder(r) => reply.write_strong_binder(None),
        _ => reply.write_i32(0), // a null parcelable: writeTypedObject(null)
    }
}

fn write_reply(ret: &str, r: Reply, reply: &mut Parcel) {
    match r {
        Reply::Void | Reply::ResultCode(_) => {}
        Reply::Bool(b) => reply.write_bool(b),
        Reply::Int(i) => reply.write_i32(i),
        Reply::Long(l) => reply.write_i64(l),
        Reply::Float(f) => reply.write_f32(f),
        Reply::Null => write_neutral(ret, reply),
        Reply::EmptyList => {
            if ret.contains("ParceledListSlice") {
                reply.write_i32(1);
            }
            reply.write_i32(0);
        }
        Reply::EmptyArray => reply.write_i32(0),
        Reply::EmptyBundle => {
            reply.write_i32(1);
            reply.write_i32(0);
        }
        Reply::SingleUserHandleList => {
            reply.write_i32(1);
            reply.write_i32(1);
            reply.write_i32(0);
        }
        Reply::Throw(_) => {}
    }
}

fn throw(k: ThrowKind, what: &str) -> Status {
    match k {
        ThrowKind::Security => Status::security(what.to_string()),
        ThrowKind::IllegalArgument => Status::illegal_argument(what.to_string()),
        ThrowKind::IllegalState => Status::illegal_state(what.to_string()),
        ThrowKind::UnsupportedOperation => Status::unsupported(what.to_string()),
        ThrowKind::ServiceSpecific(c) => Status::service_specific(c, what.to_string()),
    }
}

impl Remotable for TableFace {
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        let Some(m) = self.methods.get(&code) else {
            self.note(code, "?", "no such method", data);
            if !oneway {
                Status::unsupported(format!("{}: transaction {code} is not implemented", self.service)).write_header(reply);
            }
            return OK;
        };
        if !data.enforce_interface(&self.descriptor) {
            if !oneway {
                return rbaidl::rt::wrong_interface(reply, false);
            }
            return OK;
        }
        if let Some(h) = self.handlers.get(&m.name) {
            return match h(data, reply) {
                Ok(()) => {
                    // a hand-written handler that stops early reads a different signature than the client wrote
                    if data.data_avail() != 0 {
                        self.note(code, &m.name, &format!("handler left {} argument bytes unread (AIDL signature mismatch?)", data.data_avail()), data);
                    }
                    OK
                }
                Err(e) => {
                    if let Status::Transport(t) = &e {
                        self.note(code, &m.name, &format!("handler failed: transport error {t} (bad arguments? check the AIDL signature)"), data);
                        if let Some(ints) = &self.fail_safe {
                            if !oneway {
                                *reply = Parcel::new();
                                reply.write_no_exception();
                                match ints.get(&m.name) {
                                    Some(v) => reply.write_i32(*v),
                                    None => write_neutral(&m.ret, reply),
                                }
                            }
                            return OK;
                        }
                    }
                    e.into_reply(reply, oneway)
                }
            };
        }
        if let Some(Reply::ResultCode(c)) = m.reply {
            // `IResultReceiver.send(c, null)` on the call's receiver: by AIDL convention the last binder argument
            let receiver = data.binder_object_offsets().last().copied().and_then(|off| {
                data.set_data_position(off).ok()?;
                data.read_strong_binder().ok().flatten()
            });
            match receiver {
                Some(r) => {
                    let mut d = Parcel::new();
                    d.write_interface_token("com.android.internal.os.IResultReceiver");
                    d.write_i32(c);
                    d.write_i32(0); // Bundle: null
                    let _ = r.transact(1, &d, FLAG_ONEWAY);
                    self.note(code, &m.name, "table: IResultReceiver.send answered", data);
                }
                None => self.note(code, &m.name, "table: ResultCode but no receiver binder in the call", data),
            }
            if !oneway {
                reply.write_no_exception();
            }
            return OK;
        }
        if oneway {
            self.note(code, &m.name, "oneway, accepted", data);
            return OK;
        }
        match m.reply {
            Some(Reply::Throw(k)) => {
                self.note(code, &m.name, "table: throws", data);
                throw(k, &format!("{}.{}", self.service, m.name)).write_header(reply);
            }
            Some(r) => {
                reply.write_no_exception();
                write_reply(&m.ret, r, reply);
            }
            None => {
                self.note(code, &m.name, "NEUTRAL (core not wired)", data);
                reply.write_no_exception();
                write_neutral(&m.ret, reply);
            }
        }
        OK
    }
}

impl TableFace {
    fn note(&self, code: u32, name: &str, how: &str, data: &Parcel) {
        if self.seen.lock().unwrap().insert(code) {
            let hex: String = data.data().iter().take(32).map(|b| format!("{b:02x}")).collect();
            self.log.line(&format!(
                "rbserver: FACE {} ({}) {name} code={code}: {how} uid={} pid={} data[{}]={hex}",
                self.service,
                self.descriptor,
                rbbinder::calling_uid(),
                rbbinder::calling_pid(),
                data.data_size()
            ));
        }
    }
}
