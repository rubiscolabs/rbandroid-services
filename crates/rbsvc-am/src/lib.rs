//! `rbsvc-am`: the `activity` service, `android.app.IActivityManager`, the binder face of two finished functional cores:
//! `rbproc` (processes, services, content providers, OomAdjuster) and `rbbcast` (broadcasts).
//!
//! * [`ActivityManager`] builds the whole thing from a [`core::Host`] (the seams of [`traits`]) and gives you the binder
//!   ([`ActivityManager::binder`]), the [`ProcessDirectory`] for rbsvc-task, and event sinks.
//! * [`service`]: the `IActivityManager` implementation (generated stub + hand-decoded transactions).
//! * [`core`]: the two cores behind a lock, the wiring between them, and the effect executor (calls on apps, zygote,
//!   kernel, observers).
//! * [`install`]: registration (`activity`, `permission`, `processinfo`, dump-only `meminfo`...).
//! * Real seams: [`zygote::ZygoteProcessStarter`], [`kernel::LinuxKernelOps`], [`timer::ThreadScheduler`],
//!   [`boot::DefaultBootInfo`]. Test seams: [`fakes`].
//!
//! Spec and method table: `docs/svc/am.md`.

pub mod boot;
pub mod compat;
pub mod convert;
pub mod core;
pub mod fakes;
pub mod hooks;
pub mod install;
pub mod kernel;
pub mod ops;
pub mod service;
pub mod startq;
pub mod stores;
pub mod timer;
pub mod traits;
pub mod zygote;

use std::sync::Arc;

use rbbinder::SpIBinder;

pub use crate::core::{binder_key, AmOptions, Core, Host, Token};
pub use crate::hooks::CodeHandler;
pub use crate::install::{install, Installed};
pub use crate::service::{AmBinder, AmService};
pub use crate::traits::*;

/// The `activity` service.
#[derive(Clone)]
pub struct ActivityManager {
    pub core: Arc<Core>,
}

impl ActivityManager {
    pub fn new(host: Host, opts: AmOptions) -> ActivityManager {
        ActivityManager { core: Core::new(host, opts) }
    }

    /// A fresh `IActivityManager` binder object over the shared core.
    pub fn binder(&self) -> SpIBinder {
        AmBinder::new(self.core.clone()).into_binder()
    }

    /// Registers `activity` and its companions with the service manager.
    pub fn install(&self, service_manager: &SpIBinder) -> Result<Installed, String> {
        install::install(service_manager, self.core.clone())
    }

    pub fn add_sink(&self, sink: Arc<dyn ProcessEventsSink>) {
        self.core.add_sink(sink);
    }

    /// Lets another crate answer some `IActivityManager` transactions (see [`hooks`]).
    pub fn add_handler(&self, handler: Arc<dyn CodeHandler>) {
        self.core.add_handler(handler);
    }

    pub fn process_directory(&self) -> Arc<dyn ProcessDirectory> {
        self.core.clone()
    }

    /// Runs the cores' timers now (the [`Scheduler`] does it when a deadline is reached).
    pub fn tick(&self) {
        use traits::Ticker;
        self.core.tick();
    }

    /// `ActivityManagerService.systemReady`: from here broadcasts may start processes.
    pub fn system_ready(&self) {
        self.core.run(|st, _, _| st.bc.set_processes_ready(true));
    }
}

impl ProcessDirectory for Core {
    fn process_by_pid(&self, pid: i32) -> Option<ProcessSnapshot> {
        let st = self.st.lock().unwrap();
        let id = st.pm.process_by_pid(pid)?;
        snapshot(&st, id)
    }
    fn find_process(&self, process_name: &str, uid: i32) -> Option<ProcessSnapshot> {
        let st = self.st.lock().unwrap();
        let id = st.pm.find_process(process_name, uid)?;
        snapshot(&st, id)
    }
    fn application_thread(&self, proc: rbproc::ProcId) -> Option<SpIBinder> {
        let st = self.st.lock().unwrap();
        let t = st.pm.process(proc)?.thread?;
        st.threads.get(&t.0).map(|e| e.binder.clone())
    }
    fn start_process(&self, req: rbproc::StartRequest) -> rbproc::StartOutcome {
        self.run(|st, now, _| st.pm.start_process(now, req))
    }
    fn set_top_app(&self, top: Option<rbproc::ProcId>) {
        self.run(|st, now, _| st.pm.set_top_app(now, top));
    }
    fn set_activity_state(&self, proc: rbproc::ProcId, state: rbproc::ActivityState) {
        self.run(|st, now, _| st.pm.set_activity_state(now, proc, state));
    }
    fn set_pending_top_uid(&self, uid: i32, pending: bool) {
        self.run(|st, now, _| st.pm.set_pending_top_uid(now, uid, pending));
    }
    fn set_awake(&self, awake: bool) {
        self.run(|st, now, _| st.pm.set_awake(now, awake));
    }
    fn touch(&self, proc: rbproc::ProcId) {
        self.run(|st, now, _| st.pm.touch(now, proc));
    }
    fn with_process_manager(&self, f: &mut dyn FnMut(&mut rbproc::ProcessManager, u64)) {
        self.run(|st, now, _| f(&mut st.pm, now));
    }
}

fn snapshot(st: &crate::core::State, id: rbproc::ProcId) -> Option<ProcessSnapshot> {
    let p = st.pm.process(id)?;
    let t = p.thread?;
    let thread = st.threads.get(&t.0)?.binder.clone();
    Some(ProcessSnapshot {
        proc: id,
        pid: p.pid,
        uid: p.uid,
        process_name: p.process_name.clone(),
        packages: p.packages.iter().cloned().collect(),
        thread,
        ready: p.thread_ready(),
    })
}
