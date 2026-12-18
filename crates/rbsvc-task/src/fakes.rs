//! In-memory implementations of the host traits, for tests and for bring-up without the real
//! package manager / window manager / shell.

use std::sync::{Arc, Mutex};

use rbabi_app::{ActivityInfo, ApplicationInfo, ComponentInfo};
use rbabi_intent::{ComponentName, Intent, IntentFilter};
use rbbinder::SpIBinder;
use rbtask::{ActivityToken, TaskId, Uid};

use crate::hosts::*;

/// Builds a wire `ActivityInfo` the way a parsed manifest would for the fields the task manager reads.
/// Defaults: exported, `launchMode` standard, process = package, affinity = package, resizeable.
pub struct ActivityInfoBuilder(pub ActivityInfo);

impl ActivityInfoBuilder {
    pub fn new(package: &str, class: &str, uid: Uid) -> Self {
        let mut app = ApplicationInfo::default();
        app.item.package_name = Some(package.to_string());
        app.item.name = Some(package.to_string());
        app.process_name = Some(package.to_string());
        app.uid = uid;
        app.enabled = true;
        let mut c = ComponentInfo::default();
        c.item.name = Some(class.to_string());
        c.item.package_name = Some(package.to_string());
        c.application_info = app;
        c.process_name = Some(package.to_string());
        c.exported = true;
        c.enabled = true;
        let mut i = ActivityInfo::new(c);
        i.task_affinity = Some(package.to_string());
        i.resize_mode = ActivityInfo::RESIZE_MODE_RESIZEABLE;
        ActivityInfoBuilder(i)
    }
    pub fn launch_mode(mut self, m: i32) -> Self {
        self.0.launch_mode = m;
        self
    }
    pub fn exported(mut self, e: bool) -> Self {
        self.0.component.exported = e;
        self
    }
    pub fn permission(mut self, p: &str) -> Self {
        self.0.permission = Some(p.to_string());
        self
    }
    pub fn process(mut self, p: &str) -> Self {
        self.0.component.process_name = Some(p.to_string());
        self
    }
    pub fn affinity(mut self, a: &str) -> Self {
        self.0.task_affinity = Some(a.to_string());
        self
    }
    pub fn config_changes(mut self, c: i32) -> Self {
        self.0.config_changes = c;
        self
    }
    pub fn flags(mut self, f: i32) -> Self {
        self.0.flags = f;
        self
    }
    pub fn build(self) -> ActivityInfo {
        self.0
    }
}

/// The component of a wire `ActivityInfo`.
pub fn component_of(i: &ActivityInfo) -> ComponentName {
    ComponentName::new(
        i.component.item.package_name.clone().unwrap_or_default(),
        i.component.item.name.clone().unwrap_or_default(),
    )
}

#[derive(Default)]
struct PkgState {
    activities: Vec<(ActivityInfo, Vec<IntentFilter>)>,
    uids: Vec<(Uid, Vec<String>)>,
    translucent: Vec<ComponentName>,
}

/// An in-memory package manager: register activities (+ intent filters), resolve intents against them.
#[derive(Default, Clone)]
pub struct FakePackageResolver(Arc<Mutex<PkgState>>);

impl FakePackageResolver {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add_activity(&self, info: ActivityInfo) -> &Self {
        self.add_activity_with_filters(info, Vec::new())
    }
    pub fn add_activity_with_filters(&self, info: ActivityInfo, filters: Vec<IntentFilter>) -> &Self {
        self.0.lock().unwrap().activities.push((info, filters));
        self
    }
    /// The packages of `uid`, enabling the `callingPackage` check.
    pub fn set_uid_packages(&self, uid: Uid, pkgs: &[&str]) -> &Self {
        self.0.lock().unwrap().uids.push((uid, pkgs.iter().map(|s| s.to_string()).collect()));
        self
    }
    pub fn set_translucent(&self, c: ComponentName) -> &Self {
        self.0.lock().unwrap().translucent.push(c);
        self
    }
}

impl PackageResolver for FakePackageResolver {
    fn resolve_activity(&self, intent: &Intent, rt: Option<&str>, flags: i32, user: i32) -> Option<ActivityInfo> {
        if let Some(c) = &intent.component {
            return self.get_activity_info(c, flags, user);
        }
        self.query_activities(intent, rt, flags, user).into_iter().next()
    }
    fn get_activity_info(&self, c: &ComponentName, _flags: i32, _user: i32) -> Option<ActivityInfo> {
        let s = self.0.lock().unwrap();
        s.activities.iter().find(|(i, _)| component_of(i) == *c).map(|(i, _)| i.clone())
    }
    fn query_activities(&self, intent: &Intent, _rt: Option<&str>, _flags: i32, _user: i32) -> Vec<ActivityInfo> {
        let s = self.0.lock().unwrap();
        let mut hits: Vec<(i32, i32, ActivityInfo)> = Vec::new();
        for (i, filters) in &s.activities {
            if let Some(pkg) = &intent.package {
                if i.component.item.package_name.as_deref() != Some(pkg.as_str()) {
                    continue;
                }
            }
            let best = filters.iter().map(|f| (f.match_intent(intent), f.priority())).filter(|(m, _)| *m >= 0).max();
            if let Some((m, prio)) = best {
                hits.push((prio, m, i.clone()));
            }
        }
        // higher priority first, then better match; stable by registration order
        hits.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
        hits.into_iter().map(|h| h.2).collect()
    }
    fn packages_for_uid(&self, uid: Uid) -> Option<Vec<String>> {
        self.0.lock().unwrap().uids.iter().find(|(u, _)| *u == uid).map(|(_, p)| p.clone())
    }
    fn is_translucent(&self, info: &ActivityInfo) -> bool {
        self.0.lock().unwrap().translucent.contains(&component_of(info))
    }
}

/// Records `ProcessStarter::start` calls; optionally fails them.
#[derive(Default, Clone)]
pub struct RecordingProcessStarter {
    pub started: Arc<Mutex<Vec<ProcessStartRequest>>>,
    pub fail: Arc<Mutex<bool>>,
}
impl RecordingProcessStarter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn requests(&self) -> Vec<ProcessStartRequest> {
        self.started.lock().unwrap().clone()
    }
}
impl ProcessStarter for RecordingProcessStarter {
    fn start(&self, req: ProcessStartRequest) -> Result<(), String> {
        self.started.lock().unwrap().push(req);
        if *self.fail.lock().unwrap() { Err("fork failed".into()) } else { Ok(()) }
    }
}

/// One call on [`RecordingWm`].
#[derive(Debug, Clone, PartialEq)]
pub enum WmEvent {
    Added { id: ActivityToken, task: TaskId, component: ComponentName },
    Removed { id: ActivityToken, task: TaskId },
    Moved { id: ActivityToken, from: TaskId, to: TaskId },
    Visibility { id: ActivityToken, visible: bool },
}

#[derive(Default, Clone)]
pub struct RecordingWm(pub Arc<Mutex<Vec<WmEvent>>>);
impl RecordingWm {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn events(&self) -> Vec<WmEvent> {
        self.0.lock().unwrap().clone()
    }
    pub fn take(&self) -> Vec<WmEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
impl WmHooks for RecordingWm {
    fn activity_added(&self, _t: &SpIBinder, id: ActivityToken, task: TaskId, c: &ComponentName) {
        self.0.lock().unwrap().push(WmEvent::Added { id, task, component: c.clone() });
    }
    fn activity_removed(&self, _t: &SpIBinder, id: ActivityToken, task: TaskId) {
        self.0.lock().unwrap().push(WmEvent::Removed { id, task });
    }
    fn activity_moved(&self, _t: &SpIBinder, id: ActivityToken, from: TaskId, to: TaskId) {
        self.0.lock().unwrap().push(WmEvent::Moved { id, from, to });
    }
    fn window_visibility(&self, _t: &SpIBinder, id: ActivityToken, visible: bool) {
        self.0.lock().unwrap().push(WmEvent::Visibility { id, visible });
    }
}

/// One call on [`RecordingShell`].
#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    Created { task: TaskId, real_activity: Option<ComponentName>, affinity: Option<String>, resizeable: bool, user_id: i32 },
    Removed(TaskId),
    ToFront(TaskId),
    ToBack(TaskId),
    Changed(TaskId),
    RecentsChanged,
    /// `ShellTasks::pip_changed`: the window the shell draws for the task, `None` = no longer the PiP window.
    Pip { task: TaskId, window: Option<PipWindow> },
}

#[derive(Default, Clone)]
pub struct RecordingShell(pub Arc<Mutex<Vec<ShellEvent>>>);
impl RecordingShell {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn events(&self) -> Vec<ShellEvent> {
        self.0.lock().unwrap().clone()
    }
    pub fn take(&self) -> Vec<ShellEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
impl ShellTasks for RecordingShell {
    fn task_created(&self, task: TaskId, ra: Option<&ComponentName>, aff: Option<&str>, resizeable: bool, user_id: i32) {
        self.0.lock().unwrap().push(ShellEvent::Created {
            task,
            real_activity: ra.cloned(),
            affinity: aff.map(String::from),
            resizeable,
            user_id,
        });
    }
    fn task_removed(&self, t: TaskId) {
        self.0.lock().unwrap().push(ShellEvent::Removed(t));
    }
    fn task_to_front(&self, t: TaskId) {
        self.0.lock().unwrap().push(ShellEvent::ToFront(t));
    }
    fn task_to_back(&self, t: TaskId) {
        self.0.lock().unwrap().push(ShellEvent::ToBack(t));
    }
    fn task_changed(&self, t: TaskId) {
        self.0.lock().unwrap().push(ShellEvent::Changed(t));
    }
    fn recents_changed(&self) {
        self.0.lock().unwrap().push(ShellEvent::RecentsChanged);
    }
    fn pip_changed(&self, task: TaskId, pip: Option<&PipWindow>) {
        self.0.lock().unwrap().push(ShellEvent::Pip { task, window: pip.cloned() });
    }
}
