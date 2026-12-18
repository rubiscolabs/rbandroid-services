# Running on phones, and hardware features

The Rubisco phones (OnePlus 6T, Pixel 9a) are arm64 devices running Rubisco OS on a Linux kernel. Android runs there inside
the same rootless sandbox described in [RUNNING.md](RUNNING.md), as an ordinary user service, with no root and no container
engine. The product side (the service unit, the `rbandroid` command line, launching and closing apps, idle shutdown, data
migration) lives in `rbandroid-ng/` in the `rubisco-os` repository. This repository supplies the programs it runs.

## What ships to a phone

1. **An arm64 Android 16 tree.** `tools/android/extract-arm64.sh` extracts it from the SDK image
   `system-images;android-36.1;google_apis;arm64-v8a` (4 KB pages, matching the phone kernels). The SDK license has to be
   accepted by the user once (`tools/android/fetch-arm64-image.sh` downloads the image). The tree is slimmed to an allowlist
   (`tools/android/slim-list.py`). Google's files are not redistributable, so the repository and the OS image carry only
   the allowlist, not the contents.
2. **aarch64 programs.** `tools/build-aarch64.sh` cross-compiles from an x86_64 laptop into `out/aarch64/`: static musl
   builds of the host-side programs (`rbserver`, `rbinit`, `rbnative`, `rbsm`, ...), bionic builds of the programs that run
   inside Android (`rbgralloc-hal`, `rbaudio-hal`, `mapper.rubisco.so`), the shims, and Mesa (Vulkan/OpenGL drivers).
   `--only rust|android|shims|mesa|tests` builds part of it.
3. **Mesa and the buffer HAL.** Apps draw with Mesa (Turnip on Qualcomm phones) through
   `rbgralloc`, a graphics buffer allocator that hands dmabufs to `rbsf` and on to the Rubisco compositor.

`rbandroid-ng/build.sh` in `rubisco-os` assembles these into the OS image.

## Testing on a phone

The phone belongs to someone, so never test UI on its real screen. Use the `rbdev` test windows described in
`rubisco-os/AGENTS.md`. The scripts in `tools/phone/` are written to be run by the user: they connect over ssh, work only
under `~/rbandroid-ng`, and never touch the screen:

| Script | What it does |
|---|---|
| `preflight.sh` | read-only check of kernel options, namespaces, subuid, GPU access, memory |
| `deploy.sh` | copy binaries and the slim tree to the phone |
| `binder-selftest.sh` | run the binder tests against the phone's own binder driver |
| `start.sh [--gfx software\|vulkan]`, `stop.sh` | start and stop the sandbox as a user unit |
| `fdroid-test.sh` | install F-Droid through our installer and take a test-window picture |
| `logs.sh` | collect logs, memory and kernel messages into a tarball |

Set `PHONE=ip` to choose the device. Boot with `--gfx software` first to separate boot problems from GPU problems.

## Hardware features

How each Android service reaches the real device. The cores are in separate crates so they are testable without hardware;
the device backends are small.

| Feature | How it works |
|---|---|
| Graphics | `rbgralloc` allocates buffers, `rbsf` composes layers, `rbwayland` sends them to the compositor as dmabuf subsurfaces. |
| Video decode | `hwdec/` is a Codec2 service (`rbhwcodec`) that decodes H.264, HEVC, VP8 and VP9 on the phone's hardware decoder through V4L2: Qualcomm Venus on the OnePlus 6T, the Samsung/Google MFC on the Pixel 9a. There is deliberately no silent software fallback: a hardware failure shows up as a loud error. AV1 stays on the software decoder. Build with `hwdec/build.sh`. |
| Audio | The real `audioserver` runs unchanged on top of `rbaudio`, an audio HAL written in Rust. Backends: host PulseAudio/PipeWire, WAV files, or silence. `rbsvc-audio` is the volume and focus side (`AudioManager`). |
| Sensors | `rbsensor` serves Android's `sensorservice` from a helper process (the 6T), Linux IIO devices, `iio-sensor-proxy` on D-Bus, or injected test data. |
| Haptics | `rbhaptics` plays vibration effects on the phone's motor through evdev force feedback, the shell, or `feedbackd`. |
| Fingerprint | `rbbio-bridge` implements the client side of Android's fingerprint HAL interface so the Rubisco shell can offer biometric prompts to apps. |
| Location | A location manager fed by the host's location service (GeoClue). |
| Camera | Works for in-app cameras: Android's real `cameraserver` and the image's emulator camera HAL, fed from the host's libcamera by `rbandroid-camerad` (the camera is opened only while an app has it open, so the Rubisco camera app and Android apps take turns). JPEG stills and 30 fps preview verified; video, torch and autofocus are not. See `tools/android/camera-shim/README.md`. |
| Keystore | The image's software KeyMint and `keystore2` run, so `AndroidKeyStore` works. There is no hardware-backed attestation. |
| Network and VPN | The sandbox gets networking through `pasta`. `rbvpn` can route the rest of Rubisco OS through an Android VPN app. |
| Desktop integration | `rbdesk` and `rbfiles`: clipboard sync, "open with" and share to Linux apps, a document picker onto the home directory, media sessions as MPRIS players, drag and drop. |
| Autofill | Password managers register with `rbautofill` and their suggestions appear in the Rubisco keyboard strip. |

Phone sandbox, desktop windows, system padding, picture-in-picture and window chrome are covered by the shell and
`rbwayland` crate docs.
