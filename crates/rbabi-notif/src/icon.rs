//! `android.graphics.drawable.Icon` (fetched from the AOSP branch: the checkout has no `graphics/java`):
//! `Icon.writeToParcel` :1143 / `Icon(Parcel)` :1101.
//!
//! ```text
//!   int32 type   1 BITMAP, 2 RESOURCE, 3 DATA, 4 URI, 5 ADAPTIVE_BITMAP, 6 URI_ADAPTIVE_BITMAP
//!   BITMAP / ADAPTIVE_BITMAP:  Bitmap
//!   RESOURCE:  String16 package, int32 resId, boolean useMonochrome, float insetScale
//!   DATA:      int32 length, blob (int32 len, int32 blobType, inline bytes padded | fd)
//!   URI*:      String16 uri
//!   int32 hasTint [, ColorStateList], int32 BlendMode value
//! ```

use rbabi_app::FdHandle;
use rbbinder::Parcel;

use crate::bitmap::Bitmap;
use crate::media::ColorStateList;
use crate::util::*;

pub const TYPE_BITMAP: i32 = 1;
pub const TYPE_RESOURCE: i32 = 2;
pub const TYPE_DATA: i32 = 3;
pub const TYPE_URI: i32 = 4;
pub const TYPE_ADAPTIVE_BITMAP: i32 = 5;
pub const TYPE_URI_ADAPTIVE_BITMAP: i32 = 6;

/// `Parcel.writeBlob` storage (Parcel.cpp `BLOB_INPLACE` 0, `BLOB_ASHMEM_IMMUTABLE` 1, `BLOB_ASHMEM_MUTABLE` 2).
#[derive(Debug, Clone, PartialEq)]
pub enum Blob {
    InPlace(Vec<u8>),
    Ashmem { len: i32, mutable: bool, fd: FdHandle },
}

impl Blob {
    /// `Parcel.readBlob()` (android_os_Parcel.cpp:421): `None` for a null blob (int32 -1).
    pub fn read(p: &mut Parcel) -> AbiResult<Option<Blob>> {
        let len = p.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        match p.read_i32()? {
            0 => {
                let n = len as usize;
                if pad4(n) > p.data_avail() {
                    return Err(AbiError::from(rbbinder::status::NOT_ENOUGH_DATA));
                }
                let pos = p.data_position();
                let bytes = p.data()[pos..pos + n].to_vec();
                p.set_data_position(pos + pad4(n))?;
                Ok(Some(Blob::InPlace(bytes)))
            }
            t @ (1 | 2) => Ok(Some(Blob::Ashmem { len, mutable: t == 2, fd: FdHandle::read(p)? })),
            other => Err(AbiError::bad(format!("unknown blob type {other}"))),
        }
    }
    pub fn write(b: Option<&Blob>, p: &mut Parcel) -> AbiResult<()> {
        match b {
            None => p.write_i32(-1),
            Some(Blob::InPlace(v)) => {
                p.write_i32(v.len() as i32);
                p.write_i32(0);
                p.write_bytes_padded(v);
            }
            Some(Blob::Ashmem { len, mutable, fd }) => {
                p.write_i32(*len);
                p.write_i32(if *mutable { 2 } else { 1 });
                fd.write(p).map_err(|st| AbiError::new(st, "Blob: writing the descriptor"))?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum IconData {
    Bitmap(Bitmap),
    AdaptiveBitmap(Bitmap),
    Resource { package: Option<String>, res_id: i32, use_monochrome: bool, inset_scale: f32 },
    /// Compressed image bytes (`length` is the `mInt1` the Java side checks against the blob).
    Data { length: i32, blob: Option<Blob> },
    Uri(Option<String>),
    UriAdaptiveBitmap(Option<String>),
}

/// `android.graphics.drawable.Icon`.
#[derive(Debug, Clone, PartialEq)]
pub struct Icon {
    pub data: IconData,
    pub tint: Option<ColorStateList>,
    /// `BlendMode.toValue` (default `SRC_IN` = 5? see `BlendMode.java`: the numeric value is carried as is).
    pub blend_mode: i32,
}

/// `BlendMode.SRC_IN`'s value (`BlendMode.java`, the order of the enum: CLEAR 0, SRC 1, DST 2, SRC_OVER 3,
/// DST_OVER 4, SRC_IN 5, ...), which is `Drawable.DEFAULT_BLEND_MODE`.
pub const BLEND_MODE_SRC_IN: i32 = 5;

impl Icon {
    pub fn type_id(&self) -> i32 {
        match &self.data {
            IconData::Bitmap(_) => TYPE_BITMAP,
            IconData::Resource { .. } => TYPE_RESOURCE,
            IconData::Data { .. } => TYPE_DATA,
            IconData::Uri(_) => TYPE_URI,
            IconData::AdaptiveBitmap(_) => TYPE_ADAPTIVE_BITMAP,
            IconData::UriAdaptiveBitmap(_) => TYPE_URI_ADAPTIVE_BITMAP,
        }
    }

    /// `Icon.createWithResource(pkg, resId)`.
    pub fn with_resource(pkg: &str, res_id: i32) -> Icon {
        Icon {
            data: IconData::Resource { package: Some(pkg.to_string()), res_id, use_monochrome: false, inset_scale: 0.0 },
            tint: None,
            blend_mode: BLEND_MODE_SRC_IN,
        }
    }
    pub fn with_bitmap(b: Bitmap) -> Icon {
        Icon { data: IconData::Bitmap(b), tint: None, blend_mode: BLEND_MODE_SRC_IN }
    }
    pub fn with_content_uri(uri: &str) -> Icon {
        Icon { data: IconData::Uri(Some(uri.to_string())), tint: None, blend_mode: BLEND_MODE_SRC_IN }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<Icon> {
        let ty = p.read_i32()?;
        let data = match ty {
            TYPE_BITMAP => IconData::Bitmap(Bitmap::read(p)?),
            TYPE_ADAPTIVE_BITMAP => IconData::AdaptiveBitmap(Bitmap::read(p)?),
            TYPE_RESOURCE => IconData::Resource {
                package: p.read_string16()?,
                res_id: p.read_i32()?,
                use_monochrome: read_bool(p)?,
                inset_scale: p.read_f32()?,
            },
            TYPE_DATA => {
                let length = p.read_i32()?;
                let blob = Blob::read(p)?;
                IconData::Data { length, blob }
            }
            TYPE_URI => IconData::Uri(p.read_string16()?),
            TYPE_URI_ADAPTIVE_BITMAP => IconData::UriAdaptiveBitmap(p.read_string16()?),
            other => return Err(AbiError::bad(format!("invalid Icon type in parcel: {other}"))),
        };
        let tint = if p.read_i32()? == 1 { Some(ColorStateList::read(p)?) } else { None };
        let blend_mode = p.read_i32()?;
        Ok(Icon { data, tint, blend_mode })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.type_id());
        match &self.data {
            IconData::Bitmap(b) | IconData::AdaptiveBitmap(b) => b.write(p)?,
            IconData::Resource { package, res_id, use_monochrome, inset_scale } => {
                p.write_string16(package.as_deref());
                p.write_i32(*res_id);
                write_bool(p, *use_monochrome);
                p.write_f32(*inset_scale);
            }
            IconData::Data { length, blob } => {
                p.write_i32(*length);
                Blob::write(blob.as_ref(), p)?;
            }
            IconData::Uri(u) | IconData::UriAdaptiveBitmap(u) => p.write_string16(u.as_deref()),
        }
        match &self.tint {
            None => p.write_i32(0),
            Some(t) => {
                p.write_i32(1);
                t.write(p)?;
            }
        }
        p.write_i32(self.blend_mode);
        Ok(())
    }

    /// `Icon.getResId()` for a resource icon.
    pub fn res_id(&self) -> Option<i32> {
        match &self.data {
            IconData::Resource { res_id, .. } => Some(*res_id),
            _ => None,
        }
    }
    pub fn res_package(&self) -> Option<&str> {
        match &self.data {
            IconData::Resource { package, .. } => package.as_deref(),
            _ => None,
        }
    }
    pub fn uri_string(&self) -> Option<&str> {
        match &self.data {
            IconData::Uri(u) | IconData::UriAdaptiveBitmap(u) => u.as_deref(),
            _ => None,
        }
    }
    pub fn bitmap(&self) -> Option<&Bitmap> {
        match &self.data {
            IconData::Bitmap(b) | IconData::AdaptiveBitmap(b) => Some(b),
            _ => None,
        }
    }
}
crate::impl_parcelable!(Icon);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_icon_golden() {
        // Icon.writeToParcel: type 2, String16 "com.a", resId 0x7f080001, useMonochrome false, insetScale 0.0, no tint, blend 5
        let i = Icon::with_resource("com.a", 0x7f080001);
        let mut p = Parcel::new();
        i.write(&mut p).unwrap();
        #[rustfmt::skip]
        let want = [
            2,0,0,0,
            5,0,0,0, b'c',0,b'o',0, b'm',0,b'.',0, b'a',0,0,0,
            1,0,0x08,0x7f,
            0,0,0,0,
            0,0,0,0,
            0,0,0,0,
            5,0,0,0,
        ];
        assert_eq!(p.data(), &want);
        p.rewind();
        let r = Icon::read(&mut p).unwrap();
        assert_eq!(r, i);
        assert_eq!(r.res_id(), Some(0x7f080001));
        assert_eq!(r.res_package(), Some("com.a"));
    }

    #[test]
    fn data_icon_blob_and_tint() {
        let i = Icon {
            data: IconData::Data { length: 5, blob: Some(Blob::InPlace(vec![1, 2, 3, 4, 5])) },
            tint: Some(ColorStateList::value_of(-1)),
            blend_mode: 3,
        };
        let mut p = Parcel::new();
        i.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        // type 3, length 5, blob: len 5, type 0, 5 bytes padded, hasTint 1, csl, blend 3
        assert_eq!(&bytes[..16], &[3, 0, 0, 0, 5, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[16..24], &[1, 2, 3, 4, 5, 0, 0, 0]);
        p.rewind();
        let r = Icon::read(&mut p).unwrap();
        assert_eq!(r, i);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
    }

    #[test]
    fn uri_and_bitmap_icons() {
        let u = Icon::with_content_uri("content://x/y");
        let b = Icon::with_bitmap(Bitmap::in_place(1, 1, 4, vec![1, 2, 3, 4]));
        for i in [u, b] {
            let mut p = Parcel::new();
            i.write(&mut p).unwrap();
            let bytes = p.data().to_vec();
            p.rewind();
            let r = Icon::read(&mut p).unwrap();
            assert_eq!(r, i);
            assert_eq!(p.data_avail(), 0);
            let mut q = Parcel::new();
            r.write(&mut q).unwrap();
            assert_eq!(q.data(), &bytes[..]);
        }
    }

    #[test]
    fn bad_type_fails_loudly() {
        let mut p = Parcel::new();
        p.write_i32(99);
        p.rewind();
        assert!(Icon::read(&mut p).unwrap_err().message.contains("invalid Icon type"));
    }
}
