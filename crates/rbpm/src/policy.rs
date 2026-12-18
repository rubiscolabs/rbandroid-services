//! Rubisco policy knobs of the package manager that have no AOSP counterpart (docs/GOOGLE.md):
//!
//! * [`SystemPackagePolicy`]: which system packages of the image the stack does not run. `skip` packages are not scanned at all (another
//!   package of the same name takes their place: microG's `com.google.android.gms` over the image's), `uninstall` packages are scanned
//!   but not installed for any user (`pm uninstall -k --user 0`: they cannot start and are not in any query), `reinstate` packages are
//!   the ones a policy manages but the current mode keeps (they are installed again when an earlier boot of another mode had uninstalled
//!   them; the persisted settings would otherwise keep the old choice).
//! * [`SpoofRule`]: restricted signature spoofing. The package manager reports the stated certificate as the signature of the named
//!   package, to every caller, when and only when that package is the allowlisted one (the real signer is one of `real_signers_sha256`),
//!   is a privileged system package and requests `android.permission.FAKE_PACKAGE_SIGNATURE`. Nothing else is ever spoofed.

use crate::signing::SigningDetails;
use sha2::{Digest, Sha256};

/// `android.permission.FAKE_PACKAGE_SIGNATURE`: declared by Rubisco's platform data (rbserver `google.rs`), granted only through the
/// privapp allowlist this stack generates for the allowlisted package.
pub const FAKE_PACKAGE_SIGNATURE: &str = "android.permission.FAKE_PACKAGE_SIGNATURE";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPackagePolicy {
    pub skip: Vec<String>,
    /// Scan folders whose packages are exempt from `skip` (they are the replacements: microG's staged `priv-app`).
    pub replacements: Vec<String>,
    pub uninstall: Vec<String>,
    pub reinstate: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoofRule {
    /// The package whose signature is reported as `fake_signature` (`com.google.android.gms`).
    pub package: String,
    /// SHA-256 of the DER certificates the real package may be signed with (the microG release key).
    pub real_signers_sha256: Vec<Vec<u8>>,
    /// The certificate (DER) Google signed the real package with, which client libraries compare against.
    pub fake_signature: Vec<u8>,
    /// Reported `versionCode` floor (0 = none): Google's client libraries refuse a Play services older than the version they were built
    /// against ("Google Play services out of date": YouTube wants 261200000+) and microG's release number trails Google's.
    pub min_version_code: i64,
}

impl SpoofRule {
    /// Does this rule apply to the package `name` signed by `real`, which is `privileged` and requests `requested` permissions?
    pub fn applies(&self, name: &str, real: &SigningDetails, privileged: bool, requests_fake_permission: bool) -> bool {
        name == self.package
            && privileged
            && requests_fake_permission
            && real.signatures.len() == 1
            && self.real_signers_sha256.iter().any(|d| d[..] == Sha256::digest(&real.signatures[0])[..])
    }

    /// The `versionCode` reported for a package whose real one is `real` (never lower than the real one).
    pub fn reported_version(&self, real: i64) -> i64 {
        real.max(self.min_version_code)
    }

    pub fn spoofed(&self) -> SigningDetails {
        SigningDetails::single(&self.fake_signature)
    }
}

/// The signing details `name` is reported with: the spoofed ones when a rule applies, `real` otherwise.
pub fn effective_signing(rules: &[SpoofRule], name: &str, real: &SigningDetails, privileged: bool, requested: impl Fn(&str) -> bool) -> Option<SigningDetails> {
    if rules.is_empty() {
        return None;
    }
    rules.iter().find(|r| r.applies(name, real, privileged, requested(FAKE_PACKAGE_SIGNATURE))).map(|r| r.spoofed())
}

/// The `versionCode` `name` is reported with when a rule applies (see [`SpoofRule::min_version_code`]), else `None`.
pub fn effective_version(rules: &[SpoofRule], name: &str, real: &SigningDetails, privileged: bool, requested: impl Fn(&str) -> bool, version: i64) -> Option<i64> {
    rules.iter().find(|r| r.min_version_code > 0 && r.applies(name, real, privileged, requested(FAKE_PACKAGE_SIGNATURE))).map(|r| r.reported_version(version))
}
