//! Privacy indicators: which Android app is using the camera, the microphone or the location, as the shell's
//! green dot (`com.rubisco.Shell.Privacy.SetUses`).
//!
//! `rbandroid-imed` did this for the `com.rubisco.android.privacy` app: `AppOpsManager.startWatchingActive` on the
//! camera, microphone and location ops, re-read every 10 s so a missed event cannot leave the dot on, passed to the
//! shell as `SetUses("android", [(sensor, package, label)])`. The shell treats a report as a **lease**: not renewed
//! within 25 s it lapses (`AndroidPrivacy.lease`). Same semantics here, with the AppOps core read directly:
//!
//! * the [`PrivacySource`] is polled every `privacy_poll`; a change is sent at once;
//! * a non-empty report is repeated every `privacy_renew` (10 s) even if unchanged;
//! * going from non-empty to empty sends the empty report once;
//! * the shell appearing (or the bus reconnecting) re-sends the current report;
//! * dropping the bridge sends an empty report, as the old daemon did when its connection went.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rbperm::appops::PackageOps;

use crate::config::ShellConfig;
use crate::dbus::{Bus, Message, Type, Value, WeakBus};
use crate::labels::AppLabels;
use crate::proto::*;

/// `(sensor, package, label)`; sensor is `camera`, `microphone` or `location`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PrivacyUse {
    pub sensor: String,
    pub package: String,
    pub label: String,
}

/// Where the active uses come from. The composition implements it over the permission service's AppOps
/// ([`uses_from_package_ops`] does the mapping).
pub trait PrivacySource: Send + Sync {
    fn active_uses(&self) -> Vec<PrivacyUse>;
}

/// `AppOpsManager.OP_*` of the sensors (`rbperm::ops_table`).
const OP_COARSE_LOCATION: i32 = 0;
const OP_FINE_LOCATION: i32 = 1;
const OP_CAMERA: i32 = 26;
const OP_RECORD_AUDIO: i32 = 27;

/// The op codes to ask `getPackagesForOps` for.
pub const SENSOR_OPS: [i32; 4] = [OP_COARSE_LOCATION, OP_FINE_LOCATION, OP_CAMERA, OP_RECORD_AUDIO];

/// The sensor of an app op, if it is one we show.
pub fn sensor_of_op(op: i32) -> Option<&'static str> {
    match op {
        OP_CAMERA => Some("camera"),
        OP_RECORD_AUDIO => Some("microphone"),
        OP_COARSE_LOCATION | OP_FINE_LOCATION => Some("location"),
        _ => None,
    }
}

/// Maps `getPackagesForOps(SENSOR_OPS)` to the running uses (one per sensor and package), sorted.
pub fn uses_from_package_ops(ops: &[PackageOps], labels: &dyn AppLabels) -> Vec<PrivacyUse> {
    let mut out = std::collections::BTreeSet::new();
    for p in ops {
        for e in &p.ops {
            if let (Some(sensor), true) = (sensor_of_op(e.op), e.is_running()) {
                let label = labels.label(&p.package_name).unwrap_or_else(|| p.package_name.clone());
                out.insert(PrivacyUse { sensor: sensor.into(), package: p.package_name.clone(), label });
            }
        }
    }
    out.into_iter().collect()
}

/// A [`PrivacySource`] over the permission service.
pub struct PermPrivacySource {
    pub perm: Arc<rbsvc_perm::PermService>,
    pub labels: Arc<dyn AppLabels>,
}

impl PrivacySource for PermPrivacySource {
    fn active_uses(&self) -> Vec<PrivacyUse> {
        let ops = self
            .perm
            .read_rbperm(|rb| rb.appops.get_packages_for_ops(&rb.perms, rbperm::host::Caller::new(1000, std::process::id() as i32), Some(&SENSOR_OPS)).unwrap_or_default());
        uses_from_package_ops(&ops, &*self.labels)
    }
}

struct State {
    source: Option<Arc<dyn PrivacySource>>,
    /// What the shell holds (None: nothing sent yet).
    sent: Option<Vec<PrivacyUse>>,
    last_send: Option<Instant>,
    poke: bool,
}

pub struct PrivacyBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    st: Mutex<State>,
    cv: Condvar,
    stop: AtomicBool,
    /// Held while a tick reads the source and sends: `clear` waits for a tick in flight, so its empty report is the last word.
    tick_guard: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PrivacyBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus) -> Arc<PrivacyBridge> {
        let me = Arc::new(PrivacyBridge {
            cfg,
            bus: bus.downgrade(),
            st: Mutex::new(State { source: None, sent: None, last_send: None, poke: false }),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            tick_guard: Mutex::new(()),
        });
        {
            let w = Arc::downgrade(&me);
            std::thread::Builder::new()
                .name("rbshell-privacy".into())
                .spawn(move || loop {
                    let Some(m) = w.upgrade() else { return };
                    if m.stop.load(Ordering::SeqCst) {
                        return;
                    }
                    m.tick();
                    let wait = m.cfg.privacy_poll;
                    let g = lock(&m.st);
                    let mut g = if g.poke { g } else { m.cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0 };
                    g.poke = false;
                    drop(g);
                    drop(m);
                })
                .expect("privacy thread");
        }
        // the shell appearing, or the bus coming back: it holds nothing of ours
        let w = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if let (Some(m), Some(_)) = (w.upgrade(), owner) {
                m.forget_sent();
            }
        });
        let w = Arc::downgrade(&me);
        bus.on_connect(move || {
            if let Some(m) = w.upgrade() {
                m.forget_sent();
            }
        });
        me
    }

    pub fn set_source(&self, s: Arc<dyn PrivacySource>) {
        lock(&self.st).source = Some(s);
        self.poke();
    }

    /// Re-read the source now (an AppOps event).
    pub fn poke(&self) {
        lock(&self.st).poke = true;
        self.cv.notify_all();
    }

    fn forget_sent(&self) {
        let mut st = lock(&self.st);
        // an empty report needs no repeat: the shell holds none after a restart
        if st.sent.as_ref().is_some_and(|s| !s.is_empty()) {
            st.sent = None;
        }
        st.poke = true;
        drop(st);
        self.cv.notify_all();
    }

    fn tick(&self) {
        let _g = lock(&self.tick_guard);
        if self.stop.load(Ordering::SeqCst) {
            return;
        }
        let (source, sent, last) = {
            let st = lock(&self.st);
            (st.source.clone(), st.sent.clone(), st.last_send)
        };
        let Some(source) = source else { return };
        let mut now = source.active_uses();
        now.sort();
        now.dedup();
        now.truncate(64);
        let due = last.is_none_or(|t| t.elapsed() >= self.cfg.privacy_renew);
        let send = match &sent {
            None => !now.is_empty() || last.is_some(),
            Some(prev) => *prev != now || (!now.is_empty() && due),
        };
        if send && self.set_uses(&now) {
            let mut st = lock(&self.st);
            st.sent = Some(now);
            st.last_send = Some(Instant::now());
        }
    }

    fn set_uses(&self, uses: &[PrivacyUse]) -> bool {
        let Some(bus) = self.bus.upgrade() else { return false };
        let arr = Value::Array(
            Type::Struct(vec![Type::Str, Type::Str, Type::Str]),
            uses.iter().map(|u| Value::Struct(vec![Value::s(&u.sensor), Value::s(&u.package), Value::s(&u.label)])).collect(),
        );
        // A call with a reply: only a delivered report counts as sent. A shell that is not there yet is `Err`, and
        // the next tick tries again.
        bus.call(
            Message::method_call(&self.cfg.shell_name, PRIVACY_PATH, PRIVACY_IFACE, PRIVACY_SET_USES).with_body(vec![Value::s(PRIVACY_SOURCE), arr]),
            Some(Duration::from_secs(2)),
        )
        .is_ok()
    }

    /// Clears the shell's indicator (shutdown): waits for a tick in flight, then says "nothing in use" unless that is
    /// already what the shell holds.
    pub fn clear(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.cv.notify_all();
        let _g = lock(&self.tick_guard);
        let already_empty = lock(&self.st).sent.as_ref().is_some_and(|s| s.is_empty());
        if !already_empty {
            self.set_uses(&[]);
        }
    }
}
