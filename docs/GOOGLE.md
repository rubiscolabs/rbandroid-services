# Google services

Many Android apps need Google Play services for push notifications, location, maps and sign-in. This page explains what
Rubisco does about that. Nothing from Google is stored in this repository or in the Rubisco OS image source.

## Decision

Rubisco runs Google's own Play services, sandboxed like any other app, as GrapheneOS does:

- `com.google.android.gms` (Google Play services)
- `com.google.android.gsf` (Google Services Framework)
- `com.android.vending` (the Play Store, which also serves the Play Integrity service)

They run as ordinary privileged system apps. Rubisco's own permission service grants the privileged permissions through an
allowlist, so no signature spoofing is needed: the packages are Google's, signed by Google.

The reason is sign-in. Apps such as Claude gate Google sign-in on a Play Integrity verdict that only Google's real services can
produce. The earlier open-source alternative, microG, cannot, so it is no longer the product direction. Accepting this means
Google's services talk to Google.

**Status:** decided and in development on the Pixel 9a, but not yet proven there. See "Limits" below.

## Where Google's files come from

- On the development machine, from the user's own Pixel factory image (or the SDK image) using
  `tools/android/google/extract-pixel-google.py`. It reads the image without changing it and keeps only an allowlist
  (Play services, the Play Store, GSF and their permission files) in `android/work/google-real/` (git-ignored). With the
  `--user-dir` option it writes to the per-user location below directly.
- On a phone, in the per-user directory `~/.local/share/rbandroid-ng/google-real`. It is not part of the OS image, so image
  updates do not remove it, and the image stays free of Google files.

The sandbox looks for the tree in this order and uses the first that has `product/priv-app/PrebuiltGmsCore*/*.apk`:
`$RBNG_GOOGLE_REAL`, the per-user directory, then `google-real` next to the runtime. If none is found it says so in the journal
and runs without Play services.

## How it is turned on

`rbserver --google MODE` selects the behavior (`crates/rbserver/src/google.rs`):

| Mode | Meaning |
|---|---|
| `image` | Scan the image's Google apps as privileged system apps with the image's own permission allowlists. This is the real-Play-services mode. |
| `none` | No Google services; the image's Google apps are hidden. |
| `microg` | The legacy open-source mode. Kept as a developer fallback only and planned for removal. |

On a phone the sandbox script in `rubisco-os/rbandroid-ng/bin/rbandroid-sandbox` selects `image` with `RBNG_GOOGLE=image` (or the
word `image` in `~/.config/rubisco/rbandroid-google`), copies the Google tree into the user's Android data, exempts
Google's apps from the background-start check (as a ROM's idle allowlist does), starts rbserver with the Rubisco device
identity, and uses a separate data directory for the real-Google world so it never shares `/data` with a microG world.

## What Google's services need from rbserver

| Need | Provided by |
|---|---|
| Package queries, signatures, privileged apps | `rbpm` (package manager) and `rbperm` (permissions) |
| Accounts: authenticators, tokens, `addAccountExplicitly` | `accountface.rs`: a real account manager. Privileged system apps may also get auth tokens, as on AOSP. |
| Location: `gps`, `network`, `fused`, `passive` providers | `locationface.rs`, fed by the host's location service (GeoClue), or by `rbtest location set LAT LON` in the test rigs |
| Battery and idle allowlist | `rbmisc` device-idle service |
| Credential Manager ("Sign in with Google") | `rbsvc-autofill`'s `credential` service, which also asks system credential providers |
| Android Keystore | the image's software KeyMint and `keystore2`, started by `rbinit` (set `RB_NO_KEYSTORE=1` to turn off) |
| Sign-in pages | the AOSP WebView in the image |
| Framework libraries Google's location code extends | `com.android.location.provider.jar`, kept by `tools/android/slim-list.py` |

To see what is still missing when Google's services run, start the sandbox with `RBNG_VERBOSE=1`: rbserver then logs every
unimplemented call (`UNIMPLEMENTED <service> (<descriptor>) code=N`), and `tools/android/google/google-needs-report.sh`
summarizes those with permission denials and crashes from the phone's journal.

## Limits

- **Play Integrity.** Strong verdicts need hardware-backed attestation. The Pixel 9a has a Trusty secure environment that the
  sandbox does not use, Android's KeyMint here is the software one, and the bootloader is unlocked. Expect a weaker verdict than
  GrapheneOS gets, possibly none. Apps that require a certified device will refuse this device. That is the backend's rule, not a
  missing piece of the stack. Possible later steps (each a user decision): a Trusty KeyMint proxy, a real remote key
  provisioning client, a locked bootloader with Rubisco's own verified-boot key.
- **Version skew.** Play services from an older factory image can be older than what an app asks for ("requires N but found M").
  A newer Pixel image fixes that.
- Play certification ("Play Protect certified") and SafetyNet are not possible. Nothing claims them: the device identity says
  Rubisco, with an unlocked boot state.
- **Workarounds** when an app refuses: its e-mail or magic-link login, or its website in the Rubisco browser.

## The microG mode (to be removed)

microG was the first approach and still works in the test rigs. It needs signature spoofing (the package manager reports
microG's package as signed by Google's certificate, narrowly: only for a privileged package with the right permission and
signer), a list of Google apps to hide, and pinned microG downloads (`tools/android/google/fetch-microg.sh`). It checks in, receives
push and serves the fused location API, but cannot produce an integrity verdict that backends accept. Once the real mode is
proven, the microG code is removed in one change: the `microg` parts of `google.rs`, the spoofing rule and its certificate in
`rbpm/src/policy.rs`, the microG branch of `rbandroid-sandbox`, and the `RBNG_GOOGLE` switch, leaving `image` as the only
behavior. The platform fixes made along the way stay: the account manager, Credential Manager, software KeyMint and the
background-start exemption.

## Tests

- `tools/android/google/test-google.sh` boots the native rig, checks what the package manager reports, drives the Play services
  screens and a small client app built on Google's own libraries (`build-gmstest.sh`), and writes a report.
- `tools/android/google/test-modes.sh` runs the three modes against one data directory.
- `tools/android/google/test-google-real-lookup.sh` tests where the Google tree is found.
- `tools/android/google/measure-idle.sh` prints the idle memory and CPU cost of Google's processes.
