//! The operations behind the binder methods: arguments already decoded, caller identity passed in. Each one locks the
//! state through [`Core::run`], calls the cores, and returns what the reply needs.

use std::collections::HashSet;

use rbabi_am as am;
use rbabi_am::{ServiceException, StartServiceReturn};
use rbabi_intent::{Bundle, Intent, IntentFilter};
use rbbcast as bc;
use rbbinder::{SpIBinder, Status};
use rbproc as pm;

use crate::convert::*;
use crate::core::*;
use crate::stores::Stores;
use crate::traits::*;

pub type SResult<T> = Result<T, ServiceException>;

pub const USER_ALL: i32 = -1;
pub const USER_CURRENT: i32 = -2;
pub const USER_CURRENT_OR_SELF: i32 = -3;
const FLAG_FROM_BACKGROUND: i32 = 0x4;

fn plain(s: Status) -> ServiceException {
    ServiceException::Plain(s)
}

pub fn perr(e: pm::ProcError) -> ServiceException {
    use pm::ProcError as E;
    match e {
        E::Security(m) => plain(Status::security(m)),
        E::IllegalArgument(m) => plain(Status::illegal_argument(m)),
        E::IllegalState(m) => plain(Status::illegal_state(m)),
        E::NullPointer(m) => plain(Status::null_pointer(m)),
        E::ForegroundServiceStartNotAllowed(m) => {
            ServiceException::Parcelable { class: am::FGS_START_NOT_ALLOWED, message: m }
        }
        E::MissingForegroundServiceType(m) => ServiceException::Parcelable { class: am::MISSING_FGS_TYPE, message: m },
        E::InvalidForegroundServiceType(m) => ServiceException::Parcelable { class: am::INVALID_FGS_TYPE, message: m },
        E::StartForegroundCalledOnStoppedService(m) => {
            ServiceException::Parcelable { class: am::START_FOREGROUND_ON_STOPPED_SERVICE, message: m }
        }
    }
}

pub fn berr(e: bc::BcastError) -> ServiceException {
    match e {
        bc::BcastError::Security(m) => plain(Status::security(m)),
        bc::BcastError::IllegalArgument(m) => plain(Status::illegal_argument(m)),
        bc::BcastError::IllegalState(m) => plain(Status::illegal_state(m)),
    }
}

/// Who is calling (`Binder.getCallingPid/Uid`).
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    pub pid: i32,
    pub uid: i32,
}

/// `bind_service_as_system`: the target process is being started, retry.
pub const BIND_SYSTEM_RETRY: i32 = -2;

fn caller_proc(st: &State, thread: Option<&SpIBinder>) -> Option<pm::ProcId> {
    let key = binder_key(thread?);
    st.pm.process_by_thread(pm::ThreadHandle(key))
}

fn caller_package(st: &State, proc: Option<pm::ProcId>) -> Option<String> {
    st.pm.process(proc?).map(|p| p.info.package_name.clone())
}

impl Core {
    /// `ActivityManager.checkComponentPermission`-like: root/system pass.
    pub fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        uid == 0 || uid == pm::SYSTEM_UID || self.host.perms.check_permission(permission, pid, uid)
    }

    pub fn enforce_permission(&self, permission: &str, who: Caller, what: &str) -> SResult<()> {
        if self.check_permission(permission, who.pid, who.uid) {
            Ok(())
        } else {
            Err(plain(Status::security(format!(
                "Permission Denial: {what} from pid={}, uid={} requires {permission}",
                who.pid, who.uid
            ))))
        }
    }

    /// `UserController.handleIncomingUser` (single started user 0).
    pub fn handle_incoming_user(&self, who: Caller, user: i32, allow_all: bool, name: &str) -> SResult<i32> {
        let own = user_of(who.uid);
        let target = match user {
            USER_CURRENT | USER_CURRENT_OR_SELF => 0,
            USER_ALL => {
                if !allow_all {
                    return Err(plain(Status::illegal_argument(format!("Call does not support special user #{user}"))));
                }
                return Ok(USER_ALL);
            }
            u => u,
        };
        if target == own || who.uid == 0 || who.uid == pm::SYSTEM_UID {
            return Ok(target);
        }
        if self.check_permission("android.permission.INTERACT_ACROSS_USERS_FULL", who.pid, who.uid)
            || self.check_permission("android.permission.INTERACT_ACROSS_USERS", who.pid, who.uid)
            || self.host.perms.can_interact_across_users(who.pid, who.uid)
        {
            return Ok(target);
        }
        Err(plain(Status::security(format!(
            "Permission Denial: {name} asks to run as user {target} but is calling from uid {} ; this requires android.permission.INTERACT_ACROSS_USERS_FULL or android.permission.INTERACT_ACROSS_USERS",
            who.uid
        ))))
    }

    // ================= attach =================

    pub fn attach_application(&self, app: SpIBinder, who: Caller, start_seq: i64) {
        let key = binder_key(&app);
        let outcome = self.run(|st, now, _| {
            st.by_key.insert(key, (app.clone(), who.pid));
            st.threads.insert(key, ThreadEntry { binder: app.clone(), pid: who.pid, death_cookie: None });
            st.pm.attach_application(now, who.pid, who.uid, pm::ThreadHandle(key), start_seq as u64)
        });
        match outcome {
            pm::AttachOutcome::Bound(_) => self.register_thread_death(&app, key),
            pm::AttachOutcome::Dropped => {
                self.run(|st, _, _| {
                    st.threads.remove(&key);
                    st.by_key.remove(&key);
                });
            }
        }
    }

    pub fn finish_attach_application(&self, who: Caller, start_seq: i64) {
        self.run(|st, now, _| st.pm.finish_attach_application(now, who.pid, who.uid, start_seq as u64));
    }

    // ================= services =================

    fn intent_ref(&self, intent: Intent, resolved_type: Option<String>) -> (pm::IntentRef, bool) {
        let key = filter_key(&intent, resolved_type.as_deref());
        let bg = intent.flags & FLAG_FROM_BACKGROUND != 0;
        let h = self.stores.lock().unwrap().add_intent(intent, resolved_type);
        (pm::IntentRef { key, handle: h }, bg)
    }

    pub fn start_service(
        &self,
        caller: Option<&SpIBinder>,
        intent: Intent,
        resolved_type: Option<String>,
        require_foreground: bool,
        calling_package: &str,
        user: i32,
        who: Caller,
    ) -> SResult<StartServiceReturn> {
        self.start_service_as(caller, intent, resolved_type, require_foreground, calling_package, user, who, false)
    }

    fn start_service_as(
        &self,
        caller: Option<&SpIBinder>,
        intent: Intent,
        resolved_type: Option<String>,
        require_foreground: bool,
        calling_package: &str,
        user: i32,
        who: Caller,
        system_bind: bool,
    ) -> SResult<StartServiceReturn> {
        let user = self.handle_incoming_user(who, user, false, "startService")?;
        let what = intent.component.as_ref().map(|c| c.flatten_to_short_string()).unwrap_or_else(|| format!("{:?}", intent.action));
        let (iref, bg) = self.intent_ref(intent, resolved_type);
        let r = self.run(|st, now, _| {
            let proc = caller_proc(st, caller);
            if caller.is_some() && proc.is_none() {
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when starting service",
                    who.pid
                ))));
            }
            let mut req = pm::StartServiceRequest::new(proc, iref, who.uid, who.pid, calling_package);
            req.require_foreground = require_foreground;
            req.user = user;
            req.from_background = bg;
            req.system_bind = system_bind;
            match st.pm.start_service(now, req).map_err(perr)? {
                pm::StartServiceOutcome::Started(c) => {
                    Ok(StartServiceReturn::Started { package: c.package, class: c.class })
                }
                pm::StartServiceOutcome::Null => Ok(StartServiceReturn::NotFound),
                pm::StartServiceOutcome::SecurityException(m) => Ok(StartServiceReturn::Security(m)),
                pm::StartServiceOutcome::IllegalState(m) => Ok(StartServiceReturn::NotAllowed(m)),
                pm::StartServiceOutcome::NotAllowedBySystem(m) => Ok(StartServiceReturn::SystemRefused(m)),
            }
        });
        // a refused start is otherwise silent (the app's exception is swallowed more often than not): say so once per call
        match &r {
            Ok(StartServiceReturn::Started { package, class }) => {
                if self.opts.trace {
                    eprintln!("rbsvc-am: startService {what} from uid {} pid {} ({calling_package}) -> started {package}/{class}", who.uid, who.pid)
                }
            }
            Ok(other) => eprintln!("rbsvc-am: startService {what} from uid {} pid {} ({calling_package}) -> {other:?}", who.uid, who.pid),
            Err(_) => eprintln!("rbsvc-am: startService {what} from uid {} pid {} ({calling_package}) failed", who.uid, who.pid),
        }
        r
    }

    pub fn stop_service(&self, caller: Option<&SpIBinder>, intent: Intent, resolved_type: Option<String>, user: i32, who: Caller) -> SResult<i32> {
        let user = self.handle_incoming_user(who, user, false, "stopService")?;
        let (iref, _) = self.intent_ref(intent, resolved_type);
        self.run(|st, now, _| {
            let proc = caller_proc(st, caller);
            if caller.is_some() && proc.is_none() {
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when stopping service",
                    who.pid
                ))));
            }
            st.pm.stop_service(now, proc, iref, user, who.uid, who.pid).map_err(perr)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_service(
        &self,
        caller: Option<&SpIBinder>,
        token: Option<&SpIBinder>,
        intent: Intent,
        resolved_type: Option<String>,
        connection: &SpIBinder,
        flags: i64,
        instance_name: Option<String>,
        calling_package: &str,
        user: i32,
        who: Caller,
    ) -> SResult<i32> {
        let user = self.handle_incoming_user(who, user, false, "bindService")?;
        let (iref, bg) = self.intent_ref(intent, resolved_type);
        self.run(|st, now, _| {
            let Some(proc) = caller_proc(st, caller) else {
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when binding service",
                    who.pid
                ))));
            };
            let ckey = st.remember(connection, who.pid);
            let req = pm::BindServiceRequest {
                caller: proc,
                intent: iref,
                connection: pm::ConnHandle(ckey),
                flags: flags as u64,
                instance_name,
                calling_package: calling_package.to_string(),
                calling_pid: who.pid,
                calling_uid: who.uid,
                user,
                activity_visible: token.is_some(),
                from_background: bg,
            };
            Ok(match st.pm.bind_service(now, req).map_err(perr)? {
                pm::BindOutcome::Bound => 1,
                pm::BindOutcome::NotFound => 0,
                pm::BindOutcome::PermissionDenied => -1,
            })
        })
    }

    /// `JobServiceContext` / system bind: `bindServiceAsUser` issued by the system itself (additive API for the job scheduler).
    ///
    /// rbproc requires a caller process record and the system has none, so the bind is made on behalf of the *target
    /// package's own running process* (an app binding its own service), with the system as the calling uid. When that
    /// process is not running yet it is started (the service is started, which spawns the process through the zygote) and
    /// `Ok(BIND_SYSTEM_RETRY)` is returned: the caller retries until `Ok(1)`.
    pub fn bind_service_as_system(&self, intent: Intent, resolved_type: Option<String>, connection: &SpIBinder, flags: i64, calling_package: &str, user: i32) -> SResult<i32> {
        let target = intent.component.as_ref().map(|c| c.package_name().to_string()).or_else(|| intent.package.clone()).unwrap_or_default();
        let thread = self.run(|st, _, _| {
            let t = st.pm.all_processes().filter(|p| p.info.package_name == target && p.user_id == user).find_map(|p| p.thread);
            t.and_then(|t| st.threads.get(&t.0).map(|e| e.binder.clone()))
        });
        let who = Caller { pid: std::process::id() as i32, uid: pm::SYSTEM_UID };
        match thread {
            Some(t) => self.bind_service(Some(&t), None, intent, resolved_type, connection, flags, None, calling_package, user, who),
            None => {
                // the process comes up through a start, exempt from the background check (a bind is: AOSP's job scheduler binds apps that
                // are in the background all the time). A refused start ends the attempt at once instead of being retried for 17 s (the
                // caller turns `0` into "bind failed": the job backs off).
                match self.start_service_as(None, intent, resolved_type, false, calling_package, user, who, true)? {
                    StartServiceReturn::Started { .. } => Ok(BIND_SYSTEM_RETRY),
                    _ => Ok(0),
                }
            }
        }
    }

    pub fn unbind_service(&self, connection: &SpIBinder) -> bool {
        let key = binder_key(connection);
        self.run(|st, now, _| st.pm.unbind_service(now, pm::ConnHandle(key)))
    }

    fn service_id(st: &State, token: &SpIBinder) -> pm::ServiceId {
        st.service_by_key.get(&binder_key(token)).copied().unwrap_or(pm::ServiceId(u32::MAX))
    }

    pub fn publish_service(&self, token: &SpIBinder, bind_token: &SpIBinder, service: Option<&SpIBinder>, who: Caller) -> SResult<()> {
        self.run(|st, now, _| {
            let sid = Self::service_id(st, token);
            let bid = st.binding_by_key.get(&binder_key(bind_token)).copied().unwrap_or(pm::BindingId(u32::MAX));
            let b = service.map(|s| pm::BinderHandle(st.remember(s, who.pid)));
            st.pm.publish_service(now, sid, bid, b).map_err(perr)
        })
    }

    pub fn unbind_finished(&self, token: &SpIBinder, bind_token: &SpIBinder) -> SResult<()> {
        self.run(|st, now, _| {
            let sid = Self::service_id(st, token);
            let bid = st.binding_by_key.get(&binder_key(bind_token)).copied().unwrap_or(pm::BindingId(u32::MAX));
            st.pm.unbind_finished(now, sid, bid).map_err(perr)
        })
    }

    pub fn service_done_executing(&self, token: &SpIBinder, kind: i32, start_id: i32, res: i32) -> SResult<()> {
        self.run(|st, now, _| {
            let sid = Self::service_id(st, token);
            st.pm.service_done_executing(now, sid, kind, start_id, res).map_err(perr)
        })
    }

    pub fn stop_service_token(&self, token: &SpIBinder, start_id: i32) -> bool {
        self.run(|st, now, _| {
            let sid = Self::service_id(st, token);
            st.pm.stop_service_token(now, sid, start_id)
        })
    }

    pub fn set_service_foreground(
        &self,
        token: &SpIBinder,
        id: i32,
        notification: Option<NotificationBlob>,
        flags: i32,
        fgs_type: i32,
    ) -> SResult<()> {
        self.run(|st, now, _| {
            let sid = Self::service_id(st, token);
            let n = notification.map(|b| self.add_notification(st, b));
            st.pm.set_service_foreground(now, sid, id, n, flags, fgs_type).map_err(perr)
        })
    }

    pub fn foreground_service_type(&self, token: &SpIBinder) -> i32 {
        let st = self.st.lock().unwrap();
        st.pm.foreground_service_type(Self::service_id(&st, token))
    }

    pub fn peek_service(&self, intent: Intent, resolved_type: Option<String>, who: Caller) -> Option<SpIBinder> {
        let (iref, _) = self.intent_ref(intent, resolved_type);
        self.run(|st, _, _| {
            let h = st.pm.peek_service(&iref, user_of(who.uid), who.uid, who.pid)?;
            st.binder(h.0)
        })
    }

    // ================= content providers =================

    pub fn get_content_provider(
        &self,
        caller: Option<&SpIBinder>,
        calling_package: &str,
        name: &str,
        user: i32,
        stable: bool,
        who: Caller,
    ) -> SResult<Option<am::ContentProviderHolder>> {
        let user = self.handle_incoming_user(who, user, false, "getContentProvider")?;
        self.run(|st, now, _| {
            let Some(proc) = caller_proc(st, caller) else {
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when getting content provider {name}",
                    who.pid
                ))));
            };
            let req = pm::GetProviderRequest {
                caller: Some(proc),
                name: name.to_string(),
                calling_uid: who.uid,
                calling_package: calling_package.to_string(),
                user,
                stable,
                external_token: None,
            };
            match st.pm.get_content_provider(now, req).map_err(perr)? {
                pm::GetProviderOutcome::NotFound => Ok(None),
                pm::GetProviderOutcome::Ready(h) => Ok(Some(self.holder_for_reply(st, &h, who.pid))),
            }
        })
    }

    pub fn get_content_provider_external(
        &self,
        name: &str,
        user: i32,
        token: &SpIBinder,
        who: Caller,
    ) -> SResult<Option<am::ContentProviderHolder>> {
        self.enforce_permission("android.permission.ACCESS_CONTENT_PROVIDERS_EXTERNALLY", who, "getContentProviderExternal()")?;
        let user = self.handle_incoming_user(who, user, true, "getContentProviderExternal")?;
        self.run(|st, now, _| {
            let t = pm::ExternalToken(st.remember(token, who.pid));
            match st.pm.get_content_provider_external(now, name, t, user, who.uid).map_err(perr)? {
                pm::GetProviderOutcome::NotFound => Ok(None),
                pm::GetProviderOutcome::Ready(h) => Ok(Some(self.holder_for_reply(st, &h, who.pid))),
            }
        })
    }

    pub fn remove_content_provider_external(&self, name: &str, token: &SpIBinder, user: i32, who: Caller) -> SResult<()> {
        self.enforce_permission("android.permission.ACCESS_CONTENT_PROVIDERS_EXTERNALLY", who, "removeContentProviderExternal()")?;
        let user = self.handle_incoming_user(who, user, true, "removeContentProviderExternal")?;
        self.run(|st, now, _| {
            let t = pm::ExternalToken(binder_key(token));
            st.pm.remove_content_provider_external(now, name, t, user);
            Ok(())
        })
    }

    pub fn publish_content_providers(&self, caller: Option<&SpIBinder>, holders: Vec<am::ContentProviderHolder>, who: Caller) -> SResult<()> {
        self.run(|st, now, _| {
            let Some(proc) = caller_proc(st, caller) else {
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when publishing content providers",
                    who.pid
                ))));
            };
            let mut list = Vec::new();
            for h in holders {
                let (Some(p), Some(class)) = (h.provider.as_ref(), h.info.component.item.name.clone()) else { continue };
                let key = st.remember(p, who.pid);
                list.push(pm::PublishedProvider { class_name: class, provider: pm::BinderHandle(key) });
            }
            st.pm.publish_content_providers(now, proc, list).map_err(perr)
        })
    }

    pub fn ref_content_provider(&self, connection: &SpIBinder, stable: i32, unstable: i32) -> SResult<bool> {
        self.run(|st, now, _| {
            let Some(&cid) = st.pconn_by_key.get(&binder_key(connection)) else {
                if st.is_retired_pconn(binder_key(connection)) {
                    return Ok(false); // a connection that was already released: nothing to reference
                }
                return Err(plain(Status::illegal_argument("refContentProvider: not a ContentProviderConnection")));
            };
            // ContentProviderHelper.refContentProvider with android.app.skip_ref_content_provider ON
            if self.opts.skip_ref_content_provider
                && unstable <= 0
                && st.pm.provider_connection(cid).map(|c| c.unstable_count).unwrap_or(0) == 0
            {
                return Ok(false);
            }
            st.pm.ref_content_provider(now, cid, stable, unstable).map_err(perr)
        })
    }

    pub fn remove_content_provider(&self, connection: &SpIBinder, stable: bool) -> SResult<()> {
        self.run(|st, now, _| {
            let Some(&cid) = st.pconn_by_key.get(&binder_key(connection)) else {
                if st.is_retired_pconn(binder_key(connection)) {
                    return Ok(()); // already released
                }
                return Err(plain(Status::illegal_argument("removeContentProvider: not a ContentProviderConnection")));
            };
            st.pm.remove_content_provider(now, cid, stable).map_err(perr)
        })
    }

    pub fn unstable_provider_died(&self, connection: &SpIBinder) -> SResult<()> {
        let key = binder_key(connection);
        let (cid, provider) = {
            let st = self.st.lock().unwrap();
            let Some(&cid) = st.pconn_by_key.get(&key) else {
                if st.is_retired_pconn(key) {
                    return Ok(()); // the connection record is gone: the real AMS finds nothing to clean up either
                }
                return Err(plain(Status::illegal_argument("unstableProviderDied: not a ContentProviderConnection")));
            };
            let b = st
                .pm
                .provider_connection(cid)
                .and_then(|c| st.pm.provider(c.provider))
                .and_then(|r| r.provider)
                .and_then(|h| st.binder(h.0));
            (cid, b)
        };
        let alive = provider.map(|b| b.ping()).unwrap_or(false);
        self.run(|st, now, _| st.pm.unstable_provider_died(now, cid, alive));
        Ok(())
    }

    // ================= broadcasts =================

    pub fn register_receiver(
        &self,
        caller: Option<&SpIBinder>,
        caller_package: &str,
        feature: Option<String>,
        receiver_id: Option<String>,
        receiver: Option<&SpIBinder>,
        filter: &IntentFilter,
        permission: Option<String>,
        user: i32,
        flags: i32,
        who: Caller,
    ) -> SResult<Option<Intent>> {
        self.run(|st, now, env| {
            let Some(c) = caller else { return Ok(None) };
            let ckey = binder_key(c);
            if !st.threads.contains_key(&ckey) {
                // BroadcastController.registerReceiverWithFeatureTraced
                return Err(plain(Status::security(format!(
                    "Unable to find app for caller (pid={}) when registering receiver",
                    who.pid
                ))));
            }
            let rkey = receiver.map(|r| st.remember(r, who.pid));
            let args = bc::RegisterArgs {
                caller: bc::BinderId(ckey),
                caller_package: caller_package.to_string(),
                feature,
                receiver_id,
                receiver: rkey.map(bc::BinderId),
                filter: filter_to_bc(filter),
                permission,
                user_id: user,
                flags,
            };
            let out = st.bc.register_receiver(env, now, args).map_err(berr)?;
            st.pending_bc.extend(out.effects);
            Ok(out.value.map(|i| match self.stores.lock().unwrap().intent(i.cookie) {
                Some(s) => intent_apply_core(&s.intent, &i),
                None => intent_from_bc(&i),
            }))
        })
    }

    pub fn unregister_receiver(&self, receiver: &SpIBinder) {
        let key = binder_key(receiver);
        self.run(|st, now, env| {
            let e = st.bc.unregister_receiver(env, now, bc::BinderId(key));
            st.pending_bc.extend(e);
        });
    }

    pub fn registered_intent_filters(&self, receiver: &SpIBinder) -> Vec<IntentFilter> {
        let key = binder_key(receiver);
        let st = self.st.lock().unwrap();
        st.bc.registered_intent_filters(bc::BinderId(key)).unwrap_or_default().iter().map(filter_from_bc).collect()
    }

    pub fn broadcast_intent(&self, c: &am::calls::BroadcastIntentCall, who: Caller) -> SResult<i32> {
        let Some(intent) = c.intent.clone() else {
            return Err(plain(Status::null_pointer("intent is null")));
        };
        let user = c.user_id;
        let (cookie, bundle_h) = {
            let mut s = self.stores.lock().unwrap();
            let h = s.add_intent(intent.clone(), c.resolved_type.clone());
            let b = c.map.clone().map(|b| s.add_bundle(b));
            (h, b)
        };
        let res = self.run(|st, now, env| {
            let proc = caller_proc(st, c.caller.as_ref());
            let pkg = caller_package(st, proc);
            let mut args = bc::BroadcastArgs::new(intent_to_bc(&intent, cookie), who.uid, who.pid);
            if let (Some(p), Some(cb)) = (proc, c.caller.as_ref()) {
                let _ = p;
                args.caller = Some(bc::BinderId(binder_key(cb)));
            }
            args.caller_package = pkg;
            args.feature = c.calling_feature_id.clone();
            args.resolved_type = c.resolved_type.clone();
            if let Some(r) = c.result_to.as_ref() {
                let rkey = st.remember(r, who.pid);
                args.result_to = Some(bc::ResultTo { receiver: bc::BinderId(rkey), app: if proc.is_some() { Some(who.pid) } else { None } });
            }
            args.result_code = c.result_code;
            args.result_data = c.result_data.clone();
            args.result_extras = bundle_to_bc(bundle_h);
            args.required_permissions = c.required_permissions.clone();
            args.excluded_permissions = c.exclude_permissions.clone();
            args.excluded_packages = c.exclude_packages.clone();
            args.app_op = c.app_op;
            args.options = c.options.as_ref().map(|b| options_to_bc(&am::BroadcastOptionsBundle::from_bundle(b)));
            args.ordered = c.serialized;
            args.sticky = c.sticky;
            args.user_id = user;
            let out = st.bc.broadcast_intent(env, now, args).map_err(berr)?;
            self.trace(&format!("broadcast_intent {:?} package={:?} component={:?} from uid {} -> code {} ({} effects)", intent.action, intent.package, intent.component, who.uid, out.value, out.effects.len()));
            if out.effects.is_empty() && intent.component.is_some() && self.opts.trace {
                // an explicit-component broadcast that produced nothing: where is it waiting?
                let d = st.bc.dump();
                self.trace(&format!("broadcast_intent produced no effect; bc state: {}", d.chars().take(2500).collect::<String>().replace('\n', " | ")));
            }
            st.pending_bc.extend(out.effects);
            self.note_broadcast_cookie(st, cookie, user, intent.action.clone(), now, bundle_h);
            Ok(out.value)
        });
        if res.is_err() {
            let mut s = self.stores.lock().unwrap();
            s.remove_intent(cookie);
            if let Some(b) = bundle_h {
                s.remove_bundle(b);
            }
        }
        res
    }

    /// A broadcast sent by the system itself (boot completed, package events...): the helpers of `rbbcast::helpers`
    /// build the arguments.
    pub fn broadcast_from_system(&self, args: bc::BroadcastArgs) -> SResult<i32> {
        self.run(|st, now, env| {
            let out = st.bc.broadcast_intent(env, now, args).map_err(berr)?;
            st.pending_bc.extend(out.effects);
            Ok(out.value)
        })
    }

    /// `ActivityManagerInternal.broadcastIntentInPackage` (what a `PendingIntentRecord` calls): a broadcast made as the
    /// creator `a.uid` / `a.package`, sent by `a.real_calling_*`. The sender's `resultTo` (an `IIntentReceiver` of the
    /// sender's app, found through its `IApplicationThread`) gets the ordered result. `callingPid` is `-1` unless the creator
    /// is the system (`broadcastIntentInPackage`: `uid == SYSTEM_UID ? MY_PID : -1`).
    pub fn broadcast_intent_in_package(&self, a: PackageBroadcast) -> SResult<i32> {
        let cookie = {
            let mut s = self.stores.lock().unwrap();
            s.add_intent(a.intent.clone(), a.resolved_type.clone())
        };
        let bundle_h = a.result_extras.clone().map(|b| self.stores.lock().unwrap().add_bundle(b));
        let calling_pid = if a.uid == pm::SYSTEM_UID { std::process::id() as i32 } else { -1 };
        let res = self.run(|st, now, env| {
            let mut args = bc::BroadcastArgs::new(intent_to_bc(&a.intent, cookie), a.uid, calling_pid);
            args.real_calling_uid = a.real_calling_uid;
            args.real_calling_pid = a.real_calling_pid;
            args.caller_package = Some(a.package.clone());
            args.feature = a.feature.clone();
            args.resolved_type = a.resolved_type.clone();
            if let Some(r) = a.result_to.as_ref() {
                let rkey = st.remember(r, a.real_calling_pid);
                let app = caller_proc(st, a.result_to_thread.as_ref()).map(|_| a.real_calling_pid);
                args.result_to = Some(bc::ResultTo { receiver: bc::BinderId(rkey), app });
            }
            args.result_code = a.result_code;
            args.result_extras = bundle_to_bc(bundle_h);
            if let Some(p) = &a.required_permission {
                args.required_permissions = vec![p.clone()];
            }
            args.options = a.options.as_ref().map(|b| options_to_bc(&am::BroadcastOptionsBundle::from_bundle(b)));
            args.ordered = a.ordered;
            args.sticky = a.sticky;
            args.user_id = a.user_id;
            let out = st.bc.broadcast_intent(env, now, args).map_err(berr)?;
            st.pending_bc.extend(out.effects);
            self.note_broadcast_cookie(st, cookie, a.user_id, a.intent.action.clone(), now, bundle_h);
            Ok(out.value)
        });
        if res.is_err() {
            let mut s = self.stores.lock().unwrap();
            s.remove_intent(cookie);
            if let Some(b) = bundle_h {
                s.remove_bundle(b);
            }
        }
        res
    }

    pub fn unbroadcast_intent(&self, intent: Intent, user: i32, who: Caller) -> SResult<()> {
        let user = self.handle_incoming_user(who, user, true, "removeStickyBroadcast")?;
        self.run(|st, _, env| {
            let i = intent_to_bc(&intent, 0);
            st.bc.unbroadcast_intent(env, who.pid, who.uid, &i, None, user).map_err(berr)
        })
    }

    pub fn finish_receiver(&self, c: &am::calls::FinishReceiverCall) {
        let Some(who) = c.who.as_ref() else { return };
        let key = binder_key(who);
        let bundle = c.map.clone().map(|b| self.stores.lock().unwrap().add_bundle(b));
        self.run(|st, now, env| {
            let e = st.bc.finish_receiver(
                env,
                now,
                bc::BinderId(key),
                c.result_code,
                c.result_data.clone(),
                bundle_to_bc(bundle),
                c.abort_broadcast,
                c.flags,
            );
            st.pending_bc.extend(e);
            if let Some(p) = st.pm.process_by_thread(pm::ThreadHandle(key)) {
                st.pm.set_receiving_broadcast(now, p, None);
            }
        });
    }

    // ================= observers =================

    pub fn register_uid_observer(&self, observer: &SpIBinder, which: i32, cutpoint: i32, who: Caller, uids: Option<Vec<i32>>) -> u64 {
        self.add_uid_observer(observer.clone(), which, cutpoint, who.uid, uids.map(|v| v.into_iter().collect::<HashSet<_>>()))
    }

    // ================= queries =================

    pub fn is_uid_active(&self, uid: i32) -> bool {
        self.st.lock().unwrap().pm.is_uid_active(uid)
    }

    pub fn uid_proc_state(&self, uid: i32) -> i32 {
        self.st.lock().unwrap().pm.uid_proc_state(uid)
    }

    pub fn uid_capabilities(&self, uid: i32) -> i32 {
        self.st.lock().unwrap().pm.uid_capabilities(uid)
    }

    /// `getRunningAppProcesses` rows, filtered for the caller (`isGetTasksAllowed`: own uid only without REAL_GET_TASKS).
    pub fn running_app_processes(&self, who: Caller) -> Vec<am::RunningAppProcessInfo> {
        let all = self.check_permission("android.permission.REAL_GET_TASKS", who.pid, who.uid)
            || self.check_permission("android.permission.INTERACT_ACROSS_USERS_FULL", who.pid, who.uid);
        let st = self.st.lock().unwrap();
        st.pm
            .running_app_processes()
            .into_iter()
            .enumerate()
            .filter(|(_, r)| all || r.uid == who.uid)
            .map(|(i, r)| {
                let p = st.pm.process(r.proc);
                let mut flags = 0;
                if let Some(p) = p {
                    if p.persistent {
                        flags |= am::running_app::FLAG_PERSISTENT;
                    }
                    if p.activities.has_activities {
                        flags |= am::running_app::FLAG_HAS_ACTIVITIES;
                    }
                }
                am::RunningAppProcessInfo {
                    process_name: r.process_name.clone(),
                    pid: r.pid,
                    uid: r.uid,
                    pkg_list: Some(r.packages.clone()),
                    pkg_deps: None,
                    flags,
                    last_trim_level: 0,
                    importance: r.importance,
                    lru: i as i32,
                    importance_reason_code: 0,
                    importance_reason_pid: 0,
                    importance_reason_component: None,
                    importance_reason_importance: 0,
                    process_state: r.proc_state,
                    is_focused: r.proc_state == pm::PROCESS_STATE_TOP,
                    last_activity_time: p.map(|p| p.state.last_activity_time as i64).unwrap_or(0),
                }
            })
            .collect()
    }

    /// `getMyMemoryState`.
    pub fn my_memory_state(&self, who: Caller) -> am::RunningAppProcessInfo {
        let mine = self.running_app_processes(who).into_iter().find(|r| r.pid == who.pid);
        mine.unwrap_or(am::RunningAppProcessInfo {
            process_name: String::new(),
            pid: who.pid,
            uid: who.uid,
            importance: am::running_app::IMPORTANCE_GONE,
            process_state: pm::PROCESS_STATE_NONEXISTENT,
            ..Default::default()
        })
    }

    pub fn running_services(&self, who: Caller, max: i32) -> Vec<am::RunningServiceInfo> {
        let all = self.check_permission("android.permission.REAL_GET_TASKS", who.pid, who.uid);
        let st = self.st.lock().unwrap();
        let mut out = Vec::new();
        for s in st.pm.all_services() {
            if !(s.start_requested || !s.connections.is_empty() || s.is_foreground) {
                continue;
            }
            let Some(app) = s.app.and_then(|a| st.pm.process(a)) else { continue };
            if !all && app.uid != who.uid {
                continue;
            }
            if max >= 0 && out.len() as i32 >= max {
                break;
            }
            let mut flags = 0;
            if s.start_requested {
                flags |= am::running_service::FLAG_STARTED;
            }
            if s.is_foreground {
                flags |= am::running_service::FLAG_FOREGROUND;
            }
            if app.info.is_system() {
                flags |= am::running_service::FLAG_SYSTEM_PROCESS;
            }
            if app.persistent {
                flags |= am::running_service::FLAG_PERSISTENT_PROCESS;
            }
            out.push(am::RunningServiceInfo {
                service: Some(comp_to_wire(&s.name)),
                pid: app.pid,
                uid: app.uid,
                process: Some(app.process_name.clone()),
                foreground: s.is_foreground,
                active_since: s.create_time as i64,
                started: s.start_requested,
                client_count: s.connections.values().map(|v| v.len() as i32).sum(),
                crash_count: s.crash_count,
                last_activity_time: s.last_activity as i64,
                restarting: 0,
                flags,
                client_package: None,
                client_label: 0,
            });
        }
        out
    }

    pub fn processes_in_error_state(&self, who: Caller) -> Vec<am::ProcessErrorStateInfo> {
        let all = self.check_permission("android.permission.REAL_GET_TASKS", who.pid, who.uid);
        let st = self.st.lock().unwrap();
        st.pm
            .all_processes()
            .filter(|p| (p.error.crashing || p.error.not_responding) && (all || p.uid == who.uid))
            .map(|p| am::ProcessErrorStateInfo {
                condition: if p.error.crashing { am::CRASHED } else { am::NOT_RESPONDING },
                process_name: Some(p.process_name.clone()),
                pid: p.pid,
                uid: p.uid,
                ..Default::default()
            })
            .collect()
    }

    // ================= kills =================

    pub fn kill_background_processes(&self, package: &str, user: i32) {
        self.run(|st, now, _| {
            let pids: Vec<i32> = st
                .pm
                .all_processes()
                .filter(|p| p.pid > 0 && p.packages.contains(package) && (user < 0 || p.user_id == user) && p.state.set_adj >= pm::SERVICE_ADJ)
                .map(|p| p.pid)
                .collect();
            for pid in pids {
                st.pm.kill_pid(now, pid, pm::EXIT_REASON_OTHER, "kill background");
            }
        });
    }

    /// `IActivityManager.addPackageDependency`: the caller dies with a change of `package` (`killPackageDependents`).
    pub fn add_package_dependency(&self, pid: i32, package: &str) {
        self.run(|st, _, _| {
            st.pkg_deps.entry(pid).or_default().insert(package.to_string());
        });
    }

    /// `killPackageDependents` (`ProcessList.killPackageProcessesLSP(package, appId, user, FOREGROUND_APP_ADJ, REASON_DEPENDENCY_DIED)`):
    /// the processes of `package` and the ones that declared a dependency on it. Returns the pids killed.
    pub fn kill_package_dependents(&self, package: &str, user: i32) -> Vec<i32> {
        self.run(|st, now, _| {
            // forget the dead
            let alive: HashSet<i32> = st.pm.all_processes().filter(|p| p.pid > 0).map(|p| p.pid).collect();
            st.pkg_deps.retain(|pid, _| alive.contains(pid));
            let pids: Vec<i32> = st
                .pm
                .all_processes()
                .filter(|p| {
                    p.pid > 0
                        && !p.persistent
                        && (user < 0 || p.user_id == user)
                        && (p.packages.contains(package) || st.pkg_deps.get(&p.pid).is_some_and(|d| d.contains(package)))
                })
                .map(|p| p.pid)
                .collect();
            for &pid in &pids {
                st.pm.kill_pid(now, pid, pm::EXIT_REASON_DEPENDENCY_DIED, &format!("dep: {package}"));
            }
            pids
        })
    }

    pub fn kill_all_background_processes(&self) {
        self.run(|st, now, _| {
            let pids: Vec<i32> = st
                .pm
                .all_processes()
                .filter(|p| p.pid > 0 && p.state.set_adj >= pm::CACHED_APP_MIN_ADJ)
                .map(|p| p.pid)
                .collect();
            for pid in pids {
                st.pm.kill_pid(now, pid, pm::EXIT_REASON_OTHER, "kill all background");
            }
        });
    }

    pub fn force_stop_package(&self, package: &str, user: i32) {
        self.run(|st, now, _| st.pm.force_stop_package(now, package, user));
        self.notify_package_force_stopped(package, user);
    }

    pub fn kill_pids(&self, pids: &[i32], reason: &str) -> bool {
        self.run(|st, now, _| {
            let mut any = false;
            for &p in pids {
                any |= st.pm.kill_pid(now, p, pm::EXIT_REASON_OTHER, reason);
            }
            any
        })
    }

    pub fn kill_processes_below_foreground(&self, reason: &str) -> usize {
        self.run(|st, now, _| st.pm.kill_processes_below_adj(now, pm::FOREGROUND_APP_ADJ + 1, reason))
    }

    /// `handleApplicationCrash`: crash-loop accounting; the process manager kills it.
    pub fn app_crashed(&self, caller: Option<&SpIBinder>, short: &str, long: &str) {
        self.run(|st, now, _| {
            if let Some(p) = caller_proc(st, caller) {
                st.pm.app_crashed(now, p, short, long);
            }
        });
    }

    /// `IInstrumentationWatcher.instrumentationFinished(name, resultCode, results)` (oneway, code 2).
    pub(crate) fn notify_instrumentation_finished(&self, i: &ActiveInstr, code: i32, results: &Bundle) {
        let Some(w) = i.watcher.clone() else { return };
        let mut p = rbbinder::Parcel::new();
        p.write_interface_token("android.app.IInstrumentationWatcher");
        rbbinder::parcelable::write_typed_object(&mut p, Some(&i.class));
        p.write_i32(code);
        rbbinder::parcelable::write_typed_object(&mut p, Some(results));
        self.push(Lane::Binder, Box::new(move |_| drop(w.transact(2, &p, rbbinder::FLAG_ONEWAY))));
    }

    /// `hasActiveInstrumentationLocked(pid)`: the process of `pid` is itself being instrumented.
    pub fn has_active_instrumentation(&self, pid: i32) -> bool {
        self.run(|st, _, _| st.pm.process_by_pid(pid).is_some_and(|p| st.instr.contains_key(&p)))
    }

    /// `ActivityManagerService.startInstrumentation` (the shell's `am instrument`): resolve the component, force-stop the target package,
    /// start its process with the instrumentation attached; `bindApplication` then carries the test name, arguments, watcher and UiAutomation connection.
    pub fn start_instrumentation(&self, class: &rbabi_intent::ComponentName, flags: i32, args: Option<&Bundle>, watcher: Option<&SpIBinder>, connection: Option<&SpIBinder>, user: i32, owner_pid: i32, source_uid: i32) -> Result<bool, String> {
        let rec = self
            .host
            .packages
            .instrumentation(class, user)
            .ok_or_else(|| format!("Unable to find instrumentation info for: {}", class.flatten_to_short_string()))?;
        let app = self
            .host
            .packages
            .application_info(&rec.target_package, user)
            .ok_or_else(|| format!("Unable to find instrumentation target package: {}", rec.target_package))?;
        // AMS: forceStopPackageLocked(ii.targetPackage) before the (re)start
        self.force_stop_package(&rec.target_package, user);
        let handle = self.stores.lock().unwrap().add_bundle(args.cloned().unwrap_or_default());
        let mut core_app = self.stores.lock().unwrap().put_app(&app);
        if flags & (1 | 4) != 0 {
            // AMS: disableTestApiChecks = disableHiddenApiChecks || INSTR_FLAG_DISABLE_TEST_API_CHECKS (`am instrument` sets it unless --no-test-api-access)
            core_app.disable_test_api_checks = true;
        }
        if flags & 1 != 0 {
            core_app.hidden_api_policy = 0; // INSTR_FLAG_DISABLE_HIDDEN_API_CHECKS: ApplicationInfo.HIDDEN_API_ENFORCEMENT_DISABLED
        }
        let cname = pm::ComponentName::new(class.package_name(), class.class_name());
        let (w, c) = (watcher.cloned(), connection.cloned());
        let (tpkg, cls) = (rec.target_package.clone(), class.clone());
        let app_uid = app.uid;
        let started = self.run(move |st, now, _| {
            let mut req = pm::StartRequest::new(&core_app, pm::HostingRecord::new(pm::HostingType::Instrumentation, &cname.class));
            if let Some(tp) = rec.target_processes.as_deref().filter(|t| *t != "*" && !t.is_empty()) {
                req.process_name = tp.split(',').next().unwrap_or(tp).to_string();
            }
            let proc = match st.pm.start_process(now, req) {
                pm::StartOutcome::Started(p) | pm::StartOutcome::Existing(p) => p,
                pm::StartOutcome::Refused(_) => return false,
            };
            let wk = w.as_ref().map(|b| pm::BinderHandle(st.remember(b, owner_pid)));
            let ck = c.as_ref().map(|b| pm::BinderHandle(st.remember(b, owner_pid)));
            st.pm.set_instrumentation(
                now,
                proc,
                Some(pm::InstrumentationInfo { class: cname.clone(), target: core_app.clone(), arguments_handle: handle, watcher: wk, ui_automation: ck, is_sdk_in_sandbox: false }),
            );
            st.instr.insert(proc, ActiveInstr { class: cls, watcher: w, target_package: tpkg, user, app_uid, source_uid });
            true
        });
        if started {
            self.host.perms.instrumentation_started(app_uid, source_uid);
        }
        Ok(started)
    }

    /// `finishInstrumentation(target, resultCode, results)`: the watcher hears `instrumentationFinished`, the target package is force-stopped.
    pub fn finish_instrumentation(&self, target: &SpIBinder, code: i32, results: &Bundle) {
        let done = self.run(|st, now, _| {
            let p = caller_proc(st, Some(target))?;
            st.pm.set_instrumentation(now, p, None);
            st.instr.remove(&p)
        });
        if let Some(i) = done {
            self.host.perms.instrumentation_finished(i.app_uid);
            self.notify_instrumentation_finished(&i, code, results);
            self.force_stop_package(&i.target_package, i.user);
        }
    }

    pub fn with_pm<R>(&self, f: impl FnOnce(&mut pm::ProcessManager, u64) -> R) -> R {
        self.run(|st, now, _| f(&mut st.pm, now))
    }

    pub fn stores(&self) -> std::sync::MutexGuard<'_, Stores> {
        self.stores.lock().unwrap()
    }
}

/// The arguments of [`Core::broadcast_intent_in_package`].
#[derive(Debug, Clone)]
pub struct PackageBroadcast {
    /// The creator's package and feature (`callerPackage`, `callerFeatureId`).
    pub package: String,
    pub feature: Option<String>,
    /// The creator's uid: the broadcast is sent with this identity.
    pub uid: i32,
    /// The sender (the app that sent the PendingIntent).
    pub real_calling_uid: i32,
    pub real_calling_pid: i32,
    pub intent: Intent,
    pub resolved_type: Option<String>,
    /// The sender's `IApplicationThread` and its `IIntentReceiver` (`resultTo`).
    pub result_to_thread: Option<SpIBinder>,
    pub result_to: Option<SpIBinder>,
    pub result_code: i32,
    pub result_extras: Option<Bundle>,
    pub required_permission: Option<String>,
    pub options: Option<Bundle>,
    pub ordered: bool,
    pub sticky: bool,
    pub user_id: i32,
}

/// `BroadcastOptions` (bundle) -> the core's view.
pub fn options_to_bc(o: &am::BroadcastOptionsBundle) -> bc::BroadcastOptions {
    use am::bcastopts::*;
    let mut b = bc::BroadcastOptions::default();
    if let Some(t) = &o.temporary_allowlist {
        if t.duration_ms > 0 && t.ty != TEMPORARY_ALLOW_LIST_TYPE_NONE {
            b.temporary_app_allowlist_duration_ms = t.duration_ms as u64;
            b.temporary_app_allowlist_reason = t.reason_code;
        }
    }
    b.deferral_policy = o.deferral_policy;
    b.delivery_group_policy = o.delivery_group_policy;
    b.delivery_group_namespace = o.delivery_group_namespace.clone();
    b.delivery_group_key = o.delivery_group_key.clone();
    b.interactive = o.is_flag_set(FLAG_INTERACTIVE);
    b.alarm = o.is_flag_set(FLAG_IS_ALARM_BROADCAST);
    b.allows_background_activity_starts = o.is_flag_set(FLAG_ALLOW_BACKGROUND_ACTIVITY_STARTS);
    b.share_identity = o.is_flag_set(FLAG_SHARE_IDENTITY);
    b.min_manifest_receiver_api_level = o.min_manifest_receiver_api_level;
    b.max_manifest_receiver_api_level = o.max_manifest_receiver_api_level;
    b.included_packages = o.included_packages.clone();
    b
}

pub fn bundle_or_empty(b: &Option<Bundle>) -> Bundle {
    b.clone().unwrap_or_default()
}
