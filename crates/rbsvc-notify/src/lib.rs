//! `rbsvc-notify`: the binder face of the notification manager.
//!
//! The functional core is `rbnotify` (`NotificationService`: calls in, [`rbnotify::Effect`]s out); the wire formats
//! are `rbabi-notif`. This crate exposes the core as the real Android 16 service `notification`
//! (`android.app.INotificationManager`), calls back `android.service.notification.INotificationListener` binders and
//! the toast callbacks, and connects the Rubisco shell through [`ShellSink`] and the binder service
//! `com.rubisco.INotificationShell`. See `docs/svc/notify.md`.
//!
//! ```text
//!  app (NotificationManager) --INotificationManager--> NotificationManagerBinder --\
//!  listener app / shell client ---------------------->   (generated stub + hand marshalled codes)
//!                                                          ManagerImpl --> Shared --lock--> rbnotify::NotificationService
//!   <-INotificationListener / ITransientNotification-- state.rs executor <-- Effects (collected, run after unlock)
//!   shell  <-ShellSink / INotificationShellCallback--
//! ```

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod conv;
pub mod env;
pub mod handles;
pub mod listener;
pub mod manager;
pub mod shell;
pub mod shell_api;
pub mod state;

use std::collections::HashMap;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex};

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, SpIBinder, Status};
use rbnotify::{Caller, Config, ListenerId, NotificationService, Store};

pub use env::{Env, StaticEnv};
pub use manager::{ManagerImpl, NotificationManagerBinder};
pub use shell::ShellService;
pub use shell_api::{RecordingShell, ShellEvent, ShellSink};
pub use state::Shared;

/// `Context.NOTIFICATION_SERVICE`.
pub const SERVICE_NAME: &str = "notification";
/// The shell-facing service (`com.rubisco.INotificationShell`).
pub const SHELL_SERVICE_NAME: &str = "com.rubisco.notification_shell";
/// The component the shell registers as (the core wants a component for the privileged listener).
pub const SHELL_COMPONENT: &str = "com.rubisco.shell/com.rubisco.shell.NotificationShell";

impl Shared {
    pub(crate) fn install_shell_sink(&self, sink: Arc<dyn ShellSink>) {
        *self.shell.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// Registers the shell as the privileged listener of the core (`registerListener` of SystemUI).
    pub(crate) fn register_shell(&self, caller: Caller) -> Result<(), Status> {
        let id = self.shell_listener_id();
        manager::ex(self.with_core(|svc, _, host| svc.register_listener(host, caller, id, SHELL_COMPONENT, rbnotify::consts::USER_ALL)))
    }

    /// The shell reports a text toast was shown / hidden: tell the app's `ITransientNotificationCallback`.
    pub(crate) fn text_toast_callback(&self, token: u64, shown: bool) {
        use rbifaces::r#gen::android::app::i_transient_notification_callback::{ITransientNotificationCallback, TransientNotificationCallbackProxy};
        let b = {
            let mut g = self.lock();
            if shown { g.text_toast_callbacks.get(&token).cloned() } else { g.text_toast_callbacks.remove(&token) }
        };
        if let Some(b) = b {
            let p = TransientNotificationCallbackProxy::new(b);
            let _ = if shown { p.on_toast_shown() } else { p.on_toast_hidden() };
        }
    }
}

/// The notification service of the system server: owns the core and hands out the binder objects.
#[derive(Clone)]
pub struct NotifyServer {
    shared: Arc<Shared>,
}

impl NotifyServer {
    pub fn new(env: Env, cfg: Config) -> NotifyServer {
        let completion = {
            let l = listener::CompletionListener { completed: Arc::new(Mutex::new(vec![])) };
            SpIBinder::new_local(l)
        };
        let handles = handles::Handles::new(env.intents.clone());
        let shared = Arc::new(Shared {
            env,
            inner: Mutex::new(state::Inner {
                svc: NotificationService::new(cfg),
                handles,
                listeners: vec![],
                next_listener: 0,
                toast_tokens: vec![],
                next_toast: 0,
                toast_callbacks: HashMap::new(),
                next_callback: 0,
                window_tokens: HashMap::new(),
                text_toast_callbacks: HashMap::new(),
            }),
            shell: Mutex::new(None),
            store: Mutex::new(None),
            next_dispatch: AtomicI64::new(1),
            completion,
            me: Mutex::new(std::sync::Weak::new()),
        });
        *shared.me.lock().unwrap() = Arc::downgrade(&shared);
        NotifyServer { shared }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The `notification` service object (`android.app.INotificationManager`).
    pub fn manager_binder(&self) -> SpIBinder {
        NotificationManagerBinder::new(self.shared.clone()).into_binder()
    }

    /// A fresh `INotificationManager` implementation for in-process use (tests, rbserver internals).
    pub fn manager(&self) -> ManagerImpl {
        ManagerImpl::new(self.shared.clone())
    }

    /// The shell-facing `com.rubisco.INotificationShell` service object.
    pub fn shell_binder(&self) -> SpIBinder {
        ShellService::new(self.shared.clone()).into_binder()
    }

    /// In-process shell: `sink` receives the events and the shell is registered as the privileged listener.
    pub fn set_shell(&self, sink: Arc<dyn ShellSink>) -> Result<(), Status> {
        self.shared.install_shell_sink(sink);
        self.shared.register_shell(Caller::new(rbnotify::consts::SYSTEM_UID, 0))
    }

    /// Loads the persisted policy and keeps `store` for later saves (`Effect::PolicyDirty` saves through it).
    pub fn set_policy_store(&self, mut store: Box<dyn Store + Send>) -> Result<(), String> {
        {
            let mut g = self.shared.lock();
            g.svc.load(store.as_mut())?;
        }
        *self.shared.store.lock().unwrap() = Some(store);
        Ok(())
    }

    /// `service.tick(host)`: run due timeouts, snoozes and toast timers.
    pub fn tick(&self) {
        self.shared.with_core(|svc, _, host| svc.tick(host));
    }

    /// The wall clock time (ms) of the next due timer, if any.
    pub fn next_deadline_ms(&self) -> Option<i64> {
        let off = self.shared.env.clock.now_ms() - self.shared.env.clock.elapsed_ms();
        self.shared.query(|svc, _, _| svc.next_deadline_ms(off))
    }

    // ---- callbacks from the rest of the system (NotificationDelegate, AMS, PMS, AppOps) ------------------------

    pub fn on_package_removed(&self, pkg: &str, uid: i32, user_id: i32) {
        self.shared.with_core(|svc, _, host| svc.on_package_removed(host, pkg, uid, user_id));
    }
    /// `ACTION_PACKAGE_RESTARTED`: the package was force-stopped; its notifications are cancelled.
    pub fn on_package_restarted(&self, pkg: &str, user_id: i32) {
        self.shared.with_core(|svc, _, host| svc.on_package_restarted(host, pkg, user_id));
    }
    pub fn on_user_stopped(&self, user_id: i32) {
        self.shared.with_core(|svc, _, host| svc.on_user_stopped(host, user_id));
    }
    pub fn on_notification_permission_changed(&self, pkg: &str, user_id: i32) {
        self.shared.with_core(|svc, _, host| svc.on_notification_permission_changed(host, pkg, user_id));
    }
    pub fn on_package_suspension_changed(&self, pkg: &str, user_id: i32, suspended: bool) {
        self.shared.with_core(|svc, _, host| svc.on_package_suspension_changed(host, pkg, user_id, suspended));
    }
    /// The activity manager posts the notification of a foreground service on behalf of the app.
    pub fn enqueue_notification_from_foreground_service(
        &self,
        pkg: &str,
        op_pkg: &str,
        uid: i32,
        pid: i32,
        tag: Option<&str>,
        id: i32,
        notification: rbabi_notif::notification::Notification,
        user_id: i32,
    ) -> Result<rbnotify::EnqueueOutcome, Status> {
        let r = self.shared.with_core(|svc, handles, host| {
            let data = rbabi_notif::convert::notification_to_data(&notification, handles);
            svc.enqueue_notification_from_foreground_service(host, pkg, op_pkg, uid, pid, tag, id, data, user_id)
        });
        manager::ex(r)
    }
    pub fn remove_foreground_service_flag(&self, pkg: &str, id: i32, user_id: i32) -> Result<(), Status> {
        let c = Caller::new(rbnotify::consts::SYSTEM_UID, 0);
        manager::ex(self.shared.with_core(|svc, _, host| svc.remove_foreground_service_flag(host, c, pkg, id, user_id)))
    }

    /// Starts a thread that calls [`NotifyServer::tick`] when the next deadline is due (at least every second).
    pub fn start_ticker(&self) -> Ticker {
        let me = self.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        let h = std::thread::spawn(move || {
            while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                let now = me.shared.env.clock.now_ms();
                let wait = me.next_deadline_ms().map(|d| (d - now).clamp(10, 1000)).unwrap_or(1000);
                std::thread::sleep(std::time::Duration::from_millis(wait as u64));
                me.tick();
            }
        });
        Ticker { stop, handle: Some(h) }
    }
}

/// A running ticker thread; stops when dropped.
pub struct Ticker {
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// What [`install`] registered.
pub struct Installed {
    pub notification: SpIBinder,
    pub shell: SpIBinder,
}

const SM_DESCRIPTOR: &str = "android.os.IServiceManager";
const ADD_SERVICE: u32 = 5;
const DUMP_PRIORITY_DEFAULT: i32 = 8;

/// `IServiceManager.addService(name, service, allowIsolated, dumpPriority)` (crates/rbserver/src/sm.rs).
pub fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder, allow_isolated: bool) -> Result<(), Status> {
    let mut d = Parcel::new();
    d.write_interface_token(SM_DESCRIPTOR);
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(allow_isolated);
    d.write_i32(DUMP_PRIORITY_DEFAULT);
    let mut r = cm.transact(ADD_SERVICE, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)
}

/// Registers `notification` and `com.rubisco.notification_shell` with the service manager `cm`.
pub fn install(cm: &SpIBinder, server: &NotifyServer) -> Result<Installed, Status> {
    let notification = server.manager_binder();
    add_service(cm, SERVICE_NAME, &notification, true)?;
    let shell = server.shell_binder();
    add_service(cm, SHELL_SERVICE_NAME, &shell, false)?;
    Ok(Installed { notification, shell })
}

#[allow(dead_code)]
fn _unused(_: StatusT, _: ListenerId) {}
