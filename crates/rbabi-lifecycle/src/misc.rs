//! The remaining argument types of `IActivityClientController` / `IActivityTaskManager` methods
//! the generated stubs cannot decode, and a decoder for each such call.

use rbabi_intent::{ComponentName, PersistableBundle, Uri};
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

/// `android.app.HandoffActivityData` (`HandoffActivityData.java:61-70`, `:13-20`): `ComponentName`
/// (non-null, no marker), `writePersistableBundle(extras)`, `int32 1 + Uri` or `int32 0`.
///
/// It is `@FlaggedApi(android.companion.Flags.FLAG_ENABLE_TASK_CONTINUITY)`: that flag is **false** in
/// the Android 16 QPR2 image (`aconfig.py get android/rootfs android.companion.enable_task_continuity`:
/// value false, code constant false), so apps send null; the layout above is implemented anyway.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffActivityData {
    pub component_name: ComponentName,
    pub extras: Option<PersistableBundle>,
    pub fallback_uri: Option<Uri>,
}

impl Parcelable for HandoffActivityData {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.component_name.write_to_parcel(p);
        PersistableBundle::write_nullable(p, self.extras.as_ref());
        match &self.fallback_uri {
            Some(u) => {
                p.write_i32(1);
                u.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(HandoffActivityData {
            component_name: ComponentName::read_from_parcel(p)?,
            extras: PersistableBundle::read_nullable(p).map_err(abi)?,
            fallback_uri: if p.read_i32()? != 0 { Some(Uri::read_from_parcel(p)?) } else { None },
        })
    }
}

/// `android.window.SizeConfigurationBuckets` (`SizeConfigurationBuckets.java:337-352`, a `@DataClass`):
/// a flag byte written as an int32 (`0x1` horizontal, `0x2` vertical, `0x4` smallest, `0x8`
/// screenLayoutSize present, `0x10` screenLayoutLongSet), then each present int array.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SizeConfigurationBuckets {
    pub horizontal: Option<Vec<i32>>,
    pub vertical: Option<Vec<i32>>,
    pub smallest: Option<Vec<i32>>,
    pub screen_layout_size: Option<Vec<i32>>,
    pub screen_layout_long_set: bool,
}

impl Parcelable for SizeConfigurationBuckets {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut flg = 0;
        if self.screen_layout_long_set {
            flg |= 0x10;
        }
        if self.horizontal.is_some() {
            flg |= 0x1;
        }
        if self.vertical.is_some() {
            flg |= 0x2;
        }
        if self.smallest.is_some() {
            flg |= 0x4;
        }
        if self.screen_layout_size.is_some() {
            flg |= 0x8;
        }
        p.write_i32(flg);
        for a in [&self.horizontal, &self.vertical, &self.smallest, &self.screen_layout_size].into_iter().flatten() {
            p.write_i32_array(Some(a));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let flg = p.read_i32()? & 0xff;
        let mut arr = |bit: i32| -> PResult<Option<Vec<i32>>> {
            if flg & bit == 0 { Ok(None) } else { p.read_i32_array() }
        };
        let horizontal = arr(0x1)?;
        let vertical = arr(0x2)?;
        let smallest = arr(0x4)?;
        let screen_layout_size = arr(0x8)?;
        Ok(SizeConfigurationBuckets {
            horizontal,
            vertical,
            smallest,
            screen_layout_size,
            screen_layout_long_set: flg & 0x10 != 0,
        })
    }
}

/// The arguments of `IActivityClientController.activityStopped(token, state, persistentState,
/// handoffActivityData, description)` (oneway, code 6; the generated stub marks it unsupported
/// because of `HandoffActivityData`). `in Bundle` / `in PersistableBundle` / `in HandoffActivityData`
/// are typed objects (marker + data), `in CharSequence` is a marker + `TextUtils.writeToParcel`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityStoppedArgs {
    pub token: BinderRef,
    pub state: Option<rbabi_intent::Bundle>,
    pub persistent_state: Option<PersistableBundle>,
    pub handoff_activity_data: Option<HandoffActivityData>,
    pub description: Option<String>,
}

impl ActivityStoppedArgs {
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(ActivityStoppedArgs {
            token: read_binder_nn(p)?,
            state: read_typed(p)?,
            persistent_state: read_typed(p)?,
            handoff_activity_data: read_typed(p)?,
            description: read_flagged_char_sequence(p)?,
        })
    }

    /// The request body after the interface token (what the app's `ActivityClient` writes).
    pub fn write(&self, p: &mut Parcel) {
        write_binder(p, Some(&self.token));
        typed(p, self.state.as_ref());
        typed(p, self.persistent_state.as_ref());
        typed(p, self.handoff_activity_data.as_ref());
        write_flagged_char_sequence(p, self.description.as_deref());
    }
}
