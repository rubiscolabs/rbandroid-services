//! Picture-in-picture in the activity-task service: the wire <-> core conversion of `PictureInPictureParams` (the
//! `RemoteAction`s keep their `Icon` and `PendingIntent` in a side table, the core only carries handles), what the shell is told
//! about the PiP window (`rbshell_api::PipWindow`), and the controls the shell calls back when the user presses expand, close or an
//! action of the window (`TaskService::pip_*`).
//!
//! Android: the PiP controls are SystemUI's (`PipMenuView`): *expand* is `PipTaskOrganizer.exitPip`, *close* removes the task,
//! an action is `RemoteAction.getActionIntent().send()`, i.e. `ActivityManager.getService().sendIntentSender(...)`. The send is
//! the `IIntentSender.send` binder call here, answered by `rbpi`'s `PendingIntentController` in the activity-manager service.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rbabi_base::Rect;
use rbabi_intent::BinderRef;
use rbabi_lifecycle::taskinfo::{PictureInPictureParams as WirePip, RemoteAction as WireAction};
use rbabi_notif::bitmap::BitmapBlob;
use rbabi_notif::icon::IconData;
use rbbinder::{Parcel, Status, FLAG_ONEWAY};
use rbtask::{ActivityToken, PictureInPictureParams as CorePip, Rational, RemoteAction as CoreAction, TaskError, TaskId};

use crate::hosts::{PipAction, PipIcon, PipWindow};
use crate::service::*;

/// The `Icon` / `PendingIntent` of the `RemoteAction`s the core knows by handle.
#[derive(Default)]
pub(crate) struct PipAssets {
    pub actions: HashMap<u64, WireAction>,
    pub next: u64,
}

const IINTENT_SENDER: &str = "android.content.IIntentSender";
const IINTENT_SENDER_SEND: u32 = 1;

impl PipAssets {
    fn intern(&mut self, a: &WireAction) -> CoreAction {
        self.next += 1;
        let h = self.next;
        self.actions.insert(h, a.clone());
        CoreAction {
            title: a.title.clone(),
            content_description: a.content_description.clone(),
            enabled: a.enabled,
            should_show_icon: a.should_show_icon,
            icon: h,
            action: h,
        }
    }
}

/// Wire params -> core params (the actions' icons and intents go to the side table).
pub(crate) fn params_from_wire(x: &mut Extras, w: &WirePip) -> CorePip {
    CorePip {
        aspect_ratio: w.aspect_ratio.map(|(n, d)| Rational::new(n, d)),
        expanded_aspect_ratio: w.expanded_aspect_ratio.map(|(n, d)| Rational::new(n, d)),
        actions: w.actions.as_ref().map(|v| v.iter().map(|a| x.pip.intern(a)).collect()),
        close_action: w.close_action.as_ref().map(|a| x.pip.intern(a)),
        source_rect_hint: w.source_rect_hint.map(|r| [r.left, r.top, r.right, r.bottom]),
        auto_enter_enabled: w.auto_enter_enabled,
        seamless_resize_enabled: w.seamless_resize_enabled,
        title: w.title.clone(),
        subtitle: w.subtitle.clone(),
        is_launch_into_pip: w.is_launch_into_pip,
    }
}

/// Core params -> wire params (`TaskInfo.pictureInPictureParams`).
pub(crate) fn params_to_wire(x: &Extras, c: &CorePip) -> WirePip {
    let get = |a: &CoreAction| x.pip.actions.get(&a.action).cloned();
    WirePip {
        aspect_ratio: c.aspect_ratio.map(|r| (r.num, r.den)),
        expanded_aspect_ratio: c.expanded_aspect_ratio.map(|r| (r.num, r.den)),
        actions: c.actions.as_ref().map(|v| v.iter().filter_map(get).collect()),
        close_action: c.close_action.as_ref().and_then(get),
        source_rect_hint: c.source_rect_hint.map(|r| Rect { left: r[0], top: r[1], right: r[2], bottom: r[3] }),
        auto_enter_enabled: c.auto_enter_enabled,
        seamless_resize_enabled: c.seamless_resize_enabled,
        title: c.title.clone(),
        subtitle: c.subtitle.clone(),
        is_launch_into_pip: c.is_launch_into_pip,
    }
}

/// The straight RGBA pixels of a bitmap `Icon` (`None` for icons that are resources, URIs, compressed data or a format we do not convert).
fn icon_pixels(a: &WireAction) -> Option<PipIcon> {
    let bmp = match &a.icon.data {
        IconData::Bitmap(b) | IconData::AdaptiveBitmap(b) => b,
        _ => return None,
    };
    let (w, h, rb) = (bmp.width, bmp.height, bmp.row_bytes);
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 || rb <= 0 {
        return None;
    }
    let need = (rb as usize).checked_mul(h as usize)?;
    let bytes: Vec<u8> = match &bmp.blob {
        BitmapBlob::InPlace(v) => v.clone(),
        BitmapBlob::Ashmem { size, fd } => {
            let n = (*size as usize).min(need);
            let mut buf = vec![0u8; n];
            let mut off = 0usize;
            use std::os::fd::AsRawFd;
            while off < n {
                // SAFETY: `buf[off..]` is valid for `n - off` bytes; the descriptor is ours (dup'd from the parcel).
                let r = unsafe { libc::pread(fd.as_fd().as_raw_fd(), buf[off..].as_mut_ptr().cast(), n - off, off as libc::off_t) };
                if r <= 0 {
                    return None;
                }
                off += r as usize;
            }
            buf
        }
    };
    let (ct, at) = (bmp.color_type, bmp.alpha_type);
    let (wz, hz, rbz) = (w as usize, h as usize, rb as usize);
    let bpp = match ct {
        4 | 6 => 4,
        3 => 2,
        1 => 1,
        _ => return None,
    };
    if rbz < wz * bpp || bytes.len() < rbz * (hz - 1) + wz * bpp {
        return None;
    }
    let premul = at == 2;
    let mut out = Vec::with_capacity(wz * hz * 4);
    for y in 0..hz {
        let row = &bytes[y * rbz..y * rbz + wz * bpp];
        for x in 0..wz {
            let (mut r, mut g, mut b, al);
            match ct {
                4 => (r, g, b, al) = (row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]),
                6 => (b, g, r, al) = (row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]),
                3 => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    let (rr, gg, bb) = (((v >> 11) & 31) as u8, ((v >> 5) & 63) as u8, (v & 31) as u8);
                    (r, g, b, al) = (rr << 3 | rr >> 2, gg << 2 | gg >> 4, bb << 3 | bb >> 2, 255);
                }
                _ => (r, g, b, al) = (255, 255, 255, row[x]),
            }
            if premul && ct != 1 && al != 0 && al != 255 {
                let un = |c: u8| ((c as u32 * 255 + al as u32 / 2) / al as u32).min(255) as u8;
                (r, g, b) = (un(r), un(g), un(b));
            }
            out.extend_from_slice(&[r, g, b, al]);
        }
    }
    Some(PipIcon { width: w, height: h, rgba: out })
}

fn shell_action(index: u32, a: &CoreAction, x: &Extras) -> PipAction {
    let icon = x.pip.actions.get(&a.action).and_then(icon_pixels).map(Arc::new);
    PipAction { index, title: a.title.clone(), description: a.content_description.clone(), enabled: a.enabled, show_icon: a.should_show_icon, icon }
}

impl TaskService {
    /// What the shell draws for `task`: `None` when it is not the picture-in-picture task.
    pub(crate) fn pip_window_in(st: &State, task: TaskId) -> Option<PipWindow> {
        let core = &st.core.0;
        if !core.task_in_pip(task) {
            return None;
        }
        let top = core.top_activity(task)?;
        let params = core.activity_pip_params(top).unwrap_or_default();
        let cfg = core.task_configuration(task)?;
        let b = cfg.bounds;
        let aspect = {
            let r = params.aspect_ratio_float();
            if r.is_finite() && r > 0.0 { r } else { (b[2] - b[0]).max(1) as f32 / (b[3] - b[1]).max(1) as f32 }
        };
        let actions = params.action_list().iter().enumerate().map(|(i, a)| shell_action(i as u32, a, &st.x)).collect();
        let close_action = params.close_action.as_ref().map(|a| shell_action(u32::MAX, a, &st.x));
        Some(PipWindow {
            task,
            package: core.activity_component(top).map(|c| c.package).unwrap_or_default(),
            bounds: b,
            aspect,
            title: params.title.clone(),
            subtitle: params.subtitle.clone(),
            actions,
            close_action,
            stashed: core.pip_stashed(task),
            detached: core.pip_config().placement == rbtask::PipPlacement::Detached,
        })
    }

    /// The window the shell shows for `task` right now.
    pub fn pip_window(&self, task: TaskId) -> Option<PipWindow> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::pip_window_in(&st, task)
    }

    /// The picture-in-picture task, if any.
    pub fn pinned_task(&self) -> Option<TaskId> {
        self.with_core(|c| c.pinned_task())
    }

    /// Frees the icons and intents no activity's params refer to any more.
    pub(crate) fn pip_gc(st: &mut State) {
        if st.x.pip.actions.is_empty() {
            return;
        }
        let mut live: HashSet<u64> = HashSet::new();
        for a in st.core.0.all_activities() {
            if let Some(p) = st.core.0.activity_pip_params(a) {
                live.extend(p.actions.iter().flatten().map(|x| x.action));
                live.extend(p.close_action.iter().map(|x| x.action));
            }
        }
        st.x.pip.actions.retain(|k, _| live.contains(k));
    }

    /// `IActivityClientController.enterPictureInPictureMode`.
    pub fn enter_picture_in_picture_mode(&self, token: ActivityToken, params: &WirePip) -> Result<bool, Status> {
        let r = self.with_state(|st| {
            let p = params_from_wire(&mut st.x, params);
            let r = st.core.0.enter_picture_in_picture_mode(token, p);
            Self::pip_gc(st);
            r
        });
        r.map_err(task_error)
    }

    /// `IActivityClientController.setPictureInPictureParams`.
    pub fn set_picture_in_picture_params(&self, token: ActivityToken, params: &WirePip) -> Result<(), Status> {
        let r: Result<(), TaskError> = self.with_state(|st| {
            let p = params_from_wire(&mut st.x, params);
            let r = st.core.0.set_picture_in_picture_params(token, p);
            Self::pip_gc(st);
            r
        });
        r.map_err(task_error)
    }

    /// `IActivityClientController.setShouldDockBigOverlays`.
    pub fn set_should_dock_big_overlays(&self, token: ActivityToken, v: bool) {
        self.with_state(|st| st.core.0.set_should_dock_big_overlays(token, v));
    }

    /// The system asks the activity of `task` (its top one) to enter PiP (a shell gesture / button): `ActivityClientController.requestPictureInPictureMode`.
    pub fn request_picture_in_picture_mode(&self, task: TaskId) -> bool {
        self.with_state(|st| match st.core.0.top_activity(task) {
            Some(a) => st.core.0.request_picture_in_picture_mode(a),
            None => false,
        })
    }

    /// *Expand* of the PiP window: the activity returns to full screen.
    pub fn pip_expand(&self, task: TaskId) -> bool {
        self.with_state(|st| st.core.0.pip_expand(task))
    }

    /// *Close* of the PiP window: the activity finishes.
    pub fn pip_close(&self, task: TaskId) -> bool {
        self.with_state(|st| st.core.0.pip_close(task))
    }

    /// The user moved or resized the PiP window (`bounds` in display pixels).
    pub fn pip_set_bounds(&self, task: TaskId, bounds: [i32; 4]) -> bool {
        self.with_state(|st| {
            st.x.task_cfg.remove(&task);
            let ok = st.core.0.pip_set_bounds(task, bounds);
            if let Some(c) = st.core.0.task_configuration(task) {
                st.x.task_cfg.insert(task, c);
            }
            ok
        })
    }

    /// `PictureInPictureUiState.isStashed` (the window was pushed to the screen edge).
    pub fn pip_set_stashed(&self, task: TaskId, stashed: bool) -> bool {
        self.with_state(|st| st.core.0.pip_set_stashed(task, stashed))
    }

    /// The user pressed the action `index` of the PiP window (`u32::MAX`: the close action): `RemoteAction.getActionIntent().send()`.
    /// Returns whether an enabled action existed and was sent.
    pub fn pip_invoke_action(&self, task: TaskId, index: u32) -> bool {
        let target: Option<BinderRef> = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let core = &st.core.0;
            let a = core.top_activity(task).filter(|_| core.task_in_pip(task)).and_then(|a| core.activity_pip_params(a));
            a.and_then(|p| {
                let act = if index == u32::MAX { p.close_action.clone() } else { p.action_list().get(index as usize).cloned() };
                act.filter(|a| a.enabled).and_then(|a| st.x.pip.actions.get(&a.action).and_then(|w| w.action_intent.clone()))
            })
        };
        let Some(t) = target else { return false };
        // `IIntentSender.send(code 0, no fill-in, no resolved type, no allowlist token, no finish receiver, no permission, no options)`
        let mut d = Parcel::new();
        d.write_interface_token(IINTENT_SENDER);
        d.write_i32(0);
        d.write_i32(0); // intent: null typed object
        d.write_string16(None);
        d.write_strong_binder(None);
        d.write_strong_binder(None);
        d.write_string16(None);
        d.write_i32(0); // options: null
        t.0.transact(IINTENT_SENDER_SEND, &d, FLAG_ONEWAY).is_ok()
    }
}
