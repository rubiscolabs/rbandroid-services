//! Package lifecycle events the activity manager forwards (`ProcessEventsSink::broadcast_side_effect`): a full uninstall cancels the
//! package's PendingIntents (`CANCEL_REASON_OWNER_UNINSTALLED`) and removes the URI permissions granted from and to it, persistable
//! ones included (`BroadcastController`, `ACTION_PACKAGE_REMOVED` with `fullUninstall`). Force stops arrive through the
//! `CodeHandler::package_force_stopped` hook.

use rbbcast::SideEffect;
use rbsvc_am::ProcessEventsSink;

use super::pending::PendingIntentService;
use super::urisvc::UriGrantsService;

pub struct PackageEvents {
    pub pi: PendingIntentService,
    pub uri: UriGrantsService,
}

impl ProcessEventsSink for PackageEvents {
    fn broadcast_side_effect(&self, effect: &SideEffect) {
        if let SideEffect::PackageRemoved { package, uid, user, full_uninstall: true, .. } = effect {
            self.pi.package_uninstalled(package, *uid, *user);
            let _ = self.uri.remove_for_package(Some(package), *user, true, false);
        }
    }
}
