//! [`Region`]: a lossless, position independent copy of a stretch of a parcel, **binder and file
//! descriptor objects included**.
//!
//! Many notification sub-structures are only worth decoding as far as their *extent*: once a reader knows
//! where a `RemoteViews` action, a `Bundle`, a `ShortcutInfo` or a `Bitmap` ends, the exact bytes (and the
//! flat binder/fd objects inside them, which live in the parcel's side table) can be carried and written
//! back unchanged with `Parcel::append_from`. A `Region` is that carried stretch. It compares by bytes.
//!
//! Squash back references (`Parcel.maybeWriteSquashed`) are relative distances, so a region that contains
//! both a referent and its reference stays valid when moved; one that holds only the reference does not
//! (this crate only carries whole `RemoteViews` roots, which contain both).

use rbbinder::status::*;
use rbbinder::{PResult, Parcel};

use crate::util::*;

/// A copy of `len` bytes of a parcel plus the binder/fd objects inside them.
pub struct Region {
    p: Parcel,
    len: usize,
}

impl Region {
    /// An empty region.
    pub fn empty() -> Region {
        Region { p: Parcel::new(), len: 0 }
    }

    /// Copies `src[start..end]` (objects inside re-based, descriptors dup'd).
    pub fn capture(src: &Parcel, start: usize, end: usize) -> PResult<Region> {
        if end < start || end > src.data_size() {
            return Err(BAD_VALUE);
        }
        let mut p = Parcel::new();
        p.append_from(src, start, end - start)?;
        Ok(Region { p, len: end - start })
    }

    /// Copies from `start` to the current read position of `src`.
    pub fn capture_to_here(src: &Parcel, start: usize) -> PResult<Region> {
        Self::capture(src, start, src.data_position())
    }

    /// A region of plain bytes (no objects); the length must be a multiple of 4.
    pub fn from_bytes(bytes: Vec<u8>) -> Region {
        let len = bytes.len();
        debug_assert!(len % 4 == 0);
        Region { p: Parcel::from_bytes(bytes), len }
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn bytes(&self) -> &[u8] {
        &self.p.data()[..self.len]
    }
    /// True if the region holds file descriptors (binders are not reported by `Parcel`'s public API).
    pub fn has_fds(&self) -> bool {
        self.p.has_file_descriptors()
    }

    /// Appends the region to `dst` at its write position.
    pub fn write(&self, dst: &mut Parcel) -> AbiResult<()> {
        dst.append_from(&self.p, 0, self.len).map_err(|st| AbiError::new(st, "Region::write (append_from)"))
    }

    /// Appends `self[start..end]` (objects inside re-based) to `dst`.
    pub fn write_range(&self, dst: &mut Parcel, start: usize, end: usize) -> AbiResult<()> {
        if end < start || end > self.len {
            return Err(AbiError::bad("Region::write_range out of bounds"));
        }
        dst.append_from(&self.p, start, end - start)
            .map_err(|st| AbiError::new(st, "Region::write_range (append_from)"))
    }

    /// A fresh parcel positioned at 0 holding the region, to read it with the usual readers.
    pub fn reader(&self) -> PResult<Parcel> {
        let mut r = Parcel::new();
        r.append_from(&self.p, 0, self.len)?;
        r.rewind();
        Ok(r)
    }
}

impl Clone for Region {
    fn clone(&self) -> Self {
        let mut p = Parcel::new();
        // append_from only fails on a bad range or fd exhaustion; fall back to the plain bytes then.
        if p.append_from(&self.p, 0, self.len).is_err() {
            p = Parcel::from_bytes(self.bytes().to_vec());
        }
        Region { p, len: self.len }
    }
}

impl PartialEq for Region {
    fn eq(&self, o: &Self) -> bool {
        eq_modulo_objects(self.bytes(), o.bytes())
    }
}

const OBJECT_TYPES: [u32; 5] = [0x7362_2a85, 0x7762_2a85, 0x7368_2a85, 0x7768_2a85, 0x6664_2a85];

/// Compares two parcel byte strings ignoring the *values* of embedded `flat_binder_object`s (the descriptor
/// number of an fd, the handle of a proxy differ after every round trip): the type and flags words and
/// everything else must be equal. Needed to assert "read then write gives the same bytes" on parcels with fds.
pub fn eq_modulo_objects(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let word = |x: &[u8], i: usize| u32::from_le_bytes([x[i], x[i + 1], x[i + 2], x[i + 3]]);
    let mut i = 0;
    while i + 4 <= a.len() {
        let (wa, wb) = (word(a, i), word(b, i));
        if wa != wb {
            return false;
        }
        if OBJECT_TYPES.contains(&wa) && i + 24 <= a.len() {
            if a[i + 4..i + 8] != b[i + 4..i + 8] {
                return false;
            }
            i += 24;
        } else {
            i += 4;
        }
    }
    a[i..] == b[i..]
}

impl std::fmt::Debug for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Region({} bytes{})", self.len, if self.has_fds() { ", fds" } else { "" })
    }
}

/// Runs a skipper `f` (which reads one structure from `p`) and captures the bytes it consumed.
pub fn capture_with<T>(p: &mut Parcel, f: impl FnOnce(&mut Parcel) -> AbiResult<T>) -> AbiResult<(T, Region)> {
    let start = p.data_position();
    let v = f(p)?;
    let r = Region::capture_to_here(p, start).map_err(|st| AbiError::new(st, "capturing a region"))?;
    Ok((v, r))
}
