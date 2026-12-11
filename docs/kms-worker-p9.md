# KMS worker P2-P9 qualification boundary

The worker retains one kernel-owned atomic commit and at most one queued
successor. Exact bundle identities, output generations and CRTC IDs determine
dependency readiness. A queued successor cannot satisfy its own prerequisite.
Cursor fusion remains restricted to the pre-freeze mailbox, with the same
presentation reservation, validation base and revision ordering. The arbiter,
swapchain and transaction ledger still own the physical submission capacity.
## P3/P4 bounded fusion and reordering

Fusion now verifies the cursor transaction's CRTC properties, generation,
reservation, validation base and cursor revision before combining it with a
primary. It rejects visible hardware cursor updates over a frozen software
cursor. When an optional independent cursor was fused into an originally
cursor-preserving primary and TEST_ONLY rejects the combined request, the
worker returns that cursor, invalidates dependencies on the fused identity,
restores the original primary and requires a fresh TEST_ONLY before submission.

Guarded pre-admission cursor reordering is enabled by default.
Set `TYPHON_KMS_READY_REORDER=0` in the launch environment to disable it. It can
service position-only hardware cursor work ahead of a later READY primary
that has not been admitted. It requires fixed-refresh ordering, the same
clock generation, a remaining dispatch window, no pending KMS commit or
sidecar, unchanged output properties, no predictive pacing owner, and a
primary that preserves the cursor plane. Pull-in preserves input age and
never postpones the original freshness deadline. The ordinary arbiter and
one-successor capacity remain unchanged.

A primary bundle can now carry multiple disjoint overlay-plane writes.
The worker validates the full set and lease identity, requires combined
TEST_ONLY for a multi-overlay batch, and promotes or retires every affected
lease on the same confirmed pageflip. The request builder rejects duplicate
or unknown planes before appending any overlay writes. Common empty/single
update conversion uses inline storage. The experimental promotion planner
prefers an existing compatible plane, can select a different compatible
plane, and migrates with an atomic attach/detach batch. Failed detaches
remain retryable from confirmed presented ownership.

The scene planner can select several independent nonoverlapping windows,
subject to frozen-frame evidence, per-window stability, compatible planes,
and the combined atomic test. Promotion and multi-overlay planning default
to enabled; set TYPHON_OVERLAY_PROMOTION=0 to disable all promotion, or
TYPHON_MULTI_OVERLAY=0 to retain single-window promotion. No launch profile
is required. Combined test rejection falls back to the composed primary
and detaches optional overlays, with a 500 ms cooldown.
The P4 follow-up adds explicit resource dependency checks, exact-output
sidecar selection, same-frame disjoint overlay fusion and deadline-budgeted
fallback to the largest overlay. Independent overlay retirement has its own
ledger transaction, bundle owner, timing model, atomic arbiter identity,
TEST_ONLY request and pageflip acknowledgement. It is admitted only on an
idle fixed-refresh lane when the overlay A/B switch is off and every visible
overlay lease identifies the exact equivalent composed primary. No primary
or cursor write, render, frame callback or new content publication is needed.
Rejection retains the visible leases and requests ordinary composition.
A stale or missing equivalence proof blocks retirement. Content-changing
overlay-only updates remain unsupported: the composed primary still includes
the client pixels and would become stale for capture and fallback. General
reordering of arbitrary independent queued transactions is likewise not
enabled; physical admission remains bounded to a single successor.
Confirmed primary property deltas default to enabled; set
TYPHON_KMS_PROPERTY_DELTAS=0 to retain full property writes.
Hardware qualification and physical latency measurements remain outstanding.

## Adaptive hold policy

The default is bounded adaptive holding. On a rebuilt running session,
select or restore it with:

    astreactl presentation set held=adaptive

Restore the baseline with:

    astreactl presentation set held=immediate

Adaptive holds only an eligible fixed-refresh composited primary, by at most
250 microseconds relative to the earliest legal submission, with twice the
learned dispatch budget reserved. Cold history, outstanding tail guard or
recent EBUSY suppresses optional holding. EBUSY extends a 250 ms per-class
cooldown. Cursor-only scheduling and direct scanout retain their usual
behavior. This is measured-dispatch-aware, not a proven vendor-specific
physical-latch predictor. It does not guarantee that an optional hold improves
latency.

## Hardware comparison

Use fresh separate logs and the same GPU, driver, monitor mode, refresh rate,
power state, workload, VRR/tearing policy and instrumentation settings for
Typhon immediate, Typhon adaptive and KWin. Test idle, cursor-only, animated
desktop, fullscreen composition, direct scanout, GPU saturation, modesets,
hotplug and session recovery. Repeat trials in randomized order; separate cold
and warm observations. Report frame delivery and deadline misses, median and
p95/p99 latency, CPU consumption, atomic ioctls, EBUSY, dropped frames and
pageflip timeouts. Measure cursor-to-photon latency externally for a physical
claim; an ioctl return is not a physical presentation timestamp.

For each Typhon run, capture the final quiescent worker metrics and run:

    bin/qualify-kms-worker path/to/session.log

Use the original stdout log from the instrumented build. The checker reads
complete `perf native.scheduler` records, groups by worker process, birth
timestamp and serial, and validates every observed worker independently.
It rejects missing/duplicate fields, counter resets, domain changes,
historical safety failures and suppressed records, and requires the final
physical ACK sum (primary + cursor-only + overlay-only) to match successful
submissions for each worker. Output generations may advance, not regress.
Enable `OBLIVION_ONE_PERF_LOG=1` and filter to
`OBLIVION_ONE_PERF_LOG_EVENTS=native.scheduler` for the capture. Capture
through a settled sample for each worker; a partial capture or worker
removed before settlement cannot qualify. Do not concatenate unrelated
runs for comparisons. Do not run past the logger record limit: suppressed
records after the last logged line cannot be detected by this checker.
No PASS establishes physical latency or covers events after the final
recorded snapshot.

A missing counter, no traffic, unresolved ownership or a safety failure
must not pass qualification. Do not treat a successful unit-test run or this
log checker as evidence that Typhon outperforms KWin. The latter needs
comparable live measurements.

No live session switch, install or hardware qualification was performed in
this series. The installed KWin package was 6.8.4-1.1 at the time of review.

### P4.7–P4.13 layer-composition follow-up

Overlay intents are now selected and pinned before rendering, retained by
the render settlement context and the exact READY frame, and consumed only
after worker admission. The plan matches output, epoch, transaction, frame,
framebuffer, pool, render generation and live scene generation. No
per-plane DRM TEST_ONLY is issued by the reactor for promotion; the worker
tests the complete submitted configuration, including single attachments.
A bounded bipartite matching chooses a maximum number of compatible planes,
prefers presented placements where possible, and does not rely on zpos for
overlapping rectangles. Source and destination crop bounds, integer 1:1
sampling, and aligned rectangle disjointness are checked before admission.
Unselected and stale plans release speculative buffer pins automatically.
Single or multiple rejected attachments fall back to a complete composed
primary and explicit detaches; tearing is blocked while overlay retirement
is required.

This is a full-primary composition path: no promoted pixels are omitted
from GLES yet. Screencopy continues to use the complete composed image,
and independent retirement retains its exact equivalence requirement.
Content-changing overlay-only commits and generalized cross-transaction
reordering are still not enabled. A future split-primary path must carry
separate physical-scene and primary-content histories, reconstruct capture
from all visible layers, and rerender before any fallback that exposes a
previously excluded region. Hardware qualification remains outstanding.

### Split primary renderer and confirmed overlay property deltas

The renderer now distinguishes a complete primary from one with required
opaque overlay coverage. It computes an exact bounded complement and
scissors the GLES repair to it, retaining full logical damage. Incomplete
render targets carry repair debt independently of buffer age. The next
complete render of that target forces full repair, including after a
discarded split frame. A pixel-by-pixel offscreen GLES regression verifies
that excluded pixels are not written and that full reconstruction restores
the reference image.

The split coverage travels in the KMS payload contract. Every required
attachment must match the exact plane, framebuffer and geometry; optional
overlay cooldown and subset fallbacks cannot remove required attachments.
Cursor fusion is conservatively disabled for split primaries. Screencopy
does not blit an incomplete primary. The swapchain still refuses split
frames at production admission until the runtime can guarantee a full
repair/retry on stale plans or rejection. This is not yet content-changing
overlay-only presentation or general independent queue reordering.

On the normal full-primary path, the worker now retains exact confirmed
overlay assignments separately from in-flight assignments, and publishes
them only at matching pageflip ACK. Identical attachment writes can be
omitted from the real ioctl without removing the logical lease or changing
the TEST_ONLY request. Detaches are never elided. Rediscovery, output
lifetime or mode changes, and submission errors invalidate the applicable
proof. This uses the existing default-enabled KMS property-delta policy.

### P4.8–P4.11: runtime integration of required split-primary coverage

The fixed Vsync, non-speculative worker path can now import and pin every
required overlay before drawing a split primary. The path is enabled by default; use TYPHON_KMS_SPLIT_PRIMARY=0 to disable it. Existing promotion and property delta defaults are unchanged. Effects, animation, software cursor,
capture, direct equivalence and unbound/variable reservations are excluded.
A renderer-side blocker produces a complete primary rather than holes.
READY admission and worker transfer require the exact coverage and leases;
synchronous submission cannot consume a split primary. The reactor checks
the output epoch and binding target again before reserving the worker.
An incomplete worker-queued frame blocks speculative successor rendering
until kernel acceptance, so failure can restore its exact READY ownership.

TEST_ONLY rejection, real submission rejection, and validation-base
invalidation restore the physical frame/fence and ledger ownership, then
retire the incomplete READY frame and restore protocol obligations.
The slot is not reusable until its render fence completes. Exclusion is
inhibited for that output instance and the next render uses full composition.
A required plane is never silently detached from an incomplete primary.
Full-scene capture is rendered independently; staged GPU screencopy excludes
split rendering and cannot blit an incomplete primary.

The optimization is not hardware-qualified yet. Content-changing overlay-only
updates and arbitrary cross-transaction reordering still require physical
scene, feedback, and ownership proofs; equivalent-primary overlay retirement
remains the supported independent overlay commit. No physical performance
improvement is asserted by these software tests.

### P4.9/P4.12: content-only overlay delta and shared pre-admission ordering

The overlay-only transaction lane now carries retirement or replacement.
A refresh is restricted to a single active output, fixed Vsync, a complete
opaque surface at its unchanged full-surface placement, and an exact
presented primary-token lease. The frozen scene must differ only in the
new buffer and commit/content identities of the refreshed surfaces. A
strict consecutive scene generation and all normal scanout/format proofs
are required; effects, animations, capture, active timing obligations,
software cursor, partial surface coverage and existing primary work defer
to normal composition.

The independent job owns the exact attachments and a compositor frame
batch. TEST_ONLY validates the real plane-only request. Only a matching
pageflip advances the physical scene and settles the callbacks/damage and
presentation feedback. Rejection retains the previous scene/leases,
restores the frame batch, and requests full composition. The renderer
damage history is invalidated before admission, so any subsequent primary
composition can rebuild the stale pixels. A replacement lease never
inherits equivalence for visual-no-op retirement.

Content refresh is enabled by default; use TYPHON_KMS_OVERLAY_REFRESH=0 to disable it. Existing overlay promotion and
TYPHON_KMS_READY_REORDER defaults remain unchanged. Cursor and equivalent
overlay retirement now share the strict earlier-refresh/dispatch-window
predicate when preceding an unadmitted READY primary. Retirement additionally
requires a complete READY image and matching presentation state. The
physical queue remains bounded to a single successor: this is guarded
pre-admission reordering, not arbitrary permutation of multiple already
admitted transactions. Hardware qualification and comparative benchmarks
are still required.

### Default-enabled review

Split primary and content-only overlay refresh now default to enabled, with
explicit =0 escape hatches. A content-refresh rejection inhibits the fast
path for the current output instance, while retaining normal composition.
Split-primary repair propagates render-control invalidation failure rather
than silently proceeding with stale damage history. The refresh proof
rejects fresh damage on other surfaces and rechecks source/destination
bounds. Switching promotion off requests a full recomposition if the
displayed overlay no longer has equivalent pixels in the current primary.
Hardware qualification remains outstanding.

### Optional overlay TEST_ONLY transition cache

A bounded worker-local cache reuses the redundant overlay qualification only
for an exact previously tested primary framebuffer transition within the same
pool, output epoch, CRTC, fixed-clock generation, content type, cursor state
and confirmed overlay attachment set. Entries require a successful real
submission and the next lookup must prove its exact pageflip-confirmed
predecessor. No format-only equivalence is inferred. Required caller tests,
split primaries, independent overlay commits, cursor writes, detaches, VRR,
async presentation and predecessor-only validation bases remain uncached.
State changes, probes and failures break the chain; a cached attempt that
loses its confirmation or retries after EBUSY must execute TEST_ONLY again.
The real atomic ioctl remains authoritative. The cache retains at most eight
transitions inline and is enabled by default; set
TYPHON_KMS_OVERLAY_TEST_CACHE=0 to disable. Observe
worker_overlay_test_cache_hits in native performance telemetry (and
overlay_test_cache_hits in the control snapshot). Dynamic overlay buffers
do not share cache entries, and physical hit rate/latency gains require
measurement.

### Incremental split-primary repair (P1)

The logical pageflip journal now retains the actual scene transition even
for split frames. The renderer separately tracks per-framebuffer missing
pixels (bounded to eight targets). A required physical frame consults
buffer age and the journal even when logical damage is empty. The repair
is the normal age-based repair union the previous target's omitted regions,
minus the new opaque plane coverage. The exact complement is the fallback
if rectangle complexity exceeds the region budget. Empty physical repairs
still settle a rendered frame and its required plane owners. Failed draws
mark the target unknown; unknown age, history invalidation, and overflow
force conservative repair. A full-primary transition after holes or a late
effect/cursor blocker conservatively reconstructs the complete output.
The existing KMS required-overlay qualification is unchanged. Enabled
with the existing default-enabled split-primary path. Pixel tests cover
unchanged coverage, shifted coverage, invalid age, logical history and
complete reconstruction; GPU timing and hardware qualification remain
outstanding.

### P2: worker mutex hot-path reduction

Collection/freeze share a state acquisition; phase publication for
TEST_ONLY and the real ioctl occurs within the existing submit-gate
lifecycle check. This removes two separate state acquisitions per
normal submission, plus one per actual TEST_ONLY attempt. Test pause
hooks retain their observable pre-freeze boundary. Immutable overlay
conversion and bundle identity derivation run outside the state mutex;
ACK histogram/counter updates run after releasing the ownership lock.
Cursor independent admission uses one coherent state observation rather
than four sequential queries, preserving pending independent sidecar
promotion. Transport idle queries share a coherent snapshot. The
submit gate, real admission, ownership transitions and notification
protocol remain unchanged. Physical contention/jitter improvements
require measurement.

### P3: reuse overlay batch storage

Zero and single-plane updates are built without a batch allocation.
Multi-plane updates reuse an existing carrier when fusing disjoint
writes, preserving order and returning both owners on conflicts.
After confirmed completion, drained batch storage is returned to a
reactor-local pool (at most two vectors, at most sixteen entries per
cached vector). The pool never contains leases and adds no cross-thread
mutex or size increase to KmsCommitJob. Rejected/abandoned payloads
retain ordinary destruction semantics. Small inline retirement lists
avoid per-plane heap allocations while holding all retired leases until
the entire confirmed batch has been applied. Tests check actual storage
reuse, order and conflict rejection. The cache reduces batch allocations,
not necessarily all allocation activity in the overlay planner.

### P4: frozen DRM write translation

The worker prepares the immutable overlay write list once after freeze
and cooldown. TEST_ONLY, real submission, optional transition-cache
qualification and inflight ownership publication share this list.
Optional subset/detach fallbacks rebuild it before testing again.
Malformed translations fail closed; the real ioctl still owns its
request-local out-fence pointer and borrows the live input fence.
Confirmed overlay filtering borrows the original list unless a write
can actually be omitted. The DRM request builder resolves each batch
plane once and retains prevalidation of the complete plane set.
Confirmed content-type and VRR properties are validated without first
inserting and then deleting the writes. CTM remains live and is not
cached. Tests compare the new delta builder to the old build-and-remove
reference and verify prepared writes against ownership, including
rejection fallbacks. No physical latency measurement is claimed.

### P0–P4 review

The optional TEST_ONLY cache also binds its transition scope to the
managed CTM publication revision. A color publication in progress is
ineligible, a changed revision invalidates a cache hit at the final
confirmation check, and a transition is not recorded if color changed
during processing. The actual DRM commit remains authoritative; this
does not serialize color publication with the kernel ioctl. A failed
late TEST_ONLY (including a re-test after EBUSY) is now reported as
TestRejected rather than SubmitRejected or real-submit BusyExhausted.
Regression tests cover an actual cached transition, color invalidation,
re-warming, and a busy real submit followed by a failed re-test without
a second real ioctl. Required-test and property-delta-disabling tests
remain in place.
