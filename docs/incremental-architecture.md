# Incremental architecture — Phase C (2026-12-01)

Incremental extensions, not a rewrite of the compositor. The existing
surface quad cache, shared visual topology memo and Arc NativeSceneSnapshot
already provide substantial infrastructure.

C1: exact bitwise vector refresh for checkpoint geometry; retain existing
allocation and skip unchanged writes, update identities every frame. Skip
identical commands at causal baseline promotion; changed commands still
copy independent evidence. No shared mutable causal state.

C2: build the scene cache key once and use it for comparison and publish
on rebuild. Preserve previous comparison semantics ignoring only content
generation for geometry (presented key still includes content generation).
Decoration signature streams snapshots without an intermediate vector.
This is an extension of the existing persistent command graph, not a
new fully incremental canonical scene graph.

C3: canonical presented surface evidence uses Arc<Vec<_>>. No retained
buffers, fds, fences or live surfaces. Clones share immutable evidence
through native frame history; existing Arc NativeSceneSnapshot unchanged.
The full resolved surface transport remains owned and is not deduplicated
across frames.

C4: one bounded exact coverage memo per reactor thread, decision path
only, <=32 surfaces, <=16 popups and decorations. Key covers output extent,
ordered surface IDs and topology, exact targets, application/layer
classification, proven opacity, backend/source/format/modifier, popup
membership and ordered decoration root/bounds/primitive presence. Full
diagnostics bypass memo and remain reference for differential tests.
No cached DMA-BUF handle, physical candidate, pending work, effect
eligibility, cursor, output epoch, leases or KMS proofs. All actual
eligibility checks still run. Larger scenes use the original path.
Measure whether this is worthwhile; key construction and result cloning
also have costs.

C5: static review and Aether compilation/regressions, no mixed release
or hardware A/B until parked DRM and independent wallpaper work are
separated.


## Final static review

Initial cargo checks passed. C4 still constructs exact structural keys
after decorations and clones coverage results. Net benefit is not yet
established; keep opt-in with TYPHON_DIRECT_COVERAGE_CACHE=1, default
off. Lazy boxed memo avoids reserving inline key storage while disabled,
reuses the box on replacement and retains no buffer leases. Differential
tests explicitly exercise the enabled path and verify actual hits,
coverage, blockers, candidate/probe and feedback results. Uncached full
diagnostic analysis is the reference. No relaxed KMS or source checks.

C1 skips whole-command equality when content identity differs, avoiding
two geometry comparisons on that path; tests cover independent evidence
and grow/shrink. C2's legacy test predicate now verifies equivalence
against the new precomputed-key predicate. C3 remains copy-on-write
Arc ownership of buffer-free evidence. No live benchmark, release,
commit or changes to parked DRM work. Further performance qualification
must include cache-off/on cases; no claims of measured savings.

## Live qualification after user restart (2026-12-01)

User-built mixed release df2453b7ba50ce88aa85c8291ac0e5936c08197b724fcd97cd6375556a096832, PID 559910; coverage cache default off. Review cargo check passed; 109 library test invocations passed (65 direct scanout, 13 presented frame, 31 window exit). Binary test compilation logs ended without results at restart; not counted as passed. Three vkcube Wayland 600-frame runs at 800x600: median 149.413 FPS, 14.443% one core, 413.378 us CPU render, 5959 cycles. Previous historical mixed release 132.117 FPS, 13.873% one core, 385.707 us median render. All runs exited zero; zero rejected KMS jobs, 7 render readiness misses total, 9 full and 1929 partial repaints. No isolated causal attribution; workload/background and concurrent source changes differ. Raw logs and snapshots: Aether Typhon-target/incremental-live-vkcube-*. No commit, no release built by this review. GPU-specific controlled comparison remains pending.
