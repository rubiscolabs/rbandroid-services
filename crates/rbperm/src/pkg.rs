//! The package model the permission core is fed with (the `AndroidPackage` + `PackageState` fields that
//! `AppIdPermissionPolicy` reads). rbpm (the package manager core) builds these from parsed manifests.

use crate::protection::{PermissionGroupInfo, PermissionInfo};
use crate::signing::SigningInfo;
use std::collections::BTreeMap;

/// One `<permission>` / `<permission-tree>` element of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredPermission {
    pub info: PermissionInfo,
    pub is_tree: bool,
}

/// `PackageUserState` (the parts the permission policy reads).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageUserState {
    pub installed: bool,
    pub instant_app: bool,
}
impl Default for PackageUserState {
    /// `getUserStateOrDefault`: installed, not instant.
    fn default() -> Self {
        PackageUserState {
            installed: true,
            instant_app: false,
        }
    }
}

/// An installed package as seen by the permission system.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackageState {
    pub package_name: String,
    /// Uid without the user part (`PackageState.getAppId`); packages of a shared user share it.
    pub app_id: i32,
    pub target_sdk_version: i32,
    /// `<uses-permission>` names exactly as in the manifest. Implicit (split / compat) permissions are added by
    /// [`crate::PermissionManager::add_package`].
    pub requested_permissions: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermission>,
    pub permission_groups: Vec<PermissionGroupInfo>,
    /// `<adopt-permissions>` (original package names).
    pub adopt_permissions: Vec<String>,
    pub signing: SigningInfo,
    // partition / privilege (PackageState.isSystem()...)
    pub is_system: bool,
    pub is_privileged: bool,
    pub is_vendor: bool,
    pub is_odm: bool,
    pub is_product: bool,
    pub is_system_ext: bool,
    pub is_oem: bool,
    pub is_updated_system_app: bool,
    /// `Some(module)` for an APK inside an APEX.
    pub apex_module_name: Option<String>,
    pub is_apk_in_updated_apex: bool,
    /// `<attribution android:tag=...>` tags declared by the manifest (valid attribution tags for AppOps).
    pub attribution_tags: std::collections::BTreeSet<String>,
    /// `android:requestLegacyExternalStorage`.
    pub is_request_legacy_external_storage: bool,
    /// Path of the base APK (diagnostics only).
    pub path: String,
    /// Per-user installation state. Missing user = default (installed, not instant).
    pub user_states: BTreeMap<i32, PackageUserState>,
}

impl PackageState {
    pub fn new(package_name: &str, app_id: i32, target_sdk: i32) -> Self {
        PackageState {
            package_name: package_name.into(),
            app_id,
            target_sdk_version: target_sdk,
            ..Default::default()
        }
    }
    pub fn requesting(mut self, perms: &[&str]) -> Self {
        self.requested_permissions
            .extend(perms.iter().map(|s| s.to_string()));
        self
    }
    pub fn declaring(mut self, infos: Vec<PermissionInfo>) -> Self {
        for mut info in infos {
            info.package_name = self.package_name.clone();
            self.declared_permissions.push(DeclaredPermission {
                info,
                is_tree: false,
            });
        }
        self
    }
    pub fn signed(mut self, digest: &str) -> Self {
        self.signing = SigningInfo::single(digest);
        self
    }
    pub fn system(mut self) -> Self {
        self.is_system = true;
        self
    }
    pub fn privileged(mut self) -> Self {
        self.is_system = true;
        self.is_privileged = true;
        self
    }
    pub fn user_state(&self, user: i32) -> PackageUserState {
        self.user_states.get(&user).copied().unwrap_or_default()
    }
}

/// `KnownPackages.PACKAGE_*`: roles the platform resolves to package names. The integrator keeps the sets up to
/// date with [`crate::PermissionManager::set_known_packages`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KnownPackage {
    Installer,
    Verifier,
    SetupWizard,
    SystemTextClassifier,
    PermissionController,
    Configurator,
    IncidentReportApprover,
    AppPredictor,
    Companion,
    Recents,
    /// The file picker (`DocumentsUI`): holds `MANAGE_DOCUMENTS` (`signature|role`) although the image signs it with its own key.
    Documenter,
}
