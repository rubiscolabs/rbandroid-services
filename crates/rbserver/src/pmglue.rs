//! The package manager as the other services see it: `rbpm` behind `rbsvc-pm`'s `Shared` lock, answering the seams of
//! the activity manager (`PackageQuery`), the activity-task service (`PackageResolver`), the notification service
//! (`PackageSource`) and the permission service's package events.
//!
//! Lock rule (docs/SYSTEM.md): these methods take the package manager lock for the duration of one query and never
//! call out while holding it.

use std::sync::Arc;

use rbabi_app::{ActivityInfo, ApplicationInfo, ProviderInfo, ServiceInfo};
use rbabi_intent::{ComponentName, Intent};
use rbpm::consts::*;
use rbpm::pm::Caller;
use rbsvc_pm::convert;
use rbsvc_pm::service::Shared;

/// Flags for the system's own queries: every component, whatever the direct-boot state (`PackageManager.MATCH_*`).
const SYS_FLAGS: i64 = MATCH_DISABLED_COMPONENTS | MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE | GET_META_DATA | GET_SHARED_LIBRARY_FILES;

/// Flags of the system's COMPONENT resolution (activities, services, providers, receivers). The real `ActivityTaskSupervisor.resolveIntent` /
/// `ActiveServices` / `BroadcastQueue` ask the package manager with `MATCH_DEFAULT_ONLY | STOCK_PM_FLAGS` (+ direct-boot matching by user
/// state): a component whose enabled state is disabled (`<activity-alias android:enabled="false">`, a manifest `enabled=false`, a
/// `setComponentEnabledSetting`) is NOT found. With `MATCH_DISABLED_COMPONENTS` here every disabled launcher alias of the Fossify apps
/// (15 of them) matched `MAIN + LAUNCHER` and the start opened the chooser instead of the app. Applications keep [`SYS_FLAGS`].
const COMP_FLAGS: i64 = MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE | GET_META_DATA | GET_SHARED_LIBRARY_FILES;

/// Flags of the providers the system hands to apps (`getContentProvider` holders, `bindApplication`'s provider list, `publishContentProviders`): the
/// real `STOCK_PM_FLAGS | GET_URI_PERMISSION_PATTERNS` has NO `GET_META_DATA`. With it every `ProviderInfo` carried a copy of the application's whole
/// meta-data bundle: 13 providers x 384 entries of microG's GmsCore made a 1.5 MB `publishContentProviders` (TransactionTooLargeException, the app died
/// at start). An app that wants a provider's meta-data asks for it (androidx `FileProvider` does).
const PROVIDER_FLAGS: i64 = COMP_FLAGS & !GET_META_DATA;

/// `PackageParser` always gives an app a native library directory (`<code dir>/lib/<isa>`) even when it has no native
/// code; the core leaves it unset (the app then dies in `DexPathList.addNativePath(null)`, docs/SYSTEM.md F5).
pub fn fix_app(a: &mut ApplicationInfo) {
    // `ApplicationInfo.isAllowedToUseHiddenApis`: system apps may call hidden APIs (the real SettingsProvider does:
    // `Bundle.forPair`); the core leaves the policy at "default" (docs/SYSTEM.md F6)
    if a.flags & 1 != 0 && a.hidden_api_policy == -1 {
        a.hidden_api_policy = 0;
    }
    if a.native_library_dir.is_none() {
        let dir = a.source_dir.as_deref().and_then(|s| s.rsplit_once('/')).map(|x| x.0).unwrap_or("");
        let abi = a.primary_cpu_abi.clone().unwrap_or_else(|| if cfg!(target_arch = "x86_64") { "x86_64".into() } else { "arm64-v8a".into() });
        let isa = match abi.as_str() {
            "arm64-v8a" => "arm64",
            "armeabi-v7a" | "armeabi" => "arm",
            x => x,
        };
        a.native_library_dir = Some(format!("{dir}/lib/{isa}"));
    }
}

pub struct Pkgs {
    pub pm: Arc<Shared>,
    /// `(apk, class) -> occludes nothing`: the theme of an activity is resolved once ([`rbsvc_task::PackageResolver::is_translucent`])
    translucent: std::sync::Mutex<std::collections::HashMap<(String, String), bool>>,
}

impl Pkgs {
    pub fn new(pm: Arc<Shared>) -> Arc<Pkgs> {
        Arc::new(Pkgs { pm, translucent: Default::default() })
    }

    /// `(package, base APK path)` of every installed application of user 0 (the shell bridge's app grid).
    pub fn installed_apks(&self) -> Vec<(String, std::path::PathBuf)> {
        self.pm
            .with_pm(|pm| pm.get_installed_applications(Caller::system(), SYS_FLAGS, 0))
            .into_iter()
            .filter(|a| !a.source_dir.is_empty())
            .map(|a| (a.package_name, std::path::PathBuf::from(a.source_dir)))
            .collect()
    }

    /// `PackageManagerInternal.getApplicationInfo`.
    pub fn app_info(&self, package: &str, user: i32) -> Option<ApplicationInfo> {
        self.pm.with_pm(|pm| pm.get_application_info(Caller::system(), package, SYS_FLAGS, user)).map(|a| {
            let mut w = convert::app_info(&a);
            fix_app(&mut w);
            w
        })
    }
}

impl rbsvc_am::PackageQuery for Pkgs {
    fn add_isolated_uid(&self, isolated_uid: i32, owner_uid: i32) {
        self.pm.with_pm(|pm| pm.add_isolated_uid(isolated_uid, owner_uid));
    }

    fn remove_isolated_uid(&self, isolated_uid: i32) {
        self.pm.with_pm(|pm| pm.remove_isolated_uid(isolated_uid));
    }

    fn resolve_service(&self, intent: &Intent, resolved_type: Option<&str>, user: i32) -> Option<ServiceInfo> {
        let i = convert::intent_from_wire(intent);
        let rt = convert::resolved_type(intent, resolved_type);
        let r = self.pm.with_pm(|pm| pm.resolve_service_internal(Caller::system(), &i, rt.as_deref(), COMP_FLAGS, user, true))?;
        r.service_info.map(|s| { let mut w = convert::service_info(&s); fix_app(&mut w.component.application_info); w })
    }

    fn resolve_provider(&self, authority: &str, user: i32) -> Option<ProviderInfo> {
        self.pm.with_pm(|pm| pm.resolve_content_provider(Caller::system(), authority, PROVIDER_FLAGS, user)).map(|p| { let mut w = convert::provider_info(&p); fix_app(&mut w.component.application_info); w })
    }

    fn providers_for_process(&self, process_name: &str, uid: i32) -> Vec<ProviderInfo> {
        self.pm
            .with_pm(|pm| pm.query_content_providers(Caller::system(), Some(process_name), uid, PROVIDER_FLAGS, None))
            .iter()
            // the platform package's providers (`com.android.server.*`) live in services.jar, i.e. in system_server itself,
            // which we are not: no app process can host them (docs/SYSTEM.md F7)
            .filter(|p| p.c.package_name != "android")
            .map(|p| { let mut w = convert::provider_info(p); fix_app(&mut w.component.application_info); w })
            .collect()
    }

    fn application_info(&self, package: &str, user: i32) -> Option<ApplicationInfo> {
        self.app_info(package, user)
    }

    fn package_generation(&self) -> u64 {
        self.pm.with_pm(|pm| pm.generation())
    }

    fn manifest_receivers(&self, user: i32) -> Vec<rbsvc_am::ReceiverRecord> {
        // every <receiver> of every installed package with its filters (`ComponentResolver` roster); the info is the
        // package manager's own `getReceiverInfo`, the filters come from the parsed manifest
        self.pm.with_pm(|pm| {
            let mut out = vec![];
            let pkgs: Vec<_> = pm.package_settings().filter_map(|ps| ps.pkg.clone().map(|p| (ps.name.clone(), p))).collect();
            for (name, pkg) in pkgs {
                for r in &pkg.receivers {
                    let cn = rbpm::intent::ComponentName::new(&name, &r.c.name);
                    if let Some(info) = pm.get_receiver_info(Caller::system(), &cn, COMP_FLAGS, user) {
                        out.push(rbsvc_am::ReceiverRecord {
                            info: { let mut w = convert::activity_info(&info); fix_app(&mut w.component.application_info); w },
                            filters: r.c.intent_filters.iter().map(convert::filter_to_wire).collect(),
                        });
                    }
                }
            }
            out
        })
    }

    fn is_package_startable(&self, package: &str, user: i32) -> bool {
        self.pm.with_pm(|pm| pm.check_package_startable(Caller::system(), package, user)).is_ok()
    }

    fn is_package_persistent(&self, package: &str) -> bool {
        self.pm.with_pm(|pm| pm.get_persistent_applications(Caller::system(), SYS_FLAGS)).iter().any(|a| a.package_name == package)
    }

    fn is_protected_broadcast(&self, action: &str) -> bool {
        self.pm.with_pm(|pm| pm.is_protected_broadcast(action))
    }

    fn instrumentation(&self, class: &rbabi_intent::ComponentName, user: i32) -> Option<rbsvc_am::InstrumentationRec> {
        let cn = rbpm::intent::ComponentName::new(class.package_name(), class.class_name());
        self.pm.with_pm(|pm| pm.get_instrumentation_info(Caller::system(), &cn, SYS_FLAGS, user)).map(|i| rbsvc_am::InstrumentationRec {
            package: i.package_name,
            class: i.name,
            target_package: i.target_package,
            target_processes: i.target_processes,
            handle_profiling: i.handle_profiling,
            functional_test: i.functional_test,
        })
    }

    fn package_state(&self, package: &str, user: i32) -> Option<rbsvc_am::PackageStateInfo> {
        self.pm.with_pm(|pm| {
            let stopped = pm.is_package_stopped_for_user(Caller::system(), package, user).ok()?;
            let available = pm.is_package_available(Caller::system(), package, user);
            Some(rbsvc_am::PackageStateInfo { stopped, available, instant_app: false, permissions_review_required: false })
        })
    }

    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.pm.with_pm(|pm| pm.get_packages_for_uid(Caller::system(), uid)).unwrap_or_default()
    }
}

impl rbsvc_task::PackageResolver for Pkgs {
    fn resolve_activity(&self, intent: &Intent, resolved_type: Option<&str>, flags: i32, user_id: i32) -> Option<ActivityInfo> {
        let i = convert::intent_from_wire(intent);
        let rt = convert::resolved_type(intent, resolved_type);
        let r = self.pm.with_pm(|pm| pm.resolve_intent_internal(Caller::system(), &i, rt.as_deref(), COMP_FLAGS | flags as i64, user_id, true))?;
        r.activity_info.map(|a| { let mut w = convert::activity_info(&a); fix_app(&mut w.component.application_info); w })
    }

    fn get_activity_info(&self, component: &ComponentName, flags: i32, user_id: i32) -> Option<ActivityInfo> {
        let cn = convert::comp_from_wire(component);
        self.pm.with_pm(|pm| pm.get_activity_info(Caller::system(), &cn, COMP_FLAGS | flags as i64, user_id)).map(|a| { let mut w = convert::activity_info(&a); fix_app(&mut w.component.application_info); w })
    }

    fn query_activities(&self, intent: &Intent, resolved_type: Option<&str>, flags: i32, user_id: i32) -> Vec<ActivityInfo> {
        let i = convert::intent_from_wire(intent);
        let rt = convert::resolved_type(intent, resolved_type);
        self.pm
            .with_pm(|pm| pm.query_intent_activities_internal(Caller::system(), &i, rt.as_deref(), COMP_FLAGS | flags as i64, user_id, true))
            .into_iter()
            .filter_map(|r| r.activity_info.map(|a| { let mut w = convert::activity_info(&a); fix_app(&mut w.component.application_info); w }))
            .collect()
    }

    fn packages_for_uid(&self, uid: rbtask::Uid) -> Option<Vec<String>> {
        self.pm.with_pm(|pm| pm.get_packages_for_uid(Caller::system(), uid as i32))
    }

    /// `ActivityRecord.occludesParent() == false`: the activity's theme says `windowIsTranslucent`, or `windowIsFloating` (a dialog), or
    /// `windowNoDisplay` (no window at all). The activity below such an activity stays visible and shown (paused, not stopped): the
    /// permission controller's role dialog, every `Theme.*.Dialog` activity, `Theme.Translucent` trampolines. Without this every activity
    /// was opaque, and the app under a dialog was hidden (a see-through window with the dialog floating over the desktop).
    fn is_translucent(&self, info: &ActivityInfo) -> bool {
        let (Some(apk), Some(class)) = (info.component.application_info.source_dir.clone(), info.component.item.name.clone()) else { return false };
        let key = (apk.clone(), class.clone());
        if let Some(v) = self.translucent.lock().unwrap().get(&key) {
            return *v;
        }
        // the theme needs the app's resource table and the framework's: parsed outside any lock of the package manager
        let r = match rbshell::splash::resolve(std::path::Path::new(&apk), &class, false, "en-US") {
            Some(rbshell::splash::Resolution::Skip(s)) => matches!(s, rbshell::splash::Skip::Translucent | rbshell::splash::Skip::Floating | rbshell::splash::Skip::NoDisplay),
            _ => false,
        };
        self.translucent.lock().unwrap().insert(key, r);
        r
    }
}

#[cfg(test)]
mod translucency_tests {
    //! The activities that must not hide the one below them (`ActivityRecord.occludesParent() == false`), resolved from the REAL image's themes.
    use rbshell::splash::{resolve_in, Resolution, Skip};

    fn ws(p: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p)
    }

    #[test]
    fn the_role_request_dialog_does_not_occlude_the_app_below() {
        let (Ok(fw), Ok(pc)) = (rbapk::Apk::open(ws("android/rootfs/system/framework/framework-res.apk")), rbapk::Apk::open(ws("android/rootfs/apex/com.android.permission/priv-app/GooglePermissionController@361153320/GooglePermissionController.apk"))) else {
            eprintln!("skipped: android/rootfs is not extracted");
            return;
        };
        let r = resolve_in(&pc, Some(&fw), "com.android.permissioncontroller.role.ui.RequestRoleActivity", false, "en-US").expect("resolved");
        assert!(matches!(r, Resolution::Skip(Skip::Translucent | Skip::Floating)), "{r:?}");
    }
}
