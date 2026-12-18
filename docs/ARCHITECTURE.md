# Architecture

## The big picture

Android apps talk to the system through binder, a kernel message bus. On a normal phone the other end is
`system_server`, a large Java program. Here it is `rbserver`, a Rust program. Apps cannot tell the difference: they run on
the real ART runtime and the real `framework.jar`, and rbserver answers the same binder calls with the same byte layouts.

```
 app process (real ART + framework.jar)
        | binder
 rbserver  ──  activities, tasks, windows, input, packages, permissions, notifications, keyboard, network, ...
        |
 rbsm (service manager), rbinstalld, zygote, audioserver, SurfaceFlinger replacement (rbsf)
```

`rbinit` starts everything. It plays the role of Android's `init`, but it does not run a full Android boot: it sets up
the mounts, properties and environment the real zygote expects, then starts only the pieces Rubisco needs. There is no
SystemUI, launcher or `system_server`. The Rubisco shell does what those did.

Android 16 QPR2 (API 36.1) is the target. Version-specific code is kept in modules named after the version
(`android16`) so a later Android version is a matter of changing those.

## Layers

Each Android service is split into three layers, each in its own crate:

1. **Core** (`rbpm`, `rbperm`, `rbtask`, `rbwm`, `rbime`, `rbnotify`, ...): the state and the rules, as plain Rust. No binder,
   no threads, no clock of its own, no filesystem except through a trait. Whatever it needs from the outside world (start a
   process, write a file, tell the shell something) goes through a `Host` trait or is returned as a list of effects. Tests
   use a recording fake host, so a core is tested without Android and the same code runs unchanged in the server.
2. **Wire formats** (`rbabi-*`): the exact byte layouts of the Android 16 parcelables, written by hand from the Android
   sources and tested with golden byte vectors. `rbaidl` and `rbifaces` generate the binder interface code from AIDL files.
3. **Face** (`rbsvc-*`): the binder service. It decodes calls with the wire formats, calls the core, and applies the core's
   effects. Faces are thin.

`rbserver` is the composition root. It builds every core and face and connects them: `crates/rbserver/src/system.rs` is the
whole wiring in startup order, and the `*glue.rs` files there implement the traits one service needs from another (for
example the activity manager asking the package manager what a service intent resolves to).

The rules a core follows:

- Android's behavior is the specification, taken from the Android 16 sources: reproduce what apps can observe (state
  changes, callback order, error cases, defaults), not the Java class structure.
- Rubisco differs on purpose: one user, no lock screen, no SystemUI, one task is one shell window, and the shell owns the
  notification, keyboard and app-switching UI. Where Android calls a component Rubisco does not have, a trait is the seam.
- Everything has tests. Scenario tests mirror Android behavior; parsers and invariants get property or fuzz tests.
- `unsafe` only at the kernel boundary, with a `// SAFETY:` comment.

## What rbserver hosts

| Android service | Core | Face |
|---|---|---|
| permissions, AppOps | `rbperm` | `rbsvc-perm` |
| package manager | `rbpm` (+ `rbapk`, `rbinstalld`) | `rbsvc-pm` |
| activity manager | `rbproc`, `rbbcast`, `rbpi` | `rbsvc-am` |
| activity task manager | `rbtask` | `rbsvc-task` |
| window and display manager | `rbwm` | `rbsvc-window` |
| input | `rbinput` | (in `rbserver`) |
| SurfaceFlinger | `rbsf` (+ `rbgralloc`, `rbwayland`) | (binder service in `rbsf`) |
| keyboard | `rbime` | `rbsvc-ime` |
| notifications | `rbnotify` | `rbsvc-notify` |
| network, VPN, Wi-Fi state | `rbnet`, `rbvpn` | `rbsvc-net` |
| autofill, credentials | `rbautofill` | `rbsvc-autofill` |
| audio | `rbaudio` (HAL), `rbsvc-audio` (control) | `rbserver::audioface` |
| sensors, vibrator | `rbsensor`, `rbhaptics` | `rbserver::sensorface`, `vibface` |
| about 25 small services (clipboard, power, alarms, ...) | `rbmisc` | `rbserver::miscface` |
| every other service name | none | a catch-all that logs the call and answers "not supported" |

The catch-all is how new work is found: run an app, look for `UNIMPLEMENTED <service> ... code=N` in the log, and implement
or neutrally answer that call.

## Startup order (inside rbserver)

1. Open the binder device and start the thread pool.
2. Permission service, then package manager (waits for `installd`, scans installed apps).
3. Activity manager, then `rbsf` (display and a 60 Hz vsync thread) and the window manager.
4. Activity task manager, pending-intent and URI-grant service.
5. Keyboard, notifications, the small services, and the catch-all for the rest.
6. Boot completion: `sys.boot_completed=1`, and `rbinit` sees the `SYSTEM READY` line.

## Locking order

Write new code against this: **activity manager state → package manager → permission service**. Nobody takes a
lower lock while holding a higher one in reverse. In practice:

- A service that calls out to something else (broadcasts, killing a process, a dialog, installd) queues the call and makes it
  after releasing its own lock.
- The permission service delivers its effects after releasing its lock. Never call it from inside an activity-manager
  effect while holding a lock of your own.
- Core effects are pumped without the core's lock held.

## The shell bridge

With `--shell-bus`, rbserver also connects to the Rubisco shell over D-Bus (`rbshell`, with the trait definitions in
`rbshell-api`). The shell supplies the things Android would have shown itself: permission and install dialogs, the
keyboard, the status bar and notification UI, the app grid, orientation and system padding. Without the flag, defaults log
the request and carry on, which is what the test rigs use.

Windows reach the screen through `rbwayland`, which turns each Android task into a Wayland window.

## Where to read next

- Crate-level notes: `crates/*/README.md` and the module docs at the top of each `lib.rs` (these are the up-to-date
  reference for each core).
- How to run it: [RUNNING.md](RUNNING.md). Adding to it: [EXTENDING.md](EXTENDING.md).
