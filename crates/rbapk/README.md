# rbapk

Reads Android APKs without any Android code: the input side of the Rust
PackageManagerService. Target platform: Android 16 (API 36); older manifests parse the
same way (the semantics follow `ParsingPackageUtils` / `ParsedActivityUtils` /
`ParsedProviderUtils` of android-16 and `ApkSigningBlockUtils` / `ApkSignatureScheme*Verifier`).
Independent of `rbbinder`. Dependencies: `flate2` (inflate), `sha1`, `sha2`, `p256`, `p384`
(ECDSA verification). RSA is verified with a small built-in Montgomery bignum.

Every parser returns `Err` on malformed input and never panics; allocation is bounded
by the input size (decompression is bounded by a ratio check and the directory size).

## API overview

```rust
let apk = rbapk::Apk::open("app.apk")?;          // or Apk::from_bytes(vec) / from_source(Arc<dyn ReadAt>)
let m = apk.manifest()?;                         // ApkManifest (resolves @bool/@integer refs via resources.arsc)
let cfg = rbapk::Config::phone(480, 36).with_locale("en-US").with_night(false);
let label = apk.app_label(&m, &cfg);             // "@string/app_name" -> text
let icon  = apk.app_icon(&m, &cfg, false);       // "res/mipmap-xxhdpi-v4/ic.png" (or anydpi xml)
let sig   = apk.signatures();                    // SigningInfo
```

| module | what |
|---|---|
| `zip` | `ZipArchive` over a positional `ReadAt` (file or bytes). Central directory is authoritative: stored+deflated, data descriptors, ZIP64, an APK Signing Block between entries and directory. `read` verifies size and CRC-32; `reader` streams. `data_offset` gives the real data position. |
| `axml` | `XmlDocument::parse` (UTF-8/UTF-16 pools, resource map, namespaces, CDATA; style spans ignored) to an `Element` tree; `Attribute { namespace, name, resource_id, raw, value: Value }`. `to_xml()` (textual XML), `dump_tree()` (identical to `aapt2 dump xmltree`), `to_binary(utf8)` (writer, used for round trips and tests). |
| `value` | `Value` (ref / attr / dynamic ref / string / int / hex / bool / float / dimension / fraction / color). `Display` follows aapt2. |
| `arsc` | `ResourceTable`: packages, type specs, dense/sparse/offset16 type chunks, simple/compact/complex (bag) entries, library (dynamic ref) chunks, flagged chunks. `entry(id, &Config)` = `AssetManager2::FindEntry` (match + best match); `resolve`, `resolve_value`, `string`, `file_path`, `variants`, `entries_for`, `find_id("string/x")`, `resource_name`, `all_ids`, `dump`. `ResourceSet` merges several tables (app + framework) by package id. |
| `config` | `Config` = `ResTable_config` (parsed up to the 64-byte layout of API 36: locale+script+variant+numbering system, density, sdk, uiMode night, screen size classes, dp sizes, round, color mode, grammatical gender...) with `matches` and `is_better_than` ported from ResourceTypes.cpp, `Config::phone(..)` builder for a "device" configuration, `qualifiers()` ("en-rUS-night-xxhdpi-v26"). |
| `manifest` | `ApkManifest::parse`/`parse_with(resolver)`: package, versionCode/Major, versionName, sharedUserId, installLocation, compileSdk, splits (`split`, `configForSplit`, `isFeatureSplit`, `isSplitRequired`, `uses-split`), `uses-sdk` (codenames; `min_sdk()`/`target_sdk()` = `computeMin/TargetSdkVersion`), `uses-permission[-sdk-23|-sdk-m]` (maxSdk/minSdk/required[Not]Feature/usesPermissionFlags/purposes; `requested_permissions(sdk)`), `permission[-group|-tree]`, `uses-feature`/`feature-group`, `uses-library`, `uses-native-library`, `uses-static-library`, `uses-sdk-library`, `queries`, `supports-screens`, `compatible-screens`, `instrumentation`, `overlay`, `attribution`, `property`, `protected-broadcast`, `application` (all common attributes typed) with `activity`, `activity-alias`, `receiver`, `service`, `provider` (+ intent filters with actions/categories/data incl. pathAdvancedPattern/pathSuffix/mimeGroup/ssp*, `meta-data`, `property`, `layout`, `grant-uri-permission`, `path-permission`), `profileable`, `processes`. Component names are resolved against the package (`.Foo`, `Foo`), `process_name`, task affinity and permissions inherit like Android, `exported` is resolved per Android 16 (declared value, else "has intent filters" - a warning is recorded when targetSdk >= 31 omits it; providers default to exported only for targetSdk < 17). **Every struct keeps its raw `attributes`** (so attributes added in future Android versions are preserved, queryable with `attr("name")`), unknown child elements are listed in `unknown_elements`, and values stay typed (`Value::Reference(id)` for `@string/..`). |
| `native` | `NativeLibs::scan`: `lib/<abi>/lib*.so` with stored/compressed, data offset, 4 KiB and 16 KiB alignment; `select_abi(device_abis)` (`findSupportedAbi`), `all_stored`, `all_page_aligned`, `all_aligned_16k`. |
| `dex` | `classes*.dex` list in load order with the DEX header (version, counts). `application.has_code` is in the manifest. |
| `sign` | `signatures(&Apk) -> SigningInfo { schemes, signers: Vec<Vec<cert DER>>, verified, errors, notes, results }`. v1 (JAR), v2, v3, v3.1 incl. proof-of-rotation lineage. `signatures_unverified(&Apk)` / `Apk::signatures_unverified()` is the fast certificates-only variant (signing block + `META-INF/*.RSA` only; no hashing, nothing verified, `verified` always false; same certs/lineage as `signatures`; 2 ms vs 6 s on a 216 MB APK in a debug build; use it for trusted system partitions). Helpers: `signer_cert_sha256()`, `signature_chars()` (= `Signature.toCharsString()`), per-scheme `SchemeResult`/`SignerResult` (certs, min/max sdk, lineage, algorithms, recorded content digests). |
| `theme` | `Theme` = `Resources.Theme` over a `ResourceSet` (app table + `framework-res.apk`): `apply_style` (the later wins), `style_chain` (parents, cycle safe), `raw` / `get` (follows `?attr` references through the theme) / `get_bool` / `get_int` / `get_ref` / `color`; `attr::*` (the window attributes the splash screen reads, ids checked against the image's framework by a test), `default_theme(target_sdk)` (`Resources.selectDefaultTheme`). Used by `rbshell::splash` for the starting window. |
| `der`, `crypto` | minimal DER/X.509/PKCS#7 reader; hashes, RSA PKCS#1 v1.5, RSA-PSS, ECDSA P-256/P-384. |

`examples/apkdump.rs` (`cargo run -p rbapk --example apkdump -- APK [--xmltree NAME|--xml NAME|--resources|--sig|--zip|--libs]`)
prints an `aapt2 dump badging` style summary (or the dumps above).

## Signature verification: what is real

Verified (against `apksigner` on every APK in this tree, and against OpenSSL test vectors):

* v2/v3/v3.1: 1 MiB chunked SHA-256/SHA-512 digest of the APK sections (with the
  central-directory-offset patch in the EOCD), compared with the digests in the signed
  data; signature over the signed data with the signer's key: RSA PKCS#1 v1.5 (0x0103,
  0x0104), RSA-PSS (0x0101, 0x0102; unit-tested with OpenSSL vectors, no real APK in this tree
  uses it), ECDSA P-256/P-384 (0x0201, 0x0202); public key == leaf certificate key;
  digest/signature algorithm lists agree; v3 min/max SDK agree; proof-of-rotation chain
  (every level signed by the previous certificate) and "terminal certificate == signer".
* v1: `MANIFEST.MF` entry digests against the actual entry contents, unsigned entries,
  `.SF` digests against `MANIFEST.MF` (whole-manifest, main attributes, per section),
  PKCS#7 `SignedData` (RSA PKCS#1 v1.5 and ECDSA, signed attributes + messageDigest),
  `X-Android-APK-Signed` anti-stripping marker.
* `verified` = at least one scheme present, every scheme present verifies, and the signers of
  different schemes are the same certificates (or related by a rotation lineage).

Not verified (reported in `notes`/`errors`, never silently accepted): DSA signatures
(v1 `.DSA`, v2/v3 algorithm 0x0301) and the verity algorithms (0x0421/0x0423/0x0425)
are parsed and skipped; a signer whose only signatures are such is `verified = false`
(certificates are still extracted). Certificate chains and validity periods are not
evaluated (Android does not either). Source stamps, the v4 `.idsig` file, and the
"v1 required below minSdk 24" policy are not implemented: `verified` does not mean "Android
would install it", only that the signatures present are cryptographically sound.
Note that `apksigner` only verifies the newest sufficient scheme; this crate verifies all
that are present.

## Locale matching

`ResTable_config::match`/`isBetterThan` are ported exactly except the locale data: the
CLDR likely-subtags and parent-locale tables of `LocaleData` are replaced by a small
language -> script table and a region ranking (exact region, then unqualified, then any
other, US English treated like Android treats it). Results agree with Android for the
common cases (en-US vs en-GB vs default, fr-FR vs fr-CA, zh-Hans vs zh-Hant); exotic parent
locale chains (e.g. es-419 as the parent of es-MX) are not modelled.

## Android 16 image (android/rootfs)

All 261 APKs of the extracted image were compared with aapt2/apksigner: manifests
(`dump xmltree`) identical, resources (`dump resources`) equal in ids/names/configs/values,
`dump badging` (package, sdk, permissions, features, libraries, native-code, label, icon)
equal, `apksigner verify` equal (certs and verified schemes). `tests/rootfs.rs` re-checks
parse + label/icon (+ aapt2 when installed) on every APK and skips when the image is absent.
Findings fixed: staged resource ids and several `android` packages in framework-res
(entries of all packages with one id are searched together; `ResTable_staged_alias` maps
staged ids to final ids and variants stored under a staged id are variants of the final one),
grammatical-gender qualifiers (`-feminine`...), native libraries need no `lib` prefix
(android-16 `ApkParsing.cpp`), CESU-8 strings, text nodes in `dump_tree`. Known remaining
differences vs aapt2: it lists the staged-id stub entries of framework-res as resources of
their own (we expose them through the final id), it omits `activity-alias` launchers
(`launcher_activities()` includes aliases), and it adds implied permissions.

## Testing

`cargo test -p rbapk`: 44 unit tests, 28 integration tests (+ 2 that run over `android/rootfs` when present) over checked-in fixtures
(`tests/fixtures`, compiled in with `include_bytes!` because the workspace test runner is a
VM without host files), including APKs generated with `apksigner` (EC P-256/P-384, RSA-4096,
DSA, a v3.1 rotation), byte-mutation/truncation fuzz loops over the manifest, arsc and whole
APKs, and synthetic zip/AXML/arsc builders. Tests that need the bigger APKs of the
rubisco-os tree or the SDK skip silently when those files are absent.

Oracles used while developing (not required to run the tests): `aapt2 dump xmltree`
(binary XML), `aapt2 dump resources` (arsc), `aapt2 dump badging` (manifest summary),
`apksigner verify --print-certs` (signatures), `unzip -Z` (zip directory).
