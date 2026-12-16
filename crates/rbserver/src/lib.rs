//! rbserver: what Android's `system_server` was, as Rubisco-owned Rust services.
//!
//! Structure:
//! - [`roster`]: every service name the Android 16 framework looks up (generated).
//! - [`stub`]: the catch-all service that answers unimplemented transactions with an
//!   `UnsupportedOperationException` and logs each (service, code) once with the caller.
//! - [`sm`]: the client side of `android.os.IServiceManager` (add/get service).
//! - [`system`]: the composition root (every real service, wired through the glue modules).
//! - [`Server::build`] is the stubs-only mode (stages 1-4 of docs/BOOT.md).

pub mod amglue;
pub mod authface;
pub mod appface;
pub mod appface_data;
pub mod contentsvc;
pub mod battery_source;
pub mod count;
pub mod devicehost;
pub mod effectglue;
pub mod framedump;
pub mod facade;
pub mod imeglue;
pub mod inputface;
pub mod inputglue;
pub mod kcm;
pub mod kcm_data;
pub mod mediaface;
pub mod mediaface_data;
pub mod miscface;
pub mod netface;
pub mod netface_data;
pub mod notifyglue;
pub mod nsdface;
pub mod sensorface;
pub mod nsdface_data;
pub mod permglue;
pub mod pienv;
pub mod pmglue;
pub mod procstate;
pub mod roster;
pub mod shellglue;
pub mod sfglue;
pub mod sm;
pub mod statusbarface;
pub mod storageface;
pub mod stub;
pub mod system;
pub mod threaddump;
pub mod waylandglue;
pub mod wmglue;

use std::sync::Arc;

use rbbinder::{Remotable, SpIBinder};

/// `dumpsys` priority flags used when registering (all of them: our services are all dumpable).
pub const DUMP_PRIORITY_DEFAULT: i32 = 1 << 3;

/// The set of services this server exports.
pub struct Server {
    services: Vec<(String, SpIBinder)>,
}

impl Server {
    /// Builds every service in the roster; real implementations override the stub.
    pub fn build(log: Arc<stub::TraceLog>) -> Server {
        let mut services = Vec::new();
        for (name, descriptor, _src) in roster::ROSTER {
            let svc: Arc<dyn Remotable> =
                Arc::new(stub::UnimplementedService::new(name, descriptor, log.clone()));
            services.push((name.to_string(), SpIBinder::Local(svc)));
        }
        Server { services }
    }

    pub fn services(&self) -> &[(String, SpIBinder)] {
        &self.services
    }

    /// Registers everything with the service manager behind `cm`.
    pub fn register_all(&self, cm: &SpIBinder) -> Result<usize, String> {
        let mut n = 0;
        for (name, b) in &self.services {
            sm::add_service(cm, name, b, true, DUMP_PRIORITY_DEFAULT)
                .map_err(|e| format!("addService({name}): {e}"))?;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{Parcel, Status};
    use rbsm::ServiceManager;

    #[test]
    fn roster_registers_with_the_service_manager() {
        let sm = ServiceManager::new();
        let cm = SpIBinder::Local(Arc::new(sm.clone()));
        let server = Server::build(Arc::new(stub::TraceLog::to(Box::new(std::io::sink()))));
        let n = server.register_all(&cm).unwrap();
        assert!(n >= 100, "roster has {n} services");
        let names = sm.service_names();
        for must in ["activity", "activity_task", "package", "window", "input_method", "notification", "appops", "display", "power", "user"] {
            assert!(names.iter().any(|x| x == must), "{must} missing from roster");
        }
        assert_eq!(sm::list_services(&cm, 0b1111).unwrap().len(), n);
    }

    #[test]
    fn unimplemented_calls_become_unsupported_operation_and_are_logged() {
        let log = Arc::new(stub::TraceLog::to(Box::new(std::io::sink())));
        let svc = SpIBinder::Local(Arc::new(stub::UnimplementedService::new("foo", "x.IFoo", log.clone())));
        let mut d = Parcel::new();
        d.write_interface_token("x.IFoo");
        let mut r = svc.transact(7, &d, 0).unwrap();
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e.exception_code(), Some(rbbinder::status::EX_UNSUPPORTED_OPERATION));
        // oneway: no reply data
        let r = svc.transact(8, &d, rbbinder::FLAG_ONEWAY).unwrap();
        assert_eq!(r.data_size(), 0);
        assert_eq!(log.total(), 2);
        assert_eq!(log.summary().len(), 2);
    }
}
