# rbwayland: rbsf's `Host` on the Wayland client protocol

`crates/rbwayland` replaces Waydroid's hwcomposer. rbsf (`docs/core/rbsf.md`) turns libgui's transactions into per-commit layer snapshots and
`ImportBuffer`s; this crate is the `rbsf::host::Host` that puts them on the Rubisco compositor (`rbcomposite`, wlroots) as **one `xdg_toplevel` per
Android task**, every layer a `wl_subsurface` with a linux-dmabuf `wl_buffer`, and feeds the compositor's frame callbacks, present times and buffer
releases back into rbsf. Deps: `libc` + `rbsf`; the Wayland client (wire format, object table, fd passing) is hand written.

Nothing here was run against the real Rubisco compositor (see UNVERIFIED). Everything was tested against a **fake compositor** (`tests/support/mod.rs`)
that speaks the same wire protocol, validates requests like a real one and raises real protocol errors.

## 1. Layout

| file | what |
|---|---|
| `gen/gen_proto.py` | reads the protocol XMLs (`/usr/share/wayland`, `/usr/share/wayland-protocols`) and writes `src/proto.rs`; deterministic; `--check` (used by a test) |
| `src/proto.rs` | **generated**: per interface `req::*`/`ev::*` opcodes, enum values, `REQUESTS`/`EVENTS` signature tables (arg kinds, destructor, `since`) |
| `src/wire.rs` | wire format: header, int/uint/fixed/string/array/object/new_id (+ the untyped `bind` form), fds in `SCM_RIGHTS` (28 per message, fds ride the `sendmsg` of their message's first byte), `encode`/`decode` by signature, `Transport` (nonblocking, partial writes) |
| `src/conn.rs` | `Connection`: object table with versions, id allocation and reuse (`delete_id`), **zombies** (late events for destroyed objects are decoded to eat their fds, then dropped), request validation (alive, interface of object args, `since`, signature) so our bugs are `Err(Usage)` and not fatal protocol errors, registry/bind, `roundtrip`, `wl_display.error` |
| `src/geom.rs` | pure geometry: snapshot -> `Placement` (dst rect, `wp_viewport` source, buffer transform), logical/pixel scaling, `Stack` (minimal `place_above` sequence) |
| `src/api.rs` | the seams: `WindowDirectory`/`WindowRegistry`, `WindowSizeSink`, `WindowCloseSink`, `OutputSink`, `SfSink` (impl for `SurfaceFlinger`), `Config`, `Deps`, `Stats`, `Status` |
| `src/presenter.rs` | the state machine (model + wire, buffers, windows, vsync, presentation); runs on the dispatch thread |
| `src/runner.rs` | `channel()` -> `(WaylandHost, Link)`, `Link::spawn` -> `Handle`, the `poll` loop |
| `src/bin/rbwayland-probe.rs` | connects, prints globals / formats / modifiers / what degrades; opens no window |

## 2. Thread model

```
 libgui client -> binder thread -> rbsf (one mutex) --Host::apply--> mpsc::Sender + eventfd      (never blocks, never calls back)
                                         ^                                         |
                                         |                                         v
   SfSink::{vsync, frame_presented,      +----------  rbwayland thread:  poll(wayland fd, eventfd, acquire fence fds, deadline)
            buffer_released,                          owns Connection + Presenter; calls WindowSizeSink / WindowCloseSink / OutputSink
            buffer_import_failed}                     Handle (any thread): window_changed, window_removed, set_idle_inhibit, status, stats
```

* **One connection, one thread.** Nothing of ours is shared with other threads except the channel, the eventfd and a status/stats cell.
* **rbsf's lock is never held while we wait.** `apply` only pushes on an unbounded channel. The calls into rbsf are *collected* by the presenter and
  executed by the loop between polls with no presenter state borrowed (`flush_calls`); the effects they provoke (a `vsync` makes `Commit`s) come back
  through the channel and are processed in the same `settle` loop (bounded to 256 rounds).
* Sinks run on this thread and may take the window manager's lock (order: WM lock -> executor -> `SfSurfaces` -> rbsf lock; we hold none of them when
  calling a sink, and rbsf's `apply` never waits for us, so there is no cycle). Sinks must not block for long.
* `Handle::drop` / `shutdown` stops the thread (tested to return in well under a second).

Startup order (rbsf needs the Host before it exists, we need rbsf after): `let (host, link) = rbwayland::channel()?; let sf = SurfaceFlinger::new(cfg, Box::new(host));
let handle = link.spawn(config, Deps { sf: Arc::new(sf.clone()), windows, sizes, closes, outputs })?;`. Effects sent before the thread connects (or while the
compositor is away) are processed into the model, nothing is lost (`effects_sent_before_the_compositor_exists...`).

## 3. From rbsf effects to Wayland

### 3.1 Windows

`LayerSnapshot.task_id` (`METADATA_TASK_ID`, set by `SfSurfaces` on the `Task=N` container and the window layers) names the task; a layer without one inherits it from the
nearest ancestor that has one (BBQ children). The `WindowDirectory` (filled from rbwm's effects) decides whether the task has a window: until it returns a `WindowInfo` the layers wait in
the model (`window_changed(task)` re-evaluates). Layers with no task at all are **ignored** (counted in `Stats::ignored_layers`; their commits are still reported as presented).

Per window, in order: `wl_compositor.create_surface`, `xdg_wm_base.get_xdg_surface`, `get_toplevel`, `set_title`, `set_app_id` (`android.<package>`, or `WindowInfo.app_id`),
`wp_viewporter.get_viewport`, `wp_fractional_scale.get_fractional_scale`, an **empty initial commit**. The compositor answers with `xdg_toplevel.configure` + `xdg_surface.configure`;
we `ack_configure`, then attach the shared **1x1 transparent `wl_shm` backdrop**, `wp_viewport.set_destination(w, h)` (logical units), `xdg_surface.set_window_geometry(0, 0, w, h)`
(so anything a layer draws outside the window, a freeform window's 25 px shadow margin, is cut) and commit. Every later configure is acked and committed (also when nothing changed).
The toplevel is destroyed (subsurfaces, viewports, toplevel, xdg_surface, surface, in protocol order) when the directory no longer knows the task (`window_removed` / `window_changed`).

* **Size.** `configure(w, h)` is in logical units; the Android display pixels are `logical * scale120 / 120` (`scale120` = `wp_fractional_scale.preferred_scale`, or `Config::scale_override`, else 120).
  Every change of size, state (maximized, fullscreen, resizing, activated) or scale goes to `WindowSizeSink::window_size(task, WindowSize)`: the composition worker turns it into
  `rbwm.set_task_bounds` (and the display size for a full screen task). 0x0 means "client decides": the last size, else `Config::default_window_size`.
* **Close.** `xdg_toplevel.close` -> `WindowCloseSink::window_close(task)`; the toplevel stays until the task really goes.
* **Title / app id** changes: `WindowRegistry::set_title` then `Handle::window_changed(task)`.
* **Keep screen on:** `Handle::set_idle_inhibit(task, bool)` = `zwp_idle_inhibitor_v1` on the toplevel (a warning once if the compositor has no `zwp_idle_inhibit_manager_v1`).
* **Window origin** (what is `(0, 0)` of the window): `WindowInfo.origin`, else the world position of the task's root layer (the `Task=N` container).
* **Rotation and mirroring** (Waydroid's lesson, PLAN.md): the shell rotates the picture, **Android's display is never rotated**. rbsf's display orientation is ignored; layer transforms
  stay in the unrotated display space. Per-layer buffer transforms (flip/90) are real and become `wl_surface.set_buffer_transform` (`geom::wl_buffer_transform`, derived with a
  symmetry-group search and pinned by a table test: Android `ROT_90` clockwise = `wl_output.transform` 90). `LayerKind::Mirror` layers are not drawn (rbsf does not render them either).

### 3.2 Layers

Layers of a task, in rbsf's `z_order` (bottom to top; the commit's list, kept between commits), become **flat `wl_subsurface`s of the toplevel** (always synchronized: the children are
committed first, then the parent, so a frame is atomic; the window's z order is the stacking list, `Stack::reorder` emits the minimal `place_above` sequence, property tested over all
permutations of 5). For each visible layer `geom::place` computes (all from the snapshot: world `transform`, `clip`, `bounds`, `buffer_crop`, `buffer_transform`, `alpha`):

* `dst` = world bounds of the content ∩ clip ∩ the window rectangle -> `wl_subsurface.set_position` (window local, logical) + `wp_viewport.set_destination`;
* `src` = the visible part mapped back through the inverse transform (and through `buffer_crop` when set and the buffer is not rotated), in transformed-buffer pixels ->
  `wp_viewport.set_source` (1/256 precision, kept inside the buffer: the compositor raises `out_of_buffer` otherwise, the fake compositor checks it);
* opaque formats (XRGB/XBGR/RGB565/...) or `eLayerOpaque` -> `set_opaque_region` of the whole layer;
* alpha -> `wp_alpha_modifier_surface_v1.set_multiplier` **if offered**, else alpha < 1 is shown opaque (warned once; effect layers fold alpha into their color anyway);
* an **effect layer with a color** (task background, dim layers) is a cached 1x1 premultiplied ARGB `wl_shm` buffer stretched with the viewport;
* hidden / clipped away / no content: `attach(NULL)` + commit (the subsurface object is kept for the next time).

Only what changed is sent (`Applied` record per subsurface); a commit that changes nothing on the wire sends nothing and is reported presented at once. Containers, mirrors, shadows,
blur, corner radii, borders are not drawn (the compositor would have to; see section 8).

### 3.3 Buffers

`ImportBuffer.buffer` carries `rubisco_gralloc_handle_v1` (docs/core/rbsf.md section 6; `Config::layouts` is the list tried in order, default Rubisco's). Import is lazy (first attach) and cached per
`(layer, buffer_id)`: BBQ reuses its buffers, the same `wl_buffer` is attached again (`BufferEvicted` destroys it).

* **dmabuf**: `zwp_linux_dmabuf_v1` (bound at **v3** to receive the `modifier` events; a v4 client would only get feedback) `create_params`, one `add` per plane (a `dup` of the gralloc's fd, offset, stride,
  modifier hi/lo), `create_immed`, `destroy`. The (fourcc, modifier) pair must have been advertised: asking for an unadvertised one is a **fatal** protocol error in `create_immed`, so we check first.
* **software** (VM, no GPU): when the fd is a **memfd** (`readlink /proc/self/fd/N` = `/memfd:...`), the dmabuf global is missing, or the format is not advertised: `wl_shm.create_pool(fd, size from fstat)`
  + `create_buffer` + `pool.destroy` (single plane only; format must be in `wl_shm.format`). `Config::import = Auto | DmabufOnly | ShmOnly`.
* **import failure** (no handle, wrong magic, unknown format, fd too small): logged, `SfSink::buffer_import_failed(layer, buffer)` (rbsf treats it as released), the layer stays empty. Never a crash.
* **acquire fences**: a `Commit` whose latched buffers have an unsignaled acquire fence waits (with everything queued behind it, order is kept) for `poll(POLLIN)` on the sync file, at most
  `Config::fence_timeout` (1 s: a hung GPU must not freeze the screen), then is shown anyway. rbsf already latches only signaled fences, so this is the safety net; **explicit sync
  (`wp_linux_drm_syncobj_v1`) is not used** (section 8).
* **release** (the rbsf contract: every buffer given must come back once nothing reads it). A buffer is *displaced* when a commit makes another buffer of the layer current. A displaced buffer that
  we never attached is released at once; one the compositor holds is released on `wl_buffer.release`; the *current* buffer is never released (rbsf would not expect it). A removed layer's buffers
  and a destroyed window's are released after a `wl_display.sync` roundtrip proves the compositor saw the destroy. On connection loss everything the dead compositor held is released.
  Release fences are always `NO_FENCE`: `wl_buffer.release` means the reads are done.

### 3.4 Vsync, frame callbacks, presentation

rbsf asks for vsync with `SetVsyncEnabled(true)` and wants `vsync(now, ts, period)` on every refresh while true.

* **Pacing**: while wanted, one `wl_surface.frame` callback is outstanding on a mapped window (an otherwise empty commit if nothing else commits). `wl_callback.done` -> `SfSink::vsync(now, now, period)`;
  `now` is `CLOCK_MONOTONIC` at the callback. The period is `wp_presentation` `refresh` if given, else measured (EMA of callback spacing, 4..50 ms), else the `wl_output` refresh, else 60 Hz.
* **Fallback timer** (`Config::fallback_vsync`, 50 ms): if no callback arrives (window hidden or covered: a compositor withholds them, no window yet, display mid-reconnect) Android still gets a slow
  tick, so transactions, window removal and callbacks never hang because a window is not visible. Outstanding pacing callbacks are capped at 32.
* **Presentation** (`frame_presented`): every wayland commit made for an rbsf `Commit` carries a `wp_presentation.feedback` (its `presented` timestamp converted from the presentation clock to
  `CLOCK_MONOTONIC`) or, without `wp_presentation` (the Rubisco compositor today), a frame callback. A commit touching several windows is reported when all of them answered; `discarded` counts as
  presented (now); a commit that put nothing on the wire is reported at once; reports are made in commit order; a destroyed window or a lost connection completes what it owed.
* **Display off** (`PowerMode` 0): no frames are requested and no ticks are made (rbsf flushes its pending presents itself); any other mode resumes.

## 4. Protocol coverage

| interface | v. bound | use | when missing |
|---|---|---|---|
| `wl_compositor` | 6 | surfaces, regions | **required** |
| `wl_subcompositor` / `wl_subsurface` | 1 | one subsurface per layer, position, `place_above`, sync mode | **required** |
| `wl_shm` (+pool, buffer) | 1 | backdrop, solid layers, software buffers | **required** |
| `xdg_wm_base` / `xdg_surface` / `xdg_toplevel` | 6 (compositor offers 7) | title, app id, window geometry, configure/ack, close, ping/pong | **required** |
| `wp_viewporter` / `wp_viewport` | 1 | backdrop stretch, layer crop and scale | **required** |
| `wl_callback` (frame, sync) | | pacing, presentation stand-in, destroy barrier | |
| `zwp_linux_dmabuf_v1` / params / `wl_buffer` | 3 | `create_immed`, `release` | everything through `wl_shm` (slow) |
| `wp_fractional_scale_manager_v1` | 1 | `preferred_scale` -> Android px = logical x scale | scale 1.0 assumed |
| `wp_presentation` (+feedback) | 1 | real present time, refresh | frame callbacks stand in |
| `zwp_idle_inhibit_manager_v1` | 1 | keep-screen-on | ignored (warned once) |
| `wp_alpha_modifier_v1` | 1 | layer alpha | alpha < 1 shown opaque (warned once) |
| `wl_output` | 4 | size and refresh -> `OutputSink`, nominal period | 60 Hz |
| `zwp_linux_dmabuf_feedback_v1`, `wp_linux_drm_syncobj_v1`, `zwp_linux_explicit_synchronization_v1`, `wp_single_pixel_buffer_v1` | | **not used** (probe lists them) | |
| `wl_seat` (v7) / pointer / keyboard / touch, `zwp_text_input_manager_v3`, `zxdg_decoration_manager_v1` | 7 / 1 / 1 | **only when `Deps::input` is set** (desktop `--show` mode, `src/input.rs`, docs/NATIVE.md "Show"): events of the window's toplevel go to the `InputSink` in window pixels; layers get an empty input region; server-side decoration is asked for when offered | not bound / no input |
| popups, positioners | | not ours (the shell draws the chrome on the phone) | |

What `rbcomposite` offers today (rbandroid/PLAN.md "Compositor"): xdg-shell 7, compositor 6, subcompositor, data device, viewporter, fractional-scale, linux-dmabuf and shm (from the wlroots renderer).
**It has no `wp_presentation`, no `zwp_idle_inhibit_manager_v1`, no `wp_alpha_modifier_v1`**; rbwayland runs without them (tested with `Opts::rubisco_today()`). wlroots has
`wlr_presentation_create`, `wlr_idle_inhibit_v1`, `wlr_alpha_modifier_v1_create`: three lines each in `server.zig`, listed for the compositor owner.

## 5. Integration: replace the null Host in `sfglue.rs`

`rbserver` currently builds rbsf with the logging `SfHost` and a 60 Hz thread (`Sf::start`). The composition worker's diff (not applied: not my files):

```rust
// crates/rbserver/Cargo.toml
+ rbwayland = { path = "../rbwayland" }

// crates/rbserver/src/sfglue.rs  (keep SfHost + the vsync thread as the headless path: the VM has no compositor)
 pub struct Sf { pub sf: SurfaceFlinger, pub stats: Arc<SfStats>, stop: Arc<AtomicBool>,
+                pub wayland: Option<rbwayland::Handle> }
 impl Sf {
-    pub fn start(cm: &SpIBinder, log: bool) -> Result<Sf, String> {
+    pub fn start(cm: &SpIBinder, log: bool, wl: Option<WaylandWiring>) -> Result<Sf, String> {
+        // WaylandWiring { config: rbwayland::Config, windows: Arc<WindowRegistry>, sizes, closes, outputs }; Some only when
+        // $WAYLAND_DISPLAY / --wayland is given (the phone); None in the VM = today's behaviour
+        if let Some(w) = wl {
+            let (host, link) = rbwayland::channel().map_err(|e| e.to_string())?;
+            let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(host));
+            register "SurfaceFlinger" / "SurfaceFlingerAIDL" as now;
+            let handle = link.spawn(w.config, rbwayland::Deps { sf: Arc::new(sf.clone()), windows: w.windows,
+                                    sizes: w.sizes, closes: w.closes, outputs: w.outputs }).map_err(|e| e.to_string())?;
+            return Ok(Sf { sf, stats: Default::default(), stop: Default::default(), wayland: Some(handle) });   // NO rbsf-vsync thread
+        }
         ...existing code...
```

```rust
// crates/rbserver/src/wmglue.rs  (AutoShell::on_effect, rbwm shell effects -> directory); `reg` = Arc<WindowRegistry>, `wl` = the Handle
 Effect::WindowAdded  { task: Some(t), title, package, .. } => { reg.set(t.0, WindowInfo::new(&package, &title)); wl.window_changed(t.0) }
 Effect::WindowTitled { task: Some(t), title, .. }          => { if reg.set_title(t.0, &title) { wl.window_changed(t.0) } }
// NOT from WindowRemoved: a dialog's WindowRemoved must not close the task's window. Use the task going away (ShellTasks::remove_task in WmGlue):
 fn remove_task(&self, t: TaskId)                            => { reg.remove(t.0); wl.window_removed(t.0) }
// the first WindowAdded of a task sets title/package; later windows of the same task (dialogs) must not overwrite them.

// sinks (new small structs in wmglue.rs):
 WindowSizeSink::window_size(task, s) => wm_service.with_wm(|wm| wm.set_task_bounds(TaskId(task), Rect{0, 0, s.width_px, s.height_px}))   // + set_display_size for a fullscreen task
 WindowCloseSink::window_close(task)  => finish the task (rbsvc-task's remove/finish API: the same as the shell's close button)
 OutputSink::output_changed(o)        => wm.set_display_size(o.width, o.height); wm.set_display_refresh_rate(o.refresh_mhz / 1000.0)
```

`SfSurfaces` already gives the layers the task metadata this crate keys on. The shell (rbdesktop) must learn the `android.` app id prefix next to today's `waydroid.`.
Geometry of layers still has to be pushed into rbsf (docs/SYSTEM.md "Where stage 6 stops"): positions, crops and z come from rbwm's `SetLayerGeometry`/`SetLayerOrder` effects as a
`setTransactionState`; until then every window layer is at its default (0, 0, unclipped) and shows as one full layer.

## 6. Failure modes

| situation | behaviour |
|---|---|
| compositor not up yet | the thread retries every `Config::reconnect_interval` (1 s; `None` = give up, `Status::Stopped`); effects are processed into the model meanwhile; `Status::Connecting` |
| compositor missing a required global | connect fails (logged with `RBWAYLAND_DEBUG=1`), retried; never used |
| compositor dies / `wl_display.error` / socket error | `Status::Down`. **rbsf's vsync is paused** (no ticks; Android blocks in its frame loop as on a blank screen); every buffer the dead compositor held is released, every commit that owed a present is reported presented; the model keeps following rbsf. On reconnect all windows are recreated from the model (new toplevels, current buffers re-attached), `Stats::reconnects` counts, ticks resume |
| a buffer cannot be imported | `buffer_import_failed`, layer empty, `Stats::import_failures` |
| our own invalid request (`Error::Usage`) | logged as `BUG:`, nothing sent; the connection survives |
| unsignaled acquire fence | commit (and what follows) waits <= 1 s, then shown |
| compositor withholds frame callbacks | 50 ms fallback ticks; at most 32 callbacks outstanding |
| shutdown | `Handle::shutdown`/drop: thread stops, socket closed (the compositor frees everything) |

## 7. Tests (119 passing, `cargo test -p rbwayland`; they also run inside the VM rig, where the probe and generator tests skip)

* unit (`wire`, `geom`): golden bytes, fixed point, strings/arrays/fds, partial writes keeping fds with their message, hostile input, geometry cases (freeform margin, scaled clip, buffer crop, rotation, effect layers),
  transform table, `Stack::reorder` over every permutation of 5.
* `wire_golden`: byte-exact encodings of the requests the compositor will see (`get_registry`, `bind`, `create_surface`, `attach`/`damage_buffer`/`commit`, subsurface/viewport with fixed point,
  xdg title/app id/ack/geometry, dmabuf `add` + `create_immed` with the fd riding the right message, shm pool), written from the spec; bad requests never reach the wire.
* `conn`: zombies and id reuse, late events with fds, `wl_display.error`, EOF, nonsense opcodes and sizes, registry tracking, version clamping.
* `fake_selftest`: the fake compositor is not a rubber stamp: invalid object, buffer before configure, bad serial, viewport out of buffer / bad values, sibling rules, sync subsurface caching, dmabuf format/plane
  validation, version refusal.
* `windows` (31) / `geometry` (6): window creation and teardown in protocol order, title/app id, backdrop, buffers, buffer lifecycle (displaced + held, never shown, reuse, eviction), presentation (feedback, discarded,
  frame-callback stand-in, ordering, two windows), configure/resize/close, fractional scale 2.5 and a live change, z order, hidden layers, solid layers, alpha with/without the modifier, opaque region, rotation
  flags, origin, freeform margin, idle inhibit, ping, output sink.
* `robustness` (24): acquire fences (wait, order, timeout), memfd/shm path, policies, import failures, evicted buffers, vsync from frame callbacks / fallback / no window / output refresh / display off, no object
  leaks over 120 frames, **compositor crash and restart** (vsync paused, buffers released, windows rebuilt), protocol error recovery, compositor that starts late, missing required global, shutdown, idle loop does not spin.
* `rbsf_e2e` (3): the **real rbsf `Core`** behind `SurfaceFlinger`: layers and transactions made with its API, vsync from the fake's frame callbacks, window mapped, 30 frames in a row, displaced buffers coming back to the core
  (`awaiting_ids` empty), hide/show.
* `probe_and_proto`: the probe against the fake (full set, Rubisco-today set, missing required global, no compositor), spot checks of the generated tables, `gen_proto.py --check`.

Tests never read `$WAYLAND_DISPLAY` / `$XDG_RUNTIME_DIR`: the fake listens in a private directory and clients get explicit paths (the probe test removes the variables).

## 8. What is missing for production (honest list)

* **Explicit sync.** `wp_linux_drm_syncobj_v1` (wlroots offers it when the renderer can) would let the GPU fence travel instead of the CPU waiting; it needs DRM syncobj ioctls on a render node (sync_file import, timeline points,
  release points per `wl_buffer`). Today: wait on the acquire fence before attach, report releases with no fence.
* **Damage tracking.** Every attach damages the whole buffer (`damage_buffer(0, 0, MAX, MAX)`); rbsf's `surface_damage_region` is not in `LayerSnapshot`.
* **HDR / color.** `dataspace`, HDR metadata, wide gamut, dimming are ignored (sRGB assumed); no `wp_color_management`.
* **Effects the compositor must do**: corner radius, shadows, blur (`ext-background-effect`), borders, stretch effect, color transforms: carried in the snapshot, applied nowhere.
* **Alpha** needs `wp_alpha_modifier_v1` in the compositor (missing today); until then translucent windows (fades, dimmed dialogs) pop.
* **Non rect-preserving transforms** (arbitrary rotation) are approximated by their bounding box; `buffer_crop` with a rotated buffer is ignored; `transform_to_display_inverse` is ignored.
* **Mirror layers, screen capture, secure/protected layers** (`skip_screenshot`, DRM): not handled (rbsf does not implement them either).
* **Multiple displays / layer stacks** are flattened into one z list; virtual displays and presentations are not routed to separate outputs.
* **dmabuf v4 feedback** (per-surface tranches, scanout hints) and the async `create` path are not implemented: bound at v3, `create_immed` only, gated by the advertised pairs.
* **Frame pacing quality**: rbsf's `expected_present` is `vsync_ts + period`, not the compositor's real next present; callbacks for all windows are not aligned to one display phase; Android's
  vsync and the output are locked only through the callbacks (the Waydroid phase problem of PLAN.md is reduced, not proven away).
* **Subsurface destroy** is immediate (protocol: "unmapped immediately"), not synchronized with the parent commit: a layer removed and replaced in one frame can flash for one frame.
* `xdg_toplevel` min/max size and fullscreen/maximize *requests* are not sent (the shell decides sizes; there is no Android API that asks for them yet); `configure_bounds`, `wm_capabilities`, icons ignored.
* No per-uid freeze / background throttling policy; `Handle` has no per-window visibility hint (frame callbacks already stop for hidden windows).

## 9. UNVERIFIED (nothing was run against the real Rubisco compositor)

* That wlroots' scene honours `wp_viewport` source/destination on subsurfaces of an xdg toplevel exactly as the fake does, and that `set_window_geometry` clips subsurface content (PLAN.md says the compositor
  already handles Waydroid's identical structure: backdrop + viewporter + dmabuf subsurfaces).
* The Wayland <-> Android buffer-transform mapping is derived from the spec (and wlroots' use of the inverse transform), pinned by a table test, not tested on a screen. Android never rotates the display here, so only
  `buffer_transform != 0` layers (rare) depend on it.
* That `wl_buffer.release` for dmabufs arrives when the next buffer is *committed* (wlroots) and not only after it was rendered, and the timing relative to `presented` (rbsf handles both orders).
* That the real gralloc advertises (fourcc, modifier) pairs the compositor's renderer advertises (UBWC modifiers on freedreno): otherwise every buffer falls back to `wl_shm` or fails, visible in `Stats`.
* The scale model: Android pixel = logical x preferred scale. Waydroid's hwcomposer took the *window size* for the display size; here the compositor's configure (logical) times the fractional scale gives
  pixels. Whether the shell wants the window at the full panel resolution (scale 1) or at the logical size is a shell decision that flows through `WindowSizeSink`.
* That the compositor withholds frame callbacks for hidden windows (the fallback timer is designed for it) and sends `xdg_surface.configure` after the empty initial commit for every client.
* Multi-window behaviour under a real shell (focus, z across windows), `xdg_toplevel.close` delivery, `wp_fractional_scale` events for a surface that is not on an output yet.
* Reconnect against a restarted `rbcomposite` (only against the fake).

## 10. Findings in other crates

* **rbsf core**: when the compositor releases a displaced buffer *before* the displacing commit's present is reported (the normal order for wlroots), `Core::buffer_released` parks the release in the layer's `awaiting`
  list with `released = Some(fence)`; it is only delivered (and removed) by `build_stats` for a **callback entry** of that commit. A transaction with no ON_COMPLETE callback (libgui's BBQ always has one; a bare
  `setTransactionState` from the system may not) leaves the entry in `awaiting` forever. Seen by `rbsf_e2e` before it registered a callback. Suggested fix: on `complete_present` also sweep `awaiting` entries with
  `displaced_in == commit_id && released.is_some()` that no callback entry consumed.
* `rbsf::host::Host` has no way to say "the display is 1080x2340@90 Hz" back to the core (`set_display_mode(mode_id)` only picks among the configured modes): `OutputSink` therefore goes through rbwm
  (`set_display_size`, `set_display_refresh_rate`) and `ServerConfig.core.display` must be configured to match the panel.
* `docs/SYSTEM.md` section 5/6: the `Sf` host replacement above is the missing piece of "Geometry of the layers is not yet pushed into rbsf" (host side); the rbsvc-window side (push geometry as a transaction) is still open.
