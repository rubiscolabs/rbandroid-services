//! [`ShellSink`]: what the Rubisco shell (the one privileged listener, SystemUI's role) is told. Implemented in
//! process by anything that draws notifications, and by [`crate::shell::ShellService`] which forwards to a remote
//! shell over binder. Every method has a no-op default.

use std::sync::Arc;

use rbnotify::{Alert, ShellNotification, ToastShow};

pub use rbshell_api::ShellSink;

/// A [`ShellSink`] that records everything (tests).
#[derive(Default)]
pub struct RecordingShell {
    pub events: std::sync::Mutex<Vec<ShellEvent>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    Connected(Vec<String>),
    Posted { key: String, ranking: Vec<String> },
    Removed { key: String, reason: i32, ranking: Vec<String> },
    RankingUpdate(Vec<String>),
    Hints(i32),
    Filter(i32),
    StatusBarIcons(bool),
    Channel { package: String, channel: String, modification: i32 },
    ChannelGroup { package: String, group: String, modification: i32 },
    Alert(Alert),
    ClearAlert(String),
    ToastShow { package: String, token: u64, text: Option<String> },
    ToastHide { package: String, token: u64 },
    DeveloperWarning(i32, String),
}

impl RecordingShell {
    pub fn new() -> Arc<RecordingShell> {
        Arc::new(RecordingShell::default())
    }
    pub fn take(&self) -> Vec<ShellEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn push(&self, e: ShellEvent) {
        self.events.lock().unwrap().push(e);
    }
}

fn keys(r: &rbnotify::RankingUpdate) -> Vec<String> {
    r.rankings.iter().map(|r| r.key.clone()).collect()
}

impl ShellSink for RecordingShell {
    fn connected(&self, r: &rbnotify::RankingUpdate) {
        self.push(ShellEvent::Connected(keys(r)));
    }
    fn posted(&self, n: &Arc<ShellNotification>, r: &rbnotify::RankingUpdate) {
        self.push(ShellEvent::Posted { key: n.key.clone(), ranking: keys(r) });
    }
    fn removed(&self, n: &Arc<ShellNotification>, r: &rbnotify::RankingUpdate, reason: i32) {
        self.push(ShellEvent::Removed { key: n.key.clone(), reason, ranking: keys(r) });
    }
    fn ranking_update(&self, r: &rbnotify::RankingUpdate) {
        self.push(ShellEvent::RankingUpdate(keys(r)));
    }
    fn hints_changed(&self, h: i32) {
        self.push(ShellEvent::Hints(h));
    }
    fn interruption_filter_changed(&self, f: i32) {
        self.push(ShellEvent::Filter(f));
    }
    fn status_bar_icons_behavior_changed(&self, h: bool) {
        self.push(ShellEvent::StatusBarIcons(h));
    }
    fn channel_modification(&self, p: &str, _u: i32, c: &rbnotify::NotificationChannel, m: i32) {
        self.push(ShellEvent::Channel { package: p.into(), channel: c.id.clone(), modification: m });
    }
    fn channel_group_modification(&self, p: &str, _u: i32, g: &rbnotify::NotificationChannelGroup, m: i32) {
        self.push(ShellEvent::ChannelGroup { package: p.into(), group: g.id.clone(), modification: m });
    }
    fn alert(&self, a: &Alert) {
        self.push(ShellEvent::Alert(a.clone()));
    }
    fn clear_alert(&self, k: &str) {
        self.push(ShellEvent::ClearAlert(k.into()));
    }
    fn toast_show(&self, t: &ToastShow) {
        let text = match &t.content {
            rbnotify::ToastContent::Text { text, .. } => Some(text.clone()),
            _ => None,
        };
        self.push(ShellEvent::ToastShow { package: t.package.clone(), token: t.token.0, text });
    }
    fn toast_hide(&self, p: &str, t: u64) {
        self.push(ShellEvent::ToastHide { package: p.into(), token: t });
    }
    fn developer_warning(&self, uid: i32, text: &str) {
        self.push(ShellEvent::DeveloperWarning(uid, text.into()));
    }
}
