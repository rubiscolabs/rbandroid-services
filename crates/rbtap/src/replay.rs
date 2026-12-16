//! Replaying recorded conversations against a service under test.
//!
//! A [`Replayer`] takes server-side [`Call`]s (what a service received and answered, from a
//! recording or a tap log), rebuilds each request parcel from the recorded bytes with every binder
//! object replaced by a fake binder and every fd by `/dev/null`, calls the service's
//! [`Remotable::on_transact`] directly, and compares the reply with the recorded one after a
//! normalisation (default: the 16 value bytes of each flat object are masked, since node pointers
//! and handles are different in every process; add your own with [`Replayer::normalize`] for
//! timestamps, pids, tokens...).
//!
//! The fake binders log the calls the service makes on them (callbacks), and answer with a
//! configurable handler (default: an empty success reply).
//!
//! The caller's pid/uid (`Binder.getCallingUid()`) comes from `rbbinder`'s thread-local, which only
//! the driver loop sets; to replay with the recorded identity, give the replayer a scope function
//! ([`Replayer::caller_scope`]) that sets it (rbbinder needs a public setter for that; until then
//! services under replay see the test process's own identity).

use std::fs::File;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use rbbinder::parcel_edit::{ObjectKind, Substitute};
use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder};

use crate::rec::{Blob, Call, CallReply};

/// A call a service made on a fake binder (a callback it was given).
#[derive(Clone, Debug)]
pub struct FakeCall {
    /// Which binder object of the request (index among the listed binder objects).
    pub fake: usize,
    pub code: u32,
    pub flags: u32,
    pub data: Vec<u8>,
    pub reply: Vec<u8>,
}

pub type FakeHandler = dyn Fn(usize, u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync;
pub type Normalizer = dyn Fn(&Call, &mut Vec<u8>) + Send + Sync;
pub type CallerScope = dyn Fn(i32, u32, &mut dyn FnMut()) + Send + Sync;

struct FakeBinder {
    index: usize,
    log: Arc<Mutex<Vec<FakeCall>>>,
    handler: Option<Arc<FakeHandler>>,
}

impl Remotable for FakeBinder {
    fn descriptor(&self) -> String {
        "rbtap.FakeBinder".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let st = match &self.handler {
            Some(h) => h(self.index, code, data, reply, flags),
            None => {
                reply.write_no_exception();
                OK
            }
        };
        self.log.lock().unwrap().push(FakeCall {
            fake: self.index,
            code,
            flags,
            data: data.data().to_vec(),
            reply: reply.data().to_vec(),
        });
        st
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Same reply bytes (after normalisation) and same number of objects.
    Match,
    /// The reply differs: first differing byte index, both normalised replies.
    Mismatch { first_diff: usize, ours: Vec<u8>, recorded: Vec<u8> },
    /// Same bytes but a different object count.
    ObjectCount { ours: usize, recorded: usize },
    /// The recorded answer was a transport status and ours is another (or a data reply).
    StatusMismatch { ours: Option<StatusT>, recorded: StatusT },
    /// The recording has data and we answered with a status (or the reverse).
    ShapeMismatch { ours_status: Option<StatusT> },
    /// One-way call, or no recorded reply: it ran, nothing to compare.
    NoReply,
    /// Not replayable (built-in transactions answered by libbinder itself, failed calls...).
    Skipped(String),
}

#[derive(Debug)]
pub struct Outcome {
    pub id: u64,
    pub code: u32,
    pub verdict: Verdict,
    pub status: StatusT,
    pub reply: Option<Blob>,
    pub fake_calls: Vec<FakeCall>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub outcomes: Vec<Outcome>,
}

impl Report {
    pub fn mismatches(&self) -> Vec<&Outcome> {
        self.outcomes
            .iter()
            .filter(|o| !matches!(o.verdict, Verdict::Match | Verdict::NoReply | Verdict::Skipped(_)))
            .collect()
    }
    pub fn matched(&self) -> usize {
        self.outcomes.iter().filter(|o| o.verdict == Verdict::Match).count()
    }
    pub fn summary(&self) -> String {
        format!(
            "{} calls: {} match, {} mismatch, {} not compared",
            self.outcomes.len(),
            self.matched(),
            self.mismatches().len(),
            self.outcomes.len() - self.matched() - self.mismatches().len()
        )
    }
}

pub struct Replayer {
    target: Arc<dyn Remotable>,
    normalizer: Option<Box<Normalizer>>,
    handler: Option<Arc<FakeHandler>>,
    scope: Option<Box<CallerScope>>,
}

/// Masks `binder` and `cookie` (and an fd's number) in every listed object so that replies from
/// different processes compare equal.
pub fn mask_objects(data: &mut [u8], offsets: &[usize]) {
    for &o in offsets {
        if let Some(w) = data.get_mut(o + 8..o + 24) {
            w.fill(0);
        }
    }
}

fn builtin(code: u32) -> bool {
    crate::decode::special_code_name(code).is_some()
}

impl Replayer {
    pub fn new(target: Arc<dyn Remotable>) -> Replayer {
        Replayer { target, normalizer: None, handler: None, scope: None }
    }

    /// Applied to both replies before comparison (`call` is the recorded call).
    pub fn normalize(mut self, f: impl Fn(&Call, &mut Vec<u8>) + Send + Sync + 'static) -> Self {
        self.normalizer = Some(Box::new(f));
        self
    }

    /// What fake binders answer (`fake index, code, data, reply, flags`).
    pub fn fake_handler(
        mut self,
        f: impl Fn(usize, u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static,
    ) -> Self {
        self.handler = Some(Arc::new(f));
        self
    }

    /// Runs the call with the recorded caller identity: `f(pid, uid, body)` must run `body` with
    /// `calling_pid()/calling_uid()` set to them.
    pub fn caller_scope(mut self, f: impl Fn(i32, u32, &mut dyn FnMut()) + Send + Sync + 'static) -> Self {
        self.scope = Some(Box::new(f));
        self
    }

    pub fn replay_all(&self, calls: &[Call]) -> Report {
        Report { outcomes: calls.iter().map(|c| self.replay(c)).collect() }
    }

    fn skipped(call: &Call, why: &str) -> Outcome {
        Outcome { id: call.id, code: call.code, verdict: Verdict::Skipped(why.into()), status: OK, reply: None, fake_calls: vec![] }
    }

    pub fn replay(&self, call: &Call) -> Outcome {
        if builtin(call.code) {
            return Self::skipped(call, "built-in transaction");
        }
        if let CallReply::Failed(f) = &call.reply {
            return Self::skipped(call, &format!("recorded call failed ({f})"));
        }
        let log: Arc<Mutex<Vec<FakeCall>>> = Arc::default();
        let handler = self.handler.clone();
        let lg = log.clone();
        let mut next_fake = 0;
        let sub = Parcel::from_recording(call.request.data.clone(), &call.request.offsets, |_, r| {
            if r.kind == ObjectKind::Fd {
                let f = File::open("/dev/null").expect("/dev/null");
                Substitute::Fd(OwnedFd::from(f))
            } else {
                let index = next_fake;
                next_fake += 1;
                Substitute::Binder(Some(SpIBinder::Local(Arc::new(FakeBinder {
                    index,
                    log: lg.clone(),
                    handler: handler.clone(),
                }))))
            }
        });
        let mut data = match sub {
            Ok(p) => p,
            Err(st) => return Self::skipped(call, &format!("request cannot be rebuilt (status {st})")),
        };
        let mut reply = Parcel::new();
        let mut status = OK;
        let mut run = || status = self.target.on_transact(call.code, &mut data, &mut reply, call.flags);
        match (&self.scope, call.peer_pid, call.peer_uid) {
            (Some(s), Some(pid), Some(uid)) => s(pid, uid, &mut run),
            _ => run(),
        }
        let fake_calls = log.lock().unwrap().clone();
        let ours = Blob {
            data: reply.data().to_vec(),
            offsets: reply.binder_object_offsets(),
            fds: vec![],
        };
        let verdict = match &call.reply {
            CallReply::None => Verdict::NoReply,
            CallReply::Status(rec) => {
                if status == *rec {
                    Verdict::Match
                } else {
                    Verdict::StatusMismatch { ours: (status != OK).then_some(status), recorded: *rec }
                }
            }
            CallReply::Data(rec) => {
                if status != OK {
                    Verdict::ShapeMismatch { ours_status: Some(status) }
                } else {
                    let mut a = ours.data.clone();
                    let mut b = rec.data.clone();
                    mask_objects(&mut a, &ours.offsets);
                    mask_objects(&mut b, &rec.offsets);
                    if let Some(n) = &self.normalizer {
                        n(call, &mut a);
                        n(call, &mut b);
                    }
                    if a != b {
                        let first_diff = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                        Verdict::Mismatch { first_diff, ours: a, recorded: b }
                    } else if ours.offsets.len() != rec.offsets.len() {
                        Verdict::ObjectCount { ours: ours.offsets.len(), recorded: rec.offsets.len() }
                    } else {
                        Verdict::Match
                    }
                }
            }
            CallReply::Failed(_) => unreachable!(),
        };
        Outcome { id: call.id, code: call.code, verdict, status, reply: Some(ours), fake_calls }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rec::Side;
    use rbbinder::{FnService, Status};

    const D: &str = "test.IThing";

    fn svc(
        f: impl Fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT + Send + Sync + 'static,
    ) -> Arc<dyn Remotable> {
        Arc::new(FnService { descriptor: D.into(), f })
    }

    fn blob_of(p: &Parcel) -> Blob {
        Blob { data: p.data().to_vec(), offsets: p.binder_object_offsets(), fds: vec![] }
    }

    fn call(code: u32, req: &Parcel, reply: CallReply) -> Call {
        Call {
            id: code as u64,
            side: Side::Server,
            t: 0,
            t_reply: None,
            pid: 1,
            tid: 1,
            peer_pid: None,
            peer_uid: None,
            target: 0,
            name: None,
            code,
            flags: if matches!(reply, CallReply::None) { 1 } else { 0 },
            request: blob_of(req),
            reply,
            link: None,
        }
    }

    fn request(build: impl FnOnce(&mut Parcel)) -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(D);
        build(&mut p);
        p
    }

    /// The "service under test": 1 = double an int, 2 = timestamped echo, 3 = call the callback
    /// it is given and return its answer, 4 = hand out a new binder.
    fn service() -> Arc<dyn Remotable> {
        svc(|code, d, r, _| {
            if !d.enforce_interface(D) {
                return BAD_TYPE;
            }
            match code {
                1 => {
                    let n = d.read_i32().unwrap();
                    r.write_no_exception();
                    r.write_i32(n * 2);
                    OK
                }
                2 => {
                    let s = d.read_str16().unwrap();
                    r.write_no_exception();
                    r.write_i64(1234567); // a timestamp that differs per run
                    r.write_str16(&s);
                    OK
                }
                3 => {
                    let cb = d.read_strong_binder().unwrap().unwrap();
                    let mut p = Parcel::new();
                    p.write_interface_token("test.ICb");
                    p.write_i32(9);
                    let mut rep = cb.transact(1, &p, 0).unwrap();
                    Status::read_header(&mut rep).unwrap();
                    r.write_no_exception();
                    r.write_i32(rep.read_i32().unwrap() + 1);
                    OK
                }
                4 => {
                    r.write_no_exception();
                    r.write_strong_binder(Some(&SpIBinder::Local(svc(|_, _, _, _| OK))));
                    OK
                }
                _ => UNKNOWN_TRANSACTION,
            }
        })
    }

    fn reply_of(build: impl FnOnce(&mut Parcel)) -> CallReply {
        let mut p = Parcel::new();
        build(&mut p);
        CallReply::Data(blob_of(&p))
    }

    #[test]
    fn matching_and_mismatching_replies() {
        let rp = Replayer::new(service());
        let ok = call(1, &request(|d| d.write_i32(21)), reply_of(|r| {
            r.write_no_exception();
            r.write_i32(42);
        }));
        let bad = call(1, &request(|d| d.write_i32(21)), reply_of(|r| {
            r.write_no_exception();
            r.write_i32(43);
        }));
        let rep = rp.replay_all(&[ok, bad]);
        assert_eq!(rep.outcomes[0].verdict, Verdict::Match);
        assert!(matches!(rep.outcomes[1].verdict, Verdict::Mismatch { first_diff: 4, .. }), "{:?}", rep.outcomes[1].verdict);
        assert_eq!(rep.mismatches().len(), 1);
        assert_eq!(rep.summary(), "2 calls: 1 match, 1 mismatch, 0 not compared");
    }

    #[test]
    fn normalisation_hides_volatile_fields() {
        let c = call(2, &request(|d| d.write_str16("x")), reply_of(|r| {
            r.write_no_exception();
            r.write_i64(99999); // recorded timestamp differs from ours
            r.write_str16("x");
        }));
        let strict = Replayer::new(service()).replay(&c);
        assert!(matches!(strict.verdict, Verdict::Mismatch { .. }));
        let lenient = Replayer::new(service())
            .normalize(|_, bytes| {
                if bytes.len() >= 12 {
                    bytes[4..12].fill(0);
                }
            })
            .replay(&c);
        assert_eq!(lenient.verdict, Verdict::Match);
    }

    #[test]
    fn binder_objects_become_fakes_and_their_calls_are_logged() {
        let cb = SpIBinder::Local(svc(|_, _, _, _| OK));
        let req = request(|d| d.write_strong_binder(Some(&cb)));
        let c = call(3, &req, reply_of(|r| {
            r.write_no_exception();
            r.write_i32(42); // 9 * 4 + 5, answered by the fake, + 1
        }));
        let rp = Replayer::new(service()).fake_handler(|idx, code, d, r, _| {
            assert_eq!((idx, code), (0, 1));
            assert!(d.enforce_interface("test.ICb"));
            let x = d.read_i32().unwrap();
            r.write_no_exception();
            r.write_i32(x * 4 + 5);
            OK
        });
        let o = rp.replay(&c);
        assert_eq!(o.verdict, Verdict::Match, "{o:?}");
        assert_eq!(o.fake_calls.len(), 1);
        assert_eq!(o.fake_calls[0].code, 1);
    }

    #[test]
    fn returned_objects_compare_by_kind_not_by_value() {
        let mut p = Parcel::new();
        p.write_no_exception();
        p.write_strong_binder(Some(&SpIBinder::Local(svc(|_, _, _, _| OK))));
        let c = call(4, &request(|_| {}), CallReply::Data(blob_of(&p)));
        let o = Replayer::new(service()).replay(&c);
        assert_eq!(o.verdict, Verdict::Match, "node pointers differ between runs and are masked");
        // recorded reply without the object: the byte comparison catches it
        let mut q = Parcel::new();
        q.write_no_exception();
        q.write_strong_binder(None);
        let c = call(4, &request(|_| {}), CallReply::Data(blob_of(&q)));
        let o = Replayer::new(service()).replay(&c);
        assert!(
            matches!(o.verdict, Verdict::ObjectCount { .. } | Verdict::Mismatch { .. }),
            "a null binder is not an object: {:?}",
            o.verdict
        );
    }

    #[test]
    fn statuses_oneway_builtins_and_fds() {
        let rp = Replayer::new(service());
        let unknown = call(77, &request(|_| {}), CallReply::Status(UNKNOWN_TRANSACTION));
        assert_eq!(rp.replay(&unknown).verdict, Verdict::Match);
        let wrong = call(1, &request(|d| d.write_i32(1)), CallReply::Status(UNKNOWN_TRANSACTION));
        assert!(matches!(rp.replay(&wrong).verdict, Verdict::StatusMismatch { ours: None, .. }));
        let shape = call(77, &request(|_| {}), reply_of(|r| r.write_no_exception()));
        assert!(matches!(rp.replay(&shape).verdict, Verdict::ShapeMismatch { ours_status: Some(UNKNOWN_TRANSACTION) }));
        let ow = call(1, &request(|d| d.write_i32(1)), CallReply::None);
        assert_eq!(rp.replay(&ow).verdict, Verdict::NoReply);
        let ping = call(0x5f50_4e47, &request(|_| {}), CallReply::None);
        assert!(matches!(rp.replay(&ping).verdict, Verdict::Skipped(_)));
        let failed = call(1, &request(|_| {}), CallReply::Failed("dead_reply".into()));
        assert!(matches!(rp.replay(&failed).verdict, Verdict::Skipped(_)));

        // an fd in the request is replaced by a live descriptor
        let f = File::open("/dev/null").unwrap();
        let req = request(|d| d.write_file_descriptor(std::os::fd::AsFd::as_fd(&f)).unwrap());
        let fdsvc = svc(|_, d, r, _| {
            assert!(d.enforce_interface(D));
            let fd = d.read_file_descriptor().expect("fd object in the rebuilt request");
            drop(fd);
            r.write_no_exception();
            OK
        });
        let c = call(1, &req, reply_of(|r| r.write_no_exception()));
        assert_eq!(Replayer::new(fdsvc).replay(&c).verdict, Verdict::Match);
    }

    #[test]
    fn caller_scope_wraps_the_call() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let rp = Replayer::new(service()).caller_scope(move |pid, uid, body| {
            s2.lock().unwrap().push((pid, uid));
            body();
        });
        let mut c = call(1, &request(|d| d.write_i32(1)), CallReply::None);
        c.peer_pid = Some(77);
        c.peer_uid = Some(10123);
        rp.replay(&c);
        assert_eq!(*seen.lock().unwrap(), vec![(77, 10123)]);
    }
}
