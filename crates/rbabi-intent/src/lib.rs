//! Android 16 QPR2 wire layouts for the types apps send in every Intent, Bundle and binder call.
//!
//! Everything here is bit-exact to the hand-written Java `writeToParcel` / `CREATOR.createFromParcel` of
//! the framework (read from `android/src/frameworks_base`), with the file and line cited in the comments of
//! each module, and golden-byte tests derived from that source. Version specific notes live in
//! `docs/abi/android16/intent.md`.
//!
//! * [`bundle`]: `Bundle`, `PersistableBundle` (typed or lossless raw blob) and [`value`]: `Parcel.writeValue`.
//! * [`uri`]: `Uri`. [`component`]: `ComponentName`.
//! * [`intent`]: `Intent`, `ClipData`, `ClipDescription`. [`filter`]: `IntentFilter` and matching.
//! * [`pattern`]: `PatternMatcher`. [`small`]: `UserHandle`, `ParcelUuid`, `Messenger`, `ResultReceiver`,
//!   `RemoteCallback`, `IntentSender`, `PendingIntent`, sparse arrays, array maps.
//! * [`slice`]: `ParceledListSlice`, `StringParceledListSlice`. [`registry`]: known Parcelable classes.
//! * [`consts`]: `Intent.ACTION_*`, `CATEGORY_*`, `EXTRA_*`, `FLAG_*` generated from Intent.java.
//!
//! Not here: `ResolveInfo` (it embeds `ActivityInfo`/`ServiceInfo`/..., owned by the package-info crate; an
//! `IntentFilter` plus an `Intent` is all this crate offers for resolution).
//!
//! Binder objects: a bundle (or parcelable) that holds a binder or file descriptor cannot be copied as bytes;
//! the typed [`Value`] / [`Bundle`] keep them as binders, and a raw blob that looks like it holds some is
//! decoded in place instead. See the notes on `Parcel::append_from` in the docs.

pub mod bundle;
#[cfg(test)]
mod fuzz;
pub mod component;
pub mod consts;
pub mod filter;
pub mod intent;
pub mod pattern;
pub mod registry;
pub mod slice;
pub mod small;
pub mod uri;
pub mod util;
pub mod value;

pub use bundle::{BUNDLE_MAGIC, BUNDLE_MAGIC_NATIVE, Bundle, BundleMap, PersistableBundle};
pub use component::ComponentName;
pub use filter::{AuthorityEntry, IntentFilter, UriRelativeFilter, UriRelativeFilterGroup};
pub use intent::{ClipData, ClipDescription, ClipItem, CreatorTokenInfo, Intent, NestedIntentKey};
pub use pattern::PatternMatcher;
pub use registry::{ClassKind, ClassRegistry, KnownParcelable};
pub use slice::{ParceledListSlice, SliceRetriever, StringParceledListSlice};
pub use small::{
    IntentSender, Messenger, ParcelUuid, PendingIntent, RemoteCallback, ResultReceiver, UserHandle,
};
pub use uri::{Part, PathPart, Uri, UriBuilder};
pub use util::{AbiError, AbiResult, JavaStringSet, java_string_hash, last_error, read_string8, write_string8};
pub use value::{BinderRef, NamedParcelable, ParcelableValue, Payload, Value};
