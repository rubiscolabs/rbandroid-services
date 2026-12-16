//! `Intent.fillIn` and the few `Intent` helpers the PendingIntent rules use, on the wire `Intent` of `rbabi-intent`.
//!
//! Reference: `android/content/Intent.java`: `fillIn` (:11769), `fillInCreatorTokenInfo` (:11860), `replaceExtras(Intent)`
//! (:11411), `filterEquals` (:11969), `IMMUTABLE_FLAGS` (:7818).

use rbabi_intent::consts::*;
use rbabi_intent::{Bundle, CreatorTokenInfo, Intent, NestedIntentKey};

/// `Intent.fillIn(other, flags)`: copy the parts of `other` that `this` does not define (or that `flags` allow to
/// overwrite). Returns the `FILL_IN_*` mask of what changed. The component and the selector are only copied when
/// `FILL_IN_COMPONENT` / `FILL_IN_SELECTOR` is explicitly in `flags`; `mFlags |= other.mFlags` always.
pub fn fill_in(this: &mut Intent, other: &Intent, flags: i32) -> i32 {
    let mut changes = 0;
    let mut may_have_copied_uris = false;
    if other.action.is_some() && (this.action.is_none() || flags & FILL_IN_ACTION != 0) {
        this.action = other.action.clone();
        changes |= FILL_IN_ACTION;
    }
    if (other.data.is_some() || other.mime_type.is_some())
        && ((this.data.is_none() && this.mime_type.is_none()) || flags & FILL_IN_DATA != 0)
    {
        this.data = other.data.clone();
        this.mime_type = other.mime_type.clone();
        changes |= FILL_IN_DATA;
        may_have_copied_uris = true;
    }
    if other.identifier.is_some() && (this.identifier.is_none() || flags & FILL_IN_IDENTIFIER != 0) {
        this.identifier = other.identifier.clone();
        changes |= FILL_IN_IDENTIFIER;
    }
    if !other.categories().is_empty() && (this.categories().is_empty() || flags & FILL_IN_CATEGORIES != 0) {
        let existing: Vec<String> = this.categories().iter().map(String::from).collect();
        for c in existing {
            this.remove_category(&c);
        }
        for c in other.categories().iter() {
            this.add_category(c);
        }
        changes |= FILL_IN_CATEGORIES;
    }
    if other.package.is_some() && (this.package.is_none() || flags & FILL_IN_PACKAGE != 0) {
        // Only do this if mSelector is not set.
        if this.selector.is_none() {
            this.package = other.package.clone();
            changes |= FILL_IN_PACKAGE;
        }
    }
    // Selector is special: it can only be set if explicitly allowed, for the same reason as the component name.
    if other.selector.is_some() && flags & FILL_IN_SELECTOR != 0 && this.package.is_none() {
        this.selector = other.selector.clone();
        this.package = None;
        changes |= FILL_IN_SELECTOR;
    }
    if other.clip_data.is_some() && (this.clip_data.is_none() || flags & FILL_IN_CLIP_DATA != 0) {
        this.clip_data = other.clip_data.clone();
        changes |= FILL_IN_CLIP_DATA;
        may_have_copied_uris = true;
    }
    // Component is special: it can -only- be set if explicitly allowed, since otherwise the sender could force the
    // intent somewhere the originator didn't intend.
    if other.component.is_some() && flags & FILL_IN_COMPONENT != 0 {
        this.component = other.component.clone();
        changes |= FILL_IN_COMPONENT;
    }
    this.flags |= other.flags;
    this.extended_flags |= other.extended_flags;
    if other.source_bounds.is_some() && (this.source_bounds.is_none() || flags & FILL_IN_SOURCE_BOUNDS != 0) {
        this.source_bounds = other.source_bounds;
        changes |= FILL_IN_SOURCE_BOUNDS;
    }
    if let Some(o) = &other.extras {
        if let Some(mine) = this.extras.as_mut() {
            // `Bundle newb = new Bundle(other.mExtras); newb.putAll(mExtras); mExtras = newb;`
            let mut newb: Bundle = o.clone();
            newb.put_all(mine);
            *mine = newb;
        } else {
            this.extras = Some(o.clone());
        }
        may_have_copied_uris = true;
    }
    fill_in_creator_token_info(this, other.creator_token_info.as_ref(), changes);
    if may_have_copied_uris
        && this.content_user_hint == rbabi_intent::small::UserHandle::USER_CURRENT
        && other.content_user_hint != rbabi_intent::small::UserHandle::USER_CURRENT
    {
        this.content_user_hint = other.content_user_hint;
    }
    changes
}

/// `Intent.fillInCreatorTokenInfo`: keep the original creator token, merge the nested intent keys (clip-data keys only
/// follow the clip data).
fn fill_in_creator_token_info(this: &mut Intent, other: Option<&CreatorTokenInfo>, changes: i32) {
    let Some(other) = other else { return };
    let Some(other_keys) = other.nested_intent_keys.as_ref() else { return };
    let mine = this.creator_token_info.get_or_insert_with(CreatorTokenInfo::default);
    if mine.nested_intent_keys.is_none() {
        let mut fresh = CreatorTokenInfo::default();
        for k in other_keys {
            fresh.add_nested_key(k.clone());
        }
        mine.nested_intent_keys = fresh.nested_intent_keys;
        return;
    }
    let add: Vec<NestedIntentKey> = if changes & FILL_IN_CLIP_DATA == 0 {
        // clip data is not filled in from other: do not merge clip data keys
        other_keys.iter().filter(|k| k.key_type != NestedIntentKey::TYPE_CLIP_DATA).cloned().collect()
    } else {
        // clip data is filled in from other: drop this one's clip data keys, then merge every key of the other
        if let Some(v) = mine.nested_intent_keys.as_mut() {
            v.retain(|k| k.key_type != NestedIntentKey::TYPE_CLIP_DATA);
        }
        other_keys.clone()
    };
    for k in add {
        mine.add_nested_key(k);
    }
}

/// `Intent.replaceExtras(Intent src)`: the extras become a copy of `src`'s (or none).
pub fn replace_extras(this: &mut Intent, src: &Intent) {
    this.extras = src.extras.clone();
}

/// `Intent.getExtras() != null && hasIntent()`-style check used by the creator token code.
pub fn extras_have_intent(i: &Intent) -> bool {
    i.extras.as_ref().is_some_and(|b| b.has_intent())
}

/// `Intent.getCreatorToken()` seen as the binder-less record: whether a token is attached.
pub fn has_creator_token(i: &Intent) -> bool {
    i.creator_token_info.as_ref().is_some_and(|c| c.creator_token.is_some())
}

/// `Intent.filterHashCode()`-compatible bucket key (deterministic; not Java's value, only the semantics of
/// `filterEquals` matter): equal under `filterEquals` => equal hash.
pub fn filter_hash(i: &Intent) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    i.action.hash(&mut h);
    i.data.as_ref().map(|d| d.to_string()).hash(&mut h);
    i.mime_type.hash(&mut h);
    i.identifier.hash(&mut h);
    i.package.hash(&mut h);
    i.component.as_ref().map(|c| c.flatten_to_string()).hash(&mut h);
    for c in i.categories().iter() {
        c.hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_intent::{ClipData, ComponentName, Uri};

    fn comp(c: &str) -> ComponentName {
        ComponentName::new("p", c)
    }

    #[test]
    fn fills_only_what_is_undefined() {
        let mut a = Intent::with_action_and_data("A", Uri::parse("content://x/1"));
        let mut b = Intent::with_action("B");
        b.set_type(Some("text/plain"));
        b.add_category("c1");
        let ch = fill_in(&mut a, &b, 0);
        // the action is defined by a, the data too: only the categories come over
        assert_eq!(a.action.as_deref(), Some("A"));
        assert_eq!(a.data, Some(Uri::parse("content://x/1")));
        assert!(a.mime_type.is_none());
        assert!(a.has_category("c1"));
        assert_eq!(ch, FILL_IN_CATEGORIES);
    }

    #[test]
    fn doc_example_of_intent_fillin() {
        // A {data="foo", categories="bar"}, B {action="gotit", type="some/thing", categories="one","two"}
        let mut a = Intent::new();
        a.set_data(Some(Uri::parse("foo:x")));
        a.add_category("bar");
        let mut b = Intent::with_action("gotit");
        b.set_type(Some("some/thing"));
        b.add_category("one");
        b.add_category("two");
        let ch = fill_in(&mut a, &b, FILL_IN_DATA);
        assert_eq!(a.action.as_deref(), Some("gotit"));
        assert_eq!(a.mime_type.as_deref(), Some("some/thing"));
        assert!(a.data.is_none(), "FILL_IN_DATA replaces data AND type together");
        assert!(a.has_category("bar") && !a.has_category("one"));
        assert_eq!(ch, FILL_IN_ACTION | FILL_IN_DATA);
    }

    #[test]
    fn component_and_selector_need_the_explicit_flag() {
        let mut a = Intent::new();
        let mut b = Intent::new();
        b.set_component(Some(comp("X")));
        let mut sel = Intent::with_action("SEL");
        sel.set_package(Some("q"));
        b.selector = Some(Box::new(sel));
        assert_eq!(fill_in(&mut a, &b, 0), 0);
        assert!(a.component.is_none() && a.selector.is_none());
        let ch = fill_in(&mut a, &b, FILL_IN_COMPONENT | FILL_IN_SELECTOR);
        assert_eq!(ch, FILL_IN_COMPONENT | FILL_IN_SELECTOR);
        assert_eq!(a.component, Some(comp("X")));
        assert!(a.selector.is_some());
    }

    #[test]
    fn package_is_not_filled_while_a_selector_is_set() {
        let mut a = Intent::new();
        a.selector = Some(Box::new(Intent::with_action("S")));
        let mut b = Intent::new();
        b.set_package(Some("evil"));
        assert_eq!(fill_in(&mut a, &b, FILL_IN_PACKAGE), 0);
        assert!(a.package.is_none());
    }

    #[test]
    fn flags_are_always_or_ed_even_the_grant_flags() {
        let mut a = Intent::new();
        a.set_flags(0x10);
        let mut b = Intent::new();
        b.set_flags(FLAG_GRANT_READ_URI_PERMISSION | 0x4);
        fill_in(&mut a, &b, 0);
        assert_eq!(a.flags, 0x10 | FLAG_GRANT_READ_URI_PERMISSION | 0x4);
    }

    #[test]
    fn extras_merge_keeps_the_receivers_values_on_conflict() {
        let mut a = Intent::new();
        a.extras_mut().put_int("k", 1).put_int("only_a", 5);
        let mut b = Intent::new();
        b.extras_mut().put_int("k", 2).put_int("only_b", 7);
        fill_in(&mut a, &b, 0);
        let e = a.extras.as_ref().unwrap();
        assert_eq!(e.get_int("k"), 1, "the creator's extras win over the sender's");
        assert_eq!(e.get_int("only_a"), 5);
        assert_eq!(e.get_int("only_b"), 7, "the sender can add keys");
    }

    #[test]
    fn extras_are_taken_whole_when_the_receiver_has_none() {
        let mut a = Intent::new();
        let mut b = Intent::new();
        b.extras_mut().put_int("x", 3);
        fill_in(&mut a, &b, 0);
        assert_eq!(a.extras.as_ref().unwrap().get_int("x"), 3);
    }

    #[test]
    fn clip_data_only_when_undefined_or_flagged() {
        let mut a = Intent::new();
        a.clip_data = Some(ClipData::new_plain_text("l", "mine"));
        let mut b = Intent::new();
        b.clip_data = Some(ClipData::new_plain_text("l", "theirs"));
        assert_eq!(fill_in(&mut a, &b, 0), 0);
        assert_eq!(a.clip_data.as_ref().unwrap().items[0].text.as_deref(), Some("mine"));
        assert_eq!(fill_in(&mut a, &b, FILL_IN_CLIP_DATA), FILL_IN_CLIP_DATA);
        assert_eq!(a.clip_data.as_ref().unwrap().items[0].text.as_deref(), Some("theirs"));
    }

    #[test]
    fn content_user_hint_follows_copied_uris() {
        let mut a = Intent::new();
        let mut b = Intent::with_action_and_data("A", Uri::parse("content://x"));
        b.content_user_hint = 10;
        fill_in(&mut a, &b, 0);
        assert_eq!(a.content_user_hint, 10);
    }

    #[test]
    fn nested_keys_merge_and_clip_keys_follow_the_clip_data() {
        let mut a = Intent::new();
        let mut ta = CreatorTokenInfo::default();
        ta.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_EXTRA_PARCEL, key: Some("a".into()), index: 0 });
        ta.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_CLIP_DATA, key: None, index: 0 });
        a.creator_token_info = Some(ta);
        let mut b = Intent::new();
        let mut tb = CreatorTokenInfo::default();
        tb.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_EXTRA_PARCEL, key: Some("b".into()), index: 0 });
        tb.add_nested_key(NestedIntentKey { key_type: NestedIntentKey::TYPE_CLIP_DATA, key: None, index: 1 });
        b.creator_token_info = Some(tb);
        // clip data not filled: b's clip key is ignored
        fill_in(&mut a, &b, 0);
        let keys = a.creator_token_info.as_ref().unwrap().nested_intent_keys.clone().unwrap();
        assert!(keys.iter().any(|k| k.key.as_deref() == Some("b")));
        assert!(!keys.iter().any(|k| k.key_type == NestedIntentKey::TYPE_CLIP_DATA && k.index == 1));
        assert!(keys.iter().any(|k| k.key_type == NestedIntentKey::TYPE_CLIP_DATA && k.index == 0));
        // clip data filled: a's clip keys go, b's come
        b.clip_data = Some(ClipData::new_plain_text("l", "t"));
        fill_in(&mut a, &b, 0);
        let keys = a.creator_token_info.as_ref().unwrap().nested_intent_keys.clone().unwrap();
        assert!(!keys.iter().any(|k| k.key_type == NestedIntentKey::TYPE_CLIP_DATA && k.index == 0));
        assert!(keys.iter().any(|k| k.key_type == NestedIntentKey::TYPE_CLIP_DATA && k.index == 1));
    }

    #[test]
    fn filter_hash_agrees_with_filter_equals() {
        let mut a = Intent::with_action("A");
        a.add_category("x");
        a.extras_mut().put_int("e", 1);
        let mut b = a.clone();
        b.extras = None;
        assert!(a.filter_equals(&b));
        assert_eq!(filter_hash(&a), filter_hash(&b));
        b.set_package(Some("p"));
        assert!(!a.filter_equals(&b));
    }
}
