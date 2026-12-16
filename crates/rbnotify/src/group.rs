//! `GroupHelper` with `notification_force_grouping` ON (the shipped value in the Android 16 QPR2 image),
//! `notification_force_group_singletons` ON, `notification_regroup_on_classification` ON,
//! `notification_force_group_conversations` OFF.
//!
//! Notifications of an app that are not in an app group are *aggregated* per (user, package, section)
//! into a synthetic group `user|pkg|g:Aggregate_<Section>` once `autogroup_at_count` of them exist
//! (or a summary already exists). Sections are `AlertingSection` (importance >= DEFAULT, summary id 0)
//! and `SilentSection` (summary id 1). 3 s after an app group is posted ([`PendingGroupOp`]) groups
//! whose child lost its summary, summaries without children, and "sparse" groups (an app with >= 6
//! groups of fewer than 3 children in one section) are aggregated too; app summaries that become
//! useless are converted to plain notifications and cancelled (and cached so that the app cancelling
//! them later also cancels the former children).
//!
//! The helper only *decides*: its methods mutate its own bookkeeping and return [`GroupAction`]s that
//! the service executes (Android posts these to the handler). Bundle sections (promotions, social,
//! news, recommendations) need a notification assistant to classify notifications and never occur.

use std::collections::{BTreeMap, HashMap};

use crate::consts::*;
use crate::record::Record;
use crate::types::{IconRef, StyleKind};

/// `GroupHelper.MIN_CHILD_COUNT_TO_AVOID_FORCE_GROUPING`.
pub(crate) const MIN_CHILD_COUNT_TO_AVOID_FORCE_GROUPING: usize = 3;
/// `NotificationManagerService.AUTOGROUP_SPARSE_GROUPS_AT_COUNT`.
pub(crate) const AUTOGROUP_SPARSE_GROUPS_AT_COUNT: usize = 6;
/// `NotificationManagerService.DELAY_FORCE_REGROUP_TIME`.
pub(crate) const DELAY_FORCE_REGROUP_TIME_MS: i64 = 3000;
/// Stand-in for `R.drawable.ic_notification_summary_auto` (generic "stack" icon) when the children
/// have different icons and the host knows no monochrome app icon.
pub const GENERIC_SUMMARY_ICON: IconRef = IconRef(u64::MAX);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Section {
    Alerting,
    Silent,
}

impl Section {
    fn name(self) -> &'static str {
        match self {
            Section::Alerting => "AlertingSection",
            Section::Silent => "SilentSection",
        }
    }
    pub fn summary_id(self) -> i32 {
        match self {
            Section::Alerting => 0,
            Section::Silent => 1,
        }
    }
}

/// `FullyQualifiedGroupKey`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AggKey {
    pub user_id: i32,
    pub pkg: String,
    pub section: Section,
}

impl AggKey {
    /// `userId|pkg|g:Aggregate_<Section>`.
    pub fn group(&self) -> String {
        format!("{}|{}|g:Aggregate_{}", self.user_id, self.pkg, self.section.name())
    }
}

/// `GroupHelper.NotificationAttributes`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Attrs {
    pub flags: i32,
    pub icon: Option<IconRef>,
    pub color: i32,
    pub visibility: i32,
    pub group_alert: i32,
    pub channel_id: String,
}

/// What the service has to do after the helper looked at a notification.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GroupAction {
    /// `addAutoGroupSummary`.
    AddSummary { user_id: i32, pkg: String, triggering_key: String, group: String, summary_id: i32, attrs: Attrs },
    /// `updateAutogroupSummary`.
    UpdateSummary { user_id: i32, pkg: String, group: String, attrs: Attrs },
    /// `removeAutoGroupSummary`.
    RemoveSummary { user_id: i32, pkg: String, group: String },
    /// `addAutoGroup`: put a posted notification into the aggregate group.
    AddAutoGroup { key: String, group: String },
    /// `removeAutoGroup`.
    RemoveAutoGroup { key: String },
    /// `removeAppSummary`: the app's summary is no longer needed: convert it to a plain notification
    /// and cancel it with `REASON_GROUP_OPTIMIZATION`.
    RemoveAppSummary { key: String },
    /// `sendAppProvidedSummaryDeleteIntent`.
    SendSummaryDelete { pkg: String, intent: crate::types::PendingIntentRef },
    /// `maybeClearCanceledSummariesCache` (needs the final posted list): evaluate later.
    CheckCanceledCache { user_id: i32, pkg: String, group: String, send_delete: bool },
    /// The aggregate summary was removed by something other than the helper while members remain
    /// (its channel was blocked...): re-create it or release the members. Android leaves orphans.
    SummaryLost { user_id: i32, pkg: String, group: String },
}

/// A delayed group evaluation (Android `mHandler.postDelayed(.., key, DELAY_FORCE_REGROUP_TIME)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PendingGroupOp {
    /// `onNotificationPostedWithDelay(record)`.
    Posted { key: String },
    /// `onGroupedNotificationRemovedWithDelay(summary)`.
    GroupedRemoved { summary_key: String },
    /// `onChannelUpdated(user, pkg, channel)`.
    ChannelUpdated { user_id: i32, pkg: String, channel_id: String },
}

/// A summary removed because its children were aggregated (`CachedSummary`).
#[derive(Debug, Clone)]
pub(crate) struct CachedSummary {
    pub user_id: i32,
    pub pkg: String,
    pub id: i32,
    pub tag: Option<String>,
    pub original_group: String,
    pub delete_intent: Option<crate::types::PendingIntentRef>,
}

const BASE_FLAGS: i32 = FLAG_AUTOGROUP_SUMMARY | FLAG_GROUP_SUMMARY | FLAG_LOCAL_ONLY;
const ALL_CHILDREN_FLAG: i32 = FLAG_AUTO_CANCEL;
const ANY_CHILDREN_FLAGS: i32 = FLAG_ONGOING_EVENT | FLAG_NO_CLEAR;

/// `getAutogroupSummaryFlags`.
fn summary_flags(children: &[(String, Attrs)]) -> i32 {
    let mut all = !children.is_empty();
    let mut any = 0;
    for (_, a) in children {
        if a.flags & ALL_CHILDREN_FLAG == 0 {
            all = false;
        }
        any |= a.flags & ANY_CHILDREN_FLAGS;
    }
    BASE_FLAGS | if all { ALL_CHILDREN_FLAG } else { 0 } | any
}

/// `getAutobundledSummaryAttributes` (+ `getSummaryAttributes` flags). `mono` = the app's monochrome icon.
fn summary_attrs(children: &[(String, Attrs)], mono: Option<IconRef>, channel_id: String) -> Attrs {
    let mut icon: Option<IconRef> = None;
    let mut same_icon = true;
    let mut color = COLOR_INVALID;
    let mut same_color = true;
    let mut visibility = VISIBILITY_PRIVATE;
    for (_, a) in children {
        match icon {
            None => icon = a.icon,
            Some(i) => {
                if a.icon.is_none_or(|x| !i.same_as(&x)) {
                    same_icon = false;
                }
            }
        }
        if color == COLOR_INVALID {
            color = a.color;
        } else if color != a.color {
            same_color = false;
        }
        if a.visibility == VISIBILITY_PUBLIC {
            visibility = VISIBILITY_PUBLIC;
        }
    }
    if !same_icon {
        icon = Some(mono.unwrap_or(GENERIC_SUMMARY_ICON));
    }
    if !same_color {
        color = COLOR_DEFAULT;
    }
    // GROUP_ALERT_CHILDREN unless all children have GROUP_ALERT_SUMMARY
    let group_alert = if children.iter().all(|(_, a)| a.group_alert == GROUP_ALERT_SUMMARY) && !children.is_empty() {
        GROUP_ALERT_SUMMARY
    } else {
        GROUP_ALERT_CHILDREN
    };
    Attrs { flags: summary_flags(children), icon, color, visibility, group_alert, channel_id }
}

fn attrs_of(r: &Record) -> Attrs {
    Attrs {
        flags: r.data.flags,
        icon: r.data.small_icon,
        color: r.data.color,
        visibility: r.data.visibility,
        group_alert: r.data.group_alert_behavior,
        channel_id: r.channel.id.clone(),
    }
}

/// `GroupHelper.getSection` (`isNotificationGroupable` + the section predicate); `None` = not groupable.
pub(crate) fn section_of(r: &Record) -> Option<Section> {
    // conversations are not groupable (notification_force_group_conversations off)
    if r.is_conversation() {
        return None;
    }
    // colorized foreground services and calls stay on their own
    let colorized = r.data.colorized_requested && (r.data.flags & FLAG_CAN_COLORIZE != 0 || r.data.is_fgs_or_uij() || r.data.flags & FLAG_PROMOTED_ONGOING != 0);
    if r.data.is_foreground_service() && colorized && r.importance > IMPORTANCE_MIN {
        return None;
    }
    if r.importance > IMPORTANCE_MIN && matches!(r.data.style, StyleKind::Call) {
        return None;
    }
    if r.data.is_media_notification() {
        return None;
    }
    Some(if r.importance >= IMPORTANCE_DEFAULT { Section::Alerting } else { Section::Silent })
}

/// `getNumChildrenForGroup`: non-summary notifications whose group (original or override) is `group`.
fn num_children(group: &str, pkg: &str, user_id: i32, posted: &[Record]) -> usize {
    posted
        .iter()
        .filter(|r| r.pkg == pkg && r.user_id == user_id && !r.data.is_group_summary() && r.sbn_group().as_deref() == Some(group))
        .count()
}

pub(crate) struct GroupHelper {
    pub autogroup_at_count: usize,
    ungrouped: BTreeMap<AggKey, Vec<(String, Attrs)>>,
    aggregated: BTreeMap<AggKey, Vec<(String, Attrs)>>,
    canceled: Vec<CachedSummary>,
}

fn put(v: &mut Vec<(String, Attrs)>, key: String, a: Attrs) {
    match v.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = a,
        None => v.push((key, a)),
    }
}

impl GroupHelper {
    pub fn new(autogroup_at_count: usize) -> Self {
        GroupHelper { autogroup_at_count, ungrouped: BTreeMap::new(), aggregated: BTreeMap::new(), canceled: Vec::new() }
    }

    /// Members of the aggregate group (tests).
    #[allow(dead_code)]
    pub fn aggregated_keys(&self, user_id: i32, pkg: &str) -> Vec<String> {
        self.aggregated
            .iter()
            .filter(|(k, _)| k.user_id == user_id && k.pkg == pkg)
            .flat_map(|(_, v)| v.iter().map(|(k, _)| k.clone()))
            .collect()
    }

    /// Is `key` currently a member of the aggregate group `group` (decisions are executed later, so a
    /// queued `AddAutoGroup` may have been overtaken)?
    pub fn is_member(&self, key: &str, group: &str) -> bool {
        self.aggregated.iter().any(|(k, v)| k.group() == group && v.iter().any(|(m, _)| m == key))
    }

    fn previous_valid_section_key(&self, r: &Record) -> Option<AggKey> {
        for (k, v) in self.ungrouped.iter().chain(self.aggregated.iter()) {
            if v.iter().any(|(key, _)| *key == r.key) {
                return Some(k.clone());
            }
        }
        None
    }

    fn section_key_with_fallback(&self, r: &Record) -> Option<AggKey> {
        match section_of(r) {
            Some(s) => Some(AggKey { user_id: r.user_id, pkg: r.pkg.clone(), section: s }),
            None => self.previous_valid_section_key(r),
        }
    }

    /// `updateAggregateAppGroup`.
    fn update_aggregate_app_group(&self, full: &AggKey, trigger_key: Option<&str>, has_summary: bool, summary_id: i32, mono: Option<IconRef>) -> GroupAction {
        let children = self.aggregated.get(full).map(Vec::as_slice).unwrap_or(&[]);
        let channel_id = if has_summary {
            children.first().map(|(_, a)| a.channel_id.clone()).unwrap_or_default()
        } else {
            trigger_key
                .and_then(|t| children.iter().find(|(k, _)| k == t))
                .map(|(_, a)| a.channel_id.clone())
                .or_else(|| children.first().map(|(_, a)| a.channel_id.clone()))
                .unwrap_or_default()
        };
        let attrs = summary_attrs(children, mono, channel_id);
        if has_summary {
            GroupAction::UpdateSummary { user_id: full.user_id, pkg: full.pkg.clone(), group: full.group(), attrs }
        } else {
            GroupAction::AddSummary {
                user_id: full.user_id,
                pkg: full.pkg.clone(),
                triggering_key: trigger_key.unwrap_or_default().to_string(),
                group: full.group(),
                summary_id,
                attrs,
            }
        }
    }

    /// `aggregateUngroupedNotifications`.
    fn aggregate_ungrouped(&mut self, full: &AggKey, trigger: &str, has_summary: bool, mono: Option<IconRef>, out: &mut Vec<GroupAction>) {
        let ungrouped = self.ungrouped.remove(full).unwrap_or_default();
        let agg = self.aggregated.entry(full.clone()).or_default();
        for (k, a) in &ungrouped {
            put(agg, k.clone(), a.clone());
        }
        let act = self.update_aggregate_app_group(full, Some(trigger), has_summary, full.section.summary_id(), mono);
        out.push(act);
        for (k, _) in ungrouped {
            out.push(GroupAction::AddAutoGroup { key: k, group: full.group() });
        }
    }

    /// `onNotificationPosted`. Returns `(group_to_join_now, clear_own_override, actions)`.
    pub fn on_posted(&mut self, r: &Record, summary_exists: &dyn Fn(&str) -> bool, mono: Option<IconRef>) -> (Option<String>, bool, Vec<GroupAction>) {
        let mut out = Vec::new();
        if !r.is_app_group() {
            let (g, clear) = self.maybe_group_with_sections(r, summary_exists, mono, &mut out);
            (g, clear, out)
        } else {
            let (_, clear) = self.maybe_ungroup_on_app_grouped(r, mono, &mut out);
            (None, clear, out)
        }
    }

    fn maybe_group_with_sections(
        &mut self,
        r: &Record,
        summary_exists: &dyn Fn(&str) -> bool,
        mono: Option<IconRef>,
        out: &mut Vec<GroupAction>,
    ) -> (Option<String>, bool) {
        let Some(sect) = section_of(r) else {
            // maybeUngroupOnNonGroupableUpdate
            let prev = self.previous_valid_section_key(r);
            let (_, clear) = self.ungroup_with_sections(r, prev, mono, out);
            return (None, clear);
        };
        let full = AggKey { user_id: r.user_id, pkg: r.pkg.clone(), section: sect };
        let mut clear = false;
        // The notification was part of a different section => regroup
        if let Some(prev) = self.previous_valid_section_key(r) {
            if prev != full {
                self.ungroup_with_sections(r, Some(prev.clone()), mono, out);
                if r.group_key() == prev.group() {
                    clear = true;
                }
            }
        }
        // already aggregated here
        if r.group_key() == full.group() && !clear {
            self.maybe_update_summary_attributes(r, &full, mono, out);
            return (None, false);
        }
        let attrs = attrs_of(r);
        let ung = self.ungrouped.entry(full.clone()).or_default();
        put(ung, r.key.clone(), attrs);
        let has_summary_param = summary_exists(&full.group());
        if ung.len() >= self.autogroup_at_count || has_summary_param {
            // the posted notification joins synchronously, the others through AddAutoGroup
            let others: Vec<String> = ung.iter().map(|(k, _)| k.clone()).filter(|k| *k != r.key).collect();
            let mut actions = Vec::new();
            self.aggregate_ungrouped(&full, &r.key, has_summary_param, mono, &mut actions);
            actions.retain(|a| !matches!(a, GroupAction::AddAutoGroup { key, .. } if *key == r.key));
            let _ = others;
            out.extend(actions);
            return (Some(full.group()), clear);
        }
        (None, clear)
    }

    /// `maybeUpdateSummaryAttributes`.
    fn maybe_update_summary_attributes(&mut self, r: &Record, full: &AggKey, mono: Option<IconRef>, out: &mut Vec<GroupAction>) {
        let new_attr = attrs_of(r);
        let Some(agg) = self.aggregated.get_mut(full) else { return };
        let Some(slot) = agg.iter_mut().find(|(k, _)| *k == r.key) else { return };
        if slot.1 != new_attr {
            slot.1 = new_attr;
            let a = self.update_aggregate_app_group(full, Some(&r.key), true, full.section.summary_id(), mono);
            out.push(a);
        }
    }

    /// `maybeUngroupOnAppGrouped`. Returns `(was_unaggregated, clear_override)`.
    fn maybe_ungroup_on_app_grouped(&mut self, r: &Record, mono: Option<IconRef>, out: &mut Vec<GroupAction>) -> (bool, bool) {
        let mut current = self.section_key_with_fallback(r);
        if let Some(prev) = self.previous_valid_section_key(r) {
            if Some(&prev) != current.as_ref() {
                current = Some(prev);
            }
        }
        self.ungroup_with_sections(r, current, mono, out)
    }

    /// `maybeUngroupWithSections(record, key)`. Returns `(was_unaggregated, clear_override)`.
    fn ungroup_with_sections(&mut self, r: &Record, full: Option<AggKey>, mono: Option<IconRef>, out: &mut Vec<GroupAction>) -> (bool, bool) {
        let Some(full) = full else { return (false, false) };
        if let Some(u) = self.ungrouped.get_mut(&full) {
            u.retain(|(k, _)| *k != r.key);
        }
        let mut was_unaggregated = false;
        let in_agg = self.aggregated.get(&full).is_some_and(|v| v.iter().any(|(k, _)| *k == r.key));
        if in_agg {
            let agg = self.aggregated.get_mut(&full).expect("exists");
            agg.retain(|(k, _)| *k != r.key);
            was_unaggregated = true;
            out.push(GroupAction::RemoveAutoGroup { key: r.key.clone() });
            if agg.is_empty() {
                out.push(GroupAction::RemoveSummary { user_id: r.user_id, pkg: r.pkg.clone(), group: full.group() });
                self.aggregated.remove(&full);
            } else {
                let a = self.update_aggregate_app_group(&full, Some(&r.key), true, 0, mono);
                out.push(a);
            }
        } else if r.group_key() == full.group()
            && r.original_flags & FLAG_AUTOGROUP_SUMMARY != 0
            && self.aggregated.get(&full).is_none_or(Vec::is_empty)
        {
            out.push(GroupAction::RemoveSummary { user_id: r.user_id, pkg: r.pkg.clone(), group: full.group() });
            self.aggregated.remove(&full);
        }
        (was_unaggregated, was_unaggregated && r.group_key() == full.group())
    }

    /// `onNotificationRemoved(record, list, sendingDelete)`; `canceled` = the removal was a real
    /// cancel (not a snooze).
    pub fn on_removed(&mut self, r: &Record, canceled: bool, send_delete: bool, mono: Option<IconRef>) -> Vec<GroupAction> {
        let mut out = Vec::new();
        // where it is tracked wins over where it would go now (its channel may have changed section
        // and the delayed regroup not run yet; Android would leak the entry)
        let Some(full) = self.previous_valid_section_key(r).or_else(|| self.section_key_with_fallback(r)) else { return out };
        if let Some(u) = self.ungrouped.get_mut(&full) {
            u.retain(|(k, _)| *k != r.key);
        }
        let in_agg = self.aggregated.get(&full).is_some_and(|v| v.iter().any(|(k, _)| *k == r.key));
        if r.group_key() == full.group() || in_agg {
            if let Some(agg) = self.aggregated.get_mut(&full) {
                agg.retain(|(k, _)| *k != r.key);
                if agg.is_empty() {
                    out.push(GroupAction::RemoveSummary { user_id: r.user_id, pkg: r.pkg.clone(), group: full.group() });
                    self.aggregated.remove(&full);
                } else {
                    let a = self.update_aggregate_app_group(&full, Some(&r.key), true, 0, mono);
                    out.push(a);
                }
            }
            if canceled {
                if let Some(g) = &r.data.group {
                    out.push(GroupAction::CheckCanceledCache { user_id: r.user_id, pkg: r.pkg.clone(), group: g.clone(), send_delete });
                }
            }
        }
        out
    }

    /// The aggregate summary of `group` is gone while members may remain.
    pub fn on_summary_lost(&mut self, user_id: i32, pkg: &str, group: &str, mono: Option<IconRef>) -> Vec<GroupAction> {
        let Some(full) = self.aggregated.keys().find(|k| k.user_id == user_id && k.pkg == pkg && k.group() == group).cloned() else {
            return Vec::new();
        };
        let Some(children) = self.aggregated.get(&full) else { return Vec::new() };
        if children.is_empty() {
            return Vec::new();
        }
        if children.len() >= self.autogroup_at_count {
            let trigger = children[0].0.clone();
            vec![self.update_aggregate_app_group(&full, Some(&trigger), false, full.section.summary_id(), mono)]
        } else {
            let keys: Vec<String> = children.iter().map(|(k, _)| k.clone()).collect();
            self.aggregated.remove(&full);
            keys.into_iter().map(|key| GroupAction::RemoveAutoGroup { key }).collect()
        }
    }

    // ---- app groups: the delayed pass ---------------------------------------------------------------

    fn is_group_child_without_summary(r: &Record, summary_by_group: &HashMap<String, String>) -> bool {
        r.is_app_group() && !r.data.is_group_summary() && !summary_by_group.contains_key(&r.group_key())
    }

    fn is_group_summary_without_children(r: &Record, posted: &[Record]) -> bool {
        if !r.is_app_group() || !r.data.is_group_summary() {
            return false;
        }
        match r.sbn_group() {
            Some(g) => num_children(&g, &r.pkg, r.user_id, posted) == 0,
            None => false,
        }
    }

    /// `onGroupSummaryAdded`: a summary appeared; children that were forced out of the group come back.
    fn on_group_summary_added(&mut self, summary: &Record, posted: &[Record], mono: Option<IconRef>, out: &mut Vec<GroupAction>) {
        if !summary.data.is_group_summary() || summary.original_flags & FLAG_AUTOGROUP_SUMMARY != 0 {
            return;
        }
        let summary_group = summary.group_key();
        for r in posted {
            if r.pkg != summary.pkg || r.user_id != summary.user_id {
                continue;
            }
            let Some(orig) = &r.data.group else { continue };
            let old_group_key = format!("{}|{}|g:{}", r.user_id, r.pkg, orig);
            if !r.data.is_group_summary() && r.original_flags & FLAG_GROUP_SUMMARY == 0 && summary_group == old_group_key {
                if section_of(r).is_none() {
                    continue;
                }
                self.maybe_ungroup_on_app_grouped(r, mono, out);
            }
        }
    }

    /// `addToUngroupedAndMaybeAggregate`: returns whether it was aggregated.
    fn add_to_ungrouped_and_maybe_aggregate(&mut self, r: &Record, full: &AggKey, mono: Option<IconRef>, out: &mut Vec<GroupAction>) -> bool {
        let attrs = attrs_of(r);
        let ung = self.ungrouped.entry(full.clone()).or_default();
        put(ung, r.key.clone(), attrs);
        let has_summary = self.aggregated.get(full).is_some_and(|v| !v.is_empty());
        let len = self.ungrouped.get(full).map_or(0, Vec::len);
        if len >= self.autogroup_at_count || has_summary {
            self.aggregate_ungrouped(full, &r.key, has_summary, mono, out);
            return true;
        }
        false
    }

    fn cache_canceled_summary(&mut self, r: &Record) {
        let Some(group) = r.data.group.clone() else { return };
        self.canceled.retain(|c| !(c.user_id == r.user_id && c.pkg == r.pkg && c.original_group == group));
        self.canceled.push(CachedSummary {
            user_id: r.user_id,
            pkg: r.pkg.clone(),
            id: r.id,
            tag: r.tag.clone(),
            original_group: group,
            delete_intent: r.data.delete_intent,
        });
    }

    /// `onNotificationPostedWithDelay`.
    pub fn on_posted_with_delay(&mut self, r: &Record, posted: &[Record], summary_by_group: &HashMap<String, String>, mono: Option<IconRef>) -> Vec<GroupAction> {
        let mut out = Vec::new();
        if !r.is_app_group() || r.is_canceled {
            return out;
        }
        self.on_group_summary_added(r, posted, mono, &mut out);
        let Some(sect) = section_of(r) else { return out };
        let full = AggKey { user_id: r.user_id, pkg: r.pkg.clone(), section: sect };
        if r.group_key() == full.group() {
            return out;
        }
        if Self::is_group_child_without_summary(r, summary_by_group) || Self::is_group_summary_without_children(r, posted) {
            let aggregated = self.add_to_ungrouped_and_maybe_aggregate(r, &full, mono, &mut out);
            let _ = aggregated;
            return out;
        }
        self.group_sparse_groups(r, posted, summary_by_group, sect, &full, mono, &mut out);
        out
    }

    /// `onGroupedNotificationRemovedWithDelay(summary)`.
    pub fn on_grouped_removed_with_delay(&mut self, summary: &Record, posted: &[Record], summary_by_group: &HashMap<String, String>, mono: Option<IconRef>) -> Vec<GroupAction> {
        let mut out = Vec::new();
        if !summary.is_app_group() || summary.is_canceled {
            return out;
        }
        let Some(sect) = section_of(summary) else { return out };
        let full = AggKey { user_id: summary.user_id, pkg: summary.pkg.clone(), section: sect };
        if summary.group_key() == full.group() {
            return out;
        }
        if Self::is_group_summary_without_children(summary, posted) {
            let aggregated = self.add_to_ungrouped_and_maybe_aggregate(summary, &full, mono, &mut out);
            if !aggregated {
                out.push(GroupAction::RemoveAppSummary { key: summary.key.clone() });
                self.cache_canceled_summary(summary);
            }
            return out;
        }
        self.group_sparse_groups(summary, posted, summary_by_group, sect, &full, mono, &mut out);
        out
    }

    /// `getSparseGroups`: app groups of this section with 1 or 2 children.
    fn sparse_groups(&self, full: &AggKey, posted: &[Record], summary_by_group: &HashMap<String, String>, sect: Section) -> Vec<String> {
        let mut out = Vec::new();
        for summary_key in summary_by_group.values() {
            let Some(summary) = posted.iter().find(|r| r.key == *summary_key) else { continue };
            if section_of(summary) != Some(sect) {
                continue;
            }
            if summary.pkg.eq_ignore_ascii_case(&full.pkg)
                && summary.user_id == full.user_id
                && summary.is_app_group()
                && summary.group_key() != full.group()
            {
                // children must all be in this section (getNumChildrenForGroupWithSection)
                let Some(g) = summary.sbn_group() else { continue };
                let mut n = 0usize;
                let mut valid = true;
                for r in posted {
                    if !r.data.is_group_summary() && r.pkg == summary.pkg && r.user_id == summary.user_id && r.sbn_group().as_deref() == Some(g.as_str()) {
                        if section_of(r) != Some(sect) {
                            valid = false;
                            break;
                        }
                        n += 1;
                    }
                }
                if valid && n > 0 && n < MIN_CHILD_COUNT_TO_AVOID_FORCE_GROUPING {
                    out.push(summary.group_key());
                }
            }
        }
        out.sort();
        out
    }

    /// `groupSparseGroups`.
    #[allow(clippy::too_many_arguments)]
    fn group_sparse_groups(
        &mut self,
        record: &Record,
        posted: &[Record],
        summary_by_group: &HashMap<String, String>,
        sect: Section,
        full: &AggKey,
        mono: Option<IconRef>,
        out: &mut Vec<GroupAction>,
    ) {
        let sparse = self.sparse_groups(full, posted, summary_by_group, sect);
        if sparse.len() < AUTOGROUP_SPARSE_GROUPS_AT_COUNT {
            return;
        }
        let ungrouped = self.ungrouped.get(full).cloned().unwrap_or_default();
        let has_summary = self.aggregated.get(full).is_some_and(|v| !v.is_empty());
        let mut trigger: Option<String> = if record.data.is_group_summary() { None } else { Some(record.key.clone()) };
        let mut agg = self.aggregated.remove(full).unwrap_or_default();
        for r in posted {
            if sparse.contains(&r.group_key()) {
                if !r.data.is_group_summary() {
                    out.push(GroupAction::AddAutoGroup { key: r.key.clone(), group: full.group() });
                    put(&mut agg, r.key.clone(), attrs_of(r));
                    if trigger.is_none() {
                        trigger = Some(r.key.clone());
                    }
                } else {
                    out.push(GroupAction::RemoveAppSummary { key: r.key.clone() });
                    self.cache_canceled_summary(r);
                }
            } else if let Some((_, a)) = ungrouped.iter().find(|(k, _)| *k == r.key) {
                out.push(GroupAction::AddAutoGroup { key: r.key.clone(), group: full.group() });
                put(&mut agg, r.key.clone(), a.clone());
            }
        }
        self.aggregated.insert(full.clone(), agg);
        let act = self.update_aggregate_app_group(full, trigger.as_deref(), has_summary, sect.summary_id(), mono);
        out.push(act);
        self.ungrouped.remove(full);
    }

    /// `onChannelUpdated(user, pkg, channel)`: notifications of the channel whose section changed move
    /// to the aggregate group of their new section.
    pub fn on_channel_updated(&mut self, user_id: i32, pkg: &str, channel_id: &str, posted: &[Record], summary_exists: &dyn Fn(&str) -> bool, mono: Option<IconRef>) -> Vec<GroupAction> {
        let mut out = Vec::new();
        for r in posted.iter().filter(|r| r.user_id == user_id && r.pkg == pkg && r.channel.id == channel_id) {
            let Some(new_sect) = section_of(r) else { continue };
            let new_full = AggKey { user_id, pkg: pkg.to_string(), section: new_sect };
            let Some(old_full) = self.previous_valid_section_key(r) else { continue };
            if old_full == new_full {
                continue;
            }
            let was_agg = self.aggregated.get(&old_full).is_some_and(|v| v.iter().any(|(k, _)| *k == r.key));
            // leave the old section
            let mut tmp = Vec::new();
            self.ungroup_with_sections(r, Some(old_full), mono, &mut tmp);
            out.extend(tmp);
            if was_agg {
                let agg = self.aggregated.entry(new_full.clone()).or_default();
                let had = !agg.is_empty();
                put(agg, r.key.clone(), attrs_of(r));
                let a = self.update_aggregate_app_group(&new_full, Some(&r.key), had || summary_exists(&new_full.group()), new_sect.summary_id(), mono);
                out.push(a);
                out.push(GroupAction::AddAutoGroup { key: r.key.clone(), group: new_full.group() });
            } else {
                let ung = self.ungrouped.entry(new_full.clone()).or_default();
                put(ung, r.key.clone(), attrs_of(r));
                let has_summary = self.aggregated.get(&new_full).is_some_and(|v| !v.is_empty()) || summary_exists(&new_full.group());
                if self.ungrouped.get(&new_full).map_or(0, Vec::len) >= self.autogroup_at_count || has_summary {
                    self.aggregate_ungrouped(&new_full, &r.key, has_summary, mono, &mut out);
                }
            }
        }
        out
    }

    // ---- canceled summaries cache ----------------------------------------------------------------------

    /// `isUpdateForCanceledSummary`: the app re-posts a summary we removed.
    pub fn is_update_for_canceled_summary(&self, r: &Record) -> bool {
        if !(r.is_app_group() && r.data.is_group_summary()) {
            return false;
        }
        self.canceled.iter().any(|c| {
            c.user_id == r.user_id && c.pkg == r.pkg && c.id == r.id && c.tag == r.tag && Some(&c.original_group) == r.data.group.as_ref()
        })
    }

    /// `maybeCancelGroupChildrenForCanceledSummary`: returns the original group whose children must go.
    pub fn take_canceled_summary(&mut self, pkg: &str, tag: Option<&str>, id: i32, user_id: i32) -> Option<String> {
        let i = self.canceled.iter().position(|c| c.user_id == user_id && c.pkg == pkg && c.id == id && c.tag.as_deref() == tag)?;
        Some(self.canceled.remove(i).original_group)
    }

    /// `maybeClearCanceledSummariesCache` (evaluated once the list is final).
    pub fn check_canceled_cache(&mut self, user_id: i32, pkg: &str, group: &str, send_delete: bool, posted: &[Record]) -> Vec<GroupAction> {
        let Some(i) = self.canceled.iter().position(|c| c.user_id == user_id && c.pkg == pkg && c.original_group == group) else {
            return Vec::new();
        };
        let still_has_children = posted
            .iter()
            .any(|r| r.user_id == user_id && r.pkg == pkg && !r.data.is_group_summary() && r.data.group.as_deref() == Some(group));
        if still_has_children {
            return Vec::new();
        }
        let c = self.canceled.remove(i);
        match (send_delete, c.delete_intent) {
            (true, Some(intent)) => vec![GroupAction::SendSummaryDelete { pkg: pkg.to_string(), intent }],
            _ => Vec::new(),
        }
    }

    /// Forget a cached summary entry for a record that was cancelled for good.
    #[allow(dead_code)]
    pub fn canceled_summaries(&self) -> usize {
        self.canceled.len()
    }
}
