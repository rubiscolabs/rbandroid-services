//! `TransactionState` on the wire (`libs/gui/TransactionState.cpp:writeToParcel`, line 51) and the
//! `android.ui.ISurfaceComposer::setTransactionState` request around it
//! (`libs/gui/ISurfaceComposer.cpp:57-96`).
//!
//! Note this is the Android 16 QPR2 layout, which differs from older releases: the transaction is
//! one `TransactionState` parcelable (id, flags, desired present time ... barriers) followed by
//! the apply token, and `merged transaction ids`, `early wakeup infos` and `transaction barriers`
//! exist.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::layer_state::*;
use crate::wire::*;

/// The descriptor of the manually written interface (`IMPLEMENT_META_INTERFACE(SurfaceComposer,
/// "android.ui.ISurfaceComposer")`, ISurfaceComposer.cpp:78).
pub const DESCRIPTOR_UI_SURFACE_COMPOSER: &str = "android.ui.ISurfaceComposer";
/// `BnSurfaceComposer::SET_TRANSACTION_STATE` = FIRST_CALL_TRANSACTION + 7 (ISurfaceComposer.h:
/// BOOT_FINISHED=1, CREATE_CONNECTION, GET_STATIC_DISPLAY_INFO, CREATE_DISPLAY_EVENT_CONNECTION,
/// CREATE_VIRTUAL_DISPLAY, DESTROY_VIRTUAL_DISPLAY, GET_PHYSICAL_DISPLAY_TOKEN, SET_TRANSACTION_STATE).
pub const SET_TRANSACTION_STATE: u32 = 8;
/// `GET_SCHEDULING_POLICY` of the same enum (the last one; see `docs/core/rbsf.md`).
pub const GET_SCHEDULING_POLICY_LEGACY: u32 = 72;
/// `ISurfaceComposer::eOneWay` (ISurfaceComposer.h:97).
pub const E_ONE_WAY: u32 = 0x20;
pub const E_ANIMATION: u32 = 0x02;
pub const E_EARLY_WAKEUP_START: u32 = 0x08;
pub const E_EARLY_WAKEUP_END: u32 = 0x10;

/// `gui::FrameTimelineInfo` (AIDL structured, FrameTimelineInfo.aidl).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTimelineInfo {
    pub vsync_id: i64,
    pub input_event_id: i32,
    pub start_time_nanos: i64,
    pub use_for_refresh_rate_selection: bool,
    pub skipped_frame_vsync_id: i64,
    pub skipped_frame_start_time_nanos: i64,
}

pub const INVALID_VSYNC_ID: i64 = -1;

impl Default for FrameTimelineInfo {
    fn default() -> Self {
        FrameTimelineInfo {
            vsync_id: INVALID_VSYNC_ID,
            input_event_id: 0,
            start_time_nanos: 0,
            use_for_refresh_rate_selection: false,
            skipped_frame_vsync_id: INVALID_VSYNC_ID,
            skipped_frame_start_time_nanos: 0,
        }
    }
}

impl FrameTimelineInfo {
    /// `writeToParcel` (no marker).
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_structured(|p| {
            p.write_i64(self.vsync_id);
            p.write_i32(self.input_event_id);
            p.write_i64(self.start_time_nanos);
            p.write_bool(self.use_for_refresh_rate_selection);
            p.write_i64(self.skipped_frame_vsync_id);
            p.write_i64(self.skipped_frame_start_time_nanos);
        });
    }
    pub fn read_from_parcel(p: &mut Parcel) -> PResult<FrameTimelineInfo> {
        p.read_structured(|p| {
            Ok(FrameTimelineInfo {
                vsync_id: p.read_i64()?,
                input_event_id: p.read_i32()?,
                start_time_nanos: p.read_i64()?,
                use_for_refresh_rate_selection: p.read_bool()?,
                skipped_frame_vsync_id: p.read_i64()?,
                skipped_frame_start_time_nanos: p.read_i64()?,
            })
        })
    }
}

/// One `ListenerCallbacks` of the transaction (flattened per listener).
pub type TxListenerCallbacks = ListenerCallbacks;

/// A decoded `TransactionState`.
#[derive(Clone, Debug, Default)]
pub struct TransactionState {
    pub id: u64,
    pub flags: u32,
    pub desired_present_time: i64,
    pub is_auto_timestamp: bool,
    pub frame_timeline_info: FrameTimelineInfo,
    /// `mUncacheBuffers`: (process cache token, buffer cache id)
    pub uncache_buffers: Vec<ClientCacheId>,
    pub merged_transaction_ids: Vec<u64>,
    pub has_listener_callbacks: bool,
    pub listener_callbacks: Vec<TxListenerCallbacks>,
    pub input_window_commands: InputWindowCommands,
    pub early_wakeup_infos: Vec<EarlyWakeupInfo>,
    pub composer_states: Vec<LayerState>,
    pub display_states: Vec<TxDisplayState>,
    pub barriers: Vec<TransactionBarrier>,
}

impl TransactionState {
    /// `TransactionState::writeToParcel`.
    pub fn write_to_parcel(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        p.write_u64(self.id);
        p.write_u32(self.flags);
        p.write_i64(self.desired_present_time);
        p.write_bool(self.is_auto_timestamp);
        p.write_marker(true);
        self.frame_timeline_info.write_to_parcel(p);
        p.write_u32(self.uncache_buffers.len() as u32);
        for u in &self.uncache_buffers {
            p.write_strong_binder(u.token.as_ref());
            p.write_u64(u.id);
        }
        // writeUint64Vector
        p.write_i32(self.merged_transaction_ids.len() as i32);
        for m in &self.merged_transaction_ids {
            p.write_u64(*m);
        }
        // TransactionListenerCallbacks::writeToParcel
        p.write_bool(self.has_listener_callbacks);
        p.write_u32(self.listener_callbacks.len() as u32);
        for l in &self.listener_callbacks {
            p.write_strong_binder(l.listener.as_ref());
            CallbackId::write_vec(p, &l.callback_ids);
        }
        self.input_window_commands.write(p);
        p.write_u32(self.early_wakeup_infos.len() as u32);
        for e in &self.early_wakeup_infos {
            p.write_structured(|p| {
                p.write_strong_binder(e.token.as_ref());
                p.write_str16(&e.trace);
                p.write_bool(e.is_start_request);
            });
        }
        p.write_u32(self.composer_states.len() as u32);
        for s in &self.composer_states {
            s.write(p, cfg)?;
        }
        p.write_u32(self.display_states.len() as u32);
        for d in &self.display_states {
            d.write(p);
        }
        p.write_i32(self.barriers.len() as i32);
        for b in &self.barriers {
            p.write_marker(true);
            p.write_structured(|p| {
                p.write_str16(&b.token);
                p.write_i8(b.kind);
            });
        }
        Ok(())
    }

    /// `TransactionState::readFromParcel`.
    pub fn read_from_parcel(p: &mut Parcel, cfg: &WireConfig) -> PResult<TransactionState> {
        let mut t = TransactionState {
            id: p.read_u64()?,
            flags: p.read_u32()?,
            desired_present_time: p.read_i64()?,
            is_auto_timestamp: p.read_bool()?,
            ..Default::default()
        };
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        t.frame_timeline_info = FrameTimelineInfo::read_from_parcel(p)?;
        let n = p.read_count(32)?;
        for _ in 0..n {
            let token = p.read_strong_binder()?;
            t.uncache_buffers.push(ClientCacheId { token, id: p.read_u64()? });
        }
        let n = p.read_count(8)?;
        for _ in 0..n {
            t.merged_transaction_ids.push(p.read_u64()?);
        }
        t.has_listener_callbacks = p.read_bool()?;
        let n = p.read_count(28)?;
        for _ in 0..n {
            let listener = p.read_strong_binder()?;
            let callback_ids = CallbackId::read_vec(p)?;
            t.listener_callbacks.push(ListenerCallbacks { listener, callback_ids });
        }
        t.input_window_commands = InputWindowCommands::read(p)?;
        let n = p.read_count(8)?;
        for _ in 0..n {
            t.early_wakeup_infos.push(p.read_structured(|p| {
                Ok(EarlyWakeupInfo {
                    token: p.read_strong_binder()?,
                    trace: p.read_str16()?,
                    is_start_request: p.read_bool()?,
                })
            })?);
        }
        let n = p.read_count(100)?;
        for _ in 0..n {
            t.composer_states.push(LayerState::read(p, cfg)?);
        }
        let n = p.read_count(70)?;
        for _ in 0..n {
            t.display_states.push(TxDisplayState::read(p)?);
        }
        let n = p.read_count(4)?;
        for _ in 0..n {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            t.barriers.push(p.read_structured(|p| {
                Ok(TransactionBarrier { token: p.read_str16()?, kind: p.read_i8()? })
            })?);
        }
        Ok(t)
    }
}

/// The whole `setTransactionState` request (what `BpSurfaceComposer::setTransactionState` sends).
pub fn write_set_transaction_state(
    p: &mut Parcel,
    state: &TransactionState,
    apply_token: Option<&SpIBinder>,
    cfg: &WireConfig,
) -> PResult<()> {
    p.write_interface_token(DESCRIPTOR_UI_SURFACE_COMPOSER);
    state.write_to_parcel(p, cfg)?;
    p.write_strong_binder(apply_token);
    Ok(())
}

pub fn read_set_transaction_state(
    p: &mut Parcel,
    cfg: &WireConfig,
) -> PResult<(TransactionState, Option<SpIBinder>)> {
    let state = TransactionState::read_from_parcel(p, cfg)?;
    let token = p.read_strong_binder()?;
    Ok((state, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_transaction_golden_bytes() {
        // TransactionState.cpp:51: id u64, flags u32, desiredPresentTime i64, auto bool,
        // [1][FrameTimelineInfo], uncache n, merged n, hasCallbacks, n callbacks, input commands
        // (n focus, n listeners), n early wakeup, n states, n displays, n barriers
        let t = TransactionState { id: 0x0000_0001_0000_0002, is_auto_timestamp: true, ..Default::default() };
        let mut p = Parcel::new();
        t.write_to_parcel(&mut p, &WireConfig::default()).unwrap();
        let d = p.data();
        assert_eq!(&d[0..8], &0x0000_0001_0000_0002u64.to_le_bytes());
        assert_eq!(&d[8..12], &0u32.to_le_bytes()); // flags
        assert_eq!(&d[12..20], &0i64.to_le_bytes());
        assert_eq!(&d[20..24], &1u32.to_le_bytes()); // auto timestamp
        assert_eq!(&d[24..28], &1i32.to_le_bytes()); // parcelable marker
        // FrameTimelineInfo: size = 4 + 8+4+8+4+8+8 = 44
        assert_eq!(&d[28..32], &44i32.to_le_bytes());
        assert_eq!(&d[32..40], &(-1i64).to_le_bytes()); // vsyncId INVALID
        // after the 44 byte parcelable (starting at 28): 72; then 10 zero count words
        assert_eq!(d.len(), 72 + 4 * 10);
        p.rewind();
        let r = TransactionState::read_from_parcel(&mut p, &WireConfig::default()).unwrap();
        assert_eq!(r.id, t.id);
        assert!(r.is_auto_timestamp);
        assert_eq!(r.frame_timeline_info, FrameTimelineInfo::default());
    }

    #[test]
    fn transaction_roundtrip_with_everything() {
        let mut ls = LayerState::default();
        ls.what = what::E_LAYER_CHANGED | what::E_BUFFER_CHANGED;
        ls.z = 3;
        ls.buffer_data = Some(BufferData {
            flags: buffer_flags::FRAME_NUMBER_CHANGED,
            frame_number: 5,
            ..Default::default()
        });
        let t = TransactionState {
            id: 77,
            flags: E_ANIMATION | E_ONE_WAY,
            desired_present_time: 123,
            is_auto_timestamp: false,
            frame_timeline_info: FrameTimelineInfo { vsync_id: 9, input_event_id: 4, ..Default::default() },
            uncache_buffers: vec![ClientCacheId { token: None, id: 3 }],
            merged_transaction_ids: vec![1, 2, 3],
            has_listener_callbacks: true,
            listener_callbacks: vec![ListenerCallbacks {
                listener: None,
                callback_ids: vec![CallbackId { id: 1, kind: 1 }],
            }],
            input_window_commands: InputWindowCommands::default(),
            early_wakeup_infos: vec![EarlyWakeupInfo { token: None, trace: "tr".into(), is_start_request: true }],
            composer_states: vec![ls],
            display_states: vec![TxDisplayState { what: 2, layer_stack: 1, ..Default::default() }],
            barriers: vec![TransactionBarrier { token: "b".into(), kind: BARRIER_KIND_WAIT }],
        };
        let cfg = WireConfig::default();
        let mut p = Parcel::new();
        write_set_transaction_state(&mut p, &t, None, &cfg).unwrap();
        p.rewind();
        assert!(p.enforce_interface(DESCRIPTOR_UI_SURFACE_COMPOSER));
        let (r, tok) = read_set_transaction_state(&mut p, &cfg).unwrap();
        assert!(tok.is_none());
        assert_eq!(p.data_avail(), 0);
        assert_eq!(r.id, 77);
        assert_eq!(r.flags, E_ANIMATION | E_ONE_WAY);
        assert_eq!(r.desired_present_time, 123);
        assert!(!r.is_auto_timestamp);
        assert_eq!(r.frame_timeline_info.vsync_id, 9);
        assert_eq!(r.frame_timeline_info.input_event_id, 4);
        assert_eq!(r.uncache_buffers[0].id, 3);
        assert_eq!(r.merged_transaction_ids, vec![1, 2, 3]);
        assert!(r.has_listener_callbacks);
        assert_eq!(r.listener_callbacks[0].callback_ids[0].kind, 1);
        assert_eq!(r.early_wakeup_infos[0].trace, "tr");
        assert!(r.early_wakeup_infos[0].is_start_request);
        assert_eq!(r.composer_states[0].z, 3);
        assert_eq!(r.composer_states[0].buffer_data.as_ref().unwrap().frame_number, 5);
        assert_eq!(r.display_states[0].layer_stack, 1);
        assert_eq!(r.barriers, t.barriers);
    }

    #[test]
    fn set_transaction_state_code_is_8() {
        assert_eq!(SET_TRANSACTION_STATE, 8);
    }

    #[test]
    fn hostile_counts_are_rejected_without_allocating() {
        let t = TransactionState::default();
        let mut p = Parcel::new();
        t.write_to_parcel(&mut p, &WireConfig::default()).unwrap();
        let mut bytes = p.data().to_vec();
        // the composer state count is the 4th-to-last count word; make it huge
        let n = bytes.len();
        bytes[n - 12..n - 8].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
        let mut q = Parcel::from_bytes(bytes);
        assert!(TransactionState::read_from_parcel(&mut q, &WireConfig::default()).is_err());
    }
}
