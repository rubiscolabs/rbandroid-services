//! Where the bytes of a buffer come from. A [`Backing`] returns one fd of the requested length, zero filled, that can be
//! `mmap`ed shared by every process holding it and handed to the compositor.
//!
//! * [`MemfdBacking`]: `memfd_create` + `ftruncate` + seals (size fixed: a client cannot shrink it under another process).
//!   Always available (the VM, any Linux >= 3.17). The compositor imports it as shared memory.
//! * [`DmaHeapBacking`]: `/dev/dma_heap/<heap>` (the system heap on the phone, kernel >= 5.6): a real dma-buf the GPU /
//!   display engine can import without a copy. The mapper does `DMA_BUF_IOCTL_SYNC` around CPU access.
//! * [`AutoBacking`]: the dma-heap if it opens and allocates, memfd otherwise.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub trait Backing: Send + Sync + 'static {
    fn kind(&self) -> &'static str;
    /// A fresh, zeroed, mappable object of exactly `len` bytes (a multiple of 4096). `label` is for debugging.
    fn allocate(&self, len: u64, label: &str) -> io::Result<OwnedFd>;
}

pub struct MemfdBacking;

impl Backing for MemfdBacking {
    fn kind(&self) -> &'static str {
        "memfd"
    }

    fn allocate(&self, len: u64, label: &str) -> io::Result<OwnedFd> {
        let mut name: Vec<u8> = b"rbgralloc:".to_vec();
        name.extend(label.bytes().filter(|&b| b != 0 && b != b'/').take(200));
        name.push(0);
        // SAFETY: `name` is NUL terminated; the result is checked.
        let fd = unsafe { libc::memfd_create(name.as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh fd we own.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: plain syscall on our fd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // the size is part of the buffer's contract: nobody may grow or shrink it (a shrink would SIGBUS the other mappers)
        // SAFETY: plain fcntl on our fd.
        let r = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL) };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// `struct dma_heap_allocation_data` (linux/dma-heap.h)
#[repr(C)]
struct DmaHeapAllocationData {
    len: u64,
    fd: u32,
    fd_flags: u32,
    heap_flags: u64,
}

/// `DMA_HEAP_IOCTL_ALLOC = _IOWR('H', 0x0, struct dma_heap_allocation_data)`
const DMA_HEAP_IOCTL_ALLOC: u64 = 0xC018_4800;

pub struct DmaHeapBacking {
    path: PathBuf,
}

impl DmaHeapBacking {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        DmaHeapBacking { path: path.into() }
    }
    /// The system heap, if the device node exists and opens.
    pub fn system() -> Option<Self> {
        let b = DmaHeapBacking::new("/dev/dma_heap/system");
        OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC).open(&b.path).ok().map(|_| b)
    }
}

impl Backing for DmaHeapBacking {
    fn kind(&self) -> &'static str {
        "dma-heap"
    }

    fn allocate(&self, len: u64, _label: &str) -> io::Result<OwnedFd> {
        let heap = OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC).open(&self.path)?;
        let mut d = DmaHeapAllocationData { len, fd: 0, fd_flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32, heap_flags: 0 };
        // SAFETY: `d` is the struct the ioctl documents; the heap fd is open.
        let r = unsafe { libc::ioctl(heap.as_raw_fd(), DMA_HEAP_IOCTL_ALLOC as _, &mut d as *mut DmaHeapAllocationData) };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel returned a new fd in `d.fd`.
        Ok(unsafe { OwnedFd::from_raw_fd(d.fd as i32) })
    }
}

/// dma-heap when it works, memfd otherwise (the VM and any kernel without heaps).
pub struct AutoBacking {
    heap: Option<DmaHeapBacking>,
}

impl AutoBacking {
    pub fn new() -> Self {
        AutoBacking { heap: DmaHeapBacking::system() }
    }
}

impl Default for AutoBacking {
    fn default() -> Self {
        Self::new()
    }
}

impl Backing for AutoBacking {
    fn kind(&self) -> &'static str {
        if self.heap.is_some() { "auto(dma-heap, memfd fallback)" } else { "auto(memfd)" }
    }

    fn allocate(&self, len: u64, label: &str) -> io::Result<OwnedFd> {
        if let Some(h) = &self.heap {
            if let Ok(fd) = h.allocate(len, label) {
                return Ok(fd);
            }
        }
        MemfdBacking.allocate(len, label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memfd_is_zeroed_sealed_and_mappable() {
        let fd = MemfdBacking.allocate(8192, "unit/test").unwrap();
        // SAFETY: mapping our own fd and unmapping it.
        unsafe {
            let p = libc::mmap(std::ptr::null_mut(), 8192, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0);
            assert_ne!(p, libc::MAP_FAILED);
            assert_eq!(*(p as *const u8).add(8191), 0);
            *(p as *mut u8).add(100) = 7;
            libc::munmap(p, 8192);
            // sealed: growing / shrinking is refused
            assert_ne!(libc::ftruncate(fd.as_raw_fd(), 4096), 0);
            assert_ne!(libc::ftruncate(fd.as_raw_fd(), 16384), 0);
            let mut st: libc::stat = std::mem::zeroed();
            assert_eq!(libc::fstat(fd.as_raw_fd(), &mut st), 0);
            assert_eq!(st.st_size, 8192);
        }
    }

    #[test]
    fn auto_always_gives_something() {
        let b = AutoBacking::new();
        let fd = b.allocate(4096, "auto").unwrap();
        assert!(fd.as_raw_fd() >= 0);
    }
}
