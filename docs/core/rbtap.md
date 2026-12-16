# rbtap: recording real binder conversations (the correctness oracle)

Purpose: boot the real Android 16 userland with its real `system_server`, record what really crosses
binder (requests, replies, callbacks, fds, objects), and use the recordings as golden test data for the
Rust services that replace it. Crate `crates/rbtap`; one helper in `rbbinder` (`parcel_edit.rs`).

| piece | what | status |
|---|---|---|
| `rbtrace` (bin + `rbtap::ptrace`, `rbtap::observe`) | ptrace tracer: follows a process tree, decodes `BINDER_WRITE_READ` buffers into transactions. **Needs no change to Android and no identity tricks. Use this for the real userland.** | tested in the VM |
| `rbtap::tap` (`TapFactory`, `TapNode`, `TapServiceManager`), bin `rbtap-sm` | man-in-the-middle proxy handed out by the service manager. Useful, but see "limits": it cannot preserve the caller's **pid** | tested in the VM |
| `rbtap::replay` (`Replayer`) | feeds recorded requests to a `Remotable` under test and compares replies | unit-tested with synthetic recordings |
| `rbtap::decode`, `rbtrace dump/calls` | pretty printer, method names from `.aidl` sources | unit + e2e tested |
| `rbbinder::parcel_edit` | `Parcel::map_binders`, `binder_object_offsets`, `raw_object_kinds`, `object_records`, `Parcel::from_recording` | unit + driver tests |

## 1. The decision: ptrace first, the tap second

The task as first stated was a tap: `rbsm` (the context manager) hands out taps instead of the real
binders, so every conversation is observed and forwarded. It works (section 4) but it **changes who the
caller is**: the real service sees the tap's pid, and `system_server` uses `Binder.getCallingPid()` all over
(`ActivityManagerService.attachApplication` looks the app up by calling pid; `checkPermission(perm, pid, uid)`;
`ProcessRecord` lookups). Measured facts about the kernel (Linux 7.3.6, Rust binder, the host kernel of the VM rig):

| question | answer | how |
|---|---|---|
| Can a process send a transaction as another **uid**? | **Yes**: the driver reports the *sending thread's* uid. A raw per-thread `setresuid(uid, uid, -1)` (needs `CAP_SETUID`, i.e. a root tap) changes what the receiver sees as `calling_uid()`. | `examples/probe.rs` A2; `tests/tap.rs::spoof_uid_forwards_the_callers_uid` |
| ... as another **pid**? | **No.** `sender_pid` is the sender's process (tgid), set by the driver. | driver source; probe A0 (pid reported = ours) |
| Does opening the device as another uid help (per-connection creds)? | Not needed; binderfs devices are root-only (0600) so a uid-1000 thread could not even open it (EACCES, probe A1). The old C driver took `proc->cred` at open; not measured here. | probe A1 |
| Can the kernel tracepoints give us payloads? | **No.** `rust_binder/binder_transaction` has `debug_id, target_node, to_proc, to_thread, reply, code, flags`; `binder_transaction_received` only `debug_id`; `binder_command/return` only the command word; `binder_transaction_fd_send` the fd number. No data, no uid. (`mount -t tracefs`, `events/rust_binder/*/format`.) The C driver's `binder_logs/transaction_log` is metadata only as well. Payloads need ptrace or eBPF. | probe B |
| Does ptrace see complete parcels with sender pid/uid? | **Yes**: at `ioctl(BINDER_WRITE_READ)` entry the write buffer holds the `BC_TRANSACTION` with `buffer`/`offsets` pointers into the sender's memory; at exit the read buffer holds `BR_TRANSACTION` (with `sender_pid`, `sender_euid`) and `BR_REPLY` pointing into the receiver's binder mmap, readable through `/proc/PID/mem`. | `tests/trace.rs`: 41 of 41 parcels byte-identical to what the programs sent/received |

So the tracer observes the **unmodified** conversation (real pids, real uids, real handles, no extra
transactions) and is the oracle for real Android. The tap remains for what ptrace cannot do (inject, or
observe with the caller's identity replaced on purpose) and for test rigs where the real services do not
look at the pid.

**Best workable strategy to record the real userland**: run the whole thing under `rbtrace` (section 3).
Record both ends where both are traced: each call then appears as `tx_out` (caller view) and `tx_in`
(callee view), linked. For the golden corpus of a service we replace, use the **server-side view** of
`system_server`'s own services (`Side::Server`, `pid == system_server`): exactly the bytes our service must
accept and the bytes it must produce.

## 2. Recording format (version 1): JSON lines

One JSON object per line, UTF-8, `\n` separated, integers only (no floats; 64-bit values fit i64).
Every event has `"ev"` (kind) and `"t"` (nanoseconds, `CLOCK_MONOTONIC`, of the machine that recorded).
Data is **hex** (lower case, no separators) of the parcel bytes exactly as that side saw them: binder objects
are the 24-byte `flat_binder_object`s as seen in *that process* (handle / node pointer / fd number), each
followed by its 4-byte stability word (libbinder `finishFlattenBinder`) which is plain data.

| `ev` | fields | meaning |
|---|---|---|
| `header` | `v` (=1), `tool`, `arch`, `clock`, `mode`, `cmd` (strings, free) | first line |
| `proc` | `pid` (tgid), `what` = `seen`/`exec`/`exit`, `ppid`, `comm`, `cmdline` | process names for labelling |
| `tx_out` | `id`, `pid`, `tid`, `handle`, `code`, `flags`, `data`, `offs`, `fds` | `BC_TRANSACTION` issued by a traced thread (caller side) |
| `tx_in` | `id`, `pid`, `tid`, `node`, `cookie`, `code`, `flags`, `from_pid`, `from_uid`, `data`, `offs`, `fds`, [`link`], [`secctx`], [`name`] | `BR_TRANSACTION` received (callee side); a tap logs its requests as `tx_in` with `name` = the tap's name |
| `rep_out` | `re`, `pid`, `tid`, `flags`, [`status`], `data`, `offs`, `fds` | `BC_REPLY` (callee side; a tap's replies too) |
| `rep_in` | `re`, `pid`, `tid`, [`from_pid`], `flags`, [`status`], `data`, `offs`, `fds` | `BR_REPLY` (caller side) |
| `fail` | `re`, `pid`, `tid`, `what` = `dead_reply`/`failed_reply`/`frozen_reply` | the call `re` got no reply |
| `drop` | `re`, `pid`, `tid` | a `tx_out` the driver did not consume (retracts it) |
| `death` | `pid`, `tid`, `what` = `request`/`clear`/`notify`/`done`, `handle`, `cookie` | death notification traffic |

* `id`: unique per request in the recording. `re`: the `id` of the request being answered (0 = unknown, e.g.
  a thread attached mid-call). Replies are tied to requests by a per-thread stack of open calls (a thread that
  is served a nested call replies to the innermost `tx_in`); with seccomp mode this is exact from the first
  instruction of the tree.
* `link` (on `tx_in`): the `id` of the `tx_out` that caused it, when both ends are in the recording (matched
  by sender pid, code, one-way, length and the bytes outside the object records; **one-way transactions
  report `sender_pid` 0 in the kernel**, so one-ways match without the pid check).
* `offs`: the offsets array of the transaction (positions of listed binder/fd objects). A null binder is
  plain data and is not listed. `fds`: for each fd object, the target of `/proc/PID/fd/N` when it was read
  (`pipe:[123]`, `/dev/ashmem`, `anon_inode:...`, `memfd:...`), else `fd N`.
* `status`: set when the reply carries a transport status (`TF_STATUS_CODE`, e.g. `-74` UNKNOWN_TRANSACTION)
  instead of data; `data` then holds the 4 status bytes.
* `flags`: the `TF_*` flags as the kernel has them (`bit 0` one-way). `secctx`: SELinux context when the
  receiver asked for it. A payload that could not be read has a `text` (`tx_*`/`rep_*` events).
* Interface token: the parcel starts with `policy, workSource, 'SYST', String16 descriptor`; the decoder
  (`rec::interface_token`) shows it. Method names: `MethodTable` (`descriptor code name` lines, or scanned from
  `.aidl` sources: code = 1 + position among the methods, or the explicit `= N`; `rbtrace dump --aidl
  frameworks/base/core/java`).

Loading: `rbtap::rec::Recording::load(path)`; `rec.calls(Side::Server | Client | Merged)` pairs requests and
replies into `Call`s (`Merged` = server calls plus client calls whose callee was not traced).

## 3. Using it

### rbtrace

```
rbtrace record [-o FILE] [--no-seccomp] [-p PID]... [--] [CMD ARGS...]
rbtrace dump  FILE [--methods TABLE] [--aidl DIR] [--hex N]     # one line per event
rbtrace calls FILE [--side server|client|merged] [--methods T] [--aidl DIR]   # one line per call
```

* `record -- CMD`: forks CMD with a seccomp-bpf filter that returns `RET_TRACE` only for
  `ioctl(_, BINDER_WRITE_READ, _)` (native and 32-bit compat ABI), so the tracer stops two times per binder
  ioctl and **never** for any other syscall. The filter is inherited by every fork/exec, and the tracer follows
  fork/vfork/clone/exec (`PTRACE_O_TRACE*`, `PTRACE_SEIZE`), so zygote's children are traced from their first
  instruction. `PTRACE_O_EXITKILL`: if the tracer dies, the tree dies (a surviving tree would get ENOSYS on every
  binder ioctl). As root the filter is installed without `no_new_privs`; as non-root with it (setuid/file caps
  and SELinux exec transitions are then disabled in the tree).
* `record -p PID`: attaches to every thread of a running process (also follows what they spawn). No filter can
  be injected into a running process, so every syscall of every thread stops twice (`PTRACE_SYSCALL`): fine for
  a short recording of a small daemon, slow for `system_server`. Mid-call attach loses the calls in flight.
* Needs: `CAP_SYS_PTRACE` or same uid + Yama `ptrace_scope` 0/1 for children; Linux 5.3+ (`PTRACE_GET_SYSCALL_INFO`).
  SIGINT/SIGTERM: with `-p` detaches; with a seccomp-spawned tree the tree is killed.

### Recording the real Android userland in the VM (instructions for when `android/rootfs` boots)

1. Start everything that talks binder as **one traced tree**: give `rbtrace` a launcher script that starts
   the real `servicemanager`, `zygote64` (which forks `system_server` and apps) and whatever else, e.g.
   `tools/vm/run.sh ... rbtrace record -o /out/android.jsonl -- /android/start.sh`. Everything the script forks
   is traced and filtered; zygote's app children too. (Do not start `init` as the traced command: PID 1 cannot
   be a tracee; the guest-init's program is already our script.)
2. Smallest useful first recording (no zygote): `rbtrace record -o /out/sm.jsonl -- sh -c
   '/system/bin/servicemanager & sleep 1; service list; dumpsys -l'` then `rbtrace calls /out/sm.jsonl
   --aidl android/src/frameworks_native/libs/binder/aidl`: expect `IServiceManager.listServices`, `getService2`...
3. Full: boot to `system_server` ready, start the scenario (launch an app with `am start` from a traced shell),
   stop, then `rbtrace calls --side server rec.jsonl | grep system_server` and extract the calls of one interface
   into golden files (a `Call` has the request/reply bytes, the caller pid/uid, the object offsets).
4. Android 16 specifics to expect: stability words after objects (handled), `getService2` unions, one-way
   `IApplicationThread` calls, `BR_TRANSACTION_SEC_CTX` only if the receiver requested it.

### The tap in rbsm / rbtap-sm

```rust
let sink = Arc::new(rbtap::tap::JsonlSink::create("/out/tap.jsonl")?);
let factory = rbtap::tap::TapFactory::new(sink, rbtap::tap::TapOptions::default());
let sm = rbtap::tap::TapServiceManager::new(Arc::new(rbsm::ServiceManager::new()), factory);
ps.become_context_manager(Arc::new(sm))?;      // rbsm in tap mode
```

`TapServiceManager` forwards every transaction to the wrapped registry in-process (so the registry still sees the
real caller's uid/pid), does not wrap binders in requests to the registry (a service being added reaches it as it
is), wraps every binder in its replies (`getService` -> tap named after the service) and wraps the callbacks of
`registerForNotifications`. A `TapNode` (one per real object; the same real object always gets the same tap, a tap
that comes back is unwrapped to the real object) logs `tx_in`/`rep_out` as above, maps the binders in the
request (owner pid = caller) and in the reply through the factory, forwards with the same code and flags (one-way
stays one-way, sync waits), and preserves transport errors (`DEAD_OBJECT`, `UNKNOWN_TRANSACTION`...). Names:
`activity`, `activity#IApplicationThread@pid1234` (the descriptor is learned from the first request; `@pid` is the
caller's pid for request-borne objects, and for reply-borne objects only with `TapOptions::query_pid` (one extra
`_PID` call to the real object, off by default because the real conversation does not have it)).
`rbtap-sm [--device D] [-o FILE|-] [--spoof-uid] [--query-pid]` is a standalone version over a minimal registry
(`rbtap::minism::MiniSm`, codes after IServiceManager.aidl) for recording against stock binaries.

`TapOptions::spoof_uid` (implemented, off by default; the original brief said "not implemented" because it assumed
the uid could not be changed): each forward runs with the tap thread's real+effective uid set to the caller's
(raw `setresuid`, thread-local, restored after). The log always records the caller's original uid. Needs root.

### Replaying

```rust
let rec = Recording::load("golden/activity.jsonl")?;
let calls: Vec<Call> = rec.calls(Side::Server).into_iter().filter(|c| c.iface().as_deref() == Some("android.app.IActivityManager")).collect();
let report = Replayer::new(Arc::new(my_service))
    .normalize(|_call, bytes| { /* zero timestamps, pids, tokens in both replies */ })
    .fake_handler(|fake_idx, code, data, reply, flags| { /* what a callback answers */ OK })
    .replay_all(&calls);
assert!(report.mismatches().is_empty(), "{}", report.summary());
```

Each request is rebuilt with `Parcel::from_recording` (binder objects -> fake local binders, fds -> `/dev/null`),
`on_transact` is called directly, the reply is compared with the recorded one after masking the 16 value bytes of
every listed object (handles/pointers differ per process) and the optional normalizer. Verdicts: `Match`,
`Mismatch{first_diff,..}`, `ObjectCount`, `StatusMismatch`, `ShapeMismatch`, `NoReply` (one-way: ran, nothing to
compare), `Skipped` (built-in `_PNG`-style transactions, failed calls). `Outcome::fake_calls` lists the callbacks
the service made on its fakes (to be compared with the recorded outgoing calls). **Caller identity**:
`Binder.getCallingUid()`-style reads come from rbbinder's thread local, which only the driver loop sets and which
has no public setter; `Replayer::caller_scope(|pid, uid, body| ...)` is the hook, and rbbinder needs a public
`with_calling_identity(pid, uid, f)` for it to do anything (requested from the lead).

## 4. Honest limits

Tracer
* **Overhead**: two stops per binder ioctl (seccomp mode) is cheap; `-p` mode stops on every syscall.
* **Order**: events are emitted in the order the tracer observes them. `BC_*` at ioctl entry, `BR_*` at exit, so
  a request is always recorded before the callee's `tx_in`; but two unrelated threads' events interleave by
  tracer scheduling, not by the kernel's wall-clock order.
* Only `BINDER_WRITE_READ` is traced: `BINDER_SET_CONTEXT_MGR`, `BC_INCREFS/ACQUIRE/...` (refcounts) are not
  recorded; death-notification commands are. Scatter-gather (`BC_TRANSACTION_SG`, hwbinder `PTR`/`FDA` objects)
  is recorded as bytes + offsets but the buffers behind `PTR` objects are not followed (AIDL/NDK binder does not
  use them; HIDL would).
* The tracee's `/proc/PID/mem` must be readable (root tracer); freed buffers are not an issue (read at exit,
  before `BC_FREE_BUFFER`).
* 32-bit tracees on a 64-bit kernel: the native and compat ABIs are both filtered/decoded (the binder UAPI struct
  layouts are identical); **untested** (no 32-bit process in the VM yet). aarch64: the code has the arch
  constants and the filter, **untested** (x86_64 only so far).
* `fds` descriptions are read when the event is emitted; a descriptor closed before that reads as `fd N`.
* Not a security tool: a tracee can detect ptrace (`TracerPid`), and Android's `debuggerd`/`tombstoned` style
  ptrace users would conflict (only one tracer per thread): not part of the stripped-down userland.
* Recorded `t` is `CLOCK_MONOTONIC` per boot, not wall clock.

Tap
* **The caller's pid cannot be preserved** (section 1). Anything in the real service that keys on
  `Binder.getCallingPid()` (AMS `attachApplication`, permission checks with pid, `Process` lookups) misbehaves
  behind a tap. The tap is right for: services that only check the uid (`spoof_uid`), callbacks and objects
  observed in a controlled test app, and our own services during development. It is **not** a way to record
  `system_server` with real apps: use `rbtrace`.
* A tap node is a local object of the tap process, so a client holding it gets death notifications about the
  *tap process*, not the real service; a real service's death shows up as `DEAD_OBJECT` on the next call only.
* `PING`, `INTERFACE_TRANSACTION` and `_PID` are answered by rbbinder itself (`dispatch_local`) and are not
  forwarded or logged; `descriptor()` asks the real object once, lazily.
* Binder identity inside the *real* service: if the service gives the app's own callback back to the app, the
  app receives the tap's node, not its own object (the tap unwraps taps that pass through it, but a service
  that keeps the object and hands it to a third party sees the tap).
* The tap needs enough looper threads for nested calls (a thread blocked forwarding a call to the real
  service while that service calls back into the tap needs the same thread for the nested call: rbbinder
  reuses the waiting thread, as libbinder does).
* A request with a `PTR`/`FDA` object is forwarded as bytes; those objects are not wrapped.

## 5. Tests (all in the VM rig: `cargo test -p rbbinder -p rbtap`)

* `rbbinder::parcel_edit` (5 unit tests + 1 driver test): map identity keeps bytes/offsets/fds (dup'd, own
  numbers), replace/delist, stability word follows the replacement, null stays null, handle without driver ->
  `NO_INIT`, `from_recording` substitution and its error cases; over the real driver: the receiver maps binders
  and fds of a request, returns the mapped parcel, the client calls the wrapper and the real callback answers.
* `rbtap` lib (19): JSON, event round trip, call pairing (server/client/merged), BC/BR stream parsing (truncated
  buffers, sizes from the ioctl word), the observer on synthetic traffic (nested calls and which `tx_in` a reply
  answers, links across processes, one-way, status replies, failed/dropped transactions, fds), the seccomp
  program, the AIDL scanner (annotations, comments, explicit ids, nested parcelables), the pretty printer
  (service names from `getService` replies), the replayer (match, mismatch, normalizer, fakes, objects, statuses,
  one-way, built-ins, fds, caller scope).
* `tests/trace.rs` (harness = false; the binary re-executes itself as server and client): a context manager
  `test.IEcho` and a client doing echo, int, a 300 KB payload, a nested call (server calls back into the client
  while the client waits), 3 one-ways, an fd, a returned binder that the client then calls, an unknown code.
  Run **twice**: forked under the seccomp filter, and attached to a running process (`PTRACE_SYSCALL`). Both
  programs log every parcel they hand to / get from libbinder; the test requires each of the 41 per run to be in
  the recording byte for byte (data and offsets) at the right pid and direction, then checks pairing, links
  (`Merged` has no unlinked client call), nesting order, one-way order, fd link targets, the large payload, the
  status reply, process events, and the pretty printer.
* `tests/tap.rs` (3): through a tap service manager: bytes in the log equal the bytes sent/received, callbacks
  become taps (`svc#ICb@pid...`) and are called, one-way stays one-way, returned objects are taps (`svc#IThing`),
  a status error survives, fds are dup'd through, identity of taps is stable, `spoof_uid` on/off (service sees
  1234 / 0, the log says 1234).

## 6. Changes outside `crates/rbtap` (for the lead)

* `rbbinder/src/parcel_edit.rs` (new) and `pub mod parcel_edit;` in `lib.rs`.
* `rbbinder/src/parcel.rs`: a delimited block at the end of `impl Parcel` (`edit_fds`, `edit_from_parts`),
  `pub(crate)`.
* Wanted: `rbbinder::proc::with_calling_identity(pid, uid, f)` (public scoped setter of the thread-local calling
  identity) for `Replayer::caller_scope`.
