//! The seam between the dispatcher and the outside world for publishing: a `Connection` is the
//! server end of one input channel (`Connection` + `InputPublisher` in the C++).
//!
//! * `SocketConnection` wraps a real `InputChannel` (real fds, used by the server).
//! * `FakeConnection` records every published message in shared state and lets a test script the
//!   consumer's behaviour (channel full, peer closed, `Finished` replies). It is also the
//!   "`Publish{connection, message}` effect" form: the host can drain `FakeState::sent`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::transport::{InputChannel, InputMessage, InputPublisher, MessageBody, Status};

/// Server end of an input channel as seen by the dispatcher.
pub trait Connection {
    /// Channel name (for logs and ANR text).
    fn name(&self) -> &str;
    /// Publish one message. `Err(WouldBlock)` = channel full (nothing was sent), `Err(DeadObject)`
    /// = peer gone, anything else = broken channel.
    fn send(&mut self, msg: &InputMessage) -> Result<(), Status>;
    /// Receive one consumer response (`Finished` / `Timeline`). `Err(WouldBlock)` = none pending.
    fn receive(&mut self) -> Result<InputMessage, Status>;
}

/// A real input channel.
pub struct SocketConnection {
    publisher: InputPublisher,
}

impl SocketConnection {
    pub fn new(channel: InputChannel) -> SocketConnection {
        SocketConnection { publisher: InputPublisher::new(channel) }
    }
    pub fn channel(&self) -> &InputChannel {
        self.publisher.channel()
    }
}

impl Connection for SocketConnection {
    fn name(&self) -> &str {
        self.publisher.channel().name()
    }
    fn send(&mut self, msg: &InputMessage) -> Result<(), Status> {
        self.publisher.channel().send_message(msg)
    }
    fn receive(&mut self) -> Result<InputMessage, Status> {
        self.publisher.channel().receive_message()
    }
}

/// Shared, inspectable state of a `FakeConnection`.
#[derive(Debug)]
pub struct FakeState {
    /// Every message the dispatcher published, in order.
    pub sent: Vec<InputMessage>,
    /// Messages published but not yet "read" by the fake consumer (socket buffer occupancy).
    pub unread: usize,
    /// `send` returns `WouldBlock` once `unread >= capacity`.
    pub capacity: usize,
    /// Peer closed: `send` and `receive` fail with `DeadObject`.
    pub dead: bool,
    /// Make `send` fail with this status once (for error-path tests).
    pub fail_next_send: Option<Status>,
    /// Consumer responses waiting to be received by the dispatcher.
    pub inbox: VecDeque<InputMessage>,
}

impl Default for FakeState {
    fn default() -> Self {
        FakeState {
            sent: Vec::new(),
            unread: 0,
            capacity: usize::MAX,
            dead: false,
            fail_next_send: None,
            inbox: VecDeque::new(),
        }
    }
}

/// Test fake `Connection`. Keep the `Rc` returned by `FakeConnection::new` to drive/inspect it.
pub struct FakeConnection {
    name: String,
    state: Rc<RefCell<FakeState>>,
}

impl FakeConnection {
    pub fn new(name: &str) -> (FakeConnection, Rc<RefCell<FakeState>>) {
        let state = Rc::new(RefCell::new(FakeState::default()));
        (FakeConnection { name: name.to_string(), state: state.clone() }, state)
    }
}

impl Connection for FakeConnection {
    fn name(&self) -> &str {
        &self.name
    }
    fn send(&mut self, msg: &InputMessage) -> Result<(), Status> {
        let mut s = self.state.borrow_mut();
        if s.dead {
            return Err(Status::DeadObject);
        }
        if let Some(e) = s.fail_next_send.take() {
            return Err(e);
        }
        if s.unread >= s.capacity {
            return Err(Status::WouldBlock);
        }
        // Like the real sender, validate by round-tripping through the wire encoding.
        let bytes = msg.encode()?;
        let decoded = InputMessage::decode(&bytes).map_err(|_| Status::BadValue)?;
        s.unread += 1;
        s.sent.push(decoded);
        Ok(())
    }
    fn receive(&mut self) -> Result<InputMessage, Status> {
        let mut s = self.state.borrow_mut();
        if let Some(m) = s.inbox.pop_front() {
            return Ok(m);
        }
        if s.dead {
            Err(Status::DeadObject)
        } else {
            Err(Status::WouldBlock)
        }
    }
}

impl FakeState {
    /// The fake consumer drained its socket: room for `capacity` more messages.
    pub fn consume_all(&mut self) {
        self.unread = 0;
    }
    /// Queue a `Finished` reply from the app.
    pub fn reply_finished(&mut self, seq: u32, handled: bool, consume_time: i64) {
        self.inbox.push_back(InputMessage::finished(seq, handled, consume_time));
    }
    /// `sent` filtered to motion messages.
    pub fn motions(&self) -> Vec<&crate::transport::MotionBody> {
        self.sent
            .iter()
            .filter_map(|m| match &m.body {
                MessageBody::Motion(b) => Some(b),
                _ => None,
            })
            .collect()
    }
    pub fn keys(&self) -> Vec<&crate::transport::KeyBody> {
        self.sent
            .iter()
            .filter_map(|m| match &m.body {
                MessageBody::Key(b) => Some(b),
                _ => None,
            })
            .collect()
    }
    /// Sequence numbers of everything published, in order.
    pub fn seqs(&self) -> Vec<u32> {
        self.sent.iter().map(|m| m.seq).collect()
    }
    /// A compact description of the stream, e.g. `["DOWN", "MOVE", "UP"]` / `["KEY_DOWN"]`.
    pub fn describe(&self) -> Vec<String> {
        self.sent
            .iter()
            .map(|m| match &m.body {
                MessageBody::Motion(b) => crate::event::motion_action_to_string(b.action),
                MessageBody::Key(k) => {
                    format!("KEY_{}", if k.action == 0 { "DOWN" } else { "UP" })
                }
                MessageBody::Focus(f) => format!("FOCUS({})", f.has_focus),
                MessageBody::Capture(c) => format!("CAPTURE({})", c.pointer_capture_enabled),
                MessageBody::TouchMode(t) => format!("TOUCH_MODE({})", t.is_in_touch_mode),
                MessageBody::Drag(_) => "DRAG".into(),
                MessageBody::Finished(_) => "FINISHED".into(),
                MessageBody::Timeline(_) => "TIMELINE".into(),
            })
            .collect()
    }
}
