//! Cross-check against the real AOSP sources compiled on the host (clang++, network for the first
//! fetch). It must run on the host, not in the VM runner, so it is ignored by default:
//!
//!   crates/rbprops/tests/cref/crosscheck.sh
//!
//! (or `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbprops --test cref -- --ignored`)

#[test]
#[ignore = "needs clang++ + network on the host, and starts VMs itself: run tests/cref/crosscheck.sh"]
fn crosscheck_against_aosp_sources() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/cref/crosscheck.sh");
    let st = std::process::Command::new("bash").arg(script).status().expect("bash");
    assert!(st.success(), "crosscheck failed");
}
