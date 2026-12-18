//! The things the core does not look inside (a `Bundle`, an `IntentSender` binder, a structure channel), by [`Handle`], with the
//! session that owns them: dropped with the session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rbabi_intent::Bundle;
use rbautofill::model::Handle;
use rbbinder::SpIBinder;

use crate::assist::HandleStore;

#[derive(Default)]
struct Inner {
    next: u64,
    bundles: HashMap<u64, (i32, Bundle)>,
    binders: HashMap<u64, (i32, SpIBinder)>,
}

/// Shared by the adapter: handles are created while parsing (`SessionHandles`) and looked up when effects are performed.
#[derive(Clone, Default)]
pub struct Handles(Arc<Mutex<Inner>>);

impl Handles {
    pub fn new() -> Handles {
        Handles::default()
    }
    /// A store that tags what it creates with `session`.
    pub fn for_session(&self, session: i32) -> SessionHandles {
        SessionHandles { h: self.clone(), session }
    }
    pub fn bundle(&self, h: Handle) -> Option<Bundle> {
        self.0.lock().unwrap().bundles.get(&h.0).map(|b| b.1.clone())
    }
    pub fn binder(&self, h: Handle) -> Option<SpIBinder> {
        self.0.lock().unwrap().binders.get(&h.0).map(|b| b.1.clone())
    }
    /// Handles with no session (the activity token of the client, its callback): owned by session 0 until `release_session(0)`.
    pub fn put_binder_for(&self, session: i32, b: SpIBinder) -> Handle {
        let mut g = self.0.lock().unwrap();
        g.next += 1;
        let id = g.next;
        g.binders.insert(id, (session, b));
        Handle(id)
    }
    pub fn put_bundle_for(&self, session: i32, b: Bundle) -> Handle {
        let mut g = self.0.lock().unwrap();
        g.next += 1;
        let id = g.next;
        g.bundles.insert(id, (session, b));
        Handle(id)
    }
    pub fn release(&self, h: Handle) {
        let mut g = self.0.lock().unwrap();
        g.bundles.remove(&h.0);
        g.binders.remove(&h.0);
    }
    /// Re-owns a handle (a session id is only known after `start_session`).
    pub fn adopt(&self, h: Handle, session: i32) {
        let mut g = self.0.lock().unwrap();
        if let Some(e) = g.bundles.get_mut(&h.0) {
            e.0 = session;
        }
        if let Some(e) = g.binders.get_mut(&h.0) {
            e.0 = session;
        }
    }
    pub fn release_session(&self, session: i32) {
        let mut g = self.0.lock().unwrap();
        g.bundles.retain(|_, v| v.0 != session);
        g.binders.retain(|_, v| v.0 != session);
    }
    pub fn count(&self) -> usize {
        let g = self.0.lock().unwrap();
        g.bundles.len() + g.binders.len()
    }
}

pub struct SessionHandles {
    h: Handles,
    session: i32,
}

impl HandleStore for SessionHandles {
    fn put_bundle(&mut self, b: Bundle) -> Handle {
        self.h.put_bundle_for(self.session, b)
    }
    fn put_binder(&mut self, b: SpIBinder) -> Handle {
        self.h.put_binder_for(self.session, b)
    }
}
