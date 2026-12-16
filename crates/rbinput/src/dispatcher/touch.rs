//! Touch bookkeeping: which windows currently receive which pointers of which device
//! (`TouchedWindow.cpp`, `TouchState.cpp`). One `TouchState` per display.

use std::collections::{BTreeMap, BTreeSet};

use super::entry::*;
use super::windows::WindowStore;
use crate::event::*;
use crate::window::InputConfig;

#[derive(Clone, Debug, PartialEq)]
pub struct HoveringPointer {
    pub properties: PointerProperties,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Debug, Default)]
struct DeviceState {
    touching: Vec<PointerProperties>,
    pilfering: PointerIds,
    down_time_in_target: Option<Nsecs>,
    hovering: Vec<HoveringPointer>,
}

impl DeviceState {
    fn has_pointers(&self) -> bool {
        !self.touching.is_empty() || !self.hovering.is_empty()
    }
}

/// A window taking part in a touch gesture (identified by window id + token).
#[derive(Clone, Debug)]
pub struct TouchedWindow {
    pub window_id: i32,
    pub token: Option<Token>,
    pub dispatch_mode: DispatchMode,
    pub target_flags: u32,
    /// set when this window transferred the touch to another window but wants to keep forwarding
    pub forwarding_window_token: Option<Token>,
    devices: BTreeMap<DeviceId, DeviceState>,
}

impl TouchedWindow {
    pub fn new(window_id: i32, token: Option<Token>) -> TouchedWindow {
        TouchedWindow {
            window_id,
            token,
            dispatch_mode: DispatchMode::AsIs,
            target_flags: 0,
            forwarding_window_token: None,
            devices: BTreeMap::new(),
        }
    }

    // hovering
    pub fn has_hovering_pointers(&self) -> bool {
        self.devices.values().any(|d| !d.hovering.is_empty())
    }
    pub fn has_hovering_pointers_for(&self, device: DeviceId) -> bool {
        self.devices.get(&device).is_some_and(|d| !d.hovering.is_empty())
    }
    pub fn has_hovering_pointer(&self, device: DeviceId, pointer_id: i32) -> bool {
        self.devices.get(&device).is_some_and(|d| d.hovering.iter().any(|h| h.properties.id == pointer_id))
    }
    pub fn add_hovering_pointer(&mut self, device: DeviceId, p: PointerProperties, x: f32, y: f32) {
        let d = self.devices.entry(device).or_default();
        d.hovering.retain(|h| h.properties.id != p.id);
        d.hovering.push(HoveringPointer { properties: p, x, y });
    }
    pub fn remove_hovering_pointer(&mut self, device: DeviceId, pointer_id: i32) {
        if let Some(d) = self.devices.get_mut(&device) {
            d.hovering.retain(|h| h.properties.id != pointer_id);
            if !d.has_pointers() {
                self.devices.remove(&device);
            }
        }
    }
    pub fn remove_all_hovering_pointers_for_device(&mut self, device: DeviceId) {
        if let Some(d) = self.devices.get_mut(&device) {
            d.hovering.clear();
            if !d.has_pointers() {
                self.devices.remove(&device);
            }
        }
    }

    // touching
    pub fn has_touching_pointer(&self, device: DeviceId, pointer_id: i32) -> bool {
        self.devices.get(&device).is_some_and(|d| d.touching.iter().any(|p| p.id == pointer_id))
    }
    pub fn has_touching_pointers(&self) -> bool {
        self.devices.values().any(|d| !d.touching.is_empty())
    }
    pub fn has_touching_pointers_for(&self, device: DeviceId) -> bool {
        self.devices.get(&device).is_some_and(|d| !d.touching.is_empty())
    }
    pub fn touching_pointers(&self, device: DeviceId) -> Vec<PointerProperties> {
        self.devices.get(&device).map(|d| d.touching.clone()).unwrap_or_default()
    }
    /// `addTouchingPointers`: false (error) if a pointer is already touching this window.
    pub fn add_touching_pointers(&mut self, device: DeviceId, pointers: &[PointerProperties]) -> bool {
        let d = self.devices.entry(device).or_default();
        let mut ok = true;
        for p in pointers {
            if d.touching.iter().any(|t| t.id == p.id) {
                ok = false;
                continue;
            }
            d.touching.push(*p);
        }
        ok
    }
    pub fn remove_touching_pointer(&mut self, device: DeviceId, pointer_id: i32) {
        if let Some(d) = self.devices.get_mut(&device) {
            d.touching.retain(|p| p.id != pointer_id);
            d.pilfering.clear(pointer_id);
            if !d.has_pointers() {
                self.devices.remove(&device);
            }
        }
    }
    pub fn remove_touching_pointers(&mut self, device: DeviceId, ids: PointerIds) {
        if let Some(d) = self.devices.get_mut(&device) {
            d.touching.retain(|p| !ids.test(p.id));
            d.pilfering.0 &= !ids.0;
            if !d.has_pointers() {
                self.devices.remove(&device);
            }
        }
    }
    pub fn remove_all_touching_pointers_for_device(&mut self, device: DeviceId) {
        if let Some(d) = self.devices.get_mut(&device) {
            d.touching.clear();
            d.pilfering = PointerIds(0);
            if !d.has_pointers() {
                self.devices.remove(&device);
            }
        }
    }
    pub fn has_active_stylus(&self) -> bool {
        self.devices.values().any(|d| d.touching.iter().any(|p| is_stylus_tool(p.tool_type)))
    }
    pub fn touching_device_ids(&self) -> BTreeSet<DeviceId> {
        self.devices.iter().filter(|(_, d)| !d.touching.is_empty()).map(|(k, _)| *k).collect()
    }

    // pilfering
    pub fn has_pilfering_pointers(&self, device: DeviceId) -> bool {
        self.devices.get(&device).is_some_and(|d| d.pilfering.any())
    }
    pub fn add_pilfering_pointers(&mut self, device: DeviceId, ids: PointerIds) {
        let d = self.devices.entry(device).or_default();
        d.pilfering.0 |= ids.0;
    }
    pub fn add_pilfering_pointer(&mut self, device: DeviceId, id: i32) {
        self.devices.entry(device).or_default().pilfering.set(id);
    }
    pub fn pilfering_pointers(&self, device: DeviceId) -> PointerIds {
        self.devices.get(&device).map(|d| d.pilfering).unwrap_or_default()
    }
    pub fn all_pilfering_pointers(&self) -> BTreeMap<DeviceId, PointerIds> {
        self.devices.iter().filter(|(_, d)| d.pilfering.any()).map(|(k, d)| (*k, d.pilfering)).collect()
    }

    // down time
    pub fn down_time_in_target(&self, device: DeviceId) -> Option<Nsecs> {
        self.devices.get(&device).and_then(|d| d.down_time_in_target)
    }
    pub fn try_set_down_time_in_target(&mut self, device: DeviceId, down_time: Nsecs) {
        let d = self.devices.entry(device).or_default();
        if d.down_time_in_target.is_none() {
            d.down_time_in_target = Some(down_time);
        }
    }

    /// `eraseHoveringPointersIf`: returns the devices that lost a hovering pointer.
    pub fn erase_hovering_pointers_if(&mut self, mut cond: impl FnMut(&PointerProperties, f32, f32) -> bool) -> Vec<DeviceId> {
        let mut out = Vec::new();
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for dev in ids {
            let d = self.devices.get_mut(&dev).unwrap();
            let before = d.hovering.len();
            d.hovering.retain(|h| !cond(&h.properties, h.x, h.y));
            if d.hovering.len() != before {
                out.push(dev);
            }
            if !d.has_pointers() {
                self.devices.remove(&dev);
            }
        }
        out
    }

    pub fn has_any_pointers(&self) -> bool {
        self.devices.values().any(|d| d.has_pointers())
    }
}

#[derive(Clone, Debug, Default)]
pub struct TouchState {
    pub windows: Vec<TouchedWindow>,
}

impl TouchState {
    pub fn reset(&mut self) {
        self.windows.clear();
    }
    pub fn clear_windows_without_pointers(&mut self) {
        self.windows.retain(|w| w.has_touching_pointers() || w.has_hovering_pointers());
    }
    pub fn has_touching_pointers(&self, device: DeviceId) -> bool {
        self.windows.iter().any(|w| w.has_touching_pointers_for(device))
    }
    pub fn has_hovering_pointers(&self, device: DeviceId) -> bool {
        self.windows.iter().any(|w| w.has_hovering_pointers_for(device))
    }
    pub fn is_down(&self, device: DeviceId) -> bool {
        self.has_touching_pointers(device)
    }
    pub fn remove_touching_pointer(&mut self, device: DeviceId, pointer_id: i32) {
        for w in &mut self.windows {
            w.remove_touching_pointer(device, pointer_id);
        }
        self.clear_windows_without_pointers();
    }
    pub fn remove_touching_pointer_from_window(&mut self, device: DeviceId, pointer_id: i32, window_id: i32) {
        for w in &mut self.windows {
            if w.window_id == window_id {
                w.remove_touching_pointer(device, pointer_id);
                self.clear_windows_without_pointers();
                return;
            }
        }
    }
    pub fn clear_hovering_pointers(&mut self, device: DeviceId) {
        for w in &mut self.windows {
            w.remove_all_hovering_pointers_for_device(device);
        }
        self.clear_windows_without_pointers();
    }
    pub fn remove_hovering_pointer(&mut self, device: DeviceId, pointer_id: i32) {
        for w in &mut self.windows {
            w.remove_hovering_pointer(device, pointer_id);
        }
        self.clear_windows_without_pointers();
    }
    pub fn remove_all_pointers_for_device(&mut self, device: DeviceId) {
        for w in &mut self.windows {
            w.remove_all_hovering_pointers_for_device(device);
            w.remove_all_touching_pointers_for_device(device);
        }
        self.clear_windows_without_pointers();
    }

    /// `addOrUpdateWindow`: false (a logged error in C++) if a pointer was already touching.
    #[allow(clippy::too_many_arguments)]
    pub fn add_or_update_window(
        &mut self,
        window_id: i32,
        token: Option<Token>,
        dispatch_mode: DispatchMode,
        target_flags: u32,
        device: DeviceId,
        touching: &[PointerProperties],
        first_down_time: Option<Nsecs>,
        forwarding: Option<Token>,
    ) -> bool {
        for w in &mut self.windows {
            if w.window_id == window_id {
                w.dispatch_mode = dispatch_mode;
                w.target_flags |= target_flags;
                w.forwarding_window_token = forwarding;
                let ok = w.add_touching_pointers(device, touching);
                if let Some(t) = first_down_time {
                    w.try_set_down_time_in_target(device, t);
                }
                return ok;
            }
        }
        let mut w = TouchedWindow::new(window_id, token);
        w.dispatch_mode = dispatch_mode;
        w.target_flags = target_flags;
        w.forwarding_window_token = forwarding;
        let ok = w.add_touching_pointers(device, touching);
        if let Some(t) = first_down_time {
            w.try_set_down_time_in_target(device, t);
        }
        self.windows.push(w);
        ok
    }

    pub fn add_hovering_pointer_to_window(
        &mut self,
        window_id: i32,
        token: Option<Token>,
        device: DeviceId,
        p: PointerProperties,
        x: f32,
        y: f32,
    ) {
        for w in &mut self.windows {
            if w.window_id == window_id {
                w.add_hovering_pointer(device, p, x, y);
                return;
            }
        }
        let mut w = TouchedWindow::new(window_id, token);
        w.add_hovering_pointer(device, p, x, y);
        self.windows.push(w);
    }

    pub fn remove_window_by_token(&mut self, token: Token) {
        if let Some(i) = self.windows.iter().position(|w| w.token == Some(token)) {
            self.windows.remove(i);
        }
    }

    /// `cancelPointersForPilferingRequest`
    pub fn cancel_pointers_for_pilfering_request(
        &mut self,
        device: DeviceId,
        ids: PointerIds,
        token: Token,
        store: &WindowStore,
    ) {
        for w in &mut self.windows {
            if w.token != Some(token) && !do_not_pilfer(store, w.window_id) {
                w.remove_touching_pointers(device, ids);
            }
        }
        self.clear_windows_without_pointers();
    }

    /// `cancelPointersForNonPilferingWindows`: pointers pilfered by one window are removed from
    /// all other windows (except DO_NOT_PILFER ones).
    pub fn cancel_pointers_for_non_pilfering_windows(&mut self, store: &WindowStore) {
        let mut all: BTreeMap<DeviceId, PointerIds> = BTreeMap::new();
        for w in &self.windows {
            for (dev, ids) in w.all_pilfering_pointers() {
                all.entry(dev).or_default().0 |= ids.0;
            }
        }
        if all.is_empty() {
            return;
        }
        for (dev, all_ids) in all {
            for w in &mut self.windows {
                if do_not_pilfer(store, w.window_id) {
                    continue;
                }
                // pointers pilfered by *other* windows: everything pilfered minus own
                let own = w.pilfering_pointers(dev);
                let others = PointerIds(all_ids.0 & !own.0);
                w.remove_touching_pointers(dev, others);
            }
        }
        self.clear_windows_without_pointers();
    }

    /// First touching window flagged FOREGROUND for `device`.
    pub fn first_foreground_window(&self, device: DeviceId) -> Option<&TouchedWindow> {
        self.windows
            .iter()
            .find(|w| w.has_touching_pointers_for(device) && w.target_flags & tf::FOREGROUND != 0)
    }

    pub fn windows_with_hovering_pointer(&self, device: DeviceId, pointer_id: i32) -> Vec<i32> {
        self.windows
            .iter()
            .filter(|w| w.has_hovering_pointer(device, pointer_id))
            .map(|w| w.window_id)
            .collect()
    }

    pub fn has_active_stylus(&self) -> bool {
        self.windows.iter().any(|w| w.has_active_stylus())
    }

    pub fn find_window(&self, window_id: i32) -> Option<&TouchedWindow> {
        self.windows.iter().find(|w| w.window_id == window_id)
    }
}

fn do_not_pilfer(store: &WindowStore, window_id: i32) -> bool {
    store
        .find_window_by_id(window_id)
        .is_some_and(|w| w.input_config.test(InputConfig::DO_NOT_PILFER))
}
