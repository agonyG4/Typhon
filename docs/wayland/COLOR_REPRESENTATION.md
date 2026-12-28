# Color representation v1

The default protocol profile supports RGB identity matrix, full range and electrically
premultiplied alpha, matching Typhon's existing composition space. It sends
supported capabilities and done on manager bind, validates object ownership,
rejects unsupported enum combinations and checks the submitted buffer format
at wl_surface.commit, including queued and synchronized commits. Destruction
resets metadata on the next commit. No conversion, reimport or new shader
pass is needed for the supported RGB representation.

The EGL attribute builder now represents BT.601, BT.709 and BT.2020,
full and limited range, and cosited or midpoint chroma sampling, but
these hints are not wired into the active importer or advertised as
supported. EGL hints alone cannot prove correct decoded values. The
current importer targets GL_TEXTURE_2D and excludes external-only modifiers
from the normal renderer tranche. Full YCbCr support requires qualified raw plane imports, synchronization, and
color-representation-aware EGL image cache keys. Do not expose unqualified
combinations.

This protocol is independent of color-management (ICC, primaries, transfer
functions, HDR and tone mapping); the latter remains disabled.

Current boundary: compositor/color_representation.rs gates YCbCr advertisement on the vulkan-yuv build feature, experimental_wayland_yuv_enabled(), and an eligible DMA-BUF format/modifier pair. The following dated stages record isolated or opt-in evidence, not unconditional default support.

## GPU conversion and NVIDIA qualification

The isolated GLES converter in `src/egl_renderer/yuv.rs` imports explicitly
linear NV12/P010 plane views (R8/GR88 or R16/GR32), and converts normalized raw
samples to RGB in one draw. Its matrix, quantization range, and all six H.273
chroma locations are defined in `src/render_backend/yuv.rs`. It preserves
caller GL bindings/state, does not read pixels back or allocate a texture per
draw, and unwinds partially imported plane views. The caller must provide an
appropriately sized non-aliasing target, retain the producer buffer, and
qualify synchronization before using the converter in a live frame.

Hardware probe, RTX 3060 Ti, NVIDIA 620.73.04, GLES 3.2, GBM on renderD128:

- NV12 and P010 linear modifiers report external-only.
- A linear NV12 image composed from separately allocated GBM R8 and GR88
  DMA-BUFs imported successfully as GL_TEXTURE_EXTERNAL_OES.
- For Y=81, Cb=90, Cr=240, limited-range external samples were
  (254,0,0), (255,24,0), (255,10,0) for BT.601, BT.709 and BT.2020.
- With neutral chroma and Y=16, both full and limited EGL range hints returned
  black (full range should return approximately 16/255). The range hint is
  not a reliable representation control on this driver.
- GL_EXT_YUV_target was unavailable. R8 plane image binding to GL_TEXTURE_2D
  failed with GL_INVALID_OPERATION (0x502); importing GR88 returned
  EGL_BAD_MATCH (0x3009). Linear P010 allocation failed in GBM.

Consequently, planar conversion remains an isolated backend, not active in
client buffer admission, DMA-BUF feedback or direct scanout. The color
representation manager remains RGB-only. An alternative import backend
(e.g. a qualified Vulkan raw-plane view path) is needed for this GPU; do not
enable an implicit driver conversion that discards full-range information.

## Vulkan interoperability qualification (RTX 3060 Ti, 620.73.04)

EGL hints are not normative guarantees: the specification permits a nearest
supported approximation (Khronos EGL_EXT_image_dma_buf_import), and issue
https://github.com/KhronosGroup/EGL-Registry/issues/173 documents the missing
capability query. This explains why an accepted hint need not change pixels.

A reproducible standalone Vulkan/GLES probe is in
`tools/perf/typhon-vulkan-yuv-probe.c` with its compute shader
`tools/perf/typhon-vulkan-yuv.comp`. It is not linked into the compositor.

```sh
glslangValidator -V --target-env vulkan1.2 -S comp tools/perf/typhon-vulkan-yuv.comp -o /tmp/typhon-vulkan-yuv.spv
spirv-val --target-env vulkan1.2 /tmp/typhon-vulkan-yuv.spv
cc -Wall -Wextra -Werror tools/perf/typhon-vulkan-yuv-probe.c -o /tmp/typhon-vulkan-yuv-probe $(pkg-config --cflags --libs vulkan gbm libdrm egl glesv2)
/tmp/typhon-vulkan-yuv-probe /tmp/typhon-vulkan-yuv.spv
```

Results:
- Vulkan reports six importable/exportable two-plane modifiers for both
  NV12 and P010 (linear and five NVIDIA block-linear variants), with support
  for mutable views and disjoint planes.
- Real GBM NV12 single-object buffers imported with their original offsets,
  pitches and modifiers. Independent Y and UV Vulkan image views succeeded
  for linear and block-linear modifier 0x0300000000606011.
- Vulkan compute wrote a shared ABGR8888 DMA-BUF, which GLES imported as a
  2D texture. With linear RGB output, GL image binding/framebuffer failed;
  block-linear RGB output worked. Do not hardcode this modifier in production:
  negotiate the intersection of Vulkan storage-image and EGL texture support.
- Ten GPU round-trips passed (five per tested input layout): neutral
  Y=16 / Cb=Cr=128 gave (0,0,0) limited and (16,16,16) full; colored
  Y=81 / Cb=90 / Cr=240 yielded (254,0,0), (255,24,0), (255,10,0)
  for BT.601/709/2020, respectively. These are readback tests, not a performance benchmark.
- P010 GBM allocation was unavailable for both tested modifiers. Vulkan
  advertises P010 but actual P010 import/sampling is not yet qualified.
  For packed 10-bit plane views R10X6/R10X6G10X6, use 1023 rather than
  65535/64 to recover code values; the latter is for GLES R16/RG16.
- The existing GLES synthetic-plane conversion test also passed and the Rust
  test build checked successfully. Vulkan validation layers were not available.

Production integration must be lazy, use the matching DRM render node, keep
the imported source identity and representation in the cache key, support
single-object and disjoint memory bindings, negotiate output modifiers, and
reuse a bounded RGB allocation pool. The synchronization contract must
bridge client acquire fences, Vulkan ownership transitions, Vulkan sync-file
export, EGL native-fence wait, and GLES completion before output reuse.
The probe uses a CPU upload solely to seed known fixture pixels, queue-idle
for qualification, and readback solely to assert the result; none of these
belong on the live frame path. One GPU conversion writes an intermediate RGB
image: the shared output needs no CPU copy, but the conversion is not free.

Keep YUV protocol capability and DMA-BUF feedback unchanged until full
production qualification, including P010, disjoint buffers, nonuniform chroma,
failure recovery, synchronization and measured render overhead.

## Experimental Rust backend

Build with `cargo check --offline --features vulkan-yuv` to include the
optional ash backend. The default build neither links the optional backend nor
creates a Vulkan device. The shader source is tools/perf/typhon-vulkan-yuv.comp;
its validated SPIR-V is resources/shaders/yuv420.comp.spv (regenerate with
glslangValidator -V --target-env vulkan1.2 -S comp).

The auxiliary backend matches DRM major/minor, requires DMA-BUF and sync-file
interop, validates modifiers before import, caches up to 32 imported images,
and tracks at most four submitted jobs. A GBM output pool reuses at most
three RGB buffers with a 128 MiB allocation budget. Explicit lease tokens
prevent reuse before consumer release. Completion polling does not block;
queue waits are limited to teardown and hardware fixture setup. The optional
renderer bridge selects the EGL render node and common explicit RGB modifiers,
imports the RGB view, queues a GPU-side EGL wait, exports a GLES release fence,
and retains the source completion fence for producer retirement.

This is an experimental entrypoint, not yet selected by live Wayland surface
admission. Single-object explicit-modifier inputs only; disjoint memory
bindings, client release callback integration, P010 hardware qualification,
modifier fallback and full pixel/fence performance validation remain required.
A failed submission must not be treated as an immediately reusable output.
The Rust hardware test exercises source import, sync-file submission and
output lease reuse; the standalone C probe is still the pixel-readback
qualification fixture.


## Independent-producer qualification

The qualification-only Cargo feature `vulkan-yuv-qualification` exports
multi-planar fixtures from a Vulkan producer and independently imports them
into the consumer; it also supplies real hardware wire and renderer tests.
The producer fills the source before exporting it. The renderer test checks
the actual EGL texture pixels, reuse of the same RGB slot and the returned
consumer fence.

On NVIDIA 620.73.04, linear NV12 returned the correct full-range neutral
pixel (16,16,16,255) and limited-range black (0,0,0,255) through the renderer
bridge, reusing a single 64 KiB output allocation. Independent linear P010
also produced the expected neutral/black pixels in the focused GPU readback
probe. Block-linear independent imports returned a green cast for both
formats despite successful Vulkan calls. The old same-image compute probe
does not demonstrate independent producer/consumer correctness.

The optional live path is restricted to linear NV12 and still requires
TYPHON_EXPERIMENTAL_VULKAN_YUV=1; no YCbCr coefficient-range combinations are
advertised. The block-linear regression test remains separate and ignored
by the ordinary test suite; run it explicitly during GPU qualification.
P010 is not admitted in the live path. Full qualification needs a correct
cross-import tiled layout, nonuniform chroma, multiple sizes, producer and
consumer fences, and real frame-time/VRAM measurements.


## NVIDIA tiled import layout workaround

Independent NV12/P010 64x64 producer exports with modifier
0x0300000000606011 have chroma offset 65536. On NVIDIA 620.73.04 the
explicit-layout path reports memory requirements of only 6144/12288 bytes
respectively, despite reporting the correct plane offsets. Changing the
import allocation size does not fix the pixels. The single-modifier list
path reports 131072 bytes and produces the correct neutral pixels.
Linear NV12 needs its explicit pitch (128 versus the list-selected 64);
using the modifier list unconditionally would misinterpret that buffer.

Use the native modifier-list layout only for NVIDIA tiled YUV inputs.
Verify all returned memory-plane offsets, row pitches and plane extents
against the producer and memory requirements before binding; reject any
mismatch. Keep explicit import for linear and other formats. Four focused
GPU readbacks (NV12/P010, linear/tiled) passed with the updated code.
Do not lift experimental admission restrictions yet: the NVIDIA forum
report also describes a separate import-order/address-space-dependent
failure at 1080p/1440p with multiple live images on both layout paths:
https://forums.developer.nvidia.com/t/vulkan-some-nv12-dma-bufs-imported-as-two-plane-images-read-back-wrong-615-78-08/387942
A sustained multi-buffer workload and a split-plane import alternative
remain necessary before broad production qualification.


## Submission resource recycling

Each conversion slot owns one command pool/buffer, one descriptor pool/set,
two temporary-import binary wait semaphores, one exportable binary signal
semaphore and one fence. Slots are allocated lazily (at most four live
submissions) and recycled only after successful SYNC_FD export and a signaled
submission fence. Temporary wait payloads are consumed by the submitted wait;
SYNC_FD export consumes the signal payload. Recording/import/export failures
destroy rather than recycle the affected slot. Command pool and fence reset
occur only when taking a completed slot; descriptor writes use stack arrays.

Focused multi-buffer stress comparison on RTX 3060 Ti / 620.73.04, eight source
DMA-BUFs, three RGB slots, 64 conversions per configuration, 1080p and 1440p:
512/512 neutral-pixel checks passed before and after. Each configuration
allocated three submission slots and reused them 61 times (488 reuses total).
Median CPU submission time across individual configurations changed from
1267–2726 us to 38–60 us. P95 after recycling was 862–1679 us, including
cold imports. These are synthetic CPU submission timings, not GPU execution
time, playback frame latency, or a whole-compositor benchmark. RGB output
allocation remains 24 MiB / 42.19 MiB for the respective sizes. The default
renderer path and experimental admission gates are unchanged.


## Continuous 60 Hz conversion qualification

RTX 3060 Ti, NVIDIA 620.73.04, live desktop. A separate optimized Rust
qualification harness used the current conversion backend with temporary
Vulkan timestamp instrumentation (no instrumentation in the live build),
eight independently exported block-linear input DMA-BUFs, varying neutral
and colored values, 24 warm-up frames, a persistent EGL consumer that
blits each converted RGB image into a same-size target, and native
acquire/release sync-files. The benchmark polls completion for measurement;
the renderer does not perform this CPU wait. Center pixels were sampled
every 15 frames. GPU timings are timestamps around the compute dispatch;
end-to-end wall timings include conversion, interop, blit, and completion.
No video decoding or presentation at KMS/vblank was measured.

| Input | CPU submit p50/p95 (us) | GPU p50/p95 (ms) | Completion p95 (ms) | Desktop GPU mean | RGB pool MiB |
|---|---:|---:|---:|---:|---:|
| NV12 1080p | 87.1/129.5 | 2.66/3.47 | 4.21 | 24.3% | 8 |
| P010 1080p | 84.2/122.6 | 5.31/6.69 | 7.12 | 38.9% | 16 |
| NV12 1440p | 83.2/130.2 | 4.73/5.67 | 6.09 | 38.4% | 28.125 |
| P010 1440p | 85.1/130.3 | 9.48/10.94 | 11.32 | 68.2% | 28.125 |

720 measured frames, zero missed 16.667 ms scheduled deadlines,
48/48 sampled pixels correct. Whole-device NVML baseline was 12.1% GPU
and 842.4 MiB VRAM (includes desktop and benchmark producer context);
phase means were 887.1/886.6/915.4/925.6 MiB. Baseline and phase sample
windows were short and desktop load varied; do not attribute their
differences solely to the conversion backend.

Extended worst-case run, P010 block-linear 1440p, 600 measured frames:
40/40 pixel checks correct, five missed deadlines (0.83%); GPU p50/p95/max
10.34/12.01/18.90 ms, completion p95/max 12.55/19.98 ms, CPU submit
p50/p95 138/204 us, observed 59.92 frames/s. The compute shader rather
than the CPU submission pool is now the primary performance bottleneck.
Do not enable P010 or broader production negotiation until GPU cost and
tail latency are reduced and the complete compositor path is qualified.

Post-pool library regression tests: 3/3 passed. The previous integrated
renderer regression run was interrupted before reporting a result.
The benchmark used a standalone persistent GLES consumer, not the
live Wayland application's render/presentation path.


## GPU chroma sampling and tiled dispatch

The Vulkan shader now specializes hardware chroma filtering only when the
actual chroma plane view format advertises SAMPLED_IMAGE_FILTER_LINEAR for
the imported DRM modifier. The capability is cached on the imported image.
The linear sampler uses normalized texel-center coordinates and
clamp-to-edge. The hardware specialization processes 2x2 output pixels per
invocation (16x16 pixels per workgroup), sharing conversion constants and
using fused multiply-adds. The manual fallback retains the 8x8 dispatch
and explicit four-sample chroma interpolation. RGB surfaces are unaffected.
The shader default specialization is manual, preserving the standalone C
probe's dispatch contract.

RTX 3060 Ti / 620.73.04, same standalone 60 Hz benchmark:
GPU dispatch p50 for NV12 1080p 2.55 ms, P010 1080p 4.22 ms,
NV12 1440p 4.52 ms, P010 1440p 7.62 ms (previous 2.66/5.31/4.73/9.48 ms).
The P010 1440p extended 600-frame test measured GPU p50/p95/max
7.54/9.98/10.81 ms; completion p95/max 10.43/11.25 ms, no missed scheduled
deadlines, and all 40 sampled pixels correct. Previously five deadlines
were missed and completion max reached 19.98 ms. Desktop load varies;
the timings describe synthetic conversion and EGL consumption, not
actual video decode or KMS presentation.

Independent temporary patterned qualification harness, 70x66 pixels
(partial workgroups), NV12/P010, linear/block-linear, six chroma locations,
three matrices and both ranges: 144 combinations per shader specialization,
665280 pixels each, no errors above tolerance and maximum channel deviation
one 8-bit level against the CPU reference. Both specializations passed.
SPIR-V validation and feature-enabled library check passed. Broad production
admission remains unchanged. The patterned and paced benchmark harnesses
were temporary; the existing integrated renderer tests remain in-tree.


## Hybrid EGL / Vulkan and DRM color-state review

KWin reference: KDE/kwin commit ace720be3b7663006c59c46e7c03e10cc86d1d8e,
src/opengl/egldisplay.cpp, src/scene/opengl/texture.cpp,
src/scene/itemrenderer_opengl.cpp and src/backends/drm/drm_pipeline.cpp.
Its external-texture path supplies matrix/range hints to EGL, while the
DRM path programs COLOR_ENCODING and COLOR_RANGE when supported.

Read-only drm_info on NVIDIA 620.73.04: primary plane 65 and overlay 202
advertise NV12/P010, but neither has COLOR_ENCODING or COLOR_RANGE.
AtomicPlaneProperties now retains exact named enum values, and AtomicRequest
has transactional YUV matrix/range and RGB-full-range assignment helpers.
Do not admit YUV scanout solely on advertised fourcc support; chroma siting,
color pipeline and the same TEST_ONLY/real transaction state must also match.
The helpers are not wired into live scanout yet.

Independent external-EGL patterned qualification (70x66, both NV12/P010,
linear/block-linear, four EGL-expressible chroma locations, three matrices,
two ranges): 8/96 cases passed a two-level per-channel tolerance.
NV12 Type1 limited passed all three matrices on both modifiers, max error 1.
P010 Type1 BT601 limited passed both modifiers, max error 2; other P010
cases and full-range or non-centered chroma cannot be assumed accurate.
The temporary hardware qualification harness is not an in-tree benchmark.

The experimental direct EGL path is deliberately limited to NV12 linear,
Type1 limited, RTX 3060 Ti/620.73.04, native-scale legacy composition
without effect/lifecycle/capture consumers. Both the existing Vulkan opt-in
and TYPHON_EXPERIMENTAL_EGL_YUV=1 are required. A separate external sampler
program samples the original EGLImage directly; ordinary RGB textures remain
GL_TEXTURE_2D and their state cache is invalidated after program switches.
Imports are keyed by buffer/layout and conversion metadata, retained with
weak buffer identity, bounded to 32 entries with inactive LRU eviction.
Acquire fences are waited on GPU; one GLES completion fence is installed
on all active source DMA-BUFs before returning to the transaction scheduler.
A fence export/import failure synchronously completes GL work. Unsupported
frames or failed imports use the existing experimental Vulkan path where
it is qualified. No YUV protocol capability advertisement was broadened.

Review limitations: full KMS YUV integration requires a driver exposing
the color properties and real TEST_ONLY validation; the Vulkan fallback
has a three-slot output pool and does not yet admit every format/modifier;
the direct path is not qualified for scaling, effect replay or animation.
Integrated mixed RGB/NV12 region and legacy rendering test passed before
the final cache refinement. Additional rotating-buffer and range-rejection
regressions were added. Production activation remains blocked.


## Runtime qualification and bounded multi-video storage

The external EGL path now checks actual synthetic pixels rather than
matching a GPU model or driver-version string. A fallible Vulkan producer
exports independently owned two-plane DMA-BUFs, with varying luma/chroma,
below-black/above-white samples, and nonzero P010 low bits. A non-shared
EGL context draws and reads synthetic 70x66 and 128x96 targets, comparing
every RGBA8 channel against the CPU reference with tolerance 2. Results
are cached per conversion and DRM modifier for the renderer lifetime,
including negative results, with a 12-key bound. This is an opt-in cold
qualification step, not a per-frame CPU readback. The compositor's
original context is restored before normal drawing.

Vulkan RGB pool and submission caps are now 16 (previously 3/4), with
the same 128 MiB resident output budget. Idle, fence-complete mismatched
storage is reclaimed on pressure rather than eagerly on every size
change. Actual exporter allocation size is checked as well as logical
bytes. A real-device test held eight output leases concurrently, then
reused the existing eight allocations after completion; all four Vulkan
regression tests passed. Cached conversions distinguish content commit
sequence and color metadata from scene geometry generation. Direct EGL
read-completion failures retain source handles until GL is complete.

The small synthetic probe alone is not sufficient to advertise all YUV
formats to Wayland clients. Keep production admission and both existing
experimental gates unchanged; the probe currently admits only the
previously restricted native-scale linear NV12 direct path. Cold probe
latency, unsupported effects/lifecycle consumers, broader fallback
qualification and actual application playback remain to be addressed.


## External EGL effect replay

The qualified external sampler now has a dedicated capture-vertex
specialization alongside the ordinary scene program. Both use the same
fragment opacity, intrinsic alpha, corner and shadow semantics. Replay
sets the capture domain, output dimensions and framebuffer origin and
restores the original RGB capture program after the external draw.
Uniform locations are cached. Only native-resolution capture targets
in both optimized and exact effect plans are eligible; scaled captures,
window previews and lifecycle animations still use the existing RGB
fallback. No new protocol formats or default activation are introduced.

Real NVIDIA regression: the mixed RGB/NV12 scene and cropped replay at
combined presentation/intrinsic opacity passed with at most two 8-bit
levels of difference from the RGB reference. The initial scene regression
suite passed 47/48 tests; the remaining alpha-preview assertion assumed
128 for half opacity, while the normalized GPU target returned 127.
The assertion now accepts one level of intermediate quantization while
requiring exact premultiplication and channel isolation, exact endpoints,
and matching GPU/SHM captures.


## Decoder-owned independent plane allocations

Real VA-API decoding via the NVIDIA NVDEC direct backend exports NV12
and P010 as separate Y and UV DRM objects (modifier
0x0300000000606014, 1920x1080). The driver returns invalid VASurfaceID
for composed-layer export, even when requested before separate-layer
export. MPV's dmabuf-wayland output failed to initialize, while its
gpu-next/NVDEC route worked and submitted RGB. Firefox and Brave also
submitted RGB; hardware decoding was not established in those browsers.

The Vulkan importer now distinguishes shared-object and independently
allocated planes. Native DISJOINT support is queried with the exact
usage and image flags; each memory plane has its own requirements,
allocation and binding. Drivers rejecting external disjoint images can
instead use two independent single-plane sampled images (R8/RG8 or
packed R10X6/R10X6G10X6). Actual modifier, pitch, offset and allocation
extent are validated before binding; the compute shader is unchanged.
Ownership transitions cover both images. Reservation-object acquire
fences are merged with SYNC_IOC_MERGE, and the read completion fence is
installed on every distinct DMA-BUF. Overlapping source allocations
cannot be queued concurrently through different buffer identities.
Barrier and fence-object lists are fixed-size, stack allocated.

A real decoder fixture decoded one 1920x1080 frame of H.264/NV12 and
one HEVC/P010 frame, exported the two actual decoder-owned DMA-BUFs,
converted through the Vulkan backend, and read the RGB result through
EGL. Comparison against independently software-decoded YUV samples
and the CPU matrix/chroma reference: 2,073,600 pixels per format,
zero pixels exceeding a two-level tolerance, maximum channel error
one for both formats. The fixture lived in /tmp/typhon-video-qualification
and /tmp/yuv-disjoint-real.rs; not a production playback benchmark.

No Wayland admission or experimental renderer gate was broadened:
decoder modifier/layout validation is evidence for the import backend,
not yet proof of sustained client playback, repeated source recycling,
or complete compositor synchronization. Native multi-planar DISJOINT
binding is implemented but not exercised on this NVIDIA driver.


### Continuous decoder recycling qualification

After restart, all five Vulkan backend tests passed, including the
independent-plane regression using separately exported Vulkan images.
A separate VA-API/NVDEC fixture decoded 300 H.264/NV12 and 300 HEVC/P010
1080p frames, paced at 60 Hz, exported real independent decoder planes,
converted through the Typhon Vulkan backend and consumed the RGB result
via EGL. It waited for consumer completion before advancing the decoder,
so this validates sequential recycling, not concurrent asynchronous
decoder reuse or the live Wayland admission path.

NV12: 4 unique source allocation pairs, 296 reuses; completion p50/p95/max
1.945/2.149/49.871 ms, submission p50/p95/max 0.099/0.150/1.679 ms.
P010: 6 unique source allocation pairs, 294 reuses; completion p50/p95/max
1.260/1.384/42.592 ms, submission p50/p95/max 0.100/0.149/2.006 ms.
Both averaged 60.00 fps with 3 missed deadlines each (including cold
startup/readback overhead). One submission arena was created and reused
299 times per format; RGB pool allocation was 8 MiB each.
Ten full-frame RGB readbacks per format were compared against independent
software decode and CPU conversion: 41,472,000 pixels total, zero
outside tolerance two, maximum absolute channel error one.
This isolated fixture is not a direct KWin comparison or live compositor
frame-pacing measurement. The Wayland admission gate remains unchanged.


## Experimental Wayland admission

Build with vulkan-yuv and set TYPHON_EXPERIMENTAL_VULKAN_YUV=1 and
TYPHON_EXPERIMENTAL_WAYLAND_YUV=1. On atomic/headless EGL render-domain
initialization, query the actual Vulkan render node and common EGL/Vulkan
RGB output support; offer only qualified explicit NV12/P010 pairs from
linear and NVIDIA modifier 0x0300000000606014. The experimental feedback
replaces the legacy implicit YUV offers. Other renderer feedback and the
default configuration remain unchanged. Color Representation advertises
BT.601, BT.709 and non-constant-luminance BT.2020, full/limited range.
P010 remains an 8-bit RGB intermediate path, not an HDR pipeline.

At buffer creation, reject unsupported flags, inconsistent modifiers,
wrong plane counts/strides, odd dimensions and extents beyond 3840x2160.
An import-only Vulkan context on the protocol thread checks each actual
allocation and reservation fence, including both independent objects.
Failed async create reports failed; failed create_immed reports
InvalidWlBuffer. The bridge now uses the same experimental admission
predicate instead of the obsolete unconditional P010 rejection.

Real Wayland client qualification, isolated headless Typhon on
/dev/dri/renderD128, NVIDIA 620.73.04, 1920x1080, debug build:
180 H.264/NV12 and 180 HEVC/P010 hardware-decoded frames, explicit
BT.709 limited/Type0, actual decoder modifier 0x0300000000606014,
frame callbacks and wl_buffer.release. The client retained AVFrame
references until release, with at most two submitted buffers outstanding.
Both clients exited successfully, all 360 buffers released, no observed
protocol errors; average callback rate 55.42/58.61 fps, respectively.
The initial P010 attempt exposed the stale bridge gate, fixed before
the final successful run. Fixture sources: temporary
/tmp/typhon-video-qualification/wayland-video.c and va-stream-hold.c.
Headless uses synchronous GPU completion, so this does not qualify
native asynchronous KMS presentation, explicit syncobj release, arbitrary
layouts or sustained multi-video playback. Admission preflight currently
duplicates import work at buffer creation; production activation remains
blocked by performance and lifetime/failure-path qualification.


## Stabilization review (experimental release gate)

The RGB pool exhaustion and recoverable YUV import errors are now
surface-local failures, not fatal frame errors. A failed generation has
no usable texture; logs are deduplicated and stale failure tracking is
pruned. Device/context loss and failures to establish GPU completion
still propagate. Vulkan capability queries are cached per context.
Admission evidence is bounded to 32 exact layout/object keys and uses
weak FD references, so a hit requires both original objects to remain
alive. Reservation fence validation is still performed on every admission.
This avoids repeat preflight imports for live allocations but does not
share imported images across protocol and render Vulkan devices.

Isolated headless debug qualification on NVIDIA:
- 4K NV12: 120/120 releases, 47.65 fps.
- 4K P010: 120/120 releases, 54.72 fps.
- Concurrent 1080p NV12/P010: 180/180 releases each, 58.37/57.95 fps.
- Six 4K surfaces deliberately exceeded the 128 MiB output budget.
  Two surfaces were unavailable; all six buffers were released and
  the server remained responsive. A malformed UV stride was rejected
  at create_immed, and a subsequent valid P010 client released 60/60.
- Final library regressions: Vulkan 5/5, Color Representation 6/6
  (including real Wayland metadata), KMS-related 119/119, compositor
  frame consumption/release 80/80.

Review of native render-domain sequencing: the Vulkan completion FD is
imported as an EGL GPU wait before sampling, and the native render fence
is exported after scene/capture work. This is a code-path review and
unit-test result, not live atomic KMS qualification. Physical native
presentation, explicit syncobj, failure/recovery damage for static
surfaces, shutdown with an unsignaled producer fence, and sustained 4K
60 Hz remain unqualified. Pool pressure may omit a surface until a
subsequent eligible redraw. No new default feature or protocol
advertisement is enabled. The final scene regression was queued behind
other builds at the time of review.


## Inactive-path overhead review

With a build lacking the vulkan-yuv feature, the Vulkan YUV paths are compiled out. The current Cargo default includes vulkan-cursor, which enables vulkan-yuv transitively; this does not activate experimental Wayland YCbCr at runtime. The runtime opt-ins remain required.
In a feature-enabled build, the native-size effect capture policy is
evaluated lazily inside the existing consumer realization loop, at most
once per invocation and only after a YUV consumer passes the metadata,
geometry and opt-in checks. RGB-only frames do not traverse the effect
graph for this policy and do not require an additional surface traversal.
Failure-generation pruning skips an empty map.

The Color Representation protocol remains available on RGB builds.
Unchanged commits without a representation object or attachment return
without reading the submitted format. A representation object with no
pending change or attachment is not cloned. New attachments retain the
format for later compatibility checks; repeated RGB commits omit empty
conversion deltas and unchanged format stores. Cached attachment
replacement clears superseded YUV conversion state. These are
work-elimination changes, not a measured compositor CPU/GPU speedup.
