//! The dispatch thread and the [`WaylandHost`] that feeds it.
//!
//! Thread model (one connection, one thread, rbsf's lock never held while we wait):
//!
//! * rbsf calls [`Host::apply`] under its own lock: we only push the effect on an `mpsc` channel and write an
//!   `eventfd`, so the call never blocks and never calls back.
//! * The dispatch thread `poll`s the Wayland socket, the eventfd, and the acquire fence of a waiting commit.
//!   It owns the [`Presenter`]; calls into rbsf (`vsync`, `frame_presented`, `buffer_released`) are collected by
//!   the presenter and executed by this loop **between** polls with no presenter state borrowed, and the effects
//!   they cause come back through the channel like any other.
//! * Control calls from the system ([`Handle`]) use the same channel.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{channel as mpsc_channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rbsf::host::{Host, HostEffect};

use crate::api::*;
use crate::conn::Error;
use crate::presenter::Presenter;

pub(crate) enum Cmd {
    Effect(HostEffect),
    Data(crate::data::DataCmd),
    WindowChanged(i32),
    IdleInhibit(i32, bool),
    PointerCapture(i32, bool),
    Barrier(Sender<()>),
    Shutdown,
}

pub(crate) struct Waker {
    fd: OwnedFd,
}

impl Waker {
    fn new() -> io::Result<Waker> {
        // SAFETY: eventfd(2) returns a fresh descriptor or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fresh descriptor.
        Ok(Waker { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }
    pub(crate) fn wake(&self) {
        let one = 1u64;
        // SAFETY: writing 8 bytes to our eventfd; a full counter (EAGAIN) means a wakeup is pending anyway.
        unsafe { libc::write(self.fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }
    fn drain(&self) {
        let mut v = 0u64;
        // SAFETY: reading 8 bytes from our eventfd.
        unsafe { libc::read(self.fd.as_raw_fd(), (&mut v as *mut u64).cast(), 8) };
    }
}

/// The `Host` rbsf is built with. Cheap to create before the compositor exists.
pub struct WaylandHost {
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
}

impl Host for WaylandHost {
    fn apply(&mut self, effect: HostEffect) {
        let _ = self.tx.send(Cmd::Effect(effect));
        self.waker.wake();
    }
}

/// The other half of [`channel`]: start the dispatch thread once `SurfaceFlinger` exists.
pub struct Link {
    rx: Receiver<Cmd>,
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
}

/// `let (host, link) = rbwayland::channel(); let sf = SurfaceFlinger::new(cfg, Box::new(host));
///  let handle = link.spawn(config, Deps::new(Arc::new(sf.clone()), windows))?;`
pub fn channel() -> io::Result<(WaylandHost, Link)> {
    let (tx, rx) = mpsc_channel();
    let waker = Arc::new(Waker::new()?);
    Ok((WaylandHost { tx: tx.clone(), waker: waker.clone() }, Link { rx, tx, waker }))
}

fn status_to_u8(s: Status) -> u8 {
    match s {
        Status::Connecting => 0,
        Status::Up => 1,
        Status::Down => 2,
        Status::Stopped => 3,
    }
}

fn u8_to_status(v: u8) -> Status {
    match v {
        0 => Status::Connecting,
        1 => Status::Up,
        2 => Status::Down,
        _ => Status::Stopped,
    }
}

struct Shared {
    status: AtomicU8,
    stats: Mutex<Stats>,
    caps: Mutex<crate::data::DataCaps>,
}

/// Control of the running dispatch thread. Dropping it stops the thread.
pub struct Handle {
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
    shared: Arc<Shared>,
    join: Mutex<Option<JoinHandle<()>>>,
}


/// The clipboard and drag-and-drop controls of a running dispatch thread ([`Handle::data`]).
#[derive(Clone)]
pub struct DataHandle {
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
    shared: Arc<Shared>,
}

impl DataHandle {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        self.waker.wake();
    }

    /// What the clipboard / drag and drop bridge can use (valid once the compositor is up; `DataMode::None` before).
    pub fn data_caps(&self) -> crate::data::DataCaps {
        *self.shared.caps.lock().unwrap()
    }

    /// Makes `source` the selection (`token` names it in `DataSink::source_cancelled`; every offer carries the marker type of that token).
    pub fn set_selection(&self, sel: crate::data::Selection, token: u64, source: Arc<dyn crate::data::DataSource>) {
        self.send(Cmd::Data(crate::data::DataCmd::Set { sel, token, source }));
    }

    /// Clears the selection if it is ours.
    pub fn clear_selection(&self, sel: crate::data::Selection) {
        self.send(Cmd::Data(crate::data::DataCmd::Clear(sel)));
    }

    /// Reads `mime` of the offer `oid` (`OfferInfo::oid`) from the calling thread: at most `max` bytes, within `timeout`. Fails when the
    /// offer was replaced (it is only valid while it is the current selection).
    pub fn read_offer(&self, oid: u64, mime: &str, max: usize, timeout: Duration) -> Result<Vec<u8>, crate::data::ReadError> {
        use crate::data::ReadError;
        let (tx, rx) = mpsc_channel();
        self.send(Cmd::Data(crate::data::DataCmd::Receive { oid, mime: mime.to_string(), reply: tx }));
        let fd = rx.recv_timeout(timeout).map_err(|_| ReadError::Timeout)?.map_err(ReadError::Gone)?;
        crate::data::read_limited(fd.as_raw_fd(), max, timeout)
    }
}

impl Link {
    pub fn spawn(self, cfg: Config, deps: Deps) -> io::Result<Handle> {
        let shared = Arc::new(Shared { status: AtomicU8::new(status_to_u8(Status::Connecting)), stats: Mutex::new(Stats::default()), caps: Mutex::new(Default::default()) });
        let s2 = shared.clone();
        let (rx, waker, tx) = (self.rx, self.waker.clone(), self.tx.clone());
        let join = std::thread::Builder::new().name("rbwayland".into()).spawn(move || run(rx, tx, waker, cfg, deps, s2))?;
        Ok(Handle { tx: self.tx, waker: self.waker, shared, join: Mutex::new(Some(join)) })
    }
}

impl Handle {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        self.waker.wake();
    }

    /// The directory entry of `task` changed (title, app id) or the task's window was announced / removed.
    pub fn window_changed(&self, task: i32) {
        self.send(Cmd::WindowChanged(task));
    }

    /// Same as [`Handle::window_changed`]: the toplevel goes when the directory no longer knows the task.
    pub fn window_removed(&self, task: i32) {
        self.send(Cmd::WindowChanged(task));
    }

    /// `FLAG_KEEP_SCREEN_ON` / video playing: `zwp_idle_inhibitor_v1` on the task's toplevel.
    pub fn set_idle_inhibit(&self, task: i32, on: bool) {
        self.send(Cmd::IdleInhibit(task, on));
    }

    /// Android gave the pointer capture of `task`'s window away or took it (`View.requestPointerCapture` / `releasePointerCapture`): the
    /// compositor's pointer is locked to the window's content while it is on (docs/core/rbwayland.md "Pointer capture").
    pub fn set_pointer_capture(&self, task: i32, on: bool) {
        self.send(Cmd::PointerCapture(task, on));
    }

    /// The clipboard / drag and drop half of the handle (cheap to clone, usable from any thread).
    pub fn data(&self) -> DataHandle {
        DataHandle { tx: self.tx.clone(), waker: self.waker.clone(), shared: self.shared.clone() }
    }

    pub fn status(&self) -> Status {
        u8_to_status(self.shared.status.load(Ordering::SeqCst))
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats.lock().unwrap().clone()
    }

    /// Waits until everything sent before has been processed (tests, orderly shutdown).
    pub fn barrier(&self, timeout: Duration) -> bool {
        let (tx, rx) = mpsc_channel();
        self.send(Cmd::Barrier(tx));
        rx.recv_timeout(timeout).is_ok()
    }

    pub fn wait_status(&self, want: Status, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if self.status() == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.status() == want
    }

    pub fn shutdown(&self) {
        self.send(Cmd::Shutdown);
        if let Some(j) = self.join.lock().unwrap().take() {
            let _ = j.join();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn poll(fds: &mut [libc::pollfd], timeout: Option<Duration>) {
    // ppoll: a timeout in nanoseconds (poll(2) rounds up to whole milliseconds: a 16.7 ms frame period became 17 ms)
    let ts = timeout.map(|d| libc::timespec { tv_sec: d.as_secs().min(i32::MAX as u64) as libc::time_t, tv_nsec: d.subsec_nanos() as libc::c_long });
    let tsp = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
    // SAFETY: a valid slice of pollfd, a valid (or null) timespec, no signal mask.
    unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, tsp, std::ptr::null()) };
}

/// Drains the channel into the presenter, executes the calls into rbsf, repeats until quiet.
/// Returns false on shutdown.
fn settle(p: &mut Presenter, rx: &Receiver<Cmd>, barriers: &mut Vec<Sender<()>>) -> bool {
    for _ in 0..256 {
        let mut progressed = false;
        loop {
            match rx.try_recv() {
                Ok(Cmd::Effect(e)) => {
                    progressed = true;
                    p.submit(e);
                }
                Ok(Cmd::WindowChanged(t)) => {
                    progressed = true;
                    p.window_changed(t);
                }
                Ok(Cmd::IdleInhibit(t, on)) => {
                    progressed = true;
                    p.set_idle_inhibit(t, on);
                }
                Ok(Cmd::PointerCapture(t, on)) => {
                    progressed = true;
                    p.set_pointer_capture(t, on);
                }
                Ok(Cmd::Data(c)) => {
                    progressed = true;
                    p.data_cmd(c);
                }
                Ok(Cmd::Barrier(b)) => barriers.push(b),
                Ok(Cmd::Shutdown) => return false,
                Err(_) => break,
            }
        }
        p.resume_deferred();
        if p.flush_calls() {
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    p.after_tick();
    // `after_tick` may have queued a call (it does not: ticks come from events/timers) but effects of a vsync
    // executed above are already applied
    true
}

fn disconnect(p: &mut Presenter, why: &Error, shared: &Shared, cfg: &Config) -> Option<Instant> {
    eprintln!("rbwayland: compositor connection lost: {why}");
    p.on_disconnect();
    p.flush_calls();
    match cfg.reconnect_interval {
        Some(i) => {
            shared.status.store(status_to_u8(Status::Down), Ordering::SeqCst);
            Some(Instant::now() + i)
        }
        None => {
            shared.status.store(status_to_u8(Status::Stopped), Ordering::SeqCst);
            None
        }
    }
}

fn run(rx: Receiver<Cmd>, tx: Sender<Cmd>, waker: Arc<Waker>, cfg: Config, deps: Deps, shared: Arc<Shared>) {
    let mut p = Presenter::down(cfg.clone(), deps);
    p.set_data_channel(tx, waker.clone());
    let mut next_connect: Option<Instant> = Some(Instant::now());
    let mut barriers: Vec<Sender<()>> = vec![];
    let mut gave_up = false;
    let mut had_connection = false;
    loop {
        // (re)connect
        if !p.is_up() && !gave_up {
            if let Some(t) = next_connect {
                if Instant::now() >= t {
                    shared.status.store(status_to_u8(if had_connection { Status::Down } else { Status::Connecting }), Ordering::SeqCst);
                    let attempt = (cfg.connect)().and_then(|c| p.attach(c));
                    match attempt {
                        Ok(()) => {
                            had_connection = true;
                            shared.status.store(status_to_u8(Status::Up), Ordering::SeqCst);
                            next_connect = None;
                        }
                        Err(e) => {
                            if crate::debug_enabled() {
                                eprintln!("rbwayland: connect failed: {e}");
                            }
                            // a half-bound connection must not leave state behind
                            p.on_disconnect();
                            match cfg.reconnect_interval {
                                Some(i) => next_connect = Some(Instant::now() + i),
                                None => {
                                    gave_up = true;
                                    shared.status.store(status_to_u8(Status::Stopped), Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }
            }
        }
        if !settle(&mut p, &rx, &mut barriers) {
            break;
        }
        if p.is_up() {
            if let Err(e) = p.flush() {
                next_connect = disconnect(&mut p, &e, &shared, &cfg);
                gave_up = next_connect.is_none();
            }
        }
        p.stats.loops += 1;
        *shared.stats.lock().unwrap() = p.stats.clone();
        *shared.caps.lock().unwrap() = p.data_caps();
        for b in barriers.drain(..) {
            let _ = b.send(());
        }

        // wait
        let mut fds = vec![libc::pollfd { fd: waker.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        if p.is_up() {
            let mut ev = libc::POLLIN;
            if p.wants_write() {
                ev |= libc::POLLOUT;
            }
            fds.push(libc::pollfd { fd: p.conn.raw_fd(), events: ev, revents: 0 });
        }
        let fence_fds: Vec<RawFd> = p.wait_fds();
        for f in &fence_fds {
            fds.push(libc::pollfd { fd: *f, events: libc::POLLIN, revents: 0 });
        }
        let mut deadline = p.next_deadline();
        if !p.is_up() && !gave_up {
            if let Some(t) = next_connect {
                deadline = Some(deadline.map_or(t, |d| d.min(t)));
            }
        }
        poll(&mut fds, deadline.map(|d| d.saturating_duration_since(Instant::now())));

        if fds[0].revents & libc::POLLIN != 0 {
            waker.drain();
        }
        if p.is_up() {
            let w = fds[1].revents;
            if w & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                if let Err(e) = p.read_events() {
                    // events decoded before the error were handled; now the connection is gone
                    next_connect = disconnect(&mut p, &e, &shared, &cfg);
                    gave_up = next_connect.is_none();
                }
            }
        }
        p.on_timer(Instant::now());
    }
    shared.status.store(status_to_u8(Status::Stopped), Ordering::SeqCst);
    for b in barriers.drain(..) {
        let _ = b.send(());
    }
}
