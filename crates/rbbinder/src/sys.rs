//! The Linux binder UAPI (`include/uapi/linux/android/binder.h`) for 64-bit
//! targets: structs, ioctl numbers and the BC_/BR_ protocol words.

use std::mem::size_of;

// ---- ioctl number encoding (asm-generic: x86, arm, arm64, riscv) ----------

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u8, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr
}
const fn io(ty: u8, nr: u32) -> u32 {
    ioc(IOC_NONE, ty, nr, 0)
}
const fn ior(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(IOC_READ, ty, nr, size)
}
const fn iow(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(IOC_WRITE, ty, nr, size)
}
const fn iowr(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size)
}

// ---- structs ---------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderWriteRead {
    pub write_size: u64,
    pub write_consumed: u64,
    pub write_buffer: u64,
    pub read_size: u64,
    pub read_consumed: u64,
    pub read_buffer: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderVersion {
    pub protocol_version: i32,
}

/// `struct binder_transaction_data`. `target` is the handle (low 32 bits) for
/// BC_TRANSACTION, the node's pointer for BR_TRANSACTION.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderTransactionData {
    pub target: u64,
    pub cookie: u64,
    pub code: u32,
    pub flags: u32,
    pub sender_pid: i32,
    pub sender_euid: u32,
    pub data_size: u64,
    pub offsets_size: u64,
    pub buffer: u64,
    pub offsets: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderTransactionDataSecctx {
    pub tr: BinderTransactionData,
    pub secctx: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderPtrCookie {
    pub ptr: u64,
    pub cookie: u64,
}

/// `struct binder_handle_cookie` is `__attribute__((packed))`: 12 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct BinderHandleCookie {
    pub handle: u32,
    pub cookie: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FlatBinderObject {
    pub type_: u32,
    pub flags: u32,
    /// `binder` (a local node's pointer) or `handle` in the low 32 bits.
    pub binder: u64,
    pub cookie: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderFdObject {
    pub type_: u32,
    pub pad_flags: u32,
    pub fd: u64,
    pub cookie: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BinderExtendedError {
    pub id: u32,
    pub command: u32,
    pub param: i32,
}

/// `struct binderfs_device`, the argument of BINDER_CTL_ADD.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinderfsDeviceRequest {
    pub name: [u8; 256],
    pub major: u32,
    pub minor: u32,
}

impl BinderfsDeviceRequest {
    pub fn new(name: &str) -> Self {
        let mut r = BinderfsDeviceRequest { name: [0; 256], major: 0, minor: 0 };
        let b = name.as_bytes();
        let n = b.len().min(255);
        r.name[..n].copy_from_slice(&b[..n]);
        r
    }
}

// ---- object types ----------------------------------------------------------

const fn pack_chars(a: u8, b: u8, c: u8, d: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | d as u32
}
const B_TYPE_LARGE: u8 = 0x85;

pub const BINDER_TYPE_BINDER: u32 = pack_chars(b's', b'b', b'*', B_TYPE_LARGE);
pub const BINDER_TYPE_WEAK_BINDER: u32 = pack_chars(b'w', b'b', b'*', B_TYPE_LARGE);
pub const BINDER_TYPE_HANDLE: u32 = pack_chars(b's', b'h', b'*', B_TYPE_LARGE);
pub const BINDER_TYPE_WEAK_HANDLE: u32 = pack_chars(b'w', b'h', b'*', B_TYPE_LARGE);
pub const BINDER_TYPE_FD: u32 = pack_chars(b'f', b'd', b'*', B_TYPE_LARGE);
pub const BINDER_TYPE_FDA: u32 = pack_chars(b'f', b'd', b'a', B_TYPE_LARGE);
pub const BINDER_TYPE_PTR: u32 = pack_chars(b'p', b't', b'*', B_TYPE_LARGE);

pub const FLAT_BINDER_FLAG_PRIORITY_MASK: u32 = 0xff;
pub const FLAT_BINDER_FLAG_ACCEPTS_FDS: u32 = 0x100;
pub const FLAT_BINDER_FLAG_INHERIT_RT: u32 = 0x800;
pub const FLAT_BINDER_FLAG_TXN_SECURITY_CTX: u32 = 0x1000;

// transaction flags
pub const TF_ONE_WAY: u32 = 0x01;
pub const TF_ROOT_OBJECT: u32 = 0x04;
pub const TF_STATUS_CODE: u32 = 0x08;
pub const TF_ACCEPT_FDS: u32 = 0x10;
pub const TF_CLEAR_BUF: u32 = 0x20;
pub const TF_UPDATE_TXN: u32 = 0x40;

pub const BINDER_CURRENT_PROTOCOL_VERSION: i32 = 8;

// ---- ioctls ----------------------------------------------------------------

pub const BINDER_WRITE_READ: u32 = iowr(b'b', 1, size_of::<BinderWriteRead>());
pub const BINDER_SET_IDLE_TIMEOUT: u32 = iow(b'b', 3, size_of::<i64>());
pub const BINDER_SET_MAX_THREADS: u32 = iow(b'b', 5, size_of::<u32>());
pub const BINDER_SET_IDLE_PRIORITY: u32 = iow(b'b', 6, size_of::<i32>());
pub const BINDER_SET_CONTEXT_MGR: u32 = iow(b'b', 7, size_of::<i32>());
pub const BINDER_THREAD_EXIT: u32 = iow(b'b', 8, size_of::<i32>());
pub const BINDER_VERSION: u32 = iowr(b'b', 9, size_of::<BinderVersion>());
pub const BINDER_SET_CONTEXT_MGR_EXT: u32 = iow(b'b', 13, size_of::<FlatBinderObject>());
pub const BINDER_ENABLE_ONEWAY_SPAM_DETECTION: u32 = iow(b'b', 16, size_of::<u32>());
pub const BINDER_GET_EXTENDED_ERROR: u32 = iowr(b'b', 17, size_of::<BinderExtendedError>());
/// binderfs control device: add a device (`struct binderfs_device`).
pub const BINDER_CTL_ADD: u32 = iowr(b'b', 1, size_of::<BinderfsDeviceRequest>());

// ---- driver -> userspace (BR_*) -------------------------------------------

pub const BR_ERROR: u32 = ior(b'r', 0, size_of::<i32>());
pub const BR_OK: u32 = io(b'r', 1);
pub const BR_TRANSACTION_SEC_CTX: u32 = ior(b'r', 2, size_of::<BinderTransactionDataSecctx>());
pub const BR_TRANSACTION: u32 = ior(b'r', 2, size_of::<BinderTransactionData>());
pub const BR_REPLY: u32 = ior(b'r', 3, size_of::<BinderTransactionData>());
pub const BR_ACQUIRE_RESULT: u32 = ior(b'r', 4, size_of::<i32>());
pub const BR_DEAD_REPLY: u32 = io(b'r', 5);
pub const BR_TRANSACTION_COMPLETE: u32 = io(b'r', 6);
pub const BR_INCREFS: u32 = ior(b'r', 7, size_of::<BinderPtrCookie>());
pub const BR_ACQUIRE: u32 = ior(b'r', 8, size_of::<BinderPtrCookie>());
pub const BR_RELEASE: u32 = ior(b'r', 9, size_of::<BinderPtrCookie>());
pub const BR_DECREFS: u32 = ior(b'r', 10, size_of::<BinderPtrCookie>());
pub const BR_ATTEMPT_ACQUIRE: u32 = ior(b'r', 11, 8 + 16);
pub const BR_NOOP: u32 = io(b'r', 12);
pub const BR_SPAWN_LOOPER: u32 = io(b'r', 13);
pub const BR_FINISHED: u32 = io(b'r', 14);
pub const BR_DEAD_BINDER: u32 = ior(b'r', 15, size_of::<u64>());
pub const BR_CLEAR_DEATH_NOTIFICATION_DONE: u32 = ior(b'r', 16, size_of::<u64>());
pub const BR_FAILED_REPLY: u32 = io(b'r', 17);
pub const BR_FROZEN_REPLY: u32 = io(b'r', 18);
pub const BR_ONEWAY_SPAM_SUSPECT: u32 = io(b'r', 19);
pub const BR_TRANSACTION_PENDING_FROZEN: u32 = io(b'r', 20);

// ---- userspace -> driver (BC_*) -------------------------------------------

pub const BC_TRANSACTION: u32 = iow(b'c', 0, size_of::<BinderTransactionData>());
pub const BC_REPLY: u32 = iow(b'c', 1, size_of::<BinderTransactionData>());
pub const BC_ACQUIRE_RESULT: u32 = iow(b'c', 2, size_of::<i32>());
pub const BC_FREE_BUFFER: u32 = iow(b'c', 3, size_of::<u64>());
pub const BC_INCREFS: u32 = iow(b'c', 4, size_of::<u32>());
pub const BC_ACQUIRE: u32 = iow(b'c', 5, size_of::<u32>());
pub const BC_RELEASE: u32 = iow(b'c', 6, size_of::<u32>());
pub const BC_DECREFS: u32 = iow(b'c', 7, size_of::<u32>());
pub const BC_INCREFS_DONE: u32 = iow(b'c', 8, size_of::<BinderPtrCookie>());
pub const BC_ACQUIRE_DONE: u32 = iow(b'c', 9, size_of::<BinderPtrCookie>());
pub const BC_REGISTER_LOOPER: u32 = io(b'c', 11);
pub const BC_ENTER_LOOPER: u32 = io(b'c', 12);
pub const BC_EXIT_LOOPER: u32 = io(b'c', 13);
pub const BC_REQUEST_DEATH_NOTIFICATION: u32 = iow(b'c', 14, size_of::<BinderHandleCookie>());
pub const BC_CLEAR_DEATH_NOTIFICATION: u32 = iow(b'c', 15, size_of::<BinderHandleCookie>());
pub const BC_DEAD_BINDER_DONE: u32 = iow(b'c', 16, size_of::<u64>());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_the_kernel_abi() {
        assert_eq!(size_of::<BinderWriteRead>(), 48);
        assert_eq!(size_of::<BinderTransactionData>(), 64);
        assert_eq!(size_of::<BinderTransactionDataSecctx>(), 72);
        assert_eq!(size_of::<FlatBinderObject>(), 24);
        assert_eq!(size_of::<BinderFdObject>(), 24);
        assert_eq!(size_of::<BinderPtrCookie>(), 16);
        assert_eq!(size_of::<BinderHandleCookie>(), 12);
        assert_eq!(size_of::<BinderfsDeviceRequest>(), 264);
    }

    #[test]
    fn well_known_ioctl_and_command_values() {
        // Values as the kernel headers produce them on 64-bit.
        assert_eq!(BINDER_WRITE_READ, 0xc030_6201);
        assert_eq!(BINDER_VERSION, 0xc004_6209);
        assert_eq!(BINDER_SET_MAX_THREADS, 0x4004_6205);
        assert_eq!(BC_TRANSACTION, 0x4040_6300);
        assert_eq!(BC_REPLY, 0x4040_6301);
        assert_eq!(BC_ENTER_LOOPER, 0x630c);
        assert_eq!(BR_TRANSACTION, 0x8040_7202);
        assert_eq!(BR_REPLY, 0x8040_7203);
        assert_eq!(BR_NOOP, 0x720c);
        assert_eq!(BR_TRANSACTION_COMPLETE, 0x7206);
        assert_eq!(BC_FREE_BUFFER, 0x4008_6303);
        assert_eq!(BC_REQUEST_DEATH_NOTIFICATION, 0x400c_630e);
        assert_eq!(BR_DEAD_BINDER, 0x8008_720f);
    }

    #[test]
    fn object_type_tags() {
        assert_eq!(BINDER_TYPE_BINDER, 0x7362_2a85);
        assert_eq!(BINDER_TYPE_HANDLE, 0x7368_2a85);
        assert_eq!(BINDER_TYPE_FD, 0x6664_2a85);
    }
}
