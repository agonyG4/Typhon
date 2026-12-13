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
