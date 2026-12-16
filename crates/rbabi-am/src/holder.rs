//! `android.app.ContentProviderHolder` (`core/java/android/app/ContentProviderHolder.java`).
//!
//! `writeToParcel` (:62-72) in order:
//!
//! | # | field | wire |
//! |---|---|---|
//! | 1 | `info` | `ProviderInfo.writeToParcel` directly (no typed-object marker; the `ApplicationInfo` inside begins with its squash marker `0`) |
//! | 2 | `provider` | strong binder (`provider.asBinder()`, null = null object) |
//! | 3 | `connection` | strong binder |
//! | 4 | `noReleaseNeeded` | int32 |
//! | 5 | `mLocal` | int32 |
//! | 6 | `noReleaseNeededIfUnstable` | int32 (written unconditionally; the aconfig flag `android.app.skip_ref_content_provider` only decides the *value*, see `docs/svc/am.md`) |
//!
//! The reader (`ContentProviderHolder(Parcel)`, :90-98) mirrors it. AIDL puts `1` (a typed-object
//! marker) in front when the holder is a method argument or return value; [`ContentProviderHolder`]'s
//! `Parcelable` impl is the bare body, use `rbbinder::parcelable::{write,read}_typed_object` for the marker.

use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};
use rbabi_app::ProviderInfo;
use rbabi_intent::NamedParcelable;

#[derive(Debug, Clone)]
pub struct ContentProviderHolder {
    pub info: ProviderInfo,
    /// The provider's `IContentProvider` binder.
    pub provider: Option<SpIBinder>,
    /// The `ContentProviderConnection` binder (ref counts); null for local providers.
    pub connection: Option<SpIBinder>,
    pub no_release_needed: bool,
    pub no_release_needed_if_unstable: bool,
    pub local: bool,
}

impl ContentProviderHolder {
    pub fn new(info: ProviderInfo) -> Self {
        ContentProviderHolder {
            info,
            provider: None,
            connection: None,
            no_release_needed: false,
            no_release_needed_if_unstable: false,
            local: false,
        }
    }
}

impl PartialEq for ContentProviderHolder {
    fn eq(&self, o: &Self) -> bool {
        fn same(a: &Option<SpIBinder>, b: &Option<SpIBinder>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => a.ptr_eq(b),
                _ => false,
            }
        }
        self.info == o.info
            && same(&self.provider, &o.provider)
            && same(&self.connection, &o.connection)
            && self.no_release_needed == o.no_release_needed
            && self.no_release_needed_if_unstable == o.no_release_needed_if_unstable
            && self.local == o.local
    }
}

impl Parcelable for ContentProviderHolder {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.info.write(p);
        p.write_strong_binder(self.provider.as_ref());
        p.write_strong_binder(self.connection.as_ref());
        p.write_bool(self.no_release_needed);
        p.write_bool(self.local);
        p.write_bool(self.no_release_needed_if_unstable);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let info = ProviderInfo::read(p)?;
        let provider = p.read_strong_binder()?;
        let connection = p.read_strong_binder()?;
        let no_release_needed = p.read_i32()? != 0;
        let local = p.read_i32()? != 0;
        let no_release_needed_if_unstable = p.read_i32()? != 0;
        Ok(ContentProviderHolder { info, provider, connection, no_release_needed, no_release_needed_if_unstable, local })
    }
}

impl NamedParcelable for ContentProviderHolder {
    const CLASS_NAME: &'static str = "android.app.ContentProviderHolder";
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_app::ComponentInfo;

    fn info() -> ProviderInfo {
        let mut c = ComponentInfo::default();
        c.item.name = Some("p.Provider".into());
        c.item.package_name = Some("p".into());
        ProviderInfo::new(c, "p.auth")
    }

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn tail_order_is_provider_connection_no_release_local_no_release_if_unstable() {
        // ContentProviderHolder.java:62-72
        let mut h = ContentProviderHolder::new(info());
        h.no_release_needed = true;
        h.local = false;
        h.no_release_needed_if_unstable = true;
        let mut p = Parcel::new();
        h.write_to_parcel(&mut p);
        let w = words(&p);
        let n = w.len();
        assert_eq!(&w[n - 3..], &[1, 0, 1], "noReleaseNeeded, mLocal, noReleaseNeededIfUnstable");
        // before them: two null strong binders (a 24-byte flat_binder_object + the stability word each = 7 words)
        // and before those, ProviderInfo's last field isSyncable (false here)
        assert_eq!(w[n - 3 - 14 - 1], 0);
    }

    #[test]
    fn info_comes_first_without_a_typed_object_marker() {
        let h = ContentProviderHolder::new(info());
        let mut p = Parcel::new();
        h.write_to_parcel(&mut p);
        let mut q = Parcel::new();
        h.info.write(&mut q);
        assert_eq!(&p.data()[..q.data_size()], q.data(), "ProviderInfo.writeToParcel is written inline");
        // and it starts with the ApplicationInfo squash marker chain of PackageItemInfo: String8 name
        assert_eq!(p.data_size(), q.data_size() + 2 * 28 + 12);
    }

    #[test]
    fn round_trip_with_binders() {
        let b = crate::testutil::dummy_binder();
        let mut h = ContentProviderHolder::new(info());
        h.provider = Some(b.clone());
        h.connection = Some(b);
        h.local = true;
        let mut p = Parcel::new();
        rbbinder::parcelable::write_typed_object(&mut p, Some(&h));
        p.rewind();
        let back: ContentProviderHolder = rbbinder::parcelable::read_typed_object(&mut p).unwrap().unwrap();
        assert_eq!(back, h);
    }
}
