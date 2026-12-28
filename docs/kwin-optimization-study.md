# KWin optimization study

> Dated study, plan or qualification record. Results refer to the stated checkout and test conditions, not a current default or release guarantee. For current contracts see [documentation index](README.md).

What KWin changed for performance, frame scheduling and resize since 2023,
compared with Typhon. Source: the KWin repository at `4ed66a4`
(2026-11-25), 417 commits since 2023 whose subject mentions performance,
damage, repaint, scanout, overlays, triple buffering, resize or caching,
plus the KDE developer posts listed at the end. Companion to
[compositor-optimization-plan.md](compositor-optimization-plan.md) and
[kwin-adoption-audit.md](kwin-adoption-audit.md).

## NVIDIA-specific code

KWin has almost no NVIDIA performance code. The `isNvidia()` checks are
driver-bug workarounds:

| KWin | Why | Typhon |
|---|---|---|
| `preferBufferSubData` for the streaming VBO | NVIDIA is slow to map buffers | No per-frame vertex upload at all (static quad and uniforms) |
| Native fence, `glFinish` only on old drivers | Old drivers had neither implicit sync nor `EGL_ANDROID_native_fence_sync` | Fences; the GL call counter sees no `glFinish` |
| Overlays: dev builds only on NVIDIA ≥ 615.78.08 (`85cb38fbf`); release builds only on i915/Xe | Overlay bugs | Overlay promotion paused, opt-in (`multiplane-overlay-planes`) |
| Commit safety margin floor of 1 ms (`adf0d882b`) | NVIDIA does not report when a commit is applied | Own measured guard (apply-guard floor, A/B'd) |
| CRTC CTM is not treated as a post-blending matrix on NVIDIA (`drm_crtc.cpp`) | On most drivers it maps to per-plane hardware | True Tone and Night Shift use the CRTC CTM; validated 1:1 on the primary plane. If the cursor or an overlay shows a different tint, this is the cause |
| No `DRM_FORMAT_MOD_LINEAR` advertised for Xwayland | Xwayland breaks with the NVIDIA driver | Check if X11 rendering breaks |
| Triple buffering off on NVIDIA (`0133431c1`), allowed again later (`fa4fd70b0`) | Multi-GPU glitches | `auto`; measured CPU-neutral (below) |

GL state calls: KWin caches texture filter and wrap state. On this driver a
redundant `glTexParameteri`, `glEnable` or `glGetIntegerv` costs 10-35 ns
(`gl_call_cost` microbench), so Typhon's ~140 such calls per frame cost
under 5 µs. What costs is an FBO switch (4.1 µs) and a program switch
(1.2 µs). Typhon does 9.9 FBO binds and 3.3 program switches per vkcube
frame, 14.3 FBO binds during a Vesktop scroll.

## Frame scheduling

| KWin | Typhon |
|---|---|
| Render-time prediction, start late (5.21+). `1866e70fe` made latency reduction slower: dropped frames 13× fewer on desktop | Immediate start won the late-latch A/B (`buffering-matrix-bench`); latency already ahead of KWin |
| Triple buffering with hysteresis (`0672313c2`), off under VRR or tearing (`76739f1f2`), target capped at the second vblank when the estimate is wrong (`804ecb0e2`) | Adaptive double/triple. A/B on vkcube (2026-11-25): `auto` (double), `off`, `force` all 15.7-16.3 % total CPU. Not the CPU gap |
| Commit-timing target and triple-buffer target computed separately (`7e1415d56`) | Commit timing fixed in `d3ae4060`; FIFO barrier latency noted in the plan |
| No repaint for timed commits still blocked (`eef007215`) | Check: a blocked commit-timing transaction should not schedule a frame |
| Frame callbacks by the output chosen for the window centre, not by geometry (`8424bf88b`) | Hidden windows get no callbacks; keep, add a 1 Hz trickle only if an app freezes |

## Damage and repaint

| KWin | Typhon |
|---|---|
| Blur expands repaint regions through a scene item (`85666673a`) | Effect reach in damage, retained outputs, shared-backdrop retention (`5b499541`) |
| Move a layer instead of repainting (`8f1806d4b`) | Cursor plane; overlays paused |
| Occlusion culling, windows on overlays excluded (`1c0f2ec0e`) | Base-region occlusion planner |
| Damage clipped, buffer-local, padded for fractional scale | Same model |
| `FB_DAMAGE_CLIPS` always written as 0 (`d04cc48dd`): the kernel keeps the blob, so another master's value lingers | Typhon never wrote it. Fixed in `24550ffa` |
| Custom geometry instead of `glScissor` for the shadow-buffer and multi-GPU copies (`80a91b1a4`, GPU usage) | Typhon has neither copy on this setup |

## Direct scanout

KWin tries direct scanout before preparing rendering (`2a4806495`), special
cases fullscreen windows (`8325210c3`), ignores black background surfaces
(`1f2e439b6`) and crops. Typhon already has the decision path plus the
coverage fast-reject (`2ec039f2`).

## Resize

| KWin | Typhon |
|---|---|
| Wayland: every pointer step calls `moveResize`; configures coalesce into one per event-loop pass (zero-delay timer), no wait for the ack | Configure lead timer, client-led visual, composite latch: cfg→present p50 3.95 ms (`resize-optimization`) |
| X11: `_NET_WM_SYNC_REQUEST`, a new size only after the client signals it drew the last one (Vlad Zahorodnii, 2024). Most GTK and Qt X11 apps support it | X11 goes through xwayland-satellite, which waits for a damage report covering the whole window at the last size (`resize_throttle.rs`). **Candidate:** use the sync counter when the client advertises `_NET_WM_SYNC_REQUEST`, keep damage as the fallback for Steam/CEF |
| Spontaneous client resizes keep the window centred (`1073df28f`, Firefox partly off-screen at start) | Check Firefox/Zen first map |
| Interactive move-resize ends on the first button release (`a2a785550`) | Check |

## Input

Pointer events batched per input frame (`e6b5cf283`). Typhon coalesces
pointer motion per batch (`native_output/input/batch.rs`).

## Not applicable

Multi-GPU copies, the HDR/ICC shadow buffer, Vulkan copy paths, the Qt RHI
pipeline cache and X11 compositing.

## Conclusion

No KWin technique explains the CPU gap measured on 2026-11-25 (vkcube:
KWin 10.8 % vs Typhon ~16 %, different boots). KWin's main thread does its
own rendering at 8.3 %; Typhon's main thread is 8.6 % and its separate
render thread adds 5.3 % (effect graph and driver time). The separate
render thread is part of Typhon's ~5 ms presentation lead.

Adopted: `FB_DAMAGE_CLIPS` (`24550ffa`). Candidates: X11 sync-request
resize in satellite, no repaint for blocked timed commits, CTM behaviour
on the cursor plane.

## Sources

- KWin repository, <https://invent.kde.org/plasma/kwin>
- Xaver Hugl, "Fixing KWin's performance on old hardware" (2024-06-24),
  <https://planet.kde.org/xavers-blog-2024-06-24-fixing-kwins-performance-on-old-hardware>
- Vlad Zahorodnii, "Improving Xwayland window resizing" (2024-10-28),
  <https://planet.kde.org/vlad-zahorodnii-2024-10-28-improving-xwayland-window-resizing>
- KWin MR 4833, two frames in flight,
  <https://invent.kde.org/plasma/kwin/-/merge_requests/4833>
