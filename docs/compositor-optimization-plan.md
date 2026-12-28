# Compositor optimization plan

> Dated study, plan or qualification record. Results refer to the stated checkout and test conditions, not a current default or release guarantee. For current contracts see [documentation index](README.md).

Plan for adopting optimizations from KWin, wlroots/sway, Mutter, Hyprland,
niri and gamescope, plus ideas specific to Typhon. Written 2026-11-24 after
the paired Vesktop runs. It extends [kwin-adoption-audit.md](kwin-adoption-audit.md)
(features and protocols) with a performance-only view, ordered by measured gap.

## What the measurements say

Paired run on the same boot, same Vesktop conversation, both compositors
native Wayland ([vesktop-performance-handoff.md](vesktop-performance-handoff.md)):

| Metric (p50) | Typhon | KWin 6.8.3 |
|---|---:|---:|
| Scroll frame interval | 18.18 ms | 18.18 ms |
| Gesture → presentation | 42.5 ms | 48.5 ms |
| Client submit → presentation | 11.5 ms | 16.6 ms |
| Compositor CPU during scroll | ~11 % | 5.4 % |

CPU bench on KWin, same boot, with the Claude app open (`kwin-base-*`):
idle 6.5 %, one vkcube window 10.8 % (main thread + `DP-1` commit thread).

Conclusions:

- **Latency is already ahead of KWin.** Scheduling items from the KWin audit
  (item 3, GPU-idle wake budget; item 4, asymmetric commit margin) target
  deadline misses under a late render start. Typhon starts rendering
  immediately (`start=immediate`, chosen after the late-latch A/B), so those
  items have little left to win. They stay parked.
- **CPU is the measured gap: about 2× KWin** under the same client load. The
  earlier Hyprland head-to-head showed 3-5× before the FxHash, decoration memo,
  SHM and graph memo work (`cpu-vs-hyprland` notes). The remaining cost was
  architectural: per-frame scene rebuilds, several native cycles per
  presented frame, and GL pass count.

So the order is: measure where the CPU goes per scene, then cut per-frame
work, then the throughput items.

## Results so far (2026-11-25)

Benches pin vkcube at 710,290 (`astreactl window move`, `fc389441`):
before that, cascade placement put it under a different blur each session
and the render thread varied by 50% between runs. A window layout change
between restarts still moves the numbers, so a change that can be toggled
at runtime is compared in one session (`astreactl effects retained on|off`).

| Change | Commit | Measured |
|---|---|---|
| Per-root transaction cap 8 → 64 (NVIDIA WSI sends two FIFO commits per frame; vkcube was disconnected) | `92cf7963` | vkcube runs at 165 Hz |
| FxHash for compositor state maps | `37cf4631` | cube main 9.9 → 9.4 % (with the next two) |
| Animation check returns at once without tracks | `27419db9` | |
| Coverage fast-reject, application surfaces only | `3c12bef2`, `2ec039f2` | analysis gone from the profile (was 3.2 % of main), cube main −0.3 pt |
| Perf-log switch read once, skipped frame-skip fields | `8215b2aa` | small |
| Shared-backdrop consumers keep retained outputs | `5b499541` | cube over a blurred kitty: render 5.7-6.0 → 4.6-4.8 % |

Reference with the cube pinned, same boot: main 8.4-8.5 %, render 4.6-4.8 %,
KMS 2.0 %.

Findings that changed the plan:

- **1.1 cycles.** ~8.8 reactor cycles per presented frame (vkcube), a third
  with no output work. They are the frame's own stage handoffs (render
  done, fence, KMS commit, continuation, ~127/s each), and the main-thread
  cost follows frames, not cycles. Scene resolve runs once per frame with
  none dropped (`455e2d13` counters). Low value; parked.
- **1.2 incremental scene.** Over 1 960 samples the scene build is 7.5 % of
  the main thread (≤0.7 pt CPU at 165 fps) in a 730-line function.
  Deprioritized. The main-thread profile is flat: Wayland dispatch 11 %,
  pageflip settle 7 %, commit transactions 7 %, allocation and copies most of
  the rest. Kernel time is 1.4 pt (`/proc` utime/stime).
- **1.4 GL.** About 65 % of the render thread is NVIDIA driver time. GL
  calls per frame (`TYPHON_GL_CALL_COUNT`): cube 9.9 FBO binds, 22.7 draws,
  3.3 program switches; Vesktop scroll 14.3 FBO binds. Blur reruns during
  scroll are now rare (shell blurs recapture in 7-13 % of frames, the shared
  consumer hits every frame). Remaining GL-call cost is about 1-1.5 pt at
  165 fps.

Tooling added: frame-pointer build for callchains (the wrapper prefers it),
`perf_live_snapshot.py` to read a perf.data still being written, relative
percentages per pid in the report.

## Phase 0: measurement harness (done)

`tools/perf/` makes CPU profiling reproducible on the live session without
ptrace or a frame-pointer build:

| Script | Role |
|---|---|
| `typhon-perf-wrap.sh` | Launcher binary override. Runs the compositor under `perf record` with sampling **off** until enabled (`-D -1`, control FIFO). DWARF call graphs from the release profile; `--user-callchains` is required under `perf_event_paranoid=2`; `CLOCK_MONOTONIC` timestamps |
| `typhon-perf-scene.sh` | Enables sampling for one labelled window, samples per-thread CPU from `/proc`, logs scene boundaries to `scenes.tsv` |
| `typhon-perf-bench.sh` | Fixed scene list: idle, vkcube, Vesktop scroll (when a CDP Vesktop is up). Runs unchanged on KWin, where it only measures thread CPU |
| `typhon-perf-report.sh` | Per-scene thread split, top self symbols, inclusive Typhon symbols |
| `thread_cpu.py` | Per-thread CPU and CPU frequency of any PIDs |

Start Typhon with it:

```bash
OBLIVION_ONE_BINARY=/home/agony/GitHub/Typhon/tools/perf/typhon-perf-wrap.sh \
    bin/start-oblivion-one-tty
tools/perf/typhon-perf-bench.sh typhon-base
tools/perf/typhon-perf-report.sh /mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics/perf/session-*.perf.data typhon-base-cube
```

Gate for every later item: same boot, same desktop, KWin and Typhon thread CPU
per scene, plus the Typhon perf split before and after.

## Phase 1: per-frame CPU (highest value)

Each item names the reference design and the Typhon code it touches. Do them
in the order the Phase 0 profile ranks them.

### 1.1 One planning pass per presented frame

- **Reference.** KWin `RenderLoop` (one timer per output, `scheduleRepaint`
  coalesces every request into the next vblank; `src/core/renderloop.cpp`).
  wlroots: one `frame` event per output per vblank, with every damage source
  only setting `needs_frame`.
- **Typhon.** The November profile counted about 7 native cycles per
  presented frame, each running full presentation planning
  (`src/native_output/runtime/cycle*.rs`, `planner.rs`, `presentation_cycle.rs`).
- **Change.** Count cycles per presented frame by wake reason first (input,
  commit, callback, KMS event, timer). Then make non-visual wakes skip
  planning when the frame target is unchanged: a dirty flag plus a
  cached plan keyed by (target sequence, scene generation, cursor epoch).
- **Expected.** Main-thread CPU roughly proportional to cycles per frame.

### 1.2 Incremental scene instead of a per-cycle rebuild

- **Reference.** wlroots `wlr_scene` and the KWin item tree keep a retained
  scene graph. A commit updates one node and its damage; output rendering
  walks the existing tree.
- **Typhon.** `ResolvedNativeFrameScene` is rebuilt every cycle (~9.5 % of
  main-thread samples in the blur scene, Nov 11). Memo layers already cover
  decorations (`05a420f3`) and effect graph compile (`87675022`).
- **Change.** Keep the resolved scene across cycles and patch it from a
  per-surface dirty set (buffer, geometry, stacking, effect inputs). Fall
  back to a full rebuild on structural change (map/unmap, restack, output
  change). Start with an equality check: count how often the rebuilt scene
  equals the previous one. That ratio bounds the gain before writing the
  patcher.

### 1.3 Scanout decision and effect planning off the steady path

- **Reference.** KWin keeps the last scanout candidate and re-tests only when
  the candidate's buffer or the overlapping items change.
- **Typhon.** `direct_scanout_scene_decision` fell from 6.96 % to 2.86 % with
  the decoration memo. The effect graph memo hits 75 %.
- **Change.** Key both on the structural part of the scene only (instances,
  geometry, backdrop point), never on generation counters. Measure hit rates
  with `astreactl effects retained` before and after.

### 1.4 Fewer GL passes and FBO switches

- **Reference.** Hyprland precomputes the wallpaper blur once and reuses it
  for every window over the wallpaper (`new_optimizations`). KWin caches the
  unblurred background per window.
- **Typhon.** Retained outputs, damage-aware retain, grouping and shared
  backdrops exist. FBO switches cost 4.5-5.8 µs each on this driver.
- **Change.** Only if the profile still shows `typhon-render` dominated by
  driver time: a shared static-wallpaper blur for every consumer whose
  backdrop is only the wallpaper, and pass merging inside one FBO.

### 1.5 Per-commit overhead

- **Reference.** wlroots commit handling is a state copy plus signals.
- **Typhon.** Commit carries tracing, pacing and qualification bookkeeping.
- **Change.** Profile the vkcube and Vesktop scenes for commit-path self time.
  Make every disabled trace a cached boolean check, and keep allocations out of
  the commit path (reuse vectors as the SHM pool did, `1e28d97f`).
- **Implemented:** single-node submissions skip redundant pre-canonicalization
  validation and do not rebuild the node vector. With an empty pending-tree
  queue, mapping preparation projects one effective state directly, without
  a hash map, dependency-prefix storage or a vector of mappings. Multi-node
  candidates retain validation before coalescing; queued projections retain
  their dependency ordering and error attribution.

## Phase 2: buffer throughput

### 2.1 Release explicit-sync buffers at GPU completion

- **Reference.** KWin `SyncReleasePoint` attaches the render fence and
  transfers it into the client's timeline when the last reference drops
  (`src/core/syncobjtimeline.cpp`). wlroots signals the release point from the
  render sync file (`wlr_linux_drm_syncobj_v1`).
- **Typhon.** A superseded buffer is released when the *next* frame batch
  presents (`complete_frame_batch_releases`, `src/compositor/state/frames.rs`),
  or through the GPU lease path. The Vesktop capture saw zero GPU-lease
  releases, so composited buffers wait for the following pageflip.
- **Change.** For a buffer whose last use was composited (not scanout),
  import the composite fence into the release point
  (`DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE` + `SYNCOBJ_TRANSFER`) as soon as the
  superseding commit lands, instead of waiting for the next present. Keep the
  present path for scanout buffers.
- **Gate.** No change expected for Vesktop (3 buffers reused every ~54 ms).
  Measure on clients with tight swapchains: a 2-image FIFO Vulkan client and
  mpv. Metric: client acquire wait and frame rate at full load.
- **Risk.** Release correctness has history here (`client-buffer-release.md`).
  Keep supersession, token identity, suspended-session and scanout-ownership
  checks unchanged.

## Phase 3: smaller items

| Item | Reference | Typhon status | Action |
|---|---|---|---|
| Throttled callbacks for hidden surfaces | niri sends frame callbacks to off-screen windows about once per second; Mutter and KWin throttle similarly | Typhon withholds them completely (`refresh_frame_work_visibility`). Cheapest for CPU | Keep. Add a 1 Hz trickle only if an app is seen freezing (audio-synced players, chat apps) |
| GPU-idle first-frame budget | KWin `renderloop.cpp` | Irrelevant under immediate start | Parked |
| Asymmetric commit margin | KWin `drm_commit_thread.cpp` | A/B'd twice, lost on tail | Parked; revisit only for steady game loads |
| Realtime scheduling | KWin `gainRealTime` | Reactor already `SCHED_RR` | Done |
| High-priority GPU context | KWin, wlroots, Mutter | `EGL_CONTEXT_PRIORITY_*` and `REALTIME_NV` | Done |
| ftrace markers | KWin `tracepoint` | Missing | Useful to see NVIDIA DVFS against frames; low priority |
| Overlay planes | KWin disables them on NVIDIA | Paused, opt-in | Unchanged |

## Order of work

1. Run `typhon-perf-bench.sh` on Typhon under the wrapper, same boot as the
   KWin baseline. Rank Phase 1 by the profile.
2. 1.1 counters, then the planning skip. Rebench.
3. 1.2 equality ratio. Build the patcher only if the ratio is high.
4. 1.3 and 1.5 by profile share.
5. 2.1 with its own client matrix.


## Atomic KMS commit consolidation (2026-11-30)

Baseline: 13,939 real worker submissions, 3,755 TEST_ONLY operations,
zero rejections; cumulative mean ioctl 91 us and queue residency 45 us.
These are live-session counters, not a controlled workload.

Stage 1 retains the existing one-primary queue, exact reservation/validation
base barriers, and cursor-sidecar freeze. Direct primary and cursor
TEST_ONLY requirements are independent: replacing a cursor must not keep
a stale cursor test in the primary requirement or erase a real primary
requirement. Sidecar claiming also rejects async commits, mismatched output
identity, or mismatched reservation. The executor regression checks that
a qualified replacement produces exactly one real submission and no test.

Stage 2 keeps request semantics unchanged but replaces the ordered
BTreeMap of property assignments with sorted inline storage (32 entries).
The ioctl serialization uses inline arrays (8 objects, 32 properties);
larger requests spill to the heap. Public Vec serialization and malformed
array validation remain supported. No property, explicit fence, pageflip
event, or state transition is eliminated by this optimization.

Synthetic optimized preparation/serialization benchmark on the native CPU:
4 properties 230.1 -> 78.9 ns (5 -> 0 allocations/reallocations),
17 properties 1108.7 -> 407.0 ns (13 -> 0),
31 properties 2038.7 -> 810.3 ns (17 -> 0),
48 properties 3480.3 -> 1722.4 ns (22 -> 3).
Median of seven interleaved rounds; modeled object/property fixtures and
counting allocator, no DRM ioctl, not an end-to-end speedup.
Artifacts: /mnt/Aether/Desktop/GitHub/Typhon-target/kms-request-micro.log.
The development build/check and test output use the existing Aether target.

Next: qualify redundant property writes against a confirmed physical state,
including all modeset/session recovery and independent CTM writers, or
retain the full assignments. Never skip TEST_ONLY solely because a similar
cursor/primary was accepted; preserve mode-specific and geometry-specific
validation. Then measure safe coalescence/reordering opportunities with
controlled cursor+primary workloads. No cross-CRTC or primary-frame
reordering is introduced yet.


Stage 3: primary property deltas, now enabled by default at KMS worker
startup (TYPHON_KMS_PROPERTY_DELTAS=0 disables them). Exact matching
pageflip acknowledgement publishes the preceding mode/content proof.
The proof is scoped to output identity, generation and CRTC; rebase to
another lifetime or any failed real submit clears it. The full request
is constructed and validated before removing unchanged VRR_ENABLED and
Content Type. No pruning for async transitions, required TEST_ONLY,
cursor-only, synchronous transport, fences, CTM or plane assignments.
Prior stage regressions: 121 library KMS and 170 worker tests passed.
Stage 3 still requires its own regression and native A/B qualification.


Stage 4: prefer a compatible pre-freeze primary over promoting an
independent cursor sidecar to a standalone commit. The mailbox and
attachable-primary lookup share the worker lock; only exact target,
reservation, generation, CRTC, output and validation-base matches are
retained for bundling. No waiting across refreshes. Async primaries
are excluded from attachable-primary advertisement. Existing terminal
sidecar return and validation remain authoritative if the bundle cannot
be formed. Added a paused-worker regression checking the sidecar stays
in the mailbox and is claimed by one real primary submission.

Stage 3 Vulkan YUV cargo check passed; 122 library KMS tests passed.
Worker regressions for stages 3–4 are pending. No native delta/merging
performance claim until tested against the release binary.


Stage 5: dependency-aware dispatch audit. The worker has one queued
job and one executing/inflight bundle. Reordering primary flips is
neither useful nor safe without changing pageflip ownership and queue
policy; retain the exact predecessor and reservation barriers. A
diagnostic primary-geometry TEST_ONLY probe is already selected only
when idle, but admission can occur between dequeue and acquiring the
submit gate. Recheck queued jobs, reservations and sidecars immediately
before the probe; return Busy rather than starting a diagnostic ioctl
ahead of known presentation work. Once the ioctl starts it cannot be
preempted. This is priority admission, not cross-CRTC reordering.
Stage 3 and 4 worker tests: 171 and 172 passed respectively; fresh
regression of stage 5 pending.


Review fixes: property proof tracking is disabled unless the worker opts
in at startup; rediscovery from hotplug disarms it until worker restart,
including preventing an already-in-flight flip from restoring evidence.
A submission already admitted to the ioctl cannot be revoked. Count
actual omitted properties on successful ioctls, proof invalidations,
and compatible promotion deferrals separately from successful sidecar
claims and standalone promotions in the KMS performance snapshot.
Obsolete sidecars matching an attachable primary remain in the mailbox
for normal terminal settlement at freeze, but are not counted as merge
opportunities. Restore DeviceLost diagnostics. The feature stays opt-in.

## Pointer motion batching (2026-12-25, experimental, off)

A desktop profile with a 1000 Hz mouse showed Typhon using about 17 % of a core
with the pointer still and 65 % while it moved fast. That is a correlation:
hover effects and animations that motion triggers are part of the 65 %.

`astreactl presentation set motion-batch=off|half|frame` (or
`TYPHON_POINTER_MOTION_BATCH` at startup) lets the input thread hold bare motion
for half a refresh or a whole one. The first motion after a pause, and any
button, key, scroll or gesture, goes out at once, with held motion ahead of it.
A pointer lock or confinement and a held button keep the full report rate.

Held motion can make the cursor up to one interval older. Compare CPU and
cursor feel on a live session before changing the default.

## Reusing idle plans (2026-12-25, experimental, off)

Counters from a 2.5 h desktop session: 94 % of reactor cycles ran the full
presentation planner, and 80 % of those plans rendered and submitted nothing.
They cost 18 % of the main thread's CPU; pointer input cost 3.5 %. The sync-only
fast path covered 131 of 7.9 million plans.

`runtime/plan_memo.rs` remembers a plan that decided nothing, with a key of the
state the planner reads. A later wake skips the planner when:

- a render, queued commit or submitted flip still owns the output, so its
  completion will plan in full;
- the armed reactor deadline has not passed;
- the wake is a client, input, fence, acquire or worker event, with no
  continuation;
- the key is unchanged, or only client content changed while the next frame is
  already queued behind a single-frame lane.

VRR, a software cursor, pending cursor output, several outputs, workspace
transitions and a client-led resize always plan in full.

`astreactl presentation set plan-reuse=off|verify|on` (or `TYPHON_PLAN_REUSE`).
`verify` still plans and compares. `on` checks one reuse in 64 and turns itself
off after a wrong one. Read `planReuse*` in `astreactl --json performance`.
Require zero `planReuseMismatches` in `verify` before changing the default.
