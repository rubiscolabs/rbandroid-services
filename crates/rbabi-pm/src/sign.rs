//! `Signature`, `SigningDetails`, `SigningInfo`.
//!
//! * `Signature.writeToParcel` (`Signature.java`, "private Signature(Parcel source)"): one `byte[]` (int32 length, bytes padded).
//! * `SigningDetails.writeToParcel` (`SigningDetails.java:815`): `boolean isUnknown`; if unknown, nothing else; otherwise
//!   `writeTypedArray(mSignatures)`, `int mSignatureSchemeVersion`, `writeArraySet(mPublicKeys)`,
//!   `writeTypedArray(mPastSigningCertificates)`. Reader: `SigningDetails.java:827`, `CREATOR` `:838`.
//! * `SigningInfo.writeToParcel` (`SigningInfo.java`): the `SigningDetails` written directly.
//!
//! `mPublicKeys` is an `ArraySet<PublicKey>` written with `writeValue`: each key is a `VAL_SERIALIZABLE`
//! (Java object serialization of the key). This crate writes `-1` (null set, which `readArraySet` accepts and
//! `SigningDetails` tolerates: the keys are derived data) and, on read, keeps each serialized value opaquely
//! ([`SerializedValue`]) so a Java-written parcel round-trips.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

/// `android.content.pm.Signature`: a DER certificate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Signature(pub Vec<u8>);

impl Parcelable for Signature {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_byte_array(Some(&self.0));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(Signature(p.read_byte_array()?.unwrap_or_default()))
    }
}

/// One element of the `mPublicKeys` array set: `VAL_SERIALIZABLE` (21), length, String16 class, `byte[]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedValue {
    pub class_name: String,
    pub bytes: Vec<u8>,
}

const VAL_SERIALIZABLE: i32 = 21;

impl SerializedValue {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(VAL_SERIALIZABLE);
        let len_pos = p.data_position();
        p.write_i32(-1);
        let start = p.data_position();
        p.write_str16(&self.class_name);
        p.write_byte_array(Some(&self.bytes));
        let end = p.data_position();
        p.patch_i32(len_pos, (end - start) as i32);
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? != VAL_SERIALIZABLE {
            return Err(BAD_TYPE);
        }
        let len = p.read_i32()?;
        let start = p.data_position();
        if len < 0 || start + len as usize > p.data_size() {
            return Err(BAD_VALUE);
        }
        let class_name = p.read_str16()?;
        let bytes = p.read_byte_array()?.unwrap_or_default();
        if p.data_position() - start != len as usize {
            return Err(BAD_VALUE);
        }
        Ok(SerializedValue { class_name, bytes })
    }
}

/// `android.content.pm.SigningDetails`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SigningDetails {
    /// `SigningDetails.UNKNOWN` (nothing else is written).
    pub unknown: bool,
    pub signatures: Option<Vec<Signature>>,
    pub scheme_version: i32,
    /// `mPublicKeys` (see the module docs); `None` writes -1.
    pub public_keys: Option<Vec<SerializedValue>>,
    pub past_signing_certificates: Option<Vec<Signature>>,
}

impl SigningDetails {
    pub fn unknown() -> Self {
        SigningDetails { unknown: true, ..Default::default() }
    }
    /// Current signers (DER) and the lineage (oldest first, `None` without rotation).
    pub fn new(certs: &[Vec<u8>], scheme_version: i32, past: Option<&[Vec<u8>]>) -> Self {
        SigningDetails {
            unknown: false,
            signatures: Some(certs.iter().cloned().map(Signature).collect()),
            scheme_version,
            public_keys: None,
            past_signing_certificates: past.map(|p| p.iter().cloned().map(Signature).collect()),
        }
    }
}

impl Parcelable for SigningDetails {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.unknown);
        if self.unknown {
            return;
        }
        write_typed_array(p, self.signatures.as_deref());
        p.write_i32(self.scheme_version);
        match &self.public_keys {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for k in v {
                    k.write(p);
                }
            }
        }
        write_typed_array(p, self.past_signing_certificates.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        if p.read_bool()? {
            return Ok(SigningDetails::unknown());
        }
        let signatures = read_typed_array(p)?;
        let scheme_version = p.read_i32()?;
        let n = p.read_i32()?;
        let public_keys = if n < 0 {
            None
        } else {
            let n = rbabi_app::util::check_count(p, n, 8)?;
            let mut v = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                v.push(SerializedValue::read(p)?);
            }
            Some(v)
        };
        let past_signing_certificates = read_typed_array(p)?;
        Ok(SigningDetails { unknown: false, signatures, scheme_version, public_keys, past_signing_certificates })
    }
}

/// `android.content.pm.SigningInfo` (a thin wrapper: it writes its `SigningDetails` directly).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SigningInfo(pub SigningDetails);

impl SigningInfo {
    pub const CLASS_NAME: &'static str = crate::util::classes::SIGNING_INFO;
}

impl Parcelable for SigningInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.0.write_to_parcel(p)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(SigningInfo(SigningDetails::read_from_parcel(p)?))
    }
}

impl rbabi_intent::NamedParcelable for SigningInfo {
    const CLASS_NAME: &'static str = crate::util::classes::SIGNING_INFO;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// Hand derived from SigningDetails.java:815: isUnknown(1) and nothing else.
    #[test]
    fn unknown_is_one_boolean() {
        let mut p = Parcel::new();
        SigningInfo(SigningDetails::unknown()).write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![1]);
        p.rewind();
        assert_eq!(SigningInfo::read_from_parcel(&mut p).unwrap(), SigningInfo(SigningDetails::unknown()));
    }

    /// isUnknown=0, typed array of 1 signature (marker 1, byte[3] padded), scheme 2, null set (-1), null past (-1).
    #[test]
    fn single_signer_golden() {
        let mut p = Parcel::new();
        SigningDetails::new(&[vec![0xAA, 0xBB, 0xCC]], 2, None).write_to_parcel(&mut p);
        // 0 | N=1 | marker 1 | byte[] len 3 | AA BB CC 00 | scheme 2 | set -1 | past -1
        assert_eq!(words(&p), vec![0, 1, 1, 3, 0x00CC_BBAA, 2, -1, -1]);
        p.rewind();
        let d = SigningDetails::read_from_parcel(&mut p).unwrap();
        assert_eq!(d.signatures, Some(vec![Signature(vec![0xAA, 0xBB, 0xCC])]));
        assert_eq!(d.scheme_version, 2);
        assert_eq!(d.past_signing_certificates, None);
    }

    #[test]
    fn lineage_and_serialized_public_keys_round_trip() {
        let mut d = SigningDetails::new(&[vec![1, 2, 3, 4], vec![5]], 3, Some(&[vec![9; 5], vec![1, 2, 3, 4]]));
        d.public_keys = Some(vec![SerializedValue { class_name: "java.security.KeyRep".into(), bytes: vec![0xAC, 0xED, 0, 5] }]);
        let mut p = Parcel::new();
        d.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(SigningDetails::read_from_parcel(&mut p).unwrap(), d);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn signature_is_a_byte_array() {
        let mut p = Parcel::new();
        Signature(vec![1, 2, 3, 4, 5]).write_to_parcel(&mut p);
        assert_eq!(p.data(), &[5, 0, 0, 0, 1, 2, 3, 4, 5, 0, 0, 0]);
    }
}
