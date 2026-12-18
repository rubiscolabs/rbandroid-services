//! The class registry: which Parcelable classes this crate can *skip* and *decode*.
//!
//! Why it exists: `Parcel.writeValue` length-prefixes a `VAL_PARCELABLE` (Parcel.java:5153), so a Bundle
//! can carry **any** Parcelable as raw bytes ([`crate::value::ParcelableValue`]) without knowing it. Only the
//! elements of a `VAL_PARCELABLEARRAY` (`writeParcelableArray`, Parcel.java:4708) are written back to back with
//! no length each, so to carry such an array losslessly every element class must be known well enough to find
//! where its data ends. That is the registry's [`ClassKind::Skipper`]. A class whose entire parcel form is one
//! strong binder is [`ClassKind::SingleBinder`]: it cannot be copied as bytes (the binder object lives in the
//! parcel's side table), so it is carried as a binder instead.
//!
//! Unknown class in a `Parcelable[]` -> an error naming the class, never silent corruption.
//! Classes in Bundles commonly carry, pre-registered by [`ClassRegistry::standard`]: `Intent`, `Uri`
//! (3 flavours), `ComponentName`, `UserHandle`, `Rect`, `RectF`, `Point`, `PointF`, `ParcelUuid`,
//! `IntentFilter`, `PatternMatcher`, `ClipData`, `ClipDescription`, `Bundle`, `PersistableBundle`;
//! single-binder: `PendingIntent`, `IntentSender`, `Messenger`, `ResultReceiver`, `RemoteCallback`.
//! `android.graphics.Bitmap` and others stay unknown (Bitmap data can live in ashmem and has no cheap skip).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use rbabi_base::{Point, PointF, Rect, RectF};
use rbbinder::{PResult, Parcel, Parcelable};

use crate::bundle::{Bundle, PersistableBundle};
use crate::component::ComponentName;
use crate::filter::IntentFilter;
use crate::intent::{ClipData, ClipDescription, Intent};
use crate::pattern::PatternMatcher;
use crate::small::*;
use crate::uri::Uri;
use crate::util::*;
use crate::value::{NamedParcelable, ParcelableValue, Payload};

/// How to find the end of a class's `writeToParcel` output.
#[derive(Clone, Copy)]
pub enum ClassKind {
    /// Reads (and discards) one instance from the parcel.
    Skipper(fn(&mut Parcel) -> PResult<()>),
    /// The parcel form is exactly one strong binder.
    SingleBinder,
}

impl std::fmt::Debug for ClassKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClassKind::Skipper(_) => f.write_str("Skipper"),
            ClassKind::SingleBinder => f.write_str("SingleBinder"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClassRegistry {
    map: HashMap<String, ClassKind>,
}

fn skip<T: Parcelable>(p: &mut Parcel) -> PResult<()> {
    T::read_from_parcel(p).map(|_| ())
}

static GLOBAL: OnceLock<RwLock<Arc<ClassRegistry>>> = OnceLock::new();

impl ClassRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// The classes listed in the module docs.
    pub fn standard() -> Self {
        let mut r = ClassRegistry::empty();
        r.register(Intent::CLASS_NAME, ClassKind::Skipper(skip::<Intent>));
        for n in ["android.net.Uri$StringUri", "android.net.Uri$OpaqueUri", "android.net.Uri$HierarchicalUri"] {
            r.register(n, ClassKind::Skipper(skip::<Uri>));
        }
        r.register(ComponentName::CLASS_NAME, ClassKind::Skipper(skip::<ComponentName>));
        r.register(UserHandle::CLASS_NAME, ClassKind::Skipper(skip::<UserHandle>));
        r.register(Rect::CLASS_NAME, ClassKind::Skipper(skip::<Rect>));
        r.register("android.graphics.RectF", ClassKind::Skipper(skip::<RectF>));
        r.register("android.graphics.Point", ClassKind::Skipper(skip::<Point>));
        r.register("android.graphics.PointF", ClassKind::Skipper(skip::<PointF>));
        r.register(ParcelUuid::CLASS_NAME, ClassKind::Skipper(skip::<ParcelUuid>));
        r.register(IntentFilter::CLASS_NAME, ClassKind::Skipper(skip::<IntentFilter>));
        r.register(PatternMatcher::CLASS_NAME, ClassKind::Skipper(skip::<PatternMatcher>));
        r.register(ClipData::CLASS_NAME, ClassKind::Skipper(skip::<ClipData>));
        r.register(ClipDescription::CLASS_NAME, ClassKind::Skipper(skip::<ClipDescription>));
        r.register(Bundle::CLASS_NAME, ClassKind::Skipper(skip::<Bundle>));
        r.register(PersistableBundle::CLASS_NAME, ClassKind::Skipper(skip::<PersistableBundle>));
        for n in [
            PendingIntent::CLASS_NAME,
            IntentSender::CLASS_NAME,
            Messenger::CLASS_NAME,
            ResultReceiver::CLASS_NAME,
            RemoteCallback::CLASS_NAME,
        ] {
            r.register(n, ClassKind::SingleBinder);
        }
        r
    }

    pub fn register(&mut self, class_name: &str, kind: ClassKind) {
        self.map.insert(class_name.to_string(), kind);
    }

    pub fn get(&self, class_name: &str) -> Option<ClassKind> {
        self.map.get(class_name).copied()
    }

    pub fn contains(&self, class_name: &str) -> bool {
        self.map.contains_key(class_name)
    }

    /// The process-wide registry used by `Value::read`, `Bundle` reads and the `Parcelable` impls; a cheap
    /// snapshot (extend it with [`ClassRegistry::register_global`]).
    pub fn global() -> Arc<ClassRegistry> {
        let lock = GLOBAL.get_or_init(|| RwLock::new(Arc::new(ClassRegistry::standard())));
        lock.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Adds a class to the process-wide registry (for a class another crate owns, e.g. `ActivityInfo`).
    pub fn register_global(class_name: &str, kind: ClassKind) {
        let lock = GLOBAL.get_or_init(|| RwLock::new(Arc::new(ClassRegistry::standard())));
        let mut g = lock.write().unwrap_or_else(|e| e.into_inner());
        let mut next = (**g).clone();
        next.register(class_name, kind);
        *g = Arc::new(next);
    }

    /// Decodes a carried Parcelable if its class is one of ours.
    pub fn decode_known(&self, pv: &ParcelableValue) -> AbiResult<KnownParcelable> {
        let n = pv.class_name.as_str();
        Ok(match (n, &pv.payload) {
            (Intent::CLASS_NAME, _) => KnownParcelable::Intent(pv.decode()?),
            ("android.net.Uri$StringUri" | "android.net.Uri$OpaqueUri" | "android.net.Uri$HierarchicalUri", _) => {
                KnownParcelable::Uri(pv.decode()?)
            }
            (ComponentName::CLASS_NAME, _) => KnownParcelable::ComponentName(pv.decode()?),
            (UserHandle::CLASS_NAME, _) => KnownParcelable::UserHandle(pv.decode()?),
            (Rect::CLASS_NAME, _) => KnownParcelable::Rect(pv.decode()?),
            (ParcelUuid::CLASS_NAME, _) => KnownParcelable::ParcelUuid(pv.decode()?),
            (IntentFilter::CLASS_NAME, _) => KnownParcelable::IntentFilter(pv.decode()?),
            (ClipData::CLASS_NAME, _) => KnownParcelable::ClipData(pv.decode()?),
            (Bundle::CLASS_NAME, _) => KnownParcelable::Bundle(pv.decode()?),
            (PersistableBundle::CLASS_NAME, _) => KnownParcelable::PersistableBundle(pv.decode()?),
            (PendingIntent::CLASS_NAME, Payload::Binder(b)) => {
                KnownParcelable::PendingIntent(PendingIntent { binder: b.as_ref().map(|b| b.0.clone()) })
            }
            (IntentSender::CLASS_NAME, Payload::Binder(b)) => {
                KnownParcelable::IntentSender(IntentSender { binder: b.as_ref().map(|b| b.0.clone()) })
            }
            (Messenger::CLASS_NAME, Payload::Binder(b)) => {
                KnownParcelable::Messenger(Messenger { binder: b.as_ref().map(|b| b.0.clone()) })
            }
            _ => KnownParcelable::Other(pv.clone()),
        })
    }
}

/// A carried Parcelable decoded into one of this crate's types.
#[derive(Debug, Clone, PartialEq)]
pub enum KnownParcelable {
    Intent(Intent),
    Uri(Uri),
    ComponentName(ComponentName),
    UserHandle(UserHandle),
    Rect(Rect),
    ParcelUuid(ParcelUuid),
    IntentFilter(IntentFilter),
    ClipData(ClipData),
    Bundle(Bundle),
    PersistableBundle(PersistableBundle),
    PendingIntent(PendingIntent),
    IntentSender(IntentSender),
    Messenger(Messenger),
    /// Not one of ours: still carried untouched.
    Other(ParcelableValue),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    #[test]
    fn standard_registry_knows_the_common_classes() {
        let r = ClassRegistry::standard();
        for n in ["android.content.Intent", "android.net.Uri$StringUri", "android.os.UserHandle", "android.app.PendingIntent"] {
            assert!(r.contains(n), "{n}");
        }
        assert!(!r.contains("android.graphics.Bitmap"));
    }

    #[test]
    fn parcelable_array_of_intents_and_uris_is_carried_losslessly() {
        let mut p = Parcel::new();
        p.write_i32(crate::value::VAL_PARCELABLEARRAY);
        write_length_prefixed(&mut p, |p| {
            p.write_i32(3);
            p.write_string16(Some("android.content.Intent"));
            Intent::with_action("a.B").write_to_parcel(p);
            p.write_string16(None);
            p.write_string16(Some("android.net.Uri$StringUri"));
            Uri::parse("x:y").write_to_parcel(p);
        });
        let bytes = p.data().to_vec();
        p.rewind();
        let v = Value::read(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        let Value::ParcelableArray(a) = &v else { panic!("{v:?}") };
        assert_eq!(a.len(), 3);
        assert!(a[1].is_none());
        let reg = ClassRegistry::standard();
        match reg.decode_known(a[0].as_ref().unwrap()).unwrap() {
            KnownParcelable::Intent(i) => assert_eq!(i.action.as_deref(), Some("a.B")),
            other => panic!("{other:?}"),
        }
        match reg.decode_known(a[2].as_ref().unwrap()).unwrap() {
            KnownParcelable::Uri(u) => assert_eq!(u.to_string(), "x:y"),
            other => panic!("{other:?}"),
        }
        // and writing it back reproduces the input exactly
        let mut out = Parcel::new();
        v.write(&mut out);
        assert_eq!(out.data(), &bytes[..]);
    }

    #[test]
    fn single_binder_classes_are_carried_as_binders() {
        let b = SpIBinder_for_test();
        let mut bundle = Bundle::new();
        bundle.put_parcelable_value("pi", ParcelableValue::from_binder("android.app.PendingIntent", Some(b.clone())));
        let mut p = Parcel::new();
        bundle.write_to_parcel(&mut p);
        p.rewind();
        let back = Bundle::read_from_parcel(&mut p).unwrap();
        assert!(!back.is_raw());
        let pv = back.get_parcelable("pi").unwrap();
        match ClassRegistry::standard().decode_known(pv).unwrap() {
            KnownParcelable::PendingIntent(pi) => assert!(pi.binder.unwrap().ptr_eq(&b)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unknown_app_parcelable_holding_a_binder_is_forwarded_with_its_object() {
        // androidx.test's InstrumentationConnection puts an app-defined Parcelable around an IBinder into an Intent extra
        let b = SpIBinder_for_test();
        let mut p = Parcel::new();
        p.write_i32(1); // one entry
        p.write_string16(Some("k"));
        p.write_i32(crate::value::VAL_PARCELABLE);
        crate::util::write_length_prefixed(&mut p, |p| {
            p.write_string16(Some("androidx.test.internal.runner.ParcelableBinderLike"));
            p.write_i32(7);
            p.write_strong_binder(Some(&b));
            p.write_i32(8);
        });
        let mut q = Parcel::new();
        q.append_from(&p, 0, p.data_size()).unwrap();
        // read it back through Value::read of the entry
        let mut r = Parcel::new();
        r.write_i32(crate::value::VAL_PARCELABLE);
        crate::util::write_length_prefixed(&mut r, |r| {
            r.write_string16(Some("androidx.test.internal.runner.ParcelableBinderLike"));
            r.write_i32(7);
            r.write_strong_binder(Some(&b));
            r.write_i32(8);
        });
        r.rewind();
        let v = Value::read(&mut r).expect("an unknown parcelable with a binder is carried, not refused");
        let Value::Parcelable(pv) = &v else { panic!("{v:?}") };
        assert!(matches!(pv.payload, crate::value::Payload::Slice(_)), "{pv:?}");
        let mut out = Parcel::new();
        v.write(&mut out);
        assert_eq!(out.object_count(), 1, "the binder object travels with the bytes");
    }

    #[allow(non_snake_case)]
    fn SpIBinder_for_test() -> rbbinder::SpIBinder {
        crate::util::test_binder()
    }

    #[test]
    fn unknown_binder_carrying_parcelable_is_carried_with_its_object_not_corrupted() {
        // an unregistered class whose data holds a binder object: it used to be refused (and with it the whole Intent: oracle workflow 4)
        let mut p = Parcel::new();
        p.write_i32(crate::value::VAL_PARCELABLE);
        write_length_prefixed(&mut p, |p| {
            p.write_string16(Some("com.example.HoldsBinder"));
            p.write_strong_binder(Some(&SpIBinder_for_test()));
        });
        p.rewind();
        let v = Value::read(&mut p).unwrap();
        let Value::Parcelable(pv) = &v else { panic!("{v:?}") };
        assert_eq!(pv.class_name, "com.example.HoldsBinder");
        assert!(matches!(pv.payload, crate::value::Payload::Slice(_)));
        let mut out = Parcel::new();
        v.write(&mut out);
        assert_eq!(out.object_count(), 1);
    }

    #[test]
    fn extending_the_global_registry() {
        fn skip_two_ints(p: &mut Parcel) -> PResult<()> {
            p.read_i32()?;
            p.read_i32()?;
            Ok(())
        }
        ClassRegistry::register_global("com.example.TwoInts", ClassKind::Skipper(skip_two_ints));
        let v = Value::ParcelableArray(vec![Some(
            ParcelableValue::from_bytes("com.example.TwoInts", vec![1, 0, 0, 0, 2, 0, 0, 0]).unwrap(),
        )]);
        let mut p = Parcel::new();
        v.write(&mut p);
        p.rewind();
        assert_eq!(Value::read(&mut p).unwrap(), v);
    }

    #[test]
    fn bundle_array_element_is_skipped_by_its_blob_length() {
        let mut b = Bundle::new();
        b.put_int("a", 1);
        let mut p = Parcel::new();
        p.write_i32(crate::value::VAL_PARCELABLEARRAY);
        write_length_prefixed(&mut p, |p| {
            p.write_i32(2);
            p.write_string16(Some("android.os.Bundle"));
            b.write_to_parcel(p);
            p.write_string16(Some("android.os.Bundle"));
            Bundle::new().write_to_parcel(p);
        });
        p.rewind();
        let v = Value::read(&mut p).unwrap();
        assert!(matches!(v, Value::ParcelableArray(ref a) if a.len() == 2));
    }
}
