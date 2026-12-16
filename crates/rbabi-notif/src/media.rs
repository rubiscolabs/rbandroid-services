//! Small media / content parcelables a notification carries: `AudioAttributes`, `LocusId`, `ColorStateList`,
//! `VibrationEffect` (extent only) and `BlendMode` values.

use rbbinder::Parcel;

use crate::util::*;

/// `AudioAttributes.writeToParcel` (media/java/android/media/AudioAttributes.java:1419, fetched: the
/// checkout has no `media/`):
/// `int usage, contentType, source, flags, int parcelFlags` then (without `FLATTEN_TAGS`) `String[] tags`
/// or (with it) one `String` of formatted tags, then `int 0|1` (`ATTR_PARCEL_IS_NULL_BUNDLE` = 0 /
/// `ATTR_PARCEL_IS_VALID_BUNDLE` = 1) and a `Bundle` when valid.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioAttributes {
    pub usage: i32,
    pub content_type: i32,
    pub source: i32,
    pub flags: i32,
    /// `flags & ALL_PARCEL_FLAGS` as written (`FLATTEN_TAGS` = 1).
    pub parcel_flags: i32,
    /// Tags as written: the `String[]` (empty when flattened).
    pub tags: Vec<Option<String>>,
    /// With `FLATTEN_TAGS`: the single formatted-tags string.
    pub formatted_tags: Option<String>,
    pub bundle: Option<rbabi_intent::Bundle>,
}

pub const FLATTEN_TAGS: i32 = 0x1;

impl AudioAttributes {
    pub fn simple(usage: i32, content_type: i32) -> AudioAttributes {
        AudioAttributes {
            usage,
            content_type,
            source: -1,
            flags: 0,
            parcel_flags: 0,
            tags: vec![],
            formatted_tags: None,
            bundle: None,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<AudioAttributes> {
        let usage = p.read_i32()?;
        let content_type = p.read_i32()?;
        let source = p.read_i32()?;
        let flags = p.read_i32()?;
        let parcel_flags = p.read_i32()?;
        let (tags, formatted_tags) = if parcel_flags & FLATTEN_TAGS == FLATTEN_TAGS {
            (vec![], p.read_string16()?)
        } else {
            (p.read_string_array()?.unwrap_or_default(), None)
        };
        // `ATTR_PARCEL_IS_NULL_BUNDLE = -1977`, `ATTR_PARCEL_IS_VALID_BUNDLE = 1980` (AudioAttributes.java:1411; found by the rbserver
        // stage 7: a real app's NotificationChannel was refused with "illegal bundle marker -1977")
        let bundle = match p.read_i32()? {
            -1977 => None,
            1980 => Some(rbabi_intent::Bundle::read_nullable(p)?.unwrap_or_default()),
            other => return Err(AbiError::bad(format!("AudioAttributes: illegal bundle marker {other}"))),
        };
        Ok(AudioAttributes { usage, content_type, source, flags, parcel_flags, tags, formatted_tags, bundle })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.usage);
        p.write_i32(self.content_type);
        p.write_i32(self.source);
        p.write_i32(self.flags);
        p.write_i32(self.parcel_flags);
        if self.parcel_flags & FLATTEN_TAGS == FLATTEN_TAGS {
            p.write_string16(self.formatted_tags.as_deref());
        } else {
            p.write_string_array(Some(&self.tags));
        }
        match &self.bundle {
            None => p.write_i32(-1977),
            Some(b) => {
                p.write_i32(1980);
                rbbinder::Parcelable::write_to_parcel(b, p);
            }
        }
        Ok(())
    }
}
crate::impl_parcelable!(AudioAttributes);

/// `android.content.LocusId` (`writeString(mId)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocusId(pub Option<String>);
impl LocusId {
    pub fn read(p: &mut Parcel) -> AbiResult<LocusId> {
        Ok(LocusId(p.read_string16()?))
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_string16(self.0.as_deref());
        Ok(())
    }
}
crate::impl_parcelable!(LocusId);

/// `android.content.res.ColorStateList` (ColorStateList.java:773 / `CREATOR` :793): `int N`, `N x int[]` state
/// specs, then `int[]` colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorStateList {
    pub state_specs: Vec<Option<Vec<i32>>>,
    pub colors: Option<Vec<i32>>,
}
impl ColorStateList {
    pub fn value_of(color: i32) -> ColorStateList {
        ColorStateList { state_specs: vec![Some(vec![])], colors: Some(vec![color]) }
    }
    pub fn read(p: &mut Parcel) -> AbiResult<ColorStateList> {
        let n = p.read_i32()?;
        let n = check_count(p, n, 4)?;
        let mut state_specs = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            state_specs.push(p.read_i32_array()?);
        }
        Ok(ColorStateList { state_specs, colors: p.read_i32_array()? })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.state_specs.len() as i32);
        for s in &self.state_specs {
            p.write_i32_array(s.as_deref());
        }
        p.write_i32_array(self.colors.as_deref());
        Ok(())
    }
    /// First color (approximates `getDefaultColor()`).
    pub fn default_color(&self) -> i32 {
        self.colors.as_ref().and_then(|c| c.first().copied()).unwrap_or(0xffff0000u32 as i32)
    }
}
crate::impl_parcelable!(ColorStateList);

/// `VibrationEffect.CREATOR.createFromParcel` (VibrationEffect.java:2509) skipped to its extent: token 1
/// (`Composed`): `writeList(segments)` (int N + `writeValue` each) then `int repeatIndex`; token 2
/// (`VendorEffect`): `PersistableBundle`, `int effectStrength`, `float scale`, `float adaptiveScale`.
pub(crate) fn skip_vibration_effect(p: &mut Parcel) -> AbiResult<()> {
    match p.read_i32()? {
        1 => {
            let n = p.read_i32()?;
            if n >= 0 {
                let n = check_count(p, n, 4)?;
                for _ in 0..n {
                    rbabi_intent::Value::read(p)?;
                }
            }
            p.read_i32()?;
        }
        2 => {
            rbabi_intent::PersistableBundle::read_nullable(p)?;
            p.read_i32()?;
            p.read_f32()?;
            p.read_f32()?;
        }
        other => return Err(AbiError::bad(format!("Unexpected vibration effect type token {other}"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_attributes_golden() {
        // usage=5 (NOTIFICATION) content=4 (SONIFICATION) source=-1 flags=0, parcelFlags 0, tags [], null bundle marker -1977
        let a = AudioAttributes::simple(5, 4);
        let mut p = Parcel::new();
        a.write(&mut p).unwrap();
        assert_eq!(
            p.data(),
            &[5, 0, 0, 0, 4, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x47, 0xf8, 0xff, 0xff]
        );
        p.rewind();
        assert_eq!(AudioAttributes::read(&mut p).unwrap(), a);
    }

    #[test]
    fn audio_attributes_tags_and_bundle() {
        let mut a = AudioAttributes::simple(1, 2);
        a.tags = vec![Some("t1".into()), Some("t2".into())];
        let mut b = rbabi_intent::Bundle::new();
        b.put_int("k", 3);
        a.bundle = Some(b);
        let mut p = Parcel::new();
        a.write(&mut p).unwrap();
        let bytes = p.data().to_vec();
        p.rewind();
        let r = AudioAttributes::read(&mut p).unwrap();
        assert_eq!(r, a);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &bytes[..]);
    }

    #[test]
    fn color_state_list_golden() {
        // ColorStateList.writeToParcel: N=1, spec int[0] = (0), colors int[1] = {0xff112233}
        let c = ColorStateList::value_of(0xff112233u32 as i32);
        let mut p = Parcel::new();
        c.write(&mut p).unwrap();
        assert_eq!(p.data(), &[1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0x33, 0x22, 0x11, 0xff]);
        p.rewind();
        assert_eq!(ColorStateList::read(&mut p).unwrap(), c);
    }

    #[test]
    fn locus_id() {
        let mut p = Parcel::new();
        LocusId(Some("a".into())).write(&mut p).unwrap();
        assert_eq!(p.data(), &[1, 0, 0, 0, b'a', 0, 0, 0]); // String16: len, 'a' + NUL as UTF-16
    }
}
