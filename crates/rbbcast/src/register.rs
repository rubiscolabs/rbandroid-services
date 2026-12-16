//! `BroadcastController.registerReceiverWithFeature`, `unregisterReceiver`, `unbroadcastIntent`,
//! sticky storage and `UserController.handleIncomingUser`.

use crate::consts::{filter_consts::*, perm, receiver_flags::*, sdk, user::*};
use crate::engine::*;
use crate::host::*;
use crate::intent::Intent;
use crate::types::*;
use std::collections::HashMap;
use std::sync::Arc;

/// Result of a registration: the sticky intent `registerReceiver` returns, plus effects.
pub type Registered = Outcome<Option<Intent>>;

impl Broadcaster {
    /// `UserController.handleIncomingUser(callingPid, callingUid, userId, allowAll, mode, name, pkg)`.
    pub(crate) fn handle_incoming_user(
        &self,
        env: &dyn Env,
        calling_pid: Pid,
        calling_uid: i32,
        user: i32,
        allow_all: bool,
        mode: AllowMode,
        name: &str,
        caller_package: Option<&str>,
    ) -> Result<i32, BcastError> {
        let calling_user = user_id(calling_uid);
        if calling_user == user {
            return Ok(user);
        }
        // unsafeConvertIncomingUser
        let mut target = if user == USER_CURRENT || user == USER_CURRENT_OR_SELF { env.current_user() } else { user };
        if calling_uid != 0 && calling_uid != SYSTEM_UID {
            let allow = if crate::skip::check_component_permission(env, Some(perm::INTERACT_ACROSS_USERS_FULL), calling_pid, calling_uid, -1, true) {
                true
            } else if mode == AllowMode::FullOnly {
                false
            } else {
                crate::skip::check_component_permission(env, Some(perm::INTERACT_ACROSS_USERS), calling_pid, calling_uid, -1, true)
            };
            if !allow {
                if user == USER_CURRENT_OR_SELF {
                    target = calling_user;
                } else {
                    let mut msg = format!("Permission Denial: {}", name);
                    if let Some(p) = caller_package {
                        msg.push_str(&format!(" from {}", p));
                    }
                    msg.push_str(&format!(
                        " asks to run as user {} but is calling from uid {}; this requires {}",
                        user,
                        calling_uid,
                        perm::INTERACT_ACROSS_USERS_FULL
                    ));
                    if mode != AllowMode::FullOnly {
                        msg.push_str(&format!(" or {}", perm::INTERACT_ACROSS_USERS));
                    }
                    return Err(BcastError::Security(msg));
                }
            }
        }
        if !allow_all && (target == USER_ALL || target == USER_CURRENT || target == USER_CURRENT_OR_SELF) {
            return Err(BcastError::IllegalArgument(format!("Call does not support special user #{}", target)));
        }
        Ok(target)
    }

    fn enforce_not_isolated(uid: i32, what: &str) -> Result<(), BcastError> {
        if is_isolated(uid) {
            return Err(BcastError::Security(format!("Isolated process not allowed to call {}", what)));
        }
        Ok(())
    }

    /// `IActivityManager.registerReceiverWithFeature`. Returns the first accessible matching sticky
    /// intent (what `Context.registerReceiver` returns), or None.
    pub fn register_receiver(
        &mut self,
        env: &dyn Env,
        now: u64,
        mut args: RegisterArgs,
    ) -> Result<Registered, BcastError> {
        self.begin(now);
        let Some(&pid) = self.proc_by_thread.get(&args.caller) else {
            // "registerReceiverWithFeature: no app for caller"
            return Ok(Outcome { value: None, effects: Vec::new() });
        };
        let (calling_uid, instant_app, target_sdk, process_name) = {
            let p = &self.procs[&pid];
            if !is_core(p.info.uid) && !p.info.packages.iter().any(|x| x == &args.caller_package) {
                return Err(BcastError::Security(format!(
                    "Given caller package {} is not running in process {}",
                    args.caller_package, p.info.process_name
                )));
            }
            (p.info.uid, p.info.instant_app, p.info.target_sdk, p.info.process_name.clone())
        };
        Self::enforce_not_isolated(calling_uid, "registerReceiver")?;
        let user = self.handle_incoming_user(env, pid, calling_uid, args.user_id, true, AllowMode::FullOnly, "registerReceiver", Some(&args.caller_package))?;

        // Warn if system internals are registering for important broadcasts without also using a
        // priority: they hear it first (priority==0 becomes SYSTEM_HIGH_PRIORITY).
        if is_core(calling_uid) {
            let p = args.filter.priority;
            let system_priority = p >= SYSTEM_HIGH_PRIORITY || p <= SYSTEM_LOW_PRIORITY;
            if !system_priority {
                for a in args.filter.actions() {
                    if a.starts_with("android.intent.action.USER_")
                        || a.starts_with("android.intent.action.PACKAGE_")
                        || a.starts_with("android.intent.action.UID_")
                        || a.starts_with("android.intent.action.EXTERNAL_")
                        || a.starts_with("android.bluetooth.")
                        || a == crate::consts::actions::SHUTDOWN
                    {
                        if p == 0 {
                            args.filter.priority = SYSTEM_HIGH_PRIORITY;
                        }
                        break;
                    }
                }
            }
        }

        // Collect stickies of users and check if the filter is only for protected broadcasts
        let mut sticky_candidates: Vec<Sticky> = Vec::new();
        let mut only_protected = true;
        let actions: Vec<Option<String>> = if args.filter.actions().is_empty() {
            vec![None]
        } else {
            args.filter.actions().iter().map(|a| Some(a.clone())).collect()
        };
        for a in &actions {
            if let Some(act) = a {
                for u in [USER_ALL, user_id(calling_uid)] {
                    if let Some(m) = self.stickies.get(&u) {
                        if let Some(list) = m.get(act) {
                            sticky_candidates.extend(list.iter().cloned());
                        }
                    }
                }
            }
            if only_protected {
                only_protected &= match a {
                    Some(act) => env.is_protected_broadcast(act),
                    None => false,
                };
            }
        }

        // RECEIVER_EXPORTED / RECEIVER_NOT_EXPORTED rules
        let explicit = args.flags & (RECEIVER_EXPORTED | RECEIVER_NOT_EXPORTED) != 0;
        if args.flags & RECEIVER_EXPORTED != 0 && args.flags & RECEIVER_NOT_EXPORTED != 0 {
            return Err(BcastError::IllegalArgument(
                "Receiver can't specify both RECEIVER_EXPORTED and RECEIVER_NOT_EXPORTED flag".into(),
            ));
        }
        // DYNAMIC_RECEIVER_EXPLICIT_EXPORT_REQUIRED: @EnabledSince(UPSIDE_DOWN_CAKE)
        let require_explicit = target_sdk >= sdk::UPSIDE_DOWN_CAKE;
        if args.flags & RECEIVER_VISIBLE_TO_INSTANT_APPS != 0
            && args.flags & RECEIVER_NOT_EXPORTED != 0
            && require_explicit
        {
            return Err(BcastError::IllegalArgument(
                "Receiver can't specify both RECEIVER_VISIBLE_TO_INSTANT_APPS and RECEIVER_NOT_EXPORTED flag".into(),
            ));
        }
        let mut flags = args.flags;
        if !only_protected {
            if args.receiver.is_none() && !explicit {
                flags |= RECEIVER_EXPORTED;
            } else if require_explicit && !explicit {
                return Err(BcastError::Security(format!(
                    "{}: One of RECEIVER_EXPORTED or RECEIVER_NOT_EXPORTED should be specified when a receiver isn't being registered exclusively for system broadcasts",
                    args.caller_package
                )));
            } else if !require_explicit && flags & RECEIVER_NOT_EXPORTED == 0 {
                flags |= RECEIVER_EXPORTED;
            }
        } else if flags & RECEIVER_NOT_EXPORTED == 0 {
            flags |= RECEIVER_EXPORTED;
        }
        let exported = flags & RECEIVER_EXPORTED != 0;

        // Look for matching sticky broadcasts
        let mut all_sticky: Vec<Sticky> = Vec::new();
        for s in sticky_candidates {
            if instant_app && s.intent.flags & crate::consts::flags::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS == 0 {
                continue;
            }
            let m = args.filter.match_parts(
                s.intent.action.as_deref(),
                s.resolved_type.as_deref(),
                s.intent.scheme(),
                s.intent.data.as_ref(),
                &s.intent.categories,
            );
            if m >= 0 {
                all_sticky.push(s);
            }
        }
        // The first sticky in the list is returned directly back to the client.
        let mut sticky_ret: Option<Intent> = all_sticky.first().map(|s| s.intent.clone());
        let Some(receiver) = args.receiver else {
            return Ok(Outcome { value: sticky_ret, effects: Vec::new() });
        };

        // ReceiverList lookup / creation
        if let Some(rl) = self.receiver_lists.get(&receiver) {
            if rl.uid != calling_uid {
                return Err(BcastError::IllegalArgument(format!(
                    "Receiver requested to register for uid {} was previously registered for uid {} callerPackage is {}",
                    calling_uid, rl.uid, args.caller_package
                )));
            } else if rl.pid != pid {
                return Err(BcastError::IllegalArgument(format!(
                    "Receiver requested to register for pid {} was previously registered for pid {} callerPackage is {}",
                    pid, rl.pid, args.caller_package
                )));
            } else if rl.user_id != user {
                return Err(BcastError::IllegalArgument(format!(
                    "Receiver requested to register for user {} was previously registered for user {} callerPackage is {}",
                    user, rl.user_id, args.caller_package
                )));
            }
        } else {
            let total = self.procs[&pid].receiver_lists.len();
            if total >= self.cfg.max_receivers_per_app {
                return Err(BcastError::IllegalState(format!(
                    "Too many receivers, total of {}, registered for pid: {}, callerPackage: {}",
                    total, pid, args.caller_package
                )));
            }
            self.receiver_lists.insert(receiver, ReceiverList { pid, uid: calling_uid, user_id: user, filters: Vec::new() });
            self.procs.get_mut(&pid).unwrap().receiver_lists.insert(receiver);
        }

        let seq = self.next_seq;
        self.next_seq += 1;
        let dup = self.receiver_lists[&receiver].filters.iter().any(|f| f.filter.filter_equals(&args.filter));
        let bf = Arc::new(RegFilter {
            seq,
            receiver,
            pid,
            uid: calling_uid,
            owning_user_id: user,
            process_name,
            package: args.caller_package.clone(),
            feature: args.feature.clone(),
            receiver_id: args.receiver_id.clone(),
            required_permission: args.permission.clone(),
            exported,
            instant_app,
            visible_to_instant_app: args.flags & RECEIVER_VISIBLE_TO_INSTANT_APPS != 0,
            filter: args.filter.clone(),
        });
        if !dup {
            self.receiver_lists.get_mut(&receiver).unwrap().filters.push(bf.clone());
            self.reg_all.insert(seq, bf.clone());
            for a in bf.filter.actions() {
                self.reg_by_action.entry(a.clone()).or_default().insert(seq, bf.clone());
            }
        }

        // Enqueue broadcasts for all existing stickies that match this filter.
        if !all_sticky.is_empty() {
            sticky_ret = None;
            for s in all_sticky {
                if sticky_ret.is_none()
                    && (exported
                        || s.original_calling_uid == calling_uid
                        || can_access_unexported(s.original_calling_uid))
                {
                    sticky_ret = Some(s.intent.clone());
                }
                let rec = self.make_record_for_sticky(&s, &bf);
                self.enqueue_broadcast(env, rec);
            }
        }
        let effects = self.finish(env);
        Ok(Outcome { value: sticky_ret, effects })
    }

    fn make_record_for_sticky(&mut self, s: &Sticky, bf: &Arc<RegFilter>) -> RecRef {
        use crate::consts::options::*;
        let mut opts = BroadcastOptions::default();
        opts.deferral_policy = if s.defer_until_active { DEFERRAL_POLICY_UNTIL_ACTIVE } else { DEFERRAL_POLICY_NONE };
        let receivers = vec![Target::Reg(bf.clone())];
        let id = self.next_broadcast_id;
        self.next_broadcast_id += 1;
        let blocked = calculate_blocked_until_beyond(&receivers, false);
        let prioritized = is_prioritized(&blocked, false);
        let urgent = crate::send::calculate_urgent(&s.intent, Some(&opts));
        let defer = crate::send::calculate_defer_until_active(&self.cfg, -1, Some(&opts), false, false, urgent);
        let n = receivers.len();
        Arc::new(Locked::new(Record {
            id,
            intent: s.intent.clone(),
            resolved_type: s.resolved_type.clone(),
            caller_pid: -1,
            caller_uid: -1,
            caller_package: None,
            caller_instant_app: false,
            caller_instrumented: false,
            caller_target_sdk: sdk::CUR_DEVELOPMENT,
            real_calling_uid: -1,
            required_permissions: Vec::new(),
            excluded_permissions: Vec::new(),
            excluded_packages: Vec::new(),
            app_op: -1,
            options: Some(opts),
            receivers,
            delivery: vec![Delivery::Pending; n],
            blocked_until_beyond: blocked,
            result_to: None,
            result_code: 0,
            result_data: None,
            result_extras: None,
            result_abort: false,
            ordered: false,
            sticky: true,
            initial_sticky: true,
            prioritized,
            urgent,
            defer_until_active: defer,
            user_id: -1,
            original_sticky_calling_uid: s.original_calling_uid,
            timeout_exempt: false,
            beyond_count: 0,
            terminal_count: 0,
            enqueue_time: 0,
            dispatch_time: 0,
            anr_count: 0,
            completed: false,
        }))
    }

    /// Removes a receiver list and all its filters from the indexes.
    pub(crate) fn remove_receiver_list(&mut self, receiver: BinderId) {
        if let Some(rl) = self.receiver_lists.remove(&receiver) {
            for f in rl.filters {
                self.reg_all.remove(&f.seq);
                for a in f.filter.actions() {
                    if let Some(b) = self.reg_by_action.get_mut(a) {
                        b.remove(&f.seq);
                        if b.is_empty() {
                            self.reg_by_action.remove(a);
                        }
                    }
                }
            }
            if let Some(p) = self.procs.get_mut(&rl.pid) {
                p.receiver_lists.remove(&receiver);
            }
        }
    }

    /// `IActivityManager.unregisterReceiver`. As in the modern queue, deliveries already queued for
    /// the receiver are still dispatched (the app ignores them: `ReceiverDispatcher.mForgotten`).
    pub fn unregister_receiver(&mut self, env: &dyn Env, now: u64, receiver: BinderId) -> Vec<Effect> {
        self.begin(now);
        self.remove_receiver_list(receiver);
        self.finish(env)
    }

    /// `IActivityManager.getRegisteredIntentFilters`.
    pub fn registered_intent_filters(&self, receiver: BinderId) -> Option<Vec<crate::filter::Filter>> {
        self.receiver_lists.get(&receiver).map(|rl| rl.filters.iter().map(|f| f.filter.clone()).collect())
    }

    /// Number of registered receivers (receiver lists).
    pub fn registered_receiver_count(&self) -> usize {
        self.receiver_lists.len()
    }

    /// `IActivityManager.unbroadcastIntent` (`Context.removeStickyBroadcast`).
    pub fn unbroadcast_intent(
        &mut self,
        env: &dyn Env,
        calling_pid: Pid,
        calling_uid: i32,
        intent: &Intent,
        resolved_type: Option<&str>,
        user: i32,
    ) -> Result<(), BcastError> {
        let user = self.handle_incoming_user(env, calling_pid, calling_uid, user, true, AllowMode::NonFull, "removeStickyBroadcast", None)?;
        if !crate::skip::check_component_permission(env, Some(perm::BROADCAST_STICKY), calling_pid, calling_uid, -1, true) {
            return Err(BcastError::Security(format!(
                "Permission Denial: unbroadcastIntent() from pid={}, uid={} requires {}",
                calling_pid, calling_uid, perm::BROADCAST_STICKY
            )));
        }
        let Some(action) = intent.action.clone() else { return Ok(()) };
        let mut remove_user = false;
        if let Some(m) = self.stickies.get_mut(&user) {
            if let Some(list) = m.get_mut(&action) {
                if let Some(i) = list
                    .iter()
                    .position(|s| intent.filter_equals(&s.intent, resolved_type, s.resolved_type.as_deref()))
                {
                    list.remove(i);
                }
                if list.is_empty() {
                    m.remove(&action);
                }
            }
            remove_user = m.is_empty();
        }
        if remove_user {
            self.stickies.remove(&user);
        }
        Ok(())
    }

    /// `removeStickyBroadcasts(userId)` (user removed/stopped).
    pub fn remove_sticky_broadcasts_for_user(&mut self, user: UserId) {
        self.stickies.remove(&user);
    }

    /// The sticky intents currently stored for `action` and `user` (`getStickyBroadcastsForTest`).
    pub fn sticky_broadcasts(&self, action: &str, user: UserId) -> Vec<Intent> {
        self.stickies
            .get(&user)
            .and_then(|m| m.get(action))
            .map(|l| l.iter().map(|s| s.intent.clone()).collect())
            .unwrap_or_default()
    }

    /// Stores `intent` as sticky for `user` (replacing a `filterEquals` one).
    pub(crate) fn store_sticky(
        &mut self,
        intent: &Intent,
        resolved_type: Option<&str>,
        user: i32,
        defer_until_active: bool,
        calling_uid: i32,
    ) -> Result<(), BcastError> {
        let action = intent.action.clone().unwrap_or_default();
        if user != USER_ALL {
            // make sure it doesn't conflict with an existing broadcast to all users
            if let Some(m) = self.stickies.get(&USER_ALL) {
                if let Some(list) = m.get(&action) {
                    if list.iter().any(|s| intent.filter_equals(&s.intent, resolved_type, s.resolved_type.as_deref())) {
                        return Err(BcastError::IllegalArgument(format!(
                            "Sticky broadcast {} for user {} conflicts with existing global broadcast",
                            action, user
                        )));
                    }
                }
            }
        }
        let map: &mut HashMap<String, Vec<Sticky>> = self.stickies.entry(user).or_default();
        let list = map.entry(action).or_default();
        let new = Sticky {
            intent: intent.clone(),
            resolved_type: resolved_type.map(|s| s.to_string()),
            defer_until_active,
            original_calling_uid: calling_uid,
        };
        if let Some(i) = list
            .iter()
            .position(|s| intent.filter_equals(&s.intent, resolved_type, s.resolved_type.as_deref()))
        {
            list[i] = new;
        } else {
            list.push(new);
        }
        Ok(())
    }
}
