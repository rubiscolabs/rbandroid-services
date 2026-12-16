//! `rbpm::Host` over the traits of [`crate::traits`], with a queue for the effects that must not run under the
//! package manager lock.
//!
//! * Synchronous effects (the core needs their result): file operations (`std::fs`), installd, the permission
//!   manager grants and the cheap permission/gid queries.
//! * **Deferred** effects (fire and forget): broadcasts, kills, status receivers, user prompts, installer
//!   callbacks. They are pushed on [`HostState`]'s outbox while the `PackageManager` mutex is held and
//!   dispatched by [`crate::service::Shared::flush`] after the lock is released, in the order the core emitted
//!   them. This keeps a re-entrant caller (the activity manager answering a `PACKAGE_ADDED` broadcast by querying
//!   the package manager, a shell prompt that answers at once) from deadlocking on the mutex, and keeps the
//!   lock hold time to the install itself.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rbbinder::SpIBinder;
use rbpm::host::*;

use crate::traits::*;

/// An effect waiting for the lock to be released.
#[derive(Debug, Clone, PartialEq)]
pub enum Deferred {
    Broadcast(Broadcast),
    Kill { package: String, uid: i32, user_id: i32, reason: String },
    Status(IntentSenderId, StatusIntent),
    Prompt(ConfirmationRequest),
    Session(SessionEvent),
}

/// Shared by the core's `Host` and the service: the dependencies, the outbox, the `IntentSender` registry.
pub struct HostState {
    pub installd: Arc<dyn InstalldApi>,
    pub perms: Arc<dyn PermissionHost>,
    pub roles: Arc<dyn RoleSource + Send + Sync>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub features: Vec<FeatureInfo>,
    outbox: Mutex<Vec<Deferred>>,
    senders: Mutex<HashMap<u64, SpIBinder>>,
    next_sender: AtomicU64,
}

impl HostState {
    pub fn new(
        installd: Arc<dyn InstalldApi>,
        perms: Arc<dyn PermissionHost>,
        roles: Arc<dyn RoleSource + Send + Sync>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        features: Vec<FeatureInfo>,
    ) -> HostState {
        HostState { installd, perms, roles, clock, features, outbox: Mutex::new(vec![]), senders: Mutex::new(HashMap::new()), next_sender: AtomicU64::new(1) }
    }

    /// Remembers an `IntentSender`'s `IIntentSender` binder and returns the id the core uses for it.
    pub fn register_sender(&self, target: SpIBinder) -> IntentSenderId {
        let id = self.next_sender.fetch_add(1, Ordering::Relaxed);
        self.senders.lock().unwrap().insert(id, target);
        IntentSenderId(id)
    }

    pub fn sender(&self, id: IntentSenderId) -> Option<SpIBinder> {
        self.senders.lock().unwrap().get(&id.0).cloned()
    }

    /// The final status of an operation releases its sender (a pending-user-action status keeps it).
    pub fn release_sender(&self, id: IntentSenderId) {
        self.senders.lock().unwrap().remove(&id.0);
    }

    pub fn push(&self, d: Deferred) {
        self.outbox.lock().unwrap().push(d);
    }

    pub fn take_outbox(&self) -> Vec<Deferred> {
        std::mem::take(&mut *self.outbox.lock().unwrap())
    }

    pub fn pending_senders(&self) -> usize {
        self.senders.lock().unwrap().len()
    }
}

/// The `Host` handed to `PackageManager::new`.
pub struct ServiceHost(pub Arc<HostState>);

impl RoleSource for ServiceHost {
    fn role_holders(&self, role: &str, user_id: i32) -> Vec<String> {
        self.0.roles.role_holders(role, user_id)
    }
}

fn io(code: i32, what: &str, path: &str, e: std::io::Error) -> HostError {
    HostError::new(code, &format!("{what} {path}: {e}"))
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

impl Host for ServiceHost {
    fn now_ms(&self) -> i64 {
        (self.0.clock)()
    }
    fn system_features(&self) -> Vec<FeatureInfo> {
        self.0.features.clone()
    }
    fn gids_for_uid(&self, uid: i32) -> Vec<i32> {
        self.0.perms.gids_for_uid(uid)
    }
    fn granted_permissions(&self, package: &str, user_id: i32) -> Vec<String> {
        self.0.perms.granted_permissions(package, user_id)
    }
    fn check_uid_permission(&self, uid: i32, permission: &str) -> bool {
        self.0.perms.check_uid_permission(uid, permission)
    }
    fn is_install_from_unknown_sources_allowed(&self, package: &str, uid: i32, user_id: i32) -> bool {
        self.0.perms.is_install_from_unknown_sources_allowed(package, uid, user_id)
    }

    fn file_meta(&self, path: &str) -> Option<FileMeta> {
        let m = std::fs::metadata(path).ok()?;
        let mtime_ms = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
        Some(FileMeta { size: m.len(), mtime_ms, is_dir: m.is_dir() })
    }
    fn list_dir(&self, path: &str) -> Vec<DirEntry> {
        let mut v: Vec<DirEntry> = match std::fs::read_dir(path) {
            Ok(rd) => rd.flatten().map(|e| DirEntry { name: e.file_name().to_string_lossy().into_owned(), is_dir: e.file_type().map(|t| t.is_dir()).unwrap_or(false) }).collect(),
            Err(_) => vec![],
        };
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }
    fn mkdirs(&mut self, path: &str) -> HostResult {
        std::fs::create_dir_all(path).map_err(|e| io(rbpm::consts::INSTALL_FAILED_INSUFFICIENT_STORAGE, "mkdir", path, e))
    }
    fn copy_file(&mut self, from: &str, to: &str) -> HostResult {
        copy_tree(from.as_ref(), to.as_ref()).map_err(|e| io(rbpm::consts::INSTALL_FAILED_INSUFFICIENT_STORAGE, "copy", from, e))
    }
    fn rename(&mut self, from: &str, to: &str) -> HostResult {
        match std::fs::rename(from, to) {
            Ok(()) => Ok(()),
            // across file systems (a staged install on another mount): copy and remove
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                copy_tree(from.as_ref(), to.as_ref()).map_err(|e| io(rbpm::consts::INSTALL_FAILED_INSUFFICIENT_STORAGE, "copy", from, e))?;
                let _ = std::fs::remove_dir_all(from).or_else(|_| std::fs::remove_file(from));
                Ok(())
            }
            Err(e) => Err(io(rbpm::consts::INSTALL_FAILED_INSUFFICIENT_STORAGE, "rename", from, e)),
        }
    }
    fn remove_all(&mut self, path: &str) -> HostResult {
        let p = std::path::Path::new(path);
        let r = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(rbpm::consts::INSTALL_FAILED_INTERNAL_ERROR, "remove", path, e)),
        }
    }

    fn create_app_data(&mut self, req: &CreateAppDataRequest) -> HostResult {
        self.0.installd.create_app_data(req)
    }
    fn destroy_app_data(&mut self, package: &str, user_id: i32, flags: i32) -> HostResult {
        self.0.installd.destroy_app_data(package, user_id, flags)
    }
    fn clear_app_data(&mut self, package: &str, user_id: i32, cache_only: bool) -> HostResult {
        self.0.installd.clear_app_data(package, user_id, cache_only)
    }
    fn extract_native_libs(&mut self, req: &ExtractLibsRequest) -> HostResult {
        self.0.installd.extract_native_libs(req)
    }
    fn dexopt(&mut self, req: &DexoptRequest) -> HostResult {
        self.0.installd.dexopt(req)
    }

    fn grant_permissions(&mut self, req: &GrantPermissionsRequest) {
        self.0.perms.grant_permissions(req)
    }
    fn remove_permissions(&mut self, package: &str, app_id: i32, user_ids: &[i32]) {
        self.0.perms.remove_permissions(package, app_id, user_ids)
    }

    // ---- deferred -----------------------------------------------------------------------------
    fn broadcast(&mut self, b: Broadcast) {
        self.0.push(Deferred::Broadcast(b));
    }
    fn kill_app(&mut self, package: &str, uid: i32, user_id: i32, reason: &str) {
        self.0.push(Deferred::Kill { package: package.into(), uid, user_id, reason: reason.into() });
    }
    fn send_status(&mut self, sender: IntentSenderId, status: &StatusIntent) {
        self.0.push(Deferred::Status(sender, status.clone()));
    }
    fn request_user_confirmation(&mut self, req: &ConfirmationRequest) {
        self.0.push(Deferred::Prompt(req.clone()));
    }
    fn session_event(&mut self, e: SessionEvent) {
        self.0.push(Deferred::Session(e));
    }
}

/// The features a Rubisco phone reports (`SystemConfig.getAvailableFeatures`): what the shell and the stock
/// framework can really provide. Callers can pass their own list in [`crate::Deps`].
pub fn default_system_features() -> Vec<FeatureInfo> {
    let f = |n: &str| FeatureInfo { name: Some(n.to_string()), version: 0, gl_es_version: 0 };
    let mut v: Vec<FeatureInfo> = [
        "android.hardware.touchscreen",
        "android.hardware.touchscreen.multitouch",
        "android.hardware.touchscreen.multitouch.distinct",
        "android.hardware.touchscreen.multitouch.jazzhand",
        "android.hardware.screen.portrait",
        "android.hardware.screen.landscape",
        "android.hardware.faketouch",
        "android.hardware.wifi",
        "android.hardware.location",
        "android.software.webview",
        "android.software.app_widgets",
        "android.software.input_methods",
        "android.software.print",
        "android.software.live_wallpaper",
        "android.software.home_screen",
        "android.software.activities_on_secondary_displays",
        "android.software.picture_in_picture",
        "android.software.freeform_window_management",
        "android.software.securely_removes_users",
        "android.software.device_admin",
        "android.software.managed_users",
        "android.software.verified_boot",
    ]
    .iter()
    .map(|n| f(n))
    .collect();
    v.push(FeatureInfo { name: None, version: 0, gl_es_version: 0x0003_0002 });
    v
}

/// Hardware features of the image's own `permissions/*.xml` that something in this system backs (touch, screens, wifi, location).
/// Everything else the emulator declares (camera, sensors, telephony, bluetooth, nfc, fingerprint, keystore HALs, uwb, usb...) has no
/// service behind it here: an app that sees the feature calls a service that is not there and fails where it would just have
/// hidden the feature.
const IMAGE_HARDWARE_FEATURES: &[&str] = &[
    "android.hardware.touchscreen",
    "android.hardware.touchscreen.multitouch",
    "android.hardware.touchscreen.multitouch.distinct",
    "android.hardware.touchscreen.multitouch.jazzhand",
    "android.hardware.faketouch",
    "android.hardware.screen.portrait",
    "android.hardware.screen.landscape",
    "android.hardware.wifi",
    "android.hardware.location",
    "android.hardware.location.network",
    "android.hardware.ram.normal",
];

/// `android.software.*` features of the image that the faces of rbserver can answer for (the rest of the image's list: `cts`,
/// `telecom`, `virtualization_framework`, `secure_lock_screen`, `companion_device_setup`, `controls`, `midi`, `voice_recognizers`,
/// `device_lock` has no implementation behind it). The deqp levels are GL/Vulkan and follow the graphics policy.
const IMAGE_SOFTWARE_FEATURES: &[&str] = &[
    "android.software.app_enumeration",
    "android.software.autofill",
    "android.software.backup",
    "android.software.cant_save_state",
    "android.software.credentials",
    "android.software.ipsec_tunnels",
    "android.software.live_wallpaper",
    "android.software.webview",
    "android.software.window_magnification",
];

/// The package manager's feature list for a boot whose image declares `image` (`SystemConfig.getAvailableFeatures()` after
/// `readAllPermissions`: name, version): [`default_system_features`] plus what [`IMAGE_HARDWARE_FEATURES`] /
/// [`IMAGE_SOFTWARE_FEATURES`] allow, plus every vendor feature outside `android.*` (`com.google.android.feature.*`: GMS and the Google
/// apps switch on them, no service involved).
///
/// `software_ui` (the rootless VM's `--gfx software`, `rbpm::consts::software_ui_forced`): nothing may advertise GL or Vulkan: no
/// `android.hardware.vulkan.*`, no `android.software.{opengles,vulkan}.deqp.level`, no `android.hardware.opengles.aep`, and the
/// `reqGlEsVersion` entry is 0 (what `ro.opengles.version=0` of that policy says). Otherwise (phone, `--gfx native`) the image's own GL/Vulkan features
/// pass through and `reqGlEsVersion` stays the default (GLES 3.2).
pub fn system_features_for_image(image: &[(String, i32)], software_ui: bool) -> Vec<FeatureInfo> {
    let mut v = default_system_features();
    for (name, version) in image {
        let allowed = IMAGE_HARDWARE_FEATURES.contains(&name.as_str())
            || IMAGE_SOFTWARE_FEATURES.contains(&name.as_str())
            || !name.starts_with("android.")
            || (!software_ui
                && (name.starts_with("android.hardware.vulkan.") || name == "android.hardware.opengles.aep" || name.ends_with(".deqp.level")));
        if !allowed || v.iter().any(|f| f.name.as_deref() == Some(name)) {
            continue;
        }
        v.push(FeatureInfo { name: Some(name.clone()), version: *version, gl_es_version: 0 });
    }
    if software_ui {
        for f in v.iter_mut().filter(|f| f.name.is_none()) {
            f.gl_es_version = 0;
        }
    }
    v
}

#[cfg(test)]
mod feature_policy_tests {
    use super::*;

    fn names(v: &[FeatureInfo]) -> Vec<String> {
        v.iter().filter_map(|f| f.name.clone()).collect()
    }

    #[test]
    fn image_features_are_filtered_and_gl_follows_the_policy() {
        let image: Vec<(String, i32)> = [
            ("android.hardware.wifi", 0),
            ("android.hardware.camera", 0),
            ("android.hardware.telephony", 0),
            ("android.hardware.vulkan.level", 1),
            ("android.software.vulkan.deqp.level", 132711169),
            ("android.software.cts", 0),
            ("android.software.credentials", 0),
            ("com.google.android.feature.GOOGLE_BUILD", 0),
        ]
        .iter()
        .map(|(n, v)| (n.to_string(), *v))
        .collect();
        let sw = system_features_for_image(&image, true);
        let n = names(&sw);
        assert!(n.contains(&"android.hardware.wifi".to_string()));
        assert_eq!(n.iter().filter(|x| *x == "android.hardware.wifi").count(), 1, "no duplicate of a default feature");
        assert!(n.contains(&"android.software.credentials".to_string()));
        assert!(n.contains(&"com.google.android.feature.GOOGLE_BUILD".to_string()));
        for no in ["android.hardware.camera", "android.hardware.telephony", "android.software.cts", "android.hardware.vulkan.level", "android.software.vulkan.deqp.level"] {
            assert!(!n.contains(&no.to_string()), "{no}");
        }
        assert_eq!(sw.iter().find(|f| f.name.is_none()).unwrap().gl_es_version, 0);
        let nat = system_features_for_image(&image, false);
        let n = names(&nat);
        assert!(n.contains(&"android.hardware.vulkan.level".to_string()));
        assert!(n.contains(&"android.software.vulkan.deqp.level".to_string()));
        assert!(!n.contains(&"android.hardware.camera".to_string()));
        assert_eq!(nat.iter().find(|f| f.name.is_none()).unwrap().gl_es_version, 0x30002);
        assert_eq!(nat.iter().find(|f| f.name.as_deref() == Some("android.software.vulkan.deqp.level")).unwrap().version, 132711169);
    }
}
