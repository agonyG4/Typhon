# Typhon wallpaper runtime qualification

First integration stage, without changes to the compositor scene graph or Eclipse UI.
Uses the pinned Waywallen display library and registers a temporary headless output
with a running same-user daemon. It does not replace the physical output or display
any frames.

Build and handshake:

    cargo build --release --manifest-path tools/wallpaper-runtime/Cargo.toml
    tools/wallpaper-runtime/target/release/typhon-wallpaper-runtime

Pass a frame count and timeout to validate an actual stream. Apply a wallpaper only
to the printed temporary display ID using waywallen-switch, never all displays.
Use `--egl 20 20` to also import DMA-BUFs into real GL texture objects in a surfaceless GBM/EGL context (no drawing). Set `TYPHON_WALLPAPER_RENDER_NODE` to override the render node.
The probe validates buffer generation, slot indices and sequence, and acknowledges
release immediately because it never samples textures. Production must instead
tie release to GPU completion. Next stage: EGL import on the owning render thread,
composition, damage, occlusion and output lifecycle. Do not reuse immediate release
in the production renderer.

## Live qualification (2026-11-28)

Waywallen 0.6.3 and display protocol v9, RTX 3060 Ti / NVIDIA 620.73.04:
- Headless: 20 frames, exit 0; two buffer generations, three slots each.
- EGL: 40 frames, all 40 resolved to valid GL texture objects, exit 0.
  ABGR8888 with NVIDIA modifier `0x0300000000606015`, EGL 1.5.
- Applied Dino Run only to the temporary display; the physical display remained
  registered and the temporary output disappeared on shutdown.
- No pixels were drawn; no claim is made about actual presentation, zero-copy
  performance, or release-fence integration in Typhon.

The existing installed OWE renderer was used for the test, not a build of the
Astrea fork. The production backend still needs to bind to the compositor's
existing EGL context and implement GPU-completion-based release.

## Experimental compositor backend

Build with `cargo build --release --features wallpaper-runtime` in Typhon.
The backend is disabled unless `TYPHON_WALLPAPER_RUNTIME=1` is present in
the compositor environment. It registers its own display on the running
Waywallen daemon, using the owning GLES context, and publishes an optional
texture at the compositor's output-background draw slot. New frames trigger
full scene damage and invalidate retained backdrop history. The producer's
DMA-BUF is released with a GPU completion sync_file after a GPU-only blit
into a compositor-owned texture. There is no CPU readback and no per-frame
texture allocation at a fixed size. This is **not** the final zero-copy
implementation.

Current scope: dispatch runs when the existing scene scheduler draws a frame.
It does not yet wake idle outputs when a wallpaper frame arrives. Paper's
static layer remains unchanged (and may cover the native background). Physical
output replacement, output-specific refresh/identity, composition crop, pause
on occlusion, reconnect persistence and scheduler integration remain follow-ups.
