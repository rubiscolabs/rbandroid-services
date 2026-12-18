//! Queue entries (`Entry.h`), input targets (`InputTarget.h`, `InputTargetFlags.h`) and the small
//! value types the dispatcher passes around.

use crate::event::*;
use crate::geom::Transform;
pub use crate::transport::Token;
use crate::window::WindowInfo;
use std::rc::Rc;

/// Handle of an in-flight `inject` call.
pub type InjectionId = u64;

/// A set of pointer ids (0..=31), `std::bitset<MAX_POINTER_ID + 1>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, PartialOrd, Ord)]
pub struct PointerIds(pub u32);

impl PointerIds {
    pub fn none() -> PointerIds {
        PointerIds(0)
    }
    pub fn of(id: i32) -> PointerIds {
        let mut p = PointerIds(0);
        p.set(id);
        p
    }
    pub fn from_props(props: &[PointerProperties]) -> PointerIds {
        let mut p = PointerIds(0);
        for pr in props {
            p.set(pr.id);
        }
        p
    }
    pub fn set(&mut self, id: i32) {
        if (0..32).contains(&id) {
            self.0 |= 1 << id;
        }
    }
    pub fn clear(&mut self, id: i32) {
        if (0..32).contains(&id) {
            self.0 &= !(1 << id);
        }
    }
    pub fn test(&self, id: i32) -> bool {
        (0..32).contains(&id) && self.0 & (1 << id) != 0
    }
    pub fn count(&self) -> usize {
        self.0.count_ones() as usize
    }
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }
    pub fn any(&self) -> bool {
        self.0 != 0
    }
    pub fn first(&self) -> Option<i32> {
        if self.0 == 0 { None } else { Some(self.0.trailing_zeros() as i32) }
    }
    pub fn intersects(&self, o: PointerIds) -> bool {
        self.0 & o.0 != 0
    }
}

/// `InputTargetFlags` (InputTargetFlags.h)
pub mod tf {
    /// event is being delivered to a foreground application
    pub const FOREGROUND: u32 = 1 << 0;
    /// the touch falls in an area obscured by a window above (`WINDOW_IS_OBSCURED`)
    pub const WINDOW_IS_OBSCURED: u32 = 1 << 1;
    /// a motion event is being split across windows
    pub const SPLIT: u32 = 1 << 2;
    /// coordinates are zeroed (outside-touch watchers of another uid)
    pub const ZERO_COORDS: u32 = 1 << 3;
    /// delivering must not change focus (`AMOTION_EVENT_FLAG_NO_FOCUS_CHANGE`)
    pub const NO_FOCUS_CHANGE: u32 = 1 << 4;
    pub const WINDOW_IS_PARTIALLY_OBSCURED: u32 = 1 << 14;
}

/// `InputTarget::DispatchMode`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchMode {
    /// send as is
    AsIs,
    /// a DOWN outside this window: delivered as `ACTION_OUTSIDE`
    Outside,
    /// a hover sequence starts here: transmuted to `ACTION_HOVER_ENTER`
    HoverEnter,
    /// hover left this window: transmuted to `ACTION_HOVER_EXIT`
    HoverExit,
    /// touch slipped out (MOVE becomes CANCEL)
    SlipperyExit,
    /// touch slipped in (MOVE becomes DOWN)
    SlipperyEnter,
}

/// Key interception progress (`KeyEntry::InterceptKeyResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterceptKeyResult {
    Unknown,
    Skip,
    Continue,
    TryAgainLater,
}

#[derive(Clone, Debug)]
pub struct KeyEntry {
    pub ev: KeyEvent,
    pub policy_flags: u32,
    pub injection: Option<InjectionId>,
    pub dispatch_in_progress: bool,
    /// set for synthesized key repeats
    pub synthetic_repeat: bool,
    pub intercept: InterceptKeyResult,
    pub intercept_wakeup_time: Nsecs,
}

#[derive(Clone, Debug)]
pub struct MotionEntry {
    pub ev: MotionEvent,
    pub policy_flags: u32,
    pub injection: Option<InjectionId>,
    pub dispatch_in_progress: bool,
}

#[derive(Clone, Debug)]
pub struct FocusEntry {
    pub id: i32,
    pub event_time: Nsecs,
    pub token: Token,
    pub has_focus: bool,
    pub reason: String,
}

/// `PointerCaptureMode`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerCaptureMode {
    Uncaptured = 0,
    Absolute = 1,
    Relative = 2,
}

impl PointerCaptureMode {
    /// `android.os.PointerCaptureMode` of the binder call; `None` for a value the framework rejects (`InputManagerGlobal` throws first).
    pub fn from_i32(v: i32) -> Option<PointerCaptureMode> {
        match v {
            0 => Some(PointerCaptureMode::Uncaptured),
            1 => Some(PointerCaptureMode::Absolute),
            2 => Some(PointerCaptureMode::Relative),
            _ => None,
        }
    }
}

/// `PointerCaptureRequest`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerCaptureRequest {
    pub window: Option<Token>,
    pub mode: PointerCaptureMode,
    pub seq: u32,
}

impl PointerCaptureRequest {
    pub fn none() -> PointerCaptureRequest {
        PointerCaptureRequest { window: None, mode: PointerCaptureMode::Uncaptured, seq: 0 }
    }
    pub fn is_enable(&self) -> bool {
        self.mode != PointerCaptureMode::Uncaptured && self.window.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct PointerCaptureChangedEntry {
    pub id: i32,
    pub event_time: Nsecs,
    pub request: PointerCaptureRequest,
}

#[derive(Clone, Debug)]
pub struct TouchModeEntry {
    pub id: i32,
    pub event_time: Nsecs,
    pub in_touch_mode: bool,
    pub display_id: DisplayId,
}

#[derive(Clone, Debug)]
pub struct DeviceResetEntry {
    pub id: i32,
    pub event_time: Nsecs,
    pub device_id: DeviceId,
}

/// An event waiting in the inbound queue / being dispatched (`EventEntry`).
#[derive(Clone, Debug)]
pub enum EventEntry {
    Key(KeyEntry),
    Motion(MotionEntry),
    Focus(FocusEntry),
    PointerCaptureChanged(PointerCaptureChangedEntry),
    TouchModeChanged(TouchModeEntry),
    DeviceReset(DeviceResetEntry),
}

impl EventEntry {
    pub fn event_time(&self) -> Nsecs {
        match self {
            EventEntry::Key(k) => k.ev.event_time,
            EventEntry::Motion(m) => m.ev.event_time,
            EventEntry::Focus(f) => f.event_time,
            EventEntry::PointerCaptureChanged(p) => p.event_time,
            EventEntry::TouchModeChanged(t) => t.event_time,
            EventEntry::DeviceReset(d) => d.event_time,
        }
    }
    pub fn injection(&self) -> Option<InjectionId> {
        match self {
            EventEntry::Key(k) => k.injection,
            EventEntry::Motion(m) => m.injection,
            _ => None,
        }
    }
    pub fn policy_flags(&self) -> u32 {
        match self {
            EventEntry::Key(k) => k.policy_flags,
            EventEntry::Motion(m) => m.policy_flags,
            _ => 0,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            EventEntry::Key(k) => format!(
                "KeyEvent(deviceId={}, source=0x{:08x}, displayId={}, action={}, keyCode={}, scanCode={}, metaState=0x{:x}, repeatCount={}, downTime={})",
                k.ev.device_id,
                k.ev.source,
                k.ev.display_id,
                if k.ev.action == 0 { "DOWN" } else { "UP" },
                k.ev.key_code,
                k.ev.scan_code,
                k.ev.meta_state,
                k.ev.repeat_count,
                k.ev.down_time
            ),
            EventEntry::Motion(m) => format!(
                "MotionEvent(deviceId={}, source=0x{:08x}, displayId={}, action={}, pointers={}, downTime={})",
                m.ev.device_id,
                m.ev.source,
                m.ev.display_id,
                motion_action_to_string(m.ev.action),
                m.ev.pointers.len(),
                m.ev.down_time
            ),
            EventEntry::Focus(f) => format!("FocusEvent(hasFocus={})", f.has_focus),
            EventEntry::PointerCaptureChanged(p) => {
                format!("PointerCaptureChangedEvent(enable={})", p.request.is_enable())
            }
            EventEntry::TouchModeChanged(t) => format!("TouchModeEvent(inTouchMode={})", t.in_touch_mode),
            EventEntry::DeviceReset(d) => format!("DeviceResetEvent(deviceId={})", d.device_id),
        }
    }
}

/// What actually goes out on a channel (the resolved entry of a `DispatchEntry`).
#[derive(Clone, Debug)]
pub enum DispatchEvent {
    Key(KeyEntry),
    Motion(MotionEntry),
    Focus { id: i32, has_focus: bool },
    Capture { id: i32, enabled: bool },
    TouchMode { id: i32, in_touch_mode: bool },
}

impl DispatchEvent {
    pub fn id(&self) -> i32 {
        match self {
            DispatchEvent::Key(k) => k.ev.id,
            DispatchEvent::Motion(m) => m.ev.id,
            DispatchEvent::Focus { id, .. }
            | DispatchEvent::Capture { id, .. }
            | DispatchEvent::TouchMode { id, .. } => *id,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            DispatchEvent::Key(k) => EventEntry::Key(k.clone()).describe(),
            DispatchEvent::Motion(m) => EventEntry::Motion(m.clone()).describe(),
            DispatchEvent::Focus { has_focus, .. } => format!("FocusEvent(hasFocus={has_focus})"),
            DispatchEvent::Capture { enabled, .. } => format!("PointerCaptureEvent(enabled={enabled})"),
            DispatchEvent::TouchMode { in_touch_mode, .. } => format!("TouchModeEvent({in_touch_mode})"),
        }
    }
}

/// Progress of dispatching one event to one connection (`DispatchEntry`).
#[derive(Clone, Debug)]
pub struct DispatchEntry {
    /// never 0
    pub seq: u32,
    pub event: DispatchEvent,
    pub target_flags: u32,
    pub transform: Transform,
    pub raw_transform: Transform,
    pub global_scale_factor: f32,
    pub delivery_time: Nsecs,
    pub timeout_time: Nsecs,
    pub resolved_motion_flags: i32,
    pub target_uid: i32,
    pub window_id: Option<i32>,
    pub injection: Option<InjectionId>,
}

impl DispatchEntry {
    pub fn has_foreground_target(&self) -> bool {
        self.target_flags & tf::FOREGROUND != 0
    }
}

/// `InputTarget`: one connection an event goes to, with how.
#[derive(Clone, Debug)]
pub struct InputTarget {
    pub connection: Token,
    pub window: Option<Rc<WindowInfo>>,
    pub flags: u32,
    pub dispatch_mode: DispatchMode,
    pub global_scale_factor: f32,
    pub raw_transform: Transform,
    pub first_down_time_in_target: Option<Nsecs>,
    /// pointer ids -> window transform; disjoint sets (`mPointerTransforms`)
    pointer_transforms: Vec<(Transform, PointerIds)>,
    /// used when `pointer_transforms` is empty (monitors, key targets)
    default_transform: Transform,
}

impl InputTarget {
    pub fn new(connection: Token, flags: u32) -> InputTarget {
        InputTarget {
            connection,
            window: None,
            flags,
            dispatch_mode: DispatchMode::AsIs,
            global_scale_factor: 1.0,
            raw_transform: Transform::IDENTITY,
            first_down_time_in_target: None,
            pointer_transforms: Vec::new(),
            default_transform: Transform::IDENTITY,
        }
    }
    /// `addPointers`: adds ids under `transform`; false if an id is already present.
    pub fn add_pointers(&mut self, ids: PointerIds, transform: Transform) -> bool {
        if self.pointer_ids().intersects(ids) {
            return false;
        }
        if let Some(e) = self.pointer_transforms.iter_mut().find(|(t, _)| *t == transform) {
            e.1 = PointerIds(e.1 .0 | ids.0);
        } else {
            self.pointer_transforms.push((transform, ids));
        }
        true
    }
    pub fn set_default_pointer_transform(&mut self, t: Transform) {
        self.default_transform = t;
    }
    pub fn use_default_pointer_transform(&self) -> bool {
        self.pointer_transforms.is_empty()
    }
    pub fn default_pointer_transform(&self) -> Transform {
        self.default_transform
    }
    pub fn transform_for_pointer(&self, id: i32) -> Transform {
        for (t, ids) in &self.pointer_transforms {
            if ids.test(id) {
                return *t;
            }
        }
        Transform::IDENTITY
    }
    pub fn pointer_ids(&self) -> PointerIds {
        let mut r = PointerIds(0);
        for (_, ids) in &self.pointer_transforms {
            r.0 |= ids.0;
        }
        r
    }
}

/// `IdGenerator(Source::INPUT_DISPATCHER)`: deterministic ids (`source | sequence`).
#[derive(Clone, Debug, Default)]
pub struct IdGen {
    counter: u32,
    reader: u32,
}

impl IdGen {
    pub fn new() -> IdGen {
        IdGen { counter: 0, reader: 0 }
    }
    /// An id from the `INPUT_READER` source (for raw events that arrive without one).
    pub fn next_reader_id(&mut self) -> i32 {
        self.reader = (self.reader + 1) & 0x3fff_ffff;
        self.reader as i32
    }
    pub fn next_id(&mut self) -> i32 {
        self.counter = (self.counter + 1) & 0x3fff_ffff;
        crate::consts::ID_SOURCE_INPUT_DISPATCHER | self.counter as i32
    }
}

/// `isStylusEvent` (Input.cpp:275)
pub fn is_stylus_event(source: u32, props: &[PointerProperties]) -> bool {
    is_from_source(source, crate::consts::AINPUT_SOURCE_STYLUS) && props.iter().any(|p| is_stylus_tool(p.tool_type))
}
