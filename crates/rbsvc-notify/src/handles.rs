//! The adapter's side of the opaque handles inside `rbnotify::NotificationData`: the parsed `Notification` of every
//! live record (`BlobRef`), interned icons (`IconRef`), pending intents (`PendingIntentRef`) and carried parcelables.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rbabi_intent::PendingIntent;
use rbabi_notif::convert::HandleStore;
use rbabi_notif::extras::Extras;
use rbabi_notif::icon::Icon;
use rbabi_notif::notification::Notification;
use rbabi_notif::region::Region;
use rbbinder::SpIBinder;
use rbnotify::{BlobRef, IconRef, PendingIntentRef};

use crate::env::PendingIntentSender;

/// A stable identity for a binder object: the address of a local one, the handle of a proxy.
pub fn binder_key(b: &SpIBinder) -> u64 {
    match b {
        SpIBinder::Local(l) => Arc::as_ptr(l) as *const () as usize as u64,
        SpIBinder::Remote(p) => (1u64 << 63) | p.handle() as u64,
    }
}

pub struct Handles {
    next: u64,
    notifs: HashMap<u64, Arc<Notification>>,
    extras: HashMap<u64, Extras>,
    blobs: HashMap<u64, (String, Region)>,
    icons: Vec<Icon>,
    pis: HashMap<u64, (PendingIntent, bool)>,
    sender: Arc<dyn PendingIntentSender>,
}

impl Handles {
    pub fn new(sender: Arc<dyn PendingIntentSender>) -> Handles {
        Handles { next: 1, notifs: HashMap::new(), extras: HashMap::new(), blobs: HashMap::new(), icons: Vec::new(), pis: HashMap::new(), sender }
    }
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    pub fn notification(&self, r: BlobRef) -> Option<Arc<Notification>> {
        self.notifs.get(&r.0).cloned()
    }
    pub fn replace_notification(&mut self, r: BlobRef, n: Notification) {
        self.notifs.insert(r.0, Arc::new(n));
    }
    pub fn icon(&self, r: IconRef) -> Option<&Icon> {
        self.icons.get(r.0 as usize)
    }
    pub fn blob(&self, r: BlobRef) -> Option<&(String, Region)> {
        self.blobs.get(&r.0)
    }
    pub fn extras(&self, r: BlobRef) -> Option<&Extras> {
        self.extras.get(&r.0)
    }
    pub fn live_notifications(&self) -> usize {
        self.notifs.len()
    }
    /// Drops every parsed notification (and extras / blobs) that is not in `keep`.
    pub fn gc(&mut self, keep: &HashSet<u64>) {
        self.notifs.retain(|k, _| keep.contains(k));
        self.extras.retain(|k, _| keep.contains(k));
        self.blobs.retain(|k, _| keep.contains(k));
    }
    pub fn send_pending_intent(&self, r: PendingIntentRef) -> Option<PendingIntent> {
        self.pis.get(&r.handle).map(|(p, _)| p.clone())
    }
}

impl HandleStore for Handles {
    fn store_notification(&mut self, n: &Notification) -> BlobRef {
        let id = self.id();
        self.notifs.insert(id, Arc::new(n.clone()));
        BlobRef(id)
    }
    fn store_extras(&mut self, e: &Extras) -> BlobRef {
        let id = self.id();
        self.extras.insert(id, e.clone());
        BlobRef(id)
    }
    fn store_blob(&mut self, class_name: &str, data: &Region) -> BlobRef {
        let id = self.id();
        self.blobs.insert(id, (class_name.to_string(), data.clone()));
        BlobRef(id)
    }
    fn intern_icon(&mut self, icon: &Icon) -> IconRef {
        if let Some(i) = self.icons.iter().position(|x| x == icon) {
            return IconRef(i as u64);
        }
        self.icons.push(icon.clone());
        IconRef(self.icons.len() as u64 - 1)
    }
    fn intern_pending_intent(&mut self, pi: &PendingIntent) -> PendingIntentRef {
        let key = pi.binder.as_ref().map(binder_key).unwrap_or(0);
        if let Some((_, imm)) = self.pis.get(&key) {
            return PendingIntentRef { handle: key, immutable: *imm };
        }
        let imm = self.sender.is_immutable(pi);
        self.pis.insert(key, (pi.clone(), imm));
        PendingIntentRef { handle: key, immutable: imm }
    }
    fn pending_intent(&self, r: PendingIntentRef) -> Option<PendingIntent> {
        self.send_pending_intent(r)
    }
}
