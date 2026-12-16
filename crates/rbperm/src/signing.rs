//! `SigningDetails` as an opaque set of certificate digests (provided by the package source).
//!
//! Reference: `core/java/android/content/pm/SigningDetails.java`. A digest is any string that is equal for equal
//! certificates (rbapk hands in lower-case hex SHA-256). The model keeps the signer-rotation lineage because
//! `shouldGrantPermissionBySignature` and `hasAncestorOrSelfWithDigest` depend on it.

/// `SigningDetails.CertCapabilities`.
pub mod cap {
    pub const INSTALLED_DATA: u32 = 1;
    pub const SHARED_USER_ID: u32 = 2;
    pub const PERMISSION: u32 = 4;
    pub const ROLLBACK: u32 = 8;
    pub const AUTH: u32 = 16;
}

const PAST_CERT_EXISTS: u32 = 0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SigningInfo {
    /// The current signing certificates (several only for multi-signer packages). Empty = `UNKNOWN`.
    pub signatures: Vec<String>,
    /// Rotation lineage, oldest first, *including* the current signer as the last element. Each carries the
    /// capabilities granted to it by the next signer in the lineage. Empty when the package never rotated.
    pub past_signing_certificates: Vec<(String, u32)>,
}

impl SigningInfo {
    /// `SigningDetails.UNKNOWN`.
    pub fn unknown() -> Self {
        Self::default()
    }
    /// A package signed with one certificate and no history.
    pub fn single(digest: &str) -> Self {
        SigningInfo {
            signatures: vec![digest.to_string()],
            past_signing_certificates: vec![],
        }
    }
    /// A multi-signer package.
    pub fn multi(digests: &[&str]) -> Self {
        SigningInfo {
            signatures: digests.iter().map(|s| s.to_string()).collect(),
            past_signing_certificates: vec![],
        }
    }
    /// A rotated signer: `lineage` is oldest first and ends with the current signer; every entry but the last
    /// carries the capabilities it was granted.
    pub fn with_lineage(lineage: &[(&str, u32)]) -> Self {
        let cur = lineage
            .last()
            .map(|l| l.0.to_string())
            .into_iter()
            .collect();
        SigningInfo {
            signatures: cur,
            past_signing_certificates: lineage.iter().map(|(d, c)| (d.to_string(), *c)).collect(),
        }
    }
    pub fn is_unknown(&self) -> bool {
        self.signatures.is_empty()
    }
    pub fn has_past_signing_certificates(&self) -> bool {
        self.past_signing_certificates.len() > 1
    }

    fn exact_match(&self, o: &SigningInfo) -> bool {
        // `signaturesMatchExactly`: same set of current signers
        if self.signatures.len() != o.signatures.len() {
            return false;
        }
        let mut a = self.signatures.clone();
        let mut b = o.signatures.clone();
        a.sort();
        b.sort();
        a == b
    }

    /// `hasCertificateInternal(signature, flags)`.
    fn has_certificate_internal(&self, sig: &str, flags: u32) -> bool {
        if self.is_unknown() {
            return false;
        }
        if self.has_past_signing_certificates() {
            let n = self.past_signing_certificates.len();
            for (d, f) in &self.past_signing_certificates[..n - 1] {
                if d == sig && (flags == PAST_CERT_EXISTS || (flags & *f) == flags) {
                    return true;
                }
            }
        }
        self.signatures.len() == 1 && self.signatures[0] == sig
    }

    /// `SigningDetails.hasCertificate(Signature)`.
    pub fn has_certificate(&self, sig: &str) -> bool {
        self.has_certificate_internal(sig, PAST_CERT_EXISTS)
    }

    /// `hasAncestorOrSelf(oldDetails)`.
    pub fn has_ancestor_or_self(&self, old: &SigningInfo) -> bool {
        if self.is_unknown() || old.is_unknown() {
            return false;
        }
        if old.signatures.len() > 1 {
            self.exact_match(old)
        } else {
            self.has_certificate(&old.signatures[0])
        }
    }

    /// `hasCommonSignerWithCapability(other, flags)`.
    pub fn has_common_signer_with_capability(&self, other: &SigningInfo, flags: u32) -> bool {
        if self.is_unknown() || other.is_unknown() {
            return false;
        }
        if self.signatures.len() > 1 || other.signatures.len() > 1 {
            return self.exact_match(other);
        }
        let other_sigs: Vec<&String> = if other.has_past_signing_certificates() {
            other
                .past_signing_certificates
                .iter()
                .map(|p| &p.0)
                .collect()
        } else {
            other.signatures.iter().collect()
        };
        if other_sigs.iter().any(|s| **s == self.signatures[0]) {
            return true;
        }
        if self.has_past_signing_certificates() {
            let n = self.past_signing_certificates.len();
            for (d, f) in &self.past_signing_certificates[..n - 1] {
                if other_sigs.iter().any(|s| *s == d) && (f & flags) == flags {
                    return true;
                }
            }
        }
        false
    }

    /// `checkCapability(oldDetails, flags)`.
    pub fn check_capability(&self, old: &SigningInfo, flags: u32) -> bool {
        if self.is_unknown() || old.is_unknown() {
            return false;
        }
        if old.signatures.len() > 1 {
            self.exact_match(old)
        } else {
            self.has_certificate_internal(&old.signatures[0], flags)
        }
    }

    /// `hasAncestorOrSelfWithDigest(certDigests)`: used for `knownSigner` permissions.
    pub fn has_ancestor_or_self_with_digest(
        &self,
        digests: &std::collections::BTreeSet<String>,
    ) -> bool {
        if self.is_unknown() || digests.is_empty() {
            return false;
        }
        if self.signatures.len() > 1 {
            if digests.len() < self.signatures.len() {
                return false;
            }
            return self.signatures.iter().all(|s| digests.contains(s));
        }
        if digests.contains(&self.signatures[0]) {
            return true;
        }
        if self.has_past_signing_certificates() {
            let n = self.past_signing_certificates.len();
            return self.past_signing_certificates[..n - 1]
                .iter()
                .any(|(d, _)| digests.contains(d));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn single_signers() {
        let a = SigningInfo::single("A");
        assert!(a.has_common_signer_with_capability(&SigningInfo::single("A"), cap::PERMISSION));
        assert!(!a.has_common_signer_with_capability(&SigningInfo::single("B"), cap::PERMISSION));
        assert!(!a.has_common_signer_with_capability(&SigningInfo::unknown(), cap::PERMISSION));
        assert!(a.has_ancestor_or_self(&SigningInfo::single("A")));
    }

    #[test]
    fn multi_signers_need_exact_match() {
        let m = SigningInfo::multi(&["A", "B"]);
        assert!(
            m.has_common_signer_with_capability(&SigningInfo::multi(&["B", "A"]), cap::PERMISSION)
        );
        assert!(!m.has_common_signer_with_capability(&SigningInfo::single("A"), cap::PERMISSION));
        assert!(
            !m.has_common_signer_with_capability(&SigningInfo::multi(&["A", "C"]), cap::PERMISSION)
        );
    }

    #[test]
    fn rotation_lineage_and_capability() {
        // A rotated to B with PERMISSION capability, then to C without
        let c = SigningInfo::with_lineage(&[("A", cap::PERMISSION), ("B", 0), ("C", 0)]);
        // C (current) vs an app still signed by A: A has PERMISSION capability in C's lineage
        assert!(c.has_common_signer_with_capability(&SigningInfo::single("A"), cap::PERMISSION));
        // B was granted nothing
        assert!(!c.has_common_signer_with_capability(&SigningInfo::single("B"), cap::PERMISSION));
        // any lineage member counts for ancestor-or-self
        assert!(c.has_ancestor_or_self(&SigningInfo::single("A")));
        assert!(c.has_ancestor_or_self(&SigningInfo::single("C")));
        // symmetrical check: an old-signed package against the rotated one (other's lineage includes self)
        let old = SigningInfo::single("A");
        assert!(old.has_common_signer_with_capability(&c, cap::PERMISSION));
        // check_capability
        assert!(c.check_capability(&SigningInfo::single("A"), cap::PERMISSION));
        assert!(!c.check_capability(&SigningInfo::single("B"), cap::PERMISSION));
    }

    #[test]
    fn known_digests() {
        let d = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert!(SigningInfo::single("A").has_ancestor_or_self_with_digest(&d(&["A", "Z"])));
        assert!(!SigningInfo::single("A").has_ancestor_or_self_with_digest(&d(&["Z"])));
        assert!(!SigningInfo::single("A").has_ancestor_or_self_with_digest(&d(&[])));
        assert!(
            SigningInfo::multi(&["A", "B"]).has_ancestor_or_self_with_digest(&d(&["A", "B", "C"]))
        );
        assert!(!SigningInfo::multi(&["A", "B"]).has_ancestor_or_self_with_digest(&d(&["A"])));
        let l = SigningInfo::with_lineage(&[("A", 0), ("B", 0)]);
        assert!(l.has_ancestor_or_self_with_digest(&d(&["A"])));
        assert!(!SigningInfo::unknown().has_ancestor_or_self_with_digest(&d(&["A"])));
    }
}
