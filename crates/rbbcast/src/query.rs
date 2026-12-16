//! Receiver resolution: `BroadcastIntentResolver.queryIntent` (registered receivers) and
//! `PackageManagerInternal.queryIntentReceivers(forSend)` (manifest receivers), ordered like
//! `IntentResolver.mResolvePrioritySorter` / `ComponentResolver.RESOLVE_PRIORITY_SORTER`.

use crate::consts::user::*;
use crate::engine::*;
use crate::host::*;
use crate::intent::Intent;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const CATEGORY_DEFAULT: &str = "android.intent.category.DEFAULT";

pub(crate) struct ManifestMatch {
    pub info: Arc<ReceiverInfo>,
    pub priority: i32,
}

impl Broadcaster {
    /// Registered receivers whose filter matches, one result per receiver (first matching filter in
    /// registration order), stable-sorted by descending filter priority.
    pub(crate) fn query_registered(
        &self,
        intent: &Intent,
        resolved_type: Option<&str>,
        user: i32,
        included_packages: Option<&[String]>,
    ) -> Vec<Arc<RegFilter>> {
        let mut out: Vec<Arc<RegFilter>> = Vec::new();
        let mut seen: HashSet<BinderId> = HashSet::new();
        let mut consider = |f: &Arc<RegFilter>, out: &mut Vec<Arc<RegFilter>>| {
            if seen.contains(&f.receiver) {
                return;
            }
            if let Some(pkg) = intent.package.as_deref() {
                if f.package != pkg {
                    return;
                }
            }
            if f.filter.match_intent(intent, resolved_type) < 0 {
                return;
            }
            // BroadcastIntentResolver.newResult: user filter
            if !(user == USER_ALL || f.owning_user_id == USER_ALL || user == f.owning_user_id) {
                return;
            }
            if let Some(inc) = included_packages {
                if !inc.iter().any(|p| p == &f.package) {
                    return;
                }
            }
            seen.insert(f.receiver);
            out.push(f.clone());
        };
        match intent.action.as_deref() {
            Some(a) => {
                if let Some(bucket) = self.reg_by_action.get(a) {
                    for f in bucket.values() {
                        consider(f, &mut out);
                    }
                }
            }
            None => {
                // no action: only data-matching filters can apply (IntentResolver cuts by type/scheme)
                if intent.data.is_some() || resolved_type.is_some() || intent.mime_type.is_some() {
                    for f in self.reg_all.values() {
                        consider(f, &mut out);
                    }
                }
            }
        }
        out.sort_by(|a, b| b.filter.priority.cmp(&a.filter.priority));
        out
    }

    pub(crate) fn manifest_index_for(&mut self, env: &dyn Env, user: UserId) -> Arc<ManifestIndex> {
        // read BEFORE the roster: a change between the two reads makes the next broadcast rebuild once more, never use a stale roster
        let generation = env.manifest_generation();
        if let Some(i) = self.manifest_index.get(&user) {
            if i.generation == generation {
                return i.clone();
            }
        }
        let list: Vec<Arc<ReceiverInfo>> = env.manifest_receivers(user).into_iter().map(Arc::new).collect();
        let mut by_action: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_component = HashMap::new();
        let mut all_filters = Vec::new();
        for (ri, r) in list.iter().enumerate() {
            by_component.entry(r.component.clone()).or_insert(ri);
            for (fi, f) in r.filters.iter().enumerate() {
                all_filters.push((ri, fi));
                for a in f.actions() {
                    by_action.entry(a.clone()).or_default().push((ri, fi));
                }
            }
        }
        let idx = Arc::new(ManifestIndex { generation, all: list, by_action, by_component, all_filters });
        self.manifest_index.insert(user, idx.clone());
        idx
    }

    /// `collectReceiverComponents`: manifest receivers for every target user, sorted per user.
    pub(crate) fn query_manifest(
        &mut self,
        env: &dyn Env,
        intent: &Intent,
        resolved_type: Option<&str>,
        users: &[UserId],
        included_packages: Option<&[String]>,
    ) -> Vec<ManifestMatch> {
        let mut all: Vec<ManifestMatch> = Vec::new();
        let mut single_user_seen: HashSet<crate::intent::ComponentName> = HashSet::new();
        for &user in users {
            let idx = self.manifest_index_for(env, user);
            let unlocked = env.user_state(user).unlocked;
            let excluding_stopped = intent.is_excluding_stopped();
            let mut found: Vec<(ManifestMatch, bool, i32)> = Vec::new(); // (match, is_default, match value)
            let direct_boot_ok = |r: &ReceiverInfo| unlocked || r.direct_boot_aware;
            if let Some(comp) = intent.component.as_ref() {
                if let Some(&ri) = idx.by_component.get(comp) {
                    let r = &idx.all[ri];
                    if r.enabled && direct_boot_ok(r) {
                        found.push((ManifestMatch { info: r.clone(), priority: r.priority }, false, 0));
                    }
                }
            } else {
                let cands: &[(usize, usize)] = match intent.action.as_deref() {
                    Some(a) => idx.by_action.get(a).map(|v| v.as_slice()).unwrap_or(&[]),
                    None => {
                        if intent.data.is_some() || resolved_type.is_some() || intent.mime_type.is_some() {
                            &idx.all_filters
                        } else {
                            &[]
                        }
                    }
                };
                let mut seen: HashSet<usize> = HashSet::new();
                for &(ri, fi) in cands {
                    if seen.contains(&ri) {
                        continue;
                    }
                    let r = &idx.all[ri];
                    if !r.enabled || !direct_boot_ok(r) {
                        continue;
                    }
                    if excluding_stopped {
                        if let Some(ps) = env.package_state(&r.component.package, user) {
                            if ps.stopped {
                                continue;
                            }
                        }
                    }
                    if let Some(pkg) = intent.package.as_deref() {
                        if r.component.package != pkg {
                            continue;
                        }
                    }
                    let f = &r.filters[fi];
                    let m = f.match_intent(intent, resolved_type);
                    if m < 0 {
                        continue;
                    }
                    seen.insert(ri);
                    found.push((
                        ManifestMatch { info: r.clone(), priority: f.priority },
                        f.has_category(CATEGORY_DEFAULT),
                        m,
                    ));
                }
                // RESOLVE_PRIORITY_SORTER: priority desc, default first, match desc, system apps
                // first, then package name (stable otherwise).
                found.sort_by(|a, b| {
                    b.0.priority
                        .cmp(&a.0.priority)
                        .then(b.1.cmp(&a.1))
                        .then(b.2.cmp(&a.2))
                        .then(b.0.info.system_app.cmp(&a.0.info.system_app))
                        .then(a.0.info.component.package.cmp(&b.0.info.component.package))
                });
            }
            for (m, _, _) in found {
                if let Some(inc) = included_packages {
                    if !inc.iter().any(|p| p == &m.info.component.package) {
                        continue;
                    }
                }
                if user != USER_SYSTEM && m.info.single_user {
                    // FLAG_SINGLE_USER receivers are delivered once, not per user
                    if !single_user_seen.insert(m.info.component.clone()) {
                        continue;
                    }
                } else if m.info.single_user {
                    single_user_seen.insert(m.info.component.clone());
                }
                all.push(m);
            }
        }
        all
    }
}
