//! A scripted `IFingerprint` HAL for tests: one sensor (id 7, strong, under-display optical); the "finger" is a string pushed with
//! [`FakeHal::touch`]; enrollments are three touches of the same finger; it checks that `enroll` got a non-empty MAC (like the real
//! trusted app refuses a token it cannot verify).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rbbinder::binder::STABILITY_VINTF;
use rbbinder::status::{StatusT, BAD_VALUE, OK, UNKNOWN_TRANSACTION};
use rbbinder::{Parcel, Remotable, SpIBinder};

use crate::{Hat, ICANCELLATION_SIGNAL, IFINGERPRINT, ISESSION, ISESSION_CALLBACK};

#[derive(Default)]
struct State {
    touches: VecDeque<String>,
    enrolled: Vec<(i32, String)>,
    next_id: i32,
    cancelled: bool,
}

pub struct FakeHal {
    st: Arc<(Mutex<State>, Condvar)>,
}

impl FakeHal {
    pub fn new() -> FakeHal {
        FakeHal { st: Arc::default() }
    }
    pub fn touch(&self, who: &str) {
        self.st.0.lock().unwrap().touches.push_back(who.into());
        self.st.1.notify_all();
    }
    pub fn binder(&self) -> SpIBinder {
        SpIBinder::new_local(HalService { st: self.st.clone() })
    }
}

impl Default for FakeHal {
    fn default() -> Self {
        Self::new()
    }
}

struct HalService {
    st: Arc<(Mutex<State>, Condvar)>,
}

fn cb_call(cb: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) {
    let mut d = Parcel::new();
    d.write_interface_token(ISESSION_CALLBACK);
    build(&mut d);
    let _ = cb.transact(code, &d, 0);
}

impl Remotable for HalService {
    fn descriptor(&self) -> String {
        IFINGERPRINT.into()
    }
    fn stability(&self) -> i32 {
        STABILITY_VINTF
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32) -> StatusT {
        if !data.enforce_interface(IFINGERPRINT) {
            return BAD_VALUE;
        }
        match code {
            1 => {
                reply.write_no_exception();
                reply.write_i32(1);
                let s = reply.begin_parcelable();
                let c = reply.begin_parcelable();
                reply.write_i32(7); // sensorId
                reply.write_i32(2); // STRONG
                reply.write_i32(5); // maxEnrollmentsPerUser
                reply.write_i32(1); // componentInfo[1]
                let ci = reply.begin_parcelable();
                reply.write_string16(Some("fake-goodix"));
                reply.write_string16(Some(""));
                reply.write_string16(Some(""));
                reply.write_string16(Some(""));
                reply.write_string16(Some(""));
                reply.end_parcelable(ci);
                reply.end_parcelable(c);
                reply.write_i32(3); // UNDER_DISPLAY_OPTICAL
                reply.write_i32(0); // sensorLocations[]
                reply.write_bool(false);
                reply.write_bool(true);
                reply.write_bool(true);
                reply.write_bool(true);
                reply.write_i32(0); // touchDetectionParameters: null
                reply.end_parcelable(s);
                OK
            }
            2 => {
                let _sensor = data.read_i32().unwrap_or(0);
                let _user = data.read_i32().unwrap_or(0);
                let Ok(Some(cb)) = data.read_strong_binder() else { return BAD_VALUE };
                reply.write_no_exception();
                reply.write_strong_binder(Some(&SpIBinder::new_local(SessionService { st: self.st.clone(), cb })));
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}

struct SessionService {
    st: Arc<(Mutex<State>, Condvar)>,
    cb: SpIBinder,
}

struct CancelService {
    st: Arc<(Mutex<State>, Condvar)>,
}

impl Remotable for CancelService {
    fn descriptor(&self) -> String {
        ICANCELLATION_SIGNAL.into()
    }
    fn stability(&self) -> i32 {
        STABILITY_VINTF
    }
    fn on_transact(&self, code: u32, _d: &mut Parcel, reply: &mut Parcel, _f: u32) -> StatusT {
        if code == 1 {
            self.st.0.lock().unwrap().cancelled = true;
            self.st.1.notify_all();
            reply.write_no_exception();
            return OK;
        }
        UNKNOWN_TRANSACTION
    }
}

impl SessionService {
    fn next_touch(st: &Arc<(Mutex<State>, Condvar)>) -> Option<String> {
        let mut g = st.0.lock().unwrap();
        loop {
            if g.cancelled {
                g.cancelled = false;
                return None;
            }
            if let Some(t) = g.touches.pop_front() {
                return Some(t);
            }
            g = st.1.wait_timeout(g, Duration::from_millis(20)).unwrap().0;
        }
    }
}

impl Remotable for SessionService {
    fn descriptor(&self) -> String {
        ISESSION.into()
    }
    fn stability(&self) -> i32 {
        STABILITY_VINTF
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32) -> StatusT {
        if !data.enforce_interface(ISESSION) {
            return BAD_VALUE;
        }
        let (st, cb) = (self.st.clone(), self.cb.clone());
        let cancel = || SpIBinder::new_local(CancelService { st: self.st.clone() });
        match code {
            // generateChallenge
            1 => {
                reply.write_no_exception();
                let cb = self.cb.clone();
                std::thread::spawn(move || cb_call(&cb, 1, |d| d.write_i64(0x1234)));
                OK
            }
            // revokeChallenge(long)
            2 => {
                reply.write_no_exception();
                OK
            }
            // enroll(hat)
            3 => {
                let hat = Hat::read(data).ok().flatten();
                reply.write_no_exception();
                if hat.map(|h| h.mac.is_empty()).unwrap_or(true) {
                    std::thread::spawn(move || cb_call(&cb, 4, |d| {
                        d.write_i32(1); // HW_UNAVAILABLE
                        d.write_i32(0);
                    }));
                    reply.write_strong_binder(Some(&cancel()));
                    return OK;
                }
                reply.write_strong_binder(Some(&cancel()));
                std::thread::spawn(move || {
                    let mut finger = None;
                    let mut left = 3;
                    while left > 0 {
                        let Some(t) = Self::next_touch(&st) else {
                            cb_call(&cb, 4, |d| {
                                d.write_i32(5);
                                d.write_i32(0);
                            });
                            return;
                        };
                        if t.starts_with("smudge") {
                            cb_call(&cb, 3, |d| {
                                d.write_i32(4);
                                d.write_i32(0);
                            });
                            continue;
                        }
                        finger.get_or_insert(t);
                        left -= 1;
                        let id = {
                            let mut g = st.0.lock().unwrap();
                            if left == 2 {
                                g.next_id += 1;
                            }
                            g.next_id
                        };
                        cb_call(&cb, 5, |d| {
                            d.write_i32(id);
                            d.write_i32(left);
                        });
                    }
                    let mut g = st.0.lock().unwrap();
                    let id = g.next_id;
                    g.enrolled.push((id, finger.unwrap()));
                });
                OK
            }
            // authenticate(long operationId)
            4 => {
                reply.write_no_exception();
                reply.write_strong_binder(Some(&cancel()));
                std::thread::spawn(move || {
                    let Some(t) = Self::next_touch(&st) else {
                        cb_call(&cb, 4, |d| {
                            d.write_i32(5);
                            d.write_i32(0);
                        });
                        return;
                    };
                    let hit = st.0.lock().unwrap().enrolled.iter().find(|(_, f)| *f == t).map(|(i, _)| *i);
                    match hit {
                        Some(id) => cb_call(&cb, 6, |d| {
                            d.write_i32(id);
                            Hat { mac: vec![9; 32], authenticator_type: 2, ..Default::default() }.write(d);
                        }),
                        None => cb_call(&cb, 7, |_| {}),
                    }
                });
                OK
            }
            // enumerateEnrollments
            6 => {
                reply.write_no_exception();
                let ids: Vec<i32> = self.st.0.lock().unwrap().enrolled.iter().map(|(i, _)| *i).collect();
                std::thread::spawn(move || cb_call(&cb, 12, |d| d.write_i32_array(Some(&ids))));
                OK
            }
            // removeEnrollments(int[])
            7 => {
                let ids = data.read_i32_array().ok().flatten().unwrap_or_default();
                reply.write_no_exception();
                let removed: Vec<i32> = {
                    let mut g = self.st.0.lock().unwrap();
                    let before: Vec<i32> = g.enrolled.iter().map(|(i, _)| *i).collect();
                    g.enrolled.retain(|(i, _)| !ids.contains(i));
                    before.into_iter().filter(|i| ids.contains(i)).collect()
                };
                std::thread::spawn(move || cb_call(&cb, 13, |d| d.write_i32_array(Some(&removed))));
                OK
            }
            // close
            11 => {
                reply.write_no_exception();
                std::thread::spawn(move || cb_call(&cb, 16, |_| {}));
                OK
            }
            _ => {
                reply.write_no_exception();
                OK
            }
        }
    }
}
