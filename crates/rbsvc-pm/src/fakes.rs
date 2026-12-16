//! Test doubles for the seams of [`crate::traits`]: they record every call (in order) and can inject failures.

use std::sync::Mutex;

use rbbinder::{SpIBinder, Status};

use rbpm::host::*;

use crate::traits::*;

/// A recorded call on the fake installd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalldCall {
    CreateAppData(CreateAppDataRequest),
    DestroyAppData { package: String, user_id: i32, flags: i32 },
    ClearAppData { package: String, user_id: i32, cache_only: bool },
    Dexopt(DexoptRequest),
    ExtractNativeLibs(ExtractLibsRequest),
}

#[derive(Default)]
pub struct FakeInstalld {
    pub calls: Mutex<Vec<InstalldCall>>,
    /// `Some(code)`: `dexopt` fails with that `INSTALL_FAILED_*`.
    pub fail_dexopt: Mutex<Option<i32>>,
    /// Really copy the native libraries (needs real APKs); off by default.
    pub real_native_libs: bool,
}

impl FakeInstalld {
    pub fn calls(&self) -> Vec<InstalldCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl InstalldApi for FakeInstalld {
    fn create_app_data(&self, req: &CreateAppDataRequest) -> HostResult {
        self.calls.lock().unwrap().push(InstalldCall::CreateAppData(req.clone()));
        Ok(())
    }
    fn destroy_app_data(&self, package: &str, user_id: i32, flags: i32) -> HostResult {
        self.calls.lock().unwrap().push(InstalldCall::DestroyAppData { package: package.into(), user_id, flags });
        Ok(())
    }
    fn clear_app_data(&self, package: &str, user_id: i32, cache_only: bool) -> HostResult {
        self.calls.lock().unwrap().push(InstalldCall::ClearAppData { package: package.into(), user_id, cache_only });
        Ok(())
    }
    fn dexopt(&self, req: &DexoptRequest) -> HostResult {
        self.calls.lock().unwrap().push(InstalldCall::Dexopt(req.clone()));
        match *self.fail_dexopt.lock().unwrap() {
            Some(code) => Err(HostError::new(code, "injected dexopt failure")),
            None => Ok(()),
        }
    }
    fn extract_native_libs(&self, req: &ExtractLibsRequest) -> HostResult {
        self.calls.lock().unwrap().push(InstalldCall::ExtractNativeLibs(req.clone()));
        if self.real_native_libs {
            return crate::installd::extract_native_libs(req);
        }
        Ok(())
    }
}

/// Permission manager double: grants are recorded; checks answer from sets.
#[derive(Default)]
pub struct FakePermissions {
    pub grants: Mutex<Vec<GrantPermissionsRequest>>,
    pub removed: Mutex<Vec<(String, i32, Vec<i32>)>>,
    /// uids that hold *every* permission the package manager asks about (`INSTALL_PACKAGES`, `INTERACT_ACROSS_USERS_FULL`, ...).
    pub privileged_uids: Mutex<Vec<i32>>,
    /// (uid, permission) pairs that are granted.
    pub granted_to_uid: Mutex<Vec<(i32, String)>>,
    pub gids: Mutex<Vec<(i32, Vec<i32>)>>,
}

impl FakePermissions {
    pub fn allow(&self, uid: i32, permission: &str) {
        self.granted_to_uid.lock().unwrap().push((uid, permission.to_string()));
    }
    pub fn make_privileged(&self, uid: i32) {
        self.privileged_uids.lock().unwrap().push(uid);
    }
}

impl PermissionHost for FakePermissions {
    fn grant_permissions(&self, req: &GrantPermissionsRequest) {
        self.grants.lock().unwrap().push(req.clone());
    }
    fn remove_permissions(&self, package: &str, app_id: i32, user_ids: &[i32]) {
        self.removed.lock().unwrap().push((package.to_string(), app_id, user_ids.to_vec()));
    }
    fn gids_for_uid(&self, uid: i32) -> Vec<i32> {
        self.gids.lock().unwrap().iter().find(|(u, _)| *u == uid).map(|(_, g)| g.clone()).unwrap_or_default()
    }
    fn granted_permissions(&self, package: &str, _user_id: i32) -> Vec<String> {
        self.grants.lock().unwrap().iter().rev().find(|g| g.package == package).map(|g| g.package_info.requested_permissions.clone()).unwrap_or_default()
    }
    fn check_uid_permission(&self, uid: i32, permission: &str) -> bool {
        self.privileged_uids.lock().unwrap().contains(&uid) || self.granted_to_uid.lock().unwrap().iter().any(|(u, p)| *u == uid && p == permission)
    }
    fn check_permission(&self, permission: &str, package: &str, user_id: i32) -> i32 {
        if self.granted_permissions(package, user_id).iter().any(|p| p == permission) {
            PERMISSION_GRANTED
        } else {
            PERMISSION_DENIED
        }
    }
    fn grant_runtime_permission(&self, _package: &str, _permission: &str, _user_id: i32) -> Result<(), Status> {
        Ok(())
    }
}

#[derive(Default)]
pub struct RecordingBroadcasts {
    pub broadcasts: Mutex<Vec<Broadcast>>,
    pub kills: Mutex<Vec<(String, i32, i32, String)>>,
    pub launch_sender: Mutex<Option<SpIBinder>>,
}

impl RecordingBroadcasts {
    pub fn actions(&self) -> Vec<String> {
        self.broadcasts.lock().unwrap().iter().map(|b| b.action.clone()).collect()
    }
}

impl BroadcastSink for RecordingBroadcasts {
    fn broadcast(&self, b: &Broadcast) {
        self.broadcasts.lock().unwrap().push(b.clone());
    }
    fn kill_app(&self, package: &str, uid: i32, user_id: i32, reason: &str) {
        self.kills.lock().unwrap().push((package.into(), uid, user_id, reason.into()));
    }
    fn launch_intent_sender(&self, _package: &str, _calling_package: &str, _user_id: i32) -> Option<SpIBinder> {
        self.launch_sender.lock().unwrap().clone()
    }
}

#[derive(Default)]
pub struct RecordingPrompt {
    pub requests: Mutex<Vec<ConfirmationRequest>>,
    /// Session ids passed to `cancel_user_confirmation`, in order.
    pub cancelled: Mutex<Vec<i32>>,
}

impl ShellPrompt for RecordingPrompt {
    fn request_user_confirmation(&self, req: &ConfirmationRequest) {
        self.requests.lock().unwrap().push(req.clone());
    }
    fn cancel_user_confirmation(&self, session_id: i32) {
        self.cancelled.lock().unwrap().push(session_id);
    }
}

/// Records the `fillIn` intents sent to a status receiver (the target binder is only counted).
#[derive(Default)]
pub struct RecordingSender {
    pub sent: Mutex<Vec<rbabi_intent::Intent>>,
}

impl PendingIntentSender for RecordingSender {
    fn send(&self, _target: &SpIBinder, fill_in: &rbabi_intent::Intent) -> Result<(), Status> {
        self.sent.lock().unwrap().push(fill_in.clone());
        Ok(())
    }
}
