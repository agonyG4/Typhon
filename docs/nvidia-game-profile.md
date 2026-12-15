# NVIDIA fullscreen investigation, 2026-12-15

## Scope and reproduction

RTX 3060 Ti 8 GiB, 620.85.02, DP-1 at 1920×1080, 164.999 Hz,
10-bit, Sober fullscreen. Live desktop with other GPU clients. The installed
oblivion-one had ELF build ID 631235e1f62309696759ed4f897377c1c905875a.
It predates the dmem change in the reviewed main checkout (50c40763 with
local edits). Reproduce on the exact candidate before attributing behavior
to current source. No settings or session changes were made.

Sample astreactl --json performance, doctor and activewindow every three
seconds. Difference resourceEfficiency, repaint, kms and direct_scanout.state
counters between successive samples. Use process utime + stime divided by
CLK_TCK and read Pss from smaps_rollup. Keep only intervals with fullscreen
Sober at both ends, direct active, zero entry/exit deltas and no repaints.
Queries are sequential and add some control traffic. These are observations
of variable gameplay, not a benchmark of game FPS or input latency.

| Interval | CPU seconds | Direct presents | Native cycles | Presentation plans | TEST_ONLY | Dispatch misses |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | .53 | 352 | 2647 | 2641 | 101 | 24 |
| 2 | .47 | 339 | 2265 | 2245 | 11 | 15 |
| 4 | .37 | 189 | 2153 | 2142 | 56 | 6 |
| 5 | .30 | 132 | 1612 | 1603 | 32 | 11 |
| 6 | .44 | 297 | 2547 | 2544 | 25 | 12 |
| 7 | .50 | 332 | 2847 | 2839 | 121 | 20 |
| 8 | .43 | 319 | 2149 | 2129 | 1 | 14 |
| 9 | .42 | 299 | 2186 | 2169 | 31 | 19 |
| 10 | .38 | 264 | 2336 | 2309 | 7 | 15 |
| Total | 3.84 | 2523 | 20742 | 20621 | 385 | 136 |

Interval 3 had one exit, one entry and 47 full repaints. Cumulative
allocation blockers cannot explain that transition without a time-aligned
event. Dispatch misses count scheduling outcomes, not dropped game frames.

Concurrent perf record on the compositor PID, cycles:u at 699 Hz for
30 seconds, included interval 3. About 3k samples, zero reported lost.
Flat user-space self shares included malloc 2.38%, render_present_and_update_metrics
2.12%, committed_xdg_surface_tree_bounds 2.05%, direct_scanout_scene_analysis_impl
1.77%, build_output_pipeline_snapshot_with_presented 1.71%, committed_background_effect
0.90% and resolved_effect_scene 0.76%. A separate 16-second sample also
showed geometry (1.75%) and effect resolution (1.38%). DWARF call stacks
were unavailable under session permissions. No attribution of allocator
samples to specific callers or measurement of kernel/driver time is implied.

## First experiments

1. **Read the committed blur region once.** In src/compositor/effects.rs
   (resolved_effect_scene) the client request check locks and clones the
   region via src/compositor/state_data.rs. For surfaces reaching
   blur_assignment_for_surface in src/compositor/blur_assignment.rs, the
   same operation happens twice more. Pass a single snapshot by reference
   through the checks. Direct scanout resolves effects before culling them
   in src/compositor/state/direct_scanout.rs. Test empty and complex client
   regions, shell layers, overlapping windows and actual fullscreen exit.
2. **Avoid building a global child map for a leaf.** In
   src/compositor/state/xdg_geometry.rs implicit geometry calls
   committed_xdg_surface_tree_bounds, scanning all role lifecycles and
   allocating traversal state even for a single surface. First compare a
   no-child check with the existing traversal for 1, 10 and 100 roots.
   Preserve minimized fallback, synchronized publication, negative child
   offsets and checked arithmetic. Measure allocations and CPU per query.
3. **Classify planning before skipping it.** About 8.17 plans per direct
   presentation. In src/native_output/runtime/cycle.rs the counter precedes
   render_present_and_update_metrics and includes decisions to wait. The
   settled_primary_sync_only shortcut requires confirmed VRR and a variable
   reservation. Count admission reasons, pending ownership, actual decisions
   and elapsed time per reason on fixed refresh. Only consider coalescing
   equivalent waits with no new work. Preserve fence, callback, pageflip,
   cursor and deadline handling. Flush counts alone cannot establish waste.
4. **Separate KMS bypasses from key misses.** In
   src/native_output/scanout/atomic_egl_gbm/direct.rs the miss counter also
   includes ineligible lookups due to overlays, retirement or sync state.
   Cursor coordinates are part of the exact key in direct_validation.rs.
   Intervals 7 and 8 had 658 and 1 pointer samples respectively, but
   interval 10 had 537 with only 7 tests. Measure miss reasons and ioctl
   duration with fixed and moving cursor before changing cache policy.
   Keep exact atomic validation and synchronization requirements.

## Memory and display

PSS ranged from 161133 to 161141 KiB over the ten interval endpoints.
This short sample cannot assess long-term leaks. Separate nvidia-smi
snapshots attributed 101 and 26 MiB to the process. Estimated effect scratch
and checkpoint bytes went from 46725312 and 17264640 to zero, leaving
24883200 estimated scanout bytes. These categories cannot be added to
physical VRAM usage. Test repeated fullscreen transitions and recovery
latency under memory pressure before reducing retention.

The live doctor reported degraded foreground protection and missing dmem.low.
The user service exposed dmem in cgroup.controllers but omitted it from
cgroup.subtree_control. Verify 50c40763 on a fresh session, checking the
protected foreground scope and restoration on focus change and shutdown.
DRM reported vrr_capable=0 for every connector despite the EDID range.
Use fixed refresh for baseline comparisons and recheck the monitor's
Adaptive-Sync setting and driver capability before testing VRR.

Compare one change at a time in repeated A/B/A runs with the same scene,
input, refresh, background load and binary configuration. Record CPU per
direct presentation, dispatch outcomes, direct exits, client frame times
(p50/p95/p99), PSS and GPU usage. Repeat on a composed scene and an
XWayland game before generalizing. No performance gain has been measured.

## Follow-up implementation and measurements

The candidate reuses the committed background region and root across each
blur assignment. The XDG leaf path checks live roles before allocating
traversal data. It still scans role entries, and non-leaf queries can make
an extra pass before the original traversal. Profile nested and mixed
trees separately before extending this optimization.

The prepare stage now samples only readiness needed for acquire, explicit
sync and capture. At presentation, redraw, frame completion or newly
created visual work already requires admission and excludes a sync-only
wait. Those cases skip rebuilding the readiness snapshot. All other cases
still sample late state. This preserves the number of presentation decisions
by design. It does not relax the VRR-only wait shortcut.

Six runs per version, interleaved ABBABAABABBA on CPU 4, with 100,000
iterations per case. A used the original functions with the equivalent
benchmark harness, B used the candidate. Cargo test profile, unoptimized,
under concurrent desktop and compilation load. Median elapsed milliseconds:

| Operation | A | B |
| --- | ---: | ---: |
| Blur assignment, empty client region | 143.55 | 105.49 |
| Blur assignment, one client rectangle | 191.06 | 146.32 |
| Implicit leaf, 1 role entry | 125.16 | 22.17 |
| Implicit leaf, 10 role entries | 157.01 | 57.97 |
| Implicit leaf, 100 role entries | 432.59 | 427.02 |

The 100-entry difference is within run variation. The blur fixture measures
assignment with a synthetic surface, excluding scanout, rendering and GPU
work. To repeat the candidate on this machine, use the Aether target and
temporary output directories and run:

```sh
export CARGO_TARGET_DIR=/mnt/Aether/Desktop/GitHub/Typhon-target
export TMPDIR="$CARGO_TARGET_DIR/tmp"
realpath "$CARGO_TARGET_DIR"
cargo test --locked --lib profile_fullscreen_ -- --ignored --nocapture --test-threads=1
```

An isolated rustc -O comparison of the original and candidate lookup
methods using the same key definitions and eight cursor positions measured
21.71 vs 21.59 ns for newest hits, 79.07 vs 73.50 ns for misses and
99.27 vs 92.35 ns for rotating hits (six samples of 400,000 queries per
version). The candidate excludes the already tested newest entry from the
reverse search. There was no change to key equality, admission or eviction.
These timings exclude KMS ioctls. No end-to-end speedup is established.

### Native qualification

Use a session running the candidate before collecting comparison data.
In astreactl --json doctor, the direct_scanout.state detail keeps the
legacy validation_cache_misses aggregate. Its components are
validation_key_misses, validation_overlay_bypasses and
validation_in_fence_bypasses. Overlay assignment or retirement takes
precedence if an input fence is also present. Difference test_only_total_ns
and test_only_attempts across the same interval for mean test time when
the attempt delta is positive. test_only_max_ns is a cumulative maximum.

For a separate diagnostic run set OBLIVION_ONE_PERF_LOG=1 and
OBLIVION_ONE_PERF_LOG_EVENTS=native.presentation_plan before starting the
compositor. The event reports wake_mask, explicit_demand, cycle rendered
and submitted flags and elapsed_ns for the existing egl_draw timing scope.
It covers the main head planning branch, including work that ends in a
wait. Keep logging off for frame pacing comparisons.

On the installed session the DP link reported Good and the display EDID
advertised 48–165 Hz, but all DRM vrr_capable properties were zero. No
override was applied. Verify the candidate's foreground dmem diagnostics
on the native session before attributing any change to memory protection.

### Targeted checks

The executable selection passed 399 tests. The library selection passed
221 tests in series, with the two manual benchmarks run separately.
A parallel run timed out at a test server command barrier. That case passed
alone and during the serial rerun. Two other blur coverage failures reproduced
on the baseline. The fixtures now isolate compositor corner masks from client
coverage and track the synchronized child effect by identity. Clippy completed
for the library and executable with warnings outside the edited lines.
The candidate has not been used to drive a live display.

### Wake sources on the installed build

A second sample on the same installed build used twelve consecutive
three-second deltas in Sober. Eleven stable direct intervals yielded 2,262
presentations, 25,007 native cycles, 23,551 presentation plans, 736
TEST_ONLY attempts and 97 dispatch misses. The remaining interval had one
exit, one entry and 21 full repaints. These are independent workload samples,
not before/after measurements.

Input was flagged in 10,141 cycles, Wayland client readiness in 7,630 and
explicit acquire in 2,576. Flags can overlap. With 1,456 skips, at least
8,685 input cycles also reached planning (assuming one run or skip per
cycle, as observed in the aggregate). In one interval with 153 presentations,
1,280 input wakes and 11 skips, at least 1,269 input cycles reached planning.
Even removing every input-associated plan would leave at least 13,410
plans, so input alone cannot explain the ratio.

The initial work class drives primarySceneAttempts and idleWakeReasonCycles.
Neither measures final rendered frames. Input alone is not a presentation
predicate in work_domains.rs. Check the late admission state in cycle.rs
for unacknowledged scene generations, callbacks, deadlines, cursor demand
and explicit redraws. The direct queue success path in presentation_worker.rs
already acknowledges the submitted generation. Never clear newer scene debt
simply because the previous transaction is pending. Compare matched stationary
and moving input on the candidate, separating wake masks and explicit demand
using native.presentation_plan before attempting further suppression.
