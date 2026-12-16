//! The table of attached app processes: `AppThread` ids <-> `IApplicationThread` binders.
//!
//! The core knows an app process only by the opaque [`AppThread`] it was given in `process_attached`; the
//! effects executor needs the binder behind it to send `scheduleTransaction`, and the binder entry points need
//! the reverse (the `caller` argument of `startActivity` is the calling app's `IApplicationThread`).

use std::collections::HashMap;
use std::sync::Mutex;

use rbbinder::SpIBinder;
use rbtask::{AppThread, Pid, Uid};

/// One attached process.
#[derive(Clone)]
pub struct ProcessRecord {
    pub app: AppThread,
    pub pid: Pid,
    pub uid: Uid,
    pub process_name: String,
    pub thread: SpIBinder,
    /// The death-recipient registration (`link_to_death` cookie), if the binder supports it.
    pub death_cookie: Option<u64>,
}

#[derive(Default)]
struct Dir {
    next: u64,
    by_app: HashMap<AppThread, ProcessRecord>,
    by_pid: HashMap<Pid, AppThread>,
}

/// Thread-safe, small, deterministic ids (1, 2, 3...).
#[derive(Default)]
pub struct ProcessDirectory(Mutex<Dir>);

impl ProcessDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers (or replaces, for a pid that re-attaches) a process; returns its `AppThread`.
    pub fn register(&self, pid: Pid, uid: Uid, process_name: &str, thread: SpIBinder) -> (AppThread, Option<ProcessRecord>) {
        let mut d = self.0.lock().unwrap();
        d.next += 1;
        let app = AppThread(d.next);
        let old = d.by_pid.insert(pid, app).and_then(|a| d.by_app.remove(&a));
        d.by_app.insert(
            app,
            ProcessRecord { app, pid, uid, process_name: process_name.to_string(), thread, death_cookie: None },
        );
        (app, old)
    }

    pub fn set_death_cookie(&self, app: AppThread, cookie: u64) {
        if let Some(r) = self.0.lock().unwrap().by_app.get_mut(&app) {
            r.death_cookie = Some(cookie);
        }
    }

    /// Removes the process with this pid (death), returning its record.
    pub fn remove_pid(&self, pid: Pid) -> Option<ProcessRecord> {
        let mut d = self.0.lock().unwrap();
        let app = d.by_pid.remove(&pid)?;
        d.by_app.remove(&app)
    }

    pub fn by_app(&self, app: AppThread) -> Option<ProcessRecord> {
        self.0.lock().unwrap().by_app.get(&app).cloned()
    }

    /// The process `(name, uid)`: the thread of an activity's process.
    pub fn thread_of_process(&self, process_name: &str, uid: Uid) -> Option<SpIBinder> {
        self.0.lock().unwrap().by_app.values().find(|r| r.process_name == process_name && r.uid == uid).map(|r| r.thread.clone())
    }

    pub fn thread(&self, app: AppThread) -> Option<SpIBinder> {
        self.0.lock().unwrap().by_app.get(&app).map(|r| r.thread.clone())
    }

    pub fn by_pid(&self, pid: Pid) -> Option<ProcessRecord> {
        let d = self.0.lock().unwrap();
        d.by_pid.get(&pid).and_then(|a| d.by_app.get(a)).cloned()
    }

    /// The process whose `IApplicationThread` is `thread` (the `caller` argument of binder calls).
    pub fn by_thread(&self, thread: &SpIBinder) -> Option<ProcessRecord> {
        self.0.lock().unwrap().by_app.values().find(|r| r.thread.ptr_eq(thread)).cloned()
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().by_app.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn all(&self) -> Vec<ProcessRecord> {
        let mut v: Vec<_> = self.0.lock().unwrap().by_app.values().cloned().collect();
        v.sort_by_key(|r| r.app);
        v
    }
}
