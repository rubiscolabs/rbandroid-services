//! Binder object bookkeeping: which callback binder is which `WatcherId`, which token binder is which token id, and
//! the attribution sources handed out by `registerAttributionSource`.
//!
//! Identity of a binder is `(process state, handle)` for a proxy and the address of the object for a local one; the
//! registry holds a *strong* reference only for binders it linked a death recipient to (callbacks, client tokens), and a
//! *weak* one for the tokens of registered attribution sources (Android keeps those in a `WeakHashMap`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rbabi_perm::AttributionSourceState;
use rbbinder::{SpIBinder, WpIBinder};
use rbperm::WatcherId;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum BinderKey {
    Local(usize),
    Remote(usize, u32),
}

pub(crate) fn key_of(b: &SpIBinder) -> BinderKey {
    match b {
        SpIBinder::Local(l) => BinderKey::Local(std::sync::Arc::as_ptr(l) as *const () as usize),
        SpIBinder::Remote(p) => BinderKey::Remote(std::sync::Arc::as_ptr(p.process()) as usize, p.handle()),
    }
}

/// The kinds of registration a callback binder can hold (a binder may hold several).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum WatcherKind {
    PermissionsChange,
    Mode,
    Active,
    Started,
    Noted,
    /// parameter = the package name of `startWatchingAsyncNoted`.
    AsyncNoted,
}

pub(crate) struct Watcher {
    pub binder: SpIBinder,
    pub kinds: BTreeMap<WatcherKind, BTreeSet<String>>,
    pub cookie: Option<u64>,
}

struct Token {
    id: u64,
    weak: WpIBinder,
    strong: Option<SpIBinder>,
    cookie: Option<u64>,
}

pub(crate) struct Registered {
    pub weak: WpIBinder,
    /// The source as registered, `token` cleared (Android stores it with the default token).
    pub state: AttributionSourceState,
}

#[derive(Default)]
pub(crate) struct Registry {
    next_watcher: u64,
    watchers: HashMap<WatcherId, Watcher>,
    watcher_by_key: HashMap<BinderKey, WatcherId>,
    next_token: u64,
    tokens: HashMap<BinderKey, Token>,
    token_keys: HashMap<u64, BinderKey>,
    registered: HashMap<u64, Registered>,
    sweep_at: usize,
}

impl Registry {
    // ---- watchers -------------------------------------------------------------------------------------------

    /// Registers `kind` (+ parameter) for the binder; returns its `WatcherId` and whether the binder is new (the caller
    /// links the death recipient then).
    pub fn watcher_register(&mut self, b: &SpIBinder, kind: WatcherKind, param: &str) -> (WatcherId, bool) {
        let key = key_of(b);
        let (id, new) = match self.watcher_by_key.get(&key) {
            Some(id) if self.watchers.get(id).is_some_and(|w| w.binder.ptr_eq(b)) => (*id, false),
            _ => {
                self.next_watcher += 1;
                let id = WatcherId(self.next_watcher);
                self.watchers.insert(id, Watcher { binder: b.clone(), kinds: BTreeMap::new(), cookie: None });
                self.watcher_by_key.insert(key, id);
                (id, true)
            }
        };
        self.watchers.get_mut(&id).unwrap().kinds.entry(kind).or_default().insert(param.to_string());
        (id, new)
    }

    pub fn watcher_set_cookie(&mut self, id: WatcherId, cookie: u64) {
        if let Some(w) = self.watchers.get_mut(&id) {
            w.cookie = Some(cookie);
        }
    }

    /// Drops one registration. `Some((id, removed))` when the binder is known; `removed` carries the binder and its
    /// death cookie when this was its last registration (the caller unlinks the recipient).
    pub fn watcher_unregister(
        &mut self,
        b: &SpIBinder,
        kind: WatcherKind,
        param: &str,
    ) -> Option<(WatcherId, Option<(SpIBinder, Option<u64>)>)> {
        let key = key_of(b);
        let id = *self.watcher_by_key.get(&key)?;
        let w = self.watchers.get_mut(&id)?;
        if !w.binder.ptr_eq(b) {
            return None;
        }
        if let Some(params) = w.kinds.get_mut(&kind) {
            params.remove(param);
            if params.is_empty() {
                w.kinds.remove(&kind);
            }
        }
        if w.kinds.is_empty() {
            let w = self.watchers.remove(&id).unwrap();
            self.watcher_by_key.remove(&key);
            return Some((id, Some((w.binder, w.cookie))));
        }
        Some((id, None))
    }

    pub fn watcher_binder(&self, id: WatcherId) -> Option<SpIBinder> {
        self.watchers.get(&id).map(|w| w.binder.clone())
    }

    pub fn watcher_remove(&mut self, id: WatcherId) -> Option<Watcher> {
        let w = self.watchers.remove(&id)?;
        self.watcher_by_key.remove(&key_of(&w.binder));
        Some(w)
    }

    pub fn watcher_count(&self) -> usize {
        self.watchers.len()
    }

    // ---- tokens -----------------------------------------------------------------------------------------------

    /// The id of a token binder (allocating one for a binder not seen before).
    pub fn token_id(&mut self, b: &SpIBinder) -> (u64, bool) {
        let key = key_of(b);
        if let Some(t) = self.tokens.get(&key) {
            let alive = t.strong.as_ref().is_some_and(|s| s.ptr_eq(b)) || t.weak.upgrade().is_some_and(|s| s.ptr_eq(b));
            if alive {
                return (t.id, false);
            }
            let old = self.tokens.remove(&key).unwrap();
            self.token_keys.remove(&old.id);
        }
        self.sweep();
        self.next_token += 1;
        let id = self.next_token;
        self.tokens.insert(key, Token { id, weak: b.downgrade(), strong: None, cookie: None });
        self.token_keys.insert(id, key);
        (id, true)
    }

    /// The id of a token binder only if it is already known.
    pub fn token_id_if_known(&self, b: &SpIBinder) -> Option<u64> {
        let t = self.tokens.get(&key_of(b))?;
        let alive = t.strong.as_ref().is_some_and(|s| s.ptr_eq(b)) || t.weak.upgrade().is_some_and(|s| s.ptr_eq(b));
        alive.then_some(t.id)
    }

    pub fn token_needs_link(&self, id: u64) -> bool {
        self.token_keys.get(&id).and_then(|k| self.tokens.get(k)).is_some_and(|t| t.cookie.is_none() && t.strong.is_none())
    }

    pub fn token_set_linked(&mut self, id: u64, strong: SpIBinder, cookie: u64) {
        if let Some(t) = self.token_keys.get(&id).and_then(|k| self.tokens.get_mut(k)) {
            t.strong = Some(strong);
            t.cookie = Some(cookie);
        }
    }

    /// Forgets a token (its binder died). Returns whether it was known.
    pub fn token_remove(&mut self, id: u64) -> bool {
        let Some(key) = self.token_keys.remove(&id) else { return false };
        self.tokens.remove(&key);
        self.registered.remove(&id);
        true
    }

    /// Tokens whose binder is gone and that nothing keeps alive; returns the ids of registered attribution sources that
    /// vanished with them (the caller unregisters those in the core).
    pub fn prune(&mut self) -> Vec<u64> {
        let dead: Vec<u64> = self
            .tokens
            .values()
            .filter(|t| t.strong.is_none() && t.weak.upgrade().is_none())
            .map(|t| t.id)
            .collect();
        let mut gone = Vec::new();
        for id in dead {
            if let Some(k) = self.token_keys.remove(&id) {
                self.tokens.remove(&k);
            }
            if self.registered.remove(&id).is_some() {
                gone.push(id);
            }
        }
        gone
    }

    fn sweep(&mut self) {
        if self.tokens.len() >= self.sweep_at.max(64) {
            let _ = self.prune();
            self.sweep_at = self.tokens.len() * 2;
        }
    }

    // ---- registered attribution sources ------------------------------------------------------------------------------

    pub fn register_source(&mut self, id: u64, token: &SpIBinder, mut state: AttributionSourceState) {
        state.token = None;
        self.registered.insert(id, Registered { weak: token.downgrade(), state });
    }

    pub fn registered(&self, id: u64) -> Option<&AttributionSourceState> {
        self.registered.get(&id).filter(|r| r.weak.upgrade().is_some()).map(|r| &r.state)
    }

    /// Live registered sources of `uid`.
    pub fn registered_count(&self, uid: i32) -> usize {
        self.registered.values().filter(|r| r.state.uid == uid && r.weak.upgrade().is_some()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{FnService, Parcel};

    fn binder() -> SpIBinder {
        SpIBinder::new_local(FnService { descriptor: "t".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 })
    }

    #[test]
    fn a_binder_keeps_one_watcher_id_across_registrations_and_kinds() {
        let mut r = Registry::default();
        let b = binder();
        let (id, new) = r.watcher_register(&b, WatcherKind::Mode, "");
        assert!(new);
        let (id2, new2) = r.watcher_register(&b, WatcherKind::Active, "");
        assert_eq!((id2, new2), (id, false));
        let (other, _) = r.watcher_register(&binder(), WatcherKind::Mode, "");
        assert_ne!(other, id);
        assert_eq!(r.watcher_count(), 2);
        // dropping one kind keeps the binder; the last kind forgets it
        let (_, last) = r.watcher_unregister(&b, WatcherKind::Mode, "").unwrap();
        assert!(last.is_none());
        let (_, last) = r.watcher_unregister(&b, WatcherKind::Active, "").unwrap();
        assert!(last.is_some());
        assert_eq!(r.watcher_count(), 1);
        assert!(r.watcher_unregister(&b, WatcherKind::Active, "").is_none(), "unknown binder");
    }

    #[test]
    fn async_registrations_are_per_package() {
        let mut r = Registry::default();
        let b = binder();
        r.watcher_register(&b, WatcherKind::AsyncNoted, "a");
        r.watcher_register(&b, WatcherKind::AsyncNoted, "b");
        assert!(r.watcher_unregister(&b, WatcherKind::AsyncNoted, "a").unwrap().1.is_none());
        assert!(r.watcher_unregister(&b, WatcherKind::AsyncNoted, "b").unwrap().1.is_some());
    }

    #[test]
    fn token_ids_are_stable_per_object_and_pruned_when_the_object_goes() {
        let mut r = Registry::default();
        let t = binder();
        let (id, new) = r.token_id(&t);
        assert!(new);
        assert_eq!(r.token_id(&t), (id, false));
        assert_eq!(r.token_id_if_known(&t), Some(id));
        let st = AttributionSourceState::new(10_001, "a", None);
        r.register_source(id, &t, st);
        assert_eq!(r.registered_count(10_001), 1);
        assert!(r.registered(id).is_some());
        assert!(r.prune().is_empty(), "alive: nothing to prune");
        drop(t);
        assert_eq!(r.registered_count(10_001), 0, "a dead token does not count");
        assert_eq!(r.prune(), vec![id]);
        assert!(r.registered(id).is_none());
    }

    #[test]
    fn a_new_object_at_a_reused_address_gets_a_new_id() {
        let mut r = Registry::default();
        let first = binder();
        let (id1, _) = r.token_id(&first);
        drop(first);
        // allocate until the allocator hands the address back (or give up: ids must differ either way)
        for _ in 0..64 {
            let b = binder();
            let (id, _) = r.token_id(&b);
            assert_ne!(id, id1);
        }
    }

    #[test]
    fn many_tokens_are_swept_lazily() {
        let mut r = Registry::default();
        for _ in 0..500 {
            let t = binder();
            r.token_id(&t);
        }
        assert!(r.tokens.len() < 300, "dead tokens were swept while inserting ({})", r.tokens.len());
    }
}
