//! `android.content.pm.IPackageManager`: the typed methods (the generated stub decodes their arguments) implemented
//! over `Shared`; the rest of the 222 methods are answered by hand written handlers in [`crate::pm_handlers`].
//! Transaction codes and the rbpm entry point of every method: `docs/core/rbpm.md` section 6, `docs/svc/pm.md`.

use rbbinder::{Result, SpIBinder, Status};

use rbabi_app::ProviderInfo;
use rbabi_intent::{ComponentName, Intent, IntentFilter, IntentSender, UserHandle};
use rbifaces::r#gen::android::content::pm::i_package_manager::IPackageManager;

use rbpm::consts::*;
use rbpm::pm::Caller;

use crate::convert::*;
use crate::intercept::non_empty;
use crate::service::{Shared, pm_err};
use crate::traits::{PERMISSION_DENIED, PERMISSION_GRANTED};
use std::sync::Arc;

pub struct PmBinder {
    pub sh: Arc<Shared>,
}

impl PmBinder {
    fn c(&self) -> Caller {
        self.sh.caller()
    }
    fn u(&self, c: Caller, user_id: i32, name: &str) -> Result<i32> {
        self.sh.user(c, user_id, name)
    }
}

fn unsupported_ok<T>() -> Result<T> {
    Err(Status::unsupported("not supported by rbpm"))
}

impl IPackageManager for PmBinder {
    /// `getPropertyAsUser`: manifest `<property>` elements are not kept by rbpm yet, so nothing is found (the real service answers null for a missing
    /// property and `PackageManager.getProperty` then throws `NameNotFoundException`; an unsupported answer was a RuntimeException in the app).
    fn get_property_as_user(&self, _property_name: &str, _package_name: &str, _class_name: &str, _user_id: i32) -> Result<Option<rbabi_pm::misc::Property>> {
        Ok(None)
    }
    fn check_package_startable(&self, package_name: &str, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "checkPackageStartable")?;
        self.sh.with_pm(|pm| pm.check_package_startable(c, package_name, u)).map_err(pm_err)
    }
    fn is_package_available(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "isPackageAvailable")?;
        Ok(self.sh.with_pm(|pm| pm.is_package_available(c, package_name, u)))
    }
    fn get_package_uid(&self, package_name: &str, flags: i64, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "getPackageUid")?;
        Ok(self.sh.with_pm(|pm| pm.get_package_uid(c, package_name, flags, u)))
    }
    fn current_to_canonical_package_names(&self, names: &[String]) -> Result<Vec<String>> {
        Ok(self.sh.with_pm(|pm| pm.current_to_canonical_package_names(names)))
    }
    fn canonical_to_current_package_names(&self, names: &[String]) -> Result<Vec<String>> {
        Ok(self.sh.with_pm(|pm| pm.canonical_to_current_package_names(names)))
    }
    fn get_target_sdk_version(&self, package_name: &str) -> Result<i32> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.get_target_sdk_version(c, package_name)))
    }
    fn activity_supports_intent_as_user(&self, class_name: &ComponentName, intent: &Intent, resolved_type: &str, _user_id: i32) -> Result<bool> {
        let c = self.c();
        let comp = comp_from_wire(class_name);
        let it = intent_from_wire(intent);
        let rt = resolved_type_arg(intent, resolved_type);
        Ok(self.sh.with_pm(|pm| pm.activity_supports_intent(c, &comp, &it, rt.as_deref())))
    }
    fn is_protected_broadcast(&self, action_name: &str) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_protected_broadcast(action_name)))
    }
    fn check_signatures(&self, pkg1: &str, pkg2: &str, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "checkSignatures")?;
        Ok(self.sh.with_pm(|pm| pm.check_signatures(c, pkg1, pkg2, u)))
    }
    fn check_uid_signatures(&self, uid1: i32, uid2: i32) -> Result<i32> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.check_uid_signatures(c, uid1, uid2)))
    }
    fn get_all_packages(&self) -> Result<Vec<String>> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.get_all_packages(c)))
    }
    fn get_uid_for_shared_user(&self, shared_user_name: &str) -> Result<i32> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.get_uid_for_shared_user(c, shared_user_name)))
    }
    fn get_flags_for_uid(&self, uid: i32) -> Result<i32> {
        Ok(self.sh.with_pm(|pm| pm.get_flags_for_uid(uid)))
    }
    fn get_private_flags_for_uid(&self, uid: i32) -> Result<i32> {
        Ok(self.sh.with_pm(|pm| pm.get_private_flags_for_uid(uid)))
    }
    fn is_uid_privileged(&self, uid: i32) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_uid_privileged(uid)))
    }
    /// Cross-profile: single user, never.
    fn can_forward_to(&self, _intent: &Intent, _resolved_type: &str, _source_user_id: i32, _target_user_id: i32) -> Result<bool> {
        Ok(false)
    }
    /// `querySyncProviders(out names, out infos)`: every provider with `syncable` set (`PackageManagerService.querySyncProviders`).
    fn query_sync_providers(&self, out_names: &mut Vec<String>, out_info: &mut Vec<ProviderInfo>) -> Result<()> {
        let c = self.c();
        let list = self.sh.with_pm(|pm| pm.query_content_providers(c, None, -1, 0, None));
        for p in list.iter().filter(|p| p.is_syncable) {
            if let Some(a) = &p.authority {
                out_names.push(a.clone());
                out_info.push(provider_info(p));
            }
        }
        Ok(())
    }
    fn finish_package_install(&self, _token: i32, _did_launch: bool) -> Result<()> {
        Ok(())
    }
    fn set_installer_package_name(&self, target_package: &str, installer_package_name: &str) -> Result<()> {
        let c = self.c();
        let inst = non_empty(installer_package_name.to_string());
        self.sh.with_pm(|pm| pm.set_installer_package_name(c, target_package, inst.as_deref())).map_err(pm_err)
    }
    fn relinquish_update_ownership(&self, _target_package: &str) -> Result<()> {
        Ok(())
    }
    fn set_application_category_hint(&self, package_name: &str, category_hint: i32, caller_package_name: &str) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_application_category_hint(c, package_name, category_hint, caller_package_name)).map_err(pm_err)
    }
    fn reset_application_preferences(&self, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "resetApplicationPreferences")?;
        self.sh.with_pm(|pm| pm.reset_application_preferences(c, u)).map_err(pm_err)
    }
    /// `setLastChosenActivity`: not supported by the core, accepted and ignored.
    fn set_last_chosen_activity(&self, _intent: &Intent, _resolved_type: &str, _flags: i32, _filter: &IntentFilter, _match_: i32, _activity: &ComponentName) -> Result<()> {
        Ok(())
    }
    fn add_preferred_activity(&self, filter: &IntentFilter, match_: i32, set: &[ComponentName], activity: &ComponentName, user_id: i32, remove_existing: bool) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "addPreferredActivity")?;
        let (f, set, act) = (filter_from_wire(filter), set.iter().map(comp_from_wire).collect::<Vec<_>>(), comp_from_wire(activity));
        self.sh
            .with_pm(|pm| if remove_existing { pm.replace_preferred_activity(c, f, match_, set, act, u) } else { pm.add_preferred_activity(c, f, match_, set, act, u, false) })
            .map_err(pm_err)
    }
    fn replace_preferred_activity(&self, filter: &IntentFilter, match_: i32, set: &[ComponentName], activity: &ComponentName, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "replacePreferredActivity")?;
        let (f, set, act) = (filter_from_wire(filter), set.iter().map(comp_from_wire).collect::<Vec<_>>(), comp_from_wire(activity));
        self.sh.with_pm(|pm| pm.replace_preferred_activity(c, f, match_, set, act, u)).map_err(pm_err)
    }
    fn clear_package_preferred_activities(&self, package_name: &str) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.clear_package_preferred_activities(c, package_name)).map_err(pm_err)
    }
    /// `getPreferredActivities(out filters, out activities, packageName)`; the return value is always 0 in Android.
    fn get_preferred_activities(&self, out_filters: &mut Vec<IntentFilter>, out_activities: &mut Vec<ComponentName>, package_name: &str) -> Result<i32> {
        let pkg = non_empty(package_name.to_string());
        let list = self.sh.with_pm(|pm| pm.get_preferred_activities(pkg.as_deref()));
        for (f, a) in list {
            out_filters.push(filter_to_wire(&f));
            out_activities.push(comp_to_wire(&a));
        }
        Ok(0)
    }
    fn add_persistent_preferred_activity(&self, filter: &IntentFilter, activity: &ComponentName, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "addPersistentPreferredActivity")?;
        let act = comp_from_wire(activity);
        let f = filter_from_wire(filter);
        self.sh.with_pm(|pm| pm.add_preferred_activity(c, f, 0, vec![act.clone()], act, u, true)).map_err(pm_err)
    }
    fn clear_package_persistent_preferred_activities(&self, package_name: &str, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "clearPackagePersistentPreferredActivities")?;
        self.sh.with_pm(|pm| pm.clear_package_persistent_preferred_activities(c, package_name, u)).map_err(pm_err)
    }
    /// Filter granular removal is not implemented by the core (it needs the owner package): a no-op.
    fn clear_persistent_preferred_activity(&self, _filter: &IntentFilter, _user_id: i32) -> Result<()> {
        Ok(())
    }
    fn add_cross_profile_intent_filter(&self, _f: &IntentFilter, _owner: &str, _src: i32, _dst: i32, _flags: i32) -> Result<()> {
        Ok(())
    }
    fn remove_cross_profile_intent_filter(&self, _f: &IntentFilter, _owner: &str, _src: i32, _dst: i32, _flags: i32) -> Result<bool> {
        Ok(false)
    }
    fn clear_cross_profile_intent_filters(&self, _src: i32, _owner: &str) -> Result<()> {
        Ok(())
    }
    /// Distracting-package restrictions are not supported: every name "failed".
    fn set_distracting_package_restrictions_as_user(&self, package_names: &[String], _restriction_flags: i32, _user_id: i32) -> Result<Vec<String>> {
        Ok(package_names.to_vec())
    }
    fn get_unsuspendable_packages_for_user(&self, package_names: &[String], user_id: i32) -> Result<Vec<String>> {
        let c = self.c();
        let u = self.u(c, user_id, "getUnsuspendablePackagesForUser")?;
        Ok(self.sh.with_pm(|pm| pm.get_unsuspendable_packages(package_names, u)))
    }
    fn is_package_suspended_for_user(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "isPackageSuspendedForUser")?;
        self.sh.with_pm(|pm| pm.is_package_suspended_for_user(c, package_name, u)).map_err(pm_err)
    }
    fn is_package_quarantined_for_user(&self, _package_name: &str, _user_id: i32) -> Result<bool> {
        Ok(false)
    }
    fn is_package_stopped_for_user(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "isPackageStoppedForUser")?;
        self.sh.with_pm(|pm| pm.is_package_stopped_for_user(c, package_name, u)).map_err(pm_err)
    }
    fn set_home_activity(&self, class_name: &ComponentName, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setHomeActivity")?;
        let comp = comp_from_wire(class_name);
        self.sh.with_pm(|pm| pm.set_home_activity(c, &comp, u)).map_err(pm_err)
    }
    fn override_label_and_icon(&self, component_name: &ComponentName, non_localized_label: &str, icon: i32, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "overrideLabelAndIcon")?;
        let comp = comp_from_wire(component_name);
        let label = non_empty(non_localized_label.to_string());
        self.sh.with_pm(|pm| pm.override_label_and_icon(c, &comp, label.as_deref(), icon, u)).map_err(pm_err)
    }
    fn restore_label_and_icon(&self, component_name: &ComponentName, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "restoreLabelAndIcon")?;
        let comp = comp_from_wire(component_name);
        self.sh.with_pm(|pm| pm.restore_label_and_icon(c, &comp, u)).map_err(pm_err)
    }
    fn set_component_enabled_setting(&self, component_name: &ComponentName, new_state: i32, flags: i32, user_id: i32, calling_package: &str) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setComponentEnabledSetting")?;
        let comp = comp_from_wire(component_name);
        self.sh.with_pm(|pm| pm.set_component_enabled_setting(c, &comp, new_state, flags, u, Some(calling_package))).map_err(pm_err)
    }
    fn get_component_enabled_setting(&self, component_name: &ComponentName, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "getComponentEnabledSetting")?;
        let comp = comp_from_wire(component_name);
        self.sh.with_pm(|pm| pm.get_component_enabled_setting(c, &comp, u)).map_err(pm_err)
    }
    fn set_application_enabled_setting(&self, package_name: &str, new_state: i32, flags: i32, user_id: i32, calling_package: &str) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setApplicationEnabledSetting")?;
        self.sh.with_pm(|pm| pm.set_application_enabled_setting(c, package_name, new_state, flags, u, Some(calling_package))).map_err(pm_err)
    }
    fn get_application_enabled_setting(&self, package_name: &str, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "getApplicationEnabledSetting")?;
        self.sh.with_pm(|pm| pm.get_application_enabled_setting(c, package_name, u)).map_err(pm_err)
    }
    fn log_app_process_start_if_needed(&self, _package_name: &str, _process_name: &str, _uid: i32, _seinfo: &str, _apk_file: &str, _pid: i32) -> Result<()> {
        Ok(())
    }
    fn flush_package_restrictions_as_user(&self, _user_id: i32) -> Result<()> {
        Ok(())
    }
    fn set_package_stopped_state(&self, package_name: &str, stopped: bool, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setPackageStoppedState")?;
        self.sh.with_pm(|pm| pm.set_package_stopped_state(c, package_name, stopped, u)).map_err(pm_err)
    }
    fn clear_application_profile_data(&self, _package_name: &str) -> Result<()> {
        // ART profiles are installd's: nothing recorded in the core (docs/core/rbpm.md row 100)
        Ok(())
    }
    fn get_system_shared_library_names(&self) -> Result<Vec<String>> {
        Ok(self.sh.with_pm(|pm| pm.get_system_shared_library_names()))
    }
    fn get_system_shared_library_names_and_paths(&self) -> Result<std::collections::BTreeMap<String, String>> {
        Ok(self.sh.with_pm(|pm| pm.get_system_shared_library_names_and_paths()))
    }
    fn has_system_feature(&self, name: &str, version: i32) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.has_system_feature(name, version)))
    }
    fn get_initial_non_stopped_system_packages(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn is_safe_mode(&self) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_safe_mode()))
    }
    fn has_system_uid_errors(&self) -> Result<bool> {
        Ok(false)
    }
    fn notify_package_use(&self, _package_name: &str, _reason: i32) -> Result<()> {
        Ok(())
    }
    fn notify_dex_load(&self, _loading_package_name: &str, _class_loader_context_map: &std::collections::BTreeMap<String, String>, _loader_isa: &str) -> Result<()> {
        Ok(())
    }
    fn register_dex_module(&self, _package_name: &str, _dex_module_path: &str, _is_shared_module: bool, _callback: &SpIBinder) -> Result<()> {
        Ok(())
    }
    fn set_install_location(&self, loc: i32) -> Result<bool> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_install_location(c, loc)).map_err(pm_err)
    }
    fn get_install_location(&self) -> Result<i32> {
        Ok(self.sh.with_pm(|pm| pm.get_install_location()))
    }
    fn install_existing_package_as_user(&self, package_name: &str, user_id: i32, install_flags: i32, install_reason: i32, _white_listed_permissions: &[String]) -> Result<i32> {
        let c = self.c();
        let u = self.sh.resolve_user(c, user_id, true, true, "installExistingPackage")?;
        Ok(self.sh.with_pm(|pm| pm.install_existing_package(c, package_name, u, install_flags, install_reason)))
    }
    fn get_intent_verification_status(&self, package_name: &str, user_id: i32) -> Result<i32> {
        Ok(self.sh.with_pm(|pm| pm.get_intent_verification_status(package_name, user_id)))
    }
    fn update_intent_verification_status(&self, _package_name: &str, _status: i32, _user_id: i32) -> Result<bool> {
        Ok(false)
    }
    fn is_first_boot(&self) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_first_boot()))
    }
    fn is_device_upgrading(&self) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_device_upgrading()))
    }
    fn is_storage_low(&self) -> Result<bool> {
        Ok(false)
    }
    fn set_application_hidden_setting_as_user(&self, package_name: &str, hidden: bool, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "setApplicationHiddenSettingAsUser")?;
        self.sh.with_pm(|pm| pm.set_application_hidden_setting(c, package_name, hidden, u)).map_err(pm_err)
    }
    fn get_application_hidden_setting_as_user(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "getApplicationHiddenSettingAsUser")?;
        self.sh.with_pm(|pm| pm.get_application_hidden_setting(c, package_name, u)).map_err(pm_err)
    }
    fn set_system_app_hidden_until_installed(&self, package_name: &str, hidden: bool) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_system_app_hidden_until_installed(c, package_name, hidden)).map_err(pm_err)
    }
    fn set_system_app_install_state(&self, package_name: &str, installed: bool, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "setSystemAppInstallState")?;
        let ok = self.sh.with_pm(|pm| {
            if installed {
                pm.install_existing_package(c, package_name, u, 0, INSTALL_REASON_UNKNOWN) == INSTALL_SUCCEEDED
            } else {
                pm.delete_existing_package(c, package_name, u).code == DELETE_SUCCEEDED
            }
        });
        Ok(ok)
    }
    fn get_package_installer(&self) -> Result<SpIBinder> {
        Ok(crate::installer_binder::installer_binder(&self.sh))
    }
    fn set_block_uninstall_for_user(&self, package_name: &str, block_uninstall: bool, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "setBlockUninstallForUser")?;
        self.sh.with_pm(|pm| pm.set_block_uninstall(c, package_name, block_uninstall, u)).map_err(pm_err)
    }
    fn get_block_uninstall_for_user(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "getBlockUninstallForUser")?;
        Ok(self.sh.with_pm(|pm| pm.get_block_uninstall(package_name, u)))
    }
    fn is_instant_app(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "isInstantApp")?;
        Ok(self.sh.with_pm(|pm| pm.is_instant_app(c, package_name, u)))
    }
    fn set_update_available(&self, package_name: &str, update_available: bool) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_update_available(c, package_name, update_available)).map_err(pm_err)
    }
    fn is_package_device_admin_on_any_user(&self, _package_name: &str) -> Result<bool> {
        Ok(false)
    }
    fn get_install_reason(&self, package_name: &str, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "getInstallReason")?;
        Ok(self.sh.with_pm(|pm| pm.get_install_reason(c, package_name, u)))
    }
    fn can_request_package_installs(&self, package_name: &str, user_id: i32) -> Result<bool> {
        let c = self.c();
        let u = self.u(c, user_id, "canRequestPackageInstalls")?;
        self.sh.with_pm(|pm| pm.can_request_package_installs(c, package_name, u)).map_err(pm_err)
    }
    fn delete_preloads_file_cache(&self) -> Result<()> {
        Ok(())
    }
    fn set_harmful_app_warning(&self, package_name: &str, warning: &str, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setHarmfulAppWarning")?;
        let w = non_empty(warning.to_string());
        self.sh.with_pm(|pm| pm.set_harmful_app_warning(c, package_name, w.as_deref(), u)).map_err(pm_err)
    }
    fn has_signing_certificate(&self, package_name: &str, signing_certificate: &[u8], flags: i32) -> Result<bool> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.has_signing_certificate(c, package_name, signing_certificate, flags)))
    }
    fn has_uid_signing_certificate(&self, uid: i32, signing_certificate: &[u8], flags: i32) -> Result<bool> {
        let c = self.c();
        Ok(self.sh.with_pm(|pm| pm.has_uid_signing_certificate(c, uid, signing_certificate, flags)))
    }
    fn is_package_state_protected(&self, package_name: &str, user_id: i32) -> Result<bool> {
        Ok(self.sh.with_pm(|pm| pm.is_package_state_protected(package_name, user_id)))
    }
    fn send_device_customization_ready_broadcast(&self) -> Result<()> {
        self.sh.send_device_customization_ready();
        Ok(())
    }
    fn get_runtime_permissions_version(&self, user_id: i32) -> Result<i32> {
        Ok(self.sh.with_pm(|pm| pm.get_runtime_permissions_version(user_id)))
    }
    fn set_runtime_permissions_version(&self, version: i32, user_id: i32) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_runtime_permissions_version(c, version, user_id)).map_err(pm_err)
    }
    fn notify_packages_replaced_received(&self, _packages: &[String]) -> Result<()> {
        Ok(())
    }
    fn get_launch_intent_sender_for_package(&self, package_name: &str, calling_package: &str, _feature_id: &str, user_id: i32) -> Result<IntentSender> {
        let c = self.c();
        let u = self.u(c, user_id, "getLaunchIntentSenderForPackage")?;
        match self.sh.launch_intent_sender(package_name, calling_package, u) {
            Some(b) => Ok(IntentSender::new(b)),
            None => unsupported_ok(),
        }
    }
    fn get_app_op_permission_packages(&self, permission_name: &str, user_id: i32) -> Result<Vec<String>> {
        Ok(self.sh.perms.app_op_permission_packages(permission_name, user_id))
    }
    fn remove_permission(&self, name: &str) -> Result<()> {
        self.sh.perms.remove_permission(name)
    }
    fn check_permission(&self, perm_name: &str, pkg_name: &str, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "checkPermission")?;
        Ok(self.sh.perms.check_permission(perm_name, pkg_name, u))
    }
    fn grant_runtime_permission(&self, package_name: &str, permission_name: &str, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "grantRuntimePermission")?;
        self.sh.perms.grant_runtime_permission(package_name, permission_name, u)
    }
    fn check_uid_permission(&self, perm_name: &str, uid: i32) -> Result<i32> {
        Ok(if self.sh.perms.check_uid_permission(uid, perm_name) { PERMISSION_GRANTED } else { PERMISSION_DENIED })
    }
    fn get_mime_group(&self, _package_name: &str, _group: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn set_splash_screen_theme(&self, package_name: &str, theme_name: &str, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setSplashScreenTheme")?;
        let t = non_empty(theme_name.to_string());
        self.sh.with_pm(|pm| pm.set_splash_screen_theme(c, package_name, t.as_deref(), u)).map_err(pm_err)
    }
    fn get_user_min_aspect_ratio(&self, package_name: &str, user_id: i32) -> Result<i32> {
        let c = self.c();
        let u = self.u(c, user_id, "getUserMinAspectRatio")?;
        Ok(self.sh.with_pm(|pm| pm.get_user_min_aspect_ratio(c, package_name, u)))
    }
    fn set_user_min_aspect_ratio(&self, package_name: &str, user_id: i32, aspect_ratio: i32) -> Result<()> {
        let c = self.c();
        let u = self.u(c, user_id, "setUserMinAspectRatio")?;
        self.sh.with_pm(|pm| pm.set_user_min_aspect_ratio(c, package_name, u, aspect_ratio)).map_err(pm_err)
    }
    fn is_auto_revoke_whitelisted(&self, package_name: &str) -> Result<bool> {
        Ok(self.sh.perms.is_auto_revoke_whitelisted(package_name))
    }
    fn make_provider_visible(&self, recipient_app_id: i32, visible_authority: &str) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.make_provider_visible(c, recipient_app_id, visible_authority)).map_err(pm_err)
    }
    fn make_uid_visible(&self, recipient_app_id: i32, visible_uid: i32) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.make_uid_visible(c, recipient_app_id, visible_uid)).map_err(pm_err)
    }
    fn set_keep_uninstalled_packages(&self, package_list: &[String]) -> Result<()> {
        let c = self.c();
        self.sh.with_pm(|pm| pm.set_keep_uninstalled_packages(c, package_list)).map_err(pm_err)
    }
    fn can_package_query(&self, source_package_name: &str, target_package_names: &[String], user_id: i32) -> Result<Vec<bool>> {
        let c = self.c();
        let u = self.u(c, user_id, "canPackageQuery")?;
        self.sh.with_pm(|pm| pm.can_package_query(c, source_package_name, target_package_names, u)).map_err(pm_err)
    }
    fn wait_for_handler(&self, _timeout_millis: i64, _for_background_handler: bool) -> Result<bool> {
        Ok(true)
    }
    fn register_package_monitor_callback(&self, callback: &SpIBinder, user_id: i32) -> Result<()> {
        let c = self.c();
        let u = self.sh.resolve_user(c, user_id, true, true, "registerPackageMonitorCallback")?;
        self.sh.register_monitor(callback, u);
        Ok(())
    }
    fn unregister_package_monitor_callback(&self, callback: &SpIBinder) -> Result<()> {
        self.sh.unregister_monitor(callback);
        Ok(())
    }
    fn is_app_archivable(&self, _package_name: &str, _user: &UserHandle) -> Result<bool> {
        Ok(false)
    }
    fn get_app_metadata_source(&self, _package_name: &str, _user_id: i32) -> Result<i32> {
        Ok(0)
    }
    fn is_page_size_compat_enabled(&self, _package_name: &str) -> Result<bool> {
        Ok(false)
    }
    fn get_all_apex_directories(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

/// `resolvedType` for the core: what the caller sent, else the intent's explicit type (see [`crate::convert::resolved_type`]).
pub fn resolved_type_arg(intent: &Intent, resolved: &str) -> Option<String> {
    resolved_type(intent, if resolved.is_empty() { None } else { Some(resolved) })
}

