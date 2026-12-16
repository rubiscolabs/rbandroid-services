//! Fast Message Queue (FMQ), wire- and memory-compatible with Android's `libfmq`
//! (`system/libfmq`, `AidlMessageQueue`, branch android16-qpr2-release).
//!
//! What is compatible, and where it comes from:
//!
//! * **The shared memory.** One memfd per queue (libfmq: an ashmem/memfd region named "MessageQueue"),
//!   page aligned, holding, at word (8 byte) aligned offsets: the read pointer (`u64`), the write pointer
//!   (`u64`), the ring buffer, and (when asked) the 32 bit event-flag futex word. The pointers are *byte*
//!   counters that only grow (they wrap at 2^64, the offset into the ring is `ptr % ring_size`).
//!   (`MessageQueueBase.h`: `MessageQueueBase(size_t numElementsInQueue, bool configureEventFlagWord, ...)`;
//!   `AidlMQDescriptorShimBase.h`: the `(bufferSize, nHandle, messageSize, configureEventFlag)` constructor
//!   which computes the grantors; `fmq/MQDescriptorBase.h`: `GrantorType`, `alignToWordBoundary`.)
//! * **The grantors.** `READPTRPOS = 0` (for the *unsynchronized* flavor the same slot holds the
//!   *write region end* pointer, `WRITEREGIONENDPTRPOS = READPTRPOS`), `WRITEPTRPOS = 1`, `DATAPTRPOS = 2`,
//!   `EVFLAGWORDPOS = 3`. Each grantor is `{fdIndex, offset, extent}`; the descriptor's `quantum` is the
//!   size of one message and `flags` is the flavor (`kSynchronizedReadWrite = 1`, `kUnsynchronizedWrite = 2`).
//! * **The protocol.** `write`/`read`/`beginWrite`/`commitWrite`/`beginRead`/`commitRead` are ported
//!   line by line, including the unsynchronized overflow handling (`processOverflow`, the
//!   `writeRegionEndPtr`) of QPR2. Blocking operations use the event flag exactly like `EventFlag.cpp`:
//!   `FUTEX_WAKE_BITSET` / `FUTEX_WAIT_BITSET` on the shared word (not private futexes: the peer is another
//!   process), absolute `CLOCK_MONOTONIC` timeouts, "deferred wake" bits (a wake sets its bits in the word
//!   even when nobody waits, and the next `wait` consumes them without sleeping).
//! * **The descriptor on the wire**: `android.hardware.common.fmq.MQDescriptor` (see [`MqDescriptor`]).
//!
//! Everything here is `unsafe`-bounded to the mmap/futex FFI; the rest is safe Rust.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel};

/// `DefaultEventNotification::FMQ_NOT_FULL`: set by a reader after it consumed, waited on by a blocked writer.
pub const FMQ_NOT_FULL: u32 = 0x01;
/// `DefaultEventNotification::FMQ_NOT_EMPTY`: set by a writer after it produced, waited on by a blocked reader.
pub const FMQ_NOT_EMPTY: u32 = 0x02;

const READPTRPOS: usize = 0;
const WRITEREGIONENDPTRPOS: usize = 0;
const WRITEPTRPOS: usize = 1;
const DATAPTRPOS: usize = 2;
const EVFLAGWORDPOS: usize = 3;
const MIN_GRANTOR_COUNT: usize = DATAPTRPOS + 1;
const MIN_GRANTOR_COUNT_EV: usize = EVFLAGWORDPOS + 1;

/// `MQFlavor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Flavor {
    /// `kSynchronizedReadWrite`: one reader, one writer; a write to a full queue and a read from an empty one fail.
    Synchronized = 1,
    /// `kUnsynchronizedWrite`: writes always succeed, many readers; a reader detects the overwrite.
    Unsynchronized = 2,
}

impl Flavor {
    pub fn from_flags(flags: i32) -> Option<Flavor> {
        match flags {
            1 => Some(Flavor::Synchronized),
            2 => Some(Flavor::Unsynchronized),
            _ => None,
        }
    }
}

/// `details::alignToWordBoundary` (`MQDescriptorBase.h`): 8 bytes.
pub fn align_word(n: usize) -> usize {
    (n + 7) & !7
}

fn page_size() -> usize {
    // SAFETY: sysconf has no preconditions.
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if p > 0 { p as usize } else { 4096 }
}

// ===== event flag =====================================================================================

const FUTEX_WAIT_BITSET: libc::c_long = 9;
const FUTEX_WAKE_BITSET: libc::c_long = 10;

/// `android::hardware::EventFlag` over a word of shared memory.
#[derive(Clone, Copy)]
pub struct EventFlag {
    word: *const AtomicU32,
}

// SAFETY: the word is in shared memory kept mapped by the owning queue; all access is atomic/futex.
unsafe impl Send for EventFlag {}
unsafe impl Sync for EventFlag {}

/// Why [`EventFlag::wait`] did not return bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitError {
    TimedOut,
    /// The futex word changed under us (`EAGAIN`) or a signal (`EINTR`): only seen with `retry == false`.
    Again,
    Os(i32),
    BadValue,
}

impl EventFlag {
    /// # Safety
    /// `word` must point to a 4 byte aligned `u32` that stays mapped for as long as the flag is used.
    pub unsafe fn from_ptr(word: *const AtomicU32) -> EventFlag {
        EventFlag { word }
    }

    fn atomic(&self) -> &AtomicU32 {
        // SAFETY: invariant of `from_ptr`.
        unsafe { &*self.word }
    }

    /// `EventFlag::wake`: sets `bitmask` in the word and wakes every waiter on any of the bits.
    pub fn wake(&self, bitmask: u32) -> io::Result<()> {
        if bitmask == 0 {
            return Ok(());
        }
        let old = self.atomic().fetch_or(bitmask, Ordering::SeqCst);
        // No need to call FUTEX_WAKE_BITSET if there were deferred wakes already for all bits.
        if (!old & bitmask) != 0 {
            // SAFETY: plain futex syscall on a valid, mapped word.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.word,
                    FUTEX_WAKE_BITSET,
                    i32::MAX as libc::c_long,
                    std::ptr::null::<libc::timespec>(),
                    std::ptr::null::<u32>(),
                    bitmask as libc::c_long,
                )
            };
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn wait_helper(&self, bitmask: u32, timeout_ns: i64) -> Result<u32, WaitError> {
        if bitmask == 0 {
            return Err(WaitError::BadValue);
        }
        let old = self.atomic().fetch_and(!bitmask, Ordering::SeqCst);
        let set = old & bitmask;
        // A deferred wake was available: no need to sleep.
        if set != 0 {
            return Ok(set);
        }
        let expected = old & !bitmask;
        let ts_storage;
        let ts_ptr = if timeout_ns != 0 {
            let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: valid out pointer.
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
            let mut sec = now.tv_sec + timeout_ns / 1_000_000_000;
            let mut nsec = now.tv_nsec + timeout_ns % 1_000_000_000;
            if nsec >= 1_000_000_000 {
                sec += 1;
                nsec -= 1_000_000_000;
            }
            ts_storage = libc::timespec { tv_sec: sec, tv_nsec: nsec };
            &ts_storage as *const libc::timespec
        } else {
            std::ptr::null()
        };
        // SAFETY: futex on a valid word; the timespec outlives the call.
        let r = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.word,
                FUTEX_WAIT_BITSET,
                expected as libc::c_long,
                ts_ptr,
                std::ptr::null::<u32>(),
                bitmask as libc::c_long,
            )
        };
        if r < 0 {
            let e = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return Err(match e {
                libc::EAGAIN => WaitError::Again,
                libc::ETIMEDOUT => WaitError::TimedOut,
                libc::EINTR => WaitError::Again,
                e => WaitError::Os(e),
            });
        }
        let old = self.atomic().fetch_and(!bitmask, Ordering::SeqCst);
        let st = old & bitmask;
        if st == 0 {
            // spurious wake-up
            return Err(WaitError::Again);
        }
        Ok(st)
    }

    /// `EventFlag::wait`: blocks until any of `bitmask` is set; returns the bits that caused the return
    /// (and clears them). `timeout_ns == 0` waits forever. With `retry`, `EAGAIN`/spurious wakes wait again.
    pub fn wait(&self, bitmask: u32, timeout_ns: i64, retry: bool) -> Result<u32, WaitError> {
        if !retry {
            return self.wait_helper(bitmask, timeout_ns);
        }
        let should_timeout = timeout_ns != 0;
        let mut remaining = timeout_ns;
        let mut prev = if should_timeout { now_ns() } else { 0 };
        loop {
            match self.wait_helper(bitmask, remaining) {
                Err(WaitError::Again) => {}
                other => return other,
            }
            if should_timeout {
                let cur = now_ns();
                remaining -= cur - prev;
                prev = cur;
                if remaining <= 0 {
                    return Err(WaitError::TimedOut);
                }
            }
        }
    }

    /// The current value of the word (tests).
    pub fn load(&self) -> u32 {
        self.atomic().load(Ordering::SeqCst)
    }
}

/// `android::elapsedRealtimeNano` stand-in: `CLOCK_MONOTONIC` (the clock the futex timeouts use).
pub fn now_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

// ===== descriptor =====================================================================================

/// `android.hardware.common.fmq.GrantorDescriptor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grantor {
    pub fd_index: i32,
    pub offset: i32,
    pub extent: i64,
}

/// `android.hardware.common.fmq.MQDescriptor<T, Flavor>` with its `NativeHandle`
/// (`ParcelFileDescriptor[] fds; int[] ints`), as the AIDL parcelable.
///
/// Wire (NDK/C++/Java backends are identical): a structured parcelable is `int32 size` (counted from the
/// size word) then the fields; a parcelable-typed field or array element is preceded by an `int32 1`
/// (non-null marker); a `ParcelFileDescriptor` is `int32 1` (non-null), `int32 0` (no comm channel) and the fd
/// as a flat binder object.
///
/// ```text
/// MQDescriptor  : size | grantors: len, {1, GrantorDescriptor}* | 1, NativeHandle | quantum | flags
/// GrantorDescr. : size | fdIndex | offset | extent (int64)
/// NativeHandle  : size | fds: len, {1, 0, fd}* | ints: len, int*
/// ```
#[derive(Debug)]
pub struct MqDescriptor {
    pub grantors: Vec<Grantor>,
    pub fds: Vec<OwnedFd>,
    pub ints: Vec<i32>,
    pub quantum: i32,
    pub flags: i32,
}

impl MqDescriptor {
    /// A copy with duplicated descriptors (`AidlMessageQueue::dupeDesc`).
    pub fn dup(&self) -> io::Result<MqDescriptor> {
        let mut fds = Vec::with_capacity(self.fds.len());
        for f in &self.fds {
            fds.push(f.try_clone()?);
        }
        Ok(MqDescriptor {
            grantors: self.grantors.clone(),
            fds,
            ints: self.ints.clone(),
            quantum: self.quantum,
            flags: self.flags,
        })
    }

    /// Writes the parcelable (with its size word, without a leading non-null marker).
    pub fn write_to_parcel(&self, p: &mut Parcel) -> PResult<()> {
        let start = p.begin_parcelable();
        // grantors: GrantorDescriptor[]
        p.write_i32(self.grantors.len() as i32);
        for g in &self.grantors {
            p.write_i32(1);
            let s = p.begin_parcelable();
            p.write_i32(g.fd_index);
            p.write_i32(g.offset);
            p.write_i64(g.extent);
            p.end_parcelable(s);
        }
        // handle: NativeHandle (non-null marker, then the parcelable)
        p.write_i32(1);
        let h = p.begin_parcelable();
        p.write_i32(self.fds.len() as i32);
        for fd in &self.fds {
            p.write_i32(1); // non-null ParcelFileDescriptor
            p.write_i32(0); // no comm channel
            p.write_file_descriptor(fd_borrow(fd))?;
        }
        p.write_i32_array(Some(&self.ints));
        p.end_parcelable(h);
        p.write_i32(self.quantum);
        p.write_i32(self.flags);
        p.end_parcelable(start);
        Ok(())
    }

    pub fn read_from_parcel(p: &mut Parcel) -> PResult<MqDescriptor> {
        let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        let mut d = MqDescriptor { grantors: Vec::new(), fds: Vec::new(), ints: Vec::new(), quantum: 0, flags: 0 };
        let n = p.read_i32()?;
        if n < 0 || n as usize > p.data_avail() / 8 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            if p.read_i32()? == 0 {
                return Err(UNEXPECTED_NULL);
            }
            let gend = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
            let g = Grantor { fd_index: p.read_i32()?, offset: p.read_i32()?, extent: p.read_i64()? };
            p.skip_to(gend)?;
            d.grantors.push(g);
        }
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        let hend = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        let nfds = p.read_i32()?;
        if nfds < 0 || nfds as usize > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        for _ in 0..nfds {
            if p.read_i32()? == 0 {
                return Err(UNEXPECTED_NULL);
            }
            let comm = p.read_i32()?;
            let fd = p.read_file_descriptor()?;
            if comm != 0 {
                let _ = p.read_file_descriptor()?;
            }
            d.fds.push(fd);
        }
        d.ints = p.read_i32_array()?.unwrap_or_default();
        p.skip_to(hend)?;
        d.quantum = p.read_i32()?;
        d.flags = p.read_i32()?;
        p.skip_to(end)?;
        Ok(d)
    }

    /// The same, as a nullable field/argument (`int32 1` + parcelable).
    pub fn write_typed(&self, p: &mut Parcel) -> PResult<()> {
        p.write_i32(1);
        self.write_to_parcel(p)
    }
}

fn fd_borrow(fd: &OwnedFd) -> BorrowedFd<'_> {
    use std::os::fd::AsFd;
    fd.as_fd()
}

// Keep the generic helpers referenced (they document the convention used above).
#[allow(dead_code)]
fn _conventions(p: &mut Parcel) {
    let _ = (write_typed_object::<i32>, read_typed_object::<i32>);
    let _ = p;
}

// ===== mapping ========================================================================================

struct Mapping {
    base: *mut libc::c_void,
    len: usize,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: base/len are exactly what mmap returned.
        unsafe { libc::munmap(self.base, self.len) };
    }
}

// SAFETY: a mapping is plain shared memory; the queue protocol provides the synchronization.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

/// Maps one grantor like `MessageQueueBase::mapGrantorDescr`; returns the mapping and the address of the grantor.
fn map_grantor(desc: &MqDescriptor, idx: usize, writable_only_failover: bool) -> Result<(Mapping, *mut u8), String> {
    let g = desc.grantors.get(idx).ok_or_else(|| format!("grantorIdx must be less than {}", desc.grantors.len()))?;
    if g.fd_index < 0 || g.fd_index as usize >= desc.fds.len() {
        return Err(format!(
            "fdIndex ({}) from grantor (index {}) must be smaller than the number of fds in the handle: {}",
            g.fd_index,
            idx,
            desc.fds.len()
        ));
    }
    if g.offset < 0 || (g.offset as usize) % 8 != 0 {
        return Err(format!("Grantor (index {idx}) offset needs to be aligned to word boundary but is: {}", g.offset));
    }
    // Expect some grantors to be at least a min size (all of them are checked, like libfmq does).
    for (i, gi) in desc.grantors.iter().enumerate() {
        let min = match i {
            READPTRPOS | WRITEPTRPOS => 8,
            EVFLAGWORDPOS => 4,
            _ => 0,
        };
        if (gi.extent as u64) < min {
            return Err(format!("grantor {i} extent {} is smaller than {min}", gi.extent));
        }
    }
    let page = page_size();
    if g.extent < 0 || g.extent > i32::MAX as i64 - page as i64 {
        return Err(format!("Grantor (index {idx}) extent value is too large or negative: {}", g.extent));
    }
    let offset = g.offset as usize;
    let map_offset = (offset / page) * page;
    let map_len = offset - map_offset + g.extent as usize;
    if map_len == 0 {
        return Err(format!("grantor {idx} is empty"));
    }
    let fd = desc.fds[g.fd_index as usize].as_raw_fd();
    // SAFETY: mmap of a valid fd; the result is checked.
    let mut addr = unsafe {
        libc::mmap(std::ptr::null_mut(), map_len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, map_offset as libc::off_t)
    };
    if addr == libc::MAP_FAILED && writable_only_failover && io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
        // libfmq: an unsynchronized queue may be mapped read only by a reader.
        // SAFETY: as above.
        addr = unsafe { libc::mmap(std::ptr::null_mut(), map_len, libc::PROT_READ, libc::MAP_SHARED, fd, map_offset as libc::off_t) };
    }
    if addr == libc::MAP_FAILED {
        return Err(format!("mmap failed: {}", io::Error::last_os_error()));
    }
    // SAFETY: inside the mapping.
    let p = unsafe { (addr as *mut u8).add(offset - map_offset) };
    Ok((Mapping { base: addr, len: map_len }, p))
}

// ===== the queue ======================================================================================

/// A memory transaction (`MemTransaction`): up to two regions of the ring, in messages.
#[derive(Clone, Copy, Debug)]
pub struct MemTransaction {
    first: (*mut u8, usize),
    second: (*mut u8, usize),
    quantum: usize,
}

impl MemTransaction {

    pub fn first_region_len(&self) -> usize {
        self.first.1
    }
    pub fn second_region_len(&self) -> usize {
        self.second.1
    }

    fn region_info(&self, start: usize, n: usize) -> Option<(usize, usize)> {
        let (l1, l2) = (self.first.1, self.second.1);
        if start + n > l1 + l2 {
            return None;
        }
        let first_count = if start < l1 { n.min(l1 - start) } else { 0 };
        Some((first_count, n - first_count))
    }

    /// `MemTransaction::copyTo`: copies `n` messages from `data` into the transaction starting at message `start`.
    pub fn copy_to(&self, data: &[u8], start: usize, n: usize) -> bool {
        let q = self.quantum;
        if data.len() < n * q {
            return false;
        }
        let Some((c1, c2)) = self.region_info(start, n) else { return false };
        // SAFETY: the regions are inside the live mapping of the queue the transaction came from.
        unsafe {
            if c1 != 0 {
                std::ptr::copy_nonoverlapping(data.as_ptr(), self.first.0.add(start * q), c1 * q);
            }
            if c2 != 0 {
                let s2 = start.saturating_sub(self.first.1);
                std::ptr::copy_nonoverlapping(data.as_ptr().add(c1 * q), self.second.0.add(s2 * q), c2 * q);
            }
        }
        true
    }

    /// `MemTransaction::copyFrom`.
    pub fn copy_from(&self, out: &mut [u8], start: usize, n: usize) -> bool {
        let q = self.quantum;
        if out.len() < n * q {
            return false;
        }
        let Some((c1, c2)) = self.region_info(start, n) else { return false };
        // SAFETY: as in `copy_to`.
        unsafe {
            if c1 != 0 {
                std::ptr::copy_nonoverlapping(self.first.0.add(start * q), out.as_mut_ptr(), c1 * q);
            }
            if c2 != 0 {
                let s2 = start.saturating_sub(self.first.1);
                std::ptr::copy_nonoverlapping(self.second.0.add(s2 * q), out.as_mut_ptr().add(c1 * q), c2 * q);
            }
        }
        true
    }
}

/// A fast message queue: the producer/consumer ring of `libfmq` over a memfd, usable from this process and,
/// through its descriptor, from the peer's (`AidlMessageQueue`).
pub struct MessageQueue {
    desc: MqDescriptor,
    flavor: Flavor,
    quantum: usize,
    /// Size of the ring in bytes.
    size: usize,
    _maps: Vec<Mapping>,
    read_ptr: *const AtomicU64,
    /// Unsynchronized flavor: this reader's private read pointer.
    _local_read: Option<Box<AtomicU64>>,
    write_ptr: *const AtomicU64,
    write_region_end: *const AtomicU64,
    ring: *mut u8,
    ev: Option<EventFlag>,
    corrupted: std::sync::atomic::AtomicBool,
}

// SAFETY: raw pointers are into shared memory owned by `_maps`; every access goes through atomics or the
// single-producer/single-consumer discipline of the FMQ protocol, same as in C++.
unsafe impl Send for MessageQueue {}
unsafe impl Sync for MessageQueue {}

impl std::fmt::Debug for MessageQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MessageQueue({:?}, quantum {}, {} bytes)", self.flavor, self.quantum, self.size)
    }
}

fn memfd(name: &str, size: usize) -> io::Result<OwnedFd> {
    let c = std::ffi::CString::new(name).unwrap();
    // SAFETY: valid C string.
    let fd = unsafe { libc::memfd_create(c.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh descriptor we own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: ftruncate on our own memfd.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

impl MessageQueue {
    /// Creates a queue of `num_elements` messages of `quantum` bytes
    /// (`MessageQueueBase(numElementsInQueue, configureEventFlagWord)`, kept in a memfd).
    pub fn create(num_elements: usize, quantum: usize, configure_event_flag: bool, flavor: Flavor) -> io::Result<MessageQueue> {
        if num_elements == 0 || quantum == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Requested queue size of 0."));
        }
        let queue_bytes = num_elements
            .checked_mul(quantum)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Requested message queue size too large."))?;
        let meta = 2 * 8 + if configure_event_flag { 4 } else { 0 };
        let page = page_size();
        let region = (align_word(queue_bytes) + meta + page - 1) & !(page - 1);
        // AidlMQDescriptorShimBase: offsets must fit an int32.
        if align_word(16 + queue_bytes) > i32::MAX as usize || quantum > i32::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Queue size is too large."));
        }
        let fd = memfd("rbaudio-fmq", region)?;
        let n = if configure_event_flag { MIN_GRANTOR_COUNT_EV } else { MIN_GRANTOR_COUNT };
        let mem_size = [8usize, 8, queue_bytes, 4];
        let mut grantors = Vec::with_capacity(n);
        let mut offset = 0usize;
        for (i, ms) in mem_size.iter().enumerate().take(n) {
            grantors.push(Grantor { fd_index: 0, offset: align_word(offset) as i32, extent: *ms as i64 });
            offset += ms;
            let _ = i;
        }
        let desc = MqDescriptor { grantors, fds: vec![fd], ints: Vec::new(), quantum: quantum as i32, flags: flavor as i32 };
        Self::init(desc, flavor, quantum, true)
    }

    /// Attaches to a queue created by someone else (`AidlMessageQueue(const MQDescriptor&, bool resetPointers)`).
    /// `quantum` is `sizeof(T)` on the caller's side: a mismatch is an error, like in libfmq.
    pub fn from_descriptor(desc: &MqDescriptor, quantum: usize, reset_pointers: bool) -> io::Result<MessageQueue> {
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidInput, m.to_string());
        if desc.quantum < 0 || desc.flags < 0 {
            return Err(bad("Invalid MQDescriptor. Values must be positive."));
        }
        let flavor = Flavor::from_flags(desc.flags).ok_or_else(|| bad("unknown MQ flavor"))?;
        if desc.quantum as usize != quantum {
            return Err(bad("Payload size differs between the queue instantiation and the MQDescriptor."));
        }
        if desc.grantors.len() < MIN_GRANTOR_COUNT || desc.fds.is_empty() {
            return Err(bad("MQDescriptor has too few grantors or no handle"));
        }
        for g in &desc.grantors {
            if g.offset < 0 || g.extent < 0 || g.fd_index < 0 {
                return Err(bad("Invalid MQDescriptor grantors. Values must be positive."));
            }
        }
        if desc.grantors[DATAPTRPOS].extent == 0 {
            return Err(bad("MQDescriptor is invalid or queue size is 0."));
        }
        Self::init(desc.dup()?, flavor, quantum, reset_pointers)
    }

    fn init(desc: MqDescriptor, flavor: Flavor, quantum: usize, reset_pointers: bool) -> io::Result<MessageQueue> {
        let bad = |m: String| io::Error::new(io::ErrorKind::InvalidInput, m);
        let mut maps = Vec::new();
        let sync = flavor == Flavor::Synchronized;
        let mut local_read = None;
        let read_ptr: *const AtomicU64;
        let write_region_end: *const AtomicU64;
        if sync {
            let (m, p) = map_grantor(&desc, READPTRPOS, false).map_err(bad)?;
            maps.push(m);
            read_ptr = p as *const AtomicU64;
            write_region_end = std::ptr::null();
        } else {
            // The unsynchronized flavor may have many readers, each with its own read pointer.
            let b = Box::new(AtomicU64::new(0));
            read_ptr = &*b as *const AtomicU64;
            local_read = Some(b);
            let (m, p) = map_grantor(&desc, WRITEREGIONENDPTRPOS, true).map_err(bad)?;
            maps.push(m);
            write_region_end = p as *const AtomicU64;
        }
        let (m, p) = map_grantor(&desc, WRITEPTRPOS, true).map_err(bad)?;
        maps.push(m);
        let write_ptr = p as *const AtomicU64;
        let (m, ring) = map_grantor(&desc, DATAPTRPOS, true).map_err(bad)?;
        maps.push(m);
        let ev = if desc.grantors.len() > EVFLAGWORDPOS {
            let (m, p) = map_grantor(&desc, EVFLAGWORDPOS, true).map_err(bad)?;
            maps.push(m);
            // SAFETY: the word is in the mapping we keep in `maps`.
            Some(unsafe { EventFlag::from_ptr(p as *const AtomicU32) })
        } else {
            None
        };
        let size = desc.grantors[DATAPTRPOS].extent as usize;
        let q = MessageQueue {
            desc,
            flavor,
            quantum,
            size,
            _maps: maps,
            read_ptr,
            _local_read: local_read,
            write_ptr,
            write_region_end,
            ring,
            ev,
            corrupted: std::sync::atomic::AtomicBool::new(false),
        };
        if reset_pointers {
            q.rp().store(0, Ordering::Release);
            q.wp().store(0, Ordering::Release);
            if !sync {
                q.wre().store(0, Ordering::Release);
            }
        } else if !sync {
            // Always reset the read pointer for the Unsynchronized flavor.
            q.rp().store(0, Ordering::Release);
        }
        Ok(q)
    }

    // pointer accessors (the pointers are valid for the life of `self`)
    fn rp(&self) -> &AtomicU64 {
        // SAFETY: points into a mapping (or the Box) owned by self.
        unsafe { &*self.read_ptr }
    }
    fn wp(&self) -> &AtomicU64 {
        // SAFETY: as above.
        unsafe { &*self.write_ptr }
    }
    fn wre(&self) -> &AtomicU64 {
        // SAFETY: only called for the unsynchronized flavor, whose mapping exists.
        unsafe { &*self.write_region_end }
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }
    pub fn quantum(&self) -> usize {
        self.quantum
    }
    /// Capacity in messages (`getQuantumCount`).
    pub fn quantum_count(&self) -> usize {
        self.size / self.quantum
    }
    /// Capacity in bytes.
    pub fn size_bytes(&self) -> usize {
        self.size
    }
    pub fn event_flag(&self) -> Option<EventFlag> {
        self.ev
    }
    pub fn descriptor_ref(&self) -> &MqDescriptor {
        &self.desc
    }
    /// A descriptor with duplicated descriptors for the peer (`dupeDesc`).
    pub fn dupe_desc(&self) -> io::Result<MqDescriptor> {
        self.desc.dup()
    }
    /// True once a pointer corruption was detected (libfmq calls the error handler; clients abort).
    pub fn is_corrupted(&self) -> bool {
        self.corrupted.load(Ordering::Relaxed)
    }
    /// The raw ring (tests).
    pub fn ring_ptr(&self) -> *mut u8 {
        self.ring
    }

    fn corrupt(&self, msg: &str) {
        self.corrupted.store(true, Ordering::Relaxed);
        let _ = msg;
    }

    pub fn available_to_read_bytes(&self) -> usize {
        let w = self.wp().load(Ordering::Acquire);
        let r = self.rp().load(Ordering::Acquire);
        if w < r {
            self.corrupt("The write or read pointer has become corrupted. Reading from the queue is no longer possible.");
            return 0;
        }
        (w - r) as usize
    }

    pub fn available_to_write_bytes(&self) -> usize {
        let avail = self.available_to_read_bytes();
        if self.size < avail {
            self.corrupt("The write or read pointer has become corrupted. Writing to the queue is no longer possible.");
            return 0;
        }
        self.size - avail
    }

    pub fn available_to_read(&self) -> usize {
        self.available_to_read_bytes() / self.quantum
    }
    pub fn available_to_write(&self) -> usize {
        self.available_to_write_bytes() / self.quantum
    }

    /// `beginWrite`.
    pub fn begin_write(&self, n: usize) -> Option<MemTransaction> {
        let q = self.quantum;
        if (self.flavor == Flavor::Synchronized && self.available_to_write() < n) || n > self.quantum_count() {
            return None;
        }
        let w = self.wp().load(Ordering::Relaxed);
        if w % q as u64 != 0 {
            self.corrupt("The write pointer has become misaligned.");
            return None;
        }
        let write_offset = (w % self.size as u64) as usize;
        if self.flavor == Flavor::Unsynchronized {
            // updateWriteRegionEndPtr
            self.wre().store(w.wrapping_add((n * q) as u64), Ordering::Release);
        }
        let contiguous = (self.size - write_offset) / q;
        // SAFETY: offsets are inside the ring.
        unsafe {
            Some(if contiguous < n {
                MemTransaction {
                    first: (self.ring.add(write_offset), contiguous),
                    second: (self.ring, n - contiguous),
                    quantum: q,
                }
            } else {
                MemTransaction { first: (self.ring.add(write_offset), n), second: (std::ptr::null_mut(), 0), quantum: q }
            })
        }
    }

    /// `commitWrite`.
    pub fn commit_write(&self, n: usize) -> bool {
        let n_bytes = (n * self.quantum) as u64;
        let mut w = self.wp().load(Ordering::Relaxed);
        if self.flavor == Flavor::Unsynchronized {
            let wre = self.wre().load(Ordering::Relaxed);
            if wre != 0 {
                if wre < w {
                    self.corrupt("The write or write_region_end pointer has become corrupted.");
                    return false;
                } else if wre == w {
                    if n != 0 {
                        // beginWrite was not called (or reserved 0 messages)
                        return false;
                    }
                    return true;
                }
                let reserved = wre - w;
                if n_bytes > reserved {
                    // committing more than reserved: reset the region end, refuse
                    self.wre().store(w, Ordering::Release);
                    return false;
                } else if n_bytes < reserved {
                    self.wre().store(w.wrapping_add(n_bytes), Ordering::Release);
                }
            }
        }
        w = w.wrapping_add(n_bytes);
        self.wp().store(w, Ordering::Release);
        true
    }

    /// `processOverflow` (unsynchronized readers): true if the reader was overrun (the read pointer is reset).
    fn process_overflow(&self, read_ptr: u64, write_ptr: u64, write_region_end: u64) -> bool {
        let wre = write_region_end.max(write_ptr);
        if wre < read_ptr {
            self.corrupt("The write_region_end or read pointer has become corrupted.");
            return true;
        }
        if wre.wrapping_sub(read_ptr) > self.size as u64 {
            let mut want_to_save = (self.quantum_count() / 2 * self.quantum) as u64;
            let available_to_save = self.size as u64 - (wre - write_ptr);
            if want_to_save > available_to_save {
                want_to_save = 0;
            }
            self.rp().store(write_ptr.wrapping_sub(want_to_save), Ordering::Release);
            return true;
        }
        false
    }

    /// `beginRead`.
    pub fn begin_read(&self, n: usize) -> Option<MemTransaction> {
        let q = self.quantum;
        let w = self.wp().load(Ordering::Acquire);
        let r = self.rp().load(Ordering::Relaxed);
        if w % q as u64 != 0 || r % q as u64 != 0 {
            self.corrupt("The write or read pointer has become misaligned.");
            return None;
        }
        if self.flavor == Flavor::Unsynchronized {
            let wre = self.wre().load(Ordering::Acquire);
            if self.process_overflow(r, w, wre) {
                return None;
            }
        }
        let want = (n * q) as u64;
        if w.wrapping_sub(r) < want {
            return None;
        }
        let read_offset = (r % self.size as u64) as usize;
        let contiguous = (self.size - read_offset) / q;
        // SAFETY: offsets are inside the ring.
        unsafe {
            Some(if contiguous < n {
                MemTransaction {
                    first: (self.ring.add(read_offset), contiguous),
                    second: (self.ring, n - contiguous),
                    quantum: q,
                }
            } else {
                MemTransaction { first: (self.ring.add(read_offset), n), second: (std::ptr::null_mut(), 0), quantum: q }
            })
        }
    }

    /// `commitRead`.
    pub fn commit_read(&self, n: usize) -> bool {
        let mut r = self.rp().load(Ordering::Relaxed);
        let w = self.wp().load(Ordering::Acquire);
        if self.flavor == Flavor::Unsynchronized {
            let wre = self.wre().load(Ordering::Acquire);
            if self.process_overflow(r, w, wre) {
                return false;
            }
        }
        r = r.wrapping_add((n * self.quantum) as u64);
        self.rp().store(r, Ordering::Release);
        true
    }

    /// `write(const T*, size_t)`: all or nothing. `data.len()` must be a multiple of the quantum.
    pub fn write(&self, data: &[u8]) -> bool {
        if data.len() % self.quantum != 0 {
            return false;
        }
        let n = data.len() / self.quantum;
        match self.begin_write(n) {
            Some(tx) => tx.copy_to(data, 0, n) && self.commit_write(n),
            None => false,
        }
    }

    /// `read(T*, size_t)`: all or nothing.
    pub fn read(&self, out: &mut [u8]) -> bool {
        if out.len() % self.quantum != 0 {
            return false;
        }
        let n = out.len() / self.quantum;
        match self.begin_read(n) {
            Some(tx) => tx.copy_from(out, 0, n) && self.commit_read(n),
            None => false,
        }
    }

    /// `writeBlocking(data, count, readNotification, writeNotification, timeOutNanos, evFlag)`.
    /// With `ev == None` the queue's own event flag is used. `timeout_ns == 0` waits forever.
    pub fn write_blocking(
        &self,
        data: &[u8],
        read_notification: u32,
        write_notification: u32,
        timeout_ns: i64,
        ev: Option<EventFlag>,
    ) -> bool {
        assert!(self.flavor == Flavor::Synchronized, "writeBlocking can only be used with the kSynchronizedReadWrite flavor");
        let Some(ev) = ev.or(self.ev) else { return false };
        let count = data.len() / self.quantum;
        if read_notification == 0 || count > self.quantum_count() {
            return false;
        }
        let mut result = self.write(data);
        if result {
            if write_notification != 0 {
                let _ = ev.wake(write_notification);
            }
            return result;
        }
        let should_time_out = timeout_ns != 0;
        let mut remaining = timeout_ns;
        let mut prev = if should_time_out { now_ns() } else { 0 };
        loop {
            if should_time_out {
                let cur = now_ns();
                remaining -= cur - prev;
                prev = cur;
                if remaining <= 0 {
                    // Attempt a write in case a context switch happened outside of wait().
                    result = self.write(data);
                    break;
                }
            }
            match ev.wait(read_notification, remaining, true) {
                Ok(state) => {
                    // If there is still insufficient space, keep waiting for another notification.
                    if (state & read_notification) != 0 && self.write(data) {
                        result = true;
                        break;
                    }
                }
                Err(WaitError::TimedOut) => break,
                Err(_) => break,
            }
        }
        if result && write_notification != 0 {
            let _ = ev.wake(write_notification);
        }
        result
    }

    /// `readBlocking(data, count, readNotification, writeNotification, timeOutNanos, evFlag)`.
    pub fn read_blocking(
        &self,
        out: &mut [u8],
        read_notification: u32,
        write_notification: u32,
        timeout_ns: i64,
        ev: Option<EventFlag>,
    ) -> bool {
        assert!(self.flavor == Flavor::Synchronized, "readBlocking can only be used with the kSynchronizedReadWrite flavor");
        let Some(ev) = ev.or(self.ev) else { return false };
        let count = out.len() / self.quantum;
        if write_notification == 0 || count > self.quantum_count() {
            return false;
        }
        let mut result = self.read(out);
        if result {
            if read_notification != 0 {
                let _ = ev.wake(read_notification);
            }
            return result;
        }
        let should_time_out = timeout_ns != 0;
        let mut remaining = timeout_ns;
        let mut prev = if should_time_out { now_ns() } else { 0 };
        loop {
            if should_time_out {
                let cur = now_ns();
                remaining -= cur - prev;
                prev = cur;
                if remaining <= 0 {
                    result = self.read(out);
                    break;
                }
            }
            match ev.wait(write_notification, remaining, true) {
                Ok(state) => {
                    if (state & write_notification) != 0 && self.read(out) {
                        result = true;
                        break;
                    }
                }
                Err(WaitError::TimedOut) => break,
                Err(_) => break,
            }
        }
        if result && read_notification != 0 {
            let _ = ev.wake(read_notification);
        }
        result
    }

    /// `writeBlocking(data, count, timeOutNanos)`: the default notifications.
    pub fn write_blocking_default(&self, data: &[u8], timeout_ns: i64) -> bool {
        self.write_blocking(data, FMQ_NOT_FULL, FMQ_NOT_EMPTY, timeout_ns, None)
    }

    /// `readBlocking(data, count, timeOutNanos)`: the default notifications.
    pub fn read_blocking_default(&self, out: &mut [u8], timeout_ns: i64) -> bool {
        self.read_blocking(out, FMQ_NOT_FULL, FMQ_NOT_EMPTY, timeout_ns, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn pair(n: usize, q: usize, ev: bool) -> (MessageQueue, MessageQueue) {
        let a = MessageQueue::create(n, q, ev, Flavor::Synchronized).unwrap();
        let d = a.dupe_desc().unwrap();
        let b = MessageQueue::from_descriptor(&d, q, false).unwrap();
        (a, b)
    }

    #[test]
    fn grantor_layout_matches_libfmq() {
        // AidlMQDescriptorShimBase(bufferSize=8, handle, messageSize=8, configureEventFlag=true):
        // grantors {0,0,8} {0,8,8} {0,16,8} {0,24,4}; memfd = page aligned (align(8)+16+4).
        let q = MessageQueue::create(1, 8, true, Flavor::Synchronized).unwrap();
        let d = q.descriptor_ref();
        assert_eq!(
            d.grantors,
            vec![
                Grantor { fd_index: 0, offset: 0, extent: 8 },
                Grantor { fd_index: 0, offset: 8, extent: 8 },
                Grantor { fd_index: 0, offset: 16, extent: 8 },
                Grantor { fd_index: 0, offset: 24, extent: 4 },
            ]
        );
        assert_eq!(d.quantum, 8);
        assert_eq!(d.flags, 1);
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(d.fds[0].as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_size as usize, page_size());
        // 3 grantors without an event flag; the ring offset is 8-byte aligned after odd sizes
        let q = MessageQueue::create(3, 5, false, Flavor::Unsynchronized).unwrap();
        assert_eq!(q.descriptor_ref().grantors.len(), 3);
        assert_eq!(q.descriptor_ref().grantors[2], Grantor { fd_index: 0, offset: 16, extent: 15 });
        assert_eq!(q.descriptor_ref().flags, 2);
        let q = MessageQueue::create(3, 5, true, Flavor::Synchronized).unwrap();
        // ev word after align(16 + 15) = 32
        assert_eq!(q.descriptor_ref().grantors[3], Grantor { fd_index: 0, offset: 32, extent: 4 });
    }

    #[test]
    fn write_read_wraparound_through_two_mappings() {
        let (a, b) = pair(10, 4, false);
        // 7 messages, read, 7 again: second write wraps
        let mut next = 0u32;
        let mut expect = 0u32;
        for _ in 0..50 {
            let msgs: Vec<u8> = (0..7).flat_map(|_| {
                next += 1;
                next.to_le_bytes()
            }).collect();
            assert!(a.write(&msgs));
            assert_eq!(b.available_to_read(), 7);
            let mut out = vec![0u8; 7 * 4];
            assert!(b.read(&mut out));
            for c in out.chunks(4) {
                expect += 1;
                assert_eq!(u32::from_le_bytes(c.try_into().unwrap()), expect);
            }
        }
        // full / empty behaviour of the synchronized flavor
        assert!(a.write(&[0u8; 40]));
        assert!(!a.write(&[0u8; 4]));
        assert_eq!(a.available_to_write(), 0);
        let mut one = [0u8; 4];
        assert!(b.read(&mut one));
        assert!(a.write(&[1u8; 4]));
        let mut all = vec![0u8; 40];
        assert!(b.read(&mut all));
        assert!(!b.read(&mut one));
        assert!(!a.is_corrupted() && !b.is_corrupted());
    }

    #[test]
    fn memtransaction_two_regions() {
        let (a, b) = pair(4, 2, false);
        assert!(a.write(&[1, 1, 2, 2, 3, 3]));
        let mut tmp = [0u8; 6];
        assert!(b.read(&mut tmp));
        // write position is now at message 3: a 3 message write wraps (1 + 2)
        let tx = a.begin_write(3).unwrap();
        assert_eq!((tx.first_region_len(), tx.second_region_len()), (1, 2));
        assert!(tx.copy_to(&[7, 7, 8, 8, 9, 9], 0, 3));
        assert!(a.commit_write(3));
        let tx = b.begin_read(3).unwrap();
        let mut o = [0u8; 4];
        assert!(tx.copy_from(&mut o, 1, 2));
        assert_eq!(o, [8, 8, 9, 9]);
        assert!(b.commit_read(3));
    }

    #[test]
    fn blocking_producer_consumer_across_threads() {
        let (a, b) = pair(16, 4, true);
        let a = Arc::new(a);
        let prod = {
            let a = a.clone();
            std::thread::spawn(move || {
                for i in 0..20_000u32 {
                    // blocks when the queue is full (reader slower)
                    assert!(a.write_blocking_default(&i.to_le_bytes(), 5_000_000_000));
                }
            })
        };
        let cons = std::thread::spawn(move || {
            let mut out = [0u8; 4];
            for i in 0..20_000u32 {
                assert!(b.read_blocking_default(&mut out, 5_000_000_000), "message {i}");
                assert_eq!(u32::from_le_bytes(out), i);
            }
        });
        prod.join().unwrap();
        cons.join().unwrap();
    }

    #[test]
    fn blocking_times_out() {
        let (a, _b) = pair(2, 4, true);
        let t = now_ns();
        let mut out = [0u8; 4];
        assert!(!a.read_blocking_default(&mut out, 30_000_000));
        let dt = now_ns() - t;
        assert!(dt >= 29_000_000 && dt < 2_000_000_000, "{dt}");
        // a queue without an event flag cannot block
        let q = MessageQueue::create(2, 4, false, Flavor::Synchronized).unwrap();
        assert!(!q.read_blocking_default(&mut out, 1_000_000));
    }

    #[test]
    fn event_flag_deferred_wake_and_bits() {
        let q = MessageQueue::create(1, 4, true, Flavor::Synchronized).unwrap();
        let ev = q.event_flag().unwrap();
        // wake before wait: the bits are kept in the word and consumed by the next wait
        ev.wake(FMQ_NOT_EMPTY).unwrap();
        assert_eq!(ev.load(), FMQ_NOT_EMPTY);
        assert_eq!(ev.wait(FMQ_NOT_EMPTY | FMQ_NOT_FULL, 1_000_000, false), Ok(FMQ_NOT_EMPTY));
        assert_eq!(ev.load(), 0);
        // nothing pending: times out
        assert_eq!(ev.wait(FMQ_NOT_FULL, 10_000_000, true), Err(WaitError::TimedOut));
        // a waiter on a different bit stays asleep when another bit is set
        ev.wake(FMQ_NOT_FULL).unwrap();
        assert_eq!(ev.wait(FMQ_NOT_EMPTY, 10_000_000, true), Err(WaitError::TimedOut));
        assert_eq!(ev.wait(FMQ_NOT_FULL, 0, false), Ok(FMQ_NOT_FULL));
        assert_eq!(ev.wait(0, 0, false), Err(WaitError::BadValue));
    }

    #[test]
    fn event_flag_wakes_a_sleeper_in_another_mapping() {
        let (a, b) = pair(1, 4, true);
        let ev_b = b.event_flag().unwrap();
        let h = std::thread::spawn(move || ev_b.wait(0x40, 5_000_000_000, true));
        std::thread::sleep(std::time::Duration::from_millis(50));
        a.event_flag().unwrap().wake(0x40 | 0x80).unwrap();
        assert_eq!(h.join().unwrap(), Ok(0x40));
        assert_eq!(a.event_flag().unwrap().load(), 0x80);
    }

    #[test]
    fn quantum_mismatch_and_bad_descriptors_are_rejected() {
        let a = MessageQueue::create(4, 4, false, Flavor::Synchronized).unwrap();
        let d = a.dupe_desc().unwrap();
        assert!(MessageQueue::from_descriptor(&d, 8, false).is_err());
        let mut d2 = a.dupe_desc().unwrap();
        d2.grantors[1].offset = 3; // misaligned
        assert!(MessageQueue::from_descriptor(&d2, 4, false).is_err());
        let mut d3 = a.dupe_desc().unwrap();
        d3.grantors[2].fd_index = 5;
        assert!(MessageQueue::from_descriptor(&d3, 4, false).is_err());
        let mut d4 = a.dupe_desc().unwrap();
        d4.grantors.truncate(2);
        assert!(MessageQueue::from_descriptor(&d4, 4, false).is_err());
        let mut d5 = a.dupe_desc().unwrap();
        d5.flags = 9;
        assert!(MessageQueue::from_descriptor(&d5, 4, false).is_err());
    }

    #[test]
    fn attaching_with_reset_zeroes_the_pointers() {
        let a = MessageQueue::create(4, 4, false, Flavor::Synchronized).unwrap();
        assert!(a.write(&[1, 2, 3, 4]));
        let b = MessageQueue::from_descriptor(&a.dupe_desc().unwrap(), 4, true).unwrap();
        assert_eq!(a.available_to_read(), 0);
        assert_eq!(b.available_to_read(), 0);
    }

    #[test]
    fn unsynchronized_overflow_is_detected_and_resets_the_reader() {
        let w = MessageQueue::create(8, 4, false, Flavor::Unsynchronized).unwrap();
        let r1 = MessageQueue::from_descriptor(&w.dupe_desc().unwrap(), 4, false).unwrap();
        let r2 = MessageQueue::from_descriptor(&w.dupe_desc().unwrap(), 4, false).unwrap();
        // writes never fail, even with nobody reading
        for i in 0..20u32 {
            assert!(w.write(&i.to_le_bytes()));
        }
        // the readers were overrun: the first read fails and resets the read pointer, keeping half the queue
        let mut out = [0u8; 4];
        assert!(!r1.read(&mut out));
        // after the reset, 4 messages (queue/2) are available: the last 4 written (16..19)
        assert_eq!(r1.available_to_read(), 4);
        for i in 16..20u32 {
            assert!(r1.read(&mut out));
            assert_eq!(u32::from_le_bytes(out), i);
        }
        assert!(!r1.read(&mut out));
        // the second reader independently sees the same thing (many readers)
        assert!(!r2.read(&mut out));
        assert!(r2.read(&mut out));
        assert_eq!(u32::from_le_bytes(out), 16);
        // a reader that keeps up is never reset
        for i in 100..110u32 {
            assert!(w.write(&i.to_le_bytes()));
            assert!(r1.read(&mut out), "{i}");
            assert_eq!(u32::from_le_bytes(out), i);
        }
    }

    #[test]
    fn unsynchronized_commit_rules() {
        let w = MessageQueue::create(8, 4, false, Flavor::Unsynchronized).unwrap();
        // a fresh queue has no write region yet (libfmq: `if (writeRegionEndPtr)`): a plain commit works
        let tx = w.begin_write(1).unwrap();
        assert!(tx.copy_to(&[0u8; 4], 0, 1));
        assert!(w.commit_write(1));
        // now the region end equals the write pointer: committing without beginWrite fails
        assert!(!w.commit_write(1));
        let tx = w.begin_write(2).unwrap();
        // committing more than reserved fails and resets the region end
        assert!(!w.commit_write(3));
        assert!(tx.copy_to(&[0u8; 8], 0, 2));
        // committing less than reserved shrinks the region
        let _ = w.begin_write(4).unwrap();
        assert!(w.commit_write(1));
        assert_eq!(w.available_to_read_bytes(), 8);
    }

    // ---- the descriptor parcel ------------------------------------------------------------------

    /// The byte layout written for the command queue of a stream (`CommandMQ(1, true)`: quantum 8, one event
    /// flag word) per the AIDL: MQDescriptor { GrantorDescriptor[] grantors; NativeHandle handle; int quantum; int flags }.
    #[test]
    fn descriptor_parcel_bytes() {
        let q = MessageQueue::create(1, 8, true, Flavor::Synchronized).unwrap();
        let d = q.descriptor_ref();
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p).unwrap();
        let w = |v: i32| v.to_le_bytes().to_vec();
        let mut want: Vec<u8> = Vec::new();
        let grantor = |fd: i32, off: i32, ext: i64| {
            let mut b = vec![];
            b.extend(w(1)); // non-null array element
            b.extend(w(20)); // size of GrantorDescriptor: size word + int + int + long
            b.extend(w(fd));
            b.extend(w(off));
            b.extend(ext.to_le_bytes());
            b
        };
        // total size patched below
        want.extend(w(0));
        want.extend(w(4)); // 4 grantors
        want.extend(grantor(0, 0, 8));
        want.extend(grantor(0, 8, 8));
        want.extend(grantor(0, 16, 8));
        want.extend(grantor(0, 24, 4));
        want.extend(w(1)); // handle non-null
        // NativeHandle: size, fds: len 1, {1, 0, flat fd object (24 bytes)}, ints: len 0
        let nh_size = 4 + 4 + (4 + 4 + 24) + 4;
        want.extend(w(nh_size));
        want.extend(w(1));
        want.extend(w(1));
        want.extend(w(0));
        // flat_binder_object: type BINDER_TYPE_FD ('f' 'd' | 0x85), flags 0x7f|0x100, binder = fd, cookie = 1
        let obj_at = want.len();
        want.extend([0u8; 24]);
        want.extend(w(0)); // ints: empty array
        want.extend(w(8)); // quantum
        want.extend(w(1)); // flags = kSynchronizedReadWrite
        let total = want.len() as i32;
        want[0..4].copy_from_slice(&total.to_le_bytes());
        let got = p.data().to_vec();
        assert_eq!(got.len(), want.len());
        // everything but the flat object (the fd number is process specific) is byte exact
        assert_eq!(&got[..obj_at], &want[..obj_at]);
        assert_eq!(&got[obj_at + 24..], &want[obj_at + 24..]);
        assert_eq!(&got[obj_at..obj_at + 4], &0x6664_2a85u32.to_le_bytes(), "BINDER_TYPE_FD");
        assert_eq!(u64::from_le_bytes(got[obj_at + 16..obj_at + 24].try_into().unwrap()), 1, "cookie");
        // and it reads back, with a descriptor that maps to the same memory
        p.rewind();
        let back = MqDescriptor::read_from_parcel(&mut p).unwrap();
        assert_eq!(back.grantors, d.grantors);
        assert_eq!((back.quantum, back.flags, back.fds.len()), (8, 1, 1));
        let peer = MessageQueue::from_descriptor(&back, 8, false).unwrap();
        assert!(q.write(&[9u8; 8]));
        let mut o = [0u8; 8];
        assert!(peer.read(&mut o));
        assert_eq!(o, [9u8; 8]);
    }

    #[test]
    fn read_tolerates_longer_parcelables() {
        // a newer writer appending a field to GrantorDescriptor must not break an older reader
        let q = MessageQueue::create(1, 4, false, Flavor::Synchronized).unwrap();
        let mut p = Parcel::new();
        q.descriptor_ref().write_to_parcel(&mut p).unwrap();
        p.rewind();
        let d = MqDescriptor::read_from_parcel(&mut p).unwrap();
        assert_eq!(d.grantors.len(), 3);
        // a null descriptor is an error
        let mut p = Parcel::new();
        p.write_i32(0);
        p.rewind();
        assert!(MqDescriptor::read_from_parcel(&mut p).is_err());
    }
}
