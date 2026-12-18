//! The hand written part of the `IPackageManager` adapter: every method whose AIDL types `rbifaces` does not map
//! (`PackageInfo`, `ResolveInfo`, `ParceledListSlice`, `SuspendDialogInfo`, ...) or whose result can be `null` (the
//! framework relies on `getApplicationInfo`/`getActivityInfo`/... returning null for "not found").
//!
//! Registered by [`build_package_binder`] on top of the generated stub, which answers all the other codes
//! (and `UnsupportedOperationException` for the methods nobody implements: see `docs/svc/pm.md`).

use std::sync::Arc;

use rbbinder::{Parcel, Parcelable, SpIBinder, Status};

use rbabi_app::{FeatureInfo, ProviderInfo, VersionedPackage};
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter, PersistableBundle};
use rbabi_pm::util::classes;
use rbabi_pm::{ChangedPackages, ComponentEnabledSetting, InstallSourceInfo, InstantAppInfo, ModuleInfo, PermissionGroupInfo, PermissionInfo, ResolveInfo, SuspendDialogInfo};
use rbifaces::r#gen::android::content::pm::i_package_data_observer::PackageDataObserverProxy;
use rbifaces::r#gen::android::content::pm::i_package_data_observer::IPackageDataObserver;
use rbifaces::r#gen::android::content::pm::i_package_delete_observer::{IPackageDeleteObserver, PackageDeleteObserverProxy};
use rbifaces::r#gen::android::content::pm::i_package_delete_observer2::{IPackageDeleteObserver2, PackageDeleteObserver2Proxy};
use rbifaces::r#gen::android::content::pm::i_package_manager::{DESCRIPTOR, PackageManagerStub, transactions as t};


use crate::convert::*;
use crate::intercept::*;
use crate::pm_binder::{PmBinder, resolved_type_arg};
use crate::service::{Shared, pm_err};

/// An empty `ParceledListSlice` (typed object, 0 items).
struct EmptySlice;
impl Reply for EmptySlice {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(1);
        p.write_i32(0);
    }
}

/// A null `ParcelFileDescriptor` (`writeTypedObject(null)`).
struct NullFd;
impl Reply for NullFd {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(0)
    }
}

fn typed_opt<T: Parcelable, U>(o: Option<U>, f: impl FnOnce(&U) -> T) -> Typed<T> {
    Typed(o.as_ref().map(f))
}

/// `PackageManagerStub<PmBinder>` plus the hand written handlers.
pub fn build_package_binder(sh: &Arc<Shared>) -> SpIBinder {
    let stub = PackageManagerStub::new(PmBinder { sh: sh.clone() });
    let mut ic = Intercept::new(DESCRIPTOR, Arc::new(stub));
    install_handlers(&mut ic, sh);
    ic.into_binder()
}

/// The transaction codes answered by hand (documentation and the "every method answered" test).
pub fn handled_codes(sh: &Arc<Shared>) -> Vec<u32> {
    let mut ic = Intercept::new(DESCRIPTOR, Arc::new(PackageManagerStub::new(PmBinder { sh: sh.clone() })));
    install_handlers(&mut ic, sh);
    ic.codes()
}

fn install_handlers(ic: &mut Intercept, sh: &Arc<Shared>) {
    // ---- package / application / component info ---------------------------------------------------------------------
    macro_rules! on {
        ($code:expr, |$s:ident, $d:ident, $c:ident| $body:block) => {{
            let $s = sh.clone();
            ic.handle($code, move |$d: &mut Parcel| {
                let $c = $s.caller();
                let r: Result<_, Status> = (|| $body)();
                r
            });
        }};
    }

    on!(t::GET_PACKAGE_INFO, |s, d, c| {
        let (pkg, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getPackageInfo")?;
        Ok(typed_opt(s.with_pm(|pm| pm.get_package_info(c, &pkg, flags, u)), package_info))
    });
    on!(t::GET_PACKAGE_INFO_VERSIONED, |s, d, c| {
        let vp: VersionedPackage = d.a_parcelable()?;
        let (flags, user) = (d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getPackageInfoVersioned")?;
        let pkg = vp.package_name.clone().unwrap_or_default();
        Ok(typed_opt(s.with_pm(|pm| pm.get_package_info_versioned(c, &pkg, vp.version_code, flags, u)), package_info))
    });
    on!(t::GET_PACKAGE_GIDS, |s, d, c| {
        let (pkg, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getPackageGids")?;
        Ok(Ints(s.with_pm(|pm| pm.get_package_gids(c, &pkg, flags, u))))
    });
    on!(t::GET_APPLICATION_INFO, |s, d, c| {
        let (pkg, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getApplicationInfo")?;
        Ok(typed_opt(s.with_pm(|pm| pm.get_application_info(c, &pkg, flags, u)), app_info))
    });
    on!(t::GET_ACTIVITY_INFO, |s, d, c| {
        let (comp, flags, user) = (d.a_comp()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getActivityInfo")?;
        let cn = comp_from_wire(&comp);
        Ok(typed_opt(s.with_pm(|pm| pm.get_activity_info(c, &cn, flags, u)), activity_info))
    });
    on!(t::GET_RECEIVER_INFO, |s, d, c| {
        let (comp, flags, user) = (d.a_comp()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getReceiverInfo")?;
        let cn = comp_from_wire(&comp);
        Ok(typed_opt(s.with_pm(|pm| pm.get_receiver_info(c, &cn, flags, u)), activity_info))
    });
    on!(t::GET_SERVICE_INFO, |s, d, c| {
        let (comp, flags, user) = (d.a_comp()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getServiceInfo")?;
        let cn = comp_from_wire(&comp);
        Ok(typed_opt(s.with_pm(|pm| pm.get_service_info(c, &cn, flags, u)), service_info))
    });
    on!(t::GET_PROVIDER_INFO, |s, d, c| {
        let (comp, flags, user) = (d.a_comp()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getProviderInfo")?;
        let cn = comp_from_wire(&comp);
        Ok(typed_opt(s.with_pm(|pm| pm.get_provider_info(c, &cn, flags, u)), provider_info))
    });
    on!(t::GET_PACKAGES_FOR_UID, |s, d, c| {
        let uid = d.a_i32()?;
        Ok(Strings(s.with_pm(|pm| pm.get_packages_for_uid(c, uid))))
    });
    on!(t::GET_NAME_FOR_UID, |s, d, c| {
        let uid = d.a_i32()?;
        Ok(s.with_pm(|pm| pm.get_name_for_uid(c, uid)))
    });
    on!(t::GET_NAMES_FOR_UIDS, |s, d, c| {
        let uids = d.a_ints()?;
        Ok(NullableStrings(s.with_pm(|pm| pm.get_names_for_uids(c, &uids))))
    });

    // ---- intent resolution ---------------------------------------------------------------------------------------
    on!(t::RESOLVE_INTENT, |s, d, c| {
        let intent = d.a_intent()?;
        let (rt, flags, user) = (d.a_nstr()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "resolveIntent")?;
        let (it, rt) = (intent_from_wire(&intent), resolved_type_arg(&intent, rt.as_deref().unwrap_or("")));
        Ok(typed_opt(s.with_pm(|pm| pm.resolve_intent(c, &it, rt.as_deref(), flags, u)), resolve_info))
    });
    on!(t::FIND_PERSISTENT_PREFERRED_ACTIVITY, |s, d, c| {
        let intent = d.a_intent()?;
        let user = d.a_i32()?;
        let u = s.user(c, user, "findPersistentPreferredActivity")?;
        let it = intent_from_wire(&intent);
        let r = s.with_pm(|pm| pm.find_persistent_preferred_activity(c, &it, u)).map_err(pm_err)?;
        Ok(typed_opt(r, resolve_info))
    });
    macro_rules! query {
        ($code:expr, $name:expr, $method:ident) => {
            on!($code, |s, d, c| {
                let intent = d.a_intent()?;
                let (rt, flags, user) = (d.a_nstr()?, d.a_i64()?, d.a_i32()?);
                let u = s.user(c, user, $name)?;
                let (it, rt) = (intent_from_wire(&intent), resolved_type_arg(&intent, rt.as_deref().unwrap_or("")));
                let list = s.with_pm(|pm| pm.$method(c, &it, rt.as_deref(), flags, u));
                Ok(Slice::<ResolveInfo> { class: classes::RESOLVE_INFO, items: list.iter().map(resolve_info).collect() })
            });
        };
    }
    query!(t::QUERY_INTENT_ACTIVITIES, "queryIntentActivities", query_intent_activities);
    query!(t::QUERY_INTENT_RECEIVERS, "queryIntentReceivers", query_intent_receivers);
    query!(t::QUERY_INTENT_SERVICES, "queryIntentServices", query_intent_services);
    query!(t::QUERY_INTENT_CONTENT_PROVIDERS, "queryIntentContentProviders", query_intent_content_providers);
    on!(t::QUERY_INTENT_ACTIVITY_OPTIONS, |s, d, c| {
        let _caller_component = d.a_nparcelable::<ComponentName>()?;
        let specifics: Vec<Intent> = match d.read_i32().map_err(|e| Status::Transport(e))? {
            n if n < 0 => vec![],
            n => {
                let mut v = vec![];
                for _ in 0..n {
                    v.push(d.a_nparcelable::<Intent>()?.unwrap_or_default());
                }
                v
            }
        };
        let _specific_types = d.read_string_array().map_err(Status::Transport)?;
        let intent = d.a_intent()?;
        let (rt, flags, user) = (d.a_nstr()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "queryIntentActivityOptions")?;
        let (it, rt) = (intent_from_wire(&intent), resolved_type_arg(&intent, rt.as_deref().unwrap_or("")));
        let sp: Vec<rbpm::intent::Intent> = specifics.iter().map(intent_from_wire).collect();
        let list = s.with_pm(|pm| pm.query_intent_activity_options(c, &sp, &it, rt.as_deref(), flags, u));
        Ok(Slice::<ResolveInfo> { class: classes::RESOLVE_INFO, items: list.iter().map(resolve_info).collect() })
    });
    on!(t::RESOLVE_SERVICE, |s, d, c| {
        let intent = d.a_intent()?;
        let (rt, flags, user) = (d.a_nstr()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "resolveService")?;
        let (it, rt) = (intent_from_wire(&intent), resolved_type_arg(&intent, rt.as_deref().unwrap_or("")));
        Ok(typed_opt(s.with_pm(|pm| pm.resolve_service(c, &it, rt.as_deref(), flags, u)), resolve_info))
    });
    on!(t::GET_LAST_CHOSEN_ACTIVITY, |_s, _d, _c| { Ok(Typed::<ResolveInfo>(None)) });
    on!(t::GET_HOME_ACTIVITIES, |s, _d, c| {
        let mut cands = vec![];
        let home = s.with_pm(|pm| pm.get_home_activities(c, &mut cands, c.user_id()));
        Ok((Typed(home.as_ref().map(comp_to_wire)), TypedList::<ResolveInfo>(cands.iter().map(resolve_info).collect())))
    });

    // ---- lists of infos ------------------------------------------------------------------------------------------------
    on!(t::GET_INSTALLED_PACKAGES, |s, d, c| {
        let (flags, user) = (d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getInstalledPackages")?;
        let list = s.with_pm(|pm| pm.get_installed_packages(c, flags, u));
        Ok(Slice::<rbabi_pm::PackageInfo> { class: classes::PACKAGE_INFO, items: list.iter().map(package_info).collect() })
    });
    on!(t::GET_PACKAGES_HOLDING_PERMISSIONS, |s, d, c| {
        let (perms, flags, user) = (d.a_strs()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getPackagesHoldingPermissions")?;
        let list = s.with_pm(|pm| pm.get_packages_holding_permissions(c, &perms, flags, u));
        Ok(Slice::<rbabi_pm::PackageInfo> { class: classes::PACKAGE_INFO, items: list.iter().map(package_info).collect() })
    });
    on!(t::GET_INSTALLED_APPLICATIONS, |s, d, c| {
        let (flags, user) = (d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getInstalledApplications")?;
        let list = s.with_pm(|pm| pm.get_installed_applications(c, flags, u));
        Ok(Slice::<rbabi_app::ApplicationInfo> { class: classes::APPLICATION_INFO, items: list.iter().map(app_info).collect() })
    });
    on!(t::GET_PERSISTENT_APPLICATIONS, |s, d, c| {
        let flags = d.a_i32()? as i64;
        let list = s.with_pm(|pm| pm.get_persistent_applications(c, flags));
        Ok(Slice::<rbabi_app::ApplicationInfo> { class: classes::APPLICATION_INFO, items: list.iter().map(app_info).collect() })
    });
    on!(t::RESOLVE_CONTENT_PROVIDER, |s, d, c| {
        let (name, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "resolveContentProvider")?;
        Ok(typed_opt(s.with_pm(|pm| pm.resolve_content_provider(c, &name, flags, u)), provider_info))
    });
    on!(t::RESOLVE_CONTENT_PROVIDER_FOR_UID, |s, d, c| {
        let (name, flags, user, uid) = (d.a_str()?, d.a_i64()?, d.a_i32()?, d.a_i32()?);
        let u = s.user(c, user, "resolveContentProviderForUid")?;
        let r = s.with_pm(|pm| pm.resolve_content_provider_for_uid(c, &name, flags, u, uid)).map_err(pm_err)?;
        Ok(typed_opt(r, provider_info))
    });
    on!(t::QUERY_CONTENT_PROVIDERS, |s, d, c| {
        let (process, uid, flags, key) = (d.a_nstr()?, d.a_i32()?, d.a_i64()?, d.a_nstr()?);
        let list = s.with_pm(|pm| pm.query_content_providers(c, process.as_deref(), uid, flags, key.as_deref()));
        Ok(Slice::<ProviderInfo> { class: classes::PROVIDER_INFO, items: list.iter().map(provider_info).collect() })
    });
    on!(t::GET_INSTRUMENTATION_INFO_AS_USER, |s, d, c| {
        let (comp, flags, user) = (d.a_comp()?, d.a_i32()?, d.a_i32()?);
        let u = s.user(c, user, "getInstrumentationInfoAsUser")?;
        let cn = comp_from_wire(&comp);
        Ok(typed_opt(s.with_pm(|pm| pm.get_instrumentation_info(c, &cn, flags as i64, u)), instrumentation_info))
    });
    on!(t::QUERY_INSTRUMENTATION_AS_USER, |s, d, c| {
        let (target, flags, user) = (d.a_nstr()?, d.a_i32()?, d.a_i32()?);
        let u = s.user(c, user, "queryInstrumentationAsUser")?;
        let list = s.with_pm(|pm| pm.query_instrumentation(c, target.as_deref(), flags as i64, u));
        Ok(Slice::<rbabi_app::InstrumentationInfo> { class: classes::INSTRUMENTATION_INFO, items: list.iter().map(instrumentation_info).collect() })
    });
    on!(t::GET_SYSTEM_AVAILABLE_FEATURES, |s, _d, _c| {
        let list = s.with_pm(|pm| pm.get_system_available_features());
        Ok(Slice::<FeatureInfo> { class: classes::FEATURE_INFO, items: list.iter().map(feature_info_wire).collect() })
    });
    on!(t::GET_INTENT_FILTER_VERIFICATIONS, |_s, _d, _c| { Ok(Slice::<IntentFilter> { class: "", items: vec![] }) });
    on!(t::GET_ALL_INTENT_FILTERS, |s, d, c| {
        let pkg = d.a_str()?;
        let list = s.with_pm(|pm| pm.get_all_intent_filters(c, &pkg));
        Ok(Slice::<IntentFilter> { class: classes::INTENT_FILTER, items: list.iter().map(filter_to_wire).collect() })
    });
    // requestPackageChecksums(String, boolean includeSplits, int optional, int required, in List trustedInstallers, IOnChecksumsReadyListener, int userId):
    // the whole-file digests and the fs-verity root of the package's APKs, handed to the listener from a worker thread (`checksums.rs`)
    on!(t::REQUEST_PACKAGE_CHECKSUMS, |s, d, c| {
        let (pkg, include_splits, _optional, required) = (d.a_str()?, d.a_bool()?, d.a_i32()?, d.a_i32()?);
        // `List trustedInstallers`: -1 for null, else `writeList`: a count and a typed value (`VAL_BYTEARRAY` = 13: an encoded certificate) each
        let n = d.read_i32().map_err(Status::Transport)?;
        for _ in 0..n.max(0) {
            if d.read_i32().map_err(Status::Transport)? != 13 {
                return Err(Status::illegal_argument("trustedInstallers must hold encoded certificates"));
            }
            d.read_byte_array().map_err(Status::Transport)?;
        }
        let listener = d.a_binder()?;
        let user = d.a_i32()?;
        let u = s.user(c, user, "requestPackageChecksums")?;
        let Some(listener) = listener else { return Err(Status::null_pointer("onChecksumsReadyListener")) };
        // the real service throws `ParcelableException(NameNotFoundException)`; its wire form (EX_PARCELABLE) is not modelled, so an unknown package is an IllegalArgument
        let Some(app) = s.with_pm(|pm| pm.get_application_info(c, &pkg, 0, u)) else {
            return Err(Status::illegal_argument(format!("Unknown package: {pkg}")));
        };
        let mut files = vec![(None, app.source_dir.clone())];
        if include_splits {
            for (i, dir) in app.split_source_dirs.iter().enumerate() {
                files.push((app.split_names.get(i).cloned(), dir.clone()));
            }
        }
        std::thread::spawn(move || {
            let list = crate::checksums::checksums_of(&files, required);
            crate::checksums::send_checksums(&listener, &list);
        });
        Ok(())
    });
    // getAppMetadataFd(String packageName, int userId): `@EnforcePermission(GET_APP_METADATA)`; the file exists only when the installer provided app
    // metadata with the install (`ps.getAppMetadataFilePath()`), which no installer of this image does: null, like `getAppMetadataSource` = APP_METADATA_SOURCE_UNKNOWN.
    // The permission controller called it for every package and died on UnsupportedOperationException (801 crashes in one desktop session).
    on!(t::GET_APP_METADATA_FD, |s, d, c| {
        let (pkg, user) = (d.a_str()?, d.a_i32()?);
        if !(matches!(c.uid, 0 | 1000) || s.perms.check_uid_permission(c.uid, "android.permission.GET_APP_METADATA")) {
            return Err(Status::security("Access denied, requires: android.permission.GET_APP_METADATA"));
        }
        let u = s.user(c, user, "getAppMetadataFd")?;
        if s.with_pm(|pm| pm.get_application_info(c, &pkg, rbpm::consts::MATCH_UNINSTALLED_PACKAGES, u)).is_none() {
            // the real service throws `ParcelableException(NameNotFoundException)` (EX_PARCELABLE, not modelled here)
            return Err(Status::illegal_argument(format!("Unknown package: {pkg}")));
        }
        Ok(NullFd)
    });
    // queryProperty(String propertyName, int componentType): `ParceledListSlice<PackageManager.Property>` of the `<property>` elements with that name in the
    // manifests the caller can see. rbpm does not parse `<property>`, so the list is empty (documented limit; `getPropertyAsUser` stays unsupported).
    on!(t::QUERY_PROPERTY, |_s, d, _c| {
        let (_name, _component_type) = (d.a_str()?, d.a_i32()?);
        Ok(EmptySlice)
    });
    on!(t::GET_INSTANT_APPS, |_s, _d, _c| { Ok(Slice::<InstantAppInfo> { class: classes::INSTANT_APP_INFO, items: vec![] }) });
    on!(t::GET_SHARED_LIBRARIES, |s, d, c| {
        let (pkg, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getSharedLibraries")?;
        Ok(shared_libs(&s, s.with_pm(|pm| pm.get_shared_libraries(c, &pkg, flags, u))))
    });
    on!(t::GET_DECLARED_SHARED_LIBRARIES, |s, d, c| {
        let (pkg, flags, user) = (d.a_str()?, d.a_i64()?, d.a_i32()?);
        let u = s.user(c, user, "getDeclaredSharedLibraries")?;
        let l = s.with_pm(|pm| pm.get_declared_shared_libraries(c, &pkg, flags, u)).map_err(pm_err)?;
        Ok(shared_libs(&s, l))
    });
    on!(t::GET_CHANGED_PACKAGES, |s, d, c| {
        let (seq, user) = (d.a_i32()?, d.a_i32()?);
        let u = s.user(c, user, "getChangedPackages")?;
        Ok(Typed(s.with_pm(|pm| pm.get_changed_packages(c, seq, u)).map(|cp| ChangedPackages { sequence_number: cp.sequence_number, package_names: Some(cp.package_names) })))
    });
    on!(t::GET_INSTALLED_MODULES, |_s, _d, _c| { Ok(TypedList::<ModuleInfo>(vec![])) });
    on!(t::GET_MODULE_INFO, |_s, _d, _c| { Ok(Typed::<ModuleInfo>(None)) });

    // ---- strings that may be null ------------------------------------------------------------------------------------------
    on!(t::GET_INSTALLER_PACKAGE_NAME, |s, d, c| {
        let pkg = d.a_str()?;
        s.with_pm(|pm| pm.get_installer_package_name(c, &pkg)).map_err(pm_err)
    });
    on!(t::GET_INSTALL_SOURCE_INFO, |s, d, c| {
        let (pkg, user) = (d.a_str()?, d.a_i32()?);
        let u = s.user(c, user, "getInstallSourceInfo")?;
        Ok(Typed::<InstallSourceInfo>(s.with_pm(|pm| pm.get_install_source_info(c, &pkg, u)).as_ref().map(install_source_info)))
    });
    on!(t::GET_SUSPENDING_PACKAGE, |s, d, c| {
        let (pkg, user) = (d.a_str()?, d.a_i32()?);
        let u = s.user(c, user, "getSuspendingPackage")?;
        Ok(s.with_pm(|pm| pm.get_suspending_package(c, &pkg, u)))
    });
    on!(t::GET_SUSPENDED_PACKAGE_APP_EXTRAS, |_s, _d, _c| { Ok(Typed::<Bundle>(None)) });
    on!(t::GET_SPLASH_SCREEN_THEME, |s, d, c| {
        let (pkg, user) = (d.a_str()?, d.a_i32()?);
        let u = s.user(c, user, "getSplashScreenTheme")?;
        Ok(s.with_pm(|pm| pm.get_splash_screen_theme(c, &pkg, u)))
    });
    on!(t::GET_HARMFUL_APP_WARNING, |s, d, c| {
        let (pkg, user) = (d.a_str()?, d.a_i32()?);
        let u = s.user(c, user, "getHarmfulAppWarning")?;
        s.with_pm(|pm| pm.get_harmful_app_warning(c, &pkg, u)).map_err(pm_err)
    });
    for (code, key) in [
        (t::GET_PERMISSION_CONTROLLER_PACKAGE_NAME, "permission_controller"),
        (t::GET_SDK_SANDBOX_PACKAGE_NAME, "sdk_sandbox"),
        (t::GET_SERVICES_SYSTEM_SHARED_LIBRARY_PACKAGE_NAME, "services_shared_library"),
        (t::GET_SHARED_SYSTEM_SHARED_LIBRARY_PACKAGE_NAME, "shared_system_library"),
        (t::GET_DEFAULT_TEXT_CLASSIFIER_PACKAGE_NAME, "text_classifier"),
        (t::GET_SYSTEM_TEXT_CLASSIFIER_PACKAGE_NAME, "text_classifier"),
        (t::GET_ATTENTION_SERVICE_PACKAGE_NAME, "attention"),
        (t::GET_ROTATION_RESOLVER_PACKAGE_NAME, "rotation_resolver"),
        (t::GET_WELLBEING_PACKAGE_NAME, "wellbeing"),
        (t::GET_APP_PREDICTION_SERVICE_PACKAGE_NAME, "app_prediction"),
        (t::GET_SYSTEM_CAPTIONS_SERVICE_PACKAGE_NAME, "system_captions"),
        (t::GET_SETUP_WIZARD_PACKAGE_NAME, "setup_wizard"),
        (t::GET_INCIDENT_REPORT_APPROVER_PACKAGE_NAME, "incident_report_approver"),
    ] {
        let s = sh.clone();
        ic.handle(code, move |_d: &mut Parcel| Ok(s.with_pm(|pm| pm.well_known_package(key))));
    }
    for code in [t::GET_INSTANT_APP_RESOLVER_COMPONENT, t::GET_INSTANT_APP_RESOLVER_SETTINGS_COMPONENT, t::GET_INSTANT_APP_INSTALLER_COMPONENT, t::GET_DOMAIN_VERIFICATION_AGENT] {
        ic.handle(code, |_d: &mut Parcel| Ok(Typed::<ComponentName>(None)));
    }
    // instant apps do not exist here: `getInstantAppAndroidId` of an ordinary app is null (Play Store and Contacts call it at start)
    ic.handle(t::GET_INSTANT_APP_ANDROID_ID, |_d: &mut Parcel| Ok(None::<String>));
    ic.handle(t::GET_PAGE_SIZE_COMPAT_WARNING_MESSAGE, |_d: &mut Parcel| Ok(None::<String>));

    // ---- state changes that take unmapped parcelables or observers -----------------------------------------------------------
    on!(t::SET_PACKAGES_SUSPENDED_AS_USER, |s, d, c| {
        let names = d.a_strs()?;
        let suspended = d.a_bool()?;
        let _app_extras = d.a_nparcelable::<PersistableBundle>()?;
        let _launcher_extras = d.a_nparcelable::<PersistableBundle>()?;
        let dialog = d.a_nparcelable::<SuspendDialogInfo>()?;
        let _flags = d.a_i32()?;
        let suspending = d.a_str()?;
        let _suspending_user = d.a_i32()?;
        let target = d.a_i32()?;
        let u = s.user(c, target, "setPackagesSuspendedAsUser")?;
        let msg = dialog.and_then(|x| x.dialog_message);
        let failed = s.with_pm(|pm| pm.set_packages_suspended(c, &names, suspended, msg.as_deref(), &suspending, u)).map_err(pm_err)?;
        Ok(Strings(Some(failed)))
    });
    on!(t::SET_COMPONENT_ENABLED_SETTINGS, |s, d, c| {
        let list: Vec<ComponentEnabledSetting> = match d.read_i32().map_err(Status::Transport)? {
            n if n < 0 => vec![],
            n => {
                let mut v = vec![];
                for _ in 0..n {
                    v.push(d.a_parcelable()?);
                }
                v
            }
        };
        let (user, calling) = (d.a_i32()?, d.a_str()?);
        let u = s.user(c, user, "setComponentEnabledSettings")?;
        // a package-wide entry is the component `<package>/<package>`'s application: the core wants (component, state, flags)
        let mut comps = vec![];
        for e in &list {
            match &e.component_name {
                Some(cn) => comps.push((comp_from_wire(cn), e.enabled_state, e.enabled_flags)),
                None => {
                    let pkg = e.package_name.clone().unwrap_or_default();
                    s.with_pm(|pm| pm.set_application_enabled_setting(c, &pkg, e.enabled_state, e.enabled_flags, u, Some(&calling))).map_err(pm_err)?;
                }
            }
        }
        if !comps.is_empty() {
            s.with_pm(|pm| pm.set_component_enabled_settings(c, &comps, u, Some(&calling))).map_err(pm_err)?;
        }
        Ok(())
    });

    on!(t::DELETE_PACKAGE_AS_USER, |s, d, c| {
        let (pkg, version, observer, user, flags) = (d.a_str()?, d.a_i32()?, d.a_binder()?, d.a_i32()?, d.a_i32()?);
        let u = s.resolve_user(c, user, true, true, "deletePackageAsUser")?;
        let res = s.with_pm(|pm| pm.delete_package(c, &pkg, version as i64, u, flags));
        if let Some(o) = observer {
            let _ = PackageDeleteObserverProxy::new(o).package_deleted(&pkg, res.code);
        }
        Ok(())
    });
    on!(t::DELETE_PACKAGE_VERSIONED, |s, d, c| {
        let vp: VersionedPackage = d.a_parcelable()?;
        let (observer, user, flags) = (d.a_binder()?, d.a_i32()?, d.a_i32()?);
        let u = s.resolve_user(c, user, true, true, "deletePackageVersioned")?;
        let pkg = vp.package_name.clone().unwrap_or_default();
        let res = s.with_pm(|pm| pm.delete_package(c, &pkg, vp.version_code, u, flags));
        if let Some(o) = observer {
            let _ = PackageDeleteObserver2Proxy::new(o).on_package_deleted(&pkg, res.code, res.message.as_deref().unwrap_or(""));
        }
        Ok(())
    });
    on!(t::DELETE_EXISTING_PACKAGE_AS_USER, |s, d, c| {
        let vp: VersionedPackage = d.a_parcelable()?;
        let (observer, user) = (d.a_binder()?, d.a_i32()?);
        let u = s.resolve_user(c, user, true, true, "deleteExistingPackageAsUser")?;
        let pkg = vp.package_name.clone().unwrap_or_default();
        let res = s.with_pm(|pm| pm.delete_existing_package(c, &pkg, u));
        if let Some(o) = observer {
            let _ = PackageDeleteObserver2Proxy::new(o).on_package_deleted(&pkg, res.code, res.message.as_deref().unwrap_or(""));
        }
        Ok(())
    });
    on!(t::DELETE_APPLICATION_CACHE_FILES, |s, d, c| {
        let (pkg, observer) = (d.a_str()?, d.a_binder()?);
        let u = c.user_id();
        let ok = s.with_pm(|pm| pm.delete_application_cache_files(c, &pkg, u)).map_err(pm_err)?;
        if let Some(o) = observer {
            let _ = PackageDataObserverProxy::new(o).on_remove_completed(&pkg, ok);
        }
        Ok(())
    });
    on!(t::DELETE_APPLICATION_CACHE_FILES_AS_USER, |s, d, c| {
        let (pkg, user, observer) = (d.a_str()?, d.a_i32()?, d.a_binder()?);
        let u = s.resolve_user(c, user, false, true, "deleteApplicationCacheFilesAsUser")?;
        let ok = s.with_pm(|pm| pm.delete_application_cache_files(c, &pkg, u)).map_err(pm_err)?;
        if let Some(o) = observer {
            let _ = PackageDataObserverProxy::new(o).on_remove_completed(&pkg, ok);
        }
        Ok(())
    });
    on!(t::CLEAR_APPLICATION_USER_DATA, |s, d, c| {
        let (pkg, observer, user) = (d.a_str()?, d.a_binder()?, d.a_i32()?);
        let u = s.resolve_user(c, user, false, true, "clearApplicationUserData")?;
        let ok = s.with_pm(|pm| pm.clear_application_user_data(c, &pkg, u)).map_err(pm_err)?;
        if let Some(o) = observer {
            let _ = PackageDataObserverProxy::new(o).on_remove_completed(&pkg, ok);
        }
        Ok(())
    });
    on!(t::GET_PACKAGE_SIZE_INFO, |s, d, c| {
        let (pkg, user, observer) = (d.a_str()?, d.a_i32()?, d.a_binder()?);
        let u = s.resolve_user(c, user, false, true, "getPackageSizeInfo")?;
        let sizes = s.package_sizes(c, &pkg, u);
        if let Some(o) = observer {
            let proxy = rbifaces::r#gen::android::content::pm::i_package_stats_observer::PackageStatsObserverProxy::new(o);
            // the generated proxy cannot carry `PackageStats` (unmapped): written by hand
            let mut data = Parcel::new();
            data.write_interface_token("android.content.pm.IPackageStatsObserver");
            data.write_i32(1);
            sizes.0.write_to_parcel(&mut data);
            data.write_bool(sizes.1);
            let _ = proxy.binder().transact(rbbinder::FIRST_CALL_TRANSACTION, &data, rbbinder::FLAG_ONEWAY);
        }
        Ok(())
    });

    // ---- permission manager (rbperm) ----------------------------------------------------------------------------------------------
    on!(t::GET_PERMISSION_GROUP_INFO, |s, d, _c| {
        let (name, flags) = (d.a_str()?, d.a_i32()?);
        Ok(Typed::<PermissionGroupInfo>(s.perms.permission_group_info(&name, flags)))
    });
    for code in [t::ADD_PERMISSION, t::ADD_PERMISSION_ASYNC] {
        let s = sh.clone();
        ic.handle(code, move |d: &mut Parcel| {
            let info: PermissionInfo = d.a_parcelable()?;
            s.perms.add_permission(&info)
        });
    }
}

fn shared_libs(s: &Shared, l: Vec<rbpm::info::SharedLibraryInfo>) -> Slice<rbabi_app::SharedLibraryInfo> {
    let versions = |name: &str| s.package_version(name);
    Slice { class: classes::SHARED_LIBRARY_INFO, items: l.iter().map(|x| shared_library_info(x, &versions)).collect() }
}

