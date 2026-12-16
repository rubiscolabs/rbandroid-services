//! The stream state machine: what the HAL does with the commands that arrive in the command FMQ.
//!
//! This is the functional core of `Stream.cpp` (`StreamInWorkerLogic::cycle`, `StreamOutWorkerLogic::cycle`,
//! `StreamWorkerCommonLogic::populateReply`, android16-qpr2-release) and of the state diagrams
//! `stream-in-sm.gv`, `stream-out-sm.gv`, `stream-in-async-sm.gv`, `stream-out-async-sm.gv`
//! (`android.hardware.audio.core.StreamDescriptor`). No threads, no clock of its own (the time is an argument),
//! no FMQ (the data comes through the [`DataPort`] trait) and no device (the [`Driver`] trait): the worker thread
//! in [`crate::worker`] and the tests plug the real things or fakes in.
//!
//! Each command produces a [`Step`]: the reply to write into the reply queue (or none, for the internal exit
//! command) and the oneway callbacks to send to the client (`IStreamCallback`).

use crate::module::HalError;
use crate::types::{drain_mode, stream_state as st, Command, Position, Reply};

/// `binder` status codes used in `Reply.status`.
pub const STATUS_OK: i32 = 0;
pub const STATUS_BAD_VALUE: i32 = -22;
pub const STATUS_INVALID_OPERATION: i32 = -38;
pub const STATUS_NOT_ENOUGH_DATA: i32 = -61;

/// The device side of a stream: `DriverInterface`.
pub trait Driver: Send {
    fn init(&mut self) -> Result<(), i32> {
        Ok(())
    }
    fn drain(&mut self, mode: i8) -> Result<(), i32>;
    fn flush(&mut self) -> Result<(), i32>;
    fn pause(&mut self) -> Result<(), i32>;
    fn standby(&mut self) -> Result<(), i32>;
    fn start(&mut self) -> Result<(), i32>;
    /// Output: plays `buf` (`frames` frames). Input: fills `buf` with `frames` frames. Returns the frames
    /// actually transferred and the current latency in ms.
    fn transfer(&mut self, buf: &mut [u8], frames: usize) -> Result<(usize, i32), i32>;
    /// Adjusts the observable position (`frames` already holds the count of frames consumed/provided).
    /// Returns false if the position cannot be given.
    fn refine_position(&mut self, _position: &mut Position) -> bool {
        true
    }
    /// Events the driver wants delivered to the state machine (asynchronous mode).
    fn poll_events(&mut self) -> Vec<DriverEvent> {
        vec![]
    }
    fn shutdown(&mut self);
}

/// `DriverCallbackInterface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverEvent {
    /// The buffer has room again (`onBufferStateChange`).
    BufferState { frames_left: usize },
    /// A clip finished (`onClipStateChange`).
    ClipState { frames_left: usize, has_next_clip: bool },
}

/// The data queue seen by the state machine: the FMQ of the stream, or a fake.
pub trait DataPort {
    fn available_to_read(&self) -> usize;
    fn available_to_write(&self) -> usize;
    fn read(&mut self, out: &mut [u8]) -> bool;
    fn write(&mut self, data: &[u8]) -> bool;
}

/// `IStreamCallback` notifications, to be sent oneway to the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackEvent {
    TransferReady,
    DrainReady,
    Error,
}

/// The result of handling one command.
#[derive(Debug, Default)]
pub struct Step {
    /// To be written into the reply queue. `None` for the internal exit command.
    pub reply: Option<Reply>,
    pub events: Vec<CallbackEvent>,
    /// The worker must stop (the stream was closed).
    pub exit: bool,
    /// The queues failed: the worker must stop and the state is ERROR.
    pub abort: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainState {
    None,
    All,
    En,
    EnSent,
}

/// Static parameters of a stream.
#[derive(Clone, Debug)]
pub struct StreamConfig {
    pub is_input: bool,
    pub frame_size: usize,
    pub sample_rate: u32,
    /// The size of the data queue in bytes (`mDataBufferSize`).
    pub data_buffer_size: usize,
    pub nominal_latency_ms: i32,
    /// An `IStreamCallback` was provided (non-blocking output).
    pub has_async_callback: bool,
    /// `ModuleDebug.streamTransientStateDelayMs`.
    pub transient_state_delay_ms: i32,
    /// `aosp.forceTransientBurst`, `aosp.forceSynchronousDrain`.
    pub force_transient_burst: bool,
    pub force_synchronous_drain: bool,
    /// The cookie of the internal exit command (`mInternalCommandCookie`).
    pub exit_cookie: i32,
}

pub struct StreamCore {
    cfg: StreamConfig,
    driver: Box<dyn Driver>,
    state: i32,
    state_prior_to_closing: i32,
    drain_state: DrainState,
    transient_start_ns: u64,
    connected: bool,
    frame_count: i64,
    buffer: Vec<u8>,
}

impl StreamCore {
    /// Creates the state machine and initializes the driver (`StreamWorkerCommonLogic::init`).
    pub fn new(cfg: StreamConfig, mut driver: Box<dyn Driver>) -> Result<StreamCore, HalError> {
        if cfg.frame_size == 0 {
            return Err(HalError::IllegalArgument("frame size is invalid".into()));
        }
        driver.init().map_err(|s| HalError::IllegalState(format!("Failed to initialize the driver: {s}")))?;
        let buffer = vec![0u8; cfg.data_buffer_size];
        Ok(StreamCore {
            cfg,
            driver,
            state: st::STANDBY,
            state_prior_to_closing: st::STANDBY,
            drain_state: DrainState::None,
            transient_start_ns: 0,
            connected: false,
            frame_count: 0,
            buffer,
        })
    }

    pub fn state(&self) -> i32 {
        self.state
    }
    pub fn frame_count(&self) -> i64 {
        self.frame_count
    }
    pub fn is_closed(&self) -> bool {
        self.state == st::CLOSED
    }
    pub fn state_prior_to_closing(&self) -> i32 {
        self.state_prior_to_closing
    }
    pub fn config(&self) -> &StreamConfig {
        &self.cfg
    }
    /// `setIsConnected`: the stream is patched to at least one device.
    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// True while the driver may produce events on its own (the worker should poll with a timeout).
    pub fn wants_poll(&self) -> bool {
        self.cfg.has_async_callback && matches!(self.state, st::TRANSFERRING | st::DRAINING)
    }

    fn set_closed(&mut self) {
        if self.state != st::CLOSED {
            self.state_prior_to_closing = self.state;
        }
        self.state = st::CLOSED;
    }

    /// Closes the stream from the outside (`IStreamCommon::close` after the worker stopped).
    pub fn close(&mut self) -> i32 {
        if self.state != st::CLOSED {
            self.driver.shutdown();
            self.set_closed();
        }
        self.state_prior_to_closing
    }

    fn switch_to_transient(&mut self, s: i32, now_ns: u64) {
        self.state = s;
        self.transient_start_ns = now_ns;
    }

    /// `populateReply`.
    fn populate_reply(&mut self, reply: &mut Reply, now_ns: u64) {
        reply.status = STATUS_OK;
        if self.connected {
            reply.observable.frames = self.frame_count;
            reply.observable.time_ns = now_ns as i64;
            if !self.driver.refine_position(&mut reply.observable) {
                reply.observable = Position::UNKNOWN_POSITION;
            }
        } else {
            reply.observable = Position::UNKNOWN_POSITION;
            reply.hardware = Position::UNKNOWN_POSITION;
        }
    }

    fn wrong_state(&self, reply: &mut Reply, _cmd: &Command) {
        reply.status = STATUS_INVALID_OPERATION;
    }

    /// Time-driven transitions, to be called before handling a command (the beginning of
    /// `StreamOutWorkerLogic::cycle`): a synchronous drain ends after the transient state delay.
    pub fn tick(&mut self, now_ns: u64) {
        if !self.cfg.is_input
            && self.state == st::DRAINING
            && !self.cfg.has_async_callback
            && now_ns.saturating_sub(self.transient_start_ns) >= self.cfg.transient_state_delay_ms as u64 * 1_000_000
        {
            self.state = st::IDLE;
            self.drain_state = DrainState::None;
        }
    }

    /// Feeds the events of the driver (`onBufferStateChange`, `onClipStateChange`).
    pub fn on_driver_event(&mut self, ev: DriverEvent) -> Vec<CallbackEvent> {
        let mut out = vec![];
        if self.cfg.is_input {
            return out;
        }
        match ev {
            DriverEvent::BufferState { .. } => {
                if self.state == st::TRANSFERRING || self.drain_state == DrainState::EnSent {
                    if self.state == st::TRANSFERRING {
                        self.state = st::ACTIVE;
                    }
                    if self.cfg.has_async_callback {
                        out.push(CallbackEvent::TransferReady);
                    }
                }
            }
            DriverEvent::ClipState { frames_left, has_next_clip } => {
                let drain_state = self.drain_state;
                if drain_state != DrainState::None && frames_left == 0 {
                    self.state = if has_next_clip { st::TRANSFERRING } else { st::IDLE };
                    self.drain_state = DrainState::None;
                    if matches!(drain_state, DrainState::All | DrainState::EnSent) && self.cfg.has_async_callback {
                        out.push(CallbackEvent::DrainReady);
                    }
                } else if drain_state == DrainState::En && frames_left > 0 {
                    // the state does not change, it is still draining
                    self.drain_state = DrainState::EnSent;
                    if self.cfg.has_async_callback {
                        out.push(CallbackEvent::DrainReady);
                    }
                }
            }
        }
        out
    }

    /// Polls the driver for events and applies them.
    pub fn poll_driver(&mut self) -> Vec<CallbackEvent> {
        let mut out = vec![];
        for ev in self.driver.poll_events() {
            out.extend(self.on_driver_event(ev));
        }
        out
    }

    /// Handles one command from the command queue. `now_ns` is a monotonic time (`uptimeNanos`).
    pub fn handle(&mut self, cmd: Command, now_ns: u64, data: &mut dyn DataPort) -> Step {
        self.tick(now_ns);
        let mut step = Step::default();
        let mut reply = Reply::new();
        reply.status = STATUS_BAD_VALUE;
        if let Command::HalReservedExit(cookie) = cmd {
            let mut exit = false;
            if cookie == self.cfg.exit_cookie {
                self.driver.shutdown();
                self.set_closed();
                exit = true;
            }
            if cookie != 0 {
                // an internal command: no reply
                step.exit = exit;
                return step;
            }
            // cookie == 0 can only occur in the context of a VTS test: reply
        } else if self.cfg.is_input {
            self.handle_input(cmd, now_ns, data, &mut reply, &mut step);
        } else {
            self.handle_output(cmd, now_ns, data, &mut reply, &mut step);
        }
        reply.state = self.state;
        step.reply = Some(reply);
        step
    }

    // ---- input: StreamInWorkerLogic::cycle ----------------------------------------------------

    fn handle_input(&mut self, cmd: Command, now_ns: u64, data: &mut dyn DataPort, reply: &mut Reply, step: &mut Step) {
        match cmd {
            Command::HalReservedExit(_) => {}
            Command::GetStatus => self.populate_reply(reply, now_ns),
            Command::Start => {
                if self.state == st::STANDBY || self.state == st::DRAINING {
                    match self.driver.start() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            self.state = if self.state == st::STANDBY { st::IDLE } else { st::ACTIVE };
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
            Command::Burst(n) => {
                if n >= 0 {
                    if matches!(self.state, st::IDLE | st::ACTIVE | st::PAUSED | st::DRAINING) {
                        if !self.read_burst(n as usize, now_ns, data, reply) {
                            self.state = st::ERROR;
                        }
                        if matches!(self.state, st::IDLE | st::PAUSED) {
                            self.state = st::ACTIVE;
                        } else if self.state == st::DRAINING {
                            // the reference assumes that the read has consumed all the data left in the buffer
                            self.state = st::STANDBY;
                        }
                    } else {
                        self.wrong_state(reply, &cmd);
                    }
                }
            }
            Command::Drain(mode) => {
                if mode == drain_mode::DRAIN_UNSPECIFIED {
                    if self.state == st::ACTIVE {
                        match self.driver.drain(mode) {
                            Ok(()) => {
                                self.populate_reply(reply, now_ns);
                                self.state = st::DRAINING;
                            }
                            Err(_) => self.state = st::ERROR,
                        }
                    } else {
                        self.wrong_state(reply, &cmd);
                    }
                }
            }
            Command::Standby => {
                if self.state == st::IDLE {
                    self.populate_reply(reply, now_ns);
                    match self.driver.standby() {
                        Ok(()) => self.state = st::STANDBY,
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
            Command::Pause => {
                if self.state == st::ACTIVE {
                    match self.driver.pause() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            self.state = st::PAUSED;
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
            Command::Flush => {
                if self.state == st::PAUSED {
                    match self.driver.flush() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            self.state = st::STANDBY;
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
        }
        let _ = step;
    }

    /// `StreamInWorkerLogic::read`: false on a fatal driver error.
    fn read_burst(&mut self, client_size: usize, now_ns: u64, data: &mut dyn DataPort, reply: &mut Reply) -> bool {
        let fs = self.cfg.frame_size;
        let mut byte_count = client_size.min(data.available_to_write()).min(self.buffer.len());
        // only whole frames
        byte_count -= byte_count % fs;
        let connected = self.connected;
        let mut actual_frames = 0usize;
        let mut fatal = false;
        let mut latency = self.cfg.nominal_latency_ms;
        if connected {
            let frames = byte_count / fs;
            match self.driver.transfer(&mut self.buffer[..byte_count], frames) {
                Ok((a, l)) => {
                    actual_frames = a;
                    latency = l;
                }
                Err(_) => fatal = true,
            }
        } else {
            // Simulate the blocking transfer delay of a missing device; deliver silence.
            std::thread::sleep(std::time::Duration::from_millis(3));
            self.buffer[..byte_count].fill(0);
            actual_frames = byte_count / fs;
        }
        let actual_bytes = actual_frames * fs;
        let ok = if actual_bytes > 0 { data.write(&self.buffer[..actual_bytes]) } else { true };
        if ok {
            reply.fmq_byte_count += actual_bytes as i32;
            self.frame_count += actual_frames as i64;
            self.populate_reply(reply, now_ns);
        } else {
            reply.status = STATUS_NOT_ENOUGH_DATA;
        }
        reply.latency_ms = latency;
        !fatal
    }

    // ---- output: StreamOutWorkerLogic::cycle ----------------------------------------------------

    fn handle_output(&mut self, cmd: Command, now_ns: u64, data: &mut dyn DataPort, reply: &mut Reply, step: &mut Step) {
        match cmd {
            Command::HalReservedExit(_) => {}
            Command::GetStatus => self.populate_reply(reply, now_ns),
            Command::Start => {
                let next = match self.state {
                    st::STANDBY => Some(st::IDLE),
                    st::PAUSED => Some(st::ACTIVE),
                    st::DRAIN_PAUSED => Some(st::DRAINING),
                    st::TRANSFER_PAUSED => Some(st::TRANSFERRING),
                    _ => {
                        self.wrong_state(reply, &cmd);
                        None
                    }
                };
                if let Some(next) = next {
                    match self.driver.start() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            if next == st::IDLE || next == st::ACTIVE {
                                self.state = next;
                            } else {
                                self.switch_to_transient(next, now_ns);
                            }
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                }
            }
            Command::Burst(n) => {
                if n >= 0 {
                    if self.state != st::ERROR && self.state != st::TRANSFERRING && self.state != st::TRANSFER_PAUSED {
                        if !self.write_burst(n as usize, now_ns, data, reply) {
                            self.state = st::ERROR;
                        }
                        let async_cb = self.cfg.has_async_callback;
                        if matches!(self.state, st::STANDBY | st::DRAIN_PAUSED | st::PAUSED) {
                            if !async_cb || self.state != st::DRAIN_PAUSED {
                                self.state = st::PAUSED;
                            } else if self.drain_state != DrainState::EnSent {
                                self.state = st::TRANSFER_PAUSED;
                            }
                        } else if matches!(self.state, st::IDLE | st::ACTIVE)
                            || (self.state == st::DRAINING && self.drain_state != DrainState::EnSent)
                        {
                            if !async_cb || reply.fmq_byte_count == n {
                                self.state = st::ACTIVE;
                            } else {
                                self.switch_to_transient(st::TRANSFERRING, now_ns);
                            }
                        }
                        // DRAINING with EnSent: keep the state
                    } else {
                        self.wrong_state(reply, &cmd);
                    }
                }
            }
            Command::Drain(mode) => {
                if mode == drain_mode::DRAIN_ALL || mode == drain_mode::DRAIN_EARLY_NOTIFY {
                    if self.state == st::ACTIVE || self.state == st::TRANSFERRING {
                        match self.driver.drain(mode) {
                            Ok(()) => {
                                self.populate_reply(reply, now_ns);
                                if self.state == st::ACTIVE && self.cfg.force_synchronous_drain {
                                    self.state = st::IDLE;
                                } else {
                                    self.switch_to_transient(st::DRAINING, now_ns);
                                    self.drain_state = if mode == drain_mode::DRAIN_EARLY_NOTIFY { DrainState::En } else { DrainState::All };
                                }
                            }
                            Err(_) => self.state = st::ERROR,
                        }
                    } else if self.state == st::TRANSFER_PAUSED {
                        self.state = st::DRAIN_PAUSED;
                        self.populate_reply(reply, now_ns);
                    } else {
                        self.wrong_state(reply, &cmd);
                    }
                }
            }
            Command::Standby => {
                if self.state == st::IDLE {
                    self.populate_reply(reply, now_ns);
                    match self.driver.standby() {
                        Ok(()) => self.state = st::STANDBY,
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
            Command::Pause => {
                let next = match self.state {
                    st::ACTIVE => Some(st::PAUSED),
                    st::DRAINING => Some(st::DRAIN_PAUSED),
                    st::TRANSFERRING => Some(st::TRANSFER_PAUSED),
                    _ => {
                        self.wrong_state(reply, &cmd);
                        None
                    }
                };
                if let Some(next) = next {
                    match self.driver.pause() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            self.state = next;
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                }
            }
            Command::Flush => {
                if matches!(self.state, st::PAUSED | st::DRAIN_PAUSED | st::TRANSFER_PAUSED) {
                    match self.driver.flush() {
                        Ok(()) => {
                            self.populate_reply(reply, now_ns);
                            self.state = st::IDLE;
                        }
                        Err(_) => self.state = st::ERROR,
                    }
                } else {
                    self.wrong_state(reply, &cmd);
                }
            }
        }
        let _ = step;
    }

    /// `StreamOutWorkerLogic::write`: false on a fatal driver error.
    fn write_burst(&mut self, client_size: usize, now_ns: u64, data: &mut dyn DataPort, reply: &mut Reply) -> bool {
        let fs = self.cfg.frame_size;
        let read_byte_count = data.available_to_read().min(self.buffer.len());
        let mut latency = self.cfg.nominal_latency_ms;
        // The consumer must always take everything that is in the FMQ.
        if read_byte_count > 0 && !data.read(&mut self.buffer[..read_byte_count]) {
            reply.status = STATUS_NOT_ENOUGH_DATA;
            reply.latency_ms = latency;
            return true;
        }
        let connected = self.connected;
        // The amount of data that the HAL is actually going to use.
        let mut byte_count = client_size.min(read_byte_count);
        byte_count -= byte_count % fs;
        if byte_count >= fs && self.cfg.force_transient_burst {
            // simulate a partial write to prevent the state machine from going to ACTIVE
            byte_count -= fs;
        }
        let mut actual_frames = 0usize;
        let mut fatal = false;
        if connected {
            match self.driver.transfer(&mut self.buffer[..byte_count], byte_count / fs) {
                Ok((a, l)) => {
                    actual_frames = a;
                    latency = l;
                }
                Err(_) => fatal = true,
            }
        } else {
            if !self.cfg.has_async_callback {
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            actual_frames = byte_count / fs;
        }
        // Frames are consumed and counted regardless of the connection status.
        reply.fmq_byte_count += (actual_frames * fs) as i32;
        self.frame_count += actual_frames as i64;
        self.populate_reply(reply, now_ns);
        reply.latency_ms = latency;
        !fatal
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default, Debug)]
    pub struct DriverLog {
        pub calls: Vec<String>,
        pub played: Vec<u8>,
        pub fail_start: bool,
        pub fail_transfer: bool,
        pub accept_frames: Option<usize>,
        pub latency_ms: i32,
        pub events: Vec<DriverEvent>,
        pub position_frames_behind: i64,
        pub position_unknown: bool,
        pub input_fill: u8,
    }

    pub struct FakeDriver {
        pub log: Arc<Mutex<DriverLog>>,
        pub is_input: bool,
    }

    impl Driver for FakeDriver {
        fn drain(&mut self, mode: i8) -> Result<(), i32> {
            self.log.lock().unwrap().calls.push(format!("drain({mode})"));
            Ok(())
        }
        fn flush(&mut self) -> Result<(), i32> {
            self.log.lock().unwrap().calls.push("flush".into());
            Ok(())
        }
        fn pause(&mut self) -> Result<(), i32> {
            self.log.lock().unwrap().calls.push("pause".into());
            Ok(())
        }
        fn standby(&mut self) -> Result<(), i32> {
            self.log.lock().unwrap().calls.push("standby".into());
            Ok(())
        }
        fn start(&mut self) -> Result<(), i32> {
            let mut l = self.log.lock().unwrap();
            l.calls.push("start".into());
            if l.fail_start { Err(-5) } else { Ok(()) }
        }
        fn transfer(&mut self, buf: &mut [u8], frames: usize) -> Result<(usize, i32), i32> {
            let mut l = self.log.lock().unwrap();
            l.calls.push(format!("transfer({frames})"));
            if l.fail_transfer {
                return Err(-5);
            }
            let n = l.accept_frames.map(|a| a.min(frames)).unwrap_or(frames);
            if self.is_input {
                let fill = l.input_fill;
                buf.fill(fill);
            } else {
                // 1 byte per "frame" in these tests is not assumed: copy whole buffer proportionally
                let per = if frames > 0 { buf.len() / frames } else { 0 };
                l.played.extend_from_slice(&buf[..n * per]);
            }
            Ok((n, l.latency_ms))
        }
        fn refine_position(&mut self, p: &mut Position) -> bool {
            let l = self.log.lock().unwrap();
            if l.position_unknown {
                return false;
            }
            p.frames -= l.position_frames_behind;
            true
        }
        fn poll_events(&mut self) -> Vec<DriverEvent> {
            std::mem::take(&mut self.log.lock().unwrap().events)
        }
        fn shutdown(&mut self) {
            self.log.lock().unwrap().calls.push("shutdown".into());
        }
    }

    /// A queue of bytes standing in for the data FMQ.
    #[derive(Default)]
    pub struct VecPort {
        pub data: Vec<u8>,
        pub capacity: usize,
    }

    impl DataPort for VecPort {
        fn available_to_read(&self) -> usize {
            self.data.len()
        }
        fn available_to_write(&self) -> usize {
            self.capacity - self.data.len()
        }
        fn read(&mut self, out: &mut [u8]) -> bool {
            if out.len() > self.data.len() {
                return false;
            }
            out.copy_from_slice(&self.data[..out.len()]);
            self.data.drain(..out.len());
            true
        }
        fn write(&mut self, d: &[u8]) -> bool {
            if d.len() > self.available_to_write() {
                return false;
            }
            self.data.extend_from_slice(d);
            true
        }
    }

    pub fn out_cfg() -> StreamConfig {
        StreamConfig {
            is_input: false,
            frame_size: 4,
            sample_rate: 48000,
            data_buffer_size: 4096,
            nominal_latency_ms: 10,
            has_async_callback: false,
            transient_state_delay_ms: 0,
            force_transient_burst: false,
            force_synchronous_drain: false,
            exit_cookie: 0x1234_5679,
        }
    }

    pub fn in_cfg() -> StreamConfig {
        StreamConfig { is_input: true, ..out_cfg() }
    }

    pub fn make(cfg: StreamConfig) -> (StreamCore, Arc<Mutex<DriverLog>>) {
        let log = Arc::new(Mutex::new(DriverLog { latency_ms: 17, ..Default::default() }));
        let d = FakeDriver { log: log.clone(), is_input: cfg.is_input };
        (StreamCore::new(cfg, Box::new(d)).unwrap(), log)
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    fn port() -> VecPort {
        VecPort { data: vec![], capacity: 4096 }
    }

    fn run(core: &mut StreamCore, c: Command, p: &mut VecPort) -> Reply {
        let s = core.handle(c, 1_000_000, p);
        s.reply.expect("a reply")
    }

    #[test]
    fn output_basic_lifecycle() {
        let (mut core, log) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        assert_eq!(core.state(), st::STANDBY);
        // getStatus works in any state with position and latency
        let r = run(&mut core, Command::GetStatus, &mut p);
        assert_eq!((r.status, r.state), (STATUS_OK, st::STANDBY));
        assert_eq!(r.observable.frames, 0);
        // burst in STANDBY is a wrong... no: output writes are accepted in standby and go to PAUSED (reference rule)
        // start: STANDBY -> IDLE
        let r = run(&mut core, Command::Start, &mut p);
        assert_eq!((r.status, r.state), (STATUS_OK, st::IDLE));
        // burst: 100 frames in the queue, the client asks for all
        p.data = vec![7u8; 400];
        let r = run(&mut core, Command::Burst(400), &mut p);
        assert_eq!((r.status, r.state, r.fmq_byte_count), (STATUS_OK, st::ACTIVE, 400));
        assert_eq!(r.observable.frames, 100);
        assert_eq!(r.latency_ms, 17);
        assert!(p.data.is_empty(), "everything in the queue was consumed");
        assert_eq!(log.lock().unwrap().played.len(), 400);
        // the client asks for less than is in the queue: the HAL takes everything from the FMQ but uses only that much
        p.data = vec![1u8; 80];
        let r = run(&mut core, Command::Burst(40), &mut p);
        assert_eq!(r.fmq_byte_count, 40);
        assert!(p.data.is_empty());
        // pause / flush / start
        let r = run(&mut core, Command::Pause, &mut p);
        assert_eq!(r.state, st::PAUSED);
        let r = run(&mut core, Command::Flush, &mut p);
        assert_eq!(r.state, st::IDLE);
        let r = run(&mut core, Command::Standby, &mut p);
        assert_eq!(r.state, st::STANDBY);
        assert_eq!(log.lock().unwrap().calls.iter().filter(|c| *c == "standby").count(), 1);
    }

    #[test]
    fn output_drain_ends_by_itself() {
        let (mut core, log) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        p.data = vec![0u8; 40];
        run(&mut core, Command::Burst(40), &mut p);
        let r = run(&mut core, Command::Drain(drain_mode::DRAIN_ALL), &mut p);
        assert_eq!((r.status, r.state), (STATUS_OK, st::DRAINING));
        assert!(log.lock().unwrap().calls.contains(&"drain(1)".to_string()));
        // transient state delay 0: the next cycle leaves DRAINING for IDLE
        let r = run(&mut core, Command::GetStatus, &mut p);
        assert_eq!(r.state, st::IDLE);
        // a burst during DRAINING returns to ACTIVE
        let (mut core, _l) = make(StreamConfig { transient_state_delay_ms: 10_000, ..out_cfg() });
        core.set_connected(true);
        run(&mut core, Command::Start, &mut p);
        run(&mut core, Command::Burst(0), &mut p);
        run(&mut core, Command::Drain(drain_mode::DRAIN_EARLY_NOTIFY), &mut p);
        assert_eq!(core.state(), st::DRAINING);
        let r = run(&mut core, Command::GetStatus, &mut p);
        assert_eq!(r.state, st::DRAINING, "the delay has not elapsed");
        p.data = vec![0u8; 8];
        let r = run(&mut core, Command::Burst(8), &mut p);
        assert_eq!(r.state, st::ACTIVE);
        // pause while draining, burst in DRAIN_PAUSED goes to PAUSED, start resumes
        run(&mut core, Command::Drain(drain_mode::DRAIN_ALL), &mut p);
        let r = run(&mut core, Command::Pause, &mut p);
        assert_eq!(r.state, st::DRAIN_PAUSED);
        let r = run(&mut core, Command::Start, &mut p);
        assert_eq!(r.state, st::DRAINING);
        // drain with the unspecified mode is a client error: BAD_VALUE
        let r = run(&mut core, Command::Drain(drain_mode::DRAIN_UNSPECIFIED), &mut p);
        assert_eq!(r.status, STATUS_BAD_VALUE);
    }

    #[test]
    fn output_wrong_state_commands_are_invalid_operations() {
        let (mut core, _l) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        for (c, name) in [
            (Command::Standby, "standby in STANDBY"),
            (Command::Pause, "pause in STANDBY"),
            (Command::Flush, "flush in STANDBY"),
            (Command::Drain(drain_mode::DRAIN_ALL), "drain in STANDBY"),
        ] {
            let r = run(&mut core, c, &mut p);
            assert_eq!(r.status, STATUS_INVALID_OPERATION, "{name}");
            assert_eq!(r.state, st::STANDBY);
        }
        run(&mut core, Command::Start, &mut p);
        assert_eq!(run(&mut core, Command::Start, &mut p).status, STATUS_INVALID_OPERATION, "start in IDLE");
        // a negative burst is a BAD_VALUE
        assert_eq!(run(&mut core, Command::Burst(-1), &mut p).status, STATUS_BAD_VALUE);
        // standby is only valid from IDLE
        p.data = vec![0u8; 4];
        run(&mut core, Command::Burst(4), &mut p);
        assert_eq!(core.state(), st::ACTIVE);
        assert_eq!(run(&mut core, Command::Standby, &mut p).status, STATUS_INVALID_OPERATION);
    }

    #[test]
    fn burst_in_standby_goes_to_paused() {
        // StreamOutWorkerLogic: a burst while STANDBY/PAUSED/DRAIN_PAUSED leaves the stream PAUSED.
        let (mut core, _l) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        p.data = vec![0u8; 16];
        let r = run(&mut core, Command::Burst(16), &mut p);
        assert_eq!((r.status, r.state, r.fmq_byte_count), (STATUS_OK, st::PAUSED, 16));
        let r = run(&mut core, Command::Start, &mut p);
        assert_eq!(r.state, st::ACTIVE);
    }

    #[test]
    fn unconnected_stream_discards_and_reports_unknown_positions() {
        let (mut core, log) = make(out_cfg());
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        p.data = vec![5u8; 64];
        let t = std::time::Instant::now();
        let r = run(&mut core, Command::Burst(64), &mut p);
        assert!(t.elapsed() >= std::time::Duration::from_millis(3), "the missing device simulates a 3 ms transfer");
        assert_eq!(r.fmq_byte_count, 64, "consumed and counted regardless of the connection");
        assert_eq!(r.observable, Position::UNKNOWN_POSITION);
        assert_eq!(r.hardware, Position::UNKNOWN_POSITION);
        assert_eq!(core.frame_count(), 16);
        assert!(log.lock().unwrap().played.is_empty());
        // connected: positions known, refined by the driver
        core.set_connected(true);
        log.lock().unwrap().position_frames_behind = 6;
        let r = run(&mut core, Command::GetStatus, &mut p);
        assert_eq!(r.observable.frames, 10);
        assert_eq!(r.observable.time_ns, 1_000_000);
        log.lock().unwrap().position_unknown = true;
        let r = run(&mut core, Command::GetStatus, &mut p);
        assert_eq!(r.observable, Position::UNKNOWN_POSITION);
    }

    #[test]
    fn driver_failures_put_the_stream_in_error() {
        let (mut core, log) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        log.lock().unwrap().fail_start = true;
        let r = run(&mut core, Command::Start, &mut p);
        assert_eq!(r.state, st::ERROR);
        // in ERROR only getStatus is useful: burst is refused
        assert_eq!(run(&mut core, Command::Burst(0), &mut p).status, STATUS_INVALID_OPERATION);
        let (mut core, log) = make(out_cfg());
        core.set_connected(true);
        run(&mut core, Command::Start, &mut p);
        log.lock().unwrap().fail_transfer = true;
        p.data = vec![0u8; 8];
        let r = run(&mut core, Command::Burst(8), &mut p);
        assert_eq!(r.state, st::ERROR);
    }

    #[test]
    fn partial_consumption_with_a_callback_goes_transferring_and_back() {
        let (mut core, log) = make(StreamConfig { has_async_callback: true, ..out_cfg() });
        core.set_connected(true);
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        log.lock().unwrap().accept_frames = Some(1);
        p.data = vec![0u8; 16];
        let r = run(&mut core, Command::Burst(16), &mut p);
        assert_eq!((r.fmq_byte_count, r.state), (4, st::TRANSFERRING));
        // no burst in TRANSFERRING
        assert_eq!(run(&mut core, Command::Burst(4), &mut p).status, STATUS_INVALID_OPERATION);
        // the driver says that it is ready again: onTransferReady, back to ACTIVE
        let ev = core.on_driver_event(DriverEvent::BufferState { frames_left: 100 });
        assert_eq!(ev, vec![CallbackEvent::TransferReady]);
        assert_eq!(core.state(), st::ACTIVE);
        // pause while TRANSFERRING -> TRANSFER_PAUSED, flush -> IDLE
        log.lock().unwrap().accept_frames = Some(1);
        p.data = vec![0u8; 16];
        run(&mut core, Command::Burst(16), &mut p);
        assert_eq!(core.state(), st::TRANSFERRING);
        assert_eq!(run(&mut core, Command::Pause, &mut p).state, st::TRANSFER_PAUSED);
        assert_eq!(run(&mut core, Command::Flush, &mut p).state, st::IDLE);
    }

    #[test]
    fn async_drain_early_notify_sends_two_drain_ready() {
        let (mut core, _l) = make(StreamConfig { has_async_callback: true, ..out_cfg() });
        core.set_connected(true);
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        p.data = vec![0u8; 8];
        run(&mut core, Command::Burst(8), &mut p);
        let r = run(&mut core, Command::Drain(drain_mode::DRAIN_EARLY_NOTIFY), &mut p);
        assert_eq!(r.state, st::DRAINING);
        // there is still data in the clip: the first onDrainReady (room for the next clip)
        assert_eq!(core.on_driver_event(DriverEvent::ClipState { frames_left: 10, has_next_clip: false }), vec![CallbackEvent::DrainReady]);
        assert_eq!(core.state(), st::DRAINING);
        // the clip ended: the second one, and the stream is IDLE
        assert_eq!(core.on_driver_event(DriverEvent::ClipState { frames_left: 0, has_next_clip: false }), vec![CallbackEvent::DrainReady]);
        assert_eq!(core.state(), st::IDLE);
        // DRAIN_ALL: one notification
        run(&mut core, Command::Burst(0), &mut p);
        run(&mut core, Command::Drain(drain_mode::DRAIN_ALL), &mut p);
        assert_eq!(core.on_driver_event(DriverEvent::ClipState { frames_left: 0, has_next_clip: true }), vec![CallbackEvent::DrainReady]);
        assert_eq!(core.state(), st::TRANSFERRING, "the next clip is waiting");
    }

    #[test]
    fn force_flags() {
        let (mut core, _l) = make(StreamConfig { force_synchronous_drain: true, ..out_cfg() });
        core.set_connected(true);
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        p.data = vec![0u8; 8];
        run(&mut core, Command::Burst(8), &mut p);
        assert_eq!(run(&mut core, Command::Drain(drain_mode::DRAIN_ALL), &mut p).state, st::IDLE);
        let (mut core, _l) = make(StreamConfig { force_transient_burst: true, has_async_callback: true, ..out_cfg() });
        core.set_connected(true);
        run(&mut core, Command::Start, &mut p);
        p.data = vec![0u8; 16];
        let r = run(&mut core, Command::Burst(16), &mut p);
        assert_eq!(r.fmq_byte_count, 12, "one frame short");
        assert_eq!(r.state, st::TRANSFERRING);
    }

    #[test]
    fn input_lifecycle() {
        let (mut core, log) = make(in_cfg());
        core.set_connected(true);
        log.lock().unwrap().input_fill = 0x55;
        let mut p = port();
        p.capacity = 64;
        // start: STANDBY -> IDLE
        assert_eq!(run(&mut core, Command::Start, &mut p).state, st::IDLE);
        // a burst reads what fits in the queue (64 bytes) even if the client asks for more
        let r = run(&mut core, Command::Burst(1000), &mut p);
        assert_eq!((r.status, r.state, r.fmq_byte_count), (STATUS_OK, st::ACTIVE, 64));
        assert_eq!(p.data, vec![0x55; 64]);
        assert_eq!(r.observable.frames, 16);
        assert_eq!(r.latency_ms, 17);
        // the client read it
        p.data.clear();
        let r = run(&mut core, Command::Burst(20), &mut p);
        assert_eq!(r.fmq_byte_count, 20);
        // pause (ACTIVE -> PAUSED), burst resumes to ACTIVE, drain (ACTIVE -> DRAINING), a burst finishes the drain -> STANDBY
        p.data.clear();
        assert_eq!(run(&mut core, Command::Pause, &mut p).state, st::PAUSED);
        run(&mut core, Command::Burst(4), &mut p);
        assert_eq!(core.state(), st::ACTIVE);
        p.data.clear();
        assert_eq!(run(&mut core, Command::Drain(drain_mode::DRAIN_UNSPECIFIED), &mut p).state, st::DRAINING);
        p.data.clear();
        assert_eq!(run(&mut core, Command::Burst(4), &mut p).state, st::STANDBY);
        // flush only in PAUSED, standby only in IDLE
        assert_eq!(run(&mut core, Command::Flush, &mut p).status, STATUS_INVALID_OPERATION);
        run(&mut core, Command::Start, &mut p);
        assert_eq!(run(&mut core, Command::Standby, &mut p).state, st::STANDBY);
        // an input stream does not support DRAIN_ALL
        run(&mut core, Command::Start, &mut p);
        p.data.clear();
        run(&mut core, Command::Burst(4), &mut p);
        assert_eq!(run(&mut core, Command::Drain(drain_mode::DRAIN_ALL), &mut p).status, STATUS_BAD_VALUE);
    }

    #[test]
    fn input_unconnected_delivers_silence() {
        let (mut core, log) = make(in_cfg());
        let mut p = port();
        p.capacity = 32;
        run(&mut core, Command::Start, &mut p);
        let r = run(&mut core, Command::Burst(32), &mut p);
        assert_eq!(r.fmq_byte_count, 32);
        assert_eq!(p.data, vec![0u8; 32]);
        assert!(log.lock().unwrap().calls.iter().all(|c| !c.starts_with("transfer")));
        assert_eq!(r.observable, Position::UNKNOWN_POSITION);
    }

    #[test]
    fn exit_command_and_cookie() {
        let (mut core, log) = make(out_cfg());
        let mut p = port();
        // a wrong non-zero cookie: ignored, no reply
        let s = core.handle(Command::HalReservedExit(77), 0, &mut p);
        assert!(s.reply.is_none() && !s.exit);
        assert!(!core.is_closed());
        // cookie 0 (a VTS test): replied with BAD_VALUE, the stream goes on
        let s = core.handle(Command::HalReservedExit(0), 0, &mut p);
        assert_eq!(s.reply.unwrap().status, STATUS_BAD_VALUE);
        assert!(!s.exit);
        // the right cookie: the driver is shut down, the worker exits, no reply
        let s = core.handle(Command::HalReservedExit(out_cfg().exit_cookie), 0, &mut p);
        assert!(s.reply.is_none() && s.exit);
        assert!(core.is_closed());
        assert_eq!(core.state_prior_to_closing(), st::STANDBY);
        assert!(log.lock().unwrap().calls.contains(&"shutdown".to_string()));
        // close() after that does nothing more
        assert_eq!(core.close(), st::STANDBY);
        assert_eq!(log.lock().unwrap().calls.iter().filter(|c| *c == "shutdown").count(), 1);
    }

    #[test]
    fn close_remembers_the_state_before() {
        let (mut core, _l) = make(out_cfg());
        core.set_connected(true);
        let mut p = port();
        run(&mut core, Command::Start, &mut p);
        assert_eq!(core.close(), st::IDLE);
        assert!(core.is_closed());
    }

    #[test]
    fn invalid_frame_size_is_refused() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(DriverLog::default()));
        let d = FakeDriver { log, is_input: false };
        assert!(StreamCore::new(StreamConfig { frame_size: 0, ..out_cfg() }, Box::new(d)).is_err());
    }
}
