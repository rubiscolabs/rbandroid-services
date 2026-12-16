//! Intent resolution: `ComponentResolver` (filter matching over all components) + `ResolveIntentHelper`
//! (`resolveIntent`, `chooseBestActivity`, services, receivers, providers) + preferred activities and the
//! home/browser defaults.
//!
//! What matches (`IntentResolver.queryIntent` + `ActivityIntentResolver.newResult`):
//! * an intent with an explicit component resolves to that component alone;
//! * otherwise every intent filter of every component is matched with `IntentFilter.match`; an intent
//!   with no action, no data and no type matches nothing (`IntentResolver` indexes filters by action/type/
//!   scheme); `MATCH_DEFAULT_ONLY` requires `CATEGORY_DEFAULT`; a component is reported once (the
//!   first matching filter); the component must be enabled for the user and match the direct-boot,
//!   system-only, uninstalled flags (`PackageUserStateUtils.isMatch`);
//! * the list is sorted by `RESOLVE_PRIORITY_SORTER`: priority, preferredOrder, isDefault, match, system, package name;
//! * the result is filtered by package visibility unless the resolution is for starting the activity.

use crate::consts::*;
use crate::host::*;
use crate::infogen::*;
use crate::info::*;
use crate::intent::*;
use crate::model::*;
use crate::pm::*;
use crate::settings::*;
use std::cmp::Ordering;

/// `Intent.FLAG_EXCLUDE_STOPPED_PACKAGES`.
pub const FLAG_EXCLUDE_STOPPED_PACKAGES: u32 = 0x10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Activity,
    Receiver,
    Service,
    Provider,
}

/// `ComponentResolver.RESOLVE_PRIORITY_SORTER`.
pub fn resolve_priority_cmp(a: &ResolveInfo, b: &ResolveInfo) -> Ordering {
    b.priority
        .cmp(&a.priority)
        .then(b.preferred_order.cmp(&a.preferred_order))
        .then(b.is_default.cmp(&a.is_default))
        .then(b.match_.cmp(&a.match_))
        .then(b.system.cmp(&a.system))
        .then_with(|| a.package_name().unwrap_or("").cmp(b.package_name().unwrap_or("")))
}

/// `ResolverActivity.class.getName()`.
const RESOLVER_ACTIVITY_CLASS: &str = "com.android.internal.app.ResolverActivity";
/// `ActivityInfo.FLAG_RELINQUISH_TASK_IDENTITY`, `FLAG_CAN_DISPLAY_ON_REMOTE_DEVICES`, `FLAG_FINISH_ON_CLOSE_SYSTEM_DIALOGS`.
const ACTIVITY_FLAG_RELINQUISH_TASK_IDENTITY: u32 = 0x1000;
const ACTIVITY_FLAG_CAN_DISPLAY_ON_REMOTE_DEVICES: u32 = 0x10000;
const ACTIVITY_FLAG_FINISH_ON_CLOSE_SYSTEM_DIALOGS: u32 = 0x0100;
/// `android.R.style.Theme_Material_Dialog_Alert` (public-final.xml).
const THEME_MATERIAL_DIALOG_ALERT: i32 = 0x0103_0226;

impl PackageManager {
    /// `updateFlagsForResolve`: safe mode restricts to system components; then direct-boot defaults.
    fn update_flags_for_resolve(&self, flags: i64) -> i64 {
        let mut flags = flags;
        if self.cfg.safe_mode {
            flags |= MATCH_SYSTEM_ONLY;
        }
        flags &= !(MATCH_VISIBLE_TO_INSTANT_APP_ONLY | MATCH_EXPLICITLY_VISIBLE_ONLY | MATCH_INSTANT);
        update_flags(flags)
    }

    fn component_of(&self, ps: &PackageSetting, pkg: &ParsedPackage, kind: Kind, class: &str, user_id: i32, flags: i64) -> Option<(ResolveInfo, bool)> {
        let ai = self.generate_application_info(ps, pkg, flags, user_id)?;
        let mut ri = ResolveInfo { user_id, system: ai.is_system_app(), ..Default::default() };
        match kind {
            Kind::Activity | Kind::Receiver => {
                let a = if kind == Kind::Activity { pkg.find_activity(class)? } else { pkg.find_receiver(class)? };
                ri.activity_info = Some(self.generate_activity_info(ps, pkg, a, flags, user_id, Some(ai))?);
                Some((ri, a.c.exported))
            }
            Kind::Service => {
                let s = pkg.find_service(class)?;
                ri.service_info = Some(self.generate_service_info(ps, pkg, s, flags, user_id, Some(ai))?);
                Some((ri, s.c.exported))
            }
            Kind::Provider => {
                let p = pkg.find_provider(class)?;
                ri.provider_info = Some(self.generate_provider_info(ps, pkg, p, flags, user_id, Some(ai))?);
                Some((ri, p.c.exported))
            }
        }
    }

    /// The core of `queryActivities/Receivers/Services/Providers`: all matching components, sorted.
    /// `only_package`: restrict to one package (`intent.getPackage()`).
    pub(crate) fn query_components(&self, kind: Kind, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, only_package: Option<&str>) -> Vec<ResolveInfo> {
        if !self.user_exists(user_id) {
            return vec![];
        }
        let ty = resolved_type.or(intent.type_.as_deref());
        let scheme = intent.scheme();
        // IntentResolver indexes filters by action/type/scheme: an empty intent resolves to nothing.
        if only_package.is_none() && intent.action.is_none() && ty.is_none() && scheme.is_none() {
            return vec![];
        }
        let default_only = flags & MATCH_DEFAULT_ONLY != 0;
        let cats = intent.categories_vec();
        let exclude_stopped = intent.flags & FLAG_EXCLUDE_STOPPED_PACKAGES != 0;
        let mut out: Vec<ResolveInfo> = vec![];
        for (name, ps) in &self.s.packages {
            if only_package.is_some_and(|p| p != name && self.resolve_internal_name(p) != *name) {
                continue;
            }
            let Some(pkg) = &ps.pkg else { continue };
            if exclude_stopped && !ps.is_system() && ps.user_state(user_id).stopped {
                continue;
            }
            let state = ps.user_state(user_id);
            let comps: Vec<(&Component, &[String])> = match kind {
                Kind::Activity => pkg.activities.iter().map(|a| (&a.c, &[][..])).collect(),
                Kind::Receiver => pkg.receivers.iter().map(|a| (&a.c, &[][..])).collect(),
                Kind::Service => pkg.services.iter().map(|a| (&a.c, &[][..])).collect(),
                Kind::Provider => pkg.providers.iter().map(|a| (&a.c, &[][..])).collect(),
            };
            for (c, _) in comps {
                if !is_match(&state, ps.is_system(), pkg.application.enabled, c.enabled, c.direct_boot_aware, &c.name, flags) {
                    continue;
                }
                // first filter that matches wins (`allowFilterResult` rejects a second one)
                let mut hit: Option<(i32, &IntentFilter)> = None;
                for f in &c.intent_filters {
                    let m = f.matches(intent.action.as_deref(), ty, scheme, intent.data.as_ref(), &cats);
                    if m >= 0 && (!default_only || f.has_default()) {
                        hit = Some((m, f));
                        break;
                    }
                }
                let Some((m, f)) = hit else { continue };
                let Some((mut ri, _)) = self.component_of(ps, pkg, kind, &c.name, user_id, flags) else { continue };
                // ComponentResolver.adjustPriority: a non-privileged app can never define an activity filter priority > 0
                ri.priority = if kind == Kind::Activity && f.priority > 0 && (ps.private_flags as u32) & crate::consts::PRIVATE_FLAG_PRIVILEGED == 0 { 0 } else { f.priority };
                ri.match_ = m;
                ri.is_default = f.has_default();
                ri.label_res = f.label_res;
                ri.non_localized_label = f.non_localized_label.clone();
                ri.icon = f.icon;
                ri.handle_all_web_data_uri = f.handle_all_web_data_uri();
                if flags & GET_RESOLVED_FILTER != 0 {
                    ri.filter = Some(f.clone());
                }
                out.push(ri);
            }
        }
        out.sort_by(resolve_priority_cmp);
        out
    }

    /// An explicit component as a one-element result (`queryIntentActivitiesInternal` with `comp != null`).
    fn explicit_result(&self, caller: Caller, kind: Kind, comp: &ComponentName, flags: i64, user_id: i32, resolve_for_start: bool, intent_pkg: Option<&str>) -> Vec<ResolveInfo> {
        let ps = self.s.packages.get(&self.resolve_internal_name(&comp.package));
        let Some(ps) = ps else { return vec![] };
        let Some(pkg) = &ps.pkg else { return vec![] };
        let Some((ri, exported)) = self.component_of(ps, pkg, kind, &comp.class, user_id, flags) else { return vec![] };
        let state = ps.user_state(user_id);
        let comp_ref = match kind {
            Kind::Activity => pkg.find_activity(&comp.class).map(|a| &a.c),
            Kind::Receiver => pkg.find_receiver(&comp.class).map(|a| &a.c),
            Kind::Service => pkg.find_service(&comp.class).map(|a| &a.c),
            Kind::Provider => pkg.find_provider(&comp.class).map(|a| &a.c),
        };
        let Some(c) = comp_ref else { return vec![] };
        if !is_match(&state, ps.is_system(), pkg.application.enabled, c.enabled, c.direct_boot_aware, &c.name, flags) {
            return vec![];
        }
        let same_app = intent_pkg.is_some_and(|p| self.s.packages.get(p).is_some_and(|x| x.app_id == app_id(caller.uid))) || app_id(caller.uid) == ps.app_id;
        let non_exported_for_start = resolve_for_start && !exported && !same_app;
        let block = (!resolve_for_start || non_exported_for_start) && self.should_filter_application(caller, Some(ps), user_id);
        if block {
            return vec![];
        }
        vec![ri]
    }

    /// `queryIntentActivitiesInternal`. `resolve_for_start` (the activity manager starting the activity) skips
    /// visibility filtering.
    pub fn query_intent_activities_internal(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, resolve_for_start: bool) -> Vec<ResolveInfo> {
        if !self.user_exists(user_id) {
            return vec![];
        }
        let flags = self.update_flags_for_resolve(flags | MATCH_QUARANTINED_COMPONENTS);
        // a selector replaces the intent when there is no explicit component
        let intent = match (&intent.component, &intent.selector) {
            (None, Some(sel)) => sel.as_ref(),
            _ => intent,
        };
        if let Some(comp) = &intent.component {
            return self.explicit_result(caller, Kind::Activity, comp, flags, user_id, resolve_for_start, intent.package.as_deref());
        }
        let list = self.query_components(Kind::Activity, intent, resolved_type, flags, user_id, intent.package.as_deref());
        // applyPostResolutionFilter
        list.into_iter()
            .filter(|ri| {
                if resolve_for_start {
                    return true;
                }
                let pkg = ri.package_name().unwrap_or("");
                !self.should_filter_application(caller, self.s.packages.get(pkg), user_id)
            })
            .collect()
    }

    /// `queryIntentActivitiesAsUser`.
    pub fn query_intent_activities(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Vec<ResolveInfo> {
        self.query_intent_activities_internal(caller, intent, resolved_type, flags, user_id, false)
    }

    /// `queryIntentActivityOptions(caller, specifics, specificTypes, intent, resolvedType, flags, userId)`:
    /// results of each `specifics[i]` first (in order), then the generic ones that are not already listed.
    pub fn query_intent_activity_options(&self, caller: Caller, specifics: &[Intent], intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Vec<ResolveInfo> {
        let generic = self.query_intent_activities(caller, intent, resolved_type, flags, user_id);
        let mut out: Vec<ResolveInfo> = vec![];
        for s in specifics {
            let results = if let Some(c) = &s.component {
                self.get_activity_info(caller, c, flags, user_id).map(|ai| vec![ResolveInfo { activity_info: Some(ai), user_id, ..Default::default() }]).unwrap_or_default()
            } else {
                self.query_intent_activities(caller, s, None, flags, user_id)
            };
            for r in results {
                if !out.iter().any(|o| o.component_name() == r.component_name()) {
                    out.push(r);
                }
            }
        }
        for g in generic {
            if !out.iter().any(|o| o.component_name() == g.component_name()) {
                out.push(g);
            }
        }
        out
    }

    /// `resolveIntent(intent, resolvedType, flags, userId)` = `resolveActivity`: the best activity or the
    /// chooser (`ResolveInfo::is_resolver`).
    pub fn resolve_intent(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Option<ResolveInfo> {
        self.resolve_intent_internal(caller, intent, resolved_type, flags, user_id, false)
    }

    pub fn resolve_intent_internal(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, resolve_for_start: bool) -> Option<ResolveInfo> {
        if !self.user_exists(user_id) {
            return None;
        }
        let query = self.query_intent_activities_internal(caller, intent, resolved_type, flags, user_id, resolve_for_start);
        self.choose_best_activity(intent, resolved_type, flags, &query, user_id)
    }

    /// `ResolveIntentHelper.chooseBestActivity`.
    fn choose_best_activity(&self, intent: &Intent, resolved_type: Option<&str>, flags: i64, query: &[ResolveInfo], user_id: i32) -> Option<ResolveInfo> {
        match query.len() {
            0 => return None,
            1 => return Some(query[0].clone()),
            _ => {}
        }
        let (r0, r1) = (&query[0], &query[1]);
        // a higher priority / preferredOrder / default wins outright
        if r0.priority != r1.priority || r0.preferred_order != r1.preferred_order || r0.is_default != r1.is_default {
            return Some(r0.clone());
        }
        if let Some(ri) = self.find_preferred_activity(intent, resolved_type, flags, query, user_id) {
            return Some(ri);
        }
        // web intents: the default browser
        if intent.is_web_intent() {
            if let Some(b) = self.default_browser_package(user_id) {
                if let Some(ri) = query.iter().find(|r| r.package_name() == Some(b.as_str())) {
                    return Some(ri.clone());
                }
            }
        }
        // nothing decides: the chooser
        let browser_count = query.iter().filter(|r| r.handle_all_web_data_uri).count();
        let comp = self.cfg.resolver_component.clone()?;
        let mut ri = ResolveInfo { is_resolver: true, user_id, handle_all_web_data_uri: browser_count == query.len(), ..Default::default() };
        ri.activity_info = Some(self.resolver_activity_info(&comp));
        // all options from one package: show that package's label/icon
        if let Some(p) = &intent.package {
            if !p.is_empty() && query.iter().all(|r| r.package_name() == Some(p.as_str())) {
                ri.resolve_package_name = Some(p.clone());
                if let Some(a) = query[0].activity_info.as_ref() {
                    ri.icon = a.c.application_info.icon;
                    ri.label_res = a.c.application_info.label_res;
                }
            }
        }
        Some(ri)
    }

    /// `PackageManagerService.mResolveActivity`: the chooser's own `ActivityInfo` (`setPlatformPackage` for the framework's
    /// `ResolverActivity`, `setUpCustomResolverActivity` for a replacement). Its application is the full `ApplicationInfo` of the
    /// package that holds it (source dir, data dir `/data/system` for `android`, ...): the app process that is forked for it binds
    /// that package, and a bare `ApplicationInfo` fails in `handleBindApplication` (`setProcessDataDirectory(null)`).
    fn resolver_activity_info(&self, comp: &ComponentName) -> ActivityInfo {
        let mut ai = ActivityInfo::default();
        ai.c.name = comp.class.clone();
        ai.c.package_name = comp.package.clone();
        ai.c.enabled = true;
        ai.c.exported = true;
        ai.launch_mode = 0; // LAUNCH_MULTIPLE
        match self.get_application_info(Caller::system(), &comp.package, 0, 0) {
            Some(app) => ai.c.application_info = app,
            None => {
                ai.c.application_info.package_name = comp.package.clone();
                ai.c.application_info.uid = SYSTEM_UID;
                ai.c.application_info.flags = FLAG_SYSTEM;
            }
        }
        let platform = comp.package == "android" && comp.class == RESOLVER_ACTIVITY_CLASS;
        if platform {
            ai.c.process_name = "system:ui".into();
            ai.document_launch_mode = 3; // DOCUMENT_LAUNCH_NEVER
            ai.c.flags = component_flags_for_policy(ACTIVITY_FLAG_EXCLUDE_FROM_RECENTS | ACTIVITY_FLAG_RELINQUISH_TASK_IDENTITY | ACTIVITY_FLAG_CAN_DISPLAY_ON_REMOTE_DEVICES | ACTIVITY_FLAG_HARDWARE_ACCELERATED, software_ui_forced());
            ai.theme = THEME_MATERIAL_DIALOG_ALERT;
            ai.resize_mode = 2; // RESIZE_MODE_RESIZEABLE
            ai.config_changes = 0x0400 | 0x0800 | 0x0100 | 0x0080 | 0x0010 | 0x0020; // SCREEN_SIZE | SMALLEST_SCREEN_SIZE | SCREEN_LAYOUT | ORIENTATION | KEYBOARD | KEYBOARD_HIDDEN
        } else {
            ai.c.process_name = if ai.c.application_info.process_name.is_empty() { comp.package.clone() } else { ai.c.application_info.process_name.clone() };
            ai.c.flags = component_flags_for_policy(ACTIVITY_FLAG_EXCLUDE_FROM_RECENTS | ACTIVITY_FLAG_FINISH_ON_CLOSE_SYSTEM_DIALOGS | ACTIVITY_FLAG_CAN_DISPLAY_ON_REMOTE_DEVICES | ACTIVITY_FLAG_HARDWARE_ACCELERATED, software_ui_forced());
        }
        ai
    }

    /// `PreferredActivityHelper.findPreferredActivityNotLocked` (simplified): a saved preference applies when
    /// its filter matches the intent, the set of candidates is the saved set, and the chosen activity is one of them.
    fn find_preferred_activity(&self, intent: &Intent, resolved_type: Option<&str>, _flags: i64, query: &[ResolveInfo], user_id: i32) -> Option<ResolveInfo> {
        let ty = resolved_type.or(intent.type_.as_deref());
        let cats = intent.categories_vec();
        let cur: Vec<ComponentName> = query.iter().filter_map(|r| r.component_name()).collect();
        for pa in self.s.preferred.iter().filter(|p| p.user_id == user_id) {
            if pa.filter.matches(intent.action.as_deref(), ty, intent.scheme(), intent.data.as_ref(), &cats) < 0 {
                continue;
            }
            let same_set = pa.set.len() == cur.len() && cur.iter().all(|c| pa.set.contains(c));
            if !same_set {
                continue;
            }
            if let Some(ri) = query.iter().find(|r| r.component_name().as_ref() == Some(&pa.activity)) {
                if ri.match_ == pa.match_ || pa.persistent {
                    return Some(ri.clone());
                }
            }
        }
        None
    }

    /// `findPersistentPreferredActivity`.
    pub fn find_persistent_preferred_activity(&self, caller: Caller, intent: &Intent, user_id: i32) -> PmResult<Option<ResolveInfo>> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("findPersistentPreferredActivity can only be run by the system".into()));
        }
        let query = self.query_intent_activities_internal(caller, intent, None, MATCH_DEFAULT_ONLY, user_id, true);
        let ty = intent.type_.as_deref();
        let cats = intent.categories_vec();
        for pa in self.s.preferred.iter().filter(|p| p.user_id == user_id && p.persistent) {
            if pa.filter.matches(intent.action.as_deref(), ty, intent.scheme(), intent.data.as_ref(), &cats) < 0 {
                continue;
            }
            if let Some(ri) = query.iter().find(|r| r.component_name().as_ref() == Some(&pa.activity)) {
                return Ok(Some(ri.clone()));
            }
        }
        Ok(None)
    }

    /// `addPreferredActivity(filter, match, set, activity, userId)`.
    pub fn add_preferred_activity(&mut self, caller: Caller, filter: IntentFilter, match_: i32, set: Vec<ComponentName>, activity: ComponentName, user_id: i32, persistent: bool) -> PmResult<()> {
        let owner_ok = caller.is_system_or_root() || self.host.check_uid_permission(caller.uid, "android.permission.SET_PREFERRED_APPLICATIONS") || self.s.packages.get(&activity.package).is_some_and(|p| p.app_id == caller.app_id());
        if !owner_ok {
            return Err(PmError::Security("addPreferredActivity requires SET_PREFERRED_APPLICATIONS".into()));
        }
        if filter.actions.is_empty() {
            return Err(PmError::IllegalArgument("Preferred Activity filter must have at least one action".into()));
        }
        // replace an equal filter of the same user
        self.s.preferred.retain(|p| !(p.user_id == user_id && p.filter == filter && p.persistent == persistent));
        self.s.preferred.push(PreferredActivity { filter, match_, set, activity, user_id, persistent });
        self.invalidate();
        self.write_settings();
        Ok(())
    }

    pub fn replace_preferred_activity(&mut self, caller: Caller, filter: IntentFilter, match_: i32, set: Vec<ComponentName>, activity: ComponentName, user_id: i32) -> PmResult<()> {
        self.add_preferred_activity(caller, filter, match_, set, activity, user_id, false)
    }

    /// `clearPackagePreferredActivities(packageName)`: the preferences that point at / were made over the package.
    pub fn clear_package_preferred_activities(&mut self, caller: Caller, package: &str) -> PmResult<()> {
        let is_self = self.s.packages.get(package).is_some_and(|p| p.app_id == caller.app_id());
        if !caller.is_system_or_root() && !is_self && !self.host.check_uid_permission(caller.uid, "android.permission.SET_PREFERRED_APPLICATIONS") {
            return Err(PmError::Security("clearPackagePreferredActivities requires SET_PREFERRED_APPLICATIONS".into()));
        }
        self.s.preferred.retain(|p| p.persistent || (p.activity.package != package && !p.set.iter().any(|c| c.package == package)));
        self.write_settings();
        Ok(())
    }

    pub fn clear_package_persistent_preferred_activities(&mut self, caller: Caller, package: &str, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("clearPackagePersistentPreferredActivities can only be run by the system".into()));
        }
        self.s.preferred.retain(|p| !(p.persistent && p.user_id == user_id && p.activity.package == package));
        self.write_settings();
        Ok(())
    }

    /// `getPreferredActivities(outFilters, outActivities, packageName)`: entries whose activity is in
    /// `package` (`None` = all).
    pub fn get_preferred_activities(&self, package: Option<&str>) -> Vec<(IntentFilter, ComponentName)> {
        self.s.preferred.iter().filter(|p| !p.persistent && package.is_none_or(|n| p.activity.package == n)).map(|p| (p.filter.clone(), p.activity.clone())).collect()
    }

    /// `resetApplicationPreferences(userId)`.
    pub fn reset_application_preferences(&mut self, caller: Caller, user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.SET_PREFERRED_APPLICATIONS") {
            return Err(PmError::Security("resetApplicationPreferences requires SET_PREFERRED_APPLICATIONS".into()));
        }
        self.s.preferred.retain(|p| p.persistent || p.user_id != user_id);
        self.s.default_browser.remove(&user_id);
        self.write_settings();
        Ok(())
    }

    // ---- services, receivers, providers -------------------------------------------------------------

    pub fn query_intent_services_internal(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, resolve_for_start: bool) -> Vec<ResolveInfo> {
        if !self.user_exists(user_id) {
            return vec![];
        }
        let flags = self.update_flags_for_resolve(flags);
        let intent = match (&intent.component, &intent.selector) {
            (None, Some(sel)) => sel.as_ref(),
            _ => intent,
        };
        if let Some(comp) = &intent.component {
            return self.explicit_result(caller, Kind::Service, comp, flags, user_id, resolve_for_start, intent.package.as_deref());
        }
        let list = self.query_components(Kind::Service, intent, resolved_type, flags, user_id, intent.package.as_deref());
        list.into_iter().filter(|ri| resolve_for_start || !self.should_filter_application(caller, self.s.packages.get(ri.package_name().unwrap_or("")), user_id)).collect()
    }

    pub fn query_intent_services(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Vec<ResolveInfo> {
        self.query_intent_services_internal(caller, intent, resolved_type, flags, user_id, false)
    }

    /// `resolveService`: the best match, ties broken arbitrarily (the first).
    pub fn resolve_service(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Option<ResolveInfo> {
        self.query_intent_services_internal(caller, intent, resolved_type, flags, user_id, false).into_iter().next()
    }

    pub fn resolve_service_internal(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, resolve_for_start: bool) -> Option<ResolveInfo> {
        self.query_intent_services_internal(caller, intent, resolved_type, flags, user_id, resolve_for_start).into_iter().next()
    }

    /// `queryIntentReceivers`. `for_send`: the activity manager delivering a broadcast (queries as system).
    pub fn query_intent_receivers_internal(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32, for_send: bool) -> Vec<ResolveInfo> {
        if !self.user_exists(user_id) {
            return vec![];
        }
        let querying = if for_send { Caller::system() } else { caller };
        let flags = self.update_flags_for_resolve(flags);
        let intent = match (&intent.component, &intent.selector) {
            (None, Some(sel)) => sel.as_ref(),
            _ => intent,
        };
        if let Some(comp) = &intent.component {
            return self.explicit_result(querying, Kind::Receiver, comp, flags, user_id, false, intent.package.as_deref());
        }
        let list = self.query_components(Kind::Receiver, intent, resolved_type, flags, user_id, intent.package.as_deref());
        list.into_iter().filter(|ri| !self.should_filter_application(querying, self.s.packages.get(ri.package_name().unwrap_or("")), user_id)).collect()
    }

    pub fn query_intent_receivers(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Vec<ResolveInfo> {
        self.query_intent_receivers_internal(caller, intent, resolved_type, flags, user_id, false)
    }

    /// `queryIntentContentProviders`.
    pub fn query_intent_content_providers(&self, caller: Caller, intent: &Intent, resolved_type: Option<&str>, flags: i64, user_id: i32) -> Vec<ResolveInfo> {
        if !self.user_exists(user_id) {
            return vec![];
        }
        let flags = self.update_flags_for_resolve(flags);
        let intent = match (&intent.component, &intent.selector) {
            (None, Some(sel)) => sel.as_ref(),
            _ => intent,
        };
        if let Some(comp) = &intent.component {
            return self.explicit_result(caller, Kind::Provider, comp, flags, user_id, false, intent.package.as_deref());
        }
        let list = self.query_components(Kind::Provider, intent, resolved_type, flags, user_id, intent.package.as_deref());
        list.into_iter().filter(|ri| !self.should_filter_application(caller, self.s.packages.get(ri.package_name().unwrap_or("")), user_id)).collect()
    }

    // ---- home and default apps ---------------------------------------------------------------------

    /// The default browser: the `BROWSER` role holder, else the stored setting.
    pub fn default_browser_package(&self, user_id: i32) -> Option<String> {
        self.host.role_holders(ROLE_BROWSER, user_id).into_iter().next().or_else(|| self.s.default_browser.get(&user_id).cloned())
    }

    pub fn set_default_browser_package(&mut self, caller: Caller, package: Option<&str>, user_id: i32) -> PmResult<bool> {
        if !caller.is_system_or_root() && !self.host.check_uid_permission(caller.uid, "android.permission.SET_PREFERRED_APPLICATIONS") {
            return Err(PmError::Security("setDefaultBrowserPackageName requires SET_PREFERRED_APPLICATIONS".into()));
        }
        match package {
            Some(p) => {
                if !self.s.packages.get(p).is_some_and(|ps| ps.pkg.is_some()) {
                    return Ok(false);
                }
                self.s.default_browser.insert(user_id, p.to_string());
            }
            None => {
                self.s.default_browser.remove(&user_id);
            }
        }
        self.write_settings();
        Ok(true)
    }

    /// The home package: the `HOME` role holder, else the configured Rubisco shell package.
    pub fn home_package(&self, user_id: i32) -> Option<String> {
        self.host.role_holders(ROLE_HOME, user_id).into_iter().next().or_else(|| self.cfg.home_package.clone())
    }

    /// `getHomeActivities(outHomeCandidates)`: fills `candidates` with all `MAIN`+`HOME` activities and returns
    /// the component of the default home (the home package's activity), if any.
    pub fn get_home_activities(&self, caller: Caller, candidates: &mut Vec<ResolveInfo>, user_id: i32) -> Option<ComponentName> {
        let intent = Intent::new(ACTION_MAIN).with_category(CATEGORY_HOME);
        let list = self.query_intent_activities_internal(caller, &intent, None, MATCH_DEFAULT_ONLY | GET_RESOLVED_FILTER, user_id, true);
        *candidates = list.clone();
        let home = self.home_package(user_id)?;
        list.iter().find(|r| r.package_name() == Some(home.as_str())).and_then(|r| r.component_name())
    }

    /// `setHomeActivity(className, userId)`: remember the shell package as the home.
    pub fn set_home_activity(&mut self, caller: Caller, comp: &ComponentName, _user_id: i32) -> PmResult<()> {
        if !caller.is_system_or_root() {
            return Err(PmError::Security("setHomeActivity requires a system caller".into()));
        }
        if !self.s.packages.get(&comp.package).is_some_and(|p| p.pkg.as_ref().is_some_and(|k| k.find_activity(&comp.class).is_some())) {
            return Err(PmError::IllegalArgument(format!("Unknown component: {}", comp.flatten())));
        }
        self.cfg.home_package = Some(comp.package.clone());
        Ok(())
    }

    /// `activitySupportsIntentAsUser(className, intent, resolvedType)`.
    pub fn activity_supports_intent(&self, caller: Caller, comp: &ComponentName, intent: &Intent, resolved_type: Option<&str>) -> bool {
        if intent.component.as_ref().is_some_and(|c| c != comp) {
            return false;
        }
        let ps = match self.s.packages.get(&comp.package) {
            Some(p) if !self.should_filter_application(caller, Some(p), caller.user_id()) => p,
            _ => return false,
        };
        let Some(pkg) = &ps.pkg else { return false };
        let Some(a) = pkg.find_activity(&comp.class) else { return false };
        let ty = resolved_type.or(intent.type_.as_deref());
        let cats = intent.categories_vec();
        a.c.intent_filters.iter().any(|f| f.matches(intent.action.as_deref(), ty, intent.scheme(), intent.data.as_ref(), &cats) >= 0)
    }

    /// `getLaunchIntentSenderForPackage` helper: the launcher activity of a package (`MAIN`+`INFO` first,
    /// then `MAIN`+`LAUNCHER`), as `PackageManager.getLaunchIntentForPackage` computes client-side.
    pub fn get_launch_component(&self, caller: Caller, package: &str, user_id: i32) -> Option<ComponentName> {
        for cat in [CATEGORY_INFO, CATEGORY_LAUNCHER] {
            let intent = Intent::new(ACTION_MAIN).with_category(cat).with_package(package);
            let r = self.query_intent_activities_internal(caller, &intent, None, 0, user_id, true);
            if let Some(c) = r.first().and_then(|r| r.component_name()) {
                return Some(c);
            }
        }
        None
    }
}
