//! The part of the Rubisco gralloc that is pure and `no_std`: pixel formats and their layout, the
//! `rubisco_gralloc_handle_v1` ints, the metadata page and the standard metadata codecs.
//!
//! This directory is compiled twice: as `rbgralloc::shared` (the allocator service, tests) and, through `#[path]`, into the
//! bionic mapper library (`mapper/`), so both sides agree by construction. Nothing here may use `std` or `alloc`.

pub mod format;
pub mod handle;
pub mod meta;
pub mod page;

