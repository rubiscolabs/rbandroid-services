//! Toast queue (`NotificationManagerService.enqueueToast/cancelToast/finishToken`,
//! `ToastRecord`, `TextToastRecord`, `CustomToastRecord`).
//!
//! One toast is shown at a time. Time is driven by [`ToastQueue::tick`]: a shown toast stays for
//! `SHORT_DELAY` (2 s) / `LONG_DELAY` (3.5 s), plus 333 ms for a text toast's "in" animation and 250 ms
//! when the previous toast was a text toast (its "out" animation), exactly like
//! `scheduleDurationReachedLocked`.

use std::collections::{HashMap, HashSet};

use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::host::{Caller, CallbackRef, Effect, Host, ToastContent, ToastHide, ToastShow, ToastToken};

#[derive(Debug, Clone)]
pub(crate) struct ToastRecord {
    pub uid: i32,
    pub pid: i32,
    pub pkg: String,
    pub token: ToastToken,
    pub window_token: u64,
    pub display_id: i32,
    pub duration: i32,
    pub is_system_toast: bool,
    pub content: ToastContent,
}

impl ToastRecord {
    fn is_text(&self) -> bool {
        matches!(self.content, ToastContent::Text { .. })
    }
    /// `isAppRendered`: custom toasts only.
    fn is_app_rendered(&self) -> bool {
        !self.is_text()
    }
}

/// Snapshot of a queued toast for tests / debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastInfo {
    pub package: String,
    pub token: ToastToken,
    pub is_system_toast: bool,
    pub shown: bool,
    pub is_text: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ToastQueue {
    queue: Vec<ToastRecord>,
    current_shown: bool,
    /// When the shown toast's duration is reached (elapsed ms).
    duration_deadline: Option<i64>,
    next_window_token: u64,
    /// `scheduleKillTokenTimeout`: (deadline, window token, display).
    kill_timers: Vec<(i64, u64, i32)>,
    /// `MultiRateLimiter` events per `(user, package)`.
    events: HashMap<(i32, String), Vec<i64>>,
    rate_limiting_disabled_uids: HashSet<i32>,
}

impl ToastQueue {
    pub fn snapshot(&self) -> Vec<ToastInfo> {
        self.queue
            .iter()
            .enumerate()
            .map(|(i, r)| ToastInfo {
                package: r.pkg.clone(),
                token: r.token,
                is_system_toast: r.is_system_toast,
                shown: i == 0 && self.current_shown,
                is_text: r.is_text(),
            })
            .collect()
    }

    pub fn set_rate_limiting_enabled(&mut self, uid: i32, enabled: bool, user_id: i32, pkgs: &[String]) {
        if enabled {
            self.rate_limiting_disabled_uids.remove(&uid);
            for p in pkgs {
                self.events.remove(&(user_id, p.clone()));
            }
        } else {
            self.rate_limiting_disabled_uids.insert(uid);
        }
    }

    fn index_of(&self, pkg: &str, token: ToastToken) -> Option<usize> {
        self.queue.iter().position(|r| r.pkg == pkg && r.token == token)
    }

    /// `MultiRateLimiter.isWithinQuota`.
    fn is_within_quota(&self, user_id: i32, pkg: &str, now: i64) -> bool {
        let Some(ev) = self.events.get(&(user_id, pkg.to_string())) else { return true };
        TOAST_RATE_LIMITS.iter().all(|&(count, window)| ev.iter().filter(|&&t| now - t < window).count() < count)
    }

    fn note_event(&mut self, user_id: i32, pkg: &str, now: i64) {
        let v = self.events.entry((user_id, pkg.to_string())).or_default();
        v.push(now);
        let max_window = TOAST_RATE_LIMITS.iter().map(|&(_, w)| w).max().unwrap_or(0);
        v.retain(|&t| now - t < max_window);
    }

    /// `blockToast`: a custom toast of a background app targeting R+ is not allowed.
    fn block_toast(host: &dyn Host, r_target_sdk: i32, is_system: bool, app_rendered: bool, in_fg: bool) -> bool {
        let _ = host;
        app_rendered && !is_system && !in_fg && r_target_sdk >= TARGET_SDK_R
    }

    fn target_sdk(host: &dyn Host, pkg: &str, uid: i32) -> i32 {
        host.package_info(pkg, user_id_of_uid(uid)).map_or(0, |p| p.target_sdk)
    }

    /// `enqueueToast` / `enqueueTextToast`. `notifications_enabled` is
    /// `areNotificationsEnabledForPackage(pkg, uid)`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        token: ToastToken,
        content: ToastContent,
        duration: i32,
        display_id: i32,
        is_system_caller: bool,
        notifications_enabled: bool,
    ) -> NResult<bool> {
        // checkCallerIsSameApp(pkg)
        if !(caller.uid == ROOT_UID && pkg == ROOT_PKG) && !host.package_for_uid(caller.uid, pkg) {
            return Err(NotifyError::security(format!("Package {pkg} is not owned by uid {}", caller.uid)));
        }
        let is_system_toast = is_system_caller || pkg == PLATFORM_PACKAGE_NAME;
        let app_rendered = matches!(content, ToastContent::Custom { .. });
        let user_id = user_id_of_uid(caller.uid);

        // checkCanEnqueueToast
        let suspended = host.is_package_suspended(pkg, user_id);
        let app_is_foreground = host.is_uid_foreground(caller.uid);
        if !is_system_toast && ((!notifications_enabled && !app_is_foreground) || suspended) {
            return Ok(false);
        }
        let in_fg = host.is_package_in_foreground_for_toast(caller.uid);
        if Self::block_toast(host, Self::target_sdk(host, pkg, caller.uid), is_system_toast, app_rendered, in_fg) {
            return Ok(false);
        }

        let mut index = self.index_of(pkg, token);
        if let Some(i) = index {
            // already queued: update in place, keep its position
            self.queue[i].duration = duration;
        } else {
            let count = self.queue.iter().filter(|r| r.pkg == pkg).count();
            // `count >= MAX_PACKAGE_TOASTS` is evaluated after counting each existing one, so a package
            // may hold at most MAX_PACKAGE_TOASTS queued toasts.
            if count >= MAX_PACKAGE_TOASTS {
                return Ok(false);
            }
            self.next_window_token += 1;
            let window_token = self.next_window_token;
            host.emit(Effect::AddToastWindowToken { window_token, display_id });
            let rec = ToastRecord {
                uid: caller.uid,
                pid: caller.pid,
                pkg: pkg.to_string(),
                token,
                window_token,
                display_id,
                duration,
                is_system_toast,
                content,
            };
            let mut insert_idx = self.queue.len();
            if is_system_toast {
                insert_idx = self.insert_index_for_system_toast();
            }
            if insert_idx < self.queue.len() {
                self.queue.insert(insert_idx, rec);
                index = Some(insert_idx);
            } else {
                self.queue.push(rec);
                index = Some(self.queue.len() - 1);
            }
        }
        // If it's at index 0, it's the current toast. It doesn't matter if it is new or updated.
        if index == Some(0) {
            self.show_next(host, false);
        }
        Ok(true)
    }

    /// `getInsertIndexForSystemToastLocked`: after the shown toast and the other system toasts.
    fn insert_index_for_system_toast(&self) -> usize {
        let mut idx = 0;
        for r in &self.queue {
            if idx == 0 && self.current_shown {
                idx += 1;
                continue;
            }
            if !r.is_system_toast {
                return idx;
            }
            idx += 1;
        }
        idx
    }

    /// `showNextToastLocked`.
    pub fn show_next(&mut self, host: &mut dyn Host, last_was_text: bool) {
        if self.current_shown {
            return;
        }
        while let Some(record) = self.queue.first().cloned() {
            let now = host.elapsed_ms();
            let user_id = user_id_of_uid(record.uid);
            let rate_limiting = !self.rate_limiting_disabled_uids.contains(&record.uid);
            let within_quota = self.is_within_quota(user_id, &record.pkg, now)
                || host.has_permission(PERM_UNLIMITED_TOASTS, record.uid);
            let in_fg = host.is_package_in_foreground_for_toast(record.uid);
            let allowed = !(rate_limiting && !within_quota && !in_fg)
                && !Self::block_toast(
                    host,
                    Self::target_sdk(host, &record.pkg, record.uid),
                    record.is_system_toast,
                    record.is_app_rendered(),
                    in_fg,
                );
            if allowed {
                host.emit(Effect::ToastShow(ToastShow {
                    uid: record.uid,
                    pid: record.pid,
                    package: record.pkg.clone(),
                    token: record.token,
                    window_token: record.window_token,
                    display_id: record.display_id,
                    duration: record.duration,
                    is_system_toast: record.is_system_toast,
                    content: record.content.clone(),
                }));
                self.schedule_duration(&record, last_was_text, now);
                self.current_shown = true;
                if rate_limiting && !in_fg {
                    self.note_event(user_id, &record.pkg, now);
                }
                return;
            }
            // dropped: remove it and its window token
            let rec = self.queue.remove(0);
            host.emit(Effect::RemoveToastWindowToken { window_token: rec.window_token, display_id: rec.display_id });
        }
    }

    fn schedule_duration(&mut self, r: &ToastRecord, last_was_text: bool, now: i64) {
        let mut delay = if r.duration == TOAST_LENGTH_LONG { TOAST_LONG_DELAY_MS } else { TOAST_SHORT_DELAY_MS };
        if last_was_text {
            delay += TOAST_OUT_ANIMATION_MS;
        }
        if r.is_text() {
            delay += TOAST_IN_ANIMATION_MS;
        }
        self.duration_deadline = Some(now + delay);
    }

    /// `cancelToastLocked(index)`.
    fn cancel_at(&mut self, host: &mut dyn Host, index: usize) {
        let record = self.queue[index].clone();
        host.emit(Effect::ToastHide(ToastHide {
            package: record.pkg.clone(),
            token: record.token,
            window_token: record.window_token,
            custom_callback: match &record.content {
                ToastContent::Custom { callback } => Some(*callback),
                ToastContent::Text { .. } => None,
            },
        }));
        if index == 0 {
            self.current_shown = false;
            self.duration_deadline = None;
        }
        let last = self.queue.remove(index);
        // schedule a timeout to make sure the window token is eventually killed
        let now = host.elapsed_ms();
        self.kill_timers.push((now + FINISH_TOKEN_TIMEOUT_MS, last.window_token, last.display_id));
        if !self.queue.is_empty() {
            self.show_next(host, last.is_text());
        }
    }

    /// `cancelToast(pkg, token)`.
    pub fn cancel(&mut self, host: &mut dyn Host, pkg: &str, token: ToastToken) {
        if let Some(i) = self.index_of(pkg, token) {
            self.cancel_at(host, i);
        }
    }

    /// `finishToken(pkg, token)`.
    pub fn finish_token(&mut self, host: &mut dyn Host, pkg: &str, token: ToastToken) {
        if let Some(i) = self.index_of(pkg, token) {
            let r = &self.queue[i];
            let (wt, d) = (r.window_token, r.display_id);
            self.kill_timers.retain(|&(_, w, _)| w != wt);
            host.emit(Effect::RemoveToastWindowToken { window_token: wt, display_id: d });
        }
    }

    /// The app process serving a custom toast died / its callback failed (`RemoteException` in `show`):
    /// drop the toast and move on.
    pub fn on_callback_dead(&mut self, host: &mut dyn Host, token: ToastToken, _cb: Option<CallbackRef>) {
        if let Some(i) = self.queue.iter().position(|r| r.token == token) {
            let was_current = i == 0 && self.current_shown;
            let rec = self.queue.remove(i);
            host.emit(Effect::RemoveToastWindowToken { window_token: rec.window_token, display_id: rec.display_id });
            if was_current {
                self.current_shown = false;
                self.duration_deadline = None;
            }
            if i == 0 && !self.queue.is_empty() {
                self.show_next(host, rec.is_text());
            }
        }
    }

    /// Earliest elapsed-ms deadline of the shown toast or a pending window-token kill.
    pub fn next_deadline(&self) -> Option<i64> {
        let mut best = if self.current_shown { self.duration_deadline } else { None };
        for &(t, _, _) in &self.kill_timers {
            best = Some(best.map_or(t, |b| b.min(t)));
        }
        best
    }

    /// Advance time: end toasts whose duration is reached and kill finished window tokens.
    pub fn tick(&mut self, host: &mut dyn Host) {
        let now = host.elapsed_ms();
        // MESSAGE_DURATION_REACHED
        while let Some(d) = self.duration_deadline {
            if d > now || self.queue.is_empty() || !self.current_shown {
                break;
            }
            self.cancel_at(host, 0);
        }
        // MESSAGE_FINISH_TOKEN_TIMEOUT
        let (due, rest): (Vec<_>, Vec<_>) = self.kill_timers.drain(..).partition(|&(t, _, _)| t <= now);
        self.kill_timers = rest;
        for (_, window_token, display_id) in due {
            host.emit(Effect::RemoveToastWindowToken { window_token, display_id });
        }
    }
}
