//! Test helpers: an independent byte builder (written from the Java sources, not from the crate under
//! test) and a masked view of a parcel where every binder object is replaced by a marker.

#![allow(dead_code)]

use std::sync::Arc;

use rbbinder::{FnService, Parcel, Parcelable, Remotable, SpIBinder};

pub const OBJ_LEN: usize = 28; // flat_binder_object (24) + stability word (4)

/// A local binder for tests (never reached over a driver).
pub fn binder(name: &str) -> SpIBinder {
    let d = name.to_string();
    SpIBinder::Local(Arc::new(FnService { descriptor: d, f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 }) as Arc<dyn Remotable>)
}

/// What the parcel's bytes are, with each (non-null, listed) binder object replaced by `0xEE` x 28.
pub fn masked(p: &Parcel) -> Vec<u8> {
    let mut d = p.data().to_vec();
    for o in p.binder_object_offsets() {
        for b in &mut d[o..o + OBJ_LEN] {
            *b = 0xEE;
        }
    }
    d
}

/// The bytes a Parcelable writes, masked.
pub fn bytes_of<T: Parcelable>(v: &T) -> Vec<u8> {
    let mut p = Parcel::new();
    v.write_to_parcel(&mut p);
    masked(&p)
}

/// The exact bytes of a null strong binder (libbinder: flat object with binder=0 + stability).
pub fn null_obj() -> Vec<u8> {
    let mut p = Parcel::new();
    p.write_strong_binder(None);
    p.data().to_vec()
}

#[derive(Default)]
pub struct Exp(pub Vec<u8>);

impl Exp {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn i(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn b(&mut self, v: bool) -> &mut Self {
        self.i(v as i32)
    }
    pub fn l(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn f(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    /// `Parcel.writeString`: int32 length in UTF-16 units, units, NUL, pad to 4. `None` = -1.
    pub fn s16(&mut self, s: Option<&str>) -> &mut Self {
        match s {
            None => self.i(-1),
            Some(s) => {
                let u: Vec<u16> = s.encode_utf16().collect();
                self.i(u.len() as i32);
                for x in &u {
                    self.0.extend_from_slice(&x.to_le_bytes());
                }
                self.0.extend_from_slice(&[0, 0]);
                while self.0.len() % 4 != 0 {
                    self.0.push(0);
                }
                self
            }
        }
    }
    pub fn obj(&mut self) -> &mut Self {
        self.0.extend_from_slice(&[0xEE; OBJ_LEN]);
        self
    }
    pub fn null(&mut self) -> &mut Self {
        self.0.extend_from_slice(&null_obj());
        self
    }
    pub fn raw(&mut self, b: &[u8]) -> &mut Self {
        assert_eq!(b.len() % 4, 0);
        self.0.extend_from_slice(b);
        self
    }
    /// `writeTypedObject(x)`: 1 + the bytes.
    pub fn typed(&mut self, b: &[u8]) -> &mut Self {
        self.i(1).raw(b)
    }
    pub fn done(&self) -> Vec<u8> {
        self.0.clone()
    }
}

pub fn hexdiff(a: &[u8], b: &[u8]) -> String {
    let n = a.len().max(b.len());
    for i in (0..n).step_by(4) {
        let x = a.get(i..i + 4);
        let y = b.get(i..i + 4);
        if x != y {
            return format!("first difference at byte {i}: left {:02x?} right {:02x?} (lengths {} / {})", x, y, a.len(), b.len());
        }
    }
    "equal".into()
}

#[macro_export]
macro_rules! assert_bytes {
    ($actual:expr, $expected:expr) => {{
        let (a, e) = (&$actual, &$expected);
        assert!(a == e, "{}", $crate::common::hexdiff(a, e));
    }};
}
