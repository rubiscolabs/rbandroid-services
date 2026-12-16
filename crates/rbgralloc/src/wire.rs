//! The AIDL wire forms of `android.hardware.graphics.allocator` (NDK/C++ backend, what libui's `Gralloc5.cpp` speaks):
//!
//! * a parcelable-typed argument or array element is `int32 1` (non-null) + `int32 size` (counted from itself) + fields;
//! * `byte[128] name` is `int32 128` + 128 raw bytes; `String` is a String16;
//! * `ParcelFileDescriptor` array element = `int32 1` (non-null) + `int32 0` (no comm channel) + the fd object
//!   (`AParcel_writeParcelFileDescriptor`, `Parcel::writeParcelFileDescriptor`);
//! * `NativeHandle { ParcelFileDescriptor[] fds; int[] ints }` and
//!   `AllocationResult { int stride; NativeHandle[] buffers }` are structured parcelables.

use std::os::fd::AsFd;

use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel};

use crate::alloc::{Buffer, Descriptor};

/// Reads `int32 marker` + `BufferDescriptorInfo`.
pub fn read_descriptor(p: &mut Parcel) -> PResult<Descriptor> {
    if p.read_i32()? == 0 {
        return Err(UNEXPECTED_NULL);
    }
    let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
    let more = |p: &Parcel| p.data_position() < end;
    let mut d = Descriptor::default();
    // a newer writer may have appended fields, an older one may have fewer: fields past the end keep their defaults
    if more(p) {
        let name = p.read_byte_array()?.unwrap_or_default();
        // "recommended that implementations proactively do name[127] = 0": cut at the first NUL, never trust the rest
        d.name = name.iter().take(127).copied().take_while(|&c| c != 0).collect();
    }
    if more(p) {
        d.width = p.read_i32()?;
    }
    if more(p) {
        d.height = p.read_i32()?;
    }
    if more(p) {
        d.layer_count = p.read_i32()?;
    }
    if more(p) {
        d.format = p.read_i32()?;
    }
    if more(p) {
        d.usage = p.read_i64()? as u64;
    }
    if more(p) {
        d.reserved_size = p.read_i64()?;
    }
    if more(p) {
        let n = p.read_i32()?;
        if n > 0 {
            if n as usize > 64 || n as usize * 4 > p.data_avail() {
                return Err(BAD_VALUE);
            }
            for _ in 0..n {
                if p.read_i32()? == 0 {
                    return Err(UNEXPECTED_NULL);
                }
                let e = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
                let name = p.read_string16()?.unwrap_or_default();
                let value = if p.data_position() < e { p.read_i64()? } else { 0 };
                p.skip_to(e)?;
                d.additional_options.push((name, value));
            }
        }
    }
    p.skip_to(end)?;
    Ok(d)
}

/// Writes an `AllocationResult` (return value: marker + parcelable).
pub fn write_allocation_result(r: &mut Parcel, stride: i32, bufs: &[Buffer]) -> PResult<()> {
    r.write_i32(1);
    let s = r.begin_parcelable();
    r.write_i32(stride);
    r.write_i32(bufs.len() as i32);
    for b in bufs {
        r.write_i32(1);
        let e = r.begin_parcelable();
        r.write_i32(b.fds.len() as i32);
        for fd in &b.fds {
            r.write_i32(1);
            r.write_i32(0);
            r.write_file_descriptor(fd.as_fd())?;
        }
        r.write_i32(b.ints.len() as i32);
        for &i in &b.ints {
            r.write_i32(i);
        }
        r.end_parcelable(e);
    }
    r.end_parcelable(s);
    Ok(())
}

/// Client side (tests, `gralloc_probe`): writes `marker + BufferDescriptorInfo`.
pub fn write_descriptor(p: &mut Parcel, d: &Descriptor) {
    p.write_i32(1);
    let s = p.begin_parcelable();
    let mut name = [0u8; 128];
    let n = d.name.len().min(127);
    name[..n].copy_from_slice(&d.name[..n]);
    p.write_byte_array(Some(&name));
    p.write_i32(d.width);
    p.write_i32(d.height);
    p.write_i32(d.layer_count);
    p.write_i32(d.format);
    p.write_i64(d.usage as i64);
    p.write_i64(d.reserved_size);
    p.write_i32(d.additional_options.len() as i32);
    for (n, v) in &d.additional_options {
        p.write_i32(1);
        let e = p.begin_parcelable();
        p.write_string16(Some(n));
        p.write_i64(*v);
        p.end_parcelable(e);
    }
    p.end_parcelable(s);
}

/// Client side: reads an `AllocationResult` (marker + parcelable) into `(stride, [(fds, ints)])`.
pub fn read_allocation_result(r: &mut Parcel) -> PResult<(i32, Vec<(Vec<std::os::fd::OwnedFd>, Vec<i32>)>)> {
    if r.read_i32()? == 0 {
        return Err(UNEXPECTED_NULL);
    }
    let end = r.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
    let stride = r.read_i32()?;
    let n = r.read_i32()?;
    if n < 0 || n as usize > 64 {
        return Err(BAD_VALUE);
    }
    let mut out = vec![];
    for _ in 0..n {
        if r.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        let be = r.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        let nf = r.read_i32()?;
        if !(0..=16).contains(&nf) {
            return Err(BAD_VALUE);
        }
        let mut fds = vec![];
        for _ in 0..nf {
            if r.read_i32()? == 0 {
                return Err(UNEXPECTED_NULL);
            }
            let has_comm = r.read_i32()?;
            fds.push(r.read_file_descriptor()?);
            if has_comm != 0 {
                let _ = r.read_file_descriptor()?;
            }
        }
        let ni = r.read_i32()?;
        if ni < 0 || ni as usize * 4 > r.data_avail() {
            return Err(BAD_VALUE);
        }
        let ints = (0..ni).map(|_| r.read_i32()).collect::<PResult<Vec<_>>>()?;
        r.skip_to(be)?;
        out.push((fds, ints));
    }
    r.skip_to(end)?;
    Ok((stride, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc::Allocator;
    use crate::backing::MemfdBacking;
    use crate::shared::format::hal;

    fn d() -> Descriptor {
        Descriptor { name: b"layer".to_vec(), width: 100, height: 50, layer_count: 1, format: hal::RGBA_8888, usage: 0x1_0000_0933, reserved_size: 24, additional_options: vec![] }
    }

    #[test]
    fn descriptor_round_trip() {
        let mut p = Parcel::new();
        write_descriptor(&mut p, &d());
        p.rewind();
        assert_eq!(read_descriptor(&mut p).unwrap(), d());
        assert_eq!(p.data_avail(), 0);
    }

    /// Golden bytes of one BufferDescriptorInfo as the NDK backend writes it (marker, size, byte[128], 4 ints, 2 longs, empty array).
    #[test]
    fn descriptor_golden_layout() {
        let mut p = Parcel::new();
        write_descriptor(&mut p, &d());
        let b = p.data();
        let w = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        assert_eq!(w(0), 1, "non-null marker");
        assert_eq!(w(4), 4 + 4 + 128 + 4 * 4 + 8 + 8 + 4, "size counted from the size word");
        assert_eq!(w(8), 128, "byte[128] length");
        assert_eq!(&b[12..17], b"layer");
        assert_eq!(w(8 + 4 + 128), 100);
        assert_eq!(w(8 + 4 + 128 + 4), 50);
        assert_eq!(w(8 + 4 + 128 + 8), 1);
        assert_eq!(w(8 + 4 + 128 + 12), hal::RGBA_8888);
        assert_eq!(i64::from_le_bytes(b[8 + 4 + 128 + 16..8 + 4 + 128 + 24].try_into().unwrap()), 0x1_0000_0933);
        assert_eq!(i64::from_le_bytes(b[8 + 4 + 128 + 24..8 + 4 + 128 + 32].try_into().unwrap()), 24);
        assert_eq!(w(8 + 4 + 128 + 32), 0, "no additional options");
        assert_eq!(b.len(), 8 + 4 + 128 + 36);
    }

    #[test]
    fn options_and_hostile_descriptors() {
        let mut dd = d();
        dd.additional_options = vec![("android.hardware.graphics.common.Compression".into(), 1)];
        let mut p = Parcel::new();
        write_descriptor(&mut p, &dd);
        p.rewind();
        assert_eq!(read_descriptor(&mut p).unwrap(), dd);
        // a descriptor whose name has no NUL and 128 bytes of 'a': cut at 127
        let mut p = Parcel::new();
        let mut x = d();
        x.name = vec![b'a'; 200];
        write_descriptor(&mut p, &x);
        p.rewind();
        assert_eq!(read_descriptor(&mut p).unwrap().name.len(), 127);
        // null marker, truncated parcel, absurd option count
        let mut p = Parcel::new();
        p.write_i32(0);
        p.rewind();
        assert_eq!(read_descriptor(&mut p).err(), Some(UNEXPECTED_NULL));
        let mut p = Parcel::new();
        write_descriptor(&mut p, &d());
        let cut = Parcel::from_bytes(p.data()[..60].to_vec());
        let mut cut = cut;
        assert!(read_descriptor(&mut cut).is_err());
        let mut p = Parcel::new();
        p.write_i32(1);
        let s = p.begin_parcelable();
        p.write_byte_array(Some(&[0u8; 128]));
        for _ in 0..4 {
            p.write_i32(1);
        }
        p.write_i64(0);
        p.write_i64(0);
        p.write_i32(1_000_000);
        p.end_parcelable(s);
        p.rewind();
        assert!(read_descriptor(&mut p).is_err());
    }

    #[test]
    fn allocation_result_round_trip_in_process() {
        let a = Allocator::new(MemfdBacking);
        let b = a.allocate(&d()).unwrap();
        let ints = b.ints;
        let mut r = Parcel::new();
        write_allocation_result(&mut r, b.stride, &[b]).unwrap();
        // the parcel owns dups of the fds: read them back as a client would
        let objects = r.has_file_descriptors();
        assert!(objects);
        r.rewind();
        let (stride, bufs) = read_allocation_result(&mut r).unwrap();
        assert_eq!(stride, 128);
        assert_eq!(bufs.len(), 1);
        assert_eq!(bufs[0].0.len(), 1);
        assert_eq!(bufs[0].1, ints.to_vec());
    }
}
