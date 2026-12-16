//! `SnoozeHelper`: notifications snoozed by a listener (the shell) until a time or a context.
//! Snoozed records are kept (not persisted: Android persists only the keys, which is useless
//! without the records), reposted when the time comes (`NotificationService::tick`) or on request.

use crate::consts::MAX_SNOOZED;
use crate::record::Record;

#[derive(Debug, Clone)]
pub(crate) struct Snoozed {
    pub record: Record,
    /// Wall clock ms at which to repost (time based snooze).
    pub until_ms: Option<i64>,
    /// Snooze criterion id (context based snooze: reposted only on request).
    pub context_id: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct SnoozeHelper {
    pub snoozed: Vec<Snoozed>,
}

impl SnoozeHelper {
    /// `canSnooze(numberToSnooze)`.
    pub fn can_snooze(&self, n: usize) -> bool {
        self.snoozed.len() + n <= MAX_SNOOZED
    }

    pub fn is_snoozed(&self, user_id: i32, pkg: &str, key: &str) -> bool {
        self.snoozed.iter().any(|s| s.record.key == key && s.record.user_id == user_id && s.record.pkg == pkg)
    }

    pub fn get(&self, key: &str) -> Option<&Record> {
        self.snoozed.iter().find(|s| s.record.key == key).map(|s| &s.record)
    }

    pub fn snooze_until(&mut self, record: Record, until_ms: i64) {
        self.put(Snoozed { record, until_ms: Some(until_ms), context_id: None });
    }

    pub fn snooze_context(&mut self, record: Record, context: String) {
        self.put(Snoozed { record, until_ms: None, context_id: Some(context) });
    }

    fn put(&mut self, s: Snoozed) {
        if let Some(slot) = self.snoozed.iter_mut().find(|x| x.record.key == s.record.key) {
            *slot = s;
        } else {
            self.snoozed.push(s);
        }
    }

    /// `update(userId, record)`: keep the freshest content while snoozed.
    pub fn update(&mut self, record: Record) {
        if let Some(slot) = self.snoozed.iter_mut().find(|x| x.record.key == record.key) {
            slot.record = record;
        }
    }

    /// App cancelled `(pkg, tag, id)` while it was snoozed: forget it (`cancel(userId, pkg, tag, id)`).
    pub fn cancel(&mut self, user_id: i32, pkg: &str, tag: Option<&str>, id: i32) -> bool {
        let before = self.snoozed.len();
        self.snoozed.retain(|s| {
            !(s.record.pkg == pkg && s.record.user_id == user_id && s.record.tag.as_deref() == tag && s.record.id == id)
        });
        self.snoozed.len() != before
    }

    /// `cancel(userId, pkg)` (package banned / data cleared).
    pub fn cancel_package(&mut self, user_id: i32, pkg: &str) -> bool {
        let before = self.snoozed.len();
        self.snoozed.retain(|s| !(s.record.pkg == pkg && s.record.user_id == user_id));
        self.snoozed.len() != before
    }

    /// `cancel(userId, ...)`: everything of a user (clear all from the shell).
    pub fn cancel_user(&mut self, user_id: i32) -> bool {
        let before = self.snoozed.len();
        self.snoozed.retain(|s| s.record.user_id != user_id);
        self.snoozed.len() != before
    }

    /// Remove and return a snoozed record (for reposting).
    pub fn take(&mut self, key: &str) -> Option<Record> {
        let i = self.snoozed.iter().position(|s| s.record.key == key)?;
        Some(self.snoozed.remove(i).record)
    }

    /// Keys whose time has come.
    pub fn due(&self, now_ms: i64) -> Vec<String> {
        self.snoozed
            .iter()
            .filter(|s| s.until_ms.is_some_and(|t| t <= now_ms))
            .map(|s| s.record.key.clone())
            .collect()
    }

    /// The snoozed summary of `group_key` (for `repostGroupSummary`).
    pub fn find_group_summary(&self, pkg: &str, user_id: i32, group_key: &str) -> Option<String> {
        self.snoozed
            .iter()
            .find(|s| {
                let r = &s.record;
                r.pkg == pkg && r.user_id == user_id && r.is_group() && r.data.is_group_summary() && r.group_key() == group_key
            })
            .map(|s| s.record.key.clone())
    }

    /// Snoozed notifications of a group.
    pub fn group_members(&self, pkg: &str, user_id: i32, group_key: &str) -> Vec<String> {
        self.snoozed
            .iter()
            .filter(|s| {
                let r = &s.record;
                r.pkg == pkg && r.user_id == user_id && r.is_group() && r.group_key() == group_key
            })
            .map(|s| s.record.key.clone())
            .collect()
    }
}
