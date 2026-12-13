# Live cursor policy programs (v1)

The cursor combined late-latch service margin is now a replaceable, stateless
policy module. This is not native library replacement or compositor hot restart.
After one deployment of a compositor supporting this endpoint, recompiling a
policy expression and replacing it needs no session restart.

    astreactl presentation cursor-program get
    astreactl presentation cursor-program load "budget us:200 add"
    astreactl presentation cursor-program load "slack half budget max"
    astreactl presentation cursor-program reset

The endpoint accepts version 1 and source; the reactor validates and compiles
it into at most eight bytecode instructions packed into one atomic u64.
Malformed requests preserve the last valid program. Reset selects the built-in
budget. Get reports the canonical expression or null for built-in mode.
Programs are session-local and do not persist across restart.

Postfix operands: budget (native residual budget in ns), slack (remaining
qualified deadline in ns), us:N (0 to 12700, multiples of 100).
Operators: add, sub (saturating), min, max, half. Final stack depth must be one.
There are no loops, pointers, callbacks, allocations or native code execution.
The result is clamped to at least the native budget; programs can veto optional
work by demanding more margin but cannot relax ownership or physical timing.
The worker samples the program once and reuses its computed budget at the
final gate. Atomic publication never changes an in-flight transaction.
Built-in mode performs an atomic load and no additional clock sample.

Scope: combined hardware-cursor late latch only. Existing cursor authority,
deferred independent motion, DRM/KMS ownership, primary deadline, and fallback
remain in the host. The module does not enable experimental flags. Additional
scheduler/render-graph hooks require their own contracts and qualification.

For A/B, hold flags and workload fixed, load a program, verify get, allow
in-flight work to settle, capture the trace, reset and repeat in alternating
order. Do not infer improvement from the isolated VM benchmark.

## Shared module registry (P2–P5)

The same bounded runtime now exposes four independent modules. The legacy
cursor-program commands remain aliases for the cursor module.

    astreactl presentation module get cursor
    astreactl presentation module load scheduler "budget us:200 add"
    astreactl presentation module load pacing "budget us:300 add"
    astreactl presentation module load graph "max-rects=4"
    astreactl presentation module rollback pacing
    astreactl presentation module reset graph

- cursor: optional combined KMS latch residual budget; never below native.
- scheduler: render-latch margin, also used by client-led resize lead timing.
  Additional margin limited to min(refresh interval, 2 ms).
- pacing: recent render risk floor for fresh fixed reactive composition only;
  same cap. No mutation of an already-issued physical claim.
- graph: veto incremental graph compilation on cache miss, using `full`
  or `max-rects=N` (0–4096). Exact memo hits retain normal semantics;
  disabled native incremental policy is never overridden.

For scheduler, slack is refresh minus the native margin. For pacing, slack
is time remaining until the candidate's KMS completion deadline. For cursor,
slack is remaining qualified combined-latch time.

Management returns module name, API version, monotonic generation, canonical
source and rollback availability. Mutations optionally take the expected
generation as the last CLI argument; stale operations fail before publication.
One previous program is retained per module, allowing rollback (and redo via
another rollback). No-op mutations do not advance generation. Changes are
independent per module, not a multi-module transaction. Only management
takes a mutex; frame and worker reads use a single atomic word. Built-in
mode restores native policy and is default after restart.

## P6: qualification

Run with a controlled workload already active on a freshly deployed build:

    tools/perf/qualify-hot-policy.py cursor "budget us:200 add" \
      --output /tmp/typhon-hot-cursor-001 --workload "fixed 165 Hz vkmark" \
      --refresh-hz 165 --motion

The runner alternates AB/BA pairs, uses generation-checked mutations, verifies
readback and unchanged other modules/settings/output snapshot, stores raw
traces and performance snapshots, and restores the original program on
ordinary completion or failure. Restoration intentionally refuses to
overwrite a concurrent writer. It cannot guarantee restoration on SIGKILL,
compositor exit or an ambiguous transport failure; inspect the live module
in that case. A trace with no frames or retention loss is not qualified.
Cursor gaps use the same timestamp-based continuity checks as the cadence
analyzer. Input injection is optional, relative only, never clicks. The
operator must keep the external workload and physical presentation mode
stable. The runner does not measure optical latency or prove GPU saturation.

Unit and integration tests validate code paths, policy safety, concurrency
and rollback. Actual KMS/VRR/direct scanout A/B requires installation and one
session restart on a build exposing the new endpoint. No new policy is
automatically enabled, and arbitrary native code or complete renderer/
compositor replacement is not supported by this interface.

The standalone public-hook microbenchmark can be reproduced without rebuilding
the compositor:

    rustc --edition=2024 -O -Awarnings tools/perf/benchmark-hot-policy.rs -o /tmp/typhon-hot-policy-bench
    /tmp/typhon-hot-policy-bench

It uses five repeats of five million evaluations per configuration and reports
median and range; it excludes KMS, clocks and rendering costs.
