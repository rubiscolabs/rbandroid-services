//! Audio focus: `MediaFocusControl` + `FocusRequester` (Android 16 QPR2), the observable part.
//!
//! The stack: the last entry owns the focus. A new request pushes itself and every entry below learns what it lost
//! (`FocusRequester.focusLossForGainRequest`); an entry that loses for good (`AUDIOFOCUS_LOSS`) leaves the stack, a transient loss stays in it
//! and gets `AUDIOFOCUS_GAIN` back when the entries above it are gone (`notifyTopOfAudioFocusStack` -> `handleFocusGain`, sent only to a client
//! that had lost something). Callbacks are returned as [`FocusEvent`]s: the adapter calls `IAudioFocusDispatcher.dispatchAudioFocusChange`.

/// `AudioManager.AUDIOFOCUS_*`.
pub const NONE: i32 = 0;
pub const GAIN: i32 = 1;
pub const GAIN_TRANSIENT: i32 = 2;
pub const GAIN_TRANSIENT_MAY_DUCK: i32 = 3;
pub const GAIN_TRANSIENT_EXCLUSIVE: i32 = 4;
pub const LOSS: i32 = -1;
pub const LOSS_TRANSIENT: i32 = -2;
pub const LOSS_TRANSIENT_CAN_DUCK: i32 = -3;

/// `AudioManager.AUDIOFOCUS_FLAG_*`.
pub const FLAG_DELAY_OK: i32 = 1;
pub const FLAG_PAUSES_ON_DUCKABLE_LOSS: i32 = 2;
pub const FLAG_LOCK: i32 = 4;

/// `AudioManager.AUDIOFOCUS_REQUEST_*`.
pub const REQUEST_FAILED: i32 = 0;
pub const REQUEST_GRANTED: i32 = 1;
pub const REQUEST_DELAYED: i32 = 2;

pub type FocusChange = i32;

#[derive(Debug, Clone, PartialEq)]
pub struct FocusRequest {
    pub client_id: String,
    pub uid: i32,
    pub package: String,
    pub usage: i32,
    pub content_type: i32,
    /// one of the `GAIN*` durations
    pub gain: i32,
    pub flags: i32,
    pub sdk: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FocusEvent {
    pub client_id: String,
    pub change: FocusChange,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FocusResult {
    pub status: i32,
    pub events: Vec<FocusEvent>,
}

#[derive(Debug, Clone)]
struct Entry {
    req: FocusRequest,
    loss_received: i32,
}

#[derive(Default)]
pub struct FocusControl {
    stack: Vec<Entry>,
    /// requests that were DELAYED (waiting for a lock to end), oldest first
    delayed: Vec<FocusRequest>,
}

/// `FocusRequester.focusLossForGainRequest`.
fn loss_for_gain(gain: i32, received: i32) -> i32 {
    match gain {
        GAIN => LOSS,
        GAIN_TRANSIENT | GAIN_TRANSIENT_EXCLUSIVE => match received {
            LOSS => LOSS,
            _ => LOSS_TRANSIENT,
        },
        GAIN_TRANSIENT_MAY_DUCK => match received {
            NONE | LOSS_TRANSIENT_CAN_DUCK => LOSS_TRANSIENT_CAN_DUCK,
            LOSS_TRANSIENT => LOSS_TRANSIENT,
            _ => LOSS,
        },
        _ => NONE,
    }
}

impl FocusControl {
    pub fn new() -> FocusControl {
        FocusControl::default()
    }

    pub fn is_valid_gain(g: i32) -> bool {
        (GAIN..=GAIN_TRANSIENT_EXCLUSIVE).contains(&g)
    }

    /// `AudioManager.getCurrentAudioFocus`: the gain of the owner, or `NONE`.
    pub fn current_focus(&self) -> i32 {
        self.stack.last().map(|e| e.req.gain).unwrap_or(NONE)
    }

    pub fn has_focus(&self, client_id: &str) -> bool {
        self.stack.last().map(|e| e.req.client_id == client_id).unwrap_or(false)
    }

    /// (client id, gain, usage, loss received), bottom first.
    pub fn stack(&self) -> Vec<(String, i32, i32, i32)> {
        self.stack.iter().map(|e| (e.req.client_id.clone(), e.req.gain, e.req.usage, e.loss_received)).collect()
    }

    fn locked(&self, requester: &str) -> bool {
        self.stack.last().map(|e| e.req.flags & FLAG_LOCK != 0 && e.req.client_id != requester).unwrap_or(false)
    }

    /// `requestAudioFocus`. `blocked_by_call`: a ringtone or a call is going on and the requester is not the telephony stack (`mRingOrCallActive`).
    pub fn request(&mut self, req: FocusRequest, blocked_by_call: bool) -> FocusResult {
        if !FocusControl::is_valid_gain(req.gain) {
            return FocusResult { status: REQUEST_FAILED, events: vec![] };
        }
        if blocked_by_call {
            return FocusResult { status: REQUEST_FAILED, events: vec![] };
        }
        // already the owner with the same request: nothing to do
        if let Some(top) = self.stack.last() {
            if top.req.client_id == req.client_id && top.req.gain == req.gain && top.req.flags == req.flags {
                return FocusResult { status: REQUEST_GRANTED, events: vec![] };
            }
        }
        if self.locked(&req.client_id) {
            if req.flags & FLAG_DELAY_OK != 0 {
                self.delayed.retain(|d| d.client_id != req.client_id);
                self.delayed.push(req);
                return FocusResult { status: REQUEST_DELAYED, events: vec![] };
            }
            return FocusResult { status: REQUEST_FAILED, events: vec![] };
        }
        // an earlier entry of the same client is replaced without telling anybody
        self.stack.retain(|e| e.req.client_id != req.client_id);
        self.delayed.retain(|d| d.client_id != req.client_id);
        let mut events = vec![];
        let gain = req.gain;
        let mut i = 0;
        while i < self.stack.len() {
            let e = &mut self.stack[i];
            let mut loss = loss_for_gain(gain, e.loss_received);
            // a client that asked to be paused rather than ducked gets the transient loss instead
            if loss == LOSS_TRANSIENT_CAN_DUCK && e.req.flags & FLAG_PAUSES_ON_DUCKABLE_LOSS != 0 {
                loss = LOSS_TRANSIENT;
            }
            if loss != e.loss_received && loss != NONE {
                e.loss_received = loss;
                events.push(FocusEvent { client_id: e.req.client_id.clone(), change: loss });
            }
            if loss == LOSS {
                self.stack.remove(i);
            } else {
                i += 1;
            }
        }
        self.stack.push(Entry { req, loss_received: NONE });
        FocusResult { status: REQUEST_GRANTED, events }
    }

    /// `abandonAudioFocus`: the entry leaves; if it was the owner the new owner regains (and is told, if it had lost something).
    /// Returns the callbacks and what a delayed request got.
    pub fn abandon(&mut self, client_id: &str) -> (i32, Vec<FocusEvent>) {
        self.delayed.retain(|d| d.client_id != client_id);
        let was_top = self.has_focus(client_id);
        let had = self.stack.iter().any(|e| e.req.client_id == client_id);
        self.stack.retain(|e| e.req.client_id != client_id);
        let mut events = vec![];
        if had && was_top {
            events.extend(self.notify_top());
        }
        (REQUEST_GRANTED, events)
    }

    /// The client's binder died (or `unregisterAudioFocusClient`): same as abandoning.
    pub fn remove_client(&mut self, client_id: &str) -> Vec<FocusEvent> {
        self.abandon(client_id).1
    }

    /// `notifyTopOfAudioFocusStack` / `handleFocusGain`; also grants a delayed request once the lock is gone.
    fn notify_top(&mut self) -> Vec<FocusEvent> {
        let mut events = vec![];
        if !self.delayed.is_empty() && !self.locked("") {
            let d = self.delayed.remove(0);
            let r = self.request(d.clone(), false);
            events.extend(r.events);
            // the delayed client learns its grant as AUDIOFOCUS_GAIN
            events.push(FocusEvent { client_id: d.client_id, change: GAIN });
            return events;
        }
        if let Some(top) = self.stack.last_mut() {
            if top.loss_received != NONE {
                events.push(FocusEvent { client_id: top.req.client_id.clone(), change: GAIN });
            }
            top.loss_received = NONE;
        }
        events
    }
}
