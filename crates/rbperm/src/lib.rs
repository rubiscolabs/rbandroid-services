//! `rbperm`: Android's permission system and AppOps as pure Rust state machines, for Rubisco's `system_server`
//! replacement. Reference: Android 16 QPR2 (`android16-qpr2-release`); see `docs/core/rbperm.md` for the
//! exact binder surface the adapter has to answer.
//!
//! * [`sysconfig`]: `SystemConfig` reader for `/system/etc/{permissions,sysconfig}/*.xml` (+ feature / library
//!   registry).
//! * [`manager::PermissionManager`]: permission registry (declarations, trees, groups, ownership) and per-uid
//!   permission state with the install-time grant rules of `AppIdPermissionPolicy`; runtime grants, flags,
//!   restricted-permission allowlists, split permissions, default-grant hook, prompts, one-time sessions.
//! * [`appops::AppOpsService`]: the app op table (generated), modes, notes/starts with attribution, restrictions,
//!   watchers, foreground resolution, persistence.
//! * [`Rbperm`]: the two glued together (runtime-permission app ops follow the permission state), plus the
//!   `PermissionChecker` ([`checker`]).
//!
//! No threads, no clocks, no filesystem: time and process state come from a [`Host`]; things that must happen
//! outside come out as [`Effect`]s; persistence goes through [`Store`].

#[rustfmt::skip]
mod aid_table;
pub mod appops;
mod appops_persist;
pub mod checker;
pub mod host;
pub mod manager;
pub mod manifest;
#[rustfmt::skip]
mod ops_table;
pub mod persist;
pub mod pkg;
pub mod protection;
pub mod signing;
pub mod sysconfig;
pub mod uid;
pub mod uidstate;
pub mod xml;

pub use appops::{
    AppOpsConfig, AppOpsError, AppOpsService, AttributionSource, ClientId, OpTable, SyncNotedAppOp,
};
pub use host::{
    Caller, Effect, FakeHost, Host, NullHost, PermError, PermResult, UidProcState, WatcherId,
};
pub use manager::{
    DefaultGrant, DefaultGrants, InstalledParams, NoDefaultGrants, Permission, PermissionConfig,
    PermissionDecision, PermissionManager, PinnedAppGrant, PrivappEnforcement,
};
pub use persist::{MemStore, Store};
pub use pkg::{DeclaredPermission, KnownPackage, PackageState, PackageUserState};
pub use protection::{ItemResources, PermissionGroupInfo, PermissionInfo};
pub use signing::SigningInfo;
pub use sysconfig::SystemConfig;

use crate::protection::*;
use std::sync::Arc;

/// Store keys used by [`Rbperm::save`] / [`Rbperm::load`].
pub const STORE_KEY_PERMISSIONS: &str = "permissions.rbstate";
pub const STORE_KEY_APPOPS: &str = "appops.rbstate";

/// The permission manager and AppOps glued together: runtime-permission app op modes follow the permission
/// state (`AppOpService.OnPermissionFlagsChangedListener`), `setUidMode` keeps the legacy `REVOKED_COMPAT` flag in
/// sync (`updatePermissionRevokedCompat`), and package lifecycle events reach both halves.
///
/// Prefer the mutators of this type over `rb.perms.*` for state changes so the AppOps side hears about them; if
/// you do call `rb.perms` mutators directly, call [`Rbperm::sync`] afterwards.
pub struct Rbperm {
    pub perms: PermissionManager,
    pub appops: AppOpsService,
    pub(crate) checker: checker::CheckerState,
    host: Arc<dyn Host>,
}

impl Rbperm {
    pub fn new(
        sys: SystemConfig,
        pcfg: PermissionConfig,
        acfg: AppOpsConfig,
        host: Arc<dyn Host>,
    ) -> Self {
        let perms = PermissionManager::new(sys, pcfg, host.clone());
        let appops = AppOpsService::new(acfg, host.clone());
        Rbperm {
            perms,
            appops,
            checker: Default::default(),
            host,
        }
    }

    /// Defaults everywhere, an empty `SystemConfig` and a given host.
    pub fn with_host(host: Arc<dyn Host>) -> Self {
        Self::new(
            SystemConfig::default(),
            PermissionConfig::default(),
            AppOpsConfig::default(),
            host,
        )
    }

    pub fn host(&self) -> &Arc<dyn Host> {
        &self.host
    }

    /// Feed the permission flag changes to the AppOps half (mode-change notifications of runtime-permission ops,
    /// running-op pausing).
    pub fn sync(&mut self) {
        for c in self.perms.take_flag_changes() {
            self.appops.on_permission_flags_changed(
                &self.perms,
                c.app_id,
                c.user_id,
                &c.permission,
                c.old_flags,
                c.new_flags,
            );
        }
    }

    /// All queued effects of both halves, oldest first within each half (permission effects first).
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        self.sync();
        let mut e = self.perms.drain_effects();
        e.extend(self.appops.drain_effects());
        e
    }

    // ---- package lifecycle -------------------------------------------------------------------------------

    pub fn add_package(&mut self, pkg: PackageState) {
        self.perms.add_package(pkg);
        self.sync();
    }
    /// The package left the system (all users).
    pub fn remove_package(&mut self, name: &str) {
        if let Some(ps) = self.perms.package_state(name).cloned() {
            for u in self.perms.users() {
                self.appops
                    .package_removed(uid::get_uid(u, ps.app_id), name);
            }
            self.perms.remove_package(name);
            // `uidRemoved` once the last package of the app id is gone
            if self.perms.packages_for_app_id(ps.app_id).is_empty() {
                for u in self.perms.users() {
                    self.appops.uid_removed(uid::get_uid(u, ps.app_id));
                }
            }
        }
        self.sync();
    }
    pub fn uninstall_package_for_user(&mut self, name: &str, user_id: i32) {
        self.perms.uninstall_package_for_user(name, user_id);
        if let Some(ps) = self.perms.package_state(name) {
            let u = uid::get_uid(user_id, ps.app_id);
            self.appops.package_removed(u, name);
        }
        self.sync();
    }
    pub fn package_installed(&mut self, name: &str, user_id: i32, params: &InstalledParams) {
        self.perms.package_installed(name, user_id, params);
        self.sync();
    }
    pub fn add_user(&mut self, user_id: i32) {
        self.perms.add_user(user_id);
        self.sync();
    }
    pub fn remove_user(&mut self, user_id: i32) {
        self.perms.remove_user(user_id);
        self.appops.remove_user(user_id);
        self.sync();
    }

    // ---- permission mutators that must reach AppOps -------------------------------------------------------

    pub fn grant_runtime_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
    ) -> PermResult<()> {
        let r = self
            .perms
            .grant_runtime_permission(caller, package, name, user_id);
        self.sync();
        r
    }
    pub fn revoke_runtime_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
        reason: Option<&str>,
    ) -> PermResult<()> {
        let r = self
            .perms
            .revoke_runtime_permission(caller, package, name, user_id, reason);
        self.sync();
        r
    }
    #[allow(clippy::too_many_arguments)]
    pub fn update_permission_flags(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        mask: i32,
        values: i32,
        enforce_adjust_policy: bool,
        user_id: i32,
    ) -> PermResult<()> {
        let r = self.perms.update_permission_flags(
            caller,
            package,
            name,
            mask,
            values,
            enforce_adjust_policy,
            user_id,
        );
        self.sync();
        r
    }
    pub fn permission_request_result(
        &mut self,
        request_id: u64,
        decisions: &[(String, PermissionDecision)],
    ) -> Vec<(String, bool)> {
        let r = self.perms.permission_request_result(request_id, decisions);
        self.sync();
        r
    }
    pub fn grant_default_permissions(&mut self, user_id: i32, policy: &dyn DefaultGrants) {
        self.perms.grant_default_permissions(user_id, policy);
        self.sync();
    }
    pub fn tick(&mut self) {
        self.perms.tick();
        self.sync();
    }

    // ---- AppOps mutators that touch permissions ------------------------------------------------------------

    /// `AppOpsService.setUidMode`: first keeps the legacy `FLAG_PERMISSION_REVOKED_COMPAT` of the runtime
    /// permissions switched by `code` in sync (`updatePermissionRevokedCompat`), then sets the mode. For ops of
    /// runtime permissions the mode itself is not changed (it is derived from the permission).
    pub fn set_uid_mode(
        &mut self,
        caller: Caller,
        code: i32,
        uid_: i32,
        mode: i32,
    ) -> PermResult<()> {
        self.appops
            .enforce_manage_app_ops_modes(&self.perms, caller, uid_)?;
        if code < 0 || code as usize >= ops_table::NUM_OP {
            return Err(PermError::IllegalArgument(format!("Bad operation #{code}")));
        }
        let switch = self.appops.table().op_to_switch(code);
        self.update_permission_revoked_compat(uid_, switch, mode);
        let r = self
            .appops
            .set_uid_mode(&self.perms, caller, code, uid_, mode)
            .map_err(PermError::from);
        self.sync();
        r
    }

    fn update_permission_revoked_compat(&mut self, uid_: i32, switch_code: i32, mode: i32) {
        let user = uid::get_user_id(uid_);
        let packages = self.perms.packages_for_app_id(uid::get_app_id(uid_));
        let Some(package) = packages.first().cloned() else {
            return;
        };
        let sys = Caller::system(self.perms.config().my_pid);
        let target_sdk = packages
            .iter()
            .filter_map(|p| self.perms.package_state(p))
            .map(|p| p.target_sdk_version)
            .min()
            .unwrap_or(sdk::CUR_DEVELOPMENT);
        let supports_runtime = target_sdk >= sdk::M;
        let ops: Vec<i32> = self.appops.table().switched_ops(switch_code).to_vec();
        for code in ops {
            let Some(perm) = self.appops.table().op_to_permission(code) else {
                continue;
            };
            if self.perms.check_uid_permission(uid_, perm) != manager::PERMISSION_GRANTED {
                continue;
            }
            let Some(info) = self.perms.get_permission(perm).map(|p| p.info.clone()) else {
                continue;
            };
            if !info.is_runtime() {
                continue;
            }
            let is_revoked_compat;
            if let Some(bg) = &info.background_permission {
                if self.perms.check_permission(&package, bg, user) == manager::PERMISSION_GRANTED {
                    let bg_revoked = mode != appops::MODE_ALLOWED;
                    let _ = self.perms.update_permission_flags(
                        sys,
                        &package,
                        bg,
                        FLAG_PERMISSION_REVOKED_COMPAT,
                        if bg_revoked {
                            FLAG_PERMISSION_REVOKED_COMPAT
                        } else {
                            0
                        },
                        false,
                        user,
                    );
                }
                is_revoked_compat = mode != appops::MODE_ALLOWED && mode != appops::MODE_FOREGROUND;
            } else {
                is_revoked_compat = mode != appops::MODE_ALLOWED;
            }
            let _ = supports_runtime; // only affects a warning in Android
            let _ = self.perms.update_permission_flags(
                sys,
                &package,
                perm,
                FLAG_PERMISSION_REVOKED_COMPAT,
                if is_revoked_compat {
                    FLAG_PERMISSION_REVOKED_COMPAT
                } else {
                    0
                },
                false,
                user,
            );
        }
    }

    pub fn set_mode(
        &mut self,
        caller: Caller,
        code: i32,
        uid_: i32,
        package: &str,
        mode: i32,
    ) -> PermResult<()> {
        self.appops
            .set_mode(&self.perms, caller, code, uid_, package, mode)
            .map_err(PermError::from)
    }
    pub fn reset_all_modes(
        &mut self,
        caller: Caller,
        user_id: i32,
        package: Option<&str>,
    ) -> PermResult<()> {
        self.appops
            .reset_all_modes(&self.perms, caller, user_id, package)
            .map_err(PermError::from)
    }
    /// A uid's process state changed (call after `Host::uid_state(uid)` returns something new).
    pub fn uid_state_changed(&mut self, uid_: i32, foreground_mode_may_change: bool) {
        self.appops
            .on_uid_state_changed(&self.perms, uid_, foreground_mode_may_change);
    }
    /// The uid's last process died.
    pub fn uid_process_death(&mut self, uid_: i32) {
        self.appops.on_uid_process_death(&self.perms, uid_);
        self.perms.one_time_uid_killed(uid_);
    }

    // ---- persistence ---------------------------------------------------------------------------------------

    pub fn save(&self, store: &mut dyn Store) {
        store.write(STORE_KEY_PERMISSIONS, &self.perms.serialize_state());
        store.write(STORE_KEY_APPOPS, &self.appops.serialize());
    }

    /// Load what [`save`](Self::save) wrote. Call before adding packages. Missing keys are fine (first boot);
    /// corrupt data is an error and leaves that half untouched.
    pub fn load(&mut self, store: &dyn Store) -> Result<(), String> {
        if let Some(t) = store.read(STORE_KEY_PERMISSIONS) {
            self.perms
                .restore_state(&t)
                .map_err(|e| format!("{STORE_KEY_PERMISSIONS}: {e}"))?;
        }
        if let Some(t) = store.read(STORE_KEY_APPOPS) {
            self.appops
                .restore(&t)
                .map_err(|e| format!("{STORE_KEY_APPOPS}: {e}"))?;
        }
        Ok(())
    }
}
