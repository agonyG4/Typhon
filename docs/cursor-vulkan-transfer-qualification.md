# NVIDIA cursor normalization: Vulkan transfer qualification

## Observed hardware (2026-12-09)

RTX 3060 Ti, NVIDIA 620.85.02, Linux 7.3.8-1-cachyos, render node /dev/dri/renderD128.

The active KMS cursor plane advertises ARGB8888 with the explicit LINEAR modifier and IN_FENCE_FD. A conventional 256x256 cursor framebuffer was observed on CRTC 201. The running compositor predates the experimental normalization path; its current scanout is not a test of that path.

An explicit GBM ARGB8888 LINEAR allocation with SCANOUT | RENDERING returned EINVAL at 32, 64 and 256 pixels. SCANOUT alone succeeded. Import of that allocation as an EGLImage succeeded, but binding it as a GLES 2D texture returned GL_INVALID_OPERATION (0x502); the FBO was incomplete. Do not silently relax the GLES pool flags.

## Reproducible isolated probe

From the checkout:

```sh
cc -O2 -Wall -Wextra tools/perf/typhon-vulkan-cursor-probe.c \
    -o /tmp/typhon-vulkan-cursor-probe -lvulkan -lgbm
timeout 15s /tmp/typhon-vulkan-cursor-probe /dev/dri/renderD128
```

The probe matches the Vulkan physical device to the render node, queries the explicit LINEAR modifier and DMA-BUF importability, allocates a fresh GBM SCANOUT buffer (not an active framebuffer), imports its exact layout and allocation length into Vulkan, and transfers an optimal image into it. It checks GPU-written pixels via a diagnostic readback and exports a completion sync-file after returning image ownership to the foreign queue family. It neither obtains DRM master nor commits KMS state. Exit 0 indicates success; 2 is an initialization/API failure, 3 a rejected capability/layout, and 4 a synchronization/pixel verification failure.

Observed:
- LINEAR modifier: single plane, transfer source and destination supported.
- DMA-BUF image query: success, external memory flags 0x6 (importable and exportable).
- 64x64 GBM buffer: pitch 256, allocation 65,536 bytes; Vulkan memory requirement 16,384 bytes.
- Imported destination, GPU copy, external completion sync-file and all 4,096 BGRA pixel checks: passed.
- Sample BGRA: 191, 127, 64, 255 (UNORM rounding tolerance).

The CPU readback is verification only. The copy between GPU images does not read back through CPU memory. This probe does not establish that a GLES-produced source can be imported by Vulkan, that a Vulkan-imported destination will pass the real cursor-plane TEST_ONLY, or that the combined path meets presentation deadlines.

## Integration contract

Keep the direct DMA-BUF and existing GLES fast paths. Qualify the transfer path independently per physical device, format, modifier, usage, and DRM session. An experimental Vulkan path must preserve the exact source acquire dependency, external image ownership/layout transitions, destination completion sync-file, and the existing distinct GPU/KMS lifetimes. Reuse a bounded pool and a persistent device/queue, rather than instantiate Vulkan per cursor. Do not allow a pending/cancelled conversion to recycle a buffer. Use ordinary software composition when any proof fails. No default activation until the GLES-to-Vulkan or native Vulkan normalization source and KMS scanout are physically qualified.
