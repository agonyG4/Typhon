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

## Native compositor backend

Build with `cargo build --release` in Typhon.
The backend is enabled by default; set `TYPHON_WALLPAPER_RUNTIME=0` in
the compositor environment to disable it. It registers its own display on the running
Waywallen daemon, using the owning GLES context, and publishes an optional
texture at the compositor's output-background draw slot. New frames trigger
full scene damage and invalidate retained backdrop history. The producer's
DMA-BUF is released with a GPU completion sync_file after a GPU-only blit
into a compositor-owned texture. There is no CPU readback and no per-frame
texture allocation at a fixed size. This is **not** the final zero-copy
implementation.


The physical output scheduler has a bounded wallpaper deadline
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

## Independent wallpaper provider package

The standard Typhon Release includes the versioned WallFrame consumer, not
the wallpaper renderer. The provider lives outside the compositor and can
be installed or removed without building Typhon again. A normal build is
`cargo build --locked --release`; distributors can omit the consumer with
`--no-default-features`.

Install a trusted Waywallen AppImage using the per-user package helper:

```sh
bin/astrea-wallpaper-plugin install /path/to/waywallen.AppImage
bin/astrea-wallpaper-plugin start
bin/astrea-wallpaper-plugin status
bin/astrea-wallpaper-plugin stop
bin/astrea-wallpaper-plugin uninstall
```

The package stores its manifest and stable executable under
`$XDG_DATA_HOME/astrea/plugins/org.astrea.wallpaper-engine` (default
`~/.local/share`) and a managed systemd user unit under
`$XDG_CONFIG_HOME/systemd/user`. The launcher requests the known service
when the plugin is installed; no arbitrary command from a manifest is
executed by Typhon. The service uses --no-ui --no-display --no-tray and
is not globally enabled on login. It remains active until stopped or the
user manager shuts down. The native host discovers the same-UID socket
on a one-second idle timer and uses readiness notifications when connected.
No EGL import or renderer is loaded on a desktop without a provider.
Uninstall preserves the existing Waywallen configuration and wallpaper
library. A manually running Waywallen instance must be stopped before
starting the managed service. Other providers must implement the compatible
WallFrame transport; arbitrary dynamic libraries are not loaded.

### Native protocol migration

The compositor now has a Rust-only Wallframe v9 framing and typed consumer
protocol implementation in `src/egl_renderer/wallpaper/{wire,protocol}.rs`.
It uses bounded nonblocking sockets, owned SCM_RIGHTS descriptors, and validates
message sizes and buffer metadata. The live protocol test registers a temporary
output and disconnects without changing a physical display. The Rust consumer now also uses Typhon's shared DMA-BUF importer, GPU-side EGL
acquire wait and native DRM release syncobj attachment. Select it with
`TYPHON_WALLPAPER_NATIVE_CLIENT=1` when launching Typhon. The pinned C consumer
remains the default and a session-local fallback if the native client fails;
no live compositor restart is performed by qualification. Both use the same
retained texture, visibility policy, frame gate and wallpaper revision tracking.
The native path only advertises negotiated single-plane RGBA formats, verifies
the same-user socket peer, and opens the EGL-associated DRM device rather than
an arbitrary render node. The native producer still lives outside Typhon.

    cargo test --bin oblivion-one wallpaper::wire::tests
    cargo test --bin oblivion-one wallpaper::protocol::tests
    cargo test --bin oblivion-one live_daemon_handshake -- --ignored --nocapture

Native GPU qualification on NVIDIA RTX 3060 Ti (2026-11-28): 40 sampled frames
across pool generations 2 and 3, four distinct non-black pixel hashes, 40
direct release-fence attachments, zero finish fallbacks and seven unsampled
leases released. The probe selected wallpapers only on its temporary display.
The integrated test binary initially exposed a zero-timeout syncobj wait in the
test itself; the corrected test uses an absolute monotonic deadline. Final
GPU qualification used an isolated harness of the real consumer, DMA-BUF
importer and fence code; the running desktop is unchanged.

    TYPHON_WALLPAPER_TEST_SWITCH=/path/to/waywallen-switch \
    TYPHON_WALLPAPER_TEST_WALLPAPER_ID=ANIMATED_ID \
    TYPHON_WALLPAPER_TEST_REBIND_ID=OTHER_ANIMATED_ID \
    cargo test --release --bin oblivion-one native_wallframe_gpu_stream -- --ignored --nocapture

The rebind ID is optional. Run only against a daemon with a suitable test
wallpaper; the test creates and removes its own registration. Native is still
opt-in until the live compositor path is qualified and the legacy dependency
can be removed.
