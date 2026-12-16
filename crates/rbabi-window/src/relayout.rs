//! The out-parameters of `IWindowSession.addToDisplay*` / `relayout` and the payload of
//! `IWindow.resized`: `ClientWindowFrames`, `MergedConfiguration`, `ActivityWindowInfo`,
//! `WindowRelayoutResult`, plus `WindowContextInfo` (reply of `IWindowManager.attachWindowContext*`).
//!
//! Android 16 QPR2 has no `Surface` / `outFrames` / `outMergedConfiguration` out-parameters any
//! more: `addToDisplay*` takes `out InputChannel` + `out WindowRelayoutResult`; `relayout` takes
//! `out @nullable WindowRelayoutResult` + `out SurfaceControl`.
//!
//! `android.content.res.Configuration` belongs to another crate (rbabi-app). The generic parameter
//! `C` stands for it; use [`ConfigBlob`] until the integrator plugs the real type in
//! (`MergedConfiguration<rbabi_app::Configuration>`), or any `Parcelable + Default`.

use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::INVALID_OPERATION;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::geometry::Rect;
use crate::insets::{InsetsSourceControlArray, InsetsState, INIT_SEQ};

/// Placeholder for `android.content.res.Configuration`.
///
/// What it must be: a type implementing `Parcelable` whose `write_to_parcel` is *exactly*
/// `Configuration.writeToParcel` (frameworks/base/core/java/android/content/res/Configuration.java)
/// and whose `read_from_parcel` consumes exactly what that wrote. Here the bytes are an opaque,
/// already-serialised blob: writing copies them verbatim (padded to 4), reading is refused
/// because the length of a Configuration cannot be known without parsing it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigBlob(pub Vec<u8>);

impl Parcelable for ConfigBlob {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bytes_padded(&self.0);
    }
    fn read_from_parcel(_: &mut Parcel) -> PResult<Self> {
        Err(INVALID_OPERATION)
    }
}

/// `android.window.ClientWindowFrames` (frameworks/base/core/java/android/window/ClientWindowFrames.java:97):
/// `frame, displayFrame, parentFrame` (4 ints each, no markers), `attachedFrame` (typed object),
/// `isParentFrameClippedByDisplayCutout` (boolean), `compatScale` (float), `seq` (int).
#[derive(Debug, Clone, PartialEq)]
pub struct ClientWindowFrames {
    pub frame: Rect,
    pub display_frame: Rect,
    pub parent_frame: Rect,
    pub attached_frame: Option<Rect>,
    pub is_parent_frame_clipped_by_display_cutout: bool,
    pub compat_scale: f32,
    pub seq: i32,
}

impl Default for ClientWindowFrames {
    /// `new ClientWindowFrames()`: empty rects, `compatScale = 1f`, `seq = getInitSeq()`.
    /// Note `ViewRootImpl.setView` reads `compatScale` of the add result back and divides by it:
    /// a server must always send a non-zero scale.
    fn default() -> Self {
        ClientWindowFrames {
            frame: Rect::default(),
            display_frame: Rect::default(),
            parent_frame: Rect::default(),
            attached_frame: None,
            is_parent_frame_clipped_by_display_cutout: false,
            compat_scale: 1.0,
            seq: INIT_SEQ,
        }
    }
}

impl Parcelable for ClientWindowFrames {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.frame.write_to_parcel(p);
        self.display_frame.write_to_parcel(p);
        self.parent_frame.write_to_parcel(p);
        write_typed_object(p, self.attached_frame.as_ref());
        p.write_bool(self.is_parent_frame_clipped_by_display_cutout);
        p.write_f32(self.compat_scale);
        p.write_i32(self.seq);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ClientWindowFrames {
            frame: Rect::read_from_parcel(p)?,
            display_frame: Rect::read_from_parcel(p)?,
            parent_frame: Rect::read_from_parcel(p)?,
            attached_frame: read_typed_object::<Rect>(p)?,
            is_parent_frame_clipped_by_display_cutout: p.read_bool()?,
            compat_scale: p.read_f32()?,
            seq: p.read_i32()?,
        })
    }
}

/// `android.util.MergedConfiguration` (frameworks/base/core/java/android/util/MergedConfiguration.java:61):
/// `mGlobalConfig`, `mOverrideConfig`, `mMergedConfig`, each `Configuration.writeToParcel`
/// (no null markers).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MergedConfiguration<C = ConfigBlob> {
    pub global: C,
    pub override_: C,
    pub merged: C,
}

impl<C: Parcelable> Parcelable for MergedConfiguration<C> {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.global.write_to_parcel(p);
        self.override_.write_to_parcel(p);
        self.merged.write_to_parcel(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(MergedConfiguration {
            global: C::read_from_parcel(p)?,
            override_: C::read_from_parcel(p)?,
            merged: C::read_from_parcel(p)?,
        })
    }
}

/// `android.window.ActivityWindowInfo` (ActivityWindowInfo.java:94): `isEmbedded` (boolean),
/// `taskBounds`, `taskFragmentBounds` (Rect, no markers).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActivityWindowInfo {
    pub is_embedded: bool,
    pub task_bounds: Rect,
    pub task_fragment_bounds: Rect,
}

impl Parcelable for ActivityWindowInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bool(self.is_embedded);
        self.task_bounds.write_to_parcel(p);
        self.task_fragment_bounds.write_to_parcel(p);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ActivityWindowInfo {
            is_embedded: p.read_bool()?,
            task_bounds: Rect::read_from_parcel(p)?,
            task_fragment_bounds: Rect::read_from_parcel(p)?,
        })
    }
}

/// `android.view.WindowRelayoutResult` (frameworks/base/core/java/android/view/WindowRelayoutResult.java):
/// `frames`, `mergedConfiguration`, `insetsState` (each `writeToParcel`, no markers),
/// `activeControls` (typed object), `syncSeqId` (int), `activityWindowInfo` (typed object).
///
/// Semantics (WindowManagerService.java:addWindow / relayoutWindow):
/// * `addToDisplay*` fills `insetsState`, `activeControls` (possibly empty), `frames.attachedFrame`,
///   `frames.compatScale`, `syncSeqId` only; `frames.frame` and the configuration stay empty.
/// * `relayout` fills everything. `syncSeqId = -1` means "no sync requested".
#[derive(Debug, Clone)]
pub struct WindowRelayoutResult<C = ConfigBlob> {
    pub frames: ClientWindowFrames,
    pub merged_configuration: MergedConfiguration<C>,
    pub insets_state: InsetsState,
    pub active_controls: Option<InsetsSourceControlArray>,
    pub sync_seq_id: i32,
    pub activity_window_info: Option<ActivityWindowInfo>,
}

impl<C: Default> Default for WindowRelayoutResult<C> {
    /// `new WindowRelayoutResult()`: default frames/configuration/insets state, an empty
    /// `InsetsSourceControl.Array`, `syncSeqId = 0`, no activity window info.
    fn default() -> Self {
        WindowRelayoutResult {
            frames: ClientWindowFrames::default(),
            merged_configuration: MergedConfiguration::default(),
            insets_state: InsetsState::default(),
            active_controls: Some(InsetsSourceControlArray::default()),
            sync_seq_id: 0,
            activity_window_info: None,
        }
    }
}

impl<C: Parcelable> Parcelable for WindowRelayoutResult<C> {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.frames.write_to_parcel(p);
        self.merged_configuration.write_to_parcel(p);
        self.insets_state.write_to_parcel(p);
        write_typed_object(p, self.active_controls.as_ref());
        p.write_i32(self.sync_seq_id);
        write_typed_object(p, self.activity_window_info.as_ref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WindowRelayoutResult {
            frames: ClientWindowFrames::read_from_parcel(p)?,
            merged_configuration: MergedConfiguration::<C>::read_from_parcel(p)?,
            insets_state: InsetsState::read_from_parcel(p)?,
            active_controls: read_typed_object::<InsetsSourceControlArray>(p)?,
            sync_seq_id: p.read_i32()?,
            activity_window_info: read_typed_object::<ActivityWindowInfo>(p)?,
        })
    }
}

/// `android.window.WindowContextInfo` (frameworks/base/core/java/android/window/WindowContextInfo.java):
/// `writeTypedObject(configuration)`, `writeInt(displayId)`. The reply of
/// `IWindowManager.attachWindowContextToDisplayArea/ToWindowToken/ToDisplayContent` is this
/// as a nullable AIDL return (int 1 + data, or 0).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowContextInfo<C = ConfigBlob> {
    pub configuration: C,
    pub display_id: i32,
}

impl<C: Parcelable> Parcelable for WindowContextInfo<C> {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_typed_object(p, Some(&self.configuration));
        p.write_i32(self.display_id);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WindowContextInfo {
            configuration: read_typed_object::<C>(p)?.ok_or(rbbinder::status::UNEXPECTED_NULL)?,
            display_id: p.read_i32()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::words;

    /// A stand-in Configuration of two ints (the real one lives in rbabi-app).
    #[derive(Debug, Clone, PartialEq, Default)]
    struct TestConfig(i32, i32);
    impl Parcelable for TestConfig {
        fn write_to_parcel(&self, p: &mut Parcel) {
            p.write_i32(self.0);
            p.write_i32(self.1);
        }
        fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
            Ok(TestConfig(p.read_i32()?, p.read_i32()?))
        }
    }

    #[test]
    fn client_window_frames_golden() {
        let f = ClientWindowFrames {
            frame: Rect::new(0, 63, 1080, 2340),
            display_frame: Rect::new(0, 0, 1080, 2340),
            parent_frame: Rect::new(0, 0, 1080, 2340),
            attached_frame: Some(Rect::new(1, 2, 3, 4)),
            is_parent_frame_clipped_by_display_cutout: true,
            compat_scale: 1.0,
            seq: 3,
        };
        let mut p = Parcel::new();
        f.write_to_parcel(&mut p);
        // ClientWindowFrames.java:97
        assert_eq!(
            words(&p),
            vec![0, 63, 1080, 2340, 0, 0, 1080, 2340, 0, 0, 1080, 2340, 1, 1, 2, 3, 4, 1, 1.0f32.to_bits() as i32, 3]
        );
        p.rewind();
        assert_eq!(ClientWindowFrames::read_from_parcel(&mut p).unwrap(), f);
        // defaults: null attached frame, scale 1, seq MIN
        let mut p = Parcel::new();
        ClientWindowFrames::default().write_to_parcel(&mut p);
        assert_eq!(
            words(&p),
            vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1.0f32.to_bits() as i32, i32::MIN]
        );
    }

    #[test]
    fn relayout_result_roundtrip_and_order() {
        let mut r = WindowRelayoutResult::<TestConfig>::default();
        r.merged_configuration = MergedConfiguration { global: TestConfig(1, 2), override_: TestConfig(3, 4), merged: TestConfig(5, 6) };
        r.sync_seq_id = -1;
        r.activity_window_info = Some(ActivityWindowInfo { is_embedded: true, task_bounds: Rect::new(1, 1, 2, 2), task_fragment_bounds: Rect::new(3, 3, 4, 4) });
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        let w = words(&p);
        // frames (16 words) come first, then the three configurations
        assert_eq!(&w[16..22], &[1, 2, 3, 4, 5, 6]);
        // ... and it ends with syncSeqId and the typed ActivityWindowInfo
        assert_eq!(&w[w.len() - 11..], &[-1, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4]);
        p.rewind();
        let b = WindowRelayoutResult::<TestConfig>::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert_eq!(b.sync_seq_id, -1);
        assert_eq!(b.merged_configuration.merged, TestConfig(5, 6));
        assert_eq!(b.insets_state, InsetsState::default());
        assert!(b.active_controls.is_some());
        assert!(b.activity_window_info.unwrap().is_embedded);
    }

    #[test]
    fn default_result_carries_empty_controls_array() {
        let r = WindowRelayoutResult::<TestConfig>::default();
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        let w = words(&p);
        // ... activeControls typed object: marker 1, null array (-1), seq MIN; syncSeqId 0; null AWI
        assert_eq!(&w[w.len() - 5..], &[1, -1, i32::MIN, 0, 0]);
    }

    #[test]
    fn config_blob_writes_verbatim_and_refuses_reads() {
        let mut p = Parcel::new();
        ConfigBlob(vec![1, 2, 3, 4, 5]).write_to_parcel(&mut p);
        assert_eq!(p.data(), &[1, 2, 3, 4, 5, 0, 0, 0]);
        p.rewind();
        assert_eq!(ConfigBlob::read_from_parcel(&mut p), Err(INVALID_OPERATION));
    }

    #[test]
    fn window_context_info() {
        let i = WindowContextInfo { configuration: TestConfig(9, 8), display_id: 2 };
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![1, 9, 8, 2]);
        p.rewind();
        assert_eq!(WindowContextInfo::<TestConfig>::read_from_parcel(&mut p).unwrap(), i);
    }
}
