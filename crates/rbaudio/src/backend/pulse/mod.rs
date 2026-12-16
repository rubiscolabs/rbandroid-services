//! A PulseAudio native-protocol client (the host's `pipewire-pulse` speaks it) as the HAL's audio backend.
//!
//! * [`proto`]: command numbers, tagstructs, framing, the stream-creation and latency messages.
//! * [`conn`]: a blocking connection (auth, request/reply, the server's notifications).
//! * [`stream`]: [`PulseSink`], [`PulseSource`], [`PulseBackend`].
//! * [`fake`]: a fake server for the tests.
//!
//! The protocol subset: `AUTH`, `SET_CLIENT_NAME`, `CREATE_PLAYBACK_STREAM`, `CREATE_RECORD_STREAM`,
//! `DELETE_*_STREAM`, `CORK_*_STREAM`, `FLUSH_*_STREAM`, `DRAIN_PLAYBACK_STREAM`, `GET_PLAYBACK_LATENCY`,
//! `GET_RECORD_LATENCY`, `SET_SINK_INPUT_VOLUME`, `SET_SINK_INPUT_MUTE`, and from the server `REQUEST`, `UNDERFLOW`,
//! `OVERFLOW`, `STARTED`, `*_STREAM_KILLED`, `*_STREAM_SUSPENDED` plus the record data. Shared memory is not negotiated.

pub mod conn;
pub mod fake;
pub mod proto;
pub mod stream;

pub use stream::{PulseBackend, PulseConfig, PulseSink, PulseSource};

#[cfg(test)]
mod tests;
