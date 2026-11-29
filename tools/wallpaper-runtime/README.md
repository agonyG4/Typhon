# Typhon wallpaper runtime qualification

Typhon implements the Wallframe v9 consumer directly in Rust. The producer
remains an independently installed Waywallen service. The compositor does
not link the display SDK or build the external wallpaper engine.

The original standalone C-library probe is superseded by the native Rust
protocol and GPU tests below. It remains available in Git history.

## Native compositor backend

Build with `cargo build --release` in Typhon.
The backend is enabled automatically when the provider is installed or a
same-UID WallFrame socket is present at compositor startup. Set
`TYPHON_WALLPAPER_RUNTIME=0` to disable it, or `=1` to explicitly allow
discovery during a session. Without a provider at startup, there are no
wallpaper discovery timers, scene queries or socket watches. Installing the
plugin in that case requires a normal session restart (or explicit opt-in
at startup), not a rebuild. It registers its own display on the running
Waywallen daemon, using the owning GLES context, and publishes an optional
texture at the compositor's output-background draw slot. New frames trigger
full scene damage and invalidate retained backdrop history. The producer's
DMA-BUF is sampled directly by default and released with a GPU completion
sync_file after its last use. The copy fallback uses a compositor-owned
texture. Neither path requires CPU readback or per-frame texture allocation
at a fixed size.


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
wallpaper repaints while the connected socket is idle. When enabled, inotify observes the runtime directory and provider socket;
a missing daemon does not require periodic discovery wakes. A bounded
one-second retry remains only if the filesystem watch cannot be registered
or a stale socket needs reconnect recovery. Set
`TYPHON_WALLPAPER_EVENT_DRIVEN=0` for the legacy periodic scheduler. Production
resource benchmarks remain follow-ups. No change to the UI.

Protocol dispatch consumes a bounded batch (at most 16 messages and a
2 ms soft budget). Frame messages and their two descriptors, and release
acknowledgements, use inline storage; larger control messages retain bounded
heap fallback. Nonblocking recvmsg replaces a separate poll per message.
Stable socket interest is published atomically on the render thread and
read from the cached session publication on the reactor. The registry mutex
is needed only when connections change, and visibility is published only
on transitions. Only the newest valid frame is sampled per batch. Deferred
EGL acquire fences are consumed only for that frame; older frames are
released without GPU waits or copies. The compositor-owned texture and GPU
release fence still preserve presentation lifetime, including rebinds.
The default direct-sampling path described below removes this per-frame
copy while retaining the producer lease until GPU completion.

The render-thread sampler enforces the FPS ceiling even on unrelated client
repaints. Its next eligible sample and reconnect backoff are published to the
reactor, so a pending message cannot force premature wallpaper-only rendering.
Display registration and mode updates use the presenting output's actual
refresh in millihertz rather than a fixed 60 Hz.

Wallpaper pixel revisions are carried by rendered output commits. Damage is
acknowledged only by presentation of that revision, including after discarded
or superseded frames. The producer exposes no dirty rectangles. On a stable ordinary scene with
no effects or lifecycle replays, wallpaper damage excludes proven opaque
coverage above the last wallpaper draw. Fractional edges and unproven
coverage are preserved; fragmentation, scene changes, blur, or an absent
wallpaper source fall back to full damage. Presentation history accepts the
regional proof only when its scene identity matches the actual predecessor.
The buffer-age journal and learned repaint cost are preserved. Native wallpaper pixel revisions are included in the checkpoint draw-layer
identity. The ordinary causal prefix and regional damage proofs invalidate
dependent effects, without discarding unrelated caches or the causal arena.
Full output damage remains conservative because producer dirty rectangles
are unavailable.

### Pointer interaction

The native consumer forwards Wallframe v9 pointer motion, button, and axis
requests. Motion is sampled in output-local physical pixel coordinates, with
a leave sample outside the logical output; it is deduplicated and capped at
the wallpaper cadence. A changed sample can wake a bounded input-only command on the existing
render owner even when the producer is idle. It does not sample an EGL
frame or submit a KMS commit. One reserved optional command slot preserves
the normal render admission contract. The slot is reserved only when the
runtime is enabled. Unsent consecutive motion messages
are coalesced without crossing ordered control messages. Buttons and scroll
are forwarded only when the Paper background owns pointer focus, through a
bounded, inline, generation-scoped event queue. An atomic active-scene gate
short-circuits input conversion when no producer is bound. Inactive/hidden
providers receive no ongoing input; lock/VT transitions invalidate queued
input and held buttons are released on focus loss. No input polling
thread or separate display SDK dependency is introduced.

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
bin/astrea-wallpaper-plugin sync-control  # update only the installed control helper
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
output and disconnects without changing a physical display. The Rust consumer uses Typhon's shared DMA-BUF importer, GPU-side EGL acquire
wait and native DRM release syncobj attachment. This is the only consumer
path; no experimental flag is required. Connection or protocol failures
return to the static background and retry the native connection after a
bounded delay. The retained texture, visibility policy, frame gate and
wallpaper revision tracking remain unchanged.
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
After removing the display SDK, the native session was qualified again with
40 sampled frames across two pools, 40 direct release fences, no finish
fallbacks, and ten discarded leases. This run used the actual Session owner
and consumer code in a standalone test harness linked without the SDK.
The root Cargo dependency tree no longer contains the SDK, and both default
and no-default-features release checks pass offline.

    TYPHON_WALLPAPER_TEST_SWITCH=/path/to/waywallen-switch \
    TYPHON_WALLPAPER_TEST_WALLPAPER_ID=ANIMATED_ID \
    TYPHON_WALLPAPER_TEST_REBIND_ID=OTHER_ANIMATED_ID \
    cargo test --release --bin oblivion-one native_wallframe_gpu_stream -- --ignored --nocapture

The rebind ID is optional. Run only against a daemon with a suitable test
wallpaper; the test creates and removes its own registration. The live compositor should be restarted normally to use the new build.
Use TYPHON_WALLPAPER_RUNTIME=0 to disable native wallpaper if needed.

### Zero-copy sampling

The compositor samples the imported producer texture directly by default.
Set `TYPHON_WALLPAPER_ZERO_COPY=0` in the compositor environment to use
the previously qualified copy path. No additional Cargo dependency is needed.

The current slot is leased across redraws; retiring it exports a GPU fence
on the owning EGL context, attaches it to the producer's binary syncobj,
and acknowledges only after successful attachment (or a completed fallback).
A pool with fewer than two slots uses the ordinary copy path. On hide,
mode change or idle expiry, a single snapshot copy preserves the last image
and releases the lease. Idle expiry is max(250 ms, three sampling intervals):
the daemon can wait for all slots to drain before switching renderers, so
indefinite retention can deadlock a wallpaper change. The render owner's
maintenance deadline services expiry even without incoming socket events.
Rebind, unbind and teardown retire outstanding leases before destroying
imported pool resources.

Isolated NVIDIA GPU harness: direct and copy paths each sampled 40 frames
across two pools, with 40 GPU release fences and zero finish fallbacks.
Direct mode additionally tested hidden transition retirement. The first
direct-mode probe stalled at a rebind; bounded idle retirement resolved it.
These are correctness tests, not a controlled FPS or resource benchmark.
Production fullscreen/direct-scanout and multi-output qualification remain
follow-ups.

### Provider lifecycle

New packages are installed dormant (a disabled marker); explicit start
enables playback and future session activation. Stop disables activation and
stops the complete service; updates preserve the policy. Existing packages
without the marker retain their previous enabled behavior. The existing
Typhon exit observer holds one shared session lease; the last observer
enqueues service stop under an exclusive lock. No resident plugin manager
is added. Forced SIGKILL of the observer itself cannot run this cleanup.
The managed service remains independently usable through the explicit CLI.

### Extracted provider and memory policy

With the managed service stopped, `bin/astrea-wallpaper-plugin use-native`
extracts the bundled distribution once and runs its AppRun directly. This
avoids the resident FUSE helper; `use-appimage` switches back. The original
AppImage stays installed for rollback, and updates invalidate the old
extraction. This is a bundled executable distribution, not a system-wide
package or a rebuild against host libraries.

Wallpaper release fences export a single submission FD without a separate
timing FD. Fullscreen stop is handled by the provider's auto-replay policy;
hidden sessions drain pending control traffic for a bounded two-second
transition (or until the producer unbinds), without permanent polling for
a pause policy.
When the animated texture substitutes a Paper SHM snapshot, redundant
uploaded textures are discarded and recreated from the committed CPU
snapshot on fallback. DMA-BUF-backed fallback resources are not forcibly
evicted. Paper identification is cached and invalidated at layer lifecycle
changes. Effects still use conservative full damage unless their sampling
dependencies can be proven; the bounded visibility maintenance deadline
remains necessary for direct-scanout and lease retirement.
