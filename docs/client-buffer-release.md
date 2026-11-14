# Client buffer release: how compositors return buffers, and Typhon's model

When a client commits buffer B over buffer A, A goes back to the client as
soon as the compositor no longer reads it. How soon that happens decides
whether a GPU-bound client (a game with a three-image swapchain, vsync off)
ever runs out of free images.

## The trigger (2026-11-14)

Cyberpunk 2077 benchmark through xwayland-satellite, 1080p, vsync off,
MangoHud per-frame logs (`~/Bench/frame-pacing`, `tools/pacing.py`):

| 64.4 s bench window       | presents <3 ms after the previous | p99 frametime |
|---------------------------|-----------------------------------|---------------|
| KDE (KWin)                | 0                                 | 29.5 ms       |
| Typhon, direct scanout    | 121 (3%)                          | 42.5 ms       |
| Typhon, composited        | 1429 (35%)                        | 46.4 ms       |

On Typhon the game blocked in present for ~44 ms and then presented two
frames back to back; the compositor can show only one of them.

## Reference implementations

All four studied compositors release at the buffer's **last use**:

| Compositor | Mechanism | Release fires when |
|---|---|---|
| KWin (`core/syncobjtimeline`, `scene/itemrenderer_opengl`) | `SyncObjReleasePoint` shared by every user; each render adds its EGL native fence right after submission; the destructor `moveInto`s the merged fence into the client's timeline point | the buffer is unreferenced (replaced and off every plane); the GPU signals the point, no CPU wait |
| wlroots (`wlr_linux_drm_syncobj_v1`, `wlr_scene`) | per-buffer `release_merger`; every `output_sample` adds the output's render timeline point | `wlr_buffer` release (unlocked by surface and plane); merger materializes into the release point |
| Hyprland (`helpers/sync/SyncReleaser`, `render/SurfaceBufferUse`) | `CSyncReleaser` per buffer; renders merge their sync_file in | releaser destroyed → `importFromSyncFileFD` into the point (GPU-signaled) |
| gamescope (`Timeline.h`, `rendervulkan`) | `CReleaseTimelinePoint` shared_ptr held by the commit, by each command buffer that sampled it, and by the backend FB on a plane | last holder drops: command buffers after their GPU work completes, FB after it leaves the plane |

Direct scanout is the same everywhere: a buffer on a plane is held until the
flip that replaces it.

## Typhon before 86476174

A superseded buffer's release obligation was queued for the **next** frame
batch (`take_frame_batch_for_render_inner`) and completed when that batch's
render finished (composited) or when it presented (direct). The next batch
waits for a refresh slot and renders behind the client's own GPU work, so the
release lagged the last real use by up to a refresh plus a full client frame
of GPU time.

## Typhon now

`CompositorState::release_superseded_dmabufs_at_last_use`, called from the
native cycle before presentation:

1. still current, or held by a direct-scanout plane (submitted or presented):
   unchanged, present-gated;
2. otherwise, if a frame batch is live: joins the newest one, the last
   render that can sample the buffer (released at its render completion or
   presentation);
3. otherwise, with no GPU lease or retired batch outstanding: released now.

Conservative exits keep the old path: multiple heads, a direct commit queued
without a known buffer, untracked GPU leases.

## Next steps

- **GPU-side release** (KWin, wlroots, Hyprland): import the render fence's
  sync_file into the release point (`DRM_IOCTL_SYNCOBJ_TRANSFER`) instead of
  waking the reactor and signaling from the CPU.
- **Direct scanout with vsync off**: presents are quantized to whole
  refreshes because the plane holds the buffer until the next vblank.
  gamescope answers this with tearing/async flips. Typhon has a tearing
  policy, but xwayland-satellite does not forward `wp_tearing_control`.
