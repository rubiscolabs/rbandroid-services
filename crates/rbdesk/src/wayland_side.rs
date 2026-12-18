//! The real Wayland ends of the clipboard bridge and of the drop path: [`WaylandSide`] (`clip::LinuxSide` over `rbwayland::DataHandle`)
//! and [`WaylandSink`] (`rbwayland::DataSink` into the clipboard [`Bridge`] and the [`DropTarget`]).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rbwayland::{DataHandle, DataSink, DataSource, OfferInfo, Selection};

use crate::clip::{Bridge, LinuxOffer, LinuxSide, Offer};
use crate::dnd::{parse_drop, Payload};

pub struct WaylandSide {
    pub data: DataHandle,
}

struct OfferSource(Vec<Offer>);

impl DataSource for OfferSource {
    fn mimes(&self) -> Vec<String> {
        self.0.iter().map(|o| o.mime.clone()).collect()
    }
    fn data(&self, mime: &str) -> Option<Vec<u8>> {
        self.0.iter().find(|o| o.mime == mime).and_then(|o| (o.data)())
    }
}

impl LinuxSide for WaylandSide {
    fn publish(&self, token: u64, offers: Vec<Offer>, primary: bool) {
        let src: Arc<dyn DataSource> = Arc::new(OfferSource(offers));
        self.data.set_selection(Selection::Clipboard, token, src.clone());
        if primary {
            self.data.set_selection(Selection::Primary, token, src);
        }
    }
    fn clear(&self) {
        self.data.clear_selection(Selection::Clipboard);
        self.data.clear_selection(Selection::Primary);
    }
    fn read(&self, offer: u64, mime: &str, max: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        self.data.read_offer(offer, mime, max, timeout).map_err(|e| e.to_string())
    }
}

/// Where a Linux drop ends up (`rbserver::dndglue`).
pub trait DropTarget: Send + Sync {
    /// Does `task` have a window that takes a drag of these types?
    fn enter(&self, task: i32, x: f32, y: f32, mimes: &[String]) -> bool;
    fn motion(&self, task: i32, x: f32, y: f32);
    fn leave(&self, task: i32);
    /// The data arrived; true = the window took it.
    fn dropped(&self, task: i32, x: f32, y: f32, payload: Payload) -> bool;
}

pub struct WaylandSink {
    pub bridge: Arc<OnceLock<Arc<Bridge>>>,
    pub target: Option<Arc<dyn DropTarget>>,
    pub map: Arc<dyn crate::clip::UriMap>,
}

impl DataSink for WaylandSink {
    fn selection_changed(&self, sel: Selection, offer: Option<OfferInfo>) {
        if sel != Selection::Clipboard {
            return; // Android has no primary selection: select-to-copy must not replace the clipboard
        }
        if let Some(b) = self.bridge.get() {
            b.linux_changed(offer.map(|o| LinuxOffer { oid: o.oid, mimes: o.mimes, own: o.own }));
        }
    }

    fn drag_enter(&self, task: i32, x: f32, y: f32, mimes: &[String]) -> bool {
        self.target.as_ref().is_some_and(|t| t.enter(task, x, y, mimes))
    }
    fn drag_motion(&self, task: i32, x: f32, y: f32) {
        if let Some(t) = &self.target {
            t.motion(task, x, y);
        }
    }
    fn drag_leave(&self, task: i32) {
        if let Some(t) = &self.target {
            t.leave(task);
        }
    }
    fn dropped(&self, task: i32, x: f32, y: f32, data: Vec<(String, Vec<u8>)>) -> bool {
        let (Some(t), Some(p)) = (&self.target, parse_drop(&data, &*self.map)) else { return false };
        t.dropped(task, x, y, p)
    }
}
