//! Flag semantics and info generation: `PackageUserStateUtils.isMatch/isAvailable/isEnabled`,
//! `PackageInfoUtils.generate*`, `ComputerEngine.updateFlags*`.

use crate::consts::*;
use crate::info::*;
use crate::model::*;
use crate::pm::{Caller, PackageManager};
use crate::settings::{PackageSetting, PackageUserState};

/// `PackageUserStateUtils.isAvailable`.
pub fn is_available(state: &PackageUserState, flags: i64) -> bool {
    let match_any_user = flags & MATCH_ANY_USER != 0;
    let match_uninstalled = flags & MATCH_UNINSTALLED_PACKAGES != 0;
    let match_archived = flags & MATCH_ARCHIVED_PACKAGES != 0;
    let match_data_exists = match_uninstalled || match_archived;
    if match_any_user {
        return true;
    }
    if state.installed {
        if !state.hidden {
            return true;
        }
        return match_data_exists;
    }
    match_data_exists && state.data_exists
}

/// `PackageUserStateUtils.isEnabled`.
pub fn is_enabled(state: &PackageUserState, is_package_enabled: bool, is_component_enabled: bool, component_name: &str, flags: i64) -> bool {
    if flags & MATCH_DISABLED_COMPONENTS != 0 {
        return true;
    }
    if flags & MATCH_QUARANTINED_COMPONENTS == 0 && state.quarantined {
        return false;
    }
    match state.enabled_state {
        COMPONENT_ENABLED_STATE_DISABLED | COMPONENT_ENABLED_STATE_DISABLED_USER => return false,
        COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => {
            if flags & MATCH_DISABLED_UNTIL_USED_COMPONENTS == 0 {
                return false;
            }
            if !is_package_enabled {
                return false;
            }
        }
        COMPONENT_ENABLED_STATE_ENABLED => {}
        _ => {
            if !is_package_enabled {
                return false;
            }
        }
    }
    if state.is_component_enabled(component_name) {
        return true;
    }
    if state.is_component_disabled(component_name) {
        return false;
    }
    is_component_enabled
}

/// `PackageUserStateUtils.isMatch(state, isSystem, isPackageEnabled, ...)`.
pub fn is_match(state: &PackageUserState, is_system: bool, is_package_enabled: bool, is_component_enabled: bool, direct_boot_aware: bool, name: &str, flags: i64) -> bool {
    let match_uninstalled = flags & MATCH_KNOWN_PACKAGES != 0;
    if !is_available(state, flags) && !(is_system && match_uninstalled) {
        return false;
    }
    if !is_enabled(state, is_package_enabled, is_component_enabled, name, flags) {
        return false;
    }
    if flags & MATCH_SYSTEM_ONLY != 0 && !is_system {
        return false;
    }
    let matches_unaware = flags & MATCH_DIRECT_BOOT_UNAWARE != 0 && !direct_boot_aware;
    let matches_aware = flags & MATCH_DIRECT_BOOT_AWARE != 0 && direct_boot_aware;
    matches_unaware || matches_aware
}

/// `PackageInfoUtils.checkUseInstalledOrHidden`.
pub fn check_use_installed_or_hidden(ps: &PackageSetting, state: &PackageUserState, flags: i64) -> bool {
    if flags & MATCH_HIDDEN_UNTIL_INSTALLED_COMPONENTS == 0 && !state.installed && ps.is_hidden_until_installed() {
        return false;
    }
    is_available(state, flags) || (ps.is_system() && flags & (MATCH_KNOWN_PACKAGES | MATCH_ARCHIVED_PACKAGES | MATCH_HIDDEN_UNTIL_INSTALLED_COMPONENTS) != 0)
}

/// `ComputerEngine.updateFlags`: with no explicit direct-boot opinion match both aware and unaware
/// components (the single Rubisco user is always unlocked after boot).
pub fn update_flags(flags: i64) -> i64 {
    if flags & (MATCH_DIRECT_BOOT_UNAWARE | MATCH_DIRECT_BOOT_AWARE) != 0 {
        flags
    } else {
        flags | MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE
    }
}

const APP_DETAILS_ACTIVITY: &str = "com.android.internal.app.AppDetailsActivity";

fn isa_for_abi(abi: &str) -> &'static str {
    match abi {
        "arm64-v8a" => "arm64",
        "armeabi-v7a" | "armeabi" => "arm",
        "x86_64" => "x86_64",
        "x86" => "x86",
        "riscv64" => "riscv64",
        _ => "arm64",
    }
}

pub fn instruction_set_for_abi(abi: &str) -> &'static str {
    isa_for_abi(abi)
}

fn flag(b: bool, f: u32) -> u32 {
    if b { f } else { 0 }
}

impl PackageManager {
    /// Is a dynamic (`<uses-library>`) library available: built into the image or declared by an installed package.
    pub(crate) fn dynamic_library_available(&self, name: &str) -> bool {
        self.cfg.builtin_libraries.iter().any(|(n, _)| n == name)
            || self.s.packages.values().any(|ps| ps.pkg.as_ref().is_some_and(|op| op.declared_libraries.iter().any(|d| d.kind == LIB_DYNAMIC && d.name == name)))
    }

    /// The `<uses-library>` lists of a package after `PackageBackwardCompatibility`: (required, optional).
    pub(crate) fn effective_uses_libraries(&self, pkg: &ParsedPackage, is_system: bool) -> (Vec<String>, Vec<String>) {
        let avail = |n: &str| self.dynamic_library_available(n);
        crate::libcompat::Updaters { device_sdk: self.cfg.sdk_int, available: &avail, bcp: &self.cfg.builtin_library_bcp }.apply(&pkg.uses_libraries, &pkg.uses_optional_libraries, pkg.target_sdk, is_system)
    }

    /// The libraries an application loads, in the order of `SharedLibrariesImpl.collectSharedLibraryInfos` (required, static, optional;
    /// a missing optional one is skipped): built-in ones (`SystemConfig` `<library>`, path = the jar) and the ones other packages declare.
    /// `ApplicationInfo.sharedLibraryInfos` is this list, `sharedLibraryFiles` its paths.
    pub(crate) fn resolved_libraries(&self, pkg: &ParsedPackage, is_system: bool) -> Vec<SharedLibraryInfo> {
        let (req, opt) = self.effective_uses_libraries(pkg, is_system);
        let mut out: Vec<SharedLibraryInfo> = vec![];
        let mut push = |out: &mut Vec<SharedLibraryInfo>, l: SharedLibraryInfo| {
            if !out.iter().any(|o| o.name == l.name && o.version == l.version) {
                out.push(l);
            }
        };
        let dynamic = |lib: &str| -> Option<SharedLibraryInfo> {
            if let Some((_, path)) = self.cfg.builtin_libraries.iter().find(|(n, _)| n == lib) {
                return Some(SharedLibraryInfo { name: lib.to_string(), version: -1, type_: SHARED_LIB_BUILTIN, package_name: None, path: Some(path.clone()), dependent_packages: vec![] });
            }
            self.s.packages.values().find_map(|other| {
                let op = other.pkg.as_ref()?;
                op.declared_libraries.iter().find(|d| d.kind == LIB_DYNAMIC && d.name == lib)?;
                Some(SharedLibraryInfo { name: lib.to_string(), version: -1, type_: SHARED_LIB_DYNAMIC, package_name: Some(other.name.clone()), path: op.base_apk().map(|b| b.path.clone()), dependent_packages: vec![] })
            })
        };
        for lib in &req {
            if let Some(l) = dynamic(lib) {
                push(&mut out, l);
            }
        }
        for sl in &pkg.uses_static_libraries {
            if let Some((ps, p)) = self.find_static_library(&sl.name, sl.version) {
                push(&mut out, SharedLibraryInfo { name: sl.name.clone(), version: sl.version, type_: SHARED_LIB_STATIC, package_name: Some(ps.name.clone()), path: p.base_apk().map(|b| b.path.clone()), dependent_packages: vec![] });
            }
        }
        for lib in &opt {
            if let Some(l) = dynamic(lib) {
                push(&mut out, l);
            }
        }
        out
    }

    /// Libraries (jar / apk paths) an application loads (`usesLibraryFiles`).
    pub(crate) fn uses_library_files(&self, pkg: &ParsedPackage, is_system: bool) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for l in self.resolved_libraries(pkg, is_system) {
            if let Some(p) = l.path {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// `StaticSharedLibrary` lookup: the package declaring `<static-library name version>`.
    pub(crate) fn find_static_library(&self, name: &str, version: i64) -> Option<(&PackageSetting, std::sync::Arc<ParsedPackage>)> {
        self.s.packages.values().find_map(|ps| {
            let p = ps.pkg.as_ref()?;
            if p.declared_libraries.iter().any(|d| d.kind == LIB_STATIC && d.name == name && d.version == version) { Some((ps, p.clone())) } else { None }
        })
    }

    pub(crate) fn is_platform_signed(&self, ps: &PackageSetting) -> bool {
        self.s.packages.get("android").is_some_and(|a| !a.signing.is_unknown() && ps.signing.signatures_match_exactly(&a.signing))
    }

    /// `PackageInfoUtils.generateApplicationInfo`.
    pub(crate) fn generate_application_info(&self, ps: &PackageSetting, pkg: &ParsedPackage, flags: i64, user_id: i32) -> Option<ApplicationInfo> {
        let state = ps.user_state(user_id);
        if !check_use_installed_or_hidden(ps, &state, flags) || (flags & MATCH_SYSTEM_ONLY != 0 && !ps.is_system()) {
            return None;
        }
        let a = &pkg.application;
        let base = pkg.base_apk();
        let mut ai = ApplicationInfo {
            package_name: ps.real_name.clone().unwrap_or_else(|| pkg.package_name.clone()),
            name: a.class_name.clone(),
            process_name: a.process_name.clone(),
            uid: make_uid(user_id, ps.app_id),
            source_dir: base.map(|b| b.path.clone()).unwrap_or_default(),
            public_source_dir: base.map(|b| b.path.clone()).unwrap_or_default(),
            split_names: pkg.split_names(),
            split_source_dirs: pkg.splits().map(|s| s.path.clone()).collect(),
            primary_cpu_abi: ps.primary_cpu_abi.clone(),
            secondary_cpu_abi: ps.secondary_cpu_abi.clone(),
            target_sdk_version: pkg.target_sdk,
            min_sdk_version: pkg.min_sdk,
            version_code: pkg.version_code,
            enabled: a.enabled,
            enabled_setting: state.enabled_state,
            theme: a.theme,
            label_res: a.label_res,
            non_localized_label: a.non_localized_label.clone(),
            icon: a.icon,
            logo: a.logo,
            banner: a.banner,
            description_res: a.description_res,
            permission: a.permission.clone(),
            task_affinity: a.task_affinity.clone().or_else(|| Some(pkg.package_name.clone())),
            backup_agent_name: a.backup_agent.clone(),
            manage_space_activity_name: a.manage_space_activity.clone(),
            category: if a.category != -1 { a.category } else { ps.category_override },
            volume_uuid: ps.volume_uuid.clone(),
            se_info: ps.se_info.clone(),
            se_info_user: ":complete".to_string(),
            hidden_until_installed: ps.hidden_until_installed,
            install_location: pkg.install_location,
            round_icon: a.round_icon,
            ui_options: a.ui_options,
            class_loader_name: a.class_loader_name.clone(),
            split_class_loader_names: pkg.splits().map(|s| s.class_loader_name.clone()).collect(),
            split_dependencies: pkg.split_dependencies(),
            full_backup_content_res: a.full_backup_content_res,
            data_extraction_rules_res: a.data_extraction_rules_res,
            network_security_config_res: a.network_security_config_res,
            locale_config_res: a.locale_config_res,
            cross_profile: a.cross_profile,
            target_sandbox_version: pkg.target_sandbox_version,
            compile_sdk_version: pkg.compile_sdk_version,
            compile_sdk_version_codename: pkg.compile_sdk_version_codename.clone(),
            app_component_factory: a.app_component_factory.clone(),
            zygote_preload_name: a.zygote_preload_name.clone(),
            gwp_asan_mode: a.gwp_asan_mode,
            memtag_mode: a.memtag_mode,
            native_heap_zero_initialized: a.native_heap_zero_initialized,
            request_raw_external_storage_access: a.request_raw_external_storage_access,
            requires_smallest_width_dp: a.requires_smallest_width_dp,
            compatible_width_limit_dp: a.compatible_width_limit_dp,
            largest_width_limit_dp: a.largest_width_limit_dp,
            ..Default::default()
        };
        // native library dir: <code>/lib/<isa> for the primary ABI
        // (`PackageAbiHelper.deriveNativeLibraryPaths`: also for a package without native code, the directory is named after the preferred ABI of the
        // device: `LoadedApk.makePaths` of an instrumentation reads `nativeLibraryDir.equals` unguarded; oracle workflow 4, App/Display/Notification CTS modules)
        let abi = ps.primary_cpu_abi.clone().or_else(|| self.cfg.cpu_abis.first().cloned());
        if let Some(abi) = &abi {
            ai.native_library_dir = Some(format!("{}/lib/{}", ps.code_path, isa_for_abi(abi)));
        }
        // flags
        let mut flags_ = FLAG_SUPPORTS_SMALL_SCREENS | FLAG_SUPPORTS_NORMAL_SCREENS | FLAG_SUPPORTS_LARGE_SCREENS | FLAG_SUPPORTS_XLARGE_SCREENS | FLAG_RESIZEABLE_FOR_SCREENS | FLAG_SUPPORTS_SCREEN_DENSITIES;
        flags_ |= flag(a.debuggable, FLAG_DEBUGGABLE)
            | flag(a.has_code, FLAG_HAS_CODE)
            | flag(a.persistent, FLAG_PERSISTENT)
            | flag(a.allow_task_reparenting, FLAG_ALLOW_TASK_REPARENTING)
            | flag(a.allow_clear_user_data, FLAG_ALLOW_CLEAR_USER_DATA)
            | flag(a.test_only, FLAG_TEST_ONLY)
            | flag(a.allow_backup, FLAG_ALLOW_BACKUP)
            | flag(a.large_heap, FLAG_LARGE_HEAP)
            | flag(a.supports_rtl, FLAG_SUPPORTS_RTL)
            | flag(a.extract_native_libs, FLAG_EXTRACT_NATIVE_LIBS)
            | flag(a.is_game, FLAG_IS_GAME)
            | flag(a.hardware_accelerated && !software_ui_forced(), FLAG_HARDWARE_ACCELERATED)
            | flag(a.multi_arch, FLAG_MULTIARCH)
            | flag(a.uses_cleartext_traffic, FLAG_USES_CLEARTEXT_TRAFFIC)
            | flag(ps.is_system(), FLAG_SYSTEM)
            | flag(ps.updated_system_app, FLAG_UPDATED_SYSTEM_APP)
            | flag(state.stopped, FLAG_STOPPED)
            | flag(state.installed, FLAG_INSTALLED)
            | flag(state.is_suspended(), FLAG_SUSPENDED);
        ai.flags = flags_;
        let sys_private = PRIVATE_FLAG_PRIVILEGED | PRIVATE_FLAG_VENDOR | PRIVATE_FLAG_PRODUCT | PRIVATE_FLAG_OEM | PRIVATE_FLAG_ODM | PRIVATE_FLAG_SYSTEM_EXT;
        ai.private_flags = (ps.private_flags & sys_private)
            | flag(a.direct_boot_aware, PRIVATE_FLAG_DIRECT_BOOT_AWARE)
            | flag(a.default_to_device_protected_storage, PRIVATE_FLAG_DEFAULT_TO_DEVICE_PROTECTED_STORAGE)
            | flag(pkg.is_static_shared_library(), PRIVATE_FLAG_STATIC_SHARED_LIBRARY)
            | flag(a.isolated_split_loading, PRIVATE_FLAG_ISOLATED_SPLIT_LOADING)
            | flag(pkg.overlay_target.is_some(), PRIVATE_FLAG_IS_RESOURCE_OVERLAY)
            | flag(pkg.required_for_all_users && false, PRIVATE_FLAG_REQUIRED_FOR_SYSTEM_USER)
            | flag(self.is_platform_signed(ps), PRIVATE_FLAG_SIGNED_WITH_PLATFORM_KEY)
            | flag(state.instant_app, PRIVATE_FLAG_INSTANT)
            | flag(state.virtual_preload, PRIVATE_FLAG_VIRTUAL_PRELOAD)
            | flag(state.hidden, PRIVATE_FLAG_HIDDEN);
        ai.private_flags_ext = flag(state.not_launched, PRIVATE_FLAG_EXT_NOT_LAUNCHED) | flag(ps.cpu_abi_override.is_some(), PRIVATE_FLAG_EXT_CPU_OVERRIDE);
        // enabled
        match state.enabled_state {
            COMPONENT_ENABLED_STATE_ENABLED => ai.enabled = true,
            COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => ai.enabled = flags & GET_DISABLED_UNTIL_USED_COMPONENTS != 0,
            COMPONENT_ENABLED_STATE_DISABLED | COMPONENT_ENABLED_STATE_DISABLED_USER => ai.enabled = false,
            _ => {}
        }
        // data directories (null when uninstalled without data)
        if pkg.package_name == "android" {
            ai.data_dir = Some("/data/system".into());
        } else if state.installed || state.data_exists {
            let ce = format!("/data/user/{}/{}", user_id, pkg.package_name);
            let de = format!("/data/user_de/{}/{}", user_id, pkg.package_name);
            ai.data_dir = Some(if a.default_to_device_protected_storage { de.clone() } else { ce.clone() });
            ai.credential_protected_data_dir = Some(ce);
            ai.device_protected_data_dir = Some(de);
        }
        if flags & GET_META_DATA != 0 && !a.meta_data.is_empty() {
            ai.meta_data = Some(a.meta_data.clone());
        }
        if flags & GET_SHARED_LIBRARY_FILES != 0 {
            let libs = self.resolved_libraries(pkg, ps.is_system());
            let files = self.uses_library_files(pkg, ps.is_system());
            if !files.is_empty() {
                ai.shared_library_files = Some(files);
            }
            if !libs.is_empty() {
                ai.shared_library_infos = Some(libs);
            }
        }
        Some(ai)
    }

    fn component_base(&self, ps: &PackageSetting, pkg: &ParsedPackage, c: &Component, ai: ApplicationInfo, flags: i64, user_id: i32) -> ComponentInfoBase {
        let state = ps.user_state(user_id);
        let comp_name = crate::intent::ComponentName::new(&pkg.package_name, &c.name).flatten();
        let (mut label, mut icon) = (c.non_localized_label.clone(), c.icon);
        if let Some((l, i)) = state.label_icon_overrides.get(&comp_name) {
            if l.is_some() {
                label = l.clone();
            }
            if *i != 0 {
                icon = *i;
            }
        }
        ComponentInfoBase {
            name: c.name.clone(),
            package_name: pkg.package_name.clone(),
            application_info: ai,
            process_name: c.process_name.clone().unwrap_or_else(|| pkg.application.process_name.clone()),
            split_name: c.split_name.clone(),
            enabled: c.enabled,
            exported: c.exported,
            direct_boot_aware: c.direct_boot_aware,
            flags: component_flags_for_policy(c.flags, software_ui_forced()),
            label_res: c.label_res,
            non_localized_label: label,
            icon,
            logo: c.logo,
            banner: c.banner,
            description_res: c.description_res,
            permission: c.permission.clone().or_else(|| None),
            attribution_tags: c.attribution_tags.as_ref().map(|s| s.split('|').map(String::from).collect()),
            meta_data: if flags & GET_META_DATA != 0 && !c.meta_data.is_empty() { Some(c.meta_data.clone()) } else { None },
        }
    }

    pub(crate) fn generate_activity_info(&self, ps: &PackageSetting, pkg: &ParsedPackage, a: &Activity, flags: i64, user_id: i32, app: Option<ApplicationInfo>) -> Option<ActivityInfo> {
        let state = ps.user_state(user_id);
        if !check_use_installed_or_hidden(ps, &state, flags) {
            return None;
        }
        let app = match app {
            Some(a) => a,
            None => self.generate_application_info(ps, pkg, flags, user_id)?,
        };
        Some(ActivityInfo {
            c: self.component_base(ps, pkg, &a.c, app, flags, user_id),
            target_activity: a.target_activity.clone(),
            theme: if a.theme != 0 { a.theme } else { 0 },
            launch_mode: a.launch_mode,
            task_affinity: a.task_affinity.clone().or_else(|| pkg.application.task_affinity.clone()).or_else(|| Some(pkg.package_name.clone())),
            screen_orientation: a.screen_orientation,
            config_changes: a.config_changes,
            soft_input_mode: a.soft_input_mode,
            resize_mode: a.resize_mode,
            document_launch_mode: a.document_launch_mode,
            max_recents: a.max_recents,
            parent_activity_name: a.parent_activity_name.clone(),
            ui_options: a.ui_options,
            persistable_mode: a.persistable_mode,
            lock_task_launch_mode: a.lock_task_launch_mode,
            window_layout: a.window_layout.clone(),
            private_flags: a.private_flags,
            rotation_animation: a.rotation_animation,
            color_mode: a.color_mode,
            max_aspect_ratio: a.max_aspect_ratio,
            min_aspect_ratio: a.min_aspect_ratio,
            supports_size_changes: a.supports_size_changes,
            requested_vr_component: a.requested_vr_component.clone(),
            required_display_category: a.required_display_category.clone(),
            require_content_uri_permission_from_caller: a.require_content_uri_permission_from_caller,
        })
    }

    pub(crate) fn generate_service_info(&self, ps: &PackageSetting, pkg: &ParsedPackage, s: &Service, flags: i64, user_id: i32, app: Option<ApplicationInfo>) -> Option<ServiceInfo> {
        let state = ps.user_state(user_id);
        if !check_use_installed_or_hidden(ps, &state, flags) {
            return None;
        }
        let app = match app {
            Some(a) => a,
            None => self.generate_application_info(ps, pkg, flags, user_id)?,
        };
        Some(ServiceInfo { c: self.component_base(ps, pkg, &s.c, app, flags, user_id), foreground_service_type: s.foreground_service_type })
    }

    pub(crate) fn generate_provider_info(&self, ps: &PackageSetting, pkg: &ParsedPackage, p: &Provider, flags: i64, user_id: i32, app: Option<ApplicationInfo>) -> Option<ProviderInfo> {
        let state = ps.user_state(user_id);
        if !check_use_installed_or_hidden(ps, &state, flags) {
            return None;
        }
        let app = match app {
            Some(a) => a,
            None => self.generate_application_info(ps, pkg, flags, user_id)?,
        };
        Some(ProviderInfo {
            c: self.component_base(ps, pkg, &p.c, app, flags, user_id),
            authority: if p.authorities.is_empty() { None } else { Some(p.authorities.join(";")) },
            read_permission: p.read_permission.clone(),
            write_permission: p.write_permission.clone(),
            grant_uri_permissions: p.grant_uri_permissions,
            force_uri_permissions: p.force_uri_permissions,
            multiprocess: p.multiprocess,
            init_order: p.init_order,
            is_syncable: p.syncable,
        })
    }

    fn generate_instrumentation_info(&self, ps: &PackageSetting, pkg: &ParsedPackage, i: &Instrumentation, flags: i64, user_id: i32) -> Option<InstrumentationInfo> {
        let state = ps.user_state(user_id);
        if !check_use_installed_or_hidden(ps, &state, flags) {
            return None;
        }
        let ai = self.generate_application_info(ps, pkg, 0, user_id);
        Some(InstrumentationInfo {
            public_source_dir: ai.as_ref().map(|a| a.public_source_dir.clone()).unwrap_or_default(),
            split_names: ai.as_ref().map(|a| a.split_names.clone()).unwrap_or_default(),
            split_source_dirs: ai.as_ref().map(|a| a.split_source_dirs.clone()).unwrap_or_default(),
            device_protected_data_dir: ai.as_ref().and_then(|a| a.device_protected_data_dir.clone()),
            credential_protected_data_dir: ai.as_ref().and_then(|a| a.credential_protected_data_dir.clone()),
            primary_cpu_abi: ai.as_ref().and_then(|a| a.primary_cpu_abi.clone()),
            secondary_cpu_abi: ai.as_ref().and_then(|a| a.secondary_cpu_abi.clone()),
            native_library_dir: ai.as_ref().and_then(|a| a.native_library_dir.clone()),
            name: i.name.clone(),
            package_name: pkg.package_name.clone(),
            target_package: i.target_package.clone(),
            target_processes: i.target_processes.clone(),
            handle_profiling: i.handle_profiling,
            functional_test: i.functional_test,
            source_dir: pkg.base_apk().map(|b| b.path.clone()).unwrap_or_default(),
            data_dir: if state.installed || state.data_exists { Some(format!("/data/user/{}/{}", user_id, pkg.package_name)) } else { None },
            meta_data: None,
        })
    }

    pub(crate) fn instrumentation_infos(&self, ps: &PackageSetting, pkg: &ParsedPackage, flags: i64, user_id: i32) -> Vec<InstrumentationInfo> {
        pkg.instrumentations.iter().filter_map(|i| self.generate_instrumentation_info(ps, pkg, i, flags, user_id)).collect()
    }

    /// `ComputerEngine.generatePackageInfo` + `PackageInfoUtils.generate`. Applies visibility filtering for `caller`.
    pub(crate) fn generate_package_info(&self, caller: Caller, ps: &PackageSetting, mut flags: i64, user_id: i32) -> Option<PackageInfo> {
        if !self.user_exists(user_id) {
            return None;
        }
        if self.should_filter_application(caller, Some(ps), user_id) {
            return None;
        }
        if flags & MATCH_UNINSTALLED_PACKAGES != 0 && ps.is_system() {
            flags |= MATCH_ANY_USER;
        }
        let state = ps.user_state(user_id);
        let Some(pkg) = ps.pkg.clone() else {
            // `else if ((flags & (MATCH_UNINSTALLED_PACKAGES | MATCH_ARCHIVED_PACKAGES)) != 0 && isAvailable(...)`
            if flags & (MATCH_UNINSTALLED_PACKAGES | MATCH_ARCHIVED_PACKAGES) != 0 && is_available(&state, flags) {
                let ai = ApplicationInfo {
                    package_name: ps.name.clone(),
                    uid: make_uid(user_id, ps.app_id),
                    primary_cpu_abi: ps.primary_cpu_abi.clone(),
                    secondary_cpu_abi: ps.secondary_cpu_abi.clone(),
                    volume_uuid: ps.volume_uuid.clone(),
                    version_code: ps.version_code,
                    target_sdk_version: ps.target_sdk_version,
                    flags: ps.flags | flag(state.installed, FLAG_INSTALLED),
                    private_flags: ps.private_flags | flag(state.hidden, PRIVATE_FLAG_HIDDEN),
                    enabled: true,
                    enabled_setting: state.enabled_state,
                    ..Default::default()
                };
                return Some(PackageInfo {
                    package_name: ps.name.clone(),
                    version_code: ps.version_code,
                    shared_user_id: ps.shared_user.clone(),
                    first_install_time: state.first_install_time,
                    last_update_time: ps.last_update_time,
                    application_info: Some(ai),
                    signatures: if flags & GET_SIGNATURES != 0 { self.deprecated_signatures(&ps.signing) } else { None },
                    signing_info: if flags & GET_SIGNING_CERTIFICATES != 0 && !ps.signing.is_unknown() { Some(ps.signing.clone()) } else { None },
                    ..Default::default()
                });
            }
            return None;
        };
        let ai = self.generate_application_info(ps, &pkg, flags, user_id)?;
        let aflags = flags | MATCH_QUARANTINED_COMPONENTS;
        let pkg_enabled = pkg.application.enabled;
        let sys = ps.is_system();
        let mut info = PackageInfo {
            package_name: pkg.package_name.clone(),
            split_names: pkg.split_names(),
            version_code: pkg.version_code,
            version_name: pkg.version_name.clone(),
            base_revision_code: pkg.base_revision_code,
            split_revision_codes: pkg.splits().map(|s| s.revision_code).collect(),
            shared_user_id: if ps.has_shared_user() { pkg.shared_user_id.clone().or_else(|| ps.shared_user.clone()) } else { None },
            shared_user_label: if ps.has_shared_user() { pkg.shared_user_label } else { 0 },
            application_info: Some(ai.clone()),
            install_location: pkg.install_location,
            required_for_all_users: if ai.flags & FLAG_SYSTEM != 0 || ai.flags & FLAG_UPDATED_SYSTEM_APP != 0 { pkg.required_for_all_users } else { false },
            overlay_target: pkg.overlay_target.clone(),
            compile_sdk_version: pkg.compile_sdk_version,
            compile_sdk_version_codename: pkg.compile_sdk_version_codename.clone(),
            first_install_time: state.first_install_time,
            last_update_time: ps.last_update_time,
            ..Default::default()
        };
        if flags & GET_GIDS != 0 {
            info.gids = Some(self.host.gids_for_uid(make_uid(user_id, ps.app_id)));
        }
        if flags & GET_CONFIGURATIONS != 0 && !pkg.uses_features.is_empty() {
            info.req_features = Some(pkg.uses_features.iter().map(|f| ConfigurationFeature { name: f.name.clone(), gl_es_version: f.gl_es_version, required: f.required }).collect());
        }
        if flags & GET_CONFIGURATIONS != 0 {
            if !pkg.config_preferences.is_empty() {
                info.config_preferences = Some(pkg.config_preferences.clone());
            }
            if !pkg.feature_groups.is_empty() {
                info.feature_groups = Some(pkg.feature_groups.clone());
            }
        }
        if flags & GET_ATTRIBUTIONS_LONG != 0 && !pkg.attributions.is_empty() {
            info.attributions = Some(pkg.attributions.clone());
        }
        if flags & GET_PERMISSIONS != 0 {
            if !pkg.permissions.is_empty() {
                info.permissions = Some(pkg.permissions.iter().map(|p| PermissionInfo { name: p.name.clone(), package_name: pkg.package_name.clone(), protection_level: p.protection_level, group: p.group.clone(), flags: p.flags | (1 << 30) }).collect());
            }
            if !pkg.uses_permissions.is_empty() {
                let granted = self.host.granted_permissions(&pkg.package_name, user_id);
                // `getUsesPermissionMapping`: one entry per name, first declaration wins.
                let mut names: Vec<&UsesPermission> = vec![];
                for u in &pkg.uses_permissions {
                    if !names.iter().any(|n| n.name == u.name) {
                        names.push(u);
                    }
                }
                info.requested_permissions = Some(names.iter().map(|u| u.name.clone()).collect());
                info.requested_permissions_flags = Some(
                    names
                        .iter()
                        .map(|u| {
                            let mut f = REQUESTED_PERMISSION_REQUIRED;
                            if granted.contains(&u.name) {
                                f |= REQUESTED_PERMISSION_GRANTED;
                            }
                            if u.flags & 1 != 0 {
                                f |= REQUESTED_PERMISSION_NEVER_FOR_LOCATION;
                            }
                            f
                        })
                        .collect(),
                );
            }
        }
        // Rubisco (docs/GOOGLE.md 3): an allowlisted microG package is reported with the certificate Google's client libraries expect
        let reported = self.reported_signing(ps, &pkg);
        if let Some(v) = crate::policy::effective_version(&self.cfg.signature_spoof, &ps.name, &pkg.signing, ps.is_privileged() && ps.is_system(), |p| pkg.requests_permission(p), pkg.version_code) {
            info.version_code = v;
            if let Some(a) = info.application_info.as_mut() {
                a.version_code = v;
            }
        }
        if flags & GET_SIGNATURES != 0 {
            info.signatures = self.deprecated_signatures(reported.as_ref().unwrap_or(&pkg.signing));
        }
        if flags & GET_SIGNING_CERTIFICATES != 0 && !pkg.signing.is_unknown() {
            info.signing_info = Some(reported.unwrap_or_else(|| pkg.signing.clone()));
        }
        if flags & GET_ACTIVITIES != 0 && !pkg.activities.is_empty() {
            let v: Vec<ActivityInfo> = pkg
                .activities
                .iter()
                .filter(|a| is_match(&state, sys, pkg_enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, aflags) && a.c.name != APP_DETAILS_ACTIVITY)
                .filter_map(|a| self.generate_activity_info(ps, &pkg, a, aflags, user_id, Some(ai.clone())))
                .collect();
            info.activities = Some(v);
        }
        if flags & GET_RECEIVERS != 0 && !pkg.receivers.is_empty() {
            info.receivers = Some(pkg.receivers.iter().filter(|a| is_match(&state, sys, pkg_enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, flags)).filter_map(|a| self.generate_activity_info(ps, &pkg, a, flags, user_id, Some(ai.clone()))).collect());
        }
        if flags & GET_SERVICES != 0 && !pkg.services.is_empty() {
            info.services = Some(pkg.services.iter().filter(|a| is_match(&state, sys, pkg_enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, flags)).filter_map(|a| self.generate_service_info(ps, &pkg, a, flags, user_id, Some(ai.clone()))).collect());
        }
        if flags & GET_PROVIDERS != 0 && !pkg.providers.is_empty() {
            info.providers = Some(pkg.providers.iter().filter(|a| is_match(&state, sys, pkg_enabled, a.c.enabled, a.c.direct_boot_aware, &a.c.name, flags)).filter_map(|a| self.generate_provider_info(ps, &pkg, a, flags, user_id, Some(ai.clone()))).collect());
        }
        if flags & GET_INSTRUMENTATION != 0 && !pkg.instrumentations.is_empty() {
            info.instrumentation = Some(self.instrumentation_infos(ps, &pkg, flags, user_id));
        }
        Some(info)
    }

    /// The spoofed signing details of `ps` when a [`crate::policy::SpoofRule`] applies (restricted signature spoofing), else `None`.
    pub(crate) fn reported_signing(&self, ps: &PackageSetting, pkg: &ParsedPackage) -> Option<crate::signing::SigningDetails> {
        crate::policy::effective_signing(&self.cfg.signature_spoof, &ps.name, &pkg.signing, ps.is_privileged() && ps.is_system(), |p| pkg.requests_permission(p))
    }

    /// `getDeprecatedSignatures`: with a lineage only the oldest cert is reported.
    fn deprecated_signatures(&self, d: &crate::signing::SigningDetails) -> Option<Vec<Vec<u8>>> {
        if d.has_past_signing_certificates() {
            Some(vec![d.past[0].der.clone()])
        } else if d.has_signatures() {
            Some(d.signatures.clone())
        } else {
            None
        }
    }

    /// `filterSharedLibPackage`: static shared library packages (`<static-library>`) are only visible to
    /// their dependents (and, with `MATCH_STATIC_SHARED_AND_SDK_LIBRARIES`, to installers/system).
    pub(crate) fn filter_shared_lib_package(&self, caller: Caller, ps: &PackageSetting, user_id: i32, flags: i64) -> bool {
        let Some(pkg) = &ps.pkg else { return false };
        let lib = pkg.declared_libraries.iter().find(|l| l.kind == LIB_STATIC || l.kind == LIB_SDK);
        let Some(lib) = lib else { return false };
        if flags & MATCH_STATIC_SHARED_AND_SDK_LIBRARIES != 0 {
            if caller.is_system_or_root_or_shell() || self.is_installer_caller(caller) {
                return false;
            }
        }
        let uid = make_uid(user_id, app_id(caller.uid));
        let names = self.packages_for_uid_internal(uid);
        if names.is_empty() {
            return true;
        }
        for n in names {
            if n == ps.name {
                return false;
            }
            if let Some(p) = self.s.packages.get(&n).and_then(|u| u.pkg.clone()) {
                let deps = if lib.kind == LIB_STATIC { &p.uses_static_libraries } else { &p.uses_sdk_libraries };
                if deps.iter().any(|d| d.name == lib.name && d.version == lib.version) {
                    return false;
                }
            }
        }
        true
    }

    /// Callers holding `INSTALL_PACKAGES`.
    pub(crate) fn is_installer_caller(&self, caller: Caller) -> bool {
        caller.is_system_or_root_or_shell() || self.host.check_uid_permission(caller.uid, "android.permission.INSTALL_PACKAGES")
    }

    /// `getPackagesForUid` (unfiltered).
    pub(crate) fn packages_for_uid_internal(&self, uid: i32) -> Vec<String> {
        self.s.packages_for_app_id(app_id(uid)).into_iter().filter(|n| self.s.packages.get(n).is_some_and(|p| p.pkg.is_some() || p.users.values().any(|u| u.installed))).collect()
    }
}
