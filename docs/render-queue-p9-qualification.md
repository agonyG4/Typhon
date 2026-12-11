# Render Queue P9 qualification

This document describes the Render Queue P0–P8 working-tree series, not the
older KMS worker P-numbered series. It distinguishes deterministic safety
regressions, CPU microbenchmarks, and physical qualification.

## Invariants and evidence

| Invariant | Regression / evidence |
| --- | --- |
| One admitted successor per worker | concurrent_reservation_saturation_keeps_one_physical_credit; multi_worker_admission_saturation_keeps_independent_credits |
| Exact output, CRTC, epoch, reservation and predecessor ownership | output_identity_tests; precedence_graph_rejects_orphan_pending_and_terminal_edges |
| No unbounded cursor-sidecar backlog; exact replaced owners returned | coalescing_burst_keeps_one_owner_and_returns_each_replaced_identity |
| READY bypass cannot consume protected physical refresh | logical_offer_must_preserve_every_protected_service_window; protected cursor planner regression |
| Fence errors do not authorize speculative work | failed_fence_readiness_does_not_release_optional_hold_early |
| Pressure caps only optional credit, preserves existing READY ownership | timing_pressure_requires_sustained_evidence_and_recovers_with_hysteresis; reactive_double_credit_drop_keeps_authorized_ready_primary_valid |
| Late motion is exact-owner qualified, revocable and reversible | interrupted_observation_and_revoked_exact_sample_cannot_allow_preview; authoritative_motion_reaches_worker_submission_and_exact_ack |
| Completion events retain FIFO, notification and ownership | reusable_result_batch_preserves_notification_and_capacity; result_batch_error_preserves_unvisited_resource_owners_and_fifo |
| Warm overlay fusion avoids allocator calls | warmed_overlay_fusion_and_retirement_do_not_allocate; overlay_fusion_microbenchmark_against_previous_strategy |

Run in the existing target directory (do not create parallel build trees):

    cargo test --offline -j 1 --lib --bin oblivion-one -- native::kms:: native::kms_worker_dispatch_timing native::scheduler native_output::kms_worker:: native_output::runtime:: native_output::presentation::pipeline native_output::tests::triple_buffering_model native_output::scanout::output_swapchain native_output::scanout::render_worker --test-threads=2
    cargo test --offline -j 1 --test frame_timing_allocations
    cargo test --offline -j 1 --bin oblivion-one -- overlay_fusion_microbenchmark_against_previous_strategy --nocapture

For the last command use the fully qualified test name
`native_output::kms_worker::payload::overlay_update_tests::overlay_fusion_microbenchmark_against_previous_strategy`
with --exact (or omit --exact for the short filter).

The benchmark prepares identical left/right batches (2 + 6 detach leaves,
capacities 4 and 8) outside the measured region, warms both strategies,
alternates the order in seven trials of 512 fusions each, and validates
the final plane order outside measurement. It counts allocation/reallocation
calls on the benchmark thread. Timing is the median of trial averages,
not per-frame p50 or a GPU latency percentile. No timing threshold is
asserted: debug builds and host load affect timings.

The saturation test covers four independent workers, each with four
contenders in 128 synchronized rounds. Exactly one reservation may win
per worker per round, and releasing the winner restores admission.

## P9.5 — Architectural comparison (local KWin source)

Reference: KWin revision a950b9b717, local checkout Bench/Material/kwin.
Sources: src/backends/drm/drm_commit_thread.cpp (optimizeCommits),
src/core/renderloop.cpp (fixed-refresh scheduling), and
src/backends/drm/drm_output.cpp (max pending frame count).

| Dimension | Typhon | KWin at reference revision |
| --- | --- | --- |
| Queue | Single successor, separate physical in-flight ownership, bounded sidecar | General commit collection, merges ready front and same-plane commits |
| Reordering | Qualified pre-admission READY bypass, protected fixed target, exact owner; no generic reorder after kernel accepts a commit | Reorders ready disjoint commits; tests each resulting intermediate state |
| Dependencies | Explicit resource/output/base/physical-claim evidence plus TEST_ONLY where required | Modified-plane intersection plus driver tests |
| Fixed refresh | O1 demand, KMS congestion gate, separate dispatch classes and bounded recovery | Render journal + safety margin, immediate triple-buffer entry and 10-frame hysteresis |
| VRR | Conditional overlap and exact reservation; distinct fixed/variable paths | Effective pending frame count of one under VRR or tearing |
| Late motion | Qualified authoritative position latch, exact rollback; combined conventional primary only | Commit readiness/merging; this source inspection does not establish equivalent input latching |
| Memory | Preallocated result batches; warmed overlay fusion allocation test | Copies/merges commit objects and defers destruction to main thread |

KWin's general reordering is broader. Typhon's bounded admission and explicit
proofs provide a different tradeoff, not measured superiority. The microbenchmark
compares two Typhon fusion strategies; it does not execute KWin or a DRM ioctl.

## P9.6 — Live qualification protocol

Use comparable installed builds and record build IDs/commits (including dirty
state), kernel, GPU driver, output mode, VRR/tearing policy, power state,
workload and instrumentation. Capture individual continuous logs with
OBLIVION_ONE_PERF_LOG=1 and OBLIVION_ONE_PERF_LOG_EVENTS=native.scheduler.
Stay below the per-process record cap, record until every worker is settled,
and run bin/qualify-kms-worker on each capture. Do not infer unlogged
events from the final sample. All observed instances must qualify independently.

Use identical scene and input sequences at idle, cursor-only, animated desktop,
fullscreen composed, fullscreen direct scanout, GPU/CPU saturation and
recovery. Repeat at least five trials per configuration in alternating or
randomized order; separate cold and warmed intervals. Report CPU time,
frame delivery, deadline misses, queue occupancy, KMS service p50/p95/p99,
EBUSY, and timeout/recovery counts. A physical latency comparison also needs
external cursor-to-photon or equivalent synchronized presentation measurement.
KWin's telemetry is not necessarily semantically equivalent to Typhon's;
use common measured endpoints rather than equating differently defined counters.

No live compositor replacement, modeset, hardware measurement or KWin
performance trial is performed by these regression tests. Results for
the working tree are not proof that HEAD alone builds while other series
remain uncommitted.
