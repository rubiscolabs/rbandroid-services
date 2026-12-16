//! `AnrTracker`: the pending (timeout time, connection) pairs of events waiting for `Finished`.

use std::collections::BTreeSet;

use super::entry::Token;
use crate::event::Nsecs;

#[derive(Default, Debug)]
pub struct AnrTracker {
    // ordered by (timeout, token); a multiset in the C++ (duplicates are harmless here because
    // seq numbers make (timeout, token) pairs of a connection distinct enough; erase removes one)
    items: BTreeSet<(Nsecs, Token, u32)>,
    counter: u32,
}

impl AnrTracker {
    pub fn insert(&mut self, timeout: Nsecs, token: Token) {
        self.counter = self.counter.wrapping_add(1);
        self.items.insert((timeout, token, self.counter));
    }
    /// Remove one entry for exactly `(timeout, token)`.
    pub fn erase(&mut self, timeout: Nsecs, token: Token) {
        if let Some(k) = self.items.iter().find(|(t, tok, _)| *t == timeout && *tok == token).copied() {
            self.items.remove(&k);
        }
    }
    pub fn erase_token(&mut self, token: Token) {
        self.items.retain(|(_, t, _)| *t != token);
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn first_timeout(&self) -> Nsecs {
        self.items.iter().next().map(|i| i.0).unwrap_or(Nsecs::MAX)
    }
    pub fn first_token(&self) -> Option<Token> {
        self.items.iter().next().map(|i| i.1)
    }
    pub fn clear(&mut self) {
        self.items.clear();
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
}
