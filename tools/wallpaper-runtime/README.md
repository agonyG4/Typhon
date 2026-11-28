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


The physical output scheduler now has an opt-in bounded wallpaper deadline
(default 30 Hz, set `TYPHON_WALLPAPER_FPS=1..60`), so the desktop can animate
without client commits. The renderer substitutes the native texture at the
mapped `astrea-paper-wallpaper` surface, preserving its scene placement and
static buffer as fallback. The display name is `Typhon-native-<output id>`,
stable for an unchanged logical output ID. Select the wallpaper for that
display only, using Waywallen or `waywallen-switch wallpaper apply ID --display ID`.
An external Waywallen layer on the physical output can still obscure the native
wallpaper; stop that display's wallpaper separately after selecting the native
display. Do not stop the daemon.

Fullscreen dominance disarms wallpaper-only deadlines, and when a composited
frame observes the hidden state, the consumer reports it to Waywallen's
auto-replay policy and skips GPU copies. The last visible draw also arms a bounded owner-thread maintenance check,
so fullscreen direct scanout can report coverage without a scene draw. The
daemon owns the actual auto-replay policy (configure fullscreen=pause or stop).
The reactor observes the display socket with edge-triggered epoll after the
handshake, preserving the configured FPS cap. It does not request periodic
wallpaper repaints while the connected socket is idle. Missing daemons are
checked at a bounded 250 ms cadence without repainting. Set
`TYPHON_WALLPAPER_EVENT_DRIVEN=0` for the legacy periodic scheduler. Production
resource benchmarks remain follow-ups. No change to the UI.

Protocol dispatch consumes a bounded batch (at most 16 messages and a
2 ms soft budget). Only the newest valid frame is sampled per batch. Deferred
EGL acquire fences are consumed only for that frame; older frames are
released without GPU waits or copies. The compositor-owned texture and GPU
release fence still preserve presentation lifetime, including rebinds.
Zero-copy sampling across compositor frames remains a separate lifetime
optimization.

The render-thread sampler enforces the FPS ceiling even on unrelated client
repaints. Its next eligible sample and reconnect backoff are published to the
reactor, so a pending message cannot force premature wallpaper-only rendering.
Display registration and mode updates use the presenting output's actual
refresh in millihertz rather than a fixed 60 Hz.

Wallpaper pixel revisions are carried by rendered output commits. Damage is
acknowledged only by presentation of that revision, including after discarded
or superseded frames. A new wallpaper image still damages the full output
because the producer exposes no dirty rectangles, but it no longer clears
the buffer-age journal or the learned repaint cost. Pixel-dependent effect
caches remain conservatively invalidated.
