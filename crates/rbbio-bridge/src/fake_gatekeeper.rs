//! A scripted `IGatekeeper` for tests: the "handle" is the password reversed behind a marker, `verify` answers a token (MAC of 32 x 0xAB) only for the
//! right password and records the challenge it was asked for.

use std::sync::{Arc, Mutex};

use rbbinder::binder::STABILITY_VINTF;
use rbbinder::status::{StatusT, BAD_VALUE, OK, UNKNOWN_TRANSACTION};
use rbbinder::{Parcel, Remotable, SpIBinder};

use crate::gatekeeper::IGATEKEEPER;
use crate::Hat;

#[derive(Default)]
pub struct FakeGatekeeper {
    /// The challenges `verify` was called with.
    pub verifies: Arc<Mutex<Vec<i64>>>,
}

struct Svc {
    verifies: Arc<Mutex<Vec<i64>>>,
}

fn handle_of(pw: &[u8]) -> Vec<u8> {
    let mut h = b"FAKEGK".to_vec();
    h.extend(pw.iter().rev());
    h
}

impl FakeGatekeeper {
    pub fn new() -> FakeGatekeeper {
        FakeGatekeeper::default()
    }
    pub fn binder(&self) -> SpIBinder {
        SpIBinder::new_local(Svc { verifies: self.verifies.clone() })
    }
}

impl Remotable for Svc {
    fn descriptor(&self) -> String {
        IGATEKEEPER.into()
    }
    fn stability(&self) -> i32 {
        STABILITY_VINTF
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32) -> StatusT {
        if !data.enforce_interface(IGATEKEEPER) {
            return BAD_VALUE;
        }
        match code {
            // enroll(uid, currentPasswordHandle, currentPassword, desiredPassword)
            3 => {
                let _uid = data.read_i32().unwrap_or(0);
                let cur_h = data.read_byte_array().ok().flatten().unwrap_or_default();
                let cur_p = data.read_byte_array().ok().flatten().unwrap_or_default();
                let new_p = data.read_byte_array().ok().flatten().unwrap_or_default();
                reply.write_no_exception();
                let s = reply.begin_parcelable();
                let ok = cur_h.is_empty() || handle_of(&cur_p) == cur_h;
                reply.write_i32(if ok { 0 } else { -1 });
                reply.write_i32(0);
                reply.write_i64(77);
                reply.write_byte_array(Some(&if ok { handle_of(&new_p) } else { vec![] }));
                reply.end_parcelable(s);
                OK
            }
            // verify(uid, challenge, handle, password)
            4 => {
                let _uid = data.read_i32().unwrap_or(0);
                let challenge = data.read_i64().unwrap_or(0);
                let h = data.read_byte_array().ok().flatten().unwrap_or_default();
                let p = data.read_byte_array().ok().flatten().unwrap_or_default();
                self.verifies.lock().unwrap().push(challenge);
                reply.write_no_exception();
                let s = reply.begin_parcelable();
                if handle_of(&p) == h {
                    reply.write_i32(0);
                    reply.write_i32(0);
                    Hat { challenge, user_id: 77, authenticator_id: 0, authenticator_type: 1, timestamp_ms: 1000, mac: vec![0xAB; 32] }.write(reply);
                } else {
                    reply.write_i32(-1);
                    reply.write_i32(30_000);
                    Hat::default().write(reply);
                }
                reply.end_parcelable(s);
                OK
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}
