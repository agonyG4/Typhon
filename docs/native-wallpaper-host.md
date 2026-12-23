# Native wallpaper renderer host (phases 1–3)

The static wallpaper is painted natively in place of the shell's surface
content; `astrea_native_wallpaper_v1` tells the shell when, so it can skip
loading the image. The surface stays mapped, and the shell draws the wallpaper
itself when Typhon cannot use the selected file. Animated sources use the
same EGL consumer, frame gate, pool import, visibility policy and damage
tracking. The direct transport is selected explicitly at session startup; the
default remains the current provider transport.

- Native video: TYPHON_WALLPAPER_VIDEO_PATH=/absolute/file.mp4 and optionally
  TYPHON_WALLPAPER_VIDEO_WORKER=/absolute/path/to/typhon-video-worker.
- External renderer: TYPHON_WALLPAPER_EXTERNAL_RENDERER=/absolute/executable,
  TYPHON_WALLPAPER_EXTERNAL_ARGS (JSON string array), and optional
  TYPHON_WALLPAPER_EXTERNAL_SETTINGS (JSON string map),
  TYPHON_WALLPAPER_EXTERNAL_PROPERTIES (JSON object).
- TYPHON_WALLPAPER_RUNTIME=0 disables the animated path.

The direct protocol is pinned to producer IPC v3 / spawn v10. The host
authenticates the spawned child by UID and PID over a private Unix socket,
negotiates matching single-plane DMA-BUF formats on the compositor's DRM
device, and imports buffers using existing EGL machinery. The control worker
owns the producer process, timeline and bounded ordered release frontier.
GPU completion is waited outside the compositor thread. Hidden outputs
receive Pause; active GPU leases are retired before reuse. No Waywallen
display socket or catalog is required by the direct transport.

Native video now defaults to automatic render-target negotiation, with a
150 ms debounce and one in-flight allocation transaction. The host never
upscales media, preserves aspect ratio within alignment constraints and
validates the revision, generation and extent returned by the producer.
A resize does not restart the decoder. The fixed short-edge path remains
available via TYPHON_WALLPAPER_VIDEO_FIXED_RESOLUTION=1.

The control worker uses the compositor's background scheduling role;
renderer launches restore inherited signals and child scheduling policy
and have a parent-death signal. The release frontier is a fixed-capacity
ring and GPU fence waits have a five-second deadline.

Current scope: dynamic native video extent, same DRM device, per-output session,
explicitly selected developer executable. This is **not** plugin permission
enforcement, dynamic wallpaper selection, cross-GPU support or shared multi-output
decoding. External scene/web extents remain fixed until integrated. Scene/Web subscription delivery, audio/MPRIS,
catalog and PluginRuntime registration remain subsequent phases.
Do not remove the compatibility provider until those functions and physical
output lifecycle behavior have been qualified.

The native video qualification package is described in workers/video/README.md.


## Shared native video (experimental)

Set `TYPHON_WALLPAPER_SHARED_VIDEO=1` with the native video source and
automatic resolution. The default single-consumer transport is unchanged.
The hub is lazy and groups identical video sources with the same DRM node,
EGL import formats and synchronization capabilities. Up to eight consumers
share one decoder, one producer buffer pool and one ordered release timeline.

A background broker fans out DMA-BUF descriptors only on pool publication
and distributes per-frame acquire fences (one duplicate per extra consumer).
Each output imports its own EGL image views. GPU completion from **all**
consumers is required before the slot can be released. Bounded queues and
a fixed lease window prevent unbounded accumulation. A slow output can
still backpressure the shared pool; an abandoned sampled lease terminates
the group rather than forging a release. Unread queued frames can be
retired safely on detach. Resolution follows the largest short-edge demand
of visible outputs; playback pauses when every output is hidden. All-idle
brokers block on IPC/eventfd readiness and maintenance deadlines.

Qualification is currently an isolated real-GPU test with two independent
EGL contexts. Physical multi-head hotplug, different output transforms and
mixed refresh rates still require validation. No cross-device, interactive
scene/web, or unrelated-source sharing is enabled.


### Shared-host hardening

Each consumer has a bounded mailbox with one latest pool publication and at
most two unread frames. Pool metadata and descriptors are shared via Arc;
EGL import duplicates descriptors only when the consumer takes a pool.
Replaced unread frames are retired by the broker as unsampled. Frames
already handed to a render owner are never revoked. During a target
transaction, unread old leases are drained and further old frames are
not distributed. A hidden consumer may still retain its last imported
EGL pool until its owner services the transition.

Visibility and metrics use coalesced state rather than consuming the
bounded command queue; the command notification is armed only once per
batch, and consumer eventfd remains readable while its mailbox is nonempty.
Last-leave closure is serialized against Join. Local EGL import failure
ends only that consumer's session; the next connection uses an independent
producer for a five-minute cooldown. Missing completion for an already
delivered GPU lease still fails closed at the shared producer boundary.

The adaptive pool begins with three slots and can request a fourth after
eight pressure observations within a two-second window with two or more
visible consumers. Changes have a ten-second cooldown; the fourth slot
is retired when pressure subsides or only one consumer remains. Growth
uses the allocated buffer length and estimated desired RGBA extent, bounded
by a 32 MiB extra-buffer budget. Driver alignment can change actual memory
usage. If a larger allocation is rejected, retain the valid old pool and
retry with three slots. This policy is experimental, not a measured optimum.

The opt-in GPU test `shared_two_egl_contexts` additionally accepts
`TYPHON_TEST_SHARED_STRESS=1` to exercise twelve unserviced hidden-output
resizes, slow-output eviction and adaptive growth, and local import
failure followed by independent recovery.

### Final review hardening

The shared mailbox consumer uses a nonblocking try_lock; on contention it
leaves readiness armed and retries at the next dispatch. Desired visibility
and output metrics are published together in a single atomic word. The
shared broker waits for the worker startup eventfd rather than polling every
20 ms. Worker connection startup watches the listener, cancellation eventfd
and, where supported, the child pidfd. Older kernels retain bounded polling
for child exit. The compositor's individual-session bootstrap cadence is
unchanged.

A hidden shared EGL consumer defers importing a replacement pool and destroys
its previous imported views when it services the new generation. It retains
the independent still image; the deferred pool owns descriptor references.
An entirely unserviced output can retain its last imported/deferred generation
until its owning context is serviced again.

Pool telemetry records host-observed late frame arrivals with all producer
slots outstanding (including releases waiting on fences). Occupancy alone
does not trigger growth: that caused excessive reconfiguration in a stress
test. The existing sustained consumer backlog policy remains conservative.
This is not a calibrated decoder saturation measurement.

Interactive renderers can negotiate an optional control-plane heartbeat using
Init setting astrea.host.heartbeat=1, ReportState runtime tag
astrea.heartbeat.capability=1, SettingChanged astrea.heartbeat.probe and
ReportState astrea.heartbeat.reply with the matching nonce. A supported,
visible peer is probed after 10 seconds, with a 5-second reply deadline.
Hidden sessions suspend probes; legacy peers never acquire this timeout.
The probe verifies control-loop responsiveness, not GPU or browser paint
progress. Scene/Web source support lives in the Astrea Wallpaper Engine fork;
the currently packaged upstream renderer binaries must be rebuilt before
this extension can be used.

## Direct Wallpaper Engine (phase 4)

An explicit development session can select an installed Workshop project:

    TYPHON_WALLPAPER_ENGINE_PROJECT=/absolute/workshop/project
    TYPHON_WALLPAPER_ENGINE_ROOT=/absolute/provider/generation/assets/native/usr
    TYPHON_WALLPAPER_ENGINE_ASSETS=/absolute/wallpaper_engine/assets

The last variable is required for Scene projects. The project manifest
selects Scene or Web and resolves the packaged scene file. The installed
OWE binaries are launched directly; the Waywallen daemon is not in the
frame path. This is developer selection, not PluginRuntime authorization
or Eclipse catalog integration. Do not set a native-video or generic
external source at the same time. The existing provider remains the
default for ordinary sessions.

Both canvas-scalable renderers and media-bounded native video use the
transactional target negotiation. Initial settings can be supplied through
TYPHON_WALLPAPER_EXTERNAL_SETTINGS and typed initial properties through
TYPHON_WALLPAPER_EXTERNAL_PROPERTIES. The producer and direct consumer
FPS gate accept runtime FPS changes (1–60).

For live controls, set TYPHON_WALLPAPER_ENGINE_CONTROL to an absolute owned
regular JSON file. Publish revisions with an atomic rename, e.g.:

    {"revision":1,"settings":{"fps":"45","volume":"0"},"properties":{"waywallen.mouse_parallax":true}}

The properties map is translated to the upstream raw-property wire patches.
Every revision must carry the current intended overrides; omission does
not reset a prior override. The file worker checks for changes at 200 ms
intervals and reparses only a changed file. No read/parse occurs in the
EGL hot path. The file is optional; no control worker is created otherwise.
This temporary developer control surface will be replaced/extended by
the Eclipse/PluginRuntime integration. It is not a dynamic source switch.

Media feeds are opt-in:
- TYPHON_WALLPAPER_ENGINE_AUDIO_RESPONSE=1 enables the default sink monitor
  (not microphone), only for an active audio subscriber. A bounded worker
  captures 48 kHz stereo PCM via pactl/parec, maintains a 4096-frame window
  and offers only the latest snapshot at up to 20 Hz.
- TYPHON_WALLPAPER_ENGINE_MPRIS=1 enables playerctl metadata and timeline
  sampling on a background thread at approximately one-second intervals.
  The current implementation selects playerctl's default player. Cover art
  handling, player arbitration and event-driven native D-Bus integration
  remain to be qualified/refined.
- Unapproved subscription kinds are omitted from the applied set.
  Hidden sessions stop their media workers. No media feed starts merely
  because the compositor or a plugin has been installed.

Qualification: real NVIDIA EGL import of 100 Scene frames and 100 Web
frames, each through three target generations. A local Web fixture
demonstrated typed property update, FPS 30 -> 45 and mouse click by pixel
changes (red/green/blue). A separate local fixture demonstrated spectrum
callback and synthetic MPRIS properties in an isolated D-Bus session.
The packaged binaries predate the negotiated heartbeat source changes;
the fork must be rebuilt using its lito toolchain for end-to-end heartbeat
qualification. Physical session, scene-specific parallax, dynamic default
sink changes, MPRIS edge cases and comparative performance remain tests
for qualification. No production provider removal or cutover was performed.

## Phase 4 review hardening (supersedes the provisional media/control path)

The direct engine startup now resolves project metadata and calls the
PluginRuntime renderer resolver on the background startup worker. The resolver
checks the selected installed manifest's generation digest, capabilities,
renderer asset permissions and SHA-256, against the manifest verified during
installation. The new PluginRuntime command is:

    astrea-plugin resolve-wallpaper-renderer scene
    astrea-plugin resolve-wallpaper-renderer web

The direct engine host defaults to the installed CLI; a development build can
use TYPHON_WALLPAPER_PLUGIN_RUNTIME=/absolute/astrea-plugin. An optional
ENGINE_ROOT must match the selected generation, not override it. Full runtime
activation and dynamic source selection remain separate integration work.

Engine processes are started with bubblewrap, separate namespaces, a private
temporary home/runtime, read-only selected project and package, optional Scene
assets and explicitly allowed GPU devices. The host Wayland and session D-Bus
sockets are not mounted. Network is denied unless the signed manifest permits
it and TYPHON_WALLPAPER_ENGINE_NETWORK=1 is explicitly configured. Peer PID
authentication uses the sandbox child PID from bubblewrap's info pipe. Failure
is fail-closed; no automatic unsandboxed launch. This is an outer process
sandbox, not a proof of complete isolation from GPU driver vulnerabilities or
an enabled CEF-internal sandbox.

Scene was validated using the installed signed renderer in this profile.
The installed Web binary forces Ozone Wayland and therefore fails safely
without a host Wayland socket. The fork now has an explicit headless Ozone
mode selected by OWE_WINDOW_BACKEND=headless in the sandbox, with origin
checks preserved, and heartbeat replies from the main control/UI owner.
A rebuilt, signed Web package is required to qualify this path. The fork's
lito build tool is not installed on the development machine. The original
provider and active compositor were not changed.

Media:
* workers/media/build.sh /absolute/output builds typhon-audio-monitor, an
  independent native PipeWire capture worker. Select the test binary with
  TYPHON_WALLPAPER_AUDIO_WORKER or install it beside the compositor executable.
  The compositor does not link libpipewire. The worker connects to the default
  sink monitor, emits bounded 48 kHz stereo PCM and drops backpressured chunks.
  Capture is shared across authorized consumers, with bounded restart backoff.
  The old pactl/parec route is an explicit migration fallback only
  (TYPHON_WALLPAPER_MEDIA_LEGACY=1).
* MPRIS uses the existing zbus dependency, a persistent connection and signals
  for player arrival/exit/properties/seek, with timeline refresh at 1 Hz while
  playing. Multiple consumers share one feed. No playerctl process is spawned.
* Unrelated subscription changes preserve the media workers. Backpressured
  delivery preserves the latest metadata; PCM windows remain bounded.
* Control files use inotify on the parent directory, including atomic rename.
  Existing visible-session maintenance delivers pending updates; hidden
  consumers can replay on resume. No periodic filesystem read/parse.
* Heartbeat is checked even during continuous protocol traffic; maintenance
  can run independently of the frame gate. Pointer forwarding requires a
  pointer subscription. Direct restart intervals back off to 60 seconds,
  resetting after a stable session. Scalable canvas extent covers both
  output axes while retaining the producer's advertised reference ratio.
  Full layout/parallax qualification on mismatched aspect ratios is pending.

Tests: 32 host unit tests, 5 PluginRuntime tests, native shared audio (two
subscribers, graph source verified as Audio/Sink), native MPRIS/spectrum Web
fixture before the sandbox cutover, 100 sandboxed Scene frames, 100 native
video frames, shared video stress (1024 state changes, 12 resizes, adaptive
pool and reconnection). Full Typhon cargo check passed. Web sandbox GPU and
heartbeat remain blocked on rebuilding the fork. Physical outputs, final
media serialization tuning, performance measurements and complete
PluginRuntime/Eclipse lifecycle integration remain qualification work.

## P0–P5 efficiency and lifecycle qualification

Engine authorization allows 30 seconds; the full engine bootstrap allows
60 seconds, including a bounded eight-second sandbox identity/connect
stage. Interactive target transactions allow 12 seconds, with bounded
post-Bind progress grace. Native video retains its previous target and
bootstrap limits. Direct engine instances have an explicit scope cleanup
guard and a process-local admission limit of two engines. Each scope has
MemoryMax=4G, MemorySwapMax=512M, TasksMax=256 and CPUQuota=400%.
This is not a machine-wide resource budget; VRAM is not limited by these
cgroup properties.

The PluginRuntime resolver uses a shared generation lease, rather than
holding the registry-wide lock during full package hashing. Installation,
rollback and removal require the exclusive lease. Concurrent authorization
requests for the same renderer share one in-flight verification. A later
launch rehashes the package. No persistent metadata-only integrity cache
or fs-verity trust shortcut is implemented.

The optional TYPHON_WALLPAPER_ENGINE_CANVAS_AREA_LIMIT=1 policy caps
the proportional canvas pixel area near the output area. The existing
bridge rejects nonproportional extents, including for mode 2. Experimental
TYPHON_WALLPAPER_SCENE_NATIVE_CANVAS=1 requests therefore fall back to
proportional extents on rejection without blacklisting the selected format.
Both options default off. The area limit trades sampling density on one
axis for reduced memory. Qualification with a 360x640 simulated output
and the same Scene: 1138x640 pool 10616832 bytes vs 640x360 pool 3932160
bytes (62.96% reduction in declared DMA-BUF sizes). Both sampled 40
frames using real EGL fences. This is not a total VRAM or GPU timing
measurement.

PCM vectors are reused by the shared worker, which encodes each window
once. Each consumer queues the encoded body and patches only the
subscription revision. The wire still copies the bytes into its bounded
outbox. Media cancellation uses eventfd; MPRIS has no periodic cancellation
timer while paused. The native PipeWire worker emits bounded silence when
an already-streamed monitor enters PAUSED, but never masks failed startup.
The control watcher retries a missing/recreated parent and preserves
revision monotonicity. Scene heartbeat dispatches to the render mailbox
in fork source; the fork must be rebuilt to verify it.

Qualification: 33 isolated host unit tests and six PluginRuntime tests,
including single-flight verification, shared leases and watcher recovery.
Scene 100 frames across three target generations inside its scope; scope
cleanup observed with no units remaining. Native video 100 frames,
shared video stress with 1024 state changes and 12 resizes, shared native
PCM two subscribers. Full Typhon cargo check passed (unrelated warning).
Verified official lito 0.8.10 and 0.8.14 archives; 0.8.10 rejects the
manifest's enables field, 0.8.14 starts dependency acquisition but did
not finish the wavsen fetch in the bounded build attempt. The full fork,
Web headless, render-owner heartbeat and physical multi-output performance
remain unqualified. No production installation or compositor restart.

## Phase 5: managed per-output selection

PluginRuntime owns the desired selection document at
`$XDG_DATA_HOME/astrea/plugins/wallpaper-selection.json` (or the default
`~/.local/share` equivalent). It is schema-versioned, revisioned, bounded
to 256 KiB and 32 outputs, and persisted atomically with mode 0600.
The CLI supports:

    astrea-plugin wallpaper-direct-list
    astrea-plugin wallpaper-direct-set DP-1 /absolute/selection.json
    astrea-plugin wallpaper-direct-clear DP-1
    astrea-plugin wallpaper-direct-pause
    astrea-plugin wallpaper-direct-resume

Example native video selection:

    {"kind":"video","path":"/absolute/wallpaper.mp4","fps":30}

Example Scene selection:

    {"kind":"engine","project":"/absolute/workshop/project",
     "assets":"/absolute/wallpaper_engine/assets",
     "settings":{"fps":"30","volume":"0"},"properties":{},
     "permissions":{"network":false,"audio_response":false,"mpris":false,"pointer":true},
     "canvas_area_limit":false}

Web uses the engine kind and does not require Scene assets. The manifest
selects the renderer type; an arbitrary executable cannot be selected.
The renderer generation is authorized through PluginRuntime. Network
requires both the signed package permission and per-selection opt-in.
Optional pointer, audio response and MPRIS feeds are independently denied
by default. A paused configuration stays paused when selections are edited.
The CLI returns desired state, not an acknowledgement of the first displayed
frame. For update/removal/rollback, pause direct selections first; the
generation's exclusive lease remains the final authority until all direct
renderers have actually exited. Resume selects the installed generation.

One existing reactor inotify descriptor observes the selection document
and a runtime-directory notification file. A revision change publishes
immutable per-output bindings. Unchanged connectors retain their binding.
Selection changes are dispatched through the existing render owner channel,
which retires the old EGL stream, resets failure backoff and acknowledges
the new binding. The next visible draw launches the selected producer.
When a VT is inactive the switch remains pending until ownership resumes.
A failed launch does not silently fall back to an unrelated provider.
There is no new daemon or periodic configuration-file polling. With no
selected wallpaper there are no renderer/media workers or target pools.
The existing Paper/static wallpaper path is not migrated in this phase.

Managed selection is used when the selection document exists, with the
wallpaper runtime admitted at startup. An existing installed provider
normally admits the runtime automatically; a completely provider-free
session with runtime disabled needs a new admitted session to start
managing wallpapers. Explicit developer renderer environment overrides
continue to take precedence. In managed mode unspecified connectors are
off; legacy is an explicit selection, not a fallback. Native video
managed instances currently launch independently rather than entering the
developer-only shared video registry. Engine configuration/property edits
recreate only that output's renderer; they do not restart the compositor.
The live property patch API and runtime-applied status for Eclipse are
follow-up integration work.

Qualification: isolated registry CLI (independent connector state, atomic
0600 persistence, monotonic revisions, pause/resume, edit while paused,
rejected invalid input); 35 host tests and six PluginRuntime tests; native
video at 24 FPS -> signed Scene at 30 FPS -> Off, 40 EGL frames per source
in the same context with real release fences and zero residual scopes.
Full Typhon cargo check passed. This is an isolated transport/owner contract
qualification, not a physical-session or multi-monitor display test.
No installed registry selection, production executable or running
compositor was modified.

## Phase 5 review: P0–P3

The managed host cancels abandoned package verifications and coalesces
concurrent requests keyed by resolver and renderer kind. The last cancelled
waiter causes the verification process group to be killed/reaped. A
verification needed by another output is allowed to finish. The check
has a bounded 25 ms cancellation observation interval while authorizing;
it never runs on the EGL owner. Project and Scene asset mounts reject
broad system, runtime and sensitive user directories.

An engine scope holds its installed-generation lease and admission permit
until confirmed stopped. Unconfirmed cleanup quarantines these guards;
a subsequent engine admission retries cleanup. No quarantine polling
thread exists. The selected engine is still subject to the previous
per-scope limits; this is not a global VRAM budget.

Managed output phases distinguish Starting, FrameReady, Running, Stopping,
Stopped and Failed. Running is gated on the corresponding native wallpaper
revision reaching the presentation callback. Off waits for the directly
owned worker's cleanup token when one exists; shared/legacy Stopped means
this output has detached, not that other outputs or the compatibility
daemon have stopped. The generation lease remains authoritative for
mutations. The reactor publishes a small mode-0600 runtime status snapshot
only on state transitions; the PluginRuntime CLI
`wallpaper-direct-status` returns desired state and available runtime
status, rejecting stale PID/starttime snapshots. Pending cleanup status
uses a bounded 100 ms check. Failed inotify registration retries at two
seconds only while broken. The compatibility provider is suppressed on
session restore in direct-only mode and reconciled after explicit managed
selection changes. Provider reconciliation failure is reported separately
from persistence.

Managed video shares a producer only for identical source path, FPS,
DRM device, sync caps and format table. The existing independent fallback
and fixed-resolution opt-out remain. The reactor uses per-selection FPS.
The individual direct startup eventfd is published until the socket
becomes available; the reactor registration is replaced on FD change.
Existing maintenance still handles bootstrap deadlines.

Engine edits limited to FPS, volume, playback rate, mouse parallax and
compatible property patches can be sent over SettingChanged to the
existing renderer. Removing overrides, changing source, permissions,
canvas policy or startup-only settings recreates that output's renderer.
A patch is a request, not a producer acknowledgement of each property.
Native video FPS changes select a different shared producer key.

Qualification: 39 isolated host tests, eight PluginRuntime tests, managed
video -> signed Scene -> Off on one EGL context (40 sampled frames per
source), Scene FPS patch 30 -> 45 with unchanged connection, two-context
managed video stress (1024 state changes, 12 resizes, adaptive pool,
independent import-failure fallback, three reconnects), status CLI rejects
stale process identity. No production selection or executable modified.
Physical output presentation/status, arbitrary property semantics, Web
headless and rebuilt Scene heartbeat remain to be qualified with the new
fork. No comparative CPU/VRAM measurements were made in this review.

## Phase 5: Web renderer qualification (2026-12-01)

Candidate: signed development generation `0b79420661ce2401140aaf7fb45823cd62cd125f7de399f78e504528bdbfbe6a` (provider
`0.4.2+astrea.2`). Tested on NVIDIA RTX 3060 Ti through isolated EGL consumers,
not the active compositor session. The package is not installed into the
production registry.

- The CEF 158 private OSR broker intersects EGL formats/modifiers with Vulkan
  DMA-BUF importability and transfer/blit-source capabilities on the selected
  DRM render node. 24 of 48 combinations accepted. Driver discovery runs in
  a short-lived child; the persistent broker measured 914 KiB PSS with no
  GPU device descriptors.
- 40 host unit tests passed. PluginRuntime passed 9 unit/integration tests.
  Scene/Web/Off switch passed on a single EGL context. Scene is allowed to
  be static; its heartbeat and sampled frames passed.
- Accelerated and CPU paths each sampled 100 frames with genuine EGL acquire
  and release fences, a two-second pause (zero frames delivered), and resume.
  The accelerated resize test negotiated 320x180 -> 640x360 -> 320x180.
- The final filtered candidate repeated 100-frame accelerated and CPU tests.
  Scope CPU median: 10.06% vs 11.71% of one core; sampled aggregate PSS
  medians: 586.84 vs 590.08 MiB. These short, 640x360 fixture measurements
  are not a production benchmark; sampling is subject to concurrent load
  and process exit. Consumer readback is not included in renderer scope CPU.
- Injected broker and Web renderer SIGKILL within separate test-only scopes:
  connection failure observed; each scope removed. The test driver launched
  the same selection with its CPU retry override; 100 frames and heartbeat
  passed both times. This exercises failure detection and the retry override,
  not the complete NativeWallpaper retry scheduler on the physical output.
- CEF's documented OnAcceleratedPaint ownership rules prohibit caching or
  using its DMA-BUF resource after the callback. Retain the bounded fence wait
  and per-callback import; avoid import on slot backpressure. The bridge output
  uses DMA-BUF and real fences; the accelerated pipeline still performs a GPU
  copy/blit into an owned slot.

Remaining session-level qualification: NativeWallpaper automatic retry on
physical outputs, real multi-monitor hotplug, 1080p/4K workload measurements
(including per-process VRAM), representative Workshop compatibility and a
controlled baseline against Waywallen. No production installation or commit.

## Switch latency and retained transitions

Managed replacements keep at most one independent GL texture of the old
output. The active producer lease is retired **after** the one-time copy.
Off, output changes and owner destruction release the retained image; a
failed replacement retains the old image without reporting the replacement
as Running. Preview/snapshot capture still requires a valid current session.
There is no idle renderer pool or per-frame copy added by this policy.

Scene caches use a private writable leaf per generation, project, asset root,
GPU/driver, kernel and permission domain. A bounded 32-bucket store uses an
exclusive per-bucket lease and exact identity matching. Busy/unsafe caches
fall back to an ephemeral directory. Per-bucket idle budget: 32 MiB, 4096
entries, depth 16; unsafe or over-budget trees are discarded on access or
confirmed cleanup. This is an idle retention budget, not an online disk
quota. Web browser profiles remain ephemeral. Quarantined scopes retain the
cache lease until their cleanup is confirmed.

PluginRuntime's optional signed fs-verity digests permit a kernel-enforced
fast authorization path. Older packages/unsealed files retain full SHA-256
verification. Installing a new generation still requires stopped managed
renderers and the matching publisher key.

Qualification on NVIDIA RTX 3060 Ti, isolated EGL consumer at 640x360:
signed generation 0.4.2+astrea.3 authorization median 17.2 ms (Scene) and
17.9 ms (Web), versus 1.26 s previously. Aesthetic Gas Station first sampled
frame 1545 ms with cold cache, 810 ms with warm cache; 100 frames each.
Accelerated Web fixture first frame 3607 ms, 100 frames/90 distinct pixel
hashes. These are isolated startup measurements, not physical display
end-to-end times. Physical replacement and presentation tests remain needed.

Post-review rerun: 42 direct-host tests passed (4 hardware cases ignored
in the unit pass); explicit Scene cold/warm and accelerated Web 100-frame
GPU tests passed. First frame 1325 ms cold, 706 ms warm, 3215 ms Web.
Eclipse worker: 33 tests passed (1 ignored). PluginRuntime: 10 tests passed.
The isolated registry's 769 sealed files were checked with the kernel;
plain corrupted replacements and replacements with a different verity
digest were rejected, and writes to sealed files failed.
