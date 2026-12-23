# Presentation hot-path overhead (2026-12-01)

Initial live profile: 350 userspace CPU samples; pipeline snapshot builder
2% and WorkerTimingMetrics::snapshot 1.14% self time (small sample).
The latter was directly attributable to dispatch_budget_ns building
ten aggregate timing summaries when it only needed a service budget.
Read just the requested class atomic, retaining the cursor generation
gate and existing dispatch guard. Full control/diagnostic snapshots
remain unchanged. This does not change timing estimates.

Capture each physical queued/pending identity once per role validation.
For swapchain ownership diagnostics use a fixed three-entry owner table
indexed by the bounded OutputSlotId instead of repeatedly comparing
previous roles, including suspended roles. Preserve traversal order,
membership checks, original first/second owner diagnostics and all later
reservation/frontier checks.

A cross-cycle whole-pipeline cache is not introduced yet: ownership
changes span ledger, swapchain, arbiter, direct leases, output epoch and
admission policy. A scene generation alone is insufficient. Need a
complete mutation-epoch audit or equally authoritative exact key before
memoizing validations. No scheduler correctness traded for CPU savings.


## Exact structural proof reuse

Memoize only successful ordinary-path swapchain invariant validation.
Match exact slot set/current/rendering ownership, pool generation,
rendering reservation, pending/queued/ready slot/generation/reservation
and timing domain, plus the last presented refresh claim. No mutation
counter or hash. Recovery and quarantine bypass and clear the proof.
An error clears the proof; error attribution stays with the original
validator. Ledger and arbiter validation, direct ownership and
admission policy are still checked on every pipeline construction.
Measure net benefit before expanding the cache.


## Per-frame allocation reductions

Prior budget/pipeline/swapchain suites 70/70; exact structural proof
swapchain 48/48, pipeline 22/22 and cargo check passed.
Resource sync coverage only needs journal continuity, not the union of
damage rectangles. Share the exact O(1) history predicate with
damage_since, preserving the existing unknown-size fallback. Inline
sort/dedup surface IDs up to 16, spilling for larger scenes. Capture
damage sample dedup with inline IDs then hash fallback; preserve exact
cursor priority even when journal lookup fails. Remove intermediate
surface-ID vectors (including one needless clone) in atomic and
compatibility presentation, passing iterators instead. No borrowed
scene data crosses the render worker boundary, no change to resource
sync state order or actual damage accumulation.


## Wayland write-side coalescing

The native input epoch already batches most input protocol requests.
Route idle-resume and resize wire flushes through the same existing
boundary; preserve raw immediate flushes outside the epoch and the
original activation synchronization behavior. Centralize all explicit
server display flush calls in a counted helper, without changing
presentation, release, configure, dispatch or pacing boundaries.
A physical mode update applies size and refresh in the original order
and flushes once, instead of separately. No cross-cycle buffering.
Counters distinguish actual explicit backend flush attempts from
coalesced input requests; neither measures individual socket writes.
The frame allocation check and eight focused tests passed; two of the
20 frame_scene tests failed identically on the November 27 pre-change
binary (missing canonical keys 601 and 611, occlusion fallback). Do
not change visual correctness tests to conceal this preexisting issue.


## Phase A static review

The swapchain proof key covers all inputs of normal-path invariant
validation, with exact equality including full reservations, and never
authorizes a ledger or KMS transaction. All recovery/suspended paths
bypass it. Net benefit remains a profiling question: retain only if
measurably useful. Cursor budget uses the original snapshot's advisory
atomic read order, not a new cross-thread consistency guarantee.
The existing input batch had error exits (including fallible timing
reads) that could leave the write boundary active. Scope ordinary
runtime completion/error exits through with_native_input_batch; flush
pending messages and clear the batch before returning the original
error. No read-side dispatch inside the batch. Keep activation-sync
semantics and immediate release/presentation boundaries unchanged.
Resource sync only inspects size availability on missing history,
preserving the legacy unknown-surface fallback. Add explicit old/new
JSON counter assertions and input error regression. No release or
benchmark during static review.


## Sync-only wakes on fixed refresh (2026-12-23)

A frame costs about five presentation plans, because the pageflip, the
render worker, the KMS worker ack and the render fence each wake the
reactor and plan. The fast path that skips the plan on an isolated ack or
fence wake only covered confirmed VRR; it now also covers a fixed-refresh
primary the kernel already holds.

Fixed refresh has one more condition: some earlier plan must have run with
the same target as predecessor. That plan records the overlap evidence
behind the triple-buffering credit, which is taken once per target, so
later plans for that target add nothing. Any queued visual work, armed
target, cursor work, client-led resize, direct-scanout recovery or
non-Vsync confirmed mode still plans.

Two readings show the effect in `resourceEfficiency` and `timingScopes`:
`presentationSyncFastPaths` counts the plans skipped this way, and
`presentation_plan_idle` times the plans that changed no target and moved
no frame. The CPU gain is not measured yet; it needs a live session.
