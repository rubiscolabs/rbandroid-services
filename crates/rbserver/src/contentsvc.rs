//! The `content` service (`android.content.IContentService`, `ContentService` of system_server): the observer registry every
//! `ContentResolver.registerContentObserver` / `notifyChange` goes through. It is not in the framework's service roster (it is
//! looked up as `ServiceManager.getService("content")` by `ContentResolver`), and apps NPE without it (found by stage 7: the
//! real SettingsProvider and Settings Intelligence die). Observers are matched like `ContentService.ObserverNode`: an observer
//! registered at a URI hears changes to that URI, to its descendants, and (with `notifyForDescendants`) to anything below it.
//! The sync methods are answered neutrally by the table face (`appface`): no sync adapters exist here.

use std::sync::{Arc, Mutex, Weak};

use rbabi_intent::Uri;
use rbbinder::parcelable::read_typed_object;
use rbbinder::status::*;
use rbbinder::{DeathRecipient, Parcel, Remotable, SpIBinder, FLAG_ONEWAY};

use crate::facade::TableFace;

const DESCRIPTOR: &str = "android.content.IContentService";
const UNREGISTER: u32 = 1;
const REGISTER: u32 = 2;
const NOTIFY: u32 = 3;
const OBSERVER: &str = "android.database.IContentObserver";
const ON_CHANGE_ETC: u32 = 2;

struct Observer {
    key: Vec<String>,
    descendants: bool,
    binder: SpIBinder,
    user: i32,
}

#[derive(Default)]
struct Registry {
    obs: Vec<Observer>,
}

pub struct ContentService {
    reg: Arc<Mutex<Registry>>,
    rest: TableFace,
    me: Mutex<Weak<ContentService>>,
}

struct Death {
    reg: Weak<Mutex<Registry>>,
}

impl DeathRecipient for Death {
    fn binder_died(&self, who: &SpIBinder) {
        if let Some(r) = self.reg.upgrade() {
            r.lock().unwrap().obs.retain(|o| !o.binder.ptr_eq(who));
        }
    }
}

/// `authority` + decoded path segments: the tree `ObserverNode` keeps.
fn key_of(u: &Uri) -> Vec<String> {
    let mut k = vec![u.authority().unwrap_or_default()];
    k.extend(u.path_segments());
    k
}

fn is_prefix(a: &[String], b: &[String]) -> bool {
    a.len() <= b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

impl ContentService {
    pub fn new(rest: TableFace) -> Arc<ContentService> {
        let s = Arc::new(ContentService { reg: Arc::new(Mutex::new(Registry::default())), rest, me: Mutex::new(Weak::new()) });
        *s.me.lock().unwrap() = Arc::downgrade(&s);
        s
    }

    pub fn into_binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::Local(self.clone())
    }

    pub fn observer_count(&self) -> usize {
        self.reg.lock().unwrap().obs.len()
    }

    fn register(&self, data: &mut Parcel) -> std::result::Result<(), StatusT> {
        let uri: Uri = read_typed_object(data)?.ok_or(UNEXPECTED_NULL)?;
        let descendants = data.read_bool()?;
        let binder = data.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
        let user = data.read_i32()?;
        let _target_sdk = data.read_i32()?;
        let mut g = self.reg.lock().unwrap();
        let first = !g.obs.iter().any(|o| o.binder.ptr_eq(&binder));
        g.obs.push(Observer { key: key_of(&uri), descendants, binder: binder.clone(), user });
        drop(g);
        if first {
            let _ = binder.link_to_death(Arc::new(Death { reg: Arc::downgrade(&self.reg) }));
        }
        Ok(())
    }

    fn unregister(&self, data: &mut Parcel) -> std::result::Result<(), StatusT> {
        let binder = data.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
        self.reg.lock().unwrap().obs.retain(|o| !o.binder.ptr_eq(&binder));
        Ok(())
    }

    fn notify(&self, data: &mut Parcel) -> std::result::Result<(), StatusT> {
        // Uri[] uris (writeTypedArray), IContentObserver observer, boolean observerWantsSelfNotifications, int flags,
        // int userHandle, int targetSdkVersion, String callingPackage
        let n = data.read_i32()?;
        let mut uris: Vec<Uri> = vec![];
        for _ in 0..n.max(0) {
            uris.push(read_typed_object(data)?.ok_or(UNEXPECTED_NULL)?);
        }
        let source = data.read_strong_binder()?;
        let wants_self = data.read_bool()?;
        let flags = data.read_i32()?;
        let user = data.read_i32()?;
        let targets: Vec<(SpIBinder, Vec<usize>)> = {
            let g = self.reg.lock().unwrap();
            let mut out: Vec<(SpIBinder, Vec<usize>)> = vec![];
            for o in &g.obs {
                if o.user != -1 && user != -1 && o.user != user && user != -2 {
                    continue;
                }
                let hit: Vec<usize> = uris
                    .iter()
                    .enumerate()
                    .filter(|(_, u)| {
                        let k = key_of(u);
                        // exact, below the notified URI, or the observer is above it and wants descendants
                        k == o.key || is_prefix(&k, &o.key) || (o.descendants && is_prefix(&o.key, &k))
                    })
                    .map(|(i, _)| i)
                    .collect();
                if hit.is_empty() {
                    continue;
                }
                let is_source = source.as_ref().is_some_and(|s| s.ptr_eq(&o.binder));
                if is_source && !wants_self {
                    continue;
                }
                match out.iter_mut().find(|(b, _)| b.ptr_eq(&o.binder)) {
                    Some((_, v)) => {
                        for h in hit {
                            if !v.contains(&h) {
                                v.push(h);
                            }
                        }
                    }
                    None => out.push((o.binder.clone(), hit)),
                }
            }
            out
        };
        for (b, idx) in targets {
            let mut d = Parcel::new();
            d.write_interface_token(OBSERVER);
            let is_source = source.as_ref().is_some_and(|s| s.ptr_eq(&b));
            d.write_bool(is_source);
            d.write_i32(idx.len() as i32);
            for i in &idx {
                d.write_i32(1);
                rbbinder::Parcelable::write_to_parcel(&uris[*i], &mut d);
            }
            d.write_i32(flags);
            d.write_i32(user.max(0));
            let _ = b.transact(ON_CHANGE_ETC, &d, FLAG_ONEWAY);
        }
        Ok(())
    }
}

impl Remotable for ContentService {
    fn descriptor(&self) -> String {
        DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if matches!(code, UNREGISTER | REGISTER | NOTIFY) {
            if !data.enforce_interface(DESCRIPTOR) {
                return BAD_TYPE;
            }
            let r = match code {
                UNREGISTER => self.unregister(data),
                REGISTER => self.register(data),
                _ => self.notify(data),
            };
            return match r {
                Ok(()) => {
                    if flags & FLAG_ONEWAY == 0 {
                        reply.write_no_exception();
                    }
                    OK
                }
                Err(e) => e,
            };
        }
        self.rest.on_transact(code, data, reply, flags)
    }
}
