//! One bionic `prop_area` file: the shared-memory trie that holds the properties of one SELinux
//! context (or, for `properties_serial`, nothing but the global serial).
//!
//! Layout (bionic `libc/system_properties/include/system_properties/prop_area.h`, Android 16 QPR2):
//!
//! ```text
//! file (PA_SIZE = 128 KiB)
//!   0   u32 bytes_used          (writer only; includes the root node + dirty backup area)
//!   4   u32 serial              (atomic; the "global serial" when this is properties_serial)
//!   8   u32 magic               0x504f5250 ("PROP")
//!  12   u32 version             0xfc6ed0ab
//!  16   u32 reserved[28]
//! 128   data[]                  offsets below are relative to here
//!   0   prop_trie_node root     {namelen, prop, left, right, children} = 20 bytes
//!  20   dirty backup area       92 bytes (PROP_VALUE_MAX), shared by every property of the area
//! 112   first allocation
//!
//! prop_trie_node: u32 namelen | u32 prop | u32 left | u32 right | u32 children | name[namelen] NUL
//! prop_info (96 bytes + name): u32 serial | value[92] (or long: error_message[56] + u32 offset) | name NUL
//! ```
//!
//! Every allocation is rounded up to 4 bytes. The writer is single threaded (init); readers are
//! lock free and read through the serial protocol of [`AreaMap::read_value`].

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::time::Duration;

use crate::PropError;

/// `PROP_VALUE_MAX`: a value must be shorter than this (except `ro.*`, which may be long).
pub const PROP_VALUE_MAX: usize = 92;
/// `PA_SIZE` (no `LARGE_SYSTEM_PROPERTY_NODE`).
pub const PA_SIZE: usize = 128 * 1024;
/// `PROP_AREA_MAGIC` (prop_area.cpp). Note: "PROP" little endian, not "PROT".
pub const PROP_AREA_MAGIC: u32 = 0x504f_5250;
/// `PROP_AREA_VERSION` (prop_area.cpp).
pub const PROP_AREA_VERSION: u32 = 0xfc6e_d0ab;
/// `sizeof(prop_area)`: 4 words + `reserved[28]`.
pub const HEADER_SIZE: usize = 128;
/// `sizeof(prop_trie_node)` (without the name).
pub const NODE_SIZE: usize = 20;
/// `sizeof(prop_info)` (without the name).
pub const INFO_SIZE: usize = 96;
/// `prop_info::kLongFlag`.
pub const LONG_FLAG: u32 = 1 << 16;
/// Offset of the `uint32 offset` inside `prop_info` for long values (4 + 56).
const LONG_OFFSET_FIELD: usize = 4 + 56;
/// `kLongLegacyError`: what a legacy `__system_property_get` sees instead of a long value.
pub const LONG_LEGACY_ERROR: &[u8] = b"Must use __system_property_read_callback() to read";

const OFF_BYTES_USED: usize = 0;
const OFF_SERIAL: usize = 4;
const OFF_MAGIC: usize = 8;
const OFF_VERSION: usize = 12;

// Field offsets inside prop_trie_node.
const N_NAMELEN: usize = 0;
const N_PROP: usize = 4;
const N_LEFT: usize = 8;
const N_RIGHT: usize = 12;
const N_CHILDREN: usize = 16;

/// Handle of a `prop_info` inside one area (its offset from `data[]`). Only valid for the area it
/// came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropRef(pub u32);

/// A mapped property area file.
pub struct AreaMap {
    ptr: *mut u8,
    len: usize,
    writable: bool,
}

// SAFETY: the mapping is plain shared memory; all concurrent access goes through atomics or the
// seqlock-like protocol below, and mutation is restricted to the single writer (`&mut` methods of
// the wrappers in `props.rs`).
unsafe impl Send for AreaMap {}
unsafe impl Sync for AreaMap {}

impl Drop for AreaMap {
    fn drop(&mut self) {
        // SAFETY: ptr/len came from a successful mmap.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

fn cpath(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn open_fd(path: &Path, flags: i32, mode: u32) -> io::Result<i32> {
    let c = cpath(path)?;
    // SAFETY: valid NUL terminated path.
    let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW, mode) };
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(fd) }
}

impl AreaMap {
    /// `prop_area::map_prop_area_rw`: create (O_EXCL, mode 0444), size to `PA_SIZE`, map shared
    /// read/write and write an empty header.
    pub fn create(path: &Path) -> io::Result<AreaMap> {
        let fd = open_fd(path, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o444)?;
        // SAFETY: fd is a fresh owned descriptor.
        let file = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        // SAFETY: plain ftruncate on an owned fd.
        if unsafe { libc::ftruncate(file.as_raw_fd(), PA_SIZE as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let m = Self::mmap(&file, PA_SIZE, true)?;
        // Same as the prop_area constructor: bytes_used = root node + dirty backup area.
        m.word(OFF_BYTES_USED).store((NODE_SIZE + PROP_VALUE_MAX) as u32, Ordering::Relaxed);
        m.word(OFF_SERIAL).store(0, Ordering::Relaxed);
        m.word(OFF_VERSION).store(PROP_AREA_VERSION, Ordering::Relaxed);
        // Publish the magic last: a reader that races with creation sees either 0 or a full header.
        m.word(OFF_MAGIC).store(PROP_AREA_MAGIC, Ordering::Release);
        Ok(m)
    }

    /// Map an existing area read-only (what bionic's `map_prop_area` does, minus the root-owner
    /// check which is the caller's business).
    pub fn open_ro(path: &Path) -> io::Result<AreaMap> {
        Self::open_existing(path, false)
    }

    /// Re-attach as the writer to an area created earlier (init restart, CLI tools). There must
    /// be only one writer at a time.
    pub fn open_rw(path: &Path) -> io::Result<AreaMap> {
        Self::open_existing(path, true)
    }

    fn open_existing(path: &Path, writable: bool) -> io::Result<AreaMap> {
        let fd = open_fd(path, if writable { libc::O_RDWR } else { libc::O_RDONLY }, 0)?;
        // SAFETY: fd is a fresh owned descriptor.
        let file = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let size = file.metadata()?.len() as usize;
        // (bionic only needs sizeof(prop_area); the root node and the dirty backup slot must also
        // fit for the reader's bounds-free fast paths below to be safe)
        if size < HEADER_SIZE + NODE_SIZE + PROP_VALUE_MAX {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "property area too small"));
        }
        let m = Self::mmap(&file, size, writable)?;
        if m.word(OFF_MAGIC).load(Ordering::Acquire) != PROP_AREA_MAGIC
            || m.word(OFF_VERSION).load(Ordering::Relaxed) != PROP_AREA_VERSION
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad property area magic/version"));
        }
        Ok(m)
    }

    fn mmap(file: &File, len: usize, writable: bool) -> io::Result<AreaMap> {
        let prot = if writable { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
        // SAFETY: mapping an fd we own; the result is checked.
        let p = unsafe {
            libc::mmap(ptr::null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0)
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(AreaMap { ptr: p.cast(), len, writable })
    }

    /// Size of the mapping.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    fn data_size(&self) -> usize {
        self.len - HEADER_SIZE
    }

    /// Atomic word at an absolute byte offset (must be 4-aligned and inside the mapping; only
    /// called with constants or checked offsets).
    fn word(&self, abs: usize) -> &AtomicU32 {
        assert!(abs % 4 == 0 && abs + 4 <= self.len);
        // SAFETY: in bounds, 4-aligned (mmap is page aligned), and AtomicU32 has the layout of u32.
        unsafe { &*(self.ptr.add(abs) as *const AtomicU32) }
    }

    /// Atomic word at a data offset; `None` if it does not fit.
    fn dword(&self, off: u32, field: usize) -> Option<&AtomicU32> {
        let abs = (off as usize).checked_add(field)?.checked_add(HEADER_SIZE)?;
        if abs % 4 != 0 || abs + 4 > self.len {
            return None;
        }
        Some(self.word(abs))
    }

    /// The area serial (`prop_area::serial()`).
    pub fn serial(&self) -> &AtomicU32 {
        self.word(OFF_SERIAL)
    }

    pub fn bytes_used(&self) -> u32 {
        self.word(OFF_BYTES_USED).load(Ordering::Relaxed)
    }

    /// Byte slice of immutable (publish-once) data at a data offset.
    fn bytes(&self, off: usize, n: usize) -> Option<&[u8]> {
        let abs = off.checked_add(HEADER_SIZE)?;
        if abs.checked_add(n)? > self.len {
            return None;
        }
        // SAFETY: in bounds. Only used for trie node names / long values, which the writer never
        // modifies after publishing the offset that leads to them.
        Some(unsafe { std::slice::from_raw_parts(self.ptr.add(abs), n) })
    }

    /// NUL-terminated string at a data offset (excluding the NUL).
    fn cstr(&self, off: usize) -> Option<&[u8]> {
        let abs = off.checked_add(HEADER_SIZE)?;
        if abs >= self.len {
            return None;
        }
        // SAFETY: bounds checked; immutable once published.
        let all = unsafe { std::slice::from_raw_parts(self.ptr.add(abs), self.len - abs) };
        let n = all.iter().position(|&b| b == 0)?;
        Some(&all[..n])
    }

    // ---------------------------------------------------------------- trie nodes

    fn node_name(&self, node: u32) -> Option<&[u8]> {
        let namelen = self.dword(node, N_NAMELEN)?.load(Ordering::Relaxed) as usize;
        self.bytes(node as usize + NODE_SIZE, namelen)
    }

    /// Load a "pointer" field of a node (consume ordering in bionic; acquire here).
    fn link(&self, node: u32, field: usize) -> Option<u32> {
        let v = self.dword(node, field)?.load(Ordering::Acquire);
        if v == 0 { None } else { Some(v) }
    }

    /// `prop_area::find`: the `prop_info` of `name`, if any.
    pub fn find(&self, name: &[u8]) -> Option<PropRef> {
        // find_property(root, name, alloc_if_needed=false)
        let mut remaining = name;
        let mut current: u32 = 0; // root node
        let mut budget = self.len / 4;
        loop {
            let sep = remaining.iter().position(|&b| b == b'.');
            let piece = match sep {
                Some(i) => &remaining[..i],
                None => remaining,
            };
            if piece.is_empty() {
                return None;
            }
            let mut node = self.link(current, N_CHILDREN)?;
            // find_prop_trie_node: binary tree of siblings ordered by (len, bytes)
            loop {
                budget = budget.checked_sub(1)?;
                let nn = self.node_name(node)?;
                match piece.len().cmp(&nn.len()).then_with(|| piece.cmp(nn)) {
                    std::cmp::Ordering::Equal => break,
                    std::cmp::Ordering::Less => node = self.link(node, N_LEFT)?,
                    std::cmp::Ordering::Greater => node = self.link(node, N_RIGHT)?,
                }
            }
            current = node;
            match sep {
                Some(i) => remaining = &remaining[i + 1..],
                None => break,
            }
        }
        self.link(current, N_PROP).map(PropRef)
    }

    /// `prop_area::foreach`, in bionic's order (left, node's prop, children, right).
    pub fn foreach(&self, mut f: impl FnMut(PropRef)) {
        enum Task {
            Node(u32),
            Prop(u32),
        }
        let mut stack = vec![Task::Node(0)];
        let mut budget = self.len / 4;
        while let Some(t) = stack.pop() {
            match t {
                Task::Prop(n) => {
                    if let Some(p) = self.link(n, N_PROP) {
                        f(PropRef(p));
                    }
                }
                Task::Node(n) => {
                    if budget == 0 {
                        return;
                    }
                    budget -= 1;
                    if let Some(r) = self.link(n, N_RIGHT) {
                        stack.push(Task::Node(r));
                    }
                    if let Some(c) = self.link(n, N_CHILDREN) {
                        stack.push(Task::Node(c));
                    }
                    stack.push(Task::Prop(n));
                    if let Some(l) = self.link(n, N_LEFT) {
                        stack.push(Task::Node(l));
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- prop_info

    /// The property's serial word.
    pub fn info_serial(&self, p: PropRef) -> Option<&AtomicU32> {
        self.dword(p.0, 0)
    }

    /// The property's name.
    pub fn info_name(&self, p: PropRef) -> Option<&[u8]> {
        self.cstr(p.0 as usize + INFO_SIZE)
    }

    /// `prop_info::is_long`.
    pub fn is_long(&self, p: PropRef) -> bool {
        self.info_serial(p).is_some_and(|s| s.load(Ordering::Relaxed) & LONG_FLAG != 0)
    }

    /// The long value of a `kLongFlag` property.
    fn long_value(&self, p: PropRef) -> Option<&[u8]> {
        let rel = self.dword(p.0, LONG_OFFSET_FIELD)?.load(Ordering::Relaxed) as usize;
        self.cstr((p.0 as usize).checked_add(rel)?)
    }

    fn dirty_backup(&self) -> usize {
        HEADER_SIZE + NODE_SIZE
    }

    /// Copy `n` bytes of shared memory with volatile byte loads (the writer may be modifying
    /// them; the seqlock below discards torn copies).
    fn volatile_copy(&self, abs: usize, n: usize, out: &mut [u8]) {
        debug_assert!(abs + n <= self.len && n <= out.len());
        for (i, b) in out[..n].iter_mut().enumerate() {
            // SAFETY: in bounds (callers check); volatile because of the concurrent writer.
            *b = unsafe { ptr::read_volatile(self.ptr.add(abs + i)) };
        }
    }

    /// `SystemProperties::ReadCallback` + `ReadMutablePropertyValue`: a consistent
    /// `(name, value, serial)`. `ro.*` values never change so they are read directly (and may be
    /// long); other values go through the dirty-bit protocol.
    pub fn read(&self, p: PropRef) -> Option<(Vec<u8>, Vec<u8>, u32)> {
        let name = self.info_name(p)?.to_vec();
        if name.starts_with(b"ro.") {
            let serial = self.info_serial(p)?.load(Ordering::Relaxed);
            let value = if serial & LONG_FLAG != 0 {
                self.long_value(p)?.to_vec()
            } else {
                self.cstr(p.0 as usize + 4)?.to_vec()
            };
            return Some((name, value, serial));
        }
        let (value, serial) = self.read_mutable(p)?;
        Some((name, value, serial))
    }

    /// `ReadMutablePropertyValue`.
    fn read_mutable(&self, p: PropRef) -> Option<(Vec<u8>, u32)> {
        let sword = self.info_serial(p)?;
        let value_abs = HEADER_SIZE + p.0 as usize + 4;
        if value_abs + PROP_VALUE_MAX > self.len {
            return None;
        }
        let mut buf = [0u8; PROP_VALUE_MAX + 1];
        let mut new_serial = sword.load(Ordering::Acquire);
        loop {
            let serial = new_serial;
            // A valid serial never carries more than PROP_VALUE_MAX - 1 value bytes; clamp
            // instead of reading past the record on a corrupt area.
            let len = ((serial >> 24) as usize).min(PROP_VALUE_MAX - 1);
            if serial & 1 != 0 {
                // dirty: the old value is in the area's backup slot
                self.volatile_copy(self.dirty_backup(), len + 1, &mut buf);
            } else {
                self.volatile_copy(value_abs, len + 1, &mut buf);
            }
            fence(Ordering::Acquire);
            new_serial = sword.load(Ordering::Relaxed);
            if serial == new_serial {
                let end = buf[..len].iter().position(|&b| b == 0).unwrap_or(len);
                return Some((buf[..end].to_vec(), serial));
            }
            fence(Ordering::Acquire);
        }
    }

    // ---------------------------------------------------------------- writer

    fn require_writable(&self) {
        assert!(self.writable, "property area mapped read-only");
    }

    /// `prop_area::allocate_obj`.
    fn allocate(&self, size: usize) -> Option<u32> {
        let aligned = size.checked_add(3)? & !3;
        let used = self.bytes_used() as usize;
        if used.checked_add(aligned)? > self.data_size() {
            return None;
        }
        self.word(OFF_BYTES_USED).store((used + aligned) as u32, Ordering::Relaxed);
        Some(used as u32)
    }

    fn write_bytes(&self, off: usize, data: &[u8]) {
        let abs = HEADER_SIZE + off;
        assert!(abs + data.len() <= self.len);
        // SAFETY: in bounds; the region was just allocated and is not yet reachable by readers.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.add(abs), data.len()) };
    }

    fn new_node(&self, name: &[u8]) -> Option<u32> {
        let off = self.allocate(NODE_SIZE + name.len() + 1)?;
        self.dword(off, N_NAMELEN)?.store(name.len() as u32, Ordering::Relaxed);
        self.write_bytes(off as usize + NODE_SIZE, name);
        self.write_bytes(off as usize + NODE_SIZE + name.len(), &[0]);
        Some(off)
    }

    fn new_info(&self, name: &[u8], value: &[u8]) -> Option<u32> {
        let off = self.allocate(INFO_SIZE + name.len() + 1)?;
        let name_at = off as usize + INFO_SIZE;
        if value.len() >= PROP_VALUE_MAX {
            let long_off = self.allocate(value.len() + 1)?;
            self.write_bytes(long_off as usize, value);
            self.write_bytes(long_off as usize + value.len(), &[0]);
            self.write_bytes(name_at, name);
            self.write_bytes(name_at + name.len(), &[0]);
            let err = LONG_LEGACY_ERROR;
            let serial = ((err.len() as u32) << 24) | LONG_FLAG;
            self.dword(off, 0)?.store(serial, Ordering::Relaxed);
            self.write_bytes(off as usize + 4, err);
            // (the byte after the message is already 0: fresh zeroed memory)
            // offset is relative to the prop_info, not to data[]
            self.dword(off, LONG_OFFSET_FIELD)?.store(long_off - off, Ordering::Relaxed);
        } else {
            self.write_bytes(name_at, name);
            self.write_bytes(name_at + name.len(), &[0]);
            self.dword(off, 0)?.store((value.len() as u32) << 24, Ordering::Relaxed);
            self.write_bytes(off as usize + 4, value);
        }
        Some(off)
    }

    /// `prop_area::add` (find_property with `alloc_if_needed`): creates the trie path and the
    /// `prop_info`. Returns the existing property untouched if there is one (as bionic does).
    /// Single writer only.
    pub fn add(&self, name: &[u8], value: &[u8]) -> Result<PropRef, PropError> {
        self.require_writable();
        let mut remaining = name;
        let mut current: u32 = 0;
        loop {
            let sep = remaining.iter().position(|&b| b == b'.');
            let piece = match sep {
                Some(i) => &remaining[..i],
                None => remaining,
            };
            if piece.is_empty() {
                return Err(PropError::InvalidName);
            }
            let child_field = self.dword(current, N_CHILDREN).ok_or(PropError::Corrupt)?;
            let mut node = match self.link(current, N_CHILDREN) {
                Some(n) => n,
                None => {
                    let n = self.new_node(piece).ok_or(PropError::NoSpace)?;
                    child_field.store(n, Ordering::Release);
                    n
                }
            };
            // find_prop_trie_node with alloc_if_needed
            let mut budget = self.len / 4;
            loop {
                budget = budget.checked_sub(1).ok_or(PropError::Corrupt)?;
                let nn = self.node_name(node).ok_or(PropError::Corrupt)?;
                let (field, next) = match piece.len().cmp(&nn.len()).then_with(|| piece.cmp(nn)) {
                    std::cmp::Ordering::Equal => break,
                    std::cmp::Ordering::Less => (N_LEFT, self.link(node, N_LEFT)),
                    std::cmp::Ordering::Greater => (N_RIGHT, self.link(node, N_RIGHT)),
                };
                match next {
                    Some(n) => node = n,
                    None => {
                        let n = self.new_node(piece).ok_or(PropError::NoSpace)?;
                        self.dword(node, field).ok_or(PropError::Corrupt)?.store(n, Ordering::Release);
                        node = n;
                        break;
                    }
                }
            }
            current = node;
            match sep {
                Some(i) => remaining = &remaining[i + 1..],
                None => break,
            }
        }
        if let Some(p) = self.link(current, N_PROP) {
            return Ok(PropRef(p));
        }
        let info = self.new_info(name, value).ok_or(PropError::NoSpace)?;
        self.dword(current, N_PROP).ok_or(PropError::Corrupt)?.store(info, Ordering::Release);
        Ok(PropRef(info))
    }

    /// The per-property part of `SystemProperties::Update` (the dirty-bit protocol). The caller
    /// bumps the global serial. Single writer only; `value` must be shorter than
    /// [`PROP_VALUE_MAX`] and the property must not be long.
    pub fn update_value(&self, p: PropRef, value: &[u8]) -> Result<(), PropError> {
        self.require_writable();
        if value.len() >= PROP_VALUE_MAX {
            return Err(PropError::ValueTooLong);
        }
        let sword = self.info_serial(p).ok_or(PropError::Corrupt)?;
        let value_abs = HEADER_SIZE + p.0 as usize + 4;
        if value_abs + PROP_VALUE_MAX > self.len {
            return Err(PropError::Corrupt);
        }
        let mut serial = sword.load(Ordering::Relaxed);
        if serial & LONG_FLAG != 0 {
            return Err(PropError::ReadOnly); // long values only exist for ro.*
        }
        let old_len = ((serial >> 24) as usize).min(PROP_VALUE_MAX - 1);
        // Contract with readers: whenever the dirty bit is set, an undamaged copy of the
        // pre-dirty value is in the backup slot.
        // SAFETY: both regions are in bounds (checked above / constants); only the writer writes.
        unsafe {
            ptr::copy_nonoverlapping(
                self.ptr.add(value_abs),
                self.ptr.add(self.dirty_backup()),
                old_len + 1,
            );
        }
        serial |= 1;
        sword.store(serial, Ordering::Release);
        fence(Ordering::Release); // order the serial store before the value copy
        for (i, &b) in value.iter().chain(std::iter::once(&0u8)).enumerate() {
            // SAFETY: i <= value.len() < PROP_VALUE_MAX, in bounds; volatile because readers
            // may copy concurrently (they discard the copy if the serial moved).
            unsafe { ptr::write_volatile(self.ptr.add(value_abs + i), b) };
        }
        // len<<24 | counter; adding 1 to a serial with the dirty bit set clears it and bumps the counter.
        let new_serial = ((value.len() as u32) << 24) | (serial.wrapping_add(1) & 0x00ff_ffff);
        sword.store(new_serial, Ordering::Release);
        futex_wake(sword);
        Ok(())
    }

    /// Increment this area's serial (used on the `properties_serial` area) and wake waiters.
    pub fn bump_serial(&self) {
        self.require_writable();
        let s = self.serial();
        s.store(s.load(Ordering::Relaxed).wrapping_add(1), Ordering::Release);
        futex_wake(s);
    }
}

/// `__futex_wake(addr, INT32_MAX)`: a shared (not private) futex, because waiters are other
/// processes mapping the same file.
pub fn futex_wake(addr: &AtomicU32) {
    // SAFETY: plain futex syscall on a valid address.
    unsafe {
        libc::syscall(libc::SYS_futex, addr as *const AtomicU32, libc::FUTEX_WAKE, i32::MAX, 0, 0, 0);
    }
}

/// `__futex_wait` with an optional relative timeout. Returns `false` on timeout.
pub fn futex_wait(addr: &AtomicU32, expected: u32, timeout: Option<Duration>) -> bool {
    let ts = timeout.map(|d| libc::timespec {
        tv_sec: d.as_secs() as libc::time_t,
        tv_nsec: d.subsec_nanos() as libc::c_long,
    });
    let tsp = ts.as_ref().map_or(ptr::null(), |t| t as *const libc::timespec);
    // SAFETY: valid address; tsp is null or points to a live timespec.
    let r = unsafe {
        libc::syscall(libc::SYS_futex, addr as *const AtomicU32, libc::FUTEX_WAIT, expected, tsp, 0, 0)
    };
    !(r == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ETIMEDOUT))
}
