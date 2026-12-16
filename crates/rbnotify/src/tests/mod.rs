//! Scenario tests. `fake` has the recording [`FakeHost`] and builders; each other module groups the
//! scenarios of one area. Scenario lists are in docs/core/rbnotify.md.

pub mod fake;

mod alerts;
mod channels;
mod enqueue;
mod flags;
mod groups;
mod listeners;
mod persist;
mod polite;
mod random;
mod ranking;
mod snooze;
mod toasts;
mod zen;
