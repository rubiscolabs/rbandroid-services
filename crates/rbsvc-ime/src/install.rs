//! Registration with the service manager (`crates/rbserver/src/sm.rs` pattern: `IServiceManager.addService`).

use std::sync::Arc;

use rbbinder::{Parcel, SpIBinder, Status};

use crate::shell_bridge::{ShellBridge, SERVICE_NAME as SHELL_BRIDGE_NAME};
use crate::ImeSvc;

/// `Context.INPUT_METHOD_SERVICE`.
pub const SERVICE_NAME: &str = "input_method";

const SM_DESCRIPTOR: &str = "android.os.IServiceManager";
const ADD_SERVICE: u32 = 5;
/// `IServiceManager.DUMP_FLAG_PRIORITY_DEFAULT`.
const DUMP_PRIORITY_DEFAULT: i32 = 8;

/// `IServiceManager.addService(name, service, allowIsolated, dumpPriority)`.
pub fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder, allow_isolated: bool) -> Result<(), Status> {
    let mut d = Parcel::new();
    d.write_interface_token(SM_DESCRIPTOR);
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(allow_isolated);
    d.write_i32(DUMP_PRIORITY_DEFAULT);
    let mut r = cm.transact(ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

/// What [`install`] registered.
pub struct Installed {
    /// The `input_method` service.
    pub input_method: SpIBinder,
    /// The `com.rubisco.ImeShellBridge` service (the shell connects here).
    pub shell_bridge: SpIBinder,
}

/// Registers `input_method` (`IInputMethodManager`) and `com.rubisco.ImeShellBridge` (`IImeShell`) with the
/// service manager `cm`. Call `svc.system_ready()` when the rest of the system is up.
pub fn install(cm: &SpIBinder, svc: &Arc<ImeSvc>) -> Result<Installed, Status> {
    let input_method = svc.binder();
    add_service(cm, SERVICE_NAME, &input_method, false)?;
    let shell_bridge = ShellBridge::new(svc.clone());
    add_service(cm, SHELL_BRIDGE_NAME, &shell_bridge, false)?;
    Ok(Installed { input_method, shell_bridge })
}
