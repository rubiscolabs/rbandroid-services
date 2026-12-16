//! `android::Parcel`: the byte format of binder transactions.
//!
//! Everything is 4-byte aligned, little endian. Strings are UTF-16 with an
//! int32 length in code units (-1 = null) and a trailing NUL. Binder objects
//! are `flat_binder_object`s in the data, listed by offset in a side array.

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::Arc;

use crate::binder::SpIBinder;
use crate::proc::ProcessState;
use crate::status::*;
use crate::sys::*;

pub type PResult<T> = std::result::Result<T, StatusT>;

/// 'SYST': marks the interface-token header.
pub const INTERFACE_HEADER: i32 = 0x5359_5354;
/// `STRICT_MODE_PENALTY_GATHER`, set in the policy word of every request.
pub const STRICT_MODE_PENALTY_GATHER: i32 = i32::MIN;
pub const UNSET_WORK_SOURCE: i32 = -1;

const BINDER_FLAT_FLAGS: u32 = 0x7f | FLAT_BINDER_FLAG_ACCEPTS_FDS;
const OBJ_SIZE: usize = std::mem::size_of::<FlatBinderObject>();

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

#[derive(Default)]
pub struct Parcel {
    data: Vec<u8>,
    pos: usize,
    /// Offsets (into `data`) of the binder objects, ascending.
    objects: Vec<usize>,
    /// Binders written into the parcel (local services and proxies): kept alive for as
    /// long as the parcel is (a proxy's reference must outlive the send), local ones
    /// registered with the process when the parcel is sent.
    pub(crate) keep: Vec<SpIBinder>,
    /// File descriptors this parcel owns (dups of written ones, received ones).
    fds: Vec<OwnedFd>,
    /// The process a received parcel came through (to turn handles into proxies).
    pub(crate) ps: Option<Arc<ProcessState>>,
}

impl std::fmt::Debug for Parcel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Parcel(size={}, pos={}, objects={})", self.data.len(), self.pos, self.objects.len())
    }
}

impl Parcel {
    pub fn new() -> Self {
        Self::default()
    }

    /// A parcel over received bytes (tests, or data from a socket).
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Parcel { data, ..Default::default() }
    }

    /// A parcel as the driver delivered it. Takes ownership of the descriptors in it.
    pub(crate) fn from_transaction(
        data: Vec<u8>,
        objects: Vec<usize>,
        ps: Arc<ProcessState>,
    ) -> Self {
        let mut fds = Vec::new();
        for &off in &objects {
            if let Some(o) = read_flat(&data, off) {
                if o.type_ == BINDER_TYPE_FD {
                    // SAFETY: the driver installed this descriptor in our process for us.
                    fds.push(unsafe { OwnedFd::from_raw_fd(o.binder as i32) });
                }
            }
        }
        Parcel { data, pos: 0, objects, keep: Vec::new(), fds, ps: Some(ps) }
    }

    /// `Parcel::appendFrom`: copies `len` bytes of `src` starting at `start` to the write position,
    /// with the binder/fd objects inside (object offsets re-based, descriptors dup'd, binders kept
    /// alive). Used to move a sub-range (a Bundle blob, a parcelable payload) between parcels.
    pub fn append_from(&mut self, src: &Parcel, start: usize, len: usize) -> PResult<()> {
        let end = start.checked_add(len).ok_or(BAD_VALUE)?;
        if end > src.data.len() {
            return Err(BAD_VALUE);
        }
        let base = pad4(self.pos);
        self.pos = base;
        self.ensure(len);
        self.data[base..base + len].copy_from_slice(&src.data[start..end]);
        // which of src.fds belongs to which FD object: they are in object order
        let mut fd_index = 0usize;
        for &off in &src.objects {
            let is_fd = read_flat(&src.data, off).is_some_and(|o| o.type_ == BINDER_TYPE_FD);
            let this_fd = if is_fd {
                fd_index += 1;
                Some(fd_index - 1)
            } else {
                None
            };
            if off < start || off + OBJ_SIZE > end {
                continue;
            }
            let new_off = base + (off - start);
            if let Some(i) = this_fd {
                let dup = src.fds.get(i).ok_or(BAD_VALUE)?.try_clone().map_err(|_| BAD_VALUE)?;
                let mut o = read_flat(&src.data, off).ok_or(BAD_VALUE)?;
                o.binder = dup.as_raw_fd() as u64;
                write_flat(&mut self.data[new_off..new_off + OBJ_SIZE], &o);
                self.fds.push(dup);
            }
            self.objects.push(new_off);
        }
        self.keep.extend(src.keep.iter().cloned());
        if self.ps.is_none() {
            self.ps = src.ps.clone();
        }
        self.pos = base + len;
        Ok(())
    }

    /// A copy for a call that never leaves the process (descriptors are dup'd
    /// and the copies' object records patched to match).
    pub(crate) fn clone_for_local(&self) -> Parcel {
        let mut data = self.data.clone();
        let mut fds = Vec::new();
        let mut it = self.fds.iter();
        for &off in &self.objects {
            if let Some(mut o) = read_flat(&data, off) {
                if o.type_ == BINDER_TYPE_FD {
                    if let Some(orig) = it.next() {
                        if let Ok(dup) = orig.try_clone() {
                            o.binder = dup.as_raw_fd() as u64;
                            write_flat(&mut data[off..off + OBJ_SIZE], &o);
                            fds.push(dup);
                        }
                    }
                }
            }
        }
        Parcel {
            data,
            pos: 0,
            objects: self.objects.clone(),
            keep: self.keep.clone(),
            fds,
            ps: self.ps.clone(),
        }
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }
    pub fn data_size(&self) -> usize {
        self.data.len()
    }
    pub fn data_position(&self) -> usize {
        self.pos
    }
    pub fn data_avail(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    pub fn set_data_position(&mut self, pos: usize) -> PResult<()> {
        if pos > self.data.len() {
            return Err(BAD_VALUE);
        }
        self.pos = pos;
        Ok(())
    }
    pub fn rewind(&mut self) {
        self.pos = 0;
    }
    /// Data offset of the last binder/fd object (a trailing `IntentSender` can be found without parsing what precedes it,
    /// e.g. a `Bitmap` whose blob layout is the framework's business).
    pub fn last_object_offset(&self) -> Option<usize> {
        self.objects.last().copied()
    }
    pub(crate) fn objects(&self) -> &[usize] {
        &self.objects
    }
    /// Number of binder/fd objects in the parcel (the length of the offsets array).
    pub fn object_count(&self) -> usize {
        self.objects.len()
    }
    /// Whether the parcel carries any binder object (handles or local nodes; null binders are
    /// plain data and don't count).
    pub fn has_binders(&self) -> bool {
        self.objects.iter().any(|&o| {
            read_flat(&self.data, o).is_some_and(|f| {
                matches!(
                    f.type_,
                    BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER | BINDER_TYPE_HANDLE | BINDER_TYPE_WEAK_HANDLE
                )
            })
        })
    }
    pub fn has_file_descriptors(&self) -> bool {
        !self.fds.is_empty()
    }

    pub fn hex(&self) -> String {
        let mut s = String::new();
        for (i, c) in self.data.chunks(4).enumerate() {
            if i > 0 {
                s.push(' ');
            }
            for b in c {
                s.push_str(&format!("{b:02x}"));
            }
        }
        s
    }

    // ---- writing -----------------------------------------------------------

    fn ensure(&mut self, n: usize) {
        let need = self.pos + n;
        if self.data.len() < need {
            self.data.resize(need, 0);
        }
    }

    /// Writes raw bytes at the position, zero padded to 4.
    pub fn write_bytes_padded(&mut self, b: &[u8]) {
        let padded = pad4(b.len());
        self.ensure(padded);
        self.data[self.pos..self.pos + b.len()].copy_from_slice(b);
        for x in &mut self.data[self.pos + b.len()..self.pos + padded] {
            *x = 0;
        }
        self.pos += padded;
    }

    pub fn write_i32(&mut self, v: i32) {
        self.ensure(4);
        self.data[self.pos..self.pos + 4].copy_from_slice(&v.to_le_bytes());
        self.pos += 4;
    }
    pub fn write_u32(&mut self, v: u32) {
        self.write_i32(v as i32);
    }
    pub fn write_i64(&mut self, v: i64) {
        self.ensure(8);
        self.data[self.pos..self.pos + 8].copy_from_slice(&v.to_le_bytes());
        self.pos += 8;
    }
    pub fn write_u64(&mut self, v: u64) {
        self.write_i64(v as i64);
    }
    pub fn write_f32(&mut self, v: f32) {
        self.write_i32(v.to_bits() as i32);
    }
    pub fn write_f64(&mut self, v: f64) {
        self.write_i64(v.to_bits() as i64);
    }
    pub fn write_bool(&mut self, v: bool) {
        self.write_i32(v as i32);
    }
    /// A `byte` / `char`: an int32 on the wire.
    pub fn write_i8(&mut self, v: i8) {
        self.write_i32(v as i32);
    }

    /// A String16: int32 length in UTF-16 units (-1 for null), the units, a NUL.
    pub fn write_string16(&mut self, s: Option<&str>) {
        match s {
            None => self.write_i32(-1),
            Some(s) => {
                let units: Vec<u16> = s.encode_utf16().collect();
                self.write_i32(units.len() as i32);
                let mut bytes = Vec::with_capacity((units.len() + 1) * 2);
                for u in &units {
                    bytes.extend_from_slice(&u.to_le_bytes());
                }
                bytes.extend_from_slice(&[0, 0]);
                self.write_bytes_padded(&bytes);
            }
        }
    }
    /// A non-null String16.
    pub fn write_str16(&mut self, s: &str) {
        self.write_string16(Some(s));
    }

    /// `Parcel.writeString8`: int32 *byte* length (-1 = null), UTF-8 bytes, NUL, padded to 4.
    /// Not the String16 of `writeString`; used by ApplicationInfo-family parcelables.
    pub fn write_string8(&mut self, s: Option<&str>) {
        match s {
            None => self.write_i32(-1),
            Some(s) => {
                self.write_i32(s.len() as i32);
                let mut b = Vec::with_capacity(s.len() + 1);
                b.extend_from_slice(s.as_bytes());
                b.push(0);
                self.write_bytes_padded(&b);
            }
        }
    }

    /// `Parcel.readString8`.
    pub fn read_string8(&mut self) -> PResult<Option<String>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        let len = len as usize;
        let n = len.checked_add(1).ok_or(BAD_VALUE)?;
        let padded = pad4(n);
        if self.pos + padded > self.data.len() {
            return Err(NOT_ENOUGH_DATA);
        }
        let raw = &self.data[self.pos..self.pos + n];
        if raw[len] != 0 {
            return Err(BAD_VALUE);
        }
        let s = String::from_utf8_lossy(&raw[..len]).into_owned();
        self.pos += padded;
        Ok(Some(s))
    }

    /// `Parcel.writeString8Array`: int32 N (-1 null) then N String8.
    pub fn write_string8_array(&mut self, v: Option<&[Option<String>]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for s in v {
                    self.write_string8(s.as_deref());
                }
            }
        }
    }

    /// `Parcel.createString8Array`.
    pub fn read_string8_array(&mut self) -> PResult<Option<Vec<Option<String>>>> {
        let n = self.read_i32()?;
        if n < 0 {
            return Ok(None);
        }
        if (n as usize) > self.data_avail() / 4 + 1 {
            return Err(BAD_VALUE);
        }
        (0..n).map(|_| self.read_string8()).collect::<PResult<Vec<_>>>().map(Some)
    }

    /// `byte[]`: int32 length (-1 null) then the bytes, padded.
    pub fn write_byte_array(&mut self, b: Option<&[u8]>) {
        match b {
            None => self.write_i32(-1),
            Some(b) => {
                self.write_i32(b.len() as i32);
                self.write_bytes_padded(b);
            }
        }
    }
    pub fn write_i32_array(&mut self, v: Option<&[i32]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for x in v {
                    self.write_i32(*x);
                }
            }
        }
    }
    pub fn write_i64_array(&mut self, v: Option<&[i64]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for x in v {
                    self.write_i64(*x);
                }
            }
        }
    }
    pub fn write_string_array(&mut self, v: Option<&[Option<String>]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for s in v {
                    self.write_string16(s.as_deref());
                }
            }
        }
    }

    /// Starts a length-prefixed AIDL parcelable; returns its start for `end_parcelable`.
    pub fn begin_parcelable(&mut self) -> usize {
        let start = self.pos;
        self.write_i32(0);
        start
    }
    /// Patches the size of the parcelable begun at `start` (bytes since, including the size).
    pub fn end_parcelable(&mut self, start: usize) {
        let end = self.pos;
        self.pos = start;
        self.write_i32((end - start) as i32);
        self.pos = end;
    }

    /// The header of every request: policy, work source, 'SYST', the descriptor.
    pub fn write_interface_token(&mut self, descriptor: &str) {
        self.write_i32(STRICT_MODE_PENALTY_GATHER);
        self.write_i32(UNSET_WORK_SOURCE);
        self.write_i32(INTERFACE_HEADER);
        self.write_str16(descriptor);
    }

    pub fn write_no_exception(&mut self) {
        Status::write_ok(self);
    }

    pub fn write_strong_binder(&mut self, b: Option<&SpIBinder>) {
        self.pos = pad4(self.pos);
        self.ensure(OBJ_SIZE);
        // libbinder's finishFlattenBinder: an int32 stability word follows every binder object
        // (null: UNDECLARED, local: the object's level, remote: the proxy's, marked with the
        // local level (SYSTEM) when still undeclared).
        let stability: i32;
        let obj = match b {
            None => {
                stability = crate::binder::STABILITY_UNDECLARED;
                FlatBinderObject {
                    type_: BINDER_TYPE_BINDER,
                    flags: BINDER_FLAT_FLAGS,
                    binder: 0,
                    cookie: 0,
                }
            }
            Some(b @ SpIBinder::Local(l)) => {
                let id = crate::binder::local_id(l);
                stability = l.stability();
                self.keep.push(b.clone());
                FlatBinderObject {
                    type_: BINDER_TYPE_BINDER,
                    flags: BINDER_FLAT_FLAGS,
                    binder: id,
                    cookie: id,
                }
            }
            Some(b @ SpIBinder::Remote(p)) => {
                if self.ps.is_none() {
                    self.ps = Some(p.process().clone());
                }
                self.keep.push(b.clone());
                stability = p.mark_stability();
                FlatBinderObject {
                    type_: BINDER_TYPE_HANDLE,
                    flags: BINDER_FLAT_FLAGS,
                    binder: p.handle() as u64,
                    cookie: 0,
                }
            }
        };
        // libbinder (Parcel::writeObject) lists an object in the offsets array only when its
        // `binder` is non-zero: a null binder is plain data, which the driver must not translate
        // (it would turn it into a handle to a node with ptr 0).
        if obj.binder != 0 || obj.type_ == BINDER_TYPE_HANDLE {
            self.objects.push(self.pos);
        }
        write_flat(&mut self.data[self.pos..self.pos + OBJ_SIZE], &obj);
        self.pos += OBJ_SIZE;
        self.write_i32(stability);
    }

    /// Writes a file descriptor (a dup is kept in the parcel until it is dropped).
    pub fn write_file_descriptor(&mut self, fd: BorrowedFd<'_>) -> PResult<()> {
        let dup = fd.try_clone_to_owned().map_err(|_| BAD_VALUE)?;
        self.pos = pad4(self.pos);
        self.ensure(OBJ_SIZE);
        let obj = FlatBinderObject {
            type_: BINDER_TYPE_FD,
            flags: BINDER_FLAT_FLAGS,
            binder: dup.as_raw_fd() as u64,
            cookie: 1,
        };
        self.objects.push(self.pos);
        write_flat(&mut self.data[self.pos..self.pos + OBJ_SIZE], &obj);
        self.pos += OBJ_SIZE;
        self.fds.push(dup);
        Ok(())
    }

    /// Writes a flat binder object with exactly these fields (tests, protocol experiments).
    #[doc(hidden)]
    pub fn write_flat_object_raw(&mut self, type_: u32, flags: u32, binder: u64, cookie: u64) {
        self.pos = pad4(self.pos);
        self.ensure(OBJ_SIZE);
        self.objects.push(self.pos);
        write_flat(
            &mut self.data[self.pos..self.pos + OBJ_SIZE],
            &FlatBinderObject { type_, flags, binder, cookie },
        );
        self.pos += OBJ_SIZE;
    }

    // ---- reading -----------------------------------------------------------

    fn take(&mut self, n: usize) -> PResult<&[u8]> {
        if self.pos + n > self.data.len() {
            return Err(NOT_ENOUGH_DATA);
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn read_i32(&mut self) -> PResult<i32> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn read_u32(&mut self) -> PResult<u32> {
        Ok(self.read_i32()? as u32)
    }
    pub fn read_i64(&mut self) -> PResult<i64> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn read_u64(&mut self) -> PResult<u64> {
        Ok(self.read_i64()? as u64)
    }
    pub fn read_f32(&mut self) -> PResult<f32> {
        Ok(f32::from_bits(self.read_i32()? as u32))
    }
    pub fn read_f64(&mut self) -> PResult<f64> {
        Ok(f64::from_bits(self.read_i64()? as u64))
    }
    pub fn read_bool(&mut self) -> PResult<bool> {
        Ok(self.read_i32()? != 0)
    }
    pub fn read_i8(&mut self) -> PResult<i8> {
        Ok(self.read_i32()? as i8)
    }

    pub fn read_string16(&mut self) -> PResult<Option<String>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        let len = len as usize;
        let n = len.checked_mul(2).and_then(|x| x.checked_add(2)).ok_or(BAD_VALUE)?;
        let padded = pad4(n);
        if self.pos + padded > self.data.len() {
            return Err(NOT_ENOUGH_DATA);
        }
        let raw = &self.data[self.pos..self.pos + len * 2];
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        self.pos += padded;
        Ok(Some(String::from_utf16_lossy(&units)))
    }
    /// A String16 that must not be null (null reads as empty).
    pub fn read_str16(&mut self) -> PResult<String> {
        Ok(self.read_string16()?.unwrap_or_default())
    }

    pub fn read_byte_array(&mut self) -> PResult<Option<Vec<u8>>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        let len = len as usize;
        if self.pos + pad4(len) > self.data.len() {
            return Err(NOT_ENOUGH_DATA);
        }
        let v = self.data[self.pos..self.pos + len].to_vec();
        self.pos += pad4(len);
        Ok(Some(v))
    }
    pub fn read_i32_array(&mut self) -> PResult<Option<Vec<i32>>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if (len as usize) * 4 > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        (0..len).map(|_| self.read_i32()).collect::<PResult<Vec<_>>>().map(Some)
    }
    pub fn read_i64_array(&mut self) -> PResult<Option<Vec<i64>>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if (len as usize) * 8 > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        (0..len).map(|_| self.read_i64()).collect::<PResult<Vec<_>>>().map(Some)
    }
    pub fn read_string_array(&mut self) -> PResult<Option<Vec<Option<String>>>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if (len as usize) * 4 > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        (0..len).map(|_| self.read_string16()).collect::<PResult<Vec<_>>>().map(Some)
    }

    /// Reads the size of a length-prefixed parcelable; returns the position
    /// where it ends (to `skip_to`). `None` for a size of 0 or less (a null).
    pub fn read_parcelable_end(&mut self) -> PResult<Option<usize>> {
        let start = self.pos;
        let size = self.read_i32()?;
        if size <= 0 {
            return Ok(None);
        }
        let end = start.checked_add(size as usize).ok_or(BAD_VALUE)?;
        if end > self.data.len() || end < start + 4 {
            return Err(BAD_VALUE);
        }
        Ok(Some(end))
    }
    pub fn skip_to(&mut self, end: usize) -> PResult<()> {
        self.set_data_position(end)
    }

    /// Verifies the header of a request and that it is for `descriptor`.
    pub fn enforce_interface(&mut self, descriptor: &str) -> bool {
        let start = self.pos;
        let ok = (|| -> PResult<bool> {
            let _policy = self.read_i32()?;
            let _work_source = self.read_i32()?;
            let header = self.read_i32()?;
            if header != INTERFACE_HEADER {
                return Ok(false);
            }
            Ok(self.read_string16()?.as_deref() == Some(descriptor))
        })()
        .unwrap_or(false);
        if !ok {
            self.pos = start;
        }
        ok
    }

    /// Reads the interface header without checking it; returns the descriptor.
    pub fn read_interface_token(&mut self) -> PResult<String> {
        let _policy = self.read_i32()?;
        let _work_source = self.read_i32()?;
        let header = self.read_i32()?;
        if header != INTERFACE_HEADER {
            return Err(BAD_TYPE);
        }
        self.read_str16()
    }

    pub fn read_strong_binder(&mut self) -> PResult<Option<SpIBinder>> {
        self.pos = pad4(self.pos);
        let off = self.pos;
        let o = read_flat(&self.data, off).ok_or(NOT_ENOUGH_DATA)?;
        // A null binder is not in the object list (see write_strong_binder).
        if matches!(o.type_, BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER)
            && o.binder == 0
            && o.cookie == 0
        {
            self.pos += OBJ_SIZE;
            let _stability = self.read_i32()?; // UNDECLARED
            return Ok(None);
        }
        if self.objects.binary_search(&off).is_err() {
            return Err(BAD_TYPE);
        }
        self.pos += OBJ_SIZE;
        // libbinder's finishUnflattenBinder: the stability word after the object.
        let stability = self.read_i32()?;
        match o.type_ {
            BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER => {
                if let Some(l) = self.keep.iter().find(|b| {
                    matches!(b, SpIBinder::Local(l) if crate::binder::local_id(l) == o.binder)
                }) {
                    return Ok(Some(l.clone()));
                }
                let ps = self.ps.as_ref().ok_or(NO_INIT)?;
                ps.local_by_id(o.binder).map(|l| Some(SpIBinder::Local(l))).ok_or(BAD_TYPE)
            }
            BINDER_TYPE_HANDLE | BINDER_TYPE_WEAK_HANDLE => {
                let ps = self.ps.as_ref().ok_or(NO_INIT)?;
                let proxy = ps.proxy_for_handle(o.binder as u32);
                proxy.set_stability(stability);
                Ok(Some(SpIBinder::Remote(proxy)))
            }
            _ => Err(BAD_TYPE),
        }
    }

    /// Reads a file descriptor; the parcel keeps its own copy open until dropped.
    pub fn read_file_descriptor(&mut self) -> PResult<OwnedFd> {
        self.pos = pad4(self.pos);
        let off = self.pos;
        if self.objects.binary_search(&off).is_err() {
            return Err(BAD_TYPE);
        }
        let o = read_flat(&self.data, off).ok_or(NOT_ENOUGH_DATA)?;
        if o.type_ != BINDER_TYPE_FD {
            return Err(BAD_TYPE);
        }
        self.pos += OBJ_SIZE;
        // SAFETY: the descriptor is owned by `self.fds`; we only borrow it to dup.
        let b = unsafe { BorrowedFd::borrow_raw(o.binder as i32) };
        b.try_clone_to_owned().map_err(|_| BAD_VALUE)
    }

    // ==== BEGIN additions for parcel_edit.rs (crate rbtap's worker; the lead owns everything else) ====
    /// The descriptors the parcel owns, in object-list order (one per `BINDER_TYPE_FD` object).
    pub(crate) fn edit_fds(&self) -> &[OwnedFd] {
        &self.fds
    }
    /// Assembles a parcel from parts (position 0).
    pub(crate) fn edit_from_parts(
        data: Vec<u8>,
        objects: Vec<usize>,
        fds: Vec<OwnedFd>,
        keep: Vec<SpIBinder>,
        ps: Option<Arc<ProcessState>>,
    ) -> Parcel {
        Parcel { data, pos: 0, objects, keep, fds, ps }
    }
    // ==== END additions for parcel_edit.rs ====
}

fn write_flat(dst: &mut [u8], o: &FlatBinderObject) {
    dst[0..4].copy_from_slice(&o.type_.to_le_bytes());
    dst[4..8].copy_from_slice(&o.flags.to_le_bytes());
    dst[8..16].copy_from_slice(&o.binder.to_le_bytes());
    dst[16..24].copy_from_slice(&o.cookie.to_le_bytes());
}

pub(crate) fn read_flat(data: &[u8], off: usize) -> Option<FlatBinderObject> {
    let b = data.get(off..off + OBJ_SIZE)?;
    Some(FlatBinderObject {
        type_: u32::from_le_bytes(b[0..4].try_into().unwrap()),
        flags: u32::from_le_bytes(b[4..8].try_into().unwrap()),
        binder: u64::from_le_bytes(b[8..16].try_into().unwrap()),
        cookie: u64::from_le_bytes(b[16..24].try_into().unwrap()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string16_wire_format() {
        let mut p = Parcel::new();
        p.write_str16("ab");
        assert_eq!(p.data(), &[2, 0, 0, 0, b'a', 0, b'b', 0, 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("ab"));
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn string16_odd_length_pads() {
        let mut p = Parcel::new();
        p.write_str16("abc");
        // len=3 -> (3+1)*2 = 8 bytes of chars, already aligned
        assert_eq!(p.data_size(), 4 + 8);
        let mut p = Parcel::new();
        p.write_str16("a");
        // (1+1)*2 = 4
        assert_eq!(p.data_size(), 4 + 4);
    }

    #[test]
    fn append_from_copies_a_range_with_its_binders() {
        let svc = SpIBinder::Local(std::sync::Arc::new(crate::binder::FnService {
            descriptor: "x".into(),
            f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0,
        }));
        let mut src = Parcel::new();
        src.write_i32(7);
        let start = src.data_position();
        src.write_str16("hi");
        src.write_strong_binder(Some(&svc));
        let len = src.data_position() - start;
        let mut dst = Parcel::new();
        dst.write_i32(1);
        dst.append_from(&src, start, len).unwrap();
        assert_eq!(dst.data_size(), 4 + len);
        assert_eq!(dst.objects(), &[4 + (len - 28)], "object offset re-based");
        dst.set_data_position(4).unwrap();
        assert_eq!(dst.read_str16().unwrap(), "hi");
        assert!(dst.read_strong_binder().unwrap().unwrap().ptr_eq(&svc));
        assert!(src.append_from(&dst, 0, 10_000).is_err());
    }

    #[test]
    fn object_accessors() {
        let mut p = Parcel::new();
        assert_eq!(p.object_count(), 0);
        assert!(!p.has_binders());
        p.write_strong_binder(None);
        assert!(!p.has_binders(), "a null binder is data");
        let svc = SpIBinder::Local(std::sync::Arc::new(crate::binder::FnService {
            descriptor: "x".into(),
            f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0,
        }));
        p.write_strong_binder(Some(&svc));
        assert_eq!(p.object_count(), 1);
        assert!(p.has_binders());
    }

    #[test]
    fn string8_wire_format() {
        let mut p = Parcel::new();
        p.write_string8(Some("héy"));
        p.write_string8(None);
        // "héy" is 4 UTF-8 bytes: length 4, bytes, NUL, padded to 8
        assert_eq!(&p.data()[..4], &[4, 0, 0, 0]);
        assert_eq!(&p.data()[4..12], &[b'h', 0xc3, 0xa9, b'y', 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(p.read_string8().unwrap().as_deref(), Some("héy"));
        assert_eq!(p.read_string8().unwrap(), None);
        let mut p = Parcel::new();
        p.write_string8_array(Some(&[Some("a".into()), None, Some("bc".into())]));
        p.rewind();
        assert_eq!(
            p.read_string8_array().unwrap(),
            Some(vec![Some("a".into()), None, Some("bc".into())])
        );
    }

    #[test]
    fn null_and_empty_strings() {
        let mut p = Parcel::new();
        p.write_string16(None);
        p.write_str16("");
        assert_eq!(p.data(), &[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(p.read_string16().unwrap(), None);
        assert_eq!(p.read_string16().unwrap().as_deref(), Some(""));
    }

    #[test]
    fn non_bmp_and_unicode() {
        let s = "héllo 😀 世界";
        let mut p = Parcel::new();
        p.write_str16(s);
        p.rewind();
        assert_eq!(p.read_string16().unwrap().as_deref(), Some(s));
    }

    #[test]
    fn interface_token_roundtrip_and_layout() {
        let mut p = Parcel::new();
        p.write_interface_token("android.os.IServiceManager");
        assert_eq!(&p.data()[0..4], &i32::MIN.to_le_bytes());
        assert_eq!(&p.data()[4..8], &(-1i32).to_le_bytes());
        assert_eq!(&p.data()[8..12], b"TSYS"); // 0x53595354 little endian
        p.rewind();
        assert!(!p.enforce_interface("android.os.Other"));
        assert_eq!(p.data_position(), 0, "a failed check does not consume the header");
        assert!(p.enforce_interface("android.os.IServiceManager"));
    }

    #[test]
    fn handler_transport_error_is_the_transaction_status_never_a_header() {
        // a handler that read past its arguments (wrong AIDL signature) must fail the transaction loudly, not write -129
        let mut reply = Parcel::new();
        let st = Status::Transport(crate::status::NOT_ENOUGH_DATA).into_reply(&mut reply, false);
        assert_eq!(st, crate::status::NOT_ENOUGH_DATA);
        assert_eq!(reply.data_size(), 0);
        // exceptions still go in the reply, and the transaction succeeds
        let st = Status::illegal_argument("x").into_reply(&mut reply, false);
        assert_eq!(st, crate::status::OK);
        reply.rewind();
        assert_eq!(Status::read_header(&mut reply), Err(Status::illegal_argument("x")));
    }

    #[test]
    fn exception_header_roundtrip() {
        let mut p = Parcel::new();
        Status::illegal_argument("bad").write_header(&mut p);
        p.rewind();
        assert_eq!(Status::read_header(&mut p), Err(Status::illegal_argument("bad")));

        let mut p = Parcel::new();
        Status::service_specific(42, "x").write_header(&mut p);
        p.rewind();
        assert_eq!(Status::read_header(&mut p), Err(Status::service_specific(42, "x")));

        let mut p = Parcel::new();
        p.write_no_exception();
        p.write_i32(7);
        p.rewind();
        Status::read_header(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 7);
    }

    #[test]
    fn strict_mode_reply_header_is_skipped_and_no_code_follows() {
        // Parcel.writeNoException with gathered StrictMode violations writes
        // EX_HAS_STRICTMODE_REPLY_HEADER, a size counted from itself, the violations, and then
        // the return value directly (no 0 code): Parcel.readExceptionCode returns 0 after it.
        let mut p = Parcel::new();
        p.write_i32(EX_HAS_REPLY_HEADER);
        p.write_i32(12); // 4 (size) + 8 of payload
        p.write_i64(0x1122);
        p.write_i32(99);
        p.rewind();
        Status::read_header(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 99);
    }

    #[test]
    fn noted_appops_header_then_normal_reply() {
        // AppOpsManager.prefixParcelWithAppOpsIfNeeded: -127, size (from itself), count, then per
        // attribution: String16 tag + BITMASK_LEN(3) longs; then the usual header.
        let mut p = Parcel::new();
        p.write_i32(EX_HAS_NOTED_APPOPS_REPLY_HEADER);
        let s = p.begin_parcelable();
        p.write_i32(1);
        p.write_string16(Some("tag"));
        p.write_i64(5);
        p.write_i64(0);
        p.write_i64(0);
        p.end_parcelable(s);
        p.write_i32(0); // EX_NONE
        p.write_i32(42);
        p.rewind();
        Status::read_header(&mut p).unwrap();
        assert_eq!(p.read_i32().unwrap(), 42);
        // and in front of an exception
        let mut p = Parcel::new();
        p.write_i32(EX_HAS_NOTED_APPOPS_REPLY_HEADER);
        let s = p.begin_parcelable();
        p.write_i32(0);
        p.end_parcelable(s);
        Status::illegal_argument("x").write_header(&mut p);
        p.rewind();
        assert_eq!(Status::read_header(&mut p), Err(Status::illegal_argument("x")));
    }

    #[test]
    fn arrays_and_parcelable_size() {
        let mut p = Parcel::new();
        p.write_byte_array(Some(&[1, 2, 3]));
        p.write_i32_array(Some(&[5, 6]));
        p.write_string_array(Some(&[Some("a".into()), None]));
        let s = p.begin_parcelable();
        p.write_i32(11);
        p.write_i64(12);
        p.end_parcelable(s);
        p.rewind();
        assert_eq!(p.read_byte_array().unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(p.read_i32_array().unwrap(), Some(vec![5, 6]));
        assert_eq!(p.read_string_array().unwrap(), Some(vec![Some("a".into()), None]));
        let end = p.read_parcelable_end().unwrap().unwrap();
        assert_eq!(p.read_i32().unwrap(), 11);
        assert_eq!(p.read_i64().unwrap(), 12);
        assert_eq!(p.data_position(), end);
    }

    #[test]
    fn truncated_reads_fail_cleanly() {
        let mut p = Parcel::from_bytes(vec![5, 0, 0, 0, b'a', 0]);
        assert_eq!(p.read_string16(), Err(NOT_ENOUGH_DATA));
        let mut p = Parcel::from_bytes(vec![1, 2]);
        assert_eq!(p.read_i32(), Err(NOT_ENOUGH_DATA));
        let mut p = Parcel::from_bytes(vec![0xff, 0xff, 0xff, 0x7f]);
        assert!(p.read_i32_array().is_err());
    }
}
