//! The display event wire format of `DisplayEventReceiver::Event` (224 bytes, native layout of
//! `libs/gui/include/gui/DisplayEventReceiver.h:53-119`, `static_assert(sizeof(Event) == 224)`)
//! and the `BitTube` socket pair (`libs/gui/BitTube.cpp`).
//!
//! Layout (x86_64 and arm64 agree because of the explicit `aligned(8)` attributes):
//!
//! ```text
//!   0  u32 type           fourcc 'vsyn' ...   (4 bytes padding)
//!   8  u64 displayId      (PhysicalDisplayId)
//!  16  i64 timestamp
//!  24  union:
//!        VSync:          u32 count @24, VsyncEventData @32:
//!                          i64 frameInterval @32, u32 preferredFrameTimelineIndex @40,
//!                          u32 frameTimelinesLength @44, u32 numberQueuedBuffers @48,
//!                          FrameTimeline[7] @56, each {i64 vsyncId, i64 deadline, i64 expectedPresent}
//!        Hotplug:        u8 connected @24, i32 connectionError @28
//!        ModeChange:     i32 modeId @24, i64 vsyncPeriod @32, i64 appVsyncOffset @40,
//!                        i64 presentationDeadline @48
//!        SupportedRefreshRate: f32 @24
//!        ModeRejection:  i32 modeId @24
//!        FrameRateOverride: u32 uid @24, f32 frameRateHz @32
//!        HdcpLevelsChange: i32 connected @24, i32 max @28
//! ```

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub const EVENT_SIZE: usize = 224;
pub const FRAME_TIMELINES_CAPACITY: usize = 7;

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | d as u32
}

pub const EVENT_VSYNC: u32 = fourcc(b'v', b's', b'y', b'n');
pub const EVENT_HOTPLUG: u32 = fourcc(b'p', b'l', b'u', b'g');
pub const EVENT_SUPPORTED_REFRESH_RATE: u32 = fourcc(b's', b'r', b'r', b'e');
pub const EVENT_MODE_AND_FRAME_RATE_CHANGE: u32 = fourcc(b'm', b'o', b'f', b'r');
pub const EVENT_MODE_REJECTION: u32 = fourcc(b'r', b'e', b'j', b'e');
pub const EVENT_NULL: u32 = fourcc(b'n', b'u', b'l', b'l');
pub const EVENT_FRAME_RATE_OVERRIDE: u32 = fourcc(b'r', b'a', b't', b'e');
pub const EVENT_HDCP_LEVELS_CHANGE: u32 = fourcc(b'h', b'd', b'c', b'p');

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FrameTimeline {
    pub vsync_id: i64,
    pub deadline_timestamp: i64,
    pub expected_presentation_time: i64,
}

/// `gui::VsyncEventData`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct VsyncEventData {
    pub frame_interval: i64,
    pub preferred_frame_timeline_index: u32,
    pub frame_timelines_length: u32,
    pub number_queued_buffers: u32,
    pub frame_timelines: [FrameTimeline; FRAME_TIMELINES_CAPACITY],
}

impl VsyncEventData {
    pub fn preferred(&self) -> FrameTimeline {
        self.frame_timelines[(self.preferred_frame_timeline_index as usize).min(FRAME_TIMELINES_CAPACITY - 1)]
    }
    /// `ParcelableVsyncEventData::writeToParcel` (VsyncEventData.cpp:58): no numberQueuedBuffers.
    pub fn write_parcelable(&self, p: &mut rbbinder::Parcel) {
        p.write_i64(self.frame_interval);
        p.write_u32(self.preferred_frame_timeline_index);
        p.write_u32(self.frame_timelines_length);
        for t in self.frame_timelines.iter().take(self.frame_timelines_length as usize) {
            p.write_i64(t.vsync_id);
            p.write_i64(t.deadline_timestamp);
            p.write_i64(t.expected_presentation_time);
        }
    }
    pub fn read_parcelable(p: &mut rbbinder::Parcel) -> rbbinder::PResult<VsyncEventData> {
        let mut v = VsyncEventData {
            frame_interval: p.read_i64()?,
            preferred_frame_timeline_index: p.read_u32()?,
            frame_timelines_length: p.read_u32()?,
            ..Default::default()
        };
        if v.frame_timelines_length as usize > FRAME_TIMELINES_CAPACITY {
            return Err(rbbinder::status::BAD_VALUE);
        }
        for i in 0..v.frame_timelines_length as usize {
            v.frame_timelines[i] = FrameTimeline {
                vsync_id: p.read_i64()?,
                deadline_timestamp: p.read_i64()?,
                expected_presentation_time: p.read_i64()?,
            };
        }
        Ok(v)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EventBody {
    VSync { count: u32, data: VsyncEventData },
    Hotplug { connected: bool, connection_error: i32 },
    ModeChange { mode_id: i32, vsync_period: i64, app_vsync_offset: i64, presentation_deadline: i64 },
    SupportedRefreshRate { refresh_rate: f32 },
    ModeRejection { mode_id: i32 },
    FrameRateOverride { uid: u32, frame_rate_hz: f32 },
    HdcpLevelsChange { connected_level: i32, max_level: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub display_id: u64,
    pub timestamp: i64,
    pub body: EventBody,
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_i64(b: &mut [u8], off: usize, v: i64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}
fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn get_i64(b: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

impl Event {
    pub fn to_bytes(&self) -> [u8; EVENT_SIZE] {
        let mut b = [0u8; EVENT_SIZE];
        let ty = match self.body {
            EventBody::VSync { .. } => EVENT_VSYNC,
            EventBody::Hotplug { .. } => EVENT_HOTPLUG,
            EventBody::ModeChange { .. } => EVENT_MODE_AND_FRAME_RATE_CHANGE,
            EventBody::SupportedRefreshRate { .. } => EVENT_SUPPORTED_REFRESH_RATE,
            EventBody::ModeRejection { .. } => EVENT_MODE_REJECTION,
            EventBody::FrameRateOverride { .. } => EVENT_FRAME_RATE_OVERRIDE,
            EventBody::HdcpLevelsChange { .. } => EVENT_HDCP_LEVELS_CHANGE,
        };
        put_u32(&mut b, 0, ty);
        put_i64(&mut b, 8, self.display_id as i64);
        put_i64(&mut b, 16, self.timestamp);
        match self.body {
            EventBody::VSync { count, data } => {
                put_u32(&mut b, 24, count);
                put_i64(&mut b, 32, data.frame_interval);
                put_u32(&mut b, 40, data.preferred_frame_timeline_index);
                put_u32(&mut b, 44, data.frame_timelines_length);
                put_u32(&mut b, 48, data.number_queued_buffers);
                for (i, t) in data.frame_timelines.iter().enumerate() {
                    let o = 56 + i * 24;
                    put_i64(&mut b, o, t.vsync_id);
                    put_i64(&mut b, o + 8, t.deadline_timestamp);
                    put_i64(&mut b, o + 16, t.expected_presentation_time);
                }
            }
            EventBody::Hotplug { connected, connection_error } => {
                b[24] = connected as u8;
                put_u32(&mut b, 28, connection_error as u32);
            }
            EventBody::ModeChange { mode_id, vsync_period, app_vsync_offset, presentation_deadline } => {
                put_u32(&mut b, 24, mode_id as u32);
                put_i64(&mut b, 32, vsync_period);
                put_i64(&mut b, 40, app_vsync_offset);
                put_i64(&mut b, 48, presentation_deadline);
            }
            EventBody::SupportedRefreshRate { refresh_rate } => put_u32(&mut b, 24, refresh_rate.to_bits()),
            EventBody::ModeRejection { mode_id } => put_u32(&mut b, 24, mode_id as u32),
            EventBody::FrameRateOverride { uid, frame_rate_hz } => {
                put_u32(&mut b, 24, uid);
                put_u32(&mut b, 32, frame_rate_hz.to_bits());
            }
            EventBody::HdcpLevelsChange { connected_level, max_level } => {
                put_u32(&mut b, 24, connected_level as u32);
                put_u32(&mut b, 28, max_level as u32);
            }
        }
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Event> {
        if b.len() != EVENT_SIZE {
            return None;
        }
        let display_id = get_i64(b, 8) as u64;
        let timestamp = get_i64(b, 16);
        let body = match get_u32(b, 0) {
            EVENT_VSYNC => {
                let mut data = VsyncEventData {
                    frame_interval: get_i64(b, 32),
                    preferred_frame_timeline_index: get_u32(b, 40),
                    frame_timelines_length: get_u32(b, 44),
                    number_queued_buffers: get_u32(b, 48),
                    ..Default::default()
                };
                for i in 0..FRAME_TIMELINES_CAPACITY {
                    let o = 56 + i * 24;
                    data.frame_timelines[i] = FrameTimeline {
                        vsync_id: get_i64(b, o),
                        deadline_timestamp: get_i64(b, o + 8),
                        expected_presentation_time: get_i64(b, o + 16),
                    };
                }
                EventBody::VSync { count: get_u32(b, 24), data }
            }
            EVENT_HOTPLUG => EventBody::Hotplug { connected: b[24] != 0, connection_error: get_u32(b, 28) as i32 },
            EVENT_MODE_AND_FRAME_RATE_CHANGE => EventBody::ModeChange {
                mode_id: get_u32(b, 24) as i32,
                vsync_period: get_i64(b, 32),
                app_vsync_offset: get_i64(b, 40),
                presentation_deadline: get_i64(b, 48),
            },
            EVENT_SUPPORTED_REFRESH_RATE => EventBody::SupportedRefreshRate { refresh_rate: f32::from_bits(get_u32(b, 24)) },
            EVENT_MODE_REJECTION => EventBody::ModeRejection { mode_id: get_u32(b, 24) as i32 },
            EVENT_FRAME_RATE_OVERRIDE => EventBody::FrameRateOverride {
                uid: get_u32(b, 24),
                frame_rate_hz: f32::from_bits(get_u32(b, 32)),
            },
            EVENT_HDCP_LEVELS_CHANGE => EventBody::HdcpLevelsChange {
                connected_level: get_u32(b, 24) as i32,
                max_level: get_u32(b, 28) as i32,
            },
            _ => return None,
        };
        Some(Event { display_id, timestamp, body })
    }
}

/// `BitTube`: a `SOCK_SEQPACKET` socketpair, non blocking both ends, small buffers
/// (`BitTube.cpp:init`). The server keeps `send`; the client gets `recv` (and a dup of `send`
/// that it never uses) through `stealReceiveChannel`.
pub struct BitTube {
    pub recv: OwnedFd,
    pub send: OwnedFd,
}

impl BitTube {
    pub fn new() -> std::io::Result<BitTube> {
        let mut fds = [0i32; 2];
        // SAFETY: socketpair fills two descriptors.
        let r = unsafe {
            libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr())
        };
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both fresh descriptors.
        let (recv, send) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let size: libc::c_int = 4 * 1024;
        for (fd, opt) in [(&recv, libc::SO_RCVBUF), (&send, libc::SO_SNDBUF)] {
            // SAFETY: setsockopt with an int.
            unsafe {
                libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, opt, (&size as *const libc::c_int).cast(), 4);
            }
        }
        for fd in [&recv, &send] {
            // SAFETY: fcntl on our own descriptor.
            unsafe {
                let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
        }
        Ok(BitTube { recv, send })
    }
}

/// `BitTube::write`: one event per datagram. Returns the `errno` on failure (`EAGAIN` = full).
pub fn send_event(send: &OwnedFd, e: &Event) -> Result<(), i32> {
    let b = e.to_bytes();
    // SAFETY: sending a buffer we own.
    let r = unsafe { libc::send(send.as_raw_fd(), b.as_ptr().cast(), b.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    if r < 0 {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
    } else {
        Ok(())
    }
}

/// `BitTube::read`: the next event, `Ok(None)` when empty.
pub fn recv_event(recv: &OwnedFd) -> Result<Option<Event>, i32> {
    let mut b = [0u8; EVENT_SIZE];
    // SAFETY: receiving into a buffer we own.
    let r = unsafe { libc::recv(recv.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), libc::MSG_DONTWAIT) };
    if r < 0 {
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if e == libc::EAGAIN {
            return Ok(None);
        }
        return Err(e);
    }
    Ok(Event::from_bytes(&b[..r as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vsync() -> Event {
        let mut data = VsyncEventData { frame_interval: 16_666_666, preferred_frame_timeline_index: 1, frame_timelines_length: 2, ..Default::default() };
        data.frame_timelines[0] = FrameTimeline { vsync_id: 10, deadline_timestamp: 100, expected_presentation_time: 200 };
        data.frame_timelines[1] = FrameTimeline { vsync_id: 11, deadline_timestamp: 300, expected_presentation_time: 400 };
        Event { display_id: 0x1234, timestamp: 555, body: EventBody::VSync { count: 9, data } }
    }

    #[test]
    fn event_is_224_bytes_with_the_documented_offsets() {
        let b = vsync().to_bytes();
        assert_eq!(b.len(), 224);
        assert_eq!(&b[0..4], &0x7673_796eu32.to_le_bytes(), "'vsyn' as a u32 value");
        assert_eq!(&b[4..8], &[0; 4], "padding");
        assert_eq!(&b[8..16], &0x1234u64.to_le_bytes());
        assert_eq!(&b[16..24], &555i64.to_le_bytes());
        assert_eq!(&b[24..28], &9u32.to_le_bytes());
        assert_eq!(&b[32..40], &16_666_666i64.to_le_bytes());
        assert_eq!(&b[40..44], &1u32.to_le_bytes());
        assert_eq!(&b[44..48], &2u32.to_le_bytes());
        assert_eq!(&b[56..64], &10i64.to_le_bytes());
        assert_eq!(&b[80..88], &11i64.to_le_bytes());
        assert_eq!(56 + 7 * 24, 224);
    }

    #[test]
    fn all_event_kinds_roundtrip() {
        let evs = [
            vsync(),
            Event { display_id: 1, timestamp: 2, body: EventBody::Hotplug { connected: true, connection_error: 0 } },
            Event { display_id: 1, timestamp: 2, body: EventBody::ModeChange { mode_id: 3, vsync_period: 16, app_vsync_offset: 1, presentation_deadline: 5 } },
            Event { display_id: 1, timestamp: 2, body: EventBody::SupportedRefreshRate { refresh_rate: 90.0 } },
            Event { display_id: 1, timestamp: 2, body: EventBody::ModeRejection { mode_id: 3 } },
            Event { display_id: 1, timestamp: 2, body: EventBody::FrameRateOverride { uid: 10001, frame_rate_hz: 30.0 } },
            Event { display_id: 1, timestamp: 2, body: EventBody::HdcpLevelsChange { connected_level: 1, max_level: 2 } },
        ];
        for e in evs {
            assert_eq!(Event::from_bytes(&e.to_bytes()), Some(e));
        }
        assert_eq!(Event::from_bytes(&[0; 10]), None);
        assert_eq!(Event::from_bytes(&[0; 224]), None, "type 0 is not an event");
    }

    #[test]
    fn bit_tube_carries_whole_events() {
        let t = BitTube::new().unwrap();
        assert_eq!(recv_event(&t.recv).unwrap(), None);
        send_event(&t.send, &vsync()).unwrap();
        send_event(&t.send, &vsync()).unwrap();
        assert_eq!(recv_event(&t.recv).unwrap(), Some(vsync()));
        assert_eq!(recv_event(&t.recv).unwrap(), Some(vsync()));
        assert_eq!(recv_event(&t.recv).unwrap(), None);
    }

    #[test]
    fn full_tube_reports_eagain() {
        let t = BitTube::new().unwrap();
        let mut n = 0;
        loop {
            match send_event(&t.send, &vsync()) {
                Ok(()) => n += 1,
                Err(e) => {
                    assert_eq!(e, libc::EAGAIN);
                    break;
                }
            }
            assert!(n < 10000);
        }
        assert!(n >= 1);
    }

    #[test]
    fn parcelable_vsync_data_has_no_queued_buffers_field() {
        let mut p = rbbinder::Parcel::new();
        vsync().to_bytes();
        if let EventBody::VSync { data, .. } = vsync().body {
            data.write_parcelable(&mut p);
            assert_eq!(p.data_size(), 8 + 4 + 4 + 2 * 24);
            p.rewind();
            let r = VsyncEventData::read_parcelable(&mut p).unwrap();
            assert_eq!(r.frame_timelines[1].vsync_id, 11);
        }
    }
}
