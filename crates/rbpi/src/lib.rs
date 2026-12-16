//! `rbpi`: the two pieces of `ActivityManagerService` apps use constantly and that `rbsvc-am` did not have:
//! the **PendingIntentController** (`PendingIntent.getActivity/getBroadcast/getService`, `IIntentSender`) and the
//! **UriGrantsManager** (`grantUriPermission`, `FLAG_GRANT_*_URI_PERMISSION`, persistable grants, `checkUriPermission`).
//!
//! * [`core`]: the functional cores. [`core::pi::PendingIntentController`] and [`core::uri::UriGrants`] hold the state and the
//!   rules (no binder, no threads, no clock, no I/O except through traits), return effects, and are tested without Android.
//! * [`svc`]: the binder faces: the `IIntentSender` object of every PendingIntent record, the `IActivityManager` methods
//!   (installed into `rbsvc-am` through its `CodeHandler` hook), the `uri_grants` service (`android.app.IUriGrantsManager`),
//!   and the implementations of the other services' seams (`rbsvc-notify`, `rbsvc-pm`, `rbsvc-task`).
//!
//! Specs: `docs/core/rbpi.md` (cores), `docs/svc/pi.md` (faces). Reference: Android 16 QPR2 `am/PendingIntentController`,
//! `am/PendingIntentRecord`, `ActivityManagerService.getIntentSenderWithFeatureAsApp/sendIntentSender`, `uri/*`.

pub mod core;
pub mod svc;
