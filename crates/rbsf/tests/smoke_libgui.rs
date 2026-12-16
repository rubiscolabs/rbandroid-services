//! Real Android 16 libgui clients (screencap, bootanimation) against this crate, in the rbvm guest.
//! `#[ignore]`d: needs the extracted rootfs and its test disk (`tools/android/extract.sh`, then
//! `tools/android/smoke.sh`), builds its own VM boots (it cannot run inside the cargo runner's
//! VM). Run: `cargo test -p rbsf --test smoke_libgui -- --ignored` or the script directly.

#[test]
#[ignore = "needs android/rootfs and android/work/android-root.ext4 (tools/android/smoke.sh); boots VMs itself"]
fn real_libgui_clients() {
    if std::env::var("RBVM").is_ok() {
        eprintln!("already inside the VM: run this test on the host");
        return;
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/smoke_libgui.sh");
    let st = std::process::Command::new(script).arg("all").status().expect("run the script");
    assert!(st.success());
}
