//! `android.content.pm.SigningDetails` + `Signature` (certificate = DER bytes), with the lineage
//! (APK Signature Scheme v3 "proof of rotation") semantics the install checks rely on:
//! `core/java/android/content/pm/SigningDetails.java`. A signing certificate is identified by its raw DER
//! encoding; the installer-side verification (rbapk) produces those bytes.

use crate::json::Json;

/// `SigningDetails.CertCapabilities`.
pub mod cap {
    pub const INSTALLED_DATA: i32 = 1;
    pub const SHARED_USER_ID: i32 = 2;
    pub const PERMISSION: i32 = 4;
    pub const ROLLBACK: i32 = 8;
    pub const AUTH: i32 = 16;
    /// All capabilities (what a lineage node carries by default).
    pub const ALL: i32 = INSTALLED_DATA | SHARED_USER_ID | PERMISSION | ROLLBACK | AUTH;
}

/// `SigningDetails.SignatureSchemeVersion`.
pub mod scheme {
    pub const UNKNOWN: i32 = 0;
    pub const JAR: i32 = 1;
    pub const SIGNING_BLOCK_V2: i32 = 2;
    pub const SIGNING_BLOCK_V3: i32 = 3;
    pub const SIGNING_BLOCK_V31: i32 = 31;
    pub const SIGNING_BLOCK_V4: i32 = 4;
}

/// One lineage node: certificate bytes + the capabilities the *newer* signer grants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cert {
    pub der: Vec<u8>,
    pub flags: i32,
}

impl Cert {
    pub fn new(der: &[u8]) -> Cert {
        Cert { der: der.to_vec(), flags: cap::ALL }
    }
}

/// `android.content.pm.SigningDetails`. `signatures == []` is `SigningDetails.UNKNOWN`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SigningDetails {
    /// Current signers (more than one = multi-signer package, which cannot rotate).
    pub signatures: Vec<Vec<u8>>,
    pub scheme_version: i32,
    /// The lineage, oldest first; the last entry is the current signer. Empty if no lineage.
    pub past: Vec<Cert>,
}

impl SigningDetails {
    pub fn unknown() -> SigningDetails {
        SigningDetails::default()
    }
    /// Single signer, no lineage.
    pub fn single(cert: &[u8]) -> SigningDetails {
        SigningDetails { signatures: vec![cert.to_vec()], scheme_version: scheme::SIGNING_BLOCK_V2, past: vec![] }
    }
    pub fn multi(certs: &[&[u8]]) -> SigningDetails {
        SigningDetails { signatures: certs.iter().map(|c| c.to_vec()).collect(), scheme_version: scheme::SIGNING_BLOCK_V2, past: vec![] }
    }
    /// Signer with a rotation lineage (oldest first, newest = current signer). Every older node
    /// grants `caps` to its predecessors unless overridden with [`SigningDetails::with_flags`].
    pub fn lineage(certs: &[&[u8]]) -> SigningDetails {
        SigningDetails {
            signatures: vec![certs.last().expect("lineage needs a cert").to_vec()],
            scheme_version: scheme::SIGNING_BLOCK_V3,
            past: certs.iter().map(|c| Cert::new(c)).collect(),
        }
    }
    /// Set the capability flags of lineage node `index`.
    pub fn with_flags(mut self, index: usize, flags: i32) -> Self {
        self.past[index].flags = flags;
        self
    }
    pub fn is_unknown(&self) -> bool {
        self.signatures.is_empty()
    }
    pub fn has_signatures(&self) -> bool {
        !self.signatures.is_empty()
    }
    pub fn has_past_signing_certificates(&self) -> bool {
        !self.past.is_empty()
    }
    /// `signaturesMatchExactly` (`Signature.areExactArraysMatch`): same set of certificates.
    pub fn signatures_match_exactly(&self, o: &SigningDetails) -> bool {
        self.signatures.len() == o.signatures.len() && self.signatures.iter().all(|s| o.signatures.contains(s)) && o.signatures.iter().all(|s| self.signatures.contains(s))
    }
    fn has_certificate_internal(&self, sig: &[u8], flags: Option<i32>) -> bool {
        if self.is_unknown() {
            return false;
        }
        if self.has_past_signing_certificates() {
            for c in &self.past[..self.past.len() - 1] {
                if c.der == sig && flags.is_none_or(|f| f & c.flags == f) {
                    return true;
                }
            }
        }
        self.signatures.len() == 1 && self.signatures[0] == sig
    }
    /// `hasCertificate(Signature)`: in the history, including the current signer.
    pub fn has_certificate(&self, sig: &[u8]) -> bool {
        self.has_certificate_internal(sig, None)
    }
    /// `hasSha256Certificate`: the SHA-256 of a certificate in the history (`hasSigningCertificate(pkg, digest, CERT_INPUT_SHA256)`).
    pub fn has_sha256_certificate(&self, digest: &[u8]) -> bool {
        use sha2::{Digest, Sha256};
        if self.is_unknown() {
            return false;
        }
        let h = |der: &[u8]| Sha256::digest(der).as_slice() == digest;
        self.signatures.iter().any(|s| h(s)) || self.past.iter().any(|c| h(&c.der))
    }
    /// `hasAncestorOrSelf`.
    pub fn has_ancestor_or_self(&self, old: &SigningDetails) -> bool {
        if self.is_unknown() || old.is_unknown() {
            return false;
        }
        if old.signatures.len() > 1 {
            self.signatures_match_exactly(old)
        } else {
            self.has_certificate(&old.signatures[0])
        }
    }
    /// `hasAncestor`: `old` is a strict ancestor.
    pub fn has_ancestor(&self, old: &SigningDetails) -> bool {
        if self.is_unknown() || old.is_unknown() {
            return false;
        }
        if self.has_past_signing_certificates() && old.signatures.len() == 1 {
            return self.past[..self.past.len() - 1].iter().any(|c| c.der == old.signatures[0]);
        }
        false
    }
    /// `checkCapability(oldDetails, flags)`: is `old` the same as / an ancestor of `self`, and does
    /// `self` grant it the capability?
    pub fn check_capability(&self, old: &SigningDetails, flags: i32) -> bool {
        if self.is_unknown() || old.is_unknown() {
            return false;
        }
        if old.signatures.len() > 1 {
            self.signatures_match_exactly(old)
        } else {
            self.has_certificate_internal(&old.signatures[0], Some(flags))
        }
    }
    /// `hasCommonSignerWithCapability`.
    pub fn has_common_signer_with_capability(&self, other: &SigningDetails, flags: i32) -> bool {
        if self.is_unknown() || other.is_unknown() {
            return false;
        }
        if self.signatures.len() > 1 || other.signatures.len() > 1 {
            return self.signatures_match_exactly(other);
        }
        let other_sigs: Vec<&Vec<u8>> = if other.has_past_signing_certificates() { other.past.iter().map(|c| &c.der).collect() } else { other.signatures.iter().collect() };
        if other_sigs.contains(&&self.signatures[0]) {
            return true;
        }
        if self.has_past_signing_certificates() {
            for c in &self.past[..self.past.len() - 1] {
                if other_sigs.contains(&&c.der) && (c.flags & flags) == flags {
                    return true;
                }
            }
        }
        false
    }
    /// `getDescendantOrSelf` (private): which of the two lineages is the descendant, `None` if they
    /// diverge.
    fn descendant_is_self(&self, other: &SigningDetails) -> Option<bool> {
        let (descendant_is_self, a, b) = if self.has_ancestor_or_self(other) {
            (true, &self.past, &other.past)
        } else if other.has_ancestor_or_self(self) {
            (false, &other.past, &self.past)
        } else {
            return None;
        };
        // a is the descendant lineage; b must be a prefix of it.
        if b.len() > a.len() {
            return None;
        }
        for (i, c) in b.iter().enumerate() {
            if a[i].der != c.der {
                return None;
            }
        }
        Some(descendant_is_self)
    }
    /// `hasCommonAncestor`.
    pub fn has_common_ancestor(&self, other: &SigningDetails) -> bool {
        if !self.has_past_signing_certificates() {
            return other.has_ancestor_or_self(self);
        }
        if !other.has_past_signing_certificates() {
            return self.has_ancestor_or_self(other);
        }
        self.descendant_is_self(other).is_some()
    }
    /// `SigningDetails.hasSha256Certificate`-like helper used by `getSigningInfo` consumers.
    pub fn sha_hex_placeholder(&self) -> Vec<String> {
        self.signatures.iter().map(|s| format!("{:016x}", fnv1a(s))).collect()
    }

    pub fn to_json(&self) -> Json {
        Json::obj()
            .with("sigs", self.signatures.iter().map(|s| Json::Str(hex(s))).collect::<Vec<_>>())
            .with("scheme", self.scheme_version)
            .with("past", self.past.iter().map(|c| Json::Arr(vec![Json::Str(hex(&c.der)), Json::Int(c.flags as i64)])).collect::<Vec<_>>())
    }
    pub fn from_json(j: &Json) -> SigningDetails {
        SigningDetails {
            signatures: j.strs("sigs").iter().map(|s| unhex(s)).collect(),
            scheme_version: j.i("scheme", 0) as i32,
            past: j.arr("past").iter().map(|c| Cert { der: unhex(c.as_arr().first().and_then(|x| x.as_str()).unwrap_or("")), flags: c.as_arr().get(1).and_then(|x| x.as_i64()).unwrap_or(cap::ALL as i64) as i32 }).collect(),
        }
    }
}

fn fnv1a(b: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub fn unhex(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    (0..b.len() / 2).filter_map(|i| u8::from_str_radix(std::str::from_utf8(&b[2 * i..2 * i + 2]).ok()?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &[u8] = b"cert-A";
    const B: &[u8] = b"cert-B";
    const C: &[u8] = b"cert-C";

    #[test]
    fn same_signer_has_all_capabilities() {
        let a = SigningDetails::single(A);
        assert!(a.check_capability(&SigningDetails::single(A), cap::INSTALLED_DATA));
        assert!(!a.check_capability(&SigningDetails::single(B), cap::INSTALLED_DATA));
        assert!(!a.check_capability(&SigningDetails::unknown(), cap::INSTALLED_DATA));
    }

    #[test]
    fn rotation_grants_capabilities_to_old_signer() {
        // B succeeded A; the new APK (signed by B with lineage [A,B]) may update an app signed by A.
        let new = SigningDetails::lineage(&[A, B]);
        let old = SigningDetails::single(A);
        assert!(new.check_capability(&old, cap::INSTALLED_DATA));
        assert!(new.has_ancestor(&old));
        // ...but if A's node does not carry INSTALLED_DATA the update is refused
        let new = SigningDetails::lineage(&[A, B]).with_flags(0, cap::SHARED_USER_ID | cap::PERMISSION);
        assert!(!new.check_capability(&old, cap::INSTALLED_DATA));
        assert!(new.check_capability(&old, cap::SHARED_USER_ID));
        // the reverse direction: old (signed by A) cannot update the app that is signed by B
        assert!(!SigningDetails::single(A).check_capability(&SigningDetails::single(B), cap::INSTALLED_DATA));
    }

    #[test]
    fn multi_signers_must_match_exactly() {
        let m = SigningDetails::multi(&[A, B]);
        assert!(m.check_capability(&SigningDetails::multi(&[B, A]), cap::INSTALLED_DATA));
        assert!(!m.check_capability(&SigningDetails::multi(&[A]), cap::INSTALLED_DATA));
        assert!(!SigningDetails::single(A).check_capability(&m, cap::INSTALLED_DATA));
    }

    #[test]
    fn common_ancestor_and_divergence() {
        let ab = SigningDetails::lineage(&[A, B]);
        let abc = SigningDetails::lineage(&[A, B, C]);
        assert!(ab.has_common_ancestor(&abc));
        assert!(abc.has_common_ancestor(&ab));
        assert!(SigningDetails::single(A).has_common_ancestor(&ab));
        // diverging lineages: [A,B] vs [A,C]
        let ac = SigningDetails::lineage(&[A, C]);
        assert!(!ab.has_common_ancestor(&ac));
        assert!(!SigningDetails::single(C).has_common_ancestor(&ab));
    }

    #[test]
    fn common_signer_with_capability() {
        let ab = SigningDetails::lineage(&[A, B]).with_flags(0, cap::SHARED_USER_ID);
        assert!(ab.has_common_signer_with_capability(&SigningDetails::single(A), cap::SHARED_USER_ID));
        assert!(!ab.has_common_signer_with_capability(&SigningDetails::single(A), cap::PERMISSION));
        assert!(ab.has_common_signer_with_capability(&SigningDetails::single(B), cap::PERMISSION));
    }

    #[test]
    fn json_round_trip() {
        let s = SigningDetails::lineage(&[A, B]).with_flags(0, 6);
        assert_eq!(SigningDetails::from_json(&s.to_json()), s);
        assert_eq!(SigningDetails::from_json(&SigningDetails::unknown().to_json()), SigningDetails::unknown());
    }
}
