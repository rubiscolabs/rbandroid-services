//! `rubisco_gralloc_handle_v1`: the 24 `int32`s that travel with the fds of a Rubisco graphic buffer
//! (`docs/core/rbsf.md` section 6, `rbsf::gbuf::RubiscoGralloc`).
//!
//! ```text
//! numFds  = num_planes (1..=4); fd i = the dmabuf/memfd of plane i (planes of one BO repeat a dup)
//! numInts = 24, all int32:
//!  [0] magic 0x52424742 "RBGB"   [1] version 1   [2] DRM fourcc   [3] num_planes (== numFds)
//!  [4..8) stride[4] bytes per row   [8..12) offset[4]   [12..16) size[4] (bytes of the plane)
//!  [16] modifier lo  [17] modifier hi   [18] pixel_stride (== GraphicBuffer.stride)   [19] HAL pixel format (as requested)
//!  [20] usage lo (informational)   [21] flags (bit0 protected)   [22] gralloc buffer id lo   [23] id hi
//! ```
//!
//! The v1 contract has no room for width/height/layers/name/the full usage or the mutable metadata, and rbsf's parser
//! insists on exactly 24 ints, so Rubisco keeps those in a **metadata page** at the end of the same dmabuf/memfd
//! ([`super::page`]); its position follows from the handle alone: `meta_offset = align_up(max(offset[i]+size[i]), 4096)`.
//! A compositor that only wants pixels ignores the page.

use super::format::{PAGE, align_up};

pub const MAGIC: i32 = 0x5242_4742;
pub const VERSION: i32 = 1;
pub const NUM_INTS: usize = 24;
pub const MAX_FDS: usize = 4;
pub const FLAG_PROTECTED: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HandleV1 {
    pub fourcc: u32,
    pub nplanes: u32,
    pub stride: [u32; 4],
    pub offset: [u32; 4],
    pub size: [u32; 4],
    pub modifier: u64,
    pub pixel_stride: u32,
    /// `HAL_PIXEL_FORMAT_*` as requested by the client (may be `IMPLEMENTATION_DEFINED`).
    pub hal_format: i32,
    pub usage_lo: u32,
    pub flags: u32,
    pub id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleError {
    BadMagic,
    BadVersion,
    BadIntCount,
    BadPlaneCount,
    BadPlane,
}

impl HandleV1 {
    pub fn to_ints(&self) -> [i32; NUM_INTS] {
        let mut v = [0i32; NUM_INTS];
        v[0] = MAGIC;
        v[1] = VERSION;
        v[2] = self.fourcc as i32;
        v[3] = self.nplanes as i32;
        for i in 0..4 {
            v[4 + i] = self.stride[i] as i32;
            v[8 + i] = self.offset[i] as i32;
            v[12 + i] = self.size[i] as i32;
        }
        v[16] = self.modifier as u32 as i32;
        v[17] = (self.modifier >> 32) as u32 as i32;
        v[18] = self.pixel_stride as i32;
        v[19] = self.hal_format;
        v[20] = self.usage_lo as i32;
        v[21] = self.flags as i32;
        v[22] = self.id as u32 as i32;
        v[23] = (self.id >> 32) as u32 as i32;
        v
    }

    /// Parses and validates the first 24 ints of a (raw or imported) handle that carries `nfds` fds. Hostile input must
    /// not panic or produce an out-of-range plane.
    pub fn from_ints(ints: &[i32], nfds: usize) -> Result<HandleV1, HandleError> {
        if ints.len() < NUM_INTS {
            return Err(HandleError::BadIntCount);
        }
        if ints[0] != MAGIC {
            return Err(HandleError::BadMagic);
        }
        if ints[1] != VERSION {
            return Err(HandleError::BadVersion);
        }
        let np = ints[3];
        if !(1..=MAX_FDS as i32).contains(&np) || np as usize != nfds {
            return Err(HandleError::BadPlaneCount);
        }
        let mut h = HandleV1 {
            fourcc: ints[2] as u32,
            nplanes: np as u32,
            modifier: (ints[16] as u32 as u64) | ((ints[17] as u32 as u64) << 32),
            pixel_stride: ints[18] as u32,
            hal_format: ints[19],
            usage_lo: ints[20] as u32,
            flags: ints[21] as u32,
            id: (ints[22] as u32 as u64) | ((ints[23] as u32 as u64) << 32),
            ..Default::default()
        };
        for i in 0..4 {
            h.stride[i] = ints[4 + i] as u32;
            h.offset[i] = ints[8 + i] as u32;
            h.size[i] = ints[12 + i] as u32;
            let used = i < np as usize;
            if used {
                // 31 bit values: they were int32 on the wire and the allocator never makes a negative one
                if ints[4 + i] <= 0 || ints[8 + i] < 0 || ints[12 + i] <= 0 {
                    return Err(HandleError::BadPlane);
                }
                if (h.offset[i] as u64 + h.size[i] as u64) > i32::MAX as u64 {
                    return Err(HandleError::BadPlane);
                }
            } else if h.stride[i] != 0 || h.offset[i] != 0 || h.size[i] != 0 {
                return Err(HandleError::BadPlane);
            }
        }
        if h.pixel_stride == 0 {
            return Err(HandleError::BadPlane);
        }
        Ok(h)
    }

    /// End of the last plane.
    pub fn data_end(&self) -> u64 {
        (0..self.nplanes as usize).map(|i| self.offset[i] as u64 + self.size[i] as u64).max().unwrap_or(0)
    }

    /// Where the metadata page starts in the buffer object.
    pub fn meta_offset(&self) -> u64 {
        align_up(self.data_end(), PAGE as u64)
    }

    pub fn protected(&self) -> bool {
        self.flags & FLAG_PROTECTED != 0
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn sample() -> HandleV1 {
        HandleV1 {
            fourcc: u32::from_le_bytes(*b"NV12"),
            nplanes: 2,
            stride: [1280, 1280, 0, 0],
            offset: [0, 921_600, 0, 0],
            size: [921_600, 460_800, 0, 0],
            modifier: 0x0123_4567_89ab_cdef,
            pixel_stride: 1280,
            hal_format: 0x23,
            usage_lo: 0x1_0933,
            flags: 0,
            id: 0xfeed_beef_0000_0007,
        }
    }

    /// Golden ints: the exact layout of `docs/core/rbsf.md` section 6, written out by hand.
    #[test]
    fn golden_ints_match_the_documented_layout() {
        let ints = sample().to_ints();
        let want: [i32; 24] = [
            0x5242_4742,
            1,
            0x3231_564e, // "NV12" little endian
            2,
            1280,
            1280,
            0,
            0,
            0,
            921_600,
            0,
            0,
            921_600,
            460_800,
            0,
            0,
            0x89ab_cdefu32 as i32,
            0x0123_4567,
            1280,
            0x23,
            0x1_0933,
            0,
            0x0000_0007,
            0xfeed_beefu32 as i32,
        ];
        assert_eq!(ints, want);
    }

    #[test]
    fn round_trip() {
        let h = sample();
        assert_eq!(HandleV1::from_ints(&h.to_ints(), 2), Ok(h));
        // an imported handle carries extra process-local ints after the 24
        let mut long = std::vec::Vec::from(h.to_ints());
        long.extend([0x1234, 5, 6, 7]);
        assert_eq!(HandleV1::from_ints(&long, 2), Ok(h));
    }

    #[test]
    fn meta_offset_follows_the_planes() {
        let h = sample();
        assert_eq!(h.data_end(), 921_600 + 460_800);
        assert_eq!(h.meta_offset(), 1_384_448); // align_up(1382400, 4096)
    }

    #[test]
    fn rbsf_make_ints_is_the_same_thing() {
        // crates/rbsf/src/gbuf.rs RubiscoGralloc::make_ints writes exactly the fields above in the same order
        let mut want = [0i32; 24];
        want[0] = 0x5242_4742;
        want[1] = 1;
        want[2] = u32::from_le_bytes(*b"AB24") as i32;
        want[3] = 1;
        want[4] = 4352;
        want[12] = 10_000_000;
        want[18] = 1088;
        want[19] = 1;
        want[20] = 0x933;
        want[22] = 0x1234;
        let h = HandleV1 {
            fourcc: u32::from_le_bytes(*b"AB24"),
            nplanes: 1,
            stride: [4352, 0, 0, 0],
            offset: [0; 4],
            size: [10_000_000, 0, 0, 0],
            modifier: 0,
            pixel_stride: 1088,
            hal_format: 1,
            usage_lo: 0x933,
            flags: 0,
            id: 0x1234,
        };
        assert_eq!(h.to_ints(), want);
    }

    #[test]
    fn hostile_input_is_refused() {
        let good = sample().to_ints();
        assert_eq!(HandleV1::from_ints(&good[..23], 2), Err(HandleError::BadIntCount));
        assert_eq!(HandleV1::from_ints(&good, 1), Err(HandleError::BadPlaneCount));
        assert_eq!(HandleV1::from_ints(&good, 0), Err(HandleError::BadPlaneCount));
        let mut b = good;
        b[0] ^= 1;
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadMagic));
        let mut b = good;
        b[1] = 2;
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadVersion));
        let mut b = good;
        b[3] = 5;
        assert_eq!(HandleV1::from_ints(&b, 5), Err(HandleError::BadPlaneCount));
        let mut b = good;
        b[4] = 0; // zero stride
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadPlane));
        let mut b = good;
        b[8] = -1; // negative offset
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadPlane));
        let mut b = good;
        b[12] = i32::MAX; // offset + size overflows int32
        b[8] = 1;
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadPlane));
        let mut b = good;
        b[6] = 64; // a stride in an unused plane
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadPlane));
        let mut b = good;
        b[18] = 0;
        assert_eq!(HandleV1::from_ints(&b, 2), Err(HandleError::BadPlane));
        // every single-int mutation must be handled without a panic
        for i in 0..24 {
            for v in [0, -1, 1, i32::MIN, i32::MAX, 0x7fff_0000] {
                let mut m = good;
                m[i] = v;
                let _ = HandleV1::from_ints(&m, 2);
            }
        }
    }
}
