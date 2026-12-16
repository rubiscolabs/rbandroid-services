//! rbpi's seams over the package and permission services: `UriSvcEnv` (provider lookup, package uids, permission checks,
//! the uid behind an `IApplicationThread`, persistence debounce) and the installd decorator that drops URI grants when an
//! app's data is cleared.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use rbabi_intent::Uri;
use rbbinder::SpIBinder;
use rbpi::core::pi::PiError;
use rbpi::core::uri::{PermissionChecker, ProviderInfo, ProviderLookup, UriEffect, UriEnv};
use rbpi::svc::{UriGrantsService, UriSvcEnv};
use rbpm::pm::Caller;
use rbsvc_am::{Core, ProcessDirectory};
use rbsvc_pm::traits::{InstalldApi, PermissionHost};

use crate::permglue::PermGlue;
use crate::pmglue::Pkgs;

pub struct UriEnvImpl {
    pub pkgs: Arc<Pkgs>,
    pub perms: Arc<PermGlue>,
    pub am: Arc<Core>,
    /// set by `apply(SchedulePersist)`, cleared by the persist timer
    pub dirty: Arc<AtomicBool>,
}

impl ProviderLookup for UriEnvImpl {
    fn resolve_content_provider(&self, authority: &str, user_id: i32, _calling_uid: i32) -> Option<ProviderInfo> {
        let p = self.pkgs.pm.with_pm(|pm| pm.resolve_content_provider(Caller::system(), authority, rbpm::consts::GET_URI_PERMISSION_PATTERNS | rbpm::consts::MATCH_DIRECT_BOOT_AWARE | rbpm::consts::MATCH_DIRECT_BOOT_UNAWARE, user_id))?;
        Some(ProviderInfo {
            authority: p.authority.clone().unwrap_or_default(),
            package: p.c.package_name.clone(),
            name: p.c.name.clone(),
            uid: p.c.application_info.uid,
            exported: p.c.exported,
            grant_uri_permissions: p.grant_uri_permissions,
            uri_permission_patterns: vec![],
            read_permission: p.read_permission.clone(),
            write_permission: p.write_permission.clone(),
            path_permissions: vec![],
            force_uri_permissions: p.force_uri_permissions,
        })
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        let u = self.pkgs.pm.with_pm(|pm| pm.get_package_uid(Caller::system(), package, 0, user_id));
        (u >= 0).then_some(u)
    }
}

impl PermissionChecker for UriEnvImpl {
    fn check_uid_permission(&self, permission: &str, uid: i32) -> bool {
        PermissionHost::check_uid_permission(&*self.perms, uid, permission)
    }
    /// `ActivityManager.checkComponentPermission`.
    fn check_component_permission(&self, permission: &str, uid: i32, owning_uid: i32, exported: bool) -> bool {
        if uid == 0 || uid == 1000 {
            return true;
        }
        if uid % 100000 == owning_uid % 100000 && uid >= 10000 {
            return true;
        }
        if !exported {
            return false;
        }
        permission.is_empty() || PermissionHost::check_uid_permission(&*self.perms, uid, permission)
    }
    fn check_provider_uri_permission(&self, _uri: &Uri, _provider_user_id: i32, _uid: i32, _mode_flags: i32) -> bool {
        true
    }
}

impl UriEnv for UriEnvImpl {}

impl UriSvcEnv for UriEnvImpl {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        PermissionHost::check_uid_permission(&*self.perms, uid, permission)
    }
    fn handle_incoming_user(&self, _pid: i32, uid: i32, user: i32, _name: &str) -> Result<i32, PiError> {
        match user {
            -2 | -3 | 0 => Ok(0),
            _ if uid == 0 || uid == 1000 => Ok(user),
            _ => Err(PiError::Security(format!("Calling uid {uid} cannot act on user {user}: single-user device"))),
        }
    }
    fn uid_of_thread(&self, thread: &SpIBinder) -> Option<i32> {
        let pids: Vec<i32> = self.am.with_pm(|pm, _| pm.all_processes().filter(|p| p.pid > 0).map(|p| p.pid).collect());
        pids.into_iter().filter_map(|pid| self.am.process_by_pid(pid)).find(|s| s.thread.ptr_eq(thread)).map(|s| s.uid)
    }
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
    }
    fn apply(&self, e: &UriEffect) {
        match e {
            UriEffect::SchedulePersist => self.dirty.store(true, Ordering::SeqCst),
            UriEffect::GrantImplicitAccess { target_user_id, target_app_id, provider_uid, retain_on_update, .. } => {
                let recipient = target_user_id * 100000 + target_app_id;
                self.pkgs.pm.with_pm(|pm| pm.grant_implicit_access(recipient, *provider_uid, *retain_on_update));
            }
        }
    }
}

/// The ~10 s debounce of `schedulePersistUriGrants`.
pub fn spawn_persist_timer(uri: UriGrantsService, dirty: Arc<AtomicBool>) {
    std::thread::Builder::new()
        .name("rbpi-persist".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            if dirty.swap(false, Ordering::SeqCst) {
                if let Err(e) = uri.persist_now() {
                    eprintln!("rbserver: persisting URI grants failed: {e}");
                }
            }
        })
        .expect("persist timer");
}

/// `InstalldApi` that tells the URI grants manager when an app's data is cleared (`clearApplicationUserData`).
pub struct GrantsAwareInstalld {
    pub inner: Arc<dyn InstalldApi>,
    pub uri: OnceLock<UriGrantsService>,
}

impl InstalldApi for GrantsAwareInstalld {
    fn create_app_data(&self, req: &rbpm::host::CreateAppDataRequest) -> rbpm::host::HostResult {
        self.inner.create_app_data(req)
    }
    fn destroy_app_data(&self, package: &str, user_id: i32, flags: i32) -> rbpm::host::HostResult {
        self.inner.destroy_app_data(package, user_id, flags)
    }
    fn clear_app_data(&self, package: &str, user_id: i32, cache_only: bool) -> rbpm::host::HostResult {
        let r = self.inner.clear_app_data(package, user_id, cache_only);
        if !cache_only {
            if let Some(u) = self.uri.get() {
                // UriGrantsManagerInternal.removeUriPermissionsForPackage(pkg, user, persistable=true, targetOnly=false)
                let _ = u.remove_for_package(Some(package), user_id, true, false);
            }
        }
        r
    }
    fn dexopt(&self, req: &rbpm::host::DexoptRequest) -> rbpm::host::HostResult {
        self.inner.dexopt(req)
    }
    fn extract_native_libs(&self, req: &rbpm::host::ExtractLibsRequest) -> rbpm::host::HostResult {
        self.inner.extract_native_libs(req)
    }
    fn app_size(&self, package: &str, user_id: i32, app_id: i32, code_paths: &[String]) -> Option<[i64; 6]> {
        self.inner.app_size(package, user_id, app_id, code_paths)
    }
}

/// `PendingIntentSender` of the package manager, connected to rbpi once the PendingIntent service exists.
pub struct LatePmSender {
    pub sender: OnceLock<rbpi::svc::PmSender>,
}

impl rbsvc_pm::traits::PendingIntentSender for LatePmSender {
    fn send(&self, target: &SpIBinder, fill_in: &rbabi_intent::Intent) -> Result<(), rbbinder::Status> {
        match self.sender.get() {
            Some(s) => rbsvc_pm::traits::PendingIntentSender::send(s, target, fill_in),
            None => rbsvc_pm::traits::PendingIntentSender::send(&rbsvc_pm::sender::BinderIntentSender, target, fill_in),
        }
    }
}
