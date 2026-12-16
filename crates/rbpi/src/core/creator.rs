//! Intent creator tokens (`android.security.prevent_intent_redirect`, ON in the image).
//!
//! Reference: `ActivityManagerService.addCreatorToken` (:19805), `IntentCreatorToken` (:19690), `createIntentCreatorToken`,
//! `createOrGetIntentCreatorToken`, `refreshIntentCreatorToken` (:19868); `Intent.forEachNestedCreatorToken` (:12682).
//!
//! A creator token is a binder the system hangs on every intent that is embedded (as an extra or clip item) in an intent
//! an app sends through the activity manager (`startService`, `bindService`, `sendIntentSender`, ...). It remembers WHO put
//! the embedded intent there, and the key fields of the embedded intent so it cannot be reused for another one. When such a
//! nested intent is launched later, `ActivityStarter` checks the token and also checks the grants/permissions of the
//! original creator. This module owns the token table (token id <-> key) and the plan "which nested intents get which
//! token"; the binder objects themselves are the adapter's (a [`TokenId`] is the id of a local `Token` binder).
//!
//! Limitation (see `docs/core/rbpi.md`): an intent nested in an *extra* is a `Parcelable` value of the typed `Bundle`, carried
//! as raw bytes, and `rbabi-intent` cannot carry a binder (the token) inside such bytes. The plan lists those attachments
//! too (`Attachment::in_extras`), but only [`apply_to_clip_data`] can set a token (clip items hold typed intents).

use std::collections::{BTreeMap, HashMap};

use rbabi_intent::consts::IMMUTABLE_FLAGS;
use rbabi_intent::{ClipData, Intent, NestedIntentKey, Uri};

use super::consts::*;

/// `ActivityManagerService.DEFAULT_INTENT_CREATOR_UID`: "the creator is the sender itself".
pub const DEFAULT_INTENT_CREATOR_UID: i32 = -1;

/// The id of a token (a local binder object in the adapter).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TokenId(pub u64);

/// `IntentCreatorToken.Key`: creator + the fields of the intent that identify it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CreatorKey {
    pub creator_uid: i32,
    pub creator_package: Option<String>,
    pub action: Option<String>,
    pub data: Option<String>,
    pub mime_type: Option<String>,
    pub package: Option<String>,
    pub component: Option<String>,
    pub flags: i32,
    /// The URIs of the clip data (`ClipData.cloneOnlyUriItems().collectUris`), none when there are none.
    pub clip_uris: Option<Vec<String>>,
}

impl CreatorKey {
    /// `new IntentCreatorToken.Key(creatorUid, creatorPackage, intent)`.
    pub fn new(creator_uid: i32, creator_package: Option<&str>, intent: &Intent) -> CreatorKey {
        let clip_uris = intent.clip_data.as_ref().and_then(|c| {
            let v: Vec<String> = c.items.iter().filter_map(|i| i.uri.as_ref().map(|u: &Uri| u.to_string())).collect();
            if v.is_empty() { None } else { Some(v) }
        });
        CreatorKey {
            creator_uid,
            creator_package: creator_package.map(String::from),
            action: intent.action.clone(),
            data: intent.data.as_ref().map(|d| d.to_string()),
            mime_type: intent.mime_type.clone(),
            package: intent.package.clone(),
            component: intent.component.as_ref().map(|c| c.flatten_to_string()),
            flags: intent.flags & IMMUTABLE_FLAGS,
            clip_uris,
        }
    }
}

/// The table of live tokens (`sIntentCreatorTokenCache`). Bounded: the oldest are forgotten (Java drops a token when no
/// intent references it any more; we cannot see that).
#[derive(Debug)]
pub struct CreatorTokens {
    by_key: HashMap<CreatorKey, TokenId>,
    keys: BTreeMap<TokenId, CreatorKey>,
    next: u64,
    cap: usize,
}

impl Default for CreatorTokens {
    fn default() -> Self {
        CreatorTokens::new(4096)
    }
}

impl CreatorTokens {
    pub fn new(cap: usize) -> CreatorTokens {
        CreatorTokens { by_key: HashMap::new(), keys: BTreeMap::new(), next: 1, cap: cap.max(1) }
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// `createOrGetIntentCreatorToken`: the same key always gets the same token while it lives.
    pub fn create_or_get(&mut self, key: CreatorKey) -> TokenId {
        if let Some(t) = self.by_key.get(&key) {
            return *t;
        }
        let id = TokenId(self.next);
        self.next += 1;
        self.by_key.insert(key.clone(), id);
        self.keys.insert(id, key);
        while self.keys.len() > self.cap {
            let oldest = *self.keys.keys().next().unwrap();
            if let Some(k) = self.keys.remove(&oldest) {
                self.by_key.remove(&k);
            }
        }
        id
    }

    /// The `(creator uid, creator package)` a token stands for.
    pub fn creator_of(&self, t: TokenId) -> Option<(i32, Option<String>)> {
        self.keys.get(&t).map(|k| (k.creator_uid, k.creator_package.clone()))
    }

    /// `IntentCreatorToken.isValid(intent)`: `token` is one of ours and its key equals the key of this intent (same
    /// creator, same key fields): the intent was not modified after the token was attached.
    pub fn is_valid(&self, t: TokenId, intent: &Intent) -> bool {
        match self.keys.get(&t) {
            Some(k) => *k == CreatorKey::new(k.creator_uid, k.creator_package.as_deref(), intent),
            None => false,
        }
    }

    /// `refreshIntentCreatorToken(intent)`: a token with the same creator for the intent as it is now (the intent was
    /// legitimately modified by its creator). `None` when `t` is not one of ours.
    pub fn refresh(&mut self, t: TokenId, intent: &Intent) -> Option<TokenId> {
        let k = self.keys.get(&t)?.clone();
        Some(self.create_or_get(CreatorKey::new(k.creator_uid, k.creator_package.as_deref(), intent)))
    }

    /// `createIntentCreatorToken`: `None` when the intent already carries a valid token (the original creator wins).
    pub fn create_for(&mut self, intent: &Intent, current: Option<TokenId>, creator_uid: i32, creator_package: Option<&str>) -> Option<TokenId> {
        if let Some(t) = current {
            if self.is_valid(t, intent) {
                return None;
            }
        }
        Some(self.create_or_get(CreatorKey::new(creator_uid, creator_package, intent)))
    }
}

/// Where a nested intent lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub key: NestedIntentKey,
    pub token: TokenId,
    /// True when the nested intent is an extra (cannot be tagged in this implementation).
    pub in_extras: bool,
}

/// What `addCreatorToken` decided.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreatorPlan {
    /// Tokens to attach, in the order of `forEachNestedCreatorToken` (depth first).
    pub attachments: Vec<Attachment>,
    /// The creator is the target package itself: no token is needed (`isCreatorSameAsTarget`).
    pub creator_is_target: bool,
    /// The intent has extras with intents but its keys were not collected (`EXTENDED_FLAG_NESTED_INTENT_KEYS_COLLECTED`).
    pub keys_not_collected: bool,
}

/// `ActivityManagerService.addCreatorToken(intent, creatorPackage)` for a call by `calling_uid`.
///
/// Flags (aconfig, ON/OFF as in the image): `prevent_intent_redirect` ON; the nested keys that were not collected by the
/// client are collected by the server (`..._collect_nested_keys_on_server_if_not_collected` ON), which this plan reports as
/// `keys_not_collected` (the server-side collection is the one thing it does not do: it needs to unparcel the extras; the
/// keys the client collected are used).
///
/// `existing(nested)` is the token a nested intent already carries (the adapter maps the binder in its
/// `creator_token_info` to a [`TokenId`]); a nested intent whose token is still valid is skipped (`createIntentCreatorToken`
/// returns null: the original creator wins).
pub fn plan_creator_tokens(
    tokens: &mut CreatorTokens,
    intent: &Intent,
    creator_package: Option<&str>,
    calling_uid: i32,
    existing: &dyn Fn(&Intent) -> Option<TokenId>,
) -> CreatorPlan {
    let mut plan = CreatorPlan::default();
    if !FLAG_PREVENT_INTENT_REDIRECT {
        return plan;
    }
    if intent.extended_flags & rbabi_intent::consts::EXTENDED_FLAG_NESTED_INTENT_KEYS_COLLECTED == 0
        && intent.extras.as_ref().is_some_and(|b| b.has_intent())
    {
        plan.keys_not_collected = true;
    }
    let target_package = match &intent.component {
        Some(c) => Some(c.package_name().to_string()),
        None => intent.package.clone(),
    };
    plan.creator_is_target = creator_package.is_some() && creator_package == target_package.as_deref();
    let keys = intent.creator_token_info.as_ref().and_then(|c| c.nested_intent_keys.as_ref());
    let no_extra_intent_keys = keys.is_none_or(|k| k.is_empty());
    let creator_uid = if no_extra_intent_keys { DEFAULT_INTENT_CREATOR_UID } else { calling_uid };
    if plan.creator_is_target {
        return plan;
    }
    visit_nested(intent, &mut |ni, key, in_extras| {
        let Some(t) = tokens.create_for(ni, existing(ni), creator_uid, creator_package) else { return };
        plan.attachments.push(Attachment { key: key.clone(), token: t, in_extras });
    });
    plan
}

/// Depth-first walk of the nested intents named by `nested_intent_keys` that can be reached: the typed clip items and the
/// intents decoded from extras (a copy, `in_extras = true`).
pub fn visit_nested(intent: &Intent, f: &mut dyn FnMut(&Intent, &NestedIntentKey, bool)) {
    let Some(keys) = intent.creator_token_info.as_ref().and_then(|c| c.nested_intent_keys.as_ref()) else { return };
    for key in keys {
        if let Some((nested, in_extras)) = extract(intent, key) {
            f(&nested, key, in_extras);
            visit_nested(&nested, f);
        }
    }
}

/// `Intent.extractIntentFromKey` (:12649).
pub fn extract(intent: &Intent, key: &NestedIntentKey) -> Option<(Intent, bool)> {
    match key.key_type {
        NestedIntentKey::TYPE_CLIP_DATA => {
            let item = intent.clip_data.as_ref()?.items.get(usize::try_from(key.index).ok()?)?;
            item.intent.clone().map(|i| (i, false))
        }
        NestedIntentKey::TYPE_EXTRA_PARCEL => {
            let b = intent.extras.as_ref()?;
            b.get_parcelable_as::<Intent>(key.key.as_deref()?).map(|i| (i, true))
        }
        NestedIntentKey::TYPE_EXTRA_PARCEL_LIST | NestedIntentKey::TYPE_EXTRA_PARCEL_ARRAY => {
            // list/array elements of an extra: not decodable from raw Parcelable arrays here
            None
        }
        _ => None,
    }
}

/// Sets `tokens` (as binders of the adapter) on the clip-data intents named by the plan; returns how many were set.
/// `set` is called with the attachment and the nested intent to modify.
pub fn apply_to_clip_data(clip: &mut ClipData, plan: &CreatorPlan, mut set: impl FnMut(&Attachment, &mut Intent)) -> usize {
    let mut n = 0;
    for a in &plan.attachments {
        if a.key.key_type != NestedIntentKey::TYPE_CLIP_DATA {
            continue;
        }
        let Some(item) = usize::try_from(a.key.index).ok().and_then(|i| clip.items.get_mut(i)) else { continue };
        if let Some(i) = item.intent.as_mut() {
            set(a, i);
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_intent::{ClipItem, ComponentName, CreatorTokenInfo};

    fn nested_in_clip(action: &str) -> Intent {
        let mut top = Intent::with_action("TOP");
        let mut inner = Intent::with_action(action);
        inner.set_component(Some(ComponentName::new("victim", "victim.Secret")));
        let clip = ClipData::new(
            rbabi_intent::ClipDescription::new(Some("l"), &["text/plain"]),
            vec![ClipItem { intent: Some(inner), ..Default::default() }],
        );
        top.clip_data = Some(clip);
        let mut info = CreatorTokenInfo::default();
        info.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_CLIP_DATA, key: None, index: 0 });
        top.creator_token_info = Some(info);
        top
    }

    #[test]
    fn same_key_same_token_different_creator_different_token() {
        let mut t = CreatorTokens::default();
        let i = Intent::with_action("A");
        let a = t.create_or_get(CreatorKey::new(10001, Some("p1"), &i));
        let b = t.create_or_get(CreatorKey::new(10001, Some("p1"), &i));
        let c = t.create_or_get(CreatorKey::new(10002, Some("p2"), &i));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(t.creator_of(a), Some((10001, Some("p1".to_string()))));
    }

    #[test]
    fn token_is_invalidated_by_changing_a_key_field_but_not_extras() {
        let mut t = CreatorTokens::default();
        let mut i = Intent::with_action("A");
        let tok = t.create_or_get(CreatorKey::new(10001, Some("p"), &i));
        assert!(t.is_valid(tok, &i));
        i.extras_mut().put_int("x", 1);
        assert!(t.is_valid(tok, &i), "extras are not part of the key");
        i.set_component(Some(ComponentName::new("a", "b")));
        assert!(!t.is_valid(tok, &i));
        // refresh re-keys it for the creator
        let r = t.refresh(tok, &i).unwrap();
        assert!(t.is_valid(r, &i));
        assert_eq!(t.creator_of(r), Some((10001, Some("p".to_string()))));
    }

    #[test]
    fn only_immutable_flags_and_clip_uris_are_part_of_the_key() {
        let mut t = CreatorTokens::default();
        let mut i = Intent::with_action("A");
        i.set_flags(rbabi_intent::consts::FLAG_ACTIVITY_NEW_TASK);
        let tok = t.create_or_get(CreatorKey::new(1, Some("p"), &i));
        i.add_flags(rbabi_intent::consts::FLAG_GRANT_READ_URI_PERMISSION);
        assert!(!t.is_valid(tok, &i), "a grant flag is part of the key");
        let mut j = Intent::with_action("A");
        j.set_flags(rbabi_intent::consts::FLAG_ACTIVITY_NEW_TASK);
        assert!(t.is_valid(tok, &j), "launch flags are not");
        let mut k = j.clone();
        k.clip_data = Some(ClipData::new(
            rbabi_intent::ClipDescription::new(None, &["x"]),
            vec![ClipItem { uri: Some(Uri::parse("content://a/b")), ..Default::default() }],
        ));
        assert!(!t.is_valid(tok, &k), "clip URIs are");
    }

    #[test]
    fn capacity_forgets_the_oldest() {
        let mut t = CreatorTokens::new(2);
        let a = t.create_or_get(CreatorKey::new(1, None, &Intent::with_action("1")));
        t.create_or_get(CreatorKey::new(1, None, &Intent::with_action("2")));
        t.create_or_get(CreatorKey::new(1, None, &Intent::with_action("3")));
        assert_eq!(t.len(), 2);
        assert!(t.creator_of(a).is_none());
    }

    #[test]
    fn plan_tags_clip_nested_intents_with_the_senders_uid() {
        let mut t = CreatorTokens::default();
        let top = nested_in_clip("INNER");
        let plan = plan_creator_tokens(&mut t, &top, Some("attacker"), 10050, &|_| None);
        assert_eq!(plan.attachments.len(), 1);
        let a = &plan.attachments[0];
        assert!(!a.in_extras);
        assert_eq!(t.creator_of(a.token), Some((10050, Some("attacker".to_string()))));
    }

    #[test]
    fn plan_without_collected_keys_uses_the_default_creator_uid() {
        let mut t = CreatorTokens::default();
        let top = Intent::with_action("PLAIN");
        let plan = plan_creator_tokens(&mut t, &top, Some("p"), 10001, &|_| None);
        assert!(plan.attachments.is_empty());
        assert!(!plan.keys_not_collected);
    }

    #[test]
    fn creator_equal_to_target_needs_no_tokens() {
        let mut t = CreatorTokens::default();
        let mut top = nested_in_clip("INNER");
        top.set_component(Some(ComponentName::new("attacker", "attacker.Own")));
        let plan = plan_creator_tokens(&mut t, &top, Some("attacker"), 10050, &|_| None);
        assert!(plan.creator_is_target);
        assert!(plan.attachments.is_empty());
    }

    #[test]
    fn extras_nested_intents_are_planned_but_marked_unrepresentable() {
        let mut t = CreatorTokens::default();
        let mut top = Intent::with_action("TOP");
        let inner = Intent::with_action("INNER");
        top.extras_mut().put_parcelable("k", &inner).unwrap();
        let mut info = CreatorTokenInfo::default();
        info.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_EXTRA_PARCEL, key: Some("k".into()), index: 0 });
        top.creator_token_info = Some(info);
        top.extended_flags |= rbabi_intent::consts::EXTENDED_FLAG_NESTED_INTENT_KEYS_COLLECTED;
        let plan = plan_creator_tokens(&mut t, &top, Some("p"), 10001, &|_| None);
        assert_eq!(plan.attachments.len(), 1);
        assert!(plan.attachments[0].in_extras);
    }

    #[test]
    fn a_nested_intent_that_already_has_a_valid_token_keeps_it() {
        let mut t = CreatorTokens::default();
        let top = nested_in_clip("INNER");
        let first = plan_creator_tokens(&mut t, &top, Some("orig"), 10001, &|_| None);
        let tok = first.attachments[0].token;
        // the same nested intent arrives again carrying `tok`: nothing to attach
        let again = plan_creator_tokens(&mut t, &top, Some("forwarder"), 10002, &|_| Some(tok));
        assert!(again.attachments.is_empty());
        // a token that does not match the intent any more is replaced
        let mut changed = top.clone();
        changed.clip_data.as_mut().unwrap().items[0].intent.as_mut().unwrap().set_package(Some("other"));
        let third = plan_creator_tokens(&mut t, &changed, Some("forwarder"), 10002, &|_| Some(tok));
        assert_eq!(third.attachments.len(), 1);
        assert_eq!(t.creator_of(third.attachments[0].token), Some((10002, Some("forwarder".to_string()))));
    }

    #[test]
    fn apply_sets_tokens_on_clip_items_only() {
        let mut t = CreatorTokens::default();
        let mut top = nested_in_clip("INNER");
        let plan = plan_creator_tokens(&mut t, &top, Some("p"), 10001, &|_| None);
        let mut seen = Vec::new();
        let n = apply_to_clip_data(top.clip_data.as_mut().unwrap(), &plan, |a, i| {
            seen.push((a.token, i.action.clone()));
        });
        assert_eq!(n, 1);
        assert_eq!(seen[0].1.as_deref(), Some("INNER"));
    }
}
