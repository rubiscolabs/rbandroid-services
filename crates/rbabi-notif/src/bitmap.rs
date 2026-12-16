//! `android.graphics.Bitmap` (and `Gainmap`) as `Bitmap.writeToParcel` puts them in a parcel.
//!
//! Sources (Android 16 QPR2): `Bitmap.java:2492` (`writeToParcel`: native part, then `writeBoolean(hasGainmap)`
//! and `writeTypedObject(gainmap)`), `libs/hwui/jni/Bitmap.cpp:1005` (`Bitmap_writeToParcel`, AParcel API),
//! `:772` (`writeBlob`), `:764` (`writeBlobFromFd`), `:719` (`readBlob`), `libs/hwui/jni/ScopedParcel.cpp`
//! (`writeData` = `AParcel_writeByteArray`), `Gainmap.java:398` + `libs/hwui/jni/Gainmap.cpp:231`.
//!
//! ```text
//!   int32 isMutable, int32 colorType, int32 alphaType
//!   byte[] colorSpace          int32 N (-1 = none) + N bytes padded to 4   (SkColorSpace::serialize)
//!   int32 width, height, rowBytes, density
//!   int64 sourceId (the bitmap id), int64 parcelId
//!   blob:  int32 type  0 = IN_PLACE: byte[] pixels (int32 size + bytes padded)
//!                      1 = ASHMEM:   int32 size, int32 1 (non-null ParcelFileDescriptor), int32 0 (no comm fd), fd object
//!   boolean hasGainmap [, int32 1, Gainmap]
//!   Gainmap: int32 1 + Bitmap (typed object of the contents), then 18 words (15 floats of the
//!            ratioMin/ratioMax/gamma/epsilonSdr/epsilonHdr RGB triples, displayRatioSdr, displayRatioHdr, baseImageType)
//! ```
//!
//! The pixel data is carried as given: inline bytes or a (dup'd) descriptor of the shared memory; this
//! crate never decodes pixels.

use rbabi_app::FdHandle;
use rbbinder::Parcel;
use rbbinder::status::*;

use crate::util::*;

/// `BlobType` of `ScopedParcel.h`.
pub const BLOB_IN_PLACE: i32 = 0;
pub const BLOB_ASHMEM: i32 = 1;

/// The pixel storage of a parceled bitmap.
#[derive(Debug, Clone, PartialEq)]
pub enum BitmapBlob {
    /// The pixels inline in the parcel (small bitmaps, or a parcel that may not carry fds).
    InPlace(Vec<u8>),
    /// A shared memory region (ashmem/memfd): `size` bytes readable through `fd`.
    Ashmem { size: i32, fd: FdHandle },
}

/// `android.graphics.Gainmap`.
#[derive(Debug, Clone, PartialEq)]
pub struct Gainmap {
    pub contents: Option<Bitmap>,
    /// The 18 words after the contents (floats as raw bits, then `baseImageType`).
    pub info: [u32; 18],
}

/// `android.graphics.Bitmap`.
#[derive(Debug, Clone, PartialEq)]
pub struct Bitmap {
    pub is_mutable: bool,
    /// `SkColorType` (`kN32` = 4 on little endian Android, `kRGBA_F16` = 5, `kRGB_565` = 3, `kAlpha_8` = 1...).
    pub color_type: i32,
    pub alpha_type: i32,
    pub color_space: Option<Vec<u8>>,
    pub width: i32,
    pub height: i32,
    pub row_bytes: i32,
    pub density: i32,
    pub source_id: i64,
    pub parcel_id: i64,
    pub blob: BitmapBlob,
    pub gainmap: Option<Box<Gainmap>>,
}

impl Bitmap {
    /// A small inline bitmap (tests, tools).
    pub fn in_place(width: i32, height: i32, color_type: i32, pixels: Vec<u8>) -> Bitmap {
        let bpp = if color_type == 5 { 8 } else if color_type == 3 || color_type == 2 { 2 } else if color_type == 1 { 1 } else { 4 };
        Bitmap {
            is_mutable: false,
            color_type,
            alpha_type: 2,
            color_space: None,
            width,
            height,
            row_bytes: width * bpp,
            density: 0,
            source_id: 0,
            parcel_id: 0,
            blob: BitmapBlob::InPlace(pixels),
            gainmap: None,
        }
    }

    /// Reads `Bitmap.CREATOR.createFromParcel`.
    pub fn read(p: &mut Parcel) -> AbiResult<Bitmap> {
        let is_mutable = p.read_i32()? != 0;
        let color_type = p.read_i32()?;
        let alpha_type = p.read_i32()?;
        let color_space = p.read_byte_array()?;
        let width = p.read_i32()?;
        let height = p.read_i32()?;
        let row_bytes = p.read_i32()?;
        let density = p.read_i32()?;
        let source_id = p.read_i64()?;
        let parcel_id = p.read_i64()?;
        let blob = match p.read_i32()? {
            BLOB_IN_PLACE => BitmapBlob::InPlace(p.read_byte_array()?.unwrap_or_default()),
            BLOB_ASHMEM => {
                let size = p.read_i32()?;
                if p.read_i32()? == 0 {
                    return Err(AbiError::bad("Bitmap blob: null ParcelFileDescriptor"));
                }
                let has_comm = p.read_i32()?;
                let fd = FdHandle::read(p)?;
                if has_comm != 0 {
                    // a ParcelFileDescriptor with a comm channel: its second descriptor follows
                    let _comm = FdHandle::read(p)?;
                    return Err(AbiError::unsupported("Bitmap blob with a ParcelFileDescriptor comm channel"));
                }
                BitmapBlob::Ashmem { size, fd }
            }
            other => return Err(AbiError::bad(format!("Bitmap: unknown blob type {other}"))),
        };
        let gainmap = if p.read_i32()? != 0 {
            if p.read_i32()? != 0 { Some(Box::new(Gainmap::read(p)?)) } else { None }
        } else {
            None
        };
        Ok(Bitmap { is_mutable, color_type, alpha_type, color_space, width, height, row_bytes, density, source_id, parcel_id, blob, gainmap })
    }

    /// `Bitmap.writeToParcel`.
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.is_mutable as i32);
        p.write_i32(self.color_type);
        p.write_i32(self.alpha_type);
        p.write_byte_array(self.color_space.as_deref());
        p.write_i32(self.width);
        p.write_i32(self.height);
        p.write_i32(self.row_bytes);
        p.write_i32(self.density);
        p.write_i64(self.source_id);
        p.write_i64(self.parcel_id);
        match &self.blob {
            BitmapBlob::InPlace(px) => {
                p.write_i32(BLOB_IN_PLACE);
                p.write_byte_array(Some(px));
            }
            BitmapBlob::Ashmem { size, fd } => {
                p.write_i32(BLOB_ASHMEM);
                p.write_i32(*size);
                p.write_i32(1);
                p.write_i32(0);
                fd.write(p).map_err(|st| AbiError::new(st, "Bitmap: writing the ashmem descriptor"))?;
            }
        }
        match &self.gainmap {
            None => p.write_i32(0),
            Some(g) => {
                p.write_i32(1);
                p.write_i32(1);
                g.write(p)?;
            }
        }
        Ok(())
    }

    /// Size in bytes of the pixel data.
    pub fn pixel_bytes(&self) -> usize {
        match &self.blob {
            BitmapBlob::InPlace(b) => b.len(),
            BitmapBlob::Ashmem { size, .. } => *size as usize,
        }
    }
}

impl Gainmap {
    pub fn read(p: &mut Parcel) -> AbiResult<Gainmap> {
        let contents = if p.read_i32()? != 0 { Some(Bitmap::read(p)?) } else { None };
        let mut info = [0u32; 18];
        for w in &mut info {
            *w = p.read_u32()?;
        }
        Ok(Gainmap { contents, info })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        match &self.contents {
            None => p.write_i32(0),
            Some(b) => {
                p.write_i32(1);
                b.write(p)?;
            }
        }
        for w in self.info {
            p.write_u32(w);
        }
        Ok(())
    }
}

crate::impl_parcelable!(Bitmap);

#[allow(dead_code)]
fn _unused(_: StatusT) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Bitmap {
        let mut b = Bitmap::in_place(1, 2, 4, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        b.density = 320;
        b.source_id = 0x1122334455667788;
        b.parcel_id = 7;
        b.color_space = Some(vec![9; 5]);
        b
    }

    #[test]
    fn in_place_golden() {
        // Bitmap_writeToParcel (Bitmap.cpp:1021-1036) then writeBlob IN_PLACE (:840), then Bitmap.java:2503 writeBoolean(false)
        let mut p = Parcel::new();
        tiny().write(&mut p).unwrap();
        #[rustfmt::skip]
        let want: Vec<u8> = [
            0,0,0,0,  4,0,0,0,  2,0,0,0,               // isMutable, colorType, alphaType
            5,0,0,0,  9,9,9,9, 9,0,0,0,                 // colorSpace byte[5] padded
            1,0,0,0,  2,0,0,0,  4,0,0,0,  64,1,0,0,    // width height rowBytes density
            0x88,0x77,0x66,0x55,0x44,0x33,0x22,0x11,   // sourceId
            7,0,0,0,0,0,0,0,                           // parcelId
            0,0,0,0,                                   // BlobType::IN_PLACE
            8,0,0,0,  1,2,3,4,5,6,7,8,                 // pixels
            0,0,0,0,                                   // hasGainmap
        ].to_vec();
        assert_eq!(p.data(), &want[..]);
        p.rewind();
        let b = Bitmap::read(&mut p).unwrap();
        assert_eq!(b, tiny());
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn gainmap_roundtrip() {
        let mut b = tiny();
        let mut info = [0u32; 18];
        info[0] = 1.5f32.to_bits();
        info[17] = 1;
        b.gainmap = Some(Box::new(Gainmap { contents: Some(tiny()), info }));
        let mut p = Parcel::new();
        b.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = Bitmap::read(&mut p).unwrap();
        assert_eq!(r, b);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
    }

    #[test]
    fn ashmem_blob_carries_the_descriptor() {
        use std::os::fd::{FromRawFd, OwnedFd};
        // a memfd stands in for the ashmem region
        let raw = unsafe { libc::memfd_create(c"bm".as_ptr(), 0) };
        assert!(raw >= 0);
        // SAFETY: memfd_create returned a fresh descriptor we own.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut b = tiny();
        b.blob = BitmapBlob::Ashmem { size: 8, fd: FdHandle::new(fd) };
        let mut p = Parcel::new();
        b.write(&mut p).unwrap();
        assert!(p.has_file_descriptors());
        p.rewind();
        let r = Bitmap::read(&mut p).unwrap();
        assert_eq!(r, b, "same open file after the dup");
    }
}
