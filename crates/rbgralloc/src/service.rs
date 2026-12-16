//! `android.hardware.graphics.allocator.IAllocator/default` as a binder service (version 2 of the AIDL interface).
//!
//! Transaction codes (`FIRST_CALL_TRANSACTION + n`, the order of `IAllocator.aidl`, checked against the frozen V2 dump):
//! `1 allocate(byte[] descriptor, int count)` (deprecated: only for HIDL mapper 4; we throw UNSUPPORTED),
//! `2 allocate2(BufferDescriptorInfo, int count)`, `3 isSupported(BufferDescriptorInfo)`,
//! `4 getIMapperLibrarySuffix()`, plus the generated `getInterfaceVersion` (`0x00ffffff`) and `getInterfaceHash`
//! (`0x00fffffe`). Errors are `EX_SERVICE_SPECIFIC` with an `AllocationError` code (`Gralloc5.cpp` maps them).

use std::sync::Arc;

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, STABILITY_VINTF};

use crate::alloc::{AllocError, Allocator, MAPPER_SUFFIX};
use crate::wire;

pub const DESCRIPTOR: &str = "android.hardware.graphics.allocator.IAllocator";
pub const SERVICE_NAME: &str = "android.hardware.graphics.allocator.IAllocator/default";
/// The version of `android.hardware.graphics.allocator` this implements (V2 = `allocate2` + `AIMAPPER_VERSION_5`).
pub const VERSION: i32 = 2;
/// `aidl_api/.../2/.hash` of the frozen V2 interface.
pub const HASH: &str = "9499fec09c544e9de5be3c87125721600f8ade66";

pub const CODE_ALLOCATE: u32 = 1;
pub const CODE_ALLOCATE2: u32 = 2;
pub const CODE_IS_SUPPORTED: u32 = 3;
pub const CODE_GET_SUFFIX: u32 = 4;
/// `FIRST_CALL_TRANSACTION + 16777214`
pub const CODE_GET_VERSION: u32 = 0x00ff_ffff;
/// `FIRST_CALL_TRANSACTION + 16777213`
pub const CODE_GET_HASH: u32 = 0x00ff_fffe;

/// Most buffers one `allocate2` may ask for.
pub const MAX_COUNT: i32 = 32;

pub struct AllocatorService {
    alloc: Arc<Allocator>,
    pub trace: bool,
}

impl AllocatorService {
    pub fn new(alloc: Arc<Allocator>) -> Arc<Self> {
        Arc::new(AllocatorService { alloc, trace: std::env::var_os("RBGRALLOC_TRACE").is_some() })
    }

    pub fn binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::Local(self.clone())
    }

    /// Registers `IAllocator/default` with the service manager `sm`.
    pub fn register(self: &Arc<Self>, sm: &SpIBinder) -> rbbinder::Result<()> {
        add_service(sm, SERVICE_NAME, self.binder())
    }

    fn fail(reply: &mut Parcel, e: AllocError, what: &str) -> StatusT {
        Status::ServiceSpecific { code: e as i32, message: what.to_string() }.write_header(reply);
        OK
    }
}

/// `IServiceManager::addService(name, binder, allowIsolated=false, dumpPriority=DEFAULT)`.
pub fn add_service(sm: &SpIBinder, name: &str, binder: SpIBinder) -> rbbinder::Result<()> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    d.write_strong_binder(Some(&binder));
    d.write_bool(false);
    d.write_i32(0x8);
    let mut r = sm.transact(5, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

impl Remotable for AllocatorService {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn stability(&self) -> i32 {
        // `@VintfStability`: the generated BnAllocator calls AIBinder_markVintfStability
        STABILITY_VINTF
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        match code {
            rbbinder::binder::DUMP_TRANSACTION => return OK,
            CODE_GET_VERSION | CODE_GET_HASH | CODE_ALLOCATE | CODE_ALLOCATE2 | CODE_IS_SUPPORTED | CODE_GET_SUFFIX => {}
            _ => return UNKNOWN_TRANSACTION,
        }
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        match code {
            CODE_GET_VERSION => {
                reply.write_no_exception();
                reply.write_i32(VERSION);
                OK
            }
            CODE_GET_HASH => {
                reply.write_no_exception();
                reply.write_str16(HASH);
                OK
            }
            CODE_GET_SUFFIX => {
                reply.write_no_exception();
                reply.write_str16(MAPPER_SUFFIX);
                OK
            }
            CODE_ALLOCATE => Self::fail(reply, AllocError::Unsupported, "allocate(byte[]) is HIDL IMapper 4 only: use allocate2"),
            CODE_IS_SUPPORTED => {
                let Ok(d) = wire::read_descriptor(data) else { return BAD_VALUE };
                let ok = self.alloc.is_supported(&d);
                if self.trace {
                    eprintln!("rbgralloc: isSupported {}x{} fmt={:#x} usage={:#x} -> {ok}", d.width, d.height, d.format, d.usage);
                }
                reply.write_no_exception();
                reply.write_bool(ok);
                OK
            }
            CODE_ALLOCATE2 => {
                let Ok(d) = wire::read_descriptor(data) else { return BAD_VALUE };
                let Ok(count) = data.read_i32() else { return BAD_VALUE };
                if !(1..=MAX_COUNT).contains(&count) {
                    return Self::fail(reply, AllocError::BadDescriptor, "bad buffer count");
                }
                let mut bufs = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    match self.alloc.allocate(&d) {
                        Ok(b) => bufs.push(b),
                        Err(e) => {
                            if self.trace {
                                eprintln!("rbgralloc: allocate2 {}x{} fmt={:#x} usage={:#x} -> {e:?}", d.width, d.height, d.format, d.usage);
                            }
                            return Self::fail(reply, e, "allocation failed");
                        }
                    }
                }
                let stride = bufs[0].stride;
                if self.trace {
                    let id = u64::from(bufs[0].ints[22] as u32) | (u64::from(bufs[0].ints[23] as u32) << 32);
                    eprintln!(
                        "rbgralloc: allocate2 '{}' {}x{} fmt={:#x} usage={:#x} -> stride={stride} fds={} id={id:#x} (uid {})",
                        String::from_utf8_lossy(&d.name),
                        d.width,
                        d.height,
                        d.format,
                        d.usage,
                        bufs[0].fds.len(),
                        rbbinder::calling_uid()
                    );
                }
                reply.write_no_exception();
                match wire::write_allocation_result(reply, stride, &bufs) {
                    Ok(()) => OK,
                    Err(e) => e,
                }
            }
            _ => UNKNOWN_TRANSACTION,
        }
    }
}
