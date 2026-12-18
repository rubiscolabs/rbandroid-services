//! The stream worker thread: reads commands from the command FMQ, runs the [`StreamCore`] state machine, writes
//! the replies into the reply FMQ and moves the audio through the data FMQ.
//!
//! `StreamWorker<WorkerLogic>` of the reference HAL (`StreamWorker.cpp`, `Stream.cpp`), simplified: the thread
//! starts with the stream, runs until the stream is closed (`stop`, or the internal exit command), and blocks on the
//! event flag of the command queue (`readBlocking(&command, 1)` with the default notifications `FMQ_NOT_FULL` /
//! `FMQ_NOT_EMPTY`). A third bit of the event flag word, [`EXIT_BIT`], which no client uses, wakes the worker for `stop`.
//!
//! Real-time priority: the reference raises FAST streams to `SCHED_FIFO`. [`StreamWorker::spawn`] tries that for the
//! streams that ask for it and goes on if the process may not.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::driver::{Clock, SystemClock};
use crate::fmq::{EventFlag, MessageQueue, FMQ_NOT_EMPTY, FMQ_NOT_FULL};
use crate::stream::{CallbackEvent, DataPort, StreamCore, STATUS_BAD_VALUE};
use crate::types::{stream_state, Command, Reply};

/// A bit of the command queue's event flag word that wakes the worker for `stop`.
pub const EXIT_BIT: u32 = 0x8000_0000;

/// The three queues of a stream (`StreamContext`): command (quantum = `sizeof(Command)`), reply (`sizeof(Reply)`), data (quantum 1).
pub struct StreamQueues {
    pub command: MessageQueue,
    pub reply: MessageQueue,
    pub data: MessageQueue,
}

impl StreamQueues {
    /// `StreamContext(CommandMQ(1, true), ReplyMQ(1, true), DataMQ(frameSize * bufferSizeFrames))` of `createStreamContext`.
    pub fn create(data_bytes: usize) -> io::Result<StreamQueues> {
        use crate::fmq::Flavor::Synchronized;
        Ok(StreamQueues {
            command: MessageQueue::create(1, Command::SIZE, true, Synchronized)?,
            reply: MessageQueue::create(1, Reply::SIZE, true, Synchronized)?,
            data: MessageQueue::create(data_bytes, 1, false, Synchronized)?,
        })
    }
}

/// The data queue as a [`DataPort`].
pub struct FmqData<'a>(pub &'a MessageQueue);

impl DataPort for FmqData<'_> {
    fn available_to_read(&self) -> usize {
        self.0.available_to_read()
    }
    fn available_to_write(&self) -> usize {
        self.0.available_to_write()
    }
    fn read(&mut self, out: &mut [u8]) -> bool {
        self.0.read(out)
    }
    fn write(&mut self, data: &[u8]) -> bool {
        self.0.write(data)
    }
}

/// State shared between the worker and the binder threads that serve the stream's AIDL interface.
pub struct StreamShared {
    /// Set by `setConnectedDevices` (devices non-empty).
    pub connected: AtomicBool,
    /// The state machine's state as of the last command.
    pub state: AtomicI32,
    pub frames: AtomicI64,
    pub closed: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl StreamShared {
    pub fn new() -> Arc<StreamShared> {
        Arc::new(StreamShared {
            connected: AtomicBool::new(false),
            state: AtomicI32::new(stream_state::STANDBY),
            frames: AtomicI64::new(0),
            closed: AtomicBool::new(false),
            error: Mutex::new(None),
        })
    }
}

/// Sends the `IStreamCallback` notifications (oneway binder calls).
pub type CallbackSink = Arc<dyn Fn(CallbackEvent) + Send + Sync>;

pub struct StreamWorker {
    thread: Option<JoinHandle<i32>>,
    stop: Arc<AtomicBool>,
    cmd_ev: EventFlag,
    pub shared: Arc<StreamShared>,
}

impl StreamWorker {
    /// Starts the worker thread. `realtime` asks for `SCHED_FIFO` (best effort).
    pub fn spawn(
        core: StreamCore,
        queues: Arc<StreamQueues>,
        shared: Arc<StreamShared>,
        callback: Option<CallbackSink>,
        clock: Arc<dyn Clock>,
        name: &str,
        realtime: bool,
    ) -> io::Result<StreamWorker> {
        let cmd_ev = queues.command.event_flag().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Command MQ has no event flag"))?;
        if queues.reply.event_flag().is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Reply MQ has no event flag"));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let t_stop = stop.clone();
        let t_shared = shared.clone();
        let thread = std::thread::Builder::new().name(name.to_string()).spawn(move || {
            if realtime {
                set_fifo(1);
            }
            worker_main(core, queues, t_shared, t_stop, callback, clock)
        })?;
        Ok(StreamWorker { thread: Some(thread), stop, cmd_ev, shared })
    }

    /// Asks the worker to exit and waits for it. Returns the state the stream was in before it was closed.
    pub fn stop(&mut self) -> i32 {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd_ev.wake(EXIT_BIT);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or(stream_state::ERROR),
            None => stream_state::STANDBY,
        }
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for StreamWorker {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}

fn set_fifo(prio: i32) {
    // SAFETY: `sched_param` is plain data (musl's has extra fields: no struct literal).
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = prio;
    // SAFETY: plain syscall on the current thread; failure is not an error (the process may not be allowed).
    unsafe {
        libc::sched_setscheduler(0, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &param);
    }
}

fn worker_main(
    mut core: StreamCore,
    q: Arc<StreamQueues>,
    shared: Arc<StreamShared>,
    stop: Arc<AtomicBool>,
    cb: Option<CallbackSink>,
    clock: Arc<dyn Clock>,
) -> i32 {
    let ev = q.command.event_flag().expect("checked at spawn");
    let mut data = FmqData(&q.data);
    let mut buf = [0u8; Command::SIZE];
    let deliver = |events: Vec<CallbackEvent>| {
        if let Some(cb) = &cb {
            for e in events {
                cb(e);
            }
        }
    };
    'outer: loop {
        // Wait for a command (readBlocking with the default notifications), also waking for `stop`.
        loop {
            if stop.load(Ordering::SeqCst) {
                break 'outer;
            }
            if q.command.read(&mut buf) {
                let _ = ev.wake(FMQ_NOT_FULL);
                break;
            }
            if q.command.is_corrupted() {
                *shared.error.lock().unwrap() = Some("reading of command from MQ failed".into());
                break 'outer;
            }
            let timeout = if core.wants_poll() { 5_000_000 } else { 0 };
            match ev.wait(FMQ_NOT_EMPTY | EXIT_BIT, timeout, true) {
                Ok(_) => {}
                Err(crate::fmq::WaitError::TimedOut) => deliver(core.poll_driver()),
                Err(e) => {
                    *shared.error.lock().unwrap() = Some(format!("waiting for a command failed: {e:?}"));
                    break 'outer;
                }
            }
        }
        core.set_connected(shared.connected.load(Ordering::SeqCst));
        let now = clock.now_ns();
        let step = match Command::from_bytes(&buf) {
            Some(cmd) => {
                let mut step = core.handle(cmd, now, &mut data);
                // the driver may have events for the transitions that this command started
                step.events.extend(core.poll_driver());
                step
            }
            None => {
                let mut r = Reply::new();
                r.status = STATUS_BAD_VALUE;
                r.state = core.state();
                crate::stream::Step { reply: Some(r), ..Default::default() }
            }
        };
        shared.state.store(core.state(), Ordering::SeqCst);
        shared.frames.store(core.frame_count(), Ordering::SeqCst);
        if crate::service::trace_enabled() {
            match (Command::from_bytes(&buf), &step.reply) {
                (Some(c), Some(r)) => eprintln!(
                    "rbaudio: stream {} command {} -> status {} state {} fmqByteCount {} latency {} ms observable {}",
                    std::thread::current().name().unwrap_or("?"),
                    c.name(),
                    r.status,
                    r.state,
                    r.fmq_byte_count,
                    r.latency_ms,
                    r.observable.frames
                ),
                (c, _) => eprintln!("rbaudio: stream command {:?} -> no reply", c.map(|c| c.name())),
            }
        }
        deliver(step.events);
        if let Some(reply) = step.reply {
            let bytes = reply.to_bytes();
            // writeBlocking: the queue holds one reply; wait (in slices, to stay responsive to `stop`) until the client took the last one.
            loop {
                if q.reply.write_blocking(&bytes, FMQ_NOT_FULL, FMQ_NOT_EMPTY, 50_000_000, None) {
                    break;
                }
                if stop.load(Ordering::SeqCst) || q.reply.is_corrupted() {
                    break 'outer;
                }
            }
        }
        if step.exit {
            break;
        }
    }
    let prior = core.close();
    shared.state.store(core.state(), Ordering::SeqCst);
    shared.closed.store(true, Ordering::SeqCst);
    prior
}

/// Creates the system-clock worker with the default realtime policy of the stream flags.
pub fn system_clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fmq::{Flavor, MessageQueue};
    use crate::stream::testutil::*;
    use crate::types::{drain_mode, stream_state as st};

    /// What AudioFlinger's `StreamHalAidl` does with the descriptor: attaches to the queues (resetting the pointers)
    /// and talks through them.
    struct Client {
        cmd: MessageQueue,
        reply: MessageQueue,
        data: MessageQueue,
    }

    impl Client {
        fn attach(q: &StreamQueues) -> Client {
            Client {
                cmd: MessageQueue::from_descriptor(&q.command.dupe_desc().unwrap(), Command::SIZE, true).unwrap(),
                reply: MessageQueue::from_descriptor(&q.reply.dupe_desc().unwrap(), Reply::SIZE, true).unwrap(),
                data: MessageQueue::from_descriptor(&q.data.dupe_desc().unwrap(), 1, true).unwrap(),
            }
        }
        fn send(&self, c: Command) -> Reply {
            assert!(self.cmd.write_blocking_default(&c.to_bytes(), 5_000_000_000), "writing command {c:?}");
            let mut b = [0u8; Reply::SIZE];
            assert!(self.reply.read_blocking_default(&mut b, 5_000_000_000), "reading reply to {c:?}");
            Reply::from_bytes(&b).unwrap()
        }
    }

    fn start(cfg: crate::stream::StreamConfig) -> (StreamWorker, Client, Arc<StreamQueues>, Arc<std::sync::Mutex<DriverLog>>, Arc<StreamShared>) {
        let q = Arc::new(StreamQueues::create(cfg.data_buffer_size).unwrap());
        let (core, log) = make(cfg);
        let shared = StreamShared::new();
        shared.connected.store(true, Ordering::SeqCst);
        let w = StreamWorker::spawn(core, q.clone(), shared.clone(), None, system_clock(), "test-writer", false).unwrap();
        let c = Client::attach(&q);
        (w, c, q, log, shared)
    }

    #[test]
    fn output_through_real_queues() {
        let (mut w, c, _q, log, shared) = start(out_cfg());
        let r = c.send(Command::GetStatus);
        assert_eq!((r.status, r.state), (0, st::STANDBY));
        assert_eq!(c.send(Command::Start).state, st::IDLE);
        // the client writes audio into the data queue, then a burst command
        let audio: Vec<u8> = (0..400u32).map(|i| i as u8).collect();
        assert!(c.data.write(&audio));
        let r = c.send(Command::Burst(400));
        assert_eq!((r.status, r.state, r.fmq_byte_count), (0, st::ACTIVE, 400));
        assert_eq!(r.observable.frames, 100);
        assert_eq!(log.lock().unwrap().played, audio);
        assert_eq!(c.data.available_to_read(), 0);
        assert_eq!(shared.state.load(Ordering::SeqCst), st::ACTIVE);
        assert_eq!(shared.frames.load(Ordering::SeqCst), 100);
        // many bursts: the queue wraps
        for i in 0..200u32 {
            let chunk = vec![i as u8; 256];
            assert!(c.data.write(&chunk));
            let r = c.send(Command::Burst(256));
            assert_eq!(r.fmq_byte_count, 256, "burst {i}");
        }
        assert_eq!(log.lock().unwrap().played.len(), 400 + 200 * 256);
        // stopping the worker closes the stream and reports the state it was in
        assert_eq!(w.stop(), st::ACTIVE);
        assert!(shared.closed.load(Ordering::SeqCst));
        assert!(log.lock().unwrap().calls.contains(&"shutdown".to_string()));
    }

    #[test]
    fn input_through_real_queues() {
        let (mut w, c, _q, log, _s) = start(in_cfg());
        log.lock().unwrap().input_fill = 0x33;
        c.send(Command::Start);
        let r = c.send(Command::Burst(1024));
        assert_eq!(r.fmq_byte_count, 1024);
        let mut got = vec![0u8; 1024];
        assert!(c.data.read(&mut got));
        assert!(got.iter().all(|b| *b == 0x33));
        w.stop();
    }

    #[test]
    fn unknown_command_tag_gets_bad_value() {
        let (mut w, c, _q, _l, _s) = start(out_cfg());
        let mut raw = Command::GetStatus.to_bytes();
        raw[0] = 99;
        assert!(c.cmd.write_blocking_default(&raw, 5_000_000_000));
        let mut b = [0u8; Reply::SIZE];
        assert!(c.reply.read_blocking_default(&mut b, 5_000_000_000));
        let r = Reply::from_bytes(&b).unwrap();
        assert_eq!((r.status, r.state), (STATUS_BAD_VALUE, st::STANDBY));
        // still alive
        assert_eq!(c.send(Command::GetStatus).status, 0);
        w.stop();
    }

    #[test]
    fn stop_wakes_an_idle_worker_quickly() {
        let (mut w, _c, _q, _l, shared) = start(out_cfg());
        std::thread::sleep(std::time::Duration::from_millis(30));
        let t = std::time::Instant::now();
        assert_eq!(w.stop(), st::STANDBY);
        assert!(t.elapsed() < std::time::Duration::from_millis(500));
        assert!(shared.closed.load(Ordering::SeqCst));
        // stop is idempotent
        w.stop();
    }

    #[test]
    fn internal_exit_command_ends_the_worker_without_a_reply() {
        let cfg = out_cfg();
        let cookie = cfg.exit_cookie;
        let (w, c, _q, _l, shared) = start(cfg);
        assert!(c.cmd.write_blocking_default(&Command::HalReservedExit(cookie).to_bytes(), 5_000_000_000));
        for _ in 0..200 {
            if shared.closed.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(shared.closed.load(Ordering::SeqCst));
        assert_eq!(c.reply.available_to_read(), 0, "no reply");
        drop(w);
    }

    #[test]
    fn a_slow_client_blocks_the_reply_and_not_the_worker_exit() {
        let (mut w, c, _q, _l, _s) = start(out_cfg());
        // two commands without reading the first reply: the worker blocks writing the second reply...
        assert!(c.cmd.write_blocking_default(&Command::GetStatus.to_bytes(), 5_000_000_000));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(c.cmd.write_blocking_default(&Command::GetStatus.to_bytes(), 5_000_000_000));
        std::thread::sleep(std::time::Duration::from_millis(80));
        // ... and stop still gets it out
        let t = std::time::Instant::now();
        w.stop();
        assert!(t.elapsed() < std::time::Duration::from_millis(1000));
    }

    #[test]
    fn drain_command_roundtrip() {
        let (mut w, c, _q, log, _s) = start(out_cfg());
        c.send(Command::Start);
        assert!(c.data.write(&[0u8; 64]));
        c.send(Command::Burst(64));
        let r = c.send(Command::Drain(drain_mode::DRAIN_ALL));
        assert_eq!((r.status, r.state), (0, st::DRAINING));
        assert!(log.lock().unwrap().calls.iter().any(|x| x == "drain(1)"));
        assert_eq!(c.send(Command::GetStatus).state, st::IDLE);
        w.stop();
    }

    #[test]
    fn queue_flavors_and_sizes_match_the_reference_context() {
        let q = StreamQueues::create(960 * 4).unwrap();
        for (mq, quantum, ev) in [(&q.command, 8usize, true), (&q.reply, 56, true), (&q.data, 1, false)] {
            assert_eq!(mq.flavor(), Flavor::Synchronized);
            assert_eq!(mq.quantum(), quantum);
            assert_eq!(mq.event_flag().is_some(), ev);
        }
        assert_eq!(q.command.quantum_count(), 1);
        assert_eq!(q.reply.quantum_count(), 1);
        assert_eq!(q.data.quantum_count(), 3840);
        assert_eq!(q.data.descriptor_ref().grantors.len(), 3);
        assert_eq!(q.command.descriptor_ref().grantors.len(), 4);
    }
}
