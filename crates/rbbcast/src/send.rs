//! `BroadcastController.broadcastIntentWithFeature` / `broadcastIntentLockedTraced`.

use crate::consts::{actions, extras, flags::*, options as opt, perm, ret, sdk, user::*};
use crate::engine::*;
use crate::host::*;
use crate::intent::{Intent, Value};
use crate::skip::check_component_permission;
use crate::types::*;
use std::sync::Arc;

/// `BroadcastRecord.calculateUrgent`.
pub(crate) fn calculate_urgent(intent: &Intent, options: Option<&BroadcastOptions>) -> bool {
    if intent.flags & FLAG_RECEIVER_FOREGROUND != 0 {
        return true;
    }
    if let Some(o) = options {
        if o.interactive || o.alarm {
            return true;
        }
    }
    false
}

/// `BroadcastRecord.calculateDeferUntilActive`.
pub(crate) fn calculate_defer_until_active(
    cfg: &Config,
    calling_uid: i32,
    options: Option<&BroadcastOptions>,
    has_result_to: bool,
    ordered: bool,
    urgent: bool,
) -> bool {
    // Ordered broadcasts can never be deferred until active
    if ordered {
        return false;
    }
    // Unordered resultTo broadcasts are always deferred until active
    if has_result_to {
        return true;
    }
    if let Some(o) = options {
        match o.deferral_policy {
            opt::DEFERRAL_POLICY_UNTIL_ACTIVE => return true,
            opt::DEFERRAL_POLICY_NONE => return false,
            _ => {}
        }
    }
    if urgent {
        return false;
    }
    cfg.core_defer_until_active && is_core(calling_uid)
}

fn is_system_caller_uid(uid: i32) -> bool {
    matches!(
        app_id(uid),
        ROOT_UID | SYSTEM_UID | PHONE_UID | BLUETOOTH_UID | NFC_UID | SE_UID | NETWORK_STACK_UID
    )
}

impl Broadcaster {
    /// `IActivityManager.broadcastIntentWithFeature` (and the in-process `broadcastIntentLocked`).
    /// Returns the `ActivityManager.BROADCAST_*` code; refusals are [`BcastError`]s the adapter
    /// turns into the matching Java exception.
    pub fn broadcast_intent(
        &mut self,
        env: &dyn Env,
        now: u64,
        args: BroadcastArgs,
    ) -> Result<Outcome<i32>, BcastError> {
        self.begin(now);
        self.effects.clear();
        match self.broadcast_intent_inner(env, args) {
            Ok(code) => {
                let effects = self.finish(env);
                Ok(Outcome { value: code, effects })
            }
            Err(e) => {
                self.effects.clear();
                Err(e)
            }
        }
    }

    fn broadcast_intent_inner(&mut self, env: &dyn Env, args: BroadcastArgs) -> Result<i32, BcastError> {
        let calling_uid = args.calling_uid;
        let calling_pid = args.calling_pid;
        if is_isolated(calling_uid) {
            return Err(BcastError::Security("Isolated process not allowed to call broadcastIntent".into()));
        }
        let caller_pid = args.caller.and_then(|t| self.proc_by_thread.get(&t).copied());
        let mut intent = args.intent.clone();

        // ---- verifyBroadcastLocked ----
        let flags0 = intent.flags;
        if !self.cfg.processes_ready {
            if flags0 & FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT != 0 {
                // turned into FLAG_RECEIVER_REGISTERED_ONLY below
            } else if flags0 & FLAG_RECEIVER_REGISTERED_ONLY == 0 {
                return Err(BcastError::IllegalState("Cannot broadcast before boot completed".into()));
            }
        }
        if flags0 & FLAG_RECEIVER_BOOT_UPGRADE != 0 {
            return Err(BcastError::IllegalArgument("Can't use FLAG_RECEIVER_BOOT_UPGRADE here".into()));
        }
        if flags0 & FLAG_RECEIVER_FROM_SHELL != 0 && !matches!(calling_uid, ROOT_UID | SHELL_UID) {
            intent.flags &= !FLAG_RECEIVER_FROM_SHELL;
        }

        // ---- enforceBroadcastOptionPermissionsInternal ----
        if let Some(o) = &args.options {
            if calling_uid != SYSTEM_UID {
                if o.alarm {
                    return Err(BcastError::Security("Non-system callers may not flag broadcasts as alarm".into()));
                }
                if o.interactive
                    && !check_component_permission(env, Some(perm::BROADCAST_OPTION_INTERACTIVE), calling_pid, calling_uid, -1, true)
                {
                    return Err(BcastError::Security(format!(
                        "Permission Denial: setInteractive requires {}",
                        perm::BROADCAST_OPTION_INTERACTIVE
                    )));
                }
            }
        }

        // ---- broadcastIntentLockedTraced ----
        let caller_package = args.caller_package.clone();
        let (caller_instant_app, caller_target_sdk, caller_persistent, caller_instrumented_app) = match caller_pid
            .and_then(|p| self.procs.get(&p))
        {
            Some(p) => (p.info.instant_app, p.info.target_sdk, p.info.persistent || p.state.persistent, p.state.instrumented),
            None => {
                let inst = if app_id(calling_uid) >= FIRST_APPLICATION_UID {
                    caller_package
                        .as_deref()
                        .and_then(|pk| env.package_state(pk, user_id(calling_uid)))
                        .map(|s| s.instant_app)
                        .unwrap_or(false)
                } else {
                    false
                };
                (inst, sdk::CUR_DEVELOPMENT, false, false)
            }
        };
        let mut result_to = args.result_to;
        if let Some(rt) = result_to.as_mut() {
            if rt.app.is_none() {
                rt.app = caller_pid;
            }
        }
        if caller_instant_app {
            intent.flags &= !FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS;
        }
        // By default broadcasts do not go to stopped apps.
        intent.flags |= FLAG_EXCLUDE_STOPPED_PACKAGES;
        // If we have not finished booting, don't allow this to launch new processes.
        if !self.cfg.processes_ready && intent.flags & FLAG_RECEIVER_BOOT_UPGRADE == 0 {
            intent.flags |= FLAG_RECEIVER_REGISTERED_ONLY;
        }
        if result_to.is_some() && !args.ordered && !is_core(calling_uid) {
            return Err(BcastError::Security(format!(
                "Unauthorized unordered resultTo broadcast {} sent from uid {}",
                intent.action.as_deref().unwrap_or(""),
                calling_uid
            )));
        }

        let user = self.handle_incoming_user(
            env,
            calling_pid,
            calling_uid,
            args.user_id,
            true,
            AllowMode::NonFull,
            "broadcast",
            caller_package.as_deref(),
        )?;

        let action = intent.action.clone();
        let share_uid = |o: &Option<BroadcastOptions>| -> (i32, Option<String>) {
            match o {
                Some(o) if o.share_identity => (calling_uid, caller_package.clone()),
                _ => (INVALID_UID, None),
            }
        };

        // Make sure that the user who is receiving this broadcast is running.
        if user != USER_ALL && !env.user_state(user).running {
            if (calling_uid != SYSTEM_UID || intent.flags & FLAG_RECEIVER_BOOT_UPGRADE == 0)
                && action.as_deref() != Some(actions::SHUTDOWN)
            {
                let (su, sp) = share_uid(&args.options);
                self.schedule_canceled_result_to(result_to, &intent, user, su, sp);
                return Ok(ret::BROADCAST_FAILED_USER_STOPPED);
            }
        }

        if let Some(o) = &args.options {
            if o.temporary_app_allowlist_duration_ms > 0 {
                let ok = [
                    perm::CHANGE_DEVICE_IDLE_TEMP_WHITELIST,
                    perm::START_ACTIVITIES_FROM_BACKGROUND,
                    perm::START_FOREGROUND_SERVICES_FROM_BACKGROUND,
                ]
                .iter()
                .any(|p| check_component_permission(env, Some(p), args.real_calling_pid, args.real_calling_uid, -1, true));
                if !ok {
                    return Err(BcastError::Security(format!(
                        "Permission Denial: {} broadcast from {} (pid={}, uid={}) requires {} or {} or {}",
                        action.as_deref().unwrap_or(""),
                        caller_package.as_deref().unwrap_or(""),
                        calling_pid,
                        calling_uid,
                        perm::CHANGE_DEVICE_IDLE_TEMP_WHITELIST,
                        perm::START_ACTIVITIES_FROM_BACKGROUND,
                        perm::START_FOREGROUND_SERVICES_FROM_BACKGROUND
                    )));
                }
            }
            if o.allows_background_activity_starts
                && !check_component_permission(env, Some(perm::START_ACTIVITIES_FROM_BACKGROUND), args.real_calling_pid, args.real_calling_uid, -1, true)
            {
                return Err(BcastError::Security(format!(
                    "Permission Denial: {} broadcast from {} (pid={}, uid={}) requires {}",
                    action.as_deref().unwrap_or(""),
                    caller_package.as_deref().unwrap_or(""),
                    calling_pid,
                    calling_uid,
                    perm::START_ACTIVITIES_FROM_BACKGROUND
                )));
            }
        }

        // Verify that protected broadcasts are only being sent by system code
        let is_protected = action.as_deref().map(|a| env.is_protected_broadcast(a)).unwrap_or(false);
        let is_caller_system = is_system_caller_uid(calling_uid) || (caller_pid.is_some() && caller_persistent);
        if !is_caller_system {
            if is_protected {
                return Err(BcastError::Security(format!(
                    "Permission Denial: not allowed to send broadcast {} from pid={}, uid={}",
                    action.as_deref().unwrap_or(""),
                    calling_pid,
                    calling_uid
                )));
            } else if action.as_deref() == Some(actions::APPWIDGET_CONFIGURE)
                || action.as_deref() == Some(actions::APPWIDGET_UPDATE)
            {
                // Special case for compatibility: limit it to the caller.
                match caller_package.as_deref() {
                    None => {
                        return Err(BcastError::Security(format!(
                            "Permission Denial: not allowed to send broadcast {} from unknown caller.",
                            action.as_deref().unwrap_or("")
                        )))
                    }
                    Some(cp) => {
                        if let Some(c) = &intent.component {
                            if c.package != cp {
                                return Err(BcastError::Security(format!(
                                    "Permission Denial: not allowed to send broadcast {} to {} from {}",
                                    action.as_deref().unwrap_or(""),
                                    c.package,
                                    cp
                                )));
                            }
                        } else {
                            intent.package = Some(cp.to_string());
                        }
                    }
                }
            }
        }

        let mut timeout_exempt = false;
        if let Some(a) = action.as_deref() {
            if self.cfg.allow_implicit_broadcasts.contains(a) {
                intent.flags |= FLAG_RECEIVER_INCLUDE_BACKGROUND;
            }
            let needs_removed_perm = matches!(
                a,
                actions::UID_REMOVED
                    | actions::PACKAGE_REMOVED
                    | actions::PACKAGE_CHANGED
                    | actions::EXTERNAL_APPLICATIONS_UNAVAILABLE
                    | actions::EXTERNAL_APPLICATIONS_AVAILABLE
                    | actions::PACKAGES_SUSPENDED
                    | actions::PACKAGES_UNSUSPENDED
            );
            if needs_removed_perm {
                if !check_component_permission(env, Some(perm::BROADCAST_PACKAGE_REMOVED), calling_pid, calling_uid, -1, true) {
                    return Err(BcastError::Security(format!(
                        "Permission Denial: {} broadcast from {} (pid={}, uid={}) requires {}",
                        a,
                        caller_package.as_deref().unwrap_or(""),
                        calling_pid,
                        calling_uid,
                        perm::BROADCAST_PACKAGE_REMOVED
                    )));
                }
                let ssp = intent.data_ssp().map(|s| s.to_string());
                let replacing = intent.get_bool_extra(extras::EXTRA_REPLACING, false);
                match a {
                    actions::UID_REMOVED => {
                        let uid = intent.get_int_extra(extras::EXTRA_UID, -1);
                        if uid >= 0 {
                            let pkg = match intent.extras.get(extras::EXTRA_PACKAGE_NAME) {
                                Some(Value::Str(s)) => Some(s.clone()),
                                _ => None,
                            };
                            self.effects.push(Effect::SideEffect(SideEffect::UidRemoved { uid, replacing, package: pkg }));
                        }
                    }
                    actions::EXTERNAL_APPLICATIONS_UNAVAILABLE => {
                        if let Some(Value::StrArray(list)) = intent.extras.get(extras::EXTRA_CHANGED_PACKAGE_LIST) {
                            if !list.is_empty() {
                                self.effects.push(Effect::SideEffect(SideEffect::ExternalApplicationsUnavailable {
                                    packages: list.clone(),
                                    user,
                                }));
                            }
                        }
                    }
                    actions::EXTERNAL_APPLICATIONS_AVAILABLE => {
                        self.effects.push(Effect::SideEffect(SideEffect::ExternalApplicationsAvailable));
                    }
                    actions::PACKAGE_REMOVED | actions::PACKAGE_CHANGED => {
                        if let Some(ssp) = ssp {
                            let removed = a == actions::PACKAGE_REMOVED;
                            let kill = !intent.get_bool_extra(extras::EXTRA_DONT_KILL_APP, false);
                            let uid = intent.get_int_extra(extras::EXTRA_UID, -1);
                            if removed {
                                self.effects.push(Effect::SideEffect(SideEffect::PackageRemoved {
                                    package: ssp,
                                    uid,
                                    user,
                                    replacing,
                                    kill_process: kill,
                                    full_uninstall: !replacing,
                                }));
                            } else {
                                let comps = match intent.extras.get(extras::EXTRA_CHANGED_COMPONENT_NAME_LIST) {
                                    Some(Value::StrArray(l)) => l.clone(),
                                    _ => Vec::new(),
                                };
                                self.effects.push(Effect::SideEffect(SideEffect::PackageChanged {
                                    package: ssp,
                                    uid,
                                    user,
                                    replacing,
                                    kill_process: kill,
                                    components: comps,
                                }));
                            }
                        }
                    }
                    actions::PACKAGES_SUSPENDED | actions::PACKAGES_UNSUSPENDED => {
                        let pk = match intent.extras.get(extras::EXTRA_CHANGED_PACKAGE_LIST) {
                            Some(Value::StrArray(l)) => l.clone(),
                            _ => Vec::new(),
                        };
                        let u = intent.get_int_extra(extras::EXTRA_USER_HANDLE, USER_NULL);
                        self.effects.push(Effect::SideEffect(SideEffect::PackagesSuspendedChanged {
                            packages: pk,
                            suspended: a == actions::PACKAGES_SUSPENDED,
                            user: u,
                        }));
                    }
                    _ => {}
                }
            }
            match a {
                actions::PACKAGE_REPLACED => {
                    if let Some(ssp) = intent.data_ssp().map(|s| s.to_string()) {
                        if !env.package_exists(&ssp, user) {
                            let (su, sp) = share_uid(&args.options);
                            self.schedule_canceled_result_to(result_to, &intent, user, su, sp);
                            return Ok(ret::BROADCAST_SUCCESS);
                        }
                        self.effects.push(Effect::SideEffect(SideEffect::PackageReplaced { package: ssp, user }));
                    }
                }
                actions::PACKAGE_ADDED => {
                    if let Some(ssp) = intent.data_ssp().map(|s| s.to_string()) {
                        let replacing = intent.get_bool_extra(extras::EXTRA_REPLACING, false);
                        self.effects.push(Effect::SideEffect(SideEffect::PackageAdded { package: ssp, replacing }));
                    }
                }
                actions::PACKAGE_DATA_CLEARED => {
                    if let Some(ssp) = intent.data_ssp().map(|s| s.to_string()) {
                        self.effects.push(Effect::SideEffect(SideEffect::PackageDataCleared { package: ssp, user }));
                    }
                }
                actions::TIMEZONE_CHANGED => self.effects.push(Effect::SideEffect(SideEffect::TimeZoneChanged)),
                actions::TIME_CHANGED => {
                    let v = intent.get_int_extra("android.intent.extra.TIME_PREF_24_HOUR_FORMAT", -1);
                    self.effects.push(Effect::SideEffect(SideEffect::TimeChanged { hour24_pref: if v != -1 { Some(v) } else { None } }));
                }
                "android.net.conn.CLEAR_DNS_CACHE" => self.effects.push(Effect::SideEffect(SideEffect::ClearDnsCache)),
                "android.intent.action.PROXY_CHANGE" => self.effects.push(Effect::SideEffect(SideEffect::ProxyChanged)),
                actions::CAMERA_NEW_PICTURE | actions::CAMERA_NEW_VIDEO => {
                    // only for registered receivers (apps already running)
                    intent.flags |= FLAG_RECEIVER_REGISTERED_ONLY;
                }
                "android.security.action.TRUST_STORE_CHANGED" => {
                    self.effects.push(Effect::SideEffect(SideEffect::TrustStoreChanged))
                }
                actions::INSTALL_SHORTCUT => {
                    // As of O, no longer supported, even for pre-O apps.
                    let (su, sp) = share_uid(&args.options);
                    self.schedule_canceled_result_to(result_to, &intent, user, su, sp);
                    return Ok(ret::BROADCAST_SUCCESS);
                }
                actions::PRE_BOOT_COMPLETED => timeout_exempt = true,
                actions::CLOSE_SYSTEM_DIALOGS => {
                    if !env.can_close_system_dialogs(calling_pid, calling_uid, caller_package.as_deref()) {
                        let (su, sp) = share_uid(&args.options);
                        self.schedule_canceled_result_to(result_to, &intent, user, su, sp);
                        return Ok(ret::BROADCAST_SUCCESS);
                    }
                }
                _ => {}
            }
        }

        // Add to the sticky list if requested.
        let urgent = calculate_urgent(&intent, args.options.as_ref());
        if args.sticky {
            if !check_component_permission(env, Some(perm::BROADCAST_STICKY), calling_pid, calling_uid, -1, true) {
                return Err(BcastError::Security(format!(
                    "Permission Denial: broadcastIntent() requesting a sticky broadcast from pid={}, uid={} requires {}",
                    calling_pid,
                    calling_uid,
                    perm::BROADCAST_STICKY
                )));
            }
            if !args.required_permissions.is_empty() {
                let (su, sp) = share_uid(&args.options);
                self.schedule_canceled_result_to(result_to, &intent, user, su, sp);
                return Ok(ret::BROADCAST_STICKY_CANT_HAVE_PERMISSION);
            }
            if intent.component.is_some() {
                return Err(BcastError::Security("Sticky broadcasts can't target a specific component".into()));
            }
            let defer = calculate_defer_until_active(&self.cfg, calling_uid, args.options.as_ref(), result_to.is_some(), args.ordered, urgent);
            self.store_sticky(&intent, args.resolved_type.as_deref(), user, defer, calling_uid)?;
        }

        let users: Vec<i32> = if user == USER_ALL { env.started_users() } else { vec![user] };
        let included: Option<Vec<String>> = args.options.as_ref().and_then(|o| o.included_packages.clone());

        // Figure out who all will receive this broadcast.
        let mut manifest: Vec<crate::query::ManifestMatch> = Vec::new();
        if intent.flags & FLAG_RECEIVER_REGISTERED_ONLY == 0 {
            manifest = self.query_manifest(env, &intent, args.resolved_type.as_deref(), &users, included.as_deref());
        }
        let mut registered = Vec::new();
        if intent.component.is_none() {
            registered = self.query_registered(&intent, args.resolved_type.as_deref(), user, included.as_deref());
        }

        // A special case for PACKAGE_ADDED & co: do not allow the package being added to see this
        // broadcast through its manifest receivers.
        let mut skip_packages: Vec<String> = Vec::new();
        match action.as_deref() {
            Some(actions::PACKAGE_ADDED) | Some(actions::PACKAGE_RESTARTED) | Some(actions::PACKAGE_DATA_CLEARED) => {
                if let Some(p) = intent.data_ssp() {
                    skip_packages.push(p.to_string());
                }
            }
            Some(actions::EXTERNAL_APPLICATIONS_AVAILABLE) => {
                if let Some(Value::StrArray(l)) = intent.extras.get(extras::EXTRA_CHANGED_PACKAGE_LIST) {
                    skip_packages.extend(l.iter().cloned());
                }
            }
            _ => {}
        }
        if !skip_packages.is_empty() {
            manifest.retain(|m| !skip_packages.contains(&m.info.component.package));
        }

        // Merge into one list: a registered receiver goes before manifest receivers of equal or
        // lower priority.
        let mut receivers: Vec<Target> = Vec::with_capacity(manifest.len() + registered.len());
        {
            let mut mi = manifest.into_iter().peekable();
            let mut ri = registered.into_iter().peekable();
            loop {
                match (mi.peek(), ri.peek()) {
                    (Some(m), Some(r)) => {
                        if r.filter.priority >= m.priority {
                            receivers.push(Target::Reg(ri.next().unwrap()));
                        } else {
                            let m = mi.next().unwrap();
                            receivers.push(Target::Man { info: m.info, priority: m.priority });
                        }
                    }
                    (Some(_), None) => {
                        let m = mi.next().unwrap();
                        receivers.push(Target::Man { info: m.info, priority: m.priority });
                    }
                    (None, Some(_)) => receivers.push(Target::Reg(ri.next().unwrap())),
                    (None, None) => break,
                }
            }
        }

        // SaferIntentUtils.filterNonExportedComponents (IMPLICIT_INTENTS_ONLY_MATCH_EXPORTED_COMPONENTS)
        if intent.package.is_none() && intent.component.is_none() && !can_access_unexported(calling_uid) {
            let enforce = caller_target_sdk > sdk::TIRAMISU;
            if enforce {
                receivers.retain(|t| match t {
                    Target::Reg(f) => f.exported,
                    Target::Man { info, .. } => info.exported,
                });
            }
        }

        if !receivers.is_empty() || result_to.is_some() {
            let rec = self.make_record(
                &intent,
                &args,
                receivers,
                result_to,
                user,
                timeout_exempt,
                urgent,
                caller_instant_app,
                caller_target_sdk,
                caller_instrumented_app,
            );
            self.enqueue_broadcast(env, rec);
        }
        Ok(ret::BROADCAST_SUCCESS)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_record(
        &mut self,
        intent: &Intent,
        args: &BroadcastArgs,
        receivers: Vec<Target>,
        result_to: Option<ResultTo>,
        user: i32,
        timeout_exempt: bool,
        urgent: bool,
        caller_instant_app: bool,
        caller_target_sdk: i32,
        caller_instrumented_app: bool,
    ) -> RecRef {
        let id = self.next_broadcast_id;
        self.next_broadcast_id += 1;
        let blocked = calculate_blocked_until_beyond(&receivers, args.ordered);
        let prioritized = is_prioritized(&blocked, args.ordered);
        let defer = calculate_defer_until_active(&self.cfg, args.calling_uid, args.options.as_ref(), result_to.is_some(), args.ordered, urgent);
        let n = receivers.len();
        let caller_instrumented = matches!(app_id(args.calling_uid), ROOT_UID | SHELL_UID) || caller_instrumented_app;
        Arc::new(Locked::new(Record {
            id,
            intent: intent.clone(),
            resolved_type: args.resolved_type.clone(),
            caller_pid: args.calling_pid,
            caller_uid: args.calling_uid,
            caller_package: args.caller_package.clone(),
            caller_instant_app,
            caller_instrumented,
            caller_target_sdk,
            real_calling_uid: args.real_calling_uid,
            required_permissions: args.required_permissions.clone(),
            excluded_permissions: args.excluded_permissions.clone(),
            excluded_packages: args.excluded_packages.clone(),
            app_op: args.app_op,
            options: args.options.clone(),
            receivers,
            delivery: vec![Delivery::Pending; n],
            blocked_until_beyond: blocked,
            result_to,
            result_code: args.result_code,
            result_data: args.result_data.clone(),
            result_extras: args.result_extras.clone(),
            result_abort: false,
            ordered: args.ordered,
            sticky: args.sticky,
            initial_sticky: false,
            prioritized,
            urgent,
            defer_until_active: defer,
            user_id: user,
            original_sticky_calling_uid: -1,
            timeout_exempt,
            beyond_count: 0,
            terminal_count: 0,
            enqueue_time: 0,
            dispatch_time: 0,
            anr_count: 0,
            completed: false,
        }))
    }
}
