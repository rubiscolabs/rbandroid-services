//! Conversions between the core's plain types (`rbtask`) and the wire types (`rbabi-*`).
//!
//! The core models only what the task rules read. Everything else an app sent (`Intent` extras, clip
//! data, selector, `ApplicationInfo` of the target...) must reach the app unchanged, so the service
//! keeps the original wire objects on the side: an [`IntentTable`] keyed by a handle carried in the
//! core intent's opaque `extras` field, and a cache of wire `ActivityInfo`s keyed by component.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rbabi_app::{
    ActivityInfo as WireInfo, Configuration as WireConfig, LocaleList, UI_MODE_NIGHT_NO, UI_MODE_NIGHT_YES,
    UI_MODE_TYPE_NORMAL,
};
use rbabi_base::Rect;
use rbabi_intent::{ComponentName as WireComponent, Intent as WireIntent, Uri};
use rbtask::{
    ActivityInfo as CoreInfo, ComponentName as CoreComponent, Configuration as CoreConfig, DocumentLaunchMode,
    Intent as CoreIntent, LaunchMode,
};

pub fn comp_to_core(c: &WireComponent) -> CoreComponent {
    CoreComponent::new(c.package_name(), c.class_name())
}

pub fn comp_to_wire(c: &CoreComponent) -> WireComponent {
    WireComponent::new(c.package.clone(), c.class.clone())
}

/// The component of a wire `ActivityInfo` (`packageName` + `name`).
pub fn info_component(i: &WireInfo) -> CoreComponent {
    CoreComponent::new(
        i.component.item.package_name.as_deref().unwrap_or(""),
        i.component.item.name.as_deref().unwrap_or(""),
    )
}

/// Derives the core's `ActivityInfo` from the wire one (what `ActivityRecord` reads from `ActivityInfo`
/// and `ApplicationInfo`). `translucent` comes from the package manager (theme resolution).
pub fn info_to_core(w: &WireInfo, translucent: bool) -> CoreInfo {
    let comp = info_component(w);
    let pkg = comp.package.clone();
    let mut c = CoreInfo::new(&comp.package, &comp.class, w.component.application_info.uid);
    c.target_activity = w.target_activity.clone();
    c.task_affinity = w.task_affinity.clone().unwrap_or_else(|| pkg.clone());
    c.process_name = w
        .component
        .process_name
        .clone()
        .or_else(|| w.component.application_info.process_name.clone())
        .unwrap_or(pkg);
    c.launch_mode = match w.launch_mode {
        1 => LaunchMode::SingleTop,
        2 => LaunchMode::SingleTask,
        3 => LaunchMode::SingleInstance,
        4 => LaunchMode::SingleInstancePerTask,
        _ => LaunchMode::Multiple,
    };
    c.document_launch_mode = match w.document_launch_mode {
        1 => DocumentLaunchMode::IntoExisting,
        2 => DocumentLaunchMode::Always,
        3 => DocumentLaunchMode::Never,
        _ => DocumentLaunchMode::None,
    };
    c.flags = w.flags as u32;
    c.config_changes = w.config_changes as u32;
    c.screen_orientation = w.screen_orientation;
    c.resize_mode = w.resize_mode;
    c.exported = w.component.exported;
    c.permission = w.permission.clone();
    c.translucent = translucent;
    c
}

/// `Intent` side table: the core intent carries an 8-byte handle in `extras`.
#[derive(Default)]
pub struct IntentTable {
    next: u64,
    map: Arc<Mutex<HashMap<u64, Arc<WireIntent>>>>,
}

/// Read access to an [`IntentTable`] from code that runs under the service lock (the activity result observer): the core's
/// intents are 8-byte handles, this gives the wire intent back.
#[derive(Clone)]
pub struct IntentLookup(Arc<Mutex<HashMap<u64, Arc<WireIntent>>>>);

impl IntentLookup {
    /// The wire intent a core intent stands for (as stored when it was sent; the core's own later changes are not laid over it).
    pub fn get(&self, c: &CoreIntent) -> Option<Arc<WireIntent>> {
        let h = handle_of(c)?;
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&h).cloned()
    }
}

fn handle_of(c: &CoreIntent) -> Option<u64> {
    let b: [u8; 8] = c.extras.as_slice().try_into().ok()?;
    Some(u64::from_le_bytes(b))
}

impl IntentTable {
    pub fn len(&self) -> usize {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Stores `w` and returns the core intent that stands for it.
    pub fn to_core(&mut self, w: &WireIntent) -> CoreIntent {
        self.next += 1;
        let id = self.next;
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Arc::new(w.clone()));
        let categories: BTreeSet<String> = w.categories().iter().map(String::from).collect();
        CoreIntent {
            action: w.action.clone(),
            data: w.data.as_ref().map(|u| u.to_string()),
            mime_type: w.mime_type.clone(),
            identifier: w.identifier.clone(),
            package: w.package.clone(),
            component: w.component.as_ref().map(comp_to_core),
            categories,
            flags: w.flags as u32,
            extras: id.to_le_bytes().to_vec(),
        }
    }

    /// The wire intent for a core intent: the stored original with the fields the core may have changed
    /// (flags, component, ...) laid over it. A core intent the table has never seen (made by the core
    /// itself) is built from its fields.
    pub fn to_wire(&self, c: &CoreIntent) -> WireIntent {
        let mut w = match handle_of(c).and_then(|h| self.map.lock().unwrap_or_else(|e| e.into_inner()).get(&h).cloned()) {
            Some(orig) => (*orig).clone(),
            None => WireIntent::new(),
        };
        w.action = c.action.clone();
        w.mime_type = c.mime_type.clone();
        w.identifier = c.identifier.clone();
        w.package = c.package.clone();
        w.component = c.component.as_ref().map(comp_to_wire);
        w.flags = c.flags as i32;
        let cur: Option<String> = w.data.as_ref().map(|u| u.to_string());
        if cur != c.data {
            w.data = c.data.as_deref().map(Uri::parse);
        }
        let want: BTreeSet<&str> = c.categories.iter().map(|s| s.as_str()).collect();
        let have: BTreeSet<String> = w.categories().iter().map(String::from).collect();
        if have.iter().map(|s| s.as_str()).collect::<BTreeSet<_>>() != want {
            for h in have {
                w.remove_category(&h);
            }
            for c in want {
                w.add_category(c);
            }
        }
        w
    }

    /// A shareable read handle on the table.
    pub fn lookup(&self) -> IntentLookup {
        IntentLookup(self.map.clone())
    }

    /// Mark-and-sweep: keeps only the handles in `live`.
    pub fn retain(&mut self, live: &HashSet<u64>) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| live.contains(k));
    }
}

/// The handle a core intent refers to (for the sweep).
pub fn intent_handle(c: &CoreIntent) -> Option<u64> {
    handle_of(c)
}

/// The `Configuration` an app sees for the core's task configuration.
///
/// The screen-size fields come from the core's own values (`screen_width_dp`...), so a decision the core
/// takes with `Configuration::diff` (relaunch vs `onConfigurationChanged`) matches what the app observes.
pub fn config_to_wire(c: &CoreConfig, seq: i32) -> WireConfig {
    let [l, t, r, b] = c.bounds;
    let (w, h) = (r.saturating_sub(l).max(1), b.saturating_sub(t).max(1));
    let mut cfg = WireConfig::for_display(w, h, c.density_dpi.max(1));
    cfg.locale_list = LocaleList::from_tags(&c.locale);
    cfg.font_scale = c.font_scale_pct as f32 / 100.0;
    cfg.ui_mode = UI_MODE_TYPE_NORMAL | if c.night { UI_MODE_NIGHT_YES } else { UI_MODE_NIGHT_NO };
    cfg.screen_width_dp = c.screen_width_dp;
    cfg.screen_height_dp = c.screen_height_dp;
    cfg.smallest_screen_width_dp = c.screen_width_dp.min(c.screen_height_dp);
    cfg.orientation = if c.screen_width_dp <= c.screen_height_dp {
        rbabi_app::ORIENTATION_PORTRAIT
    } else {
        rbabi_app::ORIENTATION_LANDSCAPE
    };
    let rect = Rect::new(l, t, r, b);
    cfg.window_configuration.bounds = rect;
    cfg.window_configuration.app_bounds = Some(rect);
    cfg.window_configuration.max_bounds = rect;
    cfg.window_configuration.windowing_mode = c.windowing_mode;
    cfg.seq = seq;
    cfg
}

/// The core configuration the shell/`updateConfiguration` gives for a wire one (global changes: locale,
/// night mode, font scale, density).
pub fn config_from_wire(base: &CoreConfig, w: &WireConfig) -> CoreConfig {
    let mut c = base.clone();
    if !w.locale_list.is_empty() {
        // the first tag is the primary locale
        c.locale = w.locale_list.0.split(',').next().unwrap_or("en-US").to_string();
    }
    if w.ui_mode & rbabi_app::UI_MODE_NIGHT_MASK != 0 {
        c.night = w.ui_mode & rbabi_app::UI_MODE_NIGHT_MASK == UI_MODE_NIGHT_YES;
    }
    if w.font_scale > 0.0 {
        c.font_scale_pct = (w.font_scale * 100.0).round() as i32;
    }
    if w.density_dpi > 0 {
        c.density_dpi = w.density_dpi;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_keeps_everything_the_core_does_not_model() {
        let mut t = IntentTable::default();
        let mut w = WireIntent::with_action("a.B");
        w.set_component(Some(WireComponent::new("p", "p.C")));
        w.add_category("c.One");
        w.extras_mut().put_string("k", "v");
        w.selector = Some(Box::new(WireIntent::with_action("sel")));
        let c = t.to_core(&w);
        assert_eq!(c.component, Some(CoreComponent::new("p", "p.C")));
        let mut c2 = c.clone();
        c2.flags |= rbtask::flags::NEW_TASK;
        let back = t.to_wire(&c2);
        assert_eq!(back.flags as u32, rbtask::flags::NEW_TASK);
        assert!(back.selector.is_some());
        assert_eq!(back.extras.as_ref().unwrap().get_string("k"), Some("v"));
        assert!(back.has_category("c.One"));
    }

    #[test]
    fn an_unknown_core_intent_is_built_from_its_fields() {
        let t = IntentTable::default();
        let c = CoreIntent::main_launcher(CoreComponent::new("p", "p.C")).with_data("content://x/1");
        let w = t.to_wire(&c);
        assert_eq!(w.action.as_deref(), Some("android.intent.action.MAIN"));
        assert!(w.has_category("android.intent.category.LAUNCHER"));
        assert_eq!(w.data.unwrap().to_string(), "content://x/1");
    }

    #[test]
    fn sweep_drops_unreferenced_intents() {
        let mut t = IntentTable::default();
        let a = t.to_core(&WireIntent::with_action("a"));
        let _b = t.to_core(&WireIntent::with_action("b"));
        let live: HashSet<u64> = [intent_handle(&a).unwrap()].into_iter().collect();
        t.retain(&live);
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn config_roundtrip_of_the_fields_the_core_tracks() {
        let core = CoreConfig::default();
        let w = config_to_wire(&core, 3);
        assert_eq!(w.density_dpi, core.density_dpi);
        assert_eq!(w.screen_width_dp, core.screen_width_dp);
        assert_eq!(w.window_configuration.windowing_mode, core.windowing_mode);
        assert_eq!(w.seq, 3);
        let back = config_from_wire(&core, &w);
        assert_eq!(back, core);
    }
}
