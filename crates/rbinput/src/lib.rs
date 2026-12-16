//! `rbinput`: Android's input pipeline in Rust, from the shell's raw events to each app's
//! `InputChannel`. Replaces `InputManagerService` + `InputDispatcher` for Rubisco; real apps
//! (`ViewRootImpl`'s native `InputConsumer`) are the peer. Reference: Android 16 QPR2
//! (`frameworks/native/libs/input`, `services/inputflinger/dispatcher`).
//!
//! * [`transport`]: bit-exact `InputMessage`, `InputChannel` (real socketpairs), publisher and a
//!   test consumer. The only module that touches fds.
//! * [`dispatcher`]: the functional core (`Dispatcher<C: Connection>`): routing, focus, touch
//!   state, ANR, injection, key repeat, pointer capture. No clock, no threads.
//! * [`conn`]: the `Connection` trait (real socket / fake).
//! * [`window`]: `WindowInfo` and friends, handed over by the window manager.
//! * [`devices`]: the device list and the `IInputManager` answers.
//! * [`ingress`]: raw shell events -> `NotifyKeyArgs`/`NotifyMotionArgs`.
//!
//! See `docs/core/rbinput.md`.

pub mod conn;
pub mod consts;
pub mod devices;
pub mod dispatcher;
pub mod event;
pub mod geom;
pub mod ingress;
pub mod keymap;
pub mod transport;
pub mod window;

pub use dispatcher::{Config, DefaultPolicy, Dispatcher, Effect, InputError, Policy};
pub use transport::Token;
