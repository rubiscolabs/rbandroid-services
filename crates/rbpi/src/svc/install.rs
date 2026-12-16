//! Wiring: the services and the hooks into `rbsvc-am`.

use std::sync::Arc;

use rbbinder::{Parcel, SpIBinder, Status};
use rbsvc_am::ActivityManager;

use super::amwire::PiAmHandler;
use super::env::{ActivityLauncher, AmEnv};
use super::events::PackageEvents;
use super::pending::PendingIntentService;
use super::urisvc::{UriGrantsService, UriSvcEnv, URI_GRANTS_SERVICE_NAME};
use crate::core::uri::UriStore;

/// The two services after [`install`].
pub struct Installed {
    pub pending_intents: PendingIntentService,
    pub uri_grants: UriGrantsService,
}

const ADD_SERVICE: u32 = 5;

/// `addService(name, binder, allowIsolated, dumpPriority)` on the service manager.
pub fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder, allow_isolated: bool) -> Result<(), String> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(allow_isolated);
    d.write_i32(8); // DUMP_PRIORITY_DEFAULT
    let mut r = cm.transact(ADD_SERVICE, &d, 0).map_err(|s| format!("addService({name}): transport {s}"))?;
    Status::read_header(&mut r).map_err(|e| format!("addService({name}): {e}"))
}

/// Builds both services, installs their `IActivityManager` methods into `am`, and registers `uri_grants` with the service
/// manager. `launcher` starts activities as the creator (`TaskBridge` over `rbsvc-task`); `uri_env` answers provider and
/// permission questions; `store` keeps the persistable grants (and they are restored now).
pub fn install(
    am: &ActivityManager,
    service_manager: &SpIBinder,
    launcher: Arc<dyn ActivityLauncher>,
    uri_env: Arc<dyn UriSvcEnv>,
    store: Option<Arc<dyn UriStore>>,
) -> Result<Installed, String> {
    let pending_intents = PendingIntentService::new(Arc::new(AmEnv::new(am.core.clone(), launcher)));
    am.add_handler(PiAmHandler::new(pending_intents.clone()));
    let uri_grants = UriGrantsService::new(uri_env, store);
    am.add_handler(uri_grants.am_handler());
    am.add_sink(Arc::new(PackageEvents { pi: pending_intents.clone(), uri: uri_grants.clone() }));
    add_service(service_manager, URI_GRANTS_SERVICE_NAME, &uri_grants.binder(), true)?;
    let _ = uri_grants.restore();
    Ok(Installed { pending_intents, uri_grants })
}
