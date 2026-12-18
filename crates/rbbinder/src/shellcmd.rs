//! `IBinder::shellCommand` (`SHELL_COMMAND_TRANSACTION`, `_CMD`): what the framework's `cmd` tool, `am`, `pm`, `wm`, `settings` and every app that shells out
//! send to a service. Android's `BBinder::onTransact` answers it for all of them; here the services are table faces that know nothing of it, so it is done
//! once, in the binder layer: a handler is registered per interface descriptor, the arguments are parsed, the handler writes to the caller's `out` / `err`
//! file descriptors, and its exit code goes to the caller's `IResultReceiver`. An object whose descriptor has no handler gets the transaction as before.
//!
//! Wire (`BBinder.cpp`): `in`, `out`, `err` file descriptors, `int32 argc` + `argc` x `String16`, a strong binder (`IShellCallback`, optional), a strong binder
//! (`IResultReceiver`). The result goes as `IResultReceiver.send(int resultCode)`: interface token, `int32`, one-way, transaction 1 (the C++ receiver of
//! `cmd` reads only the int; the Java one also reads a nullable `Bundle`: a null marker follows, harmless to the C++ one).

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use crate::binder::{SpIBinder, FLAG_ONEWAY};
use crate::parcel::Parcel;
use crate::status::*;

/// A service's shell commands.
pub trait ShellCommand: Send + Sync + 'static {
    /// Runs `args` (without the program name: `["list", "packages"]`), writing its output to `out` / `err`; the exit code (0 = success).
    fn run(&self, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32;
}

const RESULT_RECEIVER: &str = "com.android.internal.os.IResultReceiver";

fn registry() -> &'static Mutex<HashMap<String, Arc<dyn ShellCommand>>> {
    static R: OnceLock<Mutex<HashMap<String, Arc<dyn ShellCommand>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Registers the handler of the objects whose interface descriptor is `descriptor` (`android.app.IActivityManager`).
pub fn register(descriptor: &str, h: Arc<dyn ShellCommand>) {
    registry().lock().unwrap_or_else(|e| e.into_inner()).insert(descriptor.to_string(), h);
}

/// `None`: nobody handles this descriptor (the object's own `on_transact` gets the call).
pub(crate) fn dispatch(descriptor: &str, data: &mut Parcel) -> Option<StatusT> {
    let h = registry().lock().unwrap_or_else(|e| e.into_inner()).get(descriptor).cloned();
    match h {
        Some(h) => Some(run(&*h, data)),
        // `Binder.onShellCommand` of a service that does not override it: "No shell command implementation." and result -1. Without it the
        // `cmd` tool waited for its IResultReceiver for ever (`cmd uimode night` hung a CTS run for 90 s).
        None if data.data_avail() > 0 => Some(run(&NoShellCommand, data)),
        None => None,
    }
}

struct NoShellCommand;

impl ShellCommand for NoShellCommand {
    fn run(&self, _args: &[String], _out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let _ = writeln!(err, "No shell command implementation.");
        -1
    }
}

fn run(h: &dyn ShellCommand, data: &mut Parcel) -> StatusT {
    // a descriptor may be missing (`-1`): then the stream is /dev/null for us
    let (_stdin, out, err) = match (data.read_file_descriptor(), data.read_file_descriptor(), data.read_file_descriptor()) {
        (Ok(i), Ok(o), Ok(e)) => (i, o, e),
        _ => return BAD_VALUE,
    };
    let argc = match data.read_i32() {
        Ok(n) if (0..=4096).contains(&n) => n,
        _ => return BAD_VALUE,
    };
    let mut args = Vec::with_capacity(argc as usize);
    for _ in 0..argc {
        match data.read_string16() {
            Ok(a) => args.push(a.unwrap_or_default()),
            Err(e) => return e,
        }
    }
    let _callback = data.read_strong_binder().ok().flatten();
    let receiver = data.read_strong_binder().ok().flatten();
    let mut out = std::fs::File::from(out);
    let mut err = std::fs::File::from(err);
    let code = h.run(&args, &mut out, &mut err);
    let _ = out.flush();
    let _ = err.flush();
    drop((out, err));
    send_result(receiver, code);
    OK
}

fn send_result(receiver: Option<SpIBinder>, code: i32) {
    if let Some(r) = receiver {
        let mut p = Parcel::new();
        p.write_interface_token(RESULT_RECEIVER);
        p.write_i32(code);
        p.write_i32(0); // a null Bundle (the Java receiver)
        let _ = r.transact(1, &p, FLAG_ONEWAY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;
    impl ShellCommand for Echo {
        fn run(&self, args: &[String], out: &mut dyn Write, _err: &mut dyn Write) -> i32 {
            let _ = writeln!(out, "{}", args.join(" "));
            args.len() as i32
        }
    }

    #[test]
    fn a_descriptor_without_a_handler_is_not_ours() {
        let mut p = Parcel::new();
        assert!(dispatch("android.os.INobody", &mut p).is_none()); // nothing to read: not a shell command parcel
        register("android.os.ITest", Arc::new(Echo));
        // a handler is found, an empty parcel is a bad one
        assert_eq!(dispatch("android.os.ITest", &mut Parcel::new()), Some(BAD_VALUE));
    }
}
