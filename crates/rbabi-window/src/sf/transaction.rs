//! `TransactionState` (the payload of `ISurfaceComposer::setTransactionState`) and the Java-facing
//! `SurfaceControl.Transaction` parcel (what an app hands us in `IWindowSession.finishDrawing`).
//!
//! Sources: frameworks/native/libs/gui/TransactionState.cpp (`writeToParcel` line 48),
//! libs/gui/SurfaceComposerClient.cpp (`Transaction::writeToParcel` line 912 / `readFromParcel` 868),
//! libs/gui/ISurfaceComposer.cpp:60 (`BpSurfaceComposer::setTransactionState`),
//! frameworks/base/core/java/android/view/SurfaceControl.java:5517 (`Transaction.writeToParcel`).

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, SpIBinder};

use super::layer_state::*;
use super::types::*;
use crate::codes::sf_legacy;
use crate::surface::NativeSurfaceControl;

/// `ISurfaceComposer::eAnimation / eEarlyWakeupStart / eEarlyWakeupEnd / eOneWay`
/// (ISurfaceComposer.h:93): `TransactionState::mFlags`.
pub mod transaction_flags {
    pub const ANIMATION: u32 = 0x02;
    pub const EARLY_WAKEUP_START: u32 = 0x08;
    pub const EARLY_WAKEUP_END: u32 = 0x10;
    /// The `setTransactionState` call is sent `FLAG_ONEWAY`.
    pub const ONE_WAY: u32 = 0x20;
}

/// `TransactionListenerCallbacks` (TransactionState.cpp:31): `bool hasListenerCallbacks`,
/// `uint32 n`, then per listener `strongBinder` + `writeParcelableVector<CallbackId>`.
#[derive(Debug, Clone, Default)]
pub struct TransactionListenerCallbacks {
    pub has_listener_callbacks: bool,
    pub flattened: Vec<ListenerCallbacks>,
}

/// `InputWindowCommands` (LayerState.cpp:1020): `writeParcelableVector(focusRequests)` then
/// `int32 n` listener binders (`IWindowInfosReportedListener`).
#[derive(Debug, Clone, Default)]
pub struct InputWindowCommands {
    pub focus_requests: Vec<FocusRequest>,
    pub window_infos_reported_listeners: Vec<SpIBinder>,
}

/// `android::TransactionState`.
#[derive(Debug, Default)]
pub struct TransactionState {
    pub id: u64,
    pub flags: u32,
    pub desired_present_time: i64,
    pub is_auto_timestamp: bool,
    pub frame_timeline_info: FrameTimelineInfo,
    /// `mUncacheBuffers`: (cache token, buffer id).
    pub uncache_buffers: Vec<(Option<SpIBinder>, u64)>,
    pub merged_transaction_ids: Vec<u64>,
    pub callbacks: TransactionListenerCallbacks,
    pub input_window_commands: InputWindowCommands,
    pub early_wakeup_infos: Vec<EarlyWakeupInfo>,
    pub composer_states: Vec<LayerState>,
    pub display_states: Vec<DisplayStateChange>,
    pub barriers: Vec<TransactionBarrier>,
}

impl TransactionState {
    /// `TransactionState()` defaults: `mIsAutoTimestamp = true`.
    pub fn new(id: u64) -> Self {
        TransactionState { id, is_auto_timestamp: true, ..Default::default() }
    }

    /// `TransactionState::writeToParcel`.
    pub fn write(&self, p: &mut Parcel, f: &LayerStateFlags) {
        p.write_u64(self.id);
        p.write_u32(self.flags);
        p.write_i64(self.desired_present_time);
        p.write_bool(self.is_auto_timestamp);
        p.write_i32(1); // writeParcelable(mFrameTimelineInfo)
        self.frame_timeline_info.write(p);
        p.write_u32(self.uncache_buffers.len() as u32);
        for (tok, id) in &self.uncache_buffers {
            p.write_strong_binder(tok.as_ref());
            p.write_u64(*id);
        }
        write_u64_vec(p, &self.merged_transaction_ids);
        // mCallbacks
        p.write_bool(self.callbacks.has_listener_callbacks);
        p.write_u32(self.callbacks.flattened.len() as u32);
        for l in &self.callbacks.flattened {
            p.write_strong_binder(l.listener.as_ref());
            write_callback_ids(p, &l.callback_ids);
        }
        // mInputWindowCommands
        p.write_i32(self.input_window_commands.focus_requests.len() as i32);
        for r in &self.input_window_commands.focus_requests {
            p.write_i32(1);
            r.write(p);
        }
        p.write_i32(self.input_window_commands.window_infos_reported_listeners.len() as i32);
        for l in &self.input_window_commands.window_infos_reported_listeners {
            p.write_strong_binder(Some(l));
        }
        p.write_u32(self.early_wakeup_infos.len() as u32);
        for e in &self.early_wakeup_infos {
            e.write(p);
        }
        p.write_u32(self.composer_states.len() as u32);
        for s in &self.composer_states {
            s.write(p, f);
        }
        p.write_u32(self.display_states.len() as u32);
        for d in &self.display_states {
            d.write(p);
        }
        p.write_i32(self.barriers.len() as i32);
        for b in &self.barriers {
            p.write_i32(1);
            b.write(p);
        }
    }

    /// `TransactionState::readFromParcel`.
    pub fn read(p: &mut Parcel, f: &LayerStateFlags) -> PResult<Self> {
        let mut t = TransactionState::default();
        t.id = p.read_u64()?;
        t.flags = p.read_u32()?;
        t.desired_present_time = p.read_i64()?;
        t.is_auto_timestamp = p.read_bool()?;
        if p.read_i32()? != 1 {
            return Err(BAD_VALUE);
        }
        t.frame_timeline_info = FrameTimelineInfo::read(p)?;
        let n = read_count(p, 12)?;
        for _ in 0..n {
            let tok = p.read_strong_binder()?;
            t.uncache_buffers.push((tok, p.read_u64()?));
        }
        t.merged_transaction_ids = read_u64_vec(p)?;
        t.callbacks.has_listener_callbacks = p.read_bool()?;
        let n = read_count(p, 8)?;
        for _ in 0..n {
            let listener = p.read_strong_binder()?;
            t.callbacks.flattened.push(ListenerCallbacks { listener, callback_ids: read_callback_ids(p)? });
        }
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            if p.read_i32()? != 1 {
                return Err(BAD_VALUE);
            }
            t.input_window_commands.focus_requests.push(FocusRequest::read(p)?);
        }
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            if let Some(b) = p.read_strong_binder()? {
                t.input_window_commands.window_infos_reported_listeners.push(b);
            }
        }
        let n = read_count(p, 4)?;
        for _ in 0..n {
            t.early_wakeup_infos.push(EarlyWakeupInfo::read(p)?);
        }
        let n = read_count(p, 100)?;
        for _ in 0..n {
            t.composer_states.push(LayerState::read(p, f)?);
        }
        let n = read_count(p, 40)?;
        for _ in 0..n {
            t.display_states.push(DisplayStateChange::read(p)?);
        }
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            if p.read_i32()? != 1 {
                return Err(BAD_VALUE);
            }
            t.barriers.push(TransactionBarrier::read(p)?);
        }
        Ok(t)
    }

    /// The request parcel of `ISurfaceComposer::setTransactionState` (ISurfaceComposer.cpp:60):
    /// interface token `android.ui.ISurfaceComposer`, the state, the apply token
    /// (`writeStrongBinder`, orders transactions that share it). Send it with transaction code
    /// [`sf_legacy::SET_TRANSACTION_STATE`] to the service named `SurfaceFlinger`
    /// (`FLAG_ONEWAY` iff `flags & ONE_WAY`). The reply is empty; the return value of
    /// `setTransactionState` is the transaction's status code.
    pub fn build_request(&self, apply_token: &SpIBinder, f: &LayerStateFlags) -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(sf_legacy::DESCRIPTOR);
        self.write(&mut p, f);
        p.write_strong_binder(Some(apply_token));
        p
    }
}

/// `SurfaceControl.Transaction` as it crosses `IWindowSession.finishDrawing`
/// (`Transaction.writeToParcel`): `int32 1` (non-null native transaction) or a lone `0`, then
/// `SurfaceComposerClient::Transaction::writeToParcel`: the [`TransactionState`], `bool logCallPoints`,
/// the apply token (`writeStrongBinder`; read back as nullable), then `uint32 n` listener entries
/// (`strongBinder`, `uint32 nIds`, each id as `writeParcelable` = marker + `CallbackId`, `uint32 nSurfaces`,
/// each SurfaceControl in its C++ form), mirroring `Transaction::mListenerCallbacks`.
#[derive(Debug, Default)]
pub struct JavaTransaction {
    pub state: TransactionState,
    pub log_call_points: bool,
    pub apply_token: Option<SpIBinder>,
    pub listener_callbacks: Vec<TransactionListenerEntry>,
}

#[derive(Debug)]
pub struct TransactionListenerEntry {
    pub listener: Option<SpIBinder>,
    pub callback_ids: Vec<CallbackId>,
    pub surface_controls: Vec<NativeSurfaceControl>,
}

impl JavaTransaction {
    /// `writeToParcel` of a null `Transaction` (`mNativeObject == 0`): a lone `0`.
    pub fn write_null(p: &mut Parcel) {
        p.write_i32(0);
    }

    pub fn write(&self, p: &mut Parcel, f: &LayerStateFlags) {
        p.write_i32(1);
        self.state.write(p, f);
        p.write_bool(self.log_call_points);
        p.write_strong_binder(self.apply_token.as_ref());
        p.write_u32(self.listener_callbacks.len() as u32);
        for e in &self.listener_callbacks {
            p.write_strong_binder(e.listener.as_ref());
            p.write_u32(e.callback_ids.len() as u32);
            for id in &e.callback_ids {
                p.write_i32(1);
                id.write(p);
            }
            p.write_u32(e.surface_controls.len() as u32);
            for s in &e.surface_controls {
                p.write_strong_binder(s.client.as_ref());
                p.write_strong_binder(s.handle.as_ref());
                p.write_i32(s.layer_id);
                p.write_str16(&s.name);
                p.write_u32(s.transform_hint);
                p.write_u32(s.width);
                p.write_u32(s.height);
                p.write_u32(s.format);
            }
        }
    }

    /// What `SurfaceComposerClient::Transaction::apply` (SurfaceComposerClient.cpp:1136) does before
    /// `setTransactionState`: the per-listener callback ids are folded into the state (into
    /// `callbacks.flattened` when the listener has no SurfaceControls, else into the `listeners` of
    /// each of its layer states with `eHasListenerCallbacksChanged`), and `hasListenerCallbacks`
    /// is `!listenerCallbacks.empty()`. A server that applies a transaction it received in
    /// `finishDrawing` must do this to keep the app's transaction-completed callbacks working.
    /// Returns the state and the apply token to send with it (the transaction's own, if set).
    pub fn into_state_for_apply(self) -> (TransactionState, Option<SpIBinder>) {
        let JavaTransaction { mut state, apply_token, listener_callbacks, .. } = self;
        state.callbacks.flattened.clear();
        state.callbacks.has_listener_callbacks = !listener_callbacks.is_empty();
        for e in listener_callbacks {
            if e.callback_ids.is_empty() {
                continue;
            }
            if e.surface_controls.is_empty() {
                state.callbacks.flattened.push(ListenerCallbacks { listener: e.listener, callback_ids: e.callback_ids });
            } else {
                for sc in &e.surface_controls {
                    let Some(h) = &sc.handle else { continue };
                    if let Some(ls) = state.composer_states.iter_mut().find(|l| l.surface.as_ref().is_some_and(|s| s.ptr_eq(h))) {
                        ls.what |= what::HAS_LISTENER_CALLBACKS;
                        ls.listeners.push(ListenerCallbacks { listener: e.listener.clone(), callback_ids: e.callback_ids.clone() });
                    }
                }
            }
        }
        (state, apply_token)
    }

    /// `None` for a null Transaction.
    pub fn read(p: &mut Parcel, f: &LayerStateFlags) -> PResult<Option<Self>> {
        if p.read_i32()? == 0 {
            return Ok(None);
        }
        let state = TransactionState::read(p, f)?;
        let log_call_points = p.read_bool()?;
        let apply_token = p.read_strong_binder()?;
        let n = read_count(p, 12)?;
        let mut listener_callbacks = Vec::new();
        for _ in 0..n {
            let listener = p.read_strong_binder()?;
            let ni = read_count(p, 4)?;
            let mut callback_ids = Vec::new();
            for _ in 0..ni {
                if p.read_i32()? != 1 {
                    return Err(BAD_VALUE);
                }
                callback_ids.push(CallbackId::read(p)?);
            }
            let ns = read_count(p, 40)?;
            let mut surface_controls = Vec::new();
            for _ in 0..ns {
                surface_controls.push(NativeSurfaceControl {
                    client: p.read_strong_binder()?,
                    handle: p.read_strong_binder()?,
                    layer_id: p.read_i32()?,
                    name: p.read_str16()?,
                    transform_hint: p.read_u32()?,
                    width: p.read_u32()?,
                    height: p.read_u32()?,
                    format: p.read_u32()?,
                });
            }
            listener_callbacks.push(TransactionListenerEntry { listener, callback_ids, surface_controls });
        }
        Ok(Some(JavaTransaction { state, log_call_points, apply_token, listener_callbacks }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::*;

    fn sample_state() -> TransactionState {
        let mut t = TransactionState::new(0x0000_0007_0000_0001);
        t.desired_present_time = 123;
        t.merged_transaction_ids = vec![4, 5];
        t.callbacks.flattened.push(ListenerCallbacks { listener: Some(test_binder("l")), callback_ids: vec![CallbackId { id: 9, type_: 0 }] });
        t.callbacks.has_listener_callbacks = true;
        t.uncache_buffers.push((Some(test_binder("cache")), 77));
        t.input_window_commands.focus_requests.push(FocusRequest { token: None, window_name: "w".into(), timestamp: 5, display_id: 0 });
        t.early_wakeup_infos.push(EarlyWakeupInfo { token: None, trace: "tr".into(), is_start_request: true });
        let mut ls = LayerState::new(test_binder("h"), 3);
        ls.set_position(1.0, 2.0).set_hidden(false);
        t.composer_states.push(ls);
        t.display_states.push(DisplayStateChange::new(test_binder("d"), 0));
        t.barriers.push(TransactionBarrier { barrier_token: "b".into(), kind: 2 });
        t
    }

    #[test]
    fn empty_transaction_state_golden() {
        let t = TransactionState::new(0x1_0000_0002);
        let mut p = Parcel::new();
        t.write(&mut p, &LayerStateFlags::RELEASE);
        // TransactionState.cpp:48: id(u64) flags desiredPresentTime(i64) isAutoTimestamp
        // [1][FrameTimelineInfo sized: 44] uncache(0) mergedIds(0) callbacks(has=0, n=0)
        // inputWindowCommands(0 focus, 0 listeners) earlyWakeup(0) composer(0) display(0) barriers(0)
        let mut e = vec![2, 1, 0, 0, 0, 1]; // id lo, id hi, flags, desiredPresentTime (2 words), isAutoTimestamp
        // writeParcelable(FrameTimelineInfo): marker, size 44, vsyncId -1L, inputEventId, startTime, bool,
        // skippedFrameVsyncId -1L, skippedFrameStartTimeNanos
        e.extend([1, 44, -1, -1, 0, 0, 0, 0, -1, -1, 0, 0]);
        // uncache 0, mergedIds 0, callbacks (has=0, n=0), focus 0, listeners 0, earlyWakeup 0,
        // composer 0, display 0, barriers 0
        e.extend([0; 10]);
        assert_eq!(words(&p), e);
    }

    #[test]
    fn transaction_state_roundtrip() {
        let t = sample_state();
        let mut p = Parcel::new();
        t.write(&mut p, &LayerStateFlags::RELEASE);
        let n = p.data_size();
        p.rewind();
        let b = TransactionState::read(&mut p, &LayerStateFlags::RELEASE).unwrap();
        assert_eq!(p.data_position(), n);
        assert_eq!(b.id, t.id);
        assert_eq!(b.merged_transaction_ids, vec![4, 5]);
        assert_eq!(b.callbacks.flattened[0].callback_ids[0].id, 9);
        assert_eq!(b.uncache_buffers[0].1, 77);
        assert_eq!(b.input_window_commands.focus_requests[0].window_name, "w");
        assert_eq!(b.early_wakeup_infos[0].trace, "tr");
        assert_eq!(b.composer_states[0].layer_id, 3);
        assert_eq!(b.display_states.len(), 1);
        assert_eq!(b.barriers[0], TransactionBarrier { barrier_token: "b".into(), kind: 2 });
    }

    #[test]
    fn set_transaction_state_request_layout() {
        let t = TransactionState::new(1);
        let tok = test_binder("apply");
        let p = t.build_request(&tok, &LayerStateFlags::RELEASE);
        let w = words(&p);
        // header: strict-mode policy, work source, 'SYST', then the descriptor String16
        assert_eq!(w[0], i32::MIN);
        assert_eq!(w[2], 0x5359_5354);
        let d = s16("android.ui.ISurfaceComposer");
        assert_eq!(&w[3..3 + d.len()], &d[..]);
        assert_eq!(sf_legacy::SET_TRANSACTION_STATE, 8);
        assert_eq!(p.data_size() % 4, 0);
    }

    #[test]
    fn java_transaction_wrapper() {
        let mut jt = JavaTransaction::default();
        jt.state = TransactionState::new(5);
        jt.apply_token = Some(test_binder("apply"));
        jt.log_call_points = false;
        jt.listener_callbacks.push(TransactionListenerEntry {
            listener: Some(test_binder("tcl")),
            callback_ids: vec![CallbackId { id: 1, type_: 1 }],
            surface_controls: vec![NativeSurfaceControl { client: Some(test_binder("c")), handle: Some(test_binder("h")), layer_id: 2, name: "n".into(), transform_hint: 0, width: 1, height: 2, format: 3 }],
        });
        let mut p = Parcel::new();
        jt.write(&mut p, &LayerStateFlags::RELEASE);
        let n = p.data_size();
        p.rewind();
        let b = JavaTransaction::read(&mut p, &LayerStateFlags::RELEASE).unwrap().unwrap();
        assert_eq!(p.data_position(), n);
        assert_eq!(b.state.id, 5);
        assert!(b.apply_token.is_some());
        assert_eq!(b.listener_callbacks[0].surface_controls[0].name, "n");
        // folding the listener callbacks into the state, as Transaction::apply does
        let h = test_binder("h2");
        let mut jt2 = JavaTransaction::default();
        jt2.state = TransactionState::new(6);
        jt2.state.composer_states.push(LayerState::new(h.clone(), 1));
        jt2.listener_callbacks.push(TransactionListenerEntry { listener: Some(test_binder("a")), callback_ids: vec![CallbackId { id: 1, type_: 0 }], surface_controls: vec![] });
        jt2.listener_callbacks.push(TransactionListenerEntry {
            listener: Some(test_binder("b")),
            callback_ids: vec![CallbackId { id: 2, type_: 1 }],
            surface_controls: vec![NativeSurfaceControl { client: None, handle: Some(h), layer_id: 1, name: "x".into(), transform_hint: 0, width: 0, height: 0, format: 0 }],
        });
        let (st, _tok) = jt2.into_state_for_apply();
        assert!(st.callbacks.has_listener_callbacks);
        assert_eq!(st.callbacks.flattened.len(), 1);
        assert_eq!(st.composer_states[0].listeners[0].callback_ids[0].id, 2);
        assert_ne!(st.composer_states[0].what & what::HAS_LISTENER_CALLBACKS, 0);
        // a null Transaction is a lone 0
        let mut p = Parcel::new();
        JavaTransaction::write_null(&mut p);
        assert_eq!(words(&p), vec![0]);
        p.rewind();
        assert!(JavaTransaction::read(&mut p, &LayerStateFlags::RELEASE).unwrap().is_none());
    }
}
