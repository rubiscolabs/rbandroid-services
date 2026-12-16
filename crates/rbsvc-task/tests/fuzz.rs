//! Garbage in: random parcels to every transaction code of both binders must never panic or hang (a panic in
//! `on_transact` would kill a binder looper thread of the system process).

mod common;
use common::*;

use std::panic::{catch_unwind, AssertUnwindSafe};

use rbbinder::{with_calling_identity, Parcel};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn garbage(rng: &mut Rng, desc: &str, tok: Option<&rbbinder::SpIBinder>) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    let n = (rng.next() % 40) as usize;
    for _ in 0..n {
        match rng.next() % 6 {
            0 => d.write_i32(0),
            1 => d.write_i32(1),
            2 => d.write_i32(-1),
            3 => d.write_i32(rng.next() as i32),
            4 => d.write_strong_binder(tok),
            _ => d.write_string16(Some("com.example")),
        }
    }
    d
}

#[test]
fn random_parcels_never_panic_either_binder() {
    let env = Env::new();
    env.add("com.example", "com.example.A", 10100);
    let app = FakeApp::new(500, 10100, "com.example");
    let tok = env.boot(&app, "com.example.A");
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut calls = 0;
    for (binder, desc, max) in [(&env.atm, ATM, 110u32), (&env.acc, ACC, 80u32)] {
        for code in 1..=max {
            for _ in 0..60 {
                let d = garbage(&mut rng, desc, Some(&tok));
                let r = catch_unwind(AssertUnwindSafe(|| with_calling_identity(500, 10100, || binder.transact(code, &d, 0))));
                assert!(r.is_ok(), "panic in {desc} code {code}");
                calls += 1;
            }
        }
    }
    assert!(calls > 10_000);
    env.svc.quiesce();
    assert_eq!(env.svc.with_core(|c| c.check_invariants()), Ok(()), "the core is still consistent");
}
