# Direct Scanout — P0 architecture audit

Audit date: 2026-12-08. Typhon HEAD: ebde068c, with existing uncommitted
changes preserved. Reference checkouts in Bench/Material:
KWin a950b9b717 (2026-11-05), Mutter 432c167 (2026-10-28),
Gamescope 5660396 (2026-11-13). This is a source audit, not a performance
ranking or a new hardware qualification.

## Baseline

The running atomic backend reports direct policy auto, healthy KMS worker,
VRR auto, and 7,033 direct presentations, 7,042 accepted candidates out of
7,056 checks, no import failures or real submission rejections, and 11
entries/exits. The current desktop scene is not eligible. These are cumulative
runtime counters, not a controlled workload or a scanout coverage percentage.

## Comparative findings

- Typhon: scene coverage, effect and physical presentation identity proofs
  (compositor/state/direct_scanout.rs); reuse of positive decisions only inside
  the same cycle; explicit output transaction/lease ownership, fixed and
  variable reservations, fallback after real rejection; bounded positive
  validation cache and framebuffer import cache; allocation feedback lifetime
  and mixed-pool recovery. Multi-overlay matching and split primary support
  exist, but the primary direct path is not a general plane optimizer.
- KWin: compositor.cpp prepareDirectScanout and drm_egl_layer.cpp
  earlyScanoutChecks support compatible-device checks, source/target rectangles,
  plane rotation and color-pipeline offload when hardware permits; combined
  layer preparation followed by output testPresentation. Typhon currently
  requires equal buffer/output sizes and opaque RGB8888 in its production
  scene gate. Scaled probing is not production support.
- Mutter: meta-compositor-view-native.c checks overlapping software cursor,
  KMS CRTC, shadow framebuffer and color state; meta-onscreen-native.c
  direct_scanout assigns a native frame and posts through the ordinary native
  frame queue. Compare unified queue failure recovery, not old synchronous
  implementations.
- Gamescope: DRMBackend.cpp drm_prepare_liftoff uses libliftoff for joint
  plane allocation, sets geometry, alpha, blending and color properties and
  caches layout EINVAL failures outside modesets. The inspected implementation
  rejects layouts needing partial composition. Typhon has a different split
  composition path and conservative positive validation; neither proves a
  performance advantage without equivalent tests.

## Prioritized work

1. P1: measure scene decision/coverage costs; examine indexed source lookup
   instead of a linear surface search, repeated window resolution, and
   generation-keyed structural proof reuse. Keep exact per-publication,
   pending-work, lock, effect and physically presented state validation.
2. P2: instrument synchronous exact-presentation TEST_ONLY calls in
   scanout/atomic_egl_gbm/direct.rs. The cache-miss closure calls KMS directly
   without updating direct test counters; the worker counters do not cover
   that call site. Separate import lookups/hits from actual imports. The
   eight-entry positive cache updates recency on record_success, not contains;
   measure cursor-key churn and cache pressure before changing policy.
   Consider bounded negative caching only for deterministic, exact-state
   failures with appropriate epoch invalidation, never transient busy/errors.
3. P3: current DirectSyncReadiness expects already-published acquire-ready
   content, passes no input fence and selects out-fence/pageflip release
   semantics. Audit release lifetime and actual device compatibility (currently
   passed as true at the direct call site), before considering early admission
   with an unsignaled fence. Preserve NVIDIA scanout allocation safeguards.
4. P4: measure publication-to-admission, validation, worker enqueue, ioctl and
   pageflip latency separately; evaluate moving cache-miss KMS qualification
   off the presentation thread without introducing concurrent KMS ownership.
5. P5: verify fallback damage invalidation and transition liveness; exercise
   fullscreen video, popup/notification, software cursor, capture, lock and
   mixed-pool recovery. Four distinct qualified publications are currently
   required after an unqualified buffer; do not weaken without hardware proof.
6. P6: validate variable and fixed reservation ownership with VRR,
   tearing modes, adaptive hold and triple buffering; do not count direct
   frames as renderer work.
7. P7: qualify source/target geometry, formats, transforms and color pipeline
   support independently; extend exact validation keys with every added
   property. Evaluate unified primary/overlay/cursor assignment and partial
   composition against bandwidth/z-order/color constraints.
8. P8: optimize measured hot-path costs; avoid unnecessary allocation, polling
   and redundant commits, including debug message construction if present in
   profiles. Verify disabled path overhead.
9. P9: run targeted tests and hardware A/B matrix on the same driver, output
   mode, client, workload and refresh rate. Report scanout coverage,
   presentation latency p50/p95/p99, misses, CPU/GPU cost, validation/import
   hit ratios and transition failures. Use bin/qualify-presentation and
   direct_admission tracing; add scaled, mixed pool, capture and multi-output
   cases. No claims of overall superiority without controlled evidence.

P0 changes documentation only. Existing dirty source files were not modified;
no new runtime test, rebuild or benchmark was performed.

## P2 implementation follow-up

The positive cache now touches recency on successful lookup, checks the newest
entry first, and evicts before inserting into a full cache. Capacity stays at
eight; key semantics are unchanged. Failed TEST_ONLY results remain uncached:
the complete transient KMS state and failure permanence are not represented by
the current key. Cache hits do not allocate a test pageflip token. Each actual
synchronous TEST_ONLY attempt contributes to the existing attempt, rejection
and timing counters. Doctor distinguishes lookup attempts, cache hits,
successful uncached imports and validation cache misses. Single-plane DMA-BUF
image keys store the layout inline; multi-plane keys retain exact equality.
Hardware hit rates and latency gains require a controlled A/B measurement.

## P3–P8 implementation follow-up

- P3: a synchronization contract requiring an input fence now fails closed
  when no owned input FD is available, even if the plane has IN_FENCE_FD.
  The production path still accepts only published, acquire-ready content.
  Early submission of unpublished/unsignaled client content is not enabled.
- P4: evaluate fullscreen policy from one metrics snapshot instead of up to
  three. Client-overlay TEST_ONLY diagnostics no longer run in the default
  direct primary admission path; opt in with TYPHON_DIRECT_OVERLAY_PROBE=1
  when diagnosing hardware. Exact primary validation remains mandatory;
  synchronous primary cache misses have not migrated to the worker.
- P5: after a worker rejection, require a composed recovery presentation
  before attempting another direct submission. The fallback tracker retains
  ownership of recovery until the composed pageflip or explicit teardown.
  Independent cursor service cannot mask the composition requirement.
- P6: variable direct reservations require confirmed AdaptiveSync, reactive
  double pacing and non-overlap ownership; otherwise use a valid fixed
  reservation or decline admission. Client commit timing still prohibits
  variable direct ownership.
- P7: seed the matching with compatible physically presented overlay
  assignments, then augment unmatched candidates. Maximum cardinality is
  checked against an independent oracle across 512 graphs and 64 preference
  combinations per graph (32,768 cases). Scaling/rotation/color offload for
  the primary plane and a joint primary/overlay solver remain unqualified.
- P8: transfer candidates from the inspection rather than cloning their
  DMA-BUF handles. Supply presentation samples and sampled surface IDs as
  iterators instead of constructing temporary Vecs. Distinguish the missing
  input fence payload and reservation-unavailable blocker bits.

Validation: native direct filter 335 passed, 4 ignored; overlay filter 57
passed; VRR filter 95 passed; library direct scanout filter 67 passed. Filters
overlap. No new physical GPU measurements, compositor restart or deployment
were performed. The audit describes implemented increments, not proof of
complete hardware feature parity or latency improvements.

### P8 follow-up: shared DMA-BUF plane storage

DMA-BUF handles now share immutable plane metadata and FD ownership through
an Arc slice. The constructor validates the supplied planes directly, rather
than allocating a separate descriptor vector. Cloning a handle is constant
work (one Arc reference increment, no plane allocation), including
multi-plane buffers. The initial conversion from Vec to Arc storage still
allocates and may move the planes; this is not a claim of allocation-free
buffer registration. A separate DmabufPlane clone keeps its existing FD
ownership semantics. A regression test checks shared storage and FD lifetime
for one through four planes.

Direct framebuffer import uses inline storage for the at-most-four plane
descriptors and unique GEM handles. Existing validation, exact cache keys,
lease ownership and ordered framebuffer/GEM cleanup are unchanged. This
removes two heap allocations from successful imports, not the allocation of
the framebuffer owner or kernel resources. Performance impact on the physical
GPU is not measured by these structural changes.

## P9 final source review and regression validation

Recovery was strengthened after reviewing the P5 scheduler integration:
the fallback tracker now independently requests primary repaint, bypasses
VRR secondary holds, and forces full primary damage, including if admission
fails within the current cycle. Recovery frames do not promote hardware
overlays or advertise direct equivalence. The tracker is settled by the
existing composed pageflip path or explicit teardown; ordinary steady-state
direct frames do not acquire recovery work.

Validation on the existing worktree:
- Native direct filter: 336 passed, four unrelated wallpaper/audio tests ignored.
- Presentation cycle: 10 passed; overlay: 57 passed; VRR: 95 passed.
- Deduplicated native tests across those filters: 477 passed.
- Library Direct Scanout: 67 passed.
- Optional vulkan-yuv feature compiled; eight buffer identity tests passed.
- Qualification matrix dry-run: 18 combinations, exit 0.
- git diff --check passed; existing unrelated edits retained.

Scope: software regression review complete for the implemented increments.
This is not a physical hardware requalification. No new binary was installed,
no session was restarted, no controlled end-to-end latency or scanout coverage
benchmark was run. Early input-fence submission, worker-side primary
qualification, and primary scaling/rotation/color offload remain separate
engineering and qualification work. Existing local modifications were part
of the tested worktree, not committed by this review.

## Second-generation direct presentation: P13/P14 increments

P14 replaces purely cardinality-based overlay allocation with a bounded exact
subset solver. Its lexicographic objective is maximum compatible plane
cardinality, visible destination pixel area, then retained physical
assignments. It returns the existing assignment when all candidates are
matched and all compatible preferences retained; otherwise it solves at most
256 subset states with up to 16 distinct planes and eight candidates. Outside
those limits the existing augmenting-path matching remains the fallback.
It is still an overlay-only solver, not a joint primary/cursor/color solver.
Pixel area is a proxy, not a measured bandwidth or GPU-power cost. A separate
exhaustive oracle checked 512 three-by-three graphs with three weight vectors
and three preference vectors (4,608 cases).

P13 adds a four-entry, 80 ms bounded negative cooldown on real synchronous
TEST_ONLY EINVAL. Raw kernel errno is preserved in AtomicKmsError. The
cooldown matches the exact allocation and confirmed mode contract, never
pins buffers, is not used with live overlay ownership, is not extended by
lookup, and does not schedule extra timers. Positive success and output
invalidation remove corresponding evidence. Doctor and performance traces
report suppressed tests independently of real ioctl attempts. This is a
short fallback heuristic, not a permanent unsupported-layout verdict.

Validation: native direct 339 passed, four ignored; overlay 59 passed;
KMS ioctl library 4 passed. Initial test used a library-private test
constructor; corrected to use BufferIdAllocator. No physical measurement or
deployment. P10/P11/P12/P15/P16/P17/P18 and joint allocation remain open.

## P10 — worker-owned direct primary qualification

The default direct-primary admission path no longer issues synchronous
TEST_ONLY ioctls. It imports the candidate, checks exact positive evidence
and bounded negative cooldown, and transfers the frozen transaction and
lease with an explicit Required/Skip test policy. The worker already owns
TEST_ONLY, real submission, failure rollback and pageflip sequencing.
Primary-only positive evidence is not used to bypass tests on overlay
retirement. A candidate matching current visual content is not a no-op
when it still requires a test, and duplicate pending jobs restore their
obligations rather than claiming an unproven no-op.

Success evidence is published only after actual worker testing and real
submission, matching the output, epoch, CRTC, mode, content type and cursor
assignment, without a fused cursor sidecar or overlay change. Reactor-side
publication also checks current output and overlay ownership. Exact worker
TEST_ONLY EINVAL returns feed the P13 cooldown; no cache entry is inferred
from transient errors or a different bundle. Cooldown suppression is
distinct from an actual ioctl failure in diagnostics.

The previous synchronous sequence could try several presentation modes
within one admission. The worker path instead keeps the descriptor immutable:
a rejected test recovers through composition, and subsequent admission can
select a weaker mode if the exact cooldown still applies. Different
allocations or confirmed states need independent evidence. Optional
diagnostic overlay probes remain explicitly opt-in; PRIME import and
AddFB2 still execute in the reactor. No unsignaled-acquire submission yet.

Validation: native direct 342 passed (4 ignored), KMS worker 241 passed,
VRR 95 passed. Final direct-filter rerun 342 passed. Initial borrow-checker
error was corrected by computing overlay state before disjoint field
borrows. Tests include unproven same-content admission, weaker-mode
selection and exact worker evidence rejection for mismatched bundles.
No new hardware qualification, deployment or latency benchmark.

## P11 — acquire-fence transport foundation (publication integration pending)

Export a materialized DRM timeline point to an owned sync-file via a private
temporary binary syncobj. Missing points fail without waiting for submission;
export does not signal the source or retain the temporary handle. The
qualification helper accepts an owned sync-file only with compatible device,
atomic backend and IN_FENCE_FD capability; invalid descriptors fail closed.
The DirectPrimaryLease transfers the FD to the immutable worker job.
Fenced direct jobs require actual TEST_ONLY with their fence, cannot use an
async pageflip that drops the fence, and cannot seed or reuse the persistent
primary-only validation cache. Enqueue verifies the FD contract before
execution; successful submission retains the existing fence consumption and
pageflip ownership rules.

The production scene candidate path STILL requires published acquire-ready
content. This is intentional: admitting unpublished client content requires
a separate pending-tree reservation with exact lifetime, order, damage,
protocol obligations, renderer/capture exclusion and cancellation/timeout
semantics. A never-signaled client fence must not indefinitely occupy the
physical KMS lane. NVIDIA allocation feedback qualification remains intact.
No early unpublished scene publication or real unsignaled-fence pageflip
has been enabled or qualified.

Validation: direct 344 passed (4 ignored), KMS worker 242 passed,
syncobj library 20 passed; required hardware smoke test
TYPHON_REQUIRE_SYNCOBJ_ACQUIRE_TEST=1 passed on the available DRM device
(missing point rejects; signaled point exported and reimported after source
destruction). The smoke test does not exercise an unsignaled materialized
fence or actual atomic presentation. No deployment or session restart.

### P11.2 — bounded pending allocation preparation

A pending-tree reservation identifies the exact tree, surface lifetime,
commit, acquire dependency and buffer, expiring 16 ms after receipt without
renewal. It is available only for one root attachment with one eventfd-backed
unready acquire and no predecessors, FIFO/timing or partial-present hold.
The source must be an opaque, identity-mapped DMA-BUF with an explicit
release point. Current publication/lifetime checks are repeated on observation.
The reservation is metadata, not a lease, and does not consume callbacks,
signal a release, publish pixels, or claim a physical KMS opportunity.

An opt-in scheduler path (TYPHON_DIRECT_PENDING_PREPARE=1) may pre-register
the exact allocation through the existing bounded framebuffer cache when
the sole fullscreen source is blocked on pending work, the KMS lane is
idle, and rendering is not scheduled. It requires scanout allocation
feedback and compatible plane format/modifier and dimensions. The retained
record deduplicates repeated attempts and is cleared on output invalidation
or DRM teardown. Cache entries are ordinary weak-identity allocation
registrations; they do not pin protocol ownership or confer permission
to scan out. Normal publication and admission remain authoritative.
The 16 ms limit bounds admission of preparation, NOT the duration of
DRM import ioctls. Driver latency and hit rate require real A/B testing.
No speculative import by default. The renderer and capture never consume
the unpublished reservation; no additional timer or worker queue slot.

Validation: cargo check --bin oblivion-one succeeded; 66 surface-tree
tests passed, including the two new expiry/lifetime/cancellation tests.
Initial new fixtures used an inconsistent buffer sequence and were corrected.
Actual unsignaled-fence KMS submission remains disabled and is not covered by
this increment. Future work: a reversible pending-tree presentation owner
with publication-at-readiness ordering, exact callback/damage settlement,
and bounded fence handling before irrevocable atomic submission. No
deployment, real scanout benchmark, or session restart.

### P11.3 — reversible preparation handoff and irreversible submit guard

The pending preparation record keeps only a weak reference to a newly
registered framebuffer. Speculative registration never evicts production
entries, refreshes an existing entry, or occupies the last free cache slot.
It starts with the coldest recency and is promoted by the normal lookup.
Only a fully published, independently qualified candidate with the exact
surface lifetime, commit sequence and allocation, within the reservation
deadline, may consume the record. A reuse is counted only for the exact
imported framebuffer instance (not a recycled numeric framebuffer ID).
No callback ownership or physical queue permit is acquired speculatively.
Expired/mismatched records cannot bypass normal admission. The cache
remains bounded, and session invalidation clears the reservation.
Doctor separately exposes pending_prepare_imports, pending_prepare_reuses,
and pending_prepare_failures; reuse is not a presentation count.

A direct-primary job with a client acquire FD now rechecks the frozen lease
contract and successful sync-file completion immediately before real atomic
submission. This is nonblocking. Pending, invalid, failed or mismatched
fences are rejected via the existing worker failure/recovery path instead
of transferring an indefinitely pending client fence to DRM. No signal is
manufactured and no timeout extends the physical reservation. Composited
render fences retain their existing behavior.

Design constraint: Linux DRM IN_FENCE_FD makes the kernel wait for the
fence; TEST_ONLY validates the sync-file, not its eventual completion.
The generic atomic API does not provide a portable cancellation guarantee
after an accepted nonblocking commit. A userspace 16 ms expiry therefore
cannot safely bound a stalled hardware commit. See Linux DRM/KMS
documentation, explicit fencing properties and atomic commit semantics:
https://www.kernel.org/doc/html/v6.19/gpu/drm-kms.html
The requested unrestricted early real submission of unpublished content
is deliberately NOT enabled. It needs a demonstrably bounded/cancellable
driver contract and separate unpublished-content ownership integration;
the P11 experimental alternative prepares metadata before acquire and
hands off after ordinary publication. No claims of reduced physical
latency without A/B measurement. TYPHON_DIRECT_PENDING_PREPARE=1 is still
opt-in; production default unchanged.

Validation: native direct 347 passed, 4 ignored; KMS worker 243 passed.
The direct suite ran with TYPHON_REQUIRE_SYNCOBJ_ACQUIRE_TEST=1, verifying
the final guard with a successfully exported signaled sync-file from a
real DRM render node. The two new cache tests check weak ownership,
deduplication, spare-slot protection, cold eviction and exact reuse.
Initial binary test compilation used a library test-only constructor;
corrected to open render nodes through the public DRM-device constructor.
No unsignaled hardware pageflip, install or session restart.

## P12.1 — exact primary geometry offload (experimental)

TYPHON_DIRECT_GEOMETRY=1 enables full-output primary-plane scaling and
integer-pixel cropping for independently eligible opaque DMA-BUF scenes
with identity buffer transform and scale. The effective viewport must
map exactly to the output. Invalid bounds, fractional crops, transformed
buffers and incompatible viewport destinations fall back to composition.
The existing allocation-feedback and scene-coverage gates remain intact.
Virtual resolution disables this experiment; default remains off.

The candidate key, validation key, direct lease and KMS job carry exact
source/destination geometry. A crop change is new visual content even
with an unchanged allocation/content epoch. Required TEST_ONLY and real
submission share the same combined primary/cursor/overlay request
construction. The job rejects inconsistent geometry or geometry on a
plane-only/async commit. Each composited primary freezes the current
identity geometry rather than reusing a worker-startup mode snapshot;
this restores source offsets, size and destination after leaving an
offloaded assignment, including across runtime modesets.

In the opt-in mode async direct flips are disabled and full geometry
properties are written on synchronous primary updates. This is a
conservative initial contract, not a measured hot-path optimization.
Confirmed geometry delta elision, rotation/reflection, fractional
sampling and buffer-scale support are subsequent work. No real
hardware scanout qualification or deployment was performed.

### P12.2 — transformed primary geometry and confirmed deltas

The opt-in geometry path now derives its raw source rectangle from the
same SurfaceBufferMapping used by the renderer. All eight Wayland
orientations map to DRM counterclockwise rotation and source-axis
reflection, with reflection applied before rotation. Integer buffer
scale is supported when the protocol mapping is valid; fractional
logical coordinates may be accepted only when every raw crop boundary
is an exact integer. No outward rounding of the source rectangle.

Primary rotation bitmask capabilities are discovered from DRM property
enum bit positions. Unsupported transforms are rejected before import,
and supported combinations still require exact atomic qualification.
The geometry value carries the rotation bitmask through the candidate,
validation cache, lease and immutable worker payload. Identity geometry
restores normal rotation on the return to composition. Transformed
overlays are deliberately rejected; this is primary-plane offload only.
Equivalent alternative reflection encodings are not yet negotiated.

The worker now carries the geometry into the in-flight record and
publishes its proof only on the matching pageflip acknowledgement.
An exact proof in the same output/CRTC/epoch, with synchronous mode
and no required TEST_ONLY, can omit 9 mandatory geometry writes and
up to two optional rotation/damage writes. The existing invalidation
and disarm rules apply. A plane-only pageflip conservatively drops the
geometry proof, and a required test always writes full geometry.
No extra heap allocation, timer or queue operation for the proof.

The feature remains opt-in via TYPHON_DIRECT_GEOMETRY=1, with direct
async flips and virtual-resolution coexistence disabled as in P12.1.
The renderer's crop/orientation equivalence is tested against the
DRM coordinate transform, not a physical display color/pixel capture.
No hardware support, latency or GPU-power improvement is claimed
without qualification.

Reference: Linux DRM KMS rotation property and drm_rect_rotate:
https://dri.freedesktop.org/docs/drm/gpu/drm-kms.html
https://github.com/torvalds/linux/blob/master/drivers/gpu/drm/drm_rect.c

Validation: library direct-scanout 70 passed, DRM/KMS 99 passed,
native direct 350 passed (4 ignored), KMS worker 245 passed; opt-in
fullscreen crop integration passed. All eight transformations were
compared at two integer scales against renderer UV coordinates.
The rotation test verifies advertised bit positions and normal-state
restoration. The worker proof test rejects changed geometry, required
tests, absent geometry and a different output epoch. Initial check
identified a missing policy import, corrected before the final suites.

### P12.3 — exact transformed overlay candidates and split coverage

Under the existing TYPHON_DIRECT_GEOMETRY=1 experiment, a non-identity
overlay candidate can carry an exact raw crop, transform and output
rectangle derived from the common Wayland surface mapping. Initially
limit this to intrinsically opaque RGB and complete unrounded window
destinations: scaled sampling of a partial ARGB opaque region or rounded
interior is not independently qualified. Legacy 1:1 rounded windows
retain their existing aligned inward crop. Never align a transformed
destination by pretending its coordinates are raw buffer coordinates.

The reactor independently validates source bounds, integer sampling
boundaries, rotation and output bounds. Solver edges now require plane
format/modifier and advertised rotation compatibility. Scaler range,
driver-specific alignment and shared hardware bandwidth are still
validated by the exact combined atomic TEST_ONLY, not inferred from
static support. Rotation is included in the overlay property writes,
including restoration to normal, and batch preflight checks transform
support before appending any overlay assignment.

For opt-in split primary, the physical coverage complement uses exact
destination rectangles. The required attachment contract preserves the
entire source/transform/plane/framebuffer assignment; a changed crop
or rotation cannot satisfy it. Independent refresh and equivalent
primary retirement stay restricted to legacy overlays. The optional
combined-test cache now scopes its proof to confirmed primary geometry
as well as the full overlay assignment. Existing safety gates for
effects, geometry/scene lifetime, allocation feedback and capture stay
in place. Corrected potential unsigned overflow in alignment rounding.

No installation, real KMS scanout or GPU-time measurement. Default
production promotion remains unchanged, and this is not a claim of
driver support for every transformed assignment.

Validation: library overlay 50 passed, opt-in transformed scene 1 passed,
native overlay 61 passed, KMS worker 246 passed, native direct 351 passed
(4 ignored), primary coverage 6 passed. The new tests verify exact
transformed crop, output/source bounds, per-plane rotation capability,
preflight without partial assignments, exact split coverage and cache
invalidation on primary/overlay geometry changes. Initial compile caught
a missing geometry import, corrected before the final suites.

### P14.2 — scoped joint-bundle rejection and bounded subset recovery

Replace the worker-wide 500 ms optional-overlay cooldown with four inline
negative entries, each expiring after 80 ms without lookup renewal. Record
only actual TEST_ONLY EINVAL on an exact optional composed bundle. The key
requires confirmed presentation proof, a presented composed base in the
same allocation pool, stable cursor preservation, output/CRTC/epoch,
clock and color revision, base and target primary framebuffer/geometry,
presentation mode, content type, fence presence, confirmed overlay
assignments, and sorted target overlay writes with attachment buffer
identities. No client lease is retained. Unknown evidence, cursor-sidecar
updates, incomplete primary and larger batches are not cached. A hit
drops optional attachments but still requires TEST_ONLY of the resulting
complete primary and detaches. It never authorizes an untested commit.

When a full optional batch fails, allow at most one intermediate N-1
subset retry if warm measured dispatch history and the binding deadline
permit it, then full-composition fallback. Prefer removing a transformed
attachment with high source area, otherwise the smallest destination
area. This heuristic relieves potential shared scaler pressure without
discarding all but one overlay. Preserve all existing detach writes.
Required split coverage cannot use this fallback. The actual combined
atomic test remains authoritative.

Expose negative records/hits, subset retries and full fallback counts in
KMS performance snapshots and traces. No new timer or worker wakeup.
This is joint-bundle recovery, not yet a global allocator that migrates
primary/cursor roles or enumerates all possible assignments. Cache hit
rate and cost proxy need physical measurements. No installation or reboot.

Validation: KMS worker 248 passed, overlay 62 passed, direct 351 passed
(4 ignored). New unit tests verify cache scoping, bounded expiry, buffer
identity and subset lease ownership. Initial ambiguous SmallVec type was
corrected. Tests use the existing dirty working tree.

### P14.3 — multidimensional bounded assignment

The overlay graph solver now optimizes lexicographically: maximum
cardinality, maximum covered destination area, minimum number of scaler
users, minimum transformed attachments, minimum summed source area,
maximum exact pageflip-confirmed allocation/geometry matches, then
maximum retained surface assignments. Axis-swapping rotations correctly
swap the raw dimensions when identifying scaler use. Live assignment
evidence is a ranking preference, never proof of a newly combined atomic
bundle. These area/transform proxies are not calibrated bandwidth,
scaler topology, power or GPU-time models; cardinality and coverage
still take precedence over the resource proxies. The P14.2 worker
rejection cache stays separate and authoritative TEST_ONLY is unchanged.

One-candidate and fully retained assignments have direct optimal fast
paths. For other cases the initial maximum-cardinality matching remains
the fallback outside eight candidates / sixteen planes. Within those
limits the subset DP has at most 256 states, with a packed edge rank
and packed assignment. Precompute edge ranks per plane and skip subsets
below the best known cardinality. The augmenting-path scratch space
also holds sixteen visited planes inline; no heap allocation in this
bounded solver. This is still an overlay assignment solver, not dynamic
migration of DRM primary/cursor roles.

Validation: independent exhaustive enumeration across 512 three-by-three
graphs, eight cost variants and three preference vectors (12,288 cases)
matches the new lexicographic optimum. Legacy cardinality/retention and
weighted coverage oracles remain. Tests use the existing dirty tree.

Isolated optimized microbenchmark on Kaiser: extracted the before/after
solver functions with the same SmallVec dependency, black-boxed inputs
and outputs, equivalent assignment results for each workload, warmup
and median of five alternating rounds. Stable cases use all planes
retained; contended cases use eight candidates with all four or seven
planes compatible. Weights increase by 1000 per candidate; equal source
and destination area, no transforms, live evidence equals preference.
The final reviewed code (including larger inline visited set) measured:
one candidate 19.2 -> 8.4 ns; three stable 36.4 -> 24.9 ns;
eight/four 4243.0 -> 3568.4 ns; eight/seven 11926.1 -> 7307.9 ns.
An earlier run showed larger gains (25.5 -> 8.4 ns; 42.6 -> 22.7 ns;
4309.6 -> 3523.3 ns; 12429.1 -> 7409.5 ns); variation is expected for
short isolated timing. No end-to-end performance or hardware improvement
is established by this microbenchmark. No installation or restart.

Validation suites: overlay 64 passed; direct 353 passed (4 ignored);
KMS worker 248 passed. No failures.

### P14.4 — reversible contextual assignment learning

Add a reactor-owned, sixteen-entry inline ranking history. Evidence is
scoped to output, output epoch, managed color revision, physical plane,
exact allocation identity and source/destination geometry. Successful
physical pageflips add two points; qualifying negative observations remove
two points; scores saturate at +/-4 and expire two seconds after the last
observation. Expiry is checked on lookup, not by periodic timer. Late
observations cannot override a newer sample for the same retained key.
Output invalidation and DRM teardown clear the history.

Only actual kernel TEST_ONLY EINVAL recorded by the P14.2 exact optional
bundle rejection path can supply negative evidence. Restrict that feedback
to one attachment with no confirmed overlays, avoiding individual blame
for combined shared-resource failures. Even isolated failures remain
contextual hints, not proof of unsupported hardware. The worker sends up
to eight inline observations along existing result delivery; an empty
mailbox avoids acquiring a mutex. No extra eventfd notification or timer.
The pageflip path supplies positive observations. Positive color revision
is observed at completion, not captured at the original ioctl; it is not
validation evidence.

The bounded assignment solver has an eighth lexicographic objective:
learned preference after exact live proof and before ordinary surface
retention. A nonuniform history selects one favored compatible edge.
Equal evidence leaves the previous ranking policy unchanged. No edge is
removed or admitted by history, and all existing exact atomic checks,
coverage, lifetime and recovery rules remain authoritative. No
generalization across allocation IDs, no device-wide capability blacklist,
no learned scaler/bandwidth model, no redistribution of primary/cursor
roles. P14.2 exact combined negative cache remains independent.

Validation: overlay 66 passed, direct 354 passed (4 ignored), KMS worker
248 passed, including the 12,288-case multidimensional assignment oracle
with learned preferences. Tests exercise isolated vs shared failure,
score reversal, scope/expiry/capacity and physical-proof precedence.
The optimized isolated solver microbenchmark, no learned preferences and
equivalent assignments, compared against P14.3 with five alternating
rounds: one stable 8.3 -> 8.9 ns, three stable 23.3 -> 23.3 ns, eight
candidates/four planes 3570.8 -> 3642.9 ns, eight/seven 7426.7 -> 7799.8 ns.
These results quantify solver overhead only, not the full history
lookup or any reduction in KMS failures. No physical qualification,
installation or session restart.

## P15.1 — color-scoped direct validation and capability inventory

The direct primary validation and negative cooldown key now includes the
stable managed CRTC CTM revision. Admission rejects an unstable publication.
Both TEST_ONLY and real direct submission carry the expected revision into
the common primary bundle constructor; after building the request with its
CTM assignment, reject a changed/unstable revision before the ioctl.
The built request is immutable; this check does not serialize independent
subsequent CTM publications. The existing real ioctl remains authoritative.
The reactor records success or rejection only for a still-current color
revision, output lifetime and existing primary-only conditions. Composited
jobs do not acquire this new restriction or sample the additional revision.
A stale direct request recovers through existing worker failure handling.

Discover optional connector HDR_OUTPUT_METADATA, Colorspace, max bpc and
plane COLOR_PIPELINE properties. Legacy YUV matrix/range resolution refuses
a discovered modern pipeline, rather than mixing mutually exclusive APIs.
Discovery is not activation: do not enable DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE
on the production FD until all relevant colorop chains are negotiated.
Legacy YUV matrix/range does not prove chroma siting, sampling equivalence,
transfer function or gamut conversion. Keep nonqualified YUV on composition.
No PQ/HLG advertisement or HDR metadata writes, no new per-plane color
operation offload yet.

Read-only drm_info on Kaiser (/dev/dri/card1, nvidia-drm) confirmed the
client color-pipeline capability and NVIDIA Full/Lite/FP pipeline options
on primary and overlay planes, CRTC CTM and 1024-entry gamma/degamma LUTs.
Connected DisplayPort connector 779 advertises Default, BT2020_RGB and
BT2020_YCC; HDR_OUTPUT_METADATA is zero. EDID CRS24B reports 10 bits per
primary, but no HDR static metadata block was reported by edid-decode.
Neither advertised driver capabilities nor EDID bit depth prove HDR display
qualification. No modeset, property write or session restart was performed.

References:
https://www.kernel.org/doc/html/latest/gpu/drm-kms.html
https://www.kernel.org/doc/html/next/gpu/rfc/color_pipeline.html

Validation: native::kms library filter 138 passed, native direct 355
passed (4 ignored), KMS worker 248 passed, overlay 66 passed. All final
suites passed, including revision mismatch/unstable-state, cache scope,
HDR property discovery and modern/legacy exclusion tests. Suites overlap
and ran on the existing dirty working tree. No physical pixel comparison
or end-to-end latency measurement.

### P15.2 — bounded color pipeline discovery and planning

Discover COLOR_PIPELINE enum roots and follow immutable NEXT links using
the COLOROP object type, with a maximum of sixteen chains and thirty-two
operations per chain. Reject cycles, invalid IDs, missing/duplicate
properties and truncated chains independently. Interpret exact advertised
curves, matrix, multiplier, 1D/3D LUT size and interpolation. Unknown
operations are usable only via advertised bypass. Ordered dynamic
programming matches requirements without skipping mandatory blocks;
select the shortest compatible chain with deterministic root tie-break.
Identity selects whole-pipeline bypass. This is capability planning,
not a claim of numerical equivalence or a qualified atomic commit.

The probe opens a separate DRM file description, enabling atomic and
color-pipeline client capabilities only there. No production FD mutation,
master acquisition request, modeset or atomic property write. Device
object IDs are ephemeral; do not persist plans across DRM lifetimes.

Real read-only probes: primary plane 65 exposed four complete chains
(Full 11, Lite 5, FP Full 7, FP Lite 1); overlay plane 202 exposed two
(Lite 5, FP Lite 1). No rejected chains. A matrix-only request selected
the one-operation FP Lite on both. The probe does not qualify those chains
for a particular framebuffer format or physical color accuracy.

Validation: three color-pipeline tests, including the explicit primary
hardware probe; a separate overlay probe passed. The native::kms library
filter passed 141 tests serially. An earlier parallel run failed an
existing raw-FD-number closure assertion (descriptor reuse possible);
serial rerun passed. No installation or session restart.

References: https://docs.kernel.org/gpu/rfc/color_pipeline.html
https://docs.kernel.org/gpu/drm-uapi.html

### P15.3 — typed color program compilation and blob ownership

Compile explicitly ordered curve, matrix, multiplier, 1D and 3D LUT
requirements through the P15.2 planner. Emit the selector and all active
and bypass writes, rejecting unmatchable chains. Matrices and multiplier
use checked sign-magnitude S31.32 conversion, with nearest quantization,
canonical zero, and rejection of nonfinite/out-of-range coefficients.
LUT entries are already sampled by the caller: native-endian 32-bit RGB
plus a zero reserved word; 3D dimensions must match size cubed and the
advertised interpolation. No implicit color transfer or gamut decisions,
no resampling. Total payload size is bounded to 16 MiB per program.

Materialization creates kernel property blobs with a borrowed DRM FD,
owns each created blob through the bound program and releases it on
drop, including partial creation failures. AtomicRequest recognizes
COLOROP objects, and stages all color assignments together to reject
duplicate properties and object-role conflicts without partial mutation.
The caller must keep the bound program alive through the relevant
TEST_ONLY and real ioctl and ensure discovery/materialization/submit
belong to the same device lifetime. No production submission path uses
the program yet; no capability enablement on the session FD, no
HDR activation or change to legacy CTM. The caller still needs format
compatibility, exact color transform/domain equivalence, atomic
qualification and revision/ownership integration. The shortest chain
is a capability match only, not proof that an FP chain accepts an
integer framebuffer.

Validation: four color-program tests passed, including explicit NVIDIA
primary-plane discovery and real 96-byte CTM blob create/read/destroy on
a separately opened DRM FD. No property assignment was submitted.
Native::kms library filter: 145 passed serially, zero failures.
Initial parallel P15.2 suite had a pre-existing raw-FD reuse-sensitive
assertion failure, not reproduced serially. No physical scanout or
color measurement, installation, or session restart.

Native executable cargo check passed (four existing dead-code warnings).

### P15.4 — normalized RGB transform optimizer

Reference RGB conversion derives D65 primary matrices from chromaticities
for sRGB/Rec.709, Display P3 and BT.2020; compose source RGB to XYZ and
destination XYZ to RGB, folding the explicit peak-luminance ratio into
a single linear matrix. Reference evaluation supports linear, piecewise
sRGB, gamma 2.2 and ST 2084 PQ. PQ always uses a 10,000-nit normalization;
the DRM PQ 125 named curve is deliberately not treated as normalized PQ.
This model is display-referred full-range RGB, not YCbCr, scene-referred
HLG, arbitrary ICC or different whitepoints. Peak nits is the luminance
of normalized linear white, not diffuse white or HDR metadata.

Before planning, prove range over the entire normalized linear RGB cube
using row minima/maxima (with floating-point endpoint tolerance). Return
a fallback reason when gamut mapping or tone mapping would be required;
do not silently clip or invent a rendering intent. This is a routing
decision, not an implementation of renderer tone mapping. The optimizer
first tries identity bypass or named curves plus a fused linear matrix.
Then it tries a combined separable 1D LUT when gamuts are identical;
finally tries ordered decode/matrix/encode candidates using advertised
linear-interpolation LUT sizes and named curves. LUT generation is
bounded to 16 distinct sizes of at most 16,384 entries, and performed
offline. Samples use a uniform grid with sixteen subdivisions per LUT
interval, including the quantized knot values. Caller supplies a maximum
sampled per-stage error; it is not a continuous error bound, a bound on
the entire composed transform, or a guarantee of hardware precision.
The S31.32 matrix quantization is separate from this LUT statistic.

Reference checks include known sRGB-to-BT.2020 matrix, D65 preservation,
nine gamut inverse pairs, 3,000 transfer round trips, ST 2084 100-nit
reference code, luminance scaling, range rejection, named-curve preference,
fused LUT, ordered stages and precision rejection. Initial test expected
1024 entries to approximate the inverse sRGB transfer below 1e-4;
observed sampled error about 2.448e-4. Corrected the fixture to require
2048 entries for the encode stage and retained explicit 1024 rejection.
Read-only NVIDIA primary inventory compiled a seven-assignment program
with one 1024-entry LUT for sRGB decode; sampled error 3.81e-7.
No atomic property submission, physical color accuracy measurement,
production capability enablement, renderer integration or HDR activation.

References: https://docs.kernel.org/gpu/drm-kms.html
https://www.w3.org/TR/css-color-4/

Final validation: five optimizer tests passed (including real inventory),
150 native::kms library tests passed serially; executable cargo check
passed with four existing dead-code warnings.

### P15.5.1 — session-local program cache and explicit restore contract

ColorProgram now supports exact structural equality of selector/colorop
writes and encoded blob payloads. A preparation cache bound to a
borrowed DRM file description retains at most four immutable programs,
with a 16 MiB aggregate encoded CPU payload budget (not a measurement
of kernel blob memory or total allocator usage). Cache hits reuse the
existing bound blob owner; scope includes output, output epoch, CRTC,
plane, role, framebuffer FourCC/modifier and color revision. Equality
is checked on the preparation path, not per frame.

A pin is a shared reference to the immutable program and bound blobs.
Pinned entries cannot be evicted to make room for another program.
Capacity preflight rejects a miss without uploading when all possible
evictions would still leave insufficient capacity. Evict unpinned LRU
entries before materialization; an upload failure can lose those cold
entries, but never an in-use program. Pruning stale scope retains live
pins. The cache budget applies to a single cache instance. Borrowed
FD lifetime and shared ownership keep blobs alive across cache drop
until pins are released; no raw-FD cleanup after descriptor close.

ColorTransition requires apply and explicit whole-pipeline-bypass
restore pins from the same cache session, matching output lifetime,
plane role, selector and color revision. The restore scope may use a
different framebuffer format/modifier. Both request construction stages
reuse identical immutable assignments for the selected transition.
Wrong scope/role, cross-cache restoration or cursor color programs are
rejected. This proves construction/ownership only: not renderer
equivalence, actual TEST_ONLY acceptance, or the live base state.
The caller must validate current scope and active hardware state.
Discovery and materialization can use the same separately opened,
capability-configured probe FD; discovery does not itself alter caps.

Production activation is intentionally pending. The modern color
client capability changes the legacy color API contract for the entire
DRM file description. It cannot be enabled opportunistically for one
direct candidate while cursor, overlays, initial modeset, composited
recovery and teardown use legacy state. The existing worker has not
been wired to this cache; integration needs an explicit session-wide
modern color contract and exact validation key/restore transport.
No new hot-path work or actual atomic commit in this phase.
Concurrent cursor work was left intact.

Validation: five color transaction tests passed, including actual blob
reuse and construction of apply/restore assignments on a separate DRM
FD, pinned capacity and byte-budget rejection, same-session ownership,
pruning, and injected upload failure. The compiled native::kms library
test binary passed 156 tests serially (including concurrent cursor
changes). No real atomic submission or physical color qualification.

### P15.5.2 — modern session preflight and combined color request

Add a read-only inventory on an already capability-configured, borrowed
DRM FD. Enumerate at most 64 planes, including primary, cursor and
overlay, not just the selected output's primary. Validate unique plane
and property identities, role, framebuffer property, selector and
bypass availability. Inherited non-bypass state is rejected: capturing
only a selector would not restore its colorops or blob contents. No
production client capability is enabled by discovery.

Create the color program cache with a session identity tied to the
same borrowed FD. Prepare an immutable atomic bundle from the caller's
frozen base request, validating each plane write against the inventory
and rejecting legacy range/encoding, unexposed properties, foreign
roles, prewritten selectors and colorops. The selected color transition
requires the same session identity, role, selector and a nonzero
framebuffer assignment. Explicit bypass is appended on the other
modified planes that expose the selector; untouched planes are not
changed. The initial identity baseline and caller's color equivalence,
current scope and framebuffer metadata remain prerequisites. The
prepared bundle borrows the transition, preserving its blob pins.
It exposes a synchronous TEST_ONLY submission on the same FD, but
no real submit method or positive validation-cache proof.

At worker startup, detect modern properties on selected primary,
cursor or overlay planes and refuse to instantiate the legacy executor.
This is a guard, not modern worker scheduling: no production job yet
carries the modern program and no pageflip/restore ownership is wired.
The production FD remains legacy, so no additional per-frame work.
Full inherited-state capture, CRTC/output color equivalence, explicit
modern modesets and recovery, and worker-owned color transport remain
required before enabling the client capability in production.

Reference: https://docs.kernel.org/gpu/drm-kms.html
https://docs.kernel.org/gpu/rfc/color_pipeline.html

Validation: three session tests passed; the real probe enumerated 12
planes (8 with modern selectors), all in bypass. The actual DRM
inventory and allocated blobs were used to construct apply/restore
requests with a synthetic framebuffer ID for inspection only. No
TEST_ONLY or real atomic ioctl was performed by the probe. The
compiled native::kms library filter passed 159 tests serially.

### P15.5.3 — worker color transport and physical acknowledgement ledger

Introduce an owned DRM file-description token for immutable color programs
that must cross threads. The cache and pins share an owned FD (no borrowed
raw descriptor or new per-frame dup); the FD and blob IDs survive transfer
and cache drop. The modern session must be quiesced and every pin released
before DRM master/session teardown. The borrowed inspection API remains.
Owned preparation constructs assignments from the final base request;
the caller must retain its transition pins for any later ioctl.

An optional color program rides the existing bundle owners and thus the
queued job, submitted ownership and failure path. Require a complete
synchronous primary, required TEST_ONLY, correct output/epoch/CRTC/role,
and no overlay changes for this initial contract. Apply is direct-only
and must match the lease's primary plane, FourCC, modifier and revision.
Restore is composed-only; composed buffer format and actual framebuffer
metadata must still be resolved by a modern executor. Do not learn
legacy primary validation from a color job or use the legacy combined
overlay caches or property-delta proofs while a modern program is owned.

A separate bounded ledger in the existing WorkerState retains pending and
current program pins. A successful submission associates pending ownership
with the exact existing bundle identity; only the matching pageflip ACK
promotes it. Rejection/invalidation removes evidence, not the live pin.
The previously confirmed transition is retired after acknowledged
replacement, including explicit bypass. The pending/current transitions
retain both apply and restore pins until retirement; no separate worker,
timer, eventfd or unbounded history. Scope changes conservatively invalidate
evidence. No proof is reused to skip a modern TEST_ONLY.

The legacy atomic executor explicitly refuses color payloads before
TEST_ONLY or real submission. Modern executor creation, final bundle
construction, full restore and teardown ownership, and actual
TEST_ONLY/pageflip qualification are still pending. No caller enqueues
modern jobs in production. This is transport/acknowledgement scaffolding,
not enabled physical color offload. Do not enable the modern client
capability on the current production session. No installation or restart.

Validation: color-session 4 passed, including real NVIDIA blobs moved
across threads after cache drop; native DRM/KMS 160 passed; native KMS
worker 249 passed serially, including the exact-ACK ledger test.
Initial test compilation used an incorrect bundle-ID constructor;
corrected before the final suites. No physical color TEST_ONLY or
atomic commit. Concurrent input changes were left untouched.

### P15.5.4 — explicit modern primary executor

The experimental executor discovers its pipeline on the owned modern
session FD and binds it to a logical output and epoch. It supports a
synchronous Vsync primary covering the active CRTC, with explicit
geometry, RGB framebuffer formats (8/10-bit packed RGB), explicit
modifier, no active overlays and an explicit apply or bypass restore.
Recheck current CRTC mode, overlay attachment state, framebuffer
format/modifier/source bounds and managed color revision. GETFB2
temporary GEM handles are closed once per unique nonzero handle,
including mismatch paths. The caller owns the framebuffer and fence
through qualification and submission. These additional queries are
intentionally conservative and not a production hot-path design.

Build a complete request including primary, cursor if changed, input
fence (or explicit no-fence), presentation state and the session's
colorop/bypass assignments. TEST_ONLY creates one noncloneable receipt
bound to session, exact transition pin, token, scope, transition kind,
out-fence intent and full assignment equality. Before the real ioctl
rebuild and compare the entire request, validate the revision, then
append the request-local OUT_FENCE_PTR only for real submission. No
legacy property-delta elision. The receipt is consumed by success or
nonbusy failure; after a real EBUSY it requires another full TEST_ONLY.
A failed re-test does not establish new submission authority.

A dedicated KMS worker adapter uses the existing worker lifecycle,
test gate, exact bundle identity and pageflip ledger. It rejects
ordinary jobs and unqualified apply/restore jobs, requires explicit
geometry and checks the direct input fence immediately before submit.
A single receipt slot is replaced on each new test; cancellation may
retain it until the next test or executor teardown. The experimental
worker constructor is not called by production startup. The modern
capability is not enabled on the active session. Complete session
initialization, ownership of ordinary modern-mode primary/cursor
updates, mode restore and teardown, and a real pixel-equivalence
qualification remain prerequisites for production use. No HDR
metadata programming or physical color transition in this phase.

Reference: https://docs.kernel.org/gpu/drm-uapi.html#drm-ioctl-mode-getfb2

Validation: three modern executor tests passed, including actual NVIDIA
primary plane 65 / CRTC 201 discovery on a separate FD, GETFB2 metadata
and handle-deduplication logic, and receipt consumption/Busy retry.
The compiled library passed 163 native::kms tests serially. The binary
and test targets passed cargo check before the final library-only
scope/receipt refinements. No physical TEST_ONLY or real commit.

### P15.5.5 — explicit modern color lifecycle

Add a lifecycle bound to a caller-owned, already-modern DRM file
description and a single output. Admission requires an inherited
whole-plane bypass baseline, no active foreign plane on the selected
CRTC, no selected plane owned by another CRTC, and no cloned/foreign
connector. Reject topology changes rather than touching shared planes.
Capture the original supported primary/cursor/connector/CRTC state,
including plane rotations, and copy the inherited mode blob into an
owned allocation so mode replacement cannot invalidate its restore ID.
Do not treat the existing CRTC color pipeline as identity: preserve
CTM, gamma/degamma LUTs, connector colorspace, HDR metadata and max bpc.
Require default SDR connector and unchanged common color state; do not
rewrite inherited CRTC color properties. The modern executor builds
presentation state without implicitly sampling/writing the managed CTM;
the legacy path keeps its original behavior. Caller must establish
plane-transform equivalence upstream of the common CRTC transform.

Initial/recovery modeset uses an explicit identity plane bundle, exact
framebuffer metadata, full geometry and the same input fence in both
TEST_ONLY and blocking ALLOW_MODESET commit. Require a strictly newer
output epoch for recovery. Exclusive Arc ownership is required for
the boundary; an outstanding modern executor prevents it. Active
output authority is published only after successful commit. Failed
boundaries revoke authority and leave RecoveryRequired, never a
successful release indication. A new executor can be constructed only
for the exact active lifecycle; prior discovery alone grants no authority.
Worker quiescence and retention of framebuffer/program owners until
the blocking boundary remain caller obligations.

Finish supports exact restoration only when the caller retains the
inherited primary/cursor framebuffer owners; otherwise explicitly
safe-disable the selected output. Both paths program bypass on the
modified planes. The exact supported-state restore may fall back to
safe-disable for a qualified invalid/missing-resource/ENOSPC rejection,
but not Busy, permission failure, device loss or stale policy. Do not
touch unrelated overlay planes. No implicit display commit in Drop.
The preserved mode blob owns its DRM file description through cleanup.

This is an explicit experimental lifecycle, not production startup
integration. No client capability is enabled on the running session.
The current modern worker still requires explicit full-primary color
jobs; ordinary presentation, VT/hotplug integration, lease teardown
wiring and actual physical qualification remain outstanding. Additional
topology/color queries are intentionally outside the production hot
path. No real atomic commit or modeset was performed for this change.

Validation: three lifecycle tests passed on the final revision, including
the actual NVIDIA primary plane 65 / CRTC 201 with inherited nonzero
CTM (816) and gamma (796), copied mode blob, and constructed identity
and restore requests. No physical TEST_ONLY or real commit. Native
DRM/KMS filter passed 166 tests serially. The preceding P15.5.4 worker
regression suite completed with 253 passed. Concurrent cursor work was
preserved.

### P15.5.6 — conventional modern primary and isolated startup probe

The experimental modern executor accepts an owned full composed Vsync
primary without a color-program pin. Resolve its actual framebuffer
FourCC/modifier and geometry, verify the active output scope, and
construct an explicit identity/bypass bundle. An absent pin may not
authorize an Apply transition. Exact TEST_ONLY receipt equality covers
the optional pin, request, scope, token and fence intent. The worker
forces primary qualification before cursor collection for this executor,
and disables late cursor motion under its exact-request contract.
The existing acknowledgement ledger represents an identity submission
without a pin; it retains the previously displayed program until the
matching pageflip. Invalidation alone does not retire that pin.

Add an opt-in bootstrap diagnostic TYPHON_KMS_COLOR_PIPELINE=probe.
Open a separate file description for the selected DRM character device,
verify its device identity against the live FD, enable the modern client
capability on the probe only, discover the selected primary's chains,
and check that the original FD's legacy color-property visibility
remained unchanged. No implicit master acquisition request, display
commit, capability change to the live FD, or production mode selection.
The probe logs results/failure and leaves the legacy runtime active.

The actual device path changed from card1 to card0 after reboot; initial
hardware tests failed to open the obsolete path, then all four color
pipeline tests passed with the current device and plane 65. Four NVIDIA
chains discovered, zero rejected. Native DRM/KMS filter: 167 passed.
No physical color ioctl submission, actual compositor startup with the
new flag, installation or session restart.

Production activation remains gated: cursor-only and ordinary overlay
commits, libseat suspend/resume, DPMS/hotplug and teardown ownership
must all obey the modern contract before the live descriptor is opted
in. The experimental worker accepts only full fixed-mode primary jobs
with no active overlays. Its additional metadata/topology queries and
mandatory TEST_ONLY have not been optimized or benchmarked.

Final native KMS worker suite: 257 passed, including the ordinary
composed primary admission and identity pageflip retirement tests.

### P15.5.7a — independent modern cursor presentation

Add a cursor-only request and one-use TEST_ONLY receipt to the modern
executor. Verify the active session, output epoch, CRTC, topology,
common color baseline and stable managed-color revision. The request
writes only cursor-plane properties, adding a bypass selector if
advertised. It does not write primary properties, colorops, CRTC
content type, VRR, or managed CTM. The worker accepts only owned
independent fixed-Vsync cursor jobs with no primary/overlay mutation.
Rebuild the exact assignments at real submission, consume the receipt
on success/nonbusy failure, and retest after Busy.

An independent plane pageflip must not be interpreted as a primary
identity replacement. Preserve the existing primary color ledger and
pin until an actual primary replacement ACK. The small corresponding
thread.rs correction was included by the concurrent cursor work in
7ec45b94; retain that history. Late cursor latching remains disabled
for modern jobs and no legacy delta proof is used.

This substep does not admit active overlays or independently change
their color. The current topology/lifecycle guard rejects active
overlays, so combined overlay bundles and their detach/restore
ownership must be extended together. Production libseat suspend/resume
and actual modern capability activation remain pending. No physical
TEST_ONLY, pageflip, installation or session restart in this substep.

Validation: executable/test targets cargo check passed; 3 executor
tests passed (real NVIDIA cursor plane 195 request construction),
167 native DRM/KMS tests and 263 worker tests passed serially.

### P15.5.7b/c and P15.5.8 qualification attempt

Admit initially unbound compatible overlays to the experimental modern
session. Reject inherited active overlays at discovery, changes to foreign
CRTC ownership, and non-bypass active overlay state. Combined complete
composed primary + RGB overlay requests check actual framebuffer metadata,
modifier, source and destination bounds and advertised plane compatibility.
Each active overlay must be explicitly updated; the worker's prepared
update slice must match the owned payload at test and submit. Explicit
bypass is programmed for touched overlays. Direct color apply with
overlays, independent overlay delta, split coverage and per-overlay
nonidentity transforms remain unsupported. Recovery and restore detach
only active admitted overlays, not all compatible planes.

Move pending and confirmed color pins into the runtime recovery
quarantine after joining the worker. Revoke lifecycle authority explicitly
without implying a physical boundary. Legacy recovery, reconfiguration
and teardown must not release these pins as if a modern identity modeset
had succeeded. Unproven terminal ownership remains retained. The local
uncommitted greeter handoff path also checks the quarantine; that unrelated
greeter implementation is not included in this commit. Full modern
libseat resume routing and activation remain pending.

Optional hardware qualification test TYPHON_TEST_COLOR_QUALIFY=1 attempts
only TEST_ONLY of the inherited identity bundle using a separate modern
DRM FD. On NVIDIA card0, connector 779, CRTC 201, primary 65 and cursor
195, the kernel returned EACCES (13), as the running compositor owns
DRM master. One initially unbound overlay was admitted and its bypass
request constructed. No master acquisition, actual modeset, color
submission, installation or restart. No physical qualification claimed.
Final tests: 167 native DRM/KMS, 264 KMS worker, 31 session tests passed
serially. The opt-in test accepts the permission-denied diagnostic as
an expected blocker, not successful hardware qualification.

### P15.5.9 — combined plane programs and recovery retirement proof

The session request builder now accepts a bounded list (at most eight)
of distinct plane transitions, using the same session identity and
output/CRTC/epoch/revision. Each program must address an attached
framebuffer in the frozen base request. Reject duplicate planes,
mixed lifetimes, foreign session pins, invalid roles, and conflicting
colorop assignments. A failed build cannot mutate the caller's base
request. Touched planes not covered by a program receive explicit
bypass. Combined restore produces the same assignments as the identity
bundle. The single-transition API delegates to this implementation.
The existing four-entry cache limit is unchanged; the request bound
does not imply capacity for eight simultaneously cached transitions.

A successful blocking identity modeset now returns a privately
constructed retirement proof scoped to the session, output, CRTC,
new epoch and admitted planes. Neither TEST_ONLY nor suspension alone
can produce a proof. It covers only older programs from that session
and output, including both apply and restore scopes. The runtime
quarantine has a selective retirement method which retains all
unmatched pins. The caller still owns framebuffer and session
quiescence obligations. This method is not yet called by production
resume routing; the legacy recovery guard remains.

The worker transport is still single-primary-program, and per-overlay
color pins have not yet been wired to its pageflip ledger. Combined
request construction is not combined physical qualification. The
production capability and physical offload remain disabled; no
display commit, installation or restart in this step.

Validation: 5 color-session tests, 169 native DRM/KMS tests (including
those 5), and cargo check for the executable and test targets passed.
No physical test was attempted. Concurrent cursor changes preserved.

### P15.5.10 — multi-plane transport and guarded seat recovery

Replace the single-program worker owner with a shared, immutable
bounded color batch. Validate unique planes, common session and output
lifetime, exact primary and attached overlay scope, explicit format,
modifier, geometry and required TEST_ONLY. Keep the batch pinned in
the receipt and worker ledger. A complete primary replacement must
update every active overlay; exact pageflip retires the previous set,
while independent cursor ACKs do not retire it. Quarantine retains
both uncertain sets after worker join. The request bound is eight;
the existing per-cache four-entry and 16 MiB budget still applies.
Do not reduce optional overlays carrying color programs on rejection
without a separately proven composed equivalent. Disable legacy
overlay cache and property-delta shortcuts in modern executor mode.

Check advertised selector roots and retain bounded previous/current
accepted root sets for the modern session. These are admission checks
under exclusive session authority, not physical completion evidence.
Permit owned non-bypass overlays, reject unknown roots, and explicitly
reset selectors even on detached planes retaining a known root.
Recovery resets this root history only after a successful identity
modeset or terminal boundary.

Add an optional modern lifecycle owner to the output head. When present,
the libseat recovery path revokes authority after worker join, resolves
the recovery framebuffer metadata on its owned FD, performs the scoped
blocking identity modeset, retires only covered quarantine batches, and
restarts the modern worker rather than degrading to legacy synchronous
transport. Teardown requires matching batch ownership and a successful
explicit safe-disable; otherwise retain unproven ownership. Both head
constructors still initialize the optional owner to None. The route
has compiled but has not been exercised with a live modern session.

The production capability is deliberately not enabled: actual startup
admission and planner-side color-equivalence proofs, output hotplug,
mode changes, DPMS and dynamic CRTC color management still need a
session-wide contract. Do not treat this as an activated renderer
feature. The real NVIDIA card0 probe prepared primary 65 and overlay
202 color programs with actual blobs, without submitting those programs.
A separate inherited identity TEST_ONLY attempt returned EACCES (13)
because the current compositor holds DRM master. No master acquisition,
real display commit, installation or restart.

Final validation: 41 color tests (including real inventory/blob probes),
171 native DRM/KMS tests (includes the color filter), and 268 native
worker tests passed. The first compilation encountered an unrelated
cursor-preview export error during concurrent work; the concurrent
cursor change resolved it and final executable test compilation passed.

### P15.5.11 — transactional common CRTC color and control boundaries

The experimental modern lifecycle copies the inherited CTM bytes on its
owned file description and retains the current managed CTM allocation
separately. A common CRTC CTM update uses identical TEST_ONLY and blocking
property-only assignments, preserves plane selectors, and publishes the
managed CTM revision only after successful real submission. Failure does
not publish a new software layer state. The executor serializes testing
and submission with common CTM updates; receipts with old revisions
cannot submit. Gamma, degamma and connector color remain frozen. Terminal
restore/safe-disable restores the copied inherited CTM if modified.

The runtime whitepoint/Night Shift path uses the existing worker submit
gate and queue-state lock at an idle control boundary (including no
reserved job, sidecar, geometry probe or pending pageflip). This
excludes concurrent cursor admission and serializes with libseat
revocation. Busy updates are rejected rather than queued. The local
uncommitted saturation extension also uses this route; the committed
change only relies on the existing whitepoint/Night Shift implementation,
not the pending saturation API. No extra legacy per-frame work.

Prevent legacy output-mode mutation and VRR rediscovery when a modern
lifecycle owns the head. A detected connector inventory change requests
normal shutdown instead of attempting unsupported hotplug migration.
DPMS integration remains pending (the local DPMS implementation is
uncommitted and deliberately not included). These are fail-closed
guards, not completed hotplug or mode-change support. Startup still
uses legacy capability and no renderer-side color equivalence is
claimed. No physical CTM update, modeset or session restart performed.

Validation on worktree: the five lifecycle tests passed including actual
inherited NVIDIA CTM 811 byte-for-byte copy and request construction;
173 native DRM/KMS tests and 275 worker tests passed before adding the
idle-control admission regression. No real color ioctl submission.

### P15.5.12 — modern display power boundary

Add a session-local power state and monotonically increasing generation.
Under the modern commit gate and worker's idle control boundary, qualify
and submit blocking ACTIVE-only off/on requests. Verify the selected
connector binding, retained MODE_ID, known topology and common CRTC
color state. The retry may reassert the exact retained mode and connector
only; no fallback to the legacy modeset path. A rejected request changes
neither power state nor generation. No selector, plane framebuffer or
CTM assignment is made, so DPMS does not establish a retirement proof.
Retain all current plane/program owners until a genuine replacement or
recovery boundary. Refuse CTM and primary/cursor qualification while off.

Bind each primary/cursor qualification to the power generation; cursor
receipts now also explicitly match logical output, CRTC and output epoch.
A successful new-epoch identity modeset resets the power state. A
software test exercises successful and rejected transitions, and the
opt-in NVIDIA inventory test constructs ACTIVE-only and exact-mode retry
requests and checks that they contain no plane or colorop writes.

Route the local experimental lock-DPMS off/on path through the modern
lifecycle and idle worker boundary when present. Keep the existing
backoff and wake behavior. The local DPMS implementation is untracked,
so this integration and the local greeter-handoff guard are retained
in the worktree rather than staging unrelated code. No activation of
modern client caps, actual DPMS ioctl, install or restart. Production
admission, renderer equivalence and physical qualification still pending.
Initial cargo check of executable/tests passed; final regression suite
was queued behind simultaneous Vulkan cursor compilation.

### P15.5.13 — exact mode admission and retained-output hotplug

The modern lifecycle snapshots the connector EDID bytes and validates
the complete advertised mode timing (clock, sync positions, totals,
skew, scan and flags), not a rounded refresh rate/name. For a quiesced
exclusive session, construct and TEST_ONLY the identity modeset before
revoking the old epoch. Revalidate topology, common color, connector
timing, EDID, framebuffer metadata and exact assignments before the real
blocking commit. A preflight failure does not change the lifecycle
phase; a real commit failure after revocation requires recovery.
Both generations of framebuffer owners remain caller obligations.

For a modern output, revalidate even summary-inventory zero-delta
hotplug events instead of rediscovering legacy VRR properties. Require
the same nonempty EDID, advertised timing, active CRTC, selected primary
and connector binding, nonzero framebuffer and healthy link when
exposed. Preserve the session on a verified retained-output event;
request normal safe shutdown on failed revalidation. Do not automatically
admit another head. EDID equality is a configuration check, not proof
of unique physical monitor identity. Runtime UI mode mutations and
cross-connector migration remain blocked pending end-to-end candidate
scanout ownership, rollback and publication integration.

Previous P15.5.12 final tests passed: 174 DRM/KMS and 3 DPMS. For this
step the initial compiled lifecycle suite passed seven tests, including
real NVIDIA EDID/timing inventory and rejected altered timing, and
175 native DRM/KMS tests passed using that compiled binary. The final
follow-up retained-link/active-binding check was added during compilation;
final source rebuild and binary check are not yet confirmed. No real
atomic display commit, capability activation, installation or restart.

### P15.5.14a — encoded program numerical equivalence and renderer gate

Decode the actual compiled DRM assignments and blob bytes into a
bounded offline numerical model. Support known named sRGB/gamma curves,
S31.32 affine matrices and normalized 1D LUTs with linear interpolation.
Validate selector, ordered operation assignments and blob shape; reject
unknown curves, unsupported stages and materially out-of-domain values.
Compare the encoded model against the normalized RGB reference at
8/10-bit input and output. Separable transforms cover every discrete
code per channel; coupled transforms sample a 33^3 grid of actual
input codes. Report maximum normalized error, maximum rounded output
code delta and differing channel-sample count. This is not physical
precision, continuous error certification, or pixel equivalence with
the current renderer. No alpha, filtering, blending, dithering, CRTC
or connector transforms modeled.

Until a renderer-side per-surface color contract exists, the modern
worker rejects nonidentity Apply before atomic qualification. Restore
and ordinary bypass frames remain admitted under the existing contract.
Tests cover exact bypass, intentionally wrong matrices and LUTs,
coupled matrix sampling and an opt-in comparison using the actual
NVIDIA plane inventory. No changes to the legacy presentation path.
No physical color submission, installation or restart.

Previous P15.5.13 final rebuild and executable check passed (175
native DRM/KMS tests). Current equivalence tests and final binary
check are not yet confirmed; concurrent builds contended for the
artifact directory and memory. Renderer implementation and physical
pixel qualification remain pending.

### P15.5.14b/c — opaque GLES shader and readback comparison

Add a dedicated opaque normalized SDR RGB GLSL transform with highp
decode/matrix/encode, identity shortcut, and explicit rejection of
PQ and out-of-range gamut mappings. Coefficients come from the same
reference transform; the shader is not yet connected to normal surface
draws. Compare actual float readback (bit-preserving RGBA32UI attachment)
with the model of the encoded DRM program. Samples are explicitly
labelled renderer readback, not exhaustive color-space coverage.
No alpha, blending, filtering, output framebuffer quantization or
physical display precision is certified.

The GLES test ran on NVIDIA GeForce RTX 3060 Ti/PCIe/SSE2. Four
transforms (identity, linear gamut matrix, sRGB to BT.2020/Gamma 2.2,
Gamma 2.2 to sRGB), 1024 samples for each of 8 and 10 bits, 8192
total pixel comparisons: zero rounded output code differences,
maximum normalized error 2.11852763665199e-7. The test passed.
The preceding encoded-program suite passed 4 tests including real
primary 65 LUT inventory/model comparison (zero differing codes);
180 native DRM/KMS tests and executable/test cargo check passed.
The first GLES compilation encountered a temporary uniform name
lifetime error; fixed and regression test passed.

### P15.6 preparation — isolated startup qualification

Add TYPHON_KMS_COLOR_PIPELINE=qualify for a diagnostic inherited
identity TEST_ONLY on a separate same-device modern file description.
Reuse the existing live-device identity and legacy capability visibility
checks. Do not acquire master or submit real display state; report
success or rejection and keep active=legacy. This cannot grant
activation authority. The actual production descriptor ownership,
surface color state and final draw integration, candidate planner and
fallback equivalence, and master-authorized physical qualification
remain outstanding. The worker's nonidentity Apply gate remains
closed. Do not claim production activation from shader readback.
Final repeated GLES and hardware qualification regression builds
were still in progress at the time of this commit. No installation,
session restart or physical real commit.

### P15.6 — startup master diagnostic and final target precision

Add the explicitly selected terminal diagnostic
TYPHON_KMS_COLOR_PIPELINE=qualify-master. It acquires the startup
libseat device, selects a connector/CRTC, enables the modern API
only on that disposable file description, and attempts an inherited
identity TEST_ONLY. The seat/device remains owned until all diagnostic
FD aliases are dropped. No master acquisition ioctl, direct-device
fallback, real commit, compositor worker startup, or legacy reuse of
the descriptor. Exit instead of entering normal runtime. The
uncommitted greeter/prepared-seat path also checks seat activation
and refuses this diagnostic in greeter mode; those unrelated changes
are preserved in the worktree, not included in the commit.
Do not use this mode to start a normal desktop session. It has
compiled but has not been executed against an acquired startup master.

Extend the GLES probe to render into actual RGBA8 and RGB10_A2
normalized attachments, with blending and dithering disabled, then
read their stored samples. On NVIDIA RTX 3060 Ti, identity is exact,
and the three nonidentity transformations differ by at most one
quantized code per channel across the tested samples. Float readback
remains exact after reference rounding, but normalized attachment
storage is not bit-identical for all nonidentity samples. Do not
mistake a one-code bound in these samples for a general equivalence
proof or physical KMS scanout precision measurement.

Previous final regression: 48 color tests and 180 DRM/KMS tests
passed; both isolated physical TEST_ONLY paths were denied by the
active DRM master (EACCES). The extended GLES regression passed.
No new hardware modeset or session interruption. Production
activation is NOT complete: actual per-surface color semantics
and the final renderer/planner integration remain absent, and the
nonidentity worker admission gate stays closed. The renderer color
management Wayland global remains disabled by default.

### P15.6 — internal surface RGB composition integration

Add an explicit committed-buffer SDR transfer tag (default sRGB).
Nonidentity admission is deliberately limited to opaque packed
8-bit SHM (linear or Gamma 2.2 with sRGB primaries and normalized
white). The normal GLES resource realization path lazily converts
tagged textures with the validated highp shader into RGB10_A2
storage before ordinary texture consumers, including effects.
A bounded eight-surface / 64 MiB store reuses the target allocation
and keys converted content by surface, buffer, generation, commit,
transfer, source texture and extent; untrusted SHM sync metadata
forces refresh. Reconcile retired/identity surfaces and destroy
GL objects on renderer teardown. Ordinary sRGB surfaces allocate
no conversion target and do not execute the conversion pass.

Include nonidentity transfer in the scene identity, preserving
the default identity signature. A structural
color_requires_composition rejection prevents direct or overlay
promotion and scanout allocation-hint retention without a qualified
hardware equivalent. The setter is internal; callers must publish
full visual damage for a changed tag. Do not enable the Wayland
color-management global or claim client-side color description
publication. DMA-BUF conversion, alpha/premultiplication, YUV,
software composition, cursor/other special consumers and HDR
still require contracts before advertising the protocol.

The initial real NVIDIA GLES normal composition regression passed:
opaque linear SHM pixel 64 mapped to expected sRGB 137 exactly,
converted texture retained/reused, transfer changes and return to
the raw sRGB resource exercised. The final executable/test
cargo check passed after adding structural feedback rejection and
the non-authoritative SHM refresh rule. No physical KMS activation,
installation or restart. Final repeated GLES and feedback tests
are separate from this initial successful regression.

### P15.6 — image-description commit publication and wire admission

Replace the stub color-management protocol handlers with immutable
description data, version-specific sRGB transfer names (v1 legacy
name; v2+ compound_power_2_4), complete/duplicate parameter validation,
one color object per surface, copy semantics, double-buffered set/unset
and destroy reset, inert surface handling and output-global identity.
Do not advertise gamma22 as an alias for the piecewise sRGB encoding.
Reject unadvertised creator features and invalid or unready descriptions;
creator descriptions do not allow get_information. Preferred/output
information reports the nominal SDR encoding, not measured calibration.

Capture persistent RGB transfer state with wl_surface.commit, carry
it through synchronized subsurface merges and publication, update
retained snapshots and require full visual damage on actual changes.
Propagate the captured tag into materialized SHM snapshots. Internal
nonidentity publication rejects unsupported buffer formats and cursor
surfaces before mutating published state. Only sRGB descriptions can
currently become ready through the protocol. A ready description must
be usable on every supported surface; do not expose linear/gamma22
to clients before DMA-BUF, alpha, software and special consumer
contracts exist. The default global remains disabled.

Tests: 5 color-state/representation tests, 13 subsurface merge tests,
3 real Wayland alpha/color protocol tests, plus the default registry
gate test passed. The new wire test explicitly enables the global
only in a test server, exercises v1 and v3 descriptions and copy/reset,
then verifies rejection of duplicate surface color objects. This is
not production protocol or KMS offload activation. No install or
restart. Previous repeated GLES logs disappeared after the intervening
machine restart; no new GLES qualification is claimed here.

### P15.6 — internal opaque DMA-BUF RGB composition

Extend the internal transfer tag and publication contract to explicit
single-plane LINEAR XR24/XB24 with sufficient aligned stride and offset.
Reject alpha, YUV, implicit/other modifiers and auxiliary planes.
Resolve the exact committed DMA-BUF image registry key, not a previous
surface texture. Keep the existing primary/overlay color composition
blocker and reject nonidentity client cursors. Public image description
admission remains sRGB-only and the global remains disabled.

On a conversion cache miss, export the reservation writer dependency,
reject failed fences, queue a GPU-side EGL wait and run the RGB prepass.
Export a read-completion sync-file and import it into the source
reservation object even after a failed draw. Ordinary frame release
ownership remains unchanged. Exceptional fence-publication failure
synchronously drains GL before returning a frame error; this is not a
new device-loss recovery proof. Exact authoritative cache hits skip
the prepass and these extra ioctls. The default sRGB path is unchanged.
No claim about tiled or implicit-modifier imports or unsignaled
cross-context producer qualification.

Validation: cargo check passed with 0 errors; 13 buffer tests, two
existing real GLES color regressions and one non-DMA-BUF fence
rejection test passed. The opt-in real GBM/EGL test on RTX 3060 Ti
did not qualify the new path: 2x2 explicit linear RENDERING allocation
returned EINVAL; the subsequent 64x64 SCANOUT allocation succeeded
after SCANOUT|RENDERING was rejected, but the imported EGLImage was
rejected by glEGLImageTargetTexture2DOES (GL_INVALID_OPERATION).
This test uses a surfaceless context; repeat with the native GBM
render domain and a supported renderable layout before claiming
physical DMA-BUF conversion or enabling nonidentity protocol
descriptions. No installation, restart, modeset or offload activation.

### P15.6 — native GBM RGB modifier qualification

Add an opt-in test in the real AtomicRenderDomainBootstrap EGL/GBM
context, on the render node, without DRM master. Enumerate advertised
explicit opaque RGB format/modifier pairs, test LINEAR as a control,
allocate exact single-plane GBM layouts, import them as render targets,
and exercise the shared conversion shader with producer write fence
export/import, reservation acquire export and GPU wait, and consumer
read-completion fence import. Compare every RGBA8 pixel against the
reference. Two successive four-quadrant patterns per extent exercise
asymmetric channels and address boundaries. Producer and consumer use
the same context in this diagnostic; this does not qualify independent
producer contexts or all offsets/strides.

RTX 3060 Ti: LINEAR XR24/XB24 allocation can succeed but
glEGLImageTargetTexture2DOES fails with GL_INVALID_OPERATION even on
the native GBM display. For both formats, modifiers 0x0300000000606010
through 0x0300000000606013 and 0x0300000000e08010 through
0x0300000000e08013 pass at 64x64, 128x256 and 257x129. The four
corresponding 14/15 variants per format fail at 64x64 despite EGL
accepting the image, but pass both larger extents. In the failed
64x64 cases 3072/4096 pixels mismatch, with no GL error; the test
records first mismatch coordinate and maximum code delta. This is
extent-dependent qualification evidence, not a proven driver root
cause. The isolated native test passed, finding 16 pairs across all
three tested extents. No production modifier allowlist is broadened;
the actual surface planner's nonidentity DMA-BUF contract remains
LINEAR-only. No Wayland global, offload, installation, restart or
physical display state changes. Next: qualify actual resource prepass
for tiled allocations with scoped runtime layout evidence and separate
producer context, then premultiplied alpha.

### P15.6 — scoped RGB DMA-BUF admission and actual resource prepass

Separate structural eligibility (opaque, explicit single-plane RGB
layout) from renderer admission. Retain the previous narrow LINEAR
publication contract; the internal candidate setter is not publication
authority. For nonidentity DMA-BUF, the real resource realization
requires a matching scoped qualification before import, and the
conversion store rechecks it before submitting the read. Evidence
pins the exact immutable plane ownership and matches current EGL
display/context. A separately imported alias with identical metadata
cannot inherit it. The bounded registry retires evidence when no live
nonidentity surface retains the qualified source. Ordinary sRGB
allocates no qualification objects and performs no qualification ioctl.

The evidence producer is deliberately test-only; no production
nonidentity DMA-BUF route can yet publish a qualification. Even the
previous experimental LINEAR path now requires evidence. The protocol
remains sRGB-only and hidden. The native GBM diagnostic now runs the
actual RGB10_A2 surface resource conversion for every successful
format/modifier/extent, checks the stored texture against the RGB
reference (within one output code/channel), and rejects missing,
independent alias and retired qualifications. 64 resource cases passed
on the RTX 3060 Ti; 16 pairs across all three extents, with the larger
dimensions also passing for the eight previously extent-dependent
pairs. LINEAR and 64x64 14/15 variants remain rejected by the native
probe. The earlier ignored surfaceless LINEAR-only test is superseded
by this native test. No global modifier allowlist, independent
producer-context proof, alpha admission, actual KMS offload or
installation/restart. This is integration of the gated prepass, not
public Wayland or hardware activation.

### P15.6 — premultiplied SHM and independent producer qualification

Extend the internal SHM transfer contract to premultiplied ARGB8888.
The GLES prepass unpremultiplies encoded color, transforms straight
RGB and premultiplies in the destination encoding. Zero-alpha pixels
return transparent black; malformed out-of-range straight components
are clamped. Preserve every 8-bit alpha code using RGBA8 storage rather
than RGB10_A2 (only four alpha levels). Include alpha storage semantics
in the conversion cache key and allocation-reuse predicate. Both
storage formats cost four bytes per pixel. Ordinary sRGB skips the
prepass; DMA-BUF remains restricted to qualified opaque sources.
Composition remains in the existing destination-encoded blending
space; this does not certify linear-light blending or HDR.

The real GLES test on RTX 3060 Ti exercised all 256 alpha codes,
Linear/Gamma22 transfers, transparent/opaque backgrounds and a
malformed zero-alpha pixel. Alpha was exact, maximum RGB output
code difference one, 1024 composed pixel comparisons. All three
GLES color regressions passed.

The native GBM diagnostic now uses an independent non-shared EGL
producer context on the same display. Producer and consumer separately
import the exact DMA-BUF; queue GPU reservation waits before writes
and reads and export/import write/read fences. No explicit glFinish
or CPU fence wait between each producer write and consumer read.
The first diagnostic attempt incorrectly retained the consumer's
64x64 viewport after switching contexts; explicitly set the consumer
viewport and rerun. All 64 previously accepted layout/extent cases
passed, with 16 pairs passing all three extents. Existing LINEAR
import and small-extent 14/15 failures remain excluded. The actual
resource prepass still passes readback and scoped admission checks.
This is same-thread context switching with readback between iterations,
not proof of a deliberately unsignaled concurrent producer or
cross-device interop. No alpha DMA-BUF qualification, public protocol,
KMS activation, installation or restart. Previous exact ownership
unit regression also passed.

### P15.6 — scoped premultiplied ARGB DMA-BUF qualification

Allow packed single-plane explicit ARGB8888 as an internal candidate
without widening ordinary DMA-BUF publication. The renderer requires
evidence bound to exact owned allocation and current EGL context/display.
Select RGBA8 for alpha-bearing DMA-BUF, sharing the premultiplied SHM
shader and storage contract. Preserve alpha in cache identity and
allocation reuse. No unqualified ARGB, public protocol or KMS offload.

Native GBM diagnosis now exercises asymmetric premultiplied integer RGB
and a spatial alpha ramp covering all 256 alpha codes. Independent
non-shared EGL contexts import the allocation separately. Compare
shader and real resource prepass with the CPU reference, requiring
exact alpha and at most one RGB code error. Reject missing, independent
alias and retired proofs. RTX 3060 Ti: 32 ARGB and 64 opaque cases passed
(96/108 tiled cases); 24 pairs pass all three extents. 4,942,920 shader
and 2,471,460 resource pixel comparisons in passing cases. LINEAR and
64x64 variants ending 14/15 remain unqualified. Three GLES regression
tests and one invalid fence test passed. Same-thread independent context
switching is not concurrent deliberately unsignaled producer proof.
Evidence creation remains test-only. No installation, restart or
physical display changes.

### P15.7 — cached RGB program state and initial cost benchmark

Precompute the two admitted SDR transforms and cache eight uniform
locations at private program creation. Skip uniform uploads on
unchanged transfer/alpha state, invalidate cached state on GL error.
No new allocations or work on the normal sRGB path. No change to
source admission, lifetime, synchronization or KMS ownership.

Opt-in prepass microbenchmark on RTX 3060 Ti, debug test binary,
preuploaded opaque source, reused target, 20 forced conversions
after warmup; median CPU submit and submit+glFinish wall time.
Cache hits measured in 12 batches of 10,000 calls. This is not a
GPU-only timer or a before/after or compositor-wide benchmark.

| Extent | Cache hit ns | CPU submit ms | Submit+finish ms | Backing bytes |
| --- | ---: | ---: | ---: | ---: |
| 1920x1080 | 275.3 | 0.0246 | 0.0726 | 8294400 |
| 2560x1440 | 274.3 | 0.0240 | 0.0953 | 14745600 |
| 3840x2160 | 281.9 | 0.0242 | 0.1644 | 33177600 |

Native GBM regression passed 96 approved layout/extent cases;
three GLES regression tests passed. Record nonblocking producer
reservation-fence poll immediately before EGL wait: 172
observations of an actually pending fence. This is an observation,
not controlled deliberately unsignaled cross-thread qualification.
Independent producer contexts still use same-thread switching.
Production evidence creation, public protocol, and physical
master-authorized offload remain gated. No installation or restart.
No KDE/Gamescope comparative performance claim without equivalent
workloads and actual measurements.

### P15.6 — concurrent independent EGL producer/consumer qualification

Move the diagnostic producer to a scoped worker thread with its own
non-shared EGL context, GL object namespace and separate image import.
The consumer remains current on its original thread. Producer write
submission publishes its reservation fence before acknowledging the
command; consumer exports the acquire dependency and queues an EGL
GPU wait, then publishes its read fence. Queue the second producer
write before the first consumer output readback, with a reservation
wait covering prior readers. No explicit CPU fence wait or glFinish
between these submissions. Scoped ownership, command-channel shutdown
and a bounded acknowledgement wait keep diagnostic resources isolated.

RTX 3060 Ti native GBM test passed 95/96 previously accepted
format/modifier/extent cases on the first run, and 96/96 on repeat
(24 pairs across all three extents on both runs). One ARGB8888
0x0300000000606015 at 257x129 failed on the first run with 33023/33153
pixels mismatching, then passed on repeat. Treat it as unstable, not
qualified for production. No producer fences were observed pending
before EGL wait on either run. Existing LINEAR import and small
14/15 variant failures remain excluded. The aggregate test only
requires some passing pairs and is not an assertion of all 96 cases.
Three GLES color regressions and invalid-fence rejection passed.
The test exercises actual concurrent threads, but does not guarantee
an externally held unsignaled fence or prove arbitrary producer
behavior; production evidence generation and master-authorized
physical offload remain gated. No installation or restart.

### P15.6 — controlled unsignaled reservation-fence qualification

Add a diagnostic-only Vulkan timeline gate, selecting the physical
device by the exact DRM render-node major/minor. Export a pending
binary sync-file from a queue submission held on a host-controlled
timeline. Merge that fence with the existing DMA-BUF writer
dependency and import the merged fence into the reservation object.
Exercise the actual scoped GLES resource prepass, require the writer
to be pending before realization and the GLES completion to remain
pending for a 20 ms poll interval, then release the host gate and
compare the converted resource pixels. The host signal releases only
the private diagnostic timeline, never the client release timeline.
A 250 ms watchdog and destructor release the private gate on errors
before queue teardown. This does not require DRM master.

RTX 3060 Ti / NVIDIA 620.85.02: ARGB8888 modifier
0x0300000000606010 passed controlled pending-fence tests at 64x64,
128x256 and 257x129, including 70,017 actual resource pixels with
exact alpha and maximum one RGB code error. The separate previously
intermittent ARGB8888 0x0300000000606015 at 257x129 passed twelve
fresh allocations (397,836 resource pixels); the earlier failure
was not reproduced and its root cause remains unresolved. Do not
promote that layout based on the repeat alone. Three GLES regression
tests and invalid-fence rejection passed. Controlled qualification
is limited to the tested allocation/modifier/extents and Vulkan-enabled
diagnostic; it is not a general production proof or permission to
write test patterns into client-owned buffers. Production evidence
creation, public protocol and physical KMS offload remain disabled.
No installation, restart or physical display changes.

### P15.6 — private native RGB evidence producer

Add a non-test renderer entry point that allocates its own bounded
single-plane explicit ARGB8888 GBM buffer (2..512 per dimension),
requires exact requested modifier and validates structural eligibility.
It never receives a client buffer for pattern writes. Independent
producer/reader EGL imports in the current domain, two asymmetric
premultiplied patterns (Linear and Gamma22), explicit reservation
write/read fences and actual GLES prepass readback must pass before
recording exact allocation ownership and context evidence. Alpha is
exact; RGB tolerance is one code. Restore touched GL state and settle
diagnostic submissions before destroying temporary objects. Prepass
now unbinds any inherited sampler on texture unit zero and restores
it afterward.

Opt-in native initialization diagnostic TYPHON_RGB_PRIVATE_PROBE=1
probes up to 16 advertised explicit ARGB modifiers at 128x256.
Retires each private proof and destroys an otherwise empty conversion
store after each probe. RTX 3060 Ti: all 12 advertised tested
modifiers passed (786,432 pixel comparisons across two transforms).
This does not establish client buffer provenance or transfer
qualification to another allocation, dimension, device or context.
It is a production-code private evidence producer, not activation of
nonidentity client descriptions. No default activation, no physical
KMS offload, and no installation or restart. Existing known small
layout failures and intermittent ARGB layout remain unqualified.

### P15.6 — read-only external snapshot evidence and cache validity

Distinguish private allocation evidence from exact snapshot evidence.
The latter binds the owned DMA-BUF, current EGL domain, imported
texture, surface identity, buffer identity, generation, commit
sequence, size and transfer. Retire snapshot evidence on commit
replacement. An independently known reference can qualify an
ARGB8888 external snapshot through the real resource importer and
the fenced GLES prepass, without attaching the source to a write
framebuffer or modifying client pixels. Compare every converted
pixel to the independent reference, exact alpha and at most one
RGB code error. The diagnostic requires exclusive producer/consumer
ordering and a trusted reference; it is bounded to 512x512, and
remains test-only. There is no trustworthy reference provider for
arbitrary Wayland client content. Do not grant persistent permission
or infer compatibility from a successful import or arbitrary readback.

Cache hits require matching authoritative damage-journal commit
counter in addition to snapshot key. Invalidate old entries before
fallible conversion or rejected admission/import; retain allocation
for reuse but hide invalid output. Texture lookup does not substitute
raw source when an invalid conversion entry remains. A frame error
is still required for unsupported nonidentity surfaces.

RTX 3060 Ti: the initial concurrent diagnostic passed 88/96 prior
cases, including 29 ARGB read-only reference qualifications. Eight
additional failures occurred in the separate shader test before
the new reference path; near-zero/zero output, no GL error. A
serialized control (producer glFinish and second write after
readback, diagnostic only) passed 96/96 and 32/32 ARGB reference
qualifications; a concurrent repeat also passed 96/96 and 32/32.
Reject incorrect independent references and attempts to reuse
external evidence on a later commit; verify stale texture hidden.
The concurrent instability is unresolved; no claim of a driver or
synchronization root cause. Three GLES regressions and invalid
fence rejection passed. Production client evidence and public
color-management remain blocked. No KMS offload, installation
or restart.

### P15.6 — isolate reservation versus exact-fence ordering

Add opt-in diagnostic controls TYPHON_TEST_RGB_DIRECT_FENCES and
TYPHON_TEST_RGB_HOST_FENCES. Transfer the actual producer write
sync-file to the consumer acknowledgement, and the actual consumer
read sync-file with the next producer command. Preserve reservation
import/export and waits in both controls. The direct mode adds an
EGL GPU wait for the exact fences; the host mode adds a checked
poll with a two-second timeout. The controls are mutually exclusive
with each other and with the serialized control. Log the iteration
of each pixel mismatch, preserving the existing default test path.

RTX 3060 Ti: one reservation-only run, two direct GPU runs, two
host-wait runs each passed all 96 previously accepted tiled layout
and extent cases (480/480 aggregate). Each also passed all 32
read-only ARGB snapshot checks (160 total). Four reservation
fences were observed pending across the five runs. Known small
layout failures and LINEAR exclusions remain. Controlled pending
fence regression (three extents) and three GLES regressions passed.
The previous intermittent corruption did not reproduce in any
mode, including baseline, so these runs cannot identify its root
cause or demonstrate that an added wait fixes it. No production
CPU wait, new layout allowlist, protocol activation or KMS changes.
No install/restart. Further work requires a reproducible failure
with per-iteration fence and producer/source readback evidence.

### P15.6 — per-stage RGB corruption instrumentation

Add independent diagnostic switches TYPHON_TEST_RGB_TRACE_SOURCE,
TYPHON_TEST_RGB_TRACE_PRODUCER and TYPHON_TEST_RGB_TRACE_FENCES.
Source capture renders an identity sample to a private RGBA8
attachment before publication of the shared read fence; readback
occurs after publication. Compare raw encoded codes against the
producer pattern as well as converted output against the transform
reference. Producer-local capture reads its own framebuffer before
exporting its write fence, deliberately introducing serialization.
Fence trace records zero-time poll and sync-file metadata before
the acquire wait, after consumer submit and after output readback,
retaining separate descriptors until the last observation.

RTX 3060 Ti: source/fence instrumentation reproduced two failures
among 96 previously accepted cases: XB24 modifiers
0x0300000000606011 and 0x0300000000606012 at 64x64, iteration zero.
In both, all 4096 raw samples were black RGB with opaque alpha,
and all converted samples failed. The original producer fence
and reservation export were both already readable before the
GPU wait; consumer completion was pending after submit and
readable after readback. No GL error. These observations locate
the corruption upstream of the color transform, not necessarily
in the driver: producer-local writing, import visibility, fixture
behavior and fence semantics remain candidates. The separate
producer-local readback control passed 96/96, and the source/fence
repeat passed 96/96. Producer readback can change ordering and
mask a race; the successful control is not proof that the failing
producer wrote valid pixels. The added consumer capture also
changes the GPU command stream. Three GLES regressions passed.
Keep production admission closed. No additional production waits,
layout allowlist, protocol activation, KMS changes or installation.

### P15.6 — deferred producer capture and targeted XB24 stress

Add TYPHON_TEST_RGB_TRACE_ASYNC_PRODUCER. Queue readback to two
separate private pixel-pack buffers (one per producer submission)
before exporting the write fence; map only after the consumer
closes the command channel. Compare the producer's framebuffer
codes with the original input and preserve evidence from both
iterations, including on consumer failure. Do not introduce an
explicit CPU wait, map or glFinish before consumer submission.
A GPU pixel-pack read is itself a new operation and may change
driver scheduling or visibility. It is mutually exclusive with
the synchronous producer readback control. Retain both error
reports if producer and consumer fail.

Add TYPHON_TEST_RGB_XB24_REPEAT: 32 fresh 64x64 allocations for
each of the previously failing XB24 modifiers 0x0300000000606011
and 0x0300000000606012. RTX 3060 Ti: deferred producer plus
consumer raw/fence tracing passed 64/64 targeted and 96/96
previously accepted full-matrix cases. All captured producer
pixels were exact, including known small-extent failures at the
consumer. Three GLES regressions passed. Three targeted controls
without producer PBO capture passed 61/64, 62/64 and 64/64
(187/192): five all-black first-iteration failures, all on
0x0300000000606011. No simultaneous producer capture of those
intermittent failures exists. The added pixel-pack operation
appears to perturb reproduction; it is not a proven fix.
Next isolate consumer import timing and producer visibility
without adding a producer read operation. No production changes,
CPU waits, public protocol, KMS activation, installation or restart.

### P15.6 — consumer import timing isolation

Add TYPHON_TEST_RGB_IMPORT_TIMING=early|submitted|completed.
Early retains the existing pre-producer consumer import. Submitted
omits that initial import and creates the consumer EGLImage/texture
after receiving the first producer submission acknowledgement,
before queuing the reservation GPU wait. Completed additionally
polls the original producer fence with a checked two-second timeout
before the first consumer import. Both late modes retain the same
import for the second iteration and release their private import
after settling consumer work. These are diagnostic controls, not
a change to the production import or synchronization policy.

RTX 3060 Ti: interleave three targeted XB24 stress rounds per mode,
32 fresh 64x64 allocations for each of modifiers
0x0300000000606011 and 0x0300000000606012 per round, with source
and fence tracing but no producer PBO. Early 192/192, submitted
192/192, completed 192/192 (576/576 aggregate). Three GLES
regressions passed. The intermittent failure did not reproduce
even in the early control; no evidence that late import is a fix.
The completed control adds a host wait and must not be promoted
to production based on these results. Continue with independent
producer/consumer import-order controls and explicit initialization
of previously unwritten private allocations, if further isolation
is needed. No production change, new layout admission, public
protocol, KMS activation, installation or restart.

### P15.6 — producer-first import and private allocation initialization

Extend the initial import timing control with producer-first:
the producer acknowledges its import before the consumer imports,
and the first write command is sent only after both imports.
TYPHON_TEST_RGB_INITIAL_CLEAR=1 adds a nonzero full-buffer clear
before the first pattern draw on the producer queue. It does not
introduce a host wait or extra fence. Both switches affect private
diagnostic allocations only; they must not initialize client memory.

RTX 3060 Ti targeted XB24 64x64 stress: three interleaved rounds,
64 fresh allocations per mode per round. Consumer-first without
clear 192/192, producer-first without clear 192/192, consumer-first
with clear 192/192, producer-first with clear 192/192. All 768
cases passed, with raw source and fence tracing enabled and no
producer PBO. Three GLES regressions passed. The baseline did not
reproduce the earlier intermittent corruption; neither ordering nor
initialization can be claimed to fix it. Retain these controls for
future driver investigations. Do not keep expanding a diagnostic
matrix indefinitely without a reproducible differential. Keep
unqualified external DMA-BUF conversion and physical offload gated;
prioritize independently verifiable renderer correctness and
bounded production admission next. No production change,
installation or restart.

### P15.6 — special consumer admission and texture precedence

Validate selected nonidentity snapshots before resource realization or
wallpaper/YUV shortcuts. Reject a cursor, mixed YUV/RGB interpretation,
unqualified DMA-BUF or conflicting canonical/lifecycle snapshots sharing
one draw-layer ID. Compare content identity and exact DMA-BUF ownership;
matching duplicate snapshots remain accepted. This is a renderer-level
frame admission check, not protocol transaction admission.

Only identity SHM may skip upload for wallpaper substitution. RGB
converted/invalid entries have precedence over provider wallpaper,
ordinary DMA-BUF, Vulkan YUV and external YUV draw routes. On identity
transition remove the RGB entry before any shortcut. Nonidentity
native CPU cursor upload, direct cursor DMA-BUF and GLES/Vulkan
normalization plan creation are rejected until their color contract
is qualified. Software/capture cursor nonidentity remains rejected by
the renderer preflight; no claim that arbitrary cursor descriptions
are supported.

Tests on mixed worktree: four GLES color tests including wallpaper
priority, invalidated output, conflicting lifecycle commit, cursor
rejection and identity restoration; two cursor DMA-BUF layout tests,
six GPU cursor tests, 21 wallpaper tests passed (one ignored).
Controlled native pending-fence qualification passed three extents.
Preflight adds a linear scan of inputs, conflict checks only for
selected nonidentity surfaces; no new GPU allocation or synchronous
wait for default sRGB. No performance delta measured. Public protocol,
external arbitrary client admission and physical KMS offload remain
gated. No install or restart.

### P15.6 — atomic tree color publication admission

Move nonidentity RGB validation out of per-node publication into
whole-tree preflight, including ready queued transactions and the
direct internal publication entry. Project earlier attachments and
metadata in publication order for repeated surface IDs. Untagged
attachment resets transfer; bufferless changes inherit current or
preceding content. Reject nonidentity DMA-BUF (including structurally
valid opaque LINEAR), cursor, unsupported SHM and mixed RGB/YUV.
Ordinary identity transactions need no projection allocation.
ColorContract rejection participates in existing transaction
settlement and queued dependent cancellation; trace reason
color_contract also blocks pending direct preparation. Existing
generic rejection metrics still group these with stale rejections.
No protocol error or client-facing nonidentity feature is added.

Mixed worktree library tests: 2/2 new focused tests, 82/82
surface_tree filter (includes both new tests), 68/68 color filter.
Reject a whole tree with invalid child while retaining original
root content and canceling a queued successor; validate projected
SHM versus DMA-BUF attachment, cursor and identity reset.
This does not prove admission of arbitrary client descriptions,
post-publication cursor role changes, GPU availability or physical
KMS offload. Public protocol remains gated. No installation/restart.

### P15.6 — post-publication cursor role admission

Reject assignment of a cursor role to a surface with precommitted
nonidentity RGB content before changing the permanent role or scene
metadata. Defensively reject adoption of existing nonidentity content
before materializing or cloning the current attachment. Whole-tree
color admission now checks the permanent cursor role as well as the
selected cursor ID set, including commits queued before role assignment.
Do not reinterpret the published buffer or discard the old role.
This is internal admission, not support for arbitrary cursor descriptions.

Mixed-worktree library tests: new role rejection test 1/1 (included
in surface_tree 83/83), image_color_wire 1/1 (versions 1 and 3).
Cursor filter 245/248, with three repeatable failures in resize
cursor restoration: custom_client_cursor_is_restored_after_resize,
hidden_client_cursor_is_overridden_during_resize, and
hidden_client_cursor_state_is_restored_after_resize. Existing ordinary
precommitted adoption and cursor commit/identity tests passed.
The three failures were reproduced individually; no isolated baseline
build was performed, so their origin is not established. Preserve
concurrent cursor/interaction changes rather than masking failures.

Protocol review: vendored wayland-protocols 0.32.13
color-management-v1 set_image_description requires acceptance of
every ready image description. Internal SHM-only nonidentity
admission, arbitrary external DMA-BUF restrictions and unsupported
cursor conversion cannot satisfy a general nonidentity advertisement.
Keep qualified_native.color_management false; no new public flag,
KMS offload, installation or restart.

### P15.6 — cursor restoration regression fixture audit

The three resize cursor failures reproduced with pointer logging:
the cursor claim survives the interaction override, but terminal
focus refresh reports no target. The fixture expands 160x120 client
content to a visual preview while leaving the original buffer attached
and moving the pointer beyond that content. Current natural-scale
resize rendering deliberately does not stretch the old client buffer
to fill newly exposed space. A hit-test miss there is not evidence of
a color-admission regression. Do not fabricate client focus or restore
its hide claim over an uncommitted region.

Correct the restoration fixtures to publish the acknowledged resized
buffer before ending the interaction. Preserve the original scenario
as a separate regression test for both custom and hidden cursors:
release over an uncommitted preview clears the interaction override
and returns to the visible theme cursor without a client overlay.
No production changes to cursor selection, geometry or color.

Mixed-worktree library tests: output_keyboard_cursor 72/72,
cursor filter 249/249 (overlapping suites). Previously failing three
cases now pass with actual resized content; the old scenario remains
covered with the appropriate expectation. No isolated baseline build,
physical offload, protocol activation, installation or restart.

### P15.7 — linear RGB projection and bounded cache reconciliation

Replace repeated reverse-prefix searches with scalar projected state
per surface ID, in expected linear time. Single-node transactions
avoid hash allocation. All-identity attachment/reset transactions
skip prior-buffer lookup in the early predicate. SHM Linear and
Gamma22 share the same currently supported layout set. Attachments
reset transfer and YUV state; retained commits update only explicit
metadata. Nonidentity DMA-BUF and cursor gates remain unchanged.
RGB entry reconciliation records liveness and exact matches in one
scene walk, with inline capacity for eight cache entries. Proof
retirement remains a separate bounded scan; invalid entries cannot
become valid merely by reconciliation. Warm the authoritative cache
before measuring cache hits.

Mixed-worktree tests: RGB projection 3/3 (including 132 interleaved
commits), surface_tree 84/84, GLES color 4/4. RTX 3060 Ti debug
microbenchmark (preuploaded source, reused target):
1080p 308.1 ns cache hit, 27.9 us submit, 73.6 us submit+finish;
1440p 291.2 ns, 25.7 us, 90.1 us;
4K 278.5 ns, 25.5 us, 151.0 us.
No controlled before/after or whole-frame CPU measurement; these
are not speedup claims. Pending-fence native test failed in two
runs, each passing two of three extents: 64x64 failed first run,
257x129 failed traced repeat, both AR24 0x0300000000606010.
Traced repeat showed 33023/33153 raw mismatches before the RGB
resource conversion or pending gate, with original/reservation
fences readable after readback. All four extents reaching the
controlled gate passed the 20 ms pending observation. Earlier
intermittent corruption remains unresolved and not qualified.
No public protocol, new modifier allowlist, physical offload,
installation or restart.

### P15.7 — avoid redundant GLES prepass state mutations

Use the actual queried context state rather than a global shadow
cache. Disable/re-enable only capabilities initially enabled;
change and restore active texture, sampler, viewport, color mask,
program and VAO only when needed. Reused targets avoid redundant
source binding when already bound. Remove the duplicate private
draw-FBO bind during detachment; retain framebuffer completeness
validation and real state queries. On early FBO rejection restore
only state actually touched. Existing reusable entry remains invalid
on draw failure instead of immediately exposing the raw fallback.
No additional production GPU waits or default sRGB allocation.

New GLES state regression exercises separate draw/read FBOs, texture
units zero and one, sampler, VAO, viewport, mask, enable flags and
program across allocation, reuse and authoritative hit (1/1).
Four GLES color regressions and invalid sync-file rejection passed.
Native pending-fence test with serialized producer diagnostic
control passed 3/3 extents, 70,017 actual prepass pixels and all
three controlled 20 ms holds. This is not qualification of the
previous intermittent concurrent corruption.

Three before and three after debug benchmark runs on RTX 3060 Ti,
median of run medians, same source/target workload:
1080p CPU submit 25.8 -> 24.0 us; submit+finish 73.8 -> 71.8 us;
1440p 25.4 -> 24.7 us; 96.9 -> 95.7 us;
4K 26.3 -> 24.6 us; 166.2 -> 163.7 us.
Cache hit 276.9 -> 293.5 ns, 277.8 -> 291.2 ns,
280.0 -> 285.0 ns respectively; hit branch was unchanged.
Small sequential benchmark sample, mixed worktree/live GPU,
not a statistically controlled whole-compositor speedup.
No public protocol, physical offload, install or restart.

### P15.7 — authoritative SHM damage-scoped RGB conversion

Keep a completed conversion journal baseline independently of
draw visibility: reconciliation hides stale output but a real
failure invalidates its journal evidence. Require canonical SHM,
authoritative complete damage coverage, increasing commit counter,
same surface/buffer/texture/extent/transfer/alpha storage and
continuity of the uploaded source (reuse or incremental upload).
Source recreation/full resync forces full conversion even if GL
recycles the numeric name. Empty damage advances the exact
snapshot without a draw. Up to 32 rectangles are conservatively
bounded into one scissor rectangle; if it covers more than half
the texture, or history/identity is uncertain, redraw the whole
texture. Preserve scissor state and texture row orientation.
DMA-BUF remains full-conversion only; no change to its fence contract.

Mixed-worktree GLES test compares partial versus complete output
for asymmetric 8x6 ARGB Linear and XRGB Gamma22 snapshots, exact
outside-damage pixels, empty damage, lost history, counter rollback,
untrusted journal and invalidated baseline, and scissor restoration.
Four GLES color regressions and GL state test passed; serialized
producer native controlled fence diagnostic 3/3 extents and
70,017 actual packed resource pixels passed. No end-to-end
partial-update timing measurement or independent full renderer
integration stress yet. Earlier concurrent DMA-BUF corruption
remains unresolved. No public protocol, physical offload,
installation or restart.

### P15.7 — bounded multi-region RGB damage planner

Replace a single bounding rectangle with up to four inline regions,
processing at most 32 input rectangles. Clip before union; greedily
merge the lowest extra-area pair when required by the region cap or
when cheaper under a heuristic per-extra-draw penalty of min(32768,
max(1, surface_area/64)) pixels. Compare aggregate region cost with
the single bounding rectangle; fall back to full conversion above
half the texture. The penalty and threshold are conservative policy,
not a hardware-calibrated optimum. One state capture/restore and
one bound framebuffer per conversion; scissor and draw per region.
No additional synchronization or target allocations.

Coverage property test: 2176 deterministic randomized rectangle sets
on 32x24, including clipping, overlap and input-cap fallback.
Pixel-equivalence test now also covers two distant changed corners
for ARGB Linear and XRGB Gamma22. RGB filter 17 passed, 3 ignored;
GLES color filter 4/4 (overlapping); native serialized producer
pending-gate diagnostic 3/3. Earlier unsynchronized-observation
corruption remains unqualified.

RTX 3060 Ti debug microbenchmark, preuploaded source and reused
target, 3 runs x 32 measured samples per shape after 8 warmups,
median of run medians, CPU submit plus glFinish wall time (us).
1080p: 1% 44.00, 5% 44.92, 25% 50.89, 50% 60.56,
4 separate 1% corner rectangles 50.55, full 74.16.
1440p: 44.19, 45.81, 57.78, 71.84, 50.79, 99.22.
4K: 45.09, 49.37, 75.41, 106.33, 53.88, 166.88.
4-corner CPU submit 34.16/33.55/33.99 us vs full
26.96/28.22/27.60 us. Previous bounding policy would choose
full conversion on this shape; no separate old-binary benchmark.
No actual SHM upload in timed region, GPU-only timestamps,
whole-frame or release-build speedup claim. DMA-BUF policy unchanged.
No protocol activation, physical offload, installation or restart.

### P15.7 — integrated SHM journal and RGB resource regression

Exercise the actual renderer resource realization and lifetime
reconciliation rather than a manually uploaded source. For each of
ARGB8888 Linear and XRGB8888 Gamma22, use a 64x48 canonical SHM
snapshot, two distant 2x3 damaged regions, an empty commit and
history-loss recovery. Verify exact preservation of unchanged
pixels, updated alpha, target reuse, and byte-for-byte equivalence
to the subsequent full resync. Verify that later history loss
refreshes content outside the earlier damaged regions.
The sparse upload transfers 48 bytes instead of 12,288 bytes;
empty damage transfers zero and history loss forces 12,288 bytes.
These are source-upload counters for this fixture, not GPU traffic
or measured frame-time savings.

Mixed-worktree debug validation: integrated regression 1/1,
RGB filter 32 passed (3 ignored), SHM resource update 7/7,
normal RGB composition 1/1 (overlapping filters). No production
change, benchmark rerun, physical offload, install or restart.
The earlier native DMA-BUF corruption remains unqualified.

### P15.7 — split producer completion and consumer ordering controls

Add TYPHON_TEST_RGB_AR24_REPEAT: 16 fresh allocations at each of
64x64, 128x256 and 257x129, restricted to the previously failing
AR24 modifier 0x0300000000606010. A failed extent excludes the
pair; the repeat mode is diagnostic and does not assert success.
Split the serialized control into TYPHON_TEST_RGB_FINISH_PRODUCER
(glFinish after write-fence export/import, before acknowledgement)
and TYPHON_TEST_RGB_DEFER_NEXT_WRITE (send the second command only
after the first readback has been validated). Preserve exact read
fence ownership when combining deferral with direct/host controls.

RTX 3060 Ti, NVIDIA 620.85.02, current mixed worktree, raw consumer
tracing enabled: reservation-only 43/48, defer-only 42/48,
producer-finish-only 48/48, both 48/48. A second series with
additional fence tracing: exact GPU waits 38/48, checked exact
host waits 39/48, reservation-only 37/48. Total 295/336.
All 41 failures reported first-iteration raw and transformed
mismatches, with zero-valued samples and no GL error. One traced
host-wait failure had readable original and reservation sync-files
before wait, pending consumer fence after submit, and readable
completion after readback. Second-write overlap is not necessary
for failure. Exact fence waiting alone is insufficient on this
fixture. Producer finish suppresses the observed corruption in
these runs, but may change command submission, memory visibility
or timing; no proof of the driver-level root cause or permanent fix.
No producer-side capture of a failing allocation in this series.

Five GLES color tests passed; debug test binary built successfully.
Retain the production admission gates and do not add glFinish or
host waits to the rendering path. Next isolate producer-local
content versus consumer import visibility after a failed first
read without altering pre-failure GPU work. No public protocol,
physical offload, installation or restart.

### P15.7 — post-failure producer and import inspection

Add TYPHON_TEST_RGB_POST_FAILURE, requiring raw consumer tracing
and forbidding earlier producer capture. Defer the second write
until first-read validation; after a raw mismatch and successful
GL readback, send a separate inspection command to the producer.
Read its existing framebuffer without writing new content, then
sample the original consumer import again and a freshly imported
texture. The inspection never changes the initial failure verdict
or admits the allocation. No new producer GL commands are issued
before the initial failing observation.

RTX 3060 Ti, NVIDIA 620.85.02, AR24 modifier
0x0300000000606010, three rounds of 48 fresh allocations:
37/48, 37/48, 42/48 initially passed (116/144).
All 28 failures occurred on iteration zero: nine 64x64,
nine 128x256 and ten 257x129. All three subsequent captures
matched every expected raw RGBA code in every failing allocation:
663,306 pixels per stage, 1,989,918 total, zero mismatches.
No second write or replacement allocation was needed for the
original import to recover. The producer framebuffer read itself
can force progress or visibility, and no consumer-only retry
preceded it in this experiment. This does not establish that
the contents were already visible when the initial fence
signaled, nor identify a specific driver defect.
Next compare consumer-only retry before producer inspection,
and separate producer submission/visibility controls.
Five GLES color regressions passed; debug test binary compiled.
Keep the production admission gate closed; no production change,
offload, protocol activation, installation or restart.

### P15.7 — consumer-only retry before producer inspection

Add TYPHON_TEST_RGB_CONSUMER_FIRST_RETRY, requiring the existing
post-failure mode. After the first raw mismatch, sample the same
consumer import again before sending any producer inspection
command or importing a fresh image. The producer is still waiting
for a command; no second write is permitted. The initial failure
verdict remains unchanged irrespective of subsequent captures.

RTX 3060 Ti, NVIDIA 620.85.02, AR24 modifier
0x0300000000606010: three rounds of 48 allocations, 44/48,
47/48 and 43/48 initially passed (134/144). Ten initial failures
(four 64x64, one 128x256, five 257x129). All ten consumer-only
retries matched all 214,917 expected pixels, before intervention
in the producer. Subsequent producer framebuffer, original import
and fresh import captures also matched 214,917 pixels each.
No incomplete inspections. This demonstrates recovery without
producer-side readback, glFinish or reimport in the observed cases.
It does not distinguish elapsed time from additional consumer GL
operations or establish a safe retry policy for arbitrary content.
No production retry, additional waits or new qualification.
Debug binary compiled and five GLES color regressions passed.
Next isolate retry timing and individual consumer operations,
without treating a correct second sample as initial qualification.
No installation, restart, public protocol or offload activation.

### P15.7 — distinguish stored readback from fresh texture sampling

Add bounded diagnostic TYPHON_TEST_RGB_PRE_SAMPLE_DELAY_US (0 to
10,000 microseconds after queuing the acquire wait),
TYPHON_TEST_RGB_PRE_SAMPLE_FINISH (consumer queue drain), and
TYPHON_TEST_RGB_RETRY_PROBE=stored|source. The latter reads the
already-rendered private capture or the existing consumer source
FBO, respectively, without a new draw, before the ordinary
consumer-only retry. These probes require post-failure inspection
and do not change the original failure verdict.

RTX 3060 Ti, NVIDIA 620.85.02, AR24 0x0300000000606010:
stored probe 47/48, source probe 48/48, 1 ms delay 48/48,
5 ms delay 48/48, consumer finish 48/48, unmodified baseline
48/48 (287/288 aggregate). GPU utilization was 1% when checked
before the experiment; workloads were not controlled.
The sole failure was 128x256. Re-reading the existing private
capture still returned 32,640/32,768 incorrect pixels; a fresh
sample of the same import immediately returned all 32,768 correct
pixels, before producer intervention. All later captures matched.
Thus a transient readback of the private output alone does not
explain this observation. The source-FBO probe was not exercised
by a failure. The baseline also passed, so neither delay nor
consumer finish is a proven mitigation or a measured recovery
interval. Five GLES color regressions passed, debug binary built.
Keep external admission closed; no production waits, retries,
installation, restart, or offload activation.

### P15.7 — independent GPU pressure and producer submission controls

Add ignored rgb_independent_gpu_pressure: independent GLES context,
private 1024x1024 RGBA8 attachment, four draws per batch with an
explicit finish and 1 ms pause, bounded to 1–30 seconds. No shared
DMA-BUF or physical display ownership. Add diagnostic producer
submission modes baseline, extra glFlush before fence creation,
and draw/read framebuffer unbind before fence creation. None
changes production GL or synchronization.

RTX 3060 Ti / NVIDIA 620.85.02, AR24 modifier
0x0300000000606010: without the independent workload 48/48;
with workload baseline 48/48, extra producer flush 48/48,
producer framebuffer unbind 48/48 (192/192 aggregate).
Independent workload confirmed NVIDIA renderer and completed
22,046 four-draw batches in 30 seconds. NVIDIA utilization
samples during workload were 22–46%, peak temperature 54.59 C.
This is moderate independent graphics pressure, not a controlled
saturation test or an isolated memory-bandwidth stress. No
failures occurred, including the loaded baseline, so none of
the extra operations is demonstrated to fix the intermittent
issue and the earlier source-FBO recovery probe remains
unexercised. Avoid indefinite diagnostic matrices without a
reproducible differential; retain the external DMA-BUF gate
and advance independently verifiable work.
Five GLES color regressions passed, debug test binary built.
No production changes, installation, restart or offload.

## P16.1 — Incremental eligibility: single-surface coverage fast path

The existing optional exact-input coverage memo is separate from
per-publication admission. Add a direct structural path for exactly
one surface, exactly one render target and no decorations. Check
application membership, popup exclusion, and full output intersection;
rebuild current opacity, backend and DMA-BUF metadata on every call.
All other scenes retain the grouped analyzer. No cached buffer lease,
candidate, effect result, synchronization or physical-state decision
is reused. The optional coverage memo policy is unchanged.

Compare the fast path against the unchanged grouped algorithm across
three parent-link states, five target geometries, both application
and layer classifications, popup membership and two opacity states
(240 combinations). Existing coverage tests: eight passed, one
benchmark ignored. Library direct scanout filter: 70 passed; native
direct scanout filter: 50 passed. Mixed worktree validation.

Debug CPU microbenchmark, 8 interleaved rounds x 20,000 calls per
variant, upper median, single synthetic SHM surface, warm topology:
covering 2366.2 ns grouped vs 304.1 ns fast (-87.1%);
uncovered 1410.4 ns vs 176.9 ns (-87.5%).
This measures the isolated coverage routine, not full scene admission;
the outer coverage prefilter can already skip uncovered scenes, and
multi-surface scenes use the existing path. No release benchmark,
physical qualification, installation or restart. Continue with exact
multi-surface structural proofs and differential invalidation tests
without weakening admission guards.

## P16.2–P16.6 — bounded incremental structural coverage

Use the existing exact-input shared visual topology for 2–32 surfaces,
with equal target count and no decoration instances. Larger or decorated
scenes retain the reference grouped analyzer. Encode coverage/intersection
per surface and application/layer/popup classifications per group as five
u32 masks. Cache one structural proof per reactor thread, including negative
proofs; the owning Arc prevents pointer reuse from aliasing a prior topology.
A hit requires pointer identity of the shared topology and equality of all
five masks. Topology itself is keyed by ordered IDs, parent links, render
parent links and popup membership. Role and geometry predicates are
recomputed each invocation. Exact target rectangles, opacity, backend,
buffer format and modifier are materialized from the current surfaces,
never from the cached proof. The optional full coverage memo is unchanged.
This is cross-frame structural proof reuse, not cross-frame candidate,
effect, acquire-fence, lease or KMS qualification reuse.

Differential test: 4,096 deterministic mutation rounds, two opacity states
per round (8,192 comparisons); reorder, missing parents, cycles, popup
splits, role classifications, render parents, coverage/intersection and
live opacity. Assert equality against the grouped reference and actual
structural cache hits. Coverage suite 9 passed, 2 benchmark tests ignored;
library direct scanout 70 passed; native direct scanout 50 passed. Debug
compilation and git diff --check passed in the existing mixed worktree.

Debug CPU microbenchmark, eight interleaved rounds of 10,000 calls per
variant, stable topology, one covering root and off-output independent
roots; upper median nanoseconds:
  2 surfaces: 3001.2 -> 1230.8
  4 surfaces: 3942.7 -> 1576.3
  8 surfaces: 5971.5 -> 2149.5
 16 surfaces: 9648.3 -> 3202.6
 32 surfaces: 16605.3 -> 5325.0
Results isolate coverage, not full eligibility or end-to-end latency.
No release, topology-churn, physical or full-compositor A/B benchmark.
P16 software increment complete for the bounded scope; external
DMA-BUF color admission restrictions unchanged. No installation/restart.

## P17.1 — Predictive promotion: bounded speculative residency

P11's opt-in pending allocation preparation already moves registration
before publication when the scheduler is idle. Its cache admission reserves
one free slot but allows abandoned predictions to occupy almost every other
slot over time. Bound unconsumed speculative registrations to one exact
image key per output cache. A subsequent prediction cannot displace a live
or externally pinned speculative allocation; a dead unpinned cold entry
can be reclaimed by the ordinary identity lifetime rule. Normal lookup
consumes the budget only for the exact key, and normal reclaim, session
rebind and disarmed clear release it. Failed registration consumes no budget.
Existing validation, production eviction rules and allocation stability
remain authoritative. The tracked key owns no buffer or presentation lease.

Fake-DRM regression: 64 distinct predictions after one cold registration
produce no additional imports; the exact normal lookup reuses the original
framebuffer and frees the budget. A dead but pinned cold entry cannot be
reclaimed; dropping the pin permits one replacement. Rebind, failed AddFB2
and disarmed clear release the budget. Existing cache tests: 17 passed;
native direct_scanout filter: 50 passed. Formatting and diff check passed.
No physical latency measurement; a live unused speculative entry may
intentionally suppress further speculation until consumed or normally
evicted. Pending preparation stays opt-in; no new timer, acquire bypass,
speculative atomic commit, install or restart. Next: eligibility prediction
and stale reservation handling before expanding scheduler preparation.

## P17.2–P17.6 — deadline-aware adaptive preparation

Keep pending direct registration opt-in (TYPHON_DIRECT_PENDING_PREPARE=1).
The predictor cannot publish an attachment, wait on an acquire fence,
obtain a queue permit, override a KMS verdict or change normal promotion.
Restrict new speculation to idle/refresh/buffer-wait scheduler decisions,
compatible cursor, uninhibited output, no recovery/render/busy primary lane,
and the existing exact pending-work candidate and metadata checks.
For a known mixed allocation pool, allow preparation only after three
distinct qualified publications; the real four-publication gate remains
unchanged. Unknown/new owner may explore, but all admission rules apply.

The record is retained only for a live exact pending reservation or the
matching published candidate. Otherwise discard the weak record; unused
actual preparations count as missed predictions, not rejected KMS jobs.
Exact last-attempt identity deduplicates registration; cache capacity
and lifetime protections from P17.1 remain. Normal exact cache lookup
counts a reuse only if the same framebuffer instance was prepared.
Epoch/validation invalidation and DRM disarm reset prediction state.

At import admission compare remaining reservation time with the earliest
known scheduler/render-start deadline, converted from a fresh monotonic
sample. Unknown clock fails closed. Initial estimated import cost 500 us,
250 us guard; subsequent measurements raise the estimate immediately and
decay it by at most one eighth per measured import. No actual ioctl bound
is implied. Failures and unused preparations back off 4/8/16/32/64 ms,
capped at 64 ms; exact reuse resets backoff. This is a bounded heuristic,
not a guarantee of available GPU/DRM service time. No additional wakeups.

Validation: native predictive_preparation 5 passed (including P17.1),
native direct_scanout 50 passed, library pending_direct_reservation
2 passed, library direct_scanout 70 passed. CPU debug microbenchmark
8 rounds of 120,000 decisions, learned 1 ms cost, synthetic deadlines
0.5/2/10 ms: 80,000/120,000 admitted per round, median 56.8 ns per
budget check. Excludes scene inspection, actual import and KMS work.
Six pre-existing compiler warnings. Physical A/B preparation hit rate,
ioctl tail latency and end-to-end promotion latency remain unmeasured;
no default activation, installation, restart or external DMA-BUF offload.

## P1–P17 integrated software review

Reviewed phase history, scene decision and coverage, direct import and
validation policy, worker qualification and ownership, fallback and
reservation gates, overlay assignment, RGB admission, and preparation
prediction. Run unique relevant test names in each existing debug test
binary, serially, without executing ignored hardware diagnostics:
native 739 passed, 7 ignored (one additional pressure test explicitly
skipped); library 556 passed, 2 ignored. No failures. These are separate
binary counts, not a claim of 1295 distinct source-level behaviors.
Logs: /tmp/typhon-p1-p17-review.h86ODB/{native,lib}.log.
The baseline is the existing mixed worktree with 221 unrelated changes.

Correct one prediction-liveness issue: a busy scheduler lane previously
erased the root argument used for both import permission and reservation
validity. Separate the candidate root from permission to initiate new
speculative imports. Retain exact live metadata on contention, while
continuing to invalidate expiry, replacement, and incompatible scenes.
When new work is disallowed and no record exists, return before querying
pending trees. The same original expiry applies; no timer, lease,
publication, or real admission rule changes. The existing early
pageflip-deferral guard already precedes consumption of the record.
Extend the reservation test with original-deadline, missing observation,
changed acquire ID and changed lifetime checks. Rebuild and rerun:
library pending reservation 2 passed; native predictive preparation
5 passed, one benchmark ignored; native direct_scanout 50 passed.

Outstanding qualification: P11 unpublished acquire-ready semantics remain
conservative; no unsignaled real KMS submission. P12 transformed primary
and overlay geometry remains opt-in. P14 optimizes compatible overlays,
not a global primary/cursor migration solver or measured bandwidth model.
P15 external nonidentity RGB DMA-BUF remains unqualified after intermittent
first-sample corruption; physical modern color TEST_ONLY is still pending
under authorized master and public color-management remains gated.
P16 bounded proof reuse does not cache eligibility itself; release and
topology-churn benchmarks are missing. P17 retains synchronous DRM import
as opt-in reactor work, estimates rather than bounds ioctl latency, and
can suppress further predictions while a live cold entry occupies its
one-entry budget. The positive direct validation key still fingerprints
plane layout with a u64 hash rather than comparing every descriptor;
the normal production import and real commit remain authoritative.
Physical A/B and production deployment are separate P18 requirements.
No activation, installation, restart or physical presentation changes.

## P18.1 — non-disruptive hardware baseline and isolated qualification

2026-12-10, Kaiser, RTX 3060 Ti / NVIDIA 620.85.02. Active Typhon
PID 1062 started at 18:23 local time, executable inode 3420032
(169839376 bytes, timestamp 2026-12-09 20:31, deleted/replaced).
Installed path inode 3420291 (172759712 bytes, 2026-12-10 18:30).
Source HEAD c5509b32 at measurement. The live process is not the
current source build. Treat these read-only session counters as a
historical operational baseline only, not P16/P17 hardware evidence.

DP-1 1920x1080 at 164999 mHz, 10-bit, atomic backend, hardware
cursor, worker transport, VRR auto/available, triple auto.
Doctor: direct available but not active at sampling; no covering
application and contributing effects require composition. Cumulative
direct candidate checks 471552, accepted 471390, import cache hits
471296/471390 (99.9801%), validation cache hits 384667/471390
(81.6027%), TEST_ONLY attempts 86714 with zero rejections, real
submissions/presentations 471302 with zero submit rejections,
405 entries and 405 exits. This is not a scanout coverage fraction
or a controlled workload. No physical latency advantage inferred.

First performance observation, p50/p95/p99 in us:
commit-to-present 3988/5371/5475, pageflip interval 6060/6101/6153,
worker ioctl 150/250/375, queue residence 50/150/375, CPU render
1000/2000/5000. A later saved snapshot has commit-to-present
4344/5365/5428 and pageflip interval 6060/6111/6145; ioctl, queue
and CPU percentiles unchanged. Worker enqueued/submitted 930388
each, rejected zero (all job types). Histograms and rolling statistics
have different scopes; do not subtract percentiles or call them
input-to-photon. Doctor also reports unrelated degraded dmem.low
and ordinary SCHED_OTHER background scheduling.

On current debug test binaries, actual separate DRM FD capability
and property-blob tests passed for plane 65 (4 color chains) and
202 (2 chains). No rejected roots; 96-byte CTM blob roundtrip
passed on both without atomic submission. Primary encoded-program
model: 256 8-bit and 1024 10-bit separable input samples, zero
rounded output-code differences. Real render-node syncobj acquire
guard passed with required device access. This validates discovery,
blob lifecycle, numerical model and signaled-fence transport, not
physical pixel accuracy or modern color modesetting.
modetest -D did not accept the device path in this invocation;
actual Rust probe succeeded on /dev/dri/card1.

Three fresh AR24 0x0300000000606010 render-node diagnostic rounds
with source tracing: 48/48, 47/48, 48/48 (143/144). Failure at
128x256, first iteration: 32640/32768 raw and converted pixels
incorrect, maximum code delta 253, GL error 0. Repeat mode exits
successfully by design even when a pair is excluded; count extents,
not libtest process status. External RGB admission remains closed.
Existing qualify-direct-scanout self-test passed; qualify-presentation
dry-run printed the existing matrix. Live matrix is session-owning,
not executed. Evidence retained locally in
/tmp/typhon-p18-baseline.wcbsLy.

Next qualification stages: P18.2 provenance-bound release build and
paired trace capture with a controlled fullscreen workload; P18.3
direct/composed and VRR/pacing transitions including below-floor
cadence, cursor and overlay; P18.4 opt-in geometry and preparation
A/B; P18.5 authorized modern color master/pixel qualification;
P18.6 repeated stress, comparative measurements and deployment gate.
Do not start another native compositor or acquire DRM master while
the active session owns it. No installation, restart, modeset,
trace configuration change or experimental feature activation.

### P18.2 — provenance-bound release and live synthetic admission smoke

Release build on existing target, cargo build --release --locked --bin
oblivion-one --jobs 3, Rust 1.94.0, thin LTO, line tables, finished in
4m11s with seven warnings. Git HEAD 389776f022b1f6a269532125862d8041b3d415cd,
tracked-diff SHA-256 1d839ded6ff03d20204e496bec1e516d2173b127a93bb9a9b766defcecc2551e,
22 untracked files fingerprinted, before/after fingerprints identical.
These identify tracked changes/nonignored untracked files, not a hermetic
build or every external dependency. Release SHA-256:
c52213e99d471a1357c5c88db3146fe00812f7526fd6a4e069dad42961f96229.
After user installation and session relaunch, PID 1021 /proc executable
matches that SHA exactly, shell PID 1087 active, DP-1 1920x1080 164999 mHz
10-bit, atomic worker transport. No modification of feature flags.

Use an isolated mpv --no-config synthetic lavfi testsrc2 1920x1080
120 Hz, no audio, 3s warmup and 7s aggregate counter intervals. Do not
capture screen pixels or activate presentation/surface trace in a
personal session; store only numeric counter deltas. All probe clients
terminated after sampling. The initial harness aborted on doctor exit
7 (warning-bearing valid JSON); fixed to parse successful/diagnostic
responses. Evidence /tmp/typhon-p18-live.L19WsA/{samples,egl-samples}.jsonl.

Vulkan gpu-next: fullscreen 840 and 835 worker submissions; windowed
1088 and 1092. Zero worker rejections, zero direct presentations.
A fullscreen diagnostic showed AB4H format_not_proven_opaque.
EGL gpu with rgba8 FBO: fullscreen 841 submissions (840 enqueues,
snapshot boundary), windowed 1075; no rejection. Fullscreen XRGB8888
scene candidate eligible, 841 candidate checks, zero accepted; first
runtime blocker scanout_allocation_unproven, last scanout_allocation_pool_unstable.
This is not a KMS TEST_ONLY failure: buffer pool provenance/stability
admission prevents the experiment from reaching actual direct submission.
Do not weaken the NVIDIA allocation feedback contract or four-publication
recovery gate to manufacture a successful benchmark. The synthetic workload
does not yet qualify direct presentation. Overall 5771 observed worker
submission deltas, zero worker rejection deltas; not an input-to-photon
measurement, controlled direct-vs-composed A/B or trace qualification.
P18.2 release provenance verified; direct workload and trace qualification
still pending. Next use a dedicated opaque scanout allocation client
that follows surface feedback and replaces its pool after the offer.
Keep trace capture limited to a controlled test session/workload, not
personal applications. No screenshot, content capture, restart or
new installation during these tests.

### Local deployment — opt-in direct scanout features default on

At the sole user's request, DIRECT_GEOMETRY, DIRECT_COVERAGE_CACHE, and
DIRECT_PENDING_PREPARE now default to enabled when their TYPHON_ environment
variable is absent. Explicit 1 enables and 0 disables; other explicit values
remain disabled. Virtual resolution still disables geometry. Geometry still
excludes direct asynchronous flips, and exact KMS and synchronization gates
are unchanged. Coverage memoization may cost more than recomputation in
some scenes; pending import remains bounded and adaptive. These are local
deployment choices, not new physical qualification or measured speedups.
The overlay and RGB/color qualification diagnostics remain opt-in. Previous
opt-in notes describe historical policy, superseded by this local default.
A fresh release installation and session restart are required.
