# rbaudio: the Android 16 audio HAL in Rust, over PipeWire's PulseAudio protocol

Android's `audioserver` (AudioFlinger + AudioPolicyService, native, kept) talks to an audio HAL. `rbaudio` is that HAL for
Rubisco: it speaks the AIDL HAL interfaces `android.hardware.audio.core` (V4), `android.hardware.audio.effect` (V3) and the
sound dose HAL (V3) to audioserver, and plays/records through the host's `pipewire-pulse` with a PulseAudio native protocol
client written from scratch. The real audioserver of the Android 16 QPR2 image initializes against it in the VM rig
(section 9). Reference: `hardware/interfaces/audio/aidl/default` (the stub/primary reference HAL), `system/libfmq`,
`frameworks/av/media/libaudiohal`, all `android16-qpr2-release`.

```
 app -> AudioTrack -> AudioFlinger (mixer) --- libaudiohal@aidl ---binder--->  rbaudio-hal   (this crate)
                                                  |  +-- IModule/default      ports, configs, patches, streams
                                                  |  +-- IConfig/default      engine (volume curves) + surround config
                                                  |  +-- effect IFactory      zero effects
                                                  |  +-- ISoundDoseFactory    stub
                                                  +--- FMQ (memfd + futex) ---> one worker thread per stream
                                                                                  |  state machine (stream.rs)
                                                                                  |  driver (driver.rs: pacing, positions)
                                                                                  +-> backend: Pulse | WAV | Null
                                                                                         |
                                                       unix socket $XDG_RUNTIME_DIR/pulse/native -> pipewire-pulse
```

## 1. Layout of the crate (`crates/rbaudio`)

| module | what | tests |
|---|---|---:|
| `fmq` | FMQ compatible with libfmq: memfd ring, grantors, event flag futex, sync + unsync flavors, `MQDescriptor` parcel | 13 |
| `wire`, `types` | the AIDL parcelables (hand-written, conventions in `wire.rs`), `Command`/`Reply` FMQ payload layouts | 6 |
| `descriptor` | `StreamDescriptor` parcelable | 1 |
| `module` | **functional core** of `IModule` (ports, port configs, routes, patches, stream registry, mute/volume): no binder, no threads, no clock | 11 |
| `stream` | **functional core** of the stream state machine; `Driver` and `DataPort` traits, callbacks as returned events | 14 |
| `driver` | `SinkDriver`/`SourceDriver` over a `PcmSink`/`PcmSource`: real-time pacing (`Clock` trait, `FakeClock` in tests), positions, mute | 4 |
| `worker` | the stream thread on the three FMQs, `EXIT_BIT` stop | 8 |
| `backend::{null,wav}` | discard/silence; capture to / play from `.wav` | 4 |
| `backend::pulse::{proto,conn,stream,fake}` | the PulseAudio native protocol client, the fake server, `PulseSink`/`PulseSource` | 28 |
| `engine`, `xml` | `IConfig` engine config from the policy volume XMLs; a small XML reader | 7 |
| `service` | the binder adapters (`Remotable`s), `Services` (assembly + registration), tracing | 2 |
| `client` | a Rust client of the HAL (what `DeviceHalAidl`/`StreamHalAidl` do), used by the tests | 8 |
| `tests/binder_e2e.rs` | HAL + `rbsm` + clients over the **real binder driver** (VM rig), incl. a client in another OS process | 6 |
| `tests/audioserver.rs` | the real `audioserver` against the HAL (`#[ignore]`, host only, see section 9) | 1 (ignored) |
| `src/bin/rbaudio-hal.rs` | the service binary | |
| `examples/` | `audioserver_harness` (section 9), `fake_pulse` (cross-check with real libpulse clients), `pulse_probe` | |

`cargo test -p rbaudio`: **106 unit tests + 6 binder end-to-end tests pass** (about 1.2 s with the VM boots); 1 ignored.

## 2. The service names, versions, and what audioserver needs from the service manager

`Services::register(&cm)` calls `IServiceManager::addService` for:

| name | descriptor | interface version (`getInterfaceVersion`) |
|---|---|---:|
| `android.hardware.audio.core.IModule/default` | `android.hardware.audio.core.IModule` | 4 |
| `android.hardware.audio.core.IConfig/default` | `...IConfig` | 4 |
| `android.hardware.audio.effect.IFactory/default` | `android.hardware.audio.effect.IFactory` | 3 |
| `android.hardware.audio.sounddose.ISoundDoseFactory/default` | `...ISoundDoseFactory` | 3 |

Verified from audioserver's client code (`libaudiohal/FactoryHal.cpp`, `DevicesFactoryHalAidl.cpp`: `getServiceInstance<IModule>("default")`,
`getServiceInstance<IConfig>("default")`), and observed in the VM run. The module name seen by the policy is `primary`
(`default` -> `primary`), so the policy XML module is `<module name="primary">`.

**`isDeclared`**: audioserver picks the AIDL HAL only if the service manager answers `isDeclared("android.hardware.audio.core.IModule/default")`
and the same for the effects factory (`AServiceManager_isDeclared`), and lists modules with `getDeclaredInstances`. `rbsm` must
know them: `config/vintf_manifest_rbaudio.xml` is the VINTF fragment (the emulator image's manifest declares the HIDL audio 7.1 HAL
instead; replace it). The VM harness gives `rbsm` a `Declared` implementation with the four names.

Interface version/hash: the NDK/C++ stubs implement `getInterfaceVersion` as transaction `0x00ffffff` (`FIRST_CALL_TRANSACTION + 16777214`)
and `getInterfaceHash` as `0x00fffffe`. (libbinder_ndk's `kGetInterfaceVersionId = 0x00fffffe` constant names the trace section only and
is off by one: found by running the real audioserver, which got `UNKNOWN_TRANSACTION` when the stub used it.) The hash is `"notfrozen"`.

## 3. Method table (status = what the HAL does)

`done` = implemented per the reference semantics and tested; `stub` = answers like the reference does without the feature;
`unsupported` = `EX_UNSUPPORTED_OPERATION`, like the reference's default for a module without the feature.

### `IModule` (code = index; 41 methods, all answered)

| # | method | status |
|---:|---|---|
| 1 | setModuleDebug | done (simulateDeviceConnections, streamTransientStateDelayMs, validation) |
| 2 | getTelephony | null by default; `ITelephony` stub if `HalOptions::telephony` |
| 3-5 | getBluetooth / getBluetoothA2dp / getBluetoothLe | null (the module has no BT ports) |
| 6 | connectExternalDevice | done (profiles from `connectedProfiles`, routes duplicated, dynamic-profile rules, same-device check) |
| 7 | disconnectExternalDevice | done (config in use check, routes removed, mix port profiles cleared) |
| 8-13 | getAudioPatches / getAudioPort / getAudioPortConfigs / getAudioPorts / getAudioRoutes / getAudioRoutesForAudioPort | done |
| 14, 15 | openInputStream / openOutputStream | done: all validations of `createStreamContext`/`findPortIdForNewStream`, metadata tag rule `VX_[A-Z0-9]{3,}_[_A-Z0-9]+`, FMQs + worker, descriptor, `connected` from the patch; MMap and offload refused |
| 16 | getSupportedPlaybackRateFactors | unsupported |
| 17 | setAudioPatch | done (route check, exclusive routes, update of an existing patch, latency/min buffer, stream connection notifications) |
| 18 | setAudioPortConfig (out suggested) | done (see "deliberately different": gain) |
| 19, 20 | resetAudioPatch / resetAudioPortConfig | done (patch/stream pins, initial config reset) |
| 21-24 | get/setMasterMute, get/setMasterVolume | done and **applied**: reaches the PulseAudio sink input volume/mute of every output stream |
| 25, 26 | get/setMicMute | done and applied (capture is zero filled while muted) |
| 27 | getMicrophones | done (the built-in mic, `Built-In Mic`, group 0) |
| 28-30 | updateAudioMode / updateScreenRotation / updateScreenState | done (mode validated, rotation/state informative) |
| 31 | getSoundDose | done (`ISoundDose`: RS2 bound 80..100, one callback; no MEL values are produced) |
| 32 | generateHwAvSyncId | unsupported |
| 33, 34 | get/setVendorParameters | done for `aosp.clipTransitionSupport` (true), `aosp.forceTransientBurst`, `aosp.forceSynchronousDrain` (ParcelableHolder with `Boolean`); unknown id -> `EX_ILLEGAL_ARGUMENT` |
| 35, 36 | add/removeDeviceEffect | unsupported (no effects exist) |
| 37 | getMmapPolicyInfos | done (no MMap ports -> one `NEVER` entry) |
| 38 | supportsVariableLatency | false |
| 39, 40 | getAAudioMixerBurstCount / getAAudioHardwareBurstMinUsec | unsupported (no MMap) |
| 41 | prepareToDisconnectExternalDevice | done (validation) |

### Streams

| interface | methods | status |
|---|---|---|
| `IStreamCommon` (8) | close, prepareToClose | done (close twice -> `EX_ILLEGAL_STATE`; last binder reference gone closes the stream) |
| | updateHwAvSyncId, get/setVendorParameters, add/removeEffect, createMmapBuffer | unsupported |
| `IStreamOut` (14) | getStreamCommon, updateMetadata | done |
| | updateOffloadMetadata (not offload), get/setHwVolume, audio description mix level, dual mono, latency modes, playback rate, selectPresentation | unsupported |
| `IStreamIn` (9) | getStreamCommon, getActiveMicrophones, updateMetadata | done |
| | microphone direction/zoom, get/setHwGain | unsupported |
| `IStreamCallback` (oneway) | onTransferReady/onError/onDrainReady | sent when the stream has a NON_BLOCKING callback (no such mix port in the default config; tested at the state-machine level) |
| `IConfig` | getSurroundSoundConfig, getEngineConfig | done (built-in AOSP default surround list; volume groups from the policy volume XMLs) |
| effects `IFactory` | queryEffects, queryProcessing -> empty; createEffect, destroyEffect -> `EX_ILLEGAL_ARGUMENT` | done |
| `ISoundDoseFactory` | getSoundDose("default"/"primary") -> the module's `ISoundDose`, others null | done |
| `ITelephony` / `IBluetooth` | getSupportedAudioModes, switchAudioMode, setTelecomConfig / setScoConfig, setHfpConfig | stubs that validate and echo (not handed out by default) |

`dump` (`_DMP`) is answered with OK and no text.

## 4. The module state machine (`module.rs`)

A port of `Module.cpp` in `android16-qpr2-release`, as plain state: ids from one counter (`nextPortId`, ports and port configs share it,
`nextPatchId`), the `mPatches` multimap, `mConnectedDevicePorts`, `mStreams`. Effects (a stream must be told which devices it is
connected to, master volume/mute changed, external device (dis)connected) are returned by `take_effects()` and carried out by the adapter.

Default configuration (`ModuleConfig::primary()`, the reference `getPrimaryConfiguration()` reduced to what a desktop host has):

```
device ports : 1 "Speaker" OUT_SPEAKER (default device)         2 "Built-In Mic" IN_MICROPHONE (default, address "bottom")
               3 "Wired Headset" OUT_HEADSET analog (template)  4 "Wired Headset Mic" IN_HEADSET analog (template)
mix ports    : 5 "primary output" PRIMARY  PCM16 + float, mono/stereo, 8000..48000      6 "primary input" PCM16 mono/stereo, 8000..48000
routes       : primary output -> Speaker, Wired Headset;   Built-In Mic, Wired Headset Mic -> primary input
initial port configs: ids 1 and 2 (the device ports, dynamic configuration)
```

Stream buffers: the nominal latency is 10 ms (`NOMINAL_LATENCY_MS`, the reference uses 5); the minimum buffer is
`calculateBufferSizeFramesForPcm(10 ms)` (480 frames at 48 kHz, rounded to 16, powers of two above 512 frames at >= 44.1 kHz).

## 5. The stream state machine and the worker

`StreamCore::handle(Command, now_ns, &mut dyn DataPort) -> Step { reply, events, exit }` ports `StreamInWorkerLogic::cycle` and
`StreamOutWorkerLogic::cycle` (and the state diagrams `stream-{in,out}[-async]-sm.gv`): states STANDBY, IDLE, ACTIVE, PAUSED,
DRAINING, DRAIN_PAUSED, TRANSFERRING, TRANSFER_PAUSED, ERROR; commands `getStatus start burst drain standby pause flush`; the replies carry
status (`BAD_VALUE -22`, `INVALID_OPERATION -38`, `NOT_ENOUGH_DATA -61`), `fmqByteCount`, the observable position (frames the HAL
consumed/provided, `UNKNOWN` while the stream is not connected to a device by a patch; the data is consumed and discarded then, like the
reference), the latency, the state. Output `burst` takes *everything* that is in the data queue (the consumer must), uses at most the
requested bytes; synchronous `DRAINING` ends at the next command once `transientStateDelayMs` has passed; asynchronous modes
(TRANSFERRING, early-notify drain, `onTransferReady`/`onDrainReady`) follow `onBufferStateChange`/`onClipStateChange` events of the driver.
`aosp.forceTransientBurst` and `aosp.forceSynchronousDrain` are honoured. The internal exit command `halReservedExit(cookie)` is accepted
with the stream's random cookie only (cookie 0 is replied with `BAD_VALUE`, like the VTS-visible reference behaviour).

The worker (`worker.rs`) is one thread per stream. It does what libfmq's `readBlocking(&command, 1)` does: read the command, wake
`FMQ_NOT_FULL`, otherwise `FUTEX_WAIT_BITSET` on `FMQ_NOT_EMPTY | EXIT_BIT`; after the reply it writes with `writeBlocking` semantics
(`FMQ_NOT_FULL` wait in 50 ms slices so `stop` is never blocked by a slow client). `EXIT_BIT` (0x80000000) is a bit of the command queue's
event flag word that no client uses; `stop` sets it. Real-time priority: `SCHED_FIFO` for FAST/SPATIALIZER streams if `--realtime` and allowed.

**Memory layout of the FMQ payloads.** They are C++ objects of the NDK-generated types, not parcels, derived from
`aidl_to_cpp_common.cpp` (`SizeOfDefinedType`, `UnionWriter::PrivateFields`) and confirmed by the real libfmq client in the VM run (a
mismatch of `sizeof` makes `AidlMessageQueue` refuse the descriptor):
`Command` (`@FixedSize union`): `uint8_t tag` at 0, value at 4 (`int`, or `DrainMode` byte), `sizeof == 8`, tags `halReservedExit 0, getStatus 1, start 2, burst 3, drain 4, standby 5, pause 6, flush 7`.
`Reply` (`@FixedSize parcelable`): `status@0 fmqByteCount@4 observable{frames@8,timeNs@16} hardware{@24,@32} latencyMs@40 xrunFrames@44 state@48`, `sizeof == 56`.
The data queue has quantum 1; command and reply queues hold one message and have an event flag word; the data queue has none.

## 6. FMQ (`fmq.rs`)

* **Shared memory**: one memfd per queue, size = page aligned (`alignWord(ring) + 16 + 4 if event flag`); contents: read pointer `u64` (offset 0),
  write pointer `u64` (8), ring (16), event flag `u32` (`alignWord(16 + ring)`); pointers are byte counters (wrap at 2^64, ring offset = ptr mod size).
  Unsynchronized flavor: grantor 0 holds the *write region end* pointer (`WRITEREGIONENDPTRPOS = READPTRPOS`), each reader keeps a private read pointer.
* **Grantors** `{fdIndex, offset, extent}`: `[0]=readptr/regionend`, `[1]=writeptr`, `[2]=ring`, `[3]=eventflag`; offsets 8-byte aligned; each grantor mapped on its own
  (page aligned `mmap` offset) like `mapGrantorDescr`; validation of fd index, alignment, minimum extents, quantum.
* **Operations**: `write/read` (all or nothing), `beginWrite/commitWrite/beginRead/commitRead` with two-region transactions, `availableToRead/Write`,
  the QPR2 overflow handling of the unsynchronized flavor (`processOverflow`: a reader that was overrun resets to `writePtr - quantumCount/2` messages, `commitWrite` region-end rules),
  `writeBlocking/readBlocking` with notification bits and absolute `CLOCK_MONOTONIC` timeouts.
* **EventFlag**: `FUTEX_WAKE_BITSET` / `FUTEX_WAIT_BITSET` (shared, not private, futexes), bits set even when nobody waits ("deferred wake") and consumed by the next wait.
* **Descriptor on the wire** (`android.hardware.common.fmq.MQDescriptor`): `size | grantors: len, {1, size, fdIndex, offset, extent(i64)}* | 1, NativeHandle{size | fds: len,
  {1, 0, flat fd}* | ints: len, int*} | quantum | flags(1 sync, 2 unsync)`. A golden test checks the bytes, the C++ libfmq of the real audioserver parsed the descriptors we produce.
* Tests: producer/consumer threads through two mappings with blocking ops, wrap-around, unsync overflow and many readers, event-flag semantics, bad descriptors, byte layout.

## 7. Backends

`PcmSink`/`PcmSource` traits (`backend/mod.rs`): `start write pause flush drain standby latency_us presented_frames set_volume paces_itself close` /
`start read pause flush standby latency_us paces_itself close`. `BackendFactory` makes them per stream.

* **Null** (`--backend null`): discards / silence (or a sine via `NullSource::with_tone`); `paces_itself() == false`, the driver paces with a real-time clock exactly like
  `DriverStubImpl::transfer` (a transfer returns when the wall clock has caught up with all but one buffer).
* **WAV** (`--backend wav:DIR`): every output stream captured into `DIR/rbaudio-N-out.wav` (header finalized at standby/close), inputs read a WAV in a loop (`input_wav`).
* **Pulse** (`--backend pulse`, default): section 8.

`SinkDriver` adds: pacing for non-self-pacing sinks, `refine_position` (frames presented = written - queued, from the backend's timing or the pacer), master volume/mute forwarding;
`SourceDriver`: pacing, mic mute (zero fill). Backend failures never fail the stream: a missing/stalled host server makes the sink *discard in real time* (so AudioFlinger keeps its clock)
and retry the connection every 2 s, the source delivers silence.

## 8. PulseAudio native protocol client (`backend/pulse`)

Written from `pulsecore/native-common.h`, `tagstruct.{c,h}`, `pstream.c`, `pulse/stream.c`, `pulse/context.c` (PulseAudio v17.0). Subset:

| direction | command | use |
|---|---|---|
| C->S | `AUTH` (version 35, no SHM/memfd flags, 256 byte cookie from `$PULSE_COOKIE`/`~/.config/pulse/cookie`; `SCM_CREDENTIALS` on the first packet) | handshake |
| C->S | `SET_CLIENT_NAME` (proplist: `application.name=Android`, ...) | name in the host mixer |
| C->S | `CREATE_PLAYBACK_STREAM`, `CREATE_RECORD_STREAM` | per HAL stream, at `start` |
| C->S | `DELETE_*_STREAM` | at `standby` (also drops the connection: the host may suspend the device) |
| C->S | `CORK_PLAYBACK_STREAM`, `CORK_RECORD_STREAM` | `pause` / resume |
| C->S | `FLUSH_PLAYBACK_STREAM`, `FLUSH_RECORD_STREAM` | `flush` |
| C->S | `DRAIN_PLAYBACK_STREAM` | `drain` (waits for the reply) |
| C->S | `GET_PLAYBACK_LATENCY` | latency + presentation position (cached 20 ms) |
| C->S | `SET_SINK_INPUT_VOLUME`, `SET_SINK_INPUT_MUTE` | master volume/mute (volume = `cbrt(gain) * 0x10000`, PulseAudio's cubic scale) |
| S->C | `REQUEST` | flow control: audio is written only up to the requested bytes, `write` blocks otherwise (the device pacing) |
| S->C | `UNDERFLOW`, `OVERFLOW`, `STARTED`, `*_STREAM_KILLED` (stream recreated), `*_STREAM_SUSPENDED`; record data memblocks | |

Framing: 20-byte big-endian descriptor (`length, channel, offset_hi, offset_lo, flags`), control channel `0xFFFFFFFF`; tagstruct reader/writer; channel maps from the Android layout.
The sink never touches the host's devices: no sink volume, no default-device or card commands exist in the subset.

How it was verified:
* golden bytes **captured from the real libpulse 17.0** (`paplay`, `parec` against `examples/fake_pulse`): our `CREATE_PLAYBACK_STREAM`/`CREATE_RECORD_STREAM` builders produce the same bytes
  for the same parameters (`proto::tests::create_*_matches_libpulse_golden`), and the real clients ran to completion against the fake server (which parses with our code);
* the AUTH packet, tagstruct and framing golden vectors from the sources;
* a fake server written from the server side (`fake.rs`) for the 16 integration tests: handshake, ordered complete audio, request-driven blocking, stall policy (drop after `stall_timeout`), cork/flush/drain/standby sequence, latency and positions, volume/mute commands,
  killed stream, no server (real-time discard), server comes back, record, server errors;
* **against the real `pipewire-pulse` 1.6.12 of this host** (`real_server_smoke_muted_tone`, skipped when there is no socket): the stream is created *muted* (`PA_STREAM_START_MUTED`, stream volume 1%) so it is silent, writes 0.1 s of 440 Hz, queries
  latency/position, drains, corks, flushes, goes to standby. Checked before/after with `pactl`/`pw-dump`: sinks, volumes, mute, default sink/source and WirePlumber's
  `stream-properties` state file are byte-identical (only the sink's *runtime* state SUSPENDED -> IDLE -> SUSPENDED moved); the stream appeared as `Android: rbaudio probe (muted)`, Mute yes, 22% (= -40 dB: the cubic mapping of 0.01 verified), with `state.restore-props=false`
  and `state.restore-target=false` in its node properties so WirePlumber never saves or restores anything for it. **Record was not run against the real host source** (it would open the user's microphone);
  the record request bytes are golden against libpulse and the whole record path is tested on the fake server.

Limits: no SHM/memfd transport (plain socket copies, fine for a few hundred KB/s), no passthrough/encoded formats, no sample rate updates, no per-stream device moves, no monitoring of the server's volume changes.

## 9. The real audioserver

`crates/rbaudio/tools/audioserver-smoke.sh` (and the `#[ignore]`d `tests/audioserver.rs`, which wraps it; run it on the host, not in the VM that `cargo test` uses) boots the VM rig with the extracted Android 16 rootfs disk
(`android/work/android-root.ext4` as a throw-away snapshot, `android/work/smoke` chroot helper, both built by `tools/android/smoke.sh`) and runs `examples/audioserver_harness`, which as root in the VM:
becomes the context manager (`rbsm`, with the four HAL names declared), runs the HAL in a second binder process state and registers it, registers stubs for system_server's services that audioserver looks up
(`activity`, `permission`, `appops`, ... answering `EX_UNSUPPORTED_OPERATION`), starts `/system/bin/audioserver` in the chroot with our `audio_policy_configuration.xml` / `audio_effects.xml` bind-mounted over `/vendor/etc`,
then runs `dumpsys media.audio_flinger` and `media.audio_policy`. Properties needed in the bionic property area: `hwservicemanager.ready=true`, `servicemanager.ready=true` (audioserver waits for them).

**How far it gets (17 checks, all pass)**: audioserver selects the AIDL HAL, instantiates the effects factory (0 effects), AudioFlinger loads the primary module (`getAudioPorts`, `getAudioRoutes`, `getAudioPortConfigs`, `getAudioPatches`, `getMasterVolume/Mute`, `setMasterVolume/Mute`, `updateAudioMode`, `getSoundDose`, ...),
the policy reads `IConfig.getEngineConfig`, opens the **primary output** (48 kHz float stereo: `setAudioPortConfig` x3, `setAudioPatch`, `openOutputStream`) and the **primary input**, creates the patches to the Speaker and the Built-In Mic, attaches libfmq's C++ `AidlMessageQueue` to our three queues
(a wrong `sizeof(Command/Reply)` or descriptor layout would fail here) and sends `getStatus` through them to our worker (its `standby` is a no-op for a stream that is already in STANDBY), reads the buffer sizes, closes the input stream through `IStreamCommon.close`, creates `AudioPolicyService`, registers `media.audio_flinger` and `media.audio_policy`, prints
"initialization done ... joining thread pool", and `dumpsys media.audio_flinger` shows the HAL output thread (`HAL format PCM_FLOAT`, `HAL buffer size 3840 bytes`, `Output devices AUDIO_DEVICE_OUT_SPEAKER`).

Findings from running the real one (all fixed or documented): (1) `getInterfaceVersion` is transaction `0x00ffffff`, not `0x00fffffe`; (2) AudioFlinger sends a default `AudioGainConfig` in port configs (it copies the initial device config back), the reference module rejects that for a port without gains: we accept and ignore it;
(3) `AudioPolicyService` blocks in its constructor until the `activity` service exists (system_server's job: `rbserver` provides it, the harness stubs it); (4) `AudioFlinger` wants ashmem/memfd for the pipe of the record thread: in the VM it logs
`ashmem: no ashmem-memfd compat support` and `not enough memory for pipe buffer` (the recording thread still starts): **an environment gap for rbinit** (kernel ashmem or the libcutils memfd path, `sys.use_memfd=true` is set but the compat check still fails in the VM);
(5) the engine's volume groups from the HAL have index range -1..-1 for public streams ("deferred to the audio service"): the policy logs `invalid volume index range` until `AudioService` (system_server) sets the ranges, as on a real device.

**Not exercised**: actual playback through AudioFlinger's mixer. No Android client binary that opens an `AudioTrack` exists in the rootfs (no `tinyplay`/`stagefright`), and driving `IAudioFlinger.createTrack` from Rust means the shared control block protocol. The data path (`burst` with audio, drain, pause, flush,
real-time pacing, the data queue) is tested with the Rust client, which does what `StreamHalAidl` does, over the real binder driver (and across two OS processes), and the real libfmq client was shown to speak to the same queues.

## 10. Configuration files (`crates/rbaudio/config/`) and how to install them

| file | install as | notes |
|---|---|---|
| `audio_policy_configuration.xml` | `/vendor/etc/audio_policy_configuration.xml` | one module `primary` (halVersion 3.0): Speaker, Wired Headset (OUT_WIRED_HEADSET), Built-In Mic, Wired Headset Mic; mix ports `primary output` (PRIMARY, PCM16 + float), `primary input`; the names are the HAL's (libaudiohal matches by name); includes the two volume files below |
| `audio_policy_volumes.xml`, `default_volume_tables.xml` | next to it (`/vendor/etc/`) | AOSP files; the HAL builds `IConfig.getEngineConfig` from them (`--volumes-dir`), with the same files compiled in as fallback |
| `audio_effects.xml` | `/vendor/etc/audio_effects.xml` and `/system/etc/audio_effects.xml` | no libraries, no effects |
| `vintf_manifest_rbaudio.xml` | `/vendor/etc/vintf/manifest/` (and make `rbsm` answer `isDeclared`/`getDeclaredInstances` from it) | declares IModule/IConfig 4, effect IFactory 3, ISoundDoseFactory 3; remove the emulator's HIDL audio entries |
| `rbaudio-hal.rc` | init fragment | `rbaudio-hal --device /dev/binder --backend pulse --pulse-socket /run/pulse/native --volumes-dir /vendor/etc` |

Binary: `rbaudio-hal [--device /dev/binder] [--backend pulse|null|wav:DIR] [--pulse-socket PATH] [--pulse-sink NAME] [--pulse-source NAME] [--latency-ms N] [--volumes-dir DIR] [--telephony] [--realtime] [--start-muted] [--threads N]`;
`RBAUDIO_TRACE=1` logs every HAL transaction and every stream command on stderr. The PulseAudio socket must be bind-mounted into the sandbox (`$XDG_RUNTIME_DIR/pulse/native`, plus the cookie file if the server requires one; `pipewire-pulse` on a local socket does not).

## 11. Deliberately different from the reference HAL

* Only the `primary` module exists (no r_submix/usb/bluetooth/stub); the headset ports are connectable templates but nothing connects them yet (a host that reports a headset can call `connectExternalDevice` through the policy later).
* No MMap, no compressed offload (ports without those flags, `COMPRESS_OFFLOAD` streams refused with `EX_ILLEGAL_ARGUMENT`/`UNSUPPORTED`), no effects, no hardware volume/gain on streams, no BT SCO/A2DP.
* `setAudioPortConfig` accepts and ignores a gain config for a port with no gains (the reference fails: the real audioserver sends it, see section 9).
* Nominal latency 10 ms (reference 5); the worker has no timed wait except while an async stream waits for driver events (5 ms poll).
* **Master volume and mute are applied** (to the PulseAudio sink inputs of our streams); the reference only stores them (and AudioFlinger then expects the HAL to apply them).
* The stream's `ModuleEffect::StreamConnectedDevices` cannot fail (the reference rolls back a patch update if a stream refuses its new devices); `StreamGain` effects are produced and dropped (no port has gains).
* Transient `DRAINING` -> `IDLE` happens when the next command arrives (as the reference), not on a timer.
* A missing or stalled host audio server never fails a stream (discard in real time / silence), where the reference's stubs have no such failure mode.
* The HAL's error status of a flat `Parcel` argument read is a transport error (`BAD_VALUE`...), not a `EX_BAD_PARCELABLE` exception.

## 12. UNVERIFIED

* Actual audio *from AudioFlinger's mixer* through to PipeWire (needs a client; see section 9). Everything on both sides of it was verified separately.
* `ModuleDebug.simulateDeviceConnections` and `connectExternalDevice` with a real policy-driven headset (unit and binder tested, not seen with audioserver).
* The Pulse backend against a genuine PulseAudio daemon (only `pipewire-pulse` and libpulse clients were available). `module-stream-restore` of a real PulseAudio daemon may remember the volume/mute of the role (`module-stream-restore.id` is set to a key of our own, but PipeWire ignores it, so this was not observable).
* `SCHED_FIFO` workers (needs the capability; failure is ignored).
* The VINTF fragment is not read by anything yet (the harness hardcodes the declared names).
* `getInterfaceHash`: `notfrozen`.
* Behaviour under `Declared` instance enumeration (`AServiceManager_forEachDeclaredInstance`) beyond what the harness answered for `IModule` (the real audioserver called it and found `default`).

## 13. What the integrator needs

* `rbsm`: `isDeclared` / `getDeclaredInstances` for the four instance names (from the VINTF fragment), and `addService` from uid `audioserver`.
* The service binary in the image at `/vendor/bin/hw/rbaudio-hal` (glibc ELF today; for the phone: build for aarch64, static or against bionic).
* ashmem or the memfd compat path for audioserver (finding 4 above), `hwservicemanager.ready` / `servicemanager.ready` properties, the `activity` service (rbserver) and, for working `AudioService` volume indices, system_server's AudioService.
* The PipeWire socket in the sandbox: `/run/user/UID/pulse/native` bind-mounted, `--pulse-socket` pointing at it.
