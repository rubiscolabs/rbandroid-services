//! The input transport: `InputMessage` as it travels over the `SOCK_SEQPACKET` socketpair of an
//! `InputChannel` (frameworks/native/include/input/InputTransport.h:64 `struct InputMessage`,
//! libs/input/InputTransport.cpp), and a small socket wrapper that reproduces
//! `InputChannel::sendMessage` / `receiveMessage` and `InputPublisher::publish*`.
//!
//! Byte layout (little endian, `sizeof(InputMessage::Header) == 8`, body 8-byte aligned at
//! offset 8; only `header + body.size()` bytes are sent: for a motion event the unused tail of
//! `pointers[MAX_POINTERS]` is cut off, and inside each pointer only
//! `popcount(coords.bits)` axis values are meaningful, the rest is zeroed by
//! `InputMessage::getSanitizedCopy`):
//!
//! ```text
//! Header   : u32 type, u32 seq
//! Key      : i32 eventId @0, u32 pad @4, i64 eventTime @8, i32 deviceId @16, i32 source @20,
//!            i32 displayId @24, u8 hmac[32] @28, i32 action @60, i32 flags @64, i32 keyCode @68,
//!            i32 scanCode @72, i32 metaState @76, i32 repeatCount @80, u32 pad @84,
//!            i64 downTime @88                                              (96 bytes, total 104)
//! Motion   : i32 eventId @0, u32 pointerCount @4, i64 eventTime @8, i32 deviceId @16,
//!            i32 source @20, i32 displayId @24, u8 hmac[32] @28, i32 action @60,
//!            i32 actionButton @64, i32 flags @68, i32 metaState @72, i32 buttonState @76,
//!            u8 classification @80, u8 pad[3] @81, i32 edgeFlags @84, i64 downTime @88,
//!            f32 dsdx,dtdx,dtdy,dsdy,tx,ty @96..120, f32 xPrecision @120, yPrecision @124,
//!            xCursorPosition @128, yCursorPosition @132, f32 dsdxRaw..tyRaw @136..160,
//!            Pointer[pointerCount] @160 (each 144 bytes: i32 id, i32 toolType,
//!            u64 axisBits (MSB-first: X|Y = 0xC000000000000000), f32 values[30], u8 isResampled, u8 pad[7])
//!                                       (160 + 144 * n bytes, total 168 + 144 * n)
//! Finished : u8 handled @0, u8 pad[7], i64 consumeTime @8                  (16, total 24)
//! Focus    : i32 eventId, u8 hasFocus, u8 pad[3]                           (8, total 16)
//! Capture  : i32 eventId, u8 pointerCaptureEnabled, u8 pad[3]              (8, total 16)
//! Drag     : i32 eventId, f32 x, f32 y, u8 isExiting, u8 pad[3]            (16, total 24)
//! Timeline : i32 eventId, u32 pad, i64 graphicsTimeline[2]                 (24, total 32)
//! TouchMode: i32 eventId, u8 isInTouchMode, u8 pad[3]                      (8, total 16)
//! ```
//!
//! Types: `KEY=0, MOTION=1, FINISHED=2, FOCUS=3, CAPTURE=4, DRAG=5, TIMELINE=6, TOUCH_MODE=7`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use rbbinder::status::{BAD_VALUE, DEAD_OBJECT, StatusT, WOULD_BLOCK};

pub const MAX_POINTERS: usize = 16;
pub const MAX_AXES: usize = 30;
pub const HEADER_SIZE: usize = 8;
pub const KEY_BODY_SIZE: usize = 96;
pub const MOTION_FIXED_SIZE: usize = 160;
pub const POINTER_SIZE: usize = 144;
/// `sizeof(InputMessage)`: 8 + 160 + 16 * 144.
pub const INPUT_MESSAGE_MAX_SIZE: usize = HEADER_SIZE + MOTION_FIXED_SIZE + MAX_POINTERS * POINTER_SIZE;
/// `SOCKET_BUFFER_SIZE` (InputTransport.cpp:84): SO_SNDBUF / SO_RCVBUF of both ends.
pub const SOCKET_BUFFER_SIZE: i32 = 32 * 1024;

pub mod msg_type {
    pub const KEY: u32 = 0;
    pub const MOTION: u32 = 1;
    pub const FINISHED: u32 = 2;
    pub const FOCUS: u32 = 3;
    pub const CAPTURE: u32 = 4;
    pub const DRAG: u32 = 5;
    pub const TIMELINE: u32 = 6;
    pub const TOUCH_MODE: u32 = 7;
}

/// `AMOTION_EVENT_AXIS_*` (the bit index of an axis in `PointerCoords::bits`).
pub mod axis {
    pub const X: u32 = 0;
    pub const Y: u32 = 1;
    pub const PRESSURE: u32 = 2;
    pub const SIZE: u32 = 3;
    pub const TOUCH_MAJOR: u32 = 4;
    pub const TOUCH_MINOR: u32 = 5;
    pub const TOOL_MAJOR: u32 = 6;
    pub const TOOL_MINOR: u32 = 7;
    pub const ORIENTATION: u32 = 8;
    pub const VSCROLL: u32 = 9;
    pub const HSCROLL: u32 = 10;
}

/// `AMOTION_EVENT_ACTION_*` / `AKEY_EVENT_ACTION_*` values commonly published.
pub mod action {
    pub const KEY_DOWN: i32 = 0;
    pub const KEY_UP: i32 = 1;
    pub const MOTION_DOWN: i32 = 0;
    pub const MOTION_UP: i32 = 1;
    pub const MOTION_MOVE: i32 = 2;
    pub const MOTION_CANCEL: i32 = 3;
    pub const MOTION_POINTER_DOWN: i32 = 5;
    pub const MOTION_POINTER_UP: i32 = 6;
    pub const MOTION_HOVER_MOVE: i32 = 7;
    pub const MOTION_SCROLL: i32 = 8;
    pub const MOTION_HOVER_ENTER: i32 = 9;
    pub const MOTION_HOVER_EXIT: i32 = 10;
    /// `ACTION_POINTER_INDEX_SHIFT`: pointer index goes in bits 8..16.
    pub const POINTER_INDEX_SHIFT: i32 = 8;
}

/// `AMOTION_EVENT_TOOL_TYPE_*`.
pub mod tool_type {
    pub const UNKNOWN: i32 = 0;
    pub const FINGER: i32 = 1;
    pub const STYLUS: i32 = 2;
    pub const MOUSE: i32 = 3;
    pub const ERASER: i32 = 4;
    pub const PALM: i32 = 5;
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyBody {
    pub event_id: i32,
    pub event_time: i64,
    pub device_id: i32,
    pub source: i32,
    pub display_id: i32,
    pub hmac: [u8; 32],
    pub action: i32,
    pub flags: i32,
    pub key_code: i32,
    pub scan_code: i32,
    pub meta_state: i32,
    pub repeat_count: i32,
    pub down_time: i64,
}

/// `PointerCoords`: the set axes (`axis_bit(i)` of `bits` = axis i, MSB-first) and their values in
/// ascending axis order.
/// `BitSet64::valueForBit(axis)`: axis 0 = 0x8000_0000_0000_0000 (MSB-first).
pub const fn axis_bit(axis: u32) -> u64 {
    0x8000_0000_0000_0000u64 >> axis
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PointerCoords {
    /// Axis set, **MSB-first**: bit for axis n is `axis_bit(n)`.
    pub bits: u64,
    /// One value per set bit of `bits`, ascending axis order.
    pub values: Vec<f32>,
    pub is_resampled: bool,
}

impl PointerCoords {
    /// Builds coords from `(axis, value)` pairs (later duplicates win). Like
    /// `PointerCoords::setAxisValue`, an axis whose value is 0 is not stored (absent reads as 0).
    pub fn from_axes(axes: &[(u32, f32)]) -> Self {
        // BitSet64 is MSB-first (utils/BitSet.h `valueForBit(n) = 0x8000000000000000 >> n`):
        // axis 0 is the TOP bit, so X|Y = 0xC000000000000000. Values stay in ascending axis order.
        let mut sorted: Vec<(u32, f32)> = Vec::new();
        for &(a, v) in axes {
            if v == 0.0 && !sorted.iter().any(|e| e.0 == a) {
                continue;
            }
            match sorted.iter_mut().find(|e| e.0 == a) {
                Some(e) => e.1 = v,
                None => sorted.push((a, v)),
            }
        }
        sorted.sort_by_key(|e| e.0);
        let mut bits = 0u64;
        for e in &sorted {
            bits |= axis_bit(e.0);
        }
        PointerCoords { bits, values: sorted.into_iter().map(|e| e.1).collect(), is_resampled: false }
    }
    pub fn xy(x: f32, y: f32) -> Self {
        Self::from_axes(&[(axis::X, x), (axis::Y, y)])
    }
    pub fn get(&self, a: u32) -> Option<f32> {
        if self.bits & axis_bit(a) == 0 {
            return None;
        }
        // index = number of set axes with a smaller axis id = more significant bits
        let idx = (self.bits & !(u64::MAX >> a)).count_ones() as usize;
        self.values.get(idx).copied()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pointer {
    pub id: i32,
    pub tool_type: i32,
    pub coords: PointerCoords,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionBody {
    pub event_id: i32,
    pub event_time: i64,
    pub device_id: i32,
    pub source: i32,
    pub display_id: i32,
    pub hmac: [u8; 32],
    pub action: i32,
    pub action_button: i32,
    pub flags: i32,
    pub meta_state: i32,
    pub button_state: i32,
    pub classification: u8,
    /// Always `AMOTION_EVENT_EDGE_FLAG_NONE` (0) on publish.
    pub edge_flags: i32,
    pub down_time: i64,
    /// Window transform `dsdx, dtdx, dtdy, dsdy, tx, ty`: maps the display's coordinate space
    /// to the window's (identity + `-window.origin` for a plain window).
    pub transform: [f32; 6],
    pub x_precision: f32,
    pub y_precision: f32,
    pub x_cursor_position: f32,
    pub y_cursor_position: f32,
    /// Raw (display-oriented) transform, same field order.
    pub raw_transform: [f32; 6],
    pub pointers: Vec<Pointer>,
}

impl MotionBody {
    /// `AMOTION_EVENT_INVALID_CURSOR_POSITION` is NaN: pointer events without a cursor use it.
    pub fn invalid_cursor() -> f32 {
        f32::NAN
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InputBody {
    Key(KeyBody),
    Motion(MotionBody),
    Finished { handled: bool, consume_time: i64 },
    Focus { event_id: i32, has_focus: bool },
    Capture { event_id: i32, pointer_capture_enabled: bool },
    Drag { event_id: i32, x: f32, y: f32, is_exiting: bool },
    /// `graphicsTimeline[GPU_COMPLETED_TIME = 0]`, `[PRESENT_TIME = 1]`.
    Timeline { event_id: i32, gpu_completed_time: i64, present_time: i64 },
    TouchMode { event_id: i32, is_in_touch_mode: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputMessage {
    pub seq: u32,
    pub body: InputBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMessageError {
    /// Wrong length for the type (`InputMessage::isValid`: "Received message of incorrect size").
    BadSize,
    BadType,
    /// Motion with 0 or more than 16 pointers; timeline with `presentTime <= gpuCompletedTime`.
    Invalid,
}

fn put_i32(b: &mut [u8], off: usize, v: i32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_i64(b: &mut [u8], off: usize, v: i64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}
fn put_f32(b: &mut [u8], off: usize, v: f32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn get_i32(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn get_i64(b: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}
fn get_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}
fn get_f32(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

impl InputMessage {
    /// `InputMessage::size()`: header + body bytes actually sent.
    pub fn size(&self) -> usize {
        HEADER_SIZE
            + match &self.body {
                InputBody::Key(_) => KEY_BODY_SIZE,
                InputBody::Motion(m) => MOTION_FIXED_SIZE + POINTER_SIZE * m.pointers.len(),
                InputBody::Finished { .. } => 16,
                InputBody::Focus { .. } | InputBody::Capture { .. } | InputBody::TouchMode { .. } => 8,
                InputBody::Drag { .. } => 16,
                InputBody::Timeline { .. } => 24,
            }
    }

    pub fn type_id(&self) -> u32 {
        match &self.body {
            InputBody::Key(_) => msg_type::KEY,
            InputBody::Motion(_) => msg_type::MOTION,
            InputBody::Finished { .. } => msg_type::FINISHED,
            InputBody::Focus { .. } => msg_type::FOCUS,
            InputBody::Capture { .. } => msg_type::CAPTURE,
            InputBody::Drag { .. } => msg_type::DRAG,
            InputBody::Timeline { .. } => msg_type::TIMELINE,
            InputBody::TouchMode { .. } => msg_type::TOUCH_MODE,
        }
    }

    /// The bytes `InputChannel::sendMessage` writes (the sanitized copy, `size()` bytes).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![0u8; self.size()];
        b[0..4].copy_from_slice(&self.type_id().to_le_bytes());
        b[4..8].copy_from_slice(&self.seq.to_le_bytes());
        let o = HEADER_SIZE;
        match &self.body {
            InputBody::Key(k) => {
                put_i32(&mut b, o, k.event_id);
                put_i64(&mut b, o + 8, k.event_time);
                put_i32(&mut b, o + 16, k.device_id);
                put_i32(&mut b, o + 20, k.source);
                put_i32(&mut b, o + 24, k.display_id);
                b[o + 28..o + 60].copy_from_slice(&k.hmac);
                put_i32(&mut b, o + 60, k.action);
                put_i32(&mut b, o + 64, k.flags);
                put_i32(&mut b, o + 68, k.key_code);
                put_i32(&mut b, o + 72, k.scan_code);
                put_i32(&mut b, o + 76, k.meta_state);
                put_i32(&mut b, o + 80, k.repeat_count);
                put_i64(&mut b, o + 88, k.down_time);
            }
            InputBody::Motion(m) => {
                put_i32(&mut b, o, m.event_id);
                put_i32(&mut b, o + 4, m.pointers.len() as i32);
                put_i64(&mut b, o + 8, m.event_time);
                put_i32(&mut b, o + 16, m.device_id);
                put_i32(&mut b, o + 20, m.source);
                put_i32(&mut b, o + 24, m.display_id);
                b[o + 28..o + 60].copy_from_slice(&m.hmac);
                put_i32(&mut b, o + 60, m.action);
                put_i32(&mut b, o + 64, m.action_button);
                put_i32(&mut b, o + 68, m.flags);
                put_i32(&mut b, o + 72, m.meta_state);
                put_i32(&mut b, o + 76, m.button_state);
                b[o + 80] = m.classification;
                put_i32(&mut b, o + 84, m.edge_flags);
                put_i64(&mut b, o + 88, m.down_time);
                for (i, v) in m.transform.iter().enumerate() {
                    put_f32(&mut b, o + 96 + 4 * i, *v);
                }
                put_f32(&mut b, o + 120, m.x_precision);
                put_f32(&mut b, o + 124, m.y_precision);
                put_f32(&mut b, o + 128, m.x_cursor_position);
                put_f32(&mut b, o + 132, m.y_cursor_position);
                for (i, v) in m.raw_transform.iter().enumerate() {
                    put_f32(&mut b, o + 136 + 4 * i, *v);
                }
                for (i, ptr) in m.pointers.iter().enumerate() {
                    let q = o + MOTION_FIXED_SIZE + i * POINTER_SIZE;
                    put_i32(&mut b, q, ptr.id);
                    put_i32(&mut b, q + 4, ptr.tool_type);
                    b[q + 8..q + 16].copy_from_slice(&ptr.coords.bits.to_le_bytes());
                    for (j, v) in ptr.coords.values.iter().take(MAX_AXES).enumerate() {
                        put_f32(&mut b, q + 16 + 4 * j, *v);
                    }
                    b[q + 136] = ptr.coords.is_resampled as u8;
                }
            }
            InputBody::Finished { handled, consume_time } => {
                b[o] = *handled as u8;
                put_i64(&mut b, o + 8, *consume_time);
            }
            InputBody::Focus { event_id, has_focus } => {
                put_i32(&mut b, o, *event_id);
                b[o + 4] = *has_focus as u8;
            }
            InputBody::Capture { event_id, pointer_capture_enabled } => {
                put_i32(&mut b, o, *event_id);
                b[o + 4] = *pointer_capture_enabled as u8;
            }
            InputBody::Drag { event_id, x, y, is_exiting } => {
                put_i32(&mut b, o, *event_id);
                put_f32(&mut b, o + 4, *x);
                put_f32(&mut b, o + 8, *y);
                b[o + 12] = *is_exiting as u8;
            }
            InputBody::Timeline { event_id, gpu_completed_time, present_time } => {
                put_i32(&mut b, o, *event_id);
                put_i64(&mut b, o + 8, *gpu_completed_time);
                put_i64(&mut b, o + 16, *present_time);
            }
            InputBody::TouchMode { event_id, is_in_touch_mode } => {
                put_i32(&mut b, o, *event_id);
                b[o + 4] = *is_in_touch_mode as u8;
            }
        }
        b
    }

    /// Parses what `recv` returned (`InputMessage::isValid(actualSize)` semantics: the byte
    /// count must equal `size()` exactly).
    pub fn from_bytes(b: &[u8]) -> Result<InputMessage, InputMessageError> {
        if b.len() < HEADER_SIZE {
            return Err(InputMessageError::BadSize);
        }
        let ty = get_u32(b, 0);
        let seq = get_u32(b, 4);
        let o = HEADER_SIZE;
        let need = |body: usize| -> Result<(), InputMessageError> {
            if b.len() == HEADER_SIZE + body { Ok(()) } else { Err(InputMessageError::BadSize) }
        };
        let body = match ty {
            msg_type::KEY => {
                need(KEY_BODY_SIZE)?;
                let mut hmac = [0u8; 32];
                hmac.copy_from_slice(&b[o + 28..o + 60]);
                InputBody::Key(KeyBody {
                    event_id: get_i32(b, o),
                    event_time: get_i64(b, o + 8),
                    device_id: get_i32(b, o + 16),
                    source: get_i32(b, o + 20),
                    display_id: get_i32(b, o + 24),
                    hmac,
                    action: get_i32(b, o + 60),
                    flags: get_i32(b, o + 64),
                    key_code: get_i32(b, o + 68),
                    scan_code: get_i32(b, o + 72),
                    meta_state: get_i32(b, o + 76),
                    repeat_count: get_i32(b, o + 80),
                    down_time: get_i64(b, o + 88),
                })
            }
            msg_type::MOTION => {
                if b.len() < HEADER_SIZE + MOTION_FIXED_SIZE {
                    return Err(InputMessageError::BadSize);
                }
                let n = get_u32(b, o + 4) as usize;
                // `Motion::size()` uses pointerCount before it is validated
                need(MOTION_FIXED_SIZE + POINTER_SIZE * n.min(1 << 20))?;
                if n == 0 || n > MAX_POINTERS {
                    return Err(InputMessageError::Invalid);
                }
                let mut hmac = [0u8; 32];
                hmac.copy_from_slice(&b[o + 28..o + 60]);
                let mut transform = [0f32; 6];
                let mut raw = [0f32; 6];
                for i in 0..6 {
                    transform[i] = get_f32(b, o + 96 + 4 * i);
                    raw[i] = get_f32(b, o + 136 + 4 * i);
                }
                let mut pointers = Vec::new();
                for i in 0..n {
                    let q = o + MOTION_FIXED_SIZE + i * POINTER_SIZE;
                    let bits = get_u64(b, q + 8);
                    let count = bits.count_ones() as usize;
                    if count > MAX_AXES {
                        return Err(InputMessageError::Invalid);
                    }
                    pointers.push(Pointer {
                        id: get_i32(b, q),
                        tool_type: get_i32(b, q + 4),
                        coords: PointerCoords {
                            bits,
                            values: (0..count).map(|j| get_f32(b, q + 16 + 4 * j)).collect(),
                            is_resampled: b[q + 136] != 0,
                        },
                    });
                }
                InputBody::Motion(MotionBody {
                    event_id: get_i32(b, o),
                    event_time: get_i64(b, o + 8),
                    device_id: get_i32(b, o + 16),
                    source: get_i32(b, o + 20),
                    display_id: get_i32(b, o + 24),
                    hmac,
                    action: get_i32(b, o + 60),
                    action_button: get_i32(b, o + 64),
                    flags: get_i32(b, o + 68),
                    meta_state: get_i32(b, o + 72),
                    button_state: get_i32(b, o + 76),
                    classification: b[o + 80],
                    edge_flags: get_i32(b, o + 84),
                    down_time: get_i64(b, o + 88),
                    transform,
                    x_precision: get_f32(b, o + 120),
                    y_precision: get_f32(b, o + 124),
                    x_cursor_position: get_f32(b, o + 128),
                    y_cursor_position: get_f32(b, o + 132),
                    raw_transform: raw,
                    pointers,
                })
            }
            msg_type::FINISHED => {
                need(16)?;
                InputBody::Finished { handled: b[o] != 0, consume_time: get_i64(b, o + 8) }
            }
            msg_type::FOCUS => {
                need(8)?;
                InputBody::Focus { event_id: get_i32(b, o), has_focus: b[o + 4] != 0 }
            }
            msg_type::CAPTURE => {
                need(8)?;
                InputBody::Capture { event_id: get_i32(b, o), pointer_capture_enabled: b[o + 4] != 0 }
            }
            msg_type::DRAG => {
                need(16)?;
                InputBody::Drag { event_id: get_i32(b, o), x: get_f32(b, o + 4), y: get_f32(b, o + 8), is_exiting: b[o + 12] != 0 }
            }
            msg_type::TIMELINE => {
                need(24)?;
                let (g, p) = (get_i64(b, o + 8), get_i64(b, o + 16));
                if p <= g {
                    return Err(InputMessageError::Invalid);
                }
                InputBody::Timeline { event_id: get_i32(b, o), gpu_completed_time: g, present_time: p }
            }
            msg_type::TOUCH_MODE => {
                need(8)?;
                InputBody::TouchMode { event_id: get_i32(b, o), is_in_touch_mode: b[o + 4] != 0 }
            }
            _ => return Err(InputMessageError::BadType),
        };
        Ok(InputMessage { seq, body })
    }
}

/// One end of the input channel socketpair (`InputChannel` minus the binder token).
#[derive(Debug)]
pub struct InputSocket {
    pub fd: OwnedFd,
}

impl InputSocket {
    /// `InputChannel::openInputChannelPair`: `socketpair(AF_UNIX, SOCK_SEQPACKET)`, 32 KiB
    /// send/receive buffers on both ends, both set non-blocking (`InputChannel::create`).
    /// Returns `(server_end, client_end)`.
    pub fn open_pair() -> Result<(InputSocket, InputSocket), StatusT> {
        let mut sv = [0i32; 2];
        // SAFETY: `sv` is a valid out array of two ints.
        let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, sv.as_mut_ptr()) };
        if r != 0 {
            return Err(-std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
        }
        for fd in sv {
            for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                let sz = SOCKET_BUFFER_SIZE;
                // SAFETY: `fd` is a socket we just created; the option value is a valid c_int.
                unsafe {
                    libc::setsockopt(fd, libc::SOL_SOCKET, opt, (&sz as *const i32).cast(), std::mem::size_of::<i32>() as u32);
                    let fl = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                }
            }
        }
        // SAFETY: both descriptors were created above and are owned by nobody else.
        let (a, b) = unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };
        Ok((InputSocket { fd: a }, InputSocket { fd: b }))
    }

    /// `InputChannel::sendMessage`: one `send(MSG_DONTWAIT | MSG_NOSIGNAL)` of `size()` bytes.
    /// `WOULD_BLOCK` when the socket buffer is full (the message was NOT queued, retry after the
    /// consumer sent a Finished); `DEAD_OBJECT` when the peer is gone.
    pub fn send_message(&self, m: &InputMessage) -> Result<(), StatusT> {
        let bytes = m.to_bytes();
        loop {
            // SAFETY: valid fd, valid buffer of `bytes.len()` bytes.
            let n = unsafe { libc::send(self.fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
            if n < 0 {
                let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                if e == libc::EINTR {
                    continue;
                }
                return Err(match e {
                    libc::EAGAIN => WOULD_BLOCK,
                    libc::EPIPE | libc::ENOTCONN | libc::ECONNREFUSED | libc::ECONNRESET => DEAD_OBJECT,
                    e => -e,
                });
            }
            return if n as usize == bytes.len() { Ok(()) } else { Err(DEAD_OBJECT) };
        }
    }

    /// `InputChannel::receiveMessage`: `WOULD_BLOCK` when empty, `DEAD_OBJECT` on EOF/reset,
    /// `BAD_VALUE` for a malformed message.
    pub fn receive_message(&self) -> Result<InputMessage, StatusT> {
        let mut buf = vec![0u8; INPUT_MESSAGE_MAX_SIZE];
        loop {
            // SAFETY: valid fd, `buf` is `buf.len()` writable bytes.
            let n = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if n < 0 {
                let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                if e == libc::EINTR {
                    continue;
                }
                return Err(match e {
                    libc::EAGAIN => WOULD_BLOCK,
                    libc::EPIPE | libc::ENOTCONN | libc::ECONNREFUSED | libc::ECONNRESET => DEAD_OBJECT,
                    e => -e,
                });
            }
            if n == 0 {
                return Err(DEAD_OBJECT);
            }
            return InputMessage::from_bytes(&buf[..n as usize]).map_err(|_| BAD_VALUE);
        }
    }

    /// `InputPublisher::publishKeyEvent`: `BAD_VALUE` for `seq == 0`.
    pub fn publish_key(&self, seq: u32, key: KeyBody) -> Result<(), StatusT> {
        if seq == 0 {
            return Err(BAD_VALUE);
        }
        self.send_message(&InputMessage { seq, body: InputBody::Key(key) })
    }

    /// `InputPublisher::publishMotionEvent`: `BAD_VALUE` for `seq == 0` or a pointer count
    /// outside 1..=16.
    pub fn publish_motion(&self, seq: u32, m: MotionBody) -> Result<(), StatusT> {
        if seq == 0 || m.pointers.is_empty() || m.pointers.len() > MAX_POINTERS {
            return Err(BAD_VALUE);
        }
        self.send_message(&InputMessage { seq, body: InputBody::Motion(m) })
    }

    /// `InputPublisher::publishFocusEvent` (no seq check: dispatchers use a fresh nonzero seq).
    pub fn publish_focus(&self, seq: u32, event_id: i32, has_focus: bool) -> Result<(), StatusT> {
        self.send_message(&InputMessage { seq, body: InputBody::Focus { event_id, has_focus } })
    }
    pub fn publish_capture(&self, seq: u32, event_id: i32, enabled: bool) -> Result<(), StatusT> {
        self.send_message(&InputMessage { seq, body: InputBody::Capture { event_id, pointer_capture_enabled: enabled } })
    }
    pub fn publish_drag(&self, seq: u32, event_id: i32, x: f32, y: f32, is_exiting: bool) -> Result<(), StatusT> {
        self.send_message(&InputMessage { seq, body: InputBody::Drag { event_id, x, y, is_exiting } })
    }
    pub fn publish_touch_mode(&self, seq: u32, event_id: i32, is_in_touch_mode: bool) -> Result<(), StatusT> {
        self.send_message(&InputMessage { seq, body: InputBody::TouchMode { event_id, is_in_touch_mode } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> KeyBody {
        KeyBody {
            event_id: 0x1122_3344,
            event_time: 0x0102_0304_0506_0708,
            device_id: 5,
            source: 0x101, // SOURCE_KEYBOARD
            display_id: 0,
            hmac: [7; 32],
            action: action::KEY_DOWN,
            flags: 0,
            key_code: 29, // KEYCODE_A
            scan_code: 30,
            meta_state: 0,
            repeat_count: 0,
            down_time: 99,
        }
    }

    fn touch(action: i32, x: f32, y: f32) -> MotionBody {
        MotionBody {
            event_id: 9,
            event_time: 1000,
            device_id: 2,
            source: 0x1002, // SOURCE_TOUCHSCREEN
            display_id: 0,
            hmac: [0; 32],
            action,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: 0,
            edge_flags: 0,
            down_time: 900,
            transform: [1.0, 0.0, 0.0, 1.0, -10.0, -20.0],
            x_precision: 1.0,
            y_precision: 1.0,
            x_cursor_position: f32::NAN,
            y_cursor_position: f32::NAN,
            raw_transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            pointers: vec![Pointer { id: 0, tool_type: tool_type::FINGER, coords: PointerCoords::from_axes(&[(axis::X, x), (axis::Y, y), (axis::PRESSURE, 0.5)]) }],
        }
    }

    #[test]
    fn struct_sizes_match_the_header() {
        // static_asserts implied by InputTransport.h: PointerCoords 136, Pointer 144, Motion fixed 160
        assert_eq!(8 + 30 * 4 + 8, 136);
        assert_eq!(8 + 136, POINTER_SIZE);
        assert_eq!(INPUT_MESSAGE_MAX_SIZE, 8 + 160 + 16 * 144);
        assert_eq!(INPUT_MESSAGE_MAX_SIZE, 2472);
    }

    #[test]
    fn key_message_golden_bytes() {
        let m = InputMessage { seq: 7, body: InputBody::Key(key()) };
        let b = m.to_bytes();
        assert_eq!(b.len(), 104);
        assert_eq!(&b[0..8], &[0, 0, 0, 0, 7, 0, 0, 0]); // type KEY=0, seq 7
        assert_eq!(&b[8..12], &[0x44, 0x33, 0x22, 0x11]); // eventId
        assert_eq!(&b[12..16], &[0, 0, 0, 0]); // padding stays zero (getSanitizedCopy)
        assert_eq!(&b[16..24], &[8, 7, 6, 5, 4, 3, 2, 1]); // eventTime
        assert_eq!(&b[24..28], &5i32.to_le_bytes()); // deviceId
        assert_eq!(&b[28..32], &0x101i32.to_le_bytes()); // source
        assert_eq!(&b[36..68], &[7u8; 32]); // hmac at body+28
        assert_eq!(&b[68..72], &0i32.to_le_bytes()); // action
        assert_eq!(&b[76..80], &29i32.to_le_bytes()); // keyCode at body+68
        assert_eq!(&b[96..104], &99i64.to_le_bytes()); // downTime at body+88
        assert_eq!(InputMessage::from_bytes(&b).unwrap(), m);
    }

    #[test]
    fn motion_message_is_truncated_to_the_pointer_count() {
        let m = InputMessage { seq: 1, body: InputBody::Motion(touch(action::MOTION_DOWN, 100.0, 200.0)) };
        let b = m.to_bytes();
        assert_eq!(b.len(), 8 + 160 + 144);
        assert_eq!(b[0], 1); // MOTION
        assert_eq!(&b[12..16], &1u32.to_le_bytes()); // pointerCount at body+4
        // transform tx/ty at body+112/116
        assert_eq!(&b[8 + 112..8 + 116], &(-10.0f32).to_le_bytes());
        // first pointer: id, toolType, bits (MSB-first: X|Y|PRESSURE = 0xE000000000000000), values packed in axis order
        let q = 8 + 160;
        assert_eq!(&b[q..q + 8], &[0, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&b[q + 8..q + 16], &0xE000_0000_0000_0000u64.to_le_bytes());
        assert_eq!(&b[q + 16..q + 20], &100.0f32.to_le_bytes());
        assert_eq!(&b[q + 20..q + 24], &200.0f32.to_le_bytes());
        assert_eq!(&b[q + 24..q + 28], &0.5f32.to_le_bytes());
        assert_eq!(&b[q + 28..q + 32], &[0, 0, 0, 0]); // unused axis slot zeroed
        let back = InputMessage::from_bytes(&b).unwrap();
        match back.body {
            InputBody::Motion(mb) => {
                assert_eq!(mb.pointers[0].coords.get(axis::X), Some(100.0));
                assert_eq!(mb.pointers[0].coords.get(axis::Y), Some(200.0));
                assert_eq!(mb.pointers[0].coords.get(axis::PRESSURE), Some(0.5));
                assert_eq!(mb.pointers[0].coords.get(axis::SIZE), None);
                assert!(mb.x_cursor_position.is_nan());
            }
            _ => panic!(),
        }
    }

    #[test]
    fn small_messages_golden() {
        let f = InputMessage { seq: 3, body: InputBody::Finished { handled: true, consume_time: 0x10 } };
        assert_eq!(f.to_bytes(), vec![2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        let fo = InputMessage { seq: 4, body: InputBody::Focus { event_id: 6, has_focus: true } };
        assert_eq!(fo.to_bytes(), vec![3, 0, 0, 0, 4, 0, 0, 0, 6, 0, 0, 0, 1, 0, 0, 0]);
        let c = InputMessage { seq: 5, body: InputBody::Capture { event_id: 1, pointer_capture_enabled: true } };
        assert_eq!(c.to_bytes()[0], 4);
        assert_eq!(c.size(), 16);
        let d = InputMessage { seq: 6, body: InputBody::Drag { event_id: 2, x: 1.0, y: 2.0, is_exiting: false } };
        assert_eq!(d.size(), 24);
        assert_eq!(&d.to_bytes()[12..16], &1.0f32.to_le_bytes());
        let t = InputMessage { seq: 0, body: InputBody::Timeline { event_id: 8, gpu_completed_time: 5, present_time: 9 } };
        assert_eq!(t.size(), 32);
        let tm = InputMessage { seq: 9, body: InputBody::TouchMode { event_id: 3, is_in_touch_mode: true } };
        assert_eq!(tm.to_bytes(), vec![7, 0, 0, 0, 9, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0]);
        for m in [f, fo, c, d, t, tm] {
            assert_eq!(InputMessage::from_bytes(&m.to_bytes()).unwrap(), m);
        }
    }

    #[test]
    fn validation_matches_is_valid() {
        let ok = InputMessage { seq: 1, body: InputBody::Finished { handled: false, consume_time: 1 } }.to_bytes();
        assert_eq!(InputMessage::from_bytes(&ok[..ok.len() - 1]), Err(InputMessageError::BadSize));
        let mut bad_type = ok.clone();
        bad_type[0] = 99;
        assert_eq!(InputMessage::from_bytes(&bad_type), Err(InputMessageError::BadType));
        let t = InputMessage { seq: 0, body: InputBody::Timeline { event_id: 1, gpu_completed_time: 9, present_time: 9 } };
        assert_eq!(InputMessage::from_bytes(&t.to_bytes()), Err(InputMessageError::Invalid), "presentTime must be > gpuCompletedTime");
        // pointerCount 0 and 17 are invalid
        let mut m = InputMessage { seq: 1, body: InputBody::Motion(touch(2, 1.0, 1.0)) }.to_bytes();
        m[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(InputMessage::from_bytes(&m).is_err());
    }

    #[test]
    fn socket_roundtrip_and_status_codes() {
        let (server, client) = InputSocket::open_pair().unwrap();
        assert_eq!(client.receive_message().unwrap_err(), WOULD_BLOCK);
        assert_eq!(server.publish_key(0, key()), Err(BAD_VALUE), "seq 0 is refused (publishKeyEvent)");
        server.publish_key(1, key()).unwrap();
        server.publish_motion(2, touch(action::MOTION_DOWN, 5.0, 6.0)).unwrap();
        server.publish_focus(3, 11, true).unwrap();
        assert!(matches!(client.receive_message().unwrap().body, InputBody::Key(_)));
        let m = client.receive_message().unwrap();
        assert_eq!(m.seq, 2);
        assert!(matches!(client.receive_message().unwrap().body, InputBody::Focus { has_focus: true, .. }));
        // the client answers
        client.send_message(&InputMessage { seq: 2, body: InputBody::Finished { handled: true, consume_time: 5 } }).unwrap();
        let r = server.receive_message().unwrap();
        assert_eq!(r.body, InputBody::Finished { handled: true, consume_time: 5 });
        // closing one end: the other sees DEAD_OBJECT
        drop(client);
        assert_eq!(server.publish_focus(4, 1, false), Err(DEAD_OBJECT));
        assert_eq!(server.receive_message().unwrap_err(), DEAD_OBJECT);
    }

    #[test]
    fn channel_fills_up_and_reports_would_block() {
        let (server, _client) = InputSocket::open_pair().unwrap();
        let mut sent = 0;
        loop {
            match server.publish_motion(sent + 1, touch(action::MOTION_MOVE, 1.0, 1.0)) {
                Ok(()) => sent += 1,
                Err(e) => {
                    assert_eq!(e, WOULD_BLOCK);
                    break;
                }
            }
            assert!(sent < 10_000);
        }
        assert!(sent > 10, "a few dozen events fit in 32 KiB");
    }

    /// rbinput's transport is the authoritative implementation: both encoders must agree byte
    /// for byte (and each must decode the other's output) over pseudo-random messages.
    #[test]
    fn matches_rbinput_byte_for_byte() {
        use rbinput::event::{PointerCoords as RC, PointerProperties as RP};
        use rbinput::geom::Transform as RT;
        use rbinput::transport as rt;

        let mut st = 0x1234_5678_9abc_def0u64;
        let mut rnd = move || {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            st
        };
        for _ in 0..200 {
            let n = 1 + (rnd() % 16) as usize;
            let mut mine = Vec::new();
            let mut theirs = Vec::new();
            for i in 0..n {
                let k = 2 + (rnd() % 5) as usize;
                let mut axes: Vec<(u32, f32)> = vec![(0, (rnd() % 2000) as f32), (1, (rnd() % 3000) as f32)];
                for a in 2..2 + k as u32 {
                    if rnd() % 2 == 0 {
                        axes.push((a, (rnd() % 100) as f32 / 10.0));
                    }
                }
                let mut rc = RC::default();
                for (a, v) in &axes {
                    rc.set_axis_value(*a as i32, *v).unwrap();
                }
                theirs.push((RP { id: i as i32, tool_type: 1 }, rc));
                mine.push(Pointer { id: i as i32, tool_type: 1, coords: PointerCoords::from_axes(&axes) });
            }
            let seq = 1 + (rnd() % 1000) as u32;
            let tr = [1.0, 0.0, 0.0, 1.0, -((rnd() % 100) as f32), -((rnd() % 100) as f32)];
            let m = InputMessage {
                seq,
                body: InputBody::Motion(MotionBody {
                    event_id: rnd() as i32, event_time: rnd() as i64 >> 8, device_id: 3, source: 0x1002, display_id: 0,
                    hmac: [(rnd() & 0xff) as u8; 32], action: 2, action_button: 0, flags: 0, meta_state: 0,
                    button_state: 0, classification: 0, edge_flags: 0, down_time: 5, transform: tr, x_precision: 1.0,
                    y_precision: 1.0, x_cursor_position: f32::NAN, y_cursor_position: f32::NAN,
                    raw_transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], pointers: mine,
                }),
            };
            let b = m.to_bytes();
            let InputBody::Motion(mb) = &m.body else { unreachable!() };
            let r = rt::InputMessage {
                seq,
                body: rt::MessageBody::Motion(rt::MotionBody {
                    event_id: mb.event_id, event_time: mb.event_time, device_id: 3, source: 0x1002, display_id: 0,
                    hmac: mb.hmac, action: 2, action_button: 0, flags: 0, meta_state: 0, button_state: 0,
                    classification: 0, edge_flags: 0, down_time: 5,
                    transform: RT { dsdx: tr[0], dtdx: tr[1], dtdy: tr[2], dsdy: tr[3], tx: tr[4], ty: tr[5] },
                    x_precision: 1.0, y_precision: 1.0, x_cursor_position: f32::NAN, y_cursor_position: f32::NAN,
                    raw_transform: RT { dsdx: 1.0, dtdx: 0.0, dtdy: 0.0, dsdy: 1.0, tx: 0.0, ty: 0.0 },
                    pointers: theirs,
                }),
            };
            let theirs_b = r.encode().unwrap();
            if let Some(i) = (0..b.len().min(theirs_b.len())).find(|&i| b[i] != theirs_b[i]) {
                panic!("motion encoders disagree at byte {i} (len {} vs {}): mine {:?} theirs {:?}", b.len(), theirs_b.len(), &b[i.saturating_sub(4)..(i + 8).min(b.len())], &theirs_b[i.saturating_sub(4)..(i + 8).min(theirs_b.len())]);
            }
            assert_eq!(b.len(), theirs_b.len());
            assert_eq!(InputMessage::from_bytes(&b).unwrap().seq, seq);
        }
        // key / finished / focus / drag / timeline / touch mode
        let k = KeyBody { event_id: 7, event_time: 99, device_id: 4, source: 0x101, display_id: 0, hmac: [9; 32], action: 0, flags: 8, key_code: 29, scan_code: 30, meta_state: 1, repeat_count: 2, down_time: 98 };
        let rk = rt::KeyBody { event_id: 7, event_time: 99, device_id: 4, source: 0x101, display_id: 0, hmac: [9; 32], action: 0, flags: 8, key_code: 29, scan_code: 30, meta_state: 1, repeat_count: 2, down_time: 98 };
        assert_eq!(InputMessage { seq: 5, body: InputBody::Key(k) }.to_bytes(), rt::InputMessage { seq: 5, body: rt::MessageBody::Key(rk) }.encode().unwrap());
        assert_eq!(InputMessage { seq: 3, body: InputBody::Finished { handled: true, consume_time: 77 } }.to_bytes(), rt::InputMessage::finished(3, true, 77).encode().unwrap());
        assert_eq!(InputMessage { seq: 0, body: InputBody::Timeline { event_id: 8, gpu_completed_time: 5, present_time: 9 } }.to_bytes(), rt::InputMessage::timeline(8, [5, 9]).encode().unwrap());
    }
}
