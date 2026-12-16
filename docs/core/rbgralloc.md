# rbgralloc: the graphics buffer HAL pair of Rubisco (Android 16 QPR2)

`crates/rbgralloc` replaces the vendor gralloc for **unmodified apps**: the app's real `libui` (`GraphicBufferAllocator` ->
`Gralloc5.cpp`) allocates and maps its `GraphicBuffer`s through two pieces that this crate provides:

| piece | what | where |
|---|---|---|
| **allocator** | AIDL service `android.hardware.graphics.allocator.IAllocator/default` (interface **V2**), Rust over `rbbinder` | `src/{service,alloc,backing,wire}.rs`, binary `rbgralloc-hal` |
| **mapper** | stable-C `AIMapper` v5 library `mapper.rubisco.so` (`AIMapper_loadIMapper`), `no_std` Rust cdylib for bionic, 23-25 KB, needs only `libc.so` | `mapper/` (own `[workspace]`) |
| **shared core** | formats and layouts, `rubisco_gralloc_handle_v1`, the metadata page, the standard metadata codecs: pure `no_std`, compiled into both | `src/shared/` (the mapper includes it with `#[path]`) |

The buffer carries `rubisco_gralloc_handle_v1` (`docs/core/rbsf.md` section 6), which `rbsf` parses (`RubiscoGralloc`) and hands to the
compositor as a dmabuf description. Nothing in Android code was modified: libui finds us through the service manager and loads the
library with the loader of the image.

## 1. How libui finds the pair (Gralloc5.cpp, Android 16, read from the checkout)

```
waitForAllocator():  AServiceManager_isDeclared("android.hardware.graphics.allocator.IAllocator/default")   -> VINTF (AIDL)
                     AServiceManager_waitForService(same name) -> IAllocator::getInterfaceVersion() >= 2
loadIMapperLibrary(): IAllocator::getIMapperLibrarySuffix()  = "rubisco"
                     AServiceManager_openDeclaredPassthroughHal("mapper", "rubisco")  [API >= V]
                         = sm->isDeclared("mapper/rubisco")                    -> VINTF **native** HAL, `<name>mapper</name><fqname>@5.0/rubisco</fqname>`
                         + sm->updatableViaApex("mapper/rubisco") (none) + android_load_sphal_library("mapper.rubisco.so")
                     dlsym("AIMapper_loadIMapper"); mapper->version >= AIMAPPER_VERSION_5
```

So **two** declarations are needed (`config/vintf_manifest_rbgralloc.xml`), and `rbsm` currently answers `isDeclared` only for
`format="aidl"` (see "Diffs wanted elsewhere"). The sphal loader finds `/vendor/lib64/hw/mapper.rubisco.so` (verified in the VM: the
app's namespace loads it).

AIDL wire (all hand-written, checked by a real libui client): `getInterfaceVersion` code `0x00ffffff` (= 2), `getInterfaceHash` `0x00fffffe`
(`9499fec09c544e9de5be3c87125721600f8ade66`, the frozen V2 hash), `allocate` 1 (deprecated: UNSUPPORTED), `allocate2` 2, `isSupported` 3,
`getIMapperLibrarySuffix` 4. Errors are `EX_SERVICE_SPECIFIC` with `AllocationError` (`BAD_DESCRIPTOR` 0, `NO_RESOURCES` 1, `UNSUPPORTED` 2).
`BufferDescriptorInfo` = marker, size, `byte[128] name` (cut at the first NUL), width, height, layers, format, usage (long), reservedSize
(long), `additionalOptions` (any option is refused). `AllocationResult` = marker, size, `int stride`, `NativeHandle[]`, each `{ ParcelFileDescriptor[]
(non-null marker 1, comm flag 0, the fd object), int[] ints }`. The service declares VINTF stability. The AIDL sources are copied under `aidl/`.

## 2. The buffer

One memory object per buffer (memfd in the VM, a dma-heap buffer on the phone), planes are `dup`s of one fd:

```
 [ pixel planes, offsets multiple of 64 ... padded to 4096 ][ metadata page (4096) ][ reserved region (BufferDescriptorInfo.reservedSize, rounded to 4096) ]
 0                                                           meta_offset = align_up(max(offset[i]+size[i]), 4096)
```

**Handle** = `rubisco_gralloc_handle_v1` exactly as documented in rbsf (24 ints, numFds = numPlanes): magic `RBGB`, version 1, DRM fourcc, planes,
stride/offset/size per plane, modifier (always linear), pixel stride, HAL pixel format *as requested*, usage lo, flags, 64-bit buffer id. It is
unchanged, **additive extension: the metadata page**, because the v1 ints carry no width/height/layers/name/64-bit usage/mutable metadata and
rbsf insists on exactly 24 ints. A compositor that only wants pixels ignores the page; its position follows from the ints alone. Page layout
(`src/shared/page.rs`, little endian): magic `RBGM`, version 1, page_len, flags, usage (u64), width, height, layers, requested and resolved
PixelFormat, pixel stride, reserved size/offset, name length, allocation size, buffer id; a **seqlock** (`seq`) over the mutable block (dataspace,
blend mode, per-plane crops, SMPTE 2086, CTA 861.3, SMPTE 2094-40/-10 up to 1 KiB each); the name (127 bytes). Metadata set in one process is seen
by every other (IMapper.h: "an extra page of shared memory in the native_handle"); a writer that died inside cannot hang readers (bounded retries, takeover).
memfd buffers are sealed (`F_SEAL_SHRINK|GROW|SEAL`): a client cannot shrink the object under another process.

**Formats** (`src/shared/format.rs`; all linear, no compression, protected refused): RGBA_8888, RGBX_8888, RGB_888, RGB_565, BGRA_8888, RGBA_FP16,
RGBA_1010102, BGRA_1010102, BGRX_1010102, R_8, R_16_UINT, RG_1616_UINT, Y8, Y16, YCBCR_420_888 (flexible: allocated as NV12), YCRCB_420_SP (NV21),
YCBCR_422_SP (NV16), YCBCR_422_I (YUY2), YV12 (Android rule: `ystride = align(w,16)`, `cstride = align(ystride/2,16)`, Y Cr Cb), YCBCR_P010/P210, BLOB
(width bytes, height 1), RAW16/RAW10/RAW12, DEPTH_*/STENCIL_8, HSV_888; IMPLEMENTATION_DEFINED becomes YCBCR_420_888 for camera/encoder usages
without GPU_RENDER_TARGET and RGBX_8888 otherwise (but PIXEL_FORMAT_REQUESTED keeps what the client asked: libui's `validateBufferSize` compares it).
Packed formats: `pixel_stride = align_up(width, 64 / gcd(bpp, 64))` (rows start on 64 bytes, `GraphicBuffer.stride` is an exact pixel count);
max 16384 per side and 1 GiB of pixels (the plane sizes travel as int32). Refused with `UNSUPPORTED`: layerCount != 1, usage bits outside the AIDL
enum (+ libui's removed bits 10 and 13), PROTECTED, `additionalOptions`, RAW_OPAQUE and the formats not listed.

**Metadata** (`src/shared/meta.rs`): a port of `MetadataWriter`/`MetadataReader` of `IMapperMetadataTypes.h`, with the same size-query semantics
(null buffer asks the size; the writer stops at the first item that does not fit). All 23 standard types are gettable: BUFFER_ID, NAME, WIDTH, HEIGHT,
LAYER_COUNT, PIXEL_FORMAT_REQUESTED, PIXEL_FORMAT_FOURCC, PIXEL_FORMAT_MODIFIER, USAGE, ALLOCATION_SIZE (whole object, page included), PROTECTED_CONTENT,
COMPRESSION (NONE), INTERLACED (NONE), CHROMA_SITING, PLANE_LAYOUTS (components with bit offsets, sample increments, strides, sizes, subsampling;
what `lockYCbCr` and `AHardwareBuffer_lockPlanes` read), CROP (one rect per plane, default the whole plane), DATASPACE, BLEND_MODE, SMPTE2086, CTA861_3,
SMPTE2094_40, SMPTE2094_10 (unset = empty value), STRIDE (the `validateBufferSize` check). Settable: CROP, DATASPACE, BLEND_MODE, SMPTE2086, CTA861_3,
SMPTE2094_40/10. Constant ones answer `BAD_VALUE` to a set, read-only ones and unknown types `UNSUPPORTED` (a negative size for a get). The
prose of StandardMetadataType.aidl for PLANE_LAYOUTS omits `heightInSamples`; the header's code (authoritative) writes it, as we do.

**Mapper** (`mapper/src/lib.rs`): `importBuffer` validates the raw handle (version 12, 1-4 fds, 24-64 ints, the contract, all fds one object big enough, the page
magic/version/size, and that the page and the handle describe the same layout), dups the fds and maps the page; the imported handle is
`native_handle { numInts = 28 }`: the 24 contract ints then 4 process-local ints (`RMLL`, the `Local` pointer, a check word); `getTransportSize` answers
`(numFds, 24)` so only the contract travels. `lock` maps the pixels on first use (kept until `freeBuffer`), waits for and **closes** the acquire fence, refuses
usage 0 / non-CPU bits / regions outside the buffer, brackets dma-bufs with `DMA_BUF_IOCTL_SYNC` (a no-op on memfd: probed at import); `unlock` returns -1.
`getReservedRegion` points into the page's reserved area. A registry of imported buffers (one pthread mutex) makes every other call with a foreign or freed
handle answer `BAD_BUFFER`. No allocation in the library: `calloc` blocks, no Rust allocator, no panics reachable (a panic aborts).
The one exported symbol is `AIMapper_loadIMapper`. The struct layout is `static_assert`ed against the real `IMapper.h` for both ABIs (`tools/android/gralloc/check-abi.sh`).

## 3. Build, install, test

```
tools/android/gralloc/build-mapper.sh [x86_64|aarch64|host|all] [OUT]   -> target/rbgralloc-mapper/<arch>/mapper.rubisco.so
tools/android/gralloc/build-hal.sh                                      -> target/rbgralloc-hal/aarch64/rbgralloc-hal   (bionic, for the phone)
tools/android/gralloc/install.sh ROOT [aarch64|x86_64] [--drop-emulator-gralloc]   stage vendor/{lib64/hw,bin/hw,etc/vintf/manifest,etc/init} into a root dir
tools/android/gralloc/check-abi.sh                                      C static_asserts of the layout against the real IMapper.h
tools/android/gralloc/test.sh [cargo test args]                         rbgralloc tests incl. the host-built mapper through its C ABI
tools/android/gralloc/smoke.sh [probe]                                  the real libui of the image against us (VM)
RB_GRALLOC=1 tools/android/boot/run-stage.sh 6                          the whole story: the app's first draw
```

**Toolchains.** `aarch64-linux-android` has its rust-std installed: a plain `cargo build --release --target aarch64-linux-android` with the NDK linker.
`x86_64-linux-android` (the VM image) has none: `build-mapper.sh` uses **`cargo +nightly -Zbuild-std=core,panic_abort` offline** from the installed
`rust-src` component. Nothing is downloaded: the standard library's own crates.io dependencies are taken from the `library/vendor` directory that ships
inside rust-src (source replacement given on the command line), which is why the library pins `libc = "=0.2.189"` (the vendored version). Without that
replacement cargo wants `gimli 0.34.0` from the network. No `rustup target add` was needed. Both targets link with the newest NDK clang (API 31), `panic=abort`,
`opt-level=s`, LTO. The crate defines an `eh_personality` lang item (nightly feature `lang_items`): code of `core` built with landing pads names the
personality routine and an undefined symbol would make bionic's `dlopen` fail (it did, on x86_64, before this was added).

**Install on a device** (`config/`): `/vendor/lib64/hw/mapper.rubisco.so`, `/vendor/bin/hw/rbgralloc-hal`, the VINTF fragment as
`/vendor/etc/vintf/manifest/android.hardware.graphics.rbgralloc.xml`, `config/rbgralloc-hal.rc` (service `vendor.rbgralloc-hal`, user system, group
graphics system), and **remove** the emulator/Waydroid declarations of a second allocator and mapper (`allocator.xml`, `mapper.ranchu.xml`,
`mapper.minigbm.xml`). `install.sh` does exactly that into a directory. In the VM boot nothing is installed by hand: `rbgralloc-sm` (below).

**The VM boot** (`RB_GRALLOC=1 tools/android/boot/run-stage.sh N`): `run-stage.sh` swaps the service manager binary (`RB_SM_BIN`, which rbinit starts with
`--device D --quiet-add`) for `examples/rbgralloc-sm.rs`, which (1) remounts the image's read-only `/vendor` bind rw, copies `mapper.rubisco.so` and the VINTF fragment
into it and remounts ro, (2) becomes the context manager with `isDeclared` answers from the fragment (`rbsm::ServiceManager::with_declared`, plus a reader of the native
entry), (3) starts `rbgralloc-hal` as uid 1000. `rbinit` is untouched. `RB_STAGE_WORK=dir` gives a private data disk so concurrent runs do not share the rw `/data` image.

### Backings and the phone

`Backing` is a trait: `MemfdBacking` (always; the VM), `DmaHeapBacking` (`/dev/dma_heap/system`, `DMA_HEAP_IOCTL_ALLOC`, the phone: a real dma-buf the GPU and
the display engine can import), `AutoBacking` (heap if it opens and allocates, else memfd; `--backing auto|memfd|dma-heap`). **UNVERIFIED on the phone** (no
phone access): the dma-heap path (`DMA_HEAP_IOCTL_ALLOC = 0xC0184800`, `DMA_BUF_IOCTL_SYNC = 0x40086200`), the `rbgralloc-hal` service on bionic aarch64 inside the
Waydroid/LXC binder namespace, SELinux contexts (`hal_graphics_allocator`), and importing our dma-buf into the GPU driver (Adreno 630 via Mesa/freedreno or the
vendor blob).

**Waydroid's minigbm vs this.** Waydroid keeps the LineageOS emulator-style `android.hardware.graphics.allocator-service.minigbm` + `mapper.minigbm.so`, whose
handle is `cros_gralloc_handle` (rbsf can parse it: `CrosGralloc`, layout UNVERIFIED) and whose buffers are GBM bos on the render node. Keeping it needs no work
here. Moving to Rubisco's own contract changes: (a) the allocator + mapper pair above replaces minigbm's (the two cannot both be declared: libui takes the one
`IAllocator/default`); (b) the memory comes from dma-heap instead of `gbm_bo_create`: no GPU-tiled/compressed formats (modifier always LINEAR), the
compositor imports `fd + stride + offset + fourcc + modifier` from the handle with no knowledge of minigbm; (c) the Android GPU stack (Mesa `libEGL`/Vulkan of
the container) must import dma-bufs it did not allocate itself (`EGL_EXT_image_dma_buf_import`), which hardware GLES clients (not Rubisco's software path) need and is
UNVERIFIED; (d) CPU access is mmap of the dma-buf with `DMA_BUF_IOCTL_SYNC` (done in the mapper).

## 4. Tests

* **Unit** (`cargo test -p rbgralloc --lib`, 49): layout/stride/size math of every format, the v1 ints against hand-written golden ints and rbsf's `make_ints`,
  hostile-handle fuzzing (every int mutated), the metadata page (golden bytes, concurrent seqlock readers/writers, a dead writer), the metadata encoders against
  **golden vectors from an independent Python re-implementation of `IMapperMetadataTypes.h`** (`tests/gen_golden.py` -> `src/golden.rs`), the C++ writer's
  size-query semantics, set/get round trips and every refusal, the AIDL wire (descriptor/result golden layout, hostile parcels), the allocator (every format allocates,
  planes dup one object, ids unique, refusals map to the AIDL errors).
* **Mapper through the C ABI** (`tests/mapper_abi.rs`, 10, `tools/android/gralloc/test.sh`): the host build of the library is `dlopen`ed and driven like libui does
  (the structs re-declared from `IMapper.h`): import/lock/write/unlock/second import sees the pixels, metadata set in one import visible in the other, NV12
  plane-layout -> `android_ycbcr` pointers computed as `Gralloc5Mapper::lock` does, lock/unlock refusals and fence closing, hostile raw handles (every int mutated,
  bad counts, closed fd, another buffer's fd, a pipe), reserved region, list/dump, every supported format, 8 threads hammering the registry.
* **Allocator over the real binder driver** (`tests/binder_e2e.rs`, 7, VM): registered under the libui name, version/hash/suffix, fds crossing the driver and mapped, multi-plane,
  `isSupported`, service-specific errors, hostile transactions, and (with `RB_MAPPER_SO`) allocator -> binder -> mapper library -> pixels.
* **The real libui** (`tools/android/gralloc/smoke.sh probe`): `GrallocProbe.java` under the image's `app_process64`: `HardwareBuffer.create`, a Parcel round trip
  (GraphicBuffer flatten/unflatten + `importBuffer` + `validateBufferSize`), BLOB, protected refused, **`Surface.lockCanvas` -> `unlockCanvasAndPost` -> `ImageReader`** with
  pixels verified (the app's first-draw path), 6-frame buffer cycling, RGB_565, and YUV_420_888 through `ImageWriter` (`lockYCbCr` from our PLANE_LAYOUTS).
* **The consumer** (`tests/rbsf_contract.rs`, 5): a buffer allocated by us, flattened like libgui does, read by rbsf's `GraphicBuffer::read` and parsed by `RubiscoGralloc`:
  sizes, strides, offsets, fourcc, the gralloc id equal to the id in the metadata page, one fd per plane for NV12/NV21/YV12/P010, every format parses.
* **Real libgui -> rbsf with our buffers** (`tools/android/gralloc/smoke.sh sf`, `examples/gralloc_sf_smoke.rs` + `tests/java/SfBufferProbe.java`): a `SurfaceControl` + `Surface.lockCanvas`
  at our SurfaceFlinger server; the compositor `Host` prints every `ImportBuffer` in full and reads a pixel from the imported fd.
* **Stage 6** (`RB_GRALLOC=1 tools/android/boot/run-stage.sh 6`): section 7.

## 5. Findings

* `Gralloc5.cpp` on Android 16 loads the mapper through `AServiceManager_openDeclaredPassthroughHal("mapper", suffix)`: a **native** VINTF declaration `mapper/<suffix>`
  is required in addition to the AIDL allocator one (the emulator image has `mapper.ranchu.xml` / `mapper.minigbm.xml` for exactly this).
* `alignas(max_align_t)` on `AIMapper::version` does not pad the member: `v5` is at offset 8, not 16 (static_asserted against the real header).
* An undefined `rust_eh_personality` in a `no_std` cdylib built with `-Zbuild-std` makes `dlopen` fail on bionic (and on glibc): define the lang item.
* `GraphicBuffer::unflatten` re-imports the buffer in the receiving process and checks WIDTH/HEIGHT/PIXEL_FORMAT_REQUESTED/LAYER_COUNT/STRIDE against the parcel
  header, so the mapper must be able to answer those from the handle (we read them from the metadata page).
* libui allocates lazily and recycles: 6 frames through an `ImageReader(maxImages=2)` allocate exactly one buffer.
* Binder fds of an AIDL `ParcelFileDescriptor` array element are `[1][0][fd object]` (non-null, no comm channel).

## 6. UNVERIFIED / not done

* Everything on the phone (above). aarch64 binaries are built (mapper 23 KB, hal 410 KB) but never run.
* HWUI/GPU rendering with these buffers (no GPU in the VM; the app of stage 6 is software rendered). `EGL_ANDROID_get_native_client_buffer` etc. untested.
* `layerCount > 1`, tiling/compression modifiers, `additionalOptions` (compression levels), protected content, RAW_OPAQUE, DEPTH_24.
* `AHardwareBuffer_lockPlanes`/`lockAndGetInfo` from native code (the Java probe exercises the same mapper paths through `ImageReader`).
* Buffer id: 32 random bits (per service start) + a 32-bit counter; not a cryptographic id.

## 7. Evidence

**Real libgui -> our allocator -> rbsf Host** (`tools/android/gralloc/smoke.sh sf`; SurfaceControl 64x48 RGBX_8888, 3 frames of `Surface.lockCanvas`):

```
rbgralloc-sm: isDeclared(android.hardware.graphics.allocator.IAllocator/default) = true      isDeclared(mapper/rubisco) = true
rbgralloc: allocate2 '[BBQ] gralloc-sf-probe#1#0(BLAST Consumer)0' 64x48 fmt=0x2 usage=0x933 -> stride=64 fds=1 id=0xf0a9d49600000001 (uid 0)
[sf host] ImportBuffer layer 2 buffer 0xba00000001 frame 1: GraphicBuffer 64x48 stride=64 format=2 layers=1 usage=0x933 gb_id=0xba00000001; handle fds=1 ints=24
[sf host]   rubisco_gralloc_handle_v1 -> dmabuf 64x48 fourcc=XB24 modifier=0x0 gralloc_id=0xf0a9d49600000001 protected=false planes=[(0, 0, 256, 12288)]
[sf host]   compositor reads pixel (30,20) of the imported fd: r=0x10 g=0x66 b=0x99 a=0xff          (frames 2 and 3: r=0x20, r=0x30; two buffers cycle)
```

**Stage 6** (`RB_STAGE_WORK=... RB_GRALLOC=1 tools/android/boot/run-stage.sh 6`, 190 s with a cold package scan): `rbgralloc-sm` installs the library and the fragment, rbgralloc-hal
serves; the test Activity (software rendering) starts, rbwm adds the window, rbsf `createSurface`, and in the app process (uid 10096) libui finds us (`isDeclared` x3 true) and
`allocate2 'VRI[HelloActivity]#0(BLAST Consumer)0' 1080x2340 fmt=0x2 usage=0x933 -> stride=1088 fds=1`: **`gralloc-mapper is missing` is gone and the check "app allocates graphic buffers" is `CHECK ok`**
(0 hard failures; the 4 remaining `LIMIT` lines are now caused by something else, below). rbwm then reports `ActivityDrawn` for the window: the app's first draw completed through
`Surface.lockCanvas`/`dequeueBuffer` with our buffer. Then the app dies: `KeyCharacterMap$UnavailableException: Could not load key character map for device -1`
(`PhoneWindow.preparePanel` -> `KeyCharacterMap.load` -> `InputManagerGlobal.getInputDevice`: rbserver's `input` face (`appface.rs`) answers only
`getVelocityTrackerStrategy`, not `registerInputDevicesChangedListener` / `getInputDevice(-1)`), so focus, startInput, touch and key delivery still do not reach the app.
rbsf's Host saw **no** `ImportBuffer` in stage 6: the first frame of a window is a *synchronous* BLAST transaction that the app hands to `IWindowSession.finishDrawing(window, transaction, seq)`
instead of applying it itself; `rbsvc-window` parses it (`pending_tx`) but nothing applies it to rbsf yet (the process also died 10 ms later). The same buffer travelling the other way
(a client applying its own transaction) is the `smoke.sh sf` evidence above.

## 8. Diffs wanted elsewhere (nothing outside the allowed files was edited, except the run-stage.sh options below)

1. **`crates/rbsm/src/vintf.rs`** (`VintfDeclared::add_xml`): read native HALs, so that `--vintf-root` / the future rbsm default answers `isDeclared("mapper/rubisco")` (Android 16 libui needs it):
   ```rust
   // before the `format="aidl"` test:
   if block[..header_end].contains("format=\"native\"") {
       let Some(name) = tag_contents(block, "name").first().map(|s| s.to_string()) else { continue };
       for fq in tag_contents(block, "fqname") {            // "@5.0/rubisco"
           if let Some((_, inst)) = fq.split_once('/') { self.by_interface.entry(name.clone()).or_default().insert(inst.to_string()); }
       }
       continue;
   }
   ```
   (`is_declared("mapper/rubisco")` then works unchanged: it splits at the first `/`.) Until then `examples/support/declared.rs` carries a reader of ours.
2. **`crates/rbinit`**: nothing is required (the launcher `rbgralloc-sm` is a drop-in for `rbsmtrace`). When the HAL pair becomes part of the boot: `rbsmtrace` must read the VINTF set (with the diff above) instead of
   `ServiceManager::new()`, `rbinit` should start `rbgralloc-hal` (uid 1000, `--device /dev/binder`) after rbsm and install `mapper.rubisco.so` into `/vendor/lib64/hw` the way `ensure_apex_info_list` writes into `/apex`
   (remount rw, copy, remount ro).
3. **`crates/rbsvc-window`** (+ `rbserver/sfglue.rs`): apply the `finishDrawing` transaction (it carries the first frame's `GraphicBuffer`) to rbsf: forward it as `setTransactionState` (or feed the parsed `JavaTransaction` through `SurfaceProvider`).
4. **`crates/rbserver`** (`appface.rs`): the `input` face must grow `IInputManager.registerInputDevicesChangedListener` (return the ids, at least the virtual keyboard -1), `getInputDevice(-1)` (an `InputDevice` with `/system/usr/keychars/Virtual.kcm`),
   `getInputDeviceIds`: the next blocker of the stage-6 app.
5. **`docs/core/rbsf.md` section 6**: add that Rubisco's gralloc keeps width/height/name/usage/mutable metadata in a metadata page at `align_up(max(offset+size), 4096)` of the same dmabuf and answers `getTransportSize = (numPlanes, 24)`;
   rbsf does not need to read the page.
6. **`tools/android/boot/run-stage.sh`** (edited, minimal): `RB_GRALLOC=1` (builds the library, swaps `RB_SM_BIN` for `rbgralloc-sm`, adds the HAL binary and the library to the VM) and `RB_STAGE_WORK=dir` (private work dir/data disk).
