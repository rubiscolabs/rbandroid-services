//! Registering the services with the service manager.

use rbbinder::{Parcel, ProcessState, SpIBinder, Status};

use crate::deps::Deps;
use crate::WindowService;

/// Service manager name of `android.view.IWindowManager`.
pub const SERVICE_WINDOW: &str = "window";
/// Service manager name of `android.hardware.display.IDisplayManager`.
pub const SERVICE_DISPLAY: &str = "display";

/// `dumpsys` priority flags (`IServiceManager.DUMP_FLAG_PRIORITY_DEFAULT`), as rbserver registers.
const DUMP_PRIORITY_DEFAULT: i32 = 1 << 3;
const SM_DESCRIPTOR: &str = "android.os.IServiceManager";
const SM_ADD_SERVICE: u32 = 5;

/// What [`install`] returns.
pub struct Handles {
    /// Shell/task-manager/input access (and the owner of every piece of state).
    pub service: WindowService,
    pub window: SpIBinder,
    pub display: SpIBinder,
}

/// `IServiceManager.addService(name, binder, allowIsolated, dumpPriority)`, exactly as
/// `rbserver::sm::add_service` does it.
fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder) -> Result<(), Status> {
    let mut d = Parcel::new();
    d.write_interface_token(SM_DESCRIPTOR);
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(true);
    d.write_i32(DUMP_PRIORITY_DEFAULT);
    let mut r = cm.transact(SM_ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

/// Builds the window and display services and registers them as `window` and `display` with
/// the service manager behind `cm` (`ProcessState::context_manager()`).
pub fn install(cm: &SpIBinder, deps: Deps) -> Result<Handles, Status> {
    let service = WindowService::new(deps);
    let window = service.window_manager_binder();
    let display = service.display_manager_binder();
    add_service(cm, SERVICE_WINDOW, &window)?;
    add_service(cm, SERVICE_DISPLAY, &display)?;
    Ok(Handles { service, window, display })
}

/// [`install`] against the context manager of a process state.
pub fn install_with_process_state(ps: &ProcessState, deps: Deps) -> Result<Handles, Status> {
    install(&ps.context_manager(), deps)
}
