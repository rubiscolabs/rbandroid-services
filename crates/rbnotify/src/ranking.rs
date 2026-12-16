//! Ranking: the sort (`RankingHelper.sort`) and the `NotificationRankingUpdate` snapshot
//! (`makeRankingUpdateLocked`).

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::channel::NotificationChannel;
use crate::consts::*;
use crate::record::Record;

/// How the preliminary (per notification) order is computed before group proxies are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RankingMode {
    /// Rubisco default: the classic `NotificationComparator` tiers: media, foreground service, people,
    /// importance, then newest first. (UNVERIFIED against AOSP: `NotificationComparator.java` is not
    /// part of the checkout; Android 16 itself no longer sorts by importance, SystemUI sections do.)
    #[default]
    Sectioned,
    /// Android 16 `NotificationTimeComparator`: newest (stabilised ranking time) first.
    Time,
}

/// `NotificationListenerService.Ranking`, the per-notification part of a ranking update.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranking {
    pub key: String,
    /// Index in the ranked list *as seen by this listener*.
    pub rank: i32,
    /// `!record.isIntercepted()` (matches the current interruption filter).
    pub matches_interruption_filter: bool,
    /// `Ranking.getLockscreenVisibilityOverride`: the channel/package visibility override.
    pub visibility_override: i32,
    pub suppressed_visual_effects: i32,
    pub importance: i32,
    /// "app", "user", "asst", "system".
    pub importance_explanation: Option<String>,
    pub override_group_key: Option<String>,
    pub channel: NotificationChannel,
    /// Assistant people override: always empty here.
    pub override_people: Vec<String>,
    /// Assistant snooze criteria: always empty here.
    pub snooze_criteria: Vec<String>,
    pub can_show_badge: bool,
    /// `USER_SENTIMENT_NEUTRAL` (0).
    pub user_sentiment: i32,
    /// Package suspended (`isSuspended`).
    pub is_suspended: bool,
    pub last_audibly_alerted_ms: i64,
    /// Channel/notification has a sound or a vibration.
    pub is_noisy: bool,
    /// Assistant smart actions: always empty.
    pub smart_actions: Vec<String>,
    /// Assistant smart replies: always empty.
    pub smart_replies: Vec<String>,
    pub can_bubble: bool,
    pub is_text_changed: bool,
    pub is_conversation: bool,
    pub is_bubble: bool,
    pub proposed_importance: i32,
    pub has_sensitive_content: bool,
    pub summarization: Option<String>,
}

impl Ranking {
    /// `Ranking.isAmbient()`: importance below LOW.
    pub fn is_ambient(&self) -> bool {
        self.importance < IMPORTANCE_LOW
    }

    /// The fields whose change triggers a ranking update (`NotificationRecordExtractorData.hasDiffForRankingLocked`
    /// plus the interception state, which Android folds into the same update through `applyZenModeLocked`).
    pub fn same_for_update(&self, o: &Ranking) -> bool {
        self.key == o.key
            && self.rank == o.rank
            && self.matches_interruption_filter == o.matches_interruption_filter
            && self.visibility_override == o.visibility_override
            && self.suppressed_visual_effects == o.suppressed_visual_effects
            && self.importance == o.importance
            && self.override_group_key == o.override_group_key
            && self.channel == o.channel
            && self.override_people == o.override_people
            && self.snooze_criteria == o.snooze_criteria
            && self.can_show_badge == o.can_show_badge
            && self.user_sentiment == o.user_sentiment
            && self.is_suspended == o.is_suspended
            && self.can_bubble == o.can_bubble
            && self.is_bubble == o.is_bubble
            && self.proposed_importance == o.proposed_importance
            && self.has_sensitive_content == o.has_sensitive_content
            && self.summarization == o.summarization
    }
}

/// `NotificationRankingUpdate`: the ordered rankings visible to one listener.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RankingUpdate {
    pub rankings: Vec<Ranking>,
}

impl RankingUpdate {
    /// Same keys, same order, and every ranking equal for update purposes.
    pub fn same_for_update(&self, o: &RankingUpdate) -> bool {
        self.rankings.len() == o.rankings.len()
            && self.rankings.iter().zip(&o.rankings).all(|(a, b)| a.same_for_update(b))
    }
    pub fn get(&self, key: &str) -> Option<&Ranking> {
        self.rankings.iter().find(|r| r.key == key)
    }
    pub fn keys(&self) -> Vec<&str> {
        self.rankings.iter().map(|r| r.key.as_str()).collect()
    }
}

pub(crate) fn make_ranking(r: &Record, rank: i32) -> Ranking {
    Ranking {
        key: r.key.clone(),
        rank,
        matches_interruption_filter: !r.intercepted,
        visibility_override: r.channel.lockscreen_visibility,
        suppressed_visual_effects: r.suppressed_visual_effects,
        importance: r.importance,
        importance_explanation: Some(
            if r.system_importance != IMPORTANCE_UNSPECIFIED {
                "system"
            } else if r.channel.has_user_set_importance() {
                "user"
            } else {
                "app"
            }
            .to_string(),
        ),
        override_group_key: r.override_group_key.clone(),
        channel: r.channel.clone(),
        override_people: Vec::new(),
        snooze_criteria: Vec::new(),
        can_show_badge: r.can_show_badge(),
        user_sentiment: 0,
        is_suspended: r.hidden,
        last_audibly_alerted_ms: r.last_audibly_alerted_ms,
        is_noisy: r.sound().is_some() || r.vibration().is_some(),
        smart_actions: Vec::new(),
        smart_replies: Vec::new(),
        can_bubble: r.can_bubble(),
        is_text_changed: r.text_changed,
        is_conversation: r.is_conversation(),
        is_bubble: r.data.is_bubble_notification(),
        proposed_importance: IMPORTANCE_UNSPECIFIED,
        has_sensitive_content: false,
        summarization: None,
    }
}

fn is_important_media(r: &Record) -> bool {
    r.data.is_media_notification() && r.importance > IMPORTANCE_MIN
}

fn is_important_fgs(r: &Record) -> bool {
    r.data.is_foreground_service() && r.importance > IMPORTANCE_MIN
}

fn is_important_people(r: &Record) -> bool {
    r.channel.is_important_conversation() || r.contact_affinity > 0.0
}

/// The sectioned preliminary comparator (`Ordering::Less` = ranks earlier).
pub(crate) fn sectioned_cmp(l: &Record, r: &Record) -> Ordering {
    // true before false
    let by_flag = |a: bool, b: bool| b.cmp(&a);
    by_flag(is_important_media(l), is_important_media(r))
        .then_with(|| by_flag(is_important_fgs(l), is_important_fgs(r)))
        .then_with(|| by_flag(is_important_people(l), is_important_people(r)))
        .then_with(|| r.importance.cmp(&l.importance))
        .then_with(|| r.ranking_time_ms.cmp(&l.ranking_time_ms))
        .then_with(|| l.key.cmp(&r.key))
}

/// `NotificationTimeComparator` (newest first, key as tiebreak for determinism).
pub(crate) fn time_cmp(l: &Record, r: &Record) -> Ordering {
    r.ranking_time_ms.cmp(&l.ranking_time_ms).then_with(|| l.key.cmp(&r.key))
}

/// `RankingHelper.sort`: preliminary ranking, group proxies, global sort keys, final sort.
pub(crate) fn sort(list: &mut [Record], mode: RankingMode) {
    for r in list.iter_mut() {
        r.global_sort_key.clear();
    }
    match mode {
        RankingMode::Sectioned => list.sort_by(sectioned_cmp),
        RankingMode::Time => list.sort_by(time_cmp),
    }
    // record individual ranking result and nominate proxies for each group; summaries are mostly
    // hidden by the shell, so a child (if any) is the better proxy
    let mut proxy: HashMap<String, usize> = HashMap::new();
    for i in 0..list.len() {
        list[i].authoritative_rank = i;
        let g = list[i].group_key();
        match proxy.get(&g) {
            None => {
                proxy.insert(g, i);
            }
            Some(&existing) if list[existing].data.is_group_summary() => {
                proxy.insert(g, i);
            }
            _ => {}
        }
    }
    for i in 0..list.len() {
        let g = list[i].group_key();
        let grank = list[proxy[&g]].authoritative_rank;
        // gsk="" < gsk=non-null-string < gsk=null (RankingHelper.sort)
        let sk = match list[i].data.sort_key.as_deref() {
            None => "nsk".to_string(),
            Some("") => "esk".to_string(),
            Some(s) => format!("gsk={s}"),
        };
        let summary = if list[i].data.is_group_summary() { '0' } else { '1' };
        list[i].global_sort_key = format!(
            "crtcl=0x{:04x}:intrsv={}:grnk=0x{:04x}:gsmry={}:{}:rnk=0x{:04x}",
            list[i].criticality, '2', grank, summary, sk, list[i].authoritative_rank
        );
    }
    list.sort_by(|a, b| a.global_sort_key.cmp(&b.global_sort_key));
}
