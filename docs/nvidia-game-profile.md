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
