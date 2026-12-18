//! Rubisco policy (docs/GOOGLE.md): restricted signature spoofing and the system package policy.

use rbpm::consts::*;
use rbpm::policy::{SpoofRule, SystemPackagePolicy, FAKE_PACKAGE_SIGNATURE};
use rbpm::testing::*;
use rbpm::{Caller, Config};
use sha2::{Digest, Sha256};

const MICROG: &[u8] = b"MICROG-KEY";
const GOOGLE: &[u8] = b"GOOGLE-KEY";

fn rule(pkg: &str) -> SpoofRule {
    SpoofRule { package: pkg.into(), real_signers_sha256: vec![Sha256::digest(MICROG).to_vec()], fake_signature: GOOGLE.to_vec(), min_version_code: 0 }
}

fn gms(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).uses_permission(FAKE_PACKAGE_SIGNATURE).signed_by(MICROG)
}

fn env(rules: Vec<SpoofRule>) -> TestEnv {
    let mut cfg = Config::default();
    cfg.signature_spoof = rules;
    TestEnv::with_config(cfg)
}

fn sigs(e: &TestEnv, pkg: &str) -> Vec<Vec<u8>> {
    e.pm.get_package_info(Caller::system(), pkg, GET_SIGNATURES, 0).unwrap().signatures.unwrap()
}

#[test]
fn allowlisted_privileged_package_is_reported_with_googles_certificate_to_everyone() {
    let mut e = env(vec![rule("com.google.android.gms")]);
    e.put_system_app("/product/priv-app", &gms("com.google.android.gms").build());
    e.boot();
    assert_eq!(sigs(&e, "com.google.android.gms"), vec![GOOGLE.to_vec()]);
    let si = e.pm.get_package_info(Caller::system(), "com.google.android.gms", GET_SIGNING_CERTIFICATES, 0).unwrap().signing_info.unwrap();
    assert_eq!(si.signatures, vec![GOOGLE.to_vec()]);
    // hasSigningCertificate agrees (raw and SHA-256), and no longer knows the real key
    assert!(e.pm.has_signing_certificate(Caller::system(), "com.google.android.gms", GOOGLE, 0));
    assert!(e.pm.has_signing_certificate(Caller::system(), "com.google.android.gms", &Sha256::digest(GOOGLE), 1));
    assert!(!e.pm.has_signing_certificate(Caller::system(), "com.google.android.gms", MICROG, 0));
}

#[test]
fn nothing_else_is_ever_spoofed() {
    let mut e = env(vec![rule("com.google.android.gms")]);
    // not privileged: the same package name in /system/app
    let mut plain = env(vec![rule("com.google.android.gms")]);
    plain.put_system_app("/system/app", &gms("com.google.android.gms").build());
    plain.boot();
    assert_eq!(sigs(&plain, "com.google.android.gms"), vec![MICROG.to_vec()]);
    // a privileged package that does not request the permission
    let mut noperm = env(vec![rule("com.google.android.gms")]);
    noperm.put_system_app("/product/priv-app", &PkgBuilder::new("com.google.android.gms").signed_by(MICROG).build());
    noperm.boot();
    assert_eq!(sigs(&noperm, "com.google.android.gms"), vec![MICROG.to_vec()]);
    // the right name signed by somebody else
    let mut other = env(vec![rule("com.google.android.gms")]);
    other.put_system_app("/product/priv-app", &gms("com.google.android.gms").signed_by(b"SOMEONE-ELSE").build());
    other.boot();
    assert_eq!(sigs(&other, "com.google.android.gms"), vec![b"SOMEONE-ELSE".to_vec()]);
    // another package signed by microG's key and asking for the permission: not in the allowlist
    e.put_system_app("/product/priv-app", &gms("com.example.other").build());
    e.boot();
    assert_eq!(sigs(&e, "com.example.other"), vec![MICROG.to_vec()]);
    // a third-party install under the allowlisted name never gets it either (it is not a system package)
    let mut third = env(vec![rule("com.google.android.gms")]);
    third.boot();
    third.must_install(&gms("com.google.android.gms").build());
    assert_eq!(sigs(&third, "com.google.android.gms"), vec![MICROG.to_vec()]);
}

#[test]
fn no_rules_no_spoofing() {
    let mut e = env(vec![]);
    e.put_system_app("/product/priv-app", &gms("com.google.android.gms").build());
    e.boot();
    assert_eq!(sigs(&e, "com.google.android.gms"), vec![MICROG.to_vec()]);
}

fn policy(skip: &[&str], uninstall: &[&str], reinstate: &[&str]) -> Config {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut cfg = Config::default();
    cfg.system_policy = SystemPackagePolicy { skip: v(skip), replacements: vec!["/data/replace".into()], uninstall: v(uninstall), reinstate: v(reinstate) };
    cfg
}

#[test]
fn skipped_packages_are_not_scanned_and_uninstalled_ones_run_for_nobody() {
    let mut e = TestEnv::with_config(policy(&["com.google.android.gms"], &["com.google.android.gm"], &[]));
    e.put_system_app("/product/priv-app", &PkgBuilder::new("com.google.android.gms").signed_by(b"G").build());
    e.put_system_app("/product/app", &PkgBuilder::new("com.google.android.gm").build());
    e.put_system_app("/system/app", &PkgBuilder::new("com.example.keep").build());
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.google.android.gms", 0, 0).is_none());
    assert!(e.pm.get_package_info(Caller::system(), "com.google.android.gm", 0, 0).is_none(), "uninstalled for user 0");
    assert!(e.pm.get_package_info(Caller::system(), "com.google.android.gm", MATCH_UNINSTALLED_PACKAGES, 0).is_some(), "but known to the system");
    assert!(e.pm.get_package_info(Caller::system(), "com.example.keep", 0, 0).is_some());
}

#[test]
fn a_later_boot_in_another_mode_brings_the_packages_back() {
    let mut e = TestEnv::with_config(policy(&[], &["com.google.android.gm"], &[]));
    e.put_system_app("/product/app", &PkgBuilder::new("com.google.android.gm").build());
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.google.android.gm", 0, 0).is_none());
    e.reboot_with(policy(&[], &[], &["com.google.android.gm"]));
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.google.android.gm", 0, 0).is_some(), "reinstated");
}

#[test]
fn a_replacement_in_its_own_folder_survives_the_skip_of_the_same_name() {
    let mut e = TestEnv::with_config(policy(&["com.google.android.gms"], &[], &[]));
    e.put_system_app("/product/priv-app", &PkgBuilder::new("com.google.android.gms").signed_by(b"G").build());
    e.fs.put_apk("/data/replace/Gms/Gms.apk", &PkgBuilder::new("com.google.android.gms").signed_by(b"M").build(), 1_000);
    let mut parts = rbpm::scan::default_partitions();
    parts.push(rbpm::scan::ScanPartition::new("/data/replace", rbpm::scan::PartitionKind::Product, true));
    e.pm.boot(&parts);
    let pi = e.pm.get_package_info(Caller::system(), "com.google.android.gms", GET_SIGNATURES, 0).unwrap();
    assert_eq!(pi.signatures.unwrap(), vec![b"M".to_vec()], "the replacement, not the image's package");
    assert_eq!(pi.application_info.unwrap().source_dir, "/data/replace/Gms/Gms.apk");
}

#[test]
fn version_floor_is_only_a_floor() {
    let mut r = rule("com.google.android.gms");
    r.min_version_code = 263_510_000;
    assert_eq!(r.reported_version(252_432_036), 263_510_000, "an older microG is reported at the floor");
    assert_eq!(r.reported_version(270_000_000), 270_000_000, "a newer one keeps its own number");
    let none = rule("com.android.vending");
    assert_eq!(none.reported_version(84_022_636), 84_022_636, "no floor, no change");
}
