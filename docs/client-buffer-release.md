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

## Current release policy (after the architectural review)

The external GPU-side handoff experiment was removed from the production
runtime. All Wayland releases keep the existing CPU completion / last-use
authority. TYPHON_GPU_RELEASE_TIMELINE is no longer consulted. The standalone
DRM transfer primitive and pending-fence hardware qualification are retained
for future work; no transfer or wakeup improvement is claimed.

Primary and overlay leases must acquire a shared KMS owner token at
construction. Terminal release checks the exact compositor BufferId;
the old conservative barriers remain. Overlay promotion verifies the
rendered buffer and commit identity. Direct retirement drops the replaced
physical owner before logical completion. The operational performance
snapshot reports kmsBufferRelease.owners and kmsBufferRelease.blocked.

Known explicit tokens group physical buffer uses by canonical import
identity and point. Deduplication of a release debt includes BufferId,
while terminal signaling waits for every registered physical use to
have completed its own proof. Reactivation invalidates readiness;
callbacks for each buffer are completed only after successful signaling.
The registry has inline storage for the common single-buffer token.
This is not universal DRM-object identity: independent exports of the
same syncobj remain ambiguous, and this does not solve arbitrary
noncompliant producer reuse or cross-point timeline ordering.

F_DUPFD_QUERY canonicalizes positive matches of the same open file
description; a bounded weak registry retains at most 256 original FDs.
A negative comparison never proves distinct kernel syncobjs.
The common sync-file merge helper is retained for Vulkan YUV.

## Historical experiment and qualification (not current runtime)

The sections below record the removed experiment and its measured
behavior before cleanup. Flag names and gpuTimelineRelease metrics
in these sections are historical, not supported runtime interfaces.

## Next steps

- **GPU-side release (experimental)**: `TYPHON_GPU_RELEASE_TIMELINE=1`
  enables fence import and transfer for a single-output explicit-sync release
  whose imported timeline has no other compositor references and no Wayland
  release callback. Normal composition, no-visual and deferred release leases
  share the implementation. Shared/live timelines, implicit sync, active
  tokens, multi-output, unsafe direct-KMS ownership and failed transfers keep
  the reactor path. A bounded list of nonblocking proof FDs preserves the
  last-use safety barrier without independently waking the reactor. This
  conservative proof is scoped to the imported timeline identity, not a
  general per-buffer ownership redesign. Independent imports can alias the
  same kernel syncobj (confirmed on NVIDIA); even an exclusive Rust Arc
  cannot prove otherwise. External imports now fail closed in the
  experimental handoff, with `unverifiedIdentity` telemetry. Admission
  records a per-commit release-point lease before synchronized caching and
  tracks non-increasing points per import without rejecting clients.
  `releasePointsAdmitted` and `releasePointsNonmonotonic` are live counters
  regardless of the experimental flag. This establishes provenance, not
  final renderer/KMS ownership. Persistent client transfers remain blocked
  until a last-use proof and alias policy are qualified.
  `astreactl --json performance` exposes `gpuTimelineRelease`: transferred
  obligations, fallback categories, avoided watches (not measured wakeups),
  retained proof FDs, capacity/safety fallbacks, and handoff service time in
  nanoseconds. Transferred obligations are not counted as CPU completions or
  fence signal-to-release timing samples. Default remains off pending A/B
  qualification. Real pending-fence test:
  `cargo test --features syncobj-qualification --test syncobj_gpu_release`.
- **Direct scanout with vsync off**: presents are quantized to whole
  refreshes because the plane holds the buffer until the next vblank.
  gamescope answers this with tearing/async flips. Typhon has a tearing
  policy, but xwayland-satellite does not forward `wp_tearing_control`.


### Per-use GPU and KMS evidence

With `TYPHON_GPU_RELEASE_TIMELINE=1`, resolved rendered scenes record
`(BufferId, commit_sequence)` keys against a shared completion sync-file
per frame. The bounded ledger retains at most 64 pending frame FDs and
4096 keys per frame; a missing or overflowed record is not proof of no
GPU access. Known overlapping dependencies are merged with the existing
coarse completion fence using the common Linux `SYNC_IOC_MERGE` helper.
Failures retain the original CPU path. Scene evidence over-approximates
normal draw use and does not yet cover every retained capture or conversion
consumer; it cannot authorize a persistent external handoff.

Primary and overlay KMS leases now carry a shared RAII buffer-owner index
from creation through worker ownership, presentation, retirement and
quarantine. The old global safety checks remain in place. The index also
protects exact buffer IDs in the last-use release path. It identifies
compositor BufferIds, not aliased DMA-BUF allocations.

`gpuTimelineRelease` additionally exposes buffer fence records, pending
frames, overflow, record/merge failures, matches, merges, merged release
leases, KMS owner count and structurally eligible persistent candidates.
The candidate count is not a count of transfers. The external alias guard
remains fail-closed. The hardware qualification merges two pending GPU
fences and attaches two points to the same persistent timeline; this
qualifies the kernel primitive, not the complete Wayland handoff policy.

### Terminal ownership hardening

The compositor owns a shared KMS buffer index across all heads. Primary and
overlay admission acquire RAII tokens from that index; terminal release,
last-use, deferred selection and timeline transfer consult the same index.
Retired direct primary ownership drops before logical release settlement.
KMS-blocked terminal obligations return to the deferred queue. A zero-owner
atomic fast check avoids locking the map for ordinary composited buffers.
Overlay promotion requires the exact BufferId and commit sequence from the
rendered scene, in addition to the existing geometry checks.

Admission provenance is now inline immutable metadata (no per-commit Arc
allocation); the larger point representation still requires measurement.
The frame currently being armed is not remerged with its own fence, and
completed prior evidence is pruned before merging. Experimental merged
fences do not change the original CPU fallback fence. External persistent
timeline transfers remain blocked.


### Renderer read evidence

The experimental ledger now records actual GLES draw submissions rather than
all surfaces in a scene snapshot. The per-render-job collector follows the
Atomic worker or synchronous render through final fence export. It observes
region and legacy/effect replay draws, lifecycle scratch captures and
lamp/squash replay, and screencopy cursor draws. Ordinary texture provenance
uses the bound resource's BufferId; direct external YUV uses its import key.
Vulkan conversion records the original source on successful submission with
a source completion fence; cached intermediate-texture reads are not counted
as original client-buffer reads. The EGL wait on the Vulkan completion fence
precedes the Atomic completion fence. Distinct uses are deduplicated by
(BufferId, commit_sequence), and ambiguous attribution and bounded-collector
overflow are exposed as telemetry, not silently treated as absence of use.

Evidence from successful rendered jobs is retained against their completion
fence. Failed/skipped jobs and GPU work outside this Atomic job scope still
use the pre-existing conservative release paths; this is not an exhaustive
cross-context ownership proof. External persistent handoff remains blocked.

### Positive timeline alias identification

Linux F_DUPFD_QUERY recognizes identical open file descriptions (including
SCM_RIGHTS/dup copies), but not independently exported descriptors of the
same DRM syncobj. This was verified on the native NVIDIA DRM device for
both binary and timeline export flags. A per-device bounded weak import
registry canonicalizes only positive matches, retaining at most 256 original
FDs while their timeline wrappers remain alive. No per-commit identity
syscall is added. Older kernels, comparison errors, and capacity exhaustion
fall back to ordinary independent imports. Release indexes now use stable,
non-recycled canonical import IDs rather than wrapper addresses. Canonical
aliases share the same admission high-water mark, active-token checks and
callback identity, and identical acquire/release timelines are recognized
by the existing conflicting_points check.

A negative comparison does NOT prove that kernel syncobjs differ. Separate
exports and future reimports remain ambiguous. Reuse of the same point,
including across buffers, also cannot be prevented by inspecting current
imports. The protocol recommends separate release timelines per buffer but
does not require monotonic or globally unique release points. The external
GPU handoff remains disabled; no new protocol error is introduced for point
reuse. This is a partial identity fix, not universal syncobj identity or a
complete last-use proof.


### Preliminary qualification — 2026-11-30

Native NVIDIA RTX 3060 Ti, i5-10400F, kernel 7.3.6-3-cachyos.
The running compositor is the previous release binary (2026-11-29);
it does not expose gpuTimelineRelease. Its binary and matching astreactl
were copied to /tmp/typhon-ab-before. Three consecutive 600-frame native
Wayland vkcube runs (800x600) produced 115.39, 119.44, 119.04 FPS,
median process CPU 31.85% of one logical core, weighted render CPU
857.2 us/sample. No new GPU release registry samples were observed.
86 historical registry samples had signal-to-release p50/p95/p99
19/52/131 us; these are cumulative, not controlled workload results.

Optimized isolated Rust microbenchmarks (7 repetitions, median):
KMS empty lookup 2.82 ns, occupied lookup 26.44 ns, acquire/drop
96.28 ns with no existing owner; inactive read hook 4.27 ns;
active hook 47.75 ns (32 keys). The collector with mocked resource lookup
and four draws/key costs 0.302/2.483/10.627/42.812 us per synthetic
frame for 1/8/32/128 keys. These are component costs, not end-to-end
renderer timings. They exclude FD retention, DRM merge, scheduling and
actual texture resource lookup.

Native DRM C microbenchmark: 7 x 2000 iterations per arm, interleaved,
already-signalled sync-file; median of per-run p50: CPU timeline signal
0.533 us, private temporary syncobj create/import/transfer/destroy
1.254 us. No latency or wakeup reduction is proven by this test.

Raw local results: /tmp/typhon-ab-baseline-runs.json,
 /tmp/typhon-ab-micro.log, /tmp/typhon-ab-drm.log (temporary paths).
No production A/B was possible in the live session: the new release
binary is not yet built/loaded and the headless backend does not
exercise the Atomic release registry. Require a controlled native
session on the new binary with flag off and on, matching workload,
plus a dedicated client that exercises the GPU release registry.
External handoffs remain blocked, so enabling the flag only tests
instrumentation/overhead rather than a production wakeup improvement.

### Native ON/OFF qualification — 2026-11-30

Same release binary SHA256 842057d21c376bc1b0e74c5a988960cdf1d8858848898c26d5cdfcd471f80551.
Three 600-frame Wayland vkcube runs at 800x600 per arm, separate
session restarts, direct scanout auto, Xwayland satellite.
OFF/ON median CPU 15.4484/15.6228 percent of one logical core;
median FPS 131.1641/131.1816. Weighted CPU rendering 460.43/460.87 us.
ON recorded 8333 buffer/frame keys, 8699 scene reads, 4710 capture reads,
2121 admitted release points, zero unresolved reads, record failures or
collector overflows. No lifecycle or YUV reads in this workload. Both arms
observed zero GPU release registry leases and zero transfers, so this is
read-tracking overhead qualification, not proof of a release latency or
wakeup improvement. Small differences are within run-to-run variation;
session conditions are not perfectly controlled. Raw runs in
/tmp/typhon-ab-off-runs.json and /tmp/typhon-ab-on-runs.json.

### Native release queue qualification — 2026-11-30

With the experimental flag active, temporarily selected release=present
(to route work through the GPU release registry rather than early last-use).
One 1200-frame vkcube Wayland run at 800x600 completed at 134.24 FPS.
1269 leases examined and 1330 admitted points rejected by the external
identity guard; zero transfer failures, admission conflicts, merges or
watch avoidance. Registry measured 1269 fence waits (mean 682.52 us),
release services (mean 9.63 us), and signal-to-release intervals (mean
14.53 us). Eligibility/merge examination mean 2.72 us/lease.
Restored release=early after the test. Five short open/close vkcube runs
passed with 6140 scene reads, 2521 capture reads, no unresolved reads
or overflows, but zero lifecycle-classified reads. The 10 precapture
state tests and one GLES integration test passed; the latter uses SHM,
so it does not establish live DMA-BUF lifecycle read attribution.
Raw native results: /tmp/typhon-qualification-present.json and
/tmp/typhon-qualification-lifecycle.json.
Vulkan/GLES bridge qualification (fresh build with vulkan-yuv-qualification):
2/2 passed on renderD128, linear and block-linear NV12/P010, 12 pixel
checks across full/limited range, correct output and one reused pool slot
per format/modifier fixture. Warm submission 53–115 us. The live native
session has no experimental YUV admission flags; these isolated bridge
tests do not exercise prepare_committed_surface read attribution or the
Atomic release registry. Native YUV/lifecycle attribution and external
timeline handoff remain unqualified.


### Cleanup validation

The final cleanup removes the experimental render/transfer plumbing.
Frame consumption: 84 passed (including distinct buffer proof
obligations for a shared point with independent GPU leases and KMS
retirement), explicit sync: 48, DRM syncobj: 13, KMS index: 1,
precapture state: 10, GLES integration: 1, callback/index/schema: 3,
GPU release registry: 42, direct scanout: 58, overlays: 6,
presentation damage: 12. All selected regression executions passed.
The preserved pending-GPU-fence hardware fixture also passed on NVIDIA
(re-run of the already-built primitive test). Final Vulkan YUV cargo
check and git diff --check passed. These tests validate the conventional
release path and the kernel primitive, not an external GPU handoff.
Post-cleanup native performance needs a new session with the final binary.


### Final native validation — 2026-11-30

Running binary SHA256 4e5ca6d86f3b4ab90a122a081ba8c402a8381ffd44eba6abebeb3db7d7ee9bbc,
verified against target/release/oblivion-one after the user's restart.
The new kmsBufferRelease telemetry is present and gpuTimelineRelease is absent.
Three 600-frame native Wayland vkcube runs, 800x600, all exit 0:
median FPS 130.89, process CPU 15.29% of one logical core,
weighted CPU render 440.27 us, median native cycles 6098.
Previous experimental OFF/ON: 131.16/131.18 FPS, 15.45/15.62% CPU,
460.43/460.87 us CPU render, 6115/6127 cycles.
Separate session restarts and uncontrolled desktop activity prevent
attribution of these small changes solely to the cleanup.
With release=present, a 1200-frame run completed at 134.96 FPS;
1262 samples, mean fence wait 691.06 us, service 10.14 us,
signal-to-release 15.19 us. No KMS blocks in this composited workload.
Restored release=early. No production external GPU handoff is claimed.
Raw results: /tmp/typhon-ab-clean-runs.json and /tmp/typhon-ab-clean-present.json.
