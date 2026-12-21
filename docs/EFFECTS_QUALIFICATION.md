# Effects qualification

Status: checkpoint shader-copy is the production-preferred path based on the
direct path qualification recorded below. The post-promotion native run with
the path override unset is blocked here because the process has no controlling
TTY; an available render node does not satisfy that prerequisite.

This document records the reproducible procedure for the Typhon effects engine.
It does not convert unit tests, shader-source inspection, or the dry-run matrix
into hardware qualification.

## P0–P9 render graph review (2026-12-11)

The optimized compiler, topology memo, demand planner, fusion rules, transient
release schedule and GPU cost diagnostics were reviewed together. A failing
native-faithful headless GLES Dock fixture exposed an existing mismatch in
Legacy Full-Kawase debug mode: the causal instance envelope used the logical
capture region while the full Kawase passes demanded the snapped physical
capture domain. The diagnostic now includes that domain in causal propagation
and scene restoration. Checkpoint sample-support pruning is suppressed in Full
Kawase debug mode; its proof is for normal sampled support. Normal partial
Kawase demand is unchanged. The failing fixture passes with both planners,
including Legacy with incremental compilation disabled.

The incremental memo trace now counts the current damage-only refresh before
reporting a miss. GPU cost records exclude invalid timestamp samples from
error totals and report their count. Cost and deadline-shadow records can be
joined by process/run, context_id, scope_id and frame_id; failed resource
release invalidates the corresponding cost scope.

Validation on Kaiser (RTX 3060 Ti, NVIDIA 620.85.02; surfaceless EGL reports
NVIDIA GLES renderer), using existing Cargo build artifacts:

| Gate | Passed | Ignored |
| --- | ---: | ---: |
| effects library | 274 | 4 |
| EGL renderer (includes real GLES fixtures) | 1023 | 14 |
| adaptive buffering library | 89 | 0 |
| presentation deadline library | 41 | 0 |
| scheduler library | 57 | 0 |
| runtime presentation O1 | 5 | 0 |
| deadline shadow | 3 | 0 |

All above filtered suites completed without failures after correction. Targeted
Legacy/Regional checkpoint pixel-equivalence, terminal Kawase exact-equivalence,
and both-planner partial-source tests passed. Binary cargo check and scoped
whitespace checks passed; existing unrelated compiler warnings remain.

This is source-level and headless GLES qualification, not installed-session
qualification. The existing compositor was not replaced or restarted. The
experimental profile marker was absent and no Effects-related overrides were
present in the inspected running process environment. Regional demand and the
GPU cost model remain opt-in; P8 remains observation-only. A same-release-binary
native A/B on the active DRM output, with actual fence/presentation percentiles,
GPU cost prediction coverage/error and mode/VRR transitions, is still required
before enabling a new presentation policy or claiming native performance gains.
The remote shell does not own a controlling TTY; do not launch a competing
compositor against the live DRM output.

## P10 optimized-profile and headless GPU measurements (2026-12-11)

Run in the existing Cargo target directory (no extra build tree):

```bash
cargo test --locked --release --lib benchmark_ -- --ignored --nocapture --test-threads=1
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 \
  cargo test --locked --bin oblivion-one qualify_gpu_cost_model_headless \
  -- --ignored --nocapture --test-threads=1
```

The four optimized library benchmarks passed with ThinLTO. Relative times
are against each benchmark's own reference, not multiplicative improvements
of whole-frame rendering:

| Component | 1 window | 15 windows | 32 windows |
| --- | ---: | ---: | ---: |
| Prepared topology (cold/hot) | 907/71 ns | 12194/576 ns | 24750/1714 ns |
| Damage-only refresh (full/incremental) | 3.5/1.7 us | 186.4/41.2 us | 549.3/92.7 us |
| Regional prepared solver (local, before/after) | 1.7/1.6 us | 2.7/2.0 us | 3.0/2.7 us |
| Fusion optimizer (before/after) | 0.29/0.28 us | 46.23/6.84 us | 161.24/16.69 us |

The 128-window fusion fixture (1152 passes) measured 3450.95/76.98 us.
The topology benchmark measures cold preparation versus hot exact structural
lookup. Incremental timings exclude external memo lookup/storage. P4 compares
old/new regional traversal, not Legacy versus Regional. Other build jobs
were active during measurement; these are diagnostic timings, not isolated
hardware throughput claims. The P6/P7 executable benchmarks were not rebuilt
in release for this pass.

The ignored headless calibration fixture runs a synthetic 1080p GLES pbuffer
with panel and window blur, alternating large and small repairs and Legacy,
Regional, Regional, Legacy phases. Each phase runs 24 frames, discarding its
first eight for reporting. It uses GL finish only in the test to drain timer
queries, not as a production synchronization strategy. This run used the
existing debug profile and identified the RTX 3060 Ti via GL_RENDERER. All
192 frames produced timing and cost records with no dropped spans or disjoint
invalidations. Across 128 post-warmup frames, 878 valid measured eligible
passes all had predictions; 18 invalid measurements were excluded. Weighted
absolute percentage error (sum absolute pass error / sum matched observed
pass time) was 6.72%. Capture accounted for 95.57% of accumulated graph time;
matched predicted work accounted for only 3.76%. Thus high prediction coverage
by eligible pass count does NOT establish whole-frame cost coverage. The
observational deadline policy must remain non-authoritative.

| Headless fixture | GPU p50 | GPU p95 | Pass prediction WAPE |
| --- | ---: | ---: | ---: |
| Panel Legacy | 1209 us | 3139 us | 15.57% |
| Panel Regional | 1175 us | 7876 us | 7.84% |
| Window Legacy | 1315 us | 6871 us | 4.44% |
| Window Regional | 1310 us | 5735 us | 3.84% |

32 post-warmup frames per row; concurrent compilation/live compositor work
make tail comparisons unsuitable for a promotion decision. No actual
presentation/fence timings are generated by this pbuffer fixture. The live
installed DRM compositor was queried read-only: 1920x1080 at 164.999 Hz,
cumulative host render p50/p95/p99 1/2/5 ms. This is not a workload-matched
before/after measurement. PID 1030 remained unchanged, no new executable
was installed, and no runtime policy was changed. A native same-binary A/B
still requires intentional live-session qualification.

## P12 adaptive capture cost qualification (2026-12-11)

The optional P12 policy chooses between two correct capture materializations.
It leaves zero-copy authority with the P11 causal proof. The GPU timing
history is separate from the shader model and only trains from successful,
complete, non-disjoint graph scopes. Missing history falls back to the
geometry heuristic. No forced exploration or new timer queries.

Reproduce the cold-policy headless benchmark with the existing debug build:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST=0 TYPHON_EFFECT_GPU_COST_MODEL=0 cargo test --locked --bin oblivion-one benchmark_adaptive_capture_cost_headless -- --ignored --nocapture --test-threads=1
```

The fixture toggles P12 geometry selection internally, with learned overrides
disabled for controlled A/B. The RTX 3060 Ti ran 256 frames per round, in ABBA
phases of 32 frames, discarding eight per phase (48 measured per case/policy).
The first round exposed a repeatable 1420.8 us full-capture GPU median when
calling glInvalidateFramebuffer immediately before full clear. The hint was
removed (clear already defines the attachment); the next round measured
6.144 us for that case. A final repeat without concurrent compilation:

| Workload | P11 pixels | P12 pixels | P11 GPU p50/p95 (us) | P12 GPU p50/p95 (us) | P11 host p50 (us) | P12 host p50 (us) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Small repair | 36 | 36 | 6.144/7.168 | 6.144/6.144 | 68.543 | 69.264 |
| Dense fragmented repair | 17920 | 19200 | 6.144/7.168 | 6.144/7.168 | 87.826 | 73.894 |

All 256 final root timing records were present, with no dropped spans or
disjoint invalidations. This is a tiny synthetic GLES target (160x120),
with test-only GL finish to drain timestamps. No native frame pacing or
production latency improvement is established. The history confidence and
scope failure handling have synthetic timestamp coverage; measured selection
in the active DRM session remains unqualified. P11/P12 remain opt-in. The
installed compositor was not modified or restarted.

## P13 shared capture qualification (2026-12-11)

Reproduce the same-binary GLES headless A/B on existing debug artifacts:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_SHARED_CAPTURE_DEDUP=0 cargo test --locked --bin oblivion-one benchmark_shared_capture_dedup_headless -- --ignored --nocapture --test-threads=1
```

The test toggles the policy internally in ABBA phases (32 frames per phase,
first eight discarded). RTX 3060 Ti, 160x120 fixture; 256 frames and 384
physical capture timestamps, no dropped or disjoint spans. Target content
uses two distinct effect instances; the backdrop fixture uses two Source
nodes in one effect program and invalidates checkpoint contents between frames.
GL finish is test-only for query drainage. Timings are per-frame sum of
capture spans, host capture time and enclosing graph test call (not DRM pacing).

| Workload | Pixels before/after | GPU p50 before/after (us) | Capture host p50 before/after (us) | Test call host p50 before/after (us) |
| --- | ---: | ---: | ---: | ---: |
| Target content | 8960/4480 | 13.312/7.168 | 129.780/65.983 | 582.389/523.151 |
| Scene backdrop | 38400/19200 | 11.264/6.144 | 123.811/65.594 | 448.825/399.784 |

48 measured frames per case and policy. Target-content acquisitions 4 to 3;
backdrop acquisitions remain 1 because the existing persistent cache already
owned the shared storage. Dedicated GLES regressions cover same-source
sharing, different-source rejection, full output equivalence, one persistent
owner, and conservative budget fallback with no leaked transient lease.
No active compositor installation/restart or policy changes. This small
headless debug benchmark does not establish native session performance;
P13 remains opt-in, with full materialization and strict source eligibility.

## P14 shared blur qualification (2026-12-11)

Same-binary headless debug A/B with P13 enabled throughout and P14 toggled
internally (ABBA, 64 frames per phase, first 16 discarded):

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_SHARED_BLUR_DEDUP=0 cargo test --locked --bin oblivion-one benchmark_shared_blur_dedup_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, two effects reading the same target content, two Kawase levels,
160x120 output and 80x56 capture. 256 complete graph timing records; 96
post-warmup frames per policy; no dropped spans or disjoint invalidations.

| Metric | P13 | P14 |
| --- | ---: | ---: |
| Kawase stages executed | 8 | 4 |
| Physical graph passes | 11 | 7 |
| Resource acquisitions | 9 | 5 |
| Kawase texels processed | 14000 | 7000 |
| Sum of Kawase GPU spans p50 / p95 (us) | 52.224 / 54.272 | 26.624 / 27.648 |
| Graph GPU scope p50 / p95 (us) | 76.800 / 76.800 | 44.032 / 45.056 |
| Enclosing host test call p50 / p95 (us) | 927.800 / 979.990 | 718.585 / 763.345 |

The pool retained 64960 to 73920 bytes in P13 phases and 73920 bytes in P14
phases. These are pool residency observations, not isolated peak VRAM savings.
Exact pixel comparison passed for identical chains, different radius, scale,
source, canonical final upsample variant, partial regional demand, and
budget fallback. No production GL finish was introduced; the test drains
queries explicitly. Native DRM performance remains unqualified; P14 stays
opt-in. No active compositor replacement or restart.

## P15 whole-chain qualification (2026-12-11)

Reproduce the headless same-binary debug benchmark, P13/P14 on, P15 toggled
internally in ABBA order, fresh GL resource pool per phase:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_WHOLE_CHAIN_DEDUP=0 cargo test --locked --bin oblivion-one benchmark_whole_chain_dedup_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, 160x120 output; 256 frames, 96 measured per policy after warmup,
256 complete graph timing records, zero dropped/disjoint spans. The cold
pool results and final timings are:

| Metric | P14 | P15 |
| --- | ---: | ---: |
| Extended owner bytes (planned) | 73920 | 35840 |
| Effect pool allocation peak (bytes) | 73920 | 64960 |
| Physical passes / acquisitions | 7 / 5 | 7 / 5 |
| Kawase GPU p50 / p95 (us) | 26.624 / 27.648 | 26.624 / 27.648 |
| Graph GPU p50 / p95 (us) | 44.032 / 45.056 | 44.032 / 44.032 |
| Enclosing host test call p50 / p95 (us) | 732.048 / 746.913 | 718.027 / 756.586 |

Initial timings during concurrent compilation regressed and were not treated
as qualification. The final measurement does not establish consistent CPU
latency improvement (p95 slightly worse). The robust measured benefit is
51.5% less planned owner storage and 12.1% lower fixture pool peak, without
increased physical GPU work. Pixel-exact GLES regressions cover equivalent
chains, incompatible radius, low budget, final shader variant and partial
regional outputs. The new proof indexes unique consumers and last-use
positions and uses inline bounded chain lists. This is not total VRAM or
native session qualification; policy remains opt-in and no active compositor
installation or restart was performed.

## P16 adaptive resource scheduling qualification (2026-12-11)

Reproduce the same-binary debug GLES headless A/B, with P13-P15 on and P16
switched inside the test. Fresh pools per ABBA phase, warm independent graph
before sharing; 64 frames per phase, 16 discarded:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES=0 cargo test --locked --bin oblivion-one benchmark_adaptive_graph_resources_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, 160x120 fixture. 512 frames and 512 GPU timing records, 96
post-warmup frames per policy/budget; zero dropped or disjoint spans. Final
measurement after adding the cheap sufficient-bound fast path:

| Pool budget | Metric | P15 | P16 |
| --- | --- | ---: | ---: |
| 90000 bytes | Passes / acquisitions | 12 / 10 | 7 / 5 |
| 90000 bytes | Graph GPU p50 / p95 (us) | 82.944 / 83.968 | 44.032 / 45.056 |
| 90000 bytes | Host test call p50 / p95 (us) | 1107.149 / 1135.495 | 783.636 / 830.190 |
| 128 MiB | Passes / acquisitions | 7 / 5 | 7 / 5 |
| 128 MiB | Graph GPU p50 / p95 (us) | 44.032 / 45.056 | 44.032 / 45.056 |
| 128 MiB | Host test call p50 / p95 (us) | 726.874 / 760.896 | 738.183 / 810.327 |

Pool peak 64960 bytes and zero evictions in all measured phases. The detailed
fallback envelope was 80640 bytes at the tight budget and was not needed at
128 MiB. The initial unconditional detailed estimator increased abundant-budget
host p50 by about 5.4%; the fast path reduced that difference to about 1.6%
in the final run, but p95 remained higher (6.5%). No consistent latency gain
is established at the abundant budget. Dedicated tests cover interval-reference
agreement, malformed metadata, sparse pass IDs and inclusive endpoints, exact
80640-byte admission, warm 90000/100000-byte pools, and rejection with an
unrelated non-evictable 32768-byte lease. Pixel-exact comparison and lease
cleanup passed. This is not total VRAM or native DRM qualification. P16
remains opt-in; no installed binary or active compositor session changes.

## P17 selective resource admission qualification (2026-12-11)

Reproduce the headless same-binary debug GLES benchmark (P13-P16 on; P17
switched internally; fresh pools in ABBA phases; 64 frames per phase, first
16 excluded from timings):

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION=0 cargo test --locked --bin oblivion-one benchmark_selective_resource_admission_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, 160x120 output, four target-content effects in two interleaved
whole-chain groups (80x56 and 64x48). Final repeat without concurrent Cargo
compilation: 512 frames, 512 graph GPU records, 96 measured frames per policy
and budget; zero dropped or disjoint spans.

| Budget | Metric | P16 | P17 |
| --- | --- | ---: | ---: |
| 90000 bytes | Executed physical passes / acquisitions | 24 / 20 | 19 / 15 |
| 90000 bytes | Host test call p50 / p95 (us) | 4056.555 / 5275.642 | 2875.671 / 3679.330 |
| 90000 bytes | Graph GPU p50 / p95 (us) | 3447.296 / 4525.056 | 1766.400 / 2362.368 |
| 90000 bytes | Cumulative evictions per 64-frame phase | 1034 | 527 |
| 90000 bytes | Pool allocation peak (bytes) | 89536 | 89536 |
| 128 MiB | Executed physical passes / acquisitions | 14 / 10 | 14 / 10 |
| 128 MiB | Host test call p50 / p95 (us) | 1378.514 / 1580.345 | 1406.612 / 1540.531 |
| 128 MiB | Graph GPU p50 / p95 (us) | 86.016 / 92.160 | 86.016 / 92.160 |

At 90/100 kB the full fallback envelope is 105216 bytes; P17 admits the
smaller group (24576 bytes of extended owner storage) with a 69376-byte
fallback envelope. At 60 kB neither fits; at 110/130 kB both fit and selective
trials are bypassed. Dedicated tests cover pixel-exact output, lease cleanup,
rejection rollback, transitive component grouping, deterministic ranking,
invalid trial estimates and bounded trial counts. The tight budget induces
allocation churn; the reduction in GPU and host timing includes avoiding
that churn and is not a claim about isolated Kawase shader throughput. At
128 MiB the GPU work is unchanged; CPU median is about 2.0% higher and p95
about 2.5% lower, not a demonstrated consistent latency gain. No total VRAM
or native DRM qualification. P17 remains opt-in; active binary/session
unchanged.

## P18 graph-aware pressure eviction qualification (2026-12-11)

Reproduce the same-binary headless debug GLES benchmark, with P13-P17 enabled
and the forecast toggled internally in ABBA phases (64 frames per phase, first
16 excluded from timing; fresh pool per phase):

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_GRAPH_EVICTION_FORECAST=0 cargo test --locked --bin oblivion-one benchmark_graph_eviction_forecast_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, same 160x120 interleaved sharing fixture as P17. Final repeat
without observed concurrent Cargo compilation: 512 frames, 512 GPU timing
records, 96 post-warmup frames per policy and budget; zero dropped/disjoint
spans. Allocation counters are cumulative per 64-frame phase, including the
initial independent graph warmup.

| Budget | Metric | P17 | P18 |
| --- | --- | ---: | ---: |
| 90000 bytes | Physical passes | 19 | 19 |
| 90000 bytes | Evictions | 527 | 330 |
| 90000 bytes | Allocations | 532 | 335 |
| 90000 bytes | Reuse hits | 448 | 645 |
| 90000 bytes | Pool peak (bytes) | 89536 | 89536 |
| 90000 bytes | Host test call p50/p95 (us) | 2708.780/3105.409 | 2382.092/2866.544 |
| 90000 bytes | Graph GPU p50/p95 (us) | 1706.496/2093.056 | 1854.464/2307.072 |
| 128 MiB | Evictions / allocations | 0 / 8 | 0 / 8 |
| 128 MiB | Graph GPU p50/p95 (us) | 86.016/87.040 | 86.016/93.184 |
| 128 MiB | Host test call p50/p95 (us) | 1367.877/1412.487 | 1362.095/1429.543 |

The tight-budget forecast reduces evictions by 37.4%, allocations by 37.0%,
and host median by 12.1%, but GPU scope median rises by 8.7% and p95 by 10.2%.
The initial round also showed higher GPU timing despite lower churn. The
final capture median rises from 1576.960 to 1681.408 us, while downsample and
upsample medians decrease from 47.104/45.056 to 41.984/41.984 us. This locates
the regression predominantly in capture timing; its underlying driver or
allocation mechanism is not established. CPU/GPU scopes can include command
submission gaps and allocation effects, not just shader throughput. At 128
MiB forecast construction was bypassed. Pixel equivalence, budget compliance,
active-lease protection and normal scope cleanup passed dedicated tests.
No native DRM or release timing qualification; P18 remains opt-in. Installed
compositor and live session are unchanged.

## P19 cost-aware eviction qualification (2026-12-11)

Same-binary three-policy headless debug GLES comparison, P13-P17 on;
P17 LRU, P18 forecast, P19 cost-aware forecast in 0/1/2/2/1/0 order.
Fresh pools per phase, 64 frames per phase, 16 discarded for timing:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_COST_AWARE_EVICTION=0 cargo test --locked --bin oblivion-one benchmark_cost_aware_eviction_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, P17 160x120 fixture, 90 kB and 128 MiB budgets. Final repeat:
768 frames and 768 GPU timing records, 96 post-warmup frames per policy
and budget, no dropped/disjoint spans. Counts include independent warmup
and all 64 frames in a phase. Test-only allocation format counters count
successful GL object realization, not allocation residency on the driver.

| Budget | Metric | P17 | P18 | P19 |
| --- | --- | ---: | ---: | ---: |
| 90000 bytes | Evictions | 527 | 330 | 266 |
| 90000 bytes | Allocations | 532 | 335 | 272 |
| 90000 bytes | RGBA8 allocations | 133 | 131 | 72 |
| 90000 bytes | RGBA16F allocations | 399 | 204 | 200 |
| 90000 bytes | Reuse hits | 448 | 645 | 708 |
| 90000 bytes | Estimated evicted bytes | 7202688 | 6027904 | 5342336 |
| 90000 bytes | Host p50/p95 (us) | 2686.693/3077.236 | 2357.688/2832.282 | 2277.108/2695.687 |
| 90000 bytes | Graph GPU p50/p95 (us) | 1683.968/2083.840 | 1826.816/2277.376 | 1788.928/2083.840 |
| 90000 bytes | Capture GPU p50/p95 (us) | 1557.504/1647.616 | 1685.504/1737.728 | 1666.560/1715.200 |
| 128 MiB | Evictions / allocations | 0 / 8 | 0 / 8 | 0 / 8 |
| 128 MiB | Host p50/p95 (us) | 1368.068/1391.155 | 1378.005/1453.346 | 1373.957/1407.776 |
| 128 MiB | Graph GPU p50/p95 (us) | 86.016/86.016 | 86.016/86.016 | 86.016/86.016 |

Tight-budget physical passes and allocation peak were identical (19 and
89536 bytes). The first round reproduced the same allocation counts, with
GPU medians 1668.096/1815.552/1786.880 us. P18 primarily avoided RGBA16F
allocations, whereas P19 also reduces RGBA8 churn. Reduced churn alone does
not explain the capture GPU regression; the driver mechanism remains
unestablished. P19 recovers the P17 GPU p95 in the final repeat, but median
remains 6.2% higher. P19 improves CPU median and allocation counts versus
both baselines. No added GPU synchronization, no native DRM or optimized
profile qualification. P19 remains opt-in; do not promote solely on these
results. Installed compositor and session unchanged.

## P20 GPU completion-aware residency qualification (2026-12-11)

Run the real-GL preference regression and the same-binary headless debug
ABBA benchmark with P13-P19 enabled internally and P20 toggled:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_GPU_AWARE_RESIDENCY=0 cargo test --locked --bin oblivion-one gpu_residency -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, 160x120 interleaved fixture, fresh pools per phase, 64 frames
per phase, first 16 excluded. Test-only GL finish drains the already-issued
timestamps. Final benchmark after removal of the pressure-victim penalty:
512 frames, 512 graph timing records, 96 measured frames per policy and
budget, zero dropped or disjoint spans.

| Budget | Metric | P19 | P20 |
| --- | --- | ---: | ---: |
| 90000 bytes | Host p50/p95 (us) | 3110.267/4568.162 | 3187.130/4875.803 |
| 90000 bytes | Graph GPU p50/p95 (us) | 2295.296/4494.336 | 2351.104/3971.072 |
| 90000 bytes | Capture GPU p50/p95 (us) | 1893.376/3304.448 | 2104.832/3432.448 |
| 90000 bytes | Evictions, two phases | 270/276 | 271/266 |
| 90000 bytes | Allocations, two phases | 276/282 | 277/272 |
| 128 MiB | Host p50/p95 (us) | 1814.248/2684.425 | 1899.938/3064.186 |
| 128 MiB | Graph GPU p50/p95 (us) | 86.016/93.184 | 87.040/94.208 |
| 128 MiB | Evictions / allocations | 0 / 8 | 0 / 8 |

P20 telemetry on measured frames: at 90 kB 475 ready reuses, 576 unobserved,
0 unknown, 0 preferred changes and 288 unobserved evictions; at 128 MiB
768 ready, 192 unobserved and zero other counters. No actual alternative
idle candidate was selected in this graph fixture; the separate real GLES
regression demonstrates selection of a second, known-completed exact-key
allocation over the first unobserved idle allocation, with two allocations
and zero outstanding leases. Synthetic tests reject missing, invalid,
precomputed and disjoint completion evidence and exercise bounded expiry,
unknown state and normal reuse fallback. Pixel comparisons and pool budget
checks passed in the benchmark. Two earlier A/B rounds using an experimental
25 percent cost penalty for recently unobserved pressure victims showed
inconsistent timing and increased churn; that penalty was removed. The final
results likewise establish no consistent CPU/GPU latency improvement.
Allocation variation is compatible with P19's learned host-cost ranking;
no victim ranking change remains. The fixture's inter-frame finish and
small number of duplicate idle keys do not qualify pipelined native DRM
behavior. P20 remains opt-in; active compositor/session unchanged.

## P21 adaptive scalar texture format qualification (2026-12-11)

Same-binary headless debug ABBA comparison, fresh pools per phase. The
160x120 fixture has an 80x56 target-content capture, a scalar-producing
ColorMatrix, and a three-level ordinary Kawase chain with translucent
nonuniform source pixels. P21 toggled internally; 64 frames per phase,
first 16 excluded. Reproduce:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS=0 cargo test --locked --bin oblivion-one benchmark_adaptive_texture_format_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti, 256 graph timing records, 96 post-warmup frames per policy,
zero dropped/disjoint spans. Final repeat without observed concurrent
compilation at launch:

| Metric | RGBA16F | P21 R16F for proven scalar data |
| --- | ---: | ---: |
| Graph GPU p50/p95 (us) | 69.632/70.656 | 63.488/69.632 |
| Kawase GPU p50/p95 (us) | 39.936/44.032 | 38.400/43.008 |
| Host test call p50/p95 (us) | 945.101/1557.983 | 1020.317/1821.201 |
| Physical passes / allocations | 9 / 5 | 9 / 5 |
| Pool estimated allocation peak (bytes) | 65520 | 29820 |
| Compact bindings / nominal saved bytes per execution | 0 / 0 | 7 / 70980 |

Dedicated GLES regressions compare full output bytes with independently
allocated pools: standalone scalar matrix peak 53760 -> 26880 bytes;
2-level chain 64960 -> 29680; 3-level chain 65520 -> 29820; ordinary
non-scalar matrix/blur 64960 -> 64960. They also cover different matrix
rows, legacy exclusion, and two scalar effects in the same graph with
P13-P19 policies enabled. No checked-out leases remain. These results
establish reduced nominal storage for the narrow scalar workload, not
physical driver VRAM savings or general blur bandwidth savings. The final
GPU median improves 8.8%, but host median increases 8.0% and p95 increases
16.9%; the earlier run had concurrent compilation and likewise did not
establish a host speedup. No native DRM/release qualification or automatic
promotion. Ordinary colored blur remains RGBA16F. Installed compositor
and active session unchanged.

## P22 physical resource plan memoization qualification (2026-12-11)

The debug CPU microbenchmark constructs a nominal peak and release schedule,
then performs four lifetime-extension envelope trials per iteration. The
uncached path rebuilds and validates the lifetime index each time; the
memoized path verifies the structural key and reuses its immutable index.
256 iterations per phase in ABBA order. Run:

```bash
cargo test --locked --bin oblivion-one benchmark_physical_plan_memo -- --ignored --nocapture --test-threads=1
```

Kaiser, i5-10400F, existing debug test binary. Means of the two phase means:

| Synthetic windows | Uncached (us) | Memoized (us) | Ratio |
| ---: | ---: | ---: | ---: |
| 3 | 157.233 | 24.907 | 6.31x |
| 15 | 657.133 | 113.035 | 5.81x |
| 32 | 1420.573 | 242.225 | 5.86x |
| 128 | 6852.915 | 1208.608 | 5.67x |

Concurrent compilation was observed during this qualification interval.
These are debug microbenchmark figures, not release or native frame times;
the workload deliberately exercises four envelope trials and is not the
all-fit fast path. Three dedicated tests passed: damage-only reuse, layout/
semantic invalidation and LRU eviction, exact release order, equal fallback
envelopes and invalid metadata rejection; GLES selective admission at 90 kB
and 128 MiB; scalar-format proof invalidation after matrix changes. The
five existing adaptive-resource tests also passed. Image bytes and lease
cleanup remained equivalent. The memo reuses immutable planning metadata,
not sharing decisions, live leases or current budget admission. Policy is
opt-in; no installed binary or live session changes.

## P23 incremental sharing topology qualification (2026-12-11)

Reproduce the same-binary headless debug GLES ABBA comparison with
P13-P17 and P22 enabled internally, P23 toggled, fresh context/pool per
phase, 64 frames per phase and 16 excluded from timing:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 TYPHON_EFFECT_INCREMENTAL_SHARING_PLAN=0 cargo test --locked --bin oblivion-one benchmark_incremental_sharing_plan_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti / i5-10400F, 160x120 interleaved four-effect fixture, default
pool budget. 256 graph GPU timing records, 96 measured frames per policy,
zero dropped/disjoint spans.

| Metric | P22 | P23 |
| --- | ---: | ---: |
| Host test call p50/p95 (us) | 1435.430/1600.843 | 1400.603/1555.381 |
| Graph GPU p50/p95 (us) | 84.992/87.040 | 86.016/91.136 |
| Physical passes / acquisitions | 14 / 10 | 14 / 10 |
| Whole-chain reuses | 2 | 2 |
| Sharing topology hits (measured frames) | 0 | 96 |

The host median decreased 2.4% and p95 2.8% in this run. The policy does
not remove further GPU work, and the small GPU time increase is not
established as a causal regression. Dedicated tests verify damage-only
key reuse, invalidation on instance and checkpoint pin changes (including
nonempty-to-nonempty pin sets), and exact pixel/ownership/sharing equivalence
under changed blur radius, changed source and partial damage. The same
static proof serves both paths; two prior whole-chain regressions also
passed in the initial build. No release or native DRM qualification; no
automatic promotion or live session changes.

## P24 incremental resource admission qualification (2026-12-11)

CPU microbenchmark in the existing debug binary, 256 iterations per ABBA
phase, comparing the prepared P22 full-envelope sweep against the P24
transactional prefix tree. Both paths use identical original lifetimes,
candidate owner sets, budget and group order; construction is included
in the P24 measurement. This isolates the selective portion of admission,
not the common full-fit test, entire graph planning or renderer time.

```bash
cargo test --locked --bin oblivion-one benchmark_incremental_resource_admission -- --ignored --nocapture --test-threads=1
```

Kaiser i5-10400F, means of the two phase means:

| Synthetic windows | Trials | P23 (us) | P24 (us) | Ratio | Accepted groups (both) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 3 | 2 | 14.037 | 12.355 | 1.14x | 1 |
| 15 | 8 | 256.498 | 54.848 | 4.68x | 4 |
| 32 | 16 | 1031.366 | 116.440 | 8.86x | 7 |
| 128 | 32 | 8190.866 | 376.771 | 21.74x | 16 |

Concurrent compilation was observed during this interval. The synthetic
benchmark explicitly supplies its trial counts, including 32 on the large
fixture; the production scan-budget cap may permit fewer trials. These
are not release or native frame-time measurements. Tests compare every
incremental trial with a full prepared-envelope sweep, including sparse
pass IDs, reversed texture order, baseline cleanup extensions, rejected
budget trials, duplicate/unknown owners and rollback after earlier
commits. GLES integration compares all admission counters, pixels and
lease/budget invariants at 60/90/100/110 kB and 128 MiB; all-fit paths
bypass construction. Three new tests and five preexisting P17 tests
passed. No GPU timing or native DRM performance claim. Policy remains
opt-in; installed compositor/session unchanged.

## P25 adaptive admission cost qualification (2026-12-11)

Same-binary headless debug GLES ABBA comparison, with P7, P13-P17 and
P22-P24 enabled for measured frames. Each independent phase first trains
P7 for 12 ordinary unshared frames at the default pool budget. Then the
cache is destroyed and replaced by a 90 kB pool while retaining the same
context-local profiler. Each phase measures 64 further frames, excluding
16 warmup frames. Training is fixture setup, not a production policy.

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST=0 cargo test --locked --bin oblivion-one benchmark_adaptive_admission_cost_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti / i5-10400F, interleaved 160x120 four-effect fixture. 304 GPU
scope records (48 training, 256 benchmark frames), 96 measured frames per
policy; zero dropped or disjoint spans.

| Metric | P24 nominal | P25 calibrated blur ranking |
| --- | ---: | ---: |
| Host test call p50/p95 (us) | 2968.919/3467.254 | 2846.834/3259.997 |
| Graph GPU p50/p95 (us) | 1859.584/2391.040 | 1827.840/2345.984 |
| Physical passes / acquisitions | 19 / 15 | 19 / 15 |
| Evictions per 64-frame phase | 511 | 511 |
| Calibrated rankings (measured) | 0/96 | 96/96 |
| Admitted owner bytes 24576 / 35840 (frames) | 96 / 0 | 95 / 1 |
| Corresponding fallback peaks (bytes) | 69376 | 69376 / 80640 |

All measured groups fit the same hard budget; final output bytes match
independent execution. The ranking changed for just one measured frame,
so the modest observed host/GPU timing differences cannot establish a
causal speedup. Capture cost is deliberately excluded from the calibrated
score: P7 does not predict capture latency. Synthetic ranking test verifies
that a complete prediction set can reverse nominal order, and that missing
predictions or capture-only groups leave all nominal scores intact. Cold
GLES regression confirms identical selection and pixels without trained
history. P7 age/validation guards remain authoritative. No new timing
queries, training passes in production, native DRM or release timing
qualification. Policy remains opt-in; installed compositor unchanged.

## P26 capture-aware admission qualification (2026-12-11)

Same-binary debug GLES ABBA comparison, P25 enabled in both measured
policies, P26 toggled internally. Each phase trains the existing profiler
on 12 independent unshared ordinary frames at default budget, then destroys
the GL cache and creates a 90 kB pool. 64 measured-policy frames per phase,
first 16 excluded. Target-capture history enabled during training for both
policies; only P26 updates it during measured execution. No additional
production training frames or GPU waits are introduced.

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 cargo test --locked --bin oblivion-one benchmark_capture_aware_admission_cost_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti / i5-10400F, interleaved 160x120 four-effect fixture. Each round
has 304 GPU records (48 training and 256 benchmark frames), 96 post-warmup
frames per policy and zero dropped/disjoint spans.

| Round | Metric | P25 | P26 |
| --- | --- | ---: | ---: |
| 1 | Host p50/p95 (us) | 3186.020/4012.400 | 3646.776/5226.480 |
| 1 | Graph GPU p50/p95 (us) | 1961.472/3033.088 | 2913.792/4099.072 |
| 1 | Capture GPU p50/p95 (us) | 1783.296/2890.752 | 2776.576/3962.880 |
| 2 | Host p50/p95 (us) | 5035.051/15364.074 | 5980.061/21188.331 |
| 2 | Graph GPU p50/p95 (us) | 3460.608/10366.976 | 4808.704/19176.448 |
| 2 | Capture GPU p50/p95 (us) | 3265.536/10226.688 | 4670.464/19046.400 |
| Both | Evictions per 64-frame phase | 511 | 506 |
| Both | Full capture-aware rankings | 0/96 | 96/96 |
| 1 | Small/large owner group choices (frames) | 92/4 | 1/95 |
| 2 | Small/large owner group choices (frames) | 83/13 | 2/94 |

Small/large owners retain 24576/35840 bytes, respectively, with certified
fallback peaks 69376/80640 bytes. Both fit the same hard limit; each
executes 19 physical passes and 15 acquisitions. Full output bytes match
independent execution. P26 changes the ranking substantially but GPU
median regresses 48.5% and 39.0% in the two rounds. Large absolute timing
variation precludes a precise causal latency claim; both rounds show
unfavorable direction. Observed capture times can reflect residency and
allocation-induced stalls, not just intrinsic work that would be avoided.
The precise driver mechanism is unestablished. Unit tests verify recent
full-target history, capture class isolation, stale and mismatched key
rejection, and atomic fallback when any group cost is unavailable. Broad
EGL suite: 1075 passed, zero failed, 31 ignored. The extension is limited
to ordinary transient target Replay; persistent SceneCapture prediction
remains unsupported. Keep experimental/off; do not promote based on these
results. No release or native DRM qualification. Installed compositor
unchanged.

## P27 pressure-aware admission qualification (2026-12-11)

Same-binary debug GLES comparison in 0/1/2/2/1/0 order: P25 blur-only,
P26 capture-aware, P27 guarded capture-aware. Each phase trains on 12
unshared ordinary frames at the default budget, then destroys the GL
cache and creates a 90 kB pool. Each measured-policy phase runs 64
frames, with the first 16 excluded from timing. Reproduce:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION=0 cargo test --locked --bin oblivion-one benchmark_pressure_aware_admission_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti / i5-10400F, interleaved 160x120 four-effect fixture.
456 GPU records (72 training, 384 benchmark frames); 96 timed frames per
policy, zero dropped or disjoint spans.

| Metric | P25 | P26 | P27 |
| --- | ---: | ---: | ---: |
| Host p50/p95 (us) | 3149.844/4305.969 | 3124.782/4091.186 | 3489.160/4364.481 |
| Graph GPU p50/p95 (us) | 2009.600/2781.184 | 2519.552/3256.320 | 2095.104/3018.752 |
| Capture GPU p50/p95 (us) | 1848.320/2651.136 | 2391.040/3121.152 | 1942.016/2891.776 |
| Small/large group choices (frames) | 92/4 | 2/94 | 91/5 |
| Evictions per 64-frame phase | 511 | 506 | 511 |
| Full capture-aware ranking selected | 0/96 | 96/96 | 0/96 |
| Guard checks / rejections | 0/0 | 0/0 | 96/93 |

The three other guarded checks yielded identical selections. The guard
restores the conservative group's frequency and reduces GPU median by
16.8% versus P26, but remains 4.3% above P25. Host median is 10.8% above
P25. All output, lease and hard-budget assertions passed. Unit tests
verify rejection of increased peak, owner bytes, byte-pass exposure,
reduced group count and insufficient predicted benefit, and acceptance
of a synthetic non-regressing alternative. The existing incremental
envelope test now also verifies exact exposure against direct interval
arithmetic, including rollback. No alternative was actually adopted
in this real-GL fixture; positive selection is covered synthetically.
Compilation and memory pressure occurred during the qualification
interval. Timing is descriptive, not a controlled release or native
DRM performance result. This guard addresses the bad ranking decision,
not the underlying driver stall mechanism. It does not measure marginal
eviction cost or establish a performance gain over P25. Keep opt-in;
P26 remains off by default.

## P28 residency-aware allocation forecast qualification (2026-12-11)

Same-binary headless debug GLES ABBA comparison, P25-P27 enabled in both
policies, P28 toggled. Each phase trains the existing capture and blur
models on 12 ordinary unshared frames at the default budget, then
replaces the GL pool with a 90 kB pool. 64 frames per phase, first 16
excluded. Reproduce:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION=0 TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION=0 cargo test --locked --bin oblivion-one benchmark_residency_aware_allocation_cost_headless -- --ignored --nocapture --test-threads=1
```

RTX 3060 Ti / i5-10400F, interleaved 160x120 four-effect fixture,
304 GPU records (48 training, 256 benchmark frames), 96 measured
frames per policy, zero dropped/disjoint spans.

| Metric | P27 | P28 |
| --- | ---: | ---: |
| Host p50/p95 (us) | 2792.809/3472.241 | 3212.253/3699.239 |
| Graph GPU p50/p95 (us) | 1778.688/2323.456 | 1848.320/2623.488 |
| Small/large group choices (frames) | 93/3 | 87/9 |
| Evictions per 64-frame phase | 511 | 511 |
| Forecasts (measured frames) | 0/96 | 96/96 |
| Chosen allocation count exact matches | n/a | 96/96 |
| Chosen eviction count exact matches | n/a | 96/96 |

On the executed selection, 94 frames predicted and observed 8
allocations and 8 evictions, and two predicted and observed 12
allocations and 13 evictions. Mean absolute count error was zero in
this narrow fixture. The common counterfactual predicted 4 allocations
and 3 evictions rather than 8/8 (85 frames); that alternate decision
was not executed from the same snapshot. The prediction must not
be interpreted as verified savings or a causal GPU stall model.
No additional alternative passed P27, so P28 did not alter decision
authority in this fixture. The observed median host time rose 15.0%
and GPU median rose 3.9%; no performance gain is established.
P19 was not enabled in this fixture, so recreation estimates used the
cold prior; a synthetic test verifies recent measured host cost lookup.
Other tests cover exact-key reuse, preservation of checked-out slots,
metadata isolation and the added non-regression checks. All GLES
pixel/lease/hard-budget assertions passed. LRU is an approximation
of actual eviction policy; P18/P19/P20 differences, compact formats,
partial selections and runtime chain failures are not modeled.
Keep off by default. No release/native DRM qualification.

## P29 incremental residency forecast qualification (2026-12-11)

CPU microbenchmark in the existing debug binary, 1024 iterations per
ABBA phase, comparing two independent P28 forecasts with the memoized
P29 event schedule and shared-prefix shadow. The P22 topology is warm;
current pool metadata is read for each pair. Means of phase means:

| Synthetic windows | Common events | P28 (us) | P29 (us) | Ratio |
| ---: | ---: | ---: | ---: | ---: |
| 2 | 10 | 57.230 | 37.475 | 1.53x |
| 4 | 30 | 184.203 | 74.890 | 2.46x |
| 8 | 70 | 642.121 | 154.239 | 4.16x |
| 12 | 110 | 1359.186 | 233.297 | 5.83x |

Same-binary GLES ABBA, P28 vs P29, 12 independent training frames per
phase, 64 measured-policy frames per phase and 16 warmup excluded.
RTX 3060 Ti / i5-10400F, 160x120 interleaved four-effect fixture, 90 kB
pool. 304 GPU records, 96 measured frames per policy; no dropped or
disjoint spans.

| Metric | P28 | P29 |
| --- | ---: | ---: |
| Host p50/p95 (us) | 3104.441/3931.731 | 3025.124/4638.428 |
| Graph GPU p50/p95 (us) | 1847.808/2403.328 | 1847.808/2624.512 |
| Small/large group choices (frames) | 93/3 | 89/7 |
| Exact chosen allocation count | 96/96 | 96/96 |
| Exact chosen eviction count | 96/96 | 96/96 |

The shared prefix was nine events in 91 measured frames and 30
events in five. GPU median is unchanged and host median is 2.6%
lower, but host p95 rose 18%. Independent adaptive histories can
select different groups; the A/B is not a paired same-state oracle.
The dedicated CPU equivalence test compares both implementations
from identical pool metadata, including sparse pass IDs, reversed
texture ordering, external busy leases, changed pool contents and
multiple budgets. It passed. Both old P28 unit tests passed as well.
The CPU microbenchmark proves reduced warm forecast routine cost
in its fixture, not a release or whole-frame speedup. Heavy swap and
concurrent compilation occurred during qualification. The shadow
still models P28's approximate LRU policy and does not establish
counterfactual GPU stall costs. Keep experimental/off by default.

Reproduce the isolated CPU and headless tests:

```bash
cargo test --locked --bin oblivion-one egl_renderer::effects::resources::tests::benchmark_incremental_residency_forecast -- --ignored --exact --nocapture --test-threads=1
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION=0 TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION=0 TYPHON_EFFECT_INCREMENTAL_RESIDENCY_FORECAST=0 cargo test --locked --bin oblivion-one benchmark_incremental_residency_forecast_headless -- --ignored --nocapture --test-threads=1
```

## P30 lazy residency forecast qualification (2026-12-11)

Same-binary debug GLES ABBA comparison P29 vs P30, with P25-P29
enabled in both measured policies and P30 toggled internally. Each
phase trains 12 ordinary unshared frames at default budget, replaces
the pool with a 90 kB pool, then executes 64 frames with 16 warmup
frames excluded. RTX 3060 Ti / i5-10400F, interleaved 160x120
four-effect fixture. 304 GPU records, 96 measured frames per policy,
zero dropped/disjoint spans.

| Metric | P29 | P30 |
| --- | ---: | ---: |
| Host p50/p95 (us) | 4002.506/5916.886 | 3966.493/5799.781 |
| Graph GPU p50/p95 (us) | 2249.216/3527.680 | 2421.760/3856.384 |
| Residency forecast pairs (measured) | 96 | 0 |
| Bypassed forecasts (measured) | 0 | 96 |
| P27 rejections | 95 | 92 |
| Small/large group choices | 95/1 | 91/5 |
| Passes / acquisitions | 19/15 | 19/15 |
| Evictions per phase | 511 | 511 |

All pixel, lease, budget and bypass invariants passed. The truth-table
unit test covers identical, pressure-approved and rejected alternatives
with both policies. All measured P30 alternatives were rejected or
identical; a pressure-approved different alternative still uses the
existing forecast gate, but was not observed in this GLES fixture.
Forecast work was removed completely in this workload, without
relaxing selection criteria. Host median was 0.9% lower and GPU
median was 7.7% higher. Independent adaptive histories and system
memory pressure prevent a causal frame-latency comparison. No release
or native DRM qualification. Remains opt-in.

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION=0 TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION=0 TYPHON_EFFECT_INCREMENTAL_RESIDENCY_FORECAST=0 TYPHON_EFFECT_LAZY_RESIDENCY_FORECAST=0 cargo test --locked --bin oblivion-one benchmark_lazy_residency_forecast_headless -- --ignored --nocapture --test-threads=1
```

## P31 integrated render graph audit (2026-12-11)

Reviewed the P0-P30 compiler/demand memoization contracts, frame-local
sharing provenance, inclusive resource lifetimes and transactional
admission, idle-only eviction and completion-scoped advisory reuse,
cost history eligibility and counterfactual forecast gates. Corrected
three concrete inconsistencies:

* P20 now drains residency counters on end, never re-reporting a prior
  graph's stats. A prepared session records its owned residency scope;
  nested lifecycle work cannot replace or end the outer pool scope.
  Nested pool operations are attributed to the outer residency scope
  until its owner finishes. This remains advisory, not a fence.
* P22 memoized fallback peak returns zero for an empty pass list just
  like the reference estimator, even if unused texture slots remain.

Three dedicated regression tests passed. Combined real GLES debug
test compares Legacy/unshared with Regional and P11-P30 runtime flags
enabled, with GPU timing on, once with P7 cost model on and once off.
Four scenarios, 12 frames per policy and scenario, 192 total frames.
Each frame compares output bytes against the independent unoptimized
reference, checks hard budget, zero outstanding graph leases and
ended residency scope. The full-stack test is reproducible:

```bash
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 cargo test --locked --bin oblivion-one render_graph_audit_combined_profile -- --ignored --nocapture --test-threads=1
# Repeat with TYPHON_EFFECT_GPU_COST_MODEL=0.
```

RTX 3060 Ti, 160x120 fixture, last-frame pass counts and estimated
pool high-water marks:

| Scenario | Baseline passes | Combined passes | Baseline peak bytes | Combined peak bytes |
| --- | ---: | ---: | ---: | ---: |
| Four blur effects, 60 kB | 24 | 24 | 59840 | 59328 |
| Four blur effects, 90 kB | 24 | 19 | 89536 | 89344 |
| Four blur effects, 128 MiB | 24 | 14 | 109504 | 109504 |
| Two scalar effects, 128 MiB, P7 on | 14 | 13 | 64960 | 64960 |
| Two scalar effects, 128 MiB, P7 off | 14 | 13 | 64960 | 29680 |

The scalar fixture exercised ten compact bindings with P7 off; with
P7 on the existing physical-format exclusion correctly suppressed P21.
The all-flag regional repair regression also passed: a certified 4x4
surface change repaired 36 pixels rather than the original 19200,
with exact full-capture reference pixels and equality in presentation
repair. These are narrow, headless correctness tests, not whole-system
release, actual VRAM or native DRM timing measurements. The full-profile
test exercises no scene changes except the separate repair regression;
dynamic lifecycle, animation, multiple outputs and presentation failures
still need native integration qualification.

### Promotion review

* P0-P6 default structural changes retain their existing behavior; P4
  regional remains a promotion candidate, subject to release/native A/B.
* P11-P17 and P22-P24 have conservative validity and budget gates and
  favorable isolated measurements. Prioritize these for the first
  release/native profile. P11 still needs native damage-authority
  qualification across discarded/unpresented frames and mode changes.
* P18/P19 reduce churn under pressure but timing trade-offs remain;
  qualify together against the same resource pressure and driver.
* P20 stays advisory, with uncertain measured performance. P21 is a
  special-case exact scalar optimization, mutually excluded with P7.
  P7/P8 are not qualified for authoritative scheduling.
* P25 is a blur-only estimated benefit, not measured end-to-end
  counterfactual savings. P26 had repeatable unfavorable ranking and
  timing; P27 restores conservative selection at added planning cost.
  P28/P29 model approximate LRU, not exact P18/P19/P20 behavior; P30
  bypasses irrelevant forecasts but does not establish net gains.
  Leave P26-P30 off for the initial production profile.
* Do not enable every flag simultaneously as a production decision:
  the combined correctness test cannot establish latency improvements
  or cover all combinations of runtime state. No defaults, launch
  environment, installed binary or running session were modified.

## P32 release profile qualification (2026-12-11)

The ignored `qualify_render_graph_release_profiles` test compares four
grouped profiles in the same executable:

| Mode | Demand planner | Enabled additional policies |
| --- | --- | --- |
| 0 | Legacy | None (structural P0-P6 changes remain compiled in) |
| 1 | Regional | P11-P17, P22-P24 |
| 2 | Regional | Mode 1 plus P18-P19 |
| 3 | Regional | Mode 2 plus P20-P21, P25-P30 |

GPU timestamps are enabled for every profile. Repeat the entire matrix
with P7 enabled and disabled; it is a common measurement setting within
each matrix, not a between-profile variable. P21 is excluded when P7
is active. P8 remains observational and is not exercised by headless
execution. P12/P26 history is available when configured; no special
training draws are added. The fixed full-damage fixtures do not measure
P11's regional repair benefit. P31 separately tests regional repair.

Four workloads (interleaved four ordinary blur effects at 60 kB,
90 kB and 128 MiB, plus two scalar effects at 128 MiB), each with a
0/1/2/3/3/2/1/0 phase order, fresh context/pool per phase, 64 frames
with first 16 excluded: 2048 total, 96 measured frames per workload
and profile in each matrix. CPU timing includes demand, selection,
causal snapshot and graph execution, not graph compilation, query
collection or test-side GL finish. Output bytes are checked on first
and final frame of each phase against the reference. Every frame
checks hard-budget, lease, eviction-forecast and residency scope
invariants. Compare pass counts, pool allocation/eviction counters,
estimated peak bytes and compact bindings as well as time percentiles.

```bash
CARGO_BUILD_JOBS=2 cargo test --locked --release --bin oblivion-one --no-run
# Use the exact executable path printed by Cargo, in the existing target tree.
TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 <test-binary> qualify_render_graph_release_profiles --ignored --nocapture --test-threads=1
# Repeat with TYPHON_EFFECT_GPU_COST_MODEL=0.
```

### P32 measured release results

Release binary `target/release/deps/oblivion_one-b1243c99795b4e66`,
built with ThinLTO in the existing tree. It contains the grouped
benchmark and dependency resolver, but predates the parallel qualified
default promotion commit 0012cd31. Every tested profile explicitly
sets the relevant runtime policies. No production binary installed.
RTX 3060 Ti / i5-10400F. Three complete matrices (P7 off/on/off):
6144 GPU records, no dropped or disjoint spans, exact pixel and
resource-invariant checks passed. Concurrent compilation and desktop
activity were present; these are narrow headless workload results.

First P7-off run (CPU/GPU medians in microseconds, GPU p95 in
parentheses; measured allocation count across 96 frames):

| Workload | Mode | CPU p50 | GPU p50 (p95) | Allocations | Passes |
| --- | ---: | ---: | ---: | ---: | ---: |
| 60 kB | 0 | 2686.200 | 2659.840 (5646.336) | 1536 | 24 |
| 60 kB | 1 | 2519.863 | 2468.864 (5683.200) | 1536 | 24 |
| 60 kB | 2 | 1729.365 | 1586.176 (3435.520) | 784 | 24 |
| 60 kB | 3 | 1910.680 | 1755.648 (3558.400) | 864 | 24 |
| 90 kB | 0 | 2406.008 | 2216.448 (5053.440) | 1536 | 24 |
| 90 kB | 1 | 1402.403 | 1059.328 (3207.168) | 768 | 19 |
| 90 kB | 2 | 1132.002 | 892.416 (2390.016) | 384 | 19 |
| 90 kB | 3 | 1077.806 | 962.048 (3214.336) | 384 | 19 |
| 128 MiB | 0 | 614.020 | 251.904 (403.456) | 0 | 24 |
| 128 MiB | 1 | 356.537 | 79.872 (87.040) | 0 | 14 |
| 128 MiB | 2 | 360.801 | 80.384 (88.064) | 0 | 14 |
| 128 MiB | 3 | 371.428 | 80.896 (88.064) | 0 | 14 |

P7-on 90 kB GPU medians (modes 0/1/2/3):
2738.688/1230.336/953.856/975.360 us. P7-off repeat:
2465.280/1107.968/878.592/872.448 us; corresponding GPU p95
5658.624/3483.648/3138.560/2908.160 us. The mode-2 allocation
count again fell 1536 -> 384. Ample-budget repeat GPU median
260.096 -> 86.016 us, passes 24 -> 14. The full profile does not
consistently beat mode 2. Scalar fixture peak 64960 -> 29680 bytes
with P7 off (10 compact bindings); P7 on suppresses compact bindings.

Isolated release tests (all completed; P12 initially rejected an
incorrect test environment, then passed with history disabled):

| Policy | Representative result | Interpretation |
| --- | --- | --- |
| P3 | 32-window full 605.4 -> 103.5 us | keep on; earlier release library |
| P4 | 40 oracle comparisons; 1-window local 1.6 -> 2.6 us; larger local/full mostly faster | qualify regional in native trial; not universal |
| P7 | prediction qualification passes | diagnostic, not direct acceleration |
| P11 | 19200 -> 36 capture pixels | keep guarded repair; not timing proof |
| P12 | dense host median 58.69 -> 43.19 us, p95 115.06 -> 83.30; sparse p95 86.36 -> 613.11 | median gain, variable tails |
| P13 | target capture GPU median 13.31 -> 7.17 us | enable |
| P14 | graph GPU median 76.80 -> 44.03 us | enable |
| P15 | owner bytes 73920 -> 35840; GPU median 44.03 us unchanged | enable |
| P16 | 90 kB GPU median 83.46 -> 44.03 us | enable |
| P17 | 90 kB GPU median 2094.08 -> 1001.98 us | enable |
| P18 | first 90 kB GPU median 1006.59 -> 851.97 us | pressure candidate |
| P19 | first P18 -> P19 851.97 -> 970.24 us, repeat 1001.472 -> 850.944 us | churn benefit, variable incremental timing |
| P20 | 90 kB GPU 919.04 -> 841.22 us; ample host 380.73 -> 463.69 us | keep experimental |
| P21 | scalar peak 65520 -> 29820 bytes | enable with exact proof and P7 off |
| P22 | 128-window mean 207.670 -> 48.778 us | enable |
| P23 | host median 362.91 -> 357.94 us, p95 602.55 -> 609.70 | insufficient incremental gain |
| P24 | 128-window 287.799 -> 18.780 us; 3-window .393 -> .612 us | enable; consider small-graph bypass |
| P25 | GPU 996.35 -> 993.79 us | insufficient net evidence |
| P26 | GPU 996.35 -> 1243.65 us | do not enable unguarded |
| P27 | GPU 1281.02 -> 990.21 us vs P26; P25 1000.96 us | guard, not independent win |
| P28 | host 1305.56 -> 1388.28 us | experimental |
| P29 | 12-window CPU shadow 36.998 -> 10.888 us; headless host 1334.89 -> 1607.36 us | conditional optimization only |
| P30 | headless host 1297.84 -> 1335.19 us | useful bypass if forecasting is enabled |

P3/P4 were rerun in the earlier release library executable
`oblivion_one-ddbe820a036368e0`, not the new GLES executable.
P7 qualification establishes model validity in its fixture, not
lower frame time. P12 isolated run uses geometry only; P11 is a
correctness/physical-work test. All 16 isolated timed GLES suites
(P12-P21, P23, P25-P30, P18/P19 combined) passed; the three CPU
microbenchmarks P22/P24/P29 and P11/P7 tests also passed. First isolated
P18/P19 run evictions per last phase 527/330/302; repeat 527/330/267.
Both full profile and isolated tests show pressure-dependent benefit
from the eviction family. Native pacing must still be measured;
the P19 marginal gain is not consistent. Recommend a native trial
of P18 plus P19, with P18-alone comparison and explicit rollback.
P7/P20/P23/P25-P30 remain opt-in. Preserve the parallel qualified
startup defaults rather than silently change them in this benchmark
commit. No flags changed in the running compositor.

### Architecture comparison (not a performance ranking)

KWin's current upstream blur implementation maintains per-window/per-view
render targets, reallocates on size/format/iteration change, updates the
background using dirty rectangles and uses sequential dual-Kawase passes.
See https://github.com/KDE/kwin/blob/master/src/plugins/blur/blur.cpp .
Gamescope is a game-focused micro-compositor using asynchronous Vulkan
compute when composition is required, rather than Typhon's GLES effect
graph execution. See https://github.com/ValveSoftware/gamescope .
Typhon explicitly represents effect dependencies, resource lifetimes and
eligible cross-effect reuse; these facilities offer more general
optimization opportunities in the inspected effects subsystem, not a
proof of lower latency or driver memory usage than either upstream.
A matched cross-compositor benchmark and native DRM qualification
remain separate gates. Do not launch a competing compositor on the
active DRM output.

## Qualified startup profile (2026-12-11)

Re-ran the 17 existing headless GLES A/B benchmarks, three CPU
microbenchmarks and both P31 combined-profile correctness tests in the
existing debug binary on the RTX 3060 Ti. All passed. Other compilation
was active, so timings are descriptive and not a native release result.
All reported GPU records matched the measured frame IDs without dropped
or disjoint spans.

| Candidate | Baseline | Enabled | Decision |
| --- | ---: | ---: | --- |
| P12 fragmented capture host median (us) | 138.62 | 122.44 | promote with P11 |
| P13 target capture GPU median (us) | 13.31 | 7.17 | promote |
| P14 graph GPU median (us) | 78.85 | 45.06 | promote |
| P15 held owner bytes | 73920 | 35840 | promote with P16/P17 |
| P16 90 kB graph GPU median (us) | 89.09 | 49.15 | promote |
| P17 90 kB graph GPU median (us) | 3848.70 | 1971.71 | promote |
| P21 scalar pool peak bytes | 65520 | 29820 | promote narrow proof |
| P22 32-window mean plan ns | 1136755 | 207858 | promote |
| P24 128-window mean selection ns | 8735806 | 398669 | promote |
| P18 90 kB graph GPU median (us) | 1823.23 | 2007.04 | keep opt-in |
| P23 host p95 (us) | 2137.01 | 2570.78 | keep opt-in |
| P26 graph GPU median (us) | 2082.30 | 2533.89 | keep guarded opt-in |

P15 reduced owner residency, with a 3.7% host median cost and unchanged
GPU p95. P21 reduces estimated pool storage (not measured VRAM), with
a 4% host median cost and improved host p95 in this repeat. P11 has
certified 36-pixel repair instead of 19200 full pixels in the P31 test.
P25 and P20 improved in this repeat but require GPU instrumentation
and have not established a robust net advantage across prior runs;
P20 also depends on the pressure-eviction family in its benchmark.
P29/P30 are useful conditional optimizations of unpromoted policies,
not independent production wins. P7 and P21 are mutually excluded
where the cost model is enabled. Keep the diagnostic query path off
by default.

The qualified defaults do not change proof, budget or fallback rules.
They can be rolled back using `TYPHON_EFFECT_PROFILE=off` or explicit
per-feature overrides. Reproduce the selected-profile correctness gate
with the dedicated `render_graph_audit_qualified_profile` ignored test.
Native DRM, release pacing and visual lifecycle qualification remain
outstanding. No running compositor is restarted by this change.

## P33 qualified default promotion and regression review (2026-12-11)

The user requested enabling the measured beneficial policies by default
and reviewing the unfavorable ones. Extend the qualified defaults from
0012cd31 with P4 Regional demand and P18/P19 graph-aware pressure eviction.
P3 remains enabled independently. P11-P17, P21, P22, P24 remain enabled.
GPU timing, P7, P20, P23 and P25-P30 remain off unless explicitly requested.
The off profile restores the former demand and runtime policy defaults
unless an explicit planner/feature override is present; P3 retains its
independent switch. P18/P19 qualify because both P7-off release matrices
reduced 90 kB allocation counts 1536 -> 384 and pressure-path GPU
median ~60-64% compared with baseline, with a consistent improvement
over Core. P19 alone has variable marginal latency; explicit opt-out
remains available and native DRM validation is still required.

Regression review:
* P4 local one-window microbench was slower, but the grouped Regional
  profile and multi-window work improved. Keep Legacy override and the
  existing correctness fallback; no universal CPU claim.
* P12 sparse p95 varied considerably, while dense median and p95 improved.
  Keep geometric policy and optional history; no unconditional full replay.
* P20's ample-budget host overhead and lack of robust net improvement
  do not justify continuous timing instrumentation. Leave off.
* P23 repeats frame-local provenance checks even with cached indexes.
  Its isolated release benefit is marginal; leave off rather than
  expanding the cache's authority.
* P24 had a 0.22 us construction penalty on the smallest isolated
  two-trial fixture. Use the existing exact prepared sweep for <=128
  pass/texture/input items and <=2 effective trials; retain the tree for
  larger searches or when P27 requires byte-pass exposure. Both paths
  preserve the same candidate order, budget and fallback semantics.
* P25 showed no material isolated net gain and depends on timing.
* P26's measured capture spans can include allocation/eviction stalls.
  Exclude transient target cost samples for graph scopes where pool
  allocation or eviction counts change between core start and finish.
  Use O(1) snapshots and scope-specific exclusion before query completion.
  Persistent P12 scene-repair samples and all timing reports remain
  intact. This avoids a source of feedback contamination but cannot
  isolate prior-frame, external-driver or pre-core stalls. The updated
  debug ABBA produced 2505.216 -> 2093.056 us GPU median and
  4609.024 -> 4374.528 us p95, with 90/6 -> 95/1 small/large
  owner choices, 96 calibrated frames, 304 complete GPU records,
  zero dropped/disjoint. This is a single uncontrolled debug run,
  not a release requalification or proof of a causal gain. Keep off.
* P27 is still required for opt-in P26, not itself a proven speedup.
  P28 simulates approximate LRU and adds CPU cost. P29 accelerates large
  synthetic forecasts but can lose in small scenes. P30 removes work
  only when that experimental family is enabled. Leave all off.

The qualified-profile correctness test (with actual resolved policy
defaults and Regional demand) passed twice, P7 off/on, 192 frames.
Four workloads, byte-equivalent output, bounded pool, no outstanding
leases or active eviction/residency scope. Passes 24 -> 19 at 90 kB,
24 -> 14 at 128 MiB; scalar peak 64960 -> 29680 with P7 off.
Startup dependency and rollback tests, small admission equivalence,
and scope-specific capture training exclusion passed. Earlier broad
suites for this revision: EGL 1089 passed/39 ignored, effects library
275 passed/4 ignored, zero failures. Native release check is separate
from actual DRM presentation testing. The experimental residency
benchmark must not require stochastic guard rejections when both
rankings agree; deterministic guard and forecast-equivalence tests
remain authoritative. No running compositor, installed binary or
unrelated launcher/worktree changes are modified by this commit.

## P34 sampled physical GPU cost qualification (2026-12-11)

Two opt-in diagnostic controls address P7 overhead and its exclusion
of P21. Physical feature extraction uses realized graph pool bindings;
R16F and RGBA16F buckets differ, and external/unbound storage is not
guessed. The counterfactual admission predictor remains disabled in
graphs with compact-format allocations. Standalone P7 observation
supports a fixed interval (1-16) after eight eligible graph attempts.
Skipped attempts advance the history age clock; dependent residency,
admission, capture-history and stall-diagnostic policies retain
continuous measurement. This is sampling rather than a learned cadence.
No change to qualified defaults or scheduler authority.

Debug GLES ABBA (intervals 1/4/4/1), same binary, fresh context each
phase, scalar two-effect 160x120 fixture on RTX 3060 Ti / i5-10400F,
64 frames per phase; discard first 16 for latency. Both policies enable
physical cost and scalar formats. The test finishes GL outside host
timing, checks every frame against the phase pixel reference, and
validates sample cadence, compact bindings and zero outstanding leases.

| Metric | Interval 1 | Interval 4 |
| --- | ---: | ---: |
| Graph records (all frames) | 128/128 | 44/128 |
| Measured graph records (post-warmup) | 96/96 | 24/96 |
| Host p50/p95 (us, all post-warmup frames) | 1278.629/1437.970 | 1127.422/1281.714 |
| GPU p50/p95 (us, sampled post-warmup only) | 95.232/102.400 | 95.232/95.232 |
| Eligible/predicted passes (post-warmup) | 960/960 | 240/240 |
| Estimated pool peak (bytes) | 29680 | 29680 |

All 172 observed records match the intended frame IDs; no dropped or
disjoint spans. Host median decreased 11.8% in this debug workload.
GPU sample percentiles are not directly paired across all frames.
Deterministic sampling may alias periodic workloads; the P7 continuous
path remains the reference. No release or native pacing claim.
The separate combined-profile regression with P7 and physical storage
enabled passed all 96 frames, including the scalar case with ten compact
bindings, 64960 -> 29680 estimated peak bytes and exact reference pixels.
Two unit tests verify bucket isolation, unknown storage rejection,
warmup/stride and skipped-scope aging. Existing nominal observation
remains available.

```bash
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_COST_PHYSICAL_FORMATS=1 TYPHON_EFFECT_GPU_SAMPLE_INTERVAL=4 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=0 TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST=0 TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE=0 cargo test --locked --bin oblivion-one qualify_physical_gpu_cost_sampling_headless -- --ignored --nocapture --test-threads=1
# Repeat with interval 1; continuous observation is the reference.
```

## P35 opportunity-only GPU residency qualification (2026-12-11)

P35 retains P20's exact-key first-idle/observed-completed preference,
but skips completion classification when no later idle texture has a
different graph-scope stamp. The unchanged reference path also avoids
classifying the chosen texture twice; both paths use an equivalent
constant-time unobserved check for eviction telemetry. The opt-in policy
never changes eviction priority, synchronization, allocation or leases.
Bypassed reuses are reported separately from classified reuses.

Differential test: 8^3 scope-stamp combinations times 8 busy masks,
4096 total, including invalid, unknown, observed and recent pending
stamps. Original and opportunity-only selectors return identical
indices and preferred-reuse counts; classified plus bypassed reuse
counts agree for identical input. The unobserved shortcut matches
the reference classifier. Both real GLES preference tests pass with
two same-key allocations, one completed and one unobserved, including
one actual preferred selection and no additional allocation.

Debug same-binary ABBA, P20 vs P35 (both GPU timing enabled, both use
P18/P19), 64 frames per phase with first 16 excluded, 90 kB and 128 MiB
budgets, RTX 3060 Ti/i5-10400F. 512 matched GPU records, zero dropped or
disjoint spans; pixels, budget and scope/lease invariants passed.

| Budget | Policy | Host p50/p95 (us) | GPU p50/p95 (us) | Classified | Bypassed | Preferred |
| --- | --- | --- | --- | ---: | ---: | ---: |
| 90 kB | P20 | 5335.565/41906.395 | 3614.720/14639.104 | 1050 | 0 | 0 |
| 90 kB | P35 | 4567.671/132311.611 | 3244.032/125430.784 | 0 | 1051 | 0 |
| 128 MiB | P20 | 2259.008/4083.732 | 241.664/279.552 | 960 | 0 | 0 |
| 128 MiB | P35 | 2477.750/3903.285 | 249.856/279.552 | 0 | 960 | 0 |

96 measured frames per budget/policy. Zero distinct-stamp opportunities
in the measured P35 frames. Passes/acquisitions remain 19/15 and 14/10,
pool peaks 89536 and 109504 bytes. Independently evolving eviction-cost
history may yield different allocation/reuse counts at 90 kB (last
phase evictions 276 vs 271), not evidence of changed selector semantics.
No causal latency gain is established: extreme tails and concurrent
compilation/swap pressure invalidate performance attribution. P35
demonstrates removal of redundant classification, not elimination of
P20's continuous GPU timestamp cost. Leave both P20 and P35 off in the
qualified startup profile. No installation or live compositor changes.

Reproduce:
```bash
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 cargo test --locked --bin oblivion-one benchmark_opportunity_gpu_residency_headless -- --ignored --nocapture --test-threads=1
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 cargo test --locked --bin oblivion-one gpu_residency_real_gl_prefers_completed_texture -- --ignored --nocapture --test-threads=1
```

## P36 unified physical plan qualification (2026-12-11)

Opt-in P36 resolves one physical plan (including a refusal) per
ordinary graph session. Checkpoint preparation and graph execution
reuse that result. Eligible sharing graphs use P23's cached topology
and the ordered static capture candidate positions. No dynamic
identity, damage, selection, ownership or provenance is cached.
The reported physical memo hit reflects the original session lookup.
P36 requires P22 but not the separate P23 switch. Existing lifecycle
graphs already resolve the physical plan only once.

The dedicated GLES regression compares against an unoptimized
reference with sharing both off and on, then checks true cold/warm
hits, pass/reuse counts, exact output bytes and zero outstanding
leases across three executions. Existing P23 dynamic-radius,
source, partial-damage and checkpoint-pin regressions also passed.
The two manual benchmark variants check the first/final output
within each phase and identical chain reuse/pass/acquisition counts.

Debug GLES same-binary ABBA on RTX 3060 Ti/i5-10400F, four ordinary
effects, ample budget, 64 frames per phase with first 16 excluded.
All three runs (768 graph records, 96 measured frames per policy per
run) passed, zero dropped/disjoint timestamps.

| Run | Policy | Host p50/p95 (us) | GPU p50/p95 (us) |
| --- | --- | --- | --- |
| P23 comparison | P22 | 1544.222/1835.901 | 86.016/92.160 |
| P23 comparison | P22+P23 | 1438.229/1768.838 | 86.016/87.040 |
| P36 comparison | P22 | 1556.117/2104.684 | 86.016/89.088 |
| P36 comparison | P22+P36 | 1838.266/3258.376 | 87.040/93.184 |
| P36 repeat | P22 | 2086.448/5726.375 | 92.160/94.208 |
| P36 repeat | P22+P36 | 3031.851/10406.408 | 92.160/94.208 |

Both P23 and P36 hit the sharing topology in all measured enabled
frames, with 14 passes and 10 acquisitions. P36 removes a duplicate
lookup versus the P22-only ordinary session, but P23 already shares
the plan when its sharing path is eligible. P36 is not necessarily
cheaper than P22 in small graphs: the additional topology proof/index
may cost more than the redundant lookup. The two P36 runs showed
18.1% and 45.3% higher host medians. CPU load, concurrent compilation
and memory pressure prevent attribution to a particular routine;
these results do not support promotion. A direct isolated planner
benchmark over graph sizes and workloads without eligible sharing
would be needed to identify the break-even point. P36 stays opt-in;
no qualified defaults, installation or running session changes.

Full EGL regression suite: 1093 passed, 0 failed, 43 ignored.

```bash
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=0 cargo test --locked --bin oblivion-one benchmark_unified_physical_plan_headless -- --ignored --nocapture --test-threads=1
```

## P37 opportunity-gated admission cost qualification (2026-12-11)

Opt-in P37 restricts the calibrated pressure path to potentially
competitive choices. When exactly two groups have nonzero work
and retained bytes, a strict greater-than-2x separation of nominal
work-per-byte ratios bypasses both cost predictors, the alternative
pressure envelope and the residency forecast. The exact nominal
admission path and hard budget remain unchanged. This is a heuristic,
not a proof of GPU-time dominance. Three or more groups, equal or
nearby scores and invalid inputs retain the original calibrated
path. No implicit prerequisites or default changes.

The boundary test covers equal and near ratios, exact 2x, strict
greater-than-2x, unequal bytes, reversed order, zero work/bytes,
one/three groups and large cross-products. The deterministic P27
pressure guard test also passed. The full graph test compares
P30 (mode 5) vs P30+P37 (mode 6) with P25-P29 active, same debug
binary, 12 training frames per phase, ABBA, 64 frames per phase
and first 16 excluded, 90 kB pool, RTX 3060 Ti/i5-10400F.
304 GPU records including 48 training frames; no missing, dropped
or disjoint spans. Pixel, budget and lease invariants passed.

| Metric | P30 | P30+P37 |
| --- | ---: | ---: |
| Host p50/p95 (us) | 3093.167/4581.210 | 3129.530/3664.030 |
| GPU p50/p95 (us) | 1926.144/3040.256 | 1920.512/2714.624 |
| P37 bypasses (96 measured frames) | 0 | 0 |
| P27 pressure comparisons | 96 | 96 |
| P30 residency forecast bypasses | 96 | 96 |
| Small/large owner choices | 91/5 | 89/7 |
| Passes/acquisitions | 19/15 | 19/15 |

The fixture's two groups remained nominally competitive: P37 never
bypassed calibration. Timing differences cannot be credited to
P37, and independent adaptive histories change the selected group
on some frames. The positive bypass condition is unit-tested but
not yet exercised in a representative GLES workload. No demonstrated
frame-time improvement; keep off pending a positive workload and
release qualification. Per-owner cost pass lists and continuous
GPU instrumentation still exist with P25 enabled. The ratio threshold
is intentionally not tuned to force a benchmark hit.

Reproduce:
```bash
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 cargo test --locked --bin oblivion-one benchmark_opportunity_admission_cost_headless -- --ignored --nocapture --test-threads=1
```

## P38 policy-aware residency forecast qualification (2026-12-11)

Extracted the existing live idle-victim batch ranking into a shared
routine. The opt-in counterfactual shadow uses the same next-use
ordering, scratch purpose/epoch/recurrence, integer recreation-loss
ratios and single-sufficient-victim optimization. Uses the original
full selected graph's P18 positions (even for successful chain
elisions), snapshot recreation history and simulated pool clock.
No GL work, no live pool mutation. P38 supersedes the LRU prefix
simulator when enabled; decision-relevance bypasses still apply.
Active P20 or nested eviction forecast and epoch wrap refuse;
P28 eligibility/caps and P27 hard admission proofs are unchanged.
Future GL allocation timing samples and failures remain unknowable.

Metadata differential test against the real pool, with frozen
recreation history: 2/3/8 windows, three budgets (60/90/160 kB),
P18 and P18+P19, four successive frames per combination (72 cases).
Reverse texture order, external busy lease, additional idle keys,
alternating scratch epoch advancement. Allocation counts, eviction
counts and evicted bytes match, external lease preserved. Existing
P18 and P29 regression tests also passed.

Debug GLES ABBA comparing P28 LRU (mode 7) and P38 (mode 8),
both with actual P18/P19 enabled and P27 pressure comparison.
P30/P37 disabled for this experiment so the forecasts actually
run. 12 training + 64 frames per phase, first 16 excluded,
RTX 3060 Ti/i5-10400F, 90 kB budget. 304 GPU records including
training, no dropped/disjoint. Output/budget/lease checks pass.

| Metric (96 measured frames/policy) | LRU | Policy-aware |
| --- | ---: | ---: |
| Exact chosen allocation count | 0/96 | 96/96 |
| Exact chosen eviction count | 0/96 | 94/96 |
| Allocation sum of absolute errors | 225 | 0 |
| Eviction sum of absolute errors | 234 | 2 |
| Predicted/actual total allocations | 609/384 | 385/385 |
| Predicted/actual total evictions | 618/384 | 385/385 |
| Host p50/p95 (us) | 3227.840/3989.071 | 3695.640/4717.426 |
| GPU p50/p95 (us) | 2219.520/2989.056 | 2497.536/3775.488 |
| Small/large owner choices | 9/87 | 9/87 |
| Passes/acquisitions | 19/15 | 19/15 |

The policy-aware model substantially improves counter accuracy on
this fixture; it is not a proof of all future pool behavior. The
two nonmatching eviction frames show the remaining approximation.
No net performance benefit: host median +14.5%, GPU median +12.5%
in this debug run. Independent recreation histories and desktop
activity prevent causal attribution of GPU differences. The nominal
and guarded budget paths remain authoritative. Keep P38 opt-in;
P39 must distinguish prediction accuracy from frame latency and
qualify only decision-relevant configurations in release.

Reproduce:
```bash
TYPHON_EFFECT_PROFILE=off TYPHON_EFFECT_GPU_TIMING=1 TYPHON_EFFECT_GPU_COST_MODEL=1 TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST=1 cargo test --locked --bin oblivion-one benchmark_policy_residency_forecast_headless -- --ignored --nocapture --test-threads=1
```

## P39 release requalification (2026-12-11)

Requalify P34-P38 and the revised P26 in the same ThinLTO release
test executable, `target/release/deps/oblivion_one-b1243c99795b4e66`.
SHA-256 d7118c8a50efe1a7a4cfc0a7396b856340af55dc9048090bf6d56a8b8f046acc.
RTX 3060 Ti / i5-10400F. Build finished successfully; concurrent
worktree changes were preserved. The manifest records the worktree
at test time, not a claim that it was an isolated clean checkout.
Compile-time memory pressure was high; tests ran sequentially after
build completion. No active compositor changes.

All 15 invocations passed (including the two positive real GLES
residency cases and qualified-profile correctness). 6656 logged
benchmark frames, plus 96 qualified-profile correctness frames.
The benchmark log parser checked every expected frame ID and
observed timestamp, with no dropped/disjoint spans. 96 measured
frames per compared policy/workload (post-warmup), except P34 GPU
percentiles are computed only over sampled frames.

| Policy / workload | Host p50/p95 before (us) | Host p50/p95 after (us) | GPU p50 before/after (us) |
| --- | --- | --- | --- |
| P34 interval 1 -> 4, compact | 362.918/575.537 | 339.826/428.624 | 95.232/95.232 |
| P20 off -> on, 90 kB | 873.279/1443.343 | 938.386/1449.624 | 837.120/855.552 |
| P35 P20 -> opportunity, 90 kB | 833.325/1414.272 | 916.692/1379.117 | 806.912/800.256 |
| P35 P20 -> opportunity, ample | 338.370/416.163 | 333.683/392.326 | 86.016/86.016 |
| P23 P22 -> P22+P23 | 338.156/476.016 | 336.443/408.340 | 86.016/86.016 |
| P36 P22 -> P22+P36 | 345.091/440.550 | 339.589/430.201 | 86.016/86.016 |
| P26 P25 -> capture-aware | 1221.859/1620.369 | 1206.256/1684.234 | 965.632/962.560 |
| P37 P30 -> opportunity gate | 1217.620/1675.476 | 1212.696/1573.517 | 963.584/959.488 |
| P38 LRU -> policy-aware | 850.962/1557.478 | 844.740/1272.384 | 760.832/757.248 |

P34 reduced measured scopes after warmup from 96 to 24, host
median 6.36% and p95 25.53%, with 100% eligible-pass prediction
coverage and unchanged compact pool peak (29680 bytes). Sampled
GPU percentiles are not a full-frame causal comparison. Recommend
physical formats and interval 4 for explicitly requested standalone
P7 diagnostics, not enabling P7 or timestamp collection by default.
P35 avoided 1056 and 960 classifications at tight and ample
budgets, respectively, but made zero preferred selection changes;
CPU median regressed 10.0% under pressure. P23/P36 median gains
are only 0.5% and 1.6%, insufficient to promote. P26 selected the
24576-byte group in all 96 measured frames in both policies: the
earlier ranking regression did not recur, but neither did a material
gain (p95 host worsened). P37 bypassed calibration zero times.
P38 predicted chosen allocation/eviction counts exactly 96/96
each, vs LRU 0/96 each (absolute errors 308/337 -> 0/0).
P38 p95 improved in this run, but median gains were marginal and
different adaptive histories selected different owner sets (29/67
vs 23/73 small/large). This establishes improved accuracy, not
a reliable net latency improvement.

Combined matrices (2048 frames each) used the original P32
four-mode order, with P7 enabled in both and revised P34-P38
switches requested through the startup resolver for the second.
Compare the full experimental mode 3 (CPU/GPU p50 in us):

| Workload | Reference CPU/GPU | Revised CPU/GPU | Peak reference/revised bytes |
| --- | --- | --- | --- |
| 60 kB | 1492.073/1406.464 | 1497.362/1414.144 | 59328/59328 |
| 90 kB | 859.130/762.880 | 852.066/806.912 | 89344/89344 |
| 128 MiB | 356.072/86.016 | 358.478/86.016 | 109504/109504 |
| Scalar 128 MiB | 340.450/88.064 | 343.299/87.040 | 64960/29680 |

The revised scalar case preserves ten compact bindings with P7
enabled. P34 sampling is suppressed by dependent policies and
P38 refuses active P20 scope when needed, so the combined profile
does not demonstrate all optimizations executing simultaneously.
The separate qualified P33 profile passed 96 frames, with 24 -> 19
passes at 90 kB, 24 -> 14 at 128 MiB, and scalar peak 64960 -> 29680
bytes; exact pixels and budget/lease invariants held.

Decision: retain P33 defaults; P34-P38 and P7/P20/P23/P25-P30
remain opt-in. P34 is useful when P7 is explicitly requested, and
P38 is a better experimental predictor than LRU with P18/P19.
No blanket promotion from narrow headless timings. Native DRM,
multi-output, dynamic scene and deadline qualification remain
outstanding.

Reproduce in the existing target tree:
```bash
CARGO_BUILD_JOBS=2 cargo test --locked --release --bin oblivion-one --no-run
# Use the exact executable printed by Cargo and a new log directory.
python3 tools/perf/qualify-render-graph-revisions.py <test-binary> --log-dir /tmp/typhon-p39-release-new
python3 tools/perf/report-render-graph-revisions.py /tmp/typhon-p39-release-new
```

## P40 conditional default promotion and closeout (2026-12-11)

Promote P34 and P38 inside their explicitly requested parent
subsystems, not the standalone experimental parents. The qualified
profile uses physical storage features and a sampling interval of
4 for P7. The existing continuous-measurement guards still override
sampling for dependent policies. P38 defaults on only when P28 and
P18 are requested and P20 is not requested; the original dependency
resolver still certifies the entire parent chain. Explicit 0 (or
interval 1) overrides these preferences, and profile off restores
the previous opt-in defaults. P7 and P28 themselves remain off by
default. P35-P37 and the remaining unqualified policies stay opt-in.

The release P39 measurements justify this conditional promotion:
P34 host p50 -6.4%, p95 -25.5%, same scalar compact pool peak;
P38 exact allocation and eviction counts on 96/96 measured frames
with P18/P19, and lower observed p95. This does not establish a
general frame-latency gain from enabling their parent subsystems.

Startup and cost-default unit tests passed, including absent parents,
explicit overrides, off profile and P20 exclusion. The debug GLES
P34 fixture with qualified profile and both P34 variables unset
observed exactly 22/64 scopes, preserved ten compact bindings,
pixel equality and zero outstanding leases. Explicit interval 1
observed 64/64. The qualified P33 profile without P7 passed its
96-frame correctness test. No release binary was installed or live
compositor restarted. Native DRM validation remains a separate
outstanding integration task. Render graph optimization work closes
here; no further experimental features are promoted.

## Regional causal demand planner

The experimental runtime demand planner is selected with
`TYPHON_EFFECT_DEMAND_PLANNER=legacy|regional`. Unset and unknown values select
`legacy`; values are trimmed and matched without regard to case. Unknown values
emit one warning per process. The default remains `legacy` during
qualification.

`regional` preserves the current causal backdrop semantics. It does not share
or precompute backdrop pixels. The compiled graph and its checkpoint
dependencies remain a conservative topology: a dependency means an earlier
effect may influence some pixels in the consumer's full capture domain. At
runtime, demand starts at final presentation passes and flows backward through
the existing texture sampling-region mapping. A demanded `SceneCapture` then
intersects its actual demanded output region with each earlier effect's output
influence. Empty intersections prune that compiled dependency; non-empty
intersections demand only those pixels from the earlier effect's final pass.
Reverse graph order carries those regions through transitive causal edges.

If regional planning encounters incomplete or unsupported metadata, an unsafe
region mapping, or invalid edge ordering, the entire frame falls back to the
legacy planner. Demand trace records include
`effect_demand_planner=legacy|regional`,
`effect_demand_regional_fallback=true|false`, a stable fallback reason, and
causal edge considered/propagated/pruned counters. These diagnostics establish
which planner ran; they do not establish a performance result.

Set `TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR=off` to isolate exact-graph demand
planning in qualification runs. A comparable native A/B workload is still
required to establish performance.

## Terminal Kawase Composite Fusion (Milestone 2A)

The same-binary control is
`TYPHON_EFFECT_TERMINAL_BLUR_FUSION=off|on`. The current source defaults to
`on`; explicit `off` and unknown values select `off`. Values are trimmed and
case-insensitive. Unknown values warn once per process. Set both alternatives
explicitly during qualification; the historical native qualification status
below does not establish a performance result for the current source.

This is a causal physical-rendering optimization. It keeps each
window's existing scene capture and checkpoint dependencies, and does not
precompute or share backdrop state. For an eligible blur it removes the final
full-resolution Kawase materialization and the local material texture, then
runs that final upsample and the local material chain inside the final
Composite. The Composite remains authoritative for output encoding, alpha
mode, presentation opacity, analytic coverage, visual-group clipping,
blending, framebuffer orientation, and damage scissors.

`EffectDebugKawaseMode::Full` disables terminal fusion for that frame so the
existing full-Kawase diagnostic continues to show the unfused stages. The
legacy terminal shader remains experimental as Composite variant 1. The exact
canonical terminal shader is prewarmed as Composite variant 2. Both are
prewarmed during runtime initialization. The current source defaults to On;
Full-Kawase diagnostics still suppress fusion.

`TYPHON_EFFECT_CANONICAL_BLUR_SEMANTICS=canonical` together with
`TYPHON_EFFECT_TERMINAL_BLUR_FUSION=on` matches canonical staged rendering,
the numerical reference, to within one 8-bit step per channel. The canonical
terminal shader keeps full precision where the staged passes store RGBA16F
twice (Q1 after the final Up2 taps, Q2 after ColorMatrix, Tint, Noise, and
Fragment sanitization). It used to reproduce both round-toward-zero stores in
ALU for exact equality; that made the fused draw slower than the passes it
removes. Diagnostic shaders still insert Q1/Q2 to prove that the stores are the
only difference. Fusion uses the same canonical local coordinates for final Up2
and procedural Noise.

A Liquid Glass composite is fused as well (Composite variant 3): it evaluates
the final Up2 and the material at each refracted position, and its input demand
is the lens reach mapped through the Kawase footprint. It stays within two
8-bit steps of the staged lens, which interpolates upsampled pixels instead.

Headless shader timings, RTX 3060 Ti at P0, driver 620.85.02, 1200x800 output,
median of 60 rounds of 8 draws (`GL_TIME_ELAPSED`), 2026-12-21:

| Work | Before | After |
|---|---:|---:|
| first downsample | 12.5 us | 6.1 us |
| fused terminal composite | 87.0 us | 34.9 us |
| the same tail unfused, for reference | 73 us | - |
| Liquid Glass tail (three passes, now one) | 82.3 us | 44.5 us |

The first downsample and the composites also dropped their sRGB conversion,
an identity since blur mixes in encoded values. These are isolated shader
costs, not a native frame-time result. `legacy + fusion=on` continues to select the experimental
legacy terminal shader. Full-Kawase diagnostics suppress fusion for either
semantics policy.

This milestone qualifies deterministic compiler and headless GLES correctness
only. No native performance claim has been made. The fused upsample work remains
timed as `Composite`; native comparison should compare total Effects GPU time
and frame/fence tails after separate manual qualification.

Before a native comparison, require deterministic compiler, demand-footprint,
shader-coordinate, and real GLES off/on equivalence checks. The synthesized
15-window canonical fixture should report 105 passes and 0 fusions with policy
off, then 75 passes, 15 fusions, and 30 elided passes with policy on. Captures
must remain unchanged. Native qualification must use the same release binary,
hold `TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR=off` and
`TYPHON_EFFECT_DEMAND_PLANNER=legacy` constant, and alternate the same
overlapping 15-Kitty workload between fusion off and on. Verify
`terminal_blur_fusion_policy`, `terminal_blur_fusion_candidates`,
`terminal_blur_fusions`, and `terminal_blur_passes_elided` in the graph trace
before interpreting pass or timing changes. A pass-count reduction alone is
not a native performance result; no native-performance claim is valid without
comparable A/B evidence.

## Canonical blur semantics (Milestone C)

`TYPHON_EFFECT_CANONICAL_BLUR_SEMANTICS=legacy|canonical` selects the
coordinate and offscreen-write semantics for effect rendering. The current
source defaults to `canonical`; unknown and non-UTF8 values select `legacy`
and warn once per process. Values are trimmed and matched without regard to
case. Pin the value explicitly for A/B measurements.

`canonical` uses pixel-center coordinates for the final Dual Kawase upsample
and effect-local pixel-center coordinates for built-in procedural Noise. It
disables `GL_DITHER` only while writing offscreen effect framebuffers, then
restores the prior state. Final-output rendering does not change the DITHER
state. These deterministic coordinates intentionally produce small output
differences from legacy mode.

Canonical semantics can use either staged rendering or exact terminal fusion
when fusion is explicitly enabled. The canonical staged renderer remains the
numerical reference; the canonical terminal shader stays within one 8-bit step
of it. Full-Kawase diagnostics
still suppress terminal fusion. This milestone establishes deterministic
headless correctness; it makes no native performance claim or qualification.

## Precomputed synthesized-window blur

The A/B control is
`TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR=off|on`; `on` is the default. Keep EGL
context priority fixed at `medium` for both runs. Compare the same stacked
15-Kitty workload with Effects timing settings, blur configuration, refresh and
queue policies unchanged. Save exact and precomputed runs separately, and use
an `exact, precomputed, exact, precomputed` order when practical.

Before comparing FPS or tails, verify that the exact run reports policy off and
no shared build, while the precomputed run reports policy on, the expected
synthesized eligible and selected consumer counts, `built=true`, and
`fallback=false`. Require materially fewer timed passes, SceneCapture passes,
Kawase passes, and capture/downsample/upsample pixels. A 15-window frame near
the old 105-pass shape means the experiment did not reduce the intended work;
stop and diagnose it before interpreting performance.

For every benchmark window require `dropped_spans=0` and a stable,
non-saturated GPU-query pool. Record Effects total median/p95/p99/max,
maximum-pass median/p95/p99/max, rates of passes at least 3 ms and frames at
least 8 ms, render-fence signal latency percentiles, host GL/query stalls,
checkpoint-cache hit and zero-copy counts, and the pass kinds responsible for
GPU spikes above 3 ms. Keep client backdrop effects exact during this test.
The shared plan excludes windows whose capture depends on an earlier effect or
whose sampled area intersects an intervening draw. Include overlapping windows
in correctness runs to check the exact fallback. For performance, include a
workload with independent, non-overlapping windows so the shared path is used.

## Deterministic gates

Run from the Typhon checkout with Cargo artifacts directed to the stable Aether
target directory:

```bash
export CARGO_TARGET_DIR=/mnt/Aether/Desktop/GitHub/Typhon-target
export CARGO_HOME=/mnt/Aether/Desktop/GitHub/Cargo-home
printf 'CARGO_TARGET_DIR=%s\nCARGO_HOME=%s\n' "$CARGO_TARGET_DIR" "$CARGO_HOME"
case "$(realpath -m "$CARGO_TARGET_DIR")" in /mnt/Aether/Desktop/GitHub/*) ;; *) exit 2 ;; esac
case "$(realpath -m "$CARGO_HOME")" in /mnt/Aether/Desktop/GitHub/*) ;; *) exit 2 ;; esac
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked effects
cargo test --locked egl_renderer
cargo test --locked native_output
cargo test --locked
bin/qualify-presentation --dry-run
```

The Surface/VisualGroup effect-surface prerequisite is included in this
deterministic closure. The four direct regressions cover production public and
trusted resolution, exact Surface versus complete VisualGroup composition
ranges, child scene order independent of effect identifiers, and overlapping
child blur checkpoint dependencies including the lower child content.

Material Program tests also pin the boundary between the complete trusted
registry and its global-material subset. They cover qualification, strict
catalog serialization and response sizing, requested/effective fallback over
registry generations, manifest defaults in a resolved semantic blur instance,
backend-derived rendering availability, and generic Direct Scanout behavior
for visible and absent effect assignments. These are deterministic regression
tests, not additional hardware qualification.

Fresh final results for the 2026-09-09 effect-surface verification are:
`effects` 132 passed (90 library plus 42 main-target tests), `egl_renderer`
153 passed, `native_output` 1175 passed, and the full serial suite 3755
passed with 5 ignored and 40 filtered across 31 suites. Formatting, locked
all-target compilation, and strict all-target Clippy passed. An intermediate
isolated `native_output` attempt reproduced a timing-sensitive failure; its
final isolated rerun passed 1175/1175, and the fresh serial suite also passed.
The dry-run enumerated all 18 phases.

The current dry-run enumerates 18 labeled combinations across Direct Scanout
policies `off`/`auto`, triple buffering, and cursor scheduling. It starts no
compositor and measures no GPU or presentation timing.

## Checkpoint capture path policy

Checkpoint-dependent Replay `SceneCapture` prefers framebuffer shader-copy
when the current output is sampleable. The execution planner uses framebuffer
blit as the capability fallback when no sampleable output texture is available.
This is limited to the eligible checkpoint Replay case and does not widen
shader-copy to ordinary Replay captures, lifecycle backdrop captures,
framebuffer debug capture mode, `SurfaceCapture`, or other direct framebuffer
captures.

`TYPHON_EFFECT_DEBUG_CHECKPOINT_CAPTURE_PATH=blit` forces diagnostic framebuffer
blit. `TYPHON_EFFECT_DEBUG_CHECKPOINT_CAPTURE_PATH=shader-copy` explicitly
requests the preferred shader-copy path and retains the no-sampleable-output
fallback. When unset, the parser selects the same shader-copy preference. An
invalid value emits the existing bounded warning and uses that production
default. These choices are capability-based and do not inspect GPU vendor.

The direct checkpoint-path comparison was qualified on an NVIDIA RTX 3060 Ti
at `1920x1080@165 Hz` using Replay Attribution v2. The measurements are
qualification evidence, not CI thresholds:

| Measurement | Framebuffer blit | Shader-copy |
| --- | ---: | ---: |
| p50 per pass | 40.96 us | 12.29 us |
| p99 per pass | 806.83 us | 327.54 us |
| total GPU time | 310.75 ms | 126.01 ms |
| weighted ns/pixel | 0.2423 | 0.0742 |

The shader-copy session processed more total checkpoint pixels while using
substantially less measured GPU time. With checkpoint blit removed, the
remaining heavy frames were dominated by large Replay work, Kawase, and
Composite.

## Repaint provenance trace

With `TYPHON_EFFECT_EXEC_TRACE=1`, each rendered frame emits one bounded
`event=effect_repaint_provenance` record keyed by `frame_id`. It snapshots the
sequential pipeline stages: input damage authority, resolved scene damage,
effect graph merged damage, the initial repaint plan, and the final repaint
plan after effect execution resolution. Damage kinds use `none`, `empty`,
`rects`, and `full`; an unrepresentable pixel total uses the existing
`u64::MAX` telemetry sentinel.

`first_full_stage` names the first of those observed stages whose
representation is full-output. It describes where full-output first appears
in this pipeline and does not establish the ultimate source of the underlying
damage. `promoted_to_full` records whether the initial plan was non-full and
the final plan was full.

Join this record with `effect_demand_plan_begin` and `effect_demand_plan_end`
using `frame_id` for the existing detailed demand and repair evidence. Join with
`effect_gpu_timing` by `frame_id` as well; GPU timing results are asynchronous
and retain the source frame identifier. The provenance event does not duplicate
demand-plan metrics or add GPU queries.

### Effect execution resolution provenance

With `TYPHON_EFFECT_EXEC_TRACE=1`, each resolved EffectGraph frame adds one
bounded `event=effect_execution_resolution` line keyed by `frame_id`. `outcome`
distinguishes `initial_full`, `converged`, `demand_conservative`,
`repaint_policy_full`, and `iteration_exhausted`. A conservative demand includes
`demand_conservative_cause`; graph metadata failures include the first failed
`graph_metadata_issue` and the relevant instance, dependency, pass, or texture
IDs. The event records the fixed-point iteration count and constant-size repair
summaries for the initial repair and the last meaningful iteration. It does not
emit per-iteration lines or rectangle lists.

`FullRepaintReason::EffectExecutionConservative` remains the coarse repaint
reason for demand conservatism and iteration exhaustion. The new event records
their underlying diagnostic cause without changing the repaint reason or
resolution policy. Its repair pixel totals use the same output-damage pixel
authority as the existing provenance trace.

### Damage complexity shadow policy

The same record includes a diagnostic-only Damage Complexity Shadow Policy for
the initial planner's pre-fallback repair candidate. It applies only when the
current planner reason is `too_many_rectangles` and the candidate has more than
eight rectangles. Its reference algorithm is:

```text
more than 8 rects
    ↓
bbox area <= actual area × 2?
    YES → simulate one bbox rectangle
    NO  → simulate retaining the original rectangles
    ↓
apply Typhon's existing 75% output-area threshold
```

The record preserves original, bbox, and selected-candidate counts and pixel
totals, along with the bbox coordinates, acceptance flag, outcome, and
`damage_complexity_would_avoid_full`. A value of
`damage_complexity_would_avoid_full=1` means the reference complexity rule
would avoid the rectangle-count-triggered Full fallback while still applying
Typhon's 75% area threshold. It is an area-based counterfactual, not a measured
performance improvement. In particular, `partial_many_rects` means the
simulation keeps the original multi-rectangle region; it does not establish
that rendering an arbitrary number of rectangles is faster.

### Partial repaint complexity experiment

The native A/B switch now defaults to `adaptive-experimental`; `legacy`
keeps the original rectangle-count-first fallback behavior. Full live A/B
qualification is still pending. Select the older structured policy with:

```bash
TYPHON_PARTIAL_REPAINT_COMPLEXITY_POLICY=structured-experimental
```

The renderer resolves this setting once per process. Accepted values are
`legacy`, `structured-experimental`, `clustered-experimental`, and
`adaptive-experimental` (alias `adaptive`); an unknown or non-Unicode value
emits one startup warning and selects `legacy`.

The structured policy uses the following decision order, after non-candidate
repaint prerequisites have passed:

```text
OutputDamage::Full or unrepresentable required pixel arithmetic → Full
original area >=75% of output → Full / DamageAreaThreshold
<=8 rects → Partial using the original region
>128 rects → conservative Full / TooManyRectangles
9..128 rects → use one bbox only if bbox_pixels <= original_pixels × 2
                and bbox area is strictly below 75% of output
otherwise → Partial using the original structured region
```

The 8-rectangle limit, 75% threshold, and downstream 128-piece scene replay
bound remain unchanged. Scene replay still falls back to full-output work if
normalization exceeds 128 pieces. The native frame event reports
`partial_repaint_complexity_policy`, `partial_repaint_complexity_action`, and
`scene_replay_work_overflow_fallbacks`. The provenance record reports the
selected policy and action separately from the existing `damage_complexity_*`
reference-policy simulation. None of these diagnostics imply a performance
improvement; only matched native sessions can qualify that trade-off.

For semantic qualification, use `capture_mode=replay` and `kawase_mode=partial`
with execution trace and GPU timing enabled. For performance comparison,
disable execution trace and compare matched `legacy` and
`structured-experimental` sessions with the same GPU timing, compositor
settings, display mode, and workload.

## GLES effect GPU timing

GPU effect timing is a separate opt-in instrumentation capability. Enable it
for a renderer process with:

```bash
TYPHON_EFFECT_GPU_TIMING=1
```

The default is disabled. When disabled, Typhon allocates no timer-query
objects, issues no timestamp commands, polls no query results, and emits no
GPU-timing diagnostics. When explicitly requested, timing is active only on a
live context with a confirmed timestamp-query path: GLES
`GL_EXT_disjoint_timer_query` (including the NVIDIA GLES path), or a valid
desktop core/`GL_ARB_timer_query` path with non-zero timestamp counter bits.
Unsupported contexts emit one stable `event=effect_gpu_timing_unsupported`
diagnostic and continue rendering normally; this does not trigger effect
fallback, repaint, or renderer shutdown.

Results are asynchronous. Typhon polls old pending end queries at a renderer
frame boundary, stops at the first unavailable FIFO query, and reads the start
and end timestamps only after that end query reports
`QUERY_RESULT_AVAILABLE`. Collection is capped at 64 resolved spans per
boundary. A result retains the source effect-execution `frame_id`, which may be
older than the frame in which the record is logged, and a monotonic `scope`
that distinguishes multiple graph executions associated with one frame.

When a graph-total query resolves, one aggregate record is emitted for that
scope. `scope_role` distinguishes `effect_graph` from `precomputed_build` when
one frame has both. For precomputed-window-blur qualification, group by
`frame_id` and add the `total_ns` values from both roles before comparing a
frame; the `precomputed_build` scope includes the direct scene-prefix
capture/replay and all four Kawase draws. Do not treat the two scope records as
separate frames. Frame-shared pass timing uses `instance_id=0` in timing
metadata only; zero is not an ordinary `EffectInstanceId`. Durations are
integer nanoseconds. The `*_pixels` fields are bounded
effect-space demanded-region areas, not literal fragment counts and not
allocated texture area; scaled pyramid passes therefore do not report their
physical target-FBO fragment count:

```text
typhon effect: event=effect_gpu_timing frame_id=<u64|unknown> scope=<u64> scope_role=<effect_graph|precomputed_build> total_ns=<u64> capture_ns=<u64> normalize_ns=<u64> blur_downsample_ns=<u64> blur_upsample_ns=<u64> fragment_ns=<u64> blend_ns=<u64> mask_ns=<u64> composite_ns=<u64> postprocess_ns=<u64> timed_passes=<usize> dropped_passes=<usize> capture_pixels=<u64> normalize_pixels=<u64> blur_downsample_pixels=<u64> blur_upsample_pixels=<u64> fragment_pixels=<u64> blend_pixels=<u64> mask_pixels=<u64> composite_pixels=<u64> postprocess_pixels=<u64> query_pool_capacity=<usize> query_pool_high_water=<usize> dropped_spans=<usize> disjoint_invalidated_spans=<usize>
```

`capture_ns` and `capture_pixels` combine `SceneCapture` and `SurfaceCapture`;
`postprocess_*` maps `OutputPostProcess`. The other duration/pixel fields map
to their corresponding `RenderPassKind` categories. `timed_passes` counts
valid pass samples included in the aggregate. `dropped_passes` counts pass
spans that could not be published, including pool exhaustion and invalid
timestamp data. `query_pool_capacity` and `query_pool_high_water` are query
object counts. `dropped_spans` and `disjoint_invalidated_spans` are bounded
cumulative diagnostics for the profiler lifetime.

The capture attribution fields append the following integer values to the same
one-line record:

```text
scene_capture_ns surface_capture_ns
replay_capture_ns framebuffer_capture_ns framebuffer_blit_capture_ns framebuffer_shader_copy_capture_ns checkpoint_capture_ns
scene_capture_passes surface_capture_passes replay_capture_passes framebuffer_capture_passes framebuffer_blit_capture_passes framebuffer_shader_copy_capture_passes checkpoint_capture_passes
scene_capture_pixels surface_capture_pixels replay_capture_pixels framebuffer_capture_pixels framebuffer_blit_capture_pixels framebuffer_shader_copy_capture_pixels checkpoint_capture_pixels
capture_execution_summary_available
capture_execution_pixels scene_capture_execution_pixels surface_capture_execution_pixels replay_capture_execution_pixels framebuffer_capture_execution_pixels framebuffer_shader_copy_capture_execution_pixels checkpoint_capture_execution_pixels
replay_capture_execution_passes framebuffer_capture_execution_passes checkpoint_capture_execution_passes
replay_capture_commands checkpoint_dependency_edges
max_capture_pass_ns max_capture_pass_id max_capture_instance_id max_capture_kind max_capture_mode max_capture_pixels max_capture_checkpoint_count
pass_timed_ns graph_unattributed_ns max_effect_pass_ns max_effect_pass_id max_effect_instance_id max_effect_kind max_effect_capture_mode
max_effect_pixels max_effect_damage_rects max_effect_damage_bbox_pixels max_effect_target_width max_effect_target_height
graph_gap_attribution_available max_graph_gap_ns max_graph_gap_position
max_graph_gap_after_pass_id max_graph_gap_after_instance_id max_graph_gap_after_kind max_graph_gap_after_capture_mode max_graph_gap_after_checkpoint_count
max_graph_gap_before_pass_id max_graph_gap_before_instance_id max_graph_gap_before_kind max_graph_gap_before_capture_mode max_graph_gap_before_checkpoint_count
```

`capture_pixels` and its SceneCapture/SurfaceCapture and replay/framebuffer/
checkpoint splits retain the legacy unit: bounded effect-space demanded-region
area. `capture_execution_pixels` is a separate physical-work unit: the sum of
the pixels in the materialized capture rectangles actually executed. Direct
framebuffer capture uses its full target-texture domain; replay capture uses
the existing materialization rectangles. The mode-specific execution pixel
fields use the same physical unit. `capture_execution_summary_available=0`
means execution metadata was unavailable, such as after an effect execution
error; the execution fields are then zero.

`replay_capture_ns` and `framebuffer_capture_ns` are the existing capture pass
timestamp spans classified by the actual executor mode. `framebuffer_capture_ns`
is the aggregate framebuffer-backed capture category; its
`framebuffer_blit_capture_*` and `framebuffer_shader_copy_capture_*` fields are
the path-specific duration, pass-count, and pixel splits. The
`framebuffer_shader_copy_capture_execution_pixels` field is the corresponding
physical execution-pixel split already carried by the execution summary.
`checkpoint_capture_ns`
is the subset whose pass has one or more `checkpoint_dependencies`, regardless
of capture mode. The corresponding `*_capture_passes` and `*_capture_pixels`
fields count and sum only valid resolved GPU spans. The
`*_capture_execution_passes` fields count successful physical capture passes
in the scope-owned execution summary. `replay_capture_commands` is the number
of command indices submitted to `draw_capture_commands_for_regions`; direct
framebuffer captures contribute zero. `checkpoint_dependency_edges` is the
sum of the dependency-list lengths for physically executed capture passes.

`max_capture_*` describes the single slowest valid timed capture pass in the
scope. Its stable kind values are `scene` and `surface`, and its mode values
are `replay`, `framebuffer_blit`, and `framebuffer_shader_copy`; scopes without a valid capture pass emit
`none` and zero values. All capture mode and checkpoint metadata is derived at
the executor pass-timing call site from `is_direct_framebuffer_capture` and
`checkpoint_dependencies`, then carried by the existing timestamp span.

Replay Capture Attribution v2 appends bounded structural and host-side fields
to the same line. The units are counts unless a field ends in `_ns`, which is
integer nanoseconds:

```text
replay_capture_materialization_rects replay_capture_execution_regions replay_capture_disjoint_overflows
replay_capture_command_region_pairs replay_capture_scene_scan_pairs
replay_capture_planner_commands_visited replay_capture_planner_commands_drawable
replay_capture_commands_executed replay_capture_draw_calls
replay_capture_host_cpu_ns replay_capture_selection_cpu_ns replay_capture_visibility_cpu_ns replay_capture_draw_submit_cpu_ns
max_capture_execution_pixels max_capture_materialization_rects max_capture_execution_regions max_capture_disjoint_overflow
max_capture_replay_commands max_capture_command_region_pairs max_capture_scene_commands max_capture_scene_scan_pairs
max_capture_planner_commands_visited max_capture_planner_commands_drawable max_capture_commands_executed max_capture_draw_calls
max_capture_host_cpu_ns max_capture_selection_cpu_ns max_capture_visibility_cpu_ns max_capture_draw_submit_cpu_ns
max_capture_replay_detail_available
```

`replay_capture_commands` retains its legacy meaning: the number of candidate
command indices selected once for each Replay capture pass. It is not a region
multiplier. `replay_capture_command_region_pairs` is the actual accumulated
number of candidate-command visibility evaluations returned by
`plan_capture_visibility()` across all post-canonicalization execution
regions. It can differ from `replay_capture_commands * execution_regions` when
indices are malformed or future filtering changes the work.

`replay_capture_scene_scan_pairs` retains the legacy full-vector scan baseline:
`scene_commands_total * execution_regions`. It is preserved for comparisons
with older logs and is not the number of full-scene iterations on the
region-native path. `max_capture_scene_commands` is the total scene command
count observed by the max pass, so native analysis can compare it with
`max_capture_scene_scan_pairs`. `*_planner_commands_*` come from the visibility
planner, while `*_commands_executed` and `*_draw_calls` come from the renderer
draw counters; occluded, outside-damage, and unavailable commands are not
counted as executed draws.

`replay_capture_materialization_rects` counts incoming Replay materialization
rectangles. `replay_capture_execution_regions` counts the actual rectangles
iterated after the existing bounded disjointification. A value of one for
`replay_capture_disjoint_overflows` means that bounded disjointification
overflowed and execution used its existing conservative bounding rectangle;
the fallback behavior itself is unchanged. The corresponding
`max_capture_*` fields are copied from the exact valid timed pass that became
the longest capture span. Framebuffer-blit max passes emit stable zero Replay
fields and do not fabricate Replay detail. `max_capture_replay_detail_available=1`
means the max capture pass was Replay and its exact `ReplayCaptureExecutionDetail`
was attached; `0` means the max pass was framebuffer capture or Replay detail was
unavailable. The existing zero-valued max Replay fields remain for compatibility
when the availability bit is zero.

`replay_capture_host_cpu_ns` measures the whole Replay capture path while GPU
effect profiling is active. It includes fixed setup such as materialization,
render-target binding, clear/scissor/uniform setup, region canonicalization,
resource restoration, and any host time spent inside GL/driver calls.
`replay_capture_selection_cpu_ns` covers CaptureLayer/VisualGroup metadata and
`indices_for_capture()`. `replay_capture_visibility_cpu_ns` sums
`plan_capture_visibility()` across actual regions. `replay_capture_draw_submit_cpu_ns`
covers the existing visibility-driven draw submission after planning,
including GL/driver calls. These clocks are not read when effect GPU profiling
is disabled, so the CPU fields remain zero/unavailable outside the active
profiler gate.

Capture timing includes any GPU idle or ordering dependency that occurs between
the existing begin-pass and end-pass timestamp commands. In particular,
`framebuffer_capture_ns` is not a pure memory-copy bandwidth measurement: a
framebuffer blit may include GL dependency, resolve, and cache-ordering costs
required by the command stream.

The same interpretation applies to `replay_capture_ns`: it is the existing GPU
timestamp interval around Replay capture execution, not necessarily pure shader
execution time. It may include GPU idle or ordering/dependency waits while the
host is still constructing or submitting Replay commands. Host CPU phase fields
are provided specifically to distinguish that ambiguity; they do not prewarm,
synchronize, or otherwise alter client textures or capture policy.

The active profiler preallocates a fixed pool of 4,608 query objects (2,304
timestamp-pair slots) when only `TYPHON_EFFECT_GPU_TIMING=1` is enabled. Its
expected two-scope peak is 2,048 spans: one graph total plus 128 instances
times six built-in blur pass spans and one Composite Scene Replay span, plus
at most 127 Checkpoint Scene Replay spans per scope. The remaining 256 slots
are a bounded backlog reserve. With stall diagnostics also enabled, the pool
is 5,120 query objects (2,560 timestamp-pair slots): the same 2,048 base
spans, up to 256 checkpoint command spans for two scopes, and the same 256
slot backlog reserve. Pool exhaustion drops only timing spans; it never
changes effect execution or rendering. No query is allocated in the
per-pass path.

### Composite Scene Replay Attribution v1

Composite Scene Replay Attribution measures only the ordinary scene replay
immediately associated with `reason=composite_advance` for a
`RenderPassKind::Composite` pass. A replay span is eligible only when a GPU
graph timing scope exists, `draw_end > scene_cursor`, the authoritative
`SceneReplayWorkState::active_work()` region is non-empty, and capture is not in
progress. Empty command ranges, empty active work, `OutputPostProcess`,
`checkpoint_dependency`, `framebuffer_capture`, `final_scene_replay`, and
capture-in-progress paths are not measured by this span.

The aggregate fields appended to the same `event=effect_gpu_timing` line are:

```text
composite_scene_replay_timing_available
composite_scene_replay_expected_spans composite_scene_replay_resolved_spans
composite_scene_replay_gpu_ns composite_scene_replay_host_cpu_ns
composite_scene_replay_scene_scan_pairs
composite_scene_replay_commands_executed
composite_scene_replay_draw_calls composite_scene_replay_texture_binds
```

The bounded max fields are:

```text
max_composite_scene_replay_gpu_ns
max_composite_scene_replay_pass_id max_composite_scene_replay_instance_id
max_composite_scene_replay_command_start max_composite_scene_replay_command_end
max_composite_scene_replay_command_count
max_composite_scene_replay_scene_commands
max_composite_scene_replay_active_work_rects
max_composite_scene_replay_active_work_pixels
max_composite_scene_replay_command_region_pairs
max_composite_scene_replay_scene_scan_pairs
max_composite_scene_replay_pending_checkpoints
max_composite_scene_replay_host_cpu_ns
max_composite_scene_replay_commands_considered
max_composite_scene_replay_commands_executed
max_composite_scene_replay_draw_calls
max_composite_scene_replay_texture_binds
max_composite_scene_replay_scene_vbo_uploads
max_composite_scene_replay_scene_vbo_upload_bytes
```

`command_start`, `command_end`, and `command_count` describe the logical
command range supplied to the scene replay. In particular,
`command_count = command_end - command_start` is not a count of physical
draws. `scene_commands_total` is the complete scene command-vector population.
`composite_scene_replay_scene_scan_pairs` retains the legacy baseline
`scene_commands_total * active_work_rects` for comparisons with older logs. It
must not be read as current full-vector work or as executed draws. Actual
region-native planning work is reported separately by the `effect_scene_replay_*`
fields below.

`command_region_pairs` describes the logical command range multiplied by the
active work-rectangle count. `active_work_rects`, `active_work_pixels`, and
`pending_checkpoint_requirements` are copied from the same normalized
`SceneReplayWorkState` region used by `draw_effect_scene_range()`; they are not
reconstructed by the profiler. `commands_considered`, `commands_executed`,
`draw_calls`, `texture_binds`, `scene_vbo_uploads`, and
`scene_vbo_upload_bytes` are physical execution counters derived from the
existing `GlesSceneFrameStats` counters. The profiler does not add duplicate
counting to the GL rendering loop.

`composite_scene_replay_gpu_ns` is the saturating sum of valid GPU timestamp
spans. `composite_scene_replay_host_cpu_ns` is the saturating sum of host time
around only `draw_effect_scene_range()`, with the required frame-stat snapshots
outside the draw boundary. Host CPU time is measured only after the replay span
is successfully allocated, and no host clock or profiler-only stats snapshot is
taken when GPU timing is disabled. The GPU END timestamp is issued immediately
after the draw returns and before execution-detail construction, so detail
building, aggregation, trace formatting, validation, and scene-validity updates
are outside the replay GPU interval.

CPU and GPU durations are independent measurements. CPU command submission and
GPU execution may overlap; the two durations must not be added together as a
decomposition of wall-clock frame time.

Availability is graph-scoped and complete only when every eligible replay span
has a valid timestamp result and exact execution detail. A graph with no
eligible replay reports `composite_scene_replay_timing_available=1` with
`expected_spans=0`, `resolved_spans=0`, and zero replay totals/max fields. Pool
exhaustion increments the expected count but leaves the span unresolved and
sets availability to zero. An invalid timestamp or missing execution detail
also sets availability to zero. Partial raw values may remain visible for
diagnostics, but native qualification must filter on availability before using
the attribution as complete evidence. The max replay record is selected with
strict `>` duration comparison, so equal-duration spans keep the first
resolved physical winner and all static/execution metadata comes from that
same span.

Each eligible replay costs one additional timestamp pair from the shared
base pool. The compile-time capacity equation is
`2 * (1 + 128 * (6 + 1) + 127) = 2,048` expected spans, plus a fixed 256-span
backlog reserve. The 127 Checkpoint Scene Replay bound follows from the graph
and executor invariants: capture passes for one effect instance share the
instance's capture anchor and checkpoint dependencies; `scene_cursor` only
advances, so repeated captures at the same position cannot issue another
physical replay; and the first ordered instance cannot depend on an earlier
effect checkpoint. The capacity test fills two scopes with every category in
this equation, including 127 checkpoint replays each, and verifies that the
reserve remains free and no timing span is dropped. Stall-diagnostic command
capacity is added only in the diagnostic configuration, preserving the full
base backlog reserve. The pool stays fixed and preallocated; there is no
frame-critical dynamic query allocation.

Composite Scene Replay spans have their own timing purpose and never enter
effect-pass category durations, `timed_passes`, `max_effect_*`,
`max_capture_*`, `TimedPassBoundary`, or `record_pass_interval()`. Consequently
`pass_timed_ns`, `graph_unattributed_ns`, and existing Graph Gap Attribution
retain their prior meanings. In particular, the graph gap remains the largest
space between existing individually timed effect-pass boundaries; replay timing
is compared with that remainder and does not subtract from or redefine it.

### Checkpoint Scene Replay Attribution

Checkpoint Scene Replay measures only the ordinary scene range draw performed
for `scene_advance_reason=checkpoint_dependency` immediately before a
checkpoint-dependent `SceneCapture` or `SurfaceCapture`. It is eligible only
when a graph timing scope exists, the capture has checkpoint dependencies,
`draw_end > scene_cursor`, active work is non-empty, and capture is not in
progress. The span starts immediately before the existing
`draw_effect_scene_range()` call and ends immediately after it. Texture
preparation, checkpoint allocation, the capture pass, cache updates, later
effect passes, and tracing are outside the span. If no physical scene range
draw occurs, no checkpoint replay span is allocated.

Each resolved maximum record names its owning capture pass and instance, pass
kind (`scene` or `surface`), checkpoint dependency count, scene command range,
active work, region and scan pairs, pending checkpoint requirements, and the
same host and frame-stat deltas used by Composite Scene Replay. Its complete
metadata comes from one physical replay span. Equal GPU durations keep the
first resolved physical span.

The appended aggregate fields are:

```text
checkpoint_scene_replay_timing_available
checkpoint_scene_replay_expected_spans checkpoint_scene_replay_resolved_spans
checkpoint_scene_replay_gpu_ns checkpoint_scene_replay_host_cpu_ns
checkpoint_scene_replay_scene_scan_pairs
checkpoint_scene_replay_commands_executed checkpoint_scene_replay_draw_calls
checkpoint_scene_replay_texture_binds
```

The `max_checkpoint_scene_replay_*` fields include the owner pass ID, instance
ID, kind, checkpoint count, command range and count, scene command population,
active work, command-region and scan pairs, pending checkpoint count, host
time, considered and executed commands, draw calls, texture binds, and scene
VBO upload counts and bytes.

Checkpoint Scene Replay is a separate timing purpose, not an effect pass. It
never contributes to `durations_ns`, pass categories, `timed_passes`,
`max_effect_*`, `max_capture_*`, `TimedPassBoundary`, or
`record_pass_interval()`. The pre-existing `pass_timed_ns`,
`graph_unattributed_ns = total_ns - pass_timed_ns`, and Graph Gap Attribution
retain their historical meanings. Graph gaps continue to describe the largest
interval between the existing effect-pass timestamp boundaries; replay spans
do not add boundaries.

The new residual fields are available only when both Composite and Checkpoint
Scene Replay summaries have complete span coverage and execution detail, and
the scope has no dropped or invalid effect-pass spans (`dropped_passes=0`):

```text
graph_residual_attribution_available
scene_replay_attributed_ns
graph_residual_unattributed_ns
```

When available, `scene_replay_attributed_ns` is the saturating sum of the two
replay GPU totals, and `graph_residual_unattributed_ns` is
`total_ns.saturating_sub(pass_timed_ns).saturating_sub(scene_replay_attributed_ns)`.
When either replay summary is incomplete or normal pass timing is incomplete,
availability is zero and both residual values are zero; the independent replay
totals remain diagnostic partial values. The subtraction is valid because both
replay classes time only their ordinary scene draw, each ends before its owning
effect pass begins, the
checkpoint advance and Composite advance execute in separate ordered blocks,
and the monotonic scene cursor prevents the same range from being replayed
twice. Host CPU time is not part of this GPU-time subtraction.

Timestamp queries remain asynchronous: no query-result read, fence, flush,
finish, or readback is added for this measurement. Per-span allocation,
timestamp, or execution-detail failures make only that replay summary
unavailable and do not count as dropped effect passes. As in the existing
profiler, a device-level `GL_EXT_disjoint_timer_query` event invalidates all
outstanding timestamp evidence because the GPU clock interval itself is
unreliable; that global condition is distinct from a failed Checkpoint replay
span. GPU timestamps are diagnostic attribution and do not by themselves
identify a rendering root cause or establish physical qualification.

### Checkpoint replay command attribution

Per-command checkpoint replay attribution is a subordinate diagnostic layer
inside the existing Checkpoint Scene Replay span. It is enabled only when both
environment variables are exactly `1`:

```bash
TYPHON_EFFECT_GPU_TIMING=1
TYPHON_EFFECT_GPU_STALL_DIAGNOSTICS=1
```

GPU timing alone retains the existing 4,608-query pool and does not build a
surface diagnostic snapshot, take per-command host timings, or issue command
timestamp queries. With stall diagnostics enabled, a graph scope reserves the
whole `SceneReplayWork.command_count` upper bound before each eligible
Checkpoint Dependency replay. The per-scope command budget is
`MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE = 128`; this is a
diagnostic policy cap, not a bound on the renderer's physical scene command
count. If a whole replay does not fit, no command spans start for that replay
and command attribution for the entire scope becomes unavailable. If any
later replay, span allocation, metadata, or timestamp fails, earlier buffered
command measurements are also withheld. Command attribution is complete or
unavailable; a prefix of commands is never reported as complete evidence.

Each span encloses one physically executed `EglDrawCommand`, including its
texture bind, filtering, presentation opacity, effective scissor changes, and
all of its draw calls. Multiple clips still produce one command span. Rejected
commands, commands outside active work, and commands without their required
resource produce no span. A physically dispatched `LifecycleOverlay` is timed
as one command across its clips. The emitted
`event=checkpoint_replay_command_gpu_timing` records and the
`max_checkpoint_replay_command_*` fields identify the same physical command;
all max fields are copied from one exact winner. Equal command GPU durations
keep the first resolved command. Per-command host fields separate the command
work between query submissions from the host time spent submitting the query
timestamps.

The aggregate fields report whether command timing is enabled and complete,
the reserved diagnostic budget, expected and resolved physical command spans,
their GPU and host sums, and the checked parent-minus-children residual. The
command spans have a separate timing purpose. They are not effect passes and
never increment `timed_passes`, pass categories, or graph-gap boundaries.
Their GPU durations are already contained in
`checkpoint_scene_replay_gpu_ns`; do not subtract the command sum from
`scene_replay_attributed_ns` or `graph_residual_unattributed_ns` again. If the
command sum exceeds the complete parent replay duration, command attribution
may remain complete but its command residual is unavailable.

Surface command identity is copied once from the same frozen
`EglSceneDrawRequest` frame snapshot that produced the renderer's commands.
It includes the exact `surface_id`, `generation`, `commit_sequence`,
`buffer_id`, source, buffer dimensions, backend, and available DMA-BUF format
and plane metadata. The renderer resource view separately reports installed
resource backing and the DMA-BUF key buffer ID; a mismatch is printed as a
mismatch rather than rewriting either identity. Raw GL handles, EGLImage
pointers, and file descriptors are not exposed. The optional
`resource_shm_synced_commit` field is the renderer's SHM upload baseline; it is
not acquire-fence provenance. `SurfaceResourceSyncState` describes damage and
resource-sync authority, not explicit acquire-fence provenance. A
`buffer_source=dmabuf` value alone does not prove implicit synchronization, and
this telemetry makes no explicit-versus-implicit-sync claim.

Command timestamps use the existing asynchronous GL timestamp query path.
Collection waits only for query availability at the normal poll boundary;
command attribution adds no finish, flush, fence, readback, or CPU wait. The
command timing remains diagnostic evidence and does not change drawing,
clipping, command order, checkpoint behavior, or scheduling.

### Pass-level tail attribution and graph coverage

The same one-line record appends `pass_timed_ns` and
`graph_unattributed_ns`, plus a single `max_effect_*` attribution:

```text
pass_timed_ns graph_unattributed_ns
max_effect_pass_ns max_effect_pass_id max_effect_instance_id max_effect_kind max_effect_capture_mode
max_effect_pixels max_effect_damage_rects max_effect_damage_bbox_pixels max_effect_target_width max_effect_target_height
```

`max_effect_*` identifies the longest valid individually timed pass of any
kind in that graph scope. Its stable `max_effect_kind` values are `scene`,
`surface`, `normalize`, `kawase_down`, `kawase_up`, `fragment`, `blend`,
`mask`, `composite`, and `postprocess`. Its capture mode is `replay`,
`framebuffer_blit`, or `framebuffer_shader_copy` only when that winning pass is
a capture with valid capture metadata; otherwise it is `none`. If the scope has
no valid timed pass, its max-effect values are zero and both kind and mode are
`none`. `max_capture_*` remains an independent selection of the longest valid
capture pass, including its existing Replay Attribution v2 detail. Both max
records can identify the same physical pass when that capture is also the
longest pass overall.

`max_effect_pixels` retains the existing unit of effect-space demanded-region
area. It does not imply physical fragments or target allocation size. The
target width and height come from the pass's planned output `GraphTexturePlan`;
passes without an output target report zero dimensions. `max_effect_damage_rects`
counts the exact execution damage rectangles supplied to the pass (bounded by
the existing 128-rectangle region policy) and describes damage shape, not draw
calls. Replay and specialized capture paths can have different physical draw
semantics. `max_effect_damage_bbox_pixels` is the area of the bounding
rectangle around that same execution damage; empty damage
reports zero. These values let native analysis compare demanded effect-space
pixels, physical target dimensions, and fragmented or sparse damage shape
without conflating their units.

`pass_timed_ns` is the saturating sum of the valid resolved pass-category
durations: capture, normalize, Kawase downsample, Kawase upsample, fragment,
blend, mask, composite, and postprocess. `graph_unattributed_ns` is
`total_ns.saturating_sub(pass_timed_ns)`. It is only the graph-total remainder
outside valid individually timed pass spans. It may include GPU work or idle
time associated with resource realization, state/setup, scene reconstruction
outside pass spans, driver scheduling gaps, CPU submission gaps between GPU
timestamp commands, or other currently untimed graph work. It does not by
itself identify resource allocation, driver overhead, or CPU overhead.

Graph Gap Attribution reuses the absolute start and end timestamps from those
existing graph and pass query pairs. `graph_gap_attribution_available=1` means
the graph has a valid TOTAL interval and at least one valid timed pass, every
expected timed pass resolved without a drop, pass intervals are ordered, and
the first and last pass intervals lie inside TOTAL. Otherwise attribution is
unavailable and `max_graph_gap_ns=0`,
`max_graph_gap_position=none`, and all boundary fields use stable zero/`none`
values. `max_graph_gap_ns` is the largest single contiguous timestamp interval
outside the valid individually timed pass spans when attribution is available;
its position is `pre` (TOTAL START to first pass START), `inter` (one pass END
to the next pass START), or `post` (last pass END to TOTAL END). Equal gaps keep
the earliest physical interval in graph order.

The `max_graph_gap_after_*` and `max_graph_gap_before_*` fields identify the
timed pass boundaries adjacent to the selected interval. A `pre` interval has
no `after` pass, and a `post` interval has no `before` pass. Boundary identity
includes pass and instance IDs, stable pass kind, capture mode, and capture
checkpoint count. These fields describe neighboring timed passes; they do not
assign causal ownership to either pass.

A gap may contain untimed GPU commands; GPU idle time while later commands are
waiting to be submitted; driver or context scheduling delay; CPU submission
delay visible as GPU timeline idle time; or resource and setup work outside
pass timestamps. The interval alone does not identify which of these, if any,
accounts for its duration.

With `GL_EXT_disjoint_timer_query`, a `GPU_DISJOINT_EXT` event invalidates all
affected pending measurements. Their query slots are recycled, the invalidated
count is recorded, and later non-disjoint boundaries resume collection. A
timestamp with `end < start` is discarded rather than being subtracted with
unsigned underflow. Timer-query records are useful qualification evidence, but
GPU timing alone is not hardware qualification: real hardware, display-mode,
presentation, and visual-acceptance runs remain required.

### Region-native scene execution counters

The native per-frame repaint record includes actual region-plan counters from
`GlesSceneFrameStats`. These fields are emitted with the existing
`OBLIVION_ONE_PERF_LOG=1` diagnostics; they add no clocks or timer reads to the
command or clip loops:

```text
base_region_plan_builds base_region_input_rects base_region_normalized_rects
base_region_commands_visited base_region_command_repair_tests
base_region_planned_commands base_region_clip_pieces
base_region_texture_binds base_region_draw_calls
base_region_occlusion_overflow_fallbacks base_region_legacy_fallbacks
base_region_legacy_mode_frames legacy_scene_scan_pairs_baseline
effect_scene_replay_plan_builds effect_scene_replay_input_rects
effect_scene_replay_normalized_rects effect_scene_replay_commands_visited
effect_scene_replay_command_region_tests effect_scene_replay_planned_commands
effect_scene_replay_clip_pieces effect_scene_replay_texture_binds
effect_scene_replay_draw_calls effect_scene_replay_legacy_fallbacks
replay_capture_region_plan_builds replay_capture_region_input_rects
replay_capture_region_normalized_rects
replay_capture_actual_scene_commands_visited
replay_capture_actual_command_region_tests
replay_capture_actual_planned_commands replay_capture_actual_clip_pieces
replay_capture_actual_texture_binds replay_capture_actual_draw_calls
replay_capture_region_legacy_fallbacks
```

`base_region_commands_visited` is the planner's outer command traversal count;
`base_region_command_repair_tests` separately reports command/repair geometry
work. The legacy ordinary baseline remains
`scene_commands_total * repair_damage_rects` in
`legacy_scene_scan_pairs_baseline`. `base_region_planned_commands` counts
unique command references and `base_region_clip_pieces` counts active repair
clips. On the region path, each planned ordinary command binds its texture and
sets command uniforms once; draws can still repeat for its active clip pieces.

Effect replay keeps opaque occlusion disabled. Its command-visit counter adds
the requested-range planner traversal and the planned-command execution
traversal. Replay capture similarly adds selection-plan visits and planned
execution visits in `replay_capture_actual_scene_commands_visited`; its
region-test, clip, texture, and draw fields report the corresponding work.
`*_legacy_fallbacks` count
unsafe or bounded-storage fallbacks. `base_region_legacy_mode_frames` records
frames selected by `TYPHON_SCENE_EXECUTION_MODE=legacy` separately from
automatic fallbacks. The legacy `*_scene_scan_pairs` effect-profiler fields
above remain baseline formulas and are not redefined as actual work.

### Region-native scaling benchmark

The ignored optimized-profile benchmark varies scene commands
`1,4,8,16,32,64,128`, repair rectangles `1,2,4,8,16,32`, opaque coverage
`none,partial,high`, and effect selection `none,range,sparse`. It reuses plan
storage, reports deterministic operation counts, and records 31 host timing
samples per case as p50/p95/p99 nanoseconds. Timing is diagnostic only; the
structural counters are the regression evidence. Estimated texture binds and
draw calls in this CPU planner benchmark are planned command count and clip
piece count, respectively; real GLES submission counts come from the native
per-frame counters and pixel-equivalence tests.

Run it with the stable Aether build directory:

```bash
target_dir=$(realpath -m /mnt/Aether/Desktop/GitHub/Typhon-target)
printf 'CARGO_TARGET_DIR=%s\n' "$target_dir"
case "$target_dir" in /mnt/Aether/Desktop/GitHub/*) ;; *) exit 2 ;; esac
CARGO_TARGET_DIR="$target_dir" CARGO_HOME=/mnt/Aether/Desktop/GitHub/Cargo-home \
  cargo test --locked --release --bin oblivion-one region_native_scaling_benchmark \
  -- --ignored --nocapture
```

### Steam-first hardware A/B

Build one release binary and run both modes from separate, intentional native
TTY sessions with otherwise identical settings. Do not start the compositor
from an existing graphical session. The first workload is Steam visible with
continuous scrolling and several ordinary desktop windows; Cyberpunk is not
needed for this pass. Repeat both modes later with Cyberpunk running. Keep
final responsiveness/FPS measurements separate from the
`OBLIVION_ONE_PERF_LOG` and `TYPHON_EFFECT_GPU_TIMING` diagnostic pass if their
overhead is measurable.

Build command:

```bash
target_dir=$(realpath -m /mnt/Aether/Desktop/GitHub/Typhon-target)
printf 'CARGO_TARGET_DIR=%s\n' "$target_dir"
case "$target_dir" in /mnt/Aether/Desktop/GitHub/*) ;; *) exit 2 ;; esac
CARGO_TARGET_DIR="$target_dir" CARGO_HOME=/mnt/Aether/Desktop/GitHub/Cargo-home \
  cargo build --locked --release --bin oblivion-one
```

Run once with `TYPHON_SCENE_EXECUTION_MODE=auto`, then start the same command
with the value `legacy`. Each mode uses the same release binary, 165 Hz mode,
settings, and Steam scroll route:

```bash
TYPHON_SCENE_EXECUTION_MODE=auto \
OBLIVION_ONE_PROFILE=release \
OBLIVION_ONE_BINARY=/mnt/Aether/Desktop/GitHub/Typhon-target/release/oblivion-one \
OBLIVION_ONE_PERF_LOG=1 \
TYPHON_EFFECT_GPU_TIMING=1 \
OBLIVION_ONE_STATE_DIR=/mnt/Aether/Desktop/GitHub/Typhon-region-native-qualification/auto/state \
OBLIVION_ONE_LOG_FILE=/mnt/Aether/Desktop/GitHub/Typhon-region-native-qualification/auto/session.log \
  /home/agony/GitHub/Typhon/bin/start-oblivion-one-tty
```

For the legacy pass, replace both `auto` path components and the mode value
with `legacy`. Record pageflip interval p50/p95/p99 from the native pacing
summary, per-frame host `render_us`, compositor CPU from
`scripts/typhon_cpu_saturation_probe.py`, and the region/effect/capture
counters listed above. Check `base_region_legacy_fallbacks` and
`replay_capture_region_legacy_fallbacks` to see whether auto is selecting the
new path for the tested workload. This source qualification does not prove a
hardware responsiveness improvement and says nothing about the previously
observed 500–700 ms off-CPU stalls.

## Native matrix

The target profile is a real TTY/DRM session at `1920x1080@165`. The live
harness is:

```bash
OBLIVION_ONE_PERF_LOG=1 \
OBLIVION_ONE_QUALIFY_DURATION_SECONDS=120 \
OBLIVION_ONE_QUALIFY_COMMAND="$PWD/bin/start-oblivion-one-tty" \
  bin/qualify-presentation
```

The harness writes each labeled phase below
`$XDG_STATE_HOME/oblivion-one/qualifications/`, or below
`$HOME/.local/state/oblivion-one/qualifications/` when `XDG_STATE_HOME` is not
set. Inspect `session.log`, `environment.txt`, `summary.txt`, and the bounded
presentation trace for every phase.

Each native run must cover:

- no-effects idle baseline and fullscreen Direct Scanout eligibility;
- one static panel blur while idle, scrolling behind it, moving it, resizing
  its region, and repeatedly enabling/disabling it;
- overlapping blurred panels or popups with stable resource-cache growth;
- KMS worker policy, triple buffering, VRR/tearing mode, hardware/software
  cursor, explicit-sync clients, and Direct Scanout transitions;
- a localized continuous trusted shader while unrelated scene damage occurs.

Record CPU render p50/p95/p99, reliable GPU timing if available, target-slip or
missed-vblank counters, draw calls, texture binds, effect GPU-cache bytes, and
Direct Scanout state/blockers from the native perf lines. The effects renderer
reports asynchronous per-graph GPU effect timing on supported contexts when
`TYPHON_EFFECT_GPU_TIMING=1` is set. It remains `UNAVAILABLE` when timing is
disabled, unsupported, disjoint-invalidated, or not enabled for the target
run.

## Current result

No post-promotion native acceptance run was performed for this checkout:
`tty` reports `not a tty`, `/dev/dri/renderD128` and an NVIDIA GeForce RTX 3060
Ti are available, but there is no controlling TTY for a live DRM session. The
required run with `TYPHON_EFFECT_DEBUG_CHECKPOINT_CAPTURE_PATH` unset is
therefore deferred. The production preference follows the direct checkpoint
path qualification above; this environment does not add an unset-override trace
from the live Atomic EGL/GBM backend. Broader native baseline, blur, overlap,
presentation-combination, custom-frame-demand, and Settings visual-acceptance
observations also remain deferred. Direct Scanout remains conservative and
effects continue to require composition whenever visible effect pixels are
present.
