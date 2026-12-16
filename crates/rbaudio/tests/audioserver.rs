//! The real Android 16 `audioserver` against the HAL, in the VM rig. `#[ignore]`d: it needs the extracted rootfs and the
//! smoke-test disk image (`tools/android/smoke.sh` builds them), takes ~20 s, and it *starts a VM*, so it cannot run inside the
//! VM that `cargo test` already runs the tests in. Run it from the host:
//!
//! ```text
//! crates/rbaudio/tools/audioserver-smoke.sh            # the script it wraps, prints PASS/FAIL per check
//! cargo test -p rbaudio --no-run && target/debug/build/rbaudio/*/out/audioserver-* --ignored   # this test, directly on the host
//! ```

use std::path::PathBuf;
use std::process::Command;

#[test]
#[ignore = "starts a VM with the real audioserver: run on the host, see the module docs"]
fn real_audioserver_initializes_against_the_hal() {
    if std::env::var_os("RBVM").is_some() {
        eprintln!("skipped: inside the VM already (run this test binary on the host)");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for f in ["android/rootfs/.manifest.tsv", "android/work/android-root.ext4", "android/work/smoke"] {
        if !root.join(f).exists() {
            eprintln!("skipped: {f} is missing (run tools/android/smoke.sh once)");
            return;
        }
    }
    let out = Command::new(root.join("crates/rbaudio/tools/audioserver-smoke.sh")).output().expect("run the script");
    let text = String::from_utf8_lossy(&out.stdout);
    println!("{text}");
    assert!(out.status.success(), "audioserver-smoke failed:\n{text}\n{}", String::from_utf8_lossy(&out.stderr));
}
