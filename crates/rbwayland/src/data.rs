//! Clipboard and drag and drop on the compositor's side: selections of other clients (read), our own selections (published) and
//! drops of other clients' drags on our windows. The policy (what Android may publish, what Linux may paste) is not here: it is
//! `rbdesk::clip`, which plugs in through [`DataSink`] and the [`crate::runner::Handle`] calls.
//!
//! Mechanisms, best first (`DataMode`):
//!
//! 1. `ext_data_control_manager_v1` / `zwlr_data_control_manager_v1`: a device on the seat that needs **no focus**; selection changes
//!    of every client arrive as offers, the primary selection too.
//! 2. `wl_data_device_manager` (+ `zwp_primary_selection_device_manager_v1` when offered): the core protocol. The compositor sends the
//!    selection only to the client with keyboard focus and accepts `set_selection` with a serial of an input event, so it works
//!    while one of our windows has the focus (`DataState::set_focus`); a selection set while no window has it waits for the focus.
//!
//! Drag and drop of OTHER clients onto our windows always uses the core `wl_data_device` (any mode): `enter` / `motion` / `leave` /
//! `drop` become [`DataSink`] calls in window pixels; at `drop` the data of the types the sink wanted is read on a helper thread and
//! handed over in one piece ([`DataSink::dropped`]), then the drag is finished (`wl_data_offer.finish`).
//!
//! Every offer of a selection of ours carries the marker type [`OWN_MARKER_PREFIX`]`<token>`: when the compositor echoes our own
//! selection back as an offer, the sink can tell (`OfferInfo::own`).

use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::conn::{Connection, Error, Event, Global};
use crate::proto;
use crate::wire::Value;

/// MIME type added to every offer of ours: `x-rubisco.rbandroid.token.<token>`.
pub const OWN_MARKER_PREFIX: &str = "x-rubisco.rbandroid.token.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Selection {
    Clipboard,
    Primary,
}

impl Selection {
    fn idx(self) -> usize {
        match self {
            Selection::Clipboard => 0,
            Selection::Primary => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DataMode {
    /// No clipboard device (no manager, or no seat).
    #[default]
    None,
    ExtControl,
    WlrControl,
    /// `wl_data_device` (needs the keyboard focus of one of our windows).
    DataDevice,
}

/// What the bridge can count on (read it after the compositor is up: `Handle::data_caps`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DataCaps {
    pub mode: DataMode,
    pub primary: bool,
    /// Drops from other clients onto our windows (`wl_data_device` bound).
    pub dnd: bool,
}

/// A selection of another client (or ours echoed back).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferInfo {
    /// Names the offer in `Handle::read_offer` while it is current.
    pub oid: u64,
    pub mimes: Vec<String>,
    /// One of our own sources (carries our marker type): the echo of what we published.
    pub own: bool,
}

/// The data of a selection of ours, read lazily by a helper thread when a client pastes.
pub trait DataSource: Send + Sync {
    fn mimes(&self) -> Vec<String>;
    /// The bytes of `mime` (`None`: refuse, the pipe is closed empty).
    fn data(&self, mime: &str) -> Option<Vec<u8>>;
}

/// A source made of ready bytes.
pub struct StaticSource(pub Vec<(String, Vec<u8>)>);

impl DataSource for StaticSource {
    fn mimes(&self) -> Vec<String> {
        self.0.iter().map(|(m, _)| m.clone()).collect()
    }
    fn data(&self, mime: &str) -> Option<Vec<u8>> {
        self.0.iter().find(|(m, _)| m == mime).map(|(_, d)| d.clone())
    }
}

/// The bridge's end. Called on the dispatch thread: return quickly, never call back into this crate from inside.
pub trait DataSink: Send + Sync {
    /// Another client set (or cleared, `None`) the selection.
    fn selection_changed(&self, _sel: Selection, _offer: Option<OfferInfo>) {}
    /// Our source `token` of `sel` was replaced by another client (it is no longer the selection).
    fn source_cancelled(&self, _sel: Selection, _token: u64) {}
    /// A drag from another client entered `task`'s window at (x, y) window pixels; true = a drop would be taken.
    fn drag_enter(&self, _task: i32, _x: f32, _y: f32, _mimes: &[String]) -> bool {
        false
    }
    fn drag_motion(&self, _task: i32, _x: f32, _y: f32) {}
    fn drag_leave(&self, _task: i32) {}
    /// The drag was dropped on `task`: the data of the wanted types (`DROP_WANTED`, in that preference, only those the source offers).
    /// Called on a helper thread. Return true when the data was taken (the drag then finishes with the `copy` action).
    fn dropped(&self, _task: i32, _x: f32, _y: f32, _data: Vec<(String, Vec<u8>)>) -> bool {
        false
    }
}

/// The types a drop is read in: file lists first, then text.
pub const DROP_WANTED: &[&str] = &["text/uri-list", "text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "text/html"];

/// Largest drop payload read per type.
pub const DROP_LIMIT: usize = 4 << 20;

/// Commands from [`crate::runner::Handle`] and the helper threads to the dispatch thread.
pub(crate) enum DataCmd {
    Set { sel: Selection, token: u64, source: Arc<dyn DataSource> },
    Clear(Selection),
    Receive { oid: u64, mime: String, reply: Sender<Result<OwnedFd, String>> },
    /// A drop was read (or failed): finish the drag.
    DropDone { oid: u64, accepted: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    Control,
    Core,
    Primary,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Device,
    Source,
    Offer,
}

fn classify(name: &str) -> Option<(Family, Part)> {
    Some(match name {
        "ext_data_control_device_v1" | "zwlr_data_control_device_v1" => (Family::Control, Part::Device),
        "ext_data_control_source_v1" | "zwlr_data_control_source_v1" => (Family::Control, Part::Source),
        "ext_data_control_offer_v1" | "zwlr_data_control_offer_v1" => (Family::Control, Part::Offer),
        "wl_data_device" => (Family::Core, Part::Device),
        "wl_data_source" => (Family::Core, Part::Source),
        "wl_data_offer" => (Family::Core, Part::Offer),
        "zwp_primary_selection_device_v1" => (Family::Primary, Part::Device),
        "zwp_primary_selection_source_v1" => (Family::Primary, Part::Source),
        "zwp_primary_selection_offer_v1" => (Family::Primary, Part::Offer),
        _ => return None,
    })
}

/// True when the event is one of this module's.
pub(crate) fn handles(iface: &str) -> bool {
    classify(iface).is_some()
}

#[derive(Debug)]
struct OfferRec {
    family: Family,
    mimes: Vec<String>,
}

struct SrcRec {
    id: u32,
    token: u64,
    source: Arc<dyn DataSource>,
}

struct Pending {
    sel: Selection,
    token: u64,
    source: Arc<dyn DataSource>,
}

struct Drag {
    offer: u32,
    oid: u64,
    task: i32,
    serial: u32,
    pos: (f32, f32),
    accepted: bool,
    mime: Option<String>,
}

/// What `DataState` needs to know about the presenter to translate an event.
pub(crate) struct Ctx<'a> {
    pub task_of_surface: &'a dyn Fn(u32) -> Option<i32>,
    /// window coordinates (logical, fractional) of the task's surface -> Android window pixels
    pub to_px: &'a dyn Fn(i32, (f64, f64)) -> (f32, f32),
    pub sink: Option<&'a Arc<dyn DataSink>>,
}

pub(crate) struct DataState {
    pub caps: DataCaps,
    ctl: Option<ControlBind>,
    core_mgr: u32,
    core_dev: u32,
    prim_mgr: u32,
    prim_dev: u32,
    offers: HashMap<u32, OfferRec>,
    /// current selection offer: (oid, wayland id)
    current: [Option<(u64, u32)>; 2],
    gens: HashMap<u64, u32>,
    next_gen: u64,
    sources: [Option<SrcRec>; 2],
    pending: [Option<Pending>; 2],
    focused: bool,
    /// whether the focus is tracked at all (a keyboard object exists): without it `DataDevice` sets are tried at once
    focus_known: bool,
    drag: Option<Drag>,
    /// how to reach the dispatch thread from helper threads
    tx: Option<(Sender<crate::runner::Cmd>, Arc<crate::runner::Waker>)>,
}

#[derive(Clone, Copy)]
struct ControlBind {
    ext: bool,
    mgr: u32,
    dev: u32,
}

impl DataState {
    pub fn new() -> DataState {
        DataState {
            caps: DataCaps::default(),
            ctl: None,
            core_mgr: 0,
            core_dev: 0,
            prim_mgr: 0,
            prim_dev: 0,
            offers: HashMap::new(),
            current: [None, None],
            gens: HashMap::new(),
            next_gen: 1,
            sources: [None, None],
            pending: [None, None],
            focused: false,
            focus_known: false,
            drag: None,
            tx: None,
        }
    }

    pub fn set_channel(&mut self, tx: Sender<crate::runner::Cmd>, waker: Arc<crate::runner::Waker>) {
        self.tx = Some((tx, waker));
    }

    /// Forgets every compositor object (connection lost).
    pub fn reset(&mut self) {
        let (tx, caps_focus) = (self.tx.take(), self.focus_known);
        let _ = caps_focus;
        *self = DataState::new();
        self.tx = tx;
    }

    /// Binds what the compositor offers. `seat` is the bound `wl_seat` (0 = none).
    pub fn bind(&mut self, conn: &mut Connection, seat: u32, want_dnd: bool) -> Result<(), Error> {
        if seat == 0 {
            return Ok(());
        }
        let find = |conn: &Connection, n: &str| -> Option<Global> { conn.find_global(n).cloned() };
        let disabled = std::env::var("RB_CLIP_MODE").ok();
        let want = |m: &str| disabled.as_deref().is_none_or(|d| d == "auto" || d == m);
        if want("ext") {
            if let Some(g) = find(conn, "ext_data_control_manager_v1") {
                let mgr = conn.bind(&g, &proto::ext_data_control_manager_v1::INTERFACE, 1)?;
                let dev = conn.create(mgr, proto::ext_data_control_manager_v1::req::GET_DATA_DEVICE, &proto::ext_data_control_device_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(seat)])?;
                self.ctl = Some(ControlBind { ext: true, mgr, dev });
                self.caps.mode = DataMode::ExtControl;
                self.caps.primary = true;
            }
        }
        if self.ctl.is_none() && want("wlr") {
            if let Some(g) = find(conn, "zwlr_data_control_manager_v1") {
                let v = g.version.min(2);
                let mgr = conn.bind(&g, &proto::zwlr_data_control_manager_v1::INTERFACE, v)?;
                let dev = conn.create(mgr, proto::zwlr_data_control_manager_v1::req::GET_DATA_DEVICE, &proto::zwlr_data_control_device_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(seat)])?;
                self.ctl = Some(ControlBind { ext: false, mgr, dev });
                self.caps.mode = DataMode::WlrControl;
                self.caps.primary = v >= 2;
            }
        }
        if (want_dnd || self.ctl.is_none()) && want("core") {
            if let Some(g) = find(conn, "wl_data_device_manager") {
                let mgr = conn.bind(&g, &proto::wl_data_device_manager::INTERFACE, g.version.min(3))?;
                let dev = conn.create(mgr, proto::wl_data_device_manager::req::GET_DATA_DEVICE, &proto::wl_data_device::INTERFACE, |id| vec![Value::NewId(id), Value::Object(seat)])?;
                self.core_mgr = mgr;
                self.core_dev = dev;
                self.caps.dnd = want_dnd;
                if self.ctl.is_none() {
                    self.caps.mode = DataMode::DataDevice;
                }
            }
        }
        if self.ctl.is_none() && self.core_dev != 0 {
            if let Some(g) = find(conn, "zwp_primary_selection_device_manager_v1") {
                let mgr = conn.bind(&g, &proto::zwp_primary_selection_device_manager_v1::INTERFACE, 1)?;
                let dev = conn.create(mgr, proto::zwp_primary_selection_device_manager_v1::req::GET_DEVICE, &proto::zwp_primary_selection_device_v1::INTERFACE, |id| vec![Value::NewId(id), Value::Object(seat)])?;
                self.prim_mgr = mgr;
                self.prim_dev = dev;
                self.caps.primary = true;
            }
        }
        Ok(())
    }

    /// The keyboard focus of one of our windows came or went (`known`: a keyboard object tracks it).
    pub fn set_focus(&mut self, conn: &mut Connection, focused: bool, known: bool, serial: u32) -> Result<(), Error> {
        self.focused = focused;
        self.focus_known = known;
        self.serial_arrived(conn, serial)
    }

    /// `serial`: the latest input serial of ours (0 = none). The core protocol needs a REAL one: compositors built on wlroots ignore a
    /// `set_selection` whose serial is not newer than the current selection's, and a made-up one would make them ignore every later
    /// real client. So without input events of our own a selection waits (`pending`) for the first serial.
    fn can_set_now(&self, serial: u32) -> bool {
        match self.caps.mode {
            DataMode::ExtControl | DataMode::WlrControl => true,
            DataMode::DataDevice => (self.focused || !self.focus_known) && serial != 0,
            DataMode::None => false,
        }
    }

    /// A new input serial exists (button, key, touch, keyboard enter): a waiting selection can be set.
    pub fn serial_arrived(&mut self, conn: &mut Connection, serial: u32) -> Result<(), Error> {
        if self.caps.mode == DataMode::DataDevice && serial != 0 && (self.focused || !self.focus_known) {
            for i in 0..2 {
                if let Some(p) = self.pending[i].take() {
                    self.apply_set(conn, p, serial)?;
                }
            }
        }
        Ok(())
    }

    // ---- commands ----------------------------------------------------------------------------------------------------

    pub fn command(&mut self, conn: &mut Connection, cmd: DataCmd, serial: u32) -> Result<(), Error> {
        match cmd {
            DataCmd::Set { sel, token, source } => {
                if sel == Selection::Primary && !self.caps.primary {
                    return Ok(());
                }
                let p = Pending { sel, token, source };
                if self.can_set_now(serial) {
                    self.apply_set(conn, p, serial)?;
                } else if self.caps.mode != DataMode::None {
                    self.pending[sel.idx()] = Some(p);
                }
            }
            DataCmd::Clear(sel) => {
                self.pending[sel.idx()] = None;
                if self.sources[sel.idx()].is_some() && self.can_set_now(serial) {
                    self.set_selection_request(conn, sel, 0, serial)?;
                    if let Some(old) = self.sources[sel.idx()].take() {
                        self.destroy_source(conn, old.id)?;
                    }
                }
            }
            DataCmd::Receive { oid, mime, reply } => {
                let r = self.receive(conn, oid, &mime);
                let _ = reply.send(r);
            }
            DataCmd::DropDone { oid, accepted } => self.finish_drop(conn, oid, accepted)?,
        }
        Ok(())
    }

    fn src_iface_parts(&self, sel: Selection) -> (Family, u32) {
        match (self.caps.mode, sel) {
            (DataMode::ExtControl | DataMode::WlrControl, _) => (Family::Control, self.ctl.map_or(0, |c| c.mgr)),
            (_, Selection::Primary) => (Family::Primary, self.prim_mgr),
            _ => (Family::Core, self.core_mgr),
        }
    }

    fn apply_set(&mut self, conn: &mut Connection, p: Pending, serial: u32) -> Result<(), Error> {
        let (fam, mgr) = self.src_iface_parts(p.sel);
        if mgr == 0 {
            return Ok(());
        }
        let mut mimes = p.source.mimes();
        mimes.push(format!("{OWN_MARKER_PREFIX}{}", p.token));
        let src = match fam {
            Family::Control => {
                let ext = self.ctl.is_some_and(|c| c.ext);
                let iface = if ext { &proto::ext_data_control_source_v1::INTERFACE } else { &proto::zwlr_data_control_source_v1::INTERFACE };
                conn.create(mgr, 0, iface, |id| vec![Value::NewId(id)])?
            }
            Family::Core => conn.create(mgr, proto::wl_data_device_manager::req::CREATE_DATA_SOURCE, &proto::wl_data_source::INTERFACE, |id| vec![Value::NewId(id)])?,
            Family::Primary => conn.create(mgr, proto::zwp_primary_selection_device_manager_v1::req::CREATE_SOURCE, &proto::zwp_primary_selection_source_v1::INTERFACE, |id| vec![Value::NewId(id)])?,
        };
        for m in &mimes {
            conn.request(src, 0, vec![Value::str(m)])?; // `offer` is request 0 of every source
        }
        self.set_selection_request(conn, p.sel, src, serial)?;
        if let Some(old) = self.sources[p.sel.idx()].replace(SrcRec { id: src, token: p.token, source: p.source }) {
            self.destroy_source(conn, old.id)?;
        }
        Ok(())
    }

    fn destroy_source(&mut self, conn: &mut Connection, id: u32) -> Result<(), Error> {
        if conn.is_alive(id) {
            conn.request(id, 1, vec![])?; // `destroy` is request 1 of every source
        }
        Ok(())
    }

    fn set_selection_request(&mut self, conn: &mut Connection, sel: Selection, src: u32, serial: u32) -> Result<(), Error> {
        match (self.caps.mode, sel) {
            (DataMode::ExtControl | DataMode::WlrControl, Selection::Clipboard) => {
                let c = self.ctl.unwrap();
                conn.request(c.dev, 0, vec![Value::Object(src)])
            }
            (DataMode::ExtControl | DataMode::WlrControl, Selection::Primary) => {
                let c = self.ctl.unwrap();
                conn.request(c.dev, 2, vec![Value::Object(src)])
            }
            (DataMode::DataDevice, Selection::Clipboard) => conn.request(self.core_dev, proto::wl_data_device::req::SET_SELECTION, vec![Value::Object(src), Value::Uint(serial)]),
            (DataMode::DataDevice, Selection::Primary) if self.prim_dev != 0 => conn.request(self.prim_dev, proto::zwp_primary_selection_device_v1::req::SET_SELECTION, vec![Value::Object(src), Value::Uint(serial)]),
            _ => Ok(()),
        }
    }

    fn receive(&mut self, conn: &mut Connection, oid: u64, mime: &str) -> Result<OwnedFd, String> {
        let Some(&id) = self.gens.get(&oid) else { return Err("the offer is no longer current".into()) };
        let Some(rec) = self.offers.get(&id) else { return Err("the offer is gone".into()) };
        if !rec.mimes.iter().any(|m| m == mime) {
            return Err(format!("the offer has no {mime}"));
        }
        let op = if rec.family == Family::Core { proto::wl_data_offer::req::RECEIVE } else { 0 };
        let (r, w) = pipe().map_err(|e| e.to_string())?;
        conn.request(id, op, vec![Value::str(mime), Value::Fd(w)]).map_err(|e| e.to_string())?;
        Ok(r)
    }

    // ---- events ------------------------------------------------------------------------------------------------------

    pub fn on_event(&mut self, conn: &mut Connection, ev: &Event, cx: &Ctx) -> Result<(), Error> {
        let Some((fam, part)) = classify(ev.iface.name) else { return Ok(()) };
        match part {
            Part::Offer => {
                // `offer(mime)` is event 0 of every offer interface
                if ev.opcode == 0 {
                    if let Some(o) = self.offers.get_mut(&ev.object) {
                        o.mimes.push(ev.str(0).to_string());
                    }
                }
            }
            Part::Source => self.on_source_event(conn, ev, fam, cx)?,
            Part::Device => self.on_device_event(conn, ev, fam, cx)?,
        }
        Ok(())
    }

    fn on_source_event(&mut self, conn: &mut Connection, ev: &Event, fam: Family, cx: &Ctx) -> Result<(), Error> {
        let (send_op, cancelled_op) = if fam == Family::Core { (proto::wl_data_source::ev::SEND, proto::wl_data_source::ev::CANCELLED) } else { (0, 1) };
        let Some(i) = (0..2).find(|&i| self.sources[i].as_ref().is_some_and(|s| s.id == ev.object)) else {
            return Ok(());
        };
        if ev.opcode == send_op {
            let mime = ev.str(0).to_string();
            let fd = match ev.args.get(1) {
                Some(Value::Fd(f)) => f.try_clone().ok(),
                _ => None,
            };
            if let (Some(fd), Some(s)) = (fd, self.sources[i].as_ref()) {
                let source = s.source.clone();
                std::thread::Builder::new().name("rbwl-data-send".into()).spawn(move || write_out(fd, source.data(&mime))).ok();
            }
        } else if ev.opcode == cancelled_op {
            let s = self.sources[i].take().unwrap();
            self.destroy_source(conn, s.id)?;
            if let Some(sink) = cx.sink {
                sink.source_cancelled(if i == 0 { Selection::Clipboard } else { Selection::Primary }, s.token);
            }
        }
        Ok(())
    }

    fn on_device_event(&mut self, conn: &mut Connection, ev: &Event, fam: Family, cx: &Ctx) -> Result<(), Error> {
        use proto::wl_data_device::ev as core;
        let is_core_dev = fam == Family::Core;
        // data_offer: event 0 of every device
        if ev.opcode == 0 {
            if let Some(Value::NewId(id)) = ev.args.first() {
                self.offers.insert(*id, OfferRec { family: fam, mimes: vec![] });
            }
            return Ok(());
        }
        match fam {
            Family::Control => match ev.opcode {
                1 => self.selection_event(conn, Selection::Clipboard, ev.u32(0), cx)?, // selection(offer)
                2 => {
                    // finished: the device is dead (the seat went away); forget it, nothing to destroy
                    self.ctl = None;
                    self.caps.mode = DataMode::None;
                }
                3 => self.selection_event(conn, Selection::Primary, ev.u32(0), cx)?, // primary_selection(offer)
                _ => {}
            },
            Family::Primary => {
                if ev.opcode == 1 {
                    self.selection_event(conn, Selection::Primary, ev.u32(0), cx)?;
                }
            }
            Family::Core => match ev.opcode {
                core::SELECTION => {
                    if self.caps.mode == DataMode::DataDevice {
                        self.selection_event(conn, Selection::Clipboard, ev.u32(0), cx)?;
                    } else if ev.u32(0) != 0 {
                        self.drop_offer(conn, ev.u32(0))?; // the control device carries the selection
                    }
                }
                core::ENTER => self.drag_enter(conn, ev, cx)?,
                core::MOTION => {
                    if let Some(d) = self.drag.as_mut() {
                        let at = (ev.args.get(1).and_then(Value::as_f64).unwrap_or(0.0), ev.args.get(2).and_then(Value::as_f64).unwrap_or(0.0));
                        d.pos = (cx.to_px)(d.task, at);
                        if let Some(sink) = cx.sink {
                            sink.drag_motion(d.task, d.pos.0, d.pos.1);
                        }
                    }
                }
                core::LEAVE => self.drag_leave(conn, cx)?,
                core::DROP => self.drag_drop(conn, cx)?,
                _ => {}
            },
        }
        let _ = is_core_dev;
        Ok(())
    }

    fn selection_event(&mut self, conn: &mut Connection, sel: Selection, offer: u32, cx: &Ctx) -> Result<(), Error> {
        let i = sel.idx();
        // the previous offer of this selection is done with
        if let Some((oid, id)) = self.current[i].take() {
            self.gens.remove(&oid);
            self.drop_offer(conn, id)?;
        }
        if offer == 0 || !self.offers.contains_key(&offer) {
            if let Some(s) = cx.sink {
                s.selection_changed(sel, None);
            }
            return Ok(());
        }
        let oid = self.next_gen;
        self.next_gen += 1;
        self.current[i] = Some((oid, offer));
        self.gens.insert(oid, offer);
        let mimes = self.offers[&offer].mimes.clone();
        let own = mimes.iter().any(|m| m.starts_with(OWN_MARKER_PREFIX));
        let visible: Vec<String> = mimes.into_iter().filter(|m| !m.starts_with(OWN_MARKER_PREFIX)).collect();
        if let Some(s) = cx.sink {
            s.selection_changed(sel, Some(OfferInfo { oid, mimes: visible, own }));
        }
        Ok(())
    }

    fn drop_offer(&mut self, conn: &mut Connection, id: u32) -> Result<(), Error> {
        if let Some(rec) = self.offers.remove(&id) {
            if conn.is_alive(id) {
                let op = if rec.family == Family::Core { proto::wl_data_offer::req::DESTROY } else { 1 };
                conn.request(id, op, vec![])?;
            }
        }
        Ok(())
    }

    // ---- drag and drop -----------------------------------------------------------------------------------------------

    fn drag_enter(&mut self, conn: &mut Connection, ev: &Event, cx: &Ctx) -> Result<(), Error> {
        let (serial, surface, offer) = (ev.u32(0), ev.u32(1), ev.u32(4));
        // a drag that was never left: forget it
        self.drag_leave(conn, cx)?;
        let Some(task) = (cx.task_of_surface)(surface) else {
            if offer != 0 {
                self.drop_offer(conn, offer)?;
            }
            return Ok(());
        };
        if offer == 0 || !self.offers.contains_key(&offer) {
            return Ok(());
        }
        let at = (ev.args.get(2).and_then(Value::as_f64).unwrap_or(0.0), ev.args.get(3).and_then(Value::as_f64).unwrap_or(0.0));
        let pos = (cx.to_px)(task, at);
        let mimes = self.offers[&offer].mimes.clone();
        let want = DROP_WANTED.iter().find(|w| mimes.iter().any(|m| m == **w)).map(|s| s.to_string());
        let sink_ok = want.is_some() && cx.sink.is_some_and(|s| s.drag_enter(task, pos.0, pos.1, &mimes));
        let oid = self.next_gen;
        self.next_gen += 1;
        let version = conn.version_of(offer).unwrap_or(1);
        if sink_ok {
            if version >= 3 {
                // copy only
                conn.request(offer, proto::wl_data_offer::req::SET_ACTIONS, vec![Value::Uint(proto::wl_data_device_manager::dnd_action::COPY), Value::Uint(proto::wl_data_device_manager::dnd_action::COPY)])?;
            }
            conn.request(offer, proto::wl_data_offer::req::ACCEPT, vec![Value::Uint(serial), Value::str_opt(want.as_deref())])?;
        } else {
            conn.request(offer, proto::wl_data_offer::req::ACCEPT, vec![Value::Uint(serial), Value::Str(None)])?;
        }
        self.drag = Some(Drag { offer, oid, task, serial, pos, accepted: sink_ok, mime: want });
        Ok(())
    }

    fn drag_leave(&mut self, conn: &mut Connection, cx: &Ctx) -> Result<(), Error> {
        if let Some(d) = self.drag.take() {
            if let Some(s) = cx.sink {
                s.drag_leave(d.task);
            }
            self.drop_offer(conn, d.offer)?;
        }
        Ok(())
    }

    fn drag_drop(&mut self, conn: &mut Connection, cx: &Ctx) -> Result<(), Error> {
        let Some(d) = self.drag.as_ref() else { return Ok(()) };
        let (offer, oid, task, pos, accepted) = (d.offer, d.oid, d.task, d.pos, d.accepted);
        let Some(sink) = cx.sink.cloned() else { return Ok(()) };
        if !accepted {
            return Ok(());
        }
        let mimes = self.offers.get(&offer).map(|o| o.mimes.clone()).unwrap_or_default();
        let mut pipes: Vec<(String, OwnedFd)> = vec![];
        for w in DROP_WANTED {
            if mimes.iter().any(|m| m == w) {
                // text types are alternatives of one another: one is enough
                if !pipes.is_empty() && !w.starts_with("text/uri") && pipes.iter().any(|(m, _)| !m.starts_with("text/uri")) {
                    continue;
                }
                let (r, wr) = pipe().map_err(Error::Io)?;
                conn.request(offer, proto::wl_data_offer::req::RECEIVE, vec![Value::str(w), Value::Fd(wr)])?;
                pipes.push((w.to_string(), r));
            }
        }
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("rbwl-data-drop".into())
            .spawn(move || {
                let mut got = vec![];
                for (m, fd) in pipes {
                    if let Ok(b) = read_limited(fd.as_raw_fd(), DROP_LIMIT, Duration::from_secs(5)) {
                        got.push((m, b));
                    }
                }
                let ok = !got.is_empty() && sink.dropped(task, pos.0, pos.1, got);
                if let Some((tx, waker)) = tx {
                    let _ = tx.send(crate::runner::Cmd::Data(DataCmd::DropDone { oid, accepted: ok }));
                    waker.wake();
                }
            })
            .ok();
        Ok(())
    }

    fn finish_drop(&mut self, conn: &mut Connection, oid: u64, accepted: bool) -> Result<(), Error> {
        let Some(d) = self.drag.take_if(|d| d.oid == oid) else { return Ok(()) };
        let _ = (accepted, d.serial, &d.mime);
        if conn.is_alive(d.offer) && conn.version_of(d.offer).unwrap_or(1) >= 3 {
            if accepted {
                conn.request(d.offer, proto::wl_data_offer::req::FINISH, vec![])?;
            } else {
                // an unaccepted drop: the drag is simply over
                conn.request(d.offer, proto::wl_data_offer::req::ACCEPT, vec![Value::Uint(d.serial), Value::Str(None)])?;
            }
        }
        self.drop_offer(conn, d.offer)
    }
}

impl Value {
    pub(crate) fn str_opt(s: Option<&str>) -> Value {
        Value::Str(s.map(|s| s.to_string()))
    }
}

// ---- pipes -----------------------------------------------------------------------------------------------------------

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: pipe2 fills two descriptors on success.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fresh descriptors.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Reads `fd` to EOF, at most `max` bytes (`Err(TooBig)` past that), within `timeout` overall.
pub fn read_limited(fd: RawFd, max: usize, timeout: Duration) -> Result<Vec<u8>, ReadError> {
    let end = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::Timeout);
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut p, 1, left.as_millis().clamp(1, i32::MAX as u128) as i32) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(ReadError::Io(e.to_string()));
        }
        if r == 0 {
            continue;
        }
        // SAFETY: reading into a valid buffer of the stated length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) {
                continue;
            }
            return Err(ReadError::Io(e.to_string()));
        }
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > max {
            return Err(ReadError::TooBig);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    Timeout,
    TooBig,
    /// the offer was replaced meanwhile, the connection is down...
    Gone(String),
    Io(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Timeout => write!(f, "timed out"),
            ReadError::TooBig => write!(f, "too big"),
            ReadError::Gone(s) | ReadError::Io(s) => write!(f, "{s}"),
        }
    }
}

/// Writes `data` (or nothing) to a paste pipe and closes it; never blocks longer than a few seconds on a client that does not read.
fn write_out(fd: OwnedFd, data: Option<Vec<u8>>) {
    let Some(data) = data else { return };
    let raw = fd.as_raw_fd();
    // SAFETY: fcntl on our own descriptor.
    unsafe { libc::fcntl(raw, libc::F_SETFL, libc::fcntl(raw, libc::F_GETFL) | libc::O_NONBLOCK) };
    let end = Instant::now() + Duration::from_secs(10);
    let mut off = 0;
    while off < data.len() {
        // SAFETY: writing from a valid slice.
        let n = unsafe { libc::write(raw, data[off..].as_ptr().cast(), data.len() - off) };
        if n >= 0 {
            off += n as usize;
            continue;
        }
        let e = std::io::Error::last_os_error();
        match e.kind() {
            std::io::ErrorKind::Interrupted => {}
            std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= end {
                    return;
                }
                let mut p = libc::pollfd { fd: raw, events: libc::POLLOUT, revents: 0 };
                // SAFETY: one valid pollfd.
                unsafe { libc::poll(&mut p, 1, 200) };
            }
            _ => return, // EPIPE: the pasting client gave up
        }
    }
}

/// Picks the preferred text type of an offer (`text/plain;charset=utf-8` first).
pub fn pick_text_mime(mimes: &[String]) -> Option<&str> {
    ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"].iter().find_map(|w| mimes.iter().find(|m| m.eq_ignore_ascii_case(w)).map(String::as_str))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_covers_the_three_families() {
        assert_eq!(classify("ext_data_control_offer_v1"), Some((Family::Control, Part::Offer)));
        assert_eq!(classify("zwlr_data_control_device_v1"), Some((Family::Control, Part::Device)));
        assert_eq!(classify("wl_data_source"), Some((Family::Core, Part::Source)));
        assert_eq!(classify("zwp_primary_selection_offer_v1"), Some((Family::Primary, Part::Offer)));
        assert_eq!(classify("wl_seat"), None);
        assert!(handles("wl_data_device") && !handles("wl_surface"));
    }

    #[test]
    fn opcode_tables_match_what_the_code_assumes() {
        use proto::*;
        // generic requests used with literal numbers above
        assert_eq!(ext_data_control_manager_v1::req::CREATE_DATA_SOURCE, 0);
        assert_eq!(ext_data_control_manager_v1::req::GET_DATA_DEVICE, 1);
        assert_eq!(ext_data_control_device_v1::req::SET_SELECTION, 0);
        assert_eq!(ext_data_control_device_v1::req::SET_PRIMARY_SELECTION, 2);
        assert_eq!(ext_data_control_device_v1::ev::SELECTION, 1);
        assert_eq!(ext_data_control_device_v1::ev::PRIMARY_SELECTION, 3);
        assert_eq!((ext_data_control_source_v1::req::OFFER, ext_data_control_source_v1::req::DESTROY), (0, 1));
        assert_eq!((ext_data_control_source_v1::ev::SEND, ext_data_control_source_v1::ev::CANCELLED), (0, 1));
        assert_eq!((ext_data_control_offer_v1::req::RECEIVE, ext_data_control_offer_v1::req::DESTROY), (0, 1));
        assert_eq!(zwlr_data_control_device_v1::req::SET_PRIMARY_SELECTION, 2);
        assert_eq!(zwlr_data_control_device_v1::ev::PRIMARY_SELECTION, 3);
        assert_eq!((zwp_primary_selection_source_v1::req::OFFER, zwp_primary_selection_source_v1::req::DESTROY), (0, 1));
        assert_eq!(zwp_primary_selection_device_v1::ev::SELECTION, 1);
        assert_eq!((wl_data_source::req::OFFER, wl_data_source::req::DESTROY), (0, 1));
        assert_eq!(wl_data_offer::ev::OFFER, 0);
        assert_eq!(zwp_primary_selection_offer_v1::ev::OFFER, 0);
    }

    #[test]
    fn read_limited_reads_to_eof_and_refuses_too_much() {
        let (r, w) = pipe().unwrap();
        let t = std::thread::spawn(move || {
            write_out(w, Some(vec![7u8; 100_000]));
        });
        let got = read_limited(r.as_raw_fd(), 1 << 20, Duration::from_secs(5)).unwrap();
        assert_eq!(got.len(), 100_000);
        t.join().unwrap();
        let (r, w) = pipe().unwrap();
        let t = std::thread::spawn(move || write_out(w, Some(vec![1u8; 200_000])));
        assert_eq!(read_limited(r.as_raw_fd(), 50_000, Duration::from_secs(5)), Err(ReadError::TooBig));
        drop(r);
        t.join().unwrap();
    }

    #[test]
    fn read_limited_times_out_on_a_silent_writer() {
        let (r, _w) = pipe().unwrap();
        assert_eq!(read_limited(r.as_raw_fd(), 10, Duration::from_millis(80)), Err(ReadError::Timeout));
    }

    #[test]
    fn text_type_preference() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pick_text_mime(&m(&["text/html", "text/plain", "text/plain;charset=utf-8"])), Some("text/plain;charset=utf-8"));
        assert_eq!(pick_text_mime(&m(&["STRING", "UTF8_STRING"])), Some("UTF8_STRING"));
        assert_eq!(pick_text_mime(&m(&["image/png"])), None);
    }
}
