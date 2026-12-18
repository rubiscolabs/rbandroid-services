# Status

Last reviewed 2026-12-18. The long, dated development log that used to be here was archived and is in git history.

## What works

- **Boot**: the real Android 16 zygote and userland start under `rbinit` with no `system_server`. Boot stages 1 to 8 pass in the
  test VM and in the native sandbox (see [docs/RUNNING.md](docs/RUNNING.md)).
- **Services**: permissions, packages and installs, activities and tasks, windows and displays, input, notifications, the
  keyboard, networking and VPN, clipboard and the many small system services are implemented as Rust cores with binder faces.
  Every other service name answers through a logging catch-all.
- **Apps**: system apps (Settings, Clock) and third-party apps such as F-Droid, Aurora Store, YouTube and Flutter apps
  install and run, with the host GPU in the native sandbox. Windows appear as Wayland windows with title bars, resizing and
  picture-in-picture.
- **Integration**: shell bridge (dialogs, keyboard, status bar, app grid), system padding for notches and gesture bars,
  autofill and password managers, desktop bridges (clipboard, open with, files, media sessions), fingerprint prompts.
- **Hardware**: audio, sensors, vibration, location and hardware video decode (OnePlus 6T and Pixel 9a). See
  [docs/DEVICES.md](docs/DEVICES.md).
- **Phones**: the OnePlus 6T and the Pixel 9a run this stack as the Android runtime of Rubisco OS (the `rbandroid-ng` directory of
  the `rubisco-os` repository).

## Compared with real Android (oracle run of 2026-12-16)

| Check | Real Android | This stack |
|---|---|---|
| App probes passing | 2302 of 2302 | 2286 of 2292 |
| Binder calls handled / answered neutrally / unsupported | | 2982 / 662 / 0 |
| CTS Notification | 187 pass | 187 pass |
| CTS View | 141 pass | 137 pass |
| CTS OS | 378 pass | 370 pass |
| CTS Content | 572 pass | 554 pass |
| CTS Permission | 58 pass | 49 pass |
| CTS App | 94 pass | 75 pass |
| CTS Display | 45 pass | 14 pass |

These numbers are a snapshot. `tools/oracle/run-all.sh` regenerates them.

## Known gaps

- **Google sign-in**: Google's real Play services are the chosen approach and run in development, but apps that require a certified device or a
  strong Play Integrity verdict will refuse it (no hardware-backed attestation). See [docs/GOOGLE.md](docs/GOOGLE.md).
- **Camera**: works for in-app cameras (camera2 / CameraX): JPEG stills and 30 fps preview from the host's libcamera, through the image's `cameraserver` and emulator HAL (`tools/android/camera-shim`, rubisco-os `rbandroid-ng/camera/README.md`). Open: a camera app for `ACTION_IMAGE_CAPTURE`, video, torch, autofocus.
- **32-bit apps**: the Android 16 image is 64-bit only.
- **AV1 hardware decode**: not available; AV1 uses software decoding.
- **Not implemented**: geofences and geocoding, Google Pay, in-app billing and Cast.
- **Absent on purpose**: a lock screen, work profiles and multiple users (Rubisco has one user and the shell owns the rest).
- **Display CTS**: many display and multi-window cases still differ from Android.
- **Aurora Store** app details fail for every app, in every Google mode, with Aurora's current client against Google's current API (an upstream problem, not a Rubisco one).

## Where the details are

Each crate's module docs and README describe what it does and where it differs from Android on purpose. For how to find the next
gap, see [docs/EXTENDING.md](docs/EXTENDING.md).
