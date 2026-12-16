//! `rbservicemanager [--device /dev/binder]`: becomes the context manager of a binder device.
use std::sync::Arc;

use rbbinder::ProcessState;
use rbsm::ServiceManager;

fn main() {
    let mut device = String::from("/dev/binder");
    let mut vintf_roots: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--device" => device = args.next().expect("--device needs a path"),
            // a root whose {system,system_ext,product,vendor,odm}/etc/vintf manifests declare the AIDL HAL instances
            "--vintf-root" => vintf_roots.push(args.next().expect("--vintf-root needs a path")),
            "-h" | "--help" => {
                eprintln!("usage: rbservicemanager [--device /dev/binder] [--vintf-root /]...");
                return;
            }
            other => {
                eprintln!("rbservicemanager: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let ps = ProcessState::open(&device, 0).unwrap_or_else(|e| {
        eprintln!("rbservicemanager: cannot open {device}: {e}");
        std::process::exit(1);
    });
    let sm = if vintf_roots.is_empty() {
        ServiceManager::new()
    } else {
        let mut d = rbsm::VintfDeclared::new();
        for r in &vintf_roots {
            let one = rbsm::VintfDeclared::from_root(std::path::Path::new(r));
            eprintln!("rbservicemanager: {} declared AIDL instances from {r}", one.len());
            d.merge(one);
        }
        ServiceManager::with_declared(d)
    };
    if let Err(e) = ps.become_context_manager(Arc::new(sm)) {
        eprintln!("rbservicemanager: cannot become the context manager of {device}: {e}");
        std::process::exit(1);
    }
    eprintln!("rbservicemanager: serving {device}");
    // The context manager serves from this thread; more threads aren't needed for a registry.
    ps.join_thread_pool();
}
