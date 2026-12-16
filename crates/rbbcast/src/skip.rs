//! `BroadcastSkipPolicy`: whether a broadcast may be delivered to a given receiver, decided at
//! enqueue time (`preflight`, appops are only checked) and again right before delivery (appops are
//! noted). Returns the human-readable reason when it must be skipped.

use crate::consts::{flags::*, user::*};
use crate::engine::*;
use crate::host::*;
use crate::intent::Intent;

const OP_NONE: i32 = -1;

/// `ActivityManager.checkComponentPermission(permission, uid, owningUid, exported)` with the
/// permission lookup delegated to the host.
pub(crate) fn check_component_permission(
    env: &dyn Env,
    permission: Option<&str>,
    pid: Pid,
    uid: i32,
    owning_uid: i32,
    exported: bool,
) -> bool {
    if can_access_unexported(uid) {
        return true;
    }
    if is_isolated(uid) {
        return false;
    }
    if owning_uid >= 0 && is_same_app(uid, owning_uid) {
        return true;
    }
    if !exported {
        return false;
    }
    match permission {
        None => true,
        Some(p) => uid >= 0 && env.check_permission(p, pid, uid),
    }
}

/// `BroadcastSkipPolicy.disallowBackgroundStart`.
pub(crate) fn disallow_background_start(env: &dyn Env, intent: &Intent, required: &[String]) -> bool {
    if intent.flags & FLAG_RECEIVER_EXCLUDE_BACKGROUND != 0 {
        return true;
    }
    intent.component.is_none()
        && intent.package.is_none()
        && intent.flags & FLAG_RECEIVER_INCLUDE_BACKGROUND == 0
        && !is_signature_perms(env, required)
}

/// `isSignaturePerm`: a non-empty list of signature-only permissions. (Java also returns true for a
/// non-null empty array; the core treats an empty list like null.)
fn is_signature_perms(env: &dyn Env, perms: &[String]) -> bool {
    !perms.is_empty() && perms.iter().all(|p| env.is_signature_permission(p))
}

#[derive(PartialEq, Eq)]
enum StartMode {
    Normal,
    Delayed,
    Disabled,
}

/// `getAppStartModeLOSP(uid, pkg, targetSdk, -1, alwaysRestrict=true, ...)`.
fn app_start_mode(env: &dyn Env, uid: i32, pkg: &str, target_sdk: i32, instant: bool) -> StartMode {
    if env.is_uid_exempt_from_background_check(uid) {
        return StartMode::Normal;
    }
    if instant {
        // We are hard-core about ephemeral apps not running in the background.
        return StartMode::Disabled;
    }
    if target_sdk >= crate::consts::sdk::O {
        // Apps that target O+ are always subject to background check
        return StartMode::Delayed;
    }
    match env.run_in_background_mode(uid, pkg) {
        OpMode::Allowed => StartMode::Normal,
        _ => StartMode::Delayed,
    }
}

impl Broadcaster {
    /// Queue-level decision before delivering the active broadcast (`shouldSkipReceiver`).
    pub(crate) fn should_skip_receiver(&self, env: &dyn Env, q: usize, rec: &RecRef, idx: usize) -> Option<String> {
        let (old, target) = {
            let r = rec.borrow();
            (r.delivery[idx], r.receivers[idx].clone())
        };
        if old.is_terminal() {
            return Some("already terminal state".into());
        }
        let app = self.queue(q).app.and_then(|p| self.procs.get(&p));
        if let Some(a) = app {
            if a.state.in_full_backup {
                return Some("isInFullBackup".into());
            }
        }
        if let Some(reason) = self.should_skip(env, rec, idx, false) {
            return Some(reason);
        }
        if let Target::Reg(f) = &target {
            match app {
                Some(a) if a.info.pid == f.pid => {}
                _ => return Some("BroadcastFilter for mismatched PID".into()),
            }
        }
        None
    }

    /// `BroadcastSkipPolicy.shouldSkipMessage` / `shouldSkipAtEnqueueMessage`.
    pub(crate) fn should_skip(&self, env: &dyn Env, rec: &RecRef, idx: usize, preflight: bool) -> Option<String> {
        let r = rec.borrow();
        match &r.receivers[idx] {
            Target::Man { info, .. } => self.skip_manifest(env, &r, info, preflight),
            Target::Reg(f) => self.skip_registered(env, &r, f, preflight),
        }
    }

    fn describe(r: &Record, to: &str) -> String {
        format!(
            "{} from {} (pid={}, uid={}) to {}",
            r.intent.action.as_deref().unwrap_or("<null>"),
            r.caller_package.as_deref().unwrap_or("<null>"),
            r.caller_pid,
            r.caller_uid,
            to
        )
    }

    fn skip_manifest(&self, env: &dyn Env, r: &Record, info: &ReceiverInfo, preflight: bool) -> Option<String> {
        let comp = info.component.flatten_short();
        let desc = Self::describe(r, &comp);
        if let Some(o) = &r.options {
            if info.target_sdk < o.min_manifest_receiver_api_level || info.target_sdk > o.max_manifest_receiver_api_level {
                return Some(format!(
                    "Target SDK mismatch: receiver {} targets {} but delivery restricted to [{}, {}] broadcasting {}",
                    comp, info.target_sdk, o.min_manifest_receiver_api_level, o.max_manifest_receiver_api_level, desc
                ));
            }
        }
        if !env.association_allowed(r.caller_package.as_deref(), r.caller_uid, &info.component.package, info.uid) {
            return Some(format!("Association not allowed: broadcasting {}", desc));
        }
        if !env.firewall_allows(&r.intent, r.caller_uid, r.caller_pid, info.uid) {
            return Some(format!("Firewall blocked: broadcasting {}", desc));
        }
        let granted = check_component_permission(env, info.permission.as_deref(), r.caller_pid, r.caller_uid, info.uid, info.exported);
        if !granted {
            return Some(if !info.exported {
                format!("Permission Denial: broadcasting {} is not exported from uid {}", desc, info.uid)
            } else {
                format!("Permission Denial: broadcasting {} requires {}", desc, info.permission.as_deref().unwrap_or(""))
            });
        } else if let Some(perm) = info.permission.as_deref() {
            if let Some(op) = env.permission_to_op(perm) {
                let mode = if preflight {
                    env.check_op(op, r.caller_uid, r.caller_package.as_deref().unwrap_or(""), None)
                } else {
                    env.note_op(
                        op,
                        r.caller_uid,
                        r.caller_package.as_deref().unwrap_or(""),
                        None,
                        &format!("Broadcast delivered to {}", info.component.class),
                    )
                };
                if mode != OpMode::Allowed {
                    return Some(format!("Appop Denial: broadcasting {} requires appop {}", desc, op));
                }
            }
        }
        if info.single_user && !env.check_permission(crate::consts::perm::INTERACT_ACROSS_USERS, -1, info.uid) {
            return Some(format!(
                "Permission Denial: Receiver {} requests FLAG_SINGLE_USER, but app does not hold {}",
                comp,
                crate::consts::perm::INTERACT_ACROSS_USERS
            ));
        }
        if info.instant_app && r.caller_uid != info.uid {
            return Some(format!(
                "Instant App Denial: receiving {} to {} due to sender {} (uid {}) Instant Apps do not support manifest receivers",
                r.intent.action.as_deref().unwrap_or(""),
                comp,
                r.caller_package.as_deref().unwrap_or(""),
                r.caller_uid
            ));
        }
        if r.caller_instant_app && !info.visible_to_instant_app && r.caller_uid != info.uid {
            return Some(format!(
                "Instant App Denial: receiving {} to {} requires receiver have visibleToInstantApps set due to sender {} (uid {})",
                r.intent.action.as_deref().unwrap_or(""),
                comp,
                r.caller_package.as_deref().unwrap_or(""),
                r.caller_uid
            ));
        }
        // crashing target process
        if let Some(pid) = self.proc_by_name.get(&(info.process_name.clone(), info.uid)) {
            if self.procs.get(pid).map(|p| p.state.crashing).unwrap_or(false) {
                return Some(format!("Skipping deliver ordered {} to {}: process crashing", desc, info.process_name));
            }
        }
        let user = user_id(info.uid);
        let pstate = env.package_state(&info.component.package, user);
        match &pstate {
            Some(ps) if ps.available => {}
            _ => {
                return Some(format!(
                    "Skipping delivery to {} / {} : package no longer available",
                    info.component.package, info.uid
                ))
            }
        }
        if pstate.as_ref().map(|p| p.permissions_review_required).unwrap_or(false) {
            return Some(format!("Skipping delivery: permission review required for {}", desc));
        }
        let mode = app_start_mode(env, info.uid, &info.component.package, info.target_sdk, info.instant_app);
        if mode != StartMode::Normal {
            if mode == StartMode::Disabled {
                return Some(format!(
                    "Background execution disabled: receiving {} to {}",
                    r.intent.action.as_deref().unwrap_or(""),
                    comp
                ));
            } else if disallow_background_start(env, &r.intent, &r.required_permissions) {
                return Some(format!(
                    "Background execution not allowed: receiving {} to {}",
                    r.intent.action.as_deref().unwrap_or(""),
                    comp
                ));
            }
        }
        if r.intent.action.as_deref() != Some(crate::consts::actions::SHUTDOWN) && !env.user_state(user).running {
            return Some(format!(
                "Skipping delivery to {} / {} : user is not running",
                info.component.package, info.uid
            ));
        }
        for ep in &r.excluded_permissions {
            let perm = env.package_has_permission(ep, &info.component.package, user);
            match env.permission_to_op(ep) {
                Some(op) => {
                    if perm && env.check_op(op, info.uid, &info.component.package, None) == OpMode::Allowed {
                        return Some(format!(
                            "Skipping delivery to {} due to excluded permission {}",
                            info.component.package, ep
                        ));
                    }
                }
                None => {
                    if perm {
                        return Some(format!(
                            "Skipping delivery to {} due to excluded permission {}",
                            info.component.package, ep
                        ));
                    }
                }
            }
        }
        if r.excluded_packages.iter().any(|p| p == &info.component.package) {
            return Some(format!(
                "Skipping delivery of excluded package {} to {} excludes package {} due to sender {} (uid {})",
                r.intent.action.as_deref().unwrap_or(""),
                comp,
                info.component.package,
                r.caller_package.as_deref().unwrap_or(""),
                r.caller_uid
            ));
        }
        if info.uid != SYSTEM_UID {
            for rp in &r.required_permissions {
                if !env.has_permission(rp, -1, info.uid, &info.component.package, None, preflight) {
                    return Some(format!(
                        "Permission Denial: receiving {} to {} requires {} due to sender {} (uid {})",
                        r.intent.action.as_deref().unwrap_or(""),
                        comp,
                        rp,
                        r.caller_package.as_deref().unwrap_or(""),
                        r.caller_uid
                    ));
                }
            }
        }
        if r.app_op != OP_NONE && env.is_valid_op(r.app_op) {
            let mode = if preflight {
                env.check_op(r.app_op, info.uid, &info.component.package, None)
            } else {
                env.note_op(
                    r.app_op,
                    info.uid,
                    &info.component.package,
                    None,
                    &format!("Broadcast delivered to {}", info.component.class),
                )
            };
            if mode != OpMode::Allowed {
                return Some(format!(
                    "Skipping delivery to {} due to required appop {}",
                    info.component.package, r.app_op
                ));
            }
        }
        None
    }

    fn skip_registered(&self, env: &dyn Env, r: &Record, f: &RegFilter, preflight: bool) -> Option<String> {
        let desc = format!(
            "{} from {} (pid={}, uid={}) to {} through receiver {:?}",
            r.intent.action.as_deref().unwrap_or("<null>"),
            r.caller_package.as_deref().unwrap_or("<null>"),
            r.caller_pid,
            r.caller_uid,
            f.package,
            f.receiver
        );
        if !env.association_allowed(r.caller_package.as_deref(), r.caller_uid, &f.package, f.uid) {
            return Some(format!("Association not allowed: broadcasting {}", desc));
        }
        if !env.firewall_allows(&r.intent, r.caller_uid, r.caller_pid, f.uid) {
            return Some(format!("Firewall blocked: broadcasting {}", desc));
        }
        // Check that the sender has permission to send to this receiver
        if let Some(rp) = f.required_permission.as_deref() {
            let granted = check_component_permission(env, Some(rp), r.caller_pid, r.caller_uid, -1, true);
            if !granted {
                return Some(format!("Permission Denial: broadcasting {} requires {} due to registered receiver", desc, rp));
            }
            if let Some(op) = env.permission_to_op(rp) {
                let pkg = r.caller_package.as_deref().unwrap_or("");
                let mode = if preflight {
                    env.check_op(op, r.caller_uid, pkg, None)
                } else {
                    env.note_op(op, r.caller_uid, pkg, None, "Broadcast sent to protected receiver")
                };
                if mode != OpMode::Allowed {
                    return Some(format!("Appop Denial: broadcasting {} requires appop {} due to registered receiver", desc, op));
                }
            }
        }
        match self.procs.get(&f.pid) {
            Some(p) if !p.state.killed && !p.state.crashing => {}
            _ => return Some(format!("Skipping deliver {} to receiver list: process gone or crashing", desc)),
        }
        let visible_to_instant = r.intent.flags & FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS != 0;
        if !visible_to_instant && f.instant_app && f.uid != r.caller_uid {
            return Some(format!(
                "Instant App Denial: receiving {} to (pid={}, uid={}) due to sender {} not specifying FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS",
                desc, f.pid, f.uid, r.caller_uid
            ));
        }
        if !f.visible_to_instant_app && r.caller_instant_app && f.uid != r.caller_uid {
            return Some(format!(
                "Instant App Denial: receiving {} requires receiver be visible to instant apps",
                desc
            ));
        }
        // Check that the receiver has the required permission(s) to receive this broadcast.
        for rp in &r.required_permissions {
            if !env.has_permission(rp, f.pid, f.uid, &f.package, f.feature.as_deref(), preflight) {
                return Some(format!(
                    "Permission Denial: receiving {} to (pid={}, uid={}) requires {} due to sender {} (uid {})",
                    desc,
                    f.pid,
                    f.uid,
                    rp,
                    r.caller_package.as_deref().unwrap_or(""),
                    r.caller_uid
                ));
            }
        }
        if r.required_permissions.is_empty()
            && !check_component_permission(env, None, f.pid, f.uid, -1, true)
        {
            return Some(format!("Permission Denial: security check failed when receiving {}", desc));
        }
        // Check that the receiver does *not* have any excluded permissions
        for ep in &r.excluded_permissions {
            let perm = check_component_permission(env, Some(ep), f.pid, f.uid, -1, true);
            match env.permission_to_op(ep) {
                Some(op) => {
                    if perm && env.check_op(op, f.uid, &f.package, None) == OpMode::Allowed {
                        return Some(format!("Appop Denial: receiving {} excludes appop {}", desc, op));
                    }
                }
                None => {
                    if perm {
                        return Some(format!("Permission Denial: receiving {} excludes {}", desc, ep));
                    }
                }
            }
        }
        if r.excluded_packages.iter().any(|p| p == &f.package) {
            return Some(format!("Skipping delivery of excluded package {} excludes package {}", desc, f.package));
        }
        if r.app_op != OP_NONE && env.is_valid_op(r.app_op) {
            let mode = if preflight {
                env.check_op(r.app_op, f.uid, &f.package, f.feature.as_deref())
            } else {
                env.note_op(
                    r.app_op,
                    f.uid,
                    &f.package,
                    f.feature.as_deref(),
                    &format!("Broadcast delivered to registered receiver {:?}", f.receiver_id),
                )
            };
            if mode != OpMode::Allowed {
                return Some(format!("Appop Denial: receiving {} requires appop {}", desc, r.app_op));
            }
        }
        // Ensure that broadcasts are only sent to other apps if they are explicitly marked as
        // exported, or are System level broadcasts. (A sticky send reaches `originalStickyCallingUid`
        // which is -1 for the original send, so sticky broadcasts only reach exported receivers.)
        let original_calling_uid = if r.sticky { r.original_sticky_calling_uid } else { r.caller_uid };
        if !f.exported && !check_component_permission(env, None, r.caller_pid, original_calling_uid, f.uid, f.exported) {
            return Some(format!(
                "Exported Denial: sending {} due to receiver (uid {}) not specifying RECEIVER_EXPORTED",
                desc, f.uid
            ));
        }
        if env
            .package_state(&f.package, f.owning_user_id.max(0))
            .map(|p| p.permissions_review_required)
            .unwrap_or(false)
        {
            return Some(format!("Skipping delivery to {} due to permissions review", f.package));
        }
        None
    }
}
