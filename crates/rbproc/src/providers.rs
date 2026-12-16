//! `ContentProviderHelper`: provider lookup, process launch for providers, publication,
//! stable/unstable reference counts and death handling.
//!
//! Binder entry points (`IActivityManager`): `getContentProvider`, `publishContentProviders`,
//! `refContentProvider`, `removeContentProvider`, `unstableProviderDied`,
//! `getContentProviderExternal`, `removeContentProviderExternalAsUser`.

use crate::consts::*;
use crate::effects::*;
use crate::lifecycle::*;
use crate::manager::*;
use crate::records::*;
use crate::types::*;

/// `ContentProviderHelper`'s delay before the last reference of a released provider is dropped.
pub const PROVIDER_RELEASE_DELAY: Millis = 5_000;

/// `IActivityManager.getContentProvider` arguments.
#[derive(Debug, Clone)]
pub struct GetProviderRequest {
    /// The calling app; `None` for an external client (`getContentProviderExternal`).
    pub caller: Option<ProcId>,
    /// Authority.
    pub name: String,
    pub calling_uid: Uid,
    pub calling_package: String,
    pub user: UserId,
    /// Stable (`acquireProvider`) or unstable (`acquireUnstableProvider`) reference.
    pub stable: bool,
    /// Identity of an external client (when `caller` is `None`).
    pub external_token: Option<ExternalToken>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetProviderOutcome {
    /// `getContentProvider` returned null (no such provider, user stopped, process is bad...).
    NotFound,
    /// The holder to return. When `holder.provider` is `None` and `!holder.local`, the provider's
    /// process is launching and the client waits for `Effect::NotifyContentProviderPublishStatus`.
    Ready(ProviderHolder),
}

/// One entry of `publishContentProviders(List<ContentProviderHolder>)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedProvider {
    /// `holder.info.name`: the provider class name.
    pub class_name: String,
    pub provider: BinderHandle,
}

impl ProcessManager {
    // ======================================================================================
    // getContentProvider
    // ======================================================================================

    /// `IActivityManager.getContentProvider`.
    pub fn get_content_provider(&mut self, now: Millis, req: GetProviderRequest) -> ProcResult<GetProviderOutcome> {
        self.op(now, |m| m.get_content_provider_inner(req))
    }

    /// `IActivityManager.getContentProviderExternal`.
    pub fn get_content_provider_external(
        &mut self,
        now: Millis,
        name: &str,
        token: ExternalToken,
        user: UserId,
        calling_uid: Uid,
    ) -> ProcResult<GetProviderOutcome> {
        self.get_content_provider(
            now,
            GetProviderRequest {
                caller: None,
                name: name.to_string(),
                calling_uid,
                calling_package: String::new(),
                user,
                stable: true,
                external_token: Some(token),
            },
        )
    }

    fn can_run_here(cpr: &ProviderRecord, r: &crate::process::ProcessRecord) -> bool {
        (cpr.info.multiprocess || cpr.info.process_name == r.process_name) && cpr.uid == r.info.uid
    }

    /// `rp` is a stand-in for `system_server`, `c` is one of the providers its `bindApplication` lists, and nobody has published it yet.
    fn is_unpublished_own_provider_of_standin(&self, rp: ProcId, c: ProviderId) -> bool {
        let p = self.pr(rp);
        self.cfg.system_standin_processes.iter().any(|n| *n == p.process_name)
            && self.providers[&c].provider.is_none()
            && p.providers.pub_providers.get(&self.providers[&c].info.name.class) == Some(&c)
    }

    fn is_process_alive(&self, p: ProcId) -> bool {
        self.procs.get(&p).map(|r| r.pid > 0 && r.thread.is_some() && !r.killed).unwrap_or(false)
    }

    fn check_provider_access(&self, info: &ProviderInfo, calling_uid: Uid) -> ProcResult<()> {
        if !info.exported && calling_uid != info.app.uid && calling_uid != SYSTEM_UID && calling_uid != ROOT_UID {
            return Err(ProcError::Security(format!(
                "Permission Denial: opening provider {} that is not exported from UID {}",
                info.name.flatten_short(),
                info.app.uid
            )));
        }
        Ok(())
    }

    pub(crate) fn holder(&self, cpr: ProviderId, conn: Option<ProviderConnId>, local: bool) -> ProviderHolder {
        let r = self.providers.get(&cpr).unwrap();
        ProviderHolder {
            info: r.info.clone(),
            provider_id: cpr,
            provider: if local { None } else { r.provider },
            local,
            connection: conn,
            no_release_needed: local,
            // skip_ref_content_provider: unstable refs to persistent hosts need no release either
            no_release_needed_if_unstable: !local
                && conn.is_some()
                && r.proc.and_then(|p| self.procs.get(&p)).map(|p| p.state.cur_proc_state <= PROCESS_STATE_PERSISTENT_UI).unwrap_or(false),
        }
    }

    fn get_content_provider_inner(&mut self, req: GetProviderRequest) -> ProcResult<GetProviderOutcome> {
        let r: Option<ProcId> = match req.caller {
            Some(c) if self.procs.contains_key(&c) => Some(c),
            Some(_) => {
                return Err(ProcError::Security(format!(
                    "Unable to find app for caller when getting content provider {}",
                    req.name
                )));
            }
            None => None,
        };
        let mut user = req.user;
        let name = req.name.clone();
        // Lookup by name (the system user's single-user providers serve every user).
        let mut cpr_id = self.provider_by_name.get(&(user, name.clone())).copied();
        if cpr_id.is_none() && user != USER_SYSTEM {
            if let Some(&c) = self.provider_by_name.get(&(USER_SYSTEM, name.clone())) {
                if self.providers[&c].single_user {
                    cpr_id = Some(c);
                    user = USER_SYSTEM;
                }
            }
        }
        let mut dying_proc: Option<ProcId> = None;
        let mut provider_running = false;
        if let Some(c) = cpr_id {
            if let Some(p) = self.providers[&c].proc {
                provider_running = self.procs.get(&p).map(|x| !x.killed).unwrap_or(false);
                if self.procs.get(&p).map(|x| x.killed && x.killed_by_am).unwrap_or(false) {
                    dying_proc = Some(p);
                }
            }
        }

        let mut conn: Option<ProviderConnId>;
        if provider_running {
            let c = cpr_id.unwrap();
            let info = self.providers[&c].info.clone();
            if let Some(rp) = r {
                if Self::can_run_here(&self.providers[&c], self.pr(rp)) {
                    self.check_provider_access(&info, req.calling_uid)?;
                    return Ok(GetProviderOutcome::Ready(self.holder(c, None, true)));
                }
            }
            if self.pkgs.resolve_provider(&name, user).is_none() {
                return Ok(GetProviderOutcome::NotFound);
            }
            self.check_provider_access(&info, req.calling_uid)?;
            conn = self.inc_provider_count(r, c, req.external_token, req.stable, &req.calling_package);
            let host = self.providers[&c].proc.unwrap();
            self.unfreeze_temporarily_inner(host, UnfreezeReason::GetProvider);
            if !self.is_process_alive(host) {
                // The process is crashing: detach and fall through to launching a fresh one.
                let last_ref = self.dec_provider_count(conn, c, req.external_token, req.stable, false);
                if !last_ref {
                    return Ok(GetProviderOutcome::NotFound);
                }
                provider_running = false;
                dying_proc = Some(host);
            } else {
                return Ok(GetProviderOutcome::Ready(self.holder(c, conn, false)));
            }
        }
        debug_assert!(!provider_running);

        // ---- not running: launch ----
        let Some(mut cpi) = self.pkgs.resolve_provider(&name, user) else {
            return Ok(GetProviderOutcome::NotFound);
        };
        let singleton = cpi.flags & PROVIDER_FLAG_SINGLE_USER != 0;
        if singleton {
            user = USER_SYSTEM;
        }
        self.check_provider_access(&cpi, req.calling_uid)?;
        if !self.perms.is_user_running(user) {
            return Ok(GetProviderOutcome::NotFound);
        }
        let comp = cpi.name.clone();
        let existing = self.provider_by_class.get(&(user, comp.clone())).copied();
        let first_class = existing.is_none() || (dying_proc.is_some() && existing.and_then(|e| self.providers[&e].proc) == dying_proc);
        let c = if first_class {
            let id = ProviderId(self.next_provider);
            self.next_provider += 1;
            let uid = cpi.app.uid;
            cpi.process_name = cpi.process_name.clone();
            self.providers.insert(
                id,
                ProviderRecord {
                    id,
                    info: cpi.clone(),
                    uid,
                    user_id: user,
                    proc: None,
                    launching_app: None,
                    provider: None,
                    connections: Vec::new(),
                    external_handles: Default::default(),
                    restart_count: 0,
                    single_user: singleton,
                },
            );
            id
        } else {
            existing.unwrap()
        };
        if let Some(rp) = r {
            if Self::can_run_here(&self.providers[&c], self.pr(rp)) {
                if self.is_unpublished_own_provider_of_standin(rp, c) {
                    // see `Config::system_standin_processes`: bindApplication installs it; a second local instance would shadow the real one
                    if first_class && !self.provider_is_mapped(c) {
                        self.providers.remove(&c);
                    }
                    return Ok(GetProviderOutcome::NotFound);
                }
                let h = self.holder(c, None, true);
                if first_class && !self.provider_is_mapped(c) {
                    self.providers.remove(&c);
                }
                return Ok(GetProviderOutcome::Ready(h));
            }
        }

        if !self.launching_providers.contains(&c) {
            let proc_name = cpi.process_name.clone();
            let existing_proc = self.find_process(&proc_name, self.providers[&c].uid);
            let mut proc = existing_proc;
            let running = proc.map(|p| self.procs[&p].thread.is_some() && !self.procs[&p].killed).unwrap_or(false);
            if running {
                let p = proc.unwrap();
                let thread = self.pr(p).thread.unwrap();
                if self.add_published_provider(p, &cpi.name.class, c) {
                    self.unfreeze_temporarily_inner(p, UnfreezeReason::GetProvider);
                    self.emit(Effect::ScheduleInstallProvider { thread, provider: cpi.clone() });
                }
            } else {
                let hosting = HostingRecord::new(HostingType::ContentProvider, &comp.flatten_short());
                let mut sreq = StartRequest::new(&cpi.app, hosting);
                sreq.process_name = proc_name;
                match self.start_process_inner(sreq) {
                    StartOutcome::Started(p) | StartOutcome::Existing(p) => proc = Some(p),
                    StartOutcome::Refused(_) => {
                        if first_class && !self.provider_is_mapped(c) {
                            self.providers.remove(&c);
                        }
                        return Ok(GetProviderOutcome::NotFound);
                    }
                }
                // The record we create must be known to the starting process so that
                // `attachApplication` installs and publishes it.
                if let Some(p) = proc {
                    self.add_published_provider(p, &cpi.name.class, c);
                }
            }
            self.providers.get_mut(&c).unwrap().launching_app = proc;
            self.launching_providers.push(c);
        }
        if first_class {
            self.provider_by_class.insert((user, comp), c);
        }
        self.provider_by_name.insert((user, name.clone()), c);
        conn = self.inc_provider_count(r, c, req.external_token, req.stable, &req.calling_package);
        if let Some(cn) = conn {
            self.pconns.get_mut(&cn).unwrap().waiting = true;
        }

        if r.is_some() && self.providers[&c].provider.is_none() {
            if self.providers[&c].launching_app.is_none() {
                return Ok(GetProviderOutcome::NotFound);
            }
            // The client waits for notifyContentProviderPublishStatus; bound the wait.
            if let Some(cn) = conn {
                self.pconns.get_mut(&cn).unwrap().waiting = true;
            }
            if !self.has_timer(&TimerKind::ProviderWait(c)) {
                let at = self.now + self.cfg.content_provider_ready_timeout;
                self.schedule(TimerKind::ProviderWait(c), at);
            }
        }
        Ok(GetProviderOutcome::Ready(self.holder(c, conn, false)))
    }

    fn provider_is_mapped(&self, c: ProviderId) -> bool {
        self.provider_by_class.values().any(|x| *x == c) || self.provider_by_name.values().any(|x| *x == c)
    }

    /// `ProcessProviderRecord.installProvider`-like: returns true when the provider was not yet
    /// known to the process.
    fn add_published_provider(&mut self, proc: ProcId, class: &str, cpr: ProviderId) -> bool {
        let p = self.prm(proc);
        if p.providers.pub_providers.contains_key(class) {
            return false;
        }
        p.providers.pub_providers.insert(class.to_string(), cpr);
        true
    }

    /// `incProviderCountLocked`.
    fn inc_provider_count(
        &mut self,
        r: Option<ProcId>,
        cpr: ProviderId,
        token: Option<ExternalToken>,
        stable: bool,
        calling_package: &str,
    ) -> Option<ProviderConnId> {
        let Some(client) = r else {
            if let Some(t) = token {
                *self.providers.get_mut(&cpr).unwrap().external_handles.entry(t).or_insert(0) += 1;
            }
            return None;
        };
        // existing connection of this client to this provider?
        let existing = self
            .pr(client)
            .providers
            .con_providers
            .iter()
            .copied()
            .find(|c| self.pconns.get(c).map(|pc| pc.provider == cpr).unwrap_or(false));
        if let Some(c) = existing {
            let pc = self.pconns.get_mut(&c).unwrap();
            if stable {
                pc.stable_count += 1;
            } else {
                pc.unstable_count += 1;
            }
            return Some(c);
        }
        let id = ProviderConnId(self.next_pconn);
        self.next_pconn += 1;
        self.pconns.insert(
            id,
            ProviderConnection {
                id,
                provider: cpr,
                client,
                client_package: calling_package.to_string(),
                stable_count: if stable { 1 } else { 0 },
                unstable_count: if stable { 0 } else { 1 },
                waiting: false,
                dead: false,
            },
        );
        self.providers.get_mut(&cpr).unwrap().connections.push(id);
        self.prm(client).providers.con_providers.insert(id);
        if let Some(host) = self.providers[&cpr].proc {
            if self.pr(client).state.set_adj <= PERCEPTIBLE_LOW_APP_ADJ {
                self.touch_lru(host);
            }
        }
        Some(id)
    }

    /// `decProviderCountLocked`. Returns whether this was the last reference.
    fn dec_provider_count(
        &mut self,
        conn: Option<ProviderConnId>,
        cpr: ProviderId,
        token: Option<ExternalToken>,
        stable: bool,
        enforce_delay: bool,
    ) -> bool {
        let Some(cn) = conn else {
            if let (Some(t), Some(p)) = (token, self.providers.get_mut(&cpr)) {
                if let Some(n) = p.external_handles.get_mut(&t) {
                    *n -= 1;
                    if *n == 0 {
                        p.external_handles.remove(&t);
                    }
                }
            }
            return false;
        };
        let total = self.pconns.get(&cn).map(|c| c.total_ref_count()).unwrap_or(0);
        if total > 1 {
            let pc = self.pconns.get_mut(&cn).unwrap();
            if stable {
                pc.stable_count = pc.stable_count.saturating_sub(1);
            } else {
                pc.unstable_count = pc.unstable_count.saturating_sub(1);
            }
            return false;
        }
        if enforce_delay {
            let at = self.now + PROVIDER_RELEASE_DELAY;
            self.schedule(TimerKind::ProviderRemoval(cn, stable), at);
        } else {
            self.handle_provider_removal(cn, stable);
        }
        true
    }

    /// `handleProviderRemoval`.
    pub(crate) fn handle_provider_removal(&mut self, cn: ProviderConnId, stable: bool) {
        let Some(pc) = self.pconns.get_mut(&cn) else { return };
        if stable {
            pc.stable_count = pc.stable_count.saturating_sub(1);
        } else {
            pc.unstable_count = pc.unstable_count.saturating_sub(1);
        }
        if pc.total_ref_count() != 0 {
            return;
        }
        let (cpr, client) = (pc.provider, pc.client);
        self.pconns.remove(&cn);
        let now = self.now;
        let mut host: Option<ProcId> = None;
        if let Some(p) = self.providers.get_mut(&cpr) {
            p.connections.retain(|x| *x != cn);
            host = p.proc;
        }
        if let Some(c) = self.procs.get_mut(&client) {
            c.providers.con_providers.remove(&cn);
            if c.state.set_proc_state < PROCESS_STATE_LAST_ACTIVITY {
                if let Some(h) = host.and_then(|h| self.procs.get_mut(&h)) {
                    h.providers.last_provider_time = Some(now);
                }
            }
        }
        self.gc_provider(cpr);
    }

    fn gc_provider(&mut self, cpr: ProviderId) {
        let Some(p) = self.providers.get(&cpr) else { return };
        if p.connections.is_empty()
            && p.external_handles.is_empty()
            && p.proc.is_none()
            && p.launching_app.is_none()
            && !self.launching_providers.contains(&cpr)
            && !self.provider_is_mapped(cpr)
            && !self.procs.values().any(|x| x.providers.pub_providers.values().any(|y| *y == cpr))
        {
            self.providers.remove(&cpr);
        }
    }

    // ======================================================================================
    // publish / release
    // ======================================================================================

    /// `IActivityManager.publishContentProviders`: the app's providers are installed.
    pub fn publish_content_providers(
        &mut self,
        now: Millis,
        caller: ProcId,
        providers: Vec<PublishedProvider>,
    ) -> ProcResult<()> {
        self.op(now, |m| {
            if !m.procs.contains_key(&caller) {
                return Err(ProcError::Security("Unable to find app for caller when publishing content providers".into()));
            }
            for src in providers {
                let Some(&dst) = m.pr(caller).providers.pub_providers.get(&src.class_name) else {
                    continue;
                };
                let (comp, auths, user, pkg) = {
                    let d = &m.providers[&dst];
                    (d.info.name.clone(), d.info.authorities(), d.user_id, d.info.app.package_name.clone())
                };
                m.provider_by_class.insert((user, comp), dst);
                for a in auths {
                    m.provider_by_name.insert((user, a), dst);
                }
                let was_launching = m.launching_providers.contains(&dst);
                m.launching_providers.retain(|x| *x != dst);
                if was_launching {
                    m.cancel(&TimerKind::ProviderWait(dst));
                    m.cancel(&TimerKind::ProviderPublish(caller));
                }
                m.prm(caller).packages.insert(pkg);
                {
                    let d = m.providers.get_mut(&dst).unwrap();
                    d.provider = Some(src.provider);
                    d.proc = Some(caller);
                    d.launching_app = None;
                    d.restart_count = 0;
                }
                m.on_provider_publish_status(dst, true);
            }
            Ok(())
        })
    }

    /// `IActivityManager.refContentProvider(connection, stableDelta, unstableDelta)`.
    /// Returns false if the provider died (`conn.dead`).
    pub fn ref_content_provider(&mut self, now: Millis, conn: ProviderConnId, stable: i32, unstable: i32) -> ProcResult<bool> {
        self.op(now, |m| {
            let Some(pc) = m.pconns.get_mut(&conn) else {
                return Err(ProcError::NullPointer("connection is null".into()));
            };
            // android.app.skip_ref_content_provider is ON: nothing to adjust unless an unstable
            // reference is added or exists.
            if unstable <= 0 && pc.unstable_count == 0 {
                return Ok(false);
            }
            let s = pc.stable_count as i64 + stable as i64;
            if s < 0 {
                return Err(ProcError::IllegalState(format!("stableCount < 0: {}", s)));
            }
            let u = pc.unstable_count as i64 + unstable as i64;
            if u < 0 {
                return Err(ProcError::IllegalState(format!("unstableCount < 0: {}", u)));
            }
            if s + u <= 0 {
                return Err(ProcError::IllegalState(format!(
                    "ref counts can't go to zero here: stable={} unstable={}",
                    s, u
                )));
            }
            pc.stable_count = s as u32;
            pc.unstable_count = u as u32;
            Ok(!pc.dead)
        })
    }

    /// `IActivityManager.removeContentProvider(connection, stable)` (oneway): release one
    /// reference; the last one is dropped after `PROVIDER_RELEASE_DELAY`.
    pub fn remove_content_provider(&mut self, now: Millis, conn: ProviderConnId, stable: bool) -> ProcResult<()> {
        self.op(now, |m| {
            let Some(pc) = m.pconns.get(&conn) else {
                return Err(ProcError::NullPointer("connection is null".into()));
            };
            let cpr = pc.provider;
            m.dec_provider_count(Some(conn), cpr, None, stable, true);
            Ok(())
        })
    }

    /// `IActivityManager.removeContentProviderExternalAsUser`.
    pub fn remove_content_provider_external(&mut self, now: Millis, name: &str, token: ExternalToken, user: UserId) {
        self.op(now, |m| {
            let Some(&c) = m.provider_by_name.get(&(user, name.to_string())) else { return };
            if m.providers[&c].has_external_process_handles() {
                m.dec_provider_count(None, c, Some(token), true, false);
                m.gc_provider(c);
            }
        })
    }

    /// `IActivityManager.unstableProviderDied(connection)`: a client noticed the provider's
    /// binder died. `provider_alive` is the result of pinging it (the adapter does that).
    pub fn unstable_provider_died(&mut self, now: Millis, conn: ProviderConnId, provider_alive: bool) {
        self.op(now, |m| {
            let Some(pc) = m.pconns.get(&conn) else { return };
            let Some(cpr) = m.providers.get(&pc.provider) else { return };
            if cpr.provider.is_none() || provider_alive {
                return;
            }
            let Some(proc) = cpr.proc else { return };
            if m.procs.get(&proc).map(|p| p.thread.is_none()).unwrap_or(true) {
                return;
            }
            let pid = m.pr(proc).pid;
            m.kill_locked(proc, EXIT_REASON_OTHER, 0, "unstable content provider");
            m.handle_app_died(proc, pid, false, true);
        })
    }

    // ======================================================================================
    // process-side hooks
    // ======================================================================================

    /// `generateApplicationProvidersLocked`: create/attach provider records for a starting process.
    pub(crate) fn generate_application_providers(&mut self, app: ProcId) -> Vec<ProviderInfo> {
        let (name, uid, user) = {
            let p = self.pr(app);
            (p.process_name.clone(), p.uid, p.user_id)
        };
        let mut out = Vec::new();
        for cpi in self.pkgs.providers_for_process(&name, uid) {
            let singleton = cpi.flags & PROVIDER_FLAG_SINGLE_USER != 0;
            if singleton && user != USER_SYSTEM {
                continue;
            }
            let comp = cpi.name.clone();
            let cpr = match self.provider_by_class.get(&(user, comp.clone())).copied() {
                Some(c) => c,
                None => {
                    let id = ProviderId(self.next_provider);
                    self.next_provider += 1;
                    self.providers.insert(
                        id,
                        ProviderRecord {
                            id,
                            info: cpi.clone(),
                            uid: cpi.app.uid,
                            user_id: user,
                            proc: None,
                            launching_app: None,
                            provider: None,
                            connections: Vec::new(),
                            external_handles: Default::default(),
                            restart_count: 0,
                                    single_user: singleton,
                        },
                    );
                    self.provider_by_class.insert((user, comp), id);
                    id
                }
            };
            self.prm(app).providers.pub_providers.insert(cpi.name.class.clone(), cpr);
            self.prm(app).packages.insert(cpi.app.package_name.clone());
            out.push(cpi);
        }
        out
    }

    pub(crate) fn app_in_launching_providers(&self, app: ProcId) -> bool {
        self.launching_providers.iter().any(|c| self.providers.get(c).map(|p| p.launching_app == Some(app)).unwrap_or(false))
    }

    /// `cleanupAppInLaunchingProvidersLocked`: returns true if a launching provider with
    /// clients should be restarted in a new process.
    pub(crate) fn cleanup_app_in_launching_providers(&mut self, app: ProcId, mut always_bad: bool) -> bool {
        let mut restart = false;
        let launching: Vec<ProviderId> = self.launching_providers.iter().rev().copied().collect();
        let bad = self.procs.get(&app).map(|p| p.error.bad).unwrap_or(false);
        for c in launching {
            let Some(p) = self.providers.get_mut(&c) else { continue };
            if p.launching_app != Some(app) {
                continue;
            }
            p.restart_count += 1;
            if p.restart_count > PROVIDER_MAX_RETRY_COUNT {
                always_bad = true;
            }
            if !always_bad && !bad && self.providers[&c].has_connection_or_handle() {
                restart = true;
            } else {
                self.remove_dying_provider(app, c, true);
            }
        }
        restart
    }

    /// `ProcessProviderRecord.onCleanupApplicationRecordLocked` for a dead process.
    pub(crate) fn cleanup_providers_of_dead_process(&mut self, app: ProcId, allow_restart: bool) -> bool {
        let mut restart = false;
        let published: Vec<ProviderId> = self.pr(app).providers.pub_providers.values().copied().collect();
        let bad = self.pr(app).error.bad;
        for c in published {
            let Some(p) = self.providers.get(&c) else { continue };
            if p.proc != Some(app) {
                continue;
            }
            let always_remove = bad || !allow_restart;
            let in_launching = self.remove_dying_provider(app, c, always_remove);
            if !always_remove && in_launching && self.providers.get(&c).map(|p| p.has_connection_or_handle()).unwrap_or(false) {
                restart = true;
            }
            if let Some(p) = self.providers.get_mut(&c) {
                p.provider = None;
                p.proc = None;
            }
        }
        self.prm(app).providers.pub_providers.clear();
        self.cancel(&TimerKind::ProviderPublish(app));
        if self.cleanup_app_in_launching_providers(app, false) {
            restart = true;
        }
        // Unregister from connected providers.
        let conns: Vec<ProviderConnId> = self.pr(app).providers.con_providers.iter().copied().collect();
        for cn in conns {
            if let Some(pc) = self.pconns.remove(&cn) {
                if let Some(p) = self.providers.get_mut(&pc.provider) {
                    p.connections.retain(|x| *x != cn);
                }
                self.gc_provider(pc.provider);
            }
        }
        self.prm(app).providers.con_providers.clear();
        restart
    }

    /// `removeDyingProviderLocked`. Returns whether the provider stays in the launching list.
    fn remove_dying_provider(&mut self, proc: ProcId, c: ProviderId, mut always: bool) -> bool {
        let mut in_launching = self.launching_providers.contains(&c);
        if in_launching && !always {
            let p = self.providers.get_mut(&c).unwrap();
            p.restart_count += 1;
            if p.restart_count > PROVIDER_MAX_RETRY_COUNT {
                always = true;
            }
        }
        if !in_launching || always {
            self.providers.get_mut(&c).unwrap().launching_app = None;
            self.cancel(&TimerKind::ProviderWait(c));
            self.on_provider_publish_status(c, false);
            let (user, comp, auths) = {
                let p = &self.providers[&c];
                (p.user_id, p.info.name.clone(), p.info.authorities())
            };
            if self.provider_by_class.get(&(user, comp.clone())) == Some(&c) {
                self.provider_by_class.remove(&(user, comp));
            }
            for a in auths {
                if self.provider_by_name.get(&(user, a.clone())) == Some(&c) {
                    self.provider_by_name.remove(&(user, a));
                }
            }
        }
        // Clients of the dying provider.
        let conns: Vec<ProviderConnId> = self.providers.get(&c).map(|p| p.connections.clone()).unwrap_or_default();
        let provider_binder = self.providers.get(&c).and_then(|p| p.provider);
        for cn in conns.into_iter().rev() {
            let Some(pc) = self.pconns.get(&cn) else { continue };
            if pc.waiting && in_launching && !always {
                continue;
            }
            let capp = pc.client;
            let stable_count = pc.stable_count;
            let thread = self.procs.get(&capp).and_then(|p| p.thread);
            self.pconns.get_mut(&cn).unwrap().dead = true;
            if stable_count > 0 {
                let (persistent, pid) = self.procs.get(&capp).map(|p| (p.persistent, p.pid)).unwrap_or((true, 0));
                if !persistent && thread.is_some() && pid != 0 {
                    let pname = self.providers[&c].info.name.flatten_short();
                    let dying = self.procs.get(&proc).map(|p| p.process_name.clone()).unwrap_or_default();
                    self.kill_locked(
                        capp,
                        EXIT_REASON_DEPENDENCY_DIED,
                        0,
                        &format!("depends on provider {} in dying proc {}", pname, dying),
                    );
                }
            } else if let (Some(th), Some(pb)) = (thread, provider_binder) {
                self.emit(Effect::UnstableProviderDied { thread: th, provider: pb });
                if let Some(p) = self.providers.get_mut(&c) {
                    p.connections.retain(|x| *x != cn);
                }
                if let Some(cp) = self.procs.get_mut(&capp) {
                    cp.providers.con_providers.remove(&cn);
                }
                self.pconns.remove(&cn);
            }
        }
        if in_launching && always {
            self.launching_providers.retain(|x| *x != c);
            if let Some(p) = self.providers.get_mut(&c) {
                p.restart_count = 0;
            }
            in_launching = false;
        }
        in_launching
    }

    /// `CONTENT_PROVIDER_PUBLISH_TIMEOUT_MSG`: the process did not publish its providers.
    pub(crate) fn on_provider_publish_timeout(&mut self, app: ProcId) {
        if !self.procs.contains_key(&app) {
            return;
        }
        self.cleanup_app_in_launching_providers(app, true);
        let (pid, uid, name) = {
            let p = self.pr(app);
            (p.pid, p.uid, p.process_name.clone())
        };
        self.emit(Effect::AppNotResponding { proc: app, pid, uid, process_name: name, kind: AnrKind::ProviderPublish });
        self.remove_process_inner(app, true, "timeout publishing content providers");
    }

    /// `WAIT_FOR_CONTENT_PROVIDER_TIMEOUT_MSG`: waiting clients give up.
    pub(crate) fn on_provider_wait_timeout(&mut self, c: ProviderId) {
        if self.providers.contains_key(&c) {
            self.on_provider_publish_status(c, false);
        }
    }

    /// `ContentProviderRecord.onProviderPublishStatusLocked`: tell every client that was waiting
    /// for the provider (`conn.waiting`) whether it was published.
    fn on_provider_publish_status(&mut self, c: ProviderId, published: bool) {
        let conns: Vec<ProviderConnId> = self.providers[&c].connections.clone();
        let (authorities, user) = {
            let p = &self.providers[&c];
            (p.info.authority.clone(), p.user_id)
        };
        for cn in conns {
            let Some(pc) = self.pconns.get(&cn) else { continue };
            if !pc.waiting {
                continue;
            }
            let client = pc.client;
            if let Some(th) = self.procs.get(&client).and_then(|p| p.thread) {
                let holder = if published { Some(self.holder(c, Some(cn), false)) } else { None };
                self.emit(Effect::NotifyContentProviderPublishStatus {
                    thread: th,
                    holder,
                    authorities: authorities.clone(),
                    user,
                    published,
                });
            }
            self.pconns.get_mut(&cn).unwrap().waiting = false;
        }
    }
}
