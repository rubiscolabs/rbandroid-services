//! Binder identity: the core names clients, connections and windows by ids; the adapter owns the table that maps
//! a binder object to its id (the same remote object always interns to the same id) and back.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use rbbinder::SpIBinder;
use rbime::WindowToken;

use crate::traits::WindowTokens;

/// Identity of a binder: the local object, or the (driver connection, handle) of a remote one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinderKey {
    Local(usize),
    Remote(usize, u32),
}

pub fn binder_key(b: &SpIBinder) -> BinderKey {
    match b {
        SpIBinder::Local(l) => BinderKey::Local(std::sync::Arc::as_ptr(l) as *const () as usize),
        SpIBinder::Remote(p) => BinderKey::Remote(std::sync::Arc::as_ptr(p.process()) as *const () as usize, p.handle()),
    }
}

/// Interning table: binder <-> `u64`, holding a strong reference to each binder it knows. With `cap`, the oldest
/// entries are dropped when it grows past it (for ids whose release the service never hears about).
#[derive(Default)]
pub struct IdTable {
    by_key: HashMap<BinderKey, u64>,
    entries: HashMap<u64, (BinderKey, SpIBinder)>,
    order: VecDeque<u64>,
    next: u64,
    cap: Option<usize>,
}

impl IdTable {
    pub fn new() -> Self {
        IdTable { next: 1, ..Default::default() }
    }
    pub fn with_cap(cap: usize) -> Self {
        IdTable { next: 1, cap: Some(cap), ..Default::default() }
    }
    /// The id of `b` (assigned on first sight).
    pub fn intern(&mut self, b: &SpIBinder) -> u64 {
        let key = binder_key(b);
        if let Some(id) = self.by_key.get(&key) {
            return *id;
        }
        let id = self.next;
        self.next += 1;
        self.by_key.insert(key, id);
        self.entries.insert(id, (key, b.clone()));
        self.order.push_back(id);
        if let Some(cap) = self.cap {
            while self.entries.len() > cap {
                if let Some(old) = self.order.pop_front() {
                    self.remove(old);
                } else {
                    break;
                }
            }
        }
        id
    }
    pub fn get(&self, id: u64) -> Option<SpIBinder> {
        self.entries.get(&id).map(|(_, b)| b.clone())
    }
    pub fn lookup(&self, b: &SpIBinder) -> Option<u64> {
        self.by_key.get(&binder_key(b)).copied()
    }
    pub fn remove(&mut self, id: u64) -> Option<SpIBinder> {
        let (key, b) = self.entries.remove(&id)?;
        self.by_key.remove(&key);
        self.order.retain(|x| *x != id);
        Some(b)
    }
    /// The oldest id still present.
    pub fn first_id(&self) -> Option<u64> {
        self.order.front().copied()
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// `WindowTokens` that numbers window binders itself (used when no window manager supplies its own ids).
pub struct DefaultWindowTokens {
    table: Mutex<IdTable>,
}

impl DefaultWindowTokens {
    pub fn new() -> Self {
        DefaultWindowTokens { table: Mutex::new(IdTable::with_cap(512)) }
    }
}

impl Default for DefaultWindowTokens {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowTokens for DefaultWindowTokens {
    fn window_token(&self, binder: &SpIBinder) -> WindowToken {
        WindowToken(self.table.lock().unwrap().intern(binder))
    }
    fn forget(&self, window: WindowToken) {
        self.table.lock().unwrap().remove(window.0);
    }
}
