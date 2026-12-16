//! `OomAdjuster` (process importance), uid state and observers, cached-process trimming and the
//! freezer policy (`CachedAppOptimizer`).
//!
//! The algorithm is a port of `OomAdjusterImpl` (the "modern" implementation that
//! android16-qpr2 ships as default, `OomAdjusterImpl.java`): every process gets its own initial
//! state from what it hosts/shows (`computeOomAdjLSP`), then states propagate from clients to
//! the processes they are bound to (`computeServiceHostOomAdjLSP`/`computeProviderHostOomAdjLSP`)
//! until nothing improves, then cached processes get their LRU slots (`applyLruAdjust`), excess
//! cached/empty processes are killed (`updateAndTrimProcessLSP`) and the result is applied
//! (`applyOomAdjLSP`): lmkd adj, sched group, uid records, freezer.
//!
//! Aconfig flags as in the shipped image (see docs/core/rbproc.md): `oomadjuster_prev_laddering` off,
//! `oomadjuster_vis_laddering` off, `cpu_time_capability_based_freeze_policy` ON (the freeze
//! policy is "no CPU-time capability"), `skip_unimportant_connections` off, `perceptible_tasks` off.

use std::collections::BTreeMap;

use crate::consts::*;
use crate::effects::*;
use crate::manager::*;
use crate::types::*;

/// One service record's contribution to its host's importance.
#[derive(Debug, Clone)]
struct HostedService {
    start_requested: bool,
    keep_warming: bool,
    last_activity: Millis,
    is_foreground: bool,
    fg_required: bool,
    fgs_type: i32,
    short_fgs_start: Option<Millis>,
}

impl ProcessManager {
    // ======================================================================================
    // entry point
    // ======================================================================================

    /// `OomAdjuster.updateOomAdjLocked` for all processes.
    pub(crate) fn update_oom_adj_all(&mut self) {
        self.adj_seq += 1;
        let now = self.now;
        let lru = self.lru_processes();
        // Only uids with an attached process take part (a pending start has no state yet).
        let live_uids: std::collections::BTreeSet<Uid> = lru.iter().map(|&p| self.pr(p).uid).collect();
        for (uid, u) in self.uids.iter_mut() {
            if live_uids.contains(uid) {
                u.reset();
            } else {
                u.cur_proc_state = PROCESS_STATE_NONEXISTENT;
            }
        }

        // Phase 1: each process on its own.
        for &id in lru.iter().rev() {
            self.compute_own(id, now);
        }
        // Phase 2: propagate from clients to hosts until nothing improves.
        self.propagate(&lru, now);

        // Phase 3: cached slots, trimming, apply.
        self.update_and_trim_and_apply(&lru, now);
        self.update_uids();

        // Time-based follow-ups.
        let next = self
            .procs
            .values()
            .filter(|p| p.is_running())
            .filter_map(|p| p.state.followup_update)
            .filter(|&t| t > now)
            .min();
        match next {
            Some(t) => self.schedule(TimerKind::OomFollowUp, t),
            None => self.cancel(&TimerKind::OomFollowUp),
        }
    }

    fn maybe_set_followup(&mut self, id: ProcId, at: Millis) {
        let now = self.now;
        if at <= now {
            return;
        }
        let r = self.prm(id);
        match r.state.followup_update {
            Some(cur) if cur <= at && cur > now => {}
            _ => r.state.followup_update = Some(at),
        }
    }

    fn is_top_process_state(&self) -> i32 {
        if self.awake { PROCESS_STATE_TOP } else { PROCESS_STATE_TOP_SLEEPING }
    }

    // ======================================================================================
    // phase 1: computeOomAdjLSP
    // ======================================================================================

    fn compute_own(&mut self, id: ProcId, now: Millis) {
        let cur_top = self.is_top_process_state();
        let awake = self.awake;
        let adj_seq = self.adj_seq;
        let is_top_app = self.top_app == Some(id);

        // ---- read-only snapshot ----
        let (
            running,
            pending_attach,
            max_adj,
            act,
            receiving,
            has_instr,
            exec_services,
            exec_fg,
            hosted,
            ext_provider,
            last_provider_time,
            set_proc_state,
            last_state_time,
            last_top_time,
            allowlisted,
            has_above_client,
            has_client_activities,
            treat_like_activity,
        ) = {
            let r = self.pr(id);
            let hosted: Vec<HostedService> = r
                .services
                .running_services
                .iter()
                .filter_map(|s| self.services.get(s))
                .map(|s| HostedService {
                    start_requested: s.start_requested,
                    keep_warming: s.keep_warming,
                    last_activity: s.last_activity,
                    is_foreground: s.is_foreground,
                    fg_required: s.fg_required,
                    fgs_type: s.foreground_service_type,
                    short_fgs_start: if s.is_short_fgs() { s.short_fgs_start } else { None },
                })
                .collect();
            let ext_provider = r
                .providers
                .pub_providers
                .values()
                .filter_map(|p| self.providers.get(p))
                .any(|p| p.has_external_process_handles());
            let has_above_client = r.services.connections.iter().filter_map(|c| self.conns.get(c)).any(|c| {
                c.has_flag(BIND_ABOVE_CLIENT)
                    && self.services.get(&c.service).and_then(|s| s.app) != Some(id)
            });
            let has_client_activities = r
                .services
                .running_services
                .iter()
                .filter_map(|s| self.services.get(s))
                .flat_map(|s| s.connections.values().flatten())
                .filter_map(|c| self.conns.get(c))
                .any(|c| {
                    c.client != id
                        && self.procs.get(&c.client).map(|p| p.activities.has_activities).unwrap_or(false)
                });
            let allowlisted = self.uids.get(&r.uid).map(|u| u.cur_allow_listed).unwrap_or(false);
            (
                r.is_running(),
                r.pending_finish_attach,
                r.state.max_adj,
                r.activities.clone(),
                r.receivers.receiving,
                r.instrumentation.is_some(),
                !r.services.executing_services.is_empty(),
                r.services.exec_services_fg,
                hosted,
                ext_provider,
                r.providers.last_provider_time,
                r.state.set_proc_state,
                r.state.last_state_time,
                r.state.last_top_time,
                allowlisted,
                has_above_client,
                has_client_activities,
                r.services.treat_like_activity,
            )
        };

        {
            let r = self.prm(id);
            r.state.followup_update = None;
            r.state.should_not_freeze = allowlisted;
            r.state.cur_cpu_reasons = CPU_TIME_REASON_NONE;
            r.state.cur_implicit_cpu_reasons = CPU_TIME_REASON_NONE;
        }

        if !running {
            let r = self.prm(id);
            r.state.adj_seq = adj_seq;
            r.state.cur_sched_group = SCHED_GROUP_BACKGROUND;
            r.state.cur_proc_state = PROCESS_STATE_CACHED_EMPTY;
            r.state.cur_raw_proc_state = PROCESS_STATE_CACHED_EMPTY;
            r.state.cur_adj = CACHED_APP_MAX_ADJ;
            r.state.cur_raw_adj = CACHED_APP_MAX_ADJ;
            r.state.completed_adj_seq = adj_seq;
            r.state.cur_capability = PROCESS_CAPABILITY_NONE;
            return;
        }

        // ---- persistent / fixed processes ----
        if max_adj <= FOREGROUND_APP_ADJ {
            let mut proc_state = PROCESS_STATE_PERSISTENT;
            let mut sched = SCHED_GROUP_DEFAULT;
            let mut adj_type = "fixed";
            let mut system_no_ui = true;
            if is_top_app {
                system_no_ui = false;
                sched = SCHED_GROUP_TOP_APP;
                adj_type = "pers-top-activity";
            } else if act.has_top_ui {
                system_no_ui = false;
                adj_type = "pers-top-ui";
            } else if act.visible {
                system_no_ui = false;
            }
            if !system_no_ui {
                if awake || act.running_remote_animation {
                    proc_state = PROCESS_STATE_PERSISTENT_UI;
                    sched = SCHED_GROUP_TOP_APP;
                } else {
                    proc_state = PROCESS_STATE_BOUND_FOREGROUND_SERVICE;
                    sched = SCHED_GROUP_RESTRICTED;
                }
            }
            let r = self.prm(id);
            r.state.adj_type = adj_type;
            r.state.adj_seq = adj_seq;
            r.state.cur_raw_adj = max_adj;
            r.state.has_foreground_activities = false;
            r.state.cur_sched_group = sched;
            r.state.cur_capability = PROCESS_CAPABILITY_ALL;
            r.state.cur_cpu_reasons = CPU_TIME_REASON_OTHER;
            r.state.cur_implicit_cpu_reasons = CPU_TIME_REASON_OTHER;
            r.state.cur_proc_state = proc_state;
            r.state.cur_raw_proc_state = proc_state;
            r.state.system_no_ui = system_no_ui;
            r.state.cur_adj = max_adj;
            r.state.completed_adj_seq = adj_seq;
            return;
        }

        self.prm(id).state.system_no_ui = false;

        // ---- ordinary processes ----
        let mut adj;
        let mut sched;
        let mut proc_state;
        let mut capability = PROCESS_CAPABILITY_NONE;
        let mut adj_type: &'static str;
        let mut has_visible_activities = false;

        if is_top_app && cur_top == PROCESS_STATE_TOP {
            adj = FOREGROUND_APP_ADJ;
            sched = SCHED_GROUP_TOP_APP;
            adj_type = "top-activity";
            has_visible_activities = true;
            proc_state = PROCESS_STATE_TOP;
        } else if act.running_remote_animation {
            adj = VISIBLE_APP_ADJ;
            sched = SCHED_GROUP_TOP_APP;
            adj_type = "running-remote-anim";
            proc_state = cur_top;
        } else if has_instr {
            adj = FOREGROUND_APP_ADJ;
            sched = SCHED_GROUP_DEFAULT;
            adj_type = "instrumentation";
            proc_state = PROCESS_STATE_FOREGROUND_SERVICE;
            capability |= PROCESS_CAPABILITY_BFSL;
        } else if let Some(group) = receiving {
            adj = FOREGROUND_APP_ADJ;
            sched = group;
            adj_type = "broadcast";
            proc_state = PROCESS_STATE_RECEIVER;
        } else if exec_services {
            adj = FOREGROUND_APP_ADJ;
            sched = if exec_fg { SCHED_GROUP_DEFAULT } else { SCHED_GROUP_BACKGROUND };
            adj_type = "exec-service";
            proc_state = PROCESS_STATE_SERVICE;
        } else if is_top_app {
            adj = FOREGROUND_APP_ADJ;
            sched = SCHED_GROUP_BACKGROUND;
            adj_type = "top-sleeping";
            proc_state = cur_top;
        } else {
            sched = SCHED_GROUP_BACKGROUND;
            adj = UNKNOWN_ADJ;
            proc_state = PROCESS_STATE_CACHED_EMPTY;
            adj_type = "cch-empty";
        }

        // Examine all non-top activities (OomAdjWindowCalculator).
        let mut foreground_activities = is_top_app;
        if !foreground_activities && act.has_activities {
            if act.visible {
                if adj > VISIBLE_APP_ADJ {
                    adj = VISIBLE_APP_ADJ;
                    adj_type = "vis-activity";
                }
                if proc_state > cur_top {
                    proc_state = cur_top;
                    adj_type = "vis-activity";
                }
                if sched < SCHED_GROUP_DEFAULT {
                    sched = SCHED_GROUP_DEFAULT;
                }
                foreground_activities = true;
                has_visible_activities = true;
            } else if act.paused {
                if adj > PERCEPTIBLE_APP_ADJ {
                    adj = PERCEPTIBLE_APP_ADJ;
                    adj_type = "pause-activity";
                }
                if proc_state > cur_top {
                    proc_state = cur_top;
                    adj_type = "pause-activity";
                }
                if sched < SCHED_GROUP_DEFAULT {
                    sched = SCHED_GROUP_DEFAULT;
                }
                foreground_activities = true;
                has_visible_activities = false;
            } else if act.stopping {
                if adj > PERCEPTIBLE_APP_ADJ {
                    adj = PERCEPTIBLE_APP_ADJ;
                    adj_type = "stop-activity";
                }
                if !act.stopping_finishing && proc_state > PROCESS_STATE_LAST_ACTIVITY {
                    proc_state = PROCESS_STATE_LAST_ACTIVITY;
                    adj_type = "stop-activity";
                }
                foreground_activities = true;
                has_visible_activities = false;
            } else {
                if proc_state > PROCESS_STATE_CACHED_ACTIVITY {
                    proc_state = PROCESS_STATE_CACHED_ACTIVITY;
                    adj_type = "cch-act";
                }
                // `perceptible_tasks` is off in the image: no perceptible-act adj.
                has_visible_activities = false;
            }
            // Visible apps get a slot by task layer: VISIBLE_APP_ADJ + min(layer, LAYER_MAX).
            if adj == VISIBLE_APP_ADJ {
                adj += act.min_task_layer.clamp(0, VISIBLE_APP_LAYER_MAX);
            }
        }

        if proc_state > PROCESS_STATE_CACHED_RECENT && act.has_recent_tasks {
            proc_state = PROCESS_STATE_CACHED_RECENT;
            adj_type = "cch-rec";
        }

        // ---- foreground services / overlay ui ----
        let has_fgs = hosted.iter().any(|s| s.is_foreground || s.fg_required);
        let has_non_short_fgs = hosted
            .iter()
            .any(|s| (s.is_foreground || s.fg_required) && s.fgs_type != FOREGROUND_SERVICE_TYPE_SHORT_SERVICE);
        let short_timeout = self.cfg.short_fgs_timeout + self.cfg.short_fgs_proc_state_extra_wait;
        let has_undemoted_short = hosted
            .iter()
            .any(|s| s.short_fgs_start.map(|t| now < t + short_timeout).unwrap_or(false));
        let has_short_fgs = has_fgs && (has_non_short_fgs || has_undemoted_short);
        if !has_non_short_fgs {
            // the procstate demotion of a short FGS is time based
            for s in &hosted {
                if let Some(t) = s.short_fgs_start {
                    self.maybe_set_followup(id, t + short_timeout);
                }
            }
        }
        let mut capability_from_fgs = 0;

        if adj > PERCEPTIBLE_APP_ADJ || proc_state > PROCESS_STATE_FOREGROUND_SERVICE {
            let mut chosen: Option<(&'static str, i32, i32)> = None;
            if has_fgs && has_non_short_fgs {
                chosen = Some(("fg-service", PERCEPTIBLE_APP_ADJ, PROCESS_STATE_FOREGROUND_SERVICE));
                capability_from_fgs |= PROCESS_CAPABILITY_BFSL;
            } else if has_short_fgs {
                chosen = Some((
                    "fg-service-short",
                    PERCEPTIBLE_MEDIUM_APP_ADJ + 1,
                    PROCESS_STATE_FOREGROUND_SERVICE,
                ));
            } else if act.has_overlay_ui {
                chosen = Some(("has-overlay-ui", PERCEPTIBLE_APP_ADJ, PROCESS_STATE_IMPORTANT_FOREGROUND));
            }
            if let Some((t, a, s)) = chosen {
                adj = a;
                proc_state = s;
                adj_type = t;
                sched = SCHED_GROUP_DEFAULT;
            }
        }

        // Recently-top app that moved to a foreground service keeps a better rank for a while.
        if has_fgs
            && adj > PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ
            && ((last_top_time != 0 && last_top_time + self.cfg.top_to_fgs_grace_duration > now)
                || set_proc_state <= PROCESS_STATE_TOP)
        {
            if has_non_short_fgs {
                adj = PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ;
                adj_type = "fg-service-act";
            } else {
                adj = PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ + 1;
                adj_type = "fg-service-short-act";
            }
            if last_top_time != 0 {
                self.maybe_set_followup(id, last_top_time + self.cfg.top_to_fgs_grace_duration);
            }
        }

        // Toast (forcing to important).
        if (adj > PERCEPTIBLE_APP_ADJ || proc_state > PROCESS_STATE_TRANSIENT_BACKGROUND)
            && act.forcing_to_important
        {
            adj = PERCEPTIBLE_APP_ADJ;
            proc_state = PROCESS_STATE_TRANSIENT_BACKGROUND;
            adj_type = "force-imp";
            sched = SCHED_GROUP_DEFAULT;
        }

        if act.is_heavy_weight {
            if adj > HEAVY_WEIGHT_APP_ADJ {
                adj = HEAVY_WEIGHT_APP_ADJ;
                sched = SCHED_GROUP_BACKGROUND;
                adj_type = "heavy";
            }
            if proc_state > PROCESS_STATE_HEAVY_WEIGHT {
                proc_state = PROCESS_STATE_HEAVY_WEIGHT;
                adj_type = "heavy";
            }
        }

        if act.is_home {
            if adj > HOME_APP_ADJ {
                adj = HOME_APP_ADJ;
                sched = SCHED_GROUP_BACKGROUND;
                adj_type = "home";
            }
            if proc_state > PROCESS_STATE_HOME {
                proc_state = PROCESS_STATE_HOME;
                adj_type = "home";
            }
        }

        if act.is_previous && act.has_activities {
            if proc_state >= PROCESS_STATE_LAST_ACTIVITY
                && set_proc_state == PROCESS_STATE_LAST_ACTIVITY
                && last_state_time + self.cfg.max_previous_time <= now
            {
                proc_state = PROCESS_STATE_LAST_ACTIVITY;
                sched = SCHED_GROUP_BACKGROUND;
                adj_type = "previous-expired";
            } else {
                if adj > PREVIOUS_APP_ADJ {
                    adj = PREVIOUS_APP_ADJ;
                    sched = SCHED_GROUP_BACKGROUND;
                    adj_type = "previous";
                }
                if proc_state > PROCESS_STATE_LAST_ACTIVITY {
                    proc_state = PROCESS_STATE_LAST_ACTIVITY;
                    adj_type = "previous";
                }
                let lst = if set_proc_state == PROCESS_STATE_LAST_ACTIVITY { last_state_time } else { now };
                self.maybe_set_followup(id, lst + self.cfg.max_previous_time);
            }
        }

        {
            let r = self.prm(id);
            r.state.cur_raw_adj = adj;
            r.state.cur_raw_proc_state = proc_state;
            r.state.has_started_services = false;
            r.state.adj_seq = adj_seq;
        }

        if act.is_backup_target {
            if adj > BACKUP_APP_ADJ {
                adj = BACKUP_APP_ADJ;
                if proc_state > PROCESS_STATE_TRANSIENT_BACKGROUND {
                    proc_state = PROCESS_STATE_TRANSIENT_BACKGROUND;
                }
                adj_type = "backup";
            }
            if proc_state > PROCESS_STATE_BACKUP {
                proc_state = PROCESS_STATE_BACKUP;
                adj_type = "backup";
            }
        }

        // ---- started services hosted here ----
        let mut has_started_services = false;
        for s in hosted.iter().rev() {
            if !(adj > FOREGROUND_APP_ADJ || sched == SCHED_GROUP_BACKGROUND || proc_state > PROCESS_STATE_TOP) {
                break;
            }
            if s.start_requested {
                has_started_services = true;
                if proc_state > PROCESS_STATE_SERVICE {
                    proc_state = PROCESS_STATE_SERVICE;
                    adj_type = "started-services";
                }
                if !s.keep_warming && act.has_shown_ui && !act.is_home {
                    if adj > SERVICE_ADJ {
                        adj_type = "cch-started-ui-services";
                    }
                } else {
                    if s.keep_warming || now < s.last_activity + self.cfg.max_service_inactivity {
                        if adj > SERVICE_ADJ {
                            adj = SERVICE_ADJ;
                            adj_type = "started-services";
                            self.maybe_set_followup(id, s.last_activity + self.cfg.max_service_inactivity);
                        }
                    }
                    if adj > SERVICE_ADJ {
                        adj_type = "cch-started-services";
                    }
                }
            }
            if s.is_foreground {
                // Capabilities from FGS (while-in-use assumed allowed; see README UNVERIFIED).
                if s.fgs_type & FOREGROUND_SERVICE_TYPE_LOCATION != 0 {
                    capability_from_fgs |= PROCESS_CAPABILITY_FOREGROUND_LOCATION;
                }
                capability_from_fgs |= PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL;
                if s.fgs_type & FOREGROUND_SERVICE_TYPE_CAMERA != 0 {
                    capability_from_fgs |= PROCESS_CAPABILITY_FOREGROUND_CAMERA;
                }
                if s.fgs_type & FOREGROUND_SERVICE_TYPE_MICROPHONE != 0 {
                    capability_from_fgs |= PROCESS_CAPABILITY_FOREGROUND_MICROPHONE;
                }
            }
        }
        // (`hasStartedServices` is set only if the loop saw it, as in the real code.)
        self.prm(id).state.has_started_services = has_started_services;

        // ---- providers hosted here ----
        if (adj > FOREGROUND_APP_ADJ || sched == SCHED_GROUP_BACKGROUND || proc_state > PROCESS_STATE_TOP)
            && ext_provider
        {
            if adj > FOREGROUND_APP_ADJ {
                adj = FOREGROUND_APP_ADJ;
                self.prm(id).state.cur_raw_adj = adj;
                sched = SCHED_GROUP_DEFAULT;
                adj_type = "ext-provider";
            }
            if proc_state > PROCESS_STATE_IMPORTANT_FOREGROUND {
                proc_state = PROCESS_STATE_IMPORTANT_FOREGROUND;
                self.prm(id).state.cur_raw_proc_state = proc_state;
            }
        }

        if let Some(lpt) = last_provider_time {
            if lpt + self.cfg.content_provider_retain_time > now {
                if adj > PREVIOUS_APP_ADJ {
                    adj = PREVIOUS_APP_ADJ;
                    sched = SCHED_GROUP_BACKGROUND;
                    adj_type = "recent-provider";
                    self.maybe_set_followup(id, lpt + self.cfg.content_provider_retain_time);
                }
                if proc_state > PROCESS_STATE_LAST_ACTIVITY {
                    proc_state = PROCESS_STATE_LAST_ACTIVITY;
                    adj_type = "recent-provider";
                    self.maybe_set_followup(id, lpt + self.cfg.content_provider_retain_time);
                }
            }
        }

        if proc_state >= PROCESS_STATE_CACHED_EMPTY {
            if has_client_activities {
                proc_state = PROCESS_STATE_CACHED_ACTIVITY_CLIENT;
                adj_type = "cch-client-act";
            } else if treat_like_activity {
                proc_state = PROCESS_STATE_CACHED_ACTIVITY;
                adj_type = "cch-as-act";
            }
        }

        // Service B list: the second third of the service-adj processes. Without PSS data the
        // `isLastMemoryLevelNormal` path never forces; adj stays SERVICE_ADJ here and the LRU
        // pass moves processes beyond the first third to SERVICE_B_ADJ.
        // (mNewNumAServiceProcs bookkeeping is done in `update_and_trim_and_apply`.)

        if has_fgs {
            capability |= capability_from_fgs;
        }
        capability |= default_capability(proc_state, has_instr);
        // getCpuCapability / getImplicitCpuCapability (cpu_time_capability_based_freeze_policy is on)
        if allowlisted || foreground_activities || exec_services || has_fgs || receiving.is_some() || has_instr {
            capability |= PROCESS_CAPABILITY_CPU_TIME;
            self.prm(id).state.cur_cpu_reasons |= CPU_TIME_REASON_OTHER;
        }
        if adj < self.cfg.freezer_cutoff_adj || max_adj < self.cfg.freezer_cutoff_adj {
            capability |= PROCESS_CAPABILITY_IMPLICIT_CPU_TIME;
            self.prm(id).state.cur_implicit_cpu_reasons |= CPU_TIME_REASON_OTHER;
        }
        if proc_state > PROCESS_STATE_BOUND_FOREGROUND_SERVICE {
            capability &= !PROCESS_CAPABILITY_BFSL;
        }

        if pending_attach {
            // keep the hard-coded startup values until finishAttachApplication
            self.set_attaching_states_from_oom(id);
            let r = self.prm(id);
            r.state.adj_seq = adj_seq;
            r.state.completed_adj_seq = adj_seq;
            return;
        }

        {
            let r = self.prm(id);
            r.state.cur_capability = capability;
            if has_visible_activities {
                r.state.last_invisible_time = 0;
            } else if r.state.last_invisible_time == 0 {
                r.state.last_invisible_time = now;
            }
            r.state.has_foreground_activities = foreground_activities;
            r.state.has_visible_activities = has_visible_activities;
            r.state.completed_adj_seq = adj_seq;
            r.state.adj_type = adj_type;
        }
        let _ = has_above_client;
        let sched = self.set_intermediate_adj(id, adj, sched, has_above_client);
        self.set_intermediate_proc_state(id, proc_state);
        self.set_intermediate_sched_group(id, sched);
    }

    fn set_attaching_states_from_oom(&mut self, id: ProcId) {
        // Same as `ProcessManager::set_attaching_states` (lifecycle) but callable from the loop.
        let awake = self.awake;
        let r = self.prm(id);
        let mut group = SCHED_GROUP_DEFAULT;
        let mut state = PROCESS_STATE_CACHED_EMPTY;
        let mut cap = PROCESS_CAPABILITY_CPU_TIME | PROCESS_CAPABILITY_IMPLICIT_CPU_TIME;
        if r.state.has_foreground_activities {
            if awake {
                group = SCHED_GROUP_TOP_APP;
                state = PROCESS_STATE_TOP;
            }
            cap = PROCESS_CAPABILITY_ALL;
        }
        r.state.cur_sched_group = group;
        r.state.cur_proc_state = state;
        r.state.cur_raw_proc_state = state;
        r.state.cur_capability = cap;
        r.state.cur_adj = FOREGROUND_APP_ADJ;
        r.state.cur_raw_adj = FOREGROUND_APP_ADJ;
    }

    /// `setIntermediateAdjLSP`: returns the (possibly raised) sched group.
    fn set_intermediate_adj(&mut self, id: ProcId, adj: i32, mut sched: i32, has_above_client: bool) -> i32 {
        let r = self.prm(id);
        r.state.cur_raw_adj = adj;
        let mut adj = apply_bind_above_client_to_adj(has_above_client, adj);
        if adj > r.state.max_adj {
            adj = r.state.max_adj;
            if adj <= PERCEPTIBLE_LOW_APP_ADJ {
                sched = SCHED_GROUP_DEFAULT;
            }
        }
        r.state.cur_adj = adj;
        sched
    }

    fn set_intermediate_proc_state(&mut self, id: ProcId, proc_state: i32) {
        let r = self.prm(id);
        r.state.cur_proc_state = proc_state;
        r.state.cur_raw_proc_state = proc_state;
    }

    /// `setIntermediateSchedGroupLSP`: bound-fg processes are restricted when the screen is off.
    fn set_intermediate_sched_group(&mut self, id: ProcId, mut sched: i32) {
        let awake = self.awake;
        let r = self.prm(id);
        if r.state.cur_proc_state >= PROCESS_STATE_BOUND_FOREGROUND_SERVICE && !awake && sched > SCHED_GROUP_RESTRICTED {
            sched = SCHED_GROUP_RESTRICTED;
        }
        r.state.cur_sched_group = sched;
    }

    // ======================================================================================
    // phase 2: propagation along bindings
    // ======================================================================================

    fn propagate(&mut self, lru: &[ProcId], now: Millis) {
        use std::collections::VecDeque;
        let mut queue: VecDeque<ProcId> = lru.iter().rev().copied().collect();
        let mut queued: std::collections::BTreeSet<ProcId> = queue.iter().copied().collect();
        let mut budget = 64 * (lru.len() + 4) * 8;
        while let Some(client) = queue.pop_front() {
            queued.remove(&client);
            if budget == 0 {
                break;
            }
            budget -= 1;
            // service connections where `client` is the client
            let conns: Vec<ConnId> = self.pr(client).services.connections.iter().copied().collect();
            for cid in conns {
                let Some(cr) = self.conns.get(&cid) else { continue };
                let Some(sr) = self.services.get(&cr.service) else { continue };
                let host = if sr.info.flags & SERVICE_FLAG_ISOLATED_PROCESS != 0 {
                    sr.isolation_host_proc.or(sr.app)
                } else {
                    sr.app
                };
                let Some(host) = host else { continue };
                if host == client || !self.procs.get(&host).map(|h| h.is_running()).unwrap_or(false) {
                    continue;
                }
                if self.compute_service_host(cid, host, client, now) && queued.insert(host) {
                    queue.push_back(host);
                }
            }
            // provider connections where `client` is the client
            let pconns: Vec<ProviderConnId> = self.pr(client).providers.con_providers.iter().copied().collect();
            for pcid in pconns {
                let Some(pc) = self.pconns.get(&pcid) else { continue };
                let Some(prov) = self.providers.get(&pc.provider) else { continue };
                let Some(host) = prov.proc else { continue };
                if host == client || !self.procs.get(&host).map(|h| h.is_running()).unwrap_or(false) {
                    continue;
                }
                if self.compute_provider_host(pcid, host, client) && queued.insert(host) {
                    queue.push_back(host);
                }
            }
        }
    }

    /// `computeServiceHostOomAdjLSP(cr, app=host, client)`. Returns true when the host's state improved.
    fn compute_service_host(&mut self, cid: ConnId, host: ProcId, client: ProcId, now: Millis) -> bool {
        if self.pr(host).pending_finish_attach {
            return false;
        }
        let cr = self.conns.get(&cid).unwrap().clone();
        let (mut client_adj, mut client_proc_state, client_sched, client_cap, client_cached, client_should_not_freeze) = {
            let c = self.pr(client);
            (
                c.state.cur_raw_adj,
                c.state.cur_raw_proc_state,
                c.state.cur_sched_group,
                c.state.cur_capability,
                c.state.cur_adj >= CACHED_APP_MIN_ADJ,
                c.state.should_not_freeze,
            )
        };
        let client_is_system = client_proc_state < PROCESS_STATE_TOP;
        let client_raw_proc_state = client_proc_state;
        let (client_cur_proc_state, client_cpu, client_implicit) = {
            let c = self.pr(client);
            (c.state.cur_proc_state, c.state.cur_cpu_reasons, c.state.cur_implicit_cpu_reasons)
        };

        let (
            mut adj,
            mut proc_state,
            mut sched,
            mut capability,
            host_has_shown_ui,
            host_is_home,
            host_isolated,
            host_is_cached,
        ) = {
            let h = self.pr(host);
            (
                h.state.cur_raw_adj,
                h.state.cur_raw_proc_state,
                h.state.cur_sched_group,
                h.state.cur_capability,
                h.activities.has_shown_ui,
                h.activities.is_home,
                h.isolated,
                h.state.cur_adj >= CACHED_APP_MIN_ADJ,
            )
        };
        let prev_raw_adj = adj;
        let prev_proc_state = proc_state;
        let prev_sched = sched;
        let prev_cap = capability;
        let service_last_activity = self.services.get(&cr.service).map(|s| s.last_activity).unwrap_or(0);
        let service_instance = self.services.get(&cr.service).map(|s| s.name.clone());
        let _ = service_instance;

        let mut adj_type: Option<&'static str> = None;
        let mut tracked_proc_state = false;
        let mut should_not_freeze_host = false;

        if client_should_not_freeze {
            should_not_freeze_host = true;
        }

        // BFSL from client: procstates above FGS always carry it, otherwise the client's own.
        if client_cur_proc_state < PROCESS_STATE_FOREGROUND_SERVICE {
            capability |= PROCESS_CAPABILITY_BFSL;
        } else if client_cap & PROCESS_CAPABILITY_BFSL != 0 {
            capability |= PROCESS_CAPABILITY_BFSL;
        }

        // CPU-time capabilities travel over every binding unless BIND_ALLOW_FREEZE.
        let transmission: u8 = if cr.has_flag(BIND_ALLOW_FREEZE) {
            0
        } else if cr.has_flag(BIND_SIMULATE_ALLOW_FREEZE) {
            2
        } else {
            1
        };
        let (cpu_caps, cpu_r, implicit_r) = cpu_caps_from_client(client_cap, client_cpu, client_implicit, transmission);
        capability |= cpu_caps;
        {
            let h = self.prm(host);
            h.state.cur_cpu_reasons |= cpu_r;
            h.state.cur_implicit_cpu_reasons |= implicit_r;
        }

        if cr.not_has_flag(BIND_WAIVE_PRIORITY) {
            if cr.has_flag(BIND_INCLUDE_CAPABILITIES) {
                capability |= client_cap;
            }
            // Network capabilities (power-restricted: only when the client is not already
            // BFGS-or-better unless asked; user-restricted: only for IMPORTANT_FOREGROUND or better and asked).
            if client_cap & PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK != 0 {
                if client_raw_proc_state <= PROCESS_STATE_BOUND_FOREGROUND_SERVICE {
                    if cr.has_flag(BIND_BYPASS_POWER_NETWORK_RESTRICTIONS) {
                        capability |= PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK;
                    }
                } else {
                    capability |= PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK;
                }
            }
            if client_cap & PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK != 0
                && client_raw_proc_state <= PROCESS_STATE_IMPORTANT_FOREGROUND
                && cr.has_flag(BIND_BYPASS_USER_NETWORK_RESTRICTIONS)
            {
                capability |= PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK;
            }
            if client_proc_state >= PROCESS_STATE_CACHED_ACTIVITY {
                client_proc_state = PROCESS_STATE_CACHED_EMPTY;
            }
            if cr.has_flag(BIND_ALLOW_OOM_MANAGEMENT) {
                if client_adj < CACHED_APP_MIN_ADJ {
                    should_not_freeze_host = true;
                }
                if host_has_shown_ui && !host_is_home {
                    if adj > client_adj {
                        adj_type = Some("cch-bound-ui-services");
                    }
                    client_adj = adj;
                    client_proc_state = proc_state;
                } else if now >= service_last_activity + self.cfg.max_service_inactivity {
                    if adj > client_adj {
                        adj_type = Some("cch-bound-services");
                    }
                    client_adj = adj;
                }
            }
            if adj > client_adj {
                if host_has_shown_ui && !host_is_home && client_adj > CACHING_UI_SERVICE_CLIENT_ADJ_THRESHOLD {
                    if adj >= CACHED_APP_MIN_ADJ {
                        adj_type = Some("cch-bound-ui-services");
                    }
                } else {
                    let mut lb_adj = VISIBLE_APP_ADJ;
                    let new_adj;
                    if cr.has_flag(BIND_ABOVE_CLIENT | BIND_IMPORTANT) {
                        if client_adj >= PERSISTENT_SERVICE_ADJ {
                            new_adj = client_adj;
                        } else {
                            new_adj = PERSISTENT_SERVICE_ADJ;
                            sched = SCHED_GROUP_DEFAULT;
                            proc_state = PROCESS_STATE_PERSISTENT;
                            tracked_proc_state = true;
                        }
                    } else if cr.has_flag(BIND_NOT_PERCEPTIBLE)
                        && client_adj <= PERCEPTIBLE_APP_ADJ
                        && { lb_adj = PERCEPTIBLE_LOW_APP_ADJ; adj >= lb_adj }
                    {
                        // (the Java assigns lbAdj inside the condition, so it sticks even when the
                        // comparison fails; the blocks reproduce that)
                        new_adj = PERCEPTIBLE_LOW_APP_ADJ;
                    } else if cr.has_flag(BIND_ALMOST_PERCEPTIBLE)
                        && cr.not_has_flag(BIND_NOT_FOREGROUND)
                        && client_adj < PERCEPTIBLE_APP_ADJ
                        && { lb_adj = PERCEPTIBLE_APP_ADJ; adj >= lb_adj }
                    {
                        new_adj = PERCEPTIBLE_APP_ADJ + 1;
                    } else if cr.has_flag(BIND_ALMOST_PERCEPTIBLE)
                        && cr.has_flag(BIND_NOT_FOREGROUND)
                        && client_adj < PERCEPTIBLE_APP_ADJ
                        && { lb_adj = PERCEPTIBLE_MEDIUM_APP_ADJ + 2; adj >= lb_adj }
                    {
                        new_adj = PERCEPTIBLE_MEDIUM_APP_ADJ + 2;
                    } else if cr.has_flag(BIND_NOT_VISIBLE)
                        && client_adj < PERCEPTIBLE_APP_ADJ
                        && { lb_adj = PERCEPTIBLE_APP_ADJ; adj >= lb_adj }
                    {
                        new_adj = PERCEPTIBLE_APP_ADJ;
                    } else if client_adj >= PERCEPTIBLE_APP_ADJ {
                        new_adj = client_adj;
                    } else if cr.has_flag(BIND_TREAT_LIKE_VISIBLE_FOREGROUND_SERVICE)
                        && client_adj <= VISIBLE_APP_ADJ
                        && adj > VISIBLE_APP_ADJ
                    {
                        new_adj = VISIBLE_APP_ADJ;
                    } else if adj > VISIBLE_APP_ADJ {
                        new_adj = client_adj.max(lb_adj);
                    } else {
                        new_adj = adj;
                    }
                    let mut new_adj = new_adj;
                    if new_adj == client_adj && host_isolated {
                        new_adj = client_adj + 1;
                    }
                    if adj > new_adj {
                        adj = new_adj;
                        adj_type = Some("service");
                    }
                }
            }
            if cr.not_has_flag(BIND_NOT_FOREGROUND | BIND_IMPORTANT_BACKGROUND) {
                if client_sched > sched {
                    if cr.has_flag(BIND_IMPORTANT) {
                        sched = client_sched;
                    } else {
                        sched = SCHED_GROUP_DEFAULT;
                    }
                }
                if client_proc_state < PROCESS_STATE_TOP {
                    if cr.has_flag(BIND_TREAT_LIKE_VISIBLE_FOREGROUND_SERVICE) {
                        client_proc_state = PROCESS_STATE_FOREGROUND_SERVICE;
                    } else if cr.has_flag(BIND_FOREGROUND_SERVICE) {
                        client_proc_state = PROCESS_STATE_BOUND_FOREGROUND_SERVICE;
                    } else if self.awake && cr.has_flag(BIND_FOREGROUND_SERVICE_WHILE_AWAKE) {
                        client_proc_state = PROCESS_STATE_BOUND_FOREGROUND_SERVICE;
                    } else {
                        client_proc_state = PROCESS_STATE_IMPORTANT_FOREGROUND;
                    }
                } else if client_proc_state == PROCESS_STATE_TOP {
                    client_proc_state = PROCESS_STATE_BOUND_TOP;
                    if cr.has_flag(BIND_INCLUDE_CAPABILITIES) {
                        capability |= client_cap;
                    }
                }
            } else if cr.not_has_flag(BIND_IMPORTANT_BACKGROUND) {
                if client_proc_state < PROCESS_STATE_TRANSIENT_BACKGROUND {
                    client_proc_state = PROCESS_STATE_TRANSIENT_BACKGROUND;
                }
            } else if client_proc_state < PROCESS_STATE_IMPORTANT_BACKGROUND {
                client_proc_state = PROCESS_STATE_IMPORTANT_BACKGROUND;
            }

            if cr.has_flag(BIND_SCHEDULE_LIKE_TOP_APP) && client_is_system {
                sched = SCHED_GROUP_TOP_APP;
            }
            let _ = tracked_proc_state;

            if proc_state > client_proc_state {
                proc_state = client_proc_state;
                if adj_type.is_none() {
                    adj_type = Some("service");
                }
            }
        } else {
            // BIND_WAIVE_PRIORITY: only the freezer is affected.
            if client_adj < CACHED_APP_MIN_ADJ {
                should_not_freeze_host = true;
            }
        }

        if cr.has_flag(BIND_TREAT_LIKE_ACTIVITY) {
            self.prm(host).services.treat_like_activity = true;
            if client_proc_state <= PROCESS_STATE_CACHED_ACTIVITY && proc_state > PROCESS_STATE_CACHED_ACTIVITY {
                proc_state = PROCESS_STATE_CACHED_ACTIVITY;
                adj_type = Some("cch-as-act");
            }
        }
        if cr.has_flag(BIND_ADJUST_WITH_ACTIVITY) && cr.activity_visible && adj > FOREGROUND_APP_ADJ {
            adj = FOREGROUND_APP_ADJ;
            if cr.not_has_flag(BIND_NOT_FOREGROUND) {
                if cr.has_flag(BIND_IMPORTANT) {
                    sched = SCHED_GROUP_TOP_APP_BOUND;
                } else {
                    sched = SCHED_GROUP_DEFAULT;
                }
            }
            adj_type = Some("service");
        }

        capability |= default_capability(proc_state, self.pr(host).instrumentation.is_some());
        if proc_state > PROCESS_STATE_BOUND_FOREGROUND_SERVICE {
            capability &= !PROCESS_CAPABILITY_BFSL;
        }

        let _ = (client_cached, host_is_cached);
        let mut updated = adj < prev_raw_adj || proc_state < prev_proc_state || sched > prev_sched;
        // cpu_time_capability_based_freeze_policy: CPU capabilities take part in the comparison.
        if capability != prev_cap && (capability & prev_cap) == prev_cap {
            updated = true;
        }
        if should_not_freeze_host && !self.pr(host).state.should_not_freeze {
            self.prm(host).state.should_not_freeze = true;
            updated = true;
        }
        if adj_type.is_some() && (adj < prev_raw_adj || proc_state < prev_proc_state) {
            self.prm(host).state.adj_type = adj_type.unwrap();
        }

        if adj < prev_raw_adj {
            let has_above = self.has_above_client(host);
            let new_sched = self.set_intermediate_adj(host, adj, sched, has_above);
            sched = new_sched;
        }
        if proc_state < prev_proc_state {
            self.set_intermediate_proc_state(host, proc_state);
        }
        if sched > prev_sched {
            self.set_intermediate_sched_group(host, sched);
        }
        self.prm(host).state.cur_capability = capability;
        updated
    }

    fn has_above_client(&self, id: ProcId) -> bool {
        self.pr(id).services.connections.iter().filter_map(|c| self.conns.get(c)).any(|c| {
            c.has_flag(BIND_ABOVE_CLIENT) && self.services.get(&c.service).and_then(|s| s.app) != Some(id)
        })
    }

    /// `computeProviderHostOomAdjLSP`.
    fn compute_provider_host(&mut self, pcid: ProviderConnId, host: ProcId, client: ProcId) -> bool {
        if self.pr(host).pending_finish_attach || client == host {
            return false;
        }
        let (client_adj, mut client_proc_state, client_sched, client_cap, client_should_not_freeze, client_cur_ps) = {
            let c = self.pr(client);
            (
                c.state.cur_raw_adj,
                c.state.cur_raw_proc_state,
                c.state.cur_sched_group,
                c.state.cur_capability,
                c.state.should_not_freeze,
                c.state.cur_proc_state,
            )
        };
        let (mut adj, mut proc_state, mut sched, mut capability, host_shown_ui, host_home) = {
            let h = self.pr(host);
            (
                h.state.cur_raw_adj,
                h.state.cur_raw_proc_state,
                h.state.cur_sched_group,
                h.state.cur_capability,
                h.activities.has_shown_ui,
                h.activities.is_home,
            )
        };
        let (prev_adj, prev_ps, prev_sched, prev_cap) = (adj, proc_state, sched, capability);
        let _ = pcid;

        if client_cur_ps < PROCESS_STATE_FOREGROUND_SERVICE || client_cap & PROCESS_CAPABILITY_BFSL != 0 {
            capability |= PROCESS_CAPABILITY_BFSL;
        }
        {
            let (cc, cr_, ci) = {
                let c = self.pr(client);
                (c.state.cur_capability, c.state.cur_cpu_reasons, c.state.cur_implicit_cpu_reasons)
            };
            let (caps, r1, r2) = cpu_caps_from_client(cc, cr_, ci, 1);
            capability |= caps;
            let h = self.prm(host);
            h.state.cur_cpu_reasons |= r1;
            h.state.cur_implicit_cpu_reasons |= r2;
        }
        if client_proc_state >= PROCESS_STATE_CACHED_ACTIVITY {
            client_proc_state = PROCESS_STATE_CACHED_EMPTY;
        }
        let mut should_not_freeze = false;
        if client_should_not_freeze {
            should_not_freeze = true;
        }
        let mut adj_type: Option<&'static str> = None;
        if adj > client_adj {
            if host_shown_ui && !host_home && client_adj > PERCEPTIBLE_APP_ADJ {
                adj_type = Some("cch-ui-provider");
            } else {
                adj = client_adj.max(FOREGROUND_APP_ADJ);
                adj_type = Some("provider");
            }
        }
        if client_proc_state <= PROCESS_STATE_FOREGROUND_SERVICE {
            if adj_type.is_none() {
                adj_type = Some("provider");
            }
            if client_proc_state == PROCESS_STATE_TOP {
                client_proc_state = PROCESS_STATE_BOUND_TOP;
            } else {
                client_proc_state = PROCESS_STATE_BOUND_FOREGROUND_SERVICE;
            }
        }
        if proc_state > client_proc_state {
            proc_state = client_proc_state;
        }
        if client_sched > sched {
            sched = SCHED_GROUP_DEFAULT;
        }
        if proc_state > PROCESS_STATE_BOUND_FOREGROUND_SERVICE {
            capability &= !PROCESS_CAPABILITY_BFSL;
        }

        let mut updated = adj < prev_adj || proc_state < prev_ps || sched > prev_sched;
        if capability != prev_cap && (capability & prev_cap) == prev_cap {
            updated = true;
        }
        if should_not_freeze && !self.pr(host).state.should_not_freeze {
            self.prm(host).state.should_not_freeze = true;
            updated = true;
        }
        if adj_type.is_some() && (adj < prev_adj || proc_state < prev_ps) {
            self.prm(host).state.adj_type = adj_type.unwrap();
        }
        if adj < prev_adj {
            let has_above = self.has_above_client(host);
            sched = self.set_intermediate_adj(host, adj, sched, has_above);
        }
        if proc_state < prev_ps {
            self.set_intermediate_proc_state(host, proc_state);
        }
        if sched > prev_sched {
            self.set_intermediate_sched_group(host, sched);
        }
        self.prm(host).state.cur_capability = capability;
        updated
    }

    // ======================================================================================
    // phase 3: cached slots, trimming, apply
    // ======================================================================================

    fn update_and_trim_and_apply(&mut self, lru: &[ProcId], now: Millis) {
        // ---- counts (current round) ----
        let mut num_non_cached = 0i32;
        let mut num_cached_hidden = 0i32;
        for &id in lru {
            let r = self.pr(id);
            if r.pending_finish_attach {
                continue;
            }
            match r.state.cur_proc_state {
                PROCESS_STATE_CACHED_ACTIVITY | PROCESS_STATE_CACHED_ACTIVITY_CLIENT => num_cached_hidden += 1,
                PROCESS_STATE_CACHED_EMPTY => {}
                _ => num_non_cached += 1,
            }
        }

        // ---- service B split ----
        // The first third (rounded down, min 0) of SERVICE_ADJ processes stay A; the rest go to B.
        let mut service_procs: Vec<ProcId> = lru
            .iter()
            .rev()
            .copied()
            .filter(|&id| self.pr(id).state.cur_adj == SERVICE_ADJ && self.pr(id).state.max_adj > SERVICE_ADJ)
            .collect();
        let n_services = service_procs.len();
        let mut a_count = 0usize;
        for id in service_procs.drain(..) {
            let is_b = a_count > n_services / 3;
            if is_b {
                self.prm(id).state.service_b = true;
                self.prm(id).state.cur_adj = SERVICE_B_ADJ;
                self.prm(id).state.cur_raw_adj = SERVICE_B_ADJ;
            } else {
                self.prm(id).state.service_b = false;
                a_count += 1;
            }
        }

        self.apply_lru_adjust(lru, num_non_cached, num_cached_hidden);

        // ---- trimming ----
        let kill_excess = self.cfg.kill_excess_cached;
        let empty_limit = if kill_excess { self.cfg.max_empty_processes() } else { i32::MAX };
        let cached_limit = if kill_excess {
            self.cfg.max_cached_processes - self.cfg.max_empty_processes()
        } else {
            i32::MAX
        };
        let old_time = now.saturating_sub(self.cfg.max_empty_time);
        let mut num_cached = 0i32;
        let mut num_cached_extra_group = 0i32;
        let mut num_empty = 0i32;
        let mut last_group = 0;
        let mut last_group_uid = 0;
        // `fix_apply_oomadj_order` is off in the image: processes are applied newest first, in the
        // same pass that counts and trims them (`updateAndTrimProcessLSP`).
        for &id in lru.iter().rev() {
            {
                let r = self.pr(id);
                if r.killed_by_am || !r.is_running() {
                    continue;
                }
                if r.state.completed_adj_seq == self.adj_seq {
                    self.apply_oom_adj(id, now);
                }
            }
            let r = self.pr(id);
            if r.pending_finish_attach {
                self.update_app_uid_rec(id);
                continue;
            }
            let psr_group = r.services.connection_group;
            let mut kill: Option<&'static str> = None;
            match r.state.cur_proc_state {
                PROCESS_STATE_CACHED_ACTIVITY | PROCESS_STATE_CACHED_ACTIVITY_CLIENT => {
                    num_cached += 1;
                    if psr_group != 0 {
                        if last_group_uid == r.uid && last_group == psr_group {
                            num_cached_extra_group += 1;
                        } else {
                            last_group_uid = r.uid;
                            last_group = psr_group;
                        }
                    } else {
                        last_group_uid = 0;
                        last_group = 0;
                    }
                    if num_cached - num_cached_extra_group > cached_limit {
                        kill = Some("too many cached");
                    }
                }
                PROCESS_STATE_CACHED_EMPTY => {
                    if num_empty > self.cfg.trim_empty_processes() && r.state.last_activity_time < old_time {
                        kill = Some("empty for too long");
                    } else {
                        num_empty += 1;
                        if num_empty > empty_limit {
                            kill = Some("too many empty");
                        }
                    }
                }
                _ => {}
            }
            if kill.is_none() && r.isolated && r.services.running_services.is_empty() && r.isolated_entry_point.is_none() {
                kill = Some("isolated not needed");
            }
            if let Some(why) = kill {
                self.kill_locked(id, EXIT_REASON_OTHER, 0, why);
            }
            // (the isolated-not-needed kill skips the uid update, as in the real else-branch)
            if kill != Some("isolated not needed") {
                self.update_app_uid_rec(id);
            }
        }
    }

    /// `applyLruAdjust`: assign slots to visible/previous/cached/empty processes.
    fn apply_lru_adjust(&mut self, lru: &[ProcId], num_non_cached: i32, num_cached_hidden: i32) {
        let num_lru = lru.len() as i32;
        let mut next_visible = VISIBLE_APP_ADJ;
        let mut next_previous = PREVIOUS_APP_ADJ;
        let mut cur_cached_adj = CACHED_APP_MIN_ADJ;
        let mut next_cached_adj = cur_cached_adj + CACHED_APP_IMPORTANCE_LEVELS * 2;
        let mut cur_cached_imp_adj = 0;
        let mut cur_empty_adj = CACHED_APP_MIN_ADJ + CACHED_APP_IMPORTANCE_LEVELS;
        let mut next_empty_adj = cur_empty_adj + CACHED_APP_IMPORTANCE_LEVELS * 2;
        let slots = self.cfg.num_slots();
        let cached_process_limit = self.cfg.max_cached_processes - self.cfg.max_empty_processes();
        let mut num_empty = num_lru - num_non_cached - num_cached_hidden;
        if num_empty > cached_process_limit {
            num_empty = cached_process_limit;
        }
        let cached_factor = ((if num_cached_hidden > 0 { num_cached_hidden + slots - 1 } else { 1 }) / slots).max(1);
        let empty_factor = ((num_empty + slots - 1) / slots).max(1);
        let mut step_cached = -1;
        let mut step_empty = -1;
        let mut last_group = 0;
        let mut last_group_importance = 0;
        let mut last_group_uid = 0;

        for &id in lru.iter().rev() {
            let (cur_adj, killed, running, proc_state, uid, group, importance, has_above) = {
                let r = self.pr(id);
                (
                    r.state.cur_adj,
                    r.killed_by_am,
                    r.is_running(),
                    r.state.cur_proc_state,
                    r.uid,
                    r.services.connection_group,
                    r.services.connection_importance,
                    self.has_above_client(id),
                )
            };
            if (VISIBLE_APP_ADJ..=VISIBLE_APP_MAX_ADJ).contains(&cur_adj) {
                self.prm(id).state.cur_adj = next_visible;
                next_visible = (next_visible + 1).min(VISIBLE_APP_MAX_ADJ);
            } else if (PREVIOUS_APP_ADJ..=PREVIOUS_APP_MAX_ADJ).contains(&cur_adj) {
                self.prm(id).state.cur_adj = next_previous;
                next_previous = (next_previous + 1).min(PREVIOUS_APP_MAX_ADJ);
            } else if !killed && running && cur_adj >= UNKNOWN_ADJ {
                match proc_state {
                    PROCESS_STATE_LAST_ACTIVITY
                    | PROCESS_STATE_CACHED_ACTIVITY
                    | PROCESS_STATE_CACHED_ACTIVITY_CLIENT
                    | PROCESS_STATE_CACHED_RECENT => {
                        let mut in_group = false;
                        if group != 0 {
                            if last_group_uid == uid && last_group == group {
                                if importance > last_group_importance {
                                    last_group_importance = importance;
                                    if cur_cached_adj < next_cached_adj && cur_cached_adj < CACHED_APP_MAX_ADJ {
                                        cur_cached_imp_adj += 1;
                                    }
                                }
                                in_group = true;
                            } else {
                                last_group_uid = uid;
                                last_group = group;
                                last_group_importance = importance;
                            }
                        }
                        if !in_group && cur_cached_adj != next_cached_adj {
                            step_cached += 1;
                            cur_cached_imp_adj = 0;
                            if step_cached >= cached_factor {
                                step_cached = 0;
                                cur_cached_adj = next_cached_adj;
                                next_cached_adj += CACHED_APP_IMPORTANCE_LEVELS * 2;
                                if next_cached_adj > CACHED_APP_MAX_ADJ {
                                    next_cached_adj = CACHED_APP_MAX_ADJ;
                                }
                            }
                        }
                        let raw = cur_cached_adj + cur_cached_imp_adj;
                        let r = self.prm(id);
                        r.state.cur_raw_adj = raw;
                        r.state.cur_adj = apply_bind_above_client_to_adj(has_above, raw);
                    }
                    _ => {
                        if cur_empty_adj != next_empty_adj {
                            step_empty += 1;
                            if step_empty >= empty_factor {
                                step_empty = 0;
                                cur_empty_adj = next_empty_adj;
                                next_empty_adj += CACHED_APP_IMPORTANCE_LEVELS * 2;
                                if next_empty_adj > CACHED_APP_MAX_ADJ {
                                    next_empty_adj = CACHED_APP_MAX_ADJ;
                                }
                            }
                        }
                        let r = self.prm(id);
                        r.state.cur_raw_adj = cur_empty_adj;
                        r.state.cur_adj = apply_bind_above_client_to_adj(has_above, cur_empty_adj);
                    }
                }
            }
        }
    }

    /// `updateAppUidRecLSP`.
    fn update_app_uid_rec(&mut self, id: ProcId) {
        let (uid, proc_state, cap, has_fgs, adj, instant) = {
            let r = self.pr(id);
            let has_fgs = r
                .services
                .running_services
                .iter()
                .filter_map(|s| self.services.get(s))
                .any(|s| s.is_foreground || s.fg_required);
            (r.uid, r.state.cur_proc_state, r.state.cur_capability, has_fgs, r.state.cur_adj, r.info.is_instant_app)
        };
        if let Some(u) = self.uids.get_mut(&uid) {
            u.ephemeral = instant;
            if u.cur_proc_state > proc_state {
                u.cur_proc_state = proc_state;
            }
            if has_fgs {
                u.has_foreground_services = true;
            }
            u.cur_capability |= cap;
            if adj < u.cur_best_adj {
                u.cur_best_adj = adj;
            }
        }
    }

    /// `applyOomAdjLSP`.
    fn apply_oom_adj(&mut self, id: ProcId, now: Millis) {
        let (pid, uid, cur_adj, cur_raw_adj, cur_sched, cur_ps, cur_cap, has_fg_act, waiting_to_kill, receiving, started) = {
            let r = self.pr(id);
            (
                r.pid,
                r.uid,
                r.state.cur_adj,
                r.state.cur_raw_adj,
                r.state.cur_sched_group,
                r.state.cur_proc_state,
                r.state.cur_capability,
                r.state.has_foreground_activities,
                r.waiting_to_kill.clone(),
                r.receivers.receiving.is_some(),
                r.state.has_started_services,
            )
        };
        self.prm(id).state.set_raw_adj = cur_raw_adj;

        if cur_adj != self.pr(id).state.set_adj {
            self.emit(Effect::SetOomAdj { pid, uid, adj: cur_adj });
            self.prm(id).state.set_adj = cur_adj;
            if let Some(u) = self.uids.get_mut(&uid) {
                u.proc_adj_changed = true;
            }
        }

        if waiting_to_kill.is_some() && !receiving && is_proc_state_background(cur_ps) && !started {
            let why = waiting_to_kill.unwrap();
            self.kill_locked(id, EXIT_REASON_USER_REQUESTED, 0, &why);
            return;
        } else if self.pr(id).state.set_sched_group != cur_sched {
            self.prm(id).state.set_sched_group = cur_sched;
            self.emit(Effect::SetSchedGroup { pid, uid, group: cur_sched });
        }

        if self.pr(id).state.rep_foreground_activities != has_fg_act {
            self.prm(id).state.rep_foreground_activities = has_fg_act;
            self.emit(Effect::ForegroundActivitiesChanged { pid, uid, foreground: has_fg_act });
        }

        self.update_app_freeze_state(id, false);

        let set_ps = self.pr(id).state.set_proc_state;
        if set_ps != cur_ps {
            let set_important = set_ps < PROCESS_STATE_SERVICE;
            let cur_important = cur_ps < PROCESS_STATE_SERVICE;
            let r = self.prm(id);
            if set_ps == PROCESS_STATE_NONEXISTENT || (proc_states_differ_for_mem(cur_ps, set_ps)) {
                r.state.last_state_time = now;
            }
            if set_important && !cur_important {
                r.state.when_unimportant = now;
            }
            // maybeUpdateLastTopTime
            if set_ps <= PROCESS_STATE_TOP && cur_ps > PROCESS_STATE_TOP {
                r.state.last_top_time = now;
            }
            r.state.set_proc_state = cur_ps;
        }
        if cur_cap != self.pr(id).state.set_capability {
            self.prm(id).state.set_capability = cur_cap;
        }
        let cached = cur_adj >= CACHED_APP_MIN_ADJ;
        if cached && !self.pr(id).state.set_cached {
            self.prm(id).state.last_cached_time = now;
        }
        self.prm(id).state.set_cached = cached;
    }

    // ======================================================================================
    // uids
    // ======================================================================================

    /// `OomAdjuster.updateUidsLSP`: diff each uid's current state against the last reported one
    /// and emit `Effect::UidChanged` for what observers care about.
    fn update_uids(&mut self) {
        let now = self.now;
        let settle = self.cfg.background_settle_time;
        let uids: Vec<Uid> = self.uids.keys().copied().collect();
        let mut became_idle: Vec<Uid> = Vec::new();
        for uid in uids {
            let Some(u) = self.uids.get_mut(&uid) else { continue };
            if u.cur_proc_state == PROCESS_STATE_NONEXISTENT {
                continue;
            }
            let changed = u.set_proc_state != u.cur_proc_state
                || u.set_capability != u.cur_capability
                || u.set_allow_listed != u.cur_allow_listed
                || u.proc_adj_changed;
            if !changed {
                continue;
            }
            let mut change = 0u32;
            let mut schedule_idle = false;
            if is_proc_state_background(u.cur_proc_state) && !u.cur_allow_listed {
                if !is_proc_state_background(u.set_proc_state) || u.set_allow_listed || u.last_background_time == 0 {
                    u.last_background_time = now;
                    schedule_idle = true;
                }
                if u.idle && !u.set_idle {
                    change |= UID_CHANGE_IDLE;
                    if u.set_proc_state != PROCESS_STATE_NONEXISTENT {
                        became_idle.push(uid);
                    }
                }
            } else {
                if u.idle {
                    change |= UID_CHANGE_ACTIVE;
                    u.idle = false;
                }
                u.last_background_time = 0;
                u.last_idle_time = 0;
            }
            let was_cached = u.set_proc_state > PROCESS_STATE_RECEIVER;
            let is_cached = u.cur_proc_state > PROCESS_STATE_RECEIVER;
            if was_cached != is_cached || u.set_proc_state == PROCESS_STATE_NONEXISTENT {
                change |= if is_cached { UID_CHANGE_CACHED } else { UID_CHANGE_UNCACHED };
            }
            if u.set_capability != u.cur_capability {
                change |= UID_CHANGE_CAPABILITY;
            }
            if u.set_proc_state != u.cur_proc_state {
                change |= UID_CHANGE_PROCSTATE;
            }
            if u.proc_adj_changed {
                change |= UID_CHANGE_PROCADJ;
            }
            u.set_proc_state = u.cur_proc_state;
            u.set_capability = u.cur_capability;
            u.set_allow_listed = u.cur_allow_listed;
            u.set_idle = u.idle;
            u.proc_adj_changed = false;
            let ev = UidChange {
                uid,
                change,
                proc_state: u.set_proc_state,
                proc_state_seq: u.proc_state_seq,
                capability: u.set_capability,
                ephemeral: u.ephemeral,
            };
            if change != 0 {
                self.emit(Effect::UidChanged(ev));
            }
            if schedule_idle && !self.has_timer(&TimerKind::IdleUids) {
                self.schedule(TimerKind::IdleUids, now + settle);
            }
        }
        for uid in became_idle {
            if self.stop_in_background(uid) {
                self.rerun_oom = true;
            }
        }
    }

    /// `OomAdjuster.idleUidsLocked` (`IDLE_UIDS_MSG`).
    pub(crate) fn idle_uids(&mut self) {
        let now = self.now;
        let settle = self.cfg.background_settle_time;
        let max_bg_time = now.saturating_sub(settle);
        let mut next_time: Option<Millis> = None;
        let uids: Vec<Uid> = self.uids.keys().copied().collect();
        let mut stop: Vec<Uid> = Vec::new();
        for uid in uids {
            let Some(u) = self.uids.get_mut(&uid) else { continue };
            let bg = u.last_background_time;
            let idle_time_if_still_idle = if u.idle { u.last_idle_time } else { 0 };
            if bg > 0 && (!u.idle || idle_time_if_still_idle == 0) {
                if bg <= max_bg_time {
                    u.idle = true;
                    u.set_idle = true;
                    u.last_idle_time = now;
                    stop.push(uid);
                } else if next_time.map(|t| bg < t).unwrap_or(true) {
                    next_time = Some(bg);
                }
            }
        }
        for uid in stop {
            // doStopUidLocked
            self.stop_in_background(uid);
            if let Some(u) = self.uids.get(&uid) {
                let ev = UidChange {
                    uid,
                    change: UID_CHANGE_IDLE | UID_CHANGE_PROCSTATE,
                    proc_state: u.set_proc_state,
                    proc_state_seq: u.proc_state_seq,
                    capability: u.set_capability,
                    ephemeral: u.ephemeral,
                };
                self.emit(Effect::UidChanged(ev));
            }
        }
        if let Some(bg) = next_time {
            self.schedule(TimerKind::IdleUids, bg + settle);
        }
    }

    // ======================================================================================
    // background check
    // ======================================================================================

    /// `ActivityManagerService.getAppStartModeLOSP`: may an app's services be started now?
    /// Returns an `APP_START_MODE_*`.
    pub fn app_start_mode(
        &self,
        uid: Uid,
        package: &str,
        target_sdk: i32,
        calling_pid: Pid,
        always_restrict: bool,
        disabled_only: bool,
        forced_standby: bool,
    ) -> i32 {
        if self.pending_top_uids.contains(&uid) {
            return APP_START_MODE_NORMAL;
        }
        let rec = self.uids.get(&uid);
        if rec.is_none() || always_restrict || forced_standby || rec.map(|r| r.idle).unwrap_or(false) {
            let ephemeral = match rec {
                None => self.perms.is_package_ephemeral(user_id_of(uid), package),
                Some(r) => r.ephemeral,
            };
            if ephemeral {
                return APP_START_MODE_DISABLED;
            }
            if disabled_only {
                return APP_START_MODE_NORMAL;
            }
            let mode = if always_restrict {
                self.app_restricted_in_background(uid, package, target_sdk)
            } else {
                self.app_services_restricted_in_background(uid, package, target_sdk)
            };
            if mode == APP_START_MODE_DELAYED && calling_pid >= 0 {
                if let Some(&caller) = self.by_pid.get(&calling_pid) {
                    if !is_proc_state_background(self.pr(caller).state.cur_proc_state) {
                        return APP_START_MODE_NORMAL;
                    }
                }
            }
            return mode;
        }
        APP_START_MODE_NORMAL
    }

    /// `appServicesRestrictedInBackgroundLOSP`.
    fn app_services_restricted_in_background(&self, uid: Uid, package: &str, target_sdk: i32) -> i32 {
        if self.pkgs.is_package_persistent(package) {
            return APP_START_MODE_NORMAL;
        }
        if self.perms.background_check_exempt(uid, package) {
            return APP_START_MODE_NORMAL;
        }
        self.app_restricted_in_background(uid, package, target_sdk)
    }

    /// `appRestrictedInBackgroundLOSP`.
    fn app_restricted_in_background(&self, uid: Uid, package: &str, target_sdk: i32) -> i32 {
        if target_sdk >= SDK_O {
            return APP_START_MODE_DELAYED_RIGID;
        }
        match self.perms.run_in_background_mode(uid, package) {
            0 => {
                if self.cfg.force_background_check
                    && !(uid < FIRST_APPLICATION_UID)
                    && !self.perms.background_check_exempt(uid, package)
                {
                    APP_START_MODE_DELAYED
                } else {
                    APP_START_MODE_NORMAL
                }
            }
            1 => APP_START_MODE_DELAYED,
            _ => APP_START_MODE_DELAYED_RIGID,
        }
    }

    // ======================================================================================
    // freezer (CachedAppOptimizer)
    // ======================================================================================

    /// `OomAdjuster.getFreezePolicy` with `cpu_time_capability_based_freeze_policy` ON (as shipped):
    /// a process is freezable exactly when it has neither `CPU_TIME` nor `IMPLICIT_CPU_TIME`.
    /// (Cached processes bound by a client that has CPU capabilities inherit them over the binding.)
    fn freeze_policy(&self, id: ProcId) -> bool {
        self.pr(id).state.cur_capability & ALL_CPU_TIME_CAPABILITIES == 0
    }

    /// `updateAppFreezeStateLSP` + `CachedAppOptimizer`: freeze cached processes after the
    /// debounce, unfreeze when they become important again.
    fn update_app_freeze_state(&mut self, id: ProcId, _immediate: bool) {
        if !self.cfg.use_freezer {
            return;
        }
        let now = self.now;
        let policy = self.freeze_policy(id);
        let (frozen, pending, pid) = {
            let r = self.pr(id);
            (r.freezer.frozen, r.freezer.pending_freeze, r.pid)
        };
        if pid <= 0 {
            return;
        }
        if policy {
            if !frozen && !pending {
                // freezeAppAsyncLSP: delay by the debounce, never earlier than earliestFreezableTime
                let debounce = self.cfg.freezer_debounce_timeout;
                let r = self.prm(id);
                r.freezer.earliest_freezable_time = r.freezer.earliest_freezable_time.max(now + debounce);
                let at = r.freezer.earliest_freezable_time;
                r.freezer.pending_freeze = true;
                r.freezer.freeze_at = at;
                self.schedule(TimerKind::Freeze(id), at);
            }
        } else if frozen || pending {
            self.unfreeze_locked(id, UnfreezeReason::OomAdj);
        }
    }

    pub(crate) fn on_freeze_timer(&mut self, id: ProcId) {
        let Some(r) = self.procs.get(&id) else { return };
        if !r.freezer.pending_freeze {
            return;
        }
        let now = self.now;
        if r.freezer.earliest_freezable_time > now {
            // The earliest-freezable time moved (unfreezeTemporarily): wait for it.
            let at = r.freezer.earliest_freezable_time;
            self.prm(id).freezer.freeze_at = at;
            self.schedule(TimerKind::Freeze(id), at);
            return;
        }
        self.prm(id).freezer.pending_freeze = false;
        if !self.freeze_policy(id) {
            return;
        }
        let (pid, uid) = {
            let r = self.pr(id);
            (r.pid, r.uid)
        };
        let r = self.prm(id);
        r.freezer.frozen = true;
        r.freezer.freeze_unfreeze_time = now;
        self.emit(Effect::FreezeProcess { pid, uid, proc: id });
    }

    fn unfreeze_locked(&mut self, id: ProcId, reason: UnfreezeReason) {
        let now = self.now;
        let (was_frozen, pid, uid) = {
            let r = self.pr(id);
            (r.freezer.frozen, r.pid, r.uid)
        };
        self.cancel(&TimerKind::Freeze(id));
        let r = self.prm(id);
        r.freezer.pending_freeze = false;
        if was_frozen {
            r.freezer.frozen = false;
            r.freezer.freeze_unfreeze_time = now;
            self.emit(Effect::UnfreezeProcess { pid, uid, proc: id, reason });
        }
    }

    /// `CachedAppOptimizer.unfreezeTemporarily`: the process just got work (binder call, bind,
    /// provider access, broadcast): keep it out of the freezer for at least the debounce time.
    pub fn unfreeze_temporarily(&mut self, now: Millis, proc: ProcId, reason: UnfreezeReason) {
        self.op(now, |m| m.unfreeze_temporarily_inner(proc, reason))
    }

    pub(crate) fn unfreeze_temporarily_inner(&mut self, id: ProcId, reason: UnfreezeReason) {
        if !self.cfg.use_freezer || !self.procs.contains_key(&id) {
            return;
        }
        let now = self.now;
        let debounce = self.cfg.freezer_debounce_timeout;
        let (frozen, pending) = {
            let r = self.prm(id);
            r.freezer.earliest_freezable_time = r.freezer.earliest_freezable_time.max(now + debounce);
            (r.freezer.frozen, r.freezer.pending_freeze)
        };
        if frozen || pending {
            let at = self.pr(id).freezer.earliest_freezable_time;
            self.unfreeze_locked(id, reason);
            if self.freeze_policy(id) {
                let r = self.prm(id);
                r.freezer.pending_freeze = true;
                r.freezer.freeze_at = at;
                self.schedule(TimerKind::Freeze(id), at);
            }
        }
    }

    /// The Host could not freeze the process (pending binder transactions): retry after the
    /// debounce (`handleBinderFreezerFailure` with the binder freezer disabled).
    pub fn freeze_failed(&mut self, now: Millis, proc: ProcId) {
        self.op(now, |m| {
            if !m.procs.contains_key(&proc) {
                return;
            }
            m.unfreeze_locked(proc, UnfreezeReason::BinderTxns);
            if m.freeze_policy(proc) {
                let at = m.now + m.cfg.freezer_debounce_timeout;
                let r = m.prm(proc);
                r.freezer.earliest_freezable_time = at;
                r.freezer.pending_freeze = true;
                r.freezer.freeze_at = at;
                m.schedule(TimerKind::Freeze(proc), at);
            }
        })
    }
}

/// `OomAdjuster.getDefaultCapability` (+ `NetworkPolicyManager.getDefaultProcessNetworkCapabilities`).
fn default_capability(proc_state: i32, has_instrumentation: bool) -> i32 {
    let network = match proc_state {
        PROCESS_STATE_PERSISTENT
        | PROCESS_STATE_PERSISTENT_UI
        | PROCESS_STATE_TOP
        | PROCESS_STATE_BOUND_TOP
        | PROCESS_STATE_FOREGROUND_SERVICE
        | PROCESS_STATE_BOUND_FOREGROUND_SERVICE => {
            PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK | PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK
        }
        _ => PROCESS_CAPABILITY_NONE,
    };
    let base = match proc_state {
        PROCESS_STATE_PERSISTENT | PROCESS_STATE_PERSISTENT_UI | PROCESS_STATE_TOP => PROCESS_CAPABILITY_ALL,
        PROCESS_STATE_BOUND_TOP => {
            if has_instrumentation {
                PROCESS_CAPABILITY_BFSL | PROCESS_CAPABILITY_ALL_IMPLICIT
            } else {
                PROCESS_CAPABILITY_BFSL
            }
        }
        PROCESS_STATE_FOREGROUND_SERVICE => {
            if has_instrumentation {
                PROCESS_CAPABILITY_ALL_IMPLICIT
            } else {
                PROCESS_CAPABILITY_NONE
            }
        }
        _ => PROCESS_CAPABILITY_NONE,
    };
    base | network
}

/// `OomAdjuster.getCpuCapabilitiesFromClient`: the CPU-time capabilities a binding transmits
/// (`transmission`: 0 none, 1 normal, 2 legacy) and the resulting reasons.
fn cpu_caps_from_client(client_cap: i32, client_cpu: u32, client_implicit: u32, transmission: u8) -> (i32, u32, u32) {
    if transmission == 0 {
        return (0, CPU_TIME_REASON_NONE, CPU_TIME_REASON_NONE);
    }
    let caps = client_cap & ALL_CPU_TIME_CAPABILITIES;
    let mut cpu = CPU_TIME_REASON_NONE;
    let mut implicit = CPU_TIME_REASON_NONE;
    if caps & PROCESS_CAPABILITY_CPU_TIME != 0 {
        cpu = if client_cpu == CPU_TIME_REASON_TRANSMITTED_LEGACY || transmission == 2 {
            CPU_TIME_REASON_TRANSMITTED_LEGACY
        } else {
            CPU_TIME_REASON_TRANSMITTED
        };
    }
    if caps & PROCESS_CAPABILITY_IMPLICIT_CPU_TIME != 0 {
        implicit = if client_implicit == CPU_TIME_REASON_TRANSMITTED_LEGACY || transmission == 2 {
            CPU_TIME_REASON_TRANSMITTED_LEGACY
        } else {
            CPU_TIME_REASON_TRANSMITTED
        };
    }
    (caps, cpu, implicit)
}

/// `OomAdjuster.applyBindAboveClientToAdj`.
pub(crate) fn apply_bind_above_client_to_adj(has_above_client: bool, mut adj: i32) -> i32 {
    if has_above_client {
        if adj < FOREGROUND_APP_ADJ {
            // system process: never dropped
        } else if adj < VISIBLE_APP_ADJ {
            adj = VISIBLE_APP_ADJ;
        } else if adj < PERCEPTIBLE_APP_ADJ {
            adj = PERCEPTIBLE_APP_ADJ;
        } else if adj < PERCEPTIBLE_LOW_APP_ADJ {
            adj = PERCEPTIBLE_LOW_APP_ADJ;
        } else if adj < SERVICE_ADJ {
            adj = SERVICE_ADJ;
        } else if adj < CACHED_APP_MIN_ADJ {
            adj = CACHED_APP_MIN_ADJ;
        } else if adj < CACHED_APP_MAX_ADJ {
            adj += 1;
        }
    }
    adj
}

/// `ProcessList.procStatesDifferForMem`.
fn proc_states_differ_for_mem(a: i32, b: i32) -> bool {
    mem_state(a) != mem_state(b)
}
fn mem_state(ps: i32) -> i32 {
    // ProcessList.sProcStateToProcMem indexed by procState:
    // PROC_MEM_PERSISTENT=0, TOP=1, IMPORTANT=2, SERVICE=3, CACHED=4
    match ps {
        0 | 1 => 0,
        2 | 4 | 12 => 1,
        3 | 5..=9 | 13 => 2,
        10 => 3,
        _ => 4,
    }
}

#[allow(dead_code)]
fn _unused(_: &BTreeMap<u8, u8>) {}
