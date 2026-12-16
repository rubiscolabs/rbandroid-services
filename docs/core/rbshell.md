# rbshell: the shell bridge (rbserver <-> the Rubisco shell, over the session D-Bus)

Crate `crates/rbshell`. It is the production implementation of every **shell-facing seam** of `rbserver`
(`docs/SYSTEM.md` section 1: `ShellHost`, `ShellTasks`, `ShellSink`, `ShellKeyboard`, `ShellPrompt`, `PermissionPrompt`, `StatusBarHost`, the
privacy indicator, the input ingress) and replaces `AutoShell`, `LogKeyboard`, `NoShellPrompt` and the binder-only
`com.rubisco.InputShell`. The goal is to connect OUR system to the EXISTING shell with as little shell change as possible: the
shell (Flutter, `rbmobile`) already talks D-Bus to today's Waydroid bridges (`rbandroid-imed`, `-notifyd`, `-locationd`, written in
Python); this crate speaks the same interfaces from inside `rbserver`, in Rust, so that what the shell already implements keeps
working unchanged, and lists exactly what the shell has to add for the rest (section 5, the contract for the Dart / Zig workers).

```
 rbserver (one process, the Android root, uid 1000)                            the Rubisco shell (Flutter + Zig, the user's session)
 +--------------------------------------------------------------+
 | rbsvc-window  ShellHost ------+                              |  session bus (a unix socket bind-mounted into the root)
 | rbsvc-task    ShellTasks -----+--> ShellBridge --- Bus ---------------------------> com.rubisco.Shell   (Keyboard, Privacy, Display, Prompt NEW)
 | rbsvc-notify  ShellSink ------+     (config, parts)  I/O thread + dispatch thread -> org.freedesktop.Notifications (+ com.rubisco.Shell.Notifications)
 | rbsvc-ime     ShellKeyboard --+          ^ owns com.rubisco.Android <--------------- calls: Ime.*, Prompt.*, Apps.*  (rbam, the shell's keyboard)
 | rbsvc-pm      ShellPrompt ----+          |                   |
 | rbsvc-perm    PermissionPrompt+          | answers into the cores (ImeCore, PromptCore, INotificationShell binder)
 | privacy source (AppOps) ------+          |
 |                                 InputServer <== unix stream socket <=== rbcomposite (Zig): touch + key events (spec in 5.6)
 +--------------------------------------------------------------+
   rbwayland reads `ShellBridge::toplevels()` (app id, title per task) to create the xdg_toplevels
   DesktopEntryWriter -> ~/.local/share/applications/<prefix><pkg>.desktop + icons  (the app grid)
   rbam / rbandroid (CLI) -> Exec= of those entries; D-Bus `Apps.Launch` or binder `startActivity` as the shell uid
```

## 1. Decision: a hand-written D-Bus client (no `zbus`)

`crates/rbshell/src/dbus/` is ~2300 lines including its unit tests: wire marshalling (all basic types, arrays, structs, dict entries, variants; both byte orders
accepted, little endian sent), messages, `EXTERNAL` authentication, `Hello`, and a persistent [`Bus`]. Why not `zbus`/`dbus-rs`:

* the dependency set stays **empty** (`libc` only for the D-Bus part; `flate2` is the one crates.io dependency of the crate, for PNG
  icons, and `rbapk` already carries it): `zbus` would add ~60 crates, an async runtime or its blocking wrapper's own threads, and a macro
  layer, all inside the system server that has to start with nothing else running;
* the shape we need is small and fixed: method calls with replies, signals, name ownership, object export, name watching, reconnection.
  The design asked for **one I/O thread + channels**, which is what `Bus` is: a `poll(2)` loop over a non-blocking socket and a wake pipe,
  plus one dispatch thread that runs user callbacks (so a handler may call [`Bus::call`] and block without starving its own reply:
  replies are completed by the I/O thread);
* we control the failure behaviour: every call fails fast with `NotConnected` while the bus is down (the cores' effect executors must
  never block on a missing shell), calls have a deadline enforced by the I/O thread, a dead bus is reconnected with back-off, and
  match rules, requested names, exported objects and name watchers are re-installed after every reconnection.

What it deliberately does not do: Unix fd passing, `ANONYMOUS`/cookie auth, big-endian *sending*, introspection beyond `Introspect`
/`Ping`/`GetMachineId`, the `Properties` interface (nobody asks), match rules other than signals.

**Verification** (tests/dbus_bus.rs, against a private `dbus-daemon`): the daemon itself accepts and answers everything we send;
`dbus-send --print-reply` and `busctl call/introspect` call our exported objects (a{sv}, ai, strings with non-ASCII, errors);
**python-dbus** calls us with `a{sv}` holding `y`, `s`, `as`, `(su)`, and serves a method returning `sa{sv}a(sss)ayx` which we decode;
golden bytes for alignment (including the empty-array padding rule), a fuzz of the decoder (never panics), reconnection after the daemon
is killed and restarted on the same socket (names, objects, match rules, hooks all come back).

## 2. Files

| module | what |
|---|---|
| `dbus/{marshal,message,conn}` | the client (section 1) |
| `proto` | every bus name, path, interface, member the crate uses (the code's copy of the tables below) |
| `config` | `ShellConfig` (bus address, app id prefix, directories, `ExecStyle`, intervals); defaults keep the shell unchanged |
| `bridge` | `ShellBridge`: `connect(config)`, `attach_*`, and every shell trait implemented by delegation; `TasksTee` |
| `windows` | `WindowBridge`: `ShellHost` + `ShellTasks`, the toplevel table for `rbwayland`, display hints |
| `notify` | `NotifyBridge`: `ShellSink` over `org.freedesktop.Notifications`, the `x-rubisco-android` JSON |
| `keyboard` | `KeyboardBridge`: `ShellKeyboard`, the `com.rubisco.Android.Ime` object |
| `prompt` | `PromptBridge`: `PermissionPrompt` + `ShellPrompt` + VPN consent, the `com.rubisco.Android.Prompt` object |
| `privacy` | `PrivacyBridge`: poll + lease renewal of `Privacy.SetUses`, `uses_from_package_ops` |
| `desktop` | `DesktopEntryWriter`, `DesktopSync` (a `BroadcastSink` decorator), `read_launcher_info` (label, launcher, icon from the APK via `rbapk`) |
| `labels` | `AppLabels` (`EntryLabels` reads the entries we wrote; `ApkLabels`, `StaticLabels`) |
| `core` | the ways back into the cores: `ImeCore` (for `ImeSvc`), `PromptCore`/`CoreAnswers`, `VpnConsentSink`, `NotifyShellClient` (binder client of `com.rubisco.INotificationShell`) |
| `input` | the input socket: frames, `InputServer`, `InputSink`, the reference `InputClient` |
| `rbam` | the CLI (`rbam`, and `rbandroid` as its compatibility name), `AppControl`, `AppsObject` (`com.rubisco.Android.Apps`), `TaskAppControl` |
| `statusbar` | `StatusBarBridge`: `rbshell_api::StatusBarHost` (panels, disable flags, icons, IME switcher, nav-bar mode, toasts, ambient display, power actions) + screen requests, over the NEW `com.rubisco.Shell.StatusBar` / `.Screen` (5.7) |
| `device` | the HOST's services on the **system** bus: `Logind` (`PowerOff` / `Reboot`), `Timedate` (`SetTime` / `SetTimezone`), `SystemDevice`; `rbserver::devicehost` builds its `DeviceHost` from them |
| `util` | JSON writer, base64, PNG encoder, bitmap -> RGBA, `.desktop` escaping |

## 3. Interface table (seam -> D-Bus, and back)

"exists" = the shell already implements it today (read from `rbmobile/lib/src/...` and `rbandroid/bin/*`); "NEW" = the shell must add it
(section 5). `bus name` of the shell is `com.rubisco.Shell` except the notification server, which is `org.freedesktop.Notifications`.

### 3.1 Windows and tasks (`ShellHost`, `ShellTasks`)

The shell sees windows as **Wayland toplevels**, not over D-Bus. `rbwayland` creates one `xdg_toplevel` per task; what it needs comes
from the bridge: `ShellBridge::toplevels()` / `toplevel(task)` / `subscribe_toplevels()` -> `Toplevel { task, package, app_id, title }`,
events `Created / Titled / Raised / Lowered / Focused / Removed`.

| seam call | effect |
|---|---|
| `ShellTasks::task_created(task, real_activity, ...)` | table row: `app_id = <prefix><package>` (`waydroid.` by default), `title` = the app's label; event `Created` |
| `task_to_front` / `task_to_back` | events `Raised` / `Lowered` (rbwayland raises / lowers the toplevel; the shell does the visible work) |
| `task_removed` | event `Removed`; `Display.ClearWindowHints(app_id)` if it was the app's last task |
| `ShellHost::on_effect(WindowAdded{title,...})` / `WindowTitled` | the main window's title becomes the toplevel's title; event `Titled` |
| `on_effect(FocusChanged{gained_task})` | event `Focused(task)` |
| `on_effect(RequestOrientation{orientation})` | **exists**: `Display.SetWindowHints(app_id, {orientation: s, immersive: b})`. Map (`ActivityInfo.SCREEN_ORIENTATION_*`): LANDSCAPE 0 -> `landscape`; PORTRAIT 1, SENSOR_PORTRAIT 7, REVERSE_PORTRAIT 9, USER_PORTRAIT 12 -> `portrait`; SENSOR_LANDSCAPE 6, USER_LANDSCAPE 11 -> `landscape-sensor`; REVERSE_LANDSCAPE 8 -> `landscape-270`; everything else (unspecified, user, sensor, full sensor, locked...) -> no preference |
| `on_effect(SystemBarsRequest{requested_visible_types})` | **exists**: `immersive = (types & (STATUS_BARS|NAVIGATION_BARS)) == 0` into the same `SetWindowHints` (the call carries both fields; resent only when they change; `forward_orientation` / `forward_immersive` switch each off) |
| `freeze_rotation` / `thaw_rotation` / `is_rotation_frozen` | local state (the shell owns rotation policy) |
| every other effect (`ShowTransient`, `RotationChanged`, `ImeTargetChanged`, `ActivityDrawn`...) | ignored |
| the shell (re)appears | the hints it should hold are sent again |

### 3.2 Notifications (`ShellSink`) - the job of `rbandroid-notifyd`, in process

| seam call / event | D-Bus | state |
|---|---|---|
| bridge start / bus reconnect / `NameOwnerChanged` of the notification server | `com.rubisco.Shell.Notifications.SetAndroidBridge(true)`, then every live notification posted again | exists |
| `ShellSink::posted(n)` (new or update) | `org.freedesktop.Notifications.Notify(s app, u replaces_id, s "", s summary, s body, as actions, a{sv} hints, i -1)`; `replaces_id` = the id the shell gave that key before; hints `desktop-entry` = `<prefix><pkg>`, `resident` true, `urgency` (byte: 2 call/alarm, 0 when importance <= 2, else 1), `category`, `x-rubisco-android` = JSON (below) | exists |
| `removed(n)` | `CloseNotification(u id)` | exists |
| `toast_show` (text toast) | `Notify` with `transient`, `urgency` 1, `x-rubisco-toast` true, `expire_timeout` 2000 (short) / 3500 (long); then `toastShown(token)` into the core | works with today's shell as a transient card; a real toast surface is optional (5.4) |
| `toast_hide` | `CloseNotification` + `toastHidden(token)` | |
| `alert`, `ranking_update`, `connected`, `hints_changed`... | not forwarded (the shell chooses sound / pop-up by `urgency` and importance) | UNVERIFIED which the user prefers |
| signal `ActionInvoked(u id, s action)` | `default` -> `INotificationShell.notificationClicked(key)`; `a<N>` -> `sendAction(key, N)` (`r<N>` plain activation: nothing, the text comes next) | exists |
| signal `com.rubisco.Shell.Notifications.Replied(u id, s action, s text)` | `r<N>` -> `sendReply(key, N, <result key of the action's first free-form remote input>, text)` | exists |
| signal `NotificationClosed(u id, u reason)` | reason 2 (dismissed by the user) -> `notificationCleared(key)`; 3 (closed by call) nothing; other: only the mapping is forgotten | exists |
| signal `com.rubisco.Shell.Notifications.Seek(u id, x ms)` | logged, not supported (the core has no media session) | exists |

Action keys are exactly `rbandroid-notifyd`'s: `default` (only when the notification has a content intent), `a<N>` / `r<N>` for the N-th
action (`r` when it takes a typed reply). **Only signals from the current owner of `org.freedesktop.Notifications` are believed** (section 7).

`x-rubisco-android` JSON, field for field what `AndroidNotification.fromJson` (shell) reads and `BridgeListener.java` wrote:
`key, pkg, app, style` (`BigTextStyle`, `BigPictureStyle`, `InboxStyle`, `MessagingStyle`, `MediaStyle`, `DecoratedCustomViewStyle`,
`CallStyle`...), `title, text, subText, summaryText, infoText, bigText, bigTitle, ticker, lines[]`,
`messages[{text,sender,time,icon}]`, `conversationTitle, groupConversation`, `callPerson, callType` (1 incoming, 2 ongoing, 3 screening),
`verification`, `progress{max,value,indeterminate}`, `media{compact[]}`, `actions[{index,title,reply,replyLabel,semantic,icon}]`,
`channel, channelId, category, group, groupSummary, ongoing, foreground, clearable, autoCancel, hasContent, importance, alert,
when, posted, showWhen, chronometer, countDown, color, number, smallIcon, largeIcon`. Images (`smallIcon`, `largeIcon`, action and
message icons) are base64 PNG, taken from the notification's `Icon`s through `INotificationShell.getNotification(key)` and converted
(RGBA8888 / BGRA8888 / RGB565 / A8 bitmaps with their alpha type; compressed `Icon.createWithData` bytes pass through). **Not carried yet**:
`viewTexts` / `rendered` (RemoteViews rendering: the core has no renderer; the shell then shows the structured card), `picture` (BigPicture:
extras bitmap), icons that are app resources or in shared memory (the shell shows the app's own icon), live media metadata (`media.title`,
`position`...; there is no `MediaSession` in the core), `renderedKey`. These are the differences against the Waydroid listener that remain.

### 3.3 Keyboard (`ShellKeyboard`) - the job of `rbandroid-imed` + `BridgeIme.java` + the compositor's key fallback

| core call / event | D-Bus | state |
|---|---|---|
| `bind(token)` | none; `ime_connected(token)` at once (the shell's keyboard needs no process) | |
| `start_input(editor)` | remembered (package, `inputType`, `imeOptions`); if the keyboard is up and the layout changed: `ShowForApp` again | |
| `show` | `Keyboard.ShowForApp(s app_id, s purpose)`: the *full* app id (`<prefix><pkg>`) is also a valid prefix, and names the view; `purpose` = `BridgeIme.purposeOf(inputType)`: `number` (number, datetime), `phone`, `url`, `email`, `password` (text/web/visible password; number password), else `normal` | exists |
| signal `Keyboard.Inset(s app_id, u height_px)` | `px > 0` -> `ime_window_visible(token, px)` (the IME inset the app lays out above; Android display pixels; only while we asked for it); `0` -> `ime_window_hidden` | exists |
| signal `Keyboard.Hidden(s app_id)` | `ime_hide_my_soft_input(token)` (the user put it away) | exists |
| `hide` | `Keyboard.HideForApp(s app_id)`, then `ime_window_hidden(token)` | exists |
| shell leaves the bus | `ime_window_hidden`; when it returns, `ShowForApp` again if the keyboard should be up | |
| **NEW** shell -> us: `com.rubisco.Android.Ime.*` | real text into the focused editor, see 5.1 | NEW |

### 3.4 Prompts (`PermissionPrompt`, `ShellPrompt`, VPN) - **NEW interface** `com.rubisco.Shell.Prompt`

Object `/com/rubisco/Shell/Prompt` on `com.rubisco.Shell`, interface `com.rubisco.Shell.Prompt` (full UX spec in 5.2).

| cause | call to the shell |
|---|---|
| `PermissionPrompt::request_permissions(request_id, pkg, user, perms)` | `RequestPermissions(t id, s package, s label, as permissions, a{sv} options)` |
| `ShellPrompt::request_user_confirmation(Install)` | `RequestInstall(t id, s package, s label, b update, s requester_package, a{sv} options)` |
| `request_user_confirmation(Uninstall)` | `RequestUninstall(t id, s package, s label, s requester_package, b all_users, a{sv} options)` |
| `ShellBridge::request_vpn_consent(pkg, user)` (rbnet `Effect::RequestVpnConsent`) | `RequestVpn(t id, s package, s label, a{sv} options)` |
| withdrawn by the service | `Cancel(t id)` |

`id` is ours (monotonic, never reused, **not** the core's request / session id). The shell answers by calling OUR object
`com.rubisco.Android.Prompt` (name `com.rubisco.Android`): `AnswerPermissions(t id, a(ss) [(permission, decision)]) -> b`
(`allow`, `allow_once`, `deny`, `deny_forever` -> rbperm's `Grant`, `GrantOneTime`, `Deny`, `DenyAndDontAskAgain`),
`AnswerConfirmation(t id, b accepted) -> b` (install -> `set_permissions_result`, uninstall -> `confirm_uninstall`, VPN -> consent
result), `Dismiss(t id) -> b` (permission: `cancel_permission_request`; install / uninstall / VPN: refused). The boolean says whether `id`
was still pending. **Unanswered prompts are kept and asked again each time the shell appears on the bus** (a restart, or not started yet):
no prompt is lost while rbserver lives.

### 3.5 Privacy (`com.rubisco.Shell.Privacy`) - exists

`SetUses("android", a(sss) [(sensor, package, label)])`, sensors `camera` (`OP_CAMERA` 26), `microphone` (`OP_RECORD_AUDIO` 27), `location`
(`OP_COARSE_LOCATION` 0 / `OP_FINE_LOCATION` 1); a use is an op *currently running* for a package in the AppOps core
(`getPackagesForOps(...)`, `OpEntry::is_running`), one row per (sensor, package). Semantics ported from `rbandroid-imed`:
the shell treats a report as a **25 s lease** (`AndroidPrivacy.lease`) and replaces the whole set for the source; so the bridge
(`PrivacyBridge`) polls its `PrivacySource` every `privacy_poll` (2 s), sends at once when the set changes, **repeats a non-empty set every
`privacy_renew` (10 s)**, sends the empty set exactly once when it empties (then stays silent), sends again when the shell appears or the bus
reconnects, and sends an empty set at shutdown. `PermPrivacySource { perm, labels }` is the source over `PermService`.

### 3.6 App grid and `rbam`

* `DesktopEntryWriter` writes `<applications_dir>/<prefix><package>.desktop` exactly as Waydroid's `user_manager.py` did (`Type=Application`,
  `Name`, `Exec`, `Icon`, `Categories=X-WayDroid-App;`, `X-Purism-FormFactor`), plus `StartupWMClass=<app id>` and the marker
  `X-Rubisco-AndroidApp=true` / `X-Rubisco-AndroidPackage` (cleanup never touches an entry without the marker). `Name` = the launcher
  activity's label (else the application's) resolved against the manifest and `resources.arsc` for the configured locale; the launcher is
  the first enabled `MAIN`+`LAUNCHER` activity or alias (an app without one gets no entry, a stale one is removed). `Icon` = a raster
  extracted from the APK into `icons_dir/<pkg>.png|webp`: the resource the manifest names for the phone configuration; for an adaptive icon
  (`<adaptive-icon>` / `<layer-list>`, which is what most apps since Android 8 ship) the densest legacy raster of the same resource if there is one, else
  the layers are **composed** (`icon.rs`: PNG layers and colours, the visible 72/108 centre, 192 px, rounded-square mask; a small PNG decoder + bilinear scaling);
  anything that needs a `VectorDrawable`, a WebP layer or a gradient is left with `Icon=application-x-executable`. Measured on the real Android 16 system apps of
  the rootfs (`tests/system_apks.rs`): 12 of the 18 launcher apps get a real icon (7 of them composed, checked by eye for Settings and Camera), the 6 vector-only ones
  (Maps, YouTube, Contacts, Dialer, Calendar, Private Space) get the generic one: a vector rasteriser is the missing piece. Files are written atomically
  (temp + rename) and named by the whole package name. `host_icons_dir` is the icons directory as the *shell* sees it (when rbserver's root has a bind mount at another path).
* `Exec=`: `ExecStyle::RbandroidCompat` (default) writes `rbandroid launch <pkg>`: the shell's `isAndroidEntry` is
  `entry.exec.startsWith('rbandroid launch ')` so nothing changes; `ExecStyle::Rbam` writes `rbam start <pkg>`.
* `DesktopSync` wraps rbserver's `BroadcastSink` (`PmBroadcasts`): `PACKAGE_ADDED`/`REPLACED`/`CHANGED` write the entry,
  `PACKAGE_REMOVED` (not `REPLACING`) removes entry and icon; the inner sink still gets every broadcast first. `sync_all(installed)` at boot makes the
  directory match the package manager and removes our entries of packages that are gone (foreign `waydroid.*.desktop` files are left alone).
* `rbam` (binary, and `rbandroid` as the same program under its old name): `start|launch PKG[/CLASS]`, `close|force-stop PKG`, `rotation DEG`, `install FILE`,
  `remove PKG`, `status`; `rbandroid start` / `stop` with no argument are no-ops (rbserver *is* Android). Transports: **binder** =
  `IActivityTaskManager.startActivity` (MAIN + LAUNCHER restricted to the package, calling package `com.android.shell`, `FLAG_ACTIVITY_NEW_TASK`; the
  wire is the one of `rbtest am launch`) and `IActivityManager.forceStopPackage`; needs the caller to *be* uid 2000 / 1000 / 0 as the kernel reports it, so it
  is for use inside the Android sandbox; **D-Bus** = `com.rubisco.Android` `/com/rubisco/Android/Apps` `Launch(s) -> i`, `StartComponent(s, s) -> i`,
  `Close(s)`, `SetRotation(i)`, performed by rbserver itself as the system (`AppsObject` over `AppControl`; `TaskAppControl` = `TaskService::start_activity_as_shell`),
  which is what an app-grid entry run by the desktop user needs. `--via auto` (default) uses D-Bus when `com.rubisco.Android` has an owner, else binder.

### 3.7 Status bar, screen, power, clock (`StatusBarHost`, `DeviceHost`) - **NEW interfaces** `com.rubisco.Shell.StatusBar`, `com.rubisco.Shell.Screen`

What the shell has today (read from `rbmobile/lib/src`): the notification shade is Riverpod state (`state/shade.dart`: `Shade.settle/openPage/close`, `ShadeStage`, `ShadePage`); the screen belongs to the compositor and `ScreenPower`
(`lock/screen_power.dart`, FFI `CompositorBindings.setScreenMode`, **no D-Bus**); the backlight is logind `Session.SetBrightness` (`state/system/backlight.dart`) with a sysfs fallback; power off / restart are logind `Manager.PowerOff(false)` / `Reboot(false)`
(`power/power_actions.dart`); the time zone is timedated through `timedatectl` (`rbsettings/.../datetime.dart`). So there is no existing D-Bus equivalent of any `StatusBarHost` effect; the bridge sends the NEW calls of 5.7
(fire and forget, `NO_REPLY_EXPECTED`: a shell that does not serve them yet makes no difference), and does the power / clock work itself on the **system bus**.

| seam call | effect | state |
|---|---|---|
| `StatusBarHost::collapse_panels` / `toggle_panel` | `StatusBar.Collapse()` / `Toggle()` | event (dropped while the shell is away) |
| `expand_notifications_panel` | `StatusBar.Expand("notifications", "")` | event |
| `expand_settings_panel(sub)` | `StatusBar.Expand("settings", sub or "")` | event |
| `disable_flags(d1, d2)` | `StatusBar.SetDisableFlags(u, u)` (the effective or-ed sets; sent when changed) | state (re-sent when the shell appears; `0 0` is the default) |
| `set_icon(slot, visible)` | `StatusBar.SetIconVisibility(s, b)` | state per slot |
| `ime_window_status(display, vis, back, switcher)` | `StatusBar.SetImeWindowStatus(i, i, i, b)` | state per display |
| `nav_bar_mode(mode)` | `StatusBar.SetNavBarMode(i)` | state |
| `pinning_toast(Some(true) / Some(false) / None)` | `StatusBar.ShowPinningToast("enter" / "exit" / "escape")` | event |
| `suppress_ambient_display(b)` | `Screen.SuppressAmbientDisplay(b)` | state |
| `panel_revealed`, `panel_hidden`, `clear_notification_effects` | nothing: they are SystemUI telling the server what the user did to the shade; the shell has its own path into the notification service (`INotificationShell`) | |
| `power_action(Shutdown)` | logind `PowerOff(false)` (only with `attach_power`; else logged, not performed) | |
| `power_action(Reboot{safe_mode:false} / Restart)` | logind `Reboot(false)`; safe mode is refused | |
| `DeviceHost::set_screen_state(On/Dim/Off)` (through `ShellBridge::request_screen`) | `Screen.RequestState("on"/"dim"/"off")`: a **request**, the shell owns the screen and may decline | event, filtered by `RB_DEVICE_SCREEN` (below) |
| `DeviceHost::reboot / shutdown / request_shutdown` | logind `Reboot(false)` / `PowerOff(false)` on the system bus; `interactive` is always false (no polkit agent) | |
| `DeviceHost::set_time(ms)` / `set_time_zone(tz)` | timedated `SetTime(ms*1000 usec, false, false)` / `SetTimezone(tz, false)`; the zone name is validated first | `Err` (no `TIME_SET` / `TIMEZONE_CHANGED` broadcast) when refused, e.g. NTP is on |

`rbserver` side (`crates/rbserver/src/devicehost.rs`, `shellglue::wire_hosts`): `RB_DEVICE_HOST=logind|log` (default `log`: `LogDeviceHost`, nothing performed). Reboot reasons: none, `userrequested`, `restart` become a plain reboot;
`recovery`, `bootloader`, `fastboot`, `sideload`, `userspace`, safe mode and any other reason are **refused** (logged), since a normal reboot would silently do something else. `confirm` is ignored (callers hold `REBOOT` / `SHUTDOWN`).
`cpu_wake_lock` is not performed (logind `Inhibit` returns a file descriptor and the client has no fd passing; the image owns the suspend policy); `set_interactive` is logged.
`RB_DEVICE_SCREEN=wake|full|none` (default `wake`): `wake` forwards only `On`. Android's power core puts the screen to sleep after its own timeout when it saw no user activity, and while the user works in a **native** Rubisco app it sees none: forwarding that `Off`
would blank the phone under the user's fingers. `full` forwards `On`, `Dim` and `Off` (for a phone where Android apps are all that is used), `none` nothing. `RB_DEVICE_BUS` overrides the system bus address
(`DBUS_SYSTEM_BUS_ADDRESS`, else `unix:path=/run/dbus/system_bus_socket`). Without `--shell-bus` the logind host still works for power and clock; screen requests have no one to go to (logged).
The system bus connection is made on first use (a VM has none) and every call is bounded (2 s to connect, 5 s per call); reboot / shutdown run on their own thread and log the answer.

## 4. Threads, failure and recovery

* **Threads**: `rbshell-io` (poll loop), `rbshell-dispatch` (signals, calls to exported objects, name watchers, connect hooks; one at a time, so a slow
  `GetSurroundingText` (up to 2.5 s) delays the signals behind it), `rbshell-notify` (all notification
  traffic, in order), `rbshell-privacy` (poll), `rbshell-input-accept` + one per compositor connection. The seam methods themselves never block: they update
  state and queue (`Notify` is queued; `ShowForApp`, `HideForApp`, `SetWindowHints`, prompts are `NO_REPLY_EXPECTED` sends; only the privacy report waits for its reply, on its own thread).
* **No shell / no bus**: `ShellBridge::connect` never fails and never waits. Every call made while disconnected fails at once (`NotConnected`) and is dropped *except*
  what is state: live notifications (kept, posted on connect), pending prompts (kept, re-sent), keyboard `shown` (re-sent), display hints (re-sent), the privacy
  set (re-sent). So "the shell starts after rbserver", "the desktop restarts", and "the bus daemon is restarted" all converge to the same picture.
* **Reconnection**: the I/O thread reconnects with back-off 100 ms -> 5 s; after each connection the dispatch thread re-adds match rules, re-requests `com.rubisco.Android`
  (without queueing: a second instance does not steal it), re-asks `GetNameOwner` of every watched name, then runs the hooks.
* **Name watchers** feed `owner_of(name)`; a disconnect reports "no owner" to every watcher (so the keyboard drops its inset), the new connection re-reports.

## 5. What the shell must add (the contract for the Dart / Zig workers)

Everything not listed here works with the shell **as it is** (keyboard `ShowForApp`/`HideForApp`/`Hidden`/`Inset`, `Privacy.SetUses`, `Display.SetWindowHints`,
the freedesktop notification server with its `x-rubisco-android` JSON, `SetAndroidBridge`, `Replied`, `Seek`, desktop entries, `rbandroid launch|close|rotation`
as commands, `waydroid.`-prefixed Wayland toplevels).

### 5.1 Real text from the keyboard (replaces key presses): `rbmobile/lib/src/state/system/keyboard_bridge.dart`

Today a bridged keyboard (`textInputFocusState.showBridged`) types through the compositor (`rbc_input_commit_text` -> virtual key presses, delete ->
Backspace): ASCII only. New behaviour, per keystroke batch **for a view whose app id starts with the `ShowForApp` prefix** (`waydroid.`):

1. The shell tracks the owner of the bus name **`com.rubisco.Android`** (`DBusClient.nameOwnerChanged` / `getNameOwner`). While it has an owner, text
   goes to it; while it has none (old imed, no bridge, rbserver down) the shell uses the existing key-press path. No other negotiation is needed.
2. Calls go to `com.rubisco.Android`, object `/com/rubisco/Android/Ime`, interface `com.rubisco.Android.Ime`. `app_id` is the view's full app id
   (`ViewInfo.appId`). Every method returns `b`: `true` = delivered to the editor; an error reply (`org.freedesktop.DBus.Error.Failed`: "no field has the
   keyboard" / "not the app being typed into") or `false` means "nothing was typed": fall back to the key-press path for that batch.

| OSK action | call |
|---|---|
| a character / pasted text / a prediction accepted | `CommitText(s app_id, s text, i 1)` (`new_cursor_position` 1 = after the text) |
| text being composed (autocomplete underline) | `SetComposingText(s app_id, s text, i 1)`; finished with `FinishComposingText(s app_id)` or replaced by a `CommitText` |
| backspace | `DeleteSurroundingText(s app_id, i 1, i 0)` (counts are Unicode code points) |
| forward delete | `DeleteSurroundingText(s app_id, i 0, i 1)` |
| Enter / "go" / "search" key | `Enter(s app_id)` (performs the field's IME action from `imeOptions`; a plain Enter key press for multi-line fields) |
| an explicit editor action | `PerformEditorAction(s app_id, i code)` (`EditorInfo.IME_ACTION_*`) |
| arrows, Home, End, Tab, Escape, ... | `SendKeyEvent(s app_id, u action, u key_code, u meta_state)` once with action 0 (down) and once with 1 (up); `key_code` = Android `KEYCODE_*` |
| move the caret / select | `SetSelection(s app_id, i start, i end)` |
| for capitalisation and suggestions | optional `GetSurroundingText(s app_id, i before, i after) -> (b ok, s text, i selStart, i selEnd, i offset)`; waits up to 2.5 s for the app; `ok` false: no text available |

3. **Ordering**: the shell must send one view's calls in order and await each reply before the next (the service forwards them in arrival order to the
   app's editor; a dropped await can reorder typing).
4. The calls are accepted only from the shell's own connection (the sender must be the owner of `com.rubisco.Shell`): the shell needs nothing special, it
   is the owner.
5. `Hidden` / `Inset` keep their meaning (unchanged). `ShowForApp` may now be called with a full app id as the prefix; it already matches by `startsWith`.

Dart sketch (package `dbus`, which the shell already uses):
`final ime = DBusRemoteObject(client, name: 'com.rubisco.Android', path: DBusObjectPath('/com/rubisco/Android/Ime'));
await ime.callMethod('com.rubisco.Android.Ime', 'CommitText', [DBusString(appId), DBusString(text), DBusInt32(1)], replySignature: DBusSignature('b'));`

### 5.2 `com.rubisco.Shell.Prompt` (permission, install, uninstall, VPN dialogs)

A new object next to the others on `com.rubisco.Shell`: path `/com/rubisco/Shell/Prompt`, interface `com.rubisco.Shell.Prompt`, methods (all return nothing; the
shell must return at once and show the dialog asynchronously; a reply is not awaited by us):

* `RequestPermissions(t id, s package, s label, as permissions, a{sv} options)`: show Android's runtime permission dialog for `label` asking for `permissions`
  (`android.permission.*`; group them by permission group as the user expects: camera, microphone, location (precise / approximate), contacts, ...). Options: `user` (i).
  One answer per permission; buttons per permission: "Allow" -> `allow` (for location: "While using the app"), "Only this time" -> `allow_once`, "Don't allow" -> `deny`,
  "Don't allow & don't ask again" -> `deny_forever`. Answer with `AnswerPermissions(id, [(permission, decision)...])`; every requested permission should appear;
  the dialog closed without choosing -> `Dismiss(id)`.
* `RequestInstall(t id, s package, s label, b update, s requester_package, a{sv} options)`: "Install `label`?" ("Update" when `update`), shown with the requesting
  app's name; `AnswerConfirmation(id, true|false)`. Close = `Dismiss(id)`.
* `RequestUninstall(t id, s package, s label, s requester_package, b all_users, a{sv} options)`: "Uninstall `label`?"; `AnswerConfirmation(id, ...)`.
* `RequestVpn(t id, s package, s label, a{sv} options)`: Android's VPN consent text ("`label` wants to set up a VPN connection that allows it to monitor network
  traffic..."); `AnswerConfirmation(id, true|false)`; the consent is remembered by the service (it asks once per app).
* `Cancel(t id)`: close the dialog if it is still open (the app went away).

Answers are **method calls to us**: name `com.rubisco.Android`, path `/com/rubisco/Android/Prompt`, interface `com.rubisco.Android.Prompt`: `AnswerPermissions(t id, a(ss)
decisions) -> b`, `AnswerConfirmation(t id, b accepted) -> b`, `Dismiss(t id) -> b`. A prompt may be sent to the shell more than once for the same `id` (it is resent when the shell
appears): the shell must treat a repeat of an `id` it already shows as the same dialog. If `com.rubisco.Android` has no owner when the user answers, keep the dialog and retry when it
appears (the service re-sends nothing the shell already answered).

### 5.3 Display hints for Android apps (no code change expected)

`Display.SetWindowHints(app_id, a{sv})` is now also called for Android apps' app ids, with `orientation` and/or `immersive` (never `notch`). The existing `RuntimeHints` handles it
as for any app. Cleared with `ClearWindowHints(app_id)` when the app's last task closes.

### 5.4 Toasts (optional)

Text toasts of apps arrive as ordinary transient notifications with hint `x-rubisco-toast: true` and `expire_timeout` 2000/3500 ms. A shell that wants a real toast surface can
recognise the hint and draw a bottom toast instead of a card; it must then still emit `NotificationClosed(id, 1)` when it is gone (the bridge reports `onToastHidden` to the app on any
close, and calls `CloseNotification` itself when the core hides the toast).

### 5.5 Names, entries, commands (only if the defaults are changed)

* App id prefix: `waydroid.` is hard-coded in `app_entries.dart` (`isAndroidApp`, `isEdgeToEdge`), `vpn.dart`, `tiles.dart`, `notification_card.dart`, `miniplayer.dart`, `mini_window.dart`,
  `android_privacy.dart`, `android_bridge.dart`, `notifications.dart` and in `rbcomposite` (`view.zig` `isAndroidApp`..., `test_window.zig` `android_prefix`). **It is kept** (`ShellConfig::app_id_prefix`),
  so none of those change. A future rename to `android.` is one constant in `ShellConfig` plus those files.
* `Exec=rbandroid launch <pkg>` is kept (`ExecStyle::RbandroidCompat`): the image must ship `rbam` as `rbandroid` (a symlink: the program checks `argv[0]`) in place of the Python one. For
  `ExecStyle::Rbam` the shell's `isAndroidEntry` has to also accept `rbam start `.
* `rbandroid close <pkg>` (shell `closeApp`) and `rbandroid rotation <deg>` (shell `AndroidRotation`) keep working through the same program (D-Bus transport).

### 5.6 Input transport (compositor, Zig)

`rbserver` has the binder service `com.rubisco.InputShell`, which a Zig compositor cannot call. The bridge serves a **unix stream socket** instead (`ShellConfig::input_socket`, default
`$XDG_RUNTIME_DIR/rubisco/android-input.sock`, directory 0700, socket 0600, peers must have our uid or be root; a live socket is never replaced, a stale file is). All integers little
endian; the compositor connects once and keeps the connection (a reconnect is a new session: it should send `DISPLAY` again).

```
frame    = u32 len (bytes after this field, 1..=65536) | u8 type | payload
HELLO    1 = u32 version (1) | u8 name_len | name          client first; the server answers HELLO_OK and drops a client that does not start with a valid HELLO
HELLO_OK 2 = u32 version
MOTION   3 = i64 event_time_ns | i32 device_id | u32 source | i32 display_id | u32 policy_flags | i32 action | i32 action_button | i32 flags | i32 meta_state
             | i32 button_state | u8 classification | f32 x_precision | f32 y_precision | f32 x_cursor | f32 y_cursor | i64 down_time_ns
             | u8 n_pointers (1..=16) | n x ( i32 pointer_id (0..=31) | i32 tool_type | u8 n_axes | n_axes x ( u8 axis | f32 value ) )
KEY      4 = i64 event_time_ns | i32 device_id | u32 source | i32 display_id | u32 policy_flags | i32 action | i32 flags | i32 key_code | i32 scan_code | i32 meta_state | i64 down_time_ns
ROTATION 5 = i32 degrees (0, 90, 180, 270): which way the phone is held
DISPLAY  6 = i32 display_id | i32 width | i32 height | i32 rotation
PING 7 / PONG 8 = u32 token   (PONG answers PING; everything sent before a PING has been read when its PONG arrives)
```
The fields are `rbinput`'s `NotifyMotionArgs` / `NotifyKeyArgs` (`crates/rbinput/src/event.rs`): `action` is `AMOTION_EVENT_ACTION_*` (a DOWN carries one pointer; POINTER_DOWN/UP carry all
pointers with the action index of the changing one in bits 8..15; UP one pointer; MOVE all; CANCEL all), `source` `AINPUT_SOURCE_TOUCHSCREEN` (0x1002) / keyboard (0x101), `policy_flags`
`POLICY_FLAG_PASS_TO_USER` (0x4000_0000), `classification` 0, `x_cursor`/`y_cursor` NaN for a touch screen (the bit pattern is carried), `axis` are `AMOTION_EVENT_AXIS_*` (0 X, 1 Y, 2 pressure, 3 size,
...; an axis whose value is 0 is simply omitted), coordinates in display pixels. Floats must be finite (except the cursor position), the server refuses the frame otherwise. `rbinput::ingress::TouchAssembler`
is the reference for turning raw slots into these events; `InputClient` (and `rbam rotation`) is the reference sender. `ROTATION` is also what `rbandroid rotation` of the Waydroid system told Android
(cutout and insets follow it). The Zig side is out of scope here.

### 5.7 `com.rubisco.Shell.StatusBar` and `com.rubisco.Shell.Screen` (status bar, panels, screen): the contract for the Dart worker

Two NEW objects on `com.rubisco.Shell` (the `ShellBus` of `state/system/shell_bus.dart`, serve them like `DisplayBridge` serves `_DisplayObject`: `bus.serve(object)`). Every method returns nothing and the bridge does not wait for it
(`NO_REPLY_EXPECTED`): return at once, never throw an error the caller would see. Unknown values (a `panel`, a `sub_panel`, a flag bit the shell has nothing for) are ignored, not errors. **State** methods (marked S) are sent
again every time `com.rubisco.Shell` appears on the bus, so the shell may hold them in a provider that resets on restart.

`/com/rubisco/Shell/StatusBar`, interface `com.rubisco.Shell.StatusBar`:

| method | meaning, and what the shell does |
|---|---|
| `Expand(s panel, s sub_panel)` | `panel` `notifications`: open the shade to its first stage (`Shade` state `(ShadeStage.compact, ShadePage.tiles)`: `settle(ShadeStage.compact)`). `settings`: the full panel (`openPage(ShadePage.tiles)`, or with `sub_panel` = `wifi`, `bluetooth`, `flashlight`, `record` the matching `ShadePage`; any other `sub_panel` (also `""`) is the tiles). Not while the shell is covered (`shellCovered`: locked / screen off). The bridge has already dropped the call when `DISABLE2_NOTIFICATION_SHADE` / `DISABLE2_QUICK_SETTINGS` is set |
| `Collapse()` | `Shade.close()` |
| `Toggle()` | closed -> as `Expand("notifications", "")`, open -> `Collapse` |
| `SetDisableFlags(u disable1, u disable2)` S | the effective `StatusBarManager` flags, every app's token or-ed (0 0 = nothing disabled). The shell honours what it can draw: `DISABLE_EXPAND` 0x10000 and `DISABLE2_NOTIFICATION_SHADE` 0x4 (no pull-down gesture, `Expand` ignored), `DISABLE2_QUICK_SETTINGS` 0x1 (no tiles), `DISABLE_NOTIFICATION_ICONS` 0x20000 and `DISABLE_SYSTEM_INFO` 0x100000 / `DISABLE2_SYSTEM_ICONS` 0x2 (hide the status bar's icons), `DISABLE_CLOCK` 0x800000 (hide the clock), `DISABLE_HOME` 0x200000 / `DISABLE_RECENT` 0x1000000 / `DISABLE_BACK` 0x400000 (the gesture handle's home, recents, back), `DISABLE_NOTIFICATION_ALERTS` 0x40000 (no heads-up), `DISABLE2_GLOBAL_ACTIONS` 0x8 (no power menu). Other bits: ignore |
| `SetIconVisibility(s slot, b visible)` S | a status-bar slot (`StatusBarManager` slot names: `rotate`, `cast`, `alarm_clock`, `volume`...) an Android system component made visible or hidden. The shell draws its own icons: show / hide the one it has for that slot, ignore the rest |
| `SetImeWindowStatus(i display, i vis, i back_disposition, b show_switcher)` S | the Android keyboard's visibility (`vis` bit 0 = `IME_ACTIVE`, bit 1 = `IME_VISIBLE`) for the IME-switcher button of a three-button nav bar. The shell's keyboard is driven by `Keyboard.ShowForApp` / `Inset` already: ignoring this is correct until the shell has such a button |
| `SetNavBarMode(i mode)` S | 0 = default, 1 = kids (`StatusBarManager.NAV_BAR_MODE_*`). Ignore until the shell has a kids navigation mode |
| `ShowPinningToast(s kind)` | `enter` / `exit` / `escape`: screen pinning (an app pinned, unpinned, or "to unpin, ..." was asked). The shell has no pinning: ignore, or show a toast |

`/com/rubisco/Shell/Screen`, interface `com.rubisco.Shell.Screen`:

| method | meaning, and what the shell does |
|---|---|
| `RequestState(s state)` | Android's power core wants the screen `on`, `dim` or `off`. **A request, never an order**: the shell owns the screen (`ScreenPower`). `on` -> `ScreenPower.wake()` (a no-op while awake). `off` -> `ScreenPower.sleep(lock: false)`, but only when no native app wants the screen on (an Android timeout must never blank a screen the user is using: today the bridge sends `off` / `dim` only with `RB_DEVICE_SCREEN=full`, so the shell may also just ignore them). `dim` -> `Backlight.setTransient` to about a third of the slider, without sleeping. The fades stay the shell's |
| `SuppressAmbientDisplay(b suppress)` S | `true`: the always-on display must not show (`ScreenPolicy.aodEnabled` treated as false while it holds), `false`: as the user set it |

Not needed from the shell for this: reboot, shutdown, clock and time zone (done by `rbserver` on the system bus, 3.7). The mirror direction (the shell telling Android the screen went to sleep / woke by the power button, so that
`PowerManager.isInteractive`, `SCREEN_OFF` and the lock follow the real screen) is **not specified yet**: it needs a signal `Screen.StateChanged(s state)` from the shell and a `goToSleep` / `wakeUp` call into the power core; today Android's view of the screen is its own.

## 6. Wiring in rbserver (exact diff, not applied: not our files)

`Cargo.toml`: `rbshell = { path = "../rbshell" }`. `crates/rbserver/src/system.rs`, in startup order:

```diff
+        // ---- 1b. the shell bridge: first, so every seam below can be handed to it (it never waits for the shell)
+        let mut scfg = rbshell::ShellConfig::default();                       // DBUS_SESSION_BUS_ADDRESS, ~/.local/share, prefix `waydroid.`
+        scfg.input_socket = rbshell::ShellConfig::default_input_socket();
+        let shell = rbshell::ShellBridge::connect(scfg);

 // 2. permissions
         let mut deps = rbsvc_perm::Deps::new(Box::new(FileStore::new(...)));
+        deps.prompt = shell.clone();                                          // PermissionPrompt
 ...
 // 3. package manager
-        let broadcasts = Arc::new(PmBroadcasts { ... });
+        let broadcasts = Arc::new(PmBroadcasts { ... });                      // unchanged; wrapped below once `pkgs` exists
-        let mut pdeps = rbsvc_pm::Deps::new(config, &pm_dir, installd.clone(), perm_glue.clone(), broadcasts.clone(), Arc::new(NoShellPrompt));
+        let apk_slot: Arc<OnceLock<Arc<Pkgs>>> = Arc::new(OnceLock::new());
+        let apk_of = { let s = apk_slot.clone(); move |p: &str| s.get()?.app_info(p, 0)?.source_dir.map(std::path::PathBuf::from) };
+        let sink: Arc<dyn rbsvc_pm::traits::BroadcastSink> = shell.desktop_sync(broadcasts.clone(), apk_of);
+        let mut pdeps = rbsvc_pm::Deps::new(config, &pm_dir, installd.clone(), perm_glue.clone(), sink, shell.clone());   // BroadcastSink + ShellPrompt
 ...
+        let _ = apk_slot.set(pkgs.clone());   // after `pkgs` is built, then after the boot scan:
+        shell.desktop().sync_all(&installed_apks);   // (package, base.apk) of every package with a launcher: from `pm.get_installed_applications`

 // 5. window manager
-        let shell = AutoShell::new(opts.verbose);
-        let mut wdeps = WindowDeps::new(callers, shell.clone(), input.clone(), surfaces, ...);
+        let mut wdeps = WindowDeps::new(callers, shell.clone(), input.clone(), surfaces, ...);                    // ShellHost
 // 6. activity-task
-            shell: wmglue.clone(),
+            shell: Arc::new(rbshell::bridge::TasksTee { first: wmglue.clone(), second: shell.clone() }),       // WmGlue keeps driving rbwm
 // 7. input method, notifications
-        let keyboard = crate::imeglue::LogKeyboard::new(opts.verbose);
-        hooks.shell = Some(keyboard.clone());
+        hooks.shell = Some(shell.clone());                                                                      // ShellKeyboard
         let ime = rbsvc_ime::ImeSvc::new(rbime::ImeConfig::default(), hooks);
-        let _ = keyboard.svc.set(Arc::downgrade(&ime));
+        shell.attach_ime(ime.clone());
         let notify = crate::notifyglue::build(...);
+        notify.set_shell(shell.clone()).map_err(|e| format!("shell sink: {e}"))?;                              // ShellSink (+ registers the shell as the privileged listener)
+        shell.attach_notifications(notify.shell_binder());
+        shell.attach_answers(Arc::new(rbshell::core::CoreAnswers { perm: Some(perm.clone()), pm: Some(pm.clone()), vpn: None }));
+        shell.set_privacy_source(Arc::new(rbshell::privacy::PermPrivacySource { perm: perm.clone(), labels: Arc::new(rbshell::labels::EntryLabels::new(shell.config())) }));
+        shell.export_apps(Arc::new(rbshell::rbam::TaskAppControl { task: task.clone(), force_stop: Box::new({ let c = am.core.clone(); move |p| { c.force_stop_package(p, 0); Ok(()) } }), rotation: Box::new(|_| Ok(())) }));
+        if shell.config().input_socket.is_some() { shell.serve_input(input.clone())?; }                         // needs InputSink for InputGlue, below
```

`crates/rbserver/src/inputglue.rs` (the ingress sink; the old binder `InputShell` can stay for `rbtest`):
```diff
+impl InputGlue {
+    pub fn notify_motion(&self, a: NotifyMotionArgs) { self.send(Cmd::Touch(a)); }
+    pub fn notify_key(&self, a: NotifyKeyArgs) { self.send(Cmd::Key(a)); }
+}
+impl rbshell::input::InputSink for InputGlue {
+    fn motion(&self, a: NotifyMotionArgs) { self.notify_motion(a) }
+    fn key(&self, a: NotifyKeyArgs) { self.notify_key(a) }
+}
```
`crates/rbserver/src/wmglue.rs`: `AutoShell` and `crates/rbserver/src/imeglue.rs` `LogKeyboard` are then unused (kept for the bring-up stages if `--no-shell`: `ShellBridge::connect` on an address that does not exist is a working no-op bridge).

Runtime requirements of the root: the session bus socket and `DBUS_SESSION_BUS_ADDRESS` (bind-mount `$XDG_RUNTIME_DIR/bus`), read-write `~/.local/share/applications` and the icons directory
(bind mounts; set `host_icons_dir` when the path differs), and the input socket's directory.

## 7. Trust and security

* The session bus is the user's. Only rbserver (and the shell) get the socket inside the sandbox; **Android apps never see it**. Inside rbserver:
* `verify_sender` (default on): signals from the notification server and the shell's keyboard, and every call to `com.rubisco.Android.{Ime,Prompt}`, are accepted only when
  `sender` is the unique name that currently owns `org.freedesktop.Notifications` / `com.rubisco.Shell` (as the bus daemon stamped it; tracked by name watchers). Another process of the
  user can neither type, nor answer a permission prompt, nor click a notification. (An attacker who owns those names first is the shell, as far as D-Bus can tell.)
* `com.rubisco.Android.Apps` is not sender-checked: launching and closing apps and rotating are what any desktop entry the user can click does. Names are validated (`[A-Za-z0-9._]`).
* The input socket is 0600 with `SO_PEERCRED` uid check.
* `rbam --via binder` asks the kernel's uid of the caller to be 2000 / 1000 / 0 (rbserver's `startActivity` checks callers as for `adb shell am`); from the desktop use D-Bus.

## 8. Tests (`cargo test -p rbshell`: 21 unit + 8 `dbus_bus` + 18 `bridge` + 8 `device` + 7 `statusbar` + 2 `system_apks`; `cargo test -p rbserver --lib devicehost`: 5)

Run them **on the host**: the rootless VM runner has no `dbus-daemon`, so the bus tests *skip* there (with a message on stderr):
`CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell` (also runs the dbus-send / busctl / python-dbus oracles, which need those tools). They also pass in the VM when it is given a daemon and
the fixtures: `RBVM_ADD="/usr/bin/dbus-daemon $PWD/crates/rbapk/tests/fixtures" RB_SHELL_BUS_IN_VM=1 cargo test -p rbshell` (`RB_` so the rig forwards it). Stable over repeated runs both ways. Every bus is a private
`dbus-daemon --nofork` in a temp directory (own config, own socket; the user's bus is never read or written: tests pass the address explicitly and the daemon is started with `DBUS_SESSION_BUS_ADDRESS` removed;
`rbshell` itself reads that variable only when `ShellConfig::bus_address` is `None`). A **fake shell** (tests/common) is a second `Bus` that owns `com.rubisco.Shell` and
`org.freedesktop.Notifications`, serves the Keyboard / Privacy / Display / Prompt / Notifications objects (recording every call, allocating notification ids, replacing on `replaces_id`) and emits the shell's signals.

* `src/*` unit tests: marshalling goldens + fuzz, message framing, JSON / base64 / PNG (CRC, inflate) / bitmap conversion, PNG decode round trip, input frames (golden key frame, hostile frames, fuzz), action keys, `purposeOf`.
* `tests/dbus_bus.rs` (8): section 1.
* `tests/statusbar.rs` (7): every `StatusBarHost` effect becomes the documented call on the fake shell (panels, flags with dedupe, icons, IME status, nav mode, toasts, ambient display), SystemUI-to-server calls send nothing, state (not events) is sent again to a restarted shell, screen requests, power actions to a `PowerActions` backend (safe mode refused), a missing shell blocks nothing and a late one gets the state.
* `tests/device.rs` (8): `Logind` / `Timedate` / `SystemDevice` against FAKE `org.freedesktop.login1` / `timedate1` objects on a private bus (never the real system bus; the address is always explicit): `Reboot(false)` / `PowerOff(false)`, refused reboot reasons never reach logind, `SetTime` in absolute microseconds, NTP refusal text, `SetTimezone` validation, an absent bus is a quick error, logind missing on a live bus.
* `rbserver::devicehost` unit tests (5): the environment names, the screen policy filter, the mapping of every `DeviceHost` call onto recording fakes.
* `tests/system_apks.rs` (2): the label / launcher / icon pipeline over the 123 real Android 16 system APKs of `android/rootfs` (skipped when absent); and a dump of composed icons for inspection (`RBSHELL_ICON_DIR`).
* `tests/bridge.rs` (16): app entry + icon from a real APK (label, `Exec`, PNG signature, file named by the package), no-launcher app, toplevel table and events, orientation / immersive hints and their clearing and
  re-sending; `DesktopSync` (added / replaced / removed, `sync_all` cleanup, foreign entries untouched); the **notification round trip** (Notify args and JSON, update by `replaces_id`, click, action, **reply**, dismissal, an
  impostor ignored, `CloseNotification`, shell restart re-posts, a failing / absent shell never blocks the sink, toasts); the **keyboard** (show -> inset -> `ime_window_visible`, commit of real Unicode and every editor call through the exported object,
  wrong app / bad args refused, `GetSurroundingText` round trip, Hidden, hide, layout change, shell restart, impostor denied) and a smoke against the real `ImeSvc`; **prompts** (permissions with decisions, install, uninstall, VPN, dismissal,
  re-sent after a shell restart, `Cancel`, impostor denied); **privacy** (change, 200 ms-style renewal, empty once, re-sent to a new shell, cleared at shutdown) and the AppOps mapping; **bus drop** (the daemon is killed and restarted: every kind of state comes back); the **input
  socket** (touch, key, rotation, handshake, refusals, stale socket, stop hangs up); `rbam` over D-Bus (`--via dbus`, `auto`, validation) and over binder (the exact `startActivity` / `forceStopPackage` transactions against a mock servicemanager); the bridge is `Arc<dyn>` of all six seams.

## 9. Deliberately different

* App id prefix and `Exec` keep the Waydroid spelling (section 5.5): the cheapest path, and reversible by configuration.
* Notifications go through the freedesktop server like the Python bridge did (not a new interface), including its limits; the reply and click paths run through the notification service's own
  binder interface (`INotificationShell`), so permission checks, `PendingIntent` sending and AUTO_CANCEL stay in one place.
* Text uses the exported `com.rubisco.Android.Ime` (shell -> us calls), not the `Hidden`/`Inset` signal style, because it needs an answer (delivered / not) and lets the shell tell by the name's owner
  whether the bridge exists.
* Windows are not on D-Bus at all (Wayland toplevels, fed by `ShellBridge::toplevels`).
* No `Waydroid` sizing window, no `rbandroid-idle` freezing (the container is gone), no VPN daemon (`rbnet` does it in process), no location bridge (left out as asked).

## 10. UNVERIFIED

* **Nothing ran against the real shell.** The Dart `dbus` package's behaviour is inferred from `keyboard_bridge.dart`, `notifications.dart`, `android_privacy.dart`, `display_bridge.dart` and the Python bridges: names, paths, signatures and argument
  order are copied from them; the fake shell implements the same reading.
* How the shell treats a repeated `Notify` with `replaces_id` while a card is expanded or being swiped; the 25 s privacy lease against our 10 s renewal (copied from `rbandroid-imed`).
* `Inset` semantics when the shell shows the keyboard for a view it did not ask for; the bridge ignores an `Inset > 0` unless it asked.
* Whether the shell moves focus to an Android window early enough for `ShowForApp(app_id, ...)` to find the view as focused (the old flow had the same race).
* The icon pipeline against many real APKs (only fixtures here); adaptive-icon composition; locale resolution of labels (uses `LANG`).
* `rbam --via binder` from a real uid 2000 process in the sandbox; `TaskService::start_activity_as_shell` as the launch path (the binder wire is the one of `rbtest am launch`, verified in bring-up stage 6).
* Host DNS / SELinux for the bind-mounted bus socket; `SO_PEERCRED` across a user namespace (uids may be mapped).
* Android's `onToastShown` timing for toasts shown as notification cards.

* **`StatusBar` / `Screen` objects do not exist in the shell** (5.7): the calls go nowhere until the Dart worker serves them. The flag bit values in 5.7 are `StatusBarManager`'s as remembered, not diffed against the framework jar here.
* **logind / timedated from rbserver's own user**: the image's polkit rule covers an active local `wheel` session; rbserver runs as the Android root (uid 1000 in a mount namespace), which polkit may not see as active or in `wheel`: a refusal is logged ("refused or failed") and nothing happens. The system bus socket must also be bind-mounted into the root. Never run against the real logind or timedated.
* `SetTime` while NTP is on is refused by timedated (so Android's `setTime` is a no-op on a phone with automatic time: usually what is wanted); the zone is applied without a restart of anything that cached it.
* The screen forwarding policy (`wake` default): untested against a real shell and a real Android power core timeout; `full` could blank the phone under a native app.

## 11. Diffs wanted elsewhere (items 1-5 APPLIED: see docs/SYSTEM.md section 7 and STATUS.md)

1. `crates/rbserver`: section 6 (Cargo dependency, system.rs, inputglue.rs).
2. `rbsvc-pm`: `ShellPrompt` has no way to say "this session was abandoned / the uninstall token expired": add `fn cancel_user_confirmation(&self, session_id: i32)` (default no-op) called from `expire_sessions` / `abandon`, so the dialog closes
   (`PromptBridge::cancel_install` exists to receive it).
3. `rbsvc-perm`: no event when an op starts / finishes running; the bridge polls `getPackagesForOps` every 2 s. An `ActiveOpsObserver` trait called from `AppOpsService::start_op/finish_op` would let the composition call `ShellBridge::privacy_changed()` and use a longer poll.
4. `rbnet` / `rbsvc-net` (when wired): `Effect::RequestVpnConsent{package,user}` -> `ShellBridge::request_vpn_consent`; the answer sink (`VpnConsentSink`) is `ConnectivityService::vpn_consent_result`.
5. `rbifaces` regeneration (the lead's v2 backlog) breaks `rbsvc-window` until its adapter is updated: `rbshell` depends on `rbsvc-window` for the `ShellHost` trait only; a tiny `rbsvc-shell-traits` crate holding the six seam traits would remove
   that coupling (every adapter would re-export it).
6. `rbsvc-notify`: `ShellSink::posted` could hand icon bytes directly (today the bridge asks `getNotification(key)` once per distinct icon).
