# T3.1 — Astrea Proton packed RGB primary scanout candidate

Native NVIDIA WSI trace from T2: six DMA-BUFs were XB30 (opaque XBGR2101010),
single plane, offset zero, stride 2560 at 640x480. The modifier was
0x0300000000606014. On DP-1 the live 10-bit output uses XBGR2101010;
drm_info advertises the observed modifier on the primary plane.
This is not a fullscreen or actual Wine validation.

The pinned Wine creates a transparent ARGB8888 SHM root and a desynchronized
Vulkan child. Typhon's canonical coverage already supports a fully covering
opaque child as candidate, independent of root identity. Existing scene
admission, feedback capability discovery and importer nevertheless require
opaque RGB8888. This candidate recognizes XR30/XB30 in those primary paths
without changing ordinary SHM/CPU transfer or overlay predicates. It keeps
the original FOURCC; no alias to 8-bit, alpha reinterpretation or HDR claim.
All existing allocation proof, geometry, color state, fence ownership,
modifier, scanout tranche and TEST_ONLY gates remain required. In particular
NVIDIA render-only buffers can pass TEST_ONLY and still show corruption;
do not bypass the allocation stability gate.

Candidate only, isolated from the active checkout. Added format,
capability-intersection and mock framebuffer layout tests. Full build and
tests must run after rebasing against active changes. Validate 8/10-bit
full-screen native and Wine child, actual scanout allocation, visual colors,
overlays, resize and fallback before activation. Do not force direct scanout.

## T3.2–T3.4 — integration and validation gate

Integrated on main in 203dc15c, including the SHM-root/10-bit child
scene regression, precise diagnostics and logical payload accounting.
The initial child feedback test (a1b690fc) omitted XB30 in the test
importer capability list, exposing a separate constructor failure: no
new object data was supplied to libwayland when feedback could not be
built. fd81aac1 and 359b4e10 correct the fixture and disconnect only
the requesting client on construction failure.

Validation on the current development tree:
- cargo check lib + compositor passed before the constructor fix.
- Exact XR30/XB30 format, import, scene and renderer/plane-pair tests passed.
- 65 physical ownership, 32 worker lease and 84 frame-release tests passed;
  one predictive preparation microbenchmark ignored.
- Seven scanout feedback retention tests passed.
- After the constructor fix: 16 DMA-BUF feedback tests passed, including
  the failure-isolation regression. The explicit 10-bit child feedback
  test and SHM-root scene test passed again.
- Existing qualify-direct-scanout self-test passed.

Live session is still using the previous binary. Read-only DRM discovery
confirms DP-1 1920x1080 at 164999 mHz, 10-bit output, primary plane 65
using XB30 and advertising the original WSI XB30 modifier
0x0300000000606014. This is capability evidence, not corrected client
Direct Scanout. Do not infer zero-copy from the current primary format.

T3.4 release qualification requires a stable source fingerprint, installation
and session relaunch with user authorization. Use a controlled fullscreen
client, confirm direct presentation counters advance and correlate the
presented framebuffer ID with the primary-plane FB_ID and exact FOURCC
(XR30/XB30) during presentation. Confirm feedback ZERO_COPY only on
direct frames, clean fallback for overlays, no early release or duplicate
settlement, and visual correctness with Night Shift/color transformations.
Use existing qualification tooling; do not bypass allocation evidence,
change display depth or start a second DRM master. Wine-specific qualification
also needs the integrated Astrea Proton build.
