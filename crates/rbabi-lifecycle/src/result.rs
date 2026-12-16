//! `android.app.ResultInfo`, `com.android.internal.content.ReferrerIntent`,
//! `ActivityOptions.SceneTransitionInfo` and `android.app.PictureInPictureUiState`: the small
//! parcelables the activity lifecycle items carry.
//!
//! Sources (Android 16 QPR2, `frameworks/base/core/java/`): `android/app/ResultInfo.java:67-85`
//! (`writeToParcel`, `ResultInfo(Parcel)`), `com/android/internal/content/ReferrerIntent.java`,
//! `android/app/ActivityOptions.java:2971-3020` (`SceneTransitionInfo`),
//! `android/app/PictureInPictureUiState.java:60-100`.

use rbabi_intent::{Intent, ResultReceiver};
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

/// `android.app.ResultInfo` (a pending `onActivityResult`).
///
/// `writeToParcel`: `writeString(who)`, `writeInt(requestCode)`, `writeInt(resultCode)`,
/// `int32 1 + Intent.writeToParcel` or `int32 0`, `writeStrongBinder(callerToken)`.
/// Note: not `writeTypedObject` for the intent (the same bytes, written by hand).
#[derive(Debug, Clone, PartialEq)]
pub struct ResultInfo {
    pub result_who: Option<String>,
    pub request_code: i32,
    pub result_code: i32,
    pub data: Option<Intent>,
    /// `mCallerToken` (Android 16: the token of the activity that produced the result).
    pub caller_token: Option<BinderRef>,
}

impl Parcelable for ResultInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.result_who.as_deref());
        p.write_i32(self.request_code);
        p.write_i32(self.result_code);
        typed(p, self.data.as_ref());
        write_binder(p, self.caller_token.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ResultInfo {
            result_who: p.read_string16()?,
            request_code: p.read_i32()?,
            result_code: p.read_i32()?,
            data: read_typed::<Intent>(p)?,
            caller_token: read_binder(p)?,
        })
    }
}

/// `com.android.internal.content.ReferrerIntent`: `Intent.writeToParcel`, `writeString(referrer)`,
/// `writeStrongBinder(callerToken)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferrerIntent {
    pub intent: Intent,
    pub referrer: Option<String>,
    pub caller_token: Option<BinderRef>,
}

impl ReferrerIntent {
    pub fn new(intent: Intent, referrer: Option<&str>) -> Self {
        ReferrerIntent { intent, referrer: referrer.map(str::to_string), caller_token: None }
    }
}

impl Parcelable for ReferrerIntent {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.intent.write_to_parcel(p);
        p.write_string16(self.referrer.as_deref());
        write_binder(p, self.caller_token.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ReferrerIntent {
            intent: Intent::read_from_parcel(p)?,
            referrer: p.read_string16()?,
            caller_token: read_binder(p)?,
        })
    }
}

/// `ActivityOptions.SceneTransitionInfo` (shared-element transitions): `writeBoolean(isReturning)`,
/// `writeInt(resultCode)`, `writeTypedObject(resultData)`, `writeStringList(sharedElementNames)`,
/// `writeTypedObject(resultReceiver)`, `writeInt(exitCoordinatorIndex)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SceneTransitionInfo {
    pub is_returning: bool,
    pub result_code: i32,
    pub result_data: Option<Intent>,
    pub shared_element_names: Option<Vec<String>>,
    pub result_receiver: Option<ResultReceiver>,
    pub exit_coordinator_index: i32,
}

impl Parcelable for SceneTransitionInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.is_returning);
        p.write_i32(self.result_code);
        typed(p, self.result_data.as_ref());
        write_string_list(p, self.shared_element_names.as_deref());
        match &self.result_receiver {
            Some(r) => {
                p.write_i32(1);
                r.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.exit_coordinator_index);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(SceneTransitionInfo {
            is_returning: p.read_bool()?,
            result_code: p.read_i32()?,
            result_data: read_typed::<Intent>(p)?,
            shared_element_names: read_string_list(p)?,
            result_receiver: read_typed::<ResultReceiver>(p)?,
            exit_coordinator_index: p.read_i32()?,
        })
    }
}

/// `android.app.PictureInPictureUiState`: two booleans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PictureInPictureUiState {
    pub is_stashed: bool,
    pub is_transitioning_to_pip: bool,
}

impl Parcelable for PictureInPictureUiState {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.is_stashed);
        p.write_bool(self.is_transitioning_to_pip);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PictureInPictureUiState { is_stashed: p.read_bool()?, is_transitioning_to_pip: p.read_bool()? })
    }
}
