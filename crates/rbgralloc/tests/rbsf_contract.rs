//! The consumer side of the contract: what `rbsf` makes of a buffer our allocator produced. The buffer is built exactly as
//! libgui would send it in a transaction (`GraphicBuffer::flatten`: GB01 header + the handle's ints + the fds), read back
//! with rbsf's `GraphicBuffer::read` and interpreted by `RubiscoGralloc` (`rubisco_gralloc_handle_v1`).

use std::os::fd::AsRawFd;
use std::sync::Arc;

use rbbinder::Parcel;
use rbgralloc::alloc::Descriptor;
use rbgralloc::shared::format::{self, hal, usage};
use rbgralloc::shared::page;
use rbgralloc::{Allocator, MemfdBacking};
use rbsf::gbuf::{GraphicBuffer, GrallocLayout, NativeHandle, RubiscoGralloc};

fn desc(w: i32, h: i32, f: i32, u: u64) -> Descriptor {
    Descriptor { name: b"rbsf-contract".to_vec(), width: w, height: h, layer_count: 1, format: f, usage: u, ..Default::default() }
}

/// Allocate, then do what GraphicBuffer.cpp does on the client (flatten) and rbsf does on the server (read + parse).
fn through_the_wire(d: &Descriptor) -> (GraphicBuffer, rbsf::gbuf::DmabufDesc, format::Layout) {
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(d).unwrap();
    let fmt = format::resolve_format(d.format, d.usage);
    let layout = format::compute_layout(d.width as u32, d.height as u32, fmt).unwrap();
    let gb = GraphicBuffer {
        width: d.width,
        height: d.height,
        stride: b.stride,
        format: d.format,
        layer_count: 1,
        usage: d.usage,
        id: 0x1234_0000_0001,
        generation: 0,
        handle: Some(NativeHandle { fds: b.fds.into_iter().map(Arc::new).collect(), ints: b.ints.to_vec() }),
    };
    let mut p = Parcel::new();
    gb.write(&mut p).unwrap();
    p.rewind();
    let got = GraphicBuffer::read(&mut p).unwrap();
    let dd = RubiscoGralloc.parse(&got).expect("rbsf parses our handle");
    (got, dd, layout)
}

#[test]
fn rgba_buffer_is_understood_by_rbsf() {
    let (gb, dd, l) = through_the_wire(&desc(1080, 2340, hal::RGBX_8888, 0x933));
    assert_eq!((gb.width, gb.height, gb.stride, gb.format, gb.layer_count, gb.usage), (1080, 2340, 1088, hal::RGBX_8888, 1, 0x933));
    let h = gb.handle.as_ref().unwrap();
    assert_eq!((h.fds.len(), h.ints.len()), (1, 24), "numFds = planes, numInts = 24");
    assert_eq!((dd.width, dd.height), (1080, 2340));
    assert_eq!(dd.drm_fourcc, u32::from_le_bytes(*b"XB24"));
    assert_eq!(dd.modifier, 0);
    assert!(!dd.protected);
    assert_eq!(dd.planes.len(), 1);
    assert_eq!((dd.planes[0].fd_index, dd.planes[0].offset, dd.planes[0].stride), (0, 0, 1088 * 4));
    assert_eq!(dd.planes[0].size, l.planes[0].size);
    // the dmabuf is big enough for what rbsf will import: offset + stride * height <= the object
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on an fd we hold.
    unsafe { libc::fstat(h.fds[0].as_raw_fd(), &mut st) };
    assert!(dd.planes[0].offset as u64 + dd.planes[0].stride as u64 * dd.height as u64 <= st.st_size as u64);
    assert_ne!(dd.gralloc_id, 0, "the compositor can key its caches by the gralloc id");
}

#[test]
fn gralloc_id_in_the_handle_is_the_id_in_the_metadata_page() {
    let (gb, dd, l) = through_the_wire(&desc(64, 64, hal::RGBA_8888, 0x33));
    let h = gb.handle.as_ref().unwrap();
    // SAFETY: mapping the page of the object we hold.
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ, libc::MAP_SHARED, h.fds[0].as_raw_fd(), l.meta_offset as libc::off_t);
        assert_ne!(p, libc::MAP_FAILED);
        assert_eq!(page::parse(p as *const u8, 4096).unwrap().id, dd.gralloc_id);
        libc::munmap(p, 4096);
    }
}

#[test]
fn multi_plane_formats_have_one_fd_per_plane() {
    for (f, np) in [(hal::YCBCR_420_888, 2usize), (hal::YCRCB_420_SP, 2), (hal::YV12, 3), (hal::YCBCR_P010, 2)] {
        let (gb, dd, l) = through_the_wire(&desc(642, 480, f, usage::VIDEO_ENCODER | 0x33));
        assert_eq!(gb.handle.as_ref().unwrap().fds.len(), np, "{f:#x}");
        assert_eq!(dd.planes.len(), np);
        for (i, p) in dd.planes.iter().enumerate() {
            assert_eq!((p.fd_index, p.offset, p.stride), (i, l.planes[i].offset, l.planes[i].stride), "{f:#x} plane {i}");
        }
        assert_eq!(dd.drm_fourcc, l.fourcc);
    }
}

#[test]
fn every_supported_format_parses() {
    for &f in format::SUPPORTED_FORMATS {
        let (w, h) = if f == hal::BLOB { (1000, 1) } else { (70, 33) };
        let (_, dd, _) = through_the_wire(&desc(w, h, f, usage::GPU_TEXTURE | 0x33));
        assert!(!dd.planes.is_empty(), "{f:#x}");
    }
}

#[test]
fn a_foreign_handle_is_refused_by_rbsf_not_misread() {
    // an int mutated after the allocator: rbsf must refuse magic/version/plane count problems rather than import garbage
    let (mut gb, _, _) = through_the_wire(&desc(32, 32, hal::RGBA_8888, 0));
    gb.handle.as_mut().unwrap().ints[0] ^= 1;
    assert!(RubiscoGralloc.parse(&gb).is_err());
}
