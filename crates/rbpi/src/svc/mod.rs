//! The binder faces. See `docs/svc/pi.md`.
//!
//! * [`pending`]: [`PendingIntentService`] and the `IIntentSender` object of every record ([`RecordBinder`]).
//! * [`amwire`]: the `IActivityManager` PendingIntent methods on the wire ([`PiAmHandler`], a `rbsvc-am` `CodeHandler`).
//! * [`urisvc`]: [`UriGrantsService`], `android.app.IUriGrantsManager` (`uri_grants`) and the URI methods of `IActivityManager`.
//! * [`env`]: the seams ([`PiEnv`], [`ActivityLauncher`]) and the real environment over `rbsvc-am` ([`AmEnv`]).
//! * [`adapters`]: the implementations of the notification, package-installer and task-manager seams.
//! * [`events`]: package uninstall -> PendingIntents canceled, URI grants removed.
//! * [`install`]: wiring helper.
//! * [`fakes`]: in-memory environments for tests.

pub mod adapters;
pub mod amwire;
pub mod env;
pub mod events;
pub mod fakes;
pub mod install;
pub mod pending;
pub mod urisvc;

pub use adapters::{NotifySender, PmSender, TaskBridge};
pub use amwire::PiAmHandler;
pub use env::{ActivityLauncher, AmEnv, NoLauncher, PiEnv};
pub use pending::{CallerId, GetArgs, PendingIntentInfo, PendingIntentService, RecordBinder, SendArgs};
pub use urisvc::{UriAmHandler, UriGrantsService, UriSvcEnv, URI_GRANTS_SERVICE_NAME};
