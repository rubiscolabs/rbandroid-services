//! `ParceledListSlice` as it appears in `IPackageManager` / `IPackageInstaller`: a method result or an argument
//! is a *typed object* (`writeTypedObject` / `readTypedObject(ParceledListSlice.CREATOR)`): int32 `1` followed
//! by the slice (`BaseParceledListSlice.writeToParcel`, `:172`), or int32 `0` for null. The slice itself is
//! `rbabi_intent::ParceledListSlice`; this module adds the typed-object framing and the chunking policy
//! (inline while the parcel is below 64 KiB, the rest through a retriever binder served by this process).

use rbabi_intent::{AbiResult, ParceledListSlice, SliceRetriever};
use rbbinder::{Parcel, Parcelable};

/// Writes a method result of type `ParceledListSlice<T>` (`marker 1` + slice). Elements are inline while the parcel
/// is smaller than [`MAX_IPC_SIZE`]; the remainder is served by a retriever binder (`SliceRetriever`) exactly like
/// Java's `BaseParceledListSlice`. `class_name` is `T`'s `Class.getName()`.
pub fn write_slice<T: Parcelable + Clone + Send + Sync + 'static>(p: &mut Parcel, class_name: &str, items: &[T]) {
    write_slice_limit(p, class_name, items, usize::MAX)
}

/// As [`write_slice`] with an explicit inline element limit (`mInlineCountLimit`; tests use a small one to force the retriever).
pub fn write_slice_limit<T: Parcelable + Clone + Send + Sync + 'static>(p: &mut Parcel, class_name: &str, items: &[T], max_inline: usize) {
    p.write_i32(1);
    let slice = ParceledListSlice::new(class_name, items.to_vec());
    let all = items.to_vec();
    slice.write_chunked(p, max_inline, move || SliceRetriever::new(all).into_binder());
}

/// A `null` slice result (`writeTypedObject(null)`).
pub fn write_null_slice(p: &mut Parcel) {
    p.write_i32(0);
}

/// Reads a `ParceledListSlice<T>` result/argument (null -> `None`), following the retriever for long lists.
pub fn read_slice<T: Parcelable>(p: &mut Parcel) -> AbiResult<Option<Vec<T>>> {
    if p.read_i32().map_err(rbabi_intent::AbiError::from)? == 0 {
        return Ok(None);
    }
    Ok(Some(ParceledListSlice::<T>::read_checked(p)?.items))
}

/// The class name a slice carries, without decoding the elements (diagnostics and tests).
pub fn peek_class_name(p: &Parcel) -> Option<String> {
    let mut q = Parcel::from_bytes(p.data().to_vec());
    q.read_i32().ok()?; // marker
    if q.read_i32().ok()? <= 0 {
        return None;
    }
    q.read_string16().ok().flatten()
}

/// A retriever binder (kept alive by the caller) is a local binder; tests use this to check a slice was chunked.
pub fn has_retriever(p: &Parcel) -> bool {
    !p.binder_object_offsets().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::misc::ChangedPackages;
    use crate::util::classes;
    use crate::{PackageInfo, Signature};

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// `writeTypedObject(slice)`: marker 1, count, class name String16, then per element `1` + data
    /// (BaseParceledListSlice.java:172-200); two `ChangedPackages(1, null)` = `1, -1` each.
    #[test]
    fn inline_slice_golden() {
        let mut p = Parcel::new();
        let items = vec![ChangedPackages { sequence_number: 1, package_names: None }, ChangedPackages { sequence_number: 2, package_names: None }];
        write_slice(&mut p, "android.content.pm.ChangedPackages", &items);
        let name = "android.content.pm.ChangedPackages";
        // marker, N=2, String16 len, UTF-16 units + NUL padded, then (1, seq, -1) x 2
        let mut e = vec![1, 2, name.len() as i32];
        let mut units: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        units.extend([0, 0]);
        while units.len() % 4 != 0 {
            units.push(0);
        }
        e.extend(units.chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        e.extend([1, 1, -1, 1, 2, -1]);
        assert_eq!(words(&p), e);
        assert!(!has_retriever(&p));
        assert_eq!(peek_class_name(&p).as_deref(), Some(name));
        p.rewind();
        assert_eq!(read_slice::<ChangedPackages>(&mut p).unwrap().unwrap(), items);
    }

    #[test]
    fn empty_and_null_slices() {
        let mut p = Parcel::new();
        write_slice::<ChangedPackages>(&mut p, "x", &[]);
        assert_eq!(words(&p), vec![1, 0]);
        p.rewind();
        assert_eq!(read_slice::<ChangedPackages>(&mut p).unwrap().unwrap(), vec![]);
        let mut p = Parcel::new();
        write_null_slice(&mut p);
        p.rewind();
        assert_eq!(read_slice::<ChangedPackages>(&mut p).unwrap(), None);
    }

    /// With a small inline limit the rest comes through the retriever binder (a local binder here), exactly like the
    /// Java reader follows it: elements 1.. are fetched with `transact(FIRST_CALL_TRANSACTION, int i)`.
    #[test]
    fn a_long_slice_is_completed_through_the_retriever() {
        let items: Vec<PackageInfo> = (0..7)
            .map(|i| PackageInfo {
                package_name: Some(format!("org.example.p{i}")),
                version_code: i,
                signatures: Some(vec![Signature(vec![i as u8; 5])]),
                ..Default::default()
            })
            .collect();
        let mut p = Parcel::new();
        write_slice_limit(&mut p, classes::PACKAGE_INFO, &items, 2);
        assert!(has_retriever(&p), "elements 2.. must be served by a retriever binder");
        p.rewind();
        let back = read_slice::<PackageInfo>(&mut p).unwrap().unwrap();
        assert_eq!(back, items);
    }

    /// Java's own rule: inline while the destination parcel is below 64 KiB, the rest through the retriever.
    #[test]
    fn a_large_slice_switches_to_the_retriever_at_64_kib() {
        let items: Vec<PackageInfo> = (0..200)
            .map(|i| PackageInfo { package_name: Some(format!("org.example.p{i}")), requested_permissions: Some((0..40).map(|k| format!("android.permission.SOME_LONG_PERMISSION_NAME_{k}")).collect()), ..Default::default() })
            .collect();
        let mut p = Parcel::new();
        write_slice(&mut p, classes::PACKAGE_INFO, &items);
        assert!(has_retriever(&p));
        assert!(p.data_size() < 64 * 1024 + 8 * 1024, "{}", p.data_size());
        p.rewind();
        assert_eq!(read_slice::<PackageInfo>(&mut p).unwrap().unwrap().len(), 200);
    }
}
