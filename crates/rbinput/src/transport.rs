//! Bit-exact input transport: `InputMessage`, `InputChannel`, `InputPublisher` and a test
//! `InputConsumer` (include/input/InputTransport.h, libs/input/InputTransport.cpp,
//! libs/input/InputConsumer.cpp, libs/input/tests/StructLayout_test.cpp; Android 16 QPR2, 64-bit).
//!
//! The wire format is `Header { type: u32, seq: u32 }` followed by a union body. Messages are sent
//! as one `SOCK_SEQPACKET` datagram of exactly `InputMessage::size()` bytes (a MOTION message is
//! truncated to `pointerCount` pointers). Padding is zero ("getSanitizedCopy"): only meaningful
//! fields are copied into a zeroed buffer, and only the `count` packed axis values of each pointer
//! are written. This is the only module of the crate that does real I/O (fds, syscalls).
//!
//! The `layout` submodule mirrors the C++ structs with `#[repr(C)]` and static-asserts the sizes
//! and offsets from StructLayout_test.cpp; the encoder/decoder place fields at those offsets.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::consts::*;
use crate::event::*;
use crate::geom::Transform;

/// Opaque identity of an input connection: stands for the `sp<IBinder>` connection token
/// (`InputChannel::getConnectionToken`, a `BBinder` in C++; a binder node in the real server).
/// Both ends of a channel pair share it. The adapter maps it to its binder object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(pub u64);

/// `status_t` results of channel operations, restricted to those the C++ code distinguishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `WOULD_BLOCK`: channel full (send) or empty (receive).
    WouldBlock,
    /// `DEAD_OBJECT`: the peer closed the channel.
    DeadObject,
    /// `BAD_VALUE`: seq 0, bad pointer count, malformed message.
    BadValue,
    /// `-errno` of any other failure.
    Errno(i32),
    /// `UNKNOWN_ERROR`
    Unknown,
}

pub const HEADER_SIZE: usize = 8;
/// `sizeof(InputMessage)`: header + the largest body (MOTION with 16 pointers).
pub const MAX_MESSAGE_SIZE: usize = 2472;
/// `SOCKET_BUFFER_SIZE` (InputTransport.cpp): SO_SNDBUF / SO_RCVBUF of each end.
pub const SOCKET_BUFFER_SIZE: usize = 32 * 1024;
/// `GraphicsTimeline::SIZE`
pub const GRAPHICS_TIMELINE_SIZE: usize = 2;
pub const GPU_COMPLETED_TIME: usize = 0;
pub const PRESENT_TIME: usize = 1;

/// `#[repr(C)]` mirrors of the C++ structs. Used for the sizes/offsets (compile-time checked
/// against StructLayout_test.cpp) and as the single source of truth for field positions.
pub mod layout {
    use std::mem::{offset_of, size_of};

    #[repr(C)]
    pub struct HeaderRaw {
        pub typ: u32,
        pub seq: u32,
    }
    #[repr(C)]
    pub struct KeyRaw {
        pub event_id: i32,
        pub empty1: u32,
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
        pub empty2: u32,
        pub down_time: i64,
    }
    #[repr(C)]
    pub struct PointerPropertiesRaw {
        pub id: i32,
        pub tool_type: i32,
    }
    #[repr(C)]
    pub struct PointerCoordsRaw {
        pub bits: u64,
        pub values: [f32; 30],
        pub is_resampled: u8,
        pub empty: [u8; 7],
    }
    #[repr(C)]
    pub struct PointerRaw {
        pub properties: PointerPropertiesRaw,
        pub coords: PointerCoordsRaw,
    }
    #[repr(C)]
    pub struct MotionRaw {
        pub event_id: i32,
        pub pointer_count: u32,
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
        pub empty2: [u8; 3],
        pub edge_flags: i32,
        pub down_time: i64,
        pub dsdx: f32,
        pub dtdx: f32,
        pub dtdy: f32,
        pub dsdy: f32,
        pub tx: f32,
        pub ty: f32,
        pub x_precision: f32,
        pub y_precision: f32,
        pub x_cursor_position: f32,
        pub y_cursor_position: f32,
        pub dsdx_raw: f32,
        pub dtdx_raw: f32,
        pub dtdy_raw: f32,
        pub dsdy_raw: f32,
        pub tx_raw: f32,
        pub ty_raw: f32,
        pub pointers: [PointerRaw; 16],
    }
    #[repr(C)]
    pub struct FinishedRaw {
        pub handled: u8,
        pub empty: [u8; 7],
        pub consume_time: i64,
    }
    #[repr(C)]
    pub struct FocusRaw {
        pub event_id: i32,
        pub has_focus: u8,
        pub empty: [u8; 3],
    }
    #[repr(C)]
    pub struct CaptureRaw {
        pub event_id: i32,
        pub pointer_capture_enabled: u8,
        pub empty: [u8; 3],
    }
    #[repr(C)]
    pub struct DragRaw {
        pub event_id: i32,
        pub x: f32,
        pub y: f32,
        pub is_exiting: u8,
        pub empty: [u8; 3],
    }
    #[repr(C)]
    pub struct TimelineRaw {
        pub event_id: i32,
        pub empty: u32,
        pub graphics_timeline: [i64; 2],
    }
    #[repr(C)]
    pub struct TouchModeRaw {
        pub event_id: i32,
        pub is_in_touch_mode: u8,
        pub empty: [u8; 3],
    }

    // --- StructLayout_test.cpp, TestHeaderSize / TestInputMessageAlignment / TestBodySize ------
    const _: () = assert!(size_of::<HeaderRaw>() == 8);
    const _: () = assert!(offset_of!(HeaderRaw, seq) == 4);
    const _: () = assert!(size_of::<KeyRaw>() == 96);
    const _: () = assert!(offset_of!(KeyRaw, event_time) == 8);
    const _: () = assert!(offset_of!(KeyRaw, device_id) == 16);
    const _: () = assert!(offset_of!(KeyRaw, source) == 20);
    const _: () = assert!(offset_of!(KeyRaw, display_id) == 24);
    const _: () = assert!(offset_of!(KeyRaw, hmac) == 28);
    const _: () = assert!(offset_of!(KeyRaw, action) == 60);
    const _: () = assert!(offset_of!(KeyRaw, flags) == 64);
    const _: () = assert!(offset_of!(KeyRaw, key_code) == 68);
    const _: () = assert!(offset_of!(KeyRaw, scan_code) == 72);
    const _: () = assert!(offset_of!(KeyRaw, meta_state) == 76);
    const _: () = assert!(offset_of!(KeyRaw, repeat_count) == 80);
    const _: () = assert!(offset_of!(KeyRaw, down_time) == 88);
    const _: () = assert!(size_of::<PointerPropertiesRaw>() == 8);
    const _: () = assert!(size_of::<PointerCoordsRaw>() == 136);
    const _: () = assert!(size_of::<PointerRaw>() == 144);
    const _: () = assert!(offset_of!(MotionRaw, pointer_count) == 4);
    const _: () = assert!(offset_of!(MotionRaw, event_time) == 8);
    const _: () = assert!(offset_of!(MotionRaw, device_id) == 16);
    const _: () = assert!(offset_of!(MotionRaw, source) == 20);
    const _: () = assert!(offset_of!(MotionRaw, display_id) == 24);
    const _: () = assert!(offset_of!(MotionRaw, hmac) == 28);
    const _: () = assert!(offset_of!(MotionRaw, action) == 60);
    const _: () = assert!(offset_of!(MotionRaw, action_button) == 64);
    const _: () = assert!(offset_of!(MotionRaw, flags) == 68);
    const _: () = assert!(offset_of!(MotionRaw, meta_state) == 72);
    const _: () = assert!(offset_of!(MotionRaw, button_state) == 76);
    const _: () = assert!(offset_of!(MotionRaw, classification) == 80);
    const _: () = assert!(offset_of!(MotionRaw, empty2) == 81);
    const _: () = assert!(offset_of!(MotionRaw, edge_flags) == 84);
    const _: () = assert!(offset_of!(MotionRaw, down_time) == 88);
    const _: () = assert!(offset_of!(MotionRaw, dsdx) == 96);
    const _: () = assert!(offset_of!(MotionRaw, dtdx) == 100);
    const _: () = assert!(offset_of!(MotionRaw, dtdy) == 104);
    const _: () = assert!(offset_of!(MotionRaw, dsdy) == 108);
    const _: () = assert!(offset_of!(MotionRaw, tx) == 112);
    const _: () = assert!(offset_of!(MotionRaw, ty) == 116);
    const _: () = assert!(offset_of!(MotionRaw, x_precision) == 120);
    const _: () = assert!(offset_of!(MotionRaw, y_precision) == 124);
    const _: () = assert!(offset_of!(MotionRaw, x_cursor_position) == 128);
    const _: () = assert!(offset_of!(MotionRaw, y_cursor_position) == 132);
    const _: () = assert!(offset_of!(MotionRaw, dsdx_raw) == 136);
    const _: () = assert!(offset_of!(MotionRaw, dtdx_raw) == 140);
    const _: () = assert!(offset_of!(MotionRaw, dtdy_raw) == 144);
    const _: () = assert!(offset_of!(MotionRaw, dsdy_raw) == 148);
    const _: () = assert!(offset_of!(MotionRaw, tx_raw) == 152);
    const _: () = assert!(offset_of!(MotionRaw, ty_raw) == 156);
    const _: () = assert!(offset_of!(MotionRaw, pointers) == 160);
    const _: () = assert!(size_of::<MotionRaw>() == 160 + 144 * 16);
    const _: () = assert!(size_of::<MotionRaw>() == 2464);
    const _: () = assert!(size_of::<FinishedRaw>() == 16);
    const _: () = assert!(offset_of!(FinishedRaw, consume_time) == 8);
    const _: () = assert!(size_of::<FocusRaw>() == 8);
    const _: () = assert!(offset_of!(FocusRaw, has_focus) == 4);
    const _: () = assert!(size_of::<CaptureRaw>() == 8);
    const _: () = assert!(offset_of!(CaptureRaw, pointer_capture_enabled) == 4);
    const _: () = assert!(size_of::<DragRaw>() == 16);
    const _: () = assert!(offset_of!(DragRaw, x) == 4);
    const _: () = assert!(offset_of!(DragRaw, y) == 8);
    const _: () = assert!(offset_of!(DragRaw, is_exiting) == 12);
    const _: () = assert!(size_of::<TimelineRaw>() == 24);
    const _: () = assert!(offset_of!(TimelineRaw, graphics_timeline) == 8);
    const _: () = assert!(size_of::<TouchModeRaw>() == 8);
    const _: () = assert!(offset_of!(TouchModeRaw, is_in_touch_mode) == 4);
    // The whole message: header + body, 8-byte aligned body at offset 8.
    const _: () = assert!(HEADER_AND_BODY == 2472);
    const HEADER_AND_BODY: usize = size_of::<HeaderRaw>() + size_of::<MotionRaw>();
}

use layout::*;
use std::mem::offset_of;

/// `InputMessage::Type` values (the order is the wire value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MessageType {
    Key = 0,
    Motion = 1,
    Finished = 2,
    Focus = 3,
    Capture = 4,
    Drag = 5,
    Timeline = 6,
    TouchMode = 7,
}

impl MessageType {
    pub fn from_u32(v: u32) -> Option<MessageType> {
        Some(match v {
            0 => MessageType::Key,
            1 => MessageType::Motion,
            2 => MessageType::Finished,
            3 => MessageType::Focus,
            4 => MessageType::Capture,
            5 => MessageType::Drag,
            6 => MessageType::Timeline,
            7 => MessageType::TouchMode,
            _ => return None,
        })
    }
}

/// Body of a KEY message.
#[derive(Clone, Debug, PartialEq)]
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

/// Body of a MOTION message. `pointers` has 1..=16 entries.
#[derive(Clone, Debug, PartialEq)]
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
    pub edge_flags: i32,
    pub down_time: i64,
    /// window transform (display -> window): dsdx, dtdx, dtdy, dsdy, tx, ty
    pub transform: Transform,
    pub x_precision: f32,
    pub y_precision: f32,
    pub x_cursor_position: f32,
    pub y_cursor_position: f32,
    /// raw transform (display -> logical display)
    pub raw_transform: Transform,
    pub pointers: Vec<(PointerProperties, PointerCoords)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FinishedBody {
    pub handled: bool,
    pub consume_time: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct FocusBody {
    pub event_id: i32,
    pub has_focus: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureBody {
    pub event_id: i32,
    pub pointer_capture_enabled: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DragBody {
    pub event_id: i32,
    pub x: f32,
    pub y: f32,
    pub is_exiting: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineBody {
    pub event_id: i32,
    pub graphics_timeline: [i64; 2],
}
#[derive(Clone, Debug, PartialEq)]
pub struct TouchModeBody {
    pub event_id: i32,
    pub is_in_touch_mode: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MessageBody {
    Key(KeyBody),
    Motion(MotionBody),
    Finished(FinishedBody),
    Focus(FocusBody),
    Capture(CaptureBody),
    Drag(DragBody),
    Timeline(TimelineBody),
    TouchMode(TouchModeBody),
}

/// `InputMessage`: header `seq` + typed body.
#[derive(Clone, Debug, PartialEq)]
pub struct InputMessage {
    pub seq: u32,
    pub body: MessageBody,
}

/// Why a datagram is not a valid `InputMessage` (`InputMessage::isValid` false).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooShort(usize),
    BadType(u32),
    BadSize { expected: usize, actual: usize },
    BadPointerCount(u32),
    BadTimeline,
}

/// Size of the body of a MOTION message with `pointer_count` pointers
/// (`sizeof(Motion) - sizeof(Pointer) * MAX_POINTERS + sizeof(Pointer) * pointerCount`).
pub const fn motion_body_size(pointer_count: usize) -> usize {
    offset_of!(MotionRaw, pointers) + size_of_pointer() * pointer_count
}
const fn size_of_pointer() -> usize {
    std::mem::size_of::<PointerRaw>()
}
/// `InputMessage::size()` for a MOTION message with `pointer_count` pointers.
pub const fn motion_message_size(pointer_count: usize) -> usize {
    HEADER_SIZE + motion_body_size(pointer_count)
}

// ---- little helpers over a zeroed buffer --------------------------------------------------------
fn put_i32(b: &mut [u8], off: usize, v: i32) {
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}
fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}
fn put_i64(b: &mut [u8], off: usize, v: i64) {
    b[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}
fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}
fn put_f32(b: &mut [u8], off: usize, v: f32) {
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}
fn get_i32(b: &[u8], off: usize) -> i32 {
    i32::from_ne_bytes(b[off..off + 4].try_into().unwrap())
}
fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(b[off..off + 4].try_into().unwrap())
}
fn get_i64(b: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes(b[off..off + 8].try_into().unwrap())
}
fn get_u64(b: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes(b[off..off + 8].try_into().unwrap())
}
fn get_f32(b: &[u8], off: usize) -> f32 {
    f32::from_ne_bytes(b[off..off + 4].try_into().unwrap())
}

impl InputMessage {
    pub fn message_type(&self) -> MessageType {
        match &self.body {
            MessageBody::Key(_) => MessageType::Key,
            MessageBody::Motion(_) => MessageType::Motion,
            MessageBody::Finished(_) => MessageType::Finished,
            MessageBody::Focus(_) => MessageType::Focus,
            MessageBody::Capture(_) => MessageType::Capture,
            MessageBody::Drag(_) => MessageType::Drag,
            MessageBody::Timeline(_) => MessageType::Timeline,
            MessageBody::TouchMode(_) => MessageType::TouchMode,
        }
    }

    /// `InputMessage::size()`: the number of bytes this message occupies on the wire.
    pub fn size(&self) -> usize {
        HEADER_SIZE
            + match &self.body {
                MessageBody::Key(_) => std::mem::size_of::<KeyRaw>(),
                MessageBody::Motion(m) => motion_body_size(m.pointers.len()),
                MessageBody::Finished(_) => std::mem::size_of::<FinishedRaw>(),
                MessageBody::Focus(_) => std::mem::size_of::<FocusRaw>(),
                MessageBody::Capture(_) => std::mem::size_of::<CaptureRaw>(),
                MessageBody::Drag(_) => std::mem::size_of::<DragRaw>(),
                MessageBody::Timeline(_) => std::mem::size_of::<TimelineRaw>(),
                MessageBody::TouchMode(_) => std::mem::size_of::<TouchModeRaw>(),
            }
    }

    pub fn finished(seq: u32, handled: bool, consume_time: i64) -> InputMessage {
        InputMessage { seq, body: MessageBody::Finished(FinishedBody { handled, consume_time }) }
    }
    pub fn timeline(event_id: i32, graphics_timeline: [i64; 2]) -> InputMessage {
        InputMessage { seq: 0, body: MessageBody::Timeline(TimelineBody { event_id, graphics_timeline }) }
    }

    /// Serialize exactly as `InputChannel::sendMessage` does: zeroed buffer, meaningful fields at
    /// their offsets, length `size()`. Fails with `BadValue` for a MOTION whose pointer count is
    /// not 1..=16.
    pub fn encode(&self) -> Result<Vec<u8>, Status> {
        let mut b = vec![0u8; self.size()];
        put_u32(&mut b, offset_of!(HeaderRaw, typ), self.message_type() as u32);
        put_u32(&mut b, offset_of!(HeaderRaw, seq), self.seq);
        let o = HEADER_SIZE;
        match &self.body {
            MessageBody::Key(k) => {
                put_i32(&mut b, o + offset_of!(KeyRaw, event_id), k.event_id);
                put_i64(&mut b, o + offset_of!(KeyRaw, event_time), k.event_time);
                put_i32(&mut b, o + offset_of!(KeyRaw, device_id), k.device_id);
                put_i32(&mut b, o + offset_of!(KeyRaw, source), k.source);
                put_i32(&mut b, o + offset_of!(KeyRaw, display_id), k.display_id);
                let h = o + offset_of!(KeyRaw, hmac);
                b[h..h + 32].copy_from_slice(&k.hmac);
                put_i32(&mut b, o + offset_of!(KeyRaw, action), k.action);
                put_i32(&mut b, o + offset_of!(KeyRaw, flags), k.flags);
                put_i32(&mut b, o + offset_of!(KeyRaw, key_code), k.key_code);
                put_i32(&mut b, o + offset_of!(KeyRaw, scan_code), k.scan_code);
                put_i32(&mut b, o + offset_of!(KeyRaw, meta_state), k.meta_state);
                put_i32(&mut b, o + offset_of!(KeyRaw, repeat_count), k.repeat_count);
                put_i64(&mut b, o + offset_of!(KeyRaw, down_time), k.down_time);
            }
            MessageBody::Motion(m) => {
                let n = m.pointers.len();
                if n < 1 || n > MAX_POINTERS {
                    return Err(Status::BadValue);
                }
                put_i32(&mut b, o + offset_of!(MotionRaw, event_id), m.event_id);
                put_u32(&mut b, o + offset_of!(MotionRaw, pointer_count), n as u32);
                put_i64(&mut b, o + offset_of!(MotionRaw, event_time), m.event_time);
                put_i32(&mut b, o + offset_of!(MotionRaw, device_id), m.device_id);
                put_i32(&mut b, o + offset_of!(MotionRaw, source), m.source);
                put_i32(&mut b, o + offset_of!(MotionRaw, display_id), m.display_id);
                let h = o + offset_of!(MotionRaw, hmac);
                b[h..h + 32].copy_from_slice(&m.hmac);
                put_i32(&mut b, o + offset_of!(MotionRaw, action), m.action);
                put_i32(&mut b, o + offset_of!(MotionRaw, action_button), m.action_button);
                put_i32(&mut b, o + offset_of!(MotionRaw, flags), m.flags);
                put_i32(&mut b, o + offset_of!(MotionRaw, meta_state), m.meta_state);
                put_i32(&mut b, o + offset_of!(MotionRaw, button_state), m.button_state);
                b[o + offset_of!(MotionRaw, classification)] = m.classification;
                put_i32(&mut b, o + offset_of!(MotionRaw, edge_flags), m.edge_flags);
                put_i64(&mut b, o + offset_of!(MotionRaw, down_time), m.down_time);
                put_f32(&mut b, o + offset_of!(MotionRaw, dsdx), m.transform.dsdx);
                put_f32(&mut b, o + offset_of!(MotionRaw, dtdx), m.transform.dtdx);
                put_f32(&mut b, o + offset_of!(MotionRaw, dtdy), m.transform.dtdy);
                put_f32(&mut b, o + offset_of!(MotionRaw, dsdy), m.transform.dsdy);
                put_f32(&mut b, o + offset_of!(MotionRaw, tx), m.transform.tx);
                put_f32(&mut b, o + offset_of!(MotionRaw, ty), m.transform.ty);
                put_f32(&mut b, o + offset_of!(MotionRaw, x_precision), m.x_precision);
                put_f32(&mut b, o + offset_of!(MotionRaw, y_precision), m.y_precision);
                put_f32(&mut b, o + offset_of!(MotionRaw, x_cursor_position), m.x_cursor_position);
                put_f32(&mut b, o + offset_of!(MotionRaw, y_cursor_position), m.y_cursor_position);
                put_f32(&mut b, o + offset_of!(MotionRaw, dsdx_raw), m.raw_transform.dsdx);
                put_f32(&mut b, o + offset_of!(MotionRaw, dtdx_raw), m.raw_transform.dtdx);
                put_f32(&mut b, o + offset_of!(MotionRaw, dtdy_raw), m.raw_transform.dtdy);
                put_f32(&mut b, o + offset_of!(MotionRaw, dsdy_raw), m.raw_transform.dsdy);
                put_f32(&mut b, o + offset_of!(MotionRaw, tx_raw), m.raw_transform.tx);
                put_f32(&mut b, o + offset_of!(MotionRaw, ty_raw), m.raw_transform.ty);
                let ptr0 = o + offset_of!(MotionRaw, pointers);
                let psz = std::mem::size_of::<PointerRaw>();
                for (i, (p, c)) in m.pointers.iter().enumerate() {
                    let po = ptr0 + i * psz;
                    put_i32(&mut b, po + offset_of!(PointerRaw, properties) + offset_of!(PointerPropertiesRaw, id), p.id);
                    put_i32(
                        &mut b,
                        po + offset_of!(PointerRaw, properties) + offset_of!(PointerPropertiesRaw, tool_type),
                        p.tool_type,
                    );
                    let co = po + offset_of!(PointerRaw, coords);
                    put_u64(&mut b, co + offset_of!(PointerCoordsRaw, bits), c.bits);
                    // Only the `count` packed values are copied (getSanitizedCopy).
                    for (k, v) in c.values.iter().take(c.count()).enumerate() {
                        put_f32(&mut b, co + offset_of!(PointerCoordsRaw, values) + k * 4, *v);
                    }
                    b[co + offset_of!(PointerCoordsRaw, is_resampled)] = c.is_resampled as u8;
                }
            }
            MessageBody::Finished(f) => {
                b[o + offset_of!(FinishedRaw, handled)] = f.handled as u8;
                put_i64(&mut b, o + offset_of!(FinishedRaw, consume_time), f.consume_time);
            }
            MessageBody::Focus(f) => {
                put_i32(&mut b, o + offset_of!(FocusRaw, event_id), f.event_id);
                b[o + offset_of!(FocusRaw, has_focus)] = f.has_focus as u8;
            }
            MessageBody::Capture(c) => {
                put_i32(&mut b, o + offset_of!(CaptureRaw, event_id), c.event_id);
                b[o + offset_of!(CaptureRaw, pointer_capture_enabled)] = c.pointer_capture_enabled as u8;
            }
            MessageBody::Drag(d) => {
                put_i32(&mut b, o + offset_of!(DragRaw, event_id), d.event_id);
                put_f32(&mut b, o + offset_of!(DragRaw, x), d.x);
                put_f32(&mut b, o + offset_of!(DragRaw, y), d.y);
                b[o + offset_of!(DragRaw, is_exiting)] = d.is_exiting as u8;
            }
            MessageBody::Timeline(t) => {
                put_i32(&mut b, o + offset_of!(TimelineRaw, event_id), t.event_id);
                for (k, v) in t.graphics_timeline.iter().enumerate() {
                    put_i64(&mut b, o + offset_of!(TimelineRaw, graphics_timeline) + k * 8, *v);
                }
            }
            MessageBody::TouchMode(t) => {
                put_i32(&mut b, o + offset_of!(TouchModeRaw, event_id), t.event_id);
                b[o + offset_of!(TouchModeRaw, is_in_touch_mode)] = t.is_in_touch_mode as u8;
            }
        }
        Ok(b)
    }

    /// Parse one datagram, applying `InputMessage::isValid(actualSize)`.
    pub fn decode(b: &[u8]) -> Result<InputMessage, DecodeError> {
        if b.len() < HEADER_SIZE {
            return Err(DecodeError::TooShort(b.len()));
        }
        let typ = get_u32(b, offset_of!(HeaderRaw, typ));
        let seq = get_u32(b, offset_of!(HeaderRaw, seq));
        let mt = MessageType::from_u32(typ).ok_or(DecodeError::BadType(typ))?;
        let o = HEADER_SIZE;
        let check = |expected: usize| -> Result<(), DecodeError> {
            if b.len() != expected {
                Err(DecodeError::BadSize { expected, actual: b.len() })
            } else {
                Ok(())
            }
        };
        let body = match mt {
            MessageType::Key => {
                check(HEADER_SIZE + std::mem::size_of::<KeyRaw>())?;
                let mut hmac = [0u8; 32];
                hmac.copy_from_slice(&b[o + offset_of!(KeyRaw, hmac)..o + offset_of!(KeyRaw, hmac) + 32]);
                MessageBody::Key(KeyBody {
                    event_id: get_i32(b, o + offset_of!(KeyRaw, event_id)),
                    event_time: get_i64(b, o + offset_of!(KeyRaw, event_time)),
                    device_id: get_i32(b, o + offset_of!(KeyRaw, device_id)),
                    source: get_i32(b, o + offset_of!(KeyRaw, source)),
                    display_id: get_i32(b, o + offset_of!(KeyRaw, display_id)),
                    hmac,
                    action: get_i32(b, o + offset_of!(KeyRaw, action)),
                    flags: get_i32(b, o + offset_of!(KeyRaw, flags)),
                    key_code: get_i32(b, o + offset_of!(KeyRaw, key_code)),
                    scan_code: get_i32(b, o + offset_of!(KeyRaw, scan_code)),
                    meta_state: get_i32(b, o + offset_of!(KeyRaw, meta_state)),
                    repeat_count: get_i32(b, o + offset_of!(KeyRaw, repeat_count)),
                    down_time: get_i64(b, o + offset_of!(KeyRaw, down_time)),
                })
            }
            MessageType::Motion => {
                if b.len() < o + offset_of!(MotionRaw, pointer_count) + 4 {
                    return Err(DecodeError::TooShort(b.len()));
                }
                let n = get_u32(b, o + offset_of!(MotionRaw, pointer_count));
                if n < 1 || n as usize > MAX_POINTERS {
                    return Err(DecodeError::BadPointerCount(n));
                }
                check(motion_message_size(n as usize))?;
                let mut hmac = [0u8; 32];
                hmac.copy_from_slice(&b[o + offset_of!(MotionRaw, hmac)..o + offset_of!(MotionRaw, hmac) + 32]);
                let f = |off: usize| get_f32(b, o + off);
                let transform = Transform {
                    dsdx: f(offset_of!(MotionRaw, dsdx)),
                    dtdx: f(offset_of!(MotionRaw, dtdx)),
                    dtdy: f(offset_of!(MotionRaw, dtdy)),
                    dsdy: f(offset_of!(MotionRaw, dsdy)),
                    tx: f(offset_of!(MotionRaw, tx)),
                    ty: f(offset_of!(MotionRaw, ty)),
                };
                let raw_transform = Transform {
                    dsdx: f(offset_of!(MotionRaw, dsdx_raw)),
                    dtdx: f(offset_of!(MotionRaw, dtdx_raw)),
                    dtdy: f(offset_of!(MotionRaw, dtdy_raw)),
                    dsdy: f(offset_of!(MotionRaw, dsdy_raw)),
                    tx: f(offset_of!(MotionRaw, tx_raw)),
                    ty: f(offset_of!(MotionRaw, ty_raw)),
                };
                let ptr0 = o + offset_of!(MotionRaw, pointers);
                let psz = std::mem::size_of::<PointerRaw>();
                let mut pointers = Vec::with_capacity(n as usize);
                for i in 0..n as usize {
                    let po = ptr0 + i * psz;
                    let props = PointerProperties {
                        id: get_i32(b, po + offset_of!(PointerRaw, properties) + offset_of!(PointerPropertiesRaw, id)),
                        tool_type: get_i32(
                            b,
                            po + offset_of!(PointerRaw, properties) + offset_of!(PointerPropertiesRaw, tool_type),
                        ),
                    };
                    let co = po + offset_of!(PointerRaw, coords);
                    let bits = get_u64(b, co + offset_of!(PointerCoordsRaw, bits));
                    let mut c = PointerCoords { bits, values: [0.0; MAX_AXES], is_resampled: false };
                    // C++ memcpy()s popcount(bits) values; more than 30 would overflow the array:
                    // treat as malformed.
                    let count = bits.count_ones() as usize;
                    if count > MAX_AXES {
                        return Err(DecodeError::BadSize { expected: MAX_AXES, actual: count });
                    }
                    for k in 0..count {
                        c.values[k] = get_f32(b, co + offset_of!(PointerCoordsRaw, values) + k * 4);
                    }
                    c.is_resampled = b[co + offset_of!(PointerCoordsRaw, is_resampled)] != 0;
                    pointers.push((props, c));
                }
                MessageBody::Motion(MotionBody {
                    event_id: get_i32(b, o + offset_of!(MotionRaw, event_id)),
                    event_time: get_i64(b, o + offset_of!(MotionRaw, event_time)),
                    device_id: get_i32(b, o + offset_of!(MotionRaw, device_id)),
                    source: get_i32(b, o + offset_of!(MotionRaw, source)),
                    display_id: get_i32(b, o + offset_of!(MotionRaw, display_id)),
                    hmac,
                    action: get_i32(b, o + offset_of!(MotionRaw, action)),
                    action_button: get_i32(b, o + offset_of!(MotionRaw, action_button)),
                    flags: get_i32(b, o + offset_of!(MotionRaw, flags)),
                    meta_state: get_i32(b, o + offset_of!(MotionRaw, meta_state)),
                    button_state: get_i32(b, o + offset_of!(MotionRaw, button_state)),
                    classification: b[o + offset_of!(MotionRaw, classification)],
                    edge_flags: get_i32(b, o + offset_of!(MotionRaw, edge_flags)),
                    down_time: get_i64(b, o + offset_of!(MotionRaw, down_time)),
                    transform,
                    x_precision: f(offset_of!(MotionRaw, x_precision)),
                    y_precision: f(offset_of!(MotionRaw, y_precision)),
                    x_cursor_position: f(offset_of!(MotionRaw, x_cursor_position)),
                    y_cursor_position: f(offset_of!(MotionRaw, y_cursor_position)),
                    raw_transform,
                    pointers,
                })
            }
            MessageType::Finished => {
                check(HEADER_SIZE + std::mem::size_of::<FinishedRaw>())?;
                MessageBody::Finished(FinishedBody {
                    handled: b[o + offset_of!(FinishedRaw, handled)] != 0,
                    consume_time: get_i64(b, o + offset_of!(FinishedRaw, consume_time)),
                })
            }
            MessageType::Focus => {
                check(HEADER_SIZE + std::mem::size_of::<FocusRaw>())?;
                MessageBody::Focus(FocusBody {
                    event_id: get_i32(b, o + offset_of!(FocusRaw, event_id)),
                    has_focus: b[o + offset_of!(FocusRaw, has_focus)] != 0,
                })
            }
            MessageType::Capture => {
                check(HEADER_SIZE + std::mem::size_of::<CaptureRaw>())?;
                MessageBody::Capture(CaptureBody {
                    event_id: get_i32(b, o + offset_of!(CaptureRaw, event_id)),
                    pointer_capture_enabled: b[o + offset_of!(CaptureRaw, pointer_capture_enabled)] != 0,
                })
            }
            MessageType::Drag => {
                check(HEADER_SIZE + std::mem::size_of::<DragRaw>())?;
                MessageBody::Drag(DragBody {
                    event_id: get_i32(b, o + offset_of!(DragRaw, event_id)),
                    x: get_f32(b, o + offset_of!(DragRaw, x)),
                    y: get_f32(b, o + offset_of!(DragRaw, y)),
                    is_exiting: b[o + offset_of!(DragRaw, is_exiting)] != 0,
                })
            }
            MessageType::Timeline => {
                check(HEADER_SIZE + std::mem::size_of::<TimelineRaw>())?;
                let gt = [
                    get_i64(b, o + offset_of!(TimelineRaw, graphics_timeline)),
                    get_i64(b, o + offset_of!(TimelineRaw, graphics_timeline) + 8),
                ];
                // isValid: presentTime > gpuCompletedTime
                if gt[PRESENT_TIME] <= gt[GPU_COMPLETED_TIME] {
                    return Err(DecodeError::BadTimeline);
                }
                MessageBody::Timeline(TimelineBody {
                    event_id: get_i32(b, o + offset_of!(TimelineRaw, event_id)),
                    graphics_timeline: gt,
                })
            }
            MessageType::TouchMode => {
                check(HEADER_SIZE + std::mem::size_of::<TouchModeRaw>())?;
                MessageBody::TouchMode(TouchModeBody {
                    event_id: get_i32(b, o + offset_of!(TouchModeRaw, event_id)),
                    is_in_touch_mode: b[o + offset_of!(TouchModeRaw, is_in_touch_mode)] != 0,
                })
            }
        };
        Ok(InputMessage { seq, body })
    }
}

// ---- InputChannel ---------------------------------------------------------------------------------

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// One end of an input channel: a non-blocking `SOCK_SEQPACKET` unix socket, a name, and the
/// connection token shared by both ends of the pair.
#[derive(Debug)]
pub struct InputChannel {
    name: String,
    fd: OwnedFd,
    token: Option<Token>,
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn map_send_errno(e: i32) -> Status {
    if e == libc::EAGAIN || e == libc::EWOULDBLOCK {
        Status::WouldBlock
    } else if e == libc::EPIPE || e == libc::ENOTCONN || e == libc::ECONNREFUSED || e == libc::ECONNRESET {
        Status::DeadObject
    } else {
        Status::Errno(-e)
    }
}

/// `CLOCK_MONOTONIC` in nanoseconds (`systemTime(SYSTEM_TIME_MONOTONIC)`).
pub fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes into the valid timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

impl InputChannel {
    /// `InputChannel::create(name, fd, token)`: takes ownership of `fd` and makes it non-blocking.
    pub fn from_fd(name: &str, fd: OwnedFd, token: Option<Token>) -> Result<InputChannel, Status> {
        // SAFETY: fcntl on an fd we own.
        let r = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        if r != 0 {
            return Err(Status::Errno(-errno()));
        }
        Ok(InputChannel { name: name.to_string(), fd, token })
    }

    /// `InputChannel::openInputChannelPair`: returns `(server, client)`. Both ends are equivalent
    /// and share a fresh token (a process-unique counter; the real server substitutes the binder
    /// node id with `open_input_channel_pair_with_token`).
    pub fn open_pair(name: &str) -> Result<(InputChannel, InputChannel), Status> {
        Self::open_pair_with_token(name, Some(Token(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed))))
    }

    /// As `open_pair` but with a caller-supplied token (`None` = no token).
    pub fn open_pair_with_token(name: &str, token: Option<Token>) -> Result<(InputChannel, InputChannel), Status> {
        let mut sv = [0i32; 2];
        // SAFETY: `sv` is a valid 2-int array for socketpair to fill.
        let r = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
                sv.as_mut_ptr(),
            )
        };
        if r != 0 {
            return Err(Status::Errno(-errno()));
        }
        // SAFETY: socketpair returned two fresh fds that nothing else owns.
        let (a, b) = unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };
        let size: libc::c_int = SOCKET_BUFFER_SIZE as libc::c_int;
        for fd in [&a, &b] {
            for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                // SAFETY: setsockopt with a pointer to a live c_int of the right size.
                unsafe {
                    libc::setsockopt(
                        fd.as_raw_fd(),
                        libc::SOL_SOCKET,
                        opt,
                        &size as *const _ as *const libc::c_void,
                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                    );
                }
            }
        }
        Ok((
            InputChannel { name: name.to_string(), fd: a, token },
            InputChannel { name: name.to_string(), fd: b, token },
        ))
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
    pub fn token(&self) -> Option<Token> {
        self.token
    }
    /// Consume the channel, returning its fd (e.g. to put into an `InputChannel` parcel).
    pub fn into_fd(self) -> OwnedFd {
        self.fd
    }
    /// `InputChannel::dup`: a new object with a duplicate of the fd (close-on-exec).
    pub fn dup(&self) -> Result<InputChannel, Status> {
        // SAFETY: F_DUPFD_CLOEXEC on an fd we own returns a new fd (or -1).
        let n = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if n < 0 {
            return Err(Status::Errno(-errno()));
        }
        // SAFETY: n is a freshly duplicated fd.
        let fd = unsafe { OwnedFd::from_raw_fd(n) };
        InputChannel::from_fd(&self.name, fd, self.token)
    }

    /// `InputChannel::sendMessage`: one datagram of `msg.size()` bytes, never blocking.
    pub fn send_message(&self, msg: &InputMessage) -> Result<(), Status> {
        let bytes = msg.encode()?;
        loop {
            // SAFETY: bytes is a live buffer of bytes.len() bytes.
            let n = unsafe {
                libc::send(
                    self.fd.as_raw_fd(),
                    bytes.as_ptr() as *const libc::c_void,
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                let e = errno();
                if e == libc::EINTR {
                    continue;
                }
                return Err(map_send_errno(e));
            }
            if n as usize != bytes.len() {
                return Err(Status::DeadObject);
            }
            return Ok(());
        }
    }

    /// `InputChannel::receiveMessage`.
    pub fn receive_message(&self) -> Result<InputMessage, Status> {
        let mut buf = [0u8; MAX_MESSAGE_SIZE];
        loop {
            // SAFETY: buf is a live writable buffer of MAX_MESSAGE_SIZE bytes.
            let n = unsafe {
                libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), libc::MSG_DONTWAIT)
            };
            if n < 0 {
                let e = errno();
                if e == libc::EINTR {
                    continue;
                }
                return Err(map_send_errno(e));
            }
            if n == 0 {
                return Err(Status::DeadObject);
            }
            return InputMessage::decode(&buf[..n as usize]).map_err(|_| Status::BadValue);
        }
    }

    /// `InputChannel::probablyHasInput` (poll with zero timeout).
    pub fn probably_has_input(&self) -> bool {
        let mut p = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: p is a valid pollfd and we pass nfds = 1.
        let r = unsafe { libc::poll(&mut p, 1, 0) };
        r > 0 && (p.revents & libc::POLLIN) != 0
    }

    /// `InputChannel::waitForMessage`: poll up to `timeout_ms`.
    pub fn wait_for_message(&self, timeout_ms: i32) {
        let mut p = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: p is a valid pollfd and we pass nfds = 1.
        unsafe { libc::poll(&mut p, 1, timeout_ms) };
    }
}

// ---- InputPublisher -------------------------------------------------------------------------------

/// A signal from the consumer to the publisher (`InputPublisher::ConsumerResponse`).
#[derive(Clone, Debug, PartialEq)]
pub enum ConsumerResponse {
    Finished { seq: u32, handled: bool, consume_time: i64 },
    Timeline { input_event_id: i32, graphics_timeline: [i64; 2] },
}

/// Publishes input events to an input channel (`InputPublisher`).
#[derive(Debug)]
pub struct InputPublisher {
    channel: InputChannel,
}

impl InputPublisher {
    pub fn new(channel: InputChannel) -> InputPublisher {
        InputPublisher { channel }
    }
    pub fn channel(&self) -> &InputChannel {
        &self.channel
    }
    pub fn into_channel(self) -> InputChannel {
        self.channel
    }
    /// `publishKeyEvent`: BAD_VALUE if seq is 0.
    pub fn publish_key(&self, seq: u32, body: KeyBody) -> Result<(), Status> {
        if seq == 0 {
            return Err(Status::BadValue);
        }
        self.channel.send_message(&InputMessage { seq, body: MessageBody::Key(body) })
    }
    /// `publishMotionEvent`: BAD_VALUE if seq is 0 or the pointer count is not 1..=16.
    pub fn publish_motion(&self, seq: u32, body: MotionBody) -> Result<(), Status> {
        if seq == 0 || body.pointers.is_empty() || body.pointers.len() > MAX_POINTERS {
            return Err(Status::BadValue);
        }
        self.channel.send_message(&InputMessage { seq, body: MessageBody::Motion(body) })
    }
    pub fn publish_focus(&self, seq: u32, event_id: i32, has_focus: bool) -> Result<(), Status> {
        self.channel
            .send_message(&InputMessage { seq, body: MessageBody::Focus(FocusBody { event_id, has_focus }) })
    }
    pub fn publish_capture(&self, seq: u32, event_id: i32, pointer_capture_enabled: bool) -> Result<(), Status> {
        self.channel.send_message(&InputMessage {
            seq,
            body: MessageBody::Capture(CaptureBody { event_id, pointer_capture_enabled }),
        })
    }
    pub fn publish_drag(&self, seq: u32, event_id: i32, x: f32, y: f32, is_exiting: bool) -> Result<(), Status> {
        self.channel
            .send_message(&InputMessage { seq, body: MessageBody::Drag(DragBody { event_id, x, y, is_exiting }) })
    }
    pub fn publish_touch_mode(&self, seq: u32, event_id: i32, is_in_touch_mode: bool) -> Result<(), Status> {
        self.channel.send_message(&InputMessage {
            seq,
            body: MessageBody::TouchMode(TouchModeBody { event_id, is_in_touch_mode }),
        })
    }
    /// `receiveConsumerResponse`: a FINISHED or TIMELINE; any other type is `UNKNOWN_ERROR`.
    pub fn receive_consumer_response(&self) -> Result<ConsumerResponse, Status> {
        let msg = self.channel.receive_message()?;
        match msg.body {
            MessageBody::Finished(f) => {
                Ok(ConsumerResponse::Finished { seq: msg.seq, handled: f.handled, consume_time: f.consume_time })
            }
            MessageBody::Timeline(t) => {
                Ok(ConsumerResponse::Timeline { input_event_id: t.event_id, graphics_timeline: t.graphics_timeline })
            }
            _ => Err(Status::Unknown),
        }
    }
}

// ---- helpers used by the dispatcher to build bodies ------------------------------------------------

impl KeyBody {
    pub fn from_event(e: &KeyEvent, hmac: [u8; 32]) -> KeyBody {
        KeyBody {
            event_id: e.id,
            event_time: e.event_time,
            device_id: e.device_id,
            source: e.source as i32,
            display_id: e.display_id,
            hmac,
            action: e.action,
            flags: e.flags,
            key_code: e.key_code,
            scan_code: e.scan_code,
            meta_state: e.meta_state,
            repeat_count: e.repeat_count,
            down_time: e.down_time,
        }
    }
}

impl MotionBody {
    pub fn from_event(e: &MotionEvent) -> MotionBody {
        MotionBody {
            event_id: e.id,
            event_time: e.event_time,
            device_id: e.device_id,
            source: e.source as i32,
            display_id: e.display_id,
            hmac: e.hmac,
            action: e.action,
            action_button: e.action_button,
            flags: e.flags,
            meta_state: e.meta_state,
            button_state: e.button_state,
            classification: e.classification,
            edge_flags: e.edge_flags,
            down_time: e.down_time,
            transform: e.transform,
            x_precision: e.x_precision,
            y_precision: e.y_precision,
            x_cursor_position: e.x_cursor_position,
            y_cursor_position: e.y_cursor_position,
            raw_transform: e.raw_transform,
            pointers: e.pointers.iter().copied().zip(e.coords.iter().copied()).collect(),
        }
    }

    pub fn to_event(&self) -> MotionEvent {
        MotionEvent {
            id: self.event_id,
            device_id: self.device_id,
            source: self.source as u32,
            display_id: self.display_id,
            action: self.action,
            action_button: self.action_button,
            flags: self.flags,
            meta_state: self.meta_state,
            button_state: self.button_state,
            classification: self.classification,
            edge_flags: self.edge_flags,
            x_precision: self.x_precision,
            y_precision: self.y_precision,
            x_cursor_position: self.x_cursor_position,
            y_cursor_position: self.y_cursor_position,
            down_time: self.down_time,
            event_time: self.event_time,
            pointers: self.pointers.iter().map(|p| p.0).collect(),
            coords: self.pointers.iter().map(|p| p.1).collect(),
            transform: self.transform,
            raw_transform: self.raw_transform,
            hmac: self.hmac,
        }
    }
}

impl KeyBody {
    pub fn to_event(&self) -> KeyEvent {
        KeyEvent {
            id: self.event_id,
            device_id: self.device_id,
            source: self.source as u32,
            display_id: self.display_id,
            action: self.action,
            flags: self.flags,
            key_code: self.key_code,
            scan_code: self.scan_code,
            meta_state: self.meta_state,
            repeat_count: self.repeat_count,
            down_time: self.down_time,
            event_time: self.event_time,
        }
    }
}

// ---- InputConsumer (the app side, for tests) -------------------------------------------------------

/// One historical sample of a batched motion event.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionSample {
    pub event_time: i64,
    pub coords: Vec<PointerCoords>,
}

/// What `InputConsumer::consume` hands to the app (`InputEvent` + the seq to finish).
#[derive(Clone, Debug, PartialEq)]
pub enum ConsumedEvent {
    Key { seq: u32, event: KeyEvent },
    /// `event` holds the newest sample; `history` the older batched ones, oldest first.
    Motion { seq: u32, event: MotionEvent, history: Vec<MotionSample> },
    Focus { seq: u32, event_id: i32, has_focus: bool },
    Capture { seq: u32, event_id: i32, pointer_capture_enabled: bool },
    Drag { seq: u32, event_id: i32, x: f32, y: f32, is_exiting: bool },
    TouchMode { seq: u32, event_id: i32, is_in_touch_mode: bool },
}

impl ConsumedEvent {
    pub fn seq(&self) -> u32 {
        match self {
            ConsumedEvent::Key { seq, .. }
            | ConsumedEvent::Motion { seq, .. }
            | ConsumedEvent::Focus { seq, .. }
            | ConsumedEvent::Capture { seq, .. }
            | ConsumedEvent::Drag { seq, .. }
            | ConsumedEvent::TouchMode { seq, .. } => *seq,
        }
    }
}

struct Batch {
    samples: Vec<InputMessage>,
}

/// The receiving end, modelled on `InputConsumer` (libs/input/InputConsumer.cpp) without
/// resampling: consecutive MOVE / HOVER_MOVE messages of one device+source whose pointer set
/// (count, ids, tool types), action and display are identical are batched into one event with
/// history (`canAddSample`); any other message flushes the batch first (the new message is
/// deferred). A CANCEL for a batched device finishes the batched samples unhandled without
/// delivering them. `send_finished_signal(seq)` also finishes the seqs chained into that event.
pub struct InputConsumer {
    channel: InputChannel,
    batches: Vec<Batch>,
    deferred: Option<InputMessage>,
    /// last seq of a batched event -> earlier seqs folded into it
    seq_chains: Vec<(u32, Vec<u32>)>,
}

impl InputConsumer {
    pub fn new(channel: InputChannel) -> InputConsumer {
        InputConsumer { channel, batches: Vec::new(), deferred: None, seq_chains: Vec::new() }
    }
    pub fn channel(&self) -> &InputChannel {
        &self.channel
    }

    fn can_add_sample(batch: &Batch, msg: &MotionBody) -> bool {
        let MessageBody::Motion(head) = &batch.samples[0].body else { return false };
        head.pointers.len() == msg.pointers.len()
            && head.action == msg.action
            && head.display_id == msg.display_id
            && head.pointers.iter().zip(msg.pointers.iter()).all(|(a, b)| a.0 == b.0)
    }

    fn find_batch(&self, device: i32, source: i32) -> Option<usize> {
        self.batches.iter().position(|b| match &b.samples[0].body {
            MessageBody::Motion(m) => m.device_id == device && m.source == source,
            _ => false,
        })
    }

    fn consume_batch(&mut self, index: usize) -> ConsumedEvent {
        let batch = self.batches.remove(index);
        let mut history = Vec::new();
        let mut chain = Vec::new();
        let last = batch.samples.len() - 1;
        let mut last_body = None;
        let mut last_seq = 0;
        for (i, m) in batch.samples.into_iter().enumerate() {
            let MessageBody::Motion(body) = m.body else { unreachable!() };
            if i == last {
                last_seq = m.seq;
                last_body = Some(body);
            } else {
                chain.push(m.seq);
                history.push(MotionSample {
                    event_time: body.event_time,
                    coords: body.pointers.iter().map(|p| p.1).collect(),
                });
            }
        }
        if !chain.is_empty() {
            self.seq_chains.push((last_seq, chain));
        }
        ConsumedEvent::Motion { seq: last_seq, event: last_body.unwrap().to_event(), history }
    }

    /// `InputConsumer::consume`. `consume_batches`: also deliver pending batches when the socket
    /// is drained (what happens at frame time); with `false` they stay pending and the call
    /// returns `WouldBlock`.
    pub fn consume(&mut self, consume_batches: bool) -> Result<ConsumedEvent, Status> {
        loop {
            let msg = if let Some(m) = self.deferred.take() {
                m
            } else {
                match self.channel.receive_message() {
                    Ok(m) => m,
                    Err(Status::WouldBlock) => {
                        if consume_batches && !self.batches.is_empty() {
                            return Ok(self.consume_batch(0));
                        }
                        return Err(Status::WouldBlock);
                    }
                    Err(e) => {
                        if !self.batches.is_empty() && e != Status::BadValue {
                            return Ok(self.consume_batch(0));
                        }
                        return Err(e);
                    }
                }
            };
            let seq = msg.seq;
            match msg.body {
                MessageBody::Key(k) => return Ok(ConsumedEvent::Key { seq, event: k.to_event() }),
                MessageBody::Motion(m) => {
                    let bi = self.find_batch(m.device_id, m.source);
                    if let Some(bi) = bi {
                        if Self::can_add_sample(&self.batches[bi], &m) {
                            self.batches[bi].samples.push(InputMessage { seq, body: MessageBody::Motion(m) });
                            continue;
                        } else if is_pointer_source(m.source as u32) && m.action == AMOTION_EVENT_ACTION_CANCEL {
                            // No need to process events that are going to be canceled anyway.
                            let batch = self.batches.remove(bi);
                            for s in batch.samples {
                                let _ = self.send_unchained_finished(s.seq, false);
                            }
                            // fall through: deliver the CANCEL itself
                        } else {
                            // Flush the batch and defer the new message.
                            self.deferred = Some(InputMessage { seq, body: MessageBody::Motion(m) });
                            return Ok(self.consume_batch(bi));
                        }
                    }
                    if m.action == AMOTION_EVENT_ACTION_MOVE || m.action == AMOTION_EVENT_ACTION_HOVER_MOVE {
                        self.batches.push(Batch { samples: vec![InputMessage { seq, body: MessageBody::Motion(m) }] });
                        continue;
                    }
                    return Ok(ConsumedEvent::Motion { seq, event: m.to_event(), history: Vec::new() });
                }
                MessageBody::Focus(f) => {
                    return Ok(ConsumedEvent::Focus { seq, event_id: f.event_id, has_focus: f.has_focus })
                }
                MessageBody::Capture(c) => {
                    return Ok(ConsumedEvent::Capture {
                        seq,
                        event_id: c.event_id,
                        pointer_capture_enabled: c.pointer_capture_enabled,
                    })
                }
                MessageBody::Drag(d) => {
                    return Ok(ConsumedEvent::Drag { seq, event_id: d.event_id, x: d.x, y: d.y, is_exiting: d.is_exiting })
                }
                MessageBody::TouchMode(t) => {
                    return Ok(ConsumedEvent::TouchMode {
                        seq,
                        event_id: t.event_id,
                        is_in_touch_mode: t.is_in_touch_mode,
                    })
                }
                MessageBody::Finished(_) | MessageBody::Timeline(_) => return Err(Status::BadValue),
            }
        }
    }

    fn send_unchained_finished(&self, seq: u32, handled: bool) -> Result<(), Status> {
        self.channel.send_message(&InputMessage::finished(seq, handled, monotonic_ns()))
    }

    /// `InputConsumer::sendFinishedSignal`: finishes the chained earlier seqs, then `seq`.
    pub fn send_finished_signal(&mut self, seq: u32, handled: bool) -> Result<(), Status> {
        if seq == 0 {
            return Err(Status::BadValue);
        }
        if let Some(pos) = self.seq_chains.iter().position(|(s, _)| *s == seq) {
            let (_, chain) = self.seq_chains.remove(pos);
            for s in chain {
                self.send_unchained_finished(s, handled)?;
            }
        }
        self.send_unchained_finished(seq, handled)
    }

    /// `InputConsumer::sendTimeline`
    pub fn send_timeline(&self, input_event_id: i32, graphics_timeline: [i64; 2]) -> Result<(), Status> {
        self.channel.send_message(&InputMessage::timeline(input_event_id, graphics_timeline))
    }

    pub fn has_pending_batch(&self) -> bool {
        !self.batches.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_body() -> KeyBody {
        KeyBody {
            event_id: 0x11223344,
            event_time: 0x0102030405060708,
            device_id: 7,
            source: AINPUT_SOURCE_KEYBOARD as i32,
            display_id: 0,
            hmac: [0xab; 32],
            action: 0,
            flags: 0x8,
            key_code: 29,
            scan_code: 30,
            meta_state: 1,
            repeat_count: 2,
            down_time: 0x1112131415161718,
        }
    }

    fn motion_body(n: usize) -> MotionBody {
        MotionBody {
            event_id: 5,
            event_time: 1000,
            device_id: 3,
            source: AINPUT_SOURCE_TOUCHSCREEN as i32,
            display_id: 0,
            hmac: [0; 32],
            action: AMOTION_EVENT_ACTION_MOVE,
            action_button: 0,
            flags: 0,
            meta_state: 0,
            button_state: 0,
            classification: 0,
            edge_flags: 0,
            down_time: 900,
            transform: Transform::new(1.0, 0.0, 0.0, 1.0, -10.0, -20.0),
            x_precision: 1.0,
            y_precision: 1.0,
            x_cursor_position: f32::NAN,
            y_cursor_position: f32::NAN,
            raw_transform: Transform::IDENTITY,
            pointers: (0..n)
                .map(|i| (PointerProperties::finger(i as i32), PointerCoords::xy(10.0 + i as f32, 20.0)))
                .collect(),
        }
    }

    #[test]
    fn sizes_match_struct_layout_test() {
        assert_eq!(HEADER_SIZE + std::mem::size_of::<KeyRaw>(), 104);
        assert_eq!(motion_message_size(1), 8 + 160 + 144);
        assert_eq!(motion_message_size(16), 2472);
        assert_eq!(MAX_MESSAGE_SIZE, 2472);
        let m = InputMessage { seq: 1, body: MessageBody::Motion(motion_body(3)) };
        assert_eq!(m.size(), 8 + 160 + 3 * 144);
        assert_eq!(m.encode().unwrap().len(), m.size());
        assert_eq!(InputMessage::finished(1, true, 0).size(), 24);
        assert_eq!(InputMessage { seq: 1, body: MessageBody::Focus(FocusBody { event_id: 1, has_focus: true }) }.size(), 16);
        assert_eq!(InputMessage::timeline(1, [1, 2]).size(), 32);
        assert_eq!(
            InputMessage { seq: 1, body: MessageBody::Drag(DragBody { event_id: 1, x: 0.0, y: 0.0, is_exiting: false }) }.size(),
            24
        );
    }

    /// Golden bytes for a KEY message derived by hand from InputTransport.h (offsets in comments
    /// are body offsets + 8).
    #[test]
    fn key_golden_bytes() {
        let m = InputMessage { seq: 0x0a0b0c0d, body: MessageBody::Key(key_body()) };
        let b = m.encode().unwrap();
        assert_eq!(b.len(), 104);
        let mut expect = vec![0u8; 104];
        expect[0..4].copy_from_slice(&0u32.to_ne_bytes()); // type KEY
        expect[4..8].copy_from_slice(&0x0a0b0c0du32.to_ne_bytes()); // seq
        expect[8..12].copy_from_slice(&0x11223344i32.to_ne_bytes()); // eventId @0
        // empty1 @4 stays zero
        expect[16..24].copy_from_slice(&0x0102030405060708i64.to_ne_bytes()); // eventTime @8
        expect[24..28].copy_from_slice(&7i32.to_ne_bytes()); // deviceId @16
        expect[28..32].copy_from_slice(&(AINPUT_SOURCE_KEYBOARD as i32).to_ne_bytes()); // source @20
        expect[32..36].copy_from_slice(&0i32.to_ne_bytes()); // displayId @24
        expect[36..68].copy_from_slice(&[0xab; 32]); // hmac @28
        expect[68..72].copy_from_slice(&0i32.to_ne_bytes()); // action @60
        expect[72..76].copy_from_slice(&8i32.to_ne_bytes()); // flags @64
        expect[76..80].copy_from_slice(&29i32.to_ne_bytes()); // keyCode @68
        expect[80..84].copy_from_slice(&30i32.to_ne_bytes()); // scanCode @72
        expect[84..88].copy_from_slice(&1i32.to_ne_bytes()); // metaState @76
        expect[88..92].copy_from_slice(&2i32.to_ne_bytes()); // repeatCount @80
        expect[96..104].copy_from_slice(&0x1112131415161718i64.to_ne_bytes()); // downTime @88
        assert_eq!(b, expect);
        assert_eq!(InputMessage::decode(&b).unwrap(), m);
    }

    #[test]
    fn motion_golden_offsets() {
        let mut body = motion_body(2);
        body.pointers[1].1 = PointerCoords::xy(3.0, 4.0).with(AMOTION_EVENT_AXIS_PRESSURE, 0.5);
        body.pointers[1].0 = PointerProperties::stylus(7);
        body.classification = AMOTION_EVENT_CLASSIFICATION_PINCH;
        let m = InputMessage { seq: 9, body: MessageBody::Motion(body.clone()) };
        let b = m.encode().unwrap();
        assert_eq!(b.len(), 8 + 160 + 2 * 144);
        // header
        assert_eq!(&b[0..4], &1u32.to_ne_bytes());
        assert_eq!(&b[4..8], &9u32.to_ne_bytes());
        // body offsets from StructLayout_test.cpp, +8 for the header
        assert_eq!(&b[8 + 4..8 + 8], &2u32.to_ne_bytes()); // pointerCount @4
        assert_eq!(&b[8 + 8..8 + 16], &1000i64.to_ne_bytes()); // eventTime @8
        assert_eq!(&b[8 + 60..8 + 64], &AMOTION_EVENT_ACTION_MOVE.to_ne_bytes()); // action @60
        assert_eq!(b[8 + 80], 5); // classification @80 (PINCH)
        assert_eq!(&b[8 + 81..8 + 84], &[0, 0, 0]); // empty2
        assert_eq!(&b[8 + 88..8 + 96], &900i64.to_ne_bytes()); // downTime @88
        assert_eq!(&b[8 + 96..8 + 100], &1.0f32.to_ne_bytes()); // dsdx @96
        assert_eq!(&b[8 + 112..8 + 116], &(-10.0f32).to_ne_bytes()); // tx @112
        assert_eq!(&b[8 + 116..8 + 120], &(-20.0f32).to_ne_bytes()); // ty @116
        assert_eq!(&b[8 + 128..8 + 132], &f32::NAN.to_ne_bytes()[..]); // cursor x @128 (NaN payload)
        // pointers @160: pointer 0
        assert_eq!(&b[8 + 160..8 + 164], &0i32.to_ne_bytes()); // properties.id
        assert_eq!(&b[8 + 164..8 + 168], &AMOTION_EVENT_TOOL_TYPE_FINGER.to_ne_bytes()); // toolType
        assert_eq!(&b[8 + 168..8 + 176], &(axis_bit(0) | axis_bit(1)).to_ne_bytes()); // coords.bits @ +8
        assert_eq!(&b[8 + 176..8 + 180], &10.0f32.to_ne_bytes()); // values[0]
        assert_eq!(&b[8 + 180..8 + 184], &20.0f32.to_ne_bytes()); // values[1]
        assert_eq!(&b[8 + 184..8 + 168 + 8 + 120], &vec![0u8; 8 + 168 + 8 + 120 - 8 - 184][..]); // unused values zero
        // pointer 1 starts at +144
        let p1 = 8 + 160 + 144;
        assert_eq!(&b[p1..p1 + 4], &7i32.to_ne_bytes());
        assert_eq!(&b[p1 + 4..p1 + 8], &AMOTION_EVENT_TOOL_TYPE_STYLUS.to_ne_bytes());
        assert_eq!(&b[p1 + 8..p1 + 16], &(axis_bit(0) | axis_bit(1) | axis_bit(2)).to_ne_bytes());
        assert_eq!(&b[p1 + 16..p1 + 20], &3.0f32.to_ne_bytes());
        assert_eq!(&b[p1 + 20..p1 + 24], &4.0f32.to_ne_bytes());
        assert_eq!(&b[p1 + 24..p1 + 28], &0.5f32.to_ne_bytes());
        let d = InputMessage::decode(&b).unwrap();
        let MessageBody::Motion(db) = d.body else { panic!() };
        assert_eq!(db.pointers, body.pointers);
        assert_eq!(db.transform, body.transform);
        assert!(db.x_cursor_position.is_nan());
    }

    #[test]
    fn small_bodies_golden() {
        let f = InputMessage::finished(5, true, 0x0102030405060708);
        let b = f.encode().unwrap();
        let mut e = vec![0u8; 24];
        e[0..4].copy_from_slice(&2u32.to_ne_bytes());
        e[4..8].copy_from_slice(&5u32.to_ne_bytes());
        e[8] = 1; // handled @0
        e[16..24].copy_from_slice(&0x0102030405060708i64.to_ne_bytes()); // consumeTime @8
        assert_eq!(b, e);

        let focus = InputMessage { seq: 2, body: MessageBody::Focus(FocusBody { event_id: 9, has_focus: true }) };
        let mut e = vec![0u8; 16];
        e[0..4].copy_from_slice(&3u32.to_ne_bytes());
        e[4..8].copy_from_slice(&2u32.to_ne_bytes());
        e[8..12].copy_from_slice(&9i32.to_ne_bytes());
        e[12] = 1; // hasFocus @4
        assert_eq!(focus.encode().unwrap(), e);

        let cap = InputMessage { seq: 3, body: MessageBody::Capture(CaptureBody { event_id: 4, pointer_capture_enabled: true }) };
        let mut e = vec![0u8; 16];
        e[0..4].copy_from_slice(&4u32.to_ne_bytes());
        e[4..8].copy_from_slice(&3u32.to_ne_bytes());
        e[8..12].copy_from_slice(&4i32.to_ne_bytes());
        e[12] = 1;
        assert_eq!(cap.encode().unwrap(), e);

        let drag = InputMessage { seq: 4, body: MessageBody::Drag(DragBody { event_id: 6, x: 1.5, y: -2.5, is_exiting: true }) };
        let mut e = vec![0u8; 24];
        e[0..4].copy_from_slice(&5u32.to_ne_bytes());
        e[4..8].copy_from_slice(&4u32.to_ne_bytes());
        e[8..12].copy_from_slice(&6i32.to_ne_bytes());
        e[12..16].copy_from_slice(&1.5f32.to_ne_bytes()); // x @4
        e[16..20].copy_from_slice(&(-2.5f32).to_ne_bytes()); // y @8
        e[20] = 1; // isExiting @12
        assert_eq!(drag.encode().unwrap(), e);

        let tl = InputMessage::timeline(77, [100, 200]);
        let mut e = vec![0u8; 32];
        e[0..4].copy_from_slice(&6u32.to_ne_bytes());
        e[8..12].copy_from_slice(&77i32.to_ne_bytes());
        e[16..24].copy_from_slice(&100i64.to_ne_bytes()); // graphicsTimeline @8
        e[24..32].copy_from_slice(&200i64.to_ne_bytes());
        assert_eq!(tl.encode().unwrap(), e);

        let tm = InputMessage { seq: 8, body: MessageBody::TouchMode(TouchModeBody { event_id: 3, is_in_touch_mode: true }) };
        let mut e = vec![0u8; 16];
        e[0..4].copy_from_slice(&7u32.to_ne_bytes());
        e[4..8].copy_from_slice(&8u32.to_ne_bytes());
        e[8..12].copy_from_slice(&3i32.to_ne_bytes());
        e[12] = 1;
        assert_eq!(tm.encode().unwrap(), e);
    }

    #[test]
    fn decode_rejects_invalid() {
        // wrong type
        let mut b = vec![0u8; 24];
        b[0..4].copy_from_slice(&99u32.to_ne_bytes());
        assert_eq!(InputMessage::decode(&b), Err(DecodeError::BadType(99)));
        // wrong size for finished
        let mut b = InputMessage::finished(1, true, 1).encode().unwrap();
        b.push(0);
        assert!(matches!(InputMessage::decode(&b), Err(DecodeError::BadSize { .. })));
        // motion with zero pointers
        let m = InputMessage { seq: 1, body: MessageBody::Motion(motion_body(1)) };
        let mut b = m.encode().unwrap();
        b[8 + 4..8 + 8].copy_from_slice(&0u32.to_ne_bytes());
        assert_eq!(InputMessage::decode(&b), Err(DecodeError::BadPointerCount(0)));
        b[8 + 4..8 + 8].copy_from_slice(&17u32.to_ne_bytes());
        assert_eq!(InputMessage::decode(&b), Err(DecodeError::BadPointerCount(17)));
        // motion truncated relative to its pointer count
        let mut b = InputMessage { seq: 1, body: MessageBody::Motion(motion_body(2)) }.encode().unwrap();
        b.truncate(b.len() - 1);
        assert!(matches!(InputMessage::decode(&b), Err(DecodeError::BadSize { .. })));
        // timeline where present <= gpu completed is invalid
        let b = InputMessage::timeline(1, [200, 100]).encode().unwrap();
        assert_eq!(InputMessage::decode(&b), Err(DecodeError::BadTimeline));
        assert_eq!(InputMessage::decode(&[1, 2, 3]), Err(DecodeError::TooShort(3)));
    }

    #[test]
    fn encode_rejects_bad_pointer_counts() {
        let mut m = motion_body(1);
        m.pointers.clear();
        assert_eq!(InputMessage { seq: 1, body: MessageBody::Motion(m) }.encode(), Err(Status::BadValue));
        let m = motion_body(17);
        assert_eq!(InputMessage { seq: 1, body: MessageBody::Motion(m) }.encode(), Err(Status::BadValue));
    }

    #[test]
    fn max_pointers_roundtrip() {
        let mut mb = motion_body(16);
        mb.x_cursor_position = 0.0; // NaN != NaN would defeat the equality below
        mb.y_cursor_position = 0.0;
        let m = InputMessage { seq: 1, body: MessageBody::Motion(mb) };
        let b = m.encode().unwrap();
        assert_eq!(b.len(), 2472);
        assert!(InputMessage::decode(&b).unwrap() == m);
    }

    #[test]
    fn channel_pair_roundtrip_key_and_motion() {
        let (server, client) = InputChannel::open_pair("test").unwrap();
        assert_eq!(server.token(), client.token());
        assert!(server.token().is_some());
        let publisher = InputPublisher::new(server);
        publisher.publish_key(1, key_body()).unwrap();
        publisher.publish_motion(2, motion_body(2)).unwrap();
        assert!(client.probably_has_input());
        let m1 = client.receive_message().unwrap();
        assert_eq!(m1, InputMessage { seq: 1, body: MessageBody::Key(key_body()) });
        let m2 = client.receive_message().unwrap();
        assert_eq!(m2.seq, 2);
        let MessageBody::Motion(mb) = m2.body else { panic!() };
        assert_eq!(mb.pointers.len(), 2);
        assert_eq!(client.receive_message(), Err(Status::WouldBlock));
    }

    #[test]
    fn channel_flags_nonblocking_cloexec_and_buffers() {
        let (server, _client) = InputChannel::open_pair("flags").unwrap();
        // SAFETY: querying flags on an fd we own.
        let fl = unsafe { libc::fcntl(server.fd(), libc::F_GETFL) };
        assert!(fl & libc::O_NONBLOCK != 0);
        let fd = unsafe { libc::fcntl(server.fd(), libc::F_GETFD) };
        assert!(fd & libc::FD_CLOEXEC != 0);
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let r = unsafe {
            libc::getsockopt(server.fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, &mut v as *mut _ as *mut libc::c_void, &mut len)
        };
        assert_eq!(r, 0);
        // the kernel doubles SO_SNDBUF
        assert_eq!(v as usize, SOCKET_BUFFER_SIZE * 2);
        let mut ty: libc::c_int = 0;
        let r = unsafe {
            libc::getsockopt(server.fd(), libc::SOL_SOCKET, libc::SO_TYPE, &mut ty as *mut _ as *mut libc::c_void, &mut len)
        };
        assert_eq!(r, 0);
        assert_eq!(ty, libc::SOCK_SEQPACKET);
    }

    #[test]
    fn publisher_rejects_seq_zero_and_bad_counts() {
        let (server, _client) = InputChannel::open_pair("bad").unwrap();
        let p = InputPublisher::new(server);
        assert_eq!(p.publish_key(0, key_body()), Err(Status::BadValue));
        assert_eq!(p.publish_motion(0, motion_body(1)), Err(Status::BadValue));
        assert_eq!(p.publish_motion(1, motion_body(0)), Err(Status::BadValue));
        assert_eq!(p.publish_motion(1, motion_body(17)), Err(Status::BadValue));
    }

    #[test]
    fn channel_full_gives_would_block_and_peer_close_dead_object() {
        let (server, client) = InputChannel::open_pair("full").unwrap();
        let p = InputPublisher::new(server);
        let mut sent = 0;
        loop {
            match p.publish_key(sent + 1, key_body()) {
                Ok(()) => sent += 1,
                Err(Status::WouldBlock) => break,
                Err(e) => panic!("{e:?}"),
            }
            assert!(sent < 10_000);
        }
        assert!(sent > 10);
        // draining makes room again
        client.receive_message().unwrap();
        p.publish_key(sent + 1, key_body()).unwrap();
        // close the consumer: sends fail with DEAD_OBJECT
        drop(client);
        assert_eq!(p.publish_key(sent + 2, key_body()), Err(Status::DeadObject));
    }

    #[test]
    fn receive_after_peer_close_is_dead_object() {
        let (server, client) = InputChannel::open_pair("dead").unwrap();
        drop(server);
        assert_eq!(client.receive_message(), Err(Status::DeadObject));
    }

    #[test]
    fn consumer_response_roundtrip() {
        let (server, client) = InputChannel::open_pair("resp").unwrap();
        let p = InputPublisher::new(server);
        let mut c = InputConsumer::new(client);
        p.publish_key(7, key_body()).unwrap();
        let ev = c.consume(true).unwrap();
        assert_eq!(ev.seq(), 7);
        c.send_finished_signal(7, true).unwrap();
        c.send_timeline(5, [10, 20]).unwrap();
        match p.receive_consumer_response().unwrap() {
            ConsumerResponse::Finished { seq, handled, .. } => {
                assert_eq!(seq, 7);
                assert!(handled);
            }
            r => panic!("{r:?}"),
        }
        assert_eq!(
            p.receive_consumer_response().unwrap(),
            ConsumerResponse::Timeline { input_event_id: 5, graphics_timeline: [10, 20] }
        );
        assert_eq!(p.receive_consumer_response(), Err(Status::WouldBlock));
    }

    #[test]
    fn publisher_rejects_non_response_messages() {
        let (server, client) = InputChannel::open_pair("odd").unwrap();
        let p = InputPublisher::new(server);
        client.send_message(&InputMessage { seq: 1, body: MessageBody::Key(key_body()) }).unwrap();
        assert_eq!(p.receive_consumer_response(), Err(Status::Unknown));
    }

    #[test]
    fn dup_shares_the_socket() {
        let (server, client) = InputChannel::open_pair("dup").unwrap();
        let client2 = client.dup().unwrap();
        assert_ne!(client.fd(), client2.fd());
        assert_eq!(client2.token(), client.token());
        let p = InputPublisher::new(server);
        p.publish_focus(1, 2, true).unwrap();
        let m = client2.receive_message().unwrap();
        assert_eq!(m.body, MessageBody::Focus(FocusBody { event_id: 2, has_focus: true }));
    }

    fn move_msg(seq: u32, t: i64, ids: &[i32]) -> (u32, MotionBody) {
        let mut b = motion_body(0);
        b.event_time = t;
        b.pointers = ids.iter().map(|i| (PointerProperties::finger(*i), PointerCoords::xy(t as f32, *i as f32))).collect();
        (seq, b)
    }

    #[test]
    fn consumer_batches_moves_and_chains_finish() {
        let (server, client) = InputChannel::open_pair("batch").unwrap();
        let p = InputPublisher::new(server);
        let mut c = InputConsumer::new(client);
        for (seq, t) in [(1u32, 10i64), (2, 20), (3, 30)] {
            let (s, b) = move_msg(seq, t, &[0]);
            p.publish_motion(s, b).unwrap();
        }
        // not consuming batches: nothing is delivered yet
        assert_eq!(c.consume(false), Err(Status::WouldBlock));
        assert!(c.has_pending_batch());
        let ev = c.consume(true).unwrap();
        let ConsumedEvent::Motion { seq, event, history } = ev else { panic!() };
        assert_eq!(seq, 3);
        assert_eq!(event.event_time, 30);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].event_time, 10);
        c.send_finished_signal(3, true).unwrap();
        // all three seqs are finished, in order
        let mut seqs = vec![];
        while let Ok(ConsumerResponse::Finished { seq, .. }) = p.receive_consumer_response() {
            seqs.push(seq);
        }
        assert_eq!(seqs, vec![1, 2, 3]);
    }

    #[test]
    fn consumer_does_not_batch_across_pointer_set_changes() {
        // A split window sees partial pointer sets: MOVE{0} then MOVE{0,1} must not merge.
        let (server, client) = InputChannel::open_pair("partial").unwrap();
        let p = InputPublisher::new(server);
        let mut c = InputConsumer::new(client);
        let (s, b) = move_msg(1, 10, &[0]);
        p.publish_motion(s, b).unwrap();
        let (s, b) = move_msg(2, 20, &[0, 1]);
        p.publish_motion(s, b).unwrap();
        let ConsumedEvent::Motion { seq, event, history } = c.consume(false).unwrap() else { panic!() };
        assert_eq!(seq, 1);
        assert_eq!(event.pointer_count(), 1);
        assert!(history.is_empty());
        let ConsumedEvent::Motion { seq, event, .. } = c.consume(true).unwrap() else { panic!() };
        assert_eq!(seq, 2);
        assert_eq!(event.pointer_count(), 2);
    }

    #[test]
    fn consumer_flushes_batch_before_up_and_drops_batch_on_cancel() {
        let (server, client) = InputChannel::open_pair("flush").unwrap();
        let p = InputPublisher::new(server);
        let mut c = InputConsumer::new(client);
        let (s, b) = move_msg(1, 10, &[0]);
        p.publish_motion(s, b).unwrap();
        let (s, mut b) = move_msg(2, 20, &[0]);
        b.action = AMOTION_EVENT_ACTION_UP;
        p.publish_motion(s, b).unwrap();
        let ConsumedEvent::Motion { seq, event, .. } = c.consume(false).unwrap() else { panic!() };
        assert_eq!((seq, event.action), (1, AMOTION_EVENT_ACTION_MOVE));
        let ConsumedEvent::Motion { seq, event, .. } = c.consume(false).unwrap() else { panic!() };
        assert_eq!((seq, event.action), (2, AMOTION_EVENT_ACTION_UP));

        // MOVE, MOVE, CANCEL: the MOVEs are finished unhandled, never delivered
        let (s, b) = move_msg(3, 30, &[0]);
        p.publish_motion(s, b).unwrap();
        let (s, b) = move_msg(4, 40, &[0]);
        p.publish_motion(s, b).unwrap();
        let (s, mut b) = move_msg(5, 50, &[0]);
        b.action = AMOTION_EVENT_ACTION_CANCEL;
        p.publish_motion(s, b).unwrap();
        let ConsumedEvent::Motion { seq, event, .. } = c.consume(false).unwrap() else { panic!() };
        assert_eq!((seq, event.action), (5, AMOTION_EVENT_ACTION_CANCEL));
        let mut fin = vec![];
        while let Ok(ConsumerResponse::Finished { seq, handled, .. }) = p.receive_consumer_response() {
            fin.push((seq, handled));
        }
        assert_eq!(fin, vec![(3, false), (4, false)]);
    }

    #[test]
    fn consumer_decodes_all_small_types() {
        let (server, client) = InputChannel::open_pair("small").unwrap();
        let p = InputPublisher::new(server);
        let mut c = InputConsumer::new(client);
        p.publish_focus(1, 10, true).unwrap();
        p.publish_capture(2, 11, true).unwrap();
        p.publish_drag(3, 12, 1.0, 2.0, false).unwrap();
        p.publish_touch_mode(4, 13, true).unwrap();
        assert_eq!(c.consume(false).unwrap(), ConsumedEvent::Focus { seq: 1, event_id: 10, has_focus: true });
        assert_eq!(
            c.consume(false).unwrap(),
            ConsumedEvent::Capture { seq: 2, event_id: 11, pointer_capture_enabled: true }
        );
        assert_eq!(
            c.consume(false).unwrap(),
            ConsumedEvent::Drag { seq: 3, event_id: 12, x: 1.0, y: 2.0, is_exiting: false }
        );
        assert_eq!(
            c.consume(false).unwrap(),
            ConsumedEvent::TouchMode { seq: 4, event_id: 13, is_in_touch_mode: true }
        );
    }

    #[test]
    fn motion_event_window_coords() {
        let mut b = motion_body(1);
        b.transform = Transform::for_window(100.0, 50.0, 1.0);
        let e = b.to_event();
        // pointer 0 is at display (10, 20); window space = (-90, -30)
        assert_eq!(e.window_xy(0), (-90.0, -30.0));
        assert_eq!(e.raw_xy(0), (10.0, 20.0));
    }
}
