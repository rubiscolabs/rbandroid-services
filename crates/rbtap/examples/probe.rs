//! Kernel-behaviour probes the tap design depends on (run in the VM: `cargo run -p rbtap --example probe`).
use std::sync::Arc;
use rbbinder::status::*;
use rbbinder::*;

fn main() {
    let mount = binderfs::sandbox_mount().expect("RB_BINDERFS");
    let dev = binderfs::create_device(&mount, "probe0").unwrap();

    // Probe A: which uid does the driver report for a client whose binder fd was opened by a
    // thread running as uid 1000 (raw per-thread setresuid), while the process stays root?
    let server = ProcessState::open(&dev, 4).unwrap();
    server
        .become_context_manager(Arc::new(FnService {
            descriptor: "probe.IWho".into(),
            f: |_c: u32, _d: &mut Parcel, r: &mut Parcel, _f: u32| {
                r.write_i32(calling_pid());
                r.write_u32(calling_uid());
                OK
            },
        }))
        .unwrap();
    server.start_thread_pool();
    let who = |ps: &Arc<ProcessState>| {
        let mut r = ps.context_manager().transact(1, &Parcel::new(), 0).unwrap();
        (r.read_i32().unwrap(), r.read_u32().unwrap())
    };
    let root = ProcessState::open(&dev, 1).unwrap();
    println!("A0 root-opened client: pid,uid = {:?} (own pid {}, uid {})", who(&root), std::process::id(), unsafe { libc::getuid() });
    let dev2 = dev.clone();
    let spoofed = std::thread::spawn(move || {
        let r = unsafe { libc::syscall(libc::SYS_setresuid, 1000, 1000, 0) };
        assert_eq!(r, 0, "setresuid: {}", std::io::Error::last_os_error());
        let ps = ProcessState::open(&dev2, 1);
        // restore so the thread can exit cleanly
        unsafe { libc::syscall(libc::SYS_setresuid, 0, 0, 0) };
        ps
    })
    .join()
    .unwrap();
    match spoofed {
        Ok(ps) => println!("A1 client opened by a uid-1000 thread: pid,uid = {:?}", who(&ps)),
        Err(e) => println!("A1 open failed: {e}"),
    }
    // and the same fd used from a thread that is uid 1000 *now* but was opened as root
    let root2 = root.clone();
    let t = std::thread::spawn(move || {
        unsafe { libc::syscall(libc::SYS_setresuid, 1000, 1000, 0) };
        let mut r = root2.context_manager().transact(1, &Parcel::new(), 0).unwrap();
        (r.read_i32().unwrap(), r.read_u32().unwrap())
    })
    .join()
    .unwrap();
    println!("A2 root-opened fd used by a uid-1000 thread: pid,uid = {:?}", t);

    // Probe B: kernel tracing facilities for binder
    for p in [
        "/sys/kernel/tracing/events/binder",
        "/sys/kernel/debug/tracing/events/binder",
        "/sys/kernel/debug/binder",
        "/sys/kernel/debug",
        "/sys/kernel/tracing",
    ] {
        println!("B {p}: exists={}", std::path::Path::new(p).exists());
    }
    let src = std::ffi::CString::new("tracefs").unwrap();
    let tgt = std::ffi::CString::new("/sys/kernel/tracing").unwrap();
    let r = unsafe { libc::mount(src.as_ptr(), tgt.as_ptr(), src.as_ptr(), 0, std::ptr::null()) };
    println!("B mount tracefs: {r} {}", if r < 0 { std::io::Error::last_os_error().to_string() } else { String::new() });
    if let Ok(d) = std::fs::read_dir("/sys/kernel/tracing/events") {
        let mut v: Vec<_> = d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains("binder")).collect();
        v.sort();
        println!("B tracefs events matching binder: {v:?}");
        for n in &v {
            for ev in ["binder_transaction", "binder_transaction_received", "binder_command", "binder_return", "binder_transaction_fd_send"] {
                if let Ok(f) = std::fs::read_to_string(format!("/sys/kernel/tracing/events/{n}/{ev}/format")) {
                    println!("B   {n}/{ev}:\n{f}");
                }
            }
        }
    }
    println!("B binderfs entries: {:?}", std::fs::read_dir(&mount).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()));
    println!("B /proc/version: {}", std::fs::read_to_string("/proc/version").unwrap_or_default().trim());
    println!("B ptrace_scope: {:?}", std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").ok());
}
