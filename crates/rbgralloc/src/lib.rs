//! Rubisco's graphics buffer HAL pair for Android 16 (`docs/core/rbgralloc.md`):
//!
//! * the AIDL allocator service `android.hardware.graphics.allocator.IAllocator/default` ([`service`], [`alloc`], [`backing`], [`wire`]);
//! * [`shared`]: the pure `no_std` core (formats, `rubisco_gralloc_handle_v1`, the metadata page, the standard metadata
//!   codecs) that is also compiled into the AIMapper stable-C library `mapper.rubisco.so` (`mapper/`, a separate
//!   bionic cdylib crate).

pub mod alloc;
pub mod backing;
pub mod golden;
pub mod service;
pub mod shared;
pub mod wire;

pub use alloc::{AllocError, Allocator, Descriptor, MAPPER_SUFFIX};
pub use backing::{AutoBacking, Backing, DmaHeapBacking, MemfdBacking};
pub use service::{AllocatorService, SERVICE_NAME};
