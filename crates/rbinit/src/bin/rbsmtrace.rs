//! `rbsmtrace [--device /dev/binder] [--quiet-add]`: the service manager (rbsm) with a log line per call.
use std::sync::Arc;

use rbbinder::ProcessState;

fn main() {
    let mut device = String::from("/dev/binder");
    let mut quiet_add = false;
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--device" => device = a.next().expect("--device needs a path"),
            "--quiet-add" => quiet_add = true,
            _ => {
                eprintln!("usage: rbsmtrace [--device PATH] [--quiet-add]");
                std::process::exit(2);
            }
        }
    }
    let ps = ProcessState::open(&device, 0).unwrap_or_else(|e| {
        eprintln!("rbsmtrace: cannot open {device}: {e}");
        std::process::exit(1);
    });
    let svc = rbinit::smtrace::TracingServiceManager::new(rbsm::ServiceManager::new(), move |l| {
        if !(quiet_add && l.starts_with("sm addService")) {
            eprintln!("{l}");
        }
    });
    if let Err(e) = ps.become_context_manager(Arc::clone(&svc) as Arc<dyn rbbinder::Remotable>) {
        eprintln!("rbsmtrace: cannot become the context manager of {device}: {e}");
        std::process::exit(1);
    }
    eprintln!("rbservicemanager: serving {device} (tracing)");
    ps.join_thread_pool();
}
