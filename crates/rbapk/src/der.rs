//! Just enough DER/X.509/PKCS#7 for signature verification. No allocation proportional
//! to untrusted lengths: every value is a sub-slice of the input.

use crate::error::{Error, Result};

fn derr(m: impl Into<String>) -> Error {
    Error::Signature(m.into())
}

/// One DER TLV (single-byte tags only).
#[derive(Debug, Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub value: &'a [u8],
    /// The whole encoding (header + value).
    pub raw: &'a [u8],
}

pub const TAG_INTEGER: u8 = 0x02;
pub const TAG_BIT_STRING: u8 = 0x03;
pub const TAG_OCTET_STRING: u8 = 0x04;
pub const TAG_NULL: u8 = 0x05;
pub const TAG_OID: u8 = 0x06;
pub const TAG_SEQUENCE: u8 = 0x30;
pub const TAG_SET: u8 = 0x31;

/// Parse one TLV from the front of `d`, returning it and the remaining bytes.
pub fn tlv(d: &[u8]) -> Result<(Tlv<'_>, &[u8])> {
    if d.len() < 2 {
        return Err(derr("truncated DER header"));
    }
    let tag = d[0];
    if tag & 0x1f == 0x1f {
        return Err(derr("multi-byte DER tags are not supported"));
    }
    let (len, hdr) = if d[1] & 0x80 == 0 {
        (d[1] as usize, 2)
    } else {
        let n = (d[1] & 0x7f) as usize;
        if n == 0 || n > 4 || d.len() < 2 + n {
            return Err(derr("bad DER length"));
        }
        let mut l = 0usize;
        for &b in &d[2..2 + n] {
            l = (l << 8) | b as usize;
        }
        (l, 2 + n)
    };
    let end = hdr
        .checked_add(len)
        .ok_or_else(|| derr("DER length overflow"))?;
    if end > d.len() {
        return Err(derr(format!(
            "DER value of {len} bytes exceeds input ({})",
            d.len() - hdr
        )));
    }
    Ok((
        Tlv {
            tag,
            value: &d[hdr..end],
            raw: &d[..end],
        },
        &d[end..],
    ))
}

/// Iterate over the TLVs of a constructed value.
pub struct Seq<'a> {
    rest: &'a [u8],
}

impl<'a> Seq<'a> {
    pub fn new(d: &'a [u8]) -> Self {
        Seq { rest: d }
    }
    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }
    pub fn next(&mut self) -> Result<Tlv<'a>> {
        let (t, r) = tlv(self.rest)?;
        self.rest = r;
        Ok(t)
    }
    pub fn peek_tag(&self) -> Option<u8> {
        self.rest.first().copied()
    }
    /// Next element, which must have `tag`.
    pub fn expect(&mut self, tag: u8) -> Result<Tlv<'a>> {
        let t = self.next()?;
        if t.tag != tag {
            return Err(derr(format!(
                "expected DER tag 0x{tag:02x}, found 0x{:02x}",
                t.tag
            )));
        }
        Ok(t)
    }
}

pub fn oid_to_string(v: &[u8]) -> String {
    if v.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let first = v[0] as u32;
    parts.push((first / 40).min(2).to_string());
    parts.push((if first >= 80 { first - 80 } else { first % 40 }).to_string());
    let mut acc: u64 = 0;
    for &b in &v[1..] {
        acc = (acc << 7) | (b & 0x7f) as u64;
        if b & 0x80 == 0 {
            parts.push(acc.to_string());
            acc = 0;
        }
        if acc > (1 << 56) {
            break;
        }
    }
    parts.join(".")
}

/// Strip leading zero bytes of an unsigned big-endian INTEGER.
pub fn uint_bytes(v: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 1 < v.len() && v[i] == 0 {
        i += 1;
    }
    &v[i..]
}

pub mod oid {
    pub const RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";
    pub const SHA1_RSA: &str = "1.2.840.113549.1.1.5";
    pub const SHA256_RSA: &str = "1.2.840.113549.1.1.11";
    pub const SHA384_RSA: &str = "1.2.840.113549.1.1.12";
    pub const SHA512_RSA: &str = "1.2.840.113549.1.1.13";
    pub const RSASSA_PSS: &str = "1.2.840.113549.1.1.10";
    pub const EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
    pub const ECDSA_SHA1: &str = "1.2.840.10045.4.1";
    pub const ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
    pub const ECDSA_SHA384: &str = "1.2.840.10045.4.3.3";
    pub const ECDSA_SHA512: &str = "1.2.840.10045.4.3.4";
    pub const P256: &str = "1.2.840.10045.3.1.7";
    pub const P384: &str = "1.3.132.0.34";
    pub const DSA: &str = "1.2.840.10040.4.1";
    pub const DSA_SHA1: &str = "1.2.840.10040.4.3";
    pub const DSA_SHA256: &str = "2.16.840.1.101.3.4.3.2";
    pub const SHA1: &str = "1.3.14.3.2.26";
    pub const SHA256: &str = "2.16.840.1.101.3.4.2.1";
    pub const SHA384: &str = "2.16.840.1.101.3.4.2.2";
    pub const SHA512: &str = "2.16.840.1.101.3.4.2.3";
    pub const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
    pub const MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicKey {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    /// Uncompressed SEC1 point.
    EcP256(Vec<u8>),
    EcP384(Vec<u8>),
    Dsa,
    Other(String),
}

/// Decode a SubjectPublicKeyInfo.
pub fn parse_spki(spki: &[u8]) -> Result<PublicKey> {
    let (t, _) = tlv(spki)?;
    if t.tag != TAG_SEQUENCE {
        return Err(derr("SubjectPublicKeyInfo is not a SEQUENCE"));
    }
    let mut s = Seq::new(t.value);
    let alg = s.expect(TAG_SEQUENCE)?;
    let mut a = Seq::new(alg.value);
    let alg_oid = oid_to_string(a.expect(TAG_OID)?.value);
    let bits = s.expect(TAG_BIT_STRING)?;
    if bits.value.is_empty() || bits.value[0] != 0 {
        return Err(derr("unsupported BIT STRING padding"));
    }
    let key = &bits.value[1..];
    match alg_oid.as_str() {
        oid::RSA_ENCRYPTION => {
            let (seq, _) = tlv(key)?;
            let mut k = Seq::new(seq.value);
            let n = uint_bytes(k.expect(TAG_INTEGER)?.value).to_vec();
            let e = uint_bytes(k.expect(TAG_INTEGER)?.value).to_vec();
            Ok(PublicKey::Rsa { n, e })
        }
        oid::EC_PUBLIC_KEY => {
            let curve = if a.is_empty() {
                String::new()
            } else {
                oid_to_string(a.expect(TAG_OID)?.value)
            };
            match curve.as_str() {
                oid::P256 => Ok(PublicKey::EcP256(key.to_vec())),
                oid::P384 => Ok(PublicKey::EcP384(key.to_vec())),
                c => Ok(PublicKey::Other(format!("ec curve {c}"))),
            }
        }
        oid::DSA => Ok(PublicKey::Dsa),
        o => Ok(PublicKey::Other(o.to_string())),
    }
}

/// The parts of an X.509 certificate we need.
#[derive(Debug, Clone)]
pub struct Certificate {
    pub der: Vec<u8>,
    /// Serial number (unsigned, leading zeros removed).
    pub serial: Vec<u8>,
    /// Raw DER of the issuer Name.
    pub issuer: Vec<u8>,
    pub subject: Vec<u8>,
    /// Raw DER of the SubjectPublicKeyInfo.
    pub spki: Vec<u8>,
    pub not_before: String,
    pub not_after: String,
}

fn time_string(t: Tlv) -> String {
    String::from_utf8_lossy(t.value).into_owned()
}

pub fn parse_certificate(der: &[u8]) -> Result<Certificate> {
    let (cert, rest) = tlv(der)?;
    if cert.tag != TAG_SEQUENCE {
        return Err(derr("certificate is not a SEQUENCE"));
    }
    let _ = rest;
    let mut c = Seq::new(cert.value);
    let tbs = c.expect(TAG_SEQUENCE)?;
    let mut t = Seq::new(tbs.value);
    if t.peek_tag() == Some(0xa0) {
        t.next()?;
    }
    let serial = uint_bytes(t.expect(TAG_INTEGER)?.value).to_vec();
    t.expect(TAG_SEQUENCE)?; // signature algorithm
    let issuer = t.expect(TAG_SEQUENCE)?.raw.to_vec();
    let validity = t.expect(TAG_SEQUENCE)?;
    let mut v = Seq::new(validity.value);
    let not_before = time_string(v.next()?);
    let not_after = time_string(v.next()?);
    let subject = t.expect(TAG_SEQUENCE)?.raw.to_vec();
    let spki = t.expect(TAG_SEQUENCE)?.raw.to_vec();
    Ok(Certificate {
        der: der.to_vec(),
        serial,
        issuer,
        subject,
        spki,
        not_before,
        not_after,
    })
}

/// RFC 2253-ish rendering of a Name ("CN=Android Debug,O=Android,C=US").
pub fn name_to_string(name_der: &[u8]) -> String {
    fn short(o: &str) -> String {
        match o {
            "2.5.4.3" => "CN",
            "2.5.4.6" => "C",
            "2.5.4.7" => "L",
            "2.5.4.8" => "ST",
            "2.5.4.9" => "STREET",
            "2.5.4.10" => "O",
            "2.5.4.11" => "OU",
            "1.2.840.113549.1.9.1" => "emailAddress",
            "0.9.2342.19200300.100.1.25" => "DC",
            other => return other.to_string(),
        }
        .to_string()
    }
    let mut parts = Vec::new();
    let Ok((seq, _)) = tlv(name_der) else {
        return String::new();
    };
    let mut rdns = Seq::new(seq.value);
    while !rdns.is_empty() {
        let Ok(set) = rdns.next() else { break };
        let mut atvs = Seq::new(set.value);
        let mut one = Vec::new();
        while !atvs.is_empty() {
            let Ok(atv) = atvs.next() else { break };
            let mut a = Seq::new(atv.value);
            let (Ok(o), Ok(v)) = (a.expect(TAG_OID), a.next()) else {
                break;
            };
            one.push(format!(
                "{}={}",
                short(&oid_to_string(o.value)),
                String::from_utf8_lossy(v.value)
            ));
        }
        parts.push(one.join("+"));
    }
    parts.reverse();
    parts.join(",")
}

/// Do two DER Names denote the same distinguished name? Compares the attribute OIDs
/// and string contents, ignoring the string *type* (PrintableString vs UTF8String), which
/// differs between a certificate and a PKCS#7 `issuerAndSerialNumber`.
pub fn names_equal(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    fn key(n: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
        let (seq, _) = tlv(n).ok()?;
        let mut out = Vec::new();
        let mut rdns = Seq::new(seq.value);
        while !rdns.is_empty() {
            let set = rdns.next().ok()?;
            let mut atvs = Seq::new(set.value);
            while !atvs.is_empty() {
                let atv = atvs.next().ok()?;
                let mut x = Seq::new(atv.value);
                let o = oid_to_string(x.expect(TAG_OID).ok()?.value);
                let v = x.next().ok()?;
                out.push((o, v.value.to_vec()));
            }
        }
        Some(out)
    }
    match (key(a), key(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// A decoded PKCS#7 SignedData with a single SignerInfo (the JAR signature block).
#[derive(Debug)]
pub struct Pkcs7 {
    pub certificates: Vec<Vec<u8>>,
    pub signer_issuer: Vec<u8>,
    pub signer_serial: Vec<u8>,
    pub digest_algorithm: String,
    pub signature_algorithm: String,
    /// DER of the signed attributes re-tagged as a SET (what is actually signed), if present.
    pub signed_attrs_der: Option<Vec<u8>>,
    pub message_digest: Option<Vec<u8>>,
    pub signature: Vec<u8>,
}

pub fn parse_pkcs7(d: &[u8]) -> Result<Pkcs7> {
    let (ci, _) = tlv(d)?;
    if ci.tag != TAG_SEQUENCE {
        return Err(derr("PKCS#7: ContentInfo is not a SEQUENCE"));
    }
    let mut s = Seq::new(ci.value);
    let ct = oid_to_string(s.expect(TAG_OID)?.value);
    if ct != oid::SIGNED_DATA {
        return Err(derr(format!("PKCS#7: content type {ct} is not signedData")));
    }
    let explicit = s.expect(0xa0)?;
    let (sd, _) = tlv(explicit.value)?;
    let mut sd = Seq::new(sd.value);
    sd.expect(TAG_INTEGER)?; // version
    sd.expect(TAG_SET)?; // digestAlgorithms
    sd.expect(TAG_SEQUENCE)?; // encapContentInfo
    let mut certificates = Vec::new();
    let mut signer_infos = None;
    while !sd.is_empty() {
        let t = sd.next()?;
        match t.tag {
            0xa0 => {
                let mut cs = Seq::new(t.value);
                while !cs.is_empty() {
                    let c = cs.next()?;
                    if c.tag == TAG_SEQUENCE {
                        certificates.push(c.raw.to_vec());
                    }
                }
            }
            0xa1 => {}
            TAG_SET => signer_infos = Some(t),
            _ => {}
        }
    }
    let infos = signer_infos.ok_or_else(|| derr("PKCS#7: no signerInfos"))?;
    let mut is = Seq::new(infos.value);
    let si = is.expect(TAG_SEQUENCE)?;
    if !is.is_empty() {
        return Err(derr("PKCS#7: multiple signers are not supported"));
    }
    let mut si = Seq::new(si.value);
    si.expect(TAG_INTEGER)?;
    let ias = si.expect(TAG_SEQUENCE)?;
    let mut ia = Seq::new(ias.value);
    let signer_issuer = ia.expect(TAG_SEQUENCE)?.raw.to_vec();
    let signer_serial = uint_bytes(ia.expect(TAG_INTEGER)?.value).to_vec();
    let da = si.expect(TAG_SEQUENCE)?;
    let digest_algorithm = oid_to_string(Seq::new(da.value).expect(TAG_OID)?.value);
    let mut signed_attrs_der = None;
    let mut message_digest = None;
    if si.peek_tag() == Some(0xa0) {
        let attrs = si.next()?;
        let mut der = attrs.raw.to_vec();
        der[0] = TAG_SET;
        signed_attrs_der = Some(der);
        let mut at = Seq::new(attrs.value);
        while !at.is_empty() {
            let a = at.expect(TAG_SEQUENCE)?;
            let mut a = Seq::new(a.value);
            let o = oid_to_string(a.expect(TAG_OID)?.value);
            let vals = a.expect(TAG_SET)?;
            if o == oid::MESSAGE_DIGEST {
                let (v, _) = tlv(vals.value)?;
                message_digest = Some(v.value.to_vec());
            }
        }
    }
    let sa = si.expect(TAG_SEQUENCE)?;
    let signature_algorithm = oid_to_string(Seq::new(sa.value).expect(TAG_OID)?.value);
    let signature = si.expect(TAG_OCTET_STRING)?.value.to_vec();
    Ok(Pkcs7 {
        certificates,
        signer_issuer,
        signer_serial,
        digest_algorithm,
        signature_algorithm,
        signed_attrs_der,
        message_digest,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oids_and_lengths() {
        assert_eq!(
            oid_to_string(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]),
            oid::SHA256_RSA
        );
        assert_eq!(oid_to_string(&[0x2b, 0x81, 0x04, 0x00, 0x22]), oid::P384);
        let (t, r) = tlv(&[0x04, 0x82, 0x00, 0x03, 1, 2, 3, 9]).unwrap();
        assert_eq!(t.value, &[1, 2, 3]);
        assert_eq!(r, &[9]);
        assert!(tlv(&[0x04, 0x05, 1]).is_err());
        assert!(tlv(&[0x04, 0x85, 0, 0, 0, 0, 1]).is_err());
        assert!(tlv(&[0x04]).is_err());
        assert_eq!(uint_bytes(&[0, 0, 5]), &[5]);
    }

    #[test]
    fn garbage_never_panics() {
        for n in 0..64u8 {
            let d: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37).wrapping_add(n)).collect();
            let _ = parse_certificate(&d);
            let _ = parse_pkcs7(&d);
            let _ = parse_spki(&d);
            let _ = name_to_string(&d);
        }
    }
}
