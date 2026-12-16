//! What the server sends *to* clients: `ITransactionCompletedListener` calls
//! (`libs/gui/ITransactionCompletedListener.cpp`), the buffer release channel messages
//! (`libs/gui/BufferReleaseChannel.cpp`) and `IScreenCaptureListener`.
//!
//! `ITransactionCompletedListener` is a `SafeInterface` (hand written, descriptor
//! `"android.gui.ITransactionComposerListener"`), all four calls are one way:
//!
//! | code | method | arguments on the wire |
//! |---|---|---|
//! | 1 | `onTransactionCompleted(ListenerStats)` | `[1][ListenerStats]` |
//! | 2 | `onReleaseBuffer(ReleaseCallbackId, sp<Fence>, uint32 currentMaxAcquiredBufferCount, bool removeFromCache)` | `[1][bufferId u64, frameNumber u64]`, Fence flattenable, `u32`, `bool` |
//! | 3 | `onTransactionQueueStalled(String8)` | `writeString8`: `int32 len` + UTF-8 + NUL, padded |
//! | 4 | `onTrustedPresentationChanged(int id, bool)` | `int32`, `bool` |

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::result::Result;

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, SpIBinder};

use crate::gbuf::*;
use crate::layer_state::*;
use crate::wire::ParcelExt;

pub const DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER: &str = "android.gui.ITransactionComposerListener";
pub const ON_TRANSACTION_COMPLETED: u32 = 1;
pub const ON_RELEASE_BUFFER: u32 = 2;
pub const ON_TRANSACTION_QUEUE_STALLED: u32 = 3;
pub const ON_TRUSTED_PRESENTATION_CHANGED: u32 = 4;

pub const DESCRIPTOR_SCREEN_CAPTURE_LISTENER: &str = "android.gui.IScreenCaptureListener";
pub const ON_SCREEN_CAPTURE_COMPLETED: u32 = 1;

/// `CompositorTiming` (FrameTimestamps.h): the three int64s of the frame pacing the client keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CompositorTiming {
    pub deadline: i64,
    pub interval: i64,
    pub present_latency: i64,
}

#[derive(Clone, Debug, Default)]
pub struct FrameEventHistoryStats {
    pub frame_number: u64,
    pub previous_frame_number: u64,
    pub gpu_composition_done_fence: Option<Fence>,
    pub compositor_timing: CompositorTiming,
    pub refresh_start_time: i64,
    pub dequeue_ready_time: i64,
}

impl FrameEventHistoryStats {
    pub fn write_to_parcel(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        p.write_u64(self.frame_number);
        if cfg.frametimestamps_previousrelease {
            p.write_u64(self.previous_frame_number);
        }
        match &self.gpu_composition_done_fence {
            Some(f) => {
                p.write_bool(true);
                write_fence(p, f)?;
            }
            None => p.write_bool(false),
        }
        p.write_i64(self.compositor_timing.deadline);
        p.write_i64(self.compositor_timing.interval);
        p.write_i64(self.compositor_timing.present_latency);
        p.write_i64(self.refresh_start_time);
        p.write_i64(self.dequeue_ready_time);
        Ok(())
    }
    pub fn read_from_parcel(p: &mut Parcel, cfg: &WireConfig) -> PResult<Self> {
        let mut s = FrameEventHistoryStats { frame_number: p.read_u64()?, ..Default::default() };
        if cfg.frametimestamps_previousrelease {
            s.previous_frame_number = p.read_u64()?;
        }
        if p.read_bool()? {
            s.gpu_composition_done_fence = Some(read_fence(p)?);
        }
        s.compositor_timing = CompositorTiming {
            deadline: p.read_i64()?,
            interval: p.read_i64()?,
            present_latency: p.read_i64()?,
        };
        s.refresh_start_time = p.read_i64()?;
        s.dequeue_ready_time = p.read_i64()?;
        Ok(s)
    }
}

/// `std::variant<nsecs_t, sp<Fence>> acquireTimeOrFence`.
#[derive(Clone, Debug)]
pub enum AcquireTimeOrFence {
    Time(i64),
    Fence(Fence),
}

#[derive(Clone, Debug)]
pub struct SurfaceStats {
    /// The layer handle binder (`sp<IBinder> surfaceControl`).
    pub surface_control: Option<SpIBinder>,
    pub acquire: AcquireTimeOrFence,
    pub previous_release_fence: Option<Fence>,
    pub transform_hint: Option<u32>,
    pub current_max_acquired_buffer_count: u32,
    pub corner_radii: Option<CornerRadii>,
    pub event_stats: FrameEventHistoryStats,
    pub previous_release_callback_id: ReleaseCallbackId,
}

impl SurfaceStats {
    pub fn write_to_parcel(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        p.write_strong_binder(self.surface_control.as_ref());
        match &self.acquire {
            AcquireTimeOrFence::Fence(f) => {
                p.write_bool(true);
                write_fence(p, f)?;
            }
            AcquireTimeOrFence::Time(t) => {
                p.write_bool(false);
                p.write_i64(*t);
            }
        }
        match &self.previous_release_fence {
            Some(f) => {
                p.write_bool(true);
                write_fence(p, f)?;
            }
            None => p.write_bool(false),
        }
        p.write_bool(self.transform_hint.is_some());
        if let Some(h) = self.transform_hint {
            p.write_u32(h);
        }
        p.write_u32(self.current_max_acquired_buffer_count);
        p.write_bool(self.corner_radii.is_some());
        if let Some(c) = &self.corner_radii {
            p.write_marker(true); // writeParcelable
            c.write(p);
        }
        p.write_marker(true);
        self.event_stats.write_to_parcel(p, cfg)?;
        p.write_marker(true);
        self.previous_release_callback_id.write_to_parcel(p);
        Ok(())
    }
    pub fn read_from_parcel(p: &mut Parcel, cfg: &WireConfig) -> PResult<Self> {
        let surface_control = p.read_strong_binder()?;
        let acquire = if p.read_bool()? {
            AcquireTimeOrFence::Fence(read_fence(p)?)
        } else {
            AcquireTimeOrFence::Time(p.read_i64()?)
        };
        let previous_release_fence = if p.read_bool()? { Some(read_fence(p)?) } else { None };
        let transform_hint = if p.read_bool()? { Some(p.read_u32()?) } else { None };
        let current_max_acquired_buffer_count = p.read_u32()?;
        let corner_radii = if p.read_bool()? {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            Some(CornerRadii::read(p)?)
        } else {
            None
        };
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        let event_stats = FrameEventHistoryStats::read_from_parcel(p, cfg)?;
        if !p.read_marker()? {
            return Err(UNEXPECTED_NULL);
        }
        let previous_release_callback_id = ReleaseCallbackId::read_from_parcel(p)?;
        Ok(SurfaceStats {
            surface_control,
            acquire,
            previous_release_fence,
            transform_hint,
            current_max_acquired_buffer_count,
            corner_radii,
            event_stats,
            previous_release_callback_id,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct TransactionStats {
    pub callback_ids: Vec<CallbackId>,
    /// -1: not latched (an empty or dropped transaction).
    pub latch_time: i64,
    pub present_fence: Option<Fence>,
    pub surface_stats: Vec<SurfaceStats>,
}

impl TransactionStats {
    pub fn write_to_parcel(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        CallbackId::write_vec(p, &self.callback_ids);
        p.write_i64(self.latch_time);
        match &self.present_fence {
            Some(f) => {
                p.write_bool(true);
                write_fence(p, f)?;
            }
            None => p.write_bool(false),
        }
        p.write_i32(self.surface_stats.len() as i32);
        for s in &self.surface_stats {
            p.write_marker(true);
            s.write_to_parcel(p, cfg)?;
        }
        Ok(())
    }
    pub fn read_from_parcel(p: &mut Parcel, cfg: &WireConfig) -> PResult<Self> {
        let callback_ids = CallbackId::read_vec(p)?;
        let latch_time = p.read_i64()?;
        let present_fence = if p.read_bool()? { Some(read_fence(p)?) } else { None };
        let n = p.read_count(4)?;
        let mut surface_stats = Vec::new();
        for _ in 0..n {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            surface_stats.push(SurfaceStats::read_from_parcel(p, cfg)?);
        }
        Ok(TransactionStats { callback_ids, latch_time, present_fence, surface_stats })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ListenerStats {
    pub transaction_stats: Vec<TransactionStats>,
}

impl ListenerStats {
    /// `ListenerStats::writeToParcel`: count, then each as `writeParcelable`.
    pub fn write_to_parcel(&self, p: &mut Parcel, cfg: &WireConfig) -> PResult<()> {
        p.write_i32(self.transaction_stats.len() as i32);
        for t in &self.transaction_stats {
            p.write_marker(true);
            t.write_to_parcel(p, cfg)?;
        }
        Ok(())
    }
    pub fn read_from_parcel(p: &mut Parcel, cfg: &WireConfig) -> PResult<Self> {
        let n = p.read_count(4)?;
        let mut v = Vec::new();
        for _ in 0..n {
            if !p.read_marker()? {
                return Err(UNEXPECTED_NULL);
            }
            v.push(TransactionStats::read_from_parcel(p, cfg)?);
        }
        Ok(ListenerStats { transaction_stats: v })
    }
}

/// The complete request for `onTransactionCompleted`.
pub fn write_on_transaction_completed(p: &mut Parcel, stats: &ListenerStats, cfg: &WireConfig) -> PResult<()> {
    p.write_interface_token(DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER);
    p.write_marker(true);
    stats.write_to_parcel(p, cfg)
}

/// The complete request for `onReleaseBuffer`.
pub fn write_on_release_buffer(
    p: &mut Parcel,
    id: ReleaseCallbackId,
    fence: &Fence,
    current_max_acquired_buffer_count: u32,
    remove_from_cache: bool,
) -> PResult<()> {
    p.write_interface_token(DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER);
    p.write_marker(true);
    id.write_to_parcel(p);
    write_fence(p, fence)?;
    p.write_u32(current_max_acquired_buffer_count);
    p.write_bool(remove_from_cache);
    Ok(())
}

/// `Parcel::writeString8`: `int32 len` (bytes), the bytes, a NUL, padded.
pub fn write_string8(p: &mut Parcel, s: &str) {
    p.write_i32(s.len() as i32);
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    p.write_bytes_padded(&b);
}

pub fn write_on_transaction_queue_stalled(p: &mut Parcel, reason: &str) {
    p.write_interface_token(DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER);
    write_string8(p, reason);
}

/// `IScreenCaptureListener::onScreenCaptureCompleted(ScreenCaptureResults)` with an error.
pub fn write_on_screen_capture_error(p: &mut Parcel, status: StatusT) {
    p.write_interface_token(DESCRIPTOR_SCREEN_CAPTURE_LISTENER);
    p.write_marker(true);
    crate::aidl::write_screen_capture_error(p, status);
}

// ---- BufferReleaseChannel ----------------------------------------------------------------

/// A message of the `BufferReleaseChannel` (BufferReleaseChannel.cpp:`Message::flatten`):
/// the flattened fence (4 bytes: `u32 numFds`), padded to 4, then five aligned u32:
/// `bufferId` lo, hi, `frameNumber` lo, hi, `maxAcquiredBufferCount`; the fence fd (if any)
/// goes along as an `SCM_RIGHTS` control message. One `sendmsg` on a `SOCK_SEQPACKET` socket.
pub fn encode_release_message(id: ReleaseCallbackId, fence: &Fence, max_acquired: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(24);
    b.extend_from_slice(&(fence.is_valid() as u32).to_le_bytes());
    b.extend_from_slice(&(id.buffer_id as u32).to_le_bytes());
    b.extend_from_slice(&((id.buffer_id >> 32) as u32).to_le_bytes());
    b.extend_from_slice(&(id.frame_number as u32).to_le_bytes());
    b.extend_from_slice(&((id.frame_number >> 32) as u32).to_le_bytes());
    b.extend_from_slice(&max_acquired.to_le_bytes());
    b
}

pub fn decode_release_message(b: &[u8], fd: Option<OwnedFd>) -> Option<(ReleaseCallbackId, Fence, u32)> {
    if b.len() < 24 {
        return None;
    }
    let u = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
    let fence = if u(0) == 1 { fd.map(Fence::new).unwrap_or_default() } else { Fence::NO_FENCE };
    Some((
        ReleaseCallbackId {
            buffer_id: u(1) as u64 | ((u(2) as u64) << 32),
            frame_number: u(3) as u64 | ((u(4) as u64) << 32),
        },
        fence,
        u(5),
    ))
}

/// `ProducerEndpoint::writeReleaseFence`: sends the message on the socket (`MSG_NOSIGNAL`-less
/// `sendmsg`, like the original). Returns `-errno` on failure.
pub fn write_release_fence(
    sock: &OwnedFd,
    id: ReleaseCallbackId,
    fence: &Fence,
    max_acquired: u32,
) -> Result<(), StatusT> {
    let mut data = encode_release_message(id, fence, max_acquired);
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    // SAFETY: zeroed msghdr is a valid empty message.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    // CMSG_SPACE(sizeof(int)) = 24 on 64 bit
    let mut ctrl = [0u64; 3];
    if let Some(fd) = fence.0.as_ref() {
        msg.msg_control = ctrl.as_mut_ptr().cast();
        // SAFETY: CMSG_SPACE is a pure computation.
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(4) } as _;
        // SAFETY: the control buffer is big enough for one cmsg with one int.
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            let raw = fd.as_fd().as_raw_fd();
            std::ptr::copy_nonoverlapping(&raw as *const i32 as *const u8, libc::CMSG_DATA(c), 4);
        }
    }
    loop {
        // SAFETY: msg points at live buffers for the duration of the call.
        let r = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
        if r < 0 {
            let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if e == libc::EINTR {
                continue;
            }
            return Err(-e);
        }
        return Ok(());
    }
}

/// The consumer side (what `BLASTBufferQueue` does), for tests: `recvmsg`.
pub fn read_release_fence(sock: &OwnedFd) -> Result<Option<(ReleaseCallbackId, Fence, u32)>, StatusT> {
    let mut data = [0u8; 64];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    // SAFETY: zeroed msghdr.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    let mut ctrl = [0u64; 3];
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = ctrl.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&ctrl) as _;
    // SAFETY: valid buffers.
    let r = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC) };
    if r < 0 {
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if e == libc::EAGAIN {
            return Ok(None);
        }
        return Err(-e);
    }
    let mut fd = None;
    // SAFETY: walking the control messages the kernel filled in.
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        if !c.is_null() && (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
            let mut raw = 0i32;
            std::ptr::copy_nonoverlapping(libc::CMSG_DATA(c), &mut raw as *mut i32 as *mut u8, 4);
            use std::os::fd::FromRawFd;
            fd = Some(OwnedFd::from_raw_fd(raw));
        }
    }
    Ok(decode_release_message(&data[..r as usize], fd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> ListenerStats {
        ListenerStats {
            transaction_stats: vec![TransactionStats {
                callback_ids: vec![CallbackId { id: 5, kind: CALLBACK_ON_COMPLETE }],
                latch_time: 1000,
                present_fence: Some(Fence::NO_FENCE),
                surface_stats: vec![SurfaceStats {
                    surface_control: None,
                    acquire: AcquireTimeOrFence::Time(900),
                    previous_release_fence: Some(Fence::NO_FENCE),
                    transform_hint: Some(1),
                    current_max_acquired_buffer_count: 3,
                    corner_radii: Some(CornerRadii::uniform(4.0)),
                    event_stats: FrameEventHistoryStats {
                        frame_number: 8,
                        previous_frame_number: 7,
                        compositor_timing: CompositorTiming { deadline: 1, interval: 2, present_latency: 3 },
                        refresh_start_time: 4,
                        dequeue_ready_time: 5,
                        gpu_composition_done_fence: None,
                    },
                    previous_release_callback_id: ReleaseCallbackId { buffer_id: 77, frame_number: 7 },
                }],
            }],
        }
    }

    #[test]
    fn listener_stats_roundtrip() {
        let cfg = WireConfig::default();
        let mut p = Parcel::new();
        write_on_transaction_completed(&mut p, &stats(), &cfg).unwrap();
        p.rewind();
        assert!(p.enforce_interface(DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER));
        assert!(p.read_marker().unwrap());
        let r = ListenerStats::read_from_parcel(&mut p, &cfg).unwrap();
        assert_eq!(p.data_avail(), 0);
        let t = &r.transaction_stats[0];
        assert_eq!(t.callback_ids[0].id, 5);
        assert_eq!(t.latch_time, 1000);
        assert!(t.present_fence.is_some());
        let s = &t.surface_stats[0];
        assert!(matches!(s.acquire, AcquireTimeOrFence::Time(900)));
        assert_eq!(s.transform_hint, Some(1));
        assert_eq!(s.event_stats.previous_frame_number, 7);
        assert_eq!(s.previous_release_callback_id, ReleaseCallbackId { buffer_id: 77, frame_number: 7 });
        assert_eq!(s.corner_radii, Some(CornerRadii::uniform(4.0)));
    }

    #[test]
    fn previous_release_flag_changes_the_size_by_8() {
        let a = {
            let mut p = Parcel::new();
            stats().write_to_parcel(&mut p, &WireConfig::default()).unwrap();
            p.data_size()
        };
        let b = {
            let mut p = Parcel::new();
            stats()
                .write_to_parcel(&mut p, &WireConfig { frametimestamps_previousrelease: false, ..Default::default() })
                .unwrap();
            p.data_size()
        };
        assert_eq!(a - b, 8);
    }

    #[test]
    fn release_buffer_golden() {
        // [1][bufferId][frameNumber] then the Fence flattenable (NO_FENCE: 4,0,0) then u32, bool
        let mut p = Parcel::new();
        write_on_release_buffer(&mut p, ReleaseCallbackId { buffer_id: 1, frame_number: 2 }, &Fence::NO_FENCE, 3, false).unwrap();
        p.rewind();
        assert!(p.enforce_interface(DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER));
        let rest = &p.data()[p.data_position()..];
        let w = |i: usize| i32::from_le_bytes(rest[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(w(0), 1);
        assert_eq!((w(1), w(2)), (1, 0));
        assert_eq!((w(3), w(4)), (2, 0));
        assert_eq!((w(5), w(6), w(7)), (4, 0, 0));
        assert_eq!(w(8), 3);
        assert_eq!(w(9), 0);
        assert_eq!(rest.len(), 40);
    }

    #[test]
    fn string8_layout() {
        let mut p = Parcel::new();
        write_string8(&mut p, "abc");
        assert_eq!(p.data(), &[3, 0, 0, 0, b'a', b'b', b'c', 0]);
    }

    #[test]
    fn release_channel_message_layout_and_socket() {
        let m = encode_release_message(ReleaseCallbackId { buffer_id: 0x1_0000_0002, frame_number: 5 }, &Fence::NO_FENCE, 2);
        assert_eq!(m.len(), 24);
        assert_eq!(&m[4..8], &2u32.to_le_bytes());
        assert_eq!(&m[8..12], &1u32.to_le_bytes());
        let t = crate::events::BitTube::new().unwrap();
        write_release_fence(&t.send, ReleaseCallbackId { buffer_id: 9, frame_number: 4 }, &Fence::NO_FENCE, 2).unwrap();
        let (id, f, n) = read_release_fence(&t.recv).unwrap().unwrap();
        assert_eq!(id, ReleaseCallbackId { buffer_id: 9, frame_number: 4 });
        assert!(!f.is_valid());
        assert_eq!(n, 2);
        assert!(read_release_fence(&t.recv).unwrap().is_none());
    }

    #[test]
    fn release_channel_passes_a_fence_fd() {
        let t = crate::events::BitTube::new().unwrap();
        let mut p = [0i32; 2];
        // SAFETY: pipe(2).
        unsafe { libc::pipe(p.as_mut_ptr()) };
        use std::os::fd::FromRawFd;
        // SAFETY: fresh descriptors.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
        write_release_fence(&t.send, ReleaseCallbackId { buffer_id: 1, frame_number: 1 }, &Fence::new(r), 3).unwrap();
        let (_, f, _) = read_release_fence(&t.recv).unwrap().unwrap();
        assert!(f.is_valid());
        assert_eq!(f.poll_status(), FenceStatus::Unsignaled);
        // SAFETY: write one byte to our pipe.
        unsafe { libc::write(w.as_raw_fd(), b"x".as_ptr().cast(), 1) };
        assert_eq!(f.poll_status(), FenceStatus::Signaled);
    }
}
