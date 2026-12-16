//! `ParceledListSlice<T>` and `StringParceledListSlice`
//! (frameworks/base/core/java/android/content/pm/{BaseParceledListSlice,ParceledListSlice,StringParceledListSlice}.java).
//!
//! Wire (`BaseParceledListSlice.writeToParcel`, :172-250):
//!
//! ```text
//!   int32 N
//!   if N > 0:
//!     writeParcelableCreator(first element)      class name String16  (ParceledListSlice)
//!                                                nothing              (StringParceledListSlice)
//!     N' times (as many as fit under MAX_IPC_SIZE = 64 KiB of the *destination* parcel):
//!         int32 1, element.writeToParcel / writeString
//!     if N' < N:  int32 0, strong binder "retriever"
//! ```
//!
//! The reader (`BaseParceledListSlice(Parcel, ClassLoader)`, :72-122) loops `readInt() != 0` for inline
//! elements; for the rest it `transact(FIRST_CALL_TRANSACTION)`s the retriever with `int32 i` and reads
//! `readException`, then `(int32 1, element)*` until a 0 or `N` is reached, repeating while `i < N`.
//!
//! * [`ParceledListSlice::write_inline`] (also the `Parcelable` write) puts **every** element inline: a
//!   Java reader accepts any size (it only follows the retriever when it meets a 0). Watch the binder
//!   transaction size limit (about 1 MiB) for very long lists.
//! * [`ParceledListSlice::write_chunked`] reproduces Java's behaviour including the retriever binder,
//!   which this crate serves itself ([`SliceRetriever`]).
//! * The reader follows the retriever with a plain `SpIBinder::transact`.
//!
//! Java verifies all elements have the same concrete class (`verifySameType`); a Rust slice carries one
//! class name for all of its elements.

use std::sync::Arc;

use rbbinder::binder::FIRST_CALL_TRANSACTION;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable, Remotable, SpIBinder, Status};

use crate::util::*;
use crate::value::{NamedParcelable, status_to_abi};

/// `IBinder.MAX_IPC_SIZE` (IBinder.java:198).
pub const MAX_IPC_SIZE: usize = 64 * 1024;

/// `android.content.pm.ParceledListSlice<T>` of a Parcelable `T` whose Java class is `class_name`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParceledListSlice<T> {
    /// `Class.getName()` of the elements (written once, after the count). Ignored for an empty list.
    pub class_name: String,
    pub items: Vec<T>,
}

impl<T: NamedParcelable> ParceledListSlice<T> {
    pub fn from_items(items: Vec<T>) -> Self {
        ParceledListSlice { class_name: T::CLASS_NAME.to_string(), items }
    }
}

impl<T> ParceledListSlice<T> {
    pub fn new(class_name: impl Into<String>, items: Vec<T>) -> Self {
        ParceledListSlice { class_name: class_name.into(), items }
    }
    pub fn empty() -> Self {
        ParceledListSlice { class_name: String::new(), items: Vec::new() }
    }
}

impl<T: Parcelable> ParceledListSlice<T> {
    /// Every element inline (see the module docs).
    pub fn write_inline(&self, p: &mut Parcel) {
        p.write_i32(self.items.len() as i32);
        if self.items.is_empty() {
            return;
        }
        p.write_string16(Some(&self.class_name));
        for it in &self.items {
            p.write_i32(1);
            it.write_to_parcel(p);
        }
    }

    /// Java's chunked write: elements are written inline while `i < max_inline` and the destination
    /// parcel is below [`MAX_IPC_SIZE`]; the rest are served by `retriever` (a binder that answers
    /// `FIRST_CALL_TRANSACTION` with `int32 i`, see [`SliceRetriever`]). If everything fits, no binder
    /// is written and `retriever` is not called.
    pub fn write_chunked(&self, p: &mut Parcel, max_inline: usize, retriever: impl FnOnce() -> SpIBinder) {
        let n = self.items.len();
        p.write_i32(n as i32);
        if n == 0 {
            return;
        }
        p.write_string16(Some(&self.class_name));
        let mut i = 0;
        while i < n && i < max_inline && p.data_size() < MAX_IPC_SIZE {
            p.write_i32(1);
            self.items[i].write_to_parcel(p);
            i += 1;
        }
        if i < n {
            p.write_i32(0);
            p.write_strong_binder(Some(&retriever()));
        }
    }

    /// Reads a slice, following the retriever binder for elements that were not inline.
    pub fn read_checked(p: &mut Parcel) -> AbiResult<Self> {
        let n = p.read_i32()?;
        if n <= 0 {
            return Ok(Self::empty());
        }
        let n = n as usize;
        let class_name = p.read_string16()?.ok_or_else(|| AbiError::bad("ParceledListSlice without a class name"))?;
        let mut items = Vec::with_capacity(n.min(1024));
        while items.len() < n {
            if p.read_i32()? == 0 {
                break;
            }
            items.push(T::read_from_parcel(p).map_err(status_to_abi)?);
        }
        if items.len() < n {
            let retriever = p
                .read_strong_binder()?
                .ok_or_else(|| AbiError::bad("ParceledListSlice truncated and no retriever binder"))?;
            while items.len() < n {
                let mut data = Parcel::new();
                data.write_i32(items.len() as i32);
                let mut reply = retriever
                    .transact(FIRST_CALL_TRANSACTION, &data, 0)
                    .map_err(|st| AbiError::new(st, "retriever transaction failed"))?;
                Status::read_header(&mut reply)
                    .map_err(|s| AbiError::bad(format!("retriever replied with {s}")))?;
                let before = items.len();
                while items.len() < n && reply.read_i32()? != 0 {
                    items.push(T::read_from_parcel(&mut reply).map_err(status_to_abi)?);
                }
                if items.len() == before {
                    return Err(AbiError::bad("retriever made no progress"));
                }
            }
        }
        Ok(ParceledListSlice { class_name, items })
    }
}

impl<T: Parcelable> Parcelable for ParceledListSlice<T> {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.write_inline(p)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Self::read_checked(p).map_err(to_status)
    }
}

/// The retriever binder of a chunked slice (BaseParceledListSlice.java:208-250): `FIRST_CALL_TRANSACTION`
/// with `int32 i` -> `writeNoException`, then `(int32 1, element)*` while the reply is below
/// [`MAX_IPC_SIZE`], and a final `int32 0` if elements remain.
pub struct SliceRetriever<T> {
    items: Arc<Vec<T>>,
}

impl<T: Parcelable + Send + Sync + 'static> SliceRetriever<T> {
    pub fn new(items: Vec<T>) -> Self {
        SliceRetriever { items: Arc::new(items) }
    }
    /// A binder serving `items` (the whole list; clients ask by absolute index).
    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::new_local(self)
    }
}

impl<T: Parcelable + Send + Sync + 'static> Remotable for SliceRetriever<T> {
    fn descriptor(&self) -> String {
        String::new() // an anonymous `new Binder()`
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != FIRST_CALL_TRANSACTION {
            return UNKNOWN_TRANSACTION;
        }
        let Ok(mut i) = data.read_i32().map(|i| i.max(0) as usize) else { return BAD_VALUE };
        reply.write_no_exception();
        while i < self.items.len() && reply.data_size() < MAX_IPC_SIZE {
            reply.write_i32(1);
            self.items[i].write_to_parcel(reply);
            i += 1;
        }
        if i < self.items.len() {
            reply.write_i32(0);
        }
        OK
    }
}

/// `android.content.pm.StringParceledListSlice`: same framing, no class name, elements are String16.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StringParceledListSlice {
    pub items: Vec<String>,
}

impl StringParceledListSlice {
    pub fn new(items: Vec<String>) -> Self {
        StringParceledListSlice { items }
    }
}

impl Parcelable for StringParceledListSlice {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.items.len() as i32);
        for s in &self.items {
            p.write_i32(1);
            p.write_string16(Some(s)); // writeElement: reply.writeString
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let n = p.read_i32()?;
        if n <= 0 {
            return Ok(Self::default());
        }
        let n = n as usize;
        let mut items = Vec::with_capacity(n.min(1024));
        while items.len() < n {
            if p.read_i32()? == 0 {
                break;
            }
            items.push(p.read_string16()?.ok_or(UNEXPECTED_NULL)?);
        }
        if items.len() < n {
            let retriever = p.read_strong_binder()?.ok_or(BAD_VALUE)?;
            while items.len() < n {
                let mut data = Parcel::new();
                data.write_i32(items.len() as i32);
                let mut reply = retriever.transact(FIRST_CALL_TRANSACTION, &data, 0)?;
                Status::read_header(&mut reply).map_err(|_| BAD_VALUE)?;
                let before = items.len();
                while items.len() < n && reply.read_i32()? != 0 {
                    items.push(reply.read_string16()?.ok_or(UNEXPECTED_NULL)?);
                }
                if items.len() == before {
                    return Err(BAD_VALUE);
                }
            }
        }
        Ok(StringParceledListSlice { items })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::small::UserHandle;

    fn w(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn empty_slice_is_one_zero() {
        let mut p = Parcel::new();
        ParceledListSlice::<UserHandle>::empty().write_to_parcel(&mut p);
        assert_eq!(p.data(), &w(&[0])[..]);
        p.rewind();
        assert!(ParceledListSlice::<UserHandle>::read_from_parcel(&mut p).unwrap().items.is_empty());
    }

    #[test]
    fn inline_golden() {
        // N=2, class "x" (String16: len 1, 'x'), then (1, 7), (1, 8)
        let s = ParceledListSlice::new("x", vec![UserHandle(7), UserHandle(8)]);
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        assert_eq!(p.data(), &w(&[2, 1, 0x78, 1, 7, 1, 8])[..]);
        p.rewind();
        assert_eq!(ParceledListSlice::<UserHandle>::read_from_parcel(&mut p).unwrap(), s);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn string_slice_golden() {
        // N=2, no class name, (1, "a"), (1, "b")
        let s = StringParceledListSlice::new(vec!["a".into(), "b".into()]);
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        assert_eq!(p.data(), &w(&[2, 1, 1, 0x61, 1, 1, 0x62])[..]);
        p.rewind();
        assert_eq!(StringParceledListSlice::read_from_parcel(&mut p).unwrap(), s);
    }

    #[test]
    fn chunked_with_retriever_roundtrips_through_a_local_binder() {
        let items: Vec<UserHandle> = (0..10).map(UserHandle).collect();
        let s = ParceledListSlice::new("android.os.UserHandle", items.clone());
        let mut p = Parcel::new();
        s.write_chunked(&mut p, 3, || SliceRetriever::new(items.clone()).into_binder());
        // N=10, class, 3 inline elements, then int32 0 and the retriever binder
        assert_eq!(&p.data()[..4], &10i32.to_le_bytes());
        p.rewind();
        let back = ParceledListSlice::<UserHandle>::read_checked(&mut p).unwrap();
        assert_eq!(back, s);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn chunked_that_fits_writes_no_binder() {
        let s = ParceledListSlice::new("android.os.UserHandle", vec![UserHandle(1)]);
        let mut p = Parcel::new();
        s.write_chunked(&mut p, 100, || panic!("must not be needed"));
        let mut q = Parcel::new();
        s.write_inline(&mut q);
        assert_eq!(p.data(), q.data());
    }

    #[test]
    fn string_slice_follows_retriever() {
        // Hand-build a first chunk with 1 of 3 inline and a retriever serving the whole list.
        let all = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let svc = SpIBinder::new_local(rbbinder::FnService {
            descriptor: String::new(),
            f: {
                let all = all.clone();
                move |code, data: &mut Parcel, reply: &mut Parcel, _| {
                    assert_eq!(code, FIRST_CALL_TRANSACTION);
                    let mut i = data.read_i32().unwrap() as usize;
                    reply.write_no_exception();
                    while i < all.len() {
                        reply.write_i32(1);
                        reply.write_string16(Some(&all[i]));
                        i += 1;
                    }
                    0
                }
            },
        });
        let mut p = Parcel::new();
        p.write_i32(3);
        p.write_i32(1);
        p.write_string16(Some("a"));
        p.write_i32(0);
        p.write_strong_binder(Some(&svc));
        p.rewind();
        let got = StringParceledListSlice::read_from_parcel(&mut p).unwrap();
        assert_eq!(got.items, all);
    }
}
