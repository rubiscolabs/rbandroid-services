//! `PermissionChecker`: the combined permission + app op + attribution-chain check used by location, camera,
//! microphone, sensors, contacts providers... (`IPermissionChecker`).
//!
//! Reference: `PermissionManagerService.PermissionCheckerService` (`checkPermission`, `checkOp`,
//! `finishDataDelivery`, `performOpTransaction`, attribution flag resolution) and the client-side
//! `android.content.PermissionChecker`. All AppOps calls here are made as the system itself.

use crate::Rbperm;
use crate::appops::*;
use crate::host::Caller;
use crate::manager::{PERMISSION_GRANTED as PM_GRANTED, PLATFORM_PACKAGE_NAME};
use std::collections::BTreeMap;

/// `PermissionCheckerManager.PERMISSION_*`.
pub const PERMISSION_GRANTED: i32 = 0;
pub const PERMISSION_SOFT_DENIED: i32 = 1;
pub const PERMISSION_HARD_DENIED: i32 = 2;

const UPDATE_APP_OPS_STATS: &str = "android.permission.UPDATE_APP_OPS_STATS";
const RENOUNCE_PERMISSIONS: &str = "android.permission.RENOUNCE_PERMISSIONS";

/// A started data delivery that has to be finished when its client token dies (`RegisteredAttribution`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningAttribution {
    op: i32,
    source: AttributionSource,
    from_datasource: bool,
}

#[derive(Debug, Default)]
pub struct CheckerState {
    chain_id: i32,
    running: BTreeMap<u64, RunningAttribution>,
}

impl Rbperm {
    fn sys(&self) -> Caller {
        Caller::system(self.perms.config().my_pid)
    }

    /// `checkPermission(permission, pid=-1, uid)` for one source, honouring renounced permissions.
    fn checker_has_permission(&self, permission: &str, s: &AttributionSource) -> bool {
        let mut granted =
            self.perms
                .check_component_permission(Some(permission), crate::uid::INVALID_PID, s.uid)
                == PM_GRANTED;
        if granted
            && s.renounced_permissions.contains(permission)
            && self.perms.check_component_permission(
                Some(RENOUNCE_PERMISSIONS),
                crate::uid::INVALID_PID,
                s.uid,
            ) == PM_GRANTED
        {
            granted = false;
        }
        granted
    }

    fn resolve_source_package(&self, s: &AttributionSource) -> Option<String> {
        if let Some(p) = &s.package_name {
            return Some(p.clone());
        }
        if let Some(p) = self
            .perms
            .packages_for_app_id(crate::uid::get_app_id(s.uid))
            .first()
        {
            return Some(p.clone());
        }
        OpTable::resolve_package_name(s.uid, None)
    }

    fn resolve_source(&self, s: &AttributionSource) -> AttributionSource {
        if s.package_name.is_some() {
            return s.clone();
        }
        match self.resolve_source_package(s) {
            Some(p) => s.with_package_name(&p),
            None => s.clone(),
        }
    }

    fn next_chain_id(&mut self, start_data_delivery: bool, s: &AttributionSource) -> i32 {
        if s.next.is_none() || !start_data_delivery {
            return ATTRIBUTION_CHAIN_ID_NONE;
        }
        self.checker.chain_id = self.checker.chain_id.wrapping_add(1);
        if self.checker.chain_id < 0 {
            self.checker.chain_id = 1;
        }
        self.checker.chain_id
    }

    /// `IPermissionChecker.checkPermission`.
    #[allow(clippy::too_many_arguments)]
    pub fn permission_checker_check_permission(
        &mut self,
        permission: &str,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
        from_datasource: bool,
        attributed_op: i32,
    ) -> i32 {
        let result = self.checker_check_permission(
            permission,
            source,
            message,
            for_data_delivery,
            start_data_delivery,
            from_datasource,
            attributed_op,
        );
        if start_data_delivery && result != PERMISSION_GRANTED && result != PERMISSION_SOFT_DENIED {
            let op = if attributed_op == OP_NONE {
                self.appops.table().permission_to_op_code(permission)
            } else {
                attributed_op
            };
            self.permission_checker_finish_data_delivery(op, source, from_datasource);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn checker_check_permission(
        &mut self,
        permission: &str,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
        from_datasource: bool,
        attributed_op: i32,
    ) -> i32 {
        let Some(info) = self.perms.get_permission(permission) else {
            return PERMISSION_HARD_DENIED;
        };
        let (is_appop, is_runtime) = (info.is_app_op(), info.is_runtime());
        if is_appop {
            return self.checker_check_app_op_permission(
                permission,
                source,
                message,
                for_data_delivery,
                from_datasource,
            );
        }
        if is_runtime {
            return self.checker_check_runtime_permission(
                permission,
                source,
                message,
                for_data_delivery,
                start_data_delivery,
                from_datasource,
                attributed_op,
            );
        }
        if !from_datasource && !self.checker_has_permission(permission, source) {
            return PERMISSION_HARD_DENIED;
        }
        if let Some(next) = &source.next {
            return self.checker_check_permission(
                permission,
                next,
                message,
                for_data_delivery,
                start_data_delivery,
                from_datasource,
                attributed_op,
            );
        }
        PERMISSION_GRANTED
    }

    fn checker_check_app_op_permission(
        &mut self,
        permission: &str,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        from_datasource: bool,
    ) -> i32 {
        let op = self.appops.table().permission_to_op_code(permission);
        if op < 0 {
            return PERMISSION_HARD_DENIED;
        }
        let mut current = source.clone();
        let mut next: Option<AttributionSource> = None;
        loop {
            let skip_current_checks = from_datasource || next.is_some();
            next = current.next.as_deref().cloned();
            if !(from_datasource && current == *source)
                && next.is_some()
                && !current.is_trusted(&self.perms)
            {
                return PERMISSION_HARD_DENIED;
            }
            let single_receiver_from_datasource = from_datasource
                && current == *source
                && next.as_ref().is_some_and(|n| n.next.is_none());
            let self_access = single_receiver_from_datasource || next.is_none();
            let op_mode = self.perform_op_transaction(
                source.token.unwrap_or(0),
                op,
                &current,
                message,
                for_data_delivery,
                false,
                skip_current_checks,
                self_access,
                single_receiver_from_datasource,
                OP_NONE,
                ATTRIBUTION_FLAGS_NONE,
                ATTRIBUTION_FLAGS_NONE,
                ATTRIBUTION_CHAIN_ID_NONE,
            );
            match op_mode {
                MODE_IGNORED | MODE_ERRORED => return PERMISSION_HARD_DENIED,
                MODE_DEFAULT => {
                    if !skip_current_checks && !self.checker_has_permission(permission, source) {
                        return PERMISSION_HARD_DENIED;
                    }
                    if let Some(n) = &next {
                        if !self.checker_has_permission(permission, n) {
                            return PERMISSION_HARD_DENIED;
                        }
                    }
                }
                _ => {}
            }
            match &next {
                Some(n) if n.next.is_some() => current = n.clone(),
                _ => return PERMISSION_GRANTED,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn checker_check_runtime_permission(
        &mut self,
        permission: &str,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
        from_datasource: bool,
        attributed_op: i32,
    ) -> i32 {
        let op = self.appops.table().permission_to_op_code(permission);
        let chain_id = self.next_chain_id(start_data_delivery, source);
        let has_chain = chain_id != ATTRIBUTION_CHAIN_ID_NONE;
        let mut current = source.clone();
        let mut next: Option<AttributionSource> = None;
        let mut prev: Option<AttributionSource> = None;
        let is_chain_start_trusted =
            !has_chain || self.checker_has_permission(UPDATE_APP_OPS_STATS, &current);
        loop {
            let skip_current_checks = from_datasource || next.is_some();
            next = current.next.as_deref().cloned();
            let is_datasource = from_datasource && current == *source;
            if !is_datasource && next.is_some() && !current.is_trusted(&self.perms) {
                return PERMISSION_HARD_DENIED;
            }
            if !skip_current_checks && !self.checker_has_permission(permission, &current) {
                return PERMISSION_HARD_DENIED;
            }
            if let Some(n) = &next {
                if !self.checker_has_permission(permission, n) {
                    return PERMISSION_HARD_DENIED;
                }
            }
            if op < 0 {
                match &next {
                    None => return PERMISSION_GRANTED,
                    Some(n) => {
                        current = n.clone();
                        continue;
                    }
                }
            }
            let single_receiver_from_datasource = from_datasource
                && current == *source
                && next.as_ref().is_some_and(|n| n.next.is_none());
            let self_access = single_receiver_from_datasource || next.is_none();
            let is_link_trusted = is_chain_start_trusted
                && (current.is_trusted(&self.perms) || current == *source)
                && next.as_ref().is_none_or(|n| n.is_trusted(&self.perms));
            let proxy_attribution_flags = if !skip_current_checks && has_chain {
                resolve_attribution_flags(
                    source,
                    Some(&current),
                    from_datasource,
                    start_data_delivery,
                    self_access,
                    is_link_trusted,
                    true,
                )
            } else {
                ATTRIBUTION_FLAGS_NONE
            };
            let proxied_attribution_flags = if has_chain {
                resolve_attribution_flags(
                    source,
                    next.as_ref(),
                    from_datasource,
                    start_data_delivery,
                    self_access,
                    is_link_trusted,
                    false,
                )
            } else {
                ATTRIBUTION_FLAGS_NONE
            };
            let op_mode = self.perform_op_transaction(
                source.token.unwrap_or(0),
                op,
                &current,
                message,
                for_data_delivery,
                start_data_delivery,
                skip_current_checks,
                self_access,
                single_receiver_from_datasource,
                attributed_op,
                proxy_attribution_flags,
                proxied_attribution_flags,
                chain_id,
            );
            if start_data_delivery && op_mode != MODE_ALLOWED {
                // finish what the previous links of this chain already started
                if let Some(p) = &prev {
                    let mut cut = p.clone();
                    if let Some(n) = cut.next.as_mut() {
                        n.next = None;
                    }
                    self.permission_checker_finish_data_delivery(
                        attributed_op,
                        &cut,
                        from_datasource,
                    );
                }
            }
            match op_mode {
                MODE_ERRORED => return PERMISSION_HARD_DENIED,
                MODE_IGNORED => return PERMISSION_SOFT_DENIED,
                _ => {}
            }
            if start_data_delivery {
                if let Some(t) = current.token {
                    self.checker.running.insert(
                        t,
                        RunningAttribution {
                            op,
                            source: current.clone(),
                            from_datasource,
                        },
                    );
                }
            }
            match &next {
                Some(n) if n.next.is_some() => {
                    prev = Some(current.clone());
                    current = n.clone();
                }
                _ => return PERMISSION_GRANTED,
            }
        }
    }

    /// `IPermissionChecker.checkOp`.
    pub fn permission_checker_check_op(
        &mut self,
        op: i32,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
    ) -> i32 {
        let result =
            self.checker_check_op(op, source, message, for_data_delivery, start_data_delivery);
        if result != PERMISSION_GRANTED && start_data_delivery {
            self.permission_checker_finish_data_delivery(op, source, false);
        }
        result
    }

    fn checker_check_op(
        &mut self,
        op: i32,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
    ) -> i32 {
        if op < 0 || source.package_name.is_none() {
            return PERMISSION_HARD_DENIED;
        }
        let chain_id = self.next_chain_id(start_data_delivery, source);
        let has_chain = chain_id != ATTRIBUTION_CHAIN_ID_NONE;
        let mut current = source.clone();
        let mut next: Option<AttributionSource> = None;
        let is_chain_start_trusted =
            !has_chain || self.checker_has_permission(UPDATE_APP_OPS_STATS, &current);
        loop {
            let skip_current_checks = next.is_some();
            next = current.next.as_deref().cloned();
            if next.is_some() && !current.is_trusted(&self.perms) {
                return PERMISSION_HARD_DENIED;
            }
            let self_access = next.is_none();
            let is_link_trusted = is_chain_start_trusted
                && (current.is_trusted(&self.perms) || current == *source)
                && next.as_ref().is_none_or(|n| n.is_trusted(&self.perms));
            let proxy_flags = if !skip_current_checks && has_chain {
                resolve_attribution_flags(
                    source,
                    Some(&current),
                    false,
                    start_data_delivery,
                    self_access,
                    is_link_trusted,
                    true,
                )
            } else {
                ATTRIBUTION_FLAGS_NONE
            };
            let proxied_flags = if has_chain {
                resolve_attribution_flags(
                    source,
                    next.as_ref(),
                    false,
                    start_data_delivery,
                    self_access,
                    is_link_trusted,
                    false,
                )
            } else {
                ATTRIBUTION_FLAGS_NONE
            };
            let mode = self.perform_op_transaction(
                current.token.unwrap_or(0),
                op,
                &current,
                message,
                for_data_delivery,
                start_data_delivery,
                skip_current_checks,
                self_access,
                false,
                OP_NONE,
                proxy_flags,
                proxied_flags,
                chain_id,
            );
            match mode {
                MODE_ERRORED => return PERMISSION_HARD_DENIED,
                MODE_IGNORED => return PERMISSION_SOFT_DENIED,
                _ => {}
            }
            match &next {
                Some(n) if n.next.is_some() => current = n.clone(),
                _ => return PERMISSION_GRANTED,
            }
        }
    }

    /// `IPermissionChecker.finishDataDelivery(op, source, fromDatasource)`.
    pub fn permission_checker_finish_data_delivery(
        &mut self,
        op: i32,
        source: &AttributionSource,
        from_datasource: bool,
    ) {
        if op == OP_NONE {
            return;
        }
        let sys = self.sys();
        let mut current = source.clone();
        let mut next: Option<AttributionSource> = None;
        loop {
            let skip_current_finish = from_datasource || next.is_some();
            next = current.next.as_deref().cloned();
            if !(from_datasource && current == *source)
                && next.is_some()
                && !current.is_trusted(&self.perms)
            {
                return;
            }
            let single_receiver_from_datasource = from_datasource
                && current == *source
                && next.as_ref().is_some_and(|n| n.next.is_none());
            let self_access = single_receiver_from_datasource || next.is_none();
            let accessor = if !single_receiver_from_datasource {
                current.clone()
            } else {
                next.clone().unwrap()
            };
            let client = ClientId(source.token.unwrap_or(0));
            if self_access {
                let Some(pkg) = self.resolve_source_package(&accessor) else {
                    return;
                };
                let _ = self.appops.finish_operation(
                    &self.perms,
                    sys,
                    client,
                    op,
                    accessor.uid,
                    Some(&pkg),
                    accessor.attribution_tag.as_deref(),
                );
            } else {
                let resolved = self.resolve_source(&accessor);
                if resolved.package_name.is_none() {
                    return;
                }
                let _ = self.appops.finish_proxy_operation(
                    &self.perms,
                    sys,
                    client,
                    op,
                    &resolved,
                    skip_current_finish,
                );
            }
            if let Some(t) = current.token {
                self.checker.running.remove(&t);
            }
            match &next {
                Some(n) if n.next.is_some() => current = n.clone(),
                _ => {
                    if let Some(n) = &next {
                        if let Some(t) = n.token {
                            self.checker.running.remove(&t);
                        }
                    }
                    return;
                }
            }
        }
    }

    /// The token holder of a started data delivery died: finish it (`RegisteredAttribution` death recipient).
    pub fn permission_checker_token_died(&mut self, token: u64) {
        if let Some(r) = self.checker.running.remove(&token) {
            self.permission_checker_finish_data_delivery(r.op, &r.source, r.from_datasource);
        }
        self.appops.client_token_died(ClientId(token));
    }

    /// Number of data deliveries currently registered as running (tests / dump).
    pub fn permission_checker_running_count(&self) -> usize {
        self.checker.running.len()
    }

    /// `performOpTransaction`.
    #[allow(clippy::too_many_arguments)]
    fn perform_op_transaction(
        &mut self,
        chain_start_token: u64,
        op: i32,
        source: &AttributionSource,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
        skip_proxy_operation: bool,
        self_access: bool,
        single_receiver_from_datasource: bool,
        attributed_op: i32,
        proxy_attribution_flags: i32,
        proxied_attribution_flags: i32,
        attribution_chain_id: i32,
    ) -> i32 {
        let sys = self.sys();
        let accessor = if !single_receiver_from_datasource {
            source.clone()
        } else {
            source
                .next
                .as_deref()
                .cloned()
                .unwrap_or_else(|| source.clone())
        };
        if !for_data_delivery {
            let Some(pkg) = self.resolve_source_package(&accessor) else {
                return MODE_ERRORED;
            };
            let resolved = accessor.with_package_name(&pkg);
            let op_mode = if skip_proxy_operation && !single_receiver_from_datasource {
                MODE_ALLOWED
            } else {
                self.unsafe_check_op_raw(op, &resolved)
            };
            if !self_access && op_mode == MODE_ALLOWED {
                if let Some(next) = accessor.next.as_deref() {
                    let Some(np) = self.resolve_source_package(next) else {
                        return MODE_ERRORED;
                    };
                    return self.unsafe_check_op_raw(op, &next.with_package_name(&np));
                }
            }
            return op_mode;
        }
        let resolved = self.resolve_source(&accessor);
        if resolved.package_name.is_none() {
            return MODE_ERRORED;
        }
        let client = ClientId(chain_start_token);
        if start_data_delivery {
            let mut started_op = op;
            let mut checked = MODE_ALLOWED;
            if attributed_op != OP_NONE && attributed_op != op {
                checked = self.check_op_no_throw(op, &resolved);
                if checked == MODE_ERRORED {
                    return checked;
                }
                started_op = attributed_op;
            }
            let started = if self_access {
                self.appops
                    .start_operation(
                        &self.perms,
                        sys,
                        client,
                        started_op,
                        resolved.uid,
                        resolved.package_name.as_deref(),
                        resolved.attribution_tag.as_deref(),
                        false,
                        false,
                        message,
                        ATTRIBUTION_FLAGS_NONE,
                        attribution_chain_id,
                    )
                    .map(|r| r.op_mode)
                    .unwrap_or(MODE_ERRORED)
            } else {
                self.appops
                    .start_proxy_operation(
                        &self.perms,
                        sys,
                        client,
                        started_op,
                        &resolved,
                        false,
                        false,
                        message,
                        skip_proxy_operation,
                        proxy_attribution_flags,
                        proxied_attribution_flags,
                        attribution_chain_id,
                    )
                    .map(|r| r.op_mode)
                    .unwrap_or(MODE_ERRORED)
            };
            return checked.max(started);
        }
        // note
        let mut noted_op = op;
        let mut checked = MODE_ALLOWED;
        if attributed_op != OP_NONE && attributed_op != op {
            checked = self.check_op_no_throw(op, &resolved);
            if checked == MODE_ERRORED {
                return checked;
            }
            noted_op = attributed_op;
        }
        let noted = if self_access {
            self.appops
                .note_operation(
                    &self.perms,
                    sys,
                    noted_op,
                    resolved.uid,
                    resolved.package_name.as_deref(),
                    resolved.attribution_tag.as_deref(),
                    false,
                    message,
                    1,
                )
                .map(|r| r.op_mode)
                .unwrap_or(MODE_ERRORED)
        } else {
            self.appops
                .note_proxy_operation(
                    &self.perms,
                    sys,
                    noted_op,
                    &resolved,
                    false,
                    message,
                    skip_proxy_operation,
                )
                .map(|r| r.op_mode)
                .unwrap_or(MODE_ERRORED)
        };
        checked.max(noted)
    }

    fn unsafe_check_op_raw(&self, op: i32, s: &AttributionSource) -> i32 {
        self.appops
            .check_operation(
                &self.perms,
                self.sys(),
                op,
                s.uid,
                s.package_name.as_deref(),
                s.attribution_tag.as_deref(),
                true,
            )
            .unwrap_or(MODE_ERRORED)
    }

    fn check_op_no_throw(&self, op: i32, s: &AttributionSource) -> i32 {
        self.appops
            .check_operation(
                &self.perms,
                self.sys(),
                op,
                s.uid,
                s.package_name.as_deref(),
                s.attribution_tag.as_deref(),
                false,
            )
            .unwrap_or(MODE_ERRORED)
    }

    /// `PermissionChecker.checkSelfPermissionForPreflight`-style convenience: does `package` (uid) hold the
    /// permission, including its app op and the platform special cases, without recording anything.
    pub fn permission_checker_preflight(
        &mut self,
        permission: &str,
        uid_: i32,
        package: &str,
    ) -> i32 {
        let mut s = AttributionSource::new(uid_, package, None);
        s.pid = -1;
        self.permission_checker_check_permission(permission, &s, None, false, false, false, OP_NONE)
    }
}

/// `resolveAttributionFlags` (proxy / proxied flavours).
fn resolve_attribution_flags(
    chain: &AttributionSource,
    current: Option<&AttributionSource>,
    from_datasource: bool,
    start_data_delivery: bool,
    self_access: bool,
    is_trusted: bool,
    flags_for_proxy: bool,
) -> i32 {
    let Some(current) = current else {
        return ATTRIBUTION_FLAGS_NONE;
    };
    if !start_data_delivery {
        return ATTRIBUTION_FLAGS_NONE;
    }
    let trusted = if is_trusted {
        ATTRIBUTION_FLAG_TRUSTED
    } else {
        ATTRIBUTION_FLAGS_NONE
    };
    if flags_for_proxy {
        if self_access {
            return trusted | ATTRIBUTION_FLAG_ACCESSOR;
        } else if !from_datasource && current == chain {
            return trusted | ATTRIBUTION_FLAG_ACCESSOR;
        }
    } else if self_access {
        return trusted | ATTRIBUTION_FLAG_RECEIVER;
    } else if from_datasource && chain.next.as_deref() == Some(current) {
        return trusted | ATTRIBUTION_FLAG_ACCESSOR;
    } else if current.next.is_none() {
        return trusted | ATTRIBUTION_FLAG_RECEIVER;
    }
    if from_datasource && current == chain {
        return ATTRIBUTION_FLAGS_NONE;
    }
    trusted | ATTRIBUTION_FLAG_INTERMEDIARY
}

#[allow(dead_code)]
fn _platform() -> &'static str {
    PLATFORM_PACKAGE_NAME
}
