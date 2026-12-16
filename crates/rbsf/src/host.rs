//! The seam between the pure core and the world: what the core asks the Rubisco compositor to
//! do ([`HostEffect`], applied through the [`Host`] trait), and what it asks of clients
//! ([`ClientEffect`], delivered by the binder adapter).
//!
//! Inputs from the host go the other way, as method calls on `Core`
//! (`vsync`, `frame_presented`, `buffer_released`, `buffer_import_failed`, `set_display_mode`...).

use std::sync::Arc;

use crate::events::{Event, VsyncEventData};
use crate::gbuf::{Fence, FenceStatus, GraphicBuffer};
use crate::layer_state::*;
use crate::wire::{FloatRect, Rect, Region};

pub type LayerId = i32;
/// Identifies a binder object (a listener, an apply token, a display token, a cache token):
/// the address of a local object, or `1<<63 | handle` for a proxy. Assigned by the adapter.
pub type BinderKey = u64;
pub type ListenerKey = BinderKey;
pub type ConnId = u32;
pub type ClientId = u32;
pub type ChannelId = u64;
pub type DisplayId = u64;

/// A 2x3 affine transform in `ui::Transform` convention: `x' = a*x + b*y + tx`,
/// `y' = c*x + d*y + ty` (`a = dsdx`, `b = dtdy`, `c = dtdx`, `d = dsdy`, see
/// `RequestedLayerState.cpp: requestedTransform.set(dsdx, dtdy, dtdx, dsdy)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Transform2D {
    pub const IDENTITY: Transform2D = Transform2D { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };
    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.b * y + self.tx, self.c * x + self.d * y + self.ty)
    }
    /// `self * inner`: apply `inner` first, then `self`.
    pub fn compose(&self, inner: &Transform2D) -> Transform2D {
        let (tx, ty) = self.apply(inner.tx, inner.ty);
        Transform2D {
            a: self.a * inner.a + self.b * inner.c,
            b: self.a * inner.b + self.b * inner.d,
            c: self.c * inner.a + self.d * inner.c,
            d: self.c * inner.b + self.d * inner.d,
            tx,
            ty,
        }
    }
    /// `Transform::preserveRects`: only axis aligned scales, flips and 90 degree rotations.
    pub fn preserves_rects(&self) -> bool {
        let e = 1e-4;
        (self.b.abs() < e && self.c.abs() < e) || (self.a.abs() < e && self.d.abs() < e)
    }
    pub fn bounds_of(&self, r: FloatRect) -> FloatRect {
        let pts = [self.apply(r.left, r.top), self.apply(r.right, r.top), self.apply(r.left, r.bottom), self.apply(r.right, r.bottom)];
        let mut o = FloatRect { left: f32::MAX, top: f32::MAX, right: f32::MIN, bottom: f32::MIN };
        for (x, y) in pts {
            o.left = o.left.min(x);
            o.right = o.right.max(x);
            o.top = o.top.min(y);
            o.bottom = o.bottom.max(y);
        }
        o
    }
}

/// How a layer paints, derived from its creation flags and content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerKind {
    /// `eFXSurfaceContainer`: only groups children.
    Container,
    /// `eFXSurfaceBufferState` / legacy buffer queue: shows buffers.
    BufferState,
    /// `eFXSurfaceEffect`: solid color and effects.
    Effect,
    /// `mirrorSurface` / `mirrorDisplay`: accepted, not rendered (see docs).
    Mirror,
}

/// The reference to the buffer a layer currently shows.
/// An `Arc<GraphicBuffer>` compared by identity.
#[derive(Clone)]
pub struct GrallocRef(pub Arc<GraphicBuffer>);

impl PartialEq for GrallocRef {
    fn eq(&self, o: &GrallocRef) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

impl std::fmt::Debug for GrallocRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GrallocRef({:#x})", self.0.id)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BufferRef {
    pub buffer_id: u64,
    pub frame_number: u64,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: i32,
    pub usage: u64,
    pub gralloc: GrallocRef,
}

/// A layer as the compositor sees it after the hierarchy is resolved (`LayerSnapshot`).
#[derive(Clone, Debug, PartialEq)]
pub struct LayerSnapshot {
    pub layer_id: LayerId,
    pub name: String,
    pub parent: Option<LayerId>,
    pub kind: LayerKind,
    pub owner_pid: i32,
    pub owner_uid: i32,
    /// `METADATA_TASK_ID` (-1 if none): the Rubisco shell maps a task to a window with it.
    pub task_id: i32,
    pub window_type: i32,
    pub layer_stack: u32,
    /// Hidden by itself or an ancestor (or alpha 0, or no content to draw).
    pub visible: bool,
    /// Product of the alphas up the parent chain.
    pub alpha: f32,
    /// Local transform (position and matrix) times the parents'.
    pub transform: Transform2D,
    /// The bounds of the content in layer space (buffer size after buffer transform, or the
    /// destination frame / crop for effect layers); `None` for containers.
    pub bounds: Option<FloatRect>,
    /// The clip of the ancestors and the layer's own crop, in layer stack space
    /// (approximate for non rect preserving transforms); `None` = unclipped.
    pub clip: Option<FloatRect>,
    pub crop: FloatRect,
    pub buffer: Option<BufferRef>,
    pub buffer_crop: Rect,
    pub buffer_transform: u32,
    pub transform_to_display_inverse: bool,
    pub destination_frame: Rect,
    pub dataspace: u32,
    pub opaque: bool,
    pub secure: bool,
    pub skip_screenshot: bool,
    pub protected: bool,
    /// Solid color (effect layers), straight alpha already multiplied in `alpha`.
    pub color: Option<[f32; 3]>,
    pub background_color: [f32; 4],
    pub corner_radius: f32,
    pub shadow_radius: f32,
    pub background_blur_radius: u32,
    pub transparent_region: Region,
    /// the window the input stack sees, if the layer has one (`eInputInfoChanged`).
    pub window_name: Option<String>,
    pub trusted_overlay: i32,
    /// Position in the stack, 0 = bottom. `usize::MAX` if not drawn.
    pub z_index: usize,
    pub mirror_of: Option<LayerId>,
}

/// One buffer the compositor must be able to import (the `latch`).
pub struct ImportBuffer {
    pub layer_id: LayerId,
    pub buffer_id: u64,
    pub frame_number: u64,
    pub buffer: Arc<GraphicBuffer>,
    /// Wait for it before reading the buffer (a dup the host owns).
    pub acquire_fence: Fence,
}

impl std::fmt::Debug for ImportBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImportBuffer(layer {}, buffer {:#x}, frame {})", self.layer_id, self.buffer_id, self.frame_number)
    }
}

#[derive(Clone, Debug)]
pub struct DisplayInfoSnapshot {
    pub display_id: DisplayId,
    pub layer_stack: u32,
    pub width: i32,
    pub height: i32,
    /// 0..3 = ROTATION_0/90/180/270
    pub orientation: u32,
    pub layer_stack_space_rect: Rect,
    pub oriented_display_space_rect: Rect,
    pub power_mode: i32,
}

/// What changed in one commit (one vsync worth of applied transactions).
#[derive(Clone, Debug)]
pub struct Commit {
    pub commit_id: u64,
    pub vsync_id: i64,
    /// When this commit will be on screen if presented at the next vsync.
    pub expected_present_time: i64,
    pub timestamp: i64,
    pub displays: Vec<DisplayInfoSnapshot>,
    /// Layers whose own or inherited state changed, with their final resolved state.
    pub changed: Vec<LayerSnapshot>,
    /// Present when the set or order of drawn layers changed: bottom to top, per layer stack.
    pub z_order: Option<Vec<(u32, Vec<LayerId>)>>,
    pub removed: Vec<LayerId>,
    /// (layer, buffer id, frame number) newly latched in this commit.
    pub latched: Vec<(LayerId, u64, u64)>,
}

#[derive(Debug)]
pub enum HostEffect {
    /// A buffer was latched: import it (once; dedupe by `buffer_id`). Always precedes the `Commit`
    /// that references it.
    ImportBuffer(ImportBuffer),
    Commit(Commit),
    /// The layer is gone: stop reading its buffers; report each with `Core::buffer_released`.
    LayerRemoved { layer_id: LayerId },
    /// A cached buffer was dropped by the client (`uncacheBuffer`) or its process died.
    BufferEvicted { buffer_id: u64 },
    DisplayChanged(DisplayInfoSnapshot),
    PowerMode { display_id: DisplayId, mode: i32 },
    /// Call `Core::vsync` on every display refresh while true.
    SetVsyncEnabled(bool),
}

/// The compositor side. Tests use `RecordingHost`.
pub trait Host {
    fn apply(&mut self, effect: HostEffect);
    /// Readiness of an acquire fence (`Fence::getStatus`). The default polls the fd.
    fn fence_status(&self, fence: &Fence) -> FenceStatus {
        fence.poll_status()
    }
}

/// Collects effects.
#[derive(Default)]
pub struct RecordingHost {
    pub effects: Vec<HostEffect>,
    /// Fences to report as unsignaled, by raw fd (tests without real sync files).
    pub unsignaled: std::collections::HashSet<i32>,
}

impl Host for RecordingHost {
    fn apply(&mut self, effect: HostEffect) {
        self.effects.push(effect);
    }
    fn fence_status(&self, fence: &Fence) -> FenceStatus {
        match fence.raw_fd() {
            Some(fd) if self.unsignaled.contains(&fd) => FenceStatus::Unsignaled,
            _ => fence.poll_status(),
        }
    }
}

// ---- client effects -------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CoreSurfaceStats {
    pub layer_id: LayerId,
    /// `acquireTimeOrFence`: the acquire fence signal time (we report the latch time).
    pub acquire_time: i64,
    pub previous_release: Option<(ReleaseCallbackId, Fence)>,
    pub transform_hint: u32,
    pub corner_radii: Option<CornerRadii>,
    pub current_max_acquired_buffer_count: u32,
    pub frame_number: u64,
    pub previous_frame_number: u64,
    pub refresh_start_time: i64,
    pub dequeue_ready_time: i64,
    pub compositor_timing: crate::callbacks::CompositorTiming,
}

#[derive(Clone, Debug)]
pub struct CoreTransactionStats {
    pub callback_ids: Vec<CallbackId>,
    pub latch_time: i64,
    pub present_fence: Option<Fence>,
    pub surfaces: Vec<CoreSurfaceStats>,
}

#[derive(Debug)]
pub enum ClientEffect {
    /// `onTransactionCompleted` (one way) to a listener.
    TransactionCompleted { listener: ListenerKey, stats: Vec<CoreTransactionStats> },
    /// `onReleaseBuffer` to the buffer's `releaseBufferListener` (if any) and/or a message on the
    /// layer's buffer release channel.
    ReleaseBuffer {
        listener: Option<ListenerKey>,
        channel: Option<ChannelId>,
        layer_id: LayerId,
        id: ReleaseCallbackId,
        fence: Fence,
        current_max_acquired_buffer_count: u32,
        remove_from_cache: bool,
    },
    /// `onTransactionQueueStalled`.
    QueueStalled { listener: ListenerKey, reason: String },
    /// One display event for one connection (written to its BitTube).
    DisplayEvent { conn: ConnId, event: Event },
    /// A screen capture request failed: `onScreenCaptureCompleted` with this status.
    ScreenCaptureFailed { listener: ListenerKey, status: i32 },
}

/// Convenience for tests and the adapter.
pub fn vsync_event_data_preferred(d: &VsyncEventData) -> crate::events::FrameTimeline {
    d.preferred()
}
