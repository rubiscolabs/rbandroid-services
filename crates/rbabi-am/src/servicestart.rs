//! `android.app.ServiceStartArgs` (`core/java/android/app/ServiceStartArgs.java`) and how
//! `IApplicationThread.scheduleServiceArgs(IBinder token, in ParceledListSlice args)` carries a list.
//!
//! `writeToParcel` (:52-64): int32 `taskRemoved`, int32 `startId`, int32 `flags`, then
//! `args != null ? int32 1 + Intent.writeToParcel : int32 0`. Reader (:77-88) mirrors it.
//!
//! The list is a raw `ParceledListSlice` (`BaseParceledListSlice.java:172`): int32 N; if N > 0 the class
//! name of the first element (String16, `android.app.ServiceStartArgs`) and `(int32 1, element)*`. Java
//! cuts the inline part at 64 KiB and hands the rest over through a retriever binder; one start request
//! per element and Intents are small, so [`write_service_args_slice`] writes everything inline (the
//! Java reader accepts that).

use rbbinder::{PResult, Parcel, Parcelable};
use rbabi_intent::{Intent, NamedParcelable, ParceledListSlice};

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceStartArgs {
    pub task_removed: bool,
    pub start_id: i32,
    pub flags: i32,
    pub args: Option<Intent>,
}

impl Parcelable for ServiceStartArgs {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.task_removed);
        p.write_i32(self.start_id);
        p.write_i32(self.flags);
        match &self.args {
            Some(i) => {
                p.write_i32(1);
                i.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let task_removed = p.read_i32()? != 0;
        let start_id = p.read_i32()?;
        let flags = p.read_i32()?;
        let args = if p.read_i32()? != 0 { Some(Intent::read_from_parcel(p)?) } else { None };
        Ok(ServiceStartArgs { task_removed, start_id, flags, args })
    }
}

impl NamedParcelable for ServiceStartArgs {
    const CLASS_NAME: &'static str = "android.app.ServiceStartArgs";
}

/// Writes an `in ParceledListSlice` argument holding `items` (typed-object marker `1`, then the slice).
pub fn write_service_args_slice(p: &mut Parcel, items: &[ServiceStartArgs]) {
    p.write_i32(1);
    ParceledListSlice::from_items(items.to_vec()).write_inline(p);
}

/// Reads what [`write_service_args_slice`] wrote (following a retriever binder if a Java writer chunked it).
pub fn read_service_args_slice(p: &mut Parcel) -> PResult<Vec<ServiceStartArgs>> {
    if p.read_i32()? == 0 {
        return Ok(Vec::new());
    }
    Ok(ParceledListSlice::<ServiceStartArgs>::read_from_parcel(p)?.items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn golden_without_intent() {
        // ServiceStartArgs.writeToParcel (:52-64): taskRemoved, startId, flags, then 0 for a null intent
        let a = ServiceStartArgs { task_removed: true, start_id: 5, flags: 0x3, args: None };
        let mut p = Parcel::new();
        a.write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![1, 5, 3, 0]);
        p.rewind();
        assert_eq!(ServiceStartArgs::read_from_parcel(&mut p).unwrap(), a);
    }

    #[test]
    fn golden_slice_header() {
        let items = vec![
            ServiceStartArgs { task_removed: false, start_id: 1, flags: 0, args: None },
            ServiceStartArgs { task_removed: false, start_id: 2, flags: 1, args: None },
        ];
        let mut p = Parcel::new();
        write_service_args_slice(&mut p, &items);
        let w = words(&p);
        // typed-object marker, N, class name String16 (28 chars: 1 + ceil(58/4) = 16 words), then (1, element)*
        assert_eq!(&w[..2], &[1, 2]);
        assert_eq!(w[2], 28);
        assert_eq!(w[2 + 16], 1);
        assert_eq!(&w[2 + 16 + 1..2 + 16 + 1 + 4], &[0, 1, 0, 0]);
        p.rewind();
        assert_eq!(read_service_args_slice(&mut p).unwrap(), items);
    }
}
